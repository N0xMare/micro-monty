# mm-wasm-abi

Binary wire protocol (`mm-wasm` v5) shared by the `micro-monty` WebAssembly
guest (`crates/mm-wasm-guest`) and Wasm hosts (`mm-wasm-host`, `@micro-monty/wasm`).

It defines the ABI version, export and import names, canonical `HostValue` wire
tags, status and event codes, options records, and iterative little-endian
encoders and decoders. See the [repository](https://github.com/N0xMare/micro-monty)
for the specification (`docs/spec.md` §10.3) and licence.
