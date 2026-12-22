# micro-monty

micro-monty is a small, fast, durable Python 3.14 subset engine in safe Rust,
built for code mode: LLM agents that call tools by writing Python cells.
It has no ambient I/O; files, network, clocks and randomness reach Python
only through functions the host provides. A running cell can stop at any
safepoint, at any call depth, and continue later, in the same process or
from a snapshot in another process or on another target. Idle sessions can
also export and import build-independent logical state (`MMSTATE`) across
engine upgrades. Memory, fuel, recursion and output are bounded per session,
with young-segment / sealed-setup minor GC keeping long-lived setup state
out of per-turn collection pauses.

It is inspired by [Monty](https://github.com/pydantic/monty), Pydantic's
Python interpreter in Rust for the same job, and runs Monty's test corpus
as part of its conformance gate.

## Size, speed and specs

Measured at v0.0.6 (`cargo xtask size`, Rust 1.100.0, binaryen 133) [M]:

- **Shipped binary sizes (stripped, `opt-level`, `-Cpanic=immediate-abort`):**
  - Native `hello`: **2,267,352 B** (`+22,048 B` vs v0.0.5).
  - `hello.wasm` (`wasm32-unknown-unknown`): **2,092,669 B** (`+19,528 B` vs v0.0.5).
  - Default Wasm guest `mm_wasm_guest.wasm`: **2,179,848 B** raw (**1,126,090 B** gzip-9 / **967,336 B** brotli-11; `+19,341 B` raw vs v0.0.5).
  - Code-mode bundle Wasm guest `mm_wasm_guest_codemode_bundle.wasm`: **1,980,793 B** raw (**932,462 B** gzip-9 / **779,051 B** brotli-11, `-1,361 B` brotli-11 vs v0.0.5); code-mode guest `mm_wasm_guest_codemode.wasm`: **1,980,155 B** raw (`+10,224 B` vs v0.0.5, `199,693 B` smaller than default).
- **Speed & IR vs CPython and v0.0.5:** At v0.0.5 (`bench/`, Core Ultra 7 265K,
  pinned), **12 of 17** benchmarks beat CPython 3.14 on wall-clock median
  (`startup` 6.94× at 0.81 ms, `aio` 3.07×, `loop` 2.92×, `json` 1.98×, `floats`
  1.83×, `closure` 1.76×, `fib` 1.37×, `str` 1.33×, `dict` 1.29×, `generators`
  1.05×, `sort` 1.02×, `classes` 1.02×); v0.0.6 improves further across every
  IR gate (`wasm-ir` 0.9960× geomean, `startup` −1,216 Ir; `v8-ir` 0.9980×;
  `replay-ir` 0.9988× Ir and **−3.29%** allocator calls; Wasmtime wall time
  `0.972×`). Sealed-setup minor GC cuts 24 MiB setup-churn worst-step latency by
  **36.6×** (`18.65 ms → 0.51 ms`), and the shipped 50 ms step oracle passes
  12/12 across glibc, musl malloc and musl mimalloc.
- **Session footprint & templates:** about 95 KB per set-up session and 0.10 ms
  for a new session plus setup [M, v0.0.1; not re-measured since]; native
  `SessionTemplate` caches a post-restore idle VM for fast `memcpy`-fork
  instantiation (~10 µs trusted fork) and `reset_to`.
- **Durable & logical snapshots:** a cell parked anywhere restores in a new
  process, natively or across targets (`native ↔ wasm32-wasip1`), on a build
  with the same `build_id` (1,764/1,764 native runs across 217,117 parks,
  2,453/2,453 at full `--record` policy, and 990/990 cross-target runs).
  Between cells, `Session::export_state` / `Session::import_state` serialize
  bounded, build-independent logical state (`MMSTATE`) with cycles, sharing,
  `datetime.*`, and `Decimal`.
- **Conformance (CPython 3.14.11 oracle):** 100% of the model-written code-mode
  solutions that pass on CPython pass on micro-monty (`1,793/1,793`
  `conformance/codemode` check), plus `495/495` own cases, `512/568` CPython
  Monty corpus cases (`512/512` on included features; all 56 remaining are
  explicitly omitted/documented), `66/69` runnable host cases, `3,055/3,055`
  overflow-checked Wasm cases, and `160` recorded real agent sessions (`2,841`
  cells).

## Platforms

| Target | Status | Notes |
|---|---|---|
| **Linux x86_64 / arm64 (glibc)** | Tested & shipped | Prebuilt binaries require glibc 2.36+ (RELR). |
| **Linux x86_64 (musl, static)** | Tested & shipped | `mm` and `mm-cell-worker` link mimalloc (`musl-tools`, x86-64 POPCNT CPU ~2009+); see [docs/user-guide.md](docs/user-guide.md) for musl allocator tuning. |
| **macOS (Apple Silicon / x86_64)** | Shipped *(arm64 tested)* | Prebuilt `mm` and `mm-cell-worker` archives in GitHub Releases. |
| **WebAssembly (`wasm32-unknown-unknown`, `wasm32-wasip1`)** | Tested & shipped | `no_std` engine crates; runs in Node, Deno, Bun, browsers, Cloudflare Workers (`workerd`), and Wasmtime, with cross-target snapshots (`native ↔ wasm32-wasip1`). |

Other platforms (including Windows) are currently untested.

## Using it

**JavaScript / TypeScript (`@micro-monty/wasm` — Node ≥ 20, Deno, Bun, browsers, Cloudflare Workers):**

```bash
npm install @micro-monty/wasm
```

```ts
import { createRuntime, run, sessionOptions, toJs } from "@micro-monty/wasm";

const rt = await createRuntime();
const s = rt.session(sessionOptions({ limits: { memory: 16 << 20 }, lastExprValue: true }));
s.define({ name: "", functions: [{ name: "add", params: [{ name: "a" }, { name: "b" }] }] });
s.setupDone();
const r = await run(s, "add(20, 22)", {
  tools: { add: async (c) => Number(c.args[0]) + Number(c.args[1]) },
});
console.log(r.kind === "complete" && toJs(r.progress.completion?.value)); // 42
s.dispose();
```

Zero runtime dependencies, bundling the shipped `mm_wasm_guest_codemode_bundle.wasm` ABI v6 guest (**1.89 MiB** / 1,980,793 B raw, **761 KiB** / 779,051 B brotli-11 `[M]`). See [hosts/js/README.md](hosts/js/README.md) for Cloudflare Workers (`workerd`), browsers, and runtime-agnostic `@micro-monty/wasm/core` + `@micro-monty/wasm/guest.wasm` usage.

**Rust (`crates.io`, `no_std` engine):**

```toml
[dependencies]
micro-monty = "0.0.6"
```

The [user guide](docs/user-guide.md) is the crate's documentation: embedding, host functions, limits, snapshots, feature presets, `no_std` usage, the `mm` CLI, and Wasm hosts.

**CLI (`mm`), worker (`mm-cell-worker`), & standalone Wasm guests:**

Prebuilt binaries (Linux glibc/musl, macOS arm64/x86_64) — including `mm-cell-worker` for [plak](https://github.com/N0xMare/plak) ([spec §10.2](docs/spec.md)) — standalone ABI v6 Wasm guests (default, bundle, codemode, codemode-bundle), and the `@micro-monty/wasm` tarball are attached to each [GitHub release](https://github.com/N0xMare/micro-monty/releases) with `SHA256SUMS`. Or build from source with the toolchain in `rust-toolchain.toml`:

```bash
cargo build --release -p mm-cli --bin mm
target/release/mm run program.py
```

How the engine works is in [docs/spec.md](docs/spec.md); changes per release
are in [CHANGELOG.md](CHANGELOG.md).

## License

`MIT AND PSF-2.0 AND Unicode-3.0`: micro-monty's own code is MIT, and the
crates include code ported from CPython (PSF License) and Unicode data
(Unicode License v3). [THIRD_PARTY.md](THIRD_PARTY.md) lists each, with its
notice; every published crate carries it and LICENSE.
