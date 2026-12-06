//! Shared fuzz driver for `Session::import_state` / `Session::export_state`
//! (`MMSTATE\0\x01`, docs/spec.md §9.3 / ABI v6): arbitrary or mutated bytes
//! must never panic, overflow the stack, leak internal globals (`__mm_st`),
//! exceed session memory/fuel limits, or leave pre-existing globals modified
//! on `Err(_)`. Any accepted image must re-export cleanly and round-trip into
//! a fresh session with byte-identical canonical encoding.
//!
//! Shared between `fuzz/fuzz_targets/logical_state.rs` and deterministic
//! replay tests in `crates/micro-monty/tests/logical_state.rs`.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "fuzz driver shared with regression tests"
)]

use micro_monty::{
    Engine, EngineConfig, HostValue, Limits, Progress, Session, StateError, StatePolicy,
};
use std::sync::OnceLock;

const RICH_SEED_SRC: &str = "\
import datetime, decimal\n\
v_none = None\n\
v_bools = (True, False)\n\
v_ints = [0, -1, 42, (1 << 128) - 1, -(1 << 140) - 7]\n\
v_floats = [0.0, -0.0, 3.141592653589793, float('inf'), float('-inf'), float('nan')]\n\
v_str = 'hello \\u00e9 \\U0001f680'\n\
v_bytes = b'\\x00\\x01\\xffabc'\n\
v_ba = bytearray(b'mutable')\n\
shared = [1, 2]\n\
v_shared = [shared, shared]\n\
cyc_list = [10]\n\
cyc_list.append(cyc_list)\n\
cyc_dict = {'a': 1}\n\
cyc_dict['self'] = cyc_dict\n\
v_dict = {\n\
    'k': 1,\n\
    (1, 'x'): frozenset({1, 2}),\n\
    slice(1, 5, 2): 'sl',\n\
    'dyn_' + str(42): [1, 2, 3],\n\
}\n\
v_set = {1, 'a', (2, 3), slice(None, 4, 1)}\n\
v_fset = frozenset({'p', 'q'})\n\
v_slice = slice(1, 10, -2)\n\
v_td = datetime.timedelta(days=-2, seconds=3601, microseconds=42)\n\
v_date = datetime.date(2026, 12, 6)\n\
v_tz = datetime.timezone(datetime.timedelta(hours=-5, minutes=-30), 'EST30')\n\
v_time = datetime.time(11, 30, 15, 123456, tzinfo=v_tz)\n\
v_dt = datetime.datetime(2026, 12, 6, 11, 30, 15, 999, tzinfo=datetime.timezone.utc)\n\
v_dec = [\n\
    decimal.Decimal('0'),\n\
    decimal.Decimal('-0.00'),\n\
    decimal.Decimal('12345678901234567890.00125'),\n\
    decimal.Decimal('Infinity'),\n\
    decimal.Decimal('-Infinity'),\n\
    decimal.Decimal('NaN'),\n\
    decimal.Decimal('sNaN12'),\n\
]\n\
del datetime, decimal\n\
";

const SENTINEL_SETUP: &str = "\
__mm_st = 777\n\
sentinel = 'intact'\n\
globals()['dyn_' + str(999)] = ('keep', [1, 2])\n\
";

const SENTINEL_CHECK: &str = "\
(__mm_st == 777, sentinel == 'intact', globals().get('dyn_' + str(999)) == ('keep', [1, 2]))\n\
";

const SABOTAGE_SETUP: &str = r"import builtins, datetime, decimal
__mm_st = 888
sentinel = 'sabotaged'
def _boom(*a, **k):
    raise RuntimeError('sabotaged')
builtins.any = _boom
builtins.__import__ = _boom
datetime.datetime = object
decimal.Decimal = int
";

fn base_engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        Engine::new(
            EngineConfig::new()
                .with_limits(Limits::new().with_memory(4 << 20).with_fuel(Some(200_000))),
        )
    })
}

/// Canonical `MMSTATE\0\x01` export covering every supported value tag, cycle,
/// sharing, `datetime.*`, and `Decimal`.
#[must_use]
pub fn rich_seed() -> &'static [u8] {
    static SEED: OnceLock<Vec<u8>> = OnceLock::new();
    SEED.get_or_init(|| {
        let e = base_engine();
        let mut s = Session::new(e).expect("session");
        let code = e.compile(RICH_SEED_SRC, "seed.py").expect("compiles");
        assert!(matches!(s.start(&code), Progress::Complete(_)));
        s.export_state(StatePolicy::Strict, 1 << 20)
            .expect("rich seed exports")
            .bytes
    })
}

fn reseal(b: &mut [u8]) {
    if b.len() < 8 {
        return;
    }
    let body = b.len() - 8;
    let sum = mm_core::xxh64(&b[..body], 0);
    b[body..].copy_from_slice(&sum.to_le_bytes());
}

fn mutate(base: &[u8], edits: &[u8], fix_checksum: bool) -> Vec<u8> {
    let mut b = base.to_vec();
    for ed in edits.as_chunks::<4>().0 {
        let len = b.len();
        if len <= 8 {
            break;
        }
        let pos = usize::from(u16::from_le_bytes([ed[0], ed[1]])) % (len - 8);
        match ed[3] {
            0xFF => b.truncate(pos + 8),
            0xFE => {
                b.remove(pos);
            }
            0xFD => {
                if b.len() < 128 << 10 {
                    b.insert(pos, ed[2]);
                }
            }
            _ => b[pos] ^= ed[2],
        }
    }
    if fix_checksum {
        reseal(&mut b);
    }
    b
}

fn fresh_session(mem_bytes: u64, fuel: u64) -> (Engine, Session) {
    let e = base_engine().with_limits(Limits::new().with_memory(mem_bytes).with_fuel(Some(fuel)));
    let s = Session::new(&e).expect("session");
    (e, s)
}

fn run_eval(e: &Engine, s: &mut Session, src: &str) -> Progress {
    let code = e.compile(src, "check.py").expect("compiles");
    s.start(&code)
}

fn check_import_invariants(payload: &[u8], mem_bytes: u64, fuel: u64, sabotaged: bool) {
    let (e, mut s) = fresh_session(mem_bytes, fuel);
    s.set_last_expr_value(true);
    let setup = if sabotaged {
        SABOTAGE_SETUP
    } else {
        SENTINEL_SETUP
    };
    let setup_code = e.compile(setup, "setup.py").expect("setup compiles");
    if !matches!(s.start(&setup_code), Progress::Complete(_)) {
        return;
    }

    if s.import_state(payload).is_err() {
        // Rollback atomicity: pre-existing globals must survive intact and
        // the session must remain runnable without leaking `__mm_st`.
        s.set_fuel(Some(50_000));
        if sabotaged {
            if let Progress::Complete(Some(c)) = run_eval(&e, &mut s, "(__mm_st, sentinel)")
                && let Some(v) = c.value
            {
                assert_eq!(
                    v,
                    HostValue::Tuple(vec![
                        HostValue::Int(888),
                        HostValue::Str("sabotaged".into()),
                    ]),
                    "failed sabotaged import_state mutated globals"
                );
            }
        } else if let Progress::Complete(Some(c)) = run_eval(&e, &mut s, SENTINEL_CHECK)
            && let Some(HostValue::Tuple(items)) = c.value
        {
            assert_eq!(
                items,
                vec![
                    HostValue::Bool(true),
                    HostValue::Bool(true),
                    HostValue::Bool(true),
                ],
                "failed import_state mutated sentinel globals"
            );
        }
    } else {
        // Any accepted payload must leave a healthy idle session; in an
        // unsabotaged session, re-exporting must succeed (modulo memory /
        // size bounds) and round-trip stably into a clean session.
        if sabotaged {
            let _ = s.export_state(StatePolicy::Skip, 2 << 20);
            return;
        }
        let exported = match s.export_state(StatePolicy::Strict, 2 << 20) {
            Ok(exp) => exp,
            Err(StateError::Py(_) | StateError::TooLarge) => return,
            Err(other) => panic!("accepted import_state failed Strict re-export: {other:?}"),
        };
        let (_, mut s2) = fresh_session(4 << 20, 200_000);
        s2.import_state(&exported.bytes)
            .expect("canonical re-export must import into fresh session");
        let again = s2
            .export_state(StatePolicy::Strict, 2 << 20)
            .expect("second export must succeed");
        assert_eq!(
            exported.bytes, again.bytes,
            "canonical MMSTATE re-export must be byte-stable"
        );
    }
}

/// Runs one fuzz input against `Session::import_state` / `Session::export_state`.
pub fn run(data: &[u8]) {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let mem_bytes: u64 = match (mode >> 2) & 3 {
        0 => 512 << 10,
        1 => 1 << 20,
        2 => 2 << 20,
        _ => 4 << 20,
    };
    let fuel: u64 = match (mode >> 4) & 3 {
        0 => 10_000,
        1 => 50_000,
        _ => 200_000,
    };
    let fix_checksum = (mode & 0x80) == 0;

    match mode & 3 {
        0 => {
            // Raw untrusted bytes (optionally checksum-resealed so fuzzer bytes
            // reach deeper than the checksum check).
            if fix_checksum && rest.len() >= 15 {
                let mut buf = rest.to_vec();
                reseal(&mut buf);
                check_import_invariants(&buf, mem_bytes, fuel, false);
            } else {
                check_import_invariants(rest, mem_bytes, fuel, false);
            }
        }
        1 => {
            // Structured mutations of the rich canonical MMSTATE seed.
            let mutated = mutate(rich_seed(), rest, fix_checksum);
            check_import_invariants(&mutated, mem_bytes, fuel, false);
        }
        2 => {
            // Sabotaged builtins/stdlib environment against raw or mutated seed.
            let payload = if mode & 0x40 != 0 {
                mutate(rich_seed(), rest, fix_checksum)
            } else {
                rest.to_vec()
            };
            check_import_invariants(&payload, mem_bytes.max(1 << 20), fuel, true);
        }
        _ => {
            // Arbitrary small Python source -> export_state -> import_state roundtrip.
            let Ok(src) = std::str::from_utf8(rest) else {
                return;
            };
            if src.len() > 2048 {
                return;
            }
            let (e, mut s) = fresh_session(2 << 20, 25_000);
            let Ok(code) = e.compile(src, "fuzz.py") else {
                return;
            };
            if !matches!(s.start(&code), Progress::Complete(_)) {
                return;
            }
            let policy = if mode & 0x40 != 0 {
                StatePolicy::Skip
            } else {
                StatePolicy::Strict
            };
            let Ok(exp) = s.export_state(policy, 1 << 20) else {
                return;
            };
            let (_, mut s2) = fresh_session(4 << 20, 200_000);
            s2.import_state(&exp.bytes)
                .expect("fresh export_state must import cleanly");
            let again = s2
                .export_state(StatePolicy::Strict, 1 << 20)
                .expect("re-export after import must succeed");
            assert_eq!(exp.bytes, again.bytes, "export -> import -> export drifted");
        }
    }
}
