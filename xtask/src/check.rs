//! The stage runner of `cargo xtask check` (the stages are in `main.rs`).
//!
//! A stage is one or more commands run in order. It starts once the stages
//! it comes `after` have passed, so independent stages run at the same
//! time; its output goes to `<stage>.log` in the gate's log directory. A stage
//! marked `alone` (a wall-clock measurement) starts only after every other
//! stage has passed, with the machine to itself. The first failure stops
//! every running stage (each process the gate started), prints the end of
//! the failing stage's log and fails the gate. Stages run at `nice` 10
//! unless marked `urgent`: the ones on the critical path keep their speed
//! and the others take the cores they leave. The debug tests are urgent
//! too, so their wall bounds do not starve.
//!
//! `--serial` runs one stage at a time, in list order, with the output on
//! the terminal except for oracles whose named test results are read back.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{BufRead, BufReader, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::process::CommandExt as _;

/// One node of the gate graph.
pub(crate) struct Stage {
    pub(crate) name: &'static str,
    /// Stages that must pass before this one starts.
    after: Vec<&'static str>,
    alone: bool,
    own_lane: bool,
    urgent: bool,
    commands: Vec<Command>,
}

impl Stage {
    pub(crate) fn new(name: &'static str) -> Self {
        Self {
            name,
            after: Vec::new(),
            alone: false,
            own_lane: false,
            urgent: false,
            commands: Vec::new(),
        }
    }

    pub(crate) fn after(mut self, stages: &[&'static str]) -> Self {
        self.after.extend_from_slice(stages);
        self
    }

    /// Runs once every other stage has passed, and nothing runs beside it.
    pub(crate) fn alone(mut self) -> Self {
        self.alone = true;
        self
    }

    /// In the pilot, runs in a lane of its own, on its own orb; in one
    /// `check`, beside the others. Its `after` stages only order it there:
    /// it builds what it runs.
    pub(crate) fn own_lane(mut self) -> Self {
        self.own_lane = true;
        self
    }

    /// Runs at normal priority beside the others, which run at `nice` 10.
    pub(crate) fn urgent(mut self) -> Self {
        self.urgent = true;
        self
    }

    pub(crate) fn run(mut self, command: Command) -> Self {
        self.commands.push(command);
        self
    }
}

/// Only the stages named in `kept`, in their order; they no longer wait
/// for the others. Dropping a stage drops the order it imposed, so a kept
/// stage must not share a file with one that waited only through a
/// dropped stage.
pub(crate) fn keep(stages: Vec<Stage>, kept: &[&str]) -> Result<Vec<Stage>, String> {
    if let Some(unknown) = kept.iter().find(|k| !stages.iter().any(|s| s.name == **k)) {
        return Err(format!("check: no stage is named {unknown}"));
    }
    Ok(stages
        .into_iter()
        .filter(|s| kept.contains(&s.name))
        .map(|mut s| {
            s.after.retain(|a| kept.contains(a));
            s
        })
        .collect())
}

/// Keep all producer/consumer pairs together in the untimed lane. Each
/// timed command is `cargo test`, so it can build its own binary.
pub(crate) fn pilot_lanes(stages: &[Stage]) -> Result<Vec<Vec<&'static str>>, String> {
    let untimed: Vec<_> = stages
        .iter()
        .filter(|s| !s.alone && !s.own_lane)
        .map(|s| s.name)
        .collect();
    for stage in stages.iter().filter(|s| !s.own_lane) {
        for dep in &stage.after {
            if !untimed.contains(dep)
                || (stage.alone && (stage.name, *dep) != ("steps", "steps-build"))
            {
                return Err(format!(
                    "check: pilot cannot separate {} from {dep}",
                    stage.name
                ));
            }
        }
    }
    let mut lanes = vec![untimed];
    lanes.extend(stages.iter().filter(|s| s.own_lane).map(|s| vec![s.name]));
    lanes.extend(stages.iter().filter(|s| s.alone).map(|s| vec![s.name]));
    Ok(lanes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Waiting,
    Running,
    Passed,
    Failed,
    Stopped,
}

/// Runs `stages` (at the same time unless `serial`); fails if one fails.
#[allow(clippy::too_many_lines, reason = "the scheduling loop and its report")]
pub(crate) fn run(
    stages: Vec<Stage>,
    logs: &Path,
    serial: bool,
    report: Option<&mut serde_json::Value>,
) -> Result<(), String> {
    let names: Vec<&'static str> = stages.iter().map(|s| s.name).collect();
    let mut after = Vec::new();
    for stage in &stages {
        let mut deps = Vec::new();
        for dep in &stage.after {
            deps.push(names.iter().position(|n| n == dep).ok_or_else(|| {
                format!(
                    "check: stage {} comes after unknown stage {dep}",
                    stage.name
                )
            })?);
        }
        after.push(deps);
    }
    let alone: Vec<bool> = stages.iter().map(|s| s.alone).collect();
    let niced: Vec<bool> = stages
        .iter()
        .map(|s| !serial && !s.alone && !s.urgent)
        .collect();
    let mut pending: Vec<Option<Vec<Command>>> =
        stages.into_iter().map(|s| Some(s.commands)).collect();
    fs::create_dir_all(logs).map_err(|e| format!("cannot create {}: {e}", logs.display()))?;
    let began = Instant::now();
    let mut state = vec![State::Waiting; names.len()];
    let mut times = vec![Duration::ZERO; names.len()];
    let mut tests = vec![Vec::new(); names.len()];
    let groups = Arc::new(Mutex::new(Some(BTreeSet::new())));
    let (done, finished) = mpsc::channel();
    let mut failure: Option<(usize, String)> = None;
    loop {
        if failure.is_none() {
            for i in 0..names.len() {
                let running = state.contains(&State::Running);
                if running
                    && (serial || (0..names.len()).any(|j| alone[j] && state[j] == State::Running))
                {
                    break;
                }
                let others_passed =
                    (0..names.len()).all(|j| j == i || alone[j] || state[j] == State::Passed);
                let ready = state[i] == State::Waiting
                    && after[i].iter().all(|&d| state[d] == State::Passed)
                    && (!alone[i] || (!running && others_passed));
                if !ready {
                    continue;
                }
                state[i] = State::Running;
                let commands = pending[i].take().unwrap_or_default();
                let (done, name, nice) = (done.clone(), names[i], niced[i]);
                let expected = step_tests(name);
                let log =
                    (!serial || !expected.is_empty()).then(|| logs.join(format!("{name}.log")));
                let groups = Arc::clone(&groups);
                println!(
                    "check: {name} started ({} since start)",
                    clock(began.elapsed())
                );
                thread::spawn(move || {
                    let start = Instant::now();
                    let result =
                        run_stage(commands, log.as_deref(), nice, &groups).and_then(|()| {
                            if let Some(log) = log.filter(|_| !expected.is_empty()) {
                                return verify_tests(&log, &expected);
                            }
                            Ok(Vec::new())
                        });
                    let _ = done.send((i, result, start.elapsed()));
                });
            }
        }
        if !state.contains(&State::Running) {
            break;
        }
        let Ok((i, result, took)) = finished.recv() else {
            break;
        };
        times[i] = took;
        match result {
            Ok(passed) => {
                state[i] = State::Passed;
                tests[i] = passed;
                println!(
                    "check: {} passed in {} ({} since start)",
                    names[i],
                    clock(took),
                    clock(began.elapsed())
                );
            }
            Err(_) if failure.is_some() => state[i] = State::Stopped,
            Err(error) => {
                state[i] = State::Failed;
                println!("check: {} FAILED after {}", names[i], clock(took));
                failure = Some((i, error));
                let active = groups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                    .unwrap_or_default();
                stop_groups(&active);
            }
        }
    }
    println!("check: stage wall times");
    for (i, name) in names.iter().enumerate() {
        let what = match state[i] {
            State::Passed => clock(times[i]),
            State::Failed => format!("{} FAILED", clock(times[i])),
            State::Stopped => format!("{} stopped", clock(times[i])),
            State::Waiting | State::Running => "not run".to_owned(),
        };
        println!("check:   {name:<20} {what}");
    }
    let elapsed = began.elapsed();
    println!("check: {} in all", clock(elapsed));
    if let Some(report) = report {
        let rows: Vec<_> = names
            .iter()
            .zip(state.iter())
            .zip(&times)
            .zip(&tests)
            .map(|(((&name, &state), time), tests)| {
                let status = match state {
                    State::Passed => "passed",
                    State::Failed => "failed",
                    State::Stopped => "stopped",
                    State::Waiting | State::Running => "not run",
                };
                serde_json::json!({"stage": name, "status": status, "ms": time.as_millis(), "tests": tests})
            })
            .collect();
        *report = serde_json::json!({"elapsed_ms": elapsed.as_millis(), "rows": rows});
    }
    match failure {
        None if state.iter().all(|&s| s == State::Passed) => {
            println!("check: every gate passed");
            Ok(())
        }
        None => Err("check: no more stages can run".into()),
        Some((i, error)) if serial && step_tests(names[i]).is_empty() => {
            Err(format!("{}: {error}", names[i]))
        }
        Some((i, error)) => {
            let log = logs.join(format!("{}.log", names[i]));
            print_tail(&log, 60);
            Err(format!("{}: {error} (log: {})", names[i], log.display()))
        }
    }
}

/// The libtest rows the stage must actually pass. Cargo exits successfully
/// even when debug assertions make every test in `steps.rs` ignored.
pub(crate) fn step_tests(stage: &str) -> Vec<String> {
    let wall = [
        "no_first_run_of_restored_bundled_code_runs_longer_than_the_limit",
        "no_native_step_runs_longer_than_the_limit",
        "no_opt_in_module_step_runs_longer_than_the_limit",
        "queue_loops_run_at_cpython_speed",
    ];
    let prefixes = match stage {
        "steps" | "steps-musl-malloc" => &[""][..],
        "steps-musl-mimalloc" => &["rows::"],
        "steps-musl" => &["", "rows::"],
        "steps-fuel" => {
            return [
                "no_opt_in_module_slice_charges_more_than_one_step_past_its_fuel",
                "no_slice_charges_more_than_one_step_past_its_fuel",
            ]
            .map(str::to_owned)
            .to_vec();
        }
        _ => return Vec::new(),
    };
    prefixes
        .iter()
        .flat_map(|prefix| wall.map(|name| format!("{prefix}{name}")))
        .collect()
}

fn verify_tests(log: &Path, expected: &[String]) -> Result<Vec<String>, String> {
    let read_error = |e| format!("cannot read {}: {e}", log.display());
    let file = File::open(log).map_err(read_error)?;
    let mut passed = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(read_error)?;
        if let Some((name, status)) = line
            .strip_prefix("test ")
            .and_then(|s| s.split_once(" ... "))
        {
            if status != "ok" {
                return Err(format!("step oracle did not pass {name}: {status}"));
            }
            passed.push(name.to_owned());
        }
    }
    passed.sort_unstable();
    if passed != expected {
        return Err(format!(
            "expected step oracle tests {expected:?}, passed {passed:?}"
        ));
    }
    Ok(passed)
}

// The lock covers spawning and registering a child, so cancellation can
// take all active groups at once and prevent a stage starting another.
type Groups = Mutex<Option<BTreeSet<u32>>>;

/// Runs one stage's commands in order, its output to `log` if given.
fn run_stage(
    commands: Vec<Command>,
    log: Option<&Path>,
    nice: bool,
    groups: &Groups,
) -> Result<(), String> {
    let file = log
        .map(|log| File::create(log).map_err(|e| format!("cannot create {}: {e}", log.display())))
        .transpose()?;
    for command in commands {
        let shown = shown(&command);
        let mut command = if nice { niced(&command) } else { command };
        if let Some(mut file) = file.as_ref() {
            let _ = writeln!(file, "check: {shown}");
            let out = file.try_clone().map_err(|e| e.to_string())?;
            let err = file.try_clone().map_err(|e| e.to_string())?;
            command.stdout(Stdio::from(out)).stderr(Stdio::from(err));
        } else {
            println!("check: {shown}");
        }
        let mut child = {
            let mut active = groups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let active = active.as_mut().ok_or("check: stage cancelled")?;
            #[cfg(unix)]
            command.process_group(0);
            let child = command
                .stdin(Stdio::null())
                .spawn()
                .map_err(|e| format!("cannot run {shown}: {e}"))?;
            active.insert(child.id());
            child
        };
        let status = child
            .wait()
            .map_err(|e| format!("cannot wait for {shown}: {e}"))?;
        let mut active = groups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = active.as_mut().ok_or("check: stage cancelled")?;
        active.remove(&child.id());
        // Even if the group leader exited, its children still have the
        // group's ID. Do not leave orphans from the command that failed.
        let group = BTreeSet::from([child.id()]);
        if signal_groups("0", &group) {
            stop_groups(&group);
            return Err(format!("gate command left running descendants: {shown}"));
        }
        if !status.success() {
            return Err(format!("gate failed: {shown}"));
        }
    }
    Ok(())
}

/// `command` under `nice -n 10`, with its directory and environment.
fn niced(command: &Command) -> Command {
    let mut niced = Command::new("nice");
    niced
        .args(["-n", "10"])
        .arg(command.get_program())
        .args(command.get_args());
    if let Some(dir) = command.get_current_dir() {
        niced.current_dir(dir);
    }
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => niced.env(key, value),
            None => niced.env_remove(key),
        };
    }
    niced
}

fn stop_groups(groups: &BTreeSet<u32>) {
    if !groups.is_empty() {
        signal_groups("TERM", groups);
        thread::sleep(Duration::from_millis(500));
        signal_groups("KILL", groups);
    }
}

#[cfg(unix)]
fn signal_groups(signal: &str, groups: &BTreeSet<u32>) -> bool {
    Command::new("kill")
        .arg(format!("-{signal}"))
        .arg("--")
        .args(groups.iter().map(|id| format!("-{id}")))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(not(unix))]
fn signal_groups(_: &str, _: &BTreeSet<u32>) -> bool {
    false
}

fn print_tail(log: &Path, lines: usize) {
    let Ok(file) = File::open(log) else {
        return;
    };
    let all: Vec<String> = BufReader::new(file).lines().map_while(Result::ok).collect();
    println!("check: the last {lines} lines of {}:", log.display());
    for line in &all[all.len().saturating_sub(lines)..] {
        println!("{line}");
    }
}

/// A command as a shell would show it, with the environment it sets.
fn shown(command: &Command) -> String {
    let mut parts: Vec<String> = command
        .get_envs()
        .filter_map(|(k, v)| Some(format!("{}={}", k.to_str()?, v?.to_str()?)))
        .collect();
    let program = PathBuf::from(command.get_program());
    parts.push(program.file_name().map_or_else(
        || program.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    ));
    parts.extend(command.get_args().map(|a| a.to_string_lossy().into_owned()));
    parts.join(" ")
}

fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, reason = "test fixtures")]

    use super::*;

    fn scratch(case: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mm-check-{case}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn shell(dir: &Path, script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.current_dir(dir).args(["-ec", script]);
        cmd
    }

    #[test]
    fn dependencies_and_alone_override_list_order() {
        let dir = scratch("order");
        let stages = vec![
            Stage::new("last")
                .alone()
                .run(shell(&dir, "test -f joined")),
            Stage::new("join")
                .after(&["left", "right"])
                .run(shell(&dir, "test -f left; test -f right; touch joined")),
            Stage::new("left")
                .after(&["start"])
                .run(shell(&dir, "test -f start; touch left")),
            Stage::new("right")
                .after(&["start"])
                .run(shell(&dir, "test -f start; touch right")),
            Stage::new("start").run(shell(&dir, "touch start")),
        ];
        run(stages, &dir, false, None).unwrap();
        let cycle = vec![Stage::new("a").after(&["b"]), Stage::new("b").after(&["a"])];
        assert!(
            run(cycle, &dir, false, None)
                .unwrap_err()
                .contains("no more stages")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failure_stops_running_and_blocks_waiting_stages() {
        let dir = scratch("cancel");
        let stages = vec![
            Stage::new("running")
                .run(shell(&dir, "touch ready; exec sleep 10"))
                .run(shell(&dir, "touch continued")),
            Stage::new("fail").run(shell(
                &dir,
                "until test -f ready; do sleep 0.05; done; exit 1",
            )),
            Stage::new("waiting")
                .after(&["fail"])
                .run(shell(&dir, "touch continued")),
        ];
        let mut report = serde_json::Value::Null;
        let error = run(stages, &dir, false, Some(&mut report)).unwrap_err();
        assert!(error.starts_with("fail:"), "{error}");
        let rows = &report["rows"];
        assert_eq!(rows[0]["status"], "stopped");
        assert_eq!(rows[1]["status"], "failed");
        assert_eq!(rows[2]["status"], "not run");
        assert!(!dir.join("continued").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oracle_requires_each_named_test_to_pass_exactly_once() {
        let dir = scratch("oracle");
        let log = dir.join("steps.log");
        let expected = ["a".to_owned(), "b".to_owned()];
        fs::write(&log, "running 2 tests\ntest b ... ok\ntest a ... ok\n").unwrap();
        assert_eq!(verify_tests(&log, &expected).unwrap(), expected);
        for extra in [
            "",
            "test b ... ignored",
            "test b ... FAILED",
            "test a ... ok",
            "test b ... ok\ntest c ... ok",
        ] {
            fs::write(&log, format!("test a ... ok\n{extra}\n")).unwrap();
            assert!(verify_tests(&log, &expected).is_err(), "{extra}");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
