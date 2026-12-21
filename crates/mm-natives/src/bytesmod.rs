//! Cold `bytes` / `bytearray` methods, codecs (`str.encode`, `bytes.decode`),
//! and cold chunked byte jobs compiled at `opt-level = "z"`.

use alloc::format;
use mm_core::Value;
use mm_engine::bytes::{
    Feed, Hit, Job, NO_AFFIX_WINDOW, Out, Part, R_BYTEARRAY, R_BYTES, R_STR, S_POS, W_A, W_C, W_CH,
    W_END, W_I, W_I0, W_O, W_PASS, W_S, affix_window, cut, escaped_char, found, job, opt, pred,
    run_len_set, search_bound, seek, seek_init, split_run, tuple_affix,
};
use mm_engine::types::{T, ty};
use mm_engine::vm::{CallArgs, Raised, Vm, exc_slot};

/// A codec name, normalised as CPython's lookup does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
    Utf8,
    /// `utf-8-sig`: a BOM written on encode, skipped on decode.
    Utf8Sig,
    Ascii,
    Latin1,
    /// UTF-16: `be` for big-endian, `bom` for the bare name (a BOM written
    /// on encode, read on decode).
    Utf16 {
        be: bool,
        bom: bool,
    },
}

impl Codec {
    fn name(self) -> &'static str {
        match self {
            Codec::Utf8 | Codec::Utf8Sig => "utf-8",
            Codec::Ascii => "ascii",
            Codec::Latin1 => "latin-1",
            Codec::Utf16 { be: false, .. } => "utf-16-le",
            Codec::Utf16 { be: true, .. } => "utf-16-be",
        }
    }

    /// The codec and BOM length a decode of `data` uses: the bare UTF-16
    /// name reads a BOM of either order.
    fn with_bom(self, data: &[u8]) -> (Self, usize) {
        match self {
            Codec::Utf16 { bom: true, .. } if data.starts_with(&[0xFE, 0xFF]) => (
                Codec::Utf16 {
                    be: true,
                    bom: true,
                },
                2,
            ),
            Codec::Utf16 { bom: true, .. } if data.starts_with(&[0xFF, 0xFE]) => (self, 2),
            Codec::Utf8Sig => (Codec::Utf8, if data.starts_with(BOM_UTF8) { 3 } else { 0 }),
            c => (c, 0),
        }
    }

    /// Lengths of the next valid prefix and invalid run, with its error reason.
    fn decode_run(self, data: &[u8]) -> (usize, usize, &'static str) {
        match self {
            Self::Latin1 | Self::Utf16 { .. } => (data.len(), 0, ""),
            Self::Ascii => match data.iter().position(|&b| b >= 0x80) {
                None => (data.len(), 0, ""),
                Some(k) => (k, 1, "ordinal not in range(128)"),
            },
            Self::Utf8 | Self::Utf8Sig => match core::str::from_utf8(data) {
                Ok(_) => (data.len(), 0, ""),
                Err(e) => {
                    let at = e.valid_up_to();
                    let (bad, reason) = match e.error_len() {
                        Some(n) => (
                            n,
                            if matches!(data[at], 0x80..=0xC1 | 0xF5..=0xFF) {
                                "invalid start byte"
                            } else {
                                "invalid continuation byte"
                            },
                        ),
                        None => (data.len() - at, "unexpected end of data"),
                    };
                    (at, bad, reason)
                }
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Errors {
    Strict,
    SurrogateEscape,
    SurrogatePass,
    Replace,
    Ignore,
    BackslashReplace,
    XmlCharRefReplace,
    NameReplace,
    Unknown,
}

impl Errors {
    // Resolve once, but reject an unknown name only if conversion needs it.
    fn named(name: &str) -> Self {
        match name {
            "strict" => Self::Strict,
            "surrogateescape" => Self::SurrogateEscape,
            "surrogatepass" => Self::SurrogatePass,
            "replace" => Self::Replace,
            "ignore" => Self::Ignore,
            "backslashreplace" => Self::BackslashReplace,
            "xmlcharrefreplace" => Self::XmlCharRefReplace,
            "namereplace" => Self::NameReplace,
            _ => Self::Unknown,
        }
    }
}

/// `namereplace`'s `\N{NAME}`, or the `backslashreplace` escape of a
/// character without a name.
#[cfg(feature = "unicodedata")]
fn name_escape(ch: char) -> alloc::string::String {
    crate::unicodedata::name_of(u32::from(ch))
        .map_or_else(|| escaped_char(ch), |n| format!("\\N{{{n}}}"))
}

/// The shortest codec name the prelude normalizes (`_codec_long`).
const LONG_NAME: usize = 1 << 16;

/// The codec `name` names, after CPython's normalization (lower case, runs
/// of punctuation other than `.` as one `_`, `encodings.aliases`).
fn codec(name: &str) -> Option<Codec> {
    let mut buf = [0u8; 24];
    let mut len = 0;
    let mut punct = false;
    for c in name.chars() {
        if c.is_alphanumeric() || c == '.' {
            if punct && len > 0 {
                *buf.get_mut(len)? = b'_';
                len += 1;
            }
            if c.is_ascii() {
                *buf.get_mut(len)? = (c as u8).to_ascii_lowercase();
                len += 1;
            }
            punct = false;
        } else {
            punct = true;
        }
    }
    let n = &mut buf[..len];
    if let Some(c) = codec_alias(n, false) {
        return Some(c);
    }
    // The second try matches aliases only, not module names (`utf.8`).
    for b in n.iter_mut() {
        if *b == b'.' {
            *b = b'_';
        }
    }
    codec_alias(n, true)
}

/// Normalized names and aliases of each codec, in `CODECS` order, one
/// space-separated group per codec (a table: a `match` costs code size).
const ALIASES: &str = "utf_8 utf8 u8 utf cp65001 utf8_ucs2 utf8_ucs4|\
ascii us_ascii 646 us ansi_x3.4_1968 ansi_x3.4_1986 ansi_x3_4_1968 cp367 csascii ibm367 \
iso646_us iso_646.irv_1991 iso_ir_6|\
latin_1 latin1 iso8859_1 8859 cp819 l1 latin csisolatin1 ibm819 iso8859 iso_8859_1 \
iso_8859_1_1987 iso_ir_100|\
utf_16 utf16 u16|utf_16_le utf_16le unicodelittleunmarked|utf_16_be utf_16be unicodebigunmarked|\
utf_8_sig";

const BOM_UTF8: &[u8] = b"\xef\xbb\xbf";

const CODECS: [Codec; 7] = [
    Codec::Utf8,
    Codec::Ascii,
    Codec::Latin1,
    Codec::Utf16 {
        be: false,
        bom: true,
    },
    Codec::Utf16 {
        be: false,
        bom: false,
    },
    Codec::Utf16 {
        be: true,
        bom: false,
    },
    Codec::Utf8Sig,
];

/// The codec a normalized name or alias names; `aliases_only` skips each
/// group's first entry, the module name.
fn codec_alias(n: &[u8], aliases_only: bool) -> Option<Codec> {
    ALIASES.split('|').zip(CODECS).find_map(|(group, c)| {
        group
            .split(' ')
            .skip(usize::from(aliases_only))
            .any(|a| a.as_bytes() == n)
            .then_some(c)
    })
}

/// The next step of a UTF-16 decode at `i`: `Ok((char, len))` or
/// `Err((bad_len, reason))`.
fn wide_step(data: &[u8], i: usize, c: Codec) -> Result<(char, usize), (usize, &'static str)> {
    let rest = &data[i..];
    match c {
        Codec::Utf16 { be, .. } => {
            let unit = |k: usize| {
                let b = [rest[k], rest[k + 1]];
                u32::from(if be {
                    u16::from_be_bytes(b)
                } else {
                    u16::from_le_bytes(b)
                })
            };
            if rest.len() < 2 {
                return Err((rest.len(), "truncated data"));
            }
            let u = unit(0);
            if !(0xD800..0xE000).contains(&u) {
                return Ok((char::from_u32(u).unwrap_or('\u{fffd}'), 2));
            }
            if u >= 0xDC00 {
                return Err((2, "illegal encoding"));
            }
            if rest.len() < 4 {
                return Err((rest.len(), "unexpected end of data"));
            }
            let lo = unit(2);
            if !(0xDC00..0xE000).contains(&lo) {
                return Err((2, "illegal UTF-16 surrogate"));
            }
            let cp = 0x10000 + ((u - 0xD800) << 10) + (lo - 0xDC00);
            Ok((char::from_u32(cp).unwrap_or('\u{fffd}'), 4))
        }
        _ => Err((rest.len(), "")),
    }
}

const DIGITS: &[u8; 16] = b"0123456789abcdef";

fn codec_word(c: Codec) -> u64 {
    let (k, be, bom) = match c {
        Codec::Utf8 => (0, false, false),
        Codec::Utf8Sig => (1, false, false),
        Codec::Ascii => (2, false, false),
        Codec::Latin1 => (3, false, false),
        Codec::Utf16 { be, bom } => (4, be, bom),
    };
    k | u64::from(be) << 8 | u64::from(bom) << 9
}

fn word_codec(w: u64) -> Codec {
    let (be, bom) = (w & 1 << 8 != 0, w & 1 << 9 != 0);
    match w & 0xff {
        1 => Codec::Utf8Sig,
        2 => Codec::Ascii,
        3 => Codec::Latin1,
        4 => Codec::Utf16 { be, bom },
        _ => Codec::Utf8,
    }
}

const HANDLERS: [Errors; 9] = [
    Errors::Strict,
    Errors::SurrogateEscape,
    Errors::SurrogatePass,
    Errors::Replace,
    Errors::Ignore,
    Errors::BackslashReplace,
    Errors::XmlCharRefReplace,
    Errors::NameReplace,
    Errors::Unknown,
];

fn word_errors(w: u64) -> Errors {
    HANDLERS
        .get(usize::try_from(w).unwrap_or(usize::MAX))
        .copied()
        .unwrap_or(Errors::Unknown)
}

fn errors_word(vm: &Vm, errors: Value) -> u64 {
    let e = Errors::named(if Vm::is_str(errors) {
        vm.str_ref(errors)
    } else {
        "strict"
    });
    HANDLERS.iter().position(|&h| h == e).unwrap_or(8) as u64
}

fn codec_long(
    vm: &mut Vm,
    name: Value,
    source: Value,
    errors: Value,
    ba: Value,
) -> Result<Value, Raised> {
    let errors = if errors == Value::UNDEFINED {
        Value::NONE
    } else {
        errors
    };
    let args = alloc::vec![name, source, errors, ba];
    vm.prelude_request("_codec_long", args, mm_engine::cont::Cont::None)
}

fn codec_lookup_error(vm: &mut Vm, name: Value, encoding: bool) -> Raised {
    let (prefix, suffix) = if encoding {
        ("unknown encoding: ", "")
    } else {
        ("unknown error handler name '", "'")
    };
    let len = vm
        .str_bytes(name)
        .len()
        .saturating_add(prefix.len() + suffix.len());
    match vm.build_text(len, |vm, out| {
        out.push_str(prefix);
        vm.sbuf_push(out, name);
        out.push_str(suffix);
        Ok(())
    }) {
        Ok(message) => vm.err_value(T::LookupError, message),
        Err(raised) => raised,
    }
}

fn codec_arg(vm: &mut Vm, v: Value, func: &str, name: &str) -> Result<Value, Raised> {
    if v == Value::UNDEFINED || Vm::is_str(v) {
        return Ok(v);
    }
    let tn = if v == Value::NONE {
        "None"
    } else {
        vm.type_name(v)
    };
    let msg = format!("{func}() argument '{name}' must be str, not {tn}");
    Err(vm.err(T::TypeError, &msg))
}

/// Encodes a string value with `enc`/`errors`; validates `enc`/`errors` as `str`
/// under method name `func`. The result is a `bytearray` when `ba`.
fn encode_str(
    vm: &mut Vm,
    source: Value,
    enc: Value,
    errors: Value,
    ba: bool,
    func: &str,
) -> Result<Value, Raised> {
    let enc = codec_arg(vm, enc, func, "encoding")?;
    let errors = codec_arg(vm, errors, func, "errors")?;
    let res = if ba { R_BYTEARRAY } else { R_BYTES };
    if Vm::is_str(enc) && vm.str_bytes(enc).len() >= LONG_NAME {
        return codec_long(vm, enc, source, errors, Value::from_bool(ba));
    }
    let Some(c) = codec(if Vm::is_str(enc) {
        vm.str_ref(enc)
    } else {
        "utf-8"
    }) else {
        return Err(codec_lookup_error(vm, enc, true));
    };
    let limit: u64 = match c {
        Codec::Utf8 => {
            let n = vm.str_bytes(source).len();
            let j = vm.job_fixed(job::REPEAT, source, 0, 0, res, n)?;
            return vm.job_run(j);
        }
        Codec::Utf8Sig => {
            let n = vm.str_bytes(source).len().saturating_add(3);
            let parts = [Part::Lit(BOM_UTF8), Part::Copy(source, 0, n - 3)];
            return vm.build_kind(ba, n, &parts);
        }
        Codec::Ascii => 0x80,
        Codec::Latin1 => 0x100,
        Codec::Utf16 { .. } => 0x11_0000,
    };
    let n = vm.str_bytes(source).len();
    if n == 0 {
        let bom: &[u8] = if matches!(c, Codec::Utf16 { bom: true, .. }) {
            &[0xFF, 0xFE]
        } else {
            &[]
        };
        return vm.new_kind(ba, bom);
    }
    let mut j = Job::new(job::ENCODE, source, 0, n, res);
    j.w[W_A] = codec_word(c);
    j.w[W_A + 1] = errors_word(vm, errors);
    j.w[W_A + 2] = limit;
    j.v[3] = errors;
    vm.job_run(j)
}

/// Decodes a bytes value with `enc`/`errors`.
pub(crate) fn decode_bytes_hook(
    vm: &mut Vm,
    source: Value,
    enc: Value,
    errors: Value,
) -> Result<Value, Raised> {
    if Vm::is_str(enc) && vm.str_bytes(enc).len() >= LONG_NAME {
        return codec_long(vm, enc, source, errors, Value::NONE);
    }
    let Some(c) = codec(if Vm::is_str(enc) {
        vm.str_ref(enc)
    } else {
        "utf-8"
    }) else {
        return Err(codec_lookup_error(vm, enc, true));
    };
    let data = vm.bytes_data(source);
    let n = data.len();
    let sig = c == Codec::Utf8Sig;
    let (c, skip) = c.with_bom(data);
    let mut j = Job::new(job::DECODE, source, skip, n, R_STR);
    j.w[W_A] = codec_word(c);
    j.w[W_A + 1] = errors_word(vm, errors);
    // utf-8-sig reports positions after its BOM, as CPython's.
    j.w[W_A + 2] = if sig { skip as u64 } else { 0 };
    j.v[3] = errors;
    vm.job_run(j)
}

// ----------------------------------------------------------- constructor

/// `bytes(source, encoding, errors)`.
pub(crate) fn bi_bytes(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    construct(vm, &a, false)
}

/// `bytearray(source, encoding, errors)`.
pub(crate) fn bi_bytearray(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    construct(vm, &a, true)
}

/// Both constructors; `ba` makes a `bytearray`.
fn construct(vm: &mut Vm, a: &CallArgs, ba: bool) -> Result<Value, Raised> {
    let a = *a;
    let name = if ba { "bytearray" } else { "bytes" };
    let src = vm.arg_o(&a, 0);
    let (enc, errs) = (vm.arg_o(&a, 1), vm.arg_o(&a, 2));
    if src == Value::UNDEFINED {
        if enc != Value::UNDEFINED {
            return Err(vm.err(T::TypeError, "encoding without a string argument"));
        }
        if errs != Value::UNDEFINED {
            return Err(vm.err(T::TypeError, "errors without a string argument"));
        }
        return vm.new_kind(ba, &[]);
    }
    if Vm::is_str(src) {
        if enc == Value::UNDEFINED {
            return Err(vm.err(T::TypeError, "string argument without an encoding"));
        }
        return encode_str(vm, src, enc, errs, ba, name);
    }
    if enc != Value::UNDEFINED {
        return Err(vm.err(T::TypeError, "encoding without a string argument"));
    }
    if errs != Value::UNDEFINED {
        return Err(vm.err(T::TypeError, "errors without a string argument"));
    }
    if Vm::is_bytes(src) && !ba {
        return Ok(src);
    }
    if !ba && vm.has_bytes_method(src) {
        return Err(vm.need_py());
    }
    if Vm::is_bytes_like(src) {
        return vm.bytes_copy(src, ba);
    }
    // An int subclass (IntEnum) without its own `__index__`: a count.
    let src = match vm.backing(src) {
        Some(b) if Vm::is_intlike(b) && vm.uflags(src) & mm_engine::class::f::INDEX == 0 => b,
        _ => src,
    };
    if Vm::is_intlike(src) {
        return vm.zero_bytes(src, ba);
    }
    if src.is_float() {
        let msg = format!("cannot convert 'float' object to {name}");
        return Err(vm.err(T::TypeError, &msg));
    }
    if vm.user_class(src).is_some() {
        return Err(vm.need_py());
    }
    if Vm::ints_in_place(src) {
        let res = if ba { R_BYTEARRAY } else { R_BYTES };
        return vm.ints_job(src, res, Value::NONE);
    }
    if vm.is_iterator(src) {
        // Pulled an item at a time in the prelude (`_pulled`), so a bad
        // one leaves the rest in the iterator, as in CPython.
        return Err(vm.need_py());
    }
    let items = match vm.collect(src) {
        Ok(items) => items,
        Err(e) => {
            if vm.exc_type(vm.exec.exc) == T::TypeError && !vm.exec.slow {
                let msg = format!("cannot convert '{}' object to {name}", vm.type_name(src));
                return Err(vm.err(T::TypeError, &msg));
            }
            return Err(e);
        }
    };
    let (_charge, out) = vm.ints_to_bytes(&items, ba)?;
    vm.new_kind(ba, &out)
}

// ---------------------------------------------------------------- methods

fn this_value(vm: &mut Vm, a: &CallArgs, name: &str) -> Result<Value, Raised> {
    let s = vm.arg_o(a, 0);
    if !Vm::is_bytes_like(s) {
        let msg = format!(
            "descriptor '{name}' for 'bytes' objects doesn't apply to a '{}' object",
            vm.type_name(s)
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    Ok(s)
}

/// An optional argument CPython converts when given, None included
/// (a count, a tab size, `hex`'s separator and group size).
fn given(v: Value) -> Option<Value> {
    (v != Value::UNDEFINED).then_some(v)
}

/// CPython's `ADJUST_INDICES` for optional `start`/`end` arguments.
fn window(vm: &mut Vm, len: usize, start: Value, end: Value) -> Result<(i64, i64), Raised> {
    let n = i64::try_from(len).unwrap_or(i64::MAX);
    let get = search_bound;
    let mut st = get(vm, start, 0)?;
    let mut en = get(vm, end, n)?;
    if en > n {
        en = n;
    } else if en < 0 {
        en = (en + n).max(0);
    }
    if st < 0 {
        st = (st + n).max(0);
    }
    Ok((st, en))
}

/// The needle of find/count/index: bytes or an int byte.
fn needle(vm: &mut Vm, v: Value) -> Result<Value, Raised> {
    let v = vm.int_unbx(v);
    if Vm::is_bytes_like(v) {
        return Ok(v);
    }
    if Vm::is_intlike(v) {
        return Ok(Value::int(i64::from(vm.byte_value(v)?)).unwrap_or(Value::NONE));
    }
    let msg = format!(
        "argument should be integer or bytes-like object, not '{}'",
        vm.type_name(v)
    );
    Err(vm.err(T::TypeError, &msg))
}

/// A `find`-family search (`mode`, a [`found`] word) or `count` of the
/// needle in the window, a step at a time over long data.
fn search(vm: &mut Vm, a: &CallArgs, name: &str, mode: u64, rev: bool) -> Result<Value, Raised> {
    let s = this_value(vm, a, name)?;
    let len = vm.bytes_data(s).len();
    // CPython converts the bounds before checking the needle (`count`
    // after).
    let count = mode == found::COUNT;
    let sub = if count {
        needle(vm, vm.arg_o(a, 1))?
    } else {
        Value::NONE
    };
    let (st, en) = window(vm, len, vm.arg_o(a, 2), vm.arg_o(a, 3))?;
    let sub = if count {
        sub
    } else {
        needle(vm, vm.arg_o(a, 1))?
    };
    let m = vm.bytes_like(sub).map_or(1, <[u8]>::len) as i64;
    let n = len as i64;
    if count && (st > n || en < st) {
        return vm.new_int(0);
    }
    if count && m == 0 {
        return vm.new_int(en - st + 1);
    }
    if st > n || en - st < m {
        return if count {
            vm.new_int(0)
        } else {
            found(vm, None, mode == found::INDEX)
        };
    }
    let (st, en) = (st as usize, en as usize);
    if m == 0 {
        return vm.new_int(if rev { en } else { st } as i64);
    }
    let mut j = Job::new(job::FIND, s, st, en, 0);
    (j.w[W_A], j.w[W_A + 1]) = (mode, u64::from(rev));
    if Vm::is_bytes_like(sub) {
        j.v[1] = sub;
    } else {
        j.w[W_A + 2] = sub.as_int().unwrap_or(0) as u64;
    }
    seek_init(&mut j.w[W_S..], en - st);
    vm.job_run(j)
}

pub(crate) fn find(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    search(vm, &a, "find", found::FIND, false)
}

fn affix(vm: &mut Vm, a: &CallArgs, name: &str, prefix: bool) -> Result<Value, Raised> {
    let s = this_value(vm, a, name)?;
    let pat = vm.arg_o(a, 1);
    let len = vm.bytes_data(s).len();
    let (st, en) = window(vm, len, vm.arg_o(a, 2), vm.arg_o(a, 3))?;
    let window = if st > en {
        NO_AFFIX_WINDOW
    } else {
        (st as usize, en as usize)
    };
    let p = vm.unbx(pat);
    if p.is_obj_kind(ty::TUPLE as u8) {
        return tuple_affix(vm, s, p, window, prefix);
    }
    let Some(pb) = vm.bytes_like(p) else {
        vm.burn(1);
        let msg = format!(
            "{name} first arg must be bytes or a tuple of bytes, not {}",
            vm.type_name(pat)
        );
        return Err(vm.err(T::TypeError, &msg));
    };
    let units = 1 + pb.len() as u64 / 64;
    let hit = affix_window(vm.bytes_data(s).get(window.0..window.1), pb.len(), prefix)
        .is_some_and(|part| mm_core::bytes_eq(part, pb));
    vm.burn(units);
    Ok(Value::from_bool(hit))
}

pub(crate) fn startswith(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    affix(vm, &a, "startswith", true)
}

pub(crate) fn endswith(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    affix(vm, &a, "endswith", false)
}

fn maxsplit(vm: &mut Vm, v: Value) -> Result<i64, Raised> {
    match given(v) {
        None => Ok(-1),
        Some(x) => vm.int_arg(x, "maxsplit"),
    }
}

fn split_impl(vm: &mut Vm, a: &CallArgs, name: &str, rev: bool) -> Result<Value, Raised> {
    let source = this_value(vm, a, name)?;
    let max = maxsplit(vm, vm.arg_o(a, 2))?;
    let len = vm.bytes_data(source).len();
    let mut j = Job::new(job::SPLIT, source, 0, len, 0);
    j.w[W_A + 1] = u64::from(rev);
    j.w[W_A + 2] = if max < 0 { u64::MAX } else { max as u64 };
    if let Some(sep) = opt(vm.arg_o(a, 1)) {
        let sep = vm.need_bytes(sep)?;
        if vm.bytes_data(sep).is_empty() {
            return Err(vm.err(T::ValueError, "empty separator"));
        }
        (j.w[W_A], j.v[1]) = (cut::SEP, sep);
    } else {
        j.w[W_A] = cut::SPACE;
    }
    seek_init(&mut j.w[W_S..], len);
    vm.job_run(j)
}

pub(crate) fn split(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    split_impl(vm, &a, "split", false)
}

pub(crate) fn rfind(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    search(vm, &a, "rfind", found::FIND, true)
}

pub(crate) fn index(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    search(vm, &a, "index", found::INDEX, false)
}

pub(crate) fn count(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    search(vm, &a, "count", found::COUNT, false)
}

pub(crate) fn rsplit(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    split_impl(vm, &a, "rsplit", true)
}

const JOIN_BIG: u64 = 4 * mm_engine::nstep::STEP_WORK;

pub(crate) fn join(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let sep = this_value(vm, &a, "join")?;
    let it = vm.arg_o(&a, 1);
    // A long list or tuple of bytes-likes is read in place and joined a
    // step at a time, as a str join is.
    if let Some(n) = vm.seq_items_len(it)
        && (4 * n) as u64 >= JOIN_BIG
    {
        let all = vm.all_bytes_like(it);
        vm.burn(n as u64 / 8);
        if all {
            return vm.vm_join_bytes(sep, it);
        }
    }
    let items = match vm.collect(it) {
        Ok(items) => items,
        Err(e) => {
            if vm.exec.slow || vm.exc_type(vm.exec.exc) != T::TypeError {
                return Err(e);
            }
            return Err(vm.err(T::TypeError, "can only join an iterable"));
        }
    };
    let mut len = vm
        .bytes_data(sep)
        .len()
        .saturating_mul(items.len().saturating_sub(1));
    for (i, x) in items.iter().enumerate() {
        if !Vm::is_bytes_like(*x) {
            let msg = format!(
                "sequence item {i}: expected a bytes-like object, {} found",
                vm.type_name(*x)
            );
            return Err(vm.err(T::TypeError, &msg));
        }
        len = len.saturating_add(vm.bytes_data(*x).len());
    }
    if (len / 64 + 4 * items.len()) as u64 >= JOIN_BIG {
        let items = vm.alloc_tuple(&items)?;
        return vm.vm_join_bytes(sep, items);
    }
    // Built in place: the result's block, zeros, then each part copied in.
    let result = vm.build_like(sep, len, &[])?;
    let (Some(out), seps) = (vm.data_block(result), vm.data_block(sep)) else {
        return Ok(result);
    };
    let sl = vm.bytes_data(sep).len();
    let mut o = 0;
    for (i, &x) in items.iter().enumerate() {
        if i > 0 && sl > 0 {
            if let Some(sb) = seps {
                let res = vm.heap.copy_bytes(sb, 0, out, o, sl);
                vm.hx(res)?;
            }
            o += sl;
        }
        let n = vm.bytes_data(x).len();
        if let Some(xb) = vm.data_block(x)
            && n > 0
        {
            let res = vm.heap.copy_bytes(xb, 0, out, o, n);
            vm.hx(res)?;
        }
        o += n;
    }
    vm.burn(len as u64 / 64);
    Ok(result)
}

#[cfg_attr(all(mm_shipped, not(target_arch = "wasm32")), optimize(speed))]
fn byte_set(bytes: &[u8]) -> [u64; 4] {
    let mut bits = [0u64; 4];
    #[cfg(not(target_arch = "wasm32"))]
    if bytes.len() > 256 {
        let mut seen = [0u8; 256];
        let (chunks, rest) = bytes.as_chunks::<16>();
        for &[
            c0,
            c1,
            c2,
            c3,
            c4,
            c5,
            c6,
            c7,
            c8,
            c9,
            c10,
            c11,
            c12,
            c13,
            c14,
            c15,
        ] in chunks
        {
            seen[usize::from(c0)] = 1;
            seen[usize::from(c1)] = 1;
            seen[usize::from(c2)] = 1;
            seen[usize::from(c3)] = 1;
            seen[usize::from(c4)] = 1;
            seen[usize::from(c5)] = 1;
            seen[usize::from(c6)] = 1;
            seen[usize::from(c7)] = 1;
            seen[usize::from(c8)] = 1;
            seen[usize::from(c9)] = 1;
            seen[usize::from(c10)] = 1;
            seen[usize::from(c11)] = 1;
            seen[usize::from(c12)] = 1;
            seen[usize::from(c13)] = 1;
            seen[usize::from(c14)] = 1;
            seen[usize::from(c15)] = 1;
        }
        for &c in rest {
            seen[usize::from(c)] = 1;
        }
        for (word, group) in bits.iter_mut().zip(seen.as_chunks::<64>().0) {
            for (i, &byte) in group.iter().enumerate() {
                *word |= u64::from(byte) << i;
            }
        }
        return bits;
    }
    for &c in bytes {
        bits[usize::from(c >> 6)] |= 1 << (c & 63);
    }
    bits
}

fn strip_impl(
    vm: &mut Vm,
    a: &CallArgs,
    name: &str,
    left: bool,
    right: bool,
) -> Result<Value, Raised> {
    let source = this_value(vm, a, name)?;
    let set = match opt(vm.arg_o(a, 1)) {
        None => None,
        Some(c) => Some(vm.need_bytes(c)?),
    };
    let set = set.map_or(&b" \t\n\r\x0b\x0c"[..], |v| vm.bytes_data(v));
    let m = set.len();
    let bits = byte_set(set);
    vm.burn_bytes(m);
    let n = vm.bytes_data(source).len();
    let mut j = Job::new(job::STRIP, source, 0, n, 0);
    j.w[W_A..W_A + 4].copy_from_slice(&bits);
    j.w[W_C] = u64::from(left) | u64::from(right) << 1;
    vm.job_run(j)
}

pub(crate) fn strip(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    strip_impl(vm, &a, "strip", true, true)
}

pub(crate) fn lstrip(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    strip_impl(vm, &a, "lstrip", true, false)
}

pub(crate) fn rstrip(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    strip_impl(vm, &a, "rstrip", false, true)
}

pub(crate) fn replace(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let source = this_value(vm, &a, "replace")?;
    let old = vm.need_bytes(vm.arg_o(&a, 1))?;
    let new = vm.need_bytes(vm.arg_o(&a, 2))?;
    let count = match given(vm.arg_o(&a, 3)) {
        None => -1,
        Some(c) => vm.int_arg(c, "count")?,
    };
    let n = vm.bytes_data(source).len();
    let res = if Vm::is_bytearray(source) {
        R_BYTEARRAY
    } else {
        R_BYTES
    };
    let mut j = Job::new(job::REPLACE, source, 0, n, res);
    j.v[1] = old;
    j.v[3] = new;
    j.w[W_A] = if count < 0 { u64::MAX } else { count as u64 };
    seek_init(&mut j.w[W_S..], n);
    vm.job_run(j)
}

fn map_bytes(vm: &mut Vm, a: &CallArgs, name: &str, how: u64) -> Result<Value, Raised> {
    let s = this_value(vm, a, name)?;
    let n = vm.bytes_data(s).len();
    let res = if Vm::is_bytearray(s) {
        R_BYTEARRAY
    } else {
        R_BYTES
    };
    let mut j = vm.job_fixed(job::MAP, s, 0, n, res, n)?;
    j.w[W_A] = how;
    vm.job_run(j)
}

pub(crate) fn upper(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    map_bytes(vm, &a, "upper", 0)
}

pub(crate) fn lower(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    map_bytes(vm, &a, "lower", 1)
}

fn pred_call(vm: &mut Vm, a: &CallArgs, name: &str, p: u64) -> Result<Value, Raised> {
    let s = this_value(vm, a, name)?;
    let n = vm.bytes_data(s).len();
    if n == 0 {
        return Ok(Value::from_bool(p == pred::ASCII));
    }
    let mut j = Job::new(job::PRED, s, 0, n, 0);
    j.w[W_A] = p;
    vm.job_run(j)
}

pub(crate) fn isascii(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    pred_call(vm, &a, "isascii", pred::ASCII)
}

pub(crate) fn isalpha(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    pred_call(vm, &a, "isalpha", pred::ALPHA)
}

pub(crate) fn isalnum(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    pred_call(vm, &a, "isalnum", pred::ALNUM)
}

pub(crate) fn isdigit(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    pred_call(vm, &a, "isdigit", pred::DIGIT)
}

fn fill_arg(vm: &mut Vm, v: Value, name: &str) -> Result<u8, Raised> {
    if v == Value::UNDEFINED {
        return Ok(b' ');
    }
    match vm.bytes_like(v) {
        Some(b) if b.len() == 1 => Ok(b[0]),
        Some(b) => {
            let msg = format!(
                "{name}(): argument 2 must be a byte string of length 1, not a bytes object of length {}",
                b.len()
            );
            Err(vm.err(T::TypeError, &msg))
        }
        None => {
            let tn = if v == Value::NONE {
                "None"
            } else {
                vm.type_name(v)
            };
            let msg = format!("{name}() argument 2 must be a byte string of length 1, not {tn}");
            Err(vm.err(T::TypeError, &msg))
        }
    }
}

pub(crate) fn ljust(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = this_value(vm, &a, "ljust")?;
    let w = vm.int_arg(vm.arg_o(&a, 1), "width")?;
    let fill = fill_arg(vm, vm.arg_o(&a, 2), "ljust")?;
    let w = usize::try_from(w.max(0)).unwrap_or(usize::MAX);
    let len = vm.bytes_data(s).len();
    if w <= len {
        return vm.bytes_slice(s, 0, len);
    }
    if w > (1 << 30) || !vm.heap.would_fit(w as u64) {
        return Err(vm.err(T::MemoryError, ""));
    }
    let parts = [Part::Copy(s, 0, len), Part::Fill(fill, w - len)];
    vm.build_like(s, w, &parts)
}

fn partition_impl(vm: &mut Vm, a: &CallArgs, name: &str, rev: bool) -> Result<Value, Raised> {
    let source = this_value(vm, a, name)?;
    let sep = vm.need_bytes(vm.arg_o(a, 1))?;
    if vm.bytes_data(sep).is_empty() {
        return Err(vm.err(T::ValueError, "empty separator"));
    }
    let len = vm.bytes_data(source).len();
    let mut j = Job::new(job::FIND, source, 0, len, 0);
    (j.w[W_A], j.w[W_A + 1], j.v[1]) = (found::PARTITION, u64::from(rev), sep);
    seek_init(&mut j.w[W_S..], len);
    vm.job_run(j)
}

pub(crate) fn partition(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    partition_impl(vm, &a, "partition", false)
}

pub(crate) fn rpartition(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    partition_impl(vm, &a, "rpartition", true)
}

pub(crate) fn decode(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = this_value(vm, &a, "decode")?;
    let enc = codec_arg(vm, vm.arg_o(&a, 1), "decode", "encoding")?;
    let errs = codec_arg(vm, vm.arg_o(&a, 2), "decode", "errors")?;
    decode_bytes_hook(vm, s, enc, errs)
}

/// `str.encode(encoding, errors)`.
pub(crate) fn str_encode(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.arg_o(&a, 0);
    if !Vm::is_str(s) {
        let msg = format!(
            "descriptor 'encode' for 'str' objects doesn't apply to a '{}' object",
            vm.type_name(s)
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    encode_str(vm, s, vm.arg_o(&a, 1), vm.arg_o(&a, 2), false, "encode")
}

pub(crate) fn hex(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let source = this_value(vm, &a, "hex")?;
    let sep = vm.arg_o(&a, 1);
    let per = vm.arg_o(&a, 2);
    let sep: Option<char> = match given(sep) {
        None => None,
        Some(v) => {
            let pair = if Vm::is_str(v) {
                let mut chars = vm.str_ref(v).chars();
                (chars.next(), chars.next())
            } else if let Some(b) = vm.bytes_like(v) {
                (
                    b.first().copied().map(char::from),
                    b.get(1).copied().map(char::from),
                )
            } else {
                return Err(vm.no_len(v));
            };
            match pair {
                (Some(c), None) if c.is_ascii() => Some(c),
                (Some(_), None) => return Err(vm.err(T::ValueError, "sep must be ASCII.")),
                _ => return Err(vm.err(T::ValueError, "sep must be length 1.")),
            }
        }
    };
    let per: i64 = match given(per) {
        None => 1,
        Some(v) => {
            let v = vm.int_unbx(v);
            if !Vm::is_intlike(v) {
                return Err(vm.not_integer(v));
            }
            match vm.int_of_o(v).filter(|&i| i32::try_from(i).is_ok()) {
                Some(i) => i,
                None => {
                    return Err(
                        vm.err(T::OverflowError, "Python int too large to convert to C int")
                    );
                }
            }
        }
    };
    let group = usize::try_from(per.unsigned_abs())
        .unwrap_or(usize::MAX)
        .max(1);
    let len = vm.bytes_data(source).len();
    let separators = if sep.is_some() && per != 0 {
        len.saturating_sub(1) / group
    } else {
        0
    };
    let bytes = len.saturating_mul(2).saturating_add(separators);
    let mut j = vm.job_fixed(job::HEX, source, 0, len, R_STR, bytes)?;
    j.w[W_A] = sep.map_or(0, |c| c as u64 + 1);
    j.w[W_A + 1] = per as u64;
    j.w[W_A + 2] = group as u64;
    vm.job_run(j)
}

/// `bytes.fromhex(s)` (a class method: the receiver is the type).
pub(crate) fn fromhex(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let cls = vm.arg_o(&a, 0);
    if Vm::is_type(cls) && cls != vm.type_obj(T::bytes) {
        return Err(vm.need_py());
    }
    let v = vm.arg_o(&a, 1);
    if !Vm::is_str(v) && !Vm::is_bytes_like(v) {
        let msg = format!(
            "fromhex() argument must be str or bytes-like, not {}",
            vm.type_name(v)
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    let n = vm.job_data(v).len();
    let recv = vm.arg_o(&a, 0);
    let ba = Vm::is_bytearray(recv) || vm.type_of_typeobj(recv) == Some(T::bytearray);
    let res = if ba { R_BYTEARRAY } else { R_BYTES };
    vm.job_run(Job::new(job::FROMHEX, v, 0, n, res))
}

/// `bytes.translate(table, /, delete=b'')` (and `bytearray`'s).
pub(crate) fn translate(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let source = this_value(vm, &a, "translate")?;
    let table = match vm.arg_o(&a, 1) {
        Value::NONE => None,
        t => Some(vm.need_bytes(t)?),
    };
    if table.is_some_and(|t| vm.bytes_data(t).len() != 256) {
        return Err(vm.err(
            T::ValueError,
            "translation table must be 256 characters long",
        ));
    }
    let delete = match vm.arg_o(&a, 2) {
        Value::UNDEFINED => None,
        d => Some(vm.need_bytes(d)?),
    };
    let n = vm.bytes_data(source).len();
    let res = if Vm::is_bytearray(source) {
        R_BYTEARRAY
    } else {
        R_BYTES
    };
    let gone = if let Some(d) = delete {
        vm.burn_bytes(vm.bytes_data(d).len());
        byte_set(vm.bytes_data(d))
    } else {
        [0; 4]
    };
    let mut j = if gone == [0; 4] {
        if table.is_none() {
            return vm.bytes_slice(source, 0, n);
        }
        vm.job_fixed(job::TRANSLATE, source, 0, n, res, n)?
    } else {
        Job::new(job::TRANSLATE, source, 0, n, res)
    };
    j.v[1] = table.unwrap_or(Value::NONE);
    j.w[W_A..W_A + 4].copy_from_slice(&gone);
    vm.job_run(j)
}

// ------------------------------------------------------------- cold byte jobs

const WIN: usize = 512;
const LOOK: usize = 8;
const FILL_STEP: usize = 1 << 18;

fn pred_feed(p: u64, d: &[u8]) -> Option<bool> {
    let all = |f: fn(&u8) -> bool| (!d.iter().all(f)).then_some(false);
    match p {
        pred::ASCII => (!d.is_ascii()).then_some(false),
        pred::ALPHA => all(u8::is_ascii_alphabetic),
        pred::ALNUM => all(u8::is_ascii_alphanumeric),
        _ => all(u8::is_ascii_digit),
    }
}

fn fill_rate(kind: u8) -> u64 {
    match kind {
        job::TRANSLATE => 1,
        job::B64E | job::B64D | job::FROMHEX => 32,
        _ => 64,
    }
}

/// Dispatcher for all cold chunked byte jobs invoked from `Vm::job_go`.
pub(crate) fn bytes_job(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    match j.kind {
        job::CRC32..=job::PRED => job_scan(vm, j, start),
        job::REPLACE => job_replace(vm, j, start),
        job::MAP..=job::ENCODE => job_fill(vm, j, start),
        job::SPLIT => job_split(vm, j, start),
        job::AFFIX => job_affix(vm, j, start),
        job::STRIDE => job_stride(vm, j, start),
        job::REPEAT => job_repeat(vm, j, start),
        job::STRIP => job_strip(vm, j, start),
        #[cfg(feature = "hashlib")]
        job::SQUEEZE => crate::hashlib::job_squeeze(vm, j, start),
        job::PAD => job_pad(vm, j, start),
        job::DECODE_ERR => job_decode_err(vm, j, start),
        #[cfg(feature = "struct")]
        job::STRUCT => crate::structmod::struct_job_hook(vm, j, start),
        _ => Err(vm.bad_step()),
    }
}

fn job_scan(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    let rate: u64 = match j.kind {
        job::HQX => 8,
        job::HASH => 16,
        job::CRC32 | job::ADLER => 32,
        _ => 64,
    };
    #[cfg_attr(
        not(feature = "binascii"),
        allow(unused_mut, reason = "mutated under binascii")
    )]
    let mut acc = j.w[W_C];
    let early = loop {
        let (i, end) = (j.at(W_I), j.at(W_END));
        if end > vm.job_data(j.v[0]).len() {
            return Err(vm.bad_step());
        }
        let left = usize::try_from(vm.job_sub_left(start) * rate).unwrap_or(usize::MAX);
        let n = end.saturating_sub(i).min(left);
        if n == 0 {
            break None;
        }
        let d = vm.job_data(j.v[0]).get(i..i + n).unwrap_or(&[]);
        let r = match j.kind {
            job::PRED => pred_feed(j.w[W_A], d),
            #[cfg(feature = "binascii")]
            k @ (job::CRC32 | job::HQX | job::ADLER) => {
                crate::binascii::crc_feed(k, &mut acc, d);
                None
            }
            #[cfg(feature = "hashlib")]
            job::HASH => {
                crate::hashlib::feed(vm, j.v[1], j.v[0], i, n)?;
                None
            }
            _ => return Err(vm.bad_step()),
        };
        vm.burn(n as u64 / rate);
        j.w[W_I] = (i + n) as u64;
        if r.is_some() {
            break r;
        }
    };
    j.w[W_C] = acc;
    if early.is_none() && j.w[W_I] < j.w[W_END] {
        return Ok(None);
    }
    Ok(Some(match j.kind {
        job::HASH => Value::NONE,
        job::PRED => Value::from_bool(early.unwrap_or(true)),
        #[cfg(feature = "binascii")]
        k @ (job::CRC32 | job::HQX | job::ADLER) => vm.new_int(crate::binascii::crc_end(k, acc))?,
        _ => Value::NONE,
    }))
}

fn job_replace(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    let (src, old, new) = (j.v[0], j.v[1], j.v[3]);
    let n = vm.bytes_data(src).len();
    let m = vm.bytes_data(old).len();
    let mut limit = vm.step_slice_limit();
    if j.w[W_PASS] == 0 {
        if m == 0 {
            j.w[W_C] = j.w[W_A].min(n as u64 + 1);
        }
        while j.w[W_C] < j.w[W_A] && m > 0 {
            let mut work = vm.job_room_to(start, limit);
            let before = work;
            let r = seek(
                vm.bytes_data(src),
                vm.bytes_data(old),
                false,
                &mut j.w[W_S..],
                &mut work,
            );
            vm.burn((before - work).div_ceil(64) as u64);
            match r {
                Hit::More => {
                    let Some(next) = vm.step_next_slice_from(start, limit) else {
                        return Ok(None);
                    };
                    limit = next;
                }
                Hit::Gone => break,
                Hit::At(_) => j.w[W_C] += 1,
            }
        }
        let k = j.at(W_C);
        let nl = vm.bytes_data(new).len();
        let Some(len) = k
            .checked_mul(nl)
            .and_then(|x| (n - k.saturating_mul(m).min(n)).checked_add(x))
        else {
            return Err(vm.err(T::MemoryError, ""));
        };
        let b = vm.job_block(len)?;
        j.v[2] = Value::from_byte_ref(b);
        (j.w[W_PASS], j.w[W_A + 1], j.w[W_O]) = (1, k as u64, 0);
        j.w[W_C..].fill(0);
        seek_init(&mut j.w[W_S..], n);
    }
    let Some(out) = j.v[2].as_byte_ref() else {
        return Err(vm.bad_step());
    };
    let mut o = j.at(W_O);
    let r = loop {
        let room = vm.job_room_to(start, limit);
        if room == 0 {
            let Some(next) = vm.step_next_slice_from(start, limit) else {
                break None;
            };
            limit = next;
            continue;
        }
        let i = j.at(W_I);
        if j.w[W_C] >= j.w[W_A + 1] {
            let c = vm.copy_part(src, i, n, out, &mut o, room)?;
            j.w[W_I] += c as u64;
            if i + c >= n {
                break Some(());
            }
            continue;
        }
        if j.w[W_C + 1] == 0 {
            let p = if m == 0 {
                j.at(W_C)
            } else {
                let mut work = room;
                let r = seek(
                    vm.bytes_data(src),
                    vm.bytes_data(old),
                    false,
                    &mut j.w[W_S..],
                    &mut work,
                );
                vm.burn((room - work).div_ceil(64) as u64);
                match r {
                    Hit::More => continue,
                    Hit::Gone => return Err(vm.bad_step()),
                    Hit::At(p) => p,
                }
            };
            j.w[W_C + 1] = p as u64 + 1;
        }
        let p = j.at(W_C + 1) - 1;
        if i < p {
            let c = vm.copy_part(src, i, p, out, &mut o, room)?;
            j.w[W_I] += c as u64;
            continue;
        }
        let (done, nl) = (j.at(W_C + 2), vm.bytes_data(new).len());
        if done < nl {
            let c = vm.copy_part(new, done, nl, out, &mut o, room)?;
            j.w[W_C + 2] += c as u64;
            continue;
        }
        vm.burn(1);
        j.w[W_I] = (p + m) as u64;
        j.w[W_C] += 1;
        (j.w[W_C + 1], j.w[W_C + 2]) = (0, 0);
    };
    j.w[W_O] = o as u64;
    match r {
        None => Ok(None),
        Some(()) => vm.job_wrap(j, out, 0).map(Some),
    }
}

fn job_strip(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    let set: [u64; 4] = [j.w[W_A], j.w[W_A + 1], j.w[W_A + 2], j.w[W_A + 3]];
    let n = vm.bytes_data(j.v[0]).len();
    loop {
        let (st, en) = (j.at(W_I), j.at(W_END).min(n));
        let side = j.w[W_C] & 3;
        if side == 0 || st >= en {
            return vm.bytes_slice(j.v[0], st.min(en), en).map(Some);
        }
        let room = vm.job_room(start);
        if room == 0 {
            return Ok(None);
        }
        let len = (en - st).min(room);
        let d = vm.bytes_data(j.v[0]);
        let k = if side & 1 != 0 {
            let k = run_len_set(d, st, st + len, false, set);
            j.w[W_I] = (st + k) as u64;
            k
        } else {
            let k = run_len_set(d, n - en, n - en + len, true, set);
            j.w[W_END] = (en - k) as u64;
            k
        };
        if k < len {
            j.w[W_C] &= if side & 1 != 0 { !1 } else { !2 };
        }
        vm.burn((k + 1).min(len).div_ceil(64) as u64);
    }
}

fn job_pad(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    let Some(out) = j.v[2].as_byte_ref() else {
        return Err(vm.bad_step());
    };
    let (end, c) = (j.at(W_A), j.w[W_A + 1] as u8);
    let mut o = j.at(W_O);
    while o < end {
        let room = usize::try_from(vm.job_sub_left(start) * 64).unwrap_or(usize::MAX);
        if room == 0 {
            j.w[W_O] = o as u64;
            return Ok(None);
        }
        let n = (end - o).min(room);
        let Some(d) = vm
            .heap
            .bytes_mut(out)
            .ok()
            .and_then(|d| d.get_mut(o..o + n))
        else {
            return Err(vm.bad_step());
        };
        d.fill(c);
        vm.burn(n.div_ceil(64) as u64);
        o += n;
    }
    vm.job_wrap(j, out, 0).map(Some)
}

fn job_fill(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    let rate = fill_rate(j.kind);
    let mut out = Out::of(j);
    let mut first = j.at(W_I);
    loop {
        let (i, end) = (j.at(W_I), j.at(W_END));
        if i >= end {
            if let Some(v) = fill_end(vm, j, &mut out)? {
                return Ok(Some(v));
            }
            if let Some(b) = out.blk {
                out.flush(vm)?;
                return vm.job_wrap(j, b, out.chars).map(Some);
            }
            let b = vm.job_block(out.at)?;
            j.v[2] = Value::from_byte_ref(b);
            (j.w[W_PASS], j.w[W_I], j.w[W_O], j.w[W_CH]) = (1, j.w[W_I0], 0, 0);
            j.w[W_C..W_S].fill(0);
            out = Out::of(j);
            first = j.at(W_I);
            continue;
        }
        let left = vm.job_left(start);
        let cap = FILL_STEP.saturating_sub(i - first);
        if left == 0 || cap == 0 {
            out.save(vm, j)?;
            return Ok(None);
        }
        let k = (end - i)
            .min(WIN)
            .min(cap)
            .min(usize::try_from(left * rate).unwrap_or(usize::MAX));
        let mut inb = [0u8; WIN + LOOK];
        let avail = {
            let d = vm.job_data(j.v[0]);
            let Some(s) = d.get(i..end.min(i + k + LOOK)) else {
                return Err(vm.bad_step());
            };
            inb[..s.len()].copy_from_slice(s);
            s.len()
        };
        let last = i + avail >= end;
        let used = match fill_feed(vm, j, &inb[..avail], k, last, i, &mut out)? {
            Feed::Used(0) => return Err(vm.bad_step()),
            Feed::Used(u) => u,
            Feed::Stop => end - i,
            Feed::Msg(m) => return vm.new_str(m).map(Some),
            Feed::Became => return job_decode_err(vm, j, start),
        };
        let i0 = j.at(W_I0);
        let charge = (i + used - i0) as u64 / rate - (i - i0) as u64 / rate;
        vm.burn(charge);
        j.w[W_I] = (i + used) as u64;
    }
}

fn fill_end(vm: &mut Vm, j: &mut Job, out: &mut Out) -> Result<Option<Value>, Raised> {
    match j.kind {
        job::B64E if j.w[W_A] != 0 => out.byte(vm, b'\n')?,
        job::B64D => {
            let (quad, pads) = (j.w[W_C] & 0xff, j.w[W_C] >> 16);
            if quad == 1 {
                let msg = format!(
                    "Invalid base64-encoded string: number of data characters ({}) cannot be 1 more than a multiple of 4",
                    out.at / 3 * 4 + 1
                );
                return vm.new_str(&msg).map(Some);
            }
            if quad != 0 && quad + pads < 4 {
                return vm.new_str("Incorrect padding").map(Some);
            }
        }
        job::ENCODE if j.w[W_C + 1] != 0 => return Err(encode_err(vm, j)),
        _ => {}
    }
    Ok(None)
}

#[cold]
fn fromhex_err(vm: &mut Vm, odd: bool, at: usize) -> Raised {
    if odd {
        return vm.err(
            T::ValueError,
            "fromhex() arg must contain an even number of hexadecimal digits",
        );
    }
    let msg = format!("non-hexadecimal number found in fromhex() arg at position {at}");
    vm.err(T::ValueError, &msg)
}

#[cold]
fn encode_err(vm: &mut Vm, j: &Job) -> Raised {
    let (i, end) = (j.at(W_C + 1).saturating_sub(1), j.at(W_C));
    let reason = format!("ordinal not in range({})", j.w[W_A + 2]);
    let c = word_codec(j.w[W_A]);
    match vm.new_str(&reason) {
        Ok(reason) => codec_err(vm, T::UnicodeEncodeError, c, j.v[0], i, end, reason),
        Err(raised) => raised,
    }
}

#[cold]
fn codec_err(
    vm: &mut Vm,
    t: T,
    c: Codec,
    object: Value,
    start: usize,
    end: usize,
    reason: Value,
) -> Raised {
    let made: Result<Value, Raised> = (|| {
        let args = [
            vm.new_str(c.name())?,
            object,
            vm.new_int(start as i64)?,
            vm.new_int(end as i64)?,
            reason,
        ];
        let e = vm.new_exception(t, &args)?;
        let a = vm.vslot(e, exc_slot::ARGS);
        vm.unicode_init(e, t == T::UnicodeDecodeError, a)?;
        Ok(e)
    })();
    if let Ok(e) = made {
        vm.exec.exc = e;
    }
    Raised
}

#[cold]
fn job_decode_err(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    let (skip, end) = (j.at(W_I0), j.at(W_END));
    if j.v[2] == Value::NONE {
        if vm.oom_deferred() {
            return Ok(None);
        }
        match vm.job_block(end.saturating_sub(skip)) {
            Ok(b) => j.v[2] = Value::from_byte_ref(b),
            Err(e) if j.w[W_C] != 0 || !vm.oom_defer() => return Err(e),
            Err(_) => {
                j.w[W_C] = 1;
                return Ok(None);
            }
        }
    }
    let Some(out) = j.v[2].as_byte_ref() else {
        return Err(vm.bad_step());
    };
    let mut o = j.at(W_O);
    while skip.saturating_add(o) < end {
        let room = vm.job_room(start);
        if room == 0 {
            j.w[W_O] = o as u64;
            return Ok(None);
        }
        vm.copy_part(j.v[0], skip + o, end, out, &mut o, room)?;
    }
    let object = vm.job_wrap(j, out, 0)?;
    let (t, c) = (T::UnicodeDecodeError, word_codec(j.w[W_A]));
    Err(codec_err(
        vm,
        t,
        c,
        object,
        j.at(W_A + 1),
        j.at(W_A + 2),
        j.v[1],
    ))
}

fn fill_feed(
    vm: &mut Vm,
    j: &mut Job,
    inb: &[u8],
    k: usize,
    last: bool,
    i: usize,
    out: &mut Out,
) -> Result<Feed, Raised> {
    let k = k.min(inb.len());
    match j.kind {
        job::MAP => {
            let mut t = [0u8; WIN];
            let t = &mut t[..k];
            t.copy_from_slice(&inb[..k]);
            if j.w[W_A] == 0 {
                t.make_ascii_uppercase();
            } else {
                t.make_ascii_lowercase();
            }
            out.put(vm, t)?;
            Ok(Feed::Used(k))
        }
        job::TRANSLATE => {
            let mut tab = [0u8; 256];
            match vm.bytes_data(j.v[1]) {
                t if t.len() == 256 => tab.copy_from_slice(t),
                _ => {
                    for (x, b) in tab.iter_mut().enumerate() {
                        *b = x as u8;
                    }
                }
            }
            let mut buf = [0u8; WIN];
            let mut m = 0;
            for &c in &inb[..k] {
                if j.w[W_A + usize::from(c >> 6)] & 1 << (c & 63) == 0 {
                    buf[m] = tab[usize::from(c)];
                    m += 1;
                }
            }
            if m > 0 {
                out.put(vm, &buf[..m])?;
            }
            Ok(Feed::Used(k))
        }
        job::HEX => hex_feed(vm, j, &inb[..k], i, out),
        #[cfg(feature = "binascii")]
        job::B64E => {
            let b64 = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut p = 0;
            while p < k && p + 3 <= inb.len() {
                let w = (u32::from(inb[p]) << 16)
                    | (u32::from(inb[p + 1]) << 8)
                    | u32::from(inb[p + 2]);
                let q = [
                    b64[((w >> 18) & 63) as usize],
                    b64[((w >> 12) & 63) as usize],
                    b64[((w >> 6) & 63) as usize],
                    b64[(w & 63) as usize],
                ];
                out.put(vm, &q)?;
                p += 3;
            }
            if p < k && last {
                let c = &inb[p..];
                let w = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8);
                let mut q = [b'='; 4];
                q[0] = b64[((w >> 18) & 63) as usize];
                q[1] = b64[((w >> 12) & 63) as usize];
                if c.len() == 2 {
                    q[2] = b64[((w >> 6) & 63) as usize];
                }
                out.put(vm, &q)?;
                p += c.len();
            }
            Ok(Feed::Used(p))
        }
        #[cfg(feature = "binascii")]
        job::B64D => {
            let strict = j.w[W_A] != 0;
            let mut st = j.w[W_C];
            let r = crate::binascii::b64_feed(vm, &inb[..k], i == j.at(W_I0), strict, &mut st, out);
            j.w[W_C] = st;
            r.map(|r| r.unwrap_or(Feed::Used(k)))
        }
        job::UNHEX => {
            let mut p = 0;
            while p < k {
                let hex = |x: Option<&u8>| x.and_then(|&c| char::from(c).to_digit(16));
                let (Some(hi), Some(lo)) = (hex(inb.get(p)), hex(inb.get(p + 1))) else {
                    return Ok(Feed::Msg("Non-hexadecimal digit found"));
                };
                out.byte(vm, (hi * 16 + lo) as u8)?;
                p += 2;
            }
            Ok(Feed::Used(p))
        }
        job::FROMHEX => fromhex_feed(vm, inb, k, last, i, out),
        job::DECODE => decode_feed(vm, j, inb, k, last, i, out),
        job::ENCODE => encode_feed(vm, j, inb, k, i, out),
        _ => Err(vm.bad_step()),
    }
}

#[cfg_attr(all(mm_shipped, not(target_arch = "wasm32")), optimize(speed))]
fn hex_feed(vm: &mut Vm, j: &Job, inb: &[u8], i: usize, out: &mut Out) -> Result<Feed, Raised> {
    let (sep, per, group) = (j.w[W_A], j.w[W_A + 1] as i64, j.at(W_A + 2).max(1));
    let n = j.at(W_END) - j.at(W_I0);
    for (t, &c) in inb.iter().enumerate() {
        let at = i - j.at(W_I0) + t;
        if sep != 0 && at > 0 && per != 0 {
            let edge = if per > 0 {
                (n - at).is_multiple_of(group)
            } else {
                at.is_multiple_of(group)
            };
            if edge {
                out.byte(vm, (sep - 1) as u8)?;
            }
        }
        out.byte(vm, DIGITS[usize::from(c >> 4)])?;
        out.byte(vm, DIGITS[usize::from(c & 15)])?;
    }
    Ok(Feed::Used(inb.len()))
}

fn fromhex_feed(
    vm: &mut Vm,
    inb: &[u8],
    k: usize,
    last: bool,
    i: usize,
    out: &mut Out,
) -> Result<Feed, Raised> {
    let hexval = |c: u8| char::from(c).to_digit(16);
    let mut buf = [0u8; WIN];
    let mut m = 0;
    let mut p = 0;
    while p < k {
        let c = inb[p];
        if c.is_ascii_whitespace() {
            p += 1;
            continue;
        }
        let Some(hi) = hexval(c) else {
            return Err(fromhex_err(vm, false, i + p));
        };
        let Some(&lo) = inb.get(p + 1) else {
            if last {
                return Err(fromhex_err(vm, true, 0));
            }
            break;
        };
        let Some(lo) = hexval(lo) else {
            return Err(fromhex_err(vm, false, i + p + 1));
        };
        buf[m] = (hi * 16 + lo) as u8;
        m += 1;
        p += 2;
    }
    if m > 0 {
        out.put(vm, &buf[..m])?;
    }
    Ok(Feed::Used(p))
}

fn decode_feed(
    vm: &mut Vm,
    j: &mut Job,
    inb: &[u8],
    k: usize,
    last: bool,
    i: usize,
    out: &mut Out,
) -> Result<Feed, Raised> {
    let c = word_codec(j.w[W_A]);
    let mut p = 0;
    while p < k {
        let (good, bad, reason) = match c {
            Codec::Latin1 => {
                for &b in &inb[p..k] {
                    out.char(vm, char::from(b))?;
                }
                return Ok(Feed::Used(k));
            }
            Codec::Utf16 { .. } => match wide_step(inb, p, c) {
                Ok((ch, n)) => {
                    out.char(vm, ch)?;
                    p += n;
                    continue;
                }
                Err((n, reason)) => (0, n, reason),
            },
            _ => c.decode_run(&inb[p..]),
        };
        out.put(vm, &inb[p..p + good])?;
        p += good;
        if bad == 0 || (!last && p + bad >= inb.len() && reason == "unexpected end of data") {
            break;
        }
        decode_bad(vm, j, &inb[p..p + bad], i + p, reason, out)?;
        if j.kind == job::DECODE_ERR {
            return Ok(Feed::Became);
        }
        p += bad;
    }
    Ok(Feed::Used(p))
}

#[cold]
#[inline(never)]
fn decode_bad(
    vm: &mut Vm,
    j: &mut Job,
    bad: &[u8],
    at: usize,
    reason: &str,
    out: &mut Out,
) -> Result<(), Raised> {
    match word_errors(j.w[W_A + 1]) {
        Errors::Strict | Errors::SurrogatePass => {
            let (codec, src, skip) = (j.w[W_A], j.v[0], j.at(W_A + 2));
            let (at, t) = (at.saturating_sub(skip), T::UnicodeDecodeError);
            let end = at + bad.len();
            let reason = vm.new_str(reason)?;
            if skip == 0 && Vm::is_bytes(src) {
                return Err(codec_err(vm, t, word_codec(codec), src, at, end, reason));
            }
            let n = vm.bytes_data(src).len();
            *j = Job::new(job::DECODE_ERR, src, skip, n, R_BYTES);
            (j.v[1], j.v[2]) = (reason, Value::NONE);
            (j.w[W_A], j.w[W_A + 1], j.w[W_A + 2]) = (codec, at as u64, end as u64);
            Ok(())
        }
        Errors::Replace => out.char(vm, '\u{fffd}'),
        Errors::Ignore => Ok(()),
        Errors::BackslashReplace => {
            for &b in bad {
                out.put(
                    vm,
                    &[
                        b'\\',
                        b'x',
                        DIGITS[usize::from(b >> 4)],
                        DIGITS[usize::from(b & 15)],
                    ],
                )?;
            }
            Ok(())
        }
        Errors::XmlCharRefReplace | Errors::NameReplace => Err(vm.err(
            T::TypeError,
            "don't know how to handle UnicodeDecodeError in error callback",
        )),
        Errors::SurrogateEscape => Err(vm.err(
            T::NotImplementedError,
            "micro-monty does not support lone surrogates (surrogateescape)",
        )),
        Errors::Unknown => Err(codec_lookup_error(vm, j.v[3], false)),
    }
}

fn encode_feed(
    vm: &mut Vm,
    j: &mut Job,
    inb: &[u8],
    k: usize,
    i: usize,
    out: &mut Out,
) -> Result<Feed, Raised> {
    let c = word_codec(j.w[W_A]);
    let limit = j.w[W_A + 2];
    let mut cut = k;
    while cut < inb.len() && inb[cut] & 0xC0 == 0x80 {
        cut += 1;
    }
    let Ok(s) = core::str::from_utf8(&inb[..cut]) else {
        return Err(vm.bad_step());
    };
    let mut buf = [0u8; 256];
    let mut m = 0usize;
    let wide = matches!(c, Codec::Utf16 { .. });
    let be = matches!(c, Codec::Utf16 { be: true, .. });
    if i == j.at(W_I0) && matches!(c, Codec::Utf16 { bom: true, .. }) {
        let b = if be {
            0xFEFFu16.to_be_bytes()
        } else {
            0xFEFFu16.to_le_bytes()
        };
        buf[..2].copy_from_slice(&b);
        m = 2;
    }
    for ch in s.chars() {
        let u = u64::from(ch as u32);
        if j.w[W_C + 1] != 0 {
            if u < limit {
                return Err(encode_err(vm, j));
            }
        } else if wide {
            if m + 4 > buf.len() {
                out.put(vm, &buf[..m])?;
                m = 0;
            }
            let mut u16s = [0u16; 2];
            for &mut unit in ch.encode_utf16(&mut u16s) {
                let b = if be {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                };
                buf[m] = b[0];
                buf[m + 1] = b[1];
                m += 2;
            }
        } else if u < limit {
            if m == buf.len() {
                out.put(vm, &buf[..m])?;
                m = 0;
            }
            buf[m] = u as u8;
            m += 1;
        } else {
            if m > 0 {
                out.put(vm, &buf[..m])?;
                m = 0;
            }
            match word_errors(j.w[W_A + 1]) {
                Errors::Replace => out.byte(vm, b'?')?,
                Errors::Ignore => {}
                Errors::BackslashReplace => out.put(vm, escaped_char(ch).as_bytes())?,
                Errors::XmlCharRefReplace => {
                    out.put(vm, format!("&#{};", ch as u32).as_bytes())?;
                }
                #[cfg(feature = "unicodedata")]
                Errors::NameReplace => out.put(vm, name_escape(ch).as_bytes())?,
                Errors::Strict | Errors::SurrogateEscape | Errors::SurrogatePass => {
                    j.w[W_C + 1] = j.w[W_C] + 1;
                }
                _ => return Err(codec_lookup_error(vm, j.v[3], false)),
            }
        }
        j.w[W_C] += 1;
    }
    if m > 0 {
        out.put(vm, &buf[..m])?;
    }
    Ok(Feed::Used(cut))
}

/// What [`split_next`] came to.
enum Piece {
    /// A piece, from and to in search order.
    At(usize, usize),
    /// No more pieces.
    End,
    /// The work ran out.
    More,
}

/// Visits only the patterns CPython would see. A long comparison can
/// stop inside an item; compare in small windows so a miss near the
/// start of a large pattern does not pay for the whole pattern.
#[inline(never)]
#[cfg_attr(all(mm_shipped, not(target_arch = "wasm32")), optimize(speed))]
fn job_affix(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    let (src, pats) = (j.v[0], j.v[1]);
    let (lo, hi) = (j.at(W_I), j.at(W_END));
    let (mut i, mut done) = (j.at(W_C), j.at(W_O));
    let text = Vm::is_str(src);
    let prefix = j.w[W_A] != 0;
    let count = vm.tuple_len(pats);
    while i < count {
        let room = vm.job_room(start);
        if room == 0 {
            (j.w[W_C], j.w[W_O]) = (i as u64, done as u64);
            return Ok(None);
        }
        if done == 0 && (!text || count >= 8) {
            vm.burn(1);
        }
        let arg = vm.vslot(pats, i as u32);
        let p = vm.unbx(arg);
        if text && !Vm::is_str(p) {
            let name = if prefix { "startswith" } else { "endswith" };
            let msg = format!(
                "tuple for {name} must only contain str, not {}",
                vm.type_name(arg)
            );
            return Err(vm.err(T::TypeError, &msg));
        }
        if !text && !Vm::is_bytes_like(p) {
            return vm.need_bytes(arg).map(Some);
        }
        let needle = vm.job_data(p);
        let hay = vm.job_data(src).get(lo..hi);
        if let Some(hay) = affix_window(hay, needle.len(), prefix) {
            let len = needle.len();
            let (Some(hay), Some(needle)) = (hay.get(done..), needle.get(done..)) else {
                return Err(vm.bad_step());
            };
            let n = needle.len().min(room).min(1 << 16);
            let hit = mm_core::bytes_eq(&hay[..n], &needle[..n]);
            vm.burn_bytes(n);
            if hit {
                done += n;
                if done == len {
                    return Ok(Some(Value::TRUE));
                }
                continue;
            }
        }
        i += 1;
        done = 0;
    }
    Ok(Some(Value::FALSE))
}

/// The next piece of split job `j`, in search order.
#[cfg_attr(all(mm_shipped, not(target_arch = "wasm32")), optimize(speed))]
fn split_next(vm: &Vm, j: &mut Job, work: &mut usize) -> Piece {
    let d = vm.bytes_data(j.v[0]);
    let n = d.len();
    let (rev, limit) = (j.w[W_A + 1] != 0, j.w[W_A + 2]);
    if j.w[W_C + 1] != 0 {
        return Piece::End;
    }
    let a = j.at(W_I).min(n);
    if j.w[W_A] == cut::SEP {
        if j.w[W_C] < limit {
            let sep = vm.bytes_data(j.v[1]);
            match seek(d, sep, rev, &mut j.w[W_S..], work) {
                Hit::More => return Piece::More,
                Hit::At(p) => {
                    j.w[W_I] = (p + sep.len()) as u64;
                    return Piece::At(a, p.max(a));
                }
                Hit::Gone => {}
            }
        }
        j.w[W_C + 1] = 1;
        Piece::At(a, n)
    } else {
        if j.w[W_C + 2] == 0 {
            let len = (n - a).min(*work);
            let k = split_run(d, a, a + len, rev, true);
            *work -= k;
            j.w[W_I] = (a + k) as u64;
            if k == len && a + k < n {
                return Piece::More;
            }
            if a + k >= n {
                j.w[W_C + 1] = 1;
                return Piece::End;
            }
            if j.w[W_C] >= limit {
                j.w[W_C + 1] = 1;
                return Piece::At(a + k, n);
            }
            j.w[W_C + 2] = 1;
            j.w[W_S + S_POS] = (a + k) as u64;
        }
        let (a, q) = (j.at(W_I), j.at(W_S + S_POS).min(n));
        let len = (n - q).min(*work);
        let k = split_run(d, q, q + len, rev, false);
        *work -= k;
        j.w[W_S + S_POS] = (q + k) as u64;
        if k == len && q + k < n {
            return Piece::More;
        }
        j.w[W_C + 2] = 0;
        j.w[W_I] = (q + k) as u64;
        Piece::At(a, q + k)
    }
}

/// A [`job::SPLIT`] job: a pass counting the pieces (into `W_O`), then
/// one making them into a list of that many (value slot 2).
#[cfg_attr(all(mm_shipped, not(target_arch = "wasm32")), optimize(speed))]
fn job_split(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    let rev = j.w[W_A + 1] != 0;
    loop {
        if j.w[W_PASS] != 0 && j.v[2] == Value::NONE {
            let count = j.at(W_O);
            match vm.list_with_room(count, count) {
                Ok(l) => j.v[2] = l,
                Err(_) => return Ok(vm.job_failed(j)),
            }
        }
        let mut work = usize::try_from(vm.job_left(start) * 64).unwrap_or(usize::MAX);
        let before = work;
        let r = split_next(vm, j, &mut work);
        vm.burn((before - work).div_ceil(64) as u64);
        match r {
            Piece::More => return Ok(None),
            Piece::End if j.w[W_PASS] == 0 => {
                let count = j.at(W_C);
                j.w[W_O] = count as u64;
                j.w[W_PASS] = 1;
                j.w[W_I] = 0;
                j.w[W_C..].fill(0);
                let n = vm.bytes_data(j.v[0]).len();
                seek_init(&mut j.w[W_S..], n);
                // Many pieces are made in steps of their own, so the
                // job's state exists for `job_failed` to drop them from.
                if count >= 1024 {
                    return Ok(None);
                }
            }
            Piece::End => return Ok(Some(j.v[2])),
            Piece::At(a, b) => {
                let k = j.at(W_C);
                j.w[W_C] += 1;
                vm.burn(1);
                if j.w[W_PASS] != 0 {
                    let n = vm.bytes_data(j.v[0]).len();
                    let (x, y) = if rev { (n - b, n - a) } else { (a, b) };
                    let Ok(piece) = vm.bytes_slice(j.v[0], x, y) else {
                        return Ok(vm.job_failed(j));
                    };
                    let at = if rev {
                        j.at(W_O).wrapping_sub(k + 1)
                    } else {
                        k
                    };
                    match (vm.list_buf(j.v[2]), u32::try_from(at)) {
                        (Some(buf), Ok(at)) if at < vm.obj_len(buf) => {
                            vm.set_slot(buf, at, piece);
                        }
                        _ => return Err(vm.bad_step()),
                    }
                }
            }
        }
    }
}

/// A [`job::REPEAT`] job: the block (value slot 2) filled with copies
/// of the source, doubling what it holds.
fn job_repeat(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    let Some(out) = j.v[2].as_byte_ref() else {
        return Err(vm.bad_step());
    };
    let total = vm.heap.bytes(out).map_or(0, <[u8]>::len);
    let mut o = j.at(W_O);
    while o < total {
        let room = usize::try_from(vm.job_sub_left(start) * 64).unwrap_or(usize::MAX);
        if room == 0 {
            j.w[W_O] = o as u64;
            return Ok(None);
        }
        let len = vm.job_data(j.v[0]).len();
        if o < len {
            vm.copy_part(j.v[0], o, len, out, &mut o, room)?;
            continue;
        }
        // From the same phase of the period: a step may have ended
        // with `o` not a multiple of it.
        let r = o % len.max(1);
        let n = (total - o).min(o - r).min(room);
        let res = vm.heap.copy_bytes(out, r, out, o, n);
        vm.hx(res)?;
        vm.burn(n.div_ceil(64) as u64);
        o += n;
    }
    vm.job_wrap(j, out, 0).map(Some)
}

/// A [`job::STRIDE`] job: byte `start + k * step` (`W_A`, `W_A + 1`)
/// of the source for each `k` of the block. A `struct` byte field
/// uses stride one, zero-padding past the input; `W_A + 2` marks
/// unpacking, whose result is a singleton tuple.
#[inline(never)]
#[cfg_attr(all(mm_shipped, not(target_arch = "wasm32")), optimize(speed))]
fn job_stride(vm: &mut Vm, j: &mut Job, start: u64) -> Result<Option<Value>, Raised> {
    let Some(out) = j.v[2].as_byte_ref() else {
        return Err(vm.bad_step());
    };
    let total = vm.heap.bytes(out).map_or(0, <[u8]>::len);
    let (first, step) = (j.w[W_A] as i64, j.w[W_A + 1] as i64);
    let byte_field = cfg!(feature = "struct") && step == 1;
    let mut o = j.at(W_O);
    while o < total {
        // Reads far apart: a fuel unit per 8.
        let left = usize::try_from(vm.job_left(start) * 8).unwrap_or(usize::MAX);
        if left == 0 {
            j.w[W_O] = o as u64;
            return Ok(None);
        }
        let mut buf = [0u8; 1024];
        let n = (total - o).min(buf.len()).min(left);
        let d = vm.bytes_data(j.v[0]);
        let contig = if step == 1 {
            usize::try_from(first)
                .ok()
                .and_then(|f| f.checked_add(o))
                .filter(|&s| s.checked_add(n).is_some_and(|e| i64::try_from(e).is_ok()))
        } else {
            None
        };
        if let Some(s) = contig {
            let have = d.get(s..).unwrap_or(&[]);
            let copy = have.len().min(n);
            buf[..copy].copy_from_slice(&have[..copy]);
            buf[copy..n].fill(0);
        } else {
            for (t, b) in buf[..n].iter_mut().enumerate() {
                let at = first.wrapping_add(((o + t) as i64).wrapping_mul(step));
                *b = usize::try_from(at)
                    .ok()
                    .and_then(|k| d.get(k))
                    .copied()
                    .unwrap_or(0);
            }
        }
        let ok = vm
            .heap
            .bytes_mut(out)
            .ok()
            .and_then(|d| d.get_mut(o..o + n))
            .map(|d| d.copy_from_slice(&buf[..n]))
            .is_some();
        if !ok {
            return Err(vm.bad_step());
        }
        let units = if byte_field { n / 8 } else { n.div_ceil(8) };
        vm.burn(units as u64);
        o += n;
    }
    let v = vm.job_wrap(j, out, 0)?;
    if byte_field && j.w[W_A + 2] != 0 {
        vm.alloc_tuple(&[v]).map(Some)
    } else {
        Ok(Some(v))
    }
}
