use super::exc_init_unbound;
use crate::cont::Cont;
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Vm};
use alloc::format;
use alloc::vec::Vec;
use mm_core::Value;

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn exc_init(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if let Some(decode) = plain_unicode_error(vm, vm.arg_o(&a, 0)) {
        return unicode_init_m(vm, a, decode);
    }
    exc_init_unbound(vm, a)
}

/// `self` of a method `name` of `UnicodeDecodeError` (`decode`) or
/// `UnicodeEncodeError`: CPython's `TypeError` for anything else.
#[doc(hidden)]
#[cfg_attr(mm_shipped, optimize(size))]
pub fn unicode_self(
    vm: &mut Vm,
    e: Value,
    decode: bool,
    name: &str,
) -> Result<mm_core::Ref, Raised> {
    if let Some(r) = e.as_obj().filter(|_| vm.unicode_decode(e) == Some(decode)) {
        return Ok(r);
    }
    let msg = format!(
        "descriptor '{name}' requires a '{}' object but received a '{}'",
        if decode {
            "UnicodeDecodeError"
        } else {
            "UnicodeEncodeError"
        },
        vm.type_name(e)
    );
    Err(vm.err(T::TypeError, &msg))
}

/// Whether `e` is a `UnicodeDecodeError` (`Some(true)`) or
/// `UnicodeEncodeError` of no user class.
#[doc(hidden)]
pub fn plain_unicode_error(vm: &Vm, e: Value) -> Option<bool> {
    if !e.is_obj_kind(ty::EXC as u8) {
        return None;
    }
    let c = vm.vslot(e, crate::vm::exc_slot::TYPE);
    if Vm::is_class(c) {
        return None;
    }
    vm.unicode_decode(e)
}

pub(super) fn unicode_decode_init(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    unicode_init_m(vm, a, true)
}

pub(super) fn unicode_encode_init(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    unicode_init_m(vm, a, false)
}

/// `UnicodeDecodeError.__init__` (`decode`) and `UnicodeEncodeError.__init__`:
/// `BaseException.__init__`'s `args`, then the five fields from them.
#[cfg_attr(mm_shipped, optimize(size))]
fn unicode_init_m(vm: &mut Vm, a: CallArgs, decode: bool) -> Result<Value, Raised> {
    let e = vm.arg_o(&a, 0);
    let r = unicode_self(vm, e, decode, "__init__")?;
    let kw = vm.kwarg(&a, 0);
    if kw.is_obj_kind(ty::DICT as u8) && vm.dict_len(kw) > 0 {
        let c = vm.class_of(e);
        let msg = format!("{}() takes no keyword arguments", vm.class_name(c));
        return Err(vm.err(T::TypeError, &msg));
    }
    let rest: Vec<Value> = (1..a.n).map(|i| vm.arg_o(&a, i)).collect();
    let t = vm.alloc_tuple(&rest)?;
    vm.set_slot(r, crate::vm::exc_slot::ARGS, t);
    if vm.unicode_init(e, decode, t)?.is_none() {
        return Ok(Value::NONE);
    }
    let d = Value::from_bool(decode);
    vm.prelude_request(
        "_unicode_init",
        alloc::vec![e, d, t, Value::NONE],
        Cont::None,
    )
}
