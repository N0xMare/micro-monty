//! `cargo xtask size`'s gate: each shipped build against the base's and
//! the release's, all three got on this host (docs/spec.md §6).
//!
//! The base is the merge base of `HEAD` and `--base REV` (default
//! `origin/main`); the release is the latest `v*` tag the base descends
//! from. Each is checked out in a worktree outside the checkout. A
//! revision whose xtask has `size --head` ([`crate::SIZE_HEAD`]) builds
//! itself there with its own recipe, so a change to the recipe (the
//! `wasm-opt` flags, `RUSTFLAGS`, cargo arguments) is charged like any
//! other rise; an older one (v0.0.1) is got with the head's recipe
//! ([`crate::shipped_sizes`]). A commit's sizes are cached in
//! `target/size/cache/`, keyed by the recipe that built them
//! ([`recipe_key`]: the toolchain, `wasm-opt` and the xtask code that
//! picks the flags), so a revision is got once per machine and recipe. A clean committed head caches its
//! own sizes, so after it lands it is the next change's base for free.
//! Sizes are also cached under a hash of the build's inputs ([`inputs`]),
//! so a base that changed nothing a shipped build reads (docs, tests,
//! conformance results) reuses the sizes of one that had them; the
//! recipe is in the key, not in the inputs.
//!
//! - Any growth past the base, one byte or more, needs a git trailer
//!   `Size: <artifact> <±bytes> <why>` naming the artifact in a commit
//!   since the base: it says why, and the measured net change is what is
//!   judged, so the trailers' bytes need not add up to it. A trailer whose
//!   bytes are not a rise (`-100`, `+0`) explains a shrink and covers no
//!   growth. A commit that a later one reverts counts for nothing.
//!   Growth in a tree with uncommitted changes, untracked build inputs
//!   included, always fails: no commit message can explain it.
//! - Growth past the release needs a budget: the last line
//!   `<tag> <artifact> <±bytes> <why>` for that release and artifact in
//!   [`BUDGET`] as the base holds it, 0 without one. The owner raises it by
//!   appending a line.
//! - The head must have every artifact the base and the release have, and
//!   a checkout without a `v*` tag fails, naming the fetch. An artifact
//!   the base or the release does not have is new there, and its whole size
//!   is its growth past it: the commit that adds it needs a `Size:` trailer,
//!   and the release cycle a budget line as large as it, which the owner
//!   adds before it lands.
//!
//! The reference trees and their builds live outside the checkout
//! ([`crate::shipped::refs_dir`]), so none reads its `.cargo/`. A shrink
//! needs nothing. `xtask/size-ceilings.txt`, the ceilings until
//! 2026-11-13, is history.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    wasm_wall::{checkout, git},
    workspace_root,
};

/// Each release cycle's budgets: `<tag> <artifact> <bytes> <why>` lines,
/// appended, never edited; the last line for a tag and artifact holds.
const BUDGET: &str = "xtask/size-budget.txt";

/// What a cached size means: change it when the recipe changes.
const RECIPE: &str = "shipped sizes 1";

pub(crate) type Sizes = BTreeMap<String, u64>;

/// Builds a tree's shipped artifacts into a target directory and returns
/// their sizes ([`crate::shipped_sizes`]).
type Build<'a> = &'a dyn Fn(&Path, &Path) -> Result<Vec<(&'static str, u64)>, String>;

/// Checks the head's sizes `measured` against the base's and the
/// release's, building them with `build` when they are not cached. With
/// no `measured`, only gets the base's and the release's into the cache
/// (`check` does that beside the head's build).
pub(crate) fn gate(
    measured: Option<&Sizes>,
    base_rev: &str,
    build: Build<'_>,
) -> Result<(), String> {
    let root = workspace_root();
    // The cache stays in this checkout's target/; the reference trees and
    // their builds are outside it ([`crate::shipped::refs_dir`]).
    let cache = root.join("target/size/cache");
    let refs = crate::shipped::refs_dir("size");
    let key = recipe_key(&root, &root)?;
    let committed = uncommitted(&root)?.is_empty();
    let base = git(&root, &["merge-base", base_rev, "HEAD"])
        .map_err(|e| format!("size: no merge base with {base_rev} to measure against: {e}"))?;
    let tag = git(
        &root,
        &["describe", "--tags", "--abbrev=0", "--match", "v*", &base],
    )
    .map_err(|_| no_tag(&root, &base))?;
    let revisions = vec![
        ("base", base.clone(), base.clone()),
        (
            "release",
            tag.clone(),
            git(&root, &["rev-parse", &format!("{tag}^{{commit}}")])?,
        ),
    ];
    let mut sized = Vec::new();
    for (label, name, sha) in revisions {
        let tree = refs.join(format!("{label}-src"));
        let own = builds_itself(&root, &sha);
        // Checked out either way: a tree built with the head's recipe still
        // keeps its own toolchain, which is in the key.
        checkout(&root, &tree, &sha)?;
        let key = if own {
            println!("size: the {label}, {name}, with its own recipe");
            recipe_key(&tree, &tree)?
        } else {
            println!(
                "size: the {label}, {name}, with the head's recipe and its own toolchain (its \
                 xtask has no `size --head`)"
            );
            recipe_key(&root, &tree)?
        };
        let same = inputs(&root, &sha)?;
        let cached = load(&cache, &sha, &key)
            .or_else(|| load(&cache, &same, &key))
            .or_else(|| read_cache(&crate::tag_reference::file(&root, &sha, "size.tsv")?, &key));
        let got = if let Some(cached) = cached {
            save(&cache, &sha, &key, &cached)?;
            cached
        } else {
            println!("size: building the {label}, {name} (cached afterwards)");
            let got: Sizes = if own {
                let file = size_head(&tree)?;
                if let Ok(artifacts) = paths(&file)
                    && let Err(e) = crate::v8_ir::store_guests(&root, Some(&sha), &key, artifacts)
                {
                    println!("size: could not keep reference guests; v8-ir will rebuild: {e}");
                }
                read(&file)?
            } else {
                build(&tree, &refs.join(label))?
                    .into_iter()
                    .map(|(a, b)| (a.to_owned(), b))
                    .collect()
            };
            save(&cache, &sha, &key, &got)?;
            save(&cache, &same, &key, &got)?;
            got
        };
        sized.push(got);
    }
    let Some(measured) = measured else {
        return Ok(());
    };
    let head = measured.clone();
    if committed {
        save(&cache, &git(&root, &["rev-parse", "HEAD"])?, &key, &head)?;
        save(&cache, &inputs(&root, "HEAD")?, &key, &head)?;
    }
    // Uncommitted changes: no commit message speaks for the tree.
    let trailers = if committed {
        trailers(&git(&root, &["log", LOG_FORMAT, &format!("{base}..HEAD")])?)
    } else {
        println!(
            "size: uncommitted changes ({}), so no `Size:` trailer counts",
            uncommitted(&root)?
                .lines()
                .take(3)
                .collect::<Vec<_>>()
                .join(", ")
        );
        Vec::new()
    };
    // The budgets the base holds: a change cannot raise its own.
    let budget = git(&root, &["show", &format!("{base}:{BUDGET}")]).unwrap_or_default();
    let budgets = budgets(&budget)?;
    let mut failed = judge(
        &head,
        &sized[0],
        Some((tag.as_str(), &sized[1])),
        &budgets,
        &trailers,
    );
    failed.extend(marks(&root, &base)?);
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("\n"))
    }
}

/// The mark that compiles a function for size ([`marks`]).
const MARK: &str = "optimize(size)";

/// The commits since `base`, and the uncommitted changes, that add
/// [`MARK`]s under `crates/` without saying how many of them an Ir
/// workload runs: a commit that adds N needs a trailer `Size-Marks: N
/// added, <run> run by an Ir workload (<how>)` with `<run>` from 1 to N,
/// since a marked function the workloads never run can slow down unseen
/// (an `await` loop +17%, `gather` +21% with every gate green; size review
/// of A+B); or with `<run>` 0 and `<how>` starting `cold`, for marks on
/// cold error paths only, whose speed no workload sees. A mark is its attribute, whitespace aside, with the function
/// it marks (`crate::optimize_attrs`, as the release-gate tier reads
/// marks): a mark moved to another function, or given another condition,
/// is an added mark. The check reads the statement; it does not count the
/// runs.
fn marks(root: &Path, base: &str) -> Result<Vec<String>, String> {
    let mut failed = Vec::new();
    let log = git(
        root,
        &[
            "log",
            "--format=%H%x1f%(trailers:key=Size-Marks,valueonly,unfold,separator=%x1e)",
            &format!("{base}..HEAD"),
        ],
    )?;
    for line in log.lines().filter(|l| !l.is_empty()) {
        let (sha, said) = line.split_once('\x1f').unwrap_or((line, ""));
        let n = added(root, &format!("{sha}^"), Some(sha))?;
        if n == 0 {
            continue;
        }
        let short = &sha[..sha.len().min(10)];
        let numbers: Vec<usize> = said
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|t| t.parse().ok())
            .take(2)
            .collect();
        match numbers[..] {
            [a, run] if a == n && (1..=a).contains(&run) => {
                println!("size: {short} adds {n} {MARK} marks; {run} run by an Ir workload");
            }
            [a, 0] if a == n && said.contains("workload (cold") => {
                println!("size: {short} adds {n} {MARK} marks, on cold error paths");
            }
            [a, 0] if a == n => failed.push(format!(
                "{short} adds {n} {MARK} marks and says no Ir workload runs any of them: a mark \
                 no workload runs can slow down unseen, so a bench program or a recorded \
                 session must run at least one (`Size-Marks: {n} added, <run> run by an Ir \
                 workload (<how>)`, <run> from 1), unless every mark is on a cold error path \
                 (`Size-Marks: {n} added, 0 run by an Ir workload (cold: <which>)`)"
            )),
            _ => failed.push(format!(
                "{short} adds {n} {MARK} marks: its message needs a trailer `Size-Marks: {n} \
                 added, <run> run by an Ir workload (<how it was counted>)`{}",
                if said.is_empty() {
                    String::new()
                } else {
                    format!(", not `Size-Marks: {said}`")
                }
            )),
        }
    }
    // A mark on for wasm only also names `mm_size_wasm`, so replay-ir's
    // native worker, built with it, runs it (spec §6).
    for path in git(root, &["ls-files", "--", "crates/*.rs"])?.lines() {
        let src = fs::read_to_string(root.join(path)).unwrap_or_default();
        for attr in crate::optimize_attrs(&src) {
            if attr.contains(MARK)
                && attr.contains("target_arch=\"wasm32\"")
                && !attr.contains("not(target_arch=\"wasm32\")")
                && !attr.contains("mm_size_wasm")
            {
                failed.push(format!(
                    "{path}: `{attr}`: a mark on for wasm only is written \
                     `cfg_attr(all(mm_shipped, any(target_arch = \"wasm32\", mm_size_wasm)), \
                     optimize(size))`, so replay-ir counts it natively"
                ));
            }
        }
    }
    let n = added(root, "HEAD", None)?;
    if n > 0 {
        failed.push(format!(
            "uncommitted changes add {n} {MARK} marks: commit them with a trailer `Size-Marks: \
             {n} added, <run> run by an Ir workload (<how it was counted>)`"
        ));
    }
    Ok(failed)
}

/// The [`MARK`]s under `crates/` that `new` (a commit, or the working
/// tree) has and `old` does not, counted per attribute and function.
fn added(root: &Path, old: &str, new: Option<&str>) -> Result<usize, String> {
    let names = match new {
        Some(sha) => git(
            root,
            &[
                "diff-tree",
                "-r",
                "--root",
                "--name-only",
                "--no-commit-id",
                sha,
                "--",
                "crates",
            ],
        )?,
        // Untracked files too: a new module's marks are added marks.
        None => {
            git(root, &["diff", "--name-only", "HEAD", "--", "crates"])?
                + "\n"
                + &git(
                    root,
                    &["ls-files", "--others", "--exclude-standard", "--", "crates"],
                )?
        }
    };
    let marks = |src: &str| -> Vec<String> {
        crate::optimize_attrs(src)
            .into_iter()
            .filter(|a| a.contains(MARK))
            .collect()
    };
    let mut n = 0;
    for path in names
        .lines()
        .filter(|p| Path::new(p).extension().is_some_and(|e| e == "rs"))
    {
        let before = git(root, &["show", &format!("{old}:{path}")]).unwrap_or_default();
        let after = match new {
            Some(sha) => git(root, &["show", &format!("{sha}:{path}")]).unwrap_or_default(),
            None => fs::read_to_string(root.join(path)).unwrap_or_default(),
        };
        let mut left = marks(&before);
        for mark in marks(&after) {
            match left.iter().position(|m| *m == mark) {
                Some(i) => {
                    left.swap_remove(i);
                }
                None => n += 1,
            }
        }
    }
    Ok(n)
}

/// `git log`'s format for [`trailers`]: per commit its id, its message
/// and its `Size:` trailers as git parses them (the trailer block at the
/// end of the message, so a quoted or indented `Size:` line is none).
const LOG_FORMAT: &str =
    "--format=%H%x1f%B%x1f%(trailers:key=Size,valueonly,unfold,separator=%x1e)%x1d";

/// The `Size: <artifact> <±bytes> <why>` trailers of the commits in a
/// [`LOG_FORMAT`] log (newest first), as (artifact, bytes). A commit that
/// a later counted commit reverts (`This reverts commit <id>.`) counts for
/// nothing: the revert undid its rise, so its trailer covers no other.
/// A trailer that is not `<artifact> <±bytes> <why>` is reported as an
/// artifact named after the whole line, which no artifact matches.
fn trailers(log: &str) -> Vec<(String, i128)> {
    let records: Vec<(&str, &str, &str)> = log
        .split('\x1d')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|record| {
            let mut fields = record.split('\x1f');
            (
                fields.next().unwrap_or_default().trim(),
                fields.next().unwrap_or_default(),
                fields.next().unwrap_or_default(),
            )
        })
        .collect();
    let dropped = crate::accept::reverted(records.iter().map(|&(sha, body, _)| (sha, body)));
    let mut out = Vec::new();
    for &(_, _, values) in records.iter().filter(|(sha, ..)| !dropped.contains(*sha)) {
        for value in values
            .split('\x1e')
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let mut f = value.split_whitespace();
            let entry = match (f.next(), f.next(), f.next()) {
                (Some(a), Some(b), Some(_why)) if b.starts_with(['+', '-']) => {
                    b.parse::<i128>().ok().map(|n| (a.to_owned(), n))
                }
                _ => None,
            };
            out.push(entry.unwrap_or_else(|| (format!("`Size: {value}`"), 0)));
        }
    }
    out
}

/// Why the head's sizes fail against the `base`'s, the `release`'s (its
/// tag and sizes) and that release's `budgets`, given the `trailers`
/// since the base ([`trailers`]).
fn judge(
    head: &Sizes,
    base: &Sizes,
    release: Option<(&str, &Sizes)>,
    budgets: &BTreeMap<(String, String), i64>,
    trailers: &[(String, i128)],
) -> Vec<String> {
    let mut failed = Vec::new();
    // A renamed or dropped artifact would leave its rise unmeasured. A new
    // one is measured from nothing.
    for (against, sizes) in [Some(("the base", base)), release].into_iter().flatten() {
        let dropped: Vec<&str> = sizes
            .keys()
            .filter(|a| !head.contains_key(*a))
            .map(String::as_str)
            .collect();
        if !dropped.is_empty() {
            failed.push(format!(
                "the head has no {} of {against}'s artifacts",
                dropped.join(", ")
            ));
        }
    }
    for (artifact, _) in trailers {
        if !head.contains_key(artifact) {
            failed.push(format!(
                "a `Size:` trailer names {artifact}, which is no shipped artifact; the form is \
                 `Size: <artifact> <±bytes> <why>`"
            ));
        }
    }
    // A rise needs a reason, not arithmetic: the net change is measured
    // here, and each trailer's bytes are its own commit's, on its own base.
    // The reason is a rise's: a trailer for a shrink (`-bytes`) says why
    // the artifact got smaller, not why it grew.
    let named = |artifact: &str| trailers.iter().any(|(a, b)| a == artifact && *b > 0);
    for (artifact, &bytes) in head {
        let mut line = format!("size: {artifact} {bytes} bytes");
        let old = base.get(artifact).copied();
        let delta = i128::from(bytes) - i128::from(old.unwrap_or(0));
        match old {
            Some(old) => _ = write!(line, ", base {old} ({delta:+})"),
            None => _ = write!(line, ", new since the base ({delta:+})"),
        }
        if delta > 0 && !named(artifact) {
            failed.push(format!(
                "{artifact} grew {delta:+} bytes past the base and no commit since it says \
                 why: commit it with the trailer `Size: {artifact} {delta:+} <why>`"
            ));
        }
        if let Some((tag, sizes)) = release {
            let old = sizes.get(artifact).copied().unwrap_or(0);
            let growth = i128::from(bytes) - i128::from(old);
            let allowed = budgets
                .get(&(tag.to_owned(), artifact.clone()))
                .copied()
                .unwrap_or(0);
            let _ = write!(
                line,
                ", {tag} {old} ({growth:+} of a {allowed:+}-byte budget)"
            );
            if growth > i128::from(allowed) {
                failed.push(format!(
                    "{artifact} is {growth:+} bytes past {tag}, over its {allowed:+}-byte budget: \
                     only the owner raises it, with a line `{tag} {artifact} <±bytes> <decision>` \
                     in {BUDGET}"
                ));
            }
        }
        println!("{line}");
    }
    failed
}

/// The paths a change to which the gate cannot see in a commit: tracked
/// files with uncommitted changes, and untracked files under the build's
/// [`INPUTS`] and the recipe (xtask/), as `git status --porcelain` lines.
fn uncommitted(root: &Path) -> Result<String, String> {
    let mut lines = git(root, &["status", "--porcelain", "--untracked-files=no"])?;
    let mut args = vec!["ls-files", "--others", "--exclude-standard", "--"];
    args.extend(INPUTS);
    args.push("xtask");
    for path in git(root, &args)?.lines() {
        let _ = write!(lines, "\n?? {path}");
    }
    Ok(lines.trim().to_owned())
}

/// The error when no `v*` tag is reachable from `base`: a shallow or
/// tagless clone has no release to measure against.
fn no_tag(root: &Path, base: &str) -> String {
    let shallow = git(root, &["rev-parse", "--is-shallow-repository"]).unwrap_or_default();
    let fetch = if shallow.trim() == "true" {
        "git fetch --tags --unshallow origin"
    } else {
        "git fetch --tags origin"
    };
    format!(
        "size: no v* tag is reachable from the base {}, so there is no release to measure \
         against: run `{fetch}`",
        &base[..base.len().min(10)]
    )
}

/// The budgets in `text`: the last `<tag> <artifact> <bytes> <why>` line
/// per tag and artifact.
fn budgets(text: &str) -> Result<BTreeMap<(String, String), i64>, String> {
    let mut out = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(tag), Some(artifact), Some(bytes), Some(_why)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(format!(
                "{BUDGET}:{}: not `<tag> <artifact> <bytes> <why>`",
                n + 1
            ));
        };
        let bytes = bytes.parse().map_err(|_| {
            format!(
                "{BUDGET}:{}: `{bytes}` is not a number of bytes (a sign is allowed)",
                n + 1
            )
        })?;
        out.insert((tag.to_owned(), artifact.to_owned()), bytes);
    }
    Ok(out)
}

/// The xtask files that hold the shipped recipe: `SHIPPED_RUSTFLAGS`, the
/// cargo arguments of each artifact, the `wasm-opt` arguments and the
/// bundle guest's sections. Code that moves part of the recipe to another
/// file adds that file here. A tree from before shipped.rs (v0.0.1 to the
/// commit that added it) kept the recipe in main.rs: [`OLD_RECIPE_FILES`].
const RECIPE_FILES: [&str; 2] = ["xtask/src/shipped.rs", "xtask/src/wasm.rs"];
const OLD_RECIPE_FILES: [&str; 2] = ["xtask/src/main.rs", "xtask/src/wasm.rs"];

/// The cache key of sizes built with the recipe of the tree at `tree` and
/// the toolchain of the tree at `toolchain` (another revision built with
/// this checkout's recipe keeps its own rust-toolchain.toml): [`RECIPE`],
/// `rustc -vV` in `toolchain`, `wasm-opt`'s version and a hash of
/// `tree`'s [`RECIPE_FILES`] as they are in its working tree. A size
/// cached under another recipe is never compared with one built under
/// this one, and a head that lands caches its sizes under the key it gets
/// as the next change's base.
pub(crate) fn recipe_key(tree: &Path, toolchain: &Path) -> Result<String, String> {
    let files = if tree.join(RECIPE_FILES[0]).exists() {
        RECIPE_FILES
    } else {
        OLD_RECIPE_FILES
    };
    let mut code = Vec::new();
    for file in files {
        let text = fs::read(tree.join(file)).map_err(|e| format!("cannot read {file}: {e}"))?;
        code.extend_from_slice(&text);
    }
    let code = crate::wasm_ir::source_hash(&code);
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let output = Command::new(&rustc)
        .arg("-vV")
        .current_dir(toolchain)
        .env_remove("RUSTUP_TOOLCHAIN")
        .output()
        .map_err(|e| format!("cannot run {rustc}: {e}"))?;
    if !output.status.success() {
        return Err(format!("{rustc} -vV failed in {}", tree.display()));
    }
    let rustc = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let wasm_opt = crate::wasm::tool("WASM_OPT", "wasm-opt").ok_or(
        "wasm-opt (binaryen) not found ($WASM_OPT, ~/.local/bin, PATH); run .agents/setup",
    )?;
    let wasm_opt = crate::command_output(&wasm_opt, &["--version"])?;
    Ok(format!(
        "{RECIPE}; xtask {code}; {}; {wasm_opt}",
        rustc.replace('\n', "; ")
    ))
}

/// Whether commit `sha`'s xtask builds a tree's shipped sizes with its own
/// recipe (`size --head`): its main.rs carries [`crate::SIZE_HEAD`].
pub(crate) fn builds_itself(root: &Path, sha: &str) -> bool {
    let args = [
        "grep",
        "-q",
        "-F",
        "-e",
        crate::SIZE_HEAD,
        sha,
        "--",
        "xtask/src/main.rs",
    ];
    git(root, &args).is_ok()
}

/// Runs the tree at `tree`'s own `cargo xtask size --head` and returns the
/// file it wrote: each shipped artifact's size and path ([`write`]).
pub(crate) fn size_head(tree: &Path) -> Result<PathBuf, String> {
    let file = tree.join("target/size/head.tsv");
    let _ = fs::remove_file(&file);
    // rustup's `cargo`, not `$CARGO`, so the tree's rust-toolchain.toml
    // picks its toolchain.
    let status = Command::new("cargo")
        .args(["xtask", "size", "--head"])
        .current_dir(tree)
        .env_remove("RUSTUP_TOOLCHAIN")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !status.success() {
        return Err(format!(
            "`cargo xtask size --head` failed in {}",
            tree.display()
        ));
    }
    Ok(file)
}

/// The paths a shipped build reads; under `crates/`, all but `tests/`.
pub(crate) const INPUTS: [&str; 5] = [
    "crates",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    ".cargo",
];

/// A name for `rev`'s build inputs: a hash of the blob ids of [`INPUTS`].
pub(crate) fn inputs(root: &Path, rev: &str) -> Result<String, String> {
    let mut args = vec!["ls-tree", "-r", rev, "--"];
    args.extend(INPUTS);
    let listing = git(root, &args)?;
    let read: Vec<&str> = listing
        .lines()
        .filter(|line| {
            !line
                .split('\t')
                .nth(1)
                .unwrap_or_default()
                .contains("/tests/")
        })
        .collect();
    Ok(format!(
        "inputs-{}",
        crate::wasm_ir::source_hash(read.join("\n").as_bytes())
    ))
}

/// The sizes in a `size --head` file ([`write`]).
pub(crate) fn read(file: &Path) -> Result<Sizes, String> {
    let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    text.lines()
        .map(|l| {
            let mut f = l.split('\t');
            let (a, b) = f
                .next()
                .zip(f.next())
                .ok_or(format!("{}: {l}", file.display()))?;
            Ok((
                a.to_owned(),
                b.parse().map_err(|e| format!("{}: {e}", file.display()))?,
            ))
        })
        .collect()
}

/// Paths in the manifest produced by `size --head`.
pub(crate) fn paths(file: &Path) -> Result<BTreeMap<String, PathBuf>, String> {
    let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    text.lines()
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            match fields[..] {
                [name, _, path] => Ok((name.to_owned(), PathBuf::from(path))),
                _ => Err(format!("{}: no path in `{line}`", file.display())),
            }
        })
        .collect()
}

/// Writes `size --head`'s file: `<artifact> <bytes> <path>`, tab-separated,
/// a line per artifact.
pub(crate) fn write(file: &Path, artifacts: &[(&str, PathBuf)]) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut text = String::new();
    for (artifact, path) in artifacts {
        let bytes = crate::wasm::file_size(path)?;
        let _ = writeln!(text, "{artifact}\t{bytes}\t{}", path.display());
    }
    fs::write(file, text).map_err(|e| format!("{}: {e}", file.display()))
}

fn cache_file(cache: &Path, sha: &str) -> PathBuf {
    cache.join(format!("{sha}.tsv"))
}

/// Commit `sha`'s cached sizes under `key`; none when absent or the key
/// differs.
fn load(cache: &Path, sha: &str, key: &str) -> Option<Sizes> {
    read_cache(&cache_file(cache, sha), key)
}

fn read_cache(path: &Path, key: &str) -> Option<Sizes> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    if lines.next() != Some(&format!("# {key}")) {
        return None;
    }
    lines
        .map(|l| {
            let (a, b) = l.split_once('\t')?;
            Some((a.to_owned(), b.parse().ok()?))
        })
        .collect()
}

fn save(cache: &Path, sha: &str, key: &str, sizes: &Sizes) -> Result<(), String> {
    fs::create_dir_all(cache).map_err(|e| format!("{}: {e}", cache.display()))?;
    let mut text = format!("# {key}\n");
    for (artifact, bytes) in sizes {
        let _ = writeln!(text, "{artifact}\t{bytes}");
    }
    let path = cache_file(cache, sha);
    fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::{BTreeMap, LOG_FORMAT, Sizes, budgets, git, judge, marks, trailers};
    use std::{env, fs};

    fn sizes(pairs: &[(&str, u64)]) -> Sizes {
        pairs.iter().map(|&(a, b)| (a.to_owned(), b)).collect()
    }

    /// A [`LOG_FORMAT`] record: commit `sha`, its message `body` and its
    /// `Size:` trailer values.
    fn record(sha: &str, body: &str, values: &[&str]) -> String {
        format!("{sha}\x1f{body}\x1f{}\x1d", values.join("\x1e"))
    }

    #[test]
    #[allow(clippy::many_single_char_names, reason = "commits a to d")]
    fn a_rise_needs_a_trailer_naming_it_and_the_release_a_budget() {
        let release = sizes(&[("hello.wasm", 900), ("hello", 5000)]);
        let base = sizes(&[("hello.wasm", 1000), ("hello", 5000)]);
        let none = BTreeMap::new();
        let rel = Some(("v0.0.1", &release));
        let ok = Vec::<String>::new();
        let t = |log: &str| trailers(log);
        // An unchanged tree passes; one byte past the base without a
        // trailer fails.
        assert_eq!(judge(&base, &base, None, &none, &[]), ok);
        let head = sizes(&[("hello.wasm", 1000), ("hello", 5001)]);
        let failed = judge(&head, &base, None, &none, &t(&record("a", "Fix", &[])));
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].starts_with("hello grew +1"), "{failed:?}");
        // Another artifact's trailer does not count; one without a reason
        // or a sign is malformed; its own does.
        let other = t(&record("a", "", &["hello.wasm +1 x"]));
        assert_eq!(judge(&head, &base, None, &none, &other).len(), 1);
        for bad in ["hello +1", "hello 1 a table"] {
            let failed = judge(&head, &base, None, &none, &t(&record("a", "", &[bad])));
            assert!(
                failed.iter().any(|f| f.contains("no shipped artifact")),
                "{failed:?}"
            );
        }
        let own = t(&record("a", "", &["hello +1 a table"]));
        assert_eq!(judge(&head, &base, None, &none, &own), ok);
        // The trailer is the reason, not arithmetic: the net change is
        // what is measured, so one commit naming the artifact speaks for
        // a rise its bytes do not add up to (a rebase moves sizes, a later
        // commit shrinks it), in either direction.
        let head = sizes(&[("hello.wasm", 2024), ("hello", 5000)]);
        for bytes in ["+600", "+1024", "+999999"] {
            let named = t(&record("a", "A", &[&format!("hello.wasm {bytes} a table")]));
            assert_eq!(judge(&head, &base, None, &none, &named), ok, "{bytes}");
        }
        // A shrink's trailer is no reason for a rise: A shrinks with
        // `-100`, B rises past it without a trailer: fails.
        for bytes in ["-100", "+0", "-0"] {
            let shrink = t(&record("a", "A", &[&format!("hello.wasm {bytes} smaller")]));
            assert_eq!(
                judge(&head, &base, None, &none, &shrink).len(),
                1,
                "{bytes}"
            );
        }
        // A reverted commit's trailer covers nothing: A +1,024 with its
        // trailer, B reverts A, C rises +1,024 without one: fails. A revert
        // of the revert counts A again.
        let a = record("aaaa", "A", &["hello.wasm +1024 a table"]);
        let b = record("bbbb", "Revert \"A\"\n\nThis reverts commit aaaa.", &[]);
        let c = record("cccc", "C", &[]);
        let reverted = format!("{c}{b}{a}");
        assert_eq!(judge(&head, &base, None, &none, &t(&reverted)).len(), 1);
        let d = record("dddd", "Reapply\n\nThis reverts commit bbbb.", &[]);
        let reapplied = format!("{d}{b}{a}");
        assert_eq!(judge(&head, &base, None, &none, &t(&reapplied)), ok);
        // An artifact renamed or missing against the base or the release
        // fails whatever its size.
        let renamed = sizes(&[("hello2.wasm", 100_000), ("hello", 5000)]);
        let failed = judge(&renamed, &base, rel, &none, &[]);
        assert_eq!(
            failed.iter().filter(|f| f.contains("artifacts")).count(),
            2,
            "{failed:?}"
        );
        // A new artifact is measured from nothing: its commit names it,
        // and the release cycle needs a budget line as large as it.
        let added = sizes(&[("hello.wasm", 900), ("hello", 5000), ("lean.wasm", 300)]);
        let failed = judge(&added, &base, rel, &none, &[]);
        assert_eq!(failed.len(), 2, "{failed:?}");
        assert!(failed[0].starts_with("lean.wasm grew +300"), "{failed:?}");
        assert!(failed[1].contains("+300 bytes past v0.0.1"), "{failed:?}");
        let new = t(&record("a", "", &["lean.wasm +300 a lean build"]));
        let b = budgets("v0.0.1 lean.wasm 299 D5\n").expect("parses");
        assert_eq!(judge(&added, &base, rel, &b, &new).len(), 1);
        let b = budgets("v0.0.1 lean.wasm 300 D5\n").expect("parses");
        assert_eq!(judge(&added, &base, rel, &b, &new), ok);
        // Past the release: over a missing (0) budget fails even with a
        // trailer, within the last budget line for that tag passes; a
        // budget may be signed.
        let why = t(&record("a", "", &["hello.wasm +50 a table"]));
        let head = sizes(&[("hello.wasm", 1050), ("hello", 5000)]);
        let failed = judge(&head, &base, rel, &none, &why);
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].contains("over its +0-byte budget"), "{failed:?}");
        let b =
            budgets("# c\nv0.0.1 hello.wasm 100 D2\nv0.0.1 hello.wasm 150 D3\n").expect("parses");
        assert_eq!(judge(&head, &base, rel, &b, &why), ok);
        let b = budgets("v0.0.1 hello.wasm 149 D2\nv0.0.2 hello.wasm 1000 D9\n").expect("parses");
        assert_eq!(judge(&head, &base, rel, &b, &why).len(), 1);
        let b = budgets("v0.0.1 hello -1000 D4\n").expect("parses");
        assert_eq!(b[&("v0.0.1".to_owned(), "hello".to_owned())], -1000);
        // A shrink past both needs nothing; a budget line needs its reason.
        let head = sizes(&[("hello.wasm", 800), ("hello", 4000)]);
        assert_eq!(judge(&head, &base, rel, &none, &[]), ok);
        assert!(budgets("v0.0.1 hello.wasm 100\n").is_err());
    }

    #[test]
    fn only_a_trailer_git_parses_counts() {
        let dir = env::temp_dir().join(format!("size-trailers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "--quiet"]).unwrap();
        let commit = |message: &str| {
            let who = [
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "core.hooksPath=/dev/null",
            ];
            let args = [
                &who[..],
                &["commit", "--quiet", "--allow-empty", "-m", message],
            ]
            .concat();
            git(&dir, &args).unwrap();
        };
        commit("base");
        let base = git(&dir, &["rev-parse", "HEAD"]).unwrap();
        commit("A table\n\nSize: hello.wasm +600 a table");
        commit("Quote\n\nIt said:\n\n    Size: hello.wasm +9999 quoted\n\nThat is all.");
        let log = git(&dir, &["log", LOG_FORMAT, &format!("{base}..HEAD")]).unwrap();
        assert_eq!(trailers(&log), vec![("hello.wasm".to_owned(), 600)]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one scratch repository, case by case"
    )]
    fn a_commit_adding_size_marks_says_how_many_run() {
        let dir = env::temp_dir().join(format!("size-marks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("crates")).unwrap();
        git(&dir, &["init", "--quiet"]).unwrap();
        let file = dir.join("crates/a.rs");
        let commit = |text: &str, message: &str| {
            fs::write(&file, text).unwrap();
            let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
            let hooks = ["-c", "core.hooksPath=/dev/null"];
            git(&dir, &["add", "--all"]).unwrap();
            let args = [&who[..], &hooks[..], &["commit", "--quiet", "-m", message]].concat();
            git(&dir, &args).unwrap();
            git(&dir, &["rev-parse", "HEAD"]).unwrap()
        };
        let m = "#[optimize(size)]\nfn x() {}\n";
        let base = commit("fn a() {}\n", "base");
        // Two marks added and said, then one moved (none net), a comment
        // naming one, then one added without the trailer, then one with a
        // wrong count.
        commit(
            &m.repeat(2),
            "two\n\nSize-Marks: 2 added, 1 run by an Ir workload (bench)",
        );
        commit(&format!("fn y() {{}}\n{}", m.repeat(2)), "moved");
        // A comment naming the mark is not one.
        commit(
            &format!(
                "/// `optimize(size)` here slows aio\nfn y() {{}}\n{}",
                m.repeat(2)
            ),
            "comment",
        );
        let unsaid = commit(&m.repeat(3), "three");
        let wrong = commit(
            &m.repeat(5),
            "five\n\nSize-Marks: 3 added, 0 run by an Ir workload",
        );
        let failed = marks(&dir, &base).unwrap();
        assert_eq!(failed.len(), 2, "{failed:?}");
        assert!(
            failed.iter().any(|f| f.starts_with(&unsaid[..10])),
            "{failed:?}"
        );
        assert!(
            failed
                .iter()
                .any(|f| f.starts_with(&wrong[..10]) && f.contains("not `Size-Marks: 3"))
        );
        // A wasm-only mark must name mm_size_wasm.
        let wasm = "#[cfg_attr(all(mm_shipped, target_arch = \"wasm32\"), optimize(size))]\n";
        commit(
            &format!("{}{wasm}fn w() {{}}\n", m.repeat(5)),
            "wasm\n\nSize-Marks: 1 added, 1 run by an Ir workload (sessions)",
        );
        let failed = marks(&dir, &base).unwrap();
        assert!(
            failed.iter().any(|f| f.contains("mm_size_wasm")),
            "{failed:?}"
        );
        let fixed = "#[cfg_attr(all(mm_shipped, any(target_arch = \"wasm32\", mm_size_wasm)), \
                     optimize(size))]\n";
        let wrong = commit(
            &format!("{}{fixed}fn w() {{}}\n", m.repeat(5)),
            "fixed\n\nSize-Marks: 1 added, 1 run by an Ir workload (sessions)",
        );
        assert!(
            !marks(&dir, &base)
                .unwrap()
                .iter()
                .any(|f| f.contains("mm_size_wasm"))
        );
        // Uncommitted marks always fail: no message speaks for them.
        fs::write(&file, m.repeat(7)).unwrap();
        let failed = marks(&dir, &wrong).unwrap();
        assert!(
            failed.len() == 1 && failed[0].starts_with("uncommitted changes add 2"),
            "{failed:?}"
        );
        // The review's Z2, Z4, Z5 and Z6b: a trailer that says none runs,
        // a mark moved to another function, a mark given another
        // condition, and a wasm-only mark wrapped over lines.
        let start = commit(&m.repeat(2), "start");
        let zero = commit(
            &m.repeat(3),
            "zero\n\nSize-Marks: 1 added, 0 run by an Ir workload (none)",
        );
        let moved = commit(
            &format!("{m}#[optimize(size)]\nfn z() {{}}\nfn x() {{}}\n{m}"),
            "moved to z",
        );
        let other = "#[cfg_attr(all(mm_shipped, not(target_arch = \"wasm32\")), optimize(size))]\n";
        commit(
            &format!("{m}{other}fn z() {{}}\nfn x() {{}}\n{m}"),
            "native only, said\n\nSize-Marks: 1 added, 1 run by an Ir workload (bench)",
        );
        let widened = commit(
            &format!("{m}#[cfg_attr(mm_shipped, optimize(size))]\nfn z() {{}}\nfn x() {{}}\n{m}"),
            "on for wasm too",
        );
        let wrapped =
            "#[cfg_attr(\n    all(mm_shipped, target_arch = \"wasm32\"),\n    optimize(size)\n)]\n";
        commit(
            &format!("{m}{wrapped}fn z() {{}}\nfn x() {{}}\n{m}"),
            "wrapped\n\nSize-Marks: 1 added, 1 run by an Ir workload (sessions)",
        );
        let failed = marks(&dir, &start).unwrap();
        assert_eq!(failed.len(), 4, "{failed:?}");
        assert!(
            failed
                .iter()
                .any(|f| f.starts_with(&zero[..10]) && f.contains("no Ir workload runs"))
        );
        assert!(
            failed.iter().any(|f| f.starts_with(&moved[..10])),
            "{failed:?}"
        );
        assert!(
            failed.iter().any(|f| f.starts_with(&widened[..10])),
            "{failed:?}"
        );
        assert!(
            failed.iter().any(|f| f.contains("mm_size_wasm")),
            "{failed:?}"
        );
        // Marks on cold error paths alone may say none runs.
        let start = commit(&m.repeat(2), "restart");
        commit(
            &m.repeat(3),
            "cold\n\nSize-Marks: 1 added, 0 run by an Ir workload (cold: the binders' errors)",
        );
        assert_eq!(marks(&dir, &start).unwrap(), Vec::<String>::new());
        fs::remove_dir_all(&dir).unwrap();
    }
}
