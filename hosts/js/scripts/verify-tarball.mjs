import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const pkgRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(pkgRoot, "../..");
const tarballArg = process.argv[2];
if (!tarballArg) {
	console.error("usage: node scripts/verify-tarball.mjs <path-to-tarball.tgz>");
	process.exit(2);
}
const tarball = resolve(tarballArg);

const EXPECTED_ENTRIES = [
	"package/LICENSE",
	"package/README.md",
	"package/THIRD_PARTY.md",
	"package/dist/abi.d.ts",
	"package/dist/abi.js",
	"package/dist/browser.d.ts",
	"package/dist/browser.js",
	"package/dist/core.d.ts",
	"package/dist/core.js",
	"package/dist/driver.d.ts",
	"package/dist/driver.js",
	"package/dist/host.d.ts",
	"package/dist/host.js",
	"package/dist/index.d.ts",
	"package/dist/index.js",
	"package/dist/workerd.d.ts",
	"package/dist/workerd.js",
	"package/guests/mm_wasm_guest_codemode_bundle.wasm",
	"package/package.json",
];

// 1. Inspect raw tar listing: no symlinks, no extra/missing entries.
const verbose = execFileSync("tar", ["-tvzf", tarball], { encoding: "utf8" }).trim().split("\n");
for (const line of verbose) {
	assert.ok(line.startsWith("-"), `tarball entry is not a regular file: ${line}`);
}
const entries = execFileSync("tar", ["-tzf", tarball], { encoding: "utf8" })
	.trim()
	.split("\n")
	.sort();
assert.deepEqual(entries, EXPECTED_ENTRIES, "tarball entries do not match expected allowlist");

// 2. Extract into an isolated consumer directory and run Node + TS smoke tests.
const scratch = mkdtempSync(join(tmpdir(), "mm-npm-verify-"));
try {
	const consumerDir = join(scratch, "consumer");
	const installedDir = join(consumerDir, "node_modules/@micro-monty/wasm");
	mkdirSync(installedDir, { recursive: true });
	execFileSync("tar", ["-xzf", tarball, "--strip-components=1", "-C", installedDir]);

	for (const name of ["LICENSE", "THIRD_PARTY.md"]) {
		const upstream = join(repoRoot, name);
		if (existsSync(upstream)) {
			assert.ok(
				readFileSync(join(installedDir, name)).equals(readFileSync(upstream)),
				`packed ${name} differs from repo root`,
			);
		}
	}

	for (const rel of ["dist/abi.js", "dist/host.js", "dist/driver.js", "dist/core.js", "dist/workerd.js", "dist/browser.js"]) {
		const src = readFileSync(join(installedDir, rel), "utf8");
		assert.ok(!/["']node:[a-z]/.test(src), `${rel} must not reference node:* builtins`);
	}

	writeFileSync(
		join(consumerDir, "package.json"),
		JSON.stringify({ name: "mm-smoke", private: true, type: "module" }, null, 2) + "\n",
	);

	const browserUrl = pathToFileURL(join(installedDir, "dist/browser.js")).href;
	writeFileSync(
		join(consumerDir, "smoke.mjs"),
		`import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createRuntime, run, sessionOptions, toJs } from "@micro-monty/wasm";
import { Runtime as CoreRuntime } from "@micro-monty/wasm/core";

// Default Node entrypoint
const opts = sessionOptions({ limits: { memory: 16 << 20 }, lastExprValue: true });
const rt = await createRuntime();
const s = rt.session(opts);
s.define({ name: "", functions: [{ name: "add", params: [{ name: "a" }, { name: "b" }] }] });
s.setupDone();
const r = await run(s, "import json\\njson.dumps({'sum': add(20, 22)})", {
	tools: { add: async (c) => Number(c.args[0]) + Number(c.args[1]) },
});
assert.equal(r.kind, "complete");
assert.equal(toJs(r.progress.completion?.value), '{"sum": 42}');
const snap = s.snapshot();
s.dispose();
const restored = rt.restore(snap, opts);
const r2 = await run(restored, "add(1, 2)", {
	tools: { add: (c) => Number(c.args[0]) + Number(c.args[1]) },
});
assert.equal(r2.kind, "complete");
assert.equal(toJs(r2.progress.completion?.value), 3);
restored.dispose();

// ./core + ./guest.wasm exports
const guestUrl = new URL(import.meta.resolve("@micro-monty/wasm/guest.wasm"));
const wasmBytes = await readFile(guestUrl);
const coreRt = await CoreRuntime.create(wasmBytes);
assert.deepEqual(coreRt.currentBuild(), rt.currentBuild());

// Browser entrypoint via mocked fetch (both application/wasm and octet-stream fallback)
const browserMod = await import(${JSON.stringify(browserUrl)});
const origFetch = globalThis.fetch;
try {
	for (const contentType of ["application/wasm", "application/octet-stream"]) {
		globalThis.fetch = async () => new Response(wasmBytes, { status: 200, headers: { "content-type": contentType } });
		const brt = await browserMod.createRuntime();
		assert.deepEqual(brt.currentBuild(), rt.currentBuild());
		const bs = brt.session(sessionOptions({ limits: { memory: 16 << 20 } }));
		const br = bs.start("21 * 2");
		assert.equal(br.kind, "complete");
		assert.equal(br.completion?.repr, "42");
		bs.dispose();
	}
} finally {
	globalThis.fetch = origFetch;
}
console.log("smoke.mjs: OK");
`,
	);

	execFileSync(process.execPath, ["smoke.mjs"], { cwd: consumerDir, stdio: "inherit" });

	// 3. If local TypeScript compiler is installed, verify strict consumer typechecking.
	const tsc = join(pkgRoot, "node_modules/.bin/tsc");
	if (existsSync(tsc)) {
		writeFileSync(
			join(consumerDir, "tsconfig.json"),
			JSON.stringify(
				{
					compilerOptions: {
						target: "es2024",
						module: "nodenext",
						moduleResolution: "nodenext",
						strict: true,
						noEmit: true,
						skipLibCheck: false,
					},
					include: ["smoke-types.ts"],
				},
				null,
				2,
			) + "\n",
		);
		writeFileSync(
			join(consumerDir, "smoke-types.ts"),
			`import { createRuntime, run, sessionOptions, type Runtime, type RunResult } from "@micro-monty/wasm";
import { Runtime as CoreRuntime, type Progress } from "@micro-monty/wasm/core";

export async function check(): Promise<RunResult> {
	const rt: Runtime = await createRuntime();
	const s = rt.session(sessionOptions({ limits: { memory: 16 << 20 } }));
	const p: Progress = s.start("1 + 1");
	void [CoreRuntime, p];
	return run(s, "1 + 1", { tools: {} });
}
`,
		);
		execFileSync(tsc, ["-p", "tsconfig.json"], { cwd: consumerDir, stdio: "inherit" });
		console.log("smoke-types.ts: OK");
	}
} finally {
	rmSync(scratch, { recursive: true, force: true });
}
console.log(`verify-tarball: OK (${tarball}, ${entries.length} files)`);
