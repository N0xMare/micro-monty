//! Cold standalone builtins, object/exception/range/stream/sys methods, and
//! `_mm` helpers compiled at `opt-level = "z"`.

use alloc::{format, string::String, vec::Vec};
use core::cmp::Ordering;
use mm_core::Value;
use mm_engine::bigint::Big;
use mm_engine::builtins::{bi_locals, bi_repr, own_self, plain_unicode_error, unicode_self};
use mm_engine::class::{Dn, cls, f as cls_f};
use mm_engine::cont::{Cont, check};
use mm_engine::intops::{div_ns, mul_ns};
use mm_engine::modules::module_slot;
use mm_engine::nstep;
use mm_engine::scratch::NativeText;
use mm_engine::types::{T, ty};
use mm_engine::vm::{CallArgs, DICT_WALK, HDR, Raised, Stream, Vm, exc_slot};

// ------------------------------------------------------------ numeric / text

pub(crate) fn bi_round(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    let nd = vm.arg_o(&a, 1);
    let dargs: &[Value] = if nd == Value::UNDEFINED || nd == Value::NONE {
        &[]
    } else {
        &[nd]
    };
    if let Some(r) = vm.dunder_call(v, Dn::Round, dargs, Cont::None)? {
        return Ok(r);
    }
    let v = vm.unbx(v);
    if !Vm::is_heap_int(v) && vm.int_of_o(v).is_none() && v.as_float().is_none() {
        let msg = format!("type {} doesn't define __round__ method", vm.type_name(v));
        return Err(vm.err(T::TypeError, &msg));
    }
    let nd = if nd == Value::UNDEFINED || nd == Value::NONE {
        None
    } else {
        Some(vm.ssize_arg(nd)?)
    };
    if Vm::is_heap_int(v) {
        let b = vm.big_of(v).unwrap_or_default();
        let Some(n) = nd.filter(|&n| n < 0) else {
            return Ok(v);
        };
        if n.unsigned_abs() > b.bit_length() {
            return vm.new_int(0);
        }
        let (k, lb) = (n.unsigned_abs(), b.mag.len() as u64);
        let lp = (k * 3322 / 1000).div_ceil(32) + 1;
        vm.work_room(
            div_ns(lb, lp)
                .saturating_add(mul_ns(lb.saturating_sub(lp) + 1, lp))
                .saturating_add(mul_ns(lp / 2 + 1, lp / 2 + 1).saturating_mul(2)),
        )?;
        let p = Big::from_i64(10).pow(k);
        let (q, r) = b.divmod_floor(&p);
        let twice = r.shl(1);
        let up = match twice.cmp(&p) {
            Ordering::Greater => true,
            Ordering::Equal => q.bit(0),
            Ordering::Less => false,
        };
        let q = if up { q.add(&Big::from_i64(1)) } else { q };
        return vm.new_big(&q.mul(&p));
    }
    if let Some(i) = vm.int_of_o(v) {
        let Some(n) = nd else { return vm.new_int(i) };
        if n >= 0 {
            return vm.new_int(i);
        }
        let p = 10i128
            .checked_pow(u32::try_from(-n).unwrap_or(40))
            .unwrap_or(i128::MAX);
        let x = i128::from(i);
        let q = x.div_euclid(p);
        let r = x.rem_euclid(p);
        let q = if 2 * r > p || (2 * r == p && q % 2 != 0) {
            q + 1
        } else {
            q
        };
        return vm.int_from_i128(q * p);
    }
    let f = v.as_float().unwrap_or_default();
    match nd {
        None => {
            if !f.is_finite() {
                return Err(vm.err(
                    if f.is_nan() {
                        T::ValueError
                    } else {
                        T::OverflowError
                    },
                    if f.is_nan() {
                        "cannot convert float NaN to integer"
                    } else {
                        "cannot convert float infinity to integer"
                    },
                ));
            }
            let fl = mm_engine::ops::floor(f);
            let diff = f - fl;
            let r = if diff > 0.5 || (diff == 0.5 && fl % 2.0 != 0.0) {
                fl + 1.0
            } else {
                fl
            };
            vm.new_big(&Big::from_f64(r))
        }
        Some(n) => {
            if !f.is_finite() || n > 323 {
                return Ok(v);
            }
            if n < -308 {
                return Ok(Value::float(0.0 * f));
            }
            let s = if n >= 0 {
                format!("{:.*}", usize::try_from(n).unwrap_or(0), f)
            } else {
                let bits = f.to_bits();
                let exp = ((bits >> 52) & 0x7FF) as i64;
                let (mant, e) = match exp {
                    0 => (bits & ((1 << 52) - 1), -1074),
                    _ => ((bits & ((1 << 52) - 1)) | (1 << 52), exp - 1075),
                };
                let p = Big::from_i64(10).pow(n.unsigned_abs());
                let m = Big::from_u64(mant, false);
                let (num, den) = if e >= 0 {
                    (m.shl(e.unsigned_abs()), p.clone())
                } else {
                    (m, p.shl(e.unsigned_abs()))
                };
                let (q, r) = num.divmod_floor(&den);
                let up = match r.shl(1).cmp(&den) {
                    Ordering::Greater => true,
                    Ordering::Equal => q.bit(0),
                    Ordering::Less => false,
                };
                let q = if up { q.add(&Big::from_i64(1)) } else { q };
                let Some(r) = q.mul(&p).to_f64() else {
                    return Err(vm.err(T::OverflowError, "rounded value too large to represent"));
                };
                return Ok(Value::float(Vm::vm_copysign(r, f)));
            };
            Ok(Value::float(s.parse().unwrap_or(f)))
        }
    }
}

pub(crate) fn bi_divmod(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (x, y) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    let num = |v: Value| Vm::is_intlike(v) || v.is_float();
    if vm.user_class(x).is_some() || vm.user_class(y).is_some() {
        return Err(vm.need_py());
    }
    if !num(x) || !num(y) {
        return Err(vm.err(
            T::TypeError,
            &format!(
                "unsupported operand type(s) for divmod(): '{}' and '{}'",
                vm.type_name(x),
                vm.type_name(y)
            ),
        ));
    }
    if (Vm::is_heap_int(x) || Vm::is_heap_int(y))
        && let (Some(p), Some(q)) = (vm.big_of(x), vm.big_of(y))
        && !q.is_zero()
    {
        return vm.big_divmod(&p, &q);
    }
    let q = vm.binop(mm_compile::ast::BinOp::FloorDiv, x, y, false)?;
    let r = vm.binop(mm_compile::ast::BinOp::Mod, x, y, false)?;
    vm.alloc_tuple(&[q, r])
}

pub(crate) fn bi_pow(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (x, y, m) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1), vm.arg_o(&a, 2));
    if m == Value::UNDEFINED || m == Value::NONE {
        return vm.binop(mm_compile::ast::BinOp::Pow, x, y, false);
    }
    if [x, y, m].iter().any(|&v| vm.user_class(v).is_some()) {
        return Err(vm.need_py());
    }
    if let (Some(b), Some(e), Some(md)) = (vm.big_of(x), vm.big_of(y), vm.big_of(m)) {
        return vm.big_modpow(&b, &e, &md);
    }
    if x.is_float() || y.is_float() || m.is_float() {
        return Err(vm.err(
            T::TypeError,
            "pow() 3rd argument not allowed unless all arguments are integers",
        ));
    }
    let msg = format!(
        "unsupported operand type(s) for ** or pow(): '{}', '{}', '{}'",
        String::from(vm.type_name(x)),
        String::from(vm.type_name(y)),
        vm.type_name(m)
    );
    Err(vm.err(T::TypeError, &msg))
}

pub(crate) fn bi_chr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    let i = if Vm::is_heap_int(v) {
        -1
    } else {
        vm.int_arg(v, "chr")?
    };
    match u32::try_from(i).ok().and_then(char::from_u32) {
        Some(c) => {
            let mut b = [0u8; 4];
            vm.new_str(c.encode_utf8(&mut b))
        }
        None if (0xD800..=0xDFFF).contains(&i) => Err(vm.vm_surrogate("chr()", i)),
        None => Err(vm.err(T::ValueError, "chr() arg not in range(0x110000)")),
    }
}

pub(crate) fn bi_ord(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let mut v = vm.arg_o(&a, 0);
    if let Some(b) = vm.backing(v)
        && (Vm::is_str(b) || Vm::is_bytes_like(b))
    {
        v = b;
    }
    if Vm::is_bytes_like(v) {
        return match *vm.bytes_data(v) {
            [c] => vm.new_int(i64::from(c)),
            ref d => {
                let msg = format!(
                    "ord() expected a character, but string of length {} found",
                    d.len()
                );
                Err(vm.err(T::TypeError, &msg))
            }
        };
    }
    if !Vm::is_str(v) {
        return Err(vm.err(
            T::TypeError,
            &format!(
                "ord() expected string of length 1, but {} found",
                vm.type_name(v)
            ),
        ));
    }
    let n = vm.str_len(v);
    if n != 1 {
        return Err(vm.err(
            T::TypeError,
            &format!("ord() expected a character, but string of length {n} found"),
        ));
    }
    let c = vm.str_ref(v).chars().next().map_or(0, |c| c as u32);
    vm.new_int(i64::from(c))
}

// ------------------------------------------------------------ property

fn prop_copy(vm: &mut Vm, a: &CallArgs, i: u32) -> Result<Value, Raised> {
    let p = vm.arg_o(a, 0);
    let mut parts = [Value::NONE; 4];
    for (k, x) in parts.iter_mut().enumerate() {
        *x = vm.vslot(p, u32::try_from(k).unwrap_or(0));
    }
    parts[i as usize] = vm.arg_o(a, 1);
    let r = {
        let res = vm.heap.alloc_init(ty::PROPERTY, 0, &parts, &[]);
        vm.hx(res)
    }?;
    Ok(Value::from_ref(r, ty::PROPERTY as u8))
}

pub(crate) fn prop_getter(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    prop_copy(vm, &a, 0)
}

pub(crate) fn prop_setter(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    prop_copy(vm, &a, 1)
}

pub(crate) fn prop_deleter(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    prop_copy(vm, &a, 2)
}

// ------------------------------------------------------------ object / type

pub(crate) fn object_repr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    let s = if v.is_obj_kind(ty::EXC as u8) {
        let args = vm.vslot(v, exc_slot::ARGS);
        let n = args.as_obj().map_or(0, |r| vm.obj_len(r));
        for i in 0..n {
            let x = vm.vslot(args, i);
            if vm.vm_text_needs_py(x) {
                return Err(vm.need_py());
            }
        }
        let mut out = NativeText::default();
        let len = vm.type_name(v).len();
        out.reserve(vm, len)?;
        out.text.push_str(vm.type_name(v));
        if n == 1 {
            out.push(vm, "(")?;
            let text = vm.vm_repr(vm.vslot(args, 0))?;
            out.push(vm, &text)?;
            drop(text);
            out.push(vm, ")")?;
        } else {
            let text = vm.vm_repr(args)?;
            out.push(vm, &text)?;
        }
        out
    } else if v.is_obj_kind(ty::INST as u8) {
        let c = vm.class_of(v);
        let name = vm.vm_class_repr_name(c);
        let addr = 0x7f00_0000_0000_u64 + (u64::from(v.as_obj().map_or(0, mm_core::Ref::raw)) << 3);
        let mut out = NativeText::default();
        out.push(vm, "<")?;
        out.push(vm, &name)?;
        out.push(vm, " object at 0x")?;
        out.push(vm, &format!("{addr:x}"))?;
        out.push(vm, ">")?;
        out
    } else {
        vm.vm_repr(v)?
    };
    vm.new_str(&s)
}

pub(crate) fn object_str(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    if let Some(r) = vm.dunder_call(v, Dn::Repr, &[], Cont::Check(check::REPR))? {
        return Ok(r);
    }
    bi_repr(vm, a)
}

pub(crate) fn object_format(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (v, spec) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    let spec = if Vm::is_str(vm.unbx(spec)) {
        vm.unbx(spec)
    } else {
        spec
    };
    let fl = vm.uflags(v);
    let own_str = vm.str_ref(spec).is_empty()
        && (fl & cls_f::STR != 0 || fl & cls_f::REPR != 0 && !Vm::is_str(vm.unbx(v)));
    if Vm::is_str(spec)
        && !own_str
        && matches!(vm.type_of(vm.unbx(v)), T::int | T::bool | T::float | T::str)
    {
        let v = if Vm::is_str(vm.unbx(v)) {
            v
        } else {
            vm.unbx(v)
        };
        return vm.vm_format_str_value(v, spec);
    }
    if Vm::is_str(spec) && !vm.str_ref(spec).is_empty() {
        let msg = format!(
            "unsupported format string passed to {}.__format__",
            vm.type_name(v)
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    if vm.uflags(v) & (cls_f::STR | cls_f::REPR) != 0 {
        let m = if vm.uflags(v) & cls_f::STR != 0 {
            Dn::Str
        } else {
            Dn::Repr
        };
        if let Some(r) = vm.dunder_call(v, m, &[], Cont::Check(check::STR))? {
            return Ok(r);
        }
    }
    let s = vm.vm_stringify(v)?;
    vm.new_str(&s)
}

pub(crate) fn type_mro(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let c = own_self(vm, &a, &[ty::TYPE, ty::CLASS], T::type_, "mro")?;
    let m = vm.mro_of(c);
    vm.new_list(&m)
}

pub(crate) fn bi_vars(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if a.n == 0 {
        return bi_locals(vm, a);
    }
    let o = vm.arg_o(&a, 0);
    let k = vm.intern("__dict__")?;
    match vm.vm_getattr(o, k) {
        Err(Raised) if vm.exc_type(vm.exec.exc) == T::AttributeError => {
            Err(vm.err(T::TypeError, "vars() argument must have __dict__ attribute"))
        }
        r => r,
    }
}

pub(crate) fn bi_dir(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if a.n > 0 {
        return Err(vm.need_py());
    }
    let scope = vm.kwarg(&a, 0);
    let names = if scope.is_obj_kind(ty::TUPLE as u8) {
        let base = vm.frame_base();
        let mut bound = Vec::new();
        for (i, n) in vm.tuple_items(scope).into_iter().enumerate() {
            if base + i + HDR >= a.base as usize {
                break;
            }
            let v = vm.stack_get(base + i).unwrap_or(Value::UNDEFINED);
            let v = if v.is_obj_kind(ty::CELL as u8) {
                vm.vslot(v, 0)
            } else {
                v
            };
            if v != Value::UNDEFINED && Vm::is_str(n) && !vm.str_ref(n).starts_with('.') {
                bound.push(n);
            }
        }
        vm.new_list(&bound)?
    } else if scope.is_obj_kind(ty::DICT as u8) {
        scope
    } else {
        vm.globals_dict()
    };
    vm.prelude_request("_dir_sort", alloc::vec![names], Cont::None)
}

pub(crate) fn object_init_subclass(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let kw = vm.kwarg(&a, 0);
    if kw != Value::UNDEFINED && kw != Value::NONE && vm.dict_len(kw) > 0 {
        let c = vm.arg_o(&a, 0);
        let name = if Vm::is_class(c) {
            vm.str_ref(vm.vslot(c, cls::QUALNAME))
        } else {
            vm.class_name(c)
        };
        let msg = format!("{name}.__init_subclass__() takes no keyword arguments");
        return Err(vm.err(T::TypeError, &msg));
    }
    Ok(Value::NONE)
}

// ------------------------------------------------------------ exceptions

fn unicode_str_m(vm: &mut Vm, a: CallArgs, decode: bool) -> Result<Value, Raised> {
    let e = vm.arg_o(&a, 0);
    unicode_self(vm, e, decode, "__str__")?;
    let t = vm.alloc_tuple(&[e])?;
    vm.prelude_request("_str", alloc::vec![t], Cont::None)
}

pub(crate) fn unicode_decode_str(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    unicode_str_m(vm, a, true)
}

pub(crate) fn unicode_encode_str(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    unicode_str_m(vm, a, false)
}

pub(crate) fn mm_unicode_fields(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (e, d, t) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1), vm.arg_o(&a, 2));
    Ok(match vm.unicode_init(e, d == Value::TRUE, t)? {
        Some(i) => Value::int(i as i64).unwrap_or(Value::NONE),
        None => Value::NONE,
    })
}

pub(crate) fn mm_unicode_str(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = vm.arg_o(&a, 0);
    if a.n == 1 {
        let s = vm.unicode_str(e, false)?.unwrap_or_default();
        return vm.new_str(&s);
    }
    let i = if vm.arg_o(&a, 1) == Value::TRUE { 4 } else { 0 };
    match (vm.unicode_raw(e, 1), vm.unicode_raw(e, i)) {
        (Value::UNDEFINED, _) => vm.new_str(""),
        (_, Value::UNDEFINED) => vm.new_str("<NULL>"),
        (_, v) => Ok(v),
    }
}

pub(crate) fn exc_str_m(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if let Some(decode) = plain_unicode_error(vm, vm.arg_o(&a, 0)) {
        return unicode_str_m(vm, a, decode);
    }
    exc_str_unbound(vm, a)
}

pub(crate) fn exc_str_unbound(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = vm.arg_o(&a, 0);
    if let Some(s) = vm.syntax_str(e)? {
        return vm.new_str(&s);
    }
    let args = vm.vslot(e, exc_slot::ARGS);
    let n = vm.tuple_len(args);
    let os_error = vm.exc_type(e).is_subclass(T::OSError);
    let s = match n {
        0 => NativeText::default(),
        2..=5 if os_error => {
            let no = vm.vslot(args, 0);
            let msg = vm.vslot(args, 1);
            let mut s = NativeText::default();
            s.push(vm, "[Errno ")?;
            let text = vm.vm_stringify(no)?;
            s.push(vm, &text)?;
            drop(text);
            s.push(vm, "] ")?;
            let text = vm.vm_stringify(msg)?;
            s.push(vm, &text)?;
            drop(text);
            let f = vm.vslot(args, 2);
            if n > 2 && f != Value::NONE {
                s.push(vm, ": ")?;
                let text = vm.vm_repr(f)?;
                s.push(vm, &text)?;
                drop(text);
                let f2 = vm.vslot(args, 4);
                if n == 5 && f2 != Value::NONE {
                    s.push(vm, " -> ")?;
                    let text = vm.vm_repr(f2)?;
                    s.push(vm, &text)?;
                }
            }
            s
        }
        1 if vm.exc_type(e) == T::KeyError => vm.vm_repr(vm.vslot(args, 0))?,
        1 => {
            let x = vm.vslot(args, 0);
            if let Some(r) = vm.dunder_call(x, Dn::Str, &[], Cont::Check(check::STR))? {
                return Ok(r);
            }
            vm.vm_stringify(x)?
        }
        _ => vm.vm_repr(args)?,
    };
    vm.new_str(&s)
}

pub(crate) fn exc_with_traceback(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = own_self(vm, &a, &[ty::EXC], T::BaseException, "with_traceback")?;
    vm.set_traceback(e, vm.arg_o(&a, 1))?;
    Ok(e)
}

pub(crate) fn exc_add_note(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (e, n) = (
        own_self(vm, &a, &[ty::EXC], T::BaseException, "add_note")?,
        vm.arg_o(&a, 1),
    );
    if !Vm::is_str(n) {
        let msg = format!(
            "add_note() argument must be str, not {}",
            if n == Value::NONE {
                "None"
            } else {
                vm.type_name(n)
            }
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    let k = vm.intern("__notes__")?;
    let notes = if let Some(l) = vm.inst_get(e, k) {
        l
    } else {
        let l = vm.new_list(&[])?;
        vm.inst_set(e, k, l)?;
        l
    };
    vm.list_push(notes, n)?;
    Ok(Value::NONE)
}

pub(crate) fn mm_exc_match_part(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (e, types) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    let check = vm.arg_o(&a, 3) == Value::TRUE;
    let n = vm.tuple_len(types);
    let lo = vm
        .int_of(vm.arg_o(&a, 2))
        .and_then(|i| usize::try_from(i).ok())
        .unwrap_or(n)
        .min(n);
    let c = vm.class_of(e);
    let cost = if check { 1 } else { vm.mro_depth(c).max(1) };
    let hi = n.min(lo + (DICT_WALK as usize / cost).max(1));
    let mut next = Value::int(hi as i64).unwrap_or(Value::NONE);
    for k in lo..hi {
        let t = vm.vslot(types, k as u32);
        if check {
            let ok = (Vm::is_class(t) && vm.class_base_t(t).is_exception())
                || vm.type_of_typeobj(t).is_some_and(T::is_exception);
            if !ok {
                return Err(vm.err(
                    T::TypeError,
                    "catching classes that do not inherit from BaseException is not allowed",
                ));
            }
        } else if vm.subclass_of(c, t) {
            next = Value::NONE;
            break;
        }
    }
    vm.walked(DICT_WALK.saturating_sub(((hi - lo) * cost) as u32));
    Ok(next)
}

// ------------------------------------------------------------ streams / sys

fn write_type_error(vm: &mut Vm, x: Value) -> Raised {
    let msg = format!(
        "write() argument must be str, not {}",
        if x == Value::NONE {
            "None"
        } else {
            vm.type_name(x)
        }
    );
    vm.err(T::TypeError, &msg)
}

pub(crate) fn stream_write(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let me = vm.check_self(&a, T::TextIOWrapper, "write")?;
    let s = vm.arg_o(&a, 1);
    if !Vm::is_str(s) {
        return Err(write_type_error(vm, s));
    }
    let stream = vm.stream_of(me).unwrap_or(Stream::Stdout);
    vm.write_stream_str(stream, s);
    vm.new_int(i64::try_from(vm.str_len(s)).unwrap_or(i64::MAX))
}

pub(crate) fn stream_writelines(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let me = vm.check_self(&a, T::TextIOWrapper, "writelines")?;
    let Some(items) = vm
        .seq_items(vm.arg_o(&a, 1))
        .filter(|xs| (xs.len() as u64) < nstep::STEP_WORK)
    else {
        return Err(vm.need_py());
    };
    vm.burn(items.len() as u64);
    let stream = vm.stream_of(me).unwrap_or(Stream::Stdout);
    for x in items {
        if !Vm::is_str(x) {
            return Err(write_type_error(vm, x));
        }
        vm.write_stream_str(stream, x);
    }
    Ok(Value::NONE)
}

pub(crate) fn stream_flush(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    vm.check_self(&a, T::TextIOWrapper, "flush")?;
    Ok(Value::NONE)
}

pub(crate) fn sys_setrecursionlimit(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let n = vm.int_arg(vm.arg_o(&a, 0), "")?;
    if n < 1 {
        return Err(vm.err(
            T::ValueError,
            "recursion limit must be greater or equal than 1",
        ));
    }
    let depth = vm.vm_user_frames(vm.frame_base()) as i64 + 1;
    if n <= depth {
        let msg = format!(
            "cannot set the recursion limit to {n} at the recursion depth {depth}: the limit is too low"
        );
        return Err(vm.err(T::RecursionError, &msg));
    }
    vm.set_recursion_limit_clamped(u32::try_from(n).unwrap_or(u32::MAX));
    Ok(Value::NONE)
}

pub(crate) fn sys_getrecursionlimit(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.new_int(i64::from(vm.recursion_limit()))
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
pub(crate) fn sys_exception(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    Ok(vm.handled_exc())
}

pub(crate) fn sys_exc_info(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    let e = vm.handled_exc();
    if e == Value::NONE {
        return vm.alloc_tuple(&[Value::NONE; 3]);
    }
    let (t, tb) = (vm.class_of(e), vm.traceback_of(e)?);
    vm.alloc_tuple(&[t, e, tb])
}

// ------------------------------------------------------------ range / _mm

pub(crate) fn range_hint(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let it = vm.check_self(&a, T::range_iterator, "__length_hint__")?;
    let left = it.as_obj().map_or(0, |r| vm.raw(r, 3));
    vm.new_int128(i128::from(left))
}

pub(crate) fn range_index(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let r = vm.check_self(&a, T::range, "index")?;
    range_search(vm, r, vm.arg_o(&a, 1), 1)
}

pub(crate) fn range_count(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let r = vm.check_self(&a, T::range, "count")?;
    range_search(vm, r, vm.arg_o(&a, 1), 0)
}

fn range_search(vm: &mut Vm, r: Value, x: Value, kind: i64) -> Result<Value, Raised> {
    let pos = match vm.int_of_o(x) {
        Some(i) => {
            let (s, e, st) = vm.vm_range_parts(r);
            let inside = if st > 0 {
                s <= i && i < e
            } else {
                e < i && i <= s
            };
            let d = i128::from(i) - i128::from(s);
            (inside && d % i128::from(st) == 0).then(|| d / i128::from(st))
        }
        None if Vm::is_heap_int(x) => None,
        None => {
            let n = i128::from(vm.vm_range_len(r));
            let mut args = alloc::vec![r, x];
            for w in [0, n, i128::from(kind), 0] {
                args.push(vm.int_from_i128(w)?);
            }
            let f = vm.prelude_fn("_seq_scan_rest")?;
            return Ok(vm.request_call(f, args, Cont::None));
        }
    };
    match (kind, pos) {
        (0, _) => vm.new_int(i64::from(pos.is_some())),
        (_, Some(p)) => vm.int_from_i128(p),
        _ => Err(vm.err(T::ValueError, "range.index(x): x not in range")),
    }
}

pub(crate) fn mm_module_dict(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if a.n == 0 {
        return Ok(vm.modules_dict());
    }
    let m = vm.arg_o(&a, 0);
    if !m.is_obj_kind(ty::MODULE as u8) {
        return Err(vm.err(T::TypeError, "expected a module"));
    }
    Ok(vm.vslot(m, module_slot::DICT))
}

pub(crate) fn mm_ctx_get(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.context_dict()
}

pub(crate) fn mm_ctx_swap(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let d = vm.arg_o(&a, 0);
    if d != Value::NONE && !d.is_obj_kind(ty::DICT as u8) {
        return Err(vm.err(T::TypeError, "a context dict is required"));
    }
    Ok(vm.swap_context(d))
}

pub(crate) fn mm_ctx_copy(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.context_copy()
}

pub(crate) fn mm_nest(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let x = vm.arg_o(&a, 0);
    if a.n == 2 {
        return match x.as_obj().filter(|_| x.is_obj_kind(ty::ENUMERATE as u8)) {
            Some(r) => vm.vm_enum_item(r, vm.arg_o(&a, 1)),
            None => Ok(Value::NONE),
        };
    }
    if Vm::vm_nests(x) {
        return Ok(vm.vslot(x, 0));
    }
    let Some(t) = x.as_obj().filter(|_| x.is_obj_kind(ty::TUPLE as u8)) else {
        return Ok(Value::NONE);
    };
    let words = vm.heap.slot_words(t).unwrap_or(&[]);
    vm.burn(words.len() as u64 / 8);
    let words = vm.heap.slot_words(t).unwrap_or(&[]);
    if !words
        .iter()
        .all(|&w| Value::from_bits(w).is_some_and(Vm::vm_is_native_iter))
    {
        return Ok(Value::NONE);
    }
    let r = {
        let res = vm.heap.alloc_init(ty::ZIP, 0, &[x], &[]);
        vm.hx(res)
    }?;
    Ok(Value::from_ref(r, ty::ZIP as u8))
}
