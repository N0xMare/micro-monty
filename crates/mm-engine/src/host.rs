//! The host boundary: plain-data host values, host functions and host
//! modules, and conversions between host values and Python values
//! (docs/spec.md §10.1).
//!
//! A host function is an ordinary callable value. Calling it converts the
//! arguments to [`HostValue`]s (a value that cannot cross raises `TypeError`
//! before any round trip) and stops the dispatch loop with
//! [`Exit::HostCall`](crate::Exit::HostCall); every frame stays where it is,
//! so the call can happen at any depth.

use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Vm, exc_slot};
use alloc::{format, string::String, sync::Arc, vec::Vec};
use mm_core::Value;

/// Deepest nesting a host value may have in either direction, by default.
pub const MAX_HOST_DEPTH: u32 = 100;

/// The ceiling on [`HostArgs::max_depth`]: conversion recurses once per
/// level on the Rust stack.
pub(crate) const MAX_HOST_DEPTH_CEILING: u32 = 1000;

/// How host-call arguments (and completion values) convert to
/// [`HostValue`]s.
///
/// Conversion charges a lower bound of each value's compact JSON size
/// against `max_bytes` before copying it, so a small object graph that
/// shares sub-objects cannot expand into an unbounded host value. The
/// tree's Rust heap bytes are reserved from the session's memory limit
/// while it is built: past it a strict conversion raises `MemoryError`
/// (a completion value then has no host form), a lenient one stops with
/// [`Unconverted::TooLarge`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostArgs {
    /// Largest (lower-bound) compact JSON size of one call's arguments, in
    /// bytes. A value past the platform's address space means no limit.
    pub max_bytes: u64,
    /// Deepest nesting; the arguments themselves are at depth 0. Capped at
    /// 1000.
    pub max_depth: u32,
    /// Report what does not convert in place as [`HostValue::Unconverted`]
    /// and let the host decide, instead of raising before the call.
    pub lenient: bool,
}

impl Default for HostArgs {
    /// Strict, 16 MiB, [`MAX_HOST_DEPTH`].
    #[cfg_attr(mm_shipped, optimize(size))]
    fn default() -> Self {
        HostArgs {
            max_bytes: 16 << 20,
            max_depth: MAX_HOST_DEPTH,
            lenient: false,
        }
    }
}

/// Why part of a host-call argument did not convert ([`HostArgs::lenient`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unconverted {
    /// A value with no host form (a set, a function, ...): its type name
    /// and its `repr()`, cut short when the byte budget runs out.
    Opaque {
        /// `type(value).__name__`.
        type_name: String,
        /// `repr(value)`.
        repr: String,
    },
    /// A dict key that is not a `str`; the dict's remaining entries and
    /// everything after it are left out.
    KeyNotStr,
    /// A value nested deeper than [`HostArgs::max_depth`]; everything after
    /// it is left out.
    TooDeep,
    /// The byte budget ran out at a value of this type; everything after
    /// it is left out.
    TooLarge {
        /// `type(value).__name__`.
        type_name: String,
    },
}

/// Plain data that crosses the host boundary, copied by value.
///
/// Not exhaustive: a host matching on it keeps a wildcard arm, so a later
/// variant (a set, say) is not a breaking change.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum HostValue {
    /// `None`.
    None,
    /// A bool.
    Bool(bool),
    /// An int that fits `i64`.
    Int(i64),
    /// An int outside `i64`, in decimal.
    BigInt(String),
    /// A float.
    Float(f64),
    /// A str.
    Str(String),
    /// Bytes.
    Bytes(Vec<u8>),
    /// A list.
    List(Vec<HostValue>),
    /// A tuple (a named tuple is a [`HostValue::Record`]).
    Tuple(Vec<HostValue>),
    /// A dict with `str` keys, in insertion order.
    Dict(Vec<(String, HostValue)>),
    /// A named tuple: its type name and fields in order. The names follow
    /// `collections.namedtuple`'s rule without `rename`: each an identifier
    /// and not a keyword, field names not starting with `_`, not repeated
    /// and not the same after NFKC. Passed to Python with any other, it
    /// raises what `namedtuple` raises: `ValueError`, or `SyntaxError` for
    /// fields NFKC makes equal. A field name holding a character whose NFKC
    /// micro-monty does not carry is refused with `SyntaxError`, as the
    /// lexer refuses it in source.
    Record {
        /// The type name.
        name: String,
        /// Field names and values.
        fields: Vec<(String, HostValue)>,
    },
    /// An instance of a host class (`HostModule::classes` in the facade): its
    /// registered name and its fields in order. Value semantics: an
    /// immutable copy, never a reference to host state.
    Object {
        /// The class name as registered (`module.Class` or `Class`).
        class: String,
        /// Field names and values.
        fields: Vec<(String, HostValue)>,
    },
    /// Part of a host-call argument that did not convert; only with
    /// [`HostArgs::lenient`], and never accepted back.
    Unconverted(Unconverted),
}

impl HostValue {
    /// Owned buffers after cloning, whose capacities equal their lengths.
    /// Check depth before the derived Clone can recurse on the Rust stack.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn clone_bytes(&self, depth: u32, max_depth: &mut u32) -> Option<u64> {
        if matches!(
            self,
            Self::List(_)
                | Self::Tuple(_)
                | Self::Dict(_)
                | Self::Record { .. }
                | Self::Object { .. }
        ) {
            if depth >= MAX_HOST_DEPTH_CEILING {
                return None;
            }
            *max_depth = (*max_depth).max(depth + 1);
        }
        let mut fields = |fields: &[(String, HostValue)]| {
            fields
                .iter()
                .try_fold(size_of_val(fields) as u64, |bytes, (key, value)| {
                    Some(bytes + key.len() as u64 + value.clone_bytes(depth + 1, max_depth)?)
                })
        };
        Some(match self {
            Self::BigInt(s) | Self::Str(s) => s.len() as u64,
            Self::Bytes(b) => b.len() as u64,
            Self::List(items) | Self::Tuple(items) => items.iter().try_fold(
                (items.len() * size_of::<HostValue>()) as u64,
                |bytes, value| Some(bytes + value.clone_bytes(depth + 1, max_depth)?),
            )?,
            Self::Dict(items) => fields(items)?,
            Self::Record {
                name,
                fields: items,
            }
            | Self::Object {
                class: name,
                fields: items,
            } => name.len() as u64 + fields(items)?,
            Self::Unconverted(Unconverted::Opaque { type_name, repr }) => {
                (type_name.len() + repr.len()) as u64
            }
            Self::Unconverted(Unconverted::TooLarge { type_name }) => type_name.len() as u64,
            _ => 0,
        })
    }
}

/// The Python exception class a host error raises.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostErrorKind {
    /// `Exception` (the default).
    #[default]
    Exception,
    /// `ValueError`.
    ValueError,
    /// `TypeError`.
    TypeError,
    /// `KeyError`.
    KeyError,
    /// `IndexError`.
    IndexError,
    /// `LookupError`.
    LookupError,
    /// `AttributeError`.
    AttributeError,
    /// `RuntimeError`.
    RuntimeError,
    /// `NotImplementedError`.
    NotImplementedError,
    /// `OSError`.
    OSError,
    /// `TimeoutError`.
    TimeoutError,
    /// `ZeroDivisionError`.
    ZeroDivisionError,
    /// `NameError`.
    NameError,
    /// `PermissionError`.
    PermissionError,
    /// `FileNotFoundError`.
    FileNotFoundError,
    /// `FileExistsError`.
    FileExistsError,
    /// `IsADirectoryError`.
    IsADirectoryError,
    /// `NotADirectoryError`.
    NotADirectoryError,
}

/// The kind ↔ class table.
const KINDS: [(HostErrorKind, T); 18] = [
    (HostErrorKind::Exception, T::Exception),
    (HostErrorKind::ValueError, T::ValueError),
    (HostErrorKind::TypeError, T::TypeError),
    (HostErrorKind::KeyError, T::KeyError),
    (HostErrorKind::IndexError, T::IndexError),
    (HostErrorKind::LookupError, T::LookupError),
    (HostErrorKind::AttributeError, T::AttributeError),
    (HostErrorKind::RuntimeError, T::RuntimeError),
    (HostErrorKind::NotImplementedError, T::NotImplementedError),
    (HostErrorKind::OSError, T::OSError),
    (HostErrorKind::TimeoutError, T::TimeoutError),
    (HostErrorKind::ZeroDivisionError, T::ZeroDivisionError),
    (HostErrorKind::NameError, T::NameError),
    (HostErrorKind::PermissionError, T::PermissionError),
    (HostErrorKind::FileNotFoundError, T::FileNotFoundError),
    (HostErrorKind::FileExistsError, T::FileExistsError),
    (HostErrorKind::IsADirectoryError, T::IsADirectoryError),
    (HostErrorKind::NotADirectoryError, T::NotADirectoryError),
];

impl HostErrorKind {
    /// The kind for a Python class name (`"ValueError"`), if listed.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn from_name(name: &str) -> Option<HostErrorKind> {
        KINDS
            .iter()
            .find(|(_, t)| t.name() == name)
            .map(|(k, _)| *k)
    }

    /// The Python class name.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn name(self) -> &'static str {
        Self::class(self).name()
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn class(self) -> T {
        KINDS
            .iter()
            .find(|(k, _)| *k == self)
            .map_or(T::Exception, |(_, t)| *t)
    }

    pub(crate) fn code(self) -> u8 {
        KINDS
            .iter()
            .position(|(k, _)| *k == self)
            .and_then(|i| u8::try_from(i).ok())
            .unwrap_or(0)
    }

    pub(crate) fn from_code(c: u8) -> Option<HostErrorKind> {
        KINDS.get(c as usize).map(|(k, _)| *k)
    }
}

/// A failed host call: raised in Python as `kind(message)`, or as an
/// instance of a host exception class.
///
/// With [`HostError::class`] or [`HostError::data`] set, the exception
/// also has the attributes `tool` (the call name) and `data` (the payload,
/// or `None`).
#[derive(Clone, Debug, PartialEq)]
pub struct HostError {
    /// The exception class, unless [`HostError::class`] names one.
    pub kind: HostErrorKind,
    /// The message (the exception's single argument).
    pub message: String,
    /// A payload: the exception's `data` attribute.
    pub data: Option<HostValue>,
    /// A host exception class (the facade's `HostModule::exceptions`) by
    /// its registered name, `module.Name` or `Name` for the builtins
    /// module; it replaces `kind`.
    pub class: Option<String>,
}

impl HostError {
    /// `kind(message)`, with no payload or host class.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn new(kind: HostErrorKind, message: impl Into<String>) -> HostError {
        HostError {
            kind,
            message: message.into(),
            data: None,
            class: None,
        }
    }
}

/// What became of a host call ([`Vm::call_log`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CallStatus {
    /// The host returned a value.
    Returned,
    /// The host raised an error.
    Raised,
    /// The host has not answered yet: the cell is stopped at the call, or
    /// waits on its future.
    Pending,
    /// The cell ended (completed, raised or was cancelled) before the
    /// host answered: an unawaited or abandoned future.
    Abandoned,
}

impl CallStatus {
    const ALL: [CallStatus; 4] = [
        CallStatus::Pending,
        CallStatus::Returned,
        CallStatus::Raised,
        CallStatus::Abandoned,
    ];

    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn code(self) -> u8 {
        match self {
            CallStatus::Pending => 0,
            CallStatus::Returned => 1,
            CallStatus::Raised => 2,
            CallStatus::Abandoned => 3,
        }
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn from_code(c: u8) -> Option<CallStatus> {
        Self::ALL.get(c as usize).copied()
    }
}

/// One host call of the cell: `(call id, function id, status)`.
pub(crate) type CallEntry = (u64, u32, CallStatus);

/// A call of a host function, as the engine reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct HostCall {
    /// The call id; increases monotonically per session.
    pub id: u64,
    /// The function's id ([`Vm::host_id`]): stable per name for the
    /// session's lifetime, snapshots included.
    pub function: u32,
    /// The function: its registered name, or `module.name` for a host
    /// module's function.
    pub name: String,
    /// Positional arguments.
    pub args: Vec<HostValue>,
    /// Keyword arguments, in call order.
    pub kwargs: Vec<(String, HostValue)>,
}

/// How a parameter of a host function is passed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParamKind {
    /// By position or by keyword (the default).
    #[default]
    PositionalOrKeyword,
    /// By keyword only (after `*`).
    KeywordOnly,
    /// `*args`: only in the untyped form `(*args, **kwargs)`
    /// ([`HostSignature::any`]).
    VarPositional,
    /// `**kwargs`: only in the untyped form `(*args, **kwargs)`.
    VarKeyword,
}

impl ParamKind {
    pub(crate) fn code(self) -> u8 {
        match self {
            ParamKind::PositionalOrKeyword => 0,
            ParamKind::KeywordOnly => 1,
            ParamKind::VarPositional => 2,
            ParamKind::VarKeyword => 3,
        }
    }

    pub(crate) fn from_code(c: u8) -> Option<ParamKind> {
        match c {
            0 => Some(ParamKind::PositionalOrKeyword),
            1 => Some(ParamKind::KeywordOnly),
            2 => Some(ParamKind::VarPositional),
            3 => Some(ParamKind::VarKeyword),
            _ => None,
        }
    }
}

/// A parameter of a [`HostSignature`]. Build it with
/// `..HostParam::default()` for the fields you leave out, so later fields
/// do not break your code.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostParam {
    /// The name: an ASCII identifier, not a Python keyword, not starting
    /// with `_host`.
    pub name: String,
    /// A type annotation as Python text (`str`, `int | None`,
    /// `list[str]`, a host class name), or empty for `Any`. It is checked
    /// at the call when every `|` part is one of `None`, `str`, `bytes`,
    /// `bool`, `int`, `float` (also accepts `int`), `list`/`tuple`
    /// (either), `dict` or a defined host class; otherwise it only appears
    /// in the stubs.
    pub annotation: String,
    /// The default value; positional parameters with defaults come last.
    pub default: Option<HostValue>,
    /// How it is passed.
    pub kind: ParamKind,
}

/// A host function or host class method.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostSignature {
    /// The bare name (the module comes from [`HostModule::name`]). Untyped
    /// functions of the builtins module may also use the dotted names of
    /// the OS hooks (`os.getenv`, `Path.read_text`).
    pub name: String,
    /// The parameters, keyword-only ones last (a method's `self` is
    /// implicit). Exactly `*args, **kwargs` makes the function untyped
    /// ([`HostSignature::any`]).
    pub params: Vec<HostParam>,
    /// The return annotation for the stubs (not checked); empty for `Any`.
    pub returns: String,
    /// The docstring: `__doc__`, `help()` and the stubs.
    pub doc: String,
    /// Whether a typed function also accepts one positional `dict` as its
    /// keyword arguments: `f({'path': 'a', 'limit': 3})` binds as
    /// `f(path='a', limit=3)`, then checks the annotations as usual.
    /// Off by default: it is ambiguous for a function whose only
    /// parameter is itself a dict. Untyped functions ignore it (they
    /// report a dict as given).
    pub dict_as_kwargs: bool,
}

impl HostSignature {
    /// An untyped host function, `name(*args: Any, **kwargs: Any) -> Any`:
    /// its call reports the arguments as given, keyword arguments in
    /// `kwargs`.
    #[must_use]
    pub fn any(name: &str) -> Self {
        let param = |name: &str, kind| HostParam {
            name: String::from(name),
            annotation: String::new(),
            default: None,
            kind,
        };
        HostSignature {
            name: String::from(name),
            params: alloc::vec![
                param("args", ParamKind::VarPositional),
                param("kwargs", ParamKind::VarKeyword),
            ],
            returns: String::new(),
            doc: String::new(),
            dict_as_kwargs: false,
        }
    }

    /// Whether this is the untyped form `(*args, **kwargs)`.
    #[must_use]
    pub fn is_untyped(&self) -> bool {
        matches!(
            self.params.as_slice(),
            [a, k] if a.kind == ParamKind::VarPositional && k.kind == ParamKind::VarKeyword
        )
    }
}

/// A host class: plain data with named fields whose methods are host
/// functions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostClass {
    /// The bare class name.
    pub name: String,
    /// Field names and annotations (for the stubs), in order.
    pub fields: Vec<(String, String)>,
    /// Methods, all typed: a call reports `<class>.<method>` (with the
    /// module prefix) with the instance (as [`HostValue::Object`]) as the
    /// first argument, then the parameters.
    pub methods: Vec<HostSignature>,
    /// The docstring.
    pub doc: String,
}

/// A host exception class: a subclass of `base` that cells can catch by
/// name (`except ToolError as e:`). A [`HostError`] whose `class` names it
/// raises an instance whose `tool` attribute is the call name and `data`
/// the error's payload; both are `None` on instances built in Python.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostException {
    /// The bare class name.
    pub name: String,
    /// The built-in exception class it derives from (default
    /// `Exception`).
    pub base: HostErrorKind,
    /// The docstring.
    pub doc: String,
}

/// Everything the host defines in one module, given to `Session::define`
/// as a whole. Plain data: build it once and define it in every session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostModule {
    /// `""` for the builtins (visible in every cell, shadowable by
    /// globals), else the module name for `import`; a dotted name is a
    /// submodule, also an attribute of its parent.
    pub name: String,
    /// Host functions: typed, or untyped ([`HostSignature::any`]).
    pub functions: Vec<HostSignature>,
    /// Host classes.
    pub classes: Vec<HostClass>,
    /// Constant attributes.
    pub constants: Vec<(String, HostValue)>,
    /// Exception classes for [`HostError::class`].
    pub exceptions: Vec<HostException>,
}

impl HostModule {
    /// Module `name` (`""` for the builtins) of untyped functions.
    #[must_use]
    pub fn untyped(name: &str, functions: &[&str]) -> Self {
        HostModule {
            name: String::from(name),
            functions: functions.iter().map(|f| HostSignature::any(f)).collect(),
            ..HostModule::default()
        }
    }

    /// Non-constant attribute names in definition order: functions,
    /// classes, exceptions.
    pub(crate) fn attr_names(&self) -> impl Iterator<Item = &str> {
        self.functions
            .iter()
            .map(|f| f.name.as_str())
            .chain(self.classes.iter().map(|c| c.name.as_str()))
            .chain(self.exceptions.iter().map(|e| e.name.as_str()))
    }
}

/// `module.attr`, or `attr` for the builtins module.
fn host_key(module: &str, attr: &str) -> String {
    if module.is_empty() {
        String::from(attr)
    } else {
        format!("{module}.{attr}")
    }
}

/// One alternative a typed host function's parameter accepts
/// ([`HostBindParam::checks`]): `isinstance` of the type (`Float` also
/// takes `int`, `Sequence` is `list` or `tuple`), `None`, or a host class
/// by the `_host_defs` keys it may have, looked up at the call (once per
/// define, `Vm::host_class_of`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostCheck {
    /// `None`.
    None,
    /// `str`.
    Str,
    /// `bytes`.
    Bytes,
    /// `bool`.
    Bool,
    /// `int`.
    Int,
    /// `int` or `float`.
    Float,
    /// `list` or `tuple`.
    Sequence,
    /// `dict`.
    Dict,
    /// A host class, by the `_host_defs` keys it may have, the first one
    /// defined as a class at the call taken; none: the parameter is not
    /// checked.
    Class(Vec<String>),
}

/// A parameter of a [`HostBinding`].
#[derive(Clone, Debug, PartialEq)]
pub struct HostBindParam {
    /// The name.
    pub name: String,
    /// After `*`.
    pub keyword_only: bool,
    /// The default, if any.
    pub default: Option<HostValue>,
    /// The annotation as the `TypeError` names it.
    pub annotation: String,
    /// What the parameter accepts; empty: anything.
    pub checks: Vec<HostCheck>,
}

/// A typed host function or method as [`Vm::define_host_module`] makes it: a
/// host function whose call binds its arguments as a Python function of
/// `params` would (CPython's rules and messages), checks them, and reports
/// every parameter positionally, in order.
#[derive(Clone, Debug, PartialEq)]
pub struct HostBinding {
    /// The call name, and the `_host_defs` key of a function.
    pub call: String,
    /// `__name__`.
    pub name: String,
    /// `__qualname__`, and the name its errors give.
    pub qualname: String,
    /// The `_host_defs` key of the class it is a method of; its receiver
    /// is then the first parameter.
    pub method_of: Option<String>,
    /// The parameters, a method's receiver first, keyword-only ones last.
    pub params: Vec<HostBindParam>,
    /// One dict after the receiver binds as the keyword arguments.
    pub dict_as_kwargs: bool,
}

/// A host module as [`Vm::define_host_module`] defines it.
#[derive(Clone, Copy)]
pub struct HostDefinition<'a> {
    /// The module definition.
    pub module: &'a HostModule,
    /// Its typed functions and methods, in the order their ids follow.
    pub typed: &'a [HostBinding],
    /// The call names whose ids the definition returns, in order.
    pub calls: &'a [String],
}

/// A host module registered by the embedder.
#[doc(hidden)]
pub struct RegisteredHostModule {
    /// Module definition.
    pub def: HostModule,
    /// Arc allocation and exact-sized, immutable child buffers.
    pub bytes: u64,
    /// Reserve enough traversal workspace to restore at the same limit.
    pub scratch: u64,
}

/// Exact owned bytes and max `HostValue` nesting depth of a cloned
/// [`RegisteredHostModule`], matching `snapshot::read_host_module`.
#[cfg_attr(mm_shipped, optimize(size))]
fn sig_bytes(f: &HostSignature, max_depth: &mut u32) -> Option<u64> {
    let mut bytes =
        (f.name.len() + f.returns.len() + f.doc.len() + f.params.len() * size_of::<HostParam>())
            as u64;
    for p in &f.params {
        bytes += (p.name.len() + p.annotation.len()) as u64;
        if let Some(d) = &p.default {
            bytes += d.clone_bytes(0, max_depth)?;
        }
    }
    Some(bytes)
}

#[cfg_attr(mm_shipped, optimize(size))]
fn host_module_bytes(m: &HostModule) -> Option<(u64, u32)> {
    let mut max_depth = 0;
    let mut bytes = (size_of::<RegisteredHostModule>()
        + 2 * size_of::<usize>()
        + m.name.len()
        + m.functions.len() * size_of::<HostSignature>()
        + m.classes.len() * size_of::<HostClass>()
        + m.constants.len() * size_of::<(String, HostValue)>()
        + m.exceptions.len() * size_of::<HostException>()) as u64;
    for f in &m.functions {
        bytes += sig_bytes(f, &mut max_depth)?;
    }
    for c in &m.classes {
        bytes += (c.name.len()
            + c.doc.len()
            + c.fields.len() * size_of::<(String, String)>()
            + c.methods.len() * size_of::<HostSignature>()) as u64;
        for (f, a) in &c.fields {
            bytes += (f.len() + a.len()) as u64;
        }
        for meth in &c.methods {
            bytes += sig_bytes(meth, &mut max_depth)?;
        }
    }
    for (k, v) in &m.constants {
        bytes += k.len() as u64 + v.clone_bytes(0, &mut max_depth)?;
    }
    for e in &m.exceptions {
        bytes += (e.name.len() + e.doc.len()) as u64;
    }
    Some((bytes, max_depth))
}

/// `HOSTFN` slots.
#[doc(hidden)]
pub mod hostfn_slot {
    /// The name host calls carry.
    pub const CALL_NAME: u32 = 3;
    /// The raw word with the function id.
    pub const ID: u32 = 4;
    /// A typed host function's binding table ([`super::Vm::typed_hostfn`]),
    /// else `None`.
    pub const BINDING: u32 = 2;
}

impl Vm {
    /// The id of host function `call_name`: the one it had, else the next.
    ///
    /// # Errors
    ///
    /// A pending `MemoryError` if the id table cannot grow.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn host_id(&mut self, call_name: &str) -> Result<u32, Raised> {
        if let Some(id) = self.find_host_id(call_name) {
            return Ok(id);
        }
        self.new_host_id(call_name)
    }

    /// The ids of host functions `call_names`, in order, each given as
    /// [`Vm::host_id`] gives it, through one `Vm::host_id_index` instead
    /// of a scan of the id table per name, which made a large module's
    /// define quadratic.
    ///
    /// # Errors
    ///
    /// A pending `MemoryError` if the id table cannot grow; the ids before
    /// it are kept, as one [`Vm::host_id`] at a time keeps them.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn host_ids_of(&mut self, call_names: &[String]) -> Result<Vec<u32>, Raised> {
        let mut index = self.host_id_index(call_names.len());
        let mut ids = Vec::with_capacity(call_names.len());
        for c in call_names {
            ids.push(self.indexed_host_id(&mut index, c)?);
        }
        Ok(ids)
    }

    /// The id table indexed by name ([`mm_core::name_index`]) for a batch
    /// of [`Vm::indexed_host_id`] lookups that add at most `more` names.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_id_index(&self, more: usize) -> Vec<u32> {
        let mut index = mm_core::name_index(self.host.host_ids.len() + more);
        for (i, name) in self.host.host_ids.iter().enumerate() {
            let slot = mm_core::name_slot(&index, name, &|at| self.host_id_name(at));
            if index[slot] == u32::MAX {
                index[slot] = u32::try_from(i).unwrap_or(u32::MAX);
            }
        }
        index
    }

    /// [`Vm::host_id`] of `call_name` through `index`
    /// ([`Vm::host_id_index`]), which it keeps current.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn indexed_host_id(&mut self, index: &mut [u32], call_name: &str) -> Result<u32, Raised> {
        let slot = mm_core::name_slot(index, call_name, &|at| self.host_id_name(at));
        if index[slot] != u32::MAX {
            return Ok(index[slot]);
        }
        let id = self.new_host_id(call_name)?;
        index[slot] = id;
        Ok(id)
    }

    /// The next id, for `call_name`, which has none.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn new_host_id(&mut self, call_name: &str) -> Result<u32, Raised> {
        let grow = if self.host.host_ids.len() == self.host.host_ids.capacity() {
            self.host.host_ids.len().max(4)
        } else {
            0
        };
        self.reserve_code((call_name.len() + grow * size_of::<String>()) as u64)?;
        let pushed = self.host.host_ids.try_reserve_exact(grow).is_ok();
        if pushed {
            self.host.host_ids.push(call_name.into());
        }
        self.reserve_code(0)?;
        if !pushed {
            return Err(self.err(T::MemoryError, ""));
        }
        Ok(u32::try_from(self.host.host_ids.len() - 1).unwrap_or(u32::MAX))
    }

    /// The id host function `call_name` has, if it has one.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn find_host_id(&self, call_name: &str) -> Option<u32> {
        let i = self.host.host_ids.iter().position(|n| **n == *call_name)?;
        u32::try_from(i).ok()
    }

    /// The call name of host function id `id`.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn host_id_name(&self, id: u32) -> Option<&str> {
        self.host.host_ids.get(id as usize).map(String::as_str)
    }

    /// Defines host module `d.module` (dotted names are submodules, reachable
    /// as attributes of their parent; `""` is the builtins), replacing any
    /// earlier definition whole, and returns the ids of `d.calls`. Run it
    /// between cells. Its classes and exception classes are built directly as
    /// `ty::CLASS` objects, then the typed functions `d.typed` describes
    /// (`Vm::typed_hostfn`, in order, so their ids follow it; a method goes on
    /// its class), replacing what the module defined in the prelude's
    /// `_host_defs`, which the module's attributes are then looked up in. The
    /// entries live in the heap, so they ride in snapshots; `reset` gives the
    /// definition again.
    ///
    /// All or nothing: on an error the earlier definition, its `_host_defs`
    /// entries, the builtins and imported copies stay as they were. Only
    /// what nothing reads stays: ids given to new call names (stable per
    /// name) and interned names.
    ///
    /// # Errors
    ///
    /// A pending exception: a `MemoryError` or a `RecursionError` for a
    /// constant or default nested too deep.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn define_host_module(&mut self, d: HostDefinition<'_>) -> Result<Vec<u32>, Raised> {
        // First, so a heap the last cell left at its wall is collected
        // before anything here allocates. What the definition then
        // releases (stale definitions, the module's imported copy) is left
        // to the next start: the bindings below allocate (`Heap::idle`).
        self.prepare_cell();
        self.heap.idle_collected = false;
        self.host.host_classes.clear();
        let module = d.module.name.as_str();
        let mut made = Vec::with_capacity(d.module.classes.len() + d.module.exceptions.len());
        if !d.module.classes.is_empty() {
            // Fetch shared prelude helpers once per define, only when classes exist.
            let helpers = [
                self.prelude_fn("_host_repr")?,
                self.prelude_fn("_host_setattr")?,
                self.prelude_fn("_host_delattr")?,
            ];
            for c in &d.module.classes {
                let k = self.intern(&host_key(module, &c.name))?;
                let cls = self.build_host_class(module, c, helpers)?;
                made.push((k, cls));
            }
        }
        for e in &d.module.exceptions {
            let k = self.intern(&host_key(module, &e.name))?;
            let cls = self.build_host_exception(module, e)?;
            made.push((k, cls));
        }
        let pg = self.code.prelude_globals;
        let dk = self.intern("_host_defs")?;
        let live = if let Some(defs) = self.dict_get_str(pg, dk) {
            defs
        } else {
            let defs = self.new_dict()?;
            self.dict_set(pg, dk, defs)?;
            defs
        };
        let stale = |vm: &Vm, k: Value| {
            Vm::is_str(k) && vm.str_ref(k).rsplit_once('.').map_or("", |(m, _)| m) == module
        };
        let items = self.dict_items_vec(live);
        // A definition that adds nothing to the table and has nothing in
        // it (a module of plain host functions, as a worker's builtins
        // are) leaves the table as it is: a copy per define and reset cost
        // a recorded session about 25k Ir [M].
        if made.is_empty() && d.typed.is_empty() && !items.iter().any(|&(k, _)| stale(self, k)) {
            return self.define_staged(d, live, &made);
        }
        // Otherwise a copy without the module's entries is staged, so a
        // failure puts the live table back whole. Nothing collects before
        // the next run, so the table not installed stays intact meanwhile.
        let defs = self.new_dict()?;
        for (k, v) in items {
            if !stale(self, k) {
                self.dict_set(defs, k, v)?;
            }
        }
        self.dict_set(pg, dk, defs)?;
        let done = self.define_staged(d, defs, &made);
        if done.is_err() {
            let _ = self.dict_set(pg, dk, live);
        }
        done
    }

    /// Builds a host class (`HostModule::classes`) directly as a `tuple`
    /// subclass with native `__new__` (`REC_NEW`) and field properties
    /// (`HOST_FIELD`), plus the three shared prelude helpers (`__repr__`,
    /// `__setattr__`, `__delattr__`).
    #[cfg_attr(mm_shipped, optimize(size))]
    fn build_host_class(
        &mut self,
        module: &str,
        c: &HostClass,
        helpers: [Value; 3],
    ) -> Result<Value, Raised> {
        let name = self.intern(&c.name)?;
        let ns = self.new_dict()?;
        let shown_mod = self.intern(if module.is_empty() {
            "builtins"
        } else {
            module
        })?;
        let mk = self.intern("__module__")?;
        self.dict_set(ns, mk, shown_mod)?;
        let qk = self.intern("__qualname__")?;
        self.dict_set(ns, qk, name)?;
        if !c.doc.is_empty() {
            let dk = self.intern("__doc__")?;
            let dv = self.new_str(&c.doc)?;
            self.dict_set(ns, dk, dv)?;
        }
        let mut fvals = Vec::with_capacity(c.fields.len());
        for (f, _) in &c.fields {
            fvals.push(self.intern(f)?);
        }
        let field_names = self.alloc_tuple(&fvals)?;
        for attr in ["_fields", "__match_args__"] {
            let k = self.intern(attr)?;
            self.dict_set(ns, k, field_names)?;
        }
        let hck = self.intern("__host_class__")?;
        let hcv = self.intern(&host_key(module, &c.name))?;
        self.dict_set(ns, hck, hcv)?;
        let spec = self.alloc_tuple(&[name, field_names])?;
        let new = self.new_bound(Value::native(crate::builtins::REC_NEW), spec)?;
        let nk = self.intern("__new__")?;
        self.dict_set(ns, nk, new)?;
        let getter_fn = Value::native(crate::builtins::HOST_FIELD);
        for (i, &fk) in fvals.iter().enumerate() {
            let index = self.new_int(i64::try_from(i).unwrap_or(i64::MAX))?;
            let get = self.new_bound(getter_fn, index)?;
            let p = {
                let res = self.heap.alloc_init(
                    ty::PROPERTY,
                    0,
                    &[get, Value::NONE, Value::NONE, Value::NONE],
                    &[],
                );
                self.hx(res)
            }?;
            self.dict_set(ns, fk, Value::from_ref(p, ty::PROPERTY as u8))?;
        }
        for (attr, v) in [
            ("__repr__", helpers[0]),
            ("__setattr__", helpers[1]),
            ("__delattr__", helpers[2]),
        ] {
            let k = self.intern(attr)?;
            self.dict_set(ns, k, v)?;
        }
        let tuple = self.type_obj(T::tuple);
        self.new_class(name, &[tuple], ns)
    }

    /// Builds a host exception class (`HostModule::exceptions`) directly as a
    /// subclass of `e.base` with `tool = None` and `data = None`.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn build_host_exception(&mut self, module: &str, e: &HostException) -> Result<Value, Raised> {
        let name = self.intern(&e.name)?;
        let ns = self.new_dict()?;
        let shown_mod = self.intern(if module.is_empty() {
            "builtins"
        } else {
            module
        })?;
        let mk = self.intern("__module__")?;
        self.dict_set(ns, mk, shown_mod)?;
        let qk = self.intern("__qualname__")?;
        self.dict_set(ns, qk, name)?;
        for attr in ["tool", "data"] {
            let k = self.intern(attr)?;
            self.dict_set(ns, k, Value::NONE)?;
        }
        if !e.doc.is_empty() {
            let dk = self.intern("__doc__")?;
            let dv = self.new_str(&e.doc)?;
            self.dict_set(ns, dk, dv)?;
        }
        let base = self.type_obj(e.base.class());
        self.new_class(name, &[base], ns)
    }

    /// [`Vm::define_host_module`] once `_host_defs` is staged as `defs`:
    /// adds the module's classes (`made`) and typed functions to it, gives
    /// `d.calls` their ids, then registers the module.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn define_staged(
        &mut self,
        d: HostDefinition<'_>,
        defs: Value,
        made: &[(Value, Value)],
    ) -> Result<Vec<u32>, Raised> {
        // The classes first: a typed function's default may be an instance
        // of one (`Vm::host_class` finds it here).
        for &(k, v) in made {
            self.dict_set(defs, k, v)?;
        }
        let mut index = self.host_id_index(d.typed.len());
        for b in d.typed {
            let id = self.indexed_host_id(&mut index, &b.call)?;
            let f = self.typed_hostfn(b, id)?;
            let Some(class) = &b.method_of else {
                let k = self.intern(&b.call)?;
                self.dict_set(defs, k, f)?;
                continue;
            };
            let c = made
                .iter()
                .find(|(k, _)| Vm::is_str(*k) && self.str_ref(*k) == class.as_str())
                .map(|&(_, c)| c);
            let Some(c) = c.filter(|&c| Vm::is_class(c)) else {
                return Err(self.err(T::SystemError, "host method of no class"));
            };
            let k = self.intern(&b.name)?;
            self.class_setattr(c, k, f)?;
        }
        for &(_, v) in made {
            self.mark_shared(v);
        }
        let ids = self.host_ids_of(d.calls)?;
        self.register_host_module(d.module)?;
        Ok(ids)
    }

    /// Registers host module `def`, replacing any earlier definition whole:
    /// every step that can fail comes before the first change, and the
    /// builtins' new entries are taken back if one does not fit. An imported
    /// copy is rebuilt.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn register_host_module(&mut self, def: &HostModule) -> Result<(), Raised> {
        let name = def.name.as_str();
        let Some((bytes, max_depth)) = host_module_bytes(def) else {
            return Err(self.err(
                T::RecursionError,
                "maximum recursion depth exceeded while registering a host module",
            ));
        };
        let scratch = u64::from(max_depth) * crate::snapshot::HOST_FRAME_BYTES;
        let reserved_scratch = self
            .host
            .host_modules
            .iter()
            .map(|m| m.scratch)
            .max()
            .unwrap_or(0);
        let grow = self.host.host_modules.len() == self.host.host_modules.capacity()
            && !self.host.host_modules.iter().any(|m| m.def.name == name);
        // The old definition remains live until replacement succeeds. Charge
        // the temporary new clone as well, not just the eventual size difference.
        self.reserve_code(
            bytes
                + scratch.saturating_sub(reserved_scratch)
                + if grow {
                    size_of::<Arc<RegisteredHostModule>>() as u64
                } else {
                    0
                },
        )?;
        // Where each prefix of a dotted name ends, the name's own end last.
        let prefixes = || {
            name.match_indices('.')
                .map(|(i, _)| i)
                .chain(core::iter::once(name.len()))
        };
        let result = (|| {
            // Intern all prefixes before changing any imported module. Slices
            // avoid a second, growing copy of a dotted module name.
            for end in prefixes() {
                self.intern(&name[..end])?;
            }
            if grow {
                self.host
                    .host_modules
                    .try_reserve_exact(1)
                    .map_err(|_| self.err(T::MemoryError, "memory limit exceeded"))?;
            }
            let module = Arc::new(RegisteredHostModule {
                def: def.clone(),
                bytes,
                scratch,
            });
            // The builtins module: its attributes are builtins, made and
            // set before anything else changes.
            let b = self.code.builtins;
            let nattrs = def.functions.len() + def.classes.len() + def.exceptions.len();
            let mut set = Vec::with_capacity(if name.is_empty() {
                nattrs + def.constants.len()
            } else {
                0
            });
            if name.is_empty() {
                for f in def.attr_names() {
                    let v = self.new_hostfn(f, f)?;
                    set.push((self.intern(f)?, v));
                }
                for (k, h) in &def.constants {
                    let v = self.py_value(h)?;
                    set.push((self.intern(k)?, v));
                }
                self.dict_set_all(b, &mut set)?;
            }
            // Nothing below fails.
            let old = self
                .host
                .host_modules
                .iter()
                .position(|m| m.def.name == name);
            let old = old.map(|i| self.host.host_modules.remove(i));
            self.host.host_modules.push(module);
            if let Some(old) = old
                && name.is_empty()
            {
                // The old names the new definition does not set, through an
                // index of the new ones (no scan per name: a large builtins
                // module redefined would be quadratic).
                let new_names: Vec<&str> = def
                    .attr_names()
                    .chain(def.constants.iter().map(|(k, _)| k.as_str()))
                    .collect();
                let at = |j: u32| new_names.get(j as usize).copied();
                let mut index = mm_core::name_index(new_names.len());
                for (i, &n) in new_names.iter().enumerate() {
                    let slot = mm_core::name_slot(&index, n, &at);
                    index[slot] = u32::try_from(i).unwrap_or(u32::MAX);
                }
                for k in old
                    .def
                    .attr_names()
                    .chain(old.def.constants.iter().map(|(k, _)| k.as_str()))
                {
                    if index[mm_core::name_slot(&index, k, &at)] == u32::MAX
                        && let Some(k) = self.find_interned(k)
                    {
                        let _ = self.dict_del(b, k);
                    }
                }
            }
            for end in prefixes() {
                if let Some(key) = self.find_interned(&name[..end]) {
                    let _ = self.dict_del(self.modules.modules, key);
                }
            }
            self.code.ics.fill(crate::vm::Ic::Empty);
            Ok(())
        })();
        // Release the temporary reservation after either commit or rollback.
        let _ = self.reserve_code(0);
        result
    }

    /// Sets `d[k] = v` for every pair of `set`, or for none: a store that
    /// does not fit takes back the ones before it (an existing key gets
    /// its value back in place; nothing grows). Each pair stored keeps the
    /// key's value before it in place of `v` (`UNDEFINED`: none), so the
    /// take-back needs no list of its own.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn dict_set_all(&mut self, d: Value, set: &mut [(Value, Value)]) -> Result<(), Raised> {
        self.dict_grow_for(d, set.len())?;
        for i in 0..set.len() {
            let (k, v) = set[i];
            let was = self.dict_lookup_str(d, k).unwrap_or(Value::UNDEFINED);
            if let Err(e) = self.dict_set(d, k, v) {
                for &(k, w) in set[..i].iter().rev() {
                    let _ = if w == Value::UNDEFINED {
                        self.dict_del(d, k).map(drop)
                    } else {
                        self.dict_set(d, k, w)
                    };
                }
                return Err(e);
            }
            set[i].1 = was;
        }
        Ok(())
    }

    /// The host function `call_name` reports, as `name`: what the embedder
    /// defined under `call_name` with a signature or as a class
    /// ([`Vm::define_host_module`]), else a plain host function.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn new_hostfn(&mut self, name: &str, call_name: &str) -> Result<Value, Raised> {
        match self.host_def(call_name) {
            Some(v) => Ok(v),
            None => self.raw_hostfn(name, call_name),
        }
    }

    /// The value defined for `key` in the prelude's `_host_defs`.
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_def(&self, key: &str) -> Option<Value> {
        let defs =
            self.dict_get_str(self.code.prelude_globals, self.find_interned("_host_defs")?)?;
        self.dict_get_str(defs, self.find_interned(key)?)
    }

    /// A host function that is not looked up in `_host_defs`.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn raw_hostfn(&mut self, name: &str, call_name: &str) -> Result<Value, Raised> {
        let id = self.host_id(call_name)?;
        let n = self.intern(name)?;
        let c = self.intern(call_name)?;
        let r = {
            let res =
                self.heap
                    .alloc_init(ty::HOSTFN, 0, &[n, n, Value::NONE, c], &[u64::from(id)]);
            self.hx(res)
        }?;
        Ok(Value::from_ref(r, ty::HOSTFN as u8))
    }

    /// The host function binding `b` describes. Its table is a tuple in
    /// the `BINDING` slot, so images keep it as they keep any object:
    /// `(names, argc, defaults, kwdefaults, checks, flags)`, `checks` one
    /// item per parameter, `None` or `(annotation, alternative...)` (an
    /// alternative is a [`HostCheck`] code, a class key or a tuple of the
    /// keys a class may have), `flags` bit 0 `dict_as_kwargs`, bit 1 a
    /// method.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn typed_hostfn(&mut self, b: &HostBinding, id: u32) -> Result<Value, Raised> {
        let mut names = Vec::with_capacity(b.params.len());
        let mut checks = Vec::with_capacity(b.params.len());
        let mut defaults = Vec::new();
        let mut kwdefaults = Value::NONE;
        for p in &b.params {
            let name = self.intern(&p.name)?;
            names.push(name);
            if let Some(d) = &p.default {
                let v = self.py_value(d)?;
                if p.keyword_only {
                    if kwdefaults == Value::NONE {
                        kwdefaults = self.new_dict()?;
                    }
                    self.dict_set(kwdefaults, name, v)?;
                } else {
                    defaults.push(v);
                }
            }
            if p.checks.is_empty() {
                checks.push(Value::NONE);
                continue;
            }
            let mut alts = Vec::with_capacity(p.checks.len() + 1);
            alts.push(self.new_str(&p.annotation)?);
            for c in &p.checks {
                let code = match c {
                    HostCheck::None => 0,
                    HostCheck::Str => 1,
                    HostCheck::Bytes => 2,
                    HostCheck::Bool => 3,
                    HostCheck::Int => 4,
                    HostCheck::Float => 5,
                    HostCheck::Sequence => 6,
                    HostCheck::Dict => 7,
                    HostCheck::Class(keys) => {
                        let mut k = Vec::with_capacity(keys.len());
                        for key in keys {
                            k.push(self.intern(key)?);
                        }
                        alts.push(match k.as_slice() {
                            [one] => *one,
                            _ => self.alloc_tuple(&k)?,
                        });
                        continue;
                    }
                };
                alts.push(Value::int(code).unwrap_or(Value::NONE));
            }
            checks.push(self.alloc_tuple(&alts)?);
        }
        let argc = b.params.iter().filter(|p| !p.keyword_only).count();
        let flags = i64::from(b.dict_as_kwargs) | (i64::from(b.method_of.is_some()) << 1);
        let table = [
            self.alloc_tuple(&names)?,
            Value::int(i64::try_from(argc).unwrap_or(0)).unwrap_or(Value::NONE),
            if defaults.is_empty() {
                Value::NONE
            } else {
                self.alloc_tuple(&defaults)?
            },
            kwdefaults,
            self.alloc_tuple(&checks)?,
            Value::int(flags).unwrap_or(Value::NONE),
        ];
        let table = self.alloc_tuple(&table)?;
        let n = self.intern(&b.name)?;
        let q = self.intern(&b.qualname)?;
        let c = self.intern(&b.call)?;
        let r = {
            let res = self
                .heap
                .alloc_init(ty::HOSTFN, 0, &[n, q, table, c], &[u64::from(id)]);
            self.hx(res)
        }?;
        let f = Value::from_ref(r, ty::HOSTFN as u8);
        // Named and refused as a builtin function in every message, as the
        // `_mm.signature` functions it replaces were (`Vm::type_name`).
        self.mark_shared(f);
        Ok(f)
    }

    /// Binds a typed host function's arguments (`npos` from `args`, then
    /// the keywords `kwnames` names) as [`Vm::bind_args`] does a Python
    /// function's, from `scratch` up, and checks them: the parameters'
    /// place and count, or `None` for an untyped host function.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_bind(
        &mut self,
        callee: Value,
        args: usize,
        npos: usize,
        kwnames: Value,
        scratch: usize,
    ) -> Result<Option<(usize, usize)>, Raised> {
        let table = self.vslot_hot(callee, hostfn_slot::BINDING);
        if !table.is_obj_kind(ty::TUPLE as u8) {
            return Ok(None);
        }
        let part = |vm: &Vm, i: u32| vm.vslot(table, i);
        let names = part(self, 0);
        let total = self.tuple_len(names);
        let argc = usize::try_from(part(self, 1).as_int().unwrap_or(0)).unwrap_or(0);
        let (defaults, kwdefaults) = (part(self, 2), part(self, 3));
        let flags = part(self, 5).as_int().unwrap_or(0);
        let nkw = if kwnames == Value::NONE {
            0
        } else {
            self.tuple_len(kwnames)
        };
        let base = scratch.max(args + npos + nkw);
        self.ensure_stack(base + total + 1)?;
        // `dict_as_kwargs`: `f(d)` binds as `f(**d)`.
        let skip = usize::from(flags & 2 != 0);
        let dict = if flags & 1 != 0 && npos == skip + 1 && nkw == 0 {
            let d = self.exec.stack[args + skip];
            if d.is_obj_kind(ty::DICT as u8) {
                Some(d)
            } else {
                self.backing(d).filter(|b| b.is_obj_kind(ty::DICT as u8))
            }
        } else {
            None
        };
        let ndef = if defaults == Value::NONE {
            0
        } else {
            self.tuple_len(defaults)
        };
        if dict.is_none() && nkw == 0 && total == argc && npos <= argc && argc - npos <= ndef {
            // Positional, the rest from the defaults: the binder's result
            // without its bookkeeping, as for a Python function's call.
            for i in 0..npos {
                self.exec.stack[base + i] = self.exec.stack[args + i];
            }
            for i in npos..argc {
                let j = u32::try_from(ndef - (argc - i)).unwrap_or(u32::MAX);
                self.exec.stack[base + i] = self.vslot(defaults, j);
            }
        } else {
            let names: Vec<String> = self
                .tuple_items(names)
                .into_iter()
                .map(|v| String::from(self.str_ref(v)))
                .collect();
            let spec = mm_compile::bytecode::ParamSpec {
                argcount: u32::try_from(argc).unwrap_or(0),
                kwonly: u32::try_from(total - argc).unwrap_or(0),
                ..mm_compile::bytecode::ParamSpec::default()
            };
            let mut pos: Vec<Value> = self.exec.stack[args..args + npos].to_vec();
            let mut kws: Vec<(Value, Value)> = Vec::new();
            if kwnames != Value::NONE {
                for (k, n) in self.tuple_items(kwnames).into_iter().enumerate() {
                    kws.push((n, self.exec.stack[args + npos + k]));
                }
            }
            if let Some(d) = dict {
                pos.truncate(skip);
                for (k, v) in self.dict_items_vec(d) {
                    if !Vm::is_str(k) {
                        return Err(self.err(T::TypeError, "keywords must be strings"));
                    }
                    kws.push((k, v));
                }
            }
            let qualname = String::from(self.str_ref(self.vslot(callee, 1)));
            self.bind_params(
                &qualname, &names, &spec, defaults, kwdefaults, &pos, &kws, base, None,
            )?;
        }
        let checks = part(self, 4);
        for i in 0..total {
            let c = self.vslot(checks, u32::try_from(i).unwrap_or(u32::MAX));
            if c == Value::NONE {
                continue;
            }
            let v = self.exec.stack[base + i];
            let n = self.tuple_len(c);
            if (1..n).any(|j| self.host_check(v, self.vslot(c, u32::try_from(j).unwrap_or(0)))) {
                continue;
            }
            let msg = format!(
                "{}() argument '{}' must be {}, not {}",
                self.str_ref(self.vslot(callee, 1)),
                self.str_ref(self.vslot(names, u32::try_from(i).unwrap_or(0))),
                self.str_ref(self.vslot(c, 0)),
                self.type_name(v)
            );
            return Err(self.err(T::TypeError, &msg));
        }
        Ok(Some((base, total)))
    }

    /// Whether `v` is what alternative `a` of a binding's check accepts.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_check(&mut self, v: Value, a: Value) -> bool {
        let is = |t: T| self.instance_of(v, self.type_obj(t));
        match a.as_int() {
            Some(0) => v == Value::NONE,
            Some(1) => is(T::str),
            Some(2) => is(T::bytes),
            Some(3) => is(T::bool),
            Some(4) => is(T::int),
            Some(5) => is(T::int) || is(T::float),
            Some(6) => is(T::list) || is(T::tuple),
            Some(_) => is(T::dict),
            None => self.host_class_check(v, a),
        }
    }

    /// Whether `v` is an instance of the host class that alternative `a`
    /// names now, or no module defines that class (the parameter is then
    /// not checked, as one whose annotation names no class). Out of line
    /// (and [`Vm::host_class_of`] with it, for wasm-opt), so
    /// `Vm::call_value`, which inlines the binder, is as it was without the
    /// class lookup.
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_class_check(&mut self, v: Value, a: Value) -> bool {
        self.host_class_of(a).is_none_or(|c| self.instance_of(v, c))
    }

    /// [`Vm::check_class`] through `host_classes`, which keeps the answer
    /// until the next define.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_class_of(&mut self, a: Value) -> Option<Value> {
        if let Some(&(_, c)) = self.host.host_classes.iter().find(|&&(k, _)| k == a) {
            return (c != Value::NONE).then_some(c);
        }
        let c = self.check_class(a);
        // Only a cache: without room it is not kept.
        if self.host.host_classes.try_reserve(1).is_ok() {
            self.host.host_classes.push((a, c.unwrap_or(Value::NONE)));
        }
        c
    }

    /// The host class a check's alternative `a` names now: its key's, or
    /// the first of its keys' defined as a class.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn check_class(&self, a: Value) -> Option<Value> {
        // Interned keys: looked up by value, without hashing a copy.
        let defs =
            self.dict_get_str(self.code.prelude_globals, self.find_interned("_host_defs")?)?;
        let class = |k: Value| self.dict_get_str(defs, k).filter(|c| Vm::is_class(*c));
        if Vm::is_str(a) {
            return class(a);
        }
        self.tuple_items(a).into_iter().find_map(class)
    }

    /// The host call for `callee(args...)`: converts the arguments or raises.
    /// After a lenient conversion stops, the remaining arguments are `None`
    /// placeholders, so the host still sees how many there were.
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn host_call(
        &mut self,
        callee: Value,
        args: usize,
        npos: usize,
        kwnames: Value,
        scratch: usize,
    ) -> Result<HostCall, Raised> {
        let (args, npos, kwnames) = match self.host_bind(callee, args, npos, kwnames, scratch)? {
            Some((base, n)) => (base, n, Value::NONE),
            None => (args, npos, kwnames),
        };
        let function =
            u32::try_from(self.vslot_raw_of(callee, hostfn_slot::ID)).unwrap_or(u32::MAX);
        let name = self.vslot_hot(callee, hostfn_slot::CALL_NAME);
        if let Some(hook) = self.host.call_hook {
            return hook(self, function, name, args, npos, kwnames);
        }
        self.host_call_fallback(function, name, args, npos, kwnames)
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_arg(
        &mut self,
        v: Value,
        func: &str,
        conv: &mut Conversion,
    ) -> Result<HostValue, Raised> {
        if conv.stopped.is_some() {
            return Ok(HostValue::None);
        }
        self.host_value(v, func, conv)
    }

    /// Sets how host-call arguments and completion values convert.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn set_host_args(&mut self, args: HostArgs) {
        self.host.host_args = HostArgs {
            max_depth: args.max_depth.min(MAX_HOST_DEPTH_CEILING),
            ..args
        };
    }

    /// `v` as a host value. A strict conversion raises `TypeError`,
    /// `RecursionError` or `ValueError` (the byte budget); a lenient one
    /// puts an [`Unconverted`] in place, and containers stop at the first
    /// one that is not [`Unconverted::Opaque`].
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_value(
        &mut self,
        v: Value,
        func: &str,
        conv: &mut Conversion,
    ) -> Result<HostValue, Raised> {
        // One loop over the containers open, so nesting up to `max_depth`
        // (at most 1000) costs charged heap, not Rust stack.
        let mut open: Vec<Open> = Vec::new();
        let mut next = Some(v);
        let mut done = None;
        loop {
            if let Some(x) = next.take() {
                let depth = u32::try_from(open.len()).unwrap_or(u32::MAX);
                match self.host_open(x, func, depth, conv)? {
                    Opened::Value(h) => done = Some(h),
                    Opened::Open(o) => open.push(o),
                }
            }
            let Some(top) = open.last_mut() else {
                return Ok(done.unwrap_or(HostValue::None));
            };
            if let Some(h) = done.take() {
                top.accept(h);
            }
            match self.host_next(top, func, conv)? {
                Some(x) => next = Some(x),
                None => {
                    if let Some(o) = open.pop() {
                        conv.held = conv.held.saturating_sub(o.copies());
                        done = Some(o.finish());
                    }
                }
            }
        }
    }

    /// Starts converting `x` at nesting `depth`: its value, or the
    /// container to fill.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_open(
        &mut self,
        x: Value,
        func: &str,
        depth: u32,
        conv: &mut Conversion,
    ) -> Result<Opened, Raised> {
        if depth > conv.args.max_depth {
            return self.host_too_deep(conv).map(Opened::Value);
        }
        if let Some(r) = self.host_leaf(x, func, conv) {
            return r.map(Opened::Value);
        }
        // Each container charges its slots, the items copied out for its
        // level and its place on the open stack.
        let frame = size_of::<Open>();
        if let Some((c, back, fields)) = self.record_parts(x) {
            // The byte budget counts a dict of the fields; memory also
            // counts the one name kept by the resulting Record or Object.
            let class = self
                .find_interned("__host_class__")
                .and_then(|k| self.class_lookup(c, k))
                .filter(|n| Vm::is_str(*n));
            let name = class.unwrap_or_else(|| self.vslot(c, crate::class::cls::NAME));
            let n = self.seq_words(back).len();
            let copies = frame + n * (size_of::<Value>() + size_of::<String>());
            let kept = n * size_of::<(String, HostValue)>() + self.str_ref(name).len();
            let cost = n.saturating_sub(1) + 2;
            if let Some(marker) = self.charge(x, func, conv, cost, kept + copies)? {
                return Ok(Opened::Value(marker));
            }
            let (names, items) = self.record_copy(back, fields);
            let out = Vec::with_capacity(items.len().min(conv.room()));
            return Ok(Opened::Open(Open::Record {
                x,
                fields: names.into_iter().zip(items),
                out,
                key: String::new(),
                name: String::from(self.str_ref(name)),
                object: class.is_some(),
                copies,
            }));
        }
        if x.is_obj_kind(ty::LIST as u8) || x.is_obj_kind(ty::TUPLE as u8) {
            let n = self.seq_words(x).len();
            let copies = frame + n * size_of::<Value>();
            let slots = n * size_of::<HostValue>();
            let cost = n.saturating_sub(1) + 2;
            if let Some(marker) = self.charge(x, func, conv, cost, slots + copies)? {
                return Ok(Opened::Value(marker));
            }
            let items = self.seq_items(x).unwrap_or_default();
            let out = Vec::with_capacity(items.len().min(conv.room()));
            return Ok(Opened::Open(Open::Seq {
                tuple: x.is_obj_kind(ty::TUPLE as u8),
                items: items.into_iter(),
                out,
                copies,
            }));
        }
        if x.is_obj_kind(ty::DICT as u8) {
            let n = self.dict_live_len(x);
            let copies = frame + n * size_of::<(Value, Value)>();
            let slots = n * size_of::<(String, HostValue)>();
            let cost = n.saturating_sub(1) + 2;
            if let Some(marker) = self.charge(x, func, conv, cost, slots + copies)? {
                return Ok(Opened::Value(marker));
            }
            let items = self.dict_items_vec(x);
            let out = Vec::with_capacity(items.len().min(conv.room()));
            return Ok(Opened::Open(Open::Dict {
                items: items.into_iter(),
                out,
                key: String::new(),
                copies,
            }));
        }
        self.host_opaque(x, func, conv).map(Opened::Value)
    }

    /// The next item of `o` to convert, or `None` once `o` is complete
    /// (all items, or a stop marker in a lenient conversion).
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_next(
        &mut self,
        o: &mut Open,
        func: &str,
        conv: &mut Conversion,
    ) -> Result<Option<Value>, Raised> {
        if conv.stopped.is_some() {
            return Ok(None);
        }
        match o {
            Open::Seq { items, .. } => Ok(items.next()),
            Open::Dict {
                items, out, key, ..
            } => {
                let Some((k, x)) = items.next() else {
                    return Ok(None);
                };
                if !Vm::is_str(k) {
                    let marker = self.host_key_not_str(k, func, conv)?;
                    out.push((String::new(), marker));
                    return Ok(None);
                }
                let n = self.str_ref(k).len();
                if let Some(marker) = self.charge(k, func, conv, n + 3, n)? {
                    out.push((String::new(), marker));
                    return Ok(None);
                }
                *key = String::from(self.str_ref(k));
                Ok(Some(x))
            }
            Open::Record {
                x: rec,
                fields,
                out,
                key,
                ..
            } => {
                let Some((k, x)) = fields.next() else {
                    return Ok(None);
                };
                if let Some(marker) = self.charge(*rec, func, conv, k.len() + 3, k.len())? {
                    out.push((String::new(), marker));
                    return Ok(None);
                }
                *key = k;
                Ok(Some(x))
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_too_deep(&mut self, conv: &mut Conversion) -> Result<HostValue, Raised> {
        if conv.args.lenient {
            return Ok(conv.stop(Unconverted::TooDeep));
        }
        Err(self.err(
            T::RecursionError,
            "maximum recursion depth exceeded while converting a host value",
        ))
    }

    /// [`Vm::host_value`] of a value that is not a container, or `None`.
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_leaf(
        &mut self,
        v: Value,
        func: &str,
        conv: &mut Conversion,
    ) -> Option<Result<HostValue, Raised>> {
        let leaf = if v == Value::NONE {
            Some((HostValue::None, 4))
        } else if v == Value::TRUE || v == Value::FALSE {
            Some((HostValue::Bool(v == Value::TRUE), 4))
        } else if let Some(i) = self.int_of(v) {
            Some((HostValue::Int(i), decimal_len(i)))
        } else {
            v.as_float().map(|f| (HostValue::Float(f), 1))
        };
        if let Some((h, cost)) = leaf {
            return Some(self.charged(v, func, conv, cost, |_| h));
        }
        if let Some(b) = self.big_of(v).filter(|_| v.is_obj_kind(ty::INT as u8)) {
            // CPython's 4300-digit limit, checked before the quadratic
            // conversion (as `str(v)` does).
            let text = match self.big_decimal(&b) {
                Ok(t) => t,
                Err(e) => return Some(Err(e)),
            };
            return Some(self.charged(v, func, conv, text.len(), |_| HostValue::BigInt(text)));
        }
        if v.is_obj_kind(ty::BYTES as u8) {
            let cost = self.bytes_data(v).len() + 3;
            return Some(self.charged(v, func, conv, cost, |vm| {
                HostValue::Bytes(vm.bytes_data(v).to_vec())
            }));
        }
        if Vm::is_str(v) {
            let cost = self.str_ref(v).len() + 2;
            return Some(self.charged(v, func, conv, cost, |vm| {
                HostValue::Str(String::from(vm.str_ref(v)))
            }));
        }
        None
    }

    /// A value with no host form: `TypeError`, or (lenient) its capped repr.
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_opaque(
        &mut self,
        v: Value,
        func: &str,
        conv: &mut Conversion,
    ) -> Result<HostValue, Raised> {
        if !conv.args.lenient {
            return Err(self.err(
                T::TypeError,
                &format!(
                    "{func}() argument: a '{}' object cannot be passed to the host",
                    self.type_name(v)
                ),
            ));
        }
        let mut repr = self.repr_capped(v, conv.room())?;
        let cost = repr.len() + 2;
        let held = cost + self.type_name(v).len();
        if let Some(marker) = self.charge(v, func, conv, cost, held)? {
            return Ok(marker);
        }
        // The conversion holds only the text length once we hand it over.
        repr.text.shrink_to_fit();
        Ok(HostValue::Unconverted(Unconverted::Opaque {
            type_name: String::from(self.type_name(v)),
            repr: repr.text,
        }))
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_key_not_str(
        &mut self,
        k: Value,
        func: &str,
        conv: &mut Conversion,
    ) -> Result<HostValue, Raised> {
        if conv.args.lenient {
            return Ok(conv.stop(Unconverted::KeyNotStr));
        }
        Err(self.err(
            T::TypeError,
            &format!(
                "{func}() argument: dict keys passed to the host must be str, not {}",
                self.type_name(k)
            ),
        ))
    }

    /// `make(self)` after charging `cost` for `v`, or the stop marker.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn charged(
        &mut self,
        v: Value,
        func: &str,
        conv: &mut Conversion,
        cost: usize,
        make: impl FnOnce(&Vm) -> HostValue,
    ) -> Result<HostValue, Raised> {
        match self.charge(v, func, conv, cost, cost)? {
            Some(marker) => Ok(marker),
            None => Ok(make(self)),
        }
    }

    #[inline(never)]
    /// Charges `cost` bytes for `v` against the byte budget and `held`
    /// bytes of Rust heap against the session's memory budget. Past the
    /// byte budget a strict conversion raises `ValueError`, past the
    /// memory budget `MemoryError`; a lenient one returns the stop marker.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn charge(
        &mut self,
        v: Value,
        func: &str,
        conv: &mut Conversion,
        cost: usize,
        held: usize,
    ) -> Result<Option<HostValue>, Raised> {
        let rest = conv.budget.checked_sub(cost);
        if let Some(rest) = rest
            && self.hold(conv, held)
        {
            conv.budget = rest;
            return Ok(None);
        }
        if conv.args.lenient {
            return Ok(Some(conv.stop(Unconverted::TooLarge {
                type_name: String::from(self.type_name(v)),
            })));
        }
        if rest.is_some() {
            return Err(self.err(T::MemoryError, ""));
        }
        let max = conv.args.max_bytes;
        Err(self.err(
            T::ValueError,
            &format!(
                "{func}() argument: the value is too large to pass to the host (more than {max} bytes)"
            ),
        ))
    }

    /// Reserves `bytes` more of Rust heap for a conversion, in steps that
    /// at least double, so a big tree reserves a logarithmic number of
    /// times; `false` past the session's memory budget.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn hold(&mut self, conv: &mut Conversion, bytes: usize) -> bool {
        let Some(held) = conv.held.checked_add(bytes) else {
            return false;
        };
        conv.held = held;
        let have = conv.reserved.as_ref().map_or(0, mm_core::Scratch::bytes);
        if held <= have {
            return true;
        }
        let want = held.max(have.saturating_mul(2)).max(16 << 10);
        let res = match &mut conv.reserved {
            Some(r) => r
                .resize(&self.heap, want)
                .or_else(|_| r.resize(&self.heap, held)),
            None => self
                .heap
                .reserve_scratch(want)
                .or_else(|_| self.heap.reserve_scratch(held))
                .map(|r| conv.reserved = Some(r)),
        };
        res.is_ok()
    }

    /// `v` as a host value if it converts strictly within the byte budget
    /// and the session's memory (the completion value of a cell).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn value_to_host(&mut self, v: Value) -> Option<HostValue> {
        let saved = self.exec.exc;
        let mut conv = Conversion::new(HostArgs {
            lenient: false,
            ..self.host.host_args
        });
        let r = self.host_value(v, "result", &mut conv).ok();
        self.exec.exc = saved;
        r
    }

    /// A Python value for `h`, or a pending exception.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn py_value(&mut self, h: &HostValue) -> Result<Value, Raised> {
        self.py_value_depth(h, 0)
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn py_value_depth(&mut self, h: &HostValue, depth: u32) -> Result<Value, Raised> {
        if depth > MAX_HOST_DEPTH {
            return Err(self.err(
                T::RecursionError,
                "maximum recursion depth exceeded while converting a host value",
            ));
        }
        Ok(match h {
            HostValue::None => Value::NONE,
            HostValue::Bool(b) => Value::from_bool(*b),
            HostValue::Int(i) => self.new_int(*i)?,
            HostValue::BigInt(s) => self.py_bigint_from_str(s)?,
            HostValue::Float(f) => Value::float(*f),
            HostValue::Str(s) => self.new_str(s)?,
            HostValue::Bytes(b) => self.new_bytes(b)?,
            HostValue::List(items) | HostValue::Tuple(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for x in items {
                    vals.push(self.py_value_depth(x, depth + 1)?);
                }
                if matches!(h, HostValue::Tuple(_)) {
                    self.alloc_tuple(&vals)?
                } else {
                    self.new_list(&vals)?
                }
            }
            HostValue::Dict(items) => {
                let d = self.new_dict()?;
                for (k, x) in items {
                    let key = self.new_str(k)?;
                    let val = self.py_value_depth(x, depth + 1)?;
                    self.dict_set(d, key, val)?;
                }
                d
            }
            HostValue::Record { name, fields }
            | HostValue::Object {
                class: name,
                fields,
            } => {
                let mut vals = Vec::with_capacity(fields.len());
                for (_, x) in fields {
                    vals.push(self.py_value_depth(x, depth + 1)?);
                }
                let cls = if matches!(h, HostValue::Object { .. }) {
                    self.host_class(name, fields.len(), &|i| fields[i].0.as_str())?
                } else {
                    self.record_class(name, fields.len(), &|i| fields[i].0.as_str())?
                };
                let t = self.alloc_tuple(&vals)?;
                self.new_bx(cls, t)?
            }
            HostValue::Unconverted(_) => {
                return Err(self.err(
                    T::TypeError,
                    "an unconverted host value cannot be returned to Python",
                ));
            }
        })
    }

    /// A named tuple's class, backing tuple and `_fields`, checked without
    /// copying: an instance of a `tuple` subclass whose `_fields` is a tuple
    /// of `str`, one per item.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn record_parts(&self, v: Value) -> Option<(Value, Value, Value)> {
        let c = self.user_class(v)?;
        let back = self.backing(v).filter(|b| b.is_obj_kind(ty::TUPLE as u8))?;
        let key = self.find_interned("_fields")?;
        let fields = self.class_lookup(c, key)?;
        if !fields.is_obj_kind(ty::TUPLE as u8) {
            return None;
        }
        let names = self.seq_words(fields);
        if names.len() != self.seq_words(back).len()
            || !names
                .iter()
                .all(|&n| Value::from_bits(n).is_some_and(Vm::is_str))
        {
            return None;
        }
        Some((c, back, fields))
    }

    /// Copies the field names and items of the record `record_parts` checked.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn record_copy(&self, back: Value, fields: Value) -> (Vec<String>, Vec<Value>) {
        let names = self
            .tuple_items(fields)
            .iter()
            .map(|n| String::from(self.str_ref(*n)))
            .collect();
        (names, self.tuple_items(back))
    }

    /// The host class `name` (`HostModule::classes` in the facade), if `fields`
    /// are its fields in order.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn host_class<'a>(
        &mut self,
        name: &str,
        nfields: usize,
        field: &(dyn Fn(usize) -> &'a str + 'a),
    ) -> Result<Value, Raised> {
        let declared = self
            .host_def(name)
            .filter(|c| Vm::is_class(*c))
            .zip(self.find_interned("_fields"))
            .and_then(|(c, k)| Some((c, self.class_lookup(c, k)?)))
            .filter(|(_, f)| f.is_obj_kind(ty::TUPLE as u8));
        let Some((cls, names)) = declared else {
            return Err(self.err(T::TypeError, "unknown host class"));
        };
        let names = self.tuple_items(names);
        if names.len() != nfields
            || names
                .iter()
                .enumerate()
                .any(|(i, n)| self.str_ref(*n) != field(i))
        {
            return Err(self.err(
                T::TypeError,
                "host object fields differ from its class's, in order",
            ));
        }
        Ok(cls)
    }

    /// The named tuple class for a host `Record` called `name` with these
    /// fields: a `_HostRecord` subclass, one per name and field list.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn record_class<'a>(
        &mut self,
        name: &str,
        nfields: usize,
        field: &(dyn Fn(usize) -> &'a str + 'a),
    ) -> Result<Value, Raised> {
        let mut key = Vec::with_capacity(nfields + 1);
        key.push(self.new_str(name)?);
        for i in 0..nfields {
            key.push(self.new_str(field(i))?);
        }
        let key = self.alloc_tuple(&key)?;
        // A reset drops the cache with the rest of the session. A record the host's
        // definitions hold (a default) keeps its class, which no cell can
        // reach: it goes to the host by the class's name and fields, as a
        // record of the next class of that name does.
        let cache = self.prelude_fn("_host_records")?;
        if let Some(c) = self.dict_get(cache, key)? {
            return Ok(c);
        }
        // Only valid names reach the cache: `namedtuple`'s rule, without
        // renaming (a host bug is reported, not hidden).
        let fields: Vec<&str> = (0..nfields).map(field).collect();
        match record_names_error(name, &fields) {
            None => {}
            Some(NamesError::Value(msg)) => return Err(self.err(T::ValueError, &msg)),
            Some(NamesError::Syntax { msg, offset, end }) => {
                // As CPython's compile of `lambda _cls, <fields>: ...`
                // reports it.
                let r = self.err(T::SyntaxError, &msg);
                let e = self.exec.exc;
                let file = self.new_str("<string>")?;
                let (offset, end) = (self.new_int(offset)?, self.new_int(end)?);
                let one = self.new_int(1)?;
                for (k, v) in [
                    ("filename", file),
                    ("lineno", one),
                    ("offset", offset),
                    ("end_lineno", one),
                    ("end_offset", end),
                ] {
                    let k = self.intern(k)?;
                    self.inst_set(e, k, v)?;
                }
                return Err(r);
            }
        }
        let names = self.tuple_items(key);
        let field_names = self.alloc_tuple(names.get(1..).unwrap_or_default())?;
        let ns = self.new_dict()?;
        for attr in ["_fields", "__match_args__"] {
            let k = self.intern(attr)?;
            self.dict_set(ns, k, field_names)?;
        }
        let k = self.intern("__module__")?;
        let m = self.new_str("__main__")?;
        self.dict_set(ns, k, m)?;
        // A property per field, as `namedtuple` makes, so a field named
        // like a tuple method (`count`, `index`) is the field.
        let getter = self.prelude_fn("_rec_field")?;
        for (i, f) in (0_i64..).zip(&fields) {
            let index = self.new_int(i)?;
            let get = self.new_method(getter, index)?;
            let doc = self.new_str(&format!("Alias for field number {i}"))?;
            let p = {
                let res = self.heap.alloc_init(
                    ty::PROPERTY,
                    0,
                    &[get, Value::NONE, Value::NONE, doc],
                    &[],
                );
                self.hx(res)
            }?;
            let k = self.intern(f)?;
            self.dict_set(ns, k, Value::from_ref(p, ty::PROPERTY as u8))?;
        }
        for (attr, f) in [
            ("__repr__", "_rec_repr"),
            ("_asdict", "_rec_asdict"),
            ("_replace", "_rec_replace"),
            ("_make", "_rec_make"),
            ("__getnewargs__", "_rec_getnewargs"),
        ] {
            let mut v = self.prelude_fn(f)?;
            if attr == "_make" {
                v = self.wrap_descr(ty::CLASSMETHOD, v)?;
            }
            let k = self.intern(attr)?;
            self.dict_set(ns, k, v)?;
        }
        let cname = names.first().copied().unwrap_or(Value::NONE);
        let spec = self.alloc_tuple(&[cname, field_names])?;
        let new = Value::native(crate::builtins::REC_NEW);
        let new = self.new_bound(new, spec)?;
        let k = self.intern("__new__")?;
        self.dict_set(ns, k, new)?;
        let tuple = self.type_obj(T::tuple);
        let c = self.new_class(cname, &[tuple], ns)?;
        // The host's data, as a host class is: a record a host function
        // keeps as a default goes back to the host by this class's name
        // and `_fields`, in every cell after a reset, so guest code
        // cannot change it (`Vm::refuse_shared_change`).
        self.mark_shared(c);
        self.dict_set(cache, key, c)?;
        Ok(c)
    }

    /// Sets the shared mark on engine object `v` (a function, a class or
    /// an instance), keeping its other flags.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn mark_shared(&mut self, v: Value) {
        if let Some(r) = v.as_obj()
            && let Ok(h) = self.heap.header(r)
        {
            let _ = self.heap.set_flags(
                r,
                (h.flags() & !mm_core::flags::CORE) | mm_core::flags::FROZEN,
            );
        }
    }

    /// Whether `other` defines the same host modules, in the same order.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn same_host_modules(&self, other: &Vm) -> bool {
        self.host.host_modules.iter().map(|m| &m.def).eq(other
            .host
            .host_modules
            .iter()
            .map(|m| &m.def))
    }

    /// Every host module's name and attribute names (functions, classes,
    /// exception classes, constants).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn host_module_attrs(&self) -> impl Iterator<Item = (&str, impl Iterator<Item = &str>)> {
        self.host.host_modules.iter().map(|m| {
            let attrs = m
                .def
                .attr_names()
                .chain(m.def.constants.iter().map(|(k, _)| k.as_str()));
            (m.def.name.as_str(), attrs)
        })
    }

    /// Whether `_host_defs` holds a host class at `key` now (a defined
    /// key is interned). Through `Vm::host_class_of`, whose second
    /// caller this is in a build that defines host modules: wasm-opt
    /// inlines a function with one caller, which would put the class
    /// lookup in `Vm::call_value`.
    pub fn host_class_defined(&mut self, key: &str) -> bool {
        self.find_interned(key)
            .is_some_and(|k| self.host_class_of(k).is_some())
    }

    /// Whether host module `name` is defined.
    #[must_use]
    pub fn host_module_defined(&self, name: &str) -> bool {
        self.host.host_modules.iter().any(|m| m.def.name == name)
    }

    /// Every host module defined, in the order they were last defined.
    #[must_use]
    pub fn host_modules(&self) -> Vec<HostModule> {
        self.host
            .host_modules
            .iter()
            .map(|m| m.def.clone())
            .collect()
    }

    /// The exception host call `call`'s error raises (pending on failure);
    /// records the call as raised.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn host_exception(&mut self, e: &HostError, call: u64) -> Result<Value, Raised> {
        let data = match &e.data {
            Some(d) => Some(self.py_value(d)?),
            None => None,
        };
        self.host_exception_parts(e.kind, &e.message, data, e.class.as_deref(), call)
    }

    /// Constructs a host exception from already-converted `data: Option<Value>`.
    #[doc(hidden)]
    pub fn host_exception_parts(
        &mut self,
        kind: HostErrorKind,
        message: &str,
        data: Option<Value>,
        class: Option<&str>,
        call: u64,
    ) -> Result<Value, Raised> {
        let function = self.settle_call(call, CallStatus::Raised);
        let m = self.new_str(message)?;
        let exc = match class {
            Some(name) => {
                let Some(cls) = self.host_exception_class(name) else {
                    let msg = format!("unknown host exception class '{name}'");
                    return Err(self.err(T::TypeError, &msg));
                };
                let args = self.alloc_tuple(&[m])?;
                self.alloc_exc(cls, args)?
            }
            None => self.new_exception(kind.class(), &[m])?,
        };
        let Some(r) = exc.as_obj() else {
            return Ok(exc);
        };
        self.set_slot(r, exc_slot::TRACEBACK, Value::NONE);
        if class.is_some() || data.is_some() {
            let tool = match function.and_then(|f| self.host.host_ids.get(f as usize)) {
                Some(n) => {
                    let n = n.clone();
                    self.new_str(&n)?
                }
                None => Value::NONE,
            };
            let d = self.new_dict()?;
            for (k, v) in [("tool", tool), ("data", data.unwrap_or(Value::NONE))] {
                let k = self.intern(k)?;
                self.dict_set(d, k, v)?;
            }
            self.set_slot(r, exc_slot::DICT, d);
        }
        Ok(exc)
    }

    /// Call name `call` without its host module (`fs.Entry.read` →
    /// `Entry.read`): the function's `__qualname__`.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn host_bare_name(&self, call: &str) -> String {
        let module = self
            .host
            .host_modules
            .iter()
            .filter(|m| {
                !m.def.name.is_empty()
                    && call.len() > m.def.name.len()
                    && call.starts_with(m.def.name.as_str())
                    && call.as_bytes()[m.def.name.len()] == b'.'
            })
            .map(|m| m.def.name.len() + 1)
            .max()
            .unwrap_or(0);
        String::from(&call[module..])
    }

    /// The host exception class registered as `name`, if there is one.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn host_exception_class(&self, name: &str) -> Option<Value> {
        self.host_def(name)
            .filter(|&c| Vm::is_class(c) && self.class_base_t(c).is_exception())
    }

    // ------------------------------------------------------ call log

    /// Records host call `id` of function `function` as pending.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn log_call(&mut self, id: u64, function: u32) -> Result<(), Raised> {
        if self.host.call_log.len() == self.host.call_log.capacity() {
            let extra = self.host.call_log.len().max(4);
            self.reserve_execution((extra * size_of::<CallEntry>()) as u64)?;
            let grown = self.host.call_log.try_reserve_exact(extra);
            self.reserve_execution(0)?;
            grown.map_err(|_| self.err(T::MemoryError, "call log allocation failed"))?;
        }
        self.host.call_log.push((id, function, CallStatus::Pending));
        Ok(())
    }

    /// Records how host call `id` was answered; returns its function id.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn settle_call(&mut self, id: u64, status: CallStatus) -> Option<u32> {
        // Ids increase, so the log is sorted.
        let i = self.host.call_log.binary_search_by_key(&id, |e| e.0).ok()?;
        let entry = &mut self.host.call_log[i];
        if entry.2 == CallStatus::Pending {
            entry.2 = status;
        }
        Some(entry.1)
    }

    /// The host calls of the current (or last) cell, in call order:
    /// `(call id, function id, status)`. Started anew by
    /// [`Vm::clear_call_log`].
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn call_log(&self) -> Vec<(u64, u32, CallStatus)> {
        self.host.call_log.clone()
    }

    /// Forgets the logged host calls (before a new cell starts).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn clear_call_log(&mut self) {
        self.host.call_log = Vec::new();
        let _ = self.reserve_execution(0);
    }

    /// Marks every unanswered host call abandoned (the cell ended).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn abandon_calls(&mut self) {
        for e in &mut self.host.call_log {
            if e.2 == CallStatus::Pending {
                e.2 = CallStatus::Abandoned;
            }
        }
    }
}

/// The state of one conversion: the byte budget left and why a lenient
/// conversion stopped.
/// A container [`Vm::host_value`] is filling.
enum Open {
    Seq {
        tuple: bool,
        items: alloc::vec::IntoIter<Value>,
        out: Vec<HostValue>,
        copies: usize,
    },
    Dict {
        items: alloc::vec::IntoIter<(Value, Value)>,
        out: Vec<(String, HostValue)>,
        /// The key of the item being converted.
        key: String,
        copies: usize,
    },
    Record {
        /// The named tuple (charges name it).
        x: Value,
        fields: core::iter::Zip<alloc::vec::IntoIter<String>, alloc::vec::IntoIter<Value>>,
        out: Vec<(String, HostValue)>,
        key: String,
        name: String,
        object: bool,
        copies: usize,
    },
}

/// What converting one value started.
enum Opened {
    Value(HostValue),
    Open(Open),
}

impl Open {
    /// Takes the converted value of the item [`Vm::host_next`] gave.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn accept(&mut self, h: HostValue) {
        match self {
            Open::Seq { out, .. } => out.push(h),
            Open::Dict { out, key, .. } | Open::Record { out, key, .. } => {
                out.push((core::mem::take(key), h));
            }
        }
    }

    /// Bytes charged for the copies and stack place, released when done.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn copies(&self) -> usize {
        match self {
            Open::Seq { copies, .. } | Open::Dict { copies, .. } | Open::Record { copies, .. } => {
                *copies
            }
        }
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn finish(self) -> HostValue {
        match self {
            Open::Seq {
                tuple: true, out, ..
            } => HostValue::Tuple(out),
            Open::Seq { out, .. } => HostValue::List(out),
            Open::Dict { out, .. } => HostValue::Dict(out),
            Open::Record {
                out,
                name,
                object: true,
                ..
            } => HostValue::Object {
                class: name,
                fields: out,
            },
            Open::Record { out, name, .. } => HostValue::Record { name, fields: out },
        }
    }
}

struct Conversion {
    args: HostArgs,
    budget: usize,
    stopped: Option<Unconverted>,
    /// Rust heap bytes the tree (and the item copies of the levels open)
    /// hold, reserved from the session's memory budget until the tree is
    /// handed to the host.
    held: usize,
    reserved: Option<mm_core::Scratch>,
}

impl Conversion {
    #[cfg_attr(mm_shipped, optimize(size))]
    fn new(args: HostArgs) -> Self {
        Conversion {
            args,
            budget: usize::try_from(args.max_bytes).unwrap_or(usize::MAX),
            stopped: None,
            held: 0,
            reserved: None,
        }
    }

    /// Room left, in bytes, plus one (to tell "full" from "over").
    #[cfg_attr(mm_shipped, optimize(size))]
    fn room(&self) -> usize {
        self.budget.saturating_add(1)
    }

    /// Stops a lenient conversion and returns its marker.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn stop(&mut self, reason: Unconverted) -> HostValue {
        self.stopped = Some(reason.clone());
        HostValue::Unconverted(reason)
    }
}

/// The length of `i` in decimal.
#[cfg_attr(mm_shipped, optimize(size))]
fn decimal_len(i: i64) -> usize {
    let mut n = usize::from(i < 0) + 1;
    let mut x = i.unsigned_abs();
    while x >= 10 {
        x /= 10;
        n += 1;
    }
    n
}

impl Vm {
    /// The host module and attribute of call name `call` (the module whose
    /// name is its longest prefix, else the builtins `""`).
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn host_owner(&self, call: &str) -> Option<(Arc<RegisteredHostModule>, String)> {
        let m = self
            .host
            .host_modules
            .iter()
            .filter(|m| {
                m.def.name.is_empty()
                    || (call.len() > m.def.name.len()
                        && call.starts_with(m.def.name.as_str())
                        && call.as_bytes()[m.def.name.len()] == b'.')
            })
            .max_by_key(|m| m.def.name.len())?;
        let attr = if m.def.name.is_empty() {
            call
        } else {
            &call[m.def.name.len() + 1..]
        };
        Some((Arc::clone(m), String::from(attr)))
    }

    /// `__doc__` of host function or method `f`, read directly from its
    /// module definition without rendering a stub.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn hostfn_doc(&self, f: Value) -> Option<String> {
        let call = self.str_ref(self.vslot(f, hostfn_slot::CALL_NAME));
        let (m, attr) = self.host_owner(call)?;
        let sig = if let Some((cls, meth)) = attr.split_once('.') {
            m.def
                .classes
                .iter()
                .find(|c| c.name == cls)
                .and_then(|c| c.methods.iter().find(|s| s.name == meth))
        } else {
            m.def.functions.iter().find(|s| s.name == attr)
        }?;
        (!sig.doc.is_empty()).then(|| sig.doc.clone())
    }

    /// `__module__` of host function `f`: its host module, or `builtins`.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn hostfn_module(&self, f: Value) -> String {
        let call = self.str_ref(self.vslot(f, hostfn_slot::CALL_NAME));
        match self.host_owner(call) {
            Some((m, _)) if !m.def.name.is_empty() => m.def.name.clone(),
            _ => String::from("builtins"),
        }
    }
}

/// `_mm.host_field(index, self)`: field property getter for a host class
/// (`Vm::build_host_class`), bound to the field's index via `ty::BOUND`.
/// Reads the backing tuple directly (matching `tuple.__getitem__(self, i)`).
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn host_field(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let idx = vm.arg_o(&a, 0);
    let obj = vm.arg_o(&a, 1);
    let Some(i) = idx.as_int().and_then(|n| usize::try_from(n).ok()) else {
        return Err(vm.err(T::TypeError, "invalid host field index"));
    };
    let tup = vm.unbx(obj);
    if !tup.is_obj_kind(ty::TUPLE as u8) {
        let msg = format!(
            "descriptor '__getitem__' for 'tuple' objects doesn't apply to a '{}' object",
            vm.type_name(obj)
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    if i >= vm.tuple_len(tup) {
        return Err(vm.err(T::IndexError, "tuple index out of range"));
    }
    Ok(vm.vslot(tup, u32::try_from(i).unwrap_or(u32::MAX)))
}

/// Why [`record_names_error`] refuses a record's names.
enum NamesError {
    /// `namedtuple`'s own checks.
    Value(String),
    /// A field's name as source, at its 1-based byte offsets in CPython's
    /// generated `lambda _cls, <fields>: ...`.
    Syntax { msg: String, offset: i64, end: i64 },
}

/// Why `namedtuple(name, fields)` refuses these names, in CPython 3.14's
/// order without `rename`: every name an identifier and not a keyword,
/// then each field not starting with `_` and not repeated (`ValueError`);
/// then CPython compiles `__new__` from the field names, so a name the
/// lexer refuses, or two fields NFKC makes equal, is a `SyntaxError`.
#[cfg_attr(mm_shipped, optimize(size))]
fn record_names_error(name: &str, fields: &[&str]) -> Option<NamesError> {
    let keyword = |s: &str| {
        matches!(
            s,
            "False"
                | "None"
                | "True"
                | "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "try"
                | "while"
                | "with"
                | "yield"
        )
    };
    let repr = crate::text::str_repr;
    for n in core::iter::once(&name).chain(fields) {
        if !crate::strmeth::is_identifier(n) {
            return Some(NamesError::Value(format!(
                "Type names and field names must be valid identifiers: {}",
                repr(n)
            )));
        }
        if keyword(n) {
            return Some(NamesError::Value(format!(
                "Type names and field names cannot be a keyword: {}",
                repr(n)
            )));
        }
    }
    for (k, n) in fields.iter().enumerate() {
        if n.starts_with('_') {
            return Some(NamesError::Value(format!(
                "Field names cannot start with an underscore: {}",
                repr(n)
            )));
        }
        if fields[..k].contains(n) {
            return Some(NamesError::Value(format!(
                "Encountered duplicate field name: {}",
                repr(n)
            )));
        }
    }
    // Each field's span in `lambda _cls, a, b: ...`.
    let mut spans = Vec::with_capacity(fields.len());
    let mut at = 14;
    for f in fields {
        let end = at + i64::try_from(f.len()).unwrap_or(i64::MAX);
        spans.push((at, end));
        at = end + 2;
    }
    let mut seen = Vec::with_capacity(fields.len());
    for (f, &(offset, end)) in fields.iter().zip(&spans) {
        match mm_parse::nfkc_identifier(f) {
            Ok(n) => seen.push(n),
            Err(c) => {
                let msg = mm_parse::nfkc_unsupported(c);
                return Some(NamesError::Syntax { msg, offset, end });
            }
        }
    }
    for (k, &(offset, end)) in spans.iter().enumerate() {
        if seen[..k].contains(&seen[k]) {
            let msg = format!("duplicate argument '{}' in function definition", seen[k]);
            return Some(NamesError::Syntax { msg, offset, end });
        }
    }
    None
}

// ------------------------------------------------ direct wire-streaming hooks

/// Hook invoked by `Vm::host_call` after argument binding: `Vm::host_call_to_value`
/// on native sessions or `micro_monty::wire::wire_call_hook` on wasm sessions.
#[doc(hidden)]
pub type HostCallHook = fn(&mut Vm, u32, Value, usize, usize, Value) -> Result<HostCall, Raised>;

/// Transient direct-wire streaming sink held on `HostState` during a wasm
/// `start`/`resume`. Never persisted in snapshots.
#[doc(hidden)]
pub struct HostWire {
    /// Canonical `Progress::HostCall` payload bytes (without the phase tag).
    pub bytes: Vec<u8>,
    /// `(offset_of_ptr_u32_in_bytes, live_Value)` pairs for `STR_VIEW`/`BYTES_VIEW`.
    pub views: Vec<(usize, Value)>,
    /// Whether `>= 4 KiB` live `str`/`bytes` emit `STR_VIEW`/`BYTES_VIEW`.
    pub direct_views: bool,
}

impl HostWire {
    /// Allocates an empty wire sink with `direct_views`.
    #[must_use]
    pub fn new(direct_views: bool) -> Self {
        HostWire {
            bytes: Vec::new(),
            views: Vec::new(),
            direct_views,
        }
    }
}

/// Kind of a pre-allocated inbound staging buffer (`OP_RESERVE_STR`/`OP_RESERVE_BYTES`).
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReservedKind {
    /// UTF-8 string buffer (reserved with `STR_TAIL_UNITS` tail space).
    Str,
    /// Raw bytes buffer.
    Bytes,
}

/// One pre-allocated inbound staging buffer held until consumed by `resume_wire`
/// or released. Never persisted in snapshots.
#[doc(hidden)]
pub struct ReservedBuf {
    /// Live block in `Heap::bytes`.
    pub block: mm_core::ByteRef,
    /// Requested payload byte length.
    pub byte_len: usize,
    /// Whether this buffer is intended for `str` or `bytes`.
    pub kind: ReservedKind,
}

/// Opaque wrapper around `Conversion` so `micro-monty::wire` reuses `mm-engine`'s
/// exact byte/memory accounting and error messages without duplicating them.
#[doc(hidden)]
pub struct HostConv(Conversion);

impl HostConv {
    /// Whether lenient conversion hit a stopping unconverted marker.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.0.stopped.is_some()
    }

    /// The `HostArgs` policy active for this conversion.
    #[must_use]
    pub fn args(&self) -> HostArgs {
        self.0.args
    }
}

impl Vm {
    /// Installs the host-call conversion hook on `HostState`.
    #[doc(hidden)]
    pub fn set_host_call_hook(&mut self, hook: Option<HostCallHook>) {
        self.host.call_hook = hook;
    }

    /// Installs or clears the transient wire-streaming sink on `HostState`.
    #[doc(hidden)]
    pub fn set_host_wire(
        &mut self,
        wire: Option<alloc::boxed::Box<HostWire>>,
    ) -> Option<alloc::boxed::Box<HostWire>> {
        core::mem::replace(&mut self.host.wire, wire)
    }

    /// Takes the transient wire-streaming sink off `HostState`.
    #[doc(hidden)]
    pub fn take_host_wire(&mut self) -> Option<alloc::boxed::Box<HostWire>> {
        self.host.wire.take()
    }

    /// Creates a [`HostConv`] with the session's `HostArgs` (or strict if `!allow_lenient`).
    #[doc(hidden)]
    pub fn wire_conv_new(&self, allow_lenient: bool) -> HostConv {
        let mut args = self.host.host_args;
        if !allow_lenient {
            args.lenient = false;
        }
        HostConv(Conversion::new(args))
    }

    /// Reserves `bytes` against the session's memory budget for `conv`.
    #[doc(hidden)]
    pub fn wire_conv_hold(&mut self, conv: &mut HostConv, bytes: usize) -> bool {
        self.hold(&mut conv.0, bytes)
    }

    /// Releases `bytes` previously held in `conv`.
    #[doc(hidden)]
    pub fn wire_conv_release(&self, conv: &mut HostConv, bytes: usize) {
        let _ = self;
        conv.0.held = conv.0.held.saturating_sub(bytes);
    }

    /// Charges `cost` against the byte budget and `held` against session memory.
    #[doc(hidden)]
    pub fn wire_conv_charge(
        &mut self,
        conv: &mut HostConv,
        v: Value,
        func: &str,
        cost: usize,
        held: usize,
    ) -> Result<Option<HostValue>, Raised> {
        self.charge(v, func, &mut conv.0, cost, held)
    }

    /// Strict `RecursionError` or lenient `TooDeep`.
    #[doc(hidden)]
    pub fn wire_conv_too_deep(&mut self, conv: &mut HostConv) -> Result<HostValue, Raised> {
        self.host_too_deep(&mut conv.0)
    }

    /// Strict `TypeError` or lenient `Opaque`.
    #[doc(hidden)]
    pub fn wire_conv_opaque(
        &mut self,
        conv: &mut HostConv,
        v: Value,
        func: &str,
    ) -> Result<HostValue, Raised> {
        self.host_opaque(v, func, &mut conv.0)
    }

    /// Strict `TypeError` or lenient `KeyNotStr`.
    #[doc(hidden)]
    pub fn wire_conv_key_not_str(
        &mut self,
        conv: &mut HostConv,
        k: Value,
        func: &str,
    ) -> Result<HostValue, Raised> {
        self.host_key_not_str(k, func, &mut conv.0)
    }

    /// Raises `MemoryError` on this VM.
    #[doc(hidden)]
    pub fn wire_mem_err(&mut self) -> Raised {
        self.err(T::MemoryError, "")
    }

    /// Saves and restores the active exception slot around strict completion encoding.
    #[doc(hidden)]
    pub fn wire_swap_exc(&mut self, exc: Value) -> Value {
        core::mem::replace(&mut self.exec.exc, exc)
    }

    /// Reads stack slot `idx` during `WireCallHook`.
    #[doc(hidden)]
    pub fn wire_stack_val(&self, idx: usize) -> Value {
        self.exec.stack[idx]
    }

    /// Keyword count for `kwnames` (`Value::NONE` -> 0).
    #[doc(hidden)]
    pub fn wire_kw_len(&self, kwnames: Value) -> usize {
        if kwnames == Value::NONE {
            0
        } else {
            self.seq_words(kwnames).len()
        }
    }

    /// `k`-th keyword name `Value` in `kwnames`.
    #[doc(hidden)]
    pub fn wire_kw_at(&self, kwnames: Value, k: usize) -> Value {
        self.vslot(kwnames, u32::try_from(k).unwrap_or(u32::MAX))
    }

    /// Allocates the next host call id and logs it in `call_log`.
    #[doc(hidden)]
    pub fn wire_commit_call(&mut self, function: u32) -> Result<u64, Raised> {
        let id = self.host.next_call;
        self.log_call(id, function)?;
        self.host.next_call += 1;
        Ok(id)
    }

    /// Formats a `BigInt` value to decimal obeying CPython's 4300-digit limit.
    #[doc(hidden)]
    pub fn wire_big_decimal(&mut self, v: Value) -> Option<Result<String, Raised>> {
        let b = self.big_of(v).filter(|_| v.is_obj_kind(ty::INT as u8))?;
        Some(self.big_decimal(&b))
    }

    /// `(is_tuple, len)` if `v` is `list` or `tuple`.
    #[doc(hidden)]
    pub fn wire_seq_info(&self, v: Value) -> Option<(bool, usize)> {
        let list = v.is_obj_kind(ty::LIST as u8);
        let tuple = v.is_obj_kind(ty::TUPLE as u8);
        (list || tuple).then(|| (tuple, self.seq_words(v).len()))
    }

    /// Length if `v` is a `dict`.
    #[doc(hidden)]
    pub fn wire_dict_len(&self, v: Value) -> Option<usize> {
        v.is_obj_kind(ty::DICT as u8).then(|| self.dict_len(v))
    }

    /// `(name_str, field_count, backing_tuple, fields_tuple, is_host_object)` if `v` is a record or host object.
    #[doc(hidden)]
    pub fn wire_record_info(&mut self, x: Value) -> Option<(Value, usize, Value, Value, bool)> {
        let (c, back, fields) = self.record_parts(x)?;
        let class = self
            .find_interned("__host_class__")
            .and_then(|k| self.class_lookup(c, k))
            .filter(|n| Vm::is_str(*n));
        let name = class.unwrap_or_else(|| self.vslot(c, crate::class::cls::NAME));
        let n = self.seq_words(back).len();
        Some((name, n, back, fields, class.is_some()))
    }

    /// Copies `(field_name_str, field_value)` pairs of the record `record_parts` checked.
    #[doc(hidden)]
    pub fn wire_record_items(&self, back: Value, fields: Value) -> Vec<(Value, Value)> {
        self.seq_words(fields)
            .iter()
            .zip(self.seq_words(back))
            .map(|(&f, &v)| {
                (
                    Value::from_bits(f).unwrap_or(Value::UNDEFINED),
                    Value::from_bits(v).unwrap_or(Value::UNDEFINED),
                )
            })
            .collect()
    }

    /// Converts one host-call argument into an owned [`HostValue`].
    #[doc(hidden)]
    pub fn wire_host_arg(
        &mut self,
        v: Value,
        func: &str,
        conv: &mut HostConv,
    ) -> Result<HostValue, Raised> {
        self.host_arg(v, func, &mut conv.0)
    }

    /// Parses a decimal `HostValue::BigInt` string into a Python `int`.
    #[doc(hidden)]
    pub fn py_bigint_from_str(&mut self, s: &str) -> Result<Value, Raised> {
        let (neg, digits) = match s.strip_prefix('-') {
            Some(d) => (true, d),
            None => (false, s),
        };
        let parsed = (!digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()))
            .then(|| crate::bigint::Big::parse(digits.as_bytes(), 10))
            .flatten();
        match parsed {
            Some(b) => self.new_big(&if neg { b.neg() } else { b }),
            None => Err(self.err(
                T::ValueError,
                &format!(
                    "invalid host BigInt value: {}",
                    crate::text::debug_quoted(s)
                ),
            )),
        }
    }

    /// Constructs a host `Record` or host `Object` from pre-decoded values.
    #[doc(hidden)]
    pub fn py_record_or_object(
        &mut self,
        is_object: bool,
        name: &str,
        field_names: &[&str],
        vals: &[Value],
    ) -> Result<Value, Raised> {
        let cls = if is_object {
            self.host_class(name, field_names.len(), &|i| field_names[i])?
        } else {
            self.record_class(name, field_names.len(), &|i| field_names[i])?
        };
        let t = self.alloc_tuple(vals)?;
        self.new_bx(cls, t)
    }

    /// Current `(ptr, len)` in linear memory for a live `str` or `bytes` `Value`.
    #[doc(hidden)]
    #[allow(
        clippy::cast_possible_truncation,
        reason = "wasm32 pointers fit in u32; native callers check size"
    )]
    pub fn live_byte_ptr(&self, v: Value) -> Option<(u32, u32)> {
        let (slice, _) = self.live_byte_slice(v)?;
        Some((
            slice.as_ptr() as usize as u32,
            u32::try_from(slice.len()).ok()?,
        ))
    }

    /// Live byte slice and `is_str` flag for a `str` or `bytes` `Value`.
    #[doc(hidden)]
    pub fn live_byte_slice(&self, v: Value) -> Option<(&[u8], bool)> {
        if Vm::is_str(v) {
            Some((self.str_ref(v).as_bytes(), true))
        } else if v.is_obj_kind(ty::BYTES as u8) {
            Some((self.bytes_data(v), false))
        } else {
            None
        }
    }

    /// Reserves a `str` or `bytes` byte-space block of `len` bytes charged against limits.
    #[doc(hidden)]
    #[inline(never)]
    #[allow(
        clippy::cast_possible_truncation,
        reason = "wasm32 pointers fit in u32"
    )]
    pub fn reserve_buf(
        &mut self,
        len: usize,
        is_str: bool,
    ) -> Result<(mm_core::ByteRef, u32), Raised> {
        let saved = self.exec.exc;
        let res = if is_str {
            self.heap.reserve_str_block(len)
        } else {
            self.heap.alloc_bytes_zeroed(len)
        }
        .and_then(|b| {
            let ptr = self.heap.bytes_mut(b)?.as_ptr() as usize as u32;
            Ok((b, ptr))
        });
        let Ok(pair) = res else {
            self.exec.exc = saved;
            self.heap.take_refused();
            return Err(Raised);
        };
        Ok(pair)
    }

    /// Promotes a reserved `str` or `bytes` staging block into a Python value in place.
    #[doc(hidden)]
    #[inline(never)]
    pub fn promote_reserved(
        &mut self,
        buf: &ReservedBuf,
        validated: Option<(u64, bool)>,
    ) -> Result<Value, Raised> {
        if buf.byte_len >= 64 {
            self.burn_result(buf.byte_len, true);
        }
        match buf.kind {
            ReservedKind::Str => {
                let (chars, ascii) =
                    validated.ok_or_else(|| self.err(T::ValueError, "invalid wire value"))?;
                let res = self
                    .heap
                    .finalize_reserved_str_counted(buf.block, chars, ascii);
                self.hx(res)?;
                Ok(Value::from_str_ref(buf.block))
            }
            ReservedKind::Bytes => {
                let r = {
                    let res =
                        self.heap
                            .alloc_init(ty::BYTES, 0, &[Value::from_byte_ref(buf.block)], &[]);
                    self.hx(res)
                }?;
                Ok(Value::from_ref(r, ty::BYTES as u8))
            }
        }
    }

    /// Resumes a pending host call using a closure that decodes the answer
    /// directly into a Python `Value` (value if `!is_error`, exception if `is_error`).
    #[doc(hidden)]
    #[inline(never)]
    pub fn resume_with_py(
        &mut self,
        is_error: bool,
        make: &mut dyn FnMut(&mut Vm, u64) -> Result<Value, Raised>,
    ) -> crate::Exit {
        let Some(mut st) = self.exec.saved.take() else {
            let _ = self.err(T::SystemError, "micro-monty: nothing to resume");
            return crate::Exit::Error;
        };
        let call = self.host.host_call.take();
        let id = call.map_or(0, |(id, _)| id);
        if !is_error && call.is_some() {
            self.settle_call(id, CallStatus::Returned);
        }
        match make(self, id) {
            Ok(x) if !is_error => {
                st.acc = x;
                self.execute(st, false)
            }
            Ok(x) => {
                if let Some((_, pc)) = call {
                    st.pc = pc as usize;
                }
                self.exec.exc = x;
                self.execute(st, true)
            }
            Err(Raised) => {
                if let Some((_, pc)) = call {
                    st.pc = pc as usize;
                }
                self.execute(st, true)
            }
        }
    }

    /// Whether host future `id` is currently pending.
    #[doc(hidden)]
    pub fn is_host_future_pending(&self, id: u64) -> bool {
        self.sched
            .futures
            .binary_search_by_key(&id, |&(fid, _)| fid)
            .is_ok_and(|i| {
                self.vslot_raw_of(self.sched.futures[i].1, crate::aio::aw::STATE)
                    == crate::aio::aw::PENDING
            })
    }

    /// Settles pending host future `id` with a pre-decoded Python value or exception.
    #[doc(hidden)]
    pub fn settle_host_future_py(&mut self, id: u64, ok: bool, val: Value) {
        let Ok(i) = self
            .sched
            .futures
            .binary_search_by_key(&id, |&(fid, _)| fid)
        else {
            return;
        };
        let f = self.sched.futures[i].1;
        if self.vslot_raw_of(f, crate::aio::aw::STATE) != crate::aio::aw::PENDING {
            return;
        }
        if ok {
            self.settle_call(id, CallStatus::Returned);
        }
        self.settle(f, ok, val);
    }

    /// Runs the scheduler after settling a batch of host futures.
    #[doc(hidden)]
    pub fn run_next_after_batch(&mut self) -> crate::Exit {
        self.run_next()
    }

    #[cfg(not(test))]
    fn host_call_fallback(
        &mut self,
        _function: u32,
        _name: Value,
        _args: usize,
        _npos: usize,
        _kwnames: Value,
    ) -> Result<HostCall, Raised> {
        Err(self.err(T::SystemError, ""))
    }
}

#[cfg(test)]
impl Vm {
    fn host_call_fallback(
        &mut self,
        function: u32,
        name_val: Value,
        args: usize,
        npos: usize,
        kwnames: Value,
    ) -> Result<HostCall, Raised> {
        let name = String::from(self.str_ref(name_val));
        let mut conv = Conversion::new(self.host.host_args);
        let nkw = self.wire_kw_len(kwnames);
        let slots = npos
            .saturating_mul(size_of::<HostValue>())
            .saturating_add(nkw.saturating_mul(size_of::<(String, HostValue)>()));
        if !self.hold(&mut conv, slots) {
            return Err(self.err(T::MemoryError, ""));
        }
        let mut pos = Vec::with_capacity(npos);
        for i in 0..npos {
            let v = self.exec.stack[args + i];
            pos.push(self.host_arg(v, &name, &mut conv)?);
        }
        let mut kwargs = Vec::with_capacity(nkw);
        for k in 0..nkw {
            let n = self.vslot(kwnames, u32::try_from(k).unwrap_or(u32::MAX));
            let len = self.str_ref(n).len();
            if !self.hold(&mut conv, len) {
                return Err(self.err(T::MemoryError, ""));
            }
            let v = self.exec.stack[args + npos + k];
            let hv = self.host_arg(v, &name, &mut conv)?;
            kwargs.push((String::from(self.str_ref(n)), hv));
        }
        let id = self.wire_commit_call(function)?;
        Ok(HostCall {
            id,
            function,
            name,
            args: pos,
            kwargs,
        })
    }
}
