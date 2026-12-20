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
mod numtext;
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
    const fn install(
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
    macro_rules! patch {
        ($owner:expr, $module:expr, $name:literal, $func:path $(,)?) => {
            install(
                &mut funcs,
                &mut seen,
                mm_engine::native_index($owner, $module, $name),
                $func,
            )
        };
    }

    patch!(None, Some("math"), "exp", math::m_exp);
    patch!(None, Some("math"), "atan", math::m_atan);
    patch!(None, Some("math"), "cosh", math::m_cosh);
    patch!(None, Some("math"), "erfc", math::m_erfc);
    patch!(None, Some("math"), "fabs", math::m_fabs);
    patch!(None, Some("math"), "degrees", math::m_degrees);
    patch!(None, Some("math"), "radians", math::m_radians);
    patch!(None, Some("math"), "exp2", math::m_exp2);
    patch!(None, Some("math"), "sin", math::m_sin);
    patch!(None, Some("math"), "cos", math::m_cos);
    patch!(None, Some("math"), "tan", math::m_tan);
    patch!(None, Some("math"), "asin", math::m_asin);
    patch!(None, Some("math"), "acos", math::m_acos);
    patch!(None, Some("math"), "sqrt", math::m_sqrt);
    patch!(None, Some("math"), "log2", math::m_log2);
    patch!(None, Some("math"), "log10", math::m_log10);
    patch!(None, Some("math"), "isnan", math::m_isnan);
    patch!(None, Some("math"), "isinf", math::m_isinf);
    patch!(None, Some("math"), "isfinite", math::m_isfinite);
    patch!(None, Some("math"), "floor", math::m_floor);
    patch!(None, Some("math"), "ceil", math::m_ceil);
    patch!(None, Some("math"), "trunc", math::m_trunc);
    patch!(None, Some("math"), "modf", math::m_modf);
    patch!(None, Some("math"), "frexp", math::m_frexp);
    patch!(None, Some("math"), "lgamma", math::m_lgamma);
    patch!(None, Some("math"), "factorial", math::m_factorial);
    patch!(None, Some("math"), "isqrt", math::m_isqrt);
    patch!(None, Some("math"), "atan2", math::m_atan2);
    patch!(None, Some("math"), "pow", math::m_pow);
    patch!(None, Some("math"), "fmod", math::m_fmod);
    patch!(None, Some("math"), "copysign", math::m_copysign);
    patch!(None, Some("math"), "ldexp", math::m_ldexp);
    patch!(None, Some("math"), "log", math::m_log);
    patch!(None, Some("math"), "gcd", math::m_gcd);
    patch!(None, Some("math"), "lcm", math::m_lcm);
    patch!(None, Some("math"), "fsum", math::m_fsum);
    patch!(None, Some("math"), "prod", math::m_prod);
    patch!(None, Some("math"), "sumprod", math::m_sumprod);
    patch!(None, Some("math"), "hypot", math::m_hypot);
    patch!(None, Some("math"), "isclose", math::m_isclose);
    patch!(None, Some("traceback"), "_extract", excmod::tb_extract);
    patch!(None, Some("traceback"), "_hint", excmod::tb_hint);
    patch!(None, Some("_mm"), "hint", excmod::mm_hint);
    patch!(None, Some("_mm"), "signature", mmmod::mm_signature);
    patch!(None, Some("_mm"), "nfkc_table", mmmod::mm_nfkc_table);
    patch!(None, Some("_mm"), "index", mmmod::mm_index);
    patch!(None, Some("_mm"), "method", mmmod::mm_method);
    patch!(None, Some("_mm"), "clock", mmmod::mm_clock);
    patch!(None, Some("_mm"), "tzif", mmmod::mm_tzif);
    patch!(None, Some("_mm"), "caller", mmmod::mm_caller);
    patch!(None, Some("_mm"), "exc_name", mmmod::mm_exc_name);
    patch!(None, Some("_mm"), "make_class", mmmod::mm_make_class);
    patch!(None, Some("_mm"), "code_kind", mmmod::mm_code_kind);
    patch!(None, Some("_mm"), "local_zone", mmmod::mm_local_zone);
    patch!(None, Some("_mm"), "gc_collect", mmmod::mm_gc_collect);
    patch!(None, Some("_mm"), "gc_wait", mmmod::mm_gc_wait);
    patch!(None, Some("_mm"), "urandom", mmmod::mm_urandom);
    patch!(None, Some("_mm"), "host_help", hostmod::mm_host_help);
    patch!(None, Some("_mm"), "os_function", mmmod::mm_os_function);
    patch!(None, Some("_mm"), "rec_new", hostmod::rec_new);
    patch!(None, Some("_mm"), "locals", mmmod::mm_locals);
    patch!(Some(T::int), None, "bit_length", intmod::int_bit_length);
    patch!(Some(T::int), None, "bit_count", intmod::int_bit_count);
    patch!(Some(T::int), None, "conjugate", intmod::int_conjugate);
    patch!(Some(T::int), None, "is_integer", intmod::int_is_integer);
    patch!(
        Some(T::int),
        None,
        "as_integer_ratio",
        intmod::int_as_integer_ratio
    );
    patch!(Some(T::int), None, "to_bytes", intmod::int_to_bytes);
    patch!(Some(T::int), None, "from_bytes", intmod::int_from_bytes);
    patch!(Some(T::float), None, "is_integer", intmod::float_is_integer);
    patch!(Some(T::float), None, "conjugate", intmod::float_conjugate);
    patch!(
        Some(T::float),
        None,
        "as_integer_ratio",
        intmod::float_as_integer_ratio
    );
    patch!(Some(T::str), None, "encode", bytesmod::str_encode);
    patch!(None, None, "bytes", bytesmod::bi_bytes);
    patch!(None, None, "bytearray", bytesmod::bi_bytearray);
    patch!(Some(T::bytes), None, "find", bytesmod::find);
    patch!(Some(T::bytes), None, "startswith", bytesmod::startswith);
    patch!(Some(T::bytes), None, "endswith", bytesmod::endswith);
    patch!(Some(T::bytes), None, "split", bytesmod::split);
    patch!(Some(T::bytes), None, "decode", bytesmod::decode);
    patch!(Some(T::bytes), None, "hex", bytesmod::hex);
    patch!(Some(T::bytes), None, "fromhex", bytesmod::fromhex);
    patch!(Some(T::bytes), None, "translate", bytesmod::translate);
    patch!(Some(T::bytes), None, "rfind", bytesmod::rfind);
    patch!(Some(T::bytes), None, "index", bytesmod::index);
    patch!(Some(T::bytes), None, "count", bytesmod::count);
    patch!(Some(T::bytes), None, "rsplit", bytesmod::rsplit);
    patch!(Some(T::bytes), None, "join", bytesmod::join);
    patch!(Some(T::bytes), None, "strip", bytesmod::strip);
    patch!(Some(T::bytes), None, "lstrip", bytesmod::lstrip);
    patch!(Some(T::bytes), None, "rstrip", bytesmod::rstrip);
    patch!(Some(T::bytes), None, "replace", bytesmod::replace);
    patch!(Some(T::bytes), None, "upper", bytesmod::upper);
    patch!(Some(T::bytes), None, "lower", bytesmod::lower);
    patch!(Some(T::bytes), None, "isascii", bytesmod::isascii);
    patch!(Some(T::bytes), None, "isalpha", bytesmod::isalpha);
    patch!(Some(T::bytes), None, "isalnum", bytesmod::isalnum);
    patch!(Some(T::bytes), None, "isdigit", bytesmod::isdigit);
    patch!(Some(T::bytes), None, "ljust", bytesmod::ljust);
    patch!(Some(T::bytes), None, "partition", bytesmod::partition);
    patch!(Some(T::bytes), None, "rpartition", bytesmod::rpartition);
    patch!(None, None, "round", builtinsmod::bi_round);
    patch!(None, None, "divmod", builtinsmod::bi_divmod);
    patch!(None, None, "pow", builtinsmod::bi_pow);
    patch!(None, None, "chr", builtinsmod::bi_chr);
    patch!(None, None, "ord", builtinsmod::bi_ord);
    patch!(None, None, "vars", builtinsmod::bi_vars);
    patch!(None, None, "dir", builtinsmod::bi_dir);
    patch!(Some(T::object), None, "__repr__", builtinsmod::object_repr);
    patch!(Some(T::object), None, "__str__", builtinsmod::object_str);
    patch!(
        Some(T::object),
        None,
        "__format__",
        builtinsmod::object_format
    );
    patch!(
        Some(T::object),
        None,
        "__init_subclass__",
        builtinsmod::object_init_subclass
    );
    patch!(Some(T::type_), None, "mro", builtinsmod::type_mro);
    patch!(
        Some(T::BaseException),
        None,
        "__str__",
        builtinsmod::exc_str_m
    );
    patch!(
        Some(T::BaseException),
        Some(""),
        "__str__",
        builtinsmod::exc_str_unbound
    );
    patch!(
        Some(T::UnicodeDecodeError),
        None,
        "__str__",
        builtinsmod::unicode_decode_str
    );
    patch!(
        Some(T::UnicodeEncodeError),
        None,
        "__str__",
        builtinsmod::unicode_encode_str
    );
    patch!(
        Some(T::BaseException),
        None,
        "__repr__",
        builtinsmod::object_repr
    );
    patch!(
        Some(T::BaseException),
        None,
        "with_traceback",
        builtinsmod::exc_with_traceback
    );
    patch!(
        Some(T::BaseException),
        None,
        "add_note",
        builtinsmod::exc_add_note
    );
    patch!(
        Some(T::range_iterator),
        None,
        "__length_hint__",
        builtinsmod::range_hint
    );
    patch!(Some(T::property), None, "getter", builtinsmod::prop_getter);
    patch!(Some(T::property), None, "setter", builtinsmod::prop_setter);
    patch!(
        Some(T::property),
        None,
        "deleter",
        builtinsmod::prop_deleter
    );
    patch!(Some(T::range), None, "index", builtinsmod::range_index);
    patch!(Some(T::range), None, "count", builtinsmod::range_count);
    patch!(
        Some(T::TextIOWrapper),
        None,
        "write",
        builtinsmod::stream_write
    );
    patch!(
        Some(T::TextIOWrapper),
        None,
        "flush",
        builtinsmod::stream_flush
    );
    patch!(
        Some(T::TextIOWrapper),
        None,
        "writelines",
        builtinsmod::stream_writelines
    );
    patch!(
        None,
        Some("sys"),
        "setrecursionlimit",
        builtinsmod::sys_setrecursionlimit
    );
    patch!(
        None,
        Some("sys"),
        "getrecursionlimit",
        builtinsmod::sys_getrecursionlimit
    );
    patch!(None, Some("sys"), "exception", builtinsmod::sys_exception);
    patch!(None, Some("sys"), "exc_info", builtinsmod::sys_exc_info);
    patch!(
        None,
        Some("_mm"),
        "module_dict",
        builtinsmod::mm_module_dict
    );
    patch!(
        None,
        Some("_mm"),
        "exc_match_part",
        builtinsmod::mm_exc_match_part
    );
    patch!(
        None,
        Some("_mm"),
        "unicode_fields",
        builtinsmod::mm_unicode_fields
    );
    patch!(
        None,
        Some("_mm"),
        "unicode_str",
        builtinsmod::mm_unicode_str
    );
    patch!(None, Some("_mm"), "nest", builtinsmod::mm_nest);
    #[cfg(feature = "ast")]
    patch!(None, Some("ast"), "_parse", astmod::ast_parse);
    #[cfg(feature = "tokenize")]
    patch!(None, Some("tokenize"), "_tokens", tokmod::tokens);
    #[cfg(feature = "datetime")]
    patch!(None, Some("_mm"), "dt_iso", datetimemod::dt_iso);
    #[cfg(feature = "datetime")]
    patch!(None, Some("_mm"), "dt_ord", datetimemod::dt_ord);
    #[cfg(feature = "datetime")]
    patch!(None, Some("_mm"), "dt_ymd", datetimemod::dt_ymd);
    #[cfg(feature = "datetime")]
    patch!(None, Some("_mm"), "dt_strptime", datetimemod::dt_strptime);
    #[cfg(feature = "struct")]
    patch!(None, Some("struct"), "_calcsize", structmod::calcsize);
    #[cfg(feature = "struct")]
    patch!(None, Some("struct"), "_pack", structmod::pack);
    #[cfg(feature = "struct")]
    patch!(None, Some("struct"), "_calclen", structmod::calclen);
    #[cfg(feature = "struct")]
    patch!(None, Some("struct"), "_unpack", structmod::unpack);
    #[cfg(feature = "binascii")]
    patch!(None, Some("binascii"), "_b2a_base64", binascii::b2a_base64);
    #[cfg(feature = "binascii")]
    patch!(None, Some("binascii"), "_a2b_base64", binascii::a2b_base64);
    #[cfg(feature = "binascii")]
    patch!(None, Some("binascii"), "_hexlify", binascii::hexlify);
    #[cfg(feature = "binascii")]
    patch!(None, Some("binascii"), "_unhexlify", binascii::unhexlify);
    #[cfg(feature = "unicodedata")]
    patch!(None, Some("unicodedata"), "category", unicodedata::category);
    #[cfg(feature = "unicodedata")]
    patch!(
        None,
        Some("unicodedata"),
        "combining",
        unicodedata::combining
    );
    #[cfg(feature = "unicodedata")]
    patch!(
        None,
        Some("unicodedata"),
        "decomposition",
        unicodedata::decomposition
    );
    #[cfg(feature = "unicodedata")]
    patch!(None, Some("unicodedata"), "decimal", unicodedata::decimal);
    #[cfg(feature = "unicodedata")]
    patch!(None, Some("unicodedata"), "digit", unicodedata::digit);
    #[cfg(feature = "unicodedata")]
    patch!(None, Some("unicodedata"), "numeric", unicodedata::numeric);
    #[cfg(feature = "unicodedata")]
    patch!(None, Some("unicodedata"), "name", unicodedata::name);
    #[cfg(feature = "unicodedata")]
    patch!(None, Some("unicodedata"), "lookup", unicodedata::lookup);
    #[cfg(feature = "unicodedata")]
    patch!(
        None,
        Some("unicodedata"),
        "normalize",
        unicodedata::normalize
    );
    #[cfg(feature = "unicodedata")]
    patch!(
        None,
        Some("unicodedata"),
        "is_normalized",
        unicodedata::is_normalized
    );
    #[cfg(feature = "binascii")]
    patch!(None, Some("binascii"), "_crc32", binascii::crc32);
    #[cfg(feature = "binascii")]
    patch!(None, Some("binascii"), "_adler32", binascii::adler32);
    #[cfg(feature = "binascii")]
    patch!(None, Some("binascii"), "_crc_hqx", binascii::crc_hqx);
    #[cfg(feature = "hashlib")]
    patch!(None, Some("hashlib"), "_h_new", hashlib::h_new);
    #[cfg(feature = "hashlib")]
    patch!(None, Some("hashlib"), "_h_update", hashlib::h_update);
    #[cfg(feature = "hashlib")]
    patch!(None, Some("hashlib"), "_h_copy", hashlib::h_copy);
    #[cfg(feature = "hashlib")]
    patch!(None, Some("hashlib"), "_h_digest", hashlib::h_digest);
    #[cfg(feature = "hashlib")]
    patch!(None, Some("hashlib"), "_h_pbkdf2", hashlib::h_pbkdf2);
    #[cfg(feature = "random")]
    patch!(None, Some("random"), "_mt_new", random::mt_new);
    #[cfg(feature = "random")]
    patch!(None, Some("random"), "_mt_seed", random::mt_seed);
    #[cfg(feature = "random")]
    patch!(None, Some("random"), "_mt_chunk", random::mt_chunk);
    #[cfg(feature = "random")]
    patch!(None, Some("random"), "_mt_random", random::mt_random);
    #[cfg(feature = "random")]
    patch!(None, Some("random"), "_mt_bits", random::mt_bits);
    #[cfg(feature = "random")]
    patch!(None, Some("random"), "_mt_below", random::mt_below);
    #[cfg(feature = "random")]
    patch!(None, Some("random"), "_mt_getstate", random::mt_getstate);
    #[cfg(feature = "random")]
    patch!(None, Some("random"), "_mt_setstate", random::mt_setstate);
    #[cfg(feature = "re")]
    patch!(None, Some("re"), "_exec", re::re_exec);
    #[cfg(feature = "re")]
    patch!(None, Some("re"), "_pack", re::re_pack);
    #[cfg(feature = "re")]
    patch!(None, Some("re"), "_fold", re::re_fold);
    #[cfg(feature = "re")]
    patch!(None, Some("re"), "_match", re::re_match);
    #[cfg(feature = "re")]
    patch!(Some(T::Match), None, "group", re::match_group);
    #[cfg(feature = "re")]
    patch!(Some(T::Match), None, "__getitem__", re::match_getitem);
    #[cfg(feature = "re")]
    patch!(Some(T::Match), None, "groups", re::match_groups);
    #[cfg(feature = "re")]
    patch!(Some(T::Match), None, "groupdict", re::match_groupdict);
    #[cfg(feature = "re")]
    patch!(Some(T::Match), None, "start", re::match_start);
    #[cfg(feature = "re")]
    patch!(Some(T::Match), None, "end", re::match_end);
    #[cfg(feature = "re")]
    patch!(Some(T::Match), None, "span", re::match_span);
    #[cfg(feature = "re")]
    patch!(Some(T::Match), None, "expand", re::match_expand);
    #[cfg(feature = "re")]
    patch!(Some(T::Match), None, "__copy__", re::match_copy);
    #[cfg(feature = "re")]
    patch!(Some(T::Match), None, "__deepcopy__", re::match_copy);
    let mut i = 0;
    while i < NATIVE_COUNT {
        assert!(!COLD_MASK[i] || seen[i], "unpatched cold native slot");
        i += 1;
    }
    funcs
}

/// Cold reverse-edge hooks invoked from `mm-engine`.
static HOOKS: ColdHooks = ColdHooks {
    scan_float: numtext::scan_float,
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
