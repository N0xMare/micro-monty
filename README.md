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

Measured at v0.0.5 (`cargo xtask size`, Rust 1.100.0, binaryen 133) [M]:

- **Shipped binary sizes (stripped, `opt-level`, `-Cpanic=immediate-abort`):**
  - Native `hello`: **2,245,304 B** (`-169,344 B` vs v0.0.4).
  - `hello.wasm` (`wasm32-unknown-unknown`): **2,073,141 B** (`-174,280 B` vs v0.0.4).
  - Default Wasm guest `mm_wasm_guest.wasm`: **2,160,507 B** raw (**1,116,533 B** gzip-9 / **959,701 B** brotli-11; `-185,748 B` raw vs v0.0.4).
  - Code-mode bundle Wasm guest `mm_wasm_guest_codemode_bundle.wasm`: **1,970,539 B** raw (**932,528 B** gzip-9 / **780,412 B** brotli-11); code-mode guest `mm_wasm_guest_codemode.wasm`: **1,969,931 B** raw (`-171,755 B` vs v0.0.4).
- **Speed vs CPython 3.14.7 (`bench/`, Core Ultra 7 265K, pinned):** **12 of 17**
  benchmarks beat CPython 3.14.7 on wall-clock median (`startup` 6.94× at 0.81 ms,
  `aio` 3.07×, `loop` 2.92×, `json` 1.98×, `floats` 1.83×, `closure` 1.76×,
  `fib` 1.37×, `str` 1.33×, `dict` 1.29×, `generators` 1.05×, `sort` 1.02×,
  `classes` 1.02×). Sealed-setup minor GC cuts 24 MiB setup-churn worst-step
  latency by **36.6×** (`18.65 ms → 0.51 ms`).
- **Session footprint & templates:** about 95 KB per set-up session and 0.10 ms
  for a new session plus setup [M, v0.0.1; not re-measured since]; native
  `SessionTemplate` caches a post-restore idle VM for fast `memcpy`-fork
  instantiation and `reset_to`.
- **Durable & logical snapshots:** a cell parked anywhere restores in a new
  process, natively or across targets (`native ↔ wasm32-wasip1`), on a build
  with the same `build_id` (1,761/1,761 native runs across 217,208 parks and
  990/990 cross-target runs). Between cells, `Session::export_state` /
  `Session::import_state` serialize build-independent logical state (`MMSTATE`)
  with cycles, sharing, `datetime.*`, and `Decimal`.
- **Conformance:** 100% of the model-written code-mode solutions that pass on
  CPython pass on micro-monty (`1,722/1,722`, `conformance/codemode`), plus
  `495/495` own cases, `726/726` Monty corpus gate parity, and `160` recorded
  real agent sessions (`2,841` cells).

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

Zero runtime dependencies, bundling the shipped `mm_wasm_guest_codemode_bundle.wasm` ABI v6 guest (**1.97 MiB** raw / **780 KiB** brotli-11 `[M]`). See [hosts/js/README.md](hosts/js/README.md) for Cloudflare Workers (`workerd`), browsers, and runtime-agnostic `@micro-monty/wasm/core` + `@micro-monty/wasm/guest.wasm` usage.

**Rust (`crates.io`, `no_std` engine):**

```toml
[dependencies]
micro-monty = "0.0.5"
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
