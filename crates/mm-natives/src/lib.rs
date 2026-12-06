//! Cold native stdlib modules and math for micro-monty, compiled with
//! `[profile.release.package.mm-natives] opt-level = "z"`.
//!
//! An internal crate of [micro-monty](https://crates.io/crates/micro-monty),
//! published only because the facade depends on it: its API has no semver
//! guarantees and changes with every release. Depend on `micro-monty`.

#![no_std]
#![cfg_attr(mm_shipped, feature(optimize_attribute))]
#![allow(clippy::doc_markdown, reason = "the docs name CPython in prose")]
#![allow(
    clippy::missing_errors_doc,
    reason = "every fallible function raises a Python exception held by the VM"
)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_lossless,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "Python numeric semantics need deliberate conversions between i64, u64 and f64"
)]
#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    reason = "numeric code follows CPython's names (v, w, x, y, q, r)"
)]
#![allow(clippy::too_many_lines, reason = "CPython ports read best unsplit")]
#![allow(
    clippy::float_cmp,
    reason = "Python float equality is exact IEEE comparison"
)]

extern crate alloc;

/// A hash of every `const` and `#[repr]` item in this crate, mixed into the
/// snapshot build id (`micro_monty::build_id`, docs/spec.md §9.3).
pub const LAYOUT_HASH: u64 = include!(concat!(env!("OUT_DIR"), "/layout_hash.rs"));

#[cfg(feature = "ast")]
mod astmod;
#[cfg(feature = "binascii")]
mod binascii;
mod builtinsmod;
mod bytesmod;
#[cfg(feature = "datetime")]
mod datetimemod;
#[doc(hidden)]
pub mod excmod;
#[cfg(feature = "hashlib")]
mod hashlib;
#[doc(hidden)]
pub mod hostmod;
mod intmod;
mod libm;
mod math;
#[doc(hidden)]
pub mod mmmod;
#[cfg(feature = "random")]
mod random;
#[cfg(feature = "re")]
mod re;
#[cfg(feature = "struct")]
#[doc(hidden)]
pub mod structmod;
#[cfg(feature = "tokenize")]
mod tokmod;
#[cfg(feature = "unicodedata")]
#[doc(hidden)]
pub mod unicodedata;

use mm_engine::types::T;
use mm_engine::{COLD_MASK, ColdHooks, HOT_FUNCS, NATIVE_COUNT, NativeBundle, NativeFn};

/// Complete native dispatch table: hot functions from `mm-engine` plus cold
/// functions from `mm-natives`, verified complete at compile time.
static FUNCS: [NativeFn; NATIVE_COUNT] = build_funcs();

const fn build_funcs() -> [NativeFn; NATIVE_COUNT] {
    const fn patch(
        funcs: &mut [NativeFn; NATIVE_COUNT],
        seen: &mut [bool; NATIVE_COUNT],
        idx: usize,
        f: NativeFn,
    ) {
        assert!(COLD_MASK[idx], "patching a non-cold native slot");
        assert!(!seen[idx], "duplicate cold native slot");
        funcs[idx] = f;
        seen[idx] = true;
    }

    let mut funcs = HOT_FUNCS;
    let mut seen = [false; NATIVE_COUNT];
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "exp"),
        math::m_exp,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "atan"),
        math::m_atan,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "cosh"),
        math::m_cosh,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "erfc"),
        math::m_erfc,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "fabs"),
        math::m_fabs,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "degrees"),
        math::m_degrees,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "radians"),
        math::m_radians,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "exp2"),
        math::m_exp2,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "sin"),
        math::m_sin,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "cos"),
        math::m_cos,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "tan"),
        math::m_tan,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "asin"),
        math::m_asin,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "acos"),
        math::m_acos,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "sqrt"),
        math::m_sqrt,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "log2"),
        math::m_log2,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "log10"),
        math::m_log10,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "isnan"),
        math::m_isnan,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "isinf"),
        math::m_isinf,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "isfinite"),
        math::m_isfinite,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "floor"),
        math::m_floor,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "ceil"),
        math::m_ceil,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "trunc"),
        math::m_trunc,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "modf"),
        math::m_modf,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "frexp"),
        math::m_frexp,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "lgamma"),
        math::m_lgamma,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "factorial"),
        math::m_factorial,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "isqrt"),
        math::m_isqrt,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "atan2"),
        math::m_atan2,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "pow"),
        math::m_pow,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "fmod"),
        math::m_fmod,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "copysign"),
        math::m_copysign,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "ldexp"),
        math::m_ldexp,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "log"),
        math::m_log,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "gcd"),
        math::m_gcd,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "lcm"),
        math::m_lcm,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "fsum"),
        math::m_fsum,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "prod"),
        math::m_prod,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "sumprod"),
        math::m_sumprod,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "hypot"),
        math::m_hypot,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "isclose"),
        math::m_isclose,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("traceback"), "_extract"),
        excmod::tb_extract,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("traceback"), "_hint"),
        excmod::tb_hint,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "hint"),
        excmod::mm_hint,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "signature"),
        mmmod::mm_signature,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "nfkc_table"),
        mmmod::mm_nfkc_table,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "index"),
        mmmod::mm_index,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "method"),
        mmmod::mm_method,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "clock"),
        mmmod::mm_clock,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "tzif"),
        mmmod::mm_tzif,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "caller"),
        mmmod::mm_caller,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "exc_name"),
        mmmod::mm_exc_name,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "make_class"),
        mmmod::mm_make_class,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "code_kind"),
        mmmod::mm_code_kind,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "local_zone"),
        mmmod::mm_local_zone,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "gc_collect"),
        mmmod::mm_gc_collect,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "gc_wait"),
        mmmod::mm_gc_wait,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "urandom"),
        mmmod::mm_urandom,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "host_help"),
        hostmod::mm_host_help,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "os_function"),
        mmmod::mm_os_function,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "rec_new"),
        hostmod::rec_new,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "locals"),
        mmmod::mm_locals,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::int), None, "bit_length"),
        intmod::int_bit_length,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::int), None, "bit_count"),
        intmod::int_bit_count,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::int), None, "conjugate"),
        intmod::int_conjugate,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::int), None, "is_integer"),
        intmod::int_is_integer,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::int), None, "as_integer_ratio"),
        intmod::int_as_integer_ratio,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::int), None, "to_bytes"),
        intmod::int_to_bytes,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::int), None, "from_bytes"),
        intmod::int_from_bytes,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::float), None, "is_integer"),
        intmod::float_is_integer,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::float), None, "conjugate"),
        intmod::float_conjugate,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::float), None, "as_integer_ratio"),
        intmod::float_as_integer_ratio,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::str), None, "encode"),
        bytesmod::str_encode,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "decode"),
        bytesmod::decode,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "hex"),
        bytesmod::hex,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "fromhex"),
        bytesmod::fromhex,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "translate"),
        bytesmod::translate,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "rfind"),
        bytesmod::rfind,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "index"),
        bytesmod::index,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "count"),
        bytesmod::count,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "rsplit"),
        bytesmod::rsplit,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "join"),
        bytesmod::join,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "strip"),
        bytesmod::strip,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "lstrip"),
        bytesmod::lstrip,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "rstrip"),
        bytesmod::rstrip,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "replace"),
        bytesmod::replace,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "upper"),
        bytesmod::upper,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "lower"),
        bytesmod::lower,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "isascii"),
        bytesmod::isascii,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "isalpha"),
        bytesmod::isalpha,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "isalnum"),
        bytesmod::isalnum,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "isdigit"),
        bytesmod::isdigit,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "ljust"),
        bytesmod::ljust,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "partition"),
        bytesmod::partition,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::bytes), None, "rpartition"),
        bytesmod::rpartition,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, None, "round"),
        builtinsmod::bi_round,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, None, "divmod"),
        builtinsmod::bi_divmod,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, None, "pow"),
        builtinsmod::bi_pow,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, None, "chr"),
        builtinsmod::bi_chr,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, None, "ord"),
        builtinsmod::bi_ord,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, None, "vars"),
        builtinsmod::bi_vars,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, None, "dir"),
        builtinsmod::bi_dir,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::object), None, "__repr__"),
        builtinsmod::object_repr,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::object), None, "__str__"),
        builtinsmod::object_str,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::object), None, "__format__"),
        builtinsmod::object_format,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::object), None, "__init_subclass__"),
        builtinsmod::object_init_subclass,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::type_), None, "mro"),
        builtinsmod::type_mro,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::BaseException), None, "__str__"),
        builtinsmod::exc_str_m,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::BaseException), Some(""), "__str__"),
        builtinsmod::exc_str_unbound,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::UnicodeDecodeError), None, "__str__"),
        builtinsmod::unicode_decode_str,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::UnicodeEncodeError), None, "__str__"),
        builtinsmod::unicode_encode_str,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::BaseException), None, "__repr__"),
        builtinsmod::object_repr,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::BaseException), None, "with_traceback"),
        builtinsmod::exc_with_traceback,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::BaseException), None, "add_note"),
        builtinsmod::exc_add_note,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::range_iterator), None, "__length_hint__"),
        builtinsmod::range_hint,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::property), None, "getter"),
        builtinsmod::prop_getter,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::property), None, "setter"),
        builtinsmod::prop_setter,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::property), None, "deleter"),
        builtinsmod::prop_deleter,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::range), None, "index"),
        builtinsmod::range_index,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::range), None, "count"),
        builtinsmod::range_count,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::TextIOWrapper), None, "write"),
        builtinsmod::stream_write,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::TextIOWrapper), None, "flush"),
        builtinsmod::stream_flush,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::TextIOWrapper), None, "writelines"),
        builtinsmod::stream_writelines,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("sys"), "setrecursionlimit"),
        builtinsmod::sys_setrecursionlimit,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("sys"), "getrecursionlimit"),
        builtinsmod::sys_getrecursionlimit,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("sys"), "exception"),
        builtinsmod::sys_exception,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("sys"), "exc_info"),
        builtinsmod::sys_exc_info,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "module_dict"),
        builtinsmod::mm_module_dict,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "exc_match_part"),
        builtinsmod::mm_exc_match_part,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "unicode_fields"),
        builtinsmod::mm_unicode_fields,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "unicode_str"),
        builtinsmod::mm_unicode_str,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "ctx_get"),
        builtinsmod::mm_ctx_get,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "ctx_swap"),
        builtinsmod::mm_ctx_swap,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "ctx_copy"),
        builtinsmod::mm_ctx_copy,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "nest"),
        builtinsmod::mm_nest,
    );
    #[cfg(feature = "ast")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("ast"), "_parse"),
        astmod::ast_parse,
    );
    #[cfg(feature = "tokenize")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("tokenize"), "_tokens"),
        tokmod::tokens,
    );
    #[cfg(feature = "datetime")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "dt_iso"),
        datetimemod::dt_iso,
    );
    #[cfg(feature = "datetime")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "dt_ord"),
        datetimemod::dt_ord,
    );
    #[cfg(feature = "datetime")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "dt_ymd"),
        datetimemod::dt_ymd,
    );
    #[cfg(feature = "datetime")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("_mm"), "dt_strptime"),
        datetimemod::dt_strptime,
    );
    #[cfg(feature = "struct")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("struct"), "_calcsize"),
        structmod::calcsize,
    );
    #[cfg(feature = "struct")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("struct"), "_pack"),
        structmod::pack,
    );
    #[cfg(feature = "struct")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("struct"), "_calclen"),
        structmod::calclen,
    );
    #[cfg(feature = "struct")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("struct"), "_unpack"),
        structmod::unpack,
    );
    #[cfg(feature = "binascii")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("binascii"), "_b2a_base64"),
        binascii::b2a_base64,
    );
    #[cfg(feature = "binascii")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("binascii"), "_a2b_base64"),
        binascii::a2b_base64,
    );
    #[cfg(feature = "binascii")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("binascii"), "_hexlify"),
        binascii::hexlify,
    );
    #[cfg(feature = "binascii")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("binascii"), "_unhexlify"),
        binascii::unhexlify,
    );
    #[cfg(feature = "unicodedata")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("unicodedata"), "category"),
        unicodedata::category,
    );
    #[cfg(feature = "unicodedata")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("unicodedata"), "combining"),
        unicodedata::combining,
    );
    #[cfg(feature = "unicodedata")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("unicodedata"), "decomposition"),
        unicodedata::decomposition,
    );
    #[cfg(feature = "unicodedata")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("unicodedata"), "decimal"),
        unicodedata::decimal,
    );
    #[cfg(feature = "unicodedata")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("unicodedata"), "digit"),
        unicodedata::digit,
    );
    #[cfg(feature = "unicodedata")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("unicodedata"), "numeric"),
        unicodedata::numeric,
    );
    #[cfg(feature = "unicodedata")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("unicodedata"), "name"),
        unicodedata::name,
    );
    #[cfg(feature = "unicodedata")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("unicodedata"), "lookup"),
        unicodedata::lookup,
    );
    #[cfg(feature = "unicodedata")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("unicodedata"), "normalize"),
        unicodedata::normalize,
    );
    #[cfg(feature = "unicodedata")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("unicodedata"), "is_normalized"),
        unicodedata::is_normalized,
    );
    #[cfg(feature = "binascii")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("binascii"), "_crc32"),
        binascii::crc32,
    );
    #[cfg(feature = "binascii")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("binascii"), "_adler32"),
        binascii::adler32,
    );
    #[cfg(feature = "binascii")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("binascii"), "_crc_hqx"),
        binascii::crc_hqx,
    );
    #[cfg(feature = "hashlib")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("hashlib"), "_h_new"),
        hashlib::h_new,
    );
    #[cfg(feature = "hashlib")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("hashlib"), "_h_update"),
        hashlib::h_update,
    );
    #[cfg(feature = "hashlib")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("hashlib"), "_h_copy"),
        hashlib::h_copy,
    );
    #[cfg(feature = "hashlib")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("hashlib"), "_h_digest"),
        hashlib::h_digest,
    );
    #[cfg(feature = "hashlib")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("hashlib"), "_h_pbkdf2"),
        hashlib::h_pbkdf2,
    );
    #[cfg(feature = "random")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("random"), "_mt_new"),
        random::mt_new,
    );
    #[cfg(feature = "random")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("random"), "_mt_seed"),
        random::mt_seed,
    );
    #[cfg(feature = "random")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("random"), "_mt_random"),
        random::mt_random,
    );
    #[cfg(feature = "random")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("random"), "_mt_bits"),
        random::mt_bits,
    );
    #[cfg(feature = "random")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("random"), "_mt_below"),
        random::mt_below,
    );
    #[cfg(feature = "random")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("random"), "_mt_getstate"),
        random::mt_getstate,
    );
    #[cfg(feature = "random")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("random"), "_mt_setstate"),
        random::mt_setstate,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("re"), "_exec"),
        re::re_exec,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("re"), "_pack"),
        re::re_pack,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("re"), "_fold"),
        re::re_fold,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("re"), "_match"),
        re::re_match,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::Match), None, "group"),
        re::match_group,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::Match), None, "__getitem__"),
        re::match_getitem,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::Match), None, "groups"),
        re::match_groups,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::Match), None, "groupdict"),
        re::match_groupdict,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::Match), None, "start"),
        re::match_start,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::Match), None, "end"),
        re::match_end,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::Match), None, "span"),
        re::match_span,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::Match), None, "expand"),
        re::match_expand,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::Match), None, "__copy__"),
        re::match_copy,
    );
    #[cfg(feature = "re")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(Some(T::Match), None, "__deepcopy__"),
        re::match_copy,
    );
    let mut i = 0;
    while i < NATIVE_COUNT {
        assert!(!COLD_MASK[i] || seen[i], "unpatched cold native slot");
        i += 1;
    }
    funcs
}

/// Cold reverse-edge hooks invoked from `mm-engine`.
static HOOKS: ColdHooks = ColdHooks {
    powf: libm::pow,
    math_hypot_of: math::hypot_of_hook,
    math_fold_step: math::fold_step_hook,
    #[cfg(feature = "re")]
    match_item: re::match_item,
    #[cfg(feature = "re")]
    match_attr: re::match_attr,
    #[cfg(feature = "re")]
    match_repr_parts: re::match_repr_parts,
    #[cfg(feature = "datetime")]
    strptime_step: datetimemod::strptime_step,
    #[cfg(feature = "datetime")]
    strptime_state: datetimemod::strptime_state,
    #[cfg(feature = "unicodedata")]
    uni_norm_step: unicodedata::uni_norm_step,
    #[cfg(feature = "unicodedata")]
    norm_text_ok: unicodedata::norm_text_ok,
    #[cfg(feature = "unicodedata")]
    ucd_category: unicodedata::category_of,
    bytes_job: bytesmod::bytes_job,
    encode_str: bytesmod::encode_str_hook,
    decode_bytes: bytesmod::decode_bytes_hook,
    #[cfg(feature = "struct")]
    struct_job_ok: structmod::job_ok,
    render_exception: excmod::render_exception,
    import_hint: excmod::import_hint,
    module_attr_hint: excmod::module_attr_hint,
};

/// The complete native bundle to pass into `mm_engine::VmConfig::natives` and
/// `mm_engine::Vm::read_snapshot`.
pub static BUNDLE: NativeBundle = NativeBundle {
    funcs: &FUNCS,
    hooks: &HOOKS,
};
