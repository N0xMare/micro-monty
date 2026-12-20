//! ABI v6 integration tests on Wasmtime:
//! - 4-export `mm_call` dispatcher surface (`memory`, `mm_abi_version`, `mm_input`, `mm_call`)
//! - Opt-in `DIRECT_VIEWS` outbound `STR_VIEW`/`BYTES_VIEW` (`HostCall`, `Complete`, `pending`,
//!   and snapshot/restore materialization)
//! - Inbound `OP_RESERVE_STR`/`OP_RESERVE_BYTES`/`OP_RELEASE_RESERVED` + `RESERVED_HANDLE`
//!   (multi-MiB payloads, nested containers, async `Batch`, invalid UTF-8 rejection, duplicate
//!   handle rejection, catchable Python `MemoryError` fallback)
//! - Fallible `mm_input` OOM (`Error::OutOfMemory`) without trapping the instance
//! - Build-independent idle logical state (`OP_EXPORT_STATE` / `OP_IMPORT_STATE`, `MMSTATE\0\x01`)
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::needless_raw_string_hashes,
    reason = "tests"
)]

use std::path::PathBuf;

use mm_wasm_abi::{
    ABI_VERSION, export, op, put_reserved_handle, put_u8, put_u32, put_u64, status, value_tag,
};
use mm_wasm_host::{
    Error, HostArgs, HostModule, HostValue, Limits, Phase, Progress, Resume, ResumeError, Runtime,
    RuntimeConfig, SessionOptions, StateError, StatePolicy, Unconverted,
};

fn guest() -> PathBuf {
    std::env::var_os("MM_WASM_GUEST").map_or_else(
        || {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/wasm32-unknown-unknown/release/mm_wasm_guest.wasm")
        },
        PathBuf::from,
    )
}

#[test]
fn exports_are_exactly_four_and_abi_v6() {
    let path = guest();
    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::from_file(&engine, &path).unwrap();
    let mut mm_exports: Vec<String> = module
        .exports()
        .map(|e| e.name().to_owned())
        .filter(|n| n.starts_with("mm_") || n == "memory")
        .collect();
    mm_exports.sort();
    let mut expected: Vec<String> = export::REQUIRED.iter().map(|s| (*s).to_owned()).collect();
    expected.sort();
    assert_eq!(mm_exports, expected);
    assert_eq!(ABI_VERSION, 6);
}

#[test]
fn direct_views_outbound_large_str_bytes_pending_and_snapshot_restore() {
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let opts_views = SessionOptions::new()
        .with_limits(Limits::new().with_memory(64 << 20))
        .with_direct_views(true);
    let opts_plain = SessionOptions::new()
        .with_limits(Limits::new().with_memory(64 << 20))
        .with_direct_views(false);

    let mut s = rt.session(&opts_views).unwrap();
    s.define(&HostModule::untyped("", &["echo"])).unwrap();

    let src = r#"
big_ascii = 'A' * (1024 * 1024)
big_uni = 'café🚀' * 12000
big_bytes = bytes(range(256)) * 4096
res = echo(big_ascii, big_uni, payload=big_bytes)
(res[0], res[1], len(res[0]), len(res[1]))
"#;
    let p = s.start(src, "views.py").unwrap();
    let expected_ascii = "A".repeat(1024 * 1024);
    let expected_uni = "café🚀".repeat(12000);
    let expected_bytes: Vec<u8> = (0u8..=255).cycle().take(256 * 4096).collect();

    let verify_host_call = |p: &Progress| match p {
        Progress::HostCall {
            name, args, kwargs, ..
        } => {
            assert_eq!(name, "echo");
            assert_eq!(args.len(), 2);
            assert_eq!(args[0], HostValue::Str(expected_ascii.clone()));
            assert_eq!(args[1], HostValue::Str(expected_uni.clone()));
            assert_eq!(kwargs.len(), 1);
            assert_eq!(kwargs[0].0, "payload");
            assert_eq!(kwargs[0].1, HostValue::Bytes(expected_bytes.clone()));
        }
        other => panic!("expected HostCall, got {other:?}"),
    };
    verify_host_call(&p);

    // `pending()` while stopped with `direct_views: true` matches byte-for-byte.
    let pend = s.pending().unwrap().expect("pending stop");
    verify_host_call(&pend);

    // Snapshot while stopped with `direct_views: true` MUST materialize self-contained bytes
    // (never `STR_VIEW`/`BYTES_VIEW` pointers!).
    let img = s.snapshot(None).unwrap();

    // Restore into both `direct_views: false` and `direct_views: true` sessions and finish!
    for (label, restore_opts) in [("plain", &opts_plain), ("views", &opts_views)] {
        let mut r = rt.restore(&img, restore_opts).unwrap();
        let rp = r.pending().unwrap().expect("restored pending");
        verify_host_call(&rp);

        // Resume with 1 MiB UTF-8 string + 1 MiB bytes (triggers automatic OP_RESERVE_*).
        let ret_str = "日本語-".repeat(200_000); // > 2 MiB UTF-8!
        let ret_bytes: Vec<u8> = (0u8..=255).rev().cycle().take(1024 * 1024).collect();
        let done = r
            .resume(&Resume::Value(HostValue::List(vec![
                HostValue::Str(ret_str.clone()),
                HostValue::Bytes(ret_bytes.clone()),
            ])))
            .unwrap();
        match done {
            Progress::Complete(Some(c)) => match c.value {
                Some(HostValue::Tuple(items)) => {
                    assert_eq!(items.len(), 4, "{label}");
                    assert_eq!(items[0], HostValue::Str(ret_str), "{label}");
                    assert_eq!(items[1], HostValue::Bytes(ret_bytes), "{label}");
                    assert_eq!(items[2], HostValue::Int(800_000), "{label}");
                    assert_eq!(items[3], HostValue::Int(1024 * 1024), "{label}");
                }
                other => panic!("{label}: expected tuple value, got {other:?}"),
            },
            other => panic!("{label}: expected Complete, got {other:?}"),
        }
    }
}

#[test]
fn rejected_direct_and_batch_answers_release_automatic_handles_before_retry() {
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let mut s = rt
        .session(&SessionOptions::new().with_direct_views(true))
        .unwrap();
    s.define(&HostModule::untyped("", &["fetch"])).unwrap();
    let Progress::HostCall { call, .. } = s
        .start(
            "import asyncio\nasync def main():\n    return len(await fetch())\nasyncio.run(main())",
            "retry.py",
        )
        .unwrap()
    else {
        panic!("expected HostCall")
    };
    assert!(matches!(
        s.resume(&Resume::Future),
        Ok(Progress::Waiting { .. })
    ));

    let text = HostValue::Str("x".repeat(8192));
    assert!(matches!(
        s.resume(&Resume::Value(text.clone())),
        Err(Error::Resume(ResumeError::Unexpected {
            phase: Phase::Waiting
        }))
    ));
    // Handles index the staging table. A successful retry alone would not
    // detect leaked entries, since the guest clears them on success.
    assert_eq!(s.reserve_bytes(b"probe").unwrap(), 0);
    s.release_reserved().unwrap();
    assert!(matches!(
        s.resume(&Resume::Batch(vec![
            (call, Ok(text.clone())),
            (call + 1, Ok(HostValue::Bytes(vec![0; 8192]))),
        ])),
        Err(Error::Resume(ResumeError::UnknownCall { .. }))
    ));
    assert_eq!(s.reserve_bytes(b"probe").unwrap(), 0);
    s.release_reserved().unwrap();
    assert!(matches!(s.resume(&Resume::Batch(vec![(call, Ok(text))])),
        Ok(Progress::Complete(Some(c))) if c.repr == "8192"));
}

#[test]
fn inbound_reserve_batch_invalid_utf8_duplicate_handle_and_memory_error_fallback() {
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let opts = SessionOptions::new()
        .with_limits(Limits::new().with_memory(64 << 20))
        .with_direct_views(true);

    // 1. Async Batch with large reserved strings & bytes nested in dicts/lists.
    let mut s = rt.session(&opts).unwrap();
    s.define(&HostModule::untyped("", &["fetch"])).unwrap();
    let p = s
        .start(
            r#"
import asyncio
async def main():
    a, b = await asyncio.gather(fetch('s'), fetch('b'))
    return (len(a['text']), a['text'][:4], a['text'][-4:], len(b), b[0], b[-1])
asyncio.run(main())
"#,
            "batch.py",
        )
        .unwrap();
    let c1 = match p {
        Progress::HostCall { call, .. } => call,
        other => panic!("expected first HostCall, got {other:?}"),
    };
    let c2 = match s.resume(&Resume::Future).unwrap() {
        Progress::HostCall { call, .. } => call,
        other => panic!("expected second HostCall, got {other:?}"),
    };
    match s.resume(&Resume::Future).unwrap() {
        Progress::Waiting { calls } => assert_eq!(calls, vec![c1, c2]),
        other => panic!("expected Waiting, got {other:?}"),
    }
    let big_text = format!("HEAD{}TAIL", "é".repeat(50_000));
    let big_raw: Vec<u8> = (0..=255u8).cycle().take(128 * 1024).collect();
    let done = s
        .resume(&Resume::Batch(vec![
            (
                c1,
                Ok(HostValue::Dict(vec![(
                    "text".into(),
                    HostValue::Str(big_text),
                )])),
            ),
            (c2, Ok(HostValue::Bytes(big_raw))),
        ]))
        .unwrap();
    match done {
        Progress::Complete(Some(c)) => {
            assert_eq!(c.repr, "(50008, 'HEAD', 'TAIL', 131072, 0, 255)");
        }
        other => panic!("expected Complete, got {other:?}"),
    }

    // 2. Raw reserve_str_raw with invalid UTF-8 -> clean Error::Abi (no panic/trap).
    let p = s.start("fetch('x')", "utf8.py").unwrap();
    assert!(matches!(p, Progress::HostCall { .. }));
    let bad_utf8 = vec![0xffu8; 8192];
    let h = s.reserve_str_raw(&bad_utf8).unwrap();
    let mut wire = Vec::new();
    put_u8(&mut wire, 1); // Resume::Value
    put_reserved_handle(&mut wire, h);
    let err = s.resume_raw(&wire).unwrap_err();
    assert!(
        matches!(err, Error::Abi(_)),
        "expected Abi error, got {err:?}"
    );
    // Still stopped at the same HostCall and usable!
    let ok = s.resume(&Resume::Value(HostValue::Int(7))).unwrap();
    assert!(matches!(ok, Progress::Complete(Some(c)) if c.repr == "7"));

    // 3. Duplicate RESERVED_HANDLE in a single list -> clean Error::Abi.
    let p = s.start("fetch('dup')", "dup.py").unwrap();
    assert!(matches!(p, Progress::HostCall { .. }));
    let h2 = s.reserve_bytes(&vec![42u8; 8192]).unwrap();
    let mut dup_wire = Vec::new();
    put_u8(&mut dup_wire, 1); // Resume::Value
    put_u8(&mut dup_wire, value_tag::LIST);
    put_u32(&mut dup_wire, 2);
    put_reserved_handle(&mut dup_wire, h2);
    put_reserved_handle(&mut dup_wire, h2);
    let err = s.resume_raw(&dup_wire).unwrap_err();
    assert!(
        matches!(err, Error::Abi(_)),
        "expected Abi error, got {err:?}"
    );
    s.release_reserved().unwrap();
    assert!(matches!(
        s.resume(&Resume::Value(HostValue::None)).unwrap(),
        Progress::Complete(_)
    ));

    // 4. Catchable Python MemoryError when returning a string larger than Limits::memory:
    // OP_RESERVE_STR refuses cleanly, host falls back to inline, Python catches MemoryError!
    let tight_opts = SessionOptions::new().with_limits(Limits::new().with_memory(4 << 20));
    let mut s_tight = rt.session(&tight_opts).unwrap();
    s_tight.define(&HostModule::untyped("", &["huge"])).unwrap();
    let p = s_tight
        .start(
            "try:\n    huge()\n    res = 'missed'\nexcept MemoryError:\n    res = 'caught'\nres",
            "oom.py",
        )
        .unwrap();
    assert!(matches!(p, Progress::HostCall { .. }));
    let done = s_tight
        .resume(&Resume::Value(HostValue::Str("x".repeat(6 << 20))))
        .unwrap();
    match done {
        Progress::Complete(Some(c)) => assert_eq!(c.repr, "'caught'"),
        other => panic!("expected Complete('caught'), got {other:?}"),
    }
}

#[test]
fn fallible_mm_input_oom_without_trap() {
    let mut cfg = RuntimeConfig::default();
    cfg.memory_limit = 16 << 20;
    let rt = Runtime::new(&guest(), cfg).unwrap();
    let opts = SessionOptions::new().with_limits(Limits::new().with_memory(2 << 20));
    let mut s = rt.session(&opts).unwrap();

    // Normal cell works.
    let ok = s.start("1 + 2", "ok.py").unwrap();
    assert!(matches!(ok, Progress::Complete(Some(c)) if c.repr == "3"));

    // Requesting a 64 MiB input buffer past the 16 MiB store limit MUST return
    // Error::OutOfMemory cleanly WITHOUT trapping the instance!
    let err = s.alloc_input_bytes(64 << 20).unwrap_err();
    assert!(
        matches!(err, Error::OutOfMemory(ref m) if m.contains("MemoryError")),
        "expected OutOfMemory, got {err:?}"
    );

    // Instance stays alive and subsequent calls succeed!
    let after = s.start("40 + 2", "after.py").unwrap();
    assert!(matches!(after, Progress::Complete(Some(c)) if c.repr == "42"));
}

#[test]
fn logical_state_export_import_across_wasm_instances() {
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let opts = SessionOptions::new().with_limits(Limits::new().with_memory(32 << 20));

    let mut s1 = rt.session(&opts).unwrap();
    s1.define(&HostModule::untyped("", &["pause"])).unwrap();
    let p = s1
        .start(
            r#"
try:
    from datetime import datetime, timedelta, timezone
    has_dt = True
    ts = datetime(2026, 12, 6, 8, 30, 0, tzinfo=timezone.utc)
    tz_ist = timezone(timedelta(hours=5, minutes=30), 'IST')
    del datetime, timedelta, timezone
except ModuleNotFoundError:
    has_dt = False

try:
    from decimal import Decimal
    has_dec = True
    price = Decimal('12345.67890')
    del Decimal
except ModuleNotFoundError:
    has_dec = False

def unexportable():
    return 1

n = 10 ** 100
z = -0.0
cyc = []
cyc.append(cyc)
shared = {'k': [1, 2]}
alias = shared
"#,
            "s1.py",
        )
        .unwrap();
    assert!(matches!(p, Progress::Complete(_)), "got {p:?}");

    // Strict rejects the function `unexportable`.
    let strict_err = s1.export_state(StatePolicy::Strict, None).unwrap_err();
    assert!(
        matches!(strict_err, Error::State(StateError::Unsupported { ref name, .. }) if name == "unexportable"),
        "got {strict_err:?}"
    );

    // Skip succeeds and reports `unexportable`.
    let exp = s1.export_state(StatePolicy::Skip, None).unwrap();
    assert_eq!(&exp.bytes[..9], b"MMSTATE\0\x01");
    assert_eq!(exp.skipped.len(), 1);
    assert_eq!(exp.skipped[0].0, "unexportable");

    // Busy while stopped at HostCall.
    assert!(matches!(
        s1.start("pause()", "pause.py").unwrap(),
        Progress::HostCall { .. }
    ));
    assert!(matches!(
        s1.export_state(StatePolicy::Skip, None),
        Err(Error::State(StateError::Busy))
    ));
    assert!(matches!(
        s1.import_state(&exp.bytes),
        Err(Error::State(StateError::Busy))
    ));
    assert!(s1.cancel().unwrap());

    // Import into a brand new independent wasm instance!
    let mut s2 = rt.session(&opts).unwrap();
    s2.import_state(&exp.bytes).unwrap();
    let check = s2
        .start(
            r#"
import math

assert n == 10 ** 100
assert math.copysign(1.0, z) == -1.0
assert cyc[0] is cyc
assert shared is alias and shared == {'k': [1, 2]}
if has_dt:
    from datetime import datetime, timedelta, timezone
    assert ts == datetime(2026, 12, 6, 8, 30, 0, tzinfo=timezone.utc)
    assert ts.tzinfo is timezone.utc
    assert tz_ist == timezone(timedelta(hours=5, minutes=30), 'IST')
if has_dec:
    assert str(price) == '12345.67890'
assert 'unexportable' not in globals()
'ALL_OK'
"#,
            "s2.py",
        )
        .unwrap();
    assert!(matches!(check, Progress::Complete(Some(c)) if c.repr == "'ALL_OK'"));

    // Corrupt bytes -> Error::State(StateError::Corrupt).
    assert!(matches!(
        s2.import_state(b"CORRUPT"),
        Err(Error::State(StateError::Corrupt { .. }))
    ));
}

#[test]
fn direct_views_refreshes_pointers_after_lenient_opaque_grow_bump() {
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let mut opts = SessionOptions::new()
        .with_limits(Limits::new().with_memory(64 << 20))
        .with_direct_views(true);
    opts.host_args = HostArgs {
        max_bytes: 16 << 20,
        max_depth: 1000,
        lenient: true,
    };

    let mut s = rt.session(&opts).unwrap();
    s.define(&HostModule::untyped("", &["sink"])).unwrap();

    // `s_view` and `b_view` are 8 KiB each (>= 4 KiB view threshold, < 128 KiB
    // large-object threshold), so both live in the normal byte bump segment.
    // Encoding the lenient opaque `re.Match` objects afterward allocates 80 KiB
    // match slices into the same byte bump segment via `match_repr_parts`,
    // forcing `Space::grow_bump` to reallocate and move `s_view`/`b_view`
    // mid-encoding. `refresh_views` must patch every view pointer before output.
    let src = r#"
import re
s_view = 'abcdefgh' * 1024
b_view = bytes(range(256)) * 32
subj = 'Z' * (80 * 1024)
matches = [re.match(r'.*', subj) for _ in range(8)]
sink(s_view, b_view, matches)
"#;
    let expected_str = "abcdefgh".repeat(1024);
    let expected_bytes: Vec<u8> = (0u8..=255).cycle().take(256 * 32).collect();

    let verify = |p: &Progress| match p {
        Progress::HostCall { name, args, .. } => {
            assert_eq!(name, "sink");
            assert_eq!(args.len(), 3);
            assert_eq!(args[0], HostValue::Str(expected_str.clone()));
            assert_eq!(args[1], HostValue::Bytes(expected_bytes.clone()));
            match &args[2] {
                HostValue::List(items) => {
                    assert_eq!(items.len(), 8);
                    for item in items {
                        assert!(
                            matches!(
                                item,
                                HostValue::Unconverted(Unconverted::Opaque { type_name, repr })
                                    if type_name == "Match" && repr.starts_with("<re.Match object;")
                            ),
                            "expected opaque re.Match, got {item:?}"
                        );
                    }
                }
                other => panic!("expected list of opaque matches, got {other:?}"),
            }
        }
        other => panic!("expected HostCall, got {other:?}"),
    };

    let p = s.start(src, "grow_bump_view.py").unwrap();
    verify(&p);
    let pend = s.pending().unwrap().expect("pending stop");
    verify(&pend);

    let img = s.snapshot(None).unwrap();
    let mut restored = rt.restore(&img, &opts).unwrap();
    let rpend = restored.pending().unwrap().expect("restored pending");
    verify(&rpend);
    assert!(matches!(
        restored.resume(&Resume::Value(HostValue::None)).unwrap(),
        Progress::Complete(_)
    ));
}

#[test]
fn reserved_str_revalidates_after_failed_resume_and_linear_memory_mutation() {
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let opts = SessionOptions::new().with_limits(Limits::new().with_memory(32 << 20));
    let mut s = rt.session(&opts).unwrap();
    s.define(&HostModule::untyped("", &["fetch"])).unwrap();

    // Reserving while Idle must be rejected cleanly, while high-level resume still
    // reports ResumeError::Unexpected.
    assert!(matches!(
        s.reserve_str_raw(&vec![b'a'; 8192]),
        Err(Error::Abi(ref msg)) if msg.contains("phase")
    ));
    assert!(matches!(
        s.resume(&Resume::Value(HostValue::Str("x".repeat(8192)))),
        Err(Error::Resume(ResumeError::Unexpected {
            phase: Phase::Idle
        }))
    ));

    // Upper-32-bit truncation and invalid bool checks on `mm_call`.
    let bad_u32 = status::BAD_REQUEST;
    assert_eq!(
        s.raw_call(op::RESET_TO, 1u64 << 32, 0).unwrap(),
        u64::from(bad_u32)
    );
    assert_eq!(
        s.raw_call(op::SET_TEXT_CUT, 1u64 << 32, 0).unwrap(),
        u64::from(bad_u32)
    );
    for bool_op in [op::SET_INT_BITS_TEXT, op::SET_GC_STRESS, op::SET_GC_YIELD] {
        assert_eq!(s.raw_call(bool_op, 2, 0).unwrap(), u64::from(bad_u32));
        assert_eq!(
            s.raw_call(bool_op, 1u64 << 32, 0).unwrap(),
            u64::from(bad_u32)
        );
    }

    // Reserving while Parked must also be rejected cleanly.
    s.set_fuel(Some(10)).unwrap();
    assert!(matches!(
        s.start("for i in range(1000): pass", "park.py").unwrap(),
        Progress::Parked { .. }
    ));
    assert!(matches!(
        s.reserve_bytes(&vec![1u8; 8192]),
        Err(Error::Abi(ref msg)) if msg.contains("phase")
    ));
    assert!(s.cancel().unwrap());
    s.set_fuel(None).unwrap();

    // Stop at HostCall and reserve a valid UTF-8 string.
    assert!(matches!(
        s.start("fetch('x')", "revalidate.py").unwrap(),
        Progress::HostCall { .. }
    ));
    let valid_utf8 = vec![b'a'; 8192];
    let (handle, ptr) = s.reserve_str_raw_with_ptr(&valid_utf8).unwrap();

    // 1. Trigger a failed resume due to malformed wire AFTER handle validation
    //    (list of 2 items: valid handle, then invalid value tag 0xff).
    let mut bad_wire = Vec::new();
    put_u8(&mut bad_wire, 1); // Resume::Value
    put_u8(&mut bad_wire, value_tag::LIST);
    put_u32(&mut bad_wire, 2);
    put_reserved_handle(&mut bad_wire, handle);
    put_u8(&mut bad_wire, 0xff);
    assert!(matches!(s.resume_raw(&bad_wire), Err(Error::Abi(_))));

    // 2. Trigger a failed resume due to wrong phase AFTER handle validation
    //    (Resume::Batch containing the handle while stopped at Phase::HostCall).
    let mut wrong_phase = Vec::new();
    put_u8(&mut wrong_phase, 4); // Resume::Batch
    put_u32(&mut wrong_phase, 1);
    put_u64(&mut wrong_phase, 0);
    put_u8(&mut wrong_phase, 0); // is_err = false
    put_reserved_handle(&mut wrong_phase, handle);
    assert!(matches!(
        s.resume_raw(&wrong_phase),
        Err(Error::Resume(ResumeError::Unexpected {
            phase: Phase::HostCall
        }))
    ));

    // 3. Mutate the reserved linear-memory bytes to invalid UTF-8 (0xff).
    s.write_guest_memory(ptr, &[0xff; 64]).unwrap();

    // 4. Retrying resume with the same handle MUST re-validate UTF-8 and reject it!
    let mut retry_wire = Vec::new();
    put_u8(&mut retry_wire, 1); // Resume::Value
    put_reserved_handle(&mut retry_wire, handle);
    assert!(
        matches!(s.resume_raw(&retry_wire), Err(Error::Abi(_))),
        "mutated invalid UTF-8 reserved string must be rejected on retry"
    );

    // Release and finish cleanly to confirm session health.
    s.release_reserved().unwrap();
    let done = s.resume(&Resume::Value(HostValue::Int(99))).unwrap();
    assert!(matches!(done, Progress::Complete(Some(c)) if c.repr == "99"));
}

#[test]
fn runtime_sources_and_session_park() {
    let mut config = RuntimeConfig::default();
    config.wall_clock = Some(std::sync::Arc::new(|| 123.5));
    config.entropy = Some(std::sync::Arc::new(|buf| buf.fill(b'X')));
    let rt = Runtime::new(&guest(), config).unwrap();
    let opts = SessionOptions::new();
    let mut s = rt.session(&opts).unwrap();
    s.request_park();
    // The code-mode preset omits `time`.
    let (source, expected) = if cfg!(feature = "codemode") {
        ("import os\nos.urandom(5)", "b'XXXXX'")
    } else {
        (
            "import time, os\n(time.time(), os.urandom(5))",
            "(123.5, b'XXXXX')",
        )
    };
    assert!(matches!(
        s.start(source, "sources.py").unwrap(),
        Progress::Parked {
            reason: mm_wasm_host::ParkReason::Requested
        }
    ));
    let image = s.snapshot(None).unwrap();
    for mut session in [s, rt.restore(&image, &opts).unwrap()] {
        let result = session.resume(&Resume::Continue).unwrap();
        assert!(
            matches!(&result, Progress::Complete(Some(c)) if c.repr == expected),
            "{result:?}"
        );
    }
}

#[test]
fn omitted_export_cap_uses_session_memory() {
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let limit = 4 << 20;
    let opts = SessionOptions::new().with_limits(Limits::new().with_memory(limit));
    let mut s = rt.session(&opts).unwrap();
    // Each distinct integer fits in one list slot but needs an ID and a
    // tagged 64-bit integer in the logical image.
    let result = s.start("items = list(range(350000))", "state.py").unwrap();
    assert!(matches!(result, Progress::Complete(_)), "{result:?}");
    assert_eq!(
        s.export_state(StatePolicy::Strict, None),
        Err(Error::State(StateError::TooLarge))
    );
    let export = s
        .export_state(StatePolicy::Strict, Some(2 * limit))
        .unwrap();
    assert!(export.bytes.len() as u64 > limit);
}

#[test]
fn standalone_error_with_reserved_data() {
    use mm_wasm_host::{HostError, HostErrorKind};
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let mut s = rt.session(&SessionOptions::new()).unwrap();
    s.define(&HostModule::untyped("", &["fetch"])).unwrap();
    let source = "try:\n    fetch()\nexcept ValueError as e:\n    text, raw = e.data\n(len(text), text[-1], len(raw), raw[0])";
    assert!(matches!(
        s.start(source, "error.py").unwrap(),
        Progress::HostCall { .. }
    ));
    let mut error = HostError::new(HostErrorKind::ValueError, "failed");
    error.data = Some(HostValue::Tuple(vec![
        HostValue::Str("é".repeat(2048)),
        HostValue::Bytes(vec![42; 8192]),
    ]));
    let result = s.resume(&Resume::Error(error)).unwrap();
    assert!(
        matches!(&result, Progress::Complete(Some(c)) if c.repr == "(2048, 'é', 8192, 42)"),
        "{result:?}"
    );
}
