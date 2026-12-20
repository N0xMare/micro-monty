//! The two-lane release-gate pilot. The plan is derived from the local
//! gate graph at the same committed head on every worker. No build or
//! measurement produced on one worker is consumed on another.

use crate::{check, check::Stage, wasm_ir::source_hash, wasm_wall::git};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap, env, fs, fs::OpenOptions, io::Write as _, path::Path, process::Command,
};

pub(crate) enum Pilot<'a> {
    Plan {
        id: &'a str,
        path: &'a str,
    },
    Run {
        plan: &'a str,
        result: &'a str,
        stages: &'a str,
    },
    Join {
        plan: &'a str,
        results: &'a [String],
    },
}

pub(crate) fn parse(args: &[String]) -> Result<(Option<Pilot<'_>>, &[String]), String> {
    let Some(at) = args.iter().position(|arg| arg.starts_with("--pilot-")) else {
        return Ok((None, args));
    };
    let (common, mode) = args.split_at(at);
    let pilot = match mode {
        [flag, id, path] if flag == "--pilot-plan" && valid_id(id) => Pilot::Plan { id, path },
        [flag, plan, result, stages] if flag == "--pilot-run" => Pilot::Run { plan, result, stages },
        [flag, plan, results @ ..] if flag == "--pilot-join" => Pilot::Join { plan, results },
        _ => return Err("check: expected --pilot-plan ID PLAN, --pilot-run PLAN RESULT STAGE[,STAGE...], or --pilot-join PLAN RESULT...".into()),
    };
    Ok((Some(pilot), common))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

impl Pilot<'_> {
    pub(crate) fn execute(
        self,
        root: &Path,
        stages: Vec<Stage>,
        head: &str,
        base: &str,
        ir_base: &str,
        host: &str,
    ) -> Result<(), String> {
        let lanes = check::pilot_lanes(&stages)?;
        let make_plan = |id: &str, build: &Value| {
            json!({
                "version": 2, "id": id, "head": head, "base": base, "ir_base": ir_base,
                "host_target": host, "lanes": lanes, "build": build,
            })
        };
        let read_plan = |path: &str| {
            let plan = read(path)?;
            // Check the graph first. A lane with a different build must
            // still be able to write a failed receipt for this plan.
            if plan["id"]
                .as_str()
                .is_some_and(|id| valid_id(id) && plan == make_plan(id, &plan["build"]))
                && plan["build"].is_object()
            {
                Ok(plan)
            } else {
                Err(format!(
                    "check: plan {path} does not match this checkout, bases, target or stage graph"
                ))
            }
        };
        match self {
            Self::Plan { id, path } => {
                require_checkout(root, head)?;
                write_new(path, &make_plan(id, &build_identity(root)?))
            }
            Self::Run {
                plan,
                result,
                stages: selected,
            } => {
                let plan = read_plan(plan)?;
                let selected: Vec<_> = selected.split(',').collect();
                let lane = lanes
                    .iter()
                    .position(|lane| *lane == selected)
                    .ok_or("check: give exactly one planned stage list, in plan order")?;
                if Path::new(result).exists() {
                    return Err(format!("check: result path already exists: {result}"));
                }
                let mut report = Value::Null;
                let mut build = Value::Null;
                let mut logs = None;
                let outcome = (|| {
                    require_checkout(root, head)?;
                    build = build_identity(root)?;
                    require_build(&plan, &build)?;
                    let id = plan["id"].as_str().ok_or("check: missing pilot ID")?;
                    let run_dir = root.join(format!("target/check/pilot-{id}"));
                    let dir = run_dir.join(format!("lane-{lane}"));
                    fs::create_dir_all(run_dir)
                        .and_then(|()| fs::create_dir(&dir))
                        .map_err(|e| {
                            format!(
                                "check: cannot create fresh log directory {}: {e}",
                                dir.display()
                            )
                        })?;
                    println!("check: pilot logs in {}", dir.display());
                    let dir = logs.insert(dir);
                    let outcome = check::run(
                        check::keep(stages, &selected)?,
                        dir,
                        false,
                        Some(&mut report),
                    );
                    require_checkout(root, head)?;
                    outcome?;
                    require_build(&plan, &build_identity(root)?)
                })();
                write_new(
                    result,
                    &json!({
                        "plan": plan, "lane": lane, "build": build, "logs": logs,
                        "report": report, "error": outcome.as_ref().err(),
                    }),
                )?;
                outcome
            }
            Self::Join { plan, results } => {
                let plan = read_plan(plan)?;
                require_checkout(root, head)?;
                require_build(&plan, &build_identity(root)?)?;
                join(&plan, &lanes, results.iter().map(|path| read(path)))?;
                println!("check: all pilot lanes passed for {head}");
                Ok(())
            }
        }
    }
}

fn require_build(plan: &Value, build: &Value) -> Result<(), String> {
    if plan["build"] != *build {
        let differs: Vec<String> = ["cargo", "rustc", "config_hash"]
            .iter()
            .filter(|k| plan["build"][**k] != build[**k])
            .map(|k| (*k).to_owned())
            .chain(
                build["tools"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(k, v)| plan["build"]["tools"][k.as_str()] != **v)
                    .map(|(k, _)| k.clone()),
            )
            .collect();
        return Err(format!(
            "check: the effective toolchain, build configuration or tools differ from the \
             pilot plan's: {}",
            differs.join(", ")
        ));
    }
    Ok(())
}

fn build_identity(root: &Path) -> Result<Value, String> {
    for name in [
        "MM_IR_ACCEPT",
        "MM_WASM_IR_ACCEPT",
        "MM_V8_IR_ACCEPT",
        "MM_STEP_IR_ACCEPT",
        "MM_DURABILITY_ACCEPT",
        "MM_FUEL_ACCEPT",
        "MM_BLESS",
    ] {
        if env::var_os(name).is_some() {
            return Err(format!("check: the pilot requires {name} to be unset"));
        }
    }
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let query = |name: &str, args: &[&str]| {
        let out = Command::new(&cargo)
            .args(args)
            .env("RUSTC_BOOTSTRAP", "1")
            .current_dir(root)
            .output()
            .map_err(|e| format!("check: cannot query {name}: {e}"))?;
        if !out.status.success() {
            return Err(format!("check: cannot query {name}: {}", out.status));
        }
        String::from_utf8(out.stdout).map_err(|e| format!("check: invalid {name} output: {e}"))
    };
    let cargo = query("Cargo version", &["-vV"])?;
    // Ask Cargo which compiler it actually invokes, including build.rustc
    // and wrappers. --print skips the build; --version asks rustc itself.
    let rustc = query(
        "Cargo's rustc version",
        &[
            "-Zunstable-options",
            "rustc",
            "--offline",
            "--locked",
            "--package",
            "xtask",
            "--bin",
            "xtask",
            "--release",
            "--print=cfg",
            "--",
            "--version",
            "--verbose",
        ],
    )?;
    let config = query(
        "merged Cargo configuration",
        &["-Zunstable-options", "config", "get", "--format=json-value"],
    )?;
    let config: Value =
        serde_json::from_str(&config).map_err(|_| "check: invalid Cargo configuration JSON")?;
    // `config get` does not enumerate env-only settings (notably profile
    // overrides). Bind codegen/runner inputs too, without logging values.
    let overrides: BTreeMap<_, _> = env::vars_os()
        .filter_map(|(name, value)| {
            let name = name.into_string().ok()?;
            (name.starts_with("CARGO_PROFILE_")
                || name.starts_with("CARGO_BUILD_")
                || name.starts_with("CARGO_TARGET_")
                || name.starts_with("CARGO_UNSTABLE_")
                || name.starts_with("RUSTC")
                || name.starts_with("RUST_TEST_")
                || [
                    "CARGO_INCREMENTAL",
                    "CARGO_ENCODED_RUSTFLAGS",
                    "RUSTUP_TOOLCHAIN",
                ]
                .contains(&name.as_str())
                || ["RUSTFLAGS", "RUSTDOCFLAGS", "CC", "CFLAGS", "AR", "LDFLAGS"]
                    .iter()
                    .any(|key| {
                        name == *key
                            || name
                                .strip_prefix(key)
                                .is_some_and(|suffix| suffix.starts_with('_'))
                    }))
            .then(|| (name, value.as_encoded_bytes().to_vec()))
        })
        .collect();
    let inputs = json!({"config": config, "overrides": overrides});
    Ok(json!({
        "cargo": cargo.trim(),
        "rustc": rustc.trim(),
        "config_hash": source_hash(inputs.to_string().as_bytes()),
        "tools": tools(),
    }))
}

/// The tools the stages judge with (GT-06): a lane on another CPython
/// patch release, wasmtime, node, wasm-opt, valgrind or glibc refuses to
/// run rather than judge with it. A tool this machine lacks is bound as
/// absent; a stage that needs it fails on its own.
fn tools() -> Value {
    let version = |program: Option<std::path::PathBuf>, args: &[&str]| -> String {
        program
            .and_then(|p| Command::new(p).args(args).output().ok())
            .filter(|o| o.status.success())
            .map_or_else(
                || "absent".to_owned(),
                |o| String::from_utf8_lossy(&o.stdout).trim().to_owned(),
            )
    };
    let tool = crate::wasm::tool;
    json!({
        "cpython": version(
            Some(crate::python()),
            &["-c", "import platform; print(platform.python_implementation(), platform.python_version())"],
        ),
        "wasmtime": version(tool("WASMTIME", "wasmtime"), &["--version"]),
        "node": version(tool("NODE", "node"), &["--version"]),
        "wasm-opt": version(tool("WASM_OPT", "wasm-opt"), &["--version"]),
        "valgrind": version(tool("VALGRIND", "valgrind"), &["--version"]),
        "glibc": version(Some("getconf".into()), &["GNU_LIBC_VERSION"]),
    })
}

fn require_checkout(root: &Path, head: &str) -> Result<(), String> {
    if git(root, &["rev-parse", "HEAD"])? != head
        || !git(root, &["status", "--porcelain", "--untracked-files=normal"])?.is_empty()
    {
        return Err("check: the pilot requires an unchanged, clean checkout".into());
    }
    Ok(())
}

fn read(path: &str) -> Result<Value, String> {
    let bytes = fs::read(path).map_err(|e| format!("check: cannot read {path}: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("check: invalid JSON in {path}: {e}"))
}

fn write_new(path: &str, value: &Value) -> Result<(), String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| writeln!(file, "{value:#}"))
        .map_err(|e| format!("check: cannot write new file {path}: {e}"))
}

fn join(
    plan: &Value,
    lanes: &[Vec<&str>],
    results: impl IntoIterator<Item = Result<Value, String>>,
) -> Result<(), String> {
    let mut seen = vec![false; lanes.len()];
    let mut failures = Vec::new();
    for result in results {
        let result = result?;
        if result["plan"] != *plan {
            return Err("check: result belongs to a different pilot plan".into());
        }
        let lane = result["lane"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n < lanes.len())
            .ok_or("check: result has no planned lane")?;
        if std::mem::replace(&mut seen[lane], true) {
            return Err(format!("check: duplicate result for pilot lane {lane}"));
        }
        if let Some(error) = result["error"].as_str() {
            failures.push(format!("lane {lane}: {error}"));
            continue;
        }
        if result.get("error") != Some(&Value::Null) {
            return Err(format!("check: missing outcome for pilot lane {lane}"));
        }
        require_build(plan, &result["build"])?;
        let report = &result["report"];
        let elapsed = report["elapsed_ms"]
            .as_u64()
            .ok_or("check: missing lane duration")?;
        let rows = report["rows"]
            .as_array()
            .filter(|rows| rows.len() == lanes[lane].len())
            .ok_or_else(|| format!("check: incomplete stage results for lane {lane}"))?;
        for (row, name) in rows.iter().zip(&lanes[lane]) {
            if row["stage"] != *name || row["ms"].as_u64().is_none_or(|ms| ms > elapsed) {
                return Err(format!(
                    "check: mismatched stage result for {name} in lane {lane}"
                ));
            }
            match row["status"].as_str() {
                Some("passed") if row["tests"] == json!(check::step_tests(name)) => (),
                Some("passed") => {
                    failures.push(format!("{name}: missing or mismatched test evidence"));
                }
                Some(status @ ("failed" | "stopped" | "not run")) => {
                    failures.push(format!("{name}: {status}"));
                }
                _ => return Err(format!("check: invalid stage status for {name}")),
            }
        }
    }
    for (lane, present) in seen.into_iter().enumerate() {
        if !present {
            failures.push(format!("missing lane {lane} ({})", lanes[lane].join(", ")));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "check: pilot did not pass: {}",
            failures.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lane_with_another_tool_refuses_the_plan() {
        let build = |node: &str| {
            json!({"cargo": "c", "rustc": "r", "config_hash": "h",
                   "tools": {"node": node, "cpython": "CPython 3.14.11"}})
        };
        let plan = json!({ "build": build("v24.1.0") });
        assert!(require_build(&plan, &build("v24.1.0")).is_ok());
        assert!(matches!(require_build(&plan, &build("v24.2.0")), Err(e) if e.ends_with(": node")));
    }

    #[test]
    fn join_requires_exactly_one_passing_result_per_planned_lane() {
        let lanes = [vec!["build", "steps-fuel"], vec!["steps"]];
        let plan = json!({"id": "trial-a", "lanes": lanes, "build": {"config_hash": "abc"}});
        let receipt = |lane: usize, status: &str| {
            let rows: Vec<_> = lanes[lane]
                .iter()
                .map(|name| json!({"stage": name, "status": status, "ms": 74, "tests": check::step_tests(name)}))
                .collect();
            json!({"plan": plan, "lane": lane, "build": plan["build"], "error": null, "report": {"elapsed_ms": 130, "rows": rows}})
        };
        let untimed = receipt(0, "passed");
        let timed = receipt(1, "passed");
        let trial = |results: &[Value]| join(&plan, &lanes, results.iter().cloned().map(Ok));
        assert!(trial(&[timed.clone(), untimed.clone()]).is_ok());
        assert!(
            matches!(trial(std::slice::from_ref(&untimed)), Err(e) if e.contains("missing lane 1"))
        );
        assert!(
            matches!(trial(&[untimed.clone(), untimed.clone()]), Err(e) if e.contains("duplicate"))
        );
        assert!(
            matches!(trial(&[untimed.clone(), receipt(1, "failed")]), Err(e) if e.contains("steps: failed"))
        );
        let mut other = timed.clone();
        other["plan"]["id"] = json!("trial-b");
        assert!(
            matches!(trial(&[untimed.clone(), other]), Err(e) if e.contains("different pilot plan"))
        );
        let mut skipped = timed.clone();
        skipped["report"]["rows"][0]["tests"] = json!(&check::step_tests("steps")[1..]);
        assert!(
            matches!(trial(&[untimed.clone(), skipped]), Err(e) if e.contains("steps: missing or mismatched test evidence"))
        );
        let mut overridden = timed.clone();
        overridden["build"]["config_hash"] = json!("different");
        assert!(
            matches!(trial(&[untimed.clone(), overridden]), Err(e) if e.contains("differ from the pilot plan's: config_hash"))
        );
        let mut dirty = timed.clone();
        dirty["error"] = json!("the pilot requires an unchanged, clean checkout");
        assert!(matches!(trial(&[untimed.clone(), dirty]), Err(e) if e.contains("clean checkout")));
        let mut wrong_stage = timed;
        wrong_stage["report"]["rows"][0]["stage"] = json!("fuel");
        assert!(matches!(trial(&[untimed, wrong_stage]), Err(e) if e.contains("mismatched stage")));
    }

    /// step-ir is lane 1 whatever it waits for in one `check`; the timed
    /// lanes follow it only when the timed stages are in the graph.
    #[test]
    fn an_own_lane_stage_is_lane_one_and_the_timed_lanes_follow() {
        use check::Stage;
        let graph = |timed: bool| {
            let mut stages = vec![
                Stage::new("durability"),
                Stage::new("steps-build"),
                Stage::new("step-ir").after(&["durability"]).own_lane(),
            ];
            if timed {
                stages.push(Stage::new("steps").after(&["steps-build"]).alone());
            }
            stages
        };
        assert_eq!(
            check::pilot_lanes(&graph(false)),
            Ok(vec![vec!["durability", "steps-build"], vec!["step-ir"]])
        );
        assert_eq!(
            check::pilot_lanes(&graph(true)),
            Ok(vec![
                vec!["durability", "steps-build"],
                vec!["step-ir"],
                vec!["steps"]
            ])
        );
        let bad = vec![Stage::new("a"), Stage::new("b").after(&["a"]).alone()];
        assert!(check::pilot_lanes(&bad).is_err());
    }
}
