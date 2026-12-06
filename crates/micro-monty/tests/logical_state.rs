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

    // Ensure importing did NOT pollute `__main__` globals with `datetime` or `decimal`
    // or any internal `__mm_st_*` helpers!
    let check_clean = run_ok(
        &e2,
        &mut s2,
        "'datetime' not in globals() and 'decimal' not in globals() and '__mm_st_arg' not in globals() and '__mm_st_fn' not in globals()",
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

    // Forged Decimal("sNaN") dict key -> custom __hash__ raises TypeError -> mapped to Corrupt!
    let forged_snan_key = forge_state(&[
        // node_count = 2
        2, 0, 0, 0,
        // node 0: tag::DECIMAL = 21, sign = 0, kind = 4 (SNaN), digits = "" (len 0)
        21, 0, 4, 0, 0, 0, 0, // node 1: tag::DICT = 13, len = 1, k = 0, v = 0
        13, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // root_count = 1, name = "d", id = 1
        1, 0, 0, 0, 1, 0, 0, 0, b'd', 1, 0, 0, 0,
    ]);
    assert!(matches!(
        s2.import_state(&forged_snan_key),
        Err(StateError::Corrupt { ref what }) if what.contains("unhashable")
    ));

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
