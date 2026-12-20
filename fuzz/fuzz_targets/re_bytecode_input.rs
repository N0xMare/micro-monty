//! Shared fuzz driver for `re._exec` and `re._match` on arbitrary `bytes`
//! regex programs, subjects, flags/modes, and saved matcher states
//! (docs/spec.md §12 `re`): malformed or adversarial bytecode must never
//! panic, hang, or exceed session memory/fuel limits; clean Python
//! exceptions, completion, or parking are all acceptable outcomes.
//!
//! Shared between `fuzz/fuzz_targets/re_bytecode.rs` and deterministic
//! replay tests in `crates/micro-monty/tests/fuzzed_re.rs`.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "fuzz driver shared with regression tests"
)]

use micro_monty::{
    Code, Engine, EngineConfig, HostModule, HostValue, Limits, Progress, Resume, Session,
};
use std::cell::RefCell;
use std::sync::OnceLock;

/// First word (`REM1`) of every compiled regex program (`mm-natives/src/re.rs`).
pub const MAGIC: u32 = 0x5245_4D31;

/// Tight session limits so adversarial headers or catastrophic bytecode hit
/// `MemoryError` or park quickly.
const MEM_LIMIT: u64 = 4 << 20;
const FUEL_LIMIT: u64 = 100_000;
/// Cells a cached session runs before starting fresh.
const CELLS_PER_SESSION: u32 = 200;

const SETUP: &str = "\
import re, h
_P_STR = re.compile('')
_P_BYTES = re.compile(b'')
def _run():
    code, subj, saved, pos, endpos, mode, limit, flags = h.case()
    if flags & 8 and isinstance(subj, bytes):
        subj = bytearray(subj)
    pat = _P_STR if isinstance(subj, str) else _P_BYTES
    exec_err = None
    match_err = None
    if flags & 1:
        st = [saved, [], bool(flags & 4), 0, 0, pat, pos, endpos]
        try:
            for _ in range(3):
                if re._exec(code, subj, pos, endpos, mode, limit, st):
                    break
        except Exception as e:
            exec_err = type(e).__name__
    if flags & 2:
        try:
            m_mode = mode if (flags & 16) else (mode & 3)
            m = re._match(code, pat, subj, pos, endpos, m_mode)
            if m is not None:
                m.span()
                m.groups()
        except Exception as e:
            match_err = type(e).__name__
    return (exec_err, match_err)
";

const SEED_SRC: &str = "\
import re
(
    re.compile(r'(a+)(b?)\\1')._code,
    re.compile(r'(?i)(?:[a-z0-9_]+|(?<=x)y(?!z))(?>\\d{1,3})')._code,
    re.compile(r'(?(1)a|b)|(\\w+?)')._code,
    re.compile(rb'([a-z]+)\\1|(?s:.+?)')._code,
)
";

/// Encodes little-endian `u32` bytecode words as raw `bytes`.
#[must_use]
#[allow(dead_code, reason = "used by deterministic replay tests")]
pub fn encode_words(words: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * 4);
    for &w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

/// Real compiled regex programs used as mutation seeds.
#[must_use]
pub fn seed_programs() -> &'static [Vec<u8>] {
    static SEEDS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    SEEDS.get_or_init(|| {
        let engine =
            Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(8 << 20)));
        let mut session = Session::new(&engine).expect("seed session");
        session.set_last_expr_value(true);
        let code = engine
            .compile(SEED_SRC, "<re-seeds>")
            .expect("seeds compile");
        let Progress::Complete(Some(done)) = session.start(&code) else {
            panic!("seed compilation did not complete");
        };
        let Some(HostValue::Tuple(items)) = done.value else {
            panic!("seed compilation returned unexpected value");
        };
        items
            .into_iter()
            .map(|v| match v {
                HostValue::Bytes(b) => b,
                other => panic!("expected bytes seed, got {other:?}"),
            })
            .collect()
    })
}

struct Cached {
    session: Session,
    call: Code,
    cells: u32,
}

thread_local! {
    static STATE: RefCell<Option<Cached>> = const { RefCell::new(None) };
}

fn new_cached() -> Cached {
    let engine = Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(MEM_LIMIT)));
    let mut session = Session::new(&engine).expect("re_bytecode session");
    session
        .define(&HostModule::untyped("h", &["case"]))
        .expect("define h");
    session.set_last_expr_value(true);
    let setup = engine.compile(SETUP, "<setup>").expect("setup compiles");
    match session.start(&setup) {
        Progress::Complete(_) => {}
        other => panic!("setup failed: {other:?}"),
    }
    let call = engine.compile("_run()", "<fuzz>").expect("call compiles");
    Cached {
        session,
        call,
        cells: 0,
    }
}

/// Outcome of one `(re._exec, re._match)` execution.
#[derive(Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "inspected by deterministic replay tests")]
pub enum CaseOutcome {
    /// Finished with `(exec_exception_name, match_exception_name)`.
    Done(Option<String>, Option<String>),
    /// Parked when the tight fuel limit was exhausted.
    Parked,
    /// Raised an uncaught Python exception (e.g. `MemoryError`).
    Error(String),
}

/// Feeds an explicit regex bytecode program and arguments into `re._exec`
/// and `re._match` under tight memory and fuel limits.
#[allow(
    clippy::too_many_arguments,
    reason = "mirrors re._exec / re._match parameters"
)]
pub fn run_program(
    code: &[u8],
    subj: &[u8],
    is_str: bool,
    saved: Option<&[u8]>,
    pos: i64,
    endpos: i64,
    mode: u32,
    limit: i64,
    flags: u8,
) -> CaseOutcome {
    let payload = HostValue::Tuple(vec![
        HostValue::Bytes(code.to_vec()),
        if is_str {
            HostValue::Str(String::from_utf8_lossy(subj).into_owned())
        } else {
            HostValue::Bytes(subj.to_vec())
        },
        match saved {
            Some(b) => HostValue::Bytes(b.to_vec()),
            None => HostValue::None,
        },
        HostValue::Int(pos),
        HostValue::Int(endpos),
        HostValue::Int(i64::from(mode)),
        HostValue::Int(limit),
        HostValue::Int(i64::from(flags)),
    ]);

    STATE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|c| c.cells >= CELLS_PER_SESSION) {
            *slot = None;
        }
        let cached = slot.get_or_insert_with(new_cached);
        cached.cells += 1;
        cached.session.set_fuel(Some(FUEL_LIMIT));
        let mut progress = cached.session.start(&cached.call);
        if let Progress::HostCall { name, .. } = &progress {
            assert_eq!(name, "h.case", "unexpected host call: {name}");
            if let Ok(p) = cached.session.resume(Resume::Value(payload)) {
                progress = p;
            } else {
                // Tight memory limit can reject host-value conversion or
                // poison the cached session; reset and treat as clean error.
                *slot = None;
                return CaseOutcome::Error("MemoryError".to_owned());
            }
        }
        let out = match progress {
            Progress::Complete(Some(done)) => match done.value {
                Some(HostValue::Tuple(mut items)) if items.len() == 2 => {
                    let match_err = match items.pop() {
                        Some(HostValue::Str(s)) => Some(s),
                        _ => None,
                    };
                    let exec_err = match items.pop() {
                        Some(HostValue::Str(s)) => Some(s),
                        _ => None,
                    };
                    CaseOutcome::Done(exec_err, match_err)
                }
                _ => CaseOutcome::Done(None, None),
            },
            Progress::Complete(None) => CaseOutcome::Done(None, None),
            Progress::Parked { .. } => CaseOutcome::Parked,
            Progress::Error(e) => CaseOutcome::Error(e.type_name),
            other => panic!("unexpected progress: {other:?}"),
        };
        cached.session.cancel();
        if matches!(out, CaseOutcome::Error(_)) {
            // Reset after an uncaught error (such as MemoryError) so the next
            // input starts with a clean heap.
            *slot = None;
        }
        out
    })
}

fn mutate(base: &[u8], edits: &[u8], keep_magic: bool) -> Vec<u8> {
    let mut b = base.to_vec();
    for ed in edits.as_chunks::<4>().0 {
        if b.is_empty() {
            break;
        }
        let pos = usize::from(u16::from_le_bytes([ed[0], ed[1]])) % b.len();
        match ed[3] {
            0xFF => b.truncate(pos),
            0xFE => {
                b.remove(pos);
            }
            0xFD => {
                if b.len() < 4096 {
                    b.insert(pos, ed[2]);
                }
            }
            _ => b[pos] ^= ed[2],
        }
    }
    if keep_magic && b.len() >= 4 {
        b[..4].copy_from_slice(&MAGIC.to_le_bytes());
    }
    b
}

/// Runs one fuzz input against `re._exec` and `re._match`.
pub fn run(data: &[u8]) {
    let Some((&sel, rest)) = data.split_first() else {
        return;
    };
    let (&cfg, rest) = rest.split_first().unwrap_or((&0, &[]));
    if rest.len() > 4096 {
        return;
    }

    let (body, tail) = match rest.iter().position(|&b| b == 0xFF) {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, &[][..]),
    };
    let (subj_raw, saved_raw) = match tail.iter().position(|&b| b == 0xFE) {
        Some(i) => (&tail[..i], Some(&tail[i + 1..])),
        None => (tail, None),
    };
    let subj = if subj_raw.is_empty() {
        b"aaabbbxyz123\xc3\xa9".as_slice()
    } else {
        &subj_raw[..subj_raw.len().min(512)]
    };

    let is_str = sel & 0x20 != 0;
    let use_bytearray = sel & 0x40 != 0;
    let must_advance = sel & 0x80 != 0;
    let mode = u32::from(cfg & 0x0F);
    let limit = match (cfg >> 4) & 3 {
        0 => 0,
        1 => 1,
        2 => 4,
        _ => -1,
    };
    let (pos, endpos) = match (cfg >> 6) & 3 {
        0 => (0, 1_000_000),
        1 => (1, 10),
        2 => (-5, 0),
        _ => (10, 2),
    };
    let flags = 3
        | if must_advance { 4 } else { 0 }
        | if use_bytearray { 8 } else { 0 }
        | if sel & 0x10 != 0 { 16 } else { 0 };

    let seeds = seed_programs();
    let seed_idx = usize::from((sel >> 2) & 3) % seeds.len();
    let (code, saved): (Vec<u8>, Option<&[u8]>) = match sel & 3 {
        0 => (body.to_vec(), saved_raw),
        1 => {
            let mut buf = Vec::with_capacity(4 + body.len());
            buf.extend_from_slice(&MAGIC.to_le_bytes());
            buf.extend_from_slice(body);
            (buf, saved_raw)
        }
        2 => (mutate(&seeds[seed_idx], body, sel & 0x10 == 0), saved_raw),
        _ => (seeds[seed_idx].clone(), Some(saved_raw.unwrap_or(body))),
    };

    let _ = run_program(&code, subj, is_str, saved, pos, endpos, mode, limit, flags);
}
