//! micro-monty as a wasm module speaking `mm-wasm` (`mm_wasm_abi`,
//! docs/spec.md §10.3). The same source builds for
//! `wasm32-unknown-unknown` and `wasm32-wasip1`: the guest reads no WASI
//! clock, randomness or files, only its `mm_host` imports.
//!
//! ABI v6 exposes 4 required exports (`memory`, `mm_abi_version`, `mm_input`,
//! `mm_call`). Variable-size inputs go through `mm_input(len)` (fallible;
//! returns `0` on out-of-memory), operations dispatch through
//! `mm_call(op, id, a, b)`, and outputs are located via `mm_call(OP_OUTPUT, ...)`.
//! All export bodies live in `mm-wasm-abi::guest` (`opt-level = "z"`) behind
//! `#[inline(never)]` so this `cdylib` root crate (compiled at opt-3 for fat
//! LTO) stays 3 thin trampolines and does not absorb cold ABI glue or opt-3
//! drop glue. The only `unsafe` syntax is the import block ([`host`]) and the
//! exports' `#[unsafe(no_mangle)]` ([`exports`]), the exception docs/spec.md §5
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

/// The 3 function exports (`memory` is the 4th required export).
#[allow(
    unsafe_code,
    reason = "`#[unsafe(no_mangle)]` on the exports; docs/spec.md §5"
)]
pub mod exports {
    use mm_wasm_abi::{ABI_VERSION, guest};

    use super::HOST;

    /// The interface version (`6`).
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_abi_version() -> u32 {
        ABI_VERSION
    }

    /// Sizes the input buffer to `len` bytes; returns a non-zero address, or
    /// `0` on out-of-memory.
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_input(len: u32) -> u32 {
        guest::resize_input(len)
    }

    /// Unified operation dispatcher (`mm_wasm_abi::op`).
    #[unsafe(no_mangle)]
    pub extern "C" fn mm_call(op: u32, id: u32, a: u64, b: u64) -> u64 {
        guest::call(&HOST, op, id, a, b)
    }
}
