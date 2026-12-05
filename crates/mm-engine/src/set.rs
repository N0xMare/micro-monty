//! `set`: CPython's open-addressing table (linear probes plus perturbation),
//! reproduced so iteration order matches CPython for the same hashes.
//!
//! ```text
//! set   values [keys: BUF of size, hashes: RAW of size]   raws [fill, used,
//!       frozen, finger]
//! slot  empty = (UNDEFINED, hash 0); dummy = (UNDEFINED, hash -1)
//! ```

use crate::dict::{Hard, WALK};
use crate::types::{T, ty};
use crate::vm::{Raised, Vm};
use mm_core::{Ref, Value};

const FILL: u32 = 2;
const USED: u32 = 3;
/// Nonzero for a `frozenset` (same table, never mutated once built).
const FROZEN: u32 = 4;
/// Where `pop` looks first: past the slot it last took (CPython's
/// `finger`), so a `pop()` loop is linear, not quadratic.
const FINGER: u32 = 5;
pub(crate) const LINEAR_PROBES: usize = 9;
pub(crate) const PERTURB_SHIFT: u32 = 5;
/// The runs of slots a probe walks before each further one spends a walk
/// visit: a constant bound on the uncharged walk of one lookup or insert
/// (160 slots), so a chain of colliding keys or deleted slots pays and the
/// step bound holds. Below it a probe's fuel does not depend on where keys
/// landed. Identity hashes follow addresses, which a snapshot's collection
/// moved before snapshots stopped collecting, and objects made one after
/// another hash to neighbouring slots: charged from the second run, 13
/// corpus and own cases spent other fuel with a snapshot at every park;
/// from the 17th, none [M]. `id()` ints as
/// keys follow addresses the same way. Rebuilds (`set_rehash`,
/// `dict_move`, a clean insert) give each key the same allowance: with
/// one probe free, a table grown or copied spent up to 4,332 units more
/// under a snapshot at every park [M, GC design review]. A key that still
/// walks past it (none is known: up to 100,000 objects made in sequence
/// did not) now moves only with the GC mode.
pub(crate) const FREE_RUNS: u32 = 16;
/// The work a bulk step ([`Vm::bulk`]) counts for each item, uncharged, on
/// top of its fuel: its probe's free runs at four units each, about what
/// a run of slots in a table past the caches costs. Without it a step of
/// lookups that each walked their free runs ran 216-366 ms at 2^22-2^23
/// slots [M, reviewer]; at a unit a run, 26-38 ms [M]. A constant, not the
/// runs walked, which follow addresses: where a step ends sets how often
/// `_steps` runs, so fuel would move with a snapshot.
const ITEM_WALK: u64 = 4 * FREE_RUNS as u64;
const DUMMY: u64 = u64::MAX;

enum SetProbe {
    Found(usize),
    Vacant(usize),
}

/// What a phase of a chunked set or dict operation does with each item of
/// its source ([`Vm::bulk`]); the numbers are the prelude's (`_bulk`).
pub(crate) mod act {
    /// `out[k] = v` for each entry of a dict.
    pub const DICT: u64 = 0;
    /// `out[k] = v` for each `(k, v)` pair of a sequence.
    pub const PAIRS: u64 = 1;
    /// `out[x] = other` for each item (`dict.fromkeys`).
    pub const KEYS: u64 = 2;
    /// `out.add(x)`.
    pub const ADD: u64 = 3;
    /// `out.discard(x)`.
    pub const DISCARD: u64 = 4;
    /// `x` discarded from `out` if there, else added.
    pub const TOGGLE: u64 = 5;
    /// `out.add(x)` if `x in other`.
    pub const AND: u64 = 6;
    /// `out.add(x)` if `x not in other`.
    pub const SUB: u64 = 7;
    /// The operation is `False` if `x not in other`.
    pub const SUBSET: u64 = 8;
    /// The operation is `False` if `x in other`.
    pub const DISJOINT: u64 = 9;
    /// `out` takes the table of set `src` (CPython's `set_swap_bodies`).
    pub const MOVE: u64 = 10;
    /// Flag: a dict source gives `(key, value)` tuples (an items view).
    /// It is read as a view: an `ADD` does not presize for it.
    pub const ITEMS: u64 = 1 << 13;
    /// Flag: a dict source is a keys view, read a key at a time as
    /// CPython's `set_update_iterable` does: an `ADD` does not presize.
    /// On a `DICT` phase, the source is an items view: a size change
    /// raises its iterator's error, not `dict_merge`'s (the prelude's
    /// `_bulk`).
    pub const VIEW: u64 = 1 << 14;
}

/// A bulk operation's value when its phases are done: a register (0 to
/// 5), or one of these.
pub(crate) mod res {
    pub const NONE: u64 = 6;
    pub const TRUE: u64 = 7;
}

/// A bulk phase: action `a` on register `out`, over the items of register
/// `src`, probing (or taking the value in) register `other`. A program is
/// up to four, 16 bits each, the first lowest.
pub(crate) const fn phase(a: u64, out: u64, src: u64, other: u64) -> u64 {
    1 << 15 | a | out << 4 | src << 7 | other << 10
}

/// Phase bits of [`Bulk::pc`] (the phase is bits 0-2): the phase began;
/// a set copy into an empty table goes slot for slot or by clean inserts
/// (CPython's `set_merge`); the new table that did not fit has waited for
/// its collection ([`Vm::oom_defer`]), so its next failure raises.
/// `WAITED` is in the step's state, so in the image: a restore once lost
/// it, and a step deferred again after every restore, never raising
/// `MemoryError` on a chain restored at every park [M, reviewer].
const BEGUN: u64 = 1 << 3;
const SLOTS: u64 = 1 << 4;
const CLEAN: u64 = 1 << 5;
const WAITED: u64 = 1 << 6;
/// The current item's lookup in a dict is part way along its chain, its
/// place in `n` and `j` ([`Vm::dict_has_from`]): the item goes on from it.
const PROBING: u64 = 1 << 7;

/// The largest set table under the object cap (a word per slot in its
/// key buffer and in its hashes, the header not counted).
const MAX_SIZE: usize = mm_core::MAX_OBJECT_BYTES as usize / 8;

/// Set tables at least this big get their key buffer and their hashes
/// in two steps: first touching 64 MiB takes about 30 ms [M]. A dict's
/// new tables (entries, then index) always come in two.
const SPLIT: usize = 1 << 22;

/// Old table slots or entries a rebuild moves per slice.
const REBUILD_SLICE: u64 = 1 << 12;

// A bulk step allocates a new table only in its first quarter
// (`bulk_phases`): below 4 units that quarter is empty and a table that
// must grow waits for ever (112 own cases hung at 1 to 3 [M, reviewer]).
const _: () = assert!(crate::nstep::STEP_WORK >= 4);

/// Raw words of builtin iterators, as [`Vm::iter_pos`] records them: up
/// to 8 in the first half; in the second, value slot 1 of each
/// `enumerate` whose count is past `i64` (index `u32::MAX`, the slot's
/// bits), which reading an item replaces.
type IterPos = [Option<(Ref, u32, u64)>; 16];

/// The work units of an items view's item: a step of 2M `(key, value)`
/// tuples built at one unit each took 40-55 ms against 7 ms for keys [M].
const TUPLE_ITEM: u64 = 6;

/// Entries of a set or dict past which a bulk item costs two units, not
/// one: its probe of a table that size misses the caches, so a step of
/// `STEP_WORK` inserts into a 1M-entry dict took 17-22 ms on an orb with
/// 64 ns random loads and 44-46 ms on one with 144 ns [M].
const WIDE: usize = 1 << 16;

/// Live entries from which a full dict or set grows in steps when one
/// item goes in ([`Vm::bulk_grow_top`]). Below, the one-step growth takes
/// at most 5.5-6.5 ms (at 131,072 entries, the slowest orb measured), and
/// stepping it costs about 40 Ir an entry more: 0.7% of the dict bench,
/// whose dict grows past 65,536 [M]. At 1,048,576 entries one step took
/// 42 ms, and a set's growth to 8M slots 90-101 ms [M].
pub(crate) const GROW_STEPS: usize = 1 << 18;

impl Vm {
    /// Whether a growth to new tables of `bytes` may go in steps: only
    /// while a 32nd of the memory limit is left beside them. Between two
    /// steps a collection can start an incremental mark with the old
    /// tables still in use, which holds all garbage until its remark;
    /// with little room that fails an allocation the one-step growth
    /// survives, as its collection comes after the tables are swapped and
    /// runs at once. `copy.deepcopy` of 600k lists beside 1M old ones
    /// (memo 2^19 to 2^20 entries: 38 MiB free, 32 MiB of tables) raised
    /// `MemoryError` at 256 MiB, and needs 242.5 MiB in one step [M]; a
    /// set's growth to 8M slots leaves 15 MiB [M] and goes in steps.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn grow_in_steps(&self, bytes: usize) -> bool {
        let left = self.heap.available_bytes().saturating_sub(bytes as u64);
        left >= self.heap.memory_limit() / 32
    }
}

/// A chunked set or dict operation between two steps (`NSTATE` op
/// `BULK`: these value slots, then `op, prog, pc, i, j, n, res`).
pub(crate) struct Bulk {
    /// The registers: sets, dicts, sources, a value.
    r: [Value; 6],
    /// The new tables of the current phase's `out` while it is rebuilt
    /// a slice per step (`UNDEFINED` otherwise); the old ones stay
    /// installed until the rebuild is done.
    nk: Value,
    nv: Value,
    prog: u64,
    /// The phase (bits 0-1) and [`BEGUN`], [`SLOTS`], [`CLEAN`].
    pc: u64,
    /// The position in the phase's source.
    i: u64,
    /// A rebuild's position in the old table, and entries it moved.
    j: u64,
    n: u64,
    res: u64,
    /// The step can still allocate a new table (it has done little work
    /// yet, or it has no limit); else growth waits for the next step.
    /// Not saved: each step sets it.
    room: bool,
    /// The operation goes on in steps (`top`): a new table that does not
    /// fit waits for a collection and the next step ([`Vm::oom_defer`]).
    /// Not saved.
    step: bool,
}

/// What a step of a bulk operation came to.
pub(crate) enum Flow {
    Done(Value),
    More,
    /// An item only Python code can decide (the prelude's `_bulk` takes it).
    Py,
}

/// What one item of a bulk phase came to.
enum Item {
    Next,
    /// Not taken: `out`'s table must grow first.
    Wait,
    Done(Value),
    /// An intersection with a non-set iterable found as many elements
    /// as the set it probes, so the rest of the iterable stays unread.
    End,
    /// Not taken yet: its lookup walked a slice of a long chain
    /// ([`PROBING`]); the step ends and the next goes on with it.
    Yield,
}

impl Vm {
    /// A new empty set.
    pub(crate) fn new_set(&mut self) -> Result<Value, Raised> {
        let (k, h) = self.set_table(8)?;
        let r = {
            let res = self.heap.alloc_init(ty::SET, 0, &[k, h], &[0, 0, 0, 0]);
            self.hx_hot(res)
        }?;
        Ok(Value::from_ref(r, ty::SET as u8))
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn set_table(&mut self, size: usize) -> Result<(Value, Value), Raised> {
        Ok((self.set_keys(size)?, self.set_hashes(size)?))
    }

    /// A table's key buffer of `size` slots, all empty.
    fn set_keys(&mut self, size: usize) -> Result<Value, Raised> {
        // Charged as the copy or rehash that fills it (docs/spec.md §5).
        if size > 8 {
            self.burn_result(size * 8, false);
        }
        Ok(Value::from_ref(self.alloc_buf(size)?, ty::BUF as u8))
    }

    /// A table's hashes of `size` slots, all 0.
    fn set_hashes(&mut self, size: usize) -> Result<Value, Raised> {
        if size > 8 {
            self.burn_result(size * 8, false);
        }
        let n = u32::try_from(size).map_err(|_| self.err(T::MemoryError, ""))?;
        let res = self.heap.alloc(ty::RAW, 0, 0, n);
        Ok(Value::from_ref(self.hx_hot(res)?, ty::RAW as u8))
    }

    pub(crate) fn set_parts(&self, s: Value) -> Option<(Ref, Ref, Ref, usize)> {
        // Verified bytecode checks operand ranges, not their runtime types.
        // A tuple's references must not be interpreted as a hash table.
        if !Self::is_set(s) {
            return None;
        }
        let r = s.as_obj()?;
        let k = self.slot(r, 0).as_obj()?;
        let h = self.slot(r, 1).as_obj()?;
        Some((r, k, h, self.obj_len(k) as usize))
    }

    /// Number of elements.
    pub(crate) fn set_len(&self, s: Value) -> usize {
        s.as_obj()
            .map_or(0, |r| usize::try_from(self.raw_hot(r, USED)).unwrap_or(0))
    }

    /// The first element at slot `i` or after (for iterators) and its
    /// slot, or `None` and the table's size: one scan of the slots.
    pub(crate) fn set_next_at(&self, s: Value, i: usize) -> (usize, Option<Value>) {
        let Some((_, k, _, size)) = self.set_parts(s) else {
            return (i, None);
        };
        let keys = self.heap.slot_words(k).unwrap_or(&[]);
        let empty = Value::UNDEFINED.to_bits();
        match keys
            .get(i..size)
            .and_then(|w| w.iter().position(|&w| w != empty))
        {
            Some(j) => (i + j, keys.get(i + j).and_then(|&w| Value::from_bits(w))),
            None => (size.max(i), None),
        }
    }

    /// Finds `key` inside a walk at `depth` with `left` visits: the slot
    /// index if present; `Err` if a comparison needs Python code.
    fn set_find(
        &self,
        s: Value,
        key: Value,
        hash: u64,
        depth: u32,
        left: &mut u32,
    ) -> Result<Option<usize>, Hard> {
        self.set_find_with::<false>(
            s,
            key,
            hash,
            depth,
            left,
            &mut |_, _| {},
            &mut None,
            &mut None,
        )
        .map(|p| match p {
            SetProbe::Found(i) => Some(i),
            SetProbe::Vacant(_) => None,
        })
    }

    /// Stop at the first key only Python can compare, even if an identical
    /// key is later in the chain. Each run of slots past the free ones
    /// spends a visit of `left`; out of visits, stop at the run's end.
    /// `RESUME` passes the comparison to `_sfind` and records where to
    /// continue in `at` (run start, perturbation, slot in the run) and the
    /// last deleted slot passed in `free` (CPython's `freeslot`).
    #[allow(clippy::too_many_arguments, reason = "a lookup's state")]
    fn set_find_with<const RESUME: bool>(
        &self,
        s: Value,
        key: Value,
        hash: u64,
        depth: u32,
        left: &mut u32,
        undecided: &mut dyn FnMut(usize, Value),
        at: &mut Option<(usize, u64, u64)>,
        free: &mut Option<usize>,
    ) -> Result<SetProbe, Hard> {
        let Some((_, k, h, size)) = self.set_parts(s) else {
            return Ok(SetProbe::Vacant(0));
        };
        let mut runs = 0;
        let mask = size - 1;
        #[allow(clippy::cast_possible_truncation, reason = "masked")]
        let (mut i, mut perturb, mut from) = match at.take() {
            Some((i, p, j)) => (i & mask, p, j as usize),
            None => (hash as usize & mask, hash, 0),
        };
        loop {
            let probes = if i + LINEAR_PROBES <= mask {
                LINEAR_PROBES
            } else {
                0
            };
            for j in from..=probes {
                let idx = u32::try_from(i + j).unwrap_or(0);
                let ek = self.slot(k, idx);
                let eh = self.raw(h, idx);
                if ek == Value::UNDEFINED && eh == 0 {
                    return Ok(SetProbe::Vacant(i + j));
                }
                if RESUME && eh == DUMMY && ek == Value::UNDEFINED {
                    *free = Some(i + j);
                }
                if eh == hash && ek != Value::UNDEFINED {
                    if ek == key {
                        return Ok(SetProbe::Found(i + j));
                    }
                    match self.eq_hard(ek, key, depth + 1, left) {
                        Ok(true) => return Ok(SetProbe::Found(i + j)),
                        Ok(false) => {}
                        Err(Hard::Deep) => return Err(Hard::Deep),
                        Err(Hard::Py) => {
                            if RESUME {
                                undecided(i + j, ek);
                                *at = Some((i, perturb, j as u64 + 1));
                            }
                            return Err(Hard::Py);
                        }
                    }
                }
            }
            from = 0;
            perturb >>= PERTURB_SHIFT;
            #[allow(clippy::cast_possible_truncation, reason = "masked")]
            {
                i = (i
                    .wrapping_mul(5)
                    .wrapping_add(1)
                    .wrapping_add(perturb as usize))
                    & mask;
            }
            runs += 1;
            if runs > FREE_RUNS {
                if *left == 0 {
                    *at = Some((i, perturb, 0));
                    return Err(Hard::Py);
                }
                *left -= 1;
            }
        }
    }

    /// [`Vm::set_find`] for a walk's twin, one visit charged.
    pub(crate) fn set_find_at(
        &self,
        s: Value,
        key: Value,
        hash: u64,
        depth: u32,
        left: &mut u32,
    ) -> Result<Option<usize>, Hard> {
        *left = left.saturating_sub(1);
        self.set_find(s, key, hash, depth, left)
    }

    /// The first element of set `s` at slot `i` or after, with its stored
    /// hash; `i` becomes its slot.
    pub(crate) fn set_entry_from(&self, s: Value, i: &mut usize) -> Option<(Value, u64)> {
        let (_, k, h, size) = self.set_parts(s)?;
        let keys = self.heap.slot_words(k).ok()?;
        let empty = Value::UNDEFINED.to_bits();
        let at = *i + keys.get(*i..size)?.iter().position(|&w| w != empty)?;
        *i = at;
        let x = Value::from_bits(*keys.get(at)?)?;
        Some((x, self.raw(h, u32::try_from(at).ok()?)))
    }

    fn set_hard(&mut self, h: Hard) -> Raised {
        match h {
            Hard::Py => self.need_py(),
            Hard::Deep => self.err(
                T::RecursionError,
                "maximum recursion depth exceeded in comparison",
            ),
        }
    }

    fn set_find_r(&mut self, s: Value, key: Value, hash: u64) -> Result<Option<usize>, Raised> {
        let mut left = WALK;
        let r = self.set_find(s, key, hash, 0, &mut left);
        self.walked(left);
        r.map_err(|h| self.set_hard(h))
    }

    /// `key in s`.
    pub(crate) fn set_contains(&mut self, s: Value, key: Value) -> Result<bool, Raised> {
        let h = self.set_key_hash(key)?;
        Ok(self.set_find_r(s, key, h)?.is_some())
    }

    /// The hash a lookup of `key` uses: a (mutable) `set` looks for the equal
    /// `frozenset`, as CPython's `set_contains`/`set_discard` do.
    fn set_key_hash(&mut self, key: Value) -> Result<u64, Raised> {
        // A subclass instance without its own `__hash__` is as unhashable
        // as the set it extends.
        let b = self.unbx(key);
        if b.is_obj_kind(ty::SET as u8)
            && !self.set_frozen(b)
            && (b == key || self.uflags(key) & crate::class::f::HASH == 0)
        {
            return Ok(self.frozenset_hash(b).cast_unsigned());
        }
        self.hash_as(key, "set element")
    }

    /// For the prelude's lookups (`_sfind`), as [`Vm::dict_probe_py`]: the
    /// slot of `key` (hash `h`) if the walk finds it natively, -1 if it is
    /// absent, else the next key only Python can compare with the place
    /// past it ([`Vm::probe_key`]). `at` is the place the last call handed
    /// out, after Python compared its key (`eq`): a compare that replaced
    /// the table or the slot's key starts the walk again (CPython's
    /// `set_lookkey`); else an equal key is found, and an unequal one goes
    /// on from the place. For an `add`, a miss returns the bitwise
    /// complement of the insertion slot: the last dummy the probe saw,
    /// or the empty slot it stopped at. If a compare filled that dummy,
    /// CPython's `set_add_entry` restarts rather than taking another slot.
    /// `depth` is the set's nesting in a comparison walk (see
    /// [`crate::dict::walk_budget`]).
    #[allow(clippy::too_many_arguments, reason = "a lookup's state")]
    pub(crate) fn set_probe_py(
        &mut self,
        s: Value,
        key: Value,
        h: u64,
        depth: u32,
        at: Value,
        eq: bool,
        add: bool,
    ) -> Result<Value, Raised> {
        let table = self
            .set_parts(s)
            .map_or(Value::NONE, |(r, ..)| self.slot(r, 0));
        let prev = at;
        let place = self.probe_place(at, table).filter(|&(i, k, ..)| {
            i < 0 || usize::try_from(i).is_ok_and(|i| self.set_slot_key(s, i) == k)
        });
        if eq && let Some((i, ..)) = place {
            return self.new_int(i);
        }
        let mut cand = None;
        let budget = crate::dict::walk_budget(depth);
        let mut left = budget;
        let mut at = place.map(|(_, _, p, _)| p);
        let mut free = place.and_then(|(.., f)| f);
        let found = loop {
            let found = self.set_find_with::<true>(
                s,
                key,
                h,
                depth,
                &mut left,
                &mut |i, k| cand = Some((i64::try_from(i).unwrap_or(-1), k)),
                &mut at,
                &mut free,
            );
            let filled = |f: usize| {
                self.set_parts(s).is_none_or(|(_, _, hs, size)| {
                    f >= size || self.raw(hs, u32::try_from(f).unwrap_or(0)) != DUMMY
                })
            };
            if add && matches!(found, Ok(SetProbe::Vacant(_))) && free.is_some_and(filled) {
                free = None;
                continue;
            }
            break found;
        };
        self.walked_of(budget, left);
        match found {
            Ok(SetProbe::Found(i)) => self.new_int(i64::try_from(i).unwrap_or(0)),
            Ok(SetProbe::Vacant(i)) if add => {
                self.new_int(!i64::try_from(free.unwrap_or(i)).unwrap_or(0))
            }
            Ok(SetProbe::Vacant(_)) => Ok(Value::int(-1).unwrap_or(Value::NONE)),
            Err(Hard::Deep) => Err(self.set_hard(Hard::Deep)),
            Err(Hard::Py) => self.probe_key(cand, at, table, free, prev),
        }
    }

    /// A place a probe goes on from (`set_probe_py`, `dict_probe_py`),
    /// from a tuple [`Vm::probe_key`] made: the slot or entry and key last
    /// handed out (-1 and `None` if none), where the walk goes on, `(i,
    /// perturb, steps)`, the perturbation in two 32-bit halves, and a set
    /// walk's last deleted slot. `None` if it is not one, or is in another
    /// table than `table`: the compare rebuilt the table, and the probe
    /// starts again, as CPython's lookups do when the table changed.
    #[allow(clippy::type_complexity, reason = "a lookup's state")]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn probe_place(
        &self,
        at: Value,
        table: Value,
    ) -> Option<(i64, Value, (usize, u64, u64), Option<usize>)> {
        if !at.is_obj_kind(ty::TUPLE as u8) {
            return None;
        }
        let w = self.tuple_items(at);
        // Only the same table goes on: a compare that replaced it starts
        // the lookup again, so a key that is present is found. CPython
        // compares table addresses, so it goes on or starts again by
        // whether its allocator gave the new table the old block, which
        // the program does not decide. The compared key is checked after.
        let same = |v: Value| v == table;
        if w.len() != 8 || !w.get(6).is_some_and(|&v| same(v)) {
            return None;
        }
        let int = |i: usize| w.get(i).and_then(|&v| self.int_of_o(v));
        let half = |i: usize| int(i).and_then(|v| u32::try_from(v).ok()).map(u64::from);
        Some((
            int(0)?,
            *w.get(1)?,
            (
                usize::try_from(int(2)?).ok()?,
                half(3)? << 32 | half(4)?,
                int(5)?.cast_unsigned(),
            ),
            usize::try_from(int(7)?).ok(),
        ))
    }

    /// The key in slot `i` of set `s`, `UNDEFINED` if none.
    pub(crate) fn set_slot_key(&self, s: Value, i: usize) -> Value {
        match self.set_parts(s) {
            Some((_, k, _, size)) if i < size => self.slot(k, u32::try_from(i).unwrap_or(0)),
            _ => Value::UNDEFINED,
        }
    }

    /// What a probe that stopped hands Python: `(slot, key, i, perturb
    /// high, perturb low, steps, table, free)`, the key to compare (-1 and
    /// `None` when it stopped out of visits), the place to go on from and a
    /// set walk's last deleted slot (-1 if none), which the next call takes
    /// back ([`Vm::probe_place`]). Every item is a small int or an object
    /// the walk already holds, written into `prev` when it is the tuple the
    /// last call made (the twin's own, which nothing else reads), so a
    /// lookup that hands Python many keys allocates one tuple.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn probe_key(
        &mut self,
        cand: Option<(i64, Value)>,
        at: Option<(usize, u64, u64)>,
        table: Value,
        free: Option<usize>,
        prev: Value,
    ) -> Result<Value, Raised> {
        let Some((i, p, n)) = at else {
            return Err(self.bad_step());
        };
        let (e, k) = cand.unwrap_or((-1, Value::NONE));
        let int = |v: u64| Value::int(i64::try_from(v).unwrap_or(-1)).unwrap_or(Value::NONE);
        let f = free.map_or(Value::int(-1).unwrap_or(Value::NONE), |f| int(f as u64));
        let items = [
            Value::int(e).unwrap_or(Value::NONE),
            k,
            int(i as u64),
            int(p >> 32),
            int(p & 0xFFFF_FFFF),
            int(n),
            table,
            f,
        ];
        if let Some(r) = prev.as_obj().filter(|_| self.tuple_items(prev).len() == 8) {
            for (j, &v) in (0..).zip(&items) {
                self.set_slot(r, j, v);
            }
            return Ok(prev);
        }
        self.alloc_tuple(&items)
    }

    /// Adds an absent key without comparing. If the add probe chose a
    /// slot, use it rather than revisiting slots its comparisons changed.
    pub(crate) fn set_add_new(
        &mut self,
        s: Value,
        key: Value,
        hash: u64,
        slot: Option<usize>,
    ) -> Result<(), Raised> {
        let Some(i) = slot else {
            return self.set_add_core(s, key, hash, true, true);
        };
        let Some(parts @ (_, k, h, size)) = self.set_parts(s) else {
            return Err(self.err(T::SystemError, "invalid set table"));
        };
        let idx = u32::try_from(i).unwrap_or(u32::MAX);
        if i >= size || self.slot(k, idx) != Value::UNDEFINED {
            return Err(self.err(T::SystemError, "invalid set insertion slot"));
        }
        let dummy = self.raw(h, idx) == DUMMY;
        if let Some(grow) = self.set_put_at(parts, key, hash, i, dummy) {
            self.set_grow_after_add(s, key, hash, true, true, grow)?;
        }
        Ok(())
    }

    /// `s.clear()`: a new empty table, as CPython's `set_clear_internal`
    /// (the old one is not walked). A table of 8 slots is emptied in
    /// place, as CPython's `smalltable` is: a lookup whose `__eq__` cleared
    /// and refilled the set then goes on, as CPython's does
    /// ([`Vm::set_probe_py`]).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn set_clear(&mut self, s: Value) -> Result<(), Raised> {
        if let Some((r, k, h, 8)) = self.set_parts(s) {
            for i in 0..8 {
                self.set_slot(k, i, Value::UNDEFINED);
                self.set_raw(h, i, 0);
            }
            self.set_raw(r, FILL, 0);
            self.set_raw(r, USED, 0);
            return Ok(());
        }
        let (k, h) = self.set_table(8)?;
        if let Some((r, ..)) = self.set_parts(s) {
            self.set_slot(r, 0, k);
            self.set_slot(r, 1, h);
            self.set_raw(r, FILL, 0);
            self.set_raw(r, USED, 0);
        }
        Ok(())
    }

    /// Removes the element in slot `i`.
    pub(crate) fn set_remove_at(&mut self, s: Value, i: usize) {
        if let Some((r, k, h, size)) = self.set_parts(s)
            && i < size
        {
            let idx = u32::try_from(i).unwrap_or(0);
            if self.slot(k, idx) == Value::UNDEFINED {
                return;
            }
            self.set_slot(k, idx, Value::UNDEFINED);
            self.set_raw(h, idx, DUMMY);
            let used = self.raw(r, USED).saturating_sub(1);
            self.set_raw(r, USED, used);
        }
    }

    /// `s.add(key)` where the caller can hand a request on (`SET_ADD`,
    /// `set.add`): a big table grows in steps ([`Vm::bulk_grow_top`]).
    /// This, `set_add_hashed` and `set_add_inner`'s signature are main's
    /// text: `SET_ADD` reaching the stepping path through any other shape
    /// moved wasmtime's loop bench, which runs no `SET_ADD`, 13-16% [M].
    pub(crate) fn set_add(&mut self, s: Value, key: Value) -> Result<(), Raised> {
        let h = self.hash_as(key, "set element")?;
        self.set_add_hashed(s, key, h)
    }

    /// `s.add(key)` for a native that cannot hand a request on: grows in
    /// one step.
    pub(crate) fn set_add_plain(&mut self, s: Value, key: Value) -> Result<(), Raised> {
        let h = self.hash_as(key, "set element")?;
        self.set_add_core(s, key, h, false, false)
    }

    fn set_add_hashed(&mut self, s: Value, key: Value, hash: u64) -> Result<(), Raised> {
        self.set_add_inner(s, key, hash, false)
    }

    // Out of line: inlined into `Vm::dispatch` (SET_ADD), it cost the loop
    // and fib benches 4-10% Ir in register pressure [M].
    #[inline(never)]
    fn set_add_inner(
        &mut self,
        s: Value,
        key: Value,
        hash: u64,
        absent: bool,
    ) -> Result<(), Raised> {
        self.set_add_core(s, key, hash, absent, true)
    }

    /// Adds `key`; `top`: the caller can hand a request on, so a big
    /// table grows in steps.
    #[inline(never)]
    fn set_add_core(
        &mut self,
        s: Value,
        key: Value,
        hash: u64,
        absent: bool,
        top: bool,
    ) -> Result<(), Raised> {
        let Some(grow) = self.set_put(s, key, hash, absent)? else {
            return Ok(());
        };
        self.set_grow_after_add(s, key, hash, absent, top, grow)
    }

    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn set_grow_after_add(
        &mut self,
        s: Value,
        key: Value,
        hash: u64,
        absent: bool,
        top: bool,
        (idx, minused): (usize, usize),
    ) -> Result<(), Raised> {
        // A key known `absent` comes from the prelude twins (`_set_insert`).
        // The steps that grow a table (`bulk_grow_top`) add it back by
        // hashing it natively, so one whose hash needs Python (a user
        // `__hash__`) grows its table here, a rebuild past a step going on
        // in steps (`set_resize`).
        if top
            && self.set_len(s) > GROW_STEPS
            && self.grow_in_steps(Self::set_grow_size(minused, self.set_len(s)) * 16)
            && (!absent || self.hashes_natively(key, hash))
        {
            // Out again, and added back by the steps that grow the table.
            self.set_unput(s, idx);
            return self.bulk_grow_top(s, key, Value::NONE, res::NONE);
        }
        if let Err(error) = self.set_resize(s, minused, top) {
            // Resize allocates both replacement tables before publishing
            // either. Roll back this insertion on failure: catching repeated
            // MemoryErrors must not fill every slot and make probing hang.
            self.set_unput(s, idx);
            return Err(error);
        }
        Ok(())
    }

    /// Whether `key` hashes natively to `hash`, as the steps that grow a
    /// table hash it again (`bulk_grow_top`). Asked only when a big table
    /// grows.
    #[cold]
    fn hashes_natively(&mut self, key: Value, hash: u64) -> bool {
        if let Ok(x) = self.hash(key) {
            x.cast_unsigned() == hash
        } else {
            // Its hash needs Python code: no exception is left for the
            // caller.
            self.exec.slow = false;
            false
        }
    }

    /// Adds `key` (hash `hash`) to `s` unless present (`absent`: known
    /// not to be), without resizing: the slot it took and the `minused`
    /// to resize for when the table is now too full.
    #[inline]
    fn set_put(
        &mut self,
        s: Value,
        key: Value,
        hash: u64,
        absent: bool,
    ) -> Result<Option<(usize, usize)>, Raised> {
        let Some(parts @ (_, k, h, size)) = self.set_parts(s) else {
            return Err(self.err(T::SystemError, "invalid set table"));
        };
        let mask = size - 1;
        #[allow(clippy::cast_possible_truncation, reason = "masked")]
        let mut i = hash as usize & mask;
        let mut perturb = hash;
        let mut freeslot = None;
        let mut runs = 0;
        // One walk for the whole insertion, as `Vm::probe`'s: colliding
        // keys each compare for a unit past the first, and past `WALK`
        // visits Python compares the rest.
        let mut left = WALK;
        let slot = loop {
            let probes = if i + LINEAR_PROBES <= mask {
                LINEAR_PROBES
            } else {
                0
            };
            let mut found = None;
            for j in 0..=probes {
                let idx = u32::try_from(i + j).unwrap_or(0);
                let ek = self.slot(k, idx);
                let eh = self.raw(h, idx);
                if ek == Value::UNDEFINED && eh == 0 {
                    found = Some(i + j);
                    break;
                }
                if !absent && ek != Value::UNDEFINED && eh == hash {
                    let r = if ek == key {
                        Ok(true)
                    } else {
                        self.eq_hard(ek, key, 1, &mut left)
                    };
                    match r {
                        Ok(true) => {
                            self.walked(left);
                            return Ok(None);
                        }
                        Ok(false) => {}
                        Err(e) => {
                            self.walked(left);
                            return Err(self.set_hard(e));
                        }
                    }
                }
                // The last dummy probed, as CPython's `set_add_entry`
                // keeps it.
                if eh == DUMMY {
                    freeslot = Some(i + j);
                }
            }
            if let Some(f) = found {
                if left != WALK {
                    self.walked(left);
                }
                break f;
            }
            // Each run past the free ones is a visit, deleted slots and
            // all; a key known absent compares nothing, so it walks on
            // charged.
            runs += 1;
            if runs > FREE_RUNS {
                if left > 0 {
                    left -= 1;
                } else if !absent {
                    self.walked(left);
                    return Err(self.need_py());
                }
            }
            perturb >>= PERTURB_SHIFT;
            #[allow(clippy::cast_possible_truncation, reason = "masked")]
            {
                i = (i
                    .wrapping_mul(5)
                    .wrapping_add(1)
                    .wrapping_add(perturb as usize))
                    & mask;
            }
        };
        Ok(self.set_put_at(
            parts,
            key,
            hash,
            freeslot.unwrap_or(slot),
            freeslot.is_some(),
        ))
    }

    #[inline]
    fn set_put_at(
        &mut self,
        (r, k, h, size): (Ref, Ref, Ref, usize),
        key: Value,
        hash: u64,
        slot: usize,
        dummy: bool,
    ) -> Option<(usize, usize)> {
        let used = self.raw(r, USED) + 1;
        self.set_raw(r, USED, used);
        let idx = u32::try_from(slot).unwrap_or(0);
        self.set_slot(k, idx, key);
        self.set_raw(h, idx, hash);
        if dummy {
            return None;
        }
        let fill = self.raw(r, FILL) + 1;
        self.set_raw(r, FILL, fill);
        if fill * 5 < (size as u64 - 1) * 3 {
            return None;
        }
        let minused = if used > 50_000 { used * 2 } else { used * 4 };
        Some((slot, usize::try_from(minused).unwrap_or(usize::MAX)))
    }

    /// Takes back the insertion [`Vm::set_put`] made into empty slot `i`.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn set_unput(&mut self, s: Value, i: usize) {
        if let Some((r, k, h, _)) = self.set_parts(s) {
            let idx = u32::try_from(i).unwrap_or(0);
            self.set_slot(k, idx, Value::UNDEFINED);
            self.set_raw(h, idx, 0);
            let (fill, used) = (self.raw(r, FILL), self.raw(r, USED));
            self.set_raw(r, FILL, fill.saturating_sub(1));
            self.set_raw(r, USED, used.saturating_sub(1));
        }
    }

    /// The table size CPython's `set_table_resize` picks for `minused`.
    fn set_size_for(minused: usize) -> usize {
        let mut size = 8usize;
        while size <= minused {
            size <<= 1;
        }
        size
    }

    /// The size a set of `used` elements grows to for `minused`: CPython's,
    /// or the largest table under the object cap while they fit it (past
    /// the cap CPython's tables are bigger, so the order differs anyway).
    fn set_grow_size(minused: usize, used: usize) -> usize {
        let size = Self::set_size_for(minused);
        if size > MAX_SIZE && used * 5 < (MAX_SIZE - 1) * 3 {
            MAX_SIZE
        } else {
            size
        }
    }

    /// Rebuilds set `s`'s table for `minused`, charging the probes past
    /// each key's free runs ([`FREE_RUNS`]). With `top` (the caller can hand a
    /// request on), a rebuild whose probes pass a step's work goes on in
    /// steps (`nstep::op::BULK`): keys with equal hashes each probe past
    /// all those placed before them.
    fn set_resize(&mut self, s: Value, minused: usize, top: bool) -> Result<(), Raised> {
        let size = Self::set_grow_size(minused, self.set_len(s));
        let (kv, hv) = self.set_table(size)?;
        let Some((r, ok, oh, osize)) = self.set_parts(s) else {
            return Ok(());
        };
        let (Some(k), Some(h)) = (kv.as_obj(), hv.as_obj()) else {
            return Ok(());
        };
        let budget = if top {
            (osize as u64).saturating_add(crate::nstep::STEP_WORK)
        } else {
            u64::MAX
        };
        // Old slots in order, read in place (no copy of the table).
        let Some((at, probes, _)) = self.set_rehash(ok, oh, (k, h), 0, osize, budget) else {
            return Err(self.err(T::SystemError, "invalid set table"));
        };
        self.burn(probes);
        if at < osize {
            let src = self.alloc_tuple(&[])?;
            let prog = phase(act::ADD, 0, 1, 0);
            let tables = (kv, hv, at as u64, 0);
            return self
                .bulk_with(&[s, src], prog, res::NONE, tables)
                .map(|_| ());
        }
        let n = self.raw(r, USED);
        self.set_slot(r, 0, kv);
        self.set_slot(r, 1, hv);
        self.set_raw(r, FILL, n);
        self.set_raw(r, USED, n);
        Ok(())
    }

    /// Inserts the live entries of old table slots `from..to` (keys `ok`,
    /// hashes `oh`) into the clean table `k`, `h`, in slot order, until
    /// the slots read, the probes past each key's free runs
    /// ([`FREE_RUNS`]) and those free runs reach `budget`: keys with equal
    /// hashes each probe past all those placed before them, where
    /// well-spread keys rarely probe past their first run. The slot it
    /// stopped at, those probes (the work to charge on top of the slots)
    /// and the free runs counted, uncharged; `None` if a key found no
    /// free slot (a forged image's table).
    fn set_rehash(
        &mut self,
        ok: Ref,
        oh: Ref,
        (k, h): (Ref, Ref),
        from: usize,
        to: usize,
        budget: u64,
    ) -> Option<(usize, u64, u64)> {
        let mask = self.obj_len(k) as usize - 1;
        let (mut probes, mut free) = (0u64, 0u64);
        for i in from..to {
            let at = u32::try_from(i).unwrap_or(u32::MAX);
            let key = self.slot(ok, at);
            if key != Value::UNDEFINED {
                let hash = self.raw(oh, at);
                let jumps = self.insert_clean(k, h, mask, key, hash)?;
                probes += jumps.saturating_sub(u64::from(FREE_RUNS));
                // Each key may walk its free runs: counted where a slice
                // ends, whatever it walked, which follows addresses, so a
                // slice ends at the same key whatever a snapshot moved.
                free += u64::from(FREE_RUNS);
                if (i + 1 - from) as u64 + probes + free >= budget {
                    return Some((i + 1, probes, free));
                }
            }
        }
        Some((to.max(from), probes, free))
    }

    /// Puts `key` in the first free slot of clean table `k`, `h`: the
    /// probes past its first run of slots, or `None` if it found none.
    fn insert_clean(&mut self, k: Ref, h: Ref, mask: usize, key: Value, hash: u64) -> Option<u64> {
        #[allow(clippy::cast_possible_truncation, reason = "masked")]
        let mut i = hash as usize & mask;
        let mut perturb = hash;
        // Once `perturb` is spent the probes visit every slot, so a table
        // with room has a free one within these; a full one (a forged
        // image's) has none.
        let mut left = mask.saturating_add(64);
        let mut jumps = 0;
        loop {
            if self.slot(k, u32::try_from(i).unwrap_or(0)) == Value::UNDEFINED {
                break;
            }
            if left == 0 {
                return None;
            }
            left -= 1;
            let mut hit = None;
            if i + LINEAR_PROBES <= mask {
                for j in 1..=LINEAR_PROBES {
                    if self.slot(k, u32::try_from(i + j).unwrap_or(0)) == Value::UNDEFINED {
                        hit = Some(i + j);
                        break;
                    }
                }
            }
            if let Some(x) = hit {
                i = x;
                break;
            }
            jumps += 1;
            perturb >>= PERTURB_SHIFT;
            #[allow(clippy::cast_possible_truncation, reason = "masked")]
            {
                i = (i
                    .wrapping_mul(5)
                    .wrapping_add(1)
                    .wrapping_add(perturb as usize))
                    & mask;
            }
        }
        let idx = u32::try_from(i).unwrap_or(0);
        self.set_slot(k, idx, key);
        self.set_raw(h, idx, hash);
        Some(jumps)
    }

    /// `s.discard(key)`; whether it was present.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn set_discard(&mut self, s: Value, key: Value) -> Result<bool, Raised> {
        let hash = self.set_key_hash(key)?;
        let Some(i) = self.set_find_r(s, key, hash)? else {
            return Ok(false);
        };
        if let Some((r, k, h, _)) = self.set_parts(s) {
            let idx = u32::try_from(i).unwrap_or(0);
            self.set_slot(k, idx, Value::UNDEFINED);
            self.set_raw(h, idx, DUMMY);
            let used = self.raw(r, USED).saturating_sub(1);
            self.set_raw(r, USED, used);
        }
        Ok(true)
    }

    /// A new empty set, a frozenset if `like` is one (set operators return
    /// the left operand's type).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn new_set_like(&mut self, like: Value) -> Result<Value, Raised> {
        let out = self.new_set()?;
        self.set_freeze_like(out, like);
        Ok(out)
    }

    /// Is set `s` a `frozenset`?
    pub(crate) fn set_frozen(&self, s: Value) -> bool {
        s.as_obj().is_some_and(|r| self.raw(r, FROZEN) != 0)
    }

    /// Makes `out` a frozenset if `like` is one (set operators return the
    /// left operand's type).
    pub(crate) fn set_freeze_like(&mut self, out: Value, like: Value) {
        if self.set_frozen(like) {
            self.set_freeze(out);
        }
    }

    /// Makes set `s` a frozenset.
    pub(crate) fn set_freeze(&mut self, s: Value) {
        if let Some(r) = s.as_obj() {
            self.set_raw(r, FROZEN, 1);
        }
    }

    /// CPython's `frozenset_hash`.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn frozenset_hash(&self, s: Value) -> i64 {
        let shuffle = |h: u64| ((h ^ 0x055b_4db3) ^ (h << 16)).wrapping_mul(3_644_798_167);
        let mut h: u64 = 0;
        // Read in place: the table is not copied.
        if let Some((_, k, hs, _)) = self.set_parts(s) {
            let keys = self.heap.slot_words(k).unwrap_or(&[]);
            let hashes = self.heap.raw_words(hs).unwrap_or(&[]);
            for (&key, &kh) in keys.iter().zip(hashes) {
                if key != Value::UNDEFINED.to_bits() {
                    h ^= shuffle(kh);
                }
            }
        }
        h ^= (self.set_len(s) as u64 + 1).wrapping_mul(1_927_868_237);
        h ^= (h >> 11) ^ (h >> 25);
        h = h.wrapping_mul(69_069).wrapping_add(907_133_923);
        if h == u64::MAX {
            590_923_713
        } else {
            h.cast_signed()
        }
    }

    /// `set(iterable)` contents added to `s` (`{*x}`), in steps: a request
    /// is left when long.
    pub(crate) fn set_update(&mut self, s: Value, other: Value) -> Result<(), Raised> {
        let (src, items) = self.view_src(other)?;
        self.bulk(&[s, src], phase(act::ADD | items, 0, 1, 0), res::NONE, true)
            .map(|_| ())
    }

    /// A bulk source read in place, or a rewindable native iterator. Callers
    /// that must interleave iteration with hashing go to their twin before
    /// pulling anything if the iterator needs Python; other callers can
    /// collect it first.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn bulk_src(&mut self, v: Value, stream: bool) -> Result<Value, Raised> {
        if matches!(
            v.obj_kind().map(u16::from),
            Some(ty::LIST | ty::TUPLE | ty::SET | ty::DICT | ty::RANGE)
        ) {
            return Ok(v);
        }
        let src = if stream { self.get_iter(v)? } else { v };
        if self.iter_pos(src, &mut [None; 16], &mut 0, 0) {
            return Ok(src);
        }
        if stream {
            return Err(self.need_py());
        }
        let items = self.collect(v)?;
        self.new_list(&items)
    }

    /// `a <op> b` for two sets (`&`, `|`, `-`, `^`; in place for a set
    /// `a`, which a frozenset never is), in steps when `top`. The bulk
    /// result is the receiver for in-place operators (which may be a
    /// subclass instance), a new set otherwise, or `None` for update methods.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn set_binop(
        &mut self,
        op: mm_compile::ast::BinOp,
        a: Value,
        b: Value,
        inplace: bool,
        top: bool,
        res: u64,
    ) -> Result<Value, Raised> {
        use mm_compile::ast::BinOp;
        let recv = a;
        let a = if inplace { self.unbx(a) } else { a };
        let inplace = inplace && !self.set_frozen(a);
        let (la, lb) = (self.set_len(a), self.set_len(b));
        if inplace {
            // CPython's `set_ior`, `set_iand`, `set_isub`, `set_ixor`.
            if a == b && matches!(op, BinOp::BitOr | BinOp::Sub | BinOp::BitXor) {
                if op != BinOp::BitOr {
                    self.set_clear(a)?;
                }
                return Ok(if res == res::NONE { Value::NONE } else { recv });
            }
            // Work on the backing set, but return the subclass instance
            // even when the operation parks or calls a Python comparison.
            let mut regs = [a, b, Value::NONE, Value::NONE, Value::NONE];
            let res = if recv != a && res == 0 {
                regs[4] = recv;
                4
            } else {
                res
            };
            let prog = match op {
                BinOp::BitOr => phase(act::ADD, 0, 1, 0),
                BinOp::Sub if lb >> 3 > la => {
                    // `set_difference_update_internal` intersects a much
                    // larger source before the first deletion.
                    regs[2] = self.new_set()?;
                    phase(act::AND, 2, 0, 1) | phase(act::DISCARD, 0, 2, 0) << 16
                }
                BinOp::Sub => phase(act::DISCARD, 0, 1, 0),
                BinOp::BitXor => phase(act::TOGGLE, 0, 1, 0),
                _ => {
                    let (small, big) = if lb > la { (a, b) } else { (b, a) };
                    regs[1] = small;
                    regs[2] = big;
                    regs[3] = self.new_set()?;
                    // `set_intersection` of a set with itself: a copy.
                    let first = if a == b {
                        phase(act::ADD, 3, 1, 0)
                    } else {
                        phase(act::AND, 3, 1, 2)
                    };
                    first | phase(act::MOVE, 0, 3, 0) << 16
                }
            };
            return self.bulk(&regs, prog, res, top);
        }
        let out = self.new_set_like(a)?;
        let regs = [out, a, b];
        let prog = match op {
            // CPython's `set_or`, `set_union` and `set_intersection`: of a
            // set with itself, a copy.
            BinOp::BitOr | BinOp::BitAnd if a == b => phase(act::ADD, 0, 1, 0),
            BinOp::BitOr => phase(act::ADD, 0, 1, 0) | phase(act::ADD, 0, 2, 0) << 16,
            BinOp::BitAnd if lb > la => phase(act::AND, 0, 1, 2),
            BinOp::BitAnd => phase(act::AND, 0, 2, 1),
            // CPython's `set_copy_and_difference` when `b` is much smaller.
            BinOp::Sub if la >> 2 > lb => {
                phase(act::ADD, 0, 1, 0) | phase(act::DISCARD, 0, 2, 0) << 16
            }
            BinOp::Sub => phase(act::SUB, 0, 1, 2),
            // CPython's `set_symmetric_difference`: a copy of `b`, then
            // each element of `a` toggled in.
            _ => phase(act::ADD, 0, 2, 0) | phase(act::TOGGLE, 0, 1, 0) << 16,
        };
        self.bulk(&regs, prog, res, top)
    }

    /// `a <= b`, raising.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn set_issubset_r(&mut self, a: Value, b: Value) -> Result<bool, Raised> {
        let mut left = WALK;
        let r = self.set_issubset(a, b, 0, &mut left);
        self.walked(left);
        r.map_err(|h| self.set_hard(h))
    }

    /// The set of `items`, as a `{...}` display builds it.
    pub(crate) fn set_from(&mut self, items: &[Value]) -> Result<Value, Raised> {
        let s = self.new_set()?;
        for x in items {
            self.set_add_plain(s, *x)?;
        }
        Ok(s)
    }

    /// Requires `v` to be a set for a binary set operator.
    pub(crate) fn is_set(v: Value) -> bool {
        v.is_obj_kind(ty::SET as u8)
    }

    /// `s.pop()`: the first element in table order, charging the slots
    /// scanned to find it (it used to copy the whole table).
    pub(crate) fn set_pop(&mut self, s: Value) -> Result<Value, Raised> {
        let Some((r, k, h, size)) = self.set_parts(s).filter(|_| self.set_len(s) > 0) else {
            return Err(self.err(T::KeyError, "pop from an empty set"));
        };
        // CPython's `set_pop_impl`: from the finger on, wrapping.
        let from = usize::try_from(self.raw(r, FINGER)).unwrap_or(0) & size.wrapping_sub(1);
        let words = self.heap.slot_words(k).unwrap_or(&[]);
        let empty = Value::UNDEFINED.to_bits();
        let live = |w: &[u64]| w.iter().position(|&w| w != empty);
        let (i, scanned) = if let Some(j) = live(words.get(from..).unwrap_or(&[])) {
            (Some(from + j), j)
        } else {
            let j = live(words.get(..from).unwrap_or(&[]));
            (j, size - from + j.unwrap_or(from))
        };
        let key = i
            .and_then(|i| words.get(i))
            .and_then(|&w| Value::from_bits(w));
        self.burn(scanned as u64 / 8);
        let (Some(i), Some(key)) = (i, key) else {
            return Err(self.err(T::KeyError, "pop from an empty set"));
        };
        let idx = u32::try_from(i).unwrap_or(0);
        self.set_slot(k, idx, Value::UNDEFINED);
        self.set_raw(h, idx, DUMMY);
        let used = self.raw(r, USED).saturating_sub(1);
        self.set_raw(r, USED, used);
        self.set_raw(r, FINGER, i as u64 + 1);
        Ok(key)
    }
}

impl Vm {
    /// `out[x] = v` (a dict) or `out.add(x)` (a set), `x` absent and
    /// `out`'s table full, by a caller that can hand a request on: the
    /// table grows a slice per step as `update` grows it, then `x` goes
    /// in; the value is register `res` (`res::NONE`, or 2 for `v`). Keys
    /// hashed in Python never come here: their stores run in the prelude
    /// twins, whose growth is one step.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn bulk_grow_top(
        &mut self,
        out: Value,
        x: Value,
        v: Value,
        res: u64,
    ) -> Result<(), Raised> {
        let src = self.alloc_tuple_hot(&[x])?;
        let prog = if Self::is_set(out) {
            phase(act::ADD, 0, 1, 0)
        } else {
            phase(act::KEYS, 0, 1, 2)
        };
        self.bulk(&[out, src, v], prog, res, true).map(|_| ())
    }

    /// Runs bulk program `prog` ([`phase`]) on registers `regs`; its value
    /// is register or [`res`] value `res`. With `top` (the caller can hand
    /// its value to a request) it stops after [`crate::nstep::STEP_WORK`]
    /// and goes on in `_steps` (`nstep::op::BULK`), and an item that needs
    /// Python code hands the rest to the prelude's `_bulk`; without, it
    /// runs to the end and such an item raises for the caller's twin.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn bulk(
        &mut self,
        regs: &[Value],
        prog: u64,
        res: u64,
        top: bool,
    ) -> Result<Value, Raised> {
        let mut r = [Value::NONE; 6];
        for (o, &v) in r.iter_mut().zip(regs) {
            *o = v;
        }
        let mut p = prog;
        while p & 0xFFFF != 0 {
            let s = ((p >> 7) & 7) as usize;
            if let Some(&it) = r.get(s).filter(|&&v| Self::one_shot(v)) {
                if top {
                    // Read in place: a call that runs again after a
                    // collection would miss the items taken.
                    self.gc.oom_rerun = self.op_stamp();
                    self.gc.oom_rerun_at = u64::MAX;
                } else {
                    // The caller's twin runs the call again from the
                    // start: it gets the items (`Vm::unconsume`).
                    let items = self.collect(it)?;
                    r[s] = self.new_list(&items)?;
                }
            }
            p >>= 16;
        }
        let b = Bulk {
            r,
            nk: Value::UNDEFINED,
            nv: Value::UNDEFINED,
            prog,
            pc: 0,
            i: 0,
            j: 0,
            n: 0,
            res,
            room: true,
            step: top,
        };
        self.bulk_go(b, top)
    }

    /// [`Vm::bulk`] with `top` from its next step, its first phase's `out`
    /// part way through a rebuild into new tables `nk`, `nv` (`j` old
    /// slots or entries moved, `n` entries for a dict), which goes on
    /// first.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn bulk_with(
        &mut self,
        regs: &[Value],
        prog: u64,
        res: u64,
        (nk, nv, j, n): (Value, Value, u64, u64),
    ) -> Result<Value, Raised> {
        let mut r = [Value::NONE; 6];
        for (o, &v) in r.iter_mut().zip(regs) {
            *o = v;
        }
        let [a, c, d, e, f, g] = r;
        let vals = [a, c, d, e, f, g, nk, nv];
        self.chunk_rest(crate::nstep::op::BULK, &vals, &[prog, 0, 0, j, n, res])
    }

    fn bulk_go(&mut self, mut b: Bulk, top: bool) -> Result<Value, Raised> {
        match self.bulk_run(&mut b, top)? {
            Flow::Done(v) => Ok(v),
            Flow::Py if top => self.bulk_py(&b),
            Flow::Py => Err(self.need_py()),
            Flow::More => {
                let [a, c, d, e, f, g] = b.r;
                let vals = [a, c, d, e, f, g, b.nk, b.nv];
                let raw = [b.prog, b.pc, b.i, b.j, b.n, b.res];
                self.chunk_rest(crate::nstep::op::BULK, &vals, &raw)
            }
        }
    }

    /// One step of a bulk operation ([`Vm::bulk`]).
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn bulk_step(&mut self, state: Value) -> Result<crate::nstep::Step, Raised> {
        use crate::nstep::{Step, op};
        let Some((v, [_, prog, pc, i, j, n, res])) = self.nstate_get::<8, 7>(op::BULK, state)
        else {
            return Err(self.bad_step());
        };
        let [a, c, d, e, f, g, nk, nv] = v;
        let mut b = Bulk {
            r: [a, c, d, e, f, g],
            nk,
            nv,
            prog,
            pc,
            i,
            j,
            n,
            res,
            room: true,
            step: true,
        };
        if !self.bulk_tables_ok(&b) {
            return Err(self.bad_step());
        }
        match self.bulk_run(&mut b, true)? {
            Flow::Done(v) => Ok(Step::Done(v)),
            Flow::Py => Ok(Step::Done(self.bulk_py(&b)?)),
            Flow::More => {
                if let Some(r) = state.as_obj() {
                    self.set_slot(r, 6, b.nk);
                    self.set_slot(r, 7, b.nv);
                }
                self.nstate_put(state, 2, &[b.pc, b.i, b.j, b.n]);
                Ok(Step::More)
            }
        }
    }

    /// Whether the new tables of a rebuild that a bulk state read from an
    /// image holds fit the table they rebuild: a set's keys and hashes of
    /// one power-of-two size with room for its elements, a dict's entries
    /// and index for at least its entries, and progress inside the old
    /// table. Images are trusted but checked (docs/spec.md §9.3): another
    /// object here made the rehash probe a full table for ever.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_tables_ok(&self, b: &Bulk) -> bool {
        if b.nk == Value::UNDEFINED {
            return true;
        }
        let p = b.prog.checked_shr(16 * (b.pc & 7) as u32).unwrap_or(0);
        let out =
            b.r.get(((p >> 4) & 7) as usize)
                .copied()
                .unwrap_or(Value::NONE);
        if b.nk == Value::NONE {
            // The new table comes next (`bulk_grow`): `j` is its size, a
            // set's a power of two from 8 with room for its elements,
            // small enough that what it allocates and charges is counted
            // without overflow.
            return b.j <= 1 << 40
                && (!Self::is_set(out)
                    || (b.j.is_power_of_two() && b.j >= 8 && b.j > self.set_len(out) as u64));
        }
        let words = |v: Value, t: u16| {
            let r = v.as_obj()?;
            let hdr = self.heap.header(r).ok()?;
            (hdr.type_id() == t).then(|| hdr.len() as usize)
        };
        let Some(nk) = words(b.nk, ty::BUF) else {
            return false;
        };
        let nv = if b.nv == Value::NONE {
            None
        } else {
            match words(b.nv, ty::RAW) {
                Some(n) => Some(n),
                None => return false,
            }
        };
        if let Some((_, _, _, size)) = self.set_parts(out) {
            return nk.is_power_of_two()
                && nk >= 8
                && nk > self.set_len(out)
                && match nv {
                    // Its new keys are still being marked empty
                    // (`set_keys_fill`): `j` counts the new table's slots.
                    None => b.j <= nk as u64,
                    Some(n) => n == nk && b.j <= size as u64,
                };
        }
        let cap = nk / 2;
        out.is_obj_kind(ty::DICT as u8)
            && cap.is_power_of_two()
            && cap >= 8
            && cap >= self.dict_len(out)
            && nv.is_none_or(|n| n == 2 * cap + 1)
            && b.j <= self.dict_used(out) as u64
            && b.n <= b.j
    }

    /// The rest of bulk operation `b` in the prelude's `_bulk`, from the
    /// item that needs Python code.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_py(&mut self, b: &Bulk) -> Result<Value, Raised> {
        let regs = self.alloc_tuple(&b.r)?;
        let mut args = alloc::vec![regs];
        for w in [b.prog, b.pc & 7, b.i, b.res] {
            args.push(self.new_int(w.cast_signed())?);
        }
        let f = self.prelude_fn("_bulk")?;
        Ok(self.request_call(f, args, crate::cont::Cont::None))
    }

    /// Steps of `b` until it is done, or, with `limit`, until a step's
    /// work is spent.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_run(&mut self, b: &mut Bulk, limit: bool) -> Result<Flow, Raised> {
        let start = self.limits.work.get();
        let mut units = 0u64;
        let r = self.bulk_phases(b, limit, start, &mut units);
        self.burn(units);
        match r {
            Err(Raised) if self.exec.slow => {
                self.exec.slow = false;
                Ok(Flow::Py)
            }
            r => r,
        }
    }

    #[allow(clippy::too_many_lines, reason = "one loop over the actions")]
    fn bulk_phases(
        &mut self,
        b: &mut Bulk,
        limit: bool,
        start: u64,
        units: &mut u64,
    ) -> Result<Flow, Raised> {
        let reg = |b: &Bulk, i: u64| b.r.get((i & 7) as usize).copied().unwrap_or(Value::NONE);
        // Uncharged work a step counts: each item's probe may walk its
        // free runs ([`ITEM_WALK`]).
        let mut free = 0u64;
        loop {
            let spent = *units + free + self.limits.work.get().wrapping_sub(start);
            if limit && self.step_should_yield(spent) {
                return Ok(Flow::More);
            }
            let p = b.prog.checked_shr(16 * (b.pc & 7) as u32).unwrap_or(0) & 0xFFFF;
            if p == 0 {
                return Ok(Flow::Done(match b.res {
                    res::NONE => Value::NONE,
                    res::TRUE => Value::TRUE,
                    x => reg(b, x),
                }));
            }
            let (a, out, src, other) = (p & 15, reg(b, p >> 4), reg(b, p >> 7), reg(b, p >> 10));
            let left = if limit {
                crate::nstep::STEP_WORK.saturating_sub(spent)
            } else {
                u64::MAX
            };
            // A new table is allocated in a step's first quarter: zeroing
            // 128 MB takes most of a step.
            b.room = !limit || spent < crate::nstep::STEP_WORK / 4;
            if b.nk == Value::NONE || b.nv == Value::NONE {
                // `out`'s new table comes at the start of a step, after
                // the collection one that did not fit waits for.
                if !b.room || self.oom_deferred() {
                    return Ok(Flow::More);
                }
                if b.nk == Value::NONE {
                    self.bulk_grow(b, out, usize::try_from(b.j).unwrap_or(usize::MAX))?;
                } else {
                    let size = b.nk.as_obj().map_or(8, |k| self.obj_len_hot(k) as usize);
                    let nv = if Self::is_set(out) {
                        // A big table's keys come unfilled
                        // (`set_rebuild_start`): marked empty a slice per
                        // step (`j` slots so far), then its hashes.
                        if b.j < size as u64 {
                            *units += self.set_keys_fill(b.nk, &mut b.j, left);
                            continue;
                        }
                        self.set_hashes(size).inspect(|_| b.j = 0)
                    } else {
                        self.dict_index_table(size / 2)
                            .map(|t| Value::from_ref(t, ty::RAW as u8))
                    };
                    match nv {
                        Ok(nv) => {
                            b.nv = nv;
                            b.pc &= !WAITED;
                        }
                        Err(Raised) if self.bulk_defer(b) => return Ok(Flow::More),
                        Err(e) => return Err(e),
                    }
                }
                continue;
            }
            if b.nk != Value::UNDEFINED {
                // `out`'s table is rebuilt a slice per step; the items wait.
                *units += self.bulk_rebuild(b, out, left.min(REBUILD_SLICE), &mut free)?;
                // The last match may have started this rebuild. Finish
                // the phase without taking another item from its iterator.
                if a == act::AND
                    && b.nk == Value::UNDEFINED
                    && Self::is_set(other)
                    && !Self::is_set(src)
                    && self.set_len(out) >= self.set_len(other)
                {
                    b.pc = (b.pc & 7) + 1;
                }
                continue;
            }
            if b.pc & BEGUN == 0 {
                b.pc |= BEGUN;
                b.i = 0;
                let view = p & (act::ITEMS | act::VIEW) != 0;
                if let Some(v) = self.bulk_begin(b, a, view, out, src, other)? {
                    return Ok(Flow::Done(v));
                }
                continue;
            }
            if b.pc & SLOTS != 0 {
                *units += self.bulk_slots(b, out, src, left.saturating_mul(8));
                continue;
            }
            if src.is_obj_kind(ty::LIST as u8) || src.is_obj_kind(ty::TUPLE as u8) {
                // A list or tuple: a batch of items read at once.
                let mut buf = [Value::UNDEFINED; 64];
                let n = {
                    let w = self.seq_words(src);
                    let w = w.get(b.i as usize..).unwrap_or(&[]);
                    for (o, &x) in buf.iter_mut().zip(w) {
                        *o = Value::from_bits(x).unwrap_or(Value::NONE);
                    }
                    w.len().min(buf.len())
                };
                if n == 0 {
                    self.bulk_phase_done(b, a, out)?;
                    continue;
                }
                let unit = self.bulk_unit(out, other);
                for &x in &buf[..n] {
                    b.room = !limit
                        || *units + free + self.limits.work.get().wrapping_sub(start)
                            < crate::nstep::STEP_WORK / 4;
                    *units += unit;
                    free += ITEM_WALK;
                    match self.bulk_act(
                        b,
                        a,
                        out,
                        src,
                        other,
                        b.i as usize,
                        x,
                        Value::NONE,
                        None,
                    )? {
                        Item::Next => b.i += 1,
                        Item::Wait => break,
                        Item::Yield => return Ok(Flow::More),
                        Item::Done(v) => return Ok(Flow::Done(v)),
                        Item::End => {
                            b.pc = (b.pc & 7) + 1;
                            break;
                        }
                    }
                    // A rebuild the item started goes first; a spent step
                    // stops.
                    if b.nk != Value::UNDEFINED
                        || limit
                            && self.step_should_yield(
                                *units + free + self.limits.work.get().wrapping_sub(start),
                            )
                    {
                        break;
                    }
                }
                continue;
            }
            let items = p & act::ITEMS != 0;
            // An iterator is read as CPython reads it, an item at a time:
            // one that fails stays taken, one that waits for the new table
            // or needs Python code is read again.
            let mut pos = [None; 16];
            let one_shot = Self::one_shot(src) && self.iter_pos(src, &mut pos, &mut 0, 0);
            let Some((at, x, v, h)) = self.bulk_item(src, b.i, items)? else {
                self.bulk_phase_done(b, a, out)?;
                continue;
            };
            let tuple =
                items || src.is_obj_kind(ty::ZIP as u8) || src.is_obj_kind(ty::ENUMERATE as u8);
            *units += self.bulk_unit(out, other) + if tuple { TUPLE_ITEM - 1 } else { 0 };
            free += ITEM_WALK;
            // An intersection reads a dict or a keys view as an iterable
            // and hashes each key (`set_intersection`, `_PyDictView_Intersect`),
            // and a dict's keys view tests each item as `x in keys`
            // (`dictviews_isdisjoint`): a user `__hash__` runs, as in
            // CPython, not the stored hash.
            let h = h.filter(|_| {
                (a != act::AND || !src.is_obj_kind(ty::DICT as u8))
                    && (a != act::DISJOINT || !other.is_obj_kind(ty::DICT as u8))
            });
            let r = self.bulk_act(b, a, out, src, other, at, x, v, h);
            if one_shot
                && (matches!(r, Ok(Item::Wait | Item::Yield)) || r.is_err() && self.exec.slow)
            {
                for &(o, i, w) in pos.iter().flatten() {
                    match (i, Value::from_bits(w)) {
                        (u32::MAX, Some(v)) => self.set_slot_hot(o, 1, v),
                        _ => self.set_raw_hot(o, i, w),
                    }
                }
            }
            match r? {
                Item::Next => b.i = at as u64 + 1,
                Item::Wait => {}
                Item::Yield => return Ok(Flow::More),
                Item::Done(v) => return Ok(Flow::Done(v)),
                Item::End => b.pc = (b.pc & 7) + 1,
            }
        }
    }

    /// The work units of a bulk item whose table is `out` or `other`
    /// (a set, a dict or neither): one, or two past [`WIDE`] entries.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_unit(&self, out: Value, other: Value) -> u64 {
        let len = |v: Value| {
            if Self::is_set(v) {
                self.set_len(v)
            } else {
                self.dict_len(v)
            }
        };
        1 + u64::from(len(out).max(len(other)) >= WIDE)
    }

    /// Phase `a` of `b` has read all its source: the next one begins, but
    /// a `DISCARD` first rebuilds a table more than a quarter dummies, as
    /// CPython's `set_difference_update_internal` ends (once it is
    /// rebuilt, its source is still read, and the phase ends here again).
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_phase_done(&mut self, b: &mut Bulk, a: u64, out: Value) -> Result<(), Raised> {
        if a == act::DISCARD
            && let Some(minused) = self.set_dummies_minused(out)
        {
            let new = Self::set_grow_size(minused, self.set_len(out));
            return self.bulk_grow(b, out, new);
        }
        b.pc = (b.pc & 7) + 1;
        Ok(())
    }

    /// The `minused` CPython's `set_difference_update_internal` rebuilds
    /// set `s` for at its end, if more than a quarter of its table is
    /// dummies.
    fn set_dummies_minused(&self, s: Value) -> Option<usize> {
        let (r, _, _, size) = self.set_parts(s)?;
        let (fill, used) = (self.raw(r, FILL), self.raw(r, USED));
        if fill.saturating_sub(used) <= (size as u64).saturating_sub(1) / 4 {
            return None;
        }
        let used = usize::try_from(used).unwrap_or(usize::MAX);
        Some(if used > 50_000 { used * 2 } else { used * 4 })
    }

    /// Set `out` takes the table of set `src`, a temporary (CPython's
    /// `set_swap_bodies`; `out` keeps its finger).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn set_move(&mut self, out: Value, src: Value) {
        if let (Some(o), Some(s)) = (out.as_obj(), src.as_obj())
            && Self::is_set(out)
            && Self::is_set(src)
        {
            for i in 0..2 {
                let v = self.slot(s, i);
                self.set_slot(o, i, v);
            }
            for i in [FILL, USED] {
                let w = self.raw(s, i);
                self.set_raw(o, i, w);
            }
        }
    }

    /// The end of a `difference_update` in the prelude twins: the same
    /// stepped table rebuild as at the end of a native `DISCARD` phase.
    pub(crate) fn set_settle(&mut self, s: Value) -> Result<Value, Raised> {
        self.bulk(&[s], phase(act::DISCARD, 0, 1, 0), res::NONE, true)
    }

    /// The entries set or dict `src` gives a merge.
    fn merge_len(&self, src: Value) -> u64 {
        if Self::is_set(src) {
            self.set_len(src) as u64
        } else {
            self.dict_len(src) as u64
        }
    }

    /// The table size, and the `minused` behind it, that `set_merge`
    /// presizes set `out` to before taking in `n` entries of a set or a
    /// dict, if the table changes.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn merge_size(&self, out: Value, n: u64) -> Option<(usize, usize)> {
        let (r, _, _, size) = self.set_parts(out)?;
        let (fill, used) = (self.raw(r, FILL), self.raw(r, USED));
        if (fill + n) * 5 < (size as u64 - 1) * 3 {
            return None;
        }
        // Presized at most to the cap: past it, only growth the items
        // need (they may overlap) can fail.
        let minused = usize::try_from((used + n) * 2).unwrap_or(usize::MAX);
        let new = Self::set_size_for(minused).min(MAX_SIZE);
        (new > size || fill > used).then_some((new, minused))
    }

    /// Set `s` presized, at once, as a merge of set or dict `src` presizes
    /// it (a keys view as its dict): for the prelude twins of a bulk `ADD`
    /// phase and of `dictviews_to_set`.
    pub(crate) fn set_presize(&mut self, s: Value, src: Value) -> Result<(), Raised> {
        // A keys view of an exact dict as its dict (`dictviews_to_set`).
        let src = if self.type_of(src) == T::dict_keys && !self.view_sub(src) {
            self.vslot(src, 0)
        } else {
            src
        };
        let n = self.merge_len(src);
        match self.merge_size(s, n).filter(|_| n != 0 && s != src) {
            Some((_, minused)) => self.set_resize(s, minused, false),
            None => Ok(()),
        }
    }

    /// A phase begins: presizing `out` as CPython does (not for a dict
    /// read as a `view`), or an action done whole (`MOVE`), or a value
    /// already decided.
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_begin(
        &mut self,
        b: &mut Bulk,
        a: u64,
        view: bool,
        out: Value,
        src: Value,
        other: Value,
    ) -> Result<Option<Value>, Raised> {
        let set_src = Self::is_set(src) || src.is_obj_kind(ty::DICT as u8);
        match a {
            act::MOVE => {
                self.set_move(out, src);
                b.pc = (b.pc & 7) + 1;
            }
            act::SUBSET if Self::is_set(src) && Self::is_set(other) => {
                if self.set_len(src) > self.set_len(other) {
                    return Ok(Some(Value::FALSE));
                }
            }
            act::ADD if set_src && src != out && !view => {
                // `set_merge` / `set_update_internal` with a dict.
                let n = self.merge_len(src);
                if n == 0 {
                    b.pc = (b.pc & 7) + 1;
                    return Ok(None);
                }
                if let Some((new, _)) = self.merge_size(out, n) {
                    self.bulk_grow(b, out, new)?;
                }
                self.bulk_mode(b, out, src);
            }
            act::DICT | act::KEYS if set_src && out.is_obj_kind(ty::DICT as u8) => {
                if a == act::DICT && (src == out || self.dict_len(src) == 0) {
                    b.pc = (b.pc & 7) + 1;
                    return Ok(None);
                }
                let n = if Self::is_set(src) {
                    self.set_len(src)
                } else {
                    self.dict_len(src)
                };
                let need = (self.dict_len(out) + n).min(crate::dict::MAX_CAP);
                self.bulk_grow(b, out, need)?;
            }
            _ => {}
        }
        Ok(None)
    }

    /// Whether set `out`'s table takes another element without growing.
    fn set_room(&self, out: Value) -> bool {
        self.set_parts(out).is_some_and(|(r, _, _, size)| {
            self.raw(r, FILL).saturating_add(1).saturating_mul(5)
                < (size as u64).saturating_sub(1).saturating_mul(3)
        })
    }

    /// Picks how an `ADD` phase from set `src` fills `out`, once `out` has
    /// its size: slot for slot into an empty table of the same size
    /// without dummies, clean inserts into another empty table.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_mode(&self, b: &mut Bulk, out: Value, src: Value) {
        if b.nk != Value::UNDEFINED || !Self::is_set(src) || b.i != 0 {
            return;
        }
        let (Some((r, _, _, size)), Some((o, _, _, osize))) =
            (self.set_parts(out), self.set_parts(src))
        else {
            return;
        };
        if self.raw(r, FILL) == 0 {
            b.pc |= if size == osize && self.raw(o, FILL) == self.raw(o, USED) {
                SLOTS
            } else {
                CLEAN
            };
        }
    }

    /// A slice of the rebuild of `out`'s table: old slots (a set) or
    /// entries (a dict) moved until they and the probes past each key's
    /// free runs or slots (a set's: and those free runs) reach `left`;
    /// installs the new table once all are. The work to charge: a set's
    /// probes past the free runs, its slots read and free runs added to
    /// `free`, counted toward the step's end but not charged; a dict's
    /// entries read and probes. `bad_step` if the new tables are the old
    /// ones or have no room (a forged image's).
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_rebuild(
        &mut self,
        b: &mut Bulk,
        out: Value,
        left: u64,
        free: &mut u64,
    ) -> Result<u64, Raised> {
        let (Some(nk), Some(nv)) = (b.nk.as_obj(), b.nv.as_obj()) else {
            b.nk = Value::UNDEFINED;
            return Ok(1);
        };
        let left = left.max(1);
        let to = b.j.saturating_add(left);
        let Some(r) = out.as_obj() else { return Ok(1) };
        if Self::is_set(out) {
            let Some((_, ok, oh, osize)) = self.set_parts(out) else {
                return Ok(1);
            };
            let to = usize::try_from(to).unwrap_or(usize::MAX).min(osize);
            let moved = if nk == ok || nv == oh {
                None
            } else {
                self.set_rehash(ok, oh, (nk, nv), b.j as usize, to, left)
            };
            let Some((to, probes, walked)) = moved else {
                return Err(self.bad_step());
            };
            // Charged as a rebuild in one step is (`Vm::set_resize`): the
            // probes past each key's free runs. The slots read and the free
            // runs count toward the step's end, uncharged, and the next
            // safepoint checks the clock, which a step that charges 64
            // units or fewer would not make it do (`Vm::burn`).
            *free += to as u64 - b.j + walked;
            self.force_check();
            b.j = to as u64;
            if to == osize {
                let n = self.raw(r, USED);
                self.set_slot(r, 0, b.nk);
                self.set_slot(r, 1, b.nv);
                self.set_raw(r, FILL, n);
                b.nk = Value::UNDEFINED;
                b.nv = Value::UNDEFINED;
                let src = Self::bulk_src_reg(b);
                self.bulk_mode(b, out, src);
            }
            return Ok(probes);
        }
        let Some((done, installed, walked)) =
            self.dict_grow_slice(out, b.nk, b.nv, &mut b.j, &mut b.n, left)
        else {
            return Err(self.bad_step());
        };
        // The free slots count toward the step's end, uncharged.
        *free += walked;
        if installed {
            b.nk = Value::UNDEFINED;
            b.nv = Value::UNDEFINED;
        }
        Ok(done.max(1))
    }

    /// A slice of dict `d`'s growth, for a chunked native that inserts
    /// into a dict it builds and cannot hand the growth to BULK (json's
    /// decoder). The contract, step by step:
    ///
    /// 1. When an insert finds the table full (`dict_set_room` gives
    ///    `false`), `dict_reserve(d, len + 1)` gives the new capacity
    ///    `cap`. Allocate `dict_entries_table(cap)` and, in the next step
    ///    (each is 16 x `cap` bytes, 32 MiB at 2^21),
    ///    `dict_index_table(cap)`, as BUF and RAW values. Keep `d` and both
    ///    tables in the state's value slots, so a collection or a snapshot
    ///    between steps keeps them.
    /// 2. Each step calls this with the tables and two raw words of the
    ///    state, `at` (old entries read) and `n` (entries moved), both 0
    ///    at first, and `left`, the step's work units still to spend: it
    ///    moves old entries until they, the probes past each one's free
    ///    slots and those free slots reach `left`, and gives the units it
    ///    did (to charge), whether it installed the new tables (then drop
    ///    them from the state) and the free slots it counted (uncharged);
    ///    `None` if the new tables are the old ones or have no room (a
    ///    forged image's: raise [`Vm::bad_step`]).
    /// 3. Until then the old table stays installed and in use: nothing may
    ///    write to `d`, not even a value of an existing key, or a moved
    ///    entry is lost. Then insert the pending key as usual
    ///    (`dict_set_room` or `dict_set`).
    ///
    /// The state's layout (`nstep::STEPS`) grows by the two values and
    /// two words; the snapshot build id moves with it.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn dict_grow_slice(
        &mut self,
        d: Value,
        entries: Value,
        index: Value,
        at: &mut u64,
        n: &mut u64,
        left: u64,
    ) -> Option<(u64, bool, u64)> {
        let (Some(r), Some(nk), Some(nv)) = (d.as_obj(), entries.as_obj(), index.as_obj()) else {
            return Some((1, true, 0));
        };
        let o = self.dv(r)?;
        if nk == o.entries || o.index == Some(nv) {
            return None;
        }
        let used = self.dict_used(d) as u64;
        let to = usize::try_from(at.saturating_add(left).min(used)).unwrap_or(usize::MAX);
        let moved = u32::try_from(*n).unwrap_or(u32::MAX);
        let (end, moved, probes, free) =
            self.dict_move(r, nk, nv, *at as usize, to, moved, left, false)?;
        let done = end as u64 - *at + probes;
        (*at, *n) = (end as u64, u64::from(moved));
        let installed = end as u64 >= used;
        if installed {
            self.dict_install(d, r, nk, nv, moved);
        }
        Some((done, installed, free))
    }

    /// The source register of `b`'s current phase.
    /// Whether `v` is a builtin iterator a bulk source may read in place.
    pub(crate) fn one_shot(v: Value) -> bool {
        matches!(
            v.obj_kind().map(u16::from),
            Some(ty::ITER | ty::ZIP | ty::ENUMERATE | ty::REVERSED)
        )
    }

    /// Records in `pos` (from `*n` on) the position of builtin iterator
    /// `it` and of the ones it reads (a `zip`'s, an `enumerate`'s), so an
    /// item can be read again: `false` if one of them can run Python code,
    /// or they nest deeper or hold more words than `pos` takes.
    fn iter_pos(&self, it: Value, pos: &mut IterPos, n: &mut usize, depth: u32) -> bool {
        let Some(r) = it.as_obj().filter(|_| depth < 4) else {
            return false;
        };
        let (words, inner): (&[u32], _) = match it.obj_kind().map(u16::from) {
            Some(ty::ITER) => (&[2, 3, 4], Value::UNDEFINED),
            Some(ty::REVERSED) => (&[1], Value::UNDEFINED),
            Some(ty::ENUMERATE) => {
                if self.raw(r, 2) == i64::MAX.cast_unsigned() {
                    // Its count is in slot 1 (`Vm::enum_big`). Each
                    // enumerate here also takes a word below, so the
                    // second half has room.
                    let free = pos
                        .get_mut(8..)
                        .and_then(|h| h.iter_mut().find(|p| p.is_none()));
                    let Some(p) = free else {
                        return false;
                    };
                    *p = Some((r, u32::MAX, self.slot(r, 1).to_bits()));
                }
                (&[2], self.slot(r, 0))
            }
            Some(ty::ZIP) => (&[], self.vslot(it, 0)),
            _ => return false,
        };
        for &i in words {
            let Some(p) = pos.get_mut(..8).and_then(|h| h.get_mut(*n)) else {
                return false;
            };
            *p = Some((r, i, self.raw(r, i)));
            *n += 1;
        }
        if inner == Value::UNDEFINED {
            return true;
        }
        if !inner.is_obj_kind(ty::TUPLE as u8) {
            return self.iter_pos(inner, pos, n, depth + 1);
        }
        let ws = self.seq_words(inner);
        ws.len() <= 8
            && ws
                .iter()
                .all(|&w| Value::from_bits(w).is_some_and(|v| self.iter_pos(v, pos, n, depth + 1)))
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_src_reg(b: &Bulk) -> Value {
        let p = b.prog.checked_shr(16 * (b.pc & 7) as u32).unwrap_or(0);
        b.r.get(((p >> 7) & 7) as usize)
            .copied()
            .unwrap_or(Value::NONE)
    }

    /// New tables of `size` slots for set `out` of `b`, filled a slice per
    /// step ([`Vm::bulk_rebuild`]). A big table's keys come unfilled and
    /// its hashes later (`nv` is `NONE`), so neither faults in its pages
    /// in one step: the keys are marked empty a slice per step
    /// ([`Vm::set_keys_fill`]), then the hashes come, zero as allocated.
    fn set_rebuild_start(&mut self, b: &mut Bulk, size: usize) -> Result<(), Raised> {
        let (k, h) = if size >= SPLIT {
            self.burn_result(size * 8, false);
            (
                Value::from_ref(self.alloc_items(size)?, ty::BUF as u8),
                Value::NONE,
            )
        } else {
            self.set_table(size)?
        };
        (b.nk, b.nv, b.j) = (k, h, 0);
        Ok(())
    }

    /// Marks slots `j..` of new key table `k` empty, at most `left` units'
    /// worth (a unit per 8 slots); the units done.
    fn set_keys_fill(&mut self, k: Value, j: &mut u64, left: u64) -> u64 {
        let Some(k) = k.as_obj() else { return 1 };
        let to = j
            .saturating_add(left.max(1).saturating_mul(8))
            .min(u64::from(self.obj_len(k)));
        let _ = self.heap.clear_values(k, *j as u32, to as u32);
        let done = (to - *j).div_ceil(8);
        *j = to;
        done.max(1)
    }

    /// A slice of a slot-for-slot copy of set `src` into `out` (same size,
    /// `out` empty): at most `left` slots. The work done (a unit per 8).
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_slots(&mut self, b: &mut Bulk, out: Value, src: Value, left: u64) -> u64 {
        let (Some((r, k, h, size)), Some((o, ok, oh, _))) =
            (self.set_parts(out), self.set_parts(src))
        else {
            b.pc = (b.pc & 7) + 1;
            return 1;
        };
        let to = usize::try_from(b.i.saturating_add(left.max(256)))
            .unwrap_or(usize::MAX)
            .min(size);
        let mut at = b.i as usize;
        let (mut tmp, mut hs) = ([Value::UNDEFINED; 256], [0u64; 256]);
        while at < to {
            let n = (to - at).min(256);
            {
                let keys = self.heap.slot_words(ok).unwrap_or(&[]);
                let hashes = self.heap.raw_words(oh).unwrap_or(&[]);
                for (t, &w) in tmp[..n].iter_mut().zip(keys.get(at..).unwrap_or(&[])) {
                    *t = Value::from_bits(w).unwrap_or(Value::UNDEFINED);
                }
                for (t, &w) in hs[..n].iter_mut().zip(hashes.get(at..).unwrap_or(&[])) {
                    *t = w;
                }
            }
            let _ = self.heap.set_values(k, at as u32, &tmp[..n]);
            if let Some(d) = self
                .heap
                .raw_words_mut(h)
                .ok()
                .and_then(|w| w.get_mut(at..at + n))
            {
                d.copy_from_slice(&hs[..n]);
            }
            at += n;
        }
        let done = (at as u64 - b.i) / 8 + 1;
        b.i = at as u64;
        if at >= size {
            let (fill, used) = (self.raw(o, FILL), self.raw(o, USED));
            self.set_raw(r, FILL, fill);
            self.set_raw(r, USED, used);
            b.pc = (b.pc & 7) + 1;
        }
        done
    }

    /// Item `i` on of bulk source `src`: its position, the item, the value
    /// of a dict entry, the hash a set or dict stores; `None` past the end.
    /// A dict gives `(key, value)` tuples with `items`.
    #[allow(clippy::type_complexity, reason = "one item")]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn bulk_item(
        &mut self,
        src: Value,
        i: u64,
        items: bool,
    ) -> Result<Option<(usize, Value, Value, Option<u64>)>, Raised> {
        let i = usize::try_from(i).unwrap_or(usize::MAX);
        if let Some((_, k, h, size)) = self.set_parts(src) {
            let keys = self.heap.slot_words(k).unwrap_or(&[]);
            let empty = Value::UNDEFINED.to_bits();
            let Some(at) = keys
                .get(i..size)
                .and_then(|w| w.iter().position(|&w| w != empty))
                .map(|j| i + j)
            else {
                return Ok(None);
            };
            let x = keys.get(at).and_then(|&w| Value::from_bits(w));
            let hash = self.raw(h, u32::try_from(at).unwrap_or(u32::MAX));
            return Ok(x.map(|x| (at, x, Value::NONE, Some(hash))));
        }
        if src.is_obj_kind(ty::DICT as u8) {
            let used = self.dict_used(src);
            let mut at = i;
            while at < used {
                if let Some((k, v)) = self.dict_entry(src, at) {
                    if items {
                        let t = self.alloc_tuple(&[k, v])?;
                        return Ok(Some((at, t, v, None)));
                    }
                    return Ok(Some((at, k, v, self.dict_hash_at(src, at))));
                }
                at += 1;
            }
            return Ok(None);
        }
        if src.is_obj_kind(ty::RANGE as u8) {
            // Item `i` computed, not read: a range is never copied.
            if i as u64 >= self.range_len(src) {
                return Ok(None);
            }
            let (start, _, step) = self.range_parts(src);
            let x = (i as i64).wrapping_mul(step).wrapping_add(start);
            return Ok(Some((i, self.new_int(x)?, Value::NONE, None)));
        }
        if Self::one_shot(src) {
            // The next item, whatever `i`.
            return Ok(self.iter_next(src)?.map(|x| (i, x, Value::NONE, None)));
        }
        let x = self
            .seq_words(src)
            .get(i)
            .and_then(|&w| Value::from_bits(w));
        Ok(x.map(|x| (i, x, Value::NONE, None)))
    }

    /// Is `x` (hash `h`) in `other`, a set or a dict's keys? `None` when
    /// a stepped operation's lookup in a dict stopped part way along a
    /// long chain ([`PROBING`]).
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_has(
        &mut self,
        b: &mut Bulk,
        other: Value,
        x: Value,
        h: u64,
    ) -> Result<Option<bool>, Raised> {
        if Self::is_set(other) {
            return Ok(Some(self.set_find_r(other, x, h)?.is_some()));
        }
        if !b.step {
            return self.dict_has_hashed(other, x, h).map(Some);
        }
        let mut at = (b.pc & PROBING != 0).then_some((b.n, b.j));
        b.pc &= !PROBING;
        let has = self.dict_has_from(other, x, h, &mut at)?;
        if let Some((w, p)) = at {
            (b.n, b.j) = (w, p);
            b.pc |= PROBING;
        }
        Ok(has)
    }

    /// Adds `x` (hash `h`) to set `out`; when the table is then too full,
    /// its rebuild starts.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_add(
        &mut self,
        b: &mut Bulk,
        out: Value,
        x: Value,
        h: u64,
        absent: bool,
    ) -> Result<(), Raised> {
        let Some((slot, minused)) = self.set_put(out, x, h, absent)? else {
            return Ok(());
        };
        let size = Self::set_grow_size(minused, self.set_len(out));
        // A big table, or one this step has no room for, comes at the start
        // of the next. `x` stays where it is meanwhile and moves with the
        // others in slot order, as in CPython's `set_add_entry`, which
        // keeps it when the resize fails too: taken out and added again
        // after the rebuild, it would come last (`list(set(l))` differed
        // from CPython's past 3/5 of a big table).
        if !b.room || size >= SPLIT {
            (b.nk, b.j) = (Value::NONE, size as u64);
            return Ok(());
        }
        let r = self.bulk_grow(b, out, size);
        if r.is_err() {
            self.set_unput(out, slot);
        }
        r
    }

    /// Starts growing `out`'s table to `n` slots (a set) or for `n`
    /// entries (a dict): now if the step has room, else at the start of
    /// the next (`nk` is `NONE` and `j` is `n` until then).
    #[cfg_attr(mm_shipped, optimize(size))]
    fn bulk_grow(&mut self, b: &mut Bulk, out: Value, n: usize) -> Result<(), Raised> {
        if !b.room {
            (b.nk, b.j) = (Value::NONE, n as u64);
            return Ok(());
        }
        b.nk = Value::UNDEFINED;
        let r = if Self::is_set(out) {
            self.set_rebuild_start(b, n)
        } else {
            self.dict_reserve(out, n).and_then(|cap| {
                if let Some(cap) = cap {
                    // The index comes next (`nv` is `NONE`).
                    let e = self.dict_entries_table(cap)?;
                    (b.nk, b.nv, b.j, b.n) = (Value::from_ref(e, ty::BUF as u8), Value::NONE, 0, 0);
                }
                Ok(())
            })
        };
        // A table that does not fit comes at the start of a later step,
        // after a collection (`Vm::oom_defer`).
        if r.is_err() && self.bulk_defer(b) {
            (b.nk, b.j) = (Value::NONE, n as u64);
            return Ok(());
        }
        if r.is_ok() {
            b.pc &= !WAITED;
        }
        r
    }

    /// A new table of `b` did not fit: leaves it for a later step, after a
    /// collection ([`Vm::oom_defer`]), unless it has waited for one
    /// already ([`WAITED`]) or cannot hand a request on.
    fn bulk_defer(&mut self, b: &mut Bulk) -> bool {
        if !b.step || b.pc & WAITED != 0 || !self.oom_defer() {
            return false;
        }
        b.pc |= WAITED;
        true
    }

    /// Action `a` of a phase on item `x` at `at` (dict value `v`, stored
    /// hash `h`).
    #[allow(clippy::too_many_arguments, reason = "the item and the phase")]
    #[inline(never)]
    fn bulk_act(
        &mut self,
        b: &mut Bulk,
        a: u64,
        out: Value,
        src: Value,
        other: Value,
        at: usize,
        x: Value,
        v: Value,
        h: Option<u64>,
    ) -> Result<Item, Raised> {
        let set_hash = |vm: &mut Vm, x: Value| match h {
            Some(h) => Ok(h),
            None => vm.hash_as(x, "set element"),
        };
        match a {
            // Clean inserts while the presized table has room: one a forged
            // image made smaller fills (each insert then probes all of it),
            // so past that the items go in as any others, the table growing.
            act::ADD if b.pc & CLEAN != 0 && self.set_room(out) => {
                if let Some((r, k, hs, size)) = self.set_parts(out) {
                    let Some(probes) = self.insert_clean(k, hs, size - 1, x, h.unwrap_or(0)) else {
                        return Err(self.bad_step());
                    };
                    // The free runs of a lookup are free here too, as in a
                    // rehash ([`Vm::set_rehash`]).
                    self.burn(probes.saturating_sub(u64::from(FREE_RUNS)));
                    for i in [FILL, USED] {
                        let n = self.raw_hot(r, i) + 1;
                        self.set_raw_hot(r, i, n);
                    }
                }
            }
            act::ADD => {
                let h = set_hash(self, x)?;
                self.bulk_add(b, out, x, h, false)?;
            }
            act::DISCARD => {
                // As CPython's `set_discard_key`: a set element is
                // unhashable here, unlike `set.discard`'s argument.
                let h = set_hash(self, x)?;
                if let Some(i) = self.set_find_r(out, x, h)? {
                    self.set_remove_at(out, i);
                }
            }
            act::TOGGLE => {
                let h = set_hash(self, x)?;
                match self.set_find_r(out, x, h)? {
                    Some(i) => self.set_remove_at(out, i),
                    None => {
                        self.bulk_add(b, out, x, h, true)?;
                    }
                }
            }
            act::AND | act::SUB | act::SUBSET | act::DISJOINT => {
                let h = if a == act::AND && Self::is_set(other) {
                    // `set_intersection` hashes as `hash()` does.
                    match h {
                        Some(h) => h,
                        None => self.hash(x)?.cast_unsigned(),
                    }
                } else if Self::is_set(other) {
                    set_hash(self, x)?
                } else {
                    match h {
                        Some(h) => h,
                        None => self.key_hash(x)?,
                    }
                };
                let Some(has) = self.bulk_has(b, other, x, h)? else {
                    return Ok(Item::Yield);
                };
                match a {
                    act::AND | act::SUB if has == (a == act::AND) => {
                        self.bulk_add(b, out, x, h, false)?;
                        // CPython only cuts a non-set source short; a set
                        // source must go on even if equality shrank `other`.
                        if a == act::AND
                            && Self::is_set(other)
                            && !Self::is_set(src)
                            && self.set_len(out) >= self.set_len(other)
                            && b.nk == Value::UNDEFINED
                        {
                            return Ok(Item::End);
                        }
                    }
                    act::SUBSET if !has => return Ok(Item::Done(Value::FALSE)),
                    act::DISJOINT if has => return Ok(Item::Done(Value::FALSE)),
                    _ => {}
                }
            }
            _ => {
                let (k, v, h) = match a {
                    act::DICT => (x, v, h),
                    act::KEYS => (x, other, h),
                    _ => {
                        let (k, v) = self.dict_pair(x, at)?;
                        (k, v, None)
                    }
                };
                let h = match h {
                    Some(h) => h,
                    None => self.key_hash(k)?,
                };
                if !self.dict_set_room(out, k, h, v)? {
                    let need = self.dict_len(out) + 1;
                    self.bulk_grow(b, out, need)?;
                    if b.nk != Value::UNDEFINED {
                        return Ok(Item::Wait);
                    }
                    self.dict_set(out, k, v)?;
                }
            }
        }
        Ok(Item::Next)
    }
}

/// Snapshot validator for `op::BULK` (`prog, pc, i, j, n, res`): validates any
/// in-progress set/dict rebuild tables (`v[6] = nk`, `v[7] = nv`).
#[allow(
    clippy::inline_always,
    reason = "single restore-only caller in check_steps, inherits caller size codegen"
)]
#[inline(always)]
pub(crate) fn bulk_step_ok(vm: &Vm, vals: &[u64], raw: &[u64]) -> bool {
    use crate::nstep::{step_val, step_word};
    let v = |i: usize| step_val(vals, i);
    let w = |i: usize| step_word(raw, i);
    if v(7) == Value::NONE && v(6).is_obj_kind(ty::BUF as u8) {
        let p = w(0).checked_shr(16 * (w(1) & 7) as u32).unwrap_or(0);
        if Vm::is_set(v(((p >> 4) & 7) as usize)) {
            let keys = v(6).as_obj().and_then(|k| vm.heap.slot_words(k).ok());
            let done = usize::try_from(w(3)).unwrap_or(usize::MAX);
            keys.and_then(|k| k.get(..done))
                .is_some_and(|k| k.iter().all(|&x| x == Value::UNDEFINED.to_bits()))
        } else {
            w(3) == 0 && w(4) == 0
        }
    } else if v(6).is_obj_kind(ty::BUF as u8) && v(7).is_obj_kind(ty::RAW as u8) {
        let p = w(0).checked_shr(16 * (w(1) & 7) as u32).unwrap_or(0);
        crate::snapshot::rebuild_ok(vm, v(((p >> 4) & 7) as usize), v(6), v(7), w(3), w(4))
    } else {
        true
    }
}
