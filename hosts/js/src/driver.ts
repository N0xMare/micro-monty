/**
 * The async loop a code-mode host runs on a {@link Session}: tools may be sync
 * or async JavaScript functions, Python calls them synchronously by default
 * (`x = tool(...)`, pausing the cell while JS awaits the result), and CPU is
 * bounded by fuel slices.
 *
 * - By default, a host call awaits the JS tool (whether sync or `async`) while
 *   the cell stays paused, then resumes it directly with the value (`tool(...)`
 *   in Python, no `await` needed).
 * - A tool registered with `{ fn, async: true }` (or named in `async`) is
 *   answered `{ kind: "future" }` and starts at once, so `await tool(...)` and
 *   `asyncio.gather(...)` fan-outs run concurrently. When the cell waits, every
 *   settled answer among the calls it waits on goes back in one batch; if none
 *   has settled, the driver awaits the first.
 * - A tool's own failure (a sync throw or a rejected promise) reaches the cell
 *   as an exception ({@link hostError}). An answer that does not encode, or a
 *   resume the guest refuses, rejects `run` or `drive` and cancels the cell.
 * - With `fuelSlice`, the cell runs in slices of that much fuel and the driver
 *   yields to the event loop between slices (`yieldEvery`), so one busy cell does
 *   not starve other requests of the isolate. Before each new slice it reads
 *   `fuelWanted()`: a native operation that needs more than the budget left stops
 *   the cell before it starts (the reference host's advice). The budget counts what
 *   the engine charged, overdrafts included: a native that charges after it runs
 *   (`str.replace`, `json.loads`, ...) can take more than the slice in one step, and
 *   the next slice is then refused. While it slices, it turns on `setGcYield`,
 *   so a collection step ends a slice too, without fuel charged for it.
 */

import { Float, isHostErrorKind } from "./abi.ts";
import { type HostError, type HostValue, MmError, type Outcome, type Progress, type Resume, type Session, U64_MAX } from "./host.ts";

export interface ToolCall {
	call: number;
	/** Stable id returned by Session.define. */
	function: number;
	name: string;
	args: HostValue[];
	kwargs: Map<string, HostValue>;
}

export type Tool = (call: ToolCall) => unknown;
export type ToolEntry = Tool | { readonly fn: Tool; readonly async?: boolean };

export interface SleepOptions {
	/** Maximum allowed delay in seconds (larger delays raise `ValueError` in Python). */
	maxSeconds?: number;
}

export interface YieldInfo {
	elapsedMs: number;
	slices: number;
	fuel: number;
	phase: "compute" | "waiting";
}

/** Builtin host-call name used to hook `asyncio.sleep(delay, result=None)`. */
export const SLEEP_TOOL = "asyncio.sleep";

export interface RunOptions {
	/**
	 * Tools by the host-call name the guest reports (`module.function`, or
	 * `function` for builtins). Both sync and `async` JS functions default to
	 * synchronous Python calls (`x = tool(...)`). Pass `{ fn, async: true }` (or
	 * list the name in `async`) for an awaitable coroutine tool (`await tool(...)`,
	 * `asyncio.gather(...)`).
	 */
	tools?: Record<string, ToolEntry>;
	/** Tool names that return an awaitable host future instead of blocking the Python call. */
	async?: ReadonlySet<string>;
	/**
	 * When set (and `"asyncio.sleep"` is registered as an untyped builtin on the
	 * session), answers `asyncio.sleep(delay, result=None)` with real non-blocking
	 * `setTimeout` timers (cleared automatically when the run ends).
	 */
	sleep?: boolean | SleepOptions;
	filename?: string;
	/** Positive safe integer fuel per slice; `undefined` uses the session's per-cell fuel. */
	fuelSlice?: number;
	/** Nonnegative safe integer fuel for the whole cell, with or without slicing. */
	fuelBudget?: number;
	/**
	 * Periodic wall-clock yield window in milliseconds, covering both compute
	 * (via `session.setDeadline`) and async tool waits. On runtimes whose clock
	 * freezes during synchronous CPU (e.g. Cloudflare Workers), pair with `fuelSlice`.
	 */
	yieldTimeMs?: number;
	/**
	 * Called whenever `yieldTimeMs` elapses. Return `"continue"` to re-arm the
	 * window and keep running, or `"stop"` to pause and return `{ kind: "stopped" }`.
	 * Defaults to `"stop"` when omitted.
	 */
	onYield?: (info: YieldInfo) => "continue" | "stop" | Promise<"continue" | "stop">;
	/** Yields between slices; default a macrotask (`setTimeout(0)`), which lets other requests run. */
	yieldEvery?: () => Promise<void>;
	/**
	 * Called when the cell parks for a request or a deadline, or waits on calls the
	 * driver did not start (a restored session). Return the resume, or `undefined` to
	 * end the run there and leave the session stopped (`stopped`).
	 */
	onStop?: (p: Progress) => Resume | undefined | Promise<Resume | undefined>;
}

/** How a run ended; `fuel` is the metered charge (0 if unmetered). */
export type RunResult = { slices: number; fuel: number } & (
	| { kind: "complete"; progress: Extract<Progress, { kind: "complete" }> }
	| { kind: "error"; progress: Extract<Progress, { kind: "error" }> }
	| { kind: "budget" }
	| { kind: "stopped"; progress: Progress }
);

/** Turns a thrown tool error into the host error the cell sees (`e.kind` names the Python class). */
export function hostError(e: unknown): HostError {
	if (e && typeof e === "object") {
		const o = e as { kind?: unknown; message?: unknown; data?: unknown; cls?: unknown };
		const kind = o.kind;
		const err: HostError = {
			kind: isHostErrorKind(kind) ? kind : "RuntimeError",
			message: typeof o.message === "string" ? o.message : String(e),
		};
		if (o.data !== undefined) err.data = o.data as HostValue;
		if (typeof o.cls === "string") err.cls = o.cls;
		return err;
	}
	return { kind: "RuntimeError", message: String(e) };
}

const macrotask = () => new Promise<void>((r) => setTimeout(r, 0));

interface Open {
	done: Outcome | undefined;
	promise: Promise<void>;
}

const METER = U64_MAX - 1n; // Largest finite wire total; only the slice grants authorize work.
const min = (a: bigint, b: bigint) => (a < b ? a : b);

/** Runs one cell to its end (or a stop `onStop` declines) and returns how it ended. */
export function run(session: Session, source: string, options: RunOptions = {}): Promise<RunResult> {
	return execute(session, { kind: "run", source }, options);
}

/** Drives a stopped cell, including one restored from a snapshot. Calls already
 * waiting on external futures need an answer from `onStop`. */
export function drive(session: Session, options: RunOptions = {}): Promise<RunResult> {
	return execute(session, { kind: "drive" }, options);
}

type Entry = { kind: "run"; source: string } | { kind: "drive" };

async function execute(session: Session, entry: Entry, o: RunOptions): Promise<RunResult> {
	const { fuelSlice, fuelBudget, yieldTimeMs } = o;
	if (fuelSlice !== undefined && (!Number.isSafeInteger(fuelSlice) || fuelSlice <= 0)) {
		throw new RangeError("fuelSlice must be a positive safe integer");
	}
	if (fuelBudget !== undefined && (!Number.isSafeInteger(fuelBudget) || fuelBudget < 0)) {
		throw new RangeError("fuelBudget must be a nonnegative safe integer");
	}
	if (
		yieldTimeMs !== undefined &&
		(!Number.isFinite(yieldTimeMs) || yieldTimeMs <= 0 || yieldTimeMs > 2_147_483_647)
	) {
		throw new RangeError("yieldTimeMs must be a positive finite number <= 2147483647");
	}
	if (o.sleep && typeof o.sleep === "object" && o.sleep.maxSeconds !== undefined) {
		if (!Number.isFinite(o.sleep.maxSeconds) || o.sleep.maxSeconds < 0) {
			throw new RangeError("sleep.maxSeconds must be a nonnegative finite number");
		}
	}
	if (o.yieldEvery !== undefined && typeof o.yieldEvery !== "function") throw new TypeError("yieldEvery must be callable");
	if (o.onYield !== undefined && typeof o.onYield !== "function") throw new TypeError("onYield must be callable");
	return session.runExclusive(entry.kind, (call) => driveLoop(
		session, entry, o, call,
		fuelSlice === undefined ? undefined : BigInt(fuelSlice),
		fuelBudget === undefined ? null : BigInt(fuelBudget),
	));
}

async function driveLoop(
	session: Session, entry: Entry, o: RunOptions, call: <T>(op: () => T) => T,
	slice: bigint | undefined, budget: bigint | null,
): Promise<RunResult> {
	const initial = entry.kind === "run" ? entry : call(() => session.pending());
	if (!initial) throw new MmError("abi", "drive requires a stopped session");
	const pending = initial.kind === "run" ? null : initial;
	const open = new Map<number, Open>();
	const timers = new Set<ReturnType<typeof setTimeout>>();
	const original = call(() => session.fuelTotal(true));
	const cap = original === null ? budget : budget === null ? original : min(original, budget);
	if (cap === 0n) {
		if (pending) call(() => session.cancel());
		return { kind: "budget", slices: 0, fuel: 0 };
	}
	// Without a slice, the guest must choose the initial grant: only it knows the
	// queued next-cell override. Its total then both authorizes and meters work.
	let meter = slice === undefined ? cap : METER;
	const yieldMs = o.yieldTimeMs;
	const sleepOpt = o.sleep === true ? {} : o.sleep && typeof o.sleep === "object" ? o.sleep : null;
	let used = 0n;
	// A pending fuel park gets its first grant in the loop, after checking fuelWanted.
	const needsGrant = pending?.kind === "parked" && pending.reason === "fuel" && slice !== undefined;
	let savedGrant: { fuel: bigint | null; used: bigint } | undefined;
	const overrideGrant = (grant: bigint, current?: bigint | null) => {
		// A refill may be the first override, after work on the guest's own grant.
		if (pending && !savedGrant && current === undefined) current = call(() => session.fuel(true));
		if (meter === null) {
			call(() => session.setFuelTotal(METER));
			meter = METER;
		}
		call(() => session.setFuel(grant));
		if (current !== undefined) savedGrant = { fuel: current, used };
	};
	let slices = entry.kind === "run" ? 1 : 0;
	let gcYield = false;
	let queuedSlice = false;
	let started = false;
	let windowStart = 0;
	const armWindow = () => {
		if (yieldMs !== undefined) {
			const rem = Math.max(0, yieldMs - (session.now() - windowStart));
			call(() => session.setDeadline(rem));
		}
	};
	const resetWindow = () => {
		windowStart = session.now();
		if (yieldMs !== undefined) call(() => session.setDeadline(yieldMs));
	};
	const resume = (r: Resume) => {
		if (slices === 0) slices++;
		armWindow();
		return call(() => session.resume(r));
	};
	try {
		if (meter !== original) call(() => session.setFuelTotal(meter));
		if (slice !== undefined) {
			if (!session.gcYield) {
				call(() => session.setGcYield(true));
				gcYield = true;
			}
			if (!needsGrant) {
				overrideGrant(cap === null ? slice : min(slice, cap));
				queuedSlice = !pending;
			}
		} else if (pending && cap !== null) {
			// Only start clamps the cell grant to the total. An already stopped
			// cell may still have an unlimited grant, which would not meter at all.
			const grant = call(() => session.fuel(true));
			if (grant === null || grant > cap) overrideGrant(cap, grant);
		}
		if (yieldMs !== undefined) resetWindow();
		const filename = o.filename ?? "cell.py";
		let p = initial.kind === "run" ? call(() => session.start(initial.source, filename)) : initial;
		started = true;
		queuedSlice = false;
		for (;;) {
			if (meter !== null) used = meter - call(() => session.fuelTotal(true))!;
			const fuel = Number(used);
			if (!Number.isSafeInteger(fuel)) throw new RangeError("fuel charge is not a safe integer");
			if (p.kind === "complete") return { kind: "complete", progress: p, slices, fuel };
			if (p.kind === "error") return { kind: "error", progress: p, slices, fuel };
			const left = cap === null ? METER - used : cap - used;
			// A request can park a native operation again before it runs; its quoted
			// cost still applies, even though the new stop is not a fuel park.
			const wanted = p.kind === "parked" && meter !== null ? call(() => session.fuelWanted(true)) : 0n;
			if (left <= 0n || wanted > left) {
				call(() => session.cancel());
				return { kind: "budget", slices, fuel };
			}
			switch (p.kind) {
				case "host-call": {
					const raw = o.tools && Object.hasOwn(o.tools, p.name) ? o.tools[p.name] : undefined;
					if (raw === undefined && p.name === SLEEP_TOOL && sleepOpt !== null) {
						const arg0 = p.args[0];
						const delay = typeof arg0 === "number" ? arg0 : arg0 instanceof Float ? arg0.value : 0;
						if (sleepOpt.maxSeconds !== undefined && delay > sleepOpt.maxSeconds) {
							p = resume({
								kind: "error",
								error: { kind: "ValueError", message: `sleep delay ${delay}s exceeds limit ${sleepOpt.maxSeconds}s` },
							});
							break;
						}
						if (!Number.isFinite(delay) || delay * 1000 > 2_147_483_647) {
							p = resume({
								kind: "error",
								error: { kind: "ValueError", message: `sleep delay ${delay}s exceeds maximum timer duration` },
							});
							break;
						}
						if (delay <= 0) {
							p = resume({ kind: "value", value: null });
							break;
						}
						const entry: Open = { done: undefined, promise: Promise.resolve() };
						entry.promise = new Promise<void>((resolve) => {
							const id = setTimeout(() => {
								timers.delete(id);
								entry.done = { ok: true, value: null };
								resolve();
							}, delay * 1000);
							timers.add(id);
						});
						open.set(p.call, entry);
						p = resume({ kind: "future" });
						break;
					}
					let tool: Tool | undefined;
					let isAsync = false;
					if (typeof raw === "function") {
						tool = raw;
						isAsync = o.async?.has(p.name) ?? false;
					} else if (raw && typeof raw === "object" && Object.hasOwn(raw, "fn") && typeof raw.fn === "function") {
						tool = raw.fn;
						isAsync = (Object.hasOwn(raw, "async") && raw.async === true) || (o.async?.has(p.name) ?? false);
					}
					const args: ToolCall = { call: p.call, function: p.function, name: p.name, args: p.args, kwargs: p.kwargs };
					if (!tool) {
						p = resume({ kind: "error", error: { kind: "NameError", message: `no tool ${p.name}` } });
					} else if (isAsync) {
						const entry: Open = { done: undefined, promise: Promise.resolve() };
						const fn = tool;
						entry.promise = (async () => {
							try {
								entry.done = { ok: true, value: ((await fn(args)) ?? null) as HostValue };
							} catch (e) {
								entry.done = { ok: false, error: hostError(e) };
							}
						})();
						open.set(p.call, entry);
						p = resume({ kind: "future" });
					} else {
						// Default (sync in Python): await both sync and async JS tools while the
						// cell stays paused (`session.runExclusive` keeps ownership). Only the
						// tool's own throw/rejection becomes a Python exception; an unencodable
						// return value or refused resume ends the run and cancels the cell.
						let answer: Resume;
						try {
							answer = { kind: "value", value: ((await tool(args)) ?? null) as HostValue };
						} catch (e) {
							if (session.isDead) throw e;
							answer = { kind: "error", error: hostError(e) };
						}
						p = resume(answer);
					}
					break;
				}
				case "waiting": {
					const mine = p.calls.filter((c) => open.has(c));
					if (mine.length === 0) {
						const r = await o.onStop?.(p);
						if (!r) return { kind: "stopped", progress: p, slices, fuel };
						p = resume(r);
						break;
					}
					let timedOut = false;
					if (!mine.some((c) => open.get(c)?.done)) {
						if (yieldMs !== undefined) {
							const rem = Math.max(0, yieldMs - (session.now() - windowStart));
							let tid: ReturnType<typeof setTimeout> | undefined;
							const timer = new Promise<"yield">((resolve) => {
								tid = setTimeout(() => {
									if (tid !== undefined) timers.delete(tid);
									resolve("yield");
								}, rem);
								timers.add(tid);
							});
							const raced = await Promise.race([
								Promise.race(mine.map((c) => (open.get(c) as Open).promise)).then(() => "ready" as const),
								timer,
							]);
							if (tid !== undefined) {
								clearTimeout(tid);
								timers.delete(tid);
							}
							if (raced === "yield" && !mine.some((c) => open.get(c)?.done)) {
								timedOut = true;
							}
						} else {
							await Promise.race(mine.map((c) => (open.get(c) as Open).promise));
						}
					}
					if (timedOut) {
						const act = o.onYield
							? await o.onYield({
								elapsedMs: session.now() - windowStart,
								slices,
								fuel,
								phase: "waiting",
							})
							: "stop";
						if (act === "stop") return { kind: "stopped", progress: p, slices, fuel };
						resetWindow();
						break;
					}
					const items: [number, Outcome][] = [];
					for (const c of mine) {
						const done = open.get(c)?.done;
						if (done) {
							items.push([c, done]);
							open.delete(c);
						}
					}
					p = resume({ kind: "batch", items });
					break;
				}
				case "parked": {
					if (p.reason === "deadline" && yieldMs !== undefined) {
						const act = o.onYield
							? await o.onYield({
								elapsedMs: session.now() - windowStart,
								slices,
								fuel,
								phase: "compute",
							})
							: "stop";
						if (act === "stop") return { kind: "stopped", progress: p, slices, fuel };
						resetWindow();
						slices++;
						p = resume({ kind: "continue" });
						break;
					}
					if (p.reason !== "fuel" || slice === undefined) {
						const r = await o.onStop?.(p);
						if (!r) return { kind: "stopped", progress: p, slices, fuel };
						if (p.reason === "fuel" && r.kind === "continue") {
							overrideGrant(left);
							slices++;
						}
						p = resume(r);
						break;
					}
					await (o.yieldEvery ?? macrotask)();
					overrideGrant(min(slice > wanted ? slice : wanted, left));
					slices++;
					p = resume({ kind: "continue" });
					break;
				}
				default:
					throw new MmError("abi", "unknown progress");
			}
		}
	} catch (e) {
		if (started && !session.isDead) call(() => session.cancel());
		throw e;
	} finally {
		for (const id of timers) clearTimeout(id);
		timers.clear();
		try {
			if (yieldMs !== undefined && !session.isDead) call(() => session.setDeadline(null));
		} finally {
			try {
				if (meter !== original && !session.isDead) {
					// A saturated temporary cap hides any excess charge. Do not authorize
					// later cells against a session balance we can no longer account for.
					const rest = original === null ? null : used === meter ? 0n : original - min(original, used);
					call(() => session.setFuelTotal(rest));
				}
			} finally {
				try {
					if (savedGrant && !session.isDead && call(() => session.phase()) !== "idle") {
						const originalGrant = savedGrant.fuel;
						const spent = used - savedGrant.used;
						const rest = originalGrant === null ? null : originalGrant - min(originalGrant, spent);
						call(() => session.setFuel(rest));
					}
					if (queuedSlice && !session.isDead) call(() => session.setFuel(session.cellFuel));
				} finally {
					if (gcYield && !session.isDead) call(() => session.setGcYield(false));
				}
			}
		}
	}
}
