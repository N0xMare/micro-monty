// Packaging hygiene checks for @micro-monty/wasm that require neither npm ci
// nor prebuilt dist/ or guests/ (safe under `cargo xtask js-host`).
import assert from "node:assert/strict";
import { existsSync, lstatSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const pkgRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(pkgRoot, "../..");
const pkg = JSON.parse(readFileSync(join(pkgRoot, "package.json"), "utf8"));

test("LICENSE and THIRD_PARTY.md are regular files synced with the repository root", () => {
	for (const name of ["LICENSE", "THIRD_PARTY.md"]) {
		const local = join(pkgRoot, name);
		const st = lstatSync(local);
		assert.equal(st.isSymbolicLink(), false, `${name} must be a regular file, not a symlink (npm pack skips symlinks)`);
		assert.equal(st.isFile(), true, `${name} must be a regular file`);
		const upstream = join(repoRoot, name);
		assert.ok(readFileSync(local).equals(readFileSync(upstream)), `${name} drifted from repo root ${upstream}`);
	}
});

test("package.json exports, files and metadata stay consistent with src/", () => {
	assert.equal(pkg.type, "module");
	assert.equal(pkg.sideEffects, false);
	assert.equal(pkg.main, "./dist/index.js");
	assert.equal(pkg.types, "./dist/index.d.ts");

	const dotKeys = Object.keys(pkg.exports["."]);
	assert.deepEqual(dotKeys, ["workerd", "browser", "types", "default"]);

	const files = new Set<string>(pkg.files);
	for (const required of ["dist/", "guests/mm_wasm_guest_codemode_bundle.wasm", "LICENSE", "THIRD_PARTY.md", "README.md"]) {
		assert.ok(files.has(required), `package.json files missing ${required}`);
	}
	for (const forbidden of ["src/", "test/", "bench/", "scripts/"]) {
		assert.ok(!files.has(forbidden), `package.json files must not pack ${forbidden}`);
	}

	const checkDistTarget = (target: string) => {
		const match = /^\.\/dist\/([a-z0-9_-]+)\.(?:js|d\.ts)$/.exec(target);
		assert.ok(match, `unexpected dist target: ${target}`);
		assert.ok(existsSync(join(pkgRoot, "src", `${match[1]}.ts`)), `missing src/${match[1]}.ts for ${target}`);
	};
	for (const target of [
		pkg.exports["."].workerd.types,
		pkg.exports["."].workerd.default,
		pkg.exports["."].browser.types,
		pkg.exports["."].browser.default,
		pkg.exports["."].types,
		pkg.exports["."].default,
		pkg.exports["./core"].types,
		pkg.exports["./core"].default,
	]) {
		checkDistTarget(target);
	}

	const guestRel = pkg.exports["./guest.wasm"].replace(/^\.\//, "");
	assert.ok(files.has(guestRel), `./guest.wasm target ${guestRel} must be listed in files`);
	for (const entry of ["src/index.ts", "src/workerd.ts", "src/browser.ts"]) {
		const source = readFileSync(join(pkgRoot, entry), "utf8");
		assert.ok(source.includes(`../${guestRel}`), `${entry} must reference ../${guestRel}`);
	}
});

test("runtime-agnostic, browser and workerd entrypoints have zero node:* imports", () => {
	for (const rel of ["src/abi.ts", "src/host.ts", "src/driver.ts", "src/core.ts", "src/workerd.ts", "src/browser.ts"]) {
		const source = readFileSync(join(pkgRoot, rel), "utf8");
		assert.equal(/["']node:[a-z]/.test(source), false, `${rel} must not import node:*`);
	}
});
