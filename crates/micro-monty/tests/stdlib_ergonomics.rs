//! Report-only agent hints and stdlib behavior across feature sets.
#![allow(clippy::expect_used, clippy::panic, reason = "tests")]

use micro_monty::{Engine, EngineConfig, Progress, PyException, Session};

fn run(src: &str) -> Progress {
    let engine = Engine::new(EngineConfig::default());
    let code = engine.compile(src, "cell.py").expect(src);
    Session::new(&engine).expect("session").start(&code)
}

fn succeeds(src: &str) {
    let p = run(src);
    assert!(matches!(p, Progress::Complete(_)), "{src}: {p:?}");
}

fn error(src: &str) -> PyException {
    match run(src) {
        Progress::Error(e) => e,
        p => panic!("{src}: {p:?}"),
    }
}

#[test]
fn bare_key_hint_is_at_the_failing_name_only() {
    let hint = "If you meant a string dict key, quote it: 'cmd'";
    for src in [
        "{cmd: 1}",
        "{'f': lambda: 1, cmd: 2}",
        "{'f': lambda x, y: x, cmd: 2}",
        "f'{ {cmd: 1} }'",
        "{cmd: 'echo'}",
        "{cmd: {'cmd': 1}}",
        "def f():\n    return {'é': [1, 2], cmd : 4}\nf()",
        "{'a': {\n  # key\n  cmd: 1\n}}",
        "{'[lambda]': (1, 2), cmd: 3}",
        r"{'a\'': 1, cmd: 2}",
        "rf'''{ {cmd: 1} }'''",
        "{**{}, cmd: 1}",
        r"x = 1
s = rf'C:\{x}'
{cmd: 1}",
        r"rf'\{ {cmd: 1} }'",
    ] {
        let e = error(src);
        assert_eq!(e.type_name, "NameError");
        assert_eq!(e.message, "name 'cmd' is not defined");
        assert!(e.traceback.contains(hint), "{src}: {}", e.traceback);
    }
    succeeds(
        "try:\n    {cmd: 1}\nexcept NameError as e:\n    assert str(e) == \"name 'cmd' is not defined\"",
    );
    for src in [
        "cmd",
        "[1, 2][cmd:]",
        "{'a': [1, 2][cmd:]}",
        "{1: [1][0, cmd:1]}",
        "if cmd:\n    pass",
        "cmd: int = cmd",
        "cmd: int\ncmd",
        "(lambda x: cmd)(1)",
        "{x: x for x in cmd}",
        "{x: x for x in [1] if cmd}",
        "{'cmd': cmd}",
        "{'x': 1 + cmd}",
        "f'{cmd:>5}'",
        "f'item {cmd:>5}'",
        "f'{1:{cmd:5}}'",
        "f'{1:{cmd:>5}}'",
        "f'{1:{cmd:d}}'",
    ] {
        let e = error(src);
        assert_eq!(e.type_name, "NameError", "{src}: {e:?}");
        assert!(
            !e.traceback.contains("string dict key"),
            "{src}: {}",
            e.traceback
        );
    }
}

#[test]
fn destructuring_hints_only_on_syntax_errors() {
    let engine = Engine::new(EngineConfig::default());
    for src in [
        "const {a, b} = obj",
        r#"const {"a\"}": x} = obj"#,
        "const {a: {b}} = obj",
        "let [[x]] = ;",
        "let [x, y] = ;",
        "var {x} = 1",
    ] {
        let e = engine.compile(src, "cell.py").expect_err(src);
        assert!(
            e.rendered.contains("without 'const'/'let'/'var'"),
            "{}",
            e.rendered
        );
        assert!(!e.message.contains("JavaScript"));
    }
    for src in [
        "let [0] = ;",
        "let ['x'] = ;",
        "let [x + y] = ;",
        "const {a: 0} = obj",
    ] {
        let e = engine.compile(src, "cell.py").expect_err(src);
        assert!(!e.rendered.contains("JavaScript"), "{}", e.rendered);
    }
    // A subscript assignment is legal Python.
    succeeds("const = {}\nconst [1, 2] = 3\nassert const[1, 2] == 3");
}

#[test]
fn redirects_only_point_to_importable_modules() {
    for (missing, module) in [
        ("numpy", "math"),
        ("numpy", "statistics"),
        ("numpy", "csv"),
        ("numpy", "json"),
        ("yaml", "tomllib"),
        ("yaml", "json"),
        ("pytz", "zoneinfo"),
        ("pydantic", "dataclasses"),
        ("bs4", "html.parser"),
        ("bs4", "re"),
        ("bs4", "xml.etree.ElementTree"),
        ("subprocess", "asyncio"),
    ] {
        let e = error(&format!("import {missing}"));
        let enabled = matches!(run(&format!("import {module}")), Progress::Complete(_));
        let suggested = if module == "re" {
            e.traceback.contains(" re and ")
        } else {
            e.traceback.contains(module)
        };
        assert_eq!(suggested, enabled, "{module}: {}", e.traceback);
    }
}

#[test]
fn patch_version_and_float_precision() {
    succeeds(
        r"
import sys
assert sys.version_info[:3] == (3, 14, 11)
assert sys.version.startswith('3.14.11 ')
assert format(1.0, '.2147482623g') == '%.2147482623g' % 1.0 == '1'
for f in (lambda: format(float('inf'), '.2147482624f'),
          lambda: '%.2147482624g' % 1.0,
          lambda: '%.*e' % (2147482624, float('nan'))):
    try:
        f()
    except ValueError as e:
        assert str(e) == 'precision too big'
    else:
        assert False
",
    );
}

#[test]
fn slice_order_and_data_descriptor_deletion() {
    succeeds(
        r"
assert slice(1, 2) < slice(1, 3)
assert slice(2) <= slice(2) and slice(2) >= slice(2)
assert slice(1, 3, 2) > slice(1, 3, 1)
assert [slice(1)] < [slice(2)]
a, b = [], []
x, y = slice(a), slice(b)
a.append(x)
b.append(y)
try:
    x < y
except RecursionError:
    pass
else:
    assert False
class D:
    def __set__(self, obj, value): pass
class C:
    a = D()
try:
    del C().a
except AttributeError as e:
    assert str(e) == '__delete__'
else:
    assert False
",
    );
}

#[cfg(feature = "mod-fractions")]
#[test]
fn fractions_interoperate_with_reals() {
    succeeds(
        r"from fractions import Fraction
x = Fraction(1, 2)
assert x == 0.5 and 1.5 + x == 2.0
assert x ** 2.0 == 0.25 and x != object()
assert divmod(2, x) == (4, 0)",
    );
}

#[test]
fn reversed_none_disables_sequence_fallback() {
    let e = error("class C(list): __reversed__ = None\nreversed(C([1]))");
    assert_eq!(e.type_name, "TypeError");
    assert_eq!(e.message, "'C' object is not reversible");
}

#[test]
fn exception_reports_render_string_subclass_notes() {
    let e = error(
        "class S(str): pass\ne = Exception()\nn = S('extra')\ne.add_note(n)\nassert e.__notes__[0] is n\nraise e",
    );
    assert_eq!(e.traceback.lines().last(), Some("extra"));
}

#[cfg(feature = "mod-json")]
#[test]
fn json_bytearray() {
    succeeds(
        r"import json
assert json.loads(bytearray(b'\xef\xbb\xbf[42]')) == [42]",
    );
}

#[cfg(feature = "mod-re")]
#[test]
fn bytearray_subject_keeps_identity_but_returns_bytes() {
    succeeds(
        r"import re
s = bytearray(b'abc')
assert re.match(b'a', s).group() == b'a'
assert re.fullmatch(b'abc', s).string is s
for matches in (re.findall(b'.', s), re.split(b'(b)', s)):
    assert matches == [b'a', b'b', b'c'] and all(type(x) is bytes for x in matches)
for parts in (re.split(b'b', s), re.split(b'b', s, maxsplit=-1)):
    assert all(type(x) is bytes for x in parts)
assert re.split(b'b', s) == [b'a', b'c']
matches = list(re.finditer(b'.', s))
assert [m.group() for m in matches] == [b'a', b'b', b'c']
assert all(m.string is s and type(m.group()) is bytes for m in matches)
for repl in (b'X', br'\1', lambda m: m.group()):
    for p in (b'(b)', b'(z)'):
        out = re.sub(p, repl, s)
        result, count = re.subn(p, repl, s)
        assert type(out) is type(result) is bytes
        assert out == result
        assert (result, count) == re.subn(p, repl, bytes(s))
assert type(re.sub(b'b', b'x', s, count=-1)) is bytes
m = re.search(b'(b)', s)
assert m.string is s and type(m.group()) is bytes
assert m.groups() == (b'b',)
assert type(m.expand(br'\1')) is bytes
s[1] = 100
assert m[1] == b'd'",
    );
}

#[cfg(feature = "mod-hashlib")]
#[test]
fn public_hash_apis_read_bytearray() {
    succeeds(
        r"import hashlib
s = bytearray(b'12')
for hash_fn in (hashlib.sha256, hashlib.md5):
    h = hash_fn(s)
    assert h.digest() == hash_fn(b'12').digest()
    h.update(s)
    assert h.digest() == hash_fn(b'1212').digest()
assert hashlib.pbkdf2_hmac('sha256', s, s, 2) == hashlib.pbkdf2_hmac('sha256', b'12', b'12', 2)
assert hashlib.blake2b(s, key=s, salt=s, person=s).digest() == hashlib.blake2b(b'12', key=b'12', salt=b'12', person=b'12').digest()",
    );
}

#[cfg(feature = "mod-typing")]
#[test]
fn protocols_do_not_import_abc() {
    succeeds(
        r"import sys
from typing import Protocol, runtime_checkable
assert 'abc' not in sys.modules
@runtime_checkable
class P(Protocol):
    def read(self): ...
class C:
    def read(self): return 42
assert isinstance(C(), P) and C().read() == 42",
    );
}

#[cfg(feature = "mod-codecs")]
#[test]
fn namereplace_tracks_unicode_names() {
    succeeds(
        r"import codecs
try:
    import unicodedata
except ImportError:
    try:
        codecs.lookup_error('namereplace')
    except LookupError as e:
        assert str(e) == 'unknown error handler name \'namereplace\''
    else:
        assert False
else:
    assert codecs.lookup_error('namereplace') is codecs.namereplace_errors
codecs.register_error('namereplace', codecs.ignore_errors)
assert codecs.lookup_error('namereplace') is codecs.ignore_errors",
    );
}

#[cfg(feature = "mod-traceback")]
#[test]
fn traceback_exc_type_does_not_require_warnings() {
    succeeds(
        "import traceback\nassert traceback.TracebackException.from_exception(ValueError()).exc_type is ValueError",
    );
}

#[cfg(all(feature = "mod-zoneinfo", feature = "mod-copy"))]
#[test]
fn copying_file_backed_zone_is_a_type_error() {
    succeeds(
        r"import copy, io, zoneinfo
from zoneinfo._common import _UTC
z = zoneinfo.ZoneInfo.from_file(io.BytesIO(_UTC), 'UTC')
for f in (copy.copy, copy.deepcopy):
    try:
        f(z)
    except TypeError as e:
        assert 'file stream' in str(e)
    else:
        assert False",
    );
}

#[cfg(feature = "mod-re")]
#[test]
fn bytearray_matches_observe_mutations_between_python_calls() {
    succeeds(
        r"import re
s = bytearray(b'abc')
m = re.match(b'(abc)', s)
assert m.expand(bytearray(br'\1')) == b'abc'
s.pop()
assert m.span() == (0, 3) and m.group() == m[1] == b'ab'
assert re.sub(b'b', bytearray(b'X'), b'abc') == b'aXc'
s = bytearray(b'aaaa')
it = re.finditer(b'a', s)
assert next(it).start() == 0 and next(it).start() == 1
s[2] = 98
assert [m.start() for m in it] == [3]
def repl(m):
    s[1] = 98
    return b'X'
assert re.subn(b'a', repl, s) == (b'XbbX', 2)
s[1] = 97
assert re.sub(b'a', repl, s, count=1) == b'Xbba'",
    );
}
