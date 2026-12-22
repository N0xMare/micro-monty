# @micro-monty/wasm (JavaScript host)

A JavaScript/TypeScript host for the `mm-wasm` v6 guest (`crates/mm-wasm-guest`),
for V8 runtimes: Node, Deno, Bun, browsers, and Cloudflare Workers and Durable
Objects (`workerd`). It follows the reference wasmtime host
(`crates/mm-wasm-host`) call for call, and its tests run that host's scenarios
on the shipped guest. `docs/user-guide.md` covers embedding the guest in
general.

No build step is needed for local development: `src/*.ts` use erasable
TypeScript syntax only, so Node (≥ 23.6) runs them and the test suite directly
and bundlers (Wrangler's esbuild) strip types. `npm run build` emits publishable
`.js` and `.d.ts` files into `dist/` (supporting Node ≥ 20, Deno, Bun, browsers
via the `browser` export condition, Cloudflare Workers via `workerd`, and
runtime-agnostic custom guest loading via `./core` + `./guest.wasm`).

| File | What |
|---|---|
| `src/abi.ts` | The `mm-wasm` v6 codec (`crates/mm-wasm-abi`): names, codes, `valueTag`, values, options record, modules, resumes, progress and errors. Decoders refuse unknown tags. |
| `src/host.ts` | `Runtime` (loaded builds, keyed by build id) and `Session` (one instance each, or K per instance as an opt-in), mirroring `mm_wasm_host`. |
| `src/driver.ts` | The async code-mode loop: sync-by-default async JS tools (`x = tool(...)`), opt-in `{ fn, async: true }` / `async` futures for `asyncio.gather`, fuel slices with yields and a budget. |
| `src/core.ts` | Runtime-agnostic barrel (`@micro-monty/wasm/core`) re-exporting `host.ts` and `driver.ts` (zero `node:*` or `.wasm` imports). |
| `src/index.ts` | Default Node entrypoint adding `createRuntime()` backed by `guests/mm_wasm_guest_codemode_bundle.wasm`. |
| `src/browser.ts` | `browser` entrypoint fetching `guests/mm_wasm_guest_codemode_bundle.wasm` via `fetch` / `WebAssembly.compileStreaming` with zero `node:*` imports. |
| `src/workerd.ts` | `workerd` entrypoint statically importing `guests/mm_wasm_guest_codemode_bundle.wasm` with zero `node:*` imports. |
| `test/host.test.ts` | The reference host's scenarios (`parity.rs`, `upgrade.rs`) with absolute checks. |
| `test/package.test.ts` | Packaging hygiene checks (`LICENSE`/`THIRD_PARTY.md` sync, `exports`/`files` consistency, zero `node:*` imports in core/browser/workerd). |
| `scripts/build-guests.py` | Builds the shipped guests (`default`, `bundle`, `codemode`, `codemode-bundle`) plus `core35` and `nostdlib`, or only `mm_wasm_guest_codemode_bundle.wasm` with `--npm-guest`. |
| `scripts/check-pack.mjs` | `prepack` check verifying `dist/`, synced non-symlink `LICENSE`/`THIRD_PARTY.md`, and the bundled `.wasm` guest before `npm pack`. |
| `scripts/verify-tarball.mjs` | Inspects a packed `.tgz` (exact allowlist, zero symlinks) and runs Node + TypeScript consumer smoke tests against it. |
| `bench/` | Measurements in Node and workerd against pi's codemode on quickjs-wasi; a run writes `bench/results/<date>/` (the earlier runs' data is at `da1c21b5`, and on the `evidence` branch of the private archive `N0xMare/micro-monty-archive`). |

## Use

Install with `npm install @micro-monty/wasm`. On Workers the `workerd`
entrypoint imports a precompiled module. It offers both the async
`createRuntime()` used below and `createRuntimeSync()` for synchronous
initialization, for example in a Durable Object constructor.

```ts
import { createRuntime, run, sessionOptions } from "@micro-monty/wasm";

const rt = await createRuntime();
const s = rt.session(sessionOptions({ limits: { memory: 32 << 20 } }));
s.setOutput((stream, text) => console.log(text));
s.define({
	name: "",
	functions: [{ name: "get_order", params: [{ name: "order_id", kind: "keyword-only", default: null }], dictAsKwargs: true }],
});
s.setupDone();
// Default: both sync and `async` JS tools look synchronous in Python (`get_order(order_id=1)`).
const r = await run(s, "order = get_order(order_id=1)\norder['id']", {
	tools: { get_order: async (c) => ({ id: c.args[0] }) },
	fuelSlice: 10_000, // yield to the event loop every 10k fuel
	fuelBudget: 5_000_000, // stop the cell (before a big native operation) past this
});
// Pass `{ fn, async: true }` (or `async: new Set(["get_order"])`) for `asyncio.gather` fan-outs:
const fanout = await run(s, "import asyncio\nxs = await asyncio.gather(*(get_order(order_id=i) for i in range(3)))\nlen(xs)", {
	tools: { get_order: { fn: async (c) => ({ id: c.args[0] }), async: true } },
});
const image = s.snapshot(); // park a stopped session: store the image, drop the session
const again = rt.restore(image); // later, in any isolate with the same build loaded
```

`run` starts a new cell on an idle session. To continue a stopped cell,
including one restored from an image, import `drive` and call
`await drive(session, options)`. Already pending external futures need an
answer from `onStop`. Both drivers own the session across tools, stops and
yields. Do not call guest operations until the promise settles; `requestPark()`
is safe. For manual control use `pending()`/`resume()` instead.
The driver accepts only own callable tool entries.
A tool's own failure (a sync tool that throws, an async one that rejects)
reaches the cell as a Python exception (`hostError`); an answer that does
not encode or a resume the guest refuses rejects `run`, with the stopped
cell cancelled.

`fuelSlice` must be a positive safe integer; `fuelBudget` must be nonnegative
and safe. The smaller of the cell budget and the session's remaining fuel total
limits what the driver authorizes, also without slicing. A stopped cell is
cancelled with `budget` when the total is exhausted or the next quoted native
charge does not fit. A cell that finished keeps its result even when it used the
last fuel. An operation that charges afterward can overdraw its grant; this is
not a wall-time bound. Sliced runs count that overdraft. Unsliced runs preserve
the guest's configured or queued per-cell fuel, so they use the guest's
saturating total: at exhaustion the reported charge is a lower bound, and any
larger pre-existing session total is exhausted conservatively rather than
restored with unaccounted fuel. A sliced run replaces the queued per-cell grant;
if it cannot start, the subsequent cell uses the configured per-cell limit.

A restore takes the session's host-side settings from its options as a new
session does (the limits, the clock, entropy and zone switches, `textCut`,
`intBitsText`, `gcStress`): pass the options the parked session had. The
text limit, `lastExprValue` and `hostArgs` travel in the image.

**After a session's setup, call `session.setupDone()`.** When a cell starts,
the guest frees code no function refers to any more, with a full collection,
once enough code was loaded since it last did (docs/user-guide.md, "Driving a
session"). The definitions and the bootstrap cell's helpers are in use for
the whole session, so counted, they make that collection run during the
first cells and free nothing. Call it:

- after the `define` calls and the bootstrap cell have finished, before the
  first cell;
- again after `reset()` once the setup has run again.

The mark is in an image: after `rt.restore(image)` of an image taken after
the call (a template) the session is marked already, and one restored from
an image taken before it counts its code as the original did.

It changes no result, output or fuel, and the setup's code stays charged to
the memory limit.

### Typed definitions: define once, then restore

`define` builds typed functions, classes and exceptions natively, without
generating or compiling Python. Snapshots hold the binding tables and typed
module definitions. For many short sessions, define the modules once and
keep `setup.snapshot()` per build id. Use `rt.restore(image)` in any isolate
with that build loaded. If setup was marked with `setupDone()` before
capture, the restored session already has the mark. A
session you keep can `reset()` instead, which keeps its definitions. For
10 / 100 / 500 typed functions of two checked parameters, on the shipped
default guest under Node (the bundle guest is the same within noise) [M]:

| | 10 | 100 | 500 |
|---|---:|---:|---:|
| `define` in a new session | 0.5 ms | 1.7 ms | 4.7 ms |
| `rt.restore(image)` | 1.5 ms | 1.3 ms | 3.1 ms |
| `reset()` of a kept session | 0.1 ms | 0.1 ms | 0.2 ms |
| The image | 52 KB | 122 KB | 465 KB |

Untyped functions (`anySignature`, `untypedModule`) have no signature table.

`exportState({ policy, maxBytes })` exports logical state from an idle
session. The default policy is `"skip"`; omitted or `null` `maxBytes` uses
the session's memory limit, not the instance's linear-memory ceiling.

The low-level API is the reference host's: `define`, `start`, `resume`
(`{ kind: "value" | "error" | "future" | "batch" | "continue" }`), `cancel`,
`reset`, `setupDone`, `snapshot`, `exportState`, `importState`, `pending`,
`phase`, fuel (`setFuel`, `fuelWanted`, `setFuelTotal`), `setDeadline`,
`requestPark`, `directViews` (in `sessionOptions` for opt-in zero-copy outbound
views alongside automatic inbound staging), hints, text cut, time zones,
call log, stubs, host modules, module dunders and the rest. Errors are
`MmError` with `kind` `trap` (the instance is gone: restore the last image),
`compile`, `resume`, `py`, `define`, `snapshot`, `state`, `oom`, `abi` or
`unknown-build`.
Invalid JavaScript argument widths or types are rejected before entering Wasm.
Number-valued fuel inputs must be safe integers. Fuel setters also accept
unsigned `bigint` values in range except the reserved `u64::MAX`: pass `null`
for unlimited fuel. Fuel getters return numbers and reject unsafe results.

### K sessions per instance

By default every session has a wasm instance of its own, as the reference
host does: a trap loses one session. `RuntimeConfig.sessionsPerInstance`
(K, default 1) lets one instance hold up to K sessions. A new or restored
session takes a free slot in a live instance of its build, and a new instance
starts only when none has one. A template can keep an instance live after its
last session is disposed, but that instance is not a pool slot until the
template instantiates a session. `rt.stats()` includes template-only instances
and their linear memory; trapped instances, sessions and bytes are excluded
immediately, even if their handles have not been disposed.

```ts
const rt = await createRuntime({ sessionsPerInstance: 16 });
```

What it buys: the instance's fixed part (the 256 KiB shadow stack, the data
segments, the allocator's slack) is paid once per K sessions. An idle session
costs about 1.57 MB of linear memory alone in an instance and about 0.1 MB as
one more session in a shared one [M]. That memory is reserved, not resident:
on node, a solo bundle-guest instance has 228 KiB resident after `print(0)`
and 856 KiB after a typical recorded session, and at K = 16 a session has
79 KiB and 372 KiB [M]. What it costs:

- **A trap loses all K sessions.** A host callback that throws, a guest
  bug or a stack overflow ends the instance; every session in it then reports
  `isDead` and throws `MmError` `trap`. Sessions in other instances go on.
- **The instance's memory must hold the sum of its sessions' bounds**, and it
  never shrinks while any of them lives. Per session that is about
  3 × `limits.memory` + 16 MiB at worst (docs/user-guide.md), so K × that must fit
  under wasm32's 4 GiB, and under the isolate's 128 MB on Workers: K sessions
  of 16 MiB need up to K × 64 MiB in the worst case, against about K × 0.2 MB
  idle.
- Sessions of one instance run one at a time, which JavaScript does anyway.
  Output, time zones, park requests and deadlines stay per session: the guest
  passes the session id to every import. A callback into an active instance
  gets an ABI error before calling an export, staging input or dropping a
  handle. Catch that error in the callback if execution should continue;
  an exception escaping through Wasm traps the instance. `requestPark()`
  does not call an export and remains safe from a callback.

Values follow Pyodide's mapping: `int` is a `number` when safe, else a
`bigint`; an integral `float` decodes as `Float` (so `2.0` stays a float);
`dict` decodes as a `Map` (Python's order and keys) and encodes from a `Map` or
a plain object; `tuple` is `Tuple`. `toJs()` turns a decoded value into plain
JSON-like data, defining record and mapping keys as own data properties even
when a key is named `__proto__` or `constructor`.

### Which guest

Four guest modules are built (`docs/spec.md` §10.3): the default
`mm_wasm_guest.wasm`, the bundle guest `mm_wasm_guest_bundle.wasm`, the
code-mode guest `mm_wasm_guest_codemode.wasm`, and the code-mode bundle guest
`mm_wasm_guest_codemode_bundle.wasm`. This host runs all four. The bundle
guests keep the stdlib and prelude bytecode out of their data segments, in the
custom sections `mm.prelude` and `mm.stdlib`, which this host reads once per
module (`WebAssembly.Module.customSections`) and serves through the import
`mm_host.bundle_read`. V8 copies data segments into every instance, so a bundle
guest takes about 300–340 KiB less RSS per idle session in Node and workerd
[M]: 228 KiB of resident linear memory after `print(0)` against the default
guest's 564 KiB [M, node 26]. A host without `mm_host.bundle_read` must use a
plain guest: a bundle guest fails to instantiate there. Snapshots cross between
each plain/bundle pair (same build id: `default` ↔ `bundle`, and `codemode` ↔
`codemode-bundle`). `npm run guests` writes all four to `guests/`;
`MM_GUEST=bundle npm test` runs the tests on the bundle guest. `cargo xtask
js-host` (in the release gate) runs the tests on all four guests (`default`,
`bundle`, `codemode` and `codemode-bundle`) without `npm run guests`, and
`cargo xtask wasm-host` tests all five targets including `codemode` and
`codemode-bundle`.

### Differences from the wasmtime host

V8 has no epoch interruption and no store limits, so:

- **No grace interrupt.** A park request (`requestPark()`, or a shared
  `Int32Array` another thread sets, `RuntimeConfig.parkSignal`) is polled via
  `mm_host.park_poll` at bytecode safepoints and mid-step inside chunked native
  and regex operations, parking cleanly without a trap as under wasmtime. Set
  `sessionOptions({ parkPoll: false })` to opt out of `park_poll` imports when
  you never request parks. Truly uninterruptible work cannot be interrupted by
  an epoch trap in V8: bound CPU with fuel slices and `fuelWanted()` (the
  driver does), and rely on the platform as the last resort (a Node worker's
  `terminate()`, the Workers CPU limit).
- **Snapshot and restore cannot park.** A snapshot writes the heap without
  collecting it. A park request or deadline does not stop one, and a
  host's own timeout must not cover a `snapshot()` or `restore()` call: cutting
  one loses the instance and the image. On Workers the platform's CPU limit is
  the remaining bound, so leave room for the largest image a session can make.
- **Deadlines** read `performance.now()`. `setDeadline(null)` clears the deadline;
  a zero or negative delay requests an immediate one. Non-finite delays and
  deadlines beyond the reachable clock range are rejected. On deployed Workers
  that clock stands still while JavaScript or wasm runs synchronously, so a
  future deadline only fires after I/O; use fuel there. Local workerd's clock
  does advance.
- **Pointers are read as `u32`.** V8 passes every wasm `i32` to JavaScript as
  a signed number, so the host reads each pointer, length and offset the guest
  hands over with `>>> 0`; otherwise one at or above 2 GiB of linear memory
  would index the wrong bytes. Only a single Node instance can get that large
  (K sessions, or a limit over about 700 MiB); a Workers isolate cannot.
- **Memory** is capped by the session's `limits.memory` (the arena); linear
  memory grows a little past it and never shrinks while the instance lives.

## Tests and packaging

```bash
npm install
npm run guests        # cargo xtask size --head, plus core35 and nostdlib (portable worktrees)
npm test              # node --test (requires Node >= 23.6 for direct .ts execution)
npm run typecheck     # tsc (TypeScript 7)
```

To build and verify the publishable `@micro-monty/wasm` tarball without
building the extra benchmark variants:

```bash
npm run guest:npm     # builds and stages guests/mm_wasm_guest_codemode_bundle.wasm only
npm pack --dry-run    # runs build + prepack checks (dist/, synced LICENSE/THIRD_PARTY.md, guest)
tgz=$(npm pack --pack-destination /tmp | tail -n1)
node scripts/verify-tarball.mjs "/tmp/$tgz"
```

Package entrypoints (compiled `dist/` supports Node ≥ 20):

- `@micro-monty/wasm`: default Node/Deno/Bun entrypoint (`dist/index.js`),
  Cloudflare Workers (`workerd` condition → `dist/workerd.js`), and browsers /
  browser bundlers (`browser` condition → `dist/browser.js`), all exporting
  `createRuntime()` wired to the bundled `mm_wasm_guest_codemode_bundle.wasm`.
- `@micro-monty/wasm/core`: runtime-agnostic `Runtime`, `run` and `drive` (zero `node:*`
  or `.wasm` imports) for loading custom guest builds or managing
  `WebAssembly.Module` compilation yourself.
- `@micro-monty/wasm/guest.wasm`: the packaged
  `mm_wasm_guest_codemode_bundle.wasm` asset.

`LICENSE` and `THIRD_PARTY.md` are concrete copies synced with the repository
root (checked by `test/package.test.ts` and `scripts/check-pack.mjs`) because
`npm pack` omits symlinks.

## Measurements

```bash
# pi's codemode at the harness's pin, sharing this package's quickjs-wasi 3.6.2:
git clone https://github.com/earendil-works/pi /tmp/eng/pi && git -C /tmp/eng/pi checkout 7d073328
mkdir -p /tmp/eng/pi/packages/codemode/node_modules
ln -s "$PWD/node_modules/quickjs-wasi" /tmp/eng/pi/packages/codemode/node_modules/quickjs-wasi
python3.14 -I bench/run.py --rounds 5     # about 30 minutes; bench/results/<date>/
node --expose-gc bench/node.ts workload mm:default 5    # one measurement
```

`bench/node.ts` runs one measurement per Node process; `bench/worker/` is the
same measurements as a Worker for `workerd serve` (one process per engine and
round), plus a Durable Object that parks a cell in SQLite storage, survives a
killed workerd, and resumes it in a new process. `bench/wall.ts` is the V8
half of `cargo xtask wasm-wall`: the repository's bench programs on one guest
under `node --no-liftoff`.
