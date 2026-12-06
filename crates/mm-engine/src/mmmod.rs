//! `_mm`: engine helpers for the bundled Python modules (docs/spec.md
//! §12). Cold `_mm.*` natives live in `mm-natives::mmmod`; this module
//! keeps the code synthesis helper (shared with snapshot restore) and the
//! tiny engine-side helpers.

use crate::types::{T, ty};
use crate::vm::{CallArgs, CodeObj, GSLOT_PRELUDE, Raised, Vm};
use alloc::{string::String, sync::Arc, vec::Vec};
use mm_compile::bytecode::{Code, ParamSpec, op};
use mm_core::Value;

/// Signature codes one session may synthesize (each is outside the arena).
#[doc(hidden)]
pub const MAX_SYNTH: usize = 4096;

/// Most parameters a synthesized signature takes (registers are bytes).
#[doc(hidden)]
pub const MAX_PARAMS: usize = 126;

/// The code of a signature function: parameters in registers `0..n`, the
/// implementation's cell in `n`, then `impl(*params)`.
#[doc(hidden)]
#[cfg_attr(mm_shipped, optimize(size))]
pub fn signature_code(names: &[String], argc: usize) -> Code {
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
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn add_code(&mut self, code: Code) -> Result<u32, Raised> {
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

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "tests")]
    use super::*;

    #[cfg(feature = "asyncio")]
    use crate::vm::VmConfig;

    /// Native `f` on `args`, laid out as a call passes them.
    #[cfg(feature = "asyncio")]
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

    #[cfg(feature = "asyncio")]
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
}
