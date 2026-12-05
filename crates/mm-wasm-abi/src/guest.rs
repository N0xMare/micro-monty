//! Guest-side runtime state and export implementations for `mm-wasm-guest`.
//!
//! Kept in `mm-wasm-abi` (compiled at `opt-level = "z"`) with `#[inline(never)]`
//! entrypoints so `mm-wasm-guest`'s opt-3 `cdylib` root crate stays thin
//! trampolines and does not absorb boundary glue or emit duplicate opt-3
//! `drop_glue` copies for `Session`, `HostValue`, `HostModule`, and `Progress`.

use std::cell::{OnceCell, RefCell};

use micro_monty::{
    Engine, EngineConfig, Progress, Session, SessionSettings, SessionTemplate, SnapshotError,
    Stream, TextCut, ZoneSource,
};

use crate::{
    Bad, Reader, SessionOptions, event, get_module, get_options, get_resume, hint_group,
    phase_code, put_call_log, put_compile_error, put_define_error, put_exception,
    put_function_refs, put_modules, put_progress, put_resume_error, put_snapshot_error, put_str,
    put_stubs, status, text_cut_from_code,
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

thread_local! {
    static ENGINE: OnceCell<Engine> = const { OnceCell::new() };
    static SESSIONS: RefCell<Vec<Option<Box<Session>>>> = const { RefCell::new(Vec::new()) };
    static TEMPLATES: RefCell<Vec<Option<SessionTemplate>>> = const { RefCell::new(Vec::new()) };
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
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

fn input<T>(f: impl FnOnce(&[u8]) -> T) -> T {
    INPUT.with_borrow(|i| f(i))
}

/// Decodes the input with `f`.
fn decode<T>(f: impl FnOnce(&mut Reader<'_>) -> Result<T, Bad>) -> Result<T, Bad> {
    input(|i| f(&mut Reader::new(i)))
}

/// Capacity the input and output buffers keep between calls. A larger
/// one (a snapshot image, a restored one, a long value) is freed once it
/// has been read, so the heap can reuse its memory: linear memory never
/// shrinks, and a kept image would add to every later peak.
const KEEP: usize = 64 << 10;

/// `buf`, emptied, keeping at most [`KEEP`] (or `want`) bytes of capacity.
fn recycle(buf: &mut Vec<u8>, want: usize) {
    if buf.capacity() > KEEP.max(want) {
        *buf = Vec::new();
    } else {
        buf.clear();
    }
}

/// Replaces the output with what `f` writes.
fn output(f: impl FnOnce(&mut Vec<u8>)) {
    OUTPUT.with_borrow_mut(|o| {
        recycle(o, 0);
        f(o);
    });
}

#[inline(never)] // Share error output across the ABI exports.
fn bad(what: &str) -> u32 {
    output(|o| put_str(o, what));
    status::BAD_REQUEST
}

fn with_session(s: u32, f: impl FnOnce(&mut Session) -> u32) -> u32 {
    SESSIONS.with_borrow_mut(
        |all| match all.get_mut(s as usize).and_then(Option::as_deref_mut) {
            Some(session) => f(session),
            None => bad("no such session"),
        },
    )
}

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
    let mut buf = vec![0u8; 4096];
    let ask = |buf: &mut Vec<u8>| {
        let n = (host.zone)(id, key, buf);
        usize::try_from(n).ok()
    };
    let n = ask(&mut buf)?;
    if n > buf.len() {
        buf.resize(n, 0);
        if ask(&mut buf)? != n {
            return None;
        }
    }
    buf.truncate(n);
    Some(buf)
}

/// The host-side settings of session `id`, new or restored.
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

/// Reports `progress` into the output buffer and returns its event code.
fn report(progress: &Progress) -> u32 {
    let mut code = 0;
    output(|o| code = put_progress(o, progress));
    code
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

fn query(s: u32, f: impl FnOnce(&Session) -> u64) -> u64 {
    SESSIONS.with_borrow(|all| {
        all.get(s as usize)
            .and_then(Option::as_deref)
            .map_or(u64::MAX, f)
    })
}

/// Writes the 32-byte snapshot build id to the output buffer.
#[inline(never)]
#[must_use]
pub fn build_id() -> u32 {
    output(|o| o.extend_from_slice(micro_monty::build_id()));
    status::OK
}

/// Sizes the input buffer to `len` bytes and returns its address.
#[inline(never)]
#[must_use]
pub fn resize_input(len: u32) -> u32 {
    INPUT.with_borrow_mut(|i| {
        recycle(i, len as usize);
        i.resize(len as usize, 0);
        address(i.as_ptr())
    })
}

/// Returns `address << 32 | length` for the output buffer.
#[inline(never)]
#[must_use]
pub fn output_span() -> u64 {
    OUTPUT.with_borrow(|o| (u64::from(address(o.as_ptr())) << 32) | o.len() as u64)
}

/// Creates a new session from the options record in the input buffer.
#[inline(never)]
#[must_use]
pub fn session_new(host: &'static HostImports) -> i32 {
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
            push(id, session)
        }
        Err(e) => {
            output(|out| put_exception(out, &e));
            -1
        }
    }
}

/// Restores a session from the options record and snapshot image in the input buffer.
#[inline(never)]
#[must_use]
pub fn session_restore(host: &'static HostImports) -> i32 {
    let id = next_id();
    let restored = input(|i| {
        let mut r = Reader::new(i);
        let o = get_options(&mut r)?;
        let engine = with_engine(host, |e| e.with_limits(o.limits));
        Ok::<_, Bad>(engine.restore_with(r.rest(), settings(host, id, &o)))
    });
    // The image is in the session now.
    INPUT.with_borrow_mut(|i| recycle(i, 0));
    match restored {
        Err(_) => {
            bad("restore options");
            -2
        }
        Ok(Ok(session)) => push(id, session),
        Ok(Err(e)) => {
            snapshot_failure(&e);
            -1
        }
    }
}

/// Drops session `s` and its heap.
#[inline(never)]
#[must_use]
pub fn session_drop(s: u32) -> u32 {
    SESSIONS.with_borrow_mut(|all| match all.get_mut(s as usize) {
        Some(slot @ Some(_)) => {
            *slot = None;
            status::OK
        }
        _ => bad("no such session"),
    })
}

/// Defines the `HostModule` encoded in the input buffer on session `s`.
#[inline(never)]
#[must_use]
pub fn define(s: u32) -> u32 {
    let Ok(module) = decode(get_module) else {
        return bad("host module");
    };
    with_session(s, |session| match session.define(&module) {
        Ok(refs) => {
            output(|o| put_function_refs(o, &refs));
            status::OK
        }
        Err(e) => {
            output(|o| put_define_error(o, &e));
            status::DEFINE_ERROR
        }
    })
}

/// Compiles and starts the `(filename, source)` pair in the input buffer.
#[inline(never)]
#[must_use]
pub fn start(s: u32) -> u32 {
    let Ok((filename, source)) = decode(|r| Ok((r.string()?, r.string()?))) else {
        return bad("filename and source");
    };
    // Charged to the session's memory limit (`Session::compile`).
    with_session(s, |session| match session.compile(&source, &filename) {
        Ok(code) => report(&session.start(&code)),
        Err(e) => {
            output(|o| put_compile_error(o, &e));
            event::COMPILE_ERROR
        }
    })
}

/// Resumes session `s` with the `Resume` encoded in the input buffer.
#[inline(never)]
#[must_use]
pub fn resume(s: u32) -> u32 {
    let Ok(resume) = decode(get_resume) else {
        return bad("resume");
    };
    with_session(s, |session| match session.resume(resume) {
        Ok(progress) => report(&progress),
        Err(e) => {
            output(|o| put_resume_error(o, &e));
            event::RESUME_ERROR
        }
    })
}

/// Cancels any stopped cell in session `s`.
#[inline(never)]
#[must_use]
pub fn cancel(s: u32) -> u32 {
    with_session(s, |session| u32::from(session.cancel()))
}

/// Resets session `s`.
#[inline(never)]
#[must_use]
pub fn reset(s: u32) -> u32 {
    with_session(s, |session| py_status(session.reset()))
}

/// Captures idle session `s` as an instance-local template.
#[inline(never)]
#[must_use]
pub fn template_capture(host: &'static HostImports, s: u32) -> i32 {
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
#[inline(never)]
#[must_use]
pub fn template_instantiate(host: &'static HostImports, t: u32) -> i32 {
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
            Ok(session) => push(id, session),
            Err(e) => {
                snapshot_failure(&e);
                -1
            }
        }
    })
}

/// Replaces Python state of session `s` from template `t`.
#[inline(never)]
#[must_use]
pub fn reset_to(s: u32, t: u32) -> u32 {
    with_session(s, |session| {
        TEMPLATES.with_borrow(|all| {
            let Some(template) = all.get(t as usize).and_then(Option::as_ref) else {
                return bad("no such template");
            };
            match session.reset_to(template) {
                Ok(()) => status::OK,
                Err(e) => snapshot_failure(&e),
            }
        })
    })
}

/// Drops instance-local template `t`.
#[inline(never)]
#[must_use]
pub fn template_drop(t: u32) -> u32 {
    TEMPLATES.with_borrow_mut(|all| match all.get_mut(t as usize).and_then(Option::take) {
        Some(_) => status::OK,
        None => bad("no such template"),
    })
}

/// Marks setup done on session `s`.
#[inline(never)]
#[must_use]
pub fn setup_done(s: u32) -> u32 {
    with_session(s, |session| {
        session.setup_done();
        status::OK
    })
}

/// Snapshots session `s` into the output buffer.
#[inline(never)]
#[must_use]
pub fn snapshot(s: u32, max_bytes: u64) -> u32 {
    with_session(s, |session| {
        let result = if max_bytes == u64::MAX {
            session.snapshot()
        } else {
            session.snapshot_with_limit(max_bytes)
        };
        match result {
            Ok(image) => {
                // Freed by the next call that writes output.
                OUTPUT.with_borrow_mut(|o| *o = image);
                status::OK
            }
            Err(e) => snapshot_failure(&e),
        }
    })
}

/// Sets per-step fuel on session `s`.
#[inline(never)]
#[must_use]
pub fn set_fuel(s: u32, fuel: u64) -> u32 {
    with_session(s, |session| {
        session.set_fuel(Some(fuel).filter(|f| *f != u64::MAX));
        status::OK
    })
}

/// Sets cumulative fuel cap on session `s`.
#[inline(never)]
#[must_use]
pub fn set_fuel_total(s: u32, total: u64) -> u32 {
    with_session(s, |session| {
        session.set_fuel_total(Some(total).filter(|t| *t != u64::MAX));
        status::OK
    })
}

/// Returns cumulative fuel cap on session `s`.
#[inline(never)]
#[must_use]
pub fn fuel_total(s: u32) -> u64 {
    query(s, |session| session.fuel_total().unwrap_or(u64::MAX))
}

/// Returns the phase code of session `s`.
#[inline(never)]
#[must_use]
pub fn phase(s: u32) -> u32 {
    with_session(s, |session| phase_code(session.phase()))
}

/// Reports the pending stop of session `s` into the output buffer.
#[inline(never)]
#[must_use]
pub fn pending(s: u32) -> u32 {
    with_session(s, |session| {
        let p = session.pending().unwrap_or(Progress::Complete(None));
        report(&p)
    })
}

/// Returns remaining per-step fuel on session `s`.
#[inline(never)]
#[must_use]
pub fn fuel(s: u32) -> u64 {
    query(s, |session| session.fuel().unwrap_or(u64::MAX))
}

/// Returns fuel wanted by the last parked step on session `s`.
#[inline(never)]
#[must_use]
pub fn fuel_wanted(s: u32) -> u64 {
    query(s, Session::fuel_wanted)
}

/// Sets or clears a one-shot deadline on session `s`.
#[inline(never)]
#[must_use]
pub fn set_deadline(host: &'static HostImports, s: u32, ns: u64) -> u32 {
    with_session(s, |session| {
        if ns == u64::MAX {
            session.set_deadline(None);
        } else {
            session.set_deadline_with(
                Box::new(move || (host.now_ns)(s).max(0).cast_unsigned()),
                ns,
            );
        }
        status::OK
    })
}

/// Sets or clears a hint override on session `s`.
#[inline(never)]
#[must_use]
pub fn set_hint(s: u32) -> u32 {
    let Ok((key, text)) = decode(|r| Ok((r.string()?, r.opt_string()?))) else {
        return bad("hint");
    };
    let Some(group) = hint_group(&key) else {
        return bad("no such hint group");
    };
    with_session(s, |session| {
        py_status(session.set_hint(group, text.as_deref()))
    })
}

/// Sets the text cut policy on session `s`.
#[inline(never)]
#[must_use]
pub fn set_text_cut(s: u32, cut: u32) -> u32 {
    let Ok(cut): Result<TextCut, _> = text_cut_from_code(cut) else {
        return bad("text cut");
    };
    with_session(s, |session| {
        session.set_text_cut(cut);
        status::OK
    })
}

/// Sets or clears the local timezone `TZif` bytes on session `s`.
#[inline(never)]
#[must_use]
pub fn set_local_timezone(s: u32) -> u32 {
    let Ok(tzif) = decode(|r| Ok(r.opt_bytes()?.map(<[u8]>::to_vec))) else {
        return bad("time zone");
    };
    with_session(s, |session| {
        session.set_local_timezone(tzif);
        status::OK
    })
}

/// Encodes `Session::call_log` into the output buffer.
#[inline(never)]
#[must_use]
pub fn call_log(s: u32) -> u32 {
    with_session(s, |session| {
        let log = session.call_log();
        output(|o| put_call_log(o, &log));
        status::OK
    })
}

/// Encodes `Session::environment` into the output buffer.
#[inline(never)]
#[must_use]
pub fn environment(s: u32) -> u32 {
    with_session(s, |session| {
        let text = session.environment();
        output(|o| put_str(o, &text));
        status::OK
    })
}

/// Encodes `Session::stubs` into the output buffer.
#[inline(never)]
#[must_use]
pub fn stubs(s: u32) -> u32 {
    with_session(s, |session| {
        let stubs = session.stubs();
        output(|o| put_stubs(o, &stubs));
        status::OK
    })
}

/// Encodes `Session::host_modules` into the output buffer.
#[inline(never)]
#[must_use]
pub fn host_modules(s: u32) -> u32 {
    with_session(s, |session| {
        let modules = session.host_modules();
        output(|o| put_modules(o, &modules));
        status::OK
    })
}

/// Sets `__name__` and `__file__` on session `s`.
#[inline(never)]
#[must_use]
pub fn set_module_dunders(s: u32) -> u32 {
    let Ok((name, file)) = decode(|r| Ok((r.opt_string()?, r.opt_string()?))) else {
        return bad("module dunders");
    };
    with_session(s, |session| {
        py_status(session.set_module_dunders(name.as_deref(), file.as_deref()))
    })
}

/// Toggles `Session::set_int_bits_text`.
#[inline(never)]
#[must_use]
pub fn set_int_bits_text(s: u32, on: u32) -> u32 {
    with_session(s, |session| {
        session.set_int_bits_text(on != 0);
        status::OK
    })
}

/// Toggles `Session::set_gc_stress`.
#[inline(never)]
#[must_use]
pub fn set_gc_stress(s: u32, on: u32) -> u32 {
    with_session(s, |session| {
        session.set_gc_stress(on != 0);
        status::OK
    })
}

/// Toggles `Session::set_gc_yield`.
#[inline(never)]
#[must_use]
pub fn set_gc_yield(s: u32, on: u32) -> u32 {
    with_session(s, |session| {
        session.set_gc_yield(on != 0);
        status::OK
    })
}
