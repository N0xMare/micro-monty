//! Cold `_mm.*` module natives compiled at `opt-level = "z"`.

use alloc::{format, string::String, vec, vec::Vec};
use mm_core::Value;
use mm_engine::class::Dn;
use mm_engine::mmmod::{MAX_PARAMS, MAX_SYNTH, signature_code};
use mm_engine::types::{T, ty};
use mm_engine::vm::{CallArgs, GSLOT_PRELUDE, GuestGc, Raised, Vm, fn_slot};

/// `_mm.nfkc_table()`: a `str.translate` table of every character the
/// lexer's NFKC maps (`mm_parse::nfkc_push`) to what it maps it to, so
/// `collections.namedtuple` compares its fields as CPython's compile of
/// `__new__` does, in charged steps that park. Built once per session.
pub(crate) fn mm_nfkc_table(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    // The last character the lexer maps is U+1D7FF.
    const LAST: u32 = 0x1D7FF;
    let table = vm.new_dict()?;
    let mut to = String::new();
    for c in (0x80..=LAST).filter_map(char::from_u32) {
        to.clear();
        mm_parse::nfkc_push(&mut to, c);
        if to.chars().ne(core::iter::once(c)) {
            let (k, v) = (vm.new_int(i64::from(u32::from(c)))?, vm.new_str(&to)?);
            vm.dict_set(table, k, v)?;
        }
    }
    vm.burn(u64::from(LAST) / 64);
    Ok(table)
}

/// `_mm.signature(name, qualname, params, kwonly, defaults, kwdefaults,
/// impl)`: a Python function named `name`/`qualname` whose parameters are
/// `params` (positional) and `kwonly` (keyword-only), with `defaults` (a
/// tuple or `None`) and `kwdefaults` (a dict or `None`); a call binds its
/// arguments as CPython would (and reports errors the same way) and
/// returns `impl(*params, *kwonly)`.
#[doc(hidden)]
pub fn mm_signature(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (name, qualname) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    let (defaults, kwdefaults, imp) = (vm.arg_o(&a, 4), vm.arg_o(&a, 5), vm.arg_o(&a, 6));
    let mut names: Vec<String> = Vec::new();
    // Each collected once: a one-shot iterator has nothing left the second
    // time.
    let mut kwonly = 0;
    for i in [2, 3] {
        let items = vm.collect(vm.arg_o(&a, i))?;
        for &v in &items {
            if !Vm::is_str(v) {
                return Err(vm.err(T::TypeError, "parameter names must be str"));
            }
            names.push(String::from(vm.str_ref(v)));
        }
        kwonly = items.len();
    }
    let argc = names.len() - kwonly;
    if !Vm::is_str(name) || !Vm::is_str(qualname) {
        return Err(vm.err(T::TypeError, "names must be str"));
    }
    if defaults != Value::NONE && !defaults.is_obj_kind(ty::TUPLE as u8) {
        return Err(vm.err(T::TypeError, "defaults must be a tuple or None"));
    }
    if kwdefaults != Value::NONE && !kwdefaults.is_obj_kind(ty::DICT as u8) {
        return Err(vm.err(T::TypeError, "kwdefaults must be a dict or None"));
    }
    if names.len() > MAX_PARAMS {
        let msg = format!("micro-monty does not support more than {MAX_PARAMS} parameters here");
        return Err(vm.err(T::ValueError, &msg));
    }
    let found = vm.code_synth().binary_search_by(|&ci| {
        let c = &vm.code_obj(ci).map(|co| &co.code);
        let Some(c) = c else {
            return core::cmp::Ordering::Less;
        };
        (c.params.argcount as usize).cmp(&argc).then_with(|| {
            c.varnames[..c.varnames.len() - 1]
                .iter()
                .map(|s| &**s)
                .cmp(names.iter().map(String::as_str))
        })
    });
    let ci = match found {
        Ok(i) => vm.code_synth()[i],
        Err(i) => {
            if vm.code_synth().len() >= MAX_SYNTH {
                return Err(vm.err(T::MemoryError, ""));
            }
            if vm.code_synth().len() == vm.code_synth_mut().capacity() {
                let extra = vm.code_synth().len().max(4);
                vm.vm_reserve_code(extra as u64 * size_of::<u32>() as u64)?;
                let result = vm.code_synth_mut().try_reserve_exact(extra);
                vm.vm_reserve_code(0)?;
                result.map_err(|_| vm.err(T::MemoryError, ""))?;
            }
            let ci = vm.add_code(signature_code(&names, argc))?;
            vm.code_synth_mut().insert(i, ci);
            ci
        }
    };
    let cell = vm.new_cell(imp)?;
    let closure = vm.alloc_tuple(&[cell])?;
    let r = {
        let res = vm.heap.alloc_init(
            ty::FUNC,
            0,
            &[
                name,
                qualname,
                defaults,
                kwdefaults,
                closure,
                Value::NONE,
                Value::NONE,
            ],
            &[u64::from(ci)],
        );
        vm.hx(res)
    }?;
    Ok(Value::from_ref(r, ty::FUNC as u8))
}

/// `_mm.index(obj[, absent])`: an exact int, or `absent` only when there
/// is no slot. An explicit `__index__ = None` still has a slot.
pub(crate) fn mm_index(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let x = vm.arg_o(&a, 0);
    let n = vm.int_unbx(x);
    if Vm::is_intlike(n) {
        return Ok(if n == Value::TRUE || n == Value::FALSE {
            Value::int(i64::from(n == Value::TRUE)).unwrap_or(Value::NONE)
        } else {
            n
        });
    }
    if a.n > 1 {
        let slot = vm.dn(Dn::Index)?;
        if vm.class_lookup(vm.class_of(x), slot).is_none() {
            return Ok(vm.arg_o(&a, 1));
        }
    }
    vm.prelude_request("_index_exact", vec![x], mm_engine::cont::Cont::None)
}

/// `types.MethodType(func, obj)` (`type(obj.method)` called): `func` bound
/// to `obj`.
pub(crate) fn mm_method(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (f, obj) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if !mm_engine::builtins::is_callable(vm, f) {
        return Err(vm.err(T::TypeError, "first argument must be callable"));
    }
    if obj == Value::NONE {
        return Err(vm.err(T::TypeError, "instance must not be None"));
    }
    vm.new_method(f, obj)
}

/// `_mm.gc_collect()`: asks for a collection that starts after this call,
/// run a step per safepoint (`gc.collect` waits for it with `gc_wait`).
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
pub(crate) fn mm_gc_collect(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.guest_collection(GuestGc::Collect);
    Ok(Value::NONE)
}

/// `_mm.gc_wait()`: whether the collection `gc_collect` asked for is still
/// running (the next safepoint then runs its next step).
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
pub(crate) fn mm_gc_wait(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    Ok(Value::from_bool(vm.gc_waiting()))
}

/// `_mm.caller(stacklevel, skip_file_prefixes)`: the frame CPython's
/// `_warnings.warn` attributes a warning to, as `(filename, lineno,
/// globals)`, or `None` when `stacklevel` runs off the stack.
pub(crate) fn mm_caller(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let level = vm.int_arg(vm.arg_o(&a, 0), "")?;
    let only_globals = vm.arg_o(&a, 1) == Value::NONE;
    let mut prefixes: Vec<String> = Vec::new();
    if !only_globals {
        for &p in &vm.collect(vm.arg_o(&a, 1))? {
            if Vm::is_str(p) {
                prefixes.push(String::from(vm.str_ref(p)));
            }
        }
    }
    let frames = vm.walk_frames_pcs();
    vm.burn(frames.len() as u64);
    let file = |ci: u32| vm.source_of(ci).map_or("", |s| s.name.as_str());
    let mut user = frames
        .iter()
        .filter(|&&(ci, _)| vm.code_obj(ci).is_some_and(|c| c.gslot != GSLOT_PRELUDE));
    let mut found = user.next();
    for _ in 1..level {
        if found.is_none() {
            break;
        }
        found = user
            .by_ref()
            .find(|&&(ci, _)| !prefixes.iter().any(|p| file(ci).starts_with(p.as_str())));
    }
    let Some((ci, call_pc)) = found.copied() else {
        return Ok(Value::NONE);
    };
    let Some(c) = vm.code_obj(ci) else {
        return Ok(Value::NONE);
    };
    let globals = vm.globals_of(c);
    if only_globals {
        return Ok(globals);
    }
    let line = c.code.position(call_pc).map_or(0, |p| p.pos.line);
    let name = String::from(file(ci));
    let parts = [vm.new_str(&name)?, vm.new_int(i64::from(line))?, globals];
    vm.alloc_tuple(&parts)
}

/// `_mm.locals()`: the guest scope behind the prelude's `_locals` frame.
/// `_mm.locals(True)`: the locals of the function a class statement runs
/// in, past the bodies of the classes it is nested in, or `None` at module
/// level.
pub(crate) fn mm_locals(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let function = a.n > 0;
    let mut base = vm.frame_base();
    let mut sp = vm.specials_len();
    for _ in 0..vm.exec_depth() {
        let Some((ci, call_pc)) = vm.caller_frame_step(&mut base, &mut sp) else {
            break;
        };
        vm.burn(1);
        let Some(c) = vm.code_obj(ci) else {
            break;
        };
        if c.prelude {
            continue;
        }
        let code = alloc::sync::Arc::clone(&c.code);
        let globals = vm.globals_of(c);
        let in_comp = |n: &mm_compile::bytecode::RegName| n.start <= call_pc && call_pc < n.end;
        let comp = code.reg_names.iter().any(in_comp);
        let class = code.varnames.first().is_some_and(|n| &**n == ".ns");
        vm.burn(code.reg_names.len() as u64);
        if function && class {
            continue;
        }
        if function && code.is_module {
            return Ok(Value::NONE);
        }
        if !comp && (code.is_module || class) {
            let ns = if class {
                vm.stack_get(base).unwrap_or(Value::NONE)
            } else {
                globals
            };
            return vm.prelude_request("_GlobalsView", vec![ns], mm_engine::cont::Cont::None);
        }
        let d = vm.new_dict()?;
        let dead = code.dead_at(call_pc);
        let vars = if class {
            &[][..]
        } else {
            code.varnames.as_slice()
        };
        if !class {
            vm.burn(vars.len() as u64);
        }
        let vars = vars.iter().map(|n| &**n).enumerate();
        // Walk outer comprehensions first so the inner binding wins.
        let regs = code
            .reg_names
            .iter()
            .rev()
            .filter(|n| in_comp(n))
            .map(|n| (n.reg as usize, n.name.as_str()));
        for (i, n) in vars.chain(regs) {
            if dead[i / 64] >> (i % 64) & 1 == 0
                && let Some(v) = vm.stack_get(base + i)
            {
                let v = if v.is_obj_kind(ty::CELL as u8) {
                    vm.vslot(v, 0)
                } else {
                    v
                };
                if v != Value::UNDEFINED && !Vm::is_dead_val(v) {
                    let k = vm.intern(n)?;
                    vm.dict_set(d, k, v)?;
                }
            }
        }
        return Ok(d);
    }
    Err(vm.err(T::RuntimeError, "locals() has no guest caller"))
}

/// `_mm.code_kind(f)`: 0 for anything but a Python function, else 1, or
/// 2 for a generator function, 3 for a coroutine function, 4 for an async
/// generator function (`types.coroutine` reads it).
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
pub(crate) fn mm_code_kind(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let f = vm.arg_o(&a, 0);
    let mut kind = 0;
    if f.is_obj_kind(ty::FUNC as u8) {
        let ci = vm.vslot_raw_of(f, fn_slot::CODE);
        if let Some(c) = u32::try_from(ci).ok().and_then(|i| vm.code_obj(i)) {
            kind = match (c.code.is_generator, c.code.is_coroutine) {
                (true, _) => 2,
                (false, true) => 3,
                (false, false) => 1,
            };
        }
    }
    Ok(Value::int(kind).unwrap_or(Value::NONE))
}

/// `_mm.clock()`: the host's wall clock, seconds since the epoch.
pub(crate) fn mm_clock(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.bump_outside_reads();
    match vm.read_wall_clock() {
        Some(t) => Ok(Value::float(t)),
        None => Err(vm.err(
            T::RuntimeError,
            "this sandbox has no clock: the host has not provided one",
        )),
    }
}

/// `_mm.local_zone()`: the host's local time zone as TZif bytes, or None
/// (UTC).
pub(crate) fn mm_local_zone(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    match vm.take_local_zone() {
        Some(z) => {
            let r = vm.new_bytes(&z);
            vm.put_local_zone(z);
            r
        }
        None => Ok(Value::NONE),
    }
}

/// `_mm.tzif(key)`: zone `key`'s TZif bytes from the host's zone source,
/// `None` if it has no such zone, `False` if there is no source.
pub(crate) fn mm_tzif(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let key = vm.arg_o(&a, 0);
    if !Vm::is_str(key) {
        return Err(vm.err(T::TypeError, "zone key must be str"));
    }
    let key = String::from(vm.str_ref(key));
    if !vm.has_zone_source() {
        return Ok(Value::FALSE);
    }
    // Enforce the host's relative, normalized keys at the host boundary
    // even when called directly (docs/user-guide.md).
    if key.contains('\0') || key.split('/').any(|p| matches!(p, "" | "." | "..")) {
        return Ok(Value::NONE);
    }
    match vm.read_zone_source(&key) {
        None => Ok(Value::FALSE),
        Some(Some(data)) => vm.new_bytes(&data),
        Some(None) => Ok(Value::NONE),
    }
}

/// `_mm.urandom(n)`: `n` bytes from the host's entropy source.
pub(crate) fn mm_urandom(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let n = vm.int_arg(vm.arg_o(&a, 0), "")?;
    if n < 0 {
        return Err(vm.err(T::ValueError, "negative argument not allowed"));
    }
    if n as u64 > mm_core::MAX_OBJECT_BYTES {
        return Err(vm.err(T::MemoryError, ""));
    }
    let n = n as usize;
    // fill_entropy borrows the whole VM, so the arena destination and
    // the host's buffer must both fit before we consume any entropy.
    let _scratch = vm.hx(vm.heap.reserve_scratch(n))?;
    let mut buf = Vec::new();
    let hint = (n as u64 + 64).min(mm_core::MAX_OBJECT_BYTES);
    if !vm.heap.would_fit(hint) || buf.try_reserve_exact(n).is_err() {
        return Err(vm.err(T::MemoryError, ""));
    }
    buf.resize(n, 0);
    vm.bump_outside_reads();
    if !vm.fill_entropy(&mut buf) {
        return Err(vm.err(
            T::RuntimeError,
            "this sandbox has no source of randomness: the host has not provided one",
        ));
    }
    vm.burn(n as u64 / 64);
    vm.new_bytes(&buf)
}

/// `_mm.os_function(name)`: the host function the embedder registered to
/// handle OS operation `name` (`os.getenv`, `Path.read_text`, ...), or
/// `None` (docs/spec.md §10: OS operations are host calls). Only a host
/// function under a dotted name, the OS hooks' names: never another
/// builtin.
#[doc(hidden)]
pub fn mm_os_function(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let name = vm.arg_o(&a, 0);
    if !Vm::is_str(name) {
        return Err(vm.err(T::TypeError, "name must be str"));
    }
    let name = String::from(vm.str_ref(name));
    if !name.contains('.') {
        return Ok(Value::NONE);
    }
    let k = vm.intern(&name)?;
    Ok(vm
        .dict_get_str(vm.builtins_dict(), k)
        .filter(|f| f.is_obj_kind(ty::HOSTFN as u8))
        .unwrap_or(Value::NONE))
}

/// `_mm.exc_name(e)`: the `name` a `NameError` or `AttributeError` keeps,
/// as CPython's `AttributeError.__reduce__` reads it, past any `name` its
/// class defines; `None` for other values.
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
pub(crate) fn mm_exc_name(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = vm.arg_o(&a, 0);
    if !e.is_obj_kind(ty::EXC as u8) {
        return Ok(Value::NONE);
    }
    Ok(vm.exc_name_attr(e, "name").unwrap_or(Value::NONE))
}

/// `_mm.make_class(name, bases, ns, kwargs, cell, meta, mro)`: the class
/// `_class_big` checked the bases of and merged the MRO of.
pub(crate) fn mm_make_class(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let [name, bases, ns, kwargs, cell, meta, mro] =
        core::array::from_fn(|i| vm.arg_o(&a, i as u32));
    let c = vm.class_with_mro(name, &vm.tuple_items(bases), ns, vm.tuple_items(mro))?;
    vm.class_made(c, kwargs, cell, meta)
}
