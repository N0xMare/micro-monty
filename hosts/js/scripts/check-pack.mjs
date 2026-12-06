import { existsSync, lstatSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const pkgRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(pkgRoot, "../..");
const pkg = JSON.parse(readFileSync(join(pkgRoot, "package.json"), "utf8"));

function fail(message) {
	console.error(`check-pack: ${message}`);
	process.exit(1);
}

function assertRegularFile(rel, hint) {
	const full = join(pkgRoot, rel);
	let st;
	try {
		st = lstatSync(full);
	} catch {
		fail(`missing ${rel}${hint ? ` (${hint})` : ""}`);
	}
	if (st.isSymbolicLink()) {
		fail(`${rel} is a symlink; npm pack skips symlinks — keep a concrete file copy`);
	}
	if (!st.isFile()) {
		fail(`${rel} is not a regular file`);
	}
	if (st.size === 0) {
		fail(`${rel} is empty`);
	}
	return full;
}

function customSectionNames(wasm) {
	if (wasm.length < 8 || wasm[0] !== 0x00 || wasm[1] !== 0x61 || wasm[2] !== 0x73 || wasm[3] !== 0x6d) {
		fail("guest wasm lacks \\0asm header");
	}
	const names = new Set();
	const dec = new TextDecoder("utf-8", { fatal: true });
	const readU32 = (state) => {
		let value = 0;
		let shift = 0;
		while (true) {
			if (state.i >= wasm.length || shift >= 35) fail("truncated LEB128 in guest wasm");
			const b = wasm[state.i++];
			value |= (b & 0x7f) << shift;
			if ((b & 0x80) === 0) return value >>> 0;
			shift += 7;
		}
	};
	const state = { i: 8 };
	while (state.i < wasm.length) {
		const id = wasm[state.i++];
		const size = readU32(state);
		const end = state.i + size;
		if (end > wasm.length) fail("truncated section in guest wasm");
		if (id === 0) {
			const nameLen = readU32(state);
			if (state.i + nameLen <= end) {
				names.add(dec.decode(wasm.subarray(state.i, state.i + nameLen)));
			}
		}
		state.i = end;
	}
	return names;
}

function collectExportTargets(node, out) {
	if (typeof node === "string") {
		out.push(node);
	} else if (node && typeof node === "object") {
		for (const value of Object.values(node)) collectExportTargets(value, out);
	}
}

for (const name of ["LICENSE", "THIRD_PARTY.md", "README.md"]) {
	const full = assertRegularFile(name);
	if (name !== "README.md") {
		const upstream = join(repoRoot, name);
		if (existsSync(upstream) && !readFileSync(full).equals(readFileSync(upstream))) {
			fail(`${name} has drifted from ${upstream}; re-copy it before packing`);
		}
	}
}

const guestRel = "guests/mm_wasm_guest_codemode_bundle.wasm";
const guestPath = assertRegularFile(guestRel, 'run "npm run guest:npm" or stage the shipped guest first');
const guestBytes = readFileSync(guestPath);
const sections = customSectionNames(guestBytes);
for (const req of ["mm.prelude", "mm.stdlib"]) {
	if (!sections.has(req)) {
		fail(`${guestRel} is missing custom section ${req} (expected a host-bundle guest)`);
	}
}

const targets = new Set();
if (typeof pkg.main === "string") targets.add(pkg.main);
if (typeof pkg.types === "string") targets.add(pkg.types);
const exportTargets = [];
collectExportTargets(pkg.exports, exportTargets);
for (const t of exportTargets) targets.add(t);

for (const target of targets) {
	const rel = target.replace(/^\.\//, "");
	assertRegularFile(rel, 'run "npm run build" first');
}

console.log(`check-pack: OK (${pkg.name}@${pkg.version}, guest ${guestBytes.length} bytes, ${targets.size} export targets)`);
