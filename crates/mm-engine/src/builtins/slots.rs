use super::functions::invalid_attr_name;
use super::set::set_inplace;
use crate::class::Dn;
use crate::cont::Cont;
use crate::scratch::NativeValues;
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Request, Vm};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use mm_core::Value;

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn object_init(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let me = vm.arg_o(&a, 0);
    let kw = vm.kwarg(&a, 0);
    let extra = a.n > 1 || (kw != Value::UNDEFINED && vm.dict_len(kw) > 0);
    if extra {
        let c = vm.class_of(me);
        let init = vm.dn(Dn::Init)?;
        let new = vm.dn(Dn::New)?;
        let own_init = vm
            .class_lookup(c, init)
            .is_some_and(|f| f.as_native().is_none());
        let own_new = vm
            .class_lookup(c, new)
            .is_some_and(|f| f.as_native().is_none());
        // CPython's `object_init`: a class with its own `__init__` names
        // `object`, one with neither names itself.
        if own_init || !own_new {
            let msg = format!(
                "{}.__init__() takes exactly one argument (the instance to initialize)",
                if own_init { "object" } else { vm.class_name(c) }
            );
            return Err(vm.err(T::TypeError, &msg));
        }
    }
    Ok(Value::NONE)
}

// ------------------------------------------------- slot wrappers

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_getitem(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    vm.getitem(vm.arg_o(&a, 0), vm.arg_o(&a, 1))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_setitem(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    vm.setitem(vm.arg_o(&a, 0), vm.arg_o(&a, 1), vm.arg_o(&a, 2))?;
    Ok(stored(vm))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_delitem(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    vm.delitem(vm.arg_o(&a, 0), vm.arg_o(&a, 1))?;
    Ok(stored(vm))
}

/// The value of a store or deletion: `None`, or the request marker when
/// it goes on in steps (`Vm::setitem` on a long list).
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn stored(vm: &Vm) -> Value {
    if vm.exec.request.is_some() {
        Value::UNDEFINED
    } else {
        Value::NONE
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_len(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let n = vm.len_of(vm.arg_o(&a, 0))?;
    vm.new_int(i64::try_from(n).unwrap_or(i64::MAX))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_contains(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let r = vm.contains(vm.arg_o(&a, 0), vm.arg_o(&a, 1))?;
    Ok(Value::from_bool(r))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_iter(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    vm.get_iter(vm.arg_o(&a, 0))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_repr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.repr(vm.arg_o(&a, 0))?;
    vm.new_str(&s)
}

/// `str.__str__`: the text itself, a `str` even for a subclass instance.
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn str_str(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    Ok(vm.unbx(vm.arg_o(&a, 0)))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_hash(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let h = vm.hash(vm.arg_o(&a, 0))?;
    vm.new_int(h)
}

/// A rich comparison slot: `NotImplemented` unless both operands are of
/// the receiver's builtin type.
#[cfg_attr(mm_shipped, optimize(size))]
fn slot_cmp(vm: &mut Vm, a: CallArgs, opcode: u8) -> Result<Value, Raised> {
    let (x, y) = (vm.arg_o(&a, 0), vm.unbx(vm.arg_o(&a, 1)));
    let (tx, ty_) = (vm.type_of(x), vm.type_of(y));
    let same = tx == ty_
        || matches!(
            (tx, ty_),
            (T::int, T::bool)
                | (T::bool, T::int)
                | (T::float, T::int | T::bool)
                | (T::set, T::frozenset)
                | (T::frozenset, T::set)
        );
    if !same {
        return Ok(Value::NOT_IMPLEMENTED);
    }
    vm.compare(opcode, x, y)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_eq(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    slot_cmp(vm, a, mm_compile::bytecode::op::TEST_EQ)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_ne(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    slot_cmp(vm, a, mm_compile::bytecode::op::TEST_NE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_lt(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    slot_cmp(vm, a, mm_compile::bytecode::op::TEST_LT)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_le(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    slot_cmp(vm, a, mm_compile::bytecode::op::TEST_LE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_gt(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    slot_cmp(vm, a, mm_compile::bytecode::op::TEST_GT)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_ge(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    slot_cmp(vm, a, mm_compile::bytecode::op::TEST_GE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn list_init(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let l = vm.check_self(&a, T::list, "__init__")?;
    let src = vm.arg_o(&a, 1);
    // CPython's `list___init___impl`: emptied, then extended, so the list
    // read as its own source is empty. A builtin iterator or a generator,
    // which can see the list grow, is read by the prelude twin.
    if Vm::one_shot(src) || src.is_obj_kind(ty::GEN as u8) {
        return Err(vm.need_py());
    }
    vm.list_set_items(l, &[])?;
    let items = if src == Value::UNDEFINED {
        NativeValues::default()
    } else {
        vm.collect(src)?
    };
    vm.list_set_items(l, &items)?;
    Ok(Value::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_init(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let s = vm.check_self(&a, T::set, "__init__")?;
    let src = vm.arg_o(&a, 1);
    // CPython clears before reading the iterable, which may be `s`.
    if src != Value::UNDEFINED
        && !matches!(
            src.obj_kind().map(u16::from),
            Some(ty::LIST | ty::TUPLE | ty::SET | ty::DICT | ty::RANGE)
        )
    {
        return Err(vm.need_py());
    }
    vm.set_clear(s)?;
    if src == Value::UNDEFINED {
        return Ok(Value::NONE);
    }
    set_inplace(vm, mm_compile::ast::BinOp::BitOr, s, src)
}

/// `T.__new__(cls, *args, **kwargs)` for a builtin type `T` that classes
/// may extend: an instance of `cls` extending `T(*args, **kwargs)` (an
/// empty value for the mutable types, which `__init__` fills).
#[cfg_attr(mm_shipped, optimize(size))]
fn bx_type_new(vm: &mut Vm, a: CallArgs, t: T) -> Result<Value, Raised> {
    let cls = vm.arg_o(&a, 0);
    let tobj = vm.type_obj(t);
    if !Vm::is_type(cls) {
        let msg = format!(
            "{}.__new__(X): X is not a type object ({})",
            t.name(),
            String::from(vm.type_name(cls))
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    if cls != tobj && !(Vm::is_class(cls) && vm.subclass_of(cls, tobj)) {
        let msg = format!(
            "{}.__new__({}): {} is not a subtype of {}",
            t.name(),
            String::from(vm.class_name(cls)),
            String::from(vm.class_name(cls)),
            t.name()
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    let mutable = matches!(t, T::list | T::dict | T::set);
    if mutable && cls != tobj {
        let empty = match t {
            T::list => vm.new_list(&[])?,
            T::dict => vm.new_dict()?,
            _ => vm.new_set()?,
        };
        return vm.new_bx(cls, empty);
    }
    let rest: Vec<Value> = (1..a.n).map(|i| vm.arg_o(&a, i)).collect();
    let kw = match vm.kwarg(&a, 0) {
        Value::UNDEFINED => Value::NONE,
        d => d,
    };
    let cont = if cls == tobj {
        Cont::None
    } else {
        Cont::BxWrap(cls)
    };
    vm.exec.request = Some(Request::Call {
        func: tobj,
        args: rest.into(),
        kw,
        cont,
        outer: Cont::None,
    });
    Ok(Value::UNDEFINED)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn tuple_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    bx_type_new(vm, a, T::tuple)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn list_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    bx_type_new(vm, a, T::list)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn dict_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    bx_type_new(vm, a, T::dict)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn set_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    bx_type_new(vm, a, T::set)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn int_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    bx_type_new(vm, a, T::int)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn str_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    bx_type_new(vm, a, T::str)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn float_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    bx_type_new(vm, a, T::float)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bytes_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    bx_type_new(vm, a, T::bytes)
}

/// `_bx_base(cls)`: the builtin type class `cls` extends.
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_bx_base(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let t = vm.class_base_t(vm.arg_o(&a, 0));
    Ok(vm.type_obj(t))
}

/// `_bx_init(cls)`: the `__init__` Python code defines for `cls`, or `None`.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_bx_init(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let c = vm.arg_o(&a, 0);
    let k = vm.dn(Dn::Init)?;
    Ok(vm.user_lookup(c, k).unwrap_or(Value::NONE))
}

/// `_bx_make(cls, value)`: an instance of `cls` extending `value`.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_bx_make(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    vm.new_bx(vm.arg_o(&a, 0), vm.arg_o(&a, 1))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn object_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let c = vm.arg_o(&a, 0);
    if Vm::is_class(c) {
        let rest: Vec<Value> = (1..a.n).map(|i| vm.arg_o(&a, i)).collect();
        if vm.class_base_t(c).is_exception() {
            // `BaseException.__new__` keeps the arguments.
            return vm.alloc_of_class(c, &rest);
        }
        let kw = vm.kwarg(&a, 0);
        let excess = !rest.is_empty() || (kw != Value::UNDEFINED && vm.dict_len(kw) > 0);
        if excess {
            let fl = c
                .as_obj()
                .map_or(0, |r| vm.raw(r, crate::class::cls::FLAGS));
            let msg = if fl & crate::class::f::NEW != 0 {
                String::from(
                    "object.__new__() takes exactly one argument (the type to instantiate)",
                )
            } else if fl & crate::class::f::INIT == 0 {
                format!("{}() takes no arguments", vm.class_name(c))
            } else {
                String::new()
            };
            if !msg.is_empty() {
                return Err(vm.err(T::TypeError, &msg));
            }
        }
        // CPython's abstract-class check (`Py_TPFLAGS_IS_ABSTRACT`, set by
        // `abc` through `__abstractmethods__`); the twin words the error.
        let k = vm.intern("__abstractmethods__")?;
        if let Some(m) = vm.own_lookup(c, k)
            && matches!(vm.type_of(m), T::set | T::frozenset)
            && vm.set_len(m) > 0
        {
            return Err(vm.need_py());
        }
        return vm.alloc_of_class(c, &[]);
    }
    if c == vm.type_obj(T::object) {
        let o = vm.type_obj(T::object);
        return vm.new_instance(o, 0);
    }
    let msg = format!(
        "object.__new__(X): X is not a type object ({})",
        vm.type_name(c)
    );
    Err(vm.err(T::TypeError, &msg))
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn object_eq(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    Ok(if vm.arg_o(&a, 0) == vm.arg_o(&a, 1) {
        Value::TRUE
    } else {
        Value::NOT_IMPLEMENTED
    })
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn object_ne(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (x, y) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if let Some(m) = vm.user_method(x, Dn::Eq) {
        let n = vm.call_dunder(
            m,
            x,
            &[y],
            Cont::Cmp {
                op: mm_compile::bytecode::op::TEST_NE,
                stage: 0x80 | 0x7f,
                a: x,
                b: y,
            },
        )?;
        return vm.next_request(n);
    }
    Ok(if x == y {
        Value::FALSE
    } else {
        Value::NOT_IMPLEMENTED
    })
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn object_hash(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    let bits = v.to_bits();
    vm.new_int(((bits >> 4) ^ (bits << 20)).cast_signed() >> 2)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn object_setattr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (o, n, v) = (vm.arg_o(&a, 0), vm.unbx(vm.arg_o(&a, 1)), vm.arg_o(&a, 2));
    if !Vm::is_str(n) {
        return Err(invalid_attr_name(vm, n));
    }
    if vm.is_marked_shared(o) && vm.user_class(o).is_some() {
        // An instance every reset shares (a `sys` struct sequence): its
        // class's `__setattr__` refuses, and this is no way past it.
        vm.setattr(o, n, v)?;
    } else if vm.user_class(o).is_some() {
        vm.generic_setattr(o, n, v)?;
    } else if Vm::is_class(o) {
        vm.refuse_shared_change(o, n)?;
        vm.class_setattr(o, n, v)?;
    } else {
        vm.guest_setattr(o, n, v)?;
    }
    Ok(if vm.exec.request.is_some() {
        Value::UNDEFINED
    } else {
        Value::NONE
    })
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn object_getattribute(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (o, n) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    vm.getattr(o, n)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn object_delattr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (o, n) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if vm.is_marked_shared(o) && vm.user_class(o).is_some() {
        vm.guest_delattr(o, n)?;
    } else if vm.user_class(o).is_some() {
        vm.generic_delattr(o, n)?;
    } else if Vm::is_class(o) {
        vm.refuse_shared_change(o, n)?;
        vm.class_delattr(o, n)?;
    } else {
        vm.guest_delattr(o, n)?;
    }
    Ok(if vm.exec.request.is_some() {
        Value::UNDEFINED
    } else {
        Value::NONE
    })
}

#[doc(hidden)]
pub fn bi_locals(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    // Keep native descriptor semantics, but give the frame walker a
    // Python frame whose header names the frame that invoked the builtin.
    vm.prelude_request("_locals", Vec::new(), Cont::None)
}
