//! Shared bounded-step `int(s)` and `float(s)` text traversal and parking.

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

/// Canonical text the float scanner writes at most: a valid float is at most one
/// literal of `KEEP + 1` digits and an exponent, with a few signs, spaces and
/// letters; longer is malformed.
const CANON: usize = 1024;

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
pub fn num_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0b' | b'\x0c')
}

/// An integer grammar read a character at a time. Its five words of state
/// park between steps, just like the cold float scanner.
pub(crate) trait TextFeed {
    /// Reads `c` (an ASCII char, or [`wide_char`]'s), `w` bytes at `i`;
    /// `buf` is the op's output block.
    fn feed(&mut self, c: u8, i: usize, w: usize, buf: &mut [u8]);
    /// Whether the outcome is known, so the rest need not be read.
    fn done(&self) -> bool;
    fn words(&self) -> [u64; 5];
}

/// A bounded window of number text. Both grammars consume the same
/// normalized bytes and stop before the next character once the budget
/// runs out. Keep the hot ASCII path in each scanner, not a dynamic call
/// per digit across the crate boundary.
pub struct NumberChars<'a> {
    text: &'a [u8],
    is_str: bool,
    at: usize,
    left: usize,
}

impl NumberChars<'_> {
    pub fn has_more(&self) -> bool {
        self.at < self.text.len()
    }
}

impl Iterator for NumberChars<'_> {
    type Item = u8;

    #[inline]
    fn next(&mut self) -> Option<u8> {
        if self.left == 0 {
            return None;
        }
        let b = *self.text.get(self.at)?;
        if b < 0x80 {
            self.at += 1;
            self.left -= 1;
            Some(b)
        } else {
            let (c, width) = wide_char(self.text, self.at, self.is_str);
            self.at += width;
            self.left = self.left.saturating_sub(WIDE);
            Some(c)
        }
    }
}

/// Reads the chars of `text` from `*at` into `sc` for at most `budget`
/// (see [`TEXT_STEP`]), stopping early once it is done.
#[cfg_attr(all(mm_shipped, target_arch = "wasm32"), optimize(size))]
pub(crate) fn scan_text<S: TextFeed>(
    sc: &mut S,
    text: &[u8],
    is_str: bool,
    at: &mut usize,
    budget: usize,
    buf: &mut [u8],
) {
    let mut chars = NumberChars {
        text,
        is_str,
        at: *at,
        left: budget,
    };
    while !sc.done() {
        let i = chars.at;
        let Some(c) = chars.next() else { break };
        sc.feed(c, i, chars.at - i, buf);
    }
    *at = chars.at;
}

/// The cold float grammar's result after one bounded scan.
pub enum FloatResult {
    More([u64; 5]),
    Done(f64),
    Invalid,
}

/// The signed exponent in a canonical float literal.
pub fn exponent_digits(e: i64, buf: &mut [u8; 20]) -> &[u8] {
    let k = crate::text::i64_digits(e, buf);
    buf.get(k..).unwrap_or(&[])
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

    fn scan_float(
        &mut self,
        v: Value,
        at: &mut usize,
        words: [u64; 5],
        buf: &mut [u8],
    ) -> FloatResult {
        let (text, is_str) = self.number_text(v);
        let mut chars = NumberChars {
            text,
            is_str,
            at: *at,
            left: TEXT_STEP,
        };
        let result = (self.modules.natives.hooks.scan_float)(&mut chars, words, buf);
        let end = chars.at;
        self.burn_bytes(end - *at);
        *at = end;
        result
    }

    /// `float(s)` for str or bytes-like `s`: its first step, the rest in
    /// `_steps` (`nstep::op::NUM_TEXT`) when the text is long.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn num_from_text(&mut self, v: Value) -> Result<Value, Raised> {
        let mut buf = [0u8; CANON];
        let mut at = 0;
        match self.scan_float(v, &mut at, [0; 5], &mut buf) {
            FloatResult::Done(f) => Ok(Value::float(f)),
            FloatResult::Invalid => self.float_text_error(v),
            FloatResult::More(words) => {
                let res = self.heap.alloc_bytes(&buf);
                let block = self.hx(res)?;
                self.text_rest(v, 0, Value::from_byte_ref(block), at, words)
            }
        }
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
        match self.scan_float(v, &mut at, w, &mut buf) {
            FloatResult::Done(f) => Ok(Step::Done(Value::float(f))),
            FloatResult::Invalid => self.float_text_error(v).map(Step::Done),
            FloatResult::More(words) => {
                if let Ok(b) = self.heap.bytes_mut(block) {
                    b.copy_from_slice(&buf);
                }
                self.text_save(state, at, words, [0, 0]);
                Ok(Step::More)
            }
        }
    }

    fn float_text_error(&mut self, v: Value) -> Result<Value, Raised> {
        if self.number_text(v).0.len() > SHORT_REPR {
            let w = self.intern("float")?;
            return self.prelude_request("_num_error", alloc::vec![v, w], crate::cont::Cont::None);
        }
        let shown = self.repr_whole(v)?;
        let msg = format!("could not convert string to float: {shown}");
        Err(self.err(T::ValueError, &msg))
    }
}
