# Gates

How micro-monty's local gates run and judge a change. AGENTS.md has the rules an agent applies before it acts (tiers, Ir limits and accept lines, snapshot and size rules); this file has the mechanics behind them. The code in `xtask/src/` is the source of truth, and each gate's failure message names what it wants. Every gate is local: GitHub runs none.

## Commands

`just` wraps the common ones (`just --list`). The rest are `cargo xtask <task>`; `cargo xtask` with no task prints them all with their options.

- `native-ir`, `wasm-ir`, `v8-ir`, `replay-ir`: the Ir gates (below).
- `wasm-host`: the shipped mm-wasm guest on both targets against `crates/mm-wasm-host`'s release tests, in that separate workspace.
- `js-host`: `hosts/js`' tests on the default and bundle guests that `size --head` built, with `wasm-host`'s `mod-uuid` guest as the upgrade test's second build; node 23.6 or later, no `npm ci`. In the release gate, after both.
- `wasm-wall`: wasm wall time of `bench/*.py` against a base on wasmtime and V8. Advisory and not in `check`; run it alone on an idle machine.
- `gc-stress` and `difffuzz`: long runs before a tag.
- `parse-diff`: clippy and the parity test of `mm-parse` against the ruff oracle.
- `docs`: docs/user-guide.md's examples as doctests, and the published crates' rustdoc with warnings denied.
- `handoffs`: writes `xtask/handoff-sites.txt`, the `need_py()` hand-off sites; `handoffs --check` is in `check`.
- `shipped-mm [--target <t>]`: `mm` built as shipped, the binary native-ir measures.

## Shipped builds

`size`, `wasm`, `wasm-ir`, `v8-ir`, `wasm-host`, `native-ir`, `replay-ir` and `shipped-mm` build as shipped (AGENTS.md, spec §6). `shipped-cases` runs the own cases and Monty's corpus on the shipped `mm`. `musl` (Linux) does the same on `mm` shipped for `<arch>-unknown-linux-musl`, runs the worker's tests there, and runs the protocol suite again on the worker built as shipped. The step-time oracle (`tests/steps.rs`) is built fully as shipped, with std and libtest rebuilt and each test in its own process; a row over its limit prints `OVER`.

## How `check` runs

- Stages run at the same time where their order allows (`xtask/src/check.rs`). `mm`, `durability` and the workspace tests run at normal priority, the rest at `nice` 10. In the release gate the step oracle's wall-time half (`steps`, and on Linux `steps-musl` on musl's `malloc` and on mimalloc) runs last, with the machine to itself; the dev tier runs only its fuel half, when the change adds it. Each stage logs to `target/check/logs/<stage>.log`; the first failure stops the rest and prints the end of its log.
- Before any stage, `check` refuses a commit since the merge base whose author or committer email is not `54751288+N0xMare@users.noreply.github.com` (any name passes), or that carries an `Amp-Thread-ID` or `Co-authored-by` line. `restack` checks the same email.
- `check` prints the base and head it judged. `--base <rev>` measures from `rev` instead of `origin/main`: the tier's paths, size and the Ir gates. It refuses a `--base` that already holds HEAD when the tree is clean.
- `--ir-base <tag>` makes only the four Ir gates measure from a tag, for a floor seed that lands late (`cargo xtask check --release-gate --ir-base <tag>`); size and the tier's paths stay on `--base`.
- Durability parks the own cases and the corpus subset at `1:100` in the dev tier and at `1:1000` in the release gate, or in the dev tier when the change touches what an image holds.

### Dev tier

`DEV_STAGES` in `xtask/src/main.rs`: fmt, clippy, docs, the workspace tests, the feature builds, conformance natively, durability at `1:100`, `handoffs --check`, size, the golden images and native-ir (Linux).

`DEV_ADDS` adds the stages that guard the paths a change touches; `check` prints each with the path that added it. The groups:

- What an image holds (`mm-engine`'s and `mm-core`'s `snapshot.rs`, `mm-core/src/gc*`, `micro-monty/src/image.rs`, the golden images, `mm-compile/src/encode.rs`): `durability-cross` and durability at `1:1000`.
- An own case or its rows (`conformance/own/`, `conformance/durability-results.txt`): `durability-cross` on the cases the change names, each changed case that still exists and each case whose lines in the results file changed, one `durability --cross-target --filter` run apiece. Only that run judges an own case's cross-target rows, so a new case without them passes native durability.
- Dispatch, park state and the native operations with chunked-step rows, plus the copies and compares that take another path on musl (`mm-core`'s `heap.rs` and `string.rs`): the step oracle's fuel half (`steps-build`, `steps-fuel`).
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

`cargo xtask check --release-gate` runs every stage `check` defines, including those the dev tier leaves out: the timed step oracle (on musl too), memory probes, package, wasm-ir, v8-ir, replay-ir, the wasip1 runs, `durability-short` on the shipped native `mm`, wasm-host, js-host, codemode and the real replay. It runs Monty's corpus natively once, on the shipped `mm` (`shipped-cases`); `conformance-mm`, on the release-profile `mm`, is the dev tier's.

### Release gate on Linux: the split

After each push to main, the release gate runs split across four orbs; it judges the push as `cargo xtask check --release-gate` does on one machine, in about 30 minutes instead of 70. Stock `cargo xtask check --release-gate` stays the gate before a tag and wherever the four orbs cannot run.

Take `HEAD_SHA` and `BASE` from the push's after and before revisions (or use an explicit base). Use clean checkouts of `HEAD_SHA` with the same full history, tags, toolchain and effective Cargo build configuration; the pilot checks the checkout, the build identity and that `MM_IR_ACCEPT`, `MM_WASM_IR_ACCEPT`, `MM_V8_IR_ACCEPT` and `MM_BLESS` are unset. Add the same `--ir-base <rev>` to every command when the push needs one.

1. Start one `a1.3xlarge` orb (16 CPUs) for the untimed lane. In it, write the plan with `cargo xtask check --release-gate --base "$BASE" --pilot-plan "$RUN_ID" "$DIR/plan.json"`, using a fresh run ID and a directory outside the worktree. Copy that exact plan to three dedicated `a1.large` orbs (8 CPUs each) for the timed lanes.
2. In parallel, on each orb run `cargo xtask check --release-gate --base "$BASE" --pilot-run "$DIR/plan.json" "$DIR/$LANE.json" "$(jq -er --argjson i "$LANE" '.lanes[$i] | join(",")' "$DIR/plan.json")"`, with `LANE` `0` for untimed, `1` for glibc `steps`, `2` for musl malloc and `3` for musl mimalloc. Run nothing else on the timed orbs. Keep the command status and the `target/check/pilot-$RUN_ID/lane-$LANE/` logs, and collect the result even on failure.
3. Back on the untimed orb, collect the result files and run `cargo xtask check --release-gate --base "$BASE" --pilot-join "$DIR/plan.json" "$DIR"/{0,1,2,3}.json`. Its exit status is the gate's verdict; a missing or failed result, a mismatched build or a skipped step test fails the join.

## Ir gates

AGENTS.md has each gate's limits and the accept-line rule. The details of each count are in the module docs of `xtask/src/native_ir.rs`, `wasm_ir.rs`, `v8_ir.rs` and `replay_ir.rs`; the floors are in `floors.rs`, the accept lines in `accept.rs`.

- native-ir counts on the shipped native `mm` (`cargo xtask shipped-mm`), run with an empty environment from a fixed path. The base builds with its own toolchain and, when its xtask has `shipped-mm`, its own recipe. wasm-ir's other revisions build the same way, with `shipped-mm --target`.
- replay-ir runs the 160 recorded real sessions (`conformance/codemode/real`) on the replay worker built as shipped plus `--cfg mm_size_wasm`, so the wasm-only `optimize(size)` marks are on. `sessions` counts instructions outside glibc's allocator. Its counts are cached by the worker's hash in `target/replay-ir/cache`; prove written floors on a recount with the cache removed.

### Floors

- Each count's floor is the lowest it has been since the floors were seeded at the last `v*` tag, kept in `xtask/ir-floors/<gate>.txt` with the build that set it and its key (counting method, tools, host, program source). A rise is judged against the base and against the floor, so steps under a limit cannot add up and no gate keeps history.
- Floors bind upward only. A count below its floor passes with no file change, so a drop then a rise back to the old floor passes until the floors are next lowered, by `cargo xtask <gate> --write-floors` or by the tag's seed. A geomean (replay-ir: the median) against the floors takes each count's base value where it is below its floor, so a floor left above a drop is no headroom for other counts.
- A new count needs a line once, at or below its count. A written line names the build of the push's tip.
- A floor rises only to the head's count, with an accept line that covers the rise and is past a limit. An accepted geomean (replay-ir: median) past its limit raises the floor of every count in it that rose.
- A stale floor (another key) is recounted on its build and judged against the recount. The file keeps the base's line unless the head moves that count, so hosts with different keys both pass an unchanged tree. Keys are rewritten only by a moved count or a seed.
- replay-ir's counts race inside the worker, so a session's floors move only past a band (0.15% of its Ir, 0.05% of its calls); a line the file holds on the head's build within the band of a read stands for that read, and a gate's first `--write-floors` writes every line above the read at the read.
- Two landings that both move a floor: take the raise when one side is an accepted raise, else the lower count; the gate then sets it.

### Tags

- `just seed-floors` runs each gate with `--base <tag> --write-floors` and writes every floor at the tag's count and build, or the head's where it is lower or an accepted rise, whatever the file held, stale keys included. `--programs` cannot seed.
- `just pretag` runs each gate against the previous tag and fails a floor whose build is not on the tag's first-parent line up to HEAD, a floor on the tag's or the head's build that does not hold its count, and an accepted rise not raised, each naming `just seed-floors`.

## Size

`cargo xtask size` (`xtask/src/size.rs`) builds each shipped artifact for the head, the base and the last `v*` tag, the references in worktrees outside the checkout, each with its own recipe where its xtask has `size --head`. Budgets in `xtask/size-budget.txt` are read from the base. A reverted commit's `Size:` trailer counts for nothing, and growth in a tree with uncommitted changes always fails. The `Size-Marks:` check names the trailer it wants when it fails.

## Durability

`cargo xtask durability` (`xtask/src/durability.rs`, `conformance/oracle.py --durability`) runs each case unparked, parked in one process (`parks`), parked with a snapshot at every stop (`snapshot`) and restored at every park (`restore`), and compares their reports, fuel and final-state digests (spec §13).

- **Restore chains.** At `5:50`, every case's `restore` chain saves each park to files and continues it in a new `mm` process (`mm resume`), so moving between processes stays covered. At the finer policies (`1:100`, `1:1000`, the short corpus's `1`) one `mm` process runs the chain (`mm exec --snapshot-every N --restore-in-process`): it hands the image and the host's side over in memory and restores each into a new `Engine`, after dropping the engine and session that wrote it. Nothing process-global carries session state: the engine's module cache and kept new-session VM belong to an `Engine`, and the remaining statics are constants, the build id, and feature-gated test hooks `mm` does not build. The native runs set `GLIBC_TUNABLES` so glibc's malloc reuses freed memory instead of faulting in fresh pages for each image. The `cross` chain alternates between native `mm` and wasm under wasmtime, so it stays one process per park.
- **Cross-target digests.** The cross-target modes (`cross`, `wasm`, `wasm-parks`, `wasm-snapshot`) may differ in `digest` in every case (`CROSS_DIGEST`): an image holds the bytes charged outside the arena as the target that wrote it counts them. `conformance/durability-results.txt` refuses a digest entry for those modes; their `fuel`, `report` and `refused` entries stay per case.
- **Results against the base.** The run at the default policy (`check`'s `durability` stage, `--base` as `check` was given it) reads the base's results file and fails on each entry the head adds or widens unless a commit since the base carries `Durability-Accepted: <file> <mode> <columns> <reason>` naming at least the added columns. `MM_DURABILITY_ACCEPT`, a line each, stands for those lines in a tree with uncommitted changes. Removing or narrowing an entry always passes.
- **Fuel against the base.** The same run takes each case's unparked fuel and compares it with the base's: the base's release `mm`, built with its own toolchain in a worktree outside the checkout, counts every case through the head's oracle (`--fuel-only`). The oracle shows every case to `mm` as one fixed path, `/durability/<case>` (`mm exec --as`), wherever its scratch directory is: a program spends fuel on its path's text (`pathlib` splitting `__file__`, `traceback` and `_mm.caller` copying the file name, `__file__` in a heap filled to its limit), so 36 of the 1,129 cases' fuel moved with the directory before [M]. Counts are cached in `target/durability/fuel/<inputs>.tsv`, keyed by a hash of the build inputs (`size.rs`'s), the oracle and each case; a clean head caches its own, so after it lands the next change's base is already counted. A move is judged only where the base has a count, so the gate prints how many of the head's cases the base counted, how many it ran but that failed there and how many it could not run. A case that failed on the base (a crash, a timeout) is listed as "uncounted on the base" and passes: the push that fixes it is not a fuel move. A case the base could not run fails the gate, named with the oracle's reason: its `mm` exited with its own status 2 (a flag it rejects, a case it cannot read; the oracle's `unrun`), the binary is missing, or the oracle printed no line for it. It prints the table of moves and fails on each move no `Fuel: <case> <base> <head> <cause>` line names with its numbers (`MM_FUEL_ACCEPT` stands for them in a dirty tree). Which moves are acceptable is the lead's rule (AGENTS.md, standing approvals); the gate checks only that each is named.

## Snapshots and `restack`

`cargo xtask restack` (`xtask/src/restack.rs`) cherry-picks a stack onto HEAD and blesses each commit whose images fail where the build id moved from HEAD's. It stops where blessing would keep HEAD's id (the commit changes what an image means, so a `SNAPSHOT_EPOCH` bump is missing; it brings a scenario blessed elsewhere; or it changes a scenario itself), and at a commit whose image moves while the build id does not; a person decides there between a bump and a re-bless, then runs `restack --resolved`. It copies each commit's author and committer, and its errors say what to mend.

## Checks outside `check`

- The idle-state census: `python3.14 conformance/codemode/real/idle_state.py --check` (`results/idle-state.md`).
- The cross-build carry gate: `python3.14 conformance/codemode/real/gate.py --carry --base v0.0.1 --check` (`results/carry.jsonl`).

`conformance/codemode/real/README.md` describes both.
