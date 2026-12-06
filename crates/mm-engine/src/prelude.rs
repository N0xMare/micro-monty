//! The prelude's lazy units (docs/spec.md §12). `build.rs` splits
//! `prelude.py` into units, packed in chunks: top-level functions, classes
//! of methods and literals, instances of those classes and aliases. A
//! session loads a unit on the first lookup of its name and builds its
//! value in Rust; no Python runs. A session starts with only the prelude's
//! natives, `_MISSING` and `__name__` bound.

use crate::types::T;
use crate::types::ty;
use crate::vm::{
    DecodedModule, GSLOT_PRELUDE, ModuleCache, PreludeChunk, Raised, Unpackers, Vm, decoders,
};
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use mm_compile::bytecode::Program;
use mm_compile::section::COUNT;
use mm_compile::{DecodeError, SharedStrings};
use mm_core::Value;

/// Unit kinds.
const FUNC: u16 = 0;
const CLASS: u16 = 1;
const INST: u16 = 2;
const ALIAS: u16 = 3;
const VALUE: u16 = 4;

include!(concat!(env!("OUT_DIR"), "/prelude_units.rs"));

/// Prelude functions that are builtins: put in the builtins on their first
/// lookup.
#[doc(hidden)]
pub const AS_BUILTINS: [&str; 10] = [
    "__import__",
    "map",
    "filter",
    "open",
    "help",
    "exit",
    "quit",
    "input",
    "globals",
    "locals",
];

/// How many chunks the prelude's units are packed in.
pub const PRELUDE_CHUNKS: usize = CHUNK_END.len();

/// How many units the prelude has.
pub const PRELUDE_UNITS: usize = UNITS.len();

/// Parts per chunk: the nine program sections of its units, then their
/// records.
pub(crate) const PARTS: usize = COUNT + 1;

/// The part holding a chunk's unit records.
const RECORDS: usize = PARTS - 1;

/// The most one chunk's unpacking holds at once: its parts, at most
/// `CHUNK_BYTES` (the build's bound), and one part's decoder workspace
/// (`unpack_parts`). A session reserves it from its start (`Vm::new`), so
/// its first unit lookup, which may come at the memory limit (a chunked
/// native's hand-off to `_steps`), is never refused for room it has not
/// reserved: with nothing unpacked yet, a fill to the limit left under the
/// 10 KB a chunk takes and refused `bytes.count` of 8 MiB on 3 of 280
/// limits \[M\]. Almost every session reaches the prelude and so held this
/// much anyway, from its first lookup on.
#[must_use]
pub(crate) fn unpack_bound() -> u64 {
    CHUNK_BYTES as u64 + mm_compile::pack::workspace()
}

/// The packed prelude's hash, for the build fingerprint: the same with
/// and without `host-bundle`.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn fingerprint() -> u64 {
    PRELUDE_HASH
}

/// The parts of a chunk, a bit each: all of them, and those a restore
/// reads (all but the instructions, [`mm_compile::section::OP`] on).
const ALL_PARTS: u16 = (1 << PARTS) - 1;
const META_PARTS: u16 = ((1 << mm_compile::section::OP) - 1) | (1 << RECORDS);

/// The parts of chunk `chunk` that `want` names, unpacked within
/// `budget`; the others are left empty, charged as if unpacked. With
/// `host-bundle`, its packed bytes come from `cache`'s bundle.
#[cfg_attr(mm_shipped, optimize(size))]
fn unpack_parts(
    chunk: usize,
    cache: Option<&dyn ModuleCache>,
    unpackers: &mut Unpackers,
    budget: &mut u64,
    want: u16,
) -> Result<Box<[Vec<u8>]>, DecodeError> {
    let end = *CHUNK_END.get(chunk).ok_or(DecodeError::Invalid)? as usize;
    let start = match chunk {
        0 => HEADER,
        c => CHUNK_END[c - 1] as usize,
    };
    // With `host-bundle`, the host's bundle region 0: the chunks after
    // the headers. Default builds have no such path at all.
    #[cfg(feature = "host-bundle")]
    let fetched = {
        let mut b = alloc::vec![0; end.saturating_sub(start)];
        let at = u32::try_from(start - HEADER).map_err(|_| DecodeError::Invalid)?;
        if !cache.is_some_and(|c| c.bundle(0, at, &mut b)) {
            return Err(DecodeError::Invalid);
        }
        b
    };
    #[cfg(feature = "host-bundle")]
    let packed = fetched.as_slice();
    #[cfg(not(feature = "host-bundle"))]
    let packed = {
        let _ = cache;
        CHUNKS.get(start..end).ok_or(DecodeError::Invalid)?
    };
    let mut r = Rd(packed);
    let mut lens = [0usize; PARTS];
    for len in &mut lens[..PARTS - 1] {
        *len = r.len().ok_or(DecodeError::Invalid)?;
    }
    let mut parts = alloc::vec![Vec::new(); PARTS].into_boxed_slice();
    for (k, len) in lens.into_iter().enumerate() {
        // The last part is the rest.
        let len = if k == PARTS - 1 { r.0.len() } else { len };
        let part = r.take(len).ok_or(DecodeError::Invalid)?;
        let start = if k == 0 { 0 } else { HEADER_END[k - 1] };
        let header = CHUNKS
            .get(start..HEADER_END[k])
            .ok_or(DecodeError::Invalid)?;
        if want & 1 << k == 0 {
            mm_compile::pack::admit_shared(header, part, budget)?;
        } else {
            parts[k] =
                decoders(COUNT + k, header, &[], cache, unpackers)?.unpack_bounded(part, budget)?;
        }
        // One part's decoders at a time: all but the last give their
        // workspace back, so the chunk peaks at its parts plus one.
        if k < PARTS - 1 {
            *budget = budget.saturating_add(mm_compile::pack::workspace());
        }
    }
    Ok(parts)
}

/// The parts of `c`.
#[cfg_attr(mm_shipped, optimize(size))]
fn parts_of(c: &PreludeChunk) -> [&[u8]; PARTS] {
    core::array::from_fn(|k| c.parts[k].as_slice())
}

/// The program sections and the rest of the record of the unit whose
/// record is at `at`, `len` long, in `parts`' records: those of the parts
/// `want` names, the others left empty.
#[cfg_attr(mm_shipped, optimize(size))]
fn locate<'a>(
    parts: &[&'a [u8]; PARTS],
    at: usize,
    len: usize,
    want: u16,
) -> Option<([&'a [u8]; COUNT], Rd<'a>)> {
    let records = parts[RECORDS];
    // The units before it in the chunk: where its sections start.
    let mut offsets = [0usize; COUNT];
    let mut r = Rd(records.get(..at)?);
    while !r.0.is_empty() {
        let n = r.len()?;
        let mut rec = Rd(r.take(n)?);
        for o in &mut offsets {
            *o = o.checked_add(rec.len()?)?;
        }
    }
    let mut r = Rd(records.get(at..at.checked_add(len)?)?);
    let _ = r.len()?;
    let mut sections: [&[u8]; COUNT] = [&[]; COUNT];
    for (k, s) in sections.iter_mut().enumerate() {
        let n = r.len()?;
        if want & 1 << k != 0 {
            *s = parts[k].get(offsets[k]..offsets[k].checked_add(n)?)?;
        }
    }
    Some((sections, r))
}

/// Every function and class unit's program (for tests); `None` if the
/// build's encoding is corrupt.
#[must_use]
#[cfg_attr(mm_shipped, optimize(size))]
pub fn prelude_programs() -> Option<Vec<Program>> {
    let mut out = Vec::new();
    let mut unpackers = None;
    for c in 0..CHUNK_END.len() {
        let owned = unpack_parts(c, None, &mut unpackers, &mut { u64::MAX }, ALL_PARTS).ok()?;
        let parts: [&[u8]; PARTS] = core::array::from_fn(|k| owned[k].as_slice());
        for u in UNITS
            .iter()
            .filter(|u| matches!(u[4], FUNC | CLASS) && usize::from(u[1]) == c)
        {
            let (sections, _) = locate(&parts, usize::from(u[2]), usize::from(u[3]), ALL_PARTS)?;
            let shared = SharedStrings::new(TEXT, ENDS);
            out.push(Program::decode_sections(&sections, shared, &mut { u64::MAX }).ok()?);
        }
    }
    Some(out)
}

/// The program of the function or class unit whose record is at offset
/// `unit[1]` of chunk `unit[0]`'s records, for a restored image's
/// `CODE_PRELUDE` codes; `Invalid` unless such a unit's record starts
/// there. From `cache` when it holds it; else decoded from its chunk (the
/// cache's, or unpacked), and both offered to it. Its workspace is the
/// most the unpacking or the decode held, the same either way; `TooLarge`
/// if that is over `budget`. With `deferred`, a decoded program leaves its
/// instructions out ([`Vm::load_bytecode`] decodes them on first use),
/// charged all the same, and takes a cached program either way; a chunk
/// unpacked without them is not offered to the cache but kept in
/// `deferred` for the next unit. Without it, a cached program without its
/// instructions is decoded again, and offered in its place.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn unit_program(
    unit: [u16; 2],
    cache: Option<&dyn ModuleCache>,
    unpackers: &mut Unpackers,
    budget: u64,
    deferred: Option<&mut Option<(u16, Arc<PreludeChunk>)>>,
) -> Result<Arc<DecodedModule>, DecodeError> {
    let [chunk, at] = unit;
    let (i, len) = UNITS
        .iter()
        .enumerate()
        .find(|(_, u)| u[1] == chunk && u[2] == at && matches!(u[4], FUNC | CLASS))
        .map(|(i, u)| (i, usize::from(u[3])))
        .ok_or(DecodeError::Invalid)?;
    let lazy = deferred.is_some();
    if let Some(p) = cache
        .and_then(|c| c.prelude_unit(i))
        .filter(|p| lazy || !p.deferred())
    {
        return if p.workspace > budget {
            Err(DecodeError::TooLarge)
        } else {
            Ok(p)
        };
    }
    let c = match (cache.and_then(|c| c.prelude_chunk(chunk.into())), deferred) {
        (Some(c), _) if c.workspace > budget => return Err(DecodeError::TooLarge),
        (Some(c), _) => c,
        (None, Some(Some((k, c)))) if *k == chunk => {
            if c.workspace > budget {
                return Err(DecodeError::TooLarge);
            }
            c.clone()
        }
        (None, kept) => {
            let mut remaining = budget;
            let want = if lazy { META_PARTS } else { ALL_PARTS };
            let parts = unpack_parts(chunk.into(), cache, unpackers, &mut remaining, want)?;
            let c = Arc::new(PreludeChunk {
                parts,
                workspace: budget - remaining,
            });
            match (kept, cache) {
                (Some(kept), _) => *kept = Some((chunk, c.clone())),
                (None, Some(cache)) => cache.offer_prelude_chunk(chunk.into(), &c),
                (None, None) => {}
            }
            c
        }
    };
    let want = if lazy { META_PARTS } else { ALL_PARTS };
    let (sections, _) = locate(&parts_of(&c), at.into(), len, want).ok_or(DecodeError::Invalid)?;
    let mut remaining = budget;
    let shared = SharedStrings::new(TEXT, ENDS);
    let program = if lazy {
        Program::decode_sections_deferred(&sections, shared, &mut remaining)?
    } else {
        Program::decode_sections(&sections, shared, &mut remaining)?
    };
    let p = Arc::new(DecodedModule {
        program,
        workspace: c.workspace.max(budget - remaining),
    });
    if let Some(cache) = cache {
        cache.offer_prelude_unit(i, &p);
    }
    Ok(p)
}

/// The name of unit `i`.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn name_of(i: usize) -> &'static str {
    let start = if i == 0 { 0 } else { UNITS[i - 1][0] as usize };
    NAMES.get(start..UNITS[i][0] as usize).unwrap_or("")
}

/// The unit named `name`.
#[cfg_attr(mm_shipped, optimize(size))]
fn unit(name: &str) -> Option<&'static [u16; 5]> {
    let (mut lo, mut hi) = (0, UNITS.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match name_of(mid).cmp(name) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => return Some(&UNITS[mid]),
        }
    }
    None
}

/// Compile-time unit index for a native module recipe.
#[allow(clippy::cast_possible_truncation, reason = "checked unit table bound")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) const fn unit_index(name: &str) -> Option<u16> {
    assert!(UNITS.len() <= u16::MAX as usize);
    let text = NAMES.as_bytes();
    let name = name.as_bytes();
    let (mut i, mut start) = (0, 0);
    while i < UNITS.len() {
        let end = UNITS[i][0] as usize;
        if end - start == name.len() {
            let mut j = 0;
            while j < name.len() && text[start + j] == name[j] {
                j += 1;
            }
            if j == name.len() {
                return Some(i as u16);
            }
        }
        i += 1;
        start = end;
    }
    None
}

/// A unit record being read (`build.rs`'s `record`); `None` if it is
/// malformed.
struct Rd<'a>(&'a [u8]);

impl<'a> Rd<'a> {
    #[cfg_attr(mm_shipped, optimize(size))]
    fn byte(&mut self) -> Option<u8> {
        let (&b, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(b)
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (b, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(b)
    }

    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn uleb(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    fn len(&mut self) -> Option<usize> {
        usize::try_from(self.uleb()?).ok()
    }

    fn str(&mut self) -> Option<&'a str> {
        let n = self.len()?;
        core::str::from_utf8(self.take(n)?).ok()
    }
}

impl Vm {
    /// Binds what the prelude's globals start with: its natives, `_MISSING`
    /// and `__name__`.
    pub(crate) fn init_prelude(&mut self) -> Result<(), Raised> {
        let ns = self.code.prelude_globals;
        let k = self.intern_hot("_MISSING")?;
        let m = self.render.missing;
        self.dict_set(ns, k, m)?;
        for &i in &crate::builtins::PRELUDE_FNS {
            let k = self.intern_hot(crate::builtins::NATIVES[usize::from(i)].name())?;
            self.dict_set(ns, k, Value::native(u32::from(i)))?;
        }
        let k = self.intern_hot("__name__")?;
        let v = self.intern_hot(PRELUDE_NAME)?;
        self.dict_set(ns, k, v)
    }

    /// Prelude global `name` (interned): bound, or built from its unit.
    pub(crate) fn prelude_get(&mut self, name: Value) -> Result<Option<Value>, Raised> {
        match self.dict_get_str(self.code.prelude_globals, name) {
            Some(v) => Ok(Some(v)),
            None => self.prelude_unit(name),
        }
    }

    /// Builtin `name` (interned), putting a prelude function that is a
    /// builtin there on its first lookup.
    pub(crate) fn builtin_get(&mut self, name: Value) -> Result<Option<Value>, Raised> {
        if let Some(v) = self.dict_get(self.code.builtins, name)? {
            return Ok(Some(v));
        }
        if !AS_BUILTINS.contains(&self.str_ref_hot(name)) {
            return Ok(None);
        }
        let Some(f) = self.prelude_get(name)? else {
            return Ok(None);
        };
        let b = self.code.builtins;
        self.dict_set(b, name, f)?;
        Ok(Some(f))
    }

    /// Builds the unit named `name` (interned, not yet bound) and binds it
    /// in the prelude globals; `None` if no unit has that name.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn prelude_unit(&mut self, name: Value) -> Result<Option<Value>, Raised> {
        let Some(&[_, chunk, at, len, kind]) = unit(self.str_ref_hot(name)) else {
            // The asyncio types (docs/spec.md §8.5) and lazy index natives.
            let v = match self.str_ref_hot(name) {
                "CancelledError" => self.type_obj(T::CancelledError),
                "InvalidStateError" => self.type_obj(T::InvalidStateError),
                "Task" => self.type_obj(T::Task),
                "_AioFuture" => self.type_obj(T::Future),
                "coroutine" => self.type_obj(T::coroutine),
                "locals" => Value::native(crate::builtins::LOCALS),
                "_class_slot" => Value::native(crate::builtins::CLASS_SLOT),
                "_index_callable" => Value::native(crate::builtins::INDEX_CALLABLE),
                _ => return Ok(None),
            };
            let g = self.code.prelude_globals;
            self.dict_set(g, name, v)?;
            return Ok(Some(v));
        };
        let v = if kind == ALIAS {
            let other = self.intern_hot(name_of(chunk as usize))?;
            match self.prelude_get(other)? {
                Some(v) => v,
                None => return Ok(None),
            }
        } else {
            let c = self.unpack_chunk(chunk)?;
            let built = match locate(&parts_of(&c), at.into(), len.into(), ALL_PARTS) {
                Some((sections, mut r)) => {
                    self.build_unit(name, kind, [chunk, at], &sections, &mut r)?
                }
                None => None,
            };
            match built {
                Some(v) => v,
                None => return Err(self.err(T::SystemError, "micro-monty: the prelude is corrupt")),
            }
        };
        let g = self.code.prelude_globals;
        self.dict_set(g, name, v)?;
        Ok(Some(v))
    }

    /// Prelude globals `names`, as `prelude_get` of each in turn returns
    /// them and in the same order, but unpacking each chunk once: the
    /// records of the units still to build are copied out chunk by chunk,
    /// within the same bounded workspace, then built in `names`' order.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn prelude_get_all(&mut self, names: &[&str]) -> Result<Vec<Option<Value>>, Raised> {
        let mut keys = Vec::with_capacity(names.len());
        let mut todo = Vec::new();
        for (i, n) in names.iter().enumerate() {
            let k = self.intern(n)?;
            keys.push(k);
            if self.dict_get_str(self.code.prelude_globals, k).is_none()
                && let Some(&[_, chunk, at, len, kind]) = unit(n)
                && kind != ALIAS
            {
                todo.push((chunk, at, len, i));
            }
        }
        // By chunk (an insertion sort: a few dozen names, and no new sort
        // instantiation in the binary).
        for i in 1..todo.len() {
            let mut k = i;
            while k > 0 && todo[k - 1] > todo[k] {
                todo.swap(k - 1, k);
                k -= 1;
            }
        }
        // Each unit copied out as its sections, then its record, with
        // where each part ends.
        let mut records: Vec<Option<(Vec<u8>, [usize; PARTS])>> = alloc::vec![None; names.len()];
        // Each unit's chunk and record offset, which its code is named by.
        let mut places = alloc::vec![[0u16; 2]; names.len()];
        let mut copied = 0u64;
        let mut held: Option<(u16, Arc<PreludeChunk>)> = None;
        for &(chunk, at, len, i) in &todo {
            let c = match held.take() {
                Some((n, c)) if n == chunk => c,
                _ => self.unpack_chunk_with(chunk, copied)?,
            };
            let parts = parts_of(&c);
            places[i] = [chunk, at];
            let (at, len) = (usize::from(at), usize::from(len));
            if let Some((sections, _)) = locate(&parts, at, len, ALL_PARTS)
                && let Some(record) = parts[RECORDS].get(at..at + len)
            {
                let size = sections.iter().map(|s| s.len()).sum::<usize>() + record.len();
                let mut flat = Vec::with_capacity(size);
                let mut ends = [0; PARTS];
                for (s, end) in sections.iter().chain([&record]).zip(&mut ends) {
                    flat.extend_from_slice(s);
                    *end = flat.len();
                }
                copied += flat.len() as u64;
                records[i] = Some((flat, ends));
            }
            held = Some((chunk, c));
        }
        drop(held);
        let mut out = Vec::with_capacity(names.len());
        for (i, &k) in keys.iter().enumerate() {
            if let Some(v) = self.dict_get_str(self.code.prelude_globals, k) {
                out.push(Some(v));
                continue;
            }
            let Some(rec) = records[i].take() else {
                out.push(self.prelude_unit(k)?);
                continue;
            };
            let kind = unit(names[i]).map_or(VALUE, |u| u[4]);
            let (flat, ends) = &rec;
            let parts: [&[u8]; PARTS] = core::array::from_fn(|k| {
                let start = if k == 0 { 0 } else { ends[k - 1] };
                flat.get(start..ends[k]).unwrap_or(&[])
            });
            let built = match locate(&parts, 0, parts[RECORDS].len(), ALL_PARTS) {
                Some((sections, mut r)) => {
                    self.build_unit(k, kind, places[i], &sections, &mut r)?
                }
                None => None,
            };
            let Some(v) = built else {
                return Err(self.err(T::SystemError, "micro-monty: the prelude is corrupt"));
            };
            let g = self.code.prelude_globals;
            self.dict_set(g, k, v)?;
            out.push(Some(v));
        }
        Ok(out)
    }

    /// Chunk `chunk`, unpacked within the same bounded workspace as a
    /// bundled module's decode.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn unpack_chunk(&mut self, chunk: u16) -> Result<Arc<PreludeChunk>, Raised> {
        self.unpack_chunk_with(chunk, 0)
    }

    /// [`Self::unpack_chunk`], with `extra` more bytes of workspace held
    /// beside it. A chunk from the engine's cache is charged the workspace
    /// its unpacking took, so the session behaves the same either way.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn unpack_chunk_with(&mut self, chunk: u16, extra: u64) -> Result<Arc<PreludeChunk>, Raised> {
        let allowance = self
            .heap
            .available_bytes()
            .saturating_add(self.modules.std_scratch);
        let Some(mut remaining) = allowance.checked_sub(extra) else {
            let _ = self.heap.refuse(self.heap.memory_limit());
            return Err(self.err(T::MemoryError, ""));
        };
        let cache = self.host.module_cache.clone();
        let c = if let Some(c) = cache.as_deref().and_then(|c| c.prelude_chunk(chunk.into())) {
            let Some(left) = remaining.checked_sub(c.workspace) else {
                let _ = self.heap.refuse(self.heap.memory_limit());
                return Err(self.err(T::MemoryError, ""));
            };
            remaining = left;
            c
        } else {
            let before = remaining;
            let parts = unpack_parts(
                chunk.into(),
                cache.as_deref(),
                &mut self.modules.unpackers,
                &mut remaining,
                ALL_PARTS,
            )
            .map_err(|e| self.decode_error(e))?;
            let c = Arc::new(PreludeChunk {
                parts,
                workspace: before - remaining,
            });
            if let Some(cache) = cache {
                cache.offer_prelude_chunk(chunk.into(), &c);
            }
            c
        };
        // Charged when it grows, not at the next load: an image's restore
        // computes the code charge from what it holds, and the session that
        // went on must be charged the same.
        let used = allowance - remaining;
        self.modules.prelude_unpack = self.modules.prelude_unpack.max(used);
        if used > self.modules.std_scratch {
            self.modules.std_scratch = used;
            self.reserve_code(0)?;
        }
        Ok(c)
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn decode_error(&mut self, e: DecodeError) -> Raised {
        match e {
            DecodeError::TooLarge => {
                let _ = self.heap.refuse(self.heap.memory_limit());
                self.err(T::MemoryError, "")
            }
            DecodeError::Invalid => self.err(T::SystemError, "micro-monty: the prelude is corrupt"),
        }
    }

    /// The value of the unit record `r` of kind `kind`, the unit at `unit`
    /// (its chunk and record offset); `None` if the record is malformed.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn build_unit(
        &mut self,
        name: Value,
        kind: u16,
        unit: [u16; 2],
        sections: &[&[u8]; COUNT],
        r: &mut Rd<'_>,
    ) -> Result<Option<Value>, Raised> {
        let first = if sections.iter().all(|s| s.is_empty()) {
            0
        } else {
            let allowance = self
                .heap
                .available_bytes()
                .saturating_add(self.modules.std_scratch);
            let mut remaining = allowance;
            let shared = SharedStrings::new(TEXT, ENDS);
            let prog = Program::decode_sections(sections, shared, &mut remaining)
                .map_err(|e| self.decode_error(e))?;
            let old_scratch = self.modules.std_scratch;
            self.modules.std_scratch = old_scratch.max(allowance - remaining);
            let first = u32::try_from(self.code.codes.len()).unwrap_or(u32::MAX);
            if let Err(e) = self.load_in(&prog, "<prelude>", "", GSLOT_PRELUDE) {
                self.modules.std_scratch = old_scratch;
                self.reserve_code(0)?;
                return Err(e);
            }
            // Images name its code by the unit (`CODE_PRELUDE`).
            if let Some(s) = self.code.sources.last_mut() {
                s.unit = Some(unit);
            }
            first
        };
        match kind {
            FUNC => self.build_unit_func(first, r),
            CLASS => {
                let c = self.build_unit_class(name, first, r)?;
                // Every reset shares it (`Vm::is_shared_class`).
                if let Some(c) = c {
                    self.mark_shared(c);
                }
                Ok(c)
            }
            INST => {
                let Some(class) = r.str() else {
                    return Ok(None);
                };
                let c = self.intern(class)?;
                let Some(c) = self.prelude_get(c)? else {
                    return Ok(None);
                };
                let o = self.alloc_of_class(c, &[])?;
                if !self.set_attrs(o, r)? {
                    return Ok(None);
                }
                // Every reset shares it: `object.__setattr__` refuses it
                // (`Vm::refuse_shared_change`), and its class the rest.
                self.mark_shared(o);
                Ok(Some(o))
            }
            VALUE => self.read_literal(r),
            _ => Ok(None),
        }
    }

    /// A function of code `first` + its record's index, with its defaults.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn build_unit_func(&mut self, first: u32, r: &mut Rd<'_>) -> Result<Option<Value>, Raised> {
        let Some(ci) = r.len().and_then(|i| u32::try_from(i).ok()) else {
            return Ok(None);
        };
        let Some(n) = r.len() else { return Ok(None) };
        let defaults = if n == 0 {
            Value::NONE
        } else {
            let mut items = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                let Some(v) = self.read_literal(r)? else {
                    return Ok(None);
                };
                items.push(v);
            }
            self.alloc_tuple(&items)?
        };
        let Some(n) = r.len() else { return Ok(None) };
        let kwdefaults = if n == 0 {
            Value::NONE
        } else {
            let m = self.new_dict()?;
            for _ in 0..n {
                let Some(k) = r.str() else { return Ok(None) };
                let k = self.intern(k)?;
                let Some(v) = self.read_literal(r)? else {
                    return Ok(None);
                };
                self.dict_set(m, k, v)?;
            }
            m
        };
        self.new_function(first + ci, defaults, kwdefaults, Value::NONE)
            .map(Some)
    }

    /// The class its body would have built: `new_class` over the same
    /// namespace (`__module__`, `__qualname__`, then the body's entries),
    /// then the attributes the prelude sets on it.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn build_unit_class(
        &mut self,
        name: Value,
        first: u32,
        r: &mut Rd<'_>,
    ) -> Result<Option<Value>, Raised> {
        let Some(n) = r.len() else { return Ok(None) };
        let mut bases = Vec::with_capacity(n.min(8));
        for _ in 0..n {
            let Some(b) = r.str() else { return Ok(None) };
            let k = self.intern(b)?;
            let v = match self.prelude_get(k)? {
                Some(v) => Some(v),
                None => self.builtin_get(k)?,
            };
            let Some(v) = v else { return Ok(None) };
            bases.push(v);
        }
        let Some(module) = r.str() else {
            return Ok(None);
        };
        let ns = self.new_dict()?;
        let k = self.intern("__module__")?;
        let m = self.intern(module)?;
        self.dict_set(ns, k, m)?;
        let k = self.intern("__qualname__")?;
        self.dict_set(ns, k, name)?;
        let Some(n) = r.len() else { return Ok(None) };
        for _ in 0..n {
            let Some(k) = r.str() else { return Ok(None) };
            let k = self.intern(k)?;
            let v = match r.byte() {
                Some(tag @ (0 | 1)) => {
                    let Some(i) = r.len().and_then(|i| u32::try_from(i).ok()) else {
                        return Ok(None);
                    };
                    let f = self.new_function(first + i, Value::NONE, Value::NONE, Value::NONE)?;
                    if tag == 0 {
                        f
                    } else {
                        // `property(f)`, as the decorator makes it.
                        let dk = self.intern("__doc__")?;
                        let doc = self.getattr(f, dk)?;
                        let p = {
                            let res = self.heap.alloc_init(
                                ty::PROPERTY,
                                0,
                                &[f, Value::NONE, Value::NONE, doc],
                                &[],
                            );
                            self.hx(res)
                        }?;
                        Value::from_ref(p, ty::PROPERTY as u8)
                    }
                }
                Some(2) => match self.read_literal(r)? {
                    Some(v) => v,
                    None => return Ok(None),
                },
                _ => return Ok(None),
            };
            self.dict_set(ns, k, v)?;
        }
        let c = self.new_class(name, &bases, ns)?;
        if !self.set_attrs(c, r)? {
            return Ok(None);
        }
        Ok(Some(c))
    }

    /// Sets the counted `(name, literal)` attributes of record `r` on `o`;
    /// `false` if the record is malformed.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn set_attrs(&mut self, o: Value, r: &mut Rd<'_>) -> Result<bool, Raised> {
        let Some(n) = r.len() else { return Ok(false) };
        for _ in 0..n {
            let Some(k) = r.str() else { return Ok(false) };
            let k = self.intern(k)?;
            let Some(v) = self.read_literal(r)? else {
                return Ok(false);
            };
            if Vm::is_class(o) {
                self.setattr(o, k, v)?;
            } else {
                // An instance, as `object.__setattr__` sets it: a class
                // that refuses attribute writes (`_StructSeq`) is built
                // all the same.
                self.generic_setattr(o, k, v)?;
            }
        }
        Ok(true)
    }

    /// A literal: a scalar, or a tuple (tag 6), dict (7) or list (8) of
    /// scalars.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn read_literal(&mut self, r: &mut Rd<'_>) -> Result<Option<Value>, Raised> {
        let tag = r.0.first().copied();
        if !matches!(tag, Some(6..=8)) {
            return self.read_scalar(r);
        }
        r.byte();
        let Some(n) = r.len() else { return Ok(None) };
        let per = if tag == Some(7) { 2 } else { 1 };
        let mut items = Vec::with_capacity(n.min(64) * per);
        for _ in 0..n * per {
            let Some(v) = self.read_scalar(r)? else {
                return Ok(None);
            };
            items.push(v);
        }
        Ok(Some(match tag {
            Some(6) => self.alloc_tuple(&items)?,
            Some(8) => self.new_list(&items)?,
            _ => {
                let d = self.new_dict()?;
                for &[k, v] in items.as_chunks::<2>().0 {
                    self.dict_set(d, k, v)?;
                }
                d
            }
        }))
    }

    /// A scalar: tag 0 `None`, 1 `False`, 2 `True`, 3 int (zigzag), 4 float,
    /// 5 str, 9 a prelude or builtin name's value, 10 a builtin type.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn read_scalar(&mut self, r: &mut Rd<'_>) -> Result<Option<Value>, Raised> {
        Ok(Some(match r.byte() {
            Some(0) => Value::NONE,
            Some(t @ (1 | 2)) => Value::from_bool(t == 2),
            Some(3) => {
                let Some(z) = r.uleb() else { return Ok(None) };
                #[allow(clippy::cast_possible_wrap, reason = "zigzag decoding")]
                let i = (z >> 1) as i64 ^ -((z & 1) as i64);
                self.new_int(i)?
            }
            Some(4) => {
                let Some(b) = r.take(8).and_then(|b| <[u8; 8]>::try_from(b).ok()) else {
                    return Ok(None);
                };
                Value::float(f64::from_le_bytes(b))
            }
            Some(5) => match r.str() {
                Some(s) => self.intern(s)?,
                None => return Ok(None),
            },
            Some(9) => {
                let Some(s) = r.str() else { return Ok(None) };
                let k = self.intern(s)?;
                match self.prelude_get(k)? {
                    Some(v) => v,
                    None => match self.builtin_get(k)? {
                        Some(v) => v,
                        None => return Ok(None),
                    },
                }
            }
            Some(10) => {
                let Some(s) = r.str() else { return Ok(None) };
                match crate::types::ALL.iter().find(|t| t.name() == s) {
                    Some(&t) => self.type_obj(t),
                    None => return Ok(None),
                }
            }
            _ => return Ok(None),
        }))
    }
}

#[cfg(test)]
mod tests {
    /// Every chunk unpacks within the room a session reserves for it.
    #[test]
    fn every_chunk_unpacks_within_the_reserved_bound() {
        for c in 0..super::CHUNK_END.len() {
            let mut budget = super::unpack_bound();
            assert!(
                super::unpack_parts(c, None, &mut None, &mut budget, super::ALL_PARTS).is_ok(),
                "chunk {c}"
            );
        }
    }
}
