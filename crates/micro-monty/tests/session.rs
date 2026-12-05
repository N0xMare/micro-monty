//! Facade behaviour: completion values, output, limits, and inputs nested
//! deeply enough to overflow a naively recursive engine.

#![allow(clippy::expect_used, clippy::panic, reason = "tests")]

use micro_monty::{
    Engine, EngineConfig, HostModule, Limits, ParkReason, Progress, Resume, Session,
};
use std::{
    fmt::Write as _,
    sync::{Arc, Mutex},
};

fn run_with(limits: Limits, src: &str) -> (Progress, String) {
    let engine = Engine::new(EngineConfig::new().with_limits(limits));
    let code = engine.compile(src, "test.py").expect("compiles");
    let mut session = Session::new(&engine).expect("session");
    let out = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&out);
    session.set_output(Box::new(move |s: &str| {
        sink.lock().expect("output lock").push_str(s);
    }));
    let progress = session.start(&code);
    let text = out.lock().expect("output lock").clone();
    (progress, text)
}

fn run(src: &str) -> (Progress, String) {
    run_with(Limits::default(), src)
}

fn error_of(p: &Progress) -> &micro_monty::PyException {
    match p {
        Progress::Error(e) => e,
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn class_typeddict_rejects_unevaluated_qualifiers() {
    for (source, qualifier) in [
        (
            "class Row(TypedDict):\n    field: Required[int]",
            "Required",
        ),
        (
            "import typing as t\nclass Row(TypedDict):\n    field: t . NotRequired[int]",
            "NotRequired",
        ),
        (
            "class Row(TypedDict):\n    field: Annotated[Annotated[typing.ReadOnly[int], 'inner'], 'outer']",
            "ReadOnly",
        ),
        (
            "Alias = NotRequired\nclass Row(TypedDict):\n    field: Alias[int]",
            "NotRequired",
        ),
        (
            "class Row(TypedDict):\n    Alias = Annotated[Required[int], 'meta']\n    field: Alias",
            "Required",
        ),
    ] {
        let (progress, _) = run(&format!(
            "import typing\nfrom typing import Annotated, NotRequired, Required, TypedDict\n{source}"
        ));
        let error = error_of(&progress);
        assert_eq!(error.type_name, "TypeError", "{source}");
        assert_eq!(
            error.message,
            format!(
                "micro-monty does not support {qualifier} in class-syntax TypedDict fields; use the functional form"
            ),
            "{source}"
        );
    }
}

#[test]
fn completes_with_the_last_expression() {
    let (p, out) = run("print('hi', end='')\n[1, 'a', None]");
    assert_eq!(out, "hi");
    let Progress::Complete(Some(c)) = p else {
        panic!("{p:?}")
    };
    assert_eq!(
        (c.repr.as_str(), c.str.as_str(), c.type_name.as_str()),
        ("[1, 'a', None]", "[1, 'a', None]", "list")
    );
    let (p, _) = run("x = 1");
    assert_eq!(p, Progress::Complete(None));
}

#[test]
fn completion_text_is_cut_at_one_mib_by_default() {
    // The default text limit was the memory limit (64 MiB): a 2.4 MB
    // result reached the host whole. It is now 1 MiB (owner decision);
    // the value stays whole and a host can raise the limit.
    let src = "'\u{e9}' * 1_200_000";
    let (p, _) = run(src);
    let Progress::Complete(Some(c)) = p else {
        panic!("{p:?}")
    };
    assert!(c.repr_truncated && c.str_truncated);
    // Cut at a character boundary: after the quote, two-byte chars.
    assert_eq!((c.repr.len(), c.str.len()), (1_048_575, 1_048_576));
    assert!(c.repr.starts_with("'\u{e9}\u{e9}") && c.str.ends_with('\u{e9}'));
    let Some(micro_monty::HostValue::Str(whole)) = &c.value else {
        panic!("{:?}", c.value)
    };
    assert_eq!(whole.len(), 2_400_000);
    let engine = Engine::new(EngineConfig::default());
    let code = engine.compile(src, "big.py").expect("compiles");
    let mut session = Session::new(&engine).expect("session");
    session.set_text_limit(4 << 20);
    let Progress::Complete(Some(c)) = session.start(&code) else {
        panic!("completes")
    };
    assert!(!c.repr_truncated && !c.str_truncated);
    assert_eq!((c.repr.len(), c.str.len()), (2_400_002, 2_400_000));
}

#[test]
fn ten_thousand_nested_parentheses_is_a_syntax_error() {
    let src = format!("x = {}1{}\n", "(".repeat(10_000), ")".repeat(10_000));
    let engine = Engine::new(EngineConfig::default());
    let err = engine.compile(&src, "deep.py").expect_err("too deep");
    assert_eq!(err.type_name, "SyntaxError");
    assert_eq!(err.message, "too many nested parentheses");
    assert!(
        err.rendered
            .ends_with("SyntaxError: too many nested parentheses\n")
    );
}

#[test]
fn lone_carriage_returns_end_lines_in_errors_and_tracebacks() {
    // As `python3.14 r.py` prints them.
    let engine = Engine::new(EngineConfig::default());
    let e = engine
        .compile("x = 1\ry = = 2\r", "r.py")
        .expect_err("syntax");
    assert_eq!(
        e.rendered,
        "  File \"r.py\", line 2\n    y = = 2\n        ^\nSyntaxError: invalid syntax\n"
    );
    let code = engine
        .compile("def f():\r    1/0\r\nf()\r", "r.py")
        .expect("compiles");
    let mut session = Session::new(&engine).expect("session");
    let Progress::Error(e) = session.start(&code) else {
        panic!("raises")
    };
    assert_eq!(
        e.traceback,
        "Traceback (most recent call last):\n  File \"r.py\", line 3, in <module>\n    f()\n    \
         ~^^\n  File \"r.py\", line 2, in f\n    1/0\n    ~^~\nZeroDivisionError: division by zero\n"
    );
}

#[test]
fn null_bytes_in_source_are_a_syntax_error() {
    // CPython 3.14 reads the file line by line: the line holding the null
    // byte fails before any later error and every parser error, after a
    // tokenizer error on an earlier line; the text stops at the null byte
    // and has no caret. mm accepted a null byte in a comment.
    let engine = Engine::new(EngineConfig::default());
    for (src, want) in [
        ("# a\0b\nprint(1)\n", "  File \"n.py\", line 1\n    # a\n"),
        (
            "print(1)\nx = \"a\0b\"\n",
            "  File \"n.py\", line 2\n    x = \"a\n",
        ),
        ("\0", "  File \"n.py\", line 1\n    \n"),
        ("x = ) \0\n", "  File \"n.py\", line 1\n    x = ) \n"),
        (
            "def f(:\n  pass\nx = 1\n\0",
            "  File \"n.py\", line 4\n    \n",
        ),
    ] {
        let e = engine.compile(src, "n.py").expect_err("null byte");
        assert_eq!(
            e.rendered,
            format!("{want}SyntaxError: source code cannot contain null bytes\n"),
            "{src:?}"
        );
        assert_eq!(e.type_name, "SyntaxError");
    }
    // A tokenizer error on an earlier line is reported first.
    let e = engine
        .compile("x = )\ny\0\n", "n.py")
        .expect_err("unmatched");
    assert_eq!(e.message, "unmatched ')'");
}

#[test]
fn deep_operator_chains_are_bounded() {
    let engine = Engine::new(EngineConfig::default());
    // A flat chain is one level of nesting: 60,000 terms compile (CPython's
    // compiler overflows its stack between 12,000 and 50,000).
    let flat = format!("x = 1{}\n", " + 1".repeat(60_000));
    assert!(engine.compile(&flat, "flat.py").is_ok());
    for src in [
        format!("x = {}1\n", "-".repeat(50_000)),
        format!("x = {}1\n", "not ".repeat(50_000)),
        format!("x = 1{}\n", "+1".repeat(100_001)),
        format!("f = {}1\n", "lambda: ".repeat(20_000)),
    ] {
        let err = engine.compile(&src, "deep.py").expect_err("too deep");
        assert!(
            matches!(err.type_name.as_str(), "SyntaxError" | "RecursionError"),
            "{err}"
        );
    }
}

#[test]
fn hundred_thousand_deep_containers_raise_recursion_error() {
    let (p, out) = run(
        "x = []\nfor i in range(100000):\n    x = [x]\ntry:\n    repr(x)\nexcept RecursionError as e:\n    print('repr', e)\n\
         y = []\nfor i in range(100000):\n    y = [y]\ntry:\n    x == y\nexcept RecursionError as e:\n    print('eq', e)\n\
         t = ()\nfor i in range(100000):\n    t = (t,)\ntry:\n    hash(t)\nexcept RecursionError:\n    print('hash')\n\
         str(x)\n",
    );
    assert_eq!(
        out,
        "repr maximum recursion depth exceeded while getting the repr of an object\n\
         eq maximum recursion depth exceeded in comparison\nhash\n"
    );
    let e = error_of(&p);
    assert_eq!(e.type_name, "RecursionError");
    // A 20k-deep list is fine, as on CPython.
    let (p, out) = run("z = []\nfor i in range(20000):\n    z = [z]\nprint(len(repr(z)))");
    assert_eq!(out, "40002\n");
    assert!(matches!(p, Progress::Complete(_)));
    // json.loads takes 100,000 levels and raises past them (CPython's limit
    // is its C stack, so its message names a stack overflow instead).
    let (p, out) = run(
        "import json\nfor n in (100000, 100001):\n    for o, c in (('[', ']'), ('{\"a\":', '}')):\n        \
         try:\n            json.loads(o * n + '1' + c * n)\n            print(n, 'ok')\n        \
         except RecursionError as e:\n            print(n, e)\n",
    );
    assert_eq!(
        out,
        "100000 ok\n100000 ok\n\
         100001 maximum recursion depth exceeded while decoding a JSON array from a unicode string\n\
         100001 maximum recursion depth exceeded while decoding a JSON object from a unicode string\n"
    );
    assert!(matches!(p, Progress::Complete(_)));
}

#[test]
fn deep_class_tuples_and_builtin_chains_stay_off_the_rust_stack() {
    // isinstance/issubclass used to recurse per tuple level and overflow
    // the Rust stack; `object.__str__` as `__repr__` chained builtins
    // without end (each hop re-pushing every pending continuation).
    let (p, out) = run("t = (int,)\nfor _ in range(200000):\n    t = (t,)\n\
         print(isinstance(1, t), isinstance('a', t), issubclass(bool, t))\n\
         class Foo:\n    pass\nFoo.__repr__ = Foo.__str__\n\
         try:\n    repr(Foo())\nexcept RecursionError as e:\n    print(e)\n");
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(
        out,
        "True False True\nmaximum recursion depth exceeded while calling a Python object\n"
    );
}

#[test]
fn deep_frozensets_and_dict_keys_raise_recursion_error() {
    // Comparisons nested through set and dict probes count towards the
    // depth limit (they used to restart it and overflow the Rust stack).
    let src = "\
u, v = 'u', 'u'
for i in range(50000):
    u = frozenset([u, 2])
    v = frozenset([v, 2])
for f in (lambda: u == v, lambda: {u: 1} == {v: 1}, lambda: u in {v}, lambda: [u] < [v]):
    try:
        f()
    except RecursionError as e:
        print(e)
";
    let out = on_small_stack(move || run(src).1);
    assert_eq!(
        out,
        "maximum recursion depth exceeded in comparison\n".repeat(4)
    );
}

/// Runs `f` on a 256 KiB thread, the smallest host stack docs/user-guide.md
/// promises: comparison walks keep their nesting in the arena, not on the
/// Rust stack.
fn on_small_stack<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(f)
        .expect("spawns")
        .join()
        .expect("joins")
}

#[test]
fn deep_and_cyclic_comparisons_fit_a_small_host_stack() {
    // A self-referencing dict and a 600-deep frozenset chain used to recurse
    // natively up to the depth limit: both aborted on 256 KiB and 512 KiB
    // threads, and under wasmtime's default stack.
    let src = "\
a = {}
a['x'] = a
b = {}
b['x'] = b
try:
    a == b
except RecursionError as e:
    print(e)
u, v = 'u', 'u'
for i in range(600):
    u = frozenset([u, 2])
    v = frozenset([v, 2])
print(u == v, u <= v, {u: 1} == {v: 1}, [u] < [v], u in {v})
x = y = 0
for i in range(300):
    x, y = [0, {1: (x,)}], [0, {1: (y,)}]
print(x == y, x <= y, {1: x}.items() == {1: y}.items())
";
    let (p, out) = on_small_stack(move || run(src));
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(
        out,
        "maximum recursion depth exceeded in comparison\n\
         True True True False True\nTrue True True\n"
    );
}

#[test]
fn comparing_cyclic_lists_of_deep_frozensets_raises_promptly() {
    // libFuzzer nested_data F1. Each native walk ran out of its budget
    // before the depth limit, and every level the prelude then took over
    // restarted it at depth 0 with a full budget: up to ten times the
    // recursion limit in prelude levels, two full walks each (about 333M
    // fuel and a minute in release for one `<`). The nesting now carries
    // across those levels, so each comparison raises within a few million
    // fuel units.
    let src = "\
def build():
    x = 'leaf'
    for _ in range(16):
        x = frozenset([x, 2])
    c = [x]
    c.append(c)
    return c
a, b = build(), build()
for f in (lambda: b < a, lambda: a == b, lambda: max([b, a]), lambda: {'k': a} == {'k': b}):
    try:
        f()
    except RecursionError as e:
        print(e)
";
    let (p, out, elapsed) = on_small_stack(move || {
        let engine = Engine::new(EngineConfig::default());
        let code = engine.compile(src, "cyclic.py").expect("compiles");
        let mut session = Session::new(&engine).expect("session");
        let out = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&out);
        session.set_output(Box::new(move |s: &str| {
            sink.lock().expect("output lock").push_str(s);
        }));
        session.set_fuel(Some(20_000_000));
        let t = std::time::Instant::now();
        let p = session.start(&code);
        let text = out.lock().expect("output lock").clone();
        (p, text, t.elapsed())
    });
    assert_eq!(p, Progress::Complete(None));
    assert_eq!(
        out,
        "maximum recursion depth exceeded in comparison\n".repeat(4)
    );
    assert!(elapsed.as_secs() < 60, "took {elapsed:?}");
}

#[test]
fn comparing_long_runs_of_identical_items_spends_fuel() {
    // Identical items (shared ints here) were passed over without spending
    // the walk's budget, natively and in the prelude's `_seq_scan`: these
    // 300 scans of a million items cost about 127k fuel and ran to the
    // end under this limit. Each now costs a visit per 64 items.
    let src = "\
class E:
    def __eq__(self, other):
        return True
a = [0] * 10**6
b = a[:]
b[-1] = 1
c = [E()] + a
d = [E()] + b
n = 0
for i in range(100):
    n += (a == b) + (a < b) + (c != d)
n
";
    let limits = Limits::new().with_fuel(Some(1_000_000));
    let engine = Engine::new(EngineConfig::new().with_limits(limits));
    let code = engine.compile(src, "same.py").expect("compiles");
    let mut session = Session::new(&engine).expect("session");
    let p = session.start(&code);
    assert_eq!(
        p,
        Progress::Parked {
            reason: ParkReason::Fuel
        }
    );
    session.set_fuel(None);
    let p = session.resume(Resume::Continue).expect("resumes");
    let Progress::Complete(Some(c)) = p else {
        panic!("{p:?}")
    };
    assert_eq!(c.repr, "200");
}

#[test]
fn python_recursion_is_limited_without_rust_recursion() {
    let (p, _) = run("def f(n):\n    return f(n + 1)\nf(0)\n");
    let e = error_of(&p);
    assert_eq!(e.type_name, "RecursionError");
    assert!(
        e.traceback
            .contains("[Previous line repeated 996 more times]"),
        "{}",
        e.traceback
    );
    let limits = Limits::new().with_recursion_depth(50);
    let (p, out) = run_with(
        limits,
        "def d(n):\n    return 0 if n == 0 else 1 + d(n - 1)\nprint(d(40))\nd(60)\n",
    );
    assert_eq!(out, "40\n");
    assert_eq!(error_of(&p).type_name, "RecursionError");

    // Class-valued initializers need the same protection at the SDK's
    // default depth, not only at the CLI's smaller conformance limit.
    let (p, _) = run(include_str!(
        "../../../conformance/monty/recursion__instance_repr.py"
    ));
    assert_eq!(p, Progress::Complete(None));
}

/// `throw()` into a generator delegating with `yield from`, with room for
/// the generator's frame but not for its sub-generator's: the
/// `RecursionError` is raised in the generator, which ends, as `next()`
/// there ends it. It was raised at the `throw()` with the generator's frame
/// still entered, so the generator stayed "already executing" for good.
/// The outcomes are a set, as python3.14's list differs: it ends a
/// generator whenever its resumption is refused, where micro-monty leaves
/// one untouched whose own frame is the one refused, and it does not count
/// a delegation level as a frame (user guide, "Other differences").
#[test]
fn a_throw_refused_inside_a_delegating_generator_ends_it() {
    let src = "\
def inner():
    try:
        yield 1
        yield 2
    except ValueError:
        yield 'caught'
def outer():
    yield from inner()
g = outer()
next(g)
r = []
def deep():
    try:
        deep()
    except RecursionError:
        pass
    if len(r) < 4 and 'caught' not in r:
        try:
            r.append(g.throw(ValueError('x')))
        except RecursionError:
            r.append('RE')
        except ValueError as e:
            r.append('VE ' + str(e))
        except StopIteration:
            r.append('stop')
deep()
try:
    r.append(next(g))
except StopIteration:
    r.append('stop')
print(sorted(set(r)))
";
    let (p, out) = run(src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "['RE', 'VE x', 'stop']\n");
}

/// `asyncio.run` refused the memory for its task's handle, at a real wall:
/// the heap is filled with 8-word tuples and left holes of 8 words, one of
/// 16 and one of 11, which `asyncio.run` takes for its own coroutine
/// before it asks for the handle's 9 [M]. The `MemoryError` is raised at
/// the call and the coroutine has not started, so it runs afterwards. The
/// handle was allocated after the coroutine's frame was entered, so the
/// cell ended in `AttributeError: 'bool' object has no attribute
/// 'aio_stop'`. A fill that stops hitting the request prints `ran`.
#[test]
fn asyncio_run_refused_its_task_raises_memory_error_before_it_starts() {
    let src = "\
import asyncio
import gc
started = [0]
async def main():
    started[0] += 1
    return 7
async def warm():
    return 1
asyncio.run(warm())
co = main()
out = [None, None, None]
xs = [None] * 150000
k0 = (0,)
h16 = (0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14)
k1 = (0,)
h11 = (0, 1, 2, 3, 4, 5, 6, 7, 8, 9)
k2 = (0,)
i = n = 0
try:
    while True:
        xs[n] = (n, n, n, n, n, n, n)
        n += 1
except MemoryError:
    pass
while i < 4000:
    xs[i] = None
    i += 2
h16 = None
h11 = None
gc.collect()
try:
    asyncio.run(co)
    out[0] = 'ran'
except MemoryError:
    out[0] = 'MemoryError'
xs = None
gc.collect()
out[1] = started[0]
out[2] = asyncio.run(co)
print(out)
";
    let (p, out) = run_with(Limits::new().with_memory(8 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "['MemoryError', 0, 7]\n");
}

/// A coroutine driven by `send()` suspends through three levels with no
/// room for the middle one's copy of its registers, at a real wall: a
/// collection has dropped the copies, the heap's holes are 24 words, the
/// innermost coroutine's copy is smaller and the middle one's, with 40
/// locals, is 44 [M]. The `MemoryError` is raised at the innermost
/// `await`, whose handler runs, and the coroutine goes on. The copies
/// were allocated as the frames were left, so it was raised with the
/// innermost frame gone and reached `send()`'s caller.
#[test]
fn a_send_driven_suspension_refused_a_copy_raises_at_its_await() {
    let src = "\
import gc
import types
@types.coroutine
def pause(v):
    got = yield v
    return got
out = [None] * 6
xs = [None] * 60000
def fill():
    n = 0
    try:
        while True:
            xs[n] = (n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n)
            n += 1
    except MemoryError:
        pass
    i = 0
    while i < 2000:
        xs[i] = None
        i += 2
    return n
async def l3():
    n = fill()
    gc.collect()
    try:
        out[0] = await pause(1)
    except MemoryError:
        out[0] = 'MemoryError in l3'
        i = 0
        while i < n:
            xs[i] = None
            i += 1
        gc.collect()
        out[1] = await pause(2)
    return 3
async def l2():
    a0 = a1 = a2 = a3 = a4 = a5 = a6 = a7 = a8 = a9 = 0
    b0 = b1 = b2 = b3 = b4 = b5 = b6 = b7 = b8 = b9 = 0
    c0 = c1 = c2 = c3 = c4 = c5 = c6 = c7 = c8 = c9 = 0
    d0 = d1 = d2 = d3 = d4 = d5 = d6 = d7 = d8 = d9 = 0
    r = await l3()
    return r + a0 + b0 + c0 + d0 + a9 + b9 + c9 + d9
async def l1():
    return await l2()
co = l1()
try:
    out[2] = co.send(None)
    out[3] = co.send('a')
    out[4] = co.send('b')
except StopIteration as e:
    out[5] = e.value
except MemoryError:
    out[5] = 'MemoryError at send'
print(out)
";
    let (p, out) = run_with(Limits::new().with_memory(8 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "['MemoryError in l3', 'a', 2, None, None, 3]\n");
}

/// A `repr` refused memory part of the way into a nesting forgets every
/// container it was rendering, at a real wall (8-word holes, the prelude's
/// table of the containers being rendered at 30 before it: its next
/// growth is what is refused [M]). The container whose entry was refused
/// stayed in the list kept beside the table, so the same `repr` showed it
/// as `[...]` afterwards.
#[test]
fn a_repr_refused_memory_leaves_no_container_marked_as_being_rendered() {
    let src = "\
import gc
class R:
    def __repr__(self):
        return 'R'
def nest(d):
    x = [R()]
    while d:
        x = [R(), x]
        d -= 1
    return x
repr(nest(30))
deep = nest(200)
out = [None, None]
xs = [None] * 150000
i = n = 0
try:
    while True:
        xs[n] = (n, n, n, n, n, n, n)
        n += 1
except MemoryError:
    pass
while i < 2000:
    xs[i] = None
    i += 2
gc.collect()
try:
    repr(deep)
    out[0] = 'ran'
except MemoryError:
    out[0] = 'MemoryError'
xs = None
gc.collect()
out[1] = repr(deep).count('...')
print(out)
";
    let (p, out) = run_with(Limits::new().with_memory(8 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "['MemoryError', 0]\n");
}

/// A cell that ends with a value whose `repr` is user code, refused the
/// memory to load the prelude's rendering of it, raises `MemoryError`, and
/// the session goes on. A large `bytes` leaves `d` bytes of the limit free
/// at the cell's end; from about 330 to 670 [M] the cell's code fits and
/// the rendering does not, and the next cell's small code fits. The cell
/// completed without the text, and the host's native `repr` reported
/// `SystemError: micro-monty: this operation needs Python code here`.
#[test]
fn a_completion_refused_its_rendering_raises_memory_error() {
    let mut refused = 0;
    for d in (0..1200).step_by(24) {
        let src = format!(
            "\
import gc
class Echo:
    def __repr__(self):
        return 'Echo()'
e = Echo()
def fits(n):
    try:
        bytes(n)
    except MemoryError:
        return False
    return True
lo, hi = 1 << 16, 1 << 24
while lo < hi:
    mid = (lo + hi + 1) // 2
    ok = fits(mid)
    gc.collect()
    if ok:
        lo = mid
    else:
        hi = mid - 1
def free():
    global pad
    pad = None
    gc.collect()
pad = bytes(lo - {d})
e"
        );
        let r = run_cells(Limits::new().with_memory(8 << 20), &[&src, "free()", "e"]);
        for (p, _) in &r {
            if let Progress::Error(e) = p {
                assert_eq!(e.type_name, "MemoryError", "{d}: {p:?}");
            }
        }
        if matches!(r[0].0, Progress::Error(_)) && matches!(r[1].0, Progress::Complete(_)) {
            let Progress::Complete(Some(c)) = &r[2].0 else {
                panic!("{d}: {:?}", r[2].0)
            };
            assert_eq!(c.repr, "Echo()", "{d}");
            refused += 1;
        }
    }
    assert!(refused > 0, "no fill refused the rendering alone");
}

/// An unhashable dict key refused the memory for the text of its inner
/// `TypeError` raises `MemoryError`. A large `bytes` leaves `d` bytes of
/// the limit free; below 24 [M] the copy of `unhashable type: 'list'` did
/// not fit, the error was raised without it, `cannot use 'list' as a dict
/// key ()`.
#[test]
fn an_unhashable_key_refused_its_detail_raises_memory_error() {
    let mut refused = 0;
    for d in (0..120).step_by(4) {
        let src = format!(
            "\
import gc
def fits(n):
    try:
        bytes(n)
    except MemoryError:
        return False
    return True
lo, hi = 1 << 16, 1 << 24
while lo < hi:
    mid = (lo + hi + 1) // 2
    ok = fits(mid)
    gc.collect()
    if ok:
        lo = mid
    else:
        hi = mid - 1
k = []
pad = bytes(lo - {d})
try:
    {{k: 1}}
except (TypeError, MemoryError) as e:
    r = e
pad = None
gc.collect()
print(repr(r))
"
        );
        let (p, out) = run_with(Limits::new().with_memory(8 << 20), &src);
        assert!(matches!(p, Progress::Complete(_)), "{d}: {p:?}");
        if out == "MemoryError()\n" {
            refused += 1;
        } else {
            assert_eq!(
                out, "TypeError(\"cannot use 'list' as a dict key (unhashable type: 'list')\")\n",
                "{d}"
            );
        }
    }
    assert!(refused > 0, "no fill refused the detail");
}

/// A call's `**` spread whose duplicate keyword's `TypeError` was refused
/// memory runs again after a collection from the keyword dict it found.
/// A 140,000-char name puts the error's text in a block of its own (128
/// KiB and more), so `d` bytes of the limit left free refuse it while
/// `g`, garbage, holds 1 MiB for the collection to free. The retry took
/// out every key of the spread that the keyword dict held, the keyword
/// before it too, so the rerun found no duplicate and called `f` (own
/// case 580 in the budget sweep). `k1`'s key is the explicit keyword's
/// own string, as an identifier's is in a short name.
#[test]
fn a_spread_refused_its_duplicate_keyword_error_raises_it_after_a_collection() {
    let name = "a".repeat(140_000);
    for call in ["named(k1)", "f(**k1, **k1)"] {
        for d in [1000, 100_000] {
            let src = format!(
                "\
import gc
def f(**kw):
    return kw
def named(extra):
    return f({name}=1, **extra)
k1 = {{next(iter(named({{}}))): 2}}
def fits(n):
    try:
        bytes(n)
    except MemoryError:
        return False
    return True
lo, hi = 1 << 16, 1 << 24
while lo < hi:
    mid = (lo + hi + 1) // 2
    ok = fits(mid)
    gc.collect()
    if ok:
        lo = mid
    else:
        hi = mid - 1
pad = bytes(lo - (1 << 20))
g = bytes((1 << 20) - {d})
g = None
try:
    {call}
    r = 'no error'
except TypeError as e:
    r = str(e)[-30:]
except MemoryError:
    r = 'MemoryError'
pad = None
gc.collect()
print(r)
"
            );
            let (p, out) = run_with(Limits::new().with_memory(8 << 20), &src);
            assert!(matches!(p, Progress::Complete(_)), "{d}: {p:?}");
            assert!(
                out == "MemoryError\n" || out == format!("{}'\n", &name[..29]),
                "{call} {d}: {out}"
            );
        }
    }
}

/// A call of a Python function or of a method bound to one refused the
/// memory for its frame (the stack's growth, its coroutine) before any of
/// its code ran waits for a collection and runs again, once. `pad` leaves
/// 1 MiB of the 8 MiB limit and `g` all but `d` bytes of it; dropping `g`
/// leaves 1 MiB of garbage no safepoint has collected yet when a call of
/// a 400-deep recursion (positional, a method with a keyword, a bound
/// method through `*`) grows the stack past what is free. They raised
/// `MemoryError` there: the positional one 84 to 340 calls deep from
/// 5,000 to 17,000 bytes free, the `*` one at 10 of 26 fills even once
/// the positional one was retried [M]. The count of calls shows no frame
/// ran twice; with `g` kept (`h`), the rerun is refused again and raises;
/// and the cell parked every 5, 61 or 900 fuel units, in one session or
/// restored at every park, prints and spends what it does unparked.
///
/// An `async with` exit under `asyncio.run` calls a bound `__aexit__`
/// through the prelude's `_invoke`, by `*`: its body dropping `g`, the
/// 200 locals of the exit's coroutine were refused with the exit never
/// run (63 fills from 11,884 bytes free [M]). A plain `with` exit is not
/// retried (a failure after it returned is reported at the same
/// instruction), so refused, it still raises with its `__exit__` not run.
#[test]
fn a_python_call_refused_its_frame_runs_again_after_a_collection() {
    let engine = Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(8 << 20)));
    let run = |setup: &str, src: &str, slice: Option<u64>, restore: bool| {
        let out = Arc::new(Mutex::new(String::new()));
        let hook = |s: &mut Session| {
            let sink = Arc::clone(&out);
            s.set_output(Box::new(move |t: &str| {
                sink.lock().expect("output lock").push_str(t);
            }));
        };
        let mut s = Session::new(&engine).expect("session");
        hook(&mut s);
        let p = s.start(&engine.compile(setup, "setup.py").expect("compiles"));
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
        let total = 1 << 40;
        s.set_fuel_total(Some(total));
        s.set_fuel(slice);
        let mut spent = 0;
        let mut p = s.start(&engine.compile(src, "test.py").expect("compiles"));
        while let Progress::Parked { .. } = p {
            if restore {
                let image = s.snapshot().expect("snapshot");
                spent += total - s.fuel_total().expect("a total");
                s = engine.restore(&image).expect("restores");
                hook(&mut s);
                s.set_fuel_total(Some(total));
            }
            s.set_fuel(Some(slice.unwrap_or(0).max(s.fuel_wanted())));
            p = s.resume(Resume::Continue).expect("resumes");
        }
        spent += total - s.fuel_total().expect("a total");
        let text = out.lock().expect("output lock").clone();
        (p, text, spent)
    };
    for call in ["r(400)", "o.m(n=400)", "o.e(400)"] {
        let src = format!(
            "g = None\ntry:\n    out = {call}\nexcept MemoryError:\n    out = 'MemoryError'\nh = None\ngc.collect()\nprint(out, calls)\n"
        );
        for d in (4000..30_000).step_by(1000) {
            let (p, text, _) = run(&refused_call_setup(d, false), &src, None, false);
            assert!(matches!(p, Progress::Complete(_)), "{call} {d}: {p:?}");
            assert_eq!(text, "400 401\n", "{call} {d}");
        }
        let mut raised = 0;
        for d in [5000, 11_000, 17_000] {
            let (p, kept, _) = run(&refused_call_setup(d, true), &src, None, false);
            assert!(
                matches!(p, Progress::Complete(_)),
                "{call} {d}, kept: {p:?}"
            );
            if let Some(n) = kept.strip_prefix("MemoryError ") {
                assert!(
                    n.trim_end().parse::<u32>().is_ok_and(|n| n < 401),
                    "{call} {d}: {kept}"
                );
                raised += 1;
            } else {
                assert_eq!(kept, "400 401\n", "{call} {d}, kept");
            }
        }
        assert!(raised > 0, "{call}: no kept fill was refused");
        let setup = refused_call_setup(11_000, false);
        let (_, text, fuel) = run(&setup, &src, None, false);
        for slice in [5, 61, 900] {
            for restore in [false, true] {
                let (p, t, f) = run(&setup, &src, Some(slice), restore);
                assert!(matches!(p, Progress::Complete(_)), "{p:?}");
                assert_eq!(
                    (t, f),
                    (text.clone(), fuel),
                    "{call}: slice {slice}, restored {restore}"
                );
            }
        }
    }
    let with = |call: &str| {
        format!(
            "try:\n    {call}\nexcept MemoryError:\n    flags[2] = 1\nh = None\ngc.collect()\nprint(flags)\n"
        )
    };
    let skipped = "[1, 0, 1]\n";
    let src = with("asyncio.run(body())");
    for d in (11_000..14_000).step_by(64) {
        let (_, text, _) = run(&refused_call_setup(d, false), &src, None, false);
        assert_ne!(text, skipped, "async with, {d}: __aexit__ not run");
    }
    let src = with("pbody()");
    let refused = (2900..3700)
        .step_by(32)
        .filter(|&d| run(&refused_call_setup(d, false), &src, None, false).1 == skipped)
        .count();
    assert!(refused > 0, "no fill refused a plain with exit");
}

/// The setup of `a_python_call_refused_its_frame_runs_again_after_a_collection`:
/// `d` bytes of the 8 MiB limit free once `g` is dropped, or kept with `h`.
fn refused_call_setup(d: u64, keep: bool) -> String {
    format!(
        "\\
import asyncio
import gc
calls = 0
flags = [0, 0, 0]
def r(n):
    global calls
    calls += 1
    return r(n - 1) + 1 if n else 0
class O:
    def m(self, n):
        global calls
        calls += 1
        return self.m(n=n - 1) + 1 if n else 0
    def e(self, n):
        global calls
        calls += 1
        return e(*(n - 1,)) + 1 if n else 0
o = O()
e = o.e
class A:
    async def __aenter__(self):
        flags[0] = 1
    async def __aexit__(self, *e):
        {locs}0
        flags[1] = 1
async def body():
    global g
    async with A():
        g = None
class P:
    def __enter__(self):
        flags[0] = 1
    def __exit__(self, *e):
        flags[1] = 1
def pbody():
    global g
    with P():
        g = None
def fits(n):
    try:
        bytes(n)
    except MemoryError:
        return False
    return True
lo, hi = 1 << 16, 1 << 24
while lo < hi:
    mid = (lo + hi + 1) // 2
    ok = fits(mid)
    gc.collect()
    if ok:
        lo = mid
    else:
        hi = mid - 1
pad = bytes(lo - (1 << 20))
g = bytes((1 << 20) - {d})
h = {keep}
",
        keep = if keep { "g" } else { "None" },
        locs = (0..200)
            .map(|k| format!("a{k} = "))
            .collect::<Vec<_>>()
            .concat()
    )
}

/// An exhausted builtin iterator drops its sequence, as python3.14's do:
/// three exhausted iterators over 8 MB lists kept the lists, so the next
/// three raised `MemoryError` under a 32 MiB limit. Each kind of iterator
/// that holds a sequence, `reversed` included.
#[test]
fn exhausted_iterators_drop_their_sequences() {
    for make in [
        "iter([0] * 1_000_000)",
        "reversed([0] * 1_000_000)",
        "iter(tuple([0] * 1_000_000))",
        "iter(bytearray(8_000_000))",
        "iter(dict.fromkeys(range(250_000)))",
        "iter(set(range(250_000)))",
    ] {
        let src = format!(
            "its = []\nfor _ in range(3):\n    it = {make}\n    min(it)\n    its.append(it)\n\
             it = None\nkeep = [[0] * 1_000_000 for _ in range(3)]\nprint(len(keep))\n"
        );
        let (p, out) = run_with(Limits::new().with_memory(32 << 20), &src);
        assert!(matches!(p, Progress::Complete(_)), "{make}: {p:?}");
        assert_eq!(out, "3\n", "{make}");
    }
}

/// Small native charges add up to a safepoint check: a straight-line
/// body of 300 slices of a 3,840-char str (59 fuel units each, under the
/// 64 of one long charge) reached the collection trigger only once per 256
/// iterations, 256 x 300 slices of garbage between them, and raised
/// `MemoryError` at the default 256 MiB; python3.14 prints `900 3540`.
#[test]
fn small_native_charges_reach_the_collection_trigger() {
    let mut src = String::from("s = 'x' * 3840\nn = 0\nwhile n < 900:\n");
    for i in 1..=300 {
        writeln!(src, "    x = s[{i}:]").expect("write");
    }
    src.push_str("    n += 1\nprint(n, len(x))\n");
    let (p, out) = run(&src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "900 3540\n");
}

/// Garbage not yet collected counts against the limit, so an instruction
/// whose native needs a large block beside it raised `MemoryError` where a
/// collection would have made room, depending on where collections fell
/// (`import time` moves them): `ba += x` growing past its old growth
/// blocks, `bytes +=`, an f-string, a list slice store. Each now runs
/// again once a collection has ended, as a builtin call does
/// (`Vm::oom_retry_op`), and only once: the bytearray's length shows the
/// retried `+=` applied once. A user `__add__` that raises `MemoryError`
/// is not called again. python3.14 prints the same.
#[test]
fn an_instruction_out_of_memory_waits_for_a_collection_once() {
    const KEEP: &str = "keep = [bytearray(1_000_000) for _ in range(60)]\n";
    for (body, want) in [
        (
            "xs = [bytearray(b'a' * 1_000_000) for _ in range(60)]\nba = bytearray()\n\
             for x in xs:\n    ba += x\nr = len(ba)",
            "60000000",
        ),
        (
            "x = b'a' * 1_000_000\ns = b''\nfor _ in range(60):\n    s += x\nr = len(s)",
            "60000000",
        ),
        (
            "x = 'a' * 1_000_000\ns = ''\nfor _ in range(60):\n    s = f'{s}{x}'\nr = len(s)",
            "60000000",
        ),
        (
            "l = [0] * 7_000_000\nfor i in range(0, 7_000_000, 100_000):\n    l[i:i + 1] = [1, 2]\nr = len(l)",
            "7000070",
        ),
        // A starred display's tuple (`LIST_TO_TUPLE`) and a starred target
        // (`UNPACK_EX`).
        (
            "l = list(range(2_000_000))\nfor _ in range(40):\n    t = (*l, *l)\nr = len(t)",
            "4000000",
        ),
        (
            "l = list(range(2_000_000))\nfor _ in range(40):\n    a, *m = l\nr = len(m)",
            "1999999",
        ),
        // A starred display's `*l` (`LIST_EXTEND`, which grows its list once
        // before writing) and a starred call of a function (`CALL_EX`, whose
        // `*args` tuple is built before the frame is entered).
        (
            "l = list(range(2_500_000))\nfor _ in range(40):\n    t = (*l, *l)\nr = len(t)",
            "5000000",
        ),
        (
            "c = [0] * 1_000_000\nt = ()\ndef f(*a): return a\n\
             for _ in range(7):\n    t = f(*t, *c)\nr = len(t)",
            "7000000",
        ),
        (
            "t = ()\nc = (0,) * 1_000_000\nfor _ in range(7):\n    t = (*t, *c)\nr = len(t)",
            "7000000",
        ),
        // A starred target of a starred display: a collection during the
        // display's long `*l` (a rebuild in steps) found the old buffer in
        // use, so the retry saw nothing allocated since and gave up.
        (
            "c = list(range(1_000_000))\nl = []\nfor _ in range(7):\n    a, *l = [0, *l, *c]\nr = len(l)",
            "7000000",
        ),
        (
            "n = 0\nclass A:\n    def __add__(self, o):\n        global n\n        n += 1\n        raise MemoryError\n\
             try:\n    A() + 1\nexcept MemoryError:\n    pass\nr = n",
            "1",
        ),
    ] {
        let keep = if body.starts_with("xs") { "" } else { KEEP };
        let (p, out) = run(&format!("import time\n{keep}{body}\nprint(r)\n"));
        assert!(matches!(p, Progress::Complete(_)), "{body}: {p:?}");
        assert_eq!(out, format!("{want}\n"), "{body}");
    }
}

/// An instruction or call that drains a one-shot iterator and then runs out
/// of memory does not run again after a collection: the rerun would gather
/// what is left, so `l[:] = zip(a, b)` once emptied `l`, with no
/// exception, at pads 16,908,288-17,367,040 [M]. Swept across that window:
/// each either assigns all 60,000 items as python3.14 does or raises
/// `MemoryError` with `l` unchanged.
#[test]
fn a_rerun_never_gathers_a_drained_iterator_again() {
    for pad in (16_842_752..17_498_113).step_by(1 << 17) {
        let src = format!(
            "import gc\nsrc = list(range(60000))\nkeep = [bytearray(1 << 20) for _ in range(236)]\n\
             pad = bytearray({pad})\nit = zip(src, src)\nl = ['old']\ngc.collect()\n\
             try:\n    l[:] = it\n    print('assigned', len(l), len(list(it)))\n\
             except MemoryError:\n    print('MemoryError', l)\n"
        );
        let (p, out) = run(&src);
        assert!(matches!(p, Progress::Complete(_)), "{pad}: {p:?}");
        assert!(
            out == "assigned 60000 0\n" || out == "MemoryError ['old']\n",
            "slice store, pad {pad}: {out}"
        );
    }
}

/// The mark stack's doubling at 2^22 objects (16 MiB) fits whenever the
/// count reaches it: with about 10 MiB left and 2.15M objects dropped
/// without allocating, `(i,)` failed at the 43,739th round, and `[i]` and
/// `{i: i}` in its handlers too [M].
#[test]
fn the_mark_stacks_doubling_leaves_handlers_room() {
    let (p, out) = run(
        "import gc\nlive = [(i,) for i in range(2_000_000)]\ngc.collect()\n\
         junk = [(i,) for i in range(2_150_000)]\npads = []\n\
         try:\n    while True:\n        pads.append(bytes(1 << 20))\nexcept MemoryError:\n    pass\n\
         del pads[-10:]\ngc.collect()\njunk = None\nfails = 0\n\
         for i in range(300_000):\n    try:\n        t = (i,)\n    except MemoryError:\n        fails += 1\n\
         \x20       try:\n            u = [i]\n        except MemoryError:\n            fails += 1\n\
         print(fails)\n",
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "0\n");
}

/// Runs `cells` in one session under a memory limit of `mib` MiB.
fn run_cells_at(mib: u64, cells: &[&str]) -> Vec<Progress> {
    let engine = Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(mib << 20)));
    let mut session = Session::new(&engine).expect("session");
    cells
        .iter()
        .map(|src| {
            let code = engine.compile(src, "cell.py").expect("compiles");
            session.start(&code)
        })
        .collect()
}

/// An `except MemoryError` handler that drops the data that filled the
/// heap can allocate again, whichever request the fill was refused at.
/// Dropping allocates nothing and straight-line code has no safepoint, so
/// no collection ran before the handler's first allocation, and a display,
/// a lambda, `str(n)`, an exception or an instance was refused in the
/// handler with nearly the whole heap garbage: the instruction now waits
/// for a collection and runs again (`Vm::oom_retry_fault`). The walls [M]:
/// a list of short strs leaves the words space 24 B of free blocks and no
/// room for a segment at 8 and 16 MiB, and reaches the mark stack's
/// capacity, whose doubling (4 MiB) does not fit, at 64 MiB; strs of 200
/// chars fill the bytes space (440 to 2,600 B free), where `str(big)`
/// needs 4,001 B.
#[test]
fn a_memory_error_handler_allocates_after_dropping_its_data() {
    const SHORT: &str = "xs.append(str(len(xs)))";
    const LONG: &str = "xs.append('%0200d' % len(xs))";
    const HANDLERS: [&str; 11] = [
        "d = {'k': [1, 2, 3], 'msg': 'x' * 100000}",
        "d = {r: n}",
        "d = [r, r]",
        "d = (r, n)",
        "d = {r, 1}",
        "d = r[1:n]",
        "d = lambda: r",
        "d = str(12345678901234567890)",
        "d = ValueError('full')",
        "d = C()",
        "d = E('full')",
    ];
    let mut cases = Vec::new();
    // At the mark stack's wall no object fits; in the words space a last
    // free block of 24 B still holds a pair. No handler calls anything
    // before it allocates: a call is a safepoint, which collects.
    for handler in HANDLERS {
        cases.push((64, SHORT, handler));
    }
    for mib in [8, 16] {
        for handler in [HANDLERS[0], HANDLERS[1], HANDLERS[7], HANDLERS[9]] {
            cases.push((mib, SHORT, handler));
        }
    }
    for mib in [8, 16, 64] {
        cases.push((mib, LONG, "d = str(big)"));
    }
    let mut failed = Vec::new();
    for (mib, fill, handler) in cases {
        let src = format!(
            "class C: pass\nclass E(Exception): pass\nbig = 10 ** 4000\nn = 5\nxs = []\nr = 'start'\n\
             try:\n    while True:\n        {fill}\n\
             except MemoryError:\n    r = 'handler-ran'\n    xs = None\n    {handler}\n\
             \x20   r = 'handler-allocated'\nr\n"
        );
        let p = run_cells_at(mib, &[&src]).remove(0);
        if !matches!(&p, Progress::Complete(Some(c)) if c.repr == "'handler-allocated'") {
            failed.push(format!("{mib} MiB, {fill}, {handler}: {p:?}"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// What is not run again: a call that runs user code. A failure after an
/// `__init__` or a `__str__` returned is reported at the same `CALL` as
/// one before it started, so a rerun would run the method a second time
/// (`Vm::call_only_allocates` leaves out a class with `__init__` or
/// `__new__`, and `str`, `int` and `float` of anything but a builtin
/// scalar). Each method here fills memory, keeps nothing and returns a
/// value the call rejects, where raising the `TypeError` needs room: it
/// runs once and the call raises `MemoryError`. Retried, the call ran it
/// again after every collection, without end [M]; the fuel limit ends
/// such a run.
#[test]
fn a_call_that_ran_user_code_is_not_rerun_after_memory_error() {
    const FILL: &str = "        global n\n        n += 1\n        xs = []\n        try:\n\
         \x20           while True:\n                xs.append(str(len(xs)))\n\
         \x20       except MemoryError:\n            pass\n        return 1\n";
    for (def, call) in [
        ("class K:\n    def __init__(self):\n", "K()"),
        ("class O:\n    def __str__(self):\n", "str(O())"),
    ] {
        let src = format!(
            "n = 0\n{def}{FILL}r = 'start'\ntry:\n    {call}\n    r = 'made'\n\
             except MemoryError:\n    r = 'ME'\nexcept TypeError:\n    r = 'TE'\n(r, n)\n"
        );
        for mib in [17, 32, 64] {
            let limits = Limits::new()
                .with_memory(mib << 20)
                .with_fuel(Some(100_000_000));
            let (p, _) = run_with(limits, &src);
            assert!(
                matches!(&p, Progress::Complete(Some(c)) if c.repr == "('ME', 1)"),
                "{mib} MiB, {call}: {p:?}"
            );
        }
    }
}

/// A builtin runs only once the VM stack holds its call: when growing the
/// stack does not fit, nothing ran, so the call waits for a collection
/// and runs again. Each form calls a builtin first in a recursion with
/// 1 MiB of garbage and a few KiB free at 8 MiB: a builtin function, a
/// builtin type, a builtin method and a bound one. Before, where the
/// stack grew at that call, it raised `MemoryError` for 14 of these 37
/// headrooms of each form [M].
#[test]
fn a_builtin_call_whose_stack_does_not_fit_waits_for_a_collection() {
    for first in [
        "len(self.s)",
        "type(self) is C",
        "self.d.get(n, 0) == 0",
        "self.get(n, 0) == 0",
    ] {
        for free in (2..39).map(|k| k * 1000) {
            let setup = format!(
                "import gc\nclass C:\n    def __init__(self):\n        self.s, self.d = 'ab', {{}}\n\
                 \x20       self.get = self.d.get\n    def r(self, n):\n        assert {first}\n\
                 \x20       return self.r(n - 1) + 1 if n else 0\nc = C()\n\
                 def fits(n):\n    try:\n        bytes(n)\n    except MemoryError:\n        return False\n\
                 \x20   return True\nlo, hi = 1 << 16, 1 << 24\nwhile lo < hi:\n    mid = (lo + hi + 1) // 2\n\
                 \x20   ok = fits(mid)\n    gc.collect()\n    lo, hi = (mid, hi) if ok else (lo, mid - 1)\n\
                 pad = bytes(lo - (1 << 20) - {free})\ng = bytes(1 << 20)\n"
            );
            let cell = "g = None\ntry:\n    r = c.r(400)\nexcept MemoryError:\n    r = 'ME'\nr\n";
            let ps = run_cells_at(8, &[&setup, cell]);
            assert_eq!(ps[0], Progress::Complete(None), "{first}, {free} B free");
            assert!(
                matches!(&ps[1], Progress::Complete(Some(c)) if c.repr == "400"),
                "{first}, {free} B free: {:?}",
                ps[1]
            );
        }
    }
}

/// `Future.set_exception` hands off to its prelude twin, whose unit loads
/// on its first call: when the unit's code does not fit, nothing ran, so
/// the call waits for a collection and runs again. With 1 MiB of garbage
/// at 8 MiB it raised `MemoryError` (here at 4,000 B free [M]); in a loop
/// callback (shield's `_inner_done_callback`) that left the shield
/// unfinished, and the run ended with every task waiting.
#[test]
fn a_first_set_exception_whose_unit_does_not_fit_waits_for_a_collection() {
    let mut ran = 0;
    for free in (2..40).map(|k| k * 1000) {
        let setup = format!(
            "import asyncio, gc\nloop = asyncio.new_event_loop()\nfut = loop.create_future()\n\
             def fits(n):\n    try:\n        bytes(n)\n    except MemoryError:\n        return False\n\
             \x20   return True\nlo, hi = 1 << 16, 1 << 24\nwhile lo < hi:\n    mid = (lo + hi + 1) // 2\n\
             \x20   ok = fits(mid)\n    gc.collect()\n    lo, hi = (mid, hi) if ok else (lo, mid - 1)\n\
             pad = bytes(lo - (1 << 20) - {free})\ng = bytes(1 << 20)\n"
        );
        let cell = "g = None\ntry:\n    fut.set_exception(ValueError('x'))\n\
                    \x20   r = type(fut.exception()).__name__\nexcept MemoryError:\n    r = 'ME'\nr\n";
        let ps = run_cells_at(8, &[&setup, cell]);
        assert_eq!(ps[0], Progress::Complete(None), "{free} B free");
        // Where the cell's own code does not fit, it raises before it runs.
        if matches!(&ps[1], Progress::Error(e) if e.traceback == "MemoryError\n") {
            continue;
        }
        ran += 1;
        assert!(
            matches!(&ps[1], Progress::Complete(Some(c)) if c.repr == "'ValueError'"),
            "{free} B free: {:?}",
            ps[1]
        );
    }
    assert!(ran > 30, "{ran} headrooms ran the cell");
}

/// `str(e)` of a builtin exception whose arguments are scalars builds
/// only its text, so when the text does not fit it waits for a collection
/// and runs again, as `str` of a scalar does: the oracle's cannot fail there,
/// and `traceback` printed `<exception str() failed>` (235 of the budget
/// sweep's review lines clear). A `KeyError` (its text is the argument's repr)
/// and an `OSError` (`[Errno n] text: 'file'`) with 1 MiB of garbage and
/// 4 to 60 KB free at 8 MiB; before, the `KeyError` raised `MemoryError`
/// already at 4 KB free [M].
#[test]
fn str_of_a_builtin_exception_waits_for_a_collection() {
    let mut ran = 0;
    for e in ["KeyError('k' * 20000)", "OSError(2, 'gone', 'f' * 20000)"] {
        for free in (4..61).step_by(4).map(|k| k * 1000) {
            let setup = format!(
                "import gc\ne = {e}\nwant = str(e)\n\
                 def fits(n):\n    try:\n        bytes(n)\n    except MemoryError:\n        return False\n\
                 \x20   return True\nlo, hi = 1 << 16, 1 << 24\nwhile lo < hi:\n    mid = (lo + hi + 1) // 2\n\
                 \x20   ok = fits(mid)\n    gc.collect()\n    lo, hi = (mid, hi) if ok else (lo, mid - 1)\n\
                 pad = bytes(lo - (1 << 20) - {free})\ng = bytes(1 << 20)\n"
            );
            let cell =
                "g = None\ntry:\n    r = str(e) == want\nexcept MemoryError:\n    r = 'ME'\nr\n";
            let ps = run_cells_at(8, &[&setup, cell]);
            assert_eq!(ps[0], Progress::Complete(None), "{e}, {free} B free");
            // Where the cell's own code does not fit, it raises before it runs.
            if matches!(&ps[1], Progress::Error(x) if x.traceback == "MemoryError\n") {
                continue;
            }
            ran += 1;
            assert!(
                matches!(&ps[1], Progress::Complete(Some(c)) if c.repr == "True"),
                "{e}, {free} B free: {:?}",
                ps[1]
            );
        }
    }
    assert!(ran > 25, "{ran} headrooms ran the cell");
}

/// A `ModuleNotFoundError` whose `name` has no room raises `MemoryError`,
/// as the oracle would not make the error: it was raised with
/// `name` `None` and the refusal dropped (7 strs freed at 8 MiB [M]).
/// Swept across the room freeing 1 to 12 strs of a fill leaves.
#[test]
fn an_import_error_without_room_for_its_name_raises_memory_error() {
    for keep in 1..13 {
        let cell = format!(
            "import gc\nxs = []\ntry:\n    while True:\n        xs.append(str(len(xs)))\n\
             except MemoryError:\n    k = {keep}\n    while k:\n        xs.pop()\n        k -= 1\n\
             \x20   gc.collect()\ntry:\n    __import__('nope.sub')\n\
             except ModuleNotFoundError as e:\n    r = e.name\nexcept MemoryError:\n    r = 'ME'\n\
             xs = None\nr\n"
        );
        let ps = run_cells_at(8, &[&cell]);
        assert!(
            matches!(&ps[0], Progress::Complete(Some(c)) if c.repr == "'nope'" || c.repr == "'ME'"),
            "{keep} freed: {:?}",
            ps[0]
        );
    }
}

/// The limit of that: a handler that keeps the data has only the room the
/// fill left, which may be none. A collection frees nothing, so the
/// handler's allocation raises `MemoryError` again, uncaught here. The
/// session goes on: the next cell reads what the handler set.
#[test]
fn a_memory_error_handler_that_keeps_its_data_may_be_refused_again() {
    for mib in [17, 32, 64] {
        let ps = run_cells_at(
            mib,
            &[
                "xs = []\nr = 'start'\n\
                 try:\n    while True:\n        xs.append(str(len(xs)))\n\
                 except MemoryError:\n    r = 'handler-ran'\n    d = {'k': [1, 2, 3], 'msg': 'x' * 100}\n\
                 \x20   r = 'handler-allocated'\nr\n",
                "r",
            ],
        );
        assert_eq!(error_of(&ps[0]).type_name, "MemoryError", "{mib} MiB");
        assert!(
            matches!(&ps[1], Progress::Complete(Some(c)) if c.repr == "'handler-ran'"),
            "{mib} MiB: {:?}",
            ps[1]
        );
    }
}

/// `+=` and the other in-place operators on an instance of a list, dict or
/// set subclass change its backing object before they can fail, as on the
/// builtin type, so they do not run again after a collection: `x += c` on
/// a list subclass once appended `c`'s first items twice (`ok False 8` at
/// pads 12,058,624-14,417,920 [M]). Swept across that window.
#[test]
fn an_in_place_op_on_a_subclass_is_not_rerun() {
    for pad in (12_058_624..14_680_000).step_by(1 << 19) {
        let src = format!(
            "import gc\nclass L(list): pass\nx = L()\nfor i in range((1 << 20) - 3): x.append(i)\n\
             keep = [bytearray(1 << 20) for _ in range(216)]\npad = bytearray({pad})\n\
             c = [-1, -2, -3, -4, -5]\ngc.collect()\nt = [0] * 300000\nt = None\nn0 = len(x)\n\
             try:\n    x += c\n    r = 'ok'\nexcept MemoryError:\n    r = 'ME'\n\
             print(r, x[n0:] == c[:len(x) - n0], len(x) - n0)\n"
        );
        let (p, out) = run(&src);
        assert!(matches!(p, Progress::Complete(_)), "{pad}: {p:?}");
        // All of `c` once, or nothing (a list grows before it changes).
        assert!(
            out == "ok True 5\n" || out == "ME True 0\n",
            "pad {pad}: {out}"
        );
    }
}

/// A list's `+=` and `*=` run again after a collection only when nothing
/// ran that the rerun would repeat: a user `__iter__`, a generator and an
/// `__index__` (and a `__rmul__` before it) are each called once around a
/// `MemoryError`, swept across the pads where a retry of the native op
/// turns `ME` into `ok` [M]. The operand's own iteration fails as
/// `CPython`'s does, keeping what it appended.
#[test]
fn a_retried_list_op_never_calls_user_code_again() {
    for (kind, make, op, pads) in [
        (
            "iter",
            "class S(list):\n    def __iter__(self):\n        global n\n        n += 1\n        return iter(c)\ny = S()",
            "x += y",
            (13_631_488..15_204_353).step_by(1 << 18),
        ),
        (
            "gen",
            "def g():\n    global n\n    n += 1\n    yield from c\ny = None",
            "x += g()",
            (13_631_488..15_204_353).step_by(1 << 18),
        ),
        (
            "index",
            "class R:\n    def __rmul__(self, o):\n        global n\n        n += 100\n        return NotImplemented\n\
             \x20   def __index__(self):\n        global n\n        n += 1\n        return 2\ny = R()",
            "x *= y",
            (16_056_320..16_449_537).step_by(1 << 16),
        ),
    ] {
        for pad in pads {
            let src = format!(
                "import gc\nn = 0\nx = []\nfor i in range((1 << 20) - 3): x.append(i)\n\
                 c = [-1, -2, -3, -4, -5]\n{make}\nkeep = [bytearray(1 << 20) for _ in range(216)]\n\
                 pad = bytearray({pad})\ngc.collect()\nt = [0] * 300000\nt = None\nn0 = len(x)\n\
                 try:\n    {op}\n    r = 'ok'\nexcept MemoryError:\n    r = 'ME'\n\
                 tail = x[n0:n0 + 5]\n\
                 good = x[n0 - 1] == n0 - 1 and tail in (c[:len(tail)], list(range(len(tail))))\n\
                 print(r, n, len(x) - n0 if good else 'changed')\n"
            );
            let (p, out) = run(&src);
            assert!(matches!(p, Progress::Complete(_)), "{kind} {pad}: {p:?}");
            let (calls, full) = if kind == "index" {
                ("101", "1048573")
            } else {
                ("1", "5")
            };
            // All of it, nothing, or (iterating the operand) a prefix of it.
            let ok = [format!("ok {calls} {full}\n"), format!("ME {calls} 0\n")];
            let prefix = kind != "index" && (1..5).any(|k| out == format!("ME {calls} {k}\n"));
            assert!(ok.contains(&out) || prefix, "{kind}, pad {pad}: {out}");
        }
    }
}

/// A list's `+=` and `extend` that run out of memory leave the list as it
/// was, as `CPython`'s do for a list source: its buffer grows once, to the
/// final length, before any item is written. They once kept the items
/// appended into the old buffer's room before the growth that failed.
#[test]
fn a_failed_list_extend_leaves_the_list_unchanged() {
    for (make, op) in [
        ("x = [0] * 1_000_000", "x += c"),
        ("class L(list): pass\nx = L([0] * 1_000_000)", "x += c"),
        ("x = [0] * 1_000_000", "x.extend(c)"),
        ("x = [0] * 1_000_000", "x += iter(c)"),
    ] {
        let src = format!(
            "{make}\nx.append(1)\nc = [2] * 2_000_000\nn0 = len(x)\n\
             try:\n    {op}\n    r = 'ok'\nexcept MemoryError:\n    r = 'ME'\n\
             print(r, len(x) - n0, x[-1])\n"
        );
        let (p, out) = run_with(Limits::new().with_memory(48 << 20), &src);
        assert!(matches!(p, Progress::Complete(_)), "{op}: {p:?}");
        assert_eq!(out, "ME 0 1\n", "{make}; {op}");
    }
}

/// Under a limit below 8 MiB, the next full segment (1 MiB) is more than
/// the 1/8 of the limit the pressure rule keeps free, so a heap of garbage
/// once failed to grow before any collection: a loop with almost nothing
/// live raised `MemoryError` at 1.5–3 MiB and passed at 1.25 and 4 MiB.
#[test]
fn garbage_never_fills_a_small_memory_limit() {
    for kib in [1536, 2048, 3072, 5120] {
        let limits = Limits::new().with_memory(kib << 10);
        let (p, out) = run_with(
            limits,
            "for i in range(20000):\n    x = [i] * 50\nprint('done')\n",
        );
        assert!(matches!(p, Progress::Complete(_)), "{kib} KiB: {p:?}");
        assert_eq!(out, "done\n", "{kib} KiB");
    }
}

/// A series of ever-larger blocks with a small object kept beside each, as
/// an accumulate loop builds one. Small objects were once bumped at the
/// frontier before freed space was reused: each kept object landed just past
/// the block the round before freed, so every freed block was a little too
/// short for the next and the heap committed a block per round. At 256 MiB
/// these loops raised `MemoryError` at 10,540 to 15,378 rounds with under
/// 2 MB live, and 4,000 rounds needed 20 to 48 MiB; they now need 1 to 2 MiB
/// [M]. `CPython` completes them in a few MB.
#[test]
fn a_growing_series_beside_kept_small_objects_reuses_its_space() {
    for (src, want) in [
        (
            "rows = []\nfor i in range(4000):\n    rows = rows + [(i, 'row')]\n\
             print(len(rows), rows[-1])\n",
            "4000 (3999, 'row')\n",
        ),
        (
            "res = ()\nfor i in range(4000):\n    res += ({'id': i},)\n\
             print(len(res), res[-1])\n",
            "4000 {'id': 3999}\n",
        ),
        (
            "keep = []\nfor n in range(1, 4000):\n    keep.append((n,))\n    t = [None] * n\n\
             print(len(keep), len(t))\n",
            "3999 3999\n",
        ),
    ] {
        let (p, out) = run_with(Limits::new().with_memory(8 << 20), src);
        assert!(matches!(p, Progress::Complete(_)), "{src}: {p:?}");
        assert_eq!(out, want, "{src}");
    }
}

/// A growing series whose blocks each outlive a few collections (a window
/// of the last 40) beside a kept small object per round. A sweep once listed
/// the free space after every live block, its room included, so the next
/// kept object landed in the room, and once the block died it was again a
/// few units too short for its successor: this needed 66,432 KiB, and now
/// 10,304 [M].
#[test]
fn a_live_medium_block_keeps_its_room_across_a_sweep() {
    let src = "from collections import deque\nwin = deque(maxlen=40)\nkeep = []\n\
               for n in range(64, 16000):\n    win.append([None] * n)\n    keep.append((n,))\n\
               print(len(keep), len(win[-1]))\n";
    let (p, out) = run_with(Limits::new().with_memory(16 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "15936 15999\n");
}

/// Heavy churn of mixed sizes (small tuples and dicts, medium lists, byte
/// blocks up to 20 KB) beside a growing series stays near `CPython`'s peak:
/// `CPython` peaks at 12.6 MB traced and 24.6 MB resident; it completes at
/// 23 MiB and from 25 MiB here (where collections fall decides the edge), and
/// needed 128 MiB when small objects were bumped before freed space was
/// reused [M].
#[test]
fn mixed_size_churn_stays_near_cpythons_peak() {
    let src = "import random\nrng = random.Random(534)\nlive = [None] * 3000\nrows = []\n\
               for i in range(48_000):\n    k = rng.randrange(8)\n    if k < 4:\n        \
               v = (i, 'x' * rng.randrange(40))\n    elif k < 6:\n        \
               v = {'id': i, 'tags': [i] * rng.randrange(8)}\n    elif k == 6:\n        \
               v = [i] * rng.randrange(64, 4000)\n    else:\n        \
               v = 'y' * rng.randrange(500, 20000)\n    \
               live[rng.randrange(len(live))] = v\n    if i % 4 == 0:\n        \
               rows = rows + [(i, 'row')]\n\
               print(len(rows), sum(len(x) for x in live if x is not None))\n";
    let (p, out) = run_with(Limits::new().with_memory(32 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "12000 4712216\n");
}

/// A one-char str of a Latin-1 char is shared, as an ASCII one is and as
/// `CPython` shares them: the chars of a long text then cost a slot each. They
/// once cost a str each, about 74 B per char, so `tuple('é' * 8_000_000)`
/// failed at the default limit while `tuple('a' * 8_000_000)` fit.
#[test]
fn latin1_chars_are_shared_like_ascii_ones() {
    let src = "t = tuple('\\xe9' * 200_000)\nu = list('\\xff\\x80' * 100_000)\n\
               print(len(t), t[0] is t[-1], u[0] is chr(255), u[1] is '\\x80', \
               chr(0x100) is chr(0x100), t[0] == '\\xe9')\n";
    let (p, out) = run_with(Limits::new().with_memory(6 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "200000 True True True False True\n");
}

/// A cell that doubles a `repr` near the memory limit is bounded by fuel
/// and time: repr text costs fuel by its length (it once cost one unit per
/// item, so a cell with 20,000 fuel built tens of MB), and the buffer grows
/// geometrically up to the limit (it once grew by each write there, a copy
/// of the whole buffer per write).
#[test]
fn doubling_a_repr_near_the_memory_limit_is_bounded_by_fuel_and_time() {
    let engine = Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(16 << 20)));
    let code = engine
        .compile(
            "s = '\\x01'\nn = 0\ntry:\n    while True:\n        s = repr([s, ''])\n        n += 1\nexcept MemoryError:\n    pass\n(n, len(s))",
            "repr.py",
        )
        .expect("compiles");
    let started = std::time::Instant::now();
    let mut session = Session::new(&engine).expect("session");
    session.set_fuel(Some(20_000));
    let p = session.start(&code);
    assert!(
        matches!(
            p,
            Progress::Parked {
                reason: ParkReason::Fuel
            }
        ),
        "the doubling ran past its fuel: {p:?}"
    );
    session.set_fuel(None);
    let Ok(Progress::Complete(Some(c))) = session.resume(Resume::Continue) else {
        panic!("did not complete");
    };
    let (n, len) = c
        .repr
        .trim_matches(['(', ')'])
        .split_once(", ")
        .expect("pair");
    let (n, len): (u32, u64) = (n.parse().expect("n"), len.parse().expect("len"));
    assert!(
        n > 10 && len > 1 << 20,
        "stopped early: {n} steps, {len} bytes"
    );
    let elapsed = started.elapsed();
    assert!(elapsed.as_secs() < 20, "took {elapsed:?}");
}

#[path = "../../../fuzz/fuzz_targets/parse_input.rs"]
mod parse_input;

/// The `parse` and `compile` fuzz targets' seeds parse on their thread: the
/// address-sanitized build overflowed the old 1 MiB stack at 35 nesting
/// levels (this debug build does too), and 8 MiB on brackets behind a
/// comment ended by a lone `\r`, which the pre-scan did not count (a
/// release build needed 5 MiB). An error, not a crash, is the expected
/// outcome.
#[test]
fn parse_seeds_fit_the_fuzz_targets_stack() {
    for name in [
        "parse-asan-stack-overflow-d5d27626",
        "compile-stack-overflow-cr-comment-1a670fb6",
    ] {
        let path = format!(
            "{}/../../conformance/breadth/fuzz/artifacts/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let src = parse_input::source(&std::fs::read(path).expect("seed")).expect("source");
        let parsed = std::thread::Builder::new()
            .stack_size(parse_input::STACK)
            .spawn(move || mm_parse::parse(&src).map(|_| ()))
            .expect("spawn")
            .join()
            .expect("parses without a panic");
        assert!(parsed.is_err(), "{name}");
    }
}

#[path = "../../../fuzz/fuzz_targets/vm_bytecode_input.rs"]
mod vm_bytecode_input;

/// The `vm_bytecode` fuzz target's slow seeds (20,000 fuel, 64 MiB): a
/// cell that keeps escaping a growing `repr`, one `repr` of shared
/// containers that walked up to the memory limit (104M items, 18 s in a
/// debug build), caught `NameError`s that each computed their "Did you
/// mean" hint, and `in` scans of a long list that charged no fuel (33 s
/// without a sanitizer). The first is now bounded by fuel, the second parks
/// on fuel in the prelude twin after a walk of the fuel left, the third
/// computes the hint only when the exception is rendered, the fourth
/// charges one unit per item compared.
#[test]
fn vm_bytecode_slow_seeds_finish_promptly() {
    for (name, seconds) in [
        ("vm_bytecode-timeout-escape-17f52abd", 10),
        ("vm_bytecode-timeout-repr-13fd8ca2", 2),
        ("vm_bytecode-slow-namehint-7a9ffa8d-min", 2),
        ("vm_bytecode-slow-in-08c658ac-min", 2),
    ] {
        let path = format!(
            "{}/../../conformance/breadth/fuzz/artifacts/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let data = std::fs::read(path).expect("seed");
        let started = std::time::Instant::now();
        vm_bytecode_input::run(&data);
        let elapsed = started.elapsed();
        assert!(elapsed.as_secs() < seconds, "{name} took {elapsed:?}");
    }
}

/// The `vm_bytecode` crash from the 0.0.1 soak pre-run: verified bytecode
/// that ran `STA_DEREF` on a register holding a list replaced the list's
/// buffer with an int, and a later `del lst[1]` panicked. The deref ops
/// now raise `SystemError` on anything but a cell.
#[test]
fn vm_bytecode_deref_of_a_non_cell_does_not_panic() {
    let path = format!(
        "{}/../../conformance/breadth/fuzz/artifacts/vm_bytecode-crash-sta-deref-3edd3f97-min",
        env!("CARGO_MANIFEST_DIR")
    );
    vm_bytecode_input::run(&std::fs::read(path).expect("seed"));
}

/// The `vm_bytecode` crash from the 0.0.4 campaign: two edits leave a code
/// object that verifies with a live table `check_live` refuses (pc 10
/// reads register 1, dead there). A collection cleared the register, and
/// in a build with debug assertions the dispatch loop's read of the poison
/// panicked; a shipped build reads `UNDEFINED` and raises `TypeError`. A
/// debug build now clears the registers of a code whose table `check_live`
/// refuses to `UNDEFINED` too (mm-engine `dead_fill`), and the target runs
/// such a table as it is.
#[test]
fn vm_bytecode_wrong_live_table_does_not_panic() {
    let path = format!(
        "{}/../../conformance/breadth/fuzz/artifacts/vm_bytecode-crash-dead-live-c36f0bbc-min",
        env!("CARGO_MANIFEST_DIR")
    );
    vm_bytecode_input::run(&std::fs::read(path).expect("seed"));
}

#[test]
fn a_caught_name_error_costs_no_hint_until_it_is_rendered() {
    // Every NameError (and AttributeError) computed its "Did you mean"
    // over all globals and builtins when raised, uncharged, caught or not:
    // 200,000 caught ones took 8.35 s on mm, 0.06 s on CPython. CPython
    // computes it when the traceback is printed; so does mm now, and the
    // computation is charged as it runs (one unit per candidate name), so
    // fuel is the measure: a hint computed when raised costs the caught
    // errors 11.7M units for the names, 14.5M for the class's 201
    // attributes and 0.59M for the module's, against 51K for the cell [M].
    let engine = Engine::new(EngineConfig::default());
    let out = Arc::new(Mutex::new(String::new()));
    let listen = |session: &mut Session| {
        let sink = Arc::clone(&out);
        session.set_output(Box::new(move |s: &str| {
            sink.lock().expect("output lock").push_str(s);
        }));
    };
    let cell = |session: &mut Session, src: &str| {
        let code = engine.compile(src, "hint.py").expect("compiles");
        session.set_fuel(Some(u64::MAX / 2));
        let p = session.start(&code);
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
        u64::MAX / 2 - session.fuel().expect("fuel")
    };
    let mut session = Session::new(&engine).expect("session");
    listen(&mut session);
    let fuel = cell(
        &mut session,
        "\
import traceback
class C:
    colour = 1
for k in range(200):
    setattr(C, f'colour{k}', k)
c = C()
for i in range(30000):
    try:
        pirnt
    except NameError as e:
        err = e
    try:
        c.color
    except AttributeError:
        pass
    try:
        traceback.sqr
    except AttributeError:
        pass
",
    );
    assert!(fuel < 200_000, "caught errors charged {fuel}");
    // The pending hint survives a snapshot, and reads as it always did.
    let image = session.snapshot().expect("snapshot");
    let mut session = engine.restore(&image).expect("restore");
    listen(&mut session);
    let fuel = cell(
        &mut session,
        "\
print(traceback.format_exception(err)[-1], end='')
for i in range(100):
    try:
        pirnt
    except NameError as e:
        traceback.format_exception(e)
",
    );
    assert_eq!(
        *out.lock().expect("output lock"),
        "NameError: name 'pirnt' is not defined. Did you mean: 'print'?\n"
    );
    // A hundred renders over some 200 candidates each.
    assert!(fuel > 20_000, "rendering charged {fuel}");
}

/// The repr seed's shape: shared containers whose `repr` describes far
/// more text than they hold.
const SHARED_GRAPH: &str = "a = [0]\nfor _ in range(20):\n    a = [a, a]\n";

#[test]
fn a_long_container_repr_inside_a_cell_parks_on_fuel() {
    // One native walk rendered the whole repr (7.3 MB here) between two
    // safepoints and charged it afterwards; with limited fuel it now hands
    // the rest to the prelude twin, which parks. The first park overdrew
    // 8.5M units; now only the twin's joins and its `'[' + body + ']'`
    // charge their copies (a unit per 64 bytes each, 115,000 units for the
    // 7.3 MB body) after them.
    let src = format!(
        "{SHARED_GRAPH}s = f'{{a}}'\nprint(len(s), len(repr([a])), len(str((a, 1))), len('%r' % (a,)))\n"
    );
    let module = mm_parse::parse(&src).expect("parses");
    let program = mm_compile::compile(&module, mm_compile::Options::default()).expect("compiles");
    let config = mm_engine::VmConfig {
        heap: mm_core::HeapConfig {
            memory_limit: 64 << 20,
            ..mm_core::HeapConfig::default()
        },
        recursion_limit: 200,
        fuel: Some(20_000),
        stdlib: mm_stdlib::MODULES,
        natives: &mm_natives::BUNDLE,
    };
    let mut vm = mm_engine::Vm::new(config).expect("vm");
    let out = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&out);
    vm.set_output(Box::new(move |_, s: &str| {
        sink.lock().expect("output lock").push_str(s);
    }));
    let entry = vm.load(&program, "graph.py", "").expect("loads");
    let mut exit = vm.run(entry);
    let mut parks = 0;
    while let mm_engine::Exit::Parked(mm_engine::ParkReason::Fuel) = exit {
        let (_, overdraft) = vm.fuel_account();
        assert!(overdraft < 300_000, "park {parks} overdrew {overdraft}");
        parks += 1;
        vm.set_fuel(Some(20_000));
        exit = vm.resume();
    }
    assert!(matches!(exit, mm_engine::Exit::Complete(_)), "{exit:?}");
    // The whole render's cost, in 20,000-unit slices: 4,384 [M].
    assert!((100..6_000).contains(&parks), "{parks} parks");
    assert_eq!(
        *out.lock().expect("output lock"),
        "7340028 7340030 7340033 7340028\n"
    );
}

#[test]
fn a_deep_container_repr_parked_on_fuel_costs_about_a_park_per_level() {
    // A repr the native walk cannot finish in the fuel left continues in
    // the prelude twin a nesting level at a time, parking about once per
    // level (3328 parks here). Each level also looked for itself among the
    // containers it is inside with a scan, some D²/2 units more for a
    // nesting D deep: 10522 parks here, where the unparked repr costs a
    // few units per level.
    let engine = Engine::new(EngineConfig::default());
    let code = engine
        .compile(
            "x = []\nfor _ in range(3000):\n    x = [x]\nlen(repr(x))",
            "deep.py",
        )
        .expect("compiles");
    let mut session = Session::new(&engine).expect("session");
    session.set_fuel(Some(500));
    let mut p = session.start(&code);
    let mut parks = 0;
    while let Progress::Parked { .. } = p {
        parks += 1;
        assert!(parks < 5000, "parked {parks} times");
        session.set_fuel(Some(500));
        p = session.resume(Resume::Continue).expect("resumes");
    }
    let Progress::Complete(Some(c)) = p else {
        panic!("{p:?}")
    };
    assert_eq!(c.repr, "6002");
}

#[test]
fn a_cut_completion_repr_stops_walking_past_what_the_cut_keeps() {
    // A completion `repr` cut head-and-tail rendered up to the memory
    // limit (here 64 MiB of a 117 MB text) to keep an end it never
    // reached; it now stops a bounded way past the limit and marks the
    // rest as omitted. The walk charges fuel by the byte (about 2.3 units
    // for the repr and str together [M]), so fuel measures how far it went:
    // a walk to the memory limit was a MemoryError, and one to 8 MiB costs
    // 19M units.
    let limits = Limits::new().with_memory(64 << 20);
    let engine = Engine::new(EngineConfig::new().with_limits(limits));
    let src = SHARED_GRAPH.replace("20", "24") + "a\n";
    let code = engine.compile(&src, "graph.py").expect("compiles");
    // What each cut walks: the limit for `Head`, max(8 x limit, 1 MiB) for
    // a container under `HeadTail`.
    for (cut, walk) in [
        (micro_monty::TextCut::Head, 1000),
        (micro_monty::TextCut::HeadTail, 1 << 20),
    ] {
        let mut session = Session::new(&engine).expect("session");
        session.set_text_limit(1000);
        session.set_text_cut(cut);
        session.set_fuel(Some(u64::MAX / 2));
        let p = session.start(&code);
        let fuel = u64::MAX / 2 - session.fuel().expect("fuel");
        let Progress::Complete(Some(c)) = p else {
            panic!("{p:?}")
        };
        assert!(c.repr_truncated && c.str_truncated, "{cut:?}");
        assert!(c.repr.len() <= 1000 && c.str.len() <= 1000, "{cut:?}");
        assert!(
            c.repr
                .starts_with("[[[[[[[[[[[[[[[[[[[[[[[[[0], [0]], [[0], [0]]"),
            "{}",
            c.repr
        );
        if cut == micro_monty::TextCut::HeadTail {
            assert!(c.repr.ends_with(" ... [more omitted]"), "{}", c.repr);
        }
        assert!(fuel < 3 * walk, "{cut:?} charged {fuel}");
    }
}

/// The intern table keeps every name within a fixed walk of its hash's
/// slot (docs/spec.md §5): names a guest picks by `hash()` for one place
/// of every table the memory limit allows double the table until one
/// does not fit, and the next is a `MemoryError` the guest can catch;
/// the session goes on, and the name interns once the others are gone.
#[test]
fn names_crowded_in_the_intern_table_raise_memory_error() {
    let (p, out) = run_with(
        Limits::new().with_memory(2 << 20),
        "\
import gc
class O:
    pass
o = O()
names = []
k = 0
while len(names) < 200:
    k += 1
    s = 'q' + str(k)
    if hash(s) & 65535 < 64:
        names.append(s)
taken = 0
try:
    for s in names:
        hasattr(o, s)
        taken += 1
    print('never refused')
except MemoryError:
    print('refused', 128 < taken < 200)
refused = names[taken]
for attempt in range(2):
    try:
        setattr(o, refused, 1)
        print('set')
    except MemoryError:
        print('refused again')
print(hasattr(o, 'other'), getattr(o, 'x' + 'y', 2))
s = names = None
gc.collect()
setattr(o, refused, 3)
print(getattr(o, refused))
",
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(
        out,
        "refused True\nrefused again\nrefused again\nFalse 2\n3\n"
    );
}

/// The empty str and each char up to U+00FF are one object however they
/// are made, across a collection and a restore.
#[test]
fn one_char_strs_are_shared_across_collections_and_restores() {
    const SAME: &str = "\
a, e = 'a', '\u{e9}'
made = ['abc'[0], chr(97), str(b'a', 'ascii'), list('a')[0], 'xa'.strip('x'), json.loads('\"a\"'),
        getattr(o, 'a', 'a'), ''.join(['a'])]
print(all(x is a for x in made), '\u{e9}t\u{e9}'[0] is e, chr(233) is e, list('\u{e9}')[0] is e,
      ''.join([]) is '', 'ab'[2:] is '', [''.join(['b']), ''.join(['a', 'b']), chr(98) + chr(99)] == ['b', 'ab', 'bc'])";
    let engine = Engine::new(EngineConfig::default());
    let mut session = Session::new(&engine).expect("session");
    let out = Arc::new(Mutex::new(String::new()));
    let attach = |session: &mut Session| {
        let sink = Arc::clone(&out);
        session.set_output(Box::new(move |s: &str| {
            sink.lock().expect("output lock").push_str(s);
        }));
    };
    let run = |session: &mut Session, src: &str| {
        let p = session.start(&engine.compile(src, "test.py").expect("compiles"));
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    };
    attach(&mut session);
    run(&mut session, "import gc, json\nclass O:\n    pass\no = O()");
    run(&mut session, SAME);
    run(&mut session, "gc.collect()");
    run(&mut session, SAME);
    let image = session.snapshot().expect("snapshot");
    let mut restored = engine.restore(&image).expect("restores");
    attach(&mut restored);
    run(&mut restored, SAME);
    run(&mut restored, "gc.collect()");
    run(&mut restored, SAME);
    assert_eq!(
        out.lock().expect("output lock").as_str(),
        "True True True True True True True\n".repeat(4)
    );
    // A shared char nothing else holds goes with a collection, and is
    // made again: the engine's own reference to it does not outlive it.
    out.lock().expect("output lock").clear();
    run(
        &mut restored,
        "\
for c in range(128, 256):
    chr(c)
gc.collect()
filler = [str(i) + 'x' for i in range(20_000)]
print([ord(chr(c)) for c in range(128, 256)] == list(range(128, 256)),
      all(len(chr(c)) == 1 for c in range(256)), ''.join(map(chr, range(65, 70))))",
    );
    assert_eq!(
        out.lock().expect("output lock").as_str(),
        "True True ABCDE\n"
    );
}

#[test]
fn memory_limit_raises_memory_error() {
    let limits = Limits::new().with_memory(8 << 20);
    let (p, out) = run_with(
        limits,
        "try:\n    x = [0] * 10_000_000\nexcept MemoryError:\n    print('caught')\nl = []\nwhile True:\n    l.append('x' * 1000)\n",
    );
    assert_eq!(out, "caught\n");
    assert_eq!(error_of(&p).type_name, "MemoryError");
    // A full heap raises a fresh MemoryError each time, as CPython's free
    // list gives one, so its traceback does not grow by a raise's frames
    // each time, nor keep a note (it grew 3, 6, 9 frames); like CPython's,
    // it has no context, also inside an `except` block.
    let (p, out) = run_with(
        Limits::new().with_memory(8 << 20),
        "\
import traceback
def f(n):
    return f(n - 1) if n else {i: i for i in range(10**7)}
for i in range(3):
    try:
        try:
            f(1) if i != 1 else None
            raise KeyError if i == 1 else None
        except KeyError:
            f(1)
    except MemoryError as e:
        print(len(traceback.extract_tb(e.__traceback__)), type(e.__context__).__name__,
              hasattr(e, '__notes__'))
        e.add_note('n')
",
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(
        out,
        "3 NoneType False\n3 NoneType False\n3 NoneType False\n"
    );
    // An int result past the limit is refused before anything is built:
    // the shift's 2^40-bit result would otherwise ask the host allocator
    // for 128 GiB and abort the process.
    let (p, out) = run_with(
        Limits::new().with_memory(64 << 20),
        "\
def refused(f):
    try:
        f()
    except MemoryError:
        print('refused')
n = 1 << 40
a = 1 << 60_000_000
refused(lambda: 1 << n)
refused(lambda: 7 ** 1000 << n)
refused(lambda: a * a)
refused(lambda: 3 ** (n >> 10))
",
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "refused\n".repeat(4));
}

#[test]
fn no_object_is_bigger_than_64_mib_whatever_the_memory_limit() {
    // With 1 GiB to spend, 64 MiB of str data, list slots or bytearray is
    // the most one object holds: one more byte or slot is a MemoryError,
    // and growth one item at a time still reaches the cap.
    let (p, out) = run_with(
        Limits::new().with_memory(1 << 30),
        "\
def size(f):
    try:
        return len(f())
    except MemoryError:
        return 'MemoryError'
M = 64 << 20
print(size(lambda: 'a' * M), size(lambda: 'a' * (M + 1)), size(lambda: b'a' * (M + 1)))
print(size(lambda: [0] * (M // 8)), size(lambda: (0,) * (M // 8 + 1)))
x = [0] * 5_000_000
while len(x) < M // 8:
    x.append(0)
print(size(lambda: x), size(lambda: x.append(0) or x))
b = bytearray(M - 9)
for _ in range(9):
    b.append(1)
print(len(b), size(lambda: b.append(1) or b))
",
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(
        out,
        "67108864 MemoryError MemoryError\n8388608 MemoryError\n8388608 MemoryError\n67108864 MemoryError\n"
    );
}

#[test]
fn bytearray_growth_is_charged_to_the_memory_limit() {
    // A refused growth raises before the length changes; `clear()` drops
    // the block, so after a collection the same budget fits growth again.
    let (p, out) = run_with(
        Limits::new().with_memory(8 << 20),
        "
b = bytearray(3 << 20)
src = bytes(2 << 20)
def splice():
    b[0:0] = src
def repeat():
    global b
    b *= 3
for grow in (lambda: b.extend(src), splice, repeat):
    try:
        grow()
    except MemoryError:
        print('refused', len(b))
b.clear()
b += src
print(len(b))
while True:
    b += src
",
    );
    assert_eq!(
        out,
        "refused 3145728\nrefused 3145728\nrefused 3145728\n2097152\n"
    );
    assert_eq!(error_of(&p).type_name, "MemoryError");
}

#[test]
fn bytearray_appends_in_spare_capacity_then_grows() {
    let (p, _) = run("\
b = bytearray(b'a' * 180 + b'z' * 76)
del b[192:]
src = bytearray(b'b' * 31)
b.append(255)
b += src
b.extend(b'c' * 32)
prefix = b'a' * 180 + b'z' * 12 + b'\\xff' + b'b' * 31 + b'c' * 32
assert b == prefix
b.extend(b'd' * 65)
b += b''
b.extend(b'')
assert b == prefix + b'd' * 65
assert src == b'b' * 31
");
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
}

#[test]
fn bytearray_sum_preserves_start_types_and_step_boundary() {
    let (p, _) = run("\
b = bytearray(b'\\x05\\x14\\x2c')
assert sum(b, -37) == 32
assert sum(b, (1 << 47) - 1) == (1 << 47) + 68
assert sum(b, -0.5) == 68.5
assert sum(bytearray(), True) is True
b *= 43690
b.append(254)
assert len(b) == (1 << 17) - 1
assert sum(b, -37) == 69 * 43690 + 254 - 37
b.append(251)
assert len(b) == 1 << 17
assert sum(b, -37) == 69 * 43690 + 254 + 251 - 37
");
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
}

#[test]
fn native_formatting_bounds_width_and_complex_precision() {
    let (p, out) = run_with(
        Limits::new().with_memory(8 << 20),
        "
for operation in [
    lambda: format(17, '2147483647d'),
    lambda: format(17, '02147483647_x'),
    lambda: format(1.25, '>2147483647f'),
    lambda: format('x', '02147483647'),
    lambda: format(1j, '>2147483647'),
    lambda: f'{True:2147483647d}',
    lambda: '{:2147483647}'.format('x'),
    lambda: format(1+2j, '.1073741824f'),
    lambda: format(1+2j, '.1073741824e'),
    lambda: format(1+2j, '#.1073741824g'),
]:
    try:
        operation()
    except MemoryError:
        pass
    else:
        raise AssertionError('oversized format succeeded')

# Large precision is legal when the result fits; Rust's float formatter has
# a smaller precision ceiling, so the native path must not pass it through.
text = format(1+2j, '.65536f')
assert text == '1.' + '0' * 65536 + '+2.' + '0' * 65536 + 'j'
assert format(1+2j, '.1073741824g') == '1+2j'
assert format(complex(float('inf'), float('inf')), '.1073741824f') == 'inf+infj'
assert format(complex(0, float('inf')), '#.1073741824') == 'infj'
assert format(-17, '🙂^9d') == '🙂🙂🙂-17🙂🙂🙂'
class Custom:
    def __format__(self, spec):
        return 'custom'
assert format(Custom(), '2147483647') == 'custom'
print('bounded and usable')
",
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "bounded and usable\n");
    // Width counts characters, but admission must include UTF-8 fill bytes.
    // Both the roughly 8 MiB native output and its arena copy must fit;
    // 16 MiB is insufficient once the rest of the session is counted too.
    for (memory, expected) in [
        (8 << 20, "bounded\n"),
        (16 << 20, "bounded\n"),
        (32 << 20, "2097152\n"),
    ] {
        let (p, out) = run_with(
            Limits::new().with_memory(memory),
            "try:\n    text = format('x', '🙂>2097152')\nexcept MemoryError:\n    print('bounded')\nelse:\n    assert text[-2:] == '🙂x'\n    print(len(text))",
        );
        assert!(matches!(p, Progress::Complete(_)), "{memory}: {p:?}");
        assert_eq!(out, expected, "{memory}");
    }
}

#[test]
fn starred_displays_calls_and_unpacking_copy_slot_to_slot() {
    // Results of 0.32, 0.22 and 0.22 of the limit beside inputs as large:
    // native copies of the items beside them did not fit [M].
    for (source, expected) in [
        (
            "M = 16 << 20\nl = [0] * (M * 32 // 1600)\nc = [1] * (M * 32 // 1600)\nx = [*l, *c]\nprint(len(x) == len(l) + len(c))",
            "True\n",
        ),
        (
            "M = 16 << 20\nl = [0] * (M * 22 // 1600)\nc = [1] * (M * 22 // 1600)\na, *b = [0, *l, *c]\nprint(len(b) == len(l) + len(c))",
            "True\n",
        ),
        (
            "M = 16 << 20\ndef f(*a):\n    return len(a)\nt = (0,) * (M * 22 // 1600)\nc = (1,) * (M * 22 // 1600)\nprint(f(*t, *c) == len(t) + len(c))",
            "True\n",
        ),
        (
            "s = 'é' * 1000\nprint(format(s, 's') is s, format(s, '') is s)",
            "True True\n",
        ),
    ] {
        let (p, out) = run_with(Limits::new().with_memory(16 << 20), source);
        assert!(matches!(p, Progress::Complete(_)), "{source}: {p:?}");
        assert_eq!(out, expected, "{source}");
    }
}

#[test]
fn string_builders_share_the_memory_budget_and_release_it_on_failure() {
    for expression in [
        "''.join([chunk] * 16)".into(),
        "('a' * 16).replace('a', chunk)".into(),
        "('a' * 16).translate({97: chunk})".into(),
        format!("f'{}'", "{chunk}".repeat(16)),
    ] {
        let source = format!(
            "chunk = 'é' * 131072\ntry:\n    result = {expression}\nexcept MemoryError:\n    print('bounded')\nelse:\n    print(len(result))\nprint('x'.join(['a', 'b']))"
        );
        for (memory, expected) in [(8 << 20, "bounded\naxb\n"), (16 << 20, "2097152\naxb\n")] {
            let (p, out) = run_with(Limits::new().with_memory(memory), &source);
            assert!(matches!(p, Progress::Complete(_)), "{expression}: {p:?}");
            assert_eq!(out, expected, "{expression}, memory={memory}");
        }
    }
}

#[test]
fn print_writes_what_precedes_a_failing_str() {
    // As CPython: the items and separators before the object whose
    // `__str__` raises are out; the rest and the ending are not.
    let (p, out) = run(
        "class X:\n    def __str__(self):\n        raise ValueError('boom')\ntry:\n    print('a', 1, X(), 'b', sep='-', end='!')\nexcept ValueError:\n    print('|caught')\ntry:\n    print(X(), 'b')\nexcept ValueError:\n    print('caught')",
    );
    assert_eq!(p, Progress::Complete(None));
    assert_eq!(out, "a-1-|caught\ncaught\n");
}

#[test]
fn print_writes_what_precedes_a_failing_int_conversion() {
    // CPython has written `a ` before `str(10 ** 5000)` raises.
    let (p, out) = run("try:\n    print('a', 10 ** 5000)\nexcept ValueError:\n    print('EXC')");
    assert_eq!(p, Progress::Complete(None));
    assert_eq!(out, "a EXC\n");
}

#[test]
fn repr_escapes_what_isprintable_rejects() {
    // Unassigned (U+0378, U+1AEC), variation selector supplement (Mn,
    // printable), plane-15 private use, and a plane-2 unassigned gap.
    let (p, _) = run(
        "repr(chr(0x378) + chr(0x1aec) + chr(0xe0100) + chr(0xf0000) + chr(0x2a6e0) + chr(0x2a6df))",
    );
    let Progress::Complete(Some(c)) = p else {
        panic!("{p:?}")
    };
    assert_eq!(
        c.str,
        "'\\u0378\\u1aec\u{e0100}\\U000f0000\\U0002a6e0\u{2a6df}'"
    );
}

#[test]
fn surrogates_are_refused_not_replaced() {
    // A `str` is UTF-8: CPython's lone surrogates are errors, never U+FFFD
    // or '?' (docs/user-guide.md, "Surrogates").
    let (p, _) = run(
        "r = []\nfor f in (lambda: chr(0xd800), lambda: '%c' % 0xdbff, lambda: format(0xdfff, 'c'), lambda: chr(0x110000)):\n    try:\n        f()\n    except ValueError as e:\n        r.append(str(e))\nr",
    );
    let Progress::Complete(Some(c)) = p else {
        panic!("{p:?}")
    };
    let hold = "which micro-monty strings cannot hold: they are UTF-8";
    assert_eq!(
        c.str,
        format!(
            "['chr() arg is a surrogate (0xd800), {hold}', '%c arg is a surrogate (0xdbff), {hold}', \
             '%c arg is a surrogate (0xdfff), {hold}', 'chr() arg not in range(0x110000)']"
        )
    );
    // `json.loads` decodes a pair of escapes to its one char, as CPython
    // does, and refuses a lone one, also past its first window.
    let (p, _) = run(
        "import json\nr = [json.loads('\"\\\\ud83d\\\\ude00\"')]\nfor t in ('\"\\\\ud800\"', '[\"\\\\udc00\"]', '\"' + 'a' * 300_000 + '\\\\ud83d\"'):\n    try:\n        json.loads(t)\n    except ValueError as e:\n        r.append((type(e).__name__, e.pos))\nr",
    );
    let Progress::Complete(Some(c)) = p else {
        panic!("{p:?}")
    };
    assert_eq!(
        c.str,
        "['\u{1f600}', ('JSONDecodeError', 1), ('JSONDecodeError', 2), ('JSONDecodeError', 300001)]"
    );
}

#[test]
fn int_true_division_rounds_subnormal_quotients_once() {
    let (p, _) = run("(repr(6 / (int(1e300) << 30)), repr((2 ** 53 + 1) / 2 ** 1128))");
    let Progress::Complete(Some(c)) = p else {
        panic!("{p:?}")
    };
    assert_eq!(c.str, "('5.587935447692873e-309', '5e-324')");
}

#[test]
fn functional_enum_with_only_a_type_is_empty() {
    let (p, out) = run(
        "from enum import Enum\nE = Enum('E', type=int)\nprint(E, len(E))\ntry:\n    Enum('F')\nexcept TypeError:\n    print('TypeError')",
    );
    assert_eq!(p, Progress::Complete(None));
    assert_eq!(out, "<enum 'E'> 0\nTypeError\n");
}

#[test]
fn printing_output_is_admitted_and_released_across_prelude_handoffs() {
    for custom in [false, true] {
        let item = if custom { "Text()" } else { "chunk" };
        let source = format!(
            "chunk = 'é' * 131072\ncalls = 0\nclass Text:\n    def __str__(self):\n        global calls\n        calls += 1\n        return chunk\nfor _ in range(2):\n    try:\n        print(*([chunk] * 8 + [{item}] + [chunk] * 23), sep='', end='!')\n    except MemoryError:\n        print('bounded')\n    else:\n        print('built')\nassert calls == {}\nprint('ok')\npass",
            if custom { 2 } else { 0 }
        );
        for memory in [8 << 20, 16 << 20] {
            let (p, out) = run_with(Limits::new().with_memory(memory), &source);
            assert_eq!(p, Progress::Complete(None), "{custom}, {memory}");
            let expected = if memory == 8 << 20 {
                "bounded\nbounded\nok\n".into()
            } else {
                // Eight MiB of UTF-8 text plus the ending fits; doubling the
                // buffer capacity would not. No partial output escapes a failure.
                let payload = "é".repeat(4_194_304);
                format!("{payload}!built\n{payload}!built\nok\n")
            };
            assert_eq!(out.len(), expected.len(), "{custom}, {memory}");
            assert!(out == expected, "wrong output: {custom}, {memory}");
        }
    }
}

#[test]
fn iterator_buffers_stay_budgeted_until_their_results_are_allocated() {
    for (expression, check, success) in [
        // A str iterator's items are gathered natively into a buffer (a
        // range's go into a list sized up front, and a list or tuple
        // iterator's are copied as a slice, with no buffer).
        ("list(iter('x' * 400000))", "len(result)", "400000"),
        (
            "''.join(iter(['é', '€', 'x'] * 100000))",
            "result[-3:]",
            "é€x",
        ),
    ] {
        let source = format!(
            "try:\n    result = {expression}\nexcept MemoryError:\n    print('bounded')\nelse:\n    print({check})\nprint(list(iter(range(3))))"
        );
        // At 8 MiB the list fits once a collection has run: its twin's call
        // (`_invoke`) is retried as a builtin's.
        for memory in [7 << 20, 16 << 20] {
            let (p, out) = run_with(Limits::new().with_memory(memory), &source);
            assert!(matches!(p, Progress::Complete(_)), "{expression}: {p:?}");
            let expected = if memory == 7 << 20 {
                "bounded"
            } else {
                success
            };
            assert_eq!(
                out,
                format!("{expected}\n[0, 1, 2]\n"),
                "{expression}, {memory}"
            );
        }
    }
}

#[test]
fn native_sort_workspace_shares_the_memory_budget() {
    for reverse in ["False", "True"] {
        for memory in [6208 << 10, 16 << 20] {
            let engine =
                Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(memory)));
            let mut session = Session::new(&engine).expect("session");
            let setup = engine
                .compile("data = [2, 0, 1] * 100000", "setup.py")
                .expect("compiles");
            assert_eq!(session.start(&setup), Progress::Complete(None));
            let code = engine
                .compile(
                    &format!(
                        "try:\n    data.sort(reverse={reverse})\nexcept MemoryError:\n    assert data[:3] == [2, 0, 1] and data[-3:] == [2, 0, 1]\n    bounded = True\nelse:\n    assert data[0] == (2 if {reverse} else 0)\n    assert data[99999] == data[0]\n    assert data[100000] == 1 and data[199999] == 1\n    assert data[200000] == (0 if {reverse} else 2)\n    assert data[-1] == data[200000]\n    bounded = False\nbounded"
                    ),
                    "sort.py",
                )
                .expect("compiles");
            let Progress::Complete(Some(c)) = session.start(&code) else {
                panic!("sort did not complete")
            };
            assert_eq!(
                c.repr,
                if memory == 6208 << 10 {
                    "True"
                } else {
                    "False"
                }
            );
            let recovery = engine
                .compile(
                    "data = []\nsmall = [3, -1, 2]\nsmall.sort()\nassert small == [-1, 2, 3]",
                    "recovery.py",
                )
                .expect("compiles");
            assert_eq!(session.start(&recovery), Progress::Complete(None));
            let image = session.snapshot().expect("snapshot");
            drop(session);
            let mut session = engine.restore(&image).expect("restore");
            assert_eq!(session.start(&recovery), Progress::Complete(None));
        }
    }
}

#[test]
fn json_output_is_admitted_before_building_and_arena_copying() {
    for (expression, length) in [
        ("json.dumps(data)", 4_194_306),
        ("json.dumps([data])", 4_194_308),
        ("json.dumps({'x': data})", 4_194_313),
        ("json.dumps(0j, default=lambda _: data)", 4_194_306),
    ] {
        let source = format!(
            "import json\ndata = '\"' * 2097152\ntry:\n    text = {expression}\nexcept MemoryError:\n    print('bounded')\nelse:\n    assert len(text) == {length}\n    print('built')\nprint(json.dumps([1, True, None]))"
        );
        // 64 KiB under what `dumps`' one growing block needs (7,446 KiB
        // [M]).
        for (memory, expected) in [
            (7382 << 10, "bounded\n[1, true, null]\n"),
            (20 << 20, "built\n[1, true, null]\n"),
        ] {
            let (p, out) = run_with(Limits::new().with_memory(memory), &source);
            assert!(matches!(p, Progress::Complete(_)), "{expression}: {p:?}");
            assert_eq!(out, expected, "{expression}, {memory}");
        }
    }
    // ASCII needs no sixfold reservation; astral characters need two UTF-16
    // escapes each when ensure_ascii is true, but only their UTF-8 bytes
    // otherwise (5,783 and 3,223 KiB [M]).
    for (source, memory, expected) in [
        (
            "import json\ntext = json.dumps('a' * 2097152)\nprint(len(text))",
            7232,
            "2097154\n",
        ),
        (
            "import json\ndata = '🙂' * 262144\ntry:\n    text = json.dumps(data)\nexcept MemoryError:\n    print('bounded')\nelse:\n    print('unbounded')\nprint(len(json.dumps(data, ensure_ascii=False)))",
            5719,
            "bounded\n262146\n",
        ),
    ] {
        let (p, out) = run_with(Limits::new().with_memory(memory << 10), source);
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
        assert_eq!(out, expected);
    }
}

/// `json.dumps`' indent and separators are copied for the encoding:
/// past a few hundred bytes the copies are admitted first, so options as
/// long as the memory allows raise `MemoryError` even where a separator is
/// never written, and short ones encode as before.
#[test]
fn json_options_are_admitted_before_they_are_copied() {
    let src = "\
import json
s = ' ' * (9 << 20)
for kw in [dict(separators=(s, ':')), dict(separators=(',', s)), dict(indent=s)]:
    try:
        json.dumps({}, **kw)
    except MemoryError:
        print('refused')
s = None
print(json.dumps({'a': [1, 2]}, indent=' ' * 300, separators=(',', ': ')).count(' '))
";
    let (p, out) = run_with(Limits::new().with_memory(16 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "refused\nrefused\nrefused\n1801\n");
}

#[test]
fn sorted_json_entries_share_the_memory_budget() {
    // Sorted encoding refuses cleanly near the limit and recovers. Sorted
    // and plain dumps of this dict both fit from 4,224 KiB [M] since native
    // buffers grow geometrically up to the limit; the earlier 64 KiB window
    // where only the plain dump fit came from exact growth doubling once
    // more, for the closing brace, after the sorted entries were freed.
    for (memory, expected) in [(4208 << 10, "True"), (8 << 20, "False")] {
        let engine =
            Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(memory)));
        let mut session = Session::new(&engine).expect("session");
        let setup = engine
            .compile(
                "import json\ndata = {i: None for i in range(65535, -1, -1)}",
                "setup.py",
            )
            .expect("compiles");
        assert_eq!(session.start(&setup), Progress::Complete(None));
        let code = engine
            .compile(
                "try:\n    text = json.dumps(data, sort_keys=True)\n    assert len(text) == 971930\n    assert text.startswith('{\"0\": null, \"1\": null, \"2\": null')\n    assert text.endswith('\"65535\": null}')\n    bounded = False\nexcept MemoryError:\n    bounded = True\nassert len(data) == 65536 and next(iter(data)) == 65535\nbounded",
                "encode.py",
            )
            .expect("compiles");
        let Progress::Complete(Some(c)) = session.start(&code) else {
            panic!("JSON encoding did not complete")
        };
        assert_eq!(c.repr, expected);
        let recovery = engine
            .compile(
                "text = None\ndata = None\nassert json.dumps({2: 7, -1: 3}, sort_keys=True) == '{\"-1\": 3, \"2\": 7}'",
                "recovery.py",
            )
            .expect("compiles");
        assert_eq!(session.start(&recovery), Progress::Complete(None));
        // Rebuilding the data needs nearly the whole limit (setup fails
        // below 4,048 KiB [M]): a charge the refusal leaked would fail it.
        assert_eq!(session.start(&setup), Progress::Complete(None));
        assert_eq!(session.start(&recovery), Progress::Complete(None));
        let image = session.snapshot().expect("snapshot");
        drop(session);
        let mut session = engine.restore(&image).expect("restore");
        assert_eq!(session.start(&setup), Progress::Complete(None));
        assert_eq!(session.start(&recovery), Progress::Complete(None));
    }
}

#[test]
fn json_decoder_buffers_share_the_memory_budget() {
    // The tight limits are 64 KiB under what each needs [M]. Whitespace is
    // read in place, without a buffer.
    for (tight, data, check) in [
        (
            7360 << 10,
            format!("[{}null]", "null,".repeat(262_143)),
            "assert len(result) == 262144 and result[0] is None and result[-1] is None",
        ),
        (
            7424 << 10,
            format!("{{{}\"k\":null}}", "\"k\":null,".repeat(131_071)),
            "assert result == {'k': None}",
        ),
        (
            3200 << 10,
            format!("\"{}\"", "\\n".repeat(1 << 20)),
            "assert len(result) == 1048576 and result[0] == '\\n' and result[-1] == '\\n'",
        ),
        (
            3200 << 10,
            format!("{{\"{}\":7}}", "\\n".repeat(1 << 20)),
            "assert len(result) == 1 and len(next(iter(result))) == 1048576 and next(iter(result.values())) == 7",
        ),
    ] {
        for (memory, expected) in [(tight, "True"), (16 << 20, "False")] {
            let engine =
                Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(memory)));
            let mut session = Session::new(&engine).expect("session");
            session
                .define(&HostModule::untyped("", &["source"]))
                .expect("defined");
            let setup = engine
                .compile("import json\ndata = source()", "setup.py")
                .expect("compiles");
            assert!(matches!(session.start(&setup), Progress::HostCall { .. }));
            assert_eq!(
                session
                    .resume(Resume::Value(micro_monty::HostValue::Str(data.clone())))
                    .expect("host reply"),
                Progress::Complete(None)
            );
            let code = engine
                .compile(
                    &format!("try:\n    result = json.loads(data)\n    bounded = False\nexcept MemoryError:\n    bounded = True\nif not bounded:\n    {check}\nassert json.loads('[1, true, null]') == [1, True, None]\nbounded"),
                    "decode.py",
                )
                .expect("compiles");
            let Progress::Complete(Some(c)) = session.start(&code) else {
                panic!("JSON decoding did not complete")
            };
            assert_eq!(c.repr, expected, "{check}, {memory}");
        }
    }
}

#[test]
fn json_traversal_stacks_share_the_memory_budget() {
    for (tight, setup, operation, check) in [
        // Decoding keeps one value stack for all open containers, so the
        // nested inputs fit in about 4.5 MiB [M]; the tight limits are 64 KiB
        // under what each needs.
        (
            4544 << 10,
            "data = '[' * 50000 + '0' + ']' * 50000",
            "json.loads(data)",
            "for _ in range(50000):\n        assert len(result) == 1\n        result = result[0]\n    assert result == 0",
        ),
        (
            4288 << 10,
            "data = '{\"k\":' * 50000 + '0' + '}' * 50000",
            "json.loads(data)",
            "for _ in range(50000):\n        assert len(result) == 1\n        result = result['k']\n    assert result == 0",
        ),
        (
            4928 << 10,
            "data = 0\nfor _ in range(50000):\n    data = [data]",
            "json.dumps(data, check_circular=False)",
            "assert result == '[' * 50000 + '0' + ']' * 50000",
        ),
        (
            6336 << 10,
            "data = 0\nfor _ in range(50000):\n    data = {'k': data}",
            "json.dumps(data)",
            "assert result == '{\"k\": ' * 50000 + '0' + '}' * 50000",
        ),
        (
            6336 << 10,
            "data = 0\nfor _ in range(50000):\n    data = [data]\nassert json.dumps(data, check_circular=False) == '[' * 50000 + '0' + ']' * 50000",
            "json.dumps(data)",
            "assert result == '[' * 50000 + '0' + ']' * 50000",
        ),
    ] {
        for (memory, expected) in [(tight, "True"), (16 << 20, "False")] {
            let engine =
                Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(memory)));
            let mut session = Session::new(&engine).expect("session");
            let setup = engine
                .compile(&format!("import json\n{setup}"), "setup.py")
                .expect("compiles");
            assert_eq!(session.start(&setup), Progress::Complete(None));
            let code = engine
                .compile(
                    &format!("try:\n    result = {operation}\n    bounded = False\nexcept MemoryError:\n    bounded = True\nif not bounded:\n    {check}\nassert json.loads('[7]') == [7]\nassert json.dumps({{'a': [3]}}) == '{{\"a\": [3]}}'\nbounded"),
                    "json.py",
                )
                .expect("compiles");
            let p = session.start(&code);
            let Progress::Complete(Some(c)) = p else {
                panic!("JSON traversal did not complete: {p:?}")
            };
            assert_eq!(c.repr, expected, "{operation}, {memory}");
            let image = session.snapshot().expect("snapshot");
            drop(session);
            let mut session = engine.restore(&image).expect("restore");
            let recovery = engine
                .compile(
                    "data = None\nresult = None\nassert json.loads('{\"x\": [2]}') == {'x': [2]}\nassert json.dumps([8, 4]) == '[8, 4]'",
                    "recovery.py",
                )
                .expect("compiles");
            assert_eq!(session.start(&recovery), Progress::Complete(None));
        }
    }
}

#[test]
fn rendered_text_stays_budgeted_through_conversion() {
    for (operation, length) in [
        ("repr([data] * 4)", 786_448),
        ("ascii(data * 2)", 1_048_578),
        ("str(OSError(7, data, data, None, data))", 524_308),
    ] {
        for (memory, expected) in [
            (2112 << 10, "bounded".into()),
            (8 << 20, length.to_string()),
        ] {
            let source = format!(
                "data = '€\\n' * 65536\ntry:\n    text = {operation}\nexcept MemoryError:\n    print('bounded')\nelse:\n    print(len(text))\nassert repr([7, 3]) == '[7, 3]'"
            );
            let (progress, output) = run_with(Limits::new().with_memory(memory), &source);
            assert_eq!(progress, Progress::Complete(None), "{operation}, {memory}");
            assert_eq!(output, format!("{expected}\n"), "{operation}, {memory}");
        }
    }
}

#[test]
fn repr_traversal_shares_the_memory_budget() {
    for (tight, wrap, check) in [
        (6016 << 10, "[data]", "'[' * 30000 + '7' + ']' * 30000"),
        (4 << 20, "(data,)", "'(' * 30000 + '7' + ',)' * 30000"),
        (
            4 << 20,
            "{'k': data}",
            "\"{'k': \" * 30000 + '7' + '}' * 30000",
        ),
    ] {
        for (memory, expected) in [(tight, "True"), (8 << 20, "False")] {
            let engine =
                Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(memory)));
            let mut session = Session::new(&engine).expect("session");
            let setup = engine
                .compile(
                    &format!("data = 7\nfor _ in range(30000):\n    data = {wrap}"),
                    "setup.py",
                )
                .expect("compiles");
            assert_eq!(session.start(&setup), Progress::Complete(None));
            let code = engine
                .compile(
                    &format!("try:\n    text = repr(data)\n    bounded = False\nexcept MemoryError:\n    bounded = True\nif not bounded:\n    assert text == {check}\nassert repr([7, 3]) == '[7, 3]'\nbounded"),
                    "repr.py",
                )
                .expect("compiles");
            // Linear in the nesting: about 2M units for 30,000 dicts. Past
            // the native walk's slice the prelude went on level by level,
            // trying a whole slice again at each and building each level's
            // text, 555M units and 30 s in release (9589c84) [M].
            session.set_fuel(Some(20_000_000));
            let p = session.start(&code);
            let Progress::Complete(Some(c)) = p else {
                panic!("repr traversal did not complete within 20M fuel: {p:?}")
            };
            assert_eq!(c.repr, expected, "{wrap}, {memory}");
            let image = session.snapshot().expect("snapshot");
            drop(session);
            let mut session = engine.restore(&image).expect("restore");
            let recovery = engine
                .compile(
                    "data = None\ntext = None\nassert repr({'a': [8, 4]}) == \"{'a': [8, 4]}\"",
                    "recovery.py",
                )
                .expect("compiles");
            assert_eq!(session.start(&recovery), Progress::Complete(None));
        }
    }
}

#[test]
fn percent_buffers_share_the_memory_budget() {
    for (format, length) in [
        (format!("%{}s", "0".repeat(4 << 20)), 1),
        (String::from("%4194304s"), 4 << 20),
    ] {
        for bytes in [false, true] {
            for (memory, expected) in [(8 << 20, "True"), (12 << 20, "False")] {
                let engine =
                    Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(memory)));
                let mut session = Session::new(&engine).expect("session");
                session
                    .define(&HostModule::untyped("", &["source"]))
                    .expect("defined");
                let setup = engine
                    .compile("data = source()", "setup.py")
                    .expect("compiles");
                assert!(matches!(session.start(&setup), Progress::HostCall { .. }));
                let data = if bytes {
                    micro_monty::HostValue::Bytes(format.as_bytes().to_vec())
                } else {
                    micro_monty::HostValue::Str(format.clone())
                };
                assert_eq!(
                    session.resume(Resume::Value(data)).expect("host reply"),
                    Progress::Complete(None)
                );
                let prefix = if bytes { "b" } else { "" };
                let code = engine
                    .compile(
                        &format!(
                            "try:\n    text = data % {prefix}'x'\n    bounded = False\nexcept MemoryError:\n    bounded = True\nif not bounded:\n    assert len(text) == {length}\n    assert text.endswith({prefix}'x')\n    assert text.count({prefix}' ') == {length} - 1\nassert {prefix}'%03d:%s' % (7, {prefix}'ok') == {prefix}'007:ok'\nbounded"
                        ),
                        "percent.py",
                    )
                    .expect("compiles");
                let p = session.start(&code);
                let Progress::Complete(Some(c)) = p else {
                    panic!("percent formatting did not complete: {p:?}")
                };
                // A long result is built in its arena block, piece by
                // piece, with no native buffer: it fits.
                let expected = if length > 1 { "False" } else { expected };
                assert_eq!(
                    c.repr, expected,
                    "length={length}, bytes={bytes}, memory={memory}"
                );
                let image = session.snapshot().expect("snapshot");
                drop(session);
                let mut session = engine.restore(&image).expect("restore");
                let recovery = engine
                    .compile(
                        "data = None\ntext = None\nassert '%-5s:%04d' % ('ok', -7) == 'ok   :-007'\nassert b'%5s:%04d' % (b'ok', -7) == b'   ok:-007'",
                        "recovery.py",
                    )
                    .expect("compiles");
                assert_eq!(session.start(&recovery), Progress::Complete(None));
            }
        }
    }
}

#[test]
fn nonfinite_percent_precision_fits_a_small_fuel_budget() {
    let engine = Engine::new(EngineConfig::default());
    let code = engine
        .compile(
            include_str!("../../../conformance/own/942_nonfinite_percent_precision.py"),
            "percent.py",
        )
        .expect("compiles");
    let mut session = Session::new(&engine).expect("session");
    session.set_fuel(Some(1_000));
    session.set_fuel_total(Some(1_000));
    assert_eq!(session.start(&code), Progress::Complete(None));
    assert!(session.fuel_total().expect("a total") > 0);
}

#[test]
fn byte_builders_keep_their_capacity_charged_during_arena_allocation() {
    // Byte results are built in their final arena block (bytes.rs), so the
    // peak is the result itself: 4 MiB cannot hold it on top of the session.
    for expression in [
        "bytes(4194304)",
        "chunk * 16",
        "b''.join([chunk] * 16)",
        "(b'a' * 16).replace(b'a', chunk)",
        "b'x'.ljust(4194304)",
        "b'x'.rjust(4194304)",
        "b'x'.center(4194304)",
        "b'-1'.zfill(4194304)",
        "(b'\\t' * 16).expandtabs(262144)",
    ] {
        let source = format!(
            "chunk = b'\\xff' * 262144\ntry:\n    result = {expression}\nexcept MemoryError:\n    print('bounded')\nelse:\n    print(len(result))\nprint(b'x'.join([b'a', b'b']))"
        );
        for (memory, expected) in [
            (4 << 20, "bounded\nb'axb'\n"),
            (16 << 20, "4194304\nb'axb'\n"),
        ] {
            let (p, out) = run_with(Limits::new().with_memory(memory), &source);
            assert!(matches!(p, Progress::Complete(_)), "{expression}: {p:?}");
            assert_eq!(out, expected, "{expression}, memory={memory}");
        }
    }
}

#[test]
fn replace_budgets_actual_matches_and_utf8_bytes() {
    let (p, _) = run_with(
        Limits::new().with_memory(8 << 20),
        "s = 'é' * 16384\nreplacement = '€' * 4096\nassert s.replace('absent', replacement) == s\nassert s.replace('', replacement, 0) == s\nassert s.replace('', replacement, 1) == replacement + s\nassert s.replace('é', '€', -1) == '€' * 16384\nassert 'aaaa'.replace('aa', '€', 1) == '€aa'",
    );
    assert_eq!(p, Progress::Complete(None));
}

#[test]
fn byte_case_transforms_share_the_builder_budget() {
    for (method, prefix) in [
        ("upper", "AB CX!"),
        ("lower", "ab cx!"),
        ("swapcase", "Ab Cx!"),
        ("capitalize", "Ab cx!"),
        ("title", "Ab Cx!"),
    ] {
        let source = format!(
            "chunk = b'aB cX!' * 393216\ntry:\n    result = chunk.{method}()\nexcept MemoryError:\n    print('bounded')\nelse:\n    assert result[:6] == b'{prefix}'\n    print(len(result))\nassert b'aBc'.upper() == b'ABC'"
        );
        // Built in place: source and result (4.5 MiB) exceed 4 MiB; a
        // second, `Vec`-sized copy would not fit at 6208 KiB either.
        for (memory, expected) in [
            (4 << 20, "bounded\n"),
            (6208 << 10, "2359296\n"),
            (16 << 20, "2359296\n"),
        ] {
            let (p, out) = run_with(Limits::new().with_memory(memory), &source);
            assert!(matches!(p, Progress::Complete(_)), "{method}: {p:?}");
            assert_eq!(out, expected, "{method}, memory={memory}");
        }
    }
}

#[test]
fn unchanged_byte_results_succeed_at_memory_pressure() {
    let (p, _) = run_with(
        Limits::new().with_memory(8 << 20),
        "chunk = b'x' * 2097152\nkeep = []\ntry:\n    while True:\n        keep.append(bytes(262144))\nexcept MemoryError:\n    pass\nassert chunk.ljust(0) == chunk\nassert chunk.rjust(-1) == chunk\nassert chunk.center(2097152) == chunk\nassert chunk.zfill(2097151) == chunk\nassert chunk[:] == chunk\nassert chunk.strip() == chunk\nassert chunk.lstrip(b'z') == chunk\nassert chunk.rstrip(b'') == chunk\nassert chunk.removeprefix(b'z') == chunk\nassert chunk.removesuffix(b'') == chunk\nassert chunk.partition(b'z')[0] == chunk\nassert chunk.rpartition(b'z')[2] == chunk\nassert chunk.split(b'z') == [chunk]\nassert chunk.rsplit(None, 0) == [chunk]\nassert chunk.splitlines() == [chunk]",
    );
    assert_eq!(p, Progress::Complete(None));
}

#[test]
fn byte_parts_share_the_budget() {
    for expression in [
        "chunk[1:]",
        "chunk[::-1]",
        "chunk.rstrip(b'y')",
        "chunk.removeprefix(b'x')",
        "chunk.removesuffix(b'y')",
        "chunk.partition(b'x')[2]",
        "chunk.rpartition(b'y')[0]",
        "chunk.split(b'x', 1)[1]",
        "chunk.rsplit(b'y', 1)[0]",
    ] {
        let source = format!(
            "chunk = b'xy' * 1179648\ntry:\n    result = {expression}\nexcept MemoryError:\n    print('bounded')\nelse:\n    print(len(result))\nassert b'abc'.split(b'b') == [b'a', b'c']"
        );
        let length = if expression == "chunk[::-1]" {
            "2359296"
        } else {
            "2359295"
        };
        // Built in place: source and result (4.5 MiB) exceed 4 MiB.
        for (memory, expected) in [(4 << 20, "bounded"), (16 << 20, length)] {
            let (p, out) = run_with(Limits::new().with_memory(memory), &source);
            assert_eq!(p, Progress::Complete(None), "{expression}: {p:?}");
            assert_eq!(
                out,
                format!("{expected}\n"),
                "{expression}, memory={memory}"
            );
        }
    }
    for method in ["split", "rsplit", "splitlines"] {
        let source = format!(
            "chunk = b'x\\n' * 131072\ntry:\n    result = chunk.{method}()\nexcept MemoryError:\n    print('bounded')\nelse:\n    print(len(result))\nassert b'a b'.split() == [b'a', b'b']"
        );
        // A split job counts the parts first and sizes the list once, so
        // only the parts and the list itself (8.5 MiB) count.
        for (memory, expected) in [(8 << 20, "bounded"), (16 << 20, "131072")] {
            let (p, out) = run_with(Limits::new().with_memory(memory), &source);
            assert_eq!(p, Progress::Complete(None), "{method}: {p:?}");
            assert_eq!(out, format!("{expected}\n"), "{method}, memory={memory}");
        }
    }
}

#[test]
fn byte_conversion_outputs_share_the_budget() {
    // `tight` (MiB) fits the source but not the result on top of it: the
    // conversions are byte jobs that write into the result's final block.
    for (setup, expression, length, tight, roomy) in [
        ("chunk = b'xy' * 786432", "chunk.hex()", "3145728", 4, 16),
        (
            "chunk = b'xy' * 786432",
            "chunk.hex(':', -3)",
            "3670015",
            4,
            16,
        ),
        (
            "text = 'ab' * 1048576",
            "bytes.fromhex(text)",
            "1048576",
            3,
            8,
        ),
        ("items = [1] * 1048576", "bytes(items)", "1048576", 9, 12),
        ("s = 'xy' * 1179648", "s.encode()", "2359296", 4, 16),
        ("s = 'xy' * 1179648", "s.encode('ascii')", "2359296", 4, 16),
        (
            "s = 'xy' * 1179648",
            "bytes(s, 'latin-1')",
            "2359296",
            4,
            16,
        ),
        (
            "s = 'λ' * 524288",
            "s.encode('ascii', 'backslashreplace')",
            "3145728",
            4,
            16,
        ),
        (
            "s = '𐀀' * 393216",
            "s.encode('ascii', 'xmlcharrefreplace')",
            "3145728",
            4,
            16,
        ),
        ("s = b'xy' * 1179648", "s.decode()", "2359296", 4, 16),
        ("s = b'xy' * 1179648", "str(s, 'ascii')", "2359296", 4, 16),
        (
            "s = b'\\xff' * 1572864",
            "s.decode('latin-1')",
            "1572864",
            4,
            16,
        ),
        (
            "s = b'\\xffx' * 786432",
            "s.decode('utf-8', 'replace')",
            "1572864",
            4,
            16,
        ),
    ] {
        let source = format!(
            "{setup}\ntry:\n    result = {expression}\nexcept MemoryError:\n    print('bounded')\nelse:\n    print(len(result))\nassert b'\\xffa'.hex() == 'ff61'"
        );
        for (memory, expected) in [(tight << 20, "bounded"), (roomy << 20, length)] {
            let (p, out) = run_with(Limits::new().with_memory(memory), &source);
            assert_eq!(p, Progress::Complete(None));
            assert_eq!(
                out,
                format!("{expected}\n"),
                "{expression}, memory={memory}"
            );
        }
    }
    let (p, out) = run_with(
        Limits::new().with_memory(8 << 20),
        "text = ('ab' + ' ' * 30) * 131072\nprint(len(bytes.fromhex(text)))",
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "131072\n");
    for source in [
        "chunk = 'λ' * 1048576\nprint(len(chunk.encode('ascii', 'ignore')))",
        "chunk = b'\\xff' * 2097152\nprint(len(chunk.decode('ascii', 'ignore')))",
    ] {
        let (p, out) = run_with(Limits::new().with_memory(8 << 20), source);
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
        assert_eq!(out, "0\n");
    }
}

#[test]
fn codec_names_are_borrowed_and_lookup_errors_are_bounded() {
    for expression in [
        "'x'.encode(name)",
        "bytes('x', name)",
        "b'x'.decode(name)",
        "str(b'x', name)",
        "'λ'.encode('ascii', name)",
        "b'\\xff'.decode('ascii', name)",
    ] {
        let source = format!(
            "name = 'z' * 3145728\ntry:\n    {expression}\nexcept MemoryError:\n    print('bounded')\nexcept LookupError:\n    print('lookup')\nassert 'x'.encode('ascii', name) == b'x'\nassert b'x'.decode('ascii', name) == 'x'"
        );
        for (memory, expected) in [(8256 << 10, "bounded\n"), (16 << 20, "lookup\n")] {
            let (p, out) = run_with(Limits::new().with_memory(memory), &source);
            assert_eq!(p, Progress::Complete(None), "{expression}");
            assert_eq!(out, expected, "{expression}, memory={memory}");
        }
    }
}

#[test]
fn execution_stacks_share_the_memory_budget() {
    let mut locals = String::new();
    for i in 0..200 {
        writeln!(locals, "    a{i} = {i}").expect("string");
    }
    let source = format!(
        "def f(n):\n{locals}    if n == 700:\n        return n\n    return f(n + 1)\ntry:\n    print(f(0))\nexcept MemoryError:\n    print('bounded')\n"
    );
    for (memory, expected) in [(1088 << 10, "bounded\n"), (8 << 20, "700\n")] {
        let (p, out) = run_with(Limits::new().with_memory(memory), &source);
        assert_eq!(out, expected);
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    }
}

#[test]
fn scheduler_tables_share_the_memory_budget() {
    let source = "import asyncio\ntry:\n    result = await asyncio.gather(*[asyncio.sleep(1, i) for i in range(4500)])\n    print(len(result), result[-1])\nexcept MemoryError:\n    print('bounded')\n";
    // 4,500 pending tasks fit in about 2.8 MiB (4 MiB before natives
    // charged their results: collections now come sooner).
    for (memory, expected) in [(2 << 20, "bounded\n"), (8 << 20, "4500 4499\n")] {
        let (p, out) = run_with(Limits::new().with_memory(memory), source);
        assert_eq!(out, expected);
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    }
}

#[test]
fn instance_shapes_share_the_memory_budget() {
    let source = "class Row: pass\nkeep = []\ntry:\n    for i in range(3000):\n        row = Row()\n        for j in range(5):\n            setattr(row, 'a' + str(j) + '_' + str((i >> (j * 3)) & 7), j)\n        keep.append(row)\n    print(len(keep), keep[-1].a4_0)\nexcept MemoryError:\n    print('bounded')\n";
    for (memory, expected) in [(2176 << 10, "bounded\n"), (8 << 20, "3000 4\n")] {
        let (p, out) = run_with(Limits::new().with_memory(memory), source);
        assert_eq!(out, expected);
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    }
}

#[test]
fn failed_set_growth_leaves_the_set_usable() {
    let (p, out) = run_with(
        Limits::new().with_memory(8 << 20),
        "\
s = {-1, -2}
keep = []
try:
    while True:
        keep.append([0] * 1024)
except MemoryError:
    pass
failed = 0
for i in range(2048):
    before = len(s)
    try:
        s.add(i)
    except MemoryError:
        failed += 1
        assert len(s) == before
        assert i not in s
assert failed > 0
assert -1 in s and -2 in s
s.remove(-1)
assert -1 not in s
s.add(-1)
assert -1 in s
print('usable after failed growth')
",
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "usable after failed growth\n");
}

#[test]
fn fuel_parks_and_resumes() {
    let limits = Limits::new().with_fuel(Some(10_000));
    let engine = Engine::new(EngineConfig::new().with_limits(limits));
    let code = engine
        .compile("t = 0\nfor i in range(100000):\n    t += i\nt", "fuel.py")
        .expect("compiles");
    let mut session = Session::new(&engine).expect("session");
    let mut progress = session.start(&code);
    let mut parks = 0;
    while let Progress::Parked { reason } = progress {
        assert_eq!(reason, ParkReason::Fuel);
        parks += 1;
        session.set_fuel(Some(10_000));
        progress = session.resume(Resume::Continue).expect("resumes");
    }
    assert!(parks > 1, "parked {parks} times");
    let Progress::Complete(Some(c)) = progress else {
        panic!("{progress:?}")
    };
    assert_eq!(c.repr, "4999950000");
}

#[test]
fn native_sort_charges_fuel_and_survives_restore() {
    for operation in ["data.sort()", "data = sorted(data)"] {
        let engine = Engine::new(EngineConfig::default());
        let mut session = Session::new(&engine).expect("session");
        let setup = engine
            .compile("data = list(range(4095, -1, -1))", "setup.py")
            .expect("compiles");
        assert_eq!(session.start(&setup), Progress::Complete(None));
        let code = engine
            .compile(
                &format!("{operation}\n[data[0], data[-1], len(data)]"),
                "sort.py",
            )
            .expect("compiles");
        session.set_fuel(Some(100));
        assert_eq!(
            session.start(&code),
            Progress::Parked {
                reason: ParkReason::Fuel
            },
            "{operation}"
        );
        let snapshot = session.snapshot().expect("snapshot");
        session = engine.restore(&snapshot).expect("restore");
        session.set_fuel(None);
        let progress = session.resume(Resume::Continue).expect("resume");
        let Progress::Complete(Some(c)) = progress else {
            panic!("{progress:?}")
        };
        assert_eq!(c.repr, "[0, 4095, 4096]");
    }
}

#[test]
fn shared_container_text_charges_fuel_and_survives_restore() {
    let engine = Engine::new(EngineConfig::default());
    let mut session = Session::new(&engine).expect("session");
    let setup = engine
        .compile("x = [0]\nfor _ in range(8):\n    x = [x, x, x]", "graph.py")
        .expect("compiles");
    assert_eq!(session.start(&setup), Progress::Complete(None));
    for expression in [
        "repr(x)",
        "str(x)",
        "str(object=x)",
        "x.__repr__()",
        "repr(*(x,))",
    ] {
        let code = engine
            .compile(&format!("s = {expression}\nlen(s)"), "text.py")
            .expect("compiles");
        session.set_fuel(Some(100));
        assert_eq!(
            session.start(&code),
            Progress::Parked {
                reason: ParkReason::Fuel
            },
            "{expression}"
        );
        let snapshot = session.snapshot().expect("snapshot");
        session = engine.restore(&snapshot).expect("restore");
        session.set_fuel(None);
        let progress = session.resume(Resume::Continue).expect("resume");
        let Progress::Complete(Some(c)) = progress else {
            panic!("{progress:?}")
        };
        // Starting at len('[0]') = 3, each level triples the length and
        // adds two brackets and two ', ' separators: 6 * 3**8 - 3.
        assert_eq!(c.repr, "39363");
    }
}

#[test]
fn garbage_is_collected_during_long_runs() {
    let limits = Limits::new().with_memory(16 << 20);
    // Allocates far more than the limit in total, little of it live.
    let (p, out) = run_with(
        limits,
        "def mk(i):\n    return [str(i)] * 10\nkeep = []\nfor i in range(300000):\n    x = mk(i)\n    if i % 1000 == 0:\n        keep.append(x)\nprint(len(keep), keep[-1][0])\n",
    );
    assert_eq!(out, "300 299000\n");
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
}

#[test]
fn match_pattern_errors_are_cpythons_compile_errors() {
    let engine = Engine::new(EngineConfig::default());
    for (case, msg) in [
        (
            "case [x, ('a' | 'b') as y, ([x] | (0, x))]:",
            "multiple assignments to name 'x' in pattern",
        ),
        (
            "case x:\n        pass\n    case 1:",
            "name capture 'x' makes remaining patterns unreachable",
        ),
        (
            "case {1: a, 1.0: b}:",
            "mapping pattern checks duplicate key (1.0)",
        ),
        (
            "case {b'a': 1, b'a': 2}:",
            "mapping pattern checks duplicate key (b'a')",
        ),
        (
            r"case {b'\xa7': 1, b'\xa7': 2}:",
            r"mapping pattern checks duplicate key (b'\xa7')",
        ),
        (
            "case {1e999: 1, 1e999: 2}:",
            "mapping pattern checks duplicate key (inf)",
        ),
        (
            "case [a] | [b]:",
            "alternative patterns bind different names",
        ),
        (
            "case C(x=1, x=2):",
            "attribute name repeated in class pattern: x",
        ),
    ] {
        let src = format!("match v:\n    {case}\n        pass\n");
        let err = engine.compile(&src, "m.py").expect_err(&src);
        assert_eq!(err.type_name, "SyntaxError");
        assert_eq!(err.message, msg);
    }
}

#[test]
fn break_continue_and_return_in_except_star_are_cpythons_syntax_errors() {
    let engine = Engine::new(EngineConfig::default());
    let msg = "'break', 'continue' and 'return' cannot appear in an except* block";
    for (body, line, column) in [
        (
            "for x in y:\n    try:\n        pass\n    except* E:\n        continue\n",
            5,
            8,
        ),
        (
            "while 1:\n    try:\n        pass\n    except* E:\n        if x:\n            break\n",
            6,
            12,
        ),
        // At a literal value, else at the statement (`-1` is folded).
        (
            "def f():\n    try:\n        pass\n    except* E:\n        return  'v'\n",
            5,
            16,
        ),
        (
            "def f():\n    try:\n        pass\n    except* E:\n        return  -1\n",
            5,
            8,
        ),
    ] {
        let err = engine.compile(body, "s.py").expect_err(body);
        assert_eq!(err.type_name, "SyntaxError");
        assert_eq!(err.message, msg);
        assert_eq!((err.line, err.column), (line, column), "{body}");
    }
    // A loop or function inside the block is its own.
    let ok = "def f():\n    try:\n        pass\n    except* E:\n        for i in x:\n            break\n        def g():\n            return 1\n";
    engine.compile(ok, "s.py").expect("compiles");
}

#[test]
fn unsupported_syntax_is_a_compile_error() {
    let engine = Engine::new(EngineConfig::default());
    for (src, what) in [
        ("class A:\n    __slots__ = ()\n", "__slots__"),
        (
            "class A:\n    def __del__(self):\n        pass\n",
            "__del__",
        ),
        (
            "class A:\n    def __getattribute__(self, name):\n        return 1\n",
            "__getattribute__",
        ),
    ] {
        let err = engine.compile(src, "u.py").expect_err(src);
        assert_eq!(err.type_name, "SyntaxError");
        assert!(
            err.message.starts_with("micro-monty does not support"),
            "{}",
            err.message
        );
        assert!(err.message.contains(what), "{}", err.message);
    }
}

#[test]
fn code_past_the_compilers_limits_is_a_compile_error_and_just_under_runs() {
    // Each limit's two sides: one past it raises the SyntaxError naming
    // it, one at it compiles and runs. (The u8/u16 operand checks behind
    // these, such as "f-strings this large", are reached only after one
    // of these limits.)
    let locals = |n: usize| {
        let body = (0..n).fold(String::new(), |mut s, i| {
            let _ = writeln!(s, "    v{i} = {i}");
            s
        });
        format!("def f():\n{body}    return v0\nf()\n")
    };
    // Unpacking holds every value in a register before the first store.
    let unpack = |n: usize| {
        let targets: Vec<String> = (0..n).map(|i| format!("a{i}")).collect();
        format!("{} = range({n})\n", targets.join(", "))
    };
    let big_source = format!("x = '{}'\n", "a".repeat(256 * 1024));
    let engine = Engine::new(EngineConfig::default());
    for (past, at, what) in [
        (
            locals(251),
            locals(250),
            "functions with more than 250 local variables",
        ),
        (
            unpack(256),
            unpack(255),
            "expressions needing more than 255 registers",
        ),
        (
            big_source,
            "x = 1\n".to_owned(),
            "source files larger than 256 KiB",
        ),
    ] {
        let Err(err) = engine.compile(&past, "limit.py") else {
            panic!("{what}: compiled");
        };
        assert_eq!(
            (err.type_name.as_str(), err.message.as_str()),
            (
                "SyntaxError",
                format!("micro-monty does not support {what}").as_str()
            ),
        );
        let (p, _) = run(&at);
        assert!(matches!(p, Progress::Complete(_)), "{what}: {p:?}");
    }
}

#[test]
fn ast_parse_and_tokenize_take_sources_up_to_their_caps() {
    // Each parses in one native step, so its source is capped where the
    // worst step stays under 50 ms (docs/spec.md §5): at the cap it runs,
    // one byte past it raises MemoryError.
    let mut cases = vec![(
        "import tokenize\n_ = tokenize._tokens('a\\n' * 32768{})",
        "tokenize source larger than 64 KiB",
    )];
    if cfg!(feature = "mod-ast") {
        cases.push((
            "import ast\n_ = ast.parse('a\\n' * 16384{})",
            "ast.parse() source larger than 32 KiB",
        ));
    }
    for (src, message) in cases {
        let (p, _) = run(&src.replace("{}", ""));
        assert!(matches!(p, Progress::Complete(_)), "{src}: {p:?}");
        let (p, _) = run(&src.replace("{}", " + ' '"));
        let e = error_of(&p);
        assert_eq!(
            (e.type_name.as_str(), e.message.as_str()),
            ("MemoryError", message)
        );
    }
}

#[test]
fn unicodedata_normalizes_runs_up_to_their_cap() {
    // A run with no normalization slice boundary is normalized in one
    // native step, so it is capped at 65,536 chars after decomposition
    // (docs/user-guide.md): at the cap it runs, one char past it raises
    // MemoryError, in every form and in `is_normalized`.
    if !cfg!(feature = "mod-unicodedata") {
        return;
    }
    for f in ["'NFC'", "'NFD'", "'NFKC'", "'NFKD'"] {
        for call in ["normalize", "is_normalized"] {
            let src = format!(
                "import unicodedata\n_ = unicodedata.{call}({f}, 'ab ' * 5000 + 'x' + '\\u0301' * 65_535{{}} + ' y')"
            );
            let (p, _) = run(&src.replace("{}", ""));
            assert!(matches!(p, Progress::Complete(_)), "{src}: {p:?}");
            let (p, _) = run(&src.replace("{}", " + '\\u0316'"));
            let e = error_of(&p);
            assert_eq!(
                (e.type_name.as_str(), e.message.as_str()),
                (
                    "MemoryError",
                    "unicodedata: more than 65536 characters with no normalization boundary \
                     (micro-monty normalizes such a run at once)"
                ),
                "{src}"
            );
        }
    }
}

#[test]
fn symbol_table_and_compiler_errors_match_cpython() {
    // (source, message, line, 1-based column) as CPython 3.14.7's
    // `compile(source, '<s>', 'exec')` reports them; all SyntaxError.
    let engine = Engine::new(EngineConfig::default());
    for (src, msg, line, col) in [
        ("x = *a", "can't use starred expression here", 1, 5),
        (
            "[x := 1 for x in range(3)]",
            "assignment expression cannot rebind comprehension iteration variable 'x'",
            1,
            2,
        ),
        (
            "((j := 0) for i in [1] for j in [2])",
            "assignment expression cannot rebind comprehension iteration variable 'j'",
            1,
            3,
        ),
        (
            "[((i := 0) for _ in [1]) for i in [1]]",
            "assignment expression cannot rebind comprehension iteration variable 'i'",
            1,
            4,
        ),
        (
            "class C:\n    list((y := 1) for x in [1])",
            "assignment expression within a comprehension cannot be used in a class body",
            2,
            11,
        ),
        (
            "class C:\n    {(y := 1): 1 for x in [1]}",
            "assignment expression within a comprehension cannot be used in a class body",
            2,
            7,
        ),
        (
            "[x for y in [1] for x in (w := [1])]",
            "assignment expression cannot be used in a comprehension iterable expression",
            1,
            27,
        ),
        (
            "[x for x in (lambda: (y := [3]))()]",
            "assignment expression cannot be used in a comprehension iterable expression",
            1,
            23,
        ),
        (
            "def f():\n    from os import *",
            "import * only allowed at module level",
            2,
            20,
        ),
        (
            "[(yield) for x in y]",
            "'yield' inside list comprehension",
            1,
            3,
        ),
        (
            "{(yield) for x in y}",
            "'yield' inside set comprehension",
            1,
            3,
        ),
        (
            "{(yield): 1 for x in y}",
            "'yield' inside dict comprehension",
            1,
            3,
        ),
        (
            "((yield) for x in y)",
            "'yield' inside generator expression",
            1,
            3,
        ),
        ("with (yield): pass", "'yield' outside function", 1, 7),
    ] {
        let Err(err) = engine.compile(src, "<s>") else {
            panic!("{src:?}: compiled");
        };
        assert_eq!(
            (
                err.type_name.as_str(),
                err.message.as_str(),
                err.line,
                err.column + 1
            ),
            ("SyntaxError", msg, line, col),
            "{src:?}"
        );
    }
}

#[test]
fn oversized_ints_render_as_bit_counts_only_when_asked_and_never_hang_the_host() {
    let engine = Engine::new(EngineConfig::default());
    let code = engine
        .compile("big = 1 << 8_000_000\n[big, -big]", "t.py")
        .expect("compiles");
    let mut session = Session::new(&engine).expect("session");
    // CPython's behaviour by default.
    assert_eq!(error_of(&session.start(&code)).type_name, "ValueError");
    session.set_int_bits_text(true);
    let Progress::Complete(Some(c)) = session.start(&code) else {
        panic!("completes")
    };
    assert_eq!(c.repr, "[<int with 8000001 bits>, <int with 8000001 bits>]");
    assert_eq!((c.str, c.value), (c.repr.clone(), None));
    // A host call refuses it with CPython's limit instead of converting
    // 2.4 million digits.
    session
        .define(&HostModule::untyped("", &["f"]))
        .expect("defined");
    let call = engine.compile("f(big)", "t.py").expect("compiles");
    let e = error_of(&session.start(&call)).clone();
    assert_eq!(e.type_name, "ValueError");
    assert!(
        e.message.starts_with("Exceeds the limit (4300 digits)"),
        "{e:?}"
    );
}

#[test]
fn a_forged_dir_scope_reads_only_the_callers_own_registers() {
    // `<scope>` is the hidden keyword a compiled zero-argument `dir()`
    // passes; passed by hand with more names than the frame has registers,
    // it must stop at the caller's frame instead of reading past it.
    let (p, out) = run(
        "def f():\n    a = 1\n    return dir(**{'<scope>': ('a', 'b') * 300})\nprint(f())\n\
         print(dir(**{'<scope>': ('x',) * 300}), dir(**{'<scope>': {'k': 1}}))\n",
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert!(out.starts_with("['a'"), "{out}");
    assert!(out.ends_with("['k']\n"), "{out}");
}

#[test]
fn gc_stress_collects_at_every_safepoint_without_changing_results() {
    let src = "def gen(n):\n    for i in range(n):\n        yield [i, str(i)] * 2\n\
               class A:\n    def __init__(self, x):\n        self.x = {'k': [x]}\n    def __repr__(self):\n        return f'A({self.x})'\n\
               d = {str(i): (i, [i]) for i in range(300)}\n\
               r = [sum(len(x) for x in gen(50)), d['7'], sorted([A(i) for i in range(5)], key=lambda a: -a.x['k'][0])]\nr";
    let engine = Engine::new(EngineConfig::default());
    let code = engine.compile(src, "t.py").expect("compiles");
    let mut reprs = Vec::new();
    for stress in [false, true] {
        let mut session = Session::new(&engine).expect("session");
        session.set_gc_stress(stress);
        let Progress::Complete(Some(c)) = session.start(&code) else {
            panic!("completes")
        };
        reprs.push(c.repr);
    }
    assert_eq!(reprs[0], reprs[1]);
}

#[test]
fn forged_re_programs_and_states_and_hash_states_are_errors() {
    // `re._exec` and the `hashlib` natives take whatever `bytes` a guest
    // passes as a compiled program, a saved run or a hash state. A program
    // whose group count was zeroed panicked at re.rs:560 ("the len is 1
    // but the index is 1"), and a SHAKE-128 state with a full buffer at
    // hashlib.rs:384. Every word of a few programs and saved runs, and
    // every header byte of each hash state, is forged here: each call
    // must run or raise, never panic or overflow (a debug build checks
    // arithmetic too).
    let src = r"
import re, hashlib
seen = {}
def call(f, *args):
    try:
        f(*args)
        k = 'ran'
    except (SystemError, TypeError, OverflowError, MemoryError) as e:
        k = type(e).__name__
    seen[k] = seen.get(k, 0) + 1
def forge(b, i, v):
    b = bytearray(b)
    b[4 * i:4 * i + 4] = v.to_bytes(4, 'little')
    return bytes(b)
words = (0, 1, 3, 8, 255, 2 ** 31, 2 ** 32 - 1)
for pat, s in [('ab?|c', 'xab c'), ('(a)(b)?|[^\\W\\d]{2,}?', 'xab \xe9e'), (r'(?P<x>\w+)\s(?P=x)', 'ab ab'),
               ('(?<=a)[b-d]{2,}?|(?>e+)f|(a)?(?(1)x|y)|(?i:k)*+', 'abcd eef y')]:
    p = re.compile(pat)
    n = len(p._code) // 4
    for i in range(n):
        for v in words + (i, i + 1, n):
            for mode in (2, 5, 9, 13):
                call(re._exec, forge(p._code, i, v), s, 0, 100, mode, 0, [None, [], False, 0, 0, p, 0, 100])
for pat, s in [('(a|\xe9)*?(b)c', 'a\xe9' * 40000), ('(a+)+b', 'a' * 40)]:
    p = re.compile(pat)
    st = [None, [], False, 0, 0, p, 0, 10 ** 9]
    re._exec(p._code, s, 0, 10 ** 9, 13, 0, st)
    saved = st[0]
    n = len(saved) // 4
    for i in range(0, n, 1 if n < 40 else 5):
        for v in (0, 1, 3, 2 ** 32 - 1, len(s.encode()) + 1):
            call(re._exec, p._code, s, 0, 10 ** 9, 13, 1, [forge(saved, i, v), [], False, 0, 0, p, 0, 10 ** 9])
    for cut in (0, 4, 36, len(saved) - 4):
        call(re._exec, p._code, s, 0, 10 ** 9, 13, 1, [saved[:cut], [], False, 0, 0, p, 0, 10 ** 9])
    for hint in ((5, 0), (0, 5), (2, 3), (len(s), 0)):
        call(re._exec, p._code, s, 0, 10 ** 9, 13, 1, [saved, [], False, *hint, p, 0, 10 ** 9])
    if s[1] == '\xe9':
        # A position inside a char (byte 2 is in the first 'é'), and a pc
        # on an operand: refused before the run goes on.
        for i, v in ((5, 2), (4, 5)):
            try:
                re._exec(p._code, s, 0, 10 ** 9, 13, 1, [forge(saved, i, v), [], False, 0, 0, p, 0, 10 ** 9])
            except SystemError as e:
                print(e)
for name in ('md5', 'sha1', 'sha256', 'sha512', 'sha3_256', 'shake_128', 'blake2b', 'blake2s'):
    h = hashlib.new(name)
    h.update(b'x' * 100)
    for i in range(21):
        for v in (0, 1, 64, 127, 128, 136, 168, 200, 255):
            st = bytearray(h._st)
            st[i] = v
            if i >= 5:
                st[5:21] = b'\xff' * 16
            st = bytes(st)
            call(hashlib._h_update, st, b'y' * 300)
            call(hashlib._h_digest, st, 16)
            call(hashlib._h_copy, st)
print(sorted(seen))
";
    let (p, out) = run(src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(
        out,
        "re: corrupt saved state\nre: corrupt saved state\n\
         ['MemoryError', 'OverflowError', 'SystemError', 'TypeError', 'ran']\n"
    );
}

#[test]
fn a_possessive_repeat_costs_little_more_with_many_groups_set() {
    // A possessive repeat cuts its stack back to the group's barrier,
    // keeping an undo record per register set (`re.rs` `FOLD_EVERY`). Cut
    // every iteration, each cut walked the records the last one kept: this
    // match of 1,000 groups set under the repeat charged 1,639,058 units on
    // 10210fe; cut every 64th iteration past `min`, 31,848 [M]. A match
    // without the groups charges 629.
    let engine = Engine::new(EngineConfig::default());
    let mut session = Session::new(&engine).expect("session");
    let setup = "import re\ns = 'b' + 'a' * 20_000\n\
                 wide = re.compile('(?:a|b' + '()' * 1000 + ')*+')";
    let p = session.start(&engine.compile(setup, "setup.py").expect("compiles"));
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    let code = engine.compile("assert wide.fullmatch(s).lastindex == 1000", "match.py");
    session.set_fuel(Some(u64::MAX / 2));
    let p = session.start(&code.expect("compiles"));
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    let fuel = u64::MAX / 2 - session.fuel().expect("fuel");
    assert!(fuel < 100_000, "1,000 groups: {fuel} units");
}

/// Two rounds of big set operations near the default 256 MiB limit,
/// where every round's sets are garbage by the next: Python 3.14 peaks
/// at 279 MiB here. Writing a big set's new hashes in steps of their own
/// before `a |= b` rebuilt into them delayed the rebuild: the collection
/// that ended during it kept the old 32 MiB table live, and round 2
/// raised `MemoryError` at `b = set(...)` for each of these sizes [M].
#[test]
fn two_rounds_of_big_set_operations_fit_the_default_limit() {
    for n in [631_000_u64, 656_250, 750_000, 900_000] {
        let src = format!(
            "N = {n}\nt = 0\nfor r in range(2):\n    a = set(range(N))\n    b = set(range(N // 2, N + N // 2))\n    c = a & b\n    t += len(c)\n    d = dict(zip(range(N), range(N)))\n    t += len(d)\n    a |= b\n    t += len(a)\nprint(t)\n"
        );
        let (p, out) = run(&src);
        assert!(matches!(p, Progress::Complete(_)), "N = {n}: {p:?}");
        // Each round: |a & b| = N - N // 2, |d| = N, |a | b| = N + N // 2.
        let want = 2 * ((n - n / 2) + n + (n + n / 2));
        assert_eq!(out, format!("{want}\n"), "N = {n}");
    }
}

/// A copy beside garbage not yet collected: with a quarter of the default
/// limit live, two copies made and dropped, the third raised `MemoryError`
/// where Python 3.14 runs it [M]. The copies of mutable types, the
/// constructors and slices, and a chunked set or dict operation whose new
/// table did not fit were not run again after a collection, and a retry
/// needed 1 MiB allocated since the last collection, which dropping a
/// value does not allocate. Each now waits for one collection and goes on
/// (`Vm::oom_retry`, `Vm::oom_defer`).
#[test]
fn a_copy_beside_dropped_copies_waits_for_a_collection() {
    let set = "x = set(range(2_000_000))";
    let dict = "x = dict.fromkeys(range(2_000_000))";
    let list = "x = list(range(8_000_000))";
    for (setup, op) in [
        (set, "x.copy()"),
        (set, "x | {1}"),
        (set, "frozenset(x)"),
        (set, "set(x)"),
        (dict, "x.copy()"),
        (dict, "x | {}"),
        (dict, "dict.fromkeys(x)"),
        (dict, "dict(x)"),
        (dict, "{**x}"),
        (list, "x.copy()"),
        (list, "[y for y in x]"),
        (list, "x[:]"),
        (list, "list(x)"),
        (list, "tuple(x)"),
        (list, "x + []"),
        (list, "[*x]"),
    ] {
        let src = format!(
            "{setup}\nfor _ in range(3):\n    a = {op}\n    b = {op}\n    a = b = None\n    c = {op}\n    c = None\nprint('ok')\n"
        );
        let (p, out) = run(&src);
        assert!(matches!(p, Progress::Complete(_)), "{op}: {p:?}\n{out}");
        assert_eq!(out, "ok\n", "{op}");
    }
}

/// A key whose probe passes more native walk visits than a lookup has
/// (about 131,000 slots: 131,400 str keys, or 262,136 int keys, on the
/// path of `'zz'`) is found or stored where no Python twin goes on: the
/// `**kw` merge, `json.loads`, `type()`, class and instance attribute
/// stores and deletes. They raised `SystemError`, `ValueError` or a wrong
/// `TypeError` (the correctness review's AA2) [M]; their answers are
/// python3.14's.
#[test]
fn a_long_probe_needs_no_twin() {
    let (p, out) = run(r#"import json, collections, types, copy
LOG = 19
M = 1 << LOG
mask = M - 1
NEED = 131400
FILL = 60000
def path(q, L):
    q &= (1 << 64) - 1
    i = (q ^ (q >> 32)) & 0xffffffff & mask
    p = q
    seen = set()
    out = []
    while len(out) < L:
        if i not in seen:
            seen.add(i)
            out.append(i)
        p >>= 5
        i = (5 * i + 1 + p) & mask
    return out
p = path(hash('zz'), NEED)
want = set(p)
found = {}
fill = {}
n = 0
while len(found) < NEED:
    s = 'k%d' % n
    n += 1
    h = hash(s) & 0xffffffffffffffff
    i = (h ^ (h >> 32)) & mask
    if i in want:
        if i not in found:
            found[i] = s
    elif len(fill) < FILL and i not in fill:
        fill[i] = s
keys = [found[i] for i in p] + list(fill.values())
base = dict.fromkeys(keys, 0)
def t(f):
    try:
        print(f())
    except BaseException as e:
        print(type(e).__name__)
def f(**kw): return len(kw), kw.get('zz')
t(lambda: len(dict(**base, zz=1)))
t(lambda: f(**base, zz=1))
js = json.dumps(base)
t(lambda: json.loads(js[:-1] + ', "zz": 1, "zz": 2}')['zz'])
t(lambda: type('C', (), {**base, 'zz': 1}).zz)
def c2():
    C = type('C', (), dict(base)); C.zz = 2; del C.zz; return hasattr(C, 'zz')
t(c2)
class O: pass
def a1():
    # 262,136 int keys on the path of 'zz' in an instance dict of 2^19 slots.
    o = O()
    dd = o.__dict__
    for k in path(hash('zz'), (M >> 1) - 8): dd[k] = None
    o.zz = 1; setattr(o, 'zz', 2); object.__setattr__(o, 'zz', 3)
    r = o.zz; del o.zz; return r, hasattr(o, 'zz')
t(a1)
"#);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "191401\n(191401, 1)\n2\n1\nFalse\n(3, False)\n");
}

/// The same beside a dropped 3M-element set, for keys with a user
/// `__hash__`: their prelude twins insert each key with its hash
/// (`_set_insert`, `_dict_insert`), and a table that did not grow raised
/// `MemoryError` where Python 3.14 runs it [M]. The insert now runs again
/// after a collection, without calling `__hash__` again.
#[test]
fn a_user_hashed_insert_waits_for_a_collection() {
    let src = "\
calls = [0]
class K:
    def __init__(self, v):
        self.v = v
    def __hash__(self):
        calls[0] += 1
        return self.v
    def __eq__(self, o):
        return self.v is o.v
xs = [K(i) for i in range(800_000)]
for op in range(4):
    g = set(range(3_000_000))
    g = None
    calls[0] = 0
    if op == 0:
        s = {x: 1 for x in xs}
    elif op == 1:
        s = {x for x in xs}
    elif op == 2:
        s = set(xs)
    else:
        s = dict.fromkeys(xs)
    assert len(s) == 800_000
    assert calls[0] == 800_000
    s = None
print('ok')
";
    let (p, out) = run(src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(out, "ok\n");
}

/// A set's new table whose keys fit and whose hashes do not, beside a
/// kept value at a 64 MiB limit: the keys, dropped, counted as allocated
/// since the collection the step waited for, so every failure deferred
/// again and the step collected until its fuel ran out [M]. It raises
/// `MemoryError` after one collection (`Vm::oom_defer`).
#[test]
fn a_table_that_never_fits_raises_after_one_collection() {
    let engine = Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(64 << 20)));
    let code = engine
        .compile(
            "keep = bytearray(30_000_000)\ns = set(range(750_000))\n",
            "test.py",
        )
        .expect("compiles");
    let mut s = Session::new(&engine).expect("session");
    s.set_fuel_total(Some(1 << 30));
    let p = s.start(&code);
    assert_eq!(error_of(&p).type_name, "MemoryError", "{p:?}");
}

/// A result of 64 KiB or more with half the memory left allocated since
/// the last collection asks for a full one (`Vm::collect_for_result`).
/// Near the limit that is little, so a loop of 70 KB results forced a
/// collection each for about 1,100 units [M, reviewer]. With less than
/// 1/64 of the limit allocated since the last collection, the step now
/// pays as a retry after `MemoryError` does, at least 2^20 units.
#[test]
fn a_result_collection_near_the_limit_is_charged() {
    let spent = |n: usize| {
        let engine =
            Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(64 << 20)));
        let src = format!(
            "import gc
keep = [[i] for i in range(300_000)]
pad = []
try:
    while True:
        pad.append(bytes(1 << 20))
except MemoryError:
    pass
try:
    while True:
        pad.append('y' * 70001)
except MemoryError:
    pass
del pad[-3:]
gc.collect()
s = 'x' * 70000
t = None
for i in range({n}):
    t = s + 'y'
"
        );
        let code = engine.compile(&src, "test.py").expect("compiles");
        let mut s = Session::new(&engine).expect("session");
        s.set_fuel_total(Some(1 << 40));
        let p = s.start(&code);
        assert_eq!(p, Progress::Complete(None), "{n}");
        (1 << 40) - s.fuel_total().expect("a total")
    };
    let (none, some) = (spent(0), spent(20));
    assert!(
        some - none >= 20 * ((1 << 20) - (1 << 12)),
        "20 results: {some} against {none}"
    );
}

/// A retry after `MemoryError` waits for a full collection, and charges
/// the failing operation for it (`Vm::guest_collection`), so a guest that
/// catches `MemoryError` in a loop cannot have collections run for free:
/// each failing `*` beside 225 MB live costs at least 2^20 units more than
/// raising `MemoryError` itself, and at most one charge: a rerun that
/// fails after its collection raises without another. A request past the
/// limit or past the largest object (64 MiB, under this 256 MiB limit)
/// raises at once, uncharged.
#[test]
fn a_retry_charges_its_collection() {
    let spent = |body: &str| {
        let engine = Engine::new(EngineConfig::new());
        let code = engine
            .compile(
                &format!(
                    "keep = [bytearray(45_000_000) for _ in range(5)]\nfor _ in range(10):\n    try:\n        {body}\n    except MemoryError:\n        pass\n"
                ),
                "test.py",
            )
            .expect("compiles");
        let mut s = Session::new(&engine).expect("session");
        s.set_fuel_total(Some(1 << 40));
        let p = s.start(&code);
        assert_eq!(p, Progress::Complete(None), "{body}");
        (1 << 40) - s.fuel_total().expect("a total")
    };
    let failed = spent("b'x' * 60_000_000");
    let raised = spent("raise MemoryError");
    for big in [
        "b'x' * 300_000_000",
        "b'x' * 100_000_000",
        "list(range(10 << 20))",
    ] {
        let too_big = spent(big);
        assert!(
            too_big < raised + (1 << 20),
            "{big}: {too_big} against {raised}"
        );
    }
    assert!(
        (raised + 10 * (1 << 20)..raised + 11 * (1 << 20)).contains(&failed),
        "{failed} against {raised}"
    );
}

/// An exception with no room to be made raises the shared `MemoryError`,
/// which asks for a collection (`Vm::raise_no_memory`) and pays for it as
/// a retry does: at the wall, a loop that catches the failing raise ran a
/// full collection per unit of fuel (the `memory_bound` fuzz target's
/// timeout). `gc.collect()` pays the same. A request past the limit asks
/// for none: no collection can make room for it.
#[test]
fn a_raise_without_room_charges_its_collection() {
    let run = |body: &str, n: u32| {
        let engine =
            Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(8 << 20)));
        let code = engine
            .compile(
                &format!(
                    "keep = []\ntry:\n    while True:\n        keep.append([0])\nexcept MemoryError:\n    pass\nfor _ in range({n}):\n    try:\n        {body}\n    except BaseException:\n        pass\n"
                ),
                "test.py",
            )
            .expect("compiles");
        let mut s = Session::new(&engine).expect("session");
        s.set_fuel_total(Some(1 << 40));
        let p = s.start(&code);
        assert_eq!(p, Progress::Complete(None), "{body}");
        (
            (1 << 40) - s.fuel_total().expect("a total"),
            s.gc_collections(),
        )
    };
    for body in [
        "raise ValueError",
        "undefined_name",
        "__import__('gc').collect()",
    ] {
        let (fuel0, gcs0) = run(body, 0);
        let (fuel, gcs) = run(body, 50);
        assert!(gcs >= gcs0 + 25, "{body}: {gcs} collections against {gcs0}");
        assert!(
            fuel - fuel0 >= (gcs - gcs0) * ((8 << 20) / 64),
            "{body}: {fuel} against {fuel0}, {} collections",
            gcs - gcs0
        );
    }
    let (fuel0, gcs0) = run("bytearray(10**12)", 0);
    let (fuel, gcs) = run("bytearray(10**12)", 50);
    assert_eq!(gcs, gcs0, "a request past the limit collected");
    assert!(fuel - fuel0 < 50 * 64, "{fuel} against {fuel0}");
}

/// Runs `setup`, then `src` on fuel slices of `slice` units with a
/// snapshot at every park, restored (`restore`) or the session going on,
/// at a 64 MiB limit: what `src` came to, its output and the fuel it
/// spent. At most 2,000 parks.
fn sliced(setup: &str, src: &str, slice: u64, restore: bool) -> (Progress, String, u64) {
    let engine = Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(64 << 20)));
    let out = Arc::new(Mutex::new(String::new()));
    let hook = |s: &mut Session| {
        let sink = Arc::clone(&out);
        s.set_output(Box::new(move |t: &str| {
            sink.lock().expect("output lock").push_str(t);
        }));
    };
    let mut s = Session::new(&engine).expect("session");
    hook(&mut s);
    let p = s.start(&engine.compile(setup, "setup.py").expect("compiles"));
    assert_eq!(p, Progress::Complete(None), "{setup}");
    let total = 1 << 40;
    s.set_fuel_total(Some(total));
    s.set_fuel(Some(slice));
    let mut spent = 0;
    let mut p = s.start(&engine.compile(src, "test.py").expect("compiles"));
    for _ in 0..2_000 {
        if p != (Progress::Parked {
            reason: ParkReason::Fuel,
        }) {
            break;
        }
        let image = s.snapshot().expect("snapshot");
        if restore {
            spent += total - s.fuel_total().expect("a total");
            s = engine.restore(&image).expect("restores");
            hook(&mut s);
            s.set_fuel_total(Some(total));
        }
        s.set_fuel(Some(slice.max(s.fuel_wanted())));
        p = s.resume(Resume::Continue).expect("resumes");
    }
    spent += total - s.fuel_total().expect("a total");
    let text = out.lock().expect("output lock").clone();
    (p, text, spent)
}

/// A set or dict table that does not fit after its collection raises
/// `MemoryError` on a chain restored at every park, as on one that goes
/// on. The step that waited for the collection kept that in the VM, not
/// in the image: restored, it waited again, and at slices under the
/// 1.57 million units a wait charges it never raised [M, reviewer]. Now
/// it is in the step's state (`set::WAITED`).
#[test]
fn a_table_that_does_not_fit_raises_after_a_restore_at_every_park() {
    let set = "x = set(range(600_000))\nkeep = bytearray(20_000_000)";
    let dict = "x = dict.fromkeys(range(400_000))\nkeep = bytearray(25_000_000)";
    let list = "x = list(range(600_000))\nkeep = bytearray(20_000_000)";
    for (setup, op) in [
        (set, "x.copy()"),
        (set, "x | {1}"),
        (set, "frozenset(x)"),
        (dict, "x.copy()"),
        (dict, "dict(x)"),
        (dict, "{**x}"),
        (dict, "dict.fromkeys(x)"),
        (
            "x = list(range(600_000))\nkeep = bytearray(40_000_000)",
            "set(x)",
        ),
        (list, "dict.fromkeys(x)"),
        (list, "dict(zip(x, x))"),
    ] {
        let src = format!(
            "try:\n    y = {op}\n    print('fit')\nexcept MemoryError:\n    print('MemoryError')\n"
        );
        for slice in [1_000, 100_000] {
            let (p, out, spent) = sliced(setup, &src, slice, true);
            assert_eq!(p, Progress::Complete(None), "{op}, {slice}");
            assert_eq!(out, "MemoryError\n", "{op}, {slice}");
            if slice == 100_000 {
                let (_, _, went_on) = sliced(setup, &src, slice, false);
                assert_eq!(spent, went_on, "{op}, {slice}");
            }
        }
    }
}

/// A request the heap refused, which no retry took (here a retry's second
/// failure), dies with its `MemoryError`: it stayed, so a later request
/// past the limit collected and paid for it as if room might help, except
/// after a restore, which starts without it (2,725,188 units unparked,
/// 1,676,612 restored at every park [M, reviewer]).
#[test]
fn a_refusal_dies_with_its_memory_error() {
    let setup = "keep = bytearray(40_000_000)\nz = 'ab' * 1000";
    let src = "\
try:
    x = z * 15000
except MemoryError:
    pass
try:
    y = z * 10**12
except MemoryError:
    print('second')
";
    let (p, out, unparked) = sliced(setup, src, 1 << 40, false);
    assert_eq!((p, out.as_str()), (Progress::Complete(None), "second\n"));
    let (_, _, restored) = sliced(setup, src, 1_000, true);
    assert_eq!(unparked, restored);
}

/// A set copy whose table defers for a collection ends when the guest's
/// wait for it ends: `x + y` during a mark asks for the collection after
/// the next, the copy's retry abandons that mark, and one collection ends
/// the wait. The step kept deferring for ever with nothing to collect
/// [M, reviewer: 565M units at 256 MiB]. A fuel budget turns that into a
/// park, not a hang.
#[test]
fn a_deferred_table_ends_with_its_collection_wait() {
    for op in ["{*s}", "{*s, *t}", "s.copy()"] {
        let src = format!(
            "import gc\nkeep = [bytearray(7_500_000), bytearray(7_500_000)]\nw = list(range(1_000_000))\ns = set(range(500_000))\nt = {{1}}\nx = 'a' * 40000\ny = 'b' * 40000\nd = dict.fromkeys(range(250_000))\ngc.collect()\ng = [bytearray(1_000_000) for _ in range(12)]\ng = None\nb = x + y\nu = {op}\nprint('done', len(u))\n"
        );
        let engine =
            Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(64 << 20)));
        let code = engine.compile(&src, "test.py").expect("compiles");
        let mut session = Session::new(&engine).expect("session");
        let out = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&out);
        session.set_output(Box::new(move |t: &str| {
            sink.lock().expect("output lock").push_str(t);
        }));
        session.set_fuel(Some(50_000_000));
        let p = session.start(&code);
        assert!(matches!(p, Progress::Complete(_)), "{op}: {p:?}");
        assert_eq!(*out.lock().expect("output lock"), "done 500000\n", "{op}");
    }
}

/// Each `MemoryError` for a block that did not fit is a new object, as in
/// Python 3.14: two saved ones were one, with the last raise's traceback
/// and without the attributes set on the first [M, reviewer].
#[test]
fn a_block_that_does_not_fit_raises_a_new_memory_error_each_time() {
    let src = "s = set(range(500_000))\nkeep = []\nerrs = []\nwhile len(errs) < 3:\n    try:\n        keep.append(s.copy())\n    except MemoryError as e:\n        e.tag = len(errs)\n        errs.append(e)\nprint(errs[0] is errs[1], errs[1] is errs[2], [e.tag for e in errs], [e.args for e in errs])\n";
    let (p, out) = run_with(Limits::new().with_memory(64 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(out, "False False [0, 1, 2] [(), (), ()]\n");
}

/// A result whose size the heap refused before the native allocated
/// (`Heap::would_fit`) raises a `MemoryError` of its own, and only the
/// heap's shared one was retried, so `list(range(8_000_000))` beside
/// 160 MB live and a dropped 64 MB list raised 6 times in 6 where Python
/// 3.14 completes [M, reviewer]. It waits for a collection as a block that
/// did not fit does.
#[test]
fn a_size_refused_up_front_waits_for_a_collection() {
    for op in ["list(range(8_000_000))", "tuple(range(8_000_000))"] {
        let src = format!(
            "keep = [bytearray(40_000_000) for _ in range(4)]\nr = 0\nfor _ in range(3):\n    g = [0] * 8_000_000\n    g = None\n    x = {op}\n    x = None\n    r += 1\nprint(r)\n"
        );
        let (p, out) = run(&src);
        assert!(matches!(p, Progress::Complete(_)), "{op}: {p:?}\n{out}");
        assert_eq!(out, "3\n", "{op}");
    }
}

/// Builds that failed beside garbage a collection frees, at a 64 MiB limit
/// with 12 MB live and 20 MB dropped before each try; Python 3.14 runs
/// them all [M]. `bytes(n)` and `bytearray(n)` were not among the retried
/// constructors, `sorted(l)` and `l.extend(l2)` not among the retried
/// natives, a scalar's format not among the retried instructions, and a
/// copy from an iterator over a list was not run again, as gathering a
/// one-shot iterator is not (a correctness review's L4 and L6).
#[test]
fn a_big_result_beside_garbage_waits_for_a_collection() {
    let short = "list(range(1_250_000))";
    let long = "list(range(2_500_000))";
    for (setup, op) in [
        (short, "bytes(30_000_000)"),
        (short, "bytearray(30_000_000)"),
        (short, "f'{1:>30000000}'"),
        ("list(range(1_500_000, 0, -1))", "sorted(x)"),
        (long, "ext(x)"),
        (long, "list(iter(x))"),
        (long, "tuple(iter(x))"),
        (long, "[*iter(x)]"),
        (long, "list(reversed(x))"),
    ] {
        let src = format!(
            "keep = [list(range(500_000)) for _ in range(3)]
x = {setup}
def ext(l):
    b = []
    b.extend(l)
    return b
def garbage():
    g = [list(range(500_000)) for _ in range(5)]
for _ in range(3):
    garbage()
    r = {op}
    r = None
print('ok')
"
        );
        let (p, out) = run_with(Limits::new().with_memory(64 << 20), &src);
        assert!(matches!(p, Progress::Complete(_)), "{op}: {p:?}\n{out}");
        assert_eq!(out, "ok\n", "{op}");
    }
}

/// A strict decode error's `object` is a `bytes` copy of a `bytearray`, or
/// of what follows utf-8-sig's BOM, allocated by the error's own step: at
/// 256 MiB, 60 caught decodes of 64 MiB and one beside 128 MiB of garbage
/// raised `MemoryError` where Python 3.14 runs them [M, reviewer]. The
/// copy's block now waits for one collection (`Vm::oom_defer`). Here at
/// 64 MiB with 12 MiB inputs and 36 MiB of garbage, the same shapes.
#[test]
fn a_decode_errors_copy_beside_garbage_waits_for_a_collection() {
    for (setup, op) in [
        ("ba = bytearray(N); ba[-1] = 255", "ba.decode()"),
        (
            "b = b'\\xef\\xbb\\xbf' + bytes(N - 4) + b'\\xff'",
            "b.decode('utf-8-sig')",
        ),
    ] {
        let src = format!(
            "N = 12 << 20
{setup}
n = 0
for i in range(8):
    j1 = bytes(N)
    j2 = bytes(N)
    j3 = bytes(N)
    j1 = j2 = j3 = None
    try:
        {op}
    except UnicodeDecodeError as e:
        n += e.start == N - 1 - (3 if 'sig' in {op:?} else 0)
print(n)
"
        );
        let (p, out) = run_with(Limits::new().with_memory(64 << 20), &src);
        assert!(matches!(p, Progress::Complete(_)), "{op}: {p:?}\n{out}");
        assert_eq!(out, "8\n", "{op}");
    }
}

/// A set, dict or list built an item at a time outgrows its tables, which
/// only a collection frees: at a 64 MiB limit with 12 MB live these raised
/// where Python 3.14 runs them [M]; at 256 MiB, 3M items of
/// `{x for x in range(n)}` beside 20 MB did [M, reviewer]. The growth that
/// does not fit now waits for one collection (`SET_ADD`, `DICT_INSERT`,
/// `set.add`, `list.append`).
#[test]
fn a_collection_built_an_item_at_a_time_frees_its_outgrown_tables() {
    let src = "\
keep = [list(range(500_000)) for _ in range(3)]
def comp(n):
    return len({x for x in range(n)})
def add(n):
    s = set()
    for x in range(n):
        s.add(x)
    return len(s)
def dcomp(n):
    return len({x: x for x in range(n)})
def append(n):
    l = []
    for x in range(n):
        l.append(x)
    return len(l)
for f, n in [(comp, 750_000), (add, 750_000), (dcomp, 600_000), (append, 3_000_000)]:
    for _ in range(2):
        assert f(n) == n, f
print('ok')
";
    let (p, out) = run_with(Limits::new().with_memory(64 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(out, "ok\n");
}

/// An iterator over a list or tuple whose items left are copied as a slice
/// (`list(it)`, `l.extend(it)`) ends as `next` would have ended it, from
/// where it stood, forward or reversed; an iterator over the list it
/// extends reads what it appends. Python 3.14's output.
#[test]
fn a_copied_sequence_iterator_ends_where_next_would() {
    let src = "\
s = list(range(40_000))
it = iter(s)
next(it)
r = list(it)
print(len(r), r[0], next(it, 'end'))
rv = reversed(s)
next(rv)
r = tuple(rv)
print(len(r), r[0], r[-1], next(rv, 'end'))
r = [*iter(tuple(s))]
print(len(r), r[-1])
y = list(range(40_000))
y.extend(reversed(y))
print(len(y), y[40_000], y[-1])
it = iter(s)
y = []
y.extend(it)
print(len(y), next(it, 'end'))
";
    let (p, out) = run(src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(
        out,
        "39999 1 end\n39999 39998 0 end\n40000 39999\n80000 39999 0\n40000 end\n"
    );
}

/// A long sort's second array that does not fit waits for a collection at
/// its next step, and a second failure raises, also on a chain restored at
/// every park, with the fuel of one that goes on: that it waited is in the
/// sort's state, so in the image.
#[test]
fn a_sort_that_does_not_fit_raises_after_a_restore_at_every_park() {
    // Leave room for the input and first merge array, but not the second.
    let setup = "x = list(range(300_000, 0, -1))\nkeep = bytearray(60_500_000)";
    let src = "try:\n    y = sorted(x)\n    print('fit')\nexcept MemoryError:\n    print('MemoryError')\n";
    let (p, out, unparked) = sliced(setup, src, 1 << 40, false);
    assert_eq!(p, Progress::Complete(None));
    assert_eq!(out, "MemoryError\n");
    for slice in [1_000, 100_000] {
        let (p, out, spent) = sliced(setup, src, slice, true);
        assert_eq!(p, Progress::Complete(None), "{slice}");
        assert_eq!(out, "MemoryError\n", "{slice}");
        assert_eq!(spent, unparked, "{slice}");
    }
}

/// An intersection with a dict's keys view hashes each key it reads, as
/// Python 3.14's `set_intersection` does, not the hash the dict stored:
/// a counting `__hash__` saw 0 calls where Python 3.14 makes 1,000 [M,
/// reviewer].
#[test]
fn a_keys_view_intersection_hashes_its_keys() {
    let src = "\
n = 0
class K:
    def __init__(s, v): s.v = v
    def __hash__(s):
        global n; n += 1; return s.v
    def __eq__(s, o): return s.v == o.v
xs = [K(i) for i in range(1000)]
s0 = set(xs); d0 = dict.fromkeys(xs, 1)
n = 0; r = d0.keys() & s0; print(len(r), n)
n = 0; r = s0 & d0.keys(); print(len(r), n)
";
    let (p, out) = run(src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(out, "1000 1000\n1000 1000\n");
}

/// `l.sort(key=k)` moves the list's items out while it sorts: when its key
/// list did not fit, it raised with the list left empty (since before
/// 4f7b0e3 [M, GC design review]); Python 3.14 keeps the items. They go
/// back.
#[test]
fn a_sort_that_does_not_fit_keeps_its_items() {
    let src = "\
l = list(range(500_000, 0, -1))
big = [None] * 1_500_000
n = 0
def k(x):
    global n
    n += 1
    return x
try:
    l.sort(key=k)
    print('fit', len(l), l[:2], n)
except MemoryError:
    print('MemoryError', len(l), l[:2], n)
";
    let (p, out) = run_with(Limits::new().with_memory(18 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(out, "MemoryError 500000 [500000, 499999] 0\n");
}

/// A sort with keywords, and `l.sort()`, runs again after a collection when
/// its first lists do not fit beside garbage (`sorted` without keywords
/// alone did), and a keyed sort's arrays, which come after the key calls,
/// wait for one collection in the sort's next step: here the last key call
/// drops the room they need, and the sort fits where it raised (the GC
/// design review's finding A). Python 3.14 completes them.
#[test]
fn a_sort_with_keywords_beside_garbage_waits_for_a_collection() {
    let keyed = "\
l = list(range(500_000, 0, -1))
big = [None] * 1_500_000
n = 0
def k(x):
    global n
    n += 1
    if x == 1:
        big.clear()
    return x
try:
    l.sort(key=k)
    print('fit', len(l), l[:2], n)
except MemoryError:
    print('MemoryError', len(l), l[:2], n)
";
    for (mib, want) in [
        (18, "MemoryError 500000 [500000, 499999] 0\n"),
        (22, "fit 500000 [1, 2] 500000\n"),
    ] {
        let (p, out) = run_with(Limits::new().with_memory(mib << 20), keyed);
        assert!(matches!(p, Progress::Complete(_)), "{mib}: {p:?}\n{out}");
        assert_eq!(out, want, "{mib}");
    }
    for op in [
        "l.sort()",
        "l.sort(reverse=True)",
        "r = sorted(l, reverse=True)",
        "r = sorted(l, key=None)",
    ] {
        let src = format!(
            "l = [(i * 7919) % 500_000 for i in range(500_000)]
g = [None] * 1_000_000
g = None
{op}
print('fit')
"
        );
        let (p, out) = run_with(Limits::new().with_memory(15 << 20), &src);
        assert!(matches!(p, Progress::Complete(_)), "{op}: {p:?}\n{out}");
        assert_eq!(out, "fit\n", "{op}");
    }
}

/// A call's `**d` spread whose dict does not fit, beside the dicts of
/// earlier spreads, runs again after a collection: the keys it put in come
/// out first, so the rerun finds none of its own (AA7: four `f(**base)` of
/// 1M keys gave `[ok, ok, MemoryError, ok]` at 256 MiB [M, GC lane]).
/// After it, the call's `CALL_EX` retries as its own instruction. Python
/// 3.14 runs them all.
#[test]
fn a_keyword_spread_beside_garbage_waits_for_a_collection() {
    let src = "\
base = {f'k{i}': i for i in range(250_000)}
def f(**kw):
    return len(kw)
out = set()
for r in range(4):
    out.add(f(**base))
    out.add(len(dict({}, **base)))
    out.add(len(dict(base, **base)))
print(out)
";
    let (p, out) = run_with(Limits::new().with_memory(80 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(out, "{250000}\n");
}

/// A builtin called through `*` or `**` beside garbage: a call whose
/// arguments did not fit on the stack runs again after a collection, as
/// does a builtin that changes nothing (`str.format`) failing inside, and
/// `max(*a)` reads its arguments where they lie instead of copying 8 MB of
/// them. Each raised at 56 or 72 MiB [M, reviewer]; python3.14's results.
#[test]
fn a_builtin_called_through_a_spread_beside_garbage_waits_for_a_collection() {
    for (mib, call, want) in [
        (56, "max(*big)", "999999"),
        (72, "max(*big)", "999999"),
        (72, "len('{k7}'.format(**kwbig))", "1"),
    ] {
        let src = format!(
            "big = list(range(1_000_000))
kwbig = {{'k%d' % i: i for i in range(200_000)}}
def one():
    g = [None] * 3_000_000
    g = None
    return {call}
print(one())
"
        );
        let (p, out) = run_with(Limits::new().with_memory(mib << 20), &src);
        assert!(
            matches!(p, Progress::Complete(_)),
            "{call} at {mib} MiB: {p:?}\n{out}"
        );
        assert_eq!(out, format!("{want}\n"), "{call} at {mib} MiB");
    }
}

/// A call through `*` whose arguments truly do not fit raises once its
/// rerun after a collection does not fit either: the fault exit, which
/// asks again for a builtin that changes nothing (`str.format`), must not
/// take that for a first failure. Retried for ever, it parked for fuel at
/// every slice without ending [M, reviewer]; python3.14 prints 1 (it has
/// the memory).
#[test]
fn a_spread_call_that_does_not_fit_after_its_rerun_raises() {
    let src = "import gc
big = list(range(1_000_000))
gc.collect()
try:
    print(len('{}'.format(*big)))
except MemoryError:
    print('MemoryError')
";
    let engine = Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(24 << 20)));
    let code = engine.compile(src, "fmtpos.py").expect("compiles");
    let mut session = Session::new(&engine).expect("session");
    let out = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&out);
    session.set_output(Box::new(move |s: &str| {
        sink.lock().expect("output lock").push_str(s);
    }));
    // Several times what the cell spends, so a retry loop parks instead
    // of hanging the test.
    session.set_fuel(Some(50_000_000));
    let p = session.start(&code);
    let text = out.lock().expect("output lock").clone();
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{text}");
    assert_eq!(text, "MemoryError\n");
}

/// A binary operator failing in the same tick as an earlier instruction's
/// successful rerun (the slice `small[:]` did not fit, ran again after a
/// collection) waits for a collection of its own: the slice's mark names
/// its instruction, the operator's retry names none. It raised before
/// [M, reviewer]; python3.14 prints ok.
#[test]
fn an_operator_after_a_rerun_in_the_same_tick_waits_for_its_own_collection() {
    let src = "import gc
small = list(range(40))
keep = [None] * 60000
src = [None] * 4096
SIZES = (4096, 2048, 1024, 512, 256, 128, 96, 80, 64, 56, 48, 44, 42, 41, 40)
def fill():
    i = 0
    for size in SIZES:
        try:
            for _ in range(400):
                keep[i] = src[:size]
                i += 1
        except MemoryError:
            pass
    for size in SIZES:
        try:
            for _ in range(400):
                keep[i] = [None] * size
                i += 1
        except MemoryError:
            pass
def attempt():
    g1 = [None] * 40
    g2 = [None] * 40
    fill()
    g1 = g2 = None
    try:
        x = small[:]
        t = [None] * 40
        t = None
        y = [None] * 40
        out = 'ok'
    except MemoryError:
        out = 'MemoryError'
    for i in range(len(keep)):
        keep[i] = None
    gc.collect()
    return out
print(attempt())
";
    let (p, out) = run_with(Limits::new().with_memory(6 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(out, "ok\n");
}

/// An f-string field formatting a container beside garbage runs again
/// after a collection, as a scalar's does: a user `__repr__`, `__str__`
/// or `__format__` in the value hands the whole format to the prelude
/// twin, whose builtins (`repr`, `format`, its walk) are retried in turn,
/// so user code runs once. Python 3.14's lengths.
#[test]
fn a_container_format_beside_garbage_waits_for_a_collection() {
    let src = "\
calls = 0
class C:
    def __repr__(self):
        global calls
        calls += 1
        return 'C'
def fill():
    keep = []
    for n in (1_000_000, 100_000, 10_000, 1_000):
        try:
            while True:
                keep.append(bytearray(n))
        except MemoryError:
            pass
    del keep[:8]
    return keep
l = list(range(100_000))
d = {str(i): (i, 1.5) for i in range(20_000)}
c = C()
out = []
for shape in range(5):
    keep = fill()
    if shape == 0:
        s = f'{l}'
    elif shape == 1:
        s = f'{l!r:>10}'
    elif shape == 2:
        s = f'{d}'
    elif shape == 3:
        s = f'{[l, d]!s}'
    else:
        s = f'{[l, c]}'
    out.append(len(s))
    keep = s = None
print(out, calls)
";
    let (p, out) = run_with(Limits::new().with_memory(64 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(out, "[688890, 688890, 437780, 1126674, 688895] 1\n");
}

/// A builtin's first hand-off to its prelude twin beside garbage at the
/// limit waits for a collection and runs again: refused the twin's name,
/// its arguments or its unit, it ran nothing of the twin. Called directly
/// (`repr`) and as a builtin type (`str`), with a user `__repr__` in the
/// value, which runs once. Both raised `MemoryError` before [M].
#[test]
fn a_hand_off_refused_room_waits_for_a_collection() {
    let fill = "\
calls = 0
class C:
    def __repr__(self):
        global calls
        calls += 1
        return 'C'
x = [C()]
keep = s = None
def fill():
    keep = []
    for n in (1 << 20, 1 << 16, 1 << 12, 1 << 8, 1 << 4, 1):
        try:
            while True:
                keep.append(bytearray(n))
        except MemoryError:
            pass
    del keep[:8]
    return keep
keep = fill()
";
    for call in ["repr(x)", "str(x)"] {
        for mib in [8, 16, 32] {
            let src = format!("{fill}s = {call}\nkeep = None\nprint(s, calls)\n");
            let (p, out) = run_with(Limits::new().with_memory(mib << 20), &src);
            assert!(
                matches!(p, Progress::Complete(_)),
                "{call}, {mib} MiB: {p:?}"
            );
            assert_eq!(out, "[C] 1\n", "{call}, {mib} MiB");
        }
    }
}

/// A caught `MemoryError` leaves nothing behind that stops the next
/// allocation's retry: after six 12 MB blocks raise and `y = None` drops
/// the first ones, four more fit, as in Python 3.14. On ce3c049b the
/// second comprehension raised (the semantics review's `after_caught_memoryerror.py`, at 50 MB and
/// 256 MiB [M]); b37125bc closed it.
#[test]
fn a_caught_memory_error_leaves_the_next_retry_alone() {
    let src = "\
N = 12_000_000
try:
    y = [bytearray(N) for _ in range(6)]
except MemoryError:
    print('caught')
y = None
z = [bytearray(N) for _ in range(4)]
print('ok')
";
    let (p, out) = run_with(Limits::new().with_memory(64 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?}\n{out}");
    assert_eq!(out, "caught\nok\n");
}

/// A fill that raised `MemoryError` and was dropped in its handler is free
/// (AC1): the interrupted statement's temporaries held it, and a
/// collection clears every register above the handler's live top. Before,
/// a fill at module level stayed in the nested call's argument register,
/// and no collection freed it: a second fill by another statement got 0 of
/// the 39,826 lists that fit after no first fill, and 32,768 of 262,144
/// dicts [M, c357735]. It must get about as far as after no first fill.
#[test]
fn a_dropped_fill_is_free_after_its_memory_error() {
    let second = |fill: &str, again: &str, mib: u64| {
        let src = format!(
            "x = []\ntry:\n    while True:\n        {fill}\nexcept MemoryError:\n    x = None\n\
             y = []\ntry:\n    while True:\n        {again}\nexcept MemoryError:\n    \
             n = len(y)\n    y = None\nprint(n)\n"
        );
        let (p, out) = run_with(Limits::new().with_memory(mib << 20), &src);
        assert!(matches!(p, Progress::Complete(_)), "{fill}: {p:?}");
        out.trim().parse::<u64>().expect("a count")
    };
    for (fill, again, mib) in [
        ("x.append([len(x)] * 40)", "y.append([0] * 40)", 16),
        (
            "x.append({'id': len(x), 'name': 'n' + str(len(x))})",
            "y.append({'id': 0, 'name': 'n'})",
            20,
        ),
    ] {
        let alone = second("raise MemoryError", again, mib);
        let n = second(fill, again, mib);
        assert!(n * 10 >= alone * 9, "{fill}: {n} of {alone}");
    }
}

/// Runs `cells` in order on one session under `limits`; each cell's
/// progress and output.
fn run_cells(limits: Limits, cells: &[&str]) -> Vec<(Progress, String)> {
    let engine = Engine::new(EngineConfig::new().with_limits(limits));
    let mut session = Session::new(&engine).expect("session");
    let out = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&out);
    session.set_output(Box::new(move |s: &str| {
        sink.lock().expect("output lock").push_str(s);
    }));
    cells
        .iter()
        .map(|src| {
            let code = engine.compile(src, "test.py").expect("compiles");
            let progress = session.start(&code);
            let text = core::mem::take(&mut *out.lock().expect("output lock"));
            (progress, text)
        })
        .collect()
}

/// Loop futures kept in globals keep their done callbacks after their cell
/// ends; settling them in a later cell queues those callbacks. That queue
/// growth was never reserved (cell end forgets the callbacks' slots), so
/// near the memory limit the next task switch found the execution charge
/// past the limit and lost the main task: `SystemError: micro-monty: no
/// task can run`, every callback dropped [M, fe8b1c2]. Settling now
/// reserves the room first, or raises `MemoryError` and leaves the future
/// pending, also for a future of the settling cell whose reserved room the
/// stale callbacks took; the session goes on, and a later cell settles
/// what is left and runs every callback of it. Cell 2 collects after it
/// drops its fill: what follows (the `print`) needs room, and without the
/// collection it is on an edge of the limit that moves with the base.
#[test]
fn stale_done_callbacks_settled_near_the_memory_limit_raise_memory_error() {
    let cells = run_cells(
        Limits::new().with_memory(4 << 20),
        &[
            "import asyncio\nawait asyncio.sleep(0)\nran = 0\nlive = 0\n\
             def cb(x):\n    global ran\n    ran += 1\n\
             def inc(x):\n    global live\n    live += 1\n\
             fs = [asyncio.get_running_loop().create_future() for _ in range(100)]\n\
             for f in fs:\n    for _ in range(200):\n        f.add_done_callback(cb)\n",
            "import asyncio\nimport gc\nh = asyncio.get_running_loop().create_future()\n\
             for _ in range(300):\n    h.add_done_callback(inc)\n\
             pad = []\ntry:\n    while True:\n        pad.append(bytearray(4096))\n\
             except MemoryError:\n    del pad[-2:]\n\
             n = 0\ntry:\n    for f in fs:\n        f.set_result(1)\n        n += 1\n\
             except MemoryError:\n    pass\n\
             try:\n    h.set_result(1)\nexcept MemoryError:\n    pass\n\
             pad = None\ngc.collect()\ntry:\n    await asyncio.sleep(0)\nexcept MemoryError:\n    pass\nprint(n, h.done())\n",
            "import asyncio\nran = live = 0\nleft = [f for f in fs + [h] if not f.done()]\n\
             for f in left:\n    f.set_result(1)\n\
             await asyncio.sleep(0)\nprint(len(left) - (h in left), h in left, ran, live)\n",
        ],
    );
    let (p, out) = &cells[1];
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    let n: u64 = out
        .split_whitespace()
        .next()
        .and_then(|w| w.parse().ok())
        .expect("n");
    assert!(n < 100, "the limit stopped no settle: {out}");
    let (p, out) = &cells[2];
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    let got: Vec<&str> = out.split_whitespace().collect();
    let [stale, h_left, ran, live] = got[..] else {
        panic!("{out}")
    };
    assert_eq!(stale, (100 - n).to_string(), "{out}");
    let stale: u64 = stale.parse().expect("int");
    assert_eq!(ran, (stale * 200).to_string(), "{out}");
    assert_eq!(live, if h_left == "True" { "300" } else { "0" }, "{out}");
}

/// The loop's queue entries with no room to start: done callbacks reserved
/// as they were queued, `call_soon` entries, a timer and tasks not yet
/// started, behind a heap filled to `{fill}`'s 600,000 free bytes (room for
/// the setup at any limit) and the rest eaten by the done callbacks. With
/// `{spare}` freed after the fill, a failed start's collection frees it and
/// the callbacks' garbage, so every start succeeds and the first `await`
/// runs the whole queue; without it the collection frees nothing and every
/// `await` raises `MemoryError` (the start rule: requeue, collect once,
/// raise at the main task) until `pad = None`. Every accepted entry runs.
/// On fe8b1c2 and f2ff43c the awaits returned normally and every entry was
/// dropped [M].
const START_RULE_CELL: &str = "\
import asyncio
import gc
await asyncio.sleep(0)
loop = asyncio.get_running_loop()
ran = soon = timer = started = queued = errors = k = 0
first = -1
def cb(*a):
    global ran
    ran += 1
def on_soon():
    global soon
    soon += 1
def on_timer():
    global timer
    timer += 1
async def work():
    global started
    started += 1
d = loop.create_future()
d.set_result(0)
{fill}for _ in range(20):
    loop.call_soon(on_soon)
loop.call_later(0.01, on_timer)
tasks = [asyncio.create_task(work()) for _ in range(20)]
# Nothing below allocates until `pad = None`: the sleeps are made first.
sleeps = [asyncio.sleep(0) for _ in range({sleeps})]
spare = bytearray({spare})
try:
    while queued < 300000:
        d.add_done_callback(cb)
        queued += 1
except MemoryError:
    pass
spare = None
while k < {spins}:
    try:
        await sleeps[k]
    except MemoryError:
        errors += 1
    if k == 0:
        first = ran
    k += 1
pad = None
await asyncio.sleep(0.05)
for _ in range(3):
    await asyncio.sleep(0)
print(queued, ran, soon, timer, started, errors, first)
";

fn start_rule_cell(spins: &str, sleeps: u64, spare: u64) -> String {
    START_RULE_CELL
        .replace("{fill}", &LEAVE_FREE.replace("{free}", "600_000"))
        .replace("{sleeps}", &sleeps.to_string())
        .replace("{spins}", spins)
        .replace("{spare}", &spare.to_string())
}

/// `(queued, ran, soon, timer, started, errors, first)`: `first` is what
/// had run when the first `await` returned or raised.
fn start_rule_outcome(out: &str) -> [u64; 7] {
    let n: Vec<u64> = out
        .split_whitespace()
        .map(|w| w.parse().expect("int"))
        .collect();
    n.try_into().unwrap_or_else(|_| panic!("{out}"))
}

/// Runs `src` under a memory limit of `limit` bytes: its progress, output
/// and fuel.
fn run_fueled(limit: u64, src: &str) -> (Progress, String, u64) {
    let engine = Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(limit)));
    let mut session = Session::new(&engine).expect("session");
    let out = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&out);
    session.set_output(Box::new(move |s: &str| {
        sink.lock().expect("lock").push_str(s);
    }));
    session.set_fuel_total(Some(u64::MAX / 2));
    let p = session.start(&engine.compile(src, "t.py").expect("compiles"));
    let fuel = u64::MAX / 2 - session.fuel_total().expect("a total");
    let out = out.lock().expect("lock").clone();
    (p, out, fuel)
}

/// The start rule across limits, spin counts and spare room, each run in
/// one of its two regimes, wherever the edge between them falls: every
/// start succeeds after the collection it waits for (no `await` raises, and
/// the first runs the whole queue, each extra turn costing no collection),
/// or none does (every `await` raises, nothing runs before `pad = None`,
/// and each turn pays a collection: a unit per 64 bytes of the limit).
/// Either way the cell completes and every accepted entry runs. On 8194867
/// 6 of 95 spin counts at 6 MiB of the cell before it ended in an uncaught
/// `MemoryError`: `asyncio.sleep(0)` after `pad = None` found its memory
/// not yet collected, and the call did not wait for a collection [M].
#[test]
fn queue_entries_with_no_room_to_start_run_once_memory_is_freed() {
    let mut regimes = [false; 2];
    for limit in (16..=32).map(|q| q << 18) {
        let charge = limit / 64;
        for spare in [0, 200_000] {
            let mut outcomes = Vec::new();
            for spins in [4, 40] {
                // Hold preallocation and source size fixed so only the awaits differ.
                let (p, out, fuel) =
                    run_fueled(limit, &start_rule_cell(&format!("{spins:2}"), 40, spare));
                let at = format!("{limit} B, spare {spare}, {spins} spins: {p:?} {out}");
                assert!(matches!(p, Progress::Complete(_)), "{at}");
                let [queued, ran, soon, timer, started, errors, first] = start_rule_outcome(&out);
                assert!(queued > 0, "{at}");
                assert_eq!((ran, soon, timer, started), (queued, 20, 1, 20), "{at}");
                if errors == 0 {
                    assert_eq!(first, queued, "{at}");
                } else {
                    assert_eq!((errors, first), (spins, 0), "{at}");
                    assert!(fuel >= spins * charge, "{at}: fuel {fuel}");
                }
                regimes[usize::from(errors == 0)] = true;
                outcomes.push((errors, queued, fuel));
            }
            if let [(0, queued_a, a), (0, queued_b, b)] = outcomes[..] {
                assert_eq!(queued_a, queued_b, "{limit} B, spare {spare}: callbacks");
                assert!(
                    b.checked_sub(a).is_some_and(|extra| extra < charge),
                    "{limit} B, spare {spare}: fuel {a} {b}"
                );
            }
        }
    }
    assert_eq!(regimes, [true, true]);
}

/// A guest that catches the `MemoryError` and awaits again without freeing
/// memory loops: each turn fails, is charged for the collection its failed
/// start waited for (a unit per 64 bytes of the limit), and ends at the
/// next start's failure, so a fuel budget stops it. The entry first in the
/// queue is a `call_soon` of a method with 100,000 arguments, whose start
/// needs about 800 KB where at most `free` bytes are left, which no
/// collection can give back: every turn fails, at every `free`. Once the
/// program drops its fill, the next `await` runs it.
#[test]
fn awaiting_again_without_freeing_memory_is_charged_each_turn() {
    let cell = |free: u64, spins: u64| {
        format!(
            "\
import asyncio
import gc
class O:
    def m(self, *a):
        global big
        big = len(a)
o = O()
big = errors = k = 0
asyncio.get_running_loop().call_soon(o.m, *range(100_000))
{}sleeps = [asyncio.sleep(0) for _ in range({spins})]
while k < {spins}:
    try:
        await sleeps[k]
    except MemoryError:
        errors += 1
    k += 1
pad = None
await asyncio.sleep(0)
print(errors, big)
",
            LEAVE_FREE.replace("{free}", &free.to_string())
        )
    };
    let limit = 6 << 20;
    for free in [150_000, 300_000, 500_000] {
        let mut fuel = [0; 2];
        for (i, spins) in [4, 40].into_iter().enumerate() {
            let (p, out, f) = run_fueled(limit, &cell(free, spins));
            assert!(matches!(p, Progress::Complete(_)), "{free}: {p:?} {out}");
            assert_eq!(out, format!("{spins} 100000\n"), "free {free}");
            fuel[i] = f;
        }
        // 36 more failed turns, each paying at least a collection.
        assert!(
            fuel[1] - fuel[0] >= 36 * (limit / 64),
            "free {free}: {fuel:?}"
        );
    }
}

/// The asyncio calls a guest makes to await, queue and settle again, after
/// it dropped a fill that left no room (no `gc.collect()`): each waits for
/// the collection that frees the fill and runs again, as `list.append`
/// does. On 8194867 `asyncio.sleep(0)` raised `MemoryError` there, beside
/// the dropped fill [M].
#[test]
fn asyncio_calls_after_dropping_a_fill_wait_for_its_collection() {
    let src = "\
import asyncio
loop = asyncio.get_running_loop()
got = []
def seen(f):
    got.append(f.result())
for round in range(3):
    pad = []
    cur = []
    try:
        while True:
            cur.append([0])
            if len(cur) == 512:
                pad.append(cur)
                cur = []
    except MemoryError:
        pass
    pad = cur = None
    await asyncio.sleep(0)
    f = loop.create_future()
    f.add_done_callback(seen)
    f.set_result(round)
    await f
    await asyncio.sleep(0)
print(got)
";
    for mib in [4, 6, 8] {
        let (p, out) = run_with(Limits::new().with_memory(mib << 20), src);
        assert!(matches!(p, Progress::Complete(_)), "{mib} MiB: {p:?} {out}");
        assert_eq!(out, "[0, 1, 2]\n", "{mib} MiB");
    }
}

/// The start rule parked at every fuel slice, and snapshotted and restored
/// at every park, also while the scheduler waits for a start's collection
/// (`LOOP_START_WAIT`): every accepted entry runs. (A restore gives the
/// run queue and the VM's tables their length as capacity, which can move
/// a start's edge: docs/spec.md §5.1 clause 4.)
#[test]
fn the_start_rule_survives_a_restore_at_every_park() {
    let src = start_rule_cell("4", 4, 0);
    let engine = Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(6 << 20)));
    let code = engine.compile(&src, "t.py").expect("compiles");
    for restore in [false, true] {
        let out = Arc::new(Mutex::new(String::new()));
        let attach = |s: &mut Session| {
            let sink = Arc::clone(&out);
            s.set_output(Box::new(move |t: &str| {
                sink.lock().expect("lock").push_str(t);
            }));
        };
        let mut session = Session::new(&engine).expect("session");
        attach(&mut session);
        session.set_fuel(Some(997));
        let mut p = session.start(&code);
        let mut parks = 0;
        while p
            == (Progress::Parked {
                reason: ParkReason::Fuel,
            })
        {
            parks += 1;
            if restore {
                let image = session.snapshot().expect("snapshot");
                drop(session);
                session = engine.restore(&image).expect("restore");
                attach(&mut session);
            }
            session.set_fuel(Some(997));
            p = session.resume(Resume::Continue).expect("resumes");
        }
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
        assert!(parks > 50, "{parks}");
        let out = out.lock().expect("lock").clone();
        let [queued, ran, soon, timer, started, errors, _] = start_rule_outcome(&out);
        assert_eq!(
            (ran, soon, timer, started),
            (queued, 20, 1, 20),
            "restore {restore}: {out}"
        );
        assert!(errors > 0, "restore {restore}: {out}");
    }
}

/// `SystemExit` raised by a callback of a top-level-await cell (no limit)
/// leaves `_aio_callback` uncaught: it reaches the cell at its `await`, as
/// it ends python3.14's loop. It was lost before [M, reviewer].
#[test]
fn system_exit_from_a_callback_reaches_a_top_level_cell() {
    let (p, out) = run_with(
        Limits::new(),
        "import asyncio\nloop = asyncio.get_running_loop()\n\
         def stop():\n    raise SystemExit(3)\n\
         loop.call_soon(stop)\ntry:\n    await asyncio.sleep(0)\n\
         except SystemExit as e:\n    print('cell got SystemExit', e.code)\n",
    );
    assert!(matches!(p, Progress::Complete(_)), "{p:?}");
    assert_eq!(out, "cell got SystemExit 3\n");
}

/// Memory sized by a probe at 64 KiB, leaving about `free` bytes: margins
/// far above the accounting's own drift between runs.
const LEAVE_FREE: &str = "\
lo, hi = 0, 16 << 20
while hi - lo > 65536:
    mid = (lo + hi) // 2
    try:
        b = bytearray(mid)
        lo = mid
    except MemoryError:
        hi = mid
    b = None
gc.collect()
pad = bytearray(lo - {free})
";

/// A cell whose start is refused for memory (120 KB of source and its code
/// do not fit beside a global that fills the heap) ends the cell before
/// it, which was parked inside `asyncio.run` with a tracked async
/// generator: the run of a later cell does not close that generator, with
/// the session restored from an image of the park too
/// (`Vm::asyncgens_listed` is not in an image). The refusal is the load's:
/// a start that fails later, with no room for the cell's registers
/// (`Vm::run`), was not reached at any fill, as the code needs more room
/// than its registers.
#[test]
fn a_failed_start_drops_the_async_generators_of_the_cell_it_ends() {
    // The memory is a global's, so ending the parked cell frees none of it.
    let fill = LEAVE_FREE.replace("{free}", "300_000");
    let first = format!(
        "import asyncio\nimport gc\nasync def gen():\n    try:\n        yield 1\n        yield 2\n    \
         finally:\n        print('finally of gen')\nasync def warm():\n    await asyncio.sleep(0)\n\
         async def main():\n    async for x in gen():\n        break\n    print('filled')\n    \
         while True:\n        await asyncio.sleep(0)\nasyncio.run(warm())\n{fill}asyncio.run(main())\n"
    );
    let big = format!("x = max({}0)\n", "0,".repeat(59_999));
    let later =
        "import asyncio\nasync def other():\n    print('other runs')\nasyncio.run(other())\n";
    for restore in [false, true] {
        let engine =
            Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(8 << 20)));
        let sink = |s: &mut Session| {
            let out = Arc::new(Mutex::new(String::new()));
            let o = Arc::clone(&out);
            s.set_output(Box::new(move |t: &str| o.lock().expect("lock").push_str(t)));
            out
        };
        let mut session = Session::new(&engine).expect("session");
        let mut out = sink(&mut session);
        session.set_fuel(Some(200_000));
        let mut p = session.start(&engine.compile(&first, "a.py").expect("compiles"));
        while !out.lock().expect("lock").contains("filled") {
            assert!(matches!(p, Progress::Parked { .. }), "{p:?}");
            session.set_fuel(Some(200_000));
            p = session.resume(Resume::Continue).expect("resumes");
        }
        assert!(matches!(p, Progress::Parked { .. }), "{p:?}");
        if restore {
            let image = session.snapshot().expect("snapshot");
            session = engine.restore(&image).expect("restores");
            out = sink(&mut session);
        }
        session.set_fuel(None);
        let p = session.start(&engine.compile(&big, "b.py").expect("compiles"));
        let Progress::Error(e) = p else {
            panic!("restore {restore}: {p:?}")
        };
        assert!(e.traceback.contains("MemoryError"), "{}", e.traceback);
        out.lock().expect("lock").clear();
        let p = session.start(&engine.compile(later, "c.py").expect("compiles"));
        assert!(
            matches!(p, Progress::Complete(_)),
            "restore {restore}: {p:?}"
        );
        assert_eq!(
            *out.lock().expect("lock"),
            "other runs\n",
            "restore {restore}"
        );
    }
}

/// A callable that is not a Python function or a method of one (a
/// `functools.partial`, an object with a Python `__call__`) is called by
/// `_aio_callback` when its slot runs, so that call is its run: no room
/// for its 100,000 arguments there is the callback's error, reported,
/// never an entry used up unseen. Ran plus reported plus still queued is
/// what was registered.
#[test]
fn a_callable_with_no_room_at_its_call_is_reported() {
    let src = format!(
        "\
import asyncio
import contextlib
import functools
import gc
import io
ran = []
def f(*a):
    ran.append(len(a))
class C:
    def __call__(self, *a):
        ran.append(len(a))
loop = asyncio.get_running_loop()
loop.call_soon(functools.partial(f), *range(100_000))
loop.call_soon(C(), *range(100_000))
{}err = io.StringIO()
with contextlib.redirect_stderr(err):
    await asyncio.sleep(0)
pad = None
gc.collect()
await asyncio.sleep(0)
text = err.getvalue()
print(len(ran), text.count('Exception in callback'), text.count('\\nMemoryError'))
",
        LEAVE_FREE.replace("{free}", "300_000")
    );
    let (p, out) = run_with(Limits::new().with_memory(8 << 20), &src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(out, "0 2 2\n");
}

/// A handle the program changed: its callback's error is reported and the
/// loop goes on. `_args` replaced by a non-sequence is a `TypeError`, and a
/// deleted `_cancelled` an `AttributeError` (python3.14's loop raises it
/// out of `run_once`), as 462adb7 reported both; neither is skipped unseen.
#[test]
fn a_changed_handle_reports_its_error() {
    let src = "\
import asyncio
import contextlib
import io
loop = asyncio.get_running_loop()
def f(*a):
    print('f', a)
h = loop.call_soon(f, 1); h._args = 5
h2 = loop.call_soon(f, 1); h2._args = [7, 8]
h3 = loop.call_soon(f, 1); del h3._cancelled
h4 = loop.call_soon(f, 1); h4._ctx = 5
err = io.StringIO()
with contextlib.redirect_stderr(err):
    await asyncio.sleep(0)
text = err.getvalue()
print(text.count('Exception in callback'), text.count('TypeError: '), 'AttributeError: ' in text,
      'TypeError: a context dict is required' in text)
";
    let (p, out) = run_with(Limits::new(), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(out, "f (7, 8)\n3 2 True True\n");
}

/// A callback that raises while its report fails (`sys.stderr.write`
/// raising, `sys.stderr` set to `None`): the report's own exception is
/// dropped, as python3.14's `call_exception_handler` drops it, and the await
/// returns (no limit). Only `MemoryError`, `SystemExit` and
/// `KeyboardInterrupt` leave a callback's slot for the main task's await;
/// ee7edb6 raised the report's `OSError` or `AttributeError` there [M,
/// reviewer].
#[test]
fn a_callback_whose_report_fails_leaves_the_await_alone() {
    let src = "\
import asyncio
import sys
class Bad:
    def write(self, s):
        raise OSError('no stderr')
def boom():
    raise ValueError('cb')
loop = asyncio.get_running_loop()
for mode in ('raise', 'none', 'done'):
    old = sys.stderr
    sys.stderr = None if mode == 'none' else Bad()
    if mode == 'done':
        f = loop.create_future()
        f.add_done_callback(lambda f: boom())
        f.set_result(1)
    else:
        loop.call_soon(boom)
    try:
        await asyncio.sleep(0)
        await asyncio.sleep(0)
        r = 'returned'
    except BaseException as e:
        r = type(e).__name__
    sys.stderr = old
    print(mode, r)
";
    let (p, out) = run_with(Limits::new(), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(out, "raise returned\nnone returned\ndone returned\n");
}

/// A callback that raises, whose callable's name cannot be read (a
/// `__getattr__` that raises, a `repr` that raises): its report names the
/// callable's type and is written, where f6c4745 wrote nothing and main
/// reported the failure of `Handle._run` [M, reviewer].
#[test]
fn a_callback_whose_name_cannot_be_read_is_reported() {
    let src = "\
import asyncio
import contextlib
import io
class Q:
    def __getattr__(self, k):
        raise RuntimeError(k)
    def __call__(self):
        raise ValueError('cb')
class R:
    def __repr__(self):
        raise RuntimeError('repr')
    def __call__(self):
        raise ValueError('cb')
loop = asyncio.get_running_loop()
err = io.StringIO()
with contextlib.redirect_stderr(err):
    loop.call_soon(Q())
    loop.call_soon(R())
    await asyncio.sleep(0)
text = err.getvalue()
print(text.count('Exception in callback Q()'), text.count('Exception in callback R()'),
      text.count('ValueError: cb'))
";
    let (p, out) = run_with(Limits::new(), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(out, "1 1 2\n");
}

/// Timers accepted before memory fills: their internal tasks take their
/// first step with the heap full. That step allocates nothing (the
/// deadline is made as the timer is accepted), so every timer stays
/// queued and fires once memory is freed. On ee7edb6 the step computed
/// the delay and made the deadline, failed, and the timer was lost with a
/// `MemoryError` at an await (here 1 to 4 of 50 at each slack [M]).
#[test]
fn timers_accepted_before_memory_fills_fire_after_it_is_freed() {
    let cell = "\
import asyncio
await asyncio.sleep(0)
loop = asyncio.get_running_loop()
fired = 0
def on_timer():
    global fired
    fired += 1
for _ in range(50):
    loop.call_later(0.01, on_timer)
sleeps = [asyncio.sleep(0) for _ in range(6)]
errors = 0
k = 0
pad = []
try:
    while True:
        pad.append([k])
except MemoryError:
    pass
while k < {slack}:
    pad.pop()
    k += 1
k = 0
while k < 6:
    try:
        await sleeps[k]
    except MemoryError:
        errors += 1
    k += 1
pad = None
for _ in range(3):
    try:
        await asyncio.sleep(1)
    except MemoryError:
        errors += 1
print(fired, errors)
";
    // At slack 0 one `MemoryError` comes after every timer fired: the
    // call `asyncio.sleep(1)` allocates its awaitable beside garbage not
    // yet collected, as on 2921712 [M]. It is caught; what is checked is
    // that no timer is lost.
    for slack in [0, 8, 64, 256] {
        let src = cell.replace("{slack}", &slack.to_string());
        let (p, out) = run_with(Limits::new().with_memory(4 << 20), &src);
        assert!(
            matches!(p, Progress::Complete(_)),
            "slack {slack}: {p:?} {out}"
        );
        assert!(out.starts_with("50 "), "slack {slack}: {out}");
    }
}

/// `input()` exists and says what to do instead: there is no stdin, so it
/// raises the `EOFError` of a stdin at its end, with a text a model
/// can act on, where a `NameError` only said the name was missing.
#[test]
fn input_says_there_is_no_stdin() {
    let src = "\
try:
    input('name? ')
except EOFError as e:
    print(e)
";
    let (p, out) = run_with(Limits::new(), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(
        out,
        "name? input(): there is no stdin in this sandbox; put the value in the code or get \
         it from a tool\n"
    );
}

/// A run does not hold an abandoned async generator that has nothing to
/// run when closed: 300 pages of an 80 KiB list each, every generator left
/// after its first row, fit 8 MiB as they did before the run closed the
/// generators it leaves (it held all of them to its end: `MemoryError`).
#[test]
fn a_run_does_not_hold_abandoned_async_generators_with_nothing_to_close() {
    let src = "\
import asyncio
async def rows(page):
    data = [page] * 10_000
    for r in data:
        yield r
async def first_row(page):
    async for r in rows(page):
        return r
async def main():
    total = 0
    for page in range(300):
        total += await first_row(page)
    return total
print(asyncio.run(main()))
";
    let (p, out) = run_with(Limits::new().with_memory(8 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(out, "44850\n");
}

/// `Semaphore.release()` with no room to wake its waiter raises
/// `MemoryError` and changes nothing: the permit it added is taken back,
/// so the release a guest retries once memory is freed hands over one
/// permit, not two. Before, the failed call kept its permit and the retry
/// left `_value` at 1 beside the woken waiter.
#[test]
fn a_semaphore_release_that_fails_adds_no_permit() {
    let src = "\
import asyncio
import gc
sem = asyncio.Semaphore(0)
got = []
async def waiter():
    await sem.acquire()
    got.append('acquired')
t = asyncio.create_task(waiter())
await asyncio.sleep(0)
failed = 0
pad = []
k = 0
try:
    while True:
        pad.append([k])
except MemoryError:
    pass
while k < 64:
    try:
        sem.release()
        break
    except MemoryError:
        failed += 1
        pad.pop()
    k += 1
value = sem._value
pad = None
gc.collect()
await t
print(failed > 0, value, got, sem._value, sem.locked())
";
    let (p, out) = run_with(Limits::new().with_memory(4 << 20), src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(out, "True 0 ['acquired'] 0 True\n");
}

/// `MemoryError` raised at the main task's `await` inside a primitive just
/// after it was handed what it waited for (the start rule's raise at main:
/// a `call_soon` of 100,000 arguments queued ahead of its wakeup, with no
/// room to start): the item, notification, permit or lock goes to the next
/// waiter, as python3.14's code passes them on after a cancellation.
#[test]
fn memory_error_at_a_primitives_await_passes_its_wakeup_on() {
    let src = format!(
        "\
import asyncio
import gc
class O:
    def m(self, *a):
        log.append('big ran')
o = O()
log = []
q = asyncio.Queue()
cond = asyncio.Condition()
sem = asyncio.Semaphore(0)
lock = asyncio.Lock()
async def second(kind):
    if kind == 'queue':
        log.append(('second got', await q.get()))
    elif kind == 'condition':
        async with cond:
            await cond.wait()
            log.append('second notified')
    elif kind == 'semaphore':
        await sem.acquire()
        log.append('second acquired')
    else:
        async with lock:
            log.append('second locked')
async def hand(kind):
    if kind == 'queue':
        q.put_nowait(1)
    elif kind == 'condition':
        async with cond:
            cond.notify(1)
    elif kind == 'semaphore':
        sem.release()
    else:
        lock.release()
async def first(kind):
    if kind == 'queue':
        log.append(('main got', await q.get()))
    elif kind == 'condition':
        async with cond:
            await cond.wait()
            log.append('main notified')
    elif kind == 'semaphore':
        await sem.acquire()
        log.append('main acquired')
    else:
        await lock.acquire()
        log.append('main locked')
loop = asyncio.get_running_loop()
async def one(kind):
    if kind == 'lock':
        await lock.acquire()
    tasks = [asyncio.create_task(second(kind)), asyncio.create_task(hand(kind))]
    loop.call_soon(o.m, *range(100_000))
{}    try:
        await first(kind)
    except MemoryError:
        log.append('MemoryError at main')
    pad = None
    gc.collect()
    for _ in range(4):
        await asyncio.sleep(0)
    print(kind, log, q.qsize(), cond.locked(), sem._value, lock.locked())
    log.clear()
for kind in ['queue', 'condition', 'semaphore', 'lock']:
    await one(kind)
",
        LEAVE_FREE
            .replace("{free}", "300_000")
            .lines()
            .fold(String::new(), |mut s, l| {
                s.push_str("    ");
                s.push_str(l);
                s.push('\n');
                s
            })
    );
    let (p, out) = run_with(Limits::new().with_memory(8 << 20), &src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(
        out,
        "queue ['MemoryError at main', 'big ran', ('second got', 1)] 0 False 0 False\n\
         condition ['MemoryError at main', 'big ran', 'second notified'] 0 False 0 False\n\
         semaphore ['MemoryError at main', 'big ran', 'second acquired'] 0 False 0 False\n\
         lock ['MemoryError at main', 'big ran', 'second locked'] 0 False 0 False\n"
    );
}

/// A long cancel (`nstep::op::CANCEL`) whose turn between its passes has
/// no room beside a dropped fill: 40,000 loop futures of an earlier cell
/// (whose end released the queue's capacity), each with a done callback
/// whose room the turn reserves, and about 200 KB free of 16 MiB. The
/// first pass has changed nothing, so its step waits for the collection
/// that frees the fill and runs again (`Vm::oom_retry`), as a cancel in
/// one step does: the cancel returns `True` and every callback runs. With
/// the fill kept, it raises `MemoryError` with nothing cancelled, and
/// succeeds once the fill is dropped.
#[test]
fn a_long_cancel_with_no_room_at_its_turn_waits_for_a_collection() {
    let first = "\
import asyncio
await asyncio.sleep(0)
loop = asyncio.get_running_loop()
fs = [loop.create_future() for _ in range(40_000)]
seen = []
def cb(f):
    seen.append(f.cancelled())
for f in fs:
    f.add_done_callback(cb)
";
    let fill = LEAVE_FREE.replace("{free}", "200_000");
    let dropped = format!(
        "\
import asyncio
import gc
g = asyncio.gather(*fs)
{fill}pad = None
r = g.cancel()
await asyncio.sleep(0)
print(r, sum(f.cancelled() for f in fs), len(seen), all(seen))
"
    );
    let kept = format!(
        "\
import asyncio
import gc
g = asyncio.gather(*fs)
{fill}try:
    r = g.cancel()
except MemoryError:
    r = 'MemoryError'
state = (r, sum(f.done() for f in fs), g.done(), len(seen))
pad = None
r = g.cancel()
await asyncio.sleep(0)
print(state, r, sum(f.cancelled() for f in fs), len(seen), all(seen))
"
    );
    let limits = || Limits::new().with_memory(16 << 20);
    let runs = run_cells(limits(), &[first, &dropped]);
    assert!(matches!(runs[0].0, Progress::Complete(_)), "{runs:?}");
    let (p, out) = &runs[1];
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(out, "True 40000 40000 True\n");
    let runs = run_cells(limits(), &[first, &kept]);
    let (p, out) = &runs[1];
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(out, "('MemoryError', 0, False, 0) True 40000 40000 True\n");
}

/// A cancel whose root is an `asyncio.sleep()`, long because its settle
/// looks at every blocked task (262,200 of them: past a step's work): the
/// scheduler's, for a task that blocks on the sleep with a cancel pending,
/// and the program's, called on the sleep itself. Both go on in steps
/// from a state whose root is the sleep; refused as a root, the first
/// raised `SystemError` at the main task and the second at the call
/// [M, reviewer, 16040b7].
#[test]
fn a_long_cancel_rooted_at_a_sleep_ends_as_a_short_one() {
    let src = "\
import asyncio
await asyncio.sleep(0)
ts = [asyncio.ensure_future(asyncio.sleep(1000)) for _ in range(262_200)]
await asyncio.sleep(0)
async def blocks():
    me.cancel('pending')
    try:
        await asyncio.sleep(5)
    except asyncio.CancelledError as e:
        return 'cancelled at the sleep', e.args
me = asyncio.create_task(blocks())
print(await me)
s = asyncio.sleep(1000)
t = asyncio.create_task(s)
await asyncio.sleep(0)
print(asyncio.Task.cancel(s, 'm'))
try:
    await t
except asyncio.CancelledError as e:
    print(t.cancelled(), e.args, sum(x.done() for x in ts))
";
    let (p, out) = run(src);
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(
        out,
        "('cancelled at the sleep', ('pending',))\nTrue\nTrue ('m',) 0\n"
    );
}

/// The tree of [`a_cancel_long_by_a_tasks_waiters_is_the_same_parked_and_restored`]:
/// a task with 600 done callbacks that a gather names 400 times.
const WAITERS_TREE: &str = "\
import asyncio
def cb(f):
    pass
async def w():
    await asyncio.sleep(1000)
async def holder(g):
    await g
def tree():
    u = asyncio.create_task(w())
    for _ in range(600):
        u.add_done_callback(cb)
    return u, asyncio.gather(*[u] * 400)
";

/// A cancel of that tree under each caller, with what it prints: the
/// program's `cancel()`, the scheduler's for a task that blocks with a
/// cancel pending, and the one for a `SystemExit` that leaves the run.
const WAITERS_CANCELS: [(&str, &str); 3] = [
    (
        "\
async def main():
    u, g = tree()
    t = asyncio.create_task(holder(g))
    await asyncio.sleep(0)
    print(t.cancel('m'))
    try:
        await t
    except asyncio.CancelledError as e:
        print('call', e.args, u.cancelled(), g.cancelled())
asyncio.run(main())
",
        "True\ncall ('m',) True False\n",
    ),
    (
        "\
async def blocks(t):
    asyncio.current_task().cancel('p')
    try:
        await t
    except asyncio.CancelledError as e:
        return 'blocked', e.args
async def main():
    u, g = tree()
    t = asyncio.create_task(holder(g))
    await asyncio.sleep(0)
    print(await asyncio.create_task(blocks(t)), t.cancelled(), u.cancelled())
asyncio.run(main())
",
        "('blocked', ('p',)) True True\n",
    ),
    (
        "\
async def leave():
    raise SystemExit('lv')
async def main():
    u, g = tree()
    t = asyncio.create_task(holder(g))
    await asyncio.sleep(0)
    asyncio.create_task(leave())
    try:
        await t
    except asyncio.CancelledError as e:
        print('main', e.args, t.cancelled(), u.cancelling())
        raise
try:
    asyncio.run(main())
except SystemExit as e:
    print('exit', e.code)
",
        "main () True 400\nexit lv\n",
    ),
];

/// How a run parks: not at all, at every 7 fuel units, or at every
/// safepoint (a deadline always past).
#[derive(Clone, Copy, Debug)]
enum Parks {
    None,
    Fuel,
    Deadline,
}

/// Runs `src`, snapshotted and restored at every park: its output, fuel
/// and parks.
fn run_restored_at(engine: &Engine, src: &str, parks: Parks) -> (String, u64, usize) {
    let code = engine.compile(src, "t.py").expect("compiles");
    let out = Arc::new(Mutex::new(String::new()));
    let attach = |s: &mut Session| {
        let sink = Arc::clone(&out);
        s.set_output(Box::new(move |t: &str| {
            sink.lock().expect("lock").push_str(t);
        }));
    };
    let arm = |s: &mut Session| match parks {
        Parks::None => {}
        Parks::Fuel => s.set_fuel(Some(7u64.max(s.fuel_wanted()))),
        Parks::Deadline => s.set_deadline(Some(std::time::Instant::now())),
    };
    let total = u64::MAX / 2;
    let mut session = Session::new(engine).expect("session");
    attach(&mut session);
    session.set_fuel_total(Some(total));
    arm(&mut session);
    let mut p = session.start(&code);
    let mut n = 0;
    while let Progress::Parked { .. } = p {
        n += 1;
        let image = session.snapshot().expect("snapshot");
        drop(session);
        session = engine.restore(&image).expect("restore");
        attach(&mut session);
        arm(&mut session);
        p = session.resume(Resume::Continue).expect("resumes");
    }
    assert!(matches!(p, Progress::Complete(_)), "{parks:?}: {p:?}");
    let fuel = total - session.fuel_total().expect("a total");
    let out = out.lock().expect("lock").clone();
    (out, fuel, n)
}

/// A cancel made long by the waiters of a task it reaches (600 done
/// callbacks on a task a gather names 400 times: `Vm::settle_work` counts
/// a task's waiters, which `Vm::set_must_cancel` reads at every visit),
/// rooted at a task under each caller: the program's `cancel()`, the
/// scheduler's for a task that blocks with a cancel pending, and the one
/// for a `SystemExit` that leaves the run. Parked at every safepoint and
/// at every 7 fuel units, snapshotted and restored at every park, each
/// prints what the plain run prints and charges its fuel.
#[test]
fn a_cancel_long_by_a_tasks_waiters_is_the_same_parked_and_restored() {
    let engine = Engine::new(EngineConfig::default());
    for (body, expected) in WAITERS_CANCELS {
        let src = format!("{WAITERS_TREE}{body}");
        let (out, fuel, _) = run_restored_at(&engine, &src, Parks::None);
        assert_eq!(out, expected);
        for parks in [Parks::Fuel, Parks::Deadline] {
            let (parked, parked_fuel, n) = run_restored_at(&engine, &src, parks);
            // A buffered append with room no longer forces a deadline
            // check while registering callbacks; only fuel slicing asks
            // for hundreds of stops in the setup.
            let minimum = if matches!(parks, Parks::Fuel) { 100 } else { 1 };
            assert!(n > minimum, "{parks:?}: {n} parks");
            assert_eq!(
                (parked.as_str(), parked_fuel),
                (expected, fuel),
                "{parks:?}"
            );
        }
    }
}

/// Own case 579 (cancels longer than a step) charges this fuel, run whole
/// or parked every 1,000 units: a long cancel's steps charge what its
/// first pass visits and `_steps`' calls, and a park moves neither.
#[test]
fn the_long_cancels_charge_the_same_fuel_whole_and_sliced() {
    // Includes eager construction of asyncio's package on first import.
    const FUEL: u64 = 3_550_840;
    let src = include_str!("../../../conformance/own/579_asyncio_cancel_long.py");
    let run = |slice: u64| {
        let engine = Engine::new(EngineConfig::default());
        let mut s = Session::new(&engine).expect("session");
        s.set_output(Box::new(|_: &str| {}));
        let total = u64::MAX / 2;
        s.set_fuel_total(Some(total));
        s.set_fuel(Some(slice));
        let mut p = s.start(&engine.compile(src, "579.py").expect("compiles"));
        while let Progress::Parked { .. } = p {
            s.set_fuel(Some(slice.max(s.fuel_wanted())));
            p = s.resume(Resume::Continue).expect("resumes");
        }
        assert!(matches!(p, Progress::Complete(_)), "{p:?}");
        total - s.fuel_total().expect("a total")
    };
    assert_eq!(run(u64::MAX / 4), FUEL);
    assert_eq!(run(1_000), FUEL);
}

/// A task's cancel that cannot be passed to the future it awaits for lack
/// of room (`block_current`): F, a loop future from an earlier cell (whose
/// end released the queue's capacity), has 60,000 done callbacks whose room
/// its settle must reserve, and about 900 KB are free. The task keeps its
/// cancel and is woken: it ends cancelled, as python3.14's `Task.__step`
/// ends one when `fut.cancel()` returns `False`. F stays pending and is
/// settled later, its other waiter gets the result and every callback runs.
#[test]
fn a_cancel_with_no_room_to_pass_on_cancels_the_task_and_leaves_the_future() {
    let fill = LEAVE_FREE.replace("{free}", "900_000");
    let second = format!(
        "\
import asyncio
import gc
other = []
async def other_waiter():
    other.append(await F)
async def victim():
    asyncio.current_task().cancel()
    await F
o = asyncio.create_task(other_waiter())
await asyncio.sleep(0)
t = asyncio.create_task(victim())
{fill}await asyncio.sleep(0)
await asyncio.sleep(0)
pad = None
gc.collect()
state = (t.done(), t.cancelled(), F.done())
F.set_result(5)
await asyncio.sleep(0)
await asyncio.sleep(0)
print(state, other, len(seen), set(seen))
"
    );
    let first = "\
import asyncio
await asyncio.sleep(0)
loop = asyncio.get_running_loop()
F = loop.create_future()
seen = []
def cb(f):
    seen.append(f.result())
for _ in range(60_000):
    F.add_done_callback(cb)
";
    let runs = run_cells(Limits::new().with_memory(8 << 20), &[first, &second]);
    assert!(matches!(runs[0].0, Progress::Complete(_)), "{runs:?}");
    let (p, out) = &runs[1];
    assert!(matches!(p, Progress::Complete(_)), "{p:?} {out}");
    assert_eq!(out, "(True, True, False) [5] 60000 {5}\n");
}

#[test]
fn js_syntax_and_name_hints_guide_models_without_altering_message() {
    let engine = Engine::new(EngineConfig::default());

    // JS syntax mistakes get a product-boundary hint in `rendered` only;
    // `message` stays CPython-exact.
    for (src, needle) in [
        ("const x = 1\n", "without 'const'/'let'/'var'"),
        ("let y = 2\n", "without 'const'/'let'/'var'"),
        ("var z = 3\n", "without 'const'/'let'/'var'"),
        ("function foo(a) { return a }\n", "with 'def' / 'async def'"),
        ("async function bar() {}\n", "with 'def' / 'async def'"),
        ("f = (x) => x + 1\n", "instead of '=>'"),
        ("if a === b:\n    pass\n", "instead of '===' / '!=='"),
        ("if a !== b:\n    pass\n", "instead of '===' / '!=='"),
        ("if a && b:\n    pass\n", "instead of '&&' / '||'"),
        ("if a || b:\n    pass\n", "instead of '&&' / '||'"),
        ("// js comment\nx = 1\n", "comments start with '#'"),
        ("s = `hello ${x}`\n", "template literals"),
        ("m = import('json')\n", "instead of 'import(...)'"),
    ] {
        let err = engine.compile(src, "cell.py").expect_err(src);
        assert_eq!(err.type_name, "SyntaxError", "{src}");
        assert!(
            err.rendered
                .contains("  Hint: This is Python, not JavaScript;")
                && err.rendered.contains(needle),
            "{src}: rendered was:\n{}",
            err.rendered
        );
        assert!(
            !err.message.contains("JavaScript"),
            "{src}: message must stay CPython-exact, got {}",
            err.message
        );
    }

    // No false positives on Python floor division, strings, comments, or plain syntax errors.
    for src in [
        "x = 1 //\n",
        "'const x = 1' = 2\n",
        "x = ( # && || ===\n",
        "def (:\n",
    ] {
        let err = engine.compile(src, "cell.py").expect_err(src);
        assert!(
            !err.rendered.contains("JavaScript"),
            "unexpected JS hint on {src}:\n{}",
            err.rendered
        );
    }

    // JS global NameError hints appear only in the rendered traceback;
    // CPython's `true`/`false` fuzzy suggestions stay intact.
    for (expr, msg, tb_needle) in [
        ("null", "name 'null' is not defined", "use 'None'"),
        ("undefined", "name 'undefined' is not defined", "use 'None'"),
        (
            "console.log(1)",
            "name 'console' is not defined",
            "use 'print(...)'",
        ),
        (
            "JSON.parse('{}')",
            "name 'JSON' is not defined",
            "use 'import json'",
        ),
        ("true", "name 'true' is not defined", "Did you mean: 'True'"),
        (
            "false",
            "name 'false' is not defined",
            "Did you mean: 'False'",
        ),
    ] {
        let (p, _) = run(expr);
        let Progress::Error(e) = p else {
            panic!("{expr}: {p:?}");
        };
        assert_eq!(e.type_name, "NameError", "{expr}");
        assert_eq!(e.message, msg, "{expr}");
        assert!(
            e.traceback.contains(tb_needle),
            "{expr}: traceback was:\n{}",
            e.traceback
        );
    }
}
