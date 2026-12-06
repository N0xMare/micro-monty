import { Runtime, type RuntimeConfig } from "./host.ts";

export * from "./core.ts";

const GUEST_URL = new URL("../guests/mm_wasm_guest_codemode_bundle.wasm", import.meta.url);

/**
 * Fetches the packaged code-mode bundle guest (`mm_wasm_guest_codemode_bundle.wasm`)
 * relative to this module and compiles a {@link Runtime}, without `node:*` imports.
 */
export async function createRuntime(config?: RuntimeConfig): Promise<Runtime> {
	const response = await fetch(GUEST_URL);
	if (!response.ok) {
		throw new Error(`failed to fetch wasm guest: ${response.status} ${response.statusText}`);
	}
	const contentType = response.headers.get("content-type")?.split(";", 1)[0]?.trim().toLowerCase();
	const module =
		typeof WebAssembly.compileStreaming === "function" && contentType === "application/wasm"
			? await WebAssembly.compileStreaming(response)
			: await response.arrayBuffer();
	return Runtime.create(module, config);
}
