//! Resource admission and interruption at guest-callable native boundaries.
#![cfg(any(feature = "mod-re", feature = "mod-random", feature = "mod-os"))]
#![allow(clippy::expect_used, reason = "tests")]

use micro_monty::{Engine, EngineConfig, Limits, Progress, Session};
#[cfg(any(feature = "mod-re", feature = "mod-random"))]
use micro_monty::{ParkReason, Resume};
use std::sync::atomic::{AtomicUsize, Ordering};

fn session(memory: u64) -> (Engine, Session) {
    let engine =
        Engine::new(EngineConfig::new().with_limits(Limits::default().with_memory(memory)));
    let session = Session::new(&engine).expect("session");
    (engine, session)
}

fn start(engine: &Engine, session: &mut Session, source: &str) -> Progress {
    session.start(&engine.compile(source, "safety.py").expect("compiles"))
}

#[cfg(feature = "mod-re")]
#[test]
fn tiny_program_cannot_claim_large_register_files() {
    let (engine, mut s) = session(8 << 20);
    let result = start(
        &engine,
        &mut s,
        r"
import re
for groups, repeats in [(2**31, 0), (2**32 - 1, 0), (1, 2**31), (1, 2**32 - 1), (524287, 0), (1, 524286)]:
    code = re._pack([0x52454d31, groups, repeats, 1, 1])
    for f, args in [(re._exec, ('', 0, 0, 0, 1, [None, [], False, 0, 0])),
                    (re._match, (None, '', 0, 0, 0))]:
        try:
            f(code, *args)
        except (ValueError, MemoryError):
            pass
        else:
            raise AssertionError((groups, repeats))
",
    );
    assert_eq!(result, Progress::Complete(None));
}

#[cfg(any(feature = "mod-re", feature = "mod-random"))]
fn across_parks(setup: &str, run: &str) {
    let (engine, mut s) = session(32 << 20);
    assert_eq!(start(&engine, &mut s, setup), Progress::Complete(None));
    let initial = s.snapshot().expect("initial");
    s.set_fuel_total(Some(1 << 40));
    let control = start(&engine, &mut s, run);
    assert!(matches!(control, Progress::Complete(_)), "{control:?}");
    let remaining = s.fuel_total().expect("fuel");
    for reason in [
        ParkReason::Requested,
        ParkReason::Deadline,
        ParkReason::Fuel,
    ] {
        let mut s = engine.restore(&initial).expect("fresh run");
        s.set_fuel_total(Some(1 << 40));
        let polls = AtomicUsize::new(0);
        match reason {
            ParkReason::Requested => s.set_park_poll(Some(Box::new(move || {
                polls.fetch_add(1, Ordering::Relaxed) == 4
            }))),
            ParkReason::Deadline => s.set_deadline_with(
                Box::new(move || polls.fetch_add(1, Ordering::Relaxed) as u64),
                2,
            ),
            ParkReason::Fuel => s.set_fuel(Some(1000)),
            _ => unreachable!(),
        }
        let mut result = start(&engine, &mut s, run);
        assert_eq!(result, Progress::Parked { reason });
        s.set_park_poll(None);
        s.set_deadline(None);
        let mut parks = 0;
        while let Progress::Parked { .. } = result {
            parks += 1;
            assert!(parks < 100, "native did not advance");
            if parks == 2 {
                s = engine
                    .restore(&s.snapshot().expect("snapshot"))
                    .expect("restore");
            }
            s.set_fuel(Some(1000.max(s.fuel_wanted())));
            result = s.resume(Resume::Continue).expect("resume");
        }
        assert_eq!(result, control);
        assert_eq!(s.fuel_total(), Some(remaining), "{reason:?}");
        assert!(parks >= 3, "expected multiple native slices, got {parks}");
    }
}

#[cfg(feature = "mod-re")]
#[test]
fn groupref_saves_both_utf8_cursors_and_can_backtrack() {
    // Kelvin sign and k fold together but have different encoded widths.
    across_parks(
        r"
import re
p = re.compile(r'(?i)(\u212a{500000})(?:\1X|\1Y)')
subject = '\u212a' * 500000 + 'k' * 500000 + 'Y'
",
        r"
m = p.fullmatch(subject)
assert m.span() == (0, 1000001) and m.span(1) == (0, 500000)
assert m.lastindex == 1
m.regs
",
    );
}

#[cfg(feature = "mod-re")]
#[test]
fn literal_search_resumes_at_a_character_boundary() {
    across_parks(
        r"
import re
p = re.compile('🐍')
subject = '界' * 500000 + '🐍'
",
        r"
assert p.search(subject).span() == (500000, 500001)
assert p.search(subject, 0, 500000) is None
p.search(subject).span()
",
    );
}

#[cfg(feature = "mod-random")]
#[test]
fn large_seed_streams_without_a_second_copy() {
    let (engine, mut s) = session(12 << 20);
    assert_eq!(
        start(
            &engine,
            &mut s,
            r"import random
key = b'x' * (7 << 20)
st = random._mt_new()
random._mt_seed(st, key)
assert random._mt_bits(st, 32) == 3399125723"
        ),
        Progress::Complete(None)
    );
    let result = start(&engine, &mut s, "random.seed(key)");
    assert!(
        matches!(&result, Progress::Error(e) if e.type_name == "MemoryError"),
        "{result:?}"
    );
}

#[cfg(feature = "mod-os")]
#[test]
fn urandom_rejects_sizes_beyond_the_object_limit() {
    let (engine, mut s) = session(8 << 20);
    let result = start(&engine, &mut s, "import os\nos.urandom(1 << 40)");
    assert!(
        matches!(&result, Progress::Error(e) if e.type_name == "MemoryError"),
        "{result:?}"
    );
}

#[cfg(feature = "mod-os")]
#[test]
fn missing_entropy_is_reported_before_destination_allocation() {
    let (engine, mut s) = session(1 << 20);
    s.set_entropy(None);
    let result = start(&engine, &mut s, "import os\nos.urandom(1 << 20)");
    assert!(
        matches!(&result, Progress::Error(e) if e.type_name == "RuntimeError"
            && e.message.starts_with("this sandbox has no source of randomness")),
        "{result:?}"
    );
}

#[cfg(feature = "mod-os")]
#[test]
fn entropy_is_only_consumed_after_destination_allocation() {
    let (engine, mut s) = session(12 << 20);
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    s.set_entropy(Some(Box::new(move |buf| {
        counter.fetch_add(1, Ordering::Relaxed);
        buf.fill(42);
    })));
    let result = start(&engine, &mut s, "import os\nos.urandom(12 << 20)");
    assert!(
        matches!(&result, Progress::Error(e) if e.type_name == "MemoryError"),
        "{result:?}"
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(
        start(&engine, &mut s, "assert os.urandom(8 << 20)[-1] == 42"),
        Progress::Complete(None)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[cfg(feature = "mod-random")]
#[test]
fn seed_poll_commits_the_same_draw_as_cpython() {
    // CPython 3.14.11: Random(int.from_bytes(key, 'little')).getrandbits(32).
    across_parks(
        "import random\nkey = b'foo!' * (1 << 20)\nst = random._mt_new()",
        "random._mt_seed(st, key)\nx = random._mt_bits(st, 32)\nassert x == 1522216163\nx",
    );
}

#[cfg(feature = "mod-random")]
#[test]
fn cancelled_seed_preserves_generator_and_padding_is_ignored() {
    let (engine, mut s) = session(16 << 20);
    assert_eq!(
        start(
            &engine,
            &mut s,
            r"import random
st = random._mt_new()
old = random._mt_getstate(st)
key = b'x' * (4 << 20)"
        ),
        Progress::Complete(None)
    );
    s.set_fuel_total(Some(1 << 40));
    s.set_fuel(Some(15000));
    assert_eq!(
        start(&engine, &mut s, "random._mt_seed(st, key)"),
        Progress::Parked {
            reason: ParkReason::Fuel
        }
    );
    // Two windows fit before this park, not the whole million-word mix.
    let spent = (1 << 40) - s.fuel_total().expect("total");
    assert!((15000..30000).contains(&spent), "{spent}");
    assert!(s.cancel());
    s.set_fuel(None);
    assert_eq!(
        start(
            &engine,
            &mut s,
            r"assert random._mt_getstate(st) == old
random._mt_seed(st, b'foo' + b'\0' * (1 << 20))
assert random._mt_bits(st, 32) == random.Random(0x6f6f66).getrandbits(32)
random._mt_seed(st, b'abc1' * 65536 + b'\x05')
assert random._mt_bits(st, 32) == 4176562237"
        ),
        Progress::Complete(None)
    );
}

#[cfg(feature = "mod-re")]
#[test]
fn nested_spans_and_long_repeat_backtracking_resume() {
    across_parks(
        r"import re
p = re.compile('(' * 100 + '.+' + ')' * 100)
s = '界' * 1000000
back = re.compile('.*X')
with_x = 'X' + s
behind = re.compile('(?<=(界{500000}))界')",
        r"m = p.fullmatch(s)
assert m.regs == ((0,1000000),) * 101
assert back.match(s) is None
assert back.match(with_x).span() == (0,1)
assert behind.match(s, 500000).regs == ((500000,500001), (0,500000))
m.span(100)",
    );
}
