//! Cold exception rendering, traceback formatting, "Did you mean" suggestions,
//! and redirect hints, compiled at `opt-level = "z"` in `mm-natives`.

use alloc::{
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::fmt::Write as _;
use mm_core::Value;
use mm_engine::exc::{HINT, PENDING_ATTR, PENDING_MODULE, PENDING_NAME, SELF_HAS_NAME, suggest};
use mm_engine::scratch::{NativeIds, report_len};
use mm_engine::types::{T, ty};
use mm_engine::vm::{CallArgs, Raised, Vm, exc_slot};
use mm_engine::{BUNDLED, HintGroup};

/// Line byte ranges of each source a traceback shows ([`line_ranges`]).
type LineCache = Vec<(u32, Vec<(usize, usize)>)>;

const RECURSIVE_CUTOFF: usize = 3;
const MAX_CANDIDATES: usize = 750;

/// The sentence a `TypeError` or `AttributeError` report ends with when
/// its message names a coroutine or a future as the value of the wrong
/// type ([`forgot_await`]).
const AWAIT_HINT: &str = ". Did you forget 'await'?";

/// The longest message [`forgot_await`] reads.
const AWAIT_HINT_MAX: usize = 256;

/// The type names of values whose use unawaited is the mistake, as
/// messages name them.
const AWAITABLES: [&str; 3] = ["coroutine", "Future", "_GatheringFuture"];

/// Packed CPython 3.14 wrong-type templates (`<before>\0<after>\n`), zero
/// pointer arrays or relocations in `.rodata`.
const AWAIT_TEMPLATES: &str = "\
'\0' object *\n\
object of type '\0' has no len()\n\
argument of type '\0' is not *\n\
cannot unpack non-iterable \0 object\n\
Object of type \0 is not JSON serializable\n\
type \0 doesn't define *\n\
can't concat \0 to *\n\
* operand type* '\0'\n\
* operand type* '\0' and *\n\
* not supported between instances of '\0' and *\n\
* not supported between instances of * and '\0'\n\
can only concatenate * (not \"\0\") to *\n\
*, \0 found\n\
unsupported format string passed to \0.__format__\n\
descriptor * doesn't apply to a '\0' object\n\
* not '\0'\n\
* not \0\n\
* got '\0'\n\
* got \0\n\
* of type '\0'\n\
cannot convert '\0' object to *\n\
* a '\0' object cannot be passed to the host";

/// Sorts a slice of `&str` in place using heapsort (compiled at `z`, zero
/// `core::slice::sort` monomorphizations).
fn sort_strs(v: &mut [&str]) {
    let n = v.len();
    let sift = |v: &mut [&str], mut root: usize, end: usize| loop {
        let mut child = 2 * root + 1;
        if child >= end {
            return;
        }
        if child + 1 < end && v[child] < v[child + 1] {
            child += 1;
        }
        if v[root] >= v[child] {
            return;
        }
        v.swap(root, child);
        root = child;
    };
    for i in (0..n / 2).rev() {
        sift(v, i, n);
    }
    for end in (1..n).rev() {
        v.swap(0, end);
        sift(v, 0, end);
    }
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

// ------------------------------------------------------------ redirect hints

/// `asyncio`'s public functions and classes in prose, natives and the
/// prelude's (`Semaphore, as_completed, ... and wait_for`); empty in a
/// build without `asyncio`.
#[doc(hidden)]
#[must_use]
pub fn asyncio_names() -> String {
    let mut names: Vec<&str> = mm_engine::builtins::NATIVES
        .iter()
        .filter(|n| n.module() == Some("asyncio") && !n.name().starts_with('_'))
        .map(mm_engine::Native::name)
        .collect();
    names.extend(mm_engine::modules::ASYNCIO_PRELUDE);
    sort_strs(&mut names);
    names.dedup();
    let mut out = String::new();
    for (i, n) in names.iter().enumerate() {
        if i > 0 {
            out.push_str(if i + 1 == names.len() { " and " } else { ", " });
        }
        out.push_str(n);
    }
    out
}

#[inline]
fn importable(vm: &Vm, name: &str) -> bool {
    BUNDLED.contains(&name) || vm.stdlib_modules().iter().any(|m| m.name == name)
}

/// Keep host overrides verbatim. The packed defaults describe the full build.
fn default_hint(vm: &Vm, group: HintGroup) -> &'static str {
    use HintGroup as G;
    let has = |name| importable(vm, name);
    match group {
        G::Processes if !has("asyncio") => {
            "There are no processes or threads in this sandbox; run commands with a tool"
        }
        G::Timezone if !has("zoneinfo") => {
            if has("datetime") {
                "Use datetime with timezone.utc or fixed timedelta offsets"
            } else {
                "Use a tool for time zone conversions"
            }
        }
        G::Validation if !has("dataclasses") => "Use classes or dicts",
        G::Yaml if !has("json") => {
            if has("tomllib") {
                "Use tomllib for TOML"
            } else {
                "Use a tool to parse YAML"
            }
        }
        G::Yaml if !has("tomllib") => "Use json",
        G::HtmlParsing => match (has("html.parser"), has("xml.etree.ElementTree"), has("re")) {
            (true, true, true) => group.default_text(),
            (true, true, false) => {
                "Use html.parser, xml.etree.ElementTree and str methods, or a tool"
            }
            (true, false, true) => "Use html.parser, re and str methods, or a tool",
            (true, false, false) => "Use html.parser and str methods, or a tool",
            (false, true, true) => "Use xml.etree.ElementTree, re and str methods, or a tool",
            (false, true, false) => "Use xml.etree.ElementTree and str methods, or a tool",
            (false, false, true) => "Use re and str methods on the text, or a tool",
            _ => "Use str methods on the text, or a tool",
        },
        G::XmlEmail if !has("re") => "Use str methods on the text, or a tool",
        G::Asyncio if !has("asyncio") => "",
        _ => group.default_text(),
    }
}

/// Group `group`'s sentence for `module`, or empty when blanked.
fn hint_text(vm: &Vm, group: HintGroup, module: &str) -> String {
    let text = vm.hint_override(group).unwrap_or_else(|| {
        if group == HintGroup::DataLibraries {
            let modules = ["math", "statistics", "csv", "json"];
            let enabled: Vec<_> = modules
                .iter()
                .copied()
                .filter(|m| importable(vm, m))
                .collect();
            if enabled.len() != modules.len() {
                let mut text = String::from("Use lists, dicts");
                for (i, name) in enabled.iter().enumerate() {
                    text.push_str(if i + 1 == enabled.len() {
                        " and "
                    } else {
                        ", "
                    });
                    text.push_str(name);
                }
                text.push_str(", or a tool");
                return text;
            }
        }
        String::from(default_hint(vm, group))
    });
    let mut text = text.replace("{module}", module);
    if text.contains("{names}") {
        text = text.replace("{names}", &asyncio_names());
    }
    text
}

/// Appends `group`'s sentence (if not blanked) to the pending exception's report.
fn add_hint(vm: &mut Vm, group: HintGroup, module: &str) {
    let text = hint_text(vm, group, module);
    if !text.is_empty() {
        vm.set_hint_suffix(&format!(". {text}"));
    }
}

/// The hint of `No module named 'name'`, if one applies.
pub(crate) fn import_hint(vm: &mut Vm, name: &str) {
    let top = name.split('.').next().unwrap_or(name);
    let engine_off = matches!(name, "asyncio" | "json") && !BUNDLED.contains(&name);
    if vm.known_modules().contains(&name) || engine_off {
        add_hint(vm, HintGroup::NotEnabled, name);
        return;
    }
    let group = HintGroup::ALL.iter().copied().find(|g| {
        g.modules()
            .any(|m| m == name || (!m.contains('.') && m == top))
    });
    if let Some(g) = group {
        add_hint(vm, g, top);
    }
}

/// The "Did you mean" of a missing module attribute, as CPython 3.14 gives it,
/// else the asyncio hint for a missing `asyncio` name.
pub(crate) fn module_attr_hint(vm: &mut Vm, m: Value, name: Value, import: bool) {
    let wrong = String::from(vm.str_ref(name));
    if vm.module_name(m) == "asyncio" {
        let group = match wrong.as_str() {
            "open_connection"
            | "start_server"
            | "open_unix_connection"
            | "start_unix_server"
            | "StreamReader"
            | "StreamWriter" => Some(HintGroup::Network),
            "create_subprocess_exec"
            | "create_subprocess_shell"
            | "subprocess"
            | "to_thread"
            | "run_coroutine_threadsafe" => Some(HintGroup::Processes),
            _ => None,
        };
        if let Some(g) = group {
            let text = hint_text(vm, g, "asyncio");
            let note = if text.is_empty() {
                Value::NONE
            } else {
                let e = vm.exec.exc;
                let v = vm.new_str(&format!(". {text}")).unwrap_or(Value::NONE);
                vm.exec.exc = e;
                v
            };
            vm.set_module_hint_pending(m, name, import, note);
            return;
        }
    }
    vm.set_module_hint_pending(m, name, import, Value::NONE);
}

/// `_mm.hint(group)`: group `group`'s sentence, or `''` when blanked.
pub(crate) fn mm_hint(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let k = vm.arg_o(&a, 0);
    let group = Vm::is_str(k)
        .then(|| HintGroup::from_key(vm.str_ref(k)))
        .flatten();
    let Some(group) = group else {
        return Err(vm.err(T::ValueError, "unknown hint group"));
    };
    let text = hint_text(vm, group, "");
    vm.new_str(&text)
}

/// Whether `s` matches `pat`, where `*` matches any text.
#[inline(never)]
fn glob(pat: &[u8], s: &[u8]) -> bool {
    let (mut p, mut i) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if p < pat.len() && pat[p] == b'*' {
            star = Some((p, i));
            p += 1;
        } else if p < pat.len() && pat[p] == s[i] {
            p += 1;
            i += 1;
        } else if let Some((sp, si)) = star {
            p = sp + 1;
            i = si + 1;
            star = Some((sp, si + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == b'*')
}

/// Whether `msg` names an awaitable as a wrong value's type.
fn awaitable_named(msg: &str) -> bool {
    let m = msg.as_bytes();
    let templates = AWAIT_TEMPLATES.as_bytes();
    let mut rows = [(&b""[..], &b""[..]); 24];
    let mut nrows = 0;
    let mut p = 0;
    while p <= templates.len() && nrows < rows.len() {
        let mut sep = p;
        while sep < templates.len() && templates[sep] != 0 && templates[sep] != b'\n' {
            sep += 1;
        }
        let mut end = sep;
        while end < templates.len() && templates[end] != b'\n' {
            end += 1;
        }
        if sep < end {
            rows[nrows] = (&templates[p..sep], &templates[sep + 1..end]);
            nrows += 1;
        }
        if end == templates.len() {
            break;
        }
        p = end + 1;
    }
    let rows = &rows[..nrows];
    AWAITABLES.iter().any(|name| {
        let nb = name.as_bytes();
        m.windows(nb.len()).enumerate().any(|(i, w)| {
            w == nb
                && rows.iter().any(|&(before, after)| {
                    glob(before, &m[..i]) && glob(after, &m[i + nb.len()..])
                })
        })
    })
}

/// Whether `e`'s report gets [`AWAIT_HINT`].
fn forgot_await(vm: &Vm, e: Value) -> bool {
    let class = vm.vslot(e, exc_slot::TYPE);
    if class != vm.type_obj(T::AttributeError) && class != vm.type_obj(T::TypeError) {
        return false;
    }
    let args = vm.tuple_items(vm.vslot(e, exc_slot::ARGS));
    let [m] = args[..] else { return false };
    if !Vm::is_str(m) || vm.str_ref(m).len() > AWAIT_HINT_MAX {
        return false;
    }
    let msg = vm.str_ref(m);
    !msg.starts_with("expect a list of futures") && awaitable_named(msg)
}

// ------------------------------------------------------------ pending hints

fn hint_names(vm: &mut Vm, names: &[Value], dicts: &[Value], under: bool) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    let (mut total, mut kept) = (0u64, 0usize);
    let mut take = |n: Value| {
        total += 1;
        if Vm::is_str(n) && (under || !vm.str_ref(n).starts_with('_')) {
            kept += 1;
            if kept <= MAX_CANDIDATES {
                out.push(n);
            }
        }
    };
    for &n in names {
        take(n);
    }
    for &d in dicts {
        for k in vm.dict_keys_in_place(d) {
            take(k);
        }
    }
    vm.burn(total / 8);
    (kept <= MAX_CANDIDATES).then_some(out)
}

fn module_attr_hint_text(vm: &mut Vm, m: Value, name: Value) -> Option<String> {
    let under = vm.str_ref(name).starts_with('_');
    let d = vm.vslot(m, mm_engine::modules::module_slot::DICT);
    let kept = hint_names(vm, &[], &[d], under).unwrap_or_default();
    let mut cands: Vec<&str> = kept.iter().map(|&n| vm.str_ref(n)).collect();
    sort_strs(&mut cands);
    let hint = suggest(&cands, vm.str_ref(name)).map(|s| format!(". Did you mean: '{s}'?"));
    let n = cands.len() as u64;
    vm.burn(n);
    if hint.is_some() {
        return hint;
    }
    if vm.module_name(m) == "asyncio" {
        let text = hint_text(vm, HintGroup::Asyncio, "asyncio");
        if !text.is_empty() {
            return Some(format!(". {text}"));
        }
    }
    None
}

fn attr_hint_text(vm: &mut Vm, obj: Value, name: Value) -> Option<String> {
    let under = vm.str_ref(name).starts_with('_');
    let class = if Vm::is_class(obj) {
        Some(obj)
    } else {
        vm.user_class(obj)
    };
    let Some(c) = class else {
        let owner = vm.vm_method_owner(obj);
        let mut cands: Vec<&str> = mm_engine::method_names(owner);
        sort_strs(&mut cands);
        cands.dedup();
        if !under {
            cands.retain(|c| !c.starts_with('_'));
        }
        let hint = suggest(&cands, vm.str_ref(name)).map(|s| format!(". Did you mean: '{s}'?"));
        vm.burn(cands.len() as u64);
        return hint;
    };
    let (names, dict) = if Vm::is_class(obj) {
        (Vec::new(), Value::NONE)
    } else {
        vm.inst_attr_names(obj)
    };
    let mut dicts = vec![dict];
    let mut builtin = Vec::new();
    for k in vm.mro_of(c) {
        if Vm::is_class(k) {
            dicts.push(vm.vslot(k, mm_engine::class::cls::DICT));
        } else if let Some(t) = vm.type_of_typeobj(k) {
            builtin.extend(mm_engine::method_names(t));
        }
    }
    let kept = hint_names(vm, &names, &dicts, under)?;
    let mut cands: Vec<&str> = kept.iter().map(|&n| vm.str_ref(n)).collect();
    cands.extend(builtin);
    sort_strs(&mut cands);
    cands.dedup();
    let hint = suggest(&cands, vm.str_ref(name)).map(|s| format!(". Did you mean: '{s}'?"));
    let n = cands.len() as u64;
    vm.burn(n);
    hint
}

fn name_hint_text(
    vm: &mut Vm,
    name: Value,
    frame: Option<(Value, Value)>,
    traceback: Option<Value>,
) -> Option<String> {
    let mut hint = String::new();
    let mut s = None;
    if let Some((globals, locals)) = frame {
        if Vm::is_str(locals) && vm.str_ref(locals) == SELF_HAS_NAME {
            let _ = write!(hint, ". Did you mean: 'self.{}'?", vm.str_ref(name));
            s = Some(());
        } else {
            fn add<'a>(cands: &mut Vec<&'a str>, n: &mut usize, has: &mut u32, c: &'a str) {
                *n += 1;
                if *n <= MAX_CANDIDATES {
                    cands.push(c);
                }
                let cb = c.as_bytes();
                for (i, &e) in mm_engine::prelude::AS_BUILTINS.iter().enumerate() {
                    if e.as_bytes() == cb {
                        *has |= 1 << i;
                        break;
                    }
                }
            }
            let (mut cands, mut n, mut has) = (Vec::with_capacity(200), 0, 0u32);
            if Vm::is_str(locals) {
                for l in vm.str_ref(locals).split('\n') {
                    add(&mut cands, &mut n, &mut has, l);
                }
            }
            for d in [globals, vm.builtins_dict()] {
                for k in vm.dict_keys_in_place(d) {
                    add(&mut cands, &mut n, &mut has, vm.str_ref(k));
                }
            }
            for (i, e) in mm_engine::prelude::AS_BUILTINS.into_iter().enumerate() {
                if has & (1 << i) == 0 {
                    n += 1;
                    if n <= MAX_CANDIDATES {
                        cands.push(e);
                    }
                }
            }
            for e in ["False", "None", "True"] {
                n += 1;
                if n <= MAX_CANDIDATES {
                    cands.push(e);
                }
            }
            let c = if n <= MAX_CANDIDATES {
                suggest(&cands, vm.str_ref(name))
            } else {
                None
            };
            if let Some(c) = c {
                let _ = write!(hint, ". Did you mean: '{c}'?");
                s = Some(());
            }
            vm.burn(n as u64);
        }
    }
    let name = vm.str_ref(name);
    if importable(vm, name) {
        if s.is_some() {
            let _ = write!(hint, " Or did you forget to import '{name}'?");
        } else {
            let _ = write!(hint, ". Did you forget to import '{name}'?");
        }
    } else if let Some((g, m)) = [
        HintGroup::Network,
        HintGroup::Processes,
        HintGroup::Filesystem,
    ]
    .into_iter()
    .find_map(|g| g.modules().find(|&m| m == name).map(|m| (g, m)))
    {
        let text = hint_text(vm, g, m);
        if !text.is_empty() {
            let _ = write!(hint, "{} {text}", if s.is_some() { "" } else { "." });
        }
    } else if s.is_none() {
        let js = match name {
            "null" | "undefined" => Some("'None'"),
            "console" => Some("'print(...)'"),
            "JSON" if importable(vm, "json") => Some("'import json'"),
            _ => None,
        };
        if let Some(use_it) = js {
            let _ = write!(hint, ". This is Python, not JavaScript; use {use_it}.");
        }
    }
    if let Some(exc) = traceback
        && dict_key(vm, exc, name).is_some()
    {
        if !hint.ends_with(['?', '.']) {
            hint.push('.');
        }
        let _ = write!(hint, " If you meant a string dict key, quote it: '{name}'");
    }
    (!hint.is_empty()).then_some(hint)
}

/// Byte range of 0-based `target` line in `src`, matching `source_line_ranges`
/// without allocating a line table.
fn line_range(src: &str, target: usize) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let mut line = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            if line == target {
                return Some((start, i));
            }
            line += 1;
            i += 1 + usize::from(b == b'\r' && bytes.get(i + 1) == Some(&b'\n'));
            start = i;
        } else {
            i += 1;
        }
    }
    (line == target).then_some((start, bytes.len()))
}

/// Advances `i` past a non-interpolated Python string body up to `at`.
fn skip_plain_str(bytes: &[u8], i: &mut usize, at: usize, q: u8, triple: bool) {
    while *i < at {
        if bytes[*i] == b'\\' {
            *i = (*i + 2).min(at);
        } else if triple && bytes.get(*i..*i + 3) == Some(&[q, q, q]) {
            *i += 3;
            return;
        } else if !triple && bytes[*i] == q {
            *i += 1;
            return;
        } else {
            *i += 1;
        }
    }
}

/// Innermost traceback entry `(code, pc)` of `exc`, without allocating.
fn tb_first(vm: &Vm, exc: Value) -> Option<(u32, u32)> {
    let tb = vm.vslot(exc, exc_slot::TRACEBACK);
    if !tb.is_obj_kind(ty::LIST as u8) {
        return None;
    }
    for idx in 0..vm.list_len(tb) {
        if let Some(i) = vm.list_get(tb, idx).as_int() {
            return Some((
                u32::try_from(i >> 28).unwrap_or(0),
                u32::try_from(i & 0x0FFF_FFFF).unwrap_or(0),
            ));
        }
    }
    None
}

/// Only suggest quoting a bare key at the failing position. Scan only the
/// prefix before the failing name on a fixed stack, with zero heap allocation.
#[allow(
    clippy::too_many_lines,
    reason = "flat state machine over source bytes"
)]
fn dict_key(vm: &Vm, exc: Value, name: &str) -> Option<()> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Delim {
        FStr(u8, bool, bool),
        Field,
        FSpec,
        Dict,
        Lambda,
        Other,
    }
    use Delim::{Dict, FSpec, FStr, Field, Lambda, Other};

    let (ci, pc) = tb_first(vm, exc)?;
    let pos = vm.code_obj(ci)?.code.position(pc)?.pos;
    let src = &vm.source_of(ci)?.text;
    if src.len() > 4096 || pos.line == 0 || pos.line != pos.end_line || !src.contains(':') {
        return None;
    }
    let (start, end) = line_range(src, pos.line as usize - 1)?;
    let line = src.get(start..end)?;
    let col = if line.is_ascii() {
        let c = pos.col as usize;
        (c < line.len()).then_some(c)?
    } else {
        line.char_indices().nth(pos.col as usize)?.0
    };
    let tail = line.get(col..)?.strip_prefix(name)?.trim_start();
    if !tail.starts_with(':') || tail.starts_with(":=") {
        return None;
    }
    let at = start + col;
    let bytes = src.as_bytes();
    let mut stack = [Other; 64];
    let mut depth = 0usize;
    let mut key_start = false;
    let mut i = 0usize;
    while i < at {
        let top = depth.checked_sub(1).map(|d| stack[d]);
        match top {
            Some(FStr(q, triple, raw)) => {
                if triple && bytes.get(i..i + 3) == Some(&[q, q, q]) {
                    depth -= 1;
                    key_start = false;
                    i += 3;
                } else if !triple && bytes[i] == q {
                    depth -= 1;
                    key_start = false;
                    i += 1;
                } else if bytes[i] == b'\\' {
                    if !raw && bytes.get(i + 1) == Some(&b'N') && bytes.get(i + 2) == Some(&b'{') {
                        i += 3;
                        while i < at && bytes[i] != b'}' {
                            i += 1;
                        }
                        i = (i + 1).min(at);
                    } else if matches!(bytes.get(i + 1), Some(b'\\' | b'\'' | b'"')) {
                        i = (i + 2).min(at);
                    } else {
                        i += 1;
                    }
                } else if bytes[i] == b'{' {
                    if bytes.get(i + 1) == Some(&b'{') {
                        i += 2;
                    } else {
                        if depth >= stack.len() {
                            return None;
                        }
                        stack[depth] = Field;
                        depth += 1;
                        key_start = false;
                        i += 1;
                    }
                } else if bytes[i] == b'}' {
                    if bytes.get(i + 1) == Some(&b'}') {
                        i += 2;
                    } else {
                        return None;
                    }
                } else {
                    i += 1;
                }
            }
            Some(FSpec) => {
                if bytes[i] == b'{' {
                    if depth >= stack.len() {
                        return None;
                    }
                    stack[depth] = Field;
                    depth += 1;
                    key_start = false;
                } else if bytes[i] == b'}' {
                    depth -= 1;
                    key_start = false;
                }
                i += 1;
            }
            _ => match bytes[i] {
                b' ' | b'\t' | b'\r' | b'\n' | 0x0C | b'\\' => i += 1,
                b'#' => {
                    while i < at && !matches!(bytes[i], b'\n' | b'\r') {
                        i += 1;
                    }
                }
                b'(' | b'[' => {
                    if depth >= stack.len() {
                        return None;
                    }
                    stack[depth] = Other;
                    depth += 1;
                    key_start = false;
                    i += 1;
                }
                b'{' => {
                    if depth >= stack.len() {
                        return None;
                    }
                    stack[depth] = Dict;
                    depth += 1;
                    key_start = true;
                    i += 1;
                }
                b')' | b']' | b'}' => {
                    depth = depth.checked_sub(1)?;
                    key_start = false;
                    i += 1;
                }
                b',' => {
                    key_start = true;
                    i += 1;
                }
                b':' => {
                    key_start = false;
                    if bytes.get(i + 1) == Some(&b'=') {
                        i += 2;
                    } else {
                        if let Some(last) = depth.checked_sub(1) {
                            match stack[last] {
                                Field => stack[last] = FSpec,
                                Lambda => depth -= 1,
                                _ => {}
                            }
                        }
                        i += 1;
                    }
                }
                q @ (b'\'' | b'"') => {
                    key_start = false;
                    let triple = bytes.get(i..i + 3) == Some(&[q, q, q]);
                    i += if triple { 3 } else { 1 };
                    skip_plain_str(bytes, &mut i, at, q, triple);
                }
                c if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 => {
                    let s = i;
                    i += 1;
                    while i < at
                        && (bytes[i].is_ascii_alphanumeric()
                            || bytes[i] == b'_'
                            || bytes[i] >= 0x80)
                    {
                        i += 1;
                    }
                    let ident = &bytes[s..i];
                    if i < at
                        && matches!(bytes[i], b'\'' | b'"')
                        && (1..=2).contains(&ident.len())
                        && ident.iter().all(|b| {
                            matches!(
                                b,
                                b'f' | b'F' | b't' | b'T' | b'r' | b'R' | b'b' | b'B' | b'u' | b'U'
                            )
                        })
                    {
                        key_start = false;
                        let q = bytes[i];
                        let triple = bytes.get(i..i + 3) == Some(&[q, q, q]);
                        i += if triple { 3 } else { 1 };
                        let is_f = ident.iter().any(|b| matches!(b, b'f' | b'F' | b't' | b'T'));
                        let raw = ident.iter().any(|b| matches!(b, b'r' | b'R'));
                        if is_f {
                            if depth >= stack.len() {
                                return None;
                            }
                            stack[depth] = FStr(q, triple, raw);
                            depth += 1;
                        } else {
                            skip_plain_str(bytes, &mut i, at, q, triple);
                        }
                    } else {
                        key_start = false;
                        if ident == b"lambda" && matches!(top, Some(Dict | Lambda)) {
                            if depth >= stack.len() {
                                return None;
                            }
                            stack[depth] = Lambda;
                            depth += 1;
                        } else if ident == b"for" && top == Some(Dict) {
                            stack[depth - 1] = Other;
                        }
                    }
                }
                _ => {
                    key_start = false;
                    i += 1;
                }
            },
        }
    }
    (key_start && depth > 0 && stack[depth - 1] == Dict).then_some(())
}

fn hint_of(vm: &mut Vm, exc: Value, with_tb: bool) -> Value {
    let h = vm.vslot(exc, HINT);
    if !h.is_obj_kind(ty::TUPLE as u8) || vm.unicode_decode(exc).is_some() {
        return if Vm::is_str(h) { h } else { Value::NONE };
    }
    let p = vm.tuple_items(h);
    if p.len() != 5 {
        return Value::NONE;
    }
    let (name, data, locals, note) = (p[1], p[2], p[3], p[4]);
    if Vm::is_str(note) {
        return note;
    }
    if !Vm::is_str(name) {
        return Value::NONE;
    }
    let saved = vm.exec.exc;
    let text = match p[0].as_int() {
        Some(PENDING_NAME) => {
            let frame = (with_tb && data != Value::NONE).then_some((data, locals));
            name_hint_text(vm, name, frame, with_tb.then_some(exc))
        }
        Some(PENDING_ATTR) if data.is_obj_kind(ty::MODULE as u8) => {
            module_attr_hint_text(vm, data, name)
        }
        Some(PENDING_ATTR) => attr_hint_text(vm, data, name),
        Some(PENDING_MODULE) => module_attr_hint_text(vm, data, name),
        _ => None,
    };
    let v = match text.map(|t| vm.new_str(&t)) {
        Some(Ok(v)) => v,
        Some(Err(Raised)) => {
            vm.heap.take_refused();
            Value::NONE
        }
        None => Value::NONE,
    };
    vm.exec.exc = saved;
    v
}

// ------------------------------------------------------------ tracebacks

/// East Asian wide characters take two columns in a terminal.
fn char_width(c: char) -> usize {
    let n = c as u32;
    let wide = matches!(n,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6 | 0x1F300..=0x1F64F | 0x1F900..=0x1F9FF | 0x20000..=0x3FFFD);
    if wide { 2 } else { 1 }
}

fn display_width(line: &str, offset: usize) -> usize {
    if line.is_ascii() {
        return offset;
    }
    line.chars().take(offset).map(char_width).sum()
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    b == b' ' || (0x09..=0x0d).contains(&b)
}

fn is_blank(s: &str) -> bool {
    if s.is_ascii() {
        s.bytes().all(is_ascii_ws)
    } else {
        s.trim().is_empty()
    }
}

fn trim_end_fast(s: &str) -> &str {
    if s.is_ascii() {
        let b = s.as_bytes();
        let mut end = b.len();
        while end > 0 && is_ascii_ws(b[end - 1]) {
            end -= 1;
        }
        &s[..end]
    } else {
        s.trim_end()
    }
}

fn trim_start_fast(s: &str) -> &str {
    if s.is_ascii() {
        let b = s.as_bytes();
        let mut start = 0;
        while start < b.len() && is_ascii_ws(b[start]) {
            start += 1;
        }
        &s[start..]
    } else {
        s.trim_start()
    }
}

fn push_rep(out: &mut String, ch: u8, mut n: usize) {
    let chunk = match ch {
        b'^' => "^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^",
        b'~' => "~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~",
        _ => "                                ",
    };
    while n > 0 {
        let take = n.min(chunk.len());
        out.push_str(&chunk[..take]);
        n -= take;
    }
}

/// `textwrap.dedent`.
fn dedent(lines: &[String]) -> Vec<String> {
    let mut margin: Option<&[u8]> = None;
    for l in lines {
        if is_blank(l) {
            continue;
        }
        let b = l.as_bytes();
        let n = b.iter().take_while(|&&c| c == b' ' || c == b'\t').count();
        let ws = &b[..n];
        margin = Some(match margin {
            None => ws,
            Some(m) => {
                let common = m.iter().zip(ws).take_while(|(a, b)| a == b).count();
                &m[..common]
            }
        });
    }
    let mlen = margin.map_or(0, <[u8]>::len);
    lines
        .iter()
        .map(|l| {
            if is_blank(l) {
                String::new()
            } else {
                l.get(mlen..).unwrap_or(l).to_string()
            }
        })
        .collect()
}

fn frame_key(vm: &Vm, ci: u32, pc: u32) -> (String, u32, String) {
    let Some(c) = vm.code_obj(ci) else {
        return (String::new(), 0, String::new());
    };
    let line = c.code.position(pc).map_or(0, |p| p.pos.line);
    let file = vm.source_of(ci).map_or_default(|s| s.name.clone());
    (file, line, String::from(&*c.code.name))
}

fn line_ranges<'c>(vm: &Vm, ci: u32, cache: &'c mut LineCache) -> &'c [(usize, usize)] {
    let Some(src) = vm.code_obj(ci).map(|c| c.source) else {
        return &[];
    };
    let i = if let Some(i) = cache.iter().position(|(k, _)| *k == src) {
        i
    } else {
        let text = vm.source_by_index(src).map_or("", |s| s.text.as_str());
        let ranges = mm_compile::source_line_ranges(text);
        cache.push((src, ranges));
        cache.len() - 1
    };
    &cache[i].1
}

fn source_line<'a>(vm: &'a Vm, ci: u32, line: u32, cache: &mut LineCache) -> Option<&'a str> {
    let &(a, b) = line_ranges(vm, ci, cache).get((line as usize).checked_sub(1)?)?;
    vm.source_of(ci)?.text.get(a..b)
}

fn format_frame(vm: &Vm, ci: u32, pc: u32, lines: &mut LineCache) -> String {
    let Some(c) = vm.code_obj(ci) else {
        return String::new();
    };
    let Some(src) = vm.source_of(ci) else {
        return String::new();
    };
    let pe = c.code.position(pc).copied();
    let line = pe.map_or(0, |p| p.pos.line);
    let mut row = format!(
        "  File \"{}\", line {}, in {}\n",
        src.name, line, c.code.name
    );
    let Some(pe) = pe else { return row };
    if line == 0 {
        return row;
    }
    let p = pe.pos;
    let nlines = line_ranges(vm, ci, lines).len();
    let end_line = p.end_line.max(p.line);
    if (end_line - p.line) as usize > nlines {
        return row;
    }
    let mut orig: Vec<String> = Vec::new();
    for l in p.line..=end_line {
        let t = source_line(vm, ci, l, lines).unwrap_or("");
        orig.push(trim_end_fast(t).to_string());
    }
    let ded = dedent(&orig);
    if ded.iter().all(|l| is_blank(l)) {
        return row;
    }
    let first = &orig[0];
    let all = &ded;
    let dedent0 = char_len(first) - char_len(&all[0]);
    let start = (p.col as usize).saturating_sub(dedent0);
    let end_dedent = char_len(&orig[orig.len() - 1]) - char_len(&all[all.len() - 1]);
    let end = (p.end_col as usize).saturating_sub(end_dedent);
    let dp_start = display_width(&all[0], start);
    let dp_end = display_width(&all[all.len() - 1], end);
    let a = pe.anchor;
    let has_anchor = a.kind != 0
        && (p.line..=end_line).contains(&a.left_line)
        && (p.line..=end_line).contains(&a.right_line);
    let (al, ar, al_off, ar_off, primary, secondary) = if has_anchor {
        let li = (a.left_line - p.line) as usize;
        let ri = (a.right_line - p.line) as usize;
        let dl = char_len(&orig[li]) - char_len(&all[li]);
        let dr = char_len(&orig[ri]) - char_len(&all[ri]);
        (
            li,
            ri,
            display_width(&all[li], (a.left_col as usize).saturating_sub(dl)),
            display_width(&all[ri], (a.right_col as usize).saturating_sub(dr)),
            '~',
            '^',
        )
    } else {
        (0, 0, 0, 0, '^', '^')
    };
    let show = if pe.no_carets {
        false
    } else if has_anchor {
        true
    } else {
        let has_before = if all[0].is_ascii() {
            let cut = start.min(all[0].len());
            !is_blank(&all[0][..cut])
        } else {
            all[0].chars().take(start).any(|c| !c.is_whitespace())
        };
        let last = &all[all.len() - 1];
        let has_after = if last.is_ascii() {
            let cut = end.min(last.len());
            !is_blank(&last[cut..])
        } else {
            last.chars().skip(end).any(|c| !c.is_whitespace())
        };
        has_before || has_after
    };
    let n = all.len();
    let mut marks = vec![0, n - 1];
    if has_anchor {
        for k in [al, ar] {
            marks.extend(k.saturating_sub(1)..=k + 1);
        }
    }
    let sig: Vec<usize> = (0..n).filter(|k| marks.contains(k)).collect();
    let mut result: Vec<String> = Vec::new();
    let output_line = |k: usize, result: &mut Vec<String>| {
        result.push(format!("{}\n", all[k]));
        if !show {
            return;
        }
        let num_spaces = char_len(&all[k]) - char_len(trim_start_fast(&all[k]));
        let num_carets = if k == n - 1 {
            dp_end
        } else {
            display_width(&all[k], char_len(&all[k]))
        };
        let mut carets = String::with_capacity(num_carets + 1);
        let lead = if k == 0 {
            num_spaces.max(dp_start)
        } else {
            num_spaces
        }
        .min(num_carets);
        push_rep(&mut carets, b' ', lead);
        if has_anchor {
            use core::cmp::Ordering;
            let a_start = match k.cmp(&al) {
                Ordering::Greater => lead,
                Ordering::Equal => al_off.max(lead).min(num_carets),
                Ordering::Less => num_carets,
            };
            let a_end = match k.cmp(&ar) {
                Ordering::Less => num_carets,
                Ordering::Equal => ar_off.max(a_start).min(num_carets),
                Ordering::Greater => a_start,
            };
            push_rep(&mut carets, primary as u8, a_start - lead);
            push_rep(&mut carets, secondary as u8, a_end - a_start);
            push_rep(&mut carets, primary as u8, num_carets - a_end);
        } else {
            push_rep(&mut carets, primary as u8, num_carets - lead);
        }
        carets.push('\n');
        result.push(carets);
    };
    for (i, &k) in sig.iter().enumerate() {
        if i > 0 {
            let diff = k - sig[i - 1];
            if diff == 2 {
                output_line(k - 1, &mut result);
            } else if diff > 2 {
                result.push(format!("...<{} lines>...\n", diff - 1));
            }
        }
        output_line(k, &mut result);
    }
    let lines: Vec<String> = result
        .iter()
        .map(|l| l.trim_end_matches('\n').to_string())
        .collect();
    for l in dedent(&lines) {
        row.push_str("    ");
        row.push_str(&l);
        row.push('\n');
    }
    row
}

fn format_tb(vm: &mut Vm, exc: Value, room: usize) -> String {
    let mut entries = vm.tb_entries(exc);
    if entries.is_empty() {
        return String::new();
    }
    entries.reverse();
    let mut out = String::from("Traceback (most recent call last):\n");
    let mut last: Option<(u32, u32, String)> = None;
    let mut count = 0usize;
    let mut lines = LineCache::new();
    for (ci, pc) in entries {
        if out.len() > room {
            vm.set_report_cut();
            return out;
        }
        let (file, line, name) = frame_key(vm, ci, pc);
        let key = (vm.code_obj(ci).map_or(0, |c| c.source), line, name.clone());
        if last
            .as_ref()
            .is_none_or(|(s, l, n)| (*s, *l, n.as_str()) != (key.0, key.1, key.2.as_str()))
        {
            if count > RECURSIVE_CUTOFF {
                let c = count - RECURSIVE_CUTOFF;
                let _ = writeln!(
                    out,
                    "  [Previous line repeated {c} more time{}]",
                    if c > 1 { "s" } else { "" }
                );
            }
            last = Some(key);
            count = 0;
        }
        count += 1;
        if count > RECURSIVE_CUTOFF {
            continue;
        }
        let _ = file;
        out.push_str(&format_frame(vm, ci, pc, &mut lines));
    }
    if count > RECURSIVE_CUTOFF {
        let c = count - RECURSIVE_CUTOFF;
        let _ = writeln!(
            out,
            "  [Previous line repeated {c} more time{}]",
            if c > 1 { "s" } else { "" }
        );
    }
    out
}

fn syntax_lines(vm: &mut Vm, exc: Value, t: &str) -> String {
    let mut out = String::new();
    let [file, line, offset, text, end_line, end_offset] = [
        "filename",
        "lineno",
        "offset",
        "text",
        "end_lineno",
        "end_offset",
    ]
    .map(|a| vm.syntax_attr(exc, a));
    let mut suffix = String::new();
    if line != Value::NONE {
        let f = if vm.truthy(file) {
            vm.vm_stringify(file).map_or_default(|s| s.text)
        } else {
            String::from("<string>")
        };
        let l = vm.vm_stringify(line).map_or_default(|s| s.text);
        let _ = writeln!(out, "  File \"{f}\", line {l}");
    } else if file != Value::NONE {
        let f = vm.vm_stringify(file).map_or_default(|s| s.text);
        suffix = format!(" ({f})");
    }
    let mut cut = false;
    let report_cap = vm.report_cap();
    if Vm::is_str(text) {
        let full = vm.str_ref(text);
        let body = full.trim_end_matches('\n');
        let ltext = body.trim_start_matches([' ', '\n', '\x0c']);
        let rtext = body.chars().count();
        let lstart = rtext - ltext.chars().count();
        let room = report_len(report_cap, out.len(), ltext);
        cut = room < ltext.len();
        let ltext = &ltext[..room];
        if offset == Value::NONE {
            let _ = writeln!(out, "    {ltext}");
        } else if let Some(mut off) = offset.as_int() {
            let len = full.chars().count() as i64;
            let rlen = rtext as i64;
            let mut end = if line == end_line {
                end_offset.as_int().filter(|&e| e != 0).unwrap_or(off)
            } else {
                rlen + 1
            };
            if len > 0 && off > len {
                off = rlen + 1;
            }
            if len > 0 && end > len {
                end = rlen + 1;
            }
            if off >= end || end < 0 {
                end = off + 1;
            }
            let spaces = lstart as i64;
            let (col, end_col) = (off - 1 - spaces, end - 1 - spaces);
            let _ = writeln!(out, "    {ltext}");
            if col >= 0 {
                let pad: String = ltext
                    .chars()
                    .take(usize::try_from(col).unwrap_or(0))
                    .map(|c| if c.is_whitespace() { c } else { ' ' })
                    .collect();
                let mut n = usize::try_from(end_col - col).unwrap_or(0);
                if vm.heap.would_fit(n as u64) {
                    if n > report_cap {
                        n = report_cap;
                        cut = true;
                    }
                    out.push_str("    ");
                    out.push_str(&pad);
                    out.extend(core::iter::repeat_n('^', n));
                    out.push('\n');
                } else {
                    vm.heap.take_refused();
                }
            }
        }
    }
    if cut {
        vm.set_report_cut();
    }
    let msg = vm.syntax_attr(exc, "msg");
    let msg = if vm.truthy(msg) {
        vm.vm_stringify(msg).map_or_default(|s| s.text)
    } else {
        String::from("<no detail available>")
    };
    let _ = write!(out, "{t}: {msg}{suffix}");
    out
}

fn final_line(vm: &mut Vm, exc: Value, room: usize) -> (String, bool) {
    let with_tb = !vm.tb_entries(exc).is_empty();
    let mut cut = false;
    let cap = vm.report_cap();
    vm.set_report_cap(cap.min(room));
    let mut line = if vm.exc_type(exc).is_subclass(T::SyntaxError) {
        let c = vm.vslot(exc, exc_slot::TYPE);
        let t = vm.class_report_name(c);
        syntax_lines(vm, exc, &t)
    } else {
        let (t, msg) = vm.exception_parts(exc);
        let hint = hint_of(vm, exc, with_tb);
        let mut line = if msg.is_empty() {
            t
        } else {
            format!("{t}: {msg}")
        };
        if Vm::is_str(hint) {
            let h = vm.str_ref(hint);
            let n = report_len(room, line.len(), h);
            cut = n < h.len();
            line.push_str(&h[..n]);
        } else if forgot_await(vm, exc) {
            line.push_str(AWAIT_HINT);
        }
        line
    };
    vm.set_report_cap(cap);
    line.push('\n');
    if let Some(k) = vm.find_interned("__notes__")
        && let Some(notes) = vm.inst_get(exc, k)
    {
        'notes: for &w in vm.seq_words(notes) {
            let n = vm.unbx(Value::from_bits(w).unwrap_or(Value::UNDEFINED));
            if !Vm::is_str(n) {
                continue;
            }
            for l in vm.str_ref(n).split('\n') {
                let k = report_len(room, line.len(), l);
                if line.len() > room || k < l.len() {
                    cut = true;
                }
                if line.len() > room {
                    break 'notes;
                }
                line.push_str(&l[..k]);
                line.push('\n');
            }
        }
    }
    (line, cut)
}

fn render_into(vm: &mut Vm, exc: Value, out: &mut String, keep_end: bool) {
    let emit = |out: &mut String, text: &str, limit: usize| {
        for line in text.split_inclusive('\n') {
            if out.len() > limit {
                return true;
            }
            let n = report_len(limit, out.len(), line);
            out.push_str(&line[..n]);
            if n < line.len() {
                return true;
            }
        }
        false
    };
    let cap = vm.report_cap();
    let walk = if keep_end { cap / 4 } else { cap };
    let mut chain: Vec<(Option<&str>, Value)> = Vec::new();
    let mut seen = NativeIds::default();
    let mut e = exc;
    let _ = seen.insert(&mut vm.heap, e);
    while e.is_obj_kind(ty::EXC as u8) {
        let cause = vm.vslot(e, exc_slot::CAUSE);
        let context = vm.vslot(e, exc_slot::CONTEXT);
        let suppress = e
            .as_obj()
            .is_some_and(|r| vm.raw(r, exc_slot::FLAGS) & 1 != 0);
        let (link, next) = if cause.is_obj_kind(ty::EXC as u8) {
            (
                "\nThe above exception was the direct cause of the following exception:\n\n",
                cause,
            )
        } else if context.is_obj_kind(ty::EXC as u8) && !suppress {
            (
                "\nDuring handling of the above exception, another exception occurred:\n\n",
                context,
            )
        } else {
            ("", Value::NONE)
        };
        let ok =
            next.is_obj_kind(ty::EXC as u8) && seen.insert(&mut vm.heap, next).unwrap_or(false);
        chain.push((if ok { Some(link) } else { None }, e));
        if !ok {
            break;
        }
        e = next;
    }
    for i in (0..chain.len()).rev() {
        let (m, ex) = chain[i];
        let last = keep_end && i == 0;
        let steps = vm.bump_report_steps();
        if out.len() > walk || vm.report_stop(0, steps > 64) {
            vm.set_report_cut();
        }
        if !vm.report_is_cut() {
            if let Some(m) = m
                && emit(out, m, walk)
            {
                vm.set_report_cut();
            }
            let tb = format_tb(vm, ex, walk.saturating_sub(out.len()));
            if emit(out, &tb, walk) {
                vm.set_report_cut();
            }
        }
        if vm.report_is_cut() {
            if !keep_end {
                return;
            }
            if !last {
                continue;
            }
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("... [more omitted]\n");
        }
        let limit = if last { cap / 2 } else { walk };
        let (line, cut) = final_line(vm, ex, limit.saturating_sub(out.len()));
        if emit(out, &line, limit) || cut {
            vm.set_report_cut();
            if last {
                out.push_str(" ... [more omitted]");
            }
        }
    }
}

/// Hook for [`Vm::render_exception`].
pub(crate) fn render_exception(vm: &mut Vm, exc: Value, keep_end: bool) -> String {
    let mut out = String::new();
    render_into(vm, exc, &mut out, keep_end);
    vm.report_stop(out.len(), false);
    out
}

/// `traceback._extract(tb, limit)`.
pub(crate) fn tb_extract(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (tb, limit) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    let mut frames = Vec::new();
    if let Some((exc, k)) = vm.traceback_parts(tb) {
        let entries = vm.tb_entries(exc);
        vm.burn(entries.len() as u64);
        let mut lines = LineCache::new();
        for &(ci, pc) in entries.iter().take(k.saturating_add(1)).rev() {
            let text = format_frame(vm, ci, pc, &mut lines);
            if text.is_empty() {
                continue;
            }
            let (file, line, name) = frame_key(vm, ci, pc);
            let src = source_line(vm, ci, line, &mut lines).map(|l| String::from(l.trim()));
            frames.push((file, line, name, src, text));
        }
    }
    if limit != Value::NONE {
        let Some(n) = vm.int_of_o(limit) else {
            return Err(vm.err(T::TypeError, "limit must be an integer or None"));
        };
        let count = usize::try_from(n.unsigned_abs()).unwrap_or(usize::MAX);
        if n >= 0 {
            frames.truncate(count);
        } else {
            frames.drain(..frames.len().saturating_sub(count));
        }
    }
    let mut out = Vec::with_capacity(frames.len());
    for (file, line, name, src, text) in frames {
        let parts = [
            vm.new_str(&file)?,
            vm.new_int(i64::from(line))?,
            vm.new_str(&name)?,
            match src {
                Some(s) => vm.new_str(&s)?,
                None => Value::NONE,
            },
            vm.new_str(&text)?,
        ];
        out.push(vm.alloc_tuple(&parts)?);
    }
    vm.new_list(&out)
}

/// `traceback._hint(exc, with_tb)`.
pub(crate) fn tb_hint(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = vm.arg_o(&a, 0);
    if !e.is_obj_kind(ty::EXC as u8) {
        return Ok(Value::NONE);
    }
    let with_tb = vm.truthy(vm.arg_o(&a, 1));
    let hint = hint_of(vm, e, with_tb);
    if hint == Value::NONE && forgot_await(vm, e) {
        return vm.new_str(AWAIT_HINT);
    }
    Ok(hint)
}
