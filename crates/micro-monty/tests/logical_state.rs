//! End-to-end tests for build-independent idle logical state snapshots
//! (`Session::export_state` / `Session::import_state`, format `MMSTATE\0\x01`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::needless_raw_string_hashes,
    reason = "tests"
)]

use micro_monty::{
    Engine, EngineConfig, HostModule, Limits, Progress, Resume, Session, StateError, StatePolicy,
};

fn run_ok(engine: &Engine, session: &mut Session, src: &str) -> String {
    let code = engine.compile(src, "test.py").unwrap();
    match session.start(&code) {
        Progress::Complete(Some(c)) => c.repr,
        Progress::Complete(None) => String::new(),
        other => panic!("expected Complete, got {other:?}"),
    }
}

fn new_session(memory: u64) -> (Engine, Session) {
    let engine =
        Engine::new(EngineConfig::default().with_limits(Limits::default().with_memory(memory)));
    let session = Session::new(&engine).unwrap();
    (engine, session)
}

#[test]
fn round_trip_all_primitives_and_containers() {
    let (e1, mut s1) = new_session(64 << 20);
    run_ok(
        &e1,
        &mut s1,
        r#"
import math

v_none = None
v_true = True
v_false = False
v_int_zero = 0
v_int_pos = 42
v_int_neg = -999999999999
v_i64_min = -(1 << 63)
v_i64_max = (1 << 63) - 1
v_big_pos = 10 ** 5000 + 123456789
v_big_neg = -(1 << 300) - 7
v_float = 3.141592653589793
v_neg_zero = -0.0
v_pos_inf = float('inf')
v_neg_inf = float('-inf')
v_nan = float('nan')
v_str_ascii = 'hello, world!'
v_str_uni = 'café 🚀 日本語 αβγ'
v_bytes = b'\x00\x01\xffhello'
v_ba = bytearray(b'mutable-bytes')
v_range_pos = range(1, 20, 3)
v_range_neg = range(100, -50, -7)
v_slice = slice(1, 10, 2)
v_slice_none = slice(None, -1, None)
v_list = [1, 'two', [3, 4], None]
v_tuple = (1, 'a', (True, False))
v_dict = {
    'z': 1,
    'a': 2,
    42: 'int-key',
    (1, 2): 'tuple-key',
    frozenset([10, 20]): 'fset-key',
    True: 'bool-key',
    b'k': 'bytes-key',
}
v_set = {1, 2, 'three', (4, 5)}
v_fset = frozenset([10, 'x', (1, 2)])
"#,
    );

    let exported = s1.export_state(StatePolicy::Strict, 16 << 20);
    // `math` module is in globals -> Strict rejects it!
    assert!(matches!(
        exported,
        Err(StateError::Unsupported { ref name, .. }) if name == "math"
    ));

    let exported = s1.export_state(StatePolicy::Skip, 16 << 20).unwrap();
    assert_eq!(&exported.bytes[..9], b"MMSTATE\0\x01");
    assert_eq!(exported.skipped.len(), 1);
    assert_eq!(exported.skipped[0].0, "math");

    // Import into a brand new Engine + Session.
    let (e2, mut s2) = new_session(64 << 20);
    s2.import_state(&exported.bytes).unwrap();

    let check = run_ok(
        &e2,
        &mut s2,
        r#"
import math
assert v_none is None
assert v_true is True
assert v_false is False
assert v_int_zero == 0 and type(v_int_zero) is int
assert v_int_pos == 42
assert v_int_neg == -999999999999
assert v_i64_min == -(1 << 63)
assert v_i64_max == (1 << 63) - 1
assert v_big_pos == 10 ** 5000 + 123456789
assert v_big_neg == -(1 << 300) - 7
assert v_float == 3.141592653589793
assert math.copysign(1.0, v_neg_zero) == -1.0
assert math.isinf(v_pos_inf) and v_pos_inf > 0
assert math.isinf(v_neg_inf) and v_neg_inf < 0
assert math.isnan(v_nan)
assert v_str_ascii == 'hello, world!'
assert v_str_uni == 'café 🚀 日本語 αβγ'
assert v_bytes == b'\x00\x01\xffhello' and type(v_bytes) is bytes
assert v_ba == bytearray(b'mutable-bytes') and type(v_ba) is bytearray
assert v_range_pos == range(1, 20, 3) and list(v_range_pos) == [1, 4, 7, 10, 13, 16, 19]
assert v_range_neg == range(100, -50, -7)
assert v_slice == slice(1, 10, 2)
assert v_slice_none == slice(None, -1, None)
assert v_list == [1, 'two', [3, 4], None]
assert v_tuple == (1, 'a', (True, False))
assert list(v_dict.keys()) == ['z', 'a', 42, (1, 2), frozenset([10, 20]), True, b'k']
assert v_dict['z'] == 1 and v_dict[(1, 2)] == 'tuple-key' and v_dict[frozenset([10, 20])] == 'fset-key'
assert v_set == {1, 2, 'three', (4, 5)} and type(v_set) is set
assert v_fset == frozenset([10, 'x', (1, 2)]) and type(v_fset) is frozenset
'OK'
"#,
    );
    assert_eq!(check, "'OK'");
}

#[cfg(all(feature = "mod-datetime", feature = "mod-decimal"))]
#[test]
fn round_trip_datetime_and_decimal_without_polluting_globals() {
    let (e1, mut s1) = new_session(64 << 20);
    run_ok(
        &e1,
        &mut s1,
        r#"
from datetime import date, time, datetime, timedelta, timezone
from decimal import Decimal

tz_utc = timezone.utc
tz_plus = timezone(timedelta(hours=5, minutes=30), 'IST')
tz_anon = timezone(timedelta(hours=-4))
td = timedelta(days=-3, seconds=4567, microseconds=890123)
d = date(2026, 12, 6)
t_naive = time(14, 30, 15, 123456)
t_aware = time(23, 59, 59, 999999, tzinfo=tz_plus, fold=1)
dt_naive = datetime(2026, 12, 6, 10, 20, 30, 400500)
dt_utc = datetime(2026, 12, 6, 10, 20, 30, 0, tzinfo=tz_utc)
dt_aware = datetime(2026, 12, 6, 10, 20, 30, 500, tzinfo=tz_plus, fold=1)
dt_anon = datetime(2026, 12, 6, 1, 2, 3, tzinfo=tz_anon)

dec_fin = Decimal('-12345678901234567890.00450')
dec_neg_zero = Decimal('-0.00')
dec_big_exp = Decimal('1.23E+999999999999999999999')
dec_inf = Decimal('Infinity')
dec_ninf = Decimal('-Infinity')
dec_nan = Decimal('NaN')
dec_snan = Decimal('sNaN')

# Custom __hash__ stdlib types as dict keys and set/frozenset elements!
custom_dict = {
    d: 'date-val',
    dt_utc: 'dt-val',
    dec_fin: 'dec-val',
    'plain': 99,
}
custom_set = {d, dt_utc, dec_fin}
custom_fset = frozenset([d, td, dec_fin])

# Clean imported symbols so Strict mode exports cleanly!
del date, time, datetime, timedelta, timezone, Decimal
"#,
    );

    let exported = s1.export_state(StatePolicy::Strict, 16 << 20).unwrap();
    assert_eq!(exported.skipped, Vec::<(String, String)>::new());

    // Import into a completely fresh session with GC stress enabled (exercises
    // GC rooting of `vals` during slow custom-__hash__ Python inserts!).
    let (e2, mut s2) = new_session(64 << 20);
    s2.set_gc_stress(true);
    s2.import_state(&exported.bytes).unwrap();
    s2.set_gc_stress(false);

    // Ensure importing did NOT pollute `__main__` globals with `datetime`,
    // `decimal`, or the internal `__mm_st` helper slot!
    let check_clean = run_ok(
        &e2,
        &mut s2,
        "'datetime' not in globals() and 'decimal' not in globals() and '__mm_st' not in globals()",
    );
    assert_eq!(check_clean, "True");

    let check = run_ok(
        &e2,
        &mut s2,
        r#"
from datetime import date, time, datetime, timedelta, timezone
from decimal import Decimal

assert tz_utc is timezone.utc
assert dt_utc.tzinfo is timezone.utc
assert tz_plus == timezone(timedelta(hours=5, minutes=30), 'IST')
assert tz_plus.tzname(None) == 'IST'
assert dt_aware.tzinfo is tz_plus
assert t_aware.tzinfo is tz_plus
assert tz_anon == timezone(timedelta(hours=-4))
assert td == timedelta(days=-3, seconds=4567, microseconds=890123)
assert d == date(2026, 12, 6)
assert t_naive == time(14, 30, 15, 123456) and t_naive.tzinfo is None
assert t_aware == time(23, 59, 59, 999999, tzinfo=tz_plus, fold=1) and t_aware.fold == 1
assert dt_naive == datetime(2026, 12, 6, 10, 20, 30, 400500) and dt_naive.tzinfo is None
assert dt_utc == datetime(2026, 12, 6, 10, 20, 30, 0, tzinfo=timezone.utc)
assert dt_aware == datetime(2026, 12, 6, 10, 20, 30, 500, tzinfo=tz_plus, fold=1) and dt_aware.fold == 1
assert dt_anon.tzinfo is tz_anon

assert str(dec_fin) == '-12345678901234567890.00450'
assert str(dec_neg_zero) == '-0.00'
assert str(dec_big_exp) == '1.23E+999999999999999999999'
assert dec_inf.is_infinite() and not dec_inf.is_signed()
assert dec_ninf.is_infinite() and dec_ninf.is_signed()
assert dec_nan.is_qnan()
assert dec_snan.is_snan()

assert list(custom_dict.keys()) == [d, dt_utc, dec_fin, 'plain']
assert custom_dict[d] == 'date-val'
assert custom_dict[dt_utc] == 'dt-val'
assert custom_dict[dec_fin] == 'dec-val'
assert custom_dict['plain'] == 99
assert custom_set == {d, dt_utc, dec_fin}
assert custom_fset == frozenset([d, td, dec_fin])
'OK'
"#,
    );
    assert_eq!(check, "'OK'");
}

#[test]
fn identity_sharing_and_cyclic_containers() {
    let (e1, mut s1) = new_session(64 << 20);
    run_ok(
        &e1,
        &mut s1,
        r#"
shared = [1, 2, 3]
alias = shared
distinct = [1, 2, 3]

cyc_list = []
cyc_list.append(cyc_list)

cyc_dict = {}
cyc_dict['self'] = cyc_dict

a = {'name': 'a'}
b = {'name': 'b', 'peer': a}
a['peer'] = b

tup_with_cycle = (cyc_list, shared, alias)
slice_with_cycle = slice(cyc_list, None, 1)
"#,
    );

    let exported = s1.export_state(StatePolicy::Strict, 16 << 20).unwrap();
    let (e2, mut s2) = new_session(64 << 20);
    s2.import_state(&exported.bytes).unwrap();

    let check = run_ok(
        &e2,
        &mut s2,
        r#"
assert shared is alias
assert shared == distinct and shared is not distinct
assert cyc_list[0] is cyc_list
assert cyc_dict['self'] is cyc_dict
assert a['peer'] is b and b['peer'] is a
assert tup_with_cycle[0] is cyc_list
assert tup_with_cycle[1] is shared
assert tup_with_cycle[2] is shared
assert slice_with_cycle.start is cyc_list
shared.append(4)
assert alias == [1, 2, 3, 4] and distinct == [1, 2, 3]
'OK'
"#,
    );
    assert_eq!(check, "'OK'");
}

#[test]
fn skip_vs_strict_rollback_and_host_bindings_silent() {
    let (e1, mut s1) = new_session(64 << 20);
    s1.define(&HostModule::untyped("", &["tool"])).unwrap();
    s1.define(&HostModule::untyped("myhost", &["ping"]))
        .unwrap();
    run_ok(
        &e1,
        &mut s1,
        r#"
import myhost

def fn(x):
    return x + 1

class Box:
    pass

good = [1, 2, 3]
nested_bad = {'ok': [10, 20], 'bad': fn}
inst = Box()
"#,
    );

    // Strict fails on the first unsupported global.
    let strict_err = s1.export_state(StatePolicy::Strict, 16 << 20).unwrap_err();
    assert!(matches!(strict_err, StateError::Unsupported { .. }));

    // Skip omits unsupported globals and rolls back nested_bad's partial graph,
    // while silently ignoring dunders, host builtins (`tool`), and host modules (`myhost`).
    let exp = s1.export_state(StatePolicy::Skip, 16 << 20).unwrap();
    let skipped_names: Vec<&str> = exp.skipped.iter().map(|(n, _)| n.as_str()).collect();
    assert!(skipped_names.contains(&"fn"));
    assert!(skipped_names.contains(&"Box"));
    assert!(skipped_names.contains(&"nested_bad"));
    assert!(skipped_names.contains(&"inst"));
    assert!(!skipped_names.contains(&"tool"));
    assert!(!skipped_names.contains(&"myhost"));
    assert!(!skipped_names.contains(&"__name__"));

    let (e2, mut s2) = new_session(64 << 20);
    s2.import_state(&exp.bytes).unwrap();
    assert_eq!(run_ok(&e2, &mut s2, "good"), "[1, 2, 3]");
    assert_eq!(
        run_ok(
            &e2,
            &mut s2,
            "'fn' not in globals() and 'nested_bad' not in globals() and 'inst' not in globals()"
        ),
        "True"
    );
}

#[test]
fn busy_too_large_and_corrupt_inputs() {
    let (e1, mut s1) = new_session(64 << 20);
    s1.define(&HostModule::untyped("", &["ask"])).unwrap();
    run_ok(&e1, &mut s1, "x = 'a' * 1024");

    // TooLarge on small max_bytes.
    assert!(matches!(
        s1.export_state(StatePolicy::Strict, 64),
        Err(StateError::TooLarge)
    ));
    let valid = s1
        .export_state(StatePolicy::Strict, 16 << 20)
        .unwrap()
        .bytes;

    // Busy while stopped at HostCall.
    let code = e1.compile("ask()", "call.py").unwrap();
    assert!(matches!(s1.start(&code), Progress::HostCall { .. }));
    assert!(matches!(
        s1.export_state(StatePolicy::Skip, 16 << 20),
        Err(StateError::Busy)
    ));
    assert!(matches!(s1.import_state(&valid), Err(StateError::Busy)));
    assert!(matches!(
        s1.resume(Resume::Value(micro_monty::HostValue::None))
            .unwrap(),
        Progress::Complete(_)
    ));

    // Corrupt / Incompatible inputs leave target session globals untouched.
    let (e2, mut s2) = new_session(64 << 20);
    run_ok(&e2, &mut s2, "sentinel = 777");

    // Bad magic
    assert!(matches!(
        s2.import_state(b"NOPE"),
        Err(StateError::Corrupt { .. })
    ));

    // Bumped format version -> Incompatible
    let mut bad_fmt = valid.clone();
    bad_fmt[9..11].copy_from_slice(&99u16.to_le_bytes());
    assert!(matches!(
        s2.import_state(&bad_fmt),
        Err(StateError::Incompatible { format: 99 })
    ));

    // Corrupted checksum
    let mut bad_crc = valid.clone();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 0xff;
    assert!(matches!(
        s2.import_state(&bad_crc),
        Err(StateError::Corrupt { .. })
    ));

    // Truncated
    assert!(matches!(
        s2.import_state(&valid[..valid.len() - 3]),
        Err(StateError::Corrupt { .. })
    ));

    // Forged cyclic Tuple (node 0 = Tuple([0])) with valid xxh64 checksum!
    let forged_cycle = forge_state(&[
        // node_count = 1
        1, 0, 0, 0, // tag::TUPLE = 12, len = 1, child = 0
        12, 1, 0, 0, 0, 0, 0, 0, 0, // root_count = 1, name = "t", id = 0
        1, 0, 0, 0, 1, 0, 0, 0, b't', 0, 0, 0, 0,
    ]);
    assert!(matches!(
        s2.import_state(&forged_cycle),
        Err(StateError::Corrupt { ref what }) if what.contains("cyclic")
    ));

    // Forged unhashable dict key (node 0 = List([]), node 1 = Dict([(0, 0)]))
    let forged_unhashable = forge_state(&[
        // node_count = 2
        2, 0, 0, 0, // node 0: List([]) -> tag::LIST = 11, len 0
        11, 0, 0, 0, 0, // node 1: Dict([(0, 0)]) -> tag::DICT = 13, len 1, k=0, v=0
        13, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // root_count = 1, name = "d", id = 1
        1, 0, 0, 0, 1, 0, 0, 0, b'd', 1, 0, 0, 0,
    ]);
    assert!(matches!(
        s2.import_state(&forged_unhashable),
        Err(StateError::Corrupt { ref what }) if what.contains("unhashable")
    ));

    // Forged Decimal("sNaN") dict key -> custom __hash__ raises TypeError -> mapped to Corrupt
    // (or Unsupported when `mod-decimal` is disabled).
    let forged_snan_key = forge_state(&[
        // node_count = 2
        2, 0, 0, 0,
        // node 0: tag::DECIMAL = 21, sign = 0, kind = 4 (SNaN), digits = "" (len 0)
        21, 0, 4, 0, 0, 0, 0, // node 1: tag::DICT = 13, len = 1, k = 0, v = 0
        13, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // root_count = 1, name = "d", id = 1
        1, 0, 0, 0, 1, 0, 0, 0, b'd', 1, 0, 0, 0,
    ]);
    if cfg!(feature = "mod-decimal") {
        assert!(matches!(
            s2.import_state(&forged_snan_key),
            Err(StateError::Corrupt { ref what }) if what.contains("unhashable")
        ));
    } else {
        assert!(matches!(
            s2.import_state(&forged_snan_key),
            Err(StateError::Unsupported { ref name, .. }) if name == "decimal"
        ));
    }

    // Forged zero-step range (tag::RANGE = 9, start=0, stop=10, step=0)
    let mut bad_range_body = vec![1, 0, 0, 0, 9];
    bad_range_body.extend_from_slice(&0i64.to_le_bytes());
    bad_range_body.extend_from_slice(&10i64.to_le_bytes());
    bad_range_body.extend_from_slice(&0i64.to_le_bytes());
    bad_range_body.extend_from_slice(&[0, 0, 0, 0]);
    let forged_range = forge_state(&bad_range_body);
    assert!(matches!(
        s2.import_state(&forged_range),
        Err(StateError::Corrupt { ref what }) if what.contains("range")
    ));

    assert_eq!(run_ok(&e2, &mut s2, "sentinel"), "777");
}

#[test]
fn bigint_import_reuses_committed_space_after_gc() {
    const LIMIT: u64 = 8 << 20;
    let (engine, mut source) = new_session(LIMIT);
    run_ok(&engine, &mut source, "x = 2**64");
    let state = source.export_state(StatePolicy::Strict, 1024).unwrap();

    let mut target = Session::new(&engine).unwrap();
    target.set_gc_stress(true);
    run_ok(&engine, &mut target, "x = 2**65\nx = None\nlen([])");
    assert!(target.gc_collections() > 0);
    // Restore at exactly the retained charge, leaving only reusable arena space.
    let image = target.snapshot().unwrap();
    let restored = engine.restore(&image).unwrap();
    let charged = LIMIT - micro_monty::test_hooks::code_state(&restored).1;
    let tight = engine.with_limits(engine.limits().with_memory(charged));
    let mut target = tight.restore(&image).unwrap();
    assert_eq!(micro_monty::test_hooks::code_state(&target).1, 0);
    target.import_state(&state.bytes).unwrap();
    assert_eq!(
        target
            .export_state(StatePolicy::Strict, 1024)
            .unwrap()
            .bytes,
        state.bytes
    );
}

#[test]
fn memory_limit_enforced_leaves_globals_unchanged() {
    let (e1, mut s1) = new_session(64 << 20);
    run_ok(&e1, &mut s1, "big = 'x' * (4 * 1024 * 1024)");
    let exp = s1.export_state(StatePolicy::Strict, 16 << 20).unwrap();

    // Tight target session (1 MiB): importing 4 MiB must fail cleanly and leave `keep` intact.
    let (e2, mut s2) = new_session(1 << 20);
    run_ok(&e2, &mut s2, "keep = 12345");
    let err = s2.import_state(&exp.bytes).unwrap_err();
    assert!(
        matches!(err, StateError::Py(ref e) if e.type_name == "MemoryError")
            || matches!(err, StateError::TooLarge),
        "expected MemoryError or TooLarge, got {err:?}"
    );
    assert_eq!(run_ok(&e2, &mut s2, "keep"), "12345");
    assert_eq!(run_ok(&e2, &mut s2, "'big' not in globals()"), "True");
}

fn put_len_bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&u32::try_from(b.len()).unwrap().to_le_bytes());
    out.extend_from_slice(b);
}

fn put_root(out: &mut Vec<u8>, name: &str, id: u32) {
    put_len_bytes(out, name.as_bytes());
    out.extend_from_slice(&id.to_le_bytes());
}

#[test]
fn tz_offset_overflow_and_bounds_rejected() {
    let (e, mut s) = new_session(64 << 20);
    let forge_tz = |days: i32, seconds: i32, micros: i32| {
        let mut body = vec![1, 0, 0, 0, 18]; // node_count = 1, tag::TIMEZONE = 18
        body.extend_from_slice(&days.to_le_bytes());
        body.extend_from_slice(&seconds.to_le_bytes());
        body.extend_from_slice(&micros.to_le_bytes());
        body.push(0); // has_name = false
        body.extend_from_slice(&1u32.to_le_bytes());
        put_root(&mut body, "tz", 0);
        forge_state(&body)
    };
    // `213_503_982 * 86_400_000_000` overflows i64; must reject cleanly without panic/wrap.
    for (d, sec, us) in [
        (213_503_982, 0, 0),
        (-213_503_982, 0, 0),
        (1, 0, 0),
        (-1, 0, 0),
        (-2, 86_399, 999_999),
    ] {
        assert!(
            matches!(
                s.import_state(&forge_tz(d, sec, us)),
                Err(StateError::Corrupt { .. })
            ),
            "expected Corrupt for ({d}, {sec}, {us})"
        );
    }
    // Boundary valid negative offset `-timedelta(days=1) + timedelta(microseconds=1)`.
    let min_valid = forge_tz(-1, 0, 1);
    if cfg!(feature = "mod-datetime") {
        s.import_state(&min_valid).unwrap();
        assert_eq!(
            run_ok(
                &e,
                &mut s,
                "from datetime import timedelta; tz.utcoffset(None) == timedelta(days=-1, microseconds=1)"
            ),
            "True"
        );
    } else {
        let _ = &e;
        assert!(matches!(
            s.import_state(&min_valid),
            Err(StateError::Unsupported { ref name, .. }) if name == "datetime"
        ));
    }
}

#[cfg(feature = "mod-datetime")]
#[test]
fn mutated_or_deleted_datetime_module_attrs_rejected_cleanly() {
    let (e1, mut s1) = new_session(64 << 20);
    run_ok(
        &e1,
        &mut s1,
        "from datetime import date, time, timezone\nd = date(2026, 12, 6)\nt = time(1, 2, 3, tzinfo=timezone.utc)\ndel date, time, timezone",
    );
    let snap = s1
        .export_state(StatePolicy::Strict, 16 << 20)
        .unwrap()
        .bytes;

    // 1. `datetime.date = 42` -> non-class rejected cleanly (no corrupt ty::INST).
    let (e2, mut s2) = new_session(64 << 20);
    run_ok(
        &e2,
        &mut s2,
        "import datetime\ndatetime.date = 42\nkeep = 1",
    );
    assert!(matches!(
        s2.import_state(&snap),
        Err(StateError::Unsupported { ref name, .. }) if name == "datetime"
    ));
    assert_eq!(
        run_ok(&e2, &mut s2, "keep == 1 and 'd' not in globals()"),
        "True"
    );

    // 2. `datetime.date = ValueError` / int subclass -> non-plain class rejected cleanly.
    let (e3, mut s3) = new_session(64 << 20);
    run_ok(
        &e3,
        &mut s3,
        "import datetime\nclass SubInt(int):\n pass\ndatetime.date = SubInt",
    );
    assert!(matches!(
        s3.import_state(&snap),
        Err(StateError::Unsupported { ref name, .. }) if name == "datetime"
    ));
    run_ok(&e3, &mut s3, "datetime.date = ValueError");
    assert!(matches!(
        s3.import_state(&snap),
        Err(StateError::Unsupported { ref name, .. }) if name == "datetime"
    ));

    // 3. `del datetime.timezone` -> rejected on import, AND on export never matches
    // `None == None` when a `time`'s `_tzinfo` is non-user-class (e.g. `42`).
    let (e4, mut s4) = new_session(64 << 20);
    run_ok(
        &e4,
        &mut s4,
        "import datetime\nbad_t = datetime.time(1, 2, 3)\nobject.__setattr__(bad_t, '_tzinfo', 42)\ndel datetime.timezone\ndel datetime",
    );
    assert!(matches!(
        s4.export_state(StatePolicy::Strict, 16 << 20),
        Err(StateError::Unsupported { ref name, .. }) if name == "bad_t"
    ));
    assert!(matches!(
        s4.import_state(&snap),
        Err(StateError::Unsupported { ref name, .. }) if name == "datetime"
    ));

    // 4. `datetime.timezone.utc = 999` -> UTC falls back to constructing a real timezone.
    let (e5, mut s5) = new_session(64 << 20);
    run_ok(&e5, &mut s5, "import datetime\ndatetime.timezone.utc = 999");
    s5.import_state(&snap).unwrap();
    assert_eq!(
        run_ok(
            &e5,
            &mut s5,
            "type(t.tzinfo) is datetime.timezone and t.tzinfo.utcoffset(None) == datetime.timedelta(0)"
        ),
        "True"
    );
}

#[cfg(feature = "mod-datetime")]
#[test]
fn slow_insert_immune_to_shadowed_any_and_bounded_fuel() {
    let (e1, mut s1) = new_session(64 << 20);
    run_ok(
        &e1,
        &mut s1,
        r#"
from datetime import date
d1 = date(2026, 1, 1)
d2 = date(2026, 12, 6)
dd = {d1: 'jan', d2: 'dec'}
ss = {d1, d2}
fs = frozenset([d1, d2])
del date, d1, d2
"#,
    );
    let snap = s1
        .export_state(StatePolicy::Strict, 16 << 20)
        .unwrap()
        .bytes;

    // Shadow `any = lambda it: False` and `__import__ = lambda *a, **kw: 1 / 0` ->
    // `ensure_stdlib_loaded` and slow inserts must both succeed!
    let (e2, mut s2) = new_session(64 << 20);
    run_ok(
        &e2,
        &mut s2,
        "__import__ = lambda *a, **kw: 1 / 0\nany = lambda it: False",
    );
    s2.import_state(&snap).unwrap();
    assert_eq!(
        run_ok(
            &e2,
            &mut s2,
            "from datetime import date\nlen(dd) == 2 and dd[date(2026, 1, 1)] == 'jan' and len(ss) == 2 and len(fs) == 2 and any([True]) is False"
        ),
        "True"
    );

    // Shadow `any = 42` -> still succeeds without looking up `any`!
    let (e3, mut s3) = new_session(64 << 20);
    run_ok(&e3, &mut s3, "any = 42");
    s3.import_state(&snap).unwrap();
    assert_eq!(
        run_ok(&e3, &mut s3, "len(dd) == 2 and len(ss) == 2 and any == 42"),
        "True"
    );

    // Monkeypatched `date.__hash__` infinite loop must stop under bounded fuel, not hang.
    let (e4, mut s4) = new_session(64 << 20);
    run_ok(
        &e4,
        &mut s4,
        "import datetime\ndef spin(self):\n while True:\n  pass\ndatetime.date.__hash__ = spin\ndel spin",
    );
    s4.set_fuel(Some(5_000));
    assert!(matches!(
        s4.import_state(&snap),
        Err(StateError::Corrupt { ref what }) if what.contains("fuel")
    ));
    s4.set_fuel(None);
    assert_eq!(
        run_ok(
            &e4,
            &mut s4,
            "'dd' not in globals() and '__mm_st' not in globals()"
        ),
        "True"
    );
}

#[test]
fn hashable_slice_keys_round_trip_and_unhashable_slice_rejected() {
    let (e1, mut s1) = new_session(64 << 20);
    run_ok(
        &e1,
        &mut s1,
        r#"
k1 = slice(1, 2)
k2 = slice(None, (3, 4), slice(5, 6))
d = {k1: 'a', k2: 'b'}
s = {k1, k2}
fs = frozenset([k1, k2])
"#,
    );
    let snap = s1
        .export_state(StatePolicy::Strict, 16 << 20)
        .unwrap()
        .bytes;

    let (e2, mut s2) = new_session(64 << 20);
    s2.import_state(&snap).unwrap();
    assert_eq!(
        run_ok(
            &e2,
            &mut s2,
            "d[slice(1, 2)] == 'a' and d[slice(None, (3, 4), slice(5, 6))] == 'b' and slice(1, 2) in s and slice(1, 2) in fs"
        ),
        "True"
    );

    // Forged unhashable `slice([], 1, 2)` dict key must be rejected as Corrupt (unhashable).
    let mut body = Vec::new();
    body.extend_from_slice(&5u32.to_le_bytes()); // 5 nodes
    body.extend_from_slice(&[11, 0, 0, 0, 0]); // node 0: List([])
    body.push(3); // node 1: Int(1)
    body.extend_from_slice(&1i64.to_le_bytes());
    body.push(3); // node 2: Int(2)
    body.extend_from_slice(&2i64.to_le_bytes());
    body.push(10); // node 3: Slice(0, 1, 2)
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&1u32.to_le_bytes());
    body.extend_from_slice(&2u32.to_le_bytes());
    body.push(13); // node 4: Dict([(3, 1)])
    body.extend_from_slice(&1u32.to_le_bytes());
    body.extend_from_slice(&3u32.to_le_bytes());
    body.extend_from_slice(&1u32.to_le_bytes());
    body.extend_from_slice(&1u32.to_le_bytes()); // root_count = 1
    body.extend_from_slice(&1u32.to_le_bytes());
    body.push(b'd');
    body.extend_from_slice(&4u32.to_le_bytes());
    let forged = forge_state(&body);
    assert!(matches!(
        s2.import_state(&forged),
        Err(StateError::Corrupt { ref what }) if what.contains("unhashable")
    ));
}

#[test]
fn graph_validation_budgets_the_active_path() {
    const LIMIT: usize = 1 << 20;
    let (_, mut session) = new_session(LIMIT as u64);
    // A chain ending in a bytes leaf. Its reconstruction table fits, but
    // validation needs a color and a pair of DFS cursors per node.
    let count = 900u32;
    let mut body = count.to_le_bytes().to_vec();
    for child in 1..count {
        body.push(12); // TUPLE
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&child.to_le_bytes());
    }
    body.push(7); // BYTES
    let node = size_of::<(u8, &[u8])>() + size_of::<mm_core::Value>();
    let tuple = size_of::<u32>() + size_of::<mm_core::Value>();
    let payload = LIMIT - count as usize * node - (count as usize - 1) * tuple;
    put_len_bytes(&mut body, &vec![0; payload]);
    body.extend_from_slice(&0u32.to_le_bytes());
    assert!(matches!(
        session.import_state(&forge_state(&body)),
        Err(StateError::TooLarge)
    ));
}

#[test]
fn none_flood_exceeds_decode_budget_before_reconstruction() {
    const LIMIT: usize = 1 << 20;
    let (_, mut session) = new_session(LIMIT as u64);
    let per_node = size_of::<(u8, &[u8])>() + size_of::<mm_core::Value>();
    let flood = |count: usize| {
        let mut body = u32::try_from(count).unwrap().to_le_bytes().to_vec();
        body.resize(body.len() + count, 0); // tag::NONE
        body.extend_from_slice(&0u32.to_le_bytes()); // no roots
        forge_state(&body)
    };
    let fits = LIMIT / per_node;
    session.import_state(&flood(fits)).unwrap();
    assert!(matches!(
        session.import_state(&flood(fits + 1)),
        Err(StateError::TooLarge)
    ));
}

#[cfg(feature = "mod-datetime")]
#[test]
fn reset_discards_modules_and_heap_after_failed_import() {
    const LIMIT: u32 = 4 << 20;
    let (engine, mut session) = new_session(u64::from(LIMIT));
    let mut fresh = Session::new(&engine).unwrap();
    let initial = micro_monty::test_hooks::code_state(&fresh);
    // The graph fits the scan budget, but after loading datetime the
    // magnitude cannot fit in the remaining guest heap.
    let mut body = vec![2, 0, 0, 0, 17]; // two nodes, tag::DATE
    body.extend_from_slice(&2026u16.to_le_bytes());
    body.extend_from_slice(&[1, 1, 4, 0]); // Jan 1, tag::BIGINT, positive
    let len = LIMIT - 1024;
    body.extend_from_slice(&len.to_le_bytes());
    body.resize(body.len() + len as usize, 0xff);
    body.extend_from_slice(&2u32.to_le_bytes());
    put_root(&mut body, "date", 0);
    put_root(&mut body, "big", 1);
    assert!(
        matches!(session.import_state(&forge_state(&body)), Err(StateError::Py(e)) if e.type_name == "MemoryError")
    );
    assert!(micro_monty::test_hooks::code_state(&session).0 > initial.0);
    session.reset().unwrap();
    assert_eq!(micro_monty::test_hooks::code_state(&session), initial);
    assert!(session.snapshot().unwrap() == fresh.snapshot().unwrap());
}

#[test]
fn unnormalized_decimal_and_oversized_payload_rejected() {
    let (_e, mut s) = new_session(1 << 20);
    let forge_dec = |kind: u8, digits: &[u8], tail: &[u8]| {
        let mut body = vec![1, 0, 0, 0, 21, 0, kind];
        put_len_bytes(&mut body, digits);
        body.extend_from_slice(tail);
        body.extend_from_slice(&1u32.to_le_bytes());
        put_root(&mut body, "x", 0);
        forge_state(&body)
    };
    // Finite Decimal "005" and "00" (leading zeros) -> Corrupt.
    let zero_exp = 0i64.to_le_bytes();
    assert!(matches!(
        s.import_state(&forge_dec(0, b"005", &zero_exp)),
        Err(StateError::Corrupt { .. })
    ));
    assert!(matches!(
        s.import_state(&forge_dec(0, b"00", &zero_exp)),
        Err(StateError::Corrupt { .. })
    ));
    // NaN / sNaN with leading-zero payload "05" or "0" -> Corrupt.
    assert!(matches!(
        s.import_state(&forge_dec(3, b"05", &[])),
        Err(StateError::Corrupt { .. })
    ));
    assert!(matches!(
        s.import_state(&forge_dec(4, b"0", &[])),
        Err(StateError::Corrupt { .. })
    ));

    // Individual STR and BIGINT payloads > memory_limit (1 MiB) -> TooLarge (rejected in scan_one).
    let big_len = (1u32 << 20) + 64;
    let mut big_body = Vec::with_capacity(big_len as usize + 32);
    big_body.extend_from_slice(&1u32.to_le_bytes());
    big_body.push(6); // tag::STR
    big_body.extend_from_slice(&big_len.to_le_bytes());
    big_body.resize(big_body.len() + big_len as usize, b'a');
    big_body.extend_from_slice(&1u32.to_le_bytes());
    put_root(&mut big_body, "s", 0);
    assert!(matches!(
        s.import_state(&forge_state(&big_body)),
        Err(StateError::TooLarge)
    ));

    let mut big_int_body = Vec::with_capacity(big_len as usize + 32);
    big_int_body.extend_from_slice(&1u32.to_le_bytes());
    big_int_body.push(4); // tag::BIGINT
    big_int_body.push(0); // neg = false
    big_int_body.extend_from_slice(&big_len.to_le_bytes());
    big_int_body.resize(big_int_body.len() + big_len as usize, 0xff);
    big_int_body.extend_from_slice(&1u32.to_le_bytes());
    put_root(&mut big_int_body, "n", 0);
    assert!(matches!(
        s.import_state(&forge_state(&big_int_body)),
        Err(StateError::TooLarge)
    ));
}

#[test]
fn pass4_rollback_deletes_non_interned_globals() {
    // Pre-fill `globals` to ~8182 entries (cap 8192, leaving ~10 free slots before
    // a ~512 KiB large-object resize to 16384), restore with ~64 KiB headroom so
    // Pass 4 allocates all 33 key strings and inserts `existing_keep` + several
    // non-interned keys before hitting MemoryError on the resize. Rollback must
    // delete every newly inserted non-interned global and restore `existing_keep`.
    let mut pre_body = vec![2, 0, 0, 0, 0, 3]; // node 0: None, node 1: Int(777)
    pre_body.extend_from_slice(&777i64.to_le_bytes());
    pre_body.extend_from_slice(&8176u32.to_le_bytes());
    put_root(&mut pre_body, "existing_keep", 1);
    for i in 0..8175u32 {
        put_root(&mut pre_body, &format!("pre_fill_{i}"), 0);
    }
    let (_e_big, mut s_big) = new_session(64 << 20);
    s_big.import_state(&forge_state(&pre_body)).unwrap();
    let pre_img = s_big.snapshot().unwrap();

    // Find the tightest memory limit at which `pre_img` restores.
    let (mut lo, mut hi) = (0u64, 8u64 << 20);
    while lo + 1 < hi {
        let mid = u64::midpoint(lo, hi);
        let e =
            Engine::new(EngineConfig::default().with_limits(Limits::default().with_memory(mid)));
        if e.restore(&pre_img).is_ok() {
            hi = mid;
        } else {
            lo = mid;
        }
    }

    let mut body = vec![1, 0, 0, 0, 0]; // 1 node: tag::NONE
    let new_names: Vec<String> = (0..32)
        .map(|i| format!("rollback_non_interned_key_{i:02}"))
        .collect();
    body.extend_from_slice(&u32::try_from(1 + new_names.len()).unwrap().to_le_bytes());
    put_root(&mut body, "existing_keep", 0);
    for name in &new_names {
        put_root(&mut body, name, 0);
    }
    let snap = forge_state(&body);

    // 64 KiB headroom: easily fits all 33 key strings (~2 KiB) and initial inserts
    // into remaining free slots of the 8192-entry globals dict, then fails mid-Pass-4
    // on the ~512 KiB resize to 16384.
    let e_tight = Engine::new(
        EngineConfig::default().with_limits(Limits::default().with_memory(hi + 65_536)),
    );
    // Sanity check: importing just the first 2 roots fits in the remaining slots,
    // proving the 33-root import reaches `applied >= 2` before failing.
    let mut small_body = vec![1, 0, 0, 0, 0, 2, 0, 0, 0];
    put_root(&mut small_body, "existing_keep", 0);
    put_root(&mut small_body, &new_names[0], 0);
    let mut s_probe = e_tight.restore(&pre_img).unwrap();
    s_probe.import_state(&forge_state(&small_body)).unwrap();

    let mut s_tight = e_tight.restore(&pre_img).unwrap();
    let err = s_tight.import_state(&snap).unwrap_err();
    assert!(
        matches!(err, StateError::Py(ref exc) if exc.type_name == "MemoryError"),
        "expected MemoryError in Pass 4, got {err:?}"
    );
    // Export `s_tight`'s globals (zero guest heap alloc) into a roomy session to verify
    // `existing_keep` was restored and zero non-interned rollback keys leaked.
    let exported_after = s_tight
        .export_state(StatePolicy::Strict, 16 << 20)
        .unwrap()
        .bytes;
    let (e_check, mut s_check) = new_session(64 << 20);
    s_check.import_state(&exported_after).unwrap();
    assert_eq!(
        run_ok(
            &e_check,
            &mut s_check,
            "existing_keep == 777 and all(('rollback_non_interned_key_' + f'{i:02}') not in globals() for i in range(32))"
        ),
        "True"
    );
}

#[cfg(feature = "mod-datetime")]
#[test]
fn run_internal_py_preserves_preexisting_non_interned_globals() {
    // `run_internal_py` preserves pre-existing non-interned `__mm_st` and `datetime`
    // globals (inserted via an earlier `import_state`, never interned in `s2`) even under
    // `gc_stress(true)`.
    let (e1, mut s1) = new_session(64 << 20);
    run_ok(
        &e1,
        &mut s1,
        "from datetime import date\nd = {date(2026, 12, 6): 1}\ndel date",
    );
    let dt_snap = s1
        .export_state(StatePolicy::Strict, 16 << 20)
        .unwrap()
        .bytes;

    // Build a snapshot exporting `__mm_st = [10, 20, 30]` and `datetime = [40, 50]`.
    let mut seed_body = Vec::new();
    seed_body.extend_from_slice(&7u32.to_le_bytes()); // 7 nodes
    for n in [10i64, 20, 30, 40, 50] {
        seed_body.push(3); // tag::INT
        seed_body.extend_from_slice(&n.to_le_bytes());
    }
    seed_body.push(11); // node 5: List([0, 1, 2])
    seed_body.extend_from_slice(&3u32.to_le_bytes());
    for id in 0u32..3 {
        seed_body.extend_from_slice(&id.to_le_bytes());
    }
    seed_body.push(11); // node 6: List([3, 4])
    seed_body.extend_from_slice(&2u32.to_le_bytes());
    for id in 3u32..5 {
        seed_body.extend_from_slice(&id.to_le_bytes());
    }
    seed_body.extend_from_slice(&2u32.to_le_bytes());
    put_root(&mut seed_body, "__mm_st", 5);
    put_root(&mut seed_body, "datetime", 6);
    let seed_snap = forge_state(&seed_body);

    let (e2, mut s2) = new_session(64 << 20);
    // Inserts non-interned `__mm_st` and `datetime` keys into `s2` globals.
    s2.import_state(&seed_snap).unwrap();
    s2.set_gc_stress(true);
    s2.import_state(&dt_snap).unwrap();
    s2.set_gc_stress(false);
    assert_eq!(
        run_ok(
            &e2,
            &mut s2,
            "__mm_st == [10, 20, 30] and datetime == [40, 50] and len(d) == 1"
        ),
        "True"
    );
}

/// Helper: wraps `body` with `MMSTATE\0\x01`, format=1, and valid trailing xxh64 checksum.
fn forge_state(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + 2 + body.len() + 8);
    out.extend_from_slice(b"MMSTATE\0\x01");
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(body);
    let crc = xxh64(&out, 0);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

fn xxh64(data: &[u8], seed: u64) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    const P4: u64 = 0x85EB_CA77_C2B2_AE63;
    const P5: u64 = 0x27D4_EB2F_1656_67C5;
    let round = |acc: u64, lane: u64| {
        acc.wrapping_add(lane.wrapping_mul(P2))
            .rotate_left(31)
            .wrapping_mul(P1)
    };
    let merge = |mut acc: u64, val: u64| {
        acc ^= round(0, val);
        acc.wrapping_mul(P1).wrapping_add(P4)
    };
    let mut i = 0usize;
    let mut h = if data.len() >= 32 {
        let mut v1 = seed.wrapping_add(P1).wrapping_add(P2);
        let mut v2 = seed.wrapping_add(P2);
        let mut v3 = seed;
        let mut v4 = seed.wrapping_sub(P1);
        while i + 32 <= data.len() {
            v1 = round(v1, u64::from_le_bytes(data[i..i + 8].try_into().unwrap()));
            v2 = round(
                v2,
                u64::from_le_bytes(data[i + 8..i + 16].try_into().unwrap()),
            );
            v3 = round(
                v3,
                u64::from_le_bytes(data[i + 16..i + 24].try_into().unwrap()),
            );
            v4 = round(
                v4,
                u64::from_le_bytes(data[i + 24..i + 32].try_into().unwrap()),
            );
            i += 32;
        }
        let mut h = v1
            .rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
        h = merge(h, v1);
        h = merge(h, v2);
        h = merge(h, v3);
        merge(h, v4)
    } else {
        seed.wrapping_add(P5)
    };
    h = h.wrapping_add(data.len() as u64);
    while i + 8 <= data.len() {
        let k1 = round(0, u64::from_le_bytes(data[i..i + 8].try_into().unwrap()));
        h ^= k1;
        h = h.rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        i += 8;
    }
    if i + 4 <= data.len() {
        let k = u64::from(u32::from_le_bytes(data[i..i + 4].try_into().unwrap()));
        h ^= k.wrapping_mul(P1);
        h = h.rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        i += 4;
    }
    while i < data.len() {
        h ^= u64::from(data[i]).wrapping_mul(P5);
        h = h.rotate_left(11).wrapping_mul(P1);
        i += 1;
    }
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ (h >> 32)
}

#[cfg(all(feature = "mod-datetime", feature = "mod-decimal"))]
#[path = "../../../fuzz/fuzz_targets/logical_state_input.rs"]
mod logical_state_fuzz_input;

#[cfg(all(feature = "mod-datetime", feature = "mod-decimal"))]
#[test]
fn fuzzed_logical_state_byte_flips_and_sabotage_hold_invariants() {
    let seed = logical_state_fuzz_input::rich_seed();
    assert!(
        seed.len() > 64,
        "rich seed unexpectedly short: {}",
        seed.len()
    );

    // Unedited seed round-trips cleanly.
    logical_state_fuzz_input::run(&[0x01]);
    // Unedited seed under sabotaged builtins/stdlib never panics.
    logical_state_fuzz_input::run(&[0x42]);

    // Invert every byte of the rich MMSTATE body (with resealed checksum so
    // every parser/validator branch is reached) plus truncated prefixes.
    let body_len = seed.len().saturating_sub(8);
    for pos in 0..body_len {
        let [lo, hi] = u16::try_from(pos).unwrap().to_le_bytes();
        // Mode 0x0D: mode=1 (mutate rich seed), mem=4 MiB (bits 2..4 = 3), reseal=true.
        logical_state_fuzz_input::run(&[0x0D, lo, hi, 0xFF, 0x00]);
        if pos % 7 == 0 {
            // Truncation edit at `pos`.
            logical_state_fuzz_input::run(&[0x0D, lo, hi, 0x00, 0xFF]);
            // Sabotaged-environment mutation.
            logical_state_fuzz_input::run(&[0x4E, lo, hi, 0x55, 0x00]);
        }
    }

    // Raw edge inputs (empty, short, magic-only, bad version, huge counts).
    for raw in [
        &b""[..],
        &b"MMSTATE\0"[..],
        &b"MMSTATE\0\x01\x00\x00\x00\x00\x00\x00"[..],
        &b"MMSTATE\0\x01\xff\xff\xff\xff\x00\x00\x00\x00\x00\x00\x00\x00"[..],
        &b"MMSTATE\0\x02\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"[..],
    ] {
        let mut inp = vec![0x00];
        inp.extend_from_slice(raw);
        logical_state_fuzz_input::run(&inp);
        inp[0] = 0x80; // without reseal
        logical_state_fuzz_input::run(&inp);
    }

    // Mode 3: Python source export -> import -> export byte stability.
    for src in [
        "a = [1, 2]; a.append(a); d = {slice(1, 3): (1, frozenset({2}))}",
        "def f(): pass\nx = 42\ny = (1, 'ok')",
    ] {
        let mut inp = vec![0x43]; // mode=3, StatePolicy::Skip
        inp.extend_from_slice(src.as_bytes());
        logical_state_fuzz_input::run(&inp);
    }
}
