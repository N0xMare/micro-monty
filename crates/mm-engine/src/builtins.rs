//! Builtin functions and methods: one static table, one calling convention
//! (`fn(&mut Vm, CallArgs) -> Result<Value, Raised>`), one keyword binder.

use crate::types::{T, str_eq};
use crate::vm::{CallArgs, Raised, Vm};
use alloc::vec::Vec;
use mm_core::Value;

mod args;
mod asyncio;
mod constructors;
mod dict;
mod exceptions;
mod folds;
mod functions;
mod generators;
mod list;
mod prelude;
mod set;
mod slots;
mod sort;
mod table;

use crate::class::Dn;
use crate::cont::{Cont, check};
use crate::scratch::NativeValues;
use crate::types::ty;
use alloc::{format, string::String};
use args::{method_name, qualname};
use core::cmp::Ordering;
use sort::{
    FINISH_A, FINISH_B, Merge, SORT_CAP, SORT_RUN_BITS, SORT_SLICE, TAIL_SLICE, kind, merge_slice,
    merge_sort, sort_at_ok, sort_comparator, sort_kind,
};
use table::DEFS;

pub(crate) use args::{conflict_msg, missing_msg, takes_msg};
#[cfg(feature = "asyncio")]
pub(crate) use asyncio::{aio_future, aio_set};
pub(crate) use constructors::dict_fill_phase;
pub(crate) use dict::VIEW_SUB;
pub use exceptions::{plain_unicode_error, unicode_self};
pub(crate) use folds::{fold_step, fold_step_ok};
pub(crate) use functions::{DIGITS, num_text_step_ok, pw};
pub use functions::{bi_repr, is_callable};
pub use generators::own_self;
pub(crate) use prelude::sum_off_index;
pub use slots::bi_locals;
pub(crate) use sort::{Sorted, sort_is_long, sort_step_ok};

#[path = "module_specs.rs"]
pub(crate) mod module_specs;

/// The builtin calling convention.
pub type NativeFn = fn(&mut Vm, CallArgs) -> Result<Value, Raised>;

/// `max` for functions taking `*args`.
pub const VAR: u8 = u8::MAX;

/// Placeholder for a cold native implemented in `mm-natives`.
#[cfg_attr(mm_shipped, optimize(size))]
fn cold_unlinked(vm: &mut Vm, _: CallArgs) -> Result<Value, Raised> {
    Err(vm.err(T::SystemError, "unlinked cold native"))
}

/// One builtin as the table below writes it. Only compile-time code reads
/// these: [`NATIVES`] is built from them with the strings packed into one
/// blob, so the shipped table holds no pointers at all; function pointers
/// live separately in [`HOT_FUNCS`] (patched by `mm-natives`).
struct Def {
    name: &'static str,
    owner: Option<T>,
    min: u8,
    max: u8,
    params: &'static [&'static str],
    kwonly: &'static [&'static str],
    module: Option<&'static str>,
    f: NativeFn,
    cold: bool,
}

/// One builtin function or method (pure relocation-free metadata).
#[derive(Clone, Copy)]
pub struct Native {
    /// The type it is a method of, or `None` for a function.
    pub owner: Option<T>,
    /// Fewest positional arguments (the receiver included for methods).
    pub min: u8,
    /// Most positional arguments, or `VAR`.
    pub max: u8,
    /// 0, or 1 + an index into [`MODULES`].
    module: u8,
    // The name's offset and length share the record's alignment with the
    // signature index; a nested Sref would add padding of its own.
    name_off: u16,
    name_len: u8,
    sig: u8,
}

/// Whether builtin method `n` takes a subclass instance itself, not the
/// value it extends: str's `partition` and `rpartition` give the receiver
/// back when the separator is not found, as CPython's do.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn keeps_instance(n: &Native) -> bool {
    match n.owner {
        Some(T::str) => matches!(n.name(), "partition" | "rpartition"),
        // Its view records that it was made through a subclass; a
        // subclass's `__missing__` answers `dict.__getitem__`'s misses;
        // `copy` reads a subclass's own `__iter__`.
        Some(T::dict) => matches!(n.name(), "keys" | "__getitem__" | "copy"),
        _ => false,
    }
}

/// A string in [`BLOB`].
#[derive(Clone, Copy)]
struct Sref {
    off: u16,
    len: u8,
}

impl Sref {
    #[inline(never)]
    fn get(self) -> &'static str {
        let a = self.off as usize;
        BLOB.get(a..a + self.len as usize).unwrap_or("")
    }
}

/// A run of parameter names: `len` strings from `LISTS[start]`.
#[derive(Clone, Copy)]
pub struct Names {
    start: u16,
    len: u8,
}

impl Names {
    /// The names in order.
    pub fn iter(self) -> impl Iterator<Item = &'static str> + Clone {
        let a = self.start as usize;
        LISTS
            .get(a..a + self.len as usize)
            .unwrap_or(&[])
            .iter()
            .map(|s| s.get())
    }
    /// Name `i`.
    #[must_use]
    pub fn get(self, i: usize) -> Option<&'static str> {
        (i < self.len as usize)
            .then(|| LISTS.get(self.start as usize + i))
            .flatten()
            .map(|s| s.get())
    }
    /// Number of names.
    #[must_use]
    pub fn len(self) -> usize {
        self.len as usize
    }
    /// No names?
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len == 0
    }
    /// Is `name` one of them?
    #[must_use]
    pub fn contains(self, name: &str) -> bool {
        self.iter().any(|p| p == name)
    }
}

impl Native {
    /// `__name__`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        Sref {
            off: self.name_off,
            len: self.name_len,
        }
        .get()
    }
    /// The bundled module it belongs to (not a builtin name), if any.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn module(&self) -> Option<&'static str> {
        let i = usize::from(self.module).checked_sub(1)?;
        MODULES.get(i).map(|s| s.get())
    }
    /// Names of the positional parameters that may be passed by keyword
    /// (`""` for positional-only ones).
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn params(&self) -> Names {
        let sig = SIGNATURES[usize::from(self.sig)];
        Names {
            start: sig.args,
            len: sig.nparams,
        }
    }
    /// Keyword-only parameters; `"**"` accepts any keyword into a dict.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn kwonly(&self) -> Names {
        let sig = SIGNATURES[usize::from(self.sig)];
        Names {
            start: sig.args.wrapping_add(u16::from(sig.nparams)),
            len: sig.nkwonly,
        }
    }
}

// ------------------------------------------------------- packed table

/// Every builtin, functions first in table order, then each builtin type's
/// methods as one run ([`OWNER_START`]) sorted by name length, then bytes.
/// A `NativeFn` value is an index here.
pub static NATIVES: &[Native] = &NATIVE_ARRAY;

/// [`NATIVES`]' own static: borrowing `PACKED.natives` directly would
/// ship the whole const `Packed`, string slots and blob at capacity
/// included (about 33 KB more).
static NATIVE_ARRAY: [Native; COUNT] = PACKED.natives;

/// Total number of entries in [`NATIVES`].
#[doc(hidden)]
pub const NATIVE_COUNT: usize = COUNT;

/// Hot native function table (`mm-natives` copies this at compile time and
/// patches every slot where [`COLD_MASK`] is `true`).
#[doc(hidden)]
pub const HOT_FUNCS: [NativeFn; COUNT] = PACKED.funcs;

/// Which slots in [`NATIVES`] are implemented by `mm-natives`.
#[doc(hidden)]
pub const COLD_MASK: [bool; COUNT] = PACKED.cold;

/// Compile-time lookup of a native's index in [`NATIVES`] by `(owner, module, name)`.
#[doc(hidden)]
#[must_use]
pub const fn native_index(owner: Option<T>, module: Option<&str>, name: &str) -> usize {
    let mut k = 0;
    while k < COUNT {
        let d = &DEFS[PACKED.order[k] as usize];
        let same_owner = match (d.owner, owner) {
            (None, None) => true,
            (Some(a), Some(b)) => a as u8 == b as u8,
            _ => false,
        };
        let same_mod = match (d.module, module) {
            (None, None) => true,
            (Some(a), Some(b)) => str_eq(a, b),
            _ => false,
        };
        if same_owner && same_mod && str_eq(d.name, name) {
            return k;
        }
        k += 1;
    }
    assert!(k < COUNT, "native_index: unknown native");
    0
}

/// Every name in [`NATIVES`], with bytes shared by overlapping names.
static BLOB: &str = match core::str::from_utf8(&BLOB_BYTES) {
    Ok(s) => s,
    Err(_) => "",
};
const BLOB_BYTES: [u8; PACKED.blob_len] = prefix(&PACKED.blob);

/// The parameter-name runs [`Names`] index.
static LISTS: [Sref; PACKED.lists_len] = prefix(&PACKED.lists);

/// Shared recipes for splitting a run of parameter names in [`LISTS`].
static SIGNATURES: [Signature; PACKED.sigs_len] = prefix(&PACKED.sigs);

/// The bundled modules natives belong to.
static MODULES: [Sref; PACKED.modules_len] = prefix(&PACKED.modules);

/// `NATIVES[OWNER_START[t]..OWNER_START[t + 1]]` are type `t`'s methods.
static OWNER_START: [u16; crate::types::NTYPES + 1] = PACKED.owner_start;

/// The first method's index: below it are functions and the unbound twins,
/// none owned by a type [`Vm::is_bx_type`] accepts ([`pack`] asserts it).
const FIRST_METHOD: u32 = PACKED.owner_start[0] as u32;

/// (method, its unbound twin) pairs ([`unbound`]).
static TWIN_PAIRS: [(u16, u16); TWINS] = PACKED.twins;

/// The functions a new session binds as builtin names ([`install`]), in
/// table order: no module, and not named as a type that is a builtin name
/// (the type is bound there instead). [`pack`] makes this list and
/// [`PRELUDE_FNS`] from [`DEFS`] as it makes [`NATIVES`], so a session
/// start reads two short lists instead of testing every native, and a
/// native added to the table is in the right one or in neither.
static BUILTIN_FNS: [u16; PACKED.builtin_fns_len] = prefix(&PACKED.builtin_fns);

/// The functions of module `_prelude`, which a new session binds in the
/// prelude's globals (`Vm::init_prelude`), in table order.
pub(crate) static PRELUDE_FNS: [u16; PACKED.prelude_fns_len] = prefix(&PACKED.prelude_fns);

const COUNT: usize = DEFS.len();
const STR_CAP: usize = str_cap() + module_specs::EXTRA_STR_BYTES;
const LIST_CAP: usize = list_cap();

#[cfg_attr(mm_shipped, optimize(size))]
const fn str_cap() -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < COUNT {
        let d = &DEFS[i];
        n += d.name.len() + 1;
        if let Some(m) = d.module {
            n += m.len();
        }
        let mut j = 0;
        while j < d.params.len() {
            n += d.params[j].len();
            j += 1;
        }
        j = 0;
        while j < d.kwonly.len() {
            n += d.kwonly[j].len();
            j += 1;
        }
        i += 1;
    }
    n
}

#[cfg_attr(mm_shipped, optimize(size))]
const fn list_cap() -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < COUNT {
        n += DEFS[i].params.len() + DEFS[i].kwonly.len();
        i += 1;
    }
    n
}

#[derive(Clone, Copy)]
struct Signature {
    args: u16,
    nparams: u8,
    nkwonly: u8,
}

struct Packed {
    natives: [Native; COUNT],
    funcs: [NativeFn; COUNT],
    cold: [bool; COUNT],
    order: [u16; COUNT],
    blob: [u8; STR_CAP],
    blob_len: usize,
    lists: [Sref; LIST_CAP],
    lists_len: usize,
    sigs: [Signature; 256],
    sigs_len: usize,
    modules: [Sref; 64],
    modules_len: usize,
    // Const-eval search index: offsets plus one, zero for no match.
    latest: [u16; 256],
    previous: [u16; STR_CAP],
    owner_start: [u16; crate::types::NTYPES + 1],
    twins: [(u16, u16); TWINS],
    builtin_fns: [u16; COUNT],
    builtin_fns_len: usize,
    prelude_fns: [u16; COUNT],
    prelude_fns_len: usize,
    bundled: module_specs::PackedModules,
}

/// Functions in declaration order, except that every bundled module's
/// functions form a contiguous range. Method indices follow these.
const fn function_order() -> ([u16; COUNT], usize, core::ops::Range<u32>) {
    let mut order = [0; COUNT];
    let mut n = 0;
    let mut private = 0..0;
    let mut group = 0;
    while group <= module_specs::BUNDLED.len() {
        let mut i = 0;
        while i < COUNT {
            let d = &DEFS[i];
            if (d.owner.is_none() || is_unbound(d))
                && !matches!(d.module, Some(m) if str_eq(m, "_mm"))
                && module_specs::native_group(d.module) == group
            {
                order[n] = i as u16;
                n += 1;
            }
            i += 1;
        }
        if group == 0 {
            private = n as u32..n as u32;
            while let Some(name) = PRIVATE_NATIVES.name((private.end - private.start) as usize) {
                let mut i = 0;
                while i < COUNT {
                    let d = &DEFS[i];
                    if matches!(d.module, Some(m) if str_eq(m, "_mm")) && str_eq(d.name, name) {
                        assert!(d.owner.is_none());
                        break;
                    }
                    i += 1;
                }
                assert!(i < COUNT, "missing private native definition");
                order[n] = i as u16;
                n += 1;
                private.end += 1;
            }
            assert!(private.end - private.start <= u8::MAX as u32 + 1);
        }
        group += 1;
    }
    let mut i = 0;
    while i < COUNT {
        if matches!(DEFS[i].module, Some(m) if str_eq(m, "_mm")) {
            let mut p = private.start as usize;
            while p < private.end as usize && order[p] as usize != i {
                p += 1;
            }
            assert!(p < private.end as usize, "private native has no index");
        }
        i += 1;
    }
    (order, n, private)
}

const PRIVATE_NATIVES: mm_compile::bundled::Natives = mm_compile::bundled::Natives {
    datetime: cfg!(feature = "datetime"),
    asyncio: cfg!(feature = "asyncio"),
};
const FUNCTION_ORDER: ([u16; COUNT], usize, core::ops::Range<u32>) = function_order();
pub(crate) const PRIVATE_NATIVE_RANGE: core::ops::Range<u32> = FUNCTION_ORDER.2;

/// [`NATIVES`]' index of the function `name` of module `module`, found at
/// compile time (`u32::MAX` if none).
const fn function_index(module: &str, name: &str) -> u32 {
    let (order, functions, _) = &FUNCTION_ORDER;
    let mut i = 0;
    while i < *functions {
        let d = &DEFS[order[i] as usize];
        let m = match d.module {
            Some(m) => m,
            None => "",
        };
        if str_eq(m, module) && str_eq(d.name, name) {
            return i as u32;
        }
        i += 1;
    }
    u32::MAX
}

// Dispatch-only lookups into the existing packed table, not snapshot layout.
const fn builtin_index(name: &str) -> u32 {
    let idx = function_index("", name);
    assert!(idx != u32::MAX, "no native builtin with this name");
    idx
}

/// `_mm.rec_new`, a host class or record class's `__new__` (`Vm::build_host_class`, `Vm::record_class`).
pub(crate) const REC_NEW: u32 = function_index("_mm", "rec_new");
const _: () = assert!(REC_NEW != u32::MAX, "no native _mm.rec_new");

/// `_mm.host_field`, a host class field property getter (`Vm::build_host_class`).
pub(crate) const HOST_FIELD: u32 = function_index("_mm", "host_field");
const _: () = assert!(HOST_FIELD != u32::MAX, "no native _mm.host_field");

pub(crate) const SIGNATURE: u32 = function_index("_mm", "signature");
const _: () = assert!(SIGNATURE != u32::MAX, "no native _mm.signature");

// The index helpers are bound on first use, so they do not fill the prelude
// globals of sessions that never need user-defined index conversion.
pub(crate) const CLASS_SLOT: u32 = function_index("_prelude", "_class_slot");
pub(crate) const INDEX_CALLABLE: u32 = function_index("_prelude", "_index_callable");
pub(crate) const LOCALS: u32 = builtin_index("locals");
/// The natives `Vm::star_fold` folds a long `*` sequence into.
pub(crate) const MIN: u32 = builtin_index("min");
pub(crate) const MAX: u32 = builtin_index("max");
pub(crate) const HYPOT: u32 = function_index("math", "hypot");
const _: () = assert!(HYPOT != u32::MAX, "no native math.hypot");
const _: () = assert!(CLASS_SLOT != u32::MAX, "no native _prelude._class_slot");
const _: () = assert!(
    INDEX_CALLABLE != u32::MAX,
    "no native _prelude._index_callable"
);

/// How many methods have an unbound twin ([`table::UNBOUND`]).
const TWINS: usize = 2;

#[allow(
    clippy::large_const_arrays,
    long_running_const_eval,
    reason = "compile-time only: the statics above copy out what ships"
)]
const PACKED: Packed = pack();

#[cfg_attr(mm_shipped, optimize(size))]
const fn prefix<E: Copy, const N: usize, const M: usize>(a: &[E; M]) -> [E; N] {
    let mut out = [a[0]; N];
    let mut i = 0;
    while i < N {
        out[i] = a[i];
        i += 1;
    }
    out
}

/// Is `name` a type's that is a builtin name ([`T::is_builtin_name`])?
/// Compile-time only ([`pack`]).
const fn names_builtin_type(name: &str) -> bool {
    let mut i = 0;
    while i < crate::types::NTYPES {
        let t = crate::types::ALL[i];
        if t.is_builtin_name() && str_eq(t.name(), name) {
            return true;
        }
        i += 1;
    }
    false
}

/// Is `d` a method's unbound twin ([`table::UNBOUND`])?
const fn is_unbound(d: &Def) -> bool {
    matches!(d.module, Some(m) if m.is_empty())
}

/// The order of [`NATIVES`]: `a` (a method) before `b`?
#[cfg_attr(mm_shipped, optimize(size))]
const fn method_before(a: &Def, b: &Def) -> bool {
    let (Some(ta), Some(tb)) = (a.owner, b.owner) else {
        return false;
    };
    if ta as u8 != tb as u8 {
        return (ta as u8) < (tb as u8);
    }
    name_before(a.name.as_bytes(), b.name.as_bytes())
}

/// Shorter names first, then bytewise, as [`find_method`] searches.
#[cfg_attr(mm_shipped, optimize(size))]
const fn name_before(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return a.len() < b.len();
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
        i += 1;
    }
    false
}

#[cfg_attr(mm_shipped, optimize(size))]
const fn add_str(p: &mut Packed, s: &str) -> Sref {
    let b = s.as_bytes();
    if b.is_empty() {
        return Sref { off: 0, len: 0 };
    }
    let mut off = p.blob_len;
    let mut overlap = 0;
    let mut pos = p.latest[b[0] as usize];
    while pos != 0 {
        let at = (pos - 1) as usize;
        let left = p.blob_len - at;
        let n = if left < b.len() { left } else { b.len() };
        if n >= overlap {
            let mut j = 1;
            while j < n && p.blob[at + j] == b[j] {
                j += 1;
            }
            // The earliest full match stays canonical as the blob grows.
            // Failing that, reuse the longest matching suffix.
            if j == n {
                off = at;
                overlap = n;
            }
        }
        pos = p.previous[at];
    }

    assert!(off + b.len() <= u16::MAX as usize && b.len() <= u8::MAX as usize);
    if overlap != b.len() {
        let mut j = overlap;
        while j < b.len() {
            let at = off + j;
            let key = b[j] as usize;
            p.blob[at] = b[j];
            p.previous[at] = p.latest[key];
            p.latest[key] = (at + 1) as u16;
            j += 1;
        }
        p.blob_len = off + b.len();
    }
    Sref {
        off: off as u16,
        len: b.len() as u8,
    }
}

#[cfg_attr(mm_shipped, optimize(size))]
const fn add_list(p: &mut Packed, a: &[&str], b: &[&str]) -> u16 {
    let mut refs = [Sref { off: 0, len: 0 }; 16];
    let n = a.len() + b.len();
    assert!(n <= refs.len());
    let mut k = 0;
    while k < n {
        refs[k] = add_str(p, if k < a.len() { a[k] } else { b[k - a.len()] });
        k += 1;
    }
    let mut at = 0;
    while n > 0 && at + n <= p.lists_len {
        let mut j = 0;
        while j < n && p.lists[at + j].off == refs[j].off && p.lists[at + j].len == refs[j].len {
            j += 1;
        }
        if j == n {
            return at as u16;
        }
        at += 1;
    }
    let start = p.lists_len;
    let mut j = 0;
    while j < n {
        p.lists[start + j] = refs[j];
        j += 1;
    }
    p.lists_len += n;
    start as u16
}

const fn add_signature(p: &mut Packed, a: &[&str], b: &[&str]) -> u8 {
    let args = add_list(p, a, b);
    let mut i = 0;
    while i < p.sigs_len {
        let sig = p.sigs[i];
        if sig.args == args && sig.nparams as usize == a.len() && sig.nkwonly as usize == b.len() {
            return i as u8;
        }
        i += 1;
    }
    assert!(i < p.sigs.len());
    p.sigs[i] = Signature {
        args,
        nparams: a.len() as u8,
        nkwonly: b.len() as u8,
    };
    p.sigs_len += 1;
    i as u8
}

/// 1 + the index of module `m` in [`MODULES`].
#[cfg_attr(mm_shipped, optimize(size))]
const fn add_module(p: &mut Packed, m: &str) -> u8 {
    let r = add_str(p, m);
    let mut i = 0;
    while i < p.modules_len {
        if p.modules[i].off == r.off && p.modules[i].len == r.len {
            return (i + 1) as u8;
        }
        i += 1;
    }
    p.modules[i] = r;
    p.modules_len += 1;
    assert!(p.modules_len < u8::MAX as usize);
    (i + 1) as u8
}

#[allow(clippy::large_stack_arrays, reason = "evaluated at compile time only")]
#[cfg_attr(mm_shipped, optimize(size))]
const fn pack() -> Packed {
    let none = Sref { off: 0, len: 0 };
    let blank = Native {
        owner: None,
        min: 0,
        max: 0,
        module: 0,
        name_off: 0,
        name_len: 0,
        sig: 0,
    };
    let mut p = Packed {
        natives: [blank; COUNT],
        funcs: [cold_unlinked; COUNT],
        cold: [false; COUNT],
        order: [0; COUNT],
        blob: [0; STR_CAP],
        blob_len: 0,
        lists: [none; LIST_CAP],
        lists_len: 0,
        sigs: [Signature {
            args: 0,
            nparams: 0,
            nkwonly: 0,
        }; 256],
        sigs_len: 0,
        modules: [none; 64],
        modules_len: 0,
        latest: [0; 256],
        previous: [0; STR_CAP],
        owner_start: [0; crate::types::NTYPES + 1],
        twins: [(0, 0); TWINS],
        builtin_fns: [0; COUNT],
        builtin_fns_len: 0,
        prelude_fns: [0; COUNT],
        prelude_fns_len: 0,
        bundled: module_specs::PackedModules::EMPTY,
    };
    // The functions are already grouped; insertion-sort the methods.
    let (mut order, functions, _) = FUNCTION_ORDER;
    let mut n = functions;
    let mut i = 0;
    while i < COUNT {
        if DEFS[i].owner.is_some() && !is_unbound(&DEFS[i]) {
            let mut j = n;
            while j > functions && method_before(&DEFS[i], &DEFS[order[j - 1] as usize]) {
                order[j] = order[j - 1];
                j -= 1;
            }
            assert!(
                j == functions || method_before(&DEFS[order[j - 1] as usize], &DEFS[i]),
                "two methods of one type share a name"
            );
            order[j] = i as u16;
            n += 1;
        }
        i += 1;
    }
    assert!(COUNT <= u16::MAX as usize);
    p.order = order;
    let mut k = 0;
    while k < COUNT {
        let d = &DEFS[order[k] as usize];
        let name = add_str(&mut p, d.name);
        let module = match d.module {
            Some(m) => add_module(&mut p, m),
            None => 0,
        };
        p.natives[k] = Native {
            owner: d.owner,
            min: d.min,
            max: d.max,
            module,
            name_off: name.off,
            name_len: name.len,
            sig: add_signature(&mut p, d.params, d.kwonly),
        };
        p.funcs[k] = d.f;
        p.cold[k] = d.cold;
        // What a session start binds ([`BUILTIN_FNS`], [`PRELUDE_FNS`]).
        // `locals` is native for descriptor binding, but installed lazily.
        match (d.owner, d.module) {
            (None, None) if k as u32 != LOCALS && !names_builtin_type(d.name) => {
                p.builtin_fns[p.builtin_fns_len] = k as u16;
                p.builtin_fns_len += 1;
            }
            (None, Some(m))
                if str_eq(m, "_prelude") && !matches!(k as u32, CLASS_SLOT | INDEX_CALLABLE) =>
            {
                p.prelude_fns[p.prelude_fns_len] = k as u16;
                p.prelude_fns_len += 1;
            }
            (Some(_), Some(m)) => assert!(!str_eq(m, "_prelude"), "a method in module _prelude"),
            _ => {}
        }
        k += 1;
    }
    // Each type's run of methods.
    let mut t = 0;
    let mut k = functions;
    while t <= crate::types::NTYPES {
        while k < COUNT
            && match DEFS[order[k] as usize].owner {
                Some(o) => (o as usize) < t,
                None => false,
            }
        {
            k += 1;
        }
        p.owner_start[t] = k as u16;
        t += 1;
    }
    // Each unbound twin with the method it stands for: (method, twin).
    let mut n = 0;
    let mut u = 0;
    while u < functions {
        let d = &DEFS[order[u] as usize];
        if is_unbound(d) {
            let mut m = functions;
            while m < COUNT {
                let e = &DEFS[order[m] as usize];
                if !method_before(d, e) && !method_before(e, d) {
                    p.twins[n] = (m as u16, u as u16);
                    n += 1;
                }
                m += 1;
            }
        }
        u += 1;
    }
    assert!(n == TWINS, "every unbound twin names one method");
    // `call_native` skips the swap for a subclass instance below the first
    // method, so nothing there may be owned by a type the swap applies to.
    k = 0;
    while k < functions {
        if let Some(o) = p.natives[k].owner {
            assert!(
                !Vm::is_bx_type(o),
                "a boxed type's native among the functions"
            );
        }
        k += 1;
    }
    p.bundled = module_specs::pack(&mut p, &order, functions);
    p
}

/// Is builtin method `n` a class method (bound to the type, also when
/// looked up on an instance)?
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn is_classmethod(n: &Native) -> bool {
    matches!(
        (n.owner, n.name()),
        (Some(T::bytes), "fromhex")
            | (Some(T::str), "maketrans")
            | (Some(T::int), "from_bytes")
            | (Some(T::dict), "fromkeys")
            | (Some(T::object), "__init_subclass__")
    )
}

/// What a lookup along a class's MRO gives for method `f`: its unbound
/// twin when it has one. A plain `UnicodeDecodeError`'s `__init__` and
/// `__str__` are found in `BaseException`'s table (`Vm::method_owner`) and
/// go on to the type's own; found through a class (`Exception.__init__(e,
/// msg)`, `super().__init__`), where the type's own would have come first,
/// they are `BaseException`'s alone.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn unbound(f: u32) -> u32 {
    for &(m, u) in &TWIN_PAIRS {
        if u32::from(m) == f {
            return u32::from(u);
        }
    }
    f
}

/// The builtin with table index `i`.
#[must_use]
pub fn native(i: u32) -> Option<&'static Native> {
    NATIVES.get(i as usize)
}

/// The method `name` of builtin type `owner` (bool inherits int's).
#[must_use]
pub fn find_method(owner: T, name: &str) -> Option<u32> {
    method_index(owner, name.as_bytes())
}

/// [`find_method`] for a name's UTF-8 bytes: a binary search of the
/// type's run of [`NATIVES`].
#[inline(never)]
pub(crate) fn method_index(owner: T, name: &[u8]) -> Option<u32> {
    let t = owner as usize;
    let lo = *OWNER_START.get(t)? as usize;
    let hi = *OWNER_START.get(t + 1)? as usize;
    let at = NATIVES.get(lo..hi)?.binary_search_by(|n| {
        (n.name_len as usize)
            .cmp(&name.len())
            .then_with(|| n.name().as_bytes().cmp(name))
    });
    match at {
        Ok(k) => u32::try_from(lo + k).ok(),
        // bytearray shares bytes' read-only methods.
        Err(_) if owner == T::bytearray => method_index(T::bytes, name),
        // The builtin iterators share `callable_iterator`'s `__next__` and
        // `__iter__`.
        Err(_)
            if matches!(
                owner,
                T::list_iterator
                    | T::tuple_iterator
                    | T::str_iterator
                    | T::str_ascii_iterator
                    | T::bytes_iterator
                    | T::bytearray_iterator
                    | T::range_iterator
                    | T::dict_keyiterator
                    | T::dict_valueiterator
                    | T::dict_itemiterator
                    | T::dict_reversekeyiterator
                    | T::dict_reversevalueiterator
                    | T::dict_reverseitemiterator
                    | T::set_iterator
                    | T::enumerate
                    | T::zip
                    | T::list_reverseiterator
            ) =>
        {
            method_index(T::callable_iterator, name)
        }
        Err(_) => None,
    }
}

/// The methods of builtin type `owner`.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn methods_of(owner: T) -> &'static [Native] {
    let t = owner as usize;
    match (OWNER_START.get(t), OWNER_START.get(t + 1)) {
        (Some(&lo), Some(&hi)) => NATIVES.get(lo as usize..hi as usize).unwrap_or(&[]),
        _ => &[],
    }
}

/// `t.__dict__` for builtin type `t`: a new dict of its method-table
/// entries, as a lookup through the type gives them ([`unbound`]). CPython's is a read-only mappingproxy that also holds the
/// slot wrappers and data descriptors the table does not.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn type_dict(vm: &mut Vm, owner: T) -> Result<Value, Raised> {
    let d = vm.new_dict()?;
    // bytearray's own run after the bytes methods it shares (`method_index`).
    let runs: &[T] = if owner == T::bytearray {
        &[T::bytes, T::bytearray]
    } else {
        core::slice::from_ref(&owner)
    };
    for &o in runs {
        let t = o as usize;
        if let (Some(&lo), Some(&hi)) = (OWNER_START.get(t), OWNER_START.get(t + 1)) {
            for i in u32::from(lo)..u32::from(hi) {
                if let Some(n) = native(i) {
                    let k = vm.intern(n.name())?;
                    vm.dict_set(d, k, Value::native(unbound(i)))?;
                }
            }
        }
    }
    Ok(d)
}

/// The public attribute names CPython's `dir()` lists for a builtin type,
/// for "Did you mean" hints: its method table's public names, and the data
/// attributes the table does not hold.
#[must_use]
#[cfg_attr(mm_shipped, optimize(size))]
pub fn method_names(owner: T) -> Vec<&'static str> {
    let (table, data): (T, &[&str]) = match owner {
        T::str | T::list | T::dict | T::tuple | T::bytes | T::bytearray | T::set | T::frozenset => {
            (owner, &[])
        }
        T::int | T::bool => (T::int, &["denominator", "imag", "numerator", "real"]),
        T::float => (T::float, &["imag", "real"]),
        T::BaseException => (T::BaseException, &["args"]),
        T::range => (T::range, &["count", "index", "start", "step", "stop"]),
        T::Match => (
            T::Match,
            &[
                "endpos",
                "lastgroup",
                "lastindex",
                "pos",
                "re",
                "regs",
                "string",
            ],
        ),
        _ => return Vec::new(),
    };
    let shared = if table == T::bytearray {
        methods_of(T::bytes)
    } else {
        &[]
    };
    let mut names: Vec<&'static str> = methods_of(table)
        .iter()
        .chain(shared)
        .map(Native::name)
        .filter(|n| !n.starts_with('_'))
        .collect();
    names.extend_from_slice(data);
    names
}

/// Installs builtin names and type constructors.
pub(crate) fn install(vm: &mut Vm) -> Result<(), Raised> {
    let b = vm.code.builtins;
    for &i in &BUILTIN_FNS {
        let k = vm.intern_hot(NATIVES[usize::from(i)].name())?;
        vm.dict_set(b, k, Value::native(u32::from(i)))?;
    }
    for t in crate::types::ALL {
        if t.is_builtin_name() {
            // The type object's name, interned when it was made (`Vm::init`):
            // the string interning would find again, without the lookup.
            let v = vm.type_obj(t);
            let k = v.as_obj().map_or(Value::NONE, |r| vm.slot_hot(r, 0));
            vm.dict_set(b, k, v)?;
        }
    }
    for name in ["IOError", "EnvironmentError"] {
        let k = vm.intern_hot(name)?;
        let v = vm.type_obj(T::OSError);
        vm.dict_set(b, k, v)?;
    }
    for (name, v) in [
        ("Ellipsis", Value::ELLIPSIS),
        ("NotImplemented", Value::NOT_IMPLEMENTED),
        ("__debug__", Value::TRUE),
    ] {
        let k = vm.intern_hot(name)?;
        vm.dict_set(b, k, v)?;
    }
    // Code run without a `__name__` global sees the builtins module's.
    let k = vm.intern_hot("__name__")?;
    let v = vm.intern_hot("builtins")?;
    vm.dict_set(b, k, v)?;
    Ok(())
}

/// The constructor native of builtin type `t`.
pub(crate) fn ctor(t: T) -> Option<u32> {
    NATIVES
        .iter()
        .position(|n| {
            n.owner.is_none()
                && n.name() == t.name()
                && (n.module().is_none() || n.module() == Some("_mm"))
        })
        .and_then(|i| u32::try_from(i).ok())
}

// Keep the measured inline-accessor callers in this file. The hot-set
// inventory keys them by source file and function (tests/hot_accessors.rs).

impl Vm {
    /// Calls builtin `idx` after checking arity and binding keywords.
    /// Arguments: `npos` positional values from `base`, then one value per
    /// name in the `kwnames` tuple. `top` is free stack space.
    pub(crate) fn call_native(
        &mut self,
        idx: u32,
        base: u32,
        npos: u32,
        kwnames: Value,
        top: u32,
    ) -> Result<Value, Raised> {
        let Some(n) = native(idx) else {
            return Err(self.err(T::SystemError, "bad builtin"));
        };
        // A builtin type's method called on an instance of a subclass
        // works on the value the instance extends. The index test first:
        // most calls are functions, and it keeps them off the owner's load.
        if idx >= FIRST_METHOD
            && let Some(o) = n.owner
            && Vm::is_bx_type(o)
            && npos > 0
            && let Some(b) = self.backing_hot(self.exec.stack[base as usize])
            && !keeps_instance(n)
        {
            self.exec.stack[base as usize] = b;
        }
        let nkw = if kwnames == Value::NONE {
            0
        } else {
            u32::try_from(self.tuple_len(kwnames)).unwrap_or(0)
        };
        let direct = core::mem::take(&mut self.exec.direct_call);
        if nkw == 0 {
            self.check_arity(n, npos)?;
            let args = CallArgs {
                base,
                n: npos,
                kw: u32::MAX,
            };
            // Only the dispatch loop's own call re-runs the instruction.
            if direct && self.limits.fuel.is_some() && self.native_short(n, &args) {
                return Err(Raised);
            }
            let r = (self.modules.natives.funcs[idx as usize])(self, args);
            if r.is_err() && self.exec.slow {
                self.exec.slow = false;
                return self.hand_off(idx, n, args, direct);
            }
            if r.is_err() && direct && self.oom_retry(n, &args) {
                return Err(Raised);
            }
            return r;
        }
        if idx == const { builtin_index("enumerate") } {
            self.check_enumerate_keywords(npos, nkw, kwnames)?;
        }
        if n.params().iter().all(str::is_empty) && n.kwonly().is_empty() {
            // bytearray shares bytes' methods.
            let q = if n.owner == Some(T::bytes)
                && npos > 0
                && Vm::is_bytearray(self.exec.stack[base as usize])
            {
                format!("bytearray.{}", n.name())
            } else {
                qualname(n)
            };
            // Dunders of builtin types are slot wrappers in CPython.
            let msg = if n.owner.is_some()
                && n.name().starts_with("__")
                && n.name().ends_with("__")
                && !matches!(n.name(), "__init__" | "__new__")
            {
                format!("wrapper {}() takes no keyword arguments", n.name())
            } else if let (None, Some(m)) = (n.owner, n.module()) {
                // Module functions are named with their module.
                format!("{m}.{q}() takes no keyword arguments")
            } else if let (Some(t), "__init__") = (n.owner, n.name()) {
                format!("{}() takes no keyword arguments", t.name())
            } else {
                format!("{q}() takes no keyword arguments")
            };
            return Err(self.err(T::TypeError, &msg));
        }
        // The argument clinic counts every argument first (a method's
        // receiver aside, and naming the method bare).
        let recv = u32::from(n.owner.is_some());
        let total = u32::from(n.max) + u32::try_from(n.kwonly().len()).unwrap_or(0) - recv;
        if n.max != VAR && !n.kwonly().contains("**") && npos + nkw > total + recv {
            let q = method_name(n);
            // "keyword" when no positional was passed.
            let kind = if npos == recv { "keyword " } else { "" };
            let msg = takes_msg(
                &q,
                "at most",
                total as usize,
                kind,
                (npos + nkw - recv) as usize,
            );
            return Err(self.err(T::TypeError, &msg));
        }
        if npos == 0 && idx == const { builtin_index("sum") } {
            return Err(self.err(
                T::TypeError,
                "sum() takes at least 1 positional argument (0 given)",
            ));
        }
        if n.params().iter().all(str::is_empty) {
            // Positional-only parameters are counted before keywords match.
            self.check_arity(n, npos)?;
        }
        // Normalise into scratch space: positional, then keyword-only.
        let names = self.tuple_items(kwnames);
        let max_pos = if n.max == VAR {
            npos
        } else {
            u32::from(n.max).max(npos)
        };
        let nk = u32::try_from(n.kwonly().len()).unwrap_or(0);
        let need = (top + max_pos + nk) as usize + 1;
        self.ensure_stack(need)?;
        for i in 0..max_pos + nk {
            self.exec.stack[(top + i) as usize] = Value::UNDEFINED;
        }
        for i in 0..npos {
            self.exec.stack[(top + i) as usize] = self.exec.stack[(base + i) as usize];
        }
        let mut npos_out = npos;
        let mut extra: Option<Value> = None;
        for (k, name) in names.iter().enumerate() {
            let val = self.exec.stack[(base + npos + u32::try_from(k).unwrap_or(0)) as usize];
            let key = String::from(self.str_ref_hot(*name));
            if let Some(i) = n.params().iter().position(|p| !p.is_empty() && p == key) {
                let i = u32::try_from(i).unwrap_or(0);
                if i < npos {
                    return Err(self.rejected_keyword(n, npos, npos_out, top, &names[k..]));
                }
                self.exec.stack[(top + i) as usize] = val;
                npos_out = npos_out.max(i + 1);
            } else if let Some(j) = n.kwonly().iter().position(|p| p == key) {
                self.exec.stack[(top + max_pos + u32::try_from(j).unwrap_or(0)) as usize] = val;
            } else if n.kwonly().contains("**") {
                let d = if let Some(d) = extra {
                    d
                } else {
                    let d = self.new_dict_hot()?;
                    extra = Some(d);
                    d
                };
                self.dict_set(d, *name, val)?;
            } else {
                return Err(self.rejected_keyword(n, npos, npos_out, top, &names[k..]));
            }
        }
        if let Some(d) = extra
            && let Some(j) = n.kwonly().iter().position(|p| p == "**")
        {
            self.exec.stack[(top + max_pos + u32::try_from(j).unwrap_or(0)) as usize] = d;
        }
        self.check_bound(n, top, npos_out)?;
        let args = CallArgs {
            base: top,
            n: npos_out,
            kw: top + max_pos,
        };
        if !self.exec.consumed.is_empty() {
            self.exec.consumed.clear();
        }
        if direct && self.limits.fuel.is_some() && self.native_short(n, &args) {
            return Err(Raised);
        }
        let r = (self.modules.natives.funcs[idx as usize])(self, args);
        if r.is_err() && self.exec.slow {
            self.exec.slow = false;
            return self.hand_off(idx, n, args, direct);
        }
        // Out of memory that garbage may hold: called straight from `CALL`,
        // it may run again after a collection (`Vm::oom_retry`).
        if r.is_err() && direct && self.oom_retry(n, &args) {
            return Err(Raised);
        }
        r
    }
}

fn bi_int(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg_o(&a, 0);
    let base = vm.arg_o(&a, 1);
    if v == Value::UNDEFINED {
        if base != Value::UNDEFINED {
            return Err(vm.err(T::TypeError, "int() missing string argument"));
        }
        return Ok(Value::int(0).unwrap_or(Value::NONE));
    }
    if base != Value::UNDEFINED {
        let b = vm.ssize_arg(base)?;
        if !(b == 0 || (2..=36).contains(&b)) {
            return Err(vm.err(T::ValueError, "int() base must be >= 2 and <= 36, or 0"));
        }
        if !Vm::is_str(v) && !Vm::is_bytes_like(v) {
            return Err(vm.err(
                T::TypeError,
                "int() can't convert non-string with explicit base",
            ));
        }
        return vm.int_from_text(v, u32::try_from(b).unwrap_or(10));
    }
    if let Some(i) = vm.int_of_o(v) {
        return vm.new_int(i);
    }
    if Vm::is_heap_int(v) {
        return Ok(v);
    }
    let mut v = v;
    if vm.user_class(v).is_some() {
        // `__index__` only for a type without `__int__` (`Vm::num_backed`).
        let has_int = vm.num_backed(v);
        for (m, k) in [(Dn::Int, check::INT), (Dn::Index, check::INDEX)] {
            if m == Dn::Index && has_int {
                continue;
            }
            if let Some(r) = vm.dunder_call(v, m, &[], Cont::Check(k))? {
                return Ok(r);
            }
        }
        // A builtin-type subclass converts as its value.
        let b = vm.unbx_hot(v);
        if let Some(i) = vm.int_of_o(b) {
            return vm.new_int(i);
        }
        if Vm::is_heap_int(b) {
            return Ok(b);
        }
        v = b;
    }
    if let Some(f) = v.as_float() {
        if f.is_nan() {
            return Err(vm.err(T::ValueError, "cannot convert float NaN to integer"));
        }
        if f.is_infinite() {
            return Err(vm.err(T::OverflowError, "cannot convert float infinity to integer"));
        }
        return vm.new_big(&crate::bigint::Big::from_f64(f));
    }
    if Vm::is_str(v) || Vm::is_bytes_like(v) {
        return vm.int_from_text(v, 10);
    }
    Err(vm.err(
        T::TypeError,
        &format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            vm.type_name(v)
        ),
    ))
}

fn bi_str(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let v = vm.arg(&a, 0);
    if v == Value::UNDEFINED {
        return vm.intern_hot("");
    }
    let (enc, errs) = (vm.arg(&a, 1), vm.arg(&a, 2));
    if enc != Value::UNDEFINED || errs != Value::UNDEFINED {
        for (x, name) in [(enc, "encoding"), (errs, "errors")] {
            if x != Value::UNDEFINED && !Vm::is_str(x) {
                let msg = format!(
                    "str() argument '{name}' must be str, not {}",
                    vm.type_name(x)
                );
                return Err(vm.err(T::TypeError, &msg));
            }
        }
        if Vm::is_str(v) {
            return Err(vm.err(T::TypeError, "decoding str is not supported"));
        }
        if !Vm::is_bytes_like(v) {
            let msg = format!(
                "decoding to str: need a bytes-like object, {} found",
                vm.type_name(v)
            );
            return Err(vm.err(T::TypeError, &msg));
        }
        return vm.decode_bytes(v, enc, errs);
    }
    if Vm::is_str(v) {
        return Ok(v);
    }
    if let Some(i) = v.as_int() {
        return vm.int_text(i);
    }
    if let Some(b) = vm.str_backing(v) {
        return Ok(b);
    }
    let fl = vm.uflags(v);
    if fl & crate::class::f::STR != 0 {
        if let Some(r) = vm.dunder_call(v, Dn::Str, &[], Cont::Check(check::STR))? {
            return Ok(r);
        }
    } else if fl & crate::class::f::REPR != 0
        && !v.is_obj_kind(ty::EXC as u8)
        // A bytes or bytearray subclass's `str` is its value's repr
        // (CPython's `bytes_str`), not its own `__repr__`.
        && !vm.backing_hot(v).is_some_and(Vm::is_bytes_like)
        && let Some(r) = vm.dunder_call(v, Dn::Repr, &[], Cont::Check(check::REPR))?
    {
        return Ok(r);
    }
    let s = vm.stringify(v)?;
    vm.new_str(&s)
}

/// `BaseException.__init__` as a type gives it (`Exception.__init__(e,
/// ...)`): the arguments only, whatever exception `e` is ([`table::UNBOUND`]).
/// Another object is refused as CPython's slot wrapper refuses it, which
/// names the class the wrapper is of where this names `BaseException`.
fn exc_init_unbound(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let e = own_self(vm, &a, &[ty::EXC], T::BaseException, "__init__")?;
    let rest: Vec<Value> = (1..a.n).map(|i| vm.arg_o(&a, i)).collect();
    let t = vm.alloc_tuple_hot(&rest)?;
    if let Some(r) = e.as_obj() {
        vm.set_slot_hot(r, crate::vm::exc_slot::ARGS, t);
        // `NameError`, `AttributeError` and `ImportError` take keywords
        // (`super().__init__(msg, name=...)`); the others refuse them,
        // naming the instance's class as CPython does.
        let kw = vm.kwarg(&a, 0);
        if kw.is_obj_kind(ty::DICT as u8) && vm.dict_len(kw) > 0 {
            let kws = vm.dict_items_vec(kw);
            let c = vm.class_of(e);
            let name = String::from(vm.class_name(c));
            vm.exc_init_kwargs(e, &name, &kws)?;
        }
    }
    Ok(Value::NONE)
}

// ------------------------------------------------------- sort hot paths
/// `x < y` for two keys of sort kind `kind`, counting its walk visits (a
/// str comparison one, and one per 64 bytes compared). Str and other keys
/// spend them from `left`, the budget of the whole sort or run: past it
/// the keys need Python ([`crate::ops::OrdErr::Py`]), so items that
/// compare long, such as big ints or long texts, cannot hold one step
/// (docs/spec.md §5).
#[inline]
fn sort_lt(
    vm: &Vm,
    kind: i64,
    x: Value,
    y: Value,
    visits: &mut u64,
    left: &mut u32,
) -> Result<bool, crate::ops::OrdErr> {
    match kind {
        kind::INTS => {
            *visits += 1;
            Ok(x.as_int() < y.as_int())
        }
        kind::STRS => {
            let (p, q) = (vm.str_bytes_hot(x), vm.str_bytes_hot(y));
            let n = 1 + p.len().min(q.len()) / 64;
            let Some(rest) = u32::try_from(n).ok().and_then(|n| left.checked_sub(n)) else {
                return Err(crate::ops::OrdErr::Py);
            };
            *left = rest;
            *visits += n as u64;
            Ok(mm_core::bytes_cmp(p, q).is_lt())
        }
        kind::FLOATS => {
            // NaN is unordered: `<` is false either way, as in Python.
            *visits += 1;
            Ok(x.as_float() < y.as_float())
        }
        _ => {
            let before = *left;
            let r = vm.order_pure(x, y, 0, left);
            // (Long texts past the budget, `text_over`, are taken once
            // per sort step by the caller; the next comparison has none.)
            *visits += u64::from(before - *left);
            r.map(|o| o == Some(Ordering::Less))
        }
    }
}

/// Sorts builtin-typed values with `<`, stably; `TypeError` if unorderable.
/// One native step: callers sort at most [`SORT_SLICE`] visits' worth this
/// way, a `capped` one at most [`SORT_CAP`] visits comparing them (past
/// it, [`Vm::need_py`]), or need no safepoint (json's `sort_keys`).
pub(crate) fn sort_values(
    vm: &mut Vm,
    items: &mut [Value],
    reverse: bool,
    capped: bool,
) -> Result<(), Raised> {
    let mut failure: Option<crate::ops::OrdErr> = None;
    let mut visits = 0;
    let mut left = if capped { SORT_CAP } else { u32::MAX };
    {
        let res = NativeValues::copy(&mut vm.heap, items);
        let mut buf = vm.hx_hot(res)?;
        let kind = sort_kind(&items.iter().copied());
        let mut lt = sort_comparator(vm, kind, None, &mut visits, &mut left, &mut failure);
        merge_sort(items, &mut buf, reverse, &mut lt);
    }
    vm.burn(visits + vm.limits.text_over.take());
    if let Some(e) = failure {
        return Err(vm.order_error(e, "<"));
    }
    Ok(())
}

impl Vm {
    /// Starts a stable sort of list `xs` by the keys in list `keys` (as
    /// long; `xs` itself for a sort without `key=`): a bottom-up merge
    /// sort whose arrays and position live in a state list, so it can stop
    /// after any comparison. Runs the first slice.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn sort_by_keys(
        &mut self,
        xs: Value,
        keys: Value,
        reverse: bool,
    ) -> Result<Sorted, Raised> {
        let n = self.list_len_hot(xs);
        let kind = sort_kind(
            &self
                .seq_words(keys)
                .iter()
                .map(|&w| Value::from_bits(w).unwrap_or(Value::NONE)),
        );
        // The merge's two arrays, of the items or of their indexes into
        // `keys`: pass 0 fills `a` a run at a time from `xs`, which the
        // sort never writes, so this step does no work per item. `b` comes
        // when the merge passes start (`sort_more`).
        let a = self.list_of_len(n)?;
        let b = Value::NONE;
        let int = |i: usize| Value::int(i as i64).unwrap_or(Value::NONE);
        let st = self.new_list(&[
            a,
            b,
            int(0),
            int(0),
            int(0),
            int(n.min(1)),
            int(0),
            Value::from_bool(reverse),
            Value::int(kind).unwrap_or(Value::NONE),
            Value::FALSE,
        ])?;
        self.sort_more(xs, keys, st)
    }

    /// One slice of the sort [`Vm::sort_by_keys`] started, from state list
    /// `st`: `[a, b, pass, i, l, r, k, reverse, kind, waited]`, merging runs of
    /// `1 << pass` items of `a` (`b` on odd passes) into the other, the
    /// run pair at `i` with `l`, `r` and `k` its read and write positions;
    /// pass 0 sorts runs of `1 << SORT_RUN_BITS` items of `a` in place,
    /// from `i`.
    /// Stops after [`SORT_SLICE`] visits. The state is checked, never
    /// trusted: a mismatch is a `SystemError`.
    pub(crate) fn sort_more(
        &mut self,
        xs: Value,
        keys: Value,
        st: Value,
    ) -> Result<Sorted, Raised> {
        let w = self.seq_words(st);
        let get = |j: usize| {
            w.get(j)
                .and_then(|&x| Value::from_bits(x))
                .unwrap_or(Value::NONE)
        };
        let (a, b, rev, kind) = (
            get(0),
            get(1),
            get(7) == Value::from_bool(true),
            get(8).as_int().unwrap_or(-1),
        );
        let pos = |j: usize| get(j).as_int().and_then(|v| usize::try_from(v).ok());
        let n = self.list_len_hot(xs);
        let keyed = keys != xs;
        let (Some(mut pass), Some(i), Some(l), Some(r), Some(k)) =
            (pos(2), pos(3), pos(4), pos(5), pos(6))
        else {
            return Err(self.bad_sort());
        };
        // Whether the slice's allocation (`b`, or the room a slice writes)
        // did not fit and the sort waited for a collection: a failure again
        // before it fits stands (`Vm::oom_defer`).
        let mut waited = get(9) == Value::TRUE;
        // `b` is `NONE` until the merge passes start, so while `a` holds
        // the items (an even pass).
        let no_b = b == Value::NONE && pass % 2 == 0 && (pass <= SORT_RUN_BITS || pass >= FINISH_A);
        if w.len() != 10
            || !a.is_obj_kind(ty::LIST as u8)
            || !(no_b || b.is_obj_kind(ty::LIST as u8) && self.list_len_hot(b) == n)
            || !keys.is_obj_kind(ty::LIST as u8)
            || self.list_len_hot(a) != n
            || self.list_len_hot(keys) != n
            || !(kind::ANY..=kind::FLOATS).contains(&kind)
            || pass > FINISH_B
            || (pass != 0 && pass < SORT_RUN_BITS)
            || i.max(l).max(r).max(k) > n
            || !sort_at_ok(pass, [i, l, r, k], n, (rev, keyed))
            || b == a
            || [a, b].iter().any(|&t| t == xs || t == keys)
        {
            return Err(self.bad_sort());
        }
        let mut visits = 0u64;
        let mut at = [i, l, r, k];
        if pass == 0 {
            if let Some(done) =
                self.sort_pass0(xs, keys, a, st, n, rev, keyed, kind, at[0], &mut visits)?
            {
                return Ok(done);
            }
            pass = SORT_RUN_BITS;
            at = [0, 0, (1usize << pass).min(n), 0];
        }
        let mut b = b;
        // In u64: the finishing phases `FINISH_A` and `FINISH_B` are passes
        // past 31, which overflow `1usize << pass` on wasm32 (a panic with
        // overflow checks; a masked shift, by luck still `>= n`, without).
        if b == Value::NONE && (1u64 << pass) < n as u64 {
            // The second array comes at the start of a step of its own:
            // at up to 32 MiB, the system allocator may zero it as it
            // allocates it, as long a step as `a`'s.
            if visits > 0 {
                let int = |x: usize| Value::int(x as i64).unwrap_or(Value::NONE);
                let state = [int(pass), int(at[0]), int(at[1]), int(at[2]), int(at[3])];
                return self.sort_pause(st, visits, &state);
            }
            // An array that does not fit waits for a collection and the
            // next step, once, as a bulk operation's new table does: beside
            // 64 MB of garbage, `sorted(l)` of 4M ints raised at 256 MiB
            // [M, reviewer].
            b = match self.list_of_len(n) {
                Ok(b) => b,
                Err(e) => return self.sort_wait(st, waited, e, pass, at, 0),
            };
            if let Some(buf) = self.list_buf(st) {
                let res = self.heap.set_values(buf, 1, &[b]);
                self.hx_hot(res)?;
                let res = self.heap.set_values(buf, 9, &[Value::FALSE]);
                self.hx_hot(res)?;
            }
            waited = false;
        }
        let mut room = TAIL_SLICE;
        while (1u64 << pass) < n as u64 && visits < SORT_SLICE && room != 0 {
            let width = 1usize << pass;
            let (src, dst) = if pass % 2 == 0 { (a, b) } else { (b, a) };
            let (k0, start) = (at[3], at);
            // Admit this pass's output before doing any work on it.
            let mut out = NativeValues::default();
            let res = out.reserve(&mut self.heap, (n - k0).min(room));
            if let Err(e) = self.hx_hot(res) {
                return self.sort_wait(st, waited, e, pass, at, visits);
            }
            let stop = {
                let vm: &Vm = self;
                let s = vm.seq_words(src);
                let kw = keyed.then_some(vm.seq_words(keys));
                merge_slice(vm, s, kw, kind, width, &mut at, &mut out, room, &mut visits)
            };
            // Long texts compared past a walk's budget (`spend_text`).
            visits += self.limits.text_over.take();
            if let Merge::Oom = stop {
                // The slice again from where it started, after the wait.
                let res: Result<(), _> = Err(mm_core::Error::OutOfMemory);
                if let Err(e) = self.hx_hot(res) {
                    return self.sort_wait(st, waited, e, pass, start, visits);
                }
            }
            if let Some(dst) = self.list_buf(dst) {
                let res = self.heap.set_values(dst, k0 as u32, &out);
                self.hx_hot(res)?;
            }
            // The wait, if any, is over: this slice wrote its output.
            if waited && let Some(buf) = self.list_buf(st) {
                let res = self.heap.set_values(buf, 9, &[Value::FALSE]);
                self.hx_hot(res)?;
                waited = false;
            }
            match stop {
                Merge::Fail(e) => {
                    self.burn(visits);
                    return Ok(Sorted::Fail(e));
                }
                Merge::Paused => break,
                _ => {}
            }
            room -= out.len();
            pass += 1;
            at = [0, 0, (1usize << pass).min(n), 0];
        }
        if (1u64 << pass) < n as u64 {
            let int = |x: usize| Value::int(x as i64).unwrap_or(Value::NONE);
            let state = [int(pass), int(at[0]), int(at[1]), int(at[2]), int(at[3])];
            return self.sort_pause(st, visits, &state);
        }
        if pass < FINISH_A {
            pass = FINISH_A + pass % 2;
            at[0] = 0;
        }
        let done = if pass % 2 == 0 { a } else { b };
        self.sort_finish(xs, done, st, pass, n, rev, keyed, at[0], room, &mut visits)
    }
}

#[inline]
fn merge_lt(
    vm: &Vm,
    kind: i64,
    x: Value,
    y: Value,
    visits: &mut u64,
) -> Result<bool, crate::ops::OrdErr> {
    match kind {
        kind::INTS => Ok(x.as_int() < y.as_int()),
        kind::FLOATS => Ok(x.as_float() < y.as_float()),
        kind::STRS => {
            let (a, b) = (vm.str_bytes_hot(x), vm.str_bytes_hot(y));
            *visits += (a.len().min(b.len()) / 64) as u64;
            Ok(a < b)
        }
        _ => {
            let mut left = crate::dict::WALK;
            let r = vm.order_pure(x, y, 0, &mut left);
            *visits += u64::from(crate::dict::WALK - left).saturating_sub(1);
            r.map(|o| o == Some(Ordering::Less))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lists a session start reads hold the natives the rule names,
    /// in table order, stated here over the whole table.
    #[test]
    fn the_start_lists_hold_the_natives_a_session_binds() {
        let indices = |keep: &dyn Fn(&Native) -> bool| -> Vec<usize> {
            (0..NATIVES.len()).filter(|&i| keep(&NATIVES[i])).collect()
        };
        let builtins = indices(&|n| {
            n.owner.is_none()
                && n.module().is_none()
                && n.name() != "locals"
                && !crate::types::ALL
                    .iter()
                    .any(|t| t.name() == n.name() && t.is_builtin_name())
        });
        let prelude = indices(&|n| {
            n.module() == Some("_prelude") && !matches!(n.name(), "_class_slot" | "_index_callable")
        });
        let listed =
            |list: &[u16]| -> Vec<usize> { list.iter().map(|&i| usize::from(i)).collect() };
        assert_eq!(listed(&BUILTIN_FNS), builtins);
        assert_eq!(listed(&PRELUDE_FNS), prelude);
        assert!(!builtins.is_empty() && !prelude.is_empty());
    }
}
