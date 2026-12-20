//! Guest-side runtime state and unified `mm_call` dispatcher for `mm-wasm-guest`.
//!
//! Kept in `mm-wasm-abi` (compiled at `opt-level = "z"`) with `#[inline(never)]`
//! entrypoints so `mm-wasm-guest`'s opt-3 `cdylib` root crate stays 3 tiny
//! trampolines (`mm_abi_version`, `mm_input`, `mm_call`) and does not absorb
//! boundary glue or emit duplicate opt-3 `drop_glue` copies.

use std::cell::{OnceCell, RefCell};

use micro_monty::{
    Engine, EngineConfig, ReserveErr, Session, SessionSettings, SessionTemplate, SnapshotError,
    StateError, Stream, WireResumeErr, ZoneSource,
};

use crate::{
    Bad, Reader, SessionOptions, event, get_module, get_options, hint_group, op, phase_code,
    put_call_log, put_compile_error, put_define_error, put_exception, put_function_refs,
    put_modules, put_resume_error, put_snapshot_error, put_state_error, put_state_export, put_str,
    put_stubs, put_u8, state_policy_from_code, status, text_cut_from_code,
};

/// Safe function-pointer table wrapping the guest's `mm_host` wasm imports.
#[derive(Clone, Copy)]
pub struct HostImports {
    /// The host's monotonic clock in nanoseconds (deadlines).
    pub now_ns: fn(u32) -> i64,
    /// Non-zero when the host has requested `session` to park.
    pub park_poll: fn(u32) -> u32,
    /// Seconds since the Unix epoch (`time.time()`).
    pub wall_clock: fn(u32) -> f64,
    /// Fills `buf` with host randomness.
    pub entropy: fn(u32, &mut [u8]),
    /// Writes `text` to `stream` (0 stdout, 1 stderr).
    pub output: fn(u32, u32, &[u8]),
    /// Copies `TZif` bytes for `key` into `buf`; returns full length or `-1`.
    pub zone: fn(u32, &str, &mut [u8]) -> i64,
    /// Reads a slice of the host-served bundle (`host-bundle` guests).
    #[cfg(feature = "host-bundle")]
    pub bundle_read: micro_monty::BundleReader,
}

/// Non-zero sentinel address returned by `mm_input(0)` so `0` unambiguously
/// signals out-of-memory.
static ZERO_SENTINEL: u8 = 0;

/// Pre-encoded `[status::OUT_OF_MEMORY, put_str("MemoryError")]` payload served
/// without allocation when `mm_input` (`&OOM_OUTPUT[1..]`) or `op::RESERVE_*`
/// (`&OOM_OUTPUT[..]`) exhausts guest memory.
#[allow(
    clippy::cast_possible_truncation,
    reason = "status::OUT_OF_MEMORY fits in u8"
)]
static OOM_OUTPUT: [u8; 16] = [
    status::OUT_OF_MEMORY as u8,
    11,
    0,
    0,
    0,
    b'M',
    b'e',
    b'm',
    b'o',
    b'r',
    b'y',
    b'E',
    b'r',
    b'r',
    b'o',
    b'r',
];

/// Rainy-day OOM reserve released if `mm_input` fails to allocate.
const OOM_RESERVE_BYTES: usize = 4096;

/// Capacity the input and output buffers keep between calls. A larger
/// one (a snapshot image, a restored one, a long value) is freed once it
/// has been read, so the heap can reuse its memory: linear memory never
/// shrinks, and a kept image would add to every later peak.
const KEEP: usize = 64 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StaticOom {
    None,
    /// `mm_input` OOM: `put_str("MemoryError")`.
    Plain,
    /// `op::RESERVE_*` OOM: `[status::OUT_OF_MEMORY, put_str("MemoryError")]`.
    Reserve,
}

struct IoState {
    input: Vec<u8>,
    output: Vec<u8>,
    reserve: Vec<u8>,
    static_oom: StaticOom,
}

#[inline(never)]
fn try_zeroed(need: usize) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(need).ok()?;
    buf.resize(need, 0);
    Some(buf)
}

impl IoState {
    const fn new() -> Self {
        IoState {
            input: Vec::new(),
            output: Vec::new(),
            reserve: Vec::new(),
            static_oom: StaticOom::None,
        }
    }

    #[inline(never)]
    fn prime_reserve(&mut self) {
        if self.reserve.is_empty()
            && let Some(buf) = try_zeroed(OOM_RESERVE_BYTES)
        {
            self.reserve = buf;
        }
    }
}

thread_local! {
    static ENGINE: OnceCell<Engine> = const { OnceCell::new() };
    static SESSIONS: RefCell<Vec<Option<Box<Session>>>> = const { RefCell::new(Vec::new()) };
    static TEMPLATES: RefCell<Vec<Option<SessionTemplate>>> = const { RefCell::new(Vec::new()) };
    static IO: RefCell<IoState> = const { RefCell::new(IoState::new()) };
}

/// A guest address as the wasm `i32` the host sees (addresses are 32-bit
/// on wasm32; on other targets the value is meaningless).
#[allow(
    clippy::cast_possible_truncation,
    reason = "wasm32 addresses fit in u32"
)]
fn address(p: *const u8) -> u32 {
    p as usize as u32
}

/// `buf`, emptied, keeping capacity only when `want <= cap <= KEEP.max(want)`.
/// Drops buffers that are too large or too small before a new allocation.
#[inline(never)]
fn recycle(buf: &mut Vec<u8>, want: usize) {
    let cap = buf.capacity();
    if cap > KEEP.max(want) || want > cap {
        *buf = Vec::new();
    } else {
        buf.clear();
    }
}

#[inline(never)]
fn take_input() -> Vec<u8> {
    IO.with_borrow_mut(|io| core::mem::take(&mut io.input))
}

#[inline(never)]
fn return_input(mut buf: Vec<u8>, clear: bool) {
    if clear {
        recycle(&mut buf, 0);
    }
    IO.with_borrow_mut(|io| io.input = buf);
}

#[inline(never)]
fn begin_output() -> Vec<u8> {
    IO.with_borrow_mut(|io| {
        io.static_oom = StaticOom::None;
        recycle(&mut io.output, 0);
        core::mem::take(&mut io.output)
    })
}

#[inline(never)]
fn end_output(buf: Vec<u8>) {
    IO.with_borrow_mut(|io| {
        io.static_oom = StaticOom::None;
        io.output = buf;
    });
}

#[inline(never)]
fn set_reserve_oom() -> u64 {
    IO.with_borrow_mut(|io| {
        io.output = Vec::new();
        io.static_oom = StaticOom::Reserve;
    });
    u64::MAX
}

/// Replaces the output buffer with what `f` writes (leaving `IO` unborrowed
/// while `f` runs, so Python calls may run inside `f`).
fn output<R>(f: impl FnOnce(&mut Vec<u8>) -> R) -> R {
    let mut buf = begin_output();
    let r = f(&mut buf);
    end_output(buf);
    r
}

/// Decodes the input with `f`.
fn decode<T>(f: impl FnOnce(&mut Reader<'_>) -> Result<T, Bad>) -> Result<T, Bad> {
    let buf = take_input();
    let r = f(&mut Reader::new(&buf));
    return_input(buf, false);
    r
}

fn prime_reserve() {
    IO.with_borrow_mut(IoState::prime_reserve);
}

#[inline(never)]
fn bad(what: &str) -> u32 {
    output(|o| put_str(o, what));
    status::BAD_REQUEST
}

#[inline(never)]
fn py_status(result: Result<(), micro_monty::PyException>) -> u32 {
    match result {
        Ok(()) => status::OK,
        Err(e) => {
            output(|o| put_exception(o, &e));
            status::PY_ERROR
        }
    }
}

#[inline(never)]
fn snapshot_failure(e: &SnapshotError) -> u32 {
    output(|out| put_snapshot_error(out, e));
    status::SNAPSHOT_ERROR
}

#[inline(never)]
fn state_failure(e: &StateError) -> u32 {
    output(|out| put_state_error(out, e));
    status::STATE_ERROR
}

/// Share decoded modules and compiled host code without retaining unpacked
/// prelude chunks. Public images carry host code for cold restores.
fn with_engine<R>(host: &'static HostImports, f: impl FnOnce(&Engine) -> R) -> R {
    ENGINE.with(|cell| {
        let engine = cell.get_or_init(|| {
            #[cfg(all(feature = "host-bundle", target_family = "wasm"))]
            micro_monty::set_bundle_reader(host.bundle_read);
            let _ = host;
            Engine::without_prelude_chunk_cache(EngineConfig::new())
        });
        f(engine)
    })
}

/// Zone `key` from the host: asks with a 4 KiB buffer (most `TZif` files
/// are smaller), then once more at the length the host reported.
fn zone(host: &'static HostImports, id: u32, key: &str) -> Option<Vec<u8>> {
    let mut buf = try_zeroed(4096)?;
    let ask = |buf: &mut Vec<u8>| {
        let n = (host.zone)(id, key, buf);
        usize::try_from(n).ok()
    };
    let n = ask(&mut buf)?;
    if n > buf.len() {
        drop(buf);
        buf = try_zeroed(n)?;
        if ask(&mut buf)? != n {
            return None;
        }
    }
    buf.truncate(n);
    Some(buf)
}

/// The host-side settings of session `id`, new or restored.
#[inline(never)]
fn settings(host: &'static HostImports, id: u32, o: &SessionOptions) -> SessionSettings {
    let mut s = SessionSettings::default();
    s.text_cut = o.text_cut;
    s.int_bits_text = o.int_bits_text;
    s.gc_stress = o.gc_stress;
    s.output = Some(Box::new(move |stream, text| {
        let stream = u32::from(matches!(stream, Stream::Stderr));
        (host.output)(id, stream, text.as_bytes());
    }));
    s.wall_clock = o
        .wall_clock
        .then(|| Box::new(move || (host.wall_clock)(id)) as micro_monty::WallClock);
    s.entropy = o
        .entropy
        .then(|| Box::new(move |buf: &mut [u8]| (host.entropy)(id, buf)) as micro_monty::Entropy);
    s.zone_source = o
        .zone_source
        .then(|| Box::new(move |key: &str| zone(host, id, key)) as ZoneSource);
    s.park_poll = o
        .park_poll
        .then(|| Box::new(move || (host.park_poll)(id) != 0) as micro_monty::ParkPoll);
    s
}

fn insert<T>(all: &mut Vec<Option<T>>, id: usize, value: T) {
    if let Some(place) = all.get_mut(id) {
        *place = Some(value);
    } else {
        all.push(Some(value));
    }
}

fn vacant<T>(all: &[Option<T>]) -> usize {
    all.iter().position(Option::is_none).unwrap_or(all.len())
}

#[inline(never)] // Share placement of the large Session across all three constructors.
fn push(id: u32, session: Session) -> i32 {
    SESSIONS.with_borrow_mut(|all| {
        insert(all, id as usize, Box::new(session));
    });
    id.cast_signed()
}

#[inline(never)]
fn next_id() -> u32 {
    SESSIONS.with_borrow(|all| u32::try_from(vacant(all)).unwrap_or(u32::MAX))
}

/// Sizes the input buffer to `len` bytes using fallible allocation and returns
/// a non-zero address, or `0` on out-of-memory (releasing the rainy-day reserve
/// and pointing output to a static `"MemoryError"` payload).
#[inline(never)]
#[must_use]
pub fn resize_input(len: u32) -> u32 {
    IO.with_borrow_mut(|io| {
        io.prime_reserve();
        let want = len as usize;
        if want == 0 {
            recycle(&mut io.input, 0);
            return address(&raw const ZERO_SENTINEL);
        }
        recycle(&mut io.input, want);
        if io.input.capacity() < want {
            let Some(buf) = try_zeroed(want) else {
                // Release rainy-day reserve and spare IO buffers so subsequent small
                // calls (e.g. session cleanup or error reads) stay healthy.
                io.reserve = Vec::new();
                io.output = Vec::new();
                io.static_oom = StaticOom::Plain;
                return 0;
            };
            io.input = buf;
        } else {
            io.input.resize(want, 0);
        }
        address(io.input.as_ptr())
    })
}

/// Returns `address << 32 | length` for the output buffer.
#[inline(never)]
#[must_use]
pub fn output_span() -> u64 {
    IO.with_borrow(|io| {
        let (ptr, len) = match io.static_oom {
            StaticOom::Plain => (OOM_OUTPUT[1..].as_ptr(), OOM_OUTPUT.len() - 1),
            StaticOom::Reserve => (OOM_OUTPUT.as_ptr(), OOM_OUTPUT.len()),
            StaticOom::None => (io.output.as_ptr(), io.output.len()),
        };
        (u64::from(address(ptr)) << 32) | len as u64
    })
}

/// Unified ABI v6 operation dispatcher (`mm_call(op, id, a, b) -> u64`).
#[inline(never)]
#[must_use]
pub fn call(host: &'static HostImports, op_code: u32, id: u32, a: u64, b: u64) -> u64 {
    match op_code {
        op::BUILD_ID => {
            output(|o| o.extend_from_slice(micro_monty::build_id()));
            u64::from(status::OK)
        }
        op::OUTPUT => output_span(),
        op::SESSION_NEW => i64::from(session_new(host)).cast_unsigned(),
        op::SESSION_RESTORE => i64::from(session_restore(host)).cast_unsigned(),
        op::SESSION_DROP => u64::from(SESSIONS.with_borrow_mut(|all| {
            match all.get_mut(id as usize).and_then(Option::take) {
                Some(_) => status::OK,
                None => bad("no such session"),
            }
        })),
        op::TEMPLATE_CAPTURE => i64::from(template_capture(host, id)).cast_unsigned(),
        op::TEMPLATE_INSTANTIATE => i64::from(template_instantiate(host, id)).cast_unsigned(),
        op::TEMPLATE_DROP => u64::from(TEMPLATES.with_borrow_mut(|all| {
            match all.get_mut(id as usize).and_then(Option::take) {
                Some(_) => status::OK,
                None => bad("no such template"),
            }
        })),
        op::FUEL | op::FUEL_WANTED | op::FUEL_TOTAL => SESSIONS.with_borrow(|all| {
            all.get(id as usize)
                .and_then(Option::as_deref)
                .map_or(u64::MAX, |s| match op_code {
                    op::FUEL => s.fuel().unwrap_or(u64::MAX),
                    op::FUEL_WANTED => s.fuel_wanted(),
                    _ => s.fuel_total().unwrap_or(u64::MAX),
                })
        }),
        op::TEST_PANIC => u64::from(test_panic(id)),
        op::RESERVE_STR | op::RESERVE_BYTES => reserve_buf(id, a, op_code == op::RESERVE_STR),
        _ if op_code > op::IMPORT_STATE => u64::from(bad("unknown op")),
        _ => u64::from(SESSIONS.with_borrow_mut(|all| {
            match all.get_mut(id as usize).and_then(Option::as_deref_mut) {
                Some(session) => session_op(host, session, op_code, id, a, b),
                None => bad("no such session"),
            }
        })),
    }
}

/// Dispatches all 27 session-scoped status/event operations under one shared
/// `SESSIONS` borrow.
#[inline(never)]
#[allow(
    clippy::too_many_lines,
    reason = "single session-scoped op dispatcher sharing one SESSIONS borrow"
)]
fn session_op(
    host: &'static HostImports,
    session: &mut Session,
    op_code: u32,
    id: u32,
    a: u64,
    b: u64,
) -> u32 {
    match op_code {
        op::DEFINE => {
            let Ok(module) = decode(get_module) else {
                return bad("host module");
            };
            match session.define(&module) {
                Ok(refs) => {
                    output(|o| put_function_refs(o, &refs));
                    status::OK
                }
                Err(e) => {
                    output(|o| put_define_error(o, &e));
                    status::DEFINE_ERROR
                }
            }
        }
        op::START => {
            let inp = take_input();
            let parsed = {
                let mut r = Reader::new(&inp);
                r.string().and_then(|f| Ok((f, r.string()?)))
            };
            return_input(inp, true);
            let Ok((filename, source)) = parsed else {
                return bad("filename and source");
            };
            match session.compile(&source, &filename) {
                Ok(code) => output(|o| session.start_to_wire(&code, o)),
                Err(e) => {
                    output(|o| put_compile_error(o, &e));
                    event::COMPILE_ERROR
                }
            }
        }
        op::RESUME => {
            let inp = take_input();
            let rc = output(|o| match session.resume_wire(&inp, o) {
                Ok(ev) => ev,
                Err(WireResumeErr::Bad(what)) => {
                    put_str(o, what);
                    event::BAD_REQUEST
                }
                Err(WireResumeErr::Resume(e)) => {
                    put_resume_error(o, &e);
                    event::RESUME_ERROR
                }
            });
            return_input(inp, true);
            rc
        }
        op::CANCEL => u32::from(session.cancel()),
        op::RESET => py_status(session.reset()),
        op::RESET_TO => TEMPLATES.with_borrow(|all| {
            let Some(template) = u32::try_from(a)
                .ok()
                .and_then(|tid| all.get(tid as usize))
                .and_then(Option::as_ref)
            else {
                return bad("no such template");
            };
            match session.reset_to(template) {
                Ok(()) => status::OK,
                Err(e) => snapshot_failure(&e),
            }
        }),
        op::SETUP_DONE => {
            session.setup_done();
            status::OK
        }
        op::SNAPSHOT => {
            let result = if a == u64::MAX {
                session.snapshot()
            } else {
                session.snapshot_with_limit(a)
            };
            match result {
                Ok(image) => {
                    end_output(image);
                    status::OK
                }
                Err(e) => snapshot_failure(&e),
            }
        }
        op::SET_FUEL => {
            session.set_fuel(Some(a).filter(|f| *f != u64::MAX));
            status::OK
        }
        op::SET_FUEL_TOTAL => {
            session.set_fuel_total(Some(a).filter(|t| *t != u64::MAX));
            status::OK
        }
        op::PHASE => phase_code(session.phase()),
        op::SET_DEADLINE => {
            if a == u64::MAX {
                session.set_deadline(None);
            } else {
                session.set_deadline_with(
                    Box::new(move || (host.now_ns)(id).max(0).cast_unsigned()),
                    a,
                );
            }
            status::OK
        }
        op::SET_HINT => {
            let Ok((key, text)) = decode(|r| Ok((r.string()?, r.opt_string()?))) else {
                return bad("hint");
            };
            let Some(group) = hint_group(&key) else {
                return bad("no such hint group");
            };
            py_status(session.set_hint(group, text.as_deref()))
        }
        op::SET_TEXT_CUT => {
            let Some(cut) = u32::try_from(a)
                .ok()
                .and_then(|c| text_cut_from_code(c).ok())
            else {
                return bad("text cut");
            };
            session.set_text_cut(cut);
            status::OK
        }
        op::SET_LOCAL_TIMEZONE => {
            let Ok(tzif) = decode(|r| Ok(r.opt_bytes()?.map(<[u8]>::to_vec))) else {
                return bad("time zone");
            };
            session.set_local_timezone(tzif);
            status::OK
        }
        op::CALL_LOG => {
            let log = session.call_log();
            output(|o| put_call_log(o, &log));
            status::OK
        }
        op::ENVIRONMENT => {
            let text = session.environment();
            output(|o| put_str(o, &text));
            status::OK
        }
        op::STUBS => {
            let stubs = session.stubs();
            output(|o| put_stubs(o, &stubs));
            status::OK
        }
        op::HOST_MODULES => {
            let modules = session.host_modules();
            output(|o| put_modules(o, &modules));
            status::OK
        }
        op::SET_MODULE_DUNDERS => {
            let Ok((name, file)) = decode(|r| Ok((r.opt_string()?, r.opt_string()?))) else {
                return bad("module dunders");
            };
            py_status(session.set_module_dunders(name.as_deref(), file.as_deref()))
        }
        op::SET_INT_BITS_TEXT | op::SET_GC_STRESS | op::SET_GC_YIELD => {
            if a > 1 {
                return bad("bool");
            }
            let on = a != 0;
            match op_code {
                op::SET_INT_BITS_TEXT => session.set_int_bits_text(on),
                op::SET_GC_STRESS => session.set_gc_stress(on),
                _ => session.set_gc_yield(on),
            }
            status::OK
        }
        op::PENDING => output(|o| session.pending_to_wire(o)),
        op::RELEASE_RESERVED => {
            session.release_reserved();
            status::OK
        }
        op::EXPORT_STATE => {
            let Ok(policy) = u32::try_from(a)
                .map_err(|_| Bad("state policy"))
                .and_then(state_policy_from_code)
            else {
                return bad("state policy");
            };
            let cap = if b == u64::MAX {
                session.limits().memory
            } else {
                b
            };
            match session.export_state(policy, cap) {
                Ok(exp) => {
                    output(|o| put_state_export(o, &exp));
                    status::OK
                }
                Err(e) => state_failure(&e),
            }
        }
        op::IMPORT_STATE => {
            let inp = take_input();
            let rc = match session.import_state(&inp) {
                Ok(()) => status::OK,
                Err(e) => state_failure(&e),
            };
            return_input(inp, true);
            rc
        }
        _ => bad("unknown op"),
    }
}

/// Creates a new session from the options record in the input buffer.
fn session_new(host: &'static HostImports) -> i32 {
    prime_reserve();
    let Ok(o) = decode(get_options) else {
        bad("session options");
        return -2;
    };
    let engine = with_engine(host, |e| e.with_limits(o.limits));
    let id = next_id();
    match Session::new_with(&engine, settings(host, id, &o)) {
        Ok(mut session) => {
            session.set_host_args(o.host_args);
            session.set_last_expr_value(o.last_expr_value);
            if let Some(t) = o.text_limit {
                session.set_text_limit(t);
            }
            session.set_direct_views(o.direct_views);
            push(id, session)
        }
        Err(e) => {
            output(|out| put_exception(out, &e));
            -1
        }
    }
}

/// Restores a session from the options record and snapshot image in the input buffer.
fn session_restore(host: &'static HostImports) -> i32 {
    prime_reserve();
    let id = next_id();
    let inp = take_input();
    let restored = {
        let mut r = Reader::new(&inp);
        get_options(&mut r).map(|o| {
            let engine = with_engine(host, |e| e.with_limits(o.limits));
            let res = engine.restore_with(r.rest(), settings(host, id, &o));
            (o.direct_views, res)
        })
    };
    // The image is in the session now.
    return_input(inp, true);
    match restored {
        Err(_) => {
            bad("restore options");
            -2
        }
        Ok((direct_views, Ok(mut session))) => {
            session.set_direct_views(direct_views);
            push(id, session)
        }
        Ok((_, Err(e))) => {
            snapshot_failure(&e);
            -1
        }
    }
}

/// Captures idle session `s` as an instance-local template.
fn template_capture(host: &'static HostImports, s: u32) -> i32 {
    SESSIONS.with_borrow_mut(|all| {
        let Some(session) = all.get_mut(s as usize).and_then(Option::as_deref_mut) else {
            bad("no such session");
            return -2;
        };
        let engine = with_engine(host, |e| e.with_limits(session.limits()));
        match SessionTemplate::capture(&engine, session) {
            Ok(template) => TEMPLATES.with_borrow_mut(|all| {
                let id = vacant(all);
                insert(all, id, template);
                i32::try_from(id).unwrap_or(-2)
            }),
            Err(e) => {
                snapshot_failure(&e);
                -1
            }
        }
    })
}

/// Instantiates template `t` with host settings from the input buffer.
fn template_instantiate(host: &'static HostImports, t: u32) -> i32 {
    let Ok(o) = decode(get_options) else {
        bad("template options");
        return -2;
    };
    TEMPLATES.with_borrow(|all| {
        let Some(template) = all.get(t as usize).and_then(Option::as_ref) else {
            bad("no such template");
            return -2;
        };
        let id = next_id();
        match template.instantiate_with(settings(host, id, &o)) {
            Ok(mut session) => {
                session.set_direct_views(o.direct_views);
                push(id, session)
            }
            Err(e) => {
                snapshot_failure(&e);
                -1
            }
        }
    })
}

/// Arms engine fault-injection hook (`test-hooks` feature only).
fn test_panic(op_kind: u32) -> u32 {
    #[cfg(feature = "test-hooks")]
    {
        let name = match op_kind {
            0 => "start",
            1 => "resume",
            2 => "snapshot",
            _ => "restore",
        };
        micro_monty::test_hooks::panic_next(name);
        status::OK
    }
    #[cfg(not(feature = "test-hooks"))]
    {
        let _ = op_kind;
        bad("test-hooks disabled")
    }
}

/// Reserves a `str` or `bytes` block in session `s`'s heap. Returns
/// `(handle << 32) | ptr` on success, or `u64::MAX` on error with
/// `[status_u8, payload...]` written to `OUTPUT`.
#[inline(never)]
#[allow(
    clippy::cast_possible_truncation,
    reason = "status codes fit in u8; len checked <= u32::MAX"
)]
fn reserve_buf(s: u32, byte_len: u64, is_str: bool) -> u64 {
    let Ok(len32) = u32::try_from(byte_len) else {
        return set_reserve_oom();
    };
    SESSIONS.with_borrow_mut(|all| {
        let bad_msg = if let Some(session) = all.get_mut(s as usize).and_then(Option::as_deref_mut)
        {
            match session.reserve_buf(len32 as usize, is_str) {
                Ok((handle, ptr)) => return (u64::from(handle) << 32) | u64::from(ptr),
                Err(ReserveErr::OutOfMemory) => return set_reserve_oom(),
                Err(ReserveErr::InvalidPhase) => "invalid phase",
                Err(ReserveErr::Poisoned(e)) => {
                    let mut o = begin_output();
                    put_u8(&mut o, status::PY_ERROR as u8);
                    put_exception(&mut o, &e);
                    end_output(o);
                    return u64::MAX;
                }
            }
        } else {
            "no such session"
        };
        let mut o = begin_output();
        put_u8(&mut o, status::BAD_REQUEST as u8);
        put_str(&mut o, bad_msg);
        end_output(o);
        u64::MAX
    })
}
