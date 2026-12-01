//! In-process compilation and persistent-session measurements. Run on an idle
//! machine with `cargo run --release -p micro-monty --example session_bench`.
//! Times include allocation and dropping compiled code, not process startup.
//! Snapshot sizes are serialized bytes, not RSS or peak memory. The typed
//! `define` rows time one define of each module shape on a new Engine (cold)
//! and on one that compiled it before (warm), the image it adds with the host
//! code stored and not, and the cost of a call to a typed function.

use micro_monty::{
    Engine, EngineConfig, HostClass, HostModule, HostParam, HostSignature, HostValue, Limits,
    ParamKind, Progress, Resume, Session,
};
use std::{hint::black_box, process::ExitCode, time::Instant};

fn main() -> ExitCode {
    match measure() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn measure() -> Result<(), String> {
    let engine = Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(16 << 20)));
    for (name, source, reps) in [
        ("small", "rows = [{'x': i, 'y': str(i)} for i in range(100)]\n[x['y'] for x in rows if x['x'] % 3 == 0]".to_owned(), 1000),
        ("large", format!("x = 0\n{}", "x = x + 1\n".repeat(5000)), 40),
    ] {
        engine.compile(&source, "bench.py").map_err(|e| e.to_string())?;
        let mut times = Vec::new();
        for _ in 0..7 {
            let start = Instant::now();
            for _ in 0..reps {
                black_box(engine.compile(black_box(&source), "bench.py").map_err(|e| e.to_string())?);
            }
            times.push(start.elapsed().as_nanos() / reps);
        }
        println!("[M] compile {name}: source_bytes={} samples_ns={times:?}", source.len());
    }
    let mut session = Session::new(&engine).map_err(|e| e.traceback)?;
    let source = format!("#{}\npass", "x".repeat(128 * 1024));
    let code = engine
        .compile(&source, "retention.py")
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    for _ in 0..256 {
        match session.start(&code) {
            Progress::Complete(_) => {}
            Progress::Error(e) => return Err(e.traceback),
            _ => return Err("unexpected suspension".to_owned()),
        }
    }
    let elapsed = start.elapsed().as_micros();
    let snapshot = session.snapshot().map_err(|e| e.to_string())?;
    println!(
        "[M] reused_cells=256 elapsed_us={elapsed} snapshot_bytes={}",
        snapshot.len()
    );
    session = engine.restore(&snapshot).map_err(|e| e.to_string())?;
    session.reset().map_err(|e| e.traceback)?;
    println!(
        "[M] restored_reset_snapshot_bytes={}",
        session.snapshot().map_err(|e| e.to_string())?.len()
    );
    define()?;
    calls()
}

fn param(name: &str, annotation: &str, default: Option<HostValue>) -> HostParam {
    HostParam {
        name: name.to_owned(),
        annotation: annotation.to_owned(),
        default,
        kind: ParamKind::PositionalOrKeyword,
    }
}

fn typed(name: &str, params: Vec<HostParam>) -> HostSignature {
    HostSignature {
        name: name.to_owned(),
        params,
        returns: "dict".to_owned(),
        doc: format!("{name}: does a thing."),
        dict_as_kwargs: false,
    }
}

/// `n` typed functions of two checked parameters.
fn functions(n: usize) -> HostModule {
    HostModule {
        name: "tools".to_owned(),
        functions: (0..n)
            .map(|i| {
                typed(
                    &format!("f{i}"),
                    vec![param("query", "str", None), param("limit", "int", None)],
                )
            })
            .collect(),
        ..HostModule::default()
    }
}

/// `n` host classes of 10 fields and 3 such methods.
fn classes(n: usize) -> HostModule {
    HostModule {
        name: "tools".to_owned(),
        classes: (0..n)
            .map(|i| HostClass {
                name: format!("C{i}"),
                fields: (0..10)
                    .map(|f| (format!("x{f}"), "int".to_owned()))
                    .collect(),
                methods: (0..3)
                    .map(|m| {
                        typed(
                            &format!("m{m}"),
                            vec![param("query", "str", None), param("limit", "int", None)],
                        )
                    })
                    .collect(),
                doc: String::new(),
            })
            .collect(),
        ..HostModule::default()
    }
}

/// plak's py-sdk tool surface (`conformance/codemode/real`), typed: 16
/// functions and its 12 record classes.
#[allow(clippy::too_many_lines, reason = "one table")]
fn sdk() -> HostModule {
    let none = || Some(HostValue::None);
    let class = |name: &str, fields: &[(&str, &str)]| HostClass {
        name: name.to_owned(),
        fields: fields
            .iter()
            .map(|(f, a)| ((*f).to_owned(), (*a).to_owned()))
            .collect(),
        methods: Vec::new(),
        doc: String::new(),
    };
    let s = |v: &str| Some(HostValue::Str(v.to_owned()));
    let i = |v: i64| Some(HostValue::Int(v));
    let no = || Some(HostValue::Bool(false));
    HostModule {
        name: "sdk".to_owned(),
        classes: vec![
            class("Ref", &[("id", "str")]),
            class(
                "Omission",
                &[
                    ("what", "str"),
                    ("count", "int"),
                    ("bytes", "int"),
                    ("full", "Ref | None"),
                ],
            ),
            class(
                "Image",
                &[
                    ("id", "str"),
                    ("path", "str"),
                    ("media_type", "str"),
                    ("bytes", "int"),
                    ("width", "int | None"),
                    ("height", "int | None"),
                ],
            ),
            class(
                "File",
                &[
                    ("path", "str"),
                    ("text", "str"),
                    ("first_line", "int"),
                    ("lines", "int"),
                    ("eof", "bool"),
                    ("revision", "str"),
                    ("image", "Image | None"),
                    ("omitted", "Omission | None"),
                ],
            ),
            class(
                "Entry",
                &[("path", "str"), ("kind", "str"), ("size", "int")],
            ),
            class(
                "Listing",
                &[("entries", "list"), ("omitted", "Omission | None")],
            ),
            class("Hit", &[("path", "str"), ("line", "int"), ("text", "str")]),
            class("Hits", &[("hits", "list"), ("omitted", "Omission | None")]),
            class("Job", &[("id", "str")]),
            class(
                "ProcResult",
                &[
                    ("job", "Job"),
                    ("status", "str"),
                    ("exit_code", "int | None"),
                    ("output", "str"),
                    ("omitted", "Omission | None"),
                ],
            ),
            class("Slot", &[("name", "str"), ("bytes", "int")]),
            class("Step", &[("text", "str"), ("status", "str")]),
        ],
        functions: vec![
            typed(
                "read",
                vec![
                    param("target", "str | Ref", None),
                    param("lines", "list | None", none()),
                ],
            ),
            typed(
                "list",
                vec![
                    param("path", "str", s(".")),
                    param("glob", "str | None", none()),
                    param("depth", "int", i(1)),
                ],
            ),
            typed(
                "grep",
                vec![
                    param("pattern", "str", None),
                    param("path", "str", s(".")),
                    param("glob", "str | None", none()),
                ],
            ),
            typed("apply", vec![param("ops", "list", None)]),
            typed(
                "run",
                vec![
                    param("argv", "list", None),
                    param("cwd", "str | None", none()),
                    param("stdin", "str | None", none()),
                    param("timeout_s", "int", i(120)),
                ],
            ),
            typed(
                "shell",
                vec![
                    param("cmd", "str", None),
                    param("cwd", "str | None", none()),
                    param("stdin", "str | None", none()),
                    param("timeout_s", "int", i(120)),
                ],
            ),
            typed(
                "start",
                vec![
                    param("cmd", "str", None),
                    param("cwd", "str | None", none()),
                    param("tty", "bool", no()),
                    param("stdin", "bool", no()),
                ],
            ),
            typed("poll", vec![param("job", "Job", None)]),
            typed(
                "stdin",
                vec![
                    param("job", "Job", None),
                    param("data", "str", None),
                    param("close", "bool", no()),
                ],
            ),
            typed("cancel", vec![param("job", "Job", None)]),
            typed(
                "join",
                vec![param("job", "Job", None), param("timeout_s", "int", None)],
            ),
            typed(
                "state_get",
                vec![param("name", "str", None), param("default", "", none())],
            ),
            typed(
                "state_put",
                vec![param("name", "str", None), param("value", "", None)],
            ),
            typed("state_list", Vec::new()),
            typed("state_drop", vec![param("name", "str", None)]),
            typed("plan_update", vec![param("items", "list", None)]),
        ],
        ..HostModule::default()
    }
}

fn engine(code_in_images: bool) -> Engine {
    Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(256 << 20)))
        .with_host_code_in_snapshots(code_in_images)
}

fn median_ms(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn define() -> Result<(), String> {
    let shapes = [
        ("1 function", functions(1), 15),
        ("10 functions", functions(10), 15),
        ("sdk surface", sdk(), 15),
        ("100 functions", functions(100), 15),
        ("1000 functions", functions(1000), 5),
        ("100 classes", classes(100), 5),
    ];
    for (name, module, reps) in shapes {
        let mut cold = Vec::new();
        for _ in 0..reps {
            let mut s = Session::new(&engine(true)).map_err(|e| e.traceback)?;
            let start = Instant::now();
            s.define(&module).map_err(|e| e.to_string())?;
            cold.push(start.elapsed().as_secs_f64() * 1e3);
        }
        let warm_engine = engine(true);
        let mut warm = Vec::new();
        for _ in 0..=reps {
            let mut s = Session::new(&warm_engine).map_err(|e| e.traceback)?;
            let start = Instant::now();
            s.define(&module).map_err(|e| e.to_string())?;
            warm.push(start.elapsed().as_secs_f64() * 1e3);
        }
        warm.remove(0);
        let mut bytes = Vec::new();
        let mut restore = Vec::new();
        for stored in [true, false] {
            let e = engine(stored);
            let mut s = Session::new(&e).map_err(|e| e.traceback)?;
            let empty = s.snapshot().map_err(|e| e.to_string())?.len();
            s.define(&module).map_err(|e| e.to_string())?;
            let image = s.snapshot().map_err(|e| e.to_string())?;
            bytes.push(image.len() - empty);
            if stored {
                for _ in 0..reps {
                    let fresh = engine(true);
                    let start = Instant::now();
                    black_box(fresh.restore(&image).map_err(|e| e.to_string())?);
                    restore.push(start.elapsed().as_secs_f64() * 1e3);
                }
            }
        }
        println!(
            "[M] define {name}: cold_ms={:.3} warm_ms={:.3} image_added_bytes stored={} keyed={} restore_ms={:.3}",
            median_ms(cold),
            median_ms(warm),
            bytes[0],
            bytes[1],
            median_ms(restore)
        );
    }
    Ok(())
}

/// Fuel and time of 100,000 calls of each kind, the loop's own subtracted.
#[allow(clippy::cast_precision_loss, reason = "small counts")]
fn calls() -> Result<(), String> {
    const N: u64 = 100_000;
    let mut f = typed(
        "f",
        vec![
            param("query", "str", None),
            param("limit", "int", None),
            param("tag", "str | None", Some(HostValue::None)),
        ],
    );
    let mut g = f.clone();
    "g".clone_into(&mut g.name);
    g.dict_as_kwargs = true;
    f.doc.clear();
    let module = HostModule {
        functions: vec![f, g, HostSignature::any("u")],
        ..HostModule::default()
    };
    let run = |call: &str| -> Result<(u64, f64), String> {
        let mut s = Session::new(&engine(true)).map_err(|e| e.traceback)?;
        s.define(&module).map_err(|e| e.to_string())?;
        let code = s
            .compile(&format!("for i in range({N}):\n    {call}\n"), "calls.py")
            .map_err(|e| e.to_string())?;
        s.set_fuel_total(Some(1 << 50));
        let start = Instant::now();
        let mut progress = s.start(&code);
        while let Progress::HostCall { .. } = progress {
            progress = s
                .resume(Resume::Value(HostValue::None))
                .map_err(|e| e.to_string())?;
        }
        let elapsed = start.elapsed().as_secs_f64();
        if !matches!(progress, Progress::Complete(_)) {
            return Err(format!("{progress:?}"));
        }
        Ok(((1 << 50) - s.fuel_total().unwrap_or(0), elapsed))
    };
    let (loop_fuel, loop_s) = run("None")?;
    for (name, call) in [
        ("untyped", "u('a', i)"),
        ("typed positional", "f('a', i, None)"),
        ("typed default", "f('a', i)"),
        ("typed keywords", "f(query='a', limit=i)"),
        ("dict_as_kwargs", "g({'query': 'a', 'limit': i})"),
    ] {
        let mut times = Vec::new();
        let mut fuel = 0;
        for _ in 0..5 {
            let (f, t) = run(call)?;
            fuel = f;
            times.push(t);
        }
        println!(
            "[M] call {name}: fuel_per_call={:.2} ns_per_call={:.0}",
            (fuel - loop_fuel) as f64 / N as f64,
            (median_ms(times) - loop_s) * 1e9 / N as f64
        );
    }
    Ok(())
}
