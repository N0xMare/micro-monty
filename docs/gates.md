# Gates

How micro-monty's local gates run and judge a change. AGENTS.md has the rules an agent applies before it acts (tiers, Ir limits and accept lines, snapshot and size rules); this file has the mechanics behind them. The code in `xtask/src/` is the source of truth, and each gate's failure message names what it wants. Every gate is local: GitHub runs none.

## Commands

`just` wraps the common ones (`just --list`). The rest are `cargo xtask <task>`; `cargo xtask` with no task prints them all with their options.

- `native-ir`, `wasm-ir`, `v8-ir`, `replay-ir`, `step-ir`: the Ir gates (below).
- `wasm-host`: the shipped mm-wasm guest on both targets against `crates/mm-wasm-host`'s release tests, in that separate workspace.
- `js-host`: `hosts/js`' tests on the default and bundle guests that `size --head` built, with `wasm-host`'s `mod-uuid` guest as the upgrade test's second build; node 23.6 or later, no `npm ci`. In the release gate, after both.
- `wasm-wall`: wasm wall time of `bench/*.py` against a base on wasmtime and V8. Advisory and not in `check`; run it alone on an idle machine.
- `gc-stress` and `difffuzz`: long runs before a tag.
- `parse-diff`: clippy and the parity test of `mm-parse` against the ruff oracle.
- `docs`: docs/user-guide.md's examples as doctests, and the published crates' rustdoc with warnings denied.
- `handoffs`: writes `xtask/handoff-sites.txt`, the `need_py()` hand-off sites; `handoffs --check` is in `check`.
- `shipped-mm [--target <t>]`: `mm` built as shipped, the binary native-ir measures.

## Shipped builds

`size`, `wasm`, `wasm-ir`, `v8-ir`, `wasm-host`, `native-ir`, `replay-ir`, `step-ir` and `shipped-mm` build as shipped (AGENTS.md, spec §6). `shipped-cases` runs the own cases and Monty's corpus on the shipped `mm`. `musl` (Linux) does the same on `mm` shipped for `<arch>-unknown-linux-musl`, runs the worker's tests there, and runs the protocol suite again on the worker built as shipped. The step-time oracle (`tests/steps.rs`) is built fully as shipped, with std and libtest rebuilt and each test in its own process; a row over its limit prints `OVER`.

## How `check` runs

- Stages run at the same time where their order allows (`xtask/src/check.rs`). `mm`, `durability` and the workspace tests run at normal priority, the rest at `nice` 10. The step oracle's wall-time half (`steps`, and on Linux `steps-musl` on musl's `malloc` and on mimalloc) runs only with `--release-gate --timed-steps` (`just pretag`), last, with the machine to itself; per push the release gate judges the steps by instructions (`step-ir`), and the dev tier runs only the fuel half, when the change adds it. Each stage logs to `target/check/logs/<stage>.log`; the first failure stops the rest and prints the end of its log.
- Before any stage, `check` refuses a commit since the merge base whose author or committer email is not `54751288+N0xMare@users.noreply.github.com` (any name passes), or that carries an `Amp-Thread-ID` or `Co-authored-by` line. `restack` checks the same email.
- `check` refuses to start with `MM` or an `MM_*` variable set other than the accept lines' stand-ins (`MM_IR_ACCEPT`, `MM_WASM_IR_ACCEPT`, `MM_V8_IR_ACCEPT`, `MM_STEP_IR_ACCEPT`, `MM_DURABILITY_ACCEPT`, `MM_FUEL_ACCEPT`), `MM_REFS_DIR` and `MM_RECOUNT_TAG`: every stage inherits its environment, and the others pick the binary (`MM`), the cases (`MM_CASE`), the collector policy (`MM_GC_STRESS`, under which durability does not judge the change) or rewrite what a test checks (`MM_BLESS`).
- `check` prints the base and head it judged. `--base <rev>` measures from `rev` instead of `origin/main`: the tier's paths, size and the Ir gates. It refuses a `--base` that already holds HEAD when the tree is clean.
- `--ir-base <tag>` makes only the four Ir gates measure from a tag, for a floor seed that lands late (`cargo xtask check --release-gate --ir-base <tag>`); size and the tier's paths stay on `--base`.
- Durability parks the own cases and the corpus subset at `1:100` in the dev tier and at `1:1000` in the release gate, or in the dev tier when the change touches what an image holds.

### Dev tier

`DEV_STAGES` in `xtask/src/main.rs`: fmt, clippy, docs, the workspace tests, the feature builds, conformance natively, durability at `1:100`, `handoffs --check`, size, the golden images and native-ir (Linux).

`DEV_ADDS` adds the stages that guard the paths a change touches; `check` prints each with the path that added it. The groups:

- What an image holds (`mm-engine`'s and `mm-core`'s `snapshot.rs`, `mm-core/src/gc*`, `micro-monty/src/image.rs`, the golden images, `mm-compile/src/encode.rs`): `durability-cross` and durability at `1:1000`.
- An own case or its rows (`conformance/own/`, `conformance/durability-results.txt`): `durability-cross` on the cases the change names, each changed case that still exists and each case whose lines in the results file changed, one `durability --cross-target --filter` run apiece. Only that run judges an own case's cross-target rows, so a new case without them passes native durability.
- Dispatch, park state and the native operations with chunked-step rows, plus the copies and compares that take another path on musl (`mm-core`'s `heap.rs` and `string.rs`): the step oracle's fuel half (`steps-build`, `steps-fuel`).
- The step rows and their floors (`tests/steps.rs`, `tests/steps_mimalloc.rs`, `xtask/ir-floors/step-ir.txt`): `step-ir-rows` (Linux) after `steps-build`. The shipped steps test lists its rows (`step_instructions` with `MM_STEP_LIST`), and `cargo xtask step-ir --rows <listing>` checks that every bounded row has a line under its key on glibc, musl and mimalloc (not the rows open on mimalloc only), by name and key alone: no plan pass, no callgrind. A row without its lines would fail the release gate's step-ir on "a new count" after the push; this fails before it and prints `cargo xtask step-ir --write-floors`. It costs the shipped steps build (`steps-build`, which engine changes add anyway) and a second or so. It runs in the release gate too, in lane 0, minutes before step-ir would.
- The Wasmtime Ir gate and its floors (`wasm-ir`), the glibc loader smoke test (`glibc-loader`, glibc hosts), the overflow gate (`overflow-wasip1`), the package gate (`package`), and the synthetic code-mode inputs (`codemode`, Linux).
- What copies a new session (the facade's `lib.rs`, `mm-engine`'s `vm.rs`, `mm-core`'s heap, space, gc, string and `lib.rs`): `fresh-copy`, the corpus and every case's durability with every session copied (`MM_FRESH_COPY=1`).
- A `crates/mm-wasm-*` crate: `wasm` and `wasm-host`.
- The JS host (`hosts/js/`): `wasm-host` and `js-host`. The recorded real sessions (`conformance/codemode/real/`): `real-replay`. v8-ir, which hashes the host's JS, and replay-ir, which counts the same traces, judge them in the release gate after the push.
- `crates/mm-cell-worker/`: `musl` (Linux), where the worker's musl-only seccomp rules are built and tested.
- Parser, compiler, core, engine and facade sources, the bundled prelude and stdlib inputs, and the probes themselves: `memory-probes` (compile, run, snapshot and restore heap bounds).

### When plain `check` runs the release gate

Plain `check` runs every stage, and says why, when the files changed since the merge base with `--base` (committed or not, untracked included, both names of a rename) include:

- a path of `RELEASE_GATE_PATHS` in `xtask/src/main.rs`: the shipped recipe (`xtask/src/wasm.rs`, `shipped.rs`); the release-gate-only Ir gates' code and data (`v8_ir.rs`, `replay_ir.rs`, `replay_worker.rs`, `tag_reference.rs`, `xtask/tag-reference/`, `accept.rs`, `floors.rs`, `xtask/ir-floors/v8-ir.txt` and `replay-ir.txt`); `rust-toolchain.toml`, `Cargo.lock`, `.cargo/` or `.agents/setup`;
- a line of a `[profile.*]` table in `Cargo.toml`;
- an `optimize` mark (`size`, `speed` or `none`, bare or in `cfg_attr`) added, removed, edited or moved to another function: a changed line under `crates/` that names `optimize(`, or a `.rs` file under `crates/` whose `optimize` attributes, each with the next `fn` outside comments and attributes, differ from the merge base's;
- or no merge base to tell.

`check --dev-only` keeps the dev tier anyway and prints the path it would have escalated for. Lanes gate their stacks with it; the split gate on main's tip is then their only release gate.

`check` cannot see these, so they need `--release-gate` by hand: a mark chosen by a macro invocation, by a cfg set in `build.rs` or by a feature list; in a file under `crates/` that is not `.rs` (an `include!`d one), a mark in an untracked file, a multi-line condition edited or a mark moved to another function (a mark added on one line of a tracked file is seen); and a change around a mark on a closure or an async block, which is paired with the next function of the file.

### Release gate

`cargo xtask check --release-gate` runs every stage `check` defines, including those the dev tier leaves out: step-ir, memory probes, package, wasm-ir, v8-ir, replay-ir, the wasip1 runs, `durability-short` on the shipped native `mm`, wasm-host, js-host, codemode and the real replay. It runs Monty's corpus natively once, on the shipped `mm` (`shipped-cases`); `conformance-mm`, on the release-profile `mm`, is the dev tier's. `--timed-steps` adds the timed step oracle (on musl too); `just pretag` passes it.

### Release gate on Linux: the split

After each push to main, the release gate runs split across orbs, one per lane of its plan; it judges the push as `cargo xtask check --release-gate` does on one machine, in about 30 minutes instead of 70. Stock `cargo xtask check --release-gate --timed-steps` stays the gate before a tag (`just pretag`), and stock `--release-gate` wherever the orbs cannot run.

Per push the plan has two lanes: lane 0, every untimed stage, and lane 1, `step-ir` alone (owner, 2026-12-02), whose 350 CPU-minutes [M] would stretch lane 0. Its `after` stages only order it within one `check`; in the pilot its lane builds what it counts. A plan written with `--timed-steps` adds the three timed lanes after it: 2 for glibc `steps`, 3 for musl malloc and 4 for musl mimalloc, each on a dedicated `a1.large` orb (8 CPUs) with nothing else running.

Take `HEAD_SHA` and `BASE` from the push's after and before revisions (or use an explicit base). Use clean checkouts of `HEAD_SHA` with the same full history, tags, toolchain and effective Cargo build configuration; the pilot checks the checkout, the build identity and that `MM_IR_ACCEPT`, `MM_WASM_IR_ACCEPT`, `MM_V8_IR_ACCEPT`, `MM_STEP_IR_ACCEPT` and `MM_BLESS` are unset. Add the same `--ir-base <rev>` to every command when the push needs one.

1. Start two `a1.3xlarge` orbs (16 CPUs each), one per lane. On the untimed one, write the plan with `cargo xtask check --release-gate --base "$BASE" --pilot-plan "$RUN_ID" "$DIR/plan.json"`, using a fresh run ID and a directory outside the worktree. Copy that exact plan to the step-ir orb.
2. In parallel, on each orb run `cargo xtask check --release-gate --base "$BASE" --pilot-run "$DIR/plan.json" "$DIR/$LANE.json" "$(jq -er --argjson i "$LANE" '.lanes[$i] | join(",")' "$DIR/plan.json")"`, with `LANE` `0` for untimed and `1` for step-ir. Keep the command status and the `target/check/pilot-$RUN_ID/lane-$LANE/` logs, and collect the result even on failure.
3. Back on the untimed orb, collect the result files and run `cargo xtask check --release-gate --base "$BASE" --pilot-join "$DIR/plan.json" "$DIR"/{0,1}.json` (`{0,1,2,3,4}` for a `--timed-steps` plan). Its exit status is the gate's verdict; a missing or failed result, a mismatched build or a skipped step test fails the join.

## Ir gates

AGENTS.md has each gate's limits and the accept-line rule. The details of each count are in the module docs of `xtask/src/native_ir.rs`, `wasm_ir.rs`, `v8_ir.rs`, `replay_ir.rs` and `step_ir.rs`; the floors are in `floors.rs`, the accept lines in `accept.rs`.

- native-ir counts on the shipped native `mm` (`cargo xtask shipped-mm`), run with an empty environment from a fixed path. The base builds with its own toolchain and, when its xtask has `shipped-mm`, its own recipe. wasm-ir's other revisions build the same way, with `shipped-mm --target`.
- replay-ir runs the 160 recorded real sessions (`conformance/codemode/real`) on the replay worker built as shipped plus `--cfg mm_size_wasm`, so the wasm-only `optimize(size)` marks are on. `sessions` counts instructions outside glibc's allocator. Its counts are cached by the worker's hash in `target/replay-ir/cache`; prove written floors on a recount with the cache removed.
- step-ir judges the step bound (spec §5.1 clause 2) per push by instructions, where the timed oracle's rows moved about 1.7 times between builds with the same instructions as hot loops crossed 64-byte lines [M]. It builds `tests/steps.rs` as shipped, unstripped, for glibc on the host, and for musl's `malloc` (`steps`) and mimalloc (`steps_mimalloc`) on `<arch>-unknown-linux-musl`. For each bounded row (`step_instructions`, an ignored test):
  - a native run with a fuel total set, parking at every safepoint that checks the deadline on a clock that never moves, picks the row's targets: its first step, the first that charged the most fuel, its last, and the collector's first full mark slice (a step marking at both edges; a mark's first step only marks the roots) and last mark step, the step that ends the row's last collection and its first and last sweep steps (at most eight). The collector charges no fuel, so fuel alone picked none of its steps: in 166 of the 234 glibc rows that run it, no target was one, and a mark step of `gc.collect()` over 4M lists counted 876 times its row's floor [M];
  - a second native run snapshots the session before each target;
  - under callgrind, the row's setup warms a fresh engine (so the bundled code it decoded is in the engine's cache, as in a live run), then each target is restored from its image and runs once, the n-th in `counted_n`, with collection on only inside it. The row's count is its largest target's.

  step-ir guards each row by the Ir of its targeted steps, not by its slowest step in wall time, which a step no target covers can be: #107's step 3001, an earlier full collection (382.0 M Ir, about 30 ms), and #393's step 129, no collector step (148.3 M Ir, about 24 ms), were each their row's slowest on glibc and below its counted maximum [M]. The absolute wall-time bound on every step stays the timed oracle's, at `just pretag` (owner, 2026-12-03).

  A count is `<libc>/<hash>`, the hash of the row's setup and program, so inserting a row renames none. Its key holds the blob ids of `tests/steps.rs` and `tests/steps_mimalloc.rs` beside the counting method, so a harness change makes every floor stale; the floor's build is recounted with the head's harness copied into its tree, since harness changes alone moved 445 of 476 glibc counts (`f789a33`) [M]. The key ends with a hash of the host (`floors::host`) after a `-`. It fails past max(+1%, +10,000 Ir) of its floor unless a `Step-IR-Accepted:` line names it: 10,000 Ir is microseconds against the 50 ms bound, and covers what mimalloc's randomized mapping hint (`getrandom`, in every non-debug build) moves a count by (two pinned seeds differed on 25 of 472 counts, by at most 378 Ir [M]); no base is built, since the floors are the base's file. One glibc or musl binary repeats a count within ±2 Ir [M], so its floor moves only past 0.001% of it; a mimalloc floor moves only past max(0.001%, 500 Ir), since the mapping hint below moves its counts by up to 392 Ir and `--write-floors` writes the lowest of several reads that the gate then judges on one (an accepted #252 read 378 Ir over its lowest of 8 [M]). Open rows are not counted. A count moves with the length of paths the process keeps on its heap (the same images counted 803,534 or 855,177 instructions from directories of different lengths [M]), so each count links the binary into `/tmp/mm-step-ir-<8 hex digits>/<5 digits>/` with its images and runs there with an empty environment. The harness's own allocations before the counted step move counts the same way: with the whole row table built in the count's process, appending one row to `SITES` moved glibc #441 by +504,790 Ir (+2.84%) and #57 by −514,404, as a large `realloc` in the step grew in place or moved and copied [M, step-ir orb]. So a count's process builds only its own row's setup and program (`row_source`), and the table is built for the listing alone. mimalloc runs with `MIMALLOC_PURGE_DELAY=-1`: it purges freed memory on a 10 ms clock, so under callgrind what a step purged followed wall time (one step counted 41,088 or 149,340 Ir in two runs [M]). The mapping hint still has no runtime switch (mimalloc randomizes it from `getrandom` whenever `MI_DEBUG` is 0, as in every shipped build), so across three reads 41 of 475 mimalloc counts moved, by 14 to 392 Ir, and a moving count read 378 Ir high about 38% of the time [M]. A count the base has no floor for must be seeded at or below the next gate's read, so `--write-floors` takes the lowest of 8 reads (`--reads N`) for each mimalloc count it may write: a new count, one under another key, one below its floor past the band, or a rise past the limit. glibc and musl counts repeat, and are read once. A push that adds a row pays the extra reads for that row's mimalloc count alone. A restored, warmed step counts within 2.3% of the live step [M]; images keep callgrind off the steps before a target: counted in process, 19 rows took 355 s on 8 CPUs, where 482 rows took 628 s from images [M]. The absolute 50 ms bound is the timed oracle's, at `just pretag`, which times each row without fuel and with a fuel total set. Building no base, step-ir counts no tag either: at `just pretag` it checks its floors' builds and the head's lines, and `just seed-floors` seeds its floors at the head's counts.

### Floors

- Each count's floor is the lowest it has been since the floors were seeded at the last `v*` tag, kept in `xtask/ir-floors/<gate>.txt` with the build that set it and its key (counting method, tools, host, program source). A rise is judged against the base and against the floor, so steps under a limit cannot add up and no gate keeps history.
- Floors bind upward only. A count below its floor passes with no file change, so a drop then a rise back to the old floor passes until the floors are next lowered, by `cargo xtask <gate> --write-floors` or by the tag's seed. A geomean (replay-ir: the median) against the floors takes each count's base value where it is below its floor, so a floor left above a drop is no headroom for other counts.
- A new count needs a line once, at or below its count. A written line names the build of the push's tip.
- A floor rises only to the head's count, with an accept line that covers the rise and is past a limit. An accepted geomean (replay-ir: median) past its limit raises the floor of every count in it that rose.
- A stale floor (another key) is recounted on its build and judged against the recount. The file keeps the base's line unless the head moves that count, so hosts with different keys both pass an unchanged tree. Keys are rewritten only by a moved count or a seed, except step-ir's: its `--write-floors` writes an unmoved stale floor as its recount under this run's key, on the floor's build, since that recount is a whole count of another build (either line passes).
- replay-ir's counts race inside the worker, so a session's floors move only past a band (0.15% of its Ir, 0.05% of its calls); a line the file holds on the head's build within the band of a read stands for that read, and a gate's first `--write-floors` writes every line above the read at the read.
- Two landings that both move a floor: take the raise when one side is an accepted raise, else the lower count; the gate then sets it.

### Tags

- `just seed-floors` runs each gate with `--base <tag> --write-floors` and writes every floor at the tag's count and build, or the head's where it is lower or an accepted rise, whatever the file held, stale keys included. `--programs` cannot seed.
- `just pretag` runs each gate against the previous tag and fails a floor whose build is not on the tag's first-parent line up to HEAD, a floor on the tag's or the head's build that does not hold its count, and an accepted rise not raised, each naming `just seed-floors`.

## Size

`cargo xtask size` (`xtask/src/size.rs`) builds each shipped artifact for the head, the base and the last `v*` tag, the references in worktrees outside the checkout, each with its own recipe where its xtask has `size --head`. Budgets in `xtask/size-budget.txt` are read from the base. A reverted commit's `Size:` trailer counts for nothing, as its accept lines, `Fuel:` and `Durability-Accepted:` lines do for the Ir and durability gates; a trailer whose bytes are not a rise (`-100`, `+0`) covers no growth, and growth in a tree with uncommitted changes always fails. The `Size-Marks:` check names the trailer it wants when it fails.

## Durability

`cargo xtask durability` (`xtask/src/durability.rs`, `conformance/oracle.py --durability`) runs each case unparked, parked in one process (`parks`), parked with a snapshot at every stop (`snapshot`) and restored at every park (`restore`), and compares their reports, fuel and final-state digests (spec §13).

- **Restore chains.** At `5:50`, every case's `restore` chain saves each park to files and continues it in a new `mm` process (`mm resume`), so moving between processes stays covered. At the finer policies (`1:100`, `1:1000`, the short corpus's `1`) one `mm` process runs the chain (`mm exec --snapshot-every N --restore-in-process`): it hands the image and the host's side over in memory and restores each into a new `Engine`, after dropping the engine and session that wrote it. Nothing process-global carries session state: the engine's module cache and kept new-session VM belong to an `Engine`, and the remaining statics are constants, the build id, and feature-gated test hooks `mm` does not build. The native runs set `GLIBC_TUNABLES` so glibc's malloc reuses freed memory instead of faulting in fresh pages for each image. The `cross` chain alternates between native `mm` and wasm under wasmtime, so it stays one process per park.
- **Cross-target digests.** The cross-target modes (`cross`, `wasm`, `wasm-parks`, `wasm-snapshot`) may differ in `digest` in every case (`CROSS_DIGEST`): an image holds the bytes charged outside the arena as the target that wrote it counts them. `conformance/durability-results.txt` refuses a digest entry for those modes; their `fuel`, `report` and `refused` entries stay per case.
- **Results against the base.** The run at the default policy (`check`'s `durability` stage, `--base` as `check` was given it) reads the base's results file and fails on each entry the head adds or widens unless a commit since the base carries `Durability-Accepted: <file> <mode> <columns> <reason>` naming at least the added columns. `MM_DURABILITY_ACCEPT`, a line each, stands for those lines in a tree with uncommitted changes. Removing or narrowing an entry always passes.
- **Fuel against the base.** The same run takes each case's unparked fuel and compares it with the base's: the base's release `mm`, built with its own toolchain in a worktree outside the checkout, counts every case through the head's oracle (`--fuel-only`). The oracle shows every case to `mm` as one fixed path, `/durability/<case>` (`mm exec --as`), wherever its scratch directory is: a program spends fuel on its path's text (`pathlib` splitting `__file__`, `traceback` and `_mm.caller` copying the file name, `__file__` in a heap filled to its limit), so 36 of the 1,129 cases' fuel moved with the directory before [M]. Counts are cached in `target/durability/fuel/<inputs>.tsv`, keyed by a hash of the build inputs (`size.rs`'s), the oracle and each case; a clean head caches its own (no uncommitted change, no untracked file under the build inputs, and the tree's own `mm`, not `$MM`), so after it lands the next change's base is already counted. A move is judged only where the base has a count, so the gate prints how many of the head's cases the base counted, how many it ran but that failed there and how many it could not run. A case that failed on the base (a crash, a timeout) is listed as "uncounted on the base" and passes: the push that fixes it is not a fuel move. A case the base could not run fails the gate, named with the oracle's reason: its `mm` exited with its own status 2 (a flag it rejects, a case it cannot read; the oracle's `unrun`), the binary is missing, or the oracle printed no line for it. It prints the table of moves and fails on each move no `Fuel: <case> <base> <head> <cause>` line names with its numbers (`MM_FUEL_ACCEPT` stands for them in a dirty tree). Which moves are acceptable is the lead's rule (AGENTS.md, standing approvals); the gate checks only that each is named.

## Snapshots and `restack`

`cargo xtask restack` (`xtask/src/restack.rs`) cherry-picks a stack onto HEAD and blesses each commit whose images fail where the build id moved from HEAD's. It stops where blessing would keep HEAD's id (the commit changes what an image means, so a `SNAPSHOT_EPOCH` bump is missing; it brings a scenario blessed elsewhere; or it changes a scenario itself), and at a commit whose image moves while the build id does not; a person decides there between a bump and a re-bless, then runs `restack --resolved`. It copies each commit's author and committer, and its errors say what to mend.

## Checks outside `check`

- The idle-state census: `python3.14 conformance/codemode/real/idle_state.py --check` (`results/idle-state.md`).
- The cross-build carry gate: `python3.14 conformance/codemode/real/gate.py --carry --base v0.0.1 --check` (`results/carry.jsonl`).

`conformance/codemode/real/README.md` describes both.
