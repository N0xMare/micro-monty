//! A small LZ77 + Huffman codec (deflate's length and distance codes, a
//! simpler header) for code embedded in the binary: build scripts [`pack`]
//! encoded programs and the engine [`unpack`]s one when it is first needed.
//!
//! Layout: the unpacked length (LEB128), the code lengths of the 285
//! literal/length symbols and the 30 distance symbols (one nibble each; or
//! two 285-symbol literal/length tables — for previous byte `< 0x80` and
//! `>= 0x80` — then the 30 distance symbols, for [`pack_shared_2ctx`]),
//! then the symbols as a bit stream (LSB first; Huffman codes MSB first,
//! canonical as in deflate). There is no end symbol: unpacking stops at the
//! length. Hand-written so the engine takes no dependency (docs/spec.md §5).

use alloc::{string::String, vec, vec::Vec};

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
/// Literal bytes, then one symbol per length code.
const NLIT: usize = 256 + 29;
const NDIST: usize = 30;
const MAX_BITS: usize = 15;
/// [`MAX_BITS`] as a bit count.
const LONGEST: u32 = 15;
const _: () = assert!(LONGEST as usize == MAX_BITS);
const HEADER: usize = (NLIT + NDIST).div_ceil(2);
/// Header length for two literal/length contexts (`prev < 0x80`, `prev >= 0x80`)
/// followed by the shared distance table.
const HEADER_2CTX: usize = (2 * NLIT + NDIST).div_ceil(2);
/// The largest unpacked size [`unpack`] accepts.
const MAX_LEN: usize = 1 << 24;

// ------------------------------------------------------------- unpacking

/// Bits a [`Huff`] table resolves in one lookup.
const FAST: u32 = 10;

/// A canonical Huffman decoder: a lookup table for codes up to [`FAST`]
/// bits, and codes per length and symbols by code for longer ones.
struct Huff {
    /// By the next `FAST` stream bits: `symbol << 4 | length`, or 0.
    table: Vec<u16>,
    count: [u16; MAX_BITS + 1],
    /// By length: the first canonical code, and the index in `sym` of
    /// its symbol.
    first: [u16; MAX_BITS + 1],
    index: [u16; MAX_BITS + 1],
    sym: Vec<u16>,
}

impl Huff {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "code lengths are at most 15"
    )]
    fn new(lens: &[u8]) -> Huff {
        let mut count = [0u16; MAX_BITS + 1];
        for &l in lens {
            count[usize::from(l) & MAX_BITS] += 1;
        }
        count[0] = 0;
        let mut offs = [0u16; MAX_BITS + 2];
        let (mut first, mut index) = ([0u16; MAX_BITS + 1], [0u16; MAX_BITS + 1]);
        let mut code = 0u16;
        for l in 1..=MAX_BITS {
            offs[l + 1] = offs[l].wrapping_add(count[l]);
            first[l] = code;
            index[l] = offs[l];
            code = code.wrapping_add(count[l]) << 1;
        }
        let mut sym = vec![0u16; usize::from(offs[MAX_BITS + 1])];
        for (s, &l) in lens.iter().enumerate() {
            let l = usize::from(l) & MAX_BITS;
            if l != 0 {
                if let Some(slot) = sym.get_mut(usize::from(offs[l])) {
                    *slot = u16::try_from(s).unwrap_or(0);
                }
                offs[l] += 1;
            }
        }
        // Canonical order (`sym`) by length: at each length the table so
        // far is doubled, so shorter codes repeat, then this length's codes
        // are set using bit-reversed increment (avoiding `reverse_bits`).
        // Slots left 0 start longer codes.
        let mut table = Vec::with_capacity(1 << FAST);
        table.push(0u16);
        let mut rev = 0usize;
        for l in 1..=FAST as usize {
            table.extend_from_within(..);
            let start = usize::from(index[l]);
            let run = sym.get(start..start + usize::from(count[l])).unwrap_or(&[]);
            let inc = 1usize << (l - 1);
            for &s in run {
                if let Some(slot) = table.get_mut(rev) {
                    *slot = s << 4 | l as u16;
                }
                let mut bit = inc;
                while rev & bit != 0 {
                    rev ^= bit;
                    bit >>= 1;
                }
                rev |= bit;
            }
        }
        Huff {
            table,
            count,
            first,
            index,
            sym,
        }
    }

    /// Slow path for codes longer than [`FAST`] bits, kept out of line so the
    /// hot loop keeps low register pressure and compact codegen.
    #[cold]
    #[inline(never)]
    fn decode_slow(&self, buf: u64) -> Option<(usize, u32)> {
        // Canonical codes of length `len` are `first[len]` and the next
        // `count[len] - 1` values, MSB first in the stream.
        let rev = ((buf & 0x7fff) as u32).reverse_bits() >> 17;
        for len in FAST + 1..=LONGEST {
            let code = rev >> (LONGEST - len);
            let (first, count) = (
                u32::from(*self.first.get(len as usize)?),
                u32::from(*self.count.get(len as usize)?),
            );
            if code.wrapping_sub(first) < count {
                let i = u32::from(*self.index.get(len as usize)?) + code - first;
                let s = self.sym.get(usize::try_from(i).ok()?)?;
                return Some((usize::from(*s), len));
            }
        }
        None
    }

    fn bytes(&self) -> u64 {
        (self.table.capacity() * size_of::<u16>() + self.sym.capacity() * size_of::<u16>()) as u64
    }
}

/// Whether `header` is a 1-context (`false`) or 2-context (`true`) header.
fn header_two_ctx(header: &[u8]) -> Option<bool> {
    match header.len() {
        HEADER => Some(false),
        HEADER_2CTX => Some(true),
        _ => None,
    }
}

/// The bytes [`pack`] packed, or `None` if `src` is malformed.
#[must_use]
pub fn unpack(src: &[u8]) -> Option<Vec<u8>> {
    let mut budget = u64::MAX;
    unpack_bounded(src, &mut budget).ok()
}

/// Like [`unpack`], admitting the output and Huffman workspace before
/// allocating. On success deducts both from `budget`; failure leaves it
/// unchanged. The workspace charge bounds both tables, symbol buffers
/// and unpacked header, even though their allocations do not all coexist.
pub fn unpack_bounded(src: &[u8], budget: &mut u64) -> Result<Vec<u8>, crate::DecodeError> {
    let (n, i) = unpacked_len(src).ok_or(crate::DecodeError::Invalid)?;
    let (header, body) = src
        .get(i..)
        .and_then(|rest| rest.split_at_checked(HEADER))
        .ok_or(crate::DecodeError::Invalid)?;
    unpack_with(n, None, header, body, budget)
}

/// Like [`unpack_bounded`], for one part [`pack_shared`] or
/// [`pack_shared_2ctx`] packed: `header` is the shared header, `src` the part.
pub fn unpack_shared_bounded(
    header: &[u8],
    src: &[u8],
    budget: &mut u64,
) -> Result<Vec<u8>, crate::DecodeError> {
    let (n, i) = unpacked_len(src).ok_or(crate::DecodeError::Invalid)?;
    let body = src.get(i..).ok_or(crate::DecodeError::Invalid)?;
    unpack_with(n, None, header, body, budget)
}

/// Deducts from `budget` what [`unpack_shared_bounded`] of `src` against
/// `header` would on success, without unpacking it: a part whose unpacking
/// is put off is charged as if it had been unpacked.
pub fn admit_shared(header: &[u8], src: &[u8], budget: &mut u64) -> Result<(), crate::DecodeError> {
    let two_ctx = header_two_ctx(header).ok_or(crate::DecodeError::Invalid)?;
    let (n, _) = unpacked_len(src).ok_or(crate::DecodeError::Invalid)?;
    *budget = budget
        .checked_sub((n + scratch_of(two_ctx)) as u64)
        .ok_or(crate::DecodeError::TooLarge)?;
    Ok(())
}

/// The `n` bytes `body` codes, with `tables`, else with the decoders of
/// `header` built now; admits `n` and the decoder workspace first.
fn unpack_with(
    n: usize,
    tables: Option<&Tables>,
    header: &[u8],
    body: &[u8],
    budget: &mut u64,
) -> Result<Vec<u8>, crate::DecodeError> {
    let two_ctx = if let Some(t) = tables {
        t.lit_hi.is_some()
    } else {
        header_two_ctx(header).ok_or(crate::DecodeError::Invalid)?
    };
    let left = budget
        .checked_sub((n + scratch_of(two_ctx)) as u64)
        .ok_or(crate::DecodeError::TooLarge)?;
    let built;
    let t = if let Some(t) = tables {
        t
    } else {
        built = Tables::new(header).ok_or(crate::DecodeError::Invalid)?;
        &built
    };
    let lit1 = t.lit_hi.as_ref().unwrap_or(&t.lit);
    let out = decode_with(n, &t.lit, lit1, &t.dist, body).ok_or(crate::DecodeError::Invalid)?;
    *budget = left;
    Ok(out)
}

/// The unpacked length `src` starts with, and the bytes it takes.
fn unpacked_len(src: &[u8]) -> Option<(usize, usize)> {
    let mut n = 0usize;
    let mut i = 0;
    loop {
        let b = *src.get(i)?;
        n |= usize::from(b & 0x7f) << (7 * i);
        i += 1;
        if b & 0x80 == 0 {
            break;
        }
        if i == 4 {
            return None;
        }
    }
    (n <= MAX_LEN).then_some((n, i))
}

/// Unpacked shared string table attached to a [`Tables`] (`section::POOL`),
/// carrying its decode budget bounds so cached hits charge identically.
struct SharedTable {
    text: String,
    ends: Vec<u8>,
    peak: u64,
    retained: u64,
}

/// The decoders of one shared header ([`pack_shared`] or [`pack_shared_2ctx`]),
/// built once and shared by every part packed against it, across sessions too.
/// Each part is still charged as [`unpack_shared_bounded`] charges it, decoder
/// workspace included, so a charge does not depend on whether the tables
/// were built before.
pub struct Tables {
    lit: Huff,
    lit_hi: Option<Huff>,
    dist: Huff,
    strings: Option<SharedTable>,
}

impl Tables {
    /// The decoders of `header`; `None` if it is malformed.
    #[must_use]
    pub fn new(header: &[u8]) -> Option<Tables> {
        Tables::new_with_strings(header, &[])
    }

    /// Like [`Tables::new`], also unpacking a shared string pool
    /// (`[text_bytes][u8 lengths...][text_len: u16 LE]`) packed against
    /// `header` when `strings` is non-empty.
    #[must_use]
    #[inline(never)]
    pub fn new_with_strings(header: &[u8], strings: &[u8]) -> Option<Tables> {
        let two_ctx = header_two_ctx(header)?;
        let mut lens = [[0; 2]; HEADER_2CTX];
        for (pair, &b) in lens.iter_mut().zip(header) {
            *pair = [b & 15, b >> 4];
        }
        let lens = lens.as_flattened();
        let lit = Huff::new(lens.get(..NLIT)?);
        let (lit_hi, dist_at) = if two_ctx {
            (Some(Huff::new(lens.get(NLIT..2 * NLIT)?)), 2 * NLIT)
        } else {
            (None, NLIT)
        };
        let dist = Huff::new(lens.get(dist_at..dist_at + NDIST)?);
        let mut t = Tables {
            lit,
            lit_hi,
            dist,
            strings: None,
        };
        if !strings.is_empty() {
            t.strings = Some(t.unpack_shared_table(strings)?);
        }
        Some(t)
    }

    #[inline(never)]
    fn unpack_shared_table(&self, strings: &[u8]) -> Option<SharedTable> {
        let mut dummy = u64::MAX;
        let mut buf = self.unpack_bounded(strings, &mut dummy).ok()?;
        let unpacked = buf.len() as u64;
        let split = buf.len().checked_sub(2)?;
        let text_len = usize::from(u16::from_le_bytes([buf[split], buf[split + 1]]));
        let slens = buf.get(text_len..split)?;
        let mut ends = vec![0u8; slens.len() * 2];
        let mut end = 0u16;
        for (&len, dst) in slens.iter().zip(ends.as_chunks_mut::<2>().0) {
            end = end.checked_add(u16::from(len))?;
            *dst = end.to_le_bytes();
        }
        if usize::from(end) != text_len {
            return None;
        }
        buf.truncate(text_len);
        buf.shrink_to_fit();
        let text = String::from_utf8(buf).ok()?;
        let ws = scratch_of(self.lit_hi.is_some()) as u64;
        let ends_bytes = ends.len() as u64;
        Some(SharedTable {
            peak: unpacked + ws.max(ends_bytes),
            retained: text.len() as u64 + ends_bytes,
            text,
            ends,
        })
    }

    /// The shared string pool unpacked with these tables, admitting its peak
    /// unpack workspace and deducting its retained bytes from `budget` (so
    /// cached and fresh sessions charge identically).
    pub fn shared_strings(
        &self,
        budget: &mut u64,
    ) -> Result<crate::SharedStrings<'_>, crate::DecodeError> {
        let Some(s) = &self.strings else {
            return Ok(crate::SharedStrings::default());
        };
        if *budget < s.peak {
            return Err(crate::DecodeError::TooLarge);
        }
        *budget -= s.retained;
        Ok(crate::SharedStrings::new(&s.text, &s.ends))
    }

    /// [`unpack_shared_bounded`] of `src` against these decoders' header.
    pub fn unpack_bounded(
        &self,
        src: &[u8],
        budget: &mut u64,
    ) -> Result<Vec<u8>, crate::DecodeError> {
        let (n, i) = unpacked_len(src).ok_or(crate::DecodeError::Invalid)?;
        let body = src.get(i..).ok_or(crate::DecodeError::Invalid)?;
        unpack_with(n, Some(self), &[], body, budget)
    }

    /// The bytes they keep alive.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.lit.bytes()
            + self.lit_hi.as_ref().map_or(0, Huff::bytes)
            + self.dist.bytes()
            + self
                .strings
                .as_ref()
                .map_or(0, |s| (s.text.capacity() + s.ends.capacity()) as u64)
            + size_of::<Tables>() as u64
    }
}

/// The workspace one 1-context decode charges beside its output
/// ([`unpack_bounded`], [`unpack_shared_bounded`]), held only while it runs.
#[must_use]
pub fn workspace() -> u64 {
    scratch_of(false) as u64
}

/// The workspace one decode charges beside its output: its lookup tables,
/// symbol buffers and unpacked header.
fn scratch_of(two_ctx: bool) -> usize {
    let tables = if two_ctx { 3 } else { 2 };
    let syms = if two_ctx {
        2 * NLIT + NDIST
    } else {
        NLIT + NDIST
    };
    let hdr = if two_ctx { HEADER_2CTX } else { HEADER };
    tables * (1 << FAST) * size_of::<u16>() + syms * size_of::<u16>() + hdr * 2
}

/// End-of-stream bytewise refill when fewer than 8 bytes remain in `body`.
/// Passed and returned by value so `buf`/`nb`/`at` stay in registers in
/// [`decode_with`].
#[cold]
#[inline(never)]
fn refill_tail(body: &[u8], mut buf: u64, mut nb: u32, mut at: usize) -> (u64, u32, usize) {
    while nb <= 56 {
        buf |= u64::from(body.get(at).copied().unwrap_or(0)) << nb;
        at += 1;
        nb += 8;
    }
    (buf, nb, at)
}

/// Refills `buf` from `body[at..]` so at least 56 bits are available.
#[allow(
    clippy::inline_always,
    reason = "hot bit-buffer refill inside decode_with at opt-level s"
)]
#[inline(always)]
fn refill(body: &[u8], buf: u64, nb: u32, at: usize) -> (u64, u32, usize) {
    if let Some(w) = body.get(at..).and_then(|s| s.first_chunk::<8>()) {
        let k = (63 - nb) >> 3;
        (
            buf | (u64::from_le_bytes(*w) << nb),
            nb + k * 8,
            at + k as usize,
        )
    } else {
        refill_tail(body, buf, nb, at)
    }
}

/// The `n` bytes `body` codes with these decoders (`lit1` is selected when the
/// previous output byte had bit 7 set; for 1-context headers `lit1` is `lit0`).
fn decode_with(n: usize, lit0: &Huff, lit1: &Huff, dist: &Huff, body: &[u8]) -> Option<Vec<u8>> {
    let t0: &[u16; 1 << FAST] = lit0.table.as_slice().try_into().ok()?;
    let t1: &[u16; 1 << FAST] = lit1.table.as_slice().try_into().ok()?;
    let dt: &[u16; 1 << FAST] = dist.table.as_slice().try_into().ok()?;
    let two_ctx = !core::ptr::eq(lit0, lit1);
    // Stream bits, LSB first: `buf` holds `nb` of them, `at` is the next
    // byte (past the end reads zeros; unpacking stops at the length).
    let (mut buf, mut nb, mut at) = (0u64, 0u32, 0usize);
    let mut out = vec![0u8; n];
    let dst = out.as_mut_slice();
    let mut pos = 0;
    let mut prev = 0u8;
    while pos < dst.len() {
        let (hi, e) = if two_ctx {
            let mut hit = None;
            for slot in &mut dst[pos..] {
                if nb < 15 {
                    (buf, nb, at) = refill(body, buf, nb, at);
                }
                let hi = prev >= 0x80;
                let t = if hi { t1 } else { t0 };
                #[allow(clippy::cast_possible_truncation, reason = "masked to FAST bits")]
                let e = t[(buf as usize) & ((1 << FAST) - 1)];
                if e.wrapping_sub(1) >= 0x0fff {
                    hit = Some((hi, e));
                    break;
                }
                let l = u32::from(e & 15);
                buf >>= l;
                nb -= l;
                #[allow(clippy::cast_possible_truncation, reason = "e < 0x1000")]
                let b = (e >> 4) as u8;
                *slot = b;
                prev = b;
                pos += 1;
            }
            let Some(pair) = hit else {
                return Some(out);
            };
            pair
        } else {
            // Fast 1-context literal run: skips context tracking and tests both
            // fast-table hit (`e != 0`) and literal (`s < 256`) in one compare.
            let mut hit = None;
            for slot in &mut dst[pos..] {
                if nb < 15 {
                    (buf, nb, at) = refill(body, buf, nb, at);
                }
                #[allow(clippy::cast_possible_truncation, reason = "masked to FAST bits")]
                let e = t0[(buf as usize) & ((1 << FAST) - 1)];
                if e.wrapping_sub(1) >= 0x0fff {
                    hit = Some(e);
                    break;
                }
                let l = u32::from(e & 15);
                buf >>= l;
                nb -= l;
                #[allow(clippy::cast_possible_truncation, reason = "e < 0x1000")]
                {
                    *slot = (e >> 4) as u8;
                }
                pos += 1;
            }
            let Some(e) = hit else {
                return Some(out);
            };
            (false, e)
        };
        let (s, l) = if e != 0 {
            (usize::from(e >> 4), u32::from(e & 15))
        } else {
            (if hi { lit1 } else { lit0 }).decode_slow(buf)?
        };
        buf >>= l;
        nb -= l;
        if s < 256 {
            #[allow(clippy::cast_possible_truncation, reason = "s < 256")]
            let b = s as u8;
            dst[pos] = b;
            prev = b;
            pos += 1;
            continue;
        }
        // Match tail needs at most 5 (len extra) + 15 (dist) + 13 (dist extra) = 33 bits.
        if nb < 33 {
            (buf, nb, at) = refill(body, buf, nb, at);
        }
        let k = s - 256;
        if k >= LEN_BASE.len() {
            return None;
        }
        let e = u32::from(LEN_EXTRA[k]);
        #[allow(clippy::cast_possible_truncation, reason = "e <= 5")]
        let len = usize::from(LEN_BASE[k]) + ((buf as usize) & ((1 << e) - 1));
        buf >>= e;
        nb -= e;
        #[allow(clippy::cast_possible_truncation, reason = "masked to FAST bits")]
        let de = dt[(buf as usize) & ((1 << FAST) - 1)];
        let (d, l) = if de != 0 {
            (usize::from(de >> 4), u32::from(de & 15))
        } else {
            dist.decode_slow(buf)?
        };
        buf >>= l;
        nb -= l;
        if d >= DIST_BASE.len() {
            return None;
        }
        let e = u32::from(DIST_EXTRA[d]);
        #[allow(clippy::cast_possible_truncation, reason = "e <= 13")]
        let back = usize::from(DIST_BASE[d]) + ((buf as usize) & ((1 << e) - 1));
        buf >>= e;
        nb -= e;
        if back > pos || pos + len > dst.len() {
            return None;
        }
        if back >= 8 && len <= 8 && pos + 8 <= dst.len() {
            let (head, tail) = dst.split_at_mut(pos);
            tail[..8].copy_from_slice(&head[pos - back..pos - back + 8]);
        } else if back >= len {
            dst.copy_within(pos - back..pos - back + len, pos);
        } else {
            for j in pos..pos + len {
                dst[j] = dst[j - back];
            }
        }
        pos += len;
        if two_ctx {
            prev = dst[pos - 1];
        }
    }
    Some(out)
}

// --------------------------------------------------------------- packing

struct BitOut {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl BitOut {
    fn put(&mut self, v: u32, bits: u32) {
        for i in 0..bits {
            self.acc |= ((v >> i) & 1) << self.n;
            self.n += 1;
            if self.n == 8 {
                self.out.push(u8::try_from(self.acc).unwrap_or(0));
                self.acc = 0;
                self.n = 0;
            }
        }
    }

    fn code(&mut self, code: u32, len: u8) {
        for i in (0..u32::from(len)).rev() {
            self.put(code >> i, 1);
        }
    }
}

#[derive(Clone, Copy)]
enum Token {
    Lit(u8),
    Match(usize, usize),
}

/// The code index for `v` in `base` (the last base not above it).
fn code_of(base: &[u16], v: usize) -> usize {
    base.iter()
        .rposition(|&b| usize::from(b) <= v)
        .unwrap_or_default()
}

/// Huffman code lengths for `freq`, at most [`MAX_BITS`].
fn lengths(freq: &[u64]) -> Vec<u8> {
    let mut freq = freq.to_vec();
    loop {
        let leaves: Vec<usize> = (0..freq.len()).filter(|&s| freq[s] > 0).collect();
        let mut lens = vec![0u8; freq.len()];
        if leaves.len() == 1 {
            lens[leaves[0]] = 1;
        }
        if leaves.len() <= 1 {
            return lens;
        }
        // Nodes: leaves first, then merges; `parent` links up.
        let mut weight: Vec<u64> = leaves.iter().map(|&s| freq[s]).collect();
        let mut parent = vec![usize::MAX; leaves.len()];
        let mut live: Vec<usize> = (0..leaves.len()).collect();
        while live.len() > 1 {
            live.sort_by_key(|&i| core::cmp::Reverse((weight[i], i)));
            let (Some(a), Some(b)) = (live.pop(), live.pop()) else {
                break;
            };
            let p = weight.len();
            weight.push(weight[a] + weight[b]);
            parent.push(usize::MAX);
            parent[a] = p;
            parent[b] = p;
            live.push(p);
        }
        let mut longest = 0;
        for (k, &s) in leaves.iter().enumerate() {
            let mut depth = 0;
            let mut i = k;
            while parent[i] != usize::MAX {
                i = parent[i];
                depth += 1;
            }
            longest = longest.max(depth);
            lens[s] = u8::try_from(depth).unwrap_or(u8::MAX);
        }
        if longest <= MAX_BITS {
            return lens;
        }
        for f in &mut freq {
            if *f > 0 {
                *f = (*f / 2).max(1);
            }
        }
    }
}

/// Canonical codes for `lens` (deflate's assignment).
fn codes(lens: &[u8]) -> Vec<u32> {
    let mut count = [0u32; MAX_BITS + 1];
    for &l in lens {
        count[usize::from(l)] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; MAX_BITS + 1];
    let mut code = 0;
    for bits in 1..=MAX_BITS {
        code = (code + count[bits - 1]) << 1;
        next[bits] = code;
    }
    lens.iter()
        .map(|&l| {
            let l = usize::from(l);
            if l == 0 {
                return 0;
            }
            let c = next[l];
            next[l] += 1;
            c
        })
        .collect()
}

/// The LZ77 tokens of `data`: hash chains over 3-byte prefixes, a 32 KiB
/// window, one step of lazy matching.
fn tokens(data: &[u8]) -> Vec<Token> {
    const WINDOW: usize = 32768;
    const CHAIN: usize = 1024;
    let hash = |i: usize| -> usize {
        (usize::from(data[i]) << 10 ^ usize::from(data[i + 1]) << 5 ^ usize::from(data[i + 2]))
            & 0x7fff
    };
    let mut head = vec![usize::MAX; 0x8000];
    let mut prev = vec![usize::MAX; data.len()];
    let longest = |i: usize, head: &[usize], prev: &[usize]| -> (usize, usize) {
        let mut best = (0, 0);
        if i + 3 > data.len() {
            return best;
        }
        let max = (data.len() - i).min(258);
        let mut cand = head[hash(i)];
        let mut steps = 0;
        while cand != usize::MAX && i - cand <= WINDOW && steps < CHAIN {
            let n = data[cand..]
                .iter()
                .zip(&data[i..i + max])
                .take_while(|(a, b)| a == b)
                .count();
            if n > best.0 {
                best = (n, i - cand);
                if n == max {
                    break;
                }
            }
            cand = prev[cand];
            steps += 1;
        }
        best
    };
    let insert = |i: usize, head: &mut [usize], prev: &mut [usize]| {
        if i + 3 <= data.len() {
            let h = hash(i);
            prev[i] = head[h];
            head[h] = i;
        }
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let (len, back) = longest(i, &head, &prev);
        if len >= 3 {
            insert(i, &mut head, &mut prev);
            let (next, _) = longest(i + 1, &head, &prev);
            if next > len {
                out.push(Token::Lit(data[i]));
                i += 1;
                continue;
            }
            out.push(Token::Match(len, back));
            for j in i + 1..i + len {
                insert(j, &mut head, &mut prev);
            }
            i += len;
        } else {
            insert(i, &mut head, &mut prev);
            out.push(Token::Lit(data[i]));
            i += 1;
        }
    }
    out
}

/// Code lengths for the symbols of `toks`.
fn token_lengths<'a>(toks: impl IntoIterator<Item = &'a Token>) -> (Vec<u8>, Vec<u8>) {
    let mut lit_freq = vec![0u64; NLIT];
    let mut dist_freq = vec![0u64; NDIST];
    for t in toks {
        match *t {
            Token::Lit(b) => lit_freq[usize::from(b)] += 1,
            Token::Match(len, back) => {
                lit_freq[256 + code_of(&LEN_BASE, len)] += 1;
                dist_freq[code_of(&DIST_BASE, back)] += 1;
            }
        }
    }
    (lengths(&lit_freq), lengths(&dist_freq))
}

/// Code lengths for the symbols of `toks`, split into two literal/length
/// contexts by whether the preceding output byte had bit 7 set (`>= 0x80`).
fn token_lengths_2ctx(parts: &[&[u8]], all_toks: &[Vec<Token>]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut lit0_freq = vec![0u64; NLIT];
    let mut lit1_freq = vec![0u64; NLIT];
    let mut dist_freq = vec![0u64; NDIST];
    for (&data, toks) in parts.iter().zip(all_toks) {
        let mut pos = 0usize;
        for t in toks {
            let lf = if pos > 0 && data[pos - 1] >= 0x80 {
                &mut lit1_freq
            } else {
                &mut lit0_freq
            };
            match *t {
                Token::Lit(b) => {
                    lf[usize::from(b)] += 1;
                    pos += 1;
                }
                Token::Match(len, back) => {
                    lf[256 + code_of(&LEN_BASE, len)] += 1;
                    dist_freq[code_of(&DIST_BASE, back)] += 1;
                    pos += len;
                }
            }
        }
    }
    (
        lengths(&lit0_freq),
        lengths(&lit1_freq),
        lengths(&dist_freq),
    )
}

/// Per position, the matches the window offers: `(n, back)` pairs by
/// growing `n`, `back` the nearest source for every length up to `n`.
fn matches(data: &[u8]) -> Vec<Vec<(usize, usize)>> {
    const WINDOW: usize = 32768;
    const CHAIN: usize = 1024;
    let hash = |i: usize| -> usize {
        (usize::from(data[i]) << 10 ^ usize::from(data[i + 1]) << 5 ^ usize::from(data[i + 2]))
            & 0x7fff
    };
    let mut head = vec![usize::MAX; 0x8000];
    let mut prev = vec![usize::MAX; data.len()];
    let mut out = Vec::with_capacity(data.len());
    for i in 0..data.len() {
        let mut here = Vec::new();
        if i + 3 <= data.len() {
            let max = (data.len() - i).min(258);
            let h = hash(i);
            let mut cand = head[h];
            let mut steps = 0;
            let mut best = 2;
            while cand != usize::MAX && i - cand <= WINDOW && steps < CHAIN {
                let n = data[cand..]
                    .iter()
                    .zip(&data[i..i + max])
                    .take_while(|(a, b)| a == b)
                    .count();
                if n > best {
                    best = n;
                    here.push((n, i - cand));
                    if n == max {
                        break;
                    }
                }
                cand = prev[cand];
                steps += 1;
            }
            prev[i] = head[h];
            head[h] = i;
        }
        out.push(here);
    }
    out
}

/// The cheapest tokens for `data` under the given code lengths (a
/// shortest path over positions). Pass `lit1_lens == lit0_lens` for
/// 1-context packing.
fn optimal(
    data: &[u8],
    found: &[Vec<(usize, usize)>],
    lit0_lens: &[u8],
    lit1_lens: &[u8],
    dist_lens: &[u8],
) -> Vec<Token> {
    let bits = |l: u8| if l == 0 { 16 } else { u64::from(l) };
    let dist_cost = |back: usize| {
        let d = code_of(&DIST_BASE, back);
        bits(dist_lens[d]) + u64::from(DIST_EXTRA[d])
    };
    let n = data.len();
    let mut cost = vec![0u64; n + 1];
    let mut step = vec![(1usize, 0usize); n];
    for i in (0..n).rev() {
        let lit_lens = if i > 0 && data[i - 1] >= 0x80 {
            lit1_lens
        } else {
            lit0_lens
        };
        let mut best = cost[i + 1] + bits(lit_lens[usize::from(data[i])]);
        let mut choice = (1, 0);
        let mut from = 3;
        for &(upto, back) in &found[i] {
            let dc = dist_cost(back);
            for len in from..=upto {
                let k = code_of(&LEN_BASE, len);
                let lc = bits(lit_lens[256 + k]) + u64::from(LEN_EXTRA[k]);
                let c = cost[i + len] + lc + dc;
                if c < best {
                    best = c;
                    choice = (len, back);
                }
            }
            from = upto + 1;
        }
        cost[i] = best;
        step[i] = choice;
    }
    let mut toks = Vec::new();
    let mut i = 0;
    while i < n {
        let (len, back) = step[i];
        if back == 0 {
            toks.push(Token::Lit(data[i]));
        } else {
            toks.push(Token::Match(len, back));
        }
        i += len;
    }
    toks
}

/// `data` packed for [`unpack`] (a build-time step; not used by the
/// engine at run time).
#[must_use]
pub fn pack(data: &[u8]) -> Vec<u8> {
    let mut toks = tokens(data);
    let (mut lit_lens, mut dist_lens) = token_lengths(&toks);
    let found = matches(data);
    for _ in 0..3 {
        toks = optimal(data, &found, &lit_lens, &lit_lens, &dist_lens);
        (lit_lens, dist_lens) = token_lengths(&toks);
    }
    let mut out = len_prefix(data.len());
    out.extend(header(&lit_lens, &dist_lens));
    emit(out, data, &toks, &lit_lens, &lit_lens, &dist_lens)
}

/// `parts` packed against one shared pair of Huffman codes: the shared
/// header, and each part for [`unpack_shared_bounded`] (its length, then
/// its bits). A build-time step.
#[must_use]
pub fn pack_shared(parts: &[&[u8]]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let found: Vec<_> = parts.iter().map(|d| matches(d)).collect();
    let toks: Vec<Vec<Token>> = parts.iter().map(|d| tokens(d)).collect();
    pack_shared_1ctx(parts, &found, toks)
}

fn pack_shared_1ctx(
    parts: &[&[u8]],
    found: &[Vec<Vec<(usize, usize)>>],
    mut toks: Vec<Vec<Token>>,
) -> (Vec<u8>, Vec<Vec<u8>>) {
    let (mut lit_lens, mut dist_lens) = token_lengths(toks.iter().flatten());
    for _ in 0..3 {
        toks = parts
            .iter()
            .zip(found)
            .map(|(d, f)| optimal(d, f, &lit_lens, &lit_lens, &dist_lens))
            .collect();
        (lit_lens, dist_lens) = token_lengths(toks.iter().flatten());
    }
    let out = parts
        .iter()
        .zip(&toks)
        .map(|(d, t)| emit(len_prefix(d.len()), d, t, &lit_lens, &lit_lens, &dist_lens))
        .collect();
    (header(&lit_lens, &dist_lens), out)
}

/// Like [`pack_shared`], also trying two literal/length Huffman tables split
/// by whether the preceding output byte had bit 7 set (`prev >= 0x80`, e.g.
/// LEB128 continuation bytes). Returns whichever of 1-context or 2-context
/// produces fewer total bytes (header + all parts). A build-time step.
#[must_use]
pub fn pack_shared_2ctx(parts: &[&[u8]]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let found: Vec<_> = parts.iter().map(|d| matches(d)).collect();
    let init: Vec<Vec<Token>> = parts.iter().map(|d| tokens(d)).collect();
    let mut toks = init.clone();
    let (mut lit0_lens, mut lit1_lens, mut dist_lens) = token_lengths_2ctx(parts, &toks);
    for _ in 0..3 {
        toks = parts
            .iter()
            .zip(&found)
            .map(|(d, f)| optimal(d, f, &lit0_lens, &lit1_lens, &dist_lens))
            .collect();
        (lit0_lens, lit1_lens, dist_lens) = token_lengths_2ctx(parts, &toks);
    }
    let hdr2 = header_2ctx(&lit0_lens, &lit1_lens, &dist_lens);
    let out2: Vec<Vec<u8>> = parts
        .iter()
        .zip(&toks)
        .map(|(d, t)| {
            emit(
                len_prefix(d.len()),
                d,
                t,
                &lit0_lens,
                &lit1_lens,
                &dist_lens,
            )
        })
        .collect();
    let (hdr1, out1) = pack_shared_1ctx(parts, &found, init);
    let size1 = hdr1.len() + out1.iter().map(Vec::len).sum::<usize>();
    let size2 = hdr2.len() + out2.iter().map(Vec::len).sum::<usize>();
    if size2 < size1 {
        (hdr2, out2)
    } else {
        (hdr1, out1)
    }
}

fn len_prefix(mut n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = u8::try_from(n & 0x7f).unwrap_or(0);
        n >>= 7;
        if n == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}

/// The code lengths, one nibble each.
fn header(lit_lens: &[u8], dist_lens: &[u8]) -> Vec<u8> {
    let all: Vec<u8> = lit_lens.iter().chain(dist_lens).copied().collect();
    all.chunks(2)
        .map(|pair| pair[0] | pair.get(1).copied().unwrap_or(0) << 4)
        .collect()
}

/// The 2-context code lengths (`lit0`, `lit1`, `dist`), one nibble each.
fn header_2ctx(lit0_lens: &[u8], lit1_lens: &[u8], dist_lens: &[u8]) -> Vec<u8> {
    let all: Vec<u8> = lit0_lens
        .iter()
        .chain(lit1_lens)
        .chain(dist_lens)
        .copied()
        .collect();
    all.chunks(2)
        .map(|pair| pair[0] | pair.get(1).copied().unwrap_or(0) << 4)
        .collect()
}

/// `out` followed by the bits of `toks`. Pass `lit1_lens == lit0_lens` for
/// 1-context packing.
fn emit(
    out: Vec<u8>,
    data: &[u8],
    toks: &[Token],
    lit0_lens: &[u8],
    lit1_lens: &[u8],
    dist_lens: &[u8],
) -> Vec<u8> {
    let (lit0_codes, lit1_codes, dist_codes) =
        (codes(lit0_lens), codes(lit1_lens), codes(dist_lens));
    let mut w = BitOut { out, acc: 0, n: 0 };
    let mut pos = 0usize;
    for t in toks {
        let (lc, ll) = if pos > 0 && data[pos - 1] >= 0x80 {
            (&lit1_codes, lit1_lens)
        } else {
            (&lit0_codes, lit0_lens)
        };
        match *t {
            Token::Lit(b) => {
                let s = usize::from(b);
                w.code(lc[s], ll[s]);
                pos += 1;
            }
            Token::Match(len, back) => {
                let k = code_of(&LEN_BASE, len);
                w.code(lc[256 + k], ll[256 + k]);
                w.put(
                    u32::try_from(len - usize::from(LEN_BASE[k])).unwrap_or(0),
                    u32::from(LEN_EXTRA[k]),
                );
                let d = code_of(&DIST_BASE, back);
                w.code(dist_codes[d], dist_lens[d]);
                w.put(
                    u32::try_from(back - usize::from(DIST_BASE[d])).unwrap_or(0),
                    u32::from(DIST_EXTRA[d]),
                );
                pos += len;
            }
        }
    }
    if w.n > 0 {
        w.out.push(u8::try_from(w.acc).unwrap_or(0));
    }
    w.out
}

#[cfg(test)]
mod tests {
    use super::{
        FAST, HEADER, HEADER_2CTX, NLIT, Tables, admit_shared, pack, pack_shared, pack_shared_2ctx,
        unpack, unpack_bounded, unpack_shared_bounded,
    };
    use crate::DecodeError;
    use alloc::vec::Vec;

    #[test]
    fn round_trips() {
        let mut long = Vec::new();
        for i in 0..6_000u32 {
            long.push((i * 7 % 251) as u8);
            if i % 3 == 0 {
                long.extend_from_slice(b"__init__ self");
            }
        }
        for data in [
            &b""[..],
            b"a",
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            b"abcabcabd",
            &long,
        ] {
            let p = pack(data);
            assert_eq!(unpack(&p).as_deref(), Some(data));
            if !data.is_empty() {
                let allowance = data.len() as u64 - 1;
                let mut budget = allowance;
                assert_eq!(unpack_bounded(&p, &mut budget), Err(DecodeError::TooLarge));
                assert_eq!(budget, allowance);
            }
            let allowance = data.len() as u64 + (64 << 10);
            let mut budget = allowance;
            assert_eq!(unpack_bounded(&p, &mut budget).ok().as_deref(), Some(data));
            assert!(allowance - budget >= data.len() as u64);
        }
        assert!(pack(&long).len() < long.len() / 4);
    }

    #[test]
    fn shared_parts_round_trip_alone() {
        let parts: [&[u8]; 4] = [
            b"",
            b"alpha beta alpha beta",
            b"zzzz",
            b"beta gamma \x00\xff beta",
        ];
        let (header, packed) = pack_shared(&parts);
        for (p, data) in packed.iter().zip(parts) {
            let mut budget = u64::MAX;
            assert_eq!(
                unpack_shared_bounded(&header, p, &mut budget).as_deref(),
                Ok(data)
            );
            for cut in 0..p.len() {
                let _ = unpack_shared_bounded(&header, &p[..cut], &mut u64::MAX.clone());
            }
            if !data.is_empty() {
                let mut tight = data.len() as u64 - 1;
                assert_eq!(
                    unpack_shared_bounded(&header, p, &mut tight),
                    Err(DecodeError::TooLarge)
                );
            }
        }
        let mut budget = u64::MAX;
        assert!(unpack_shared_bounded(&header[1..], &packed[1], &mut budget).is_err());
    }

    #[test]
    fn tables_match_unpack_shared() {
        // A skewed, unrepetitive part, so that rare bytes get codes longer
        // than the decoder's lookup table.
        let mut x = 1u32;
        let skewed: Vec<u8> = (0..20_000)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let [_, r, b, _] = x.to_le_bytes();
                if r.is_multiple_of(64) { b } else { r % 6 }
            })
            .collect();
        let parts: [&[u8]; 4] = [b"alpha beta alpha beta", &skewed, b"", b"beta \xff beta"];
        let (header, packed) = pack_shared(&parts);
        let lens: Vec<u8> = header.iter().flat_map(|&b| [b & 15, b >> 4]).collect();
        assert!(lens[..NLIT].iter().any(|&l| u32::from(l) > FAST));
        let tables = Tables::new(&header);
        assert!(tables.is_some());
        let Some(tables) = tables else { return };
        for (p, data) in packed.iter().zip(parts) {
            let (mut a, mut b) = (1u64 << 30, 1u64 << 30);
            assert_eq!(tables.unpack_bounded(p, &mut a).as_deref(), Ok(data));
            assert_eq!(
                unpack_shared_bounded(&header, p, &mut b).as_deref(),
                Ok(data)
            );
            assert_eq!(a, b);
            if !data.is_empty() {
                let mut tight = data.len() as u64 - 1;
                assert_eq!(
                    tables.unpack_bounded(p, &mut tight),
                    Err(DecodeError::TooLarge)
                );
                assert_eq!(tight, data.len() as u64 - 1);
            }
            for cut in 0..p.len().min(64) {
                let _ = tables.unpack_bounded(&p[..cut], &mut u64::MAX.clone());
            }
        }
        assert!(Tables::new(&header[1..]).is_none());
    }

    #[test]
    fn shared_2ctx_beats_1ctx_on_leb128_and_round_trips() {
        // Synthetic LEB128-like stream: low bytes spread over 0..256,
        // continuation bytes after `>= 0x80` concentrated in `1..=6`.
        let mut x = 7u32;
        let mut leb_a = Vec::new();
        let mut leb_b = Vec::new();
        for out in [&mut leb_a, &mut leb_b] {
            for _ in 0..4_000 {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let v = (x >> 16) % 900;
                if v < 128 {
                    out.push(u8::try_from(v).unwrap_or(0));
                } else {
                    out.push(u8::try_from(v & 0x7f).unwrap_or(0) | 0x80);
                    out.push(u8::try_from(v >> 7).unwrap_or(0));
                }
            }
        }
        // Include an edge case with repeated `>= 0x80` matches and empty part.
        let repeat = b"\x85\x02\x85\x02\x85\x02\x85\x02\x85\x02\x85\x02";
        let parts: [&[u8]; 4] = [&leb_a, &leb_b, repeat, b""];
        let (h1, p1) = pack_shared(&parts);
        let (h2, p2) = pack_shared_2ctx(&parts);
        assert_eq!(h1.len(), HEADER);
        assert_eq!(h2.len(), HEADER_2CTX);
        let size1 = h1.len() + p1.iter().map(Vec::len).sum::<usize>();
        let size2 = h2.len() + p2.iter().map(Vec::len).sum::<usize>();
        assert!(size2 < size1, "expected 2ctx ({size2}) < 1ctx ({size1})");

        let tables = Tables::new(&h2);
        assert!(tables.is_some());
        let Some(tables) = tables else { return };
        let t1 = Tables::new(&h1);
        assert!(t1.is_some());
        let Some(t1) = t1 else { return };
        assert!(tables.bytes() > t1.bytes());

        for (p, data) in p2.iter().zip(parts) {
            let (mut a, mut b, mut c) = (1u64 << 30, 1u64 << 30, 1u64 << 30);
            assert_eq!(tables.unpack_bounded(p, &mut a).as_deref(), Ok(data));
            assert_eq!(unpack_shared_bounded(&h2, p, &mut b).as_deref(), Ok(data));
            assert_eq!(admit_shared(&h2, p, &mut c), Ok(()));
            assert_eq!(a, b);
            assert_eq!(a, c);
            if !data.is_empty() {
                let mut tight = data.len() as u64 - 1;
                assert_eq!(
                    tables.unpack_bounded(p, &mut tight),
                    Err(DecodeError::TooLarge)
                );
                assert_eq!(tight, data.len() as u64 - 1);
                assert_eq!(admit_shared(&h2, p, &mut tight), Err(DecodeError::TooLarge));
            }
            for cut in 0..p.len().min(64) {
                let _ = tables.unpack_bounded(&p[..cut], &mut u64::MAX.clone());
            }
        }

        // Tiny / empty parts fall back to the 1-context header.
        let (h_small, p_small) = pack_shared_2ctx(&[b"", b"hello"]);
        assert_eq!(h_small.len(), HEADER);
        assert_eq!(
            unpack_shared_bounded(&h_small, &p_small[1], &mut u64::MAX.clone()).as_deref(),
            Ok(&b"hello"[..])
        );
    }

    #[test]
    fn tables_shared_strings_round_trip_and_charge_budget() {
        let words = ["self", "__init__", "value", "items", "key"];
        let mut raw = Vec::new();
        let mut text_len = 0u16;
        for w in words {
            raw.extend_from_slice(w.as_bytes());
            text_len += u16::try_from(w.len()).unwrap_or(0);
        }
        for w in words {
            raw.push(u8::try_from(w.len()).unwrap_or(0));
        }
        raw.extend_from_slice(&text_len.to_le_bytes());

        let (header, packed) = pack_shared(&[b"self value key other", &raw]);
        let tables = Tables::new_with_strings(&header, &packed[1]);
        assert!(tables.is_some());
        let Some(tables) = tables else { return };

        // Tight budget fails with TooLarge without modifying budget.
        let mut tight = 10u64;
        assert_eq!(
            tables.shared_strings(&mut tight).err(),
            Some(DecodeError::TooLarge)
        );
        assert_eq!(tight, 10);

        // Roomy budget succeeds and deducts identically on repeated calls.
        let (mut b1, mut b2) = (1u64 << 20, 1u64 << 20);
        let s1 = tables.shared_strings(&mut b1);
        assert!(s1.is_ok());
        let Ok(s1) = s1 else { return };
        assert_eq!(s1.len(), words.len());
        let s2 = tables.shared_strings(&mut b2);
        assert!(s2.is_ok());
        assert_eq!(b1, b2);
        assert!(b1 < (1u64 << 20));

        // Corrupt strings tail is rejected.
        assert!(Tables::new_with_strings(&header, &packed[0]).is_none());
    }

    #[test]
    fn rejects_malformed_input() {
        let p = pack(b"hello hello hello hello");
        for cut in 0..p.len() {
            let _ = unpack(&p[..cut]);
        }
        assert_eq!(unpack(&[0x80, 0x80, 0x80, 0x80, 0x01]), None);
    }
}
