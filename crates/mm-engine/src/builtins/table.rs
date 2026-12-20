//! Native signatures and their dispatch targets in manifest order.

use super::{
    Def, T, VAR, args, asyncio, bi_int, bi_locals, bi_repr, bi_str, cold_unlinked, constructors,
    dict, exc_init_unbound, exceptions, folds, functions, generators, list, prelude, set, slots,
    sort,
};
#[cfg(feature = "asyncio")]
use super::{aio_future, aio_set};

macro_rules! n {
    ($name:literal, $owner:expr, $min:expr, $max:expr, $params:expr, $kw:expr, $f:expr) => {
        Def {
            name: $name,
            owner: $owner,
            min: $min,
            max: $max,
            params: $params,
            kwonly: $kw,
            module: None,
            f: $f,
            cold: false,
        }
    };
}

/// A cold builtin/method implemented in `mm-natives`.
macro_rules! cn {
    ($name:literal, $owner:expr, $min:expr, $max:expr, $params:expr, $kw:expr) => {
        Def {
            name: $name,
            owner: $owner,
            min: $min,
            max: $max,
            params: $params,
            kwonly: $kw,
            module: None,
            f: cold_unlinked,
            cold: true,
        }
    };
}

/// A function of bundled module `$module`.
macro_rules! m {
    ($module:literal, $name:literal, $min:expr, $max:expr, $params:expr, $kw:expr, $f:expr) => {
        Def {
            name: $name,
            owner: None,
            min: $min,
            max: $max,
            params: $params,
            kwonly: $kw,
            module: Some($module),
            f: $f,
            cold: false,
        }
    };
}

/// A cold function of bundled module `$module`, implemented in `mm-natives`.
macro_rules! cm {
    ($module:literal, $name:literal, $min:expr, $max:expr, $params:expr, $kw:expr) => {
        Def {
            name: $name,
            owner: None,
            min: $min,
            max: $max,
            params: $params,
            kwonly: $kw,
            module: Some($module),
            f: cold_unlinked,
            cold: true,
        }
    };
}

/// The module of a method's unbound twin: a native with an owner that no
/// method lookup finds ([`super::pack`] puts it among the functions), which a type
/// gives for `T.name` in place of the method ([`super::unbound`]).
pub(super) const UNBOUND: &str = "";

macro_rules! u {
    ($name:literal, $owner:expr, $min:expr, $max:expr, $params:expr, $kw:expr, $f:expr) => {
        Def {
            name: $name,
            owner: $owner,
            min: $min,
            max: $max,
            params: $params,
            kwonly: $kw,
            module: Some(UNBOUND),
            f: $f,
            cold: false,
        }
    };
}

/// A cold unbound twin implemented in `mm-natives`.
macro_rules! cu {
    ($name:literal, $owner:expr, $min:expr, $max:expr, $params:expr, $kw:expr) => {
        Def {
            name: $name,
            owner: $owner,
            min: $min,
            max: $max,
            params: $params,
            kwonly: $kw,
            module: Some(UNBOUND),
            f: cold_unlinked,
            cold: true,
        }
    };
}

const NO: &[&str] = &[];
const L: Option<T> = Some(T::list);
const D: Option<T> = Some(T::dict);
const S: Option<T> = Some(T::str);
const TU: Option<T> = Some(T::tuple);
const RA: Option<T> = Some(T::range);
const SE: Option<T> = Some(T::set);
const FS: Option<T> = Some(T::frozenset);
const IO: Option<T> = Some(T::TextIOWrapper);
const OB: Option<T> = Some(T::object);
const BE: Option<T> = Some(T::BaseException);
const UD: Option<T> = Some(T::UnicodeDecodeError);
const UE: Option<T> = Some(T::UnicodeEncodeError);
const GE: Option<T> = Some(T::generator);
const CO: Option<T> = Some(T::coroutine);
const CI: Option<T> = Some(T::callable_iterator);
#[cfg(feature = "re")]
const MA: Option<T> = Some(T::Match);
const PR: Option<T> = Some(T::property);
const BY: Option<T> = Some(T::bytes);
const BA: Option<T> = Some(T::bytearray);
const IN: Option<T> = Some(T::int);
const FL: Option<T> = Some(T::float);
const TY: Option<T> = Some(T::type_);
#[cfg(feature = "asyncio")]
const TK: Option<T> = Some(T::Task);
const FU: Option<T> = Some(T::Future);
#[cfg(feature = "asyncio")]
const GA: Option<T> = Some(T::GatheringFuture);

/// Helpers only the prelude sees (module `_prelude`).
macro_rules! p {
    ($name:literal, $min:expr, $max:expr, $f:expr) => {
        m!("_prelude", $name, $min, $max, NO, NO, $f)
    };
}

/// Every builtin as written; [`NATIVES`] orders and packs them.
pub(super) const DEFS: &[Def] = &[
    n!(
        "print",
        None,
        0,
        VAR,
        NO,
        &["sep", "end", "file", "flush"],
        functions::bi_print
    ),
    n!("len", None, 1, 1, NO, NO, functions::bi_len),
    n!("repr", None, 1, 1, NO, NO, bi_repr),
    n!("isinstance", None, 2, 2, NO, NO, functions::bi_isinstance),
    n!("abs", None, 1, 1, NO, NO, functions::bi_abs),
    n!(
        "min",
        None,
        1,
        VAR,
        NO,
        &["key", "default"],
        functions::bi_min
    ),
    n!(
        "max",
        None,
        1,
        VAR,
        NO,
        &["key", "default"],
        functions::bi_max
    ),
    n!("sum", None, 1, 2, &["", "start"], NO, folds::bi_sum),
    n!(
        "sorted",
        None,
        1,
        1,
        NO,
        &["key", "reverse"],
        sort::bi_sorted
    ),
    n!("any", None, 1, 1, NO, NO, functions::bi_any),
    n!("all", None, 1, 1, NO, NO, functions::bi_all),
    n!("hash", None, 1, 1, NO, NO, functions::bi_hash),
    n!("id", None, 1, 1, NO, NO, functions::bi_id),
    n!("iter", None, 1, 2, NO, NO, functions::bi_iter),
    n!("next", None, 1, 2, NO, NO, functions::bi_next),
    n!("reversed", None, 1, 1, NO, NO, functions::bi_reversed),
    cn!("round", None, 1, 2, &["number", "ndigits"], NO),
    cn!("divmod", None, 2, 2, NO, NO),
    cn!("pow", None, 2, 3, &["base", "exp", "mod"], NO),
    cn!("chr", None, 1, 1, NO, NO),
    cn!("ord", None, 1, 1, NO, NO),
    n!("bin", None, 1, 1, NO, NO, functions::bi_bin),
    n!("hex", None, 1, 1, NO, NO, functions::bi_hex),
    n!("oct", None, 1, 1, NO, NO, functions::bi_oct),
    n!("callable", None, 1, 1, NO, NO, functions::bi_callable),
    n!("format", None, 1, 2, NO, NO, functions::bi_format),
    n!("getattr", None, 2, 3, NO, NO, functions::bi_getattr),
    n!("hasattr", None, 2, 2, NO, NO, prelude::bi_hasattr),
    cn!("vars", None, 0, 1, NO, NO),
    // `<scope>`: what a compiled zero-argument `dir()` passes (compiler).
    cn!("dir", None, 0, 1, NO, &["<scope>"]),
    n!("ascii", None, 1, 1, NO, NO, functions::bi_ascii),
    n!("issubclass", None, 2, 2, NO, NO, functions::bi_issubclass),
    n!("setattr", None, 3, 3, NO, NO, functions::bi_setattr),
    n!("delattr", None, 2, 2, NO, NO, functions::bi_delattr),
    n!(
        "property",
        None,
        0,
        4,
        &["fget", "fset", "fdel", "doc"],
        NO,
        functions::bi_property
    ),
    n!(
        "staticmethod",
        None,
        1,
        1,
        NO,
        NO,
        functions::bi_staticmethod
    ),
    n!("classmethod", None, 1, 1, NO, NO, functions::bi_classmethod),
    n!("super", None, 0, 2, NO, NO, functions::bi_super),
    // Type constructors (installed as the type objects, not by name).
    n!("int", None, 0, 2, &["", "base"], NO, bi_int),
    n!("float", None, 0, 1, NO, NO, constructors::bi_float),
    n!(
        "str",
        None,
        0,
        3,
        &["object", "encoding", "errors"],
        NO,
        bi_str
    ),
    cn!("bytes", None, 0, 3, &["source", "encoding", "errors"], NO),
    cn!(
        "bytearray",
        None,
        0,
        3,
        &["source", "encoding", "errors"],
        NO
    ),
    n!("bool", None, 0, 1, NO, NO, constructors::bi_bool),
    n!("list", None, 0, 1, NO, NO, constructors::bi_list),
    n!("tuple", None, 0, 1, NO, NO, constructors::bi_tuple),
    n!("dict", None, 0, 1, NO, &["**"], constructors::bi_dict),
    n!("set", None, 0, 1, NO, NO, constructors::bi_set),
    n!("frozenset", None, 0, 1, NO, NO, constructors::bi_frozenset),
    n!("range", None, 1, 3, NO, NO, constructors::bi_range),
    n!("type", None, 0, VAR, NO, &["**"], constructors::bi_type),
    n!(
        "enumerate",
        None,
        1,
        2,
        &["iterable", "start"],
        NO,
        constructors::bi_enumerate
    ),
    n!("zip", None, 0, VAR, NO, &["strict"], constructors::bi_zip),
    n!("slice", None, 1, 3, NO, NO, constructors::bi_slice),
    n!("object", None, 0, 0, NO, NO, constructors::bi_object),
    // object
    n!("__init__", OB, 1, VAR, NO, &["**"], slots::object_init),
    // Slot wrappers of builtin types (`list.__getitem__`, `super().__setitem__`
    // in a subclass): the VM operation on the (unwrapped) receiver.
    n!("__getitem__", L, 2, 2, NO, NO, slots::slot_getitem),
    n!("__setitem__", L, 3, 3, NO, NO, slots::slot_setitem),
    n!("__delitem__", L, 2, 2, NO, NO, slots::slot_delitem),
    n!("__len__", L, 1, 1, NO, NO, slots::slot_len),
    n!("__contains__", L, 2, 2, NO, NO, slots::slot_contains),
    n!("__iter__", L, 1, 1, NO, NO, slots::slot_iter),
    n!("__reversed__", L, 1, 1, NO, NO, functions::slot_reversed),
    n!("__repr__", L, 1, 1, NO, NO, slots::slot_repr),
    n!("__eq__", L, 2, 2, NO, NO, slots::slot_eq),
    n!("__ne__", L, 2, 2, NO, NO, slots::slot_ne),
    n!("__lt__", L, 2, 2, NO, NO, slots::slot_lt),
    n!("__le__", L, 2, 2, NO, NO, slots::slot_le),
    n!("__gt__", L, 2, 2, NO, NO, slots::slot_gt),
    n!("__ge__", L, 2, 2, NO, NO, slots::slot_ge),
    n!("__getitem__", D, 2, 2, NO, NO, slots::slot_getitem),
    n!("__setitem__", D, 3, 3, NO, NO, slots::slot_setitem),
    n!("__delitem__", D, 2, 2, NO, NO, slots::slot_delitem),
    n!("__len__", D, 1, 1, NO, NO, slots::slot_len),
    n!("__contains__", D, 2, 2, NO, NO, slots::slot_contains),
    n!("__iter__", D, 1, 1, NO, NO, slots::slot_iter),
    n!("__reversed__", D, 1, 1, NO, NO, functions::slot_reversed),
    n!("__repr__", D, 1, 1, NO, NO, slots::slot_repr),
    n!("__eq__", D, 2, 2, NO, NO, slots::slot_eq),
    n!("__ne__", D, 2, 2, NO, NO, slots::slot_ne),
    n!("__getitem__", TU, 2, 2, NO, NO, slots::slot_getitem),
    n!("__len__", TU, 1, 1, NO, NO, slots::slot_len),
    n!("__contains__", TU, 2, 2, NO, NO, slots::slot_contains),
    n!("__iter__", TU, 1, 1, NO, NO, slots::slot_iter),
    n!("__repr__", TU, 1, 1, NO, NO, slots::slot_repr),
    n!("__eq__", TU, 2, 2, NO, NO, slots::slot_eq),
    n!("__ne__", TU, 2, 2, NO, NO, slots::slot_ne),
    n!("__lt__", TU, 2, 2, NO, NO, slots::slot_lt),
    n!("__le__", TU, 2, 2, NO, NO, slots::slot_le),
    n!("__gt__", TU, 2, 2, NO, NO, slots::slot_gt),
    n!("__ge__", TU, 2, 2, NO, NO, slots::slot_ge),
    n!("__hash__", TU, 1, 1, NO, NO, slots::slot_hash),
    n!("__getitem__", S, 2, 2, NO, NO, slots::slot_getitem),
    n!("__len__", S, 1, 1, NO, NO, slots::slot_len),
    n!("__contains__", S, 2, 2, NO, NO, slots::slot_contains),
    n!("__iter__", S, 1, 1, NO, NO, slots::slot_iter),
    n!("__repr__", S, 1, 1, NO, NO, slots::slot_repr),
    n!("__str__", S, 1, 1, NO, NO, slots::str_str),
    n!("__eq__", S, 2, 2, NO, NO, slots::slot_eq),
    n!("__ne__", S, 2, 2, NO, NO, slots::slot_ne),
    n!("__lt__", S, 2, 2, NO, NO, slots::slot_lt),
    n!("__le__", S, 2, 2, NO, NO, slots::slot_le),
    n!("__gt__", S, 2, 2, NO, NO, slots::slot_gt),
    n!("__ge__", S, 2, 2, NO, NO, slots::slot_ge),
    n!("__hash__", S, 1, 1, NO, NO, slots::slot_hash),
    n!("__len__", SE, 1, 1, NO, NO, slots::slot_len),
    n!("__contains__", SE, 2, 2, NO, NO, slots::slot_contains),
    n!("__iter__", SE, 1, 1, NO, NO, slots::slot_iter),
    n!("__repr__", SE, 1, 1, NO, NO, slots::slot_repr),
    n!("__eq__", SE, 2, 2, NO, NO, slots::slot_eq),
    n!("__ne__", SE, 2, 2, NO, NO, slots::slot_ne),
    n!("__lt__", SE, 2, 2, NO, NO, slots::slot_lt),
    n!("__le__", SE, 2, 2, NO, NO, slots::slot_le),
    n!("__gt__", SE, 2, 2, NO, NO, slots::slot_gt),
    n!("__ge__", SE, 2, 2, NO, NO, slots::slot_ge),
    n!("__len__", FS, 1, 1, NO, NO, slots::slot_len),
    n!("__contains__", FS, 2, 2, NO, NO, slots::slot_contains),
    n!("__iter__", FS, 1, 1, NO, NO, slots::slot_iter),
    n!("__repr__", FS, 1, 1, NO, NO, slots::slot_repr),
    n!("__eq__", FS, 2, 2, NO, NO, slots::slot_eq),
    n!("__ne__", FS, 2, 2, NO, NO, slots::slot_ne),
    n!("__lt__", FS, 2, 2, NO, NO, slots::slot_lt),
    n!("__le__", FS, 2, 2, NO, NO, slots::slot_le),
    n!("__gt__", FS, 2, 2, NO, NO, slots::slot_gt),
    n!("__ge__", FS, 2, 2, NO, NO, slots::slot_ge),
    n!("__hash__", FS, 1, 1, NO, NO, slots::slot_hash),
    n!("__getitem__", BY, 2, 2, NO, NO, slots::slot_getitem),
    n!("__len__", BY, 1, 1, NO, NO, slots::slot_len),
    n!("__contains__", BY, 2, 2, NO, NO, slots::slot_contains),
    n!("__iter__", BY, 1, 1, NO, NO, slots::slot_iter),
    n!("__repr__", BY, 1, 1, NO, NO, slots::slot_repr),
    n!("__eq__", BY, 2, 2, NO, NO, slots::slot_eq),
    n!("__ne__", BY, 2, 2, NO, NO, slots::slot_ne),
    n!("__lt__", BY, 2, 2, NO, NO, slots::slot_lt),
    n!("__le__", BY, 2, 2, NO, NO, slots::slot_le),
    n!("__gt__", BY, 2, 2, NO, NO, slots::slot_gt),
    n!("__ge__", BY, 2, 2, NO, NO, slots::slot_ge),
    n!("__hash__", BY, 1, 1, NO, NO, slots::slot_hash),
    n!("__repr__", IN, 1, 1, NO, NO, slots::slot_repr),
    n!("__eq__", IN, 2, 2, NO, NO, slots::slot_eq),
    n!("__ne__", IN, 2, 2, NO, NO, slots::slot_ne),
    n!("__lt__", IN, 2, 2, NO, NO, slots::slot_lt),
    n!("__le__", IN, 2, 2, NO, NO, slots::slot_le),
    n!("__gt__", IN, 2, 2, NO, NO, slots::slot_gt),
    n!("__ge__", IN, 2, 2, NO, NO, slots::slot_ge),
    n!("__hash__", IN, 1, 1, NO, NO, slots::slot_hash),
    n!("__repr__", FL, 1, 1, NO, NO, slots::slot_repr),
    n!("__eq__", FL, 2, 2, NO, NO, slots::slot_eq),
    n!("__ne__", FL, 2, 2, NO, NO, slots::slot_ne),
    n!("__lt__", FL, 2, 2, NO, NO, slots::slot_lt),
    n!("__le__", FL, 2, 2, NO, NO, slots::slot_le),
    n!("__gt__", FL, 2, 2, NO, NO, slots::slot_gt),
    n!("__ge__", FL, 2, 2, NO, NO, slots::slot_ge),
    n!("__hash__", FL, 1, 1, NO, NO, slots::slot_hash),
    n!("__init__", L, 1, 2, NO, NO, slots::list_init),
    n!("__init__", D, 1, 2, NO, &["**"], dict::dict_update),
    n!("__init__", SE, 1, 2, NO, NO, slots::set_init),
    n!("__new__", TU, 1, VAR, NO, &["**"], slots::tuple_new),
    n!("__new__", L, 1, VAR, NO, &["**"], slots::list_new),
    n!("__new__", D, 1, VAR, NO, &["**"], slots::dict_new),
    n!("__new__", SE, 1, VAR, NO, &["**"], slots::set_new),
    n!("__new__", IN, 1, VAR, NO, &["**"], slots::int_new),
    n!("__new__", S, 1, VAR, NO, &["**"], slots::str_new),
    n!("__new__", FL, 1, VAR, NO, &["**"], slots::float_new),
    n!("__new__", BY, 1, VAR, NO, &["**"], slots::bytes_new),
    n!("__new__", OB, 1, VAR, NO, &["**"], slots::object_new),
    cn!("__repr__", OB, 1, 1, NO, NO),
    cn!("__str__", OB, 1, 1, NO, NO),
    cn!("__format__", OB, 2, 2, NO, NO),
    n!("__eq__", OB, 2, 2, NO, NO, slots::object_eq),
    n!("__ne__", OB, 2, 2, NO, NO, slots::object_ne),
    n!("__hash__", OB, 1, 1, NO, NO, slots::object_hash),
    n!("__setattr__", OB, 3, 3, NO, NO, slots::object_setattr),
    n!(
        "__getattribute__",
        OB,
        2,
        2,
        NO,
        NO,
        slots::object_getattribute
    ),
    n!("__delattr__", OB, 2, 2, NO, NO, slots::object_delattr),
    cn!("__init_subclass__", OB, 1, 1, NO, &["**"]),
    cn!("mro", TY, 1, 1, NO, NO),
    // `_object___dir__`, `_type___dir__` and `_module___dir__` in the prelude.
    n!("__dir__", OB, 1, 1, NO, NO, args::to_module_twin),
    n!("__dir__", TY, 1, 1, NO, NO, args::to_module_twin),
    n!(
        "__dir__",
        Some(T::module),
        1,
        1,
        NO,
        NO,
        args::to_module_twin
    ),
    n!("__new__", TY, 4, 4, NO, &["**"], functions::type_dunder_new),
    n!(
        "__init__",
        TY,
        1,
        VAR,
        NO,
        &["**"],
        functions::type_dunder_init
    ),
    n!(
        "__call__",
        TY,
        1,
        VAR,
        NO,
        &["**"],
        functions::type_dunder_call
    ),
    n!("__setattr__", TY, 3, 3, NO, NO, slots::object_setattr),
    n!("__delattr__", TY, 2, 2, NO, NO, slots::object_delattr),
    // BaseException
    n!("__init__", BE, 1, VAR, NO, &["**"], exceptions::exc_init),
    cn!("__str__", BE, 1, 1, NO, NO),
    u!("__init__", BE, 1, VAR, NO, &["**"], exc_init_unbound),
    cu!("__str__", BE, 1, 1, NO, NO),
    n!(
        "__init__",
        UD,
        1,
        VAR,
        NO,
        &["**"],
        exceptions::unicode_decode_init
    ),
    n!(
        "__init__",
        UE,
        1,
        VAR,
        NO,
        &["**"],
        exceptions::unicode_encode_init
    ),
    cn!("__str__", UD, 1, 1, NO, NO),
    cn!("__str__", UE, 1, 1, NO, NO),
    cn!("__repr__", BE, 1, 1, NO, NO),
    cn!("with_traceback", BE, 2, 2, NO, NO),
    cn!("add_note", BE, 2, 2, NO, NO),
    // generator
    n!("send", GE, 2, 2, NO, NO, generators::gen_send),
    n!("throw", GE, 2, 4, NO, NO, generators::gen_throw),
    n!("close", GE, 1, 1, NO, NO, generators::gen_close),
    n!("__next__", GE, 1, 1, NO, NO, generators::gen_next),
    n!("__iter__", GE, 1, 1, NO, NO, generators::gen_iter),
    // coroutine
    n!("send", CO, 2, 2, NO, NO, generators::coro_send),
    n!("throw", CO, 2, 4, NO, NO, generators::coro_throw),
    n!("close", CO, 1, 1, NO, NO, generators::coro_close),
    n!("__await__", CO, 1, 1, NO, NO, generators::coro_await),
    n!("__next__", CI, 1, 1, NO, NO, generators::gen_next),
    n!("__iter__", CI, 1, 1, NO, NO, generators::self_iter),
    cn!("__length_hint__", Some(T::range_iterator), 1, 1, NO, NO),
    // property
    n!("__get__", PR, 2, 3, NO, NO, functions::descr_get),
    n!(
        "__get__",
        Some(T::function),
        2,
        3,
        NO,
        NO,
        functions::descr_get
    ),
    n!(
        "__get__",
        Some(T::classmethod),
        2,
        3,
        NO,
        NO,
        functions::descr_get
    ),
    n!(
        "__get__",
        Some(T::staticmethod),
        2,
        3,
        NO,
        NO,
        functions::descr_get
    ),
    cn!("getter", PR, 2, 2, NO, NO),
    cn!("setter", PR, 2, 2, NO, NO),
    cn!("deleter", PR, 2, 2, NO, NO),
    // list
    n!("append", L, 2, 2, NO, NO, list::list_append),
    n!("extend", L, 2, 2, NO, NO, list::list_extend),
    n!("pop", L, 1, 2, NO, NO, list::list_pop),
    n!("insert", L, 3, 3, NO, NO, list::list_insert),
    n!("remove", L, 2, 2, NO, NO, list::list_remove),
    n!("index", L, 2, 4, NO, NO, list::seq_index),
    n!("count", L, 2, 2, NO, NO, list::seq_count),
    n!("sort", L, 1, 1, NO, &["key", "reverse"], list::list_sort),
    n!("reverse", L, 1, 1, NO, NO, list::list_reverse),
    n!("copy", L, 1, 1, NO, NO, list::list_copy),
    n!("clear", L, 1, 1, NO, NO, list::list_clear),
    // tuple
    n!("index", TU, 2, 4, NO, NO, list::seq_index),
    n!("count", TU, 2, 2, NO, NO, list::seq_count),
    // range
    cn!("index", RA, 2, 2, NO, NO),
    cn!("count", RA, 2, 2, NO, NO),
    // dict
    n!("get", D, 2, 3, NO, NO, dict::dict_get),
    n!("pop", D, 2, 3, NO, NO, dict::dict_pop),
    n!("keys", D, 1, 1, NO, NO, dict::dict_keys),
    n!("values", D, 1, 1, NO, NO, dict::dict_values),
    n!("items", D, 1, 1, NO, NO, dict::dict_items),
    n!("setdefault", D, 2, 3, NO, NO, dict::dict_setdefault),
    n!("update", D, 1, 2, NO, &["**"], dict::dict_update),
    n!("copy", D, 1, 1, NO, NO, dict::dict_copy),
    n!("clear", D, 1, 1, NO, NO, dict::dict_clear),
    n!("popitem", D, 1, 1, NO, NO, dict::dict_popitem),
    n!("fromkeys", D, 2, 3, NO, NO, set::dict_fromkeys),
    // set
    n!("add", SE, 2, 2, NO, NO, set::set_add),
    n!("remove", SE, 2, 2, NO, NO, set::set_remove),
    n!("discard", SE, 2, 2, NO, NO, set::set_discard),
    n!("pop", SE, 1, 1, NO, NO, set::set_pop),
    n!("union", SE, 1, VAR, NO, NO, set::set_union),
    n!("intersection", SE, 1, VAR, NO, NO, set::set_intersection),
    n!("difference", SE, 1, VAR, NO, NO, set::set_difference),
    n!("update", SE, 1, VAR, NO, NO, set::set_update),
    n!("union", FS, 1, VAR, NO, NO, set::frozenset_union),
    n!(
        "intersection",
        FS,
        1,
        VAR,
        NO,
        NO,
        set::frozenset_intersection
    ),
    n!("difference", FS, 1, VAR, NO, NO, set::frozenset_difference),
    n!("issubset", FS, 2, 2, NO, NO, set::set_issubset),
    n!("issuperset", FS, 2, 2, NO, NO, set::set_issuperset),
    n!("isdisjoint", FS, 2, 2, NO, NO, set::set_isdisjoint),
    n!("copy", FS, 1, 1, NO, NO, set::set_copy),
    n!(
        "symmetric_difference",
        FS,
        2,
        2,
        NO,
        NO,
        set::set_symmetric_difference
    ),
    n!("issubset", SE, 2, 2, NO, NO, set::set_issubset),
    n!("issuperset", SE, 2, 2, NO, NO, set::set_issuperset),
    n!(
        "symmetric_difference",
        SE,
        2,
        2,
        NO,
        NO,
        set::set_symmetric_difference
    ),
    n!(
        "symmetric_difference_update",
        SE,
        2,
        2,
        NO,
        NO,
        set::set_symmetric_difference_update
    ),
    n!(
        "intersection_update",
        SE,
        1,
        VAR,
        NO,
        NO,
        set::set_intersection_update
    ),
    n!(
        "difference_update",
        SE,
        1,
        VAR,
        NO,
        NO,
        set::set_difference_update
    ),
    n!("isdisjoint", SE, 2, 2, NO, NO, set::set_isdisjoint),
    n!(
        "isdisjoint",
        Some(T::dict_keys),
        2,
        2,
        NO,
        NO,
        set::view_isdisjoint
    ),
    n!(
        "isdisjoint",
        Some(T::dict_items),
        2,
        2,
        NO,
        NO,
        set::view_isdisjoint
    ),
    n!("copy", SE, 1, 1, NO, NO, set::set_copy),
    n!("clear", SE, 1, 1, NO, NO, set::set_clear),
    // str
    n!("join", S, 2, 2, NO, NO, crate::strmeth::join),
    n!(
        "split",
        S,
        1,
        3,
        &["", "sep", "maxsplit"],
        NO,
        crate::strmeth::split
    ),
    n!(
        "rsplit",
        S,
        1,
        3,
        &["", "sep", "maxsplit"],
        NO,
        crate::strmeth::rsplit
    ),
    n!("strip", S, 1, 2, NO, NO, crate::strmeth::strip),
    n!("lstrip", S, 1, 2, NO, NO, crate::strmeth::lstrip),
    n!("rstrip", S, 1, 2, NO, NO, crate::strmeth::rstrip),
    n!("startswith", S, 2, 4, NO, NO, crate::strmeth::startswith),
    n!("endswith", S, 2, 4, NO, NO, crate::strmeth::endswith),
    n!(
        "replace",
        S,
        3,
        4,
        &["", "", "", "count"],
        NO,
        crate::strmeth::replace
    ),
    n!("upper", S, 1, 1, NO, NO, crate::strmeth::upper),
    n!("lower", S, 1, 1, NO, NO, crate::strmeth::lower),
    n!("find", S, 2, 4, NO, NO, crate::strmeth::find),
    n!("rfind", S, 2, 4, NO, NO, crate::strmeth::rfind),
    n!("index", S, 2, 4, NO, NO, crate::strmeth::index),
    n!("rindex", S, 2, 4, NO, NO, crate::strmeth::rindex),
    n!("count", S, 2, 4, NO, NO, crate::strmeth::count),
    n!("isdigit", S, 1, 1, NO, NO, crate::strmeth::isdigit),
    n!("isdecimal", S, 1, 1, NO, NO, crate::strmeth::isdecimal),
    n!("isalpha", S, 1, 1, NO, NO, crate::strmeth::isalpha),
    n!("isalnum", S, 1, 1, NO, NO, crate::strmeth::isalnum),
    n!(
        "isidentifier",
        S,
        1,
        1,
        NO,
        NO,
        crate::strmeth::isidentifier
    ),
    n!("isspace", S, 1, 1, NO, NO, crate::strmeth::isspace),
    n!("isascii", S, 1, 1, NO, NO, crate::strmeth::isascii),
    n!("isupper", S, 1, 1, NO, NO, crate::strmeth::isupper),
    n!("islower", S, 1, 1, NO, NO, crate::strmeth::islower),
    n!("title", S, 1, 1, NO, NO, crate::strmeth::title),
    n!("capitalize", S, 1, 1, NO, NO, crate::strmeth::capitalize),
    n!("casefold", S, 1, 1, NO, NO, crate::strmeth::casefold),
    n!("zfill", S, 2, 2, NO, NO, crate::strmeth::zfill),
    n!(
        "expandtabs",
        S,
        1,
        2,
        &["", "tabsize"],
        NO,
        crate::strmeth::expandtabs
    ),
    n!("center", S, 2, 3, NO, NO, crate::strmeth::center),
    n!("ljust", S, 2, 3, NO, NO, crate::strmeth::ljust),
    n!("rjust", S, 2, 3, NO, NO, crate::strmeth::rjust),
    n!(
        "splitlines",
        S,
        1,
        2,
        &["", "keepends"],
        NO,
        crate::strmeth::splitlines
    ),
    n!("partition", S, 2, 2, NO, NO, crate::strmeth::partition),
    n!("rpartition", S, 2, 2, NO, NO, crate::strmeth::rpartition),
    n!("format", S, 1, VAR, NO, &["**"], crate::strmeth::format),
    n!(
        "removeprefix",
        S,
        2,
        2,
        NO,
        NO,
        crate::strmeth::removeprefix
    ),
    n!(
        "removesuffix",
        S,
        2,
        2,
        NO,
        NO,
        crate::strmeth::removesuffix
    ),
    n!("translate", S, 2, 2, NO, NO, crate::strmeth::translate),
    n!("maketrans", S, 2, 4, NO, NO, args::to_module_twin),
    cn!("encode", S, 1, 3, &["", "encoding", "errors"], NO),
    // bytes
    cn!("decode", BY, 1, 3, &["", "encoding", "errors"], NO),
    cn!("hex", BY, 1, 3, &["", "sep", "bytes_per_sep"], NO),
    cn!("fromhex", BY, 2, 2, NO, NO),
    cn!("translate", BY, 2, 3, &["", "", "delete"], NO),
    // bytearray: the mutators; the rest is bytes' run (`method_index`).
    n!("__setitem__", BA, 3, 3, NO, NO, slots::slot_setitem),
    n!("__delitem__", BA, 2, 2, NO, NO, slots::slot_delitem),
    n!("append", BA, 2, 2, NO, NO, crate::bytearray::append),
    n!("extend", BA, 2, 2, NO, NO, crate::bytearray::extend),
    n!("insert", BA, 3, 3, NO, NO, crate::bytearray::insert),
    n!("pop", BA, 1, 2, NO, NO, crate::bytearray::pop),
    n!("remove", BA, 2, 2, NO, NO, crate::bytearray::remove),
    n!("clear", BA, 1, 1, NO, NO, crate::bytearray::clear),
    n!("reverse", BA, 1, 1, NO, NO, crate::bytearray::reverse),
    n!("copy", BA, 1, 1, NO, NO, crate::bytearray::copy),
    cn!("find", BY, 2, 4, NO, NO),
    cn!("rfind", BY, 2, 4, NO, NO),
    cn!("index", BY, 2, 4, NO, NO),
    cn!("count", BY, 2, 4, NO, NO),
    cn!("startswith", BY, 2, 4, NO, NO),
    cn!("endswith", BY, 2, 4, NO, NO),
    cn!("split", BY, 1, 3, &["", "sep", "maxsplit"], NO),
    cn!("rsplit", BY, 1, 3, &["", "sep", "maxsplit"], NO),
    cn!("join", BY, 2, 2, NO, NO),
    cn!("strip", BY, 1, 2, NO, NO),
    cn!("lstrip", BY, 1, 2, NO, NO),
    cn!("rstrip", BY, 1, 2, NO, NO),
    cn!("replace", BY, 3, 4, NO, NO),
    cn!("upper", BY, 1, 1, NO, NO),
    cn!("lower", BY, 1, 1, NO, NO),
    cn!("isascii", BY, 1, 1, NO, NO),
    cn!("isalpha", BY, 1, 1, NO, NO),
    cn!("isalnum", BY, 1, 1, NO, NO),
    cn!("isdigit", BY, 1, 1, NO, NO),
    cn!("ljust", BY, 2, 3, NO, NO),
    cn!("partition", BY, 2, 2, NO, NO),
    cn!("rpartition", BY, 2, 2, NO, NO),
    // int
    cn!("bit_length", IN, 1, 1, NO, NO),
    cn!("bit_count", IN, 1, 1, NO, NO),
    cn!("conjugate", IN, 1, 1, NO, NO),
    cn!("is_integer", IN, 1, 1, NO, NO),
    cn!("as_integer_ratio", IN, 1, 1, NO, NO),
    cn!(
        "to_bytes",
        IN,
        1,
        3,
        &["", "length", "byteorder"],
        &["signed"]
    ),
    cn!(
        "from_bytes",
        IN,
        2,
        3,
        &["", "bytes", "byteorder"],
        &["signed"]
    ),
    // float
    cn!("is_integer", FL, 1, 1, NO, NO),
    cn!("conjugate", FL, 1, 1, NO, NO),
    cn!("as_integer_ratio", FL, 1, 1, NO, NO),
    // sys.stdout / sys.stderr
    cn!("write", IO, 2, 2, NO, NO),
    cn!("flush", IO, 1, 1, NO, NO),
    cn!("writelines", IO, 2, 2, NO, NO),
    // asyncio (host futures keep `done`, `result`, `exception`, `cancel`
    // and `cancelled` without it)
    #[cfg(feature = "asyncio")]
    m!(
        "asyncio",
        "gather",
        0,
        VAR,
        NO,
        &["return_exceptions"],
        asyncio::aio_gather
    ),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_run", 2, 2, NO, NO, asyncio::aio_run),
    #[cfg(feature = "asyncio")]
    m!(
        "asyncio",
        "create_task",
        1,
        1,
        &["coro"],
        &["name", "context"],
        asyncio::aio_create_task_running
    ),
    #[cfg(feature = "asyncio")]
    m!(
        "_mm",
        "aio_create_task",
        1,
        1,
        &["coro"],
        &["name", "context"],
        asyncio::aio_create_task
    ),
    #[cfg(feature = "asyncio")]
    n!("done", TK, 1, 1, NO, NO, asyncio::aio_done),
    #[cfg(feature = "asyncio")]
    n!("result", TK, 1, 1, NO, NO, asyncio::aio_result),
    #[cfg(feature = "asyncio")]
    n!("exception", TK, 1, 1, NO, NO, asyncio::aio_exception),
    #[cfg(feature = "asyncio")]
    n!(
        "cancel",
        TK,
        1,
        2,
        &["self", "msg"],
        NO,
        asyncio::aio_cancel
    ),
    #[cfg(feature = "asyncio")]
    n!("cancelled", TK, 1, 1, NO, NO, asyncio::aio_cancelled),
    #[cfg(feature = "asyncio")]
    n!("get_name", TK, 1, 1, NO, NO, asyncio::aio_get_name),
    #[cfg(feature = "asyncio")]
    n!(
        "set_name",
        TK,
        2,
        2,
        &["self", "value"],
        NO,
        asyncio::aio_set_name
    ),
    #[cfg(feature = "asyncio")]
    n!("get_coro", TK, 1, 1, NO, NO, asyncio::aio_get_coro),
    #[cfg(feature = "asyncio")]
    n!(
        "set_result",
        FU,
        2,
        2,
        &["self", "result"],
        NO,
        asyncio::aio_set_result
    ),
    #[cfg(feature = "asyncio")]
    n!(
        "set_exception",
        FU,
        2,
        2,
        &["self", "exception"],
        NO,
        asyncio::aio_set_exception
    ),
    n!("done", FU, 1, 1, NO, NO, asyncio::aio_done),
    n!("result", FU, 1, 1, NO, NO, asyncio::aio_result),
    n!("exception", FU, 1, 1, NO, NO, asyncio::aio_exception),
    n!(
        "cancel",
        FU,
        1,
        2,
        &["self", "msg"],
        NO,
        asyncio::aio_cancel
    ),
    n!("cancelled", FU, 1, 1, NO, NO, asyncio::aio_cancelled),
    #[cfg(feature = "asyncio")]
    n!("done", GA, 1, 1, NO, NO, asyncio::aio_done),
    #[cfg(feature = "asyncio")]
    n!("result", GA, 1, 1, NO, NO, asyncio::aio_result),
    #[cfg(feature = "asyncio")]
    n!("exception", GA, 1, 1, NO, NO, asyncio::aio_exception),
    #[cfg(feature = "asyncio")]
    n!(
        "cancel",
        GA,
        1,
        2,
        &["self", "msg"],
        NO,
        asyncio::aio_cancel
    ),
    #[cfg(feature = "asyncio")]
    n!("cancelled", GA, 1, 1, NO, NO, asyncio::aio_cancelled),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_future", 0, 0, NO, NO, aio_future),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_set", 2, 2, NO, NO, aio_set),
    #[cfg(feature = "asyncio")]
    m!(
        "_mm",
        "aio_current_task",
        0,
        0,
        NO,
        NO,
        asyncio::aio_current_task
    ),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_all_tasks", 0, 0, NO, NO, asyncio::aio_all_tasks),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_name_set", 2, 2, NO, NO, asyncio::aio_name_set),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_running", 0, 0, NO, NO, asyncio::aio_running),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_set_exc", 2, 2, NO, NO, asyncio::aio_set_exc),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_tasks", 0, 0, NO, NO, asyncio::aio_tasks),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_stop", 1, 1, NO, NO, asyncio::aio_stop),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_main_end", 2, 2, NO, NO, asyncio::aio_main_end),
    #[cfg(feature = "asyncio")]
    m!(
        "asyncio",
        "sleep",
        1,
        2,
        &["delay", "result"],
        NO,
        asyncio::aio_sleep
    ),
    cm!("math", "exp", 1, 1, NO, NO),
    cm!("math", "atan", 1, 1, NO, NO),
    cm!("math", "cosh", 1, 1, NO, NO),
    cm!("math", "erfc", 1, 1, NO, NO),
    cm!("math", "fabs", 1, 1, NO, NO),
    cm!("math", "degrees", 1, 1, NO, NO),
    cm!("math", "radians", 1, 1, NO, NO),
    cm!("math", "exp2", 1, 1, NO, NO),
    cm!("math", "sin", 1, 1, NO, NO),
    cm!("math", "cos", 1, 1, NO, NO),
    cm!("math", "tan", 1, 1, NO, NO),
    cm!("math", "asin", 1, 1, NO, NO),
    cm!("math", "acos", 1, 1, NO, NO),
    cm!("math", "sqrt", 1, 1, NO, NO),
    cm!("math", "log2", 1, 1, NO, NO),
    cm!("math", "log10", 1, 1, NO, NO),
    cm!("math", "isnan", 1, 1, NO, NO),
    cm!("math", "isinf", 1, 1, NO, NO),
    cm!("math", "isfinite", 1, 1, NO, NO),
    cm!("math", "floor", 1, 1, NO, NO),
    cm!("math", "ceil", 1, 1, NO, NO),
    cm!("math", "trunc", 1, 1, NO, NO),
    cm!("math", "modf", 1, 1, NO, NO),
    cm!("math", "frexp", 1, 1, NO, NO),
    cm!("math", "lgamma", 1, 1, NO, NO),
    cm!("math", "factorial", 1, 1, NO, NO),
    cm!("math", "isqrt", 1, 1, NO, NO),
    cm!("math", "atan2", 2, 2, NO, NO),
    cm!("math", "pow", 2, 2, NO, NO),
    cm!("math", "fmod", 2, 2, NO, NO),
    cm!("math", "copysign", 2, 2, NO, NO),
    cm!("math", "ldexp", 2, 2, NO, NO),
    cm!("math", "log", 1, 2, NO, NO),
    cm!("math", "gcd", 0, VAR, NO, NO),
    cm!("math", "lcm", 0, VAR, NO, NO),
    cm!("math", "fsum", 1, 1, NO, NO),
    cm!("math", "prod", 1, 1, NO, &["start"]),
    cm!("math", "sumprod", 2, 2, NO, NO),
    cm!("math", "hypot", 0, VAR, NO, NO),
    cm!(
        "math",
        "isclose",
        2,
        2,
        &["a", "b"],
        &["rel_tol", "abs_tol"]
    ),
    cm!("sys", "setrecursionlimit", 1, 1, NO, NO),
    cm!("sys", "getrecursionlimit", 0, 0, NO, NO),
    cm!("sys", "exception", 0, 0, NO, NO),
    cm!("sys", "exc_info", 0, 0, NO, NO),
    cm!("traceback", "_extract", 2, 2, NO, NO),
    cm!("traceback", "_hint", 2, 2, NO, NO),
    #[cfg(feature = "ast")]
    cm!("ast", "_parse", 4, 4, NO, NO),
    #[cfg(feature = "tokenize")]
    cm!("tokenize", "_tokens", 1, 1, NO, NO),
    cm!("_mm", "module_dict", 0, 1, NO, NO),
    cm!("_mm", "signature", 7, 7, NO, NO),
    cm!("_mm", "nfkc_table", 0, 0, NO, NO),
    m!("_mm", "backing", 1, 1, NO, NO, crate::mmmod::mm_backing),
    cm!("_mm", "index", 1, 2, NO, NO),
    // Also `method`'s constructor (see `ctor`).
    cm!("_mm", "method", 2, 2, NO, NO),
    cm!("_mm", "clock", 0, 0, NO, NO),
    cm!("_mm", "tzif", 1, 1, NO, NO),
    cm!("_mm", "caller", 2, 2, NO, NO),
    // The prelude's `_exc_match_any`'s; in `_mm`, not a `p!` native,
    // because those are bound at startup (1,464 instructions [M]).
    cm!("_mm", "exc_match_part", 4, 4, NO, NO),
    cm!("_mm", "exc_name", 1, 1, NO, NO),
    m!(
        "_mm",
        "raise_next",
        0,
        1,
        NO,
        NO,
        crate::mmmod::mm_raise_next
    ),
    // The prelude's, here because prelude natives are bound at startup.
    cm!("_mm", "unicode_fields", 3, 3, NO, NO),
    cm!("_mm", "unicode_str", 1, 2, NO, NO),
    cm!("_mm", "make_class", 7, 7, NO, NO),
    m!("_mm", "ctx_get", 0, 0, NO, NO, asyncio::mm_ctx_get),
    m!("_mm", "ctx_swap", 1, 1, NO, NO, asyncio::mm_ctx_swap),
    m!("_mm", "ctx_copy", 0, 0, NO, NO, asyncio::mm_ctx_copy),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_task_ctx", 2, 2, NO, NO, asyncio::aio_task_ctx),
    #[cfg(feature = "asyncio")]
    m!(
        "_mm",
        "aio_unretrieved",
        0,
        0,
        NO,
        NO,
        asyncio::aio_unretrieved
    ),
    #[cfg(feature = "asyncio")]
    m!("_mm", "aio_escape", 0, 0, NO, NO, asyncio::aio_escape),
    cm!("_mm", "code_kind", 1, 1, NO, NO),
    cm!("_mm", "local_zone", 0, 0, NO, NO),
    // A builtin function in CPython; the work is itertools.py's `_tee_py`.
    m!("itertools", "tee", 1, 2, NO, NO, args::to_module_twin),
    cm!("_mm", "gc_collect", 0, 0, NO, NO),
    cm!("_mm", "gc_wait", 0, 0, NO, NO),
    cm!("_mm", "urandom", 1, 1, NO, NO),
    cm!("_mm", "hint", 1, 1, NO, NO),
    cm!("_mm", "nest", 1, 2, NO, NO),
    cm!("_mm", "host_help", 1, 1, NO, NO),
    cm!("_mm", "os_function", 1, 1, NO, NO),
    #[cfg(feature = "datetime")]
    cm!("_mm", "dt_iso", 2, 2, NO, NO),
    #[cfg(feature = "datetime")]
    cm!("_mm", "dt_ord", 3, 3, NO, NO),
    #[cfg(feature = "datetime")]
    cm!("_mm", "dt_ymd", 1, 1, NO, NO),
    #[cfg(feature = "datetime")]
    cm!("_mm", "dt_strptime", 2, 2, NO, NO),
    #[cfg(feature = "struct")]
    cm!("struct", "_calcsize", 1, 1, NO, NO),
    #[cfg(feature = "struct")]
    cm!("struct", "_pack", 2, 2, NO, NO),
    #[cfg(feature = "struct")]
    cm!("struct", "_calclen", 1, 1, NO, NO),
    #[cfg(feature = "struct")]
    cm!("struct", "_unpack", 4, 4, NO, NO),
    #[cfg(feature = "binascii")]
    cm!("binascii", "_b2a_base64", 2, 2, NO, NO),
    #[cfg(feature = "binascii")]
    cm!("binascii", "_a2b_base64", 2, 2, NO, NO),
    #[cfg(feature = "binascii")]
    cm!("binascii", "_hexlify", 1, 1, NO, NO),
    #[cfg(feature = "binascii")]
    cm!("binascii", "_unhexlify", 1, 1, NO, NO),
    #[cfg(feature = "unicodedata")]
    cm!("unicodedata", "category", 1, 1, NO, NO),
    #[cfg(feature = "unicodedata")]
    cm!("unicodedata", "combining", 1, 1, NO, NO),
    #[cfg(feature = "unicodedata")]
    cm!("unicodedata", "decomposition", 1, 1, NO, NO),
    #[cfg(feature = "unicodedata")]
    cm!("unicodedata", "decimal", 1, 2, NO, NO),
    #[cfg(feature = "unicodedata")]
    cm!("unicodedata", "digit", 1, 2, NO, NO),
    #[cfg(feature = "unicodedata")]
    cm!("unicodedata", "numeric", 1, 2, NO, NO),
    #[cfg(feature = "unicodedata")]
    cm!("unicodedata", "name", 1, 2, NO, NO),
    #[cfg(feature = "unicodedata")]
    cm!("unicodedata", "lookup", 1, 1, NO, NO),
    #[cfg(feature = "unicodedata")]
    cm!("unicodedata", "normalize", 2, 2, NO, NO),
    #[cfg(feature = "unicodedata")]
    cm!("unicodedata", "is_normalized", 2, 2, NO, NO),
    #[cfg(feature = "binascii")]
    cm!("binascii", "_crc32", 2, 2, NO, NO),
    #[cfg(feature = "binascii")]
    cm!("binascii", "_adler32", 2, 2, NO, NO),
    #[cfg(feature = "binascii")]
    cm!("binascii", "_crc_hqx", 2, 2, NO, NO),
    #[cfg(feature = "hashlib")]
    cm!("hashlib", "_h_new", 1, 3, NO, NO),
    #[cfg(feature = "hashlib")]
    cm!("hashlib", "_h_update", 2, 2, NO, NO),
    #[cfg(feature = "hashlib")]
    cm!("hashlib", "_h_copy", 1, 1, NO, NO),
    #[cfg(feature = "hashlib")]
    cm!("hashlib", "_h_digest", 2, 2, NO, NO),
    #[cfg(feature = "hashlib")]
    cm!("hashlib", "_h_pbkdf2", 5, 5, NO, NO),
    #[cfg(feature = "random")]
    cm!("random", "_mt_new", 0, 0, NO, NO),
    #[cfg(feature = "random")]
    cm!("random", "_mt_seed", 2, 2, NO, NO),
    #[cfg(feature = "random")]
    cm!("random", "_mt_chunk", 5, 5, NO, NO),
    #[cfg(feature = "random")]
    cm!("random", "_mt_random", 1, 1, NO, NO),
    #[cfg(feature = "random")]
    cm!("random", "_mt_bits", 2, 2, NO, NO),
    #[cfg(feature = "random")]
    cm!("random", "_mt_below", 2, 2, NO, NO),
    #[cfg(feature = "random")]
    cm!("random", "_mt_getstate", 1, 1, NO, NO),
    #[cfg(feature = "random")]
    cm!("random", "_mt_setstate", 2, 2, NO, NO),
    #[cfg(feature = "re")]
    cm!("re", "_exec", 7, 7, NO, NO),
    #[cfg(feature = "re")]
    cm!("re", "_pack", 1, 1, NO, NO),
    #[cfg(feature = "re")]
    cm!("re", "_fold", 2, 2, NO, NO),
    #[cfg(feature = "re")]
    cm!("re", "_match", 6, 6, NO, NO),
    #[cfg(feature = "re")]
    cn!("group", MA, 1, VAR, NO, NO),
    #[cfg(feature = "re")]
    cn!("__getitem__", MA, 2, 2, NO, NO),
    #[cfg(feature = "re")]
    cn!("groups", MA, 1, 2, &["", "default"], NO),
    #[cfg(feature = "re")]
    cn!("groupdict", MA, 1, 2, &["", "default"], NO),
    #[cfg(feature = "re")]
    cn!("start", MA, 1, 2, NO, NO),
    #[cfg(feature = "re")]
    cn!("end", MA, 1, 2, NO, NO),
    #[cfg(feature = "re")]
    cn!("span", MA, 1, 2, NO, NO),
    #[cfg(feature = "re")]
    cn!("expand", MA, 2, 2, &["", "template"], NO),
    #[cfg(feature = "re")]
    cn!("__copy__", MA, 1, 1, NO, NO),
    #[cfg(feature = "re")]
    cn!("__deepcopy__", MA, 2, 2, NO, NO),
    p!("_dict_probe", 5, 5, prelude::pl_dict_probe),
    // Not `_prelude`, which a session start binds: host classes and record
    // classes hold them by index (`REC_NEW`, `HOST_FIELD`).
    cm!("_mm", "rec_new", 1, VAR, NO, &["**"]),
    m!("_mm", "host_field", 2, 2, NO, NO, crate::host::host_field),
    p!("_pct", 3, 3, crate::percent::pl_pct),
    #[cfg(feature = "json")]
    p!("_json_encode", 10, 10, crate::json::pl_json_encode),
    #[cfg(feature = "json")]
    p!("_json_str", 2, 2, crate::json::pl_json_str),
    #[cfg(feature = "json")]
    p!("_json_float", 2, 2, crate::json::pl_json_float),
    #[cfg(feature = "json")]
    p!("_json_scan", 1, 4, crate::json::pl_json_scan),
    p!("_dict_insert", 4, 4, prelude::pl_dict_insert),
    p!("_dict_value_at", 2, 2, prelude::pl_dict_value_at),
    p!("_dict_set_at", 3, 3, prelude::pl_dict_set_at),
    p!("_dict_at", 2, 2, prelude::pl_dict_at),
    p!("_dict_del_at", 2, 2, prelude::pl_dict_del_at),
    p!("_set_probe", 6, 6, prelude::pl_set_probe),
    p!("_seq_scan", 4, 5, prelude::pl_seq_scan),
    p!("_more", 1, 4, prelude::pl_more),
    p!("_dict_scan", 4, 4, prelude::pl_dict_scan),
    p!("_walk_eq", 3, 3, prelude::pl_walk_eq),
    p!("_walk_ord", 3, 3, prelude::pl_walk_ord),
    p!("_walk_repr", 3, 3, prelude::pl_walk_repr),
    p!("_set_insert", 3, 4, prelude::pl_set_insert),
    p!("_set_table", 2, 2, prelude::pl_set_table),
    p!("_set_hashed_at", 2, 2, prelude::pl_set_hashed),
    p!("_cell_set", 2, 2, functions::pl_cell_set),
    p!("_build_class", 5, 5, functions::pl_build_class),
    // A builtin bound on its first lookup (`prelude::AS_BUILTINS`), so
    // startup does not pay for it.
    m!(
        "_prelude",
        "__import__",
        1,
        5,
        &["name", "globals", "locals", "fromlist", "level"],
        NO,
        prelude::bi_import
    ),
    p!("_set_exc_str", 2, 2, prelude::pl_set_exc_str),
    p!("_hash_tuple", 4, 4, prelude::pl_hash_tuple),
    p!("_list_replace", 2, 2, prelude::pl_list_replace),
    p!("_lazy", 1, 2, prelude::pl_lazy),
    p!("_native_name", 1, 1, prelude::pl_native_name),
    p!("_type_name", 1, 1, prelude::pl_type_name),
    p!("_cmp_error", 3, 3, prelude::pl_cmp_error),
    p!("_bx_base", 1, 1, slots::pl_bx_base),
    p!("_bx_init", 1, 1, slots::pl_bx_init),
    p!("_bx_make", 2, 2, slots::pl_bx_make),
    p!("_bx_value", 1, 1, crate::mmmod::mm_backing),
    p!("_sum_off", 1, 1, prelude::pl_sum_off),
    p!("_class_slot", 3, 3, prelude::pl_class_slot),
    p!("_index_callable", 1, 1, prelude::pl_index_callable),
    n!("locals", None, 0, 0, NO, NO, bi_locals),
    cm!("_mm", "locals", 0, 1, NO, NO),
];
