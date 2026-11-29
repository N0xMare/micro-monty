//! Word bytecode: compiled code verifies, and jump, handler, position and
//! register-name pcs are word pcs that land on instruction starts.

#![allow(clippy::expect_used, clippy::panic, reason = "tests")]

use mm_compile::bytecode::{FORMATS, NAMES, assemble, disassemble, op, opcode, operand};
use mm_compile::{Options, compile};

const SRC: &str = "\
def f(n, xs):
    total = 0
    i = 0
    while i < n:
        if i % 3 == 0:
            total += 1
        elif i % 3 == 1:
            total -= 2
        else:
            total = total * 2
        i += 1
    for k in range(1, n, 2):
        total += k
    try:
        total = total // xs[0]
    except (ZeroDivisionError, IndexError) as e:
        total = -1
    finally:
        total += 0
    return [y * 2 for y in xs if y] + [total]

print(f(10, [1, 2, 3]))
";

#[test]
fn compiled_words_verify_and_jumps_land_on_instruction_starts() {
    let module = mm_parse::parse(SRC).expect("parses");
    let program = compile(&module, Options::default()).expect("compiles");
    let mut jumps = 0;
    let mut slack = 0;
    let mut fused = 0;
    let mut seen_for_prep = false;
    for code in &program.codes {
        assert!(
            code.verify(),
            "{} does not verify:\n{}",
            code.name,
            disassemble(code)
        );
        let len = code.bytecode.len();
        for line in disassemble(code).lines() {
            let mut parts = line.split_whitespace();
            let pc: usize = parts.next().expect("pc").parse().expect("number");
            let name = parts.next().expect("name");
            assert!(code.is_instr_start(pc), "{line}");
            let o = NAMES.iter().position(|n| *n == name).expect("known opcode");
            let operands: Vec<i64> = parts.map(|p| p.parse().expect("operand")).collect();
            let fmt = FORMATS[o];
            assert_eq!(operands.len(), fmt.len(), "{line}");
            for (c, v) in fmt.bytes().zip(&operands) {
                if c == b'j' {
                    let target = usize::try_from(*v).expect("target");
                    assert!(code.is_instr_start(target), "{line}: target {target}");
                    jumps += 1;
                }
            }
            fused += usize::from(NAMES[o].ends_with("_JF") || NAMES[o].ends_with("_STAR"));
            seen_for_prep |= o == usize::from(op::FOR_PREP);
        }
        for e in &code.exc_table {
            assert!(code.is_instr_start(e.start as usize), "{e:?}");
            assert!(e.end as usize <= len && e.start < e.end, "{e:?}");
            assert!(code.is_instr_start(e.handler as usize), "{e:?}");
        }
        for p in &code.positions {
            assert!(code.is_instr_start(p.pc as usize), "{p:?}");
        }
        for r in &code.reg_names {
            assert!(code.is_instr_start(r.start as usize), "{r:?}");
            assert!(
                r.end as usize == len || code.is_instr_start(r.end as usize),
                "{r:?}"
            );
        }
        let mut bytes = Vec::new();
        code.encode_into(&mut bytes);
        let mut rest = bytes.as_slice();
        let decoded = mm_compile::bytecode::Code::decode(&mut rest).expect("decodes");
        assert_eq!(rest, &[] as &[u8]);
        assert_eq!(&decoded, &**code);
        // The growth room compiled tables keep is in the encoding: the
        // decoded code holds, and is charged, what this one is.
        assert_eq!(decoded.buffer_bytes(), code.buffer_bytes());
        // (A clone's tables are their lengths.)
        slack += code.buffer_bytes() - (**code).clone().buffer_bytes();
    }
    assert!(slack > 0, "no compiled table keeps growth room");
    assert!(jumps >= 8, "{jumps} jumps");
    assert!(fused >= 1, "no fused pair");
    assert!(seen_for_prep, "no FOR_PREP");
    assert!(program.codes.iter().any(|c| !c.exc_table.is_empty()));
}

#[test]
fn sectioned_qualnames_round_trip_in_both_decode_modes() {
    use mm_compile::{SharedStrings, bytecode::Program};
    use std::sync::Arc;

    let src = "\
class Véh:
    def méth(self):
        def inner():
            return 3
        return inner
class ClassWithAVeryLongNameSoThatItsMethodQualifiedNameDoesNotFitInTheBuffer:
    def fallback(self):
        return 4
";
    let module = mm_parse::parse(src).expect("parses");
    let program = compile(&module, Options::default()).expect("compiles");
    let pooled = program.strings();
    assert!(
        program
            .codes
            .iter()
            .any(|c| &*c.qualname == "Véh.méth.<locals>.inner")
    );
    assert!(
        !pooled
            .iter()
            .any(|s| s == "Véh.méth" || s == "Véh.méth.<locals>.inner")
    );
    assert!(pooled.iter().any(|s| s.ends_with(".fallback")));

    let shared = ["Véh", "méth"];
    let (text, ends) = SharedStrings::build(&shared).expect("small table");
    let strings = SharedStrings::new(&text, &ends);
    let encoded = program.encode_sections(&shared);
    let sections = encoded.each_ref().map(Vec::as_slice);
    let decoded = Program::decode_sections(&sections, strings, &mut { u64::MAX }).expect("decodes");
    assert_eq!(decoded.codes, program.codes);

    let mut deferred = Program::decode_sections_deferred(&sections, strings, &mut { u64::MAX })
        .expect("decodes metadata");
    for (code, original) in deferred.codes.iter_mut().zip(&program.codes) {
        assert!(code.bytecode_deferred());
        Arc::make_mut(code).bytecode.clone_from(&original.bytecode);
    }
    assert_eq!(deferred.codes, program.codes);
}

#[test]
fn sectioned_program_omits_empty_locations_but_keeps_exception_tables() {
    use mm_compile::{SharedStrings, bytecode::Program, section};
    use std::sync::Arc;

    let module = mm_parse::parse("try:\n    f()\nexcept ValueError:\n    g()\n").expect("parses");
    let mut program = compile(&module, Options::default()).expect("compiles");
    for code in &mut program.codes {
        let code = Arc::make_mut(code);
        code.first_line = 0;
        code.positions.clear();
    }
    assert!(program.codes.iter().any(|code| !code.exc_table.is_empty()));
    let decode = |encoded: &[Vec<u8>; section::COUNT]| {
        let sections = encoded.each_ref().map(Vec::as_slice);
        Program::decode_sections(&sections, SharedStrings::default(), &mut { u64::MAX })
            .expect("decodes")
    };

    let compact = program.encode_sections(&[]);
    assert_eq!(decode(&compact).codes, program.codes);
    Arc::make_mut(&mut program.codes[0]).first_line = 17;
    let located = program.encode_sections(&[]);
    assert_eq!(decode(&located).codes, program.codes);
    assert!(compact[section::META].len() < located[section::META].len());
}

#[test]
fn the_live_table_names_the_registers_a_collection_clears() {
    // While `load()` runs, the slot its result goes to and both call
    // windows' reserved registers hold nothing; `len`'s window is live from
    // its callee down, and past the inner window nothing is.
    let module = mm_parse::parse("def load():\n    return []\nn = len(load())\n").expect("parses");
    let program = compile(&module, Options::default()).expect("compiles");
    let code = &program.codes[0];
    let bc = &code.bytecode;
    let calls: Vec<usize> = (0..bc.len())
        .filter(|&pc| code.is_instr_start(pc) && opcode(bc, pc) == op::CALL)
        .collect();
    let [inner, outer] = calls[..] else {
        panic!("two calls:\n{}", disassemble(code));
    };
    let (f, g) = (operand(bc, inner, 0), operand(bc, outer, 0));
    // The registers dead at `pc`, up to the frame's last.
    let dead = |pc: usize| {
        let bits = code.dead_at(u32::try_from(pc).expect("pc"));
        (0..code.nregs as usize)
            .filter(|r| bits[r / 64] >> (r % 64) & 1 != 0)
            .collect::<Vec<_>>()
    };
    assert_eq!(f, g + 3, "{}", disassemble(code));
    assert_eq!(code.nregs as usize, f + 2);
    assert_eq!(dead(inner), [g + 1, g + 2, f + 1]);
    assert_eq!(dead(outer), [g + 1, f, f + 1]);
    // The statement over, all of its registers are.
    assert_eq!(dead(outer + 2), (g..f + 2).collect::<Vec<_>>());

    let module = mm_parse::parse(SRC).expect("parses");
    for code in &compile(&module, Options::default())
        .expect("compiles")
        .codes
    {
        assert!(code.live.first().is_some_and(|e| e.pc == 0));
        assert!(code.live.windows(2).all(|w| w[0].pc < w[1].pc));
        for e in &code.live {
            assert!(code.is_instr_start(e.pc as usize), "{e:?}");
            assert!(u32::from(e.top) <= code.nregs, "{e:?}");
            assert!(e.unset as usize <= code.unset.len(), "{e:?}");
        }
        // A chain goes down the table, so it ends.
        for (i, u) in code.unset.iter().enumerate() {
            assert!(
                u.next as usize <= i && u32::from(u.reg) < code.nregs,
                "{u:?}"
            );
        }
    }
}

#[test]
fn becoming_live_requires_a_store() {
    use mm_compile::{
        bytecode::{Code, LiveEntry},
        live::{LiveError, Rule},
    };

    let code = Code {
        bytecode: vec![u32::from(op::NOP), u32::from(op::RETURN)],
        nregs: 1,
        live: vec![
            LiveEntry {
                pc: 0,
                top: 0,
                unset: 0,
            },
            LiveEntry {
                pc: 1,
                top: 1,
                unset: 0,
            },
        ],
        ..Code::default()
    };
    assert_eq!(
        code.check_live(),
        Err(LiveError {
            rule: Rule::LiveUnstored,
            pc: 0,
            to: 1,
            reg: 0
        })
    );
}

#[test]
fn assemble_maps_byte_pcs_and_rejects_bad_targets() {
    // 0: LDA_SMI 7 (3 bytes) / 3: JUMP_IF_FALSE -> 15 / 8: CALL r1 b0 u2
    // 13: NOP / 14: NOP / 15: FOR_PREP r0 b1 -> 22 / 22: RETURN.
    let bytes = [
        op::LDA_SMI,
        7,
        0,
        op::JUMP_IF_FALSE,
        15,
        0,
        0,
        0,
        op::CALL,
        1,
        0,
        2,
        0,
        op::NOP,
        op::NOP,
        op::FOR_PREP,
        0,
        1,
        22,
        0,
        0,
        0,
        op::RETURN,
    ];
    let (words, map) = assemble(&bytes).expect("assembles");
    assert_eq!(map.len(), bytes.len() + 1);
    // LDA_SMI 1 word, JUMP_IF_FALSE 1, CALL 2 (r, b, then u in the next
    // word), NOP 1, NOP 1, FOR_PREP 2 (j in the next word), RETURN 1.
    let starts = [(0, 0), (3, 1), (8, 2), (13, 4), (14, 5), (15, 6), (22, 8)];
    for (b, w) in starts {
        assert_eq!(map[b], w, "byte {b}");
    }
    assert_eq!(map[bytes.len()], 9);
    assert_eq!(map[1], u32::MAX);
    assert_eq!(
        words,
        [
            u32::from(op::LDA_SMI) | 7 << 8,
            u32::from(op::JUMP_IF_FALSE) | 6 << 8,
            u32::from(op::CALL) | 1 << 8,
            2,
            u32::from(op::NOP),
            u32::from(op::NOP),
            u32::from(op::FOR_PREP) | 1 << 16,
            8,
            u32::from(op::RETURN),
        ]
    );
    // A jump into the middle of an instruction, an unknown opcode and a cut
    // short instruction do not assemble.
    let mut bad = bytes;
    bad[4] = 9;
    assert!(assemble(&bad).is_none());
    assert!(assemble(&[255]).is_none());
    assert!(assemble(&[op::LDA_SMI, 1]).is_none());
}

#[test]
fn call_windows_leave_a_reserved_slot_before_the_arguments() {
    let src = "def f(g, o, a):\n    g(a, 2)\n    o.m(a)\n    g(x=a)\n";
    let module = mm_parse::parse(src).expect("parses");
    let program = compile(&module, Options::default()).expect("compiles");
    let f = program.codes.iter().find(|c| &*c.name == "f").expect("f");
    assert!(f.verify());
    let listing = disassemble(f);
    let ops: Vec<Vec<&str>> = listing
        .lines()
        .map(|l| l.split_whitespace().skip(1).collect())
        .collect();
    // Writes before each call: the callee to `R[r]` (method and self to
    // `R[r]` and `R[r+2]`), arguments from `R[r+2]` (`R[r+3]`), never
    // `R[r+1]`.
    let mut calls = 0;
    for (i, o) in ops.iter().enumerate() {
        let (first_arg, reserved) = match o[0] {
            "CALL" | "CALL_KW" => (2, 1),
            "CALL_METHOD" | "CALL_METHOD_KW" => (3, 1),
            _ => continue,
        };
        calls += 1;
        let r: usize = o[1].parse().expect("r");
        let n: usize = o[2].parse().expect("n");
        let stars: Vec<usize> = ops[..i]
            .iter()
            .rev()
            .take_while(|p| !p[0].starts_with("CALL"))
            .filter(|p| p[0] == "STAR")
            .map(|p| p[1].parse().expect("reg"))
            .collect();
        for k in 0..n {
            assert!(stars.contains(&(r + first_arg + k)), "{listing}");
        }
        assert!(!stars.contains(&(r + reserved)), "{listing}");
        assert!(stars.iter().all(|&s| s < r + first_arg + n), "{listing}");
    }
    assert_eq!(calls, 3, "{listing}");
    assert!(listing.contains("LOAD_METHOD"), "{listing}");
}

#[test]
fn the_unset_table_grows_with_the_code_for_many_captures() {
    // A case of 80 captures, as a sequence, an or-pattern whose first
    // alternative fails after storing them, a class pattern, a mapping
    // with a rest and `as` captures: each capture stored takes the head of
    // the unset chain, so no link is made anew per capture (a first cut
    // made k(k-1)/2 links for k captures, 3,335 for this sequence).
    let names: Vec<String> = (0..80).map(|i| format!("a{i}")).collect();
    let list = names.join(", ");
    // A mapping takes a key register per capture too: 40 of them.
    let keys: Vec<String> = names[..40].iter().map(|n| format!("'{n}': {n}")).collect();
    let cases = [
        format!("[0, {list}]"),
        format!("[1, {list}, 9] | [2, {list}]"),
        format!("C({list})"),
        format!("{{{}, **rest}}", keys.join(", ")),
        format!(
            "[{}]",
            names
                .iter()
                .map(|n| format!("(0 as {n})"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    ];
    for case in cases {
        let src = format!("def f(v):\n    match v:\n        case {case}:\n            return 0\n");
        let module = mm_parse::parse(&src).expect("parses");
        let program =
            compile(&module, Options::default()).unwrap_or_else(|e| panic!("{case}: {e:?}"));
        let f = program
            .codes
            .iter()
            .find(|c| &*c.qualname == "f")
            .expect("f");
        assert!(
            f.unset.len() <= f.bytecode.len(),
            "{case}: {} unset links for {} words",
            f.unset.len(),
            f.bytecode.len()
        );
    }
}

/// A code object's tables are charged by capacity, so its encoding for
/// images carries the room each keeps past its length: also an empty
/// table's, within the decode's budget, and never trusted past it.
#[test]
fn an_encoded_code_keeps_the_room_of_its_tables() {
    use mm_compile::{DecodeError, bytecode::Code};

    let mut code = Code {
        bytecode: Vec::with_capacity(8),
        names: Vec::with_capacity(3),
        freevars: Vec::with_capacity(5),
        live: Vec::with_capacity(4),
        ..Code::default()
    };
    code.bytecode.push(u32::from(op::RETURN));
    code.names.push("n".into());
    let mut bytes = Vec::new();
    code.encode_into(&mut bytes);
    let need = code.buffer_bytes();
    let mut budget = need;
    let decoded = Code::decode_bounded(&mut bytes.as_slice(), &mut budget).expect("decodes");
    assert_eq!(decoded, code);
    assert_eq!(budget, 0, "the decode charges what the code's buffers are");
    assert_eq!(decoded.buffer_bytes(), need);
    for (name, a, b) in [
        ("bytecode", decoded.bytecode.capacity(), 8),
        ("names", decoded.names.capacity(), 3),
        ("freevars", decoded.freevars.capacity(), 5),
        ("live", decoded.live.capacity(), 4),
        ("consts", decoded.consts.capacity(), 0),
    ] {
        assert_eq!(a, b, "{name}");
    }
    let mut budget = need - 1;
    assert_eq!(
        Code::decode_bounded(&mut bytes.as_slice(), &mut budget),
        Err(DecodeError::TooLarge)
    );
    assert_eq!(budget, need - 1);
    // Forged room: the first field is the instructions' spare room as a
    // varint. More than the budget is refused as too large, and more than
    // a length can be as malformed; neither allocates.
    let mut forged = vec![0x80, 0x80, 0x80, 0x80, 0x80, 0x20];
    forged.extend_from_slice(&bytes[1..]);
    let mut budget = 1 << 30;
    assert_eq!(
        Code::decode_bounded(&mut forged.as_slice(), &mut budget),
        Err(DecodeError::TooLarge)
    );
    let mut forged = vec![0xff; 9];
    forged.push(0x01);
    forged.extend_from_slice(&bytes[1..]);
    assert_eq!(
        Code::decode_bounded(&mut forged.as_slice(), &mut budget),
        Err(DecodeError::Invalid)
    );
    assert_eq!(Code::decode(&mut forged.as_slice()), None);
}
