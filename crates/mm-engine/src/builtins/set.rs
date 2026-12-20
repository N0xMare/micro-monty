use super::prelude::view_dict;
use super::slots::stored;
use crate::nstep;
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Vm};
use mm_core::Value;

pub(super) fn set_add(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.check_self(&a, T::set, "add")?;
    vm.set_add(s, vm.arg_o(&a, 1))?;
    Ok(stored(vm))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_remove(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.check_self(&a, T::set, "remove")?;
    let k = vm.arg_o(&a, 1);
    if vm.set_discard(s, k)? {
        Ok(Value::NONE)
    } else {
        Err(vm.err_value(T::KeyError, k))
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_discard(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.check_self(&a, T::set, "discard")?;
    vm.set_discard(s, vm.arg_o(&a, 1))?;
    Ok(Value::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_pop(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.check_self(&a, T::set, "pop")?;
    vm.set_pop(s)
}

/// `s <op> o` for a set method's argument `o`, any iterable, in steps.
#[cfg_attr(mm_shipped, optimize(size))]
fn set_with(vm: &mut Vm, op: mm_compile::ast::BinOp, s: Value, o: Value) -> Result<Value, Raised> {
    use crate::set::{act, phase};
    use mm_compile::ast::BinOp;
    // A set subclass's instance is read as its set (`PyAnySet_Check`).
    let o = if vm.backing(o).is_some_and(Vm::is_set) {
        vm.unbx(o)
    } else {
        o
    };
    if Vm::is_set(o) {
        return vm.set_binop(op, s, o, false, true, 0);
    }
    if op == BinOp::BitAnd {
        let regs = early_srcs(vm, s, o)?;
        return vm.bulk(&regs, phase(act::AND, 0, 1, 2), 0, true);
    }
    let probe_dict = o.is_obj_kind(ty::DICT as u8) && vm.set_len(s) >> 2 <= vm.dict_len(o);
    let o = if op == BinOp::Sub && o.is_obj_kind(ty::DICT as u8) && !probe_dict {
        vm.get_iter(o)?
    } else {
        o
    };
    let src = vm.bulk_src(o, true)?;
    let out = vm.new_set_like(s)?;
    let prog = match op {
        BinOp::Sub if probe_dict => phase(act::SUB, 0, 2, 1),
        BinOp::Sub => phase(act::ADD, 0, 2, 0) | phase(act::DISCARD, 0, 1, 0) << 16,
        // CPython's `set_symmetric_difference`: the set of `o`'s items
        // (its duplicates once), then each element of `s` toggled in.
        BinOp::BitXor => phase(act::ADD, 0, 1, 0) | phase(act::TOGGLE, 0, 2, 0) << 16,
        _ => phase(act::ADD, 0, 2, 0) | phase(act::ADD, 0, 1, 0) << 16,
    };
    vm.bulk(&[out, src, s], prog, 0, true)
}

/// The source of an intersection or subset test with `o`, which CPython
/// stops reading once the answer is known: read in place (a dict's keys
/// or items view through its dict), or else the prelude twin iterates `o`
/// lazily, as CPython does, so a generator is read no further.
#[cfg_attr(mm_shipped, optimize(size))]
fn early_src(vm: &mut Vm, o: Value) -> Result<(Value, u64), Raised> {
    if !in_place(vm, o) {
        return Err(vm.need_py());
    }
    vm.view_src(o)
}

/// Whether a bulk operation reads `o` in place: a list, tuple, set, dict,
/// range or dict view.
#[cfg_attr(mm_shipped, optimize(size))]
fn in_place(vm: &Vm, o: Value) -> bool {
    matches!(
        o.obj_kind().map(u16::from),
        Some(ty::LIST | ty::TUPLE | ty::SET | ty::DICT | ty::RANGE)
    ) || matches!(vm.type_of(o), T::dict_keys | T::dict_items)
}

/// The registers of an intersection with an iterable. Dict keys are
/// taken through its iterator, so they are hashed again and mutations
/// during hashing or equality are detected by the iterator.
#[cfg_attr(mm_shipped, optimize(size))]
fn early_srcs(vm: &mut Vm, s: Value, o: Value) -> Result<[Value; 3], Raised> {
    let o = if o.is_obj_kind(ty::DICT as u8) {
        vm.get_iter(o)?
    } else {
        o
    };
    Ok([vm.new_set_like(s)?, vm.bulk_src(o, true)?, s])
}

/// A set method over `*others`: the twin drives one stepped call per
/// source, never retrying an earlier one after a later one has started.
#[cfg_attr(mm_shipped, optimize(size))]
fn set_many(
    vm: &mut Vm,
    a: &CallArgs,
    owner: T,
    op: mm_compile::ast::BinOp,
    name: &str,
) -> Result<Value, Raised> {
    use crate::set::{act, phase};
    let s = vm.check_self(a, owner, name)?;
    match a.n {
        1 => {
            let out = vm.new_set_like(s)?;
            vm.bulk(&[out, s], phase(act::ADD, 0, 1, 0), 0, true)
        }
        2 => set_with(vm, op, s, vm.arg_o(a, 1)),
        _ => Err(vm.need_py()),
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_union(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_many(vm, &a, T::set, mm_compile::ast::BinOp::BitOr, "union")
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_intersection(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_many(
        vm,
        &a,
        T::set,
        mm_compile::ast::BinOp::BitAnd,
        "intersection",
    )
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_difference(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_many(vm, &a, T::set, mm_compile::ast::BinOp::Sub, "difference")
}

pub(super) fn frozenset_union(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_many(vm, &a, T::frozenset, mm_compile::ast::BinOp::BitOr, "union")
}

pub(super) fn frozenset_intersection(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_many(
        vm,
        &a,
        T::frozenset,
        mm_compile::ast::BinOp::BitAnd,
        "intersection",
    )
}

pub(super) fn frozenset_difference(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_many(
        vm,
        &a,
        T::frozenset,
        mm_compile::ast::BinOp::Sub,
        "difference",
    )
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_symmetric_difference(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.check_anyset(&a, "symmetric_difference")?;
    set_with(vm, mm_compile::ast::BinOp::BitXor, s, vm.arg_o(&a, 1))
}

/// `s.<op>_update(o)` in place (CPython's `set_ior` and friends; any
/// iterable `o` through [`set_with`] for `&` and `^`).
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_inplace(
    vm: &mut Vm,
    op: mm_compile::ast::BinOp,
    s: Value,
    o: Value,
) -> Result<Value, Raised> {
    use crate::set::{act, phase, res};
    use mm_compile::ast::BinOp;
    // A set subclass's instance is read as its set (`PyAnySet_Check`).
    let o = if vm.backing(o).is_some_and(Vm::is_set) {
        vm.unbx(o)
    } else {
        o
    };
    if Vm::is_set(o) {
        return vm.set_binop(op, s, o, true, true, res::NONE);
    }
    if op == BinOp::BitAnd {
        let regs = early_srcs(vm, s, o)?;
        let p = phase(act::AND, 0, 1, 2) | phase(act::MOVE, 2, 0, 0) << 16;
        return vm.bulk(&regs, p, res::NONE, true);
    }
    let dict = o.is_obj_kind(ty::DICT as u8);
    let src = if op == BinOp::Sub && dict {
        vm.get_iter(o)?
    } else {
        o
    };
    let src = vm.bulk_src(src, true)?;
    let (regs, prog): (&[Value], u64) = match op {
        BinOp::BitXor if !dict => {
            let tmp = vm.new_set()?;
            let p = phase(act::ADD, 2, 1, 0) | phase(act::TOGGLE, 0, 2, 0) << 16;
            return vm.bulk(&[s, src, tmp], p, res::NONE, true);
        }
        BinOp::BitXor => (&[s, src], phase(act::TOGGLE, 0, 1, 0)),
        BinOp::Sub => (&[s, src], phase(act::DISCARD, 0, 1, 0)),
        _ => (&[s, src], phase(act::ADD, 0, 1, 0)),
    };
    vm.bulk(regs, prog, res::NONE, true)
}

#[cfg_attr(mm_shipped, optimize(size))]
fn set_update_many(
    vm: &mut Vm,
    a: &CallArgs,
    op: mm_compile::ast::BinOp,
    name: &str,
) -> Result<Value, Raised> {
    let s = vm.check_self(a, T::set, name)?;
    match a.n {
        1 if op == mm_compile::ast::BinOp::BitAnd => set_inplace(vm, op, s, s),
        1 => Ok(Value::NONE),
        2 => set_inplace(vm, op, s, vm.arg_o(a, 1)),
        _ => Err(vm.need_py()),
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_symmetric_difference_update(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_update_many(
        vm,
        &a,
        mm_compile::ast::BinOp::BitXor,
        "symmetric_difference_update",
    )
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_intersection_update(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_update_many(
        vm,
        &a,
        mm_compile::ast::BinOp::BitAnd,
        "intersection_update",
    )
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_difference_update(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_update_many(vm, &a, mm_compile::ast::BinOp::Sub, "difference_update")
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_isdisjoint(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    use crate::set::{act, phase, res};
    let s = vm.check_anyset(&a, "isdisjoint")?;
    let o = vm.arg_o(&a, 1);
    if o == s {
        return Ok(Value::from_bool(vm.set_len(s) == 0));
    }
    // CPython's `set_isdisjoint`: the smaller set's elements probe the
    // larger; any other iterable's items probe `s`.
    // Anything but a set is read in place or by the prelude twin, which
    // stops at the first common item.
    let (src, other, items) = if Vm::is_set(o) && vm.set_len(o) > vm.set_len(s) {
        (s, o, 0)
    } else if Vm::is_set(o) {
        (o, s, 0)
    } else {
        let (src, items) = early_src(vm, o)?;
        (src, s, items)
    };
    vm.bulk(
        &[src, other],
        phase(act::DISJOINT | items, 0, 0, 1),
        res::TRUE,
        true,
    )
}

/// `dict_keys.isdisjoint` / `dict_items.isdisjoint`.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn view_isdisjoint(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (mut v, mut o) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if v == o {
        return Ok(Value::from_bool(vm.len_of(v)? == 0));
    }
    // CPython's `dictviews_isdisjoint`: a longer set or view is probed by
    // the view's items.
    let setlike = |t: T| matches!(t, T::set | T::frozenset | T::dict_keys | T::dict_items);
    if setlike(vm.type_of(vm.unbx(o))) && vm.len_of(vm.unbx(o))? > vm.len_of(v)? {
        if vm.user_class(o).is_some() {
            return Err(vm.need_py());
        }
        (v, o) = (o, v);
    }
    if !in_place(vm, o) {
        return Err(vm.need_py());
    }
    // A dict's keys probed by items read in place go in steps, a lookup
    // along a long chain a slice per step (AE1, `Vm::dict_has_from`).
    let d = view_dict(vm, v);
    if vm.type_of(v) == T::dict_keys && d.is_obj_kind(ty::DICT as u8) {
        use crate::set::{act, phase, res};
        let (src, items) = vm.view_src(o)?;
        return vm.bulk(
            &[src, d],
            phase(act::DISJOINT | items, 0, 0, 1),
            res::TRUE,
            true,
        );
    }
    // Lookups of keys with equal hashes are charged by the slots they
    // pass: past a step's work the twin goes on, a safepoint per item.
    let start = vm.limits.work.get();
    for &x in &vm.collect(o)? {
        if vm.limits.work.get().wrapping_sub(start) >= nstep::STEP_WORK {
            return Err(vm.need_py());
        }
        if vm.contains(v, x)? {
            return Ok(Value::FALSE);
        }
    }
    Ok(Value::TRUE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_fromkeys(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    use crate::set::{act, phase};
    // A subclass builds an instance of itself (the prelude twin); the
    // receiver may be the class or an instance.
    let c = vm.arg_o(&a, 0);
    if c != vm.type_obj(T::dict) && vm.type_of(c) != T::dict {
        return Err(vm.need_py());
    }
    let keys = vm.bulk_src(vm.arg_o(&a, 1), false)?;
    let v = match vm.arg_o(&a, 2) {
        Value::UNDEFINED => Value::NONE,
        v => v,
    };
    let d = vm.new_dict()?;
    vm.bulk(&[d, keys, v], phase(act::KEYS, 0, 1, 2), 0, true)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_update(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    set_update_many(vm, &a, mm_compile::ast::BinOp::BitOr, "update")
}

/// `a <= b` (`sub`) or `a >= b` for set `a`, `b` any iterable (made a
/// set first, as CPython does), in steps.
#[cfg_attr(mm_shipped, optimize(size))]
fn set_subset(vm: &mut Vm, a: Value, b: Value, sub: bool) -> Result<Value, Raised> {
    use crate::set::{act, phase, res};
    let (x, y) = if sub { (a, b) } else { (b, a) };
    if Vm::is_set(x) && Vm::is_set(y) {
        if vm.set_len(x) > vm.set_len(y) {
            return Ok(Value::FALSE);
        }
        return vm.bulk(&[x, y], phase(act::SUBSET, 0, 0, 1), res::TRUE, true);
    }
    let (src, items) = early_src(vm, b)?;
    if sub {
        // CPython's `len(a.intersection(b)) == len(a)`, the intersection
        // stopping once it holds all of `a`.
        let tmp = vm.new_set()?;
        let p = phase(act::AND | items, 2, 1, 0) | phase(act::SUBSET, 0, 0, 2) << 16;
        return vm.bulk(&[a, src, tmp], p, res::TRUE, true);
    }
    // Every item of `b` in `a`: the first missing one decides.
    vm.bulk(
        &[a, src],
        phase(act::SUBSET | items, 0, 1, 0),
        res::TRUE,
        true,
    )
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_issubset(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.check_anyset(&a, "issubset")?;
    set_subset(vm, s, vm.arg_o(&a, 1), true)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_issuperset(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.check_anyset(&a, "issuperset")?;
    set_subset(vm, s, vm.arg_o(&a, 1), false)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_copy(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    use crate::set::{act, phase};
    let s = vm.check_anyset(&a, "copy")?;
    if vm.set_frozen(s) {
        return Ok(s);
    }
    let out = vm.new_set()?;
    vm.bulk(&[out, s], phase(act::ADD, 0, 1, 0), 0, true)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_clear(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.check_self(&a, T::set, "clear")?;
    vm.set_clear(s)?;
    Ok(Value::NONE)
}
