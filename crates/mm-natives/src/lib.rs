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
#[cfg(feature = "cmath")]
mod cmath;
#[cfg(feature = "datetime")]
mod datetimemod;
#[cfg(feature = "hashlib")]
mod hashlib;
mod libm;
mod math;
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

#[cfg(feature = "re")]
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
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "acos"),
        cmath::c_acos_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "acosh"),
        cmath::c_acosh_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "asin"),
        cmath::c_asin_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "asinh"),
        cmath::c_asinh_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "atan"),
        cmath::c_atan_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "atanh"),
        cmath::c_atanh_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "cos"),
        cmath::c_cos_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "cosh"),
        cmath::c_cosh_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "exp"),
        cmath::c_exp_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "log10"),
        cmath::c_log10_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "sin"),
        cmath::c_sin_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "sinh"),
        cmath::c_sinh_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "sqrt"),
        cmath::c_sqrt_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "tan"),
        cmath::c_tan_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "tanh"),
        cmath::c_tanh_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "phase"),
        cmath::c_phase,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "polar"),
        cmath::c_polar,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "isfinite"),
        cmath::c_isfinite,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "isinf"),
        cmath::c_isinf,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "isnan"),
        cmath::c_isnan,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "log"),
        cmath::c_log_,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "rect"),
        cmath::c_rect,
    );
    #[cfg(feature = "cmath")]
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("cmath"), "isclose"),
        cmath::c_isclose,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "exp"),
        math::m_exp,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "expm1"),
        math::m_expm1,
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
        mm_engine::native_index(None, Some("math"), "sinh"),
        math::m_sinh,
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
        mm_engine::native_index(None, Some("math"), "tanh"),
        math::m_tanh,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "asinh"),
        math::m_asinh,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "erf"),
        math::m_erf,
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
        mm_engine::native_index(None, Some("math"), "cbrt"),
        math::m_cbrt,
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
        mm_engine::native_index(None, Some("math"), "acosh"),
        math::m_acosh,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "atanh"),
        math::m_atanh,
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
        mm_engine::native_index(None, Some("math"), "log1p"),
        math::m_log1p,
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
        mm_engine::native_index(None, Some("math"), "gamma"),
        math::m_gamma,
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
        mm_engine::native_index(None, Some("math"), "ulp"),
        math::m_ulp,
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
        mm_engine::native_index(None, Some("math"), "remainder"),
        math::m_remainder,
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
        mm_engine::native_index(None, Some("math"), "fma"),
        math::m_fma,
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
        mm_engine::native_index(None, Some("math"), "nextafter"),
        math::m_nextafter,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "comb"),
        math::m_comb,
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
        mm_engine::native_index(None, Some("math"), "perm"),
        math::m_perm,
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
        mm_engine::native_index(None, Some("math"), "dist"),
        math::m_dist,
    );
    patch(
        &mut funcs,
        &mut seen,
        mm_engine::native_index(None, Some("math"), "isclose"),
        math::m_isclose,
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
    hypot2: libm::hypot,
    c_pow: libm::c_pow,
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
    #[cfg(feature = "unicodedata")]
    ucd_name: unicodedata::name_of,
    #[cfg(feature = "binascii")]
    crc_feed: binascii::crc_feed,
    #[cfg(feature = "binascii")]
    crc_end: binascii::crc_end,
    #[cfg(feature = "binascii")]
    b64_feed: binascii::b64_feed,
    #[cfg(feature = "hashlib")]
    hash_feed: hashlib::feed,
    #[cfg(feature = "hashlib")]
    hash_squeeze: hashlib::job_squeeze,
    #[cfg(feature = "struct")]
    struct_job: structmod::struct_job_hook,
    #[cfg(feature = "struct")]
    struct_job_ok: structmod::job_ok,
};

/// The complete native bundle to pass into `mm_engine::VmConfig::natives` and
/// `mm_engine::Vm::read_snapshot`.
pub static BUNDLE: NativeBundle = NativeBundle {
    funcs: &FUNCS,
    hooks: &HOOKS,
};
