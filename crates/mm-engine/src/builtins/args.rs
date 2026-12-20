use super::{HYPOT, MAX, MIN, NATIVES, Native, VAR, is_classmethod, native};
use crate::cont::Cont;
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Request, Vm};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use mm_core::Value;

impl Vm {
    /// Positional argument `i` (`UNDEFINED` if absent).
    #[inline]
    pub(crate) fn arg(&self, a: &CallArgs, i: u32) -> Value {
        if i < a.n {
            self.exec
                .stack
                .get((a.base + i) as usize)
                .copied()
                .unwrap_or(Value::UNDEFINED)
        } else {
            Value::UNDEFINED
        }
    }

    /// [`Vm::arg`], out of line (see [`Vm::slot_o`]). On wasm, LLVM passes
    /// it the stack's pointer and length instead of `&Vm` only while it can
    /// prove every caller's `&Vm` valid. `optimize(size)` on `dt_ord`, or on
    /// two of `hand_to_twin`, `aio_gather` and `type_dunder_call`, loses
    /// that, and `bytearray.append` runs 0.6% slower under V8 [M], so those
    /// marks are native only.
    #[inline(never)]
    #[doc(hidden)]
    pub fn arg_o(&self, a: &CallArgs, i: u32) -> Value {
        self.arg(a, i)
    }

    /// Keyword-only argument `j` (`UNDEFINED` if absent).
    #[inline]
    #[doc(hidden)]
    pub fn kwarg(&self, a: &CallArgs, j: u32) -> Value {
        if a.kw == u32::MAX {
            return Value::UNDEFINED;
        }
        self.exec
            .stack
            .get((a.kw + j) as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED)
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    pub(super) fn args_vec(&self, a: &CallArgs) -> Vec<Value> {
        (0..a.n).map(|i| self.arg_o(a, i)).collect()
    }

    /// An index argument clamped to the `i64` range, like CPython's
    /// `PyNumber_AsSsize_t(o, NULL)`.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn ssize_arg(&mut self, v: Value) -> Result<i64, Raised> {
        let v = if self.uflags(v) & crate::class::f::INDEX == 0 {
            self.unbx(v)
        } else {
            v
        };
        if Vm::is_heap_int(v) && self.int_of_o(v).is_none() {
            let neg = self.big_of(v).is_some_and(|b| b.neg);
            return Ok(if neg { i64::MIN } else { i64::MAX });
        }
        self.int_arg(v, "")
    }

    /// An int argument, or `TypeError`.
    #[cfg_attr(mm_shipped, optimize(size))]
    #[doc(hidden)]
    pub fn int_arg(&mut self, v: Value, _what: &str) -> Result<i64, Raised> {
        match self.int_of_o(v) {
            Some(i) => Ok(i),
            None if self.uflags(v) & crate::class::f::INDEX == 0
                && self.backing(v).is_some_and(Vm::is_intlike) =>
            {
                let b = self.unbx(v);
                self.int_arg(b, "")
            }
            None if Vm::is_heap_int(v) => Err(self.err(
                T::OverflowError,
                "Python int too large to convert to C ssize_t",
            )),
            None if self.uflags(v) & crate::class::f::INDEX != 0 => Err(self.need_py()),
            None => Err(self.not_integer(v)),
        }
    }

    /// Whether the `CALL_EX` at register `f` is `math.hypot(*t)`,
    /// `min(*t)` or `max(*t)` with a long argument list or tuple `t` and
    /// no keywords: [`Vm::star_fold`] then folds `t` itself, a slice per
    /// step, instead of the call laying a copy of it out on the stack in
    /// one go and the native going over it in that step.
    #[inline(never)]
    pub(crate) fn is_star_fold(&self, f: usize) -> bool {
        let [callee, t, kw] = [f, f + 1, f + 2].map(|i| self.exec.stack[i]);
        (t.is_obj_kind(ty::TUPLE as u8) || t.is_obj_kind(ty::LIST as u8))
            && self.seq_words(t).len() >= crate::ops::SEQ_LONG
            && (kw == Value::NONE || self.dict_len(kw) == 0)
            && matches!(callee.as_native(), Some(MIN | MAX | HYPOT))
    }

    /// The `CALL_EX` at register `f` that [`Vm::is_star_fold`] took.
    #[inline(never)]
    pub(crate) fn star_fold(&mut self, f: usize) -> Result<Value, Raised> {
        let [callee, t] = [self.exec.stack[f], self.exec.stack[f + 1]];
        match callee.as_native() {
            Some(idx) if idx != HYPOT && native(idx).is_some() => {
                let base = u32::try_from(f + 1).unwrap_or(u32::MAX);
                (self.modules.natives.funcs[idx as usize])(
                    self,
                    CallArgs {
                        base,
                        n: 1,
                        kw: u32::MAX,
                    },
                )
            }
            _ => (self.modules.natives.hooks.math_hypot_of)(self, t),
        }
    }

    /// Positional parameters given by keyword must be contiguous, and the
    /// `npos_out` bound at `top` must fit `n`'s arity.
    #[allow(
        clippy::inline_always,
        reason = "inline in `call_native` as before; its cold caller must not make it a call there"
    )]
    #[inline(always)]
    pub(super) fn check_bound(
        &mut self,
        n: &Native,
        top: u32,
        npos_out: u32,
    ) -> Result<(), Raised> {
        for i in 0..npos_out {
            if self.exec.stack[(top + i) as usize] == Value::UNDEFINED && i < u32::from(n.min) {
                return Err(self.missing_arg(n, i));
            }
        }
        self.check_arity(n, npos_out.max(u32::from(n.min).min(npos_out)))
    }

    /// The error for a call to `n` whose keyword `rest[0]` the clinic
    /// rejects (a parameter also given by position, or an unknown name),
    /// with `npos_out` positions bound at `top` before it. It is reported
    /// after every missing argument and the positional count, as
    /// `_PyArg_UnpackKeywords` does, so the keywords after it still bind
    /// their positions here; asyncio's functions are `def`s in CPython,
    /// which report it first.
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(super) fn rejected_keyword(
        &mut self,
        n: &Native,
        npos: u32,
        mut npos_out: u32,
        top: u32,
        rest: &[Value],
    ) -> Raised {
        let param = |vm: &Vm, k: Value| {
            let key = vm.str_ref(k);
            n.params().iter().position(|p| !p.is_empty() && p == key)
        };
        if n.module() != Some("asyncio") {
            for &k in rest {
                if let Some(i) = param(self, k).and_then(|i| u32::try_from(i).ok())
                    && i >= npos
                {
                    // Only whether a slot is bound is read now.
                    self.exec.stack[(top + i) as usize] = Value::NONE;
                    npos_out = npos_out.max(i + 1);
                }
            }
            if let Err(e) = self.check_bound(n, top, npos_out) {
                return e;
            }
        }
        // `sorted` reports through the `list.sort` it calls.
        let q = if n.name() == "sorted" {
            String::from("sort")
        } else {
            method_name(n)
        };
        // The earliest parameter given by position too, else the first
        // keyword no parameter takes.
        let mut given = usize::MAX;
        let mut unknown = None;
        for &k in rest {
            match param(self, k) {
                Some(i) if i < npos as usize => given = given.min(i),
                None if !n.kwonly().contains(self.str_ref(k)) => {
                    unknown = unknown.or(Some(k));
                }
                _ => {}
            }
        }
        let msg = if given != usize::MAX {
            let recv = usize::from(n.owner.is_some());
            conflict_msg(&q, n.params().get(given).unwrap_or(""), given + 1 - recv)
        } else if q == "dir" {
            // Its one keyword is the compiler's hidden `<scope>`; CPython
            // parses it with `PyArg_ParseTupleAndKeywords`, which does not
            // say "unexpected".
            String::from("dir() takes no keyword arguments")
        } else {
            let key = unknown.map_or("", |k| self.str_ref(k));
            // The clinic gives builtins no suggestion.
            crate::interp::unexpected_keyword(&q, &[], key)
        };
        self.err(T::TypeError, &msg)
    }

    /// The clinic's error for `n`'s required parameter `i`, not given.
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn missing_arg(&mut self, n: &Native, i: u32) -> Raised {
        let pname = n.params().get(i as usize).unwrap_or("");
        // A class method's position does not count its class.
        let pos = i + 1 - u32::from(is_classmethod(n));
        let msg = missing_msg(&clinic_name(n), pname, pos as usize);
        self.err(T::TypeError, &msg)
    }

    /// `enumerate_vectorcall` validates shapes, not individual named slots.
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(super) fn check_enumerate_keywords(
        &mut self,
        npos: u32,
        nkw: u32,
        names: Value,
    ) -> Result<(), Raised> {
        let got = npos + nkw;
        if got > 2 {
            let message = if npos == 0 {
                "enumerate() missing required argument 'iterable'".into()
            } else {
                format!("enumerate() takes at most 2 arguments ({got} given)")
            };
            return Err(self.err(T::TypeError, &message));
        }
        let first = self.str_ref(self.vslot(names, 0));
        let mut invalid = first;
        if nkw == 2 {
            if matches!(first, "iterable" | "start") {
                let second = self.str_ref(self.vslot(names, 1));
                if (first == "iterable" && second == "start")
                    || (first == "start" && second == "iterable")
                {
                    return Ok(());
                }
                invalid = second;
            }
        } else if first == if npos == 0 { "iterable" } else { "start" } {
            return Ok(());
        }
        let msg = format!("'{invalid}' is an invalid keyword argument for enumerate()");
        Err(self.err(T::TypeError, &msg))
    }

    /// [`Vm::hand_to_twin`] for a native that asked for Python code. A
    /// hand-off refused room for what it builds first (the twin's name,
    /// its arguments, its unit) ran nothing of the twin, so a native that
    /// took nothing from its arguments runs again after a collection, as
    /// when it was refused room itself (`Vm::oom_retry_hand_off`): the
    /// first hand-off beside garbage at the limit raised `MemoryError`
    /// (`repr` and `str` of a list holding a user `__repr__`). A builtin
    /// type's call is not direct: its `CALL` runs again from the fault exit.
    #[cold]
    #[inline(never)]
    pub(super) fn hand_off(
        &mut self,
        idx: u32,
        n: &Native,
        a: CallArgs,
        direct: bool,
    ) -> Result<Value, Raised> {
        let kept = self.exec.consumed.is_empty() && self.exec.partial.is_none();
        let r = self.hand_to_twin(idx, n, a);
        if r.is_err() && kept {
            if direct {
                if self.oom_retry_hand_off(n, &a) {
                    return Err(Raised);
                }
            } else {
                // A builtin type's call: the fault exit decides
                // (`Vm::oom_retry_fault`).
                self.gc.hand_off_refused = self.op_stamp();
            }
        }
        r
    }

    /// A builtin met user objects or generators it cannot handle without
    /// running Python code: it continues in its prelude twin
    /// (`_name` or `_type_name`), called with the positional arguments as
    /// a tuple and then each keyword-only value (`_MISSING` if absent).
    /// Builtins without a twin run again on materialized iterables
    /// (`_mcall`).
    #[cfg_attr(all(mm_shipped, not(target_arch = "wasm32")), optimize(size))]
    fn hand_to_twin(&mut self, idx: u32, n: &Native, a: CallArgs) -> Result<Value, Raised> {
        let name = match n.owner {
            Some(o) => format!("_{}_{}", o.name(), n.name()),
            None => format!("_{}", n.name()),
        };
        let mut pos = self.args_vec(&a);
        if self.exec.partial.is_some() {
            // `collect` stopped part way through an argument: the native
            // itself runs again once the prelude has gathered the rest.
            self.exec.consumed.clear();
            let kw = self.native_kwargs(n, &a)?;
            let (f, args, _) = self.slow_call(Value::native(idx), pos.clone(), kw)?;
            if f != Value::native(idx) {
                return Ok(self.request_call(f, args, Cont::None));
            }
        }
        for p in &mut pos {
            *p = self.unconsume(*p)?;
        }
        self.exec.consumed.clear();
        let t = self.alloc_tuple(&pos)?;
        let mut args = alloc::vec![t];
        for j in 0..u32::try_from(n.kwonly().len()).unwrap_or(0) {
            let v = self.kwarg(&a, j);
            args.push(if v == Value::UNDEFINED {
                self.render.missing
            } else {
                v
            });
        }
        let k = self.intern(&name)?;
        // A native of a bundled Python module continues in that module's
        // `_<name>_py`, a method of a module's type in its `_<Type>_<name>`.
        let module_twin = match (n.owner, n.module()) {
            (None, Some(m)) => self.std_global(m, &format!("_{}_py", n.name()))?,
            (Some(o), _) => self.std_global(o.module(), &name)?,
            _ => None,
        };
        // A module's native never continues in the twin of the builtin of
        // the same name (`math.pow` is not `pow`).
        let shadows = n.module().is_some()
            && NATIVES
                .iter()
                .any(|b| b.owner.is_none() && b.module == 0 && b.name() == n.name());
        let twin = match module_twin {
            Some(f) => Some(f),
            None if shadows => None,
            None => self.prelude_get(k)?,
        };
        if let Some(f) = twin {
            self.exec.request = Some(Request::Call {
                func: f,
                args: args.into(),
                kw: Value::NONE,
                cont: Cont::None,
                outer: Cont::None,
            });
            return Ok(Value::UNDEFINED);
        }
        if n.owner.is_some() && n.name().starts_with("__") && n.name().ends_with("__") {
            // A slot wrapper: one generic twin.
            let name = self.new_str(n.name())?;
            return self.prelude_request("_slot", alloc::vec![name, t], Cont::None);
        }
        // Keyword-only values back into a dict for the generic fallback.
        let kw = self.native_kwargs(n, &a)?;
        let f = Value::native(idx);
        self.prelude_request("_mcall", alloc::vec![f, t, kw], Cont::None)
    }

    /// Global `name` of bundled Python module `module`, once it is loaded.
    #[cfg_attr(mm_shipped, optimize(size))]
    #[doc(hidden)]
    pub fn std_global(&mut self, module: &str, name: &str) -> Result<Option<Value>, Raised> {
        let g = self
            .modules
            .stdlib
            .iter()
            .position(|s| s.name == module)
            .and_then(|i| self.modules.std_globals.get(i).copied())
            .filter(|g| *g != Value::NONE);
        match g {
            Some(g) => {
                let k = self.intern(name)?;
                Ok(self.dict_get_str(g, k))
            }
            None => Ok(None),
        }
    }

    /// A native call's keyword-only values as a dict (absent ones left out).
    #[cfg_attr(mm_shipped, optimize(size))]
    fn native_kwargs(&mut self, n: &Native, a: &CallArgs) -> Result<Value, Raised> {
        let kw = self.new_dict()?;
        for (j, kname) in n.kwonly().iter().enumerate() {
            let v = self.kwarg(a, u32::try_from(j).unwrap_or(0));
            if v != Value::UNDEFINED {
                if kname == "**" {
                    for (k2, v2) in self.dict_items_vec(v) {
                        self.dict_set(kw, k2, v2)?;
                    }
                } else {
                    let kk = self.intern(kname)?;
                    self.dict_set(kw, kk, v)?;
                }
            }
        }
        Ok(kw)
    }

    pub(super) fn check_arity(&mut self, n: &Native, got: u32) -> Result<(), Raised> {
        let (min, max) = (u32::from(n.min), u32::from(n.max));
        if got >= min && (n.max == VAR || got <= max) {
            return Ok(());
        }
        let method = n.owner.is_some();
        if method && got == 0 {
            // An unbound method called with no receiver.
            // A dunder is a slot wrapper in CPython, with its own wording
            // (as in `own_self`).
            let (owner, name) = (n.owner.map_or("object", T::name), n.name());
            let msg = if name.starts_with("__") {
                format!("descriptor '{name}' of '{owner}' object needs an argument")
            } else {
                format!("unbound method {owner}.{name}() needs an argument")
            };
            return Err(self.err(T::TypeError, &msg));
        }
        let (got, min, max) = if method {
            (got.saturating_sub(1), min - 1, max.saturating_sub(1))
        } else {
            (got, min, max)
        };
        let q = qualname(n);
        let named = n
            .params()
            .get(got as usize + usize::from(method))
            .unwrap_or("");
        let msg = if n.name() == "enumerate" {
            if got == 0 {
                "enumerate() missing required argument 'iterable'".into()
            } else {
                format!("enumerate() takes at most 2 arguments ({got} given)")
            }
        } else if n.module() == Some("asyncio") {
            // asyncio's functions are Python `def`s in CPython, each with
            // at most one required parameter.
            let s = if max == 1 { "" } else { "s" };
            if got < min {
                format!("{q}() missing 1 required positional argument: '{named}'")
            } else if min == max {
                format!("{q}() takes {max} positional argument{s} but {got} were given")
            } else {
                format!("{q}() takes from {min} to {max} positional arguments but {got} were given")
            }
        } else if method
            && got < min
            && named.is_empty()
            && n.params().iter().any(|p| !p.is_empty())
        {
            // A clinic method taking keywords, short of its positional-only
            // parameters (`str.replace`).
            let least = if min < max { "at least" } else { "exactly" };
            takes_msg(n.name(), least, min as usize, "positional ", got as usize)
        } else if got < min && !named.is_empty() {
            missing_msg(&clinic_name(n), named, got as usize + 1)
        } else if min == max && !method && n.module().is_some() && !n.kwonly().is_empty() {
            // Clinic functions with positional-only and keyword-only
            // parameters count the positional ones.
            takes_msg(&q, "exactly", min as usize, "positional ", got as usize)
        } else if min == 1 && max == 1 && !matches!(n.name(), "sorted" | "reversed") {
            // METH_O functions of modules are named with their module.
            match (n.owner, n.module()) {
                (None, Some(m)) if m != "_mm" => {
                    format!("{m}.{q}() takes exactly one argument ({got} given)")
                }
                _ => format!("{q}() takes exactly one argument ({got} given)"),
            }
        } else if min == 0 && max == 0 && method && !n.kwonly().is_empty() {
            // A clinic method with keyword-only parameters alone (`list.sort`).
            format!("{}() takes no positional arguments", n.name())
        } else if min == 0 && max == 0 {
            format!("{q}() takes no arguments ({got} given)")
        } else if method && got > max && n.params().iter().any(|p| !p.is_empty()) {
            // A clinic method taking keywords; with keyword-only ones too,
            // it counts the positional ones.
            let what = if n.kwonly().is_empty() {
                ""
            } else {
                "positional "
            };
            takes_msg(n.name(), "at most", max as usize, what, got as usize)
        } else {
            let s = |k: u32| if k == 1 { "" } else { "s" };
            // A builtin type's `__init__` names the type, as CPython's.
            let name = match n.owner {
                Some(t) if n.name() == "__init__" => t.name(),
                _ => n.name(),
            };
            if min == max {
                format!("{name} expected {min} argument{}, got {got}", s(min))
            } else if got < min {
                format!(
                    "{name} expected at least {min} argument{}, got {got}",
                    s(min)
                )
            } else if matches!(n.name(), "bytes" | "pow" | "round" | "sum" | "__import__") {
                // Each takes two or more.
                takes_msg(n.name(), "at most", max as usize, "", got as usize)
            } else {
                format!(
                    "{name} expected at most {max} argument{}, got {got}",
                    s(max)
                )
            }
        };
        Err(self.err(T::TypeError, &msg))
    }

    /// `self` of a method `set` and `frozenset` share.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(super) fn check_anyset(&mut self, a: &CallArgs, name: &str) -> Result<Value, Raised> {
        let s = self.arg_o(a, 0);
        if self.type_of(s) == T::frozenset {
            return Ok(s);
        }
        self.check_self(a, T::set, name)
    }

    /// Checks that positional argument 0 has builtin type `owner`.
    #[doc(hidden)]
    pub fn check_self(&mut self, a: &CallArgs, owner: T, name: &str) -> Result<Value, Raised> {
        let s = self.arg(a, 0);
        let t = self.type_of(s);
        if t == owner || (owner == T::int && t == T::bool) {
            return Ok(s);
        }
        Err(self.err(
            T::TypeError,
            &format!(
                "descriptor '{name}' for '{}' objects doesn't apply to a '{}' object",
                owner.name(),
                t.name()
            ),
        ))
    }
}

/// A module function whose body is its module's Python `_<name>_py`, or a
/// builtin whose body is its prelude twin.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn to_module_twin(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    Err(vm.need_py())
}

/// The name a missing-argument message gives: class methods, which the
/// clinic names bare, as `from_bytes()`, others by [`qualname`].
#[cfg_attr(mm_shipped, optimize(size))]
fn clinic_name(n: &Native) -> String {
    if is_classmethod(n) {
        n.name().into()
    } else {
        qualname(n)
    }
}

/// A C parser's count error: "`q`() takes `how` `n` `kind`argument(s)
/// (`given` given)".
#[cold]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn takes_msg(q: &str, how: &str, n: usize, kind: &str, given: usize) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{q}() takes {how} {n} {kind}argument{s} ({given} given)")
}

/// A C parser's error for required parameter `p`, position `pos`, not given.
#[cold]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn missing_msg(q: &str, p: &str, pos: usize) -> String {
    format!("{q}() missing required argument '{p}' (pos {pos})")
}

/// A C parser's error for parameter `p`, position `pos`, given by name too.
#[cold]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn conflict_msg(q: &str, p: &str, pos: usize) -> String {
    format!("argument for {q}() given by name ('{p}') and position ({pos})")
}

/// The name the clinic gives `n` in its messages: a method's bare.
pub(super) fn method_name(n: &Native) -> String {
    if n.owner.is_some() {
        n.name().into()
    } else {
        qualname(n)
    }
}

pub(super) fn qualname(n: &Native) -> String {
    match n.owner {
        Some(o) => format!("{}.{}", o.name(), n.name()),
        None => n.name().into(),
    }
}
