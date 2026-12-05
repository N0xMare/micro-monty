import { readFile } from "node:fs/promises";
import { Runtime, type RuntimeConfig } from "./host.ts";

export * from "./core.ts";

const GUEST_URL = new URL("../guests/mm_wasm_guest_codemode_bundle.wasm", import.meta.url);

/**
 * Loads the packaged code-mode bundle guest (`mm_wasm_guest_codemode_bundle.wasm`)
 * from disk and compiles a {@link Runtime}.
 */
export async function createRuntime(config?: RuntimeConfig): Promise<Runtime> {
	return Runtime.create(await readFile(GUEST_URL), config);
}
