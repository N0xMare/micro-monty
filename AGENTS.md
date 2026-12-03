This repo is **micro-monty**, a small, fast, durable Python 3.14 subset engine in safe Rust for code mode: agents that call tools by writing Python cells. It has no ambient I/O; every effect is a host call, and memory, fuel, recursion and output are bounded per session. A cell can stop at any safepoint, at any call depth, and continue later in the same process or from a snapshot in another process or target (native, `wasm32-wasip1`, `wasm32-unknown-unknown`). The engine crates (`mm-core`, `mm-compile`, `mm-parse`, `mm-engine`, `mm-stdlib`) are `no_std` and published, pinned to each other, under the `micro-monty` facade; `mm-cli` (the `mm` binary), `mm-cell-worker`, the mm-wasm crates and `hosts/js` embed it. Conformance is checked against CPython 3.14.7 on Monty's corpus (`conformance/monty`, do not edit), own cases (`conformance/own`), code-mode workloads and recorded agent sessions.

## First reading

1. docs/spec.md
2. docs/user-guide.md
3. The READMEs next to the tool you run (`conformance/`, `conformance/codemode/`, `bench/`, `hosts/js/`)

Load further docs only when changing the normative behavior they describe. docs/gates.md explains how each gate works and judges; read it when a gate fails or you change one.

## Dev

`.agents/setup` installs the pinned toolchain and every tool the gates use; `PYTHON` overrides `python3.14`, the CPython oracle. Work and push on `main` unless told otherwise.

```text
just build               cargo build of the workspace
just test [args]         the workspace's tests (debug)
just fmt                 format every crate
just lint                rustfmt --check and clippy with warnings denied
just check               the dev tier, before a push (logs in target/check/logs/)
just release-gate        every stage: main's tip after pushes, and before a tag
just conformance [args]  Monty's corpus on mm vs conformance/results (`--filter X`)
just durability [args]   every passing case parked, snapshotted, restored: reports, fuel and final-state digests vs conformance/durability-results.txt
just wasm                the facade on both wasm targets, round trip under wasmtime
just size                the shipped builds against the base, the release and its budget
just bench [args]        bench checksums on CPython and mm (`--reps N` for timings)
just pretag [base]       the pre-tag checklist against the previous `v*` tag
just pretag-one [base]   the same checklist in one release gate run (`--ir-base`): compared once with pretag at the next tag, then it replaces it
just seed-floors [tag]   the Ir floors seeded from the tag's counts: the first commit after a tag
just release-dry-run     release.yml dispatched on GitHub, no release (after pretag; it runs on GitHub, so only with the owner's go)
```

`just --list` shows the rest; gates without a recipe are `cargo xtask` commands, which `cargo xtask` with no task lists.

"Shipped" means built as embedders ship it (spec §6): std rebuilt with `-Cpanic=immediate-abort` (`RUSTC_BOOTSTRAP=1` on the pinned stable) and `--cfg mm_shipped`, which turns on `#[optimize(size)]` through `cfg_attr(mm_shipped, …)`. Size, the Ir gates and the wasm gates measure shipped builds.

## Tiers

- **Dev tier**: `cargo xtask check` before every push to main, rebased onto the latest main. It runs a fixed set of stages plus the stages that guard the paths the change touches, and runs the whole release gate by itself when the change touches what no dev stage judges (the shipped recipe, the release-gate-only gates, the toolchain, `Cargo.lock`, `.cargo/`, a `[profile.*]` line or an `optimize` mark); it prints which and why. Some such changes it cannot see; docs/gates.md lists them, and they need `--release-gate` by hand. A lane runs `cargo xtask check --dev-only`, which never escalates: the split gate on main's tip is its release gate.
- Gate a stack whose parent is not on main yet with `--base <parent>`, and push it once the parent is main.
- A facade API or snapshot format change also needs `cargo xtask wasm-host`.
- **Release gate**: `cargo xtask check --release-gate`, every stage. It runs on main's tip after each push, in the background (on Linux split across two orbs, docs/gates.md), and before every tag. Main may be pushed on the dev tier; a release-gate failure on main is fixed or reverted in the next push, before anything else lands.
- **Before a tag**: `just pretag` (at the next tag, also `just pretag-one` once, to compare before it replaces `pretag`) and the long runs (`gc-stress`, `difffuzz`, the fuzz targets, the correctness sweeps). The first commit after a tag is `just seed-floors`.

## Ir gates

Instruction counts on Linux, judged against the base and against each count's floor, the lowest it has been since the last `v*` tag (`xtask/ir-floors/<gate>.txt`; docs/gates.md has the floor mechanics). Drops always pass. A rise fails past these limits:

- `native-ir` (both tiers; the gated count `bench/callgrind.py` prints first, on the shipped native `mm`): a program +0.5%, `startup` +300 instructions.
- `wasm-ir` (release gate; the shipped wasip1 `mm` under wasmtime): a program +1.0%, the geomean +0.5%, `startup` +300 instructions.
- `v8-ir` (release gate; V8's generated code on both `wasm32-unknown-unknown` guests): a program +0.5%, a guest's geomean +0.3%.
- `replay-ir` (release gate; the recorded real sessions on the replay worker): a session +0.5%, the sessions' median ratio +0.3% (`sessions`), a session's allocator calls +0.5% (`sessions-calls`), and any session that diverged on the head only.
- `step-ir` (release gate; each bounded `tests/steps.rs` row's largest step (first, most fuel, last, and the collector's mark, end and sweep steps; rows that charge under a fuel slice a step also without fuel), restored from a snapshot, on glibc, musl and mimalloc; against its floor only): a row past both +1.0% and +10,000 instructions (the 10,000 absorbs mimalloc's randomized mappings, up to 378 Ir between runs [M], and is microseconds against the bound; mimalloc counts with `MIMALLOC_PURGE_DELAY=-1`, as its clocked purges followed wall time). It judges the step bound per push; the timed oracle judges the 50 ms itself at `just pretag`.

An intended rise says why in its commit, with the table, and carries an accept line `<Prefix> <names> <ceiling> <reason>`: `Native-IR-Accepted:` (native-ir and replay-ir), `Wasm-IR-Accepted:`, `V8-IR-Accepted:` or `Step-IR-Accepted:` (rows as `<libc>/<hash>`), such as `Native-IR-Accepted: dict,startup 1.006 <reason>`. It passes only the names it lists (programs, `geomean`, `sessions` or `sessions-calls`; v8-ir may put `plain/` or `bundle/` before one) up to the ceiling ratio, and raises only their floors. `MM_IR_ACCEPT`, `MM_WASM_IR_ACCEPT`, `MM_V8_IR_ACCEPT` and `MM_STEP_IR_ACCEPT` with the same text stand for the line in an uncommitted tree only.

- A commit that expects a wasm-ir, v8-ir, replay-ir or step-ir rise runs that gate by hand first, for its accept line and floor.
- When you report native-ir, report the whole-process count `bench/callgrind.py` prints second too.

## Snapshots

- Keep code that writes or reads an image in the codec files (`micro-monty/src/image.rs`, `mm-engine/src/snapshot.rs`, `mm-core/src/snapshot.rs`, `mm-compile/src/encode.rs`). Images restore only on the build that wrote them.
- Bump `SNAPSHOT_EPOCH` when another function body changes what an image holds or means (spec §9.3).
- Every commit that moves the build id re-blesses the golden images in that commit, not only a stack's tip: `MM_BLESS=1 cargo test --release --locked -p micro-monty --test golden`. Under one id a later commit's images must continue as an earlier one's did, which catches a change of meaning that does not move the id.
- Rebase or assemble a stack with `cargo xtask restack <commits>`: it blesses each commit that moves the id and stops where a person must decide between a `SNAPSHOT_EPOCH` bump and a re-bless; `restack --resolved <commit> <rest>...` finishes the pick it stopped at.

## Size

- `cargo xtask size` compares each shipped artifact with the base and the last `v*` tag. A rise past the base needs a trailer `Size: <artifact> <±bytes> <why>` in the commit that makes it; the gate judges the measured net change of the push, not the trailers' sum, so an intended rise lands in its own push.
- A rise past the tag must fit that release's budget in `xtask/size-budget.txt`. Only the owner adds budget lines, and one lands before the growth it allows.
- A commit that adds `optimize(size)` marks under `crates/` (a mark moved to another function or given another condition counts as added) carries `Size-Marks: <n> added, <run> run by an Ir workload (<how>)`, `<run>` at least 1, or 0 when every mark is on a cold error path no Ir workload runs and `<how>` starts with `cold`.
- A mark on for wasm only is `cfg_attr(all(mm_shipped, any(target_arch = "wasm32", mm_size_wasm)), optimize(size))`, so replay-ir counts it.
- `xtask/size-ceilings.txt` is history; do not write ceiling lines.

## Results

- Results that move on purpose are rerun and committed: `conformance/results/` (`cargo xtask conformance`), and `conformance/codemode/real/results/gate.jsonl` with a `why`.
- `conformance/durability-results.txt` is recorded once per push, on the stack's tip (`cargo xtask durability --record`, then `--cross-target --record`). A `report` or `fuel` difference is a bug and is not recorded. The cross-target modes may differ in `digest` in every case, so the file holds no digest entry for them.
- The durability gate compares the head's results file and each case's unparked fuel with the base's: an entry a commit adds or widens needs `Durability-Accepted: <file> <mode> <columns> <reason>` in that commit, and every fuel move a `Fuel: <case> <base> <head> <cause>` line (docs/gates.md).
- The idle-state census and the carry gate are not in `check`; docs/gates.md says how to run them.

## Working agreements

- No backwards compatibility (0.0.x): delete obsolete paths; no shims, fallbacks or migrations. An mm-wasm ABI change bumps `ABI_VERSION` with `mm-wasm-host` and `hosts/js` in the same change.
- Simplest design that fits the current architecture, grown in layers; never trade a working engine for unfinished complexity.
- Narrowest visibility, small modules, explicit data flow, enums for states, typed errors; no pass-through helpers.
- Reuse what is in the tree. Engine crates take no new dependency, serde or cross-crate generics unless it wins on size.
- Parse and render at the product boundary; core types stay neutral.
- Comments state invariants and tradeoffs. Keep docs/spec.md and docs/user-guide.md in step with behavior.
- Tests are deterministic and externally meaningful: own cases against CPython, step rows, durability.
- No credentials or unsanitized recordings in the tree; no `unsafe` outside spec §5.
- Label numbers [M] measured, [S] sourced, [E] estimated.
- Do not modify Monty's corpus or the agent harness.

## Standing approvals

The lead approves these without asking the owner and lists each in its next digest (commit, rule, numbers); a change that misses any condition goes to the owner.

- **Fuel moves on existing cases**: no report, output, exception or `refused` outcome moves; every move has a traced cause, proved by a counted event or by a revert; each rise is at most max(2%, 5 units) of the case's fuel and each drop at most max(5%, 20 units); at most 20 cases move in the stack. The commit carries one `Fuel:` trailer line per moved case with base, head and cause.
- **`conformance/durability-results.txt`**: removing or narrowing an entry that a change makes exact.
- **`SNAPSHOT_EPOCH` bump**: the change alters what an image holds or means, the build id moves, the golden images are re-blessed in the same commit, `ABI_VERSION` does not change, and the commit names the image field or meaning that changed.
- **Size**, per stack on the net change, within the release budget, with `Size:` trailers: correctness fixes (CPython conformance, memory accounting, restore safety, a crash or a hang) up to +1,000 B per wasm guest and +1,500 B native hello; speed and size work with a measured gain up to +500 B per wasm guest and +750 B native hello. These pause when less than 10 KiB of a budget line is left.
- **Tests pinned at a limit**: moving a memory- or step-limit test off a size edge when every assertion stays, the test passes on base and head at the new limit, the new limit sits well inside a zone where both agree, and the sweep tables are in the commit message.
- **Batched gating**: a stack joins a batch only after its own dev tier passes; at most 4 stacks per batch and at most one that moves an Ir floor; on a failure, evict the stack that owns the failing stage's paths, then bisect.

Always the owner's call:

- Any report, output or exception change on an existing case, and a new documented difference from CPython.
- A design tradeoff between approaches.
- An `ABI_VERSION` change.
- A budget line, and any Ir accept line.
- A change to a locked decision or to a gate's limits.
- Retiring the timed step orbs.
- Any new `fuel`, `refused` or `report` entry, or any native-mode entry, in `conformance/durability-results.txt`.
- Fuel or size that misses the conditions above.

## Locked (do not re-litigate)

- No `unsafe`: the workspace forbids it. The spec §5 exceptions are the mm-wasm guest's import block, `mm-wasm-alloc` (temporary) and the `mm-cell-worker` binary's seccomp FFI; a new one needs a spec change.
- One dispatch loop on the Rust stack: builtins that can reach user code hand off to prelude bytecode, never a nested `run`, so a cell can pause anywhere.
- Every guest-reachable error is a Python exception, never a panic, and every Rust recursion is iterative or depth-counted (`RecursionError`).
- Native steps are bounded: about 50 ms between safepoints at the default limits and with any fuel limit set (`tests/steps.rs`, timed on shipped codegen).
- CPython 3.14 is the oracle.
- No serde or new engine dependency unless it wins on size.
