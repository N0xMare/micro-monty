//! micro-monty as a wasm module speaking `mm-wasm` (`mm_wasm_abi`,
//! docs/spec.md §10.3). The same source builds for
//! `wasm32-unknown-unknown` and `wasm32-wasip1`: the guest reads no WASI
//! clock, randomness or files, only its `mm_host` imports.
//!
//! Variable-size data goes through two guest-owned buffers in
//! [`mm_wasm_abi::guest`]: the host sizes the input with `mm_input(len)`
//! and writes it, then calls an export; the export leaves its payload in
//! the output, which `mm_output()` locates. The export bodies live in
//! `mm-wasm-abi` (`opt-level = "z"`) behind `#[inline(never)]` so this
//! `cdylib` root crate (compiled at opt-3 for fat LTO) stays thin
//! trampolines and does not absorb cold ABI glue or opt-3 drop glue. The
//! only `unsafe` syntax is the import block ([`host`]) and the exports'
//! `#[unsafe(no_mangle)]` ([`exports`]), the exception docs/spec.md §5
//! records for this crate.
//!
//! On other targets the imports are stubs, so the workspace's tests and
//! clippy cover the crate; only a wasm build is a usable guest.

use mm_wasm_abi::guest::HostImports;

// std's allocator without its per-site checks (crates/mm-wasm-alloc,
// docs/user-guide.md); optional for embedders.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[global_allocator]
static ALLOCATOR: mm_wasm_alloc::Allocator = mm_wasm_alloc::Allocator::new();

/// The `mm_host` imports (`mm_wasm_abi::import`).
#[cfg(target_family = "wasm")]
#[allow(unsafe_code, reason = "the import block; docs/spec.md §5")]
mod host {
    #[link(wasm_import_module = "mm_host")]
    unsafe extern "C" {
        /// The host's monotonic clock in nanoseconds (deadlines).
        pub safe fn now_ns(session: u32) -> i64;
        /// Non-zero when the host has requested `session` to park.
        pub safe fn park_poll(session: u32) -> u32;
        /// Seconds since the Unix epoch (`time.time()`).
        pub safe fn wall_clock(session: u32) -> f64;
        /// Fills `len` bytes at `ptr` with randomness.
        pub safe fn entropy(session: u32, ptr: *mut u8, len: usize);
        /// Output in production order; `stream` 0 stdout, 1 stderr.
        pub safe fn output(session: u32, stream: u32, ptr: *const u8, len: usize);
        /// Zone `key`'s `TZif` data: its length (written when it fits in
        /// `cap`), or -1.
        pub safe fn zone(
            session: u32,
            key: *const u8,
            key_len: usize,
            buf: *mut u8,
            cap: usize,
        ) -> i64;
    }

    // The bundle guest's one extra import (docs/spec.md §10.3).
    #[cfg(feature = "host-bundle")]
    #[link(wasm_import_module = "mm_host")]
    unsafe extern "C" {
        /// Copies `len` bytes from `offset` of bundle `region` to `ptr`:
        /// 1 if it could.
        pub safe fn bundle_read(region: u32, offset: u32, ptr: *mut u8, len: usize) -> u32;
    }
}

/// Stubs, so the crate builds (and is checked) on other targets.
#[cfg(not(target_family = "wasm"))]
mod host {
    pub fn now_ns(_: u32) -> i64 {
        0
    }
    pub fn park_poll(_: u32) -> u32 {
        0
    }
    pub fn wall_clock(_: u32) -> f64 {
        0.0
    }
    pub fn entropy(_: u32, _: *mut u8, _: usize) {}
    pub fn output(_: u32, _: u32, _: *const u8, _: usize) {}
    pub fn zone(_: u32, _: *const u8, _: usize, _: *mut u8, _: usize) -> i64 {
        -1
    }
    #[cfg(feature = "host-bundle")]
    pub fn bundle_read(_: u32, _: u32, _: *mut u8, _: usize) -> u32 {
        0
    }
}

fn now_ns_fn(session: u32) -> i64 {
    host::now_ns(session)
}

fn park_poll_fn(session: u32) -> u32 {
    host::park_poll(session)
}

fn wall_clock_fn(session: u32) -> f64 {
    host::wall_clock(session)
}

fn entropy_slice(session: u32, buf: &mut [u8]) {
    host::entropy(session, buf.as_mut_ptr(), buf.len());
}

fn output_slice(session: u32, stream: u32, text: &[u8]) {
    host::output(session, stream, text.as_ptr(), text.len());
}

fn zone_slice(session: u32, key: &str, buf: &mut [u8]) -> i64 {
    host::zone(
        session,
        key.as_ptr(),
        key.len(),
        buf.as_mut_ptr(),
        buf.len(),
    )
}

#[cfg(feature = "host-bundle")]
fn bundle_read_slice(region: u32, offset: u32, out: &mut [u8]) -> bool {
    host::bundle_read(region, offset, out.as_mut_ptr(), out.len()) == 1
}

static HOST: HostImports = HostImports {
    now_ns: now_ns_fn,
    park_poll: park_poll_fn,
    wall_clock: wall_clock_fn,
    entropy: entropy_slice,
    output: output_slice,
    zone: zone_slice,
    #[cfg(feature = "host-bundle")]
    bundle_read: bundle_read_slice,
};

/// The exports (`mm_wasm_abi::export` documents each).
#[allow(
    unsafe_code,
    reason = "`#[unsafe(no_mangle)]` on the exports; docs/spec.md §5"
)]
pub mod exports {
    use mm_wasm_abi::{ABI_VERSION, guest};

    use super::HOST;

    /// The interface version.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_abi_version() -> u32 {
        ABI_VERSION
    }

    /// The snapshot build id (32 bytes) in the output.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_build_id() -> u32 {
        guest::build_id()
    }

    /// Sizes the input buffer to `len` bytes; returns its address.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_input(len: u32) -> u32 {
        guest::resize_input(len)
    }

    /// The output buffer: `address << 32 | length`.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_output() -> u64 {
        guest::output_span()
    }

    /// A new session from the options in the input.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_session_new() -> i32 {
        guest::session_new(&HOST)
    }

    /// A session restored from the input: the options record, then the
    /// image.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_session_restore() -> i32 {
        guest::session_restore(&HOST)
    }

    /// Drops session `s` and its heap.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_session_drop(s: u32) -> u32 {
        guest::session_drop(s)
    }

    /// Defines the `HostModule` in the input.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_define(s: u32) -> u32 {
        guest::define(s)
    }

    /// Compiles the input (filename, source) and starts it.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_start(s: u32) -> u32 {
        guest::start(s)
    }

    /// Answers the stop with the `Resume` in the input.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_resume(s: u32) -> u32 {
        guest::resume(s)
    }

    /// `Session::cancel`: 1 if a cell was stopped, else 0.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_cancel(s: u32) -> u32 {
        guest::cancel(s)
    }

    /// `Session::reset`.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_reset(s: u32) -> u32 {
        guest::reset(s)
    }

    /// Captures an idle session as an instance-local template.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_template_capture(s: u32) -> i32 {
        guest::template_capture(&HOST, s)
    }

    /// A new session in the template's state, with host settings from the input.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_template_instantiate(t: u32) -> i32 {
        guest::template_instantiate(&HOST, t)
    }

    /// Replaces Python state while retaining the session's host settings.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_reset_to(s: u32, t: u32) -> u32 {
        guest::reset_to(s, t)
    }

    /// Drops an instance-local template.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_template_drop(t: u32) -> u32 {
        guest::template_drop(t)
    }

    /// `Session::setup_done`.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_setup_done(s: u32) -> u32 {
        guest::setup_done(s)
    }

    /// The session's image in the output; `max_bytes` `u64::MAX` is the
    /// default cap (the memory limit).
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_snapshot(s: u32, max_bytes: u64) -> u32 {
        guest::snapshot(s, max_bytes)
    }

    /// `Session::set_fuel`; `u64::MAX` is unlimited.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_set_fuel(s: u32, fuel: u64) -> u32 {
        guest::set_fuel(s, fuel)
    }

    /// `Session::set_fuel_total`; `u64::MAX` is no cap.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_set_fuel_total(s: u32, total: u64) -> u32 {
        guest::set_fuel_total(s, total)
    }

    /// `Session::fuel_total`; `u64::MAX` is no cap (or no such session).
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_fuel_total(s: u32) -> u64 {
        guest::fuel_total(s)
    }

    /// `Session::phase` (`mm_wasm_abi::phase`).
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_phase(s: u32) -> u32 {
        guest::phase(s)
    }

    /// `Session::pending`, as the event that reported the stop; `COMPLETE`
    /// without a completion between cells.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_pending(s: u32) -> u32 {
        guest::pending(s)
    }

    /// `Session::fuel`; `u64::MAX` is unlimited (or no such session).
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_fuel(s: u32) -> u64 {
        guest::fuel(s)
    }

    /// `Session::fuel_wanted` (`u64::MAX`: no such session).
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_fuel_wanted(s: u32) -> u64 {
        guest::fuel_wanted(s)
    }

    /// A deadline on `mm_host.now_ns` (`u64::MAX` clears it). One-shot,
    /// as `Session::set_deadline`.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_set_deadline(s: u32, ns: u64) -> u32 {
        guest::set_deadline(&HOST, s, ns)
    }

    /// `Session::set_hint` from the input: the group's key, then an
    /// optional text.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_set_hint(s: u32) -> u32 {
        guest::set_hint(s)
    }

    /// `Session::set_text_cut` (`mm_wasm_abi::text_cut`).
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_set_text_cut(s: u32, cut: u32) -> u32 {
        guest::set_text_cut(s, cut)
    }

    /// `Session::set_local_timezone` from the input (optional `TZif` bytes).
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_set_local_timezone(s: u32) -> u32 {
        guest::set_local_timezone(s)
    }

    /// `Session::call_log` in the output.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_call_log(s: u32) -> u32 {
        guest::call_log(s)
    }

    /// `Engine::environment` for the session's engine, in the output.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_environment(s: u32) -> u32 {
        guest::environment(s)
    }

    /// `Session::stubs` in the output.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_stubs(s: u32) -> u32 {
        guest::stubs(s)
    }

    /// `Session::host_modules` in the output.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_host_modules(s: u32) -> u32 {
        guest::host_modules(s)
    }

    /// `Session::set_module_dunders` from the input: optional `__name__`,
    /// then optional `__file__`.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_set_module_dunders(s: u32) -> u32 {
        guest::set_module_dunders(s)
    }

    /// `Session::set_int_bits_text`.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_set_int_bits_text(s: u32, on: u32) -> u32 {
        guest::set_int_bits_text(s, on)
    }

    /// `Session::set_gc_stress`.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_set_gc_stress(s: u32, on: u32) -> u32 {
        guest::set_gc_stress(s, on)
    }

    /// `Session::set_gc_yield`.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_set_gc_yield(s: u32, on: u32) -> u32 {
        guest::set_gc_yield(s, on)
    }

    /// Fault injection: the next `start` (0), `resume` (1), `snapshot` (2)
    /// or `restore` (3) panics inside the engine.
    #[cfg(feature = "test-hooks")]
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_test_panic(op: u32) -> u32 {
        let op = match op {
            0 => "start",
            1 => "resume",
            2 => "snapshot",
            _ => "restore",
        };
        micro_monty::test_hooks::panic_next(op);
        mm_wasm_abi::status::OK
    }
}
