//! The heap: a word space for objects and a byte space for their byte data
//! (docs/spec.md §7.2), the memory limit (§11) and the write barrier (§9.3).
//!
//! # Objects
//!
//! An object is a header word followed by `len` slots. The first `nvals`
//! slots hold `Value`s, which the GC traces; the rest are raw words it never
//! looks at. Values that are not references (a `SmallInt` shape id, say) may
//! sit in value slots too.
//!
//! ```text
//! header  bits 0..16   type id (0 = free block; 1..16 reserved for mm-core)
//!         bits 16..24  flags (INTERNED and ASCII are mm-core's, the rest the
//!                      engine's)
//!         bits 24..32  value-slot count: 0..=254, or 255 for "all slots"
//!         bits 32..64  slot count `len`
//! ```
//!
//! The mark bit is not in the header: marks live in a side bitmap per segment.
//!
//! # Byte blocks
//!
//! A byte block is a header granule (bits 0..16 = 1, bits 32..64 = byte
//! length) followed by the data, padded with zeros to 8 bytes. An object owns
//! a block by storing `Value::from_byte_ref` in one of its value slots; the GC
//! marks every block reachable that way and frees the others.
//!
//! # Safety net
//!
//! Every reference is checked against the object-start bitmap, every slot index
//! against the header, and headers are written only by mm-core. A stale or
//! forged reference is an `Error::BadRef`, never a panic, and cannot corrupt
//! the heap's structure.

use crate::space::{self, LARGE_UNITS, Space, Store, header_len};
use crate::value::Value;
use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Bytes in a full normal segment of either space. Each space's first
/// segment starts at 32 KiB and grows to this; dedicated segments for large
/// objects are sized to fit.
pub const SEGMENT_BYTES: u64 = (space::SEG_UNITS as u64) * 8;

/// Objects of at least this many bytes, header included, get a dedicated
/// segment of their own.
pub const LARGE_OBJECT_BYTES: u64 = (LARGE_UNITS as u64) * 8;

/// The largest object, header excluded: a `str`'s or `bytes`' data, a
/// list's or tuple's slots, a dict's or set's tables. Allocating a bigger
/// one fails with [`Error::OutOfMemory`] (`MemoryError`) whatever the
/// memory limit, so one operation on one object stays a bounded amount of
/// work (docs/spec.md §5, "Bounded native steps").
pub const MAX_OBJECT_BYTES: u64 = 64 << 20;

/// A non-borrowing word-space traversal, used with [`Heap::next_object`].
/// Start a new traversal with `default`; slot writes are allowed between
/// steps, but allocation and collection are not. The cursor owns no storage.
#[derive(Default)]
pub struct ObjectCursor {
    segment: usize,
    word: usize,
    pending: u64,
}

/// A reference to a word-space object: `segment << 17 | word`. Any `u32` can be
/// made into a `Ref`; heap methods reject the ones that are not live objects.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Ref(u32);

impl Ref {
    /// The reference with this raw encoding.
    #[must_use]
    pub const fn from_raw(raw: u32) -> Ref {
        Ref(raw)
    }
    /// The raw encoding.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
    /// Index of the segment the object starts in.
    #[must_use]
    pub const fn segment(self) -> u32 {
        self.0 >> space::SEG_BITS
    }
}

/// A reference to a byte-space block: `segment << 17 | granule`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ByteRef(u32);

impl ByteRef {
    /// The reference with this raw encoding.
    #[must_use]
    pub const fn from_raw(raw: u32) -> ByteRef {
        ByteRef(raw)
    }
    /// The raw encoding.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
    /// Index of the segment the block lives in.
    #[must_use]
    pub const fn segment(self) -> u32 {
        self.0 >> space::SEG_BITS
    }
}

/// Every heap error.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The memory limit or the 32-bit address space is exhausted. The engine
    /// raises `MemoryError`.
    OutOfMemory,
    /// Not a live object or block.
    BadRef,
    /// Slot index out of range, or a value slot used as raw or vice versa.
    BadSlot,
    /// A reserved type id or flag, an object of the wrong type, an mm-core
    /// object written through an engine setter, or an unrepresentable layout.
    BadType,
    /// A snapshot is truncated or inconsistent.
    BadSnapshot,
}

/// Object type ids mm-core reserves. Engine types start at `FIRST_ENGINE`.
pub mod types {
    /// `str`: the kind byte of its values. A `str` is a byte-space block
    /// (`string.rs`), not a word-space object; no object has this type.
    pub const STR: u16 = 1;
    /// The intern table: slot 0 the entry count as a `SmallInt`, then a
    /// power-of-two array of entries (`UNDEFINED` or a `str` ref).
    pub const INTERN_TABLE: u16 = 2;
    /// The first type id `Heap::alloc` accepts.
    pub const FIRST_ENGINE: u16 = 16;
}

/// Header flag bits.
pub mod flags {
    /// The string is in the intern table (set by mm-core).
    pub const INTERNED: u8 = 1;
    /// The string is pure ASCII (set by mm-core).
    pub const ASCII: u8 = 2;
    /// Immutable (engine-defined).
    pub const FROZEN: u8 = 4;
    /// Has an instance dict (engine-defined).
    pub const HAS_DICT: u8 = 8;
    /// The string's hash slot is filled (set by mm-core).
    pub const HASHED: u8 = 16;
    /// Bits only mm-core sets; `Heap::alloc` and `Heap::set_flags` refuse them.
    pub const CORE: u8 = INTERNED | ASCII | HASHED;
}

/// An object header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header(u64);

const ALL_VALUES: u8 = 255;

impl Header {
    pub(crate) fn new(type_id: u16, flags: u8, nvals: u8, len: u32) -> Header {
        Header(
            u64::from(type_id)
                | u64::from(flags) << 16
                | u64::from(nvals) << 24
                | u64::from(len) << 32,
        )
    }
    pub(crate) fn from_word(w: u64) -> Header {
        Header(w)
    }
    /// The type id.
    #[must_use]
    pub fn type_id(self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }
    /// The flag bits.
    #[must_use]
    pub fn flags(self) -> u8 {
        (self.0 >> 16 & 0xFF) as u8
    }
    /// Number of slots.
    #[must_use]
    pub fn len(self) -> u32 {
        header_len(self.0)
    }
    /// Does the object have no slots?
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }
    /// Number of leading value slots.
    #[must_use]
    pub fn nvals(self) -> u32 {
        match (self.0 >> 24 & 0xFF) as u8 {
            ALL_VALUES => self.len(),
            n => u32::from(n),
        }
    }
    pub(crate) fn with_flags(self, flags: u8) -> Header {
        Header(self.0 & !(0xFF << 16) | u64::from(flags) << 16)
    }
    pub(crate) fn word(self) -> u64 {
        self.0
    }
}

/// Encodings an image holds that no declared table states, for the
/// snapshot build id (`micro_monty::build_id`, docs/spec.md §9.3): header
/// words, the segment size and string hashes (stored in `str` objects and
/// in dict and set tables).
#[must_use]
pub fn encoding_samples() -> [u64; 5] {
    [
        space::STR_BLOCK | u64::from(flags::ASCII | flags::HASHED) << 16 | 3 << 32,
        Header::new(0x1234, 0x5a, ALL_VALUES, 0x0102_0304).word(),
        SEGMENT_BYTES,
        crate::hash_bytes(b""),
        crate::hash_bytes("micro-monty \u{e9}\u{1f600}".as_bytes()),
    ]
}

/// Heap settings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HeapConfig {
    /// Budget for arena data/metadata, the mark stack and external reservations.
    pub memory_limit: u64,
    /// `should_collect` fires once the bytes allocated since the last
    /// collection exceed this percentage of the bytes live after it.
    pub gc_ratio_percent: u32,
    /// Live-byte floor for that rule, so a tiny heap is not collected after
    /// every few allocations.
    pub gc_min_bytes: u64,
}

impl Default for HeapConfig {
    /// 256 MiB limit (the facade's default), k = 2, 1 MiB floor.
    fn default() -> Self {
        HeapConfig {
            memory_limit: 256 << 20,
            gc_ratio_percent: 200,
            gc_min_bytes: 1 << 20,
        }
    }
}

/// Collection statistics.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct GcStats {
    /// Collections run so far.
    pub collections: u64,
    /// Bytes in live objects and blocks after the last collection (headers
    /// included).
    pub live_bytes: u64,
    /// Bytes the last collection freed.
    pub freed_bytes: u64,
    /// Bytes freed by all collections.
    pub total_freed_bytes: u64,
    /// Bytes allocated since the last collection.
    pub allocated_since_gc: u64,
    /// Bytes committed now (both spaces, bitmaps included).
    pub committed_bytes: u64,
}

/// A session's heap. See the module docs for the layout.
pub struct Heap {
    pub(crate) words: Space<Vec<u64>>,
    pub(crate) bytes: Space<Vec<u8>>,
    pub(crate) config: HeapConfig,
    pub(crate) stats: GcStats,
    /// What collections the embedder forced (a snapshot's) took from
    /// `allocated_since_gc` since the engine's own last one
    /// ([`Heap::allocated_since_own_gc`]). In the image.
    pub(crate) kept_since_gc: u64,
    pub(crate) intern_table: Option<Ref>,
    pub(crate) mark_stack: Vec<u32>,
    /// Allocated word objects: an upper bound on the next mark stack.
    pub(crate) objects: usize,
    /// `objects` after the last collection (live then): how far the count
    /// has come toward the mark stack's capacity since
    /// ([`Heap::should_collect`]). In the image.
    pub(crate) objects_at_gc: usize,
    external_bytes: u64,
    /// Scratch charges, shared with their reservations; the counter's
    /// own allocation counts against the limit too.
    scratch: Arc<AtomicUsize>,
    /// The bytes of the last request refused for room ([`Heap::take_refused`];
    /// not snapshotted).
    refused: AtomicU64,
    /// Positions found in non-ASCII strings (in the image: walks are charged).
    pub(crate) str_pos: crate::string::StrPos,
    /// The incremental mark in progress, if any (in the image).
    pub(crate) inc: crate::gc::Inc,
    /// Set by the engine's full collection between cells when it left
    /// nothing for the next cell's start to drop; cleared when code runs
    /// or something held between cells is released (code reclamation's
    /// dropped code, a reset's globals, a redefined module, a hint, a
    /// module dunder). False for a new heap. In the image. Read
    /// through [`Heap::idle`].
    pub idle_collected: bool,
    /// Consecutive minor collections since the last major collection; caps
    /// minor cadence so dead old objects are reclaimed periodically. In the image.
    pub(crate) minor_runs: u32,
    /// One-shot choice for the engine's next synchronous collection.
    pub(crate) collection: crate::gc::Collection,
}

/// A copy of `v` with the same contents and capacity: a heap's charge and
/// growth follow its buffers' capacities, which `Vec::clone` does not keep.
#[must_use]
pub fn copy_vec<T: Clone>(v: &Vec<T>) -> Vec<T> {
    let mut copy = Vec::with_capacity(v.capacity());
    copy.extend_from_slice(v);
    copy
}

impl Heap {
    /// An exact, independent copy of this heap: the same segments, objects,
    /// addresses, free lists, statistics and buffer capacities, so the copy
    /// allocates, collects and is charged as this heap would. It shares
    /// nothing: the scratch counter is a new one holding the same count.
    #[must_use]
    #[inline(never)]
    pub fn fork(&self) -> Heap {
        let Heap {
            words,
            bytes,
            config,
            stats,
            kept_since_gc,
            intern_table,
            mark_stack,
            objects,
            objects_at_gc,
            external_bytes,
            scratch,
            refused,
            str_pos,
            inc,
            idle_collected,
            minor_runs,
            collection,
        } = self;
        Heap {
            words: words.fork(),
            bytes: bytes.fork(),
            config: *config,
            stats: *stats,
            kept_since_gc: *kept_since_gc,
            intern_table: *intern_table,
            mark_stack: copy_vec(mark_stack),
            objects: *objects,
            objects_at_gc: *objects_at_gc,
            external_bytes: *external_bytes,
            scratch: Arc::new(AtomicUsize::new(scratch.load(Ordering::Relaxed))),
            refused: AtomicU64::new(refused.load(Ordering::Relaxed)),
            str_pos: str_pos.fork(),
            inc: inc.fork(),
            idle_collected: *idle_collected,
            minor_runs: *minor_runs,
            collection: *collection,
        }
    }
}

/// An owned reservation for native scratch storage. Keep it with the buffer;
/// dropping it releases the charge without borrowing the heap. It does not
/// allocate the buffer or root any values stored there.
pub struct Scratch {
    counter: Arc<AtomicUsize>,
    bytes: usize,
}

impl Scratch {
    /// Bytes reserved.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Change this reservation before growing a buffer, or after shrinking it.
    /// Failure preserves the charge. A different heap is `BadRef`.
    #[inline(never)]
    pub fn resize(&mut self, heap: &Heap, bytes: usize) -> Result<(), Error> {
        if !Arc::ptr_eq(&heap.scratch, &self.counter) {
            return Err(Error::BadRef);
        }
        if bytes > self.bytes {
            let extra = bytes - self.bytes;
            // Shared heap access fixes all non-scratch charges. Competing
            // reservations may grow or drop, so test and charge atomically.
            let ceiling = heap.scratch_budget();
            self.counter
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    let next = used.checked_add(extra).filter(|&n| n as u64 <= ceiling);
                    #[cfg(feature = "budget-fault-injection")]
                    if next.is_some() && crate::budget_fault::reject(extra as u64) {
                        return None;
                    }
                    next
                })
                .map_err(|_| heap.refuse(extra as u64))?;
        } else if bytes < self.bytes {
            self.counter
                .fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

impl Default for Heap {
    fn default() -> Self {
        Heap::new(HeapConfig::default())
    }
}

impl Heap {
    /// An empty heap. Commits nothing until the first allocation.
    #[must_use]
    pub fn new(config: HeapConfig) -> Heap {
        Heap {
            words: Space::new(),
            bytes: Space::new(),
            config,
            stats: GcStats::default(),
            kept_since_gc: 0,
            intern_table: None,
            mark_stack: Vec::new(),
            objects: 0,
            objects_at_gc: 0,
            external_bytes: 0,
            scratch: Arc::new(AtomicUsize::new(0)),
            refused: AtomicU64::new(0),
            str_pos: crate::string::StrPos::default(),
            inc: crate::gc::Inc::new(),
            idle_collected: false,
            minor_runs: 0,
            collection: crate::gc::Collection::Full,
        }
    }

    // --- objects -------------------------------------------------------

    /// Allocates an object of engine type `type_id` with `nvals` value slots
    /// (all `Value::UNDEFINED`) followed by `nraw` raw slots (all 0).
    ///
    /// An object with raw slots can have at most 254 value slots.
    pub fn alloc(&mut self, type_id: u16, flags: u8, nvals: u32, nraw: u32) -> Result<Ref, Error> {
        check_engine(type_id, flags)?;
        self.alloc_object(type_id, flags, nvals, nraw)
    }

    /// Allocates an object of engine type `type_id` with these slots.
    pub fn alloc_init(
        &mut self,
        type_id: u16,
        flags: u8,
        values: &[Value],
        raws: &[u64],
    ) -> Result<Ref, Error> {
        check_engine(type_id, flags)?;
        let nvals = u32::try_from(values.len()).map_err(|_| Error::OutOfMemory)?;
        let nraw = u32::try_from(raws.len()).map_err(|_| Error::OutOfMemory)?;
        let (a, slots) = self.alloc_words(type_id, flags, nvals, nraw)?;
        if let Some((v, w)) = slots.split_at_mut_checked(values.len()) {
            for (slot, value) in v.iter_mut().zip(values) {
                *slot = value.0;
            }
            for (slot, raw) in w.iter_mut().zip(raws) {
                *slot = *raw;
            }
        }
        Ok(Ref(a))
    }

    /// Allocates any object, mm-core types included, with initialised slots.
    pub(crate) fn alloc_object(
        &mut self,
        type_id: u16,
        flags: u8,
        nvals: u32,
        nraw: u32,
    ) -> Result<Ref, Error> {
        let (a, slots) = self.alloc_words(type_id, flags, nvals, nraw)?;
        let fresh = Self::fresh_zeroed(slots.len() + 1);
        if let Some((v, w)) = slots.split_at_mut_checked(nvals as usize) {
            v.fill(Value::UNDEFINED.0);
            // A large block's raw slots are already 0 (`alloc_unfilled`).
            if !fresh {
                w.fill(0);
            }
        }
        Ok(Ref(a))
    }

    /// Allocates an object of engine type `type_id` with `nvals` value
    /// slots and no raw slots, for a caller that writes every slot before
    /// reading it, such as a list buffer or a tuple built in steps. A
    /// large block is not filled: it comes from a fresh zeroed segment, so
    /// its unwritten slots read as `0.0`, and its pages fault in as the
    /// caller writes them, a step at a time, not all in the allocating
    /// step (docs/spec.md §5, bounded native steps). A small one holds
    /// `UNDEFINED`, as from [`Heap::alloc`].
    pub fn alloc_unfilled(&mut self, type_id: u16, flags: u8, nvals: u32) -> Result<Ref, Error> {
        check_engine(type_id, flags)?;
        let (a, slots) = self.alloc_words(type_id, flags, nvals, 0)?;
        if !Self::fresh_zeroed(slots.len() + 1) {
            slots.fill(Value::UNDEFINED.0);
        }
        Ok(Ref(a))
    }

    /// Allocates an object's block and writes its header; returns its
    /// address and its slots, which hold stale words until the caller writes
    /// every one of them.
    pub(crate) fn alloc_words(
        &mut self,
        type_id: u16,
        flags: u8,
        nvals: u32,
        nraw: u32,
    ) -> Result<(u32, &mut [u64]), Error> {
        let len = nvals.checked_add(nraw).ok_or(Error::OutOfMemory)?;
        let code = if nraw == 0 {
            ALL_VALUES
        } else {
            u8::try_from(nvals)
                .ok()
                .filter(|&n| n < ALL_VALUES)
                .ok_or(Error::BadType)?
        };
        let units = usize::try_from(u64::from(len) + 1).map_err(|_| Error::OutOfMemory)?;
        let header = Header::new(type_id, flags, code, len);
        if self.objects == self.mark_stack.capacity() {
            self.reserve_marks(self.objects.saturating_mul(2).max(64))?;
        }
        let a = if let Some(a) = self.words.place_fast(units) {
            a
        } else {
            let avail = self.available_bytes();
            self.words
                .place_slow(units, avail)
                .map_err(|e| self.refuse_if(e, units as u64 * 8))?
        };
        let slots = self.words.start(a, units, header.0)?;
        self.objects += 1;
        self.stats.allocated_since_gc += units as u64 * 8;
        Ok((a, slots))
    }

    /// The header of object `r`.
    pub fn header(&self, r: Ref) -> Result<Header, Error> {
        let (s, off) = self.words.block(r.0).ok_or(Error::BadRef)?;
        s.data.read(off).map(Header).ok_or(Error::BadRef)
    }

    /// Value slot `i` of object `r`.
    #[inline]
    pub fn get(&self, r: Ref, i: u32) -> Result<Value, Error> {
        let (s, off) = self.words.block(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        if i >= h.nvals() {
            return Err(Error::BadSlot);
        }
        s.data
            .read(off + 1 + i as usize)
            .map(Value)
            .ok_or(Error::BadSlot)
    }

    /// Raw slot `i` of object `r` (`i` counts from the first slot, so raw
    /// slots start at `nvals`).
    #[inline]
    pub fn get_raw(&self, r: Ref, i: u32) -> Result<u64, Error> {
        let (s, off) = self.words.block(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        if i < h.nvals() || i >= h.len() {
            return Err(Error::BadSlot);
        }
        s.data.read(off + 1 + i as usize).ok_or(Error::BadSlot)
    }

    /// Value slot `i` of `r` for a caller whose own guard (an inline
    /// cache's version check) already proves that `r` is a live object with
    /// value slot `i`. Only the segment bound is checked: were the guard
    /// wrong, this would read another arena word, never outside the arena.
    #[inline]
    pub fn get_guarded(&self, r: Ref, i: u32) -> Value {
        let (seg, off) = space::split(r.0);
        self.words
            .segs
            .get(seg)
            .and_then(|s| s.data.read(off + 1 + i as usize))
            .map_or(Value::UNDEFINED, Value)
    }

    /// Raw slot `i` of `r` (counted as in [`Heap::get_raw`]) under the
    /// [`Heap::get_guarded`] contract; 0 past the segment.
    #[inline]
    #[must_use]
    pub fn get_raw_guarded(&self, r: Ref, i: u32) -> u64 {
        let (seg, off) = space::split(r.0);
        self.words
            .segs
            .get(seg)
            .and_then(|s| s.data.read(off + 1 + i as usize))
            .unwrap_or(0)
    }

    /// Sets value slot `i` of `r` (write barrier) under the same guard
    /// contract as [`Heap::get_guarded`].
    #[inline]
    pub fn set_guarded(&mut self, r: Ref, i: u32, v: Value) {
        let (seg, off) = space::split(r.0);
        if let Some(s) = self.words.segs.get_mut(seg)
            && let Some(slot) = s.data.get_mut(off + 1 + i as usize)
        {
            *slot = v.0;
            s.dirty = space::WRITE_DIRTY;
        }
    }

    /// Sets raw slot `i` of `r` (counted as in [`Heap::get_raw`]; write
    /// barrier) under the [`Heap::get_guarded`] contract. Raw slots are
    /// never traced, so a wrong guard cannot forge a reference.
    #[inline]
    pub fn set_raw_guarded(&mut self, r: Ref, i: u32, w: u64) {
        let (seg, off) = space::split(r.0);
        if let Some(s) = self.words.segs.get_mut(seg)
            && let Some(slot) = s.data.get_mut(off + 1 + i as usize)
        {
            *slot = w;
        }
    }

    /// Sets two consecutive raw slots, `i` and `i + 1`, under the
    /// [`Heap::get_guarded`] contract.
    #[inline]
    pub fn set_raw_pair_guarded(&mut self, r: Ref, i: u32, pair: [u64; 2]) {
        let (seg, off) = space::split(r.0);
        let at = off + 1 + i as usize;
        if let Some(s) = self.words.segs.get_mut(seg)
            && let Some(dst) = s.data.get_mut(at..at + 2)
        {
            dst.copy_from_slice(&pair);
        }
    }

    /// Sets value slot `i + 1` of `r` to `v` (write barrier) if slot `i` is
    /// not `UNDEFINED` (a live dict entry's key), with one access for both,
    /// under the [`Heap::get_guarded`] contract. Whether it wrote.
    #[inline]
    pub fn set_guarded_live(&mut self, r: Ref, i: u32, v: Value) -> bool {
        let (seg, off) = space::split(r.0);
        let at = off + 1 + i as usize;
        if let Some(s) = self.words.segs.get_mut(seg)
            && let Some([k, slot]) = s.data.get_mut(at..at + 2)
            && *k != Value::UNDEFINED.0
        {
            *slot = v.0;
            s.dirty = space::WRITE_DIRTY;
            return true;
        }
        false
    }

    /// Every slot of object `r` as words (value slots as `Value` bits), for
    /// reading several with one validation.
    pub fn slot_words(&self, r: Ref) -> Result<&[u64], Error> {
        let (s, off) = self.words.block(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        s.data
            .get(off + 1..off + 1 + h.len() as usize)
            .ok_or(Error::BadSlot)
    }

    /// The header and every slot of object `r` as words, validated once.
    #[inline]
    pub fn object_words(&self, r: Ref) -> Result<(Header, &[u64]), Error> {
        let (s, off) = self.words.block(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        let w = s
            .data
            .get(off + 1..off + 1 + h.len() as usize)
            .ok_or(Error::BadSlot)?;
        Ok((h, w))
    }

    /// Copies value slots `i..i + out.len()` of object `r` into `out`,
    /// validated once.
    pub fn read_values(&self, r: Ref, i: u32, out: &mut [Value]) -> Result<(), Error> {
        let (s, off) = self.words.block(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        let end = (i as usize).checked_add(out.len()).ok_or(Error::BadSlot)?;
        if end > h.nvals() as usize {
            return Err(Error::BadSlot);
        }
        let src = s
            .data
            .get(off + 1 + i as usize..off + 1 + end)
            .ok_or(Error::BadSlot)?;
        for (o, &w) in out.iter_mut().zip(src) {
            *o = Value(w);
        }
        Ok(())
    }

    /// Sets value slots `i..i + vs.len()` of engine object `r` (write
    /// barrier), validated once.
    pub fn set_values(&mut self, r: Ref, i: u32, vs: &[Value]) -> Result<(), Error> {
        let (s, off) = self.words.block_mut(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        if h.type_id() < types::FIRST_ENGINE {
            return Err(Error::BadType);
        }
        let end = (i as usize).checked_add(vs.len()).ok_or(Error::BadSlot)?;
        if end > h.nvals() as usize {
            return Err(Error::BadSlot);
        }
        let slots = s
            .data
            .get_mut(off + 1 + i as usize..off + 1 + end)
            .ok_or(Error::BadSlot)?;
        for (slot, v) in slots.iter_mut().zip(vs) {
            *slot = v.0;
        }
        s.dirty = space::WRITE_DIRTY;
        Ok(())
    }

    /// Overwrites value slots of engine object `r` named in `bits` (the
    /// first 256) with `fill`, which references nothing, validated once;
    /// a slot already holding it is only read. No write barrier: the slots
    /// then reach nothing. Returns the slots it looked at (at most 256).
    pub fn fill_bits(&mut self, r: Ref, bits: [u64; 4], fill: Value) -> Result<u64, Error> {
        if matches!(
            fill.0 >> 48,
            crate::value::HI_REF | crate::value::HI_BYTES | crate::value::HI_STR
        ) {
            return Err(Error::BadType);
        }
        let (s, off) = self.words.block_mut(r.0).ok_or(Error::BadRef)?;
        let header = Header(s.data.read(off).ok_or(Error::BadRef)?);
        if header.type_id() < types::FIRST_ENGINE {
            return Err(Error::BadType);
        }
        let n = (header.nvals() as usize).min(256);
        let slots = s.data.get_mut(off + 1..off + 1 + n).ok_or(Error::BadSlot)?;
        for (w, &word) in bits.iter().enumerate().take(n.div_ceil(64)) {
            let keep = n - w * 64;
            let mut word = if keep >= 64 {
                word
            } else {
                word & ((1 << keep) - 1)
            };
            while word != 0 {
                let k = w * 64 + word.trailing_zeros() as usize;
                word &= word - 1;
                if slots[k] != fill.0 {
                    slots[k] = fill.0;
                }
            }
        }
        Ok(n as u64)
    }

    /// Sets value slots `from..to` of engine object `r` to `UNDEFINED`,
    /// validated once: a table's keys marked empty a slice at a time. No
    /// write barrier: the slots then reach nothing, so a mark need not
    /// rescan the segment for them.
    pub fn clear_values(&mut self, r: Ref, from: u32, to: u32) -> Result<(), Error> {
        let (s, off) = self.words.block_mut(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        if h.type_id() < types::FIRST_ENGINE {
            return Err(Error::BadType);
        }
        if from > to || to > h.nvals() {
            return Err(Error::BadSlot);
        }
        let slots = s
            .data
            .get_mut(off + 1 + from as usize..off + 1 + to as usize)
            .ok_or(Error::BadSlot)?;
        slots.fill(Value::UNDEFINED.0);
        Ok(())
    }

    /// Moves value slots `from..from + n` of engine object `r` to `to..to +
    /// n` in place (overlap allowed, as `memmove`), validated once (write
    /// barrier): a list's items shifting for `insert` or `pop`.
    pub fn move_values(&mut self, r: Ref, from: u32, to: u32, n: u32) -> Result<(), Error> {
        let (s, off) = self.words.block_mut(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        if h.type_id() < types::FIRST_ENGINE {
            return Err(Error::BadType);
        }
        if from
            .max(to)
            .checked_add(n)
            .is_none_or(|end| end > h.nvals())
        {
            return Err(Error::BadSlot);
        }
        let base = off + 1;
        let slots = s
            .data
            .get_mut(base..base + h.nvals() as usize)
            .ok_or(Error::BadSlot)?;
        let (from, to, n) = (from as usize, to as usize, n as usize);
        if to < from && from - to < 8 {
            // A short move down (`pop(0)`, `del l[0]`) goes as memmoves of
            // at most 2 KiB, below glibc's `rep movsb` threshold. On
            // GitHub's runners one long move ran 16 times slower than the
            // same move up [M], likely an overlapping `rep movsb` this
            // close, which glibc avoids only on Intel [E]. Ascending chunks
            // only overwrite slots already read.
            for at in (0..n).step_by(256) {
                let len = (n - at).min(256);
                slots.copy_within(from + at..from + at + len, to + at);
            }
        } else if cfg!(target_env = "musl") && from < to && to - from < 8 {
            // On musl, a short move up (`insert(0, x)`) goes through a
            // stack buffer as two forward copies per 2 KiB, from the top
            // down: musl's `memmove` copies an overlapping move up
            // backwards with `std; rep movsb`, 16 times glibc's time [M],
            // which the step oracle's queue test catches. Elsewhere the
            // one `memmove` is faster (18% on glibc [M]).
            let mut buf = [0u64; 256];
            let mut end = n;
            while end > 0 {
                let len = end.min(256);
                let at = end - len;
                buf[..len].copy_from_slice(&slots[from + at..from + end]);
                // Kept: without it LLVM fuses the two copies back into
                // the one overlapping `memmove`.
                let buf = core::hint::black_box(&mut buf);
                slots[to + at..to + end].copy_from_slice(&buf[..len]);
                end = at;
            }
        } else {
            slots.copy_within(from..from + n, to);
        }
        s.dirty = space::WRITE_DIRTY;
        Ok(())
    }

    /// Swaps value slot `i` of engine object `r` with slot `n - 1 - i` for
    /// each `i` in `from..to` (`to <= n / 2`), validated once (write
    /// barrier): a list of `n` items reversed in place a stretch a step.
    pub fn swap_mirrored(&mut self, r: Ref, from: u32, to: u32, n: u32) -> Result<(), Error> {
        let (s, off) = self.words.block_mut(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        if h.type_id() < types::FIRST_ENGINE {
            return Err(Error::BadType);
        }
        if from > to || to > n / 2 || n > h.nvals() {
            return Err(Error::BadSlot);
        }
        let (from, to, n) = (from as usize, to as usize, n as usize);
        let slots = s.data.get_mut(off + 1..off + 1 + n).ok_or(Error::BadSlot)?;
        let (lo, hi) = slots.split_at_mut(n - to);
        for (x, y) in lo[from..to]
            .iter_mut()
            .zip(hi[..to - from].iter_mut().rev())
        {
            core::mem::swap(x, y);
        }
        s.dirty = space::WRITE_DIRTY;
        Ok(())
    }

    /// The raw slots of object `r` (slots `nvals..len`) as one slice,
    /// validated once, for loops over many of them.
    pub fn raw_words(&self, r: Ref) -> Result<&[u64], Error> {
        let (s, off) = self.words.block(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        s.data
            .get(off + 1 + h.nvals() as usize..off + 1 + h.len() as usize)
            .ok_or(Error::BadSlot)
    }

    /// Mutable form of [`Heap::raw_words`] for engine objects (write
    /// barrier: the segment is marked dirty). Raw slots are never traced, so
    /// no write through it can forge a reference.
    pub fn raw_words_mut(&mut self, r: Ref) -> Result<&mut [u64], Error> {
        let (s, off) = self.words.block_mut(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        if h.type_id() < types::FIRST_ENGINE {
            return Err(Error::BadType);
        }
        s.data
            .get_mut(off + 1 + h.nvals() as usize..off + 1 + h.len() as usize)
            .ok_or(Error::BadSlot)
    }

    /// Sets value slot `i` of engine object `r` (write barrier).
    #[inline]
    pub fn set(&mut self, r: Ref, i: u32, v: Value) -> Result<(), Error> {
        self.write_slot(r, i, v.0, true, true)
    }

    /// Sets raw slot `i` of engine object `r` (write barrier).
    #[inline]
    pub fn set_raw(&mut self, r: Ref, i: u32, w: u64) -> Result<(), Error> {
        self.write_slot(r, i, w, false, true)
    }

    /// Sets the engine flag bits of engine object `r`; mm-core's bits
    /// (`flags::CORE`) are kept.
    pub fn set_flags(&mut self, r: Ref, new: u8) -> Result<(), Error> {
        if new & flags::CORE != 0 {
            return Err(Error::BadType);
        }
        let (s, off) = self.words.block_mut(r.0).ok_or(Error::BadRef)?;
        let h = Header(s.data.read(off).ok_or(Error::BadRef)?);
        if h.type_id() < types::FIRST_ENGINE {
            return Err(Error::BadType);
        }
        s.data
            .write(off, h.with_flags(h.flags() & flags::CORE | new).0);
        Ok(())
    }

    /// The one slot writer: checks the slot kind and, for engine setters, that
    /// the object is not an mm-core object; marks the segment dirty.
    #[inline]
    pub(crate) fn write_slot(
        &mut self,
        r: Ref,
        i: u32,
        word: u64,
        value: bool,
        engine: bool,
    ) -> Result<(), Error> {
        let (s, off) = self.words.block_mut(r.0).ok_or(Error::BadRef)?;
        let header = Header(s.data.read(off).ok_or(Error::BadRef)?);
        if engine && header.type_id() < types::FIRST_ENGINE {
            return Err(Error::BadType);
        }
        let ok = if value {
            i < header.nvals()
        } else {
            i >= header.nvals() && i < header.len()
        };
        let slot = s.data.get_mut(off + 1 + i as usize).filter(|_| ok);
        let slot = slot.ok_or(Error::BadSlot)?;
        *slot = word;
        if value {
            s.dirty = space::WRITE_DIRTY;
        }
        Ok(())
    }

    /// Calls `f` with every word-space object and its header, in address
    /// order (for checks over a restored heap).
    pub fn for_each_object(&self, f: &mut dyn FnMut(Ref, Header)) {
        for (idx, s) in self.words.segs.iter().enumerate() {
            // A segment the lazy sweep has not reached holds the blocks the
            // last collection found dead (unmarked), which may name freed
            // ones: not objects.
            let marks = self.words.marks.get(idx).map_or(&[][..], |m| &m[..]);
            for (w, &bits) in s.starts.iter().enumerate() {
                let mut b = if s.unswept() {
                    bits & marks.get(w).copied().unwrap_or(0)
                } else {
                    bits
                };
                while b != 0 {
                    let off = w * 64 + b.trailing_zeros() as usize;
                    b &= b - 1;
                    if let Some(h) = s.data.read(off) {
                        f(Ref(space::addr_of(idx, off)), Header(h));
                    }
                }
            }
        }
    }

    /// The next word-space object in address order. Start with a default
    /// cursor. Slot writes between calls are allowed; do not
    /// allocate or collect during a traversal. This lets callers rewrite
    /// objects without first collecting their references in a native buffer.
    #[must_use]
    #[inline]
    pub fn next_object(&self, cursor: &mut ObjectCursor) -> Option<(Ref, Header)> {
        while let Some(s) = self.words.segs.get(cursor.segment) {
            if cursor.pending != 0 {
                let off = (cursor.word - 1) * 64 + cursor.pending.trailing_zeros() as usize;
                cursor.pending &= cursor.pending - 1;
                if let Some(h) = s.data.read(off) {
                    return Some((Ref(space::addr_of(cursor.segment, off)), Header(h)));
                }
            } else if let Some(&bits) = s.starts.get(cursor.word) {
                cursor.pending = bits;
                cursor.word += 1;
            } else {
                cursor.segment += 1;
                cursor.word = 0;
            }
        }
        None
    }

    // --- byte blocks ---------------------------------------------------

    /// Allocates a byte block holding a copy of `data`.
    pub fn alloc_bytes(&mut self, data: &[u8]) -> Result<ByteRef, Error> {
        self.alloc_block(data.len(), Some(data))
    }

    /// Allocates a zero-filled byte block of `len` bytes.
    pub fn alloc_bytes_zeroed(&mut self, len: usize) -> Result<ByteRef, Error> {
        self.alloc_block(len, None)
    }

    /// Allocates a block of `len` bytes holding `data` (zeros if `None`),
    /// padding zeroed.
    fn alloc_block(&mut self, len: usize, data: Option<&[u8]>) -> Result<ByteRef, Error> {
        self.place_block(len, data, space::PLAIN_BLOCK, None)
    }

    /// Allocates a `str` block (`string.rs`): `len` bytes of data holding
    /// `data` (zeros if `None`), then the hash and char count in `tail`;
    /// `flags` are its header's.
    pub(crate) fn alloc_str_block(
        &mut self,
        len: usize,
        data: Option<&[u8]>,
        flags: u8,
        tail: [u64; 2],
    ) -> Result<ByteRef, Error> {
        self.place_block(
            len,
            data,
            space::STR_BLOCK | u64::from(flags) << 16,
            Some(tail),
        )
    }

    /// Allocates a byte block of header type and flags `kind` with `len`
    /// bytes of data holding `data` (zeros if `None`), padding zeroed,
    /// then the `tail` units of a `str` block if given. Inlined into both
    /// callers, so a plain block's path (`Vm::heap_int`'s digits) tests
    /// no `tail` at run time: one shared body cost each plain block 19 Ir
    /// \[M\].
    #[allow(
        clippy::inline_always,
        reason = "plain byte blocks: measured, replay-ir dict-review"
    )]
    #[inline(always)]
    fn place_block(
        &mut self,
        len: usize,
        data: Option<&[u8]>,
        kind: u64,
        tail: Option<[u64; 2]>,
    ) -> Result<ByteRef, Error> {
        let len32 = u32::try_from(len).map_err(|_| Error::OutOfMemory)?;
        let data_units = <Vec<u8> as Store>::units_for(len32);
        let units = data_units
            + if tail.is_some() {
                space::STR_TAIL_UNITS
            } else {
                0
            };
        let a = if let Some(a) = self.bytes.place_fast(units) {
            a
        } else {
            // The cap is on the data: a `str`'s tail is past it
            // (`Store::TAIL`).
            if space::over_cap(data_units) {
                return Err(self.refuse_if(Error::OutOfMemory, u64::MAX));
            }
            let avail = self.available_bytes();
            self.bytes.place_slow(units, avail).map_err(|e| {
                // A dedicated segment also holds room for a `str`'s
                // tail (`Space::new_large`): what a retry must find.
                let room = if units >= LARGE_UNITS {
                    space::STR_TAIL_UNITS
                } else {
                    0
                };
                self.refuse_if(e, (units + room) as u64 * 8)
            })?
        };
        let body = self.bytes.start(a, units, kind | u64::from(len32) << 32)?;
        self.stats.allocated_since_gc += units as u64 * 8;
        // From the body's length, so a plain block's padding range is
        // `body[n - 8..]` as before, its bounds known (8.9 Ir a block
        // from `data_units` [M]).
        let end = body.len()
            - if tail.is_some() {
                space::STR_TAIL_UNITS * 8
            } else {
                0
            };
        match data {
            Some(src) if src.len() == len => {
                // Zero the last unit of data (the padding) as one word,
                // then copy: no separate fill of the 0..7 padding bytes.
                if let Some(last) = body.get_mut(end.saturating_sub(8)..end) {
                    last.fill(0);
                }
                if let Some(d) = body.get_mut(..len) {
                    d.copy_from_slice(src);
                }
            }
            _ if Self::fresh_zeroed(units) => {}
            _ => body.fill(0),
        }
        if let Some([hash, chars]) = tail
            && let Some(t) = body.get_mut(end..end + 16)
        {
            let (h, c) = t.split_at_mut(8);
            h.copy_from_slice(&hash.to_le_bytes());
            c.copy_from_slice(&chars.to_le_bytes());
        }
        Ok(ByteRef(a))
    }

    /// Whether a new byte block of `units` units is already all zeros: a
    /// block of `LARGE_UNITS` or more is always placed in a dedicated
    /// segment of its own, freshly allocated zeroed (`Space::new_large`;
    /// never a reused one), so filling it again would only fault in every
    /// page at once (docs/spec.md §5, bounded native steps). Reuse this
    /// check, not the size test, wherever a block's zero fill is skipped.
    #[inline]
    fn fresh_zeroed(units: usize) -> bool {
        units >= LARGE_UNITS
    }

    /// Appends `data` to byte block `b`. A block with a dedicated segment
    /// grows in place, its room set to `reserve` bytes (at least what it
    /// then holds; less gives the rest back); any other is copied into a
    /// new block (`b` is left to the collector), given that room once it
    /// is large (no data and a small block: `b` as it is). Growth is admitted against the memory limit before it is
    /// written, and nothing is filled first: a text written over several
    /// native steps grows this way.
    pub fn append_bytes(
        &mut self,
        b: ByteRef,
        data: &[u8],
        reserve: usize,
    ) -> Result<ByteRef, Error> {
        let len = self.bytes(b)?.len();
        let large = |n: usize| {
            u32::try_from(n).map_or(true, |n| <Vec<u8> as Store>::units_for(n) >= LARGE_UNITS)
        };
        let (b, data) = if large(len) {
            (b, data)
        } else if data.is_empty() {
            return Ok(b);
        } else {
            let end = len.checked_add(data.len()).ok_or(Error::OutOfMemory)?;
            let n = self.alloc_bytes_zeroed(end)?;
            self.copy_bytes(b, 0, n, 0, len)?;
            if let Some(d) = self.bytes_mut(n)?.get_mut(len..) {
                d.copy_from_slice(data);
            }
            if !large(end) {
                return Ok(n);
            }
            (n, &[][..])
        };
        let avail = self.available_bytes();
        // Recorded as what was asked: a collection may make room for it.
        if let Err(e) = self.bytes.append_large(b.0, data, reserve, avail) {
            return Err(if e == Error::OutOfMemory {
                let want = (len + data.len()).max(reserve) as u64;
                // With the room the segment keeps for a `str`'s tail.
                let want = if want > MAX_OBJECT_BYTES {
                    want
                } else {
                    want + (space::STR_TAIL_UNITS * 8) as u64
                };
                self.refuse(
                    if want > MAX_OBJECT_BYTES + (space::STR_TAIL_UNITS * 8) as u64 {
                        u64::MAX
                    } else {
                        want
                    },
                )
            } else {
                e
            });
        }
        self.stats.allocated_since_gc += data.len() as u64;
        Ok(b)
    }

    /// Like [`Heap::append_bytes`], copying `n` bytes directly from `src` at
    /// offset `from` without an intermediate stack buffer.
    pub fn append_bytes_from(
        &mut self,
        dst: ByteRef,
        src: ByteRef,
        from: usize,
        n: usize,
        reserve: usize,
    ) -> Result<ByteRef, Error> {
        let slen = self.bytes(src)?.len();
        if from.checked_add(n).is_none_or(|e| e > slen) {
            return Err(Error::BadRef);
        }
        let len = self.bytes(dst)?.len();
        let large = |k: usize| {
            u32::try_from(k).map_or(true, |k| <Vec<u8> as Store>::units_for(k) >= LARGE_UNITS)
        };
        let (b, from, rem) = if large(len) {
            (dst, from, n)
        } else if n == 0 {
            return Ok(dst);
        } else {
            let promote = (LARGE_UNITS * 8 - 8).saturating_sub(len).min(n);
            let first_end = len.checked_add(promote).ok_or(Error::OutOfMemory)?;
            let nb = self.alloc_bytes_zeroed(first_end)?;
            self.copy_bytes(dst, 0, nb, 0, len)?;
            self.copy_bytes(src, from, nb, len, promote)?;
            if !large(first_end) {
                return Ok(nb);
            }
            (nb, from + promote, n - promote)
        };
        let avail = self.available_bytes();
        if let Err(e) = self
            .bytes
            .append_large_from(b.0, src.0, from, rem, reserve, avail)
        {
            return Err(if e == Error::OutOfMemory {
                let want = (len + n).max(reserve) as u64;
                let want = if want > MAX_OBJECT_BYTES {
                    want
                } else {
                    want + (space::STR_TAIL_UNITS * 8) as u64
                };
                self.refuse(
                    if want > MAX_OBJECT_BYTES + (space::STR_TAIL_UNITS * 8) as u64 {
                        u64::MAX
                    } else {
                        want
                    },
                )
            } else {
                e
            });
        }
        self.stats.allocated_since_gc += rem as u64;
        Ok(b)
    }

    /// The data of byte block `b`.
    pub fn bytes(&self, b: ByteRef) -> Result<&[u8], Error> {
        let (s, off) = self.bytes.block(b.0).ok_or(Error::BadRef)?;
        let len = header_len(s.data.read(off).ok_or(Error::BadRef)?) as usize;
        let start = (off + 1) * 8;
        s.data.get(start..start + len).ok_or(Error::BadRef)
    }

    /// Mutable data of byte block `b`. Handing out the slice is the write
    /// barrier: the segment is marked dirty.
    pub fn bytes_mut(&mut self, b: ByteRef) -> Result<&mut [u8], Error> {
        let (s, off) = self.bytes.block_mut(b.0).ok_or(Error::BadRef)?;
        let len = header_len(s.data.read(off).ok_or(Error::BadRef)?) as usize;
        let start = (off + 1) * 8;
        s.data.get_mut(start..start + len).ok_or(Error::BadRef)
    }

    /// Copies `len` bytes of block `src` from offset `from` into block
    /// `dst` at offset `to`; the blocks may be the same and the ranges may
    /// overlap. Like [`Heap::bytes_mut`], it marks `dst`'s segment dirty.
    /// Both ranges are checked before anything is written.
    pub fn copy_bytes(
        &mut self,
        src: ByteRef,
        from: usize,
        dst: ByteRef,
        to: usize,
        len: usize,
    ) -> Result<(), Error> {
        let at = |space: &Space<Vec<u8>>, b: ByteRef, off: usize| {
            let (s, unit) = space.block(b.0)?;
            let n = header_len(s.data.read(unit)?) as usize;
            (off.checked_add(len)? <= n).then(|| (unit + 1) * 8 + off)
        };
        let a = at(&self.bytes, src, from).ok_or(Error::BadRef)?;
        let b = at(&self.bytes, dst, to).ok_or(Error::BadRef)?;
        let (si, di) = (src.segment() as usize, dst.segment() as usize);
        let segs = &mut self.bytes.segs;
        if si == di {
            let s = segs.get_mut(di).ok_or(Error::BadRef)?;
            if s.data.len() < a.max(b) + len {
                return Err(Error::BadRef);
            }
            if cfg!(target_env = "musl") && a < b && b - a < len {
                // On musl, an overlapping move up (a bytearray's tail
                // shifting for an insert) goes from the top down in
                // pieces that each copy forward: musl's `memmove` copies
                // such a move backwards with `std; rep movsb`, 71 ms for
                // 64 MiB against 48 ms on glibc [M], past the step bound.
                // Each piece is read whole before its destination is
                // written, and that write only reaches bytes of this
                // piece or of the pieces above it, already moved. A piece
                // no longer than the gap does not overlap its
                // destination, so a wide gap moves in pieces of its own
                // length, each a forward `memcpy`; a narrow one moves 32
                // bytes at a time, loads and stores of a fixed size.
                let gap = b - a;
                let data = &mut s.data[a..b + len];
                let mut end = len;
                if gap >= 4096 {
                    while end > 0 {
                        let at = end - end.min(gap);
                        data.copy_within(at..end, gap + at);
                        end = at;
                    }
                } else {
                    while end >= 32 {
                        let at = end - 32;
                        let mut piece = [0u8; 32];
                        piece.copy_from_slice(&data[at..end]);
                        // Kept: without it LLVM may fuse the loop back
                        // into the one overlapping `memmove`.
                        let piece = core::hint::black_box(piece);
                        data[gap + at..gap + end].copy_from_slice(&piece);
                        end = at;
                    }
                    // The first bytes, fewer than 32.
                    let mut piece = [0u8; 32];
                    piece[..end].copy_from_slice(&data[..end]);
                    data[gap..gap + end].copy_from_slice(&piece[..end]);
                }
            } else if len >= 1 << 20 && b < a && a - b < 64 {
                // Like `move_values`, stay below glibc's `rep movsb`
                // threshold. A bytearray may be backed by demand-zero
                // pages: skip unchanged chunks so the writes do not
                // fault in those pages just to overwrite zeros.
                for at in (0..len).step_by(2048) {
                    let end = (at + 2048).min(len);
                    if !crate::bytes_eq(&s.data[a + at..a + end], &s.data[b + at..b + end]) {
                        s.data.copy_within(a + at..a + end, b + at);
                    }
                }
            } else {
                s.data.copy_within(a..a + len, b);
            }
            return Ok(());
        }
        let (lo, hi) = segs.split_at_mut(si.max(di));
        let (s, d) = if si < di {
            (lo.get(si), hi.first_mut())
        } else {
            (hi.first(), lo.get_mut(di))
        };
        let (Some(s), Some(d)) = (s, d) else {
            return Err(Error::BadRef);
        };
        let (Some(from), Some(into)) = (s.data.get(a..a + len), d.data.get_mut(b..b + len)) else {
            return Err(Error::BadRef);
        };
        into.copy_from_slice(from);
        Ok(())
    }

    // --- memory limit --------------------------------------------------

    /// Bytes committed by both spaces, segment bitmaps included.
    #[must_use]
    pub fn committed_bytes(&self) -> u64 {
        self.words.committed + self.bytes.committed
    }

    /// The memory limit in bytes.
    #[must_use]
    pub fn memory_limit(&self) -> u64 {
        self.config.memory_limit
    }

    /// Changes the memory limit without freeing existing allocations.
    /// Growth that needs additional budget fails until enough is released.
    pub fn set_memory_limit(&mut self, bytes: u64) {
        self.config.memory_limit = bytes;
    }

    /// Reserves part of the same limit for allocations owned by the engine
    /// outside the arena. A failed increase leaves the reservation unchanged.
    /// This is not serialized: the engine rebuilds it when restoring its data.
    pub fn set_external_bytes(&mut self, bytes: u64) -> Result<(), Error> {
        if bytes > self.external_bytes && bytes - self.external_bytes > self.available_bytes() {
            return Err(self.refuse(bytes - self.external_bytes));
        }
        #[cfg(feature = "budget-fault-injection")]
        if crate::budget_fault::reject(bytes.saturating_sub(self.external_bytes)) {
            return Err(self.refuse(bytes - self.external_bytes));
        }
        self.external_bytes = bytes;
        Ok(())
    }

    /// The bytes reserved outside the arena ([`Heap::set_external_bytes`]).
    #[must_use]
    pub fn external_bytes(&self) -> u64 {
        self.external_bytes
    }

    /// Reserves native buffer capacity independently of retained engine tables.
    /// Shared heap access suffices, so reservations may be made and grow while
    /// borrowing the heap; owners may release them even after the heap dies.
    /// Scratch is not serialized; snapshot callers own any live reservations.
    #[inline(never)]
    pub fn reserve_scratch(&self, bytes: usize) -> Result<Scratch, Error> {
        let counter = Arc::clone(&self.scratch);
        let mut reservation = Scratch { counter, bytes: 0 };
        reservation.resize(self, bytes)?;
        Ok(reservation)
    }

    /// [`Heap::refuse`] if a placement failed for room.
    #[cold]
    #[inline(never)]
    fn refuse_if(&self, e: Error, bytes: u64) -> Error {
        if e == Error::OutOfMemory {
            // Past the object size cap no collection makes room: recorded
            // as past the limit, which at limits above the cap it is not.
            self.refuse(if bytes > MAX_OBJECT_BYTES + 8 {
                u64::MAX
            } else {
                bytes
            });
        }
        e
    }

    /// Records a request of `bytes` refused for room: the last one is what
    /// [`Heap::take_refused`] gives.
    #[cold]
    #[inline(never)]
    pub fn refuse(&self, bytes: u64) -> Error {
        self.refused.store(bytes.max(1), Ordering::Relaxed);
        Error::OutOfMemory
    }

    /// Another collection would free nothing: the engine's last one
    /// between cells is the last change to the heap (`idle_collected`)
    /// and nothing was allocated since. Whatever allocates between cells
    /// (a load or a start refused part way, a host definition, a hint)
    /// ends it without marking it, and so does a release that replaces
    /// what it releases.
    #[must_use]
    pub fn idle(&self) -> bool {
        self.idle_collected && self.stats.allocated_since_gc == 0
    }

    /// The bytes of the last request refused for room since the last call
    /// (0: none), so a caller can tell a refusal a collection might help
    /// (a request no larger than the limit) from one it cannot (larger, or
    /// a cap refused before asking the heap).
    pub fn take_refused(&self) -> u64 {
        self.refused.swap(0, Ordering::Relaxed)
    }

    /// [`Heap::take_refused`] without taking it.
    #[must_use]
    pub fn peek_refused(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    /// Unreserved budget after arena, collector and external allocations.
    /// Excludes reusable free blocks inside already committed segments.
    #[must_use]
    #[inline(never)]
    pub fn available_bytes(&self) -> u64 {
        self.scratch_budget()
            .saturating_sub(self.scratch.load(Ordering::Relaxed) as u64)
    }

    /// Total bytes currently charged against [`HeapConfig::memory_limit`]:
    /// committed arena bytes, external reservations, mark stack capacity,
    /// segment metadata, scratch counter overhead and active scratch charges.
    #[must_use]
    pub fn total_charged_bytes(&self) -> u64 {
        self.committed_bytes()
            .saturating_add(self.external_bytes)
            .saturating_add(self.mark_stack.capacity() as u64 * 4)
            .saturating_add(self.inc.partial.capacity() as u64 * 8)
            .saturating_add(self.words.metadata_bytes())
            .saturating_add(self.bytes.metadata_bytes())
            .saturating_add((3 * size_of::<usize>()) as u64)
            .saturating_add(self.scratch.load(Ordering::Relaxed) as u64)
    }

    /// The ceiling for all scratch owners together, excluding their charges.
    fn scratch_budget(&self) -> u64 {
        self.config
            .memory_limit
            .saturating_sub(self.committed_bytes())
            .saturating_sub(self.external_bytes)
            .saturating_sub(self.mark_stack.capacity() as u64 * 4)
            .saturating_sub(self.inc.partial.capacity() as u64 * 8)
            .saturating_sub(self.words.metadata_bytes())
            .saturating_sub(self.bytes.metadata_bytes())
            .saturating_sub((3 * size_of::<usize>()) as u64)
    }

    /// Reserve before admitting objects, not when GC needs to reclaim them.
    pub(crate) fn reserve_marks(&mut self, capacity: usize) -> Result<(), Error> {
        if capacity == 0 {
            return Ok(());
        }
        // Use the same capacity classes after restore. Exact-sized restored
        // stacks would double on their first new object, past the original cap.
        let capacity = capacity
            .checked_next_power_of_two()
            .ok_or(Error::OutOfMemory)?;
        if capacity <= self.mark_stack.capacity() {
            return Ok(());
        }
        let extra = (capacity - self.mark_stack.capacity()) as u64 * 4;
        if extra > self.available_bytes() {
            return Err(self.refuse(extra));
        }
        #[cfg(feature = "budget-fault-injection")]
        if crate::budget_fault::reject(extra) {
            return Err(self.refuse(extra));
        }
        // Beyond the entries a mark has on the stack: the capacity is then
        // `capacity` exactly, as charged.
        self.mark_stack
            .try_reserve_exact(capacity - self.mark_stack.len().min(capacity))
            .map_err(|_| Error::OutOfMemory)
    }

    /// Preflight for an allocation of `bytes` (object slots or block data,
    /// header excluded). `false` means it would certainly fail with
    /// `OutOfMemory`. `true` may still fail if free space is too fragmented
    /// or admitting another object needs more collector/segment metadata.
    #[must_use]
    pub fn would_fit(&self, bytes: u64) -> bool {
        let fits = self.fits(bytes);
        if !fits {
            // Past the object size cap no collection makes room.
            self.refuse(if bytes > MAX_OBJECT_BYTES {
                u64::MAX
            } else {
                bytes
            });
        }
        fits
    }

    fn fits(&self, bytes: u64) -> bool {
        let Some(total) = bytes
            .div_ceil(8)
            .checked_add(1)
            .and_then(|u| u.checked_mul(8))
        else {
            return false;
        };
        if total >= LARGE_OBJECT_BYTES {
            return total
                .checked_add(16)
                .is_some_and(|total| total <= self.available_bytes());
        }
        let units = usize::try_from(total / 8).unwrap_or(usize::MAX);
        let fresh = self
            .words
            .fresh_cost(units)
            .min(self.bytes.fresh_cost(units));
        self.available_bytes() >= fresh
            || total <= self.words.free_bytes().max(self.bytes.free_bytes())
    }

    // --- lazy sweep ----------------------------------------------------

    /// Does the last collection's lazy sweep have segments left?
    #[must_use]
    pub fn sweeping(&self) -> bool {
        !self.words.pending.is_empty() || !self.bytes.pending.is_empty()
    }

    /// Sweeps up to `k` pending segments of each space.
    pub(crate) fn sweep_step(&mut self, k: usize) {
        self.words.sweep_some(k);
        self.bytes.sweep_some(k);
        self.take_lazily_freed();
    }

    /// Lazy sweeps freed blocks the last collection counted live.
    #[cold]
    fn take_lazily_freed(&mut self) {
        let units = core::mem::take(&mut self.words.lazily_freed)
            + core::mem::take(&mut self.bytes.lazily_freed);
        self.stats.live_bytes = self.stats.live_bytes.saturating_sub(units * 8);
    }

    /// Returns empty bump backing to the shared budget after a requested collection.
    pub fn release_empty_bumps(&mut self) {
        self.words.release_empty_bump();
        self.bytes.release_empty_bump();
    }

    /// Sweeps what the last collection left to allocation, so that every
    /// block with a start bit is live: before walking objects. A snapshot
    /// does not sweep; the image holds the pending segments as they are.
    pub fn finish_sweep(&mut self) {
        if !self.sweeping() {
            return;
        }
        self.words.finish_sweep();
        self.bytes.finish_sweep();
        self.take_lazily_freed();
    }
}

fn check_engine(type_id: u16, flags: u8) -> Result<(), Error> {
    if type_id < types::FIRST_ENGINE || flags & flags::CORE != 0 {
        Err(Error::BadType)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_block_size_includes_its_header_without_wrapping() {
        assert_eq!(Vec::<u64>::units_for(u32::MAX - 1), u32::MAX as usize);
        assert_eq!(
            Vec::<u64>::units_for(u32::MAX),
            usize::try_from(1_u64 << 32).unwrap_or(0)
        );
    }

    #[test]
    fn restored_collector_counts_stay_within_their_sources() {
        let restores = |heap: &Heap| {
            let mut image = Vec::new();
            heap.write_snapshot(&mut image);
            Heap::read_snapshot(&mut crate::Reader::new(&image), u64::MAX).is_ok()
        };
        let mut heap = Heap::default();
        assert!(heap.alloc(types::FIRST_ENGINE, 0, 1, 0).is_ok());
        heap.inc.mark = crate::gc::Mark::Running;
        heap.inc.cursor = 1;
        heap.stats.allocated_since_gc = 8;
        heap.inc.began = 3;
        for (paced, valid) in [(2, false), (3, true), (8, true), (9, false)] {
            heap.inc.paced = paced;
            assert_eq!(restores(&heap), valid);
        }
        heap.inc.paced = 3;
        heap.bytes.lazily_freed = 1;
        assert!(!restores(&heap));
    }

    /// The counters the collector paces by restore up to their bound and
    /// no further, as a live heap's never get near it; the statistics that
    /// only accumulate saturate instead.
    #[test]
    fn restored_pacing_counters_are_bounded_and_statistics_saturate() {
        let max = crate::snapshot::MAX_PACED;
        let refused = |heap: &Heap| restore(heap, u64::MAX, true).err();
        let mut heap = Heap::default();
        assert!(heap.alloc(types::FIRST_ENGINE, 0, 1, 0).is_ok());
        for k in 0..3 {
            for (n, ok) in [(max, true), (max + 1, false)] {
                let mut h = restore(&heap, u64::MAX, true).unwrap_or_default();
                let s = &mut h.stats;
                *[
                    &mut s.collections,
                    &mut s.live_bytes,
                    &mut s.allocated_since_gc,
                ][k] = n;
                assert_eq!(refused(&h).is_none(), ok, "counter {k} at {n}");
            }
        }
        heap.stats.total_freed_bytes = u64::MAX;
        heap.stats.freed_bytes = u64::MAX;
        heap.kept_since_gc = u64::MAX;
        let mut copy = restore(&heap, u64::MAX, true).unwrap_or_default();
        copy.stats.collections = u64::MAX;
        assert_eq!(copy.allocated_since_own_gc(), u64::MAX);
        assert!(copy.alloc(types::FIRST_ENGINE, 0, 1, 0).is_ok());
        let stats = copy.collect(&mut |_| {});
        assert_eq!(
            (stats.collections, stats.total_freed_bytes),
            (u64::MAX, u64::MAX)
        );
    }

    fn restore(heap: &Heap, max_commit: u64, check: bool) -> Result<Heap, Error> {
        let mut image = Vec::new();
        heap.write_snapshot(&mut image);
        let r = &mut crate::Reader::new(&image);
        if check {
            Heap::read_snapshot(r, max_commit)
        } else {
            Heap::read_snapshot_trusted(r, max_commit)
        }
    }

    /// The least limit `heap`'s image restores within.
    fn least(heap: &Heap, check: bool) -> u64 {
        let (mut lo, mut hi) = (0, 64 << 20);
        while lo + 1 < hi {
            let mid = u64::midpoint(lo, hi);
            match restore(heap, mid, check) {
                Ok(_) => hi = mid,
                Err(e) => {
                    assert_eq!(e, Error::OutOfMemory);
                    lo = mid;
                }
            }
        }
        hi
    }

    /// A checked restore checks each `str` block in place and takes no
    /// table for it: a heap of strs that fills its limit restores checked
    /// where it restores trusted, and as it was.
    #[test]
    fn a_checked_restore_of_strs_takes_no_table() {
        let mut heap = Heap::new(HeapConfig::default());
        let texts: Vec<Value> = (0..40_000)
            .filter_map(|i| heap.new_str(&alloc::format!("{i:0100}")).ok())
            .map(Value::from_str_ref)
            .collect();
        heap.collect(&mut |t| t.values(&texts));
        assert_eq!(least(&heap, true), least(&heap, false));
        let mut image = Vec::new();
        heap.write_snapshot(&mut image);
        let copy = restore(&heap, u64::MAX, true).unwrap_or_default();
        let mut again = Vec::new();
        copy.write_snapshot(&mut again);
        assert!(again == image);
    }

    /// A heap whose last collection left segments to its lazy sweep.
    fn sweeping() -> Heap {
        let mut heap = Heap::new(HeapConfig {
            memory_limit: 96 << 20,
            ..HeapConfig::default()
        });
        heap.set_incremental(1024, 0);
        let mut keep = Vec::new();
        for i in 0..5000 {
            let r = heap.alloc(types::FIRST_ENGINE, 0, 0, 512).unwrap_or(Ref(0));
            if i % 2 == 0 {
                keep.push(Value::from_ref(r, 0));
            }
        }
        heap.collect(&mut |t| t.values(&keep));
        assert!(heap.sweeping());
        heap
    }

    /// The lazy sweep's table of pending segments is charged as the other
    /// segment tables are, live and restored alike: a heap restores within
    /// the bytes it is charged, its tables with it, and not within less.
    #[test]
    fn the_pending_table_is_charged_live_and_restored() {
        let heap = sweeping();
        let words = &heap.words;
        assert!(words.pending.capacity() >= words.segs.len());
        let tables = words.segs.capacity() * size_of::<space::Seg<Vec<u64>>>()
            + words.marks.capacity() * size_of::<alloc::boxed::Box<[u64]>>()
            + (words.vacant.capacity() + words.pending.capacity()) * 8;
        assert_eq!(words.metadata_bytes(), tables as u64);
        let charged = heap.committed_bytes()
            + words.metadata_bytes()
            + heap.bytes.metadata_bytes()
            + heap.mark_stack.capacity() as u64 * 4;
        assert!(heap.memory_limit() - heap.available_bytes() >= charged);
        assert_eq!(least(&heap, true), charged);
        assert_eq!(least(&heap, false), charged);
    }

    /// A collection leaves to its lazy sweep only segments with a marked
    /// (live) block; it releases the others. A pending segment without one
    /// is refused.
    #[test]
    fn a_pending_segment_holds_a_marked_block() {
        let mut heap = sweeping();
        assert!(restore(&heap, u64::MAX, true).is_ok());
        let p = heap.words.pending[0];
        let live: u32 = heap.words.marks[p]
            .iter()
            .zip(heap.words.segs[p].starts.iter())
            .map(|(m, s)| (m & s).count_ones())
            .sum();
        heap.words.marks[p].fill(0);
        heap.objects -= live as usize;
        heap.objects_at_gc = heap.objects;
        assert_eq!(
            restore(&heap, u64::MAX, true).err(),
            Some(Error::BadSnapshot)
        );
    }

    /// A heap whose incremental mark has marked its roots, 100 small
    /// objects and one of 200 value slots, which are on the mark stack;
    /// and the wide one's address.
    fn marking() -> (Heap, u32) {
        let mut heap = Heap::new(HeapConfig::default());
        let wide = heap.alloc(types::FIRST_ENGINE, 0, 200, 0).unwrap_or(Ref(0));
        let mut roots = alloc::vec![Value::from_ref(wide, 0)];
        for _ in 0..100 {
            let r = heap.alloc(types::FIRST_ENGINE, 0, 1, 0).unwrap_or(Ref(0));
            roots.push(Value::from_ref(r, 0));
        }
        heap.set_incremental(4, 0);
        heap.force_collection();
        assert!(
            heap.collect_step(&mut |t| t.values(&roots), &mut |_| {})
                .is_none()
        );
        assert!(heap.marking());
        assert_eq!(heap.mark_stack.len(), 101);
        (heap, wide.0)
    }

    /// A restored mark's lists name each object once each, as the
    /// collector pushes them (an object may be in both); a partly scanned
    /// object's next slot is past its first chunk and short of its end;
    /// and the rescan cursor of a mark in progress starts at segment 1.
    #[test]
    fn a_restored_mark_keeps_its_lists_and_cursor_as_the_collector_does() {
        let refused = |heap: &Heap| restore(heap, u64::MAX, true).err();
        let (mut heap, wide) = marking();
        assert_eq!(refused(&heap), None);
        for (from, ok) in [(0, false), (64, true), (199, true), (200, false)] {
            heap.inc.partial = alloc::vec![(wide, from)];
            assert_eq!(refused(&heap).is_none(), ok, "next slot {from} of 200");
        }
        heap.inc.partial = alloc::vec![(wide, 64), (wide, 128)];
        assert_eq!(refused(&heap), Some(Error::BadSnapshot));
        heap.inc.partial.pop();
        let top = heap.mark_stack.last().copied().unwrap_or(0);
        heap.mark_stack.insert(0, top);
        assert_eq!(refused(&heap), Some(Error::BadSnapshot));
        heap.mark_stack.remove(0);
        assert_eq!(refused(&heap), None);
        heap.inc.cursor = 0;
        assert_eq!(refused(&heap), Some(Error::BadSnapshot));
        // Before a heap's first mark, its cursor is 0.
        assert_eq!(refused(&Heap::default()), None);
    }

    /// A marked object of a clean segment reaches no unmarked block unless
    /// it waits on the mark stack, or, for the slots not scanned yet, in
    /// the partial list: the remark would not rescan it.
    #[test]
    fn a_restored_marks_scanned_objects_reach_only_marked_ones() {
        let refused = |heap: &Heap| restore(heap, u64::MAX, true).err();
        let (mut heap, wide) = marking();
        let fresh = heap.alloc(types::FIRST_ENGINE, 0, 1, 0).unwrap_or(Ref(0));
        let clean = |heap: &mut Heap| heap.words.segs.iter_mut().for_each(|s| s.dirty = 0);
        let to_fresh = Value::from_ref(fresh, 0);
        // A grey object may reach it; once scanned (off the stack), not.
        let grey = heap.mark_stack[1];
        assert!(heap.set(Ref(grey), 0, to_fresh).is_ok());
        clean(&mut heap);
        assert_eq!(refused(&heap), None);
        heap.mark_stack.remove(1);
        assert_eq!(refused(&heap), Some(Error::BadSnapshot));
        heap.mark_stack.insert(1, grey);
        // The wide object scanned up to slot 64, off the stack.
        heap.mark_stack.retain(|&a| a != wide);
        heap.inc.partial = alloc::vec![(wide, 64)];
        assert!(heap.set(Ref(wide), 100, to_fresh).is_ok());
        clean(&mut heap);
        assert_eq!(refused(&heap), None);
        assert!(heap.set(Ref(wide), 10, to_fresh).is_ok());
        clean(&mut heap);
        assert_eq!(refused(&heap), Some(Error::BadSnapshot));
    }

    /// The partial list is admitted within the limit before it is
    /// allocated, and a checked restore's mark check takes no copies of
    /// the lists: it fits the limit a trusted restore does.
    #[test]
    fn a_restored_marks_lists_fit_the_limit_and_their_check_takes_no_room() {
        let (mut heap, wide) = marking();
        heap.inc.partial = alloc::vec![(wide, 64)];
        let limit = least(&heap, false);
        assert_eq!(least(&heap, true), limit);
        heap.inc.partial = alloc::vec![(wide, 64); 1 << 17];
        assert_eq!(restore(&heap, limit, false).err(), Some(Error::OutOfMemory));
        assert_eq!(restore(&heap, limit, true).err(), Some(Error::OutOfMemory));
    }

    /// A mark in flight has entries on the stack: growing it then must
    /// end at the capacity the growth was admitted and is charged for,
    /// not that many slots past the entries.
    #[test]
    fn growing_the_mark_stack_with_entries_on_it_reserves_what_it_charges() {
        let mut heap = Heap::new(HeapConfig::default());
        assert!(heap.reserve_marks(64).is_ok());
        heap.mark_stack.extend(0..40);
        let before = heap.available_bytes();
        assert!(heap.reserve_marks(100).is_ok());
        assert_eq!(heap.mark_stack.capacity(), 128);
        assert_eq!(before - heap.available_bytes(), 64 * 4);
    }

    #[test]
    fn seg_stays_64_bytes() {
        assert_eq!(size_of::<space::Seg<Vec<u64>>>(), 64);
        assert_eq!(size_of::<space::Seg<Vec<u8>>>(), 64);
    }

    /// Builds a sealed multi-MiB heap with `old` (1 value slot) inside a
    /// sealed word segment, plus `roots` keeping > 1.5 MiB live across sealed
    /// segments.
    fn sealed_setup_heap() -> (Heap, Ref, Vec<Value>) {
        let mut heap = Heap::new(HeapConfig {
            memory_limit: 64 << 20,
            ..HeapConfig::default()
        });
        let old = heap.alloc(types::FIRST_ENGINE, 0, 1, 0).unwrap_or(Ref(0));
        let mut roots = alloc::vec![Value::from_ref(old, 0)];
        // ~1.6 MiB of word objects so setup exceeds `SEAL_MIN_LIVE` (1 MiB).
        for _ in 0..4000 {
            let r = heap.alloc(types::FIRST_ENGINE, 0, 1, 50).unwrap_or(Ref(0));
            roots.push(Value::from_ref(r, 0));
        }
        heap.request_seal();
        heap.collect(&mut |t| t.values(&roots));
        assert!(heap.has_sealed());
        let (old_seg, _) = space::split(old.0);
        assert!(heap.words.is_sealed(old_seg));
        // All segments were sealed -> `DIRTY_OLD` cleared.
        assert_eq!(heap.words.segs[old_seg].dirty & space::DIRTY_OLD, 0);
        (heap, old, roots)
    }

    #[test]
    fn minor_gc_dirty_old_keeps_young_alive_and_cleans_after_clear() {
        let (mut heap, old, roots) = sealed_setup_heap();
        let (old_seg, _) = space::split(old.0);

        // Allocate young word and byte objects (unsealed segments) and point
        // `old` -> `young` -> `young_bytes`, with NO direct root to `young`.
        let young_bytes = heap.alloc_bytes(b"young payload").unwrap_or(ByteRef(0));
        let young = heap
            .alloc_init(
                types::FIRST_ENGINE,
                0,
                &[Value::from_byte_ref(young_bytes)],
                &[],
            )
            .unwrap_or(Ref(0));
        let (yseg, _) = space::split(young.0);
        assert!(!heap.words.is_sealed(yseg));
        assert!(heap.set(old, 0, Value::from_ref(young, 0)).is_ok());
        assert_ne!(heap.words.segs[old_seg].dirty & space::DIRTY_OLD, 0);

        // Also allocate an unreachable young object that minor GC must free.
        let garbage = heap.alloc(types::FIRST_ENGINE, 0, 0, 4).unwrap_or(Ref(0));

        // Trigger a minor collection via `collect_step`.
        let stats = heap.collect_step(&mut |t| t.values(&roots), &mut |_| {});
        assert!(stats.is_some());
        assert_eq!(heap.minor_runs(), 1);
        assert!(
            heap.header(young).is_ok(),
            "young reachable from dirty old must survive"
        );
        assert_eq!(heap.bytes(young_bytes), Ok(&b"young payload"[..]));
        assert_eq!(
            heap.header(garbage),
            Err(Error::BadRef),
            "unreachable young must be freed"
        );
        // `old_seg` still points to `young`, so `DIRTY_OLD` must remain set.
        assert_ne!(heap.words.segs[old_seg].dirty & space::DIRTY_OLD, 0);

        // `Heap::fork` clones sealed bitmaps, `sealed_objects`, and `minor_runs`.
        let forked = heap.fork();
        assert_eq!(forked.sealed_segment_count(), heap.sealed_segment_count());
        assert_eq!(forked.words.sealed_objects, heap.words.sealed_objects);
        assert_eq!(forked.minor_runs(), heap.minor_runs());

        // Clear the old -> young reference; next minor GC frees `young` AND
        // clears `DIRTY_OLD` on `old_seg`.
        assert!(heap.set(old, 0, Value::NONE).is_ok());
        let stats = heap.collect_step(&mut |t| t.values(&roots), &mut |_| {});
        assert!(stats.is_some());
        assert_eq!(heap.minor_runs(), 2);
        assert_eq!(heap.header(young), Err(Error::BadRef));
        assert_eq!(heap.bytes(young_bytes), Err(Error::BadRef));
        assert_eq!(heap.words.segs[old_seg].dirty & space::DIRTY_OLD, 0);
    }

    #[test]
    fn minor_gc_sealed_intern_table_prunes_young_strings_without_redirtying() {
        let mut heap = Heap::new(HeapConfig {
            memory_limit: 64 << 20,
            ..HeapConfig::default()
        });
        let s_old = heap.intern("sealed_ident").unwrap_or(ByteRef(0));
        let mut roots = alloc::vec![Value::from_str_ref(s_old)];
        // Fill > 1.5 MiB so both `intern_table` and `s_old` get sealed.
        for _ in 0..4000 {
            let r = heap.alloc(types::FIRST_ENGINE, 0, 0, 50).unwrap_or(Ref(0));
            roots.push(Value::from_ref(r, 0));
        }
        heap.request_seal();
        heap.collect(&mut |t| t.values(&roots));
        let table = heap.intern_table.unwrap_or(Ref(0));
        let (tseg, _) = space::split(table.0);
        let (s_old_seg, _) = space::split(s_old.0);
        assert!(heap.words.is_sealed(tseg));
        assert!(heap.bytes.is_sealed(s_old_seg));
        assert_eq!(heap.words.segs[tseg].dirty & space::DIRTY_OLD, 0);

        // Intern an unrooted young string (in a fresh unsealed byte segment).
        let s_young = heap.intern("transient_young_ident").unwrap_or(ByteRef(0));
        let (s_young_seg, _) = space::split(s_young.0);
        assert!(!heap.bytes.is_sealed(s_young_seg));
        // Interning must NOT set `DIRTY_OLD` on `intern_table`'s sealed segment.
        assert_eq!(heap.words.segs[tseg].dirty & space::DIRTY_OLD, 0);
        assert_eq!(heap.interned_count(), 2);

        // Minor GC without `s_young` in roots (even without `s_old` in roots,
        // `s_old` is in a sealed byte segment and must not be pruned!).
        let no_str_roots = &roots[1..];
        let stats = heap.collect_step(&mut |t| t.values(no_str_roots), &mut |_| {});
        assert!(stats.is_some());
        assert_eq!(heap.minor_runs(), 1);
        assert_eq!(
            heap.interned_count(),
            1,
            "young interned string must be pruned"
        );
        assert_eq!(
            heap.intern("sealed_ident"),
            Ok(s_old),
            "sealed string keeps identity"
        );
        assert_eq!(
            heap.str_bytes(s_young),
            Err(Error::BadRef),
            "young interned string block must be freed"
        );
        // `prune_intern` must not have re-dirtied `intern_table`'s segment.
        assert_eq!(heap.words.segs[tseg].dirty & space::DIRTY_OLD, 0);
    }

    #[test]
    fn minor_gc_sealed_intern_table_growth_clears_retired_table_and_restores() {
        let mut heap = Heap::new(HeapConfig {
            memory_limit: 64 << 20,
            ..HeapConfig::default()
        });
        let s_old = heap.intern("sealed_ident").unwrap_or(ByteRef(0));
        let mut roots = alloc::vec![Value::from_str_ref(s_old)];
        // Fill > 1.5 MiB so both `intern_table` and `s_old` get sealed.
        for _ in 0..4000 {
            let r = heap.alloc(types::FIRST_ENGINE, 0, 0, 50).unwrap_or(Ref(0));
            roots.push(Value::from_ref(r, 0));
        }
        heap.request_seal();
        heap.collect(&mut |t| t.values(&roots));
        let old_table = heap.intern_table.unwrap_or(Ref(0));
        let (old_tseg, _) = space::split(old_table.0);
        let (s_old_seg, _) = space::split(s_old.0);
        assert!(heap.words.is_sealed(old_tseg));
        assert!(heap.bytes.is_sealed(s_old_seg));
        assert_eq!(heap.words.segs[old_tseg].dirty & space::DIRTY_OLD, 0);

        // Intern enough unrooted young strings to force `grow_interned`.
        let young: Vec<ByteRef> = (0..64)
            .map(|i| {
                heap.intern(&alloc::format!("transient_young_{i}"))
                    .unwrap_or(ByteRef(0))
            })
            .collect();
        assert_ne!(
            heap.intern_table,
            Some(old_table),
            "intern table must have grown"
        );
        // Retired sealed table must be cleared without dirtying its segment.
        assert_eq!(heap.words.segs[old_tseg].dirty & space::DIRTY_OLD, 0);
        let old_slots = heap.slot_words(old_table).unwrap_or(&[]);
        assert_eq!(
            old_slots.first().copied(),
            Value::int(0).map(Value::to_bits)
        );
        assert!(old_slots[1..].iter().all(|&w| w == Value::UNDEFINED.0));

        // Checked snapshot/restore must pass immediately after growth (no clean
        // sealed segment holding young `HI_STR` refs in `old_table`).
        assert!(restore(&heap, u64::MAX, true).is_ok());

        // Minor GC drops all unrooted young strings while keeping `s_old`.
        let no_str_roots = &roots[1..];
        let stats = heap.collect_step(&mut |t| t.values(no_str_roots), &mut |_| {});
        assert!(stats.is_some());
        assert_eq!(heap.minor_runs(), 1);
        assert_eq!(heap.interned_count(), 1);
        assert_eq!(heap.words.segs[old_tseg].dirty & space::DIRTY_OLD, 0);
        for &s in &young {
            assert_eq!(
                heap.str_bytes(s),
                Err(Error::BadRef),
                "young interned string must be freed, not pinned by retired table"
            );
        }

        // Checked snapshot/restore after minor GC must pass `check_intern_table`
        // and `check_mark` with zero dangling refs.
        let mut restored = restore(&heap, u64::MAX, true).unwrap_or_default();
        assert_eq!(restored.interned_count(), 1);
        assert_eq!(restored.find_interned("sealed_ident"), Some(s_old));
        assert!(restored.intern("fresh_after_restore").is_ok());
    }

    #[test]
    fn minor_gc_mutable_sealed_large_byte_block_accounting() {
        let mut heap = Heap::new(HeapConfig {
            memory_limit: 64 << 20,
            ..HeapConfig::default()
        });
        // Dedicated large byte block (256 KiB >= LARGE_UNITS) + 1.2 MiB setup.
        let big = heap.alloc_bytes_zeroed(256 * 1024).unwrap_or(ByteRef(0));
        let mut roots = alloc::vec![Value::from_byte_ref(big)];
        for _ in 0..3000 {
            let r = heap.alloc(types::FIRST_ENGINE, 0, 0, 50).unwrap_or(Ref(0));
            roots.push(Value::from_ref(r, 0));
        }
        heap.request_seal();
        let before = heap.collect(&mut |t| t.values(&roots));
        let (bseg, _) = space::split(big.0);
        assert!(heap.bytes.segs[bseg].large);
        assert!(heap.bytes.is_sealed(bseg));

        // Grow the sealed large byte block in place (`append_large`).
        let extra = alloc::vec![7u8; 64 * 1024];
        let big2 = heap.append_bytes(big, &extra, 0).unwrap_or(ByteRef(0));
        assert_eq!(big2, big, "large byte block grows in place");

        let minor_stats = heap
            .collect_step(&mut |t| t.values(&roots), &mut |_| {})
            .unwrap_or_default();
        assert_eq!(heap.minor_runs(), 1);
        assert_eq!(minor_stats.live_bytes, before.live_bytes + 64 * 1024);

        // Full major GC must agree on exact `live_bytes`.
        let major_stats = heap.collect(&mut |t| t.values(&roots));
        assert_eq!(major_stats.live_bytes, minor_stats.live_bytes);
    }

    #[test]
    fn sealed_bitmap_must_end_at_its_last_nonzero_word() {
        let (mut heap, _, _) = sealed_setup_heap();
        // Enough young segments for a second bitmap word to be in bounds.
        for _ in 0..64 {
            assert!(heap.alloc(types::FIRST_ENGINE, 0, 40_000, 0).is_ok());
        }
        assert!(heap.words.segs.len() > 64);
        assert_eq!(heap.words.sealed.len(), 1);
        assert!(restore(&heap, u64::MAX, true).is_ok());
        heap.words.sealed.push(0);
        assert_eq!(
            restore(&heap, u64::MAX, true).err(),
            Some(Error::BadSnapshot)
        );
    }

    #[test]
    fn restored_sealed_invariants_are_checked() {
        let refused = |heap: &Heap| restore(heap, u64::MAX, true).err();
        let (mut heap, old, mut roots) = sealed_setup_heap();
        let (old_seg, _) = space::split(old.0);

        // Allocate a dead block *before* `young` so minor sweep lists it on
        // `free_lists` rather than shrinking the bump tail.
        let young_bytes = heap.alloc_bytes(b"young_bytes").unwrap_or(ByteRef(0));
        let _dead = heap.alloc(types::FIRST_ENGINE, 0, 0, 4).unwrap_or(Ref(0));
        let young = heap.alloc(types::FIRST_ENGINE, 0, 1, 0).unwrap_or(Ref(0));
        roots.push(Value::from_ref(young, 0));
        roots.push(Value::from_byte_ref(young_bytes));
        assert!(heap.set(old, 0, Value::from_ref(young, 0)).is_ok());
        // Minor GC frees `_dead` into `free_lists` while keeping `old_seg` sealed+dirty.
        assert!(
            heap.collect_step(&mut |t| t.values(&roots), &mut |_| {})
                .is_some()
        );
        assert_eq!(heap.minor_runs(), 1);

        // Valid sealed snapshot round-trips (checked & trusted at same least limit).
        assert_eq!(least(&heap, true), least(&heap, false));
        let round = restore(&heap, u64::MAX, true).unwrap_or_default();
        assert_eq!(round.sealed_segment_count(), heap.sealed_segment_count());
        assert_eq!(round.words.sealed_objects, heap.words.sealed_objects);
        assert_eq!(round.minor_runs(), heap.minor_runs());

        // 1. Clean sealed word segment pointing to an unsealed word object -> rejected!
        let mut bad_word = heap.fork();
        bad_word.words.segs[old_seg].dirty &= !space::DIRTY_OLD;
        assert_eq!(refused(&bad_word), Some(Error::BadSnapshot));

        // 2. Clean sealed word segment pointing to an unsealed byte block -> rejected!
        let mut bad_bytes = heap.fork();
        assert!(
            bad_bytes
                .set(old, 0, Value::from_byte_ref(young_bytes))
                .is_ok()
        );
        bad_bytes.words.segs[old_seg].dirty &= !space::DIRTY_OLD;
        assert_eq!(refused(&bad_bytes), Some(Error::BadSnapshot));

        // 2b. Clean sealed `intern_table` pointing to an unsealed young `str` -> accepted!
        let mut intern_ok = heap.fork();
        assert!(intern_ok.set(old, 0, Value::NONE).is_ok());
        assert!(
            intern_ok
                .collect_step(&mut |t| t.values(&roots), &mut |_| {})
                .is_some()
        );
        let s_young = intern_ok
            .intern("checked_restore_young_str")
            .unwrap_or(ByteRef(0));
        let _ = s_young;
        assert_eq!(intern_ok.words.segs[old_seg].dirty & space::DIRTY_OLD, 0);
        assert_eq!(refused(&intern_ok), None);

        // 3. Sealed bit set on active `bump` segment -> rejected!
        let mut bad_bump = heap.fork();
        let bump = bad_bump.words.bump;
        assert_ne!(bump, 0);
        let need = (bump >> 6) + 1;
        if bad_bump.words.sealed.len() < need {
            bad_bump.words.sealed.resize(need, 0);
        }
        space::set_bit(&mut bad_bump.words.sealed, bump);
        assert_eq!(refused(&bad_bump), Some(Error::BadSnapshot));

        // 4. Sealed bit 0 set -> rejected!
        let mut bad_zero = heap.fork();
        bad_zero.words.sealed[0] |= 1;
        assert_eq!(refused(&bad_zero), Some(Error::BadSnapshot));

        // 5. Out-of-bounds sealed bit set -> rejected!
        let mut bad_oob = heap.fork();
        let oob = bad_oob.words.segs.len();
        if oob < bad_oob.words.sealed.len() * 64 {
            space::set_bit(&mut bad_oob.words.sealed, oob);
            assert_eq!(refused(&bad_oob), Some(Error::BadSnapshot));
        }

        // 6. Sealed segment overlapping a free-list block -> rejected!
        let mut bad_free = heap.fork();
        let (yseg, _) = space::split(young.0);
        assert!(bad_free.words.lists.free_units > 0);
        bad_free.words.bump = 0;
        let need = (yseg >> 6) + 1;
        if bad_free.words.sealed.len() < need {
            bad_free.words.sealed.resize(need, 0);
        }
        space::set_bit(&mut bad_free.words.sealed, yseg);
        assert_eq!(refused(&bad_free), Some(Error::BadSnapshot));

        // 7. Sealed segment while `marking()` is active -> rejected!
        let mut bad_mark = heap.fork();
        bad_mark.inc.mark = crate::gc::Mark::Running;
        bad_mark.inc.cursor = 1;
        assert_eq!(refused(&bad_mark), Some(Error::BadSnapshot));
    }
}
