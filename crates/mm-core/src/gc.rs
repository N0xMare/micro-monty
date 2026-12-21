//! Precise, non-moving mark-sweep (docs/spec.md §9.2), run only when the
//! engine calls `Heap::collect` at a safepoint.
//!
//! Marking is iterative: an explicit stack of word addresses, each object
//! pushed at most once (it is marked when pushed), so deep graphs cannot
//! overflow the Rust stack. Before admitting each object, the heap reserves
//! room for its `u32` stack entry within the memory budget. Collection never
//! needs to grow the stack; excess capacity is released afterward. Marks live
//! in the side bitmaps, so marking writes no object memory. The intern table
//! is weak: only strings reachable from ordinary roots survive collection.
//! [`Heap::collect_weak`] lets the engine keep weak tables of its own.
//!
//! Over [`MIN_LIVE`] live bytes a due collection is incremental
//! ([`Heap::collect_step`], docs/spec.md §9.2): marking runs a slice per
//! safepoint, so a park can follow any slice, with no write barrier beyond
//! the setters' segment flags. The mutator runs between slices; its writes
//! to value slots set [`crate::space::DIRTY_REFS`] on their segment, and
//! the marked objects of such segments are rescanned (mostly-parallel
//! marking, Boehm, Demers and Shenker 1991) until a pass finds few, then
//! a remark of the roots and the remaining dirty segments ends the mark in
//! one step. Objects allocated during a mark are unmarked; anything that
//! reaches one is a root or a written slot, so the remark finds it. A mark
//! with too little room left to let the mutator go on allocating, or one
//! that does not converge (writes spread over the heap), is held
//! ([`Heap::holding`]): it goes on a slice per safepoint with no mutator
//! code between slices, so a park can still follow any slice. The sweep
//! that follows is lazy (`Space::pending`).

use crate::heap::{GcStats, Header, Heap, Ref};
use crate::space::{DIRTY_OLD, SEG_COST, Seal, Seg, Space, Store, split};
use crate::value::{HI_BYTES, HI_REF, HI_STR, Value};
use alloc::{boxed::Box, vec::Vec};

type Words = Space<Vec<u64>>;
type Bytes = Space<Vec<u8>>;

/// Minimum live bytes for sealing old segments (both auto-sealing and
/// `Session::setup_done`), so small heaps keep `sealed` empty and pay zero
/// minor-GC overhead.
pub const SEAL_MIN_LIVE: u64 = 1 << 20;

/// Maximum consecutive minor collections before falling back to a major
/// collection so dead old objects are reclaimed periodically even without OOM.
const MAX_MINOR_RUNS: u32 = 16;

/// Transient requests between cells, consumed before the guest runs.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Collection {
    #[default]
    Full,
    Seal,
    Minor,
}

/// Hands roots to a collection. Everything reachable from a root survives.
pub struct Tracer<'a> {
    words: &'a mut Words,
    bytes: &'a mut Bytes,
    stack: &'a mut Vec<u32>,
    minor: bool,
}

impl Tracer<'_> {
    /// A root value. Non-references and invalid references are ignored.
    /// Out of line: called from root-scanning sites only (not the mark loop),
    /// so keeping both major and minor paths out of line avoids duplicating
    /// them into every root call site.
    #[inline(never)]
    pub fn value(&mut self, v: Value) {
        if self.minor {
            mark_value_minor(
                &self.words.segs,
                &mut self.words.marks,
                &self.bytes.segs,
                &mut self.bytes.marks,
                self.stack,
                v.0,
            );
        } else {
            mark_value(
                &self.words.segs,
                &mut self.words.marks,
                &self.bytes.segs,
                &mut self.bytes.marks,
                self.stack,
                v.0,
            );
        }
    }

    /// Is `v` marked so far (it survives)? Non-references and blocks in
    /// sealed segments (during minor GC) are.
    #[must_use]
    pub fn marked(&self, v: Value) -> bool {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "low 32 bits are the reference"
        )]
        let (seg, off) = split(v.0 as u32);
        let (sealed, marks) = match v.0 >> 48 {
            HI_REF => (&self.words.sealed, &self.words.marks),
            HI_BYTES | HI_STR => (&self.bytes.sealed, &self.bytes.marks),
            _ => return true,
        };
        (!sealed.is_empty() && crate::space::bit(sealed, seg))
            || marks.get(seg).is_some_and(|m| crate::space::bit(m, off))
    }

    /// Several root values.
    #[inline(never)]
    pub fn values(&mut self, vs: &[Value]) {
        if self.minor {
            for &v in vs {
                mark_value_minor(
                    &self.words.segs,
                    &mut self.words.marks,
                    &self.bytes.segs,
                    &mut self.bytes.marks,
                    self.stack,
                    v.0,
                );
            }
        } else {
            for &v in vs {
                mark_value(
                    &self.words.segs,
                    &mut self.words.marks,
                    &self.bytes.segs,
                    &mut self.bytes.marks,
                    self.stack,
                    v.0,
                );
            }
        }
    }

    /// Keeps object `r` alive but traces only its first `n` value slots, as
    /// for a frame stack whose slots above the top are dead. If `r` is also
    /// reachable as an ordinary value, whichever is seen first wins.
    #[inline(never)]
    pub fn object_prefix(&mut self, r: Ref, n: u32) {
        let marked = if self.minor {
            try_mark_minor(&self.words.segs, &mut self.words.marks, r.raw())
        } else {
            try_mark(&self.words.segs, &mut self.words.marks, r.raw())
        };
        if !marked {
            return;
        }
        let (seg, off) = split(r.raw());
        let Some(s) = self.words.segs.get(seg) else {
            return;
        };
        let Some(header) = s.data.read(off) else {
            return;
        };
        let n = Header::nvals_of(header).min(n) as usize;
        for i in 0..n {
            let Some(w) = self
                .words
                .segs
                .get(seg)
                .and_then(|s| s.data.read(off + 1 + i))
            else {
                break;
            };
            self.value(Value(w));
        }
    }
}

/// Sets the mark bit of the block starting at `a`; `false` if it is not a
/// block start or was already marked.
#[inline]
fn try_mark<S>(segs: &[Seg<S>], marks: &mut [Box<[u64]>], a: u32) -> bool {
    let (seg, off) = split(a);
    let Some(s) = segs.get(seg) else {
        return false;
    };
    if !crate::space::bit(&s.starts, off) {
        return false;
    }
    let Some(w) = marks.get_mut(seg).and_then(|m| m.get_mut(off >> 6)) else {
        return false;
    };
    let bit = 1 << (off & 63);
    if *w & bit != 0 {
        return false;
    }
    *w |= bit;
    true
}

#[allow(
    clippy::inline_always,
    reason = "wasm32 keeps the incremental mark loop as calls otherwise, 2x slower [M]"
)]
#[inline(always)]
fn mark_value(
    wsegs: &[Seg<Vec<u64>>],
    wmarks: &mut [Box<[u64]>],
    bsegs: &[Seg<Vec<u8>>],
    bmarks: &mut [Box<[u64]>],
    stack: &mut Vec<u32>,
    w: u64,
) {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "low 32 bits are the reference"
    )]
    let a = w as u32;
    match w >> 48 {
        HI_REF => {
            if try_mark(wsegs, wmarks, a) {
                stack.push(a);
            }
        }
        // A `str` is a leaf: its block holds no references.
        HI_BYTES | HI_STR => {
            try_mark(bsegs, bmarks, a);
        }
        _ => {}
    }
}

/// Scans marked objects until the stack is empty.
fn drain(words: &mut Words, bytes: &mut Bytes, stack: &mut Vec<u32>) {
    while let Some(a) = stack.pop() {
        let (seg, off) = split(a);
        let Some(s) = words.segs.get(seg) else {
            continue;
        };
        let Some(header) = s.data.read(off) else {
            continue;
        };
        let n = Header::nvals_of(header) as usize;
        let Some(slots) = s.data.get(off + 1..off + 1 + n) else {
            continue;
        };
        for &w in slots {
            mark_value(
                &words.segs,
                &mut words.marks,
                &bytes.segs,
                &mut bytes.marks,
                stack,
                w,
            );
        }
    }
}

/// Like [`try_mark`], skipping any address inside a sealed segment (via its
/// runtime [`Seg::sealed_flag`] mirror, synced at the start of `collect_minor`).
#[inline]
fn try_mark_minor<S: Store>(segs: &[Seg<S>], marks: &mut [Box<[u64]>], a: u32) -> bool {
    let (seg, off) = split(a);
    let Some(s) = segs.get(seg) else {
        return false;
    };
    if s.sealed_flag() || !crate::space::bit(&s.starts, off) {
        return false;
    }
    let Some(w) = marks.get_mut(seg).and_then(|m| m.get_mut(off >> 6)) else {
        return false;
    };
    let bit = 1 << (off & 63);
    if *w & bit != 0 {
        return false;
    }
    *w |= bit;
    true
}

#[allow(
    clippy::inline_always,
    reason = "matches mark_value: keeps minor mark loop register-resident without spilling args"
)]
#[inline(always)]
fn mark_value_minor(
    wsegs: &[Seg<Vec<u64>>],
    wmarks: &mut [Box<[u64]>],
    bsegs: &[Seg<Vec<u8>>],
    bmarks: &mut [Box<[u64]>],
    stack: &mut Vec<u32>,
    w: u64,
) {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "low 32 bits are the reference"
    )]
    let a = w as u32;
    match w >> 48 {
        HI_REF => {
            if try_mark_minor(wsegs, wmarks, a) {
                stack.push(a);
            }
        }
        HI_BYTES | HI_STR => {
            try_mark_minor(bsegs, bmarks, a);
        }
        _ => {}
    }
}

/// Scans marked unsealed objects until `stack` is empty, ignoring sealed targets.
#[inline(never)]
fn drain_minor(words: &mut Words, bytes: &mut Bytes, stack: &mut Vec<u32>) {
    while let Some(a) = stack.pop() {
        let (seg, off) = split(a);
        let Some(s) = words.segs.get(seg) else {
            continue;
        };
        let Some(header) = s.data.read(off) else {
            continue;
        };
        let n = Header::nvals_of(header) as usize;
        let Some(slots) = s.data.get(off + 1..off + 1 + n) else {
            continue;
        };
        for &w in slots {
            mark_value_minor(
                &words.segs,
                &mut words.marks,
                &bytes.segs,
                &mut bytes.marks,
                stack,
                w,
            );
        }
    }
}

/// Scans every dirty (`DIRTY_OLD`) sealed word segment for references to
/// unsealed objects/blocks (skipping the weak `intern_table`). Clears
/// `DIRTY_OLD` on a segment only when zero references to any unsealed
/// segment were found in it.
#[inline(never)]
fn rescan_sealed(
    words: &mut Words,
    bytes: &mut Bytes,
    intern_table: Option<Ref>,
    stack: &mut Vec<u32>,
) {
    if !words.has_sealed() {
        return;
    }
    let intern_raw = intern_table.map(Ref::raw);
    for idx in 1..words.segs.len() {
        if !words.is_sealed(idx) {
            continue;
        }
        let Some(s) = words.segs.get(idx) else {
            continue;
        };
        if !s.present || s.dirty & DIRTY_OLD == 0 {
            continue;
        }
        let mut points_young = false;
        for (w, &start_bits) in s.starts.iter().enumerate() {
            let mut bits = start_bits;
            while bits != 0 {
                let off = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if Some(crate::space::addr_of(idx, off)) == intern_raw {
                    continue;
                }
                let Some(header) = s.data.read(off) else {
                    continue;
                };
                let n = Header::nvals_of(header) as usize;
                let Some(slots) = s.data.get(off + 1..off + 1 + n) else {
                    continue;
                };
                for &val in slots {
                    match val >> 48 {
                        HI_REF => {
                            #[allow(
                                clippy::cast_possible_truncation,
                                reason = "low 32 bits are the reference"
                            )]
                            let target = val as u32;
                            let (tseg, _) = split(target);
                            if words.segs.get(tseg).is_some_and(|ts| !ts.sealed_flag()) {
                                points_young = true;
                                if try_mark(&words.segs, &mut words.marks, target) {
                                    stack.push(target);
                                }
                            }
                        }
                        HI_BYTES | HI_STR => {
                            #[allow(
                                clippy::cast_possible_truncation,
                                reason = "low 32 bits are the reference"
                            )]
                            let target = val as u32;
                            let (tseg, _) = split(target);
                            if bytes.segs.get(tseg).is_some_and(|ts| !ts.sealed_flag()) {
                                points_young = true;
                                try_mark(&bytes.segs, &mut bytes.marks, target);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if !points_young && let Some(s) = words.segs.get_mut(idx) {
            s.dirty &= !DIRTY_OLD;
        }
    }
}

/// Like [`drain`], but stops once `budget` units of work (an object and
/// its value slots) are done. Returns the budget left: 0 if it stopped
/// early (the stack may still hold work).
#[allow(
    clippy::inline_always,
    reason = "wasm32 keeps the incremental mark loop as calls otherwise, 2x slower [M]"
)]
#[inline(always)]
fn drain_some(
    words: &mut Words,
    bytes: &mut Bytes,
    stack: &mut Vec<u32>,
    partial: &mut Vec<(u32, u32)>,
    partial_limit: u64,
    mut budget: u64,
    chunk: usize,
) -> u64 {
    while budget > 0 {
        let (a, from) = if let Some(p) = partial.pop() {
            p
        } else if let Some(a) = stack.pop() {
            (a, 0)
        } else {
            return budget;
        };
        budget = budget.saturating_sub(
            1 + scan(
                words,
                bytes,
                stack,
                partial,
                partial_limit,
                a,
                from as usize,
                chunk,
            ),
        );
    }
    0
}

/// Value slots one incremental scan covers: a longer object (a list's
/// item array) is scanned in chunks, the rest kept in `partial` (64 under
/// incremental stress).
const CHUNK: usize = 1 << 15;

/// Marks the value slots of object `a` from slot `from`, at most
/// [`CHUNK`] of them, leaving the rest in `partial` (within `partial_limit`);
/// the number scanned.
#[allow(
    clippy::inline_always,
    clippy::too_many_arguments,
    reason = "wasm32 keeps the incremental mark loop as calls otherwise, 2x slower [M]"
)]
#[inline(always)]
fn scan(
    words: &mut Words,
    bytes: &mut Bytes,
    stack: &mut Vec<u32>,
    partial: &mut Vec<(u32, u32)>,
    partial_limit: u64,
    a: u32,
    from: usize,
    chunk: usize,
) -> u64 {
    let (seg, off) = split(a);
    let Some(s) = words.segs.get(seg) else {
        return 0;
    };
    let Some(header) = s.data.read(off) else {
        return 0;
    };
    let n = Header::nvals_of(header) as usize;
    if from >= n {
        return 0;
    }
    let mut end = n;
    #[allow(
        clippy::cast_possible_truncation,
        reason = "slot counts are below 2^32"
    )]
    if n - from > chunk
        && (partial.len() as u64) < partial_limit
        && partial.try_reserve_exact(1).is_ok()
    {
        end = from + chunk;
        partial.push((a, end as u32));
    }
    let n = end - from;
    let Some(slots) = s.data.get(off + 1 + from..off + 1 + end) else {
        return 0;
    };
    for &w in slots {
        mark_value(
            &words.segs,
            &mut words.marks,
            &bytes.segs,
            &mut bytes.marks,
            stack,
            w,
        );
    }
    n as u64
}

/// Rescans every marked object of word segment `idx` (written since it was
/// scanned); the work done.
fn rescan(
    words: &mut Words,
    bytes: &mut Bytes,
    stack: &mut Vec<u32>,
    partial: &mut Vec<(u32, u32)>,
    partial_limit: u64,
    idx: usize,
    chunk: usize,
) -> u64 {
    let nwords = words.marks.get(idx).map_or(0, |m| m.len());
    let mut work = 0;
    for w in 0..nwords {
        let (Some(s), Some(&m)) = (
            words.segs.get(idx),
            words.marks.get(idx).and_then(|m| m.get(w)),
        ) else {
            break;
        };
        let mut bits = m & s.starts.get(w).copied().unwrap_or(0);
        while bits != 0 {
            let off = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            #[allow(
                clippy::cast_possible_truncation,
                reason = "segment indices are below 2^15"
            )]
            let a = ((idx as u32) << crate::space::SEG_BITS) | off as u32;
            work += 1 + scan(words, bytes, stack, partial, partial_limit, a, 0, chunk);
        }
    }
    work
}

/// Rescans every marked object of word segment `idx` completely during remark,
/// without chunking or partial cursors. Kept out of line on native so
/// `collect_step`'s `drain_some` loop stays register-resident (`#100`, `#104`).
#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn rescan_all(words: &mut Words, bytes: &mut Bytes, stack: &mut Vec<u32>, idx: usize) {
    let nwords = words.marks.get(idx).map_or(0, |m| m.len());
    for w in 0..nwords {
        let (Some(s), Some(&m)) = (
            words.segs.get(idx),
            words.marks.get(idx).and_then(|m| m.get(w)),
        ) else {
            break;
        };
        let mut bits = m & s.starts.get(w).copied().unwrap_or(0);
        while bits != 0 {
            let off = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let Some(s) = words.segs.get(idx) else {
                break;
            };
            let Some(header) = s.data.read(off) else {
                continue;
            };
            let n = Header::nvals_of(header) as usize;
            let Some(slots) = s.data.get(off + 1..off + 1 + n) else {
                continue;
            };
            for &val in slots {
                mark_value(
                    &words.segs,
                    &mut words.marks,
                    &bytes.segs,
                    &mut bytes.marks,
                    stack,
                    val,
                );
            }
        }
    }
}

/// Clears a segment's [`crate::space::DIRTY_REFS`]; whether it was set.
fn take_refs(dirty: &mut u8) -> bool {
    let was = *dirty & crate::space::DIRTY_REFS != 0;
    *dirty &= !crate::space::DIRTY_REFS;
    was
}

/// The state of an incremental mark (see the module docs). Mark bits and
/// the stack persist between slices; nothing is freed until the remark.
/// A snapshot carries this state so a restored mark continues at the same slice.
#[derive(Default)]
pub(crate) struct Inc {
    /// Whether a mark is in progress, and whether it is held.
    pub(crate) mark: Mark,
    /// The next word segment the current rescan pass looks at.
    pub(crate) cursor: usize,
    /// Rescan passes done.
    pub(crate) passes: u32,
    /// Dirty segments the current pass found, and the last pass.
    pub(crate) found: u32,
    pub(crate) prev: u32,
    /// Work units of this mark before its first rescan, and of its rescans.
    pub(crate) first: u64,
    pub(crate) rescanned: u64,
    /// `allocated_since_gc` when this mark began, and at its last step.
    pub(crate) began: u64,
    pub(crate) paced: u64,
    /// A collection was asked for (`Heap::force_collection`): one is due
    /// until the next mark starts or a full collection runs.
    pub(crate) forced: bool,
    /// Due collections to hold from their start before letting the
    /// mutator run during marks again, and how many the next mark that
    /// does not converge sets.
    pub(crate) backoff: u32,
    pub(crate) penalty: u32,
    /// Work units per slice; 0 disables incremental marking.
    pub(crate) slice: u64,
    /// Live bytes below which a collection runs at once.
    pub(crate) min_live: u64,
    /// Check every remark against a full mark (stress testing).
    pub(crate) verify: bool,
    /// Objects being scanned in chunks, with the next slot of each.
    pub(crate) partial: Vec<(u32, u32)>,
}

/// The state of the incremental mark.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Mark {
    /// No mark is in progress.
    #[default]
    Idle,
    /// A mark is in progress; the guest runs between its steps.
    Running,
    /// The guest waits for this mark to end ([`Heap::holding`]): it had too
    /// little room left to let the guest go on allocating, or marks were
    /// not converging. It goes on a slice per step with no guest code
    /// between steps, so nothing is written meanwhile.
    Held,
}

impl Inc {
    pub(crate) fn fork(&self) -> Inc {
        let Inc {
            mark,
            cursor,
            passes,
            found,
            prev,
            first,
            rescanned,
            began,
            paced,
            forced,
            backoff,
            penalty,
            slice,
            min_live,
            verify,
            partial,
        } = self;
        Inc {
            mark: *mark,
            cursor: *cursor,
            passes: *passes,
            found: *found,
            prev: *prev,
            first: *first,
            rescanned: *rescanned,
            began: *began,
            paced: *paced,
            forced: *forced,
            backoff: *backoff,
            penalty: *penalty,
            slice: *slice,
            min_live: *min_live,
            verify: *verify,
            partial: crate::copy_vec(partial),
        }
    }

    /// Slices of [`SLICE`] work units, for heaps of [`MIN_LIVE`] live or
    /// more.
    pub(crate) fn new() -> Inc {
        Inc {
            slice: SLICE,
            min_live: MIN_LIVE,
            ..Inc::default()
        }
    }
}

/// Work units (an object, or a value slot) per incremental step: 1.5–5 ms
/// native, up to 16 ms on wasm [M].
const SLICE: u64 = 1 << 18;
/// Live bytes from which a due collection is incremental. Below it a
/// collection runs in full and is due once live and allocated bytes reach
/// twice it, so a full collection marks at most about 64 MiB: 30 ms native
/// at worst for a heap growing through it (48 MiB: up to 51 ms) [M]. No
/// bench program gets there.
pub(crate) const MIN_LIVE: u64 = 32 << 20;
/// A mark whose rescans exceed this share of its first mark (percent) is
/// not converging (writes spread over an old heap; allocation, appends and
/// in-order writes rescan at most 2% [M]): it is held from then on, so
/// such a loop costs about what full collections cost instead of 2x, in
/// slices.
const GIVE_UP_PERCENT: u64 = 25;
/// Due collections held from their start after a first mark that did not
/// converge.
const FIRST_BACKOFF: u32 = 4;
/// Most due collections held after consecutive marks that did not converge.
pub(crate) const MAX_BACKOFF: u32 = 16;

/// A rescan pass that found at most this many dirty segments ends the mark:
/// the remark rescans what was dirtied since, in one step.
const REMARK_SEGS: u32 = 8;
/// Passes after which the mark ends whatever the passes found.
const MAX_PASSES: u32 = 8;
/// Pending segments of each space one step sweeps (1 MiB each, about
/// 0.1 ms [M]).
const SWEEP_SLICE: usize = 8;
/// Objects [`Heap::marks_tight`] leaves before the mark stack's capacity
/// when it puts a collection off past half the slack: room for what the
/// guest allocates between two reads of [`Heap::should_collect`].
const MARKS_MARGIN: usize = 1024;

impl Heap {
    /// Is an incremental mark in progress?
    #[must_use]
    pub fn marking(&self) -> bool {
        self.inc.mark != Mark::Idle
    }

    /// Must the guest wait for the mark in progress? Its next step is due
    /// at once, before any guest code runs; a park may come between steps.
    #[must_use]
    pub fn holding(&self) -> bool {
        self.inc.mark == Mark::Held
    }

    /// `slice` work units (an object plus its value slots) per incremental
    /// step, 0 to collect at once; heaps with fewer than `min_live` live
    /// bytes are collected at once (tests and stress testing).
    pub fn set_incremental(&mut self, slice: u64, min_live: u64) {
        self.inc.slice = slice;
        self.inc.min_live = min_live;
    }

    /// [`Heap::set_incremental`] as `other` has it.
    pub fn copy_incremental(&mut self, other: &Heap) {
        self.set_incremental(other.inc.slice, other.inc.min_live);
    }

    /// Does a collection due now run incrementally (or is one in
    /// progress)?
    #[must_use]
    pub fn incremental(&self) -> bool {
        self.inc.mark != Mark::Idle || (self.inc.slice != 0 && self.live_now() >= self.inc.min_live)
    }

    /// Makes a collection due that starts after this call: the next one,
    /// or the one after a mark in progress (whose marks predate the call).
    /// Over 32 MiB live it marks incrementally, a step per safepoint.
    pub fn force_collection(&mut self) {
        self.inc.forced = true;
    }

    /// Drops a mark in progress and makes a fresh collection due: a retry
    /// after `MemoryError` waits for one collection, whose work then
    /// follows the values reachable when it starts, not how far a mark had
    /// got (whose marks predate the garbage, so finishing it first would
    /// mark the heap twice).
    pub fn restart_collection(&mut self) {
        if self.marking() {
            self.abandon_mark();
            self.words.clear_pending_marks();
            self.bytes.clear_pending_marks();
        }
        self.inc.forced = true;
    }

    /// Stress testing: checks every remark against a full mark from the
    /// same roots; a reachable object the incremental mark missed aborts.
    pub fn set_incremental_verify(&mut self, on: bool) {
        self.inc.verify = on;
    }

    /// Every object a full mark from `roots` reaches must be marked.
    fn verify_mark(&mut self, roots: &mut dyn FnMut(&mut Tracer<'_>)) {
        let saved = self.words.marks.clone();
        let saved_bytes = self.bytes.marks.clone();
        for m in self
            .words
            .marks
            .iter_mut()
            .chain(self.bytes.marks.iter_mut())
        {
            m.fill(0);
        }
        self.mark_roots(roots, true);
        let mut stack = core::mem::take(&mut self.mark_stack);
        drain(&mut self.words, &mut self.bytes, &mut stack);
        self.mark_stack = stack;
        for (full, inc) in self
            .words
            .marks
            .iter()
            .zip(&saved)
            .chain(self.bytes.marks.iter().zip(&saved_bytes))
        {
            assert!(
                !full.iter().zip(inc.iter()).any(|(f, i)| f & !i != 0),
                "incremental mark missed a reachable object"
            );
        }
        self.words.marks = saved;
        self.bytes.marks = saved_bytes;
    }

    /// Room to allocate without a collection: uncommitted budget plus
    /// listed free blocks.
    fn mark_room(&self) -> u64 {
        self.available_bytes()
            .saturating_add(self.words.free_bytes())
            .saturating_add(self.bytes.free_bytes())
    }

    /// Drops a mark in progress (a full collection follows).
    fn abandon_mark(&mut self) {
        if self.inc.mark == Mark::Idle {
            return;
        }
        self.inc.mark = Mark::Idle;
        self.mark_stack.clear();
        self.inc.partial = Vec::new();
        for m in self
            .words
            .marks
            .iter_mut()
            .chain(self.bytes.marks.iter_mut())
        {
            m.fill(0);
        }
    }

    /// One step of a collection, at a safepoint where one is due, one is in
    /// progress or the last one's sweep has segments left. The first step
    /// marks the roots; later ones mark up to a slice of work, then rescan
    /// segments dirtied since, with the roots, until a pass finds few; the
    /// last one remarks the roots and the dirty segments and sweeps. A
    /// small heap is collected in full in this step. A mark with little
    /// room left, one after marks that did not converge, and one that does
    /// not converge are held ([`Heap::holding`]). Returns the statistics
    /// once a collection completed.
    #[allow(
        clippy::too_many_lines,
        reason = "one state machine; its phases share the stack and budget"
    )]
    pub fn collect_step(
        &mut self,
        roots: &mut dyn FnMut(&mut Tracer<'_>),
        weak: &mut dyn FnMut(&mut Tracer<'_>),
    ) -> Option<GcStats> {
        let limit = self.config.memory_limit;
        if self.inc.mark == Mark::Idle {
            // Called for a lazy sweep with no collection due: sweep a slice.
            if self.sweeping() && !self.should_collect() && !self.inc.verify {
                self.sweep_step(SWEEP_SLICE);
                return None;
            }
            if self.can_minor_gc()
                && (self.should_collect()
                    || self.inc.slice == 0
                    || self.live_now() < self.inc.min_live)
            {
                return Some(self.collect_minor(roots, weak));
            }
            if self.inc.slice == 0 || self.live_now() < self.inc.min_live {
                return Some(self.collect_weak(roots, weak));
            }
            // Nothing pending may be swept while marks are being set: the
            // last collection's sweep goes on first, a slice at a time.
            if self.sweeping() {
                self.sweep_step(SWEEP_SLICE);
                return None;
            }
            if !self.should_collect() && !self.inc.verify {
                return None;
            }
            // Starting an incremental major mark: unseal all segments cleanly
            // so marking and sweeping cover the whole heap.
            self.unseal_all();
            // Nothing is freed until the remark: with little room left to
            // allocate meanwhile, and after marks that did not converge
            // (the guest's writes outpaced them), the guest waits for this
            // mark, which goes on a slice per step.
            let held = self.mark_room() < limit / 64
                || (!self.inc.verify && self.mark_room() < self.stats.allocated_since_gc / 2)
                || (!self.inc.verify && self.marks_short())
                || (self.inc.backoff > 0 && !self.inc.verify);
            self.inc.backoff = self.inc.backoff.saturating_sub(1);
            for s in &mut self.words.segs {
                s.dirty &= !crate::space::DIRTY_REFS;
            }
            self.inc.mark = if held { Mark::Held } else { Mark::Running };
            self.inc.cursor = 1;
            self.inc.passes = 0;
            self.inc.found = 0;
            self.inc.prev = u32::MAX;
            self.inc.first = 0;
            self.inc.rescanned = 0;
            self.inc.began = self.stats.allocated_since_gc;
            self.inc.paced = self.inc.began;
            self.inc.forced = false;
            self.mark_roots(roots, true);
            return None;
        }
        // Pacing: the mark holds its garbage until the remark, and natives
        // cannot collect, so once the room left is no more than what was
        // allocated since the mark began, it finishes in this step.
        // Otherwise a step marks a slice plus a unit per word allocated
        // since the last one, so the mark keeps up with natives that
        // allocate a lot in one step, but at most two slices more: the
        // rest is owed to the next steps. A big table allocated in one
        // step (a set's 32 MiB of hashes, nearly free unfilled) had the
        // next step mark 4M units more, all of a 64 MiB heap: 30-35 ms
        // [M]. If the room runs out first, the mark is held.
        let now = self.stats.allocated_since_gc;
        let during = now - self.inc.began;
        if self.mark_room() < limit / 128
            || (!self.inc.verify && (self.mark_room() <= during || self.marks_short()))
        {
            self.inc.mark = Mark::Held;
        }
        let mut budget = if self.inc.mark == Mark::Held || self.inc.verify {
            self.inc.paced = now;
            self.inc.slice
        } else {
            let owed = ((now - self.inc.paced) / 8).min(2 * self.inc.slice);
            self.inc.paced += owed * 8;
            self.inc.slice + owed
        };
        // A held mark never gives up: nothing writes while it goes on, and
        // a full collection would mark everything again, in one step.
        let held = self.inc.mark == Mark::Held;
        let chunk = if self.inc.verify { 64 } else { CHUNK };
        let partial_limit = self.inc.partial.capacity() as u64 + self.available_bytes() / 8;
        let mut partial = core::mem::take(&mut self.inc.partial);
        let mut stack = core::mem::take(&mut self.mark_stack);
        let done = loop {
            let before = budget;
            budget = drain_some(
                &mut self.words,
                &mut self.bytes,
                &mut stack,
                &mut partial,
                partial_limit,
                budget,
                chunk,
            );
            if self.inc.passes == 0 && self.inc.found == 0 {
                self.inc.first = self.inc.first.saturating_add(before - budget);
            } else {
                self.inc.rescanned = self.inc.rescanned.saturating_add(before - budget);
            }
            if budget == 0 {
                break Some(false);
            }
            let idx = self.inc.cursor;
            if let Some(s) = self.words.segs.get_mut(idx) {
                self.inc.cursor += 1;
                if take_refs(&mut s.dirty) {
                    self.inc.found = self.inc.found.saturating_add(1);
                    let work = rescan(
                        &mut self.words,
                        &mut self.bytes,
                        &mut stack,
                        &mut partial,
                        partial_limit,
                        idx,
                        chunk,
                    );
                    budget = budget.saturating_sub(work);
                    self.inc.rescanned = self.inc.rescanned.saturating_add(work);
                    if self.inc.rescanned.saturating_mul(100)
                        > self.inc.first.saturating_mul(GIVE_UP_PERCENT)
                        && !self.inc.verify
                        && !held
                    {
                        break None;
                    }
                }
                continue;
            }
            // A pass that did not halve the dirty segments will not
            // converge (writes spread over the heap). Stress testing checks
            // every mark it can, so it gives up on none.
            if self.inc.passes > 0
                && self.inc.found > self.inc.prev / 2
                && !self.inc.verify
                && !held
            {
                break None;
            }
            // A held mark ends after a pass that found nothing dirty, so its
            // remark only marks the roots again.
            let ends = if held {
                self.inc.found == 0
            } else {
                self.inc.found <= REMARK_SEGS || self.inc.passes >= MAX_PASSES
            };
            if ends {
                break Some(true);
            }
            self.inc.passes = self.inc.passes.saturating_add(1);
            self.inc.prev = self.inc.found;
            self.inc.found = 0;
            self.inc.cursor = 1;
            self.mark_stack = stack;
            self.mark_roots(roots, false);
            stack = core::mem::take(&mut self.mark_stack);
        };
        self.mark_stack = stack;
        // The image records the entries, not spare capacity. Return that
        // space before the guest can allocate or the session can park.
        partial.shrink_to_fit();
        self.inc.partial = partial;
        let Some(done) = done else {
            // Not converging: the guest waits for this mark from now on,
            // and for the next few from their start, doubling while marks
            // keep failing.
            self.inc.backoff = self.inc.penalty.max(FIRST_BACKOFF);
            self.inc.penalty = (self.inc.backoff * 2).min(MAX_BACKOFF);
            self.inc.mark = Mark::Held;
            return None;
        };
        if !done {
            return None;
        }
        self.inc.penalty = 0;
        // Remark: the roots, the segments dirtied since their last rescan,
        // and everything they reach, in this step.
        self.mark_roots(roots, true);
        let mut stack = core::mem::take(&mut self.mark_stack);
        // The remark drains all work in this step; no cursors are needed.
        #[cfg(target_arch = "wasm32")]
        let mut partial = Vec::new();
        for idx in 1..self.words.segs.len() {
            if self
                .words
                .segs
                .get_mut(idx)
                .is_some_and(|s| take_refs(&mut s.dirty))
            {
                #[cfg(not(target_arch = "wasm32"))]
                rescan_all(&mut self.words, &mut self.bytes, &mut stack, idx);
                #[cfg(target_arch = "wasm32")]
                rescan(
                    &mut self.words,
                    &mut self.bytes,
                    &mut stack,
                    &mut partial,
                    0,
                    idx,
                    usize::MAX,
                );
            }
        }
        drain(&mut self.words, &mut self.bytes, &mut stack);
        self.mark_stack = stack;
        self.inc.mark = Mark::Idle;
        if self.inc.verify {
            self.verify_mark(roots);
        }
        Some(self.finish_collection(weak, false))
    }

    /// Collects garbage. `roots` reports every root through the `Tracer`; the
    /// intern table itself is retained, but its strings need ordinary roots.
    /// Returns the updated statistics.
    pub fn collect(&mut self, roots: &mut dyn FnMut(&mut Tracer<'_>)) -> GcStats {
        self.collect_weak(roots, &mut |_| {})
    }

    /// [`Heap::collect`], and once everything reachable from `roots` is
    /// marked, `weak` runs: for tables whose entries must not keep their
    /// objects alive. It asks [`Tracer::marked`] which survive, must drop
    /// the dead ones, and may mark more values.
    pub fn collect_weak(
        &mut self,
        roots: &mut dyn FnMut(&mut Tracer<'_>),
        weak: &mut dyn FnMut(&mut Tracer<'_>),
    ) -> GcStats {
        if self.collection == Collection::Minor {
            self.collection = Collection::Full;
            if self.can_minor_gc() {
                return self.collect_minor(roots, weak);
            }
        }
        self.collect_full(roots, weak)
    }

    /// Select a young-only synchronous collection if the minor threshold
    /// was reached. The engine supplies its usual roots via `collect_weak`.
    #[must_use]
    pub fn request_minor_if_due(&mut self) -> bool {
        if self.collection != Collection::Full || !self.should_collect_minor() {
            return false;
        }
        self.collection = Collection::Minor;
        true
    }

    /// Marks the next full collection to sweep non-lazily and seal qualifying
    /// setup segments (`Session::setup_done`).
    pub fn request_seal(&mut self) {
        self.collection = Collection::Seal;
    }

    /// Whether any word or byte segment is currently sealed.
    #[must_use]
    pub fn has_sealed(&self) -> bool {
        self.words.has_sealed() || self.bytes.has_sealed()
    }

    /// Count of sealed `(word, byte)` segments (testing/inspection).
    #[must_use]
    pub fn sealed_segment_count(&self) -> (usize, usize) {
        (self.words.sealed_count(), self.bytes.sealed_count())
    }

    /// Consecutive minor collections since the last major collection.
    #[must_use]
    pub fn minor_runs(&self) -> u32 {
        self.minor_runs
    }

    fn unseal_all(&mut self) {
        self.words.clear_sealed();
        self.bytes.clear_sealed();
    }

    /// Whether a due collection can run as a synchronous minor GC without
    /// violating the step bound, starving memory, or bypassing a forced major GC.
    #[inline(never)]
    fn can_minor_gc(&self) -> bool {
        if !self.has_sealed()
            || self.sweeping()
            || self.inc.forced
            || self.inc.verify
            || self.minor_runs >= MAX_MINOR_RUNS
            || self.at_wall()
            || self.marks_tight()
            || self.available_bytes() < 2 * SEG_COST
            || self.mark_room() < self.config.memory_limit / 16
        {
            return false;
        }
        let (w_unsealed, w_sealed, dirty_sealed) = self.words.seg_bytes();
        let (b_unsealed, b_sealed, _) = self.bytes.seg_bytes();
        let sealed_bytes = w_sealed + b_sealed;
        let live = self.live_now();
        // Only run minor GC when sealed segments hold a meaningful share of
        // the live heap, and when a large young word allocation (>= 8 MiB)
        // hasn't dwarfed the sealed word generation (where minor-mark barrier
        // and rescan overhead outweigh what is skipped).
        if sealed_bytes < SEAL_MIN_LIVE
            || sealed_bytes.saturating_mul(3) < live
            || (w_unsealed >= 8 * SEAL_MIN_LIVE && w_sealed.saturating_mul(3) < w_unsealed)
        {
            return false;
        }
        if self.inc.slice != 0 {
            let minor_work = dirty_sealed + w_unsealed + b_unsealed;
            let cap = if live >= self.inc.min_live {
                self.inc.min_live / 2
            } else {
                self.inc.min_live
            };
            if minor_work >= cap {
                return false;
            }
        }
        true
    }

    #[inline(never)]
    fn collect_minor(
        &mut self,
        roots: &mut dyn FnMut(&mut Tracer<'_>),
        weak: &mut dyn FnMut(&mut Tracer<'_>),
    ) -> GcStats {
        self.words.sync_sealed_flags();
        self.bytes.sync_sealed_flags();
        self.mark_roots_as(roots, true, true);
        let mut stack = core::mem::take(&mut self.mark_stack);
        rescan_sealed(
            &mut self.words,
            &mut self.bytes,
            self.intern_table,
            &mut stack,
        );
        // Measure how much of the existing sealed old generation stayed dirty
        // *after* `rescan_sealed` cleared clean segments, before minor sweep
        // can promote new segments (which start dirty until their first scan).
        let sealed_before = self.words.sealed_count() + self.bytes.sealed_count();
        let (_, w_sealed, dirty_bytes) = self.words.seg_bytes();
        let (_, b_sealed, _) = self.bytes.seg_bytes();
        let sealed_bytes = w_sealed + b_sealed;
        let mostly_dirty =
            sealed_bytes.saturating_sub(dirty_bytes).saturating_mul(4) < sealed_bytes;
        drain_minor(&mut self.words, &mut self.bytes, &mut stack);
        self.mark_stack = stack;
        let stats = self.finish_collection(weak, true);
        let sealed_after = self.words.sealed_count() + self.bytes.sealed_count();
        // If most sealed segments stayed dirty and nothing new was promoted
        // (which might make them clean on the next scan), trigger major GC next.
        self.minor_runs = if mostly_dirty && sealed_after == sealed_before {
            MAX_MINOR_RUNS
        } else {
            self.minor_runs.saturating_add(1)
        };
        stats
    }

    fn collect_full(
        &mut self,
        roots: &mut dyn FnMut(&mut Tracer<'_>),
        weak: &mut dyn FnMut(&mut Tracer<'_>),
    ) -> GcStats {
        self.abandon_mark();
        self.unseal_all();
        self.inc.forced = false;
        self.minor_runs = 0;
        self.words.clear_pending_marks();
        self.bytes.clear_pending_marks();
        self.mark_roots(roots, true);
        let mut stack = core::mem::take(&mut self.mark_stack);
        drain(&mut self.words, &mut self.bytes, &mut stack);
        self.mark_stack = stack;
        self.finish_collection(weak, false)
    }

    /// Marks the roots (and the intern table itself, if `table`) and pushes
    /// what they newly mark.
    fn mark_roots(&mut self, roots: &mut dyn FnMut(&mut Tracer<'_>), table: bool) {
        self.mark_roots_as(roots, table, false);
    }

    fn mark_roots_as(&mut self, roots: &mut dyn FnMut(&mut Tracer<'_>), table: bool, minor: bool) {
        let mut stack = core::mem::take(&mut self.mark_stack);
        {
            let mut t = Tracer {
                words: &mut self.words,
                bytes: &mut self.bytes,
                stack: &mut stack,
                minor,
            };
            if table && let Some(table) = self.intern_table {
                t.object_prefix(table, 0);
            }
            roots(&mut t);
        }
        self.mark_stack = stack;
    }

    /// The end of every collection (major or minor), once everything strongly
    /// reachable is marked: the weak pass, then the sweep.
    fn finish_collection(&mut self, weak: &mut dyn FnMut(&mut Tracer<'_>), minor: bool) -> GcStats {
        // Sweep may reuse the address of a string with a position.
        self.str_pos.clear();
        let mut stack = core::mem::take(&mut self.mark_stack);
        {
            let mut t = Tracer {
                words: &mut self.words,
                bytes: &mut self.bytes,
                stack: &mut stack,
                minor,
            };
            weak(&mut t);
        }
        if minor {
            drain_minor(&mut self.words, &mut self.bytes, &mut stack);
        } else {
            drain(&mut self.words, &mut self.bytes, &mut stack);
        }
        // Remove weak entries before their addresses can be reused by sweep.
        let _ = self.prune_intern(minor);
        let mut objects = self.words.sealed_objects;
        for (idx, m) in self.words.marks.iter().enumerate() {
            if !self.words.is_sealed(idx)
                && let Some(s) = self.words.segs.get(idx)
                && s.present
            {
                let top_words = s.top.div_ceil(64);
                objects += crate::space::bitmap_popcount(m.get(..top_words).unwrap_or(m));
            }
        }
        self.objects = objects;
        stack.clear();
        let keep = self
            .objects
            .max(1024)
            .checked_next_power_of_two()
            .unwrap_or(stack.capacity());
        if stack.capacity() > keep {
            stack.shrink_to(keep);
        }
        self.mark_stack = stack;

        let (lazy, seal) = if minor {
            let promote = if self.available_bytes() >= 4 * SEG_COST {
                Seal::Auto
            } else {
                Seal::None
            };
            (false, promote)
        } else {
            let setup_seal = core::mem::take(&mut self.collection) == Collection::Seal;
            self.minor_runs = 0;
            // Sweep lazily only where marks are incremental: a sweep must not
            // fill one step there, and smaller heaps sweep as before.
            let lazy = !setup_seal && self.inc.slice != 0 && self.live_now() >= self.inc.min_live;
            let seal = if lazy || self.inc.verify {
                Seal::None
            } else if setup_seal && self.committed_bytes() >= SEAL_MIN_LIVE {
                let avail = self.available_bytes();
                Seal::Setup {
                    retire_bump: avail >= 2 * SEG_COST,
                    all: avail >= 4 * SEG_COST,
                }
            } else if self.committed_bytes() >= 2 * SEAL_MIN_LIVE
                && self.available_bytes() >= 4 * SEG_COST
            {
                Seal::Auto
            } else {
                Seal::None
            };
            (lazy, seal)
        };
        let w = self.words.sweep(lazy, minor, seal);
        let b = self.bytes.sweep(lazy, minor, seal);
        self.words.lazily_freed = 0;
        self.bytes.lazily_freed = 0;
        let freed = (w.freed_units + b.freed_units) * 8;
        let live_bytes = (w.live_units + b.live_units) * 8;
        if !minor && live_bytes < SEAL_MIN_LIVE && self.has_sealed() {
            self.unseal_all();
        } else if self.has_sealed()
            && self.words.seg_bytes().0 == 0
            && self.bytes.seg_bytes().0 == 0
        {
            for s in &mut self.words.segs {
                s.dirty &= !DIRTY_OLD;
            }
        }
        debug_assert!(!minor || self.objects == self.words.object_count());
        self.stats.collections = self.stats.collections.saturating_add(1);
        self.objects_at_gc = self.objects;
        self.stats.live_bytes = live_bytes;
        self.stats.freed_bytes = freed;
        self.stats.total_freed_bytes = self.stats.total_freed_bytes.saturating_add(freed);
        self.stats.allocated_since_gc = 0;
        self.kept_since_gc = 0;
        self.stats()
    }

    /// Is either kind of collection due at the next safepoint?
    #[must_use]
    pub fn should_collect(&self) -> bool {
        self.should_collect_major() || self.should_collect_minor()
    }

    fn should_collect_minor(&self) -> bool {
        // When a large setup heap (>= `min_live / 2`) is sealed and eligible
        // for minor GC, collect young garbage every `min_live / 4` (8 MiB) so
        // minor GC stays fast without firing premature major collections when
        // `can_minor_gc()` is false.
        self.has_sealed()
            && self.inc.slice != 0
            && self.live_now() >= self.inc.min_live / 2
            && self.stats.allocated_since_gc >= self.inc.min_live / 4
            && self.can_minor_gc()
    }

    /// Is a collection due independently of the young generation? True once the bytes
    /// allocated since the last collection exceed `gc_ratio_percent` of the
    /// live bytes after it (floored at `gc_min_bytes`), or under memory
    /// pressure: at least 1/64 of the limit allocated since the last
    /// collection, and less than 1/8 of the limit left uncommitted with at
    /// least half as much allocated since then, or a space with less than
    /// 1/8 of the limit free that could not commit its next segment (up to
    /// 1 MiB, more than 1/8 of a limit below 8 MiB). The half keeps a nearly
    /// full heap, whose garbage is reused from the free lists, from being
    /// collected every 1/64 of the limit, each time for a full mark of the
    /// live heap, while half of the uncommitted budget stays for natives,
    /// which cannot collect.
    #[must_use]
    pub fn should_collect_major(&self) -> bool {
        if self.inc.forced || self.marks_tight() {
            return true;
        }
        let since = u128::from(self.stats.allocated_since_gc);
        let base = u128::from(self.live_now().max(self.config.gc_min_bytes));
        if since * 100 > base * u128::from(self.config.gc_ratio_percent) {
            return true;
        }
        let limit = self.config.memory_limit;
        if self.stats.allocated_since_gc < limit / 64 {
            return false;
        }
        // Under `min_live` a collection runs in full: one is due before the
        // heap could reach twice that, not three times (`gc_ratio_percent`).
        let live = self.live_now();
        if self.inc.slice != 0
            && live < self.inc.min_live
            && live.saturating_add(self.stats.allocated_since_gc)
                >= self.inc.min_live.saturating_mul(2)
        {
            return true;
        }
        // Over it a collection marks incrementally and holds its garbage
        // until the remark, so one is due while the room left is still at
        // least the bytes allocated since the last one.
        if self.inc.slice != 0
            && live >= self.inc.min_live
            && self.mark_room() <= self.stats.allocated_since_gc
        {
            return true;
        }
        let available = self.available_bytes();
        (available < limit / 8 && self.stats.allocated_since_gc >= available / 2)
            || self.no_fresh_room()
    }

    /// Whether the heap is at a wall only a collection can lift: an object
    /// of one of its spaces needs a fresh segment that the memory left
    /// cannot hold, or the mark stack, near its capacity, cannot double.
    /// [`Heap::should_collect`] does not see this once little was allocated
    /// since the last collection, though a dropped reference may have made
    /// most of the heap garbage since (`del xs` after a fill).
    #[must_use]
    pub fn at_wall(&self) -> bool {
        self.marks_short() || self.no_fresh_room()
    }

    /// A space whose free lists hold under 1/8 of the limit cannot commit
    /// a fresh segment.
    fn no_fresh_room(&self) -> bool {
        let (available, eighth) = (self.available_bytes(), self.config.memory_limit / 8);
        (available < self.words.fresh_cost(1) && self.words.free_bytes() < eighth)
            || (available < self.bytes.fresh_cost(1) && self.bytes.free_bytes() < eighth)
    }

    /// The object count nears the mark stack's capacity, whose doubling
    /// (4 bytes a slot, 16 MiB at 2^22 objects) would not fit: every
    /// object allocation would fail there, an `except MemoryError`
    /// handler's too, though the count may be mostly garbage, which
    /// dropping makes without allocating. Due ([`Heap::marks_short`]) once
    /// the count has come half way from the last collection's to the
    /// capacity, or later, up to a 64th of that count but no closer to the
    /// capacity than [`MARKS_MARGIN`]: each of these collections marks the
    /// whole live heap uncharged, so a live count that stays near the
    /// capacity while its garbage is freed would otherwise collect every
    /// half of the slack.
    fn marks_tight(&self) -> bool {
        let cap = self.mark_stack.capacity();
        let at = self.objects_at_gc.min(cap);
        let slack = cap - at;
        let need = slack
            .div_ceil(2)
            .max((at / 64).min(slack.saturating_sub(MARKS_MARGIN)));
        self.objects > at && self.objects - at >= need && self.marks_short()
    }

    /// The object count is in the top quarter of the mark stack's
    /// capacity and its doubling would not fit: a mark then holds the
    /// guest until it ends (as with little room left), so the count stops
    /// short of the capacity while the garbage is found.
    fn marks_short(&self) -> bool {
        let cap = self.mark_stack.capacity();
        self.objects >= cap - cap / 4 && cap as u64 * 4 > self.available_bytes()
    }

    /// Counts object `r`, which the caller has just unlinked, as allocated
    /// since the last collection. A list buffer replaced at the end of a
    /// rebuild in steps was still in use if a collection ran during the
    /// rebuild, so without this the garbage it leaves would not show in
    /// [`GcStats::allocated_since_gc`].
    pub fn count_dropped(&mut self, r: Ref) {
        if let Ok(h) = self.header(r) {
            self.stats.allocated_since_gc += (u64::from(h.len()) + 1) * 8;
        }
    }

    /// After a collection the embedder forced (a snapshot's): `bytes`
    /// ([`Heap::allocated_since_own_gc`] before it) still count for the
    /// engine's rules that ask what was allocated since its own last
    /// collection, so they do not depend on whether, or where, the
    /// embedder took one. The trigger (`allocated_since_gc`,
    /// [`Heap::should_collect`]) does not see them: that collection freed
    /// what they left (keeping them there made every safepoint after a
    /// restore collect, and a yielding collection park again at once).
    pub fn keep_allocated_since_gc(&mut self, bytes: u64) {
        self.kept_since_gc = bytes;
    }

    /// Bytes allocated since the engine's own last collection, counting
    /// those before a snapshot's ([`Heap::keep_allocated_since_gc`]).
    #[must_use]
    pub fn allocated_since_own_gc(&self) -> u64 {
        self.stats
            .allocated_since_gc
            .saturating_add(self.kept_since_gc)
    }

    /// Current statistics.
    #[must_use]
    pub fn stats(&self) -> GcStats {
        GcStats {
            committed_bytes: self.committed_bytes(),
            live_bytes: self.live_now(),
            ..self.stats
        }
    }

    /// Live bytes after the last collection, less what lazy sweeps have
    /// since found dead in segments it counted live.
    pub(crate) fn live_now(&self) -> u64 {
        let freed = self.words.lazily_freed + self.bytes.lazily_freed;
        self.stats.live_bytes.saturating_sub(freed * 8)
    }
}

impl Header {
    /// Value-slot count of a raw header word.
    #[inline]
    pub(crate) fn nvals_of(h: u64) -> u32 {
        Header::from_word(h).nvals()
    }
}
