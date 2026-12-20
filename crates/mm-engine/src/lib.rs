//! The micro-monty VM and builtins.
//!
//! An internal crate of [micro-monty](https://crates.io/crates/micro-monty),
//! published only because the facade depends on it: its API has no semver
//! guarantees and changes with every release. Depend on `micro-monty`.
//!
//! Owns execution: the dispatch loop, frames on the arena frame stack, the call
//! protocol, exceptions and tracebacks, generators and coroutines, the async
//! scheduler, inline caches, fuel and deadlines, host-call suspension and
//! pause-anywhere parking. Builtin functions and types are static tables with
//! one calling convention.
//!
//! Engine invariant: the Rust stack never holds two dispatch loops. Builtins
//! that can reach user code take a native fast path for builtin-typed data and
//! hand off to prelude bytecode otherwise, so every safepoint can pause.
//!
//! See `docs/spec.md` §8.

#![no_std]
// Shipped builds only (docs/spec.md §6): `cargo xtask size`/`wasm` pass
// `--cfg mm_shipped` with `RUSTC_BOOTSTRAP=1`; stable in Rust 1.101.
#![cfg_attr(mm_shipped, feature(optimize_attribute))]
#![allow(clippy::doc_markdown, reason = "the docs name CPython in prose")]
#![allow(
    clippy::missing_errors_doc,
    reason = "every fallible function raises a Python exception held by the VM"
)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_lossless,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "Python numeric semantics need deliberate conversions between i64, u64 and f64"
)]
#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    reason = "numeric code follows CPython's names (v, w, x, y, q, r)"
)]
#![allow(
    clippy::too_many_lines,
    reason = "the dispatch loop and CPython ports read best unsplit"
)]
#![allow(
    clippy::float_cmp,
    reason = "Python float equality is exact IEEE comparison"
)]
#![allow(
    clippy::must_use_candidate,
    clippy::return_self_not_must_use,
    clippy::trivially_copy_pass_by_ref,
    reason = "internal engine API consumed by mm-natives and micro-monty"
)]

/// A hash of what an image's meaning rests on in this crate's sources (the
/// VM-section codec, and every `const` and `#[repr]` item: object, frame,
/// continuation and native-step layouts; comments and blank space left
/// out), part of the snapshot build id (`micro_monty::build_id`,
/// docs/spec.md §9.3; see the build script).
pub(crate) const LAYOUT_HASH: u64 = include!(concat!(env!("OUT_DIR"), "/layout_hash.rs"));

extern crate alloc;

// Engine snapshot tests park and corrupt live byte jobs. Compile their real
// natives against this test VM (a dev-dependency would link a second Vm).
#[cfg(test)]
extern crate self as mm_engine;
#[cfg(all(test, feature = "binascii"))]
#[allow(dead_code, reason = "only the byte job paths run in engine tests")]
#[path = "../../mm-natives/src/binascii.rs"]
mod binascii;
#[cfg(test)]
#[allow(dead_code, reason = "only the byte job paths run in engine tests")]
#[path = "../../mm-natives/src/bytesmod.rs"]
mod bytesmod;
#[cfg(all(test, feature = "hashlib"))]
#[allow(dead_code, reason = "only the byte job paths run in engine tests")]
#[path = "../../mm-natives/src/hashlib.rs"]
mod hashlib;
#[cfg(all(test, feature = "struct"))]
#[allow(dead_code, reason = "only the byte job paths run in engine tests")]
#[path = "../../mm-natives/src/structmod.rs"]
mod structmod;
#[cfg(all(test, feature = "unicodedata"))]
#[allow(dead_code, reason = "only the byte job paths run in engine tests")]
#[path = "../../mm-natives/src/unicodedata.rs"]
mod unicodedata;

mod aio;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod bigint;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod builtins;
mod bytearray;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod bytes;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod class;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod cont;
mod dict;
mod dunder;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod exc;
mod generator;
mod hints;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod host;
mod interp;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod intops;
#[cfg(feature = "json")]
mod json;
mod lifecycle;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod mmmod;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod modules;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod nstep;
#[doc(hidden)]
pub mod numtext;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod ops;
mod percent;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod prelude;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod scratch;
mod set;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod snapshot;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod strmeth;
pub mod text;
pub mod types;
#[doc(hidden)]
#[allow(
    rustdoc::private_intra_doc_links,
    reason = "doc(hidden) internal module for mm-natives"
)]
pub mod vm;
mod walk;

pub use aio::FutureStatus;
pub use hints::HintGroup;
pub use lifecycle::Counters;
pub use modules::{BUNDLED, is_bundled};

#[doc(hidden)]
pub use builtins::{COLD_MASK, HOT_FUNCS, NATIVE_COUNT, NativeFn, native_index};
pub use builtins::{Native, find_method, method_names, native};
pub use host::{
    CallStatus, HostArgs, HostBindParam, HostBinding, HostCall, HostCheck, HostClass,
    HostDefinition, HostError, HostErrorKind, HostException, HostModule, HostParam, HostSignature,
    HostValue, MAX_HOST_DEPTH, ParamKind, Unconverted,
};
#[doc(hidden)]
pub use host::{HostCallHook, HostConv, HostWire, ReservedBuf, ReservedKind};
pub use prelude::{PRELUDE_CHUNKS, PRELUDE_UNITS, prelude_programs};
pub use snapshot::{NotAtSafepoint, SnapError, build_fingerprint, put_host_value, read_host_value};
pub use vm::{
    CallArgs, Clock, DecodedModule, Entropy, Exit, ModuleCache, Output, Packing, ParkPoll,
    ParkReason, PreludeChunk, Raised, StdModule, Stopped, Stream, Vm, VmConfig, WallClock,
    ZoneSource, decoder_headers,
};
#[doc(hidden)]
pub use vm::{ColdHooks, NativeBundle};
