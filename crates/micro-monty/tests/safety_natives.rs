//! Resource admission and interruption at guest-callable native boundaries.
#![allow(clippy::expect_used, reason = "tests")]

use micro_monty::{Engine, EngineConfig, Limits, ParkReason, Progress, Resume, Session};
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

fn across_parks(setup: &str, run: &str) {
    let (engine, mut s) = session(32 << 20);
    assert_eq!(start(&engine, &mut s, setup), Progress::Complete(None));
    for reason in [
        ParkReason::Requested,
        ParkReason::Deadline,
        ParkReason::Fuel,
    ] {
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
            assert!(parks < 100, "matcher did not advance");
            if parks == 2 {
                s = engine
                    .restore(&s.snapshot().expect("snapshot"))
                    .expect("restore");
            }
            s.set_fuel(Some(1000.max(s.fuel_wanted())));
            result = s.resume(Resume::Continue).expect("resume");
        }
        assert_eq!(result, Progress::Complete(None));
        assert!(parks >= 3, "expected multiple native slices, got {parks}");
    }
}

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
",
    );
}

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
",
    );
}

#[test]
fn large_seed_must_fit_alongside_the_key() {
    let (engine, mut s) = session(12 << 20);
    assert_eq!(
        start(&engine, &mut s, "import random\nkey = b'x' * (7 << 20)"),
        Progress::Complete(None)
    );
    for call in ["random._mt_seed(random._mt_new(), key)", "random.seed(key)"] {
        let result = start(&engine, &mut s, call);
        assert!(
            matches!(&result, Progress::Error(e) if e.type_name == "MemoryError"),
            "{result:?}"
        );
    }
}

#[test]
fn urandom_rejects_sizes_beyond_the_object_limit() {
    let (engine, mut s) = session(8 << 20);
    let result = start(&engine, &mut s, "import os\nos.urandom(1 << 40)");
    assert!(
        matches!(&result, Progress::Error(e) if e.type_name == "MemoryError"),
        "{result:?}"
    );
}

#[test]
fn entropy_is_not_consumed_for_an_unaffordable_copy() {
    let (engine, mut s) = session(12 << 20);
    s.set_entropy(Some(Box::new(|buf| {
        assert_eq!(buf.len(), 2 << 20);
        buf.fill(42);
    })));
    assert_eq!(
        start(
            &engine,
            &mut s,
            "import os\nassert os.urandom(2 << 20)[-1] == 42"
        ),
        Progress::Complete(None)
    );
    let result = start(&engine, &mut s, "os.urandom(8 << 20)");
    assert!(
        matches!(&result, Progress::Error(e) if e.type_name == "MemoryError"),
        "{result:?}"
    );
}

#[test]
fn seed_poll_commits_the_same_draw_as_cpython() {
    let (engine, mut s) = session(12 << 20);
    assert_eq!(
        start(
            &engine,
            &mut s,
            "import random\nkey = b'foo!' * 200000\nst = random._mt_new()"
        ),
        Progress::Complete(None)
    );
    let polls = AtomicUsize::new(0);
    s.set_park_poll(Some(Box::new(move || {
        polls.fetch_add(1, Ordering::Relaxed) == 4
    })));
    // CPython 3.14: Random(int.from_bytes(key, 'little')).getrandbits(32).
    let result = start(
        &engine,
        &mut s,
        "random._mt_seed(st, key)\nassert random._mt_bits(st, 32) == 3135417364",
    );
    assert_eq!(
        result,
        Progress::Parked {
            reason: ParkReason::Requested
        }
    );
    assert_eq!(
        s.resume(Resume::Continue).expect("resume"),
        Progress::Complete(None)
    );
}
