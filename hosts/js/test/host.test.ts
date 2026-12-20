// The JS host against the scenarios of the reference host's tests
// (crates/mm-wasm-host/tests/parity.rs and upgrade.rs). The reference host
// compares the guest with the native facade; here the same scenarios run on the
// same shipped guest and check the facade's documented results directly.
//
// Needs the guests: `npm run guests` (MM_GUEST_DIR overrides hosts/js/guests).
// MM_GUEST names the guest the scenarios run on: `default`, or `bundle` for the
// bundle guest (its bytecode served from its custom sections). MM_GUEST_OLD
// names a guest of another build (another build id) for the upgrade test:
// `core35` by default; `cargo xtask js-host` gives the reference host's
// `mod-uuid` build.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { Worker } from "node:worker_threads";
import { drive, run, SLEEP_TOOL, type YieldInfo } from "../src/driver.ts";
import {
	Float,
	type HostError,
	type HostModule,
	type HostValue,
	MmError,
	op,
	option,
	type Progress,
	putOptions,
	Runtime,
	type Session,
	type SessionOptions,
	sessionOptions,
	SessionTemplate,
	toJs,
	Tuple,
	U64_MAX,
	Unconverted,
	untypedModule,
	Writer,
} from "../src/host.ts";

const dir = process.env.MM_GUEST_DIR ?? join(dirname(fileURLToPath(import.meta.url)), "../guests");
const guest = (name: string) => readFileSync(join(dir, `${name}.wasm`));
const main = process.env.MM_GUEST ?? "default";
const rt = await Runtime.create(guest(main));
const LIMITS = { memory: 64 << 20, recursionDepth: 200, fuel: null };
const options = sessionOptions({ limits: LIMITS });

function module(): HostModule {
	return {
		name: "tools",
		functions: [
			{
				name: "search",
				params: [
					{ name: "query", annotation: "str" },
					{ name: "limit", annotation: "int" },
				],
				returns: "list",
				doc: "Search.",
				dictAsKwargs: true,
			},
			{ name: "fetch", params: [{ name: "args", kind: "var-positional" }, { name: "kwargs", kind: "var-keyword" }] },
		],
		constants: [["VERSION", 3]],
		exceptions: [{ name: "ToolError", base: "RuntimeError", doc: "A tool failed." }],
	};
}

const zoneDirs = ["/usr/share/zoneinfo", process.env.TZDIR, "/etc/zoneinfo"].filter(
	(dir): dir is string => Boolean(dir),
);

const zones = (key: string) => {
	for (const dir of zoneDirs) {
		try {
			return readFileSync(`${dir}/${key}`);
		} catch {}
	}
	return undefined;
};

test("templates reset to a fresh cell boundary, with instance-local ownership", () => {
	const setup = rt.session(options);
	setup.define(module());
	setup.start("state = [3, 7]", "cell.py");
	const saved = SessionTemplate.capture(setup);
	const fresh = saved.instantiate();
	const other = rt.session(options);
	other.define(module());
	assert.throws(() => other.resetTo(saved), { kind: "snapshot", detail: { kind: "mismatch" } });
	// In the template's own instance, a session whose host definitions are
	// not the template's: the guest's mismatch reaches the host typed.
	const redefined = saved.instantiate();
	redefined.define({ name: "extra", functions: [{ name: "f", params: [] }] });
	assert.throws(() => redefined.resetTo(saved), { kind: "snapshot", detail: { kind: "mismatch" } });
	redefined.dispose();
	other.start("state = [3, 7]", "cell.py");
	other.setFuel(10_000);
	other.setupDone();
	let out = "";
	setup.setOutput((_, text) => { out += text; });
	setup.start("import json\nstate.append(11)\nleak = 23", "cell.py");
	setup.setFuel(10_000);
	fresh.setFuel(10_000);
	setup.resetTo(saved);
	setup.setupDone();
	fresh.setupDone();
	const cell = "import tools\nprint(state)\n(state[:], 'leak' in globals(), tools.VERSION)";
	const expected = fresh.start(cell, "cell.py");
	assert.deepEqual(other.start(cell, "cell.py"), expected);
	assert.equal(other.fuel(), fresh.fuel());
	other.dispose();
	assert.equal(out, "");
	assert.deepEqual(setup.start(cell, "cell.py"), expected);
	assert.ok(expected.kind === "complete" && expected.completion?.repr === "([3, 7], False, 3)");
	assert.equal(out, "[3, 7]\n");
	assert.equal(setup.fuel(), fresh.fuel());
	setup.start("tools.fetch('busy')", "cell.py");
	assert.throws(() => SessionTemplate.capture(setup), { kind: "snapshot", detail: { kind: "busy" } });
	setup.dispose();
	const again = saved.instantiate();
	saved.dispose();
	assert.deepEqual(again.start(cell, "cell.py"), expected);
	again.dispose();
	fresh.dispose();
});

test("parked restore replaces the dropped session in its instance", () => {
	const s = rt.session(options);
	s.define(module());
	const saved = SessionTemplate.capture(s);
	const expected = s.start("import tools\ntools.fetch('parked') * 3", "cell.py");
	const image = s.snapshot();
	s.requestPark();
	const restored = s.restore(image, options);
	assert.throws(() => s.pending(), { kind: "abi" });
	assert.deepEqual(restored.pending(), expected);
	const done = restored.resume({ kind: "value", value: 7 });
	assert.ok(done.kind === "complete" && done.completion?.repr === "21");
	restored.resetTo(saved); // A new instance would refuse this template.
	saved.dispose();
	restored.dispose();
});

test("host errors, kwargs, call log, hints, text cut, zones, fuel_wanted, stubs", () => {
	const CELL = `import tools
from zoneinfo import ZoneInfo
from datetime import datetime
r = tools.search({'query': 'q', 'limit': 2})
try:
    tools.fetch('x')
except tools.ToolError as e:
    print('caught', type(e).__name__, e.tool, e.data, isinstance(e, RuntimeError))
paris = ZoneInfo('Europe/Paris')
print(datetime(2026, 7, 1, 12, tzinfo=paris).utcoffset())
x = 7 ** 100000
list(range(300))
`;
	const s = rt.session(sessionOptions({ limits: LIMITS, textLimit: 40 }));
	let out = "";
	s.setOutput((_, t) => {
		out += t;
	});
	s.setZoneSource(zones);
	s.setHint("network", "Use the http tool.");
	s.setTextCut("head-tail");
	const refs = s.define(module());
	assert.deepEqual(
		refs.map((r) => r.name),
		["tools.search", "tools.fetch"],
	);
	s.setFuel(5_000);
	const wanted: number[] = [];
	const calls: Progress[] = [];
	let p = s.start(CELL, "cell.py");
	for (;;) {
		if (p.kind === "host-call") {
			calls.push(p);
			p =
				p.name === "tools.search"
					? s.resume({ kind: "value", value: [1] })
					: s.resume({
							kind: "error",
							error: { kind: "Exception", message: "down", data: { code: 503 }, cls: "tools.ToolError" },
						});
		} else if (p.kind === "parked" && p.reason === "fuel") {
			const w = s.fuelWanted();
			wanted.push(w);
			s.setFuel(Math.max(w, 5_000));
			p = s.resume({ kind: "continue" });
		} else break;
	}
	// dict_as_kwargs binds the dict to the typed parameters.
	const search = calls[0];
	assert.ok(search?.kind === "host-call");
	assert.deepEqual(search.args, ["q", 2]);
	assert.ok(out.includes("caught ToolError tools.fetch {'code': 503} True"), out);
	assert.ok(out.includes("2:00:00\n"), out);
	assert.ok(
		wanted.some((w) => w > 5_000),
		`the big int parked before starting: ${wanted}`,
	);
	assert.ok(p.kind === "complete" && p.completion?.reprTruncated, JSON.stringify(p));
	assert.ok(p.kind === "complete" && p.completion?.repr.includes("bytes omitted"));
	assert.deepEqual(
		s.callLog().map((c) => [c.name, c.status]),
		[
			["tools.search", "returned"],
			["tools.fetch", "raised"],
		],
	);
	assert.ok(s.stubs().some(([m, t]) => m === "tools" && t.includes("def search")));
	assert.ok(s.environment().includes("tools"));

	// The hint reaches the uncaught exception, cut at the text limit: the traceback keeps its end.
	const hinted = s.start("import requests", "h.py");
	assert.ok(hinted.kind === "error", JSON.stringify(hinted));
	assert.equal(hinted.error.message, "No module named 'requests'");
	assert.ok(hinted.error.truncated && hinted.error.traceback.endsWith("ool.\n"), hinted.error.traceback);

	// The image restores with its definitions, call log and globals.
	const r = rt.restore(s.snapshot(), options);
	assert.deepEqual(r.callLog(), s.callLog());
	let tail = "";
	r.setOutput((_, t) => {
		tail += t;
	});
	r.start("print(len(r), tools.VERSION, paris.key)\nr");
	assert.equal(tail, "1 3 Europe/Paris\n");
});

test("host modules, module dunders, int bits text and GC stress, before and after a restore", () => {
	const DUNDERS = "import tools\ndef f(): pass\nclass C: pass\nprint(__name__, __file__, f.__module__, repr(C).split()[1])\n";
	const BIG = "[2 ** 20000, {'k': -(3 ** 20000)}]";
	const GARBAGE =
		"a = []; a.append(a)\nfor i in range(200):\n    b = [i, (i, str(i)), {'x': [i]}]\nprint(len(a[0][0]), b[2]['x'][0])\n";
	const s = rt.session(options);
	let out = "";
	s.setOutput((_, t) => {
		out += t;
	});
	s.define(module());
	s.define(untypedModule("", ["lookup"]));
	s.setModuleDunders("job", "/work/job.py");
	s.setIntBitsText(true);
	s.setGcStress(true);
	const results = [DUNDERS, BIG, GARBAGE].map((src) => s.start(src, "c.py"));
	assert.ok(out.startsWith("job /work/job.py job 'job.C'>\n"), out);
	assert.ok(out.endsWith("1 199\n"), out);
	const big = results[1];
	assert.ok(big?.kind === "complete" && big.completion?.repr.includes("<int with 20001 bits>"), JSON.stringify(big));
	const modules = s.hostModules();
	assert.deepEqual(
		modules.map((m) => m.name),
		["", "tools"],
	);
	assert.deepEqual(modules[1]?.exceptions, [{ name: "ToolError", base: "RuntimeError", doc: "A tool failed." }]);
	assert.equal(modules[1]?.functions[0]?.dictAsKwargs, true);

	// Definitions survive the image; the host-side settings are the restoring host's:
	// given in the options record, or set afterwards.
	const image = s.snapshot();
	const r = rt.restore(image, options);
	assert.deepEqual(r.hostModules(), modules);
	const before = r.start(BIG, "c.py");
	assert.ok(before.kind === "error" && before.error.typeName === "ValueError", JSON.stringify(before));
	assert.deepEqual(rt.restore(image, sessionOptions({ limits: LIMITS, intBitsText: true })).start(BIG, "c.py"), big);
	r.setIntBitsText(true);
	assert.deepEqual(r.start(BIG, "c.py"), big);
});

// `setupDone` is `Session::setup_done` (crates/mm-wasm-host/tests/parity.rs,
// setup_done_matches_the_native_facade): seen in the image, where the unit the setup
// dropped stays through the next cell when the setup was marked done.
test("setupDone: the cell after a setup marked done does not reclaim code, also after a restore", () => {
	const extra = `def extra(x):\n    '''${"x".repeat(8192)}'''\n    return x\n`;
	let tools = "";
	for (let i = 0; i < 64; i++) {
		tools +=
			`def tool_${i}(first, second=None, *rest, **options):\n    '''Tool ${i}: gathers its arguments.'''\n` +
			`    gathered = [first, second, len(rest), sorted(options), 'tool_${i}']\n` +
			`    for item in rest:\n        gathered.append((item, 'tool_${i}'))\n    return gathered\n`;
	}
	tools += "del extra\n";
	const scenario = (mark: boolean, from?: Uint8Array) => {
		let s: Session;
		if (from) {
			s = rt.restore(from, options);
		} else {
			s = rt.session(options);
			for (const src of [extra, tools]) assert.deepEqual(s.start(src, "setup.py"), { kind: "complete", completion: null });
		}
		const setup = s.snapshot();
		if (mark) s.setupDone();
		const p = s.start("tool_3(1, 2, 3)[0]", "c.py");
		assert.ok(p.kind === "complete" && p.completion?.repr === "1", JSON.stringify(p));
		return { setup, after: s.snapshot().length };
	};
	const plain = scenario(false);
	const marked = scenario(true);
	// Unmarked, the cell's start reclaimed `extra`'s unit (8 KiB of docstring).
	assert.ok(marked.after > plain.after + 8192, `${marked.after} and ${plain.after}`);
	assert.ok(plain.setup.length > plain.after + 8192);
	// Each setup image was taken before the mark, so it holds the unmarked count: a
	// restored session reclaims unless the host marks it, as the original.
	assert.equal(scenario(false, plain.setup).after, plain.after);
	assert.equal(scenario(true, plain.setup).after, marked.after);
	assert.equal(scenario(false, marked.setup).after, plain.after);
});

test("the options record: each option reaches a new session; a restore takes the host-side ones", () => {
	// Only what differs from the defaults is written: tag, u32 length, payload.
	const bytes = (o: SessionOptions) => {
		const w = new Writer();
		putOptions(w, o);
		return [...w.bytes()];
	};
	assert.deepEqual(bytes(sessionOptions()), [0, 0, 0, 0]);
	assert.deepEqual(bytes(sessionOptions({ gcStress: true })), [6, 0, 0, 0, option.GC_STRESS, 1, 0, 0, 0, 1]);
	assert.deepEqual(bytes(sessionOptions({ parkPoll: false })), [6, 0, 0, 0, option.PARK_POLL, 1, 0, 0, 0, 0]);
	assert.deepEqual(
		bytes(sessionOptions({ limits: { recursionDepth: 7 }, textCut: "head-tail" })),
		[15, 0, 0, 0, option.RECURSION_DEPTH, 4, 0, 0, 0, 7, 0, 0, 0, option.TEXT_CUT, 1, 0, 0, 0, 1],
	);
	assert.equal(rt.session(sessionOptions({ limits: LIMITS, gcStress: true })).start("[1] * 3", "c.py").kind, "complete");
	const noPoll = rt.session(sessionOptions({ limits: LIMITS, parkPoll: false }));
	noPoll.requestPark();
	const noPollRes = noPoll.start("for i in range(10_000): pass\n7", "c.py");
	assert.ok(noPollRes.kind === "complete" && noPollRes.completion?.repr === "7", JSON.stringify(noPollRes));
	noPoll.dispose();

	// Every other option, against what the defaults do.
	const all = sessionOptions({
		limits: { memory: 48 << 20, recursionDepth: 100, fuel: 100_000 },
		textLimit: 64,
		hostArgs: { maxBytes: 1000, maxDepth: 3, lenient: true },
		wallClock: false,
		entropy: false,
		zoneSource: false,
		textCut: "head-tail",
		intBitsText: true,
	});
	const s = rt.session(all);
	const plain = rt.session(sessionOptions());
	for (const t of [s, plain]) {
		t.define(untypedModule("", ["tool"]));
		t.setZoneSource(zones);
	}
	assert.ok(s.environment().includes("Limits: memory 48 MiB, recursion depth 100, 100000 fuel units per cell."));
	assert.ok(plain.environment().includes("Limits: memory 256 MiB, recursion depth 1000, no instruction budget."), plain.environment());
	const run = (t: Session, src: string) => {
		const p = t.start(src, "c.py");
		if (p.kind === "host-call") t.cancel();
		return p;
	};
	const raised = (p: Progress) => (p.kind === "error" ? p.error.typeName : p.kind);
	const RECURSE = "def f(n):\n    return n if n == 150 else f(n + 1)\nf(0)";
	const CLOCKS = ["import time\ntime.time()", "import os\nos.urandom(4)", "from zoneinfo import ZoneInfo\nZoneInfo('Europe/Paris')"];
	const NOT_FOUND = "zoneinfo._common.ZoneInfoNotFoundError";
	assert.deepEqual(
		[RECURSE, ...CLOCKS].map((src) => raised(run(s, src))),
		["RecursionError", "RuntimeError", "RuntimeError", NOT_FOUND],
	);
	assert.deepEqual(
		[RECURSE, ...CLOCKS].map((src) => raised(run(plain, src))),
		["complete", "complete", "complete", "complete"],
	);
	const texts = (t: Session) =>
		["list(range(300))", "2 ** 20000"].map((src) => {
			const p = t.start(src, "c.py");
			assert.ok(p.kind === "complete" && p.completion !== null, JSON.stringify(p));
			return p.completion.repr;
		});
	const [cut, bits] = texts(s);
	assert.ok(cut?.startsWith("[0, 1, 2") && cut.includes("bytes omitted") && cut.endsWith("299]"), cut);
	assert.equal(bits, "<int with 20001 bits>");
	const args = (t: Session, src: string) => {
		const p = run(t, src);
		assert.ok(p.kind === "host-call", JSON.stringify(p));
		return p.args;
	};
	const [set] = args(s, "tool({1, 2})");
	assert.ok(set instanceof Unconverted && set.kind === "opaque" && set.typeName === "set", JSON.stringify(set));
	const [long] = args(s, "tool('x' * 5000)");
	assert.ok(long instanceof Unconverted && long.kind === "too-large", JSON.stringify(long));
	let deep: unknown = args(s, "tool([[[[[1]]]]])")[0];
	while (Array.isArray(deep)) deep = deep[0];
	assert.ok(deep instanceof Unconverted && deep.kind === "too-deep", JSON.stringify(deep));
	assert.deepEqual(args(plain, "tool('x' * 5000)"), ["x".repeat(5000)]);
	assert.deepEqual(args(plain, "tool([[[[[1]]]]])"), [[[[[[1]]]]]]);
	const quiet = rt.session(sessionOptions({ limits: LIMITS, lastExprValue: false }));
	assert.deepEqual(quiet.start("1 + 1", "c.py"), { kind: "complete", completion: null });

	// A restore takes the limits and the host-side settings from its options, and the
	// text limit, lastExprValue and hostArgs from the image.
	const image = s.snapshot();
	const back = rt.restore(image, sessionOptions({ textLimit: 4096, hostArgs: { maxBytes: 1 << 30 } }));
	assert.ok(back.environment().includes("Limits: memory 48 MiB, recursion depth 100, no instruction budget."), back.environment());
	assert.deepEqual(
		CLOCKS.map((src) => raised(run(back, src))),
		["complete", "complete", NOT_FOUND],
	);
	const headCut = back.start("list(range(300))", "c.py");
	assert.ok(
		headCut.kind === "complete" && headCut.completion?.reprTruncated === true && !headCut.completion.repr.includes("omitted"),
		JSON.stringify(headCut),
	);
	assert.equal(raised(back.start("2 ** 20000", "c.py")), "ValueError");
	const [stillCapped] = args(back, "tool('x' * 5000)");
	assert.ok(stillCapped instanceof Unconverted && stillCapped.kind === "too-large", JSON.stringify(stillCapped));
	const same = rt.restore(image, all);
	same.setZoneSource(zones);
	assert.deepEqual(
		CLOCKS.map((src) => raised(run(same, src))),
		["RuntimeError", "RuntimeError", NOT_FOUND],
	);
	assert.deepEqual(texts(same), [cut, bits]);
});

test("fuel total, phase, typed define, resume and snapshot errors, truncation", () => {
	const LOOP = "t = 0\nfor i in range(5000):\n    t += i\nt";
	const s = rt.session(options);
	// u64::MAX, "none", crosses as i64 -1.
	assert.deepEqual([s.fuelTotal(), s.fuel()], [null, null]);
	s.setFuelTotal(3_000);
	assert.ok(s.environment().includes("3000 fuel units left for the session"));
	assert.equal(s.phase(), "idle");
	assert.deepEqual(s.start(LOOP, "l.py"), { kind: "parked", reason: "fuel" });
	assert.equal(s.phase(), "parked");
	assert.equal(s.fuelTotal(), 0);
	assert.throws(
		() => s.resume({ kind: "future" }),
		(e: unknown) =>
			e instanceof MmError && e.kind === "resume" && JSON.stringify(e.detail) === '{"kind":"unexpected","phase":"parked"}',
	);
	assert.equal(rt.restore(s.snapshot(), options).fuelTotal(), 0);
	assert.equal(s.cancel(), true);

	for (const m of [untypedModule("json", ["f"]), untypedModule("a-b", ["f"])]) {
		assert.throws(
			() => s.define(m),
			(e: unknown) => e instanceof MmError && e.kind === "define" && (e.detail as { kind: string }).kind === "invalid",
		);
	}
	// A constant given twice is refused, as `Session::define` refuses it, not kept
	// once with its last value; the module is not defined.
	assert.throws(
		() => s.define({ name: "consts", functions: [], constants: [["X", 1], ["X", 2]] }),
		{ kind: "define", message: 'invalid: "X" is defined twice' },
	);
	const missing = s.start("import consts", "c.py");
	assert.ok(missing.kind === "error" && missing.error.typeName === "ModuleNotFoundError", JSON.stringify(missing));

	const image = s.snapshot();
	image.set([3, 0], 8);
	assert.throws(
		() => rt.restore(image, options),
		(e: unknown) =>
			e instanceof MmError &&
			e.kind === "snapshot" &&
			(e.detail as { kind: string; format: number }).kind === "incompatible" &&
			(e.detail as { format: number }).format === 3,
	);

	const CUT = "fs = 'f'\nfor _ in range(22):\n    fs = frozenset([fs, (fs, 1)])\n{0: 1}[fs]\n";
	const t = rt.session(sessionOptions({ limits: LIMITS, textLimit: 4096 }));
	const a = t.start(CUT, "c.py");
	assert.ok(a.kind === "error" && a.error.truncated && new TextEncoder().encode(a.error.message).length === 4096);
	const b = t.start("1 / 0", "c.py");
	assert.ok(b.kind === "error" && !b.error.truncated && b.error.typeName === "ZeroDivisionError");

	assert.throws(
		() => t.start("def (", "bad.py"),
		(e: unknown) => e instanceof MmError && e.kind === "compile",
	);
});

test("pending re-reports every stop, also on restored sessions", () => {
	const CELL =
		"import asyncio\nx = fetch(1, 'two', [2.5, None, (b'\\x00',)], k={'a': 10 ** 30})\nasync def main():\n    return await asyncio.gather(slow(1), slow(2))\nasyncio.run(main())\n";
	const s = rt.session(options);
	s.define(untypedModule("", ["fetch", "slow"]));
	assert.equal(s.pending(), null);
	let p = s.start(CELL, "p.py");
	let stops = 0;
	while (p.kind !== "complete") {
		assert.deepEqual(s.pending(), p);
		assert.deepEqual(rt.restore(s.snapshot(), options).pending(), p);
		stops++;
		if (p.kind === "host-call" && p.name === "fetch") {
			assert.deepEqual(p.args, [1, "two", [new Float(2.5).value, null, new Tuple([new Uint8Array([0])])]]);
			assert.deepEqual(p.kwargs, new Map([["k", new Map([["a", 10n ** 30n]])]]));
			p = s.resume({ kind: "value", value: null });
		} else if (p.kind === "host-call") p = s.resume({ kind: "future" });
		else if (p.kind === "waiting") {
			const c = p.calls[0] as number;
			p = s.resume({ kind: "batch", items: [[c, { ok: true, value: c }]] });
		} else assert.fail(JSON.stringify(p));
	}
	assert.equal(s.pending(), null);
	assert.equal(stops, 5);
});

test("values cross both ways exactly", () => {
	const s = rt.session(options);
	s.define(untypedModule("", ["echo"]));
	const sent: HostValue[] = [
		1,
		2n ** 70n,
		new Float(2),
		2.5,
		-0,
		"é",
		new Uint8Array([1, 2]),
		new Tuple([null, true]),
		new Map<string, HostValue>([
			["2", 1],
			["1", 2],
		]),
	];
	let p = s.start("x = echo()\nprint(repr(x))\nx", "v.py");
	let out = "";
	s.setOutput((_, t) => {
		out += t;
	});
	assert.equal(p.kind, "host-call");
	p = s.resume({ kind: "value", value: sent });
	assert.equal(out, "[1, 1180591620717411303424, 2.0, 2.5, -0.0, 'é', b'\\x01\\x02', (None, True), {'2': 1, '1': 2}]\n");
	assert.ok(p.kind === "complete");
	// Integral floats come back as `Float`, -0.0 too.
	assert.deepEqual(p.completion?.value, [...sent.slice(0, 4), new Float(-0), ...sent.slice(5)]);
});

test("a park request between calls parks the next call instead of trapping", () => {
	const s = rt.session();
	assert.equal(s.start("1", "<a>").kind, "complete");
	s.requestPark();
	assert.equal(s.fuelWanted(), 0);
	s.define({ name: "t", functions: [{ name: "f", params: [] }] });
	let p = s.start("import t\nt.f()\nfor i in range(10**6): pass\n2", "<b>");
	if (p.kind === "parked") p = s.resume({ kind: "continue" });
	assert.equal(p.kind, "host-call");
	s.requestPark();
	p = s.resume({ kind: "value", value: null });
	assert.deepEqual(p, { kind: "parked", reason: "requested" });
	assert.equal(s.isDead, false);
});

test("a park request from inside a running cell (an output callback) parks it", () => {
	const s = rt.session();
	s.setOutput(() => s.requestPark());
	const p = s.start("print('go')\nn = 0\nwhile True:\n    n += 1\n", "loop.py");
	assert.deepEqual(p, { kind: "parked", reason: "requested" });
	assert.deepEqual(s.pending(), p);
	assert.deepEqual(rt.restore(s.snapshot()).pending(), p);
	s.setOutput(undefined);
	assert.ok(s.cancel());
	const q = s.start("6 * 7");
	assert.ok(q.kind === "complete" && q.completion?.repr === "42");
});

test("another thread parks a busy loop through the shared park signal", async () => {
	const signal = new Int32Array(new SharedArrayBuffer(4));
	const prt = await Runtime.create(guest(main), { parkSignal: signal });
	const s = prt.session();
	const worker = new Worker(
		"const { workerData } = require('node:worker_threads'); setTimeout(() => Atomics.store(workerData, 0, 1), 50);",
		{ eval: true, workerData: signal },
	);
	const t = performance.now();
	const p = s.start("n = 0\nwhile True:\n    n += 1\n", "loop.py");
	const ms = performance.now() - t;
	await worker.terminate();
	assert.deepEqual(p, { kind: "parked", reason: "requested" });
	assert.ok(ms >= 40 && ms < 1000, `${ms} ms`);
	assert.equal(Atomics.load(signal, 0), 0, "the guest took the request");
});

test("a deadline parks a running loop, and is one-shot", () => {
	const s = rt.session();
	s.setDeadline(30);
	const t = performance.now();
	const p = s.start("n = 0\nwhile n < 10**9:\n    n += 1\n", "loop.py");
	assert.deepEqual(p, { kind: "parked", reason: "deadline" });
	assert.ok(performance.now() - t >= 25);
	assert.deepEqual(s.pending(), { kind: "parked", reason: "deadline" });
	s.cancel();
	assert.equal(s.start("1").kind, "complete");
});

test("builds: restores pick the module that wrote the image; unknown builds are refused", async () => {
	const up = await Runtime.create(guest(main));
	const old = up.currentBuild();
	const s = up.session();
	s.start("x = 41");
	const image = s.snapshot();
	const fresh = await up.load(guest(process.env.MM_GUEST_OLD ?? "core35"));
	assert.notDeepEqual(fresh, old);
	assert.equal(up.builds().length, 2);
	const r = up.restore(image);
	assert.deepEqual(r.buildId(), old);
	const q = r.start("x + 1");
	assert.ok(q.kind === "complete" && q.completion?.repr === "42");
	assert.deepEqual(up.session().buildId(), fresh);
	assert.equal(up.unload(fresh), false, "the current build stays");
	assert.equal(up.unload(old), true);
	assert.throws(
		() => up.restore(image),
		(e: unknown) => e instanceof MmError && e.kind === "unknown-build",
	);
	assert.throws(
		() => up.restore(new Uint8Array([1, 2, 3])),
		(e: unknown) => e instanceof MmError && e.kind === "snapshot",
	);
});

test("the default and bundle guests share a build: images cross between them", async () => {
	const a = await Runtime.create(guest("default"));
	const b = await Runtime.create(guest("bundle"));
	assert.deepEqual(a.currentBuild(), b.currentBuild());
	for (const [from, to] of [
		[a, b],
		[b, a],
	] as const) {
		const s = from.session();
		assert.equal(s.start("import json, re, collections\nx = json.dumps(collections.Counter('abca'))").kind, "complete");
		const r = to.restore(s.snapshot());
		const q = r.start("x + re.sub('a', 'b', 'aa')");
		assert.ok(q.kind === "complete" && q.completion?.repr === `'{"a": 2, "b": 1, "c": 1}bb'`, JSON.stringify(q));
	}
});

test("a bundle guest without its sections is refused at load", async () => {
	// The bundle guest's bytes with its custom sections (id 0) dropped.
	const b = guest("bundle");
	const parts: Uint8Array[] = [b.subarray(0, 8)];
	for (let i = 8; i < b.length; ) {
		const start = i++;
		let size = 0;
		for (let shift = 0; ; shift += 7) {
			const x = b[i++] as number;
			size += (x & 0x7f) * 2 ** shift;
			if (x < 0x80) break;
		}
		if (b[start] !== 0) parts.push(b.subarray(start, i + size));
		i += size;
	}
	const stripped = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
	parts.reduce((at, p) => (stripped.set(p, at), at + p.length), 0);
	await assert.rejects(Runtime.create(stripped), (e: unknown) => e instanceof MmError && e.kind === "abi");
});

test("the driver: sync-by-default async tools, async: true fan-out, and errors", async () => {
	const s = rt.session();
	s.define({
		name: "",
		functions: [
			{ name: "slow", params: [{ name: "i", kind: "keyword-only" }], dictAsKwargs: true },
			{ name: "fail", params: [] },
			{ name: "now", params: [] },
			{ name: "fetch", params: [{ name: "x" }] },
		],
	});
	let out = "";
	s.setOutput((_, t) => {
		out += t;
	});
	// The fan-out's five calls are answered only once all five are in flight, last
	// first: the order shows they ran at once, with no timers to race on a loaded
	// machine. A driver that awaited them one at a time would leave the first
	// waiting; 10 s after it, every call is let through, and the order shows that.
	const order: number[] = [];
	const held = new Map<number, () => void>();
	let fallback: ReturnType<typeof setTimeout> | undefined;
	let letThrough = false;
	const answer = () => {
		letThrough = true;
		clearTimeout(fallback);
		for (const i of [...held.keys()].sort((a, b) => b - a)) held.get(i)?.();
	};
	const r = await run(
		s,
		`import asyncio
a = await slow(i=0)
xs = await asyncio.gather(*[slow({'i': i}) for i in range(1, 6)])
try:
    await fail()
except ValueError as e:
    print('caught', e)
print(a, xs, now(), fetch(21))
`,
		{
			async: new Set(["fail"]),
			tools: {
				slow: {
					async: true,
					fn: async (c) => {
						const i = c.args[0] as number;
						if (i > 0 && !letThrough) {
							await new Promise<void>((res) => {
								held.set(i, res);
								fallback ??= setTimeout(answer, 10_000);
								// After this call's own await is attached, so it resumes first.
								if (held.size === 5) queueMicrotask(answer);
							});
						}
						order.push(i);
						return i * 10;
					},
				},
				fail: async () => {
					throw { kind: "ValueError", message: "nope" };
				},
				now: () => 7,
				fetch: async (c) => {
					await new Promise<void>((res) => setTimeout(res, 1));
					return (c.args[0] as number) * 2;
				},
			},
		},
	);
	assert.equal(r.kind, "complete");
	assert.equal(out, "caught nope\n0 [10, 20, 30, 40, 50] 7 42\n");
	assert.deepEqual(order, [0, 5, 4, 3, 2, 1], "the fan-out ran concurrently");
});

test("the driver: a tool's own error is the cell's; an answer that does not encode ends the run", async () => {
	const s = rt.session();
	s.define(untypedModule("", ["tool"]));
	let out = "";
	s.setOutput((_, t) => {
		out += t;
	});
	const catching = (call: string) => `try:\n    ${call}\nexcept Exception as e:\n    print('caught', type(e).__name__, e)\n`;
	try {
		const thrown = await run(s, catching("tool()"), {
			tools: { tool: () => { throw { kind: "ValueError", message: "nope" }; } },
		});
		assert.equal(thrown.kind, "complete");
		assert.equal(out, "caught ValueError nope\n");
		out = "";
		const rejected = await run(s, catching("tool()"), {
			tools: { tool: async () => { throw { kind: "KeyError", message: "missing" }; } },
		});
		assert.equal(rejected.kind, "complete");
		assert.equal(out, "caught KeyError 'missing'\n");
		// A function has no host form: the answer fails to encode, which is the
		// host's error, not the tool's. The run rejects for both default and
		// `{ async: true }` tools, the cell sees no exception, and it is cancelled.
		out = "";
		const unencodable = () => () => 1;
		await assert.rejects(run(s, catching("tool()"), { tools: { tool: unencodable } }), /not a host value: function/);
		assert.equal(s.phase(), "idle");
		await assert.rejects(run(s, catching("tool()"), { tools: { tool: async () => unencodable() } }), /not a host value: function/);
		assert.equal(s.phase(), "idle");
		await assert.rejects(
			run(s, catching("await tool()"), { tools: { tool: { fn: async () => unencodable(), async: true } } }),
			/not a host value: function/,
		);
		assert.equal(s.phase(), "idle");
		assert.equal(out, "");
		assert.equal((await run(s, "1 + 1", { tools: {} })).kind, "complete");
	} finally {
		s.dispose();
	}
});

test("the driver: fuel slices yield, and a budget stops a big operation before it starts", async () => {
	const s = rt.session();
	let yields = 0;
	const r = await run(s, "t = 0\nfor i in range(100000):\n    t += i\nt", {
		tools: {},
		fuelSlice: 10_000,
		yieldEvery: async () => {
			yields++;
		},
	});
	assert.ok(r.kind === "complete" && r.progress.completion?.repr === "4999950000");
	assert.ok(yields >= 5 && r.slices === yields + 1, `${yields} yields, ${r.slices} slices`);
	// Under the int work cap (7 ** 3000000 is past it: MemoryError at once), but
	// its cost is asked for before it starts.
	const b = await run(s, "x = 7 ** 300000", { tools: {}, fuelSlice: 10_000, fuelBudget: 50_000 });
	assert.equal(b.kind, "budget");
	assert.equal(s.phase(), "idle");
	// A native that charges after it runs overdraws its slice (each replace charges
	// about 8.5M units): the budget counts the charge, so the loop stops after three
	// replaces instead of running a hundred on 10,000-unit slices.
	assert.equal(s.start("s = 'ab' * 2_000_000\nn = 0").kind, "complete");
	const o = await run(s, "for i in range(100):\n    t = s.replace('a', 'xy')\n    n += 1", {
		tools: {},
		fuelSlice: 10_000,
		fuelBudget: 20_000_000,
	});
	assert.equal(o.kind, "budget");
	assert.ok(o.fuel >= 20_000_000 && o.fuel < 40_000_000, `${o.fuel} fuel`);
	// The third replace overdraws the budget; the cell stops at the next safepoint.
	const n = s.start("n");
	assert.ok(n.kind === "complete" && Number(n.completion?.repr) <= 3, JSON.stringify(n));
	assert.equal(s.fuelTotal(), null, "the driver leaves no fuel total behind");
});

test("the driver honors session and cell totals across resumes, even unsliced", async () => {
	const s = rt.session(options);
	s.define(untypedModule("", ["lookup"]));
	const tools = { lookup: () => { s.requestPark(); return 1; } };
	const source = "lookup()\nfor i in range(4_000):\n    pass\ni";
	try {
		for (const slice of [{}, { fuelSlice: 40 }]) {
			let parks = 0;
			s.setFuelTotal(110);
			const result = await run(s, source, {
				...slice, tools, fuelBudget: 500, yieldEvery: async () => {},
				onStop: (p) => {
					assert.deepEqual(p, { kind: "parked", reason: "requested" });
					parks++;
					return { kind: "continue" };
				},
			});
			assert.equal(parks, 1);
			assert.equal(result.kind, "budget");
			assert.equal(s.phase(), "idle");
			assert.equal(s.fuelTotal(), 0);
			assert.deepEqual(await run(s, "should_not_start = True", { ...slice, tools }), { kind: "budget", slices: 0, fuel: 0 });
		}
		s.setFuelTotal(null);
		const b = await run(s, "x = 7 ** 300000", { tools: {}, fuelBudget: 50_000 });
		assert.equal(b.kind, "budget", "unsliced code may not resume a native that wants more than the total");
		assert.equal(s.phase(), "idle");
		assert.equal(s.fuelTotal(), null);
		s.setFuel(12);
		const ownGrant = await run(s, source, { tools, fuelBudget: 500, onStop: (p) =>
			p.kind === "parked" && p.reason === "requested" ? { kind: "continue" } : undefined,
		});
		assert.equal(ownGrant.kind, "stopped", "unsliced mode did not replace the queued per-cell grant");
		s.cancel();
	} finally {
		s.dispose();
	}
});

test("the driver returns a completion at the exact total, but does not dispatch a stop at it", async () => {
	const s = rt.session(options);
	s.define(untypedModule("", ["lookup"]));
	try {
		const source = "x = 9 ** 300"; // The final native charge can exhaust fuel without a subsequent safepoint.
		const whole = await run(s, source, { tools: {}, fuelBudget: 1_000 });
		assert.equal(whole.kind, "complete");
		assert.ok(whole.fuel > 0);
		for (const slice of [{}, { fuelSlice: 10 }]) {
			s.setFuelTotal(whole.fuel);
			const exact = await run(s, source, { ...slice, tools: {}, yieldEvery: async () => {} });
			assert.equal(exact.kind, "complete");
			assert.equal(exact.fuel, whole.fuel);
			assert.equal(s.fuelTotal(), 0);
		}
		const stopped = "for i in range(30):\n    pass\nlookup()";
		s.setFuelTotal(1_000);
		assert.equal(s.start(stopped).kind, "host-call");
		const charge = 1_000 - s.fuelTotal()!;
		s.cancel();
		s.setFuelTotal(null);
		let calls = 0;
		assert.equal((await run(s, stopped, { fuelBudget: charge, tools: { lookup: () => calls++ } })).kind, "budget");
		assert.equal(calls, 0);
	} finally {
		s.dispose();
	}
});

test("the driver validates options, owns one idle session and cleans up after exceptions", async () => {
	const s = rt.session(sessionOptions({ limits: { ...LIMITS, fuel: 2_000 } }));
	try {
		for (const fuelSlice of [0, -1, 2.5, Infinity, NaN, Number.MAX_SAFE_INTEGER + 1]) {
			await assert.rejects(run(s, "pass", { tools: {}, fuelSlice }), /fuelSlice/);
		}
		await assert.rejects(run(s, "pass", { tools: {}, fuelBudget: -1 }), /fuelBudget/);
		await assert.rejects(run(s, "pass", { tools: {}, fuelSlice: 3, yieldEvery: 0 as never }), /yieldEvery/);
		s.setFuelTotal(10_000);
		await assert.rejects(run(s, "def", { tools: {}, fuelSlice: 3 }), { kind: "compile" });
		assert.equal(s.fuelTotal(), 10_000);
		assert.equal(s.start("for i in range(90):\n    pass").kind, "complete", "the failed compile did not leave its slice queued");

		s.requestPark();
		assert.deepEqual(s.start("for i in range(1_000):\n    pass"), { kind: "parked", reason: "requested" });
		await assert.rejects(run(s, "pass", { tools: {} }), /idle/);
		assert.deepEqual(s.pending(), { kind: "parked", reason: "requested" });
		s.cancel();

		await assert.rejects(run(s, "for i in range(90):\n    pass", {
			tools: {}, fuelSlice: 3,
			yieldEvery: async () => {
				await assert.rejects(run(s, "pass", { tools: {} }), /unowned session/);
				assert.throws(() => s.setFuel(null), /owned by run/);
				assert.throws(() => s.dispose(), /owned by run/);
				throw new Error("yield failed");
			},
		}), /yield failed/);
		assert.equal(s.phase(), "idle");
		assert.ok(s.fuelTotal()! < 10_000);
		assert.equal((await run(s, "1", { tools: {} })).kind, "complete");
	} finally {
		s.dispose();
	}
});

test("the driver: a collection step ends a slice too, without fuel charged for it", async () => {
	const src =
		"keep = [[i] for i in range(50_000)]\nt = 0\nfor i in range(100_000):\n    b = [i, (i, str(i)), {'x': [i]}]\n    t += len(b)\nt + len(keep)";
	const sliced = await run(rt.session(), src, { tools: {}, fuelSlice: 10_000, yieldEvery: async () => {} });
	assert.ok(sliced.kind === "complete" && sliced.progress.completion?.repr === "350000");
	// The fuel of the cell run without slices, but more slices than fuel alone ends.
	const whole = rt.session();
	whole.setFuelTotal(2 ** 40);
	assert.equal(whole.start(src).kind, "complete");
	assert.equal(sliced.fuel, 2 ** 40 - (whole.fuelTotal() ?? 0));
	assert.ok(sliced.slices > Math.ceil(sliced.fuel / 10_000), `${sliced.slices} slices, ${sliced.fuel} fuel`);
});

test("K sessions per instance: placement, slot reuse, isolation, and a restore into a shared instance", async () => {
	const krt = await Runtime.create(guest("default"), { sessionsPerInstance: 4 });
	const tools: HostModule = { name: "t", functions: [{ name: "f", params: [{ name: "x" }] }] };
	const ss = Array.from({ length: 6 }, (_, i) => {
		const s = krt.session(options);
		s.define(tools);
		assert.equal(s.start(`import t\nme = ${i}`).kind, "complete");
		return s;
	});
	assert.deepEqual({ ...krt.stats(), memoryBytes: 0 }, { instances: 2, sessions: 6, memoryBytes: 0 });
	assert.equal(ss[0]?.memoryBytes(), ss[3]?.memoryBytes(), "the first four share an instance");
	// Two sessions of one instance stop mid-cell at a host call; a third runs whole
	// cells in between; output goes to each session's own callback.
	const [a, b, c] = ss as [Session, Session, Session];
	const outs = ["", "", ""];
	[a, b, c].forEach((s, i) => s.setOutput((_, t) => (outs[i] += t)));
	let pa = a.start("print('a', me)\nr = t.f(me)\nprint('a got', r)\nr");
	let pb = b.start("print('b', me)\nr = t.f(me * 10)\nr");
	assert.ok(pa.kind === "host-call" && pb.kind === "host-call");
	assert.deepEqual([pa.args, pb.args], [[0], [10]]);
	const pc = c.start("print('c', me)\nme * 100");
	assert.ok(pc.kind === "complete" && pc.completion?.repr === "200");
	// A park request belongs to its session only.
	b.requestPark();
	pa = a.resume({ kind: "value", value: "A" });
	assert.ok(pa.kind === "complete" && pa.completion?.repr === "'A'", JSON.stringify(pa));
	pb = b.resume({ kind: "value", value: "B" });
	if (pb.kind === "parked") pb = b.resume({ kind: "continue" });
	assert.ok(pb.kind === "complete" && pb.completion?.repr === "'B'", JSON.stringify(pb));
	assert.deepEqual(outs, ["a 0\na got A\n", "b 1\n", "c 2\n"]);
	// An instance is let go when its last session is disposed.
	for (const s of [ss[4], ss[5]]) s?.dispose();
	assert.deepEqual({ ...krt.stats(), memoryBytes: 0 }, { instances: 1, sessions: 4, memoryBytes: 0 });
	// A snapshot of a session mid-call restores into the slot it left.
	pb = b.start("t.f('x') + me");
	assert.equal(pb.kind, "host-call");
	const image = b.snapshot();
	b.dispose();
	assert.equal(krt.stats().sessions, 3);
	const r = krt.restore(image, options);
	assert.equal(r.memoryBytes(), a.memoryBytes());
	assert.deepEqual({ ...krt.stats(), memoryBytes: 0 }, { instances: 1, sessions: 4, memoryBytes: 0 });
	const pr = r.resume({ kind: "value", value: 41 });
	assert.ok(pr.kind === "complete" && pr.completion?.repr === "42", JSON.stringify(pr));
	for (const s of [a, c, ss[3], r]) s?.dispose();
	assert.deepEqual(krt.stats(), { instances: 0, sessions: 0, memoryBytes: 0 });
	// The default stays one session per instance.
	const one = [rt.session(), rt.session()];
	assert.equal(rt.stats().instances, rt.stats().sessions);
	for (const s of one) s.dispose();
});

test("K sessions per instance: a trap loses every session of that instance and no other", async () => {
	const krt = await Runtime.create(guest("default"), { sessionsPerInstance: 2 });
	const [a, b, c] = [krt.session(), krt.session(), krt.session()] as [Session, Session, Session];
	assert.equal(krt.stats().instances, 2);
	for (const s of [a, b, c]) assert.equal(s.start("x = 1").kind, "complete");
	const saved = SessionTemplate.capture(a);
	// A host callback that throws unwinds through the guest: a trap.
	a.setOutput(() => {
		throw new MmError("abi", "host bug");
	});
	assert.throws(() => a.start("print('boom')"), (e: unknown) => e instanceof MmError && e.kind === "trap");
	assert.deepEqual([a.isDead, b.isDead, c.isDead], [true, true, false]);
	assert.deepEqual(krt.stats(), { instances: 1, sessions: 1, memoryBytes: c.memoryBytes() });
	assert.throws(() => b.start("x"), (e: unknown) => e instanceof MmError && e.kind === "trap");
	assert.throws(() => b.resetTo(saved), { kind: "trap" });
	assert.throws(() => saved.instantiate(), { kind: "trap" });
	saved.dispose();
	const pc = c.start("x + 1");
	assert.ok(pc.kind === "complete" && pc.completion?.repr === "2");
	// The dead instance takes no new sessions: the next one fills c's instance.
	const d = krt.session();
	assert.equal(d.memoryBytes(), c.memoryBytes());
	assert.equal(d.isDead, false);
	for (const s of [a, b, c, d]) s.dispose();
	assert.deepEqual(krt.stats(), { instances: 0, sessions: 0, memoryBytes: 0 });
});

test("same-instance callback re-entry fails before staging or disposal; a park request still works", () => {
	const krt = Runtime.fromModule(new WebAssembly.Module(guest(main)), { sessionsPerInstance: 3 });
	const a = krt.session(options);
	const b = krt.session(options);
	const template = SessionTemplate.capture(b);
	const image = b.snapshot();
	const invalidIfStaged: SessionOptions = { ...options, get limits(): never { throw new Error("staged busy input"); } };
	a.setOutput(() => {
		for (const enter of [
			() => a.fuel(), () => b.start("bad input"), () => b.dispose(), () => b.restore(image, invalidIfStaged),
			() => template.dispose(), () => template.instantiate(invalidIfStaged),
			() => krt.session(invalidIfStaged), () => krt.restore(image, invalidIfStaged),
		]) assert.throws(enter, { kind: "abi", message: "the instance is already running" });
		a.requestPark();
	});
	try {
		assert.deepEqual(a.start("print('park')\nfor i in range(1_000): pass"), { kind: "parked", reason: "requested" });
		assert.ok(!a.isDead && !b.isDead);
		assert.equal(b.start("42").kind, "complete");
		a.dispose();
		b.dispose();
		const memoryBytes = krt.stats().memoryBytes;
		assert.ok(memoryBytes > 0);
		assert.deepEqual(krt.stats(), { instances: 1, sessions: 0, memoryBytes });
		const separate = krt.session(options);
		assert.equal(krt.stats().instances, 2, "template-only ownership is not a pool slot");
		separate.dispose();
		const clone = template.instantiate();
		assert.equal(clone.start("42").kind, "complete");
		clone.dispose();
	} finally {
		a.dispose();
		b.dispose();
		template.dispose();
	}
	assert.deepEqual(krt.stats(), { instances: 0, sessions: 0, memoryBytes: 0 });
});

test("JS rejects out-of-domain inputs before Wasm and the driver accounts large fuel totals exactly", async () => {
	let now = 25;
	let clockReads = 0;
	const local = Runtime.fromModule(new WebAssembly.Module(guest(main)), { now: () => { clockReads++; return now; } });
	const before = clockReads;
	assert.throws(() => local.session(sessionOptions({ limits: { recursionDepth: 2 ** 32 } })), /32-bit/);
	assert.throws(() => local.session(sessionOptions({ limits: { fuel: -1 } })), /64-bit/);
	assert.equal(clockReads, before, "invalid options did not instantiate a guest");

	const s = local.session(options);
	try {
		const big = BigInt(Number.MAX_SAFE_INTEGER) + 7n;
		s.setFuelTotal(big);
		for (const invalid of [-1, 1.5, NaN, Number.MAX_SAFE_INTEGER + 1, -1n, U64_MAX, U64_MAX + 1n]) {
			assert.throws(() => s.setFuelTotal(invalid), RangeError);
			assert.throws(() => s.setFuel(invalid), RangeError);
		}
		assert.throws(() => s.fuelTotal(), /safe integer/);
		assert.throws(() => s.snapshot(-1), RangeError);
		assert.throws(() => s.setTextCut("invalid" as never), /text cut/);
		assert.throws(() => s.resume({ kind: "batch", items: [[-1, { ok: true, value: null }]] }), /safe call id/);
		assert.throws(() => s.restore(s.snapshot(), sessionOptions({ limits: { memory: -1 } })), RangeError);
		const r = await run(s, "x = 9 ** 300", { tools: {}, fuelSlice: 512 });
		assert.equal(r.kind, "complete");
		assert.ok(r.fuel > 7);
		assert.equal(s.fuelTotal(), Number(big - BigInt(r.fuel)));

		s.setFuelTotal(null);
		const loop = "while True: pass";
		for (const delay of [0, -100]) {
			s.setDeadline(delay);
			for (const invalid of [NaN, Infinity, 1e20]) assert.throws(() => s.setDeadline(invalid), /deadline/);
			assert.deepEqual(s.start(loop), { kind: "parked", reason: "deadline" });
			s.cancel();
		}
		s.setDeadline(0);
		s.setDeadline(null);
		assert.equal(s.start("for i in range(1_000): pass").kind, "complete");
		s.setDeadline(10);
		now = 1e20;
		assert.throws(() => s.setDeadline(1), /clock range/);
		assert.deepEqual(s.start(loop), { kind: "parked", reason: "deadline" });
		assert.ok(!s.isDead);
	} finally {
		s.dispose();
	}
});

test("guest records produce own data fields and tools must be own callables", async () => {
	const s = rt.session(options);
	try {
		const p = s.start("{'__proto__': {'tag': 'mine'}, 'constructor': 42}");
		assert.ok(p.kind === "complete" && p.completion?.value instanceof Map);
		const object = toJs(p.completion.value) as Record<string, unknown>;
		assert.equal(Object.getPrototypeOf(object), Object.prototype);
		assert.deepEqual(Object.getOwnPropertyDescriptor(object, "__proto__"), {
			value: { tag: "mine" }, enumerable: true, writable: true, configurable: true,
		});
		assert.equal(object.constructor, 42);
		s.define(untypedModule("", ["lookup"]));
		let calls = 0;
		const lookup = () => ++calls;
		for (const tools of [Object.create({ lookup }), { lookup: true }, { lookup: Object.create({ fn: lookup }) }]) {
			const result = await run(s, "lookup()", { tools });
			assert.ok(result.kind === "error" && result.progress.error.typeName === "NameError");
		}
		assert.equal(calls, 0);
		// An inherited `async: true` on a descriptor prototype is ignored: own properties only.
		const inheritedAsync = Object.assign(Object.create({ async: true }), { fn: lookup });
		const syncRes = await run(s, "lookup()", { tools: { lookup: inheritedAsync } });
		assert.ok(syncRes.kind === "complete" && syncRes.progress.completion?.repr === "1", JSON.stringify(syncRes));
		assert.equal(calls, 1);
		assert.equal((await run(s, "lookup()", { tools: { lookup } })).kind, "complete");
		assert.equal(calls, 2);
	} finally {
		s.dispose();
	}
});

test("existing cancel, setter and getter failures are ABI errors, and oversized transfers never stage", () => {
	const s = rt.session(options);
	const id = s.sid;
	try {
		assert.throws(() => new Writer(2 ** 32), /length does not fit a u32/);
		const image = s.snapshot();
		const tooWide = new class extends Uint8Array { override get length(): number { return 2 ** 32; } }(1);
		assert.throws(() => s.restore(tooWide, options), /length does not fit a u32/);
		assert.equal(s.phase(), "idle", "the invalid transfer did not dispose the old session");
		s.sid = -1; // Inject the guest's existing bad-request status without dropping a live handle.
		for (const call of [
			() => s.cancel(), () => s.setupDone(), () => s.setFuel(10), () => s.setFuelTotal(null),
			() => s.setDeadline(null), () => s.setTextCut("head"), () => s.setLocalTimezone(null),
			() => s.setIntBitsText(false), () => s.setGcStress(false), () => s.setGcYield(true),
			// The getters too: their status comes before the output is read as a result.
			() => s.callLog(), () => s.environment(), () => s.stubs(), () => s.hostModules(),
		]) assert.throws(call, { kind: "abi", message: "no such session" });
		s.sid = id;
		assert.equal(s.cancel(), false);
		const restored = s.restore(image, options);
		assert.equal(restored.phase(), "idle");
		restored.dispose();
	} finally {
		s.sid = id;
		s.dispose();
	}
});

test("past 2 GiB of linear memory, pointers stay unsigned: each session's bytes, entropy and output stay its own", async () => {
	// Pointers at or above 2^31 arrive from wasm as negative numbers; read as such they
	// passed the bounds checks and indexed from the end of memory, or threw a raw
	// RangeError (review J1). Three sessions in one instance hold about 780 MB each.
	// Then the entropy, output and input buffers below are big enough to be allocated
	// fresh, at the top of linear memory, above 2 GiB.
	const krt = await Runtime.create(guest(main), { sessionsPerInstance: 4 });
	const big = sessionOptions({ limits: { memory: 1 << 30, recursionDepth: 200, fuel: null } });
	const N = 60_000_000;
	const ss = [1, 2, 3].map((k) => {
		const s = krt.session(big);
		const p = s.start(`import os\nk = ${k}\nhold = [bytes([k]) * ${N} for _ in range(13)]\n`);
		assert.equal(p.kind, "complete", JSON.stringify(p));
		return s;
	});
	assert.ok(ss[0]?.memoryBytes() === ss[2]?.memoryBytes());
	assert.ok((ss[0]?.memoryBytes() ?? 0) > 2 ** 31, `${ss[0]?.memoryBytes()} bytes of linear memory`);
	const wide = "é".repeat(300_000);
	for (const [i, s] of ss.entries()) {
		let out = "";
		s.setOutput((_, t) => {
			out += t;
		});
		// A long cell, so that the input buffer grows into new memory too.
		const p = s.start(`# ${"x".repeat(64 << 10)}\nr = os.urandom(1_000_000)\nprint('session', k, 'é' * 300_000)\nr.count(0) < 10_000`);
		assert.ok(p.kind === "complete", JSON.stringify(p).slice(0, 400));
		assert.equal(p.completion?.repr, "True", `session ${i + 1}: its entropy is not zeros`);
		assert.ok(out === `session ${i + 1} ${wide}\n`, `session ${i + 1}: output ${JSON.stringify(out.slice(0, 40))}`);
		assert.equal(s.isDead, false);
	}
	// No session's held bytes were written by another's entropy or input.
	for (const [i, s] of ss.entries()) {
		const p = s.start(`ref = bytes([k]) * ${N}\nall(h == ref for h in hold)`);
		assert.ok(p.kind === "complete" && p.completion?.repr === "True", `session ${i + 1}: ${JSON.stringify(p).slice(0, 200)}`);
	}
	for (const s of ss) s.dispose();
	assert.deepEqual(krt.stats(), { instances: 0, sessions: 0, memoryBytes: 0 });
});

test("the driver: sync-by-default async tools suspend across nested frames and keep runExclusive", async () => {
	const s = rt.session(options);
	s.define(untypedModule("", ["get_item"]));
	let checkedExclusive = false;
	try {
		const res = await run(
			s,
			`def gen(n):
    for i in range(n):
        yield get_item(i)

def total():
    acc = 0
    for x in gen(3):
        acc += x
    try:
        get_item(-1)
    except ValueError as e:
        return (acc, str(e))

total()
`,
			{
				tools: {
					get_item: async (c) => {
						const i = c.args[0] as number;
						await new Promise<void>((r) => setTimeout(r, 1));
						if (!checkedExclusive) {
							checkedExclusive = true;
							assert.throws(() => s.start("1"), /owned by run/);
							await assert.rejects(run(s, "1", { tools: {} }), /unowned session/);
						}
						if (i < 0) throw { kind: "ValueError", message: "neg" };
						return (i + 1) * 10;
					},
				},
			},
		);
		assert.ok(res.kind === "complete" && res.progress.completion?.repr === "(60, 'neg')", JSON.stringify(res));
		assert.ok(checkedExclusive);
	} finally {
		s.dispose();
	}
});

test("park_poll interrupts long native regex and bytes/str steps from another thread without trapping", async () => {
	const signal = new Int32Array(new SharedArrayBuffer(4));
	const prt = await Runtime.create(guest(main), { parkSignal: signal });
	// 1. Mid-regex interrupt.
	const s = prt.session(options);
	try {
		assert.equal(s.start("import re").kind, "complete");
		const worker = new Worker(
			"const { workerData } = require('node:worker_threads'); setTimeout(() => Atomics.store(workerData, 0, 1), 15);",
			{ eval: true, workerData: signal },
		);
		const t = performance.now();
		const p = s.start("re.search(r'(a+)+b', 'a' * 26)", "re.py");
		const ms = performance.now() - t;
		await worker.terminate();
		assert.deepEqual(p, { kind: "parked", reason: "requested" });
		assert.equal(s.isDead, false);
		assert.equal(Atomics.load(signal, 0), 0);
		assert.ok(ms < 2000, `${ms} ms`);
		assert.equal(s.cancel(), true);
		const ok = s.start("1 + 1");
		assert.ok(ok.kind === "complete" && ok.completion?.repr === "2");
	} finally {
		s.dispose();
	}
	// 2. Mid-native bytes copy + str.replace interrupt, snapshot, restore and resume to exact result.
	const s2 = prt.session();
	try {
		assert.equal(s2.start("a = bytearray(32_000_000)\ntext = 'ab' * 1_500_000").kind, "complete");
		const worker = new Worker(
			"const { workerData } = require('node:worker_threads'); setTimeout(() => Atomics.store(workerData, 0, 1), 15);",
			{ eval: true, workerData: signal },
		);
		let p = s2.start("for _ in range(4):\n    b = bytes(a)\n    c = text.replace('a', 'xyz')\n(len(b), len(c))", "native.py");
		await worker.terminate();
		assert.deepEqual(p, { kind: "parked", reason: "requested" });
		assert.equal(s2.isDead, false);
		assert.equal(Atomics.load(signal, 0), 0);
		const img = s2.snapshot();
		const r = prt.restore(img);
		try {
			p = r.resume({ kind: "continue" });
			assert.ok(p.kind === "complete" && p.completion?.repr === "(32000000, 6000000)", JSON.stringify(p));
		} finally {
			r.dispose();
		}
	} finally {
		s2.dispose();
	}
});

test("the driver: host-driven asyncio.sleep runs real concurrent timers and enforces maxSeconds", async () => {
	const s = rt.session(options);
	s.define(untypedModule("", [SLEEP_TOOL]));
	let out = "";
	s.setOutput((_, t) => {
		out += t;
	});
	try {
		await assert.rejects(
			run(s, "pass", { tools: {}, sleep: { maxSeconds: -1 } }),
			/maxSeconds/,
		);
		const t0 = performance.now();
		const r = await run(
			s,
			`import asyncio
log = []
async def bg():
    log.append('bg')
    await asyncio.sleep(0.4)

async def main():
    t = asyncio.create_task(bg())
    await asyncio.sleep(0)
    t.cancel()
    try:
        await t
    except asyncio.CancelledError:
        log.append('cancelled')
    # Integral float delay (1) refused by maxSeconds
    try:
        await asyncio.sleep(1)
    except ValueError as e:
        log.append('max:' + str(e))
    # Concurrent real timers with non-host-convertible result objects
    a, b = await asyncio.gather(
        asyncio.sleep(0.03, {1, 2}),
        asyncio.sleep(0.03, 'ok'),
    )
    print(sorted(a), b, log)

asyncio.run(main())
`,
			{ tools: {}, sleep: { maxSeconds: 0.5 } },
		);
		const elapsed = performance.now() - t0;
		assert.equal(r.kind, "complete", JSON.stringify(r));
		assert.ok(elapsed >= 20, `expected real timer delay, took ${elapsed}ms`);
		assert.equal(out, "[1, 2] ok ['bg', 'cancelled', 'max:sleep delay 1s exceeds limit 0.5s']\n");
	} finally {
		s.dispose();
	}
});

test("the driver: yieldTimeMs cooperatively yields during compute and async tool waits", async () => {
	const s = rt.session(options);
	s.define(untypedModule("", ["slow"]));
	try {
		for (const bad of [0, -5, NaN, Infinity]) {
			await assert.rejects(run(s, "pass", { tools: {}, yieldTimeMs: bad }), /yieldTimeMs/);
		}
		await assert.rejects(run(s, "pass", { tools: {}, yieldTimeMs: 10, onYield: 1 as never }), /onYield/);

		// 1. Compute phase: yields repeatedly with "continue", then pauses on "stop".
		const computeYields: YieldInfo[] = [];
		const r1 = await run(s, "n = 0\nwhile True:\n    n += 1\n", {
			tools: {},
			yieldTimeMs: 15,
			onYield: async (info) => {
				computeYields.push(info);
				return computeYields.length >= 2 ? "stop" : "continue";
			},
		});
		assert.equal(r1.kind, "stopped", JSON.stringify(r1));
		assert.deepEqual(r1.progress, { kind: "parked", reason: "deadline" });
		assert.equal(computeYields.length, 2);
		assert.ok(computeYields.every((y) => y.phase === "compute"));
		assert.equal(s.cancel(), true);

		// 2. Waiting phase: yields while an async tool promise is pending, then finishes.
		const waitYields: YieldInfo[] = [];
		const r2 = await run(s, "import asyncio\nawait slow()", {
			tools: {
				slow: {
					async: true,
					fn: async () => {
						await new Promise<void>((res) => setTimeout(res, 60));
						return 99;
					},
				},
			},
			yieldTimeMs: 15,
			onYield: (info) => {
				waitYields.push(info);
				return "continue";
			},
		});
		assert.ok(r2.kind === "complete" && r2.progress.completion?.repr === "99", JSON.stringify(r2));
		assert.ok(waitYields.length >= 1 && waitYields.some((y) => y.phase === "waiting"), JSON.stringify(waitYields));
	} finally {
		s.dispose();
	}
});

test("ABI v6: guest exports only the 4 required exports (memory, mm_abi_version, mm_input, mm_call)", () => {
	const mod = new WebAssembly.Module(guest(main));
	const mmExports = WebAssembly.Module.exports(mod)
		.map((e) => e.name)
		.filter((n) => n.startsWith("mm_") || n === "memory")
		.sort();
	assert.deepEqual(mmExports, ["memory", "mm_abi_version", "mm_call", "mm_input"]);
});

test("ABI v6: directViews large outbound str/bytes + automatic OP_RESERVE_* inbound + snapshot materialization", () => {
	const viewOpts = sessionOptions({
		limits: { memory: 64 << 20, recursionDepth: 200, fuel: null },
		directViews: true,
	});
	const plainOpts = sessionOptions({
		limits: { memory: 64 << 20, recursionDepth: 200, fuel: null },
		directViews: false,
	});
	const s = rt.session(viewOpts);
	try {
		s.define(untypedModule("", ["echo"]));
		const p = s.start(`
big_ascii = 'A' * (1024 * 1024)
big_uni = 'café🚀' * 12000
big_bytes = bytes(range(256)) * 4096
res = echo(big_ascii, big_uni, payload=big_bytes)
(res[0], res[1], len(res[0]), len(res[1]))
`);
		const expectedAscii = "A".repeat(1024 * 1024);
		const expectedUni = "café🚀".repeat(12000);
		const expectedBytes = new Uint8Array(256 * 4096);
		for (let i = 0; i < expectedBytes.length; i++) expectedBytes[i] = i & 0xff;

		const checkCall = (prog: typeof p) => {
			assert.equal(prog.kind, "host-call");
			assert.equal(prog.name, "echo");
			assert.equal(prog.args[0], expectedAscii);
			assert.equal(prog.args[1], expectedUni);
			assert.deepEqual(prog.kwargs.get("payload"), expectedBytes);
		};
		checkCall(p);
		checkCall(s.pending()!);

		// Snapshot mid-HostCall with directViews on must materialize self-contained bytes.
		const img = s.snapshot();
		for (const opts of [plainOpts, viewOpts]) {
			const r = rt.restore(img, opts);
			try {
				checkCall(r.pending()!);
				const retStr = "日本語-".repeat(200_000);
				const retBytes = new Uint8Array(1024 * 1024);
				for (let i = 0; i < retBytes.length; i++) retBytes[i] = (255 - i) & 0xff;
				const done = r.resume({ kind: "value", value: [retStr, retBytes] });
				assert.equal(done.kind, "complete");
				assert.ok(done.completion?.value instanceof Tuple);
				const items = done.completion.value.items;
				assert.equal(items[0], retStr);
				assert.deepEqual(items[1], retBytes);
				assert.equal(items[2], 800_000);
				assert.equal(items[3], 1024 * 1024);
			} finally {
				r.dispose();
			}
		}
	} finally {
		s.dispose();
	}

	// Oversized string resume past session memory limit falls back cleanly so Python catches MemoryError.
	const tight = rt.session(sessionOptions({ limits: { memory: 4 << 20, recursionDepth: 200, fuel: null } }));
	try {
		tight.define(untypedModule("", ["huge"]));
		const p = tight.start("try:\n    huge()\n    res = 'missed'\nexcept MemoryError:\n    res = 'caught'\nres");
		assert.equal(p.kind, "host-call");
		const done = tight.resume({ kind: "value", value: "x".repeat(6 << 20) });
		assert.ok(done.kind === "complete" && done.completion?.repr === "'caught'", JSON.stringify(done));
	} finally {
		tight.dispose();
	}
});

test("ABI v6: fallible mm_input OOM returns MmError('oom') without trapping the instance", () => {
	const s = rt.session(options);
	try {
		const before = s.start("1 + 2");
		assert.ok(before.kind === "complete" && before.completion?.repr === "3");
		assert.throws(
			() => s.allocInput(0xffff_fff0),
			(e: unknown) => e instanceof MmError && e.kind === "oom" && e.message.includes("MemoryError"),
		);
		assert.equal(s.isDead, false);
		const after = s.start("40 + 2");
		assert.ok(after.kind === "complete" && after.completion?.repr === "42");
	} finally {
		s.dispose();
	}
});

test("ABI v6: build-independent idle logical snapshots (exportState / importState)", () => {
	const s1 = rt.session(options);
	const s2 = rt.session(options);
	try {
		s1.define(untypedModule("", ["pause"]));
		const init = s1.start(`
try:
    from datetime import datetime, timedelta, timezone
    has_dt = True
    ts = datetime(2026, 12, 6, 8, 30, 0, tzinfo=timezone.utc)
    tz_ist = timezone(timedelta(hours=5, minutes=30), 'IST')
    del datetime, timedelta, timezone
except ModuleNotFoundError:
    has_dt = False

try:
    from decimal import Decimal
    has_dec = True
    price = Decimal('12345.67890')
    del Decimal
except ModuleNotFoundError:
    has_dec = False

def unexportable():
    return 1

n = 10 ** 100
z = -0.0
cyc = []
cyc.append(cyc)
shared = {'k': [1, 2]}
alias = shared
`);
		assert.equal(init.kind, "complete", JSON.stringify(init));

		// Strict rejects the function.
		assert.throws(
			() => s1.exportState({ policy: "strict" }),
			(e: unknown) =>
				e instanceof MmError &&
				e.kind === "state" &&
				typeof e.detail === "object" &&
				e.detail !== null &&
				"kind" in e.detail &&
				e.detail.kind === "unsupported" &&
				e.detail.name === "unexportable",
		);

		// Skip exports clean MMSTATE\0\x01 bytes and reports `unexportable`.
		const exp = s1.exportState({ policy: "skip" });
		assert.deepEqual([...exp.bytes.subarray(0, 9)], [...new TextEncoder().encode("MMSTATE\0\x01")]);
		assert.equal(exp.skipped.length, 1);
		assert.equal(exp.skipped[0]?.[0], "unexportable");

		// Busy while stopped at HostCall.
		assert.equal(s1.start("pause()").kind, "host-call");
		assert.throws(
			() => s1.exportState(),
			(e: unknown) =>
				e instanceof MmError &&
				e.kind === "state" &&
				typeof e.detail === "object" &&
				e.detail !== null &&
				"kind" in e.detail &&
				e.detail.kind === "busy",
		);
		assert.equal(s1.cancel(), true);

		// Import into an independent session & instance.
		s2.importState(exp.bytes);
		const check = s2.start(`
import math

assert n == 10 ** 100
assert math.copysign(1.0, z) == -1.0
assert cyc[0] is cyc
assert shared is alias and shared == {'k': [1, 2]}
if has_dt:
    from datetime import datetime, timedelta, timezone
    assert ts == datetime(2026, 12, 6, 8, 30, 0, tzinfo=timezone.utc)
    assert ts.tzinfo is timezone.utc
    assert tz_ist == timezone(timedelta(hours=5, minutes=30), 'IST')
if has_dec:
    assert str(price) == '12345.67890'
assert 'unexportable' not in globals()
'ALL_OK'
`);
		assert.ok(check.kind === "complete" && check.completion?.repr === "'ALL_OK'", JSON.stringify(check));

		// Corrupt bytes rejected cleanly.
		assert.throws(
			() => s2.importState(new Uint8Array([1, 2, 3])),
			(e: unknown) =>
				e instanceof MmError &&
				e.kind === "state" &&
				typeof e.detail === "object" &&
				e.detail !== null &&
				"kind" in e.detail &&
				e.detail.kind === "corrupt",
		);
	} finally {
		s1.dispose();
		s2.dispose();
	}
});

test("ABI v6: directViews refreshes pointers after lenient re.Match grow_bump and resume guards re-entrant dispose", () => {
	const s = rt.session(
		sessionOptions({
			limits: { memory: 64 << 20, recursionDepth: 200, fuel: null },
			hostArgs: { maxBytes: 16 << 20, maxDepth: 1000, lenient: true },
			directViews: true,
		}),
	);
	try {
		s.define(untypedModule("", ["sink"]));
		const p = s.start(`
import re
s_view = 'abcdefgh' * 1024
b_view = bytes(range(256)) * 32
subj = 'Z' * (80 * 1024)
matches = [re.match(r'.*', subj) for _ in range(8)]
sink(s_view, b_view, matches)
`);
		const expectedStr = "abcdefgh".repeat(1024);
		const expectedBytes = new Uint8Array(256 * 32);
		for (let i = 0; i < expectedBytes.length; i++) expectedBytes[i] = i & 0xff;
		assert.equal(p.kind, "host-call");
		assert.equal(p.args[0], expectedStr);
		assert.deepEqual(p.args[1], expectedBytes);

		// Re-entrant `s.dispose()` inside a hostile JS getter during `resume` after
		// reserving a large string must be rejected, release reserved handles, and
		// leave the session alive and usable.
		const hostile: Record<string, unknown> = {
			big: "x".repeat(8192),
			get trap() {
				s.dispose();
				return 1;
			},
		};
		assert.throws(
			() => s.resume({ kind: "value", value: hostile as never }),
			{ kind: "abi", message: "the instance is already running" },
		);
		assert.equal(s.isDead, false);
		assert.equal(s.phase(), "host-call");
		const done = s.resume({ kind: "value", value: 42 });
		assert.ok(done.kind === "complete" && done.completion?.repr === "42", JSON.stringify(done));
	} finally {
		s.dispose();
	}
});

test("drive dispatches a restored host call with its stable function id", async () => {
	const s = rt.session(options);
	const [ref] = s.define(untypedModule("", ["lookup"]));
	await assert.rejects(drive(s), /stopped session/);
	assert.equal((await run(s, "1 + 1")).kind, "complete");
	const p = s.start("lookup(21)");
	assert.equal(p.kind, "host-call");
	const restored = rt.restore(s.snapshot(64n << 20n), options);
	s.dispose();
	try {
		const result = await drive(restored, {
			tools: {
				lookup: async (c) => {
					assert.equal(c.function, ref!.id);
					assert.equal(c.call, p.call);
					await assert.rejects(drive(restored), /unowned session/);
					return Number(c.args[0]) * 2;
				},
			},
		});
		assert.equal(result.kind, "complete");
		assert.equal(result.progress.completion?.repr, "42");
	} finally {
		restored.dispose();
	}
});

test("drive leaves external futures stopped until onStop answers them", async () => {
	const s = rt.session(options);
	s.define(untypedModule("", ["lookup"]));
	assert.equal(s.start("await lookup()").kind, "host-call");
	const waiting = s.resume({ kind: "future" });
	assert.equal(waiting.kind, "waiting");
	const restored = rt.restore(s.snapshot(null), options);
	s.dispose();
	try {
		assert.equal((await drive(restored)).kind, "stopped");
		assert.deepEqual(restored.pending(), waiting);
		const result = await drive(restored, {
			onStop: () => ({ kind: "batch", items: [[waiting.calls[0]!, { ok: true, value: 7 }]] }),
		});
		assert.equal(result.kind, "complete");
		assert.equal(result.progress.completion?.repr, "7");
	} finally {
		restored.dispose();
	}
});

for (const [name, grant, reason, refill] of [
	["unmetered drive leaves consumed fuel spent at a fuel park", 100n, "fuel", false],
	["unmetered drive leaves consumed fuel spent at a requested park", 10_000n, "requested", false],
	["unsliced drive meters a refill after spending the initial grant", 100n, "requested", true],
] as const) {
	test(name, async (t) => {
		const s = rt.session(options);
		try {
			s.define(untypedModule("", ["begin", "tick"]));
			const source = "begin()\nfor i in range(1000): pass\ntick()\nfor i in range(1000): pass";
			assert.equal(s.start(source).kind, "host-call");
			s.setFuel(grant);
			const sets = t.mock.method(s, "setFuel");
			const result = await drive(s, {
				tools: { begin: () => null, tick: () => { s.requestPark(); return null; } },
				onStop: (p) => refill && p.kind === "parked" && p.reason === "fuel" ? { kind: "continue" } : undefined,
			});
			assert.equal(result.kind, "stopped");
			assert.deepEqual(result.progress, { kind: "parked", reason });
			const left = s.fuel(true)!;
			if (reason === "fuel" || refill) assert.equal(left, 0n);
			else assert.ok(left > 0n && left < grant);
			if (refill) assert.ok(result.fuel > 0);
			else assert.equal(sets.mock.callCount(), 0);
			assert.equal(s.fuelTotal(), null);
		} finally {
			s.dispose();
		}
	});
}

test("drive preserves an unlimited grant when stopped before resuming", async () => {
	const s = rt.session(options);
	try {
		s.requestPark();
		assert.equal(s.start("for i in range(1000): pass").kind, "parked");
		assert.equal(s.fuel(), null);
		const result = await drive(s, { fuelBudget: 100 });
		assert.equal(result.kind, "stopped");
		assert.equal(s.fuel(), null);
		assert.equal(result.slices, 0);
	} finally {
		s.dispose();
	}
});

test("unsliced drive refills a fuel park from the remaining budget", async () => {
	const s = rt.session(options);
	try {
		s.setFuel(1);
		assert.deepEqual(s.start("for i in range(10): pass\ni"), { kind: "parked", reason: "fuel" });
		let stops = 0;
		const result = await drive(s, {
			fuelBudget: 10_000,
			onStop: () => {
				assert.equal(++stops, 1, "resumed without fuel");
				return { kind: "continue" };
			},
		});
		assert.equal(result.kind, "complete");
		assert.equal(result.progress.completion?.repr, "9");
		assert.equal(result.slices, 1);
		assert.ok(result.fuel > 0 && result.fuel <= 10_000);
	} finally {
		s.dispose();
	}
});

test("drive handles requested and fuel parks, accounting only the new slices", async () => {
	const s = rt.session(options);
	try {
		const source = "for i in range(1000): pass\ni";
		s.requestPark();
		assert.equal((await run(s, source)).kind, "stopped");
		assert.equal((await drive(s)).kind, "stopped");
		const result = await drive(s, {
			fuelSlice: 100, yieldEvery: async () => {}, onStop: () => ({ kind: "continue" }),
		});
		assert.equal(result.kind, "complete");
		assert.equal(result.progress.completion?.repr, "999");
		assert.ok(result.slices > 1 && result.fuel > 100);
		s.requestPark();
		assert.equal(s.start(source).kind, "parked");
		const unsliced = await drive(s, { fuelBudget: 100, onStop: () => ({ kind: "continue" }) });
		assert.equal(unsliced.kind, "budget");
		assert.equal(unsliced.fuel, 100);
		s.setFuel(10);
		assert.deepEqual(s.start(source), { kind: "parked", reason: "fuel" });
		const limited = await drive(s, { fuelSlice: 100, fuelBudget: 150, yieldEvery: async () => {} });
		assert.equal(limited.kind, "budget");
		assert.equal(s.phase(), "idle");
	} finally {
		s.dispose();
	}
});

test("driver yield windows use the runtime clock across tools and waits", async () => {
	let now = 500;
	const local = Runtime.fromModule(new WebAssembly.Module(guest(main)), { now: () => now });
	const s = local.session(options);
	s.define(untypedModule("", ["tick"]));
	try {
		const yields: YieldInfo[] = [];
		const result = await run(s, "tick()\nfor i in range(10000): pass", {
			tools: { tick: () => { now += 20000; } }, yieldTimeMs: 10000,
			onYield: (info) => { yields.push(info); return "stop"; },
		});
		assert.equal(result.kind, "stopped");
		assert.equal(yields[0]?.phase, "compute");
		assert.equal(yields[0]?.elapsedMs, 20000);
		s.cancel();
		assert.equal(s.start("await tick()").kind, "host-call");
		const wait = await drive(s, {
			tools: { tick: { async: true, fn: () => new Promise(() => {}) } }, yieldTimeMs: 2,
			onYield: (info) => { yields.push(info); return "stop"; },
		});
		assert.equal(wait.kind, "stopped");
		assert.equal(yields[1]?.phase, "waiting");
		assert.equal(yields[1]?.elapsedMs, 0);
	} finally {
		s.dispose();
	}
});

test("Symbol.dispose releases sessions and templates idempotently", () => {
	const s = rt.session(options);
	const template = SessionTemplate.capture(s);
	s[Symbol.dispose]();
	s.dispose();
	assert.throws(() => s.phase(), /disposed/);
	template[Symbol.dispose]();
	template.dispose();
	assert.throws(() => template.instantiate(), /disposed/);
});

for (const batch of [false, true]) {
	test(`rejected ${batch ? "batched" : "direct"} resume releases automatic reservations before retry`, (t) => {
		const s = rt.session(options);
		try {
			s.define(untypedModule("", ["fetch"]));
			const p = s.start("len(await fetch())");
			assert.equal(p.kind, "host-call");
			assert.equal(s.resume({ kind: "future" }).kind, "waiting");
			const ops = t.mock.method(s.inst, "opU32");
			const value = "x".repeat(4096);
			const error: HostError = { kind: "ValueError", message: "failed", data: new Uint8Array(4096) };
			assert.throws(() => s.resume(batch
				? { kind: "batch", items: [[p.call + 1, { ok: false, error }]] }
				: { kind: "value", value }), { kind: "resume" });
			assert.deepEqual(ops.mock.calls.map((c) => c.arguments[0]), [op.RESUME, op.RELEASE_RESERVED]);
			const end = s.resume({ kind: "batch", items: [[p.call, { ok: true, value }]] });
			assert.equal(end.kind, "complete");
			assert.equal(end.completion?.repr, "4096");
		} finally {
			s.dispose();
		}
	});
}

test("ABI v6 reserves large error data for direct and batched resumes", (t) => {
	const s = rt.session(options);
	s.define(untypedModule("", ["fail"]));
	const ops = t.mock.method(s.inst, "opU64WhileBusy");
	try {
		for (const batch of [false, true]) {
			const p = s.start(`try:\n    ${batch ? "await " : ""}fail()\nexcept ValueError as e:\n    result = (len(e.data[0]), len(e.data[1]))\nresult`);
			assert.equal(p.kind, "host-call");
			if (batch) assert.equal(s.resume({ kind: "future" }).kind, "waiting");
			const error: HostError = {
				kind: "ValueError", message: "failed",
				data: ["é".repeat(2048), new Uint8Array(4096), "x".repeat(4095)],
			};
			ops.mock.resetCalls();
			const end = s.resume(batch ? { kind: "batch", items: [[p.call, { ok: false, error }]] } : { kind: "error", error });
			assert.equal(end.kind, "complete");
			assert.equal(end.completion?.repr, "(2048, 4096)");
			assert.deepEqual(ops.mock.calls.map((c) => c.arguments[0]), [op.RESERVE_STR, op.RESERVE_BYTES]);
		}
	} finally {
		s.dispose();
	}
});

test("workerd supports both async and synchronous runtime creation", async () => {
	// Workers supply the static wasm import as a compiled module.
	const hooks = registerHooks({
		resolve(specifier, context, next) {
			if (!specifier.endsWith("/mm_wasm_guest_codemode_bundle.wasm")) return next(specifier, context);
			const path = JSON.stringify(join(dir, `${main}.wasm`));
			const code = `import { readFileSync } from 'node:fs'; export default new WebAssembly.Module(readFileSync(${path}));`;
			return { shortCircuit: true, url: `data:text/javascript,${encodeURIComponent(code)}` };
		},
	});
	try {
		const workers = await import("../src/workerd.ts");
		const creating: Promise<Runtime> = workers.createRuntime();
		assert.ok(creating instanceof Promise);
		assert.ok((await creating) instanceof Runtime);
		assert.ok(workers.createRuntimeSync() instanceof Runtime);
		assert.equal(workers.drive, drive);
	} finally {
		hooks.deregister();
	}
});
