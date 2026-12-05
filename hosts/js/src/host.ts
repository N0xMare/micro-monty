/**
 * A JavaScript host for the `mm-wasm` guest (crates/mm-wasm-guest) on any
 * runtime with WebAssembly: Node, Deno, Bun, browsers, and Cloudflare Workers
 * and Durable Objects (workerd). It follows the reference wasmtime host
 * (crates/mm-wasm-host/src/lib.rs) call for call, and the API mirrors
 * `micro_monty::Session`. By default one {@link Session} owns one instance
 * (owner decision 2026-11-05), so a trap loses that session only;
 * {@link RuntimeConfig.sessionsPerInstance} opts into K sessions per instance,
 * which saves memory and shares traps.
 *
 * Every call is synchronous, as the reference host's are: a host call is a
 * stop (`host-call`, `waiting`), never a re-entry, so an async tool is
 * answered with `{ kind: "future" }` and later with a batch. `driver.ts` is the
 * async loop a code-mode host runs on top.
 *
 * What differs from wasmtime, because V8 has no epoch interruption and no
 * store limits:
 *
 * - No grace interrupt. A park request ({@link Session.requestPark}, or a
 *   shared `Int32Array` another thread writes, {@link RuntimeConfig.parkSignal})
 *   is polled by the guest through `mm_host.park_poll` every 256 safepoints and
 *   mid-step inside chunked native operations and regex execution, parking
 *   cleanly without a trap as under wasmtime. For truly uninterruptible host
 *   work or a hung guest, run cells in fuel slices and check
 *   {@link Session.fuelWanted} before granting more (as the reference host
 *   documents), and rely on the platform's own limit (a Node worker's
 *   `terminate()`, the Workers CPU limit) as the last resort.
 * - Deadlines read `performance.now()`. On Cloudflare Workers the clock does
 *   not advance while JavaScript (or wasm) runs synchronously, so a deadline
 *   only fires after the request did I/O; use fuel there.
 * - No store memory limit: the session's `limits.memory` (the arena) is the
 *   cap; linear memory grows past it only by the engine's out-of-arena
 *   buffers. {@link Session.memoryBytes} reports it.
 */

import {
	ABI_VERSION,
	Bad,
	bundleSections,
	type CompileError,
	type DefineError,
	event,
	exportName,
	getCallLog,
	getCompileError,
	getDefineError,
	getException,
	getFunctionRefs,
	getModules,
	getProgress,
	getResumeError,
	getSnapshotError,
	getStubs,
	type HostCallRecord,
	type HostFunctionRef,
	type HostModule,
	hex,
	IMPORT_MODULE,
	imageBuildId,
	importName,
	optionalU64,
	type Phase,
	type Progress,
	type PyException,
	phaseFromCode,
	putModule,
	putOptions,
	putResume,
	REQUIRED_EXPORTS,
	Reader,
	type Resume,
	type ResumeError,
	type SessionOptions,
	type SnapshotError,
	sessionOptions,
	status,
	type TextCut,
	textCutCode,
	transferLength,
	U64_MAX,
	Writer,
} from "./abi.ts";

export * from "./abi.ts";

export type MmErrorKind = "trap" | "compile" | "resume" | "py" | "define" | "snapshot" | "abi" | "unknown-build";

/** Why a call failed (`mm_wasm_host::Error`). */
export class MmError extends Error {
	readonly kind: MmErrorKind;
	/** The decoded detail: a `CompileError`, `ResumeError`, `PyException`, `DefineError`, `SnapshotError` or build id. */
	readonly detail: CompileError | ResumeError | PyException | DefineError | SnapshotError | Uint8Array | undefined;
	constructor(kind: MmErrorKind, message: string, detail?: MmError["detail"]) {
		super(message);
		this.name = "MmError";
		this.kind = kind;
		this.detail = detail;
	}
}

export type Stream = "stdout" | "stderr";
export type Output = (stream: Stream, text: string) => void;
/** `zoneinfo.ZoneInfo(key)`'s TZif bytes, or `undefined` for an unknown key. */
export type ZoneSource = (key: string) => Uint8Array | undefined;

export interface RuntimeConfig {
	/**
	 * A park flag another thread can set (`Atomics.store(flag, 0, 1)`), for Node
	 * worker threads: every session of this runtime reads index 0 and clears it when
	 * it parks. Default: none; {@link Session.requestPark} works either way.
	 */
	parkSignal?: Int32Array;
	/** The monotonic clock deadlines use, in ms. Default `performance.now()`. */
	now?: () => number;
	/** `time.time()`, in seconds since the epoch. Default `Date.now() / 1000`. */
	wallClock?: () => number;
	/** Randomness for `os.urandom` and unseeded `random`. Default `crypto.getRandomValues`. */
	entropy?: (buf: Uint8Array) => void;
	/**
	 * How many sessions one wasm instance holds (K). Default 1: every session has an
	 * instance of its own, as the reference host does. Above 1, a new or restored
	 * session goes into a live instance of its build with a free slot, and a new
	 * instance starts only when none has one. That shares the instance's fixed part
	 * (the shadow stack, the data segments, the allocator's slack) and costs:
	 *
	 * - A trap loses every session in the instance, not one.
	 * - The instance's linear memory must hold the sum of its sessions' bounds, and
	 *   it never shrinks while any of them lives. A wasm32 memory ends at 4 GiB, so
	 *   K × the per-session bound (about 3 × `limits.memory` + 16 MiB,
	 *   docs/user-guide.md) must fit under it, and under the platform's limit (128 MB per
	 *   isolate on Workers).
	 * - One session's long synchronous call blocks the others; it would anyway,
	 *   since JavaScript runs one call at a time.
	 */
	sessionsPerInstance?: number;
}

type Fn = (...args: never[]) => unknown;
type Required = Exclude<(typeof exportName)[keyof typeof exportName], "mm_test_panic">;
type Exports = { [K in Required]: Fn } & {
	memory: WebAssembly.Memory;
	mm_test_panic?: Fn;
	_initialize?: Fn;
};

interface Guest {
	module: WebAssembly.Module;
	buildId: Uint8Array;
	key: string;
}

// The guest's u64 results arrive as signed i64 BigInts: u64::MAX is -1n.
const unsigned = (v: bigint): bigint => BigInt.asUintN(64, v);
function safeNumber(v: bigint): number {
	const n = Number(v);
	if (!Number.isSafeInteger(n)) throw new RangeError("fuel is not a safe integer");
	return n;
}
// Pointers, lengths and offsets are wasm32 `u32`s, but V8 hands every i32 to
// JavaScript as a signed number: past 2 GiB of linear memory a pointer would read
// as negative, pass `ptr + len <= m.length`, and index the wrong bytes.
const u32 = (v: number): number => v >>> 0;

const MAX_CLOCK_NS = (1n << 63n) - 1n;

function clockMs(config: RuntimeConfig): number {
	const ms = (config.now ?? (() => performance.now()))();
	if (!Number.isFinite(ms)) throw new RangeError("the monotonic clock must return a finite number");
	return ms;
}

function elapsedNs(config: RuntimeConfig, base: number): bigint {
	const ns = Math.max(0, Math.round((clockMs(config) - base) * 1e6));
	return ns >= Number(MAX_CLOCK_NS) ? MAX_CLOCK_NS : BigInt(ns);
}

function sessionInput(options: SessionOptions, image?: Uint8Array): Uint8Array {
	const w = new Writer(64);
	putOptions(w, options);
	if (image !== undefined) w.raw(image);
	return w.bytes();
}

/**
 * The loaded guest modules, keyed by build id; shared by all sessions. New sessions
 * run on the current (last loaded) module; {@link Runtime.restore} picks the module
 * whose build wrote the image, so an upgrading host keeps the old module loaded
 * until its parked snapshots drained (docs/user-guide.md, "Upgrading: drain old builds").
 */
export class Runtime {
	readonly config: RuntimeConfig;
	private guests: Guest[] = [];
	/** Live instances that hold sessions or templates. */
	private live = new Set<Instance>();
	/** Instances with a free session slot, by build (only with `sessionsPerInstance` above 1). */
	private open = new Map<string, Instance[]>();
	/** The last {@link Runtime.load}'s compile time in ms (0 for a module compiled by the caller). */
	loadMs = 0;

	private constructor(config: RuntimeConfig) {
		this.config = config;
	}

	/** A runtime with `module` as its current guest: a compiled `WebAssembly.Module` (Workers, where bytes cannot be compiled at run time) or the module's bytes. */
	static async create(module: WebAssembly.Module | BufferSource, config: RuntimeConfig = {}): Promise<Runtime> {
		const rt = new Runtime(config);
		await rt.load(module);
		return rt;
	}

	/** {@link Runtime.create} for an already compiled module, without a promise. */
	static fromModule(module: WebAssembly.Module, config: RuntimeConfig = {}): Runtime {
		const rt = new Runtime(config);
		rt.loadModule(module);
		return rt;
	}

	/** Loads a guest and makes it current; earlier builds stay loaded for restores. Returns its build id. */
	async load(module: WebAssembly.Module | BufferSource): Promise<Uint8Array> {
		if (module instanceof WebAssembly.Module) {
			this.loadMs = 0;
			return this.loadModule(module);
		}
		const t = performance.now();
		const compiled = await WebAssembly.compile(module);
		this.loadMs = performance.now() - t;
		return this.loadModule(compiled);
	}

	loadModule(module: WebAssembly.Module): Uint8Array {
		const names = new Set(WebAssembly.Module.exports(module).map((e) => e.name));
		for (const name of REQUIRED_EXPORTS) {
			if (!names.has(name)) {
				throw new MmError("abi", `the module lacks export ${name}: not an mm-wasm v${ABI_VERSION} guest`);
			}
		}
		// The bundle guest: refused here, not at its first import, without both sections.
		const bundled = WebAssembly.Module.imports(module).some(
			(i) => i.module === IMPORT_MODULE && i.name === importName.BUNDLE_READ,
		);
		if (bundled && bundleOf(module).some((s) => s.length === 0)) {
			throw new MmError(
				"abi",
				`the module imports ${IMPORT_MODULE}.${importName.BUNDLE_READ} but lacks its ${bundleSections.join(" or ")} section`,
			);
		}
		const buildId = new Instance({ module, buildId: new Uint8Array(32), key: "" }, this.config).buildId();
		if (buildId.length !== 32) throw new MmError("abi", "mm_build_id is not 32 bytes");
		const key = hex(buildId);
		this.guests = this.guests.filter((g) => g.key !== key);
		this.guests.push({ module, buildId, key });
		return buildId;
	}

	/** Unloads build `id` once its snapshots drained; the current build stays. */
	unload(id: Uint8Array): boolean {
		const key = hex(id);
		if (key === hex(this.currentBuild())) return false;
		const before = this.guests.length;
		this.guests = this.guests.filter((g) => g.key !== key);
		return this.guests.length < before;
	}

	currentBuild(): Uint8Array {
		return this.guests.at(-1)?.buildId ?? new Uint8Array(32);
	}

	builds(): Uint8Array[] {
		return this.guests.map((g) => g.buildId);
	}

	private current(): Guest {
		const g = this.guests.at(-1);
		if (!g) throw new MmError("abi", "no module loaded");
		return g;
	}

	/**
	 * A new session of the current module: in a new instance, or with
	 * {@link RuntimeConfig.sessionsPerInstance} above 1 in an instance of that module
	 * with a free slot.
	 */
	session(options: SessionOptions = sessionOptions()): Session {
		return this.openSession(this.current(), options);
	}

	/**
	 * A session restored from `image` in an instance of the module whose build
	 * wrote it (placed as {@link Runtime.session} places sessions); `unknown-build`
	 * when that build is not loaded. The limits and host-side settings of `options`
	 * apply; the text limit, `lastExprValue` and `hostArgs` come from the image.
	 */
	restore(image: Uint8Array, options: SessionOptions = sessionOptions()): Session {
		if (!(image instanceof Uint8Array)) throw new Bad("expected image bytes");
		const id = imageBuildId(image);
		let guest = this.current();
		if (id) {
			const key = hex(id);
			const found = this.guests.find((g) => g.key === key);
			if (!found) {
				throw new MmError(
					"unknown-build",
					`the snapshot was written by build ${key}, which this runtime has not loaded`,
					id.slice(),
				);
			}
			guest = found;
		}
		return this.openSession(guest, options, image);
	}

	/** Live instances (including template-only instances), live sessions, and live linear memory. */
	stats(): { instances: number; sessions: number; memoryBytes: number } {
		let sessions = 0;
		let memoryBytes = 0;
		for (const inst of this.live) {
			sessions += inst.sessions.size;
			memoryBytes += inst.memoryBytes();
		}
		return { instances: this.live.size, sessions, memoryBytes };
	}

	private get perInstance(): number {
		return Math.max(1, Math.floor(this.config.sessionsPerInstance ?? 1));
	}

	private openSession(guest: Guest, options: SessionOptions, image?: Uint8Array): Session {
		const available = this.perInstance > 1
			? this.open.get(guest.key)?.find((inst) => inst.sessions.size < this.perInstance)
			: undefined;
		const prepare = () => ({ input: sessionInput(options, image), fuel: options.limits.fuel });
		const { input, fuel } = available ? available.prepare(prepare) : prepare();
		const inst = available ?? new Instance(guest, this.config, (inst) => this.track(inst));
		const restore = image !== undefined;
		const create = restore ? inst.f.mm_session_restore : inst.f.mm_session_new;
		return inst.open(input, () => create() as number, restore, fuel);
	}

	/** Keeps ownership and new-session eligibility current after a handle change or trap. */
	private track(inst: Instance): void {
		const open = this.open.get(inst.guest.key) ?? [];
		const at = open.indexOf(inst);
		const free = inst.dead === undefined && this.perInstance > 1 && inst.sessions.size > 0 && inst.sessions.size < this.perInstance;
		if (free && at < 0) open.push(inst);
		if (!free && at >= 0) open.splice(at, 1);
		if (open.length > 0) this.open.set(inst.guest.key, open);
		else this.open.delete(inst.guest.key);
		if (inst.dead === undefined && (inst.sessions.size > 0 || inst.templates > 0)) this.live.add(inst);
		else this.live.delete(inst);
	}
}

const utf8 = new TextDecoder();

/**
 * The bundle guest's prelude and stdlib bytecode: the module's `mm.prelude` and
 * `mm.stdlib` custom sections, read once per module and shared by its instances,
 * served to `mm_host.bundle_read`. Empty for the default guest, which links them in.
 */
const bundles = new WeakMap<WebAssembly.Module, Uint8Array[]>();
function bundleOf(module: WebAssembly.Module): Uint8Array[] {
	let b = bundles.get(module);
	if (!b) {
		b = bundleSections.map((n) => {
			const s = WebAssembly.Module.customSections(module, n)[0];
			return s ? new Uint8Array(s) : new Uint8Array(0);
		});
		bundles.set(module, b);
	}
	return b;
}

/**
 * One wasm instance of a guest and the sessions it holds (one unless
 * {@link RuntimeConfig.sessionsPerInstance} says more). It owns what the
 * sessions share: linear memory, the input and output buffers, the host
 * imports (which name the session they are for) and the trap that ends them
 * all.
 */
class Instance {
	readonly f: Exports;
	readonly guest: Guest;
	private readonly memory: WebAssembly.Memory;
	private bytes: Uint8Array;
	dead: string | undefined;
	private busy = false;
	/** Live sessions by id. */
	readonly sessions = new Map<number, Session>();
	templates = 0;
	/** The session `mm_session_new`/`mm_session_restore` is creating, before its id is known. */
	creating: Session | undefined;
	/** Non-zero `parkSignal` value observed by `park_poll` during the current `start`/`resume`. */
	parkSeenSig = 0;
	private readonly w = new Writer();
	private readonly config: RuntimeConfig;
	readonly changed: ((inst: Instance) => void) | undefined;

	constructor(guest: Guest, config: RuntimeConfig, changed?: (inst: Instance) => void) {
		this.guest = guest;
		this.config = config;
		this.changed = changed;
		const module = guest.module;
		const wall = config.wallClock ?? (() => Date.now() / 1000);
		const entropy =
			config.entropy ??
			((buf: Uint8Array) => {
				for (let at = 0; at < buf.length; at += 65536) crypto.getRandomValues(buf.subarray(at, at + 65536) as Uint8Array<ArrayBuffer>);
			});
		const base = clockMs(config);
		const of = (sid: number): Session | undefined => this.sessions.get(sid) ?? this.creating;
		const host = {
			[importName.BUNDLE_READ]: (region: number, offset: number, ptr: number, len: number): number => {
				[region, offset, ptr, len] = [u32(region), u32(offset), u32(ptr), u32(len)];
				const src = bundleOf(module)[region];
				const m = this.mem();
				if (!src || offset + len > src.length || ptr + len > m.length) return 0;
				m.set(src.subarray(offset, offset + len), ptr);
				return 1;
			},
			[importName.NOW_NS]: (sid: number): bigint =>
				elapsedNs(config, of(sid)?.base ?? base),
			[importName.PARK_POLL]: (sid: number): number => {
				const s = of(sid);
				const sig = config.parkSignal;
				const sigVal = sig !== undefined ? Atomics.load(sig, 0) : 0;
				if (sigVal !== 0) {
					this.parkSeenSig = sigVal;
					return 1;
				}
				return s?.parked ? 1 : 0;
			},
			[importName.WALL_CLOCK]: (_sid: number): number => wall(),
			[importName.ENTROPY]: (_sid: number, ptr: number, len: number): void => {
				[ptr, len] = [u32(ptr), u32(len)];
				const m = this.mem();
				if (ptr + len <= m.length) entropy(m.subarray(ptr, ptr + len));
			},
			[importName.OUTPUT]: (sid: number, stream: number, ptr: number, len: number): void => {
				const out = of(sid)?.out;
				if (!out) return;
				[ptr, len] = [u32(ptr), u32(len)];
				const m = this.mem();
				if (ptr + len > m.length) return;
				out(stream === 1 ? "stderr" : "stdout", utf8.decode(m.subarray(ptr, ptr + len)));
			},
			[importName.ZONE]: (sid: number, key: number, keyLen: number, buf: number, cap: number): bigint => {
				const s = of(sid);
				[key, keyLen, buf, cap] = [u32(key), u32(keyLen), u32(buf), u32(cap)];
				const m = this.mem();
				if (!s || key + keyLen > m.length) return -1n;
				let name: string;
				try {
					name = new TextDecoder("utf-8", { fatal: true }).decode(m.subarray(key, key + keyLen));
				} catch {
					return -1n;
				}
				const tzif = s.zone(name);
				if (!tzif) return -1n;
				if (tzif.length <= cap) {
					const m2 = this.mem();
					if (buf + tzif.length > m2.length) return -1n;
					m2.set(tzif, buf);
				}
				return BigInt(tzif.length);
			},
		};
		const imports: WebAssembly.Imports = { [IMPORT_MODULE]: host };
		// A wasm32-wasip1 guest imports std's start-up WASI functions; it reads no files,
		// clock or randomness through them once a session exists.
		const wasi = WebAssembly.Module.imports(module).filter((i) => i.module === "wasi_snapshot_preview1");
		if (wasi.length > 0) imports.wasi_snapshot_preview1 = wasiStubs(() => this.mem(), entropy, wasi);
		let instance: WebAssembly.Instance;
		try {
			instance = new WebAssembly.Instance(module, imports);
		} catch (e) {
			throw new MmError("trap", String(e));
		}
		this.f = instance.exports as unknown as Exports;
		this.memory = this.f.memory;
		this.bytes = new Uint8Array(this.memory.buffer);
		const init = this.f._initialize;
		if (init) this.call(() => init());
		const got = this.call(() => this.f.mm_abi_version() as number);
		if (got !== ABI_VERSION) throw new MmError("abi", `guest speaks mm-wasm ${got}, this host ${ABI_VERSION}`);
	}

	mem(): Uint8Array {
		if (this.bytes.buffer !== this.memory.buffer) this.bytes = new Uint8Array(this.memory.buffer);
		return this.bytes;
	}

	memoryBytes(): number {
		return this.memory.buffer.byteLength;
	}

	checkNotBusy(): void {
		if (this.busy) throw new MmError("abi", "the instance is already running");
	}

	checkReady(): void {
		this.checkNotBusy();
		if (this.dead !== undefined) throw new MmError("trap", this.dead);
	}

	/** Runs synchronous host preparation or an export without re-entry. */
	prepare<T>(f: () => T): T {
		this.checkReady();
		this.busy = true;
		try {
			return f();
		} finally {
			this.busy = false;
		}
	}

	/** Runs just an export; an exception unwound through Wasm ends the instance. */
	call<T>(f: () => T): T {
		return this.prepare(() => {
			try {
				return f();
			} catch (e) {
				this.dead = "an export threw";
				this.sessions.clear();
				this.changed?.(this);
				try {
					this.dead = e instanceof Error ? `${e.name}: ${e.message}` : String(e);
				} catch {
					// Even a thrown object without a usable string ends the instance.
				}
				throw new MmError("trap", this.dead);
			}
		});
	}

	/** Encodes input without letting getters re-enter and overwrite the shared writer. */
	input(fill: (w: Writer) => void): void {
		this.prepare(() => fill(this.w.reset()));
		this.write(this.w.bytes());
	}

	/** Sizes the guest's input buffer and fills it. */
	write(bytes: Uint8Array): void {
		const len = transferLength(bytes.length);
		const at = u32(this.call(() => this.f.mm_input(len as never) as number));
		const m = this.mem();
		if (at + len > m.length) throw new MmError("abi", `mm_input returned ${at}, out of bounds for ${len} bytes`);
		m.set(bytes, at);
	}

	/** The output buffer as a reader over linear memory (valid until the next call). */
	output(): Reader {
		const packed = unsigned(this.call(() => this.f.mm_output() as bigint));
		const at = Number(packed >> 32n);
		const len = Number(packed & 0xffffffffn);
		const m = this.mem();
		if (at + len > m.length) throw new MmError("abi", "output out of bounds");
		return new Reader(m.subarray(at, at + len));
	}

	decode<T>(f: (r: Reader) => T): T {
		try {
			return f(this.output());
		} catch (e) {
			if (e instanceof Bad) throw new MmError("abi", e.message);
			throw e;
		}
	}

	buildId(): Uint8Array {
		this.call(() => this.f.mm_build_id());
		return this.output().take(32).slice();
	}

	/**
	 * Writes the options (and image for a restore), calls `create`, and registers the new session.
	 */
	open(input: Uint8Array, create: () => number, restore: boolean, cellFuel: number | null): Session {
		const session = this.prepare(() => new Session(this, this.config, cellFuel));
		this.write(input);
		this.creating = session;
		let id: number;
		try {
			id = this.call(create);
		} finally {
			this.creating = undefined;
		}
		if (id >= 0) {
			session.sid = id;
			this.sessions.set(id, session);
			this.changed?.(this);
			return session;
		}
		if (id === -1 && !restore) {
			const e = this.decode(getException);
			throw new MmError("py", `${e.typeName}: ${e.message}`, e);
		}
		if (id === -1) {
			const e = this.decode(getSnapshotError);
			throw new MmError("snapshot", snapshotMessage(e), e);
		}
		throw new MmError("abi", this.decode((r) => r.string()));
	}
}

/** An idle setup captured inside one instance. A trap invalidates it along with that instance's sessions. */
export class SessionTemplate {
	private inst: Instance | undefined;
	private readonly id: number;
	private readonly cellFuel: number | null;
	private constructor(inst: Instance, id: number, cellFuel: number | null) {
		this.inst = inst;
		this.id = id;
		this.cellFuel = cellFuel;
	}

	static capture(session: Session): SessionTemplate {
		const inst = session.inst;
		const id = session.call(() => inst.f.mm_template_capture(session.sid as never) as number);
		if (id === -1) {
			const e = inst.decode(getSnapshotError);
			throw new MmError("snapshot", snapshotMessage(e), e);
		}
		if (id < 0) throw new MmError("abi", inst.decode((r) => r.string()));
		inst.templates++;
		inst.changed?.(inst);
		return new SessionTemplate(inst, id, session.cellFuel);
	}

	/** Restores the saved state in the same instance, with new host-side settings. */
	instantiate(options: SessionOptions = sessionOptions()): Session {
		const inst = this.inst;
		if (!inst) throw new MmError("abi", "the template was disposed");
		const input = inst.prepare(() => sessionInput(options));
		return inst.open(input, () => inst.f.mm_template_instantiate(this.id as never) as number, true, this.cellFuel);
	}

	/** @internal */
	idFor(inst: Instance): number {
		if (!this.inst) throw new MmError("abi", "the template was disposed");
		if (this.inst !== inst) throw new MmError("snapshot", "the template belongs to another instance", { kind: "mismatch" });
		return this.id;
	}

	dispose(): void {
		const inst = this.inst;
		if (!inst) return;
		inst.checkNotBusy();
		try {
			if (inst.dead === undefined) inst.call(() => inst.f.mm_template_drop(this.id as never));
		} finally {
			this.inst = undefined;
			inst.templates--;
			inst.changed?.(inst);
		}
	}
}

/**
 * One micro-monty session. By default it has a wasm instance of its own; with
 * {@link RuntimeConfig.sessionsPerInstance} above 1 it may share one, and with
 * it the instance's memory and its traps.
 */
export class Session {
	/** @internal */ readonly inst: Instance;
	/** @internal */ sid = 0;
	/** @internal */ parked = false;
	/** @internal */ readonly base: number;
	/** @internal */ out: Output | undefined;
	/** @internal */ readonly cellFuel: number | null;
	/** @internal */ gcYield = false;
	private disposed = false;
	private driving = false;
	private driverCall = false;
	private readonly config: RuntimeConfig;
	private zones: ZoneSource | undefined;
	private zoneCache: [string, Uint8Array | undefined] | undefined;

	/** @internal Use {@link Runtime.session} or {@link Runtime.restore}. */
	constructor(inst: Instance, config: RuntimeConfig, cellFuel: number | null) {
		this.inst = inst;
		this.config = config;
		this.cellFuel = cellFuel;
		this.base = clockMs(config);
	}

	/** @internal Exclusively drives this idle session; only synchronous driver calls enter it. */
	async runExclusive<T>(run: (call: <U>(op: () => U) => U) => Promise<T>): Promise<T> {
		if (this.driving || this.phase() !== "idle") throw new MmError("abi", "run requires an idle, unowned session");
		this.driving = true;
		try {
			return await run((op) => {
				this.driverCall = true;
				try {
					return op();
				} finally {
					this.driverCall = false;
				}
			});
		} finally {
			this.driving = false;
		}
	}

	private checkAccess(): void {
		if (this.disposed) throw new MmError("abi", "the session was disposed");
		if (this.driving && !this.driverCall) throw new MmError("abi", "the session is owned by run");
	}

	/** @internal The zone source's answer for `key`, cached for the last key. */
	zone(key: string): Uint8Array | undefined {
		if (this.zoneCache && this.zoneCache[0] === key) return this.zoneCache[1];
		const tzif = this.zones?.(key);
		this.zoneCache = [key, tzif];
		return tzif;
	}

	/** @internal Runs one export call of this session. */
	call<T>(f: () => T): T {
		this.checkAccess();
		return this.inst.call(f);
	}

	private failure(code: number): MmError {
		const r = this.inst.output();
		try {
			switch (code) {
				case status.PY_ERROR: {
					const e = getException(r);
					return new MmError("py", `${e.typeName}: ${e.message}`, e);
				}
				case status.SNAPSHOT_ERROR: {
					const e = getSnapshotError(r);
					return new MmError("snapshot", snapshotMessage(e), e);
				}
				case status.DEFINE_ERROR: {
					const e = getDefineError(r);
					return new MmError("define", defineMessage(e), e);
				}
				default:
					return new MmError("abi", r.string());
			}
		} catch (e) {
			return new MmError("abi", e instanceof Error ? e.message : String(e));
		}
	}

	private checkStatus(code: number): void {
		if (code !== status.OK) throw this.failure(code);
	}

	private progress(code: number): Progress {
		return this.inst.decode((r) => {
			switch (code) {
				case event.COMPILE_ERROR: {
					const e = getCompileError(r);
					throw new MmError("compile", e.rendered, e);
				}
				case event.RESUME_ERROR: {
					const e = getResumeError(r);
					throw new MmError("resume", resumeMessage(e), e);
				}
				case event.BAD_REQUEST:
					throw new MmError("abi", r.string());
				default:
					return getProgress(code, r);
			}
		});
	}

	private input(fill: (w: Writer) => void): void {
		this.checkAccess();
		this.inst.input(fill);
	}

	private get f(): Exports {
		return this.inst.f;
	}

	/** Whether a trap ended this session (and every other session of its instance). */
	get isDead(): boolean {
		return this.inst.dead !== undefined;
	}

	/** The guest's snapshot build id. */
	buildId(): Uint8Array {
		this.checkAccess();
		return this.inst.buildId();
	}

	/** Where `print` and `sys.stdout`/`stderr` writes go. Host-side: set it again after a restore. */
	setOutput(out: Output | undefined): void {
		this.out = out;
	}

	/** `Session::define`. */
	define(module: HostModule): HostFunctionRef[] {
		this.input((w) => putModule(w, module));
		const code = this.call(() => this.f.mm_define(this.sid as never) as number);
		if (code !== status.OK) throw this.failure(code);
		return this.inst.decode(getFunctionRefs);
	}

	private runStep(step: () => number): Progress {
		this.inst.parkSeenSig = 0;
		const p = this.progress(this.call(step));
		if (p.kind === "parked" && p.reason === "requested") {
			this.parked = false;
			const sig = this.config.parkSignal;
			const seen = this.inst.parkSeenSig;
			if (sig !== undefined && seen !== 0) Atomics.compareExchange(sig, 0, seen, 0);
		}
		return p;
	}

	/** Compiles `source` in the guest and starts it. */
	start(source: string, filename = "cell.py"): Progress {
		this.input((w) => {
			w.str(filename);
			w.str(source);
		});
		return this.runStep(() => this.f.mm_start(this.sid as never) as number);
	}

	/** `Session::resume`. */
	resume(resume: Resume): Progress {
		this.input((w) => putResume(w, resume));
		return this.runStep(() => this.f.mm_resume(this.sid as never) as number);
	}

	/** `Session::cancel`: whether a cell was stopped. */
	cancel(): boolean {
		const code = this.call(() => this.f.mm_cancel(this.sid as never) as number);
		if (code === 0 || code === 1) return code === 1;
		throw this.failure(code);
	}

	/** `Session::reset`. */
	reset(): void {
		const code = this.call(() => this.f.mm_reset(this.sid as never) as number);
		if (code !== status.OK) throw this.failure(code);
	}

	/** `Session::reset_to`: resets Python state to this instance's saved setup. */
	resetTo(template: SessionTemplate): void {
		const id = template.idFor(this.inst);
		const code = this.call(() => this.f.mm_reset_to(this.sid as never, id as never) as number);
		if (code !== status.OK) throw this.failure(code);
	}

	/** Disposes this session, then restores a same-build image in its instance. */
	restore(image: Uint8Array, options: SessionOptions = sessionOptions()): Session {
		this.checkAccess();
		const { input, fuel } = this.inst.prepare(() => {
			if (!(image instanceof Uint8Array)) throw new Bad("expected image bytes");
			return { input: sessionInput(options, image), fuel: options.limits.fuel };
		});
		this.dispose();
		return this.inst.open(input, () => this.f.mm_session_restore() as number, true, fuel);
	}

	/**
	 * `Session::setup_done`: the code loaded so far (definitions, a bootstrap cell) is the
	 * session's setup and does not count toward reclaiming unreachable code when a cell
	 * starts. Call it after the setup and before the first cell, and after a setup run
	 * again following `reset()`. The mark is in an image: restoring one taken after the call
	 * needs none.
	 */
	setupDone(): void {
		this.checkStatus(this.call(() => this.f.mm_setup_done(this.sid as never) as number));
	}

	/**
	 * `Session::snapshot` (`maxBytes` omitted: capped at the memory limit). A copy of the image.
	 * It does not collect or park. No host timeout should cover the write
	 * (README, "Differences from the wasmtime host").
	 */
	snapshot(maxBytes?: number): Uint8Array {
		const max = optionalU64(maxBytes === undefined ? null : maxBytes);
		const code = this.call(() => this.f.mm_snapshot(this.sid as never, max as never) as number);
		if (code !== status.OK) throw this.failure(code);
		const r = this.inst.output();
		return r.data.slice();
	}

	/** `Session::set_fuel`; `null` is unlimited. */
	setFuel(fuel: number | bigint | null): void {
		const n = optionalU64(fuel);
		this.checkStatus(this.call(() => this.f.mm_set_fuel(this.sid as never, n as never) as number));
	}

	/** `Session::fuel`; `null` is unlimited. */
	fuel(): number | null {
		const value = unsigned(this.call(() => this.f.mm_fuel(this.sid as never) as bigint));
		return value === U64_MAX ? null : safeNumber(value);
	}

	/**
	 * `Session::fuel_wanted`: after `parked` for fuel, what the next native operation
	 * will charge when that is more than was left (0 after an ordinary fuel park).
	 * Check it before granting another slice.
	 */
	fuelWanted(): number;
	/** @internal */ fuelWanted(exact: true): bigint;
	fuelWanted(exact?: true): number | bigint {
		const value = unsigned(this.call(() => this.f.mm_fuel_wanted(this.sid as never) as bigint));
		return exact ? value : safeNumber(value);
	}

	/** `Session::set_fuel_total`; `null` is no cap. */
	setFuelTotal(total: number | bigint | null): void {
		const n = optionalU64(total);
		this.checkStatus(this.call(() => this.f.mm_set_fuel_total(this.sid as never, n as never) as number));
	}

	/** `Session::fuel_total`; `null` is no cap. */
	fuelTotal(): number | null;
	/** @internal */ fuelTotal(exact: true): bigint | null;
	fuelTotal(exact?: true): number | bigint | null {
		const value = unsigned(this.call(() => this.f.mm_fuel_total(this.sid as never) as bigint));
		return value === U64_MAX ? null : exact ? value : safeNumber(value);
	}

	/**
	 * `Session::pending`: the stop the session is at, as it was reported (a restored
	 * session's too), or `null` between cells.
	 */
	pending(): Progress | null {
		const p = this.progress(this.call(() => this.f.mm_pending(this.sid as never) as number));
		return p.kind === "complete" && p.completion === null ? null : p;
	}

	/** `Session::phase`. */
	phase(): Phase {
		const code = this.call(() => this.f.mm_phase(this.sid as never) as number);
		try {
			return phaseFromCode(code);
		} catch (e) {
			throw new MmError("abi", (e as Error).message);
		}
	}

	/** `Session::set_hint`: `group` is a `HintGroup::key` (`network`, `data`, ...). */
	setHint(group: string, text: string | null): void {
		this.input((w) => {
			w.str(group);
			w.optStr(text);
		});
		const code = this.call(() => this.f.mm_set_hint(this.sid as never) as number);
		if (code !== status.OK) throw this.failure(code);
	}

	/** `Session::set_text_cut`. */
	setTextCut(cut: TextCut): void {
		const code = textCutCode(cut);
		this.checkStatus(this.call(() => this.f.mm_set_text_cut(this.sid as never, code as never) as number));
	}

	/** `Session::set_local_timezone` (session state: snapshots carry it). */
	setLocalTimezone(tzif: Uint8Array | null): void {
		this.input((w) => w.optBytes(tzif));
		this.checkStatus(this.call(() => this.f.mm_set_local_timezone(this.sid as never) as number));
	}

	/** `Session::set_zone_source`. Host-side: set it again after a restore; answers only with `zoneSource` on. */
	setZoneSource(source: ZoneSource | undefined): void {
		this.zones = source;
		this.zoneCache = undefined;
	}

	/** `Session::call_log`. */
	callLog(): HostCallRecord[] {
		this.checkStatus(this.call(() => this.f.mm_call_log(this.sid as never) as number));
		return this.inst.decode(getCallLog);
	}

	/** `Session::environment`: this session's limits and fuel total. */
	environment(): string {
		this.checkStatus(this.call(() => this.f.mm_environment(this.sid as never) as number));
		return this.inst.decode((r) => r.string());
	}

	/** `Session::stubs`: (module, stub text) pairs. */
	stubs(): [string, string][] {
		this.checkStatus(this.call(() => this.f.mm_stubs(this.sid as never) as number));
		return this.inst.decode(getStubs);
	}

	/** `Session::host_modules`. */
	hostModules(): HostModule[] {
		this.checkStatus(this.call(() => this.f.mm_host_modules(this.sid as never) as number));
		return this.inst.decode(getModules);
	}

	/** `Session::set_module_dunders`. */
	setModuleDunders(name: string | null, file: string | null): void {
		this.input((w) => {
			w.optStr(name);
			w.optStr(file);
		});
		const code = this.call(() => this.f.mm_set_module_dunders(this.sid as never) as number);
		if (code !== status.OK) throw this.failure(code);
	}

	/** `Session::set_int_bits_text`. */
	setIntBitsText(on: boolean): void {
		if (typeof on !== "boolean") throw new Bad("expected a boolean");
		this.checkStatus(this.call(() => this.f.mm_set_int_bits_text(this.sid as never, (on ? 1 : 0) as never) as number));
	}

	/** `Session::set_gc_stress` (engine testing). */
	setGcStress(on: boolean): void {
		if (typeof on !== "boolean") throw new Bad("expected a boolean");
		this.checkStatus(this.call(() => this.f.mm_set_gc_stress(this.sid as never, (on ? 1 : 0) as never) as number));
	}

	/**
	 * `Session::set_gc_yield`: under a fuel limit, a slice also ends after a garbage
	 * collection step, as a `fuel` park with fuel left. No fuel is charged for it.
	 */
	setGcYield(on: boolean): void {
		this.checkAccess();
		this.inst.checkReady();
		if (typeof on !== "boolean") throw new Bad("expected a boolean");
		this.checkStatus(this.call(() => this.f.mm_set_gc_yield(this.sid as never, (on ? 1 : 0) as never) as number));
		this.gcYield = on;
	}

	/**
	 * Parks with `deadline` at the first safepoint `afterMs` from now (`null` clears
	 * it). One-shot. On Workers the clock stands still during synchronous execution.
	 */
	setDeadline(afterMs: number | null): void {
		this.checkAccess();
		this.inst.checkReady();
		let at = U64_MAX;
		if (afterMs !== null) {
			if (!Number.isFinite(afterMs)) throw new RangeError("deadline delay must be finite");
			at = 0n;
			if (afterMs > 0) {
				const ns = Math.round(afterMs * 1e6);
				if (ns >= Number(MAX_CLOCK_NS)) throw new RangeError("deadline is outside the clock range");
				at = this.inst.prepare(() => elapsedNs(this.config, this.base)) + BigInt(ns);
				if (at > MAX_CLOCK_NS) throw new RangeError("deadline is outside the clock range");
			}
		}
		this.checkStatus(this.call(() => this.f.mm_set_deadline(this.sid as never, at as never) as number));
	}

	/**
	 * Requests a park (`requested`): the running cell parks at its next safepoint check,
	 * or the next cell at its first. JavaScript is single-threaded, so this lands from a
	 * callback the guest makes (output, zone, clock) or between calls; another thread
	 * uses {@link RuntimeConfig.parkSignal}.
	 */
	requestPark(): void {
		this.parked = true;
	}

	/** The linear memory of this session's instance in bytes, shared by every session in it. */
	memoryBytes(): number {
		return this.inst.memoryBytes();
	}

	/** Fault injection, when the guest was built with `test-hooks`. */
	testPanic(op: number): void {
		const f = this.f.mm_test_panic;
		if (!f) throw new MmError("abi", "guest built without test-hooks");
		transferLength(op);
		this.call(() => f(op as never));
	}

	/**
	 * Drops the session and its heap. Its instance is released when no session uses it
	 * any more (and nothing else references it); the instance's linear memory does not
	 * shrink while it lives.
	 */
	dispose(): void {
		if (this.disposed) return;
		this.checkAccess();
		this.inst.checkNotBusy();
		if (this.inst.dead === undefined) {
			try {
				this.inst.call(() => this.inst.f.mm_session_drop(this.sid as never));
			} catch {
				// The instance is unusable anyway.
			}
		}
		this.disposed = true;
		this.out = undefined;
		this.zones = undefined;
		this.inst.sessions.delete(this.sid);
		this.inst.changed?.(this.inst);
	}
}

function snapshotMessage(e: SnapshotError): string {
	switch (e.kind) {
		case "incompatible":
			return `the snapshot has format ${e.format} and build ${hex(e.buildId)}`;
		case "corrupt":
			return `corrupt snapshot: ${e.what}`;
		case "internal":
			return `snapshot failed: ${e.message}`;
		default:
			return `snapshot: ${e.kind}`;
	}
}

function defineMessage(e: DefineError): string {
	switch (e.kind) {
		case "invalid":
		case "poisoned":
			return `${e.kind}: ${e.text}`;
		case "raised":
			return `${e.error.typeName}: ${e.error.message}`;
		default:
			return "the session is busy";
	}
}

function resumeMessage(e: ResumeError): string {
	return e.kind === "unexpected" ? `nothing to resume this way in phase ${e.phase}` : `${e.kind}: call ${e.call}`;
}

function wasiStubs(
	mem: () => Uint8Array,
	entropy: (b: Uint8Array) => void,
	wanted: WebAssembly.ModuleImportDescriptor[],
): Record<string, Fn> {
	const view = () => new DataView(mem().buffer);
	// Pointers and lengths are u32 (see `u32` above); DataView's own reads are unsigned.
	const known: Record<string, Fn> = {
		environ_sizes_get: ((count: number, size: number) => {
			view().setUint32(u32(count), 0, true);
			view().setUint32(u32(size), 0, true);
			return 0;
		}) as Fn,
		args_sizes_get: ((count: number, size: number) => {
			view().setUint32(u32(count), 0, true);
			view().setUint32(u32(size), 0, true);
			return 0;
		}) as Fn,
		environ_get: (() => 0) as Fn,
		args_get: (() => 0) as Fn,
		fd_write: ((_fd: number, iovs: number, n: number, written: number) => {
			const v = view();
			let total = 0;
			for (let i = 0; i < u32(n); i++) total += v.getUint32(u32(iovs) + i * 8 + 4, true);
			v.setUint32(u32(written), u32(total), true);
			return 0;
		}) as Fn,
		clock_time_get: ((_id: number, _precision: bigint, at: number) => {
			view().setBigUint64(u32(at), BigInt(Date.now()) * 1_000_000n, true);
			return 0;
		}) as Fn,
		random_get: ((ptr: number, len: number) => {
			[ptr, len] = [u32(ptr), u32(len)];
			entropy(mem().subarray(ptr, ptr + len));
			return 0;
		}) as Fn,
		proc_exit: ((code: number) => {
			throw new Error(`proc_exit(${code})`);
		}) as Fn,
	};
	const out: Record<string, Fn> = {};
	// ENOSYS for the rest.
	for (const i of wanted) out[i.name] = known[i.name] ?? ((() => 52) as Fn);
	return out;
}
