use crate::class::Dn;
use crate::cont::Cont;
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Request, Vm};
use alloc::format;
use mm_core::Value;

/// The `self` of method `name` of `owner` (a generator, a coroutine, an
/// async generator or an exception), which the method reads and writes
/// the slots of:
/// one of `kinds`, or the `TypeError` CPython's descriptor raises for any
/// other object, a generator of another kind included. Without the check
/// a dict, tuple or instance passed as `self` had its slots overwritten:
/// `BaseException.with_traceback(f, None)` emptied a function's closure
/// and a class's namespace, which share the traceback's slot, and
/// `BaseException.add_note` gave any object a `__notes__` list, a host
/// definition and a `sys` struct sequence included, past what refuses a
/// cell's writes to them (`Vm::refuse_shared_change`).
#[cfg_attr(mm_shipped, optimize(size))]
#[doc(hidden)]
pub fn own_self(
    vm: &mut Vm,
    a: &CallArgs,
    kinds: &[u16],
    owner: T,
    name: &str,
) -> Result<Value, Raised> {
    let s = vm.arg_o(a, 0);
    if kinds.iter().any(|&k| s.is_obj_kind(k as u8)) {
        return Ok(s);
    }
    // A dunder is a slot wrapper in CPython, with its own wording.
    let (owner, got) = (owner.name(), vm.type_name(s));
    let msg = if name.starts_with("__") {
        format!("descriptor '{name}' requires a '{owner}' object but received a '{got}'")
    } else {
        format!("descriptor '{name}' for '{owner}' objects doesn't apply to a '{got}' object")
    };
    Err(vm.err(T::TypeError, &msg))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn gen_send(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let g = own_self(vm, &a, &[ty::GEN], T::generator, "send")?;
    vm.call_request(g, alloc::vec![vm.arg_o(&a, 1)], Cont::GenSend)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn gen_next(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let g = vm.arg_o(&a, 0);
    if Vm::is_native_iter(g) {
        return match vm.iter_next(g) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => Err(vm.raise_stop(Value::NONE)),
            Err(Raised) if vm.exec.slow => vm.nest_next(g, Cont::None),
            Err(e) => Err(e),
        };
    }
    if g.is_obj_kind(ty::CALLITER as u8) {
        if vm.vslot(g, 1) == Value::UNDEFINED {
            return Err(vm.raise_stop(Value::NONE));
        }
        return vm.calliter_next(g, u32::MAX);
    }
    let g = own_self(vm, &a, &[ty::GEN], T::generator, "__next__")?;
    vm.call_request(g, alloc::vec![Value::NONE], Cont::GenSend)
}

/// `generator.__iter__()`: itself.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn gen_iter(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    own_self(vm, &a, &[ty::GEN], T::generator, "__iter__")
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn self_iter(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    Ok(vm.arg_o(&a, 0))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn gen_throw(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let g = own_self(vm, &a, &[ty::GEN], T::generator, "throw")?;
    let e = thrown(vm, &a)?;
    if e == Value::UNDEFINED {
        return throw_class(vm, &a, "throw");
    }
    vm.exec.request = Some(Request::Throw {
        gn: g,
        exc: e,
        cont: Cont::GenSend,
    });
    Ok(Value::UNDEFINED)
}

/// The exception `throw(type[, value[, tb]])` (and `athrow`) raise, or
/// `UNDEFINED` for a class whose instance Python code makes (an `__init__`,
/// a `__new__` or a metaclass): [`throw_class`] calls it.
///
/// CPython calls a bare class where the exception is raised, inside the
/// generator, so a constructor that fails throws its error in: here the
/// constructor's error is the exception thrown.
#[cfg_attr(mm_shipped, optimize(size))]
fn thrown(vm: &mut Vm, a: &CallArgs) -> Result<Value, Raised> {
    let (t, v) = (vm.arg_o(a, 1), vm.arg_o(a, 2));
    let bare = v == Value::UNDEFINED || v == Value::NONE;
    if !bare && v.is_obj_kind(ty::EXC as u8) {
        return Ok(v);
    }
    if t.is_obj_kind(ty::EXC as u8) {
        return Ok(t);
    }
    let class = Vm::is_class(t) && vm.class_base_t(t).is_exception();
    if !class && !vm.type_of_typeobj(t).is_some_and(T::is_exception) {
        let msg = format!(
            "exceptions must be classes or instances deriving from BaseException, not {}",
            vm.type_name(t)
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    if !bare {
        let ex = vm.raisable(t)?;
        if let Some(r) = ex.as_obj() {
            let args = vm.alloc_tuple(&[v])?;
            vm.set_slot(r, crate::vm::exc_slot::ARGS, args);
        }
        return Ok(ex);
    }
    let Ok(ex) = vm.raisable(t) else {
        // A builtin class that takes arguments (`UnicodeDecodeError`).
        return Ok(vm.exec.exc);
    };
    if class
        && (vm.user_method(ex, Dn::Init).is_some()
            || vm.user_method(ex, Dn::New).is_some()
            || vm.meta_of(t).is_some())
    {
        return Ok(Value::UNDEFINED);
    }
    Ok(ex)
}

/// `throw(cls)` (`name`) for a class Python code instantiates: the
/// prelude calls it and throws what it gives, or the error it raised.
#[cfg_attr(mm_shipped, optimize(size))]
fn throw_class(vm: &mut Vm, a: &CallArgs, name: &str) -> Result<Value, Raised> {
    let name = vm.new_str(name)?;
    let args = alloc::vec![vm.arg_o(a, 0), vm.arg_o(a, 1), name];
    vm.prelude_request("_throw_class", args, Cont::None)
}

/// `coroutine.send(v)`. A coroutine runs inside `send()` until it returns
/// or an `__await__()` iterator it awaits yields; it is then suspended and
/// `send()` returns the yielded value. An unsettled asyncio awaitable in
/// it suspends the calling task, as awaiting it would.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn coro_send(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let c = own_self(vm, &a, &[ty::CORO, ty::SLEEP], T::coroutine, "send")?;
    vm.coro_unstarted(c)?;
    if !c.is_obj_kind(ty::CORO as u8) {
        return Err(vm.err(
            T::RuntimeError,
            "micro-monty: asyncio.sleep() can only be awaited",
        ));
    }
    if vm.coro_state(c) == crate::aio::coro::SUSPENDED {
        vm.coro_deliver(c, vm.arg_o(&a, 1), crate::aio::coro::SEND);
    } else if vm.arg_o(&a, 1) != Value::NONE {
        return Err(vm.err(
            T::TypeError,
            "can't send non-None value to a just-started coroutine",
        ));
    }
    vm.call_request(c, alloc::vec![Value::NONE], Cont::CoroSend)
}

/// `coroutine.throw(exc)`: a coroutine not yet started closes, and the
/// exception propagates.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn coro_throw(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let c = own_self(vm, &a, &[ty::CORO, ty::SLEEP], T::coroutine, "throw")?;
    vm.coro_unstarted(c)?;
    let e = thrown(vm, &a)?;
    if e == Value::UNDEFINED {
        return throw_class(vm, &a, "throw");
    }
    if vm.coro_state(c) == crate::aio::coro::SUSPENDED {
        // Raised where it waits, after the iterator it awaits had its turn.
        vm.coro_deliver(c, e, crate::aio::coro::THROW);
        return vm.call_request(c, alloc::vec![Value::NONE], Cont::CoroSend);
    }
    vm.coro_close(c);
    vm.exec.exc = e;
    Err(Raised)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn coro_close(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let c = own_self(vm, &a, &[ty::CORO, ty::SLEEP], T::coroutine, "close")?;
    if vm.coro_state(c) == crate::aio::coro::RUNNING {
        return Err(vm.err(T::ValueError, "coroutine already executing"));
    }
    if vm.coro_state(c) == crate::aio::coro::SUSPENDED
        && vm.vslot(c, crate::aio::coro::AWAITER) == Value::NONE
    {
        // `GeneratorExit` thrown in; a yield instead is an error.
        return vm.prelude_request("_coro_close", alloc::vec![c], Cont::None);
    }
    vm.coro_close(c);
    Ok(Value::NONE)
}

/// `coroutine.__await__()`: an iterator that drives the coroutine.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn coro_await(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let c = own_self(vm, &a, &[ty::CORO, ty::SLEEP], T::coroutine, "__await__")?;
    vm.prelude_request("_coro_wrapper", alloc::vec![c], Cont::None)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn gen_close(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let g = own_self(vm, &a, &[ty::GEN], T::generator, "close")?;
    if vm.gen_state(g) != crate::generator::g::SUSPENDED {
        if vm.gen_state(g) == crate::generator::g::RUNNING {
            return Err(vm.err(T::ValueError, "generator already executing"));
        }
        // Not running: no frame to leave, so the caller's handled
        // exception stays (`gen_done` would set it from `OUTER`).
        vm.gen_over(g);
        return Ok(Value::NONE);
    }
    let e = vm.new_exception(T::GeneratorExit, &[])?;
    vm.exec.request = Some(Request::Throw {
        gn: g,
        exc: e,
        cont: Cont::Close,
    });
    Ok(Value::UNDEFINED)
}
