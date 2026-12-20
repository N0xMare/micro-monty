use super::sort::flag_arg;
use crate::class::Dn;
use crate::cont::{Cont, check};
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Request, Vm};
use alloc::format;
use alloc::vec::Vec;
use mm_core::Value;

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_float(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let mut v = vm.arg_o(&a, 0);
    if v == Value::UNDEFINED {
        return Ok(Value::float(0.0));
    }
    if let Some(f) = vm.num_to_f64(v)? {
        return Ok(Value::float(f));
    }
    if vm.user_class(v).is_some() {
        if vm
            .dunder(v, Dn::Float)
            .is_some_and(|m| m == Value::NONE || m.as_native().is_none())
        {
            // `__float__`: the prelude twin names the class in its errors.
            return Err(vm.need_py());
        }
        if !vm.num_backed(v)
            && let Some(r) = vm.dunder_call(v, Dn::Index, &[], Cont::Check(check::INDEX_FLOAT))?
        {
            return Ok(r);
        }
        // A builtin-type subclass converts as its value.
        let b = vm.unbx(v);
        if let Some(f) = vm.num_to_f64(b)? {
            return Ok(Value::float(f));
        }
        if Vm::is_str(b) {
            v = b;
        }
    }
    if Vm::is_str(v) || Vm::is_bytes_like(v) {
        return vm.num_from_text(v);
    }
    Err(vm.err(
        T::TypeError,
        &format!(
            "float() argument must be a string or a real number, not '{}'",
            vm.type_name(v)
        ),
    ))
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_bool(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    if v != Value::UNDEFINED
        && let Some(r) = vm.op_truth(v, crate::cont::truth::BOOL, 0)?
    {
        return Ok(r);
    }
    Ok(Value::from_bool(v != Value::UNDEFINED && vm.truthy(v)))
}

/// A copy of long list or tuple `v`, or of the items a builtin iterator
/// over one has left ([`Vm::seq_items_left`]), as a list or a tuple, a
/// slice per step; `None` for anything else.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn seq_copy_long(vm: &mut Vm, v: Value, tuple: bool) -> Result<Option<Value>, Raised> {
    let Some((seq, seg)) = vm.seq_items_left(v) else {
        return Ok(None);
    };
    let n = seg.count as usize;
    if n < crate::ops::SEQ_LONG {
        return Ok(None);
    }
    // Charged by the steps that copy it, as a slice copy is (a unit per
    // 8 items), not up front, so no fuel slice is overdrawn.
    let r = vm.seq_new(tuple, &[seq], &[seg], n)?;
    if seq != v {
        vm.seq_iter_end(v);
    }
    Ok(Some(r))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_list(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    if v == Value::UNDEFINED {
        return vm.new_list(&[]);
    }
    if let Some(l) = seq_copy_long(vm, v, false)? {
        return Ok(l);
    }
    if let Some(l) = vm.range_seq(v, false)? {
        return Ok(l);
    }
    let items = vm.collect(v)?;
    vm.new_list(&items)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_tuple(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    if v == Value::UNDEFINED {
        return vm.alloc_tuple(&[]);
    }
    if v.is_obj_kind(ty::TUPLE as u8) {
        return Ok(v);
    }
    if let Some(t) = seq_copy_long(vm, v, true)? {
        return Ok(t);
    }
    if let Some(t) = vm.range_seq(v, true)? {
        return Ok(t);
    }
    let items = vm.collect(v)?;
    vm.alloc_tuple(&items)
}

/// The bulk phase that fills dict `out` (register 0) from `update()`
/// source `src` (register `reg`): a dict's entries as they are, any other
/// iterable's pairs, read as a list. A user mapping's `keys()` decides
/// in the prelude twin.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn dict_fill_phase(vm: &mut Vm, src: Value, reg: u64) -> Result<(Value, u64), Raised> {
    use crate::set::{act, phase};
    let (src, view) = match vm.backing(src) {
        Some(b) if b.is_obj_kind(ty::DICT as u8) && vm.uflags(src) & crate::class::f::ITER == 0 => {
            (b, 0)
        }
        // A dict's items view: its pairs, as the dict's entries, with the
        // error of an iterator over them when the dict changes size.
        _ if vm.type_of(src) == T::dict_items && vm.vslot(src, 0).is_obj_kind(ty::DICT as u8) => {
            (vm.vslot(src, 0), act::VIEW)
        }
        _ => (src, 0),
    };
    if src.is_obj_kind(ty::DICT as u8) {
        return Ok((src, phase(act::DICT | view, 0, reg, 0)));
    }
    if vm.user_class(src).is_some() && vm.backing(src).is_none() {
        return Err(vm.need_py());
    }
    Ok((vm.bulk_src(src, false)?, phase(act::PAIRS, 0, reg, 0)))
}

/// `dict(src, **kw)` into `d` (value `res`), in steps.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_build(vm: &mut Vm, a: &CallArgs, d: Value, res: u64) -> Result<Value, Raised> {
    let mut regs = [d, Value::NONE, Value::NONE];
    let mut prog = 0;
    let mut k = 0;
    for (src, reg) in [
        (vm.arg_o(a, 1 - u32::from(res == 0)), 1),
        (vm.kwarg(a, 0), 2),
    ] {
        if src != Value::UNDEFINED {
            let (src, p) = dict_fill_phase(vm, src, reg)?;
            regs[reg as usize] = src;
            prog |= p << (16 * k);
            k += 1;
        }
    }
    vm.bulk(&regs, prog, res, true)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_dict(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let d = vm.new_dict()?;
    dict_build(vm, &a, d, 0)
}

/// `set(src)` (a frozenset with `frozen`), in steps.
#[cfg_attr(mm_shipped, optimize(size))]
fn set_build(vm: &mut Vm, src: Value, frozen: bool) -> Result<Value, Raised> {
    use crate::set::{act, phase};
    let s = vm.new_set()?;
    if frozen {
        vm.set_freeze(s);
    }
    if src == Value::UNDEFINED {
        return Ok(s);
    }
    let (src, items) = vm.view_src(src)?;
    vm.bulk(&[s, src], phase(act::ADD | items, 0, 1, 0), 0, true)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_set(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_build(vm, vm.arg_o(&a, 0), false)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_frozenset(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let src = vm.arg_o(&a, 0);
    if vm.type_of(src) == T::frozenset {
        return Ok(src);
    }
    set_build(vm, src, true)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_range(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let mut nums = [0i64; 3];
    for i in 0..a.n {
        nums[i as usize] = vm.int_arg(vm.arg_o(&a, i), "range")?;
    }
    let (start, stop, step) = match a.n {
        1 => (0, nums[0], 1),
        2 => (nums[0], nums[1], 1),
        _ => (nums[0], nums[1], nums[2]),
    };
    if step == 0 {
        return Err(vm.err(T::ValueError, "range() arg 3 must not be zero"));
    }
    vm.new_range(start, stop, step)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_type(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let kw = vm.kwarg(&a, 0);
    let kw = if kw == Value::UNDEFINED || vm.dict_len(kw) == 0 {
        Value::NONE
    } else {
        kw
    };
    if a.n == 1 && kw != Value::NONE {
        return Err(vm.err(T::TypeError, "type() takes no keyword arguments"));
    }
    match a.n {
        1 => Ok(vm.class_of(vm.arg_o(&a, 0))),
        3 => {
            let (name, bases, ns) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1), vm.arg_o(&a, 2));
            // A base's metaclass other than `type` (ABCMeta, EnumType, ...)
            // builds the class, as CPython's winning metaclass does.
            if bases.is_obj_kind(ty::TUPLE as u8)
                && let Some(m) = vm
                    .tuple_items(bases)
                    .into_iter()
                    .find_map(|b| vm.meta_of(b))
            {
                vm.exec.request = Some(Request::Call {
                    func: m,
                    args: alloc::vec![name, bases, ns].into(),
                    kw,
                    cont: Cont::None,
                    outer: Cont::None,
                });
                return Ok(Value::UNDEFINED);
            }
            vm.type_new(name, bases, ns, kw, Value::NONE)
        }
        _ => Err(vm.err(T::TypeError, "type() takes 1 or 3 arguments")),
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_enumerate(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    // The start before the iterable, as CPython's `PyNumber_Index`: an int
    // subclass counts as its int, whatever its `__index__`; another type
    // with `__index__` goes to the twin, which reads it there.
    // The count: an `i64` in raw word 2 while it fits, else an int in
    // value slot 1 with raw word 2 at `i64::MAX` (`Vm::enum_big`).
    let mut start = vm.arg_o(&a, 1);
    if vm.int_of_o(start).is_none() && vm.backing(start).is_some_and(Vm::is_intlike) {
        start = vm.unbx(start);
    }
    let (n, big) = if start == Value::UNDEFINED {
        (0, Value::NONE)
    } else if Vm::is_heap_int(start) && vm.int_of_o(start).is_none() {
        (i64::MAX, start)
    } else {
        (vm.int_arg(start, "start")?, Value::NONE)
    };
    let it = vm.get_iter(vm.arg_o(&a, 0))?;
    if !Vm::is_native_iter(it) {
        return Err(vm.need_py());
    }
    let r = {
        let res = vm
            .heap
            .alloc_init(ty::ENUMERATE, 0, &[it, big], &[n.cast_unsigned()]);
        vm.hx(res)
    }?;
    Ok(Value::from_ref(r, ty::ENUMERATE as u8))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_zip(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if flag_arg(vm, vm.kwarg(&a, 0))? {
        return Err(vm.need_py());
    }
    if a.n as usize > crate::ops::LONG_NEXT {
        // Their iterators are taken in the prelude, one per safepoint: 2M
        // arguments were one 55 to 57 ms step [M]. Read off the stack, not
        // through `args_vec`: a size-optimized caller of `arg_o` that is not
        // inlined loses its promoted arguments on wasm (`Vm::arg_o`).
        let base = a.base as usize;
        let args = vm.exec.stack[base..base + a.n as usize].to_vec();
        let l = vm.new_list(&args)?;
        return vm.prelude_request("_zip_long", alloc::vec![l], Cont::None);
    }
    let mut iters = Vec::with_capacity(a.n as usize);
    for i in 0..a.n {
        let it = vm.get_iter(vm.arg_o(&a, i))?;
        if !Vm::is_native_iter(it) {
            return Err(vm.need_py());
        }
        iters.push(it);
    }
    let t = vm.alloc_tuple(&iters)?;
    let r = {
        let res = vm.heap.alloc_init(ty::ZIP, 0, &[t], &[]);
        vm.hx(res)
    }?;
    Ok(Value::from_ref(r, ty::ZIP as u8))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_slice(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let get = |vm: &Vm, i| {
        let v = vm.arg_o(&a, i);
        if v == Value::UNDEFINED {
            Value::NONE
        } else {
            v
        }
    };
    let parts = if a.n == 1 {
        [Value::NONE, get(vm, 0), Value::NONE]
    } else {
        [get(vm, 0), get(vm, 1), get(vm, 2)]
    };
    let r = {
        let res = vm.heap.alloc_init(ty::SLICE, 0, &parts, &[]);
        vm.hx(res)
    }?;
    Ok(Value::from_ref(r, ty::SLICE as u8))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_object(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    let o = vm.type_obj(T::object);
    vm.new_instance(o, 0)
}
