//! The dispatch loop: one `match` over opcodes with pc, frame base and the
//! accumulator in locals. Python-to-Python calls push a frame record and
//! continue in the same loop; exceptions unwind through the side table, then
//! frames. Safepoints (backward jumps and calls) charge fuel and run the GC.

use crate::aio::Awaited;
use crate::builtins;
use crate::class::Dn;
use crate::class::{cls, f, inst};
use crate::cont::{Args, Cont, Next, Outcome};
use crate::generator::Resumed;
use crate::host::{HostCall, HostError, HostValue};
use crate::scratch::NativeValues;
use crate::text::FormatSpec;
use crate::types::{T, ty};
use crate::vm::{
    CALL_LEN, CodeObj, Exit, Frame, HDR, Ic, ParkReason, Raised, Ready, Request, SPECIAL_LINK,
    State, Vm, exc_slot, fn_slot, link, unlink,
};
use alloc::{format, string::String, sync::Arc, vec::Vec};
use core::sync::atomic::Ordering;
use mm_compile::ast::BinOp;
use mm_compile::bytecode::DEFERRED;
use mm_compile::bytecode::{Code, instr_len, op, operand};
use mm_core::Value;

/// The two sources of parameter names. Only a binding error needs the
/// callable's display name or a contiguous list of candidates.
pub(crate) enum BindNames<'a> {
    Python(Value, &'a [Arc<str>]),
    Host(&'a str, &'a [String]),
}

impl<'a, S: AsRef<str> + ?Sized> From<(&'a S, &'a [String])> for BindNames<'a> {
    fn from((name, names): (&'a S, &'a [String])) -> Self {
        Self::Host(name.as_ref(), names)
    }
}

impl<'a> From<(Value, &'a [Arc<str>])> for BindNames<'a> {
    fn from((func, names): (Value, &'a [Arc<str>])) -> Self {
        Self::Python(func, names)
    }
}

impl BindNames<'_> {
    fn name<'a>(&'a self, vm: &'a Vm) -> &'a str {
        match self {
            Self::Python(func, _) => vm.func_qualname(*func),
            Self::Host(name, _) => name,
        }
    }

    fn param(&self, i: usize) -> &str {
        match self {
            Self::Python(_, names) => &names[i],
            Self::Host(_, names) => &names[i],
        }
    }
}

/// Copy a call window before the callee can reuse it, including any receiver.
fn positional(prefix: &[Value], args: &[Value]) -> Args {
    let n = prefix.len() + args.len();
    if n <= 4 {
        let mut small = [Value::NONE; 4];
        small[..prefix.len()].copy_from_slice(prefix);
        small[prefix.len()..n].copy_from_slice(args);
        Args::Inline(n as u8, small)
    } else {
        let mut all = Vec::with_capacity(n);
        all.extend_from_slice(prefix);
        all.extend_from_slice(args);
        Args::Heap(all)
    }
}

/// Why the dispatch loop returned.
enum Flow {
    /// The task's bottom frame returned.
    Return(Value),
    /// A safepoint parked.
    Park(ParkReason),
    /// A host function was called; `st.pc` is past the call.
    Host(HostCall),
    /// An `AWAIT` at `st.pc` waits on this awaitable.
    Block(Value),
}

/// What [`Vm::dispatch_rare`] asks the dispatch loop to do next (`st`
/// holds the loop registers).
enum Rare {
    /// Run the next instruction of the same frame.
    Next,
    /// The frame changed: reload it.
    Frames,
    /// The frame's code is restored code about to run first, its
    /// instructions left out ([`mm_compile::bytecode::DEFERRED`] at its
    /// pc, in the loop's copy of the table): decode them
    /// ([`Vm::load_bytecode`]) if no other path has, and reload the frame.
    /// Its pc is 0, as a restore decodes the code of every frame it holds.
    Load,
    /// Leave the loop with this flow.
    Exit(Flow),
}

/// How a request (a builtin or an operation returned `UNDEFINED`)
/// continued.
pub(crate) enum Landed {
    /// Continue with `st` (a frame was pushed, or the operation finished
    /// and `st.pc`/`st.acc` say where to go on).
    Go,
    /// Stop for this host call.
    Host(HostCall),
    /// Re-raise the pending exception unchanged at `st.pc`.
    Reraise,
    /// Raise the pending exception at `st.pc`.
    Fault,
    /// The `AWAIT` at `st.pc` waits on this awaitable.
    Block(Value),
}

/// The class `OSError(errno, strerror)` gives for `errno` (Linux numbers,
/// which every target reports): the subclasses micro-monty has, of
/// CPython's errno map.
fn os_error_class(errno: Value) -> T {
    let no = if errno == Value::TRUE {
        Some(1)
    } else {
        errno.as_int()
    };
    match no {
        Some(1 | 13) => T::PermissionError,
        Some(2) => T::FileNotFoundError,
        Some(17) => T::FileExistsError,
        Some(20) => T::NotADirectoryError,
        Some(21) => T::IsADirectoryError,
        Some(110) => T::TimeoutError,
        _ => T::OSError,
    }
}

/// How `invoke` started a call.
pub(crate) enum Invoked {
    Frame,
    Fault,
    Request,
    Value(Value),
    Out(Outcome),
}

impl From<Resumed> for Invoked {
    fn from(r: Resumed) -> Invoked {
        match r {
            Resumed::Frame => Invoked::Frame,
            Resumed::Fault => Invoked::Fault,
            Resumed::Out(o) => Invoked::Out(o),
        }
    }
}

/// Reads the next caller and advances the stack and special-record cursors.
pub(crate) fn caller_frame(
    stack: &[Value],
    specials: &[Frame],
    codes: &[Arc<CodeObj>],
    base: &mut usize,
    sp: &mut usize,
) -> Option<Frame> {
    let f = match header(stack, codes, *base)? {
        Header::Plain(f) => f,
        Header::Special => {
            *sp = sp.checked_sub(1)?;
            specials[*sp]
        }
    };
    if f.base as usize >= *base {
        return None;
    }
    *base = f.base as usize;
    Some(f)
}

/// The records of the `depth` frames below the running one (whose base is
/// `base`), innermost first, decoded from their headers; `None` if a header
/// is malformed or the special records do not match the headers.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn walk_frames(
    stack: &[Value],
    specials: &[Frame],
    codes: &[Arc<CodeObj>],
    mut base: usize,
    depth: u32,
) -> Option<Vec<Frame>> {
    let mut out = Vec::new();
    let mut sp = specials.len();
    for _ in 0..depth {
        out.push(caller_frame(stack, specials, codes, &mut base, &mut sp)?);
    }
    (sp == 0).then_some(out)
}

/// Stack slots `CALL_EX` fills in one step at most as it grows the stack
/// for a layout (`Vm::grow_args`): 8 MiB, about 3.5 ms of fresh pages [M].
const ARGS_SLICE: usize = 1 << 20;

/// What a cleared dead register holds: `UNDEFINED`, or in debug builds a
/// poison no program makes (a native function no table has, which is not
/// a reference and reads back from an image as it is), which the dispatch
/// loop's operand reads assert they never see (`rd!`). The registers of a
/// code whose live table `Code::check_live` refuses are cleared to
/// `UNDEFINED` in a debug build too, as in a shipped build ([`dead_fill`]).
pub(crate) const DEAD: Value = if cfg!(debug_assertions) {
    Value::native(u32::MAX)
} else {
    Value::UNDEFINED
};

/// What a debug build clears the dead registers of code `ci` to: [`DEAD`]
/// when `Code::check_live` accepts its live table, so a read of a register
/// the engine cleared still trips `rd!`, and `UNDEFINED` when it refuses
/// it (edited bytecode, a forged image), which every instruction handles,
/// so such code runs as in a shipped build. The verdict is a function of
/// the code alone, kept by code index in `cache` (`Vm::dead_cache`) past
/// its first `DEAD_CACHE` entries, as `(index + 1, refused, _)`: not in an
/// image, empty after a restore, and emptied by `Vm::reclaim_code` when it
/// renumbers the codes. The check is charged neither fuel nor a pass's
/// work units, which count registers, not what is cached.
#[cfg(debug_assertions)]
pub(crate) fn dead_fill(
    cache: &mut Vec<crate::generator::DeadMemo>,
    codes: &[Arc<CodeObj>],
    ci: u32,
) -> Value {
    let Some(code) = codes.get(ci as usize) else {
        return DEAD;
    };
    let at = crate::generator::DEAD_CACHE + ci as usize;
    if cache.len() <= at {
        cache.resize(at + 1, (0, 0, [0; 4]));
    }
    let refused = match cache[at] {
        (key, refused, _) if key == ci + 1 => refused,
        _ => {
            let refused = u32::from(code.code.check_live().is_err());
            cache[at] = (ci + 1, refused, [0; 4]);
            refused
        }
    };
    if refused == 0 { DEAD } else { Value::UNDEFINED }
}

/// Clears the dead registers of the frames on `stack`, the running one
/// (`st`, `depth` frames above the bottom) and its callers, each up to the
/// header of the frame above it. They hold what an earlier use of the
/// register left, which no instruction reads before writing it, and would
/// otherwise keep it alive: the collector traces every register below the
/// running frame's top. Done whenever roots are taken, and only then
/// (`Vm::gc`'s `roots`). The headers are read in place, as `walk_frames`
/// reads them, and a malformed one ends the walk.
#[cfg_attr(mm_shipped, optimize(size))]
fn clear_dead(
    stack: &mut [Value],
    specials: &[Frame],
    codes: &[Arc<CodeObj>],
    st: &State,
    depth: u32,
    #[cfg(debug_assertions)] verdicts: &mut Vec<crate::generator::DeadMemo>,
) {
    let Some(code) = codes.get(st.ci as usize) else {
        return;
    };
    let pc = u32::try_from(st.pc).unwrap_or(u32::MAX);
    let dead = code.code.dead_at(pc);
    clear_bits(
        stack,
        &code.code,
        st.base,
        stack.len(),
        dead,
        #[cfg(debug_assertions)]
        dead_fill(verdicts, codes, st.ci),
    );
    let (mut base, mut sp) = (st.base, specials.len());
    for _ in 0..depth {
        let f = match header(stack, codes, base) {
            Some(Header::Plain(f)) => f,
            Some(Header::Special) => {
                let Some(i) = sp.checked_sub(1) else {
                    return;
                };
                sp = i;
                specials[sp]
            }
            None => return,
        };
        let (Some(c), true) = (codes.get(f.code as usize), (f.base as usize) < base) else {
            return;
        };
        let c = &c.code;
        // A caller waits in the instruction at its call pc, before its
        // return pc, or reruns the one at it. The three almost always
        // share a live entry: one set then.
        let at = [f.call_pc, f.ret_pc.saturating_sub(1), f.ret_pc].map(|pc| c.live_index(pc));
        let dead = if at[0] == at[1] && at[1] == at[2] {
            c.dead_in(at[0])
        } else {
            let mut dead = [u64::MAX; 4];
            for i in at {
                for (all, d) in dead.iter_mut().zip(c.dead_in(i)) {
                    *all &= d;
                }
            }
            dead
        };
        clear_bits(
            stack,
            c,
            f.base as usize,
            base.saturating_sub(HDR),
            dead,
            #[cfg(debug_assertions)]
            dead_fill(verdicts, codes, f.code),
        );
        base = f.base as usize;
    }
}

/// Clears the registers of the frame at `base` (of `code`, its registers
/// ending before `end` at the latest) that are dead at each of `pcs`
/// (`Code::dead_at`); to `fill` in a debug build ([`dead_fill`]).
pub(crate) fn clear_frame(
    stack: &mut [Value],
    code: &Code,
    base: usize,
    end: usize,
    pcs: &[u32],
    #[cfg(debug_assertions)] fill: Value,
) {
    clear_bits(
        stack,
        code,
        base,
        end,
        dead_where(code, pcs),
        #[cfg(debug_assertions)]
        fill,
    );
}

/// Clears the registers of the frame at `base` set in `dead` (as
/// `Code::dead_at`'s bits), its registers ending before `end` at the
/// latest: a store per dead register, none for the others. To [`DEAD`],
/// or to `fill` in a debug build ([`dead_fill`]).
fn clear_bits(
    stack: &mut [Value],
    code: &Code,
    base: usize,
    end: usize,
    dead: [u64; 4],
    #[cfg(debug_assertions)] fill: Value,
) {
    #[cfg(not(debug_assertions))]
    let fill = DEAD;
    let end = (base + code.nregs as usize).min(end).min(stack.len());
    let regs = stack.get_mut(base..end).unwrap_or_default();
    for (w, mut bits) in dead.into_iter().enumerate() {
        while bits != 0 {
            let r = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let Some(v) = regs.get_mut(r) else {
                return;
            };
            *v = fill;
        }
    }
}

/// The registers of `code` dead at every one of `pcs`, as
/// `Code::dead_at`'s bits.
pub(crate) fn dead_where(code: &Code, pcs: &[u32]) -> [u64; 4] {
    let mut dead = [u64::MAX; 4];
    let mut last = None;
    for &pc in pcs {
        // Two pcs at one live index have one dead set (a yield and the
        // instruction after it usually do): its chain is walked once.
        let i = code.live_index(pc);
        if last == Some(i) {
            continue;
        }
        last = Some(i);
        for (all, at) in dead.iter_mut().zip(code.dead_in(i)) {
            *all &= at;
        }
    }
    dead
}

/// A called frame's header.
enum Header {
    /// A plain frame: its caller's record.
    Plain(Frame),
    /// A special frame: its caller's record is on the specials stack.
    Special,
}

/// The header of the frame at `base`, or `None` if it holds none.
fn header(stack: &[Value], codes: &[Arc<CodeObj>], base: usize) -> Option<Header> {
    let func = *stack.get(base.checked_sub(2)?)?;
    let lk = *stack.get(base - 1)?;
    let (ret_pc, ci, off) = unlink(lk);
    if !lk.is_int() {
        return None;
    }
    if off == 0 {
        return Some(Header::Special);
    }
    codes.get(ci as usize)?;
    Some(Header::Plain(Frame {
        code: ci,
        func,
        base: u32::try_from(base.checked_sub(off)?).ok()?,
        call_pc: u32::try_from(ret_pc.checked_sub(CALL_LEN)?).ok()?,
        ret_pc: u32::try_from(ret_pc).ok()?,
        coro: Value::NONE,
        cont: 0,
    }))
}

/// The length in words of an instruction whose byte-stream length was
/// `n` (the dispatch loop's operation macros take byte lengths).
macro_rules! words {
    ($n:expr) => {
        if $n <= 4 { 1 } else { 2 }
    };
}

/// The opcode of instruction word `w`.
#[inline]
pub(crate) fn op_of(w: u32) -> u8 {
    w.to_le_bytes()[0]
}

/// How unwinding ended.
enum Unwound {
    /// A handler (or a continuation) took the exception; continue with `st`.
    Handled,
    /// No frame handles it.
    Uncaught,
    /// A continuation stopped for a host call.
    Host(HostCall),
}

/// An exception left the instruction at `st.pc`.
struct Fault {
    reraise: bool,
}

/// Runs collection `kind` on `heap`; whether a collection completed
/// (a `Gc::Step` may end before).
#[inline(never)]
fn collect(
    heap: &mut mm_core::Heap,
    kind: Gc,
    roots: &mut dyn FnMut(&mut mm_core::Tracer<'_>),
    weak: &mut dyn FnMut(&mut mm_core::Tracer<'_>),
) -> bool {
    match kind {
        Gc::Step => heap.collect_step(roots, weak).is_some(),
        Gc::Full => {
            heap.collect_weak(roots, weak);
            true
        }
    }
}

/// What [`Vm::gc`] runs.
#[derive(Clone, Copy)]
enum Gc {
    /// One step of an incremental collection, or a slice of a lazy sweep.
    Step,
    /// A full collection (its sweep lazy over 32 MiB live).
    Full,
}

impl Vm {
    /// Runs the module body `ci` (from [`Vm::load`]) until it completes,
    /// raises or parks.
    pub fn run(&mut self, ci: u32) -> Exit {
        let Some(code) = self.code.codes.get(ci as usize).cloned() else {
            return Exit::Error;
        };
        let n = code.code.nregs as usize + 16;
        let begun = self.between_cells(|vm| {
            vm.begin_cell()?;
            vm.ensure_stack(n).inspect_err(|_| vm.end_cell())
        });
        if begun.is_err() {
            return Exit::Error;
        }
        // Top-level `await` runs the cell as the task of a running loop.
        let bc = &code.code.bytecode;
        let mut pc = 0;
        while pc < bc.len() {
            let o = op_of(bc[pc]);
            if o == op::AWAIT {
                self.sched.loop_flags |= crate::vm::LOOP_TOP_AWAIT;
                break;
            }
            pc += instr_len(o);
        }
        for v in &mut self.exec.stack[..n] {
            *v = Value::UNDEFINED;
        }
        let st = State {
            pc: 0,
            base: 0,
            ci,
            acc: Value::NONE,
            func: Value::NONE,
            coro: Value::NONE,
        };
        self.execute(st, false)
    }

    /// The saved registers of a stopped run, or a pending `SystemError`.
    fn take_saved(&mut self) -> Option<State> {
        let st = self.exec.saved.take();
        if st.is_none() {
            let _ = self.err(T::SystemError, "micro-monty: nothing to resume");
        }
        st
    }

    /// Whether `st` stopped at one of the `CALL` instructions that may park
    /// before their builtin starts (`Vm::native_short`).
    fn at_call(&self, st: &State) -> bool {
        self.code
            .codes
            .get(st.ci as usize)
            .and_then(|c| c.code.bytecode.get(st.pc))
            .is_some_and(|&w| {
                matches!(
                    op_of(w),
                    op::CALL | op::CALL_METHOD | op::CALL_KW | op::CALL_METHOD_KW
                )
            })
    }

    /// Continues after a park.
    pub fn resume(&mut self) -> Exit {
        // What the host did while the cell was stopped raised nothing in it.
        self.heap.take_refused();
        // Parked between tasks: the scheduler waited for a collection, or
        // skipped a cancelled handle.
        if self.sched.loop_flags & (crate::vm::LOOP_START_WAIT | crate::vm::LOOP_SKIP_PARK) != 0
            && self.exec.saved.take().is_some()
        {
            return self.resume_start_wait();
        }
        match self.take_saved() {
            Some(st) => {
                // A collection step the park went ahead of runs first, and
                // a park can follow it before any code runs.
                // An operator that parked before starting, after long
                // native work (`long_work`), would stop before starting
                // for a regular check (`Vm::stop_before`), and that check
                // would take the run it may now have: it comes here, at
                // the same instruction, as an unparked run makes it. A
                // `CALL` that parked before its builtin (`Vm::native_short`)
                // makes no such check unparked, so it makes none here: the
                // check ran a due collection the unparked run did not, and
                // the call then fit where it had failed and been retried.
                if (self.gc.gc_owed
                    || (self.limits.fuel_wanted != 0
                        && self.limits.long_work
                        && !self.at_call(&st)))
                    && let Some(r) = self.safepoint(&st)
                {
                    self.exec.saved = Some(st);
                    return Exit::Parked(r);
                }
                // Only an operator that parked before starting may now
                // run; after any other park the next one still checks.
                self.limits.afford = self.limits.fuel_wanted != 0;
                // A park inside a retry's wait after `MemoryError` goes on
                // with that wait (`Vm::execute`).
                let waiting = self.gc.oom_wait;
                self.execute(st, waiting)
            }
            None => Exit::Error,
        }
    }

    /// Answers the pending host call with a value, returned in place.
    pub fn resume_value(&mut self, v: &HostValue) -> Exit {
        let Some(mut st) = self.take_saved() else {
            return Exit::Error;
        };
        let call = self.host.host_call.take();
        if let Some((id, _)) = call {
            self.settle_call(id, crate::host::CallStatus::Returned);
        }
        if let Ok(x) = self.py_value(v) {
            st.acc = x;
            return self.execute(st, false);
        }
        if let Some((_, pc)) = call {
            st.pc = pc as usize;
        }
        self.execute(st, true)
    }

    /// Answers the pending host call with an error, raised at the call.
    pub fn resume_error(&mut self, e: &HostError) -> Exit {
        let Some(mut st) = self.take_saved() else {
            return Exit::Error;
        };
        let call = self.host.host_call.take();
        if let Some((_, pc)) = call {
            st.pc = pc as usize;
        }
        if let Ok(x) = self.host_exception(e, call.map_or(0, |(id, _)| id)) {
            self.exec.exc = x;
        }
        self.execute(st, true)
    }

    /// Answers the pending host call with a future for it: the call returns
    /// an awaitable that a later [`Vm::resume_batch`] settles.
    pub fn resume_future(&mut self) -> Exit {
        let Some(mut st) = self.take_saved() else {
            return Exit::Error;
        };
        let call = self.host.host_call.take();
        let id = call.map_or(0, |(id, _)| id);
        if let Ok(f) = self.new_future(id) {
            st.acc = f;
            return self.execute(st, false);
        }
        if let Some((_, pc)) = call {
            st.pc = pc as usize;
        }
        self.execute(st, true)
    }

    /// Ends the running or stopped cell without running any more of it
    /// (no `finally` blocks run). Globals keep what the cell assigned.
    /// Returns whether a cell was active. A pending park request stays:
    /// only the park it causes takes it.
    pub fn cancel(&mut self) -> bool {
        let active = !self.sched.tasks.is_empty();
        self.end_cell();
        if active {
            self.drop_repr_marks();
        }
        active
    }

    /// Runs `st` (raising the pending exception at `st.pc` first if
    /// `fault`) and then the other tasks, until the cell completes, raises
    /// out of the main task or stops for the host. A refusal left at the
    /// exit is dropped: a host-side one (a value conversion, a compile)
    /// reaches the host as an error, and no reader needs one across an exit
    /// (a retry, a failed job and `Vm::unwind` take theirs within the step),
    /// so the record is the same after a snapshot and restore, which
    /// starts without it. One left at a fuel park is an engine leak. One
    /// at entry belongs to the raise `fault` starts with, or else to the
    /// host (a completion's preflight that fell back to rendering here).
    pub(crate) fn execute(&mut self, st: State, fault: bool) -> Exit {
        if !fault {
            self.heap.take_refused();
        }
        let exit = self.execute_steps(st, fault);
        debug_assert!(
            !matches!(exit, Exit::Parked(ParkReason::Fuel)) || self.heap.peek_refused() == 0,
            "a refusal outlived its raise at a park"
        );
        self.heap.take_refused();
        exit
    }

    fn execute_steps(&mut self, mut st: State, mut fault: bool) -> Exit {
        self.limits.fuel_wanted = 0;
        // Code runs and may drop data, whether the cell starts here or
        // resumes: the next start at the wall must collect again.
        self.heap.idle_collected = false;
        loop {
            let step = if fault {
                fault = false;
                Err(Fault { reraise: false })
            } else {
                self.dispatch(&mut st)
            };
            match step {
                Ok(Flow::Return(v)) => {
                    if self.sched.cur == 0 {
                        match self.render.post.take() {
                            Some(crate::vm::Post::Complete(orig)) => {
                                let r = self.vslot_hot(v, 0);
                                let s = self.vslot_hot(v, 1);
                                if Vm::is_str(r) && Vm::is_str(s) {
                                    self.render.completion_text = Some((r, s));
                                }
                                self.finish_cell();
                                return Exit::Complete(orig);
                            }
                            Some(crate::vm::Post::Render(e)) => {
                                self.exec.exc = e;
                                self.finish_cell();
                                return Exit::Error;
                            }
                            None => {}
                        }
                        if self.render.want_text && self.text_needs_py(v) {
                            // Refused memory for the prelude's rendering,
                            // the cell raises its `MemoryError`: completed
                            // without the text, the host's native `repr`
                            // reported a `SystemError` (`need_py`).
                            let Ok(s) = self
                                .prelude_fn("_post_complete")
                                .and_then(|f| self.bottom_call(f, &[v]))
                            else {
                                self.drop_refusal();
                                self.finish_cell();
                                return Exit::Error;
                            };
                            self.render.post = Some(crate::vm::Post::Complete(v));
                            st = s;
                            continue;
                        }
                        self.finish_cell();
                        return Exit::Complete(v);
                    }
                    self.finish_task(true, v);
                }
                Ok(Flow::Park(r)) => {
                    self.exec.saved = Some(st);
                    return Exit::Parked(r);
                }
                Ok(Flow::Host(call)) => {
                    self.exec.saved = Some(st);
                    return Exit::HostCall(call);
                }
                Ok(Flow::Block(a)) => self.block_current(st, a),
                // `oom_retry_fault` is called through a pointer: with one
                // caller, `wasm-opt -Oz` inlined it here, whatever its
                // `inline(never)`, and every change to it moved the dispatch
                // loop's code (fib +1.2% on wasm for a cold arm [M]).
                Err(Fault { reraise })
                    if core::mem::take(&mut self.gc.oom_wait)
                        || (!reraise
                            && self.exec.exc == self.exec.memory_error
                            && core::hint::black_box(
                                Vm::oom_retry_fault as fn(&mut Vm, &State) -> bool,
                            )(self, &st)) =>
                {
                    // A builtin ran out of memory that garbage may hold
                    // (`Vm::oom_retry`): `st.pc` is still the `CALL`, which
                    // runs again once a collection has ended, a step per
                    // safepoint. Parked before then, it runs again once the
                    // collection has ended all the same (`Vm::resume` runs
                    // the owed steps first, and the wait is in the image),
                    // so that run is the rerun too: its mark goes on
                    // through the resume and into an image.
                    while self.gc_waiting() {
                        if let Some(r) = self.safepoint(&st) {
                            self.gc.oom_rerun = self.op_stamp();
                            // The resume comes back into this wait
                            // (`Vm::resume`), whose last `gc_waiting` ends
                            // it as the unparked run's does: left set, an
                            // ended wait made the next request a step
                            // that found nothing due.
                            self.gc.oom_wait = true;
                            self.exec.saved = Some(st);
                            return Exit::Parked(r);
                        }
                    }
                    self.gc.oom_rerun = self.op_stamp();
                    continue;
                }
                Err(Fault { .. }) if core::mem::take(&mut self.limits.check_before) => {
                    if core::mem::take(&mut self.limits.long_build) {
                        // `BUILD_STRING`'s parts pass a step's work
                        // (`Vm::reserve_build`): `st.pc` is still the
                        // instruction, which joins them a step at a time.
                        fault = self.build_string_steps(&mut st);
                        continue;
                    }
                    // An operator stopped before starting (`stop_before`):
                    // `st.pc` is still the instruction.
                    if let Some(r) = self.safepoint(&st) {
                        self.exec.saved = Some(st);
                        return Exit::Parked(r);
                    }
                    continue;
                }
                Err(Fault { reraise }) => {
                    if self.limits.fuel_wanted != 0 {
                        // An operator parked before starting (`fuel_short`):
                        // `st.pc` is still the instruction. Charge the
                        // safepoints run since the last check, as one does.
                        // Through a pointer, as `oom_retry_fault` above:
                        // inlined, step 2's `reset_ticks` moved the dispatch
                        // loop's wasm code (fib +1.26%, closure +0.99% [M]).
                        core::hint::black_box(Vm::charge_ticks as fn(&mut Vm))(self);
                        self.exec.saved = Some(st);
                        return Exit::Parked(ParkReason::Fuel);
                    }
                    match self.unwind(&mut st, reraise) {
                        Unwound::Handled => continue,
                        Unwound::Host(call) => {
                            self.exec.saved = Some(st);
                            return Exit::HostCall(call);
                        }
                        Unwound::Uncaught => {}
                    }
                    if self.sched.cur == 0 {
                        match self.render.post.take() {
                            Some(crate::vm::Post::Render(e)) => {
                                // `str()` failed while reporting: report
                                // the original exception anyway.
                                self.exec.exc = e;
                            }
                            Some(crate::vm::Post::Complete(_)) => {}
                            None => {
                                let e = self.exec.exc;
                                if self.exc_needs_py(e)
                                    && let Ok(f) = self.prelude_fn("_post_render")
                                    && let Ok(s) = self.bottom_call(f, &[e])
                                {
                                    self.render.post = Some(crate::vm::Post::Render(e));
                                    self.exec.handled = Value::NONE;
                                    st = s;
                                    continue;
                                }
                                self.exec.exc = e;
                            }
                        }
                        self.finish_cell();
                        return Exit::Error;
                    }
                    match self.task_failed() {
                        Some(crate::aio::Next::Raise(s)) => {
                            st = s;
                            fault = true;
                            continue;
                        }
                        Some(crate::aio::Next::Wait(ids)) => return self.wait_on(ids),
                        _ => {}
                    }
                }
            }
            match self.next_task() {
                crate::aio::Next::Run(s) => st = s,
                crate::aio::Next::Raise(s) => {
                    st = s;
                    fault = true;
                }
                crate::aio::Next::Wait(ids) => return self.wait_on(ids),
                crate::aio::Next::Park(r, s) => {
                    self.exec.saved = Some(s);
                    return Exit::Parked(r);
                }
            }
        }
    }

    /// Drops what a `collect` that stopped part way kept (`Vm::partial`),
    /// out of line: `unwind` is inlined into the dispatch loop.
    #[cold]
    #[inline(never)]
    fn drop_partial(&mut self) {
        self.exec.partial = None;
    }

    /// Drops the refusal behind a `MemoryError` that no retry took (a
    /// retry's second failure, an operation not retried): else a later
    /// request past the limit read it, collected and paid, except after a
    /// restore, which starts without it [M, reviewer]. Out of line, as
    /// `drop_partial`.
    #[cold]
    #[inline(never)]
    fn drop_refusal(&mut self) {
        self.heap.take_refused();
    }

    /// Finds a handler for the pending exception (or a continuation that
    /// takes it).
    fn unwind(&mut self, st: &mut State, mut reraise: bool) -> Unwound {
        // Through a pointer, as `oom_retry_fault`: inlined, a hook in
        // `execute` moved `pop_frame` out of it (exceptions +0.19% [M]).
        if core::mem::take(&mut self.exec.slow)
            && !reraise
            && core::hint::black_box(Vm::iter_fault as fn(&mut Vm, &mut State) -> bool)(self, st)
        {
            return Unwound::Handled;
        }
        self.exec.request = None;
        if self.exec.partial.is_some() {
            self.drop_partial();
        }
        'raise: loop {
            if !reraise {
                let exc = self.exec.exc;
                let pc = u32::try_from(st.pc).unwrap_or(0);
                // The refusal behind this raise, taken at each raise (a
                // continuation's `finish` may raise a new one), so it does
                // not reach a later request or a park.
                let refused = self.heap.take_refused();
                self.attach_context(exc, st.ci, pc, refused);
                // A fresh `MemoryError` may stand in for the shared one.
                let exc = self.exec.exc;
                self.add_tb(exc, st.ci, pc);
            }
            reraise = false;
            loop {
                if let Some(h) = self.code.codes[st.ci as usize]
                    .code
                    .handler(u32::try_from(st.pc).unwrap_or(0))
                {
                    st.pc = h.handler as usize;
                    st.acc = self.exec.exc;
                    return Unwound::Handled;
                }
                let coro = st.coro;
                if st.coro != Value::NONE {
                    self.gen_raised(st.coro);
                    st.coro = Value::NONE;
                }
                let Some(f) = self.pop_frame(st) else {
                    return Unwound::Uncaught;
                };
                let fc = self.take_frame_cont(f);
                if matches!(fc, Cont::CoroSend) {
                    self.coro_left(coro);
                }
                if !matches!(fc, Cont::None) {
                    let r = self
                        .finish(st.base, fc, Outcome::Raise)
                        .and_then(|n| match n {
                            Next::Pass => Ok(None),
                            n => self
                                .drive(st, n, f.call_pc as usize, f.ret_pc as usize, Vec::new())
                                .map(Some),
                        });
                    match r {
                        Ok(None) => {}
                        Ok(Some(Landed::Go)) => return Unwound::Handled,
                        Ok(Some(Landed::Host(call))) => return Unwound::Host(call),
                        Ok(Some(Landed::Reraise)) => {
                            reraise = true;
                            continue 'raise;
                        }
                        Ok(Some(Landed::Fault)) | Err(Raised) => continue 'raise,
                        Ok(Some(Landed::Block(_))) => {
                            let _ = self.err(T::SystemError, "micro-monty: await while unwinding");
                            continue 'raise;
                        }
                    }
                }
                let exc = self.exec.exc;
                self.add_tb(exc, f.code, f.call_pc);
            }
        }
    }

    /// A frame state that calls `func(*args)` as the bottom frame of the
    /// running task (post-mortem prelude work).
    pub(crate) fn bottom_call(&mut self, func: Value, args: &[Value]) -> Result<State, Raised> {
        let cidx = u32::try_from(self.vslot_raw(func, fn_slot::CODE)).unwrap_or(0);
        let Some(code) = self.code.codes.get(cidx as usize).cloned() else {
            return Err(self.err(T::SystemError, "bad code index"));
        };
        let nregs = code.code.nregs as usize;
        self.ensure_stack(nregs + 64)?;
        for v in &mut self.exec.stack[..nregs] {
            *v = Value::UNDEFINED;
        }
        self.bind_function(func, &code, args, &[], 0, None)?;
        Ok(State {
            pc: 0,
            base: 0,
            ci: cidx,
            acc: Value::NONE,
            func,
            coro: Value::NONE,
        })
    }

    // --------------------------------------------------------- safepoints

    /// The cold half of a safepoint: fuel, deadline and GC.
    #[cold]
    #[inline(never)]
    pub(crate) fn safepoint(&mut self, st: &State) -> Option<ParkReason> {
        // A refusal is taken by the raise it caused or dropped where it
        // raised nothing, so none is left between instructions.
        debug_assert!(
            self.heap.peek_refused() == 0,
            "a refusal outlived its instruction"
        );
        let regular = self.regular_check();
        self.charge_ticks();
        self.limits.afford = false;
        // What an earlier instruction's builtin consumed is not kept alive
        // for the GC (`Vm::fresh_consumed`).
        if !self.exec.consumed.is_empty() {
            self.fresh_consumed();
        }
        let stress = self.gc.gc_stress && self.stress_due();
        let request = self.gc.gc_pending || stress;
        let due = request
            || (!self.gc.gc_off
                && (regular || self.gc.gc_owed)
                && (self.gc.gc_inc_stress
                    || self.heap.marking()
                    || self.heap.sweeping()
                    || self.heap.should_collect()));
        // A park that is due goes first, so the step of native work behind
        // it and a collection step never share one gap: the collection step
        // is owed and runs first when the session resumes (`Vm::resume`),
        // with a park check after it. It is owed once, never twice: with
        // fuel slices of at most `TICKS` units every check ends in a fuel
        // park, and a collection that waited for none would never run.
        if due
            && !self.gc.gc_owed
            && !stress
            && !self.gc.gc_inc_stress
            && let Some(r) = self.take_park()
        {
            self.gc.gc_owed = true;
            return Some(r);
        }
        let owed = core::mem::take(&mut self.gc.gc_owed);
        // Collection steps charge no fuel: what they do depends on when
        // collections fall due, which differs between targets and after a
        // restore. With `gc_yield` under a fuel limit, a fuel slice ends
        // after a step that marked or collected instead (stress testing,
        // which collects at every check, aside), so a host that regains
        // control only between slices waits for at most one collection
        // step plus a slice.
        let yields = self.gc.gc_yield
            && self.limits.fuel.is_some()
            && (request || due)
            && !self.gc.gc_stress
            && !self.gc.gc_inc_stress;
        let before = yields.then(|| (self.heap.marking(), self.heap.stats().collections));
        if request {
            // A collection asked for in steps (`gc_wait`) and not ended runs
            // its next step; any other request collects in full. An ended
            // wait stays set until a `gc_waiting` call clears it (a park
            // inside a retry's wait goes back into that wait at the resume,
            // whose `gc_waiting` clears it): it must not make this a step,
            // or parks would move collections.
            let step = self.gc.gc_pending && self.gc.gc_wait > self.heap.stats().collections;
            self.gc_requested_done();
            self.gc(st, if step { Gc::Step } else { Gc::Full });
        } else if due {
            // One step of a collection (incremental over 32 MiB live,
            // or a slice of the last one's lazy sweep); a park can follow.
            self.gc(st, Gc::Step);
        }
        let mut marked = before.is_some_and(|(marking, collections)| {
            marking || self.heap.marking() || self.heap.stats().collections != collections
        });
        // A mark the guest must wait for (`Heap::holding`: too little room
        // left to go on allocating, or after a mark that did not converge),
        // a collection it asked for (`Vm::gc_held`: `gc.collect`, a retry
        // after `MemoryError`), and the clearing pass before a mark while
        // part way (`Vm::gens_at`: the collection is due, and a generator
        // that yielded behind it would keep its copy), go on a step at a
        // time with no guest code between steps, a park check between
        // them; a park leaves its next step owed.
        while self.heap.holding() || self.gc_held() || self.gc.gens_at != 0 {
            if let Some(r) = self.take_park() {
                self.gc.gc_owed = true;
                return Some(r);
            }
            if marked {
                self.gc.gc_owed = true;
                return Some(ParkReason::Fuel);
            }
            self.gc(st, Gc::Step);
            marked = yields;
        }
        // An owed step ran at a resume: its slice goes on.
        match self.take_park() {
            None if marked && !owed => Some(ParkReason::Fuel),
            r => r,
        }
    }

    /// A park that is due: requested, past the deadline, or out of fuel.
    fn take_park(&mut self) -> Option<ParkReason> {
        if self.poll_park() {
            self.host.park.store(false, Ordering::SeqCst);
            return Some(ParkReason::Requested);
        }
        // The clock is still read before a second check of the flag, so a
        // clock callback that requests a park via `ParkHandle` still wins.
        let late = matches!((self.host.deadline, self.host.clock.as_ref()), (Some(d), Some(clock)) if clock() >= d);
        if self.host.park.swap(false, Ordering::SeqCst) {
            return Some(ParkReason::Requested);
        }
        if late {
            self.host.deadline = None;
            return Some(ParkReason::Deadline);
        }
        if self.limits.fuel == Some(0) {
            return Some(ParkReason::Fuel);
        }
        None
    }

    pub(crate) fn collect_garbage(&mut self, st: &State) {
        self.gc(st, Gc::Full);
    }

    /// A full collection or one step of an incremental one.
    fn gc(&mut self, st: &State, kind: Gc) {
        // What a mark here finds dead may be freed from now on; an entry
        // made after it names only live objects (`Vm::host_class_of`).
        self.host.host_classes.clear();
        // A step that can take roots from an idle heap: a full collection,
        // or a step with one due or no sweep left (`Heap::collect_step`).
        let idle = !self.heap.marking() && (self.heap.should_collect() || !self.heap.sweeping());
        if !matches!(kind, Gc::Step) || idle {
            // Before a step starts an incremental mark, the suspended
            // generators are cleared a slice per step (the mark starts at
            // the step that ends the pass); before a full collection, in
            // this step, whose mark is as long anyway. A step of an
            // incremental collection due while the last sweep goes on only
            // sweeps (`Heap::collect_step`): the pass waits for the step
            // that starts the mark, or each such step would walk them all.
            let budget = if !matches!(kind, Gc::Step) || !self.heap.incremental() {
                Some(u64::MAX)
            } else if self.heap.sweeping() {
                None
            } else {
                Some(crate::generator::CLEAR_SLICE)
            };
            if let Some(budget) = budget
                && !self.clear_suspended(budget)
            {
                return;
            }
            self.clear_running(st);
        }
        let top = (st.base + self.code.codes[st.ci as usize].code.nregs as usize)
            .min(self.exec.stack.len());
        self.prune_fresh();
        let fresh = &mut self.sched.fresh;
        let depth = self.exec.depth;
        let mut roots = |t: &mut mm_core::Tracer<'_>| {
            // Only a step that takes roots clears: a lazy-sweep slice and a
            // mark step between root scans read no register.
            clear_dead(
                &mut self.exec.stack,
                &self.exec.specials,
                &self.code.codes,
                st,
                depth,
                #[cfg(debug_assertions)]
                &mut self.gc.dead_cache,
            );
            // A task that has not run since it was last cleared has
            // nothing new to clear: its walk is skipped (most tasks of a
            // program with many are blocked at any collection).
            for task in self.sched.tasks.iter_mut().flatten() {
                if task.saved && !task.cleared {
                    let s = &task.st;
                    clear_dead(
                        &mut task.stack,
                        &task.specials,
                        &self.code.codes,
                        s,
                        task.depth,
                        #[cfg(debug_assertions)]
                        &mut self.gc.dead_cache,
                    );
                    task.cleared = true;
                }
            }
            t.values(&self.exec.stack[..top]);
            t.values(&[
                st.acc,
                st.func,
                st.coro,
                self.code.globals,
                self.code.builtins,
                self.exec.handled,
                self.exec.exc,
                self.exec.memory_error,
                self.code.prelude_globals,
                self.render.missing,
                self.modules.modules,
                self.render.empty_tuple,
            ]);
            if let Some(s) = &self.exec.saved {
                t.values(&[s.acc, s.func, s.coro]);
            }
            match &self.exec.request {
                #[cfg(feature = "asyncio")]
                Some(Request::Run(c)) => t.value(*c),
                Some(Request::Call {
                    func,
                    args,
                    kw,
                    cont,
                    outer,
                }) => {
                    t.values(&[*func, *kw]);
                    t.values(args);
                    cont.trace(t);
                    outer.trace(t);
                }
                Some(Request::Throw { gn, exc, cont }) => {
                    t.values(&[*gn, *exc]);
                    cont.trace(t);
                }
                _ => {}
            }
            t.values(&self.modules.std_globals);
            t.values(&self.code.dunders);
            for c in self.exec.conts.iter().flatten() {
                c.trace(t);
            }
            for (k, items) in &self.exec.consumed {
                t.value(*k);
                t.values(items);
            }
            if let Some((k, it, items)) = &self.exec.partial {
                t.values(&[*k, *it]);
                t.values(items);
            }
            match self.render.post {
                Some(crate::vm::Post::Complete(v) | crate::vm::Post::Render(v)) => t.value(v),
                None => {}
            }
            if let Some((r, s)) = self.render.completion_text {
                t.values(&[r, s]);
            }
            t.values(&self.sched.gathers);
            t.value(self.sched.task_names);
            t.values(&[
                self.sched.context,
                self.sched.escape,
                self.sched.cancelling,
                self.sched.run_handled,
            ]);
            t.values(&self.sched.unretrieved);
            for r in &self.sched.ready {
                if let Ready::Gather(f, a) = *r {
                    t.values(&[f, a]);
                }
            }
            for &(_, f) in &self.sched.futures {
                t.value(f);
            }
            // Suspended tasks: their live registers and frames.
            for task in self.sched.tasks.iter().flatten() {
                t.values(&[task.handle, task.handled, task.awaiting, task.context]);
                if let Some(s) = task.regs() {
                    t.values(&[s.acc, s.func, s.coro]);
                    let top = (s.base + self.code.codes[s.ci as usize].code.nregs as usize)
                        .min(task.stack.len());
                    t.values(&task.stack[..top]);
                }
                for f in &task.specials {
                    t.values(&[f.func, f.coro]);
                }
            }
            t.values(&self.code.types);
            for f in &self.exec.specials {
                t.value(f.func);
                t.value(f.coro);
            }
            for c in self.code.codes.iter() {
                t.values(&c.consts);
                t.values(&c.names);
                t.value(c.name);
                t.value(c.qualname);
            }
            for shape in &self.code.shapes {
                t.values(&shape.names);
                for &(name, _) in &shape.trans {
                    t.value(name);
                }
            }
        };
        let gens = &mut self.gc.gens;
        let gens_dirty_from = &mut self.gc.gens_dirty_from;
        let shared_chars = &mut self.render.shared_chars;
        let mut weak = |t: &mut mm_core::Tracer<'_>| {
            Vm::sweep_fresh(fresh, t);
            Ic::sweep(&mut self.code.ics, t);
            let prev_clean = (*gens_dirty_from).min(gens.len());
            let mut w = 0usize;
            for r in 0..gens.len() {
                if r == prev_clean {
                    *gens_dirty_from = w;
                }
                let g = gens[r];
                if t.marked(g) {
                    gens[w] = g;
                    w += 1;
                }
            }
            if prev_clean == gens.len() {
                *gens_dirty_from = w;
            }
            gens.truncate(w);
            // As weak as the intern table, which drops the same strings.
            for c in shared_chars.iter_mut() {
                if !t.marked(*c) {
                    *c = Value::NONE;
                }
            }
        };
        let complete = collect(&mut self.heap, kind, &mut roots, &mut weak);
        // A request can wait past an older mark, or through a lazy sweep
        // when a retry superseded a mark. Release at the end of the wait.
        if self.gc.gc_release && !self.gc_held() {
            self.heap.release_empty_bumps();
            self.gc.gc_release = false;
        }
        if !complete {
            return;
        }
        // The registry's capacity is charged, so it follows the length alone
        // (`gens_room`): once the weak pass pruned it, what a high-water
        // mark left is given back, and a session that never snapshotted,
        // one that went on after a snapshot and one restored from it hold
        // the same capacity for the same generators. A smaller charge
        // always fits.
        let room = crate::generator::gens_room(self.gc.gens.len());
        if room < self.gc.gens.capacity() {
            self.gc.gens.shrink_to(room);
            let _ = self
                .heap
                .set_external_bytes(self.code.code_charge.saturating_add(self.execution_bytes()));
        }
        // Registers above a frame's top are dead (a callee's frame starts
        // at its caller's argument window, below the caller's dead
        // temporaries) and were not traced: clear them, or a later frame
        // whose registers cover them would trace and save freed objects.
        self.exec.stack[top..].fill(Value::UNDEFINED);
        for task in self.sched.tasks.iter_mut().flatten() {
            let top = task.regs().map_or(0, |s| {
                (s.base + self.code.codes[s.ci as usize].code.nregs as usize).min(task.stack.len())
            });
            task.stack[top..].fill(Value::UNDEFINED);
        }
    }

    /// Forces a collection now (tests and the facade's explicit GC).
    pub fn collect_now(&mut self) {
        if self.code.codes.is_empty() {
            return;
        }
        let st = State {
            pc: 0,
            base: 0,
            ci: 0,
            acc: Value::NONE,
            func: Value::NONE,
            coro: Value::NONE,
        };
        self.end_cell();
        // What the ended cell left for the host was reported: dropped here,
        // so the next start does not drop it after the collection.
        self.exec.exc = Value::NONE;
        self.render.post = None;
        // A collection between cells (a compile that did not fit, code
        // reclamation) is not one a cell's operations ran: the retry after
        // `MemoryError` still counts allocations that came before it.
        let since = self.heap.allocated_since_own_gc();
        self.collect_garbage(&st);
        self.heap.keep_allocated_since_gc(since);
        // This also satisfies a collection the ended cell requested, so
        // the next cell's first check need not collect in full again.
        self.gc_requested_done();
        // An untaken completion text (a restored image's) is dropped by
        // the next start.
        self.heap.idle_collected = self.render.completion_text.is_none();
    }

    // ------------------------------------------------------------ calls

    /// Pushes a frame for Python function `func` (code `cidx`) whose
    /// registers the caller has filled from `new_base`.
    /// Would calling code `cidx` exceed the recursion limit? Prelude and
    /// continuation frames do not count (CPython runs that code in C),
    /// but all frames together stay under ten times the limit.
    #[cold]
    fn too_deep(&self, st: &State, cidx: u32) -> bool {
        let limit = self.limits.recursion_limit as usize;
        if self.exec.depth as usize + 1 >= 10 * limit {
            return true;
        }
        let user = |ci: u32| self.code.codes.get(ci as usize).is_some_and(|c| !c.prelude);
        // A prelude frame adds no user frame, so only the cap above applies;
        // counting would walk every frame per call of a deep prelude descent.
        if !user(cidx) {
            return false;
        }
        let n = self.user_frames(st.base) + usize::from(user(st.ci)) + 1;
        n > limit
    }

    /// User (not prelude) frames below the running one, whose base is
    /// `base`.
    pub(crate) fn user_frames(&self, base: usize) -> usize {
        let frames = walk_frames(
            &self.exec.stack,
            &self.exec.specials,
            &self.code.codes,
            base,
            self.exec.depth,
        );
        let user = |ci: u32| self.code.codes.get(ci as usize).is_some_and(|c| !c.prelude);
        frames.map_or(0, |fs| fs.iter().filter(|f| user(f.code)).count())
    }

    /// Pops the frame below the running one into `st` (its pc at the call);
    /// `None` at the bottom frame.
    pub(crate) fn pop_frame(&mut self, st: &mut State) -> Option<Frame> {
        if self.exec.depth == 0 {
            return None;
        }
        let f = match header(&self.exec.stack, &self.code.codes, st.base)? {
            Header::Plain(f) => f,
            Header::Special => self.exec.specials.pop()?,
        };
        self.exec.depth -= 1;
        self.code.codes.get(f.code as usize)?;
        st.ci = f.code;
        st.func = f.func;
        st.coro = f.coro;
        st.base = f.base as usize;
        st.pc = f.call_pc as usize;
        Some(f)
    }

    #[allow(clippy::too_many_arguments, reason = "the full call-site description")]
    pub(crate) fn enter_frame(
        &mut self,
        st: &mut State,
        func: Value,
        cidx: u32,
        new_base: usize,
        call_pc: usize,
        ret_pc: usize,
        cont: Cont,
    ) -> Result<(), Raised> {
        if self.exec.depth as usize + 1 >= self.limits.recursion_limit as usize
            && self.too_deep(st, cidx)
        {
            return Err(self.err(T::RecursionError, "maximum recursion depth exceeded"));
        }
        if cidx as usize >= self.code.codes.len() {
            return Err(self.err(T::SystemError, "bad code index"));
        }
        // The callee's header may overlay the caller's call window.
        if new_base < st.base + HDR
            || new_base > st.base + self.code.codes[st.ci as usize].code.nregs as usize + HDR
            || new_base > self.exec.stack.len()
        {
            return Err(self.err(T::SystemError, "micro-monty: frame overlaps its caller"));
        }
        // `matches!` tests the tag only; the derived `==` compares fields.
        let plain = matches!(cont, Cont::None)
            && st.coro == Value::NONE
            && ret_pc == call_pc + CALL_LEN
            && self.code.codes[st.ci as usize]
                .code
                .bytecode
                .get(call_pc)
                .map(|&o| instr_len(op_of(o)))
                == Some(CALL_LEN);
        let lk = match link(ret_pc, st.ci, new_base - st.base) {
            Some(lk) if plain => lk,
            _ => {
                if self.exec.specials.len() == self.exec.specials.capacity() {
                    self.grow_specials()?;
                }
                let cont = self.cont_put(cont)?;
                self.exec.specials.push(Frame {
                    code: st.ci,
                    func: st.func,
                    base: u32::try_from(st.base).unwrap_or(0),
                    call_pc: u32::try_from(call_pc).unwrap_or(0),
                    ret_pc: u32::try_from(ret_pc).unwrap_or(0),
                    coro: st.coro,
                    cont,
                });
                SPECIAL_LINK
            }
        };
        self.exec.stack[new_base - 2] = st.func;
        self.exec.stack[new_base - 1] = lk;
        self.exec.depth += 1;
        let freevars = &self.code.codes[cidx as usize].code.freevars;
        if !freevars.is_empty() {
            let closure = self.vslot_hot(func, fn_slot::CLOSURE);
            for (k, &r) in freevars.iter().enumerate() {
                let cell = self.vslot_hot(closure, u32::try_from(k).unwrap_or(0));
                self.exec.stack[new_base + r as usize] = cell;
            }
        }
        st.base = new_base;
        st.ci = cidx;
        st.func = func;
        st.coro = Value::NONE;
        st.pc = 0;
        Ok(())
    }

    pub(crate) fn ensure_stack(&mut self, n: usize) -> Result<(), Raised> {
        if self.exec.stack.len() < n {
            self.grow_stack(n)?;
        }
        Ok(())
    }

    #[cold]
    fn grow_stack(&mut self, n: usize) -> Result<(), Raised> {
        let new = self.reserve_stack(n)?;
        self.exec.stack.resize(new, Value::UNDEFINED);
        Ok(())
    }

    /// Reserves room for at least `n` stack slots, doubling, charged to
    /// the memory limit; the slots reserved.
    #[allow(
        clippy::inline_always,
        reason = "a call from `grow_stack` was 60k Ir more in bench/aio.py's task stacks [M]"
    )]
    #[inline(always)]
    fn reserve_stack(&mut self, n: usize) -> Result<usize, Raised> {
        if n > (1 << 24) {
            return Err(self.err(T::MemoryError, "stack overflow"));
        }
        let new = n.max(self.exec.stack.len() * 2);
        self.reserve_execution(
            new.saturating_sub(self.exec.stack.capacity()) as u64 * size_of::<Value>() as u64,
        )?;
        let result = self
            .exec
            .stack
            .try_reserve_exact(new - self.exec.stack.len());
        self.reserve_execution(0)?;
        result.map_err(|_| self.err(T::MemoryError, "stack allocation failed"))?;
        Ok(new)
    }

    /// `CALL_EX`'s stack growth to `n` slots for its layout: reserved whole
    /// as [`Vm::ensure_stack`] reserves, then filled at most [`ARGS_SLICE`]
    /// slots a step. After a slice that leaves it short the instruction
    /// stops before it starts (`check_before`, `Err` with no exception) and
    /// runs again after a safepoint, so a deadline or a park request is
    /// honoured between slices: writing the fresh pages was most of a long
    /// layout's one step (27 of 35 ms for 4M arguments, the copy the rest
    /// [M]). The stack's length and capacity are in the image, so the
    /// slices fall alike in every run.
    #[cold]
    #[inline(never)]
    fn grow_args(&mut self, n: usize) -> Result<(), Raised> {
        if n > self.exec.stack.capacity() {
            self.reserve_stack(n)?;
        }
        let len = n.min(self.exec.stack.len() + ARGS_SLICE);
        self.exec.stack.resize(len, Value::UNDEFINED);
        if len < n {
            self.limits.check_before = true;
            return Err(Raised);
        }
        Ok(())
    }

    #[cold]
    fn grow_specials(&mut self) -> Result<(), Raised> {
        let extra = self.exec.specials.len().max(4);
        self.reserve_execution(extra as u64 * size_of::<Frame>() as u64)?;
        let result = self.exec.specials.try_reserve_exact(extra);
        self.reserve_execution(0)?;
        result.map_err(|_| self.err(T::MemoryError, "frame allocation failed"))
    }

    fn call_keywords<'a>(
        &self,
        start: usize,
        names: Value,
        n: usize,
        small: &'a mut [(Value, Value); 4],
        large: &'a mut Vec<(Value, Value)>,
    ) -> &'a [(Value, Value)] {
        let pair = |i: usize| (self.vslot(names, i as u32), self.exec.stack[start + i]);
        if n <= small.len() {
            for (i, slot) in small[..n].iter_mut().enumerate() {
                *slot = pair(i);
            }
            &small[..n]
        } else {
            large.extend((0..n).map(pair));
            large
        }
    }

    /// Calls `callee` with `npos` positional values from stack index `args`
    /// followed by the values of the keywords named in `kwnames`. Returns the
    /// result for builtins, or `None` after pushing a Python frame.
    #[allow(clippy::too_many_arguments, reason = "the full call-site description")]
    fn call_value(
        &mut self,
        st: &mut State,
        callee: Value,
        args: usize,
        npos: usize,
        kwnames: Value,
        call_pc: usize,
        ret_pc: usize,
        ic: Option<usize>,
        cont: Cont,
    ) -> Result<Option<Value>, Raised> {
        self.exec.frame_base = st.base;
        let top = st.base + self.code.codes[st.ci as usize].code.nregs as usize + HDR;
        let nkw = if kwnames == Value::NONE {
            0
        } else {
            self.tuple_len(kwnames)
        };
        if let Some(idx) = callee.as_native() {
            self.ensure_stack(top + npos + nkw + 64)
                .map_err(|_| self.oom_retry_expansion(st, call_pc))?;
            // A small-int total cannot end `_sum_rest`'s int stage.
            // Use the normal stack admission above and CALL tick on return.
            if idx == const { builtins::sum_off_index() }
                && npos == 1
                && kwnames == Value::NONE
                && self.exec.stack[args].is_int()
            {
                return Ok(Some(Value::FALSE));
            }
            // Only the dispatch loop's `CALL` instructions reach here: the
            // builtin may park before it starts (`Vm::native_short`).
            self.exec.direct_call = true;
            let v = self.call_native(
                idx,
                u32::try_from(args).unwrap_or(0),
                u32::try_from(npos).unwrap_or(0),
                kwnames,
                u32::try_from(top).unwrap_or(0),
            )?;
            return Ok(Some(v));
        }
        if callee.is_obj_kind(ty::FUNC as u8) {
            let cidx = u32::try_from(self.vslot_raw(callee, fn_slot::CODE)).unwrap_or(0);
            let Some(code) = self.code.codes.get(cidx as usize) else {
                return Err(self.err(T::SystemError, "bad code index"));
            };
            let nregs = code.code.nregs as usize;
            let p = &code.code.params;
            let argc = p.argcount as usize;
            let simple = nkw == 0 && p.is_simple();
            let total = p.total() as usize;
            let is_gen = code.code.is_generator;
            let is_coro = code.code.is_coroutine;
            // What `Ic::Call` caches: the call's fast path runs the callee
            // in place, its arguments its first registers. The miss that
            // fills the cache puts the frame there too, so where a frame
            // sits, and how far the stack grows, does not depend on whether
            // the cache was filled (a restore empties it).
            let fits = simple && npos == argc;
            let cached = ic.filter(|_| fits && !is_coro && !is_gen);
            let top = if cached.is_some() { args } else { top };
            self.ensure_stack(top + nregs + 1)?;
            if let Some(slot) = cached {
                self.code.ics[slot] = Ic::Call {
                    func: callee,
                    code: cidx,
                };
            } else if fits {
                for i in 0..npos {
                    self.exec.stack[top + i] = self.exec.stack[args + i];
                }
            } else if simple
                && npos < argc
                && let d = self.vslot_hot(callee, fn_slot::DEFAULTS)
                && d.is_obj_kind(ty::TUPLE as u8)
                && let Some(k) = self.tuple_len(d).checked_sub(argc - npos)
            {
                // Positional arguments only, the rest from the defaults:
                // the general binder's result without its bookkeeping.
                for i in 0..npos {
                    self.exec.stack[top + i] = self.exec.stack[args + i];
                }
                for i in npos..argc {
                    let j = u32::try_from(k + i - npos).unwrap_or(u32::MAX);
                    self.exec.stack[top + i] = self.vslot_hot(d, j);
                }
            } else {
                let code = self.code.codes[cidx as usize].clone();
                let pos = Args::of(&self.exec.stack[args..args + npos]);
                let mut small = [(Value::NONE, Value::NONE); 4];
                let mut large = Vec::new();
                let kws = self.call_keywords(args + npos, kwnames, nkw, &mut small, &mut large);
                self.bind_function(callee, &code, &pos, kws, top, None)?;
            }
            for v in &mut self.exec.stack[top + total.min(nregs)..top + nregs] {
                *v = Value::UNDEFINED;
            }
            if is_gen {
                return Ok(Some(self.new_gen(callee, cidx, top, nregs)?));
            }
            if is_coro {
                return Ok(Some(self.new_coro(callee, top, nregs)?));
            }
            self.enter_frame(st, callee, cidx, top, call_pc, ret_pc, cont)?;
            return Ok(None);
        }
        if let Some(kind) = callee.obj_kind().map(u16::from)
            && matches!(kind, ty::METHOD | ty::CLASS | ty::INST | ty::STATICMETHOD)
        {
            let mut small = [(Value::NONE, Value::NONE); 4];
            let mut large = Vec::new();
            let kws = self.call_keywords(args + npos, kwnames, nkw, &mut small, &mut large);
            let (f, prefix): (Value, &[Value]) = match kind {
                ty::METHOD => (self.vslot_hot(callee, 1), &[self.vslot_hot(callee, 0)]),
                ty::STATICMETHOD => (self.vslot_hot(callee, 0), &[]),
                ty::CLASS => (callee, &[]),
                _ => {
                    let Some(m) = self.dunder(callee, Dn::Call) else {
                        let msg = format!("'{}' object is not callable", self.type_name(callee));
                        return Err(self.err(T::TypeError, &msg));
                    };
                    if m.is_obj_kind(ty::FUNC as u8) {
                        (m, &[callee])
                    } else if m.is_obj_kind(ty::INST as u8)
                        && self.user_method(m, Dn::Get).is_some()
                    {
                        // As `Vm::call_dunder`: a descriptor in Python.
                        (self.prelude_fn("_descr_call")?, &[m, callee])
                    } else {
                        let c = self.class_of(callee);
                        (self.bind_attr(m, callee, c)?, &[])
                    }
                }
            };
            let pos = positional(prefix, &self.exec.stack[args..args + npos]);
            return if kind == ty::CLASS {
                self.call_class(st, f, &pos, kws, call_pc, ret_pc, cont)
            } else {
                self.call_vec(st, f, &pos, kws, call_pc, ret_pc, cont)
            };
        }
        if callee.is_obj_kind(ty::HOSTFN as u8) {
            let call = self.host_call(callee, args, npos, kwnames, top)?;
            self.exec.request = Some(Request::Host(call));
            return Ok(Some(Value::UNDEFINED));
        }
        if callee.is_obj_kind(ty::BOUND as u8) {
            let recv = self.vslot_hot(callee, 0);
            let f = self.vslot_hot(callee, 1);
            let n = npos + nkw;
            self.ensure_stack(top + n + 1 + 64)
                .map_err(|_| self.oom_retry_expansion(st, call_pc))?;
            for i in (0..n).rev() {
                self.exec.stack[top + 1 + i] = self.exec.stack[args + i];
            }
            self.exec.stack[top] = recv;
            let fi = f.as_native().unwrap_or(0);
            let v = self.call_native(
                fi,
                u32::try_from(top).unwrap_or(0),
                u32::try_from(npos + 1).unwrap_or(0),
                kwnames,
                u32::try_from(top + n + 1).unwrap_or(0),
            )?;
            return Ok(Some(v));
        }
        if let Some(t) = self.type_of_typeobj_hot(callee) {
            if t.is_exception() {
                if nkw > 0 {
                    return self.exc_with_kwargs(t, args, npos, kwnames).map(Some);
                }
                let items = Args::of(&self.exec.stack[args..args + npos]);
                // `OSError(errno, strerror, ...)` makes the subclass that
                // stands for `errno`, as CPython's `OSError.__new__`.
                let t = match (t, &*items) {
                    (T::OSError, [no, _, ..]) if npos <= 5 => os_error_class(*no),
                    _ => t,
                };
                let e = self.new_exception(t, &items)?;
                if matches!(t, T::UnicodeDecodeError | T::UnicodeEncodeError) {
                    return self.unicode_new(e, t == T::UnicodeDecodeError).map(Some);
                }
                return Ok(Some(e));
            }
            if let Some(c) = self.ctor_of(t) {
                self.ensure_stack(top + npos + nkw + 64)
                    .map_err(|_| self.oom_retry_expansion(st, call_pc))?;
                let v = self.call_native(
                    c,
                    u32::try_from(args).unwrap_or(0),
                    u32::try_from(npos).unwrap_or(0),
                    kwnames,
                    u32::try_from(top).unwrap_or(0),
                )?;
                return Ok(Some(v));
            }
            // The singletons' types give their one instance.
            let one = match t {
                T::NoneType => Some(Value::NONE),
                T::ellipsis => Some(Value::ELLIPSIS),
                T::NotImplementedType => Some(Value::NOT_IMPLEMENTED),
                _ => None,
            };
            if let Some(v) = one {
                if npos + nkw == 0 {
                    return Ok(Some(v));
                }
                // CPython names `type(...)` `ellipsis` but `EllipsisType` here.
                let name = if t == T::ellipsis {
                    "EllipsisType"
                } else {
                    t.name()
                };
                let msg = format!("{name} takes no arguments");
                return Err(self.err(T::TypeError, &msg));
            }
            return Err(self.err(
                T::TypeError,
                &format!("cannot create '{}' instances", t.name()),
            ));
        }
        let msg = format!("'{}' object is not callable", self.type_name(callee));
        Err(self.err(T::TypeError, &msg))
    }

    /// Calls `f(*pos, **kws)` from `st` (the arguments go above its
    /// registers), finishing a pushed frame through `cont`. Like
    /// `call_value`: a builtin's result is returned for the caller to
    /// finish.
    #[allow(clippy::too_many_arguments, reason = "the full call-site description")]
    pub(crate) fn call_vec(
        &mut self,
        st: &mut State,
        f: Value,
        pos: &[Value],
        kws: &[(Value, Value)],
        call_pc: usize,
        ret_pc: usize,
        cont: Cont,
    ) -> Result<Option<Value>, Raised> {
        if let Some(kind) = f.obj_kind().map(u16::from)
            && matches!(kind, ty::METHOD | ty::CLASS | ty::INST | ty::STATICMETHOD)
        {
            // Indirect callables can form cycles without entering a Python
            // function (for example A.__init__ = A). Cross a bytecode frame
            // before following the next link, so limits and parking apply.
            let args = self.alloc_tuple_hot(pos)?;
            let kw = if kws.is_empty() {
                Value::NONE
            } else {
                let d = self.new_dict_hot()?;
                for &(k, v) in kws {
                    self.dict_set(d, k, v)?;
                }
                d
            };
            let invoke = self.prelude_fn("_invoke")?;
            // This re-entry is bounded: invoke is a plain Python function.
            return self.call_vec(st, invoke, &[f, args, kw], &[], call_pc, ret_pc, cont);
        }
        if kws.is_empty() && self.push_func(st, f, pos, call_pc, ret_pc, cont)? {
            return Ok(None);
        }
        let top = st.base + self.code.codes[st.ci as usize].code.nregs as usize + HDR;
        let n = pos.len() + kws.len();
        self.ensure_stack(top + n + 64)?;
        self.exec.stack[top..top + pos.len()].copy_from_slice(pos);
        for (k, (_, v)) in kws.iter().enumerate() {
            self.exec.stack[top + pos.len() + k] = *v;
        }
        let kwnames = if kws.is_empty() {
            Value::NONE
        } else {
            let mut small = [Value::NONE; 4];
            let mut large;
            let names = if kws.len() <= small.len() {
                &mut small[..kws.len()]
            } else {
                large = alloc::vec![Value::NONE; kws.len()];
                &mut large[..]
            };
            for (slot, &(name, _)) in names.iter_mut().zip(kws) {
                *slot = name;
            }
            self.alloc_tuple_hot(names)?
        };
        self.call_value_at(
            st,
            f,
            top,
            pos.len(),
            kwnames,
            call_pc,
            ret_pc,
            top + n + 1,
            cont,
        )
    }

    /// Pushes the frame of plain Python function `f` called with exactly
    /// its positional parameters, the arguments written straight into the
    /// new frame's registers; `false` (nothing done) for any other call.
    fn push_func(
        &mut self,
        st: &mut State,
        f: Value,
        pos: &[Value],
        call_pc: usize,
        ret_pc: usize,
        cont: Cont,
    ) -> Result<bool, Raised> {
        if !f.is_obj_kind(ty::FUNC as u8) {
            return Ok(false);
        }
        let cidx = u32::try_from(self.vslot_raw(f, fn_slot::CODE)).unwrap_or(0);
        let Some(code) = self.code.codes.get(cidx as usize) else {
            return Ok(false);
        };
        let c = &code.code;
        if !c.params.is_simple()
            || c.params.argcount as usize != pos.len()
            || c.is_generator
            || c.is_coroutine
        {
            return Ok(false);
        }
        let nregs = c.nregs as usize;
        let top = st.base + self.code.codes[st.ci as usize].code.nregs as usize + HDR;
        self.ensure_stack(top + nregs + 1)?;
        self.exec.stack[top..top + pos.len()].copy_from_slice(pos);
        for v in &mut self.exec.stack[top + pos.len().min(nregs)..top + nregs] {
            *v = Value::UNDEFINED;
        }
        self.enter_frame(st, f, cidx, top, call_pc, ret_pc, cont)?;
        Ok(true)
    }

    /// The `Ic::New` entry for calling class `c` with `argc` positional
    /// arguments, when `call_class` would only allocate an instance and run
    /// a plain Python `__init__` (metaclass `type`, no `__new__`, no
    /// builtin or exception base, simple parameters).
    fn new_ic(&mut self, c: Value, argc: usize) -> Option<Ic> {
        let cr = c.as_obj().filter(|_| Vm::is_class(c))?;
        // A metaclass could gain `__call__` without changing `c`'s version.
        if self.meta_of_hot(c).is_some() {
            return None;
        }
        let base = self.class_base_t(c);
        if self.raw_hot(cr, cls::FLAGS) & f::NEW != 0
            || base == T::type_
            || base.is_exception()
            || Vm::is_bx_type(base)
        {
            return None;
        }
        let k = self.dn(Dn::Init).ok()?;
        let init = self.class_lookup(c, k)?;
        if !init.is_obj_kind(ty::FUNC as u8) {
            return None;
        }
        let code = u32::try_from(self.vslot_raw(init, fn_slot::CODE)).ok()?;
        let k = &self.code.codes.get(code as usize)?.code;
        if !k.params.is_simple()
            || k.params.argcount as usize != argc + 1
            || k.is_generator
            || k.is_coroutine
        {
            return None;
        }
        Some(Ic::New {
            version: self.raw_hot(cr, cls::VERSION),
            init,
            code,
        })
    }

    /// `cls(...)` (arguments at stack index `args`) through call site
    /// `slot`'s `Ic::New`, filling it on a miss: allocates the instance and
    /// pushes `__init__` with `Cont::Init`. `false` (nothing done) when the
    /// class does not qualify. Out of line: the dispatch loop's register
    /// allocation is sensitive to its size.
    #[allow(clippy::too_many_arguments, reason = "the full call-site description")]
    #[inline(never)]
    fn call_new(
        &mut self,
        st: &mut State,
        callee: Value,
        args: usize,
        argc: usize,
        slot: usize,
        call_pc: usize,
        ret_pc: usize,
    ) -> Result<bool, Raised> {
        let hit = match self.code.ics[slot] {
            Ic::New {
                version,
                init,
                code,
            } if callee
                .as_obj()
                .is_some_and(|cr| self.heap.get_raw_guarded(cr, cls::VERSION) == version) =>
            {
                Some((init, code))
            }
            _ => match self.new_ic(callee, argc) {
                Some(ic @ Ic::New { init, code, .. }) => {
                    self.code.ics[slot] = ic;
                    Some((init, code))
                }
                _ => None,
            },
        };
        let Some((init, cidx)) = hit else {
            return Ok(false);
        };
        let inst = self.alloc_of_class(callee, &[])?;
        let top = st.base + self.code.codes[st.ci as usize].code.nregs as usize + HDR;
        let nregs = self
            .code
            .codes
            .get(cidx as usize)
            .map_or(0, |c| c.code.nregs as usize)
            .max(argc + 1);
        self.ensure_stack(top + nregs + 1)?;
        self.exec.stack.copy_within(args..args + argc, top + 1);
        self.exec.stack[top] = inst;
        for v in &mut self.exec.stack[top + argc + 1..top + nregs] {
            *v = Value::UNDEFINED;
        }
        self.enter_frame(st, init, cidx, top, call_pc, ret_pc, Cont::Init(inst))?;
        Ok(true)
    }

    /// Calls user class `cls`: `__new__` and `__init__` (CPython's
    /// `type.__call__`).
    #[allow(clippy::too_many_arguments, reason = "the full call-site description")]
    #[cold]
    fn call_class(
        &mut self,
        st: &mut State,
        cls: Value,
        pos: &[Value],
        kws: &[(Value, Value)],
        call_pc: usize,
        ret_pc: usize,
        cont: Cont,
    ) -> Result<Option<Value>, Raised> {
        if self.uflags(cls) & f::CALL != 0
            && let Some(call) = self.user_method(cls, Dn::Call)
        {
            // The metaclass's `__call__`.
            let mut all = Vec::with_capacity(pos.len() + 1);
            all.push(cls);
            all.extend_from_slice(pos);
            return self.call_vec(st, call, &all, kws, call_pc, ret_pc, cont);
        }
        let fl = cls.as_obj().map_or(0, |r| self.raw_hot(r, cls::FLAGS));
        // A metaclass without `__new__` makes classes with `type.__new__`.
        let meta = self.class_base_t(cls) == T::type_;
        let (func, all, inner) = if fl & f::NEW != 0 || meta {
            let k = self.dn(Dn::New)?;
            let m = self.class_lookup(cls, k).unwrap_or(Value::NONE);
            let m = if m.is_obj_kind(ty::STATICMETHOD as u8) {
                self.vslot_hot(m, 0)
            } else {
                m
            };
            let mut all = Vec::with_capacity(pos.len() + 1);
            all.push(cls);
            all.extend_from_slice(pos);
            let args = self.alloc_tuple_hot(pos)?;
            let kw = if kws.is_empty() {
                Value::NONE
            } else {
                let d = self.new_dict_hot()?;
                for &(k, v) in kws {
                    self.dict_set(d, k, v)?;
                }
                d
            };
            (m, all, Cont::NewInit { cls, args, kw })
        } else if Vm::is_bx_type(self.class_base_t(cls)) {
            // A subclass of a builtin type: the prelude builds the value
            // and runs `__init__`.
            let args = self.alloc_tuple_hot(pos)?;
            let kw = if kws.is_empty() {
                Value::NONE
            } else {
                let d = self.new_dict_hot()?;
                for &(k, v) in kws {
                    self.dict_set(d, k, v)?;
                }
                d
            };
            let f = self.prelude_fn("_bx_call")?;
            return self.call_vec(st, f, &[cls, args, kw], &[], call_pc, ret_pc, cont);
        } else {
            let inst = self.alloc_of_class(cls, pos)?;
            let Some(init) = self.user_method(inst, Dn::Init) else {
                if !kws.is_empty() && self.class_base_t(cls).is_exception() {
                    let name = String::from(self.class_name(cls));
                    self.exc_init_kwargs(inst, &name, kws)?;
                    return Ok(Some(inst));
                }
                if (!pos.is_empty() || !kws.is_empty()) && !self.class_base_t(cls).is_exception() {
                    let msg = format!("{}() takes no arguments", self.class_name(cls));
                    return Err(self.err(T::TypeError, &msg));
                }
                if inst.is_obj_kind(ty::EXC as u8)
                    && let Some(decode) = self.unicode_decode(inst)
                {
                    return self.unicode_new(inst, decode).map(Some);
                }
                return Ok(Some(inst));
            };
            if init.is_obj_kind(ty::FUNC as u8) {
                let mut all = Vec::with_capacity(pos.len() + 1);
                all.push(inst);
                all.extend_from_slice(pos);
                (init, all, Cont::Init(inst))
            } else {
                // Any other callable binds as an attribute does (a builtin
                // function gets only the arguments).
                let b = self.bind_attr(init, inst, cls)?;
                if b == Value::UNDEFINED {
                    self.exec.request = None;
                    return Err(self.err(
                        T::TypeError,
                        "micro-monty does not support properties as special methods",
                    ));
                }
                (b, pos.to_vec(), Cont::Init(inst))
            }
        };
        let depth = self.exec.depth;
        let (cp, rp) = self.push_tramps(st, &[cont], call_pc, ret_pc)?;
        match self.call_vec(st, func, &all, kws, cp, rp, inner) {
            Ok(None) => Ok(None),
            Ok(Some(v)) => {
                self.pop_tramps(st, depth);
                // A builtin `__new__` that hands off (`type.__new__` of a
                // class whose merge is long): its call, then `inner`. Or a
                // builtin `__new__` (a metaclass's `type.__new__`), then a
                // Python `__init__`.
                let (f, a, kw, c, then) = if v == Value::UNDEFINED {
                    // Only a Python function to call with nothing past its
                    // `cont`: a generator to send to, a builtin and an
                    // `outer` continuation are `drive`'s.
                    match self.exec.request.take() {
                        Some(Request::Call {
                            func,
                            args,
                            kw,
                            cont: c,
                            outer: Cont::None,
                        }) if func.is_obj_kind(ty::FUNC as u8) => (func, args, kw, c, inner),
                        _ => {
                            return Err(self.err(
                                T::TypeError,
                                "micro-monty does not support builtin __init__ or __new__ here",
                            ));
                        }
                    }
                } else {
                    match self.finish(st.base, inner, Outcome::Value(v))? {
                        Next::Acc(x) => return Ok(Some(x)),
                        Next::Invoke(f, a, kw, c) => (f, a, kw, c, Cont::None),
                        _ => {
                            return Err(self.err(
                                T::TypeError,
                                "micro-monty does not support this __new__ result",
                            ));
                        }
                    }
                };
                let kws = if kw == Value::NONE {
                    Vec::new()
                } else {
                    self.dict_items_vec(kw)
                };
                let (cp, rp) = self.push_tramps(st, &[cont, then], call_pc, ret_pc)?;
                match self.call_vec(st, f, &a, &kws, cp, rp, c) {
                    Ok(None) => Ok(None),
                    // No frame was entered (a generator function): the
                    // continuations pushed for it have nothing to finish.
                    Ok(Some(_)) => {
                        self.pop_tramps(st, depth);
                        self.exec.request = None;
                        Err(self.err(
                            T::TypeError,
                            "micro-monty does not support builtin __init__ or __new__ here",
                        ))
                    }
                    Err(e) => {
                        self.pop_tramps(st, depth);
                        Err(e)
                    }
                }
            }
            Err(e) => {
                self.pop_tramps(st, depth);
                Err(e)
            }
        }
    }

    /// Pushes continuation frames (the one-instruction trampoline) for
    /// `conts`, outermost first; returns the call and return pcs a callee
    /// above them uses.
    #[cold]
    pub(crate) fn push_tramps(
        &mut self,
        st: &mut State,
        conts: &[Cont],
        call_pc: usize,
        ret_pc: usize,
    ) -> Result<(usize, usize), Raised> {
        let depth = self.exec.depth;
        let mut pcs = (call_pc, ret_pc);
        for &c in conts {
            if c == Cont::None {
                continue;
            }
            let top = st.base + self.code.codes[st.ci as usize].code.nregs as usize + HDR;
            let entered = self.ensure_stack(top + 1).and_then(|()| {
                self.enter_frame(st, Value::NONE, self.exec.tramp, top, pcs.0, pcs.1, c)
            });
            if let Err(e) = entered {
                // All or none: `st` is the caller's frame again.
                self.pop_tramps(st, depth);
                return Err(e);
            }
            pcs = (0, 0);
        }
        Ok(pcs)
    }

    /// Where the dispatch loop goes after an operation landed (`r`):
    /// `None` continues at `st` (after a safepoint); otherwise the loop
    /// returns this. `pc`, `base` and `acc` are the loop's values before
    /// the operation. Out of line to keep the loop small.
    #[cold]
    #[inline(never)]
    fn landing(
        &mut self,
        st: &mut State,
        r: Result<Landed, Raised>,
        pc: usize,
        base: usize,
        acc: Value,
    ) -> Option<Result<Flow, Fault>> {
        match r {
            Ok(Landed::Go) => {
                self.limits.ticks -= 1;
                if self.limits.ticks <= 0
                    && let Some(p) = self.safepoint(st)
                {
                    return Some(Ok(Flow::Park(p)));
                }
                None
            }
            Ok(Landed::Host(call)) => Some(Ok(Flow::Host(call))),
            Ok(Landed::Reraise) => {
                st.acc = acc;
                Some(Err(Fault { reraise: true }))
            }
            Ok(Landed::Fault) => Some(Err(Fault { reraise: false })),
            Ok(Landed::Block(a)) => Some(Ok(Flow::Block(a))),
            Err(Raised) => {
                // The operation raised in the frame it started from: `st`
                // is that frame, and only its pc and accumulator are put
                // back. One that failed after `st` moved (a frame entered
                // or left) would unwind the new frame's code with this
                // frame's pc and registers, so every step that can fail
                // comes before the frame entry (`Vm::start_run`,
                // `Vm::push_tramps`, `Vm::await_yield`), or the frames it
                // entered are popped first (`Vm::drive`), or the error is
                // raised in the new frame (`Landed::Fault`,
                // `Vm::gen_throw`). Asserted here only: an error that
                // leaves the dispatch loop through `tri!` or `fail!` is
                // not checked.
                debug_assert_eq!(st.base, base, "an operation failed in another frame");
                st.pc = pc;
                st.base = base;
                st.acc = acc;
                Some(Err(Fault { reraise: false }))
            }
        }
    }

    /// The truth of `st.acc` for a conditional jump at `st.pc` that is not
    /// a bool or `None`; `None` when a user `__bool__`/`__len__` was
    /// requested (the jump finishes when it returns).
    #[inline(never)]
    fn jump_truth(&mut self, st: &State, opcode: u8) -> Result<Option<bool>, Raised> {
        let acc = st.acc;
        if let Some(i) = acc.as_int() {
            return Ok(Some(i != 0));
        }
        if self.uflags(acc) & (f::BOOL | f::LEN) != 0 || acc == Value::NOT_IMPLEMENTED {
            let bc = &self.code.codes[st.ci as usize].code.bytecode;
            let pc = st.pc;
            let target = u32::try_from(operand(bc, pc, 0)).unwrap_or(0);
            self.op_truth(acc, Vm::truth_mode(opcode), target)?;
            return Ok(None);
        }
        Ok(Some(self.truthy(acc)))
    }

    /// The slow end of an operation in the dispatch loop: it left a request
    /// (`failed` false), or failed and needs Python code, which its prelude
    /// twin `twin(*args)` runs (or failed for good). Out of line to keep the
    /// loop small.
    #[cold]
    #[inline(never)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the operation's full description"
    )]
    fn op_slow(
        &mut self,
        st: &mut State,
        failed: bool,
        len: usize,
        cont: Cont,
        twin: &str,
        args: &[Value],
        discard: bool,
    ) -> Option<Result<Flow, Fault>> {
        // Before `land`, so `landing` sees a frame it moved to.
        let (pc, base) = (st.pc, st.base);
        let r = if failed && !self.exec.slow {
            Err(Raised)
        } else if failed {
            self.exec.slow = false;
            let c = if discard { Cont::Discard } else { Cont::None };
            #[cfg(target_arch = "wasm32")]
            let argv = {
                let mut argv = args.to_vec();
                // `op::FORMAT` passes `Value::UNDEFINED` as the 3rd arg
                // placeholder on wasm32 so `""` is only interned when handing
                // off to `_op_fmt` (keeping it off the fast path and preserving
                // real exceptions on OOM).
                if twin == "_op_fmt" && argv.get(2) == Some(&Value::UNDEFINED) {
                    if let Ok(empty) = self.intern("") {
                        argv[2] = empty;
                    } else {
                        return self.landing(st, Err(Raised), pc, base, st.acc);
                    }
                }
                argv
            };
            #[cfg(not(target_arch = "wasm32"))]
            let argv = args.to_vec();
            self.prelude_fn(twin)
                .and_then(|f| self.slow_call(f, argv, Value::NONE))
                .map(|(f, args, _)| self.request_call(f, args, c))
                .and_then(|_| self.land(st, pc, pc + len, cont))
        } else {
            self.land(st, pc, pc + len, cont)
        };
        let acc = st.acc;
        self.landing(st, r, pc, base, acc)
    }

    /// A fault at `st.pc` with "needs Python code" pending (`unwind`): at
    /// `FOR_ITER` or `SEND`, whose native `next()` asked for it, a `zip` or
    /// `enumerate` reading too many iterators for one step
    /// (`ops::LONG_NEXT`), it goes on in the prelude's `_nest_next`, whose
    /// item or end the instruction's continuation takes. True when it
    /// landed there; false at another instruction or iterator, or when it
    /// raised at `st.pc`, which then unwinds. Here and not in their dispatch
    /// arms, which a third outcome made 5 instructions an item slower on
    /// wasm (dict +0.14% [M]).
    #[cold]
    #[inline(never)]
    fn iter_fault(&mut self, st: &mut State) -> bool {
        let pc = st.pc;
        let bc = &self.code.codes[st.ci as usize].code.bytecode;
        let (w, x) = (bc[pc], bc.get(pc + 1).copied().unwrap_or(0));
        let cont = match op_of(w) {
            op::FOR_ITER | op::FOR_ITER_STAR | op::FOR_RANGE | op::FOR_RANGE_STAR => {
                Cont::ForIter(x)
            }
            // SEND's `rj` layout: the 24-bit exit pc in the second word.
            op::SEND => Cont::Send(x & 0xff_ffff),
            _ => return false,
        };
        let it = self.exec.stack[st.base + ((w >> 8) & 0xff) as usize];
        if !Vm::nests(it) {
            return false;
        }
        match self
            .nest_next(it, cont)
            .and_then(|_| self.land(st, pc, pc + 2, Cont::None))
        {
            Ok(Landed::Go) => return true,
            Ok(_) => {
                self.err(T::SystemError, "micro-monty: a stepped next() did not land");
            }
            Err(Raised) => {}
        }
        st.pc = pc;
        false
    }

    /// `BUILD_STRING` at `st.pc` over parts too long for one step: the
    /// stepped `''.join` of them, landing at the next instruction. True
    /// when it raised at `st.pc`.
    #[cold]
    #[inline(never)]
    fn build_string_steps(&mut self, st: &mut State) -> bool {
        let pc = st.pc;
        let w = self.code.codes[st.ci as usize].code.bytecode[pc];
        let r = st.base + ((w >> 8) & 0xff) as usize;
        let n = (w >> 16) as usize;
        let parts = self.exec.stack[r..r + n].to_vec();
        let res = self.alloc_tuple(&parts).and_then(|t| {
            let sep = self.intern("")?;
            crate::strmeth::join_big(self, sep, t)
        });
        let landed = match res {
            Ok(v) if v != Value::UNDEFINED => {
                st.acc = v;
                st.pc = pc + 1;
                return false;
            }
            // `_steps`' frame, or a `RecursionError` for it.
            Ok(_) => self.land(st, pc, pc + 1, Cont::None),
            Err(Raised) => Err(Raised),
        };
        match landed {
            Ok(Landed::Go) => return false,
            Ok(_) => {
                self.err(T::SystemError, "micro-monty: a stepped join did not land");
            }
            Err(Raised) => {}
        }
        st.pc = pc;
        true
    }

    /// Pops frames above `depth` without running them (continuation frames
    /// a call did not need); `st` becomes the frame below them.
    pub(crate) fn pop_tramps(&mut self, st: &mut State, depth: u32) {
        while self.exec.depth > depth {
            let Some(f) = self.pop_frame(st) else { break };
            if f.cont < crate::vm::ITER_LINK {
                self.cont_take(f.cont);
            }
        }
    }

    /// Acts on the request a builtin or an operation left (it returned
    /// `UNDEFINED`) for the instruction at `call_pc`; `op_cont` finishes the
    /// operation itself.
    #[cold]
    pub(crate) fn land(
        &mut self,
        st: &mut State,
        call_pc: usize,
        ret_pc: usize,
        op_cont: Cont,
    ) -> Result<Landed, Raised> {
        // The registers an unpack or `LOAD_METHOD` fills once the code it
        // hands off to returns are temporaries no instruction reads before
        // that: they hold nothing while it runs, or what an earlier
        // statement left there stays a root (the frame waits as a caller,
        // cleared only of what is dead around the instruction). Here and
        // not in the dispatch loop, which this would slow.
        let (r, n) = match op_cont {
            Cont::Unpack { r, n } => (usize::from(r), usize::from(n)),
            Cont::StoreReg(r) => (usize::from(r), 1),
            _ => (0, 0),
        };
        #[cfg(debug_assertions)]
        let fill = if n == 0 {
            DEAD
        } else {
            dead_fill(&mut self.gc.dead_cache, &self.code.codes, st.ci)
        };
        #[cfg(not(debug_assertions))]
        let fill = DEAD;
        if let Some(regs) = self.exec.stack.get_mut(st.base + r..st.base + r + n) {
            regs.fill(fill);
        }
        match self.exec.request.take() {
            Some(Request::Host(call)) => {
                if op_cont != Cont::None {
                    let (cp, rp) = self.push_tramps(st, &[op_cont], call_pc, ret_pc)?;
                    self.host.host_call = Some((call.id, u32::try_from(cp).unwrap_or(0)));
                    st.pc = rp;
                    return Ok(Landed::Host(call));
                }
                self.host.host_call = Some((call.id, u32::try_from(call_pc).unwrap_or(0)));
                st.pc = ret_pc;
                Ok(Landed::Host(call))
            }
            #[cfg(feature = "asyncio")]
            Some(Request::Run(c)) => {
                if self.in_event_loop(st) {
                    return Err(self.err(
                        T::RuntimeError,
                        "asyncio.run() cannot be called from a running event loop",
                    ));
                }
                self.start_run(st, c, call_pc, ret_pc)?;
                Ok(Landed::Go)
            }
            Some(Request::Call {
                func,
                args,
                kw,
                cont,
                outer,
            }) => {
                let pending: Vec<Cont> = [op_cont, outer]
                    .into_iter()
                    .filter(|c| *c != Cont::None)
                    .collect();
                self.drive(
                    st,
                    Next::Invoke(func, args, kw, cont),
                    call_pc,
                    ret_pc,
                    pending,
                )
            }
            Some(Request::Throw { gn, exc, cont }) => {
                let pending: Vec<Cont> =
                    [op_cont].into_iter().filter(|c| *c != Cont::None).collect();
                self.drive(st, Next::Throw(gn, exc, cont), call_pc, ret_pc, pending)
            }
            None => Err(self.err(T::SystemError, "micro-monty: a builtin returned no value")),
        }
    }

    /// Carries out `next` for the instruction at `call_pc` of `st`, with
    /// `pending` continuations (outermost first) still to finish it.
    #[cold]
    pub(crate) fn drive(
        &mut self,
        st: &mut State,
        mut next: Next,
        call_pc: usize,
        ret_pc: usize,
        mut pending: Vec<Cont>,
    ) -> Result<Landed, Raised> {
        // Builtins that hand off to builtins, counted like frames.
        let mut chained = 0;
        loop {
            next = match next {
                Next::Acc(v) => match pending.pop() {
                    None => {
                        st.acc = v;
                        st.pc = ret_pc;
                        return Ok(Landed::Go);
                    }
                    Some(c) => self.finish(st.base, c, Outcome::Value(v))?,
                },
                Next::Jump(t, v) => {
                    if pending.is_empty() {
                        st.acc = v;
                        st.pc = t as usize;
                        return Ok(Landed::Go);
                    }
                    Next::Acc(v)
                }
                Next::Reraise(e) => {
                    self.exec.exc = e;
                    st.pc = call_pc;
                    return Ok(Landed::Reraise);
                }
                Next::Pass => match pending.pop() {
                    None => return Err(Raised),
                    Some(c) => self.finish(st.base, c, Outcome::Raise)?,
                },
                Next::AwaitYield(y, w) => {
                    if !pending.is_empty() {
                        return Err(self.err(T::SystemError, "micro-monty: bad await step"));
                    }
                    return self.await_yield(st, y, w, call_pc);
                }
                Next::Invoke(..) | Next::Throw(..) => {
                    let depth = self.exec.depth;
                    let (cp, rp) = self.push_tramps(st, &pending, call_pc, ret_pc)?;
                    let (r, cont) = match next {
                        Next::Throw(gn, exc, cont) => (
                            self.gen_throw(st, gn, exc, cont, cp, rp).map(Invoked::from),
                            cont,
                        ),
                        Next::Invoke(f, args, kw, cont) => {
                            let pushed = if kw == Value::NONE {
                                self.push_func(st, f, &args, cp, rp, cont)
                            } else {
                                Ok(false)
                            };
                            let r = match pushed {
                                Ok(true) => Ok(Invoked::Frame),
                                Ok(false) => self.invoke(st, f, &args, kw, cont, cp, rp),
                                Err(e) => Err(e),
                            };
                            (r, cont)
                        }
                        _ => (Ok(Invoked::Frame), Cont::None),
                    };
                    match r {
                        Ok(Invoked::Frame) => return Ok(Landed::Go),
                        Ok(Invoked::Fault) => return Ok(Landed::Fault),
                        Ok(Invoked::Request) if !pending.is_empty() || cont != Cont::None => {
                            if matches!(self.exec.request, Some(Request::Host(_)))
                                && let Some(Request::Host(call)) = self.exec.request.take()
                            {
                                // A host function as a dunder: continuation
                                // frames carry the rest.
                                let Ok((cp2, rp2)) = self.push_tramps(st, &[cont], cp, rp) else {
                                    // The pending continuations' frames go
                                    // too: `st` is the caller's again.
                                    self.pop_tramps(st, depth);
                                    return Err(Raised);
                                };
                                self.host.host_call =
                                    Some((call.id, u32::try_from(cp2).unwrap_or(0)));
                                st.pc = rp2;
                                return Ok(Landed::Host(call));
                            }
                            self.pop_tramps(st, depth);
                            pending.push(cont);
                            self.request_next(&mut pending, &mut chained)?
                        }
                        Ok(Invoked::Request) => {
                            if matches!(self.exec.request, Some(Request::Host(_)))
                                && let Some(Request::Host(call)) = self.exec.request.take()
                            {
                                self.host.host_call =
                                    Some((call.id, u32::try_from(cp).unwrap_or(0)));
                                st.pc = rp;
                                return Ok(Landed::Host(call));
                            }
                            self.pop_tramps(st, depth);
                            self.request_next(&mut pending, &mut chained)?
                        }
                        Ok(Invoked::Value(v)) => {
                            self.pop_tramps(st, depth);
                            self.finish(st.base, cont, Outcome::Value(v))?
                        }
                        Ok(Invoked::Out(out)) => {
                            self.pop_tramps(st, depth);
                            self.finish(st.base, cont, out)?
                        }
                        Err(Raised) => {
                            self.pop_tramps(st, depth);
                            self.exec.request = None;
                            self.finish(st.base, cont, Outcome::Raise)?
                        }
                    }
                }
            };
        }
    }

    /// The call a builtin left as its request, as the next step. A chain of
    /// builtins requesting builtins pushes no frame of its own, so it is
    /// bounded here (`object.__str__` as `__repr__` chains without end).
    #[cold]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn request_next(
        &mut self,
        pending: &mut Vec<Cont>,
        chained: &mut usize,
    ) -> Result<Next, Raised> {
        *chained += 1;
        // Each hop re-pushes the pending continuations as frames, so a
        // longer chain costs quadratic time; CPython counted C recursion
        // against the same limit.
        if *chained >= self.limits.recursion_limit as usize {
            self.exec.request = None;
            let _ = self.err(
                T::RecursionError,
                "maximum recursion depth exceeded while calling a Python object",
            );
            return Ok(Next::Pass);
        }
        match self.exec.request.take() {
            Some(Request::Call {
                func,
                args,
                kw,
                cont,
                outer,
            }) => {
                if outer != Cont::None {
                    pending.push(outer);
                }
                Ok(Next::Invoke(func, args, kw, cont))
            }
            Some(Request::Throw { gn, exc, cont }) => Ok(Next::Throw(gn, exc, cont)),
            _ => Err(self.err(
                T::SystemError,
                "micro-monty: unsupported request in a continuation",
            )),
        }
    }

    /// Calls (a generator: sends to) `f` from `st`, a call from `call_pc`
    /// returning to `ret_pc` through `cont`.
    #[allow(clippy::too_many_arguments, reason = "the full call-site description")]
    #[cold]
    fn invoke(
        &mut self,
        st: &mut State,
        f: Value,
        args: &[Value],
        kw: Value,
        cont: Cont,
        call_pc: usize,
        ret_pc: usize,
    ) -> Result<Invoked, Raised> {
        if Vm::is_gen(f) {
            let v = args.first().copied().unwrap_or(Value::NONE);
            return self
                .gen_resume(st, f, v, cont, call_pc, ret_pc)
                .map(Invoked::from);
        }
        if f.is_obj_kind(ty::CORO as u8) {
            // `coroutine.send(None)`: its frame runs as an `await` would.
            self.start_coro_frame(st, f, call_pc, ret_pc, cont)?;
            return Ok(Invoked::Frame);
        }
        let kws: Vec<(Value, Value)> = if kw.is_obj_kind(ty::DICT as u8) {
            self.dict_items_vec(kw)
        } else {
            Vec::new()
        };
        match self.call_vec(st, f, args, &kws, call_pc, ret_pc, cont)? {
            None => Ok(Invoked::Frame),
            Some(v) if v == Value::UNDEFINED => Ok(Invoked::Request),
            Some(v) => Ok(Invoked::Value(v)),
        }
    }

    /// A deref op or a closure given something other than a cell, which
    /// only bytecode the compiler never emits can do.
    #[cold]
    #[inline(never)]
    fn not_a_cell(&mut self) -> Raised {
        self.err(T::SystemError, "micro-monty: not a cell")
    }

    /// Whether `v` is a tuple of cells, as `MAKE_FUNCTION` takes a closure.
    #[inline(never)]
    fn is_closure(&self, v: Value) -> bool {
        v.is_obj_kind(ty::TUPLE as u8)
            && (0..self.tuple_len(v)).all(|i| {
                let i = u32::try_from(i).unwrap_or(u32::MAX);
                self.vslot(v, i).is_obj_kind(ty::CELL as u8)
            })
    }

    fn vslot_raw(&self, v: Value, i: u32) -> u64 {
        v.as_obj().map_or(0, |r| self.raw_hot(r, i))
    }

    fn func_qualname(&self, func: Value) -> &str {
        self.str_ref(self.vslot(func, fn_slot::QUALNAME))
    }

    /// CPython's `positional_only_passed_as_keyword`, raised at the first
    /// keyword no parameter takes when there is no `**kwargs`: every
    /// positional-only parameter any keyword names, in parameter order,
    /// in one quoted list.
    #[cold]
    #[inline(never)]
    fn posonly_as_keyword(
        &self,
        name: &str,
        posonly: &[&str],
        kws: &[(Value, Value)],
    ) -> Option<String> {
        let mut list = String::new();
        for &n in posonly {
            if kws.iter().any(|&(k, _)| self.str_ref(k) == n) {
                if !list.is_empty() {
                    list.push_str(", ");
                }
                list.push_str(n);
            }
        }
        if list.is_empty() {
            return None;
        }
        Some(format!(
            "{name}() got some positional-only arguments passed as keyword arguments: '{list}'"
        ))
    }

    /// The general argument binder for Python functions: positional,
    /// keywords, defaults, `*args`, `**kwargs`, keyword-only (CPython's
    /// rules and messages). Writes the parameters from `base`. `rest`, when
    /// given, is `*args` already built from the arguments past `pos`.
    fn bind_function(
        &mut self,
        func: Value,
        code: &CodeObj,
        pos: &[Value],
        kws: &[(Value, Value)],
        base: usize,
        rest: Option<Value>,
    ) -> Result<(), Raised> {
        let defaults = self.vslot(func, fn_slot::DEFAULTS);
        let kwdefaults = self.vslot(func, fn_slot::KWDEFAULTS);
        self.bind_params(
            func,
            &code.code.varnames,
            &code.code.params,
            defaults,
            kwdefaults,
            pos,
            kws,
            base,
            rest,
        )
    }

    /// Populate the positional and variadic slots before binding keywords.
    #[allow(clippy::too_many_arguments, reason = "signature and call window")]
    pub(crate) fn bind_params<'a, N, S>(
        &mut self,
        name: N,
        names: &'a [S],
        p: &mm_compile::bytecode::ParamSpec,
        defaults: Value,
        kwdefaults: Value,
        pos: &[Value],
        kws: &[(Value, Value)],
        base: usize,
        rest: Option<Value>,
    ) -> Result<(), Raised>
    where
        (N, &'a [S]): Into<BindNames<'a>>,
    {
        let argc = p.argcount as usize;
        self.exec.stack[base..base + p.total() as usize].fill(Value::UNDEFINED);
        let n = pos.len().min(argc);
        self.exec.stack[base..base + n].copy_from_slice(&pos[..n]);
        if p.varargs {
            self.exec.stack[base + argc + p.kwonly as usize] = match rest {
                Some(t) => t,
                None => self.alloc_tuple_hot(&pos[n..])?,
            };
        }
        self.bind_args(
            &(name, names).into(),
            p,
            defaults,
            kwdefaults,
            pos.len(),
            kws,
            base,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "CPython's binding algorithm in one place"
    )]
    fn bind_args(
        &mut self,
        names: &BindNames<'_>,
        p: &mm_compile::bytecode::ParamSpec,
        defaults: Value,
        kwdefaults: Value,
        npos: usize,
        kws: &[(Value, Value)],
        base: usize,
    ) -> Result<(), Raised> {
        let argc = p.argcount as usize;
        let nkwonly = p.kwonly as usize;
        let vararg_slot = argc + nkwonly;
        let kwarg_slot = vararg_slot + usize::from(p.varargs);
        let mut overflow: Option<String> = None;
        // A `TypeError`'s message breaks out; `?` returns a `MemoryError`.
        let msg = 'fail: {
            if !p.varargs && npos > argc {
                let ndef = if defaults.is_obj_kind(ty::TUPLE as u8) {
                    self.tuple_len(defaults)
                } else {
                    0
                };
                let kw_given = kws
                    .iter()
                    .filter(|(k, _)| {
                        let k = self.str_ref_hot(*k);
                        (argc..vararg_slot).any(|i| names.param(i) == k)
                    })
                    .count();
                let plural = |n: usize| if n == 1 { "" } else { "s" };
                let takes = if ndef > 0 {
                    format!(
                        "from {} to {argc} positional arguments",
                        argc as i64 - ndef as i64
                    )
                } else {
                    format!("{argc} positional argument{}", plural(argc))
                };
                let given = if kw_given > 0 {
                    format!(
                        "{} positional argument{} (and {kw_given} keyword-only argument{}) were given",
                        npos,
                        plural(npos),
                        plural(kw_given)
                    )
                } else {
                    format!("{} {} given", npos, if npos == 1 { "was" } else { "were" })
                };
                // Reported after the keywords, as CPython does.
                let name = names.name(self);
                overflow = Some(format!("{name}() takes {takes} but {given}"));
            }
            let kwdict = if p.varkw {
                let d = self.new_dict_hot()?;
                self.exec.stack[base + kwarg_slot] = d;
                Some(d)
            } else {
                None
            };
            // Keywords.
            for &(k, v) in kws {
                let key = self.str_ref_hot(k);
                let found = (0..vararg_slot).find(|&i| names.param(i) == key);
                match found {
                    Some(i) if i >= p.posonly as usize => {
                        if self.exec.stack[base + i] != Value::UNDEFINED {
                            let name = names.name(self);
                            break 'fail format!(
                                "{name}() got multiple values for argument '{key}'"
                            );
                        }
                        self.exec.stack[base + i] = v;
                    }
                    _ => {
                        if let Some(d) = kwdict {
                            if self.dict_get(d, k)?.is_some() {
                                let name = names.name(self);
                                let key = self.str_ref_hot(k);
                                break 'fail format!(
                                    "{name}() got multiple values for keyword argument '{key}'"
                                );
                            }
                            self.dict_set(d, k, v)?;
                        } else {
                            let name = names.name(self);
                            let cands: Vec<_> = (0..vararg_slot).map(|i| names.param(i)).collect();
                            if let Some(m) =
                                self.posonly_as_keyword(name, &cands[..p.posonly as usize], kws)
                            {
                                break 'fail m;
                            }
                            break 'fail unexpected_keyword(name, &cands, key);
                        }
                    }
                }
            }
            if let Some(msg) = overflow {
                break 'fail msg;
            }
            // Defaults for positional parameters.
            let nd = if defaults.is_obj_kind(ty::TUPLE as u8) {
                self.tuple_len(defaults)
            } else {
                0
            };
            // __defaults__ may contain more entries than positional parameters:
            // the last `argc` are read, without copying the rest.
            let skip = nd.saturating_sub(argc);
            let first_default = argc - (nd - skip);
            let mut missing = Vec::new();
            for i in 0..argc {
                if self.exec.stack[base + i] == Value::UNDEFINED {
                    if i >= first_default {
                        let k = skip + i - first_default;
                        self.exec.stack[base + i] = self.vslot_hot(defaults, k as u32);
                    } else {
                        missing.push(names.param(i));
                    }
                }
            }
            if !missing.is_empty() {
                break 'fail Self::missing(names.name(self), &missing, "positional");
            }
            // Keyword-only defaults.
            for i in argc..vararg_slot {
                if self.exec.stack[base + i] == Value::UNDEFINED {
                    let pname = names.param(i);
                    let mut filled = false;
                    if kwdefaults.is_obj_kind(ty::DICT as u8) {
                        let k = self.intern_hot(pname)?;
                        if let Some(v) = self.dict_get(kwdefaults, k)? {
                            self.exec.stack[base + i] = v;
                            filled = true;
                        }
                    }
                    if !filled {
                        missing.push(pname);
                    }
                }
            }
            if !missing.is_empty() {
                break 'fail Self::missing(names.name(self), &missing, "keyword-only");
            }
            return Ok(());
        };
        // A stand-in for a C function reports what its C parser does.
        let msg = if p.clinic {
            let cands: Vec<_> = (0..vararg_slot).map(|i| names.param(i)).collect();
            self.clinic_msg(names.name(self), &cands, p, defaults, kwdefaults, npos, kws)
                .unwrap_or(msg)
        } else {
            msg
        };
        Err(self.err(T::TypeError, &msg))
    }

    /// The `TypeError` message CPython's C parser for this signature gives a
    /// call of `npos` positional arguments and keywords `kws` that a
    /// stand-in for a C function (`name`, parameters `names` and `p`,
    /// `defaults`, `kwdefaults`) failed to bind, in its order:
    /// `METH_NOARGS`' or `METH_O`'s for the signatures Argument Clinic gives
    /// those (no parameter, or one positional-only), else
    /// `_PyArg_UnpackKeywords`': the total, the positional count, a missing
    /// argument, the earliest parameter given by name and position, the
    /// first unknown keyword. A function in a class takes its receiver
    /// first, which positions do not count. Only the call's shape is read:
    /// `None` when the C rules find nothing wrong.
    #[allow(
        clippy::too_many_arguments,
        reason = "the binder's own view of the call, passed as it has it"
    )]
    #[allow(
        clippy::needless_range_loop,
        reason = "range loops over names, smaller code than the enumerate, take and skip chains"
    )]
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn clinic_msg(
        &self,
        name: &str,
        names: &[&str],
        p: &mm_compile::bytecode::ParamSpec,
        defaults: Value,
        kwdefaults: Value,
        npos: usize,
        kws: &[(Value, Value)],
    ) -> Option<String> {
        use crate::builtins::{conflict_msg, missing_msg, takes_msg};
        let recv = usize::from(name.contains('.'));
        let nargs = npos.checked_sub(recv)?;
        let maxpos = (p.argcount as usize).saturating_sub(recv);
        let posonly = (p.posonly as usize).saturating_sub(recv);
        let names = names.get(recv..)?;
        let ndef = if defaults.is_obj_kind(ty::TUPLE as u8) {
            self.tuple_len(defaults).min(maxpos)
        } else {
            0
        };
        let minpos = maxpos - ndef;
        let keys: Vec<&str> = kws.iter().map(|&(k, _)| self.str_ref(k)).collect();
        if maxpos + p.kwonly as usize == 0 || (maxpos, posonly, p.kwonly, ndef) == (1, 1, 0, 0) {
            // `_PyObject_FunctionStr`: a method by its qualified name, a
            // module function after its module.
            let mut full = String::from(name);
            if recv == 0
                && let Some(c) = self
                    .code
                    .codes
                    .iter()
                    .find(|c| c.code.params.clinic && *c.code.qualname == *name)
                && let Some(m) = self
                    .find_interned("__name__")
                    .and_then(|k| self.dict_get_str(self.globals_of(c), k))
                    .filter(|&m| Vm::is_str(m))
            {
                full = format!("{}.{name}", self.str_ref(m));
            }
            return if !keys.is_empty() {
                Some(format!("{full}() takes no keyword arguments"))
            } else if maxpos == 0 {
                Some(format!("{full}() takes no arguments ({nargs} given)"))
            } else if nargs == 1 {
                None
            } else {
                Some(format!(
                    "{full}() takes exactly one argument ({nargs} given)"
                ))
            };
        }
        let name = name.rsplit('.').next().unwrap_or(name);
        // Bit `j`: keyword-only parameter `j` is required (the clinic's are
        // far fewer than 64).
        let maxargs = (maxpos + p.kwonly as usize).min(names.len());
        let mut kwreq = 0u64;
        for (j, n) in names[maxpos.min(maxargs)..maxargs].iter().enumerate() {
            let has = kwdefaults.is_obj_kind(ty::DICT as u8)
                && self
                    .find_interned(n)
                    .and_then(|k| self.dict_get_str(kwdefaults, k))
                    .is_some();
            kwreq |= u64::from(!has) << (j & 63);
        }
        let given = nargs + keys.len();
        if given > maxargs {
            // "keyword" when no positional was passed (bpo-31229).
            let kind = if nargs == 0 { "keyword " } else { "" };
            return Some(takes_msg(name, "at most", maxargs, kind, given));
        }
        if nargs > maxpos {
            if maxpos == 0 {
                return Some(format!("{name}() takes no positional arguments"));
            }
            let most = if minpos < maxpos {
                "at most"
            } else {
                "exactly"
            };
            return Some(takes_msg(name, most, maxpos, "positional ", nargs));
        }
        let minposonly = posonly.min(minpos);
        if nargs < minposonly {
            let least = if minposonly < maxpos {
                "at least"
            } else {
                "exactly"
            };
            return Some(takes_msg(name, least, minposonly, "positional ", nargs));
        }
        // Past the last required parameter only the keywords left are looked for.
        let reqlimit = if kwreq == 0 {
            minpos
        } else {
            maxpos + 64 - kwreq.leading_zeros() as usize
        };
        let mut left = keys.len();
        for i in nargs.max(posonly)..maxargs {
            let pname = &names[i];
            if left > 0 && keys.contains(pname) {
                left -= 1;
            } else if left == 0 && i >= reqlimit {
                break;
            } else if i < minpos || (i >= maxpos && kwreq >> ((i - maxpos) & 63) & 1 != 0) {
                return Some(missing_msg(name, pname, i + 1));
            }
        }
        if left == 0 {
            return None;
        }
        // A parameter given by name and position, the earliest; then the first
        // keyword no parameter takes.
        for i in posonly..nargs {
            if keys.contains(&names[i]) {
                return Some(conflict_msg(name, names[i], i + 1));
            }
        }
        let takes = &names[posonly..maxargs];
        let key = keys.iter().find(|k| !takes.contains(k))?;
        Some(unexpected_keyword(name, takes, key))
    }

    fn missing(name: &str, missing: &[&str], kind: &str) -> String {
        let quoted: Vec<String> = missing.iter().map(|m| format!("'{m}'")).collect();
        let list = match quoted.len() {
            1 => quoted[0].clone(),
            2 => format!("{} and {}", quoted[0], quoted[1]),
            n => format!("{}, and {}", quoted[..n - 1].join(", "), quoted[n - 1]),
        };
        let n = missing.len();
        format!(
            "{name}() missing {n} required {kind} argument{}: {list}",
            if n == 1 { "" } else { "s" }
        )
    }

    fn make_function(
        &mut self,
        st: &State,
        child: u32,
        flags: u8,
        r: usize,
    ) -> Result<Value, Raised> {
        let cidx = self.code.codes[st.ci as usize].module_base + child;
        if (cidx as usize) >= self.code.codes.len() {
            return Err(self.err(T::SystemError, "bad code index"));
        }
        let mut k = r;
        let mut take = |bit: u8, vm: &Vm| {
            if flags & bit != 0 {
                let v = vm.exec.stack[k];
                k += 1;
                v
            } else {
                Value::NONE
            }
        };
        let defaults = take(1, self);
        let kwdefaults = take(2, self);
        let closure = take(4, self);
        self.new_function(cidx, defaults, kwdefaults, closure)
    }

    /// A function of code `cidx`, in the globals its code runs in.
    pub(crate) fn new_function(
        &mut self,
        cidx: u32,
        defaults: Value,
        kwdefaults: Value,
        closure: Value,
    ) -> Result<Value, Raised> {
        // A frame's free variables are read from the closure unchecked, and
        // the deref ops take only cells: a closure is a tuple of cells.
        if closure != Value::NONE && !self.is_closure(closure) {
            return Err(self.not_a_cell());
        }
        let Some(code) = self.code.codes.get(cidx as usize) else {
            return Err(self.err(T::SystemError, "bad code index"));
        };
        let g = self.globals_of(code);
        let (name, qual) = if code.name == Value::NONE {
            // A module body's names, not interned at its load.
            let code = code.clone();
            (
                self.intern_hot(&code.code.name)?,
                self.intern_hot(&code.code.qualname)?,
            )
        } else {
            (code.name, code.qualname)
        };
        let f = {
            let res = self.heap.alloc_init(
                ty::FUNC,
                0,
                &[name, qual, defaults, kwdefaults, closure, g, Value::NONE],
                &[u64::from(cidx)],
            );
            self.hx_hot(res)
        }?;
        Ok(Value::from_ref(f, ty::FUNC as u8))
    }

    // --------------------------------------------------------- helpers

    fn load_global_slow(&mut self, st: &State, n: usize, ic: usize) -> Result<Value, Raised> {
        let name = self.code.codes[st.ci as usize].names[n];
        // Engine code has namespaces of its own.
        let g = self.globals_of(&self.code.codes[st.ci as usize]);
        if let Some(e) = self.dict_find_entry(g, name)? {
            let entries = self.dict_entries(g);
            let v = self
                .dict_entry(g, e as usize)
                .map_or(Value::UNDEFINED, |kv| kv.1);
            if let Some(entries) = entries {
                self.code.ics[ic] = Ic::Global {
                    version: self.code.gver,
                    entries,
                    idx: e,
                };
            }
            return Ok(v);
        }
        // Prelude code: then the prelude's units, before builtins.
        if self.code.codes[st.ci as usize].gslot == crate::vm::GSLOT_PRELUDE
            && let Some(v) = self.prelude_unit(name)?
        {
            return Ok(v);
        }
        if let Some(v) = self.builtin_get(name)? {
            self.code.ics[ic] = Ic::Builtin {
                version: self.code.gver.wrapping_add(self.code.bver),
                value: v,
            };
            return Ok(v);
        }
        let s = String::from(self.str_ref_hot(name));
        let e = self.err(T::NameError, &format!("name '{s}' is not defined"));
        let locals = self.hint_locals(st, name);
        self.set_name_hint(name, &locals);
        Err(e)
    }

    /// A builtin exception type called with keywords (`NameError(name=…)`),
    /// out of the plain call's way.
    #[cold]
    #[inline(never)]
    fn exc_with_kwargs(
        &mut self,
        t: T,
        args: usize,
        npos: usize,
        kwnames: Value,
    ) -> Result<Value, Raised> {
        let items = Args::of(&self.exec.stack[args..args + npos]);
        let e = self.new_exception(t, &items)?;
        let kws: Vec<(Value, Value)> = self
            .tuple_items(kwnames)
            .into_iter()
            .enumerate()
            .map(|(k, n)| (n, self.exec.stack[args + npos + k]))
            .collect();
        self.exc_init_kwargs(e, t.name(), &kws)?;
        Ok(e)
    }

    /// `raise e`: a `NameError` keeps the raising frame's names for its
    /// suggestion, as CPython's traceback reads them from the last frame.
    /// Every `raise` asks, so it tests one flag until guest code has built
    /// a `NameError` (the interpreter's own carry their names already).
    #[inline]
    fn note_raise(&mut self, st: &State, e: Value) -> Result<(), Raised> {
        if self.render.name_error_built {
            self.note_raise_slow(st, e)?;
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn note_raise_slow(&mut self, st: &State, e: Value) -> Result<(), Raised> {
        if !e.is_obj_kind(ty::EXC as u8) || !self.wants_raise_names(e) {
            return Ok(());
        }
        let name = self.exc_name_attr(e, "name").unwrap_or(Value::NONE);
        let locals = self.hint_locals(st, name);
        self.note_raised_name_error(e, self.code.globals, &locals)
    }

    /// The frame's bound local names for a `NameError`'s hint, or
    /// [`crate::exc::SELF_HAS_NAME`] when its `self` has attribute `name`
    /// (CPython then suggests `self.name`).
    fn hint_locals(&self, st: &State, name: Value) -> Vec<String> {
        let code = &self.code.codes[st.ci as usize].code;
        if !code.is_module
            && Vm::is_str(name)
            && let Some(i) = code.varnames.iter().position(|n| &**n == "self")
        {
            let mut v = self
                .exec
                .stack
                .get(st.base + i)
                .copied()
                .unwrap_or(Value::UNDEFINED);
            if v.is_obj_kind(ty::CELL as u8) {
                v = self.vslot_hot(v, 0);
            }
            if let Some(c) = self.user_class(v)
                && (self.inst_get(v, name).is_some() || self.class_lookup(c, name).is_some())
            {
                return alloc::vec![String::from(crate::exc::SELF_HAS_NAME)];
            }
        }
        self.bound_locals(st)
    }

    fn bound_locals(&self, st: &State) -> Vec<String> {
        let mut out = Vec::new();
        if self.code.codes[st.ci as usize].code.is_module {
            return out;
        }
        for (i, n) in self.code.codes[st.ci as usize]
            .code
            .varnames
            .iter()
            .enumerate()
        {
            let v = self
                .exec
                .stack
                .get(st.base + i)
                .copied()
                .unwrap_or(Value::UNDEFINED);
            let bound = if v.is_obj_kind(ty::CELL as u8) {
                self.vslot_hot(v, 0) != Value::UNDEFINED
            } else {
                v != Value::UNDEFINED
            };
            if bound {
                out.push(String::from(&**n));
            }
        }
        out
    }

    fn unbound_local(&mut self, st: &State, r: usize) -> Raised {
        let pc = u32::try_from(st.pc).unwrap_or(0);
        let name = u8::try_from(r)
            .ok()
            .and_then(|r8| self.code.codes[st.ci as usize].code.reg_name(r8, pc))
            .map_or_default(String::from);
        let is_free = self.code.codes[st.ci as usize]
            .code
            .freevars
            .iter()
            .any(|&f| f as usize == r);
        if is_free {
            self.err(
                T::NameError,
                &format!("cannot access free variable '{name}' where it is not associated with a value in enclosing scope"),
            )
        } else {
            self.err(
                T::UnboundLocalError,
                &format!(
                    "cannot access local variable '{name}' where it is not associated with a value"
                ),
            )
        }
    }

    /// The exception to raise for `raise v`.
    pub(crate) fn raisable(&mut self, v: Value) -> Result<Value, Raised> {
        if v.is_obj_kind(ty::EXC as u8) {
            return Ok(v);
        }
        if let Some(t) = self.type_of_typeobj_hot(v)
            && t.is_exception()
        {
            let e = self.new_exception(t, &[])?;
            if matches!(t, T::UnicodeDecodeError | T::UnicodeEncodeError) {
                // No arguments: `TypeError`.
                return self.unicode_new(e, t == T::UnicodeDecodeError);
            }
            return Ok(e);
        }
        if Vm::is_class(v) && self.class_base_t(v).is_exception() {
            return self.alloc_of_class(v, &[]);
        }
        Err(self.err(T::TypeError, "exceptions must derive from BaseException"))
    }

    /// Whether `except typ` catches `exc`, as a bool; `UNDEFINED` with a
    /// request left for the prelude's `_exc_match_any` when `typ` is a
    /// tuple whose match is longer than a native walk (its items times the
    /// raised class's MRO), which it checks a walk at a time under fuel.
    fn exc_matches(&mut self, exc: Value, typ: Value) -> Result<Value, Raised> {
        if typ.is_obj_kind(ty::TUPLE as u8)
            && self
                .tuple_len(typ)
                .saturating_mul(self.mro_depth(self.class_of(exc)))
                > crate::dict::WALK as usize
        {
            self.prelude_request("_exc_match_any", alloc::vec![exc, typ], Cont::None)?;
            return Ok(Value::UNDEFINED);
        }
        self.exc_matches_short(exc, typ).map(Value::from_bool)
    }

    fn exc_matches_short(&mut self, exc: Value, typ: Value) -> Result<bool, Raised> {
        let user = |vm: &Vm, t: Value| Vm::is_class(t) && vm.class_base_t(t).is_exception();
        let tuple_has_class =
            typ.is_obj_kind(ty::TUPLE as u8) && self.tuple_items(typ).into_iter().any(Vm::is_class);
        if Vm::is_class(typ) || self.user_class(exc).is_some() || tuple_has_class {
            let items = if typ.is_obj_kind(ty::TUPLE as u8) {
                self.tuple_items(typ)
            } else {
                alloc::vec![typ]
            };
            let mut hit = false;
            for t in items {
                let ok = user(self, t) || self.type_of_typeobj_hot(t).is_some_and(T::is_exception);
                if !ok {
                    return Err(self.err(
                        T::TypeError,
                        "catching classes that do not inherit from BaseException is not allowed",
                    ));
                }
                hit |= self.subclass_of(self.class_of(exc), t);
            }
            return Ok(hit);
        }
        let et = self.exc_type(exc);
        if let Some(t) = self.type_of_typeobj_hot(typ) {
            if !t.is_exception() {
                return Err(self.err(
                    T::TypeError,
                    "catching classes that do not inherit from BaseException is not allowed",
                ));
            }
            return Ok(et.is_subclass(t));
        }
        if typ.is_obj_kind(ty::TUPLE as u8) {
            // Every item must be an exception class; nested tuples are not
            // descended into (CPython's `check_except_type_valid`).
            let mut hit = false;
            for t in self.tuple_items(typ) {
                match self.type_of_typeobj_hot(t) {
                    Some(t) if t.is_exception() => hit |= et.is_subclass(t),
                    _ => {
                        return Err(self.err(
                            T::TypeError,
                            "catching classes that do not inherit from BaseException is not allowed",
                        ));
                    }
                }
            }
            return Ok(hit);
        }
        Err(self.err(
            T::TypeError,
            "catching classes that do not inherit from BaseException is not allowed",
        ))
    }

    /// An f-string field's conversion, for `FORMAT` and `FORMAT_SPEC`
    /// only (they then format a value that is not a str, which can be
    /// long work: C4's `stop_before`).
    fn convert(&mut self, v: Value, conv: u8) -> Result<Value, Raised> {
        if !Vm::is_str(v) && self.stop_before() {
            return Err(Raised);
        }
        match conv {
            b'r' => {
                let s = self.repr(v)?;
                self.new_str(&s)
            }
            b'a' => {
                let s = self.repr(v)?;
                let ascii = crate::percent::ascii_escape(self, s)?;
                self.new_str(&ascii)
            }
            b's' => {
                if Vm::is_str(v) {
                    return Ok(v);
                }
                let s = self.stringify(v)?;
                self.new_str(&s)
            }
            _ => Ok(v),
        }
    }

    fn dict_update_op(
        &mut self,
        st: &State,
        d: Value,
        mode: u8,
        key: Value,
        src: Value,
        callee_reg: usize,
    ) -> Result<(), Raised> {
        if mode == 2 {
            if self.dict_get(d, key)?.is_some() {
                let f = self.callee_name(self.exec.stack[callee_reg]);
                let k = String::from(self.str_ref_hot(key));
                return Err(self.err(
                    T::TypeError,
                    &format!("{f} got multiple values for keyword argument '{k}'"),
                ));
            }
            return self.dict_set(d, key, src);
        }
        if !src.is_obj_kind(ty::DICT as u8) {
            let msg = if mode == 1 {
                let f = self.callee_name(self.exec.stack[callee_reg]);
                format!(
                    "{f} argument after ** must be a mapping, not {}",
                    self.type_name(src)
                )
            } else {
                format!("'{}' object is not a mapping", self.type_name(src))
            };
            return Err(self.err(T::TypeError, &msg));
        }
        if mode == 0 {
            // `d.update(src)`, in steps when long.
            use crate::set::{act, phase, res};
            return self
                .bulk(&[d, src], phase(act::DICT, 0, 1, 0), res::NONE, true)
                .map(|_| ());
        }
        for (added, (k, v)) in self.dict_items_charged(src).into_iter().enumerate() {
            let r = if mode == 1 {
                self.spread_key(d, k, callee_reg)
            } else {
                Ok(())
            };
            if let Err(e) = r.and_then(|()| self.dict_set(d, k, v)) {
                if mode == 1 && self.exec.exc == self.exec.memory_error {
                    // A call's `**` spread runs again after a collection
                    // (`Vm::oom_retry_fault`) from the keyword dict it
                    // found: its own keys are the last `added` entries.
                    self.kwargs_unput(d, added);
                }
                return Err(e);
            }
        }
        let _ = st;
        Ok(())
    }

    /// Key `k` of a call's `**` spread into its keyword dict `d`: a string
    /// `d` does not hold yet.
    fn spread_key(&mut self, d: Value, k: Value, callee_reg: usize) -> Result<(), Raised> {
        if !Vm::is_str(k) {
            return Err(self.err(T::TypeError, "keywords must be strings"));
        }
        if self.dict_get(d, k)?.is_some() {
            let f = self.callee_name(self.exec.stack[callee_reg]);
            let ks = String::from(self.str_ref(k));
            return Err(self.err(
                T::TypeError,
                &format!("{f} got multiple values for keyword argument '{ks}'"),
            ));
        }
        Ok(())
    }

    /// CPython's `_PyObject_FunctionStr`: `module.qualname()` unless the
    /// module is `builtins`.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn callee_name(&self, f: Value) -> String {
        // A bound method is named as its function.
        let f = if f.is_obj_kind(ty::BOUND as u8) || f.is_obj_kind(ty::METHOD as u8) {
            self.vslot(f, 1)
        } else {
            f
        };
        if f.is_obj_kind(ty::CLASS as u8) {
            return format!("{}()", self.class_repr_name(f));
        }
        if f.is_obj_kind(ty::FUNC as u8) {
            let g = self.vslot(f, fn_slot::GLOBALS);
            let m = self
                .find_interned("__name__")
                .filter(|_| g.is_obj_kind(ty::DICT as u8))
                .and_then(|k| self.dict_get_str(g, k))
                .filter(|m| Vm::is_str(*m) && self.str_ref(*m) != "builtins");
            return match m {
                Some(m) => format!("{}.{}()", self.str_ref(m), self.func_qualname(f)),
                None => format!("{}()", self.func_qualname(f)),
            };
        }
        if let Some(n) = f.as_native().and_then(builtins::native) {
            return match n.owner {
                Some(t) => format!("{}.{}()", t.name(), n.name()),
                None => format!("{}()", n.name()),
            };
        }
        if let Some(t) = self.type_of_typeobj(f) {
            return format!("{}()", t.name());
        }
        String::from("function")
    }

    /// A class-body name that is not in the namespace: the global or the
    /// builtin.
    fn load_name_slow(&mut self, st: &State, name: Value, _slot: usize) -> Result<Value, Raised> {
        let g = self.globals_of(&self.code.codes[st.ci as usize]);
        if let Some(v) = self.dict_get(g, name)? {
            return Ok(v);
        }
        if let Some(v) = self.builtin_get(name)? {
            return Ok(v);
        }
        let s = String::from(self.str_ref_hot(name));
        let e = self.err(T::NameError, &format!("name '{s}' is not defined"));
        let locals = self.hint_locals(st, name);
        self.set_name_hint(name, &locals);
        Err(e)
    }

    /// Instance `o` and its slots, validated once, if its shape is `shape`
    /// and its class's version is `version`.
    #[inline]
    fn inst_guard(&self, o: Value, version: u64, shape: u32) -> Option<(mm_core::Ref, &[u64])> {
        if !o.is_obj_kind(ty::INST as u8) {
            return None;
        }
        let r = o.as_obj()?;
        let w = self.heap.slot_words(r).ok()?;
        if *w.get(inst::SHAPE as usize)? != Value::int(i64::from(shape))?.to_bits() {
            return None;
        }
        // The kind byte proves a class, which the instance keeps alive.
        let c = Value::from_bits(*w.get(inst::CLASS as usize)?)?;
        let cr = c.as_obj().filter(|_| c.is_obj_kind(ty::CLASS as u8))?;
        (self.heap.get_raw_guarded(cr, cls::VERSION) == version).then_some((r, w))
    }

    /// `GET_ATTR` through its inline cache.
    #[inline]
    fn attr_ic_get(&self, o: Value, version: u64, shape: u32, idx: u32) -> Option<Value> {
        let (_, w) = self.inst_guard(o, version, shape)?;
        let v = Value::from_bits(*w.get(idx as usize)?)?;
        (v != Value::UNDEFINED).then_some(v)
    }

    /// Fills `GET_ATTR`'s cache after `o.name` read an inline attribute.
    fn attr_ic_fill(&mut self, o: Value, name: Value, slot: usize) {
        let c = self.vslot_hot(o, inst::CLASS);
        if self
            .class_lookup(c, name)
            .is_some_and(|d| d.is_obj_kind(ty::PROPERTY as u8) || self.uflags(d) & f::DESCR != 0)
        {
            return;
        }
        if let Some((s, k)) = self.inst_inline_slot(o, name)
            && let Some(cr) = c.as_obj()
        {
            self.code.ics[slot] = Ic::Attr {
                version: self.raw_hot(cr, cls::VERSION),
                shape: s,
                idx: k,
            };
        }
    }

    /// `SET_ATTR` through its inline cache; `false` if it does not apply.
    #[inline]
    fn attr_ic_set(
        &mut self,
        o: Value,
        version: u64,
        shape: u32,
        to: u32,
        idx: u32,
        v: Value,
    ) -> bool {
        let Some((r, len)) = self
            .inst_guard(o, version, shape)
            .map(|(r, w)| (r, w.len()))
        else {
            return false;
        };
        if idx as usize >= len {
            return false;
        }
        // The guard proved `r` an instance (all value slots) of `len` slots.
        self.heap.set_guarded(r, idx, v);
        if to != shape {
            self.heap.set_guarded(
                r,
                inst::SHAPE,
                Value::int(i64::from(to)).unwrap_or(Value::NONE),
            );
        }
        true
    }

    /// Does `LOAD_METHOD`'s cache apply to `o`?
    #[inline]
    fn method_ic_ok(&self, o: Value, version: u64, shape: u32) -> bool {
        self.inst_guard(o, version, shape).is_some()
    }

    /// `o.name` for a method call when it is a plain function of the class
    /// that the instance does not shadow (no bound method is made); fills
    /// the cache.
    fn plain_method(&mut self, o: Value, name: Value, slot: usize) -> Option<Value> {
        let c = self.class_of(o);
        let d = self.class_lookup(c, name)?;
        if !d.is_obj_kind(ty::FUNC as u8) || self.inst_get(o, name).is_some() {
            return None;
        }
        if let Some(s) = self.shape_of(o)
            && o.is_obj_kind(ty::INST as u8)
            && let Some(cr) = c.as_obj()
        {
            self.code.ics[slot] = Ic::UMethod {
                version: self.raw_hot(cr, cls::VERSION),
                shape: s,
                func: d,
            };
        }
        Some(d)
    }

    /// One step of an `iter(callable, sentinel)` iterator: a call request
    /// (nothing when it is exhausted).
    pub(crate) fn calliter_next(&mut self, it: Value, exit: u32) -> Result<Value, Raised> {
        if self.vslot_hot(it, 1) == Value::UNDEFINED {
            return Ok(Value::NONE);
        }
        let f = self.vslot_hot(it, 0);
        self.next_request(Next::Invoke(
            f,
            Args::of(&[]),
            Value::NONE,
            Cont::CallIter { it, exit },
        ))
    }

    // --------------------------------------------------------- dispatch

    #[allow(clippy::cognitive_complexity, reason = "the dispatch loop")]
    #[allow(
        clippy::needless_continue,
        reason = "`goto_frame!` continues the loop from any arm"
    )]
    fn dispatch(&mut self, st: &mut State) -> Result<Flow, Fault> {
        let mut pc = st.pc;
        let mut base = st.base;
        let mut acc = st.acc;

        macro_rules! fail {
            ($reraise:expr) => {{
                st.pc = pc;
                st.base = base;
                st.acc = acc;
                return Err(Fault { reraise: $reraise });
            }};
        }
        macro_rules! tri {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(Raised) => fail!(false),
                }
            };
        }

        let mut codes = self.code.codes.clone();
        'frames: loop {
            if st.ci as usize >= codes.len() {
                // Code loaded during this run (exec, eval, import).
                codes = self.code.codes.clone();
            }
            let Some(mut code) = codes.get(st.ci as usize) else {
                fail!(false);
            };
            let mut bc: &[u32] = &code.code.bytecode;
            let mut icb = code.ic_base as usize;
            // Switches the loop to the code of frame `st.ci` in place
            // (restarting the frame loop if the table copy lacks it).
            macro_rules! goto_frame {
                () => {{
                    match codes.get(st.ci as usize) {
                        Some(c) => {
                            code = c;
                            bc = &c.code.bytecode;
                            icb = c.ic_base as usize;
                            continue;
                        }
                        None => continue 'frames,
                    }
                }};
            }
            macro_rules! reg {
                ($r:expr) => {
                    self.exec.stack[base + $r]
                };
            }
            // A register an instruction reads as its operand: never one a
            // collection cleared as dead (`clear_dead`), in debug builds.
            macro_rules! rd {
                ($r:expr) => {{
                    let v = reg!($r);
                    debug_assert!(
                        v != DEAD || DEAD == Value::UNDEFINED,
                        "read of a cleared register at pc {pc}"
                    );
                    v
                }};
            }
            // The instruction word at `pc`, fetched by the loop below.
            let mut w: u32;
            // Operands of the instruction word `w` at `pc` (see
            // `mm_compile::bytecode::layout`); `x` is its second word.
            macro_rules! wa {
                () => {
                    ((w >> 8) & 0xff) as usize
                };
            }
            macro_rules! wb {
                () => {
                    ((w >> 16) & 0xff) as usize
                };
            }
            macro_rules! wc {
                () => {
                    (w >> 24) as usize
                };
            }
            macro_rules! wu1 {
                () => {
                    ((w >> 8) & 0xffff) as usize
                };
            }
            macro_rules! wu2 {
                () => {
                    (w >> 16) as usize
                };
            }
            macro_rules! wj {
                () => {
                    (w >> 8) as usize
                };
            }
            macro_rules! wx {
                () => {
                    bc[pc + 1] as usize
                };
            }
            // The register and jump operands of the one-word instruction a
            // fused opcode moved `pc` to.
            macro_rules! na {
                () => {
                    ((bc[pc] >> 8) & 0xff) as usize
                };
            }
            macro_rules! nj {
                () => {
                    (bc[pc] >> 8) as usize
                };
            }
            // Writes the loop registers back, for helpers that inspect `st`.
            macro_rules! sync {
                () => {
                    st.pc = pc;
                    st.base = base;
                    st.acc = acc;
                };
            }
            macro_rules! tick {
                () => {
                    self.limits.ticks -= 1;
                    if self.limits.ticks <= 0 {
                        sync!();
                        if let Some(r) = self.safepoint(st) {
                            return Ok(Flow::Park(r));
                        }
                    }
                };
            }
            // Enters a simple Python callee whose arguments are already in
            // place: `enter_frame` inlined for the common case (no depth
            // check, no frame-table growth, no continuation).
            macro_rules! push_frame {
                ($callee:expr, $cidx:expr, $new_base:expr, $ret_pc:expr) => {{
                    let depth = self.exec.depth + 1;
                    debug_assert_eq!($ret_pc, pc + CALL_LEN);
                    debug_assert_eq!(instr_len(op_of(bc[pc])), CALL_LEN);
                    if (depth as usize) < self.limits.recursion_limit as usize
                        && st.coro == Value::NONE
                        && let Some(lk) = link($ret_pc, st.ci, $new_base - base)
                        && let Some(callee_code) = codes.get($cidx as usize)
                    {
                        if !callee_code.code.freevars.is_empty() {
                            // The call cache proved `$callee` is this live
                            // function, and `MAKE_FUNCTION` gave it a
                            // closure tuple with one cell per free variable.
                            let closure = $callee.as_obj().map_or(Value::UNDEFINED, |f| {
                                self.heap.get_guarded(f, fn_slot::CLOSURE)
                            });
                            if let Some(c) = closure.as_obj() {
                                for (k, &r) in callee_code.code.freevars.iter().enumerate() {
                                    self.exec.stack[$new_base + r as usize] =
                                        self.heap.get_guarded(c, k as u32);
                                }
                            }
                        }
                        if let Some(h) = self.exec.stack.get_mut($new_base - HDR..$new_base) {
                            h[0] = st.func;
                            h[1] = lk;
                        }
                        self.exec.depth = depth;
                        st.ci = $cidx;
                        st.func = $callee;
                        st.coro = Value::NONE;
                        st.base = $new_base;
                        st.pc = 0;
                    } else {
                        sync!();
                        tri!(self.enter_frame(
                            st,
                            $callee,
                            $cidx,
                            $new_base,
                            pc,
                            $ret_pc,
                            Cont::None
                        ));
                    }
                }};
            }
            // One `FOR_RANGE` step for instruction word `$fw` at `pc` with
            // int counters (current, stop, step in `R[r..r+3]`): `false`
            // (nothing done) for any other instruction or counters.
            macro_rules! range_step {
                ($fw:expr) => {{
                    let fw: u32 = $fw;
                    let fop = op_of(fw);
                    let r = ((fw >> 8) & 0xff) as usize;
                    let mut stepped = false;
                    if (fop == op::FOR_RANGE || fop == op::FOR_RANGE_STAR)
                        && let Some([c, e, d]) = self.exec.stack.get_mut(base + r..base + r + 3)
                        && let (Some(cur), Some(stop), Some(step)) =
                            (c.as_int(), e.as_int(), d.as_int())
                    {
                        stepped = true;
                        if (step > 0 && cur < stop) || (step < 0 && cur > stop) {
                            acc = *c;
                            // Past the small-int range only beyond the stop.
                            *c = Value::int(cur + step).unwrap_or(*e);
                            pc += 2;
                            if fop == op::FOR_RANGE_STAR {
                                reg!(na!()) = acc;
                                pc += 1;
                            }
                        } else {
                            pc = bc.get(pc + 1).map_or(0, |&x| x as usize);
                        }
                    }
                    stepped
                }};
            }
            // After an operation left a request: run it (`st` says where to
            // go on).
            macro_rules! landed {
                ($r:expr) => {{
                    let r = $r;
                    landed!(@exit self.landing(st, r, pc, base, acc))
                }};
                (@exit $x:expr) => {{
                    match $x {
                        None => {
                            pc = st.pc;
                            base = st.base;
                            acc = st.acc;
                            continue 'frames;
                        }
                        Some(exit) => return exit,
                    }
                }};
            }
            // An operation's result: a value; or `UNDEFINED` with a
            // request, finished by `$cont`; or "needs Python code", handed
            // to the prelude twin `$twin` (name, arguments).
            macro_rules! op_result {
                ($e:expr, $len:expr, $cont:expr, $twin:expr) => {{
                    match $e {
                        Ok(v) if v != Value::UNDEFINED => {
                            acc = v;
                            pc += words!($len);
                        }
                        r => {
                            sync!();
                            let (name, args): (&str, &[Value]) = $twin;
                            landed!(@exit self.op_slow(st, r.is_err(), words!($len), $cont, name, args, false));
                        }
                    }
                }};
            }
            // An operation without a result (stores and deletions).
            macro_rules! op_unit {
                ($e:expr, $len:expr, $twin:expr) => {{
                    match $e {
                        Ok(()) if self.exec.request.is_none() => pc += words!($len),
                        r => {
                            sync!();
                            let (name, args): (&str, &[Value]) = $twin;
                            landed!(@exit self.op_slow(
                                st,
                                r.is_err(),
                                words!($len),
                                Cont::None,
                                name,
                                args,
                                true
                            ));
                        }
                    }
                }};
            }
            // A generator resumed or thrown into: its frame runs next, or
            // `$cont` finishes the instruction.
            macro_rules! resumed {
                ($r:expr, $ret:expr, $cont:expr) => {{
                    match $r {
                        Ok(Resumed::Frame) => {
                            pc = st.pc;
                            base = st.base;
                            acc = st.acc;
                            tick!();
                            continue 'frames;
                        }
                        Ok(Resumed::Fault) => {
                            pc = st.pc;
                            base = st.base;
                            acc = st.acc;
                            fail!(false);
                        }
                        Ok(Resumed::Out(o)) => {
                            let (at, ret) = (pc, $ret);
                            let r = match self.finish(base, $cont, o) {
                                Ok(n) => self.drive(st, n, at, ret, Vec::new()),
                                Err(e) => Err(e),
                            };
                            landed!(r);
                        }
                        Err(Raised) => fail!(false),
                    }
                }};
            }
            let smi = |i: usize| Value::int(i as i64).unwrap_or(Value::NONE);
            loop {
                w = bc[pc];
                let opcode = op_of(w);
                match opcode {
                    op::NOP => pc += 1,
                    op::LDAR => {
                        acc = rd!(wa!());
                        pc += 1;
                    }
                    op::STAR => {
                        reg!(wa!()) = acc;
                        pc += 1;
                    }
                    op::MOV => {
                        let v = rd!(wa!());
                        reg!(wb!()) = v;
                        pc += 1;
                    }
                    op::LDA_LOCAL => {
                        let r = wa!();
                        let v = reg!(r);
                        if v == Value::UNDEFINED {
                            sync!();
                            let e = self.unbound_local(st, r);
                            let _ = e;
                            fail!(false);
                        }
                        acc = v;
                        pc += 1;
                    }
                    op::LDA_SMI | op::LDA_SMI_ADD | op::LDA_SMI_SUB => {
                        let raw = i64::from(u16::try_from(wu1!()).unwrap_or(0).cast_signed());
                        acc = Value::int(raw).unwrap_or(Value::NONE);
                        pc += 1;
                        // `R[r] + imm` / `R[r] - imm` for a small int in the
                        // following `ADD r` / `SUB r`; anything else runs it.
                        if opcode != op::LDA_SMI
                            && let Some(x) = reg!(na!()).as_int()
                            && let Some(v) = Value::int(if opcode == op::LDA_SMI_ADD {
                                x + raw
                            } else {
                                x - raw
                            })
                        {
                            acc = v;
                            pc += 1;
                        }
                    }
                    op::LDA_CONST => {
                        acc = code.consts[wu1!()];
                        pc += 1;
                    }
                    op::LDA_NONE => {
                        acc = Value::NONE;
                        pc += 1;
                    }
                    op::LDA_TRUE => {
                        acc = Value::TRUE;
                        pc += 1;
                    }
                    op::LDA_FALSE => {
                        acc = Value::FALSE;
                        pc += 1;
                    }
                    op::LDA_GLOBAL | op::LDA_GLOBAL_STAR => {
                        let slot = icb + (wx!() & 0xffff);
                        // A deleted global's entry reads `UNDEFINED`.
                        let hit = match self.code.ics[slot] {
                            Ic::Global {
                                version,
                                entries,
                                idx,
                            } if version == self.code.gver => {
                                self.heap.get_guarded(entries, 2 * idx + 1)
                            }
                            Ic::Builtin { version, value }
                                if version == self.code.gver.wrapping_add(self.code.bver) =>
                            {
                                value
                            }
                            _ => Value::UNDEFINED,
                        };
                        acc = if hit == Value::UNDEFINED {
                            sync!();
                            tri!(self.load_global_slow(st, wu1!(), slot))
                        } else {
                            hit
                        };
                        pc += 2;
                        if opcode == op::LDA_GLOBAL_STAR {
                            reg!(na!()) = acc;
                            pc += 1;
                        }
                    }
                    op::STA_GLOBAL => {
                        let slot = icb + (wx!() & 0xffff);
                        // A deleted global's entry has an `UNDEFINED` key.
                        #[cfg(target_arch = "wasm32")]
                        {
                            if let Ic::Global {
                                version,
                                entries,
                                idx,
                            } = self.code.ics[slot]
                                && version == self.code.gver
                                && self.heap.set_guarded_live(entries, 2 * idx, acc)
                            {
                                pc += 2;
                                continue;
                            }
                            tri!(self.store_global_slow(code, wu1!(), slot, acc));
                            pc += 2;
                        }
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            let hit = match self.code.ics[slot] {
                                Ic::Global {
                                    version,
                                    entries,
                                    idx,
                                } if version == self.code.gver => {
                                    self.heap.set_guarded_live(entries, 2 * idx, acc)
                                }
                                _ => false,
                            };
                            if !hit {
                                let name = code.names[wu1!()];
                                let g = self.globals_of(code);
                                tri!(self.dict_set(g, name, acc));
                                if let Some(e) = tri!(self.dict_find_entry(g, name))
                                    && let Some(entries) = self.dict_entries(g)
                                {
                                    self.code.ics[slot] = Ic::Global {
                                        version: self.code.gver,
                                        entries,
                                        idx: e,
                                    };
                                }
                            }
                            pc += 2;
                        }
                    }
                    // A deref of anything but a cell (only bytecode the
                    // compiler never emits) raises in `dispatch_rare`.
                    op::LDA_DEREF if rd!(wa!()).is_obj_kind(ty::CELL as u8) => {
                        let r = wa!();
                        let c = reg!(r);
                        // A cell value's kind byte proves its one slot.
                        let v = match c.as_obj() {
                            Some(cr) => self.heap.get_guarded(cr, 0),
                            None => Value::UNDEFINED,
                        };
                        if v == Value::UNDEFINED {
                            sync!();
                            let _ = self.unbound_local(st, r);
                            fail!(false);
                        }
                        acc = v;
                        pc += 1;
                    }
                    op::STA_DEREF if rd!(wa!()).is_obj_kind(ty::CELL as u8) => {
                        if let Some(c) = rd!(wa!()).as_obj() {
                            self.set_slot_hot(c, 0, acc);
                        }
                        pc += 1;
                    }
                    op::MAKE_CELL => {
                        let r = wa!();
                        let c = tri!(self.new_cell(reg!(r)));
                        reg!(r) = c;
                        pc += 1;
                    }
                    op::ADD => {
                        let a = rd!(wa!());
                        if let (Some(x), Some(y)) = (a.as_int(), acc.as_int())
                            && let Some(v) = Value::int(x + y)
                        {
                            acc = v;
                        } else if let (Some(x), Some(y)) = (a.as_float(), acc.as_float()) {
                            acc = Value::float(x + y);
                        } else {
                            op_result!(
                                self.op_binop(BinOp::Add, a, acc, false),
                                2,
                                Cont::None,
                                (
                                    "_op_binop",
                                    &[a, acc, smi(BinOp::Add as usize), Value::FALSE]
                                )
                            );
                            continue;
                        }
                        pc += 1;
                    }
                    op::SUB => {
                        let a = rd!(wa!());
                        if let (Some(x), Some(y)) = (a.as_int(), acc.as_int())
                            && let Some(v) = Value::int(x - y)
                        {
                            acc = v;
                        } else if let (Some(x), Some(y)) = (a.as_float(), acc.as_float()) {
                            acc = Value::float(x - y);
                        } else {
                            op_result!(
                                self.op_binop(BinOp::Sub, a, acc, false),
                                2,
                                Cont::None,
                                (
                                    "_op_binop",
                                    &[a, acc, smi(BinOp::Sub as usize), Value::FALSE]
                                )
                            );
                            continue;
                        }
                        pc += 1;
                    }
                    op::MUL => {
                        let a = rd!(wa!());
                        if let (Some(x), Some(y)) = (a.as_int(), acc.as_int())
                            && let Some(v) = x.checked_mul(y).and_then(Value::int)
                        {
                            acc = v;
                        } else if let (Some(x), Some(y)) = (a.as_float(), acc.as_float()) {
                            acc = Value::float(x * y);
                        } else {
                            op_result!(
                                self.op_binop(BinOp::Mul, a, acc, false),
                                2,
                                Cont::None,
                                (
                                    "_op_binop",
                                    &[a, acc, smi(BinOp::Mul as usize), Value::FALSE]
                                )
                            );
                            continue;
                        }
                        pc += 1;
                    }
                    op::BINOP | op::INPLACE => {
                        let bop = BinOp::ALL.get(wa!()).copied().unwrap_or(BinOp::Add);
                        let a = rd!(wb!());
                        // Small-int `+ - * % //` without leaving the loop (a
                        // positive divisor floors as Euclid's division does).
                        if let (Some(x), Some(y)) = (a.as_int(), acc.as_int())
                            && let Some(v) = match bop {
                                BinOp::Add => x.checked_add(y),
                                BinOp::Sub => x.checked_sub(y),
                                BinOp::Mul => x.checked_mul(y),
                                BinOp::Mod if y > 0 => Some(x.rem_euclid(y)),
                                BinOp::FloorDiv if y > 0 => Some(x.div_euclid(y)),
                                _ => None,
                            }
                            .and_then(Value::int)
                        {
                            acc = v;
                            pc += 1;
                            continue;
                        }
                        let inplace = opcode == op::INPLACE;
                        op_result!(
                            self.op_binop(bop, a, acc, inplace),
                            3,
                            Cont::None,
                            (
                                "_op_binop",
                                &[a, acc, smi(bop as usize), Value::from_bool(inplace)]
                            )
                        );
                    }
                    op::NEG | op::POS | op::INVERT => {
                        op_result!(
                            self.op_unary(opcode, acc),
                            1,
                            Cont::None,
                            ("_op_unary", &[acc, smi(opcode as usize)])
                        );
                    }
                    op::NOT => {
                        if self.uflags(acc) & (f::BOOL | f::LEN) != 0
                            || acc == Value::NOT_IMPLEMENTED
                        {
                            sync!();
                            if let Err(Raised) = self.op_truth(acc, crate::cont::truth::NOT, 0) {
                                fail!(false);
                            }
                            landed!(self.land(st, pc, pc + 1, Cont::None));
                        }
                        acc = Value::from_bool(!self.truthy(acc));
                        pc += 1;
                    }
                    op::TEST_LT
                    | op::TEST_LE
                    | op::TEST_GT
                    | op::TEST_GE
                    | op::TEST_LT_JF
                    | op::TEST_LE_JF
                    | op::TEST_GT_JF
                    | op::TEST_GE_JF => {
                        let cmp = match opcode {
                            op::TEST_LT_JF => op::TEST_LT,
                            op::TEST_LE_JF => op::TEST_LE,
                            op::TEST_GT_JF => op::TEST_GT,
                            op::TEST_GE_JF => op::TEST_GE,
                            o => o,
                        };
                        let a = rd!(wa!());
                        if let (Some(x), Some(y)) = (a.as_int(), acc.as_int()) {
                            let b = match cmp {
                                op::TEST_LT => x < y,
                                op::TEST_LE => x <= y,
                                op::TEST_GT => x > y,
                                _ => x >= y,
                            };
                            acc = Value::from_bool(b);
                            pc += 1;
                            // The following `JUMP_IF_FALSE`, on a known bool.
                            if cmp != opcode {
                                pc = if b { pc + 1 } else { nj!() };
                            }
                        } else {
                            op_result!(
                                self.op_compare(cmp, a, acc),
                                2,
                                Cont::None,
                                ("_op_cmp", &[a, acc, smi(cmp as usize)])
                            );
                        }
                    }
                    op::TEST_EQ | op::TEST_NE => {
                        let a = rd!(wa!());
                        if let (Some(x), Some(y)) = (a.as_int(), acc.as_int()) {
                            acc = Value::from_bool((x == y) == (opcode == op::TEST_EQ));
                            pc += 1;
                        } else if Vm::is_str(a)
                            && Vm::is_str(acc)
                            && let Some(eq) = self.str_eq_short(a, acc)
                        {
                            // `str == str` without the comparison walk, unless
                            // it reads long texts (the walk charges those).
                            acc = Value::from_bool(eq == (opcode == op::TEST_EQ));
                            pc += 1;
                        } else {
                            let twin = if opcode == op::TEST_EQ {
                                "_op_eq"
                            } else {
                                "_op_ne"
                            };
                            op_result!(
                                self.op_compare(opcode, a, acc),
                                2,
                                Cont::None,
                                (twin, &[a, acc])
                            );
                        }
                    }
                    op::TEST_IN | op::TEST_NOT_IN | op::TEST_IS | op::TEST_IS_NOT => {
                        let a = rd!(wa!());
                        // Identity needs no operation.
                        if opcode == op::TEST_IS || opcode == op::TEST_IS_NOT {
                            acc = Value::from_bool((a == acc) == (opcode == op::TEST_IS));
                            pc += 1;
                            continue;
                        }
                        let twin = if opcode == op::TEST_NOT_IN {
                            "_op_not_contains"
                        } else {
                            "_op_contains"
                        };
                        op_result!(
                            self.op_compare(opcode, a, acc),
                            2,
                            Cont::None,
                            (twin, &[acc, a])
                        );
                    }
                    op::JUMP => pc = wj!(),
                    op::JUMP_LOOP => {
                        pc = wj!();
                        tick!();
                        // Most loops jump back to a `FOR_RANGE`: step it here.
                        if let Some(&fw) = bc.get(pc)
                            && range_step!(fw)
                        {
                            continue;
                        }
                    }
                    op::JUMP_IF_FALSE => {
                        if acc == Value::TRUE {
                            pc += 1;
                        } else if acc == Value::FALSE || acc == Value::NONE {
                            pc = wj!();
                        } else if let Some(i) = acc.as_int() {
                            if i != 0 {
                                pc += 1;
                            } else {
                                pc = wj!();
                            }
                        } else {
                            sync!();
                            match self.jump_truth(st, op::JUMP_IF_FALSE) {
                                Ok(Some(true)) => pc += 1,
                                Ok(Some(false)) => pc = wj!(),
                                Ok(None) => landed!(self.land(st, pc, pc + 1, Cont::None)),
                                Err(Raised) => fail!(false),
                            }
                        }
                    }
                    op::JUMP_IF_TRUE => {
                        if acc == Value::TRUE {
                            pc = wj!();
                        } else if acc == Value::FALSE || acc == Value::NONE {
                            pc += 1;
                        } else if let Some(i) = acc.as_int() {
                            if i != 0 {
                                pc = wj!();
                            } else {
                                pc += 1;
                            }
                        } else {
                            sync!();
                            match self.jump_truth(st, op::JUMP_IF_TRUE) {
                                Ok(Some(true)) => pc = wj!(),
                                Ok(Some(false)) => pc += 1,
                                Ok(None) => landed!(self.land(st, pc, pc + 1, Cont::None)),
                                Err(Raised) => fail!(false),
                            }
                        }
                    }
                    op::GET_ITER => {
                        op_result!(self.op_get_iter(acc), 1, Cont::None, ("_op_iter", &[acc]));
                    }
                    op::FOR_PREP => {
                        let r = wa!();
                        let n = wb!();
                        let arg = |k: usize| self.exec.stack[base + r + 1 + k.min(n - 1)].as_int();
                        let counters = match (arg(0), arg(1), arg(2)) {
                            (Some(a), _, _) if n == 1 => Some((0, a, 1)),
                            (Some(a), Some(b), _) if n == 2 => Some((a, b, 1)),
                            (Some(a), Some(b), Some(c)) if c != 0 => Some((a, b, c)),
                            _ => None,
                        };
                        let is_range = reg!(r) == self.code.types[T::range as usize];
                        if is_range
                            && let Some((a, b, c)) = counters
                            && let (Some(a), Some(b), Some(c)) =
                                (Value::int(a), Value::int(b), Value::int(c))
                        {
                            reg!(r) = a;
                            reg!(r + 1) = b;
                            reg!(r + 2) = c;
                            pc = wx!();
                            // A safepoint, as the call it replaces.
                            tick!();
                        } else {
                            pc += 2;
                        }
                    }
                    op::FOR_ITER | op::FOR_ITER_STAR | op::FOR_RANGE | op::FOR_RANGE_STAR => {
                        // The next item, and the following `STAR` if fused.
                        macro_rules! next_item {
                            () => {{
                                pc += 2;
                                if opcode == op::FOR_ITER_STAR || opcode == op::FOR_RANGE_STAR {
                                    reg!(na!()) = acc;
                                    pc += 1;
                                }
                            }};
                        }
                        if opcode >= op::FOR_RANGE && range_step!(w) {
                            continue;
                        }
                        let r = wa!();
                        let it = reg!(r);
                        // A range iterator steps with one validated access.
                        let range_next = if it.is_obj_kind(ty::ITER as u8)
                            && let Some(o) = it.as_obj()
                            && let Ok([kind, cur, left, step, ..]) = self.heap.raw_words_mut(o)
                            && *kind == crate::ops::it::RANGE
                        {
                            if *left != 0 {
                                let c = cur.cast_signed();
                                // Wraps only past the last item, never read.
                                *cur = cur.wrapping_add(*step);
                                *left -= 1;
                                Some(Some(c))
                            } else {
                                Some(None)
                            }
                        } else {
                            None
                        };
                        if let Some(next) = range_next {
                            if let Some(c) = next {
                                acc = match Value::int(c) {
                                    Some(v) => v,
                                    None => tri!(self.new_int(c)),
                                };
                                next_item!();
                            } else {
                                pc = wx!();
                            }
                        } else if Vm::is_native_iter(it) {
                            match tri!(self.iter_next(it)) {
                                Some(v) => {
                                    acc = v;
                                    next_item!();
                                }
                                None => pc = wx!(),
                            }
                        } else {
                            let exit = u32::try_from(wx!()).unwrap_or(0);
                            let cont = Cont::ForIter(exit);
                            sync!();
                            if it.is_obj_kind(ty::GEN as u8)
                                && tri!(self.gen_enter_fast(st, it, cont, pc, pc + 2))
                            {
                                pc = st.pc;
                                base = st.base;
                                acc = Value::NONE;
                                tick!();
                                continue 'frames;
                            }
                            if it.is_obj_kind(ty::GEN as u8) {
                                resumed!(
                                    self.gen_resume(st, it, Value::NONE, cont, pc, pc + 2),
                                    pc + 2,
                                    cont
                                );
                            }
                            let r = if it.is_obj_kind(ty::CALLITER as u8) {
                                self.calliter_next(it, exit)
                            } else {
                                self.op_user_next(it, cont)
                            };
                            if let Err(Raised) = r {
                                fail!(false);
                            }
                            if self.exec.request.is_none() {
                                pc = exit as usize;
                                continue;
                            }
                            landed!(self.land(st, pc, pc + 2, Cont::None));
                        }
                    }
                    op::BUILD_LIST | op::BUILD_TUPLE | op::BUILD_SET => {
                        let r = base + wa!();
                        let n = wu2!();
                        // Short displays copy their items on the stack.
                        let mut small = [Value::NONE; 16];
                        let heap_items;
                        let items: &[Value] = if let Some(s) = small.get_mut(..n) {
                            s.copy_from_slice(&self.exec.stack[r..r + n]);
                            s
                        } else {
                            heap_items = self.exec.stack[r..r + n].to_vec();
                            &heap_items
                        };
                        match opcode {
                            op::BUILD_LIST => acc = tri!(self.new_list(items)),
                            op::BUILD_TUPLE => acc = tri!(self.alloc_tuple_hot(items)),
                            _ => {
                                let r = self.set_from(items);
                                if r.is_err() && self.exec.slow {
                                    let l = tri!(self.new_list(items));
                                    op_result!(r, 4, Cont::None, ("_op_build_set", &[l]));
                                    continue;
                                }
                                acc = tri!(r);
                            }
                        }
                        pc += 1;
                    }
                    op::BUILD_DICT => {
                        let r = base + wa!();
                        let n = wu2!();
                        let d = tri!(if n == 0 {
                            self.new_dict_hot()
                        } else {
                            self.new_dict_for(n)
                        });
                        let mut res = Ok(d);
                        for k in 0..n {
                            let (key, v) =
                                (self.exec.stack[r + 2 * k], self.exec.stack[r + 2 * k + 1]);
                            if let Err(e) = self.dict_set(d, key, v) {
                                res = Err(e);
                                break;
                            }
                        }
                        if res.is_err() && self.exec.slow {
                            let items: Vec<Value> = self.exec.stack[r..r + 2 * n].to_vec();
                            let l = tri!(self.new_list(&items));
                            op_result!(res, 4, Cont::None, ("_op_build_dict", &[l]));
                            continue;
                        }
                        acc = tri!(res);
                        pc += 1;
                    }
                    op::BUILD_STRING => {
                        let r = base + wa!();
                        let n = wu2!();
                        let bytes = self.exec.stack[r..r + n].iter().fold(0usize, |len, &v| {
                            len.saturating_add(self.str_bytes_hot(v).len())
                        });
                        acc = tri!(self.build_str(bytes, |vm, buf| {
                            for k in 0..n {
                                vm.sbuf_push(buf, vm.exec.stack[r + k]);
                            }
                            Ok(())
                        }));
                        pc += 1;
                    }
                    op::LIST_APPEND => {
                        let l = rd!(wa!());
                        tri!(self.list_push(l, acc));
                        pc += 1;
                    }
                    op::DICT_INSERT => {
                        let d = rd!(wa!());
                        let k = rd!(wb!());
                        op_unit!(
                            self.dict_set_top(d, k, acc),
                            3,
                            ("_op_setitem", &[d, k, acc])
                        );
                    }
                    op::UNPACK_SEQ => {
                        let r = base + wa!();
                        let n = wu2!();
                        match self.unpack(acc, n) {
                            Ok(items) => {
                                self.exec.stack[r..r + n].copy_from_slice(&items);
                                pc += 1;
                            }
                            Err(e) => {
                                let cont = Cont::Unpack {
                                    r: u8::try_from(wa!()).unwrap_or(0),
                                    n: u16::try_from(n).unwrap_or(0),
                                };
                                op_result!(
                                    Err::<Value, Raised>(e),
                                    4,
                                    cont,
                                    ("_op_unpack", &[acc, smi(n)])
                                );
                            }
                        }
                    }
                    op::FORMAT => {
                        let conv = u8::try_from(wa!()).unwrap_or(u8::MAX);
                        #[cfg(target_arch = "wasm32")]
                        {
                            let r = self.format_op(acc, conv);
                            op_result!(
                                r,
                                2,
                                Cont::None,
                                ("_op_fmt", &[acc, smi(conv as usize), Value::UNDEFINED])
                            );
                        }
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            let r = self.convert(acc, conv).and_then(|v| {
                                if Vm::is_str(v) {
                                    Ok(v)
                                } else if let Some(i) = v.as_int() {
                                    self.int_str(i)
                                } else {
                                    let s = self.format(v, FormatSpec::Text(""))?;
                                    self.new_str(&s)
                                }
                            });
                            let empty = if r.is_err() && self.exec.slow {
                                if let Ok(v) = self.intern_hot("") {
                                    v
                                } else {
                                    self.exec.slow = false;
                                    fail!(false);
                                }
                            } else {
                                Value::UNDEFINED
                            };
                            op_result!(
                                r,
                                2,
                                Cont::None,
                                ("_op_fmt", &[acc, smi(conv as usize), empty])
                            );
                        }
                    }
                    op::GET_ATTR => {
                        let slot = icb + (wx!() & 0xffff);
                        if let Ic::Attr {
                            version,
                            shape,
                            idx,
                        } = self.code.ics[slot]
                            && let Some(v) = self.attr_ic_get(acc, version, shape, idx)
                        {
                            acc = v;
                            pc += 2;
                            continue;
                        }
                        let name = code.names[wu1!()];
                        let obj = acc;
                        let r = self.getattr(obj, name);
                        if let Ok(v) = r
                            && v != Value::UNDEFINED
                            && obj.is_obj_kind(ty::INST as u8)
                        {
                            self.attr_ic_fill(obj, name, slot);
                        }
                        op_result!(r, 5, Cont::None, ("_unreachable", &[]));
                    }
                    op::SET_ATTR => {
                        let o = rd!(wa!());
                        let slot = icb + (wx!() & 0xffff);
                        if let Ic::SetAttr {
                            version,
                            shape,
                            to,
                            idx,
                        } = self.code.ics[slot]
                            && self.attr_ic_set(o, version, shape, to, idx, acc)
                        {
                            pc += 2;
                            continue;
                        }
                        let name = code.names[wu2!()];
                        if o.is_obj_kind(ty::INST as u8) {
                            match self.inst_setattr(o, name, acc) {
                                Ok(Some((s0, s1, k))) => {
                                    let c = self.vslot_hot(o, inst::CLASS);
                                    if let Some(cr) = c.as_obj() {
                                        self.code.ics[slot] = Ic::SetAttr {
                                            version: self.raw_hot(cr, cls::VERSION),
                                            shape: s0,
                                            to: s1,
                                            idx: k,
                                        };
                                    }
                                    pc += 2;
                                }
                                r => op_unit!(r.map(|_| ()), 6, ("_unreachable", &[])),
                            }
                        } else {
                            let set = if Vm::writes_shared(code) {
                                self.setattr(o, name, acc)
                            } else {
                                self.guest_setattr(o, name, acc)
                            };
                            op_unit!(set, 6, ("_unreachable", &[]));
                        }
                    }
                    op::LOAD_METHOD => {
                        let r = base + wa!();
                        let slot = icb + (wx!() & 0xffff);
                        if let Ic::UMethod {
                            version,
                            shape,
                            func,
                        } = self.code.ics[slot]
                            && self.method_ic_ok(acc, version, shape)
                        {
                            self.exec.stack[r] = func;
                            self.exec.stack[r + 2] = acc;
                            pc += 2;
                            continue;
                        }
                        if self.user_class(acc).is_some() {
                            let name = code.names[wu2!()];
                            if let Some(func) = self.plain_method(acc, name, slot) {
                                self.exec.stack[r] = func;
                                self.exec.stack[r + 2] = acc;
                                pc += 2;
                                continue;
                            }
                            self.exec.stack[r + 2] = Value::UNDEFINED;
                            match self.getattr(acc, name) {
                                Ok(v) if v != Value::UNDEFINED => {
                                    self.exec.stack[r] = v;
                                    pc += 2;
                                }
                                Ok(_) => {
                                    sync!();
                                    let cont = Cont::StoreReg(u8::try_from(wa!()).unwrap_or(0));
                                    landed!(self.land(st, pc, pc + 2, cont));
                                }
                                Err(Raised) => fail!(false),
                            }
                            continue;
                        }
                        let tid = self.type_of(acc) as u8;
                        if let Ic::Method { tid: t, value } = self.code.ics[slot]
                            && t == tid
                        {
                            self.exec.stack[r] = value;
                            self.exec.stack[r + 2] = acc;
                        } else {
                            let name = code.names[wu2!()];
                            let owner = self.method_owner(acc);
                            let found = if self.type_of(acc) == T::type_ {
                                None
                            } else {
                                builtins::find_method(owner, self.str_ref_hot(name))
                            };
                            if let Some(f) = found {
                                let value = Value::native(f);
                                self.code.ics[slot] = Ic::Method { tid, value };
                                self.exec.stack[r] = value;
                                self.exec.stack[r + 2] = acc;
                            } else {
                                self.exec.stack[r + 2] = Value::UNDEFINED;
                                let v = tri!(self.getattr(acc, name));
                                if v == Value::UNDEFINED {
                                    sync!();
                                    let cont = Cont::StoreReg(u8::try_from(wa!()).unwrap_or(0));
                                    landed!(self.land(st, pc, pc + 2, cont));
                                }
                                self.exec.stack[r] = v;
                            }
                        }
                        pc += 2;
                    }
                    op::GET_ITEM => {
                        let o = rd!(wa!());
                        if o.is_obj_kind(ty::LIST as u8)
                            && let Some(i) = acc.as_int()
                            && let Ok(k) = u64::try_from(i)
                            && let Some((buf, n)) = self.list_parts_hot(o)
                            && k < n
                        {
                            acc = self.slot_hot(buf, u32::try_from(k).unwrap_or(u32::MAX));
                        } else {
                            op_result!(
                                self.op_getitem(o, acc),
                                2,
                                Cont::None,
                                ("_op_getitem", &[o, acc])
                            );
                            continue;
                        }
                        pc += 1;
                    }
                    op::SET_ITEM => {
                        let o = rd!(wa!());
                        let k = rd!(wb!());
                        op_unit!(self.op_setitem(o, k, acc), 3, ("_op_setitem", &[o, k, acc]));
                    }
                    op::CALL => {
                        let f = wa!();
                        let argc = wb!();
                        let slot = icb + (wx!() & 0xffff);
                        let callee = reg!(f);
                        let ret_pc = pc + 2;
                        if let Ic::Call { func, code: cidx } = self.code.ics[slot]
                            && func == callee
                            && let Some(callee_code) = codes.get(cidx as usize)
                        {
                            // Fast path: a known Python function with simple
                            // parameters and the right argument count. The
                            // arguments in `R[f+2..]` become its first
                            // registers; `R[f]` and `R[f+1]` its header.
                            let new_base = base + f + HDR;
                            let nregs = callee_code.code.nregs as usize;
                            if self.exec.stack.len() < new_base + nregs + 1 {
                                tri!(self.ensure_stack(new_base + nregs + 1));
                            }
                            for v in &mut self.exec.stack[new_base + argc..new_base + nregs] {
                                *v = Value::UNDEFINED;
                            }
                            push_frame!(callee, cidx, new_base, ret_pc);
                            pc = 0;
                            base = new_base;
                            tick!();
                            goto_frame!();
                        }
                        sync!();
                        // `cls(...)` through `Ic::New`: the instance, then `__init__`.
                        if callee.is_obj_kind(ty::CLASS as u8)
                            && tri!(self.call_new(
                                st,
                                callee,
                                base + f + HDR,
                                argc,
                                slot,
                                pc,
                                ret_pc
                            ))
                        {
                            pc = 0;
                            base = st.base;
                            tick!();
                            continue 'frames;
                        }
                        match tri!(self.call_value(
                            st,
                            callee,
                            base + f + HDR,
                            argc,
                            Value::NONE,
                            pc,
                            ret_pc,
                            Some(slot),
                            Cont::None
                        )) {
                            Some(v) if v != Value::UNDEFINED => {
                                acc = v;
                                pc = ret_pc;
                                tick!();
                            }
                            Some(_) => landed!(self.land(st, pc, ret_pc, Cont::None)),
                            None => {
                                pc = 0;
                                base = st.base;
                                tick!();
                                continue 'frames;
                            }
                        }
                    }
                    op::CALL_METHOD | op::CALL_KW | op::CALL_METHOD_KW => {
                        let f = wa!();
                        let argc = wb!();
                        let k = wx!() & 0xffff;
                        let ret_pc = pc + 2;
                        let kwnames = if opcode == op::CALL_METHOD {
                            Value::NONE
                        } else {
                            code.consts[k]
                        };
                        let nkw = if kwnames == Value::NONE {
                            0
                        } else {
                            self.tuple_len(kwnames)
                        };
                        let callee = reg!(f);
                        // Arguments from `R[f+2]` (`R[f+1]` is kept for the
                        // callee's link); a method's `self`, or `UNDEFINED`
                        // for a plain function, is `R[f+2]`.
                        let (args, npos) = if opcode == op::CALL_KW {
                            (base + f + HDR, argc - nkw)
                        } else if reg!(f + 2) == Value::UNDEFINED {
                            (base + f + 3, argc - nkw)
                        } else {
                            (base + f + 2, argc - nkw + 1)
                        };
                        if opcode == op::CALL_METHOD
                            && let Ic::Call { func, code: cidx } = self.code.ics[icb + k]
                            && func == callee
                            && let Some(callee_code) = codes.get(cidx as usize)
                            && callee_code.code.params.argcount as usize == npos
                        {
                            // Fast path: a method call to a known Python
                            // function with simple parameters, its arguments
                            // (`self` first) in place.
                            let new_base = args;
                            let nregs = callee_code.code.nregs as usize;
                            if self.exec.stack.len() < new_base + nregs + 1 {
                                tri!(self.ensure_stack(new_base + nregs + 1));
                            }
                            for v in &mut self.exec.stack[new_base + npos..new_base + nregs] {
                                *v = Value::UNDEFINED;
                            }
                            push_frame!(callee, cidx, new_base, ret_pc);
                            pc = 0;
                            base = new_base;
                            tick!();
                            goto_frame!();
                        }
                        if nkw == 0
                            && let Some(idx) = callee.as_native()
                        {
                            let top = base + code.code.nregs as usize;
                            if self.exec.stack.len() < top + 64 {
                                tri!(self.ensure_stack(top + 64));
                            }
                            self.exec.frame_base = base;
                            self.exec.direct_call = true;
                            acc = tri!(self.call_native(
                                idx,
                                u32::try_from(args).unwrap_or(0),
                                u32::try_from(npos).unwrap_or(0),
                                Value::NONE,
                                u32::try_from(top).unwrap_or(0),
                            ));
                            if acc == Value::UNDEFINED {
                                sync!();
                                landed!(self.land(st, pc, ret_pc, Cont::None));
                            }
                            pc = ret_pc;
                            tick!();
                            continue;
                        }
                        let ic = if opcode == op::CALL_METHOD {
                            Some(icb + k)
                        } else {
                            None
                        };
                        sync!();
                        match tri!(self.call_value(
                            st,
                            callee,
                            args,
                            npos,
                            kwnames,
                            pc,
                            ret_pc,
                            ic,
                            Cont::None
                        )) {
                            Some(v) if v != Value::UNDEFINED => {
                                acc = v;
                                pc = ret_pc;
                                tick!();
                            }
                            Some(_) => landed!(self.land(st, pc, ret_pc, Cont::None)),
                            None => {
                                pc = 0;
                                base = st.base;
                                tick!();
                                continue 'frames;
                            }
                        }
                    }
                    op::MAKE_FUNCTION => {
                        let child = u32::try_from(wu1!()).unwrap_or(0);
                        let flags = u8::try_from(wc!()).unwrap_or(u8::MAX);
                        let r = base + (wx!() & 0xff);
                        acc = tri!(self.make_function(st, child, flags, r));
                        pc += 2;
                    }
                    // A plain return to a Python caller; everything else
                    // (generators, coroutines, continuations, the bottom
                    // frame) is in `dispatch_rare`.
                    op::RETURN
                        if st.coro == Value::NONE
                            && let Some(&[func, lk]) =
                                self.exec.stack.get(base.wrapping_sub(HDR)..base)
                            && let (ret_pc, ci, off) = unlink(lk)
                            && off != 0
                            && (ci as usize) < codes.len() =>
                    {
                        st.ci = ci;
                        st.func = func;
                        base -= off;
                        pc = ret_pc;
                        self.exec.depth -= 1;
                        goto_frame!();
                    }
                    _ => {
                        sync!();
                        let r = self.dispatch_rare(st, opcode, code);
                        pc = st.pc;
                        base = st.base;
                        acc = st.acc;
                        match r {
                            Ok(Rare::Next) => {}
                            Ok(Rare::Frames) => continue 'frames,
                            Ok(Rare::Load) => {
                                // Without the loop's copy of the table, it
                                // changes in place.
                                drop(core::mem::take(&mut codes));
                                tri!(self.load_frame_code(st.ci, pc));
                                codes = self.code.codes.clone();
                                continue 'frames;
                            }
                            Ok(Rare::Exit(f)) => return Ok(f),
                            Err(f) => return Err(f),
                        }
                    }
                }
            }
        }
    }

    /// Slow path of `op::STA_GLOBAL` on IC miss, kept out of [`Self::dispatch`]
    /// on wasm32 so Cranelift keeps the linear-memory base in a register.
    #[cfg(target_arch = "wasm32")]
    #[inline(never)]
    fn store_global_slow(
        &mut self,
        code: &CodeObj,
        name_idx: usize,
        slot: usize,
        acc: Value,
    ) -> Result<(), Raised> {
        let name = code.names[name_idx];
        let g = self.globals_of(code);
        self.dict_set(g, name, acc)?;
        if let Some(e) = self.dict_find_entry(g, name)?
            && let Some(entries) = self.dict_entries(g)
        {
            self.code.ics[slot] = Ic::Global {
                version: self.code.gver,
                entries,
                idx: e,
            };
        }
        Ok(())
    }

    /// Body of `op::FORMAT`, kept out of [`Self::dispatch`] on wasm32 so its
    /// temporary `String` does not push the dispatch frame over Cranelift's
    /// register-pressure threshold.
    #[cfg(target_arch = "wasm32")]
    #[inline(never)]
    fn format_op(&mut self, acc: Value, conv: u8) -> Result<Value, Raised> {
        let v = self.convert(acc, conv)?;
        if Vm::is_str(v) {
            Ok(v)
        } else if let Some(i) = v.as_int() {
            self.int_str(i)
        } else {
            let s = self.format(v, FormatSpec::Text(""))?;
            self.new_str(&s)
        }
    }

    /// The rarely executed opcodes, kept out of [`Self::dispatch`] so its
    /// hot arms keep their registers. Runs one instruction at `st.pc`.
    /// The dispatch loop's copy of the code table keeps `code` alive.
    #[inline(never)]
    fn dispatch_rare(&mut self, st: &mut State, opcode: u8, code: &CodeObj) -> Result<Rare, Fault> {
        let mut pc = st.pc;
        let mut base = st.base;
        let mut acc = st.acc;

        macro_rules! fail {
            ($reraise:expr) => {{
                st.pc = pc;
                st.base = base;
                st.acc = acc;
                return Err(Fault { reraise: $reraise });
            }};
        }
        macro_rules! tri {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(Raised) => fail!(false),
                }
            };
        }
        let bc: &[u32] = &code.code.bytecode;
        // Operand `k` of the instruction at `pc`, in format order.
        macro_rules! opd {
            ($k:expr) => {
                operand(bc, pc, $k)
            };
        }
        macro_rules! ilen {
            () => {
                instr_len(op_of(bc[pc]))
            };
        }
        macro_rules! reg {
            ($r:expr) => {
                self.exec.stack[base + $r]
            };
        }
        // Writes the loop registers back, for helpers that inspect `st`.
        macro_rules! sync {
            () => {
                st.pc = pc;
                st.base = base;
                st.acc = acc;
            };
        }
        macro_rules! tick {
            () => {
                self.limits.ticks -= 1;
                if self.limits.ticks <= 0 {
                    sync!();
                    if let Some(r) = self.safepoint(st) {
                        return Ok(Rare::Exit(Flow::Park(r)));
                    }
                }
            };
        }
        // After an operation left a request: run it (`st` says where to
        // go on).
        macro_rules! landed {
            ($r:expr) => {{
                let r = $r;
                landed!(@exit self.landing(st, r, pc, base, acc))
            }};
            (@exit $x:expr) => {{
                match $x {
                    None => {
                        pc = st.pc;
                        base = st.base;
                        acc = st.acc;
                        {
                            sync!();
                            return Ok(Rare::Frames);
                        }
                    }
                    Some(exit) => return exit.map(Rare::Exit),
                }
            }};
        }
        // An operation's result: a value; or `UNDEFINED` with a
        // request, finished by `$cont`; or "needs Python code", handed
        // to the prelude twin `$twin` (name, arguments).
        macro_rules! op_result {
            ($e:expr, $len:expr, $cont:expr, $twin:expr) => {{
                match $e {
                    Ok(v) if v != Value::UNDEFINED => {
                        acc = v;
                        pc += words!($len);
                    }
                    r => {
                        sync!();
                        let (name, args): (&str, &[Value]) = $twin;
                        landed!(@exit self.op_slow(st, r.is_err(), words!($len), $cont, name, args, false));
                    }
                }
            }};
        }
        // An operation without a result (stores and deletions).
        macro_rules! op_unit {
            ($e:expr, $len:expr, $twin:expr) => {{
                match $e {
                    Ok(()) if self.exec.request.is_none() => pc += words!($len),
                    r => {
                        sync!();
                        let (name, args): (&str, &[Value]) = $twin;
                        landed!(@exit self.op_slow(st, r.is_err(), words!($len), Cont::None, name, args, true));
                    }
                }
            }};
        }
        // A generator resumed or thrown into: its frame runs next, or
        // `$cont` finishes the instruction.
        macro_rules! resumed {
            ($r:expr, $ret:expr, $cont:expr) => {{
                match $r {
                    Ok(Resumed::Frame) => {
                        pc = st.pc;
                        base = st.base;
                        acc = st.acc;
                        tick!();
                        {
                            sync!();
                            return Ok(Rare::Frames);
                        }
                    }
                    Ok(Resumed::Fault) => {
                        pc = st.pc;
                        base = st.base;
                        acc = st.acc;
                        fail!(false);
                    }
                    Ok(Resumed::Out(o)) => {
                        let (at, ret) = (pc, $ret);
                        let r = match self.finish(base, $cont, o) {
                            Ok(n) => self.drive(st, n, at, ret, Vec::new()),
                            Err(e) => Err(e),
                        };
                        landed!(r);
                    }
                    Err(Raised) => fail!(false),
                }
            }};
        }
        let smi = |i: usize| Value::int(i as i64).unwrap_or(Value::NONE);
        match opcode {
            op::RETURN => {
                let mut stop = false;
                let coro = st.coro;
                if st.coro != Value::NONE {
                    if Vm::is_gen(st.coro) {
                        self.gen_done(st.coro);
                        stop = true;
                    } else {
                        self.coro_finished(st.coro);
                    }
                }
                if self.exec.depth == 0 {
                    st.pc = pc;
                    st.acc = acc;
                    return Ok(Rare::Exit(Flow::Return(acc)));
                }
                let Some(fr) = self.pop_frame(st) else {
                    fail!(false);
                };
                base = st.base;
                if fr.cont == 0 && !stop {
                    pc = fr.ret_pc as usize;
                    {
                        sync!();
                        return Ok(Rare::Frames);
                    }
                }
                let fc = self.take_frame_cont(fr);
                if let Cont::Init(inst) = fc
                    && !stop
                    && acc == Value::NONE
                {
                    acc = inst;
                    pc = fr.ret_pc as usize;
                    tick!();
                    sync!();
                    return Ok(Rare::Frames);
                }
                if matches!(fc, Cont::CoroSend) {
                    self.coro_left(coro);
                }
                pc = fr.call_pc as usize;
                sync!();
                let out = if stop {
                    Outcome::Stop(acc)
                } else {
                    Outcome::Value(acc)
                };
                let (cp, rp) = (fr.call_pc as usize, fr.ret_pc as usize);
                let r = self
                    .finish(base, fc, out)
                    .and_then(|n| self.drive(st, n, cp, rp, Vec::new()));
                landed!(r);
            }
            op::DEL_GLOBAL => {
                let name = code.names[opd!(0)];
                let g = self.globals_of(code);
                if tri!(self.dict_del(g, name)).is_none() {
                    let s = String::from(self.str_ref_hot(name));
                    let e = self.err(T::NameError, &format!("name '{s}' is not defined"));
                    let _ = e;
                    fail!(false);
                }
                pc += ilen!();
            }
            op::DEL_DEREF => {
                let r = opd!(0);
                let cell = reg!(r);
                let Some(c) = cell.as_obj().filter(|_| cell.is_obj_kind(ty::CELL as u8)) else {
                    sync!();
                    let _ = self.not_a_cell();
                    fail!(false);
                };
                if self.slot_hot(c, 0) == Value::UNDEFINED {
                    sync!();
                    let _ = self.unbound_local(st, r);
                    fail!(false);
                }
                self.set_slot_hot(c, 0, Value::UNDEFINED);
                pc += ilen!();
            }
            op::DEL_LOCAL => {
                let r = opd!(0);
                if reg!(r) == Value::UNDEFINED {
                    sync!();
                    let _ = self.unbound_local(st, r);
                    fail!(false);
                }
                reg!(r) = Value::UNDEFINED;
                pc += ilen!();
            }
            op::BUILD_SLICE => {
                let r = base + opd!(0);
                let parts = [
                    self.exec.stack[r],
                    self.exec.stack[r + 1],
                    self.exec.stack[r + 2],
                ];
                let s = tri!({
                    let res = self.heap.alloc_init(ty::SLICE, 0, &parts, &[]);
                    self.hx_hot(res)
                });
                acc = Value::from_ref(s, ty::SLICE as u8);
                pc += ilen!();
            }
            op::LIST_EXTEND | op::SET_UPDATE => {
                let target = reg!(opd!(0));
                let in_call = opcode == op::LIST_EXTEND && opd!(1) == 1;
                self.exec.consumed.clear();
                let collected = if opcode == op::SET_UPDATE {
                    self.set_update(target, acc)
                        .map(|()| NativeValues::default())
                } else {
                    self.extend_items(target, acc)
                };
                if collected.is_ok() && self.exec.request.is_some() {
                    // A long `{*x}` or `[*xs]` goes on in steps
                    // (`nstep::op::BULK`, `SEQ_BUILD`).
                    self.exec.consumed.clear();
                    landed!(@exit self.op_slow(st, false, words!(0), Cont::None, "", &[], true));
                }
                if collected.is_err() && self.exec.slow {
                    let twin = if opcode == op::SET_UPDATE {
                        "_op_set_update"
                    } else {
                        "_op_list_extend"
                    };
                    let r = collected.map(|_| ());
                    let src = tri!(self.unconsume(acc));
                    self.exec.consumed.clear();
                    op_unit!(r, 0, (twin, &[target, src, Value::from_bool(in_call)]));
                    {
                        sync!();
                        return Ok(Rare::Next);
                    }
                }
                let Ok(items) = collected else {
                    // `{*x}` keeps the plain "not iterable" message.
                    if opcode == op::LIST_EXTEND && self.exc_type(self.exec.exc) == T::TypeError {
                        let what = if in_call {
                            let f = reg!(opd!(0).saturating_sub(1));
                            format!("{} argument", self.callee_name(f))
                        } else {
                            String::from("Value")
                        };
                        let msg = format!(
                            "{what} after * must be an iterable, not {}",
                            self.type_name(acc)
                        );
                        let _ = self.err(T::TypeError, &msg);
                    }
                    fail!(false);
                };
                tri!(self.list_extend_values(target, &items));
                pc += ilen!();
            }
            op::SET_ADD => {
                let s = reg!(opd!(0));
                op_unit!(self.set_add(s, acc), 2, ("_op_set_add", &[s, acc]));
            }
            op::DICT_UPDATE => {
                let dr = base + opd!(0);
                let mode = u8::try_from(opd!(1)).unwrap_or(u8::MAX);
                let key = reg!(opd!(2));
                let d = self.exec.stack[dr];
                if mode != 2 && !acc.is_obj_kind(ty::DICT as u8) {
                    // Any other mapping (`keys()` and `__getitem__`) runs
                    // through the twin, as in CPython.
                    let f = if mode == 1 {
                        self.callee_name(self.exec.stack[dr.saturating_sub(2)])
                    } else {
                        String::new()
                    };
                    let f = tri!(self.new_str(&f));
                    let r = Err(self.need_py());
                    op_unit!(
                        r,
                        3,
                        ("_op_dict_update", &[d, acc, Value::from_bool(mode == 1), f])
                    );
                    {
                        sync!();
                        return Ok(Rare::Next);
                    }
                }
                sync!();
                let r = self.dict_update_op(st, d, mode, key, acc, dr.saturating_sub(2));
                if r.is_ok() && self.exec.request.is_some() {
                    // A long `{**m}` goes on in steps (`nstep::op::BULK`).
                    landed!(@exit self.op_slow(st, false, words!(3), Cont::None, "", &[], true));
                }
                tri!(r);
                pc += ilen!();
            }
            op::LIST_TO_TUPLE => {
                acc = tri!(self.list_to_tuple(acc));
                if self.exec.request.is_some() {
                    // A long list goes on in steps (`nstep::op::SEQ_BUILD`).
                    landed!(@exit self.op_slow(st, false, words!(0), Cont::None, "", &[], true));
                }
                pc += ilen!();
            }
            op::UNPACK_EX => {
                let r = base + opd!(0);
                let before = opd!(1);
                let after = opd!(2);
                if tri!(self.unpack_ex_slots(acc, r, before, after)) {
                    pc += ilen!();
                } else {
                    let items = {
                        let c = self.collect(acc);
                        if c.is_err() && self.exec.slow {
                            let cont = Cont::Unpack {
                                r: u8::try_from(opd!(0)).unwrap_or(0),
                                n: u16::try_from(before + after + 1).unwrap_or(0),
                            };
                            op_result!(
                                c.map(|_| Value::NONE),
                                4,
                                cont,
                                ("_op_unpack_ex", &[acc, smi(before), smi(after)])
                            );
                            {
                                sync!();
                                return Ok(Rare::Next);
                            }
                        }
                        if let Ok(i) = c {
                            i
                        } else {
                            if self.exc_type(self.exec.exc) == T::TypeError {
                                let msg = format!(
                                    "cannot unpack non-iterable {} object",
                                    self.type_name(acc)
                                );
                                let _ = self.err(T::TypeError, &msg);
                            }
                            fail!(false);
                        }
                    };
                    if items.len() < before + after {
                        let msg = format!(
                            "not enough values to unpack (expected at least {}, got {})",
                            before + after,
                            items.len()
                        );
                        let _ = self.err(T::ValueError, &msg);
                        fail!(false);
                    }
                    let mid = tri!(self.new_list(&items[before..items.len() - after]));
                    self.exec.stack[r..r + before].copy_from_slice(&items[..before]);
                    self.exec.stack[r + before] = mid;
                    self.exec.stack[r + before + 1..r + before + 1 + after]
                        .copy_from_slice(&items[items.len() - after..]);
                    pc += ilen!();
                }
            }
            op::FORMAT_SPEC => {
                let v = reg!(opd!(0));
                let conv = u8::try_from(opd!(1)).unwrap_or(u8::MAX);
                let spec_v = acc;
                let r = self
                    .convert(v, conv)
                    .and_then(|v| self.format_str(v, FormatSpec::Value(spec_v)));
                op_result!(
                    r,
                    3,
                    Cont::None,
                    ("_op_fmt", &[v, smi(conv as usize), spec_v])
                );
            }
            op::DEL_ATTR => {
                let name = code.names[opd!(0)];
                let del = if Vm::writes_shared(code) {
                    self.delattr(acc, name)
                } else {
                    self.guest_delattr(acc, name)
                };
                op_unit!(del, 3, ("_unreachable", &[]));
            }
            op::DEL_ITEM => {
                let o = reg!(opd!(0));
                op_unit!(self.op_delitem(o, acc), 2, ("_op_delitem", &[o, acc]));
            }
            op::CALL_EX if self.is_star_fold(base + opd!(0)) => {
                let f = base + opd!(0);
                op_result!(self.star_fold(f), 1, Cont::None, ("_unreachable", &[]));
            }
            op::CALL_EX => {
                let ret_pc = pc + ilen!();
                sync!();
                let res = self.call_ex(st, base + opd!(0), pc, ret_pc);
                match tri!(res) {
                    Some(v) if v != Value::UNDEFINED => {
                        acc = v;
                        pc = ret_pc;
                        tick!();
                    }
                    Some(_) => landed!(self.land(st, pc, ret_pc, Cont::None)),
                    None => {
                        pc = 0;
                        base = st.base;
                        tick!();
                        {
                            sync!();
                            return Ok(Rare::Frames);
                        }
                    }
                }
            }
            op::YIELD | op::YIELD_FROM => {
                if !Vm::is_gen(st.coro) {
                    let _ = self.err(T::SystemError, "micro-monty: yield outside a generator");
                    fail!(false);
                }
                if st.coro.is_obj_kind(ty::GEN as u8) {
                    // Single-loop `sum(gen)` / `any(gen)` / `all(gen)`: fold
                    // the yielded value in place without saving/restoring the
                    // generator frame or popping to the caller.
                    if !acc.is_obj_kind(ty::EXC as u8)
                        && self.exec.depth != 0
                        && base.checked_sub(1).and_then(|i| self.exec.stack.get(i))
                            == Some(&SPECIAL_LINK)
                        && let Some(&fr) = self.exec.specials.last()
                        && fr.cont != 0
                        && let Some(Some(Cont::GenFold { val, .. })) =
                            self.exec.conts.get_mut(fr.cont as usize - 1)
                    {
                        let cur = *val;
                        let fuel = if let Some(t) = cur.as_int() {
                            let x = acc.as_int().or(match acc {
                                Value::TRUE => Some(1),
                                Value::FALSE => Some(0),
                                _ => None,
                            });
                            if let Some(x) = x
                                && let Some(s) = t.checked_add(x)
                                && let Some(v) = Value::int(s)
                            {
                                *val = v;
                                3
                            } else {
                                0
                            }
                        } else {
                            let truth = if acc == Value::FALSE || acc == Value::NONE {
                                Some(false)
                            } else if acc == Value::TRUE {
                                Some(true)
                            } else {
                                acc.as_int().map(|i| i != 0)
                            };
                            if truth == Some(cur == Value::FALSE) {
                                2
                            } else {
                                0
                            }
                        };
                        if fuel != 0 {
                            acc = Value::NONE;
                            pc += 1;
                            if self.limits.fuel.is_some() {
                                self.burn(fuel);
                            }
                            tick!();
                            sync!();
                            return Ok(Rare::Next);
                        }
                    }
                    sync!();
                    self.gen_yield_fast(st, pc, code.code.nregs as usize);
                    if acc.is_obj_kind(ty::EXC as u8) && self.take_raise_next(acc) {
                        // `_mm.raise_next`: suspended here, the generator
                        // passes `acc` on as a raise at this yield would,
                        // with no `try` of its own around it, while
                        // `gen_raised` leaves it suspended.
                        self.exec.exc = acc;
                        fail!(true);
                    }
                    // An inline iterator link has no continuation slot to
                    // return, and a yield only needs the caller's success pc.
                    if self.exec.depth != 0
                        && base.checked_sub(1).and_then(|i| self.exec.stack.get(i))
                            == Some(&SPECIAL_LINK)
                        && let Some(fr) = self.exec.specials.pop_if(|f| {
                            f.cont >= crate::vm::ITER_LINK
                                && (f.code as usize) < self.code.codes.len()
                        })
                    {
                        self.exec.depth -= 1;
                        st.ci = fr.code;
                        st.func = fr.func;
                        st.coro = fr.coro;
                        base = fr.base as usize;
                        pc = fr.ret_pc as usize;
                        tick!();
                        sync!();
                        return Ok(Rare::Frames);
                    }
                } else {
                    sync!();
                    self.gen_yield(st, pc);
                }
                let Some(fr) = self.pop_frame(st) else {
                    fail!(false);
                };
                base = st.base;
                pc = fr.call_pc as usize;
                sync!();
                let (cp, rp) = (fr.call_pc as usize, fr.ret_pc as usize);
                let fc = if fr.cont < crate::vm::ITER_LINK {
                    self.cont_take(fr.cont)
                } else {
                    Cont::None
                };
                // A value yielded to `for`, `next()` or `send()` lands
                // directly, as `finish` + `drive` would land it.
                if matches!(
                    fc,
                    Cont::ForIter(_) | Cont::Send(_) | Cont::Next(_) | Cont::GenSend | Cont::None
                ) {
                    pc = rp;
                    tick!();
                    sync!();
                    return Ok(Rare::Frames);
                }
                let r = self
                    .finish(base, fc, Outcome::Value(acc))
                    .and_then(|n| self.drive(st, n, cp, rp, Vec::new()));
                landed!(r);
            }
            op::SEND => {
                // SEND's `rj` layout puts the register in the first word
                // and the 24-bit exit pc in the second.
                let it = reg!(((bc[pc] >> 8) & 0xff) as usize);
                let exit = bc[pc + 1] & 0xff_ffff;
                let ret = pc + 2;
                let cont = Cont::Send(exit);
                sync!();
                if it.is_obj_kind(ty::GEN as u8) {
                    let r = if tri!(self.gen_enter_fast(st, it, cont, pc, ret)) {
                        Ok(Resumed::Frame)
                    } else {
                        self.gen_resume(st, it, acc, cont, pc, ret)
                    };
                    resumed!(r, ret, cont);
                }
                if Vm::is_native_iter(it) && acc == Value::NONE {
                    if let Some(v) = tri!(self.iter_next(it)) {
                        acc = v;
                        pc = ret;
                    } else {
                        acc = Value::NONE;
                        pc = exit as usize;
                    }
                    {
                        sync!();
                        return Ok(Rare::Next);
                    }
                }
                let r = if acc == Value::NONE {
                    if it.is_obj_kind(ty::CALLITER as u8) {
                        self.calliter_next(it, exit)
                    } else {
                        self.op_user_next(it, cont)
                    }
                } else {
                    let k = tri!(self.intern_hot("send"));
                    self.getattr(it, k).and_then(|m| {
                        if m == Value::UNDEFINED {
                            self.exec.request = None;
                            return Err(self.err(T::TypeError, "micro-monty: unsupported send"));
                        }
                        self.next_request(Next::Invoke(m, Args::of(&[acc]), Value::NONE, cont))
                    })
                };
                if let Err(Raised) = r {
                    fail!(false);
                }
                if self.exec.request.is_none() {
                    acc = Value::NONE;
                    pc = exit as usize;
                    {
                        sync!();
                        return Ok(Rare::Next);
                    }
                }
                landed!(self.land(st, pc, ret, Cont::None));
            }
            op::GET_YIELD_FROM_ITER => {
                if acc.is_obj_kind(ty::GEN as u8) {
                    pc += ilen!();
                } else if acc.is_obj_kind(ty::CORO as u8) {
                    // Only a `types.coroutine` generator delegates to one.
                    if !(st.coro.is_obj_kind(ty::GEN as u8) && self.iterable_coroutine(st.coro)) {
                        let _ = self.err(
                            T::TypeError,
                            "cannot 'yield from' a coroutine object in a non-coroutine generator",
                        );
                        fail!(false);
                    }
                    let c = acc;
                    op_result!(
                        self.prelude_request("_coro_wrapper", alloc::vec![c], Cont::None),
                        1,
                        Cont::None,
                        ("", &[])
                    );
                } else {
                    op_result!(self.op_get_iter(acc), 1, Cont::None, ("_op_iter", &[acc]));
                }
            }
            op::LDA_NAME => {
                let name = code.names[opd!(0)];
                let ns = reg!(0);
                if let Some(v) = self.dict_get_str(ns, name) {
                    acc = v;
                } else {
                    sync!();
                    let slot = usize::MAX;
                    acc = tri!(self.load_name_slow(st, name, slot));
                }
                pc += ilen!();
            }
            op::STA_NAME => {
                let name = code.names[opd!(0)];
                let ns = reg!(0);
                tri!(self.dict_set(ns, name, acc));
                pc += ilen!();
            }
            op::DEL_NAME => {
                let name = code.names[opd!(0)];
                let ns = reg!(0);
                if tri!(self.dict_del(ns, name)).is_none() {
                    let s = String::from(self.str_ref_hot(name));
                    let _ = self.err(T::NameError, &format!("name '{s}' is not defined"));
                    fail!(false);
                }
                pc += ilen!();
            }
            op::BUILD_CLASS => {
                let r = base + opd!(0);
                let (name, bases, ns, kw) = (
                    self.exec.stack[r],
                    self.exec.stack[r + 1],
                    self.exec.stack[r + 2],
                    self.exec.stack[r + 3],
                );
                op_result!(
                    self.build_class(name, bases, ns, kw, acc, Value::NONE),
                    2,
                    Cont::None,
                    ("_unreachable", &[])
                );
            }
            op::WITH_ENTER => {
                let r = opd!(0);
                if let Ok((exit, res)) = self.op_with_enter(acc, opd!(1) == 1) {
                    reg!(r) = exit;
                    op_result!(
                        Ok::<Value, Raised>(res),
                        2,
                        Cont::None,
                        ("_unreachable", &[])
                    );
                } else {
                    fail!(false)
                }
            }
            op::WITH_EXIT => {
                let exit = reg!(opd!(0));
                let exc = (opd!(1) & 1 == 1).then_some(acc);
                op_result!(
                    self.op_with_exit(exit, exc, opd!(1) >= 2),
                    3,
                    Cont::None,
                    ("_unreachable", &[])
                );
            }
            op::RAISE => {
                let kind = opd!(0);
                match kind {
                    0 => {
                        if self.exec.handled == Value::NONE {
                            let _ = self.err(T::RuntimeError, "No active exception to reraise");
                            fail!(false);
                        }
                        self.exec.exc = self.exec.handled;
                        fail!(true);
                    }
                    1 => {
                        if Vm::is_class(acc) && self.class_base_t(acc).is_exception() {
                            // `raise C`: instantiate C (its `__init__` runs).
                            let n = Next::Invoke(acc, Args::of(&[]), Value::NONE, Cont::Raise);
                            tri!(self.next_request(n));
                            sync!();
                            landed!(self.land(st, pc, pc + ilen!(), Cont::None));
                        }
                        let e = tri!(self.raisable(acc));
                        tri!(self.note_raise(st, e));
                        self.exec.exc = e;
                        fail!(false);
                    }
                    _ => {
                        let e = tri!(self.raisable(reg!(opd!(1))));
                        tri!(self.note_raise(st, e));
                        let cause = if acc == Value::NONE {
                            Value::NONE
                        } else if acc.is_obj_kind(ty::EXC as u8)
                            || self.type_of_typeobj_hot(acc).is_some_and(T::is_exception)
                        {
                            tri!(self.raisable(acc))
                        } else {
                            let _ = self.err(
                                T::TypeError,
                                "exception causes must derive from BaseException",
                            );
                            fail!(false);
                        };
                        if let Some(r) = e.as_obj() {
                            self.set_slot_hot(r, exc_slot::CAUSE, cause);
                            let fl = self.raw_hot(r, exc_slot::FLAGS) | 1;
                            self.set_raw_hot(r, exc_slot::FLAGS, fl);
                        }
                        self.exec.exc = e;
                        fail!(false);
                    }
                }
            }
            op::RERAISE => {
                self.exec.exc = acc;
                fail!(true);
            }
            op::PUSH_EXC => {
                let prev = self.exec.handled;
                self.exec.handled = acc;
                reg!(opd!(0)) = if st.coro == Value::NONE {
                    prev
                } else {
                    self.own_handler_enter(st.coro, prev, acc)
                };
                pc += ilen!();
            }
            op::POP_EXC => {
                let prev = reg!(opd!(0));
                if prev == Value::UNDEFINED {
                    self.own_handler_leave(st.coro);
                } else {
                    self.exec.handled = prev;
                }
                pc += ilen!();
            }
            op::CHECK_EXC => {
                let e = reg!(opd!(0));
                op_result!(
                    self.exc_matches(e, acc),
                    1,
                    Cont::None,
                    ("_unreachable", &[])
                );
            }
            op::AWAIT => {
                sync!();
                match tri!(self.await_step(st, acc, pc)) {
                    Awaited::Value(v) => {
                        acc = v;
                        pc += ilen!();
                    }
                    Awaited::Frame => {
                        pc = st.pc;
                        base = st.base;
                        acc = st.acc;
                        tick!();
                        {
                            sync!();
                            return Ok(Rare::Frames);
                        }
                    }
                    Awaited::Block => return Ok(Rare::Exit(Flow::Block(acc))),
                    Awaited::Request => landed!(self.land(st, pc, pc + ilen!(), Cont::None)),
                    Awaited::Retry(w) => acc = w,
                    Awaited::RequestRetry => landed!(self.land(st, pc, pc, Cont::None)),
                }
            }
            // A safepoint in straight-line code (C4): after long native
            // work `Vm::burn` left `ticks` at most 1. Charges no tick.
            op::CHECK => {
                pc += ilen!();
                if self.limits.ticks <= 1 {
                    sync!();
                    if let Some(r) = self.safepoint(st) {
                        return Ok(Rare::Exit(Flow::Park(r)));
                    }
                }
            }
            op::IMPORT_NAME => {
                let name = code.names[opd!(0)];
                op_result!(self.import(name, opd!(1) != 0), 4, Cont::None, ("", &[]));
            }
            op::IMPORT_FROM => {
                let m = reg!(opd!(0));
                let name = code.names[opd!(1)];
                let g = self.globals_of(code);
                op_result!(self.import_from(m, name, g), 4, Cont::None, ("", &[]));
            }
            op::ASSERT_FAIL => {
                let args: Vec<Value> = if opd!(0) == 1 {
                    alloc::vec![acc]
                } else {
                    Vec::new()
                };
                let e = tri!(self.new_exception(T::AssertionError, &args));
                self.exec.exc = e;
                fail!(false);
            }

            // `dispatch` runs these only on a cell.
            op::LDA_DEREF | op::STA_DEREF => {
                let _ = self.not_a_cell();
                fail!(false);
            }
            // The placeholder of code left out, in the loop's copy of the
            // table (`self.codes` may hold it decoded since).
            _ if u32::from(opcode) == DEFERRED & 0xff => {
                return Ok(Rare::Load);
            }
            _ => {
                let _ = self.err(
                    T::SystemError,
                    &format!("bad opcode {opcode} (length {})", instr_len(opcode)),
                );
                fail!(false);
            }
        }
        sync!();
        Ok(Rare::Next)
    }

    /// `CALL_EX` of `R[f]` with the positional arguments in `R[f+1]` (a
    /// tuple or list) and the keywords in `R[f+2]` (a dict or None). A
    /// function's `*args` is copied from that sequence slot to slot; other
    /// callees take the arguments laid out above this frame.
    #[inline(never)]
    pub(crate) fn call_ex(
        &mut self,
        st: &mut State,
        f: usize,
        call_pc: usize,
        ret_pc: usize,
    ) -> Result<Option<Value>, Raised> {
        let [callee, args, kw] = [
            self.exec.stack[f],
            self.exec.stack[f + 1],
            self.exec.stack[f + 2],
        ];
        let Some((sr, npos)) = self.seq_slots(args) else {
            return Err(self.err(T::SystemError, "CALL_EX arguments are not a sequence"));
        };
        let (names, vals): (Vec<Value>, Vec<Value>) = if kw.is_obj_kind(ty::DICT as u8) {
            self.dict_items_vec(kw).into_iter().unzip()
        } else {
            (Vec::new(), Vec::new())
        };
        let nregs_here = self.code.codes[st.ci as usize].code.nregs as usize;
        if callee.is_obj_kind(ty::FUNC as u8) {
            let cidx = u32::try_from(self.vslot_raw(callee, fn_slot::CODE)).unwrap_or(0);
            let Some(code) = self.code.codes.get(cidx as usize).cloned() else {
                return Err(self.err(T::SystemError, "bad code index"));
            };
            let top = st.base + nregs_here + HDR;
            let nregs = code.code.nregs as usize;
            self.ensure_stack(top + nregs + 1)?;
            let argc = code.code.params.argcount as usize;
            let (pos, rest) = if code.code.params.varargs && npos > argc {
                let rest = self.tuple_from_slots(sr, argc, npos - argc)?;
                (self.values_of(sr, argc), Some(rest))
            } else {
                (self.values_of(sr, npos), None)
            };
            let kws: Vec<(Value, Value)> = names.into_iter().zip(vals).collect();
            self.bind_function(callee, &code, &pos, &kws, top, rest)?;
            let total = code.code.params.total() as usize;
            for v in &mut self.exec.stack[top + total.min(nregs)..top + nregs] {
                *v = Value::UNDEFINED;
            }
            if code.code.is_generator {
                return Ok(Some(self.new_gen(callee, cidx, top, nregs)?));
            }
            if code.code.is_coroutine {
                return Ok(Some(self.new_coro(callee, top, nregs)?));
            }
            self.enter_frame(st, callee, cidx, top, call_pc, ret_pc, Cont::None)?;
            return Ok(None);
        }
        // Arguments go above this frame; the callee's frame starts after
        // them, and `call_value_at` lays a bound method's out again above
        // that: the stack grows here, for all of it, a slice per step.
        let scratch = st.base + nregs_here;
        let n = npos + vals.len();
        let need = scratch + 2 * n + 65;
        if need > self.exec.stack.len() {
            self.grow_args(need).map_err(|e| {
                if self.limits.check_before {
                    e
                } else {
                    self.oom_retry_expansion(st, call_pc)
                }
            })?;
        }
        let kwnames = if names.is_empty() {
            Value::NONE
        } else {
            self.alloc_tuple(&names)
                .map_err(|_| self.oom_retry_expansion(st, call_pc))?
        };
        // A copy's unit per 8 items, as the tuple a function gets.
        self.burn(npos as u64 / 8);
        Self::read_slots(
            &self.heap,
            sr,
            0,
            &mut self.exec.stack[scratch..scratch + npos],
        );
        self.exec.stack[scratch + npos..scratch + n].copy_from_slice(&vals);
        self.call_value_at(
            st,
            callee,
            scratch,
            npos,
            kwnames,
            call_pc,
            ret_pc,
            scratch + n + 1,
            Cont::None,
        )
    }

    #[allow(clippy::too_many_arguments, reason = "the full call-site description")]
    fn call_value_at(
        &mut self,
        st: &mut State,
        callee: Value,
        args: usize,
        npos: usize,
        kwnames: Value,
        call_pc: usize,
        ret_pc: usize,
        free: usize,
        cont: Cont,
    ) -> Result<Option<Value>, Raised> {
        self.exec.frame_base = st.base;
        let nkw = if kwnames == Value::NONE {
            0
        } else {
            self.tuple_len(kwnames)
        };
        self.ensure_stack(free + npos + nkw + 64)?;
        let native = if let Some(i) = callee.as_native() {
            Some((i, false))
        } else if let Some(t) = self.type_of_typeobj(callee)
            && !t.is_exception()
        {
            self.ctor_of(t).map(|c| (c, false))
        } else if callee.is_obj_kind(ty::BOUND as u8) {
            callee_bound(self, callee).map(|i| (i, true))
        } else {
            None
        };
        match native {
            Some((idx, false)) => {
                let v = self.call_native(
                    idx,
                    u32::try_from(args).unwrap_or(0),
                    u32::try_from(npos).unwrap_or(0),
                    kwnames,
                    u32::try_from(free).unwrap_or(0),
                )?;
                Ok(Some(v))
            }
            Some((idx, true)) => {
                let recv = self.vslot(callee, 0);
                let total = npos + nkw;
                for i in (0..total).rev() {
                    self.exec.stack[free + 1 + i] = self.exec.stack[args + i];
                }
                self.exec.stack[free] = recv;
                let v = self.call_native(
                    idx,
                    u32::try_from(free).unwrap_or(0),
                    u32::try_from(npos + 1).unwrap_or(0),
                    kwnames,
                    u32::try_from(free + total + 1).unwrap_or(0),
                )?;
                Ok(Some(v))
            }
            None => self.call_value(st, callee, args, npos, kwnames, call_pc, ret_pc, None, cont),
        }
    }
}

fn callee_bound(vm: &Vm, callee: Value) -> Option<u32> {
    vm.vslot(callee, 1).as_native()
}

/// "`name`() got an unexpected keyword argument `key`", with CPython's
/// suggestion among the parameter names `cands`.
#[cold]
pub(crate) fn unexpected_keyword(name: &str, cands: &[&str], key: &str) -> String {
    let mut msg = format!("{name}() got an unexpected keyword argument '{key}'");
    if let Some(s) = crate::exc::suggest(cands, key) {
        msg.push_str(". Did you mean '");
        msg.push_str(s);
        msg.push_str("'?");
    }
    msg
}
