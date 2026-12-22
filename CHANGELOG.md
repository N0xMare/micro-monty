# Changelog

micro-monty's releases. Versions are `0.0.x` until 0.1: Cargo treats every
`0.0.x` as incompatible with the next, so each release may change any API,
and a snapshot restores only on a build with the build id that wrote it
(docs/user-guide.md, "Upgrading: drain old builds"); each release lists its
build ids. Numbers are labelled [M] measured, as in the rest of the
repository. The 0.0.1 entry stays as published: the docs it cites
(docs/sdk.md, docs/research) are those of the `v0.0.1` tag, and its commit
hashes are pre-release history, kept in the private archive
`N0xMare/micro-monty-archive` (branch `history-0.0.1`).

## 0.0.6 (2026-12-21)

The sixth release, from `c482ee9`: comprehensive hardening across logical
state, ABI v6 state exports, regex/MT19937 step bounds, GC and scheduler
scratch, and native OOM accounting; CPython `3.14.11` parity and
`bytearray` completion; non-ABI-breaking JS/Wasm host ergonomics (`drive()`,
unified async `workerd`, shared Rust Wasm runtimes); engine modularization
(`builtins.rs` split into 14 modules, cold float/byte natives in
`mm-natives`); and faster IR/wall performance across native, Wasmtime, V8,
and real agent sessions (`wasm-ir` 0.9960×, `v8-ir` 0.9980×, `replay-ir`
−3.29% allocator calls, Wasmtime wall time 0.972× [M]). Every API may have
changed since 0.0.5, and images written by 0.0.5 do not restore: the build
ids below are new.

### Build ids

A snapshot restores only on a build with the id that wrote it [M, on
the release commit, `micro-monty`'s `build_id` example and `mm version`]:

- `e154e1bc80bb3ec0ec0718fc62e805c052aa413eb5074e2e8173c2a86915ef75`: the
  facade's default features: an embedding with no opt-in module, the shipped
  `mm_wasm_guest` and `mm_wasm_guest_bundle`, and `mm-cell-worker` built on
  its own.
- `91df55809b0c4e934039d87c9a6b0f2470003afc16f3c97574b4371de65a1a83`: with
  `mod-uuid`, `mod-unicodedata`, `mod-html-entities` and `mod-ast`, as `mm`
  (native and `wasm32-wasip1`) builds it, and any binary built together with
  `mm`.
- `9afbcea7c98c6f352adc132d1815a759c7a3876114d5d34837bbf09effdfb616`: the
  facade with `default-features = false` and the `codemode` preset, as
  `mm_wasm_guest_codemode` and `mm_wasm_guest_codemode_bundle` build it.

### Published crates and packages

Seven Rust crates on crates.io, at 0.0.6 and pinning each other with
`=0.0.6`: `micro-monty`, `mm-core`, `mm-compile`, `mm-parse`, `mm-engine`,
`mm-natives` and `mm-stdlib`. Still not published on crates.io: `mm-cli`,
`mm-cell-worker`, `mm-wasm-abi`, `mm-wasm-guest`, `mm-wasm-host` and
`mm-wasm-alloc`. The GitHub release attaches all five native binary
archives, all four `mm-wasm` ABI v6 guests (default, bundle, codemode, and
codemode-bundle), and the `@micro-monty/wasm` 0.0.6 npm tarball (`hosts/js`,
published publicly under `@micro-monty/wasm`).

### Added

- **JS & Rust Wasm host ergonomics (ABI v6, non-breaking):**
  - `@micro-monty/wasm`: added `drive(session, options)` for continuing
    stopped/restored cells, runtime-clock driving and fuel accounting across
    stops, reservation cleanup on rejected resumes, unified async
    `createRuntime()` alongside `createRuntimeSync()` in `workerd`, and
    error-payload memory reservation.
  - `mm-wasm-host`: added shared Rust Wasm runtime support across sessions
    and bounded `export_state` working memory (`#[non_exhaustive] StateExport`).
- **`bytearray` API completion:** full `bytearray` support across `re`
  (bytes-pattern subjects), `hashlib`, `json.loads`, and bytes methods.
- **Benchmarks & fuzzing:** added `bench/re.py`, repaired post-0.0.5 fuzz
  harnesses, and added `re_bytecode` and `MMSTATE` memory metering.

### Changed

- **CPython `3.14.11` alignment:** updated `sys.version_info` to
  `(3, 14, 11, 'final', 0)` and `sys.hexversion` to `0x030E_0BF0`; aligned
  float precision bounds, nonfinite percent formatting, descriptor deletion,
  slice ordering, empty `dict` subclass JSON dumps, inplace repeat identity,
  `add_note` with `str` subclasses, `traceback` caret formatting, and
  report-only dict-key hints with CPython 3.14.11 (`512/568` CPython-scored
  Monty corpus cases, `+2` vs 0.0.5 [M]).
- **Engine structure & stdlib identity:** split `builtins.rs` (7,553 LoC)
  into 14 focused modules under `crates/mm-engine/src/builtins/`; sectioned
  `snapshot.rs`; moved cold float/byte natives (`numtext.rs`, `bytesmod.rs`)
  into `mm-natives` (`opt-level = "z"`); widened stdlib feature identity to
  128 bits; trimmed `mod-traceback` and `mod-collections-abc` from the
  `codemode` preset (saving `199,693 B` vs default guest [M]); guarded
  optional `unicodedata` in `codecs.py`.
- **Hot-path & GC speed:** preserved live inline caches across GC (with
  shape-only compaction invalidation); replaced native 4-word SWAR
  `bitmap_popcount` with an 8-word Harley-Seal carry-save adder tree;
  eliminated heap allocations in `exc::levenshtein`, `excmod::dict_key`,
  and source prefix scanning; tightened bytecode/pack decoding in
  `mm-compile`; pinned `mm-cell-worker` to `plakous-cell = "=0.0.4"` from
  crates.io.

### Fixed

- Contained logical-state panics and bounded `MMSTATE` decode and
  `export_state` working memory allocations.
- Bounded scheduler and GC mark scratch, preserved sealed setups, guarded
  format nesting, bounded regex register files/scans/slice budgets, chunked
  large-key MT19937 seeding (`random._mt_chunk`), admitted native scratch
  buffers before side effects, reused heap space on bigint imports,
  preserved native OOM accounting, checked entropy before allocation, and
  charged `os.urandom` fuel once.
- Fixed standalone CPython 3.14.11 `conformance_own` portability, TZDIR /
  `/etc/zoneinfo` fallback, and platform/xtask checks (dropped obsolete
  email and `mm_size_wasm` cfg checks).

### Measured at release [M]

On the release commit (`c482ee9` + version bump, Rust 1.100.0, binaryen
133, Linux x86_64):

- **Shipped sizes (`cargo xtask size`) vs 0.0.5:** `hello.wasm`
  2,092,669 B (+19,528), native `hello` 2,267,352 B (+22,048),
  `mm_wasm_guest.wasm` 2,179,848 B (+19,341; 1,126,090 B gzip-9 /
  967,336 B brotli-11), `mm_wasm_guest_bundle.wasm` 2,180,903 B (+19,362),
  `mm_wasm_guest_codemode.wasm` 1,980,155 B (+10,224), and
  `mm_wasm_guest_codemode_bundle.wasm` 1,980,793 B (+10,254; 932,462 B
  gzip-9 / 779,051 B brotli-11, −1,361 B brotli-11 vs 0.0.5).
- **Instruction counts & wall time vs 0.0.5:** `native-ir` 17/17 passing
  (`exceptions` 0.9747×, `fmt` 0.9821×, `startup` +86 Ir); `wasm-ir`
  0.9960× geomean (`startup` −1,216 Ir, `exceptions` 0.9770×, `sort`
  0.9858×); `v8-ir` 0.9981× plain / 0.9980× bundle geomean; `replay-ir`
  0.9988× Ir without allocator, 0.9671× allocator calls (−3.29%, 0/159
  regressions); advisory `wasm-wall` Wasmtime geomean 0.972× (`floats`
  0.857×, `generators` 0.932×), V8 geomean 0.996× plain / 1.003× bundle;
  `step-ir` 1,425/1,425 passing on `c482ee9` (version bump shifted 3
  musl/mimalloc crate-hash rows `#181`/`#467`, glibc 1.0000×); uncapped
  timed 50 ms step oracle **12/12 passing** across glibc, musl malloc and
  musl mimalloc.
- **Conformance, durability & long runs:** 512/568 CPython-scored Monty
  corpus cases (100% of supported features; all 56 remaining are explicitly
  omitted or documented in `docs/user-guide.md`), 66/69 runnable host
  cases, 495/495 own cases, 1,793/1,793 `codemode` check, 3,055/3,055
  `overflow-wasip1`, 2,841/2,841 recorded real cells across 160 sessions,
  1,764/1,764 native durability runs (217,117 parks; 2,453/2,453 at
  `--record`, 990/990 cross-target), `gc-stress --minor` 11/11, `carry`
  (`v0.0.1 → 0.0.6`) 1,136/1,136 cells exact, `cargo deny` clean across all
  3 lockfiles, `mm-wasm-host` 48/48, `@micro-monty/wasm` 220/220, and
  `mm-cell-worker` (musl + seccomp) 35/35.

### Known issues

- Carries forward the standing 0.0.5 known issues (cross-target
  code-reclamation debt in images, class-syntax `TypedDict` qualifiers,
  `__index__` deprecation warnings, OOM retries inside exception formatting
  / plain `with` exit, `strptime` Python fallback step bound, read-only
  `sys.modules`, `type` reflection omissions, `typing._ProtocolMeta(type)`
  to avoid loading `abc.py` on `import typing`, and the documented CPython
  differences in `docs/user-guide.md`).
- `fuzz/difffuzz`'s program generator still emits syntax and methods
  trimmed in 0.0.5 (`match`, `ExceptionGroup`, `StopAsyncIteration`,
  `str.swapcase`, `math.comb`, `float.fromhex`, etc.).

## 0.0.5 (2026-12-07)

The fifth release, from `f091974`: empirical code-mode trim (−169 to
−186 KiB across every shipped artifact vs 0.0.4 [M]), young-segment and
sealed-setup minor GC, `SessionTemplate` CoW `Arc<CodeObj>` forking,
`mm-natives` split, ABI v6 (4-export `mm_call`, direct wire streaming,
zero-copy `DIRECT_VIEWS` + `OP_RESERVE_*`, fallible `mm_input` OOM),
canonical build-independent idle logical snapshots (`MMSTATE\0\x01`),
and `@micro-monty/wasm` npm packaging. Every API may have changed since
0.0.4, and images written by 0.0.4 do not restore: the build ids below
are new.

### Build ids

A snapshot restores only on a build with the id that wrote it [M, on
the release commit, `micro-monty`'s `build_id` example and `mm
version`]:

- `fe58f0b827181280d558d9fde5426c821034f1810316800d7e79768cd806ac61`: the facade's default features: an embedding with no
  opt-in module, the shipped `mm_wasm_guest` and `mm_wasm_guest_bundle`,
  and `mm-cell-worker` built on its own.
- `49b3ea71aa70b61d172b83068c7a9a77b7ae9c69dd5f5a391aed98d9fb334bac`: with `mod-uuid`, `mod-unicodedata`, `mod-html-entities`
  and `mod-ast`, as `mm` (native and `wasm32-wasip1`) builds it, and any
  binary built together with `mm`.
- `363e45d96055337933c83b66f257b0c472798037753d2c91d3d5340bbb935510`: the facade with `default-features = false` and the
  `codemode` preset, as `mm_wasm_guest_codemode` and
  `mm_wasm_guest_codemode_bundle` build it.

### Published crates and packages

Seven Rust crates on crates.io, at 0.0.5 and pinning each other with
`=0.0.5`: `micro-monty`, `mm-core`, `mm-compile`, `mm-parse`,
`mm-engine`, `mm-natives` (new in 0.0.5) and `mm-stdlib`. Still not
published on crates.io: `mm-cli`, `mm-cell-worker`, `mm-wasm-abi`,
`mm-wasm-guest`, `mm-wasm-host` and `mm-wasm-alloc`. The GitHub release
also attaches all four `mm-wasm` ABI v6 guests (default, bundle,
codemode, and the new `mm_wasm_guest_codemode_bundle`) plus the
`@micro-monty/wasm` 0.0.5 npm tarball (`hosts/js`, published publicly
under `@micro-monty/wasm`).

### Added

- **Build-independent idle logical snapshots (`MMSTATE\0\x01`):**
  `Session::export_state` / `Session::import_state` (and ABI v6 guest
  ops) serialize canonical idle session globals across engine upgrades
  with cycle/sharing preservation, `slice`, `datetime.*`, and `Decimal`,
  plus rollback atomicity on error and tight limits (`logical_state`
  fuzz target and deterministic test suite).
- **`mm-wasm` ABI v6 (`ABI_VERSION = 6`):** 4-export `mm_call`
  dispatcher, direct wire streaming without intermediate copies,
  opt-in zero-copy `STR_VIEW` / `BYTES_VIEW` (`DIRECT_VIEWS`) and
  `OP_RESERVE_*`, fallible `mm_input` OOM reporting, mid-native
  `park_poll` across regex/bytes/str kernels, and `wasm_wire_v6` fuzz
  target.
- **Young-segment and sealed-setup minor GC (`mm-core`):** seals
  post-setup live segments so per-turn collections scan only newly
  allocated young segments and dirty remembered-set cards, cutting
  24 MiB setup-churn worst-step latency by 36.6× (`18.65 ms → 0.51 ms`
  [M]).
- **`SessionTemplate` CoW `Arc<CodeObj>` forking & `reset_to`:**
  captures post-restore idle VMs with copy-on-write code reclamation and
  cross-limit retargeting, promoting on first reuse so SDK session
  replays cut allocator calls by 33% vs 0.0.4 [M].
- **New `codemode-shell` and `codemode-ptc` presets &
  `mm_wasm_guest_codemode_bundle.wasm`:** decoupled transitive stdlib
  dependencies (`collections` no longer pulls `collections.abc`, `abc`
  or `heapq`) and added the `codemode` + `host-bundle` guest packaged
  inside `@micro-monty/wasm`.
- **Agent ergonomics:** host-driven `asyncio.sleep`, sync-by-default JS
  tool wrappers and `yieldTimeMs` in `@micro-monty/wasm`, JS-ism hints,
  and multi-runtime entrypoints (`workerd`, `browser`, Node/Deno/Bun,
  and runtime-agnostic `./core` + `./guest.wasm`).

### Changed

- **Engine architecture:** partitioned `struct Vm` into 8 inline
  sub-structs; extracted 12 cold stdlib/math native modules and cold
  exception rendering into `mm-natives` (`opt-level = "z"`); replaced
  Python `host_defs` codegen with native `HostClass` and
  `HostException`; replaced ad-hoc snapshot verification with a
  declarative 44-tag `ObjSchema`; unified expression parsing onto the
  Pratt path and reduced the Wasm stack to 256 KiB; compiled
  `mm-wasm-guest` export bodies at `opt-level = "z"`.
- **Compression & speed:** 2-context Huffman coding on `s1` INDEX and
  packed shared string pool; single-loop generator folds; fast paths for
  `floats`, `fmt`, `interp`, `held`, `json::move_text`
  (`append_bytes_from`), `strmeth::ascii_map`, `bitmap_popcount`
  (4-word native SWAR), `grow_interned`, and outer-loop
  `step_slice_limit` bounds across chunked native loops.
- **Empirical code-mode subset trim (breaking vs 0.0.4):** removed
  `match`/`case` statements, `complex` numbers and `cmath`, 17 esoteric
  `math`/`libm` functions and `bytes %`, `try*`/`ExceptionGroup` and
  `async for`/async generators, unused `bytes`/`str` methods
  (`swapcase`, `title`, `istitle`, `isnumeric`, `isprintable`,
  `bytes.center`/`expandtabs`/`maketrans`/`removeprefix`, etc.),
  `utf-32` codec, and `float.hex`/`fromhex`.

### Fixed

- Hardened sealed intern-table growth, ABI v6 wire/reserve/host/reset
  edge cases, and Pratt parser stack bounds.
- Updated yanked `pin-project-lite` (`0.2.17 → 0.2.19`) and vulnerable
  `wasmtime` (`50.0.3 → 50.0.4`, RUSTSEC-2026-0646..0648) across all
  three lockfiles (`cargo deny --all-features check` passes all three).
- Fixed Linux cross-mount `ETXTBSY` races in `xtask/src/step_ir.rs`,
  cross-host duplicate-recount jitter in `xtask/src/floors.rs` +
  `xtask/src/wasm_ir.rs`, and the removed `complex` reference in
  `conformance/codemode/real/idle_state.py`.

### Measured at release [M]

On the release commit (`f091974` + version bump, Rust 1.100.0, binaryen
133, Linux x86_64):

- **Shipped sizes (`cargo xtask size`) vs 0.0.4:** `hello.wasm`
  2,073,141 B (−174,280), native `hello` 2,245,304 B (−169,344),
  `mm_wasm_guest.wasm` 2,160,507 B (−185,748; 1,116,533 B gzip-9 /
  959,701 B brotli-11), `mm_wasm_guest_bundle.wasm` 2,161,541 B
  (−183,985), `mm_wasm_guest_codemode.wasm` 1,969,931 B (−171,755), and
  new `mm_wasm_guest_codemode_bundle.wasm` 1,970,539 B (932,528 B
  gzip-9 / 780,412 B brotli-11).
- **Instruction counts vs 0.0.4 (zero Ir accept lines):** `wasm-ir`
  0.8805× geomean (`startup` −30,829); `v8-ir` 0.8897× plain / 0.8898×
  bundle geomean; `replay-ir` 0.9687× Ir without allocator, 0.9034×
  median, 0.6673× allocator calls (0/159 regressions); `native-ir`
  `floats` 0.4974×, `generators` 0.6407×, `fmt` 0.8188×, `held` 0.8553×,
  `interp` 0.9304×, `startup` −14,920; `step-ir` 1,424/1,424 bounded
  rows passing across glibc, musl and mimalloc; uncapped timed step
  oracle 12/12 passing across glibc, musl malloc and musl mimalloc.
- **Conformance & durability:** 510 of 568 CPython-scored Monty corpus
  cases (`conformance/results/micro-monty.md`; the 40-case drop from
  0.0.4's 550 is the intentional trim of `match`, `complex`, and unused
  `math`/`bytes`/`str`/`codecs` features), 66 of 69 scored host cases,
  495/495 own cases, 1,722/1,722 synthetic code-mode solutions,
  2,841/2,841 recorded cells across 160 real sessions, 1,761/1,761
  native durability runs (0 fuel moves), `idle_state` unchanged, and
  `carry` (`v0.0.1 → 0.0.5`) 1,136/1,136 cells exact.

### Known issues

- Carries forward the standing 0.0.4 known issues below that apply to
  the 0.0.5 subset (cross-target code-reclamation debt in images,
  class-syntax `TypedDict` qualifiers, `__index__` deprecation warnings,
  OOM retries inside exception formatting / plain `with` exit,
  `strptime` Python fallback step bound, read-only `sys.modules`,
  `type` reflection omissions, and the documented CPython differences in
  `docs/user-guide.md`).
- `fuzz/difffuzz`'s program generator still emits syntax and methods
  trimmed in 0.0.5 (`match`, `ExceptionGroup`, `str.swapcase`,
  `math.comb`, `float.fromhex`, etc.).

## 0.0.4 (2026-12-04)

The fourth release, from `a29c5a2` and the commits of its landing
before this one: the reset, bindings and checked-restore stack with its
native steps, the `mm-cell-worker` Cancel fix (HB-01) and the zip stack
(this entry as of 2026-12-04). Every API may have changed since 0.0.3,
and images written by 0.0.3 do not restore: the build ids below are new.

### Build ids

A snapshot restores only on a build with the id that wrote it [M, on
the release commit, `micro-monty`'s `build_id` example and `mm
version`]:

- `bd41f6a3a57c864c6e8a9fbc3dec32e9de4861fcd2409184e3e59717c76480f7`: the facade's default features: an embedding with no
  opt-in module, the shipped mm-wasm guest and the bundle guest, and
  `mm-cell-worker` built on its own.
- `1ea375f51790c27f7c5ab70bba76b08af5f69ad2dd09aa3d8441b4f35321079c`: with `mod-uuid`, `mod-unicodedata`, `mod-html-entities`
  and `mod-ast`, as `mm` (native and `wasm32-wasip1`) builds it, and any
  binary built together with `mm`.
- `c1b419b154154e7bc02e4cb3b121d58dc990a21ddb5a5e9e5f99befe5710f59b`: the facade with `default-features = false` and the
  `codemode` preset, as the new code-mode guest builds it.

### Published crates

The same six as 0.0.3, at 0.0.4 and pinning each other with `=0.0.4`:
`micro-monty` and `mm-core`, `mm-compile`, `mm-parse`, `mm-engine` and
`mm-stdlib`. Still not published: `mm-cli`, `mm-cell-worker`,
`mm-wasm-abi`, `mm-wasm-guest`, `mm-wasm-host` and `mm-wasm-alloc`. The
GitHub release also attaches the three mm-wasm guests, the code-mode
guest new among them.

### Added

- A `codemode` feature on the facade: a preset to use with
  `default-features = false`. It turns on the 26 modules that the 2,841
  recorded code-mode cells (`conformance/codemode/real`) import, plus every
  module those import, including imports inside functions: `abc`,
  `asyncio`, `base64`, `binascii`, `bisect`, `collections`, `contextlib`,
  `contextvars`, `fnmatch`, `functools`, `hashlib`, `heapq`, `io`,
  `itertools`, `json`, `operator`, `os`, `pathlib`, `random`, `re`,
  `struct`, `textwrap`, `tokenize`, `traceback`, `typing` and `warnings`,
  with `sys` and `math`. `re` warns through `warnings`, `typing` imports
  `contextlib`, asyncio's report of a task exception nobody retrieved
  imports `traceback`, and `asyncio.Runner` imports `contextvars`; a set
  without one of these raises `ModuleNotFoundError` on that path. No
  recorded cell imports `cmath`, so the preset leaves it out. Every
  recorded session replays on the preset exactly as on the default build.
  The preset makes `hello.wasm` and the guest about 204 KB smaller (9%;
  185 KB after brotli, 18%) and native `hello` 208 KB smaller. On the
  default guest that is also 183 KB less data that V8 copies into each
  instance [M]. The mm-wasm guest passes the feature through: its
  `default` feature is the facade's default set, and
  `--no-default-features --features codemode` builds the preset. The
  user guide's "Code mode" list grows to 37 features with `tokenize`,
  `contextlib` and `traceback`. In a smaller set, a first import of a
  Python stdlib module runs 0.3–0.6% more instructions because it shares
  its strings with fewer modules [M].
- A third shipped guest, `mm_wasm_guest_codemode.wasm`: the default guest
  with the `codemode` preset (above), gated by `cargo xtask size` and tested
  by `cargo xtask wasm-host` like the other two, with its own build id.
- `cmath` has its own feature, `mod-cmath`, in the default set; without it
  `import cmath` raises `ModuleNotFoundError` as any module the build leaves
  out does. `complex` numbers stay in every build. The default build's id
  moves.
- `sys.modules` is a live, read-only view of the session's import registry
  (`registry['asyncio.locks'] is asyncio.locks`, `.get('fractions')`, `in`),
  and `importlib` is an engine module, always built, with `import_module`
  alone (relative names with a package included), through the session's
  importer, with no path or loader hooks. Before, `sys.modules` was not
  provided and `importlib` could not be imported. `import asyncio` now
  attaches and registers its submodules `events`, `exceptions`, `futures`,
  `locks`, `queues`, `runners`, `taskgroups`, `tasks` and `timeouts`, each a
  module of its own with its `__all__`, so `from asyncio.locks import Lock`
  and `asyncio.tasks.gather is asyncio.gather` work. Parent and children
  start with the same objects, but an assignment or deletion in one does not
  change the others; an entry is built when it is first read (`vars()` builds
  a module's entries, `dir()` reads only names), across snapshots too. An
  import refused the memory for these namespaces raises `MemoryError` and
  publishes no partial package [M, own cases 880 and 881]. The engine's
  private helpers (`_mm`) stay out of `sys.modules` and cannot be imported.
  The build id moves.

- `locals()`, and `vars()` without an argument, read the guest caller's
  scope; both were missing (0.0.3's known issue, among the smaller
  differences). Builtin and prelude frames in between are skipped, so a
  call through a wrapper still reads the guest frame that called it. At
  module level and in a class body they return the same live, read-only
  view as `globals()`, so a write raises `TypeError`. In a function they
  return a new dict of the bound names, captured variables included, and
  writing to it does not change the variables, as in CPython. The dict's
  keys are in the engine's register order, which can differ from
  CPython's (Known issues). Monty's `iter__user_class.py` now passes
  (1,937 to 2,024 fuel), and `functools__lru_cache.py` now gets as far as
  its unsupported `eval()` (8,752 to 8,862). Fuel rises on six own cases:
  314 +1, 386 +8, 390 +4, 391 +1, 603 +21 and 635 +3 [M, own case 1020].
  The build id moves.

- `mm exec` takes `--as PATH`, which names the program `PATH` instead of
  the file's absolute path (its code's file name and, with
  `--main-module`, `__file__`), and `--snapshot-every N
  --restore-in-process`, which runs the park-snapshot-restore chain in one
  process: at each park it prints the park line, hands the image and the
  host's side over in memory, drops the engine and session that wrote
  them and restores into a new `Engine`, as `mm resume` does in a new
  process. Programs spend fuel on the text of their own path, so the fuel
  of 36 of 1,129 conformance cases followed the directory they ran in;
  named `/durability/<case>`, no case's fuel differs across five
  directories [M]. The durability oracle uses both: its fine restore
  chains run in one process (own case 466 at 1:1000 went from 297 s to
  101 s), and the output is the same byte for byte [M].

### Changed

- Shipped Linux binaries pack relative relocations (RELR); GNU/Linux now
  requires glibc 2.36 or newer, and the musl build remains static.
- `Session::snapshot` leaves its source unchanged, even during a collection.
  On the same target, restoring preserves the collector's progress, code
  reclamation debt and charged capacities: later outcomes, fuel and final
  images match uninterrupted execution. Images can include garbage and be
  larger. `SessionTemplate::capture` collects before taking its snapshot.
- A `str` is one byte-space block instead of a word object and a data
  block: each takes less memory, so a session near its memory limit fits
  more strings, and fuel can move where it depends on when collections
  run. Images move to a new format and every build id moves.
- On musl and wasm32, ordering compares of `str` and `bytes` and the
  candidate checks of searches (`find`, `in`, `count`, `split`,
  `replace`, `partition`) skip equal 32-byte chunks before they compare
  bytes, as equality already did on musl and now does on wasm32 too:
  `memcmp` is a byte loop there. `sorted()` of 200 equal 8 MiB strings
  took 36 to 42 ms a step on musl and takes 2.3 to 3.5 ms, and 6.9 s in
  all under wasmtime against 0.62 s; finds of 8 to 16 MB needles took 10
  to 20 ms a step on musl and take 5 to 10 ms [M]. glibc keeps its
  `memcmp`, which is as fast or faster.
- `Session::reset` clears the call log, as `start` does. Call ids keep
  counting up across resets; they never restart.
- Docs: an iterator moves past an item before it makes it, as CPython's
  do, so after a caught `MemoryError` while a `str`, `range` or dict items
  iterator made its next item, reading on gives the item after it. The
  spec and user guide say so, and own case 1190 pins CPython's order.
- mm-wasm `ABI_VERSION` 4: a snapshot `Mismatch` the guest raises (a
  `reset_to` in the template's own instance whose limits or host
  definitions are not the template's) reaches the Rust host as
  `Error::Snapshot(SnapshotError::Mismatch)` and the JavaScript host as
  `kind: "snapshot"` with `detail.kind: "mismatch"`, instead of an ABI
  error. Guests and hosts of version 3 refuse each other.
- Snapshot writers append to `mm_core::Sink`, an enum of a byte count
  (to size the buffer first) and the buffer itself, instead of a
  `&mut dyn FnMut(&[u8])` closure, so a field of one to eight bytes no
  longer costs an indirect call and a libc `memcpy` call (musl's small
  `memcpy` is about ten times glibc's). Images are byte for byte the
  same. On the durable replay of the recorded sessions, snapshot wall
  time falls 19% on musl (11.3 s to 9.2 s) and 2.6% on glibc, and
  `Vm::emit_snapshot` takes 6.6% fewer instructions on glibc [M, the
  musl measurement lane's prototype, on cd4f79b].
- `bytearray`: `append` and `extend` within the spare capacity write the
  new bytes straight into it, with no resize call and no zero-fill pass,
  and `sum()` of a short bytearray adds its bytes without dispatching
  each item, leaving the iterator, fuel and image as the generic fold
  does. The shipped native `bytearray` bench takes 1,585,418,240 to
  1,275,073,183 instructions gated (1,585,581,173 to 1,275,236,116
  whole), its median wall time 94.00 to 83.95 ms after the first; repeated
  three-byte sums take 42.55 to 24.71 ms and repeated 120,003-byte sums
  527.50 to 21.31 ms, median [M]. No fuel moves.
- Size: the JSON scanner's resumable long-token step and the sort's
  pause bookkeeping are outlined from their hot loops, and the dunder
  name table is one text blob with boundaries computed at compile time
  instead of a pointer per name; work, fuel and images are unchanged.
  `hello` is 5,744 bytes smaller (1,072, 1,376 and 3,296),
  `hello.wasm` 1,632, `mm_wasm_guest.wasm` 1,570 and
  `mm_wasm_guest_bundle.wasm` 1,571, by the commits' `Size:` trailers.

- Imports: a first import of a native module fills its namespace at its
  final size from names interned at build time, and charges a fuel unit per
  entry besides its allocations and loading: against the build before, 389
  of 1,051 corpus and own-case fuel rows rose by 6 to 85 units and none
  fell, the most on short cells that import `sys` (27 units more:
  `import__error_cannot_import` 46 to 73) [M]; with the asyncio submodules
  above, 6 to 169 units [M]. The bundled modules' and the prelude's
  `from _mm import ...` are now bound when they are compiled, at build time,
  so no `_mm` namespace is built or looked up at run time: 282 of 1,056
  cases spend 22,372 units fewer in all, one rises (own case 419, +678, a
  shifted collection schedule), and `hello` is 880 bytes smaller and
  `hello.wasm` 522 [M]. No report changes. The build id moves.
- `itertools.product`, `permutations`, `combinations` and
  `combinations_with_replacement` build each tuple from a list display
  instead of a generator expression, with the same items, order and errors:
  Monty's `itertools__combinatoric` spends 47,209 fuel units instead of
  53,688, own case 524 3,014 instead of 3,209, and every shipped artifact is
  about 160 bytes smaller [M].
- Shipped size [M, each commit's `Size:` trailers, `hello` and
  `mm_wasm_guest.wasm`]: the native callables share their interned
  signatures in a smaller record (−4,544 and −2,189 bytes), the snapshot
  codecs one reader for value vectors (−464 and −1,732) and one admission
  and cold error formatting (−3,024 and −2,974), the bytecode's opcode
  formats one table of operand layouts (−1,616 and −832), and the builtin
  names blob reuses overlapping bytes (−256 and −263); on the wasm builds
  the allocator's entry points are outlined (`hello.wasm` −1,492,
  `mm_wasm_guest.wasm` −2,412) and the `wasm32-unknown-unknown` artifacts
  run `wasm-opt -Oz --converge` (−1,590 and −1,629; wasip1 keeps its
  inlining cap). Behavior, messages and images do not change; the build id
  moves where the codec and bytecode tables changed.

- Generators run faster. Reading a suspended generator's saved metadata
  takes one check of its fixed prefix. `SEND` to an exact generator (as
  in `yield from`) takes the fast generator entry that `for` already
  used. An exact generator frame driven by `FOR_ITER` or `SEND` keeps its
  continuation in the frame word it already has, not in the continuation
  table. Together these take the native `generators` program from
  2,281.4 M to 2,150.3 M gated instructions (−5.7%). The last change
  alone takes it from 3,514.5 M to 3,334.3 M under wasmtime and from
  3,191.9 M to 3,041.9 M on V8's plain guest. It also saves 61.157
  instructions per output of a bare drain and 309.860 per output through
  four levels of delegation [M]. With `list.append`'s checked single-slot
  store, `list(gen)` falls from 1,701.712 to 1,606.493 instructions an
  item. With a fast path for `sum`'s private check on a small-int total,
  `sum(gen)` falls from 1,888.327 to 1,787.010. Suspending a coroutine
  driven by hand no longer makes temporary allocations: from 9,425.715 to
  9,223.807 instructions an output at depth 1, and from 16,976.385 to
  16,035.171 at depth 4 [M, shipped native]. Reports, fuel and
  final-state digests do not change on the own cases and the passing
  Monty cases. Own case 960 covers `yield from` a running generator and a
  delegate that another driver exhausted. `SNAPSHOT_EPOCH` and the build
  id move.
- Bundled bytecode is smaller. A qualified name is derived from the
  code's name, or from an earlier code's name and a separator, where it
  matches one of those forms. Location data is left out of a sectioned
  program that has none. In the sync golden image, the prelude's unpack
  peak falls from 11,750 to 11,726 B, and the saved code debt and the
  external charge each fall by 259 B [M]. Prelude units are now grouped
  into chunks by explicit `# pack:` markers in `prelude.py`, and the
  build fails when a group passes 4,096 unpacked bytes. Before, greedy
  packing let one unit that grew by a byte move every later cut. On the
  SDK census that separated units loaded together and cost 104,111
  instructions outside the allocator [M]. A decoder's header table is
  now built on the stack instead of in a `Vec`. An image now carries only
  the prelude's unpacking peak, which is the same on every target. The
  restoring target recomputes the program decode peak in its own sizes,
  which depend on pointer width. Each of these moves the build id.

- Typed host functions bind and check their arguments natively. A typed
  function or method used to be an `_mm.signature` function that wrapped
  a generated `_host_impl`. Each one took about 2.2 KB of compiled code
  and 1.9 KB of heap in every image, compiling that source was 75% of a
  cold define, and a call cost 5 more fuel than an untyped call (8 more
  with `dict_as_kwargs`) [M]. It is now a host function that carries its
  binding table (names, defaults, keyword-only split, checks,
  `dict_as_kwargs`) as a tuple in its own object, so an image holds the
  table like any other object. The call binds with the binder of Python
  functions, with CPython's rules and messages, and checks in Rust inside
  the `CALL`. No Python runs and no nested dispatch happens, and a typed
  call costs the same fuel as an untyped one. Messages still name and
  refuse it as a builtin function. Host classes and exceptions are still
  generated Python, and their methods are typed host functions set on the
  class.
  What a cell sees changes in three ways:
  - `help()` of a host class's method prints its stub, as `help()` of a
    typed function does.
  - A parameter named like a keyword is refused by name instead of by a
    `SyntaxError` from the generated source.
  - An annotation naming a class of another module that a later `define`
    removed raises the usual `TypeError`
    (`use() argument 'e' must be files.Entry, not Entry`); it raised
    `KeyError`.

  Defining a module of typed functions is also linear now: the
  repeated-name check and the host-id lookup each use an index, and the
  module's spec is moved instead of cloned. Instructions per warm define:
  100 typed functions 5.05 M → 4.52 M, 1,000 functions 106.1 M → 49.6 M
  [M]. One define call, against the user guide's figures before:
  - 100 typed functions: 0.4 ms native, where a cold define took 8 ms,
    and 1.5 ms on the wasm guest, where it took 13 ms.
  - 1,000 typed functions: 5.2 ms, against 122 ms cold.
  - 10,000 typed functions: 0.10 s, against 1.8 s.

  The image of 100 typed functions is 122 KB instead of 462 KB, and it
  restores in 0.2 ms. 100,000 typed functions define in 6.8 s at the
  default limits [M]. `SNAPSHOT_EPOCH` 25, and the build id moves. The
  mm-wasm ABI does not change.
- On native builds, `Session::new` on a warm `Engine` copies a kept
  session instead of building one. The `Engine` keeps the VM its second
  session built, for that session's limits, in the module cache its
  clones share, and later sessions with those limits copy it exactly: the
  same heap layout, addresses, free lists, statistics and buffer
  capacities. A copied session's image, charge and fuel are therefore
  those of a built session, and it shares nothing mutable with the kept
  VM. Warm `Session::new` goes from 20.9 µs to 2.1 µs and from 341k to
  56.5k instructions. The second session, which makes the copy, takes
  about 60 to 90 µs. A cold `Engine::new` plus `Session::new` is
  unchanged (342.1k to 342.8k instructions) [M]. The engine holds
  109,888 bytes for the kept VM and frees it when dropped [M]. An
  engine's first session builds and keeps nothing, and an engine without
  a module cache builds every session. Wasm builds leave the copy out:
  its code would take about 12 KB, and the wasm hosts put one session in
  each instance by default. Native `hello` grows by 11,712 B [M].
  Separately, a new session reads each builtin type's name from its type
  object instead of interning it again (77 fewer intern lookups, and the
  image is unchanged). With that change, `mm run` of `print(0)` takes
  399,355 gated instructions instead of 425,600, and warm `Session::new`
  goes from 367k to 341k instructions (23.0 to 20.9 µs) [M].
- String formatting and string building, with results and fuel
  unchanged:
  - `%s` of an exact `str` skips the conversion scan (`fmt` −29.1 M
    instructions native, −70.2 M on wasip1, −54.6 M on each V8 guest).
  - Short `%`-format inputs stay on the stack (`fmt`: 60,000 fewer
    `malloc` calls, −11.2 M native instructions).
  - Short plain integers are left-padded in the digit buffer (`fmt`:
    −56.3 M instructions native, −95.6 M on wasip1, −57.0 M on each V8
    guest, 180,000 fewer `malloc` calls).
  - Short `str` repeats build on the stack (`held`: 430,000 fewer
    `malloc`/`free` pairs, −1.19% native, −1.08% on wasip1, −1.62% on
    both V8 guests) [M].

  `isalpha`, `isalnum` and `isdigit` check ASCII chars without the
  Unicode tables, a one-byte receiver skips the UTF-8 scan, and an
  integer subscript of a `str` reads the string's metadata once.
- List and tuple subscripts share one slot read, and exact `bytes`
  buffers are routed ahead of it. In gated native instructions, `sort`
  goes from 1,412.9 M to 1,393.8 M, `interp` from 1,992.5 M to 1,971.4 M
  and `bytearray` from 1,273.0 M to 1,264.4 M, while `fmt` rises from
  1,443.4 M to 1,445.5 M [M]. Sorting with a key decodes its indexes with
  the range check (652 to 704 B smaller), and ordering two exact tuples
  reads their slots directly.
- Generators and dispatch:
  - The rare-opcode handler borrows the active code instead of cloning
    an `Arc` per instruction. `generators` goes from 2,109.9 M to
    2,082.3 M native instructions, from 3,241.6 M to 3,187.1 M on
    wasip1, and from 2,984.0 M to 2,936.1 M on V8 [M].
  - `SEND` decodes its operands directly (`generators` −6.9 M native,
    −11.3 M on wasip1, −11.6 M on each V8 guest [M]).
  - A range iterator's state is read in one access.
  - Generator entry reads its slots narrowly.
  - A yield writes its state in one guarded access.
  - A plain generator yielding to an inline `for` or `SEND` restores its
    caller directly.
  - An arena block is checked as one range before its header is
    written.

  Reports, fuel and digests do not change.
- Code size of the shipped builds:
  - The native string-walk and chunk-operation bodies are outlined from
    their dispatchers. Each guest is about 5.2 KB and 4.9 KB smaller,
    `hello.wasm` 5.3 and 5.0 KB, and native `hello` 8.3 and 8.2 KB.
  - Python and host functions share one bounded `repr` walk (806 B
    smaller per guest) [M].
  - 262 cold engine functions get `optimize(size)` in shipped builds.
    The guests are 57,287 B smaller, `hello.wasm` 57,612 B and native
    `hello` 70,384 B [M].
  - 47 of those marks are removed again because a step row or a case
    runs those functions hot. With the mark, the `shake_128` digest row
    took 10.25 G instructions instead of 2.70 G. The guests are 16,259 B
    larger for it [M].
  - Three marks that 0.0.3 shipped are removed because they sat on hot
    native loops: `json::str_run`, `structmod::pack_one` and, native
    only, `Vm::set_must_cancel`. Best wall time [M]:
    - `json.loads` of a 45 MB escaped string: 273 ms → 247 ms.
    - `json.loads` of 30M `é`: 216 ms → 164 ms.
    - `json.loads` of `'a' * 60M`: 199 ms → 148 ms.
    - `_pack('<4000000I')`: 109 ms → 97 ms.

    These cost 1,843 B per guest [M].
  - 16 cold big-int helpers and two snapshot checks get `optimize(size)`
    (3,443 B smaller per guest). The worst bounded step row's best
    step-to-limit ratio goes from 0.825 to 0.646 on glibc and from 0.912
    to 0.807 on musl [M].

- `Session::setup_done()` collects the session in full, uncharged, as
  `SessionTemplate::capture` does (unless nothing was allocated since the
  last collection), so the garbage the setup left is freed once, before
  the first cell; `capture` right after it does not collect again. A
  `reset()`, the setup and `setup_done()` now leave the usable memory a
  `reset_to` of a template captured after them leaves; before, the cell
  after them fit a buffer more or less than after `reset_to` at several
  fill sizes of the test's sweep, and now all 132 match [M]. The mm-wasm
  guest's `mm_setup_done` and `mm-cell-worker` call it, so they collect
  once after each bootstrap: on the test's setup that costs 555,185
  instructions (+4.7%), and over the 159 recorded sessions on the replay
  worker about 83K instructions in a short session, 1.0001 in total, at
  most 1.062 (`phase2.codex-ptc-cache.loc-census`) [M]. Not in an image;
  the build id does not move.
- `Session::reset()` makes the session a new session of its engine and
  defines the host's modules again in the order they were last defined,
  instead of clearing it in place. The next cell reports, is charged and
  spends the fuel it would in a new session with the same definitions, at
  the memory limit too; before, the heap's free-block layout, the
  collector's count since its last collection, the safepoint phase, the
  intern table and the bundled code earlier cells loaded stayed, so a
  reset, the setup and `setup_done()` could give a cell other fuel and
  room than a new session, the setup and `setup_done()` (the test's fill
  sweep at 151 sizes fails on the build before) [M]. An import after a
  reset now charges what a first import does. The session keeps its host
  side (limits, settings, local time zone, hint overrides, host
  arguments, fuel state, host function ids, `outside_reads`), and call
  ids and `Task-N` numbers continue; the old session's memory is given
  back whole. A reset of a session that has run no cell, compile,
  `setup_done` or `set_module_dunders` since it was made or last reset,
  each host module defined once after its hint overrides, returns at
  once: the replay worker's reset before each bootstrap takes 37
  instructions where the full reset took 419K [M]. `reset_to` starts its
  setup's phase from a new session's, so a template captured after it
  measures its setup as one captured after a reset. The build id moves.
- Speed [M, shipped native `mm`, callgrind unless stated]:
  - bytes: `translate(None, delete)` and `strip`, `lstrip` and `rstrip`
    with a set of more than 256 bytes mark it sixteen bytes a round
    instead of one: over a 64 MiB set the loop took 41.7 ms where it
    crossed a 64-byte line and 24 to 25 ms elsewhere, and now 15.6 to
    16.4 ms at every offset (microbenchmark, Ice Lake). Own case 1210
    covers sets of 257 to 300 bytes.
  - math: under a fuel limit, `math.gcd` and `math.lcm` price their
    arguments where they are on the stack, without copying them: 1M calls
    of `math.gcd(i, 6)` take 5,392.8M to 5,261.8M instructions, of
    `math.lcm(i, 6, 4)` 11,626.6M to 11,509.6M; without a fuel limit
    nothing moves. The fuel is the same.
  - `globals()` and a class-syntax `TypedDict` no longer copy the
    program's file name and build a tuple they do not read: a
    `globals()` call takes 4,376 to 3,157 instructions with a 14-byte
    path (-28%) and 4,889 to 3,212 with a 113-byte one (-34%), a
    `TypedDict` class 1.0 to 1.2% fewer. Their fuel no longer follows the
    length of the path the host names the program by: from a path of 64
    bytes or more, own case 373 spent 365 units and spends 350, as from a
    short one. The build id moves.

- A typed host function's dotted annotation that names another module's
  host class (`use(p: b.Point)`) is now looked up when the function is
  called, not when it is defined. Before, the check was fixed at the
  define: if `b` was not defined yet, the parameter had no check. A
  redefinition moves its module to the end of the define order and a
  reset defines in that order, so after `b`, `a` and `b` again, the
  reset lost `a.f`'s check while a restore kept it. A session, its reset,
  its restore and a new session given the same definitions could check
  differently. Now they agree, and the define order does not matter. By
  the owner's decision, two documented behaviors change. While no module
  defines the class (it was never defined, or a later `define` removed
  it), the parameter is not checked, as for an annotation that names no
  class; before, a removed class matched no value and the call raised
  `TypeError`. A function defined before the module of the class it
  names now checks that class. A bare annotation that is not the
  module's own class is still resolved at the define: to the builtins
  module's class of that name if one is defined then, else to no check,
  so `Any` costs a call nothing. The lookups are kept until the next
  define or collection step and are never in an image. Per typed call,
  native callgrind: a `b.Point` parameter given a Point takes 12,372
  instructions against 13,701, `str` and `Any` take 5 to 7 fewer, and a
  dotted class whose module is not defined takes 158 more (8,226) [M].
  `SNAPSHOT_EPOCH` 28.

### Fixed

- `+x` of an exact int stored on the heap (past the small-int range but
  within 64 bits, such as `2 ** 47` or `-2 ** 47 - 1`) returns `x`
  itself, as CPython 3.14.7 does: it built an equal new int, so `(+big)
  is big` was `False`. `+True` is still the int `1` [own case 24].
- `__index__` is looked up on the type as CPython's numeric slots are: a
  subclass that sets `__index__ = None` is refused (`TypeError`) instead
  of calling the inherited method, and a `staticmethod`, a descriptor
  or a native method such as `list.__len__` assigned as `__index__` is
  bound and called as CPython does, for `bin()`, sequence indexing,
  slicing and `range()` [own case 612]. Monty's `class__numeric.py` now
  passes (611 of 726 corpus cases). Fuel: own cases 444 and 524 +96
  units, 582 +5 [M, accepted by the owner]. `bytes(x)` and
  `bytearray(x)` of an object whose `__index__` is `None` and that has
  no other conversion raise CPython's `cannot convert 'X' object to
  bytes` instead of reporting a call on `None` [own case 632; fuel 2 to
  16 units lower on own cases 340, 367, 375, 425, 485, 505, 506, 522,
  578 and 606, M].
- `x in it` over an iterator, when an item's equality needs Python code
  (an `__eq__`), tests the item it stopped at and leaves the iterator
  just past the match: the twin started over from the iterator, so the
  current item was never compared and a match there was missed or the
  iterator read further, where CPython 3.14.7 gives `True` and the tail
  `[1]` for `EqualsZero() in iter([0, 1])` [own case 613]. No fuel or
  report moves on existing cases.
- An operation that collects up to four one-shot iterators and then a
  fifth (four slice assignments `t[:] = it` and then `d.items() & it`
  with no call or loop between them) hands off to Python before it
  drains the fifth, which it could not replay: the twin read an empty
  iterator and the intersection came out wrong [own case 631]. Monty's
  `list__slice_assignment.py` takes 1,709 to 1,732 units [M].
- Set methods with several arguments (`update`, `union`,
  `intersection`, `intersection_update`, `difference`,
  `difference_update`, `symmetric_difference_update`) drive one stepped
  native operation per argument, in order, as the one-argument calls do:
  each read an iterable whole and in one native step, could replay a
  source after a collection, and `intersection_update` changed the
  receiver before a later argument's `__hash__` raised. Now an iterable
  is read an item at a time, so an error leaves the rest of it unread;
  `update` and `difference_update` keep what they did up to the error,
  and `intersection_update` installs its result only once every
  argument succeeded, as CPython 3.14.7 does. The receiver is checked
  against the descriptor's owner. The step oracle times seven new rows
  (750,000-key sets with sources of 500,000, and a Python generator's
  1.1M deletes) and all are `Bounded` [own cases 614, 623 to 626].
- `set.__init__(s, src)` clears `s` before it reads `src` and then adds
  item by item, as CPython 3.14.7 does: `set.__init__(s, s)` leaves `s`
  empty, a generator over `s` sees it empty, and an error part way leaves
  the items added before it. Exact sources it can read without handing
  off, dicts with their stored hashes among them, still go through the
  native update [own case 615]. Fuel: own case 441 574 to 591, 443 238
  to 240 [M, accepted by the owner]. `hello` is 240 bytes smaller.
- Set probes compare colliding keys in probe order as CPython's do: a
  lookup that met a key only Python can compare could skip it when the
  identical object sat later in the chain, so `s - s`, `s.difference(t)`
  and `s <= t` called fewer `__eq__`s than CPython 3.14.7 [own case 627].
  An `add` after a Python comparison inserts into the slot its first
  probe chose (the last deleted slot it passed, or the empty slot it
  reached) instead of probing again; a deleted slot that a comparison
  refilled restarts the add [own case 629].
- Bulk set operators follow CPython 3.14.7: `s -= t` takes the same path
  as `difference_update`, so with a set `t` more than eight times as
  large it builds the intersection before it deletes anything, and a
  subclass goes through the stepped method before any key is removed
  [own case 628]; an intersection stops early when it has matched every
  key of the probed set only for a non-set iterable, and reads a set
  source to the end, also when an `__eq__` shrinks the probed set [own
  case 660]; `s -= s` and `s ^= s` on an exact set clear it as the named
  methods do (insertion order afterwards is CPython's), and `s |= s` is
  a no-op that compares no keys [own case 661].
- `traceback.extract_tb(tb, True)` and the other `limit` arguments take a
  `bool` as its int: `True` keeps the outermost frame as `1` does; it took
  the innermost [own case 616].
- `type(name, bases, {'__qualname__': v})` with a non-str `v` names `v`'s
  type in the `TypeError` (`must be a str, not NoneType`), as CPython
  3.14.7 does; it always said `not int` [own case 617].
- Name and attribute hints suggest what CPython 3.14.7 suggests:
  `False`, `None` and `True` for a misspelt name (`Flase`, `Nnoe`,
  `Ture`), the methods a user subclass inherits from a builtin
  (`Names(list).apped` → `append`), and `bytearray`'s own mutators and
  the methods it shares with `bytes` (`decdoe`, `exetnd`, `apend`) [own
  cases 620, 635]. Fuel: own cases 314, 386, 390, 391 and 603 3 to 63
  units more [M].
- `bytearray` in place: a growth that opens a gap below the end (slice
  assignment, `insert`) in a bytearray whose shrink had failed for
  memory kept the old block but only set its length, leaving the tail
  where it was and the new bytes unzeroed: `b[5:5] = b'xyz'` gave
  `01234xyz89ab...` with three stale bytes at the end, where CPython
  3.14.7 gives `01234xyz5678...` [M]. A failed shrink now goes on to the
  in-place path, which moves the tail and zeroes the gap [own case 622,
  a 64 MiB bytearray cut to 8 MiB with memory full].
- Stdlib: a functional `TypedDict('T', fields, total=False)` passes
  `total` to the class hook, so its keys are optional
  (`__optional_keys__`), where they came out required [own case 618];
  a `TypedDict` instance takes a field named `total` as a field
  (`Cart(items=2, total=9.5)`), where `total` was taken as the class
  option and dropped [own case 621]; and the functional form honors
  `Required[...]`, `NotRequired[...]` and `Annotated[...]` around them,
  and a class that inherits functional TypedDicts takes their required
  and optional keys [own case 634]. Fuel: own case 115 3,013 to 3,004
  [M].
- Stdlib: `StringIO.truncate(n)` and `BytesIO.truncate(n)` convert `n`
  with `__index__`, refuse a negative size with CPython's `ValueError`
  (`Negative size value -1` for `StringIO`, `negative size value -1` for
  `BytesIO`) without truncating, and refuse an `__index__` that returns
  a non-int with `TypeError`, also in `seek` [own case 619].
- Stdlib: `re.sub` with a callable replacement drops only a `None`
  result; `False`, `0` or `[]` raise CPython 3.14.7's `TypeError` where
  they were taken as an empty string [own case 633]. Fuel falls by 1 to
  1,013 units on twelve own and corpus cases (Monty's
  `os_path__pure.py` 24,700 to 23,687, own 321 8,849 to 8,763) [M].
- Stdlib: `PurePath.full_match` matches by path segment with the bundled
  glob translation: `*` stays within a segment and `**` spans zero or
  more segments, so `PurePosixPath('src/pkg/main.py')` no longer matches
  `src/*.py` and `src/main.py` matches `src/**/*.py`, as in CPython
  3.14.7 [own case 630; own case 305 5,424 to 5,439 units, M].
- asyncio: what waits on a future or task (done callbacks, gathers,
  blocked tasks) is kept in a buffer that grows in place, doubling and
  dropping dead entries only when full, instead of a new tuple built
  from a scan of all the earlier ones at every registration. 40,000
  tasks awaiting one future took 1.26 s and 262,028 KiB peak RSS and
  ran only 7,588 tasks, the rest raising `MemoryError`; now 0.05 s,
  41,336 KiB, all 40,000 succeed, and the longest shipped step falls
  from 0.97–1.13 s to 18.18–20.28 ms [M]. The scheduler also makes a
  check of its own every 256 task starts or gather notifications, after
  16,384 units of native work or when the fuel is spent, since a task
  that starts and blocks with no call or loop passes no safepoint:
  200,000 of them were one step of 66.9 ms [M]; the check charges no
  tick of its own. Wakeups run in registration order. Fuel: own case
  587 5,721 to 5,688, and 78 of 1,500 cancel seeds 3 units lower; the
  40,000-waiter row of the step oracle is `Bounded` [M].
- `bytearray` fuel follows the bytes touched: a slice replacement charged
  a unit per 64 bytes of the whole bytearray and now charges the incoming
  bytes and, apart, the tail it moves in place (a tail moved into a new
  block is covered by the block's charge, also on a stepped growth's last
  step and in `insert`); `remove` charges every byte it scanned, also on
  a miss (an 8,192-byte miss costs 128 units more). The `bytearray`
  bench takes 401,720,532 to 1,760,532 units [M]. Fuel: own case 341
  2,959 to 2,953, 477 20,353,085 to 20,213,820, 578 4,237,947 to
  4,187,417 and 622 28,408,914 to 28,277,842 [M, approved]; reports and
  final digests do not move.
- Large byte and affix operations stay within a native step:
  `bytearray.remove` searches a word at a time, a reversal and a short
  overlapping move skip unchanged chunks so demand-zero pages stay
  untouched, `str.removeprefix` and `removesuffix` compare the affix in
  place instead of validating and copying it, and `bytes.strip` and
  `translate` mark a large byte set in a table before packing it. Seven
  new step-oracle rows on 64 MiB data (`b.remove`, `b.pop(0)`,
  `b.reverse()`, `removeprefix`, `removesuffix`, `translate`, `strip`)
  are `Bounded`; fuel does not move.
- Memory: the class names of records and host objects and an opaque
  value's type name copied into a host call's arguments are charged
  (their UTF-8 bytes) before they are copied, at the call and when a
  restore rebuilds the stopped call; keyword vectors are made the size
  admitted and an opaque value's repr buffer is trimmed before it is
  handed over, so the arguments the host receives stay within what was
  charged. The argument-size budget, fuel and image layout do not move.
- Restore: the host call or wait an image is stopped at is charged to the
  memory limit before the restore builds its argument and keyword vectors
  and a wait's call list, at the rates the live call charged them, so an
  image's header can no longer allocate past the limit; past it the
  restore is `TooLarge`, where a host value past the budget was reported
  as `Corrupt` (only malformed bytes are `Corrupt("session")` now). A
  restore charges nothing the live call did not, so an image restores at
  its writer's limit.
- Restore: a dict's index is checked in time linear in its table: the
  check followed every entry's probe to its slot, so 60,000 entries of
  one hash took about 1.8e9 probes, some 18 s a restore in a debug build;
  now 6.0 ms, and a 2^21-entry dict of string keys 215 ms, release. Its
  scratch is a bit per entry and two per slot, and the restore of the
  2^21-key memory probe stays within its bound of limit + image +
  16 MiB at 16, 64 and 256 MiB (an earlier form of the check took
  48 MiB there). The same images are refused (200,000 random edits of
  forged indexes judged alike), and a slot naming a deleted entry is now
  refused too.
- Restore: the pcs of stopped states, frames, suspended generators and
  coroutines and host calls are checked against each code's instruction
  starts, found in one walk per code, instead of a walk of the code per
  pc: 20,000 generators suspended in one 20,000-statement function took
  3.79 s to restore and take 6 to 10 ms, 20,000 alternating between two
  12,000-statement functions 9 ms [M, release, three runs]. The same
  images restore and are refused, with the same labels.
- Restore: a parked native step's cursors are checked to lie inside an
  object (a byte job's position, end and start, an extended-slice
  deletion's count, a SHAKE digest's written length, a power-of-two digit
  text's offsets), so a 32-bit target cannot read a cut value where a
  64-bit one reads the stored one. A code's parameter count is summed in
  64 bits and checked against its registers and names, and a frame's or
  stopped state's base plus its window with checked arithmetic: a forged
  image whose counts wrapped passed `Code::verify` in a release build
  and panicked a debug one, or on a 32-bit target named a window inside
  the stack; each is now `Corrupt("code verification")`,
  `Corrupt("state")` or `Corrupt("frame")`.
- wasm32: `del b[1::2**40]` on a `bytearray`, a stride that does not fit
  32 bits, divided by zero and trapped the guest; it now deletes the one
  byte, as natively [own case 478, on wasm32-wasip1].

- `view.isdisjoint(it)` of a dict's keys or items view with a one-shot
  iterator stops at the first item it finds in the view, as CPython does,
  and leaves the rest of the iterator to the caller; it read the whole
  iterator first [M, own case 636].
- `==` and `!=` of two lists whose item `__eq__` shrinks either list read
  both lists' current lengths after each Python comparison, as CPython
  does, and the lengths decide when the walk reaches either end; it raised
  `IndexError` [M, own case 639]. A false item result decides only while its
  index still exists. Comparisons that hand items to Python spend less fuel:
  own case 310 7,321,920 units instead of 7,355,563 [M].
- `type.mro` read on `type` is the unbound method (`<method 'mro' of 'type'
  objects>`, `type.mro(C)` gives `C`'s MRO) and checks that its receiver is
  a class, a class with a metaclass included; it was bound to `type`, so
  `type.mro(C)` raised `TypeError`. `C.mro()` stays bound [M, own case 650].
- `object.__init_subclass__` is a class method, bound to the class it is
  read from, also through an instance (`C().__init_subclass__.__self__ is
  C`), as in CPython [M, own case 863].
- `str.split` and `str.rsplit` with a separator of the wrong type raise
  CPython's `TypeError: must be str or None, not int` (it said `str` alone)
  [M, own case 861].
- A `set` subclass that overrides the binary `-`, `&`, `|` or `^` but not
  the in-place one runs the inherited `set.__isub__` (and the others) for
  `s -= t`, in place, keeping the instance, as CPython does, where the
  binary override was called; an own `__isub__` still runs, and one that
  returns `NotImplemented` falls back to the binary method. `s == s` and
  `s != s` on a set probe its keys, so an item's `__eq__` runs as in
  CPython; `[s] == [s]` still takes the identity shortcut [M, own case
  862].
- `a OP b` with `type(b)` a subclass of `type(a)` calls `b`'s reflected
  method first only when the subclass overrides it, as CPython's
  `method_is_overloaded` decides: a subclass that inherits `__radd__` (or
  holds the base's own function) had it called before `a.__add__`, a silent
  wrong dispatch. Comparisons were already right. Found by the differential
  fuzzer [M, own case 780].
- An argument with both `__index__` and `__iter__` gives its int to the
  natives that want one (`hex`, `range`, `chr`, `list.pop`, `str.zfill`,
  `round(x, o)`, `math.factorial`, `int.to_bytes`, ...), which raised
  `TypeError: 'list' object cannot be interpreted as an integer`, and
  `bytes(o)` and `bytearray(o)` zero-fill to its `__index__` as CPython's
  `bytes_new` does, where they iterated it; `extend` and `int.from_bytes`
  still iterate. Nine own cases spend 3 to 39 more fuel units. Found by the
  differential fuzzer [M, own case 781].
- An instance of a `float` subclass is read as its stored value where
  CPython wants a C double (`PyFloat_AsDouble`): `math`'s functions,
  `math.fsum`, `math.isclose`, `divmod`'s float path and one-argument
  `complex()`, which silently computed with what the class's `__float__`
  returned. `float(o)` and `complex(r, i)` still call `__float__`, as in
  CPython. A second read of `__float__` on the real-argument path is gone:
  own case 522 (9,000 real arguments per `math.hypot` call) spends
  2,846,235 fuel units instead of 3,126,167 (−8.95%) [M]. Found by the
  differential fuzzer [M, own case 782].
- `object.__new__(C)`, `C.__new__(C)` and `super().__new__(cls)` of a class
  whose `__abstractmethods__` is not empty raise CPython's `Can't
  instantiate abstract class C without an implementation for abstract
  method 'm'`; only `ABCMeta.__call__` checked, so these made an instance
  silently. An exception class keeps its own `__new__`, as in CPython. Found
  by the differential fuzzer [M, own case 783].
- A `dict` subclass whose class defines `__iter__` merges through `keys()`
  and `__getitem__` in `{} | o`, `o | x`, `d |= o` and `o.copy()`, as
  CPython's `dict_merge` does and as `dict(o)`, `{**o}` and `update(o)`
  already did; they copied its stored entries. `o.copy()` of such a
  subclass returns a plain dict, as in CPython. Found by the differential
  fuzzer [M, own case 785].
- A str format spec with an explicit fill `0`, alignment `=` and the `0`
  flag (`format('x', '0=05')`) raises CPython's `'=' alignment not allowed
  in string format specifier`, on short and long strings; it was taken for
  the implicit `=` a bare `0` gives and formatted silently. Found by the
  differential fuzzer [M, own case 786].
- A positional-only parameter passed by keyword raises at the first
  keyword no parameter takes, before an unexpected-keyword or
  too-many-positionals error, and names every positional-only parameter
  any keyword names, in parameter order, in one quoted list (`'a, b'`), as
  CPython does; with `**kwargs` the keyword goes there. The check is off the
  hot binder: `hello` is 672 bytes smaller and the guests about 400 [M].
  Found by the differential fuzzer [M, own case 787].
- `C.name` on a class whose metaclass defines `__getattr__` calls it on a
  miss, as CPython's `slot_tp_getattr_hook` does: a direct read raised
  `AttributeError`, and `getattr(C, 'x', d)` and `hasattr(C, 'x')`
  silently gave the default and `False`. Special-method lookups on the
  type do not reach it, as in CPython. Found by the differential fuzzer [M,
  own case 789].
- `json.JSONDecoder.raw_decode(s, idx)` takes `idx` through `__index__`
  (`True` and an object with `__index__` included), raises `TypeError` for
  `None`, a str or a float, `ValueError: idx cannot be negative` for a
  negative one and `OverflowError` past 64 bits, and a `JSONDecodeError`
  past the end reports the `idx` given as its `pos`, as CPython does [M, own
  case 637].
- `json.dumps` of a `list` or `tuple` subclass whose class defines
  `__iter__` encodes what `__iter__` yields, as CPython does; it wrote the
  stored items. A sequence or `dict` subclass is judged empty by what it
  holds (what it yields, its stored entries), not by its `__bool__` or
  `__len__`, which made it `[]` or `{}`; overriding only `__len__` or
  `__getitem__` changes nothing, as in CPython. Silent before; found by the
  differential fuzzer [M, own cases 784 and 788].
- A class-syntax `TypedDict` field annotated with `Required`,
  `NotRequired` or `ReadOnly` (through an alias, `typing.` or `Annotated`
  included) raises `TypeError: micro-monty does not support Required in
  class-syntax TypedDict fields; use the functional form`; annotations are
  kept as source text, so the qualifier was silently ignored and the
  required and optional keys were wrong. The field's leading name is looked
  up in the class and the module, without evaluating the annotation, so a
  class attribute that shadows a qualifier's name is not taken for it [M,
  own case 638]. The functional form takes the qualifiers.
- `struct.unpack_from` and `Struct.unpack_from` with an offset outside a
  C `ssize_t` raise CPython's `OverflowError: Python int too large to convert
  to C ssize_t`; past 64 bits it was read as 0. The minimum-buffer message
  prints the size an offset near the top needs unsigned, as CPython does
  [M, own case 860].
- `operator.index` and the stdlib's other index conversions (`bisect`,
  `io` seeks, `itertools.repeat` and `islice`, `deque` indexes,
  `re.Match.group`, `binascii`, ...) look `__index__` up on the type, not
  the instance, reject a result that is not an int with CPython's
  `__index__ returned non-int (type float)`, and turn an `int` subclass
  into an int without calling its overrides. A probe of 294 such calls
  against CPython matches 289 instead of 200; 125 of 1,048 existing cases
  move fuel, 38 up (at most +120 units) and 87 down, with no report change
  [M, own case 864].
- Memory refused near the limit (found by the 0.0.4 budget sweep, which
  refuses each memory charge of an own case in turn):
  - A call of a Python function or of a method bound to one (`CALL`,
    `CALL_METHOD`, `CALL_KW`, `CALL_METHOD_KW`, and `CALL_EX` of a bound
    method) whose frame, stack growth or bound arguments did not fit waits
    for a collection and runs again once, as `CALL_EX` of a Python function
    did; so does an `async with` exit of a coroutine function. A call of a
    builtin, a method bound to one or a builtin type whose stack growth did
    not fit does too: `type(self)` at depth 191 at 8 MiB raised
    `MemoryError` with nearly the whole heap garbage. In the sweep, a
    refusal at `Lock.acquire`'s wake-up of the next waiter or at a
    Barrier's `async with` exit left a task never woken and ended the cell
    in "every task is waiting"; those runs now match the unrefused ones.
    native-ir: every program within +0.06% [M].
  - `str(e)` of a builtin exception other than a `SyntaxError` or a Unicode
    error, with builtin scalar arguments, waits for a collection when its
    text does not fit, where it raised `MemoryError` (CPython's `str(e)`
    cannot fail) and `traceback` printed `<exception str() failed>`: 235 of
    the sweep's 247 such lines now match [M].
  - A refusal that a result was built around raises the `MemoryError`
    instead of a wrong result: a cell whose final value's `repr` is user
    code and whose rendering could not be loaded completed with `SystemError:
    micro-monty: this operation needs Python code here` from the host's
    repr; an unhashable key whose detail text was refused raised `cannot use
    'list' as a dict key ()`; an import error without room for its name had
    `e.name` `None` (`__import__('nope.sub')`). The session goes on.
  - A `**` spread refused memory takes out, before its retry, only the keys
    it put in: it took out every key of its source, the duplicate that an
    explicit keyword or an earlier spread had put there included, so a
    refused `got multiple values for keyword argument` error was retried
    into a call of the function.
- A first `Future.set_exception` whose prelude code had no room to load
  waits for a collection and runs again, as `set_result` does: in a loop
  callback, where no program can catch it, it was logged as "Exception in
  callback", and a `shield` whose inner callback lost it never finished
  ("every task is waiting"); the sweep's run now prints CPython's output
  [M].
- Steps: these natives no longer run one native step over their whole
  input, and park and restore part way (snapshot states checked on
  restore), each row of `tests/steps.rs` `Bounded`:
  - `struct.pack` and `struct.unpack`: a large `s` field, alone or in a
    record with other items, is copied a step's budget at a time (one field
    of 32 MiB was one step of about 44 ms and 4.7M fuel units, 44 to 86 ms
    beside another item; now the longest steps are 1.6 to 1.7 ms at 64 MiB),
    and scalar fields are written in steps after the format is checked in
    windows. The fuel sweep's overdraw of a 64-unit slice for a 32 MiB
    field fell from 4,718,536 units to 655,304 [M]. A non-bytes argument
    for an `s` field raises `struct.error` before the field is charged
    (8.39M units at 64 MiB before). A conversion that calls Python
    (`__index__`) resumes at its field, so a mutable operand already packed
    is not read again, as in CPython; a late `__index__` spends 218,986
    units instead of 406,485. A negative `unpack_from` offset that is both
    too close to the end and out of range raises `not enough data to
    unpack` before `offset ... out of range`, as CPython does. A large field costs about 2 fuel units more per MiB
    [M, own cases 670, 842 and 845].
  - `str.strip`, `lstrip` and `rstrip` with a long `chars` or receiver
    trim through a membership bitmap built in the heap a step at a time,
    charged to the memory limit: they collected `chars` into a list outside
    the heap's accounting each step and searched it per char, 227 ms a step
    on a miss and about 8.4 s a step on a late hit, at 400 to 530 MB peak
    RSS under a 256 MiB limit; the longest steps are now 1.6 to 4.7 ms.
    Fuel is the work done: `('a' * 3_000_000).strip('a' * 60_000_000)`
    took 2.81e12 units and 0.23 s, now 1,359,493 units and 0.19 s, and a
    late hit through 64 MiB of chars 1,048,729 units instead of 210,763,775;
    a short strip of astral chars pays its 136 KiB bitmap, 2,178 units
    instead of 2 [M, own case 671].
  - `time.strptime` and `datetime.strptime` on the native ASCII path index
    long whitespace runs (over 64 KiB, in data or format) in windows, so
    rejecting an alternative does not rescan the run: a long whitespace
    data string spends 10,525,156 fuel units instead of 13,113,923 (a long
    format 10,525,155 instead of 10,491,859, for the index) [M, own case
    843].
  - `str.startswith`, `str.endswith` and the `bytes` and `bytearray` ones
    with a tuple compare its members in order, carry their place between
    steps and charge only what they read, where they prepaid every member
    [M, own case 840].

- A class whose explicit metaclass and its bases' metaclasses include
  two that are not subclasses of each other raises CPython's `TypeError:
  metaclass conflict: the metaclass of a derived class must be a
  (non-strict) subclass of the metaclasses of all its bases`. This holds
  in a `class` statement, in `type(name, bases, ns)` and in a
  metaclass's `type.__new__`. Before, the first metaclass found was used
  and the class was built silently. A metaclass that is not a class (a
  function) is still called as is. No existing case moves fuel [M, own
  case 790].
- `object.__init_subclass__` refusing keyword arguments names the class
  by its `__qualname__`, as CPython 3.14.7 does. For a class made in a
  function it says `f.<locals>.K.__init_subclass__() takes no keyword
  arguments`, where it said `K.__init_subclass__()`, and a `__qualname__`
  renamed in the class body is used too. 6 of the case's 14 lines
  differed before [M, own case 972].
- An int format spec that combines `z` with an unknown type code
  (`format(255, 'zs')`, `'{:>zs}'.format(255)`, `f'{255:zs}'`) raises
  `Unknown format code 's' for object of type 'int'`, as CPython 3.14.7
  does. Before, it raised `Negative zero coercion (z) not allowed in
  integer format specifier`. The `z` check now comes after the
  unknown-code and precision checks, in CPython's order. 35 of the case's
  120 lines differed before [M, own case 971].
- `str.format` with the field index `{4294967295}` raises `IndexError`
  like any other index out of range. Before, the index wrapped, so
  `'{4294967295}'.format()` returned the receiver (with overflow checks
  on, the `run_source` fuzz target crashed). 11 of the case's 42 lines
  differed before [M, own case 920].
- Three builtins' argument errors match CPython's wording and order:
  - `reversed()` with no argument or two says `reversed expected 1
    argument, got N`.
  - `sum(iterable=[1])` says `sum() takes at least 1 positional argument
    (0 given)`, checked before the keywords.
  - `enumerate` checks its keywords before it normalizes its arguments,
    so a missing `iterable`, a third positional argument and an invalid
    keyword each get CPython's message. `enumerate(start=7,
    iterable=['x'])` still works.

  No existing case moves fuel or report, and the build id does not move
  [M, own cases 990 to 992].
- Comparing two lists for order reads the current pair after each
  element's `__eq__`. Before, an `__eq__` that shortened either list, or
  replaced the first differing pair, left the old pair to be ordered.
  Now the lengths are checked again and the live elements are compared,
  as CPython does. Fuel rises by 1 to 28 units on seven own and Monty
  cases [M, own case 940].
- `isinstance` against a `@runtime_checkable` `typing.Protocol` checks
  the protocol's members on the object, as CPython does. Before, the
  check was by class, so `isinstance([], SizedProto)` was silently
  `False`. Without `@runtime_checkable`, the check raises CPython's
  `TypeError`. `typing.get_protocol_members` now returns a `frozenset`
  that includes annotated and inherited members. The protocol's
  metaclass derives from `type`, not from `ABCMeta`, so `import typing`
  still loads no `abc`. With `ABCMeta`, every cell that imported
  `typing` would have paid 186 fuel units more [M]. The edges that
  follow are listed under Known issues. `import typing` alone goes from
  1,565 to 1,575 fuel. Most cases that import it rise 10 units, and own
  case 115 rises 163 [M, own cases 791 and 792]. The build id moves.
- `typing.Callable[[int], str]` holds `(int, str)` in `__args__`, as
  CPython 3.14.7 does. Its repr is `typing.Callable[[int], str]` and it
  can be hashed. Before, the list was kept as one argument, so the repr
  showed `[<class 'int'>]` and hashing raised `TypeError: unhashable
  type: 'list'`. Another arity raises CPython's `TypeError`. The repr and
  `get_args` gather the list back, except when the first argument is
  `...`, a `ParamSpec` or a `Concatenate`. Smaller fixes in the same
  module:
  - `get_origin` of an alias (`Callable`, `Mapping`, a subscripted one)
    is the class the alias stands for.
  - `isinstance({1}, typing.AbstractSet)` returns a result instead of
    raising.
  - An alias's repr writes `NoneType`.
  - `__parameters__` lists each `TypeVar` once.

  23 of the case's 40 lines differed before, and then the case stopped
  at the unhashable alias. Fuel rises by 2 to 16 units on nine own cases
  [M, own case 970]. The build id moves.
- Ordering compares of `deque`s walk both deques with live iterators,
  not list copies. An `__eq__` that changes either deque before the next
  pair is needed raises `RuntimeError: deque mutated during iteration`.
  A result already decided by the current pair is returned. Replacing
  `operator.lt` no longer changes how deques order. Monty's
  `lookup__mutation.py` now passes. `collections__deque.py` goes from
  2,620 to 3,019 fuel, and 16 other cases rise by 1 to 1,551 units [M,
  own case 941]. The build id moves.
- Every collection guest code causes, apart from the heap's own trigger,
  is charged a unit per 64 bytes of the memory limit, at most 2^20
  units. This now includes `gc.collect()`, which was free: 4,000 calls
  with 100,000 live lists took 5 s for 120,076 units [M]. It also
  includes the collection a raise of the shared `MemoryError` asks for.
  A cell that caught an exception that no longer fit ran a full
  collection for about one fuel unit per loop: 2.4 ms each at 8 MiB and
  79 ms at 256 MiB [M]. A raise, or a failed byte job, now asks for a
  collection only when one could make room for the refusal behind it,
  and a request past the object size cap counts as past the limit.
  Before, 1,000 caught `bytearray(10**12)` ran 1,000 collections in about
  1 s [M]. A rerun that fails after its retry's collection no longer pays
  for a second collection. A refusal that raised nothing no longer stays
  behind for a later cell to collect and pay for. Such a leftover made a
  straight run and a restored one differ, at 6 MiB by 98,304 fuel units
  and one collection [M]. The `memory_bound` fuzz target now checks that
  a cell's collections stay within `4 + fuel / 4096`. 13 of 1,190 own
  and Monty runs move fuel, by one or more whole collection charges (for
  example `monty/functools__gc` from 1,248 to 2,098,400, own 528 +16.8
  M). Exits and error types do not change [M].
- After `gc.collect()`, or the retry after a `MemoryError`, an empty
  bump segment is given back to the session's shared memory budget. An
  empty segment still counted against the budget, and the other space
  could not use its room. At 8 MiB, a fill after either trigger holds
  1 MiB more; at 256 MiB, 1 MiB more after `gc.collect()` only [M].
  Collections that a refusal without a retry or a large result causes
  keep the bump, and a segment holding a live object is not recovered.
  An image keeps a release that is armed but not yet done across a park.
  `SNAPSHOT_EPOCH` and the build id move.
- An image taken between cells keeps a budget that `Session::set_fuel`
  set for the next cell. Before, the restored session's next cell ran on
  the engine's `Limits::fuel`, by default unlimited, so a cell that the
  session would have parked for fuel ran to its end after a restore.
  `reset_to` already kept the budget. The image header gains the field,
  and the build id moves.
- A restore refuses two kinds of forged image as corrupt. Both need a
  forged checksum to reach the reader:
  - An image whose next host-call id was already handed out: to the
    pending call, a waiting future or the call log, or the last id there
    is. Restored, its next host call reused an id. The call log went out
    of order, a task waited for ever on a future that was replaced, and
    at the last id the increment overflowed (a panic in debug builds).
  - An image whose code table holds an entry the session would not have
    written: a stored code at the trampoline's index, under a host
    program's or a prelude unit's source, or in a bundled module's range.
    Restored, the session's own next image was refused or named other
    code. The `snapshot_restore` fuzz target found this one: moving one
    bit of a host code's source put it under the user's source.

  The build id moves.
- A debug build no longer panics on code whose live table
  `Code::check_live` refuses (edited bytecode, or a forged image). It
  clears that code's dead registers to `UNDEFINED` and raises the
  documented `TypeError`, as a shipped build does. Code that passes the
  check is still cleared to the poison value that the debug assertions
  catch. Shipped builds are byte-identical, and the build id does not
  move [M].
- `%` formatting of `inf` or `nan` with a large precision is no longer
  charged digit work for that precision: the output is the same short
  token at any precision. `'%.*f' % (2_147_482_624, inf)` overdrew a
  1,000-unit slice by 268,434,329 units, past the 2,228,224-unit cap;
  now the overdraft is 0 [M]. Own case 208 falls from 250,013,713 to
  13,707 fuel, and Monty's `str__percent_format.py` from 500,002,252 to
  2,240 [M, own case 942].

- A function's read of a local could skip the unbound check when an
  earlier store did not run on every path. The cases were a walrus in a
  short-circuited `and`/`or` operand, a comparison chain, either arm of a
  conditional expression, a `while` condition with an `else`, an `except`
  clause read from `finally`, a `with` target that unpacks and is
  suppressed part way, and an `assert` message. The read went on with an
  internal sentinel (`<object object at 0x7f0000000000>`), or raised
  `TypeError` or `AttributeError` on it, where CPython raises
  `UnboundLocalError` [M, checked on the build before]. The compiler now
  treats a store as definite only when every path that reaches the read
  runs it, and keeps the checked load otherwise. No existing case moves
  in fuel or report, and the build id does not move [own case 1110].
- `list.sort` raises `ValueError: list modified during sort` when a key
  function or `__lt__` inserts into the list being sorted and removes
  what it inserted again (`append` then `pop`, `items[:] = [...]` then
  `clear()`), as CPython does. Before, only a list that was non-empty at
  the end counted as modified. The detached list gets a buffer with no
  capacity, and the first insertion replaces it. The mark survives a park
  and is in the image. Empty operations on the detached list (`clear()`,
  `extend([])`, a nested empty sort) do not count. An exception from the
  callback takes precedence, and the sorted items are back in the list
  before the `ValueError` is raised. Own case 73 costs 2,009 fuel units
  instead of 2,011 [M]. `SNAPSHOT_EPOCH` 24, and the build id moves
  [own case 1080].
- A native that has to hand off to its prelude twin (`repr(x)` or
  `str(x)` of a list holding a user `__repr__`) raised `MemoryError` at
  once when the hand-off was refused room. Other natives refused room
  wait for a collection and run again. Beside 8 MB of garbage at limits
  of 8, 16 and 32 MiB, both calls raised [M]. The hand-off interns the
  twin's name, builds its argument tuple and loads its unit, and nothing
  of the twin runs before that. A native that took nothing from its
  arguments therefore now runs again after a collection, and the user
  `__repr__` runs once. This covers natives called straight from a
  `CALL` (now including `str`, `int` and `float`) and those called as a
  builtin type. The build id moves.
- A session reserves room for unpacking one prelude chunk from its start:
  the chunk's parts, at most 4,096 bytes, and one part's decoder
  workspace, about 10 KB in all [M]. Before, that room was charged at
  the first prelude lookup, so a fill to the memory limit before any
  lookup could leave less than it. A chunked native's hand-off to
  `_steps` was then refused, and `bytearray.count` of 8 MiB raised
  `MemoryError`: natively at 3 of 280 limits between 16 and 17.1 MiB,
  and in own case 622 on wasm32 with a smaller `str` [M]. Almost every
  session reaches the prelude and held this much anyway from its first
  lookup on. A first lookup at the limit is now refused only for its
  unit's own code, a few hundred bytes. A restore reserves at least as
  much, and the image keeps the measured peak, so an image means what it
  did. The build id moves.
- A long sort no longer copies an already-ordered left run in one
  unbounded, uncharged move. The shortcut is taken only when the step's
  remaining output and visit allowances can pay for the whole copy, which
  is charged a visit per 16 items, as the stepped tail is. Otherwise the
  ordinary merge goes on, and a pass stops at a pair or pass boundary
  when the slice runs out. The fuel of four existing cases moves: own 425
  +14, 427 +3,328, 463 −67, 492 +3,333 [M]. Own case 1150 goes from
  506,385 to 960,991 units [M]. A new bounded step row covers `sorted` of
  `list(range(4_194_304))`. The comparison order on a list with a NaN
  changes, with the owner's approval (Known issues).
- A checked restore (`Engine::restore`) refuses more forged images that
  the collector or the engine would misread:
  - A word-space object whose value-slot count exceeds its slot count
    (`BadSnapshot`).
  - A value slot whose word is not a valid value encoding
    (`Corrupt("references")`).
  - Mark lists that name an object twice, a partly scanned object whose
    next slot is not past its first chunk and short of its end, or a
    mark in progress whose rescan cursor is 0.
  - A lazy sweep's pending segment with no marked block. A collection
    releases such a segment instead of leaving it to the sweep.
  - GC pacing counters (collections, live bytes, bytes allocated since
    the last collection) above 2^62, which no live heap nears, so later
    additions cannot overflow. A trusted restore refuses these too, and
    the cumulative statistics (collections, bytes freed) now saturate.

  A trusted restore is otherwise unchanged. Each of these moves the build
  id.
- A checked restore charges what it builds and its checks take no room
  beside the restored heap, so it needs the room a trusted restore needs.
  It admits the partial-scan list within the memory budget before
  allocating it, as it already did the mark stack (a typed
  `OutOfMemory`, `TooLarge` at the facade). It also charges two kinds of
  strings before allocating them: the type name of a host value's
  too-large marker, and a host module's recipe strings while its code is
  looked up (`TooLarge` past the limit). Before, the heap checks used
  tables beside the heap that were not charged: a bit per byte-space unit
  for `str` data and a list of free blocks. They now use header bits no
  writer sets and start bits, cleared at the end. The mark-list check
  uses two header bits instead of sorted copies of both lists. An image
  whose heap fills its limit mid-mark restores checked wherever it
  restores trusted. The table of segments a lazy sweep has left is now
  charged with the other segment tables, in a live heap and before a
  restore allocates it, so a restored heap holds what it is charged. The
  budget read on every admission takes two fewer instructions (`fmt`
  0.9988, `held` 0.9997 [M]). The build id moves.
- The wasm hosts enforce their boundary contracts, with no change to the
  wire or the ABI.
  - On `mm-wasm-host`, `setup_done`, `set_fuel`, `set_fuel_total`,
    `set_deadline`, `set_text_cut`, `set_local_timezone`,
    `set_int_bits_text`, `set_gc_stress` and `set_gc_yield` return the
    guest's failure status as an error; they returned `Ok` whatever the
    guest answered. `cancel` reports an unknown status as an error
    instead of `true`.
  - On `mm-wasm-host`, an input longer than a `u32` is refused before it
    is narrowed. A deadline past the host clock's range clamps to its
    last finite tick, and the clock stays below the guest's no-deadline
    marker.
  - On the JavaScript host, the driver starts only on an idle session
    and owns it until the run settles, including while it awaits tools
    or yields. It takes only own callable tool entries. `fuelBudget`
    applies with or without slicing and never goes past the session's
    smaller remaining total. Running out of fuel cancels a stopped cell
    with `budget`, but a cell that finished keeps its result.
  - On the JavaScript host, invalid argument widths and types, unsafe
    fuel numbers and the reserved `u64::MAX` are rejected before Wasm is
    entered, and fuel getters reject results that are not safe integers.
    Cancel and setter failures are checked. `setDeadline(null)` clears a
    deadline, a zero or negative delay requests one at once, and a
    non-finite or unreachable deadline is rejected.
  - On the JavaScript host, a callback that re-enters an active instance
    (an export, input staging or a dispose) gets an ABI error before the
    call; `requestPark()` stays safe. An exception escaping a guest
    export invalidates every affected handle.
  - On the JavaScript host, `toJs()` defines record and mapping keys as
    own data properties, so a key named `__proto__` or `constructor` no
    longer goes through a prototype setter.
  - On the JavaScript host, `Runtime.stats()` counts live template-only
    instances and drops trapped instances, with their sessions and
    memory, at once.

- A walrus evaluated after an operand no longer changes the value the
  operand was read as. In `o.a += v`, `x[i] += v`, `x[i] = v` and
  `del x[i]`, a walrus in `i` or `v` that rebound the local holding the
  receiver made the store, update or delete act on the rebound local, not
  the object CPython evaluated; and `x + (lambda a=(x := 1): a)()` read
  the new `x`, since a lambda's defaults run where the lambda is. Own case
  1230 covers calls, comprehensions, lambda defaults and the targets; the
  build before fails its lambda-default and target sections. The golden
  images continue under the same build id.
- `map`, `filter`, `zip`, `enumerate`, the iterator `iter(o)` makes over
  `__getitem__` and a `deque`'s iterator stay usable after an exception
  from the function they call or the iterator they read, as CPython's
  plain iterators do: the exception reaches the caller of `next()`, and
  the next `next()` goes on. They are generators here (the prelude's and
  `collections`'), which the exception finished, so the next `next()`
  raised `StopIteration`, and a function that raised `StopIteration` in
  `map` or `filter` became `RuntimeError` (PEP 479). A strict `zip` or
  `map` raises its length error and checks again at the next call; a
  deque's iterator keeps raising its mutation error. `reversed` over
  `__getitem__` ends at any exception from it, and ends quietly
  (`StopIteration`) at an `IndexError` or `StopIteration`, where it
  passed an `IndexError` on and turned a `StopIteration` into
  `RuntimeError`; `itertools.batched`, `islice`, `pairwise` and
  `zip_longest` end at an exception from their iterator, where they went
  on with the next item (the other itertools already went on, as
  CPython's do). Each exception that passes through one of these
  iterators costs one fuel unit more. Differences left: Known issues
  [own case 1200].
- `reversed(o)` over `__len__` and `__getitem__` calls `__len__` when it
  is called, not at the first `next()`, so an error from it is raised at
  the call and a length changed in between is not used; `reversed(d)` of
  a deque takes the deque's state and length when called, so a deque
  changed before the first `next()` raises `RuntimeError: deque mutated
  during iteration`, and once its items are out the reverse iterator ends
  whatever the deque does after, as CPython's `reversed_new`,
  `deque_reviter_new` and `dequereviter_next` do. Such a `reversed()`
  costs one fuel unit more. Own cases 1240 and 1241; on the build before
  6 and 15 of their output lines differ [M].
- `zip(..., strict=x)`, `map(..., strict=x)`, `sorted(..., reverse=x)`
  and `list.sort(reverse=x)` take the flag's truth once, before anything
  else, as CPython's argument parsers do. The native `zip`, `sorted` and
  `list.sort` counted an object with a user `__bool__` or `__len__` as
  true without calling it (`sorted([3, 1, 2], reverse=F())` with a false
  `F` sorted descending) and lost an exception from it, and the prelude
  paths they hand off to tested the object later and more than once:
  `zip` at the first shorter iterator (never when the lengths matched),
  `sorted` after every key call and again after the merge, `map` after
  its `iter()` calls. A flag that needs Python code now goes to the
  prelude's sort. Own cases 1242 and 1243; on the build before 10 and 40
  of their output lines differ [M]. No existing case's fuel moves [M].
- `sum` refuses a `bytearray` start, and a start that is an instance of a
  `str`, `bytes` or `bytearray` subclass, with CPython's messages, after
  it has called `iter()` on the iterable and before it reads an item, as
  `builtin_sum_impl` does: `sum([], bytearray())` returned
  `bytearray(b'')`, `sum([bytearray(b'a')], bytearray())`
  `bytearray(b'a')`, `sum([], S())` of a `str` subclass the start, and
  `sum(5, '')` raised "can't sum strings" where CPython says the int is
  not iterable. Own case 1245; on the build before 28 of its output lines
  differ [M].
- Natives and the bundled stdlib's binders report argument errors in the
  order CPython's C parsers do. The `datetime` constructors (`date`,
  `time`, `datetime`, `combine`, `timezone`) and `datetime.isoformat`
  convert each argument as they bind it, as `PyArg_ParseTupleAndKeywords`
  does, so `date('x', year=1)` reports the `'str'` conversion error, not
  the conflict. The Rust binder and `decimal`'s, `itertools`' and
  `re.sub`'s report a missing argument, then the earliest parameter given
  by name and position, then the first unknown keyword, as Argument
  Clinic does, where they reported a conflict or an unknown keyword as
  soon as they met it (asyncio's natives still report an unknown keyword
  first, as the Python `def`s they are in CPython do); `decimal` says
  "keyword arguments" when no positional was passed. A probe of 86
  callables with missing, duplicate, wrong-type, too-many and unknown
  arguments, 79,148 calls against CPython 3.14.7: 10,890 now match that
  did not, and none that matched changed [M]. Calls that bind run the
  code they ran. Importing `datetime` costs 72 fuel units fewer. Own
  cases 1231 and 1233; the build before gets 22 of 23 and 7 of 13 of
  their rows wrong [M].
- A bundled `def` that stands in for a CPython C function reports a call
  that fails to bind as CPython's C parser does: `bisect_left() missing
  required argument 'a' (pos 1)`, not "missing 2 required positional
  arguments: 'a' and 'x'". A function of no parameter or one
  positional-only one gets `METH_NOARGS` or `METH_O` wording by its
  qualified name; others `_PyArg_UnpackKeywords`' by bare name: the
  total, then the positional count, a missing argument, the earliest
  parameter given by name and position, then the first unknown keyword
  with CPython's suggestion, the receiver not counted. 69 stand-ins carry
  the mark: 42 `METH_NOARGS` (`date` and `datetime` methods, `Decimal`'s
  predicates, the `copy`, `items`, `keys` and `values` of `OrderedDict`,
  `defaultdict` and `contextvars.Context`, `gc`'s getters), 4 `METH_O`
  (`gc.is_finalized`, `gc.is_tracked`, `Struct.iter_unpack`,
  `Struct.unpack`) and 23 others (`bisect`'s four, `codecs.decode` and
  `encode`, `OrderedDict.fromkeys`, `move_to_end`, `popitem` and
  `setdefault`, `datetime.fromtimestamp`, `functools.cmp_to_key`,
  `gc.collect`, `os.scandir`, `Pattern`'s `findall`, `finditer`,
  `fullmatch`, `match`, `scanner`, `search` and `split`,
  `Struct.unpack_from`, `struct.unpack_from`). A probe of every
  binding-error shape of their signatures against CPython 3.14.7: 359 of
  359 rows match, 19 before; the 204 probed stand-ins left unmarked change
  in no row [M]. Calls that bind cost the same (native-ir 0.9998 [M]).
  Monty's `args__macro_errors` now passes. The mark is a bundled-only
  decorator, `@__mm_clinic__`, an ordinary name in user code (own case
  1232); it rides in the code record's `posonly` count, so
  `SNAPSHOT_EPOCH` 27 and the build id moves.
- `PurePath.match` matches as CPython 3.14's: the parts of path and
  pattern from the right, the anchor one of them; "empty pattern" only
  for a pattern with no parts (`Path('/').match('/')` is `True`, and
  raised); a path longer than an anchored pattern fails; each part
  matches as `glob.translate` compiles it for one segment (a lone `*` does
  not match the `/` anchor, and `?` and `*` match no `/`); and
  `case_sensitive=False` matches ignoring case, where it was ignored. Own
  case 1244; on the build before 5 of its output lines differ [M].
- A dataclass `InitVar` field with `init=False` reaches `__post_init__` as
  CPython's generated `__init__` passes it: by its name, read at each call
  in the globals of the module that applied the decorator, or
  `NameError: name 'x' is not defined` when that module has none; it
  raised `KeyError: 'x'`. Own case 1246; on the build before 6 of its
  output lines differ [M]. Two differences left: Known issues.
- `deque.__init__` called again on a deque with items counts as a
  mutation, as CPython's `deque_init` clears such a deque first (after
  its argument checks): it set the mutation count to 0, so a live
  iterator whose count came back to its value (a deque of three items
  re-initialized with three or fewer) ran on over the new items instead
  of raising `RuntimeError: deque mutated during iteration`. Own case
  1247; on the build before 31 of its output lines differ [M].
- A class-syntax `TypedDict` defined in a function looks its fields'
  annotation names up as CPython 3.14 does: in the class, then in the
  locals of the functions it is defined in, then in the module. A local
  that shadows a qualifier is no longer taken for one, and a qualifier
  imported in the function is recognized and refused as at module level.
  A class-body annotation now captures the names it reads from enclosing
  functions without evaluating them, as CPython's `__annotate__` closes
  over them, so a function's local that only an annotation names is a
  cell the class body closes over. Own case 1248; on the build before its
  first class raises `TypeError`.
- An uncaught exception's host report and a "Did you mean" hint no longer
  copy past their caps. The report read every note whole, however often a
  list repeated one, and its traceback and hint past the cap, before the
  facade cut the text; notes are now read in place, and notes, hint and
  frames stop at the cap as the message already did. A hint collected
  owned copies of every candidate name (along the MRO for an attribute,
  the globals' and builtins' keys for a name) and now counts them in
  place and keeps at most 750 references. Under the counting allocator, a
  report with repeated notes took 2.56 to 2.57 times the memory limit at
  16, 64 and 256 MiB and takes 0.26 to 0.07, an attribute hint along a
  long MRO 3.14 to 3.19 times and now 0.03 to 0.07 [M]. A
  `TextCut::HeadTail` report stops its frames, notes and chained
  exceptions at a quarter of the walk, says `... [more omitted]` there,
  and still ends with the last `ExcType: message` line and its notes;
  the facade keeps both ends around ` ... [more omitted] ... `. Hints,
  their wording and their fuel do not change; a name hint reads each key
  once, so the 22 recorded sessions that format one take 0.9917 to 1.0008
  of the instructions and 0.3% to 6.0% fewer allocator calls [M].
- Three copies are charged to the memory limit that were not: a host
  call's keyword names (`f(**d)` passes names as long as the limit
  allows) are charged with the argument trees before they are copied, and
  a refused one raises `MemoryError` at the call; `re`'s matcher admits
  the program and saved-state words it decodes, as large as their bytes,
  before it builds them, and `_pack` reads its list in place and admits
  its bytes; `json.dumps` admits its copies of `indent` and the
  separators past 256 bytes for each encoding step. Step row #44
  (`re.findall` over 60M chars) stays within 0.01% of the base's
  instructions [M].
- `mm-cell-worker` no longer loses a `Cancel` of the cell or a kill that
  comes while its bootstrap runs. The bootstrap answered every park with
  `Continue`, so when it reached a park check first it took the request,
  and the cell ran to its end (or forever). The bootstrap still finishes;
  a park request it took is requested again for the cell, which parks at
  its first safepoint and ends with `cell cancelled by the host` or
  `cell worker killed`.
- `mm-wasm-host` and the JavaScript host check the status of
  `mm_call_log`, `mm_environment`, `mm_stubs` and `mm_host_modules`
  before reading their output, as they do for the setters, `cancel` and
  `setup_done`: for a session id the guest does not hold they read the
  guest's message as data (`environment()` returned "no such session")
  or failed with an unrelated decode error (`callLog()`), and now report
  the guest's error. The shipped guest fails these only for a session it
  does not hold, which no public handle reaches.
- The JavaScript host writes every constant of a `HostModule` as given,
  as the wasmtime host does: it wrote them through a `Map`, so a name
  given twice reached the guest once, with its last value, and `define`
  succeeded where `Session::define` refuses the module (`"X" is defined
  twice`).
- The JavaScript driver makes only a sync tool's own failure the cell's
  error. It called the tool and resumed the session in one `try`, so an
  answer that does not encode (a tool returning a function) raised
  `RuntimeError` in the cell instead of failing the run, and a resume the
  guest refused was answered again with an error built from the host's
  `MmError`. Now either rejects `run`, with the stopped cell cancelled,
  as for an async tool; a tool that throws, or an async one that rejects,
  still reaches the cell as a Python exception. docs/user-guide.md and
  hosts/js/README.md state the contract.
- `mm-wasm-host` counts a pending park request toward the park grace only
  during `start` and `resume`, the calls that run a cell. Every other
  export call but `snapshot`, `SessionTemplate::capture` and `reset_to`
  counted it too (`define`, `reset`, `setup_done`'s full collection,
  `cancel`, the getters, setters and the input and output transfers), so
  one that outlasted the grace with a request pending (a request made as
  a cell ended on its own stays for the next cell) trapped the instance
  and lost every session in it: at the default config and a 64 MiB limit
  (grace 148 ms), `define` of 300 host classes of 10 fields and 3 methods
  trapped after 156 ms, and now takes 304 ms and succeeds [M]. The
  request stays for the next `start` or `resume`; the other calls cannot
  park, and only `call_budget` bounds them.

- `math.sumprod` whose product is a long `bytes` repeat finishes the
  repeat before adding it, as `math.prod` already did.
  `math.sumprod([b'a'], [10_000_000])` raised `TypeError: unsupported
  operand type(s) for +: 'int' and 'object'`, naming the native-step
  sentinel it had added; it now raises CPython 3.14.7's error, which
  names `bytes`. The copy runs in the fold's step: 21 to 33 ms for 60 MB
  on shipped codegen, with or without fuel [M]. Like `math.prod`'s
  product, it is one pass under the 64 MiB object cap. Own case 1300
  covers both orders of the pair, a short repeat, a str repeat and a
  later pair.
- A checked restore (`Engine::restore`, `SessionTemplate::from_image`)
  checks more before it installs any state: what the engine's readers
  trust without a check. A forged image that breaks any of these is
  refused with `SnapshotError::Corrupt`:
  - object layouts: a list's item buffer, its length and the buffer
    being its own; a range's nonzero step; a `re.Match`'s group count; a
    heap int's trimmed limbs within `MAX_BITS`, never a small int's
    value; an instance's value slots; a class's slots, MRO tuple and
    subclass list; a set's power-of-two table with an empty slot to end
    every probe and counts within it; a typed host function's positional
    count and defaults;
  - references: a `str` value is an engine `str`, a byte reference never
    names a `str`'s block, and an object reference never names an
    mm-core object;
  - registers: the recursion limit under its ceiling, and class versions
    below the next, which stays under 2^62;
  - stored code: position columns within the source's text;
  - native-step states: json's long token and dump and unicodedata's
    normalization hold UTF-8 of the chars they count, and an `fsum`
    keeps at most `PARTIALS` partials.

  The restoring engine's `Limits::recursion_depth` now caps the restored
  recursion ceiling and limit on checked and trusted reads alike, as its
  memory limit caps the image's. So `Session::environment()` can report
  a smaller recursion depth after a restore. Valid images restore as
  before. A trusted read (`SessionTemplate::instantiate`, `reset_to`)
  checks none of the new layouts, so its contract is unchanged. On the
  replay worker, which reads its template trusted at each cell, the
  costliest recorded session moves +0.65M of 289.9M instructions; asked
  on the trusted read too, the checks would have cost up to +1.18% [M].
  The image format is unchanged and there is no `SNAPSHOT_EPOCH` bump.
- A checked restore (`Engine::restore`) charges the session at least the
  code and execution state it rebuilt, so an image that states a smaller
  memory charge can no longer leave the guest more memory than its limit,
  and a trusted read (`SessionTemplate::instantiate`, `reset_to`) now
  takes the same floor. The one-char string cache is charged when it is
  made, so an image's stated charge always covers it.
  `SessionTemplate::from_image` checks its bytes once and then reads them
  trusted for each instance. So an image that understated its memory
  charge passed the check, and every instance came back charged below
  what it held: the guest got more memory than its limit. The
  `snapshot_restore` fuzz target found this as a difference between a
  template's session and a checked restore's. In 0.0.3 no read took the
  floor, so template instances there kept an understated charge too. A
  writer's own image is always charged at least
  that much, so no valid image's charge moves. A restore also no longer
  charges the one-char `str` cache's room twice. The restore reserves
  and charges that room with the image's other tables, and the first
  one-char `str` made after it charged the room again: 2,056 bytes more
  on the restored session than on the one that went on, until the next
  recount. In a long loop that recounts nothing, that moved a
  collection. A cell restored inside the walk of a 99,999-deep zip chain
  ended with 560 more live bytes after the same eighth collection, so
  its final-state digest differed under `restore` and
  `restore-vs-snapshot` [M]. Own case 1370, restored at strides of 300k,
  2M and 5M fuel units, now ends with the unparked digest, and unparked
  runs are unchanged [M].
- `zip()` of many iterators, and its `next()`, no longer run one native
  step over all of them. Before, `zip()` over 2M iterators built itself
  in one 55 to 57 ms step on shipped codegen. Each `next()` read every
  iterator in one 47 to 69 ms step, also inside an `enumerate` or another
  `zip`, and `list(zip(*its))` of two items was one 107 to 109 ms step
  [M]. One native `next()` now reads at most 2^19 iterators: its own and
  those of the zips and enumerates it reads. Past that, the prelude
  reads the item, one iterator per loop step, in the same order and with
  the same 100,000-level `RecursionError`. `zip()` of more than 2^19
  arguments takes their iterators the same way. The object stays a
  `zip`: its type, repr and every consumer are as before. 2M iterators
  now build in steps of at most 22 to 25 ms and read in steps of at most
  2.4 to 3.5 ms [M]. The limit was first 2^16. At that limit, own case
  493's 99,999-deep `enumerate` and `zip` chains went to the prelude,
  and its fuel rose from 7,637,172 to 21,782,320, so the limit is 2^19
  and 493 stays native with its old fuel. The longest step still native
  is a `next()` of a 74,898-deep chain of six-wide zips (524,286 reads):
  21.1 to 30.0 ms [M]. Peak memory is unchanged: 2M iterators of tuples
  fit at the default limit and 2.1M raise `MemoryError`, as before. Small
  zips and `for` loops do not change. Own case 1370 zips 530,000
  iterators through every consumer and walks a 99,999-deep chain of
  six-wide zips; it matches CPython 3.14.7.
- `repr` no longer runs past its native slice in one step in two cases.
  First, a subclass of `list`, `tuple`, `dict` or `set` without its own
  `__repr__`, at the top or nested, was walked whole: 4M items were one
  235 to 291 ms step [M]. It is now walked a slice at a time, as its base
  is, with the same text. Second, a float counted as one visit toward the
  slice, though its repr costs far more than an int's. A slice of 2^17
  floats was one step of 18 to 26 ms for whole floats, 33 to 40 ms for
  `random()` values and 49 to 86 ms for subnormals [M]. A float now
  counts as two visits, and as 24 when its shortest digits need exact
  distances, charging no fuel; such steps are now 11 to 22 ms, and 25 to
  28 ms for subnormals on musl's `malloc` (55.7 ms at ten) [M].
  Output and fuel are unchanged. Own case 1340 covers subclasses at the
  top and nested, a subclass of a subclass, one with its own `__repr__`,
  deep nesting, cycles, and `str`, `format` and `ascii`.
- `json.dumps(sort_keys=True)` of a dict over 4,096 entries hands its
  sort to the prelude's stepped `list.sort` for every key type JSON
  writes. One `bool` or `None` key used to send the whole dict to the
  native sort: 2M keys were one 146 ms step, now steps of 28 to 31 ms
  [M]. `str.join` of a long list or tuple that holds `str`-subclass
  instances (`StrEnum` members, say) no longer unboxes and copies all of
  them in one native step. The prelude takes each item's value, one item
  per safepoint, raising CPython's `TypeError` for a non-str, and then
  joins the values in steps. 4M items were one 113 to 129 ms step and
  now take 22 to 24 ms [M]. A sequence of plain strs is joined as
  before. Own cases 1330 (keys of every JSON type: the order and the
  `TypeError`s) and 1350 (subclass items, `StrEnum` members, a subclass
  separator, a non-str item) match CPython 3.14.7.
- A codec name of 64 KiB or more (`str.encode`, `bytes.decode`,
  `bytes()`, `bytearray()`, `str()`) is normalized by the prelude, one
  char per safepoint, as `encodings.normalize_encoding` does. The scan
  stops once the name is past 24 normalized chars, the length at which no
  codec matches. A shorter result is checked as `codecs.lookup` checks it
  and passed on as a short name that normalizes the same way. An unknown
  name raises `LookupError` with the whole name. Walked natively, 60 MB
  names were one long step on native release `mm`: 278 to 310 ms of
  punctuation, 565 ms of `é`s after a letter and 2.3 s of `€`s [M]. Steps
  now take at most 3.5 ms [M]. That work is now charged fuel, where the
  native scan charged none (Known issues). Names under 64 KiB stay
  native: the worst, all `€`, takes 1.4 to 1.8 ms [M]. Own case 1310
  covers names on both sides of the threshold through every entry point,
  an unknown error handler and long unknown names. It matches CPython
  3.14.7 byte for byte, and 1,200 random calls give the same output as
  the build before.
- `struct.calcsize` and the arity query of a format longer than a step's
  work scan it a window a step, through the scan pass that `pack` and
  `unpack` already use. A 60 MB format was one 356 to 371 ms step, with
  or without fuel, and is now 459 steps of at most 2.3 ms [M]. Own case
  1320 covers long formats through `calcsize`, `Struct` and `pack`:
  sizes, alignment, counts, whitespace and the errors at the end.
- `datetime.fromisoformat` and `time.fromisoformat` find the zone and
  the end of a long fraction a word at a time, and read the fraction
  once. A 60 MB fraction was read twice, a byte at a time, in one 67 to
  87 ms step. It is now one step of 21 to 25 ms, and a 64 MiB non-digit
  tail takes 16 ms [M]. Under a fuel limit, a long parse that the fuel
  left cannot pay now parks before it starts, with
  `Session::fuel_wanted` set to its charge, as `sorted` does. Before, it
  overdrew 7.5M units in one step, past the one-step bound. The charge
  is unchanged, so no case's fuel moves. `unicodedata.lookup` refuses a
  name past 256 bytes before copying it: a 60 MB name was one 41 to 43 ms
  step and now takes 14 µs [M]. Every message stays as it was. Results
  match CPython 3.14.7 on 40,000 random datetime and time strings and
  150,000 short strings over digits, separators and zone marks, and own
  case 1360 pins the long fractions.
- `Session::define` is all or nothing. A redefinition refused for memory
  part of the way used to leave a mix: the module's old entries gone and
  its attributes plain host functions (`m.Point` a function, a typed
  function's check gone, so `typed.fn0(1)` reached the host with an
  int). That broke `DefineError`'s promise that the previous definition
  stays. At a 4 MiB limit with a cell holding 2.6 to 3.8 MB, 199 of 300
  fill sizes refused a larger redefinition, and 169 of those left the
  module unusable [M]. The module's classes, typed and untyped functions,
  constants, builtins and imported copy now stay as a session that never
  tried the define. Only what nothing reads stays: ids given to new call
  names (stable per name), interned names and the program's code. A
  module's classes are now defined before its functions, so a typed
  function's default can be an instance of a class of its own module.
  That used to raise "unknown host class".
- `Session::define` refuses definitions that no call could reach as
  written, with `DefineError::Invalid`, and defines nothing:
  - A parameter named twice is refused with CPython's message, "f:
    duplicate argument 'a' in function definition". Before, it defined,
    and every call failed.
  - A method or field named twice in one class is refused with
    "\"Point.norm\" is defined twice".
  - A Python keyword is refused as any name.
  - Two modules that name one thing are refused, in either order: a
    submodule `a.B` beside a class, function or constant `B` of `a`
    (method `a.B.f` and the submodule's `f` shared a call name and its
    id), or a module `Path` beside the dotted builtin `Path.exists`.

  Names that only look alike still define. A host method now checks its
  receiver as a parameter annotated with its class:
  `Point.norm('s')` raises `TypeError: Point.norm() argument 'self' must
  be Point, not str` before any host call, where it reached the host
  with a `str` as `self`. An instance of a subclass passes.
- A `Session::reset` that fails leaves the session as it was: a stopped
  cell, its payload and the host function ids included. The new session
  gets the definitions before it replaces the old one. Before, a failure
  part of the way could leave a facade that said Idle over a VM still
  stopped. A definition that failed after the swap left the session
  reset without the modules, with their ids gone, and poisoned it on an
  engine panic. A reset also gives a module's ids in the order a define
  does (methods, then typed functions, then untyped ones). A module with
  both a method and a function never matched, so its reset image
  differed from a new session's with the same definitions.
  `SessionTemplate::capture` of a poisoned session returns
  `SnapshotError::Poisoned` before collecting, instead of walking the
  poisoned heap outside the panic guard.
- `mm-cell-worker`: a `Cancel` of the running cell is no longer lost when
  the reader thread is held more than 100 ms between its two steps (on a
  loaded host). The reader first requests a park and then queues the
  `Cancel` frame. The parked cell waited only 100 ms (`CANCEL_GRACE`) for
  the frame and then continued as if no `Cancel` had come. With the
  request spent, the cell ran to its end, or forever. The cell now waits
  for the frame with no timer: the reader always queues it right after
  the request, or the input ends, which ends the worker. With the reader
  held 300 ms, the bootstrap cancel test completed instead of stopping
  every time before, and passes now [M].
- Under a fuel limit, `sum` and `math.prod` of a list or tuple no longer
  estimate every item before the call starts. Each big-int addition or
  product of at least 2^16 units starts a fold step of its own and parks
  before it when the fuel left cannot pay, so `Session::fuel_wanted` after
  such a park is that one operation's charge, not the whole call's. The
  estimate was one native step over the whole list, with no safepoint:
  with a fuel limit set, the first step of `math.prod` of 8M floats took
  26–29 ms against 3.5 ms without one, a sum of 3M distinct heap ints
  92 ms, of 2M shuffled ones 270–350 ms; now each is within 1 ms of its
  step without a limit [M]. The step bound (about 50 ms) now holds with a
  fuel limit set too: `tests/steps.rs` times rows under one.
- `sum`, `math.prod` and `math.sumprod` over heap ints end their native
  steps sooner, with or without a fuel limit: each heap-int operation
  counts the limbs it reads toward the step's work, charging no fuel. A
  step of 2^17 additions of 65-bit ints took 44 ms, of `math.sumprod`'s
  products and additions 48 ms; now each step takes 2–9 ms [M].
- A call with `*` arguments into a builtin no longer runs one native step
  over all of them. The stack grows for their layout a slice per step, and
  `min(*xs)`, `max(*xs)` and `math.hypot(*xs)` over 2^15 items or more,
  without keywords, fold the sequence a step at a time instead of laying it out: `max(*xs)`
  over 4M ints was one 73–107 ms step and takes at most 6 ms a step, a
  4M-argument layout 31–39 ms and now 14–22 ms [M].
- A comparison with a heap int counts toward a chunked native's step as an
  addition of two such ints does (8), charging no fuel: a `min` or `max`
  step of 2^17 65-bit ints spread over 3M took 37–52 ms, shuffled 56–69
  ms, and now 6–11 ms [M].

### Measured at release [M]

On the release commit's tree (`a29c5a2` and its landing, with the
version bump):

- 550 of the 568 CPython-scored cases of Monty's test corpus
  (`conformance/results/micro-monty.md`), where 0.0.3 passed 546:
  `args__macro_errors`, `class__numeric`, `iter__user_class` and
  `lookup__mutation` pass now. Of the 69 scored host-tagged cases 66
  pass, where 0.0.3 passed 62 (`builtin__setattr` and three `dataclass__`
  cases).
- 2,841 recorded cells from 160 real code-mode sessions replay as
  `conformance/codemode/real/results/gate.jsonl` records them: the same
  53 cells as at 0.0.3 differ from their recording, each with its reason
  there.
- Shipped sizes (`cargo xtask size`), against 0.0.3: `hello.wasm`
  2,247,358 B (−12,178 from 2,259,536), native `hello` 2,414,904 B
  (−36,920 from 2,451,824), `mm_wasm_guest.wasm` 2,345,446 B (−9,776
  from 2,355,222), `mm_wasm_guest_bundle.wasm` 2,344,709 B (−9,784 from
  2,354,493), and the new `mm_wasm_guest_codemode.wasm` 2,140,873 B, each
  inside the owner's budget of +36,500 B past 0.0.3 (the code-mode
  guest's: 2,187,734 B).

### Known issues

- Images carry the charges of the target that wrote them: restored on a
  target of another pointer width, a session counts the writer's
  code-reclamation debt until its next reclamation and goes on from
  there as a session that ran on that target, so its final image
  differs from the plain run's in memory-accounting fields; reports and
  fuel agree. The durability gate compares no digest across targets for
  this reason, and `conformance/durability-results.txt` records only the
  near-limit fuel of own cases 535 and 536 on wasm32 (below).
- Class-syntax `TypedDict` refuses `Required`, `NotRequired` and
  `ReadOnly` fields; the functional form takes them (above).
- Stdlib index conversion takes an `__index__` result of type `bool` or of
  an `int` subclass without CPython's `DeprecationWarning`.
- `str(e)` of an instance of a user exception class, a `SyntaxError`, a
  Unicode error, or an exception holding other arguments, is not retried
  after a collection and can still raise `MemoryError` beside garbage,
  where CPython's cannot (the budget sweep's 12 remaining lines, own cases
  386, 391 and 552 [M]); a plain `with` exit refused memory is not retried.
- `strptime`'s Python fallback (unsupported directives, non-ASCII input,
  parse errors) is not covered by the native step bound.
- `sys.modules` is read-only, and `importlib` has only `import_module`.
- `type` has no `__subclasses__`, `__prepare__`, `__instancecheck__`,
  `__subclasscheck__` or `__sizeof__`, and `type.__new__` has no
  `__self__`.
- Differences from CPython the 0.0.4 differential fuzzer found and left,
  now in the user guide [M]. Loud, with another text or type: `hash`,
  `len` and `iter` of an instance of a builtin type's subclass name the
  base type (`'LS'` in CPython), and `len` and `iter` of a class whose
  metaclass is `M` name `'type'`; `type('D', (1,), {})` raises `bases must
  be types, not int` (CPython: the metaclass-conflict `TypeError`); a key
  or element error names a class defined in a function without its
  qualifier; `object(1)` and `filter(None)` have other argument-count
  messages; an unknown format code for a `bool` names `'int'`, and a str
  spec with grouping and a precision (`'{:.8_n}'`) gets `Unknown format
  code 'n'`; `heapq.heappop([])` says `pop from empty list`; `islice` with
  a stop below -1 has another message; `range(2 ** 70, 'ab')` raises
  `OverflowError` before the `TypeError`; `'3' % bytearray(b'q')` raises
  where CPython gives `'3'`; `slice` objects do not order. Silent:
  `type(reversed(t))` of a tuple is `list_reverseiterator` and of an object
  reversed through `__len__` and `__getitem__` `generator`, and
  `type(iter(o))` of a `__getitem__`-only object `generator`; `~` on a bool
  writes no `DeprecationWarning`. Missing: the builtin types' dunders as
  instance attributes, their data descriptors as type attributes
  (`getattr(int, 'real', d)` silently gives `d`), `gi_frame`,
  `gi_yieldfrom` and a dict view's `mapping`; `singledispatch.register`
  takes no type from an annotation.

- A `typing.Protocol` class and an ABC (or a `collections.abc` class)
  as bases of one class raise `TypeError: metaclass conflict: ...`,
  because micro-monty's protocol metaclass derives from `type` and
  CPython's from `ABCMeta` (owner's choice). Three silent differences
  remain:
  - `isinstance` against a runtime-checkable protocol tests each member
    with `hasattr`, where CPython looks it up statically. An object whose
    `__getattr__` answers every name matches, a member set to `None`
    counts as present, and a property that raises passes its exception
    on (CPython: `False`, `False`, `True`).
  - `issubclass` against a protocol checks by class:
    `issubclass(list, SizedProto)` is `False`.
  - A class that derives from a protocol with an `abc.abstractmethod`,
    and leaves it abstract, can be instantiated.

  These are documented in docs/user-guide.md.
- `locals()` in a function returns its names in the engine's register
  order, which may differ from CPython's.
- A session that a 64-bit build saved with a completion text limit past
  4 GiB reads that limit as 4 GiB − 1 on a 32-bit target, and writes the
  clamped value in its next image. No completion text that long fits a
  32-bit target's memory, so only the image differs. Documented in
  docs/spec.md rather than fixed.

- Sorting with inconsistent comparisons, such as floats that include a
  NaN or a cyclic `__lt__`, can give a different order from CPython's.
  The sort stays stable for equal keys and calls the key function once
  per item in input order. The user guide and spec now say so, and the
  owner approved the change of NaN order that the bounded ordered-run
  copy brought (own case 1150).
- `extend` of the list being sorted with an empty generator does not
  count as a mutation here. CPython preallocates from the generator's
  length hint, so there it does (documented in the user guide).
- Defining 10,000 or more typed host functions in one module is still
  quadratic in one place: `reserve_code` sums the id table's names for
  each new id.
- A checked restore's dict-index check uses scratch memory that is not
  metered. Metering it would refuse valid near-limit images: the room
  left once the heap is read is only what the VM's own tables take next,
  about 862 KB in a near-limit session [M]. The scratch is bounded
  instead. An index has at most 2^21 slots, so the scratch is at most
  768 KiB [E], under 1/42 of the index it checks, which the budget
  charges.
- In the JavaScript driver's unsliced mode, the guest chooses the
  per-cell grant, and its saturating total can hide an overdraft when the
  fuel runs out. The reported charge is then a lower bound, and a larger
  session total that existed before is treated as spent rather than
  restored. In either mode, an operation that charges after it runs can
  overdraw its grant, so `fuelBudget` is not a wall-time bound.

- The builtin iterators that are generators here (`map`, `filter`, and
  `zip` and `enumerate` over an iterator that is not builtin, a strict
  `zip`, or an `enumerate` start with `__index__`, and the `__getitem__`
  iterator) end for good once their iterator has raised `StopIteration`,
  where CPython asks it again, which only an iterator that goes on after
  its `StopIteration` tells apart; and `map` of one iterable, `filter` and
  `enumerate` call the `__iter__` of the iterator they read once more than
  CPython does, and again after each exception it raised (docs/user-guide.md).
- A `deque`'s iterator that has reached the end raises `StopIteration`
  when the deque changes afterwards, where CPython raises `RuntimeError:
  deque mutated during iteration` (docs/user-guide.md).
- A dataclass `InitVar` with `init=False` is read in the globals of the
  module that applied the decorator, else `NameError`; CPython reads the
  class's own module and then the builtins, so an `InitVar` named like a
  builtin (`id`) gets the builtin there, and a class decorated from
  another module reads its own module. The engine has no `builtins`
  module to look a name up in, and a class does not name its module's
  globals (docs/user-guide.md, owner-approved).
- Bundled stand-ins for C functions left unmarked still report binding
  errors with the `def` binder's messages: those CPython names by their C
  module (`_operator.`, `_heapq.`, `_codecs.`, `_struct.`, `posix.`,
  `_abc.`, `_csv.`, `_contextvars.`), those that take keywords here where
  CPython's parameter is positional-only (`operator`, `heapq`, the codecs
  error handlers, `tzinfo`'s methods, `ContextVar.set` and `reset`,
  `hmac.compare_digest`), and those whose signatures differ from
  CPython's (`strptime`, `fromordinal`, `get_clock_info`, `os.access`).

- A codec name of 64 KiB or more is normalized in bytecode at about 60
  to 85 ns a char [M]. A 60 MB hostile name takes seconds in total,
  though in steps of at most 3.5 ms (1M `€`s: 7,821 steps, 130 ms in
  all [M]). It is now charged fuel for that work (own case 1310: 7,318,233
  units).
- A `zip` or `enumerate` walk wider or deeper than 2^19 reads costs one
  loop step of bytecode per iterator: far more fuel and time than a
  native read. At the first limit, 2^16, own case 493 went from 7,637,172
  to 21,782,320 units, and each `next()` took 10 to 13 times longer in
  total [M]. Own case 1370 spends 47,256,663 units. The longest native
  `next()` left, a 74,898-deep chain of six-wide zips, is a 21.1 to
  30.0 ms step [M].
- `unicodedata.lookup` of a 129 to 256-byte non-ASCII `bytes` name still
  says "name too long", where CPython 3.14.7 says "undefined character
  name". This is the same on the build before.
- A checked restore's json check decodes a long string again in its
  64 KiB windows, in scratch that is not charged to the session. A
  trusted read (`SessionTemplate::instantiate`, `reset_to`) checks none
  of the new object layouts or reference kinds, as before.
- A host type check by a bare annotation naming a class of the builtins
  module (`use(e: Entry)`) is still resolved when the function is
  defined. It is checked only if the builtins module defined `Entry`
  before the function's module was last defined. A reset defines in
  that order, so it agrees.
- A `define` refused for memory keeps the ids it gave new call names,
  the names it interned and the program's code. Nothing reads them.
- The argument count of a generic class's subscription is not checked:
  with `class Box(typing.Generic[T])`, `Box[int, str]` is
  `__main__.Box[int, str]` where CPython 3.14.7 raises `TypeError: Too
  many arguments for <class '__main__.Box'>; actual 2, expected 1` [M].
  The same on v0.0.3 [M]. Found by the difffuzz long run on `a29c5a2`.
- The wasmtime known issue of 0.0.2 (Cranelift spilling the linear-memory
  base pointer in the dispatch loop, `Vm::execute`) is latent, not fixed:
  the dispatch-codegen study found no spill in the builds the gates
  measure, but some changes to the loop bring it back, such as making a
  handler arm `#[inline(never)]` [S]. The 0.0.2 entry stays as published.
- Carried from 0.0.3, checked on this release's tree where marked [M],
  otherwise not re-measured:
  - A growth or a prune of the intern table is one step, linear in the
    table, and passes the 50 ms bound on a large one (0.0.3's
    measurements: 54 to 111 ms for a growth, 47 to 57 ms for the prune
    of 4,194,304 slots, up to 142 ms for five forced growths between two
    safepoints). The step oracle's rows for these are still `Open`.
  - A session held without `reset()` keeps an intern table at the
    largest size it grew to, also once its names are dropped (up to
    4,194,304 slots, 32 MiB of its memory limit); `reset()`, `reset_to`
    and a template restore give it back.
  - A task with many waiters cancelled many times by separate `cancel()`
    calls pays a read of its waiters at each call (each call a short
    step).
  - A `SystemExit` or `KeyboardInterrupt` that leaves a task: CPython
    also cancels every pending task directly at the escape, and raises
    `RuntimeError: Event loop stopped before Future completed.` when the
    exception leaves in the main coroutine's last iteration with another
    task pending (owner's ruling: not fixed, a step with no bound).
  - After a task awaited itself, a second self-await raises `Task cannot
    await on itself` again, where CPython 3.14.7 raises `RuntimeError:
    await wasn't used with future` [M].
  - With an async generator to close and no task left, the end of
    `asyncio.run` makes fewer loop iterations than CPython.
  - A gather cancelled after its last child, a task that cancelled itself
    with a message and caught it, had returned raises `CancelledError()`
    without that message.
  - Older differences found by 0.0.3's review: `gen.throw(exc)` and
    `gen.close()` overwrite a `__context__` the program set by hand;
    `close()` through `yield from` passes the inner `GeneratorExit`
    outward; a `StopIteration` raised by a resumed generator gets a
    `__context__`; a `call_soon` callback sometimes runs one loop step
    early; `asyncio.gather(coro)` outside a running loop is accepted
    (where CPython raises `RuntimeError` [M]).
  - A run that leaves 800,000 or more async generators unfinished with
    something to run when closed has native steps past the 50 ms bound;
    the step oracle's row for 1,600,000 is still `Open`.
  - A `bytearray` with spare capacity that opens a gap near its start in
    place is one step near the 50 ms bound (it first-touches the pages);
    the step oracle's three rows for it are still `Open`.
  - A dict of 2^20 entries or more that grows with less than 1/32 of the
    memory limit to spare grows in one step; its row is still `Open`.
  - With mimalloc on musl, a native that builds a list past 4M items
    doubles its buffer in one step; the row (`V.rsplit(P)` of 60M chars)
    is still not judged with mimalloc.
  - On musl, recorded agent sessions take more engine time than on glibc
    (0.0.3: +54% in memory and +82% with a snapshot and restore at every
    host call with musl's `malloc`, +14% and +42% with mimalloc).
  - A start at the wall reclaims dead code, and a session at its wall on
    live data collects at every start refused part way (0.0.3: 47 ms a
    start at 256 MiB).
  - `mm-wasm-host`: an output sink slower than about 2.3 ms a call can
    still run a requested park's grace out for a cell that prints in a
    loop (a cell's sink calls still count toward the grace; the calls
    outside `start` and `resume` no longer do).
  - A collection step is not yet bounded where every task runs between
    collections (0.0.3: 44.4 to 46.5 ms natively with 1,000 tasks of 500
    frames each, [S]).
  - A `UnicodeEncodeError` raised by encoding an instance of a `str`
    subclass holds the plain `str` as its `object` (`e.object is s` is
    `False`) [M].
- Carried from 0.0.2, checked on this release's tree:
  - Restores are transparent on the same target now: a snapshot no longer
    collects or drops caches, and `conformance/durability-results.txt`
    records no native-mode entry (own case 419, which 0.0.3 listed at
    262,808 units with a snapshot every 5,000 against 251,845, spends
    249,853 unparked, parked every 5,000 units and with a snapshot every
    5,000 restored in one process [M]). Across pointer widths a run at
    its memory limit can still end with other fuel: own cases 535 and 536
    on wasm32 (the results file's only entries).
  - Memory freed inside a cell is not always reused by that cell: after a
    fill to `MemoryError` at the default 256 MiB limit and `del xs`, an
    `import json` or `from collections import Counter` as the next
    statement can raise `MemoryError` again where python3.14 completes.
    Which fills do moved: the `[0] * 1000` fill that 0.0.3 measured now
    lets `import json` run, while a fill of 1,000-char strs refuses it
    (0.0.3 ran it), and `Counter` is refused after fills of strs, of
    100-item lists and of 50-key dicts (0.0.3: strs and lists) [M]. The
    next cell recovers.
  - Steps past the 50 ms bound: a greedy `(a|b)*c` over 450,000 chars
    and more, and `MemoryError` past about 650,000 chars where CPython
    completes (`re.fullmatch('(a|b)*', 'ab' * 653_000)` raises
    `MemoryError` [M]); `del b[::2]` on a 64 MiB bytearray and single
    dict lookups, `map(d.get)`, `%`, itemgetter, comparisons and items
    views over many colliding keys (not re-measured).
  - Restoring a forged image can hang instead of being refused (not
    re-checked). A checked restore refuses many more forged shapes now
    (Fixed), a set table without an empty slot to end every probe among
    them, but no commit claims the hang closed.
  - Smaller differences from CPython [M]: dict bulk operations never
    raise `dictionary keys changed during iteration`, and some results
    depend on the table's layout (not re-checked);
    `BaseException.__str__` called unbound skips the receiver check
    (`BaseException.__str__(1)` is `''`) and its `__qualname__` is
    `'__str__'`; `True + I(1)` and `0.5 + I(1)` call an int subclass's
    `__radd__` where CPython does not; `in`, `find` and `count` on
    `bytes` refuse an object with `__index__`;
    `add_done_callback(cb, context=ctx)` does not run `cb` in `ctx`.
    `locals` is no longer missing (Added).
- Carried from 0.0.3's dict-merge fix [M]: a merge into a dict that is
  empty when it starts (`dict(d)`, `d.copy()`, `{**d}`, `{} | d`)
  compares keys whose hashes collide, where CPython copies without
  comparing; and `f(**m)` refuses a key that is an instance of a `str`
  subclass with `TypeError: keywords must be strings`, where CPython
  takes it.

## 0.0.3 (2026-11-24)

The third release, from `0c970b8` and the four commits of its landing
before this one: the idle-state census, `mm-wasm-host`'s wasmtime 50.0.3,
the dict-merge fix below and the v8-ir floors lowered (this entry as of
2026-11-24). Every API may have changed since 0.0.2, and images written
by 0.0.2 do not restore: the build ids below are new.

### Build ids

A snapshot restores only on a build with the id that wrote it [M, on
the release commit, `micro-monty`'s `build_id` example and `mm
version`]:

- `744d12b78e3af171ec94f1b6d70d45f8d9f168d2820a378a70a1db5977ebd69a`: the facade's default features: an
  embedding with no opt-in module, the shipped mm-wasm guest and the
  bundle guest, and `mm-cell-worker` built on its own.
- `57939cb9cbfe237dbe0244b862fd87772f3a207dbd623192d5692f16b2389579`: with `mod-uuid`, `mod-unicodedata`,
  `mod-html-entities` and `mod-ast`, as `mm` (native and `wasm32-wasip1`)
  builds it, and any binary built together with `mm`.

### Published crates

The same six as 0.0.2, at 0.0.3 and pinning each other with `=0.0.3`:
`micro-monty` and `mm-core`, `mm-compile`, `mm-parse`, `mm-engine` and
`mm-stdlib`. Still not published: `mm-cli`, `mm-cell-worker`,
`mm-wasm-abi`, `mm-wasm-guest`, `mm-wasm-host` and `mm-wasm-alloc`. The
GitHub release also attaches the two mm-wasm guests.

### Added

- A `NameError` for a module name says "Did you forget to import 'x'?"
  for every module `import` finds in the build, `tomllib`, `fnmatch`,
  `binascii`, `numbers` and others newly, and no longer for one it
  cannot import (`argparse`, `array`, `builtins`, `inspect`, `queue`,
  `secrets`, `timeit`, `unittest`, `weakref`, or a bundled module whose
  feature is off). A module the sandbox leaves out (`subprocess`,
  `socket`, `shutil`, ...) gets its redirect sentence instead of an
  import hint, and the other names of CPython's 297
  `sys.stdlib_module_names` get none (213 with the default modules, 210
  with `mm`'s) [M, own case 603]. The engine's
  list of 71 names is gone: `hello` is 2,512 bytes smaller [M].
- `exit()` and `quit()` are `sys.exit`, and `input()` raises
  `EOFError: input(): there is no stdin in this sandbox; put the value
  in the code or get it from a tool` after writing its prompt, as
  CPython does with stdin at its end, so an `except EOFError` fallback
  is taken; each was a `NameError` that
  said nothing of what to do [M, own case 590]. With three more builtins
  to compare, a `NameError`'s name hint a guest formats through
  `traceback` costs 3 fuel units more [M].
- A `TypeError` or `AttributeError` over a coroutine, a host future or a
  gather used where a value was expected (`json.loads(fetch())`,
  `len(coro)`, `coro['k']`, `'n: ' + fetch()`, `json.dumps(fetch())`,
  `a, b = fetch()`) ends its report with `. Did you forget 'await'?`;
  `str(e)` and `e.args` stay CPython's. Formatting through `traceback`
  costs one fuel unit more for a `TypeError` without the hint and three
  more for one with it, two more for an `AttributeError` with it, and
  nothing more for any other exception.
- `x86_64-unknown-linux-musl` is a tested platform: `cargo xtask check`'s
  `musl` stage builds `mm` there as shipped (static-pie), runs the own
  cases and Monty's corpus on it, and runs the worker's tests there; the
  release gate's `steps-musl` stage runs the timed step-time oracle there,
  with musl's `malloc` and with mimalloc.
  The workspace tests, durability and the recorded sessions (in memory
  and durable, and on the seccomp-filtered worker binary) also pass on it
  [M].
- `mm` and `mm-cell-worker` built for musl register mimalloc (MIT, C
  compiled with `musl-gcc`, which `.agents/setup` installs) as their
  global allocator; the engine crates and the facade take no new
  dependency. On musl only, the worker's seccomp filter allows what mimalloc calls,
  out of memory included: `getcpu`, which it calls on a machine with two
  or more NUMA nodes, and `writev`, with which it prints when
  `MIMALLOC_SHOW_ERRORS` or `MIMALLOC_VERBOSE` is set. The confined
  worker obeys its parent's `MIMALLOC_*` variables. The musl binaries
  need a CPU with POPCNT. Over the 158 typical recorded sessions in
  memory, the release-recipe worker binaries take 3.33 to 3.37 s of cell
  time on glibc, 4.79 to 4.89 s on musl with musl's `malloc` and 3.72 to
  3.81 s with mimalloc; the worker grows by 146 KiB [M].
- `Session::setup_done()`: the code loaded so far is the session's setup
  and does not count toward the trigger that reclaims unreachable code
  when a cell starts (a full collection once 16 KiB of code, or an eighth
  of the live heap, was loaded since the last one). A setup's code stays
  in use, so counted, it brought that collection forward to a session's
  first cells, where it frees nothing. The mark is not in an image: a
  host calls it again after `SessionTemplate::instantiate` and
  `Session::reset_to`, whose sessions otherwise count all the template's
  code and collect at their first cell's start, as before.
  `Session::reset` starts the count anew. The setup's code stays charged
  to the memory limit, and what a cell drops of it is freed by the next
  reclamation. `mm-cell-worker` calls it after each bootstrap it runs or
  resets to. The mm-wasm guest exports it as `mm_setup_done`, a
  required export: `Session::setup_done` on the reference host
  and `session.setupDone()` on the JavaScript host, called after the
  definitions and the bootstrap cell, after a setup run again following a
  reset, and after restoring a setup's image.
  Over the recorded sessions on the replay worker, against the build
  before: the 79 fresh-per-cell (py-sdk) sessions counted take a median
  0.893 of their instructions (collections 1,952 to 362: a session reset
  to its template no longer collects at every cell's start), and the
  persistent (py-ptc) sessions of five cells or fewer a median 0.960
  (collections 23 to 5 in 29 sessions); allocator calls do not move [M].
  Not in an image: no snapshot format change.
- `Session::reset_to(&SessionTemplate)`: reset a session to the state a
  template was captured in, in place of `reset` and a re-run of the setup.
  The session keeps its host-side settings, park handle, limits, fuel
  state and hint overrides; call ids, `Task-N` numbers and the safepoint
  phase continue. It keeps nothing earlier cells loaded, so the next
  cell's output, fuel and memory are those of a new session after the
  setup (`reset`, documented now, keeps loaded bundled code and prelude
  parts). It refuses a template captured under other limits, host
  definitions, function ids or local time zone with the new
  `SnapshotError::Mismatch`, and leaves the session unchanged on every
  error. `Session::outside_reads` counts the session's reads of the wall
  clock and entropy. `mm-cell-worker`
  uses it for py-sdk cells: a `Reset` waits for
  the next `StartCell`, and a bootstrap equal to the one whose state the
  worker kept is not compiled or run again.
- A template from `SessionTemplate::capture` is read without the
  validation walks from its first instantiation or `reset_to`, where
  0.0.2 walked it once: this build wrote its image from a live session,
  and the checksum is still compared each time. `from_image` still
  restores its image checked, as `Engine::restore` always does. A
  two-cell py-sdk session's reset to its bootstrap takes about 1.87 M
  fewer instructions [M].
- The wasm hosts take session templates: the guest exports
  `mm_template_capture`, `mm_template_instantiate`, `mm_reset_to` and
  `mm_template_drop`, with `SessionTemplate::capture`, `instantiate`,
  `instantiate_with` and `Session::reset_to` on `mm-wasm-host` and
  `SessionTemplate.capture`, `instantiate`, `resetTo` and `dispose` on the
  JavaScript host, with the native rules for setup, reset and fuel. A
  template and the sessions made from it share the guest's engine and its
  compiled host code within one instance; template ids are local to it,
  and a template used in another instance is `SnapshotError::Mismatch`.
  Snapshots still carry the compiled host code, for a cold restore. With
  these and `mm_setup_done` above, the interface is `ABI_VERSION` 3: a
  host built for 0.0.2's version 1 refuses this release's guests, and
  the reverse. `mm-wasm-host` restores a parked session into the
  instance of a session it dropped, keeping its store and memory.

### Changed

- A new session starts in fewer instructions: `Vm::new` binds the builtin
  functions and the prelude's natives from two lists made at compile time
  with the natives table, instead of comparing every native's name with
  every type's and every native's module with the prelude's at each
  start, and the `Engine`'s module-cache slots for decoded modules and
  decoder tables are allocated on first use. `mm run` of an empty program
  takes 18.7% fewer instructions natively (535,676 to 435,751) and 21.4%
  fewer on wasm32-wasip1 under wasmtime (855,689 to 672,382) [M]. The
  builtins, the prelude's globals and a new session's image are the same,
  byte for byte, and the build id does not move.
- The Huffman decoder tables of the bundled modules and the prelude are
  built once per `Engine` and kept in its module cache (about 90 KB),
  instead of once per prelude chunk part and per cell or restore. A
  restore on a fresh `Engine` builds each table at most once: over 6,241
  recorded code-mode images it takes 7.5% fewer instructions (53.9 G to
  49.9 G) and its native p50 falls from 1.09 to 0.97 ms [M]. Charges and
  behavior do not change: each unpacking is still charged its decoder
  workspace.
- A restore decodes the bundled modules and prelude units its image names
  without their instructions, and decodes a program whole only when one
  of its codes first runs; every check of the image still runs at
  restore. With the table reuse above, a restore on a fresh `Engine`
  takes 26% fewer instructions over 6,241 recorded code-mode images
  (54.4 G to 40.0 G; on a warm `Engine` 27.0 G either way), its p50 falls
  from 1.13 to 0.77 ms natively and from 2.68 to 1.77 ms on a new
  wasmtime instance, and a durable replay of the 158 typical recorded
  sessions takes 6.5% fewer instructions in all (108.7 G to 101.7 G) [M].
  Charges and fuel do not depend on whether code was decoded yet.
- `SessionTemplate::instantiate` and `Session::reset_to` no longer hash the
  template's image: a trusted read skips the checksum as it skips the
  validation walks. The bytes are the template's own, written by `capture`
  in this process or checked once in full by `from_image`, and never
  written again. Not detected any more: those bytes changing in memory
  after the capture (a hardware fault); `Engine::restore` and `from_image`
  check as before. Over the 79 recorded py-sdk sessions the median falls
  4.8% in instructions and the best 10.9% [M]; the others do not move.
- `str.lower` of a short ASCII str and a `split` at one ASCII delimiter
  that cuts at most once build their result without scratch buffers, and
  the hot accessors were chosen again by `bench/hot_set.py`; results and
  fuel do not change. The instructions against 0.0.2 are under Measured
  at release.

### Fixed

- `cancel()` of a large gather or task tree no longer walks it in one
  native step: past 16,384 units of work (a visit, and more for a settle
  that scans the blocked tasks or a long waiters tuple) the walk goes on
  a step at a time, a safepoint after each, also when the loop itself
  cancels (a task that blocks with a cancel pending, the main task when
  `SystemExit` leaves a task). On shipped codegen `G.cancel()` of a
  gather of 1.2M futures was one step of 87 to 187 ms and is now steps
  of at most 2.5 to 2.6 ms; of 30,000 sleeping tasks one of 1.66 to
  1.88 s, now 5.1 to 5.6 ms; a task blocking on 1.2M futures with a
  cancel pending one of 91 to 104 ms, now 3.2 to 3.4 ms [M]. A cancel
  that fits one step runs as before, at the same fuel; a longer one the
  program calls charges a unit or two more a step (1,200,295 against
  1,200,002 units at 1.2M futures [M]), the loop's own the same. A
  cancel parked part way snapshots and restores; nothing else runs
  between its steps. The total time of cancelling many blocked tasks is
  unchanged (quadratic in them). The build id moves [M, own case 579].
- The asyncio scheduler no longer searches its blocked tasks or its
  tracked gathers at a wake or a settle: each knows its place in its
  list. On shipped codegen, 30,000 sleeps due together were one step of
  141.9 ms and are now 11.9 ms; settling a future that 30,000 gathers
  listen to, 199.8 ms, now 4.7 ms; a loop idle on a gather of 40,000
  futures, 233.0 ms, now 7.2 ms; cancelling 40,000 tasks each waiting on
  a future took 631 ms in all, now 86 ms [M]. Results, the order tasks
  resume in and fuel are unchanged, and an image holds what it held (the
  places are kept in memory only). The build id moves [M, own case 595].
- A gather is done when its last child's done callback runs or, without
  `return_exceptions`, that of its first failed or cancelled child, as
  CPython 3.14's `_done_callback` counts, and no longer one loop
  iteration earlier when a child settled while another child's
  notification was still queued; its waiters and done callbacks run
  then [M, own case 601]. A queued notification names its child and a
  gather keeps two counts, so an image holds more: `SNAPSHOT_EPOCH` 16
  and the build id moves.
- An `except MemoryError` handler that drops the data that filled memory
  can allocate again. Displays (`[...]`, `(...)`, `{...}`, `x[a:b]`),
  `lambda` and `def`, `str`/`int`/`float` of numbers, strs and bytes,
  builtin exceptions and instances of classes without `__init__` or
  `__new__` now wait once for a collection when refused, as string
  operations and copies did: after `xs = None`, `d = {'k': [1, 2, 3]}`
  raised `MemoryError` again at 8, 16, 32, 64 and 256 MiB with nearly the
  whole heap garbage, and ran at 2, 4 and 12 MiB only because the fill
  happened to be refused at a large request [M]. Other first statements
  may still be refused, for example an instance of a class with
  `__init__`, `object()`, `slice(1, n)` or a failing `assert`. A handler
  that keeps the data can still be refused: it has only the room the fill
  left.
- An operation refused after it had entered a frame is raised in the
  frame it started from. `g.throw(e)` into a generator delegating with
  `yield from`, with room under the recursion limit for the generator's
  frame but not its sub-generator's, left the generator "already
  executing" for good; it now ends with the `RecursionError`, as
  `next(g)` there already did and as CPython ends a generator whose
  resumption is refused. (A generator whose own frame is the one refused
  is still left as it was, where CPython ends it.) `asyncio.run` refused the memory for its task after
  entering the coroutine ended in `AttributeError: 'bool' object has no
  attribute 'aio_stop'` instead of `MemoryError`. A coroutine driven by
  `send()` and a host function called as a dunder no longer leave frames
  entered when their next step is refused.
- A `repr` or `str` of nested containers that is refused memory or stack
  part of the way no longer leaves a container marked as being rendered:
  the same `repr` showed it as `[...]` afterwards, and an outer level
  could end in `KeyError` instead of the `MemoryError` [M].
- `Session::define` of a typed function, a class or an exception no longer
  fails with `SystemError: host definition code did not complete` when a
  park is due: after `request_park()`, with a deadline that has passed, or
  with fuel 0 or 1 set (since 0.0.2; on the wasm guests, whose clock stays
  armed, after any cell with a request pending). The generated code now
  runs to its end off the session's fuel, deadline and clock: a define
  charges the session no fuel, and a park request stays for the next cell
  (it was consumed by the failed define).
- A collection that dropped names sharing one run of the intern table's
  slots no longer takes seconds in one step. Attribute names computed at
  run time are interned (`hasattr`, `getattr`, `setattr`), and guest
  `hash()` shows which bucket a name gets, so a guest could pick names
  that fill one run; each dead one was removed by shifting the rest of
  the run back. 36,000 such names, dropped: 1.67 s in the collection's
  last step, now 5 to 6 ms: a run that holds a dead name is laid out
  again once, its survivors sorted by bucket. The table doubling over
  such a run probed for every entry past the ones before it (235 ms for
  34,000 names): the doubled table now takes the entries sorted, with no
  probe (5 ms). The table's slots are laid out otherwise than before,
  so `SNAPSHOT_EPOCH` and the build id move; results and fuel are those
  of the build before on every own case, Monty's corpus and the
  recorded sessions [M, `--release`, x86-64].
- A lookup in the intern table no longer walks a run of names a guest
  picked. Every path to the table walked it: computed attribute names
  (88 to 112 ms between two looks at the clock over a run of 72,000),
  an import's name (198 ms), a cell's string literals and names while
  it is loaded (2,000 of them: 1.2 s with no safepoint), and the
  one-char strs every str constructor shares (`list(text)` of 20,000
  chars: 10.3 s in one step). Now no interned string lies more than 128
  slots past its hash's slot (`INTERN_WALK_CAP`): an insert that finds
  no free slot that near grows the table first, in one pass, to the
  size at which the names near it part, and a lookup reads at most 129
  slots. Each entry carries a byte of its string's hash, so a lookup
  passes an entry of another hash without reading its string. The
  empty str and the chars up to U+00FF are also found without the
  table, through a cache the engine keeps beside it (the same objects:
  `'a' is chr(97)`). The rows above now take 0.1 to 20 ms. A checked
  restore refuses a table with an entry past the cap, behind a free
  slot or without its hash's byte; the build id moves. Names crowded
  on one place of the largest table (4,194,304 slots) raise
  `MemoryError`: about 130 names whose hashes agree in 22 bits, which
  a guest finds among some 4 million candidates. Such names leave the
  table at that size (Known issues) until `reset()`, which now replaces
  a table far larger than the names left need by a small one: after
  it the session's image is 51 kB again, not 33.6 MB [M]. Results and fuel are
  those of the build before on every own case, Monty's corpus and the
  recorded sessions, none of which grows the table for a crowded name
  [M, shipped codegen, x86-64].
- `reset()` gives back the memory earlier cells committed and no longer
  use, without moving an object: after a cell filled a 3 MiB heap with
  4 KB buffers, a 1 MB `bytearray` raised `MemoryError` after the reset
  and a 200 KB fill fit 4 buffers against a new session's 15; now 1 MB
  and 2 MB fit and the fill fits 15, also across a snapshot and restore
  [M].
- `Session::reset` is a boundary: a cell after it reports what it
  reports in a new session with the same host definitions. Before, a cell
  could leave state and code for the cells after a reset [M]:
  `read.__defaults__ = ('/etc/shadow',)` on a typed host function changed
  what the next cell's `read()` sent to the host; `Entry.__repr__ = f` on
  a host class (or a host exception class's `__str__`, or a record's
  class) ran `f` in the next cell, in its globals and with its host
  functions; a list or dict constant of the builtins module kept what was
  appended; `json.dumps.__kwdefaults__['sort_keys'] = True`,
  `sys.set_int_max_str_digits(640)`, `sys.version_info._t = (2, 7)` and
  `sys.setrecursionlimit` reached it; and 40 MB left on any of them stayed
  charged. Now guest code cannot set or delete attributes of what every
  reset shares: the functions and classes the prelude defines
  (`asyncio.Future.leak = 1`, `json.dumps.x = 1`) and the host's
  definitions (typed host functions, host classes and host exception
  classes, with their methods, and the classes made for the host's
  records, which CPython's namedtuple classes do not refuse). It gets CPython's `AttributeError` for a
  builtin function or `TypeError` for an immutable type; a host
  function's `__defaults__`, `__kwdefaults__` and `__dict__` raise
  `AttributeError`, a stdlib function's `__kwdefaults__` and a shared
  class's `__annotations__` are copies, and `sys`'s struct sequences
  refuse attribute writes as CPython's do. Instances, subclasses and
  module attributes stay writable. A reset restores the recursion limit
  and the int-to-str digit limit and builds the builtins module's list,
  dict and record constants again. `BaseException.with_traceback` and
  `add_note` called through the type on an object that is not an
  exception raise CPython's `TypeError`: they wrote its slots, emptying
  a host function's closure or a class's namespace and giving a `sys`
  struct sequence a `__notes__` list, past every refusal [M]. The
  prelude's own methods are held to the same refusals: `self.x = v` in
  one ran as the prelude's write whatever `self` was, so
  `json.JSONEncoder.__init__(json.JSONEncoder, default=f)` made every
  later cell's encoder call `f`, and `json.JSONEncoder.__init__(read,
  default=gen())` or `asyncio.Queue.__init__(type(ROW), 7)` left values
  on a host function or a record class [M]; they raise the `TypeError`
  or `AttributeError` now, which CPython does not for a class. The loop
  `asyncio.set_event_loop` set, with what a cell left on it, was returned
  by `asyncio.get_event_loop()` after a reset [M]; a reset forgets it. An
  exception's `__init__` through the type refuses an object that is not
  an exception (it returned `None`), and a method called with no
  argument at all says `unbound method str.upper() needs an argument`
  as CPython does. A subclass of a class a reset shares
  (`class Sub(Entry): blob = bytearray(30_000_000)`, the same under a
  host exception class, a record class, `asyncio.Lock`,
  `json.JSONEncoder`, `ExceptionGroup`) stayed on its base's subclass
  list with all it held: the next cell had 8,986 pages of 4 KiB at a
  64 MiB limit where a new session has 16,310, and 20,000 empty
  subclasses cost 2,006 pages [M]. A shared class no longer lists its
  subclasses (it never changes, so it has none to invalidate): the
  next cell has a new session's room within 7 pages, and within 33
  after 20,000 or 200,000 subclasses [M]. The classes made for the
  host's records are dropped at a reset: one is kept per record name and
  field list, so a tool that returns records a cell names (20,000
  namedtuples echoed) left the next cell 2,526 pages of 16,307; now its
  60 MB fit, in 14,765 pages at once after the first reset and 15,887
  after the third, where the same cell without the echo leaves 15,996
  [M]. Host call ids and `Task-N` numbers continue, and loaded code
  stays loaded; `reset_to` and a new session share nothing. A host whose
  cells set attributes on a typed host function (`tool.calls = 0`) now
  gets the `AttributeError`: none of the 3,487 recorded Python cells does
  [M]. The test is `conformance/reset`: 100 probes, a sweep that calls every method of the
  builtin types and of the prelude's classes with each shared object as `self`, and a walk that writes
  to each of the 11,000 objects a cell can reach from the builtins, the
  host's definitions and every importable module, and finds no write
  after a reset (181 on the build before) [M], on the native facade and
  through both mm-wasm hosts.
- A cell ended inside a container's `repr` (stopped at a host call or out
  of fuel there, then cancelled, replaced by the next cell or reset) no
  longer leaves the container marked as being rendered: the prelude held
  it for good (40 MB in the test, also across a reset) and every later
  `repr` showed it as `[...]` [M].
- The scratch counter's own 24 bytes are charged from a session's start,
  not from its first scratch reservation, which a restored session had
  not made: a parked session had 24 bytes less room than one restored
  from its image.
- A resumed slice has the room of a run that never parked: the stop a
  park reports, charged while the host holds it, was released only once
  the resumed slice had run, and `cancel`, `reset` and a new cell's start
  kept its charge until the next stop. 8 bytes near the wall: a fill to
  the limit then `print` completed unparked and raised `MemoryError`
  parked; asyncio's start rule queued one entry fewer with 13 units less
  fuel parked, at 22 of 64 limits 8 bytes apart from 6 MiB, and at none
  after [M]. With this and the three retry, `CALL` and wait fixes below,
  near-limit random programs at 2 to 8 MiB, under the default GC or
  incremental marks in slices of 4,096, that differ between a plain run
  and parks every 997 or 20,011 units: 43 of 1,200 before, none after;
  asyncio programs, 58 of 600 before, none after; plain programs on
  wasm32-wasip1, 7 of 400 before, none after [M]. These fixes do not move
  the build id.
  This is plain against parked only: a snapshot at a stop still collects,
  so a session that was snapshotted or restored can still end with
  another outcome or fuel than the plain run near the limit.
- The stop a session keeps for `Session::pending` is charged the same in
  the session that took a snapshot and in one restored from it, by its
  length: the first charged its reused buffer's capacity. The buffer's
  room past the stop is held uncharged, at most 4,096 bytes, as the
  buffer was between stops.
- Host signature code keeps exact buffer capacities, as a restore decodes
  it. Compiled code still keeps the growth slack of its buffers, which a
  restore decodes without: code is charged by capacity, so a restored
  session is charged less for the same code than the one it came from
  (46,820 against 39,056 bytes in a 2 MiB session [M]) until restores are
  made exact.
- Growing the mark stack during an incremental mark reserves the
  capacity it charges: it reserved that many slots beyond the entries on
  the stack, up to 4 bytes per object uncharged, and a restored session
  then had other room than the one that went on.
- A restore no longer moves where a cached call's frame sits. A restore
  empties the call caches, and the call that missed one put the callee's
  frame above all of the caller's registers where a hit runs it in place,
  so each restore in a recursion moved the deeper frames up and the stack
  could grow past a doubling the session that went on never needed: at
  4 MiB beside a 3,800 KiB pad, `f(900)` printed `ok` going on and raised
  `MemoryError` restored at every park of 7 units [M]. The call that fills
  the cache now runs the callee in place too.
- A session whose heap is at its wall no longer keeps failing cell starts
  with `MemoryError` and fuel 0 beside garbage it could collect. A start
  at the wall reclaims dead code with its one collection, whether or not
  the host snapshotted, and a start refused after reclamation dropped
  code runs again after collecting that code's constants. Anything
  allocated between cells (a start refused part way, a host definition,
  a hint, a module dunder) leaves the next start at the wall to collect,
  and a module body's name is interned only when a function is made from
  it, so `del xs` loads without allocating. 8,000 dead string constants
  then a live fill at 64 MiB: the next three cells run; at 6 MiB, `del
  xs` after failed starts of 200 kB literal cells, or after a `define`
  before each start, runs [M].
- `Session::set_hint` and `Session::set_module_dunders` refused for room
  with no cell stopped run once more after a full collection, as a cell
  start does, also when the heap was idle, as they release before they
  allocate; one refused part way leaves what it released to the next
  start's collection, and so does a host redefinition, typed or not,
  refused after it deleted its stale definitions.
- A `reset` after a cell whose `NameError` found no room frees the old
  globals: the shared `MemoryError` raised in its place kept the error's
  hint data, the globals included, so the reset returned `Ok` and every
  later cell was refused (6 MiB, a kept fill, then `append`) [M].
- `mm-wasm-host`: a requested park no longer ends as `Error::Trap("wasm
  trap: interrupt")` when the session's thread is held past the grace
  once (preempted, or in one slow call to the output sink) before the
  guest reaches its next park check: the grace now needs as many epoch
  ticks the guest ran through as it spans, as well as the wall time, and
  one stretch the guest does not run counts as one tick. The new test
  failed 20 of 20 runs before [M].
- `Session::reset` over a heap full of live data resets the session: it
  returned `MemoryError` and reset nothing, as its new globals were refused
  while the old ones still held the data. The old globals and modules are
  now emptied in place first, allocating nothing (6 and 64 MiB, a kept
  list of strs filling the heap) [M]. A `MemoryError` from `reset` now
  means the session was reset with only `__name__`, or a constant of the
  builtins module that did not fit again, unset.
- The dead-register regression listed in 0.0.2's known issues is fixed
  for every shape but a suspended generator's, which the last entry
  below covers: a register is a root only from the store that fills it
  (docs/spec.md §8.3), so what an ended statement or a returned callee's
  frame left in a register keeps nothing alive. That covers a call's or
  a display's slots not yet stored to, the targets of an unpack or a
  method load that runs Python code first, and the saved frame of a
  running generator or of a coroutine suspended by `send`. `n =
  len(load())` and then `m = len(load())`, with `load()` returning three
  50 MB bytearrays and 20,000 statements between them, prints `ok 3 3`
  at fuel 4,707,521 unparked, parked and with a snapshot at every park,
  where 0.0.2 raised `MemoryError` at 4,974,841 unparked [M]. The build
  id moves.
- Generator, coroutine and async generator methods called unbound on an
  object of another type, such as `type(gen()).close(d)`, raise CPython's
  `TypeError` and leave the object alone, where 0.0.2 wrote the
  generator's slots into it (0.0.2's known issues) [M, own case 566].
- `throw()` into a generator that has not started, and `athrow()` or
  `aclose()` on such an async generator, drop its arguments, where 0.0.2
  kept them alive as long as the generator lived; the three also check
  their `self` as the other methods do (0.0.2's known issues) [M, own
  cases 557 and 566].
- `close()` on a generator that has not started, or has finished, keeps
  the handled exception: inside an `except` block `sys.exc_info()` and a
  bare `raise` still see it, where 0.0.2 emptied it (0.0.2's known
  issues) [M, own case 558].
- A coroutine first driven by `send()` inside its caller's `except`
  block no longer takes the caller's exception as its own: after the
  handler, `sys.exc_info()` in its body is empty, an exception thrown in
  has no stale `__context__`, and a bare `raise` raises `RuntimeError`.
  This is the first half of 0.0.2's `send()` known issue [M, own case
  567].
- A generator suspended at a yield no longer keeps the dead temporaries
  its yield saved: before a collection takes roots, the suspended
  generators not cleared since they last yielded have their dead saved
  registers cleared (docs/spec.md §8.3), before an incremental mark a
  slice per step with the guest waiting, so a saved copy no longer makes
  whether a program completes depend on where a snapshot's collection
  fell. Objects that are not generators pay nothing for it. With 100 MB
  live, a generator that drops 95 MB before its yield, while an
  incremental mark runs, completes at fuel 5,570,145 unparked, parked
  and with snapshots, where 0.0.2 raised `MemoryError` at 8,137,672
  with a snapshot [M, own case 574]. The VM's
  generator registry is charged to the memory budget, and a restore
  refuses a generator whose saved registers are not a buffer its frame
  fits. The build id moves.
- A coroutine driven by hand with `send()`, suspended inside a handler of
  its own and run on after its caller left its handler, gives the
  caller's handled exception back when it returns, raises, is thrown into
  or is closed: the caller's `sys.exc_info()` no longer reads the
  coroutine's old exception for the rest of the module, and that
  exception no longer stays alive (a 180 MiB one ended in `MemoryError`
  where CPython completes). This is the second half of 0.0.2's `send()`
  known issue; what it left, a handler under one resumption seen by the
  next, is fixed below (own case 593) [M, own case 570].
- asyncio near the memory limit no longer drops what the loop accepted.
  A done callback, a `call_soon` entry, a timer or a task's first step
  that has no room to start stays queued: the scheduler waits for one
  full collection and tries again, and a second failure raises
  `MemoryError` at the main task's `await`, where the guest can free
  memory and await again. When that collection frees the garbage earlier
  callbacks left, the start succeeds and the `await` returns normally,
  each such collection charged (a unit per 64 bytes of the limit: 26,822
  done callbacks at 6 MiB cost 52 to 124 million units where the failing
  turns of the same cell cost 3.6 million [M]); when it frees nothing,
  every `await` raises. Before, such entries were dropped and the awaits
  returned normally. `asyncio.sleep`, `loop.create_future()`,
  `call_soon`'s queueing, `add_done_callback`, `remove_done_callback`,
  settling and cancelling a future and a task's name wait for a collection after `MemoryError` and run once more, so
  awaiting again after dropping memory needs no `gc.collect()`; before,
  `asyncio.sleep(0)` right after `pad = None` raised `MemoryError` [M].
  `create_task`, `gather` and the prelude's objects (`Event`, `Lock`,
  `Queue`, a `Handle`) still raise beside uncollected garbage. An
  exception that leaves a callback unreported
  (`SystemExit`, `KeyboardInterrupt`, or `MemoryError` in its own report)
  reaches the same `await`, also in a top-level-await cell, where
  `SystemExit` from a callback was lost with no limit set. `Semaphore` and
  `Lock` hand a permit or the lock on when a waiter gets any exception at
  its `await`, not only `CancelledError`. A callback's frame is entered by
  the scheduler, and its start is a safepoint charged one unit, so a
  `call_soon` round trip (the call and its callback) charges 8 fuel units
  instead of 12 and a done callback what it did before [M]. The snapshot
  epoch and the build id move.
- `call_later`, `call_at`, `wait_for` and `as_completed(timeout=)` make
  their deadline at the call, so a NaN delay (`ValueError: Invalid delay:
  NaN (not a number)`) or a delay of the wrong type (`call_at('x')`,
  `as_completed(timeout='x')`: `TypeError`) raises there. Before, the call
  returned and the timer's task failed unseen: the timer never fired,
  `wait_for(x, nan)` returned or ended in `RuntimeError`, and
  `as_completed` raised `TimeoutError` at once. CPython 3.14.7 takes a
  NaN delay: `call_later(nan, f)` schedules `f`, which runs, and
  `wait_for(x, nan)` returns `x`'s result [M]; here the call refuses it.
- An exception's fields read from its `args` (`OSError.errno`,
  `StopIteration.value`, `SystemExit.code`, `ImportError.msg`,
  `SyntaxError`'s), a call's `__defaults__`, and `isinstance` and
  `issubclass` with a tuple read the items they need from the tuple in
  place; with millions of items each was one uncharged step (0.0.2's
  known issue "Steps past the 50 ms bound": 73 ms a field read, 85 ms a
  call, up to 2.0 s for `isinstance` [M, on e54f65f]). A tuple longer
  than a native walk goes to the prelude, a visit per item under fuel.
  `e.args = t` keeps `t` itself, as CPython does.
- `except t` with a tuple longer than a native walk checks it in the
  prelude, in charged steps, in CPython's order and with its errors
  (0.0.2's known issue: 8,000,000 classes were one step of 206 ms [M, on
  e54f65f]); a user class's MRO is read in place, so an `except` or
  `isinstance` over a class chain thousands deep is no longer one step of
  110 to 258 ms.
- `copy.copy` and `copy.deepcopy` keep an `AttributeError`'s `name` (it
  was `None` on the copy; `obj` is not copied, as in CPython) and set an
  exception's state with `setattr`, as `BaseException.__setstate__` does.
  A shallow copy of an `OrderedDict` subclass instance keeps its
  attributes: `OrderedDict` has CPython's `__reduce__` and no `__copy__`,
  so the copy is the class called with nothing, the attributes, then each
  item of `items()` stored with `[]` (0.0.2's known issue, among the
  smaller differences). The build id moves.
- `UnicodeDecodeError` and `UnicodeEncodeError` have CPython's `encoding`,
  `object`, `start`, `end` and `reason` (0.0.2's known issue: they had
  none, and `args` was one message). `args` is those five for the codecs'
  own errors and for constructed ones. The two types have their own
  `__init__` and `__str__`: `__init__` checks the arguments as CPython's
  does and keeps the five fields, which a later `args` does not change,
  and the members check what is assigned to them; `str()` is made from
  the fields. `object` is the value of the `str` an encode was given
  and a `bytes` equal to what a decode read: the input itself when it is
  a `bytes`, else a copy (of a `bytearray`, or of what follows
  utf-8-sig's BOM) made once, a step at a time, which waits for a
  collection beside garbage.
  `xml.etree.ElementTree` reports ill-formed bytes as `ParseError` (it
  reads `e.start`, and raised `AttributeError`). The build id moves.
- The step bound (docs/spec.md §5) holds on musl on every `Bounded` row
  of the step-time oracle, with musl's `malloc` and with mimalloc, but
  for two rows with mimalloc (Known issues). 15 bounded rows of the
  step-time oracle took 51 to 200 ms between safepoints against a 44 ms
  limit, `t = s[::2]` over two-byte chars 39 to 40 ms against 38.6 to
  44 ms, and the queue test's 50,000 `list.insert(0, i)` 2.7 s against a
  0.91 s budget, all in libc calls musl makes slow: a `memcpy` of
  run-time length per bigint limb (`/`, `%`, `//`, `divmod`, `pow`,
  `math.gcd`/`lcm` on 64 to 67 M-bit ints), per `json.loads` string
  piece and per char of a stepped slice, `memcmp` (a byte loop in musl)
  for `==` on long `str`, `bytes` and ints, and a backward `memmove` for
  `insert(0, x)`. Limbs are now read as fixed-size words and short json
  pieces pushed byte by byte, on every target, which is faster on glibc
  too: a script of 67 M-bit `divmod` and `/` went from 0.36 s to 0.30 s
  and five `json.loads` of 45 MB from 1.26 s to 1.02 s [M]. On musl
  only, equality compares 32 bytes at a time, a slice's chars are copied
  at fixed sizes and short moves up go through a stack buffer; elsewhere
  those stay on the libc path, which is faster there. Values, fuel and
  outcomes are unchanged. On musl the slowest of those rows now takes
  36 ms against a limit of 38.6 to 40.6 ms, and the inserts 0.25 s [M].
  A `bytearray` with spare capacity that opens a gap in place (`insert`,
  a slice assignment that grows) moved its tail with the same backward
  `memmove`: 68 to 72 ms at 64 MiB against a limit of 55 to 56 ms. On
  musl the tail now moves in pieces that copy forward: 49 to 50 ms, as
  on glibc (47 to 48 ms against 50) [M], which is still at the limit
  (Known issues).
- On musl, `json.dumps` of a million-key dict under `sort_keys` and
  `indent` ran steps of 50 to 57 ms, past the bound, with musl's
  `malloc` and with mimalloc: each of an item's short appends to the
  text was a libc `memcpy` call. Appends of 64 bytes or less now copy at
  fixed sizes on musl: 25 to 46 ms against limits of 53 to 58 [M].
  Elsewhere they stay on the libc path.
- `str.rsplit` with 1M pieces or more reversed its list an item at a
  time in its last steps: 25 to 41 ms a step on musl and 13 to 28 on
  glibc. It now swaps each item with its mirror in place in one pass,
  3 to 7 ms a step, with the same fuel [M].
- `mm-cell-worker` on musl: an abort (`std::process::abort`, a failed
  allocation) killed the worker with the seccomp filter's `SIGSYS`
  instead of `SIGABRT`, as musl's `abort` signals with `tkill` where
  glibc's uses `tgkill`. (A panic in a shipped build is an illegal
  instruction, `SIGILL`, and makes no system call.) On musl the filter
  allows `tkill` aimed at the main thread or the thread that installed it; an
  abort on the reader thread still ends in `SIGSYS` there.
- A retry after `MemoryError` is always charged for its collection, also
  while another collection was asked for and not ended: the charge no
  longer depends on whether a mark or a result's collection was in
  progress, which the GC mode and the host's fuel slices decide.
- A `CALL` that parked before a costly builtin (`sorted`, `sum`, a big-int
  builtin short of fuel) resumes without a safepoint check the unparked
  run does not make. That check could run a due collection first, so the
  call fit where the unparked run failed and retried, and fuel differed
  by a retry's charge.
- A park inside the wait of a retry after `MemoryError` no longer leaves
  that wait set once its collection has ended. Left set, it made the next
  request for a collection a step that found nothing due where the
  unparked run collected in full, so outcomes and fuel moved with the
  host's fuel slices under incremental marking.
- Differences from CPython that were silent, each checked against
  python3.14 by an own case [M]:
  - A generator or coroutine that entered a handler under one resumption
    kept that resumption's caller's exception as the one being handled
    after its own handler ended, and showed a later resumption the
    earlier caller's inside the handler: `sys.exc_info()`, a bare `raise`
    and the `__context__` of what it raised read wrongly (0.0.2's known
    issue, older than 0.0.1). A handler in such a frame now gives back
    what the current resumption's caller is handling, through `yield
    from` and `send()` chains and asyncio tasks, parked and restored or
    not (own case 593; spec §8.5). `SNAPSHOT_EPOCH` moves: a suspended
    frame inside a handler holds something else than before.
  - A task's first step and a loop callback start with the exception
    being handled where `asyncio.run` was called, as the main coroutine
    did; they read `None` (own case 594).
  - `asyncio.run` and `Runner.close()` close the async generators the
    run leaves unfinished, so their `finally` blocks run, after the
    left-over tasks are cancelled. Without finalizers one that became
    garbage is closed at the run's end, not at its collection, and
    nothing is closed for a cell whose top level awaits or a generator
    driven outside a loop. The run keeps only generators with something
    to run when closed (a `try`, `with` or `async with` open at their
    `yield`), closes them 256 at a time, then once more those first
    stepped during the closes, and no later cell's run closes an earlier
    cell's. Each `asyncio.run` costs one fuel unit more, and
    each async generator first stepped inside a run one (own case 591).
  - `asyncio.create_task` outside a running loop raises `RuntimeError: no
    running event loop`, CPython's text, followed by a hint CPython does
    not give (`; await in this cell, or create the task inside
    asyncio.run()`); it was accepted and the task ran in the next
    `asyncio.run`. A session that made a task in one cell without `await`
    and awaited it in a later one gets the error in the first (own case
    592).
  - `gen.throw(cls)`, `coroutine.throw(cls)` and `athrow(cls)` with a
    bare class call it as CPython does and throw in the instance or the
    error its constructor raises; a user class was thrown in without its
    `__init__` run, and a builtin's constructor error was raised at the
    caller (0.0.2's known issue; own case 586). The constructor still
    runs in `throw()`'s caller's frame.
  - `asyncio.Semaphore.release()` that raises `MemoryError` adds no
    permit, so the call can be made again (known issue).
  - A gather, an int or `None` passed to `add_done_callback` is called
    when the future is done and reported as not callable; a gather was
    taken for a child of itself and ended done with `[None, None]`
    (known issue; own case 587).
  - `OSError(2, 'x')` is a `FileNotFoundError`, and errnos 1, 13, 17, 20,
    21 and 110 give their subclasses (own case 588). A dataclass without
    a doc-string gets its signature as `__doc__`, which costs fuel when
    the class is made: 17 units for three fields; a default whose repr
    raises `ValueError` or `TypeError` gives the class name alone, as on
    CPython (own case 589).
  - `L.remove(x)` whose `__eq__` shortens `L` returns as CPython does
    instead of raising `IndexError` (own case 583), and `deque.remove`
    under the same says `deque mutated during remove().` (own case 584).
    `math.trunc` of an object whose class has no `__trunc__` raises
    CPython's `TypeError` (own case 585). A Python descriptor stored as
    a special method (a `functools.partial`, a callable with `__get__`)
    is bound (own case 582). The duplicate-keyword and
    name-and-position `TypeError`s name the method or class called
    (`list.sort()`, not `function`; own cases 580 and 581).
  - A task that awaits itself gets CPython's `RuntimeError: Task cannot
    await on itself: <Task …>` at its next step, where it can catch it; it
    waited on itself for ever, and cancelling it (as the end of
    `asyncio.run` does) raised `RecursionError` out of the run (own case
    596). Not copied: after that, CPython's C task raises `await wasn't
    used with future` at any later `await` of the task while it is
    pending.
  - A done callback, or a `call_soon`, queued in the iteration where
    `asyncio.run`'s main coroutine ended, with no task left to cancel,
    runs: the run goes on the four loop iterations CPython's
    `shutdown_asyncgens()` and `shutdown_default_executor()` make, where
    it stopped at once and dropped the queue (own case 597). A run that
    ends with nothing queued costs the same fuel.
  - A cancelled gather whose last listed child swallowed its cancel
    raises `CancelledError` with the message of the last cancel that
    child had to raise itself, as CPython's does (`gather(t).cancel('m')`
    while `t` is at a bare `sleep(0)` or has a cancelled waiter); the
    message was lost (own case 598).
  - A gather made over children already done settles before `gather()`
    returns, as CPython 3.14's runs their done callbacks there in
    argument order: with the first of them that failed or was cancelled
    (unless `return_exceptions`), or with its list when every child is
    done. A child already cancelled was returned as a result,
    `[CancelledError('')]`, a pending sibling held the failure back
    (the run could end in `every task is waiting`), and the failure
    taken was the earliest to finish, not the first listed (own case
    599).
  - `uncancel()` on a task already done cancelled no longer changes what
    later awaits of it raise: they raised `CancelledError` with the
    error it ended with as its argument (`(CancelledError('m'),)` where
    CPython has `('m',)`), and a task that failed after a cancel lost its
    "never retrieved" report (own case 600).
- Differences from CPython found by the 0.0.3 campaign's program
  generators, each checked against python3.14 [M]:
  - A walrus in a generator expression binds in the scope around it, as
    in the other comprehensions: `any((hit := x) < 0 for x in xs)` left
    `hit` unchanged, or raised `NameError` without an earlier binding.
    CPython's SyntaxErrors for a walrus that rebinds an iteration
    variable now hold for generator expressions, and one directly in a
    class body raises for every comprehension kind (own case 604).
  - `reversed(d)` and the reversed views of a dict are live iterators
    with CPython's types (`dict_reversekeyiterator`, ...): a loop that
    changes the dict's size raises `RuntimeError: dictionary changed
    size during iteration` at its next step, where they walked a copy
    and finished (own case 605).
  - `bytes(x)` calls `__bytes__` first, also for a str, int or list
    subclass, which were read as text, a count or items, and an object
    it cannot convert raises CPython's `cannot convert 'C' object to
    bytes` (own case 606).
  - `o.__class__ = B` raises `TypeError` with CPython's text where
    CPython refuses it, and otherwise says micro-monty does not support
    the assignment; it was ignored, the object keeping its class (own
    case 607).
  - `reversed(o)` of a class with `__getitem__` and no `__len__` raises
    CPython's `TypeError: object of type 'S' has no len()` (own case
    608), and `e.add_note(None)` names `None` as CPython does (own case
    609).
  - A host record's class has a namedtuple's `__new__`: with `R =
    type(rec)`, `R(4)` and `R(a=5)` make a record, and its argument
    errors are CPython's (`tests/host_calls.rs`).
  - A merge of a dict whose key's `__eq__` changes the source's size
    raises `RuntimeError: dict mutated during update` after the insert,
    as CPython's `dict_merge` does, in `update`, `|=`, `|`, `{**d}` and
    the dict-subclass forms, and an items view raises `dictionary
    changed size during iteration`; such a merge completed with what was
    left. `OrderedDict.update` reads a list of an exact dict's items, as
    CPython does (own case 610).

### Measured at release [M]

On the release commit's tree (`0c970b8` and its landing, with the
version bump):

- 546 of the 568 CPython-scored cases of Monty's test corpus
  (`conformance/results/micro-monty.md`), as at 0.0.2; three of the
  failing cases now stop at a later assert.
- 2,841 recorded cells from 160 real code-mode sessions replay as
  `conformance/codemode/real/results/gate.jsonl` records them
  (`gate.py --check`): the same 53 cells as at 0.0.2 differ from their
  recording, each with its reason there.
- The codemode census: 1,722 of the 1,722 CPython-passing solutions pass,
  with CPython's tool calls batch by batch (`conformance/codemode`).
- The memory bound's probes: a high-water of 1.99 × L over 74 probes,
  from an exception's text, where 0.0.2 measured 2.01 × L from
  `bytes.find`'s KMP table (docs/spec.md §11).
- Shipped sizes (`cargo xtask size`), against 0.0.2: `hello.wasm`
  2,259,536 B (+26,255 from 2,233,281), native `hello` 2,451,824 B
  (+38,624 from 2,413,200), `mm_wasm_guest.wasm` 2,355,222 B (+31,196
  from 2,324,026), `mm_wasm_guest_bundle.wasm` 2,354,493 B (+31,931
  from 2,322,562), inside the owner's budget of +42,000 B for each.
- Instructions against v0.0.2's own counts, the pre-tag forms of the Ir
  gates:
  - Gated native Ir on the shipped `mm` (`native-ir --base v0.0.2`):
    `startup` 0.428M against 0.533M (−104,861 instructions), the
    programs 0.9455 (`interp`) to 1.0054 (`held`): `held`, the program
    that holds suspended generators, pays for clearing their dead saved
    registers (accepted in `cd4f79b`), and no other program is past
    +0.1%. The whole process, startup included, takes 0.614M against
    0.718M instructions for `startup` (`bench/callgrind.py`).
  - wasmtime guest instructions (`wasm-ir --base v0.0.2`): geomean
    0.9946, `startup` −188,086 instructions, the programs 0.9490
    (`interp`) to 1.0080 (`held`, accepted in `cd4f79b`).
  - V8's generated code on the `wasm32-unknown-unknown` guests (`v8-ir
    --base v0.0.2`): geomean 0.9923 on the plain guest and 0.9927 on the
    bundle guest, the programs 0.9547 (`interp`) to 1.0071 (`held`,
    accepted in `cd4f79b`).
  - The recorded real sessions replayed under callgrind against v0.0.2's
    worker (`replay-ir --base v0.0.2`), 159 compared: Ir without the
    allocator 0.9169 in total and 0.8770 at the median, allocator calls
    0.9612 in total; `phase1.codex-sdk-monty.codec-review` diverges on
    both builds, as in `gate.jsonl`, and is compared on neither side.
    Past the limits, each under an accept line of the cycle: six
    sessions' Ir, 1.0054 to 1.0250 (`dea985e`, the Unicode error
    fields, and `468ab49`, the per-session cost py-ptc sessions carry
    since 0.0.2), and 52 sessions' allocator calls, 1.0053 to 1.0202
    (`468ab49`, about 100 calls a py-ptc session).

### Known issues

- A growth or a prune of the intern table is one step, linear in the
  table, and passes the 50 ms bound on a large one [M, shipped
  codegen]. The doubling at 524,288 names (computed attribute names, of
  any bucket), to 2,097,152 slots, takes 56 to 75 ms (54 to 77 before
  this change) and the last one, at 1,048,576 names, 73 to 111 ms; the
  prune of the 4,194,304 slots once 2,000,000 names are dropped takes
  47 to 57 ms (253 ms before). A guest reaches a growth as long with
  fewer names: 100,000 names of any bucket and then 130 crowded on one
  place of every table grow it from 262,144 slots to the largest in one
  step of 54 to 94 ms. A growth sizes the table for the name that
  found no slot, so a guest can force up to one growth per table size:
  128 names whose hashes agree in 22 bits and 13 that agree with them
  in 9 to 21, after 30,000 other names, grow the table five times,
  which is one step of 86 to 120 ms as the literals of one cell and 80
  to 142 ms between two safepoints as a `hasattr` loop. The step
  oracle's four rows for these are `Open`. The fix, growing and
  pruning a slice at a time, is not in this change.
- A session held without `reset()` keeps an intern table at the largest
  size it grew to, also once its names are dropped: about 130 names
  crowded on one place of every table leave 4,194,304 slots, 32 MiB of
  the session's memory limit, a 33.6 MB image, and 3.8 ms more in every
  later collection [M, `--release`]. No collection shrinks it (a guest
  could then grow and shrink it in a loop); `reset()`, `reset_to` and a
  template restore give it back.
- A task with many waiters (done callbacks, gathers that hold it)
  cancelled many times by separate `cancel()` calls pays a read of its
  waiters at each call, which hands the cancel message to the gathers
  whose last child it is: N callbacks cancelled N times take about 3.4
  times as long as before this release at equal fuel (0.39 s against
  0.11 s at 10,000, 3.15 s against 0.92 s at 30,000 [S, the review,
  release builds]). Each call is a short step; within one cancel the
  reads count toward its step's work, so no step is long. Remembering
  which gathers already hold the message would need image state and is
  not built.
- A `SystemExit` or `KeyboardInterrupt` that leaves a task: two
  differences from CPython remain, found by the asyncio review and not
  fixed (owner's ruling). `asyncio.run` still raises the exception in
  both. CPython cancels every pending task directly at the escape as
  well as through the main task, so `cancelling()` reads 2 on a task
  the main task's cancel also reaches, and 1 here. And when the
  exception leaves in the loop iteration where the main coroutine ends,
  with another task pending, CPython 3.14.7 raises `RuntimeError: Event
  loop stopped before Future completed.` instead; here the exception
  itself is raised. Why not: cancelling every task at the escape is one
  native step with no bound. A prototype of it (nine lines, a cancel of
  each other task at the escape) made 36,000 tasks in 40 chains of 900
  one step 487 to 495 ms past the deadline, against 129 ms without it
  [M, release build, `MM_STEP_MS=50`], and the two differences go
  together: the first alone makes the second's counts worse.
- After a task awaited itself, CPython 3.14.7 raises `RuntimeError:
  await wasn't used with future` at any later `await` of that task
  while it is pending; here a second self-await raises `Task cannot
  await on itself` again and another task awaits it normally. The
  task's repr in the message lists no callbacks.
- With an async generator to close and no task left, the end of
  `asyncio.run` makes fewer loop iterations than CPython: a `call_soon`
  chain runs links 0 to 3 here and 0 to 7 on CPython 3.14.7, so a
  callback queued late there is dropped. Not new with the fix for
  callbacks queued as the main coroutine ends (own case 597) [S, the
  review].
- A gather made after its last listed child, a task that cancelled
  itself with a message and caught it, had already returned: when the
  gather is cancelled, CPython 3.14.7 raises `CancelledError` with that
  message (the task's `_cancel_message`, kept after it is done); here
  the message is gone once the task's result is set, and the gather
  raises `CancelledError()`. A gather pending at the cancel gets the
  message (own case 598). Keeping a done task's message is image state
  and is not built [M, rv seeds 1029, 1656 and 1697 reduced; 1020 and
  2068 read as the same, E].
- Differences from CPython older than this release, found by the review
  of the CPython fixes and not fixed [S, that review; the same on
  17a2daf]: `gen.throw(exc)` and `gen.close()` overwrite a `__context__`
  the program set on the exception by hand; `close()` through `yield
  from` passes the inner generator's `GeneratorExit`, and its context,
  outward; a `StopIteration` raised by a resumed generator gets a
  `__context__`; a `call_soon` callback sometimes runs one loop step
  early; `asyncio.gather(coro)` outside a running loop is accepted.
- A run that leaves 800,000 or more async generators unfinished with
  something to run when closed (a `try`, `with` or `async with` open at
  their `yield`) has native steps past the 50 ms bound: the list of
  tracked generators is walked whole in one step, by `track_asyncgen`'s
  prune each time its length reaches a power of two and by
  `take_asyncgens` at the run's end. At 800,000 a step ran 50 to 51 ms
  past its deadline in 2 of 4 runs, at 1,600,000 52 to 67 ms in 4 of 4
  [M, shipped codegen]; 200,000 and 400,000 pass. The step oracle's row
  for 1,600,000 is `Open`. Before this release such generators were not
  tracked, or closed.
- A `bytearray` with spare capacity that opens a gap near its start in
  place (`b.insert(0, x)`, `b[0:0] = ...` on 64 MiB never written) is one
  step of 96 to 97% of the 50 ms bound, with glibc and with musl's
  `malloc`, and over it on glibc in 3 of 15 runs [M]: the step
  first-touches 64 MiB of pages. The step oracle's three rows for it are
  `Open`. The fix, moving the tail a step at a time, is not in this
  release.
- A dict of 2^20 entries or more that grows with less than 1/32 of the
  memory limit to spare grows in one step, which moves every entry: 35
  to 81 ms for 2^20 colliding keys filled beside a 46 MiB bytearray,
  over the bound in 14 of 72 runs on glibc, musl's `malloc` and
  mimalloc [M]. The step oracle's row for it is `Open`. A growth with
  more memory to spare goes on in steps.
- With mimalloc on musl, a native that builds a list past 4M items
  doubles its buffer in one step: a new 64 MiB block and a 32 MiB copy,
  20 to 22 ms or, when mimalloc maps the block's pages fresh, 45 to 47
  ms [M], past the limits of 38 to 41 ms a release gate's machine set
  [S]. The step oracle's row for it (`V.rsplit(P)` of 60M chars) is not
  judged with mimalloc; with glibc and with musl's `malloc` it passes
  [M].
- On musl, recorded agent sessions take 54% more engine time in memory
  and 82% more with a snapshot and restore on a fresh `Engine` at every
  host call (snapshot 2.8×, restore 1.7×) than on glibc on the same
  machine: musl's `malloc` maps and unmaps every allocation of 128 KiB or
  more (644 K `mmap` calls against 2.5 K), and its `memcpy` and `memcmp`
  are slow on the small copies the snapshot codecs make. mimalloc as the
  global allocator, which this repository's `mm` and `mm-cell-worker`
  now register there, leaves +14% and +42% [M].
- A start at the wall reclaims dead code, and with it the names only
  that code held; a later cell that uses such a name again (the fill's
  `append`, a loop's `pop`) can be refused at the wall where 0.0.2,
  still holding the dead code, ran it: 20 of 6,000 random sessions at 2
  to 8 MiB, against 305 where 0.0.3 runs a cell 0.0.2 refused [M].
- A session at its wall on live data collects at every start refused
  part way (one full collection, 47 ms a start at 256 MiB, where 0.0.2
  refused it without one), and a start that completes takes 9 to 17 ms
  more for reclamation's reference scan: 67 ms mean on a 256 MiB live
  heap of 4M strings, against 50 ms [M].
- `mm-wasm-host`: an output sink slower than about 2.3 ms a call can
  still run a requested park's grace out for a cell that prints in a
  loop, as in 0.0.2: every sink call that crosses an epoch tick counts
  one, and the next park check can be 65 `print` calls away (64 MiB
  limit; a 3 ms sink traps after about 49 calls) [M].
- A collection step is not yet bounded where every task runs between
  collections. A collection skips the frames of an asyncio task that has
  not run since its dead registers were last cleared, so with tasks that
  stay blocked the longest step is no longer than before 0.0.2's
  dead-register clearing; but the first collection after every task ran
  walks all their frames. With 1,000 tasks of 500 frames each waking
  between collections, the longest collection call is 44.4 to 46.5 ms
  natively against 34.3 to 36.9 ms on 71b9c5b, the build before the
  clearing, and on wasip1 the first step over 60 ms reads 60.3 to 63.5
  ms where 71b9c5b stayed under 60 ms [S, the GC design review's b4
  measurements, on an earlier base; not rerun]. Marking each caller
  record cleared instead of each task would bound it.
- A `UnicodeEncodeError` raised by encoding an instance of a `str`
  subclass holds the plain `str` as its `object`, where CPython's holds
  the instance itself (`e.object is s`).
- Carried from 0.0.2, checked on this release's tree:
  - Restores are still not fully transparent (docs/spec.md §5.1,
    guarantee 4). A snapshot collects first, so near the memory limit
    a session that was snapshotted or restored can end with another
    outcome or fuel than the plain run. An operation that fails part
    way for memory is charged for what it did, so a snapshot can move
    the fuel total (not re-measured). Indexing or searching a long
    non-ASCII str is charged its char-position walk again after every
    snapshot: `conformance/own/419` spends 251,845 units unparked and
    parked, and 262,808 with a snapshot every 5,000 units [M].
  - Memory freed inside a cell is not always reused by that cell: after
    a fill to `MemoryError` and `del xs`, an `import json` or `from
    collections import Counter` as the next statement raises
    `MemoryError` again at 256 MiB, also after `gc.collect()`, where
    python3.14 completes; with a `print()` between them it runs [M].
    The next cell recovers.
  - Steps past the 50 ms bound: a greedy `(a|b)*c` over 450,000 chars
    and more (228 to 327 ms per slice end at 0.0.2 [M]) and
    `MemoryError` past about 650,000 chars where CPython completes
    (`re.fullmatch('(a|b)*', 'ab' * 653_000)` [M]); `del b[::2]` on a
    64 MiB bytearray and single dict lookups, `map(d.get)`, `%`,
    itemgetter, comparisons and items views over many colliding keys
    (69 to 80 ms at 0.0.2 [M]; their code is unchanged, not
    re-measured).
  - Restoring a forged image can hang instead of being refused (not
    re-checked; nothing since 0.0.2 changes it).
  - Smaller differences from CPython [M]: no `locals` builtin; dict
    bulk operations never raise `dictionary keys changed during
    iteration` (`s.update(d.keys())`, `s | d.keys()`,
    `x.update(d.items())` under an `__eq__` that swaps a key), and some
    results depend on the table's layout; `BaseException.__str__`
    called unbound skips the receiver check (`BaseException.__str__(1)`
    is `''`), has no `__get__`, its `__qualname__` is `'__str__'` and
    it quotes a `KeyError`'s key; `True + I(1)`, `0.5 + I(1)` and
    `J(1) + I(1)` call an int subclass's `__radd__` where CPython does
    not; `in`, `find`, `count`, `index`, `rfind` and `rindex` on
    `bytes` and `bytearray` refuse an object with `__index__`;
    `add_done_callback(cb, context=ctx)` does not run `cb` in `ctx`.
- Found while fixing the dict merge, older than this release [M]: a
  merge into a dict that is empty when it starts (`dict(d)`,
  `d.copy()`, `{**d}`, `{} | d`) compares keys whose hashes collide,
  where CPython copies a source with few or no deleted entries without
  comparing, so an `__eq__` with a side effect runs here only (docs/
  user-guide.md); and `f(**m)` refuses a key that is an instance of a
  `str` subclass with `TypeError: keywords must be strings`, where
  CPython takes it.

## 0.0.2 (2026-11-18)

The second release, from `7e59d6c` (this entry as of 2026-11-18). Every API may have changed since 0.0.1, and images written
by 0.0.1 do not restore: the build ids below are new.

### Build ids

A snapshot restores only on a build with the id that wrote it [M, on
the release commit, `micro-monty`'s `build_id` example]:

- `06717fdeb70bb48b5e5461b21b1816428052fc4f71846c8b79cefbb14713231d`: the facade's default features: an
  embedding with no opt-in module, the shipped mm-wasm guest and the
  bundle guest, and `mm-cell-worker` built on its own.
- `099c0eda0275bba7194dc97691e2f5e475b416f4e86c75d58f2da4bdcb9e0a06`: with `mod-uuid`, `mod-unicodedata`,
  `mod-html-entities` and `mod-ast`, as `mm` (native and `wasm32-wasip1`)
  builds it, and any binary built together with `mm`.

### Published crates

The same six as 0.0.1, at 0.0.2 and pinning each other with `=0.0.2`:
`micro-monty` and `mm-core`, `mm-compile`, `mm-parse`, `mm-engine` and
`mm-stdlib`. Still not published: `mm-cli`, `mm-cell-worker`,
`mm-wasm-abi`, `mm-wasm-guest`, `mm-wasm-host` and `mm-wasm-alloc`. The
GitHub release also attaches the two mm-wasm guests.

### Added

- `xml.etree.ElementTree` (features `mod-xml`, default on): CPython's
  Element, ElementTree, ElementPath paths, TreeBuilder and serializer over
  a small non-validating parser in place of expat, with expat's messages,
  codes and positions for `ParseError`. It expands the predefined
  entities, character references and a DOCTYPE's internal entities; no
  `iterparse`, `XMLPullParser`, `canonicalize`, `xml.dom` or `xml.sax`.
- `email.utils`'s date functions (`mod-email`, default on):
  `parsedate_to_datetime`, `parsedate`, `parsedate_tz`, `mktime_tz`,
  `formatdate` and `format_datetime`. No address or message parsing.
- `html.unescape` in a build without `mod-html-entities` resolves HTML 4's
  252 named references (CPython's `html5` entries for them, with and
  without the semicolon), not only the five of `escape()`.
- The codemode census passes 1,722 of 1,722 CPython-passing solutions on
  the default build (1,701 before). `hello.wasm` +17,780 B, native `hello`
  +18,432 B [M]. The default build's id moves.

### Changed

- Shipped `wasm32-wasip1` modules (`mm`, `hello`, `roundtrip`, the wasip1
  guests) go through `wasm-opt -Oz` with inlining capped at 16 KiB per
  function: wasmtime runs fib in 4.9% and closure in 7.5% fewer guest
  instructions (bench geomean 0.975), and `mm.wasm` grows 729 B [M].
  `wasm32-unknown-unknown` modules, what V8 runs, are byte-identical. The
  arguments have one owner, xtask's `wasm_opt_args`, and one entry,
  `cargo xtask wasm-opt TARGET IN OUT`, which
  `hosts/js/scripts/build-guests.py` now runs, so building the guests
  needs binaryen 133 exactly and a built xtask.

- A host record's fields read as its fields whatever their names: a field
  named `count` or `index` returned the tuple method before. Each field is
  a property, as in a namedtuple, and the class has `__match_args__`, so
  `case R(a, b)` matches positionally.
- `import xml` and `import email` no longer carry a redirect hint;
  `HintGroup::XmlEmail` covers no modules and keeps its key (`xml`), so a
  host that sets it still succeeds.
- A host `Record`'s names are checked as `collections.namedtuple` checks
  them, in its order: `ValueError` with its messages (was `TypeError`),
  and `SyntaxError` for fields NFKC makes equal, such as `ﬁ` and `fi`. A
  field name holding a character whose NFKC micro-monty does not carry,
  such as `ℌ`, is refused with the lexer's `SyntaxError`.
- `collections.namedtuple` refuses two fields NFKC makes equal with
  CPython's `SyntaxError` (after its `defaults` check) where micro-monty
  carries the mapping: fullwidth ASCII, mathematical Latin letters and
  digits, the Latin ligatures, `ſ`, `ª`, `º`, `µ`. Characters
  micro-monty maps are replaced and the rest kept, so `['café', 'á']` is
  accepted and `['ｅ\u0301', 'e\u0301']` refused, as in CPython, but
  pairs CPython refuses are accepted too: of the 3,640 single code points
  whose pair CPython refuses, micro-monty refuses 761 and accepts 2,879
  (`ℌ` and `H`, CJK compatibility ideographs, Arabic presentation forms),
  and composed sequences such as `['é', 'e\u0301']`. Such fields never
  collide: each reads as itself. Where a refused field keeps a character
  CPython's NFKC changes, the message names micro-monty's key
  (`'e\u0301'` where CPython names `'é'`); the offsets are CPython's.
- `str.isidentifier` is exact for Unicode 16 without `mod-unicodedata`
  (it accepted `x²` and refused `a·b`): XID_Start and XID_Continue tables
  of 4,388 B. With the name check, `hello.wasm` +6,357 B, native `hello`
  +6,176 B [M].
- `mm-compile`'s `CompileError` is boxed: it is now
  `CompileError(Box<ErrorData>)`, and its `kind`, `msg` and `pos` fields
  moved to the new public `ErrorData`. Reads such as `e.msg` still compile
  through `Deref`; a struct literal becomes
  `CompileError::from(ErrorData { .. })`, and moving a field out needs a
  clone. A `Result<(), CompileError>` shrinks from 56 to 8 bytes on x86_64.
  The shipped `hello.wasm` falls by 54,039 B and native `hello` by
  42,912 B [M]. The facade's `micro_monty::CompileError`, the mm-wasm ABI
  and the build id do not change.
- `SessionTemplate::instantiate` restores its image checked once per
  template, then skips the validation walks (strings, references, dict
  indexes, bytecode, generators, native steps) and keeps the checksum,
  the bounds checks done while reading and the memory charges. A
  template from `from_image` is checked by that call; one from `capture`
  by its first instantiation. A tools template (eight typed host
  functions, `json`, `asyncio`) instantiates in 77.8 µs instead of
  175.1 µs, and restore Ir falls 49–66% [M]. `Engine::restore` stays fully
  checked. The build id moves.
- Images refer to the code of the prelude's units (the json and asyncio
  classes and functions, for one) by the unit's place in the packed
  prelude, as they refer to bundled modules' code, instead of storing it:
  a tools template's image is 85,313 → 78,972 B. A restore takes the
  unit's decoded program from the engine's module cache, or decodes it
  once and offers it there, and charges the session the same either way.
  A tools template's checked restore falls from 1.75M to 0.96M Ir
  (175.1 to 80.2 µs), a trusted instantiation to 0.43M Ir (39.5 µs) [M].
  The build id moves.
- Imports intern less. A loaded code keeps its interned name and
  qualified name, so making a function no longer interns them. A
  program's load interns each distinct string once. The intern table
  grows and probes without revalidating each slot. Per session [M]: the
  five-module cell (`json`, `re`, `collections`, `asyncio`, `datetime`)
  falls from 13.11M to 11.13M Ir, `import json` from 1.28M to 1.22M Ir,
  and `startup` from 0.585M to 0.554M gated Ir. Images carry each
  code's two names, so restores read 16 more bytes per code: a codemode
  template's image is 3.1% larger and its trusted restore 4.8% slower in
  Ir. The build id moves.
- A session no longer stays unable to start a cell after memory filled:
  a cell that filled the heap and dropped its data left garbage nothing
  collected, so every later cell, and `reset` and host definitions beside
  that garbage, failed with `MemoryError` and fuel 0 (older than 0.0.1). A
  cell start on a heap at its wall now collects first, uncharged and
  outside the step bound: 7–34 ms over 256 MiB of garbage, 38–105 ms over
  256 MiB live, repeated at each start while the heap stays there, also
  when the cells succeed (about 26–32 ms a start with 256 MiB of live
  strings) [M]. `reset` over a heap full of live data still fails.

### Measured at release [M]

On the release commit's tree (`7e59d6c` with the version bump):

- 546 of the 568 CPython-scored cases of Monty's test corpus
  (`conformance/results/micro-monty.md`), as at 0.0.1.
- 2,841 recorded cells from 160 real code-mode sessions replay as
  `conformance/codemode/real/results/gate.jsonl` records them
  (`gate.py --check`): the same 53 cells as at 0.0.1 differ from their
  recording, each with its reason there.
- The codemode census: 1,722 of the 1,722 CPython-passing solutions pass,
  with CPython's tool calls batch by batch (`conformance/codemode`).
- Shipped sizes (`cargo xtask size`), against 0.0.1: `hello.wasm`
  2,233,281 B (−38,688 from 2,271,969), native `hello` 2,413,200 B
  (−77,120 from 2,490,336), `mm_wasm_guest.wasm` 2,324,026 B (−34,846
  from 2,358,872), `mm_wasm_guest_bundle.wasm` 2,322,562 B (−34,745 from
  2,357,307).
- Instructions against v0.0.1's own counts, the pre-tag forms of the Ir
  gates:
  - Gated native Ir on the shipped `mm` (`native-ir --base v0.0.1`):
    `startup` 0.540M against 0.584M (−44,129 instructions), the programs
    0.9904 (`interp`) to 1.0076. Two are past +0.5%: `exceptions` 1.0076
    (the bounded-step and memory work, accepted in `763db34`) and `dict`
    1.0066 (1,163.2M to 1,170.8M), the sum of the cycle's dict and set
    work, each step inside its own gate: charged set-insert walks and
    table rebuilds (`901e0377`, +0.32%), lookups charging the slots they
    pass (`1827fdcb`, +0.25%), hot functions taken off `optimize(size)`
    (`f147bc0d`, +0.22%), list extend interleaving (`cdf5c099`, +0.21%)
    and twin inserts rebuilt in steps (`6a188bc0`, +0.20%), less the
    cold functions put under it (`01519d07`, −0.19%), the heap's
    medium-block reuse (`1d7c5698`, −0.15%) and Rust 1.100 (−0.09%).
  - wasmtime guest instructions (`wasm-ir --base v0.0.1`): geomean
    0.9932, `startup` −101,801 instructions, the programs 0.9635 (`json`)
    to 1.0054 (`fmt`).
  - V8's generated code on the `wasm32-unknown-unknown` guests (`v8-ir
    --base v0.0.1`): geomean 0.9973 on the plain guest and 0.9972 on the
    bundle guest, the programs 0.9874 (`interp`) to 1.0049 (`str`).
  - The 159 compared real sessions replayed under callgrind against
    v0.0.1's worker (the `replay-ir` gate, which lands after this
    release; run from its own commits over this tree): Ir without the
    allocator 0.9921 in total and 0.9755 at the median, allocator calls
    0.9235 in total; `phase1.codex-sdk-monty.codec-review` diverges on
    this build, as in `gate.jsonl`, and is compared on neither side. Past
    its limits, and recorded here instead of an accept line:
    `phase2.grok-ptc-wasm.todo-census` at 1.0183 (`sessions 1.019`): one
    more full collection with code reclamation at a cell start (three
    against two in the session), because the prelude's globals start
    presized (`0e50b7b`) and move the session across the collection
    threshold, not the parser; and the allocator calls of three
    codex-sdk sessions, 1.0051 to 1.0063 (`sessions-calls 1.007`):
    `collections.namedtuple`'s NFKC check of its field names (`462adb7`)
    allocates and frees a few more blocks per class, 1.2–2.5% more calls
    than before it on those sessions and 0.5–0.6% more than 0.0.1, every
    one freed.

### Known issues

Each was found or carried during this cycle and is planned for 0.0.3;
none is a regression of this release unless it says so.

- Restores are still not fully transparent. 0.0.1 planned all three of
  its restore-transparency fixes for 0.0.2; all three moved to 0.0.3 with
  the collector work they need (docs/spec.md §5.1, guarantee 4):
  - Near the memory limit, an operation the engine does not run again
    after a collection can raise `MemoryError` unparked and succeed after
    a snapshot, or the reverse, because a snapshot collects first.
  - An operation that fails part way for memory is charged for what it
    did, so a snapshot can move the fuel total: +28,672 units (+0.64%) on
    `f(*big, **kw)`, and 11% less fuel with `ok ME ok ME ok ME` for six
    such calls that print `ok` six times unparked [M].
  - Indexing or searching a long non-ASCII str is charged its
    char-position walk again after every snapshot: +9,775 units with
    snapshots and no restore, +826 more with restores, on
    `conformance/own/419` [M].
- A register that an ended statement left a value in can keep that value
  alive: a call or a display allocates its slots before it evaluates an
  argument, and a generator's saved frame keeps what its last `yield`
  saved, also while it runs. So a program that drops one large object
  and makes another can raise `MemoryError` where python3.14 completes:
  `n = len(load())` and then `m = len(load())`, with `load()` returning
  three 50 MB bytearrays, under the default 256 MiB limit [M]; the same
  through an unpack or a method load that runs Python code, and through
  a generator's temporaries. Whether it does can depend on where a
  snapshot's collection fell, a regression of this release (the live
  top it added to collections): with 20,000 statements between the two
  loads, `MemoryError` at fuel 4,974,841 unparked and `ok 3 3` at
  4,707,521 with a snapshot every 13, 997 or 5,000 parks, restored [M].
- asyncio near the memory limit can drop an entry it accepted: a done
  callback, a `call_soon` handle, a timer or a task's first step that has
  no room to start is lost without an error (2 callbacks and 2 `call_soon`
  entries at 6 MiB [M]). The fix moved to 0.0.3 whole.
- Memory freed inside a cell is not reused by that cell: after a
  `MemoryError` and `del xs`, a later statement of the same cell can raise
  `MemoryError` again (`print`, `import json`, `from collections import
  Counter` at 6 and 16 MiB) where python3.14 completes, because nothing
  allocated since the last collection. `gc.collect()` after the `del`
  works around it; the next cell recovers (Changed, above) [M].
- While live data fills the heap to its wall, every cell start runs a full
  collection, also when the cells succeed: 26 to 32 ms a start with
  256 MiB of live strs, 203 cells in 6.9 to 7.1 s against 1.1 to 1.2 s on
  the build before [M]. This is the cost of letting a session run again
  after memory filled (Changed, above).
- `Session::reset` over a heap full of live data returns `MemoryError`
  and resets nothing, so it cannot recover such a session; beside garbage
  it succeeds [M]. Older than 0.0.1.
- Two kinds of garbage are still left beside a full heap with nothing
  that collects them, so the next cells fail with `MemoryError` and fuel
  0 as before this release's fix: the constants of a start whose program
  load was refused part way (at 6 MiB, two failed starts of a cell with
  a 200 kB literal leave 400 kB less memory), and the constants of dead
  cells' code that a reclamation between cells drops after its own
  collection (8,000 dead string constants, then a live fill to a caught
  `MemoryError`: the next three cells fail at 64 MiB) [M]. A cell that
  loads without allocating, or `gc.collect()` in one, recovers.
- A run that was parked once has 24 bytes less memory than one that never
  stopped, so at a memory limit its `MemoryError` can come one step
  earlier (25,962 against 25,961 entries in a 6 MiB reproducer) [M].
- A coroutine driven by hand with `send()` confuses its handled exception
  with its caller's. Started by `send()` inside the caller's `except`
  block, it takes the caller's exception as its own: after that handler,
  `sys.exc_info()` in its body reads it, an exception thrown in takes it
  as `__context__`, and a bare `raise` re-raises it where CPython raises
  `RuntimeError` [M]. Suspended inside a handler of its own and run on
  after the caller left its handler, it leaves that old exception as the
  caller's handled exception when it returns, raises, is thrown into or
  is closed: the caller's `sys.exc_info()` reads it for the rest of the
  module, later exceptions take it as `__context__`, and it stays alive,
  so a large one can end in `MemoryError`. A generator, and a coroutine
  after a handler in its body that began under an earlier `send()`, see
  that stale exception until they return, raise or are closed. Older
  than 0.0.1.
- `UnicodeDecodeError` and `UnicodeEncodeError` have no `encoding`,
  `object`, `start`, `end` or `reason`, and their `args` is one message;
  so `xml.etree.ElementTree` reports ill-formed bytes with
  `AttributeError` instead of `ParseError` [M].
- Generator methods: called unbound on an object of another type, such
  as `type(gen()).close(d)`, they do not raise `TypeError` and write a
  generator's slots into it (a dict `{'a': 1, 'b': 2, 'c': 3}` reads
  `{'a': None, None: None, 'c': 3}`) [M]; `close()` on a generator that
  has not started, inside an `except` block, empties the handled
  exception [M]; `throw()` into one that has not started, and `athrow()`
  or `aclose()` on such an async generator, keep its arguments alive as
  long as it lives.
- Steps past the 50 ms bound on this release's reference host [M]:
  `del b[::2]` on a 64 MiB bytearray (69.4 to 70.7 ms); a greedy
  `(a|b)*c` over 450,000 chars and more (228 to 327 ms per slice end, and
  `MemoryError` past about 650,000 chars, where CPython completes); a
  collection with 1,000 tasks of 500 frames that all run between
  collections (44 to 47 ms, past 60 ms on wasip1); single dict lookups,
  `map(d.get)`, `%`, itemgetter, comparisons and items views over many
  colliding keys (55 to 80 ms). Tuples of millions of items, each in one
  step [M, on e54f65f]: `except t` with 8,000,000 classes (206 ms); the
  fields `OSError.errno`, `StopIteration.value`, `SystemExit.code`,
  `ImportError.msg` and `SyntaxError`'s read from such an `args` (73 ms
  a read, 563 ms for `SyntaxError.filename`); a call that takes such a
  `__defaults__` (85 ms); `isinstance(x, t)` (254 ms to 2.0 s); and
  `isinstance` or `except` over a class chain thousands deep (110 to
  258 ms).
- Restoring a forged image can hang instead of being refused.
- Smaller differences from CPython: no `locals` builtin; dict bulk
  operations never raise `dictionary keys changed during iteration`, and
  some results depend on the table's layout; `BaseException.__init__` and
  `__str__` called unbound skip the receiver check, `__get__`,
  `__qualname__` and `KeyError`'s quoting; `True + I(1)`, `0.5 + I(1)` and
  `J(1) + I(1)` call an int subclass's `__radd__` where CPython does not;
  `in`, `find`, `count`, `index`, `rfind` and `rindex` on `bytes` and
  `bytearray` refuse an object with `__index__` with `TypeError`, where
  CPython takes it; `add_done_callback(cb, context=ctx)` does not run `cb`
  in `ctx`; `copy.copy` and `copy.deepcopy` of an `AttributeError` lose
  its `name`, and a shallow copy of an `OrderedDict` subclass instance
  loses its attributes [M].

## 0.0.1 (2026-11-12)

The first release: the engine, its Rust SDK, the `mm` CLI and an mm-wasm
guest, from a from-scratch implementation of
docs/spec.md (v4) built from 2026-10-31 (this entry as of 2026-11-12).

### Build ids

A snapshot restores only on a build with the id that wrote it [M, on
e1328bf, `micro-monty`'s `build_id` example]:

- `538462b891323bfea7e92dcee4d3b0351097aa276cfb2abb5403bf2000fc8b58`:
  the facade's default features: an embedding with no opt-in module, the
  shipped mm-wasm guest and the bundle guest, and `mm-cell-worker` built
  on its own.
- `5039e83da95c8c6dcd983f748a11178e31fd4ccaa936f84e4adf428a304f54a8`:
  with `mod-uuid`, `mod-unicodedata`, `mod-html-entities` and `mod-ast`,
  as `mm` (native and `wasm32-wasip1`) builds it, and any binary built
  together with `mm`.

### Published crates

`micro-monty` (the facade and SDK) and the five crates it is built from,
`mm-core`, `mm-compile`, `mm-parse`, `mm-engine` and `mm-stdlib`. They pin
each other with `=` requirements, as one engine; the five internal crates
have no API guarantees of their own. License `MIT AND PSF-2.0 AND Unicode-3.0`; every package ships
LICENSE, THIRD_PARTY.md and its README. Not published yet: `mm-cli`,
`mm-cell-worker` (a local integration-test worker; its protocol crate is
unpublished),
`mm-wasm-abi`, `mm-wasm-guest`, `mm-wasm-host` and `mm-wasm-alloc`.

### Engine

- A Python 3.14 subset for code that LLM agents write: classes with C3
  inheritance, `super()`, properties and metaclasses; generators,
  coroutines, async generators, `async for`/`async with`; `match`
  (PEP 634); `except*` and exception groups; f-strings; arbitrary-precision
  ints, complex and `bytearray`; `__import__` over the bundled and host
  modules. Out of scope by design: `exec`/`eval`,
  threads, `weakref`, `__del__`, `__slots__`, a user `__getattribute__`
  and ambient I/O; not yet
  supported: `memoryview` and PEP 695 `type` aliases (docs/sdk.md,
  "Limitations").
- Its own parser (`mm-parse`, checked against ruff's on every corpus file by
  `cargo xtask parse-diff`), an accumulator-register bytecode with `match`
  dispatch, and a NaN-boxed arena heap with a tracing GC, all in safe Rust
  (`unsafe` is forbidden in every engine crate).
- Pause-anywhere: a cell parks at any safepoint and any call depth on fuel,
  a deadline or a park request, and on every host call; nothing native
  holds a second dispatch loop on the Rust stack.
- CPython 3.14's error text: tracebacks with column carets, "Did you mean"
  hints and SyntaxError messages, checked against CPython 3.14.7.
- Bounded resources: one limit per exhaustible resource (memory, fuel,
  recursion, text, host-argument size). Some caps are fixed whatever
  `Limits::memory` allows and raise `MemoryError`: one object holds at
  most 64 MiB of data or slots (`mm_core::MAX_OBJECT_BYTES`; a list of
  8,388,608 items, a dict of 2,097,152 entries), an int at most 2^26 bits,
  a superlinear int operation estimated past 45 ms is refused before it
  starts (`intops::WORK_MAX`), `ast.parse` takes at most 32 KiB of
  source and `tokenize` 64 KiB, and a `unicodedata` run with no
  normalization boundary at most 65,536 characters. A source over
  256 KiB (`MAX_SOURCE_BYTES`) is a `CompileError`. Guest input never panics the
  engine; every guest-reachable error is a Python exception, and every
  Rust recursion is iterative or depth-counted.
- Fuel in proportion to work: natives charge for their results, byte work
  and walks; long sorts, `math.factorial`/`perm`/`comb` and big-int
  operators ask for their cost before starting; iterators are gathered
  and long sorts merged a chunk per step, and the compiler puts checks in
  straight-line code, so fuel, deadlines and park requests are seen
  inside them (docs/spec.md §5, §8.6). Collections charge none, and fuel
  totals match across targets; with `Session::set_gc_yield`, which
  `drive_async` and hosts/js's sliced driver turn on, a collection step
  ends a fuel slice instead (the optional `mm_set_gc_yield` export).
- Bounded native steps: at the default limits no native step runs longer
  than about 50 ms between two safepoints on the sites
  `crates/micro-monty/tests/steps.rs` marks `Bounded`, which
  `cargo xtask check` times, so a deadline or park request waits at most
  about that long. Every row is `Bounded`; full collections, snapshots,
  restores and compilation are not steps (docs/spec.md §5.1).
- Memory in proportion to the limit: while a cell runs, the Rust heap
  stays within 2.5 × `Limits::memory` + 16 MiB for any guest input
  (measured worst 2.01 × [M]). `Session::compile` charges a cell's parse
  and compile to the session too, so a cell too big for the memory left
  is a `MemoryError` (docs/spec.md §11).

### Stdlib

55 bundled modules in the default build (about 2.2 MB; `hello.wasm`
2,271,773 bytes [M] on e1328bf), plus `sys`, `math`, `cmath` and the
builtins, and `ast`, `uuid`, `unicodedata` and `html.entities` as opt-in
features. Every bundled module has a `mod-*` feature (`sys`, `math` and
`cmath` are always built); a module brings the modules it imports. Rust
for builtin types and data-proportional work (`json`, `re`'s matcher,
`hashlib`, `struct`, the datetime parsers); Python adapted from CPython 3.14
for the rest, compiled to bytecode at build time.

### Durability

- FULL snapshots of a session at any stop, validated structure by structure
  on restore (`SnapshotError::Corrupt`, never a panic), with an XXH64
  trailer. Snapshot format 1.
- Same-build-id restore only: a 32-byte build id is compared on restore
  (`SnapshotError::Incompatible`). It hashes what an image's meaning rests
  on, not the source: the snapshot codecs, the declared layouts (every
  `const` and `#[repr]` item of the engine crates), the opcode, native,
  type and native-step tables, the prelude's and enabled modules' bytecode
  and a layout epoch. A later build that changes no layout restores this
  release's images. Images move between processes and between native,
  `wasm32-wasip1` and `wasm32-unknown-unknown` builds with the same id.
- Session templates (`SessionTemplate`), and an Engine-wide cache of decoded
  modules and host-module code shared by its sessions.

### Host boundary

- `Session::define(HostModule)`: host functions (typed signatures checked
  at the call with CPython's `TypeError` messages, or untyped), host
  classes as immutable values, constants and exceptions, with `.pyi` stubs
  from `Session::stubs()`.
- Host calls return like ordinary functions; `await` and `asyncio.gather`
  give concurrency, with call ids, batches (`Resume::Batch`) and
  `Session::pending()` to re-read the stop after a restore.
- No ambient effects: the clock, entropy, time zones, output and the OS
  hooks (`open`, `os.getenv`, `pathlib`) are the host's.
- `SessionSettings` holds what an image does not carry (output, the wall
  clock, entropy, the zone source, the text cut, `int_bits_text`, GC
  stress); `Session::new_with`, `Engine::restore_with` and
  `SessionTemplate::instantiate_with` take it, so a restored session
  behaves like the one that was saved. `Limits`, `EngineConfig` and
  `SessionSettings` are `#[non_exhaustive]`, with `const` builders on the
  first two, so settings can be added after 0.0.1.

### Binaries and embeddings

- `mm` (`run`, `exec --json`, `resume`, `version`), which the conformance,
  durability and bench gates drive.
- `mm-cell-worker`, an embedding example used in local integration
  testing: a worker for one external cell protocol, as a library
  (`mm_cell_worker::serve`) and a stdio binary with seccomp on Linux.
- The mm-wasm guest (`crates/mm-wasm-guest`, `ABI_VERSION` 1, frozen with
  0.0.1: a release may add a session option or an optional export) with a
  wasmtime reference host (`crates/mm-wasm-host`) and a JavaScript one for
  V8 (`hosts/js`). A session's options are a tagged record that new and
  restored sessions both take, so a restore gets the host-side settings an
  image does not carry. It ships in two builds: the default guest, and the
  bundle guest, which keeps the stdlib and prelude bytecode in custom
  sections that the host serves through `mm_host.bundle_read`, so they are
  not copied into every instance's linear memory (about 330 KB less data
  per instance [M]). A host without that import uses the default guest
  (docs/research/wasm-embedding.md, "Two guests").

### Measured at release [M]

- 546 of the 568 CPython-scored cases of Monty's test corpus
  (`conformance/results/micro-monty.md`).
- 2,841 recorded cells from 160 real code-mode sessions replay with their
  recorded outcomes (`conformance/codemode/real/gate.py --check`).
- Every passing case parked every few fuel units and at every host call,
  each park restored in a new process, and the own cases across native and
  `wasm32-wasip1` (`cargo xtask durability`, `--cross-target`).
- Against the code-mode JavaScript engines: 131 KB of RSS and 0.15 ms per
  new session after setup, 3.3 µs per awaited host call; 1.9× rquickjs's
  native size, and native QuickJS 1.3× faster on the bench geomean
  (docs/research/js-engines-compare.md, at 5df122e).

### Platforms

Tested: x86_64 Linux, aarch64 macOS, `wasm32-wasip1` and
`wasm32-unknown-unknown`. Never run: Windows. Snapshot images are
endian-independent; big-endian was checked only under Miri (README,
"Platform support").

### Known issues

- wasmtime runs the dispatch loop 4–9% slower than it did before
  4fe04e1: Cranelift now spills the linear-memory base pointer in
  `Vm::execute` and reloads it before each opcode fetch. Guest
  instructions rise 8.0% on fib, 10.2% on closure and 6.3% on generators,
  wall time 1.055, 1.087 and 1.042 × [M]. V8 and native builds are
  unaffected by the spill. The last batch before the release moved code
  layout again (guest instructions +1% on fib and closure): against
  7ac25ef, wasmtime wall time is 1.105 on fib, 1.168 on closure and
  1.097 on classes, and V8's and the V8 bundle's fib and closure 5–11%
  slower, on hosts with AVX-512 [M] (docs/sdk.md, "Embedding
  guarantees").
- Restores are not fully transparent (docs/sdk.md, "Other differences
  from CPython"; docs/spec.md §5.1, guarantee 4). Near the memory limit,
  an operation the engine does not run again after a collection can
  raise `MemoryError` unparked and succeed after a snapshot, because a
  snapshot collects first; a snapshot inside an out-of-memory retry wait
  can change the fuel total once per wait (+0.64% on `f(*big, **kw)` at
  256 MiB [M]); and indexing a long non-ASCII str is charged its
  char-position walk again after every restore: 43,313 units unparked
  against 8,687,009 when restored at every 20,011-unit park [M]. Fixes
  are planned for 0.0.2.
