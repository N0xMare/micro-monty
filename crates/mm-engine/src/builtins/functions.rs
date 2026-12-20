use super::folds::{fold, fold_start};
use crate::class::Dn;
use crate::cont::{Cont, check};
use crate::nstep;
use crate::scratch::NativeText;
use crate::text::FormatSpec;
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Request, Stream, Vm};
use alloc::format;
use core::cmp::Ordering;
use mm_core::Value;

pub(super) fn bi_print(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let sep = vm.kwarg(&a, 0);
    let end = vm.kwarg(&a, 1);
    for (v, what) in [(sep, "sep"), (end, "end")] {
        if v == Value::UNDEFINED || v == Value::NONE {
            continue;
        }
        if !Vm::is_str(v) {
            return Err(vm.err(
                T::TypeError,
                &format!("{what} must be None or a string, not {}", vm.type_name(v)),
            ));
        }
    }
    let file = vm.kwarg(&a, 2);
    let stream = if file == Value::UNDEFINED || file == Value::NONE {
        if vm.replaced_stream("stdout")?.is_some() {
            // The prelude twin writes to the replacement.
            return Err(vm.need_py());
        }
        Stream::Stdout
    } else if let Some(s) = vm.stream_of(file) {
        s
    } else {
        // Any object with a `write` method: the prelude twin calls it.
        return Err(vm.need_py());
    };
    let mut s = NativeText::default();
    let begun = vm.limits.work.get();
    for i in 0..a.n {
        if i > 0 {
            if Vm::is_str(sep) {
                s.push_value(vm, sep)?;
            } else {
                s.push(vm, " ")?;
            }
        }
        let v = vm.arg_o(&a, i);
        let text = if Vm::is_str(v) {
            Some(v)
        } else {
            vm.str_backing(v)
        };
        if let Some(text) = text {
            s.push_value(vm, text)?;
        } else {
            // Past a step's work (big ints' conversions): the twin, which
            // converts each argument in a call of its own.
            if i > 0
                && vm.limits.work.get().wrapping_sub(begun) + vm.decimal_units(v) > nstep::STEP_WORK
            {
                return Err(vm.need_py());
            }
            // CPython has written the earlier arguments when `str()` raises
            // (`print("a", 10 ** 5000)` leaves `a `); a hand-off to the
            // prelude twin writes nothing here, since the twin starts over.
            let text = match vm.stringify(v) {
                Ok(text) => text,
                Err(e) => {
                    if !vm.exec.slow && !s.text.is_empty() {
                        vm.write_out(stream, &s.text);
                    }
                    return Err(e);
                }
            };
            s.push(vm, &text)?;
        }
    }
    if Vm::is_str(end) {
        s.push_value(vm, end)?;
    } else {
        s.push(vm, "\n")?;
    }
    vm.write_out(stream, &s.text);
    Ok(Value::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_len(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    if let Some(r) = vm.dunder_call(v, Dn::Len, &[], Cont::Len)? {
        return Ok(r);
    }
    let n = vm.len_of(v)?;
    vm.new_int(i64::try_from(n).unwrap_or(i64::MAX))
}

#[doc(hidden)]
#[cfg_attr(mm_shipped, optimize(size))]
pub fn bi_repr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    if let Some(r) = vm.dunder_call(v, Dn::Repr, &[], Cont::Check(check::REPR))? {
        return Ok(r);
    }
    if let Some(r) = crate::strmeth::repr_big(vm, v, false) {
        return r;
    }
    let s = vm.repr(v)?;
    vm.new_str(&s)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_ascii(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    if vm.uflags(v) & crate::class::f::REPR != 0 {
        return Err(vm.need_py());
    }
    if let Some(r) = crate::strmeth::repr_big(vm, v, true) {
        return r;
    }
    let s = vm.repr(v)?;
    let ascii = crate::percent::ascii_escape(vm, s)?;
    vm.new_str(&ascii)
}

/// Whether `hit` holds for `v` and a class in `cls`: a class or tuples of
/// them, nested to any depth, tried left to right as CPython does. The
/// walk is iterative and visits at most `dict::WALK` entries, charged as
/// fuel ([`Vm::check_cost`], with `depth`, the MRO `hit` walks). When the
/// walk runs out, or an item defines `check`
/// (`__instancecheck__`/`__subclasscheck__`), the prelude's `f` goes on
/// from that item with the items still to try.
#[cfg_attr(mm_shipped, optimize(size))]
fn any_class(
    vm: &mut Vm,
    v: Value,
    cls: Value,
    check: Dn,
    depth: usize,
    (f, msg): (&str, &str),
    hit: &dyn Fn(&Vm, Value) -> bool,
) -> Result<Value, Raised> {
    let mut left = crate::dict::WALK as usize;
    let mut todo = alloc::vec![cls];
    let r = loop {
        let Some(c) = todo.pop() else {
            break Ok(Value::FALSE);
        };
        let cost = vm.check_cost(c, depth);
        // A tuple is pushed without a copy; one whose items would leave
        // more to try than the walk has left goes on in the prelude.
        let long = c.is_obj_kind(ty::TUPLE as u8) && todo.len() + vm.tuple_len(c) > left;
        if cost > left || long || vm.has_check(c, check) {
            todo.push(c);
            break match vm.new_list(&todo) {
                Ok(l) => vm.prelude_request(f, alloc::vec![v, l], Cont::None),
                Err(e) => Err(e),
            };
        }
        left -= cost;
        if Vm::is_type(c) {
            if hit(vm, c) {
                break Ok(Value::TRUE);
            }
        } else if c.is_obj_kind(ty::TUPLE as u8) {
            todo.extend((0..vm.tuple_len(c)).rev().map(|k| vm.vslot(c, k as u32)));
        } else {
            break Err(vm.err(T::TypeError, msg));
        }
    };
    vm.walked(left as u32);
    r
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_isinstance(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (v, c) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if let Some(r) = vm.meta_check(v, c, Dn::Instancecheck)? {
        return Ok(r);
    }
    if Vm::is_type(c) {
        return Ok(Value::from_bool(vm.instance_of(v, c)));
    }
    let depth = vm.mro_depth(vm.class_of(v));
    any_class(
        vm,
        v,
        c,
        Dn::Instancecheck,
        depth,
        (
            "_isinstance_any",
            "isinstance() arg 2 must be a type, a tuple of types, or a union",
        ),
        &|vm, c| vm.instance_of(v, c),
    )
}

impl Vm {
    /// Is `c` a class with a metaclass, or any instance (a `typing.Union`),
    /// whose type defines `name` (`__instancecheck__`/`__subclasscheck__`)?
    #[cfg_attr(mm_shipped, optimize(size))]
    fn has_check(&mut self, c: Value, name: Dn) -> bool {
        (self.meta_of(c).is_some() || (!Vm::is_class(c) && self.user_class(c).is_some()))
            && self.user_method(c, name).is_some()
    }

    /// What checking item `c` costs a walk: the entries [`Vm::has_check`]
    /// may visit (its type's MRO) and, for a class, `depth` more. One
    /// visit, as for any item, while that is at most `SHALLOW` (a walk of
    /// them is still at most `SHALLOW * WALK` entries, well inside a step),
    /// so ordinary classes pay as before; never more than a whole walk, so
    /// a fresh walk can always pay its first item, the one MRO scan a
    /// single class's check is anyway.
    fn check_cost(&self, c: Value, depth: usize) -> usize {
        const SHALLOW: usize = 16;
        let n = self.mro_depth(self.class_of(c)) + if Vm::is_type(c) { depth } else { 0 };
        if n <= SHALLOW {
            1
        } else {
            n.min(crate::dict::WALK as usize)
        }
    }

    /// `isinstance`/`issubclass` against a class whose metaclass defines
    /// `name` (`__instancecheck__`/`__subclasscheck__`): its call, or the
    /// prelude's for a tuple holding such a class.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn meta_check(&mut self, v: Value, c: Value, name: Dn) -> Result<Option<Value>, Raised> {
        if c.is_obj_kind(ty::TUPLE as u8) {
            // A tuple past a walk's visits goes to the prelude too, without
            // a look at its items (`any_class` would hand it on), and so
            // does one whose items' metaclass MROs add up past it.
            let n = self.tuple_len(c);
            let mut left = crate::dict::WALK as usize;
            for k in 0..n {
                let x = self.vslot(c, k as u32);
                let cost = self.check_cost(x, 0);
                if n > crate::dict::WALK as usize || cost > left || self.has_check(x, name) {
                    let f = if name == Dn::Instancecheck {
                        "_isinstance_any"
                    } else {
                        "_issubclass_any"
                    };
                    let l = self.new_list(&[c])?;
                    return self
                        .prelude_request(f, alloc::vec![v, l], Cont::None)
                        .map(Some);
                }
                left -= cost;
            }
            return Ok(None);
        }
        if !self.has_check(c, name) || (name == Dn::Instancecheck && self.class_of(v) == c) {
            return Ok(None);
        }
        self.dunder_call(c, name, &[v], Cont::None)
    }
}

/// `type.__new__(mcls, name, bases, ns, **kwargs)`.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn type_dunder_new(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let kw = match vm.kwarg(&a, 0) {
        Value::UNDEFINED => Value::NONE,
        kw => kw,
    };
    let (m, name, bases, ns) = (
        vm.arg_o(&a, 0),
        vm.arg_o(&a, 1),
        vm.arg_o(&a, 2),
        vm.arg_o(&a, 3),
    );
    if !Vm::is_type(m) || !vm.subclass_of(m, vm.type_obj(T::type_)) {
        let msg = format!(
            "type.__new__(X): X is not a type object ({})",
            vm.type_name(m)
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    vm.type_new(name, bases, ns, kw, m)
}

/// `type.__init__(cls, ...)`: nothing to do.
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn type_dunder_init(_vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    Ok(Value::NONE)
}

/// `type.__call__(cls, *args, **kwargs)`: a metaclass's
/// `super().__call__()`, in the prelude.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn type_dunder_call(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let args = vm.args_vec(&a);
    let rest = vm.alloc_tuple(args.get(1..).unwrap_or(&[]))?;
    let kw = match vm.kwarg(&a, 0) {
        Value::UNDEFINED => vm.new_dict()?,
        kw => kw,
    };
    vm.prelude_request(
        "_type_call",
        alloc::vec![vm.arg_o(&a, 0), rest, kw],
        Cont::None,
    )
}

/// `_build_class(name, bases, ns, kwargs, cell)`: a class statement's class
/// from bases `_build_bases` resolved.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_build_class(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let [name, bases, ns, kw, cell] = [0, 1, 2, 3, 4].map(|i| vm.arg_o(&a, i));
    vm.build_resolved(name, bases, ns, kw, cell, Value::NONE)
}

/// `_cell_set(cell, v)`: a metaclass-built class fills `__class__`.
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn pl_cell_set(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let cell = vm.arg_o(&a, 0);
    if cell.is_obj_kind(ty::CELL as u8)
        && let Some(r) = cell.as_obj()
    {
        vm.set_slot(r, 0, vm.arg_o(&a, 1));
    }
    Ok(Value::NONE)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_abs(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    if let Some(r) = vm.dunder_call(v, Dn::Abs, &[], Cont::None)? {
        return Ok(r);
    }
    // A subclass of a numeric type without its own `__abs__`: its value's.
    let n = vm.unbx(v);
    if let Some(i) = vm.int_of_o(n) {
        return vm.int_from_i128(i128::from(i).abs());
    }
    if let Some(b) = vm.big_of(n) {
        return vm.new_big(&b.abs());
    }
    if let Some(f) = n.as_float() {
        return Ok(Value::float(f.abs()));
    }
    let msg = format!("bad operand type for abs(): '{}'", vm.type_name(v));
    Err(vm.err(T::TypeError, &msg))
}

#[cfg_attr(mm_shipped, optimize(size))]
fn min_max(vm: &mut Vm, a: CallArgs, want: Ordering, name: &str) -> Result<Value, Raised> {
    let key = vm.kwarg(&a, 0);
    if key != Value::UNDEFINED && key != Value::NONE {
        return Err(vm.need_py());
    }
    if a.n > 1 && vm.kwarg(&a, 1) != Value::UNDEFINED {
        let msg =
            format!("Cannot specify a default for {name}() with multiple positional arguments");
        return Err(vm.err(T::TypeError, &msg));
    }
    if a.n == 1 {
        let it = vm.get_iter(vm.arg_o(&a, 0))?;
        let kind = if want == Ordering::Less {
            fold::MIN
        } else {
            fold::MAX
        };
        return fold_start(vm, kind, it, Value::UNDEFINED, vm.kwarg(&a, 1));
    }
    // One unit per item compared, as a fold charges an iterable. The items
    // are read where the call laid them out, which nothing below moves (a
    // user comparison hands the whole call to its twin): a copy of a
    // million `*` arguments was 8 MB more, refused where the call fit.
    vm.burn(u64::from(a.n));
    let Some(mut best) = (a.n > 0).then(|| vm.arg_o(&a, 0)) else {
        let d = vm.kwarg(&a, 1);
        if d != Value::UNDEFINED {
            return Ok(d);
        }
        return Err(vm.err(
            T::ValueError,
            &format!("{name}() iterable argument is empty"),
        ));
    };
    let sym = if want == Ordering::Less { "<" } else { ">" };
    for i in 1..a.n {
        let x = vm.arg_o(&a, i);
        // CPython compares item < best for min and item > best for max.
        if vm.order(x, best, sym)? == Some(want) {
            best = x;
        }
    }
    Ok(best)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_min(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    min_max(vm, a, Ordering::Less, "min")
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_max(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    min_max(vm, a, Ordering::Greater, "max")
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_any(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    any_all(vm, a, true)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_all(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    any_all(vm, a, false)
}

/// `any` (`stop` true) and `all` (`stop` false): scans for an item whose
/// truth is `stop`, charging one unit per item. A container's iterator
/// folds in steps ([`fold_start`]). Over `enumerate`, `zip` and `reversed`
/// an item with a user `__bool__` or `__len__`, or the
/// [`crate::dict::WALK`]th item (they can be endless), continues in
/// prelude bytecode (`_any_rest`/`_all_rest`) from the same item and
/// iterator, so it parks (docs/spec.md §5).
#[cfg_attr(mm_shipped, optimize(size))]
fn any_all(vm: &mut Vm, a: CallArgs, stop: bool) -> Result<Value, Raised> {
    let src = vm.arg_o(&a, 0);
    let it = vm.get_iter(src)?;
    if it.is_obj_kind(ty::ITER as u8) || it.is_obj_kind(ty::GEN as u8) {
        let kind = if stop { fold::ANY } else { fold::ALL };
        return fold_start(vm, kind, it, Value::UNDEFINED, Value::UNDEFINED);
    }
    if !Vm::is_native_iter(it) {
        return Err(vm.need_py());
    }
    let endless = it == src;
    let mut n = 0;
    let found = loop {
        let Some(x) = vm.iter_next(it)? else {
            break false;
        };
        n += 1;
        let pending = match vm.truthy_fast(x) {
            Some(t) if t == stop => break true,
            Some(_) if n < crate::dict::WALK || !endless => continue,
            Some(_) => Value::from_bool(!stop),
            None => x,
        };
        vm.burn(u64::from(n));
        let rest = if stop { "_any_rest" } else { "_all_rest" };
        return vm.prelude_request(rest, alloc::vec![pending, it], Cont::None);
    };
    vm.burn(u64::from(n));
    Ok(Value::from_bool(found == stop))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_hash(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    if vm.uflags(v) & crate::class::f::HASH != 0
        && vm.dunder(v, Dn::Hash) != Some(Value::NONE)
        && let Some(r) = vm.dunder_call(v, Dn::Hash, &[], Cont::Check(check::HASH))?
    {
        return Ok(r);
    }
    let h = vm.hash(v)?;
    vm.new_int(h)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_id(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    match (v.as_obj(), v.as_str_ref()) {
        (Some(r), _) => vm.new_int(0x7f00_0000_0000 + (i64::from(r.raw()) << 3)),
        // A `str` block's address, below the word space's ids (an address
        // is under 2^35 after the shift).
        (_, Some(b)) => vm.new_int(0x7e00_0000_0000 + (i64::from(b.raw()) << 3)),
        // An immediate is its bits; above 2^64 so no object id collides.
        _ => vm.int_from_i128((1 << 64) | i128::from(v.to_bits())),
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_iter(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if a.n > 1 {
        let (f, sentinel) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
        if !is_callable(vm, f) {
            return Err(vm.err(T::TypeError, "iter(v, w): v must be callable"));
        }
        let r = {
            let res = vm.heap.alloc_init(ty::CALLITER, 0, &[f, sentinel], &[]);
            vm.hx(res)
        }?;
        return Ok(Value::from_ref(r, ty::CALLITER as u8));
    }
    vm.op_get_iter(vm.arg_o(&a, 0))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_next(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let it = vm.arg_o(&a, 0);
    let d = vm.arg_o(&a, 1);
    if it.is_obj_kind(ty::GEN as u8) {
        return vm.call_request(it, alloc::vec![Value::NONE], Cont::Next(d));
    }
    if it.is_obj_kind(ty::CALLITER as u8) {
        if vm.vslot(it, 1) == Value::UNDEFINED {
            if d != Value::UNDEFINED {
                return Ok(d);
            }
            return Err(vm.raise_stop(Value::NONE));
        }
        let r = vm.calliter_next(it, u32::MAX)?;
        if d != Value::UNDEFINED
            && let Some(Request::Call { outer, .. }) = vm.exec.request.as_mut()
        {
            *outer = Cont::Next(d);
        }
        return Ok(r);
    }
    if vm.user_class(it).is_some() {
        return vm.op_user_next(it, Cont::Next(d));
    }
    let next = match vm.iter_next(it) {
        Err(Raised) if vm.exec.slow => return vm.nest_next(it, Cont::Next(d)),
        next => next?,
    };
    if let Some(v) = next {
        Ok(v)
    } else {
        let d = vm.arg_o(&a, 1);
        if d != Value::UNDEFINED {
            return Ok(d);
        }
        let e = vm.new_exception(T::StopIteration, &[])?;
        vm.exec.exc = e;
        Err(Raised)
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_reversed(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    if let Some(method) = vm.dunder(v, Dn::Reversed) {
        if method == Value::NONE {
            return Err(not_reversible(vm, v));
        }
        let call = vm.call_dunder(method, v, &[], Cont::None)?;
        return vm.next_request(call);
    }
    let b = vm.unbx(v);
    // A list or dict subclass inherits its base's `__reversed__`, which
    // reads the items whatever the subclass overrides; others reverse
    // through their `__getitem__` and `__len__`.
    if !matches!(vm.type_of(b), T::list | T::dict)
        && vm.uflags(v) & crate::class::f::GETITEM != 0
        && vm.uflags(v) & crate::class::f::LEN != 0
    {
        return vm.prelude_request("_seq_reversed", alloc::vec![v], Cont::None);
    }
    // A sequence without a length: CPython's `PySequence_Size` error.
    if vm.uflags(v) & crate::class::f::GETITEM != 0 && vm.backing(v).is_none() {
        return Err(vm.no_len(v));
    }
    reversed_of(vm, b)
}

/// `list.__reversed__` and `dict.__reversed__`.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn slot_reversed(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    reversed_of(vm, vm.unbx(vm.arg_o(&a, 0)))
}

/// The reverse iterator of builtin value `v`.
#[cfg_attr(mm_shipped, optimize(size))]
fn reversed_of(vm: &mut Vm, v: Value) -> Result<Value, Raised> {
    match vm.type_of(v) {
        T::list | T::tuple => {
            let n = vm.seq_words(v).len();
            let start = i64::try_from(n).unwrap_or(0) - 1;
            let r = {
                let res = vm
                    .heap
                    .alloc_init(ty::REVERSED, 0, &[v], &[start.cast_unsigned()]);
                vm.hx(res)
            }?;
            Ok(Value::from_ref(r, ty::REVERSED as u8))
        }
        T::range => vm.range_iter(v, true),
        T::dict | T::dict_keys | T::dict_values | T::dict_items => {
            use crate::ops::it;
            let (d, kind) = match vm.type_of(v) {
                T::dict => (v, it::DICT_KEYS_REV),
                T::dict_keys => (vm.vslot(v, 0), it::DICT_KEYS_REV),
                T::dict_values => (vm.vslot(v, 0), it::DICT_VALUES_REV),
                _ => (vm.vslot(v, 0), it::DICT_ITEMS_REV),
            };
            let (used, n) = (vm.dict_used(d) as u64, vm.dict_len(d) as u64);
            vm.new_iter(d, kind, used, n, 0)
        }
        T::str | T::bytes | T::bytearray => {
            let mut items = vm.collect(v)?;
            items.reverse();
            let l = vm.new_list(&items)?;
            vm.get_iter(l)
        }
        _ => Err(not_reversible(vm, v)),
    }
}

fn not_reversible(vm: &mut Vm, v: Value) -> Raised {
    vm.err(
        T::TypeError,
        &format!("'{}' object is not reversible", vm.type_name(v)),
    )
}

/// `bin` (`shift` 1), `oct` (3) and `hex` (4): [`Vm::pow2_text`], a
/// step at a time.
#[cfg_attr(mm_shipped, optimize(size))]
fn radix(vm: &mut Vm, a: &CallArgs, shift: u64) -> Result<Value, Raised> {
    let v = vm.arg_o(a, 0);
    // An int subclass (IntEnum, IntFlag) without its own `__index__`.
    let v = if vm.uflags(v) & crate::class::f::INDEX == 0 {
        vm.unbx(v)
    } else {
        v
    };
    if !Vm::is_heap_int(v) && vm.int_of_o(v).is_none() {
        vm.int_arg(v, "")?;
        return Err(vm.err(T::TypeError, "an integer is required"));
    }
    let letter = u64::from(b"box"[shift as usize / 2]);
    vm.pow2_text(v, shift + letter * pw::PREFIX, 0)
}

/// What a power-of-two digit text ([`Vm::pow2_text`]) holds, in one word:
/// the digit's bits (1, 3 or 4), uppercase, then a byte each for the
/// separator (every 4 digits), a non-negative int's sign, the
/// prefix letter, and, padded as a format, its fill char and alignment.
pub(crate) mod pw {
    pub const UPPER: u64 = 1 << 3;
    pub const SEP: u64 = 1 << 8;
    pub const SIGN: u64 = 1 << 16;
    pub const PREFIX: u64 = 1 << 24;
    pub const ALIGN: u64 = 1 << 32;
    pub const FILL: u64 = 1 << 40;
}

/// A `NUM_TEXT` state's kind for power-of-two digits, above `int()`'s
/// `1 + base` ([`Vm::digits_step`]).
pub(crate) const DIGITS: u64 = 64;

/// Digits a step writes (a few milliseconds); a fuel unit pays for 16.
const DIGIT_STEP: usize = 1 << 21;

impl Vm {
    /// The digits of int `v` in power-of-two radix, as `conf` says
    /// ([`pw`]), written from the end of one arena block that becomes the
    /// str: the int read in place, the first step in this call, the rest
    /// in `_steps`. With an alignment, then padded to `width`
    /// ([`Vm::num_pad`]).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn pow2_text(&mut self, v: Value, conf: u64, width: u64) -> Result<Value, Raised> {
        let shift = (conf & 7).max(1) as usize;
        let (m, neg) = self.magnitude(v);
        let n = m.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        let top = m.get(n.wrapping_sub(1)).map_or(0, |b| b.leading_zeros()) as usize;
        let digits = (n * 8).saturating_sub(top).div_ceil(shift).max(1);
        let sep = if conf >> 8 & 0xff != 0 {
            (digits - 1) / 4
        } else {
            0
        };
        // `conf` holds a non-negative int's sign (`+`, a space or none).
        let sign = if neg {
            u64::from(b'-')
        } else {
            conf >> 16 & 0xff
        };
        let conf = (conf & !(0xff * pw::SIGN)) + sign * pw::SIGN;
        let head = usize::from(sign != 0) + 2 * usize::from(conf >> 24 & 0xff != 0);
        let total = head + digits + sep;
        let block = {
            let res = self.heap.alloc_bytes_zeroed(total);
            self.hx(res)
        }?;
        self.collect_for_result(total);
        let mut w = [total as u64, 0, 0, 0, conf, width];
        if self.pow2_run(v, block, &mut w)? {
            return self.pow2_done(block, &w);
        }
        let raw = [DIGITS, w[0], w[1], w[2], w[3], w[4], w[5], 0, 0];
        let vals = [v, Value::from_byte_ref(block)];
        self.chunk_rest(nstep::op::NUM_TEXT, &vals, &raw)
    }

    /// The bytes of `v`'s magnitude (little-endian) and its sign.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn magnitude(&self, v: Value) -> (alloc::borrow::Cow<'_, [u8]>, bool) {
        if let Some(r) = v.as_obj().filter(|_| Vm::is_heap_int(v)) {
            let d = self.slot(r, 0).as_byte_ref();
            let m = d.and_then(|d| self.heap.bytes(d).ok()).unwrap_or(&[]);
            return (m.into(), self.raw(r, 1) == 1);
        }
        let i = self.int_of_o(v).unwrap_or(0);
        (i.unsigned_abs().to_le_bytes().to_vec().into(), i < 0)
    }

    /// One step of a power-of-two digit text ([`Vm::pow2_text`]).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn digits_step(
        &mut self,
        state: Value,
        v: Value,
        block: Value,
        at: u64,
        w: [u64; 5],
    ) -> Result<nstep::Step, Raised> {
        // An int's digits; any other value is a forged image.
        let Some(b) = block.as_byte_ref().filter(|_| Vm::is_intlike(v)) else {
            return Err(self.bad_step());
        };
        let mut w = [at, w[0], w[1], w[2], w[3], w[4]];
        if self.pow2_run(v, b, &mut w)? {
            return self.pow2_done(b, &w).map(nstep::Step::Done);
        }
        let [at, rest @ ..] = w;
        self.text_save(state, at as usize, rest, [0, 0]);
        Ok(nstep::Step::More)
    }

    /// Writes a step's digits of `v` into `block`, down from `w[0]`, the
    /// int's bytes read from `w[1]`, `w[2]` its bits not yet written and
    /// `w[3]` how many; then the sign and prefix. Whether it is done.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn pow2_run(
        &mut self,
        v: Value,
        block: mm_core::ByteRef,
        w: &mut [u64; 6],
    ) -> Result<bool, Raised> {
        let conf = w[4];
        let shift = (conf & 7) as u32;
        let (sep, sign, letter) = (conf >> 8 & 0xff, conf >> 16 & 0xff, conf >> 24 & 0xff);
        let head = usize::from(sign != 0) + 2 * usize::from(letter != 0);
        let total = self.heap.bytes(block).map_or(0, <[u8]>::len);
        let (mut at, mut done) = (w[0] as usize, w[1] as usize);
        let (mut acc, mut held) = (w[2], w[3] as u32);
        if !matches!(shift, 1 | 3 | 4) || at > total || at < head || held >= 8 {
            return Err(self.bad_step());
        }
        let digits: &[u8; 16] = if conf & pw::UPPER != 0 {
            b"0123456789ABCDEF"
        } else {
            b"0123456789abcdef"
        };
        let mask = (1u64 << shift) - 1;
        // Where the next char falls in its group of 4 digits and a
        // separator, counted from the right.
        let mut phase = (total - at) % 5;
        let end = at.saturating_sub(DIGIT_STEP).max(head);
        let mut buf = [0u8; 4096];
        // A byte's bits as `0`/`1` digits, high bit first.
        let spread = |b: u8| {
            let one = ((u64::from(b) * 0x0101_0101_0101_0101) & 0x8040_2010_0804_0201)
                + 0x7f7f_7f7f_7f7f_7f7f;
            ((one >> 7) & 0x0101_0101_0101_0101 | 0x3030_3030_3030_3030).to_be_bytes()
        };
        while at > end {
            let n = self.magnitude(v).0.len();
            // About a step's digits, a byte giving `8 / shift`.
            let len = n
                .saturating_sub(done)
                .min(buf.len())
                .min(((at - end) * shift as usize / 8).max(1));
            if let Some(from) = self.magnitude(v).0.get(done..done + len) {
                buf[..len].copy_from_slice(from);
            }
            let Ok(out) = self.heap.bytes_mut(block) else {
                return Err(self.bad_step());
            };
            let mut put = |at: &mut usize, d: u8| {
                // A separator first (to its left) once 4 digits are out.
                let k = usize::from(sep != 0 && phase == 4);
                for &c in &[sep as u8, d][1 - k..] {
                    *at = at.saturating_sub(1);
                    if let Some(o) = out.get_mut(*at) {
                        *o = c;
                    }
                }
                phase = if k == 1 { 1 } else { phase + 1 };
            };
            if len == 0 {
                // The last bits, or the digit of 0.
                while at > head {
                    put(&mut at, digits[(acc & mask) as usize]);
                    acc >>= shift;
                }
                break;
            }
            if sep == 0 {
                // No separator: digits straight into place.
                for (k, &b) in buf[..len].iter().enumerate() {
                    if shift == 1 && held == 0 && done + k + 1 < n && at >= head + 8 {
                        if let Some(o) = out.get_mut(at - 8..at) {
                            o.copy_from_slice(&spread(b));
                        }
                        at -= 8;
                        continue;
                    }
                    acc |= u64::from(b).checked_shl(held).unwrap_or(0);
                    held += 8;
                    while held >= shift && at > head {
                        at -= 1;
                        out[at] = digits[(acc & mask) as usize];
                        acc >>= shift;
                        held -= shift;
                    }
                }
                done += len;
                continue;
            }
            for (k, &b) in buf[..len].iter().enumerate() {
                if shift == 1 && held == 0 && done + k + 1 < n && at >= head + 10 {
                    // Eight digits a byte, high bit first, but for the top
                    // byte's leading zeros.
                    for &c in spread(b).iter().rev() {
                        put(&mut at, c);
                    }
                    continue;
                }
                acc |= u64::from(b).checked_shl(held).unwrap_or(0);
                held += 8;
                while held >= shift && at > head {
                    put(&mut at, digits[(acc & mask) as usize]);
                    acc >>= shift;
                    held -= shift;
                }
            }
            done += len;
        }
        self.burn((w[0] as usize).saturating_sub(at) as u64 / 16);
        *w = [at as u64, done as u64, acc, u64::from(held), conf, w[5]];
        if at > head {
            return Ok(false);
        }
        let lead = [sign as u8, b'0', letter as u8];
        let lead = &lead[usize::from(sign == 0)..=2 * usize::from(letter != 0)];
        if let Ok(out) = self.heap.bytes_mut(block)
            && let Some(p) = out.get_mut(..head)
        {
            p.copy_from_slice(lead);
        }
        Ok(true)
    }

    /// The finished digit text in `block`, padded when its `conf` has an
    /// alignment.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn pow2_done(&mut self, block: mm_core::ByteRef, w: &[u64; 6]) -> Result<Value, Raised> {
        let total = self.heap.bytes(block).map_or(0, <[u8]>::len);
        let res = self.heap.str_from_block(block, total as u64);
        let r = self.hx(res)?;
        let s = Value::from_str_ref(r);
        let conf = w[4];
        let align = (conf >> 32 & 0xff) as u8;
        if align == 0 {
            return Ok(s);
        }
        let mut spec = crate::text::Spec::parse("").ok_or_else(|| self.bad_step())?;
        spec.fill = char::from_u32((conf >> 40) as u32).unwrap_or(' ');
        spec.align = Some(char::from(align));
        spec.width = usize::try_from(w[5]).unwrap_or(usize::MAX);
        spec.grouping = (conf >> 8 & 0xff != 0).then_some('_');
        spec.ty = Some('x');
        let sign = usize::from(conf >> 16 & 0xff != 0);
        let head = sign + 2 * usize::from(conf >> 24 & 0xff != 0);
        self.num_pad(s, head, total - head, &spec)
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_bin(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    radix(vm, &a, 1)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_hex(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    radix(vm, &a, 4)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_oct(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    radix(vm, &a, 3)
}

/// `callable(v)`.
#[doc(hidden)]
#[cfg_attr(mm_shipped, optimize(size))]
pub fn is_callable(vm: &Vm, v: Value) -> bool {
    matches!(
        vm.type_of(v),
        T::function | T::builtin | T::type_ | T::method | T::staticmethod
    ) || vm.uflags(v) & crate::class::f::CALL != 0
}

#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_callable(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    Ok(Value::from_bool(is_callable(vm, v)))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_format(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let spec = vm.arg_o(&a, 1);
    let v = vm.arg_o(&a, 0);
    let spec_v = if spec == Value::UNDEFINED {
        vm.intern("")?
    } else if !Vm::is_str(vm.unbx(spec)) {
        let tn = if spec == Value::NONE {
            "None"
        } else {
            vm.type_name(spec)
        };
        let msg = format!("format() argument 2 must be str, not {tn}");
        return Err(vm.err(T::TypeError, &msg));
    } else {
        spec
    };
    if vm.uflags(v) & crate::class::f::FORMAT != 0
        && let Some(r) = vm.dunder_call(v, Dn::Format, &[spec_v], Cont::Check(check::FORMAT))?
    {
        return Ok(r);
    }
    vm.format_str(v, FormatSpec::Value(spec_v))
}

#[cold]
#[inline(never)]
pub(super) fn invalid_attr_name(vm: &mut Vm, n: Value) -> Raised {
    let msg = format!("attribute name must be string, not '{}'", vm.type_name(n));
    vm.err(T::TypeError, &msg)
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_getattr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (o, n, d) = (vm.arg_o(&a, 0), vm.unbx(vm.arg_o(&a, 1)), vm.arg_o(&a, 2));
    if !Vm::is_str(n) {
        return Err(invalid_attr_name(vm, n));
    }
    // Attribute names compare by identity: intern computed ones.
    let n = vm.intern_value(n)?;
    match vm.getattr(o, n) {
        Ok(v) if v == Value::UNDEFINED && d != Value::UNDEFINED => {
            vm.wrap_request(Cont::AttrDefault(d));
            Ok(v)
        }
        Ok(v) => Ok(v),
        Err(Raised) if d != Value::UNDEFINED && vm.exc_type(vm.exec.exc) == T::AttributeError => {
            Ok(d)
        }
        Err(e) => Err(e),
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_setattr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (o, n, v) = (vm.arg_o(&a, 0), vm.unbx(vm.arg_o(&a, 1)), vm.arg_o(&a, 2));
    if !Vm::is_str(n) {
        return Err(invalid_attr_name(vm, n));
    }
    // Attribute names compare by identity: intern computed ones.
    let n = vm.intern_value(n)?;
    vm.guest_setattr(o, n, v)?;
    Ok(if vm.exec.request.is_some() {
        Value::UNDEFINED
    } else {
        Value::NONE
    })
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_delattr(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (o, n) = (vm.arg_o(&a, 0), vm.unbx(vm.arg_o(&a, 1)));
    if !Vm::is_str(n) {
        return Err(invalid_attr_name(vm, n));
    }
    // Attribute names compare by identity: intern computed ones.
    let n = vm.intern_value(n)?;
    vm.guest_delattr(o, n)?;
    Ok(if vm.exec.request.is_some() {
        Value::UNDEFINED
    } else {
        Value::NONE
    })
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_issubclass(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (c, t) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if let Some(r) = vm.meta_check(c, t, Dn::Subclasscheck)? {
        return Ok(r);
    }
    if !Vm::is_type(c) {
        return Err(vm.err(T::TypeError, "issubclass() arg 1 must be a class"));
    }
    let depth = vm.mro_depth(c);
    any_class(
        vm,
        c,
        t,
        Dn::Subclasscheck,
        depth,
        (
            "_issubclass_any",
            "issubclass() arg 2 must be a class, a tuple of classes, or a union",
        ),
        &|vm, x| vm.subclass_of(c, x),
    )
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_property(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let mut parts = [Value::NONE; 4];
    for (i, p) in parts.iter_mut().enumerate() {
        let v = vm.arg_o(&a, u32::try_from(i).unwrap_or(0));
        if v != Value::UNDEFINED {
            *p = v;
        }
    }
    if parts[3] == Value::NONE && parts[0].is_obj_kind(ty::FUNC as u8) {
        // The getter's docstring.
        let k = vm.intern("__doc__")?;
        parts[3] = vm.getattr(parts[0], k)?;
    }
    let r = {
        let res = vm.heap.alloc_init(ty::PROPERTY, 0, &parts, &[]);
        vm.hx(res)
    }?;
    Ok(Value::from_ref(r, ty::PROPERTY as u8))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_staticmethod(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    vm.wrap_descr(ty::STATICMETHOD, vm.arg_o(&a, 0))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_classmethod(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    vm.wrap_descr(ty::CLASSMETHOD, vm.arg_o(&a, 0))
}

pub(super) fn bi_super(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    if a.n == 0 {
        return Err(vm.err(T::RuntimeError, "super(): no arguments"));
    }
    if a.n == 1 {
        return Err(vm.err(
            T::RuntimeError,
            "micro-monty does not support unbound super objects",
        ));
    }
    vm.new_super(vm.arg_o(&a, 0), vm.arg_o(&a, 1))
}

/// `__get__(obj, type=None)` of functions, classmethods, staticmethods and
/// properties: what attribute lookup binds (`None` for `obj` is the class
/// access, which returns a function or property itself).
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn descr_get(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (d, obj, cls) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1), vm.arg_o(&a, 2));
    if obj == Value::NONE && (cls == Value::NONE || cls == Value::UNDEFINED) {
        return Err(vm.err(T::TypeError, "__get__(None, None) is invalid"));
    }
    let cls = if cls == Value::UNDEFINED || cls == Value::NONE {
        vm.class_of(obj)
    } else {
        cls
    };
    if obj == Value::NONE && !d.is_obj_kind(ty::CLASSMETHOD as u8) {
        return Ok(if d.is_obj_kind(ty::STATICMETHOD as u8) {
            vm.vslot(d, 0)
        } else {
            d
        });
    }
    vm.bind_attr(d, obj, cls)
}

/// Snapshot validator for `op::NUM_TEXT` (numeric string scan or power-of-two
/// `DIGITS` formatting).
#[allow(
    clippy::inline_always,
    reason = "single restore-only caller in check_steps, inherits caller size codegen"
)]
#[inline(always)]
pub(crate) fn num_text_step_ok(vm: &Vm, vals: &[u64], raw: &[u64]) -> bool {
    use nstep::{step_small, step_val, step_word};
    let w = |i: usize| step_word(raw, i);
    if w(0) == DIGITS {
        step_val(vals, 1)
            .as_byte_ref()
            .and_then(|b| vm.heap.bytes(b).ok())
            .is_some_and(|b| b.is_ascii() && w(1) <= b.len() as u64)
            && step_small(raw, &[2])
    } else {
        w(0) == 0 || (w(3) <= 1 << 40 && w(4) <= w(3) && w(7) <= w(3))
    }
}
