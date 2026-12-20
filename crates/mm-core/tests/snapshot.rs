//! Heap snapshots: a restored heap is the heap the collection left, down to
//! where the next allocations land; malformed input is an error, never a
//! panic.

#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    reason = "tests"
)]

use mm_core::{
    ByteRef, Error, Heap, HeapConfig, INTERN_WALK_CAP, Reader, Ref, Value, flags, hash_bytes,
    hash_tag, types, xxh64,
};

const T: u16 = types::FIRST_ENGINE;

/// The intern table's entry for `str` `r` of hash `hash`: a `str` value
/// with the hash's top byte as its kind byte.
fn entry(r: ByteRef, hash: u64) -> Value {
    let bits = Value::from_str_ref(r).to_bits() & !(0xFF << 32);
    Value::from_bits(bits | u64::from(hash_tag(hash)) << 32).unwrap()
}

/// A heap with live and dead objects, strings, byte blocks and a large
/// object, collected with `keep` as roots.
fn sample() -> (Heap, Vec<Value>) {
    let mut heap = Heap::new(HeapConfig {
        memory_limit: 64 << 20,
        ..HeapConfig::default()
    });
    let mut keep = Vec::new();
    for i in 0..20_000u32 {
        let r = heap.alloc(T, 0, 2, 1).unwrap();
        heap.set(r, 0, Value::int(i64::from(i)).unwrap()).unwrap();
        if i % 3 == 0 {
            let s = heap.new_str(&format!("str-{i}-é")).unwrap();
            heap.set(r, 1, Value::from_str_ref(s)).unwrap();
        }
        if i % 7 != 0 {
            keep.push(Value::from_ref(r, 0));
        }
        if i % 1000 == 0 {
            let name = heap.intern(&format!("name{i}")).unwrap();
            keep.push(Value::from_str_ref(name));
        }
    }
    let big = heap.alloc(T + 1, 0, 40_000, 0).unwrap();
    keep.push(Value::from_ref(big, 0));
    let blob = heap.alloc_bytes(&vec![7u8; 300_000]).unwrap();
    let holder = heap.alloc(T, 0, 1, 0).unwrap();
    heap.set(holder, 0, Value::from_byte_ref(blob)).unwrap();
    keep.push(Value::from_ref(holder, 0));
    let roots = keep.clone();
    heap.collect(&mut |t| t.values(&roots));
    (heap, keep)
}

fn image(heap: &Heap) -> Vec<u8> {
    let mut out = Vec::new();
    heap.write_snapshot(&mut out);
    out
}

#[test]
fn partial_mark_fits_the_live_budget_on_restore() {
    let mut heap = Heap::new(HeapConfig::default());
    let wide = Value::from_ref(heap.alloc(T, 0, 40_000, 0).unwrap(), 0);
    heap.set_incremental(1, 0);
    heap.force_collection();
    let mut roots = |t: &mut mm_core::Tracer<'_>| t.value(wide);
    assert!(heap.collect_step(&mut roots, &mut |_| {}).is_none());
    // The first scan needs exactly one (address, next slot) cursor.
    let limit = heap.total_charged_bytes() + 8;
    heap.set_memory_limit(limit);
    assert!(heap.collect_step(&mut roots, &mut |_| {}).is_none());
    assert_eq!(heap.available_bytes(), 0);
    assert_eq!(heap.total_charged_bytes(), limit);
    let mut restored = Heap::read_snapshot(&mut Reader::new(&image(&heap)), limit).unwrap();
    assert_eq!(restored.total_charged_bytes(), limit);
    restored.copy_incremental(&heap);
    for h in [&mut heap, &mut restored] {
        assert!(h.collect_step(&mut roots, &mut |_| {}).is_none());
        assert_eq!(h.available_bytes(), 8);
    }
    assert_eq!(image(&heap), image(&restored));
}

/// A block may still have a header after its last root goes away. Both
/// spaces must distinguish these blocks from the survivors before sweeping.
#[test]
fn live_references_across_a_lazy_sweep() {
    let mut heap = Heap::new(HeapConfig {
        memory_limit: 96 << 20,
        ..HeapConfig::default()
    });
    heap.set_incremental(1024, 0);
    let mut keep = Vec::new();
    let mut dropped = Vec::new();
    for i in 0..5000 {
        let words = Value::from_ref(heap.alloc(T, 0, 0, 512).unwrap(), 0);
        let bytes = Value::from_byte_ref(heap.alloc_bytes_zeroed(4096).unwrap());
        (if i % 2 == 0 { &mut keep } else { &mut dropped }).extend([words, bytes]);
    }
    heap.collect(&mut |t| t.values(&keep));
    assert!(heap.sweeping());
    let copy = Heap::read_snapshot(&mut Reader::new(&image(&heap)), u64::MAX).unwrap();
    for h in [&heap, &copy] {
        assert!(keep.iter().all(|&v| h.snapshot_ref_live(v)));
        assert!(dropped.iter().all(|&v| !h.snapshot_ref_live(v)));
    }
}

#[test]
fn restore_is_the_collected_heap() {
    let (mut heap, keep) = sample();
    // No spare commitment: restoring must preserve the ability to allocate
    // into existing free blocks without unexpectedly growing collector scratch.
    heap.set_memory_limit(heap.memory_limit() - heap.available_bytes());
    let bytes = image(&heap);
    let mut copy = Heap::read_snapshot(&mut Reader::new(&bytes), u64::MAX).unwrap();
    assert_eq!(image(&copy), bytes);
    assert_eq!(copy.committed_bytes(), heap.committed_bytes());
    assert_eq!(copy.stats(), heap.stats());
    for &v in &keep {
        if let Some(b) = v.as_str_ref() {
            assert_eq!(copy.str_data(b), heap.str_data(b));
            assert_eq!(copy.str_flags(b), heap.str_flags(b));
            assert_eq!(copy.str_hash(b), heap.str_hash(b));
            continue;
        }
        let r = v.as_obj().unwrap();
        assert_eq!(copy.header(r), heap.header(r));
        assert_eq!(copy.slot_words(r), heap.slot_words(r));
    }
    assert_eq!(
        copy.find_interned("name5000"),
        heap.find_interned("name5000")
    );
    // Allocation continues identically: the free lists were rebuilt in order.
    for n in [1u32, 2, 5, 9, 70, 300, 3, 1] {
        for _ in 0..50 {
            let a = heap.alloc(T, 0, n, 0).unwrap();
            let b = copy.alloc(T, 0, n, 0).unwrap();
            assert_eq!(a, b);
        }
    }
    assert_eq!(heap.new_str("xyz"), copy.new_str("xyz"));
    // Far past the restored `top` (storage the restore did not initialize):
    // every slot written there reads back, and both heaps image alike.
    heap.set_memory_limit(64 << 20);
    copy.set_memory_limit(64 << 20);
    let mut more = Vec::new();
    for i in 0..30_000u32 {
        let a = heap.alloc(T, 0, 3, 0).unwrap();
        let b = copy.alloc(T, 0, 3, 0).unwrap();
        assert_eq!(a, b);
        for k in 0..3 {
            let v = Value::int(i64::from(i * 3 + k)).unwrap();
            heap.set(a, k, v).unwrap();
            copy.set(b, k, v).unwrap();
        }
        more.push(Value::from_ref(a, 0));
    }
    assert_eq!(
        copy.get(more[29_999].as_obj().unwrap(), 2),
        Ok(Value::int(89_999).unwrap())
    );
    let roots: Vec<Value> = keep.iter().chain(&more).copied().collect();
    heap.collect(&mut |t| t.values(&roots));
    copy.collect(&mut |t| t.values(&roots));
    assert_eq!(image(&copy), image(&heap));
}

/// A free block contributes only its header and, if listed, a link.
/// What dead objects held never reaches the image; the restored heap
/// writes the same image and places the next objects alike.
#[test]
fn a_free_blocks_body_is_not_in_the_image() {
    // Live objects between dead ones of 51 units, the dead ones filled
    // with `fill`.
    let build = |fill: i64| {
        let mut heap = Heap::new(HeapConfig {
            memory_limit: 64 << 20,
            ..HeapConfig::default()
        });
        let mut keep = Vec::new();
        for i in 0..2_000 {
            let live = heap.alloc(T, 0, 2, 0).unwrap();
            heap.set(live, 0, Value::int(i).unwrap()).unwrap();
            keep.push(Value::from_ref(live, 0));
            let dead = heap.alloc(T, 0, 50, 0).unwrap();
            for slot in 0..50 {
                heap.set(dead, slot, Value::int(fill).unwrap()).unwrap();
            }
        }
        let before = image(&heap).len();
        let roots = keep.clone();
        heap.collect(&mut |t| t.values(&roots));
        (heap, keep, before)
    };
    let (mut heap, keep, before) = build(1);
    let bytes = image(&heap);
    // Each dead block now takes one header and at most a four-byte list link.
    let dead = 2_000 * 51 * 8;
    assert!(
        bytes.len() + dead - 2_000 * 12 - 4096 < before && bytes.len() < before - dead / 2,
        "{} after, {before} before",
        bytes.len()
    );
    assert_eq!(image(&build(2).0), bytes, "what the dead objects held");

    let mut copy = Heap::read_snapshot(&mut Reader::new(&bytes), u64::MAX).unwrap();
    assert_eq!(image(&copy), bytes);
    // Blocks of other sizes split the free blocks: both heaps go on alike.
    for h in [&mut heap, &mut copy] {
        for n in [3, 20, 47, 50, 7] {
            for _ in 0..300 {
                h.alloc(T, 0, n, 0).unwrap();
            }
        }
    }
    assert_eq!(image(&copy), image(&heap));
    let roots = keep.clone();
    heap.collect(&mut |t| t.values(&roots));
    copy.collect(&mut |t| t.values(&roots));
    assert_eq!(image(&copy), image(&heap));
}

#[test]
fn empty_heap_round_trips() {
    let heap = Heap::default();
    let bytes = image(&heap);
    let copy = Heap::read_snapshot(&mut Reader::new(&bytes), u64::MAX).unwrap();
    assert_eq!(image(&copy), bytes);
    // The restoring host's lower limit also applies to subsequent allocation.
    for limit in [0, 2 << 20] {
        let mut small = Heap::read_snapshot(&mut Reader::new(&bytes), limit).unwrap();
        assert_eq!(small.memory_limit(), limit);
        assert_eq!(small.alloc_bytes_zeroed(3 << 20), Err(Error::OutOfMemory));
    }
}

#[test]
fn empty_word_bump_is_warm_until_cross_space_release() {
    let mut heap = Heap::new(HeapConfig {
        memory_limit: 3 << 20,
        ..HeapConfig::default()
    });
    let keep = heap.alloc(T, 0, 0, 12_000).unwrap();
    heap.set_raw(keep, 0, 42).unwrap();
    let mut last = keep;
    for _ in 0..12 {
        last = heap.alloc(T, 0, 0, 12_000).unwrap();
    }
    assert_ne!(keep.segment(), last.segment());
    let payload = 1536 << 10;
    let before = heap.committed_bytes();
    heap.collect(&mut |t| t.value(Value::from_ref(keep, 0)));
    assert_eq!(heap.committed_bytes(), before);
    assert_eq!(heap.alloc_bytes_zeroed(payload), Err(Error::OutOfMemory));

    heap.release_empty_bumps();
    assert_eq!(before - heap.committed_bytes(), 1_081_344);
    let mut copy = Heap::read_snapshot(&mut Reader::new(&image(&heap)), u64::MAX).unwrap();
    for h in [&mut heap, &mut copy] {
        let block = h.alloc_bytes_zeroed(payload).unwrap();
        assert_eq!(h.bytes(block).unwrap().len(), payload);
        assert_eq!(h.get_raw(keep, 0), Ok(42));
    }
    assert_eq!(image(&copy), image(&heap));
}

#[test]
fn truncated_and_corrupt_images_are_errors() {
    let (heap, _) = sample();
    let bytes = image(&heap);
    for cut in (0..bytes.len()).step_by(bytes.len() / 500 + 1) {
        let r = Heap::read_snapshot(&mut Reader::new(&bytes[..cut]), u64::MAX);
        assert!(r.is_err(), "cut at {cut}");
    }
    // Flipped bytes: an error or a heap, never a panic.
    let mut x = 0x1234_5678_u64;
    for _ in 0..300 {
        x = xxh64(&x.to_le_bytes(), 1);
        let mut b = bytes.clone();
        let at = (x as usize) % b.len().min(4096);
        b[at] ^= (x >> 32) as u8 | 1;
        let _ = Heap::read_snapshot(&mut Reader::new(&b), 1 << 30);
    }
}

/// A word-space segment of an image: where its index, top and capacity
/// (a large segment's room) are, where its units start, and where its
/// mark flag is (the bitmap follows when it is set).
struct Segment {
    index: usize,
    large: bool,
    top: usize,
    cap: usize,
    data: usize,
    marked: usize,
}

/// Where unit `off` of a word segment whose units start at `data` is in
/// `b`: the block stream holds a free block's header only, so the units
/// after one sit that much earlier. `off` at the segment's top gives where
/// its units end.
fn unit_at(b: &[u8], data: usize, off: usize) -> usize {
    let (mut unit, mut at) = (0, data);
    while unit < off {
        let h = u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        let size = (h >> 32) as usize + 1;
        if unit + size > off {
            return at + (off - unit) * 8;
        }
        // A free block: type 0, no flags.
        at += 8 * if h.trailing_zeros() >= 32 { 1 } else { size };
        unit += size;
    }
    at
}

/// The word space's present segments, read from `b` by the image layout.
fn segments(b: &[u8]) -> Vec<Segment> {
    let u32_at = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
    // Limits, GC ratio and minimum, five stats, the count a forced
    // collection kept (`kept_since_gc`) and the intern table ref.
    let space = 8 + 4 + 8 + 5 * 8 + 8 + 4;
    let nvacant = u32_at(space + 8);
    let present = u32_at(space + 12 + 4 * nvacant);
    let mut at = space + 16 + 4 * nvacant;
    let mut out = Vec::new();
    for _ in 0..present {
        // Index, large, dirty, top, capacity, then the blocks up to top.
        let large = b[at + 4] != 0;
        let seg = Segment {
            index: at,
            large,
            top: at + 6,
            cap: at + 10,
            data: at + 14,
            marked: unit_at(b, at + 14, u32_at(at + 6)),
        };
        at = seg.marked + 1;
        if b[seg.marked] != 0 {
            at += 8 * if large { 1 } else { u32_at(seg.cap) / 64 };
        }
        out.push(seg);
    }
    out
}

/// Where the word space's allocation run (segment, cursor, end) is in `b`;
/// its 64 small free-list heads follow it.
fn run_at(b: &[u8]) -> usize {
    let last = segments(b).pop().unwrap();
    let u32_at = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
    let mut at = last.marked + 1;
    if b[last.marked] != 0 {
        at += 8 * if last.large { 1 } else { u32_at(last.cap) / 64 };
    }
    at
}

fn u32_at_in(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

/// Where the word `i` words into the object `raw` refers to is in `b`.
fn word_at(b: &[u8], raw: u32) -> impl Fn(usize) -> usize {
    let (seg, off) = ((raw >> 17) as usize, (raw & 0x1_ffff) as usize);
    let u32_at = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
    let data = segments(b)
        .into_iter()
        .filter(|s| u32_at(s.index) == seg)
        .find(|s| off < u32_at(s.top))
        .map(|s| unit_at(b, s.data, off))
        .unwrap();
    move |i| data + i * 8
}

#[test]
fn restore_refuses_each_inconsistent_field() {
    let (heap, keep) = sample();
    let bytes = image(&heap);
    let restores = |b: &[u8]| Heap::read_snapshot(&mut Reader::new(b), u64::MAX).is_ok();
    assert!(restores(&bytes));
    let seg = segments(&bytes)
        .into_iter()
        .find(|s| !s.large && u32_at_in(&bytes, s.top) > 0)
        .unwrap();
    let (idx, top, cap, first) = (seg.index, seg.top, seg.cap, seg.data);
    let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let with = |at: usize, v: u32| {
        let mut b = bytes.clone();
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        b
    };
    let replaced = |from: &[u8], to: &[u8]| {
        let at = bytes.windows(from.len()).position(|w| w == from).unwrap();
        let mut b = bytes.clone();
        b[at..at + to.len()].copy_from_slice(to);
        b
    };
    let other = keep[2].as_obj().unwrap().raw();
    for (what, b) in [
        ("no segments", with(72, 0)),
        ("too many segments", with(72, u32::MAX)),
        ("another object as the intern table", with(68, other)),
        ("segment index 0", with(idx, 0)),
        ("capacity not a power of two", with(cap, u32_at(cap) - 1)),
        ("top past the capacity", with(top, u32_at(cap) + 1)),
        ("a block past top", with(first + 4, u32_at(top) * 8)),
        ("a free block with flags", with(first, 1 << 8)),
        ("a free list into a live block", {
            let run = run_at(&bytes);
            let list = (0..64)
                .map(|k| run + 12 + 4 * k)
                .find(|&at| u32_at(at) != 0)
                .unwrap();
            with(list, keep[1].as_obj().unwrap().raw())
        }),
        ("a run past its segment's top", {
            let run = run_at(&bytes);
            with(run + 8, u32::MAX)
        }),
        (
            "invalid UTF-8",
            replaced("str-3-é".as_bytes(), b"str-3-\xff\xfe"),
        ),
        (
            "a wrong char count",
            replaced("str-3-é".as_bytes(), b"str-3-ab"),
        ),
        ("a wrong cached hash", replaced(b"name5000", b"name5001")),
        ("a wrong intern count", {
            // Slot 0 of the intern table holds how many names it has.
            let at = word_at(&bytes, u32_at(68))(1);
            let mut b = bytes.clone();
            b[at..at + 8].copy_from_slice(&Value::int(0).unwrap().to_bits().to_le_bytes());
            b
        }),
        ("an intern table with no free slot", {
            // Every slot names an interned string and the count agrees: a
            // lookup of a new name would probe forever.
            let table = Ref::from_raw(u32_at(68));
            let len = heap.header(table).unwrap().len();
            let name = (1..len)
                .map(|i| heap.get(table, i).unwrap())
                .find(|&v| v != Value::UNDEFINED)
                .unwrap();
            let word = word_at(&bytes, u32_at(68));
            let mut b = bytes.clone();
            let count = Value::int(i64::from(len - 1)).unwrap();
            b[word(1)..word(1) + 8].copy_from_slice(&count.to_bits().to_le_bytes());
            for i in 1..len as usize {
                b[word(i + 1)..word(i + 1) + 8].copy_from_slice(&name.to_bits().to_le_bytes());
            }
            b
        }),
    ] {
        assert!(!restores(&b), "restored with {what}");
    }
}

/// The collector traces an object's value slots from its header, so a
/// header whose value-slot count is past its slots is refused; a count of
/// all its slots, written out or as the all-slots sentinel (255), is its
/// own and restores.
#[test]
fn a_value_extent_past_the_objects_slots_is_refused() {
    let (heap, keep) = sample();
    let bytes = image(&heap);
    let r = keep
        .iter()
        .filter_map(|v| v.as_obj())
        .find(|&r| heap.header(r).unwrap().type_id() == T)
        .unwrap();
    let h = heap.header(r).unwrap();
    assert_eq!((h.nvals(), h.len()), (2, 3));
    // The header's value-slot count is its fourth byte.
    let at = word_at(&bytes, r.raw())(0) + 3;
    let restore = |n: u8| {
        let mut b = bytes.clone();
        b[at] = n;
        Heap::read_snapshot(&mut Reader::new(&b), u64::MAX).err()
    };
    for n in [4, 254] {
        assert_eq!(restore(n), Some(Error::BadSnapshot), "{n} value slots of 3");
    }
    for n in [2, 3, 255] {
        assert_eq!(restore(n), None, "{n} value slots of 3");
    }
}

/// The entries of intern table `table`, sorted.
fn interned_entries(heap: &Heap, table: Ref) -> Vec<u64> {
    let cap = heap.header(table).unwrap().len() - 1;
    let mut entries: Vec<u64> = (1..=cap)
        .map(|i| heap.get(table, i).unwrap().to_bits())
        .filter(|&w| w != Value::UNDEFINED.to_bits())
        .collect();
    entries.sort_unstable();
    entries
}

/// Tables of `cap` slots made of the entries `present` (`honest` is the
/// table they came from) that only an unchecked restore takes: none has
/// them where lookups look.
fn forged_tables(
    honest: &[u64],
    present: &[u64],
    cap: usize,
    hash: &dyn Fn(u64) -> u64,
) -> Vec<(&'static str, Vec<u64>)> {
    let free = Value::UNDEFINED.to_bits();
    let mut reversed = honest.to_vec();
    reversed.reverse();
    let mut across_end = vec![free; cap];
    let mut every_other = vec![free; cap];
    for (k, &w) in present.iter().enumerate() {
        across_end[(cap - 150 + k) % cap] = w;
        every_other[2 * k + 1] = w;
    }
    let mut from_start = vec![free; cap];
    from_start[..present.len()].copy_from_slice(present);
    let one_name = honest
        .iter()
        .map(|&w| if w == free { free } else { present[7] })
        .collect();
    let mut half_full = vec![free; cap];
    for (k, slot) in half_full.iter_mut().take(cap / 2).enumerate() {
        *slot = present[k % present.len()];
    }
    // Runs of 40 with a free slot between, buckets falling from run to
    // run (`honest` holds them rising): a doubling that sorts each run
    // alone places them out of order.
    let mut falling_runs = vec![free; cap];
    let rising = honest.iter().copied().filter(|&w| w != free);
    for (k, w) in rising.rev().enumerate() {
        falling_runs[k + k / 40] = w;
    }
    // A doubling's two runs meet: from slot 1 on, entries of the first
    // buckets whose hashes send them to the upper half, then one of the
    // last buckets that stays in the lower half; after a free slot, every
    // other entry that stays there. Sorted run by run, those pile up
    // behind the one of the last buckets, into the upper half's first
    // slots, which are taken.
    let upper = |w: u64| hash(w) & cap as u64 != 0;
    let bucket = |w: u64| hash(w) & (cap as u64 - 1);
    let first: Vec<u64> = present
        .iter()
        .copied()
        .filter(|&w| upper(w) && (1..100).contains(&bucket(w)))
        .collect();
    let high = present
        .iter()
        .copied()
        .find(|&w| !upper(w) && bucket(w) >= 1000)
        .unwrap();
    let rest: Vec<u64> = present
        .iter()
        .copied()
        .filter(|&w| !upper(w) && w != high)
        .collect();
    assert!(first.len() >= 10 && rest.len() >= 150);
    let mut runs_meet = vec![free; cap];
    let run = first.iter().chain([&high, &free]).chain(&rest);
    for (slot, &w) in runs_meet[1..].iter_mut().zip(run) {
        *slot = w;
    }
    vec![
        ("two runs that meet", runs_meet),
        ("runs of falling buckets", falling_runs),
        ("reversed", reversed),
        ("one run across the end", across_end),
        ("one run from the start", from_start),
        ("every other slot", every_other),
        ("one name in every entry", one_name),
        ("half full of repeats", half_full),
    ]
}

/// A checked restore refuses an intern table with an entry where no
/// lookup finds it. An unchecked one (a template's own image) takes any
/// table: pruning and growing even a forged one end, and keep exactly its
/// live entries, each as often as it was there.
#[test]
fn a_forged_intern_table_is_refused_and_unchecked_prunes_and_grows_to_its_live_entries() {
    let mut heap = Heap::new(HeapConfig {
        memory_limit: 64 << 20,
        ..HeapConfig::default()
    });
    let names: Vec<String> = (0..400).map(|i| format!("forged{i}")).collect();
    let refs: Vec<ByteRef> = names.iter().map(|n| heap.intern(n).unwrap()).collect();
    // Each as its entry, which carries its hash's byte as its kind.
    let roots: Vec<Value> = names
        .iter()
        .zip(&refs)
        .map(|(n, &r)| entry(r, hash_bytes(n.as_bytes())))
        .collect();
    heap.collect(&mut |t| t.values(&roots));
    let bytes = image(&heap);
    let table = Ref::from_raw(u32::from_le_bytes(bytes[68..72].try_into().unwrap()));
    let cap = heap.header(table).unwrap().len() as usize - 1;
    let free = Value::UNDEFINED.to_bits();
    let honest: Vec<u64> = (1..=cap as u32)
        .map(|i| heap.get(table, i).unwrap().to_bits())
        .collect();
    let present = interned_entries(&heap, table);
    assert_eq!((cap, present.len()), (1024, 400));
    let keeps: [fn(usize) -> bool; 4] = [|_| false, |_| true, |i| i % 3 == 0, |i| i % 3 != 0];
    let hash_of = |w: u64| {
        let i = roots.iter().position(|v| v.to_bits() == w).unwrap();
        hash_bytes(names[i].as_bytes())
    };
    for (what, arranged) in forged_tables(&honest, &present, cap, &hash_of) {
        let word = word_at(&bytes, table.raw());
        let mut b = bytes.clone();
        let count = arranged.iter().filter(|&&w| w != free).count();
        let count = Value::int(i64::try_from(count).unwrap()).unwrap().to_bits();
        b[word(1)..word(1) + 8].copy_from_slice(&count.to_le_bytes());
        for (k, w) in arranged.iter().enumerate() {
            b[word(k + 2)..word(k + 2) + 8].copy_from_slice(&w.to_le_bytes());
        }
        for (k, keep) in keeps.into_iter().enumerate() {
            let checked = Heap::read_snapshot(&mut Reader::new(&b), u64::MAX);
            assert_eq!(checked.err(), Some(Error::BadSnapshot), "{what}");
            let restored = Heap::read_snapshot_trusted(&mut Reader::new(&b), u64::MAX);
            assert!(restored.is_ok(), "{what}: refused unchecked");
            let mut copy = restored.unwrap();
            let kept: Vec<Value> = (0..400).filter(|&i| keep(i)).map(|i| roots[i]).collect();
            copy.collect(&mut |t| t.values(&kept));
            let mut want: Vec<u64> = arranged
                .iter()
                .copied()
                .filter(|&w| kept.iter().any(|v| v.to_bits() == w))
                .collect();
            want.sort_unstable();
            assert_eq!(interned_entries(&copy, table), want, "{what}, keep {k}");
            assert_eq!(copy.interned_count() as usize, want.len(), "{what}, {k}");
            // Lookups end, whatever they find.
            for name in &names {
                let _ = copy.find_interned(name);
            }
            // Doubled, the table holds the same entries.
            copy.reserve_interned(cap as u32).unwrap();
            let mut grown = None;
            copy.for_each_object(&mut |r, h| {
                if h.type_id() == types::INTERN_TABLE && h.len() as usize == 2 * cap + 1 {
                    grown = Some(r);
                }
            });
            assert_eq!(interned_entries(&copy, grown.unwrap()), want, "{what}, {k}");
            assert_eq!(copy.interned_count() as usize, want.len(), "{what}, {k}");
            let new = copy.intern("a new name").unwrap();
            assert_eq!(copy.find_interned("a new name"), Some(new), "{what}, {k}");
        }
    }
}

/// The smallest intern table a restore takes, checked or not, has two
/// slots, and interning grows it; a table of one slot is refused.
#[test]
fn a_two_slot_intern_table_restores_and_a_one_slot_table_is_refused() {
    for (slots, restores) in [(1, false), (2, true)] {
        let mut heap = Heap::new(HeapConfig {
            memory_limit: 64 << 20,
            ..HeapConfig::default()
        });
        // An object of the table's shape (its count, then free slots),
        // which its image turns into the heap's intern table.
        let t = heap.alloc(T, 0, slots + 1, 0).unwrap();
        heap.set(t, 0, Value::int(0).unwrap()).unwrap();
        let roots = [Value::from_ref(t, 0)];
        heap.collect(&mut |tr| tr.values(&roots));
        let mut bytes = image(&heap);
        assert_eq!(bytes[68..72], [0; 4], "no intern table yet");
        bytes[68..72].copy_from_slice(&t.raw().to_le_bytes());
        let header = word_at(&bytes, t.raw())(0);
        bytes[header..header + 2].copy_from_slice(&types::INTERN_TABLE.to_le_bytes());
        for trusted in [false, true] {
            let mut reader = Reader::new(&bytes);
            let read = if trusted {
                Heap::read_snapshot_trusted(&mut reader, u64::MAX)
            } else {
                Heap::read_snapshot(&mut reader, u64::MAX)
            };
            assert_eq!(
                read.as_ref().err(),
                (!restores).then_some(&Error::BadSnapshot),
                "{slots} slots, trusted {trusted}"
            );
            if let Ok(mut copy) = read {
                let names: Vec<String> = (0..300).map(|i| format!("name{i}")).collect();
                let refs: Vec<ByteRef> = names.iter().map(|n| copy.intern(n).unwrap()).collect();
                for (name, &r) in names.iter().zip(&refs) {
                    assert_eq!(copy.find_interned(name), Some(r), "{name}");
                }
                assert_eq!(copy.interned_count(), 300);
            }
        }
    }
}

/// A checked restore refuses an entry more than `INTERN_WALK_CAP` slots
/// after its hash's, even over occupied slots, and one behind a free
/// slot; it takes a table with entries at the cap.
#[test]
fn a_restore_refuses_an_intern_table_past_the_walk_cap() {
    let mut heap = Heap::new(HeapConfig {
        memory_limit: 64 << 20,
        ..HeapConfig::default()
    });
    // 129 names of one bucket: walks of 0 to the cap, in 512 slots.
    let names: Vec<String> = (0..)
        .map(|k| format!("cap{k}"))
        .filter(|s| hash_bytes(s.as_bytes()) & 4095 == 300)
        .take(INTERN_WALK_CAP + 1)
        .collect();
    // And a few elsewhere, before them: occupied slots that are not an
    // entry's way from its bucket once a free slot follows them.
    let apart: Vec<String> = (0..)
        .map(|k| format!("apart{k}"))
        .filter(|s| (10..250).contains(&(hash_bytes(s.as_bytes()) & 511)))
        .take(20)
        .collect();
    for name in names.iter().chain(&apart) {
        heap.intern(name).unwrap();
    }
    let bytes = image(&heap);
    let table = Ref::from_raw(u32::from_le_bytes(bytes[68..72].try_into().unwrap()));
    let cap = heap.header(table).unwrap().len() as usize - 1;
    assert_eq!(cap, 512);
    let free = Value::UNDEFINED.to_bits();
    let honest: Vec<u64> = (1..=cap as u32)
        .map(|i| heap.get(table, i).unwrap().to_bits())
        .collect();
    assert!(
        honest[300..=300 + INTERN_WALK_CAP]
            .iter()
            .all(|&w| w != free)
    );
    let restores = |entries: &[u64]| {
        let word = word_at(&bytes, table.raw());
        let mut b = bytes.clone();
        let count = entries.iter().filter(|&&w| w != free).count();
        let count = Value::int(i64::try_from(count).unwrap()).unwrap().to_bits();
        b[word(1)..word(1) + 8].copy_from_slice(&count.to_le_bytes());
        for (k, w) in entries.iter().enumerate() {
            b[word(k + 2)..word(k + 2) + 8].copy_from_slice(&w.to_le_bytes());
        }
        Heap::read_snapshot(&mut Reader::new(&b), u64::MAX).map(drop)
    };
    assert_eq!(restores(&honest), Ok(()));
    // Every entry one slot on, behind a second entry of the first name:
    // no free slot before any, and the last one a slot past the cap.
    let mut past = honest.clone();
    past.copy_within(300..=300 + INTERN_WALK_CAP, 301);
    assert_eq!(restores(&past), Err(Error::BadSnapshot));
    // Without that last one, every entry is within the cap again.
    let mut within = past.clone();
    within[301 + INTERN_WALK_CAP] = free;
    assert_eq!(restores(&within), Ok(()));
    // An entry behind a free slot, one slot from its bucket.
    let mut behind = honest.clone();
    behind[300..=300 + INTERN_WALK_CAP].fill(free);
    behind[301] = honest[300];
    assert_eq!(restores(&behind), Err(Error::BadSnapshot));
    behind[300] = honest[301];
    assert_eq!(restores(&behind), Ok(()));
    // An entry without its hash's byte: a lookup would pass it.
    let mut untagged = honest.clone();
    untagged[310] ^= 1 << 32;
    assert_eq!(restores(&untagged), Err(Error::BadSnapshot));
    // An entry that is no value's encoding: bits above its kind byte.
    let mut stray = honest.clone();
    stray[310] |= 1 << 40;
    assert_eq!(restores(&stray), Err(Error::BadSnapshot));
}

/// A doubling of a table only a trusted restore takes stays one pass. One
/// run of entries, half for the last buckets of the doubled table's lower
/// half and half for the first of its upper half: the first half fills
/// the slots the second half's buckets name, and each of the second half
/// walked on from its bucket for a free slot, quadratic in the run (1.07 s
/// at 131,072 slots against 6.6 ms \[M\]). They now take the table's
/// free slots from its start, in order, with one cursor for all of them.
#[test]
fn a_forged_run_that_fills_anothers_buckets_doubles_in_one_pass() {
    let mut heap = Heap::new(HeapConfig {
        memory_limit: 64 << 20,
        ..HeapConfig::default()
    });
    let cap = 1024_usize;
    let n = cap / 2 - 2;
    for k in 0..n {
        heap.intern(&format!("honest{k}")).unwrap();
    }
    // The run lies in slots 0..n, so the doubling starts after slot n.
    let origin = n as u64 + 1;
    let key = |hash: u64| hash.wrapping_sub(origin) & (2 * cap as u64 - 1);
    let (half, near) = (cap as u64, cap as u64 / 16);
    let mut pool = |tag: &str, wanted: &dyn Fn(u64) -> bool| -> Vec<(ByteRef, u64)> {
        (0..)
            .map(|k| format!("{tag}{k}"))
            .filter(|s| wanted(key(hash_bytes(s.as_bytes()))))
            .take(n / 2)
            .map(|s| {
                let r = heap.new_str(&s).unwrap();
                let hash = heap.str_hash_mut(r).unwrap();
                (r, entry(r, hash).to_bits())
            })
            .collect()
    };
    let low = pool("low", &|k| (half - near..half).contains(&k));
    let high = pool("high", &|k| (half..half + near).contains(&k));
    let bytes = image(&heap);
    let table = Ref::from_raw(u32::from_le_bytes(bytes[68..72].try_into().unwrap()));
    assert_eq!(heap.header(table).unwrap().len() as usize - 1, cap);
    let word = word_at(&bytes, table.raw());
    let mut b = bytes.clone();
    let count = Value::int(i64::try_from(n).unwrap()).unwrap().to_bits();
    b[word(1)..word(1) + 8].copy_from_slice(&count.to_le_bytes());
    let free = Value::UNDEFINED.to_bits();
    let run = low.iter().chain(&high).map(|&(_, w)| w);
    for (k, w) in run.chain(core::iter::repeat(free)).take(cap).enumerate() {
        b[word(k + 2)..word(k + 2) + 8].copy_from_slice(&w.to_le_bytes());
    }
    assert!(Heap::read_snapshot(&mut Reader::new(&b), u64::MAX).is_err());
    let mut forged = Heap::read_snapshot_trusted(&mut Reader::new(&b), u64::MAX).unwrap();
    forged.reserve_interned(cap as u32).unwrap();
    let mut grown = None;
    forged.for_each_object(&mut |r, h| {
        if h.type_id() == types::INTERN_TABLE && h.len() as usize == 2 * cap + 1 {
            grown = Some(r);
        }
    });
    let grown = grown.unwrap();
    let slot = |i: usize| forged.get(grown, i as u32 + 1).unwrap().as_str_ref();
    // The first half from its buckets on. Of the second, whose buckets
    // those slots are, each that finds its slot taken goes to the
    // table's first free slots, in order; the rest follow the first half
    // (their run's cursor has passed it by then).
    let refs = |entries: &[(ByteRef, u64)]| -> Vec<ByteRef> {
        let mut refs: Vec<ByteRef> = entries.iter().map(|&(r, _)| r).collect();
        refs.sort_unstable_by_key(|r| r.raw());
        refs
    };
    let held = |slots: core::ops::Range<usize>| -> Vec<ByteRef> {
        let mut refs: Vec<ByteRef> = slots.filter_map(&slot).collect();
        refs.sort_unstable_by_key(|r| r.raw());
        refs
    };
    let first = (origin + half - near) as usize;
    let (low, high) = (refs(&low), refs(&high));
    let spilled = held(0..first);
    assert!(slot(0).is_some() && !spilled.is_empty());
    assert_eq!(held(0..spilled.len()), spilled, "the first free slots");
    assert!(
        spilled
            .iter()
            .all(|r| high.binary_search_by_key(&r.raw(), |h| h.raw()).is_ok())
    );
    let after = held(first..2 * cap);
    assert!(
        low.iter()
            .all(|r| after.binary_search_by_key(&r.raw(), |h| h.raw()).is_ok())
    );
    assert_eq!(spilled.len() + after.len(), n);
    assert_eq!(forged.interned_count() as usize, n);
    assert_eq!((0..2 * cap).filter(|&i| slot(i).is_some()).count(), n);
}

#[test]
fn a_large_blocks_room_is_restored_and_checked() {
    let mut heap = Heap::new(HeapConfig {
        memory_limit: 64 << 20,
        ..HeapConfig::default()
    });
    let chunk = vec![b'x'; 300_000];
    let room = 1 << 20;
    let b = heap.alloc_bytes(&[]).unwrap();
    let b = heap.append_bytes(b, &chunk, room).unwrap();
    let holder = heap.alloc(T, 0, 1, 0).unwrap();
    heap.set(holder, 0, Value::from_byte_ref(b)).unwrap();
    let roots = [Value::from_ref(holder, 0)];
    heap.collect(&mut |t| t.values(&roots));
    let bytes = image(&heap);
    // The room is a number: the image holds the block's bytes only.
    assert!(bytes.len() < chunk.len() + (64 << 10));
    let mut copy = Heap::read_snapshot(&mut Reader::new(&bytes), u64::MAX).unwrap();
    let b = copy.get(holder, 0).unwrap().as_byte_ref().unwrap();
    let committed = copy.committed_bytes();
    assert_eq!(copy.append_bytes(b, &chunk, room), Ok(b));
    assert_eq!(copy.committed_bytes(), committed);
    // The room record follows the block's top; a dedicated segment's
    // room also holds a `str`'s two tail units.
    let (top, cap) = (1 + chunk.len().div_ceil(8), 1 + room.div_ceil(8) + 2);
    let field: Vec<u8> = [top, cap]
        .iter()
        .flat_map(|&v| (v as u32).to_le_bytes())
        .collect();
    let at = bytes.windows(8).position(|w| w == field).unwrap() + 4;
    let with = |v: usize| {
        let mut b = bytes.clone();
        b[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
        b
    };
    let restore = |b: &[u8], avail: u64| Heap::read_snapshot(&mut Reader::new(b), avail).err();
    // The largest room: the largest block, a `str`'s tail and room for one.
    let largest = 1 + mm_core::MAX_OBJECT_BYTES as usize / 8 + 4;
    assert_eq!(restore(&with(top - 1), u64::MAX), Some(Error::BadSnapshot));
    assert_eq!(
        restore(&with(largest + 1), u64::MAX),
        Some(Error::BadSnapshot)
    );
    assert_eq!(
        restore(&with(u32::MAX as usize), u64::MAX),
        Some(Error::BadSnapshot)
    );
    // A room the limit cannot admit is refused before it is reserved.
    assert_eq!(restore(&with(largest), 32 << 20), Some(Error::OutOfMemory));
    assert_eq!(restore(&with(top), 32 << 20), None);
}

#[test]
fn commitment_is_bounded() {
    let (heap, _) = sample();
    let bytes = image(&heap);
    let r = Heap::read_snapshot(&mut Reader::new(&bytes), 1 << 20);
    assert_eq!(r.err(), Some(Error::OutOfMemory));
    // Fitting the arena alone is insufficient: collection must be possible
    // without allocating beyond the restoring host's limit.
    let r = Heap::read_snapshot(&mut Reader::new(&bytes), heap.committed_bytes());
    assert_eq!(r.err(), Some(Error::OutOfMemory));
}

#[test]
fn restored_refs_are_checked() {
    let (heap, _) = sample();
    let bytes = image(&heap);
    let copy = Heap::read_snapshot(&mut Reader::new(&bytes), u64::MAX).unwrap();
    assert_eq!(copy.header(Ref::from_raw(12345)), Err(Error::BadRef));
}

#[test]
fn xxh64_matches_reference_vectors() {
    assert_eq!(xxh64(b"", 0), 0xEF46_DB37_51D8_E999);
    assert_eq!(xxh64(b"a", 0), 0xD24E_C4F1_A98C_6E5B);
    assert_eq!(xxh64(b"abc", 0), 0x44BC_2CF5_AD77_0999);
    assert_eq!(
        xxh64(b"Nobody inspects the spammish repetition", 0),
        0xFBCE_A83C_8A37_8BF1
    );
    // Tails with a whole 8-byte word after the 32-byte stripes, and alone
    // (python-xxhash 3.x).
    assert_eq!(
        xxh64(b"Nobody inspects the spammish repetition!", 0),
        0xE47E_9A81_618E_DB79
    );
    assert_eq!(xxh64(b"0123456789ab", 0), 0x862E_2923_26B8_A4FC);
}

/// A restore checks each `str` block against its text: a char count,
/// cached hash, ASCII flag or header flag the text does not have, or text
/// that is not UTF-8, is refused, as is a `str` value naming a block that
/// is not a `str`.
#[test]
fn a_forged_str_block_is_refused() {
    let mut heap = Heap::new(HeapConfig {
        memory_limit: 64 << 20,
        ..HeapConfig::default()
    });
    let a = heap.new_str("forged-\u{e9}").unwrap();
    let b = heap.intern("hashed-name").unwrap();
    let blob = heap.alloc_bytes(b"plain-block-1234").unwrap();
    let holder = heap.alloc(T, 0, 3, 0).unwrap();
    let held = [
        Value::from_str_ref(a),
        Value::from_str_ref(b),
        Value::from_byte_ref(blob),
    ];
    heap.set_values(holder, 0, &held).unwrap();
    let roots = [Value::from_ref(holder, 0)];
    heap.collect(&mut |t| t.values(&roots));
    assert_eq!(
        heap.str_flags(a).unwrap() & (flags::ASCII | flags::HASHED),
        0
    );
    let interned = flags::INTERNED | flags::HASHED | flags::ASCII;
    assert_eq!(heap.str_flags(b).unwrap(), interned);
    let bytes = image(&heap);
    let restores = |b: &[u8]| Heap::read_snapshot(&mut Reader::new(b), u64::MAX).map(drop);
    assert_eq!(restores(&bytes), Ok(()));
    // Each block: its header, its text padded to 8 bytes (both texts
    // here to 16), then its hash and its char count.
    let text_of = |s: &[u8]| bytes.windows(s.len()).position(|w| w == s).unwrap();
    let (at_a, at_b) = (text_of("forged-\u{e9}".as_bytes()), text_of(b"hashed-name"));
    let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    assert_eq!(word(at_a + 16), 0, "no hash cached");
    assert_eq!(word(at_a + 24), 8, "the char count");
    assert_eq!(word(at_b + 16), hash_bytes(b"hashed-name"));
    assert_eq!(word(at_b + 24), 11);
    let with = |at: usize, v: u64| {
        let mut x = bytes.clone();
        x[at..at + 8].copy_from_slice(&v.to_le_bytes());
        x
    };
    let header_a = word(at_a - 8);
    let header_b = word(at_b - 8);
    assert_eq!(header_a & 0xFFFF, 2, "a str block");
    for (what, b) in [
        ("a char count one short", with(at_a + 24, 7)),
        ("a char count of the bytes", with(at_a + 24, 9)),
        ("an interned name's char count", with(at_b + 24, 10)),
        (
            "a wrong cached hash",
            with(at_b + 16, hash_bytes(b"hashed-name") ^ 1),
        ),
        ("a hash flagged but not the text's", {
            with(at_a - 8, header_a | u64::from(flags::HASHED) << 16)
        }),
        ("an ASCII flag on non-ASCII text", {
            with(at_a - 8, header_a | u64::from(flags::ASCII) << 16)
        }),
        ("an ASCII flag missing", {
            with(at_b - 8, header_b & !(u64::from(flags::ASCII) << 16))
        }),
        (
            "an engine flag on a str",
            with(at_a - 8, header_a | 1 << 23),
        ),
        (
            "bits between the flags and the length",
            with(at_a - 8, header_a | 1 << 24),
        ),
        ("invalid UTF-8", {
            let mut x = bytes.clone();
            x[at_a + 7..at_a + 9].copy_from_slice(b"\xff\xfe");
            x
        }),
        ("a lead byte without its continuation", {
            let mut x = bytes.clone();
            x[at_a + 8] = b'x';
            x
        }),
        ("a str value naming a plain block", {
            let v = Value::from_byte_ref(blob).to_bits().to_le_bytes();
            let at = bytes.windows(8).position(|w| w == v).unwrap();
            let mut x = bytes.clone();
            x[at..at + 8].copy_from_slice(&Value::from_str_ref(blob).to_bits().to_le_bytes());
            x
        }),
    ] {
        assert_eq!(
            restores(&b),
            Err(Error::BadSnapshot),
            "restored with {what}"
        );
        // Refused by the checks, not as a malformed image.
        let trusted = Heap::read_snapshot_trusted(&mut Reader::new(&b), u64::MAX);
        assert!(trusted.is_ok(), "{what}: not read unchecked");
    }
}
