/**
 * The `mm-wasm` codec (crates/mm-wasm-abi/src/lib.rs) in TypeScript: the
 * export and import names, the status and event codes, and the hand-written
 * little-endian encoding of what crosses the boundary. Every decoder refuses
 * an unknown tag with {@link Bad}, as the Rust one does.
 *
 * Values ({@link HostValue}) map onto JavaScript as Pyodide maps them, with
 * wrappers where JavaScript has no exact type:
 *
 * - `None` ↔ `null`, `bool` ↔ `boolean`, `str` ↔ `string`, `bytes` ↔ `Uint8Array`,
 *   `list` ↔ `Array`.
 * - `int` → a `number` when it is a safe integer, else a `bigint`; a `number`
 *   that is a safe integer (not `-0`) or a `bigint` → `int`.
 * - `float` → a `number`, or a {@link Float} when the value is integral (`2.0`), so
 *   that a round trip keeps the type; a non-integral `number` or a `Float` → `float`.
 * - `dict` → a `Map` (Python's order and keys, exactly); a `Map` or a plain object
 *   → `dict`.
 * - `tuple`, records, host-class objects and the unconverted forms are classes:
 *   {@link Tuple}, {@link PyRecord}, {@link PyObject}, {@link Unconverted}.
 *
 * Written in erasable TypeScript only, so Node runs it without a build step and
 * any bundler (Wrangler's esbuild) strips the types.
 */

export const ABI_VERSION = 6;
export const RESERVED = 0xff;
export const IMPORT_MODULE = "mm_host";
export const MAX_DEPTH = 1000;
export const U64_MAX = (1n << 64n) - 1n;
const U32_MAX = 0xffffffff;

/** Canonical `HostValue` wire tags shared with `mm-wasm-abi` and snapshots. */
export const valueTag = {
	NONE: 0,
	FALSE: 1,
	TRUE: 2,
	INT: 3,
	BIGINT: 4,
	FLOAT: 5,
	STR: 6,
	BYTES: 7,
	LIST: 8,
	TUPLE: 9,
	DICT: 10,
	RECORD: 11,
	OBJECT: 12,
	OPAQUE: 13,
	KEY_NOT_STR: 14,
	TOO_DEEP: 15,
	TOO_LARGE: 16,
	/** Zero-copy outbound `str` view `(ptr: u32, byte_len: u32)` into linear memory. */
	STR_VIEW: 17,
	/** Zero-copy outbound `bytes` view `(ptr: u32, byte_len: u32)` into linear memory. */
	BYTES_VIEW: 18,
	/** Inbound pre-allocated staging handle `(handle: u32)` from `op.RESERVE_*`. */
	RESERVED_HANDLE: 19,
} as const;

/** Validates a wire length before a buffer allocation or i32 conversion. */
export function transferLength(n: number): number {
	if (!Number.isInteger(n) || n < 0 || n > U32_MAX) throw new RangeError("length does not fit a u32");
	return n;
}

/** Unsigned wire argument, without implicit coercion or truncation. */
function uint64(v: number | bigint): bigint {
	if (typeof v === "number" && Number.isSafeInteger(v)) v = BigInt(v);
	if (typeof v !== "bigint" || v < 0n || v > U64_MAX) throw new RangeError("expected an unsigned 64-bit integer");
	return v;
}

export function optionalU64(v: number | bigint | null): bigint {
	if (v === null) return U64_MAX;
	const n = uint64(v);
	if (n === U64_MAX) throw new RangeError("u64::MAX is reserved; use null");
	return n;
}

export const exportName = {
	ABI_VERSION: "mm_abi_version",
	INPUT: "mm_input",
	CALL: "mm_call",
} as const;

/** Every export a host requires (4 exports total). */
export const REQUIRED_EXPORTS: readonly string[] = [
	exportName.ABI_VERSION,
	exportName.INPUT,
	exportName.CALL,
	"memory",
];

/** Operation codes for `mm_call(op, id, a, b) -> u64` (`mm_wasm_abi::op`). */
export const op = {
	BUILD_ID: 0,
	OUTPUT: 1,
	SESSION_NEW: 2,
	SESSION_RESTORE: 3,
	SESSION_DROP: 4,
	DEFINE: 5,
	START: 6,
	RESUME: 7,
	CANCEL: 8,
	RESET: 9,
	TEMPLATE_CAPTURE: 10,
	TEMPLATE_INSTANTIATE: 11,
	RESET_TO: 12,
	TEMPLATE_DROP: 13,
	SETUP_DONE: 14,
	SNAPSHOT: 15,
	SET_FUEL: 16,
	FUEL: 17,
	FUEL_WANTED: 18,
	SET_FUEL_TOTAL: 19,
	FUEL_TOTAL: 20,
	PHASE: 21,
	SET_DEADLINE: 22,
	SET_HINT: 23,
	SET_TEXT_CUT: 24,
	SET_LOCAL_TIMEZONE: 25,
	CALL_LOG: 26,
	ENVIRONMENT: 27,
	STUBS: 28,
	HOST_MODULES: 29,
	SET_MODULE_DUNDERS: 30,
	SET_INT_BITS_TEXT: 31,
	SET_GC_STRESS: 32,
	SET_GC_YIELD: 33,
	PENDING: 34,
	TEST_PANIC: 35,
	RESERVE_STR: 36,
	RESERVE_BYTES: 37,
	RELEASE_RESERVED: 38,
	EXPORT_STATE: 39,
	IMPORT_STATE: 40,
} as const;

export const importName = {
	NOW_NS: "now_ns",
	PARK_POLL: "park_poll",
	WALL_CLOCK: "wall_clock",
	ENTROPY: "entropy",
	OUTPUT: "output",
	ZONE: "zone",
	/** Imported only by the bundle guest; served from its custom sections. */
	BUNDLE_READ: "bundle_read",
} as const;

/** The bundle guest's custom sections, by `mm_host.bundle_read` region. */
export const bundleSections = ["mm.prelude", "mm.stdlib"] as const;

export const event = {
	COMPLETE: 0,
	HOST_CALL: 1,
	WAITING: 2,
	PARKED: 3,
	ERROR: 4,
	COMPILE_ERROR: 5,
	RESUME_ERROR: 6,
	BAD_REQUEST: 7,
	OUT_OF_MEMORY: 8,
} as const;

export const status = {
	OK: 0,
	PY_ERROR: 1,
	SNAPSHOT_ERROR: 2,
	DEFINE_ERROR: 3,
	STATE_ERROR: 4,
	BAD_REQUEST: 7,
	OUT_OF_MEMORY: 8,
} as const;

export type Phase = "idle" | "host-call" | "waiting" | "parked";
const PHASES: readonly Phase[] = ["idle", "host-call", "waiting", "parked"];

export function phaseFromCode(code: number): Phase {
	const p = PHASES[code];
	if (p === undefined) throw new Bad("phase");
	return p;
}

export type TextCut = "head" | "head-tail";
export function textCutCode(cut: TextCut): number {
	if (cut === "head") return 0;
	if (cut === "head-tail") return 1;
	throw new Bad("text cut");
}

/** Undecodable input; the message says what was wrong. */
export class Bad extends Error {
	constructor(what: string) {
		super(what);
		this.name = "Bad";
	}
}

// ------------------------------------------------------------------ values

/** A Python `float` whose value is integral (`2.0`), kept apart from `int`. */
export class Float {
	readonly value: number;
	constructor(value: number) {
		this.value = value;
	}
	valueOf(): number {
		return this.value;
	}
	toJSON(): number {
		return this.value;
	}
}

/** A Python `tuple`. */
export class Tuple {
	readonly items: HostValue[];
	constructor(items: HostValue[]) {
		this.items = items;
	}
}

/** A record (a dataclass or named tuple the engine converts by fields). */
export class PyRecord {
	readonly name: string;
	readonly fields: Map<string, HostValue>;
	constructor(name: string, fields: Map<string, HostValue>) {
		this.name = name;
		this.fields = fields;
	}
}

/** An instance of a host class (`HostModule::classes`). */
export class PyObject {
	readonly cls: string;
	readonly fields: Map<string, HostValue>;
	constructor(cls: string, fields: Map<string, HostValue>) {
		this.cls = cls;
		this.fields = fields;
	}
}

/** A value the engine could not convert (lenient host arguments). */
export class Unconverted {
	readonly kind: "opaque" | "key-not-str" | "too-deep" | "too-large";
	readonly typeName: string;
	readonly repr: string;
	constructor(kind: Unconverted["kind"], typeName = "", repr = "") {
		this.kind = kind;
		this.typeName = typeName;
		this.repr = repr;
	}
}

export type HostValue =
	| null
	| boolean
	| number
	| bigint
	| string
	| Uint8Array
	| Float
	| HostValue[]
	| Tuple
	| Map<string, HostValue>
	| { [key: string]: HostValue }
	| PyRecord
	| PyObject
	| Unconverted;

/** A decoded value as plain JSON-like JavaScript: maps and records become objects, tuples arrays, floats numbers. */
export function toJs(v: HostValue): unknown {
	const path = new Set<object>();
	function convert(x: HostValue): unknown {
		if (path.size > MAX_DEPTH + 1) throw new Bad("value nested too deep");
		if (x === null || typeof x !== "object") return x;
		if (x instanceof Float) return x.value;
		if (x instanceof Uint8Array || x instanceof Unconverted) return x;
		if (path.has(x)) throw new Bad("cyclic host value");
		path.add(x);
		let result: unknown;
		if (Array.isArray(x) || x instanceof Tuple) {
			result = (x instanceof Tuple ? x.items : x).map(convert);
		} else {
			const fields = x instanceof PyRecord || x instanceof PyObject ? x.fields : x;
			const obj = {};
			for (const [k, value] of fields instanceof Map ? fields : Object.entries(fields)) {
				Object.defineProperty(obj, k, { value: convert(value), enumerable: true, writable: true, configurable: true });
			}
			result = obj;
		}
		path.delete(x);
		return result;
	}
	return convert(v);
}

// ---------------------------------------------------------------- the writer

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

/** A growable little-endian byte buffer. */
export class Writer {
	buf: Uint8Array;
	view: DataView;
	len = 0;
	constructor(capacity = 256) {
		this.buf = new Uint8Array(transferLength(capacity));
		this.view = new DataView(this.buf.buffer);
	}
	reset(): this {
		this.len = 0;
		return this;
	}
	bytes(): Uint8Array {
		return this.buf.subarray(0, this.len);
	}
	private room(n: number): void {
		const need = transferLength(this.len + n);
		if (need <= this.buf.length) return;
		const cap = Math.min(U32_MAX, Math.max(need, this.buf.length * 2));
		const next = new Uint8Array(cap);
		next.set(this.buf.subarray(0, this.len));
		this.buf = next;
		this.view = new DataView(next.buffer);
	}
	u8(v: number): void {
		this.room(1);
		this.buf[this.len++] = v;
	}
	bool(b: boolean): void {
		if (typeof b !== "boolean") throw new Bad("expected a boolean");
		this.u8(b ? 1 : 0);
	}
	u32(v: number): void {
		if (!Number.isInteger(v) || v < 0 || v > U32_MAX) throw new RangeError("expected an unsigned 32-bit integer");
		this.room(4);
		this.view.setUint32(this.len, v, true);
		this.len += 4;
	}
	u64(v: number | bigint): void {
		const n = uint64(v);
		this.room(8);
		this.view.setBigUint64(this.len, n, true);
		this.len += 8;
	}
	i64(v: bigint): void {
		this.room(8);
		this.view.setBigInt64(this.len, v, true);
		this.len += 8;
	}
	f64(v: number): void {
		this.room(8);
		this.view.setFloat64(this.len, v, true);
		this.len += 8;
	}
	/** An optional `u64`, `null` as `u64::MAX`. */
	optU64(v: bigint | number | null): void {
		this.u64(optionalU64(v));
	}
	raw(b: Uint8Array): void {
		if (!(b instanceof Uint8Array)) throw new Bad("expected bytes");
		this.room(b.length);
		this.buf.set(b, this.len);
		this.len += b.length;
	}
	byteString(b: Uint8Array): void {
		this.u32(b.length);
		this.raw(b);
	}
	str(s: string): void {
		if (typeof s !== "string") throw new Bad("expected a string");
		// Up to 3 bytes per UTF-16 unit.
		this.room(4 + s.length * 3);
		const at = this.len + 4;
		const { written } = encoder.encodeInto(s, this.buf.subarray(at));
		this.view.setUint32(this.len, written, true);
		this.len = at + written;
	}
	optStr(s: string | null | undefined): void {
		this.bool(s !== null && s !== undefined);
		if (s !== null && s !== undefined) this.str(s);
	}
	optBytes(b: Uint8Array | null | undefined): void {
		this.bool(b !== null && b !== undefined);
		if (b !== null && b !== undefined) this.byteString(b);
	}
}

const I64_MIN = -(1n << 63n);
const I64_MAX = (1n << 63n) - 1n;

function putInt(w: Writer, i: bigint): void {
	if (i >= I64_MIN && i <= I64_MAX) {
		w.u8(valueTag.INT);
		w.i64(i);
	} else {
		w.u8(valueTag.BIGINT);
		w.str(i.toString());
	}
}

/** Optional hook that reserves a large `str`/`bytes` payload directly in guest linear memory. */
export type ValueReserver = (v: string | Uint8Array) => number | undefined;

/** Appends a `RESERVED_HANDLE` reference (`put_reserved_handle`). */
export function putReservedHandle(w: Writer, handle: number): void {
	w.u8(valueTag.RESERVED_HANDLE);
	w.u32(handle);
}

function putFields(
	w: Writer,
	fields: Map<string, HostValue> | { [key: string]: HostValue },
	depth: number,
	reserve?: ValueReserver,
): void {
	const entries = fields instanceof Map ? [...fields] : Object.entries(fields);
	w.u32(entries.length);
	for (const [k, v] of entries) {
		w.str(k);
		putValueAt(w, v, depth, reserve);
	}
}

/** Appends a value ([`put_value`]). */
export function putValue(w: Writer, v: HostValue, reserve?: ValueReserver): void {
	putValueAt(w, v, 0, reserve);
}

function putValueAt(w: Writer, v: HostValue, depth: number, reserve?: ValueReserver): void {
	if (depth > MAX_DEPTH + 1) throw new Bad("value nested too deep");
	switch (typeof v) {
		case "boolean":
			w.u8(v ? valueTag.TRUE : valueTag.FALSE);
			return;
		case "number":
			if (Number.isSafeInteger(v) && !Object.is(v, -0)) putInt(w, BigInt(v));
			else {
				w.u8(valueTag.FLOAT);
				w.f64(v);
			}
			return;
		case "bigint":
			putInt(w, v);
			return;
		case "string":
			if (reserve !== undefined && depth <= 64) {
				const h = reserve(v);
				if (h !== undefined) return putReservedHandle(w, h);
			}
			w.u8(valueTag.STR);
			w.str(v);
			return;
		case "object":
			break;
		default:
			throw new Bad(`not a host value: ${typeof v}`);
	}
	if (v === null) return w.u8(valueTag.NONE);
	if (Array.isArray(v) || v instanceof Tuple) {
		const items = Array.isArray(v) ? v : v.items;
		w.u8(Array.isArray(v) ? valueTag.LIST : valueTag.TUPLE);
		w.u32(items.length);
		for (const x of items) putValueAt(w, x, depth + 1, reserve);
		return;
	}
	if (v instanceof Float) {
		w.u8(valueTag.FLOAT);
		w.f64(v.value);
		return;
	}
	if (v instanceof Uint8Array) {
		if (reserve !== undefined && depth <= 64) {
			const h = reserve(v);
			if (h !== undefined) return putReservedHandle(w, h);
		}
		w.u8(valueTag.BYTES);
		w.byteString(v);
		return;
	}
	if (v instanceof Map) {
		w.u8(valueTag.DICT);
		putFields(w, v, depth + 1, reserve);
		return;
	}
	if (v instanceof PyRecord || v instanceof PyObject) {
		w.u8(v instanceof PyRecord ? valueTag.RECORD : valueTag.OBJECT);
		w.str(v instanceof PyRecord ? v.name : v.cls);
		putFields(w, v.fields, depth + 1, reserve);
		return;
	}
	if (v instanceof Unconverted) {
		switch (v.kind) {
			case "opaque":
				w.u8(valueTag.OPAQUE);
				w.str(v.typeName);
				w.str(v.repr);
				return;
			case "key-not-str":
				return w.u8(valueTag.KEY_NOT_STR);
			case "too-deep":
				return w.u8(valueTag.TOO_DEEP);
			case "too-large":
				w.u8(valueTag.TOO_LARGE);
				w.str(v.typeName);
				return;
		}
	}
	const proto = Object.getPrototypeOf(v);
	if (proto === Object.prototype || proto === null) {
		w.u8(valueTag.DICT);
		putFields(w, v as { [key: string]: HostValue }, depth + 1, reserve);
		return;
	}
	throw new Bad(`not a host value: ${proto?.constructor?.name ?? "object"}`);
}

function putOptValue(w: Writer, v: HostValue | undefined, reserve?: ValueReserver): void {
	w.bool(v !== undefined);
	if (v !== undefined) putValue(w, v, reserve);
}

// ---------------------------------------------------------------- the reader

/** A cursor over input; strings are decoded straight from it. */
export class Reader {
	readonly data: Uint8Array;
	readonly view: DataView;
	at = 0;
	constructor(data: Uint8Array) {
		this.data = data;
		this.view = new DataView(data.buffer, data.byteOffset, data.byteLength);
	}
	get left(): number {
		return this.data.length - this.at;
	}
	take(n: number): Uint8Array {
		if (this.left < n) throw new Bad("truncated");
		const out = this.data.subarray(this.at, this.at + n);
		this.at += n;
		return out;
	}
	u8(): number {
		if (this.left < 1) throw new Bad("truncated");
		return this.data[this.at++] as number;
	}
	bool(): boolean {
		const b = this.u8();
		if (b > 1) throw new Bad("bool");
		return b === 1;
	}
	u32(): number {
		if (this.left < 4) throw new Bad("truncated");
		const v = this.view.getUint32(this.at, true);
		this.at += 4;
		return v;
	}
	u64(): bigint {
		if (this.left < 8) throw new Bad("truncated");
		const v = this.view.getBigUint64(this.at, true);
		this.at += 8;
		return v;
	}
	/** A `u64` that must fit a safe JavaScript integer (call ids). */
	id(): number {
		const v = this.u64();
		if (v > BigInt(Number.MAX_SAFE_INTEGER)) throw new Bad("id past 2^53");
		return Number(v);
	}
	i64(): bigint {
		if (this.left < 8) throw new Bad("truncated");
		const v = this.view.getBigInt64(this.at, true);
		this.at += 8;
		return v;
	}
	f64(): number {
		if (this.left < 8) throw new Bad("truncated");
		const v = this.view.getFloat64(this.at, true);
		this.at += 8;
		return v;
	}
	/** A count of items of at least `min` bytes each, refused when the input cannot hold them. */
	count(min: number): number {
		const n = this.u32();
		if (n * Math.max(min, 1) > this.left) throw new Bad("count");
		return n;
	}
	byteString(): Uint8Array {
		return this.take(this.u32());
	}
	string(): string {
		const b = this.byteString();
		try {
			return decoder.decode(b);
		} catch {
			throw new Bad("utf-8");
		}
	}
	optString(): string | undefined {
		return this.bool() ? this.string() : undefined;
	}
}

function intValue(i: bigint): number | bigint {
	return i >= -9007199254740991n && i <= 9007199254740991n ? Number(i) : i;
}

function getFields(r: Reader, depth: number, mem?: Uint8Array): Map<string, HostValue> {
	const n = r.count(5);
	const m = new Map<string, HostValue>();
	for (let i = 0; i < n; i++) {
		const k = r.string();
		m.set(k, getValueAt(r, depth, mem));
	}
	return m;
}

/** A value ([`get_value`]); resolves `STR_VIEW`/`BYTES_VIEW` when `mem` is provided. */
export function getValue(r: Reader, mem?: Uint8Array): HostValue {
	return getValueAt(r, 0, mem);
}

function getValueAt(r: Reader, depth: number, mem?: Uint8Array): HostValue {
	if (depth > MAX_DEPTH + 1) throw new Bad("value nested too deep");
	const tag = r.u8();
	switch (tag) {
		case valueTag.NONE:
			return null;
		case valueTag.FALSE:
			return false;
		case valueTag.TRUE:
			return true;
		case valueTag.INT:
			return intValue(r.i64());
		case valueTag.BIGINT: {
			const text = r.string();
			try {
				return intValue(BigInt(text));
			} catch {
				throw new Bad("big int");
			}
		}
		case valueTag.FLOAT: {
			const f = r.f64();
			return Number.isInteger(f) ? new Float(f) : f;
		}
		case valueTag.STR:
			return r.string();
		case valueTag.BYTES:
			return r.byteString().slice();
		case valueTag.STR_VIEW: {
			if (!mem) throw new Bad("str view without memory");
			const ptr = r.u32();
			const len = r.u32();
			if (ptr + len > mem.length) throw new Bad("str view out of bounds");
			try {
				return decoder.decode(mem.subarray(ptr, ptr + len));
			} catch {
				throw new Bad("utf-8");
			}
		}
		case valueTag.BYTES_VIEW: {
			if (!mem) throw new Bad("bytes view without memory");
			const ptr = r.u32();
			const len = r.u32();
			if (ptr + len > mem.length) throw new Bad("bytes view out of bounds");
			return mem.slice(ptr, ptr + len);
		}
		case valueTag.LIST:
		case valueTag.TUPLE: {
			const n = r.count(1);
			const items: HostValue[] = new Array(n);
			for (let i = 0; i < n; i++) items[i] = getValueAt(r, depth + 1, mem);
			return tag === valueTag.LIST ? items : new Tuple(items);
		}
		case valueTag.DICT:
			return getFields(r, depth + 1, mem);
		case valueTag.RECORD:
		case valueTag.OBJECT: {
			const name = r.string();
			const fields = getFields(r, depth + 1, mem);
			return tag === valueTag.RECORD ? new PyRecord(name, fields) : new PyObject(name, fields);
		}
		case valueTag.OPAQUE: {
			const typeName = r.string();
			return new Unconverted("opaque", typeName, r.string());
		}
		case valueTag.KEY_NOT_STR:
			return new Unconverted("key-not-str");
		case valueTag.TOO_DEEP:
			return new Unconverted("too-deep");
		case valueTag.TOO_LARGE:
			return new Unconverted("too-large", r.string());
		default:
			throw new Bad("value tag");
	}
}

function getOptValue(r: Reader, mem?: Uint8Array): HostValue | undefined {
	return r.bool() ? getValue(r, mem) : undefined;
}

// ------------------------------------------------------------------ sessions

export interface Limits {
	/** Arena bytes; default 256 MiB. */
	memory: number;
	/** Default 1000. */
	recursionDepth: number;
	/** Fuel per cell; `null` is unlimited (the default). */
	fuel: number | null;
}

export interface HostArgs {
	/** Default 16 MiB. */
	maxBytes: number;
	/** Default 1000. */
	maxDepth: number;
	lenient: boolean;
}

/**
 * What `op.SESSION_NEW` and `op.SESSION_RESTORE` take (`mm_wasm_abi::SessionOptions`),
 * as an options record ({@link putOptions}). A restored session takes the limits and
 * the host-side settings from it, and the text limit, `lastExprValue` and `hostArgs`
 * from the image.
 */
export interface SessionOptions {
	limits: Limits;
	/** `Session::set_text_limit`; `null` keeps the default (1 MiB, or the memory limit if less). New sessions only. */
	textLimit: number | null;
	/** New sessions only. */
	lastExprValue: boolean;
	/** New sessions only. */
	hostArgs: HostArgs;
	/** Install `mm_host.wall_clock`; without it `time.time()` raises `RuntimeError`. */
	wallClock: boolean;
	/** Install `mm_host.entropy`; without it `os.urandom` raises `RuntimeError`. */
	entropy: boolean;
	/** Install `mm_host.zone` (`zoneinfo`). */
	zoneSource: boolean;
	/** `Session::set_text_cut`. */
	textCut: TextCut;
	/** `Session::set_int_bits_text`. */
	intBitsText: boolean;
	/** `Session::set_gc_stress` (engine testing). */
	gcStress: boolean;
	/** Install `mm_host.park_poll` for cooperative safepoint and mid-native parking. */
	parkPoll: boolean;
	/** Emit zero-copy `STR_VIEW`/`BYTES_VIEW` entries for large (`>= 4 KiB`) outbound strings/bytes. Default `false`. */
	directViews: boolean;
}

export const defaultLimits = (): Limits => ({ memory: 256 << 20, recursionDepth: 1000, fuel: null });

export function sessionOptions(o: Partial<Omit<SessionOptions, "limits" | "hostArgs">> & {
	limits?: Partial<Limits>;
	hostArgs?: Partial<HostArgs>;
} = {}): SessionOptions {
	return {
		limits: { ...defaultLimits(), ...o.limits },
		textLimit: o.textLimit ?? null,
		lastExprValue: o.lastExprValue ?? true,
		hostArgs: { maxBytes: 16 << 20, maxDepth: MAX_DEPTH, lenient: false, ...o.hostArgs },
		wallClock: o.wallClock ?? true,
		entropy: o.entropy ?? true,
		zoneSource: o.zoneSource ?? true,
		textCut: o.textCut ?? "head",
		intBitsText: o.intBitsText ?? false,
		gcStress: o.gcStress ?? false,
		parkPoll: o.parkPoll ?? true,
		directViews: o.directViews ?? false,
	};
}

/**
 * The options record's tags (`mm_wasm_abi::option`). Each names one option with an
 * encoding and a default that never change; a guest refuses a record with a tag it
 * does not know unless the tag is at least `IGNORABLE`.
 */
export const option = {
	IGNORABLE: 0x80,
	MEMORY: 0x01,
	RECURSION_DEPTH: 0x02,
	FUEL: 0x03,
	TEXT_LIMIT: 0x04,
	LAST_EXPR_VALUE: 0x05,
	HOST_ARGS_MAX_BYTES: 0x06,
	HOST_ARGS_MAX_DEPTH: 0x07,
	HOST_ARGS_LENIENT: 0x08,
	WALL_CLOCK: 0x09,
	ENTROPY: 0x0a,
	ZONE_SOURCE: 0x0b,
	TEXT_CUT: 0x0c,
	INT_BITS_TEXT: 0x0d,
	GC_STRESS: 0x0e,
	PARK_POLL: 0x0f,
	DIRECT_VIEWS: 0x10,
} as const;

/**
 * Writes the options record: a `u32` byte length, then an entry for each option that
 * differs from its default, in tag order: the tag, a `u32` payload length, the payload.
 */
export function putOptions(w: Writer, o: SessionOptions): void {
	const d = sessionOptions();
	const e = new Writer(64);
	const entry = (tag: number, payload: (p: Writer) => void) => {
		const p = new Writer(8);
		payload(p);
		e.u8(tag);
		e.byteString(p.bytes());
	};
	if (o.limits.memory !== d.limits.memory) entry(option.MEMORY, (p) => p.u64(o.limits.memory));
	if (o.limits.recursionDepth !== d.limits.recursionDepth) {
		entry(option.RECURSION_DEPTH, (p) => p.u32(o.limits.recursionDepth));
	}
	if (o.limits.fuel !== null) entry(option.FUEL, (p) => p.optU64(o.limits.fuel));
	if (o.textLimit !== null) entry(option.TEXT_LIMIT, (p) => p.u64(o.textLimit as number));
	if (o.lastExprValue !== d.lastExprValue) entry(option.LAST_EXPR_VALUE, (p) => p.bool(o.lastExprValue));
	if (o.hostArgs.maxBytes !== d.hostArgs.maxBytes) {
		entry(option.HOST_ARGS_MAX_BYTES, (p) => p.u64(o.hostArgs.maxBytes));
	}
	if (o.hostArgs.maxDepth !== d.hostArgs.maxDepth) entry(option.HOST_ARGS_MAX_DEPTH, (p) => p.u32(o.hostArgs.maxDepth));
	if (o.hostArgs.lenient !== d.hostArgs.lenient) entry(option.HOST_ARGS_LENIENT, (p) => p.bool(o.hostArgs.lenient));
	if (o.wallClock !== d.wallClock) entry(option.WALL_CLOCK, (p) => p.bool(o.wallClock));
	if (o.entropy !== d.entropy) entry(option.ENTROPY, (p) => p.bool(o.entropy));
	if (o.zoneSource !== d.zoneSource) entry(option.ZONE_SOURCE, (p) => p.bool(o.zoneSource));
	if (o.textCut !== d.textCut) entry(option.TEXT_CUT, (p) => p.u8(textCutCode(o.textCut)));
	if (o.intBitsText !== d.intBitsText) entry(option.INT_BITS_TEXT, (p) => p.bool(o.intBitsText));
	if (o.gcStress !== d.gcStress) entry(option.GC_STRESS, (p) => p.bool(o.gcStress));
	if (o.parkPoll !== d.parkPoll) entry(option.PARK_POLL, (p) => p.bool(o.parkPoll));
	if (o.directViews !== d.directViews) entry(option.DIRECT_VIEWS, (p) => p.bool(o.directViews));
	w.byteString(e.bytes());
}

// -------------------------------------------------------------------- define

export type ParamKind = "positional-or-keyword" | "keyword-only" | "var-positional" | "var-keyword";
const PARAM_KINDS: readonly ParamKind[] = ["positional-or-keyword", "keyword-only", "var-positional", "var-keyword"];

export interface HostParam {
	name: string;
	annotation?: string;
	/** `undefined`: required. */
	default?: HostValue;
	kind?: ParamKind;
}

export interface HostSignature {
	name: string;
	params: HostParam[];
	returns?: string;
	doc?: string;
	/** A single dict argument binds as keyword arguments (`await tool({...})`). */
	dictAsKwargs?: boolean;
}

export interface HostClass {
	name: string;
	fields: [string, string][];
	methods: HostSignature[];
	doc?: string;
}

export interface HostException {
	name: string;
	/** The base's `HostErrorKind` name, such as `RuntimeError`. */
	base: HostErrorKind;
	doc?: string;
}

/** `micro_monty::HostModule`; `name` `""` is the builtins module. */
export interface HostModule {
	name: string;
	functions: HostSignature[];
	classes?: HostClass[];
	constants?: [string, HostValue][];
	exceptions?: HostException[];
}

/** `HostSignature::any(name)`: `*args, **kwargs`, untyped. */
export function anySignature(name: string): HostSignature {
	return {
		name,
		params: [
			{ name: "args", kind: "var-positional" },
			{ name: "kwargs", kind: "var-keyword" },
		],
	};
}

/** `HostModule::untyped(name, functions)`. */
export function untypedModule(name: string, functions: string[]): HostModule {
	return { name, functions: functions.map(anySignature) };
}

function putSignature(w: Writer, s: HostSignature): void {
	w.str(s.name);
	w.u32(s.params.length);
	for (const p of s.params) {
		w.str(p.name);
		w.str(p.annotation ?? "");
		putOptValue(w, p.default);
		const kind = PARAM_KINDS.indexOf(p.kind ?? "positional-or-keyword");
		if (kind < 0) throw new Bad("param kind");
		w.u8(kind);
	}
	w.str(s.returns ?? "");
	w.str(s.doc ?? "");
	w.bool(s.dictAsKwargs ?? false);
}

function getSignature(r: Reader): HostSignature {
	const name = r.string();
	const n = r.count(10);
	const params: HostParam[] = [];
	for (let i = 0; i < n; i++) {
		const pname = r.string();
		const annotation = r.string();
		const def = getOptValue(r);
		const kind = PARAM_KINDS[r.u8()];
		if (kind === undefined) throw new Bad("param kind");
		const p: HostParam = { name: pname, annotation, kind };
		if (def !== undefined) p.default = def;
		params.push(p);
	}
	return { name, params, returns: r.string(), doc: r.string(), dictAsKwargs: r.bool() };
}

export function putModule(w: Writer, m: HostModule): void {
	w.str(m.name);
	w.u32(m.functions.length);
	for (const f of m.functions) putSignature(w, f);
	const classes = m.classes ?? [];
	w.u32(classes.length);
	for (const c of classes) {
		w.str(c.name);
		w.u32(c.fields.length);
		for (const [k, a] of c.fields) {
			w.str(k);
			w.str(a);
		}
		w.u32(c.methods.length);
		for (const f of c.methods) putSignature(w, f);
		w.str(c.doc ?? "");
	}
	// Every pair, as given: the guest refuses a name defined twice, as
	// `Session::define` does.
	const constants = m.constants ?? [];
	w.u32(constants.length);
	for (const [k, v] of constants) {
		w.str(k);
		putValue(w, v);
	}
	const exceptions = m.exceptions ?? [];
	w.u32(exceptions.length);
	for (const e of exceptions) {
		w.str(e.name);
		w.str(e.base);
		w.str(e.doc ?? "");
	}
}

export function getModule(r: Reader): HostModule {
	const name = r.string();
	let n = r.count(17);
	const functions: HostSignature[] = [];
	for (let i = 0; i < n; i++) functions.push(getSignature(r));
	n = r.count(16);
	const classes: HostClass[] = [];
	for (let i = 0; i < n; i++) {
		const cname = r.string();
		let k = r.count(8);
		const fields: [string, string][] = [];
		for (let j = 0; j < k; j++) fields.push([r.string(), r.string()]);
		k = r.count(17);
		const methods: HostSignature[] = [];
		for (let j = 0; j < k; j++) methods.push(getSignature(r));
		classes.push({ name: cname, fields, methods, doc: r.string() });
	}
	const constants = [...getFields(r, 0)];
	n = r.count(12);
	const exceptions: HostException[] = [];
	for (let i = 0; i < n; i++) {
		const name = r.string();
		const base = r.string();
		if (!isHostErrorKind(base)) throw new Bad("unknown host exception base");
		exceptions.push({ name, base, doc: r.string() });
	}
	return { name, functions, classes, constants, exceptions };
}

export interface HostFunctionRef {
	name: string;
	id: number;
}

export function getFunctionRefs(r: Reader): HostFunctionRef[] {
	const n = r.count(8);
	const out: HostFunctionRef[] = [];
	for (let i = 0; i < n; i++) out.push({ name: r.string(), id: r.u32() });
	return out;
}

export function getModules(r: Reader): HostModule[] {
	const n = r.count(20);
	const out: HostModule[] = [];
	for (let i = 0; i < n; i++) out.push(getModule(r));
	return out;
}

export function getStubs(r: Reader): [string, string][] {
	const n = r.count(8);
	const out: [string, string][] = [];
	for (let i = 0; i < n; i++) out.push([r.string(), r.string()]);
	return out;
}

export type CallStatus = "returned" | "raised" | "pending" | "abandoned";
const CALL_STATUS: readonly CallStatus[] = ["returned", "raised", "pending", "abandoned"];

export interface HostCallRecord {
	call: number;
	function: number;
	name: string;
	status: CallStatus;
}

export function getCallLog(r: Reader): HostCallRecord[] {
	const n = r.count(17);
	const out: HostCallRecord[] = [];
	for (let i = 0; i < n; i++) {
		const call = r.id();
		const fn = r.u32();
		const name = r.string();
		const st = CALL_STATUS[r.u8()];
		if (st === undefined) throw new Bad("call status");
		out.push({ call, function: fn, name, status: st });
	}
	return out;
}

// ------------------------------------------------------------ resume, progress

// Python class names in mm-engine's HostErrorKind table.
const HOST_ERROR_KINDS = [
	"Exception", "ValueError", "TypeError", "KeyError", "IndexError", "LookupError",
	"AttributeError", "RuntimeError", "NotImplementedError", "OSError", "TimeoutError",
	"ZeroDivisionError", "NameError", "PermissionError", "FileNotFoundError", "FileExistsError",
	"IsADirectoryError", "NotADirectoryError",
] as const;
export type HostErrorKind = typeof HOST_ERROR_KINDS[number];

export function isHostErrorKind(value: unknown): value is HostErrorKind {
	return HOST_ERROR_KINDS.some((kind) => kind === value);
}

/** A failed host call: raised as `kind(message)`, or as the host exception class `cls`. */
export interface HostError {
	/** A `HostErrorKind` name (`Exception`, `ValueError`, `RuntimeError`, ...). */
	kind: HostErrorKind;
	message: string;
	data?: HostValue;
	/** A host exception class by its registered name (`module.Name`). */
	cls?: string;
}

export function putHostError(w: Writer, e: HostError, reserve?: ValueReserver): void {
	w.str(e.kind);
	w.str(e.message);
	putOptValue(w, e.data, reserve);
	w.optStr(e.cls);
}

export type Outcome = { ok: true; value: HostValue } | { ok: false; error: HostError };

export type Resume =
	| { kind: "continue" }
	| { kind: "value"; value: HostValue }
	| { kind: "error"; error: HostError }
	| { kind: "future" }
	| { kind: "batch"; items: [call: number, outcome: Outcome][] };

export function putResume(w: Writer, resume: Resume, reserve?: ValueReserver): void {
	switch (resume.kind) {
		case "continue":
			return w.u8(0);
		case "value":
			w.u8(1);
			return putValue(w, resume.value, reserve);
		case "error":
			w.u8(2);
			return putHostError(w, resume.error, reserve);
		case "future":
			return w.u8(3);
		case "batch":
			w.u8(4);
			w.u32(resume.items.length);
			for (const [call, o] of resume.items) {
				if (!Number.isSafeInteger(call) || call < 0) throw new RangeError("expected a nonnegative safe call id");
				w.u64(call);
				if (o.ok) {
					w.u8(0);
					putValue(w, o.value, reserve);
				} else {
					w.u8(1);
					putHostError(w, o.error, reserve);
				}
			}
			return;
		default:
			throw new Bad("resume kind");
	}
}

export interface PyException {
	typeName: string;
	message: string;
	traceback: string;
	truncated: boolean;
}

export function getException(r: Reader): PyException {
	return { typeName: r.string(), message: r.string(), traceback: r.string(), truncated: r.bool() };
}

export interface CompileError {
	typeName: string;
	message: string;
	line: number;
	column: number;
	rendered: string;
}

export function getCompileError(r: Reader): CompileError {
	return { typeName: r.string(), message: r.string(), line: r.u32(), column: r.u32(), rendered: r.string() };
}

export type ResumeError =
	| { kind: "unexpected"; phase: Phase }
	| { kind: "unknown-call"; call: number }
	| { kind: "already-settled"; call: number };

export function getResumeError(r: Reader): ResumeError {
	switch (r.u8()) {
		case 0:
			return { kind: "unexpected", phase: phaseFromCode(r.u8()) };
		case 1:
			return { kind: "unknown-call", call: r.id() };
		case 2:
			return { kind: "already-settled", call: r.id() };
		default:
			throw new Bad("resume error tag");
	}
}

export type SnapshotError =
	| { kind: "incompatible"; format: number; buildId: Uint8Array }
	| { kind: "corrupt"; what: string }
	| { kind: "too-large" }
	| { kind: "busy" }
	| { kind: "poisoned" }
	| { kind: "internal"; message: string }
	| { kind: "mismatch" };

export function getSnapshotError(r: Reader): SnapshotError {
	switch (r.u8()) {
		case 0: {
			const format = r.u32();
			if (format > 0xffff) throw new Bad("snapshot format");
			return { kind: "incompatible", format, buildId: r.take(32).slice() };
		}
		case 1:
			return { kind: "corrupt", what: r.string() };
		case 2:
			return { kind: "too-large" };
		case 3:
			return { kind: "busy" };
		case 4:
			return { kind: "poisoned" };
		case 5:
			return { kind: "internal", message: r.string() };
		case 6:
			return { kind: "mismatch" };
		default:
			throw new Bad("snapshot error tag");
	}
}

export type DefineError =
	| { kind: "invalid"; text: string }
	| { kind: "busy" }
	| { kind: "raised"; error: PyException }
	| { kind: "poisoned"; text: string };

export function getDefineError(r: Reader): DefineError {
	switch (r.u8()) {
		case 0:
			return { kind: "invalid", text: r.string() };
		case 1:
			return { kind: "busy" };
		case 2:
			return { kind: "raised", error: getException(r) };
		case 3:
			return { kind: "poisoned", text: r.string() };
		default:
			throw new Bad("define error tag");
	}
}

export interface Completion {
	repr: string;
	str: string;
	typeName: string;
	reprTruncated: boolean;
	strTruncated: boolean;
	/** The value as plain data when it converts within the session's host-argument limits. */
	value?: HostValue;
}

export type ParkReason = "fuel" | "requested" | "deadline";
const PARK_REASONS: readonly ParkReason[] = ["fuel", "requested", "deadline"];

export type Progress =
	| { kind: "complete"; completion: Completion | null }
	| {
			kind: "host-call";
			call: number;
			function: number;
			name: string;
			args: HostValue[];
			kwargs: Map<string, HostValue>;
	  }
	| { kind: "waiting"; calls: number[] }
	| { kind: "parked"; reason: ParkReason }
	| { kind: "error"; error: PyException };

/** The inverse of `put_progress` for the progress events. */
export function getProgress(code: number, r: Reader, mem?: Uint8Array): Progress {
	switch (code) {
		case event.COMPLETE: {
			if (!r.bool()) return { kind: "complete", completion: null };
			const c: Completion = {
				repr: r.string(),
				str: r.string(),
				typeName: r.string(),
				reprTruncated: r.bool(),
				strTruncated: r.bool(),
			};
			const value = getOptValue(r, mem);
			if (value !== undefined) c.value = value;
			return { kind: "complete", completion: c };
		}
		case event.HOST_CALL: {
			const call = r.id();
			const fn = r.u32();
			const name = r.string();
			const n = r.count(1);
			const args: HostValue[] = new Array(n);
			for (let i = 0; i < n; i++) args[i] = getValue(r, mem);
			return { kind: "host-call", call, function: fn, name, args, kwargs: getFields(r, 0, mem) };
		}
		case event.WAITING: {
			const n = r.count(8);
			const calls: number[] = new Array(n);
			for (let i = 0; i < n; i++) calls[i] = r.id();
			return { kind: "waiting", calls };
		}
		case event.PARKED: {
			const reason = PARK_REASONS[r.u8()];
			if (reason === undefined) throw new Bad("park reason");
			return { kind: "parked", reason };
		}
		case event.ERROR:
			return { kind: "error", error: getException(r) };
		default:
			throw new Bad("not a progress event");
	}
}

// --------------------------------------------------------------- logical state

export type StatePolicy = "skip" | "strict";

export function statePolicyCode(policy: StatePolicy): number {
	if (policy === "skip") return 0;
	if (policy === "strict") return 1;
	throw new Bad("state policy");
}

export interface StateExport {
	bytes: Uint8Array;
	skipped: [string, string][];
}

export type StateError =
	| { kind: "busy" }
	| { kind: "unsupported"; name: string; reason: string }
	| { kind: "too-large" }
	| { kind: "corrupt"; what: string }
	| { kind: "incompatible"; format: number }
	| { kind: "py"; error: PyException };

export function getStateExport(r: Reader): StateExport {
	const bytes = r.byteString().slice();
	const n = r.count(8);
	const skipped: [string, string][] = [];
	for (let i = 0; i < n; i++) skipped.push([r.string(), r.string()]);
	return { bytes, skipped };
}

export function getStateError(r: Reader): StateError {
	switch (r.u8()) {
		case 0:
			return { kind: "busy" };
		case 1:
			return { kind: "unsupported", name: r.string(), reason: r.string() };
		case 2:
			return { kind: "too-large" };
		case 3:
			return { kind: "corrupt", what: r.string() };
		case 4: {
			const format = r.u32();
			if (format > 0xffff) throw new Bad("state format");
			return { kind: "incompatible", format };
		}
		case 5:
			return { kind: "py", error: getException(r) };
		default:
			throw new Bad("state error tag");
	}
}

/** The build id an image carries (bytes 10..42, after the magic and the format), or `undefined`. */
export function imageBuildId(image: Uint8Array): Uint8Array | undefined {
	if (image.length < 42) return undefined;
	for (let i = 0; i < 8; i++) if (image[i] !== SNAPSHOT_MAGIC[i]) return undefined;
	return image.subarray(10, 42);
}

/** `micro_monty`'s image magic, `b"MMSNAP\0\x01"`. */
const SNAPSHOT_MAGIC = [0x4d, 0x4d, 0x53, 0x4e, 0x41, 0x50, 0x00, 0x01];

export function hex(b: Uint8Array): string {
	let s = "";
	for (const x of b) s += x.toString(16).padStart(2, "0");
	return s;
}
