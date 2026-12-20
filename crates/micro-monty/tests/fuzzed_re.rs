//! Deterministic replay tests for the `re_bytecode` fuzz target
//! (`re._exec` and `re._match` on adversarial/malformed regex bytecode,
//! docs/spec.md §12 `re`): zero panics, clean Python exceptions only.

#![cfg(feature = "mod-re")]
#![allow(clippy::expect_used, clippy::panic, reason = "tests")]

use std::sync::Mutex;

#[path = "../../../fuzz/fuzz_targets/re_bytecode_input.rs"]
mod fuzz_input;

use fuzz_input::{CaseOutcome, MAGIC, encode_words, run_program};

fn assert_clean_rejection(name: &str, code: &[u8], expected: &[&str]) {
    for is_str in [true, false] {
        for mode in [0u32, 1, 2, 5, 9, 13] {
            let out = run_program(code, b"aaabbb\xc3\xa9xyz", is_str, None, 0, 100, mode, 0, 3);
            match out {
                CaseOutcome::Done(Some(ref exec_err), Some(ref match_err)) => {
                    assert!(
                        expected.contains(&exec_err.as_str()),
                        "{name} (is_str={is_str}, mode={mode}): unexpected _exec error {exec_err:?}"
                    );
                    assert!(
                        expected.contains(&match_err.as_str()),
                        "{name} (is_str={is_str}, mode={mode}): unexpected _match error {match_err:?}"
                    );
                }
                // `_match` can fall back to `_match_py` -> `pat._one` when
                // `code`'s kind byte doesn't match `subj`, which succeeds on
                // the dummy empty pattern; `_exec` must still reject `code`.
                CaseOutcome::Done(Some(ref exec_err), None) => {
                    assert!(
                        expected.contains(&exec_err.as_str()),
                        "{name} (is_str={is_str}, mode={mode}): unexpected _exec error {exec_err:?}"
                    );
                }
                CaseOutcome::Error(ref err) => {
                    assert!(
                        expected.contains(&err.as_str()),
                        "{name} (is_str={is_str}, mode={mode}): unexpected error {err:?}"
                    );
                }
                other => {
                    panic!(
                        "{name} (is_str={is_str}, mode={mode}): expected rejection in {expected:?}, got {other:?}"
                    );
                }
            }
        }
    }
}

fn check_overflow_and_group_counts() {
    let overflow_cases: [(&str, Vec<u32>, &[&str]); 10] = [
        (
            "ngroups = 0x8000_0000",
            vec![MAGIC, 0x8000_0000, 0, 1, 1],
            &["MemoryError"],
        ),
        (
            "ngroups = 0x8000_0000, nrep = 1",
            vec![MAGIC, 0x8000_0000, 1, 1, 1],
            &["MemoryError"],
        ),
        (
            "ngroups = 0x8000_0000, nrep = 0x8000_0000",
            vec![MAGIC, 0x8000_0000, 0x8000_0000, 1, 1],
            &["MemoryError"],
        ),
        (
            "nrep = 0x8000_0000",
            vec![MAGIC, 1, 0x8000_0000, 1, 1],
            &["MemoryError"],
        ),
        (
            "nrep = u32::MAX",
            vec![MAGIC, 1, u32::MAX, 1, 1],
            &["MemoryError"],
        ),
        (
            "ngroups + nrep = 0x8000_0000",
            vec![MAGIC, 0x4000_0000, 0x4000_0000, 1, 1],
            &["MemoryError"],
        ),
        (
            "ngroups = 1, nrep = 0x7FFF_FFFF",
            vec![MAGIC, 1, 0x7FFF_FFFF, 1, 1],
            &["MemoryError"],
        ),
        (
            "ngroups = 0 (missing group 0)",
            vec![MAGIC, 0, 0, 1, 1],
            &["SystemError"],
        ),
        (
            "huge ngroups = 1 << 20",
            vec![MAGIC, 1 << 20, 0, 1, 1],
            &["MemoryError"],
        ),
        (
            "huge ngroups = 10_000 in tiny program",
            vec![MAGIC, 10_000, 0, 1, 1],
            &["MemoryError"],
        ),
    ];
    for (name, words, expected) in &overflow_cases {
        let bytes = encode_words(words);
        assert_clean_rejection(name, &bytes, expected);
    }

    // Huge valid-shaped group count (`ngroups = 500`, 1000 SAVE words).
    let mut big_groups = vec![MAGIC, 500, 0, 1];
    for g in 0..1000u32 {
        big_groups.push(12); // op::SAVE
        big_groups.push(g);
    }
    big_groups.push(1); // op::MATCH
    let big_groups_bytes = encode_words(&big_groups);
    let _ = run_program(&big_groups_bytes, b"abc", true, None, 0, 3, 13, 0, 3);
    let _ = run_program(&big_groups_bytes, b"abc", true, None, 0, 3, 5, 0, 3);
}

fn check_bad_headers_and_opcodes() {
    // Empty, truncated headers, non-word-aligned, bad magic, bad kind.
    for raw in [
        &b""[..],
        &b"\x31"[..],
        &b"\x31\x4d\x45"[..],
        &b"\x31\x4d\x45\x52"[..],
        &b"\x31\x4d\x45\x52\x01\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00"[..],
        &b"\x31\x4d\x45\x52\x01\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x01\x00"[..],
        &b"\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x01\x00\x00\x00"[..],
    ] {
        assert_clean_rejection("truncated/bad header", raw, &["SystemError"]);
    }
    assert_clean_rejection(
        "invalid kind word = 2",
        &encode_words(&[MAGIC, 1, 0, 2, 1]),
        &["SystemError"],
    );

    // Invalid opcodes and truncated multi-word opcodes.
    let bad_opcode_cases: [(&str, Vec<u32>); 17] = [
        ("invalid opcode 21", vec![MAGIC, 1, 0, 1, 21]),
        ("invalid opcode u32::MAX", vec![MAGIC, 1, 0, 1, u32::MAX]),
        ("truncated CHAR", vec![MAGIC, 1, 0, 1, 2]),
        ("truncated CHAR_I", vec![MAGIC, 1, 0, 1, 4, 65]),
        ("truncated SET", vec![MAGIC, 1, 0, 1, 8, 0, 4]),
        ("SET bad len < 4", vec![MAGIC, 1, 0, 1, 8, 0, 3, 0]),
        ("SET len overflow", vec![MAGIC, 1, 0, 1, 8, 0, u32::MAX, 0]),
        ("SET missing END", vec![MAGIC, 1, 0, 1, 8, 0, 4, 1]),
        ("SET bad item tag", vec![MAGIC, 1, 0, 1, 8, 0, 5, 99, 0]),
        ("AT invalid kind 9", vec![MAGIC, 1, 0, 1, 9, 9]),
        ("JMP out of bounds", vec![MAGIC, 1, 0, 1, 10, 99]),
        ("JMP into header", vec![MAGIC, 1, 0, 1, 10, 0]),
        ("JMP mid-instruction", vec![MAGIC, 1, 0, 1, 10, 5]),
        ("SPLIT truncated", vec![MAGIC, 1, 0, 1, 11, 4]),
        ("SAVE out of range slot", vec![MAGIC, 1, 0, 1, 12, 2]),
        ("REP1 bad next", vec![MAGIC, 1, 0, 1, 13, 0, 0, 1, 99, 6]),
        ("GROUPREF out of range", vec![MAGIC, 1, 0, 1, 19, 1, 0]),
    ];
    for (name, words) in &bad_opcode_cases {
        assert_clean_rejection(name, &encode_words(words), &["SystemError"]);
    }
}

fn check_saved_and_mutations() {
    let seeds = fuzz_input::seed_programs();
    assert_ne!(seeds.len(), 0);
    let valid = &seeds[0];
    for saved in [
        &b""[..],
        &b"\x00\x00\x00"[..],
        &encode_words(&[0, 0, 0, 1, 999, 0, 0, 3, 0])[..],
        &encode_words(&[0, 0, 0, 1, 4, 1, 0, u32::MAX, 0])[..],
        &encode_words(&[0, 0, 0, 1, 4, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 99])[..],
    ] {
        let _ = run_program(valid, b"aaab\xc3\xa9", true, Some(saved), 0, 6, 13, 0, 1);
    }

    for (idx, seed) in seeds.iter().enumerate() {
        let idx_u8 = u8::try_from(idx).expect("seed index");
        let sel_mutate = 0x22 | (idx_u8 << 2);
        for pos in (0..seed.len()).step_by(3) {
            let [lo, hi] = u16::try_from(pos).expect("pos").to_le_bytes();
            fuzz_input::run(&[sel_mutate, 0x0D, lo, hi, 0xFF, 0x00]);
            fuzz_input::run(&[sel_mutate, 0x05, lo, hi, 0x00, 0xFF]);
        }
        let sel_saved = 0x23 | (idx_u8 << 2);
        fuzz_input::run(&[sel_saved, 0x01, 0x01, 0x00, 0x00, 0x00, 0xFF, b'a', b'b']);
    }
}

#[test]
fn fuzzed_re_bytecode_edge_cases_never_panic() {
    static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICS.lock().expect("panics").push(info.to_string());
        default(info);
    }));

    check_overflow_and_group_counts();
    check_bad_headers_and_opcodes();
    check_saved_and_mutations();

    let panics = std::mem::take(&mut *PANICS.lock().expect("panics"));
    drop(std::panic::take_hook());
    assert!(panics.is_empty(), "re_bytecode panicked: {panics:#?}");
}
