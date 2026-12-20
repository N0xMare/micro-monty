//! `cargo xtask step-ir`: the native step bound (docs/spec.md §5.1, clause
//! 2) judged per push by instructions, against each row's floor.
//!
//! The wall-time oracle (`tests/steps.rs`, timed) judges each row's
//! longest step against 50 ms scaled to the machine. On gate orbs a row
//! moved about 1.7 times between builds with the same instructions, as a
//! hot loop landed across a 64-byte line, and its limit's probe moved with
//! layout too [M, the build-profile lane's alignment note]. Instructions
//! do not move with layout or machine, so the release gate judges each
//! row's largest step by callgrind's count, and the timed oracle, which
//! judges the absolute bound, runs in `just pretag` and on demand (`check
//! --release-gate --timed-steps`).
//!
//! For each libc (`glibc` on the host; `musl` and `mimalloc` on
//! `<arch>-unknown-linux-musl`, as the timed oracle runs there):
//! - the `steps` test (`steps_mimalloc` for mimalloc) is built as shipped,
//!   unstripped, and lists its rows (`step_instructions`);
//! - the plan runs every row natively with a fuel total set, parking at
//!   every safepoint that checks the deadline, and picks its targets: its
//!   first step, the first that charged the most fuel, its last, and the
//!   collector's first full mark slice and last mark step, the step that ends its last
//!   collection and its first and last sweep steps, which charge no fuel
//!   (fuel and the collector's state are deterministic for a build). A
//!   row no step of which charged a slice of the interpreter's fuel (256
//!   units) does its work in natives fuel does not price, so it is also
//!   run without a fuel total, where the natives make no estimates, and
//!   its targets there are counted too (the timed oracle runs both modes);
//! - a native run of each bounded row snapshots the session before each
//!   target step;
//! - the count runs each row under callgrind: the row's setup warms the
//!   engine, then each target step runs once, restored from its image,
//!   with collection on only in that step (the n-th target in
//!   `counted_<nn>`, [`TARGETS`]). The row's count is its largest target's.
//!   Counting from images keeps callgrind off the steps before a target (in process, 19 rows took 355 s on 8 CPUs, where 482 took
//!   628 s from images [M]); warmed, a restored step counts as the live
//!   one does, within 2.3% [M] (a cold engine decodes the bundled code the
//!   setup used again). Every libc's rows share one pool, the slowest
//!   plan first: warming runs a row's setup under callgrind, minutes for
//!   the largest.
//!
//! A count is named `<libc>/<row>`, the row by a hash of its setup and
//! program, so inserting a row renames none. Each bounded row is judged
//! against its floor (`xtask/ir-floors/step-ir.txt`, [`crate::floors`]): a
//! rise past [`LIMITS`] fails unless a `Step-IR-Accepted:`
//! line ([`crate::accept`]) covers it, which raises the floor. Floors move
//! only past [`band`], which covers how far one binary's count moves between
//! reads. Open rows are not counted.
//!
//! A floor's key holds the harness's blob ids ([`HARNESS`]) beside the
//! counting method, so a harness change makes every floor stale: its build
//! (which excludes `tests/`) is recounted with the head's harness copied
//! into its tree, and `--write-floors` writes that recount under the head's
//! key ([`floors::Rules::rekeys`]), so the recount runs once.
//!
//! No base is built: the floors are the base's file, the lowest each count
//! has been, so the head against its floor is at least as strict as the
//! head against the base. Nor is a tag: at one (`just pretag`) the gate
//! checks its floors' builds and the head's lines, and `--write-floors`
//! (`just seed-floors`) seeds the floors at the head's counts.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicU32, Ordering},
    },
};

use crate::{
    accept::{self, Failure, Limits},
    floors,
    wasm_ir::{parallel, source_hash, version},
    wasm_wall::{checkout, git},
    workspace_root,
};

/// How far a row's count may rise over its floor: past 1% and past
/// [`SLACK`] both (owner, 2026-12-02).
const LIMITS: Limits = Limits {
    program: 1.01,
    startup: 0,
};
/// The least rise that fails: 10,000 instructions, microseconds against
/// the 50 ms bound, above the few hundred mimalloc's randomized mapping
/// moves a count by [M].
const SLACK: u64 = 10_000;

/// Whether `head` rose past the limits over `other`.
fn past(name: &str, head: u64, other: u64) -> bool {
    LIMITS.past(name, head, other) && head > other.saturating_add(SLACK)
}

/// The line that accepts a rise past [`LIMITS`].
const ACCEPTED: &str = "Step-IR-Accepted:";
/// How many reads `--write-floors` takes the lowest of for each mimalloc
/// count it writes (`--reads`). Across three reads 41 of 475 counts moved,
/// a read 378 Ir high about 38% of the time on those [M]; eight reads all
/// land high on such a count about 0.04% of the time [E].
const READS: usize = 8;
/// What a count is, in each floor's key: change it when that changes.
const COUNTING: &str = "largest target step's callgrind Ir (first, most fuel, last, collector's \
                        first full mark slice, last mark, last collection's end, first and last sweep; \
                        rows under 256 units a step also without fuel), restored from its \
                        image on a warmed engine, fixed scratch path, empty environment, steps \
                        test as shipped, 3";
/// The libtest arguments that run `step_instructions` alone: by substring,
/// as `steps_mimalloc` holds it as `rows::step_instructions`. Each run is
/// checked with [`ran_alone`].
const LIBTEST: [&str; 4] = [
    "step_instructions",
    "--ignored",
    "--nocapture",
    "--test-threads=1",
];
/// The step harness. Its blob ids are in every count's key: one more row
/// in `SITES` moved unrelated counts by half a million instructions [M],
/// so a count of one harness is no floor for another. A stale floor's
/// build is recounted with the head's harness in its tree.
const HARNESS: [&str; 2] = [
    "crates/micro-monty/tests/steps.rs",
    "crates/micro-monty/tests/steps_mimalloc.rs",
];
/// The functions a row's target steps run in, the n-th in the n-th
/// (`COUNTED` in `tests/steps.rs`): the targets with a fuel total, then
/// those without.
const TARGETS: [&str; 16] = [
    "counted_00",
    "counted_01",
    "counted_02",
    "counted_03",
    "counted_04",
    "counted_05",
    "counted_06",
    "counted_07",
    "counted_08",
    "counted_09",
    "counted_10",
    "counted_11",
    "counted_12",
    "counted_13",
    "counted_14",
    "counted_15",
];

/// A row as the test lists it.
#[derive(Clone)]
struct Row {
    index: String,
    hash: String,
    bounded: bool,
    shown: String,
}

/// A count's band ([`floors::Rules::band`]): one glibc or musl binary
/// repeats a count within 2 instructions [M], so its floor moves only past
/// 0.001% of it. mimalloc's randomized mapping hint moves a count by up to
/// 392 instructions between reads [M], and a floor written as the lowest of
/// several reads is judged on one, so a mimalloc floor also moves only past
/// 500 instructions.
fn band(name: &str, f: u64) -> u64 {
    let exact = f / 100_000;
    if name.starts_with("mimalloc/") {
        exact.max(500)
    } else {
        exact
    }
}

/// The environment every run on `libc` gets. mimalloc purges freed memory
/// on a 10 ms clock, so under callgrind what a step purges followed wall
/// time: one row's step counted 41,088 or 149,340 Ir in two runs [M].
/// Never purging makes it repeat; mimalloc's randomized mapping hint
/// (`getrandom`, in every non-debug build) still moves a count by a few
/// hundred instructions, which [`SLACK`] absorbs.
fn pinned(libc: &str) -> &'static [(&'static str, &'static str)] {
    if libc == "mimalloc" {
        &[("MIMALLOC_PURGE_DELAY", "-1")]
    } else {
        &[]
    }
}

/// A libc the steps run on: its name, target and test.
struct Libc {
    name: &'static str,
    target: String,
    test: &'static str,
}

fn check_seed(tag: bool, write: bool, only: Option<&str>) -> Result<(), String> {
    if tag && write && only.is_some() {
        return Err(
            "step-ir: --write-floors with the base at a tag seeds the whole floor file, so it \
             counts every libc: drop --libc"
                .to_owned(),
        );
    }
    Ok(())
}

#[allow(
    clippy::too_many_lines,
    reason = "libcs, counts, floors and the verdict in order"
)]
pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let mut base_rev = "origin/main".to_owned();
    let (mut write, mut only, mut reads, mut listing) = (false, None, READS, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--write-floors" => write = true,
            "--base" => base_rev = args.next().cloned().ok_or("--base needs a revision")?,
            "--libc" => only = Some(args.next().cloned().ok_or("--libc needs a name")?),
            "--rows" => listing = Some(args.next().cloned().ok_or("--rows needs a listing")?),
            "--reads" => {
                reads = args
                    .next()
                    .and_then(|n| n.parse().ok())
                    .filter(|&n| n > 0)
                    .ok_or("--reads needs a count of at least 1")?;
            }
            other => return Err(format!("step-ir: unknown option `{other}`")),
        }
    }
    if !cfg!(target_os = "linux") {
        return Err("step-ir needs valgrind, which runs on Linux only".to_owned());
    }
    let valgrind = crate::wasm::tool("VALGRIND", "valgrind")
        .ok_or("step-ir needs valgrind ($VALGRIND, PATH); run .agents/setup")?;
    let root = workspace_root();
    let host = crate::host_target()?;
    let musl = host.replace("-linux-gnu", "-linux-musl");
    let libcs: Vec<Libc> = [
        Libc {
            name: "glibc",
            target: host.clone(),
            test: "steps",
        },
        Libc {
            name: "musl",
            target: musl.clone(),
            test: "steps",
        },
        Libc {
            name: "mimalloc",
            target: musl,
            test: "steps_mimalloc",
        },
    ]
    .into_iter()
    .filter(|l| {
        only.as_deref()
            .is_none_or(|o| o.split(',').any(|n| n == l.name))
    })
    .collect();
    if libcs.is_empty() {
        return Err("step-ir: --libc takes glibc, musl or mimalloc".to_owned());
    }
    let harness = HARNESS
        .iter()
        .map(|f| git(&root, &["hash-object", "--", f]))
        .collect::<Result<Vec<_>, _>>()?
        .join(" ");
    let method = format!("{COUNTING}; harness {harness}; {}", version(&valgrind));
    let host = floors::host(&valgrind);
    if let Some(listing) = listing {
        return rows_have_floors(&root, &method, &host, Path::new(&listing));
    }
    let base = git(&root, &["merge-base", &base_rev, "HEAD"])?;
    let tag = git(
        &root,
        &[
            "describe",
            "--exact-match",
            "--tags",
            "--match",
            "v*",
            &base,
        ],
    )
    .is_ok();
    check_seed(tag, write, only.as_deref())?;
    println!("step-ir: base = {base_rev} ({})", &base[..10]);
    let mut binaries = Vec::new();
    for libc in &libcs {
        let dir = root.join("target/step-ir").join(&libc.target);
        binaries.push((libc.name, build(&root, &dir, libc)?));
    }
    let measured = measure(&valgrind, &binaries, &|_| true);
    let _ = fs::remove_dir_all(scratch_root());
    let (mut head, rows) = measured?;
    let keys: BTreeMap<String, String> = rows
        .iter()
        .map(|(name, row)| {
            let libc = name.split('/').next().unwrap_or_default();
            (name.clone(), key(&method, &host, libc, &row.hash))
        })
        .collect();
    if write {
        // A mimalloc count the file may take the head's read for (a new
        // count, one under another key, one below its floor past the band,
        // or a rise an accept line may take) is the lowest of `reads` reads: mimalloc's randomized
        // mapping hint puts some counts a few hundred instructions high on
        // some reads, and a new count's line must be at or below the next
        // gate's read (docs/gates.md, "step-ir").
        let floors = floors::at(&root, &base, "step-ir")?;
        let rewritten: BTreeSet<String> = head
            .iter()
            .filter(|&(name, &h)| {
                name.starts_with("mimalloc/")
                    && floors.get(name).is_none_or(|f| {
                        f.key != keys[name]
                            || h.saturating_add(band(name, f.count)) < f.count
                            || past(name, h, f.count)
                    })
            })
            .map(|(name, _)| name.clone())
            .collect();
        let mimalloc: Vec<_> = binaries
            .iter()
            .filter(|(libc, _)| *libc == "mimalloc")
            .cloned()
            .collect();
        if !rewritten.is_empty() && !mimalloc.is_empty() && reads > 1 {
            println!(
                "step-ir: {} more reads of the {} mimalloc counts it writes",
                reads - 1,
                rewritten.len()
            );
            for _ in 1..reads {
                let measured = measure(&valgrind, &mimalloc, &|name| rewritten.contains(name));
                let _ = fs::remove_dir_all(scratch_root());
                for (name, c) in measured?.0 {
                    head.entry(name).and_modify(|h| *h = (*h).min(c));
                }
            }
        }
    }
    // Stale floors: their builds are counted again, on the names they hold.
    let stale = floors::stale(&root, "step-ir", &base, tag, write, &keys)?;
    let mut recounts = Vec::new();
    for (sha, names) in &stale {
        let tree = crate::shipped::refs_dir("step-ir").join("floor-src");
        checkout(&root, &tree, sha)?;
        for f in HARNESS {
            fs::copy(root.join(f), tree.join(f))
                .map_err(|e| format!("step-ir: the head's {f} into {}: {e}", tree.display()))?;
        }
        let mut binaries = Vec::new();
        for libc in libcs
            .iter()
            .filter(|l| names.iter().any(|n| n.starts_with(&format!("{}/", l.name))))
        {
            let dir = crate::shipped::refs_dir("step-ir").join(format!("floor-{}", libc.target));
            binaries.push((libc.name, build(&tree, &dir, libc)?));
        }
        // Only the names the build's floors hold: a row added since may
        // need what that build's engine does not have.
        let measured = measure(&valgrind, &binaries, &|name| {
            names.iter().any(|n| n == name)
        });
        let _ = fs::remove_dir_all(scratch_root());
        recounts.push(measured?.0);
    }
    let recounted = floors::recounted(&stale, &recounts);
    let head_build = floors::build_id(&root, None)?;
    let accepts = accept::for_change(&root, ACCEPTED, &base, "MM_STEP_IR_ACCEPT")?;
    let accepted = |name: &str, ratio: f64| {
        accepts
            .iter()
            .any(|a| a.names(None, name) && ratio <= a.ceiling())
    };
    let (against, errors) = floors::judge(
        &root,
        "step-ir",
        &floors::Sides {
            base: &base,
            tag,
            head: &head,
            base_counts: &floors::Counts::new(),
            keys: &keys,
            head_build: &head_build,
            recounted: &recounted,
        },
        &floors::Rules {
            accepted: &accepted,
            past: &past,
            swept: &|_| false,
            rekeys: true,
            band,
        },
        write,
    )?;
    let mut failures = Vec::new();
    println!("\n| row | libc | floor (M Ir) | head (M Ir) | head / floor |");
    println!("|---|---|---:|---:|---:|");
    for (name, &h) in &head {
        let row = &rows[name];
        let libc = name.split('/').next().unwrap_or_default();
        let floor = against.get(name).copied();
        #[allow(clippy::cast_precision_loss, reason = "ratios and millions, printed")]
        let (f, ratio) = (
            floor.map_or_else(|| "—".to_owned(), |f| format!("{:.3}", f as f64 / 1e6)),
            floor.map(|f| h as f64 / f.max(1) as f64),
        );
        #[allow(clippy::cast_precision_loss, reason = "millions, printed")]
        let hm = h as f64 / 1e6;
        let shown = ratio.map_or_else(|| "—".to_owned(), |r| format!("{r:.4}"));
        println!(
            "| #{} {} | {libc} | {f} | {hm:.3} | {shown} |",
            row.index, row.shown
        );
        if let (Some(f), Some(ratio)) = (floor, ratio)
            && past(name, h, f)
        {
            failures.push(Failure {
                guest: None,
                name: name.clone(),
                ratio,
                text: format!("#{} {name} {ratio:.4} against its floor", row.index),
            });
        }
    }
    println!(
        "(limit: +{:.1}% and +{SLACK} instructions over a floor)",
        (LIMITS.program - 1.0) * 100.0
    );
    floors::verdict(
        accept::verdict(
            "step-ir",
            ACCEPTED,
            "MM_STEP_IR_ACCEPT",
            &failures,
            &accepts,
        ),
        &errors,
    )
}

/// A count's floor key: of the counting `method` (with the harness), the
/// libc with the environment [`pinned`] for it and the row's hash; then,
/// after a `-`, of the `host` ([`floors::host`]), so a line from another
/// host is told from one of another method ([`rows_have_floors`]).
fn key(method: &str, host: &str, libc: &str, hash: &str) -> String {
    let mut counting = format!("{method}; {libc}");
    for (k, v) in pinned(libc) {
        counting.extend([" ", k, "=", v]);
    }
    format!(
        "{}-{}",
        floors::key(&counting, hash),
        &source_hash(host.as_bytes())[..8]
    )
}

/// The dev tier's check (`step-ir-rows`, no callgrind): every bounded row
/// of the head's `listing` (`step_instructions` with `MM_STEP_LIST`) has
/// a line under its key in the working tree's floor file, on each libc.
/// The release gate's step-ir fails a row without one ("a new count"),
/// so a lane that adds or edits a row writes its floors in the same
/// change. The listing is read once and removed, so a run that did not
/// write one fails here rather than passing on a stale file.
fn rows_have_floors(root: &Path, method: &str, host: &str, listing: &Path) -> Result<(), String> {
    let text = fs::read_to_string(listing).map_err(|e| {
        format!(
            "step-ir: no row listing at {} ({e}): did `step_instructions` run?",
            listing.display()
        )
    })?;
    let _ = fs::remove_file(listing);
    let open_on_mimalloc: BTreeSet<&str> = tagged(&text, "step-ir-mimalloc-open\t")
        .into_iter()
        .filter_map(|f| f.first().copied())
        .collect();
    let bounded: Vec<(&str, &str)> = tagged(&text, "step-ir\t")
        .into_iter()
        .filter_map(|f| match f[..] {
            [index, hash, "bounded", _] => Some((index, hash)),
            _ => None,
        })
        .collect();
    if bounded.is_empty() {
        return Err(format!(
            "step-ir: {} lists no bounded row",
            listing.display()
        ));
    }
    let floors = floors::here(root, "step-ir")?;
    // A key's method part, without the host after its last `-` ([`key`]).
    let method_of = |k: &str| k.rsplit_once('-').map_or(k, |(m, _)| m).to_owned();
    let (mut missing, mut hosts) = (Vec::new(), 0);
    for libc in ["glibc", "musl", "mimalloc"] {
        for &(index, hash) in &bounded {
            if libc == "mimalloc" && open_on_mimalloc.contains(hash) {
                continue;
            }
            let name = format!("{libc}/{hash}");
            let want = key(method, host, libc, hash);
            match floors.get(&name) {
                Some(f) if f.key == want => {}
                // Another host's line: the release gate recounts it there
                // (a stale floor), so it is no missing line (GT-17).
                Some(f) if method_of(&f.key) == method_of(&want) => hosts += 1,
                Some(_) => missing.push(format!(
                    "#{index} {name}: its line has another key (another counting \
                     method, harness or valgrind)"
                )),
                None => missing.push(format!("#{index} {name}: no line")),
            }
        }
    }
    let rows = bounded.len();
    if hosts > 0 {
        println!(
            "step-ir: note: {hosts} lines were written on another host (glibc or CPU \
             class); they pass if that is the release gate's step-ir host, where floors \
             are written"
        );
    }
    if missing.is_empty() {
        println!("step-ir: every bounded row ({rows}) has a floor line on each libc");
        return Ok(());
    }
    Err(format!(
        "step-ir: {} of the head's counts have no floor line under their key in \
         xtask/ir-floors/step-ir.txt, so the release gate's step-ir would fail on \
         \"a new count\":\n  {}\nwrite them with `cargo xtask step-ir --write-floors` \
         and commit the file with the change",
        missing.len(),
        missing.join("\n  ")
    ))
}

/// Builds `libc`'s steps test of the tree at `tree` as shipped, with its
/// symbols (callgrind finds the target functions by name) into `dir`.
/// Stripping takes symbols only: the code is the shipped code.
fn build(tree: &Path, dir: &Path, libc: &Libc) -> Result<PathBuf, String> {
    let output = crate::shipped::tree_cargo(tree)
        .env("RUSTC_BOOTSTRAP", "1")
        .env("RUSTFLAGS", crate::shipped::SHIPPED_RUSTFLAGS)
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env("CARGO_TARGET_DIR", dir)
        .args([
            "test",
            "--release",
            "--locked",
            "-Zbuild-std=std,panic_abort,test",
            "-Zpanic-abort-tests",
            "--target",
            &libc.target,
            "--package",
            "micro-monty",
            "--features=mod-unicodedata,mod-ast",
            "--test",
            libc.test,
            "--config",
            "profile.release.strip=false",
            "--config",
            "profile.release.package.micro-monty.strip=false",
            "--no-run",
            "--message-format=json",
        ])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "step-ir: building {} {} failed",
            libc.name, libc.test
        ));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|m| m["reason"] == "compiler-artifact" && m["target"]["name"] == libc.test)
        .and_then(|m| m["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| format!("step-ir: cargo built no {} test", libc.test))
}

/// Runs the `step_instructions` test of `binary` with `env`.
fn test(binary: &Path, env: &[(&str, &str)]) -> Result<String, String> {
    let mut command = Command::new(binary);
    command
        .args(LIBTEST)
        .env_remove("MM_STEP_ROWS")
        .env_remove("MM_STEP_COUNT")
        .env_remove("MM_STEP_IMAGES")
        .stdin(Stdio::null());
    command.envs(env.iter().copied());
    let output = command
        .output()
        .map_err(|e| format!("cannot run {}: {e}", binary.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        return Err(format!(
            "{} failed: {}{}",
            binary.display(),
            stdout,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    ran_alone(&stdout).map_err(|e| format!("{}: {e}", binary.display()))?;
    Ok(stdout)
}

/// Whether libtest's report in `out` says it ran `step_instructions` and
/// nothing else, and it passed. libtest exits 0 for a test it ignored or
/// filtered out, and [`LIBTEST`]'s filter is a substring, which another
/// test's name could hold.
fn ran_alone(out: &str) -> Result<(), String> {
    let named = out.lines().any(|l| {
        l.strip_prefix("test ")
            .and_then(|l| l.split_once(" ... "))
            .is_some_and(|(name, _)| {
                name == "step_instructions" || name == "rows::step_instructions"
            })
    });
    let alone = out
        .lines()
        .any(|l| l.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored;"));
    if named && alone {
        Ok(())
    } else {
        Err(format!(
            "libtest did not run step_instructions alone: {out}"
        ))
    }
}

/// The fields of each line of `out` that holds `tag` (libtest may print
/// `test ... ` before the first one).
fn tagged<'a>(out: &'a str, tag: &str) -> Vec<Vec<&'a str>> {
    out.lines()
        .filter_map(|l| {
            l.find(tag)
                .map(|at| l[at + tag.len()..].split('\t').collect())
        })
        .collect()
}

/// Every bounded row's count on each libc's binary that `wanted` names,
/// and every row, both named `<libc>/<row>`. Every row of every libc is one job in one pool,
/// the slowest first by its plan's wall time, so a row whose setup takes
/// minutes under callgrind runs beside the others rather than after them.
fn measure(
    valgrind: &Path,
    binaries: &[(&str, PathBuf)],
    wanted: &dyn Fn(&str) -> bool,
) -> Result<(floors::Counts, BTreeMap<String, Row>), String> {
    let mut listed = BTreeMap::new();
    // Stage one copy of each binary inside `scratch_root()` before spawning
    // parallel workers so per-row `fs::hard_link` stays on the same filesystem
    // even when `/tmp` is a separate mount (e.g. tmpfs or overlayfs), avoiding
    // both redundant multi-GB copies and the Linux multithreaded `ETXTBSY`
    // race when `fs::copy` overlaps another thread's `Command::spawn`.
    let root_scratch = scratch_root();
    fs::create_dir_all(&root_scratch).map_err(|e| format!("{}: {e}", root_scratch.display()))?;
    let mut staged: Vec<PathBuf> = Vec::with_capacity(binaries.len());
    // (libc, staged_idx, row): every bounded row.
    let mut jobs: Vec<(&str, usize, Row)> = Vec::new();
    for (libc, binary) in binaries {
        let local_bin = root_scratch.join(format!("bin-{libc}"));
        let _ = fs::remove_file(&local_bin);
        fs::hard_link(binary, &local_bin)
            .or_else(|_| fs::copy(binary, &local_bin).map(|_| ()))
            .map_err(|e| {
                format!(
                    "cannot stage {} at {}: {e}",
                    binary.display(),
                    local_bin.display()
                )
            })?;
        let bin_idx = staged.len();
        staged.push(local_bin);
        let rows: Vec<Row> = tagged(&test(&staged[bin_idx], pinned(libc))?, "step-ir\t")
            .into_iter()
            .filter_map(|f| match f[..] {
                [index, hash, kind, shown] => Some(Row {
                    index: index.to_owned(),
                    hash: hash.to_owned(),
                    bounded: kind == "bounded",
                    shown: shown.to_owned(),
                }),
                _ => None,
            })
            .collect();
        if !rows.iter().any(|r| r.bounded) {
            return Err(format!(
                "step-ir: {} lists no bounded row ({libc})",
                binary.display()
            ));
        }
        jobs.extend(
            rows.iter()
                .filter(|r| r.bounded && wanted(&format!("{libc}/{}", r.hash)))
                .map(|r| (*libc, bin_idx, r.clone())),
        );
        listed.extend(rows.into_iter().map(|r| (format!("{libc}/{}", r.hash), r)));
    }
    // The plan, natively, a row a process: its targets and its wall time.
    let plans = parallel(jobs.len(), |i| {
        let (libc, bin_idx, row) = &jobs[i];
        let start = std::time::Instant::now();
        let out = test(
            &staged[*bin_idx],
            &[pinned(libc), &[("MM_STEP_ROWS", &row.index)]].concat(),
        )?;
        let picked = tagged(&out, "step-ir-plan\t")
            .into_iter()
            .find_map(|f| match f[..] {
                // `step:fuel,step:fuel`, then `/step,step` without fuel.
                [_, _, picked] => Some(
                    picked
                        .split('/')
                        .map(|p| {
                            p.split(',')
                                .filter_map(|t| t.split(':').next())
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .collect::<Vec<_>>()
                        .join("/"),
                ),
                _ => None,
            })
            .ok_or_else(|| format!("row #{}: no plan: {out}", row.index))?;
        Ok::<_, String>((picked, start.elapsed()))
    });
    let mut order = Vec::new();
    for (i, plan) in plans.into_iter().enumerate() {
        let (targets, took) = plan?;
        order.push((took, i, format!("{}:{targets}", jobs[i].2.index)));
    }
    order.sort_by_key(|o| std::cmp::Reverse(o.0));
    let results = parallel(order.len(), |k| {
        let (_, i, spec) = &order[k];
        count(valgrind, jobs[*i].0, &staged[jobs[*i].1], spec)
    });
    let mut counts = floors::Counts::new();
    for ((_, i, _), result) in order.iter().zip(results) {
        let (libc, _, row) = &jobs[*i];
        counts.insert(
            format!("{libc}/{}", row.hash),
            result.map_err(|e| format!("{libc} row #{}: {e}", row.index))?,
        );
    }
    Ok((counts, listed))
}

/// The largest target step's instructions of the row `spec` names
/// (`index:step,step`): its images, natively, then each target restored
/// from its image under callgrind.
fn count(valgrind: &Path, libc: &str, binary: &Path, spec: &str) -> Result<u64, String> {
    let dir = scratch_dir()?;
    let result = images_then_count(valgrind, pinned(libc), binary, spec, &dir);
    let _ = fs::remove_dir_all(&dir);
    result
}

fn images_then_count(
    valgrind: &Path,
    pinned: &[(&str, &str)],
    binary: &Path,
    spec: &str,
    dir: &Path,
) -> Result<u64, String> {
    let local = dir.join("steps");
    fs::hard_link(binary, &local)
        .or_else(|_| fs::copy(binary, &local).map(|_| ()))
        .map_err(|e| {
            format!(
                "cannot place {} at {}: {e}",
                binary.display(),
                local.display()
            )
        })?;
    let images = dir
        .to_str()
        .ok_or("a temporary directory that is not UTF-8")?;
    let out = test(
        &local,
        &[
            pinned,
            &[("MM_STEP_ROWS", spec), ("MM_STEP_IMAGES", images)],
        ]
        .concat(),
    )?;
    if !out.contains("step-ir-images") {
        return Err(format!("no images: {out}"));
    }
    let dumps = dir.join("cg");
    fs::create_dir_all(&dumps).map_err(|e| format!("{}: {e}", dumps.display()))?;
    let output = Command::new(valgrind)
        .args([
            "--tool=callgrind",
            "--trace-children=yes",
            "--collect-atstart=no",
        ])
        .args(TARGETS.map(|f| format!("--toggle-collect=*{f}*")))
        .arg(format!("--callgrind-out-file={}/%p.out", dumps.display()))
        .arg(&local)
        .args(LIBTEST)
        .current_dir(dir)
        .env_clear()
        .envs(pinned.iter().copied())
        .env("MM_STEP_ROWS", spec)
        .env("MM_STEP_COUNT", images)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", valgrind.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stdout.contains("step-ir-counted") {
        return Err(format!(
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    ran_alone(&stdout)?;
    // libtest runs the test in a child: its dump is the largest.
    let dump = fs::read_dir(&dumps)
        .map_err(|e| format!("{}: {e}", dumps.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .max_by_key(|p| fs::metadata(p).map_or(0, |m| m.len()))
        .and_then(|p| fs::read_to_string(p).ok())
        .ok_or("no callgrind dump")?;
    largest(&dump, spec)
}

/// The largest target step's count in `dump`, of the row `spec`
/// (`index:step,step`, then `/step,step` without fuel) names. `count_from_images` runs the n-th target in
/// [`TARGETS`]' n-th function: each of the first n must have counted
/// instructions, and no other, or the dump did not measure the planned
/// steps (a renamed or merged symbol, a toggle that never fired) and the
/// row would read as a drop to zero.
fn largest(dump: &str, spec: &str) -> Result<u64, String> {
    let n = spec.split_once(':').map_or(0, |(_, t)| {
        t.split([',', '/']).filter(|t| !t.is_empty()).count()
    });
    if !(1..=TARGETS.len()).contains(&n) {
        return Err(format!(
            "`{spec}` names {n} target steps, not 1 to {}",
            TARGETS.len()
        ));
    }
    let want = &TARGETS[..n];
    let counts = inclusive(dump);
    let measured = want.iter().all(|t| counts.get(t).is_some_and(|&c| c > 0))
        && counts.keys().all(|t| want.contains(t));
    if !measured {
        return Err(format!(
            "the callgrind dump of `{spec}` counted {counts:?}; it must count {want:?} and \
             nothing else"
        ));
    }
    counts
        .into_values()
        .max()
        .ok_or_else(|| format!("the callgrind dump of `{spec}` counted nothing"))
}

/// A new directory `/tmp/mm-step-ir-XXXXXXXX/NNNNN`, as long for every
/// count: the run's 8 hex digits and a 5-digit sequence number. A count
/// moves with the length of the paths its process holds on the heap (the
/// images' directory and the binary's, which libtest keeps): the same
/// images counted 803,534, 803,784 or 855,177 instructions from
/// directories of different lengths [M]. So the binary is linked into it,
/// the count runs there with an empty environment, and a count is the
/// same in every run.
fn scratch_dir() -> Result<PathBuf, String> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed) % 100_000;
    let dir = scratch_root().join(format!("{n:05}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// This run's `/tmp/mm-step-ir-XXXXXXXX`, removed when the counts are in.
fn scratch_root() -> PathBuf {
    static RUN: OnceLock<String> = OnceLock::new();
    let run = RUN.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let seed = format!("{}-{nanos}", std::process::id());
        source_hash(seed.as_bytes())[..8].to_owned()
    });
    PathBuf::from(format!("/tmp/mm-step-ir-{run}"))
}

/// Each target function's inclusive instructions in a callgrind dump: its
/// own cost lines and the calls it makes. `fn=(id) name` names `id` the
/// first time; later `fn=(id)` refers to it.
fn inclusive(dump: &str) -> BTreeMap<&'static str, u64> {
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut resolve = |spec: &str| -> String {
        let spec = spec.trim();
        match spec.strip_prefix('(').and_then(|s| s.split_once(')')) {
            Some((id, name)) if name.trim().is_empty() => {
                names.get(id).cloned().unwrap_or_default()
            }
            Some((id, name)) => {
                names.insert(id.to_owned(), name.trim().to_owned());
                name.trim().to_owned()
            }
            None => spec.to_owned(),
        }
    };
    let mut out = BTreeMap::new();
    let mut current: Option<&'static str> = None;
    for line in dump.lines() {
        if let Some(spec) = line.strip_prefix("fn=") {
            let name = resolve(spec);
            current = TARGETS
                .into_iter()
                .find(|t| name.ends_with(&format!("::{t}")));
        } else if let Some(spec) = line.strip_prefix("cfn=") {
            resolve(spec);
        } else if let Some(target) = current
            && line.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '*'))
        {
            let cost: u64 = line
                .split_whitespace()
                .nth(1)
                .and_then(|c| c.parse().ok())
                .unwrap_or(0);
            *out.entry(target).or_default() += cost;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_seeding_requires_every_libc() {
        let only = Some("glibc");
        assert!(check_seed(true, true, only).is_err());
        assert!(check_seed(true, true, None).is_ok());
        assert!(check_seed(true, false, only).is_ok());
        assert!(check_seed(false, true, only).is_ok());
    }

    #[test]
    fn a_target_s_count_is_its_own_lines_and_its_calls() {
        let dump = "fn=(1) steps::step_instructions\n0 5\ncfn=(2) steps::counted_00\ncalls=1 0\n0 100\n\
                    fn=(2)\n0 3\ncfn=(3) steps::plain_step\ncalls=1 0\n+2 97\n\
                    fn=(4) steps::counted_01\n0 1\ncfn=(3)\ncalls=1 0\n0 40\nfn=(3)\n0 137\n\
                    fn=(5) steps::counted_02\n0 7\n";
        let got = inclusive(dump);
        assert_eq!(got.get("counted_00"), Some(&100));
        assert_eq!(got.get("counted_01"), Some(&41));
        assert_eq!(got.get("counted_02"), Some(&7));
        assert_eq!(got.get("counted_03"), None);
        assert_eq!(largest(dump, "7:0,4,9"), Ok(100));
        assert_eq!(largest(dump, "7:0,9/0"), Ok(100));
        // A target the plan named but the dump never counted, or one it
        // did not name, is no measurement; neither is an empty dump.
        assert!(largest(dump, "7:0,4,9,12").is_err());
        assert!(largest(dump, "7:0,9").is_err());
        assert!(largest("", "7:0").is_err());
        assert!(largest(dump, "7:1,2,3,4,5,6,7,8/1,2,3,4,5,6,7,8,9").is_err());
    }
}
