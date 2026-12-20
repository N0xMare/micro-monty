#[cfg(feature = "asyncio")]
use crate::cont::Cont;
use crate::types::{T, ty};
#[cfg(feature = "asyncio")]
use crate::vm::Request;
use crate::vm::{CallArgs, Raised, Vm};
#[cfg(feature = "asyncio")]
use alloc::format;
use mm_core::Value;

#[cfg(feature = "asyncio")]
#[cfg_attr(all(mm_shipped, not(target_arch = "wasm32")), optimize(size))]
pub(super) fn aio_gather(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let items = vm.args_vec(&a);
    let keep = vm.kwarg(&a, 0);
    let keep = keep != Value::UNDEFINED && vm.truthy(keep);
    vm.gather(&items, keep)
}

/// `_aio_run(main, root)`: `asyncio.run(main)` runs `root`, the prelude's
/// coroutine that awaits `main` and then shuts the loop down.
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_run(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (c, root) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    // `asyncio.sleep()` is a coroutine on CPython.
    if (!c.is_obj_kind(ty::CORO as u8) && !c.is_obj_kind(ty::SLEEP as u8))
        || !root.is_obj_kind(ty::CORO as u8)
    {
        return Err(vm.err(
            T::TypeError,
            "An asyncio.Future, a coroutine or an awaitable is required",
        ));
    }
    // The dispatch loop runs the coroutine in place (no nested loop).
    vm.exec.request = Some(Request::Run(root));
    Ok(Value::UNDEFINED)
}

/// `asyncio.create_task(coro)`: only inside a running loop, as CPython's
/// (`loop.create_task()` and the prelude take [`aio_create_task`]). The
/// error is CPython's text, then what to do instead; `ensure_future` and
/// `shield` of a coroutine come through here too.
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_create_task_running(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if !vm.loop_running() {
        return Err(vm.err(
            T::RuntimeError,
            "no running event loop; await in this cell, or create the task inside asyncio.run()",
        ));
    }
    aio_create_task(vm, a)
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_create_task(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let c = vm.arg_o(&a, 0);
    // `asyncio.sleep()` is a coroutine on CPython.
    if !c.is_obj_kind(ty::CORO as u8) && !c.is_obj_kind(ty::SLEEP as u8) {
        let r = vm.repr_whole(c)?;
        return Err(vm.err(T::TypeError, &format!("a coroutine was expected, got {r}")));
    }
    let name = vm.kwarg(&a, 0);
    let context = vm.kwarg(&a, 1);
    if context != Value::UNDEFINED && context != Value::NONE {
        let name = if name == Value::UNDEFINED {
            Value::NONE
        } else {
            name
        };
        return vm.prelude_request("_aio_create_ctx", alloc::vec![c, name, context], Cont::None);
    }
    match name {
        Value::UNDEFINED | Value::NONE => vm.spawn(c),
        n if Vm::is_str(n) => vm.spawn_named(c, n),
        // `str(name)` may run Python code.
        n => vm.prelude_request("_aio_create_named", alloc::vec![c, n], Cont::None),
    }
}

/// `_mm.aio_unretrieved()`: the failed tasks and futures whose exception
/// nobody retrieved, which stop being tracked.
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_unretrieved(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    let all = vm.take_unretrieved();
    vm.new_list(&all)
}

/// `_mm.aio_escape()`: raises the `KeyboardInterrupt` or `SystemExit` a
/// task raised during this `asyncio.run`, as the loop let it out (no
/// context: CPython's leaves the loop, not a handler).
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_escape(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    let e = core::mem::replace(&mut vm.sched.escape, Value::NONE);
    if e == Value::NONE {
        return Ok(Value::NONE);
    }
    vm.exec.handled = Value::NONE;
    vm.exec.exc = e;
    Err(Raised)
}

/// `_mm.aio_task_ctx(task, d)`: the task (not started) runs in dict `d`.
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_task_ctx(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (t, d) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if !t.is_obj_kind(ty::TASK as u8) || !d.is_obj_kind(ty::DICT as u8) {
        return Err(vm.err(T::TypeError, "a task and a context dict are required"));
    }
    vm.set_task_context(t, d);
    Ok(Value::NONE)
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_get_name(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    vm.task_name(vm.arg_o(&a, 0))
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_set_name(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (t, v) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if Vm::is_str(v) {
        vm.set_task_name(t, v)?;
        return Ok(Value::NONE);
    }
    vm.prelude_request("_aio_set_name", alloc::vec![t, v], Cont::None)
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_name_set(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (t, v) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if !t.is_obj_kind(ty::TASK as u8) || !Vm::is_str(v) {
        return Err(vm.err(T::TypeError, "a task and a str are required"));
    }
    vm.set_task_name(t, v)?;
    Ok(Value::NONE)
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_get_coro(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let c = vm.aw_extra(vm.arg_o(&a, 0));
    Ok(if c.is_obj_kind(ty::CORO as u8) {
        c
    } else {
        Value::NONE
    })
}

/// `future.set_result(result)` of a loop future.
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_set_result(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (f, v) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if !vm.is_loop_future(f) {
        return Err(vm.err(
            T::RuntimeError,
            "micro-monty: only asyncio.Future() futures can be settled by the program",
        ));
    }
    if !vm.settle_pending(f, true, v) {
        return Err(vm.err(T::InvalidStateError, "invalid state"));
    }
    Ok(Value::NONE)
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_set_exception(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (f, e) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    vm.prelude_request("_aio_set_exception", alloc::vec![f, e], Cont::None)
}

/// `_aio_set_exc(future, exc)` with `exc` an exception instance.
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_set_exc(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (f, e) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if !vm.is_loop_future(f) {
        return Err(vm.err(
            T::RuntimeError,
            "micro-monty: only asyncio.Future() futures can be settled by the program",
        ));
    }
    if !e.is_obj_kind(ty::EXC as u8) && !vm.instance_of(e, vm.type_obj(T::BaseException)) {
        return Err(vm.err(T::TypeError, "invalid exception object"));
    }
    if !vm.settle_pending(f, false, e) {
        return Err(vm.err(T::InvalidStateError, "invalid state"));
    }
    vm.note_unretrieved(f);
    Ok(Value::NONE)
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_running(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    Ok(Value::from_bool(vm.loop_running()))
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_all_tasks(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    let tasks = vm.all_tasks(0);
    vm.new_list(&tasks)
}

/// `Task`/`Future` methods: `done()`.
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_done(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    Ok(Value::from_bool(vm.aw_state(vm.arg_o(&a, 0)) != 0))
}

/// Is awaitable `f` cancelled?
#[cfg_attr(mm_shipped, optimize(size))]
fn aio_is_cancelled(vm: &Vm, f: Value) -> bool {
    vm.aw_state(f) == crate::aio::aw::CANCELLED
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_result(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let f = vm.arg_o(&a, 0);
    match vm.aw_state(f) {
        0 => Err(vm.err(T::InvalidStateError, "Result is not set.")),
        1 => Ok(vm.aw_result(f)),
        _ if aio_is_cancelled(vm, f) => {
            vm.exec.exc = vm.cancelled_error(f)?;
            Err(Raised)
        }
        _ => {
            vm.retrieved(f);
            vm.exec.exc = vm.aw_result(f);
            Err(Raised)
        }
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_exception(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let f = vm.arg_o(&a, 0);
    match vm.aw_state(f) {
        0 => Err(vm.err(T::InvalidStateError, "Exception is not set.")),
        1 => Ok(Value::NONE),
        _ if aio_is_cancelled(vm, f) => {
            vm.exec.exc = vm.cancelled_error(f)?;
            Err(Raised)
        }
        _ => {
            vm.retrieved(f);
            Ok(vm.aw_result(f))
        }
    }
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_cancelled(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    Ok(Value::from_bool(aio_is_cancelled(vm, vm.arg_o(&a, 0))))
}

/// `cancel(msg=None)`, as CPython's (docs/spec.md §8.5): a pending future
/// settles cancelled; a task passes the cancel to what it awaits, or
/// raises `CancelledError` at its next step; a gather cancels its children.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_cancel(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let f = vm.arg_o(&a, 0);
    let msg = match vm.arg_o(&a, 1) {
        Value::UNDEFINED => Value::NONE,
        m => m,
    };
    vm.cancel_start(f, msg)
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn aio_future(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.loop_future()
}

/// `_aio_set(future, value)`: `future.set_result(value)`.
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn aio_set(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (f, v) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if !vm.is_loop_future(f) {
        return Err(vm.err(T::TypeError, "an asyncio.Future is required"));
    }
    if !vm.settle_pending(f, true, v) {
        return Err(vm.err(T::InvalidStateError, "invalid state"));
    }
    Ok(Value::NONE)
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_current_task(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.current_task()
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_tasks(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    let tasks = vm.other_tasks();
    vm.new_list(&tasks)
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_stop(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let n = vm.int_arg(vm.arg_o(&a, 0), "")?;
    vm.stop_future(u32::try_from(n).unwrap_or(1))
}

pub(super) fn mm_ctx_get(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.context_dict()
}

pub(super) fn mm_ctx_swap(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let d = vm.arg_o(&a, 0);
    if d != Value::NONE && !d.is_obj_kind(ty::DICT as u8) {
        return Err(vm.err(T::TypeError, "a context dict is required"));
    }
    Ok(core::mem::replace(&mut vm.sched.context, d))
}

pub(super) fn mm_ctx_copy(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.context_copy()
}

/// `_aio_main_end(ok, value)`: `asyncio.run`'s coroutine returned
/// `value` (`ok`) or raised it.
#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_main_end(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let ok = vm.arg_o(&a, 0) == Value::TRUE;
    vm.main_ended(ok, vm.arg_o(&a, 1))
}

#[cfg(feature = "asyncio")]
#[cold]
#[inline(never)]
fn aio_host_sleep(vm: &mut Vm, d: Value, r: Value, f: Value) -> Result<Value, Raised> {
    let secs = vm.sleep_delay(d)?;
    let r = if r == Value::UNDEFINED {
        Value::NONE
    } else {
        r
    };
    let yield0 = vm.sleep(Value::float(0.0), r)?;
    vm.prelude_request(
        "_aio_host_sleep",
        alloc::vec![f, Value::float(secs.max(0.0)), r, yield0],
        Cont::None,
    )
}

#[cfg(feature = "asyncio")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn aio_sleep(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (d, r) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    // A host function registered as `asyncio.sleep` replaces the virtual
    // sleep via a genuine coroutine (`_aio_host_sleep`) so `create_task`,
    // `gather`, arbitrary Python `result` values, cancellation, and snapshots
    // behave identically to CPython. Skip the intern-table lookup when no
    // host functions are registered.
    if !vm.host.host_ids.is_empty()
        && let Some(f) = vm
            .find_interned("asyncio.sleep")
            .and_then(|k| vm.dict_get_str(vm.code.builtins, k))
    {
        return aio_host_sleep(vm, d, r, f);
    }
    vm.sleep(d, r)
}
