//! A compact binary form of a [`Program`], so that Python compiled at build
//! time (the engine's prelude) loads without parsing at startup.
//!
//! Integers are LEB128, strings and vectors are length-prefixed. A whole
//! [`Program`] stores each distinct string once, in a pool ahead of the
//! code objects, which refer to it by index. The format is private to one
//! build: the encoder and decoder ship together.
//!
//! The bundled stdlib uses a sectioned form ([`Program::encode_sections`]):
//! the same fields, each written to the [`section`] of its kind, so that a
//! packer with one set of codes per section (`crate::pack`) models each kind
//! on its own. Instructions are split into opcodes and operands by operand
//! kind; jump targets are relative and a 16-bit operand equal to the next
//! unused inline-cache slot is written as 0. Strings may also come from a
//! table shared by every bundled module. A qualified name can be derived
//! from the code's name and an earlier code's qualified name.

use crate::ast::{Anchor, Pos};
use crate::bytecode::{
    Code, ExcEntry, FORMATS, Konst, LiveEntry, ParamSpec, PosEntry, Program, RegName, Unset,
    instr_len, layout_of, opcode, operand_plan, word_bytes,
};
use alloc::{collections::BTreeMap, string::String, sync::Arc, vec::Vec};

/// The sections of [`Program::encode_sections`], by kind of field.
pub mod section {
    /// The program's own strings (those not in the shared table).
    pub const POOL: usize = 0;
    /// String references: indices into the shared table, then the pool.
    pub const INDEX: usize = 1;
    /// Everything else: counts, flags, constants, parameters, tables.
    pub const META: usize = 2;
    /// Opcodes.
    pub const OP: usize = 3;
    /// `r` operands (registers).
    pub const REG: usize = 4;
    /// `b` operands.
    pub const BYTE: usize = 5;
    /// `u` operands, predicted (see the module docs), up to 254; 255
    /// for larger ones.
    pub const U: usize = 6;
    /// `i` operands, zigzag LEB128, and `u` operands past 254, less 255,
    /// LEB128.
    pub const I: usize = 7;
    /// `j` operands, relative to the instruction, zigzag LEB128.
    pub const JUMP: usize = 8;
    /// How many there are.
    pub const COUNT: usize = 9;
}
use section::COUNT as SECTIONS;

// Derived names fit in a stack buffer; longer ones stay in the pool.
const DERIVED_QUALNAME_MAX: usize = 64;

/// How [`Out`] writes strings: inline, or as indices into a pool.
trait Strings {
    /// The index to write for `s`, or `None` to write it inline.
    fn index(&mut self, s: &str) -> Option<usize>;
    /// Whether instructions are written split by section.
    fn sectioned(&self) -> bool {
        false
    }
}

/// Strings written inline (single code objects, for snapshots).
struct Inline;

impl Strings for Inline {
    fn index(&mut self, _: &str) -> Option<usize> {
        None
    }
}

/// Strings pooled in order of first use (whole programs, at build time),
/// after any shared ones; `.1` for the sectioned form.
#[derive(Default)]
struct Pool(BTreeMap<String, usize>, bool);

impl Strings for Pool {
    fn index(&mut self, s: &str) -> Option<usize> {
        let next = self.0.len();
        Some(*self.0.entry(s.into()).or_insert(next))
    }

    fn sectioned(&self) -> bool {
        self.1
    }
}

/// A writer: the sink takes each piece with the section it belongs to
/// (`.2`, [`section::META`] unless a field sets another), which only the
/// sectioned form keeps apart.
struct Out<'a, P>(&'a mut dyn FnMut(usize, &[u8]), P, usize);

impl<P: Strings> Out<'_, P> {
    fn put(&mut self, b: &[u8]) {
        (self.0)(self.2, b);
    }

    fn byte(&mut self, b: u8) {
        self.put(&[b]);
    }

    /// Runs `f` writing to section `k`.
    fn to(&mut self, k: usize, f: impl FnOnce(&mut Self)) {
        let saved = core::mem::replace(&mut self.2, k);
        f(self);
        self.2 = saved;
    }

    fn u64(&mut self, mut v: u64) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.byte(b);
                return;
            }
            self.byte(b | 0x80);
        }
    }

    fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    fn len(&mut self, n: usize) {
        self.u64(n as u64);
    }

    fn bool(&mut self, b: bool) {
        self.byte(u8::from(b));
    }

    fn bytes(&mut self, b: &[u8]) {
        self.len(b.len());
        self.put(b);
    }

    /// Instruction words as their count, then each instruction packed: its
    /// opcode byte, then each operand in its width (1, 2 or 3 bytes, little
    /// endian), which is each word's low [`word_bytes`] bytes. Other bits
    /// are not kept; verified code has them zero.
    fn words(&mut self, w: &[u32]) {
        self.len(w.len());
        if self.1.sectioned() {
            self.split_words(w);
            return;
        }
        let mut pc = 0;
        while let Some(&w0) = w.get(pc) {
            let (n0, n1) = word_bytes(opcode(w, pc));
            self.put(&w0.to_le_bytes()[..n0]);
            if n1 > 0 {
                let w1 = w.get(pc + 1).copied().unwrap_or(0);
                self.put(&w1.to_le_bytes()[..n1]);
            }
            pc += 1 + usize::from(n1 > 0);
        }
    }

    /// The sectioned form of [`Out::words`]: each opcode to
    /// [`section::OP`], each operand to the section of its kind.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "operands are at most 24 bits; bytes are taken on purpose"
    )]
    fn split_words(&mut self, w: &[u32]) {
        let mut next_ic = 0;
        let mut pc = 0;
        while pc < w.len() {
            let op = opcode(w, pc);
            self.to(section::OP, |o| o.byte(op));
            let l = layout_of(op);
            for (k, kind) in FORMATS[op as usize].bytes().enumerate() {
                let f = l.fields[k];
                let v = w.get(pc + f.word as usize).copied().unwrap_or(0) >> f.shift
                    & ((1 << f.width) - 1);
                match kind {
                    b'r' => self.to(section::REG, |o| o.byte(v as u8)),
                    b'b' => self.to(section::BYTE, |o| o.byte(v as u8)),
                    b'u' => {
                        let x = if v == next_ic {
                            next_ic += 1;
                            0
                        } else {
                            v + 1
                        };
                        // Past 254, 255 and the rest in I.
                        self.to(section::U, |o| o.byte(x.min(255) as u8));
                        if x >= 255 {
                            self.to(section::I, |o| o.u32(x - 255));
                        }
                    }
                    b'i' => {
                        // Zigzag, as the 16-bit immediate is signed.
                        let i = (v as u16).cast_signed();
                        self.to(section::I, |o| {
                            o.u32(u32::from(((i << 1) ^ (i >> 15)).cast_unsigned()));
                        });
                    }
                    _ => {
                        let d = i64::from(v) - i64::try_from(pc).unwrap_or(0);
                        self.to(section::JUMP, |o| {
                            o.u64(((d << 1) ^ (d >> 63)).cast_unsigned());
                        });
                    }
                }
            }
            pc += instr_len(op);
        }
    }

    fn str(&mut self, s: &str) {
        match self.1.index(s) {
            Some(i) => self.to(section::INDEX, |o| o.len(i)),
            None => self.bytes(s.as_bytes()),
        }
    }

    fn strs<S: AsRef<str>>(&mut self, v: &[S]) {
        self.len(v.len());
        for s in v {
            self.str(s.as_ref());
        }
    }

    fn pos(&mut self, p: Pos) {
        for x in [p.line, p.col, p.end_line, p.end_col] {
            self.u32(x);
        }
    }

    fn code(&mut self, c: &Code, derived_qualname: Option<usize>, locations: bool) {
        self.str(&c.name);
        if derived_qualname.is_none() {
            self.str(&c.qualname);
        }
        let p = &c.params;
        let extras = !(c.freevars.is_empty()
            && c.freenames.is_empty()
            && c.exc_table.is_empty()
            && c.positions.is_empty()
            && c.live.is_empty()
            && c.unset.is_empty()
            && c.reg_names.is_empty());
        let flags = [
            c.is_module,
            c.is_coroutine,
            c.is_generator,
            c.doc.is_some(),
            p.varargs,
            p.varkw,
            extras,
            derived_qualname.is_some(),
        ];
        self.byte(
            flags
                .iter()
                .enumerate()
                .fold(0, |acc, (i, &f)| acc | u8::from(f) << i),
        );
        if let Some(derived) = derived_qualname {
            self.len(derived);
        }
        if locations {
            self.u32(c.first_line);
        }
        self.words(&c.bytecode);
        self.len(c.consts.len());
        for k in &c.consts {
            match k {
                Konst::None => self.byte(0),
                Konst::Bool(b) => {
                    self.byte(1);
                    self.bool(*b);
                }
                Konst::Ellipsis => self.byte(2),
                Konst::Int(i) => {
                    self.byte(3);
                    self.u64(i.cast_unsigned());
                }
                Konst::Float(f) => {
                    self.byte(4);
                    self.u64(f.to_bits());
                }
                Konst::Str(s) => {
                    self.byte(5);
                    self.str(s);
                }
                Konst::Names(v) => {
                    self.byte(6);
                    self.strs(v);
                }
                Konst::BigInt(s) => {
                    self.byte(7);
                    self.str(s);
                }
                Konst::Bytes(b) => {
                    self.byte(8);
                    self.bytes(b);
                }
                Konst::Native(i) => {
                    self.byte(10);
                    self.byte(*i);
                }
            }
        }
        self.strs(&c.names);
        self.u32(c.nregs);
        self.strs(&c.varnames);
        self.u32(p.argcount);
        // The clinic mark in the low bit: a small count stays one byte.
        self.u32(p.posonly << 1 | u32::from(p.clinic));
        self.u32(p.kwonly);
        if extras {
            self.extras(c, locations);
        }
        self.u32(c.n_ics);
        if let Some(d) = &c.doc {
            self.str(d);
        }
    }

    /// The tables engine code has none of.
    fn extras(&mut self, c: &Code, locations: bool) {
        self.bytes(&c.freevars);
        self.strs(&c.freenames);
        self.len(c.exc_table.len());
        for e in &c.exc_table {
            for x in [e.start, e.end, e.handler, e.depth] {
                self.u32(x);
            }
        }
        if locations {
            self.len(c.positions.len());
            for e in &c.positions {
                self.u32(e.pc);
                self.pos(e.pos);
                let a = e.anchor;
                self.byte(a.kind);
                for x in [a.left_line, a.left_col, a.right_line, a.right_col] {
                    self.u32(x);
                }
                self.bool(e.no_carets);
            }
        }
        self.len(c.live.len());
        for e in &c.live {
            self.u32(e.pc);
            self.byte(e.top);
            self.u32(e.unset);
        }
        self.len(c.unset.len());
        for u in &c.unset {
            self.byte(u.reg);
            self.u32(u.next);
        }
        self.len(c.reg_names.len());
        for r in &c.reg_names {
            self.u32(r.start);
            self.u32(r.end);
            self.byte(r.reg);
            self.str(&r.name);
        }
    }
}

/// The sectioned qualname's replacement: zero means just the code's name;
/// otherwise the backward distance to a prefix code, with the separator in
/// the low bit. Compare text so unusual code names can fall back to the pool.
fn derived_qualname(c: &Code, previous: &[Arc<Code>]) -> Option<usize> {
    if c.name == c.qualname {
        return Some(0);
    }
    if c.qualname.len() > DERIVED_QUALNAME_MAX {
        return None;
    }
    let prefix = c.qualname.strip_suffix(c.name.as_ref())?;
    let (parent, locals) = if let Some(parent) = prefix.strip_suffix(".<locals>.") {
        (parent, 1)
    } else {
        (prefix.strip_suffix('.')?, 0)
    };
    let at = previous
        .iter()
        .rposition(|c| c.qualname.as_ref() == parent)?;
    (previous.len() - at).checked_mul(2)?.checked_add(locals)
}

/// Why a bounded code decode failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Truncated or malformed bytecode encoding.
    Invalid,
    /// The decoded buffers exceed the supplied allocation budget.
    TooLarge,
}

/// The tables of a code object that keep growth room ([`Code::spare`]).
const TABLES: usize = 11;

/// A reader. Everything but string references and instructions comes
/// from `meta`; in the sectioned form string references come from `index`
/// and instructions from `code` (sections [`section::OP`] to
/// [`section::JUMP`]), otherwise from `meta` too. `pool` holds the strings
/// read so far, `budget` what may still be allocated (`None` once
/// exceeded).
struct In<'a> {
    meta: &'a [u8],
    index: &'a [u8],
    code: [&'a [u8]; SECTIONS - section::OP],
    pool: Vec<Arc<str>>,
    budget: Option<u64>,
    split: bool,
    /// Instructions are left out ([`Program::decode_sections_deferred`]).
    deferred: bool,
    /// The shared strings (index `i < shared.len()`), each made an
    /// `Arc` on its first use (`memo`); `pool` holds the rest.
    shared: SharedStrings<'a>,
    memo: Vec<Option<Arc<str>>>,
    /// The room each of the code's tables keeps past its length
    /// ([`Code::spare`]), read ahead of a single code object; zeros
    /// otherwise.
    spares: [usize; TABLES],
    /// The next table's, taken by the reader that allocates it.
    spare: usize,
}

#[inline]
fn byte(s: &mut &[u8]) -> Option<u8> {
    let (&b, rest) = s.split_first()?;
    *s = rest;
    Some(b)
}

#[inline]
fn leb(s: &mut &[u8]) -> Option<u64> {
    let b = byte(s)?;
    if b & 0x80 == 0 {
        return Some(u64::from(b));
    }
    let mut v = u64::from(b & 0x7f);
    for shift in (7..64).step_by(7) {
        let b = byte(s)?;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// A table of strings that bundled programs share
/// ([`Program::encode_sections`]): the strings one after another, and
/// where each ends, as little-endian `u16`s. Kept as it is in the binary;
/// a decode makes an `Arc` only of the strings its program uses.
#[derive(Clone, Copy, Debug, Default)]
pub struct SharedStrings<'a> {
    text: &'a str,
    ends: &'a [u8],
}

impl<'a> SharedStrings<'a> {
    /// The table [`SharedStrings::build`] wrote.
    #[must_use]
    pub const fn new(text: &'a str, ends: &'a [u8]) -> SharedStrings<'a> {
        SharedStrings { text, ends }
    }

    /// `strings` as a table's text and ends (at build time); `None` if the
    /// text is longer than 65,535 bytes.
    #[must_use]
    pub fn build(strings: &[&str]) -> Option<(String, Vec<u8>)> {
        let mut text = String::new();
        let mut ends = Vec::new();
        for s in strings {
            text.push_str(s);
            ends.extend_from_slice(&u16::try_from(text.len()).ok()?.to_le_bytes());
        }
        Some((text, ends))
    }

    /// How many strings there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ends.len() / 2
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ends.len() < 2
    }

    fn end(&self, i: usize) -> Option<usize> {
        let b = self.ends.get(2 * i..2 * i + 2)?;
        Some(usize::from(u16::from_le_bytes([b[0], b[1]])))
    }

    fn get(&self, i: usize) -> Option<&'a str> {
        let start = if i == 0 { 0 } else { self.end(i - 1)? };
        self.text.get(start..self.end(i)?)
    }
}

impl<'a> In<'a> {
    fn new(bytes: &'a [u8], budget: u64) -> In<'a> {
        In {
            meta: bytes,
            index: &[],
            code: [&[]; SECTIONS - section::OP],
            pool: Vec::new(),
            budget: Some(budget),
            split: false,
            deferred: false,
            shared: SharedStrings::default(),
            memo: Vec::new(),
            spares: [0; TABLES],
            spare: 0,
        }
    }

    /// An empty vector with room for `n` elements and the pending spare
    /// room, charged first.
    fn room<T>(&mut self, n: usize) -> Option<Vec<T>> {
        let cap = self.admit_capacity(n, size_of::<T>() as u64)?;
        if cap == n {
            // Lengths are bounded by the input; only stored spare capacity
            // can request a large allocation from a few encoded bytes.
            return Some(Vec::with_capacity(n));
        }
        let mut values = Vec::new();
        if values.try_reserve_exact(cap).is_err() {
            self.budget = None;
            return None;
        }
        Some(values)
    }

    // Keep the admission check shared by every element type.
    #[inline(never)]
    fn admit_capacity(&mut self, n: usize, element_bytes: u64) -> Option<usize> {
        let cap = n.checked_add(core::mem::take(&mut self.spare))?;
        if cap != 0 {
            self.charge((cap as u64).checked_mul(element_bytes)?)?;
        }
        Some(cap)
    }

    fn charge(&mut self, bytes: u64) -> Option<()> {
        self.budget = self.budget?.checked_sub(bytes);
        self.budget.map(|_| ())
    }

    fn byte(&mut self) -> Option<u8> {
        byte(&mut self.meta)
    }

    fn u64(&mut self) -> Option<u64> {
        leb(&mut self.meta)
    }

    fn u32(&mut self) -> Option<u32> {
        u32::try_from(self.u64()?).ok()
    }

    fn len(&mut self) -> Option<usize> {
        let n = usize::try_from(self.u64()?).ok()?;
        // A length never exceeds the bytes left (each item takes at least
        // one; in the sectioned form, perhaps in another section).
        let mut left = self.meta.len();
        if self.split {
            left += self.index.len() + self.code.iter().map(|s| s.len()).sum::<usize>();
        }
        (n <= left).then_some(n)
    }

    fn bool(&mut self) -> Option<bool> {
        match self.byte()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (b, rest) = self.meta.split_at_checked(n)?;
        self.meta = rest;
        Some(b)
    }

    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.len()?;
        let mut out = self.room(n)?;
        out.extend_from_slice(self.take(n)?);
        Some(out)
    }

    fn words(&mut self) -> Option<Vec<u32>> {
        if self.split {
            let n = usize::try_from(self.u64()?).ok()?;
            if self.deferred {
                // Room for the words, so the code's buffers are the full
                // decode's, holding the placeholder until they come.
                self.charge(n as u64 * 4)?;
                let mut words = Vec::with_capacity(n.max(1));
                words.push(crate::bytecode::DEFERRED);
                return Some(words);
            }
            // At most two words per opcode.
            if n > 2 * self.code[0].len() {
                return None;
            }
            self.charge(n as u64 * 4)?;
            return self.split_words(n);
        }
        let n = self.len()?;
        let mut out = self.room(n)?;
        while out.len() < n {
            let s = self.meta;
            let (n0, n1) = word_bytes(*s.first()?);
            let x = match s.first_chunk::<8>() {
                Some(c) => u64::from_le_bytes(*c) & (u64::MAX >> (64 - 8 * (n0 + n1))),
                None => s
                    .get(..n0 + n1)?
                    .iter()
                    .rev()
                    .fold(0, |x, &b| x << 8 | u64::from(b)),
            };
            self.meta = s.get(n0 + n1..)?;
            #[allow(clippy::cast_possible_truncation, reason = "each word is 32 bits")]
            {
                out.push((x & ((1 << (8 * n0)) - 1)) as u32);
                if n1 > 0 {
                    out.push((x >> (8 * n0)) as u32);
                }
            }
        }
        (out.len() == n).then_some(out)
    }

    /// [`Out::split_words`]'s `n` words back.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "pcs and operands are checked to fit"
    )]
    fn split_words(&mut self, n: usize) -> Option<Vec<u32>> {
        let [ops, reg, bytes, u, mut i, mut jump] = self.code;
        let (mut op_i, mut r_i, mut b_i, mut u_i) = (0usize, 0usize, 0usize, 0usize);
        let mut out = alloc::vec![0u32; n];
        let dst = out.as_mut_slice();
        let mut next_ic = 0u32;
        let mut pc = 0;
        while pc < dst.len() {
            let op = *ops.get(op_i)?;
            op_i += 1;
            let raw = operand_plan(op);
            let mut plan = raw & 0x7fff_ffff;
            // Both words, the second in the high half.
            let mut w = u64::from(op);
            while plan != 0 {
                // `r` and `b` take 8 bits and `i` 16, so only `u` and `j`
                // can overflow their fields (16 and 24 bits).
                let v = match plan & 7 {
                    1 => {
                        let b = *reg.get(r_i)?;
                        r_i += 1;
                        u32::from(b)
                    }
                    2 => {
                        let b = *bytes.get(b_i)?;
                        b_i += 1;
                        u32::from(b)
                    }
                    3 => {
                        let x = u32::from(*u.get(u_i)?);
                        u_i += 1;
                        if x == 0 {
                            let v = next_ic;
                            if v >> 16 != 0 {
                                return None;
                            }
                            next_ic = v + 1;
                            v
                        } else if x < 255 {
                            x - 1
                        } else {
                            let v = u32::try_from(leb(&mut i)?).ok()?.checked_add(254)?;
                            if v >> 16 != 0 {
                                return None;
                            }
                            v
                        }
                    }
                    4 => {
                        let z = u32::try_from(leb(&mut i)?).ok()?;
                        if z >> 16 != 0 {
                            return None;
                        }
                        (z >> 1 ^ (z & 1).wrapping_neg()) & 0xffff
                    }
                    _ => {
                        let z = leb(&mut jump)?;
                        let d = (z >> 1).cast_signed() ^ -((z & 1).cast_signed());
                        let t = u32::try_from(i64::try_from(pc).ok()?.checked_add(d)?).ok()?;
                        if t >> 24 != 0 {
                            return None;
                        }
                        t
                    }
                };
                w |= u64::from(v) << (plan >> 3 & 63);
                plan >>= 9;
            }
            dst[pc] = w as u32;
            if raw & (1 << 31) != 0 {
                *dst.get_mut(pc + 1)? = (w >> 32) as u32;
                pc += 2;
            } else {
                pc += 1;
            }
        }
        self.code = [&ops[op_i..], &reg[r_i..], &bytes[b_i..], &u[u_i..], i, jump];
        Some(out)
    }

    fn inline_str(&mut self) -> Option<&'a str> {
        let n = self.len()?;
        self.charge(n as u64)?;
        core::str::from_utf8(self.take(n)?).ok()
    }

    /// A pool string, shared with every code object naming it (its bytes
    /// are still charged per use, as an owned copy would be).
    fn shared(&mut self) -> Option<Arc<str>> {
        if !self.split && self.pool.is_empty() {
            // Inline (a single code object), or the pool itself.
            return self.inline_str().map(Arc::from);
        }
        let i = usize::try_from(leb(if self.split {
            &mut self.index
        } else {
            &mut self.meta
        })?)
        .ok()?;
        if let Some(slot) = self.memo.get_mut(i) {
            if let Some(s) = slot {
                self.budget = self.budget?.checked_sub(s.len() as u64);
                self.budget?;
                return Some(Arc::clone(s));
            }
            let text = self.shared.get(i)?;
            // The memo's copy, then this use.
            self.budget = self.budget?.checked_sub(2 * text.len() as u64);
            self.budget?;
            let s: Arc<str> = Arc::from(text);
            *slot = Some(Arc::clone(&s));
            return Some(s);
        }
        let s = self.pool.get(i - self.memo.len())?;
        self.budget = self.budget?.checked_sub(s.len() as u64);
        self.budget?;
        Some(Arc::clone(s))
    }

    /// The pool itself, appended to `pool`: one allocation per string,
    /// straight from the input.
    fn read_pool(&mut self) -> Option<()> {
        let n = self.len()?;
        self.charge((n as u64).checked_mul(size_of::<Arc<str>>() as u64)?)?;
        self.pool.reserve_exact(n);
        for _ in 0..n {
            let s = self.inline_str()?;
            self.pool.push(Arc::from(s));
        }
        Some(())
    }

    fn shareds(&mut self) -> Option<Vec<Arc<str>>> {
        self.list(Self::shared)
    }

    fn str(&mut self) -> Option<String> {
        // Single-code images carry inline text: copy it into the owned
        // string directly, without allocating a temporary shared string.
        if !self.split && self.pool.is_empty() {
            return self.inline_str().map(String::from);
        }
        self.shared().map(|s| String::from(&*s))
    }

    fn strs(&mut self) -> Option<Vec<String>> {
        self.list(Self::str)
    }

    // Exact capacities keep a decoded code no larger than the loaded clone
    // that produced it, including when only one or two elements are present.
    fn list<T>(&mut self, read: fn(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let n = self.len()?;
        let mut values = self.room(n)?;
        for _ in 0..n {
            values.push(read(self)?);
        }
        Some(values)
    }

    fn pos(&mut self) -> Option<Pos> {
        Some(Pos {
            line: self.u32()?,
            col: self.u32()?,
            end_line: self.u32()?,
            end_col: self.u32()?,
        })
    }

    fn konst(&mut self) -> Option<Konst> {
        Some(match self.byte()? {
            0 => Konst::None,
            1 => Konst::Bool(self.bool()?),
            2 => Konst::Ellipsis,
            3 => Konst::Int(self.u64()?.cast_signed()),
            4 => Konst::Float(f64::from_bits(self.u64()?)),
            5 => Konst::Str(self.str()?),
            6 => Konst::Names(self.strs()?),
            7 => Konst::BigInt(self.str()?),
            8 => Konst::Bytes(self.bytes()?),
            10 => Konst::Native(self.byte()?),
            _ => return None,
        })
    }

    /// One code object as [`Code::encode_into`] writes it.
    fn spared_code(&mut self) -> Option<Code> {
        for k in 0..TABLES {
            self.spares[k] = usize::try_from(self.u64()?).ok()?;
        }
        self.code(&[], true)
    }

    fn derived_qualname(&mut self, name: &Arc<str>, previous: &[Arc<Code>]) -> Option<Arc<str>> {
        let derived = usize::try_from(self.u64()?).ok()?;
        if derived == 0 {
            self.charge(name.len() as u64)?;
            return Some(name.clone());
        }
        let distance = derived >> 1;
        let parent = &previous
            .get(previous.len().checked_sub(distance)?)?
            .qualname;
        let separator = if derived & 1 == 0 { "." } else { ".<locals>." };
        let mut buf = [0; DERIVED_QUALNAME_MAX];
        let mut n = 0;
        for part in [parent.as_ref(), separator, name.as_ref()] {
            let end = n + part.len();
            buf.get_mut(n..end)?.copy_from_slice(part.as_bytes());
            n = end;
        }
        self.charge(n as u64)?;
        core::str::from_utf8(&buf[..n]).ok().map(Arc::from)
    }

    fn code(&mut self, previous: &[Arc<Code>], locations: bool) -> Option<Code> {
        let name = self.shared()?;
        let inline_qualname = if self.split {
            None
        } else {
            Some(self.shared()?)
        };
        let flags = self.byte()?;
        let flag = |i: u8| flags >> i & 1 != 0;
        let qualname = if flag(7) {
            if !self.split {
                return None;
            }
            self.derived_qualname(&name, previous)?
        } else if let Some(q) = inline_qualname {
            q
        } else {
            self.shared()?
        };
        let first_line = if locations { self.u32()? } else { 0 };
        let [bytecode, consts, names, varnames, ..] = self.spares;
        self.spare = bytecode;
        let bytecode = self.words()?;
        self.spare = consts;
        let consts = self.list(Self::konst)?;
        self.spare = names;
        let names = self.shareds()?;
        let nregs = self.u32()?;
        self.spare = varnames;
        let varnames = self.shareds()?;
        let argcount = self.u32()?;
        let posonly = self.u32()?;
        let params = ParamSpec {
            argcount,
            posonly: posonly >> 1,
            kwonly: self.u32()?,
            varargs: flag(4),
            varkw: flag(5),
            clinic: posonly & 1 != 0,
        };
        let mut code = Code {
            name,
            qualname,
            first_line,
            bytecode,
            consts,
            names,
            nregs,
            varnames,
            params,
            freevars: Vec::new(),
            freenames: Vec::new(),
            exc_table: Vec::new(),
            positions: Vec::new(),
            live: Vec::new(),
            unset: Vec::new(),
            reg_names: Vec::new(),
            n_ics: 0,
            is_module: flag(0),
            is_coroutine: flag(1),
            is_generator: flag(2),
            doc: None,
        };
        if flag(6) {
            self.extras(&mut code, locations)?;
        } else if self.spares[4..] != [0; TABLES - 4] {
            // Empty tables that keep room.
            let [
                _,
                _,
                _,
                _,
                freevars,
                freenames,
                exc,
                positions,
                live,
                unset,
                regs,
            ] = self.spares;
            self.spare = freevars;
            code.freevars = self.room(0)?;
            self.spare = freenames;
            code.freenames = self.room(0)?;
            self.spare = exc;
            code.exc_table = self.room(0)?;
            self.spare = positions;
            code.positions = self.room(0)?;
            self.spare = live;
            code.live = self.room(0)?;
            self.spare = unset;
            code.unset = self.room(0)?;
            self.spare = regs;
            code.reg_names = self.room(0)?;
        }
        code.n_ics = self.u32()?;
        if flag(3) {
            code.doc = Some(self.str()?);
        }
        Some(code)
    }

    fn extras(&mut self, c: &mut Code, locations: bool) -> Option<()> {
        let [
            _,
            _,
            _,
            _,
            freevars,
            freenames,
            exc,
            positions,
            live,
            unset,
            regs,
        ] = self.spares;
        self.spare = freevars;
        c.freevars = self.bytes()?;
        self.spare = freenames;
        c.freenames = self.shareds()?;
        self.spare = exc;
        c.exc_table = self.list(|r| {
            Some(ExcEntry {
                start: r.u32()?,
                end: r.u32()?,
                handler: r.u32()?,
                depth: r.u32()?,
            })
        })?;
        if locations {
            self.spare = positions;
            c.positions = self.list(|r| {
                Some(PosEntry {
                    pc: r.u32()?,
                    pos: r.pos()?,
                    anchor: Anchor {
                        kind: r.byte()?,
                        left_line: r.u32()?,
                        left_col: r.u32()?,
                        right_line: r.u32()?,
                        right_col: r.u32()?,
                    },
                    no_carets: r.bool()?,
                })
            })?;
        }
        self.spare = live;
        c.live = self.list(|r| {
            Some(LiveEntry {
                pc: r.u32()?,
                top: r.byte()?,
                unset: r.u32()?,
            })
        })?;
        self.spare = unset;
        c.unset = self.list(|r| {
            Some(Unset {
                reg: r.byte()?,
                next: r.u32()?,
            })
        })?;
        self.spare = regs;
        c.reg_names = self.list(|r| {
            Some(RegName {
                start: r.u32()?,
                end: r.u32()?,
                reg: r.byte()?,
                name: r.str()?,
            })
        })?;
        Some(())
    }
}

impl Code {
    /// The room each table keeps past its length, in the order a decode
    /// allocates them. The memory limit charges a code's tables by
    /// capacity ([`Code::buffer_bytes`]), and compiled code keeps its
    /// growth room, so an image carries these: the code a restore decodes
    /// holds, and is charged, what the session's does.
    fn spare(&self) -> [usize; TABLES] {
        fn spare<T>(v: &Vec<T>) -> usize {
            v.capacity() - v.len()
        }
        [
            spare(&self.bytecode),
            spare(&self.consts),
            spare(&self.names),
            spare(&self.varnames),
            spare(&self.freevars),
            spare(&self.freenames),
            spare(&self.exc_table),
            spare(&self.positions),
            spare(&self.live),
            spare(&self.unset),
            spare(&self.reg_names),
        ]
    }

    /// Appends the binary form of one code object ([`Code::decode`] reads
    /// it), for snapshots: its tables' spare room (`Code::spare`), then
    /// what [`Code::encode_to`] streams.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        // Most pieces are one byte: pushed, not copied by a `memcpy` call.
        let mut put = |_, b: &[u8]| match b {
            [x] => out.push(*x),
            _ => out.extend_from_slice(b),
        };
        let mut o = Out(&mut put, Inline, section::META);
        for spare in self.spare() {
            o.len(spare);
        }
        o.code(self, None, true);
    }

    /// Streams the code alone, without its tables' spare room (a hash of
    /// what the code is), allocating no output buffer.
    pub fn encode_to(&self, out: &mut dyn FnMut(&[u8])) {
        Out(&mut |_, b| out(b), Inline, section::META).code(self, None, true);
    }

    /// Reads one code object [`Code::encode_into`] wrote from the front of
    /// `bytes`, advancing it; `None` if it is malformed. The result is
    /// unverified (see [`Code::verify`]).
    pub fn decode(bytes: &mut &[u8]) -> Option<Code> {
        let mut budget = u64::MAX;
        Self::decode_bounded(bytes, &mut budget).ok()
    }

    /// Like [`Code::decode`], but checks every buffer allocation against
    /// `budget` before allocating. On success deducts the buffers' bytes;
    /// on failure leaves both arguments unchanged. Excludes the inline
    /// `Code`, allocator overhead and [`Code::verify`]'s scratch space.
    pub fn decode_bounded(bytes: &mut &[u8], budget: &mut u64) -> Result<Code, DecodeError> {
        let mut r = In::new(bytes, *budget);
        let c = r.spared_code().ok_or(if r.budget.is_none() {
            DecodeError::TooLarge
        } else {
            DecodeError::Invalid
        })?;
        *bytes = r.meta;
        *budget = r.budget.unwrap_or(0);
        Ok(c)
    }
}

impl Program {
    /// The binary form [`Program::decode`] reads (warnings are dropped).
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for part in self.encode_parts(&[], false) {
            out.extend_from_slice(&part);
        }
        out
    }

    /// The sectioned form [`Program::decode_sections`] reads: one byte
    /// string per [`section`]. Strings in `shared` are written as their
    /// index there, and the others are pooled after them.
    #[must_use]
    pub fn encode_sections(&self, shared: &[&str]) -> [Vec<u8>; SECTIONS] {
        self.encode_parts(shared, true)
    }

    /// Every distinct string the sectioned form refers to.
    #[must_use]
    pub fn strings(&self) -> Vec<String> {
        let mut body = Out(&mut |_, _| {}, Pool::default(), section::META);
        for (i, c) in self.codes.iter().enumerate() {
            body.code(c, derived_qualname(c, &self.codes[..i]), true);
        }
        body.1.0.into_keys().collect()
    }

    /// The pool, then the code objects that refer to it. Unsectioned, every
    /// part but [`section::POOL`] is empty and the pool comes first.
    fn encode_parts(&self, shared: &[&str], split: bool) -> [Vec<u8>; SECTIONS] {
        let mut parts: [Vec<u8>; SECTIONS] = Default::default();
        let mut pool = Pool(BTreeMap::new(), split);
        for (i, s) in shared.iter().enumerate() {
            pool.0.insert(String::from(*s), i);
        }
        let mut body = Vec::new();
        let mut write = |k: usize, b: &[u8]| {
            if split {
                parts[k].extend_from_slice(b);
            } else {
                body.extend_from_slice(b);
            }
        };
        // Bundled builds strip locations. The sectioned count carries one
        // bit for the whole program instead of writing each absent field.
        let locations = !split
            || self
                .codes
                .iter()
                .any(|c| c.first_line != 0 || !c.positions.is_empty());
        let n = self.codes.len();
        let mut out = Out(&mut write, pool, section::META);
        out.len(if split {
            n * 2 + usize::from(locations)
        } else {
            n
        });
        for (i, c) in self.codes.iter().enumerate() {
            let derived = if split {
                derived_qualname(c, &self.codes[..i])
            } else {
                None
            };
            out.code(c, derived, locations);
        }
        out.u32(self.entry);
        out.bool(self.returns_last_expr);
        // Pooled strings in order of first use, after the shared ones.
        let mut own: Vec<(usize, String)> = core::mem::take(&mut out.1.0)
            .into_iter()
            .filter(|&(_, i)| i >= shared.len())
            .map(|(s, i)| (i, s))
            .collect();
        own.sort_unstable();
        let mut head = Vec::new();
        let mut write = |_: usize, b: &[u8]| head.extend_from_slice(b);
        let mut out = Out(&mut write, Inline, section::POOL);
        out.len(own.len());
        for (_, s) in &own {
            out.str(s);
        }
        head.extend_from_slice(&body);
        let mut pool = core::mem::take(&mut parts[section::POOL]);
        head.append(&mut pool);
        parts[section::POOL] = head;
        parts
    }

    /// Reads [`Program::encode`]'s output; `None` if it is malformed.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Program> {
        let mut budget = u64::MAX;
        Self::decode_bounded(bytes, &mut budget).ok()
    }

    /// Like [`Program::decode`], admitting every allocation before copying.
    /// On success deducts decoded buffers and the temporary string pool from
    /// `budget`; on failure leaves it unchanged. Excludes the borrowed input,
    /// allocator overhead and code verification workspace.
    pub fn decode_bounded(bytes: &[u8], budget: &mut u64) -> Result<Program, DecodeError> {
        let mut r = In::new(bytes, *budget);
        let result = (|| {
            r.pool = r.shareds()?;
            r.program()
        })();
        r.finish(result, budget)
    }

    /// Reads [`Program::encode_sections`]'s output, with `shared` the
    /// table it was encoded against. Admits allocations as
    /// [`Program::decode_bounded`] does, with a slot for every shared
    /// string and a copy of each one used.
    pub fn decode_sections(
        sections: &[&[u8]; SECTIONS],
        shared: SharedStrings<'_>,
        budget: &mut u64,
    ) -> Result<Program, DecodeError> {
        Self::decode_split(sections, shared, budget, false)
    }

    /// [`Program::decode_sections`] without the instructions, whose
    /// sections ([`section::OP`] on) it does not read: each code's
    /// `bytecode` is empty, with capacity for its words
    /// ([`Code::bytecode_deferred`]). It admits what the full decode
    /// admits, and the codes' buffers are the full decode's.
    pub fn decode_sections_deferred(
        sections: &[&[u8]; SECTIONS],
        shared: SharedStrings<'_>,
        budget: &mut u64,
    ) -> Result<Program, DecodeError> {
        Self::decode_split(sections, shared, budget, true)
    }

    fn decode_split(
        sections: &[&[u8]; SECTIONS],
        shared: SharedStrings<'_>,
        budget: &mut u64,
        deferred: bool,
    ) -> Result<Program, DecodeError> {
        let mut r = In::new(sections[section::POOL], *budget);
        r.index = sections[section::INDEX];
        if !deferred {
            r.code = core::array::from_fn(|k| sections[section::OP + k]);
        }
        r.split = true;
        r.deferred = deferred;
        r.shared = shared;
        let result = (|| {
            let n = shared.len();
            r.charge((n as u64).checked_mul(size_of::<Option<Arc<str>>>() as u64)?)?;
            r.memo.resize(n, None);
            r.read_pool()?;
            if !r.meta.is_empty() {
                return None;
            }
            r.meta = sections[section::META];
            let program = r.program()?;
            (r.index.is_empty() && r.code.iter().all(|s| s.is_empty())).then_some(program)
        })();
        r.finish(result, budget)
    }
}

impl In<'_> {
    /// The code objects, entry and flag of a program, after its pool.
    fn program(&mut self) -> Option<Program> {
        let n = self.len()?;
        let (n, locations) = if self.split {
            (n >> 1, n & 1 != 0)
        } else {
            (n, true)
        };
        let mut codes = self.room(n)?;
        for _ in 0..n {
            // The shared allocation each code object now lives in.
            self.charge(size_of::<Code>() as u64 + 2 * size_of::<usize>() as u64)?;
            codes.push(Arc::new(self.code(&codes, locations)?));
        }
        let entry = self.u32()?;
        let returns_last_expr = self.bool()?;
        (self.meta.is_empty() && (entry as usize) < codes.len()).then_some(Program {
            codes,
            entry,
            returns_last_expr,
            warnings: Vec::new(),
        })
    }

    /// `result`, deducting what was admitted from `budget` on success.
    fn finish<T>(&self, result: Option<T>, budget: &mut u64) -> Result<T, DecodeError> {
        let value = result.ok_or(if self.budget.is_none() {
            DecodeError::TooLarge
        } else {
            DecodeError::Invalid
        })?;
        *budget = self.budget.unwrap_or(0);
        Ok(value)
    }
}
