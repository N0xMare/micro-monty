//! Cold host stub rendering and record constructor compiled at `opt-level = "z"`.

use alloc::{format, string::String, vec::Vec};
use core::fmt::Write as _;
use mm_core::Value;
use mm_engine::host::hostfn_slot;
use mm_engine::types::{T, ty};
use mm_engine::vm::{CallArgs, Raised, Vm};
use mm_engine::{HostClass, HostException, HostModule, HostSignature, HostValue, ParamKind};

/// The `.pyi` stub text of host module `m`, rendered lazily on demand.
#[must_use]
pub fn render_module_stub(m: &HostModule) -> String {
    let mut text = String::from("from typing import Any\n\n");
    for (k, v) in &m.constants {
        let _ = writeln!(text, "{k}: {}", type_of(v));
    }
    for e in &m.exceptions {
        write_exception_stub(&mut text, e);
    }
    for c in &m.classes {
        write_class_stub(&mut text, c);
    }
    for f in m.functions.iter().filter(|f| !f.name.contains('.')) {
        write_sig_stub(&mut text, f, None, "");
    }
    text
}

/// Appends `doc` as a triple-quoted Python string literal to `out`.
fn write_docstring(out: &mut String, doc: &str) {
    out.push_str("\"\"\"");
    let escaped = doc.replace('\\', "\\\\").replace("\"\"\"", "\\\"\\\"\\\"");
    out.push_str(&escaped);
    out.push_str("\"\"\"");
}

/// Appends the stub of host exception class `e` to `out`.
fn write_exception_stub(out: &mut String, e: &HostException) {
    let _ = writeln!(out, "class {}({}):", e.name, e.base.name());
    if !e.doc.is_empty() {
        out.push_str("    ");
        write_docstring(out, &e.doc);
        out.push('\n');
    }
    out.push_str("    tool: str | None\n    data: Any\n");
}

/// Appends the stub of host class `c` to `out`.
fn write_class_stub(out: &mut String, c: &HostClass) {
    let _ = writeln!(out, "class {}:", c.name);
    if !c.doc.is_empty() {
        out.push_str("    ");
        write_docstring(out, &c.doc);
        out.push('\n');
    }
    for (f, a) in &c.fields {
        let _ = writeln!(out, "    {f}: {}", if a.is_empty() { "Any" } else { a });
    }
    out.push_str("    def __init__(self");
    for (f, a) in &c.fields {
        let _ = write!(out, ", {f}: {}", if a.is_empty() { "Any" } else { a });
    }
    out.push_str(") -> None: ...\n");
    for sig in &c.methods {
        write_sig_stub(out, sig, Some("self"), "    ");
    }
}

/// Appends the `def` stub of `sig` at `indent` to `out`.
fn write_sig_stub(out: &mut String, sig: &HostSignature, receiver: Option<&str>, indent: &str) {
    let _ = write!(out, "{indent}def {}(", sig.name);
    let mut first = true;
    let mut sep = |out: &mut String| {
        if !first {
            out.push_str(", ");
        }
        first = false;
    };
    if let Some(r) = receiver {
        sep(out);
        out.push_str(r);
    }
    let mut star = false;
    for p in &sig.params {
        if p.kind == ParamKind::KeywordOnly && !star {
            sep(out);
            out.push('*');
            star = true;
        }
        sep(out);
        let starred = matches!(p.kind, ParamKind::VarPositional | ParamKind::VarKeyword);
        match p.kind {
            ParamKind::VarPositional => out.push('*'),
            ParamKind::VarKeyword => out.push_str("**"),
            _ => {}
        }
        out.push_str(&p.name);
        let annotation = if p.annotation.is_empty() && starred {
            "Any"
        } else {
            &p.annotation
        };
        if !annotation.is_empty() {
            let _ = write!(out, ": {annotation}");
        }
        if p.default.is_some() {
            out.push_str(if annotation.is_empty() {
                "=..."
            } else {
                " = ..."
            });
        }
    }
    let returns = if sig.returns.is_empty() {
        "Any"
    } else {
        &sig.returns
    };
    let _ = write!(out, ") -> {returns}:");
    if sig.doc.is_empty() {
        out.push_str(" ...\n");
    } else {
        let _ = write!(out, "\n{indent}    ");
        write_docstring(out, &sig.doc);
        out.push('\n');
    }
}

/// A host value's type for a stub.
fn type_of(v: &HostValue) -> &str {
    match v {
        HostValue::None => "None",
        HostValue::Bool(_) => "bool",
        HostValue::Int(_) | HostValue::BigInt(_) => "int",
        HostValue::Float(_) => "float",
        HostValue::Str(_) => "str",
        HostValue::Bytes(_) => "bytes",
        HostValue::List(_) => "list[Any]",
        HostValue::Dict(_) => "dict[str, Any]",
        HostValue::Record { .. } | HostValue::Tuple(_) => "tuple[Any, ...]",
        HostValue::Object { class, .. } => class,
        _ => "Any",
    }
}

/// Renders the stub for attribute `attr` of host module `m` (a function,
/// class, method or exception), if defined.
fn attr_stub(m: &HostModule, attr: &str) -> Option<String> {
    if let Some((cls, meth)) = attr.split_once('.') {
        let sig = m
            .classes
            .iter()
            .find(|c| c.name == cls)?
            .methods
            .iter()
            .find(|s| s.name == meth)?;
        let mut out = String::new();
        write_sig_stub(&mut out, sig, Some("self"), "");
        return Some(out);
    }
    if let Some(sig) = m.functions.iter().find(|s| s.name == attr) {
        let mut out = String::new();
        write_sig_stub(&mut out, sig, None, "");
        return Some(out);
    }
    if let Some(c) = m.classes.iter().find(|c| c.name == attr) {
        let mut out = String::new();
        write_class_stub(&mut out, c);
        return Some(out);
    }
    if let Some(e) = m.exceptions.iter().find(|e| e.name == attr) {
        let mut out = String::new();
        write_exception_stub(&mut out, e);
        return Some(out);
    }
    None
}

/// `_mm.host_help(obj)`: the stub of a host function, class, exception or
/// module, or `None` for anything else (`help()` prints it). Rendered lazily
/// on demand from the registered host module.
pub(crate) fn mm_host_help(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let obj = vm.arg_o(&a, 0);
    let text = if obj.is_obj_kind(ty::HOSTFN as u8) {
        let call = vm.str_ref(vm.vslot(obj, hostfn_slot::CALL_NAME));
        vm.host_owner(call)
            .and_then(|(m, attr)| attr_stub(&m.def, &attr))
    } else if obj.is_obj_kind(ty::MODULE as u8) {
        let name = vm.module_name(obj);
        vm.host_modules_slice()
            .iter()
            .find(|m| m.def.name == name)
            .map(|m| render_module_stub(&m.def))
    } else {
        // A host class or exception class: its key in `_host_defs`.
        let defs = vm
            .find_interned("_host_defs")
            .and_then(|k| vm.dict_get_str(vm.prelude_globals(), k));
        let key = defs.and_then(|d| {
            vm.dict_items_vec(d)
                .into_iter()
                .find(|&(_, v)| v == obj)
                .map(|(k, _)| k)
        });
        key.filter(|&k| Vm::is_str(k)).and_then(|k| {
            let (m, attr) = vm.host_owner(vm.str_ref(k))?;
            attr_stub(&m.def, &attr)
        })
    };
    match text {
        Some(t) => vm.new_str(&t),
        None => Ok(Value::NONE),
    }
}

/// `_mm.rec_new(spec, *args, **kwds)`, a host class or host record class's
/// `__new__` bound to `(name, fields)`: binds arguments by position and
/// keyword with CPython's rules and messages, validates `cls` is `tuple` or
/// a `tuple` subclass, and allocates the instance directly in Rust.
pub(crate) fn rec_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if a.n == 0 {
        return Err(vm.err(T::TypeError, "rec_new() missing spec"));
    }
    let spec = vm.arg_o(&a, 0);
    if !spec.is_obj_kind(ty::TUPLE as u8) || vm.tuple_len(spec) != 2 {
        return Err(vm.err(T::TypeError, "invalid record __new__ spec"));
    }
    let cname = vm.vslot(spec, 0);
    let field_names = vm.vslot(spec, 1);
    if !Vm::is_str(cname) || !field_names.is_obj_kind(ty::TUPLE as u8) {
        return Err(vm.err(T::TypeError, "invalid record __new__ spec"));
    }
    let nfields = vm.tuple_len(field_names);
    let kw = vm.kwarg(&a, 0);
    let (cls, vals) = if kw == Value::UNDEFINED && a.n as usize == 2 + nfields {
        // Positional fast path: exact arity, no kwargs.
        let cls = vm.arg_o(&a, 1);
        let vals: Vec<Value> = (0..nfields)
            .map(|i| vm.arg_o(&a, u32::try_from(2 + i).unwrap_or(u32::MAX)))
            .collect();
        (cls, vals)
    } else {
        let scratch = (a.base + a.n).max(if a.kw == u32::MAX { 0 } else { a.kw + 1 }) as usize;
        // Charge stack slots before allocating `fields`/`names` (forged snapshot safety).
        vm.vm_ensure_stack(scratch + 1 + nfields + 1)?;
        let mut fields = Vec::with_capacity(nfields);
        for i in 0..nfields {
            let f = vm.vslot(field_names, u32::try_from(i).unwrap_or(u32::MAX));
            if !Vm::is_str(f) {
                return Err(vm.err(T::TypeError, "invalid record __new__ spec"));
            }
            fields.push(String::from(vm.str_ref(f)));
        }
        let cls_param = if fields.iter().any(|f| f == "_cls") {
            "_host_cls"
        } else {
            "_cls"
        };
        let mut names = Vec::with_capacity(1 + nfields);
        names.push(String::from(cls_param));
        names.extend(fields);
        let pspec = mm_compile::bytecode::ParamSpec {
            argcount: u32::try_from(1 + nfields).unwrap_or(u32::MAX),
            ..mm_compile::bytecode::ParamSpec::default()
        };
        let pos: Vec<Value> = (1..a.n).map(|i| vm.arg_o(&a, i)).collect();
        let mut kws = Vec::new();
        if kw != Value::UNDEFINED {
            if !kw.is_obj_kind(ty::DICT as u8) {
                return Err(vm.err(T::TypeError, "keywords must be a mapping"));
            }
            for (k, v) in vm.dict_items_vec(kw) {
                if !Vm::is_str(k) {
                    return Err(vm.err(T::TypeError, "keywords must be strings"));
                }
                kws.push((k, v));
            }
        }
        let qname = format!("{}.__new__", vm.str_ref(cname));
        vm.vm_bind_params(
            &qname,
            &names,
            &pspec,
            Value::NONE,
            Value::NONE,
            &pos,
            &kws,
            scratch,
            None,
        )?;
        let cls = vm.stack_get(scratch).unwrap_or(Value::NONE);
        let vals = vm.stack_slice(scratch + 1..scratch + 1 + nfields).to_vec();
        (cls, vals)
    };
    let tobj = vm.type_obj(T::tuple);
    if !Vm::is_type(cls) {
        let msg = format!(
            "tuple.__new__(X): X is not a type object ({})",
            vm.type_name(cls)
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    if cls != tobj && !(Vm::is_class(cls) && vm.subclass_of(cls, tobj)) {
        let name = String::from(vm.class_name(cls));
        let msg = format!("tuple.__new__({name}): {name} is not a subtype of tuple");
        return Err(vm.err(T::TypeError, &msg));
    }
    let tup = vm.alloc_tuple(&vals)?;
    if cls == tobj {
        Ok(tup)
    } else {
        vm.new_bx(cls, tup)
    }
}
