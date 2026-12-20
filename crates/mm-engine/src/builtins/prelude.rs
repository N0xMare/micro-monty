use super::functions::invalid_attr_name;
use super::slots::stored;
use super::{Sorted, function_index, native};
use crate::class::Dn;
use crate::cont::Cont;
use crate::nstep;
use crate::scratch::NativeText;
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Vm};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use mm_core::Value;

#[cfg_attr(mm_shipped, optimize(size))]
fn pl_hash_arg(vm: &mut Vm, v: Value) -> Result<u64, Raised> {
    vm.int_of_o(v)
        .map(i64::cast_unsigned)
        .ok_or_else(|| vm.err(T::TypeError, "hash must be an int"))
}

/// The dict `d` is, or the one a `dict_keys`/`dict_items` view reads (the
/// view twins probe through the view).
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn view_dict(vm: &Vm, d: Value) -> Value {
    match vm.type_of(d) {
        T::dict_keys | T::dict_items => vm.vslot(d, 0),
        _ => d,
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_dict_probe(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let h = pl_hash_arg(vm, vm.arg_o(&a, 2))?;
    let d = view_dict(vm, vm.arg_o(&a, 0));
    let eq = vm.arg_o(&a, 4) == Value::TRUE;
    vm.dict_probe_py(d, vm.arg_o(&a, 1), h, vm.arg_o(&a, 3), eq)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_dict_insert(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let h = pl_hash_arg(vm, vm.arg_o(&a, 2))?;
    if vm.dict_insert_twin(vm.arg_o(&a, 0), vm.arg_o(&a, 1), h, vm.arg_o(&a, 3))? {
        return Ok(Value::TRUE);
    }
    // A rebuild in steps, whose result is `None`: the twin inserts again.
    Ok(stored(vm))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_dict_value_at(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = u32::try_from(vm.int_of_o(vm.arg_o(&a, 1)).unwrap_or(-1)).unwrap_or(u32::MAX);
    let v = vm.dict_value_at(view_dict(vm, vm.arg_o(&a, 0)), e);
    if v == Value::UNDEFINED {
        return Err(vm.err(T::RuntimeError, "dictionary changed size during lookup"));
    }
    Ok(v)
}

/// `_dict_at(d, e)`: entry `e`'s `(key, value)`, False if deleted, None
/// past the last one (a walk that sees later insertions, as `PyDict_Next`).
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_dict_at(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = u32::try_from(vm.int_of_o(vm.arg_o(&a, 1)).unwrap_or(-1)).unwrap_or(u32::MAX);
    match vm.dict_entry_at(view_dict(vm, vm.arg_o(&a, 0)), e) {
        None => Ok(Value::NONE),
        Some((k, _)) if k == Value::UNDEFINED => Ok(Value::FALSE),
        Some((k, v)) => vm.alloc_tuple(&[k, v]),
    }
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_dict_set_at(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = u32::try_from(vm.int_of_o(vm.arg_o(&a, 1)).unwrap_or(-1)).unwrap_or(u32::MAX);
    vm.dict_set_at(vm.arg_o(&a, 0), e, vm.arg_o(&a, 2));
    Ok(Value::NONE)
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_dict_del_at(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = u32::try_from(vm.int_of_o(vm.arg_o(&a, 1)).unwrap_or(-1)).unwrap_or(u32::MAX);
    vm.dict_del_at(vm.arg_o(&a, 0), e);
    Ok(Value::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_set_probe(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let h = pl_hash_arg(vm, vm.arg_o(&a, 2))?;
    let depth = pl_depth(vm, vm.arg_o(&a, 3));
    // The compare's truth, or 2 for an `add` (`_sfind`).
    let (eq, add) = (
        vm.arg_o(&a, 5) == Value::TRUE,
        vm.int_of_o(vm.arg_o(&a, 5)) == Some(2),
    );
    vm.set_probe_py(
        vm.arg_o(&a, 0),
        vm.arg_o(&a, 1),
        h,
        depth,
        vm.arg_o(&a, 4),
        eq,
        add,
    )
}

/// `_more(src, i, items, None)`: item `i` on of a bulk operation's source
/// (`Vm::bulk_item`) as `(position, item, dict value, stored hash or
/// None)`, or `None` past the end.
#[cfg_attr(mm_shipped, optimize(size))]
fn pl_bulk_at(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let i = u64::try_from(vm.int_of_o(vm.arg_o(&a, 1)).unwrap_or(0)).unwrap_or(0);
    let items = vm.truthy(vm.arg_o(&a, 2));
    let Some((at, x, v, h)) = vm.bulk_item(vm.arg_o(&a, 0), i, items)? else {
        return Ok(Value::NONE);
    };
    let at = vm.new_int(i64::try_from(at).unwrap_or(i64::MAX))?;
    let h = match h {
        Some(h) => vm.new_int(h.cast_signed())?,
        None => Value::NONE,
    };
    vm.alloc_tuple(&[at, x, v, h])
}

/// A prelude twin's nesting argument `d` (a small int it counts up).
#[cfg_attr(mm_shipped, optimize(size))]
fn pl_depth(vm: &Vm, v: Value) -> u32 {
    u32::try_from(vm.int_of_o(v).unwrap_or(0)).unwrap_or(u32::MAX)
}

/// The next native step of an operation the prelude goes on with a step
/// per loop iteration (one entry: each prelude native costs startup).
/// `_more(xs, it)`: appends up to `COLLECT_CHUNK` items of `it` to list
/// `xs`, one fuel unit each; true if `it` may have more. `_more(xs, keys,
/// st)`: the next slice of a long sort ([`Vm::sort_more`]): `None` while
/// there is more, the sorted list, or `False` if the keys need Python to
/// compare. `_more(a, b, i, d)`: a slice of `_ssub` ([`pl_set_scan`]);
/// `_more(src, i, items, None)`: an item of `_bulk` ([`pl_bulk_at`]).
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_more(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if a.n == 4 {
        return if vm.arg_o(&a, 3) == Value::NONE {
            pl_bulk_at(vm, a)
        } else {
            pl_set_scan(vm, a)
        };
    }
    if a.n == 1 {
        // A chunked native's next step (`nstep.rs`).
        return vm.chunk_step(vm.arg_o(&a, 0));
    }
    if a.n == 3 {
        let (xs, keys, st) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1), vm.arg_o(&a, 2));
        return match vm.sort_more(xs, keys, st)? {
            Sorted::Done(v) => Ok(v),
            Sorted::More(_) => Ok(Value::NONE),
            Sorted::Fail(crate::ops::OrdErr::Py) => Ok(Value::from_bool(false)),
            Sorted::Fail(e) => Err(vm.order_error(e, "<")),
        };
    }
    let more = vm.list_more(vm.arg_o(&a, 0), vm.arg_o(&a, 1))?;
    Ok(Value::from_bool(more))
}

/// `_seq_scan(a, b, i, d)` for two lists or two tuples at nesting `d` of a
/// comparison: the first index from `i` whose items one native walk cannot
/// prove `==` (they differ, need a user `__eq__`, or the walk spent its
/// budget, [`crate::dict::walk_budget`]), else the index where it stopped. The
/// prelude's sequence comparisons loop over it, so long sequences compare
/// in native slices with a safepoint between them. The equality form
/// `_seq_scan(a, b, i, d, True)` returns -1 (equal lengths) or -2 (unequal
/// lengths) at either sequence's current end, even if `i` already passed it.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_seq_scan(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (x, y) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    let mut i = usize::try_from(vm.int_of_o(vm.arg_o(&a, 2)).unwrap_or(0)).unwrap_or(0);
    let depth = pl_depth(vm, vm.arg_o(&a, 3));
    let budget = crate::dict::walk_budget(depth);
    let mut left = budget;
    // The items in place, as the walk reads them (empty for other types).
    let (xa, xb) = (vm.seq_words(x), vm.seq_words(y));
    while let (Some(&p), Some(&q)) = (xa.get(i), xb.get(i)) {
        if p == q {
            // Identical items cost a visit per block, as in the walk.
            let at = u32::try_from(i).unwrap_or(u32::MAX);
            match crate::walk::pass_same(xa, xb, at, &mut left) {
                Ok(j) => i = j as usize,
                Err(j) => {
                    i = j as usize;
                    break;
                }
            }
            continue;
        }
        let v = |w: u64| Value::from_bits(w).unwrap_or(Value::UNDEFINED);
        if vm.eq_hard(v(p), v(q), depth + 1, &mut left) != Ok(true) {
            break;
        }
        i += 1;
    }
    let next = if a.n == 5 && i >= xa.len().min(xb.len()) {
        if xa.len() == xb.len() { -1 } else { -2 }
    } else {
        i64::try_from(i).unwrap_or(i64::MAX)
    };
    vm.walked_of(budget, left);
    vm.new_int(next)
}

/// `_dict_scan(a, b, e, d)` for two dicts at nesting `d`: the first entry
/// index from `e` of `a` that one native walk cannot match in `b` (see
/// [`Vm::dict_match_from`]), else past the last entry; `_seq_scan` for
/// dicts.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_dict_scan(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = u32::try_from(vm.int_of_o(vm.arg_o(&a, 2)).unwrap_or(0)).unwrap_or(u32::MAX);
    let depth = pl_depth(vm, vm.arg_o(&a, 3));
    let budget = crate::dict::walk_budget(depth);
    let mut left = budget;
    let (e, _) = vm.dict_match_from(vm.arg_o(&a, 0), vm.arg_o(&a, 1), e, depth, &mut left);
    vm.walked_of(budget, left);
    vm.new_int(i64::from(e))
}

/// `_more(a, b, i, d)`: from slot `i` of set `a` on, finds each
/// element in set `b` natively, inside a comparison at nesting `d` (`-1`:
/// none): `None` once all are, `False` at one that is not, `(slot,
/// element, hash)` for one only Python code can find, or the slot to go
/// on from once the walk's budget is spent, so `_ssub` takes a slice per
/// loop step.
#[cfg_attr(mm_shipped, optimize(size))]
fn pl_set_scan(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (s, o) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    let mut i = usize::try_from(vm.int_of_o(vm.arg_o(&a, 2)).unwrap_or(0)).unwrap_or(0);
    let depth = u32::try_from(vm.int_of_o(vm.arg_o(&a, 3)).unwrap_or(0)).unwrap_or(0);
    let budget = crate::dict::walk_budget(depth);
    let mut left = budget;
    let out = loop {
        let Some((x, h)) = vm.set_entry_from(s, &mut i) else {
            break Ok(Value::NONE);
        };
        if left == 0 {
            break vm.new_int(i as i64);
        }
        match vm.set_find_at(o, x, h, depth, &mut left) {
            Ok(Some(_)) => i += 1,
            Ok(None) => break Ok(Value::FALSE),
            Err(crate::dict::Hard::Py) => {
                let iv = vm.new_int(i as i64)?;
                let hv = vm.new_int(h.cast_signed())?;
                break vm.alloc_tuple(&[iv, x, hv]);
            }
            Err(crate::dict::Hard::Deep) => {
                break Err(vm.err(
                    T::RecursionError,
                    "maximum recursion depth exceeded in comparison",
                ));
            }
        }
    };
    vm.walked_of(budget, left);
    out
}

/// `_walk_eq(x, y, d)`: `x == y` decided by one native walk at nesting `d`
/// of a comparison a prelude twin took over, `None` if the walk cannot
/// (a user `__eq__`, or the budget ran out); `RecursionError` past the
/// depth limit. The twins compare items with it instead of `==`, so the
/// nesting carries across levels they run in bytecode.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_walk_eq(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let depth = pl_depth(vm, vm.arg_o(&a, 2));
    let budget = crate::dict::walk_budget(depth);
    let mut left = budget;
    let r = vm.eq_hard(vm.arg_o(&a, 0), vm.arg_o(&a, 1), depth, &mut left);
    vm.walked_of(budget, left);
    match r {
        Ok(b) => Ok(Value::from_bool(b)),
        Err(crate::dict::Hard::Py) => Ok(Value::NONE),
        Err(crate::dict::Hard::Deep) => Err(vm.err(
            T::RecursionError,
            "maximum recursion depth exceeded in comparison",
        )),
    }
}

/// `_walk_repr(x, d, ids)`: `repr(x)` from one native walk at nesting `d`
/// of a `repr` the prelude twin took over (the containers it is inside,
/// its `_REPR_IDS`, show as `...`), with the fuel left as its visit budget;
/// `None` if the budget runs out (the visits charged) or Python code must
/// run.
/// `RecursionError` past the depth limit, as natively.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_walk_repr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (x, outer) = (vm.arg_o(&a, 0), vm.arg_o(&a, 2));
    let depth = pl_depth(vm, vm.arg_o(&a, 1)) as usize;
    let limit = usize::try_from(vm.heap.memory_limit()).unwrap_or(usize::MAX);
    let mut out = NativeText::default();
    let saved = vm.exec.exc;
    let budget = crate::text::REPR_SLICE;
    match vm.repr_walk(x, &mut out, limit, depth, outer, Some(budget)) {
        Ok(Some(true)) => vm.new_str(&out),
        Ok(Some(false)) => Err(vm.err(T::MemoryError, "")),
        Ok(None) => Ok(Value::NONE),
        Err(e) if vm.exec.slow => {
            let _ = e;
            vm.exec.slow = false;
            vm.exec.exc = saved;
            Ok(Value::NONE)
        }
        Err(e) => Err(e),
    }
}

/// `_walk_ord(x, y, d)`: the order of `x` and `y` from one native walk at
/// nesting `d`: -1, 0 (`==`) or 1; 2 if unordered (NaN, sets neither
/// containing the other: every operator is false); `None` if the walk ran
/// out of budget; `NotImplemented` if Python code must decide (a user
/// method, or an unorderable pair, whose operator raises).
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_walk_ord(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    use core::cmp::Ordering as O;
    let depth = pl_depth(vm, vm.arg_o(&a, 2));
    let budget = crate::dict::walk_budget(depth);
    let mut left = budget;
    let r = vm.order_pure(vm.arg_o(&a, 0), vm.arg_o(&a, 1), depth, &mut left);
    vm.walked_of(budget, left);
    let c = match r {
        Ok(Some(O::Less)) => -1,
        Ok(Some(O::Equal)) => 0,
        Ok(Some(O::Greater)) => 1,
        Ok(None) => 2,
        Err(crate::ops::OrdErr::Py) if left == 0 => return Ok(Value::NONE),
        Err(crate::ops::OrdErr::Deep) => {
            return Err(vm.err(
                T::RecursionError,
                "maximum recursion depth exceeded in comparison",
            ));
        }
        Err(_) => return Ok(Value::NOT_IMPLEMENTED),
    };
    Ok(Value::int(c).unwrap_or(Value::NONE))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_set_insert(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let h = pl_hash_arg(vm, vm.arg_o(&a, 2))?;
    let slot = vm
        .int_of_o(vm.arg_o(&a, 3))
        .and_then(|i| usize::try_from(i).ok());
    vm.set_add_new(vm.arg_o(&a, 0), vm.arg_o(&a, 1), h, slot)?;
    Ok(stored(vm))
}

/// `_set_hashed_at(s, i)`: `([(key, stored hash), ...], j)` for set `s`'s
/// elements from slot `i`, at most `1 << 14` of them, `j` the slot after
/// the last; `None` past the end. The prelude's `_set_hashed` reads a set
/// with them a slice per call, so it never rehashes its elements (CPython
/// reuses the stored hashes) and never builds all their pairs in a step.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_set_hashed(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let mut i = usize::try_from(vm.int_of_o(vm.arg_o(&a, 1)).unwrap_or(0)).unwrap_or(0);
    let s = vm.arg_o(&a, 0);
    let mut out = Vec::new();
    while out.len() < 1 << 14 {
        let Some((k, h)) = vm.set_entry_from(s, &mut i) else {
            break;
        };
        i += 1;
        let h = vm.new_int(h.cast_signed())?;
        out.push(vm.alloc_tuple(&[k, h])?);
    }
    if out.is_empty() {
        return Ok(Value::NONE);
    }
    let list = vm.new_list(&out)?;
    let j = vm.new_int(i64::try_from(i).unwrap_or(i64::MAX))?;
    vm.alloc_tuple(&[list, j])
}

/// `_set_table(s, x)`, the prelude twins' edits of set `s`'s table: an
/// int `x` removes the entry in slot `x`, a set `x` gives `s` its table
/// ([`Vm::set_move`]), `x` being `s` settles it ([`Vm::set_settle`]),
/// `(src,)` presizes it for a merge of `src` ([`Vm::set_presize`]), and
/// `None` makes `s` a frozenset and gives it back.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_set_table(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (s, x) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if s == x {
        return vm.set_settle(s);
    } else if x.is_obj_kind(ty::TUPLE as u8) {
        // `(src,)`: presized for a merge of set or dict `src`.
        let src = vm.tuple_items(x).first().copied().unwrap_or(Value::NONE);
        vm.set_presize(s, src)?;
    } else if x == Value::NONE {
        // A set the prelude built becomes the frozenset it returns.
        vm.set_freeze(s);
        return Ok(s);
    } else if let Some(i) = vm.int_of_o(x) {
        vm.set_remove_at(s, usize::try_from(i).unwrap_or(usize::MAX));
    } else {
        vm.set_move(s, x);
    }
    Ok(Value::NONE)
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_set_exc_str(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (e, s) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if let Some(r) = e.as_obj().filter(|_| e.is_obj_kind(ty::EXC as u8)) {
        vm.set_slot(r, crate::vm::exc_slot::STR, s);
    }
    Ok(Value::NONE)
}

/// `_hash_tuple(t, i, acc, h)`: a slice of tuple `t`'s hash for `_thash`.
/// `h` a list: `t`'s hash from its items' hashes, all computed in Python
/// (a short tuple). Otherwise `acc` is the hash so far (`None` before the
/// first item) and `h`, unless `None`, item `i`'s hash, computed in
/// Python; it hashes the next items
/// natively, at most [`nstep::STEP_WORK`] units of them: the hash, or
/// `(j, acc)` when item `j` is to be hashed next in Python (its hash
/// needs Python code, or the slice is spent).
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_hash_tuple(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    use crate::dict::{XX_SEED, xx_finish, xx_lane};
    let t = vm.arg_o(&a, 0);
    if !t.is_obj_kind(ty::TUPLE as u8) {
        return Err(vm.bad_step());
    }
    let hs = vm.arg_o(&a, 3);
    if hs.is_obj_kind(ty::LIST as u8) {
        let hs = vm.list_items(hs);
        vm.burn(hs.len() as u64);
        let acc = hs
            .iter()
            .fold(XX_SEED, |acc, &h| xx_lane(acc, vm.int_of_o(h).unwrap_or(0)));
        return vm.new_int(xx_finish(acc, Some(hs.len() as u64)));
    }
    let mut i = usize::try_from(vm.int_of_o(vm.arg_o(&a, 1)).unwrap_or(0)).unwrap_or(0);
    let mut acc = match vm.arg_o(&a, 2) {
        Value::NONE => XX_SEED,
        v => vm.int_of_o(v).unwrap_or(0).cast_unsigned(),
    };
    if let Some(h) = vm.int_of_o(vm.arg_o(&a, 3)) {
        acc = xx_lane(acc, h);
        i += 1;
    }
    let n = vm.tuple_len(t);
    let start = vm.limits.work.get();
    let mut k = 0u64;
    while i < n {
        if k + vm.limits.work.get().wrapping_sub(start) >= nstep::STEP_WORK {
            break;
        }
        let x = vm.vslot(t, u32::try_from(i).unwrap_or(0));
        k += 1;
        match vm.hash(x) {
            Ok(h) => acc = xx_lane(acc, h),
            Err(Raised) if vm.exec.slow => {
                vm.exec.slow = false;
                break;
            }
            Err(e) => {
                vm.burn(k);
                return Err(e);
            }
        }
        i += 1;
    }
    vm.burn(k);
    if i >= n {
        return vm.new_int(xx_finish(acc, Some(n as u64)));
    }
    let i = vm.new_int(i64::try_from(i).unwrap_or(i64::MAX))?;
    let acc = vm.new_int(acc.cast_signed())?;
    vm.alloc_tuple(&[i, acc])
}

/// The already-packed `_sum_off` index; no new table entry or image field.
pub(crate) const fn sum_off_index() -> u32 {
    let idx = function_index("_prelude", "_sum_off");
    assert!(idx != u32::MAX, "no native _prelude._sum_off");
    idx
}

/// `_sum_off(s)`: whether `sum`'s fast int loop in the prelude stops at
/// sum `s`: unless `s` is an int (not a bool) in [-2**62, 2**62). From a
/// total in that range, an int item outside i64 takes the sum out of it,
/// so the loop needs no test of the item. One argument, as the call per
/// item is the bench Ir rule's cost, and the `SmallInt` test first, with
/// the rest cold: with a heap int's test ahead of it, a call was 53 V8
/// instructions against the 24.5 saved by the shift it replaced; now 32
/// [M]. No user code runs.
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
pub(super) fn pl_sum_off(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.arg(&a, 0);
    Ok(Value::from_bool(!s.is_int() && sum_off_big(vm, s)))
}

/// `_sum_off` for a total that is not a `SmallInt`: a bool, a heap int,
/// or another type.
#[cold]
#[inline(never)]
fn sum_off_big(vm: &Vm, s: Value) -> bool {
    s == Value::TRUE
        || s == Value::FALSE
        || !vm
            .int_of_o(s)
            .is_some_and(|i| (-(1 << 62)..1 << 62).contains(&i))
}

/// `_list_sort`'s detach (`items=None`) and reattach. Reattaching returns
/// the mutation check separately so it doesn't mask a callback exception.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_list_replace(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let target = vm.unbx(vm.arg_o(&a, 0));
    let items = vm.arg_o(&a, 1);
    if items == Value::NONE {
        return if vm.list_len(target) == 0 {
            Ok(Value::NONE)
        } else {
            vm.sort_detach(target)
        };
    }
    let modified = !vm.sort_detached(target);
    vm.list_move(target, items, 4)?;
    Ok(Value::from_bool(modified))
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_lazy(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    // With a second argument, also any builtin iterator (`_mcall`).
    let v = vm.arg_o(&a, 0);
    let fl = vm.uflags(v);
    let lazy = a.n > 1 && vm.is_iterator(v)
        || matches!(v.obj_kind().map(u16::from), Some(ty::GEN | ty::CALLITER))
        || (vm.user_class(v).is_some()
            && (fl & (crate::class::f::ITER | crate::class::f::NEXT) != 0
                || fl & crate::class::f::GETITEM != 0 && vm.container_backing(v).is_none()));
    Ok(Value::from_bool(lazy))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_native_name(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let f = vm.arg_o(&a, 0);
    match f.as_native().and_then(native) {
        Some(n) if let Some(m) = n.module() => vm.new_str(&format!("{m}.{}", n.name())),
        n => vm.intern(n.map_or("?", |n| n.name())),
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_type_name(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    let n = String::from(vm.type_name(v));
    vm.new_str(&n)
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_class_slot(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let c = vm.arg_o(&a, 0);
    let name = vm.arg_o(&a, 1);
    Ok(vm.class_lookup(c, name).unwrap_or_else(|| vm.arg_o(&a, 2)))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_index_callable(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let x = vm.arg_o(&a, 0);
    let c = vm.class_of(x);
    let name = vm.dn(Dn::Index)?;
    // Native method descriptors take the receiver explicitly, like functions.
    if let Some(method) = vm.class_lookup(c, name)
        && (method.is_obj_kind(ty::FUNC as u8)
            || method
                .as_native()
                .and_then(native)
                .is_some_and(|n| n.owner.is_some()))
    {
        return Ok(method);
    }
    vm.prelude_fn("_index_other")
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_cmp_error(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (x, y, sym) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1), vm.arg_o(&a, 2));
    let msg = format!(
        "'{}' not supported between instances of '{}' and '{}'",
        vm.str_ref(sym),
        vm.type_name(x),
        vm.type_name(y)
    );
    Err(vm.err(T::TypeError, &msg))
}

/// `__import__(name, globals=None, locals=None, fromlist=(), level=0)`:
/// the import statement's machinery (a bundled module's body runs as a
/// call request, never a nested run). A non-empty `fromlist` goes to the
/// prelude's `_import_fromlist`, which imports its submodules through
/// `__import__` again.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_import(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let name = vm.unbx(vm.arg_o(&a, 0));
    if !Vm::is_str(name) {
        return Err(vm.err(T::TypeError, "module name must be a string"));
    }
    let level = match vm.arg_o(&a, 4) {
        Value::UNDEFINED => 0,
        v => vm.int_arg(v, "")?,
    };
    if level < 0 {
        return Err(vm.err(T::ValueError, "level must be >= 0"));
    }
    if level > 0 {
        // No module of a cell is in a package, so CPython's checks end here.
        if matches!(vm.arg_o(&a, 1), Value::UNDEFINED | Value::NONE) {
            return Err(vm.err(T::KeyError, "'__name__' not in globals"));
        }
        return Err(vm.err(
            T::ImportError,
            "attempted relative import with no known parent package",
        ));
    }
    if vm.str_ref(name).is_empty() || vm.str_ref(name).starts_with('.') {
        return Err(vm.err(T::ValueError, "Empty module name"));
    }
    let fromlist = vm.arg_o(&a, 3);
    let empty = match fromlist {
        Value::UNDEFINED | Value::NONE => true,
        v if matches!(vm.type_of(v), T::list | T::tuple | T::str) => vm.len_of(v)? == 0,
        _ => false,
    };
    if empty {
        return vm.import(name, true);
    }
    let pkg = Value::from_bool(vm.is_package(&String::from(vm.str_ref(name))));
    vm.prelude_request(
        "_import_fromlist",
        alloc::vec![name, fromlist, pkg],
        Cont::None,
    )
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_hasattr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (o, n) = (vm.arg_o(&a, 0), vm.unbx(vm.arg_o(&a, 1)));
    if !Vm::is_str(n) {
        return Err(invalid_attr_name(vm, n));
    }
    // Attribute names compare by identity: intern computed ones.
    let n = vm.intern_value(n)?;
    match vm.getattr(o, n) {
        Ok(Value::UNDEFINED) => {
            // A property getter or `__getattr__` runs first.
            vm.wrap_request(Cont::HasAttr);
            Ok(Value::UNDEFINED)
        }
        Ok(_) => Ok(Value::TRUE),
        Err(Raised) if vm.exc_type(vm.exec.exc) == T::AttributeError => Ok(Value::FALSE),
        Err(e) => Err(e),
    }
}
