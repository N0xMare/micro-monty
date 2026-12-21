//! Bounded `float(s)` scanner. Only the five progress words and canonical
//! buffer survive a step, never the scanner itself.

use mm_engine::numtext::{FloatResult, NumberChars, exponent_digits, num_space};

/// Significant digits a literal keeps: correct rounding needs at most 768
/// of them, and any later nonzero digit only as such (kept as one `1`).
const KEEP: u16 = 800;

/// `float()` text, reduced a piece at a time to a short canonical text that
/// [`float_text`] reads to the same value or error: whitespace runs as one
/// space, underscores checked and dropped, each literal as its first [`KEEP`]
/// significant digits (a `1` after them if a later one is nonzero) and one
/// decimal exponent. Five words of state, so it parks between steps.
struct NumScan {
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

impl NumScan {
    #[cfg_attr(not(target_arch = "wasm32"), inline)]
    fn done(&self) -> bool {
        self.has(BAD_US) || self.has(BAD)
    }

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

    fn from_words(w: [u64; 5]) -> NumScan {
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

    #[cfg_attr(not(target_arch = "wasm32"), inline)]
    fn has(&self, f: u16) -> bool {
        self.flags & f != 0
    }

    fn emit(&mut self, buf: &mut [u8], c: u8) {
        match buf.get_mut(usize::from(self.out)) {
            Some(b) => {
                *b = c;
                self.out += 1;
            }
            None => self.flags |= BAD,
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline)]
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
            for &d in exponent_digits(e, &mut digits) {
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
    fn finish(&mut self, buf: &mut [u8]) {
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

/// Advance a fresh (zero words) or resumed scan by one text budget.
#[cfg_attr(all(mm_shipped, not(target_arch = "wasm32")), optimize(speed))]
pub(crate) fn scan_float(
    chars: &mut NumberChars<'_>,
    words: [u64; 5],
    buf: &mut [u8],
) -> FloatResult {
    let mut sc = NumScan::from_words(words);
    while !sc.done() {
        let Some(c) = chars.next() else { break };
        sc.feed(c, buf);
    }
    if chars.has_more() && !sc.done() {
        return FloatResult::More(sc.words());
    }
    sc.finish(buf);
    let canon = buf.get(..usize::from(sc.out)).unwrap_or(&[]);
    if !sc.done()
        && let Some(f) = float_text(canon)
    {
        FloatResult::Done(f)
    } else {
        FloatResult::Invalid
    }
}
