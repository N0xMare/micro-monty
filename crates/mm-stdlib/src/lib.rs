//! Bundled micro-monty stdlib modules.
//!
//! An internal crate of [micro-monty](https://crates.io/crates/micro-monty),
//! published only because the facade depends on it: its API has no semver
//! guarantees and changes with every release. Depend on `micro-monty`.
//!
//! Each module sits behind its own `mod-*` cargo feature. Python modules
//! live in `python/` and are compiled to bytecode by this crate's build
//! script; [`MODULES`] embeds them, and the engine imports each on first
//! `import`. Native parts register through `mm-engine`'s tables.
//!
//! See `docs/spec.md` §12.

#![no_std]

// Feature flags in Cargo.toml forward `mod-*` to `mm-natives/*`.
use mm_natives as _;

include!(concat!(env!("OUT_DIR"), "/modules.rs"));

/// The enabled `mod-*` features as a bitmask, in `Cargo.toml` order (part
/// of a snapshot's build id).
pub const FEATURES: u128 = cfg!(feature = "mod-json") as u128
    // Bit 1 was `mod-math`; `math` is an engine module, always built.
    | (cfg!(feature = "mod-re") as u128) << 2
    | (cfg!(feature = "mod-collections") as u128) << 3
    | (cfg!(feature = "mod-itertools") as u128) << 4
    | (cfg!(feature = "mod-functools") as u128) << 5
    | (cfg!(feature = "mod-datetime") as u128) << 6
    | (cfg!(feature = "mod-random") as u128) << 7
    | (cfg!(feature = "mod-asyncio") as u128) << 8
    | (cfg!(feature = "mod-typing") as u128) << 9
    | (cfg!(feature = "mod-base64") as u128) << 10
    | (cfg!(feature = "mod-hashlib") as u128) << 11
    | (cfg!(feature = "mod-dataclasses") as u128) << 12
    | (cfg!(feature = "mod-operator") as u128) << 13
    | (cfg!(feature = "mod-copy") as u128) << 14
    | (cfg!(feature = "mod-heapq") as u128) << 15
    | (cfg!(feature = "mod-bisect") as u128) << 16
    | (cfg!(feature = "mod-string") as u128) << 17
    | (cfg!(feature = "mod-textwrap") as u128) << 18
    | (cfg!(feature = "mod-enum") as u128) << 19
    | (cfg!(feature = "mod-abc") as u128) << 20
    | (cfg!(feature = "mod-binascii") as u128) << 21
    | (cfg!(feature = "mod-time") as u128) << 22
    | (cfg!(feature = "mod-os") as u128) << 23
    | (cfg!(feature = "mod-pathlib") as u128) << 24
    | (cfg!(feature = "mod-fnmatch") as u128) << 25
    | (cfg!(feature = "mod-posixpath") as u128) << 26
    | (cfg!(feature = "mod-csv") as u128) << 27
    | (cfg!(feature = "mod-io") as u128) << 28
    | (cfg!(feature = "mod-fractions") as u128) << 29
    | (cfg!(feature = "mod-statistics") as u128) << 30
    | (cfg!(feature = "mod-uuid") as u128) << 31
    | (cfg!(feature = "mod-gc") as u128) << 32
    | (cfg!(feature = "mod-types") as u128) << 33
    | (cfg!(feature = "mod-tomllib") as u128) << 34
    | (cfg!(feature = "mod-decimal") as u128) << 35
    | (cfg!(feature = "mod-numbers") as u128) << 36
    | (cfg!(feature = "mod-contextvars") as u128) << 37
    | (cfg!(feature = "mod-unicodedata") as u128) << 38
    | (cfg!(feature = "mod-contextlib") as u128) << 39
    | (cfg!(feature = "mod-traceback") as u128) << 40
    | (cfg!(feature = "mod-logging") as u128) << 41
    | (cfg!(feature = "mod-urllib") as u128) << 42
    | (cfg!(feature = "mod-pprint") as u128) << 43
    | (cfg!(feature = "mod-shlex") as u128) << 44
    | (cfg!(feature = "mod-difflib") as u128) << 45
    | (cfg!(feature = "mod-struct") as u128) << 46
    | (cfg!(feature = "mod-html") as u128) << 47
    | (cfg!(feature = "mod-html-entities") as u128) << 48
    | (cfg!(feature = "mod-warnings") as u128) << 49
    | (cfg!(feature = "mod-codecs") as u128) << 50
    | (cfg!(feature = "mod-platform") as u128) << 51
    | (cfg!(feature = "mod-tempfile") as u128) << 52
    | (cfg!(feature = "mod-calendar") as u128) << 53
    | (cfg!(feature = "mod-hmac") as u128) << 54
    | (cfg!(feature = "mod-zlib") as u128) << 55
    | (cfg!(feature = "mod-zoneinfo") as u128) << 56
    | (cfg!(feature = "mod-ast") as u128) << 57
    | (cfg!(feature = "mod-tokenize") as u128) << 58
    | (cfg!(feature = "mod-collections-abc") as u128) << 60
    | (cfg!(feature = "mod-xml") as u128) << 61
    | (cfg!(feature = "mod-email") as u128) << 62;
