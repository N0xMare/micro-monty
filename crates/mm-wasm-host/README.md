# mm-wasm-host

Reference [wasmtime](https://wasmtime.dev) host for the `micro-monty`
WebAssembly guest (`mm_wasm_guest*.wasm`), exposing a Rust API aligned with
`micro_monty::Session`.

Supports `wasm32-unknown-unknown` (plain, bundle, code-mode, and code-mode
bundle) and `wasm32-wasip1` guests, precompiled module caching, cooperative
`mm_host.park_poll` safepoint and mid-native interruption, epoch-grace backstop
traps, and multi-build snapshot draining across upgrades. See the
[repository](https://github.com/N0xMare/micro-monty) for the user guide and
licence.
