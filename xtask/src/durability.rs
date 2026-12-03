//! `cargo xtask durability`: the durability test (docs/spec.md §13).
//!
//! Every case that passes on micro-monty (all of `conformance/own/` and the
//! corpus cases `conformance/results/micro-monty.jsonl` records as `pass`)
//! runs through `conformance/oracle.py --durability N`: once unparked, and
//! in four modes, with the wall clock pinned and counter entropy: unparked;
//! parked every N fuel units (one unit is one safepoint) in one process
//! (`parks`); the same with a snapshot at every stop and the session going
//! on (`snapshot`); and parked every N units and at every host call, each
//! park saved to a FULL snapshot and continued in a new engine (`restore`):
//! at `COARSE` by a new `mm` process, so moving between processes stays
//! covered for every case; at the finer policies by the same process
//! (`mm exec --restore-in-process`), which restores the image into a new
//! `Engine` sharing nothing with the one that wrote it, so the hundreds of
//! parks of a long case do not each start a process (own case 466 at
//! 1:1000: 297 s alone in processes, 101 s in one [M]). Each parked mode's
//! report (stdout, the result and the
//! exception), fuel and final-state digest (the checksum of the session's
//! image at the end) are compared with the unparked run's (docs/spec.md §5.1,
//! clause 4), and `restore`'s with `snapshot`'s (`restore-vs-snapshot`: a
//! restored session must go on as the one that took the same snapshots,
//! whatever a snapshot still changes). A difference fails unless `RESULTS`
//! records it for that case and mode. A failure names the case, the mode
//! and the columns, and for `restore` the first park after which the output
//! diverges.
//!
//! Policy (`N:M`: park every N fuel units, or every ceil(fuel / M) units
//! for a case whose unparked run uses more than N * M, so no case parks
//! much more than M times; the oracle measures the fuel with
//! `mm exec --report-fuel`):
//! - every case at `COARSE` (5:50);
//! - every own case and every `FINE_STRIDE`-th corpus case in name order
//!   (a fixed subset) also at `FINE` (1:1000): a small case parks at every
//!   call and loop iteration. `--fine N:M` sets another cap for the subset
//!   (`cargo xtask check`'s dev tier runs 1:100; `--release-gate`, 1:1000).
//! - `--short-corpus` runs the release fine subset's complement at stride 1,
//!   skipping cases that spend more than 1,000 fuel unparked. Together the
//!   release stages cover every short passing corpus case (502 [M]).
//!
//! `--cross-target` instead runs the own cases at `COARSE` with every
//! snapshot restored on the other target: the parked chain alternates
//! between the native `mm` and `mm` built for `wasm32-wasip1` under
//! wasmtime, once starting native and once starting on wasm (docs/user-guide.md,
//! "Cross-target restore"); both builds have the same build id. That chain
//! is mode `cross`, and the wasm-first job also runs the unparked and the
//! in-process modes on wasm (`wasm`, `wasm-parks`, `wasm-snapshot`), each
//! compared with the native unparked run.
//!
//! The cross-target modes may differ in the digest in every case
//! ([`CROSS_DIGEST`]); `RESULTS` holds no digest entry for them.
//!
//! The change against the base (`--base REV`, default `origin/main`;
//! judged by a whole native run at the default policy, which `check`'s
//! `durability` stage is):
//! - an entry the head's `RESULTS` adds or widens over the base's fails
//!   unless a commit since the base carries `Durability-Accepted: <file>
//!   <mode> <columns> <reason>` naming at least the added columns
//!   (`MM_DURABILITY_ACCEPT`, a line each, stands for them in a tree with
//!   uncommitted changes); removing or narrowing one always passes;
//! - each case's unparked fuel is compared with the base's (the base's
//!   `mm`, built in a worktree outside the checkout, run through this
//!   oracle, which shows every case as one fixed path; cached in
//!   `target/durability/fuel/` by the base's build inputs). A move fails
//!   unless a commit names it as `Fuel: <case> <base> <head> <cause>`
//!   (`MM_FUEL_ACCEPT` the same way), and the table of moves is printed.
//!   Which moves are acceptable is the lead's rule; the gate checks only
//!   that every move is named with its numbers.
//!
//! `--record` only shrinks `RESULTS`: it rewrites it without the entries no
//! run differed in. It runs the subset at both gates' policies (`1:100`
//! and `1:1000`, beside `5:50`), takes no other policy or filter, and
//! writes only when every job finished and differed only where `RESULTS`
//! records. An entry
//! is added only by hand, in the commit that makes the case differ, with
//! its cause and closing step on the line and the reason in the commit
//! message (the file's header). `--no-digest` compares reports and fuel
//! but not digests (`gc-stress`, whose collections at every safepoint
//! leave other final images than the recorded default mode's).

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::{
    micro_monty_binary, python,
    wasm_wall::{checkout, git},
    workspace_root,
};

/// Parks for every case: every 5 units, at most about 50 parks.
const COARSE: &str = "5:50";
/// Parks for the subset: every unit, at most about 1,000 parks (the
/// release gate's policy).
const FINE: &str = "1:1000";
/// The dev tier's policy for the subset (`cargo xtask check`).
pub(crate) const DEV_FINE: &str = "1:100";
/// Every this many corpus cases (in name order) is in the subset.
const FINE_STRIDE: usize = 3;
/// The release gate covers the rest of the passing corpus up to this fuel.
const SHORT_MAX_FUEL: &str = "1000";
/// CPU seconds one `mm` process may take (the oracle's `--timeout`;
/// `--timeout` overrides it; `conformance/oracle.py`'s `MM_TIMEOUT`).
const MM_TIMEOUT_SECS: u64 = 20;
/// Wall-clock limit for one case's whole chain (at least 15 × `--timeout`):
/// a backstop, since every `mm` process in it has its CPU limit. The
/// longest chain, own case 466 at 1:1000, takes 141 s alone and 219–223 s
/// on a loaded orb [M], so 300 s failed `check` on a busy machine. On
/// 4b32aa2 it takes 196 s alone, mostly in the kernel (757 restores in new
/// processes), and 774–879 s while the rest of the parallel `check` runs
/// on 16 cores [M], so 15 minutes left too little room. Restored in one
/// process, the chain takes 101 s alone and 123 s in a whole run [M].
const CASE_TIMEOUT: Duration = Duration::from_mins(30);
/// The differences the gate allows: `FILE<TAB>MODE<TAB>COLUMNS<TAB>reason`
/// per line, `COLUMNS` a comma-separated subset of `report`, `fuel`,
/// `digest` and `refused` (a `cross` chain ended at a restore the other
/// target refused for memory); `#` starts a comment.
const RESULTS: &str = "conformance/durability-results.txt";
/// The most one job holds in its scratch directory at once: the case and
/// one image, which the chain rewrites in place and the default 256 MiB
/// memory limit bounds (267 MB at most, own case 534 at 1:1000 [M]).
const SCRATCH_PER_JOB: u64 = 320 << 20;
/// The tmpfs the jobs' scratch goes to when it has room.
const TMPFS: &str = "/dev/shm";
/// A run's scratch directory, under [`TMPFS`] or the system's temporary
/// directory: this, then the pid of the xtask that made it.
const SCRATCH_PREFIX: &str = "mm-durability-";
/// The parked modes, and the columns each is compared in.
/// `restore-vs-snapshot` compares the restore chain with the session that
/// took the same snapshots and went on, not with the unparked run.
const NATIVE_MODES: [&str; 4] = ["parks", "snapshot", "restore", "restore-vs-snapshot"];
const CROSS_MODES: [&str; 4] = ["cross", "wasm", "wasm-parks", "wasm-snapshot"];
const COLUMNS: [&str; 4] = ["report", "fuel", "digest", "refused"];
/// The one rule for the cross-target modes' digests: an image holds the
/// bytes charged outside the arena as the target that wrote it counts
/// them (`Vec` capacities, the word size), so the final image follows the
/// target in every case that charges any (the accounting cause in
/// `RESULTS`). The gate allows it in every case instead of an entry per
/// case and mode; report, fuel and `refused` stay per case.
const CROSS_DIGEST: &str =
    "the cross-target modes (cross, wasm, wasm-parks, wasm-snapshot) may differ in digest";

/// The trailer that lets the commits since the base add an entry to
/// `RESULTS` or widen one: `Durability-Accepted: <file> <mode> <columns>
/// <reason>`, the columns at least those added.
const ACCEPTED: &str = "Durability-Accepted:";
/// Stands for [`ACCEPTED`] lines, one a line, while the tree has
/// uncommitted changes.
const ACCEPTED_VAR: &str = "MM_DURABILITY_ACCEPT";
/// The trailer that names a case whose unparked fuel moved from the
/// base's: `Fuel: <case> <base> <head> <cause>`.
const FUEL: &str = "Fuel:";
/// Stands for [`FUEL`] lines, one a line, while the tree has uncommitted
/// changes.
const FUEL_VAR: &str = "MM_FUEL_ACCEPT";
/// What a cached fuel count means: change it when the way it is measured
/// changes (the oracle's unparked run, which the key holds, aside).
const FUEL_RECIPE: &str = "unparked fuel and report 2";

/// Recorded differences by case and mode.
type Results = BTreeMap<(String, String), Recorded>;

/// A recorded difference: the columns and why.
struct Recorded {
    columns: Vec<String>,
    reason: String,
}

struct Job {
    case: PathBuf,
    spec: String,
    max_fuel: Option<&'static str>,
    /// Cross-target: which target writes the first snapshot.
    first: Option<&'static str>,
}

/// The cross-target run's second engine: wasmtime and the precompiled
/// wasm32-wasip1 `mm`.
struct Alternate {
    wasmtime: PathBuf,
    module: PathBuf,
}

struct Outcome {
    file: String,
    spec: String,
    status: String,
    parks: u64,
    reason: String,
    /// Mode -> the columns in which it differed from the unparked run.
    diffs: BTreeMap<String, Vec<String>>,
    /// The fuel the unparked run spent, when it ran, and a hash of its
    /// report.
    unparked_fuel: Option<u64>,
    unparked_report: Option<String>,
}

#[allow(
    clippy::too_many_lines,
    reason = "options, case lists, workers and the report in order"
)]
pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let mut filter: Option<String> = None;
    let mut every: Option<String> = None;
    let mut fine = FINE.to_owned();
    let mut timeout = MM_TIMEOUT_SECS;
    let mut cross = false;
    let mut short_corpus = false;
    let mut built = false;
    let mut record = false;
    let mut no_digest = false;
    let mut base_rev = "origin/main".to_owned();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--filter" => filter = Some(it.next().ok_or("--filter needs a substring")?.clone()),
            "--short-corpus" => short_corpus = true,
            "--cross-target" => cross = true,
            "--cross-target-built" => {
                cross = true;
                built = true;
            }
            "--record" => record = true,
            "--no-digest" => no_digest = true,
            "--every" => every = Some(it.next().ok_or("--every needs N or N:M")?.clone()),
            "--fine" => fine.clone_from(it.next().ok_or("--fine needs N:M")?),
            "--base" => base_rev.clone_from(it.next().ok_or("--base needs a revision")?),
            "--timeout" => {
                let value = it.next().ok_or("--timeout needs seconds")?;
                timeout = value
                    .parse()
                    .map_err(|_| format!("--timeout: `{value}` is not a number of seconds"))?;
            }
            other => return Err(format!("durability: unknown option `{other}`")),
        }
    }
    if short_corpus && (cross || every.is_some() || fine != FINE || no_digest || record) {
        return Err(
            "--short-corpus runs only its own native policy, without --record or --no-digest"
                .to_owned(),
        );
    }
    if record && (filter.is_some() || every.is_some() || fine != FINE || no_digest) {
        return Err(
            "--record rewrites the results of a whole run at the default policy: \
             no --filter, --every, --fine or --no-digest"
                .to_owned(),
        );
    }
    let root = workspace_root();
    let recorded = read_results(&root.join(RESULTS))?;
    let base = git(&root, &["merge-base", &base_rev, "HEAD"])
        .map_err(|e| format!("durability: no merge base with {base_rev} to compare with: {e}"))?;
    // The change against the base: the entries the head's `RESULTS` adds
    // or widens, and the fuel diff, which needs every case's unparked run
    // as the base's runs (no collection at every safepoint). Judged once
    // per `check`, by the run at the default policy; `--cross-target`
    // and the other stages read the same file.
    let judge_change = filter.is_none()
        && every.is_none()
        && !cross
        && !short_corpus
        && !record
        && !no_digest
        // Only the values `mm` stresses with: any other runs unstressed,
        // and is judged as such.
        && !matches!(std::env::var("MM_GC_STRESS").as_deref(), Ok("1" | "inc"));
    let unaccepted = if judge_change {
        entries_since(&root, &base, &recorded)?
    } else {
        Vec::new()
    };
    let mm = micro_monty_binary()?;
    let python = python();
    let oracle = root.join("conformance/oracle.py");
    let alternate = if cross {
        Some(
            crate::wasm::wasip1_mm(built)
                .map(|(wasmtime, module)| Alternate { wasmtime, module })?,
        )
    } else {
        None
    };

    let mut own: Vec<PathBuf> = if short_corpus {
        Vec::new()
    } else {
        fs::read_dir(root.join("conformance/own"))
            .map_err(|e| format!("cannot read conformance/own: {e}"))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "py"))
            .collect()
    };
    own.sort();
    let results = root.join("conformance/results/micro-monty.jsonl");
    let text = fs::read_to_string(&results)
        .map_err(|e| format!("cannot read {}: {e}", results.display()))?;
    // The cross-target run covers the own cases only.
    let mut corpus: Vec<PathBuf> = if cross { "" } else { &text }
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["status"] == "pass")
        .filter_map(|v| {
            v["file"]
                .as_str()
                .map(|f| root.join("conformance/monty").join(f))
        })
        .collect();
    corpus.sort();
    let keep = |p: &PathBuf| {
        filter
            .as_deref()
            .is_none_or(|f| p.to_string_lossy().contains(f))
    };
    let mut jobs = Vec::new();
    for (k, case) in own.iter().chain(&corpus).enumerate() {
        if !keep(case) {
            continue;
        }
        let in_fine = k < own.len() || (k - own.len()).is_multiple_of(FINE_STRIDE);
        if short_corpus {
            if !in_fine {
                jobs.push(Job {
                    case: case.clone(),
                    spec: "1".to_owned(),
                    max_fuel: Some(SHORT_MAX_FUEL),
                    first: None,
                });
            }
            continue;
        }
        if cross {
            for first in ["native", "wasm"] {
                jobs.push(Job {
                    case: case.clone(),
                    spec: every.clone().unwrap_or_else(|| COARSE.to_owned()),
                    max_fuel: None,
                    first: Some(first),
                });
            }
            continue;
        }
        if let Some(n) = &every {
            jobs.push(Job {
                case: case.clone(),
                spec: n.clone(),
                max_fuel: None,
                first: None,
            });
            continue;
        }
        jobs.push(Job {
            case: case.clone(),
            spec: COARSE.to_owned(),
            max_fuel: None,
            first: None,
        });
        if in_fine {
            // `--record` runs the subset at both gates' policies: which park
            // differs depends on the policy (463's `parks` digest differs at
            // 1:1000 only), so an entry goes only when no gate would see it.
            let specs = if record {
                &[DEV_FINE, FINE][..]
            } else {
                &[fine.as_str()][..]
            };
            for spec in specs {
                jobs.push(Job {
                    case: case.clone(),
                    spec: (*spec).to_owned(),
                    max_fuel: None,
                    first: None,
                });
            }
        }
    }
    if jobs.is_empty() {
        return Err("no case matches the filter".to_owned());
    }
    // Longest first, by the times the last run recorded, so no long chain
    // starts last; without a record, fine-grained runs first (they take
    // longest), then by name. The order changes no run's result.
    let times_file = root.join(if cross {
        "target/durability/times-cross.tsv"
    } else if short_corpus {
        "target/durability/times-short.tsv"
    } else {
        "target/durability/times.tsv"
    });
    let known = read_times(&times_file);
    let last_time = |job: &Job| known.get(&job_key(job)).copied().unwrap_or(f64::INFINITY);
    jobs.sort_by(|a, b| {
        last_time(b)
            .total_cmp(&last_time(a))
            .then_with(|| (a.spec != fine, &a.case).cmp(&(b.spec != fine, &b.case)))
    });
    let workers = thread::available_parallelism().map_or(1, usize::from);
    // A run killed before its end leaves its scratch behind, on the
    // tmpfs as memory no one can reclaim: remove those first, so the
    // room check below sees what is really free.
    if Path::new("/proc/self").is_dir() {
        let alive = |pid: u32| Path::new(&format!("/proc/{pid}")).exists();
        for (dir, bytes) in sweep(&[Path::new(TMPFS), &std::env::temp_dir()], alive) {
            println!(
                "durability: removed {} ({} MiB), left by a run that is gone",
                dir.display(),
                bytes >> 20
            );
        }
    }
    let (scratch, place) = scratch_dir(workers.min(jobs.len()));
    let policy = match &every {
        _ if short_corpus => format!("at 1 for cases spending at most {SHORT_MAX_FUEL} fuel"),
        _ if cross => format!(
            "at {}, each snapshot restored on the other target (native <-> wasm32-wasip1, \
             both directions)",
            every.as_deref().unwrap_or(COARSE)
        ),
        Some(n) => format!("at {n}"),
        None => format!(
            "at {COARSE} (N:M = every N fuel units, at most ~M parks), and at {} for the \
             own cases and one corpus case in {FINE_STRIDE}",
            if record {
                format!("{DEV_FINE} and {FINE}")
            } else {
                fine.clone()
            }
        ),
    };
    let chains = if cross {
        "one mm process per park".to_owned()
    } else {
        format!("at {COARSE} one mm process per park, finer in one process")
    };
    println!(
        "durability: {} own + {} corpus cases ({} runs), parked {policy} and at every host \
         call, {chains} ({}), {workers} workers, scratch {place}",
        own.iter().filter(|p| keep(p)).count(),
        if short_corpus {
            jobs.len()
        } else {
            corpus.iter().filter(|p| keep(p)).count()
        },
        jobs.len(),
        mm.display()
    );
    let started = Instant::now();
    let next = AtomicUsize::new(0);
    let outcomes = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..workers.min(jobs.len()) {
            scope.spawn(|| {
                while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let start = Instant::now();
                    let o = run_job(
                        &python,
                        &oracle,
                        &mm,
                        alternate.as_ref(),
                        scratch.as_deref(),
                        job,
                        timeout,
                    );
                    let took = start.elapsed().as_secs_f64();
                    if let Ok(mut all) = outcomes.lock() {
                        all.push((job_key(job), took, o));
                    }
                }
            });
        }
    });
    let timed = outcomes
        .into_inner()
        .map_err(|_| "a worker thread panicked".to_owned())?;
    write_times(&times_file, &timed);
    let mut outcomes: Vec<Outcome> = timed.into_iter().map(|(_, _, o)| o).collect();
    outcomes.sort_by(|a, b| (&a.file, &a.spec).cmp(&(&b.file, &b.spec)));
    let fuel_failed = if judge_change {
        let gate = FuelGate {
            root: &root,
            base: &base,
            python: &python,
            oracle: &oracle,
            timeout,
            workers,
        };
        gate.judge(own.iter().chain(&corpus), &outcomes)
    } else {
        Ok(Vec::new())
    };
    if let Some(dir) = &scratch {
        // Empty unless a job was killed before its oracle cleaned up.
        let _ = fs::remove_dir_all(dir);
    }
    let fuel_failed = fuel_failed?;
    let label = if cross {
        "durability (cross-target)"
    } else {
        "durability"
    };
    let parks: u64 = outcomes.iter().map(|o| o.parks).sum();
    let modes: &[&str] = if cross { &CROSS_MODES } else { &NATIVE_MODES };
    // Every (case, mode, column) that differed, and the runs that failed:
    // crashed, timed out, or differed where `RESULTS` records nothing.
    let mut seen: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut failed: Vec<String> = Vec::new();
    for o in &outcomes {
        match o.status.as_str() {
            "pass" | "skip" => continue,
            "differs" => {}
            _ => {
                failed.push(format!(
                    "{} (at {}): {} [{}]",
                    o.file, o.spec, o.reason, o.status
                ));
                continue;
            }
        }
        let mut unrecorded = Vec::new();
        for (mode, columns) in &o.diffs {
            let allowed = recorded.get(&(o.file.clone(), mode.clone()));
            for column in columns {
                // The cross-target modes may differ in the digest, every
                // case: no entry allows it ([`CROSS_DIGEST`]).
                if column == "digest" && (no_digest || CROSS_MODES.contains(&mode.as_str())) {
                    continue;
                }
                let entry = seen.entry((o.file.clone(), mode.clone())).or_default();
                if !entry.contains(column) {
                    entry.push(column.clone());
                }
                if allowed.is_none_or(|r| !r.columns.contains(column)) {
                    unrecorded.push(format!("{mode} {column}"));
                }
            }
        }
        if !unrecorded.is_empty() {
            failed.push(format!(
                "{} (at {}): {} not in {RESULTS}; {}",
                o.file,
                o.spec,
                unrecorded.join(", "),
                o.reason
            ));
        }
    }
    let skipped = outcomes.iter().filter(|o| o.status == "skip").count();
    let ran = outcomes.len() - skipped;
    println!(
        "{label}: {} of {ran} runs equal to an unparked run in every mode, {skipped} skipped, \
         {parks} parks (= {parks} snapshots restored in a new engine), {:.1} s",
        outcomes.iter().filter(|o| o.status == "pass").count(),
        started.elapsed().as_secs_f64()
    );
    let columns: &[&str] = if no_digest {
        &COLUMNS[..2]
    } else {
        &COLUMNS[..3]
    };
    for mode in modes {
        let runs = outcomes
            .iter()
            .filter(|o| o.status == "pass" || o.diffs.contains_key(*mode) || o.status == "differs");
        let runs: Vec<&Outcome> = runs.filter(|o| o.status != "skip").collect();
        let runs: Vec<&Outcome> = if *mode == "wasm" || mode.starts_with("wasm-") {
            runs.into_iter()
                .filter(|o| o.spec.ends_with("wasm first"))
                .collect()
        } else {
            runs
        };
        if runs.is_empty() {
            continue;
        }
        let mut line = format!("  {mode:<19}");
        for column in columns {
            let equal = runs
                .iter()
                .filter(|o| {
                    o.diffs
                        .get(*mode)
                        .is_none_or(|d| !d.iter().any(|c| c == column))
                })
                .count();
            let _ = write!(line, " {column} {equal}/{}", runs.len());
        }
        println!("{line}");
    }
    // Recorded differences no run showed: a whole run at the default
    // policy shrinks the file with `--record`.
    let stale: Vec<(String, String, String)> = recorded
        .iter()
        .filter(|((_, mode), _)| modes.contains(&mode.as_str()))
        .flat_map(|((file, mode), r)| {
            r.columns.iter().filter_map(|c| {
                let shown = seen
                    .get(&(file.clone(), mode.clone()))
                    .is_some_and(|s| s.contains(c));
                (!shown).then(|| (file.clone(), mode.clone(), c.clone()))
            })
        })
        .collect();
    if filter.is_none() && every.is_none() && !no_digest && !short_corpus {
        for (file, mode, column) in &stale {
            println!(
                "  note: {file} {mode} {column} is recorded in {RESULTS} but no run differed in it"
            );
        }
    }
    // A run that crashed, timed out or differed unrecorded did not show
    // what its case differs in, so its entries would look stale: write
    // nothing then.
    if record && !failed.is_empty() {
        println!(
            "{label}: --record left {RESULTS} as it was: a run removes entries only when every \
             job finished and differed only where it records"
        );
    } else if record {
        write_results(&root.join(RESULTS), &recorded, &seen, modes)?;
        println!(
            "{label}: rewrote {RESULTS} without the {} stale entries",
            stale.len()
        );
    }
    let entry_count = unaccepted.len();
    failed.extend(unaccepted);
    let fuel_count = fuel_failed.len();
    failed.extend(fuel_failed);
    if failed.is_empty() {
        return Ok(());
    }
    for f in &failed {
        println!("  FAIL {f}");
    }
    if entry_count + fuel_count == failed.len() {
        return Err(format!(
            "{label}: {entry_count} unaccepted {RESULTS} entries, {fuel_count} unnamed fuel moves"
        ));
    }
    println!(
        "  A difference that is a known cause (the causes in {RESULTS}'s header) is \
         added there by hand, one line per case and mode with its cause and closing step, \
         and named with its reason in the commit message; any other difference is a bug. \
         --record only removes entries."
    );
    Err(format!("{label}: {} runs failed", failed.len()))
}

/// `RESULTS`: the recorded columns and reason by case and mode.
fn read_results(path: &Path) -> Result<Results, String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    parse_results(&text, &path.display().to_string(), false)
}

/// The entries of a `RESULTS` file's `text` (named `path` in errors). A
/// base's file (`base`) may still hold the cross-target digests the rule
/// [`CROSS_DIGEST`] replaced: they are dropped, not refused.
fn parse_results(text: &str, path: &str, base: bool) -> Result<Results, String> {
    let mut recorded = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = || {
            format!(
                "{}:{}: want `FILE<TAB>MODE<TAB>COLUMNS<TAB>reason`",
                path,
                n + 1
            )
        };
        let mut parts = line.splitn(4, '\t');
        let (Some(file), Some(mode), Some(columns), Some(reason)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(bad());
        };
        let mut columns: Vec<String> = columns.split(',').map(str::to_owned).collect();
        if base && CROSS_MODES.contains(&mode) {
            columns.retain(|c| c != "digest");
            if columns.is_empty() {
                continue;
            }
        }
        let known = NATIVE_MODES.contains(&mode) || CROSS_MODES.contains(&mode);
        if !known
            || reason.trim().is_empty()
            || !columns.iter().all(|c| COLUMNS.contains(&c.as_str()))
        {
            return Err(bad());
        }
        if CROSS_MODES.contains(&mode) && columns.iter().any(|c| c == "digest") {
            return Err(format!(
                "{}:{}: {file} {mode}: {CROSS_DIGEST}, so no entry names it",
                path,
                n + 1
            ));
        }
        // A snapshot never changes the session (docs/spec.md §9.3): within
        // a target and GC mode, report and fuel do not depend on parks,
        // snapshots or restores, so no entry may allow them to.
        if NATIVE_MODES.contains(&mode) && columns.iter().any(|c| c == "report" || c == "fuel") {
            return Err(format!(
                "{}:{}: {file} {mode}: the native modes compare report and fuel strictly",
                path,
                n + 1
            ));
        }
        let key = (file.to_owned(), mode.to_owned());
        if recorded.contains_key(&key) {
            return Err(format!(
                "{}:{}: {file} {mode} is recorded twice",
                path,
                n + 1
            ));
        }
        recorded.insert(
            key,
            Recorded {
                columns,
                reason: reason.trim().to_owned(),
            },
        );
    }
    Ok(recorded)
}

/// Rewrites `RESULTS` keeping its comments and, for this run's `modes`,
/// only the columns a run differed in; it never adds an entry.
fn write_results(
    path: &Path,
    recorded: &BTreeMap<(String, String), Recorded>,
    seen: &BTreeMap<(String, String), Vec<String>>,
    modes: &[&str],
) -> Result<(), String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut out = String::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let key = match (parts.next(), parts.next()) {
            (Some(file), Some(mode)) if !line.starts_with('#') => {
                (file.to_owned(), mode.to_owned())
            }
            _ => {
                let _ = writeln!(out, "{line}");
                continue;
            }
        };
        let Some(r) = recorded.get(&key) else {
            continue;
        };
        let columns: Vec<&String> = if modes.contains(&key.1.as_str()) {
            let shown = seen.get(&key);
            r.columns
                .iter()
                .filter(|c| shown.is_some_and(|s| s.contains(c)))
                .collect()
        } else {
            r.columns.iter().collect()
        };
        if !columns.is_empty() {
            let columns: Vec<&str> = columns.iter().map(|c| c.as_str()).collect();
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t{}",
                key.0,
                key.1,
                columns.join(","),
                r.reason
            );
        }
    }
    fs::write(path, out).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The values of the `prefix` trailer lines in the commits since `base`,
/// each with its commit's short id, and each line of `var` (commit `var`)
/// while the tree has uncommitted changes: the way `accept.rs` reads the
/// Ir gates' lines.
fn trailer_lines(
    root: &Path,
    prefix: &str,
    base: &str,
    var: &str,
) -> Result<Vec<(String, String)>, String> {
    let range = format!("{base}..HEAD");
    let log = git(root, &["log", "--reverse", "--format=%H%x1f%B%x1d", &range])?;
    let records: Vec<(&str, &str)> = log
        .split('\x1d')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|record| record.split_once('\x1f').unwrap_or((record, "")))
        .collect();
    // A reverted commit's lines name nothing ([`crate::accept::reverted`]).
    let dropped = crate::accept::reverted(records.iter().rev().copied());
    let mut out = Vec::new();
    for &(sha, body) in records.iter().filter(|(sha, _)| !dropped.contains(*sha)) {
        let short = &sha[..sha.len().min(10)];
        for line in body.lines() {
            if let Some(value) = line.strip_prefix(prefix) {
                out.push((short.to_owned(), value.trim().to_owned()));
            }
        }
    }
    if let Some(value) = std::env::var(var).ok().filter(|v| !v.trim().is_empty()) {
        let dirty = !git(root, &["status", "--porcelain", "--untracked-files=no"])?.is_empty();
        if dirty {
            out.extend(
                value
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(|l| (var.to_owned(), l.to_owned())),
            );
        } else {
            println!("{var} is ignored in a clean tree: only a committed `{prefix}` line counts");
        }
    }
    Ok(out)
}

/// The columns each entry of `head` has that `base`'s same entry lacks
/// (all of them for a new entry), by case and mode.
fn widened(base: &Results, head: &Results) -> Vec<((String, String), Vec<String>)> {
    head.iter()
        .filter_map(|(key, r)| {
            let before = base.get(key).map_or(&[][..], |b| &b.columns[..]);
            let added: Vec<String> = r
                .columns
                .iter()
                .filter(|c| !before.contains(c))
                .cloned()
                .collect();
            (!added.is_empty()).then(|| (key.clone(), added))
        })
        .collect()
}

/// The widened entries no `Durability-Accepted: <file> <mode> <columns>
/// <reason>` line in `lines` (commit, value) covers, each as a failure;
/// a malformed line is one too.
fn entry_verdict(
    widened: &[((String, String), Vec<String>)],
    lines: &[(String, String)],
) -> Vec<String> {
    let mut failures = Vec::new();
    let mut accepted = Vec::new();
    for (at, value) in lines {
        let f: Vec<&str> = value.split_whitespace().collect();
        if f.len() < 4 || !f[2].split(',').all(|c| COLUMNS.contains(&c)) {
            failures.push(format!(
                "{ACCEPTED} in {at}: `{value}` is not `<file> <mode> <columns> <reason>`"
            ));
            continue;
        }
        accepted.push((f[0], f[1], f[2].split(',').collect::<Vec<_>>(), at));
    }
    for ((file, mode), added) in widened {
        let by = accepted.iter().find(|(f, m, columns, _)| {
            f == file && m == mode && added.iter().all(|c| columns.contains(&c.as_str()))
        });
        match by {
            Some((.., at)) => println!(
                "durability: {RESULTS} adds {file} {mode} {}, accepted by {at}",
                added.join(",")
            ),
            None => failures.push(format!(
                "{RESULTS} adds {file} {mode} {} over the base's; if the difference is \
                 intended, put `{ACCEPTED} {file} {mode} {} <reason>` in the commit message \
                 ({ACCEPTED_VAR} with the same text stands for it before committing)",
                added.join(","),
                added.join(",")
            )),
        }
    }
    failures
}

/// The base's `RESULTS` against the head's: each entry the head adds or
/// widens without an accepting line, as a failure. Removing or narrowing
/// an entry always passes.
fn entries_since(root: &Path, base: &str, head: &Results) -> Result<Vec<String>, String> {
    let text = git(root, &["show", &format!("{base}:{RESULTS}")]).unwrap_or_default();
    let base_results = parse_results(&text, &format!("{base}:{RESULTS}"), true)?;
    let widened = widened(&base_results, head);
    if widened.is_empty() {
        return Ok(Vec::new());
    }
    let lines = trailer_lines(root, ACCEPTED, base, ACCEPTED_VAR)?;
    Ok(entry_verdict(&widened, &lines))
}

/// A case whose unparked fuel moved from the base's.
#[derive(Debug, PartialEq)]
struct Move {
    case: String,
    base: u64,
    head: u64,
}

/// The cases whose fuel differs between `base` and `head`, by name; a
/// case only one side counted is no move.
fn fuel_moves(base: &BTreeMap<String, u64>, head: &BTreeMap<String, u64>) -> Vec<Move> {
    head.iter()
        .filter_map(|(case, &h)| {
            let &b = base.get(case)?;
            (b != h).then(|| Move {
                case: case.clone(),
                base: b,
                head: h,
            })
        })
        .collect()
}

/// Why the base has no fuel count for a case.
#[derive(Debug)]
enum Uncounted {
    /// The base ran the case and it failed there (the oracle's status:
    /// `crash`, `timeout`, ...): no count to move from, which a push that
    /// fixes the case on the head brings.
    Failed(String),
    /// The base could not run it: its `mm` rejected the oracle's command
    /// line (`unrun`, the CLI's exit status 2) or is missing, or the oracle
    /// printed no line for it.
    Unrun(String),
}

/// Prints how many of the head's cases the base counted, how many it ran
/// but that failed there and how many it could not run, and returns the
/// failure that names the first few it could not run: a move is judged
/// only where the base has a count, so a base that cannot be measured
/// would otherwise pass every case.
fn base_coverage(
    base: &BTreeMap<String, u64>,
    head: &BTreeMap<&String, String>,
    uncounted: &BTreeMap<String, Uncounted>,
) -> Vec<String> {
    let mut failed = Vec::new();
    let mut unrun = Vec::new();
    for c in head.keys().filter(|c| !base.contains_key(c.as_str())) {
        match uncounted.get(c.as_str()) {
            Some(Uncounted::Failed(status)) => failed.push(format!("{c}: {status}")),
            Some(Uncounted::Unrun(why)) => unrun.push(format!("{c} ({why})")),
            None => unrun.push(format!("{c} (no report from the oracle)")),
        }
    }
    println!(
        "durability: the base counted {} of the head's {} cases; {} uncounted on the base (they \
         failed there), {} it could not run",
        head.len() - failed.len() - unrun.len(),
        head.len(),
        failed.len(),
        unrun.len()
    );
    for f in &failed {
        println!("durability: uncounted on the base: {f}");
    }
    if unrun.is_empty() {
        return Vec::new();
    }
    let more = unrun.len().saturating_sub(5);
    let mut named = unrun.iter().take(5).cloned().collect::<Vec<_>>();
    if more > 0 {
        named.push(format!("{more} more"));
    }
    vec![format!(
        "the base could not run {} of the head's {} cases, so their fuel is not judged: {}",
        unrun.len(),
        head.len(),
        named.join("; ")
    )]
}

/// Prints the table of `moves` and returns, as failures, each move no
/// `Fuel: <case> <base> <head> <cause>` line in `lines` (commit, value)
/// names with its numbers, and each malformed line.
fn fuel_verdict(moves: &[Move], lines: &[(String, String)]) -> Vec<String> {
    let mut failures = Vec::new();
    let mut named = Vec::new();
    for (at, value) in lines {
        let f: Vec<&str> = value.split_whitespace().collect();
        match f[..] {
            [case, base, head, _, ..]
                if base.parse::<u64>().is_ok() && head.parse::<u64>().is_ok() =>
            {
                named.push((
                    case,
                    base.parse::<u64>().unwrap_or(0),
                    head.parse::<u64>().unwrap_or(0),
                    at,
                ));
            }
            _ => failures.push(format!(
                "{FUEL} in {at}: `{value}` is not `<case> <base> <head> <cause>`"
            )),
        }
    }
    if moves.is_empty() {
        println!("durability: no case's unparked fuel moved from the base's");
        return failures;
    }
    println!(
        "durability: {} cases' unparked fuel moved from the base's:",
        moves.len()
    );
    println!(
        "  {:<44} {:>12} {:>12} {:>9}  named by",
        "case", "base", "head", "change"
    );
    for m in moves {
        let by = named
            .iter()
            .find(|(c, b, h, _)| *c == m.case && *b == m.base && *h == m.head)
            .map(|(.., at)| at.as_str());
        #[allow(clippy::cast_precision_loss, reason = "a percentage of fuel")]
        let change = (m.head as f64 / m.base.max(1) as f64 - 1.0) * 100.0;
        println!(
            "  {:<44} {:>12} {:>12} {:>+8.2}%  {}",
            m.case,
            m.base,
            m.head,
            change,
            by.unwrap_or("-")
        );
        if by.is_none() {
            failures.push(format!(
                "{} spends {} fuel unparked, the base {}; if the move is intended, put \
                 `{FUEL} {} {} {} <cause>` in the commit message ({FUEL_VAR} with the same \
                 text stands for it before committing)",
                m.case, m.head, m.base, m.case, m.base, m.head
            ));
        }
    }
    failures
}

/// The fuel diff against the base: the base's `mm` runs every case the
/// head ran unparked, through the head's oracle (`--fuel-only`), which
/// shows each case as the same fixed path (`mm exec --as`) wherever its
/// scratch directory is, so only the engine moves a count. The counts are
/// cached in `target/durability/fuel/` by the hash of the base's build
/// inputs (`xtask/src/size.rs`'s), the oracle and each case, and a clean
/// head caches its own, so a change's base is usually counted already.
struct FuelGate<'a> {
    root: &'a Path,
    base: &'a str,
    python: &'a Path,
    oracle: &'a Path,
    timeout: u64,
    workers: usize,
}

impl FuelGate<'_> {
    /// The failures: moves `Fuel:` lines do not name, and a case whose
    /// unparked fuel differed between the head's jobs.
    fn judge<'c>(
        &self,
        cases: impl Iterator<Item = &'c PathBuf>,
        outcomes: &[Outcome],
    ) -> Result<Vec<String>, String> {
        let cases: BTreeMap<String, &PathBuf> = cases
            .filter_map(|p| Some((p.file_name()?.to_string_lossy().into_owned(), p)))
            .collect();
        let mut failures = Vec::new();
        let mut head: BTreeMap<String, u64> = BTreeMap::new();
        let mut reports: BTreeMap<String, String> = BTreeMap::new();
        for o in outcomes {
            let Some(fuel) = o.unparked_fuel else {
                continue;
            };
            if let Some(r) = &o.unparked_report {
                reports.insert(o.file.clone(), r.clone());
            }
            match head.insert(o.file.clone(), fuel) {
                Some(other) if other != fuel => failures.push(format!(
                    "{}: the unparked run spent {other} fuel in one job and {fuel} in another",
                    o.file
                )),
                _ => {}
            }
        }
        let hashes: BTreeMap<&String, String> = head
            .keys()
            .filter_map(|c| {
                let bytes = fs::read(cases.get(c)?).ok()?;
                Some((c, crate::wasm_ir::source_hash(&bytes)))
            })
            .collect();
        let oracle = crate::wasm_ir::source_hash(
            &fs::read(self.oracle).map_err(|e| format!("{}: {e}", self.oracle.display()))?,
        );
        let header = format!("# {FUEL_RECIPE}; oracle {oracle}");
        let cache = self.root.join("target/durability/fuel");
        // The head's counts are cached under its committed inputs only when
        // they are the counts of those inputs: no uncommitted change, no
        // untracked file a build reads (`mm-stdlib` compiles every module
        // in its directory), and the tree's own `mm`, not `$MM`'s.
        let clean = git(
            self.root,
            &[
                &["status", "--porcelain", "--untracked-files=normal", "--"][..],
                &crate::size::INPUTS,
            ]
            .concat(),
        )?
        .is_empty()
            && git(
                self.root,
                &["status", "--porcelain", "--untracked-files=no"],
            )?
            .is_empty()
            && std::env::var_os("MM").is_none_or(|v| v.is_empty());
        if clean {
            let file = cache.join(format!("{}.tsv", crate::size::inputs(self.root, "HEAD")?));
            let counts: BTreeMap<String, Counted> = head
                .iter()
                .filter(|(c, _)| hashes.contains_key(c))
                .filter_map(|(c, &f)| Some((c.clone(), (f, reports.get(c)?.clone()))))
                .collect();
            save_fuel(&file, &header, &counts, &hashes);
        }
        let file = cache.join(format!(
            "{}.tsv",
            crate::size::inputs(self.root, self.base)?
        ));
        let mut counted = load_fuel(&file, &header, &hashes);
        let missing: Vec<&PathBuf> = hashes
            .keys()
            .filter(|c| !counted.contains_key(c.as_str()))
            .filter_map(|c| cases.get(*c).copied())
            .collect();
        let mut uncounted = BTreeMap::new();
        if !missing.is_empty() {
            let short = &self.base[..self.base.len().min(10)];
            println!(
                "durability: counting {} cases' unparked fuel on the base, {short} (cached \
                 afterwards)",
                missing.len()
            );
            let mm = self.base_mm()?;
            for (case, got) in self.count(&mm, &missing)? {
                match got {
                    Ok(n) => {
                        counted.insert(case, n);
                    }
                    Err(why) => {
                        uncounted.insert(case, why);
                    }
                }
            }
            save_fuel(&file, &header, &counted, &hashes);
        }
        let base = against_head(counted, &reports, &mut uncounted);
        failures.extend(base_coverage(&base, &hashes, &uncounted));
        let moves = fuel_moves(&base, &head);
        let lines = trailer_lines(self.root, FUEL, self.base, FUEL_VAR)?;
        failures.extend(fuel_verdict(&moves, &lines));
        Ok(failures)
    }

    /// The base's release `mm`, built in a worktree outside the checkout
    /// with its own toolchain.
    fn base_mm(&self) -> Result<PathBuf, String> {
        let refs = crate::shipped::refs_dir("durability");
        let tree = refs.join("base-src");
        let target = refs.join("base-target");
        checkout(self.root, &tree, self.base)?;
        // rustup's `cargo`, not `$CARGO`, so the tree's
        // rust-toolchain.toml picks its toolchain.
        let status = Command::new("cargo")
            .args([
                "build",
                "--release",
                "--locked",
                "--quiet",
                "--package",
                "mm-cli",
            ])
            .current_dir(&tree)
            .env_remove("RUSTUP_TOOLCHAIN")
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env("CARGO_TARGET_DIR", &target)
            .status()
            .map_err(|e| format!("cannot run cargo: {e}"))?;
        if !status.success() {
            return Err(format!("the base's mm did not build in {}", tree.display()));
        }
        Ok(target.join("release/mm"))
    }

    /// Each case's unparked fuel on `mm`, or why it has none, the cases
    /// split over the workers; a case the oracle printed no line for is
    /// left out.
    fn count(
        &self,
        mm: &Path,
        cases: &[&PathBuf],
    ) -> Result<BTreeMap<String, Result<Counted, Uncounted>>, String> {
        let chunk = cases.len().div_ceil(self.workers.max(1));
        let out = Mutex::new(BTreeMap::new());
        let error = Mutex::new(None);
        let (shared, failed) = (&out, &error);
        thread::scope(|scope| {
            for part in cases.chunks(chunk.max(1)) {
                scope.spawn(move || {
                    let got = Command::new(self.python)
                        .arg(self.oracle)
                        .args(["--engine", "micro-monty", "--fuel-only", "--timeout"])
                        .arg(self.timeout.to_string())
                        .arg("--mm")
                        .arg(mm)
                        .args(part)
                        .stdin(Stdio::null())
                        .stderr(Stdio::inherit())
                        .output();
                    match got {
                        Ok(o) => {
                            let text = String::from_utf8_lossy(&o.stdout);
                            let mut all = shared
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            for v in text
                                .lines()
                                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                            {
                                if let Some(f) = v["file"].as_str() {
                                    let status = v["status"].as_str().unwrap_or("?");
                                    let why = || {
                                        let r = v["reason"].as_str().unwrap_or("no reason");
                                        let r: String = r.chars().take(160).collect();
                                        if status == "unrun" {
                                            Uncounted::Unrun(r)
                                        } else {
                                            Uncounted::Failed(format!("{status}: {r}"))
                                        }
                                    };
                                    let counted = v["unparked_fuel"]
                                        .as_u64()
                                        .zip(v["unparked_report"].as_str().map(str::to_owned));
                                    all.insert(f.to_owned(), counted.ok_or_else(why));
                                }
                            }
                        }
                        Err(e) => {
                            *failed
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                Some(format!("cannot run the oracle: {e}"));
                        }
                    }
                });
            }
        });
        if let Some(e) = error
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return Err(e);
        }
        Ok(out
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

/// A case's unparked fuel on one side, and a hash of its report.
type Counted = (u64, String);

/// The base's fuel of each case whose report is the head's. A case the
/// base ended another way (an exception the head fixed, an output the
/// head changes) ran another program: its fuel is no count to move from,
/// so it is uncounted on the base, as a case that failed there is, not a
/// fuel move (GT-07).
fn against_head(
    counted: BTreeMap<String, Counted>,
    reports: &BTreeMap<String, String>,
    uncounted: &mut BTreeMap<String, Uncounted>,
) -> BTreeMap<String, u64> {
    let mut base = BTreeMap::new();
    for (case, (fuel, report)) in counted {
        if reports.get(&case).is_some_and(|r| *r != report) {
            uncounted.insert(
                case,
                Uncounted::Failed(
                    "it ended another way there (its report is not the head's)".to_owned(),
                ),
            );
        } else {
            base.insert(case, fuel);
        }
    }
    base
}

/// The counts in a fuel cache file whose header is `header`, each for the
/// case hash in `hashes`.
fn load_fuel(
    path: &Path,
    header: &str,
    hashes: &BTreeMap<&String, String>,
) -> BTreeMap<String, Counted> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut lines = text.lines();
    if lines.next() != Some(header) {
        return BTreeMap::new();
    }
    lines
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (case, hash, fuel, report) = (f.next()?, f.next()?, f.next()?, f.next()?);
            (hashes.iter().find(|(c, _)| c.as_str() == case)?.1 == hash)
                .then(|| Some((case.to_owned(), (fuel.parse().ok()?, report.to_owned()))))?
        })
        .collect()
}

/// Writes `counts` to a fuel cache file, each with its case's hash; best
/// effort.
fn save_fuel(
    path: &Path,
    header: &str,
    counts: &BTreeMap<String, Counted>,
    hashes: &BTreeMap<&String, String>,
) {
    let mut text = format!("{header}\n");
    for (case, (fuel, report)) in counts {
        if let Some(hash) = hashes.get(case) {
            let _ = writeln!(text, "{case}\t{hash}\t{fuel}\t{report}");
        }
    }
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(path, text);
}

/// A job's key in the times file: its case and parking policy.
fn job_key(job: &Job) -> String {
    format!(
        "{}\t{}\t{}",
        job.case.display(),
        job.spec,
        job.first.unwrap_or("-")
    )
}

/// The seconds each job took on the last run, by [`job_key`]; empty when
/// there is no record.
fn read_times(path: &Path) -> HashMap<String, f64> {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let (key, secs) = line.rsplit_once('\t')?;
            Some((key.to_owned(), secs.parse().ok()?))
        })
        .collect()
}

/// Records each job's seconds for the next run's order, beside the jobs a
/// filtered run left out; best effort.
fn write_times(path: &Path, timed: &[(String, f64, Outcome)]) {
    let mut all: BTreeMap<String, f64> = read_times(path).into_iter().collect();
    all.extend(timed.iter().map(|(key, secs, _)| (key.clone(), *secs)));
    let mut text = String::new();
    for (key, secs) in all {
        let _ = writeln!(text, "{key}\t{secs:.2}");
    }
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(path, text);
}

/// Removes the scratch directories in `bases` whose run is not `alive` (by
/// the pid in its name), and returns each with the bytes it held. A
/// directory of a live run, or any other entry, stays.
fn sweep(bases: &[&Path], alive: impl Fn(u32) -> bool) -> Vec<(PathBuf, u64)> {
    let mut removed = Vec::new();
    for base in bases {
        let Ok(entries) = fs::read_dir(base) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name();
            let Some(pid) = name
                .to_str()
                .and_then(|n| n.strip_prefix(SCRATCH_PREFIX))
                .and_then(|p| p.parse::<u32>().ok())
            else {
                continue;
            };
            let dir = entry.path();
            if alive(pid) || !dir.is_dir() {
                continue;
            }
            let bytes = size_of(&dir);
            if fs::remove_dir_all(&dir).is_ok() {
                removed.push((dir, bytes));
            }
        }
    }
    removed
}

/// The bytes of the files under `dir`, without following links.
fn size_of(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
        {
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(entry.path()),
                Ok(t) if t.is_file() => total += entry.metadata().map_or(0, |m| m.len()),
                _ => {}
            }
        }
    }
    total
}

/// Where the jobs' scratch directories go, and how the header says it: a
/// directory on [`TMPFS`] when it has room for `jobs` jobs'
/// [`SCRATCH_PER_JOB`] and the memory twice that (a tmpfs page is memory
/// no one can reclaim; the jobs' own heaps need the rest), so the images a
/// fine chain writes and reads (about 33 GB each way for own cases 466
/// and 534 at 1:1000 [M]) never reach the disk; else one in the system's
/// temporary directory. Either is named for this run ([`SCRATCH_PREFIX`]),
/// so [`sweep`] finds it if the run is killed.
fn scratch_dir(jobs: usize) -> (Option<PathBuf>, String) {
    let need = SCRATCH_PER_JOB * jobs as u64;
    let mib = |b: u64| format!("{} MiB", b >> 20);
    // `df` prints the bytes available on the tmpfs; MemAvailable (KiB)
    // whether the memory behind it has them too.
    let tmpfs = Command::new("df")
        .args(["-B1", "--output=avail", TMPFS])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .nth(1)?
                .trim()
                .parse::<u64>()
                .ok()
        });
    let memory = fs::read_to_string("/proc/meminfo").ok().and_then(|m| {
        let line = m.lines().find(|l| l.starts_with("MemAvailable:"))?;
        Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? * 1024)
    });
    let own = format!("{SCRATCH_PREFIX}{}", std::process::id());
    let disk = |why: String| {
        let dir = std::env::temp_dir().join(&own);
        match fs::create_dir_all(&dir) {
            Ok(()) => (
                Some(dir.clone()),
                format!("on disk, {} ({why})", dir.display()),
            ),
            Err(e) => (
                None,
                format!("on disk ({why}; cannot create {}: {e})", dir.display()),
            ),
        }
    };
    let (Some(free), Some(memory)) = (tmpfs, memory) else {
        return disk(if !Path::new(TMPFS).is_dir() {
            format!("no {TMPFS}")
        } else if tmpfs.is_none() {
            format!("`df` cannot tell {TMPFS}'s free space")
        } else {
            "no MemAvailable in /proc/meminfo".to_owned()
        });
    };
    if free < need || memory < 2 * need {
        return disk(format!(
            "{TMPFS} has {} free and the memory {}; {jobs} jobs need {} there and {} of memory",
            mib(free),
            mib(memory),
            mib(need),
            mib(2 * need)
        ));
    }
    let dir = Path::new(TMPFS).join(&own);
    match fs::create_dir_all(&dir) {
        Ok(()) => {
            let shown = format!(
                "on {} ({} free, {} needed)",
                dir.display(),
                mib(free),
                mib(need)
            );
            (Some(dir), shown)
        }
        Err(e) => disk(format!("cannot create {}: {e}", dir.display())),
    }
}

fn run_job(
    python: &Path,
    oracle: &Path,
    mm: &Path,
    alternate: Option<&Alternate>,
    scratch: Option<&Path>,
    job: &Job,
    timeout: u64,
) -> Outcome {
    let case_timeout = CASE_TIMEOUT.max(Duration::from_secs(timeout * 15));
    let file = job
        .case
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let spec = match job.first {
        Some(first) => format!("{}, {first} first", job.spec),
        None => job.spec.clone(),
    };
    let fail = |status: &str, reason: String| Outcome {
        file: file.clone(),
        spec: spec.clone(),
        status: status.to_owned(),
        parks: 0,
        reason,
        diffs: BTreeMap::new(),
        unparked_fuel: None,
        unparked_report: None,
    };
    let mut command = Command::new(python);
    command
        .arg(oracle)
        .args(["--engine", "micro-monty", "--timeout", &timeout.to_string()])
        .arg("--durability")
        .arg(&job.spec)
        .arg("--mm")
        .arg(mm);
    if let Some(max_fuel) = job.max_fuel {
        command.args(["--max-fuel", max_fuel]);
    }
    if let Some(dir) = scratch {
        // The oracle's scratch directories (`tempfile.mkdtemp`).
        command.env("TMPDIR", dir);
    }
    if job.first.is_none() && job.spec != COARSE {
        command.args(["--restore-chain", "in-process"]);
    }
    if let (Some(alt), Some(first)) = (alternate, job.first) {
        command
            .arg("--alternate")
            .arg(&alt.module)
            .arg("--wasmtime")
            .arg(&alt.wasmtime)
            .args(["--alternate-first", first]);
    }
    let child = command
        .arg(&job.case)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let child = match child {
        Ok(c) => c,
        Err(e) => return fail("error", format!("cannot start the oracle: {e}")),
    };
    let output = match oracle_output(child, case_timeout) {
        Ok(Some(output)) => output,
        Ok(None) => return fail("timeout", format!("over {} s", case_timeout.as_secs())),
        Err(e) => return fail("error", e),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Some(v) = stdout
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l).ok())
    else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = stderr.lines().last().unwrap_or("").to_owned();
        return fail("error", format!("oracle printed no result: {tail}"));
    };
    Outcome {
        status: v["status"].as_str().unwrap_or("error").to_owned(),
        parks: v["parks"].as_u64().unwrap_or(0),
        unparked_fuel: v["unparked_fuel"].as_u64(),
        unparked_report: v["unparked_report"].as_str().map(str::to_owned),
        reason: v["reason"].as_str().unwrap_or("").to_owned(),
        diffs: v["diffs"].as_object().map_or_else(BTreeMap::new, |d| {
            d.iter()
                .map(|(mode, columns)| {
                    let columns = columns.as_array().map_or_else(Vec::new, |c| {
                        c.iter()
                            .filter_map(|c| c.as_str().map(str::to_owned))
                            .collect()
                    });
                    (mode.clone(), columns)
                })
                .collect()
        }),
        file,
        spec,
    }
}

fn oracle_output(mut child: Child, timeout: Duration) -> Result<Option<Output>, String> {
    fn drain(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<io::Result<Vec<u8>>> {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes)?;
            Ok(bytes)
        })
    }

    // A full pipe would keep the oracle from ever exiting during the wait.
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                // Don't wait for EOF past the deadline if a descendant
                // still has a pipe open.
                return Ok(None);
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(format!("cannot wait for the oracle: {e}")),
        }
    };
    let join = |reader: Option<thread::JoinHandle<io::Result<Vec<u8>>>>| {
        reader.map_or(Ok(Vec::new()), |handle| {
            handle
                .join()
                .map_err(|_| "cannot read the oracle: pipe reader panicked".to_owned())?
                .map_err(|e| format!("cannot read the oracle: {e}"))
        })
    };
    Ok(Some(Output {
        status,
        stdout: join(stdout)?,
        stderr: join(stderr)?,
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests fail on a broken fixture")]

    use super::*;

    #[test]
    fn an_oracle_can_write_more_than_a_pipe_holds_to_both_streams() {
        let child = Command::new(python())
            .args([
                "-c",
                "import sys; sys.stdout.write('a' * 262144); sys.stderr.write('b' * 393216)",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = oracle_output(child, Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, vec![b'a'; 262_144]);
        assert_eq!(output.stderr, vec![b'b'; 393_216]);
    }

    fn results(text: &str, base: bool) -> Results {
        parse_results(text, "RESULTS", base).unwrap()
    }

    #[test]
    fn a_new_or_widened_entry_needs_a_line_that_names_its_columns() {
        // The base still holds a cross-target digest, which the rule
        // replaced: dropping it is no change, and the head may not name it.
        let base = results(
            "a.py\twasm\tfuel,digest\tx\nb.py\tcross\tdigest\tx\nc.py\tcross\trefused\tx\n",
            true,
        );
        assert!(parse_results("b.py\tcross\tdigest\tx\n", "R", false).is_err());
        let head = results(
            "a.py\twasm\tfuel\tx\nb.py\tcross\trefused\tx\nd.py\tparks\tdigest\tx\n",
            false,
        );
        // c.py's entry went (always passes); b.py's is new, d.py's too.
        let w = widened(&base, &head);
        let keys: Vec<(&str, &str, String)> = w
            .iter()
            .map(|((f, m), c)| (f.as_str(), m.as_str(), c.join(",")))
            .collect();
        assert_eq!(
            keys,
            [
                ("b.py", "cross", "refused".to_owned()),
                ("d.py", "parks", "digest".to_owned())
            ]
        );
        let line = |v: &str| ("abc".to_owned(), v.to_owned());
        assert_eq!(entry_verdict(&w, &[]).len(), 2);
        // A line for another mode, or without the column, covers nothing.
        let partly = [
            line("b.py cross refused why"),
            line("d.py snapshot digest why"),
        ];
        assert_eq!(entry_verdict(&w, &partly).len(), 1);
        let both = [
            line("b.py cross refused,fuel why"),
            line("d.py parks digest why"),
        ];
        assert_eq!(entry_verdict(&w, &both), Vec::<String>::new());
        assert_eq!(entry_verdict(&[], &[line("b.py cross")]).len(), 1);
    }

    #[test]
    fn every_fuel_move_must_be_named_with_its_numbers() {
        let counts = |pairs: &[(&str, u64)]| -> BTreeMap<String, u64> {
            pairs.iter().map(|&(c, n)| (c.to_owned(), n)).collect()
        };
        let base = counts(&[("a.py", 100), ("b.py", 200), ("gone.py", 5)]);
        let head = counts(&[("a.py", 101), ("b.py", 200), ("new.py", 7)]);
        let moves = fuel_moves(&base, &head);
        assert_eq!(
            moves,
            [Move {
                case: "a.py".to_owned(),
                base: 100,
                head: 101
            }]
        );
        let line = |v: &str| ("abc".to_owned(), v.to_owned());
        assert_eq!(fuel_verdict(&moves, &[]).len(), 1);
        // The numbers must match, both ways round.
        assert_eq!(fuel_verdict(&moves, &[line("a.py 101 100 why")]).len(), 1);
        assert_eq!(fuel_verdict(&moves, &[line("a.py 100 102 why")]).len(), 1);
        let named = [line("a.py 100 101 a cause")];
        assert_eq!(fuel_verdict(&moves, &named), Vec::<String>::new());
        assert_eq!(fuel_verdict(&[], &[line("a.py 100")]).len(), 1);
    }

    #[test]
    fn a_base_that_could_not_run_a_case_fails() {
        let (a, b, c) = ("a.py".to_owned(), "b.py".to_owned(), "c.py".to_owned());
        let head: BTreeMap<&String, String> = [
            (&a, String::new()),
            (&b, String::new()),
            (&c, String::new()),
        ]
        .into();
        let base: BTreeMap<String, u64> = [(a.clone(), 5)].into();
        let why = [(
            b.clone(),
            Uncounted::Unrun("mm exited with status 2".to_owned()),
        )]
        .into();
        let failed = base_coverage(&base, &head, &why);
        assert_eq!(failed.len(), 1);
        // b.py with the oracle's reason, c.py with no line at all.
        assert!(failed[0].contains("2 of the head's 3"), "{failed:?}");
        assert!(
            failed[0].contains("b.py (mm exited with status 2)"),
            "{failed:?}"
        );
        assert!(failed[0].contains("c.py (no report"), "{failed:?}");
    }

    #[test]
    fn a_case_the_base_ended_another_way_is_no_fuel_move() {
        let (a, b) = ("a.py".to_owned(), "b.py".to_owned());
        // b.py raised on the base and passes on the head: another report.
        let counted: BTreeMap<String, Counted> = [
            (a.clone(), (100, "r1".to_owned())),
            (b.clone(), (40, "raised".to_owned())),
        ]
        .into();
        let reports = [(a.clone(), "r1".to_owned()), (b.clone(), "r2".to_owned())].into();
        let mut why = BTreeMap::new();
        let base = against_head(counted, &reports, &mut why);
        assert_eq!(base, [(a.clone(), 100)].into());
        assert!(matches!(why.get(&b), Some(Uncounted::Failed(_))));
        let head = [(a.clone(), 101), (b.clone(), 90)].into();
        assert_eq!(
            fuel_moves(&base, &head).len(),
            1,
            "a.py moved; b.py is none"
        );
        let hashes: BTreeMap<&String, String> = [(&a, String::new()), (&b, String::new())].into();
        assert_eq!(base_coverage(&base, &hashes, &why), Vec::<String>::new());
    }

    #[test]
    fn a_case_that_failed_on_the_base_is_uncounted_and_passes() {
        let (a, b) = ("a.py".to_owned(), "b.py".to_owned());
        let head: BTreeMap<&String, String> = [(&a, String::new()), (&b, String::new())].into();
        let base: BTreeMap<String, u64> = [(a.clone(), 5)].into();
        let why = [(b.clone(), Uncounted::Failed("timeout: 30 s".to_owned()))].into();
        assert_eq!(base_coverage(&base, &head, &why), Vec::<String>::new());
        let both: BTreeMap<String, u64> = [(a.clone(), 5), (b.clone(), 7)].into();
        assert_eq!(
            base_coverage(&both, &head, &BTreeMap::new()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_sweep_removes_only_the_scratch_of_runs_that_are_gone() {
        let base = std::env::temp_dir().join(format!("sweep-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let make = |name: &str, bytes: usize| {
            let dir = base.join(name);
            fs::create_dir_all(dir.join("tmpabc")).unwrap();
            fs::write(dir.join("tmpabc/session.mmsnap"), vec![0_u8; bytes]).unwrap();
            dir
        };
        let gone = make("mm-durability-41", 3_000);
        let live = make("mm-durability-42", 10);
        let other = make("mm-durability-x", 10);
        let unrelated = make("tmp-41", 10);
        let removed = sweep(&[&base, &base.join("missing")], |pid| pid == 42);
        assert_eq!(removed, vec![(gone.clone(), 3_000)]);
        assert!(!gone.exists());
        assert!(live.exists() && other.exists() && unrelated.exists());
        // Nothing is left to remove the second time.
        assert_eq!(sweep(&[&base], |pid| pid == 42), Vec::new());
        fs::remove_dir_all(&base).unwrap();
    }
}
