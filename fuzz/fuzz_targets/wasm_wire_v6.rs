//! ABI v6 wire-streaming, `DIRECT_VIEWS`, `OP_RESERVE_*` / `RESERVED_HANDLE`,
//! and `export_state`/`import_state` state-machine fuzz target.
//!
//! ```bash
//! cd fuzz && cargo +nightly fuzz run wasm_wire_v6
//! ```

#![no_main]

#[path = "wasm_wire_v6_input.rs"]
mod input;

libfuzzer_sys::fuzz_target!(|data: &[u8]| input::run(data));
