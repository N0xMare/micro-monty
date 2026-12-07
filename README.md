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

Tested on Linux x86_64, with glibc and with musl (`x86_64-unknown-linux-musl`,
static), and macOS on Apple Silicon; every other platform is untested.
The shipped GNU/Linux binaries require glibc 2.36 or newer for RELR.

musl runs every case and recorded session as glibc does, but slower: its `malloc`,
`memcpy` and `memcmp` add 54% to recorded agent sessions' engine time in
memory and 82% with a snapshot and restore at every host call [M, 0.0.3];
a global allocator such as mimalloc in the host binary recovers half to
three quarters of it [M]. This repository's `mm` and `mm-cell-worker`
register mimalloc on musl; building them there needs `musl-gcc` (Debian's
`musl-tools`), and mimalloc is compiled with `-mpopcnt`, so the musl
binaries need a CPU with POPCNT (every x86-64 CPU since 2009), which the
Rust target's baseline does not ask for. The step bound (docs/spec.md §5)
holds there on every `Bounded` row of the step-time oracle, which the
release gate runs on musl twice, with musl's `malloc` and with mimalloc.
Two rows are known to exceed the limit on some runs with mimalloc and are
not judged there (they are with glibc and with musl's `malloc`):
`json.dumps(d, sort_keys=True, indent=1)` of a million keys, 53.1 to
65.4 ms against 52.5 to 52.9 in 8 of 8 runs, and a dict of 2^20 colliding
keys filled beside a 46 MiB bytearray, 36.9 to 61.3 ms against 52.5 to
53.2 in 4 of 8 [M]. The wasm
targets `wasm32-wasip1` and `wasm32-unknown-unknown` are supported builds,
gated with the native ones (the facade, the mm-wasm guest under wasmtime,
and snapshots restored across targets).

## Using it

From crates.io, as a library (`cargo add micro-monty`):

```toml
[dependencies]
micro-monty = "0.0.5"
```

The [user guide](docs/user-guide.md) is the crate's documentation: embedding,
host functions, limits, snapshots, the `mm` CLI and wasm hosts.

The `mm` CLI and the `mm-cell-worker` binary (a worker process for the cell
protocol of [plak](https://github.com/N0xMare/plak), an open-source agent
harness; [spec §10.2](docs/spec.md)) are attached to each
[GitHub release](https://github.com/N0xMare/micro-monty/releases) for Linux
and macOS, x86_64 and arm64 each, with SHA256SUMS. From v0.0.4, the
GNU/Linux archives require glibc 2.36 or newer. Releases also attach the
`mm-wasm` ABI v6 guest modules (default, bundle, codemode, and codemode-bundle:
4-export `mm_call` dispatcher, direct wire streaming, opt-in zero-copy
`DIRECT_VIEWS` + `OP_RESERVE_*`, fallible `mm_input` OOM reserve, and `MMSTATE`
idle logical snapshots) and the `@micro-monty/wasm` tarball from
[hosts/js/](hosts/js/README.md) (zero-dependency TypeScript/ESM host for Node,
Deno, Bun, browsers, and Cloudflare Workers / `workerd`). From source, with the
toolchain pinned in `rust-toolchain.toml`:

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
