import guest from "../guests/mm_wasm_guest_codemode_bundle.wasm";
import { Runtime, type RuntimeConfig } from "./host.ts";

export * from "./core.ts";

/**
 * Creates a {@link Runtime} from the statically imported code-mode bundle
 * guest (`mm_wasm_guest_codemode_bundle.wasm`), without runtime Wasm
 * compilation or `node:*` imports.
 */
export async function createRuntime(config?: RuntimeConfig): Promise<Runtime> {
	return Runtime.fromModule(guest, config);
}

/** For synchronous initialization, e.g. in a Durable Object constructor. */
export function createRuntimeSync(config?: RuntimeConfig): Runtime {
	return Runtime.fromModule(guest, config);
}
