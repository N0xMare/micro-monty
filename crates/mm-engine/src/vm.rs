//! The VM: session state, code loading, errors and object helpers.

use crate::host::{HostCall, RegisteredHostModule};
use crate::types::{NTYPES, T, ty};
use alloc::{boxed::Box, collections::VecDeque, string::String, sync::Arc, vec, vec::Vec};
use core::sync::atomic::AtomicBool;
use mm_compile::bytecode::{Code, Konst, Program};
use mm_core::{Heap, HeapConfig, Ref, StrBuf, Value};

/// Marker for "a Python exception is pending"; the exception is in the VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Raised;

/// The arguments of a builtin call, on the VM stack: `n` positional values
/// from `base` (the receiver first, for methods) and, for functions with
/// keyword-only parameters, their values from `kw` (`UNDEFINED` if absent).
#[derive(Clone, Copy, Debug)]
pub struct CallArgs {
    /// Stack index of the first positional argument.
    pub base: u32,
    /// Number of positional arguments.
    pub n: u32,
    /// Stack index of the keyword-only values.
    pub kw: u32,
}

/// A bundled Python module, compiled to bytecode at build time; imported
/// on first `import` (docs/spec.md §12).
#[derive(Clone, Copy, Debug)]
pub struct StdModule {
    /// The dotted module name.
    pub name: &'static str,
    /// With `packing`, the sections of `Program::encode_sections`, each
    /// packed against that section's codes in [`Packing::headers`]: the
    /// LEB128 lengths of all but the last, then the sections. Without, the
    /// program (`Program::encode`) packed alone (`mm_compile::pack::pack`).
    pub code: &'static [u8],
    /// What the bundled modules share.
    pub packing: Option<&'static Packing>,
    /// With the `host-bundle` feature: `code` is empty and the module's
    /// bytes are at this offset and length of the host's stdlib bundle
    /// (region 1 of [`ModuleCache::bundle`]). Default builds have no such
    /// path at all.
    #[cfg(feature = "host-bundle")]
    pub external: (u32, u32),
}

/// What the bundled modules' [`StdModule::code`] shares: one set of
/// Huffman codes per section (`mm_compile::pack::pack_shared`, or
/// `pack_shared_2ctx` for `section::INDEX`) and the strings several modules
/// use, packed against `headers[mm_compile::section::POOL]`.
#[derive(Clone, Copy, Debug)]
pub struct Packing {
    /// Each section's codes, in `mm_compile::section` order.
    pub headers: [&'static [u8]; mm_compile::section::COUNT],
    /// The shared strings packed against `headers[mm_compile::section::POOL]`:
    /// concatenated UTF-8 text, each string's 1-byte length, and the text's
    /// byte length as little-endian `u16` (empty when there are none).
    pub strings: &'static [u8],
}

/// How many headers have decoder tables ([`ModuleCache::decoders`]): the
/// bundled modules' [`Packing`] sections, then the prelude's parts.
#[must_use]
pub fn decoder_headers() -> usize {
    mm_compile::section::COUNT + crate::prelude::PARTS
}

/// The decoder tables a session or a restore built or took from its
/// engine, by header ([`decoder_headers`]), kept across the modules and prelude
/// chunks it unpacks. Each part is still charged its decoder workspace,
/// so charges do not depend on what was built before.
pub(crate) type Unpackers = Option<Box<[Option<Arc<mm_compile::pack::Tables>>]>>;

/// The decoder tables of header `k` (`header`): kept in `local`, else
/// the engine's (`cache`), else built now (with `strings` attached for
/// `section::POOL`) and offered to it.
#[inline(never)]
pub(crate) fn decoders(
    k: usize,
    header: &[u8],
    strings: &[u8],
    cache: Option<&dyn ModuleCache>,
    local: &mut Unpackers,
) -> Result<Arc<mm_compile::pack::Tables>, mm_compile::DecodeError> {
    let local =
        local.get_or_insert_with(|| alloc::vec![None; decoder_headers()].into_boxed_slice());
    let slot = local.get_mut(k).ok_or(mm_compile::DecodeError::Invalid)?;
    if let Some(t) = slot {
        return Ok(t.clone());
    }
    let t = if let Some(t) = cache.and_then(|c| c.decoders(k)) {
        t
    } else {
        let t = Arc::new(
            mm_compile::pack::Tables::new_with_strings(header, strings)
                .ok_or(mm_compile::DecodeError::Invalid)?,
        );
        if let Some(c) = cache {
            c.offer_decoders(k, &t);
        }
        t
    };
    *slot = Some(t.clone());
    Ok(t)
}

/// The sections of a bundled program that [`Packing::unpack`] unpacks, a
/// bit each: all of them, and those a restore reads (all but the
/// instructions, [`mm_compile::section::OP`] on).
const ALL_SECTIONS: u16 = (1 << mm_compile::section::COUNT) - 1;
const META_SECTIONS: u16 = (1 << mm_compile::section::OP) - 1;

impl Packing {
    /// The sections of the program packed in `code` that `want` names,
    /// unpacked; the others are left empty. Admits every section within
    /// `budget` as unpacked.
    fn unpack(
        &'static self,
        code: &[u8],
        cache: Option<&dyn ModuleCache>,
        unpackers: &mut Unpackers,
        budget: &mut u64,
        want: u16,
    ) -> Result<Vec<Vec<u8>>, mm_compile::DecodeError> {
        use mm_compile::{DecodeError, section::COUNT};
        let mut lens = [0usize; COUNT];
        let mut rest = code;
        for len in &mut lens[..COUNT - 1] {
            let mut shift = 0;
            loop {
                let (&b, tail) = rest.split_first().ok_or(DecodeError::Invalid)?;
                rest = tail;
                *len |= usize::from(b & 0x7f)
                    .checked_shl(shift)
                    .ok_or(DecodeError::Invalid)?;
                shift += 7;
                if b & 0x80 == 0 {
                    break;
                }
            }
        }
        let mut sections = alloc::vec![Vec::new(); COUNT];
        for (k, len) in lens.into_iter().enumerate() {
            // The last section is the rest.
            let len = if k == COUNT - 1 { rest.len() } else { len };
            let (part, tail) = rest.split_at_checked(len).ok_or(DecodeError::Invalid)?;
            rest = tail;
            if want & 1 << k == 0 {
                mm_compile::pack::admit_shared(self.headers[k], part, budget)?;
                continue;
            }
            sections[k] = decoders(k, self.headers[k], &[], cache, unpackers)?
                .unpack_bounded(part, budget)?;
        }
        Ok(sections)
    }

    /// The program packed in `code`, admitting each unpacked section and
    /// the decoded buffers within `budget`; without its instructions if
    /// `deferred`.
    fn decode(
        &'static self,
        code: &[u8],
        cache: Option<&dyn ModuleCache>,
        unpackers: &mut Unpackers,
        budget: &mut u64,
        deferred: bool,
    ) -> Result<Program, mm_compile::DecodeError> {
        let want = if deferred {
            META_SECTIONS
        } else {
            ALL_SECTIONS
        };
        let pool = decoders(
            mm_compile::section::POOL,
            self.headers[mm_compile::section::POOL],
            self.strings,
            cache,
            unpackers,
        )?;
        let shared = pool.shared_strings(budget)?;
        let sections = self.unpack(code, cache, unpackers, budget, want)?;
        let refs: [&[u8]; mm_compile::section::COUNT] =
            core::array::from_fn(|k| sections[k].as_slice());
        if deferred {
            Program::decode_sections_deferred(&refs, shared, budget)
        } else {
            Program::decode_sections(&refs, shared, budget)
        }
    }
}

impl StdModule {
    /// Module `i` of the stdlib, from `cache` or decoded within a workspace
    /// budget including unpacking, the string pool and the owned Program
    /// that stays alive while its codes are loaded. A cached module charges
    /// `budget` the workspace its decoding took, so a session's accounting
    /// and errors do not depend on what the cache holds. `deferred` leaves
    /// a packed module's instructions out ([`Vm::load_bytecode`] decodes
    /// them on first use), charged all the same, and takes a cached
    /// module either way; without it, a cached module without its
    /// instructions is decoded again, and offered in its place.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn decode(
        &self,
        i: usize,
        cache: Option<&dyn ModuleCache>,
        unpackers: &mut Unpackers,
        budget: &mut u64,
        deferred: bool,
    ) -> Result<Arc<DecodedModule>, mm_compile::DecodeError> {
        if let Some(m) = cache
            .and_then(|c| c.get(i))
            .filter(|m| deferred || !m.deferred())
        {
            *budget = budget
                .checked_sub(m.workspace)
                .ok_or(mm_compile::DecodeError::TooLarge)?;
            return Ok(m);
        }
        let start = *budget;
        let code = self.packed(cache)?;
        let deferred = deferred && self.packing.is_some();
        let program = if let Some(p) = self.packing {
            p.decode(&code, cache, unpackers, budget, deferred)?
        } else {
            let bytes = mm_compile::pack::unpack_bounded(&code, budget)?;
            Program::decode_bounded(&bytes, budget)?
        };
        let m = Arc::new(DecodedModule {
            program,
            workspace: start - *budget,
        });
        if let Some(c) = cache {
            c.offer(i, &m);
        }
        Ok(m)
    }

    /// The module's packed code; with `host-bundle`, read from `cache`'s
    /// bundle.
    #[cfg_attr(
        not(feature = "host-bundle"),
        expect(clippy::unnecessary_wraps, reason = "fallible with host-bundle")
    )]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn packed(
        &self,
        cache: Option<&dyn ModuleCache>,
    ) -> Result<alloc::borrow::Cow<'static, [u8]>, mm_compile::DecodeError> {
        #[cfg(feature = "host-bundle")]
        {
            let (at, len) = self.external;
            let mut b = alloc::vec![0; len as usize];
            if !cache.is_some_and(|c| c.bundle(1, at, &mut b)) {
                return Err(mm_compile::DecodeError::Invalid);
            }
            Ok(alloc::borrow::Cow::Owned(b))
        }
        #[cfg(not(feature = "host-bundle"))]
        {
            let _ = cache;
            Ok(alloc::borrow::Cow::Borrowed(self.code))
        }
    }
}

/// Decodes the instructions of the bundled program that `codes[ci]`
/// belongs to, if a restore left them out
/// ([`mm_compile::bytecode::Code::bytecode_deferred`]), and gives each of its codes
/// still without them the decoded code. Charges nothing: the restore
/// charged the full decode. A restored code is a stdlib module's (its
/// `gslot`, its module's codes from `module_base`) or a prelude unit's (its
/// source's unit, from `module_base`); `Invalid` if the bundle is corrupt.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn load_bytecode_in(
    codes: &mut [Arc<CodeObj>],
    ci: usize,
    sources: &[Source],
    stdlib: &[StdModule],
    cache: Option<&dyn ModuleCache>,
    unpackers: &mut Unpackers,
) -> Result<(), mm_compile::DecodeError> {
    use mm_compile::DecodeError::Invalid;
    let c = codes.get(ci).ok_or(Invalid)?;
    if !c.code.bytecode_deferred() {
        return Ok(());
    }
    let (base, gslot, source) = (c.module_base as usize, c.gslot, c.source);
    // The whole program, from the cache or decoded again (and offered to
    // it in place of the one without instructions).
    let program = if let Some(k) = gslot.checked_sub(GSLOT_STD) {
        let k = k as usize;
        let m = stdlib.get(k).ok_or(Invalid)?;
        m.decode(k, cache, unpackers, &mut { u64::MAX }, false)?
    } else {
        let unit = sources
            .get(source as usize)
            .and_then(|s| s.unit)
            .ok_or(Invalid)?;
        crate::prelude::unit_program(unit, cache, unpackers, u64::MAX, None)?
    };
    for (e, code) in codes.iter_mut().skip(base).zip(&program.program.codes) {
        // The program's codes still without instructions: a restore
        // checked that each sits at its index from `module_base`.
        if e.module_base as usize == base
            && e.gslot == gslot
            && e.source == source
            && e.code.bytecode_deferred()
        {
            debug_assert_eq!(e.code.buffer_bytes(), code.buffer_bytes());
            Arc::make_mut(e).code = code.clone();
        }
    }
    if codes[ci].code.bytecode_deferred() {
        return Err(Invalid);
    }
    Ok(())
}

/// A bundled module's decoded program, shared through a [`ModuleCache`].
#[derive(Debug)]
pub struct DecodedModule {
    pub(crate) program: Program,
    /// The decoder workspace it took, charged to each session that loads it.
    pub(crate) workspace: u64,
}

impl DecodedModule {
    /// Whether its codes' instructions are left out
    /// ([`mm_compile::bytecode::Code::bytecode_deferred`]): a restore decoded it.
    /// Such a module takes the bytes the full one would.
    #[must_use]
    pub fn deferred(&self) -> bool {
        self.program
            .codes
            .first()
            .is_some_and(|c| c.bytecode_deferred())
    }

    /// The bytes it keeps alive: code objects, their shared allocations and
    /// buffers.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        let per_code = (size_of::<Code>() + 3 * size_of::<usize>()) as u64;
        self.program
            .codes
            .iter()
            .map(|c| per_code + c.buffer_bytes())
            .sum()
    }
}

/// A chunk of the prelude's units, unpacked, shared through a
/// [`ModuleCache`].
#[derive(Debug)]
pub struct PreludeChunk {
    /// Its parts, unpacked: the nine program sections of its units, then
    /// their records.
    pub(crate) parts: Box<[Vec<u8>]>,
    /// The unpacking workspace it took, charged to each session that uses
    /// it.
    pub(crate) workspace: u64,
}

impl PreludeChunk {
    /// The bytes it keeps alive.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.parts.iter().map(|p| p.len() as u64).sum()
    }
}

/// Decoded bundled modules and unpacked prelude chunks that sessions
/// share: the embedder owns it and its memory (see
/// [`Vm::set_module_cache`]). Modules are indexed like
/// [`VmConfig::stdlib`], chunks below [`crate::PRELUDE_CHUNKS`].
pub trait ModuleCache: Send + Sync {
    /// Module `i`, if the cache holds it; perhaps without its
    /// instructions ([`DecodedModule::deferred`]).
    fn get(&self, i: usize) -> Option<Arc<DecodedModule>>;
    /// A module `i` a session decoded; the cache may keep it or not. A
    /// module with its instructions should replace one without.
    fn offer(&self, i: usize, module: &Arc<DecodedModule>);
    /// Prelude chunk `c`, if the cache holds it.
    fn prelude_chunk(&self, c: usize) -> Option<Arc<PreludeChunk>>;
    /// A prelude chunk `c` a session unpacked; the cache may keep it or
    /// not.
    fn offer_prelude_chunk(&self, c: usize, chunk: &Arc<PreludeChunk>);
    /// The decoded program of prelude unit `u` (below
    /// [`crate::PRELUDE_UNITS`]), if the cache holds it; perhaps without
    /// its instructions.
    fn prelude_unit(&self, u: usize) -> Option<Arc<DecodedModule>> {
        let _ = u;
        None
    }
    /// A prelude unit `u`'s program a restore decoded; the cache may keep
    /// it or not, as [`ModuleCache::offer`].
    fn offer_prelude_unit(&self, u: usize, program: &Arc<DecodedModule>) {
        let _ = (u, program);
    }
    /// The decoder tables of header `k` (below [`decoder_headers`]), if the cache
    /// holds them.
    fn decoders(&self, k: usize) -> Option<Arc<mm_compile::pack::Tables>> {
        let _ = k;
        None
    }
    /// Decoder tables of header `k` a session built; the cache may keep
    /// them or not.
    fn offer_decoders(&self, k: usize, tables: &Arc<mm_compile::pack::Tables>) {
        let _ = (k, tables);
    }
    /// Fills `out` from `offset` of the host's bundle `region` (0: the
    /// prelude's chunks after their header, 1: the bundled modules' code),
    /// for a build with the `host-bundle` feature. Whether it could.
    #[cfg(feature = "host-bundle")]
    fn bundle(&self, region: u32, offset: u32, out: &mut [u8]) -> bool {
        let _ = (region, offset, out);
        false
    }
}

/// Cold hooks supplied by `mm-natives` for reverse edges from `mm-engine`.
#[doc(hidden)]
#[allow(
    clippy::type_complexity,
    reason = "internal function pointer table wired once by mm-natives"
)]
pub struct ColdHooks {
    /// One bounded scan of a `float` literal.
    pub scan_float: fn(
        &mut crate::numtext::NumberChars<'_>,
        [u64; 5],
        &mut [u8],
    ) -> crate::numtext::FloatResult,
    /// `libm::pow` for `ops::powf`.
    pub powf: fn(f64, f64) -> f64,
    /// `math.hypot(*t)` chunked fold start.
    pub math_hypot_of: fn(&mut Vm, Value) -> Result<Value, Raised>,
    /// `math` chunked fold step (`op::MATH_FOLD`).
    pub math_fold_step: fn(&mut Vm, Value) -> Result<crate::nstep::Step, Raised>,
    /// `re::Match` subscript (`match[k]`).
    #[cfg(feature = "re")]
    pub match_item: fn(&mut Vm, Value, Value) -> Result<Value, Raised>,
    /// `re::Match` attribute (`match.attr`).
    #[cfg(feature = "re")]
    pub match_attr: fn(&mut Vm, Value, &str) -> Result<Option<Value>, Raised>,
    /// `re::Match` repr parts `(start, end, group0)`.
    #[cfg(feature = "re")]
    pub match_repr_parts: fn(&mut Vm, Value) -> Result<(i64, i64, Value), Raised>,
    /// `datetime` strptime chunked step (`op::STRPTIME`).
    #[cfg(feature = "datetime")]
    pub strptime_step: fn(&mut Vm, Value) -> Result<crate::nstep::Step, Raised>,
    /// `datetime` strptime snapshot validator.
    #[cfg(feature = "datetime")]
    pub strptime_state: fn(&Vm, [Value; 3], u64) -> bool,
    /// `unicodedata` normalization chunked step (`op::UNI_NORM`).
    #[cfg(feature = "unicodedata")]
    pub uni_norm_step: fn(&mut Vm, Value) -> Result<crate::nstep::Step, Raised>,
    /// `unicodedata` normalization snapshot validator.
    #[cfg(feature = "unicodedata")]
    pub norm_text_ok: fn(&Vm, [Value; 3], &[u64]) -> bool,
    /// `unicodedata::category_of(cp)` for `str.isalpha`/`isalnum`.
    #[cfg(feature = "unicodedata")]
    pub ucd_category: fn(u32) -> &'static str,
    /// Byte jobs not handled directly by the engine (`Vm::job_go`).
    pub bytes_job: fn(&mut Vm, &mut crate::bytes::Job, u64) -> Result<Option<Value>, Raised>,
    /// `str`/`bytes.decode` codec decoder.
    pub decode_bytes: fn(&mut Vm, Value, Value, Value) -> Result<Value, Raised>,
    /// `struct` job snapshot validator.
    #[cfg(feature = "struct")]
    pub struct_job_ok: fn(&Vm, &[u64], &[u64]) -> bool,
    /// Full exception report renderer (`Vm::render_exception`).
    pub render_exception: fn(&mut Vm, Value, bool) -> String,
    /// Redirect hint for a missing module (`Vm::import_hint`).
    pub import_hint: fn(&mut Vm, &str),
    /// Missing module attribute hint (`Vm::module_attr_hint`).
    pub module_attr_hint: fn(&mut Vm, Value, Value, bool),
}

impl ColdHooks {
    /// Fallback hooks when `mm-natives` is not linked (core-only `mm-engine` tests).
    pub const EMPTY: Self = Self {
        scan_float: |_, _, _| crate::numtext::FloatResult::Invalid,
        powf: |_, _| f64::NAN,
        math_hypot_of: |vm, _| Err(vm.err(T::SystemError, "unlinked cold native")),
        math_fold_step: |vm, _| Err(vm.bad_step()),
        #[cfg(feature = "re")]
        match_item: |vm, _, _| Err(vm.err(T::SystemError, "unlinked cold native")),
        #[cfg(feature = "re")]
        match_attr: |vm, _, _| Err(vm.err(T::SystemError, "unlinked cold native")),
        #[cfg(feature = "re")]
        match_repr_parts: |vm, _| Err(vm.err(T::SystemError, "unlinked cold native")),
        #[cfg(feature = "datetime")]
        strptime_step: |vm, _| Err(vm.bad_step()),
        #[cfg(feature = "datetime")]
        strptime_state: |_, _, _| false,
        #[cfg(feature = "unicodedata")]
        uni_norm_step: |vm, _| Err(vm.bad_step()),
        #[cfg(feature = "unicodedata")]
        norm_text_ok: |_, _, _| false,
        #[cfg(feature = "unicodedata")]
        ucd_category: |_| "Cn",
        bytes_job: |vm, _, _| Err(vm.bad_step()),
        decode_bytes: |vm, _, _, _| Err(vm.err(T::SystemError, "unlinked cold native")),
        #[cfg(feature = "struct")]
        struct_job_ok: |_, _, _| false,
        render_exception: |vm, exc, _| {
            let (t, msg) = vm.exception_parts(exc);
            if msg.is_empty() {
                alloc::format!("{t}\n")
            } else {
                alloc::format!("{t}: {msg}\n")
            }
        },
        import_hint: |_, _| {},
        module_attr_hint: |_, _, _, _| {},
    };
}

/// Complete native dispatch table and cold hooks passed to [`Vm::new`] / [`Vm::read_snapshot`].
#[doc(hidden)]
pub struct NativeBundle {
    /// Complete `[NativeFn; NATIVE_COUNT]` dispatch table (hot + cold).
    pub funcs: &'static [crate::builtins::NativeFn; crate::builtins::NATIVE_COUNT],
    /// Cold reverse-edge hooks.
    pub hooks: &'static ColdHooks,
}

impl core::fmt::Debug for NativeBundle {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("NativeBundle")
            .field("funcs", &self.funcs.len())
            .finish_non_exhaustive()
    }
}

impl NativeBundle {
    /// Core-only bundle (hot builtins only; cold stdlib slots return `SystemError`).
    #[cfg(not(test))]
    pub const EMPTY: Self = Self {
        funcs: &crate::builtins::HOT_FUNCS,
        hooks: &ColdHooks::EMPTY,
    };
}

/// VM settings.
#[derive(Clone, Copy, Debug)]
pub struct VmConfig {
    /// Heap settings (memory limit, GC trigger).
    pub heap: HeapConfig,
    /// Python frame depth limit (`RecursionError`).
    pub recursion_limit: u32,
    /// Instruction budget charged at safepoints; `None` is unlimited.
    pub fuel: Option<u64>,
    /// The importable bundled Python modules.
    pub stdlib: &'static [StdModule],
    /// Native dispatch table and cold stdlib hooks (`&mm_natives::BUNDLE`).
    #[doc(hidden)]
    pub natives: &'static NativeBundle,
}

impl Default for VmConfig {
    fn default() -> Self {
        VmConfig {
            heap: HeapConfig::default(),
            recursion_limit: 1000,
            fuel: None,
            stdlib: &[],
            natives: &NativeBundle::EMPTY,
        }
    }
}

/// Why execution stopped before completing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParkReason {
    /// The fuel budget ran out; `resume` continues with more.
    Fuel,
    /// The park flag ([`Vm::park_flag`]) was set.
    Requested,
    /// The deadline passed (checked against the host clock).
    Deadline,
}

/// How a run stopped.
#[derive(Clone, Debug, PartialEq)]
pub enum Exit {
    /// The module body returned this value.
    Complete(Value),
    /// An uncaught exception (see [`Vm::exception`]).
    Error,
    /// Stopped at a safepoint; [`Vm::resume`] continues.
    Parked(ParkReason),
    /// A host function was called; answer with [`Vm::resume_value`],
    /// [`Vm::resume_error`] or [`Vm::resume_future`].
    HostCall(HostCall),
    /// Every task waits on these pending host futures; answer with
    /// [`Vm::resume_batch`].
    Waiting(Vec<u64>),
}

/// What a cell is stopped at, as the VM holds it ([`Vm::stopped`]): a
/// restore checks it against the stop its image's header names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Stopped {
    /// No cell is active.
    Idle,
    /// At the host call with this id ([`Exit::HostCall`]).
    HostCall(u64),
    /// Every task waits on host futures ([`Exit::Waiting`]).
    Waiting,
    /// At a safepoint ([`Exit::Parked`]).
    Parked,
    /// A pending host call without saved registers: no exit leaves this.
    Inconsistent,
}

/// An output stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Stream {
    /// `print` and `sys.stdout`.
    Stdout,
    /// `sys.stderr`.
    Stderr,
}

/// A source file, for tracebacks.
#[derive(Clone)]
#[doc(hidden)]
pub struct Source {
    /// File name shown in tracebacks.
    pub name: String,
    /// Full source text.
    pub text: String,
    /// The prelude unit its codes were built from: its chunk and record
    /// offset ([`Vm::prelude_unit`]); snapshots refer to the code by that.
    pub unit: Option<[u16; 2]>,
    /// Between-cell compaction workspace, admitted with the source record.
    pub reclaim_index: u32,
}

/// A loaded code object: the compiler's code plus its materialised
/// constants and names. Immutable during execution, but for a restored
/// bundled code's instructions, decoded on first use
/// ([`Vm::load_bytecode`]); lives outside the arena in the code table,
/// which uniquely owns it during between-cell compaction.
#[derive(Clone)]
#[doc(hidden)]
pub struct CodeObj {
    /// Compiled bytecode and metadata.
    pub code: Arc<Code>,
    /// Materialised constant table.
    pub consts: Vec<Value>,
    /// Materialised name table.
    pub names: Vec<Value>,
    /// The code's name and qualified name, interned when it is loaded:
    /// every function made from it takes them (`Vm::new_function`). A
    /// module body's, and the trampoline's, are `Value::NONE`.
    pub name: Value,
    /// Interned qualified name.
    pub qualname: Value,
    /// First inline-cache slot in `CodeState::ics`.
    pub ic_base: u32,
    /// First code index of the enclosing module.
    pub module_base: u32,
    /// Source index in `CodeState::sources`, or `u32::MAX`.
    pub source: u32,
    /// Engine code (the prelude, bundled modules, synthesized functions):
    /// its frames are hidden from tracebacks.
    pub prelude: bool,
    /// Whose globals the code runs in: [`GSLOT_USER`], [`GSLOT_PRELUDE`],
    /// or `GSLOT_STD + i` for bundled module `i`.
    pub gslot: u32,
    /// Between-cell compaction workspace, admitted with the code object.
    /// Not execution state and not serialized.
    pub reclaim_live: bool,
    /// Compaction target code index.
    pub reclaim_index: u32,
}

/// The user's globals (see [`CodeObj::gslot`]).
pub(crate) const GSLOT_USER: u32 = 0;
/// The prelude's globals.
/// Globals slot of prelude code.
#[doc(hidden)]
pub const GSLOT_PRELUDE: u32 = 1;
/// The first bundled module's globals.
pub(crate) const GSLOT_STD: u32 = 2;

/// Header flag of a dict that is some code's globals: changes to its keys
/// invalidate the global inline caches.
pub(crate) const GLOBALS_FLAG: u8 = 32;

impl CodeObj {
    /// The trampoline: code `ci`, one `RETURN`.
    pub(crate) fn trampoline(ci: u32, ic_base: u32) -> CodeObj {
        CodeObj {
            code: Arc::new(Code {
                name: "<continuation>".into(),
                qualname: "<continuation>".into(),
                bytecode: alloc::vec![u32::from(mm_compile::bytecode::op::RETURN)],
                ..Code::default()
            }),
            consts: Vec::new(),
            names: Vec::new(),
            // Never made into a function.
            name: Value::NONE,
            qualname: Value::NONE,
            ic_base,
            module_base: ci,
            source: u32::MAX,
            prelude: true,
            gslot: GSLOT_PRELUDE,
            reclaim_live: false,
            reclaim_index: 0,
        }
    }
}

/// The strings of one program being loaded, interned once each: decoding
/// shares one `Arc` per distinct string, so a repeat is found by its
/// address, without hashing its bytes or probing the intern table.
struct Interned {
    slots: Vec<(usize, Value)>,
    mask: usize,
}

impl Interned {
    /// Room for `n` strings at most.
    fn new(n: usize) -> Interned {
        let cap = n.saturating_mul(2).next_power_of_two().max(8);
        Interned {
            slots: alloc::vec![(0, Value::UNDEFINED); cap],
            mask: cap - 1,
        }
    }
}

/// Slots below a called frame's registers: `[caller func, link]`.
///
/// The link is a `SmallInt`: `ret_pc:23 | caller code:16 | offset:9`,
/// where offset is the callee base minus the caller base. The caller called
/// from `ret_pc - CALL_LEN` and runs no coroutine. Any other frame (a
/// continuation, a coroutine or generator caller, another call length, a
/// field that does not fit) is special: offset 0, its full [`Frame`] on
/// [`Vm::specials`].
/// Slots below a called frame's registers: `[caller func, link]`.
#[doc(hidden)]
pub const HDR: usize = 2;

/// Walk budget exported for `mm-natives` (`crate::dict::WALK`).
#[doc(hidden)]
pub const DICT_WALK: u32 = crate::dict::WALK;

/// The most fuel a retry after `MemoryError` charges for its collection
/// (`Vm::guest_collection`): 64 MiB of a limit's worth at a unit per 64
/// bytes. A step that also topped up a result's charge
/// (`Vm::collect_for_result`) pays both, at most twice this (docs/spec.md
/// §5).
pub(crate) const RETRY_CHARGE: u64 = 1 << 20;

/// The length of the call instructions plain frames return to.
pub(crate) const CALL_LEN: usize = mm_compile::bytecode::layout("rbu").words as usize;

const OFF_BITS: u32 = 9;
const CODE_BITS: u32 = 16;
const PC_BITS: u32 = 23;
const LINK_MASK: u64 = (1 << 48) - 1;

/// The link of a plain frame, or `None` if the fields do not fit. `off`
/// is at least [`HDR`].
#[inline]
pub(crate) fn link(ret_pc: usize, ci: u32, off: usize) -> Option<Value> {
    if (ret_pc >> PC_BITS | (ci >> CODE_BITS) as usize | off >> OFF_BITS) != 0 {
        return None;
    }
    let bits = (ret_pc as u64) << (CODE_BITS + OFF_BITS) | u64::from(ci) << OFF_BITS | off as u64;
    Value::int(((bits << 16).cast_signed()) >> 16)
}

/// The link of a special frame.
pub(crate) const SPECIAL_LINK: Value = match Value::int(0) {
    Some(v) => v,
    None => Value::NONE,
};

/// Frame continuation words with bit 31 set carry an inline iterator
/// continuation: bit 30 selects `SEND` and the remaining bits are the exit.
pub(crate) const ITER_LINK: u32 = 1 << 31;
pub(crate) const SEND_LINK: u32 = 1 << 30;

/// A link's `(ret_pc, caller code, offset)`; offset 0 for a special frame.
/// Meaningless unless `v` is a `SmallInt`.
#[inline]
pub(crate) fn unlink(v: Value) -> (usize, u32, usize) {
    let bits = v.to_bits() & LINK_MASK;
    (
        (bits >> (CODE_BITS + OFF_BITS)) as usize,
        ((bits >> OFF_BITS) & ((1 << CODE_BITS) - 1)) as u32,
        (bits & ((1 << OFF_BITS) - 1)) as usize,
    )
}

/// A caller frame's saved registers: decoded from its callee's header, or
/// held whole on [`Vm::specials`] for special frames.
#[derive(Clone, Copy)]
pub(crate) struct Frame {
    pub code: u32,
    pub func: Value,
    pub base: u32,
    pub call_pc: u32,
    pub ret_pc: u32,
    /// The coroutine or generator object this frame runs, or `None`.
    pub coro: Value,
    /// What to do with the callee's result when it returns into this
    /// frame: 0, [`ITER_LINK`], or 1 + its index in [`Vm::conts`].
    pub cont: u32,
}

/// Inline-cache entries, in per-code side tables outside the arena.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Ic {
    Empty,
    /// A global: entry `idx` of the globals entries buffer at `version`.
    Global {
        version: u64,
        entries: Ref,
        idx: u32,
    },
    /// A builtin, valid while the globals keys are at `version`.
    Builtin {
        version: u64,
        value: Value,
    },
    /// A builtin method of type `tid`.
    Method {
        tid: u8,
        value: Value,
    },
    /// A Python function with simple parameters.
    Call {
        func: Value,
        code: u32,
    },
    /// An instance attribute: classes at `version`, instances of `shape`,
    /// value slot `idx` of the instance.
    Attr {
        version: u64,
        shape: u32,
        idx: u32,
    },
    /// An instance attribute store: from `shape` to `to` (equal when the
    /// attribute exists), value slot `idx`.
    SetAttr {
        version: u64,
        shape: u32,
        to: u32,
        idx: u32,
    },
    /// `cls(...)` with a plain Python `__init__` (code `code`): the class
    /// whose version is `version`. Class versions come from one VM-wide
    /// counter, so the version alone identifies the class, which keeps the
    /// entry (and every `Ic`) at 24 bytes; a 32-byte `Ic` cost fib 3.7%
    /// and loop 1.8% Ir [M].
    New {
        version: u64,
        init: Value,
        code: u32,
    },
    /// A method found on the class (the instance's `shape` lacks the name).
    UMethod {
        version: u64,
        shape: u32,
        func: Value,
    },
}

impl Ic {
    /// Caches are weak. Check the buffer itself even for version-guarded
    /// globals: the dict may have grown or died. `marked` includes sealed
    /// objects during a minor collection.
    pub(crate) fn sweep(ics: &mut [Self], t: &mm_core::Tracer<'_>) {
        for ic in ics {
            let v = match *ic {
                Self::Empty | Self::Attr { .. } | Self::SetAttr { .. } => continue,
                Self::Global { entries, .. } => Value::from_ref(entries, ty::BUF as u8),
                Self::Builtin { value, .. } | Self::Method { value, .. } => value,
                Self::Call { func, .. } | Self::UMethod { func, .. } => func,
                Self::New { init, .. } => init,
            };
            if !t.marked(v) {
                *ic = Self::Empty;
            }
        }
    }
}

// Every call site's cache is one `Ic`; the dispatch loop indexes them on
// every global, attribute and call (see `Ic::New`).
const _: () = assert!(size_of::<Ic>() == 24);

// A task's place in the blocked list costs the task table nothing (see
// `Task::saved`).
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<Option<Task>>() == 144);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<Option<Task>>() == 112);

/// The registers of the running frame.
#[derive(Clone)]
pub(crate) struct State {
    pub pc: usize,
    pub base: usize,
    pub ci: u32,
    pub acc: Value,
    pub func: Value,
    /// The coroutine or generator the running frame belongs to, or `None`.
    pub coro: Value,
}

/// An entry of [`Vm::blocked`] whose task woke.
pub(crate) const HOLE: usize = usize::MAX;

/// [`Task::at`] of a task that is not blocked.
pub(crate) const NOT_BLOCKED: u32 = u32::MAX;

/// A task: one stack of frames the scheduler switches between. The running
/// task's stack and frames live in [`Vm::stack`], [`Vm::depth`] and
/// [`Vm::specials`]; a suspended one keeps them here, with its registers in
/// `st`.
/// [`Vm::loop_flags`] bits.
pub(crate) const LOOP_TOP_AWAIT: u8 = 1;
pub(crate) const LOOP_IN_RUN: u8 = 2;
/// The scheduler waits for a collection before it tries again to start a
/// queue entry that had no room (`Vm::start_failed`).
pub(crate) const LOOP_START_WAIT: u8 = 4;
/// Parked at the safepoint of a cancelled handle the scheduler skipped,
/// between queue entries (`Vm::next_task`); the scheduler goes on.
pub(crate) const LOOP_SKIP_PARK: u8 = 8;

pub(crate) struct Task {
    /// The `TASK` object it settles, or `None` for the cell's main task.
    pub handle: Value,
    pub stack: Vec<Value>,
    pub depth: u32,
    pub specials: Vec<Frame>,
    /// Saved registers, if `saved`.
    pub st: State,
    /// It has saved registers: not before it first runs, nor while it
    /// runs. A flag beside `st`, not an `Option` around it, whose tag
    /// would take the word `at` is in: the task table's charge is what it
    /// was without `at`.
    pub saved: bool,
    /// Its place in [`Vm::blocked`] while it is blocked, else
    /// [`NOT_BLOCKED`]. Never in an image: the restore sets it from the
    /// list.
    pub at: u32,
    /// The exception being handled (`raise` with no argument), per task.
    pub handled: Value,
    /// The awaitable a blocked task waits on (`None` when runnable).
    pub awaiting: Value,
    /// Its `contextvars` context (a dict, or `None` when empty) while it
    /// is not running.
    pub context: Value,
    /// Its frames were cleared of their dead registers (`clear_dead`) and
    /// it has not run since, so they hold nothing more to clear: a blocked
    /// task's stack changes only while it runs. Never in an image; a
    /// restored or new task has not been cleared.
    pub cleared: bool,
    /// The same for the saved copies of the generators and coroutines
    /// whose frames are on its stack (`Vm::clear_running`): no copy of a
    /// running frame is written while its task is blocked.
    pub copies_cleared: bool,
}

impl Task {
    /// A task that has not run: `handle`'s, in `context`.
    pub(crate) fn new(handle: Value, context: Value) -> Self {
        Task {
            handle,
            stack: Vec::new(),
            depth: 0,
            specials: Vec::new(),
            st: State {
                pc: 0,
                base: 0,
                ci: 0,
                acc: Value::NONE,
                func: Value::NONE,
                coro: Value::NONE,
            },
            saved: false,
            at: NOT_BLOCKED,
            handled: Value::NONE,
            awaiting: Value::NONE,
            context,
            cleared: false,
            copies_cleared: false,
        }
    }

    /// Its saved registers: `None` before it first runs and while it runs.
    pub(crate) fn regs(&self) -> Option<&State> {
        self.saved.then_some(&self.st)
    }

    /// Bytes of stack and frame capacity this task holds while suspended.
    pub(crate) fn buffer_bytes(&self) -> u64 {
        (self.stack.capacity() * size_of::<Value>() + self.specials.capacity() * size_of::<Frame>())
            as u64
    }
}

/// A run-queue entry.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Ready {
    /// Step the task in this slot.
    Task(usize),
    /// This child of this gather settled: check the gather (its done
    /// callback for that child).
    Gather(Value, Value),
}

/// What a builtin asked the dispatch loop to do by returning `UNDEFINED`.
pub(crate) enum Request {
    /// Stop for a host call.
    Host(HostCall),
    /// `asyncio.run(coro)`: run the coroutine in place.
    #[cfg(feature = "asyncio")]
    Run(Value),
    /// Call `func(*args, **kw)` (a generator: `send(args[0])`) and finish
    /// with `cont`, then with `outer`.
    Call {
        func: Value,
        args: crate::cont::Args,
        /// Keyword arguments: a dict, or `None`.
        kw: Value,
        cont: crate::cont::Cont,
        outer: crate::cont::Cont,
    },
    /// Throw `exc` into generator `gn` and finish with `cont`.
    Throw {
        gn: Value,
        exc: Value,
        cont: crate::cont::Cont,
    },
}

/// Why guest code asks for a collection out of the heap's own trigger
/// ([`Vm::guest_collection`]).
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum GuestGc {
    /// A raise or a byte job that found no room: a full collection at the
    /// next safepoint if the refusal is one a collection may make room for
    /// (`Vm::room_may_help`), charged unless one is asked for already.
    Refused(bool),
    /// A retry after `MemoryError`: a fresh collection it waits for,
    /// always charged (it restarts any collection in progress).
    Retry,
    /// A result of 64 KiB or more near the wall, which paid this much for
    /// itself: its charge is topped up to a collection's.
    Result(u64),
    /// `gc.collect()`.
    Collect,
}

/// Work left after a cell's main task stopped, done by prelude code in the
/// same dispatch loop: `str()` of an uncaught user exception, `repr()` and
/// `str()` of a final value that is a user object.
#[derive(Clone, Copy)]
pub(crate) enum Post {
    /// Rendering the uncaught exception.
    Render(Value),
    /// Rendering the completion value.
    Complete(Value),
}

/// A session: heap, frames, globals, code table and limits.
/// Execution stack, frames, exceptions, continuations, and slow-path handoff state.
#[doc(hidden)]
pub struct ExecState {
    pub(crate) stack: Vec<Value>,
    /// Frames below the running one (each called frame has a header).
    pub(crate) depth: u32,
    /// The records of special frames (see [`HDR`]), innermost last.
    pub(crate) specials: Vec<Frame>,
    /// The base of the frame that called the running builtin.
    pub(crate) frame_base: usize,
    pub(crate) saved: Option<State>,
    pub(crate) handled: Value,
    /// Pending Python exception value.
    #[doc(hidden)]
    pub exc: Value,
    pub(crate) memory_error: Value,
    pub(crate) request: Option<Request>,
    /// A helper failed because the operation needs Python code (a dunder,
    /// a generator): the caller hands off to the slow path.
    #[doc(hidden)]
    pub slow: bool,
    /// Set by the dispatch loop's `CALL` just before it calls a builtin,
    /// taken by [`Vm::call_native`]: only such a call may park before it
    /// starts (re-running the instruction), not a builtin a native calls.
    pub(crate) direct_call: bool,
    /// The continuations of live frames (see [`Frame::cont`]) and the free
    /// slots among them.
    pub(crate) conts: Vec<Option<crate::cont::Cont>>,
    pub(crate) cont_free: Vec<u32>,
    /// The one-instruction (`RETURN`) code that composes continuations.
    pub(crate) tramp: u32,
    /// Iterators the running builtin consumed (`collect`) and their items:
    /// its prelude twin gets the items instead of the spent iterator.
    pub(crate) consumed: Vec<(Value, crate::scratch::NativeValues)>,
    /// The [`Vm::op_stamp`] `consumed` belongs to: entries from an earlier
    /// instruction are dropped, not read. Not in the image.
    pub(crate) consumed_at: u64,
    /// The iterable `collect` stopped gathering after a chunk or at an
    /// item that needs Python code, its iterator and the items it took:
    /// the prelude goes on from there (`Vm::slow_call`, `_collect_rest`).
    pub(crate) partial: Option<(Value, Value, crate::scratch::NativeValues)>,
}

/// Compiled code objects, inline caches, globals, types, shapes, and dunders.
pub(crate) struct CodeState {
    /// The code table. Shared so that the dispatch loop can borrow it for a
    /// whole run: entries are only appended while code runs (a running
    /// loop's clone stays valid for every index it knows) and compacted
    /// between cells.
    pub(crate) codes: Arc<Vec<Arc<CodeObj>>>,
    pub(crate) ics: Vec<Ic>,
    pub(crate) gver: u64,
    /// Bumped when a globals dict gains a key; builtin global caches check
    /// `gver + bver`.
    pub(crate) bver: u64,
    pub(crate) types: Vec<Value>,
    pub(crate) globals: Value,
    pub(crate) builtins: Value,
    /// The prelude's globals.
    pub(crate) prelude_globals: Value,
    pub(crate) sources: Vec<Source>,
    /// Instance shapes (hidden classes), by id.
    pub(crate) shapes: Vec<crate::class::Shape>,
    /// The next class version tag.
    pub(crate) next_version: u64,
    /// The interned [`crate::class::Dn`] names, filled on first use; a GC
    /// root, in the image.
    pub(crate) dunders: Vec<Value>,
    /// The constructor native of each builtin type, filled lazily
    /// (`CTOR_UNKNOWN`: not looked up yet, `CTOR_NONE`: none).
    pub(crate) ctors: Vec<u32>,
    /// Signature-code indices sorted by positional count and parameter names.
    /// Keys live in the code itself (see `_mm.signature`).
    pub(crate) synth: Vec<u32>,
    pub(crate) code_charge: u64,
    /// `code_charge` after the last reclamation between cells, the last
    /// reset or [`Vm::setup_done`], whichever came last (0 in a new
    /// session; a restored one has its image's debt below its own charge);
    /// see [`Vm::prepare_cell`].
    pub(crate) code_kept: u64,
    /// `code_bytes`' walk of `codes`, kept as codes are appended: the
    /// number of codes counted, their summed bytes and the largest verify
    /// workspace. Reset wherever codes are removed.
    pub(crate) code_sums: (usize, u64, u64),
}

/// Recursion limits, fuel accounting, safepoint tick cadence, and native work counters.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent mode flags, not a state machine"
)]
#[doc(hidden)]
pub struct FuelState {
    pub(crate) recursion_limit: u32,
    /// The configured recursion limit: `sys.setrecursionlimit` may lower
    /// the limit but not raise it past this.
    pub(crate) recursion_ceiling: u32,
    /// Remaining fuel budget, or `None` when unlimited.
    #[doc(hidden)]
    pub fuel: Option<u64>,
    /// Safepoints left before the next fuel, deadline and GC check.
    pub(crate) ticks: i32,
    /// What `ticks` was reset to: the safepoints the next check charges are
    /// `tick_period - ticks`, so fuel parks at the exact safepoint.
    pub(crate) tick_period: i32,
    /// Ticks set aside by [`Vm::request_gc`], which zeroes `ticks` so the
    /// next safepoint check runs the collection: the hot check reads one
    /// counter. Zero unless `gc_pending`.
    pub(crate) tick_spare: i32,
    /// The safepoint ticks the session has run, mod `TICKS`, as of the last
    /// check. A period ends where this wraps (`Vm::reset_ticks`), so the
    /// regular checks fall at the same safepoints however a host slices the
    /// run: a fuel, deadline or requested park adds a check, never moves one.
    pub(crate) sp_phase: i32,
    /// Bumped whenever ticks reset (every safepoint check): with
    /// `ticks_used`, it tells instructions apart ([`Vm::op_stamp`]). Not
    /// in the image.
    pub(crate) tick_epoch: u32,
    /// Native fuel charges beyond the fuel left since the last
    /// [`Vm::set_fuel`] (`burn` saturates the budget at zero).
    pub(crate) fuel_overdraft: u64,
    /// The fuel an int operator wanted when it parked before starting
    /// (`Vm::fuel_short`); 0 otherwise. Cleared when a run continues.
    pub(crate) fuel_wanted: u64,
    /// Set by `resume` after a park before an operation (`fuel_wanted`):
    /// the next operator that would park for fuel runs.
    pub(crate) afford: bool,
    /// A native charged more than 64 units at once since the last
    /// regular check (`Vm::burn`; cleared by `Vm::regular_check`).
    pub(crate) long_work: bool,
    /// Fuel units `burn` has charged since the last regular check (cleared
    /// by `Vm::regular_check`). Past 64 the next `CHECK` or back edge
    /// checks, as after one long charge: else a straight-line body of small
    /// native charges reached a check only once per 256 back edges, however
    /// long it was. Like `long_work`, it is in the image and outlives the
    /// checks a park adds, so the checks it forces fall where they would in
    /// one unparked run.
    pub(crate) burned: u64,
    /// An operator stopped before starting, for the safepoint long native
    /// work since the last one has made due (`Vm::stop_before`).
    pub(crate) check_before: bool,
    /// `BUILD_STRING`'s parts pass a step's work (`Vm::reserve_build`):
    /// `execute` joins them a step at a time.
    pub(crate) long_build: bool,
    /// Text comparisons inside a comparison walk past its visit budget
    /// (`spend_text`), charged with the walk's visits by `walked_of`.
    pub(crate) text_over: core::cell::Cell<u64>,
    /// Every fuel unit `burn` has charged, fuel limit or not, and the limbs
    /// each heap-int operation reads, which take time but no fuel
    /// (`Vm::binop_in`, and a comparison's in `Vm::start_ord`, which a
    /// comparison walk runs with `&self`, hence the cell), wrapping: a
    /// chunked native's step stops after [`crate::nstep::STEP_WORK`] of it.
    #[doc(hidden)]
    pub work: core::cell::Cell<u64>,
}

/// Garbage collection scheduling, OOM retry guards, and weak generator tracking.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent mode flags, not a state machine"
)]
pub(crate) struct GcState {
    /// A collection is due at the next safepoint (set by
    /// [`Vm::request_gc`]).
    pub(crate) gc_pending: bool,
    /// The collection count that ends the collection `gc.collect` or a
    /// retry after `MemoryError` waits for ([`Vm::oom_retry`]); 0: none. In
    /// the image.
    pub(crate) gc_wait: u64,
    /// Return empty bump backing once an explicit collection or retry's
    /// collection ends. This intent must survive a park or restore.
    pub(crate) gc_release: bool,
    /// A safepoint parked ahead of a collection step, which runs when the
    /// session resumes (`Vm::safepoint`). In the image.
    pub(crate) gc_owed: bool,
    /// No collection starts by itself (`SessionSettings::gc_off`,
    /// measuring). Not in the image.
    pub(crate) gc_off: bool,
    /// Under a fuel limit, a safepoint that ran a collection step parks
    /// with `ParkReason::Fuel` and fuel left (`Session::set_gc_yield`).
    /// Not in the image.
    pub(crate) gc_yield: bool,
    /// Collect at every safepoint (see [`Vm::set_gc_stress`]).
    pub(crate) gc_stress: bool,
    /// An incremental collection step at every safepoint, in tiny slices
    /// (see [`Vm::set_gc_inc_stress`]).
    pub(crate) gc_inc_stress: bool,
    /// The faulting `CALL` runs again once that collection ends; also set
    /// by a park inside that wait, which `Vm::resume` goes on with. In the
    /// image.
    pub(crate) oom_wait: bool,
    /// The instruction that may not run again after `MemoryError`
    /// ([`Vm::op_stamp`] when it was marked; `u64::MAX`: none): the rerun
    /// itself, so a native that allocates before failing does not retry
    /// for ever, or one that drew items from a one-shot iterator. A mark
    /// lasts until the next safepoint, which a host's fuel slice cannot
    /// move.
    pub(crate) oom_rerun: u64,
    /// The instruction `oom_rerun` marks, as [`Vm::op_at`]; `u64::MAX`:
    /// whichever runs (a native's mark). A retried instruction whose rerun
    /// succeeded is followed by others in the same tick (`f(**d)`: the
    /// spread, then `CALL_EX`), which retry as their own.
    pub(crate) oom_rerun_at: u64,
    /// The instruction tick ([`Vm::op_stamp`]) in which a builtin's
    /// hand-off to its twin was refused room before the twin ran, with
    /// nothing taken from its arguments (`Vm::hand_off`); `u64::MAX`:
    /// none. A `CALL` of a builtin type that failed in that tick ran no
    /// user code, so it runs again after a collection. Not in the image:
    /// the fault exit of the same instruction reads it.
    pub(crate) hand_off_refused: u64,
    /// The collection count a chunked step's deferred allocation waits for
    /// ([`Vm::oom_defer`]); 0: none. In the image. Whether the step has
    /// waited is in its own state (`set::WAITED`).
    pub(crate) oom_defer_at: u64,
    /// Every generator and async generator not yet found unreachable
    /// (weak: a collection's weak pass drops the unmarked ones), charged
    /// to the memory budget by its capacity (`Vm::execution_bytes`), which
    /// is `crate::generator::gens_room` of its length at every point the
    /// charge is read. Before a collection takes roots from an idle heap, the suspended ones not cleared since
    /// they last yielded have their dead saved registers cleared
    /// (`Vm::clear_suspended`). Not in an image: a restore rebuilds it in
    /// address order, and a snapshot's collection sorts it so, so the
    /// session that went on and the restored one walk it alike.
    pub(crate) gens: Vec<Value>,
    /// Where the clearing pass before an incremental mark goes on, a
    /// slice per step (`Vm::clear_suspended`); 0 between passes and
    /// between cells (`Vm::end_cell`). Within a cell the guest waits while
    /// it is not 0 (`Vm::safepoint`), so no generator yields behind it and
    /// the guest allocates nothing before the mark starts; a cell ended
    /// while parked between two slices leaves the next cell a pass to
    /// start over.
    pub(crate) gens_at: usize,
    /// Prefix of `gens` whose suspended generators already have `g::CLEARED`
    /// set and have not yielded since (`Vm::clear_suspended`). Not in an
    /// image; a restore starts at 0 so its first pass verifies every entry.
    pub(crate) gens_dirty_from: usize,
    /// Dead sets of suspended pcs, by code index and pc, direct-mapped
    /// (`crate::generator::DEAD_CACHE`): a function of the code alone,
    /// emptied once `reclaim_code` has renumbered the codes (after its own
    /// collection, whose pass fills it under the old numbers); no other
    /// change gives an index to another code. Not in an image;
    /// nothing a guest sees depends on it. In a debug build, the entries
    /// past the first `DEAD_CACHE` hold each code's `check_live` verdict,
    /// by code index (`crate::interp::dead_fill`). Made at its first use:
    /// inline, its 1,280 bytes were copied at each move of a `Vm` (+2,625
    /// instructions in `Session::new_with`, native startup +3,104 [M]).
    pub(crate) dead_cache: Vec<crate::generator::DeadMemo>,
}

/// Async task table, run/blocked queues, gathers, callbacks, and virtual clock.
pub(crate) struct Scheduler {
    /// Tasks of the running cell; slot 0 is the main task.
    pub(crate) tasks: Vec<Option<Task>>,
    /// Every task slot below this index is taken (a search start, not state:
    /// 0 is always valid).
    pub(crate) task_hint: usize,
    /// Buffer capacity held by suspended tasks, kept in step with every
    /// move into or out of a task so charging never walks the task table.
    pub(crate) parked_bytes: u64,
    /// The running task's slot.
    pub(crate) cur: usize,
    /// The run queue: tasks to step and gathers to check, in the order
    /// asyncio's `call_soon` would run them.
    pub(crate) ready: VecDeque<Ready>,
    /// The blocked tasks, in the order they blocked, and [`HOLE`]s where
    /// one woke (`Vm::unblock`): a wake moves no other entry, and the list
    /// is packed again once its holes outnumber its tasks or it is full,
    /// so it never outgrows the room the task table reserved for it. Each
    /// task knows its place ([`Task::at`]).
    pub(crate) blocked: Vec<usize>,
    /// The holes in `blocked`.
    pub(crate) blocked_holes: usize,
    /// Unsettled gathers, in creation order (children before parents),
    /// and `UNDEFINED` where one settled (`Vm::untrack_gather`); packed as
    /// `blocked` is. Each gather knows its place (`aw::PLACE_SHIFT`).
    pub(crate) gathers: Vec<Value>,
    /// The holes in `gathers`.
    pub(crate) gathers_holes: usize,
    /// Entries at the front of `ready` that belong to the loop iteration
    /// running now (CPython's `_run_once` runs those ready when it starts).
    pub(crate) iter_left: usize,
    /// An iteration is running (it ends when `iter_left` reaches 0).
    pub(crate) iter_open: bool,
    /// Iteration ends until the main task's stop future settles
    /// (`_aio_stop`); 0 when it waits for none.
    pub(crate) stop_wait: u32,
    /// The run-queue room the gathers' pending notifications take: the
    /// entries of `ready` that are not a task's step, plus each tracked
    /// gather's `LEFT`. Kept as they change, so a reservation reads it
    /// instead of walking the queue and every gather's children
    /// (`Vm::callback_slots`); not in the image, which holds both terms: a
    /// restore counts it (`Vm::count_callback_queue`).
    pub(crate) callback_queue: usize,
    /// The task turns and gather notifications `Vm::next_task` has run
    /// since it last made a check of its own: past `SCHED_TURNS` it makes
    /// one, so a run of them is no single step. Always below 256 at a
    /// park; the image carries this byte so the next check does not move.
    pub(crate) sched_turns: u32,
    /// Tasks named so far (`Task-N`), across cells as CPython's counter.
    pub(crate) task_counter: u64,
    /// Names the program gave tasks: a dict from task to name, or `None`.
    pub(crate) task_names: Value,
    /// The running task's `contextvars` context: a dict from `ContextVar`
    /// to value, or `None` while empty. The session's own outside tasks.
    pub(crate) context: Value,
    /// A `KeyboardInterrupt` or `SystemExit` a task raised: it leaves
    /// `asyncio.run` once the run has shut down, as CPython's escapes the
    /// loop (`None` otherwise).
    pub(crate) escape: Value,
    /// A cancel the scheduler began and has not ended, between tasks
    /// (`Vm::cancel_sched`): its state, an `nstep::op::CANCEL`'s, or
    /// `None`. Nothing else runs until it ends.
    pub(crate) cancelling: Value,
    /// The exception `asyncio.run`'s caller handles, while the run lasts
    /// (`None` otherwise): what a task's first step and a loop callback
    /// start with as the handled exception, since CPython runs them from
    /// the loop, beneath which that handler is still open.
    pub(crate) run_handled: Value,
    /// Failed tasks and futures whose exception may never be retrieved
    /// ([`crate::aio::aw::LOG_TB`]), for the end of `asyncio.run`.
    pub(crate) unretrieved: Vec<Value>,
    /// A loop runs (`LOOP_TOP_AWAIT` when the cell's top level awaits,
    /// `LOOP_IN_RUN` inside `asyncio.run`).
    pub(crate) loop_flags: u8,
    /// The cell's host futures by call id (settled ones stay until the
    /// cell ends, to tell "already settled" from "unknown"). Sorted by id.
    pub(crate) futures: Vec<(u64, Value)>,
    /// Settle counter: orders failures for `gather`.
    pub(crate) seq: u64,
    /// Virtual time for `asyncio.sleep` (the engine has no clock).
    pub(crate) vclock: f64,
    /// Coroutines the cell created, until they start (pruned as they
    /// grow): the end of the cell warns about those never awaited.
    pub(crate) fresh: Vec<Value>,
}

/// Host calls, registered modules/classes, output/clock/entropy callbacks, and caches.
pub(crate) struct HostState {
    pub(crate) next_call: u64,
    /// The pending host call: its id and the pc of the calling instruction.
    pub(crate) host_call: Option<(u64, u32)>,
    pub(crate) host_modules: Vec<Arc<RegisteredHostModule>>,
    /// Host function call names by id (`Vm::host_id`); never shrinks.
    pub(crate) host_ids: Vec<String>,
    /// Each host-class alternative of a binding's check met since the last
    /// define, with the class it names now (`NONE`: none), so
    /// [`Vm::host_class_of`] resolves it once per define instead of at
    /// every call. Emptied by every define and every collection step (so
    /// no entry outlives what it names) and in no image: a restored or
    /// reset VM starts empty.
    pub(crate) host_classes: Vec<(Value, Value)>,
    pub(crate) host_args: crate::host::HostArgs,
    /// The host calls of the current (or last) cell, by id
    /// ([`Vm::call_log`]).
    pub(crate) call_log: Vec<crate::host::CallEntry>,
    pub(crate) output: Option<Output>,
    pub(crate) park: Arc<AtomicBool>,
    pub(crate) park_poll: Option<ParkPoll>,
    pub(crate) last_park_poll: core::cell::Cell<u64>,
    pub(crate) clock: Option<Clock>,
    pub(crate) deadline: Option<u64>,
    /// The wall clock `time.time()` and `datetime.now()` read.
    pub(crate) wall_clock: Option<WallClock>,
    /// Where `os.urandom`, `random`'s seeding and `uuid4` get bytes.
    pub(crate) entropy: Option<Entropy>,
    /// The local time zone `time` and `datetime` read, as TZif data
    /// (RFC 8536); `None` is UTC.
    pub(crate) local_zone: Option<Vec<u8>>,
    /// Reads of the wall clock and entropy by guest code ([`Vm::outside_reads`]).
    pub(crate) outside_reads: u64,
    /// Where `zoneinfo` gets a zone's TZif data (not session state).
    pub(crate) zone_source: Option<ZoneSource>,
    /// Where decoded bundled modules are shared, if anywhere. Not in the
    /// image.
    pub(crate) module_cache: Option<Arc<dyn ModuleCache>>,
    /// Transient wire-streaming sink while executing a wasm `start`/`resume`.
    /// Not in the image.
    pub(crate) wire: Option<Box<crate::host::HostWire>>,
    /// Host-call argument conversion hook installed by the facade (`HostValue`
    /// builder on native, direct wire serializer on wasm). Not in the image.
    pub(crate) call_hook: Option<crate::host::HostCallHook>,
}

/// Imported module registry and bundled stdlib loading state.
pub(crate) struct ModuleState {
    /// Imported modules by name (cleared by `reset`).
    pub(crate) modules: Value,
    /// The importable bundled Python modules.
    pub(crate) stdlib: &'static [StdModule],
    /// Per bundled module: the code-table range its program was loaded
    /// into (once per session, on first import) and its body's index.
    pub(crate) std_codes: Vec<Option<(u32, u32, u32)>>,
    /// Per bundled module: its globals, or `None` while not imported
    /// (since the last reset).
    pub(crate) std_globals: Vec<Value>,
    /// Maximum prelude unpacking workspace, including earlier copies in a
    /// batch. It is width-independent and cannot be recovered from the code
    /// references in an image, which do not say how units were batched.
    pub(crate) prelude_unpack: u64,
    /// Maximum of `prelude_unpack`, bundled program decode workspace on
    /// this target and `prelude::unpack_bound`, reserved from the
    /// session's start and for restore.
    pub(crate) std_scratch: u64,
    /// The bundled modules' section decoders, built by the cell's first
    /// decode and dropped when the cell ends. Not in the image.
    pub(crate) unpackers: Unpackers,
    /// Every bundled module name, enabled in this build or not
    /// ([`Vm::set_known_modules`]).
    pub(crate) known_modules: &'static [&'static str],
    /// Native function table and cold stdlib hooks (`&mm_natives::BUNDLE`).
    pub(crate) natives: &'static NativeBundle,
}

/// Shared singletons, string scratch buffer, post-mortem text, and report rendering.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent mode flags, not a state machine"
)]
pub(crate) struct RenderState {
    /// The sentinel prelude twins receive for absent optional arguments.
    pub(crate) missing: Value,
    /// The `()` singleton (`() is ()`, as in CPython).
    pub(crate) empty_tuple: Value,
    /// The shared strs ([`shared_char`]) of at most one char found so
    /// far, each at its [`shared_index`] (`None`: not yet, or collected):
    /// a native that makes a char per item (`list(text)`) reads a slot
    /// each, not the intern table. Only a cache of the table: each is the
    /// table's string (`'a' is chr(97)`), held as weakly as the table
    /// holds it, so no collection, image or fuel count differs for it.
    /// Empty until the first one is found: a session that makes none
    /// pays nothing for it.
    pub(crate) shared_chars: Vec<Value>,
    /// A reusable buffer for building strings (see [`Vm::build_str`]).
    pub(crate) sbuf: StrBuf,
    /// Post-mortem work of the main task (see [`Post`]).
    pub(crate) post: Option<Post>,
    /// Arena-owned `(repr, str)` of the completion value; traced until taken.
    pub(crate) completion_text: Option<(Value, Value)>,
    /// Whether a completed cell's value needs its text (user `__repr__`/`__str__` run in the prelude before the cell ends).
    pub(crate) want_text: bool,
    /// Native `repr`/`str` render oversized ints as `<int with N bits>`
    /// (see [`Vm::set_int_bits_text`]).
    pub(crate) int_bits_text: bool,
    /// Set while text is rendered for the host outside a cell, where
    /// `repr` cannot continue in the prelude.
    pub(crate) host_text: bool,
    /// While the host renders an uncaught exception
    /// ([`Vm::begin_report`]): the text length past which rendering
    /// stops (`usize::MAX`: no report), whether it stopped (at that length
    /// or at the deadline), and how many exceptions it has drawn.
    pub(crate) report_cap: usize,
    pub(crate) report_cut: bool,
    pub(crate) report_steps: u32,
    /// Set once guest code has built a `NameError` itself: only then does
    /// `raise` look for one to note (see `note_raise`). Not in the image;
    /// a restored session starts with it set.
    pub(crate) name_error_built: bool,
}

/// The virtual machine.
pub struct Vm {
    /// The arena.
    pub heap: Heap,
    /// Execution stack, frames, exceptions, and slow-path state.
    #[doc(hidden)]
    pub exec: ExecState,
    pub(crate) code: CodeState,
    /// Recursion limits, fuel accounting, and native work counters.
    #[doc(hidden)]
    pub limits: FuelState,
    pub(crate) gc: GcState,
    pub(crate) sched: Scheduler,
    pub(crate) host: HostState,
    pub(crate) modules: ModuleState,
    pub(crate) render: RenderState,
}

/// The output callback: every `print` and stream write, in order.
pub type Output = Box<dyn FnMut(Stream, &str) + Send>;

/// A host callback polled at safepoints and mid-native step boundaries to
/// check whether the host has requested the running cell to park.
pub type ParkPoll = Box<dyn Fn() -> bool + Send>;

/// A monotonic host clock, in any unit the deadline uses.
pub type Clock = Box<dyn Fn() -> u64 + Send>;

/// The host's wall clock: seconds since the Unix epoch (UTC), as
/// `time.time()` returns them.
pub type WallClock = Box<dyn Fn() -> f64 + Send>;

/// The host's time zone data: a zone key's TZif bytes (RFC 8536), or
/// `None` when it has no such zone.
pub type ZoneSource = Box<dyn FnMut(&str) -> Option<Vec<u8>> + Send>;

/// The host's entropy source: fills the buffer with random bytes.
pub type Entropy = Box<dyn FnMut(&mut [u8]) + Send>;

/// Safepoints between checks of fuel and the GC trigger.
pub(crate) const TICKS: i32 = 256;

pub(crate) const CTOR_UNKNOWN: u32 = u32::MAX;
const CTOR_NONE: u32 = u32::MAX - 1;

/// The decimal text of `i`, written into `buf`.
pub(crate) fn i64_text(i: i64, buf: &mut [u8; 20]) -> &str {
    let mut n = i.unsigned_abs();
    let mut k = buf.len();
    loop {
        k -= 1;
        #[allow(clippy::cast_possible_truncation, reason = "a digit")]
        {
            buf[k] = b'0' + (n % 10) as u8;
        }
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if i < 0 {
        k -= 1;
        buf[k] = b'-';
    }
    core::str::from_utf8(&buf[k..]).unwrap_or("")
}

/// Exception slots.
#[doc(hidden)]
pub mod exc_slot {
    pub const TYPE: u32 = 0;
    pub const ARGS: u32 = 1;
    pub const CAUSE: u32 = 2;
    pub const CONTEXT: u32 = 3;
    pub const TRACEBACK: u32 = 4;
    /// The attribute dict (`None` until an attribute is set).
    pub const DICT: u32 = 6;
    /// `str()` of an exception whose class defines `__str__`, made by the
    /// prelude when it is reported uncaught.
    pub const STR: u32 = 7;
    pub const FLAGS: u32 = 8;
    /// A `FLAGS` bit: the next `yield` of this exception raises it in the
    /// generator's resumer (`_mm.raise_next`). Bit 0 is
    /// `__suppress_context__`.
    pub const RAISE_NEXT: u64 = 2;
}

/// Function slots.
#[doc(hidden)]
pub mod fn_slot {
    pub const NAME: u32 = 0;
    pub const QUALNAME: u32 = 1;
    pub const DEFAULTS: u32 = 2;
    pub const KWDEFAULTS: u32 = 3;
    pub const CLOSURE: u32 = 4;
    pub const GLOBALS: u32 = 5;
    /// Attributes set on the function (`__wrapped__`, `__doc__`, ...): a
    /// dict, or `None`.
    pub const DICT: u32 = 6;
    pub const CODE: u32 = 7;
}

impl Vm {
    /// A fresh session with builtins installed. Not inlined, so it keeps
    /// this crate's opt-level inside the size-optimized facade.
    #[inline(never)]
    pub fn new(config: VmConfig) -> Result<Vm, Raised> {
        let mut heap = Heap::new(config.heap);
        // Refuse before allocating even the initial tables and register stack.
        heap.set_external_bytes(Self::fixed_bytes(config.stdlib.len()) + 256 * 8)
            .map_err(|_| Raised)?;
        let mut vm = Vm {
            heap,
            exec: ExecState {
                stack: vec![Value::UNDEFINED; 256],
                depth: 0,
                specials: Vec::new(),
                frame_base: 0,
                saved: None,
                handled: Value::NONE,
                exc: Value::NONE,
                memory_error: Value::NONE,
                request: None,
                slow: false,
                direct_call: false,
                conts: Vec::new(),
                cont_free: Vec::new(),
                tramp: 0,
                consumed: Vec::new(),
                consumed_at: u64::MAX,
                partial: None,
            },
            code: CodeState {
                codes: Arc::new(Vec::new()),
                ics: Vec::new(),
                gver: 0,
                bver: 0,
                types: Vec::with_capacity(NTYPES),
                globals: Value::NONE,
                builtins: Value::NONE,
                prelude_globals: Value::NONE,
                sources: Vec::new(),
                shapes: Vec::new(),
                next_version: 1,
                dunders: Vec::new(),
                ctors: vec![CTOR_UNKNOWN; NTYPES],
                synth: Vec::new(),
                code_charge: Self::fixed_bytes(config.stdlib.len()),
                code_kept: 0,
                code_sums: (0, 0, 0),
            },
            limits: FuelState {
                recursion_limit: config.recursion_limit,
                recursion_ceiling: config.recursion_limit,
                fuel: config.fuel,
                ticks: TICKS,
                tick_period: TICKS,
                tick_spare: 0,
                sp_phase: 0,
                tick_epoch: 0,
                fuel_overdraft: 0,
                fuel_wanted: 0,
                afford: false,
                long_work: false,
                burned: 0,
                check_before: false,
                long_build: false,
                text_over: core::cell::Cell::new(0),
                work: core::cell::Cell::new(0),
            },
            gc: GcState {
                gc_pending: false,
                gc_wait: 0,
                gc_release: false,
                gc_owed: false,
                gc_off: false,
                gc_yield: false,
                gc_stress: false,
                gc_inc_stress: false,
                oom_wait: false,
                oom_rerun: u64::MAX,
                oom_rerun_at: u64::MAX,
                hand_off_refused: u64::MAX,
                oom_defer_at: 0,
                gens: Vec::new(),
                gens_at: 0,
                gens_dirty_from: 0,
                dead_cache: Vec::new(),
            },
            sched: Scheduler {
                tasks: Vec::new(),
                task_hint: 0,
                parked_bytes: 0,
                cur: 0,
                ready: VecDeque::new(),
                blocked: Vec::new(),
                blocked_holes: 0,
                gathers: Vec::new(),
                gathers_holes: 0,
                iter_left: 0,
                iter_open: false,
                stop_wait: 0,
                callback_queue: 0,
                sched_turns: 0,
                task_counter: 0,
                task_names: Value::NONE,
                context: Value::NONE,
                escape: Value::NONE,
                cancelling: Value::NONE,
                run_handled: Value::NONE,
                unretrieved: Vec::new(),
                loop_flags: 0,
                futures: Vec::new(),
                seq: 0,
                vclock: 0.0,
                fresh: Vec::new(),
            },
            host: HostState {
                next_call: 1,
                host_call: None,
                host_modules: Vec::new(),
                host_ids: Vec::new(),
                host_classes: Vec::new(),
                host_args: crate::host::HostArgs::default(),
                call_log: Vec::new(),
                output: None,
                park: Arc::new(AtomicBool::new(false)),
                park_poll: None,
                last_park_poll: core::cell::Cell::new(0),
                clock: None,
                deadline: None,
                wall_clock: None,
                entropy: None,
                local_zone: None,
                outside_reads: 0,
                zone_source: None,
                module_cache: None,
                wire: None,
                call_hook: None,
            },
            modules: ModuleState {
                modules: Value::NONE,
                stdlib: config.stdlib,
                std_codes: vec![None; config.stdlib.len()],
                std_globals: vec![Value::NONE; config.stdlib.len()],
                prelude_unpack: 0,
                std_scratch: crate::prelude::unpack_bound(),
                unpackers: None,
                known_modules: &[],
                natives: config.natives,
            },
            render: RenderState {
                missing: Value::NONE,
                empty_tuple: Value::NONE,
                shared_chars: Vec::new(),
                sbuf: StrBuf::new(),
                post: None,
                completion_text: None,
                want_text: false,
                int_bits_text: false,
                host_text: false,
                report_cap: usize::MAX,
                report_cut: false,
                report_steps: 0,
                name_error_built: false,
            },
        };
        vm.init()?;
        vm.reserve_code(0)?;
        vm.reset_ticks();
        Ok(vm)
    }

    /// An independent copy of an idle session (either freshly built by
    /// [`Vm::new`] or restored from a between-cells snapshot): the heap's
    /// objects at the same addresses, the same tables, counters and buffer
    /// capacities, so the copy runs, allocates, collects, burns fuel, is
    /// charged and snapshots identically to the source VM. Only for an idle
    /// `Vm` with no host callbacks: the parts an idle VM leaves empty are
    /// made empty (debug builds check that they are). The park flag is a new
    /// one, and loaded code objects are cloned individually so code
    /// reclamation retains sole `Arc` ownership. The copy takes `module_cache`
    /// in place of this one's so a kept VM never forms a reference cycle with
    /// the cache that stores it.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn fork_idle<const WITH_SOURCES: bool>(
        &self,
        module_cache: Option<Arc<dyn ModuleCache>>,
    ) -> Vm {
        use mm_core::copy_vec;
        let Vm {
            heap,
            exec:
                ExecState {
                    stack,
                    depth,
                    specials,
                    frame_base,
                    saved,
                    handled,
                    exc,
                    memory_error,
                    request,
                    slow,
                    direct_call,
                    conts,
                    cont_free,
                    tramp,
                    consumed,
                    consumed_at,
                    partial,
                },
            code:
                CodeState {
                    codes,
                    ics,
                    gver,
                    bver,
                    types,
                    globals,
                    builtins,
                    prelude_globals,
                    sources,
                    shapes,
                    next_version,
                    dunders,
                    ctors,
                    synth,
                    code_charge,
                    code_kept,
                    code_sums,
                },
            limits:
                FuelState {
                    recursion_limit,
                    recursion_ceiling,
                    fuel,
                    ticks,
                    tick_period,
                    tick_spare,
                    sp_phase,
                    tick_epoch,
                    fuel_overdraft,
                    fuel_wanted,
                    afford,
                    long_work,
                    burned,
                    check_before,
                    long_build,
                    text_over,
                    work,
                },
            gc:
                GcState {
                    gc_pending,
                    gc_wait,
                    gc_release,
                    gc_owed,
                    gc_off,
                    gc_yield,
                    gc_stress,
                    gc_inc_stress,
                    oom_wait,
                    oom_rerun,
                    oom_rerun_at,
                    hand_off_refused,
                    oom_defer_at,
                    gens,
                    gens_at,
                    gens_dirty_from,
                    dead_cache,
                },
            sched:
                Scheduler {
                    tasks,
                    task_hint,
                    parked_bytes,
                    cur,
                    ready,
                    blocked,
                    blocked_holes,
                    gathers,
                    gathers_holes,
                    iter_left,
                    iter_open,
                    stop_wait,
                    callback_queue,
                    sched_turns,
                    task_counter,
                    task_names,
                    context,
                    escape,
                    cancelling,
                    run_handled,
                    unretrieved,
                    loop_flags,
                    futures,
                    seq,
                    vclock,
                    fresh,
                },
            host:
                HostState {
                    next_call,
                    host_call,
                    host_modules,
                    host_ids,
                    host_classes: _,
                    host_args,
                    call_log,
                    output,
                    park: _,
                    park_poll,
                    last_park_poll: _,
                    clock,
                    deadline,
                    wall_clock,
                    entropy,
                    local_zone,
                    outside_reads,
                    zone_source,
                    module_cache: _,
                    wire: _,
                    call_hook: _,
                },
            modules:
                ModuleState {
                    modules,
                    stdlib,
                    std_codes,
                    std_globals,
                    prelude_unpack,
                    std_scratch,
                    unpackers,
                    known_modules,
                    natives,
                },
            render:
                RenderState {
                    missing,
                    empty_tuple,
                    shared_chars,
                    sbuf,
                    post,
                    completion_text,
                    want_text,
                    int_bits_text,
                    host_text,
                    report_cap,
                    report_cut,
                    report_steps,
                    name_error_built,
                },
        } = self;
        Vm {
            heap: heap.fork(),
            exec: ExecState {
                stack: copy_vec(stack),
                depth: *depth,
                specials: copy_vec(specials),
                frame_base: *frame_base,
                saved: saved.clone(),
                handled: *handled,
                exc: *exc,
                memory_error: *memory_error,
                request: {
                    debug_assert!(request.is_none());
                    None
                },
                slow: *slow,
                direct_call: *direct_call,
                conts: copy_vec(conts),
                cont_free: copy_vec(cont_free),
                tramp: *tramp,
                consumed: {
                    debug_assert!(consumed.is_empty());
                    Vec::with_capacity(consumed.capacity())
                },
                consumed_at: *consumed_at,
                partial: {
                    debug_assert!(partial.is_none());
                    None
                },
            },
            code: CodeState {
                // Share `Arc<CodeObj>` with the source VM: `reclaim_code`
                // tracks liveness in a side remap table and only calls
                // `Arc::make_mut` on a code record if its indices shift, so
                // `fork_idle` avoids deep-cloning every code object and its
                // constant/name tables. Preserve capacity for `code_charge`.
                codes: {
                    let mut copy = Vec::with_capacity(codes.capacity());
                    copy.extend(codes.iter().cloned());
                    Arc::new(copy)
                },
                ics: copy_vec(ics),
                gver: *gver,
                bver: *bver,
                types: copy_vec(types),
                globals: *globals,
                builtins: *builtins,
                prelude_globals: *prelude_globals,
                sources: if WITH_SOURCES {
                    sources.clone()
                } else {
                    debug_assert!(sources.is_empty());
                    Vec::with_capacity(sources.capacity())
                },
                shapes: {
                    let mut copy = Vec::with_capacity(shapes.capacity());
                    copy.extend(shapes.iter().map(|s| crate::class::Shape {
                        names: copy_vec(&s.names),
                        trans: copy_vec(&s.trans),
                        reclaim_index: s.reclaim_index,
                    }));
                    copy
                },
                next_version: *next_version,
                dunders: copy_vec(dunders),
                ctors: copy_vec(ctors),
                synth: copy_vec(synth),
                code_charge: *code_charge,
                code_kept: *code_kept,
                code_sums: *code_sums,
            },
            limits: FuelState {
                recursion_limit: *recursion_limit,
                recursion_ceiling: *recursion_ceiling,
                fuel: *fuel,
                ticks: *ticks,
                tick_period: *tick_period,
                tick_spare: *tick_spare,
                sp_phase: *sp_phase,
                tick_epoch: *tick_epoch,
                fuel_overdraft: *fuel_overdraft,
                fuel_wanted: *fuel_wanted,
                afford: *afford,
                long_work: *long_work,
                burned: *burned,
                check_before: *check_before,
                long_build: *long_build,
                text_over: core::cell::Cell::new(text_over.get()),
                work: core::cell::Cell::new(work.get()),
            },
            gc: GcState {
                gc_pending: *gc_pending,
                gc_wait: *gc_wait,
                gc_release: *gc_release,
                gc_owed: *gc_owed,
                gc_off: *gc_off,
                gc_yield: *gc_yield,
                gc_stress: *gc_stress,
                gc_inc_stress: *gc_inc_stress,
                oom_wait: *oom_wait,
                oom_rerun: *oom_rerun,
                oom_rerun_at: *oom_rerun_at,
                hand_off_refused: *hand_off_refused,
                oom_defer_at: *oom_defer_at,
                gens: copy_vec(gens),
                gens_at: *gens_at,
                gens_dirty_from: *gens_dirty_from,
                dead_cache: copy_vec(dead_cache),
            },
            sched: Scheduler {
                tasks: {
                    debug_assert!(tasks.is_empty());
                    Vec::with_capacity(tasks.capacity())
                },
                task_hint: *task_hint,
                parked_bytes: *parked_bytes,
                cur: *cur,
                ready: {
                    debug_assert!(ready.is_empty());
                    VecDeque::with_capacity(ready.capacity())
                },
                blocked: copy_vec(blocked),
                blocked_holes: *blocked_holes,
                gathers: copy_vec(gathers),
                gathers_holes: *gathers_holes,
                iter_left: *iter_left,
                iter_open: *iter_open,
                stop_wait: *stop_wait,
                callback_queue: *callback_queue,
                sched_turns: *sched_turns,
                task_counter: *task_counter,
                task_names: *task_names,
                context: *context,
                escape: *escape,
                cancelling: *cancelling,
                run_handled: *run_handled,
                unretrieved: copy_vec(unretrieved),
                loop_flags: *loop_flags,
                futures: copy_vec(futures),
                seq: *seq,
                vclock: *vclock,
                fresh: copy_vec(fresh),
            },
            host: HostState {
                next_call: *next_call,
                host_call: *host_call,
                host_modules: copy_vec(host_modules),
                host_ids: copy_vec(host_ids),
                host_classes: Vec::new(),
                host_args: *host_args,
                call_log: copy_vec(call_log),
                output: {
                    debug_assert!(output.is_none());
                    None
                },
                park: Arc::new(AtomicBool::new(false)),
                park_poll: {
                    debug_assert!(park_poll.is_none());
                    None
                },
                last_park_poll: core::cell::Cell::new(0),
                clock: {
                    debug_assert!(clock.is_none());
                    None
                },
                deadline: *deadline,
                wall_clock: {
                    debug_assert!(wall_clock.is_none());
                    None
                },
                entropy: {
                    debug_assert!(entropy.is_none());
                    None
                },
                local_zone: local_zone.clone(),
                outside_reads: *outside_reads,
                zone_source: {
                    debug_assert!(zone_source.is_none());
                    None
                },
                module_cache,
                wire: None,
                call_hook: None,
            },
            modules: ModuleState {
                modules: *modules,
                stdlib,
                std_codes: copy_vec(std_codes),
                std_globals: copy_vec(std_globals),
                prelude_unpack: *prelude_unpack,
                std_scratch: *std_scratch,
                unpackers: unpackers.clone(),
                known_modules,
                natives,
            },
            render: RenderState {
                missing: *missing,
                empty_tuple: *empty_tuple,
                shared_chars: copy_vec(shared_chars),
                sbuf: sbuf.fork(),
                post: *post,
                completion_text: *completion_text,
                want_text: *want_text,
                int_bits_text: *int_bits_text,
                host_text: *host_text,
                report_cap: *report_cap,
                report_cut: *report_cut,
                report_steps: *report_steps,
                name_error_built: *name_error_built,
            },
        }
    }

    /// Retargets a freshly forked VM ([`Vm::fork_idle`] of a [`Vm::new`] VM)
    /// to new limits without rebuilding builtins, types or prelude bindings.
    /// Returns `false` if the new `memory_limit` is too small for the initial
    /// heap and fixed reservations (caller should fall back to [`Vm::new`]).
    pub fn retarget_fresh(
        &mut self,
        memory_limit: u64,
        recursion_limit: u32,
        fuel: Option<u64>,
    ) -> bool {
        if self.heap.total_charged_bytes() > memory_limit {
            return false;
        }
        self.heap.set_memory_limit(memory_limit);
        self.limits.recursion_limit = recursion_limit;
        self.limits.recursion_ceiling = recursion_limit;
        self.limits.fuel = fuel;
        self.limits.fuel_overdraft = 0;
        self.limits.ticks = TICKS;
        self.limits.tick_period = TICKS;
        self.limits.tick_spare = 0;
        self.limits.sp_phase = 0;
        self.limits.tick_epoch = 0;
        self.reset_ticks();
        true
    }

    fn init(&mut self) -> Result<(), Raised> {
        // The builtins and the prelude intern 199 strings [M]. The room is
        // for what follows them without a rehash: a setup's or a first
        // cell's names (the recorded py-sdk bootstraps reach 954 [M]). Room
        // for 512 starts 8,127 instructions sooner and costs a session
        // that passes 512 strings 67,000 for the rehash, which 92 of the
        // 160 recorded sessions do [M].
        let room = self.heap.reserve_interned(1024);
        self.hx_hot(room)?;
        for t in crate::types::ALL {
            let name = self.intern_hot(t.name())?;
            let r = {
                let res = self.heap.alloc_init(ty::TYPE, 0, &[name], &[t as u64]);
                self.hx_hot(res)
            }?;
            self.code.types.push(Value::from_ref(r, ty::TYPE as u8));
        }
        // Room for the ~140 builtin functions, types and constants installed
        // below, avoiding 4-5 dynamic growths/rehashes on cold startup.
        self.code.builtins = self.new_dict_indexed(256)?;
        crate::builtins::install(self)?;
        self.fresh_globals()?;
        self.code.shapes.push(crate::class::Shape::default());
        self.exec.tramp = self.add_trampoline();
        let obj = self.type_obj(T::object);
        self.render.missing = self.new_instance(obj, 0)?;
        self.render.empty_tuple = self.alloc_tuple_hot(&[])?;
        // Room for what `init_prelude` binds: growing to it from 8 entries
        // cost startup about 15k Ir [M].
        self.code.prelude_globals = self.new_globals_dict(64)?;
        self.init_prelude()?;
        let args = self.alloc_tuple_hot(&[])?;
        let t = self.code.types[T::MemoryError as usize];
        self.exec.memory_error = self.alloc_exc(t, args)?;
        Ok(())
    }

    /// New globals (`__name__` = `'__main__'`) and an empty module table.
    /// Out of line: inlined into its one caller, `Vm::new`, it took the
    /// heap's allocation paths out of line, +190 startup Ir [M].
    #[inline(never)]
    fn fresh_globals(&mut self) -> Result<(), Raised> {
        let g = self.new_globals_dict(8)?;
        let modules = self.new_dict_hot()?;
        let n = self.intern_hot("__name__")?;
        let m = self.intern_hot("__main__")?;
        self.dict_set(g, n, m)?;
        self.code.globals = g;
        self.modules.modules = modules;
        self.modules.std_globals.fill(Value::NONE);
        self.code.gver = self.code.gver.wrapping_add(1);
        self.code.ics.fill(Ic::Empty);
        Ok(())
    }

    /// A new globals dict (indexed, flagged [`GLOBALS_FLAG`]).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn new_globals_dict(&mut self, cap: usize) -> Result<Value, Raised> {
        let d = self.new_dict_indexed(cap)?;
        if let Some(r) = d.as_obj() {
            let _ = self.heap.set_flags(r, GLOBALS_FLAG);
        }
        Ok(d)
    }

    /// The globals code `c` runs in.
    #[doc(hidden)]
    #[inline]
    pub fn globals_of(&self, c: &CodeObj) -> Value {
        match c.gslot {
            GSLOT_USER => self.code.globals,
            GSLOT_PRELUDE => self.code.prelude_globals,
            k => self
                .modules
                .std_globals
                .get((k - GSLOT_STD) as usize)
                .copied()
                .unwrap_or(self.code.globals),
        }
    }

    /// Sets, or with `None` removes, the main module's `__name__` and
    /// `__file__` globals. A new or reset session has `__name__ ==
    /// '__main__'` and no `__file__`; without `__name__`, code sees the
    /// builtins module's (`'builtins'`), as `exec(code, {})` does in
    /// CPython, so its functions and classes have no module prefix.
    pub fn set_module_dunders(
        &mut self,
        name: Option<&str>,
        file: Option<&str>,
    ) -> Result<(), Raised> {
        // Retried after a collection when refused, as a start is, so the
        // outcome does not depend on whether the host snapshotted first.
        // Not idle: the step releases (`__name__` deleted) before it
        // allocates, so a collection can help its rerun.
        self.heap.idle_collected = false;
        let set = self.between_cells(|vm| {
            let g = vm.code.globals;
            for (key, v) in [("__name__", name), ("__file__", file)] {
                let k = vm.intern_hot(key)?;
                match v {
                    Some(s) => {
                        let v = vm.new_str(s)?;
                        vm.dict_set(g, k, v)?;
                    }
                    None => {
                        vm.dict_del(g, k)?;
                    }
                }
            }
            Ok(())
        });
        // The names these replace are released (`Heap::idle`), also when a
        // later step was refused: `__name__` may be deleted already.
        self.heap.idle_collected = false;
        set?;
        self.code.gver = self.code.gver.wrapping_add(1);
        self.code.ics.fill(Ic::Empty);
        Ok(())
    }

    /// Sets the callback that receives `print` and stream output.
    pub fn set_output(&mut self, out: Output) {
        self.host.output = Some(out);
    }

    /// Changes the fuel budget (`None` = unlimited). One unit is one
    /// safepoint (a call or a backward jump), plus what natives charge.
    pub fn set_fuel(&mut self, fuel: Option<u64>) {
        self.limits.fuel = fuel;
        self.limits.fuel_overdraft = 0;
        self.reset_ticks();
    }

    /// The recursion depth the session was created with (what
    /// `sys.setrecursionlimit` cannot raise).
    #[must_use]
    pub fn recursion_ceiling(&self) -> u32 {
        self.limits.recursion_ceiling
    }

    /// Exact fuel accounting since the last [`Vm::set_fuel`]: the fuel
    /// left counting the safepoints run since the last check, and what
    /// natives charged beyond zero.
    #[must_use]
    pub fn fuel_account(&self) -> (Option<u64>, u64) {
        let used = self.ticks_used();
        match self.limits.fuel {
            Some(f) => (
                Some(f.saturating_sub(used)),
                self.limits
                    .fuel_overdraft
                    .saturating_add(used.saturating_sub(f)),
            ),
            None => (None, self.limits.fuel_overdraft),
        }
    }

    /// Tells instructions apart for marks that must not outlive the one
    /// that set them (`oom_rerun`, `consumed`): equal at two points exactly
    /// when no safepoint tick (a call or a backward jump) ran between them.
    /// Natives' charges keep `ticks_used` (they shorten the period by the
    /// ticks they skip); a check at a tick starts a new epoch, and a check
    /// between ticks (an operator stopping before it starts, a host
    /// resuming) carries live marks into it (`Vm::reset_ticks`), so where
    /// a host's fuel slices end does not move them, and no hot path pays.
    pub(crate) fn op_stamp(&self) -> u64 {
        (u64::from(self.limits.tick_epoch) << 32) | (self.ticks_used() & 0xFFFF_FFFF)
    }

    /// Instruction `st.pc` of code `st.ci`, for `oom_rerun_at`.
    pub(crate) fn op_at(st: &State) -> u64 {
        (u64::from(st.ci) << 32) | st.pc as u64
    }

    /// Drops what an earlier instruction's builtin consumed.
    pub(crate) fn fresh_consumed(&mut self) {
        let now = self.op_stamp();
        if self.exec.consumed_at != now {
            self.exec.consumed.clear();
            self.exec.consumed_at = now;
        }
    }

    /// The safepoints run since the last check.
    pub(crate) fn ticks_used(&self) -> u64 {
        let left = (self.limits.ticks + self.limits.tick_spare).max(0);
        u64::from((self.limits.tick_period - left).unsigned_abs())
    }

    /// Charges the safepoints run since the last check and starts a new
    /// period. Those run after natives spent the fuel (a check comes only
    /// when the period ends) are overdraft, as the natives' excess is.
    #[allow(
        clippy::inline_always,
        reason = "out of line (`execute` takes its address), every `safepoint` paid a call: 22 Ir a check [M]"
    )]
    #[inline(always)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn charge_ticks(&mut self) {
        let used = self.ticks_used();
        if let Some(f) = self.limits.fuel {
            self.limits.fuel = Some(f.saturating_sub(used));
            self.limits.fuel_overdraft = self
                .limits
                .fuel_overdraft
                .saturating_add(used.saturating_sub(f));
        }
        self.reset_ticks();
    }

    /// After a [`ParkReason::Fuel`] park: the fuel the next instruction, an
    /// int operator, will charge if it is more than was left, so it parked
    /// before starting; 0 for an ordinary fuel park. [`Vm::resume`] runs
    /// that instruction whatever the fuel then (charging the excess as
    /// overdraft); a host enforcing a budget stops instead of resuming.
    #[must_use]
    pub fn fuel_wanted(&self) -> u64 {
        self.limits.fuel_wanted
    }

    /// Fuel left (`None` = unlimited), as of the last safepoint check.
    #[must_use]
    pub fn fuel(&self) -> Option<u64> {
        self.limits.fuel
    }

    /// What the cell is stopped at: a park and a host call save the
    /// registers (a host call also its id); a wait saves none, with the
    /// cell's tasks still held.
    #[must_use]
    pub fn stopped(&self) -> Stopped {
        match (&self.exec.saved, self.host.host_call) {
            (Some(_), Some((id, _))) => Stopped::HostCall(id),
            (Some(_), None) => Stopped::Parked,
            (None, None) if self.sched.tasks.is_empty() => Stopped::Idle,
            (None, None) => Stopped::Waiting,
            (None, Some(_)) => Stopped::Inconsistent,
        }
    }

    /// Starts a new period of safepoints before the next check: to the
    /// next multiple of `TICKS` safepoints the session has run
    /// (`sp_phase`), or the fuel left if that is less. Native work past 64
    /// units since the last regular check still forces the next safepoint
    /// to check (`Vm::burn`).
    pub(crate) fn reset_ticks(&mut self) {
        let was = self.op_stamp();
        self.limits.tick_epoch = self.limits.tick_epoch.wrapping_add(1);
        // `ticks_used() <= tick_period <= TICKS - sp_phase`.
        let used = i32::try_from(self.ticks_used()).unwrap_or(0);
        self.limits.sp_phase = (self.limits.sp_phase + used) % TICKS;
        let to_boundary = TICKS - self.limits.sp_phase;
        let p = match self.limits.fuel {
            _ if self.gc.gc_stress || self.gc.gc_inc_stress => 1,
            Some(f) => i32::try_from(f.min(to_boundary.unsigned_abs().into())).unwrap_or(TICKS),
            None => to_boundary,
        };
        self.limits.tick_period = p.max(1);
        self.limits.ticks = self.limits.tick_period;
        self.limits.tick_spare = 0;
        if self.gc.gc_pending {
            self.limits.tick_spare = self.limits.ticks;
            self.limits.ticks = 0;
        }
        if self.limits.burned > 64 {
            self.force_check();
        }
        // Marks of the instruction running now stay its own.
        let now = self.op_stamp();
        if self.gc.oom_rerun == was {
            self.gc.oom_rerun = now;
        }
        if self.exec.consumed_at == was {
            self.exec.consumed_at = now;
        }
    }

    /// Makes the next safepoint check. The ticks this skips do not run, so
    /// the period shrinks with them: the check charges only those that did.
    #[doc(hidden)]
    pub fn force_check(&mut self) {
        let left = (self.limits.ticks + self.limits.tick_spare).max(0);
        self.limits.ticks = self.limits.ticks.min(1);
        self.limits.tick_spare = self.limits.tick_spare.min(1);
        self.limits.tick_period -= left - (self.limits.ticks + self.limits.tick_spare).max(0);
    }

    /// Whether the check being made is one every run of the cell makes at
    /// this safepoint, however a host slices it: where the session's
    /// safepoints reach a multiple of `TICKS`, after native work past 64
    /// units (`Vm::burn`), or under GC stress. The checks a park adds
    /// (fuel, deadline, a request, an operator stopping before it starts,
    /// the resume of a park that went ahead of a collection step) are not.
    /// Only a regular check starts or steps a collection the heap's own
    /// trigger makes due (or a resume runs the step a park left owed), and
    /// only one clears `burned` and `long_work`, so parks move neither.
    /// Called before `charge_ticks` starts the next period: `burned` still
    /// past 64 there would force the safepoint after this one to check too
    /// (`Vm::reset_ticks`), a second check for every one native work forces
    /// (bytearray `+=` in a loop: +6.1% Ir \[M\]).
    pub(crate) fn regular_check(&mut self) -> bool {
        // The phase `reset_ticks` is about to reach.
        let used = i32::try_from(self.ticks_used()).unwrap_or(0);
        let regular = (used > 0 && (self.limits.sp_phase + used) % TICKS == 0)
            || self.limits.burned > 64
            || self.gc.gc_stress
            || self.gc.gc_inc_stress;
        if regular {
            self.limits.burned = 0;
            self.limits.long_work = false;
        }
        regular
    }

    /// Asks for a collection at the next safepoint. Private: guest code
    /// asks through [`Vm::guest_collection`], which charges for it.
    fn request_gc(&mut self) {
        if !self.gc.gc_pending {
            self.gc.gc_pending = true;
            self.limits.tick_spare = self.limits.ticks;
            self.limits.ticks = 0;
        }
    }

    /// Asks for a collection that starts after this call, run in steps at
    /// the coming safepoints (incremental over 32 MiB live, else in full
    /// at the first); [`Vm::gc_waiting`] says when it has ended. A retried
    /// `CALL` that runs again after a park keeps the wait it began
    /// (`fresh` false), so parks cannot push its end back; `gc.collect`
    /// always waits for one that starts after it (`fresh`).
    fn collect_in_steps(&mut self, fresh: bool) {
        let n = self.heap.stats().collections;
        if fresh || self.gc.gc_wait <= n {
            self.gc.gc_wait = n + 1 + u64::from(self.heap.marking());
            self.heap.force_collection();
        }
        self.request_gc();
    }

    /// Whether the collection [`Vm::collect_in_steps`] asked for is still
    /// running; if so, the next safepoint runs its next step.
    #[doc(hidden)]
    pub fn gc_waiting(&mut self) -> bool {
        if !self.gc_held() {
            self.gc.gc_wait = 0;
            return false;
        }
        self.request_gc();
        true
    }

    /// Whether the guest waits for the collection [`Vm::collect_in_steps`]
    /// asked for: the safepoint runs its steps with no guest code between
    /// them, as for a held mark, so the steps a collection takes (which
    /// depend on parks, snapshots, `gc_yield` and the target) charge no
    /// fuel. A full collection that ran meanwhile (a snapshot's, or one
    /// between cells) leaves nothing to step: it ended the wait.
    pub(crate) fn gc_held(&self) -> bool {
        self.gc.gc_wait != 0
            && self.heap.stats().collections < self.gc.gc_wait
            && (self.heap.marking() || self.heap.sweeping() || self.heap.should_collect())
    }

    /// Builtin `n`, called straight from a `CALL`, raised `MemoryError`:
    /// garbage not yet collected counts against the limit, so if `n` is a
    /// method of an immutable builtin type (it changed nothing before
    /// failing, so it can run again), it consumed no iterator, at least
    /// 1 MiB was allocated since the last collection, and this is not the
    /// `CALL`'s rerun, the `CALL` runs again once a collection has ended, a
    /// step per safepoint. Returns whether it will.
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn oom_retry(&mut self, n: &crate::builtins::Native, a: &CallArgs) -> bool {
        let pure = Self::native_pure(n)
            || match (n.owner, n.name()) {
                // From a list or tuple, `l.extend(x)` grows `l` once to its
                // new length before any item is written (`Vm::list_room`,
                // `list_rebuild`); from an iterator it may have appended.
                (Some(T::list), "extend") => {
                    let x = self.arg_o(a, 1);
                    x.is_obj_kind(ty::LIST as u8) || x.is_obj_kind(ty::TUPLE as u8)
                }
                // `sorted(x)` sorts a copy it builds first, and `l.sort()`
                // gives `l` its items back when the sort's first lists do
                // not fit (`Vm::sort_start`); a key is called from later
                // steps (a failure after them waits in the sort, as its
                // state says). `reverse` is read as a bool: a user
                // `__bool__` runs once only.
                (None, "sorted") | (Some(T::list), "sort")
                    if n.owner.is_some() || n.module().is_none() =>
                {
                    let r = self.kwarg(a, 1);
                    [Value::UNDEFINED, Value::TRUE, Value::FALSE].contains(&r) || r.is_int()
                }
                // A cancel's step in its first pass (`Vm::cancel_step`)
                // changes nothing, its state included, until it fits.
                (None, "_more") if n.module() == Some("_prelude") => {
                    let st = self.arg_o(a, 0);
                    self.nstate_get::<4, 5>(crate::nstep::op::CANCEL, st)
                        .is_some_and(|(_, [op, act, ..])| {
                            op == u64::from(crate::nstep::op::CANCEL) && act == 0
                        })
                }
                _ => false,
            };
        self.oom_retry_if(pure, u64::MAX)
    }

    /// [`Vm::oom_retry`] for native `n` whose hand-off to its prelude twin
    /// was refused room, before the twin ran. `str`, `int` and `float`
    /// are left out of `oom_retry` for the user code (`__str__`,
    /// `__int__`) their twins run; none ran, so they run again too.
    pub(crate) fn oom_retry_hand_off(&mut self, n: &crate::builtins::Native, a: &CallArgs) -> bool {
        if n.owner.is_none() && n.module().is_none() && matches!(n.name(), "str" | "int" | "float")
        {
            return self.oom_retry_if(true, u64::MAX);
        }
        self.oom_retry(n, a)
    }

    /// Whether builtin `n` changes nothing before its result is allocated,
    /// so it may run again after a collection ([`Vm::oom_retry`]).
    #[cfg_attr(mm_shipped, optimize(size))]
    fn native_pure(n: &crate::builtins::Native) -> bool {
        match n.owner {
            Some(T::str | T::bytes | T::int | T::float | T::tuple | T::frozenset) => true,
            // Methods of mutable types that only read: they build their
            // result before anything changes.
            Some(T::list | T::dict | T::set) if n.name() == "copy" => true,
            // A list grows into a new buffer before it changes
            // (`Vm::list_grow`); a set takes an element out again when its
            // table does not grow (`set_unput`). The outgrown tables of a
            // set or list built an item at a time are garbage only a
            // collection frees: beside 20 MB live, 3M `s.add(x)` raised
            // at 256 MiB [M, reviewer].
            Some(T::list) if n.name() == "append" => true,
            Some(T::set) if n.name() == "add" => true,
            Some(T::dict) => n.name() == "fromkeys",
            // The asyncio natives that run no user code and change nothing
            // before what they allocate (an awaitable, a waiters tuple, a
            // name, a list) or reserve (run-queue room: a loop future's
            // settle and any awaitable's cancel reserve that of everything
            // they will queue first, `Vm::settle_pending`,
            // `Vm::cancel_tree`), so a guest that freed memory can sleep,
            // make a future, queue a callback and settle again (the start
            // rule's "free memory and await again"). Not `create_task`,
            // `gather`, `_mm.aio_spawn_internal`, `_mm.aio_first`,
            // `current_task`, `_mm.aio_unretrieved` or `_mm.aio_main_end`:
            // each takes a task number or slot, queues, registers or takes
            // something before an allocation that can fail. Not `result()`
            // or `exception()` either: they raise the future's own
            // exception, which may be a `MemoryError` that no collection
            // changes.
            Some(T::Future | T::Task | T::GatheringFuture) if n.name() == "cancel" => true,
            // `set_exception` only hands off to its prelude twin, whose
            // unit, loaded on first use, is taken out again when it does
            // not fit (`Vm::load_in`).
            Some(T::Future) => matches!(n.name(), "set_result" | "set_exception"),
            Some(T::Task) => matches!(n.name(), "get_name" | "set_name"),
            None if n.module() == Some("_mm") => matches!(
                n.name(),
                "aio_set"
                    | "aio_set_exc"
                    | "aio_future"
                    | "aio_stop"
                    | "aio_all_tasks"
                    | "aio_tasks"
                    | "aio_name_set"
            ),
            None if n.module() == Some("asyncio") => n.name() == "sleep",
            Some(T::set) => matches!(
                n.name(),
                "union" | "intersection" | "difference" | "symmetric_difference"
            ),
            // The prelude twins' inserts of a key known absent, with its
            // hash (a comprehension or `set(xs)` over user `__hash__`
            // keys): a table grows before the entry is written, or the
            // entry is taken out again (`set_unput`), and nothing compares.
            // What a repr's twin (`_repr_of`) reads with builds only its
            // result: its walk (`_walk_repr`) gives `None` on a user
            // `__repr__`, which runs through `repr`.
            None if n.module() == Some("_prelude") => matches!(
                n.name(),
                "_set_insert" | "_dict_insert" | "_walk_repr" | "_type_name" | "_dict_at"
            ),
            // `repr`, `ascii` and `format` (a format's twin `_op_fmt` calls
            // them) build only their result: a user `__repr__`, `__str__`
            // or `__format__` anywhere in the value runs in a prelude twin.
            // So do `iter` (a user `__iter__` runs as a request) and `id`.
            None if n.module().is_none()
                && matches!(n.name(), "repr" | "ascii" | "format" | "iter" | "id") =>
            {
                true
            }
            // The constructors that copy their argument.
            None => {
                n.module().is_none()
                    && matches!(
                        n.name(),
                        "list" | "tuple" | "set" | "frozenset" | "dict" | "bytes" | "bytearray"
                    )
            }
            _ => false,
        }
    }

    /// An instruction the dispatch loop ran natively raised `MemoryError`
    /// straight from its native (a binary operator, `Vm::op_binop`;
    /// `SET_ITEM`, `Vm::op_setitem`; `BUILD_STRING`, `LIST_TO_TUPLE`,
    /// `UNPACK_EX`, `LIST_EXTEND` and `CALL_EX`, [`Vm::oom_retry_fault`]):
    /// as [`Vm::oom_retry`], it runs again
    /// once a collection has ended, unless it may have changed its left
    /// operand `a` before failing (`+=` and `|=` on a list, dict or set;
    /// `Value::NONE` for the others). A bytearray grows into a new block
    /// before it changes, so `ba += x` runs again: its old growth blocks
    /// were garbage a collection frees. User code never ran inside the
    /// failed native: a dunder runs as a request, not as an error. The
    /// hooks sit outside the dispatch loop's arms, which stay unchanged.
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn oom_retry_op(&mut self, a: Value, inplace: bool) {
        // A native handing the operation to its prelude twin (`slow`)
        // raised nothing: `exc` is stale.
        if self.exec.slow {
            return;
        }
        // A builtin-type subclass's instance changes its backing object.
        let a = self.unbx_hot(a);
        // A list's `+=` and `*=` build or grow its buffer before they
        // change it; a dict's or set's `|=` adds an item at a time.
        let changed = inplace && (a.is_obj_kind(ty::DICT as u8) || a.is_obj_kind(ty::SET as u8));
        self.oom_retry_if(!changed, u64::MAX);
    }

    /// A fault the dispatch loop reports where the heap's `MemoryError`
    /// (`memory_error`: a block that did not fit, or a size
    /// `Heap::would_fit` refused, `Vm::err`) came from an instruction
    /// whose native changed nothing before its block did not fit, and no
    /// user code ran: [`Vm::oom_retry_op`] for it. `BUILD_STRING` (an
    /// f-string's join of its pieces, all str already); the displays and
    /// makers that only allocate their result (`BUILD_LIST`, `BUILD_TUPLE`,
    /// `BUILD_SET`, `BUILD_DICT`, `BUILD_SLICE`, `MAKE_FUNCTION`,
    /// `MAKE_CELL`) and a `CALL` that does ([`Vm::call_only_allocates`]):
    /// what an `except MemoryError` handler runs after dropping its data,
    /// in straight-line code no safepoint collects for; `LIST_TO_TUPLE` (a
    /// starred tuple display's tuple of its list); `UNPACK_EX` from a list or tuple (a
    /// starred target's list, written to its registers only once it
    /// exists); `LIST_EXTEND` from a list or tuple (the list grows once,
    /// to its final length, before any item is written); and a `CALL`,
    /// `CALL_METHOD`, `CALL_KW`, `CALL_METHOD_KW` or `CALL_EX` of a Python
    /// function or a method bound to one, or an `async with` exit of a
    /// coroutine function (its arguments are bound and its frame entered,
    /// or its generator or coroutine made, before any of its code runs,
    /// so the function has not started). An
    /// iterator either may have drained is not retried, nor a call of
    /// anything else, which may have run code or changed its arguments.
    /// Read from the faulting frame, where `st.pc` and `st.acc` are still
    /// the instruction's, so the dispatch arms stay unchanged.
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn oom_retry_fault(&mut self, st: &State) -> bool {
        use mm_compile::bytecode::{op, operand};
        let seq = |v: Value| v.is_obj_kind(ty::LIST as u8) || v.is_obj_kind(ty::TUPLE as u8);
        let Some(bc) = self
            .code
            .codes
            .get(st.ci as usize)
            .filter(|_| st.ci != self.exec.tramp)
            .map(|c| &c.code.bytecode)
        else {
            return false;
        };
        let rerun = match bc.get(st.pc).copied().map(crate::interp::op_of) {
            // A list grows into a new buffer before it changes
            // (`Vm::list_grow`); a comprehension's set or dict takes the
            // entry out again, or writes nothing, when its table does not
            // grow (`set_unput`, `Vm::dict_resize`), and a user `__hash__`
            // or `__eq__` runs in the prelude twin, whose insert retries as
            // a call. A format builds only its result natively: a user
            // `__repr__`, `__str__` or `__format__` anywhere in the value
            // hands the whole format to the prelude twin (`_op_fmt`), a
            // long repr under fuel too, so a failure here ran none.
            //
            // A display reads its registers and writes `acc` only once its
            // object exists; a set's or dict's keys with a user `__hash__`
            // or `__eq__` go to the prelude twin without raising here, so
            // a failure in the instruction ran none, and the object it
            // filled part way is garbage. `MAKE_FUNCTION` and `MAKE_CELL`
            // allocate one object from their registers (`MAKE_CELL` writes
            // its register last).
            Some(
                op::BUILD_STRING
                | op::BUILD_LIST
                | op::BUILD_TUPLE
                | op::BUILD_SET
                | op::BUILD_DICT
                | op::BUILD_SLICE
                | op::MAKE_FUNCTION
                | op::MAKE_CELL
                | op::LIST_TO_TUPLE
                | op::LIST_APPEND
                | op::SET_ADD
                | op::DICT_INSERT
                | op::FORMAT
                | op::FORMAT_SPEC,
            ) => true,
            // A call's keyword (mode 2): a failed insert wrote nothing. A
            // `**` spread of a dict (mode 1) took out the keys it put in
            // (`Vm::kwargs_unput`). A merge (mode 0) waits for its
            // collection in the bulk update itself (`bulk_defer`).
            Some(op::DICT_UPDATE) => match operand(bc, st.pc, 1) {
                2 => true,
                1 => st.acc.is_obj_kind(ty::DICT as u8),
                _ => false,
            },
            Some(op::UNPACK_EX) => seq(st.acc),
            // A list's or tuple's iterator too: its items are copied before
            // it ends (`Vm::seq_items_left`), or `collect` marks what it
            // took (`oom_rerun`).
            Some(op::LIST_EXTEND) => self.seq_items_left(st.acc).is_some(),
            // A call of a Python function, or of a method bound to one,
            // binds its arguments and enters its frame (or makes its
            // generator or coroutine) before any of its code runs, and
            // goes on in its frame once entered: a failure at the call
            // ran none. It has no continuation, so no failure after the
            // callee returns is reported here.
            // A `CALL_METHOD` of a builtin grows the stack past this
            // frame's registers and 64 slots before the builtin starts
            // (the dispatch loop's builtin call), so with a stack still
            // shorter it did not start. Other calls of a builtin grow it
            // in `Vm::call_value`, which asks for the rerun itself.
            Some(o @ (op::CALL_METHOD | op::CALL_KW | op::CALL_METHOD_KW)) => self
                .exec
                .stack
                .get(st.base + operand(bc, st.pc, 0))
                .is_some_and(|&f| {
                    self.python_fn_of(f).is_some()
                        || (o == op::CALL_METHOD
                            && f.as_native().is_some()
                            && self.exec.stack.len()
                                < st.base
                                    + self.code.codes[st.ci as usize].code.nregs as usize
                                    + 64)
                }),
            // An `async with` exit (b 2 and 3) of a coroutine function
            // only makes its coroutine, an awaitable its check passes
            // (`check::AEXIT`). A plain exit's frame runs, and a failure
            // in its continuation is reported here after it returned.
            Some(op::WITH_EXIT) => {
                operand(bc, st.pc, 1) >= 2
                    && self
                        .exec
                        .stack
                        .get(st.base + operand(bc, st.pc, 0))
                        .and_then(|&f| self.python_fn_of(f))
                        .and_then(|f| {
                            let cidx = self.raw(f.as_obj()?, fn_slot::CODE);
                            self.code.codes.get(usize::try_from(cidx).ok()?)
                        })
                        .is_some_and(|c| c.code.is_coroutine)
            }
            // A builtin type called as a constructor that copies its
            // argument (`list(l)`, `dict(x, **kw)`); a builtin called
            // directly retries in `call_native`, one called through `*` or
            // `**` here (`max(*a)` retries when its arguments do not fit,
            // `Vm::oom_retry_expansion`). A plain `CALL` that only
            // allocates its result too (`Vm::call_only_allocates`). A call
            // of a Python function or of a method bound to one, as
            // `CALL_METHOD` above.
            Some(o @ (op::CALL | op::CALL_EX)) => {
                let at = st.base + operand(bc, st.pc, 0);
                let f = self.exec.stack.get(at).copied().unwrap_or(Value::NONE);
                let args = (at + 2)..(at + 2 + operand(bc, st.pc, 1));
                let builtin = if o == op::CALL_EX && f.is_obj_kind(ty::BOUND as u8) {
                    self.vslot(f, 1).as_native()
                } else if o == op::CALL_EX {
                    f.as_native()
                } else {
                    None
                };
                self.python_fn_of(f).is_some()
                    || builtin
                        .or_else(|| self.type_of_typeobj(f).and_then(|t| self.ctor_of(t)))
                        .and_then(crate::native)
                        .is_some_and(Self::native_pure)
                    || (o == op::CALL
                        && (self.call_only_allocates(f, args)
                            || (self.gc.hand_off_refused == self.op_stamp()
                                && self.type_of_typeobj(f).is_some())))
            }
            // A subscript read of a builtin container builds only its
            // result (a slice); a user `__getitem__` runs as a request.
            Some(op::GET_ITEM) => self
                .exec
                .stack
                .get(st.base + operand(bc, st.pc, 0))
                .is_some_and(|&o| self.user_class(o).is_none() && !Self::is_class(o)),
            _ => false,
        };
        if !rerun {
            return false;
        }
        // The caller waits for the collection itself.
        let retry = self.oom_retry_if(true, Self::op_at(st));
        self.gc.oom_wait = false;
        retry
    }

    /// The Python function a call of `f` runs: `f`, or the function a
    /// bound method `f` binds.
    fn python_fn_of(&self, f: Value) -> Option<Value> {
        let f = if f.is_obj_kind(ty::METHOD as u8) {
            self.vslot(f, 1)
        } else {
            f
        };
        f.is_obj_kind(ty::FUNC as u8).then_some(f)
    }

    /// A builtin scalar: an int, float, bool, `None`, str, bytes or
    /// bytearray, which `str`, `int` and `float` convert natively.
    #[inline(never)]
    pub(crate) fn plain_scalar(v: Value) -> bool {
        v.is_int()
            || v.as_float().is_some()
            || [Value::NONE, Value::TRUE, Value::FALSE].contains(&v)
            || Self::is_str(v)
            || Self::is_heap_int(v)
            || Self::is_bytes_like(v)
    }

    /// Whether a plain `CALL` of `f` with the arguments at stack indexes
    /// `args` does nothing but allocate what it returns, so one refused
    /// for room ran no user code and changed nothing
    /// ([`Vm::oom_retry_fault`]):
    /// - a builtin exception type (`ValueError('x')`): its arguments' tuple
    ///   and the exception;
    /// - `str`, `int` or `float` of builtin scalars (int, float, bool,
    ///   None, str, bytes, bytearray), which convert natively: any other
    ///   argument may run a user `__str__`, `__int__` or `__repr__`, whose
    ///   result is checked back at this instruction, where a failure
    ///   would run it a second time; and `str` of a builtin exception
    ///   whose text comes from such scalars only ([`Vm::exc_str_plain`]);
    /// - a user class with no `__init__` or `__new__` of its own or
    ///   inherited, no metaclass and no builtin base other than an
    ///   exception: `Vm::call_class` allocates the instance and returns
    ///   it. With an `__init__`, a failure after it returned is reported
    ///   at this instruction too, so such a class is not retried.
    fn call_only_allocates(&self, f: Value, args: core::ops::Range<usize>) -> bool {
        use crate::class::f as flag;
        if let Some(cr) = f.as_obj().filter(|_| Self::is_class(f)) {
            let base = self.class_base_t(f);
            return self.meta_of(f).is_none()
                && self.raw(cr, crate::class::cls::FLAGS) & (flag::INIT | flag::NEW) == 0
                && base != T::type_
                && !Self::is_bx_type(base);
        }
        match self.type_of_typeobj(f) {
            Some(t) if t.is_exception() => true,
            Some(t @ (T::str | T::int | T::float)) => self.exec.stack.get(args).is_some_and(|a| {
                a.iter()
                    .all(|&v| Self::plain_scalar(v) || (t == T::str && self.exc_str_plain(v)))
            }),
            _ => false,
        }
    }

    /// A `CALL_EX` at `pc` of a callee other than a Python function did not
    /// fit its arguments (the stack they are laid out on, or the tuple of
    /// keyword names), or a `CALL` of a builtin, of a method bound to one
    /// or of a builtin type did not fit the stack the builtin runs on
    /// (`Vm::call_value`): nothing ran and nothing changed, so it runs again
    /// once a collection has ended, as [`Vm::oom_retry_fault`] reruns.
    /// When it is not retried (its rerun did not fit either), the refused
    /// size is taken too: the fault exit asks again for a callee that
    /// changes nothing, and with the mark already consumed it would retry
    /// the call for ever instead of raising.
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn oom_retry_expansion(&mut self, st: &State, pc: usize) -> Raised {
        if st.ci != self.exec.tramp
            && !self.oom_retry_if(true, (u64::from(st.ci) << 32) | pc as u64)
        {
            let _ = self.heap.refuse(u64::MAX);
        }
        Raised
    }

    /// A chunked step's new table did not fit (`MemoryError` pending) where
    /// the step can leave it for its next step. Garbage may hold the room
    /// (a value dropped during an incremental mark survives it, and
    /// dropping one allocates nothing), so the error is dropped, the guest
    /// waits for a full collection at the safepoint before that step (held,
    /// as for a retry: no guest code or fuel between its steps), and the
    /// next step allocates again; true. The step keeps that it has waited
    /// in its own state (`set::WAITED`, in the image), so a failure again
    /// before the table is allocated stands, also after a restore. Not a
    /// count of bytes allocated since the collection: a table's first half
    /// that fit, dropped when its second did not, counted as progress, and
    /// a step at the limit collected for ever.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn oom_defer(&mut self) -> bool {
        if self.exc_type(self.exec.exc) != T::MemoryError || !self.room_may_help() {
            return false;
        }
        self.exec.exc = Value::NONE;
        self.guest_collection(GuestGc::Retry);
        self.gc.oom_defer_at = self.gc.gc_wait;
        true
    }

    /// Whether the `MemoryError` pending came from the heap refusing a
    /// request no larger than the memory limit, which a collection may make
    /// room for: one larger, or a size cap refused before the heap was
    /// asked (`list(range(10**9))`), raises at once, without a collection
    /// or its charge.
    pub(crate) fn room_may_help(&self) -> bool {
        let refused = self.heap.peek_refused();
        refused != 0 && refused <= self.heap.memory_limit()
    }

    /// Whether a step deferred its new table ([`Vm::oom_defer`]) and the
    /// collection it waits for has not ended: the step ends. The wait ends
    /// as the guest's does (`Vm::gc_held`), also when that collection's
    /// count is not reached: a result's collection asked for during a mark
    /// waits for the next count but one (`Vm::collect_in_steps`), and the
    /// retry abandons that mark, so one collection ends the wait. Compared
    /// by count alone, the step deferred for ever with nothing left to
    /// collect [M, reviewer: 565M units, heap unchanged].
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn oom_deferred(&self) -> bool {
        self.gc.oom_defer_at > self.heap.stats().collections && self.gc_held()
    }

    /// What an operation pays for a full collection it asks for out of
    /// turn ([`Vm::guest_collection`]): a unit
    /// per 64 bytes of the memory limit, at most [`RETRY_CHARGE`].
    pub(crate) fn collection_charge(&self) -> u64 {
        (self.heap.memory_limit() / 64).min(RETRY_CHARGE)
    }

    /// The one way guest code causes a collection out of the heap's own
    /// trigger: [`Vm::request_gc`] and [`Vm::collect_in_steps`] are private
    /// to this module, so no other path can ask for one uncharged. Each
    /// collection it starts is charged [`Vm::collection_charge`] at once,
    /// in the instruction that asks (deterministic across parks, snapshots
    /// and restores: `gc_pending` and `gc_wait` are in the image); a
    /// request that joins one already asked for pays nothing. A retry after
    /// `MemoryError` restarts any collection in progress (garbage is made by
    /// dropping references, which allocates nothing, so no count says a
    /// collection cannot help) and always pays. A large result's charge is
    /// topped up, not added, and only by the request that starts a wait.
    /// The engine's own collections (a cell's start at the wall, a cell's
    /// end, code reclamation, a compile refused for room, a snapshot's)
    /// call the heap directly and are not charged.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn guest_collection(&mut self, why: GuestGc) {
        match why {
            GuestGc::Refused(false) => {}
            GuestGc::Refused(true) => {
                if !self.gc.gc_pending {
                    self.burn(self.collection_charge());
                }
                self.request_gc();
            }
            GuestGc::Retry => {
                self.heap.take_refused();
                self.burn(self.collection_charge());
                self.heap.restart_collection();
                self.gc.gc_release = true;
                self.collect_in_steps(false);
            }
            GuestGc::Result(paid) => {
                if self.gc.gc_wait <= self.heap.stats().collections
                    && self.heap.allocated_since_own_gc() < self.heap.memory_limit() / 64
                {
                    self.burn(self.collection_charge().saturating_sub(paid));
                }
                self.collect_in_steps(false);
            }
            GuestGc::Collect => {
                self.burn(self.collection_charge());
                self.gc.gc_release = true;
                self.collect_in_steps(true);
            }
        }
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn oom_retry_if(&mut self, pure: bool, at: u64) -> bool {
        self.fresh_consumed();
        // A retry of unknown instruction (`at` is `u64::MAX`: a binary
        // operator, `SET_ITEM`, a builtin called directly) is the rerun of
        // such a mark only: one failing in the same tick as an earlier
        // instruction's successful rerun (a slice, a spread), whose mark
        // names that instruction, is a first failure.
        let rerun = core::mem::replace(&mut self.gc.oom_rerun, u64::MAX) == self.op_stamp()
            && [u64::MAX, at].contains(&self.gc.oom_rerun_at);
        let retry = !rerun
            && pure
            && self.exc_type(self.exec.exc) == T::MemoryError
            && self.room_may_help()
            && self.exec.consumed.is_empty()
            && self.exec.partial.is_none();
        if retry {
            self.guest_collection(GuestGc::Retry);
            self.gc.oom_wait = true;
            self.gc.oom_rerun_at = at;
        } else if rerun && self.exc_type(self.exec.exc) == T::MemoryError {
            // The rerun after its collection failed too: final, so its raise
            // asks for no second collection (as an expansion's, a start's).
            let _ = self.heap.refuse(u64::MAX);
        }
        retry
    }

    /// Clears a requested collection, giving back the ticks it set aside.
    pub(crate) fn gc_requested_done(&mut self) {
        self.gc.gc_pending = false;
        self.limits.ticks += self.limits.tick_spare;
        self.limits.tick_spare = 0;
    }

    /// The flag that parks the running cell at its next safepoint
    /// ([`ParkReason::Requested`]); any thread may set it. The engine
    /// clears it when it parks.
    #[must_use]
    pub fn park_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.host.park)
    }

    /// Sets the callback polled at safepoints and mid-native step boundaries
    /// to check whether the host has requested a park (`None`: only
    /// [`Vm::park_flag`] is checked). Not saved in snapshots.
    pub fn set_park_poll(&mut self, poll: Option<ParkPoll>) {
        self.host.park_poll = poll;
    }

    /// Whether a park request has already been latched on [`Vm::park_flag`].
    #[inline]
    #[doc(hidden)]
    #[must_use]
    pub fn park_requested(&self) -> bool {
        self.host.park.load(core::sync::atomic::Ordering::Relaxed)
    }

    /// Whether a host park-poll callback is installed.
    #[inline]
    #[doc(hidden)]
    #[must_use]
    pub fn has_park_poll(&self) -> bool {
        self.host.park_poll.is_some()
    }

    /// Checks whether a park has been requested via [`Vm::park_flag`] or the
    /// installed [`ParkPoll`] callback, latching the flag if the callback
    /// reports one.
    #[inline]
    #[doc(hidden)]
    #[must_use]
    pub fn poll_park(&self) -> bool {
        if self.host.park.load(core::sync::atomic::Ordering::Relaxed) {
            return true;
        }
        if self.host.park_poll.is_none() {
            return false;
        }
        self.poll_park_slow()
    }

    #[cold]
    #[inline(never)]
    fn poll_park_slow(&self) -> bool {
        if let Some(poll) = self.host.park_poll.as_ref()
            && poll()
        {
            self.host
                .park
                .store(true, core::sync::atomic::Ordering::SeqCst);
            return true;
        }
        false
    }

    /// Initial work ceiling for a chunked native step: `STEP_WORK` when no
    /// host `park_poll` callback is installed (so inner loops need zero
    /// `park_poll` checks or calls), or `1 << 14` (16,384) when one is
    /// installed so the outer loop polls `park_poll` mid-step.
    #[inline]
    #[doc(hidden)]
    #[must_use]
    pub fn step_slice_limit(&self) -> u64 {
        if self.host.park_poll.is_some() {
            1 << 14
        } else {
            crate::nstep::STEP_WORK
        }
    }

    /// Advances a chunked native step's slice ceiling after work reached
    /// `limit` (`limit < STEP_WORK`). Polls `park_poll` and returns the next
    /// slice ceiling, or `None` if the step is spent or a park was requested.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    #[must_use]
    pub fn step_next_slice(&self, done: u64, limit: u64) -> Option<u64> {
        if limit >= crate::nstep::STEP_WORK || done >= crate::nstep::STEP_WORK || self.poll_park() {
            return None;
        }
        self.host.last_park_poll.set(self.limits.work.get());
        Some(
            done.max(limit)
                .saturating_add(1 << 14)
                .min(crate::nstep::STEP_WORK),
        )
    }

    /// Like [`Vm::step_next_slice`], computing `done` from `start`.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    #[must_use]
    pub fn step_next_slice_from(&self, start: u64, limit: u64) -> Option<u64> {
        self.step_next_slice(self.limits.work.get().wrapping_sub(start), limit)
    }

    /// Mid-native step yield check: yields at `STEP_WORK` (131,072), or on a
    /// `1 << 14` (16,384) work cadence when a host `park_poll` callback is
    /// installed. Without `park_poll`, hot loops keep zero extra live registers
    /// and never enter the slow path until `STEP_WORK`.
    #[cfg_attr(
        not(target_arch = "wasm32"),
        allow(
            clippy::inline_always,
            reason = "callers are size-optimized chunked loops; out-of-line adds +1-2M Ir per step"
        )
    )]
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    #[doc(hidden)]
    pub fn step_should_yield(&self, spent: u64) -> bool {
        if spent < crate::nstep::STEP_WORK && self.host.park_poll.is_none() {
            return false;
        }
        self.step_should_yield_slow(spent)
    }

    #[cold]
    #[inline(never)]
    fn step_should_yield_slow(&self, spent: u64) -> bool {
        if spent >= crate::nstep::STEP_WORK {
            return true;
        }
        if spent < (1 << 14) {
            return false;
        }
        if self.host.park.load(core::sync::atomic::Ordering::Relaxed) {
            return true;
        }
        let now = self.limits.work.get();
        if now.wrapping_sub(self.host.last_park_poll.get()) < (1 << 14) {
            return false;
        }
        self.host.last_park_poll.set(now);
        self.poll_park_slow()
    }

    /// GC stress (testing): every safepoint checks and collects, so a value
    /// some root misses is reclaimed at the first chance. Very slow. Over
    /// 1 MiB live it collects after every 1/64 of the live
    /// bytes allocated (`Vm::stress_due`), so a case's stress work grows
    /// with what it allocates, not with its safepoints times its heap: own
    /// cases 425, 427, 463 and 466 took hours at every safepoint over a few
    /// MiB live, and the other 249 of 260 never pass 1 MiB \[M\].
    pub fn set_gc_stress(&mut self, on: bool) {
        self.gc.gc_stress = on;
        self.reset_ticks();
    }

    /// Under GC stress: does this safepoint collect? Every one while less
    /// than 1 MiB is live; over it, once 1/64 of the live bytes were
    /// allocated since the last collection, so a new object still meets a
    /// collection soon after it is made. (A literal, not a `const`: every
    /// `const` item moves the snapshot build id.)
    pub(crate) fn stress_due(&self) -> bool {
        let st = self.heap.stats();
        st.live_bytes < 1 << 20 || st.allocated_since_gc >= st.live_bytes / 64
    }

    /// Incremental GC stress (testing): a mark is always in progress,
    /// advanced a few objects at every safepoint and checked against a full
    /// mark when it ends, so a write the dirty flags miss aborts.
    pub fn set_gc_inc_stress(&mut self, on: bool) {
        self.gc.gc_inc_stress = on;
        if on {
            self.heap.set_incremental(16, 0);
            self.heap.set_incremental_verify(true);
        }
        self.reset_ticks();
    }

    /// Disables or re-enables automatic collection starts (`SessionSettings::gc_off`).
    pub fn set_gc_off(&mut self, off: bool) {
        self.gc.gc_off = off;
    }

    /// Enables or disables yielding after a collection step under a fuel limit,
    /// returning the previous setting (`Session::set_gc_yield`).
    pub fn set_gc_yield(&mut self, on: bool) -> bool {
        core::mem::replace(&mut self.gc.gc_yield, on)
    }

    /// Sets the host clock the deadline is compared with.
    pub fn set_clock(&mut self, clock: Option<Clock>) {
        self.host.clock = clock;
    }

    /// Shares decoded bundled modules through `cache` (`None`: each
    /// session decodes its own). A session behaves the same either way:
    /// a cached module is charged the workspace its decoding took.
    pub fn set_module_cache(&mut self, cache: Option<Arc<dyn ModuleCache>>) {
        self.host.module_cache = cache;
    }

    /// The cache [`Vm::set_module_cache`] set.
    #[must_use]
    pub fn module_cache(&self) -> Option<&Arc<dyn ModuleCache>> {
        self.host.module_cache.as_ref()
    }

    /// Sets the wall clock `time.time()`, `datetime.now()` and friends read
    /// (`None`: they raise `RuntimeError`). The engine has no clock of its
    /// own (docs/spec.md §10).
    pub fn set_wall_clock(&mut self, clock: Option<WallClock>) {
        self.host.wall_clock = clock;
    }

    /// Sets the local time zone (TZif data, RFC 8536; `None`: UTC) that
    /// `time.localtime`, `time.mktime` and naive `datetime` conversions
    /// read when `time` is first imported. Saved in snapshots.
    pub fn set_local_zone(&mut self, tzif: Option<Vec<u8>>) {
        self.host.local_zone = tzif;
    }

    /// Sets where `zoneinfo.ZoneInfo(key)` gets a zone's TZif data
    /// (`None`: no zones but `UTC`). Not saved in snapshots; zones already
    /// loaded are.
    pub fn set_zone_source(&mut self, source: Option<ZoneSource>) {
        self.host.zone_source = source;
    }

    /// How many times guest code read the wall clock or entropy since the
    /// VM was made or read from an image.
    #[must_use]
    pub fn outside_reads(&self) -> u64 {
        self.host.outside_reads
    }

    /// Sets the entropy source of `os.urandom`, unseeded `random` and
    /// `uuid.uuid4` (`None`: they raise `RuntimeError`).
    pub fn set_entropy(&mut self, entropy: Option<Entropy>) {
        self.host.entropy = entropy;
    }

    /// Parks with [`ParkReason::Deadline`] at the first safepoint where the
    /// clock reads at least `deadline`; one-shot (cleared when it fires).
    pub fn set_deadline(&mut self, deadline: Option<u64>) {
        self.host.deadline = deadline;
    }

    /// Starts rendering an uncaught exception for the host
    /// ([`Vm::exception_parts`], [`Vm::render_exception`]): text stops
    /// once it is longer than `cap` bytes, or once the deadline has passed
    /// during long work (a large `repr`, many chained or grouped
    /// exceptions), so the report is bounded however large the exception's
    /// values are. [`Vm::end_report`] ends it.
    pub fn begin_report(&mut self, cap: usize) {
        self.render.report_cap = cap;
        self.render.report_cut = false;
        self.render.report_steps = 0;
    }

    /// Ends [`Vm::begin_report`]: whether rendering stopped early.
    pub fn end_report(&mut self) -> bool {
        self.render.report_cap = usize::MAX;
        core::mem::take(&mut self.render.report_cut)
    }

    /// While a report renders: whether `len` bytes are past its cap or,
    /// with `long` (long work), a park was requested or the deadline has
    /// passed. Records the stop.
    #[doc(hidden)]
    pub fn report_stop(&mut self, len: usize, long: bool) -> bool {
        if self.render.report_cap == usize::MAX {
            return false;
        }
        let late = long
            && (self.poll_park()
                || matches!((self.host.deadline, self.host.clock.as_ref()), (Some(d), Some(clock)) if clock() >= d));
        if len > self.render.report_cap || late {
            self.render.report_cut = true;
        }
        self.render.report_cut
    }

    /// Writes `s` to the output callback.
    pub(crate) fn write_out(&mut self, stream: Stream, s: &str) {
        if let Some(out) = self.host.output.as_mut() {
            out(stream, s);
        }
    }

    /// Loads a compiled program into the code table; returns the index of
    /// its module body.
    pub fn load(&mut self, prog: &Program, filename: &str, source: &str) -> Result<u32, Raised> {
        self.between_cells(|vm| vm.load_in(prog, filename, source, GSLOT_USER))
    }

    /// Runs `step`, done between cells (loading a cell, starting it, a
    /// reset's fresh globals), once more after a full collection when it
    /// was refused for room the limit could hold and no cell is stopped:
    /// garbage the last cell left may be what is in the way, and with no
    /// cell running no safepoint collects it, so every later cell failed
    /// the same way. Not charged, as [`Vm::collect_now`] is not for
    /// `Session::compile`, as no collection between cells is. As
    /// `Vm::oom_retry_if`'s retries, one rerun at most, and a refusal it
    /// returns dies here: the error goes to the host, not through
    /// `Vm::unwind`, and a later cell's request past the limit must not
    /// read it and collect.
    pub(crate) fn between_cells<R>(
        &mut self,
        mut step: impl FnMut(&mut Vm) -> Result<R, Raised>,
    ) -> Result<R, Raised> {
        // A host-side refusal before the cell (a define, a compile) raised
        // nothing in it: it does not reach the step's retry or raise.
        self.heap.take_refused();
        // Read before the step: what a refused step allocates is what a
        // rerun would allocate again, so only garbage from before it counts.
        let idle = self.heap.idle();
        let r = match step(self) {
            Err(Raised)
                if !idle
                    && !self.gc.gc_off
                    && self.sched.tasks.is_empty()
                    && self.exc_type(self.exec.exc) == T::MemoryError
                    && self.room_may_help() =>
            {
                self.heap.take_refused();
                self.collect_now();
                step(self)
            }
            r => r,
        };
        if r.is_err() {
            // A step refused part way (a load's constants and names before
            // the one refused) leaves what it allocated as garbage: the next
            // start collects it (`Heap::idle`).
            self.heap.take_refused();
        }
        r
    }

    /// [`Vm::load`] for code that runs in the globals `gslot` names (engine
    /// code when not the user's).
    pub(crate) fn load_in(
        &mut self,
        prog: &Program,
        filename: &str,
        source: &str,
        gslot: u32,
    ) -> Result<u32, Raised> {
        let old_codes = self.code.codes.len();
        let old_ics = self.code.ics.len();
        let old_sources = self.code.sources.len();
        self.reserve_code(
            prog.codes
                .iter()
                .map(|c| CodeObj::load_bytes(c))
                .sum::<u64>()
                + (size_of::<Source>() + filename.len() + source.len()) as u64,
        )?;
        let loaded = (|| {
            // Exact growth keeps table capacities inside the admission estimate.
            let n_ics = prog.codes.iter().map(|c| u64::from(c.n_ics)).sum::<u64>();
            let n_ics = usize::try_from(n_ics).map_err(|_| self.err(T::MemoryError, ""))?;
            if Arc::make_mut(&mut self.code.codes)
                .try_reserve_exact(prog.codes.len())
                .is_err()
                || self.code.sources.try_reserve_exact(1).is_err()
                || self.code.ics.try_reserve_exact(n_ics).is_err()
            {
                return Err(self.err(T::MemoryError, ""));
            }
            let src = u32::try_from(self.code.sources.len()).unwrap_or(u32::MAX);
            self.code.sources.push(Source {
                name: filename.into(),
                text: source.into(),
                unit: None,
                reclaim_index: 0,
            });
            let module_base = u32::try_from(self.code.codes.len()).unwrap_or(u32::MAX);
            let mut seen =
                Interned::new(prog.codes.iter().map(|c| c.names.len() + 2).sum::<usize>());
            for code in &prog.codes {
                let mut consts = Vec::with_capacity(code.consts.len());
                for k in &code.consts {
                    let v = match k {
                        Konst::None => Value::NONE,
                        Konst::Bool(b) => Value::from_bool(*b),
                        Konst::Ellipsis => Value::ELLIPSIS,
                        Konst::Int(i) => self.new_int(*i)?,
                        Konst::Float(f) => Value::float(*f),
                        Konst::Str(s) => self.intern_hot(s)?,
                        Konst::BigInt(s) => {
                            match crate::intops::parse_int_text(s, 0, crate::intops::MAX_STR_DIGITS)
                            {
                                Ok(b) => self.new_big(&b)?,
                                Err(_) => {
                                    return Err(self.err(T::SyntaxError, "invalid integer literal"));
                                }
                            }
                        }
                        Konst::Bytes(b) => self.new_bytes(b)?,
                        Konst::Native(offset) => {
                            let range = crate::builtins::PRIVATE_NATIVE_RANGE;
                            let i = range.start + u32::from(*offset);
                            if gslot == GSLOT_USER || i >= range.end {
                                return Err(
                                    self.err(T::SystemError, "invalid private native constant")
                                );
                            }
                            Value::native(i)
                        }
                        Konst::Names(ns) => {
                            let mut items = Vec::with_capacity(ns.len());
                            for n in ns {
                                items.push(self.intern_hot(n)?);
                            }
                            self.alloc_tuple_hot(&items)?
                        }
                    };
                    consts.push(v);
                }
                let mut names = Vec::with_capacity(code.names.len());
                for n in &code.names {
                    names.push(self.intern_shared(&mut seen, n)?);
                }
                // A module body is never made into a function by a load, and
                // its name would be the one object a load at a full heap
                // allocates for a cell with no new name (`del xs`): its
                // `<module>` went with the last code that held it, and a
                // refused load left the session stuck. Interned when
                // needed (`Vm::new_function`).
                let (name, qualname) = if &*code.name == "<module>" {
                    (Value::NONE, Value::NONE)
                } else {
                    (
                        self.intern_shared(&mut seen, &code.name)?,
                        self.intern_shared(&mut seen, &code.qualname)?,
                    )
                };
                let ic_base = u32::try_from(self.code.ics.len()).unwrap_or(u32::MAX);
                self.code
                    .ics
                    .extend(core::iter::repeat_n(Ic::Empty, code.n_ics as usize));
                Arc::make_mut(&mut self.code.codes).push(Arc::new(CodeObj {
                    code: code.clone(),
                    consts,
                    names,
                    name,
                    qualname,
                    ic_base,
                    module_base,
                    source: src,
                    prelude: gslot != GSLOT_USER,
                    gslot,
                    reclaim_live: false,
                    reclaim_index: 0,
                }));
            }
            Ok(module_base + prog.entry)
        })();
        if loaded.is_err() {
            self.code.code_sums = (0, 0, 0);
            Arc::make_mut(&mut self.code.codes).truncate(old_codes);
            self.code.ics.truncate(old_ics);
            self.code.sources.truncate(old_sources);
            Arc::make_mut(&mut self.code.codes).shrink_to_fit();
            self.code.ics.shrink_to_fit();
            self.code.sources.shrink_to_fit();
        }
        self.reserve_code(0)?;
        loaded
    }

    /// The one-instruction code (`RETURN`) that continuation frames run.
    fn add_trampoline(&mut self) -> u32 {
        let ci = u32::try_from(self.code.codes.len()).unwrap_or(0);
        let ic_base = u32::try_from(self.code.ics.len()).unwrap_or(0);
        Arc::make_mut(&mut self.code.codes).push(Arc::new(CodeObj::trampoline(ci, ic_base)));
        ci
    }

    /// The prelude function `name`.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn prelude_fn(&mut self, name: &str) -> Result<Value, Raised> {
        let k = self.intern(name)?;
        match self.prelude_get(k)? {
            Some(f) => Ok(f),
            None => Err(self.err(
                T::SystemError,
                &alloc::format!("micro-monty: prelude function {name} is not loaded"),
            )),
        }
    }

    /// Leaves a request to call prelude function `name` with `args` and
    /// finish with `cont`; returns `UNDEFINED` (the request marker).
    #[cold]
    #[doc(hidden)]
    pub fn prelude_request(
        &mut self,
        name: &str,
        args: Vec<Value>,
        cont: crate::cont::Cont,
    ) -> Result<Value, Raised> {
        let func = self.prelude_fn(name)?;
        Ok(self.request_call(func, args, cont))
    }

    /// Requests a call of `func` with `args`, as [`Vm::prelude_request`].
    #[doc(hidden)]
    pub fn request_call(
        &mut self,
        func: Value,
        args: Vec<Value>,
        cont: crate::cont::Cont,
    ) -> Value {
        self.exec.request = Some(Request::Call {
            func,
            args: args.into(),
            kw: Value::NONE,
            cont,
            outer: crate::cont::Cont::None,
        });
        Value::UNDEFINED
    }

    /// Marks the pending failure as "needs Python code": the caller hands
    /// the whole operation to its prelude twin. If nothing does, the
    /// exception left pending says so.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn need_py(&mut self) -> Raised {
        let _ = self.err(
            T::SystemError,
            "micro-monty: this operation needs Python code here",
        );
        self.exec.slow = true;
        Raised
    }

    /// A str-keyed dict lookup that never raises (`None` if absent or `d`
    /// is not a dict).
    #[doc(hidden)]
    pub fn dict_get_str(&self, d: Value, k: Value) -> Option<Value> {
        if !d.is_obj_kind(ty::DICT as u8) {
            return None;
        }
        self.dict_lookup_str(d, k)
    }

    // ----------------------------------------------------------- errors

    /// [`Vm::hx`] with its error path inline, for the functions the
    /// dispatch loop inlines or calls (`tests/hot_accessors.rs`).
    pub(crate) fn hx_hot<X>(&mut self, r: Result<X, mm_core::Error>) -> Result<X, Raised> {
        match r {
            Ok(x) => Ok(x),
            Err(mm_core::Error::OutOfMemory) => {
                self.exec.exc = self.exec.memory_error;
                Err(Raised)
            }
            Err(_) => Err(self.err(
                T::SystemError,
                "micro-monty internal error: bad heap access",
            )),
        }
    }

    /// Raises `t(msg)`; returns the marker to propagate. A `MemoryError`
    /// with no message (a size the heap refused before allocating,
    /// `Heap::would_fit`, or one past a cap) is the heap's own
    /// `memory_error`, as for a block that did not fit: the dispatch loop
    /// retries those the heap refused alike (a new one was never retried,
    /// and `list(range(8_000_000))` beside garbage raised [M, reviewer]),
    /// and each is raised as a fresh `MemoryError()` with empty args, as
    /// CPython's (`Vm::raise_no_memory`).
    #[doc(hidden)]
    pub fn err(&mut self, t: T, msg: &str) -> Raised {
        if t == T::MemoryError && msg.is_empty() {
            self.exec.exc = self.exec.memory_error;
            return Raised;
        }
        let tv = self.code.types[t as usize];
        let exc = (|| {
            let m = self.new_str(msg)?;
            let args = self.alloc_tuple_hot(&[m])?;
            self.alloc_exc(tv, args)
        })();
        self.exec.exc = match exc {
            Ok(e) => e,
            Err(Raised) => self.exec.memory_error,
        };
        Raised
    }

    /// Raises `t(arg)` with a non-string argument (`KeyError(key)`).
    #[doc(hidden)]
    pub fn err_value(&mut self, t: T, arg: Value) -> Raised {
        let tv = self.code.types[t as usize];
        let exc = (|| {
            let args = self.alloc_tuple_hot(&[arg])?;
            self.alloc_exc(tv, args)
        })();
        self.exec.exc = match exc {
            Ok(e) => e,
            Err(Raised) => self.exec.memory_error,
        };
        Raised
    }

    /// The pending or uncaught exception.
    #[must_use]
    pub fn exception(&self) -> Value {
        self.exec.exc
    }

    /// `repr(v)` cut to at most `limit` bytes, and whether it was cut; on
    /// failure the exception is pending.
    pub fn repr_capped_of(&mut self, v: Value, limit: usize) -> Result<(String, bool), Raised> {
        let mut out = self.repr_capped(v, limit)?;
        let cut = out.len() > limit;
        let mut end = limit.min(out.len());
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.text.truncate(end);
        if out.text.capacity() > limit {
            out.text.shrink_to_fit();
        }
        Ok((out.text, cut))
    }

    /// While set, native `repr` and `str` (not Python code, which keeps
    /// CPython's `ValueError`) render an int past 14,284 bits as
    /// `<int with N bits>` instead of its digits. For an embedder's
    /// presentation of a completion value; never on while guest code runs.
    pub fn set_int_bits_text(&mut self, on: bool) {
        self.render.int_bits_text = on;
    }

    /// Whether the next cell's completion value needs its `repr`/`str`:
    /// user `__repr__`/`__str__` then run before the cell ends.
    pub fn set_want_completion_text(&mut self, want: bool) {
        self.render.want_text = want;
        self.render.completion_text = None;
    }

    /// The `(repr, str)` of the last completion value, when user code
    /// computed them.
    pub fn take_completion_text(&mut self) -> Option<(String, String)> {
        self.take_completion_text_capped(usize::MAX)
            .map(|((r, _), (s, _))| (r, s))
    }

    /// `type(v).__name__`.
    #[must_use]
    pub fn type_name_of(&self, v: Value) -> &str {
        self.type_name(v)
    }

    pub(crate) fn alloc_exc(&mut self, typ: Value, args: Value) -> Result<Value, Raised> {
        let r = {
            let res = self.heap.alloc_init(
                ty::EXC,
                0,
                &[
                    typ,
                    args,
                    Value::NONE,
                    Value::NONE,
                    Value::NONE,
                    Value::NONE,
                    Value::NONE,
                    Value::NONE,
                ],
                &[0],
            );
            self.hx_hot(res)
        }?;
        Ok(Value::from_ref(r, ty::EXC as u8))
    }

    // ------------------------------------------------------ slot access

    // Each accessor comes in two forms. The plain name is out of line:
    // one call instead of the inlined object validation at every site
    // saves about 90 KB of `hello.wasm` over inlining them all [M], and it
    // is what new code gets. The `_hot` form is inline, for the functions
    // the dispatch loop (`dispatch`, `dispatch_rare`, `execute`) inlines or
    // calls and the natives with a measurable share of some bench program's
    // instructions; `tests/hot_accessors.rs` keeps it to the functions
    // listed in `tests/hot_accessors.txt`. A function that shrinks may be
    // inlined into dispatch, and any change to what dispatch inlines moves
    // its register allocation, and with it the hot loop's instruction
    // count by several percent (fib +8.7% with every accessor out of line
    // [M]).

    /// Value slot `i` of `r` (`UNDEFINED` if out of range).
    #[inline(never)]
    #[doc(hidden)]
    pub fn slot(&self, r: Ref, i: u32) -> Value {
        self.heap.get(r, i).unwrap_or(Value::UNDEFINED)
    }

    /// Value slot `i` of the object `v` refers to.
    #[inline(never)]
    #[doc(hidden)]
    pub fn vslot(&self, v: Value, i: u32) -> Value {
        match v.as_obj() {
            Some(r) => self.heap.get(r, i).unwrap_or(Value::UNDEFINED),
            None => Value::UNDEFINED,
        }
    }

    /// Raw slot `i` of `r` (0 if out of range).
    #[inline(never)]
    #[doc(hidden)]
    pub fn raw(&self, r: Ref, i: u32) -> u64 {
        self.heap.get_raw(r, i).unwrap_or(0)
    }

    /// Sets value slot `i` of `r`; nothing if out of range.
    #[inline(never)]
    #[doc(hidden)]
    pub fn set_slot(&mut self, r: Ref, i: u32, v: Value) {
        let _ = self.heap.set(r, i, v);
    }

    /// Sets raw slot `i` of `r`; nothing if out of range.
    #[inline(never)]
    pub(crate) fn set_raw(&mut self, r: Ref, i: u32, w: u64) {
        let _ = self.heap.set_raw(r, i, w);
    }

    /// The text of a `str` value (empty for non-strings).
    #[inline(never)]
    #[doc(hidden)]
    pub fn str_ref(&self, v: Value) -> &str {
        v.as_str_ref()
            .and_then(|r| self.heap.as_str(r).ok())
            .unwrap_or("")
    }

    /// Maps a heap error to a pending `MemoryError` or `SystemError`, with
    /// the error path out of line.
    #[inline]
    #[doc(hidden)]
    pub fn hx<X>(&mut self, r: Result<X, mm_core::Error>) -> Result<X, Raised> {
        match r {
            Ok(x) => Ok(x),
            Err(e) => Err(self.hx_err(e)),
        }
    }

    #[inline(never)]
    fn hx_err(&mut self, e: mm_core::Error) -> Raised {
        if e == mm_core::Error::OutOfMemory {
            self.exec.exc = self.exec.memory_error;
            return Raised;
        }
        self.err(
            T::SystemError,
            "micro-monty internal error: bad heap access",
        )
    }

    /// [`Vm::slot`], inline.
    #[inline]
    pub(crate) fn slot_hot(&self, r: Ref, i: u32) -> Value {
        self.heap.get(r, i).unwrap_or(Value::UNDEFINED)
    }

    /// [`Vm::vslot`], inline.
    #[inline]
    pub(crate) fn vslot_hot(&self, v: Value, i: u32) -> Value {
        match v.as_obj() {
            Some(r) => self.heap.get(r, i).unwrap_or(Value::UNDEFINED),
            None => Value::UNDEFINED,
        }
    }

    /// [`Vm::raw`], inline.
    #[inline]
    pub(crate) fn raw_hot(&self, r: Ref, i: u32) -> u64 {
        self.heap.get_raw(r, i).unwrap_or(0)
    }

    /// [`Vm::set_slot`], inline.
    #[inline]
    pub(crate) fn set_slot_hot(&mut self, r: Ref, i: u32, v: Value) {
        let _ = self.heap.set(r, i, v);
    }

    /// [`Vm::set_raw`], inline.
    #[inline]
    pub(crate) fn set_raw_hot(&mut self, r: Ref, i: u32, w: u64) {
        let _ = self.heap.set_raw(r, i, w);
    }

    /// [`Vm::int_of`] with everything past a small int out of line.
    #[inline]
    #[doc(hidden)]
    pub fn int_of_o(&self, v: Value) -> Option<i64> {
        if let Some(i) = v.as_int() {
            return Some(i);
        }
        self.int_of_slow(v)
    }

    #[inline(never)]
    fn int_of_slow(&self, v: Value) -> Option<i64> {
        self.int_of(v)
    }

    /// [`Vm::obj_len_hot`], out of line (`tests/hot_accessors.rs`).
    #[inline(never)]
    #[doc(hidden)]
    pub fn obj_len(&self, r: Ref) -> u32 {
        self.obj_len_hot(r)
    }

    /// Slot count of object `r`.
    pub(crate) fn obj_len_hot(&self, r: Ref) -> u32 {
        self.heap.header(r).map_or(0, mm_core::Header::len)
    }

    // ----------------------------------------------------- constructors

    /// [`Vm::intern`] of a string of the program `seen` is loading.
    fn intern_shared(&mut self, seen: &mut Interned, s: &Arc<str>) -> Result<Value, Raised> {
        let key = Arc::as_ptr(s).cast::<u8>() as usize;
        let mut i = ((key >> 4) ^ (key >> 13)) & seen.mask;
        loop {
            match seen.slots[i] {
                (k, v) if k == key => return Ok(v),
                (0, _) => break,
                _ => i = (i + 1) & seen.mask,
            }
        }
        let v = self.intern_hot(s)?;
        seen.slots[i] = (key, v);
        Ok(v)
    }

    /// [`Vm::intern_hot`], out of line (`tests/hot_accessors.rs`).
    #[inline(never)]
    #[doc(hidden)]
    pub fn intern(&mut self, s: &str) -> Result<Value, Raised> {
        self.intern_hot(s)
    }

    /// An interned `str`.
    pub(crate) fn intern_hot(&mut self, s: &str) -> Result<Value, Raised> {
        let r = {
            let res = self.heap.intern(s);
            self.hx_hot(res)
        }?;
        Ok(Value::from_str_ref(r))
    }

    /// The shared `str` of text `s`, which is [`shared_char`]: the
    /// interned one, through `shared_chars` if it is at most one char.
    pub(crate) fn shared_str(&mut self, s: &str) -> Result<Value, Raised> {
        let Some(i) = shared_index(s.as_bytes()) else {
            return self.intern_hot(s);
        };
        if let Some(&v) = self.render.shared_chars.get(i)
            && v != Value::NONE
        {
            return Ok(v);
        }
        let v = self.intern_hot(s)?;
        // Without room for the cache the table alone serves. It is charged
        // as it is made, so the charge an image states covers it: a
        // checked restore charges at least what it rebuilt. Only the room
        // not reserved yet is charged: a restore reserves it and charges its
        // capacity with the image's (`Vm::reserve_capacities`), and charged
        // again here it put 2,056 bytes on the restored session's charge
        // until the next recount, which moved a collection [M].
        if self.render.shared_chars.is_empty() {
            let room = (SHARED_CHARS.saturating_sub(self.render.shared_chars.capacity())
                * size_of::<Value>()) as u64;
            let charged = self.heap.external_bytes();
            if self.heap.set_external_bytes(charged + room).is_err() {
                self.heap.take_refused();
            } else if self
                .render
                .shared_chars
                .try_reserve_exact(SHARED_CHARS)
                .is_ok()
            {
                self.render.shared_chars.resize(SHARED_CHARS, Value::NONE);
            } else {
                let _ = self.heap.set_external_bytes(charged);
            }
        }
        if let Some(slot) = self.render.shared_chars.get_mut(i) {
            *slot = v;
        }
        Ok(v)
    }

    /// A new `str`, shared when it is [`shared_char`]. Out of line: it
    /// is short now that the shared ones are found elsewhere, and a copy
    /// in each of its callers cost 7 KB of `hello` [M].
    #[inline(never)]
    #[doc(hidden)]
    pub fn new_str(&mut self, s: &str) -> Result<Value, Raised> {
        if shared_char(s.as_bytes()) {
            return self.shared_str(s);
        }
        if s.len() >= 64 {
            self.burn_result(s.len(), true);
        }
        let r = {
            let res = self.heap.new_str(s);
            self.hx_hot(res)
        }?;
        Ok(Value::from_str_ref(r))
    }

    /// The constructor native of builtin type `t` ([`crate::builtins::ctor`],
    /// cached on first use).
    pub(crate) fn ctor_of(&mut self, t: T) -> Option<u32> {
        let slot = self.code.ctors.get_mut(t as usize)?;
        if *slot == CTOR_UNKNOWN {
            *slot = crate::builtins::ctor(t).unwrap_or(CTOR_NONE);
        }
        Some(*slot).filter(|&c| c != CTOR_NONE)
    }

    /// The decimal text of `i` as a new `str`.
    #[inline(never)]
    pub(crate) fn int_str(&mut self, i: i64) -> Result<Value, Raised> {
        let mut buf = [0u8; 20];
        self.new_str(i64_text(i, &mut buf))
    }

    /// [`Vm::build_text`] for `BUILD_STRING`, its only caller: past a
    /// step's work it builds nothing and sets `long_build`, and `execute`
    /// joins the parts a step at a time (`Vm::build_string_steps`).
    pub(crate) fn build_str(
        &mut self,
        bytes: usize,
        build: impl FnOnce(&Self, &mut StrBuf) -> Result<(), mm_core::Error>,
    ) -> Result<Value, Raised> {
        self.build_in::<true>(bytes, build)
    }

    /// Build exactly `bytes` UTF-8 bytes without mutating the VM. Reserve the
    /// native buffer before growing it and keep it charged while copying into
    /// the arena. Reconcile cached capacity on both success and failure.
    #[doc(hidden)]
    pub fn build_text(
        &mut self,
        bytes: usize,
        build: impl FnOnce(&Self, &mut StrBuf) -> Result<(), mm_core::Error>,
    ) -> Result<Value, Raised> {
        self.build_in::<false>(bytes, build)
    }

    fn build_in<const STEPS: bool>(
        &mut self,
        bytes: usize,
        build: impl FnOnce(&Self, &mut StrBuf) -> Result<(), mm_core::Error>,
    ) -> Result<Value, Raised> {
        let mut b = core::mem::take(&mut self.render.sbuf);
        b.clear();
        let old_capacity = b.capacity();
        let result = (|| {
            // Reusing the cached buffer keeps its existing reservation. Only
            // growth needs to rescan execution storage (including all tasks).
            if bytes > old_capacity {
                if STEPS {
                    self.reserve_build(bytes)?;
                } else {
                    self.reserve_execution(bytes as u64)?;
                }
            }
            let res = b.try_reserve_exact(bytes);
            self.hx_hot(res)?;
            let res = build(self, &mut b);
            self.hx_hot(res)?;
            self.str_from_buf(b)
        })();
        // This only releases the temporary reservation or transfers it to the
        // retained buffer. Neither path can increase the admitted capacity.
        if bytes > old_capacity || self.render.sbuf.capacity() != old_capacity {
            let _ = self.reserve_execution(0);
        }
        result
    }

    /// `BUILD_STRING`'s growth: a join past a step's work stops before
    /// copying anything, for `execute` to step it.
    #[inline(never)]
    fn reserve_build(&mut self, bytes: usize) -> Result<(), Raised> {
        if (bytes / 64) as u64 >= crate::nstep::STEP_WORK {
            (self.limits.long_build, self.limits.check_before) = (true, true);
            return Err(Raised);
        }
        self.reserve_execution(bytes as u64)
    }

    /// Appends the text of `str` value `v` to `b` (nothing for non-strings).
    #[doc(hidden)]
    pub fn sbuf_push(&self, b: &mut StrBuf, v: Value) {
        if let Some(r) = v.as_str_ref().filter(|_| Vm::is_str(v)) {
            let _ = b.push_ref(&self.heap, r);
        }
    }

    /// A `str` holding the text of `b`, as [`Vm::new_str`] makes one.
    #[inline(never)]
    fn str_from_buf(&mut self, b: StrBuf) -> Result<Value, Raised> {
        let r = if shared_char(b.as_bytes()) {
            let s = core::str::from_utf8(b.as_bytes()).unwrap_or("");
            self.shared_str(s)
        } else {
            if b.len() >= 64 {
                self.burn_result(b.len(), true);
            }
            let res = self.heap.new_str_from(&b);
            self.hx_hot(res).map(Value::from_str_ref)
        };
        if b.capacity() <= 1 << 16 {
            self.render.sbuf = b;
        }
        r
    }

    /// [`Vm::alloc_tuple_hot`], out of line (`tests/hot_accessors.rs`).
    #[inline(never)]
    #[doc(hidden)]
    pub fn alloc_tuple(&mut self, items: &[Value]) -> Result<Value, Raised> {
        self.alloc_tuple_hot(items)
    }

    /// A tuple of `items`.
    pub(crate) fn alloc_tuple_hot(&mut self, items: &[Value]) -> Result<Value, Raised> {
        if items.is_empty() && self.render.empty_tuple != Value::NONE {
            return Ok(self.render.empty_tuple);
        }
        if items.len() >= 8 {
            self.burn_result(items.len() * 8, false);
        }
        let r = {
            let res = self.heap.alloc_init(ty::TUPLE, 0, items, &[]);
            self.hx_hot(res)
        }?;
        Ok(Value::from_ref(r, ty::TUPLE as u8))
    }

    /// A list of `items`.
    pub fn new_list(&mut self, items: &[Value]) -> Result<Value, Raised> {
        // Exact room for given items (appends double it); an empty list
        // gets room for a few.
        let cap = if items.is_empty() { 4 } else { items.len() };
        if cap >= 8 {
            self.burn_result(cap * 8, false);
        }
        let buf = self.alloc_items(cap)?;
        let _ = self.heap.set_values(buf, 0, items);
        let r = {
            let res = self.heap.alloc_init(
                ty::LIST,
                0,
                &[Value::from_ref(buf, ty::BUF as u8)],
                &[items.len() as u64],
            );
            self.hx_hot(res)
        }?;
        Ok(Value::from_ref(r, ty::LIST as u8))
    }

    pub(crate) fn alloc_buf(&mut self, n: usize) -> Result<Ref, Raised> {
        let n32 = u32::try_from(n).map_err(|_| self.err(T::MemoryError, ""))?;
        {
            let res = self.heap.alloc(ty::BUF, 0, n32, 0);
            self.hx_hot(res)
        }
    }

    /// A list's item buffer of `n` slots, which its builder writes before
    /// reading: a large one is not filled (`Heap::alloc_unfilled`), so
    /// its pages fault in a step at a time as the items go in.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn alloc_items(&mut self, n: usize) -> Result<Ref, Raised> {
        let n32 = u32::try_from(n).map_err(|_| self.err(T::MemoryError, ""))?;
        {
            let res = self.heap.alloc_unfilled(ty::BUF, 0, n32);
            self.hx_hot(res)
        }
    }

    /// An int: a `SmallInt` or a heap int.
    #[doc(hidden)]
    pub fn new_int(&mut self, i: i64) -> Result<Value, Raised> {
        if let Some(v) = Value::int(i) {
            return Ok(v);
        }
        self.new_int128(i128::from(i))
    }

    /// An int from an `i128` result.
    #[doc(hidden)]
    pub fn int_from_i128(&mut self, i: i128) -> Result<Value, Raised> {
        self.new_int128(i)
    }

    /// The value of an int or bool, if `v` is one that fits `i64`.
    #[inline]
    #[doc(hidden)]
    pub fn int_of(&self, v: Value) -> Option<i64> {
        if let Some(i) = v.as_int() {
            return Some(i);
        }
        if v.is_obj_kind(ty::INT as u8) {
            return self.heap_int_i64(v);
        }
        if v == Value::TRUE {
            return Some(1);
        }
        if v == Value::FALSE {
            return Some(0);
        }
        None
    }

    /// The type object for `t`.
    #[doc(hidden)]
    pub fn type_obj(&self, t: T) -> Value {
        self.code.types[t as usize]
    }

    /// [`Vm::type_of_typeobj_hot`], out of line (`tests/hot_accessors.rs`).
    #[inline(never)]
    #[doc(hidden)]
    pub fn type_of_typeobj(&self, v: Value) -> Option<T> {
        self.type_of_typeobj_hot(v)
    }

    /// The `T` a type object stands for.
    pub(crate) fn type_of_typeobj_hot(&self, v: Value) -> Option<T> {
        if !v.is_obj_kind(ty::TYPE as u8) {
            return None;
        }
        let r = v.as_obj()?;
        T::from_index(usize::try_from(self.raw_hot(r, 1)).ok()?)
    }

    /// The Python type of `v`.
    #[doc(hidden)]
    pub fn type_of(&self, v: Value) -> T {
        if v.is_int() {
            return T::int;
        }
        if v.is_float() {
            return T::float;
        }
        if let Some(s) = v.as_special() {
            return match s {
                mm_core::Special::None => T::NoneType,
                mm_core::Special::True | mm_core::Special::False => T::bool,
                mm_core::Special::NotImplemented => T::NotImplementedType,
                mm_core::Special::Ellipsis => T::ellipsis,
                mm_core::Special::Undefined => T::object,
            };
        }
        if v.as_native().is_some() {
            return T::builtin;
        }
        let Some(kind) = v.obj_kind() else {
            return if Vm::is_str(v) { T::str } else { T::object };
        };
        match u16::from(kind) {
            ty::STR => T::str,
            ty::BYTES => T::bytes,
            ty::BYTEARRAY => T::bytearray,
            ty::MATCH => T::Match,
            ty::TUPLE => T::tuple,
            ty::LIST => T::list,
            ty::DICT => T::dict,
            ty::SET if self.set_frozen(v) => T::frozenset,
            ty::SET => T::set,
            ty::FUNC | ty::HOSTFN => T::function,
            ty::CELL => T::cell,
            ty::RANGE => T::range,
            ty::TYPE | ty::CLASS => T::type_,
            ty::INT => T::int,
            ty::SLICE => T::slice,
            ty::BOUND => T::builtin,
            ty::ENUMERATE => T::enumerate,
            ty::ZIP => T::zip,
            ty::REVERSED => T::list_reverseiterator,
            ty::EXC => {
                let t = self.vslot_hot(v, exc_slot::TYPE);
                self.class_base_t(t)
            }
            ty::METHOD => T::method,
            ty::GEN => T::generator,
            ty::PROPERTY => T::property,
            ty::STATICMETHOD => T::staticmethod,
            ty::CLASSMETHOD => T::classmethod,
            ty::SUPER => T::super_,
            ty::CALLITER => T::callable_iterator,
            ty::VIEW => match v.as_obj().map_or(0, |r| self.raw_hot(r, 1) & 3) {
                0 => T::dict_keys,
                1 => T::dict_values,
                _ => T::dict_items,
            },
            ty::ITER => crate::ops::iter_type(v.as_obj().map_or(0, |r| self.raw_hot(r, 1))),
            ty::MODULE => T::module,
            ty::CORO | ty::SLEEP => T::coroutine,
            ty::TASK => T::Task,
            ty::FUTURE => T::Future,
            ty::GATHER => T::GatheringFuture,
            ty::STREAM => T::TextIOWrapper,
            ty::TRACEBACK => T::traceback,
            _ => T::object,
        }
    }

    /// `type(v).__name__` (a user class's name for its instances).
    #[doc(hidden)]
    pub fn type_name(&self, v: Value) -> &str {
        if let Some(c) = self.user_class(v) {
            // A `sys` struct sequence (a prelude instance every reset
            // shares) is named as CPython's type is: `sys.version_info`.
            if self.is_marked_shared(v)
                && let Some(n) = self.find_interned("_n").and_then(|k| self.inst_get(v, k))
                && Vm::is_str(n)
            {
                return self.str_ref_hot(n);
            }
            if self.uflags(v) & crate::class::f::TPNAME != 0
                && let Some(k) = self.find_interned("__mm_tpname__")
                && let Some(n) = self.class_lookup(c, k)
                && Vm::is_str(n)
            {
                return self.str_ref_hot(n);
            }
            return self.str_ref_hot(self.vslot_hot(c, crate::class::cls::NAME));
        }
        // A host's typed function is named as a builtin in every message,
        // as the refusal of a write to it is (`Vm::refuse_shared_change`).
        if (v.is_obj_kind(ty::FUNC as u8) || v.is_obj_kind(ty::HOSTFN as u8))
            && self.is_marked_shared(v)
        {
            return "builtin_function_or_method";
        }
        self.type_of(v).name()
    }

    /// Is `v` a `str`?
    #[inline]
    #[doc(hidden)]
    pub fn is_str(v: Value) -> bool {
        v.is_str()
    }

    /// [`Vm::str_ref`], left to the inliner.
    pub(crate) fn str_ref_hot(&self, v: Value) -> &str {
        v.as_str_ref()
            .and_then(|r| self.heap.as_str(r).ok())
            .unwrap_or("")
    }

    /// [`Vm::str_bytes_hot`], out of line (`tests/hot_accessors.rs`).
    #[inline(never)]
    #[doc(hidden)]
    pub fn str_bytes(&self, v: Value) -> &[u8] {
        self.str_bytes_hot(v)
    }

    /// The UTF-8 bytes of a `str` value.
    pub(crate) fn str_bytes_hot(&self, v: Value) -> &[u8] {
        v.as_str_ref()
            .and_then(|r| self.heap.str_bytes(r).ok())
            .unwrap_or(&[])
    }

    /// Code-point length of a `str`.
    #[doc(hidden)]
    pub fn str_len(&self, v: Value) -> usize {
        v.as_str_ref()
            .and_then(|r| self.heap.str_chars(r).ok())
            .map_or(0, |n| usize::try_from(n).unwrap_or(0))
    }

    /// The byte offset of char `k` of `str` `v` (its length when `k` is at
    /// or past the end), found from the nearest known position
    /// (`Heap::str_offset`); the walk is charged as the byte natives are.
    #[doc(hidden)]
    pub fn str_offset(&mut self, v: Value, k: usize) -> usize {
        self.str_walk(v, k, false)
    }

    /// The char index of byte offset `at` of `str` `v`: [`Vm::str_offset`]
    /// the other way.
    pub(crate) fn str_index(&mut self, v: Value, at: usize) -> usize {
        self.str_walk(v, at, true)
    }

    #[inline(never)]
    fn str_walk(&mut self, v: Value, x: usize, by_byte: bool) -> usize {
        let found = v.as_str_ref().and_then(|r| {
            if by_byte {
                self.heap.str_index(r, x)
            } else {
                self.heap.str_offset(r, x)
            }
            .ok()
        });
        let (y, walked) = found.unwrap_or((0, 0));
        self.burn(walked as u64 / 64);
        y
    }

    /// Is the `str` pure ASCII?
    #[doc(hidden)]
    pub fn str_ascii(&self, v: Value) -> bool {
        v.as_str_ref()
            .and_then(|r| self.heap.str_flags(r).ok())
            .is_some_and(|f| f & mm_core::flags::ASCII != 0)
    }

    /// Number of items of a tuple.
    #[doc(hidden)]
    pub fn tuple_len(&self, t: Value) -> usize {
        t.as_obj().map_or(0, |r| self.obj_len_hot(r) as usize)
    }

    /// Items of a tuple, copied.
    #[doc(hidden)]
    pub fn tuple_items(&self, t: Value) -> Vec<Value> {
        match t.as_obj() {
            Some(r) => self.values_of(r, usize::MAX),
            None => Vec::new(),
        }
    }

    /// [`Vm::list_len_hot`], out of line (`tests/hot_accessors.rs`).
    #[inline(never)]
    #[doc(hidden)]
    pub fn list_len(&self, l: Value) -> usize {
        self.list_len_hot(l)
    }

    /// Length of a list.
    #[inline]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn list_len_hot(&self, l: Value) -> usize {
        l.as_obj()
            .map_or(0, |r| usize::try_from(self.raw_hot(r, 1)).unwrap_or(0))
    }

    /// The buffer of a list.
    #[inline]
    #[doc(hidden)]
    pub fn list_buf(&self, l: Value) -> Option<Ref> {
        l.as_obj().and_then(|r| self.slot_hot(r, 0).as_obj())
    }

    /// Item `i` of a list (no bounds check beyond the heap's).
    #[inline]
    #[doc(hidden)]
    pub fn list_get(&self, l: Value, i: usize) -> Value {
        match self.list_buf(l) {
            Some(b) => self.slot(b, u32::try_from(i).unwrap_or(u32::MAX)),
            None => Value::UNDEFINED,
        }
    }

    /// [`Vm::list_parts_hot`], out of line (`tests/hot_accessors.rs`).
    #[inline(never)]
    pub(crate) fn list_parts(&self, l: Value) -> Option<(Ref, u64)> {
        self.list_parts_hot(l)
    }

    /// The buffer and length of a list, read with one validation.
    #[inline]
    pub(crate) fn list_parts_hot(&self, l: Value) -> Option<(Ref, u64)> {
        if !l.is_obj_kind(ty::LIST as u8) {
            return None;
        }
        let w = self.heap.slot_words(l.as_obj()?).ok()?;
        let [buf, len, ..] = *w else { return None };
        Some((Value::from_bits(buf)?.as_obj()?, len))
    }

    /// Where the items of list or tuple `v` are: the object holding them
    /// as value slots from 0, and how many there are.
    pub(crate) fn seq_slots(&self, v: Value) -> Option<(Ref, usize)> {
        if v.is_obj_kind(ty::TUPLE as u8) {
            let r = v.as_obj()?;
            return Some((r, self.obj_len(r) as usize));
        }
        let (b, n) = self.list_parts(v)?;
        Some((b, usize::try_from(n).ok()?))
    }

    /// Value slots `from..` of `src` into `out`, as many as both have.
    /// Not [`mm_core::Heap::read_values`]: once it had callers passing a
    /// start other than 0, LTO compiled it with three more instructions per
    /// call, and the generator fast path calls it on every resume (bench
    /// generators +0.5% Ir) [M].
    pub(crate) fn read_slots(heap: &Heap, src: Ref, from: usize, out: &mut [Value]) {
        let w = heap.slot_words(src).unwrap_or(&[]);
        for (o, &x) in out.iter_mut().zip(w.get(from..).unwrap_or(&[])) {
            *o = Value::from_bits(x).unwrap_or(Value::UNDEFINED);
        }
    }

    /// Copies `n` value slots of `src` from `from` into `dst` at `at`
    /// through a stack buffer: no native copy of the items. Callers charge
    /// the copy.
    #[inline(never)]
    pub(crate) fn copy_slots(&mut self, dst: Ref, at: usize, src: Ref, from: usize, n: usize) {
        let mut tmp = [Value::UNDEFINED; 256];
        let mut i = 0;
        while i < n {
            let k = (n - i).min(tmp.len());
            Self::read_slots(&self.heap, src, from + i, &mut tmp[..k]);
            if self
                .heap
                .set_values(dst, (at + i) as u32, &tmp[..k])
                .is_err()
            {
                return;
            }
            i += k;
        }
    }

    /// A tuple of `n` value slots of `sr` from `from`, slot to slot.
    pub(crate) fn tuple_from_slots(
        &mut self,
        sr: Ref,
        from: usize,
        n: usize,
    ) -> Result<Value, Raised> {
        if n == 0 {
            return self.alloc_tuple(&[]);
        }
        let t = {
            let res = self.heap.alloc(ty::TUPLE, 0, n as u32, 0);
            self.hx(res)
        }?;
        // As `alloc_tuple` charges: one unit per 8 slots.
        self.burn(n as u64 / 8);
        self.copy_slots(t, 0, sr, from, n);
        Ok(Value::from_ref(t, ty::TUPLE as u8))
    }

    /// `UNPACK_EX` of a list or tuple `v` of at least `before + after`
    /// items into the registers from `r`: the starred part is copied slot
    /// to slot, with no native copy of the items. False for anything else.
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn unpack_ex_slots(
        &mut self,
        v: Value,
        r: usize,
        before: usize,
        after: usize,
    ) -> Result<bool, Raised> {
        let Some((sr, n)) = self.seq_slots(v).filter(|&(_, n)| n >= before + after) else {
            return Ok(false);
        };
        let mid = self.new_list(&[])?;
        self.extend_from(mid, sr, before, n - before - after)?;
        Self::read_slots(&self.heap, sr, 0, &mut self.exec.stack[r..r + before]);
        self.exec.stack[r + before] = mid;
        let rest = &mut self.exec.stack[r + before + 1..r + before + 1 + after];
        Self::read_slots(&self.heap, sr, n - after, rest);
        Ok(true)
    }

    /// Appends `m` value slots of `sr` from `from` to list `l`. `sr` is
    /// still the source's slots when the source is `l` itself.
    fn extend_from(&mut self, l: Value, sr: Ref, from: usize, m: usize) -> Result<(), Raised> {
        let Some((r, buf, len)) = self.list_room(l, m)? else {
            return Ok(());
        };
        // One unit per item, as collecting them charged.
        self.burn(m as u64);
        self.copy_slots(buf, len, sr, from, m);
        self.set_raw(r, 1, (len + m) as u64);
        Ok(())
    }

    /// Appends `items` to list `l`.
    pub(crate) fn list_extend_values(&mut self, l: Value, items: &[Value]) -> Result<(), Raised> {
        let Some((r, buf, len)) = self.list_room(l, items.len())? else {
            return Ok(());
        };
        let _ = self.heap.set_values(buf, len as u32, items);
        self.set_raw(r, 1, (len + items.len()) as u64);
        Ok(())
    }

    /// List `l`'s buffer with room for `m` more items, grown once to the
    /// exact length if it has less: an extend's only allocation, so one
    /// that fails leaves `l` as it was and the op can run again. `l`'s
    /// object, the buffer and `l`'s length; None for a non-list.
    pub(crate) fn list_room(
        &mut self,
        l: Value,
        m: usize,
    ) -> Result<Option<(Ref, Ref, usize)>, Raised> {
        let (Some((buf, len)), Some(r)) = (self.list_parts(l), l.as_obj()) else {
            return Ok(None);
        };
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        let need = len.saturating_add(m);
        if need <= self.obj_len(buf) as usize {
            return Ok(Some((r, buf, len)));
        }
        let nb = self.alloc_items(need)?;
        self.copy_slots(nb, 0, buf, 0, len);
        self.set_slot(r, 0, Value::from_ref(nb, ty::BUF as u8));
        Ok(Some((r, nb, len)))
    }

    /// The first `n` value slots of `r`, copied (fewer if it has fewer).
    pub(crate) fn values_of(&self, r: Ref, n: usize) -> Vec<Value> {
        let w = self.heap.slot_words(r).unwrap_or(&[]);
        w.iter()
            .take(n)
            .map(|&x| Value::from_bits(x).unwrap_or(Value::UNDEFINED))
            .collect()
    }

    /// A list of `n` items, to be filled before it is read.
    pub(crate) fn list_of_len(&mut self, n: usize) -> Result<Value, Raised> {
        self.list_with_room(n, n)
    }

    /// A list of `len` items, to be filled before they are read, with room for `cap` (appends up
    /// to it copy nothing).
    #[cfg_attr(mm_shipped, optimize(size))]
    #[doc(hidden)]
    pub fn list_with_room(&mut self, len: usize, cap: usize) -> Result<Value, Raised> {
        // `new_list` leaves room for 4.
        let l = self.new_list(&[])?;
        let Some(r) = l.as_obj() else { return Ok(l) };
        if cap.max(len) > 4 {
            let buf = self.alloc_items(cap.max(len))?;
            self.set_slot(r, 0, Value::from_ref(buf, ty::BUF as u8));
        }
        self.set_raw(r, 1, len as u64);
        Ok(l)
    }

    /// The length of `v` if it is a list or tuple.
    #[doc(hidden)]
    pub fn seq_items_len(&self, v: Value) -> Option<usize> {
        (v.is_obj_kind(ty::LIST as u8) || v.is_obj_kind(ty::TUPLE as u8))
            .then(|| self.seq_words(v).len())
    }

    /// A new list of the items of list or tuple `v`, copied word by word
    /// through a stack buffer (no temporary `Vec` the size of `v`).
    #[inline(never)]
    pub(crate) fn seq_copy(&mut self, v: Value) -> Result<Value, Raised> {
        let n = self.seq_words(v).len();
        if n >= 8 {
            self.burn_result(n * 8, false);
        }
        let l = self.list_of_len(n)?;
        let Some(dst) = self.list_buf(l) else {
            return Ok(l);
        };
        let mut tmp = [Value::UNDEFINED; 256];
        let mut i = 0;
        while i < n {
            let k = {
                let src = self.seq_words(v).get(i..n).unwrap_or(&[]);
                for (t, &w) in tmp.iter_mut().zip(src) {
                    *t = Value::from_bits(w).unwrap_or(Value::NONE);
                }
                src.len().min(tmp.len())
            };
            if k == 0 {
                break;
            }
            let res = self.heap.set_values(dst, i as u32, &tmp[..k]);
            self.hx_hot(res)?;
            i += k;
        }
        Ok(l)
    }

    /// Detaches a sort's input. The empty target gets a zero-capacity
    /// buffer, which even its first append must replace. Its capacity
    /// marks an untouched target across a park without charging normal
    /// list writes for mutation tracking.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn sort_detach(&mut self, target: Value) -> Result<Value, Raised> {
        let xs = self.new_list(&[])?;
        self.list_move(xs, target, 0)?;
        Ok(xs)
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn sort_detached(&self, target: Value) -> bool {
        self.list_buf(target)
            .is_some_and(|buf| self.obj_len(buf) == 0)
    }

    /// List `to` takes list `from`'s items (its buffer, no copy), and
    /// `from` gets an empty one of the given capacity.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn list_move(
        &mut self,
        to: Value,
        from: Value,
        capacity: usize,
    ) -> Result<(), Raised> {
        let fresh = self.alloc_buf(capacity)?;
        let (Some(t), Some(f)) = (to.as_obj(), from.as_obj()) else {
            return Ok(());
        };
        let (buf, len) = (self.slot(f, 0), self.raw(f, 1));
        self.set_slot(t, 0, buf);
        self.set_raw(t, 1, len);
        self.set_slot(f, 0, Value::from_ref(fresh, ty::BUF as u8));
        self.set_raw(f, 1, 0);
        Ok(())
    }

    /// Items of a list, copied.
    pub(crate) fn list_items(&self, l: Value) -> Vec<Value> {
        match self.list_parts(l) {
            Some((b, n)) => self.values_of(b, usize::try_from(n).unwrap_or(0)),
            None => Vec::new(),
        }
    }

    /// Appends to a list, growing its buffer by doubling.
    #[doc(hidden)]
    pub fn list_push(&mut self, l: Value, v: Value) -> Result<(), Raised> {
        match self.list_try_push(l, v)? {
            Some((buf, len)) => self.list_grow(l, buf, len, v),
            None => Ok(()),
        }
    }

    /// Appends to a list with room; a full one is left as it is and its
    /// buffer and length returned, for [`Vm::list_grow`] or a grow in steps.
    #[inline]
    pub(crate) fn list_try_push(
        &mut self,
        l: Value,
        v: Value,
    ) -> Result<Option<(Ref, u64)>, Raised> {
        let Some(r) = l.as_obj() else { return Ok(None) };
        let Some((buf, len)) = self.list_parts_hot(l) else {
            return Err(self.err(T::SystemError, "invalid list buffer"));
        };
        let at = u32::try_from(len).unwrap_or(u32::MAX);
        if self.heap.set(buf, at, v).is_err() {
            return Ok(Some((buf, len)));
        }
        // `list_parts_hot` proved the live list and its length slot.
        self.heap.set_raw_guarded(r, 1, len + 1);
        Ok(None)
    }

    /// Appends `v` to full list `l` of `len` items in `buf`, through a
    /// buffer twice the size.
    #[cold]
    #[inline(never)]
    pub(crate) fn list_grow(
        &mut self,
        l: Value,
        buf: Ref,
        len: u64,
        v: Value,
    ) -> Result<(), Raised> {
        let Some(r) = l.as_obj() else { return Ok(()) };
        let at = u32::try_from(len).unwrap_or(u32::MAX);
        {
            let cap = u64::from(self.obj_len_hot(buf));
            if len < cap {
                return Ok(());
            }
            // Doubling stops at the largest buffer (`MAX_OBJECT_BYTES`), so
            // a list can still grow to it one item at a time.
            let max = (mm_core::MAX_OBJECT_BYTES / 8).max(len + 1);
            let new_cap = usize::try_from((cap * 2).clamp(4, max)).unwrap_or(usize::MAX);
            let nb = self.alloc_items(new_cap)?;
            // Copy through a stack buffer: a temporary `Vec` of a big list
            // would touch as much fresh memory again.
            let mut tmp = [Value::UNDEFINED; 256];
            let mut i = 0;
            while u64::from(i) < len {
                let k = {
                    let src = self.heap.slot_words(buf).unwrap_or(&[]);
                    let src = src.get(i as usize..at as usize).unwrap_or(&[]);
                    let k = src.len().min(tmp.len());
                    for (t, &w) in tmp.iter_mut().zip(src) {
                        *t = Value::from_bits(w).unwrap_or(Value::UNDEFINED);
                    }
                    k
                };
                if k == 0 {
                    break;
                }
                let _ = self.heap.set_values(nb, i, &tmp[..k]);
                i += u32::try_from(k).unwrap_or(0);
            }
            let _ = self.heap.set_values(nb, at, &[v]);
            self.set_slot_hot(r, 0, Value::from_ref(nb, ty::BUF as u8));
        }
        if let Ok([n, ..]) = self.heap.raw_words_mut(r) {
            *n = len + 1;
        }
        Ok(())
    }

    /// Replaces a list's contents.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn list_set_items(&mut self, l: Value, items: &[Value]) -> Result<(), Raised> {
        let Some(r) = l.as_obj() else { return Ok(()) };
        // Clearing an untouched sort target (including an empty slice
        // assignment) is a no-op, just like CPython's null item array.
        if items.is_empty() && self.sort_detached(l) {
            return Ok(());
        }
        if items.len() >= 8 {
            self.burn_result(items.len() * 8, false);
        }
        let buf = self.alloc_buf(items.len().max(4))?;
        for (i, v) in items.iter().enumerate() {
            self.set_slot(buf, u32::try_from(i).unwrap_or(0), *v);
        }
        self.set_slot(r, 0, Value::from_ref(buf, ty::BUF as u8));
        self.set_raw(r, 1, items.len() as u64);
        Ok(())
    }

    /// The items of a list or tuple, if `v` is one.
    #[doc(hidden)]
    pub fn seq_items(&self, v: Value) -> Option<Vec<Value>> {
        (v.is_obj_kind(ty::LIST as u8) || v.is_obj_kind(ty::TUPLE as u8)).then(|| {
            self.seq_words(v)
                .iter()
                .map(|&x| Value::from_bits(x).unwrap_or(Value::UNDEFINED))
                .collect()
        })
    }

    /// The items of a list or tuple as value words, borrowed (empty for
    /// anything else).
    #[doc(hidden)]
    pub fn seq_words(&self, v: Value) -> &[u64] {
        let mut r = v.as_obj();
        let mut n = usize::MAX;
        if let Some((b, len)) = self.list_parts_hot(v) {
            r = Some(b);
            n = usize::try_from(len).unwrap_or(0);
        } else if !v.is_obj_kind(ty::TUPLE as u8) {
            return &[];
        }
        let w = r.and_then(|r| self.heap.slot_words(r).ok()).unwrap_or(&[]);
        w.get(..n).unwrap_or(w)
    }

    /// A new cell holding `v`.
    #[doc(hidden)]
    pub fn new_cell(&mut self, v: Value) -> Result<Value, Raised> {
        let r = {
            let res = self.heap.alloc_init(ty::CELL, 0, &[v], &[]);
            self.hx_hot(res)
        }?;
        Ok(Value::from_ref(r, ty::CELL as u8))
    }

    /// The source file of loaded code `ci`.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn source_of(&self, ci: u32) -> Option<&Source> {
        let c = self.code.codes.get(ci as usize)?;
        self.code.sources.get(c.source as usize)
    }

    /// Source file by index.
    #[doc(hidden)]
    pub fn source_by_index(&self, src: u32) -> Option<&Source> {
        self.code.sources.get(src as usize)
    }

    /// Loaded code object `ci`.
    #[doc(hidden)]
    pub fn code_obj(&self, ci: u32) -> Option<&CodeObj> {
        self.code.codes.get(ci as usize).map(Arc::as_ref)
    }

    /// Current report cap (`RenderState::report_cap`).
    #[doc(hidden)]
    pub fn report_cap(&self) -> usize {
        self.render.report_cap
    }

    /// Sets `RenderState::report_cap`.
    #[doc(hidden)]
    pub fn set_report_cap(&mut self, cap: usize) {
        self.render.report_cap = cap;
    }

    /// Marks `RenderState::report_cut = true`.
    #[doc(hidden)]
    pub fn set_report_cut(&mut self) {
        self.render.report_cut = true;
    }

    /// Whether `RenderState::report_cut` is set.
    #[doc(hidden)]
    pub fn report_is_cut(&self) -> bool {
        self.render.report_cut
    }

    /// Increments and returns `RenderState::report_steps`.
    #[doc(hidden)]
    pub fn bump_report_steps(&mut self) -> u32 {
        self.render.report_steps = self.render.report_steps.saturating_add(1);
        self.render.report_steps
    }

    /// Known bundled module names (`ModuleState::known_modules`).
    #[doc(hidden)]
    pub fn known_modules(&self) -> &'static [&'static str] {
        self.modules.known_modules
    }

    /// The session's builtins dict (`CodeState::builtins`).
    #[doc(hidden)]
    pub fn builtins_dict(&self) -> Value {
        self.code.builtins
    }

    /// The importable bundled Python modules (`ModuleState::stdlib`).
    #[doc(hidden)]
    pub fn stdlib_modules(&self) -> &'static [StdModule] {
        self.modules.stdlib
    }

    /// Bridge to `Vm::stringify` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_stringify(&mut self, v: Value) -> Result<crate::scratch::NativeText, Raised> {
        self.stringify(v)
    }

    /// Bridge to `Vm::method_owner` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_method_owner(&self, obj: Value) -> T {
        self.method_owner(obj)
    }

    /// Prelude globals dict (`CodeState::prelude_globals`).
    #[doc(hidden)]
    pub fn prelude_globals(&self) -> Value {
        self.code.prelude_globals
    }

    /// Registered host modules slice (`HostState::host_modules`).
    #[doc(hidden)]
    pub fn host_modules_slice(&self) -> &[Arc<RegisteredHostModule>] {
        &self.host.host_modules
    }

    /// Synthesized signature code indices (`CodeState::synth`).
    #[doc(hidden)]
    pub fn code_synth(&self) -> &[u32] {
        &self.code.synth
    }

    /// Mutable reference to synthesized signature code indices.
    #[doc(hidden)]
    pub fn code_synth_mut(&mut self) -> &mut Vec<u32> {
        &mut self.code.synth
    }

    /// Bridge to `Vm::reserve_code` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_reserve_code(&mut self, additional: u64) -> Result<(), Raised> {
        self.reserve_code(additional)
    }

    /// Walks live call frames, returning `(code_index, call_pc)` pairs.
    #[doc(hidden)]
    pub fn walk_frames_pcs(&self) -> Vec<(u32, u32)> {
        crate::interp::walk_frames(
            &self.exec.stack,
            &self.exec.specials,
            &self.code.codes,
            self.exec.frame_base,
            self.exec.depth,
        )
        .unwrap_or_default()
        .into_iter()
        .map(|f| (f.code, f.call_pc))
        .collect()
    }

    /// Steps one frame outward from `(base, sp)`, returning `(code_index, call_pc)`.
    #[doc(hidden)]
    pub fn caller_frame_step(&self, base: &mut usize, sp: &mut usize) -> Option<(u32, u32)> {
        crate::interp::caller_frame(
            &self.exec.stack,
            &self.exec.specials,
            &self.code.codes,
            base,
            sp,
        )
        .map(|f| (f.code, f.call_pc))
    }

    /// Base of the frame calling the active builtin (`ExecState::frame_base`).
    #[doc(hidden)]
    pub fn frame_base(&self) -> usize {
        self.exec.frame_base
    }

    /// Number of special frames (`ExecState::specials.len()`).
    #[doc(hidden)]
    pub fn specials_len(&self) -> usize {
        self.exec.specials.len()
    }

    /// Current call depth (`ExecState::depth`).
    #[doc(hidden)]
    pub fn exec_depth(&self) -> u32 {
        self.exec.depth
    }

    /// Reads stack slot `idx`, if in bounds.
    #[doc(hidden)]
    pub fn stack_get(&self, idx: usize) -> Option<Value> {
        self.exec.stack.get(idx).copied()
    }

    /// Borrows a slice of the VM value stack.
    #[doc(hidden)]
    pub fn stack_slice(&self, range: core::ops::Range<usize>) -> &[Value] {
        &self.exec.stack[range]
    }

    /// Whether `v` is the dead-register sentinel (`crate::interp::DEAD`).
    #[doc(hidden)]
    pub fn is_dead_val(v: Value) -> bool {
        v == crate::interp::DEAD
    }

    /// Increments `HostState::outside_reads`.
    #[doc(hidden)]
    pub fn bump_outside_reads(&mut self) {
        self.host.outside_reads = self.host.outside_reads.wrapping_add(1);
    }

    /// Reads the host wall clock, if configured.
    #[doc(hidden)]
    pub fn read_wall_clock(&self) -> Option<f64> {
        self.host.wall_clock.as_ref().map(|f| f())
    }

    /// Takes the host local time zone TZif buffer temporarily.
    #[doc(hidden)]
    pub fn take_local_zone(&mut self) -> Option<Vec<u8>> {
        self.host.local_zone.take()
    }

    /// Restores the host local time zone TZif buffer.
    #[doc(hidden)]
    pub fn put_local_zone(&mut self, z: Vec<u8>) {
        self.host.local_zone = Some(z);
    }

    /// Whether `HostState::zone_source` is configured.
    #[doc(hidden)]
    pub fn has_zone_source(&self) -> bool {
        self.host.zone_source.is_some()
    }

    /// Reads a zone key from `HostState::zone_source`: `None` if no source,
    /// `Some(result)` otherwise.
    #[doc(hidden)]
    pub fn read_zone_source(&mut self, key: &str) -> Option<Option<Vec<u8>>> {
        self.host.zone_source.as_mut().map(|s| s(key))
    }

    /// Fills `buf` from `HostState::entropy`, returning `false` if none is configured.
    #[doc(hidden)]
    pub fn fill_entropy(&mut self, buf: &mut [u8]) -> bool {
        match &mut self.host.entropy {
            Some(f) => {
                f(buf);
                true
            }
            None => false,
        }
    }

    /// Bridge to `Vm::ensure_stack` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_ensure_stack(&mut self, n: usize) -> Result<(), Raised> {
        self.ensure_stack(n)
    }

    /// Bridge to `Vm::bind_params` for `mm-natives`.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors Vm::bind_params for mm-natives"
    )]
    #[inline]
    pub fn vm_bind_params(
        &mut self,
        name: &str,
        names: &[String],
        p: &mm_compile::bytecode::ParamSpec,
        defaults: Value,
        kwdefaults: Value,
        pos: &[Value],
        kws: &[(Value, Value)],
        base: usize,
        rest: Option<Value>,
    ) -> Result<(), Raised> {
        self.bind_params(name, names, p, defaults, kwdefaults, pos, kws, base, rest)
    }

    /// Bridge to `Vm::user_method` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_user_method(&mut self, v: Value, name: crate::class::Dn) -> Option<Value> {
        self.user_method(v, name)
    }

    /// Bridge to `Vm::get_iter` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_get_iter(&mut self, v: Value) -> Result<Value, Raised> {
        self.get_iter(v)
    }

    /// Pushes `args` onto the VM stack and returns a `CallArgs` pointing at them.
    #[doc(hidden)]
    pub fn push_call_args(&mut self, args: &[Value]) -> CallArgs {
        let base = self.exec.stack.len();
        self.exec.stack.extend_from_slice(args);
        CallArgs {
            base: u32::try_from(base).unwrap_or(u32::MAX),
            n: u32::try_from(args.len()).unwrap_or(u32::MAX),
            kw: u32::MAX,
        }
    }

    /// Bridge to `Vm::repr` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_repr(&mut self, v: Value) -> Result<crate::scratch::NativeText, Raised> {
        self.repr(v)
    }

    /// Bridge to `Vm::class_repr_name` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_class_repr_name(&self, c: Value) -> String {
        self.class_repr_name(c)
    }

    /// Bridge to `Vm::text_needs_py` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_text_needs_py(&mut self, v: Value) -> bool {
        self.text_needs_py(v)
    }

    /// Bridge to `Vm::format_str(v, FormatSpec::Value(spec))` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_format_str_value(&mut self, v: Value, spec: Value) -> Result<Value, Raised> {
        self.format_str(v, crate::text::FormatSpec::Value(spec))
    }

    /// Bridge to `Vm::surrogate` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_surrogate(&mut self, what: &str, c: i64) -> Raised {
        self.surrogate(what, c)
    }

    /// Bridge to `Vm::getattr` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_getattr(&mut self, obj: Value, name: Value) -> Result<Value, Raised> {
        self.getattr(obj, name)
    }

    /// Bridge to `Vm::range_parts` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_range_parts(&self, r: Value) -> (i64, i64, i64) {
        self.range_parts(r)
    }

    /// Bridge to `Vm::range_len` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_range_len(&self, r: Value) -> u64 {
        self.range_len(r)
    }

    /// Bridge to `Vm::nests` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_nests(it: Value) -> bool {
        Vm::nests(it)
    }

    /// Bridge to `Vm::enum_item` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_enum_item(&mut self, r: Ref, x: Value) -> Result<Value, Raised> {
        self.enum_item(r, x)
    }

    /// Bridge to `Vm::is_native_iter` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_is_native_iter(v: Value) -> bool {
        Vm::is_native_iter(v)
    }

    /// Bridge to `Vm::user_frames` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_user_frames(&self, base: usize) -> usize {
        self.user_frames(base)
    }

    /// Writes `str` value `s` directly to `stream` if a host output callback is set.
    #[doc(hidden)]
    pub fn write_stream_str(&mut self, stream: Stream, s: Value) {
        if let Some(out) = self.host.output.as_mut() {
            let text = s
                .as_str_ref()
                .and_then(|r| self.heap.as_str(r).ok())
                .unwrap_or("");
            out(stream, text);
        }
    }

    /// User globals dict (`CodeState::globals`).
    #[doc(hidden)]
    pub fn globals_dict(&self) -> Value {
        self.code.globals
    }

    /// Imported modules dict (`ModuleState::modules`).
    #[doc(hidden)]
    pub fn modules_dict(&self) -> Value {
        self.modules.modules
    }

    /// Active recursion limit (`FuelState::recursion_limit`).
    #[doc(hidden)]
    pub fn recursion_limit(&self) -> u32 {
        self.limits.recursion_limit
    }

    /// Updates `FuelState::recursion_limit`, clamped to `recursion_ceiling`.
    #[doc(hidden)]
    pub fn set_recursion_limit_clamped(&mut self, n: u32) {
        self.limits.recursion_limit = n.min(self.limits.recursion_ceiling);
    }

    /// Currently handled exception (`ExecState::handled`).
    #[doc(hidden)]
    pub fn handled_exc(&self) -> Value {
        self.exec.handled
    }

    /// Bridge to `ops::copysign` for `mm-natives`.
    #[doc(hidden)]
    #[inline]
    pub fn vm_copysign(x: f64, y: f64) -> f64 {
        crate::ops::copysign(x, y)
    }
}

/// Whether UTF-8 text `b` is the empty str or one Latin-1 char (at most
/// U+00FF), which every str constructor shares instead of allocating, as
/// CPython caches them: the chars of a long text then cost a slot each,
/// not a str each.
#[inline]
pub(crate) fn shared_char(b: &[u8]) -> bool {
    b.len() <= 1 || (b.len() == 2 && b[0] < 0xC4)
}

/// Slots of `Vm::shared_chars`: the empty str, then U+0000 to U+00FF.
pub(crate) const SHARED_CHARS: usize = 257;

/// The slot of `Vm::shared_chars` for UTF-8 text `b`, if it is at most
/// one char up to U+00FF (two ASCII chars are [`shared_char`] too, and
/// only interned).
pub(crate) fn shared_index(b: &[u8]) -> Option<usize> {
    match *b {
        [] => Some(0),
        [c] => Some(1 + usize::from(c)),
        [lead @ 0xC2..=0xC3, c] => Some(1 + (usize::from(lead & 3) << 6 | usize::from(c & 0x3F))),
        _ => None,
    }
}

impl Vm {
    /// The session's `__main__` globals dict (for `micro-monty::state`).
    #[doc(hidden)]
    pub fn globals_val(&self) -> Value {
        self.code.globals
    }

    /// Whether bundled stdlib module `name` is compiled into this build.
    #[doc(hidden)]
    pub fn has_std_module(&self, name: &str) -> bool {
        self.modules.stdlib.iter().any(|m| m.name == name)
    }

    /// The globals dict of bundled stdlib module `name` if already imported.
    #[doc(hidden)]
    #[inline(never)]
    pub fn std_module_globals(&self, name: &str) -> Option<Value> {
        let i = self.modules.stdlib.iter().position(|m| m.name == name)?;
        let g = *self.modules.std_globals.get(i)?;
        (g != Value::NONE).then_some(g)
    }

    /// Whether `v` is a host-defined module object.
    #[doc(hidden)]
    #[inline(never)]
    pub fn is_host_module_value(&self, v: Value) -> bool {
        v.is_obj_kind(ty::MODULE as u8) && self.host_module_defined(&self.module_name(v))
    }

    /// Whether `v` is a host function object.
    #[doc(hidden)]
    pub fn is_host_fn_value(v: Value) -> bool {
        v.is_obj_kind(ty::HOSTFN as u8)
    }

    /// `(start, stop, step)` if `v` is a `range`.
    #[doc(hidden)]
    #[inline(never)]
    pub fn range_parts_of(&self, v: Value) -> Option<(i64, i64, i64)> {
        v.is_obj_kind(ty::RANGE as u8).then(|| self.range_parts(v))
    }

    /// Allocates a `range(start, stop, step)` (`step != 0`).
    #[doc(hidden)]
    #[inline(never)]
    pub fn new_range_val(&mut self, start: i64, stop: i64, step: i64) -> Result<Value, Raised> {
        self.new_range(start, stop, step)
    }

    /// `[start, stop, step]` if `v` is a `slice`.
    #[doc(hidden)]
    #[inline(never)]
    pub fn slice_parts_of(&self, v: Value) -> Option<[Value; 3]> {
        v.is_obj_kind(ty::SLICE as u8)
            .then(|| [self.vslot(v, 0), self.vslot(v, 1), self.vslot(v, 2)])
    }

    /// Allocates a `slice(start, stop, step)`.
    #[doc(hidden)]
    #[inline(never)]
    pub fn new_slice_val(&mut self, parts: [Value; 3]) -> Result<Value, Raised> {
        let res = self.heap.alloc_init(ty::SLICE, 0, &parts, &[]);
        let r = self.hx(res)?;
        Ok(Value::from_ref(r, ty::SLICE as u8))
    }

    /// Live bytes of `v` if it is a `bytearray`.
    #[doc(hidden)]
    #[inline(never)]
    pub fn bytearray_bytes_of(&self, v: Value) -> Option<&[u8]> {
        Self::is_bytearray(v).then(|| self.bytearray_data(v))
    }

    /// Allocates a `bytearray` holding a copy of `data`.
    #[doc(hidden)]
    #[inline(never)]
    pub fn new_bytearray_val(&mut self, data: &[u8]) -> Result<Value, Raised> {
        self.new_bytearray(data)
    }

    /// `(is_frozen, elements)` if `v` is a `set` or `frozenset`.
    #[doc(hidden)]
    #[inline(never)]
    pub fn set_info_of(&self, v: Value) -> Option<(bool, Vec<Value>)> {
        let (_, k, _, size) = self.set_parts(v)?;
        let keys = self.heap.slot_words(k).unwrap_or(&[]);
        let empty = Value::UNDEFINED.to_bits();
        let out = keys
            .get(..size)
            .unwrap_or(keys)
            .iter()
            .filter(|&&w| w != empty)
            .filter_map(|&w| Value::from_bits(w))
            .collect();
        Some((self.set_frozen(v), out))
    }

    /// Allocates an empty `set`.
    #[doc(hidden)]
    #[inline(never)]
    pub fn new_set_val(&mut self) -> Result<Value, Raised> {
        self.new_set()
    }

    /// Inserts `elem` into `set` `s`.
    #[doc(hidden)]
    #[inline(never)]
    pub fn set_add_val(&mut self, s: Value, elem: Value) -> Result<(), Raised> {
        self.set_add(s, elem)
    }

    /// Marks `set` `s` as a `frozenset`.
    #[doc(hidden)]
    pub fn set_freeze_val(&mut self, s: Value) {
        self.set_freeze(s);
    }

    /// Deletes key `k` from dict `d` if present.
    #[doc(hidden)]
    #[inline(never)]
    pub fn dict_del_val(&mut self, d: Value, k: Value) -> Result<(), Raised> {
        let _ = self.dict_del(d, k)?;
        Ok(())
    }

    /// Whether `v` is a user-defined class laid out as a plain `object`
    /// instance (not a builtin type or subclass of a builtin/exception type).
    #[doc(hidden)]
    pub fn is_plain_class(&self, v: Value) -> bool {
        Self::is_class(v) && self.class_base_t(v) == T::object
    }

    /// Looks up interned string `s` without allocating.
    #[doc(hidden)]
    #[inline(never)]
    pub fn find_interned_val(&self, s: &str) -> Option<Value> {
        self.find_interned(s)
    }

    /// Takes and clears the `exec.slow` flag.
    #[doc(hidden)]
    pub fn take_slow_flag(&mut self) -> bool {
        core::mem::take(&mut self.exec.slow)
    }

    /// Whether `exc` is a `MemoryError` instance.
    #[doc(hidden)]
    #[inline(never)]
    pub fn is_memory_error(&self, exc: Value) -> bool {
        exc.is_obj_kind(ty::EXC as u8)
            && self.class_base_t(self.vslot(exc, exc_slot::TYPE)) == T::MemoryError
    }

    /// Clears the pending exception and slow flag.
    #[doc(hidden)]
    pub fn clear_exc(&mut self) {
        self.exec.exc = Value::NONE;
        self.exec.slow = false;
    }

    /// Instance attribute `name` on `o`, if present.
    #[doc(hidden)]
    #[inline(never)]
    pub fn inst_get_str(&self, o: Value, name: &str) -> Option<Value> {
        self.find_interned(name).and_then(|k| self.inst_get(o, k))
    }

    /// Class attribute `name` on class `cls`, if present.
    #[doc(hidden)]
    #[inline(never)]
    pub fn class_attr_str(&self, cls: Value, name: &str) -> Option<Value> {
        self.find_interned(name)
            .and_then(|k| self.class_lookup(cls, k))
    }
}

#[cfg(test)]
impl NativeBundle {
    // Snapshot tests need the real byte jobs both on a new VM and after restoring it.
    pub const EMPTY: Self = Self {
        funcs: &{
            use crate::builtins::{HOT_FUNCS, native_index};
            use crate::bytesmod;
            let mut funcs = HOT_FUNCS;
            funcs[native_index(None, None, "bytes")] = bytesmod::bi_bytes;
            funcs[native_index(None, None, "bytearray")] = bytesmod::bi_bytearray;
            funcs[native_index(Some(T::bytes), None, "split")] = bytesmod::split;
            funcs[native_index(Some(T::bytes), None, "startswith")] = bytesmod::startswith;
            funcs[native_index(Some(T::bytes), None, "endswith")] = bytesmod::endswith;
            funcs
        },
        hooks: &ColdHooks {
            bytes_job: crate::bytesmod::bytes_job,
            ..ColdHooks::EMPTY
        },
    };
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "tests")]
    use super::*;

    #[test]
    fn weak_inline_caches_follow_minor_and_major_marks() {
        let mut heap = Heap::new(HeapConfig::default());
        heap.set_incremental(1024, 4 << 20);
        let buffer = |heap: &mut Heap| heap.alloc(ty::BUF, 0, 2, 0).expect("entries");
        let old = buffer(&mut heap);
        let value = |r| Value::from_ref(r, ty::BUF as u8);
        let setup = Value::from_byte_ref(heap.alloc_bytes_zeroed(3 << 20).expect("setup"));
        heap.request_seal();
        heap.collect(&mut |t| t.values(&[value(old), setup]));
        assert!(heap.sealed_segment_count().0 > 0);

        let live = buffer(&mut heap);
        let dead = buffer(&mut heap);
        let dead_bytes = Value::from_byte_ref(heap.alloc_bytes_zeroed(1 << 20).expect("young"));
        let global = |entries| Ic::Global {
            version: 1,
            entries,
            idx: 0,
        };
        let mut ics = [
            Ic::Attr {
                version: 1,
                shape: 0,
                idx: 0,
            },
            Ic::SetAttr {
                version: 1,
                shape: 0,
                to: 1,
                idx: 0,
            },
            Ic::Method {
                tid: 1,
                value: Value::native(1),
            },
            global(live),
            global(old),
            Ic::Call {
                func: value(old),
                code: 0,
            },
            global(dead),
            Ic::Builtin {
                version: 1,
                value: dead_bytes,
            },
            Ic::Method {
                tid: 1,
                value: value(dead),
            },
            Ic::Call {
                func: value(dead),
                code: 0,
            },
            Ic::New {
                version: 1,
                init: value(dead),
                code: 0,
            },
            Ic::UMethod {
                version: 1,
                shape: 0,
                func: value(dead),
            },
        ];
        let before = ics;
        assert!(heap.request_minor_if_due());
        heap.collect_weak(&mut |t| t.values(&[value(live)]), &mut |t| {
            Ic::sweep(&mut ics, t);
        });
        assert!(heap.minor_runs() > 0);
        assert!(ics[..6] == before[..6]);
        assert!(ics[6..].iter().all(|ic| *ic == Ic::Empty));
        heap.collect_weak(&mut |t| t.value(value(live)), &mut |t| {
            Ic::sweep(&mut ics, t);
        });
        assert!(ics[..4] == before[..4]);
        assert!(ics[4..].iter().all(|ic| *ic == Ic::Empty));
    }

    /// `LIST_EXTEND` grows its list once, before it writes any item: a
    /// long list or tuple through a rebuild, anything else collected and
    /// then written. One that fails leaves the list as it was, so the op
    /// can run again after a collection.
    #[test]
    fn a_failing_list_extend_leaves_the_list_unchanged() {
        let mut vm = Vm::new(VmConfig {
            heap: HeapConfig {
                memory_limit: 8 << 20,
                ..HeapConfig::default()
            },
            ..VmConfig::default()
        })
        .expect("vm");
        let l = vm.new_list(&[Value::NONE; 3]).expect("list");
        let src = vm.list_of_len(600_000).expect("source");
        assert!(vm.extend_items(l, src).is_err());
        assert_eq!(vm.list_len(l), 3);
        let items = vec![Value::NONE; 600_000];
        assert!(vm.list_extend_values(l, &items).is_err());
        assert_eq!(vm.list_len(l), 3);
        // Within the limit, the items are appended in order.
        vm.list_extend_values(l, &[Value::FALSE, Value::TRUE])
            .expect("fits");
        assert_eq!(vm.list_len(l), 5);
        assert_eq!(vm.list_get(l, 4), Value::TRUE);
    }
}
