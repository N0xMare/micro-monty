//! Integration tests for young-segment / sealed-setup minor GC (Phase B2).

#![allow(clippy::expect_used, clippy::panic, reason = "tests")]

use micro_monty::{Engine, EngineConfig, ParkReason, Progress, Resume, Session, SessionTemplate};
use std::time::{Duration, Instant};

fn run_ok(s: &mut Session, engine: &Engine, src: &str) {
    let code = engine.compile(src, "test.py").expect("compile");
    match s.start(&code) {
        Progress::Complete(_) => {}
        other => panic!("unexpected progress: {other:?}"),
    }
}

#[test]
fn small_setup_does_not_seal() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    run_ok(&mut s, &engine, "x = [i for i in range(100)]");
    s.setup_done();
    assert_eq!(
        s.gc_sealed_segments(),
        (0, 0),
        "small setups (< SEAL_MIN_LIVE) must not seal"
    );
}

#[test]
fn setup_done_seals_multi_mib_setup_and_churn_uses_minor_gc() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    run_ok(
        &mut s,
        &engine,
        "SETUP = {f'k{i}': [i, f'val_{i:06d}'] for i in range(12_000)}",
    );
    s.setup_done();
    let (ws, bs) = s.gc_sealed_segments();
    assert!(
        ws > 0 && bs > 0,
        "expected sealed word & byte segments, got ({ws}, {bs})"
    );

    let cols_before = s.gc_collections();
    // Allocate enough transient garbage to trigger multiple minor GCs.
    run_ok(
        &mut s,
        &engine,
        concat!(
            "acc = 0\n",
            "for r in range(25):\n",
            "    tmp = [f'tmp_{r}_{i}' for i in range(4_000)]\n",
            "    acc += len(tmp)\n",
            "assert acc == 100_000\n",
            "assert SETUP['k0'] == [0, 'val_000000']\n",
            "assert SETUP['k11999'] == [11999, 'val_011999']\n",
        ),
    );
    assert!(
        s.gc_collections() > cols_before,
        "churn should have triggered GC"
    );
    assert!(
        s.gc_minor_runs() > 0,
        "churn over sealed setup should run minor GCs, got minor_runs={}",
        s.gc_minor_runs()
    );
}

#[test]
fn sealed_dict_and_list_mutation_retains_young_and_clears_cleanly() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    run_ok(
        &mut s,
        &engine,
        concat!(
            "HOLD_DICT = {}\n",
            "HOLD_LIST = [None]\n",
            "PAD = [[i, f'setup_{i:06d}'] for i in range(15_000)]\n",
        ),
    );
    s.setup_done();
    assert!(s.gc_sealed_segments().0 > 0);

    // Mutate sealed containers to point to young objects, churn to trigger
    // minor GC, and verify the young objects survive intact.
    run_ok(
        &mut s,
        &engine,
        concat!(
            "HOLD_DICT['young'] = {'nested': ['alive_' + str(42)]}\n",
            "HOLD_LIST[0] = ('kept', bytearray(b'young_buf'))\n",
            "for r in range(20):\n",
            "    _ = [f'churn_{r}_{i}' for i in range(3_000)]\n",
            "assert HOLD_DICT['young']['nested'][0] == 'alive_42'\n",
            "assert HOLD_LIST[0][0] == 'kept'\n",
            "assert bytes(HOLD_LIST[0][1]) == b'young_buf'\n",
        ),
    );
    assert!(s.gc_minor_runs() > 0);

    // Clear the old -> young references and churn again; old segments clean
    // and setup data remains intact.
    run_ok(
        &mut s,
        &engine,
        concat!(
            "HOLD_DICT.clear()\n",
            "HOLD_LIST[0] = None\n",
            "for r in range(20):\n",
            "    _ = [f'churn2_{r}_{i}' for i in range(3_000)]\n",
            "assert len(PAD) == 15_000 and PAD[-1][0] == 14_999\n",
        ),
    );
    assert!(s.gc_minor_runs() > 0);
}

#[test]
fn sealed_intern_table_keeps_old_and_collects_young_interned_strings() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    // Dynamic attributes on an object intern their names in `Heap::intern_table`.
    run_ok(
        &mut s,
        &engine,
        concat!(
            "class Box:\n",
            "    pass\n",
            "OLD = Box()\n",
            "OLD.sealed_attr = 123\n",
            "PAD = [[i, f'pad_{i:06d}'] for i in range(15_000)]\n",
        ),
    );
    s.setup_done();
    assert!(s.gc_sealed_segments().0 > 0);

    // Churn many short-lived dynamic attribute names (interned strings) across
    // multiple minor GCs; memory must stay bounded and `OLD.sealed_attr` intact.
    run_ok(
        &mut s,
        &engine,
        concat!(
            "for r in range(25):\n",
            "    b = Box()\n",
            "    for i in range(500):\n",
            "        setattr(b, f'dyn_attr_{r}_{i}', i)\n",
            "    assert getattr(b, f'dyn_attr_{r}_499') == 499\n",
            "    _ = [f'fill_{r}_{j}' for j in range(2_000)]\n",
            "assert OLD.sealed_attr == 123\n",
            "assert len(PAD) == 15_000\n",
        ),
    );
    assert!(s.gc_minor_runs() > 0);
}

#[test]
fn sealed_mutable_large_bytearray_keeps_accurate_accounting() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    run_ok(
        &mut s,
        &engine,
        concat!(
            "import gc\n",
            "BIG = bytearray(b'x' * (256 * 1024))\n",
            "PAD = [[i, f'pad_{i:06d}'] for i in range(12_000)]\n",
        ),
    );
    s.setup_done();
    let (_, bs) = s.gc_sealed_segments();
    assert!(bs > 0, "large bytearray segment should be sealed");

    // Extend `BIG` in place (dedicated large byte segment mutation) and churn.
    run_ok(
        &mut s,
        &engine,
        concat!(
            "BIG.extend(b'y' * (64 * 1024))\n",
            "for r in range(20):\n",
            "    _ = [f'churn_{r}_{i}' for i in range(3_000)]\n",
            "assert len(BIG) == 320 * 1024\n",
            "assert BIG[0] == ord('x') and BIG[-1] == ord('y')\n",
        ),
    );
    assert!(s.gc_minor_runs() > 0);

    // Explicit `gc.collect()` falls back to major GC and agrees on data.
    run_ok(
        &mut s,
        &engine,
        concat!(
            "gc.collect()\n",
            "assert len(BIG) == 320 * 1024 and BIG[-1] == ord('y')\n",
        ),
    );
    assert_eq!(s.gc_minor_runs(), 0);
}

#[test]
fn gc_collect_and_oom_retry_reclaim_dead_old_objects() {
    // Tight 12 MiB memory limit so a 6 MiB allocation after dropping 5 MiB of
    // sealed old data MUST fall back to major GC on OOM retry and reclaim it.
    let mut cfg = EngineConfig::default();
    cfg.limits.memory = 12 << 20;
    let engine = Engine::new(cfg);
    let mut s = Session::new(&engine).expect("session");
    run_ok(
        &mut s,
        &engine,
        concat!(
            "import gc\n",
            "OLD = [bytearray(256 * 1024) for _ in range(20)]\n",
        ),
    );
    s.setup_done();
    assert!(s.gc_sealed_segments().1 > 0);

    // Drop `OLD` without calling `gc.collect()`, then allocate 6 MiB more:
    // OOM retry must trigger major GC, unseal, and reclaim `OLD`.
    run_ok(
        &mut s,
        &engine,
        concat!(
            "OLD = None\n",
            "NEW = [bytearray(256 * 1024) for _ in range(24)]\n",
            "assert len(NEW) == 24\n",
        ),
    );

    // Also check explicit `gc.collect()` reclaims dead sealed data.
    run_ok(
        &mut s,
        &engine,
        concat!(
            "NEW = None\n",
            "gc.collect()\n",
            "AGAIN = [bytearray(256 * 1024) for _ in range(24)]\n",
            "assert len(AGAIN) == 24\n",
        ),
    );
    assert_eq!(s.gc_minor_runs(), 0);
}

#[test]
fn template_and_snapshot_preserve_sealed_minor_gc() {
    let engine = Engine::new(EngineConfig::default());
    let mut setup = Session::new(&engine).expect("session");
    run_ok(
        &mut setup,
        &engine,
        "DATA = {f'k{i}': f'v{i:06d}' for i in range(15_000)}",
    );
    setup.setup_done();
    let sealed_before = setup.gc_sealed_segments();
    assert!(sealed_before.0 > 0 && sealed_before.1 > 0);

    // 1. SessionTemplate::capture + instantiate preserves sealed segments.
    let tmpl = SessionTemplate::capture(&engine, &mut setup).expect("capture template");
    let mut from_tmpl = tmpl.instantiate().expect("instantiate");
    assert_eq!(from_tmpl.gc_sealed_segments(), sealed_before);
    run_ok(
        &mut from_tmpl,
        &engine,
        concat!(
            "for r in range(20):\n",
            "    _ = [f't_{r}_{i}' for i in range(3_000)]\n",
            "assert DATA['k14999'] == 'v014999'\n",
        ),
    );
    assert!(from_tmpl.gc_minor_runs() > 0);

    // 2. Snapshot + checked restore preserves sealed segments & minor_runs.
    let snap = from_tmpl.snapshot().expect("snapshot");
    let mut restored = engine.restore(&snap).expect("restore");
    assert_eq!(
        restored.gc_sealed_segments(),
        from_tmpl.gc_sealed_segments()
    );
    assert_eq!(restored.gc_minor_runs(), from_tmpl.gc_minor_runs());
    run_ok(
        &mut restored,
        &engine,
        concat!(
            "for r in range(10):\n",
            "    _ = [f'r_{r}_{i}' for i in range(3_000)]\n",
            "assert DATA['k0'] == 'v000000'\n",
        ),
    );
    assert!(restored.gc_minor_runs() > 0);
}

/// Release-mode verification of GC step bounds (from `tests/steps.rs`).
/// Run with: `cargo test --release --locked -p micro-monty --test minor_gc -- --ignored --nocapture`
#[test]
#[ignore = "timing benchmark; run in release"]
fn release_gc_steps_stay_bounded() {
    let engine = Engine::new(EngineConfig::default());

    let gc_rows: &[(&str, &str, bool)] = &[
        (
            "import gc\nxs = [[i] for i in range(4_000_000)]",
            "gc.collect()",
            false,
        ),
        (
            "xs = [[i] for i in range(2_000_000)]",
            "for i in range(6_000_000):\n    t = [i]",
            false,
        ),
        (
            "big = [[i, str(i)] for i in range(2_000_000)]\nn = len(big)",
            "for i in range(500_000):\n    big[(i * 7919) % n][1] = str(i)",
            false,
        ),
        (
            "d = {i: i for i in range(2_000_000)}\ne = {(i, i) for i in range(500_000)}",
            "k = d.items() - e",
            true,
        ),
    ];

    for (setup, src, expect_held_mark) in gc_rows {
        let mut s = Session::new(&engine).expect("session");
        run_ok(&mut s, &engine, setup);
        let code = engine.compile(src, "step.py").expect("compile");
        let mut worst = Duration::ZERO;
        let mut parks = 0usize;
        let mut marked = 0usize;
        let mut t = Instant::now();
        s.set_deadline(Some(t));
        let mut p = s.start(&code);
        loop {
            worst = worst.max(t.elapsed());
            if p != (Progress::Parked {
                reason: ParkReason::Deadline,
            }) {
                break;
            }
            parks += 1;
            marked += usize::from(s.gc_marking());
            t = Instant::now();
            s.set_deadline(Some(t));
            p = s.resume(Resume::Continue).expect("resume");
        }
        assert!(matches!(p, Progress::Complete(_)), "{src}: {p:?}");
        eprintln!(
            "[M] step row `{src}`: worst={:.2}ms parks={parks} marked={marked}",
            worst.as_secs_f64() * 1000.0
        );
        assert!(
            worst < Duration::from_millis(50),
            "step row `{src}` exceeded 50 ms: {worst:?}"
        );
        if *expect_held_mark {
            assert!(marked > 0, "HELD_MARK_ROW must park while marking");
        }
    }
}

/// Release-mode verification of 24 MiB `setup_done()` minor GC speedup & step bound.
#[test]
#[ignore = "timing benchmark; run in release"]
fn release_setup_done_minor_gc_bench() {
    let engine = Engine::new(EngineConfig::default());
    let setup_src =
        "SETUP = {f'item_{i:06d}': [i, f'payload_{i:06d}_abcdefgh'] for i in range(100_000)}";
    let churn_src = concat!(
        "total = 0\n",
        "for r in range(30):\n",
        "    batch = [f'tmp_{r}_{i}' for i in range(20_000)]\n",
        "    total += len(batch)\n",
        "assert total == 600_000\n",
        "assert SETUP['item_099999'][0] == 99999\n",
    );
    let setup_code = engine.compile(setup_src, "setup.py").expect("compile");
    let churn_code = engine.compile(churn_src, "churn.py").expect("compile");

    let mut s_sealed = Session::new(&engine).expect("session");
    assert!(matches!(s_sealed.start(&setup_code), Progress::Complete(_)));
    s_sealed.setup_done();
    let sealed_segs = s_sealed.gc_sealed_segments();
    let t0 = Instant::now();
    let mut worst_sealed = Duration::ZERO;
    let mut t_step = Instant::now();
    s_sealed.set_deadline(Some(t_step));
    let mut p = s_sealed.start(&churn_code);
    loop {
        worst_sealed = worst_sealed.max(t_step.elapsed());
        if p != (Progress::Parked {
            reason: ParkReason::Deadline,
        }) {
            break;
        }
        t_step = Instant::now();
        s_sealed.set_deadline(Some(t_step));
        p = s_sealed.resume(Resume::Continue).expect("resume");
    }
    assert!(matches!(p, Progress::Complete(_)));
    let dt_sealed = t0.elapsed();

    let mut s_sealed_plain = Session::new(&engine).expect("session");
    assert!(matches!(
        s_sealed_plain.start(&setup_code),
        Progress::Complete(_)
    ));
    s_sealed_plain.setup_done();
    let t1 = Instant::now();
    assert!(matches!(
        s_sealed_plain.start(&churn_code),
        Progress::Complete(_)
    ));
    let dt_sealed_plain = t1.elapsed();
    eprintln!(
        "[M] 24 MiB setup_done() + 30x20k churn: sealed={sealed_segs:?}, minor_runs={}, \
         plain={:.1}ms, deadline_run={:.1}ms, worst_step={:.2}ms",
        s_sealed_plain.gc_minor_runs(),
        dt_sealed_plain.as_secs_f64() * 1000.0,
        dt_sealed.as_secs_f64() * 1000.0,
        worst_sealed.as_secs_f64() * 1000.0,
    );
    assert!(worst_sealed < Duration::from_millis(50));
    assert!(s_sealed_plain.gc_minor_runs() > 0);
}

#[test]
fn growing_heap_past_seal_threshold_does_not_fire_premature_major_gc() {
    // Regression test for steps.rs row #117 (`ys = copy.deepcopy(xs)`): when
    // auto-sealing runs below `min_live` and the heap then grows past
    // `can_minor_gc()`, `should_collect` must not fire an 8 MiB premature
    // major GC that pushes a near-limit deepcopy into `MemoryError`.
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    run_ok(
        &mut s,
        &engine,
        "import copy\nold = [[i] for i in range(1_000_000)]\nxs = [[i, (i,)] for i in range(600_000)]",
    );
    run_ok(
        &mut s,
        &engine,
        "ys = copy.deepcopy(xs)\nassert len(ys) == 600_000",
    );
}

#[test]
fn cell_boundary_collects_young_garbage_without_unsealing_setup() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    run_ok(
        &mut s,
        &engine,
        "setup = [bytearray(256 * 1024) for _ in range(96)]",
    );
    s.setup_done();
    let sealed = s.gc_sealed_segments();
    assert!(sealed.1 > 0);
    // Defer the young trigger through the allocating cells' safepoints,
    // then restore the default thresholds for the next prepare_cell.
    s.set_gc_incremental(0, 32 << 20);
    let before = s.gc_collections();
    for _ in 0..2 {
        run_ok(&mut s, &engine, "tmp = bytearray(4 << 20)\ndel tmp");
    }
    assert_eq!(s.gc_collections(), before);
    s.set_gc_incremental(1 << 18, 32 << 20);
    let code = engine
        .compile(
            "for _ in range(1000):\n    assert len(setup) == 96",
            "test.py",
        )
        .expect("compile");
    s.request_park();
    assert!(matches!(
        s.start(&code),
        Progress::Parked {
            reason: ParkReason::Requested
        }
    ));
    assert_eq!(s.gc_collections(), before + 1);
    assert_eq!(s.gc_minor_runs(), 1);
    assert_eq!(s.gc_sealed_segments(), sealed);
    assert!(matches!(
        s.resume(Resume::Continue),
        Ok(Progress::Complete(_))
    ));
}

#[test]
fn shape_only_reclamation_invalidates_inline_caches() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    // Pad retained source past the between-cell reclamation threshold. Live
    // functions keep the entire module, but only `shadow` keeps its shape:
    // [method] takes the old id of [x] after compaction.
    let mut setup = String::from("#");
    setup.push_str(&"a".repeat(128 * 1024));
    setup.push_str(
        r"
class Box:
    x = 0
    def method(self):
        return 1

def write(obj, value):
    obj.x = value

def read(obj):
    return obj.x

def call(obj):
    return obj.method()

tmp = Box()
write(tmp, 42)
assert read(tmp) == 42
assert call(tmp) == 1
del tmp
shadow = Box()
shadow.method = lambda: 2
",
    );
    run_ok(&mut s, &engine, &setup);
    let before = s.gc_collections();
    run_ok(
        &mut s,
        &engine,
        r"
value = read(shadow)
result = call(shadow)
fresh = Box()
write(fresh, 99)
assert value == 0
assert result == 2
assert fresh.x == 99
assert call(fresh) == 1
",
    );
    assert!(s.gc_collections() > before);
}
