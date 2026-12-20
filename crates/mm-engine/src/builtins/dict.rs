use super::constructors::dict_build;
use crate::cont::Cont;
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Vm};
use mm_core::Value;

pub(super) fn dict_get(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let d = vm.check_self(&a, T::dict, "get")?;
    let dflt = vm.arg_o(&a, 2);
    match vm.dict_get(d, vm.arg_o(&a, 1))? {
        Some(v) => Ok(v),
        None => Ok(if dflt == Value::UNDEFINED {
            Value::NONE
        } else {
            dflt
        }),
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_pop(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let d = vm.check_self(&a, T::dict, "pop")?;
    let k = vm.arg_o(&a, 1);
    if let Some(v) = vm.dict_del(d, k)? {
        Ok(v)
    } else {
        let dflt = vm.arg_o(&a, 2);
        if dflt != Value::UNDEFINED {
            return Ok(dflt);
        }
        Err(vm.err_value(T::KeyError, k))
    }
}

/// A dict view's kind word (0 keys, 1 values, 2 items) with this bit: made
/// through a dict subclass's instance, whose keys view does not presize a
/// set as its dict (`dictviews_to_set` presizes for an exact dict only).
pub(crate) const VIEW_SUB: u64 = 4;

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn view(vm: &mut Vm, a: &CallArgs, kind: u64, name: &str) -> Result<Value, Raised> {
    // `keys` gets a subclass's instance as itself (`keeps_instance`).
    let s = vm.arg_o(a, 0);
    let d = vm.unbx(s);
    if vm.type_of(d) != T::dict {
        vm.check_self(a, T::dict, name)?;
    }
    let kind = if s == d { kind } else { kind | VIEW_SUB };
    let r = {
        let res = vm.heap.alloc_init(ty::VIEW, 0, &[d], &[kind]);
        vm.hx(res)
    }?;
    Ok(Value::from_ref(r, ty::VIEW as u8))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_keys(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    view(vm, &a, 0, "keys")
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_values(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    view(vm, &a, 1, "values")
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_items(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    view(vm, &a, 2, "items")
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_setdefault(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let d = vm.check_self(&a, T::dict, "setdefault")?;
    let k = vm.arg_o(&a, 1);
    if let Some(v) = vm.dict_get(d, k)? {
        return Ok(v);
    }
    let dflt = vm.arg_o(&a, 2);
    let v = if dflt == Value::UNDEFINED {
        Value::NONE
    } else {
        dflt
    };
    // A big table grows in steps; the request's value is `v` (register 2).
    // `k` hashed natively in `dict_get`, so hashing it again runs no
    // Python code.
    let h = vm.key_hash(k)?;
    vm.dict_setdefault_new(d, k, h, v)?;
    Ok(if vm.exec.request.is_some() {
        Value::UNDEFINED
    } else {
        v
    })
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_update(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let d = vm.check_self(&a, T::dict, "update")?;
    dict_build(vm, &a, d, crate::set::res::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_copy(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    use crate::set::{act, phase};
    // A subclass's instance as itself (`keeps_instance`): one with its own
    // `__iter__` copies as `dict(s)` does, CPython's `dict_merge`.
    let s = vm.arg_o(&a, 0);
    let d = vm.unbx(s);
    if vm.type_of(d) != T::dict {
        vm.check_self(&a, T::dict, "copy")?;
    }
    if vm.uflags(s) & crate::class::f::ITER != 0 {
        let t = vm.alloc_tuple(&[s])?;
        return vm.prelude_request("_dict", alloc::vec![t, vm.render.missing], Cont::None);
    }
    let out = vm.new_dict()?;
    vm.bulk(&[out, d], phase(act::DICT, 0, 1, 0), 0, true)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_clear(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let d = vm.check_self(&a, T::dict, "clear")?;
    vm.dict_clear(d)?;
    Ok(Value::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_popitem(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let d = vm.check_self(&a, T::dict, "popitem")?;
    let Some((k, v)) = vm.dict_pop_last(d) else {
        return Err(vm.err(T::KeyError, "popitem(): dictionary is empty"));
    };
    vm.alloc_tuple(&[k, v])
}
