//! Direct `re._exec` / `re._match` bytecode fuzz target (docs/spec.md §12
//! `re`): feeds arbitrary and mutated `bytes` regex programs, subjects,
//! modes/flags, and saved matcher states under tight memory and fuel limits.
//! Nothing may panic or hang; clean Python exceptions and parking are fine.
//!
//! ```bash
//! cd fuzz && cargo +nightly fuzz run re_bytecode
//! ```

#![no_main]

#[path = "re_bytecode_input.rs"]
mod input;

libfuzzer_sys::fuzz_target!(|data: &[u8]| input::run(data));
