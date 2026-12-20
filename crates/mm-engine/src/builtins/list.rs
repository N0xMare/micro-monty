use super::constructors::seq_copy_long;
use super::sort::flag_arg;
use super::{sort_is_long, sort_values};
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Vm};
use mm_core::Value;

/// Items from which a full list grows a slice per step
/// ([`list_grow_steps`]): one copy of more takes milliseconds.
const GROW_LONG: usize = 1 << 20;

pub(super) fn list_append(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let l = vm.check_self(&a, T::list, "append")?;
    let x = vm.arg(&a, 1);
    match vm.list_try_push(l, x)? {
        Some((_, len)) if len >= GROW_LONG as u64 => {
            let len = len as usize;
            list_grow_steps(vm, l, len, len, x)
        }
        Some((buf, len)) => vm.list_grow(l, buf, len, x).map(|()| Value::NONE),
        None => Ok(Value::NONE),
    }
}

/// Full list `l` of `len` items with `x` inserted at `k`: a new buffer,
/// grown as a push grows it, of the head, `x` and the tail, a slice per
/// step (8M items copied to a fresh buffer took 35 ms in one [M]).
#[cold]
#[inline(never)]
#[cfg_attr(mm_shipped, optimize(size))]
fn list_grow_steps(vm: &mut Vm, l: Value, len: usize, k: usize, x: Value) -> Result<Value, Raised> {
    use crate::ops::Seg;
    let one = vm.alloc_tuple(&[x])?;
    let segs = [
        Seg::of(3, 0, 1, k as u64),
        Seg::of(4, 0, 1, 1),
        Seg::of(3, k as i64, 1, (len - k) as u64),
    ];
    let max = (mm_core::MAX_OBJECT_BYTES as usize / 8).max(len + 1);
    let buf = vm.alloc_items((len * 2).clamp(4, max))?;
    let buf = Value::from_ref(buf, ty::BUF as u8);
    vm.seq_build(l, Value::NONE, buf, &[l, one], &segs, len + 1, 0, 1)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn list_extend(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let l = vm.check_self(&a, T::list, "extend")?;
    let src = vm.arg_o(&a, 1);
    if let Some(r) = vm.list_extend_long(l, src) {
        return r;
    }
    // `l.extend(l)` reads the list's items, as CPython does, not a list
    // subclass's own `__iter__`.
    if vm.unbx(src) == l {
        let items = vm.list_items(l);
        vm.list_extend_values(l, &items)?;
        return Ok(Value::NONE);
    }
    vm.list_extend_from(l, src)?;
    Ok(Value::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn list_pop(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let l = vm.check_self(&a, T::list, "pop")?;
    let idx = vm.arg_o(&a, 1);
    let i = if idx == Value::UNDEFINED {
        -1
    } else {
        vm.int_arg(idx, "pop")?
    };
    let n = vm.list_len(l);
    if n == 0 {
        return Err(vm.err(T::IndexError, "pop from empty list"));
    }
    let Some(k) = Vm::norm_index(i, n) else {
        return Err(vm.err(T::IndexError, "pop index out of range"));
    };
    let v = vm.list_get(l, k);
    if k + 1 == n {
        if let Some(r) = l.as_obj() {
            vm.set_raw(r, 1, (n - 1) as u64);
            if let Some(b) = vm.list_buf(l) {
                vm.set_slot(b, u32::try_from(n - 1).unwrap_or(0), Value::UNDEFINED);
            }
        }
        return Ok(v);
    }
    vm.list_del_at(l, k, v)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn list_insert(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    use crate::ops::SEQ_LONG;
    let l = vm.check_self(&a, T::list, "insert")?;
    let i = vm.int_arg(vm.arg_o(&a, 1), "insert")?;
    let x = vm.arg_o(&a, 2);
    let len = vm.list_len(l);
    let n = i64::try_from(len).unwrap_or(0);
    let k = usize::try_from(if i < 0 { (i + n).max(0) } else { i.min(n) }).unwrap_or(0);
    let full = vm
        .list_parts(l)
        .is_none_or(|(buf, _)| u64::from(vm.obj_len(buf)) <= len as u64);
    if full && (len - k >= SEQ_LONG || len >= GROW_LONG) {
        return list_grow_steps(vm, l, len, k, x);
    }
    // In place, as CPython's `memmove`: appending grows the buffer as a
    // push does, then the tail moves up a slot (a unit per 8 items).
    vm.burn((len - k) as u64 / 8);
    vm.list_push(l, x)?;
    if let Some((buf, _)) = vm.list_parts(l) {
        let at = |i: usize| u32::try_from(i).unwrap_or(u32::MAX);
        let res = vm.heap.move_values(buf, at(k), at(k + 1), at(len - k));
        vm.hx(res)?;
        let res = vm.heap.set_values(buf, at(k), &[x]);
        vm.hx(res)?;
    }
    Ok(Value::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn list_remove(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let l = vm.check_self(&a, T::list, "remove")?;
    vm.seq_scan(l, vm.arg_o(&a, 1), 2, 0, usize::MAX)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn seq_index(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.arg_o(&a, 0);
    let n = vm.seq_words(s).len();
    let bound = |vm: &mut Vm, v: Value, d: usize| -> Result<usize, Raised> {
        if v == Value::UNDEFINED {
            return Ok(d);
        }
        if vm.int_of_o(vm.unbx(v)).is_none()
            && !Vm::is_heap_int(v)
            && vm.uflags(v) & crate::class::f::INDEX == 0
        {
            let msg = "slice indices must be integers or have an __index__ method";
            return Err(vm.err(T::TypeError, msg));
        }
        let i = crate::bytes::search_bound(vm, v, 0)?;
        let ni = i64::try_from(n).unwrap_or(0);
        Ok(usize::try_from(if i < 0 { (i + ni).max(0) } else { i.min(ni) }).unwrap_or(0))
    };
    let start = bound(vm, vm.arg_o(&a, 2), 0)?;
    let stop = bound(vm, vm.arg_o(&a, 3), n)?;
    vm.seq_scan(s, vm.arg_o(&a, 1), 1, start, stop)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn seq_count(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    vm.seq_scan(vm.arg_o(&a, 0), vm.arg_o(&a, 1), 0, 0, usize::MAX)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn list_sort(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let l = vm.check_self(&a, T::list, "sort")?;
    let key = vm.kwarg(&a, 0);
    let rev = flag_arg(vm, vm.kwarg(&a, 1))?;
    if key != Value::UNDEFINED && key != Value::NONE || sort_is_long(vm.list_len(l)) {
        // CPython detaches the items while it sorts: key calls (and, past
        // a park, anything) see `[]`. The buffer moves, not the items.
        if vm.sort_detached(l) {
            // A nested sort of the still-empty target is a no-op.
            return Ok(Value::NONE);
        }
        let xs = vm.sort_detach(l)?;
        let key = if key == Value::UNDEFINED {
            Value::NONE
        } else {
            key
        };
        return vm.sort_start(xs, key, rev, l);
    }
    let mut items = vm.collect(l)?;
    sort_values(vm, &mut items, rev, true)?;
    // Sorting cannot change the length; reuse the list's admitted backing store.
    if let Some(buf) = vm.list_buf(l) {
        let res = vm.heap.set_values(buf, 0, &items);
        vm.hx(res)?;
    }
    Ok(Value::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn list_reverse(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let l = vm.check_self(&a, T::list, "reverse")?;
    let n = vm.list_len(l);
    if n >= crate::ops::SEQ_LONG {
        let segs = [crate::ops::Seg::of(3, n as i64 - 1, -1, n as u64)];
        return vm.list_rebuild(l, Value::NONE, &[l], &segs, n);
    }
    let mut items = vm.list_items(l);
    items.reverse();
    vm.list_set_items(l, &items)?;
    Ok(Value::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn list_copy(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let l = vm.check_self(&a, T::list, "copy")?;
    if let Some(v) = seq_copy_long(vm, l, false)? {
        return Ok(v);
    }
    let items = vm.list_items(l);
    vm.new_list(&items)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn list_clear(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let l = vm.check_self(&a, T::list, "clear")?;
    vm.list_set_items(l, &[])?;
    Ok(Value::NONE)
}
