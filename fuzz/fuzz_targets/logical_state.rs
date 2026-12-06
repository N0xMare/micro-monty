//! Idle logical snapshot (`MMSTATE\0\x01`, `Session::export_state` /
//! `Session::import_state`) fuzz target: raw/mutated wire bytes, sabotaged
//! builtins/stdlib sessions, tight memory/fuel limits, atomic rollback on
//! error, and byte-stable canonical re-export on accepted payloads.
//!
//! ```bash
//! cd fuzz && cargo +nightly fuzz run logical_state
//! ```

#![no_main]

#[path = "logical_state_input.rs"]
mod input;

libfuzzer_sys::fuzz_target!(|data: &[u8]| input::run(data));
