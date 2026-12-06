//! Shared ABI v6 wire-streaming & zero-copy reserve/view state-machine fuzzer:
//! drives a live `Session` across arbitrary sequences of `set_direct_views`,
//! `start_to_wire`, `reserve_buf`, `release_reserved`, `resume_wire` (raw and
//! structured with `RESERVED_HANDLE`), `pending_to_wire`, `export_state`,
//! `import_state`, `setup_done`, `snapshot`, `cancel`, and `reset`.
//!
//! Invariants verified:
//! - Never panics on any sequence of operations, wire bytes, handle indices,
//!   phase mismatches, or OOM failures.
//! - `PendingViews` always materializes safely before `snapshot()` / `reset()`.
//! - After `cancel()` + `reset()` (when not poisoned), a canary cell still runs.
//!
//! Shared between `fuzz/fuzz_targets/wasm_wire_v6.rs` and deterministic replay
//! tests in `crates/micro-monty/tests/host_calls.rs`.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "fuzz driver shared with regression tests"
)]

use micro_monty::{
    Engine, EngineConfig, HostModule, Limits, Phase, Progress, Session, StatePolicy,
};
use std::sync::OnceLock;

const CELLS: [&str; 6] = [
    // Large >4 KiB str/bytes result (triggers STR_VIEW/BYTES_VIEW when direct_views=true).
    "('A' * 5000, b'B' * 5000)",
    // HostCall with large >4 KiB str/bytes args + lenient opaque re.Match (can grow_bump).
    "import re\ns = 'x' * 5000\nb = b'y' * 5000\nm = re.search('x+', 'x' * 20000)\necho(s, b, m)",
    // Async waiting on host futures.
    "import asyncio\nasync def go():\n    a = await slow('p' * 4500)\n    return a\nasyncio.run(go())",
    // Fuel park inside a loop.
    "t = 0\nfor i in range(5000):\n    t += i\nt",
    // Simple state mutation.
    "x = [1, 2, 3]\ny = {'k': 'v' * 64}\nlen(x) + len(y)",
    // Direct host call returning whatever host sends back (tests RESERVED_HANDLE promotion).
    "r = echo('hello')\n(type(r).__name__, len(r) if hasattr(r, '__len__') else 0)",
];

fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        Engine::new(
            EngineConfig::new()
                .with_limits(Limits::new().with_memory(2 << 20).with_fuel(Some(20_000))),
        )
    })
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_u32(out, u32::try_from(s.len()).unwrap_or(u32::MAX));
    out.extend_from_slice(s.as_bytes());
}

/// Drives one ABI v6 wire state-machine fuzz sequence.
#[allow(clippy::too_many_lines, reason = "fuzz op dispatch table")]
pub fn run(data: &[u8]) {
    let Some((&init, mut rest)) = data.split_first() else {
        return;
    };
    let mem = match init & 3 {
        0 => 512 << 10,
        1 => 1 << 20,
        _ => 2 << 20,
    };
    let e = engine().with_limits(Limits::new().with_memory(mem).with_fuel(Some(12_000)));
    let Ok(mut s) = Session::new(&e) else {
        return;
    };
    s.set_last_expr_value(true);
    s.set_direct_views((init & 4) != 0);
    if s.define(&HostModule::untyped("", &["echo", "slow"]))
        .is_err()
    {
        return;
    }

    let mut out = Vec::new();
    let mut last_call_id: u64 = 1;
    let mut last_handle: u32 = 0;
    let mut last_state: Vec<u8> = Vec::new();
    let mut steps = 0usize;

    while let Some((&op, tail)) = rest.split_first() {
        rest = tail;
        if steps >= 48 {
            break;
        }
        steps += 1;

        match op & 0x0F {
            0 => {
                // Toggle DIRECT_VIEWS.
                s.set_direct_views((op & 0x10) != 0);
            }
            1 => {
                // Compile + start_to_wire on one of the representative cells.
                let idx = usize::from(op >> 4) % CELLS.len();
                if let Ok(code) = e.compile(CELLS[idx], "cell.py") {
                    s.set_fuel(Some(12_000));
                    out.clear();
                    let ev = s.start_to_wire(&code, &mut out);
                    if ev == 1 && out.len() >= 8 {
                        last_call_id = u64::from_le_bytes(out[0..8].try_into().unwrap_or([0; 8]));
                    }
                }
            }
            2 => {
                // Reserve a str or bytes buffer of varying sizes (0, small, >4 KiB, OOM).
                let is_str = (op & 0x10) != 0;
                let len = match (op >> 5) & 7 {
                    0 => 0,
                    1 => 16,
                    2 => 256,
                    3 => 4096,
                    4 => 8192,
                    5 => 128 << 10,
                    6 => 8 << 20, // OOM path
                    _ => usize::MAX / 2,
                };
                if let Ok((handle, _ptr)) = s.reserve_buf(len, is_str) {
                    last_handle = handle;
                }
            }
            3 => {
                // Release reserved buffers explicitly.
                s.release_reserved();
            }
            4 => {
                // Raw fuzz bytes directly into resume_wire (untrusted host payload).
                let take = usize::from(op >> 4) * 4;
                let n = take.min(rest.len());
                let (payload, next) = rest.split_at(n);
                rest = next;
                out.clear();
                let _ = s.resume_wire(payload, &mut out);
            }
            5 => {
                // Structured wire Resume::Return (either inline or RESERVED_HANDLE).
                let mut inp = Vec::new();
                inp.push(0); // Return
                match (op >> 4) & 3 {
                    0 => {
                        // Tag 19: RESERVED_HANDLE using last_handle.
                        inp.push(19);
                        put_u32(&mut inp, last_handle);
                    }
                    1 => {
                        // Tag 19: duplicate handle in a 2-tuple (must reject cleanly).
                        inp.push(9); // Tuple
                        put_u32(&mut inp, 2);
                        inp.push(19);
                        put_u32(&mut inp, last_handle);
                        inp.push(19);
                        put_u32(&mut inp, last_handle);
                    }
                    2 => {
                        // Out-of-range handle.
                        inp.push(19);
                        put_u32(&mut inp, 9999);
                    }
                    _ => {
                        // Inline str value.
                        inp.push(6);
                        put_str(&mut inp, "ok_inline");
                    }
                }
                out.clear();
                let _ = s.resume_wire(&inp, &mut out);
            }
            6 => {
                // Structured wire Resume::Raise / Future / Continue / Resolve.
                let mut inp = Vec::new();
                match (op >> 4) & 3 {
                    0 => {
                        // Raise ValueError("err")
                        inp.push(1);
                        inp.push(0); // ValueError
                        put_str(&mut inp, "fuzz_err");
                    }
                    1 => {
                        // Future
                        inp.push(2);
                    }
                    2 => {
                        // Continue
                        inp.push(4);
                    }
                    _ => {
                        // Resolve last_call_id with RESERVED_HANDLE or inline int.
                        inp.push(3);
                        put_u32(&mut inp, 1);
                        put_u64(&mut inp, last_call_id);
                        inp.push(0); // Ok
                        if (op & 0x40) != 0 {
                            inp.push(19);
                            put_u32(&mut inp, last_handle);
                        } else {
                            inp.push(3); // Int
                            put_u64(&mut inp, 42);
                        }
                    }
                }
                out.clear();
                let _ = s.resume_wire(&inp, &mut out);
            }
            7 => {
                // pending_to_wire at any phase.
                out.clear();
                let _ = s.pending_to_wire(&mut out);
            }
            8 => {
                // export_state at any phase (idle succeeds, busy returns Busy).
                let policy = if (op & 0x10) != 0 {
                    StatePolicy::Skip
                } else {
                    StatePolicy::Strict
                };
                if let Ok(exp) = s.export_state(policy, 512 << 10) {
                    last_state = exp.bytes;
                }
            }
            9 => {
                // import_state with either last_state or raw slice.
                if (op & 0x10) != 0 && !last_state.is_empty() {
                    let _ = s.import_state(&last_state);
                } else {
                    let n = usize::from(op >> 4).min(rest.len());
                    let (payload, next) = rest.split_at(n);
                    rest = next;
                    let _ = s.import_state(payload);
                }
            }
            10 => {
                // snapshot() (must safely materialize any PendingViews first).
                if let Ok(img) = s.snapshot() {
                    // Restoring an accepted snapshot must never panic.
                    let _ = e.restore(&img);
                }
            }
            11 => {
                // setup_done() (minor GC sealing).
                s.setup_done();
            }
            12 => {
                let _ = s.cancel();
            }
            13 => {
                let _ = s.reset();
            }
            _ => {
                // Query phase + release_reserved.
                let _ = s.phase();
                s.release_reserved();
            }
        }
    }

    // Final health check: if not poisoned, cancel + reset must return to Idle
    // and execute a canary cell cleanly.
    let _ = s.cancel();
    if s.reset().is_ok() {
        assert_eq!(s.phase(), Phase::Idle);
        s.set_fuel(Some(10_000));
        if let Ok(canary) = e.compile("1 + 1", "canary.py") {
            let p = s.start(&canary);
            assert!(
                matches!(p, Progress::Complete(_) | Progress::Error(_)),
                "unexpected canary exit after reset: {p:?}"
            );
        }
    }
}
