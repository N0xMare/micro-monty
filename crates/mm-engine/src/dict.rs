//! `dict`: a compact, insertion-ordered hash table in the arena, and the
//! Python hash and key equality it uses.
//!
//! A dict has one of three layouts; the first value slot tells them apart
//! (a `BUF` is never a key):
//!
//! ```text
//! inline   values [k0, v0, .., k(n-1), v(n-1)]            raws [counts]
//! linear   values [entries: BUF of 2*8, NONE, unused..]   raws [counts]
//! indexed  values [entries: BUF of 2*cap, index: RAW, unused..]
//!                                                         raws [counts]
//! counts   len | used << 32
//! index    words 0..cap: 2*cap index slots of 32 bits, two per word (slot i
//!          in word i/2, bits 32*(i%2)..); 0 = empty, u32::MAX = deleted,
//!          else a tag of hash bits | (entry + 1) in the low EBITS bits
//!          (EBITS = log2(cap) + 1);
//!          words cap..2*cap: the full hash of each entry (resizes never
//!          call `__hash__` again); word 2*cap: the version (bumped on every
//!          insert or delete; globals inline caches check it)
//! ```
//! Small dicts (at most `LINEAR_MAX` entries, every key an int, float, bool
//! or str) have no index: lookups scan the entries, comparing the probe hash
//! with each key's hash, which these types compute natively and without
//! side effects (a str caches its own), so `__eq__` runs exactly when an
//! indexed table would run it. A dict literal stores up to `LINEAR_MAX`
//! entries inline in the dict object; a fuller dict, or any other key, moves
//! the entries out (inline slots are cleared, the object never moves).
//! In an indexed table `cap` is a power of two (at least 8) and the index is
//! at most half full. Deleted entries keep their slot with key `UNDEFINED`
//! until a resize compacts the table, so iteration order is insertion order.
//! Globals dicts are indexed from the start (`new_dict_indexed`).

use crate::class::Dn;
use crate::types::{T, ty};
use crate::vm::{Raised, Vm};
use alloc::vec::Vec;
use mm_core::{Ref, Value};

pub(crate) const DELETED: u32 = u32::MAX;
/// Most entries a dict holds without an index.
const LINEAR_MAX: usize = 8;
/// Inline entry room of a new empty dict.
const EMPTY_ROOM: usize = 4;
const MODULUS: u64 = (1 << 61) - 1;
/// Why a comparison could not be decided natively.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Hard {
    /// Nesting is too deep (`RecursionError`).
    Deep,
    /// Python code must decide: a user `__eq__` must run, or the walk spent
    /// its [`WALK`] budget.
    Py,
}

/// Pairs one native comparison walk (`==`, ordering, a key probe) visits
/// before it hands off to the prelude, which goes on one level at a time
/// in bytecode, where fuel and parking apply (docs/spec.md §5). A
/// constant, so a parked and an unparked run take the same path.
pub(crate) const WALK: u32 = 1 << 14;
/// The slots a probe walks before every 8 more spend a walk visit, for
/// the reason [`crate::set::FREE_RUNS`] gives.
const FREE_SLOTS: u64 = 32;
/// Cap on the keys a probe hands to the Python twin, plus one run's worth.
const PY_CHUNK: usize = 64;

/// The budget of a native walk a prelude twin starts at nesting `depth`
/// of a comparison it took over: halved per level, down to one visit.
/// A walk that runs out hands that level's items to the twin, which
/// descends one level and retries them with the next budget, so a deep
/// comparison spends about 2 × [`WALK`] plus one visit per level on
/// re-walking what the twin then does in bytecode, instead of a full
/// [`WALK`] at every level. A higher floor costs that floor at every level
/// of a chain longer than it (deep frozensets under shared data ran 2–25×
/// slower with floors of 64–512 [M]).
pub(crate) fn walk_budget(depth: u32) -> u32 {
    (WALK >> depth.min(31)).max(1)
}

/// Deepest tuple nesting `hash` and key equality follow.
pub(crate) const MAX_DEPTH: u32 = 200;

/// CPython's hash of an `i64`.
#[must_use]
pub fn hash_int(i: i64) -> i64 {
    let m = MODULUS.cast_signed();
    let h = if i >= 0 {
        i % m
    } else {
        -((-(i128::from(i)) % i128::from(m)) as i64)
    };
    if h == -1 { -2 } else { h }
}

/// The Python hash bits of a `str` whose `hash_bytes` is `h` (`-1` is
/// reserved, as in CPython).
#[inline]
fn str_key_hash(h: u64) -> u64 {
    if h == u64::MAX {
        (-2i64).cast_unsigned()
    } else {
        h
    }
}

/// `frexp` for finite non-zero `x`: `x = m * 2^e`, `0.5 <= |m| < 1`.
fn frexp(x: f64) -> (f64, i32) {
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7FF).cast_signed() as i32;
    if exp == 0 {
        // Subnormal: scale up first.
        let (m, e) = frexp(x * f64::from_bits(0x4350_0000_0000_0000));
        return (m, e - 54);
    }
    let m = f64::from_bits((bits & !(0x7FF << 52)) | (1022 << 52));
    (m, exp - 1022)
}

/// CPython's hash of a float.
#[must_use]
pub fn hash_float(v: f64) -> i64 {
    if v.is_nan() {
        return 0;
    }
    if v.is_infinite() {
        return if v > 0.0 { 314_159 } else { -314_159 };
    }
    if v == 0.0 {
        return 0;
    }
    let (mut m, mut e) = frexp(v);
    let mut sign: i64 = 1;
    if m < 0.0 {
        sign = -1;
        m = -m;
    }
    let mut x: u64 = 0;
    while m != 0.0 {
        x = ((x << 28) & MODULUS) | x >> (61 - 28);
        m *= 268_435_456.0;
        e -= 28;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "0 <= m < 2^28"
        )]
        let y = m as u64;
        #[allow(clippy::cast_precision_loss, reason = "y < 2^28")]
        {
            m -= y as f64;
        }
        x += y;
        if x >= MODULUS {
            x -= MODULUS;
        }
    }
    let e = if e >= 0 {
        e % 61
    } else {
        61 - 1 - ((-1 - e) % 61)
    };
    let e = e.cast_unsigned();
    x = ((x << e) & MODULUS) | x >> (61 - e);
    let h = x.cast_signed().wrapping_mul(sign);
    if h == -1 { -2 } else { h }
}

/// Index geometry of a dict with room for `cap` entries: `2 * cap` slots.
#[derive(Clone, Copy)]
pub(crate) struct Geo {
    cap: u32,
    mask: u32,
    /// The entry bits of a slot; the others hold the tag.
    pub(crate) emask: u32,
}

impl Geo {
    pub(crate) fn new(cap: u32) -> Geo {
        let cap = cap.max(1);
        let ebits = cap.trailing_zeros() + 1;
        #[allow(clippy::cast_possible_truncation, reason = "ebits <= 32")]
        let emask = ((1u64 << ebits) - 1) as u32;
        Geo {
            cap,
            mask: 2 * cap - 1,
            emask,
        }
    }

    /// The first slot of `h`'s probe sequence.
    #[allow(clippy::cast_possible_truncation, reason = "the two halves of h")]
    pub(crate) fn start(self, h: u64) -> u32 {
        (h as u32 ^ (h >> 32) as u32) & self.mask
    }

    /// The slot after `i` on a probe sequence, CPython's `5i + 1 + perturb`
    /// (with `perturb` starting at the hash): consecutive hashes such as
    /// small ints still get their own slots, but a probe that passes one
    /// leaves the run at once instead of walking it to its end.
    #[allow(clippy::cast_possible_truncation, reason = "masked to the table")]
    pub(crate) fn next(self, i: u32, perturb: &mut u64) -> u32 {
        *perturb >>= 5;
        i.wrapping_mul(5)
            .wrapping_add(1)
            .wrapping_add(*perturb as u32)
            & self.mask
    }

    /// Probe steps that visit every slot: `perturb` is zero after at most
    /// 13 steps, and from then on `5i + 1` cycles through all of them.
    pub(crate) fn steps(self) -> u32 {
        self.mask.saturating_add(14)
    }

    /// The place of slot `x` along the `5i + 1` cycle from slot 0: the `k`
    /// with `4x + 1 = 5^k` modulo four times the slots, as `4(5i + 1) + 1`
    /// is `5(4i + 1)`. Found a bit at a time: a factor `5^(2^j)` flips bit
    /// `j + 2` of a power of 5 and keeps the bits below it.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn place(self, x: u32) -> u64 {
        let n = self.mask.count_ones();
        let m = (4u64 << n) - 1;
        let y = (4 * u64::from(x) + 1) & m;
        let (mut p, mut pow, mut k) = (1u64, 5u64, 0);
        for j in 0..n {
            if (p ^ y) >> (j + 2) & 1 != 0 {
                p = p.wrapping_mul(pow) & m;
                k |= 1 << j;
            }
            pow = pow.wrapping_mul(pow) & m;
        }
        k
    }

    /// The tag bits of `h`.
    #[allow(clippy::cast_possible_truncation, reason = "high half of h")]
    pub(crate) fn tag(self, h: u64) -> u32 {
        (h >> 32) as u32 & !self.emask
    }

    /// Slot word for entry `e` of hash `h`.
    fn word(self, h: u64, e: u32) -> u32 {
        self.tag(h) | (e + 1)
    }
}

/// Whether every indexed dict in `heap` has a consistent index (a restored
/// image is checked once): a power-of-two table, counts within it, and
/// slots that each name a different live entry of at most `used` whose
/// hash they are tagged with, every live entry found on its own probe
/// sequence. Lookups rely on all of it (an entry of 0 would underflow).
/// The work is linear in the tables, however long the probes: an entry's
/// probe is followed while its hash still perturbs it (at most 13 steps),
/// then it walks the `5i + 1` cycle, which reaches its slot first exactly
/// when both lie in one run of nonzero slots, the slot later along it.
/// The scratch is a bit per entry and per slot of the largest index, and
/// the session's budget does not meter it, so a checked restore needs no
/// more room than a trusted one: an index fits in `MAX_OBJECT_BYTES`, so
/// it has at most 2^21 slots and the scratch at most 768 KiB, under 1/42
/// of the index it checks, which the budget charges. `None` when it cannot
/// be allocated.
pub(crate) fn check_indexes(heap: &mm_core::Heap) -> Option<bool> {
    let (mut ok, mut room) = (true, true);
    // A bit for each entry, set once a slot names it, then one for each
    // slot whose entry's probe is past its perturbed steps without it.
    let mut bits: Vec<u64> = Vec::new();
    heap.for_each_object(&mut |r, h| {
        if !ok || h.type_id() != ty::DICT {
            return;
        }
        let Ok((_, w)) = heap.object_words(r) else {
            ok = false;
            return;
        };
        let vals = &w[..(h.nvals() as usize).min(w.len())];
        let (Some(&c), Some(entries), Some(index)) = (
            w.last(),
            vals.first().and_then(|&b| ref_of_kind(b, ty::BUF)),
            vals.get(1).and_then(|&b| ref_of_kind(b, ty::RAW)),
        ) else {
            return;
        };
        #[allow(clippy::cast_possible_truncation, reason = "the two halves")]
        let (len, used) = (c as u32 as usize, (c >> 32) as usize);
        let (Ok(words), Ok(kvs)) = (heap.raw_words(index), heap.slot_words(entries)) else {
            ok = false;
            return;
        };
        let cap = words.len() / 2;
        let Ok(cap32) = u32::try_from(cap) else {
            ok = false;
            return;
        };
        if !cap.is_power_of_two()
            || words.len() != 2 * cap + 1
            || used > cap
            || kvs.len() < 2 * used
        {
            ok = false;
            return;
        }
        let g = Geo::new(cap32);
        let hash = |e: usize| words[cap + e];
        let undefined = Value::UNDEFINED.to_bits();
        // Where the probe of `h` stops before or at slot `s`: at `s`, at a
        // zero slot or where its hash no longer perturbs it.
        let perturbed = |h: u64, s: u32| {
            let (mut i, mut perturb) = (g.start(h), h);
            while i != s && perturb != 0 && islot(words, i) != 0 {
                i = g.next(i, &mut perturb);
            }
            i
        };
        bits.clear();
        let n = used.div_ceil(64) + cap.div_ceil(32);
        if bits.try_reserve_exact(n).is_err() {
            (ok, room) = (false, false);
            return;
        }
        bits.resize(n, 0);
        let (seen, far) = bits.split_at_mut(used.div_ceil(64));
        let (mut zero, mut named, mut walk) = (None, 0, false);
        for i in 0..2 * cap32 {
            let w = islot(words, i);
            if w == 0 {
                zero = zero.or(Some(i));
            }
            if w == 0 || w == DELETED {
                continue;
            }
            let e = (w & g.emask) as usize;
            if e == 0
                || e > used
                || seen[(e - 1) / 64] >> ((e - 1) % 64) & 1 != 0
                || kvs[2 * (e - 1)] == undefined
                || w & !g.emask != g.tag(hash(e - 1))
            {
                ok = false;
                return;
            }
            seen[(e - 1) / 64] |= 1 << ((e - 1) % 64);
            named += 1;
            let at = perturbed(hash(e - 1), i);
            if at != i {
                if islot(words, at) == 0 {
                    ok = false;
                    return;
                }
                far[(i / 64) as usize] |= 1 << (i % 64);
                walk = true;
            }
        }
        // Each slot names a different live entry: every live one is named
        // when they are as many.
        let live = (0..used).filter(|&e| kvs[2 * e] != undefined).count();
        ok = named == live && live == len;
        // A table without a zero slot a lookup walks whole within `steps()`.
        let Some(z) = zero.filter(|_| ok && walk) else {
            return;
        };
        // Along the cycle from `z`: at slot place `k`, the run of nonzero
        // slots started after place `run`, and a far entry's probe joins
        // the cycle in it, at or before its slot.
        let (from, mask) = (g.place(z), u64::from(g.mask));
        let (mut s, mut none, mut run) = (z, 0, 0);
        for k in 0..=mask {
            let w = islot(words, s);
            if w == 0 {
                run = k;
            } else if far[(s / 64) as usize] >> (s % 64) & 1 != 0 {
                let at = perturbed(hash((w & g.emask) as usize - 1), s);
                let p = g.place(at).wrapping_sub(from) & mask;
                if p <= run || p > k {
                    ok = false;
                    return;
                }
            }
            s = g.next(s, &mut none);
        }
    });
    room.then_some(ok)
}

/// Index slot `i`.
#[inline]
pub(crate) fn islot(words: &[u64], i: u32) -> u32 {
    #[allow(clippy::cast_possible_truncation, reason = "one 32-bit half")]
    words
        .get((i / 2) as usize)
        .map_or(0, |w| (w >> ((i & 1) * 32)) as u32)
}

/// Sets index slot `i`.
#[inline]
fn set_islot(words: &mut [u64], i: u32, v: u32) {
    if let Some(w) = words.get_mut((i / 2) as usize) {
        let sh = (i & 1) * 32;
        *w = (*w & !(0xFFFF_FFFF << sh)) | u64::from(v) << sh;
    }
}

/// The first empty or deleted slot on `h`'s probe sequence and the slots
/// probed past its first; `None` if there is none (a forged image's full
/// table).
fn free_in(words: &[u64], g: Geo, h: u64) -> Option<(u32, u64)> {
    let mut i = g.start(h);
    let mut perturb = h;
    for n in 0..=g.steps() {
        let w = islot(words, i);
        if w == 0 || w == DELETED {
            return Some((i, u64::from(n)));
        }
        i = g.next(i, &mut perturb);
    }
    None
}

/// A dict's storage and counters, read with one validation.
#[derive(Clone, Copy)]
pub(crate) struct Dv {
    /// The object whose value slots hold the (key, value) pairs from slot 0:
    /// the dict itself (inline) or its entries `BUF`.
    pub(crate) entries: Ref,
    /// The index of an indexed table.
    pub(crate) index: Option<Ref>,
    /// Entry room of an inline table, 0 when the entries are out of line.
    inline: u32,
    len: u32,
    pub(crate) used: u32,
    /// The dict is some code's globals (`GLOBALS_FLAG`).
    globals: bool,
}

/// The `Ref` in `bits` if they are a reference of kind `kind`.
#[inline]
fn ref_of_kind(bits: u64, kind: u16) -> Option<Ref> {
    #[allow(clippy::cast_possible_truncation, reason = "the low 32 bits")]
    let r = Ref::from_raw(bits as u32);
    #[allow(clippy::cast_possible_truncation, reason = "engine kinds fit a byte")]
    let v = Value::from_ref(r, kind as u8);
    (v.to_bits() == bits).then_some(r)
}

/// Can `k` live in a table without an index? Its hash must be computable
/// natively, without side effects ([`Vm::key_hash_pure`]).
fn linear_key(k: Value) -> bool {
    k.as_int().is_some()
        || k.as_float().is_some()
        || Vm::is_str(k)
        || k == Value::TRUE
        || k == Value::FALSE
}

fn counts(len: u32, used: u32) -> u64 {
    u64::from(len) | u64::from(used) << 32
}

/// Entries capacity of a fresh table for `need` entries: a power of two with
/// room to spare, so a compacted table is not resized again right away.
/// Small tables grow fourfold (fewer rebuilds), big ones double (a smaller
/// index stays in cache).
fn cap_for(need: usize) -> usize {
    let room = if need < 1 << 12 {
        need * 2
    } else {
        need + need / 2
    };
    let cap = room.max(8).next_power_of_two();
    // At most the largest table under the object cap while `need` fits it
    // (its index, `2 * cap + 1` words, is the bigger object).
    if need <= MAX_CAP {
        cap.min(MAX_CAP)
    } else {
        cap
    }
}

/// `add_entry`'s `top` for a caller that cannot hand a request on.
const NOT_TOP: u64 = u64::MAX;

/// The largest dict table under the object cap.
pub(crate) const MAX_CAP: usize = mm_core::MAX_OBJECT_BYTES as usize / 32;

impl Vm {
    /// [`Vm::new_dict_hot`], out of line (`tests/hot_accessors.rs`).
    #[inline(never)]
    #[doc(hidden)]
    pub fn new_dict(&mut self) -> Result<Value, Raised> {
        self.new_dict_hot()
    }

    /// A new empty dict.
    pub(crate) fn new_dict_hot(&mut self) -> Result<Value, Raised> {
        self.new_dict_for(EMPTY_ROOM)
    }

    /// A new empty dict with room for `n` entries: inline up to
    /// `LINEAR_MAX`, else an indexed table of the next power of two.
    pub(crate) fn new_dict_for(&mut self, n: usize) -> Result<Value, Raised> {
        if n > LINEAR_MAX {
            return self.new_dict_indexed(n);
        }
        let empty = [Value::UNDEFINED; 2 * LINEAR_MAX];
        let r = {
            let res = self
                .heap
                .alloc_init(ty::DICT, 0, &empty[..2 * n.max(1)], &[0]);
            self.hx_hot(res)
        }?;
        Ok(Value::from_ref(r, ty::DICT as u8))
    }

    /// Builds a fresh namespace from unique interned keys in insertion
    /// order. No general dict lookup is needed: only a free index slot.
    pub(crate) fn dict_from_namespace(&mut self, pairs: &[[Value; 2]]) -> Result<Value, Raised> {
        let n = pairs.len();
        let used = u32::try_from(n).unwrap_or(u32::MAX);
        let counts = [counts(used, used)];
        let values = pairs.as_flattened();
        let r = if n <= LINEAR_MAX {
            let values = if n == 0 {
                &[Value::UNDEFINED; 2]
            } else {
                values
            };
            let res = self.heap.alloc_init(ty::DICT, 0, values, &counts);
            self.hx(res)?
        } else {
            let cap = n.next_power_of_two();
            let (entries, index) = self.dict_tables(cap)?;
            let res = self.heap.set_values(entries, 0, values);
            self.hx(res)?;
            let mut hashes = [0; crate::builtins::module_specs::MAX_ENTRIES];
            for (hash, &[k, _]) in hashes.iter_mut().zip(pairs) {
                // Interning filled the hash; no second pass over the text.
                *hash = self.key_hash(k)?;
            }
            let g = Geo::new(u32::try_from(cap).unwrap_or(u32::MAX));
            let res = self.heap.raw_words_mut(index);
            let Ok(words) = res else {
                return Err(self.err(T::SystemError, "malformed namespace index"));
            };
            for (e, &h) in hashes[..n].iter().enumerate() {
                let Some((slot, _)) = free_in(words, g, h) else {
                    return Err(self.err(T::SystemError, "full namespace index"));
                };
                set_islot(words, slot, g.word(h, u32::try_from(e).unwrap_or(u32::MAX)));
                words[cap + e] = h;
            }
            words[2 * cap] = u64::from(used);
            let res = self.heap.alloc_init(
                ty::DICT,
                0,
                &[
                    Value::from_ref(entries, ty::BUF as u8),
                    Value::from_ref(index, ty::RAW as u8),
                ],
                &counts,
            );
            self.hx(res)?
        };
        Ok(Value::from_ref(r, ty::DICT as u8))
    }

    /// A new empty indexed dict of `cap` entries. Globals dicts are indexed:
    /// their inline caches keep an entries buffer and check the version.
    pub(crate) fn new_dict_indexed(&mut self, cap: usize) -> Result<Value, Raised> {
        let cap = cap.max(8).next_power_of_two();
        let (entries, index) = self.dict_tables(cap)?;
        let r = {
            let res = self.heap.alloc_init(
                ty::DICT,
                0,
                &[
                    Value::from_ref(entries, ty::BUF as u8),
                    Value::from_ref(index, ty::RAW as u8),
                ],
                &[0],
            );
            self.hx_hot(res)
        }?;
        Ok(Value::from_ref(r, ty::DICT as u8))
    }

    /// Empty entries and index tables for `cap` (a power of two) entries.
    fn dict_tables(&mut self, cap: usize) -> Result<(Ref, Ref), Raised> {
        Ok((self.dict_entries_table(cap)?, self.dict_index_table(cap)?))
    }

    /// An empty entries table for `cap` entries.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn dict_entries_table(&mut self, cap: usize) -> Result<Ref, Raised> {
        // Charged as the copy or rehash that fills it (docs/spec.md §5).
        if cap > 8 {
            self.burn_result(cap * 16, false);
        }
        self.alloc_buf(2 * cap)
    }

    /// An empty index table for `cap` entries.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn dict_index_table(&mut self, cap: usize) -> Result<Ref, Raised> {
        if cap > 8 {
            self.burn_result(cap * 8, false);
        }
        let n = u32::try_from(2 * cap + 1).map_err(|_| self.err(T::MemoryError, ""))?;
        let res = self.heap.alloc(ty::RAW, 0, 0, n);
        self.hx_hot(res)
    }

    /// [`Vm::dv_hot`], out of line (`tests/hot_accessors.rs`).
    #[inline(never)]
    pub(crate) fn dv(&self, r: Ref) -> Option<Dv> {
        self.dv_hot(r)
    }

    /// The storage of dict `r`.
    #[inline]
    pub(crate) fn dv_hot(&self, r: Ref) -> Option<Dv> {
        let (hdr, w) = self.heap.object_words(r).ok()?;
        let (&c, vals) = w.split_last()?;
        // Verified but mutated bytecode can hand a dict op another object
        // (libFuzzer vm_bytecode F4: `DICT_INSERT` into a list, whose one
        // value slot read as a linear table that never got an index, so
        // every store scanned all entries). Every dict has room for an
        // index ref, so a linear table holds at most `LINEAR_MAX` entries.
        if hdr.type_id() != ty::DICT || vals.len() < 2 {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, reason = "the two halves")]
        let (len, used) = (c as u32, (c >> 32) as u32);
        let globals = hdr.flags() & crate::vm::GLOBALS_FLAG != 0;
        if let Some(entries) = ref_of_kind(*vals.first()?, ty::BUF) {
            let index = vals.get(1).and_then(|&b| ref_of_kind(b, ty::RAW));
            Some(Dv {
                entries,
                index,
                inline: 0,
                len,
                used,
                globals,
            })
        } else {
            Some(Dv {
                entries: r,
                index: None,
                inline: u32::try_from(vals.len() / 2).ok()?,
                len,
                used,
                globals,
            })
        }
    }

    /// Writes the counters of dict `r`.
    fn set_counts(&mut self, r: Ref, len: u32, used: u32) {
        if let Ok(raws) = self.heap.raw_words_mut(r)
            && let Some(c) = raws.last_mut()
        {
            *c = counts(len, used);
        }
    }

    /// Entry room of a table without an index.
    fn linear_room(&self, dv: &Dv) -> u32 {
        if dv.inline > 0 {
            dv.inline
        } else {
            self.obj_len_hot(dv.entries) / 2
        }
    }

    /// A call's `**` spread into its keyword dict `d` raised `MemoryError`
    /// after it had put in `n` keys, each new to `d` and so its last `n`
    /// entries: takes them out again, so the spread's rerun after a
    /// collection finds `d` as it did. Out of the dispatch loop, which the
    /// spread's insert loop is in.
    #[cold]
    #[inline(never)]
    pub(crate) fn kwargs_unput(&mut self, d: Value, n: usize) {
        self.burn(n as u64);
        for _ in 0..n {
            self.dict_pop_last(d);
        }
    }

    /// Number of live entries of a dict.
    #[inline(never)]
    pub(crate) fn dict_len(&self, d: Value) -> usize {
        d.as_obj()
            .and_then(|r| self.dv_hot(r))
            .map_or(0, |v| v.len as usize)
    }

    /// Entries used (live and deleted), the bound for iteration.
    #[inline(never)]
    pub(crate) fn dict_used(&self, d: Value) -> usize {
        d.as_obj()
            .and_then(|r| self.dv(r))
            .map_or(0, |v| v.used as usize)
    }

    /// The entries buffer of an indexed dict (for globals inline caches).
    pub(crate) fn dict_entries(&self, d: Value) -> Option<Ref> {
        let dv = self.dv_hot(d.as_obj()?)?;
        dv.index.map(|_| dv.entries)
    }

    /// Entry `i`: `(key, value)`, or `None` if deleted or out of range.
    #[inline(never)]
    pub(crate) fn dict_entry(&self, d: Value, i: usize) -> Option<(Value, Value)> {
        let e = self.dv_hot(d.as_obj()?)?.entries;
        let i = u32::try_from(i).ok()?;
        let k = self.heap.get(e, 2 * i).ok()?;
        if k == Value::UNDEFINED {
            return None;
        }
        Some((k, self.slot_hot(e, 2 * i + 1)))
    }

    /// Entry storage and its used slot bound, including deleted pairs.
    /// Valid only while no mutation or collection can change the storage.
    pub(crate) fn dict_items_buf(&self, d: Value) -> Option<(Ref, u32)> {
        let dv = self.dv_hot(d.as_obj()?)?;
        Some((
            dv.entries,
            dv.used.min(self.obj_len_hot(dv.entries) / 2) * 2,
        ))
    }

    /// Number of pairs `dict_items_vec` returns, counted without copying.
    pub(crate) fn dict_live_len(&self, d: Value) -> usize {
        let Some(dv) = d.as_obj().and_then(|r| self.dv(r)) else {
            return 0;
        };
        let w = self.heap.slot_words(dv.entries).unwrap_or(&[]);
        let w = w.get(..2 * dv.used as usize).unwrap_or(w);
        w.as_chunks::<2>()
            .0
            .iter()
            .filter(|[k, _]| Value::from_bits(*k).unwrap_or(Value::UNDEFINED) != Value::UNDEFINED)
            .count()
    }

    /// [`Vm::dict_items_vec`] for a caller that stores every pair, charged
    /// one unit per pair (docs/spec.md §5).
    pub(crate) fn dict_items_charged(&mut self, d: Value) -> Vec<(Value, Value)> {
        let items = self.dict_items_vec(d);
        if items.len() >= 8 {
            self.burn(items.len() as u64);
        }
        items
    }

    /// Live keys in order, read in place (nothing copied, so a dict as
    /// large as the memory limit allows costs no buffer).
    pub(crate) fn dict_keys_in_place(&self, d: Value) -> impl Iterator<Item = Value> + '_ {
        let words = self
            .dict_items_buf(d)
            .and_then(|(e, n)| {
                let w = self.heap.slot_words(e).ok()?;
                Some(w.get(..n as usize).unwrap_or(w))
            })
            .unwrap_or(&[]);
        words
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[k, _]| Value::from_bits(*k).unwrap_or(Value::UNDEFINED))
            .filter(|&k| k != Value::UNDEFINED)
    }

    /// Live `(key, value)` pairs in order.
    #[doc(hidden)]
    pub fn dict_items_vec(&self, d: Value) -> Vec<(Value, Value)> {
        let Some(dv) = d.as_obj().and_then(|r| self.dv(r)) else {
            return Vec::new();
        };
        let kvs = self.values_of(dv.entries, 2 * dv.used as usize);
        // (A restored snapshot's counts are not trusted.)
        let mut out = Vec::with_capacity((dv.len as usize).min(kvs.len() / 2));
        for &[k, v] in kvs.as_chunks::<2>().0 {
            if k != Value::UNDEFINED {
                out.push((k, v));
            }
        }
        out
    }

    /// After a change to the keys of dict `d`: if it is some code's
    /// globals, the global inline caches are stale.
    #[inline]
    fn globals_changed(&mut self, d: Value, r: Ref) {
        if d == self.code.globals
            || self
                .heap
                .header(r)
                .is_ok_and(|h| h.flags() & crate::vm::GLOBALS_FLAG != 0)
        {
            self.code.gver = self.code.gver.wrapping_add(1);
        }
    }

    /// Bumps the version of an indexed dict (tables without an index have
    /// none: they never hold globals).
    fn bump_version(&mut self, d: Value, r: Ref) {
        self.bump_own_version(r);
        self.globals_changed(d, r);
    }

    /// [`Vm::bump_version`] for a deletion, which leaves the entries table
    /// in place: global inline caches stay valid, as their fast paths
    /// treat a deleted entry (`UNDEFINED`) as a miss.
    fn bump_own_version(&mut self, r: Ref) {
        let Some(index) = self.dv_hot(r).and_then(|v| v.index) else {
            return;
        };
        if let Ok(words) = self.heap.raw_words_mut(index)
            && let Some(x) = words.last_mut()
        {
            *x = x.wrapping_add(1);
        }
    }

    // ------------------------------------------------------------ hash

    /// Python's `hash(v)`; `TypeError` for unhashable values. Hashing
    /// charges one unit per tuple item and per 64 bytes of bytes (and of a
    /// str whose hash is not cached yet), and
    /// visits at most [`WALK`] tuples: past that (`t = (t, t)` nested 60
    /// deep is 2^60 visits) it hands off to the prelude twin, which hashes
    /// each distinct tuple once, as CPython's cached tuple hashes do, and
    /// parks (docs/spec.md §5).
    pub(crate) fn hash(&mut self, v: Value) -> Result<i64, Raised> {
        let mut left = WALK;
        self.hash_depth(v, 0, &mut left)
    }

    fn hash_depth(&mut self, v: Value, depth: u32, left: &mut u32) -> Result<i64, Raised> {
        if let Some(i) = v.as_int() {
            return Ok(hash_int(i));
        }
        if let Some(f) = v.as_float() {
            return Ok(hash_float(f));
        }
        if Vm::is_str(v) {
            let r = v.as_str_ref();
            if r.is_some_and(|r| !self.heap.str_hashed(r)) {
                // A first hash reads the whole text: byte work.
                self.burn_bytes(self.str_bytes(v).len());
            }
            let h = r
                .and_then(|r| self.heap.str_hash_mut(r).ok())
                .unwrap_or(0)
                .cast_signed();
            return Ok(if h == -1 { -2 } else { h });
        }
        if let Some(i) = self.int_of(v) {
            return Ok(hash_int(i));
        }
        if Vm::is_heap_int(v) {
            // Read in place, a unit per 32 bytes; in a tuple, also that
            // many visits of the walk's budget.
            let (neg, mag) = self.heap_int_mag(v);
            let units = mag.len().div_ceil(4) as u64 / 8;
            *left = left.saturating_sub(u32::try_from(units).unwrap_or(u32::MAX));
            let h = crate::bigint::hash_le(neg, mag);
            self.burn(units);
            return Ok(h);
        }
        if let Some((re, im)) = self.complex_of(v) {
            return Ok(crate::complex::hash(re, im));
        }
        if self.type_of(v) == T::frozenset {
            self.burn(self.set_len(v) as u64);
            return Ok(self.frozenset_hash(v));
        }
        if Vm::is_bytes(v) {
            self.burn_bytes(self.bytes_data(v).len());
            let h = mm_core::hash_bytes(self.bytes_data(v)).cast_signed();
            return Ok(if h == -1 { -2 } else { h });
        }
        if v == Value::NONE {
            // CPython 3.12+ hashes `None` to a constant.
            return Ok(0xFCA8_6420);
        }
        let t = self.type_of(v);
        // A slice of slices or a method of methods nests as deep as a
        // tuple may.
        let deep = |vm: &mut Vm| vm.err(T::RecursionError, "maximum recursion depth exceeded");
        if matches!(t, T::range | T::slice) {
            if depth > MAX_DEPTH {
                return Err(deep(self));
            }
            // CPython hashes a range as `(len, start, step)` with `None`
            // for what does not matter, and a slice as its three parts
            // (xxHash lanes without the length term).
            let parts = if t == T::range {
                let n = self.range_len(v);
                let (start, _, step) = self.range_parts(v);
                let n = self.new_int(i64::try_from(n).unwrap_or(i64::MAX))?;
                let start = if self.range_len(v) == 0 {
                    Value::NONE
                } else {
                    self.new_int(start)?
                };
                let step = if self.range_len(v) < 2 {
                    Value::NONE
                } else {
                    self.new_int(step)?
                };
                [n, start, step]
            } else {
                [self.vslot(v, 0), self.vslot(v, 1), self.vslot(v, 2)]
            };
            let mut acc = XX_SEED;
            for p in parts {
                acc = xx_lane(acc, self.hash_depth(p, depth + 1, left)?);
            }
            return Ok(xx_finish(acc, (t == T::range).then_some(3)));
        }
        if v.is_obj_kind(ty::TUPLE as u8) {
            if depth > MAX_DEPTH {
                return Err(self.err(
                    T::RecursionError,
                    "maximum recursion depth exceeded while hashing a tuple",
                ));
            }
            // The budget counts the items of every tuple walked, so one
            // call hashes at most `WALK`; a longer tuple is hashed a slice
            // per call by the prelude's `_thash` (`pl_hash_tuple`).
            let n = self.tuple_len(v);
            let k = u32::try_from(n).unwrap_or(u32::MAX).saturating_add(1);
            if *left < k {
                return Err(self.need_py());
            }
            *left -= k;
            if n >= 8 || depth > 0 {
                self.burn(n as u64);
            }
            let mut acc = XX_SEED;
            for i in 0..n {
                if *left == 0 {
                    // Big ints spent the budget.
                    return Err(self.need_py());
                }
                let x = self.vslot(v, u32::try_from(i).unwrap_or(0));
                acc = xx_lane(acc, self.hash_depth(x, depth + 1, left)?);
            }
            return Ok(xx_finish(acc, Some(n as u64)));
        }
        if let Some(c) = self.user_class(v)
            && self.uflags(v) & crate::class::f::HASH != 0
        {
            let k = self.dn(Dn::Hash)?;
            if self.class_lookup(c, k) == Some(Value::NONE) {
                let msg = alloc::format!("unhashable type: '{}'", self.type_name(v));
                return Err(self.err(T::TypeError, &msg));
            }
            return Err(self.need_py());
        }
        if let Some(b) = self.backing(v) {
            return self.hash_depth(b, depth + 1, left);
        }
        if matches!(
            t,
            T::list
                | T::dict
                | T::set
                | T::dict_keys
                | T::dict_values
                | T::dict_items
                | T::bytearray
        ) {
            return Err(self.err(
                T::TypeError,
                &alloc::format!("unhashable type: '{}'", t.name()),
            ));
        }
        let id_hash = |v: Value| {
            let bits = v.to_bits();
            ((bits >> 4) ^ (bits << 20)).cast_signed() >> 2
        };
        if matches!(v.obj_kind().map(u16::from), Some(ty::METHOD | ty::BOUND)) {
            // CPython's `meth_hash`: the receiver's identity with the
            // function's hash, so each `obj.f` made hashes alike.
            if depth > MAX_DEPTH {
                return Err(deep(self));
            }
            let f = self.hash_depth(self.vslot(v, 1), depth + 1, left)?;
            let h = id_hash(self.vslot(v, 0)) ^ f;
            return Ok(if h == -1 { -2 } else { h });
        }
        Ok(id_hash(v))
    }

    // ------------------------------------------------------ equality

    /// `a == b` for builtin values; containers compare element-wise. User
    /// `__eq__` methods need Python code ([`Vm::need_py`]).
    pub(crate) fn eq_values(&mut self, a: Value, b: Value) -> Result<bool, Raised> {
        let mut left = WALK;
        let r = self.eq_hard(a, b, 0, &mut left);
        self.walked(left);
        match r {
            Ok(r) => Ok(r),
            Err(Hard::Py) => Err(self.need_py()),
            Err(Hard::Deep) => Err(self.err(
                T::RecursionError,
                "maximum recursion depth exceeded in comparison",
            )),
        }
    }

    /// `a == b` as `PyObject_RichCompareBool` decides it for containers:
    /// identity first (so a shared NaN is found), then [`Vm::eq_values`].
    pub(crate) fn eq_elem(&mut self, a: Value, b: Value) -> Result<bool, Raised> {
        if a == b {
            return Ok(true);
        }
        self.eq_values(a, b)
    }

    /// Charges a walk's visits after its first, one fuel unit each.
    pub(crate) fn walked(&mut self, left: u32) {
        self.walked_of(WALK, left);
    }

    /// [`Vm::walked`] for a walk that started with `budget` visits.
    pub(crate) fn walked_of(&mut self, budget: u32, left: u32) {
        let used = u64::from(budget.saturating_sub(left)) + self.limits.text_over.take();
        if used > 1 {
            self.burn(used - 1);
        }
    }

    /// Matches dict `a`'s entries from entry `e` on against dict `b`
    /// (`b[k] == v` for each key `k` and value `v`, looked up with the
    /// stored hash), inside a walk at `depth` with `left` visits. Returns
    /// the entry it stopped at and `Ok(true)` if all matched, `Ok(false)`
    /// if that entry does not, `Err` if only Python can decide it.
    pub(crate) fn dict_match_from(
        &self,
        a: Value,
        b: Value,
        mut e: u32,
        depth: u32,
        left: &mut u32,
    ) -> (u32, Result<bool, Hard>) {
        let (Some(da), Some(rb)) = (a.as_obj().and_then(|r| self.dv(r)), b.as_obj()) else {
            return (e, Ok(false));
        };
        while e < da.used {
            let k = self.slot(da.entries, 2 * e);
            if k != Value::UNDEFINED {
                // One visit per entry, found by identity or not; the twin
                // takes the entry the budget ran out at.
                let Some(rest) = left.checked_sub(1) else {
                    return (e, Err(Hard::Py));
                };
                *left = rest;
                let v = self.slot(da.entries, 2 * e + 1);
                let h = match da.index {
                    Some(index) => {
                        let words = self.heap.raw_words(index).unwrap_or(&[]);
                        words.get(words.len() / 2 + e as usize).copied()
                    }
                    None => self.key_hash_pure(k),
                };
                let Some(h) = h else {
                    return (e, Err(Hard::Py));
                };
                let r = match self.probe_with(rb, k, h, depth, left, &mut |_, _| {}) {
                    Ok((_, Some(f))) => match self.dict_entry_at(b, f) {
                        Some((_, w)) if v == w => Ok(true),
                        Some((_, w)) => self.eq_hard(v, w, depth + 1, left),
                        None => Ok(false),
                    },
                    Ok((_, None)) => Ok(false),
                    Err(h) => Err(h),
                };
                if r != Ok(true) {
                    return (e, r);
                }
            }
            e += 1;
        }
        (e, Ok(true))
    }

    /// `str == str` for the dispatch loop's fast path: `None` when the test
    /// would read 64 bytes or more (`Heap::str_eq_short`), which the
    /// comparison walk then decides and charges.
    #[inline]
    pub(crate) fn str_eq_short(&self, a: Value, b: Value) -> Option<bool> {
        if a == b {
            return Some(true);
        }
        let (Some(ra), Some(rb)) = (a.as_str_ref(), b.as_str_ref()) else {
            return Some(false);
        };
        self.heap.str_eq_short(ra, rb)
    }

    /// Are `str`s `a` and `b` equal, and how many bytes did the test
    /// compare (`Heap::str_eq_n`)?
    pub(crate) fn str_eq_n(&self, a: Value, b: Value) -> (bool, usize) {
        let (Some(ra), Some(rb)) = (a.as_str_ref(), b.as_str_ref()) else {
            return (false, 0);
        };
        self.heap.str_eq_n(ra, rb).unwrap_or((false, 0))
    }

    /// The value of an int, bool or float as `f64`.
    pub(crate) fn num_f64(&self, v: Value) -> Option<f64> {
        if let Some(f) = v.as_float() {
            return Some(f);
        }
        #[allow(clippy::cast_precision_loss, reason = "Python int to float conversion")]
        self.int_of(v).map(|i| i as f64)
    }

    // ------------------------------------------------------- lookup

    /// Hash of a dict key as stored (Python hash bits): `str` and int
    /// keys natively, anything else through [`Vm::hash_as`].
    #[inline]
    pub(crate) fn key_hash(&mut self, k: Value) -> Result<u64, Raised> {
        if Vm::is_str(k)
            && let Some(r) = k.as_str_ref()
            && let Ok(h) = self.heap.str_hash_mut(r)
        {
            return Ok(str_key_hash(h));
        }
        if let Some(i) = k.as_int() {
            return Ok(hash_int(i).cast_unsigned());
        }
        self.hash_as(k, "dict key")
    }

    /// `hash(k)` for a container key; CPython 3.14 names the container in
    /// the error: "cannot use 'list' as a dict key (unhashable type: 'list')".
    pub(crate) fn hash_as(&mut self, k: Value, what: &str) -> Result<u64, Raised> {
        if let Ok(h) = self.hash(k) {
            Ok(h.cast_unsigned())
        } else {
            let exc = self.exec.exc;
            if self.exc_type(exc) != T::TypeError {
                return Err(Raised);
            }
            // Refused memory for the inner text, the `MemoryError` is
            // raised: a default dropped it and the detail with it.
            let inner = self.exc_str(exc)?;
            let msg = alloc::format!("cannot use '{}' as a {what} ({inner})", self.type_name(k));
            Err(self.err(T::TypeError, &msg))
        }
    }

    /// Hash without raising or running Python code: `Some` for every
    /// [`linear_key`], equal to what `key_hash` gives.
    #[inline]
    pub(crate) fn key_hash_pure(&self, k: Value) -> Option<u64> {
        if Vm::is_str(k) {
            return Some(str_key_hash(self.heap.str_hash(k.as_str_ref()?).ok()?));
        }
        if let Some(i) = k.as_int() {
            return Some(hash_int(i).cast_unsigned());
        }
        if let Some(f) = k.as_float() {
            return Some(hash_float(f).cast_unsigned());
        }
        if k == Value::TRUE || k == Value::FALSE {
            return Some(hash_int(i64::from(k == Value::TRUE)).cast_unsigned());
        }
        None
    }

    /// Finds `k`: `(index slot, entry index or None)`; `Err` if a key
    /// comparison needs Python code.
    fn probe(&self, d: Ref, k: Value, h: u64) -> Result<(u32, Option<u32>), Hard> {
        let mut left = WALK;
        let r = self.probe_with(d, k, h, 0, &mut left, &mut |_, _| {});
        // Uncharged: no visits past `left` are left for a later walk.
        if left == 0 {
            self.limits.text_over.set(0);
        }
        r
    }

    /// [`Vm::probe`] charging the slots it walked past the first eight, for
    /// lookups a native loop makes (`dict_has_hashed`, `dict_del`).
    fn probe_charged(&mut self, d: Ref, k: Value, h: u64) -> Result<(u32, Option<u32>), Hard> {
        let mut left = WALK;
        let r = self.probe_with(d, k, h, 0, &mut left, &mut |_, _| {});
        if left != WALK {
            self.walked(left);
        }
        r
    }

    /// `probe` inside a walk at `depth` with `left` visits, reporting every
    /// entry whose hash matches and whose key compares only in Python to
    /// `undecided` (then going on as if unequal).
    fn probe_with(
        &self,
        d: Ref,
        k: Value,
        h: u64,
        depth: u32,
        left: &mut u32,
        undecided: &mut dyn FnMut(u32, Value),
    ) -> Result<(u32, Option<u32>), Hard> {
        match self.dv_hot(d) {
            Some(dv) => self.probe_dv(dv, k, h, depth, left, undecided),
            None => Ok((0, None)),
        }
    }

    /// `probe_with` on storage already read.
    #[inline]
    fn probe_dv(
        &self,
        dv: Dv,
        k: Value,
        h: u64,
        depth: u32,
        left: &mut u32,
        undecided: &mut dyn FnMut(u32, Value),
    ) -> Result<(u32, Option<u32>), Hard> {
        self.probe_val(dv, k, h, depth, left, undecided)
            .map(|(i, e, _)| (i, e))
    }

    /// `probe_dv`, also returning the value of the entry found (the bits
    /// read with the key, so a lookup needs no further access).
    fn probe_val(
        &self,
        dv: Dv,
        k: Value,
        h: u64,
        depth: u32,
        left: &mut u32,
        undecided: &mut dyn FnMut(u32, Value),
    ) -> Result<(u32, Option<u32>, u64), Hard> {
        self.probe_from::<false>(dv, k, h, depth, left, undecided, None, &mut None)
    }

    /// [`Vm::probe_val`] that spends a visit of `left` per 8 slots past
    /// the first, deleted ones included, so a long chain is charged as it
    /// is walked. Out of visits, or just past a key only Python can
    /// compare, it stops with `Err(Hard::Py)` and its place in `at`, from
    /// which a caller can go on (the prelude's `_dfind`) as `from`.
    /// `RESUME` false (every native lookup) stops only when out of
    /// visits, and starts at the hash's first slot.
    #[allow(clippy::too_many_arguments, reason = "a lookup's state")]
    #[inline]
    fn probe_from<const RESUME: bool>(
        &self,
        dv: Dv,
        k: Value,
        h: u64,
        depth: u32,
        left: &mut u32,
        undecided: &mut dyn FnMut(u32, Value),
        from: Option<(usize, u64, u64)>,
        at: &mut Option<(usize, u64, u64)>,
    ) -> Result<(u32, Option<u32>, u64), Hard> {
        let Some(index) = dv.index else {
            let from = from.filter(|_| RESUME).map_or(0, |(_, _, n)| n);
            return self.scan::<RESUME>(dv, k, h, depth, left, undecided, from, at);
        };
        let words = self.heap.raw_words(index).unwrap_or(&[]);
        let kvs = self.heap.slot_words(dv.entries).unwrap_or(&[]);
        let cap = u32::try_from(words.len() / 2).unwrap_or(0);
        if cap == 0 {
            return Ok((0, None, 0));
        }
        let g = Geo::new(cap);
        let mut deferred = 0;
        let (mut i, mut perturb, mut n) = match from {
            #[allow(clippy::cast_possible_truncation, reason = "masked")]
            Some((i, p, n)) if RESUME => ((i as u32) & g.mask, p, n),
            _ => (g.start(h), h, 0),
        };
        let tag = g.tag(h);
        let mut first_free = None;
        let val = |e: u32| kvs.get(2 * e as usize + 1).copied().unwrap_or(0);
        let r = 'walk: {
            while n <= u64::from(g.steps()) {
                let w = islot(words, i);
                if w == 0 {
                    if deferred > 0 {
                        break 'walk Err(Hard::Py);
                    }
                    break 'walk Ok((first_free.unwrap_or(i), None, 0));
                }
                if w == DELETED {
                    if first_free.is_none() {
                        first_free = Some(i);
                    }
                } else if w & !g.emask == tag {
                    let e = (w & g.emask) - 1;
                    let kb = kvs.get(2 * e as usize).copied().unwrap_or(0);
                    if kb == k.to_bits() {
                        break 'walk Ok((i, Some(e), val(e)));
                    }
                    if words.get((cap + e) as usize) == Some(&h) {
                        let key = Value::from_bits(kb).unwrap_or(Value::UNDEFINED);
                        match self.key_eq(key, k, depth + 1, left) {
                            Ok(true) => break 'walk Ok((i, Some(e), val(e))),
                            Ok(false) => {}
                            Err(Hard::Deep) => break 'walk Err(Hard::Deep),
                            Err(Hard::Py) => {
                                deferred += 1;
                                undecided(e, key);
                            }
                        }
                    }
                }
                i = g.next(i, &mut perturb);
                n += 1;
                // Every 8 slots past the free runs' worth spend a visit. A
                // native lookup (not `RESUME`) is charged them when it ends
                // and never gives up on them: many of its callers have no
                // Python twin to go on, and a long chain's answer is the
                // walk's end, as before slots were counted.
                if RESUME && n % 8 == 0 && n > FREE_SLOTS {
                    if *left == 0 || deferred >= PY_CHUNK {
                        *at = Some((i as usize, perturb, n));
                        break 'walk Err(Hard::Py);
                    }
                    *left -= 1;
                }
                // Past a key only Python can compare a resumable walk
                // stops: it goes on from here after the compare, and sees
                // what the compare changed, as CPython's lookup does.
                if RESUME && deferred > 0 {
                    *at = Some((i as usize, perturb, n));
                    break 'walk Err(Hard::Py);
                }
            }
            if deferred > 0 {
                break 'walk Err(Hard::Py);
            }
            Ok((first_free.unwrap_or(0), None, 0))
        };
        if !RESUME && n > FREE_SLOTS {
            // Visits past `left` are kept, as a long text's are
            // (`text_over`), for [`Vm::walked_of`] to charge: capped at
            // `left`, a native loop of long lookups was one step.
            let (slots, l) = ((n / 8).saturating_sub(FREE_SLOTS / 8), u64::from(*left));
            if slots > l {
                self.limits
                    .text_over
                    .set(self.limits.text_over.get().saturating_add(slots - l));
            }
            *left = u32::try_from(l.saturating_sub(slots)).unwrap_or(0);
        }
        r
    }

    /// `probe_with` for a table without an index: a scan of the entries
    /// from entry `from`, with each key's hash computed natively (every
    /// key is a [`linear_key`]). The slot it returns is the entry index.
    /// `RESUME` stops past a key only Python can compare, the next entry
    /// in `at`, as [`Vm::probe_from`] does.
    #[allow(clippy::too_many_arguments, reason = "a lookup's state")]
    fn scan<const RESUME: bool>(
        &self,
        dv: Dv,
        k: Value,
        h: u64,
        depth: u32,
        left: &mut u32,
        undecided: &mut dyn FnMut(u32, Value),
        from: u64,
        at: &mut Option<(usize, u64, u64)>,
    ) -> Result<(u32, Option<u32>, u64), Hard> {
        let kvs = self.heap.slot_words(dv.entries).unwrap_or(&[]);
        let mut deferred = false;
        // Only `RESUME` starts past entry 0: the plain walk, every native
        // lookup's, keeps the zip of e54f65f (a `skip` costs it 6 M Ir on
        // the json bench).
        let start = if RESUME {
            usize::try_from(from).unwrap_or(usize::MAX)
        } else {
            0
        };
        let pairs = kvs.as_chunks::<2>().0.get(start..).unwrap_or(&[]);
        let first = u32::try_from(start).unwrap_or(u32::MAX);
        for (e, &[kb, vb]) in (first..dv.used).zip(pairs) {
            if kb == k.to_bits() {
                return Ok((e, Some(e), vb));
            }
            let Some(key) = Value::from_bits(kb) else {
                continue;
            };
            if key == Value::UNDEFINED || self.key_hash_pure(key) != Some(h) {
                continue;
            }
            match self.key_eq(key, k, depth + 1, left) {
                Ok(true) => return Ok((e, Some(e), vb)),
                Ok(false) => {}
                Err(Hard::Deep) => return Err(Hard::Deep),
                Err(Hard::Py) => {
                    deferred = true;
                    undecided(e, key);
                    if RESUME {
                        *at = Some((0, 0, u64::from(e) + 1));
                        return Err(Hard::Py);
                    }
                }
            }
        }
        if deferred {
            return Err(Hard::Py);
        }
        Ok((dv.used, None, 0))
    }

    /// Key equality once the hashes match: two `str`s compare natively.
    #[inline(never)]
    fn key_eq(&self, key: Value, k: Value, depth: u32, left: &mut u32) -> Result<bool, Hard> {
        if Vm::is_str(key)
            && Vm::is_str(k)
            && let (Some(a), Some(b)) = (key.as_str_ref(), k.as_str_ref())
        {
            // One visit of the walk's budget, as `eq_hard` charges.
            let Some(rest) = left.checked_sub(1) else {
                return Err(Hard::Py);
            };
            let (eq, n) = self.heap.str_eq_n(a, b).unwrap_or((false, 0));
            *left = rest;
            self.spend_text(left, n);
            return Ok(eq);
        }
        self.eq_hard(key, k, depth, left)
    }

    /// Maps a probe failure to an exception.
    fn hard(&mut self, h: Hard) -> Raised {
        match h {
            Hard::Py => self.need_py(),
            Hard::Deep => self.err(
                T::RecursionError,
                "maximum recursion depth exceeded in comparison",
            ),
        }
    }

    /// For the prelude's lookups of keys with Python `__hash__`/`__eq__`
    /// (`_dfind`), CPython's lookup a key only Python can compare at a
    /// time: the entry of `k` (hash `h`) if the walk finds it natively, -1
    /// if it is absent, else the next such key with the place past it
    /// ([`Vm::probe_key`]). `at` is the place the last call handed out,
    /// after Python compared its key (`eq`, the compare's truth): a
    /// compare that left a table other than the place's, or another key in
    /// its entry, starts the walk again (CPython's `compare_generic`);
    /// else an equal key is found, and an unequal one goes on from the
    /// place, past what the compare inserted or deleted.
    pub(crate) fn dict_probe_py(
        &mut self,
        d: Value,
        k: Value,
        h: u64,
        at: Value,
        eq: bool,
    ) -> Result<Value, Raised> {
        let Some(dv) = d
            .as_obj()
            .filter(|_| d.is_obj_kind(ty::DICT as u8))
            .and_then(|r| self.dv(r))
        else {
            return Err(self.err(T::TypeError, "expected a dict"));
        };
        let table = self.vslot(d, 1);
        let prev = at;
        let place = self.probe_place(at, table).filter(|&(e, key, ..)| {
            e < 0
                || usize::try_from(e)
                    .ok()
                    .and_then(|e| self.dict_entry(d, e))
                    .is_some_and(|(x, _)| x == key)
        });
        if eq && let Some((e, ..)) = place {
            return self.new_int(e);
        }
        let mut cand = None;
        let mut left = WALK;
        let mut at = None;
        let found = self.probe_from::<true>(
            dv,
            k,
            h,
            0,
            &mut left,
            &mut |e, key| cand = Some((i64::from(e), key)),
            place.map(|(_, _, p, _)| p),
            &mut at,
        );
        self.walked(left);
        match found {
            Ok((_, Some(e), _)) => self.new_int(i64::from(e)),
            Ok((_, None, _)) => Ok(Value::int(-1).unwrap_or(Value::NONE)),
            Err(Hard::Deep) => Err(self.hard(Hard::Deep)),
            Err(Hard::Py) => self.probe_key(cand, at, table, None, prev),
        }
    }

    /// Inserts `k` (hash `h`, known absent) without comparing keys.
    pub(crate) fn dict_insert_new(
        &mut self,
        d: Value,
        k: Value,
        h: u64,
        v: Value,
    ) -> Result<(), Raised> {
        let Some(r) = d.as_obj() else { return Ok(()) };
        let Some(dv) = self.dv(r) else { return Ok(()) };
        self.add_entry(d, r, dv, k, h, v, None, NOT_TOP)
    }

    /// The prelude's `_dict_insert`: [`Vm::dict_insert_new`], except that
    /// a full table is first rebuilt without `k`, past a step's work in
    /// steps (a request); `false` then, and the twin inserts again into
    /// the room the rebuild left, so `k` is neither hashed nor compared
    /// again (CPython's `insertdict` resizes, then takes a free slot).
    pub(crate) fn dict_insert_twin(
        &mut self,
        d: Value,
        k: Value,
        h: u64,
        v: Value,
    ) -> Result<bool, Raised> {
        let Some(r) = d.as_obj() else { return Ok(true) };
        let Some(dv) = self.dv(r) else {
            return Ok(true);
        };
        if !self.has_room(&dv, k) {
            let budget = u64::from(dv.used).saturating_add(crate::nstep::STEP_WORK);
            if let Some((e, i, at, n)) =
                self.dict_resize(d, r, dv.len as usize + 1, !linear_key(k), budget)?
            {
                let src = self.alloc_tuple(&[])?;
                let tables = (
                    Value::from_ref(e, ty::BUF as u8),
                    Value::from_ref(i, ty::RAW as u8),
                    at,
                    n,
                );
                let prog = crate::set::phase(crate::set::act::KEYS, 0, 1, 2);
                self.bulk_with(&[d, src, v], prog, crate::set::res::NONE, tables)?;
                return Ok(false);
            }
        }
        self.dict_insert_new(d, k, h, v)?;
        Ok(true)
    }

    /// Can `dv` take one more entry with key `k` as it is?
    fn has_room(&self, dv: &Dv, k: Value) -> bool {
        match dv.index {
            Some(i) => (dv.used as usize) < self.heap.raw_words(i).map_or(0, |w| w.len() / 2),
            None => linear_key(k) && dv.used < self.linear_room(dv),
        }
    }

    /// Adds key `k` (hash `h`, known absent) of dict `r` (storage `dv`),
    /// growing or indexing the table first if needed; `slot` is the free
    /// index slot a probe found, if one did.
    /// Unless `top` is [`NOT_TOP`] (the caller can hand a request on,
    /// whose value is then register `top` of [`Vm::bulk_grow_top`]), a
    /// table of
    /// [`crate::set::GROW_STEPS`] live entries or more grows in steps
    /// instead.
    #[allow(clippy::too_many_arguments, reason = "the probe's results")]
    #[inline(never)]
    fn add_entry(
        &mut self,
        d: Value,
        r: Ref,
        mut dv: Dv,
        k: Value,
        h: u64,
        v: Value,
        mut slot: Option<u32>,
        top: u64,
    ) -> Result<(), Raised> {
        // An indexed table checks its room in the same access that writes
        // the index.
        if let Some(index) = dv.index
            && self.dict_put(d, r, dv, index, slot, k, h, v)
        {
            return Ok(());
        }
        if dv.index.is_some() || !self.has_room(&dv, k) {
            if top != NOT_TOP
                && dv.len as usize >= crate::set::GROW_STEPS
                && self.grow_in_steps(cap_for(dv.len as usize + 1) * 32)
            {
                return self.bulk_grow_top(d, k, v, top);
            }
            // A rebuild past a step's work goes on in steps.
            let budget = if top == NOT_TOP {
                u64::MAX
            } else {
                u64::from(dv.used).saturating_add(crate::nstep::STEP_WORK)
            };
            if let Some((e, i, at, n)) =
                self.dict_resize(d, r, dv.len as usize + 1, !linear_key(k), budget)?
            {
                let src = self.alloc_tuple_hot(&[k])?;
                let tables = (
                    Value::from_ref(e, ty::BUF as u8),
                    Value::from_ref(i, ty::RAW as u8),
                    at,
                    n,
                );
                let prog = crate::set::phase(crate::set::act::KEYS, 0, 1, 2);
                return self.bulk_with(&[d, src, v], prog, top, tables).map(|_| ());
            }
            match self.dv_hot(r) {
                Some(n) if self.has_room(&n, k) => dv = n,
                _ => return Err(self.err(T::SystemError, "malformed dict")),
            }
            slot = None;
        }
        match dv.index {
            None => {
                let _ = self.heap.set_values(dv.entries, 2 * dv.used, &[k, v]);
                self.set_counts(r, dv.len.saturating_add(1), dv.used + 1);
            }
            Some(index) => {
                self.dict_put(d, r, dv, index, slot, k, h, v);
            }
        }
        Ok(())
    }

    /// Writes a new entry of an indexed table at index slot `slot` (the
    /// first free one on `h`'s probe sequence if `None`); `false`, writing
    /// nothing, if the table is full.
    #[allow(clippy::too_many_arguments, reason = "one hot call site each")]
    fn dict_put(
        &mut self,
        d: Value,
        r: Ref,
        dv: Dv,
        index: Ref,
        slot: Option<u32>,
        k: Value,
        h: u64,
        v: Value,
    ) -> bool {
        let e = dv.used;
        let Ok(words) = self.heap.raw_words_mut(index) else {
            return false;
        };
        let g = Geo::new(u32::try_from(words.len() / 2).unwrap_or(0));
        if e >= g.cap || words.len() / 2 == 0 {
            return false;
        }
        let slot = slot.unwrap_or_else(|| free_in(words, g, h).map_or(0, |(i, _)| i));
        set_islot(words, slot, g.word(h, e));
        if let Some(w) = words.get_mut((g.cap + e) as usize) {
            *w = h;
        }
        if let Some(x) = words.last_mut() {
            *x = x.wrapping_add(1);
        }
        let _ = self.heap.set_values(dv.entries, 2 * e, &[k, v]);
        self.set_counts(r, dv.len.saturating_add(1), e + 1);
        if dv.globals || d == self.code.globals {
            // A new global may shadow a builtin; the entries table stays.
            self.code.bver = self.code.bver.wrapping_add(1);
        }
        true
    }

    /// The value of entry `e` (`UNDEFINED` if deleted).
    pub(crate) fn dict_value_at(&self, d: Value, e: u32) -> Value {
        match d.as_obj().and_then(|r| self.dv(r)) {
            Some(dv) if self.slot(dv.entries, 2 * e) != Value::UNDEFINED => {
                self.slot(dv.entries, 2 * e + 1)
            }
            _ => Value::UNDEFINED,
        }
    }

    /// The key and value of entry `e` below [`Vm::dict_used`] (the key
    /// `UNDEFINED` if deleted).
    pub(crate) fn dict_entry_at(&self, d: Value, e: u32) -> Option<(Value, Value)> {
        let dv = d.as_obj().and_then(|r| self.dv(r))?;
        (e < dv.used).then(|| {
            (
                self.slot(dv.entries, 2 * e),
                self.slot(dv.entries, 2 * e + 1),
            )
        })
    }

    /// Replaces the value of live entry `e`.
    pub(crate) fn dict_set_at(&mut self, d: Value, e: u32, v: Value) {
        if let Some(dv) = d.as_obj().and_then(|r| self.dv(r))
            && self.slot(dv.entries, 2 * e) != Value::UNDEFINED
        {
            self.set_slot(dv.entries, 2 * e + 1, v);
        }
    }

    /// Deletes live entry `e`.
    /// Removes the last live entry by position (no hashing), and the
    /// deleted entries after it, as CPython's `popitem` drops them from
    /// `dk_nentries`: repeated calls are O(1) each, not a rescan of the
    /// deleted tail (charged per entry passed, docs/spec.md §5).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn dict_pop_last(&mut self, d: Value) -> Option<(Value, Value)> {
        let used = self.dict_used(d);
        let (e, kv) = (0..used)
            .rev()
            .find_map(|i| self.dict_entry(d, i).map(|kv| (i, kv)))?;
        self.burn(((used - e) / 8) as u64);
        let e = u32::try_from(e).unwrap_or(0);
        self.dict_del_at(d, e);
        if let Some(r) = d.as_obj()
            && let Some(dv) = self.dv(r)
        {
            self.set_counts(r, dv.len, e);
        }
        Some(kv)
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn dict_del_at(&mut self, d: Value, e: u32) {
        let Some(r) = d.as_obj() else { return };
        let Some(dv) = self.dv(r) else { return };
        let entries = dv.entries;
        if self.slot(entries, 2 * e) == Value::UNDEFINED {
            return;
        }
        if let Some(index) = dv.index
            && let Ok(words) = self.heap.raw_words_mut(index)
        {
            let g = Geo::new(u32::try_from(words.len() / 2).unwrap_or(0));
            let h = words.get((g.cap + e) as usize).copied().unwrap_or(0);
            let mut i = g.start(h);
            let mut perturb = h;
            for _ in 0..=g.steps() {
                let w = islot(words, i);
                if w == 0 {
                    break;
                }
                if w != DELETED && w & g.emask == e + 1 {
                    set_islot(words, i, DELETED);
                    break;
                }
                i = g.next(i, &mut perturb);
            }
        }
        let _ = self
            .heap
            .set_values(entries, 2 * e, &[Value::UNDEFINED, Value::UNDEFINED]);
        self.set_counts(r, dv.len.saturating_sub(1), dv.used);
        self.bump_own_version(r);
    }

    /// `d[k]` if present.
    pub(crate) fn dict_get(&mut self, d: Value, k: Value) -> Result<Option<Value>, Raised> {
        let h = self.key_hash(k)?;
        let Some(dv) = d.as_obj().and_then(|r| self.dv_hot(r)) else {
            return Ok(None);
        };
        let mut left = WALK;
        let found = self.probe_val(dv, k, h, 0, &mut left, &mut |_, _| {});
        self.walked(left);
        let (_, e, vb) = found.map_err(|x| self.hard(x))?;
        Ok(e.map(|_| Value::from_bits(vb).unwrap_or(Value::UNDEFINED)))
    }

    /// A lookup of a str (or int) key that never raises: `None` if absent
    /// or if deciding needs Python code.
    pub(crate) fn dict_lookup_str(&self, d: Value, k: Value) -> Option<Value> {
        let h = self.key_hash_pure(k)?;
        let dv = self.dv_hot(d.as_obj()?)?;
        // Uncharged and never handed on: a long chain is walked to its end
        // (str keys of names), not taken as absent.
        let mut left = u32::MAX;
        let (_, e, vb) = self
            .probe_val(dv, k, h, 0, &mut left, &mut |_, _| {})
            .ok()?;
        e?;
        Value::from_bits(vb)
    }

    /// The entry index of `k`, for inline caches.
    pub(crate) fn dict_find_entry(&mut self, d: Value, k: Value) -> Result<Option<u32>, Raised> {
        let h = self.key_hash(k)?;
        let Some(r) = d.as_obj() else { return Ok(None) };
        Ok(self.probe(r, k, h).map_err(|x| self.hard(x))?.1)
    }

    /// `d[k] = v`. Out of line: a wrapper of `dict_store`, it was inlined
    /// at `Vm::dispatch`'s three calls and cost the loop bench 3.8% Ir [M].
    #[inline(never)]
    #[doc(hidden)]
    pub fn dict_set(&mut self, d: Value, k: Value, v: Value) -> Result<(), Raised> {
        let h = self.key_hash(k)?;
        self.dict_store(d, k, h, v, NOT_TOP)
    }

    /// `d[k] = v` where the caller can hand a request on (a store
    /// opcode, `dict.__setitem__`): a big table grows in steps
    /// ([`Vm::bulk_grow_top`]; the request's value is `None`). Out of
    /// line, as `dict_set` is.
    #[inline(never)]
    pub(crate) fn dict_set_top(&mut self, d: Value, k: Value, v: Value) -> Result<(), Raised> {
        let h = self.key_hash(k)?;
        self.dict_store(d, k, h, v, crate::set::res::NONE)
    }

    /// `d.setdefault(k, v)` for `k` (hash `h`) known absent:
    /// [`Vm::dict_set_top`], but the request's value is `v` (register 2
    /// of [`Vm::bulk_grow_top`]).
    pub(crate) fn dict_setdefault_new(
        &mut self,
        d: Value,
        k: Value,
        h: u64,
        v: Value,
    ) -> Result<(), Raised> {
        let Some(r) = d.as_obj() else { return Ok(()) };
        let Some(dv) = self.dv(r) else { return Ok(()) };
        self.add_entry(d, r, dv, k, h, v, None, 2)
    }

    /// The body of `dict_set` and `dict_set_top`, in each.
    #[allow(
        clippy::inline_always,
        reason = "a call more per insert cost json and startup 0.7% Ir [M]"
    )]
    #[inline(always)]
    fn dict_store(&mut self, d: Value, k: Value, h: u64, v: Value, top: u64) -> Result<(), Raised> {
        let Some(r) = d.as_obj() else { return Ok(()) };
        let Some(dv) = self.dv_hot(r) else {
            return Err(self.err(T::SystemError, "invalid dict table"));
        };
        let mut left = WALK;
        let found = self.probe_dv(dv, k, h, 0, &mut left, &mut |_, _| {});
        self.walked(left);
        let (slot, found) = found.map_err(|x| self.hard(x))?;
        if let Some(e) = found {
            self.set_slot_hot(dv.entries, 2 * e + 1, v);
            return Ok(());
        }
        self.add_entry(d, r, dv, k, h, v, Some(slot), top)
    }

    /// Makes room for at least `need` entries: a full inline table moves out
    /// to a linear one as it is; anything else (an `index`-needing key, a
    /// full linear or indexed table, `need` over `LINEAR_MAX`) is rebuilt
    /// as an indexed table, compacting deletions, the probes past each
    /// entry's free slots ([`FREE_SLOTS`]) charged. A rebuild whose entries and probes pass
    /// `budget` stops there: its new tables, entries read and entries
    /// moved, for the caller to go on with in steps.
    #[allow(clippy::type_complexity, reason = "a rebuild's state")]
    fn dict_resize(
        &mut self,
        d: Value,
        r: Ref,
        need: usize,
        index: bool,
        budget: u64,
    ) -> Result<Option<(Ref, Ref, u64, u64)>, Raised> {
        let Some(o) = self.dv_hot(r) else {
            return Ok(None);
        };
        // No more entries than the old storage holds (a restored snapshot's
        // counts are not trusted).
        let held = self.heap.slot_words(o.entries).map_or(0, |w| w.len() / 2);
        let used = (o.used as usize).min(held);
        let inline = (o.inline as usize).min(LINEAR_MAX);
        let empty = [Value::UNDEFINED; 2 * LINEAR_MAX];
        if !index && inline > 0 && used < LINEAR_MAX && need <= LINEAR_MAX {
            // A full inline table moves out to a linear one as it is,
            // deleted entries included, so entry positions (and iterators
            // over them) stay put, as in a CPython table with room left.
            let entries = self.alloc_buf(2 * LINEAR_MAX)?;
            let mut kvs = empty;
            let mut live = 0;
            {
                let okv = self.heap.slot_words(r).unwrap_or(&[]);
                for (slot, &b) in kvs.iter_mut().zip(okv).take(2 * used) {
                    *slot = Value::from_bits(b).unwrap_or(Value::UNDEFINED);
                }
            }
            for &[k, _] in kvs.as_chunks::<2>().0.iter().take(used) {
                live += u32::from(k != Value::UNDEFINED);
            }
            let _ = self.heap.set_values(entries, 0, &kvs[..2 * used]);
            let _ = self.heap.set_values(r, 0, &empty[..2 * inline]);
            self.set_slot_hot(r, 0, Value::from_ref(entries, ty::BUF as u8));
            self.set_slot_hot(r, 1, Value::NONE);
            let used = u32::try_from(used).unwrap_or(0);
            self.set_counts(r, live, used);
            return Ok(None);
        }
        // Anything else becomes a compacted indexed table.
        let (entries, index) = self.dict_tables(cap_for(need))?;
        // A growth in one step ends on the free slots its entries walked,
        // as e54f65f's did: counting all 32 an entry stepped the dict
        // bench's growths (+1.2% Ir [M]), and counting none let a growth
        // with memory tight walk 2^20 entries' chains in one step (H1).
        let Some((at, n, probes, _)) =
            self.dict_move(r, entries, index, 0, usize::MAX, 0, budget, true)
        else {
            return Err(self.err(T::SystemError, "malformed dict"));
        };
        self.burn(probes);
        if at < used {
            let tables = (entries, index, at as u64, u64::from(n));
            return Ok(Some(tables));
        }
        self.dict_install(d, r, entries, index, n);
        Ok(None)
    }

    /// Moves the live entries `at..to` of dict `r`'s table, in order, to
    /// the new indexed tables `entries` and `index` from entry `n` on,
    /// with their hashes (stored in an index, else computed: keys of a
    /// table without one all hash natively), until the entries read, the
    /// probes past each entry's free slots ([`FREE_SLOTS`]) and those free
    /// slots (all of them, or with `one_step` those walked) reach `budget`
    /// (entries with equal hashes each probe past all
    /// those placed before them). Where it stopped, the entries the new
    /// table then holds, those probes (the work to charge on top of the
    /// entries) and the free slots counted, uncharged; `None` if an entry
    /// found no free slot (a forged image's index). A rebuild a slice per step reads the old table,
    /// still installed, again each step.
    #[allow(clippy::too_many_arguments, reason = "a rebuild's slice")]
    pub(crate) fn dict_move(
        &mut self,
        r: Ref,
        entries: Ref,
        index: Ref,
        mut at: usize,
        to: usize,
        mut n: u32,
        budget: u64,
        one_step: bool,
    ) -> Option<(usize, u32, u64, u64)> {
        /// Entries moved per batch, through stack buffers (no heap copies).
        const BATCH: usize = 128;
        let Some(o) = self.dv_hot(r) else {
            return Some((to, n, 0, 0));
        };
        // No more entries than the old storage holds (a restored snapshot's
        // counts are not trusted).
        let held = self.heap.slot_words(o.entries).map_or(0, |w| w.len() / 2);
        let used = (o.used as usize).min(held).min(to);
        let mut kvs = [Value::UNDEFINED; 2 * BATCH];
        let mut hs = [0u64; BATCH];
        let g = Geo::new(self.heap.raw_words(index).map_or(0, |w| w.len() / 2) as u32);
        let (from, mut probes, mut free) = (at, 0u64, 0u64);
        while at < used {
            // Gather the next batch of live entries with their hashes.
            let (mut k, start) = (0, at);
            {
                let okv = self.heap.slot_words(o.entries).unwrap_or(&[]);
                let ow = o
                    .index
                    .and_then(|i| self.heap.raw_words(i).ok())
                    .unwrap_or(&[]);
                let ohs = ow.get(ow.len() / 2..).unwrap_or(&[]);
                while at < used && k < BATCH {
                    let key = okv.get(2 * at).and_then(|&b| Value::from_bits(b));
                    if let Some(key) = key.filter(|&x| x != Value::UNDEFINED) {
                        let v = okv.get(2 * at + 1).and_then(|&b| Value::from_bits(b));
                        kvs[2 * k] = key;
                        kvs[2 * k + 1] = v.unwrap_or(Value::UNDEFINED);
                        hs[k] = if o.index.is_some() {
                            ohs.get(at).copied().unwrap_or(0)
                        } else {
                            self.key_hash_pure(key).unwrap_or(0)
                        };
                        k += 1;
                    }
                    at += 1;
                }
            }
            let (mut placed, mut stop) = (k, false);
            if let Ok(words) = self.heap.raw_words_mut(index) {
                for (i, (e, &h)) in (n..).zip(&hs[..k]).enumerate() {
                    let (slot, p) = free_in(words, g, h)?;
                    set_islot(words, slot, g.word(h, e));
                    if let Some(w) = words.get_mut((g.cap + e) as usize) {
                        *w = h;
                    }
                    probes += p.saturating_sub(FREE_SLOTS);
                    // Each entry may walk its free slots: a stepped slice
                    // counts them all where it ends, whatever it walked,
                    // which follows the hashes' spread, so it ends at the
                    // same entry whatever a snapshot moved (as `set_rehash`
                    // does); a growth in one step counts those walked.
                    free += if one_step {
                        p.min(FREE_SLOTS)
                    } else {
                        FREE_SLOTS
                    };
                    if (at - from) as u64 + probes + free >= budget {
                        (placed, stop) = (i + 1, true);
                        break;
                    }
                }
            }
            let _ = self.heap.set_values(entries, 2 * n, &kvs[..2 * placed]);
            n += u32::try_from(placed).unwrap_or(0);
            if stop {
                // Just past the last entry placed.
                let okv = self.heap.slot_words(o.entries).unwrap_or(&[]);
                let live = |&j: &usize| {
                    let key = okv.get(2 * j).and_then(|&b| Value::from_bits(b));
                    key.is_some_and(|x| x != Value::UNDEFINED)
                };
                let last = (start..at).filter(live).nth(placed - 1).unwrap_or(at);
                return Some((last + 1, n, probes, free));
            }
        }
        Some((at.max(used), n, probes, free))
    }

    /// Dict `r` takes the tables [`Vm::dict_move`] filled with `n`
    /// entries.
    pub(crate) fn dict_install(&mut self, d: Value, r: Ref, entries: Ref, index: Ref, n: u32) {
        let Some(o) = self.dv_hot(r) else { return };
        // The version goes on (globals inline caches compare it).
        let version = o
            .index
            .and_then(|i| self.heap.raw_words(i).ok()?.last().copied())
            .unwrap_or(0);
        if let Ok(words) = self.heap.raw_words_mut(index)
            && let Some(x) = words.last_mut()
        {
            *x = version;
        }
        let inline = (o.inline as usize).min(LINEAR_MAX);
        if inline > 0 {
            // The entries moved out: drop the inline copies.
            let empty = [Value::UNDEFINED; 2 * LINEAR_MAX];
            let _ = self.heap.set_values(r, 0, &empty[..2 * inline]);
        }
        self.set_slot_hot(r, 0, Value::from_ref(entries, ty::BUF as u8));
        self.set_slot_hot(r, 1, Value::from_ref(index, ty::RAW as u8));
        self.set_counts(r, n, n);
        self.bump_version(d, r);
    }

    /// Makes room in dict `d` for `need` live entries, as CPython's
    /// `dict_merge` presizes: a small table resizes at once; for a big
    /// one, the capacity of the new tables the caller allocates and fills
    /// a slice per step ([`Vm::dict_move`], then [`Vm::dict_install`]).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn dict_reserve(&mut self, d: Value, need: usize) -> Result<Option<usize>, Raised> {
        let Some(r) = d.as_obj() else { return Ok(None) };
        let Some(dv) = self.dv(r) else {
            return Ok(None);
        };
        let more = need.saturating_sub(dv.len as usize);
        let room = match dv.index {
            Some(index) => self.heap.raw_words(index).map_or(0, |w| w.len() / 2),
            None if need > LINEAR_MAX => 0,
            None => return Ok(None),
        };
        if more == 0 || (dv.used as usize).saturating_add(more) <= room {
            return Ok(None);
        }
        if dv.used >= 1 << 12 || need >= 1 << 12 {
            return Ok(Some(cap_for(need)));
        }
        self.dict_resize(d, r, need, true, u64::MAX)?;
        Ok(None)
    }

    /// Grows indexed dict `d` once, before `more` stores that may not fit
    /// its table, to the table its live entries now call for (as a growth
    /// at the next store would), so that a batch of stores, such as a
    /// redefined builtins module's, is not sized by the entries it
    /// replaces in place: grown part way, the builtins' 133 entries took a
    /// table twice as large as when the replaced ones were deleted first,
    /// and its fill and scans cost a recorded session about 18k Ir [M].
    /// Fails before any change.
    pub(crate) fn dict_grow_for(&mut self, d: Value, more: usize) -> Result<(), Raised> {
        let Some(r) = d.as_obj() else { return Ok(()) };
        let Some(dv) = self.dv(r) else {
            return Ok(());
        };
        let Some(index) = dv.index else {
            return Ok(());
        };
        let room = self.heap.raw_words(index).map_or(0, |w| w.len() / 2);
        if (dv.used as usize).saturating_add(more) <= room || dv.used >= 1 << 12 {
            return Ok(());
        }
        self.dict_resize(d, r, dv.len as usize + 1, true, u64::MAX)?;
        Ok(())
    }

    /// The key and value of pair `x`, element `i` of a `dict(...)` or
    /// `update` source: a list or tuple natively, an iterator or user
    /// object in the prelude twin.
    pub(crate) fn dict_pair(&mut self, x: Value, i: usize) -> Result<(Value, Value), Raised> {
        let w = self.seq_words(x);
        let (pair, n) = if let [k, v] = *w {
            let val = |b: u64| Value::from_bits(b).unwrap_or(Value::NONE);
            ([val(k), val(v)], 2)
        } else if x.is_obj_kind(ty::LIST as u8) || x.is_obj_kind(ty::TUPLE as u8) {
            ([Value::NONE; 2], w.len())
        } else {
            if self.is_iterator(x) || self.user_class(x).is_some() {
                // A one-shot pair: the twin must see it whole.
                return Err(self.need_py());
            }
            let items = match self.collect(x) {
                Ok(p) => p,
                Err(_) if !self.exec.slow && self.exc_type(self.exec.exc) == T::TypeError => {
                    return Err(self.err(
                        T::TypeError,
                        // CPython 3.14's `PySequence_Fast(item, "object is not
                        // iterable")`: no element number.
                        "object is not iterable",
                    ));
                }
                Err(e) => return Err(e),
            };
            match *items {
                [k, v] => ([k, v], 2),
                _ => ([Value::NONE; 2], items.len()),
            }
        };
        if n != 2 {
            return Err(self.err(
                T::ValueError,
                &alloc::format!(
                    "dictionary update sequence element #{i} has length {n}; 2 is required"
                ),
            ));
        }
        Ok((pair[0], pair[1]))
    }

    /// `d[k] = v` for `k` of hash `h`, unless `k` is new and the table,
    /// past a few thousand entries, must grow first: then nothing is done
    /// and the value is `false` ([`Vm::dict_reserve`]).
    pub(crate) fn dict_set_room(
        &mut self,
        d: Value,
        k: Value,
        h: u64,
        v: Value,
    ) -> Result<bool, Raised> {
        let Some(r) = d.as_obj() else { return Ok(true) };
        let Some(dv) = self.dv_hot(r) else {
            return Err(self.err(T::SystemError, "invalid dict table"));
        };
        let mut left = WALK;
        let found = self.probe_dv(dv, k, h, 0, &mut left, &mut |_, _| {});
        self.walked(left);
        let (slot, found) = found.map_err(|x| self.hard(x))?;
        if let Some(e) = found {
            self.set_slot_hot(dv.entries, 2 * e + 1, v);
            return Ok(true);
        }
        if dv.index.is_some() && dv.used >= 1 << 12 && !self.has_room(&dv, k) {
            return Ok(false);
        }
        self.add_entry(d, r, dv, k, h, v, Some(slot), NOT_TOP)?;
        Ok(true)
    }

    /// Is `k` (hash `h`) a key of dict `d`?
    pub(crate) fn dict_has_hashed(&mut self, d: Value, k: Value, h: u64) -> Result<bool, Raised> {
        let Some(r) = d.as_obj() else {
            return Ok(false);
        };
        let found = self.probe_charged(r, k, h);
        Ok(found.map_err(|x| self.hard(x))?.1.is_some())
    }

    /// [`Vm::dict_has_hashed`] a slice of [`WALK`] visits at a time, for a
    /// stepped bulk operation: a lookup out of visits stops with its place
    /// in `at` (the slot and the slots walked, the perturbation) and
    /// `Ok(None)`, and goes on from it when called again, so one long
    /// chain spans steps (AE1). Charged as one walk of the whole chain.
    pub(crate) fn dict_has_from(
        &mut self,
        d: Value,
        k: Value,
        h: u64,
        at: &mut Option<(u64, u64)>,
    ) -> Result<Option<bool>, Raised> {
        let Some(dv) = d.as_obj().and_then(|r| self.dv(r)) else {
            return Ok(Some(false));
        };
        #[allow(clippy::cast_possible_truncation, reason = "the low half")]
        let from = at.take().map(|(w, p)| ((w as u32) as usize, p, w >> 32));
        let first = from.is_none();
        let (mut left, mut py, mut stop) = (WALK, false, None);
        let r = self.probe_from::<true>(
            dv,
            k,
            h,
            0,
            &mut left,
            &mut |_, _| py = true,
            from,
            &mut stop,
        );
        // As `walked`: the first visit of the whole walk is free.
        let used = u64::from(WALK - left) + self.limits.text_over.take();
        let units = if first { used.saturating_sub(1) } else { used };
        if units > 0 {
            self.burn(units);
        }
        match (r, stop) {
            (Ok((_, e, _)), _) => Ok(Some(e.is_some())),
            (Err(Hard::Py), Some((i, p, n))) if !py => {
                *at = Some((n << 32 | i as u64, p));
                Ok(None)
            }
            (Err(x), _) => Err(self.hard(x)),
        }
    }

    /// The hash of entry `e` of dict `d` as its table stores it (computed
    /// for a table without an index, whose keys all hash natively).
    pub(crate) fn dict_hash_at(&self, d: Value, e: usize) -> Option<u64> {
        let dv = self.dv(d.as_obj()?)?;
        match dv.index {
            Some(i) => {
                let w = self.heap.raw_words(i).ok()?;
                w.get(w.len() / 2 + e).copied()
            }
            None => self.key_hash_pure(self.slot(dv.entries, 2 * u32::try_from(e).ok()?)),
        }
    }

    /// `del d[k]`; returns the removed value.
    pub(crate) fn dict_del(&mut self, d: Value, k: Value) -> Result<Option<Value>, Raised> {
        let h = self.key_hash(k)?;
        let Some(r) = d.as_obj() else { return Ok(None) };
        let (slot, found) = self.probe_charged(r, k, h).map_err(|x| self.hard(x))?;
        let Some(e) = found else { return Ok(None) };
        let Some(dv) = self.dv_hot(r) else {
            return Ok(None);
        };
        let v = self.slot_hot(dv.entries, 2 * e + 1);
        let _ = self
            .heap
            .set_values(dv.entries, 2 * e, &[Value::UNDEFINED, Value::UNDEFINED]);
        if let Some(index) = dv.index
            && let Ok(words) = self.heap.raw_words_mut(index)
        {
            set_islot(words, slot, DELETED);
        }
        self.set_counts(r, dv.len.saturating_sub(1), dv.used);
        self.bump_own_version(r);
        Ok(Some(v))
    }

    /// Removes every entry in place and keeps the tables, so it allocates
    /// nothing, where [`Vm::dict_clear`] gives an indexed dict new small
    /// ones.
    pub(crate) fn dict_empty(&mut self, d: Value) {
        let Some(r) = d.as_obj() else { return };
        let Some(dv) = self.dv(r) else { return };
        let slots = 2 * if dv.inline > 0 { dv.inline } else { dv.used };
        let _ = self.heap.clear_values(dv.entries, 0, slots);
        if let Some(index) = dv.index
            && let Ok(words) = self.heap.raw_words_mut(index)
        {
            // Words `0..cap` are the slots; the hashes and version follow.
            let cap = words.len() / 2;
            words[..cap].fill(0);
        }
        self.set_counts(r, 0, 0);
        self.bump_version(d, r);
    }

    /// Removes every entry. An indexed dict stays indexed (and keeps
    /// counting versions); another clears its entries in place.
    pub(crate) fn dict_clear(&mut self, d: Value) -> Result<(), Raised> {
        let Some(r) = d.as_obj() else { return Ok(()) };
        let Some(dv) = self.dv(r) else { return Ok(()) };
        if let Some(old) = dv.index {
            let version = self
                .heap
                .raw_words(old)
                .ok()
                .and_then(|w| w.last().copied())
                .unwrap_or(0);
            let (entries, index) = self.dict_tables(8)?;
            if let Ok(words) = self.heap.raw_words_mut(index)
                && let Some(x) = words.last_mut()
            {
                *x = version;
            }
            self.set_slot(r, 0, Value::from_ref(entries, ty::BUF as u8));
            self.set_slot(r, 1, Value::from_ref(index, ty::RAW as u8));
            self.set_counts(r, 0, 0);
            self.bump_version(d, r);
        } else {
            let empty = [Value::UNDEFINED; 2 * LINEAR_MAX];
            let n = (2 * dv.used as usize).min(empty.len());
            let _ = self.heap.set_values(dv.entries, 0, &empty[..n]);
            self.set_counts(r, 0, 0);
        }
        Ok(())
    }

    /// The dict that `new_dict_for(n)` followed by `dict_set` of each pair
    /// of `pairs` (`[k0, v0, k1, v1, ..]`) in order makes. Up to
    /// `LINEAR_MAX` `str` keys are deduplicated on the stack, comparing
    /// hashes before text, and the inline table is written in one
    /// allocation.
    #[cfg(feature = "json")]
    pub(crate) fn dict_from_pairs(&mut self, pairs: &[Value]) -> Result<Value, Raised> {
        let (pairs, _) = pairs.as_chunks::<2>();
        let n = pairs.len();
        if n > LINEAR_MAX || !pairs.iter().all(|&[k, _]| Vm::is_str(k)) {
            let d = self.new_dict_for(n)?;
            for &[k, v] in pairs {
                self.dict_set(d, k, v)?;
            }
            return Ok(d);
        }
        let mut kvs = [Value::UNDEFINED; 2 * LINEAR_MAX];
        let mut hs = [0u64; LINEAR_MAX];
        let mut used = 0;
        for &[k, v] in pairs {
            let h = self.key_hash(k)?;
            let mut at = None;
            let mut left = WALK;
            for (j, &hj) in hs.iter().enumerate().take(used) {
                let key = kvs[2 * j];
                if hj == h
                    && (key == k
                        || self
                            .key_eq(key, k, 1, &mut left)
                            .map_err(|x| self.hard(x))?)
                {
                    at = Some(j);
                    break;
                }
            }
            let j = at.unwrap_or(used);
            if at.is_none() {
                kvs[2 * j] = k;
                hs[j] = h;
                used += 1;
            }
            kvs[2 * j + 1] = v;
        }
        let used32 = u32::try_from(used).unwrap_or(0);
        let r = {
            let res =
                self.heap
                    .alloc_init(ty::DICT, 0, &kvs[..2 * n.max(1)], &[counts(used32, used32)]);
            self.hx_hot(res)
        }?;
        Ok(Value::from_ref(r, ty::DICT as u8))
    }

    /// A shallow copy.
    pub(crate) fn dict_copy(&mut self, d: Value) -> Result<Value, Raised> {
        let n = self.new_dict_for(self.dict_len(d))?;
        for (k, v) in self.dict_items_charged(d) {
            self.dict_set(n, k, v)?;
        }
        Ok(n)
    }
}

pub(crate) fn num_eq(vm: &Vm, a: Value, b: Value, x: f64, y: f64) -> bool {
    // Exact int/float comparison: an int equals a float only if the float is
    // integral and equal to it exactly.
    match (vm.int_of(a), vm.int_of(b)) {
        (Some(i), None) => int_eq_float(i, y),
        (None, Some(j)) => int_eq_float(j, x),
        _ => x == y,
    }
}

/// Exact `i == f`.
pub(crate) fn int_eq_float(i: i64, f: f64) -> bool {
    if crate::ops::fract(f) != 0.0 || !f.is_finite() {
        return false;
    }
    #[allow(clippy::cast_precision_loss, reason = "range check")]
    if f < -9.223_372_036_854_776e18 || f >= 9.223_372_036_854_776e18 {
        return false;
    }
    #[allow(clippy::cast_possible_truncation, reason = "integral and in range")]
    let j = f as i64;
    i == j
}

/// CPython's xxHash-based tuple hash over already-hashed lanes; `with_len`
/// adds the length term (tuples, ranges), slices leave it out.
const XX_P5: u64 = 2_870_177_450_012_600_261;

/// The accumulator of [`xx_lane`] before the first lane.
pub(crate) const XX_SEED: u64 = XX_P5;

/// One lane of CPython's tuple hash (xxHash) folded into `acc`.
pub(crate) fn xx_lane(acc: u64, lane: i64) -> u64 {
    const P1: u64 = 11_400_714_785_074_694_791;
    const P2: u64 = 14_029_467_366_897_019_727;
    acc.wrapping_add(lane.cast_unsigned().wrapping_mul(P2))
        .rotate_left(31)
        .wrapping_mul(P1)
}

/// The hash from lanes folded into `acc`, with the length term for
/// `Some(len)` lanes.
pub(crate) fn xx_finish(mut acc: u64, len: Option<u64>) -> i64 {
    if let Some(n) = len {
        acc = acc.wrapping_add(n ^ (XX_P5 ^ 0x0035_D373));
    }
    if acc == u64::MAX {
        return 1_546_275_796;
    }
    acc.cast_signed()
}
