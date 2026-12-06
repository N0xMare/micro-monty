//! Bounded-step numeric text parsing (`float(s)` and shared `int(s)` scanner).

use crate::types::T;
use crate::vm::{Raised, Vm};
use alloc::format;
use mm_core::Value;

/// What a number text step reads at most (docs/spec.md §5, bounded native
/// steps), an ASCII byte counting one and any other char [`WIDE`]: a few
/// milliseconds of scanning.
pub(crate) const TEXT_STEP: usize = 1 << 21;

/// What a non-ASCII char counts towards [`TEXT_STEP`] (decoding and
/// mapping one takes about 30 times an ASCII byte's time [M]).
pub(crate) const WIDE: usize = 32;

/// Canonical text a [`NumScan`] writes at most: a valid float is at most one
/// literal of `KEEP + 1` digits and an exponent, with a few signs, spaces and
/// letters; longer is malformed.
const CANON: usize = 1024;

/// Significant digits a literal keeps: correct rounding needs at most 768
/// of them, and any later nonzero digit only as such (kept as one `1`).
const KEEP: u16 = 800;

/// Texts whose error message shows their whole repr natively; longer ones
/// raise in `_num_error`, whose repr and join go in steps.
const SHORT_REPR: usize = 1 << 16;

/// The ASCII byte a number parser reads for the non-ASCII char at `text[i]`,
/// and the char's width: for str CPython's
/// `_PyUnicode_TransformDecimalAndSpaceToASCII` (whitespace a space,
/// decimal digits theirs), anything else (and any non-ASCII byte of
/// bytes) 0x80, which no number grammar accepts.
#[cold]
#[inline(never)]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn wide_char(text: &[u8], i: usize, is_str: bool) -> (u8, usize) {
    let b = text.get(i).copied().unwrap_or(0);
    if !is_str {
        return (0x80, 1);
    }
    let w = match b {
        0xF0.. => 4,
        0xE0.. => 3,
        _ => 2,
    };
    let c = text
        .get(i..i + w)
        .and_then(|s| core::str::from_utf8(s).ok())
        .and_then(|s| s.chars().next());
    let m = match c {
        Some(c) if c.is_whitespace() => b' ',
        Some(c) => crate::text::decimal_value(c).map_or(0x80, |d| b'0' + d as u8),
        None => 0x80,
    };
    (m, w)
}

/// The ASCII whitespace the number parsers skip.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn num_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0b' | b'\x0c')
}

/// A number grammar read a char at a time ([`NumScan`], `intops::IntScan`):
/// the per-op part of the chunked text engine ([`scan_text`],
/// [`Vm::text_step`]). Five words of state, so it parks between steps.
pub(crate) trait TextFeed {
    /// Reads `c` (an ASCII char, or [`wide_char`]'s), `w` bytes at `i`;
    /// `buf` is the op's output block.
    fn feed(&mut self, c: u8, i: usize, w: usize, buf: &mut [u8]);
    /// Whether the outcome is known, so the rest need not be read.
    fn done(&self) -> bool;
    fn words(&self) -> [u64; 5];
}

/// Reads the chars of `text` from `*at` into `sc` for at most `budget`
/// (see [`TEXT_STEP`]), stopping early once it is done.
#[cfg_attr(
    all(mm_shipped, any(target_arch = "wasm32", mm_size_wasm)),
    optimize(size)
)]
pub(crate) fn scan_text<S: TextFeed>(
    sc: &mut S,
    text: &[u8],
    is_str: bool,
    at: &mut usize,
    budget: usize,
    buf: &mut [u8],
) {
    let mut i = *at;
    let mut spent = 0;
    while i < text.len() && spent < budget && !sc.done() {
        let (c, w) = match text.get(i) {
            Some(&b) if b < 0x80 => (b, 1),
            _ => {
                spent += WIDE - 1;
                wide_char(text, i, is_str)
            }
        };
        sc.feed(c, i, w, buf);
        i += w;
        spent += 1;
    }
    *at = i.max(*at);
}

/// `float()` text, reduced a piece at a time to a short canonical text that
/// [`float_text`] reads to the same value or error: whitespace runs as one
/// space, underscores checked and dropped, each literal as its first [`KEEP`]
/// significant digits (a `1` after them if a later one is nonzero) and one
/// decimal exponent. Five words of state, so it parks between steps.
#[derive(Clone, Copy, Default)]
pub(crate) struct NumScan {
    phase: u8,
    flags: u16,
    out: u16,
    kept: u16,
    frac: u64,
    dropped: u64,
    exp: u64,
}

const OUT: u8 = 0;
const INT: u8 = 1;
const FRAC: u8 = 2;
const ESTART: u8 = 3;
const ESIGN: u8 = 4;
const EDIG: u8 = 5;

const SIG: u16 = 1;
const STICKY: u16 = 2;
const DIGIT: u16 = 4;
const PREV: u16 = 8;
const US: u16 = 16;
const ENEG: u16 = 32;
const BAD_US: u16 = 64;
const BAD: u16 = 128;

impl TextFeed for NumScan {
    #[cfg_attr(mm_shipped, optimize(size))]
    fn feed(&mut self, c: u8, _: usize, _: usize, buf: &mut [u8]) {
        self.feed(c, buf);
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn done(&self) -> bool {
        self.has(BAD_US) || self.has(BAD)
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn words(&self) -> [u64; 5] {
        [
            u64::from(self.phase)
                | u64::from(self.flags) << 8
                | u64::from(self.out) << 24
                | u64::from(self.kept) << 40,
            self.frac,
            self.dropped,
            self.exp,
            0,
        ]
    }
}

impl NumScan {
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn from_words(w: [u64; 5]) -> NumScan {
        NumScan {
            phase: w[0] as u8,
            flags: (w[0] >> 8) as u16,
            out: (w[0] >> 24) as u16,
            kept: (w[0] >> 40) as u16,
            frac: w[1],
            dropped: w[2],
            exp: w[3],
        }
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn has(&self, f: u16) -> bool {
        self.flags & f != 0
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn emit(&mut self, buf: &mut [u8], c: u8) {
        match buf.get_mut(usize::from(self.out)) {
            Some(b) => {
                *b = c;
                self.out += 1;
            }
            None => self.flags |= BAD,
        }
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn feed(&mut self, c: u8, buf: &mut [u8]) {
        let digit = c.is_ascii_digit();
        if self.has(US) {
            self.flags &= !US;
            if !digit {
                self.flags |= BAD_US;
                return;
            }
        }
        if c == b'_' {
            self.flags |= if self.has(PREV) { US } else { BAD_US };
            self.flags &= !PREV;
            return;
        }
        if digit {
            self.flags |= PREV;
        } else {
            self.flags &= !PREV;
        }
        if self.has(BAD) {
            return;
        }
        let e = c | 0x20 == b'e';
        match self.phase {
            INT | FRAC if digit => {
                self.digit(c - b'0', buf);
                if self.phase == FRAC {
                    self.frac = self.frac.saturating_add(1);
                }
                return;
            }
            INT if c == b'.' => {
                self.phase = FRAC;
                return;
            }
            INT | FRAC if e && self.has(DIGIT) => {
                self.phase = ESTART;
                return;
            }
            ESTART if c == b'+' || c == b'-' => {
                if c == b'-' {
                    self.flags |= ENEG;
                }
                self.phase = ESIGN;
                return;
            }
            ESTART | ESIGN | EDIG if digit => {
                self.phase = EDIG;
                self.exp = self
                    .exp
                    .saturating_mul(10)
                    .saturating_add(u64::from(c - b'0'))
                    .min(1 << 40);
                return;
            }
            ESTART | ESIGN => {
                self.flags |= BAD;
                return;
            }
            FRAC | EDIG if c == b'.' || e => {
                self.flags |= BAD;
                return;
            }
            INT | FRAC | EDIG => self.end_literal(buf),
            _ => {}
        }
        if self.has(BAD) {
            return;
        }
        if digit {
            self.phase = INT;
            self.digit(c - b'0', buf);
        } else if c == b'.' {
            self.phase = FRAC;
        } else if num_space(c) {
            if self.out == 0 || buf.get(usize::from(self.out) - 1) != Some(&b' ') {
                self.emit(buf, b' ');
            }
        } else {
            self.emit(buf, if c < 0x80 { c } else { b'?' });
        }
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn digit(&mut self, d: u8, buf: &mut [u8]) {
        self.flags |= DIGIT;
        if d == 0 && !self.has(SIG) {
            return;
        }
        self.flags |= SIG;
        if self.kept < KEEP {
            self.emit(buf, b'0' + d);
            self.kept += 1;
        } else {
            self.dropped = self.dropped.saturating_add(1);
            if d != 0 {
                self.flags |= STICKY;
            }
        }
    }

    /// Writes the end of the literal just read: `0`, or its exponent.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn end_literal(&mut self, buf: &mut [u8]) {
        if !self.has(DIGIT) {
            self.flags |= BAD;
            return;
        }
        if self.has(SIG) {
            let sticky = self.has(STICKY);
            if sticky {
                self.emit(buf, b'1');
            }
            let exp = i128::from(self.exp);
            let e = if self.has(ENEG) { -exp } else { exp } + i128::from(self.dropped)
                - i128::from(sticky)
                - i128::from(self.frac);
            let e = e.clamp(-100_000, 100_000) as i64;
            self.emit(buf, b'e');
            let mut digits = [0u8; 20];
            let k = crate::text::i64_digits(e, &mut digits);
            for &d in digits.get(k..).unwrap_or(&[]) {
                self.emit(buf, d);
            }
        } else {
            self.emit(buf, b'0');
        }
        self.phase = OUT;
        self.flags &= !(SIG | STICKY | DIGIT | ENEG);
        self.kept = 0;
        (self.frac, self.dropped, self.exp) = (0, 0, 0);
    }

    /// The end of the text.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn finish(&mut self, buf: &mut [u8]) {
        if self.has(US) {
            self.flags |= BAD_US;
        }
        if self.has(BAD) || self.has(BAD_US) {
            return;
        }
        match self.phase {
            INT | FRAC | EDIG => self.end_literal(buf),
            ESTART | ESIGN => self.flags |= BAD,
            _ => {}
        }
    }
}

/// `float()` of canonical text: surrounding whitespace, a sign, then a
/// literal or `inf`/`infinity`/`nan`.
#[cfg_attr(mm_shipped, optimize(size))]
fn float_text(s: &[u8]) -> Option<f64> {
    let t = core::str::from_utf8(s)
        .ok()?
        .trim_matches(|c: char| num_space(c as u8));
    let (neg, body) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let lower = body.to_ascii_lowercase();
    let f = match lower.as_str() {
        "inf" | "infinity" => f64::INFINITY,
        "nan" => f64::NAN,
        _ if lower.starts_with(['+', '-']) || lower.contains(['i', 'n']) => return None,
        _ => body.parse::<f64>().ok()?,
    };
    Some(if neg { -f } else { f })
}

impl Vm {
    /// The text of a str (`true`) or bytes-like value.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn number_text(&self, v: Value) -> (&[u8], bool) {
        if Vm::is_str(v) {
            (self.str_bytes(v), true)
        } else {
            (self.bytes_data(v), false)
        }
    }

    /// `float(s)` for str or bytes-like `s`: its first step, the rest in
    /// `_steps` (`nstep::op::NUM_TEXT`) when the text is long.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn num_from_text(&mut self, v: Value) -> Result<Value, Raised> {
        let mut buf = [0u8; CANON];
        let mut sc = NumScan::default();
        let mut at = 0;
        if self.text_part(v, &mut sc, &mut at, &mut buf) {
            let block = {
                let res = self.heap.alloc_bytes(&buf);
                self.hx(res)
            }?;
            return self.text_rest(v, 0, Value::from_byte_ref(block), at, sc.words());
        }
        self.num_text_done(v, sc, &mut buf)
    }

    /// Reads `v`'s text from `*at` into `sc`, a step's worth: whether
    /// more is left to read.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn text_part<S: TextFeed>(
        &mut self,
        v: Value,
        sc: &mut S,
        at: &mut usize,
        buf: &mut [u8],
    ) -> bool {
        let start = *at;
        let (text, is_str) = self.number_text(v);
        let len = text.len();
        scan_text(sc, text, is_str, at, TEXT_STEP, buf);
        self.burn_bytes(*at - start);
        *at < len && !sc.done()
    }

    /// The rest of a long number text in `_steps`: `kind` 0 for `float()`,
    /// else 1 + `int()`'s base; `block` its output.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn text_rest(
        &mut self,
        v: Value,
        kind: u64,
        block: Value,
        at: usize,
        w: [u64; 5],
    ) -> Result<Value, Raised> {
        let raw = [kind, at as u64, w[0], w[1], w[2], w[3], w[4], 0, 0];
        self.chunk_rest(crate::nstep::op::NUM_TEXT, &[v, block], &raw)
    }

    /// Saves a long number text's progress in `state`: where it reads
    /// next, its scanner's words, and a conversion's progress.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn text_save(&mut self, state: Value, at: usize, w: [u64; 5], conv: [u64; 2]) {
        let words = [at as u64, w[0], w[1], w[2], w[3], w[4], conv[0], conv[1]];
        self.nstate_put(state, 2, &words);
    }

    /// One step of a long number text (`nstep::op::NUM_TEXT`).
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn text_step(&mut self, state: Value) -> Result<crate::nstep::Step, Raised> {
        use crate::nstep::{Step, op};
        let Some(([v, block], [_, kind, at, w0, w1, w2, w3, w4, idx, len])) =
            self.nstate_get::<2, 10>(op::NUM_TEXT, state)
        else {
            return Err(self.bad_step());
        };
        let w = [w0, w1, w2, w3, w4];
        if kind == crate::builtins::DIGITS {
            return self.digits_step(state, v, block, at, w);
        }
        if !(Vm::is_str(v) || Vm::is_bytes_like(v)) {
            return Err(self.bad_step());
        }
        let mut at = usize::try_from(at).unwrap_or(usize::MAX);
        if kind > 0 {
            return self.int_text_step(state, v, block, kind - 1, at, w, [idx, len]);
        }
        let Some(block) = block.as_byte_ref() else {
            return Err(self.bad_step());
        };
        let mut buf = [0u8; CANON];
        match self.heap.bytes(block) {
            Ok(b) if b.len() == CANON => buf.copy_from_slice(b),
            _ => return Err(self.bad_step()),
        }
        let mut sc = NumScan::from_words(w);
        if self.text_part(v, &mut sc, &mut at, &mut buf) {
            if let Ok(b) = self.heap.bytes_mut(block) {
                b.copy_from_slice(&buf);
            }
            self.text_save(state, at, sc.words(), [0, 0]);
            return Ok(Step::More);
        }
        self.num_text_done(v, sc, &mut buf).map(Step::Done)
    }

    /// The value of a scanned text, or its error.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn num_text_done(
        &mut self,
        v: Value,
        mut sc: NumScan,
        buf: &mut [u8],
    ) -> Result<Value, Raised> {
        sc.finish(buf);
        let canon = buf.get(..usize::from(sc.out)).unwrap_or(&[]);
        if !sc.has(BAD_US)
            && !sc.has(BAD)
            && let Some(f) = float_text(canon)
        {
            return Ok(Value::float(f));
        }
        if self.number_text(v).0.len() > SHORT_REPR {
            let w = self.intern("float")?;
            return self.prelude_request("_num_error", alloc::vec![v, w], crate::cont::Cont::None);
        }
        let shown = self.repr_whole(v)?;
        let msg = format!("could not convert string to float: {shown}");
        Err(self.err(T::ValueError, &msg))
    }
}
