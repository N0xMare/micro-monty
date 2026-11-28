//! Images name a prelude unit's code by the unit's chunk and record
//! offset (`CODE_PRELUDE`, src/snapshot.rs), and the build id covers the
//! packed chunks (the prelude hash), not the unit table. So a prelude edit
//! must either move the hash or leave every unit's record where it was;
//! otherwise an image would restore other code under the same build id.
#![allow(clippy::expect_used, reason = "tests")]

#[path = "../build.rs"]
#[allow(dead_code, reason = "the build script's other parts")]
mod build;

use build::UnitPlaces as Places;

fn places(src: &str) -> Places {
    build::unit_places(src).expect("the prelude builds")
}

/// Every unit's reference in `before` is valid in `after`: the same hash,
/// and each unit of `before` with a record at the same place.
fn refs_stay_valid(before: &Places, after: &Places) -> bool {
    before.0 == after.0
        && before
            .1
            .iter()
            .all(|(n, p)| p.is_none() || after.1.get(n) == Some(p))
}

#[test]
fn a_prelude_edit_moves_the_hash_or_keeps_every_unit_in_place() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/prelude.py"))
        .expect("prelude.py");
    let base = places(&src);
    let target = base
        .1
        .iter()
        .find_map(|(n, p)| p.map(|_| n.clone()))
        .expect("a unit with a record");
    // An alias sorts first and has no record: every unit's index in the
    // table moves (the experiment that found this), but no record does.
    let alias = places(&format!("{src}\naaaa_alias = {target}\n"));
    assert!(
        base.0 != alias.0 || refs_stay_valid(&base, &alias),
        "an alias line moved a unit's record and left the prelude hash"
    );
    // A function before the others moves records, and the hash with them.
    let func = places(&src.replacen(
        "def _khash(",
        "def aaaa_first(x):\n    return x + 1\n\ndef _khash(",
        1,
    ));
    assert!(
        base.0 != func.0 || refs_stay_valid(&base, &func),
        "a new function moved a unit's record and left the prelude hash"
    );
}

#[test]
fn a_prelude_group_never_spills_into_the_next_chunk() {
    let src = |n: usize| {
        format!(
            "# pack: data\nPAYLOAD = {:?}\nTAIL = 0\n# pack: later\nNEXT = 1\n__name__ = 'builtins'\n",
            "x".repeat(n)
        )
    };
    let before = places(&src(4069));
    let full = places(&src(4070));
    assert_eq!(before.1["TAIL"].expect("tail record").0, 0);
    assert_eq!(full.1["TAIL"].expect("tail record").0, 0);
    assert_eq!(before.1["NEXT"].expect("next record").0, 1);
    assert_eq!(full.1["NEXT"], before.1["NEXT"]);
    let error = build::unit_places(&src(4071)).expect_err("the group cannot spill");
    assert!(
        error.contains("# pack: data exceeds 4096 unpacked bytes at TAIL (4097 so far)"),
        "{error}"
    );
}

#[cfg(not(feature = "host-bundle"))]
#[test]
fn a_bundled_builtins_module_can_override_a_method_twin() {
    use mm_compile::{Options, bytecode::Program, compile, pack::pack};
    use mm_engine::{Exit, StdModule, Vm, VmConfig};

    fn program(src: &str) -> Program {
        compile(&mm_parse::parse(src).expect("parses"), Options::default()).expect("compiles")
    }

    let code = pack(&program("def _str_join(args):\n    return 'module twin'\n").encode());
    let modules = Box::leak(Box::new([StdModule {
        name: "builtins",
        code: Box::leak(code.into_boxed_slice()),
        packing: None,
    }]));
    let mut vm = Vm::new(VmConfig {
        stdlib: modules,
        ..VmConfig::default()
    })
    .expect("vm");
    let src = "\
def join():
    return ','.join(x for x in ('a', 'b'))
assert join() == 'a,b', 'before import'
import builtins
assert join() == 'module twin', 'after import'
builtins._str_join = lambda args: 'rebound'
assert join() == 'rebound', 'after rebind'
";
    let entry = vm.load(&program(src), "twin.py", src).expect("loads");
    let exit = vm.run(entry);
    assert!(
        matches!(exit, Exit::Complete(_)),
        "{exit:?}: {:?}",
        vm.exception_parts(vm.exception())
    );
}
