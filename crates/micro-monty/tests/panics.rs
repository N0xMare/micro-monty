//! Panic containment (docs/spec.md §10.3): with unwinding, an engine panic
//! inside a facade operation poisons only that session; the host and every
//! other session keep working. Panics are injected with the `test-hooks`
//! feature, which this crate's tests enable.

#![allow(clippy::expect_used, clippy::panic, reason = "tests")]

use micro_monty::{
    Engine, EngineConfig, HostModule, HostValue, Progress, PyException, ReserveErr, Resume,
    Session, SessionTemplate, SnapshotError, StateError, StatePolicy, test_hooks,
};

fn engine() -> Engine {
    Engine::new(EngineConfig::default())
}

/// A session stopped at a host call of `f`, with `x` assigned.
fn stopped(engine: &Engine) -> Session {
    let mut session = Session::new(engine).expect("session");
    session
        .define(&HostModule::untyped("", &["f"]))
        .expect("host function");
    let code = engine
        .compile("x = 41\ny = f(1)\nx + y", "t.py")
        .expect("compiles");
    assert!(matches!(session.start(&code), Progress::HostCall { .. }));
    session
}

fn is_poison_error(e: &PyException) -> bool {
    e.type_name == "SystemError"
        && e.message.contains("injected panic")
        && e.message.contains("poisoned")
}

fn is_internal_error(progress: &Progress) -> bool {
    matches!(progress, Progress::Error(e) if is_poison_error(e))
}

fn assert_wire_error(event: u32, out: &[u8]) {
    assert_eq!(event, 4); // EV_ERROR
    assert!(out.starts_with(b"\x0b\0\0\0SystemError"));
    let text = String::from_utf8_lossy(out);
    assert!(text.contains("injected panic") && text.contains("poisoned"));
}

fn assert_resume_wire_error(session: &mut Session) {
    let mut out = Vec::new();
    // Resume::Value(None)
    let Ok(event) = session.resume_wire(&[1, 0], &mut out) else {
        panic!("invalid resume");
    };
    assert_wire_error(event, &out);
}

fn assert_state_error<T>(result: Result<T, StateError>) {
    assert!(matches!(result, Err(StateError::Py(e)) if is_poison_error(&e)));
}

/// A poisoned session cannot resume execution or expose a pending call.
fn assert_poisoned(engine: &Engine, session: &mut Session) {
    assert!(session.is_poisoned());
    let mut out = Vec::new();
    assert_eq!(session.pending_to_wire(&mut out), 0); // Complete(None)
    assert_eq!(out, [0]);
    let code = engine.compile("1", "t.py").expect("compiles");
    assert!(is_internal_error(&session.start(&code)));
    assert!(is_internal_error(
        &session.resume(Resume::Continue).expect("typed error")
    ));
    assert!(is_internal_error(
        &session
            .resume(Resume::Value(HostValue::Int(1)))
            .expect("typed error")
    ));
    assert_state_error(session.export_state(StatePolicy::Skip, 1024));
    assert_state_error(session.import_state(&[]));
    out.clear();
    assert_wire_error(session.start_to_wire(&code, &mut out), &out);
    assert_resume_wire_error(session);
    assert!(
        matches!(session.reserve_buf(1, false), Err(ReserveErr::Poisoned(e)) if is_poison_error(&e))
    );
    session.setup_done();
    assert!(session.is_poisoned());
    assert_eq!(session.snapshot(), Err(SnapshotError::Poisoned));
    assert_eq!(
        SessionTemplate::capture(engine, session).err(),
        Some(SnapshotError::Poisoned)
    );
    let mut fresh = Session::new(engine).expect("session");
    let template = SessionTemplate::capture(engine, &mut fresh).expect("captures");
    assert_eq!(session.reset_to(&template), Err(SnapshotError::Poisoned));
    assert_eq!(
        session.reset().expect_err("poisoned").type_name,
        "SystemError"
    );
    assert!(!session.cancel());
    assert!(session.define(&HostModule::untyped("", &["g"])).is_err());
    assert!(session.define(&HostModule::untyped("m", &["h"])).is_err());
}

/// A session that never panicked still runs, snapshots and restores.
fn assert_healthy(engine: &Engine) {
    let mut other = stopped(engine);
    let saved = other.snapshot().expect("snapshot");
    let mut restored = engine.restore(&saved).expect("restore");
    for session in [&mut other, &mut restored] {
        match session.resume(Resume::Value(HostValue::Int(1))) {
            Ok(Progress::Complete(Some(c))) => assert_eq!(c.repr, "42"),
            other => panic!("{other:?}"),
        }
        assert!(!session.is_poisoned());
    }
}

#[test]
fn a_panic_in_any_session_operation_poisons_only_that_session() {
    let engine = engine();
    // Keep the injected panics' messages off the test output.
    let quiet = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let image = Session::new(&engine)
        .expect("session")
        .export_state(StatePolicy::Strict, 1024)
        .expect("state")
        .bytes;
    for op in [
        "start",
        "resume",
        "snapshot",
        "reset",
        "cancel",
        "export_state",
        "import_state",
        "start_to_wire",
        "resume_wire",
    ] {
        // A healthy neighbour, mid-cell when the panic hits.
        let mut neighbour = stopped(&engine);
        let mut session = if matches!(
            op,
            "start" | "start_to_wire" | "export_state" | "import_state"
        ) {
            Session::new(&engine).expect("session")
        } else {
            stopped(&engine)
        };
        test_hooks::panic_next(match op {
            "start_to_wire" => "start",
            "resume_wire" => "resume",
            _ => op,
        });
        match op {
            "start" => {
                let code = engine.compile("x = [1, 2]\nx", "t.py").expect("compiles");
                assert!(is_internal_error(&session.start(&code)), "{op}");
            }
            "resume" => {
                let progress = session
                    .resume(Resume::Value(HostValue::Int(1)))
                    .expect("typed error");
                assert!(is_internal_error(&progress), "{op}");
            }
            "export_state" => assert_state_error(session.export_state(StatePolicy::Strict, 1024)),
            "import_state" => assert_state_error(session.import_state(&image)),
            "start_to_wire" => {
                let code = engine.compile("42", "t.py").expect("compiles");
                let mut out = Vec::new();
                assert_wire_error(session.start_to_wire(&code, &mut out), &out);
            }
            "resume_wire" => assert_resume_wire_error(&mut session),
            "snapshot" => assert_eq!(session.snapshot(), Err(SnapshotError::Poisoned)),
            "reset" => assert!(session.reset().is_err()),
            "cancel" => assert!(!session.cancel()),
            _ => unreachable!(),
        }
        assert_poisoned(&engine, &mut session);
        match neighbour.resume(Resume::Value(HostValue::Int(1))) {
            Ok(Progress::Complete(Some(c))) => assert_eq!(c.repr, "42", "{op}"),
            other => panic!("{op}: {other:?}"),
        }
        assert_healthy(&engine);
    }
    std::panic::set_hook(quiet);
}

#[test]
fn a_panic_in_compile_or_restore_is_a_typed_error() {
    let engine = engine();
    let quiet = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    test_hooks::panic_next("compile");
    let error = engine.compile("1 + 1", "t.py").expect_err("panicked");
    assert_eq!(error.type_name, "SystemError");
    assert!(error.message.contains("injected panic"), "{error:?}");
    engine.compile("1 + 1", "t.py").expect("compiles again");

    let saved = stopped(&engine).snapshot().expect("snapshot");
    test_hooks::panic_next("restore");
    let error = engine.restore(&saved).err();
    assert!(
        matches!(&error, Some(SnapshotError::Internal { message }) if message.contains("injected panic")),
        "{error:?}"
    );
    std::panic::set_hook(quiet);
    assert_healthy(&engine);
}

/// A reset that fails leaves the session as it was: a panic while a
/// definition is given again to the new session poisons only that one,
/// and the session keeps its stopped cell, globals, host definitions and
/// function ids, resumes, and resets after.
#[test]
fn a_failed_reset_leaves_the_session_as_it_was() {
    let engine = engine();
    let quiet = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let mut session = Session::new(&engine).expect("session");
    for m in [
        HostModule::untyped("", &["f"]),
        HostModule::untyped("m", &["g", "h"]),
    ] {
        session.define(&m).expect("defines");
    }
    let code = engine
        .compile("x = 41\ny = f(1)\nx + y", "t.py")
        .expect("compiles");
    assert!(matches!(session.start(&code), Progress::HostCall { .. }));
    let ids = |s: &Session| ["f", "m.g", "m.h"].map(|n| s.host_function_id(n)).to_vec();
    let before = ids(&session);
    test_hooks::panic_next("define");
    let error = session.reset().expect_err("the definition panicked");
    std::panic::set_hook(quiet);
    assert_eq!(error.type_name, "SystemError");
    assert!(!session.is_poisoned());
    assert_eq!(session.phase(), micro_monty::Phase::HostCall);
    assert_eq!(ids(&session), before);
    match session.resume(Resume::Value(HostValue::Int(1))) {
        Ok(Progress::Complete(Some(c))) => assert_eq!(c.repr, "42"),
        other => panic!("{other:?}"),
    }
    session.reset().expect("resets");
    assert_eq!(ids(&session), before);
    let code = engine.compile("import m\nx", "t.py").expect("compiles");
    match session.start(&code) {
        Progress::Error(e) => assert_eq!(e.type_name, "NameError"),
        other => panic!("{other:?}"),
    }
}
