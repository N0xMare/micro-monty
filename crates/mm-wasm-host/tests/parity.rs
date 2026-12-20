//! The mm-wasm surface against the native facade: scenarios that touch
//! structured host errors and exception classes, `dict_as_kwargs`, the
//! call log, hints, text cut, the zone source, `fuel_wanted`, environment
//! and stubs, the fuel total, the phase, `pending` and the typed errors run
//! on a native session and on the guest, and the transcripts must match.
//! Snapshots cross both ways, and a restore takes its host-side settings
//! from the options record as a native one takes `SessionSettings`.
//!
//! Needs a guest: `MM_WASM_GUEST`, else the root workspace's release
//! build for wasm32-unknown-unknown
//! (`cargo build --release -p mm-wasm-guest --target wasm32-unknown-unknown`).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
#![allow(
    clippy::many_single_char_names,
    reason = "paired native (n) and wasm (w) sessions and their results (a, b)"
)]

use std::{
    fmt::Write as _,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use micro_monty::{
    DefineError, Engine, EngineConfig, HintGroup, HostClass, HostError, HostErrorKind,
    HostException, HostModule, HostParam, HostSignature, HostValue, Limits, ParamKind, ParkReason,
    Phase, Progress, Resume, ResumeError, SessionSettings, SnapshotError, TextCut,
};
use mm_wasm_host::{Error, Runtime, RuntimeConfig, SessionOptions, SessionTemplate};

fn guest() -> PathBuf {
    std::env::var_os("MM_WASM_GUEST").map_or_else(
        || {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/wasm32-unknown-unknown/release/mm_wasm_guest.wasm")
        },
        PathBuf::from,
    )
}

fn module() -> HostModule {
    let param = |name: &str, annotation: &str| HostParam {
        name: name.into(),
        annotation: annotation.into(),
        default: None,
        kind: ParamKind::PositionalOrKeyword,
    };
    HostModule {
        name: "tools".into(),
        functions: vec![
            HostSignature {
                name: "search".into(),
                params: vec![param("query", "str"), param("limit", "int")],
                returns: "list".into(),
                doc: "Search.".into(),
                dict_as_kwargs: true,
            },
            HostSignature::any("fetch"),
        ],
        classes: vec![HostClass {
            name: "Item".into(),
            fields: vec![("path".into(), "str".into()), ("size".into(), "int".into())],
            methods: vec![HostSignature {
                name: "head".into(),
                params: vec![param("n", "int")],
                returns: "str".into(),
                doc: "Read head.".into(),
                dict_as_kwargs: false,
            }],
            doc: "An item.".into(),
        }],
        constants: vec![("VERSION".into(), HostValue::Int(3))],
        exceptions: vec![HostException {
            name: "ToolError".into(),
            base: HostErrorKind::RuntimeError,
            doc: "A tool failed.".into(),
        }],
    }
}

const CELL: &str = "\
import tools
r = tools.search({'query': 'q', 'limit': 2})
it = tools.Item('a', 3)
print('item', it.path, it.size, repr(it), it.head(2))
try:
    tools.fetch('x')
except tools.ToolError as e:
    print('caught', type(e).__name__, e.tool, e.data, isinstance(e, RuntimeError))
x = 7 ** 100000
list(range(300))
";

/// [`CELL`]'s time zone lines; the `codemode` preset has no `zoneinfo` or
/// `datetime`, so its run leaves them out.
const ZONES: &str = "\
from zoneinfo import ZoneInfo
from datetime import datetime
paris = ZoneInfo('Europe/Paris')
print(datetime(2026, 7, 1, 12, tzinfo=paris).utcoffset())
";

/// [`CELL`], with [`ZONES`] where the build has them.
fn cell() -> String {
    let zones = if cfg!(feature = "codemode") {
        ""
    } else {
        ZONES
    };
    CELL.replacen("x = 7", &format!("{zones}x = 7"), 1)
}

/// Everything a run reports, in order.
fn transcript(steps: &mut Vec<String>, p: &Progress) -> Option<Resume> {
    steps.push(format!("{p:?}"));
    match p {
        Progress::HostCall { name, .. } if name == "tools.search" => {
            Some(Resume::Value(HostValue::List(vec![HostValue::Int(1)])))
        }
        Progress::HostCall { name, .. } if name == "tools.Item.head" => {
            Some(Resume::Value(HostValue::Str("ab".into())))
        }
        Progress::HostCall { .. } => Some(Resume::Error(HostError {
            kind: HostErrorKind::Exception,
            message: "down".into(),
            data: Some(HostValue::Dict(vec![("code".into(), HostValue::Int(503))])),
            class: Some("tools.ToolError".into()),
        })),
        _ => None,
    }
}

fn zones() -> micro_monty::ZoneSource {
    Box::new(|key: &str| {
        let tzdir = std::env::var_os("TZDIR");
        let roots = [
            Some(std::path::Path::new("/usr/share/zoneinfo")),
            tzdir.as_deref().map(std::path::Path::new),
            Some(std::path::Path::new("/etc/zoneinfo")),
        ];
        roots
            .into_iter()
            .flatten()
            .find_map(|dir| std::fs::read(dir.join(key)).ok())
    })
}

const LIMITS: Limits = Limits::new()
    .with_memory(64 << 20)
    .with_recursion_depth(200)
    .with_fuel(None);

#[test]
fn template_resets_match_native_and_a_fresh_session() {
    const SETUP: &str = "state = [3, 7]";
    const DIRTY: &str = "import json\nstate.append(11)\nleak = 23";
    const CELL: &str = "import tools\nprint(state)\n(state[:], 'leak' in globals(), tools.VERSION)";
    const BUDGET: u64 = 10_000;
    let engine = Engine::new(EngineConfig::new().with_limits(LIMITS));
    let mut native = micro_monty::Session::new(&engine).unwrap();
    native.define(&module()).unwrap();
    let native_run = |s: &mut micro_monty::Session, src| {
        let code = s.compile(src, "cell.py").unwrap();
        s.start(&code)
    };
    native_run(&mut native, SETUP);
    let native_template = micro_monty::SessionTemplate::capture(&engine, &mut native).unwrap();

    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let options = SessionOptions::new().with_limits(LIMITS);
    let mut wasm = rt.session(&options).unwrap();
    wasm.define(&module()).unwrap();
    wasm.start(SETUP, "cell.py").unwrap();
    let saved = SessionTemplate::capture(&mut wasm).unwrap();
    let mut fresh = saved.instantiate().unwrap();
    let output = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&output);
    wasm.set_output(Box::new(move |_, text| sink.lock().unwrap().push_str(text)));

    let mut other = rt.session(&options).unwrap();
    other.define(&module()).unwrap();
    assert_eq!(
        other.reset_to(&saved),
        Err(Error::Snapshot(SnapshotError::Mismatch))
    );
    // In the template's own instance, a session whose host definitions
    // are not the template's: the guest's mismatch reaches the host typed.
    let mut redefined = saved.instantiate().unwrap();
    redefined
        .define(&HostModule::untyped("extra", &["f"]))
        .unwrap();
    assert_eq!(
        redefined.reset_to(&saved),
        Err(Error::Snapshot(SnapshotError::Mismatch))
    );
    drop(redefined);
    other.start(SETUP, "cell.py").unwrap();
    other.set_fuel(Some(BUDGET)).unwrap();
    other.setup_done().unwrap();

    native_run(&mut native, DIRTY);
    wasm.start(DIRTY, "cell.py").unwrap();
    native.set_fuel(Some(BUDGET));
    wasm.set_fuel(Some(BUDGET)).unwrap();
    fresh.set_fuel(Some(BUDGET)).unwrap();
    native.reset_to(&native_template).unwrap();
    wasm.reset_to(&saved).unwrap();
    native.setup_done();
    wasm.setup_done().unwrap();
    fresh.setup_done().unwrap();

    let expected = native_run(&mut native, CELL);
    assert!(matches!(&expected, Progress::Complete(Some(c)) if c.repr == "([3, 7], False, 3)"));
    assert_eq!(other.start(CELL, "cell.py").unwrap(), expected);
    assert_eq!(other.fuel().unwrap(), native.fuel());
    assert_eq!(fresh.start(CELL, "cell.py").unwrap(), expected);
    assert!(output.lock().unwrap().is_empty());
    assert_eq!(wasm.start(CELL, "cell.py").unwrap(), expected);
    assert_eq!(*output.lock().unwrap(), "[3, 7]\n");
    assert_eq!(wasm.fuel().unwrap(), native.fuel());
    assert_eq!(fresh.fuel().unwrap(), native.fuel());

    wasm.start("tools.fetch('busy')", "cell.py").unwrap();
    assert!(matches!(
        SessionTemplate::capture(&mut wasm),
        Err(Error::Snapshot(SnapshotError::Busy))
    ));
    drop(wasm);
    let mut again = saved.instantiate().unwrap();
    drop(saved);
    assert_eq!(again.start(CELL, "cell.py").unwrap(), expected);
}

#[test]
fn a_trap_invalidates_templates_and_siblings_in_that_instance() {
    let mut config = RuntimeConfig::default();
    config.call_budget = Some(std::time::Duration::from_millis(250));
    let rt = Runtime::new(&guest(), config).unwrap();
    let options = SessionOptions::new().with_limits(LIMITS);
    let mut wasm = rt.session(&options).unwrap();
    let saved = SessionTemplate::capture(&mut wasm).unwrap();
    let mut sibling = saved.instantiate().unwrap();
    let mut other = rt.session(&options).unwrap();

    assert!(matches!(
        wasm.start("while True: pass", "trap.py"),
        Err(Error::Trap(_))
    ));
    assert!(matches!(sibling.reset_to(&saved), Err(Error::Trap(_))));
    assert!(matches!(saved.instantiate(), Err(Error::Trap(_))));
    assert!(matches!(
        other.start("3", "cell.py"),
        Ok(Progress::Complete(Some(_)))
    ));
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one transcript across native, wasm and both restore directions"
)]
fn the_guest_matches_the_native_facade() {
    // Native.
    let engine = Engine::new(EngineConfig::new().with_limits(LIMITS));
    let native_out = Arc::new(Mutex::new(String::new()));
    let mut n = micro_monty::Session::new(&engine).unwrap();
    let sink = Arc::clone(&native_out);
    n.set_output(Box::new(move |t| sink.lock().unwrap().push_str(t)));
    n.set_zone_source(Some(zones()));
    n.set_hint(HintGroup::Network, Some("Use the http tool."))
        .unwrap();
    n.set_text_cut(TextCut::HeadTail);
    n.set_text_limit(40);
    n.define(&module()).unwrap();
    n.set_fuel(Some(5_000));
    let mut native = Vec::new();
    let mut p = n.start(&engine.compile(&cell(), "cell.py").unwrap());
    let mut native_wanted = Vec::new();
    loop {
        if let Some(r) = transcript(&mut native, &p) {
            p = n.resume(r).unwrap();
        } else if let Progress::Parked {
            reason: ParkReason::Fuel,
        } = p
        {
            let wanted = n.fuel_wanted();
            native_wanted.push(wanted);
            n.set_fuel(Some(wanted.max(5_000)));
            p = n.resume(Resume::Continue).unwrap();
        } else {
            break;
        }
    }
    let native_log = n.call_log();
    let native_stubs = n.stubs();
    let native_env = n.environment();
    assert_eq!(native_env, engine.environment());
    let image = n.snapshot().unwrap();

    // The guest.
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let mut options = SessionOptions::new().with_limits(LIMITS);
    options.text_limit = Some(40);
    let mut w = rt.session(&options).unwrap();
    let wasm_out = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&wasm_out);
    w.set_output(Box::new(move |_, t| sink.lock().unwrap().push_str(t)));
    w.set_zone_source(Some(zones()));
    w.set_hint(HintGroup::Network, Some("Use the http tool."))
        .unwrap();
    w.set_text_cut(TextCut::HeadTail).unwrap();
    w.define(&module()).unwrap();
    w.set_fuel(Some(5_000)).unwrap();
    let mut wasm = Vec::new();
    let mut p = w.start(&cell(), "cell.py").unwrap();
    let mut wasm_wanted = Vec::new();
    loop {
        if let Some(r) = transcript(&mut wasm, &p) {
            p = w.resume(&r).unwrap();
        } else if let Progress::Parked {
            reason: ParkReason::Fuel,
        } = p
        {
            let wanted = w.fuel_wanted().unwrap();
            wasm_wanted.push(wanted);
            w.set_fuel(Some(wanted.max(5_000))).unwrap();
            p = w.resume(&Resume::Continue).unwrap();
        } else {
            break;
        }
    }

    assert_eq!(wasm, native);
    assert_eq!(*wasm_out.lock().unwrap(), *native_out.lock().unwrap());
    assert_eq!(wasm_wanted, native_wanted);
    assert_eq!(w.call_log().unwrap(), native_log);
    assert_eq!(w.stubs().unwrap(), native_stubs);
    assert_eq!(w.environment().unwrap(), native_env);
    // Absolute checks, so a shared mistake does not pass.
    let out = native_out.lock().unwrap().clone();
    assert!(
        out.contains("caught ToolError tools.fetch {'code': 503} True"),
        "{out}"
    );
    assert!(
        cfg!(feature = "codemode") || out.contains("2:00:00\n"),
        "{out}"
    );
    assert!(
        native_wanted.iter().any(|w| *w > 5_000),
        "the big int parked before starting: {native_wanted:?}"
    );
    assert_eq!(native_log.len(), 3);
    assert!(
        native_stubs
            .iter()
            .any(|(m, t)| m == "tools" && t.contains("def search"))
    );
    let last = native.last().unwrap();
    assert!(
        last.contains("repr_truncated: true") && last.contains("bytes omitted"),
        "{last}"
    );

    // The hint reaches the uncaught exception's report, which the 40-byte
    // text limit cuts as it cuts a completion (docs/spec.md §11): the
    // traceback keeps the hint's last bytes.
    let image_before = w.snapshot(None).unwrap();
    let hinted = n.start(&engine.compile("import requests", "h.py").unwrap());
    assert_eq!(
        format!("{:?}", w.start("import requests", "h.py").unwrap()),
        format!("{hinted:?}")
    );
    assert!(
        matches!(&hinted, Progress::Error(e) if e.truncated
            && e.message == "No module named 'requests'"
            && e.traceback.ends_with("ool.\n")),
        "{hinted:?}"
    );

    // The images cross both ways and resume the same, with the host-side
    // settings the restoring host gives: the options record's on the
    // guest, `SessionSettings` natively.
    let wasm_image = image_before;
    let mut head_tail = options;
    head_tail.text_cut = TextCut::HeadTail;
    let mut from_native = rt.restore(&image, &head_tail).unwrap();
    let mut settings = SessionSettings::default();
    settings.text_cut = TextCut::HeadTail;
    let mut from_wasm = engine.restore_with(&wasm_image, settings).unwrap();
    assert_eq!(from_native.call_log().unwrap(), from_wasm.call_log());
    let tail = if cfg!(feature = "codemode") {
        "print(len(r), tools.VERSION)\nr"
    } else {
        "print(len(r), tools.VERSION, paris.key)\nr"
    };
    let a = from_native.start(tail, "tail.py").unwrap();
    let b = from_wasm.start(&engine.compile(tail, "tail.py").unwrap());
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
    let long = "list(range(300))";
    let a = from_native.start(long, "long.py").unwrap();
    let b = from_wasm.start(&engine.compile(long, "long.py").unwrap());
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
    // Cut at both ends, as the image's 40-byte text limit and the
    // restoring host's text cut say.
    assert!(format!("{a:?}").contains("bytes omitted"), "{a:?}");
}

#[test]
fn parked_restore_reuses_the_previous_sessions_instance() {
    let mut config = RuntimeConfig::default();
    config.pool_instances = Some(1);
    let rt = Runtime::new(&guest(), config).unwrap();
    let options = SessionOptions::new().with_limits(LIMITS);
    let mut s = rt.session(&options).unwrap();
    s.define(&module()).unwrap();
    let saved = SessionTemplate::capture(&mut s).unwrap();
    let cell = "import tools\ntools.fetch('parked') * 3";
    let expected = s.start(cell, "cell.py").unwrap();
    let image = s.snapshot(None).unwrap();
    // Keep the only store live through the template. Allocating another
    // would fail, and restore must not carry this handle's pending park.
    s.park_handle().request();
    let mut restored = s.restore(&image, &options).unwrap();
    assert_eq!(restored.pending().unwrap(), Some(expected));
    let done = restored.resume(&Resume::Value(HostValue::Int(7))).unwrap();
    assert!(matches!(done, Progress::Complete(Some(c)) if c.repr == "21"));
    restored.reset_to(&saved).unwrap();
}

/// `host_modules`, `set_module_dunders`, `set_int_bits_text` and GC stress,
/// on a native session and on the guest, before and after a restore.
#[test]
fn host_modules_dunders_int_bits_and_gc_stress_match_the_native_facade() {
    const DUNDERS: &str = "\
import tools
def f(): pass
class C: pass
print(__name__, __file__, f.__module__, repr(C).split()[1])
";
    const BIG: &str = "[2 ** 20000, {'k': -(3 ** 20000)}]";
    // Garbage at every safepoint, with a cycle the collector must keep.
    const GARBAGE: &str = "\
a = []; a.append(a)
for i in range(200):
    b = [i, (i, str(i)), {'x': [i]}]
print(len(a[0][0]), b[2]['x'][0])
";
    let engine = Engine::new(EngineConfig::new().with_limits(LIMITS));
    let native_out = Arc::new(Mutex::new(String::new()));
    let mut n = micro_monty::Session::new(&engine).unwrap();
    let sink = Arc::clone(&native_out);
    n.set_output(Box::new(move |t| sink.lock().unwrap().push_str(t)));
    n.define(&module()).unwrap();
    n.define(&HostModule::untyped("", &["lookup"])).unwrap();
    n.set_module_dunders(Some("job"), Some("/work/job.py"))
        .unwrap();
    n.set_int_bits_text(true);
    n.set_gc_stress(true);
    let mut native = Vec::new();
    for src in [DUNDERS, BIG, GARBAGE] {
        native.push(format!(
            "{:?}",
            n.start(&engine.compile(src, "c.py").unwrap())
        ));
    }

    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let options = SessionOptions::new().with_limits(LIMITS);
    let mut w = rt.session(&options).unwrap();
    let wasm_out = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&wasm_out);
    w.set_output(Box::new(move |_, t| sink.lock().unwrap().push_str(t)));
    w.define(&module()).unwrap();
    w.define(&HostModule::untyped("", &["lookup"])).unwrap();
    w.set_module_dunders(Some("job"), Some("/work/job.py"))
        .unwrap();
    w.set_int_bits_text(true).unwrap();
    w.set_gc_stress(true).unwrap();
    let mut wasm = Vec::new();
    for src in [DUNDERS, BIG, GARBAGE] {
        wasm.push(format!("{:?}", w.start(src, "c.py").unwrap()));
    }

    assert_eq!(wasm, native);
    assert_eq!(*wasm_out.lock().unwrap(), *native_out.lock().unwrap());
    let modules = n.host_modules();
    assert_eq!(w.host_modules().unwrap(), modules);
    // Absolute checks, so a shared mistake does not pass.
    assert_eq!(
        modules.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        ["", "tools"]
    );
    assert_eq!(modules[1].exceptions, module().exceptions);
    assert!(modules[1].functions[0].dict_as_kwargs);
    let out = native_out.lock().unwrap().clone();
    assert!(out.starts_with("job /work/job.py job 'job.C'>\n"), "{out}");
    assert!(out.ends_with("1 199\n"), "{out}");
    assert!(native[1].contains("<int with 20001 bits>"), "{}", native[1]);

    // Definitions survive the images; the host-side settings are the
    // restoring host's, which here leave `int_bits_text` off.
    let wasm_image = w.snapshot(None).unwrap();
    let native_image = n.snapshot().unwrap();
    let mut from_wasm = engine.restore(&wasm_image).unwrap();
    let mut from_native = rt.restore(&native_image, &options).unwrap();
    assert_eq!(from_native.host_modules().unwrap(), modules);
    assert_eq!(from_wasm.host_modules(), modules);
    let a = from_native.start(BIG, "c.py").unwrap();
    let b = from_wasm.start(&engine.compile(BIG, "c.py").unwrap());
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
    assert!(
        matches!(&a, Progress::Error(e) if e.type_name == "ValueError"),
        "{a:?}"
    );
    // Given at the restore: the options record on the guest,
    // `SessionSettings` natively.
    let mut on = options;
    on.int_bits_text = true;
    let mut settings = SessionSettings::default();
    settings.int_bits_text = true;
    let mut from_native = rt.restore(&native_image, &on).unwrap();
    let mut from_wasm = engine.restore_with(&wasm_image, settings).unwrap();
    let a = from_native.start(BIG, "c.py").unwrap();
    let b = from_wasm.start(&engine.compile(BIG, "c.py").unwrap());
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
    assert_eq!(format!("{a:?}"), native[1]);
    // Or set afterwards, through the export.
    let mut from_native = rt.restore(&native_image, &options).unwrap();
    from_native.set_int_bits_text(true).unwrap();
    assert_eq!(
        format!("{:?}", from_native.start(BIG, "c.py").unwrap()),
        native[1]
    );
}

/// The fuel total and the environment that reports it, the phase, the
/// typed `DefineError`, and the details of `ResumeError` and
/// `SnapshotError`, natively and on the guest.
#[test]
fn fuel_total_phase_and_typed_errors_match_the_native_facade() {
    const CUT: &str =
        "fs = 'f'\nfor _ in range(22):\n    fs = frozenset([fs, (fs, 1)])\n{0: 1}[fs]\n";
    const LOOP: &str = "t = 0\nfor i in range(5000):\n    t += i\nt";
    let engine = Engine::new(EngineConfig::new().with_limits(LIMITS));
    let mut n = micro_monty::Session::new(&engine).unwrap();
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let options = SessionOptions::new().with_limits(LIMITS);
    let mut w = rt.session(&options).unwrap();

    n.set_fuel_total(Some(3_000));
    w.set_fuel_total(Some(3_000)).unwrap();
    assert_eq!(w.environment().unwrap(), n.environment());
    assert!(
        n.environment()
            .contains("3000 fuel units left for the session")
    );
    assert_eq!(w.phase().unwrap(), Phase::Idle);
    let a = n.start(&engine.compile(LOOP, "l.py").unwrap());
    let b = w.start(LOOP, "l.py").unwrap();
    assert_eq!(a, b);
    assert_eq!(
        a,
        Progress::Parked {
            reason: ParkReason::Fuel
        }
    );
    assert_eq!(n.phase(), Phase::Parked);
    assert_eq!(w.phase().unwrap(), Phase::Parked);
    assert_eq!(n.fuel_total(), Some(0));
    assert_eq!(w.fuel_total().unwrap(), Some(0));
    let refused = Some(ResumeError::Unexpected {
        phase: Phase::Parked,
    });
    assert_eq!(n.resume(Resume::Future).err(), refused);
    assert_eq!(w.resume(&Resume::Future).err(), refused.map(Error::Resume));
    // The total travels in the image, both ways.
    let from_native = rt.restore(&n.snapshot().unwrap(), &options);
    assert_eq!(from_native.unwrap().fuel_total().unwrap(), Some(0));
    let from_wasm = engine.restore(&w.snapshot(None).unwrap()).unwrap();
    assert_eq!(from_wasm.fuel_total(), Some(0));
    assert!(n.cancel());
    assert!(w.cancel().unwrap());

    // A refused definition is the same typed error on both.
    for module in [
        HostModule::untyped("json", &["f"]),
        HostModule::untyped("a-b", &["f"]),
    ] {
        let a = n.define(&module).unwrap_err();
        assert!(matches!(a, DefineError::Invalid(_)), "{a:?}");
        assert_eq!(w.define(&module).unwrap_err(), Error::Define(a));
    }

    // Another format's image: the details survive the boundary.
    let mut image = w.snapshot(None).unwrap();
    image[8..10].copy_from_slice(&3u16.to_le_bytes());
    let expected = SnapshotError::Incompatible {
        format: 3,
        build_id: *micro_monty::build_id(),
    };
    assert_eq!(engine.restore(&image).err(), Some(expected.clone()));
    assert_eq!(
        rt.restore(&image, &options).err(),
        Some(Error::Snapshot(expected))
    );

    // A report cut at the text limit, and its flag, cross the boundary.
    let mut n = micro_monty::Session::new(&engine).unwrap();
    n.set_text_limit(4096);
    let mut wide = options;
    wide.text_limit = Some(4096);
    let mut w = rt.session(&wide).unwrap();
    let a = n.start(&engine.compile(CUT, "c.py").unwrap());
    assert_eq!(w.start(CUT, "c.py").unwrap(), a);
    assert!(
        matches!(&a, Progress::Error(e) if e.truncated && e.message.len() == 4096),
        "{a:?}"
    );
    let a = n.start(&engine.compile("1 / 0", "c.py").unwrap());
    assert_eq!(w.start("1 / 0", "c.py").unwrap(), a);
    assert!(matches!(&a, Progress::Error(e) if !e.truncated), "{a:?}");
}

/// `pending` re-reports the stop as the native facade does, on the session
/// that stopped and on one restored from either side's image.
/// `set_gc_yield` ends 10,000-unit fuel slices after collection steps, as
/// fuel parks with fuel left, natively and on the guest. Collections fall
/// due at different points on the two (32- and 64-bit sizes), so the
/// yields differ; the fuel charged and the result do not, with or without
/// it.
#[test]
fn gc_yield_parks_leave_fuel_totals_and_results_unchanged_on_both_targets() {
    const GARBAGE: &str = "\
keep = [[i] for i in range(50_000)]
t = 0
for i in range(100_000):
    b = [i, (i, str(i)), {'x': [i]}]
    t += len(b)
t + len(keep)
";
    const TOTAL: u64 = 1 << 40;
    let engine = Engine::new(EngineConfig::new().with_limits(LIMITS));
    let code = engine.compile(GARBAGE, "g.py").unwrap();
    let native = |on: bool| {
        let mut n = micro_monty::Session::new(&engine).unwrap();
        n.set_gc_yield(on);
        n.set_fuel_total(Some(TOTAL));
        n.set_fuel(Some(10_000));
        let (mut p, mut yields) = (n.start(&code), 0);
        while let Progress::Parked {
            reason: ParkReason::Fuel,
        } = p
        {
            yields += u32::from(n.fuel() != Some(0));
            n.set_fuel(Some(10_000));
            p = n.resume(Resume::Continue).unwrap();
        }
        (format!("{p:?}"), TOTAL - n.fuel_total().unwrap(), yields)
    };
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let wasm = |on: bool| {
        let mut w = rt
            .session(&SessionOptions::new().with_limits(LIMITS))
            .unwrap();
        w.set_gc_yield(on).unwrap();
        w.set_fuel_total(Some(TOTAL)).unwrap();
        w.set_fuel(Some(10_000)).unwrap();
        let (mut p, mut yields) = (w.start(GARBAGE, "g.py").unwrap(), 0);
        while let Progress::Parked {
            reason: ParkReason::Fuel,
        } = p
        {
            yields += u32::from(w.fuel().unwrap() != Some(0));
            w.set_fuel(Some(10_000)).unwrap();
            p = w.resume(&Resume::Continue).unwrap();
        }
        (
            format!("{p:?}"),
            TOTAL - w.fuel_total().unwrap().unwrap(),
            yields,
        )
    };
    let runs = [native(false), native(true), wasm(false), wasm(true)];
    assert!(runs[0].0.contains("Int(350000)"), "{:?}", runs[0]);
    for run in &runs {
        assert_eq!((&run.0, run.1), (&runs[0].0, runs[0].1), "{runs:?}");
    }
    assert_eq!((runs[0].2, runs[2].2), (0, 0), "{runs:?}");
    assert!(runs[1].2 > 0 && runs[3].2 > 0, "{runs:?}");
}

#[test]
fn pending_matches_the_native_facade_across_restores() {
    const CELL: &str = "\
import asyncio
x = fetch(1, 'two', [2.5, None, (b'\\x00',)], k={'a': 10 ** 30})
async def main():
    return await asyncio.gather(slow(1), slow(2))
asyncio.run(main())
";
    let engine = Engine::new(EngineConfig::new().with_limits(LIMITS));
    // Pooled with two slots, so each restore reuses the slot the last freed.
    let mut config = RuntimeConfig::default();
    config.pool_instances = Some(2);
    let rt = Runtime::new(&guest(), config).unwrap();
    let options = SessionOptions::new().with_limits(LIMITS);
    let functions = HostModule::untyped("", &["fetch", "slow"]);
    let mut n = micro_monty::Session::new(&engine).unwrap();
    let mut w = rt.session(&options).unwrap();
    n.define(&functions).unwrap();
    w.define(&functions).unwrap();
    assert_eq!(w.pending().unwrap(), None);
    let mut a = n.start(&engine.compile(CELL, "p.py").unwrap());
    assert_eq!(w.start(CELL, "p.py").unwrap(), a);
    let mut stops = 0;
    while !matches!(a, Progress::Complete(_)) {
        let stop = n.pending();
        assert_eq!(stop.as_ref(), Some(&a));
        assert_eq!(w.pending().unwrap(), stop);
        let mut from_native = rt.restore(&n.snapshot().unwrap(), &options).unwrap();
        assert_eq!(from_native.pending().unwrap(), stop);
        let from_wasm = engine.restore(&w.snapshot(None).unwrap()).unwrap();
        assert_eq!(from_wasm.pending(), stop);
        stops += 1;
        let answer = match &a {
            Progress::HostCall { name, .. } if name == "fetch" => Resume::Value(HostValue::None),
            Progress::HostCall { .. } => Resume::Future,
            Progress::Waiting { calls } => {
                Resume::Batch(vec![(calls[0], Ok(HostValue::Int(calls[0].cast_signed())))])
            }
            _ => break,
        };
        a = n.resume(answer.clone()).unwrap();
        assert_eq!(w.resume(&answer).unwrap(), a);
    }
    assert!(matches!(a, Progress::Complete(_)), "{a:?}");
    assert_eq!((n.pending(), w.pending().unwrap()), (None, None));
    // fetch, two slow calls, two waits.
    assert_eq!(stops, 5);
}

/// A requested park is the guest's to take at its next safepoint: one
/// stretch it does not run, here the host's output sink holding the thread
/// past the grace (as a preempted thread would), counts as one tick of it.
/// The grace is 10 ticks, so a loaded machine that also preempts the guest
/// once or twice on its way to the park check does not trap it either (with
/// 2 ticks, one run in a loaded `cargo xtask check` did [M]).
#[test]
fn time_the_guest_does_not_run_does_not_trap_a_requested_park() {
    let mut config = RuntimeConfig::default();
    config.park_grace = std::time::Duration::from_millis(100);
    config.park_grace_per_mib = std::time::Duration::ZERO;
    let rt = Runtime::new(&guest(), config).unwrap();
    let options = SessionOptions::new().with_limits(LIMITS);
    let mut w = rt.session(&options).unwrap();
    let park = w.park_handle();
    w.set_output(Box::new(move |_, _| {
        park.request();
        std::thread::sleep(std::time::Duration::from_millis(300));
    }));
    let p = w
        .start("print(1)\nfor i in range(10**5): pass\n7", "<p>")
        .unwrap();
    assert_eq!(
        p,
        Progress::Parked {
            reason: ParkReason::Requested
        }
    );
}

/// A park the host requests is `Requested` wherever the stop is read: the
/// progress, `pending`, and its image restored on either side. Reporting
/// it takes the request, so the cell then runs to the end.
#[test]
fn a_requested_park_stays_requested_in_pending_and_in_its_image() {
    let engine = Engine::new(EngineConfig::new().with_limits(LIMITS));
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let options = SessionOptions::new().with_limits(LIMITS);
    let mut w = rt.session(&options).unwrap();
    let parked = Progress::Parked {
        reason: ParkReason::Requested,
    };
    w.park_handle().request();
    let p = w.start("for i in range(10**5): pass\n7", "<p>").unwrap();
    assert_eq!(p, parked);
    assert_eq!(w.pending().unwrap().as_ref(), Some(&parked));
    let image = w.snapshot(None).unwrap();
    assert_eq!(
        engine.restore(&image).unwrap().pending().as_ref(),
        Some(&parked)
    );
    let mut r = rt.restore(&image, &options).unwrap();
    assert_eq!(r.pending().unwrap().as_ref(), Some(&parked));
    let p = w.resume(&Resume::Continue).unwrap();
    assert!(
        matches!(p, Progress::Complete(Some(ref v)) if v.repr == "7"),
        "{p:?}"
    );
}

/// A park request no running cell consumed (the cell completed, or waits at
/// a host call) must not cost the instance once the grace period passes:
/// the grace counts from the start of the call that should park.
#[test]
fn a_park_request_between_calls_parks_the_next_call_instead_of_trapping() {
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).expect("guest");
    let mut s = rt.session(&SessionOptions::default()).expect("session");
    let p = s.start("1", "<a>").expect("starts");
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    s.park_handle().request();
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert_eq!(s.fuel_wanted().expect("no trap"), 0);
    // `f` is typed: its definition is generated code the guest runs with
    // the request pending and the clock `op::START` armed, and it must not
    // park there (the request is the next cell's).
    s.define(&HostModule {
        name: "t".into(),
        functions: vec![
            HostSignature {
                name: "f".into(),
                ..HostSignature::default()
            },
            HostSignature::any("g"),
        ],
        classes: Vec::new(),
        constants: Vec::new(),
        exceptions: Vec::new(),
    })
    .expect("defines");
    let p = s
        .start("import t\nt.f()\nfor i in range(10**6): pass\n2", "<b>")
        .expect("starts");
    // The stale request parks the cell at its first safepoint, or the cell
    // reaches the host call; either way, no trap.
    let p = match p {
        Progress::Parked { .. } => s.resume(&Resume::Continue).expect("resumes"),
        p => p,
    };
    assert!(matches!(p, Progress::HostCall { .. }), "{p:?}");
    // A slow tool; meanwhile the host asks the cell to park.
    s.park_handle().request();
    std::thread::sleep(std::time::Duration::from_millis(250));
    let p = s.resume(&Resume::Value(HostValue::None)).expect("no trap");
    assert!(
        matches!(
            p,
            Progress::Parked {
                reason: ParkReason::Requested
            }
        ),
        "{p:?}"
    );
}

/// A collection cannot park, and over a nearly full default heap (2M
/// `[i, str(i)]`, about 200 MiB live) it takes 85–120 ms on the guest [M]:
/// longer than a fixed 100 ms grace, which trapped this run 3 times in 3.
/// The grace grows with the memory limit, so park requests landing in
/// those collections wait for them instead of losing the instance.
#[test]
fn a_park_request_during_a_long_collection_does_not_trap() {
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).expect("guest");
    let mut s = rt.session(&SessionOptions::default()).expect("session");
    let fill = "big = [[i, str(i)] for i in range(2_000_000)]";
    assert!(matches!(s.start(fill, "<f>"), Ok(Progress::Complete(_))));
    let handle = s.park_handle();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let asking = Arc::clone(&stop);
    let asker = std::thread::spawn(move || {
        while !asking.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(3));
            handle.request();
        }
    });
    let mut parks = 0;
    let mut p = s.start("for i in range(1_500_000):\n    y = [i]", "<l>");
    while let Ok(Progress::Parked { .. }) = p {
        parks += 1;
        p = s.resume(&Resume::Continue);
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    asker.join().unwrap();
    assert!(matches!(p, Ok(Progress::Complete(_))), "{p:?}");
    assert!(parks > 0);
}

/// The grace still bounds a guest that runs without parking: with a 1 ms
/// grace (one tick), a request pending while the guest copies 64 MB, one
/// `memory.copy` of about 50 ms [M] that reaches no safepoint and no epoch
/// check, is at least a tick and the grace old at the guest's next epoch
/// check, which interrupts it: in the first copy, at most 57 ms into the
/// cell idle [M]. Without the interrupt every copy ends in a park and the cell
/// completes. (With 50 or 100 ms the guest parks within 5 to 12 ms of each
/// request and never traps [M, reviewer]; the unit tests of `ParkClock`
/// hold the rule for a grace of many ticks.)
///
/// The guest must run past the grace by more than a tick for that. A loop
/// that parks 0 to 1.8 ms after each request, as this test's cell did, is
/// interrupted only if a tick happens to land in a request's second
/// millisecond: on a loaded machine the asker and the ticker wake on the
/// same timer grid, every tick found a request under 0.6 ms old, and the
/// cell completed in 9 of 60 runs [M].
#[test]
fn a_guest_running_past_the_grace_is_still_interrupted() {
    let mut config = RuntimeConfig::default();
    config.park_grace = std::time::Duration::from_millis(1);
    config.park_grace_per_mib = std::time::Duration::ZERO;
    let rt = Runtime::new(&guest(), config).expect("guest");
    // Disable `park_poll` so the guest ignores the cooperative park flag and
    // exercises wasmtime's epoch-grace last-resort interrupt.
    let mut opts = SessionOptions::default();
    opts.park_poll = false;
    let mut s = rt.session(&opts).expect("session");
    let fill = "a = bytearray(64_000_000)";
    assert!(matches!(s.start(fill, "<f>"), Ok(Progress::Complete(_))));
    let handle = s.park_handle();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let asking = Arc::clone(&stop);
    let asker = std::thread::spawn(move || {
        while !asking.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(3));
            handle.request();
        }
    });
    // Twenty copies: each alone is long enough to be interrupted.
    let mut p = s.start("for i in range(20):\n    b = bytes(a)", "<l>");
    while let Ok(Progress::Parked { .. }) = p {
        p = s.resume(&Resume::Continue);
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    asker.join().unwrap();
    assert!(matches!(p, Err(Error::Trap(_))), "{p:?}");
}

/// `call_budget` is measured from each export call's start, not from the
/// session's creation: a session idle past its budget still runs a short
/// cell (each call restarts the park clock, `Session::call`).
#[test]
fn the_call_budget_counts_from_the_call_not_the_session() {
    let mut config = RuntimeConfig::default();
    config.call_budget = Some(std::time::Duration::from_millis(500));
    let rt = Runtime::new(&guest(), config).unwrap();
    let mut s = rt
        .session(&SessionOptions::new().with_limits(LIMITS))
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1_000));
    let p = s.start("for i in range(1000): pass\n7", "<b>").unwrap();
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
}

/// A snapshot cannot park partway through writing an image. A park
/// request pending during it (the cell had parked for fuel when a
/// supervisor asked it to stop) waits for the next call instead of costing
/// the instance and its image, and so does the read of the result that
/// follows a call that cannot park (the image, or a capture's, reset's or
/// snapshot's error). The ticker spins, so the epoch moves between each
/// such call and its read: with no grace, a read that counted the request
/// trapped every time.
#[test]
fn a_park_request_pending_during_a_snapshot_does_not_trap() {
    let mut config = RuntimeConfig::default();
    config.epoch_tick = std::time::Duration::ZERO;
    config.park_grace = std::time::Duration::ZERO;
    config.park_grace_per_mib = std::time::Duration::ZERO;
    let rt = Runtime::new(&guest(), config).expect("guest");
    let mut s = rt.session(&SessionOptions::default()).expect("session");
    let fill = "big = [[i, i + 1] for i in range(1_000)]";
    assert!(matches!(s.start(fill, "<f>"), Ok(Progress::Complete(_))));
    let saved = SessionTemplate::capture(&mut s).expect("captures");
    let mut sibling = saved.instantiate().expect("instantiates");
    sibling.define(&module()).expect("defines");
    s.set_fuel(Some(1_000)).expect("fuel");
    let p = s.start("for i in range(10_000): pass\nlen(big)", "<l>");
    assert!(
        matches!(
            p,
            Ok(Progress::Parked {
                reason: ParkReason::Fuel,
                ..
            })
        ),
        "{p:?}"
    );
    s.park_handle().request();
    sibling.park_handle().request();
    assert!(matches!(
        SessionTemplate::capture(&mut s),
        Err(Error::Snapshot(SnapshotError::Busy))
    ));
    // The sibling's definitions differ from the template's, so the guest
    // refuses the reset and the host reads its error.
    let reset = sibling.reset_to(&saved);
    assert!(
        matches!(reset, Err(ref e) if !matches!(e, Error::Trap(_))),
        "{reset:?}"
    );
    assert!(matches!(
        s.snapshot(Some(1)),
        Err(Error::Snapshot(SnapshotError::TooLarge))
    ));
    let image = s.snapshot(None).expect("no trap");
    let mut r = rt
        .restore(&image, &SessionOptions::default())
        .expect("restores");
    r.set_fuel(None).expect("fuel");
    let p = r.resume(&Resume::Continue).expect("resumes");
    assert!(
        matches!(p, Progress::Complete(Some(ref v)) if v.repr == "1000"),
        "{p:?}"
    );
}

/// Only `start` and `resume` run a cell, so only they can park. A park
/// request pending during any other call waits for the next of those, as
/// during a snapshot: a definition (whose generated code the guest runs), a
/// reset (which runs it again), `setup_done`'s collection, a template, the
/// getters and `cancel`. The ticker spins and there is no grace, so each of
/// them that counted the request trapped at its first epoch check. The
/// request stays for the next `start`, which counts it: the cell parks for
/// it, or, with no grace, the instance traps first.
#[test]
fn a_park_request_pending_outside_start_and_resume_does_not_trap() {
    let mut config = RuntimeConfig::default();
    config.epoch_tick = std::time::Duration::ZERO;
    config.park_grace = std::time::Duration::ZERO;
    config.park_grace_per_mib = std::time::Duration::ZERO;
    let rt = Runtime::new(&guest(), config).expect("guest");
    let mut s = rt
        .session(&SessionOptions::new().with_limits(LIMITS))
        .expect("session");
    let fill = "big = [[i, str(i)] for i in range(20_000)]";
    assert!(matches!(s.start(fill, "<f>"), Ok(Progress::Complete(_))));
    let saved = SessionTemplate::capture(&mut s).expect("captures");
    s.park_handle().request();
    s.reset_to(&saved).expect("resets to the template");
    s.define(&module()).expect("defines");
    s.setup_done().expect("setup done");
    s.reset().expect("resets");
    s.setup_done().expect("setup done again");
    drop(SessionTemplate::capture(&mut s).expect("captures again"));
    s.snapshot(None).expect("snapshot");
    assert_eq!(s.cancel(), Ok(false));
    assert_eq!(s.phase(), Ok(Phase::Idle));
    assert_eq!(s.pending(), Ok(None));
    assert_eq!(s.fuel_wanted(), Ok(0));
    s.set_fuel(Some(1_000)).expect("fuel");
    s.call_log().expect("call log");
    s.environment().expect("environment");
    assert!(s.stubs().expect("stubs").iter().any(|(m, _)| m == "tools"));
    let modules = s.host_modules().expect("host modules");
    assert!(modules.iter().any(|m| m.name == "tools"));
    assert!(!s.is_dead());
    let p = s.start("for i in range(10_000): pass", "<l>");
    assert!(
        matches!(
            p,
            Ok(Progress::Parked {
                reason: ParkReason::Requested
            }) | Err(Error::Trap(_))
        ),
        "{p:?}"
    );
}

/// The precompiled cache is keyed on the module's content, not its mtime: a
/// guest replaced by different bytes with an older mtime (`cp -p`) is
/// compiled anew instead of loading the stale native code.
#[test]
fn the_precompiled_cache_follows_the_module_content_not_its_mtime() {
    let dir = std::env::temp_dir().join(format!("mmw-cache-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wasm = dir.join("guest.wasm");
    std::fs::copy(guest(), &wasm).unwrap();
    let caches = || {
        let mut v: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| {
                std::path::Path::new(n)
                    .extension()
                    .is_some_and(|ext| ext == "cwasm")
            })
            .collect();
        v.sort();
        v
    };
    let mut config = RuntimeConfig::default();
    config.precompiled = true;
    drop(Runtime::new(&wasm, config.clone()).expect("guest"));
    let first = caches();
    assert_eq!(first.len(), 1, "{first:?}");
    // Still valid: a custom section ("mmxx", empty payload) at the end.
    let mut bytes = std::fs::read(&wasm).unwrap();
    bytes.extend_from_slice(&[0, 5, 4, b'm', b'm', b'x', b'x']);
    std::fs::write(&wasm, &bytes).unwrap();
    let cache_time = std::fs::metadata(dir.join(&first[0]))
        .unwrap()
        .modified()
        .unwrap();
    let older = cache_time - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&wasm)
        .unwrap()
        .set_modified(older)
        .unwrap();
    let rt = Runtime::new(&wasm, config).expect("replaced guest");
    let mut s = rt.session(&SessionOptions::default()).expect("session");
    let p = s.start("1", "<a>").expect("starts");
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    let second = caches();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        second.len(),
        2,
        "a new cache for the new content: {second:?}"
    );
}

/// `op::SETUP_DONE` is `Session::setup_done`: after it, a setup's code does
/// not count toward code reclamation, so the cell that follows the setup
/// does not reclaim. Seen in the image, which neither side can count
/// collections through: the setup dropped one of its compilation units
/// (`extra`, 8 KiB of docstring), and that unit is still in the image
/// after a cell when the setup was marked done, and gone when it was not.
/// The same after a restore of the setup's image, which was taken before
/// the mark and so holds the unmarked count.
#[test]
fn setup_done_matches_the_native_facade() {
    const CELL: &str = "tool_3(1, 2, 3)[0]";
    let extra = format!(
        "def extra(x):\n    '''{}'''\n    return x\n",
        "x".repeat(8192)
    );
    // Past the 16 KiB of new code after which a cell's start reclaims.
    let mut tools = String::new();
    for i in 0..64 {
        write!(
            tools,
            "def tool_{i}(first, second=None, *rest, **options):\n    \
             '''Tool {i}: gathers its arguments.'''\n    \
             gathered = [first, second, len(rest), sorted(options), 'tool_{i}']\n    \
             for item in rest:\n        gathered.append((item, 'tool_{i}'))\n    \
             return gathered\n"
        )
        .unwrap();
    }
    tools.push_str("del extra\n");

    let engine = Engine::new(EngineConfig::new().with_limits(LIMITS));
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let options = SessionOptions::new().with_limits(LIMITS);

    // (the cell's result, the setup's image, the image after the cell)
    let native = |mark: bool, from: Option<&[u8]>| {
        let mut s = if let Some(image) = from {
            engine.restore(image).unwrap()
        } else {
            let mut s = micro_monty::Session::new(&engine).unwrap();
            for src in [&extra, &tools] {
                let p = s.start(&engine.compile(src, "setup.py").unwrap());
                assert_eq!(p, Progress::Complete(None));
            }
            s
        };
        let setup = s.snapshot().unwrap();
        if mark {
            s.setup_done();
        }
        let p = s.start(&engine.compile(CELL, "c.py").unwrap());
        (format!("{p:?}"), setup, s.snapshot().unwrap().len())
    };
    let wasm = |mark: bool, from: Option<&[u8]>| {
        let mut s = if let Some(image) = from {
            rt.restore(image, &options).unwrap()
        } else {
            let mut s = rt.session(&options).unwrap();
            for src in [&extra, &tools] {
                assert_eq!(s.start(src, "setup.py").unwrap(), Progress::Complete(None));
            }
            s
        };
        let setup = s.snapshot(None).unwrap();
        if mark {
            s.setup_done().unwrap();
        }
        let p = s.start(CELL, "c.py").unwrap();
        (format!("{p:?}"), setup, s.snapshot(None).unwrap().len())
    };

    let (n_plain, n_marked) = (native(false, None), native(true, None));
    let (w_plain, w_marked) = (wasm(false, None), wasm(true, None));
    // The mark changes no result, and the guest does as the facade does.
    assert!(n_plain.0.contains("repr: \"1\""), "{}", n_plain.0);
    for run in [&n_marked, &w_plain, &w_marked] {
        assert_eq!(run.0, n_plain.0);
    }
    assert_eq!((w_plain.2, w_marked.2), (n_plain.2, n_marked.2));
    // Absolute: unmarked, the cell's start reclaimed `extra`'s unit.
    assert!(
        n_marked.2 > n_plain.2 + 8192,
        "{} and {}",
        n_marked.2,
        n_plain.2
    );
    assert!(n_plain.1.len() > n_plain.2 + 8192);

    // After a restore of the setup's image (each side the other's), taken
    // before the mark, the session counts as the unmarked one did, and
    // marking it does as on the original.
    let (n_setup, w_setup) = (&n_plain.1, &w_plain.1);
    let restored = [
        native(false, Some(w_setup)),
        native(true, Some(w_setup)),
        wasm(false, Some(n_setup)),
        wasm(true, Some(n_setup)),
    ];
    for (run, len) in restored
        .iter()
        .zip([n_plain.2, n_marked.2, n_plain.2, n_marked.2])
    {
        assert_eq!(run.0, n_plain.0);
        assert_eq!(run.2, len);
    }
}

/// An image crosses pointer widths with what it holds of the code charge:
/// the room of each code's tables, and the code loaded since the last
/// reclamation between cells as a count of the writer's bytes. The charge
/// itself is the restoring target's own. A session restored on the other
/// target, before or after a reclamation, goes on through further loads
/// with the results and fuel of the session that ran there from the start,
/// and writes that session's image: at once when the image was taken after
/// a reclamation with nothing loaded since, else from the next reclamation
/// on (until then its count of loaded code is the writer's).
#[test]
fn a_session_restored_on_the_other_width_goes_on_as_one_that_ran_there() {
    fn defs(tag: &str, n: usize) -> String {
        let mut src = String::new();
        for i in 0..n {
            writeln!(
                src,
                "def {tag}{i}(x, y=1):\n    z = x + y * {i}\n    return [z, '{tag}{i}', (x, y)]"
            )
            .unwrap();
        }
        src
    }
    fn cell(round: usize) -> String {
        let mut src = defs(&format!("t{round}"), 30);
        writeln!(
            src,
            "\nr{round} = json.dumps([t{round}0(1), kept{round}(2)])"
        )
        .unwrap();
        for i in 0..30 {
            writeln!(src, "del t{round}{i}").unwrap();
        }
        write!(src, "r{round}").unwrap();
        src
    }
    const TOTAL: u64 = 1 << 40;
    let engine = Engine::new(EngineConfig::new().with_limits(LIMITS));
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).unwrap();
    let options = SessionOptions::new().with_limits(LIMITS);
    let mut n = micro_monty::Session::new(&engine).unwrap();
    let mut w = rt.session(&options).unwrap();
    // The settings an image holds, as the guest's options record has them.
    n.set_host_args(options.host_args);
    n.set_fuel_total(Some(TOTAL));
    w.set_fuel_total(Some(TOTAL)).unwrap();
    let setup = [
        format!("import json\n{}", defs("kept", 40)),
        "def dead(a):\n    return a + 1\ndel dead".to_owned(),
    ];
    let step = |n: &mut micro_monty::Session, w: &mut mm_wasm_host::Session, src: &str| {
        let p = n.start(&engine.compile(src, "c.py").unwrap());
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
        assert_eq!(w.start(src, "c.py").unwrap(), p);
        assert_eq!(w.fuel_total().unwrap(), n.fuel_total());
    };
    for src in &setup {
        step(&mut n, &mut w, src);
    }
    // (taken before round, restored on wasm, restored natively, the first
    // round after which each wrote the image of the session beside it)
    let mut crossed = Vec::new();
    for round in 0..10 {
        if round == 0 || round == 4 {
            let on_wasm = rt.restore(&n.snapshot().unwrap(), &options).unwrap();
            let on_native = engine.restore(&w.snapshot(None).unwrap()).unwrap();
            crossed.push((round, on_wasm, on_native, None::<usize>));
        }
        let src = cell(round);
        step(&mut n, &mut w, &src);
        let (ni, wi) = (n.snapshot().unwrap(), w.snapshot(None).unwrap());
        for (from, on_wasm, on_native, same_from) in &mut crossed {
            step(on_native, on_wasm, &src);
            assert_eq!(on_native.fuel_total(), n.fuel_total(), "round {round}");
            let same = on_wasm.snapshot(None).unwrap() == wi && on_native.snapshot().unwrap() == ni;
            if same {
                same_from.get_or_insert(round);
            }
            assert!(
                same || same_from.is_none(),
                "round {round}, crossed before round {from}: the images part again"
            );
        }
    }
    // The first image held code loaded since a reclamation, so its count
    // was the writer's until the next one; the second was taken after
    // reclamations had begun, and agrees after one cell.
    let same_from: Vec<_> = crossed.iter().map(|c| (c.0, c.3)).collect();
    assert_eq!(same_from, [(0, Some(1)), (4, Some(4))]);
}

/// `mm_host.park_poll` cuts a long backtracking regex cleanly mid-step without
/// trapping, and the parked state snapshots and resumes to the exact result.
#[test]
fn park_poll_interrupts_mid_native_regex_and_resumes() {
    let mut config = RuntimeConfig::default();
    config.park_grace = std::time::Duration::from_millis(200);
    config.park_grace_per_mib = std::time::Duration::ZERO;
    let rt = Runtime::new(&guest(), config).expect("guest");
    let options = SessionOptions::new().with_limits(LIMITS);
    let mut w = rt.session(&options).expect("session");
    assert!(matches!(
        w.start("import re", "<setup>"),
        Ok(Progress::Complete(_))
    ));
    let handle = w.park_handle();
    let asker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(5));
        handle.request();
    });
    let t = std::time::Instant::now();
    let p = w
        .start("re.search(r'(a+)+b', 'a' * 26) is None", "<re>")
        .expect("parks cleanly without trap");
    let elapsed = t.elapsed();
    asker.join().unwrap();
    assert_eq!(
        p,
        Progress::Parked {
            reason: ParkReason::Requested
        }
    );
    assert!(elapsed < std::time::Duration::from_secs(2), "{elapsed:?}");
    let img = w.snapshot(None).expect("snapshot");
    let mut restored = rt.restore(&img, &options).expect("restore");
    assert_eq!(restored.pending().unwrap(), Some(p));
    assert!(restored.cancel().unwrap());
    assert!(matches!(
        restored.start("1 + 1", "<ok>"),
        Ok(Progress::Complete(Some(c))) if c.repr == "2"
    ));

    // A regex workload that finishes quickly after resuming from a mid-step park.
    let mut w2 = rt.session(&options).expect("session");
    assert!(matches!(
        w2.start("import re", "<setup>"),
        Ok(Progress::Complete(_))
    ));
    let handle2 = w2.park_handle();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let asking = Arc::clone(&stop);
    let asker2 = std::thread::spawn(move || {
        while !asking.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(3));
            handle2.request();
        }
    });
    let mut parks = 0;
    let mut p = w2
        .start(
            "sum(re.search(r'(a+)+b', 'a' * 19) is None for _ in range(10))",
            "<re2>",
        )
        .expect("starts");
    while p
        == (Progress::Parked {
            reason: ParkReason::Requested,
        })
    {
        parks += 1;
        if parks == 1 {
            let snap = w2.snapshot(None).expect("snap");
            w2 = rt.restore(&snap, &options).expect("restore");
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        p = w2.resume(&Resume::Continue).expect("resumes");
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    asker2.join().unwrap();
    assert!(parks >= 1, "expected at least one mid-regex park");
    assert!(
        matches!(p, Progress::Complete(Some(ref c)) if c.repr == "10"),
        "{p:?}"
    );
}

/// `mm_host.park_poll` cuts large `bytes(bytearray)` copies and `str.replace`
/// cleanly mid-step, and resuming across a snapshot produces the exact result.
#[test]
fn park_poll_interrupts_mid_native_bytes_and_str_and_resumes() {
    let mut config = RuntimeConfig::default();
    config.park_grace = std::time::Duration::from_millis(200);
    config.park_grace_per_mib = std::time::Duration::ZERO;
    let rt = Runtime::new(&guest(), config).expect("guest");
    let options = SessionOptions::default();
    let mut s = rt.session(&options).expect("session");
    assert!(matches!(
        s.start(
            "a = bytearray(32_000_000)\ntext = 'ab' * 1_500_000",
            "<fill>"
        ),
        Ok(Progress::Complete(_))
    ));
    let handle = s.park_handle();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let asking = Arc::clone(&stop);
    let asker = std::thread::spawn(move || {
        while !asking.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(2));
            handle.request();
        }
    });
    let mut parks = 0;
    let mut p = s
        .start(
            "b = bytes(a)\nc = text.replace('a', 'xyz')\n(len(b), len(c))",
            "<work>",
        )
        .expect("starts without trap");
    while p
        == (Progress::Parked {
            reason: ParkReason::Requested,
        })
    {
        parks += 1;
        if parks == 1 {
            let snap = s.snapshot(None).expect("snap");
            s = rt.restore(&snap, &options).expect("restore");
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        p = s.resume(&Resume::Continue).expect("resumes");
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    asker.join().unwrap();
    assert!(parks >= 1, "expected at least one mid-native park");
    assert!(
        matches!(p, Progress::Complete(Some(ref c)) if c.repr == "(32000000, 6000000)"),
        "{p:?}"
    );
}

/// A park request that was not consumed by a short completing cell stays
/// pending for the next cell, and clears only on `ParkReason::Requested`.
#[test]
fn park_poll_survives_complete_and_clears_only_on_requested_park() {
    let rt = Runtime::new(&guest(), RuntimeConfig::default()).expect("guest");
    let options = SessionOptions::new().with_limits(LIMITS);
    let mut s = rt.session(&options).expect("session");
    s.park_handle().request();
    // A tiny cell finishes without reaching a safepoint: request stays pending.
    assert!(matches!(
        s.start("1 + 1", "<short>"),
        Ok(Progress::Complete(Some(c))) if c.repr == "2"
    ));
    // The next cell sees the pending request and consumes it on Requested park.
    assert_eq!(
        s.start("for i in range(10_000): pass\n42", "<loop>")
            .expect("parks"),
        Progress::Parked {
            reason: ParkReason::Requested
        }
    );
    // Consumed: resuming runs straight to completion.
    assert!(matches!(
        s.resume(&Resume::Continue).expect("resumes"),
        Progress::Complete(Some(c)) if c.repr == "42"
    ));
}
