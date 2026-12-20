//! The memory limit bounds the process (docs/spec.md §11): source run in
//! a session with `Limits::memory = 8 MiB` must keep the Rust heap's
//! high-water within `K × limit + C`, and compiling it within
//! `COMPILE_K` bytes per source byte (`memory_meter.rs`). A failure is a
//! native allocation the guest can size that the limit does not admit.
//! Fuel bounds the collections the cell runs too: at most
//! `4 + fuel / 4096`, so a guest cannot have full collections run for
//! next to no fuel (a raise at the wall that caught its `MemoryError` ran
//! one per unit, 2.4 ms each at this limit [M]); every collection the
//! guest causes is charged a unit per 64 bytes of the limit, and the
//! heap's own trigger follows allocation, which is charged.
//!
//! The input is the `parse` target's (`parse_input::source`), with
//! `M = 8388608` defined first (and each idle session's `export_state` /
//! `import_state` is metered under the same limit), or raw `MMSTATE\0` bytes
//! fed directly into `Session::import_state`; seed it with
//! `fuzz/memory_probes/*.py` behind a `#` byte, so each runs as written:
//!
//! ```bash
//! mkdir -p fuzz/corpus/memory_bound
//! for f in fuzz/memory_probes/*.py; do (printf '#'; cat "$f") > "fuzz/corpus/memory_bound/$(basename "$f")"; done
//! cd fuzz && cargo +nightly fuzz run memory_bound -- -rss_limit_mb=4096
//! ```

#![no_main]

#[path = "memory_meter.rs"]
mod memory_meter;
#[path = "parse_input.rs"]
mod parse_input;

use micro_monty::{Engine, EngineConfig, Limits, Session};

#[global_allocator]
static METER: memory_meter::Meter = memory_meter::Meter;

const LIMIT: u64 = 8 << 20;

fn check_state(data: &[u8]) {
    let bytes = data.to_vec();
    let result = std::thread::Builder::new()
        .stack_size(parse_input::STACK)
        .spawn(move || {
            let engine =
                Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(LIMIT)));
            let (_, peak) = memory_meter::high_water(|| {
                let mut s = Session::new(&engine).expect("session");
                let _ = s.import_state(&bytes);
            });
            let bound = memory_meter::Measured::run_bound(LIMIT);
            if peak > bound {
                panic!(
                    "import_state heap {peak} > {bound} (input {} B)",
                    bytes.len()
                );
            }
        })
        .expect("spawn")
        .join();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

fn check(src: String) {
    let result = std::thread::Builder::new()
        .stack_size(parse_input::STACK)
        .spawn(move || {
            let m = memory_meter::measure(&src, LIMIT, 8);
            if let Some(v) = m.violation(LIMIT, src.len()) {
                panic!("{v}\nsource: {src:?}");
            }
            if m.collections > 4 + m.fuel / 4096 {
                panic!(
                    "{} collections for {} fuel ({})\nsource: {src:?}",
                    m.collections, m.fuel, m.outcome
                );
            }
        })
        .expect("spawn")
        .join();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    if data.starts_with(b"MMSTATE\0") {
        check_state(data);
        return;
    }
    if let Some(src) = parse_input::source(data) {
        check(src);
    }
});
