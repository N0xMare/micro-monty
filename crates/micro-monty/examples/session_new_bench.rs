//! Session creation at each boundary, through the public facade. Build it
//! as shipped (`cargo xtask shipped-example`-style, see `xtask/src/shipped.rs`)
//! and run on an idle machine; `MM_REPS` sets the samples (default 2000).
//!
//! - `first`: the process's first `Engine::new` and `Session::new`, then the
//!   second session on that engine (cold process, in-process timing).
//! - `cold-engine`: a fresh `Engine` per session.
//! - `warm-engine`: `Session::new` on one engine.
//! - `instantiate`: `SessionTemplate::instantiate` of a template captured
//!   from a new session.
//! - `reset`: `Session::reset` after a cell that ran `x = 1`.
//!
//! Prints the median and the 10th and 90th percentiles in nanoseconds, and
//! the snapshot size of a new session.

#![allow(clippy::unwrap_used, clippy::panic, reason = "a measurement probe")]

use micro_monty::{Engine, EngineConfig, Progress, Session, SessionTemplate};
use std::{hint::black_box, time::Instant};

fn stats(name: &str, mut ns: Vec<u128>) {
    ns.sort_unstable();
    let at = |q: usize| ns[(ns.len() - 1) * q / 100];
    println!(
        "[M] {name}: median_ns={} p10_ns={} p90_ns={} n={}",
        at(50),
        at(10),
        at(90),
        ns.len()
    );
}

fn run(session: &mut Session, code: &micro_monty::Code) {
    match session.start(code) {
        Progress::Complete(_) => {}
        other => panic!("{other:?}"),
    }
}

/// `MM_MODE=<op>`: runs only that operation `MM_REPS` times, untimed, for
/// instruction counts by difference (`MM_REPS=N` minus `MM_REPS=0`).
fn one(mode: &str, reps: usize) {
    let engine = Engine::new(EngineConfig::default());
    let mut fresh = Session::new(&engine).unwrap();
    let template = SessionTemplate::capture(&engine, &mut fresh).unwrap();
    let code = engine.compile("x = 1", "cell.py").unwrap();
    let mut session = Session::new(&engine).unwrap();
    for _ in 0..reps {
        match mode {
            "new" => drop(black_box(Session::new(&engine).unwrap())),
            "cold" => {
                let e = Engine::new(EngineConfig::default());
                drop(black_box(Session::new(&e).unwrap()));
            }
            "instantiate" => drop(black_box(template.instantiate().unwrap())),
            "reset" => {
                run(&mut session, &code);
                session.reset().unwrap();
            }
            "cell" => run(&mut session, &code),
            other => panic!("unknown MM_MODE {other}"),
        }
    }
}

fn main() {
    let reps: usize = std::env::var("MM_REPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2000);
    if let Ok(mode) = std::env::var("MM_MODE") {
        one(&mode, reps);
        return;
    }
    let t = Instant::now();
    let engine = Engine::new(EngineConfig::default());
    let engine_ns = t.elapsed().as_nanos();
    let t = Instant::now();
    let first = Session::new(&engine).unwrap();
    let first_ns = t.elapsed().as_nanos();
    let t = Instant::now();
    let second = Session::new(&engine).unwrap();
    let second_ns = t.elapsed().as_nanos();
    drop((first, second));
    println!(
        "[M] first: engine_new_ns={engine_ns} session_new_ns={first_ns} second_session_ns={second_ns}"
    );

    let mut ns = Vec::with_capacity(reps);
    for _ in 0..reps {
        let t = Instant::now();
        let e = Engine::new(EngineConfig::default());
        let s = Session::new(&e).unwrap();
        ns.push(t.elapsed().as_nanos());
        black_box((s, e));
    }
    stats("cold-engine (Engine::new + Session::new)", ns);

    let mut ns = Vec::with_capacity(reps);
    for _ in 0..reps {
        let t = Instant::now();
        let s = Session::new(&engine).unwrap();
        ns.push(t.elapsed().as_nanos());
        black_box(s);
    }
    stats("warm-engine Session::new", ns);

    let mut fresh = Session::new(&engine).unwrap();
    let template = SessionTemplate::capture(&engine, &mut fresh).unwrap();
    let mut ns = Vec::with_capacity(reps);
    for _ in 0..reps {
        let t = Instant::now();
        let s = template.instantiate().unwrap();
        ns.push(t.elapsed().as_nanos());
        black_box(s);
    }
    stats("warm-engine SessionTemplate::instantiate", ns);

    let code = engine.compile("x = 1", "cell.py").unwrap();
    let mut session = Session::new(&engine).unwrap();
    let mut ns = Vec::with_capacity(reps);
    for _ in 0..reps {
        run(&mut session, &code);
        let t = Instant::now();
        session.reset().unwrap();
        ns.push(t.elapsed().as_nanos());
    }
    stats("warm-engine Session::reset after x = 1", ns);

    let mut fresh = Session::new(&engine).unwrap();
    println!(
        "[M] new-session snapshot_bytes={} template_image_bytes={}",
        fresh.snapshot().unwrap().len(),
        template.image().len()
    );
}
