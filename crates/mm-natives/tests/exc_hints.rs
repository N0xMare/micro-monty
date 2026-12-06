//! Unit tests for cold exception rendering and redirect hints in `mm-natives`.

#![allow(clippy::expect_used, clippy::panic, reason = "tests")]

use mm_engine::{Exit, StdModule, Vm, VmConfig};

/// The last line of the report of `src`'s uncaught exception, run on a
/// VM whose stdlib is `stdlib`.
fn report(stdlib: &'static [StdModule], src: &str) -> String {
    let compile = |src: &str| {
        mm_compile::compile(
            &mm_parse::parse(src).expect("parses"),
            mm_compile::Options::default(),
        )
        .expect("compiles")
    };
    let mut vm = Vm::new(VmConfig {
        stdlib,
        natives: &mm_natives::BUNDLE,
        ..VmConfig::default()
    })
    .expect("vm");
    let entry = vm.load(&compile(src), "t.py", src).expect("loads");
    let exit = vm.run(entry);
    assert!(matches!(exit, Exit::Error), "{src}: {exit:?}");
    let exc = vm.exception();
    let text = vm.render_exception(exc, false);
    String::from(text.lines().last().unwrap_or_default())
}

/// The hint names a module `import` finds in this session: one the
/// session's stdlib adds is named, the same name without it is not.
#[test]
fn a_name_error_names_a_module_only_where_it_imports() {
    let program = mm_compile::compile(
        &mm_parse::parse("x = 1\n").expect("parses"),
        mm_compile::Options::default(),
    )
    .expect("compiles");
    let stdlib: &'static [StdModule] = Box::leak(Box::new([StdModule {
        name: "cmd",
        code: Box::leak(mm_compile::pack::pack(&program.encode()).into_boxed_slice()),
        packing: None,
    }]));
    assert_eq!(report(&[], "cmd"), "NameError: name 'cmd' is not defined");
    assert_eq!(
        report(stdlib, "cmd"),
        "NameError: name 'cmd' is not defined. Did you forget to import 'cmd'?"
    );
    // `math` is the engine's own, in every build.
    assert_eq!(
        report(&[], "math"),
        "NameError: name 'math' is not defined. Did you forget to import 'math'?"
    );
    assert_eq!(report(&[], "_mm"), "NameError: name '_mm' is not defined");
}
