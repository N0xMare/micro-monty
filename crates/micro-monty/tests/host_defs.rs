//! Host modules (typed and untyped functions, classes, constants), their
//! ids and stubs, and session templates.

#![allow(clippy::expect_used, clippy::panic, reason = "tests")]

use micro_monty::{
    DefineError, Engine, EngineConfig, HostArgs, HostClass, HostFunctionRef, HostModule, HostParam,
    HostSignature, HostValue, ParamKind, Progress, Resume, Session, SessionTemplate, SnapshotError,
};
use std::{
    fmt::Write as _,
    sync::{Arc, Mutex},
};

fn param(name: &str, annotation: &str, default: Option<HostValue>, kind: ParamKind) -> HostParam {
    HostParam {
        name: name.to_owned(),
        annotation: annotation.to_owned(),
        default,
        kind,
    }
}

/// `read(path: str, n: float = 1.5, *, limit: int | None = None) -> str`.
fn read_sig(name: &str) -> HostSignature {
    HostSignature {
        name: name.to_owned(),
        params: vec![
            param("path", "str", None, ParamKind::PositionalOrKeyword),
            param(
                "n",
                "float",
                Some(HostValue::Float(1.5)),
                ParamKind::PositionalOrKeyword,
            ),
            param(
                "limit",
                "int | None",
                Some(HostValue::None),
                ParamKind::KeywordOnly,
            ),
        ],
        returns: "str".to_owned(),
        doc: "Read a file.".to_owned(),
        dict_as_kwargs: false,
    }
}

/// Module `name` with these functions and classes.
fn module(name: &str, functions: Vec<HostSignature>, classes: Vec<HostClass>) -> HostModule {
    HostModule {
        name: name.to_owned(),
        functions,
        classes,
        constants: Vec::new(),
        exceptions: Vec::new(),
    }
}

fn session(engine: &Engine, out: &Arc<Mutex<String>>) -> Session {
    let mut s = Session::new(engine).expect("session");
    let sink = Arc::clone(out);
    s.set_output(Box::new(move |t: &str| {
        sink.lock().expect("output lock").push_str(t);
    }));
    s
}

/// Runs `src`, answering every host call with `answer(name, args)`;
/// returns the calls seen and the final progress.
fn run(
    engine: &Engine,
    s: &mut Session,
    src: &str,
    answer: &dyn Fn(&str, &[HostValue]) -> HostValue,
) -> (Vec<(String, Vec<HostValue>, usize)>, Progress) {
    let code = engine.compile(src, "cell.py").expect("compiles");
    let mut calls = Vec::new();
    let mut p = s.start(&code);
    while let Progress::HostCall {
        name, args, kwargs, ..
    } = p
    {
        let v = answer(&name, &args);
        calls.push((name, args, kwargs.len()));
        p = s.resume(Resume::Value(v)).expect("resumes");
    }
    (calls, p)
}

fn str_(s: &str) -> HostValue {
    HostValue::Str(s.to_owned())
}

#[test]
fn typed_functions_bind_check_and_pass_parameters_in_order() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    s.define(&module("", vec![read_sig("read")], vec![]))
        .expect("defined");
    let src = "\
r = [read('a'), read(limit=3, path='b'), read('c', 2), read('d', True, limit=None)]
for call in [lambda: read(), lambda: read(1), lambda: read('x', 'y'),
             lambda: read('x', limit='3'), lambda: read('x', 1, 2),
             lambda: read('x', size=1), lambda: read('x', limit=True)]:
    try:
        call()
        print('ok')
    except TypeError as e:
        print('TypeError', e)
print(read.__name__, read.__doc__)
r
";
    let (calls, p) = run(&engine, &mut s, src, &|_, args| match &args[0] {
        HostValue::Str(p) => HostValue::Str(p.to_uppercase()),
        _ => HostValue::None,
    });
    let args: Vec<Vec<HostValue>> = calls.iter().map(|c| c.1.clone()).collect();
    assert_eq!(
        args,
        [
            vec![str_("a"), HostValue::Float(1.5), HostValue::None],
            vec![str_("b"), HostValue::Float(1.5), HostValue::Int(3)],
            vec![str_("c"), HostValue::Int(2), HostValue::None],
            vec![str_("d"), HostValue::Bool(true), HostValue::None],
            // `limit=True` passes: bool is an int.
            vec![str_("x"), HostValue::Float(1.5), HostValue::Bool(true)],
        ]
    );
    assert!(calls.iter().all(|c| c.0 == "read" && c.2 == 0), "{calls:?}");
    assert!(
        matches!(&p, Progress::Complete(Some(c)) if c.repr == "['A', 'B', 'C', 'D']"),
        "{p:?}"
    );
    // CPython's messages for a `def read(path, n=1.5, *, limit=None)`.
    assert_eq!(
        out.lock().expect("output lock").as_str(),
        "\
TypeError read() missing 1 required positional argument: 'path'
TypeError read() argument 'path' must be str, not int
TypeError read() argument 'n' must be float, not str
TypeError read() argument 'limit' must be int | None, not str
TypeError read() takes from 1 to 2 positional arguments but 3 were given
TypeError read() got an unexpected keyword argument 'size'
ok
read Read a file.
"
    );
}

#[test]
fn a_type_error_points_at_the_caller_and_definitions_survive_reset_and_restore() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    s.define(&module(
        "fs",
        vec![read_sig("read"), HostSignature::any("stat")],
        vec![],
    ))
    .expect("defined");
    let bad = "import fs\n\ndef f():\n    return fs.read(7)\n\nf()\n";
    let check = |s: &mut Session| {
        let (calls, p) = run(&engine, s, bad, &|_, _| HostValue::None);
        assert_eq!(calls, []);
        let Progress::Error(e) = p else {
            panic!("{p:?}")
        };
        assert_eq!(
            e.traceback,
            "Traceback (most recent call last):\n  File \"cell.py\", line 6, in <module>\n    f()\n    \
             ~^^\n  File \"cell.py\", line 4, in f\n    return fs.read(7)\n           \
             ~~~~~~~^^^\nTypeError: read() argument 'path' must be str, not int\n"
        );
        let (calls, _) = run(
            &engine,
            s,
            "import fs\nfs.read('p')\nfs.stat('q')",
            &|_, _| HostValue::None,
        );
        let names: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(names, ["fs.read", "fs.stat"]);
    };
    check(&mut s);
    s.reset().expect("reset");
    check(&mut s);
    let image = s.snapshot().expect("snapshot");
    let mut restored = engine.restore(&image).expect("restores");
    check(&mut restored);
}

fn entry_class() -> HostClass {
    HostClass {
        name: "Entry".to_owned(),
        fields: vec![
            ("path".to_owned(), "str".to_owned()),
            ("size".to_owned(), "int".to_owned()),
        ],
        methods: vec![HostSignature {
            name: "read".to_owned(),
            params: vec![param(
                "limit",
                "int",
                Some(HostValue::Int(10)),
                ParamKind::PositionalOrKeyword,
            )],
            returns: "Entry".to_owned(),
            doc: String::new(),
            dict_as_kwargs: false,
        }],
        doc: "A directory entry.".to_owned(),
    }
}

fn entry(path: &str, size: i64) -> HostValue {
    HostValue::Object {
        class: "files.Entry".to_owned(),
        fields: vec![
            ("path".to_owned(), str_(path)),
            ("size".to_owned(), HostValue::Int(size)),
        ],
    }
}

/// A stop's host call is kept in the session (`Session::pending`) and in
/// its snapshot with every kind of argument intact: a host-class object, a
/// named tuple, and each placeholder lenient arguments leave in place (one
/// call each, as all but `Opaque` stop the conversion).
#[test]
fn a_pending_call_keeps_every_kind_of_argument_across_a_restore() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    s.define(&module(
        "files",
        vec![HostSignature::any("fetch")],
        vec![entry_class()],
    ))
    .expect("defined");
    s.set_host_args(HostArgs {
        max_bytes: 200,
        max_depth: 20,
        lenient: true,
    });
    let src = "\
import collections
from files import Entry, fetch
P = collections.namedtuple('P', 'x y')
deep = 1
for _ in range(30):
    deep = [deep]
fetch(Entry('a.txt', 3), P(1, 'b'), {1, 2}, {1: 'a'})
fetch(deep)
fetch('x' * 300)
";
    let mut kinds = String::new();
    let mut p = s.start(&engine.compile(src, "pending.py").expect("compiles"));
    while let Progress::HostCall { args, .. } = &p {
        write!(kinds, "{args:?}").expect("string");
        assert_eq!(s.pending().as_ref(), Some(&p));
        let restored = engine
            .restore(&s.snapshot().expect("snapshot"))
            .expect("restores");
        assert_eq!(restored.pending().as_ref(), Some(&p));
        p = s.resume(Resume::Value(HostValue::None)).expect("resumes");
    }
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    for kind in [
        "Object",
        "Record",
        "Opaque",
        "KeyNotStr",
        "TooDeep",
        "TooLarge",
    ] {
        assert!(kinds.contains(kind), "{kind} in {kinds}");
    }
}

#[test]
fn host_classes_cross_the_boundary_as_objects() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    let size_of = HostSignature {
        name: "size_of".to_owned(),
        params: vec![param("e", "Entry", None, ParamKind::PositionalOrKeyword)],
        returns: "int".to_owned(),
        doc: String::new(),
        dict_as_kwargs: false,
    };
    s.define(&module(
        "files",
        vec![HostSignature::any("listdir"), size_of],
        vec![entry_class()],
    ))
    .expect("defined");
    let src = "\
from files import Entry, listdir, size_of
e = Entry('a.txt', 3)
print(e, e.path, e.size, e == Entry('a.txt', 3), hash(e) == hash(Entry('a.txt', 3)))
print(type(e).__name__, type(e).__module__, Entry.__doc__, isinstance(e, tuple))
try:
    e.size = 4
except AttributeError as x:
    print('AttributeError', x)
match e:
    case Entry(path, size):
        print('matched', path, size)
first = listdir('/')[0]
print(type(first) is Entry, first.size, first)
nxt = first.read()
print(nxt.path, nxt.read(limit=2).size)
try:
    size_of('not an entry')
except TypeError as x:
    print('TypeError', x)
size_of(e)
e
";
    let (calls, p) = run(&engine, &mut s, src, &|name, args| match name {
        "files.listdir" => HostValue::List(vec![entry("b.txt", 5)]),
        "files.Entry.read" => match &args[1] {
            HostValue::Int(n) => entry("next.txt", *n),
            _ => HostValue::None,
        },
        "files.size_of" => HostValue::Int(3),
        _ => HostValue::None,
    });
    assert_eq!(
        calls
            .iter()
            .map(|c| (c.0.as_str(), c.1.clone()))
            .collect::<Vec<_>>(),
        [
            ("files.listdir", vec![str_("/")]),
            (
                "files.Entry.read",
                vec![entry("b.txt", 5), HostValue::Int(10)]
            ),
            (
                "files.Entry.read",
                vec![entry("next.txt", 10), HostValue::Int(2)]
            ),
            ("files.size_of", vec![entry("a.txt", 3)]),
        ]
    );
    let Progress::Complete(Some(c)) = &p else {
        panic!("{p:?}")
    };
    assert_eq!(c.value, Some(entry("a.txt", 3)));
    assert_eq!(
        out.lock().expect("output lock").as_str(),
        "\
Entry(path='a.txt', size=3) a.txt 3 True True
Entry files A directory entry. True
AttributeError cannot assign to field 'size'
matched a.txt 3
True 5 Entry(path='b.txt', size=5)
next.txt 2
TypeError size_of() argument 'e' must be Entry, not str
"
    );
}

#[test]
fn objects_of_unknown_classes_or_with_wrong_fields_raise() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    s.define(&module("files", vec![], vec![entry_class()]))
        .expect("module");
    s.define(&module("", vec![HostSignature::any("get")], vec![]))
        .expect("defined");
    let answers = [
        HostValue::Object {
            class: "files.Nope".to_owned(),
            fields: vec![],
        },
        HostValue::Object {
            class: "files.Entry".to_owned(),
            fields: vec![("path".to_owned(), str_("a"))],
        },
        // Fields must come in the class's order.
        HostValue::Object {
            class: "files.Entry".to_owned(),
            fields: vec![
                ("size".to_owned(), HostValue::Int(1)),
                ("path".to_owned(), str_("p")),
            ],
        },
        entry("p", 1),
    ];
    for (answer, want) in answers.iter().zip([
        "TypeError: unknown host class\n",
        "TypeError: host object fields differ from its class's, in order\n",
        "TypeError: host object fields differ from its class's, in order\n",
        "",
    ]) {
        let code = engine.compile("print(get())", "cell.py").expect("compiles");
        let p = s.start(&code);
        assert!(matches!(p, Progress::HostCall { .. }), "{p:?}");
        match s.resume(Resume::Value(answer.clone())).expect("resumes") {
            Progress::Error(e) => assert!(e.traceback.ends_with(want), "{}", e.traceback),
            Progress::Complete(_) => assert_eq!(want, ""),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(
        out.lock().expect("output lock").as_str(),
        "Entry(path='p', size=1)\n"
    );
}

#[test]
fn definitions_are_checked_before_anything_runs() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    let mut bad = read_sig("read");
    bad.params[0].name = "import".to_owned();
    for (sig, msg) in [
        (read_sig("m.read"), "invalid function name \"m.read\""),
        (read_sig("bad name"), "invalid function name \"bad name\""),
        (read_sig("_host_x"), "invalid function name \"_host_x\""),
        (
            HostSignature {
                params: vec![
                    param(
                        "a",
                        "",
                        Some(HostValue::None),
                        ParamKind::PositionalOrKeyword,
                    ),
                    param("b", "", None, ParamKind::PositionalOrKeyword),
                ],
                ..read_sig("f")
            },
            "a parameter without a default follows one with a default",
        ),
        (
            HostSignature {
                params: vec![param("a", "", None, ParamKind::VarPositional)],
                ..read_sig("f")
            },
            "f: *args and **kwargs are only supported as the untyped form (*args, **kwargs)",
        ),
    ] {
        let e = s
            .define(&module("", vec![sig], vec![]))
            .expect_err("refused");
        assert_eq!(e, DefineError::Invalid(msg.to_owned()));
    }
    let twice = HostModule {
        constants: vec![("read".to_owned(), HostValue::None)],
        ..module("m", vec![read_sig("read")], vec![])
    };
    assert_eq!(
        s.define(&twice).expect_err("refused").to_string(),
        "\"read\" is defined twice"
    );
    assert_eq!(
        s.define(&module("a-b", vec![], vec![]))
            .expect_err("refused")
            .to_string(),
        "invalid module name \"a-b\""
    );
    // A keyword is no parameter name, and nothing is defined.
    let e = s
        .define(&module("", vec![bad], vec![]))
        .expect_err("refused");
    assert_eq!(
        e,
        DefineError::Invalid("invalid parameter name \"import\": a Python keyword".to_owned())
    );
    assert_eq!(s.host_modules(), []);
    // Not while a cell is stopped.
    s.define(&module("", vec![HostSignature::any("wait")], vec![]))
        .expect("defined");
    let code = engine.compile("wait()", "cell.py").expect("compiles");
    assert!(matches!(s.start(&code), Progress::HostCall { .. }));
    let e = s
        .define(&module("", vec![read_sig("read")], vec![]))
        .expect_err("refused");
    assert_eq!(e, DefineError::Busy);
    assert!(e.to_string().contains("while a cell is stopped"), "{e}");
}

#[test]
fn stubs_render_every_host_definition() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    let builtins = module(
        "",
        vec![
            HostSignature::any("plain"),
            read_sig("read"),
            HostSignature::any("os.getenv"),
        ],
        vec![],
    );
    s.define(&builtins).expect("defined");
    let files = HostModule {
        constants: vec![("ROOT".to_owned(), str_("/"))],
        ..module(
            "files",
            vec![HostSignature::any("listdir")],
            vec![entry_class()],
        )
    };
    s.define(&files).expect("module");
    // The definitions come back as given, for stubs or serialization.
    assert_eq!(s.host_modules(), [builtins, files]);
    let stubs = s.stubs();
    assert_eq!(
        stubs,
        [
            (
                String::new(),
                "from typing import Any\n\n\
                 def plain(*args: Any, **kwargs: Any) -> Any: ...\n\
                 def read(path: str, n: float = ..., *, limit: int | None = ...) -> str:\n    \
                 \"\"\"Read a file.\"\"\"\n"
                    .to_owned()
            ),
            (
                "files".to_owned(),
                "from typing import Any\n\nROOT: str\n\
                 class Entry:\n    \"\"\"A directory entry.\"\"\"\n    path: str\n    size: int\n    \
                 def __init__(self, path: str, size: int) -> None: ...\n    \
                 def read(self, limit: int = ...) -> Entry: ...\n\
                 def listdir(*args: Any, **kwargs: Any) -> Any: ...\n"
                    .to_owned()
            ),
        ]
    );
}

#[test]
fn templates_start_independent_sessions_in_the_saved_state() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    s.define(&module("", vec![read_sig("read")], vec![]))
        .expect("typed");
    let boot = engine
        .compile("def helper(p):\n    return read(p)\nstate = []", "boot.py")
        .expect("compiles");
    assert!(matches!(s.start(&boot), Progress::Complete(_)));
    let template = SessionTemplate::capture(&engine, &mut s).expect("captured");
    let template = SessionTemplate::from_image(&engine, template.image().to_vec()).expect("loads");
    let mut first = template.instantiate().expect("first");
    let mut second = template.instantiate().expect("second");
    let (calls, p) = run(
        &engine,
        &mut first,
        "state.append(1)\nhelper('x')",
        &|_, _| str_("X"),
    );
    assert_eq!(calls.len(), 1);
    assert!(
        matches!(&p, Progress::Complete(Some(c)) if c.repr == "'X'"),
        "{p:?}"
    );
    let (_, p) = run(&engine, &mut second, "state", &|_, _| HostValue::None);
    assert!(
        matches!(&p, Progress::Complete(Some(c)) if c.repr == "[]"),
        "{p:?}"
    );
    // Not with a stopped cell.
    let code = engine.compile("read('p')", "cell.py").expect("compiles");
    assert!(matches!(s.start(&code), Progress::HostCall { .. }));
    assert_eq!(
        SessionTemplate::capture(&engine, &mut s).expect_err("busy"),
        SnapshotError::Busy
    );
}

#[test]
fn defining_a_module_replaces_it_whole() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    let first = HostModule {
        constants: vec![("K".to_owned(), HostValue::Int(1))],
        ..module(
            "files",
            vec![HostSignature::any("old"), read_sig("read")],
            vec![entry_class()],
        )
    };
    s.define(&first).expect("first");
    s.define(&module("", vec![HostSignature::any("gone")], vec![]))
        .expect("builtins");
    let probe = "\
import files
print([n for n in ['Entry', 'K', 'old', 'read'] if hasattr(files, n)])
try:
    gone
except NameError as e:
    print('NameError', e)
";
    let (_, p) = run(&engine, &mut s, probe, &|_, _| HostValue::None);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    // The second definition has no `old`, `Entry` or `K`, and `read` is
    // untyped now; the builtins lose `gone`.
    s.define(&module("files", vec![HostSignature::any("read")], vec![]))
        .expect("second");
    s.define(&module("", vec![], vec![])).expect("builtins");
    let (calls, p) = run(
        &engine,
        &mut s,
        &format!("{probe}files.read(1, x=2)"),
        &|_, _| HostValue::None,
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(
        calls,
        [("files.read".to_owned(), vec![HostValue::Int(1)], 1)]
    );
    assert_eq!(
        out.lock().expect("output lock").as_str(),
        "\
['Entry', 'K', 'old', 'read']
['read']
NameError name 'gone' is not defined
"
    );
}

#[test]
fn host_calls_carry_ids_that_survive_redefinition_snapshots_and_templates() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    let files = module(
        "files",
        vec![HostSignature::any("listdir"), read_sig("read")],
        vec![entry_class()],
    );
    let pairs = |refs: Vec<HostFunctionRef>| -> Vec<(String, u32)> {
        refs.into_iter().map(|f| (f.name, f.id)).collect()
    };
    let ids = pairs(s.define(&files).expect("files"));
    let names: Vec<&str> = ids.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["files.listdir", "files.read", "files.Entry.read"]);
    let builtins = pairs(
        s.define(&module("", vec![HostSignature::any("get")], vec![]))
            .expect("builtins"),
    );
    let mut all = ids.clone();
    all.extend(builtins);
    let distinct: std::collections::BTreeSet<u32> = all.iter().map(|(_, id)| *id).collect();
    assert_eq!(distinct.len(), all.len(), "{all:?}");
    for (name, id) in &all {
        assert_eq!(s.host_function_id(name), Some(*id));
        assert_eq!(s.host_function_name(*id), Some(name.as_str()));
    }
    // Redefining keeps every id; a new function gets a new one.
    let mut more = files.clone();
    more.functions.insert(0, HostSignature::any("stat"));
    let again = pairs(s.define(&more).expect("again"));
    assert_eq!(again[1..], ids[..]);
    assert!(!distinct.contains(&again[0].1));
    let expected: Vec<(String, u32)> = all.clone();

    // Every call reports its function's id, in this session and after a
    // snapshot or a template, mid-cell too.
    let src = "\
import files
get()
files.listdir('/')
e = files.Entry('a', 1)
e.read()
files.read('p')
";
    let code = engine.compile(src, "cell.py").expect("compiles");
    let id_of = |n: &str| expected.iter().find(|(m, _)| m == n).map(|(_, id)| *id);
    let drive = |s: &mut Session, mut p: Progress, seen: &mut Vec<(String, u32)>| {
        while let Progress::HostCall { name, function, .. } = &p {
            seen.push((name.clone(), *function));
            let answer = if name == "files.Entry.read" {
                entry("b", 2)
            } else {
                HostValue::None
            };
            p = s.resume(Resume::Value(answer)).expect("resumes");
        }
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    };
    let mut seen = Vec::new();
    let p = s.start(&code);
    // Park at the first call, continue in a restored copy.
    let image = s.snapshot().expect("snapshot");
    drive(&mut s, p, &mut seen);
    let mut restored = engine.restore(&image).expect("restores");
    let mut seen_restored = Vec::new();
    let first = restored
        .resume(Resume::Value(HostValue::None))
        .expect("resumes");
    seen_restored.push(("get".to_owned(), id_of("get").expect("id")));
    drive(&mut restored, first, &mut seen_restored);
    let template = SessionTemplate::capture(&engine, &mut restored).expect("template");
    let mut fresh = template.instantiate().expect("instance");
    let mut seen_template = Vec::new();
    let p = fresh.start(&code);
    drive(&mut fresh, p, &mut seen_template);
    assert_eq!(fresh.host_function_id("files.read"), id_of("files.read"));
    for run in [&seen, &seen_restored, &seen_template] {
        let want: Vec<(String, u32)> = ["get", "files.listdir", "files.Entry.read", "files.read"]
            .iter()
            .map(|n| ((*n).to_owned(), id_of(n).expect("id")))
            .collect();
        assert_eq!(*run, want);
    }
}

#[test]
fn dict_as_kwargs_binds_one_dict_as_keywords_and_checks_as_usual() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    let flagged = HostSignature {
        dict_as_kwargs: true,
        ..read_sig("read")
    };
    let entry = HostClass {
        name: "Entry".into(),
        fields: vec![("path".into(), "str".into())],
        methods: vec![HostSignature {
            dict_as_kwargs: true,
            ..read_sig("read")
        }],
        doc: String::new(),
    };
    s.define(&module("fs", vec![flagged, read_sig("plain")], vec![entry]))
        .expect("defined");
    let src = "\
import fs
r = [fs.read({'path': 'a', 'limit': 3}), fs.read('b'), fs.Entry('e').read({'path': 'd', 'n': 2})]
for call in [lambda: fs.read({'path': 1}), lambda: fs.read({'nope': 1}),
             lambda: fs.plain({'path': 'x'}),
             # With other arguments, a dict is the first parameter itself.
             lambda: fs.read({'path': 'x'}, limit=1)]:
    try:
        call()
        print('ok')
    except TypeError as e:
        print('TypeError', e)
print(fs.read.__name__, fs.read.__qualname__, fs.read.__module__, fs.read.__doc__)
r
";
    let (calls, p) = run(&engine, &mut s, src, &|_, _| HostValue::None);
    let args: Vec<Vec<HostValue>> = calls.iter().map(|c| c.1.clone()).collect();
    let entry_obj = HostValue::Object {
        class: "fs.Entry".into(),
        fields: vec![("path".into(), str_("e"))],
    };
    assert_eq!(
        args,
        [
            vec![str_("a"), HostValue::Float(1.5), HostValue::Int(3)],
            vec![str_("b"), HostValue::Float(1.5), HostValue::None],
            vec![entry_obj, str_("d"), HostValue::Int(2), HostValue::None],
        ]
    );
    assert!(matches!(p, Progress::Complete(Some(_))), "{p:?}");
    assert_eq!(
        out.lock().expect("output").as_str(),
        "TypeError read() argument 'path' must be str, not int\n\
         TypeError read() got an unexpected keyword argument 'nope'\n\
         TypeError plain() argument 'path' must be str, not dict\n\
         TypeError read() argument 'path' must be str, not dict\n\
         read read fs Read a file.\n"
    );
}

#[test]
fn host_functions_have_doc_name_module_dir_and_help() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    let lookup = HostSignature {
        doc: "Look a key up.".into(),
        ..HostSignature::any("lookup")
    };
    s.define(&HostModule {
        constants: vec![("ROOT".into(), str_("/"))],
        ..module("fs", vec![read_sig("read"), lookup], vec![])
    })
    .expect("defined");
    s.define(&HostModule::untyped("", &["ping"]))
        .expect("defined");
    let src = "\
import fs
for f in (fs.read, fs.lookup, ping):
    print(f.__name__, f.__module__, f.__doc__)
print([n for n in dir(fs) if not n.startswith('_')])
help(fs.read)
help(fs.lookup)
help(fs)
";
    let (calls, p) = run(&engine, &mut s, src, &|_, _| HostValue::None);
    assert_eq!(calls.len(), 0);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(
        out.lock().expect("output").as_str(),
        "read fs Read a file.\n\
         lookup fs Look a key up.\n\
         ping builtins None\n\
         ['ROOT', 'lookup', 'read']\n\
         def read(path: str, n: float = ..., *, limit: int | None = ...) -> str:\n    \"\"\"Read a file.\"\"\"\n\
         def lookup(*args: Any, **kwargs: Any) -> Any:\n    \"\"\"Look a key up.\"\"\"\n\
         from typing import Any\n\nROOT: str\n\
         def read(path: str, n: float = ..., *, limit: int | None = ...) -> str:\n    \"\"\"Read a file.\"\"\"\n\
         def lookup(*args: Any, **kwargs: Any) -> Any:\n    \"\"\"Look a key up.\"\"\"\n"
    );
}

#[test]
fn a_module_named_like_a_bundled_one_is_refused() {
    let engine = Engine::new(EngineConfig::default());
    let mut s = Session::new(&engine).expect("session");
    for name in [
        "json",
        "json.decoder",
        "math",
        "_mm",
        "builtins",
        "collections",
    ] {
        let e = s
            .define(&HostModule::untyped(name, &["f"]))
            .expect_err(name);
        assert!(
            matches!(&e, DefineError::Invalid(m) if m.contains("micro-monty has a module of that name")),
            "{name}: {e:?}"
        );
    }
    assert_eq!(s.host_modules(), []);
    // A name under a bundled package that is not one of its modules, or
    // that only starts like one, is the host's.
    for name in ["json.tools", "jsonish", "tools.json"] {
        s.define(&HostModule::untyped(name, &["f"])).expect(name);
    }
}

#[test]
fn modules_with_many_typed_functions_methods_and_exceptions_define() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    let functions: Vec<HostSignature> = (0..600).map(|i| read_sig(&format!("f{i}"))).collect();
    let class = HostClass {
        name: "Big".to_owned(),
        fields: vec![("x".to_owned(), "int".to_owned())],
        methods: (0..300).map(|i| read_sig(&format!("m{i}"))).collect(),
        ..HostClass::default()
    };
    let module = HostModule {
        exceptions: (0..300)
            .map(|i| micro_monty::HostException {
                name: format!("E{i}"),
                ..micro_monty::HostException::default()
            })
            .collect(),
        ..module("big", functions, vec![class])
    };
    let refs = s.define(&module).expect("defined");
    assert_eq!(refs.len(), 900);
    let code = engine
        .compile(
            "import big\n\
             try:\n    big.f599(1)\nexcept TypeError as e:\n    print(e)\n\
             try:\n    big.Big(1).m299(2)\nexcept TypeError as e:\n    print(e)\n\
             print(issubclass(big.E299, Exception), big.E299.__module__)",
            "big.py",
        )
        .expect("compiles");
    assert!(matches!(s.start(&code), Progress::Complete(_)));
    assert_eq!(
        out.lock().expect("output").as_str(),
        "f599() argument 'path' must be str, not int\n\
         Big.m299() argument 'path' must be str, not int\n\
         True big\n"
    );
}

#[test]
fn engines_from_with_limits_share_the_module_cache() {
    let engine = Engine::new(EngineConfig::default());
    let small = engine.with_limits(engine.limits().with_memory(8 << 20));
    assert_eq!(small.limits().memory, 8 << 20);
    let mut s = Session::new(&small).expect("session");
    let code = small.compile("import bisect", "b.py").expect("compiles");
    assert!(matches!(s.start(&code), Progress::Complete(_)));
    assert!(engine.module_cache_bytes() > 0);
    assert_eq!(engine.module_cache_bytes(), small.module_cache_bytes());
}

/// `files` (`read`, `Entry`) and `tools.check(e: files.Entry)`, whose
/// check refers to another module's class, defined on `engine`.
fn checked_tools(engine: &Engine, out: &Arc<Mutex<String>>) -> Session {
    let check = HostSignature {
        name: "check".to_owned(),
        params: vec![param(
            "e",
            "files.Entry",
            None,
            ParamKind::PositionalOrKeyword,
        )],
        ..HostSignature::default()
    };
    let mut s = session(engine, out);
    s.define(&module(
        "files",
        vec![read_sig("read")],
        vec![entry_class()],
    ))
    .expect("files");
    s.define(&module("tools", vec![check], Vec::new()))
        .expect("tools");
    s
}

/// Runs `src` in `s` (output to `out`, every call answered 7); returns
/// the output and the number of host calls.
fn checked_run(
    engine: &Engine,
    s: &mut Session,
    out: &Arc<Mutex<String>>,
    src: &str,
) -> (String, usize) {
    out.lock().expect("output lock").clear();
    let sink = Arc::clone(out);
    s.set_output(Box::new(move |t: &str| {
        sink.lock().expect("output lock").push_str(t);
    }));
    let (calls, p) = run(engine, s, src, &|_, _| HostValue::Int(7));
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    let text = out.lock().expect("output lock").clone();
    (text, calls.len())
}

const CHECKED: &str = "\
import tools, files
try:
    tools.check('x')
except TypeError as x:
    print(x)
tools.check(files.Entry('a', 1))
";

#[test]
#[allow(clippy::too_many_lines, reason = "end-to-end host snapshot probe")]
fn host_classes_and_exceptions_compile_zero_code_and_restore_anywhere() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let cached = engine.module_cache_bytes();
    // Typed functions and host exceptions need neither compiled host code nor
    // any prelude unpack.
    let mut exc_only = session(&engine, &out);
    exc_only
        .define(&HostModule {
            name: "errs".into(),
            functions: vec![read_sig("read")],
            exceptions: vec![micro_monty::HostException {
                name: "Boom".into(),
                base: micro_monty::HostErrorKind::RuntimeError,
                doc: "Boom.".into(),
            }],
            ..HostModule::default()
        })
        .expect("defines");
    assert_eq!(
        engine.module_cache_bytes(),
        cached,
        "typed functions and exceptions add zero cached code"
    );

    // Host classes share the three prelude helpers (`_host_repr`/`__setattr__`/
    // `__delattr__`), unpacking that prelude chunk once across ALL modules and
    // compiling zero per-module Python code.
    let mut s = checked_tools(&engine, &out);
    let after_first = engine.module_cache_bytes();
    let mut other = session(&engine, &out);
    other
        .define(&module("other", vec![], vec![point_class()]))
        .expect("other");
    assert_eq!(
        engine.module_cache_bytes(),
        after_first,
        "another module's HostClass compiles zero code"
    );
    let expected = (
        "check() argument 'e' must be files.Entry, not str\n".to_owned(),
        1,
    );
    assert_eq!(checked_run(&engine, &mut s, &out, CHECKED), expected);

    // Images carry no generated source or host code; any Engine of the build
    // restores them directly without compiling anything.
    let image = s.snapshot().expect("snapshot");
    assert!(!image.windows(15).any(|w| w == b"def _host_make("));
    let cold = Engine::new(EngineConfig::default());
    for e in [
        &engine,
        &cold,
        &Engine::with_module_cache(EngineConfig::default(), 0),
    ] {
        let mut r = e.restore(&image).expect("restores");
        assert_eq!(checked_run(e, &mut r, &out, CHECKED), expected);
    }

    // Parked at a typed function's host call: resumes cleanly after restore on
    // any fresh or uncached Engine.
    let call = engine
        .compile(
            "import tools, files\nprint(tools.check(files.Entry('a', 1)) + 1)\n",
            "p.py",
        )
        .expect("compiles");
    assert!(matches!(s.start(&call), Progress::HostCall { .. }));
    let parked = s.snapshot().expect("snapshot");
    for e in [
        &Engine::new(EngineConfig::default()),
        &Engine::with_module_cache(EngineConfig::default(), 0),
    ] {
        let mut r = e.restore(&parked).expect("restores");
        out.lock().expect("output lock").clear();
        let sink = Arc::clone(&out);
        r.set_output(Box::new(move |t: &str| {
            sink.lock().expect("output lock").push_str(t);
        }));
        let p = r.resume(Resume::Value(HostValue::Int(7))).expect("resumes");
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
        assert_eq!(*out.lock().expect("output lock"), "8\n");
    }
    let p = s.resume(Resume::Value(HostValue::Int(7))).expect("resumes");
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");

    // An earlier definition's typed function a cell still holds survives
    // redefinition and snapshot restore intact.
    let old = engine
        .compile("from tools import check as old", "c.py")
        .expect("compiles");
    assert!(matches!(s.start(&old), Progress::Complete(_)));
    s.define(&module(
        "tools",
        vec![HostSignature::any("check")],
        Vec::new(),
    ))
    .expect("redefined");
    let image = s.snapshot().expect("snapshot");
    let fresh = Engine::new(EngineConfig::default());
    let mut r = fresh.restore(&image).expect("restores");
    let src = "try:\n    old(1)\nexcept TypeError as x:\n    print(x)\n";
    assert_eq!(
        checked_run(&fresh, &mut r, &out, src).0,
        "check() argument 'e' must be files.Entry, not int\n"
    );

    // Template reset and docstrings work across fresh engines.
    let mut theirs = checked_tools(&engine, &out);
    let template = SessionTemplate::capture(&engine, &mut theirs).expect("captures");
    let mut s2 = checked_tools(&engine, &out);
    s2.reset_to(&template).expect("resets to the template");
    assert_eq!(checked_run(&engine, &mut s2, &out, CHECKED), expected);

    let mut s3 = session(&engine, &out);
    let mut read = read_sig("read");
    read.doc = "Reads a file.".to_owned();
    s3.define(&module("files", vec![read], vec![entry_class()]))
        .expect("files");
    let image = s3.snapshot().expect("snapshot");
    let mut r = engine.restore(&image).expect("restores");
    let doc = "import files\nprint(files.read.__doc__)\n";
    assert_eq!(
        checked_run(&engine, &mut r, &out, doc),
        ("Reads a file.\n".to_owned(), 0)
    );
}

#[test]
#[allow(clippy::too_many_lines, reason = "end-to-end native HostClass probe")]
fn native_host_class_edge_cases() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    let wide_fields: Vec<(String, String)> =
        (0..140).map(|i| (format!("f{i}"), "int".into())).collect();
    let m = HostModule {
        name: "edge".into(),
        functions: Vec::new(),
        classes: vec![
            HostClass {
                name: "Empty".into(),
                fields: Vec::new(),
                methods: Vec::new(),
                doc: "Zero fields.".into(),
            },
            HostClass {
                name: "Wide".into(),
                fields: wide_fields,
                methods: Vec::new(),
                doc: String::new(),
            },
            HostClass {
                name: "WithCls".into(),
                fields: vec![
                    ("_cls".into(), "str".into()),
                    ("count".into(), "int".into()),
                ],
                methods: Vec::new(),
                doc: String::new(),
            },
        ],
        constants: Vec::new(),
        exceptions: Vec::new(),
    };
    s.define(&m).expect("defines");
    let cell = "\
import edge
e = edge.Empty()
print(repr(e), len(e), e._fields, edge.Empty.__doc__)
w = edge.Wide(*range(140))
print(w.f0, w.f139, len(w))
c = edge.WithCls(_cls='hi', count=9)
print(c._cls, c.count, repr(c), edge.WithCls.count.fget(c), edge.WithCls.count.__get__(c))
class Sub(edge.WithCls):
    def __new__(cls, a, b):
        return super().__new__(cls, a, b * 2)
    def __getitem__(self, i):
        return 'shadowed'
    def __iter__(self):
        return iter(('bad', 'iter'))
sub = Sub('k', 5)
print(sub._cls, sub.count, repr(sub))
for op in (
    lambda: setattr(c, 'count', 1),
    lambda: delattr(c, 'count'),
    lambda: object.__setattr__(c, 'count', 1),
):
    try:
        op()
    except AttributeError as err:
        print(type(err).__name__, err)
match c:
    case edge.WithCls(a, b):
        print('matched', a, b)
help(edge.Empty)
pass
";
    let (text, calls, end) = shown(&engine, &mut s, &out, cell);
    assert_eq!(end, "ok None");
    assert_eq!(calls.len(), 0);
    assert!(
        text.starts_with(
            "Empty() 0 () Zero fields.\n\
             0 139 140\n\
             hi 9 WithCls(_cls='hi', count=9) 9 9\n\
             k 10 Sub(_cls='k', count=10)\n\
             AttributeError cannot assign to field 'count'\n\
             AttributeError cannot delete field 'count'\n\
             AttributeError property of 'WithCls' object has no setter\n\
             matched hi 9\n"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "class Empty:\n    \"\"\"Zero fields.\"\"\"\n    def __init__(self) -> None: ..."
        ),
        "{text}"
    );
    let image = s.snapshot().expect("snapshot");
    let mut restored = engine.restore(&image).expect("restores");
    let sink = Arc::clone(&out);
    restored.set_output(Box::new(move |t: &str| {
        sink.lock().expect("output lock").push_str(t);
    }));
    let (text2, _, end2) = shown(
        &engine,
        &mut restored,
        &out,
        "print(w.f139, sub.count)\npass\n",
    );
    assert_eq!(end2, "ok None");
    assert_eq!(text2, "139 10\n");
}

/// `Point(x: int, y: int)` with `norm(self, k: int = 1)`.
fn point_class() -> HostClass {
    HostClass {
        name: "Point".to_owned(),
        fields: vec![
            ("x".to_owned(), "int".to_owned()),
            ("y".to_owned(), "int".to_owned()),
        ],
        methods: vec![HostSignature {
            name: "norm".to_owned(),
            params: vec![param(
                "k",
                "int",
                Some(HostValue::Int(1)),
                ParamKind::PositionalOrKeyword,
            )],
            ..HostSignature::default()
        }],
        doc: String::new(),
    }
}

/// What a cell's run shows: its output, host calls and outcome.
type Shown = (String, Vec<(String, Vec<HostValue>, usize)>, String);

/// [`Shown`] by a run of `src`, every host call answered 7.
fn shown(engine: &Engine, s: &mut Session, out: &Arc<Mutex<String>>, src: &str) -> Shown {
    out.lock().expect("output lock").clear();
    let (calls, p) = run(engine, s, src, &|_, _| HostValue::Int(7));
    let end = match p {
        Progress::Complete(c) => format!("ok {:?}", c.map(|c| c.repr)),
        Progress::Error(e) => format!("{}: {}", e.type_name, e.message),
        p => format!("{p:?}"),
    };
    (out.lock().expect("output lock").clone(), calls, end)
}

/// A redefinition refused for memory, at any point of its work, leaves the
/// module as it was: its classes, typed and untyped functions, the
/// builtins and an imported copy, as a session that never tried it has
/// them. A redefinition that fits replaces it whole.
#[test]
fn a_redefinition_refused_for_memory_leaves_the_module_as_it_was() {
    const LIMIT: usize = 4 << 20;
    let engine = Engine::new(
        EngineConfig::default().with_limits(micro_monty::Limits::new().with_memory(LIMIT as u64)),
    );
    let out = Arc::new(Mutex::new(String::new()));
    let typed = |name: &str, annotation: &str| HostSignature {
        name: name.to_owned(),
        params: vec![param("a", annotation, None, ParamKind::PositionalOrKeyword)],
        ..HostSignature::default()
    };
    for name in ["m", ""] {
        let first = HostModule {
            constants: vec![("K".to_owned(), HostValue::Int(1))],
            ..module(
                name,
                vec![typed("f", "int"), HostSignature::any("u")],
                vec![point_class()],
            )
        };
        // Larger: more classes and functions after the same ones.
        let mut larger = first.clone();
        for i in 0..40 {
            larger.classes.push(HostClass {
                name: format!("C{i}"),
                ..point_class()
            });
            larger.functions.push(typed(&format!("g{i}"), "str"));
        }
        let (prefix, import) = if name.is_empty() {
            ("", "")
        } else {
            ("m.", "import m\n")
        };
        let check = format!(
            "{import}print(type({prefix}Point).__name__, {prefix}K, {prefix}u(1))
try:
    {prefix}f('x')
except TypeError as e:
    print(e)
print({prefix}Point(1, 2).norm())
seen = []
for n, get in (('C0', lambda: {prefix}C0), ('g0', lambda: {prefix}g0)):
    try:
        get()
        seen.append(n)
    except (NameError, AttributeError):
        pass
print(seen)
"
        );
        let fresh = || {
            let mut s = session(&engine, &out);
            s.define(&first).expect("defined");
            s
        };
        let want = shown(&engine, &mut fresh(), &out, &check);
        assert!(want.2.starts_with("ok"), "{want:?}");
        let mut refused = 0;
        for kb in (0..1200).step_by(12) {
            let mut s = fresh();
            // Every other time imported first, so the refusal finds an
            // imported copy.
            if kb % 24 == 0 {
                shown(&engine, &mut s, &out, &check);
            }
            let fill = format!("x = bytearray({})", LIMIT - 1_400_000 + kb * 1024);
            if !shown(&engine, &mut s, &out, &fill).2.starts_with("ok") {
                continue;
            }
            match s.define(&larger) {
                Ok(_) => continue,
                Err(DefineError::Raised(e)) => assert_eq!(e.type_name, "MemoryError"),
                Err(e) => panic!("{e:?}"),
            }
            refused += 1;
            shown(&engine, &mut s, &out, "del x\nimport gc\ngc.collect()");
            assert_eq!(shown(&engine, &mut s, &out, &check), want, "{name:?} {kb}");
            assert_eq!(s.host_modules(), std::slice::from_ref(&first));
            // And the redefinition fits once there is room.
            s.define(&larger).expect("defined");
            let (text, _, end) = shown(&engine, &mut s, &out, &check);
            assert!(
                end.starts_with("ok") && text.ends_with("['C0', 'g0']\n"),
                "{text}"
            );
        }
        assert!(refused > 10, "{name:?}: {refused}");
    }
}

/// A typed function's default can be an instance of a class of its own
/// module, and its annotation checks it, across a reset and a restore.
#[test]
fn a_default_can_be_an_instance_of_a_class_of_the_same_module() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    let origin = HostValue::Object {
        class: "m.Point".to_owned(),
        fields: vec![
            ("x".to_owned(), HostValue::Int(0)),
            ("y".to_owned(), HostValue::Int(0)),
        ],
    };
    let at = HostSignature {
        name: "at".to_owned(),
        params: vec![param(
            "p",
            "Point",
            Some(origin.clone()),
            ParamKind::PositionalOrKeyword,
        )],
        ..HostSignature::default()
    };
    s.define(&module("m", vec![at], vec![point_class()]))
        .expect("defined");
    let cell = "import m\nm.at()\nm.at(m.Point(1, 2))\ntry:\n    m.at(3)\nexcept TypeError as e:\n    print(e)\n";
    let check = |s: &mut Session| {
        let (text, calls, end) = shown(&engine, s, &out, cell);
        assert_eq!(end, "ok None");
        assert_eq!(text, "at() argument 'p' must be Point, not int\n");
        let args: Vec<_> = calls.into_iter().map(|c| c.1).collect();
        let p12 = HostValue::Object {
            class: "m.Point".to_owned(),
            fields: vec![
                ("x".to_owned(), HostValue::Int(1)),
                ("y".to_owned(), HostValue::Int(2)),
            ],
        };
        assert_eq!(args, [vec![origin.clone()], vec![p12]]);
    };
    check(&mut s);
    s.reset().expect("resets");
    check(&mut s);
    let mut r = engine
        .restore(&s.snapshot().expect("snapshot"))
        .expect("restores");
    let sink = Arc::clone(&out);
    r.set_output(Box::new(move |t: &str| {
        sink.lock().expect("output lock").push_str(t);
    }));
    check(&mut r);
}

/// A host method's receiver is an instance of its class: bound, called on
/// the class with one, or of a subclass, the call reaches the host;
/// anything else raises `TypeError` before it.
#[test]
fn a_host_method_checks_its_receiver() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    let mut other = point_class();
    other.name = "Other".to_owned();
    s.define(&module("m", vec![], vec![point_class(), other]))
        .expect("defined");
    let cell = "\
import m
P = m.Point
class Q(P):
    pass
print(P(1, 2).norm(), P.norm(P(3, 4), 2), Q(5, 6).norm())
for r in ['s', 5, (1, 2), m.Other(1, 2)]:
    try:
        P.norm(r)
    except TypeError as e:
        print(e)
";
    let (text, calls, end) = shown(&engine, &mut s, &out, cell);
    assert_eq!(end, "ok None");
    assert_eq!(
        text,
        "\
7 7 7
Point.norm() argument 'self' must be Point, not str
Point.norm() argument 'self' must be Point, not int
Point.norm() argument 'self' must be Point, not tuple
Point.norm() argument 'self' must be Point, not Other
"
    );
    let receivers: Vec<_> = calls
        .iter()
        .map(|(name, args, _)| (name.as_str(), args[0].clone(), args[1].clone()))
        .collect();
    let p = |x, y| HostValue::Object {
        class: "m.Point".to_owned(),
        fields: vec![
            ("x".to_owned(), HostValue::Int(x)),
            ("y".to_owned(), HostValue::Int(y)),
        ],
    };
    assert_eq!(
        receivers,
        [
            ("m.Point.norm", p(1, 2), HostValue::Int(1)),
            ("m.Point.norm", p(3, 4), HostValue::Int(2)),
            ("m.Point.norm", p(5, 6), HostValue::Int(1)),
        ]
    );
}

/// A definition no call could reach as written is refused, nothing
/// defined: a parameter, method or field named twice, a Python keyword
/// as a name, and two modules that name one thing (a class's method and
/// a submodule's function have one call name, as do a dotted builtin and
/// a module's function). Names that only look alike define: the same
/// function name in two modules, a method named like a function, a
/// submodule beside unrelated attributes, soft keywords, and a module
/// defined again.
#[test]
fn definitions_that_no_call_could_reach_are_refused() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    let any = HostSignature::any;
    let twice_param = HostSignature {
        params: vec![
            param("a", "", None, ParamKind::PositionalOrKeyword),
            param("a", "", None, ParamKind::KeywordOnly),
        ],
        ..read_sig("f")
    };
    let mut twice_method = point_class();
    twice_method.methods.push(HostSignature {
        name: "norm".to_owned(),
        ..HostSignature::default()
    });
    let mut twice_field = point_class();
    twice_field.fields.push(("x".to_owned(), String::new()));
    let mut keyword_method = point_class();
    keyword_method.methods[0].name = "class".to_owned();
    let mut b = point_class();
    b.name = "B".to_owned();
    s.define(&module("a", vec![], vec![b])).expect("defined");
    s.define(&module("", vec![any("Path.exists")], vec![]))
        .expect("defined");
    for (m, msg) in [
        (
            module("d", vec![twice_param], vec![]),
            "f: duplicate argument \"a\" in function definition",
        ),
        (
            module("d", vec![], vec![twice_method]),
            "\"Point.norm\" is defined twice",
        ),
        (
            module("d", vec![], vec![twice_field]),
            "\"Point.x\" is defined twice",
        ),
        (
            module("d", vec![any("for")], vec![]),
            "invalid function name \"for\": a Python keyword",
        ),
        (
            module("d", vec![], vec![keyword_method]),
            "invalid method name \"class\": a Python keyword",
        ),
        (
            HostModule {
                constants: vec![("None".to_owned(), HostValue::Int(1))],
                ..module("d", vec![], vec![])
            },
            "invalid constant name \"None\": a Python keyword",
        ),
        (
            module("d.import", vec![], vec![]),
            "invalid module name \"import\": a Python keyword",
        ),
        (
            module("a.B", vec![any("f")], vec![]),
            "host module \"a.B\" and host module \"a\" name the same attribute or call",
        ),
        (
            module("Path", vec![any("exists")], vec![]),
            "host module \"Path\" and host module \"\" name the same attribute or call",
        ),
    ] {
        assert_eq!(s.define(&m), Err(DefineError::Invalid(msg.to_owned())));
    }
    let names: Vec<String> = s.host_modules().into_iter().map(|m| m.name).collect();
    assert_eq!(names, ["", "a"]);
    // Alike, not the same.
    let mut f_method = point_class();
    f_method.methods[0].name = "f".to_owned();
    s.define(&module("m", vec![any("f"), any("match")], vec![f_method]))
        .expect("defined");
    s.define(&module("n", vec![any("f"), any("type")], vec![]))
        .expect("defined");
    s.define(&module("m.sub", vec![any("f")], vec![]))
        .expect("defined");
    let ids = s.define(&module("m", vec![any("f"), any("match")], vec![]));
    assert_eq!(
        ids.expect("defined again"),
        [
            HostFunctionRef::new("m.f", s.host_function_id("m.f").expect("id")),
            HostFunctionRef::new("m.match", s.host_function_id("m.match").expect("id")),
        ]
    );
    let (_, calls, end) = shown(
        &engine,
        &mut s,
        &out,
        "import m, n, m.sub\nm.f(); n.f(); m.sub.f(); m.match(); n.type()",
    );
    assert_eq!(end, "ok Some(\"7\")");
    let names: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(names, ["m.f", "n.f", "m.sub.f", "m.match", "n.type"]);
}

/// Every Python keyword is refused as a name, and a keyword's prefix,
/// extension or other case defines.
#[test]
fn every_keyword_is_refused_as_a_name() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let mut s = session(&engine, &out);
    let any = HostSignature::any;
    // Every keyword of CPython 3.14's `keyword.kwlist`.
    for kw in [
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
        "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
        "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
        "try", "while", "with", "yield",
    ] {
        assert_eq!(
            s.define(&module("d", vec![any(kw)], vec![])),
            Err(DefineError::Invalid(format!(
                "invalid function name \"{kw}\": a Python keyword"
            )))
        );
    }
    assert!(s.host_modules().is_empty(), "nothing defined");
    // A keyword's prefix, extension or other case is a name.
    s.define(&module(
        "k",
        vec![any("fo"), any("nonlocals"), any("Await"), any("iff")],
        vec![],
    ))
    .expect("defined");
}

/// A check naming another module's host class depends only on what is
/// defined at the call, not on the order modules were defined in: here
/// `a` names `b.Point` and `c.Point`, `c` is defined after `a` and `b`
/// again after that. The session, its reset, a restore, the restore's
/// reset and a new session given the definitions in their last order
/// check the same; a class no module defines (`d.Point`) or a name that
/// is no class (`Any`) is not checked, and a collection or a define that
/// removes a class is seen at the next call.
#[test]
fn a_class_check_does_not_depend_on_the_order_modules_were_defined() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let uses = |name: &str, annotation: &str| HostSignature {
        name: name.to_owned(),
        params: vec![param("p", annotation, None, ParamKind::PositionalOrKeyword)],
        ..HostSignature::default()
    };
    let mod_b = module("b", vec![], vec![point_class()]);
    let mod_a = module(
        "a",
        vec![
            uses("f", "b.Point"),
            uses("g", "c.Point"),
            uses("h", "d.Point"),
            uses("k", "Any"),
        ],
        vec![],
    );
    let mod_c = module("c", vec![], vec![point_class()]);
    let cell = "\
import a, b
for call in (lambda: a.f('x'), lambda: a.f(b.Point(1, 2)), lambda: a.g('y'), lambda: a.h('z'), lambda: a.k('w')):
    try:
        call()
    except TypeError as e:
        print(e)
";
    let expect =
        "f() argument 'p' must be b.Point, not str\ng() argument 'p' must be c.Point, not str\n";
    let check = |s: &mut Session, what: &str| {
        let (text, calls, end) = shown(&engine, s, &out, cell);
        assert_eq!(end, "ok None", "{what}");
        assert_eq!(text, expect, "{what}");
        let names: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(names, ["a.f", "a.h", "a.k"], "{what}");
    };
    let mut s = session(&engine, &out);
    for m in [&mod_b, &mod_a, &mod_c, &mod_b] {
        s.define(m).expect("defined");
    }
    check(&mut s, "live");
    s.reset().expect("resets");
    check(&mut s, "reset");
    let mut r = engine
        .restore(&s.snapshot().expect("snapshot"))
        .expect("restores");
    let sink = Arc::clone(&out);
    r.set_output(Box::new(move |t: &str| {
        sink.lock().expect("output lock").push_str(t);
    }));
    check(&mut r, "restored");
    r.reset().expect("resets");
    check(&mut r, "restored, reset");
    let mut n = session(&engine, &out);
    for m in [&mod_a, &mod_c, &mod_b] {
        n.define(m).expect("defined");
    }
    check(&mut n, "new, last order");
    // A collection empties the resolved classes; they resolve again.
    let (text, calls, end) = shown(
        &engine,
        &mut n,
        &out,
        "import a, gc\nfor _ in range(3):\n    try:\n        a.f('x')\n    except TypeError as e:\n        print(e)\n    gc.collect()\n",
    );
    assert_eq!(end, "ok None");
    assert_eq!(
        text,
        "f() argument 'p' must be b.Point, not str\n".repeat(3)
    );
    assert_eq!(calls.len(), 0);
    // b redefined without Point: a.f is not checked any more.
    n.define(&module("b", vec![], vec![])).expect("defined");
    let (text, calls, _) = shown(&engine, &mut n, &out, "import a\na.f('x')\n");
    assert_eq!(text, "");
    assert_eq!(calls.len(), 1);
}

/// A bare annotation names a class of the module's own or of the builtins
/// module (`""`), and the builtins one is resolved when the function is
/// defined: `y.g` defined before the builtins module defines `Point` is not
/// checked, `x.f` defined after is. A reset defines the modules in the order
/// they were last defined, so it checks the same; `y` defined again checks
/// `Point`, and a later define that removes the class leaves both unchecked.
#[test]
fn a_bare_class_annotation_is_resolved_when_defined() {
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let uses = |name: &str| HostSignature {
        name: name.to_owned(),
        params: vec![param("p", "Point", None, ParamKind::PositionalOrKeyword)],
        ..HostSignature::default()
    };
    let mod_y = module("y", vec![uses("g")], vec![]);
    let cell = "\
import x, y
for call in (lambda: x.f('a'), lambda: x.f(Point(1, 2)), lambda: y.g('b')):
    try:
        call()
    except TypeError as e:
        print(e)
";
    let f = "f() argument 'p' must be Point, not str\n";
    let g = "g() argument 'p' must be Point, not str\n";
    let mut s = session(&engine, &out);
    s.define(&mod_y).expect("defined");
    s.define(&module("", vec![], vec![point_class()]))
        .expect("defined");
    s.define(&module("x", vec![uses("f")], vec![]))
        .expect("defined");
    for what in ["live", "reset"] {
        let (text, calls, end) = shown(&engine, &mut s, &out, cell);
        assert_eq!(end, "ok None", "{what}");
        assert_eq!(text, f, "{what}");
        let names: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(names, ["x.f", "y.g"], "{what}");
        s.reset().expect("resets");
    }
    s.define(&mod_y).expect("defined");
    let (text, calls, _) = shown(&engine, &mut s, &out, cell);
    assert_eq!(text, format!("{f}{g}"));
    assert_eq!(calls.len(), 1);
    s.define(&module("", vec![], vec![])).expect("defined");
    let (text, calls, _) = shown(&engine, &mut s, &out, "import x, y\nx.f('a')\ny.g('b')\n");
    assert_eq!(text, "");
    assert_eq!(calls.len(), 2);
}
