//! `_mm`: engine helpers for the bundled Python modules (docs/spec.md
//! §12). The stdlib builds what CPython builds with `exec` (namedtuple's
//! `__new__`, dataclasses' `__init__`) from these, without compiling
//! source at run time.

use crate::class::Dn;
use crate::types::{T, ty};
use crate::vm::{CallArgs, CodeObj, GSLOT_PRELUDE, Raised, Vm};
use alloc::{format, string::String, sync::Arc, vec, vec::Vec};
use mm_compile::bytecode::{Code, ParamSpec, op};
use mm_core::Value;

/// Signature codes one session may synthesize (each is outside the arena).
pub(crate) const MAX_SYNTH: usize = 4096;

/// Most parameters a synthesized signature takes (registers are bytes).
pub(crate) const MAX_PARAMS: usize = 126;

/// `_mm.nfkc_table()`: a `str.translate` table of every character the
/// lexer's NFKC maps (`mm_parse::nfkc_push`) to what it maps it to, so
/// `collections.namedtuple` compares its fields as CPython's compile of
/// `__new__` does, in charged steps that park. Built once per session.
#[cfg_attr(mm_shipped, optimize(size))]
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
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_signature(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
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
    let found = vm.code.synth.binary_search_by(|&ci| {
        let c = &vm.code.codes[ci as usize].code;
        (c.params.argcount as usize).cmp(&argc).then_with(|| {
            c.varnames[..c.varnames.len() - 1]
                .iter()
                .map(|s| &**s)
                .cmp(names.iter().map(String::as_str))
        })
    });
    let ci = match found {
        Ok(i) => vm.code.synth[i],
        Err(i) => {
            if vm.code.synth.len() >= MAX_SYNTH {
                return Err(vm.err(T::MemoryError, ""));
            }
            if vm.code.synth.len() == vm.code.synth.capacity() {
                let extra = vm.code.synth.len().max(4);
                vm.reserve_code(extra as u64 * size_of::<u32>() as u64)?;
                let result = vm.code.synth.try_reserve_exact(extra);
                vm.reserve_code(0)?;
                result.map_err(|_| vm.err(T::MemoryError, ""))?;
            }
            let ci = vm.add_code(signature_code(&names, argc))?;
            vm.code.synth.insert(i, ci);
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

/// The code of a signature function: parameters in registers `0..n`, the
/// implementation's cell in `n`, then `impl(*params)`.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn signature_code(names: &[String], argc: usize) -> Code {
    let n = names.len();
    // `n <= MAX_PARAMS`, so every register fits a byte.
    let reg = |i: usize| u8::try_from(i).unwrap_or(u8::MAX);
    let word = |b: [u8; 4]| u32::from_le_bytes(b);
    let mut bc = Vec::with_capacity(n + 5);
    bc.push(word([op::LDA_DEREF, reg(n), 0, 0]));
    bc.push(word([op::STAR, reg(n + 1), 0, 0]));
    // Arguments from `R[n+3]`: `R[n+2]` is the call's link slot.
    for i in 0..n {
        bc.push(word([op::MOV, reg(i), reg(n + 3 + i), 0]));
    }
    // `CALL r n ic`: the IC operand is the second word.
    bc.extend_from_slice(&[word([op::CALL, reg(n + 1), reg(n), 0]), 0]);
    bc.push(u32::from(op::RETURN));
    // Exact capacities, as a restore decodes them: code is charged by them.
    let mut varnames: Vec<Arc<str>> = Vec::with_capacity(n + 1);
    varnames.extend(names.iter().map(|s| Arc::from(s.as_str())));
    varnames.push(Arc::from("impl"));
    Code {
        name: Arc::from("<signature>"),
        qualname: Arc::from("<signature>"),
        bytecode: bc,
        nregs: u32::try_from(2 * n + 3).unwrap_or(u32::MAX),
        varnames,
        params: ParamSpec {
            argcount: u32::try_from(argc).unwrap_or(0),
            posonly: 0,
            kwonly: u32::try_from(n - argc).unwrap_or(0),
            varargs: false,
            varkw: false,
            clinic: false,
        },
        freevars: alloc::vec![reg(n)],
        freenames: alloc::vec![Arc::from("impl")],
        n_ics: 1,
        ..Code::default()
    }
}

impl Vm {
    /// Adds an engine code object (hidden from tracebacks, no globals) to
    /// the code table; returns its index.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn add_code(&mut self, code: Code) -> Result<u32, Raised> {
        let Ok(ci) = u32::try_from(self.code.codes.len()) else {
            return Err(self.err(T::MemoryError, ""));
        };
        self.reserve_code(CodeObj::load_bytes(&code))?;
        let name = self.intern(&code.name)?;
        let qualname = self.intern(&code.qualname)?;
        if Arc::make_mut(&mut self.code.codes)
            .try_reserve_exact(1)
            .is_err()
            || self
                .code
                .ics
                .try_reserve_exact(code.n_ics as usize)
                .is_err()
        {
            self.reserve_code(0)?;
            return Err(self.err(T::MemoryError, ""));
        }
        let ic_base = u32::try_from(self.code.ics.len()).unwrap_or(u32::MAX);
        self.code.ics.extend(core::iter::repeat_n(
            crate::vm::Ic::Empty,
            code.n_ics as usize,
        ));
        Arc::make_mut(&mut self.code.codes).push(Arc::new(CodeObj {
            code: code.into(),
            consts: Vec::new(),
            names: Vec::new(),
            name,
            qualname,
            ic_base,
            module_base: ci,
            source: u32::MAX,
            prelude: true,
            gslot: GSLOT_PRELUDE,
            reclaim_live: false,
            reclaim_index: 0,
        }));
        self.reserve_code(0)?;
        Ok(ci)
    }
}

/// `_mm.backing(obj)`: the builtin value an instance of a builtin-type
/// subclass extends (`obj` itself for others).
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_backing(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    Ok(vm.unbx(vm.arg_o(&a, 0)))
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
    vm.prelude_request("_index_exact", vec![x], crate::cont::Cont::None)
}

/// `types.MethodType(func, obj)` (`type(obj.method)` called): `func` bound
/// to `obj`.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_method(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let (f, obj) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if !crate::builtins::is_callable(vm, f) {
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
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_gc_collect(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.guest_collection(crate::vm::GuestGc::Collect);
    Ok(Value::NONE)
}

/// `_mm.gc_wait()`: whether the collection `gc_collect` asked for is still
/// running (the next safepoint then runs its next step).
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_gc_wait(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    Ok(Value::from_bool(vm.gc_waiting()))
}

/// `_mm.caller(stacklevel, skip_file_prefixes)`: the frame CPython's
/// `_warnings.warn` attributes a warning to, as `(filename, lineno,
/// globals)`, or `None` when `stacklevel` runs off the stack. Level 1 is
/// the caller of the Python function that calls this; each further level
/// steps to the next frame whose filename starts with none of the
/// prefixes. Prelude frames are skipped: CPython runs that code in C.
/// With `None` for the prefixes, it returns only that frame's globals
/// (`globals()`, class-syntax `TypedDict`), without copying the file name
/// into a new string or building the tuple.
#[cfg_attr(mm_shipped, optimize(size))]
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
    let frames = crate::interp::walk_frames(
        &vm.exec.stack,
        &vm.exec.specials,
        &vm.code.codes,
        vm.exec.frame_base,
        vm.exec.depth,
    )
    .unwrap_or_default();
    vm.burn(frames.len() as u64);
    let file = |ci: u32| vm.source_of(ci).map_or("", |s| s.name.as_str());
    let mut user = frames.iter().filter(|f| {
        vm.code
            .codes
            .get(f.code as usize)
            .is_some_and(|c| c.gslot != GSLOT_PRELUDE)
    });
    let mut found = user.next();
    for _ in 1..level {
        if found.is_none() {
            break;
        }
        found = user.by_ref().find(|f| {
            !prefixes
                .iter()
                .any(|p| file(f.code).starts_with(p.as_str()))
        });
    }
    let Some(f) = found.copied() else {
        return Ok(Value::NONE);
    };
    let Some(c) = vm.code.codes.get(f.code as usize).cloned() else {
        return Ok(Value::NONE);
    };
    if only_globals {
        return Ok(vm.globals_of(&c));
    }
    let line = c.code.position(f.call_pc).map_or(0, |p| p.pos.line);
    let name = String::from(file(f.code));
    let parts = [
        vm.new_str(&name)?,
        vm.new_int(i64::from(line))?,
        vm.globals_of(&c),
    ];
    vm.alloc_tuple(&parts)
}

/// `_mm.locals()`: the guest scope behind the prelude's `_locals` frame.
/// `_mm.locals(True)`: the locals of the function a class statement runs
/// in, past the bodies of the classes it is nested in, or `None` at module
/// level (class-syntax `TypedDict` reads its annotations' names there, as
/// CPython's `__annotate__` reads the names it closes over).
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_locals(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let function = a.n > 0;
    let mut base = vm.exec.frame_base;
    let mut sp = vm.exec.specials.len();
    for _ in 0..vm.exec.depth {
        let Some(f) = crate::interp::caller_frame(
            &vm.exec.stack,
            &vm.exec.specials,
            &vm.code.codes,
            &mut base,
            &mut sp,
        ) else {
            break;
        };
        vm.burn(1);
        let c = vm.code.codes[f.code as usize].clone();
        if c.prelude {
            continue;
        }
        let code = &c.code;
        let in_comp = |n: &mm_compile::bytecode::RegName| n.start <= f.call_pc && f.call_pc < n.end;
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
                vm.exec.stack[base]
            } else {
                vm.globals_of(&c)
            };
            return vm.prelude_request("_GlobalsView", vec![ns], crate::cont::Cont::None);
        }
        let d = vm.new_dict()?;
        let dead = code.dead_at(f.call_pc);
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
                && let Some(&v) = vm.exec.stack.get(base + i)
            {
                let v = if v.is_obj_kind(ty::CELL as u8) {
                    vm.vslot(v, 0)
                } else {
                    v
                };
                if v != Value::UNDEFINED && v != crate::interp::DEAD {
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
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_code_kind(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let f = vm.arg_o(&a, 0);
    let mut kind = 0;
    if f.is_obj_kind(ty::FUNC as u8) {
        let ci = vm.vslot_raw_of(f, crate::vm::fn_slot::CODE);
        if let Some(c) = usize::try_from(ci).ok().and_then(|i| vm.code.codes.get(i)) {
            kind = match (c.code.is_generator, c.code.is_coroutine) {
                (true, true) => 4,
                (true, false) => 2,
                (false, true) => 3,
                (false, false) => 1,
            };
        }
    }
    Ok(Value::int(kind).unwrap_or(Value::NONE))
}

/// `_mm.clock()`: the host's wall clock, seconds since the epoch.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_clock(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    vm.host.outside_reads = vm.host.outside_reads.wrapping_add(1);
    match &vm.host.wall_clock {
        Some(f) => {
            let t = f();
            Ok(Value::float(t))
        }
        None => Err(vm.err(
            T::RuntimeError,
            "this sandbox has no clock: the host has not provided one",
        )),
    }
}

/// `_mm.local_zone()`: the host's local time zone as TZif bytes, or None
/// (UTC).
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_local_zone(vm: &mut Vm, _a: CallArgs) -> Result<Value, Raised> {
    match vm.host.local_zone.take() {
        Some(z) => {
            let r = vm.new_bytes(&z);
            vm.host.local_zone = Some(z);
            r
        }
        None => Ok(Value::NONE),
    }
}

/// `_mm.tzif(key)`: zone `key`'s TZif bytes from the host's zone source,
/// `None` if it has no such zone, `False` if there is no source.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_tzif(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let key = vm.arg_o(&a, 0);
    if !Vm::is_str(key) {
        return Err(vm.err(T::TypeError, "zone key must be str"));
    }
    let key = String::from(vm.str_ref(key));
    let Some(source) = vm.host.zone_source.as_mut() else {
        return Ok(Value::FALSE);
    };
    // Enforce the host's relative, normalized keys at the host boundary
    // even when called directly (docs/user-guide.md).
    if key.contains('\0') || key.split('/').any(|p| matches!(p, "" | "." | "..")) {
        return Ok(Value::NONE);
    }
    match source(&key) {
        Some(data) => vm.new_bytes(&data),
        None => Ok(Value::NONE),
    }
}

/// `_mm.urandom(n)`: `n` bytes from the host's entropy source.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_urandom(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let n = vm.int_arg(vm.arg_o(&a, 0), "")?;
    let Ok(n) = usize::try_from(n) else {
        return Err(vm.err(T::ValueError, "negative argument not allowed"));
    };
    if !vm.heap.would_fit(n as u64 + 64) {
        return Err(vm.err(T::MemoryError, ""));
    }
    let mut buf = alloc::vec![0u8; n];
    vm.host.outside_reads = vm.host.outside_reads.wrapping_add(1);
    match &mut vm.host.entropy {
        Some(f) => f(&mut buf),
        None => {
            return Err(vm.err(
                T::RuntimeError,
                "this sandbox has no source of randomness: the host has not provided one",
            ));
        }
    }
    vm.burn(n as u64 / 64);
    vm.new_bytes(&buf)
}

/// `_mm.os_function(name)`: the host function the embedder registered to
/// handle OS operation `name` (`os.getenv`, `Path.read_text`, ...), or
/// `None` (docs/spec.md §10: OS operations are host calls). Only a host
/// function under a dotted name, the OS hooks' names: never another
/// builtin.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_os_function(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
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
        .dict_get_str(vm.code.builtins, k)
        .filter(|f| f.is_obj_kind(ty::HOSTFN as u8))
        .unwrap_or(Value::NONE))
}

/// `_mm.exc_name(e)`: the `name` a `NameError` or `AttributeError` keeps,
/// as CPython's `AttributeError.__reduce__` reads it, past any `name` its
/// class defines; `None` for other values.
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_exc_name(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = vm.arg_o(&a, 0);
    if !e.is_obj_kind(ty::EXC as u8) {
        return Ok(Value::NONE);
    }
    Ok(vm.exc_name_attr(e, "name").unwrap_or(Value::NONE))
}

/// `_mm.raise_next([e])`: exception `e`, else the one being handled,
/// marked so that the generator that yields it next raises it from the
/// `next()` (or `for` step, `send()`) that resumed it and stays suspended
/// at that `yield`, which no `try` of its own may cover (`YIELD`). The
/// prelude's builtin iterators pass exceptions on this way and stay
/// usable, as CPython's do. Only bundled code reaches it.
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
pub(crate) fn mm_raise_next(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    use crate::vm::exc_slot;
    let mut e = vm.arg_o(&a, 0);
    if e == Value::UNDEFINED {
        e = vm.exec.handled;
    }
    if let Some(r) = e.as_obj().filter(|_| e.is_obj_kind(ty::EXC as u8)) {
        let fl = vm.raw(r, exc_slot::FLAGS) | exc_slot::RAISE_NEXT;
        vm.set_raw(r, exc_slot::FLAGS, fl);
    }
    Ok(e)
}

/// `_mm.exc_same_meta(a, b)`: CPython's `is_same_exception_metadata` for
/// `except*`: the same cause and context, and the same traceback (entries
/// here, as tracebacks are per-exception lists). CPython also compares a
/// `notes` slot that `add_note` never sets, so notes do not count.
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_exc_same_meta(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    use crate::vm::exc_slot;
    let (x, y) = (vm.arg_o(&a, 0), vm.arg_o(&a, 1));
    if !x.is_obj_kind(ty::EXC as u8) || !y.is_obj_kind(ty::EXC as u8) {
        return Ok(Value::FALSE);
    }
    let tb = |vm: &Vm, e: Value| {
        let t = vm.vslot(e, exc_slot::TRACEBACK);
        if t.is_obj_kind(ty::LIST as u8) {
            vm.list_items(t)
        } else {
            Vec::new()
        }
    };
    let same = vm.vslot(x, exc_slot::CAUSE) == vm.vslot(y, exc_slot::CAUSE)
        && vm.vslot(x, exc_slot::CONTEXT) == vm.vslot(y, exc_slot::CONTEXT)
        && tb(vm, x) == tb(vm, y);
    Ok(Value::from_bool(same))
}

/// `_mm.exc_tb_here(e)`: `e`'s traceback becomes the innermost user
/// frame alone, at the instruction running there (CPython's
/// `_PyTraceBack_FromFrame` for the group `except*` wraps a naked
/// exception in).
#[allow(clippy::unnecessary_wraps, reason = "the one builtin signature")]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_exc_tb_here(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = vm.arg_o(&a, 0);
    let frames = crate::interp::walk_frames(
        &vm.exec.stack,
        &vm.exec.specials,
        &vm.code.codes,
        vm.exec.frame_base,
        vm.exec.depth,
    )
    .unwrap_or_default();
    vm.burn(frames.len() as u64);
    let found = frames.iter().find(|f| {
        vm.code
            .codes
            .get(f.code as usize)
            .is_some_and(|c| c.gslot != GSLOT_PRELUDE)
    });
    if let (Some(f), Some(r)) = (found.copied(), e.as_obj())
        && e.is_obj_kind(ty::EXC as u8)
    {
        vm.set_slot(r, crate::vm::exc_slot::TRACEBACK, Value::NONE);
        vm.add_tb(e, f.code, f.call_pc);
    }
    Ok(Value::NONE)
}

/// `_mm.make_class(name, bases, ns, kwargs, cell, meta, mro)`: the class
/// `_class_big` checked the bases of and merged the MRO of.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn mm_make_class(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let [name, bases, ns, kwargs, cell, meta, mro] =
        core::array::from_fn(|i| vm.arg_o(&a, i as u32));
    let c = vm.class_with_mro(name, &vm.tuple_items(bases), ns, vm.tuple_items(mro))?;
    vm.class_made(c, kwargs, cell, meta)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "tests")]
    use super::*;
    use crate::vm::VmConfig;

    /// Native `f` on `args`, laid out as a call passes them.
    fn try_call(
        vm: &mut Vm,
        f: fn(&mut Vm, CallArgs) -> Result<Value, Raised>,
        args: &[Value],
    ) -> Result<Value, (String, String)> {
        let base = vm.exec.stack.len();
        vm.exec.stack.extend_from_slice(args);
        let a = CallArgs {
            base: u32::try_from(base).expect("small"),
            n: u32::try_from(args.len()).expect("small"),
            kw: u32::MAX,
        };
        f(vm, a).map_err(|Raised| vm.exception_parts(vm.exec.exc))
    }

    fn call(
        vm: &mut Vm,
        f: fn(&mut Vm, CallArgs) -> Result<Value, Raised>,
        args: &[Value],
    ) -> Value {
        try_call(vm, f, args).expect("returns")
    }

    /// The asyncio natives the bundled modules call must not settle or
    /// read the slots of objects that are not loop futures (they were
    /// guest-reachable before the import gate).
    #[cfg(feature = "asyncio")]
    #[test]
    fn aio_natives_refuse_objects_of_other_kinds() {
        use crate::builtins::{aio_future, aio_set};
        let mut vm = Vm::new(VmConfig::default()).expect("vm");
        let (one, two) = (Value::int(1).expect("int"), Value::int(2).expect("int"));
        let lst = vm.new_list(&[one, two]).expect("list");
        let tup = vm.alloc_tuple(&[one, two]).expect("tuple");
        let five = Value::int(5).expect("int");
        let set = (
            String::from("TypeError"),
            String::from("an asyncio.Future is required"),
        );
        for x in [lst, tup] {
            assert_eq!(try_call(&mut vm, aio_set, &[x, five]), Err(set.clone()));
            let first = vm
                .first_of(&[x])
                .map_err(|Raised| vm.exception_parts(vm.exec.exc));
            assert_eq!(
                first,
                Err((
                    String::from("TypeError"),
                    String::from("a task or future is required")
                ))
            );
        }
        assert_eq!(vm.list_items(lst), [one, two]);
        assert_eq!(vm.tuple_items(tup), [one, two]);
        let fut = call(&mut vm, aio_future, &[]);
        assert_eq!(call(&mut vm, aio_set, &[fut, five]), Value::NONE);
        let again = try_call(&mut vm, aio_set, &[fut, five]).map_err(|e| e.0);
        assert_eq!(
            again,
            Err(String::from("asyncio.exceptions.InvalidStateError"))
        );
    }

    /// Keyword-only names stay keyword-only when they come from a one-shot
    /// iterator, which a second collection would find empty.
    #[test]
    fn signature_reads_each_name_list_once() {
        let mut vm = Vm::new(VmConfig::default()).expect("vm");
        let name = vm.new_str("f").expect("str");
        let (a, b) = (vm.new_str("a").expect("str"), vm.new_str("b").expect("str"));
        let params = vm.new_list(&[a]).expect("list");
        let params = vm.get_iter(params).expect("iter");
        let kwonly = vm.new_list(&[b]).expect("list");
        let kwonly = vm.get_iter(kwonly).expect("iter");
        let args = [
            name,
            name,
            params,
            kwonly,
            Value::NONE,
            Value::NONE,
            Value::NONE,
        ];
        call(&mut vm, mm_signature, &args);
        let code = &vm.code.codes[vm.code.synth[0] as usize].code;
        assert_eq!(code.params.argcount, 1);
        assert_eq!(&*code.varnames[1], "b");
    }

    /// Signature code is charged by its buffers' capacities, which must be
    /// what a restore's decode of it allocates.
    #[test]
    fn signature_code_keeps_the_capacities_its_decode_has() {
        for names in [
            &[][..],
            &[String::from("a")][..],
            &[String::from("a"), String::from("b"), String::from("c")][..],
        ] {
            let code = signature_code(names, names.len());
            let mut bytes = Vec::new();
            code.encode_into(&mut bytes);
            let decoded = Code::decode(&mut bytes.as_slice()).expect("decodes");
            assert_eq!(decoded, code);
            assert_eq!(decoded.buffer_bytes(), code.buffer_bytes(), "{names:?}");
        }
    }

    /// Only a host function under a dotted name: never another builtin.
    #[test]
    fn os_function_returns_no_other_builtin() {
        let mut vm = Vm::new(VmConfig::default()).expect("vm");
        for n in ["print", "len", "open"] {
            let n = vm.new_str(n).expect("str");
            assert_eq!(call(&mut vm, mm_os_function, &[n]), Value::NONE);
        }
    }
}
