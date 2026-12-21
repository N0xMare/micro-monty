//! Exceptions: context chaining, tracebacks as `(code, pc)` pairs, and
//! pending hint data (rendered by `mm-natives::excmod`).

use crate::scratch::NativeText;
use crate::types::{T, ty};
use crate::vm::{Raised, Vm, exc_slot};
use alloc::{format, string::String, vec, vec::Vec};
use core::fmt::Write;
use mm_core::Value;

/// The text appended to the report's last line: a str, or the data of a
/// "Did you mean" computed when rendered, or `None`.
/// The data is a `(kind, name, data, locals, note)` tuple: `name` is
/// `NameError.name` and `AttributeError.name`; `data` the globals dict of
/// the raising frame (NameError), `AttributeError.obj`, or the module an
/// `ImportError` imported from; `locals` the frame's bound names, one per
/// line; `note` a fixed micro-monty sentence shown instead of a suggestion.
/// A `UnicodeDecodeError` or `UnicodeEncodeError`, which has no hint, keeps
/// its five fields here instead ([`Vm::unicode_init`]).
#[doc(hidden)]
pub const HINT: u32 = 5;
/// Hint kind: `NameError`.
#[doc(hidden)]
pub const PENDING_NAME: i64 = 0;
/// Hint kind: `AttributeError`.
#[doc(hidden)]
pub const PENDING_ATTR: i64 = 1;
/// Hint kind: `from m import name` `ImportError`.
#[doc(hidden)]
pub const PENDING_MODULE: i64 = 2;
/// The `locals` of a `NameError`'s hint data when the raising frame's
/// `self` has the missing name: CPython suggests `self.name`.
#[doc(hidden)]
pub const SELF_HAS_NAME: &str = "\0self";
/// `ImportError`'s keyword arguments (and attributes besides `msg`).
const IMPORT_ATTRS: [&str; 3] = ["name", "path", "name_from"];
/// `UnicodeDecodeError`'s and `UnicodeEncodeError`'s attributes, in the
/// order of the constructor's arguments.
pub(crate) const UNICODE_ATTRS: [&str; 5] = ["encoding", "object", "start", "end", "reason"];

const MAX_CANDIDATES: usize = 750;
const MAX_STRING: usize = 40;
const MOVE_COST: usize = 2;
const CASE_COST: usize = 1;

#[inline]
#[cfg_attr(mm_shipped, optimize(size))]
fn sub_cost(a: char, b: char) -> usize {
    if a == b {
        0
    } else if a.is_ascii() && b.is_ascii() {
        if a.eq_ignore_ascii_case(&b) {
            CASE_COST
        } else {
            MOVE_COST
        }
    } else if a.to_lowercase().eq(b.to_lowercase()) {
        CASE_COST
    } else {
        MOVE_COST
    }
}

/// CPython's `levenshtein_distance` (Python/suggestions.c), using fixed stack
/// buffers (`ra, rb <= MAX_STRING`) so suggestions allocate nothing on the heap.
#[cold]
#[inline(never)]
#[cfg_attr(mm_shipped, optimize(size))]
fn levenshtein(a: &str, b: &str, max_cost: usize) -> usize {
    if a == b {
        return 0;
    }
    let na = if a.is_ascii() {
        a.len()
    } else {
        a.chars().count()
    };
    let nb = if b.is_ascii() {
        b.len()
    } else {
        b.chars().count()
    };
    if na.abs_diff(nb) * MOVE_COST > max_cost {
        return max_cost.saturating_add(1);
    }
    let pre = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let post = a
        .chars()
        .rev()
        .zip(b.chars().rev())
        .take(na.min(nb) - pre)
        .take_while(|(x, y)| x == y)
        .count();
    let (ra, rb) = (na - pre - post, nb - pre - post);
    if ra == 0 || rb == 0 {
        return MOVE_COST * (ra + rb);
    }
    if ra > MAX_STRING || rb > MAX_STRING {
        return max_cost.saturating_add(1);
    }
    let (short_s, short_len, long_s, long_len) = if rb < ra {
        (b, rb, a, ra)
    } else {
        (a, ra, b, rb)
    };
    let mut short = ['\0'; MAX_STRING];
    for (dst, ch) in short[..short_len].iter_mut().zip(short_s.chars().skip(pre)) {
        *dst = ch;
    }
    let mut long = ['\0'; MAX_STRING];
    for (dst, ch) in long[..long_len].iter_mut().zip(long_s.chars().skip(pre)) {
        *dst = ch;
    }
    let mut row = [0usize; MAX_STRING];
    for (i, slot) in row[..short_len].iter_mut().enumerate() {
        *slot = (i + 1) * MOVE_COST;
    }
    let mut result = 0;
    for (bi, &bc) in long[..long_len].iter().enumerate() {
        let mut distance = bi * MOVE_COST;
        result = distance;
        let mut minimum = usize::MAX;
        for (i, &ac) in short[..short_len].iter().enumerate() {
            let substitute = distance + sub_cost(bc, ac);
            distance = row[i];
            let insert_delete = result.min(distance) + MOVE_COST;
            result = insert_delete.min(substitute);
            row[i] = result;
            minimum = minimum.min(result);
        }
        if minimum > max_cost {
            return max_cost.saturating_add(1);
        }
    }
    result
}

/// The closest candidate to `wrong`, as CPython suggests it.
#[cold]
#[inline(never)]
#[doc(hidden)]
#[cfg_attr(mm_shipped, optimize(size))]
pub fn suggest<'a>(candidates: &[&'a str], wrong: &str) -> Option<&'a str> {
    if candidates.len() > MAX_CANDIDATES {
        return None;
    }
    let wlen = crate::text::char_len(wrong);
    if wlen > MAX_STRING {
        return None;
    }
    let mut best = usize::MAX;
    let mut out: Option<&str> = None;
    for &c in candidates {
        if c == wrong {
            continue;
        }
        let clen = crate::text::char_len(c);
        let max = ((clen + wlen + 3) * MOVE_COST / 6).min(best.saturating_sub(1));
        if clen.abs_diff(wlen) * MOVE_COST > max {
            continue;
        }
        let d = levenshtein(wrong, c, max);
        if d > max {
            continue;
        }
        if out.is_none() || d < best {
            out = Some(c);
            best = d;
        }
    }
    out
}

impl Vm {
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn not_integer(&mut self, v: Value) -> Raised {
        let msg = format!(
            "'{}' object cannot be interpreted as an integer",
            self.type_name(v)
        );
        self.err(T::TypeError, &msg)
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn no_len(&mut self, v: Value) -> Raised {
        let msg = format!("object of type '{}' has no len()", self.type_name(v));
        self.err(T::TypeError, &msg)
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn not_iterable(&mut self, v: Value) -> Raised {
        let msg = format!("'{}' object is not iterable", self.type_name(v));
        self.err(T::TypeError, &msg)
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn not_iterator(&mut self, v: Value) -> Raised {
        let msg = format!("'{}' object is not an iterator", self.type_name(v));
        self.err(T::TypeError, &msg)
    }

    /// The `T` of an exception instance.
    #[doc(hidden)]
    pub fn exc_type(&self, e: Value) -> T {
        self.type_of(e)
    }

    /// Instantiates exception type `t` with `args`.
    #[doc(hidden)]
    pub fn new_exception(&mut self, t: T, args: &[Value]) -> Result<Value, Raised> {
        if matches!(t, T::NameError | T::UnboundLocalError) {
            self.render.name_error_built = true;
        }
        let tv = self.type_obj(t);
        let a = self.alloc_tuple_hot(args)?;
        self.alloc_exc(tv, a)
    }

    /// Sets `exc.__context__` to the exception being handled (CPython's
    /// `_PyErr_SetObject`), breaking any cycle that would create, as `exc`
    /// is raised at `(ci, pc)`; the heap's shared `MemoryError` is raised
    /// as [`Vm::raise_no_memory`] says.
    pub(crate) fn attach_context(&mut self, exc: Value, ci: u32, pc: u32, refused: u64) {
        if exc == self.exec.memory_error && self.raise_no_memory(ci, pc, refused) {
            return;
        }
        let h = self.exec.handled;
        if h == Value::NONE || h == exc || !exc.is_obj_kind(ty::EXC as u8) {
            return;
        }
        let mut o = h;
        for _ in 0..10_000 {
            let c = self.vslot_hot(o, exc_slot::CONTEXT);
            if c == Value::NONE || c == Value::UNDEFINED {
                break;
            }
            if c == exc {
                if let Some(r) = o.as_obj() {
                    self.set_slot_hot(r, exc_slot::CONTEXT, Value::NONE);
                }
                break;
            }
            o = c;
        }
        if let Some(r) = exc.as_obj() {
            self.set_slot_hot(r, exc_slot::CONTEXT, h);
        }
    }

    /// Clears the shared `MemoryError`, raised when the heap has no room
    /// for a new one, as each raise begins: an earlier raise's traceback,
    /// context, hint and attributes do not carry over, as CPython takes a
    /// fresh one from its free list. A cause the raise itself set (`raise
    /// e from x`) stays.
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn fresh_memory_error(&mut self) {
        if let Some(r) = self.exec.memory_error.as_obj() {
            let _ = self
                .heap
                .set_values(r, exc_slot::CONTEXT, &[Value::NONE; 5]);
        }
    }

    /// Raises the heap's shared `MemoryError` (`memory_error`: a block that
    /// did not fit, or a size the heap refused or that passes a cap) at
    /// `(ci, pc)`: a fresh `MemoryError()` in its place, as CPython's
    /// `PyErr_NoMemory` takes one from its free list, so an error saved by
    /// an `except` keeps its own traceback and attributes (two were one
    /// object, with the second raise's traceback [M, reviewer]). Like
    /// CPython's, it has no `__context__`, also inside an `except` block:
    /// true. With no room for one, the shared one is raised, cleared; caught
    /// and raised again by `raise e`, it stays itself and takes its context
    /// (false). A full arena may be mostly garbage that no successful
    /// allocation would ever schedule a collection for, so one is asked
    /// for, charged, when the refusal behind the raise is one a collection
    /// may make room for (`room`, [`Vm::room_may_help`]). Out of line:
    /// `attach_context` is inlined into `Vm::unwind`.
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn raise_no_memory(&mut self, ci: u32, pc: u32, refused: u64) -> bool {
        let room = refused != 0 && refused <= self.heap.memory_limit();
        self.guest_collection(crate::vm::GuestGc::Refused(room));
        let by_raise = ci != self.exec.tramp
            && self.code.codes.get(ci as usize).is_some_and(|c| {
                c.code
                    .bytecode
                    .get(pc as usize)
                    .copied()
                    .map(crate::interp::op_of)
                    == Some(mm_compile::bytecode::op::RAISE)
            });
        if by_raise {
            self.fresh_memory_error();
            return false;
        }
        let tv = self.code.types[T::MemoryError as usize];
        let args = self.render.empty_tuple;
        if let Ok(e) = self.alloc_exc(tv, args) {
            self.exec.exc = e;
        } else {
            self.exec.exc = self.exec.memory_error;
            self.fresh_memory_error();
        }
        // Its own failed request, if it had no room, dies with it.
        self.heap.take_refused();
        true
    }

    /// Restores `e` as the exception being raised after work on it that
    /// may have failed for room: a refusal that failure left dies, as it
    /// raised nothing (`Vm::unwind` drops only a raised one's).
    fn keep_raising(&mut self, e: Value) {
        if self.exec.exc != e {
            self.heap.take_refused();
        }
        self.exec.exc = e;
    }

    /// Appends a traceback entry `(ci, pc)`.
    pub(crate) fn add_tb(&mut self, exc: Value, ci: u32, pc: u32) {
        if self.code.codes.get(ci as usize).is_some_and(|c| c.prelude) {
            return;
        }
        let Some(r) = exc.as_obj() else { return };
        if !exc.is_obj_kind(ty::EXC as u8) {
            return;
        }
        let entry = (i64::from(ci) << 28) | i64::from(pc & 0x0FFF_FFFF);
        if let Some(v) = Value::int(entry) {
            let saved = self.exec.exc;
            let tb = self.slot_hot(r, exc_slot::TRACEBACK);
            let result = if tb.is_obj_kind(ty::LIST as u8) {
                self.list_push(tb, v)
            } else {
                // Start with room for 4 frames (like `new_list(&[])`) so
                // typical 2-4 frame unwinds avoid an immediate `list_grow`.
                self.alloc_items(4).and_then(|buf| {
                    let _ = self.heap.set_values(buf, 0, &[v]);
                    let res = self.heap.alloc_init(
                        ty::LIST,
                        0,
                        &[Value::from_ref(buf, ty::BUF as u8)],
                        &[1],
                    );
                    let l = Value::from_ref(self.hx_hot(res)?, ty::LIST as u8);
                    self.set_slot_hot(r, exc_slot::TRACEBACK, l);
                    Ok(())
                })
            };
            if result.is_err() {
                self.drop_tb_refusal();
            }
            self.exec.exc = saved;
        }
    }

    /// A traceback that did not grow for room raises nothing of its own:
    /// the refusal dies (`Vm::unwind` dropped the raised error's before).
    #[cold]
    #[inline(never)]
    fn drop_tb_refusal(&mut self) {
        self.heap.take_refused();
    }

    /// Sets a pre-rendered hint suffix string on the pending exception.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn set_hint_suffix(&mut self, hint: &str) {
        let e = self.exec.exc;
        if e != self.exec.memory_error
            && let Ok(s) = self.new_str(hint)
            && let Some(r) = e.as_obj()
            && e.is_obj_kind(ty::EXC as u8)
        {
            self.set_slot(r, HINT, s);
        }
        self.keep_raising(e);
    }

    /// Records the hint data on the exception being raised: the
    /// suggestion is computed by [`Vm::hint_of`] only if the report is
    /// rendered, as CPython's traceback does, so a caught error costs
    /// nothing.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn set_hint_pending(
        &mut self,
        kind: i64,
        name: Value,
        data: Value,
        locals: Value,
        note: Value,
    ) {
        let e = self.exec.exc;
        // Not on the shared `MemoryError` raised when the error itself had
        // no room: it is a root, and its hint would keep `data` (a frame's
        // globals) alive past `reset`, which then freed nothing.
        if let Some(r) = e.as_obj()
            && e != self.exec.memory_error
            && e.is_obj_kind(ty::EXC as u8)
            && let Some(k) = Value::int(kind)
            && let Ok(t) = self.alloc_tuple(&[k, name, data, locals, note])
        {
            self.set_slot(r, HINT, t);
        }
        self.keep_raising(e);
    }

    /// The hint data of `e` (see [`HINT`]), when it is of `kind`.
    fn hint_data(&self, e: Value, kind: i64) -> Option<Vec<Value>> {
        let h = self.vslot(e, HINT);
        if !h.is_obj_kind(ty::TUPLE as u8) {
            return None;
        }
        let p = self.tuple_items(h);
        (p.len() == 5 && p[0].as_int() == Some(kind)).then_some(p)
    }

    /// The kind of hint data a `NameError` (`PENDING_NAME`) or an
    /// `AttributeError` (`PENDING_ATTR`) instance carries, else `None`.
    fn hint_kind(&self, e: Value) -> Option<i64> {
        // The builtin base decides, by a constant match rather than a walk
        // up the bases (every `raise` asks): `UnboundLocalError` is the
        // only builtin subclass of either.
        match self.class_base_t(self.vslot(e, exc_slot::TYPE)) {
            T::NameError | T::UnboundLocalError => Some(PENDING_NAME),
            T::AttributeError => Some(PENDING_ATTR),
            _ => None,
        }
    }

    /// Is `e` an `ImportError` (or a subclass)?
    pub(crate) fn is_import_error(&self, e: Value) -> bool {
        matches!(
            self.class_base_t(self.vslot(e, exc_slot::TYPE)),
            T::ImportError | T::ModuleNotFoundError
        )
    }

    /// An `ImportError`'s `name`, `path`, `name_from` or `msg` when its
    /// instance dict has none: `msg` is the one argument, the rest `None`.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn import_attr(&self, e: Value, attr: &str) -> Value {
        let args = self.vslot(e, exc_slot::ARGS);
        if attr == "msg" && self.tuple_len(args) == 1 {
            self.vslot(args, 0)
        } else {
            Value::NONE
        }
    }

    /// Sets `name` (and `name_from`, unless `UNDEFINED`) on the
    /// `ImportError` being raised. Unlike a hint, these are the error's
    /// own attributes: when one has no room the `MemoryError` is raised
    /// instead, as CPython's error would not have been made.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn set_import_names(&mut self, name: &str, from: Value) {
        let e = self.exec.exc;
        if e == self.exec.memory_error {
            return;
        }
        let set = |vm: &mut Vm, k: &str, v: Value| -> Result<(), Raised> {
            let k = vm.intern(k)?;
            vm.inst_set(e, k, v).map(drop)
        };
        let _ = self
            .new_str(name)
            .and_then(|n| set(self, "name", n))
            .and_then(|()| {
                if from == Value::UNDEFINED {
                    return Ok(());
                }
                set(self, "name_from", from)
            });
    }

    /// A `SyntaxError`'s `msg`, `filename`, `lineno`, `offset`, `text`,
    /// `end_lineno`, `end_offset` or `print_file_and_line`, as CPython's
    /// constructor reads them from `(msg, (filename, lineno, offset, text[,
    /// end_lineno, end_offset]))`; an assigned value comes first.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn syntax_attr(&self, e: Value, attr: &str) -> Value {
        if let Some(k) = self.find_interned(attr)
            && let Some(v) = self.inst_get(e, k)
        {
            return v;
        }
        let args = self.vslot(e, exc_slot::ARGS);
        let n = self.tuple_len(args);
        if attr == "msg" {
            return if n == 0 {
                Value::NONE
            } else {
                self.vslot(args, 0)
            };
        }
        let info = self.vslot(args, 1);
        if n != 2 || !info.is_obj_kind(ty::TUPLE as u8) {
            return Value::NONE;
        }
        let len = self.tuple_len(info);
        if !(4..=6).contains(&len) {
            return Value::NONE;
        }
        let i = match attr {
            "filename" => 0,
            "lineno" => 1,
            "offset" => 2,
            "text" => 3,
            "end_lineno" => 4,
            "end_offset" => 5,
            _ => 6,
        };
        if i < len {
            self.vslot(info, i as u32)
        } else {
            Value::NONE
        }
    }

    /// `str()` of a `SyntaxError` carrying a filename or line number:
    /// `msg (file, line N)` with the file's base name, as CPython's.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn syntax_str(&mut self, e: Value) -> Result<Option<String>, Raised> {
        if !self.exc_type(e).is_subclass(T::SyntaxError) {
            return Ok(None);
        }
        let file = self.syntax_attr(e, "filename");
        let line = self.syntax_attr(e, "lineno");
        let file = Vm::is_str(file).then(|| {
            let f = self.str_ref(file);
            String::from(f.rsplit('/').next().unwrap_or(f))
        });
        let line = line.as_int();
        if file.is_none() && line.is_none() {
            return Ok(None);
        }
        let msg = self.syntax_attr(e, "msg");
        let mut s = String::from(&*self.stringify(msg)?);
        match (file, line) {
            (Some(f), Some(l)) => {
                let _ = write!(s, " ({f}, line {l})");
            }
            (Some(f), None) => {
                let _ = write!(s, " ({f})");
            }
            (None, l) => {
                let _ = write!(s, " (line {})", l.unwrap_or(0));
            }
        }
        Ok(Some(s))
    }

    /// Whether `e` is a `UnicodeDecodeError` (`Some(true)`) or a
    /// `UnicodeEncodeError` (`Some(false)`), or a subclass of one.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn unicode_decode(&self, e: Value) -> Option<bool> {
        match self.class_base_t(self.vslot(e, exc_slot::TYPE)) {
            T::UnicodeDecodeError => Some(true),
            T::UnicodeEncodeError => Some(false),
            _ => None,
        }
    }

    /// Whether `str(e)` is built natively from [`Vm::plain_scalar`]
    /// arguments only, so it runs no user code and allocates nothing but
    /// its text (`Vm::call_only_allocates`): a builtin exception other than
    /// a `SyntaxError` or a Unicode error, whose texts read attributes any
    /// value can be set to.
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn exc_str_plain(&self, e: Value) -> bool {
        // A builtin exception's type slot is its type object; a user
        // class's is not one.
        let Some(t) = e
            .is_obj_kind(ty::EXC as u8)
            .then(|| self.type_of_typeobj(self.vslot(e, exc_slot::TYPE)))
            .flatten()
        else {
            return false;
        };
        let args = self.vslot(e, exc_slot::ARGS);
        !matches!(
            t,
            T::SyntaxError
                | T::IndentationError
                | T::TabError
                | T::UnicodeDecodeError
                | T::UnicodeEncodeError
        ) && args.is_obj_kind(ty::TUPLE as u8)
            && (0..self.tuple_len(args)).all(|i| Self::plain_scalar(self.vslot(args, i as u32)))
    }

    /// Field `i` of [`UNICODE_ATTRS`] as a Unicode error keeps it in its
    /// [`HINT`] slot, a tuple of the five that its constructor writes:
    /// `UNDEFINED` where none was set or it was deleted (CPython's `NULL`),
    /// an int for `start` and `end` (0 until set).
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn unicode_raw(&self, e: Value, i: usize) -> Value {
        let t = self.vslot(e, HINT);
        if t.is_obj_kind(ty::TUPLE as u8) {
            self.vslot(t, i as u32)
        } else if i == 2 || i == 3 {
            Value::int(0).unwrap_or(Value::NONE)
        } else {
            Value::UNDEFINED
        }
    }

    /// Field `i` of [`UNICODE_ATTRS`] of a Unicode error, as read: `None`
    /// where none is set.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn unicode_field(&self, e: Value, i: usize) -> Value {
        match self.unicode_raw(e, i) {
            Value::UNDEFINED => Value::NONE,
            v => v,
        }
    }

    /// `v` as CPython's `Py_ssize_t` conversion takes it: the int of an int
    /// (a bool or an int subclass's included), `OverflowError` past it, and
    /// `None` for anything else.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn unicode_ssize(&mut self, v: Value) -> Result<Option<Value>, Raised> {
        let v = self.unbx(v);
        match self.int_of(v) {
            Some(i) => self.new_int(i).map(Some),
            None if Vm::is_heap_int(v) => Err(self.err(
                T::OverflowError,
                "Python int too large to convert to C ssize_t",
            )),
            None => Ok(None),
        }
    }

    /// Sets (`Some`) or deletes field `i` of Unicode error `e`, as CPython's
    /// members do: `start` and `end` take an int only and cannot be
    /// deleted; the other three take any value.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn unicode_set_field(&mut self, e: Value, i: usize, v: Option<Value>) -> Result<(), Raised> {
        let v = match (i, v) {
            (2 | 3, None) => {
                return Err(self.err(T::TypeError, "can't delete numeric/char attribute"));
            }
            (2 | 3, Some(v)) => match self.unicode_ssize(v)? {
                Some(n) => n,
                None => return Err(self.err(T::TypeError, "an integer is required")),
            },
            (_, None) => Value::UNDEFINED,
            (_, Some(v)) => v,
        };
        let mut t = self.vslot(e, HINT);
        if !t.is_obj_kind(ty::TUPLE as u8) {
            let zero = Value::int(0).unwrap_or(Value::NONE);
            let unset = Value::UNDEFINED;
            t = self.alloc_tuple(&[unset, unset, zero, zero, unset])?;
            if let Some(r) = e.as_obj() {
                self.set_slot(r, HINT, t);
            }
        }
        if let Some(r) = t.as_obj() {
            self.set_slot(r, i as u32, v);
        }
        Ok(())
    }

    /// `e.name = v` (`Some`) or `del e.name` of field `i` of
    /// [`UNICODE_ATTRS`] of a Unicode error; `false` for other exceptions,
    /// and where a user class defines the name, which hides the member as
    /// in CPython (the instance's dict takes it).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn unicode_attr_set(
        &mut self,
        e: Value,
        i: usize,
        v: Option<Value>,
    ) -> Result<bool, Raised> {
        let c = self.class_of(e);
        if self.unicode_decode(e).is_none()
            || (Vm::is_class(c)
                && self
                    .find_interned(UNICODE_ATTRS[i])
                    .is_some_and(|k| self.class_lookup(c, k).is_some()))
        {
            return Ok(false);
        }
        self.unicode_set_field(e, i, v)?;
        Ok(true)
    }

    /// `encoding` or `reason` (field `i`) of a Unicode error for its
    /// `str()`: `UNDEFINED` when unset (shown as `<NULL>`), the `str` it is
    /// or extends without a `__str__` of its own, else `None`: its `str()`
    /// may run Python code or be another exception's, which may lead back
    /// here, so the prelude's `_str` takes it.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn unicode_text(&self, e: Value, i: usize) -> Option<Value> {
        match self.unicode_raw(e, i) {
            Value::UNDEFINED => Some(Value::UNDEFINED),
            v => {
                let v = self.str_backing(v).unwrap_or(v);
                Vm::is_str(v).then_some(v)
            }
        }
    }

    /// `reason` and `encoding` when `str()` takes them as they are: both
    /// `str`s (or unset, `<NULL>`) of at most 1 MiB together. Else `str()`
    /// and an uncaught error's report ([`Vm::exc_needs_py`]) go through
    /// the prelude, which joins them a step at a time. Out of line: inlined
    /// in both callers it was 80 B more native code [M].
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn unicode_texts(&self, e: Value) -> Option<(Value, Value)> {
        let (r, c) = (self.unicode_text(e, 4)?, self.unicode_text(e, 0)?);
        let len = |v: Value| {
            if Vm::is_str(v) {
                self.str_bytes(v).len()
            } else {
                0
            }
        };
        (len(r) + len(c) <= 1 << 20).then_some((r, c))
    }

    /// `str()` of a `UnicodeDecodeError` or `UnicodeEncodeError`, from its
    /// fields as CPython's: empty without an `object` (an instance its
    /// constructor never saw); one byte or character named when
    /// `start..end` is one inside `object`, else the range. `whole`: with
    /// `encoding` and `reason` as they are, when both are `str`s (or unset,
    /// `<NULL>`) of at most a piece together, else `need_py`; without, the
    /// middle alone, which the prelude's `_str` joins a step at a time with
    /// their `str()`, taken first as CPython takes them, before `object` is
    /// checked. `None` for other exceptions.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn unicode_str(&mut self, e: Value, whole: bool) -> Result<Option<NativeText>, Raised> {
        let Some(decode) = self.unicode_decode(e) else {
            return Ok(None);
        };
        let mut s = NativeText::default();
        let object = self.unicode_raw(e, 1);
        if object == Value::UNDEFINED {
            return Ok(Some(s));
        }
        let mut texts = None;
        if whole {
            texts = match self.unicode_texts(e) {
                Some(t) => Some(t),
                None => return Err(self.need_py()),
            };
        }
        let object = self.unbx(object);
        let len = if decode && Vm::is_bytes(object) {
            self.bytes_data(object).len()
        } else if !decode && Vm::is_str(object) {
            self.str_len(object)
        } else {
            let msg = if decode {
                "UnicodeError 'object' attribute must be a bytes"
            } else {
                "UnicodeError 'object' attribute must be a string"
            };
            return Err(self.err(T::TypeError, msg));
        };
        let field = |vm: &Vm, i: usize| vm.int_of(vm.unicode_raw(e, i)).unwrap_or(0);
        let (start, end) = (field(self, 2), field(self, 3));
        if let Some((_, encoding)) = texts {
            s.push(self, "'")?;
            self.unicode_push(&mut s, encoding)?;
        }
        let one = usize::try_from(start)
            .ok()
            .filter(|&i| i < len && start.checked_add(1) == Some(end));
        let what = match one {
            Some(i) if decode => {
                let byte = self.bytes_data(object).get(i).copied().unwrap_or(0);
                format!("' codec can't decode byte 0x{byte:02x} in position {start}: ")
            }
            Some(i) => {
                // Read from the bytes: `str_ref_o` would validate all of
                // `object` for one char.
                let at = self.str_offset(object, i);
                let ch = crate::strmeth::char_at(self.str_bytes(object), at).map_or('\0', |c| c.0);
                format!(
                    "' codec can't encode character '{}' in position {start}: ",
                    crate::bytes::escaped_char(ch)
                )
            }
            None => format!(
                "' codec can't {} in position {start}-{}: ",
                if decode {
                    "decode bytes"
                } else {
                    "encode characters"
                },
                end.wrapping_sub(1)
            ),
        };
        s.push(self, &what)?;
        if let Some((reason, _)) = texts {
            self.unicode_push(&mut s, reason)?;
        }
        Ok(Some(s))
    }

    /// `encoding` or `reason` as [`Vm::unicode_text`] gave it, into `s`.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn unicode_push(&mut self, s: &mut NativeText, v: Value) -> Result<(), Raised> {
        if v == Value::UNDEFINED {
            s.push(self, "<NULL>")
        } else {
            s.push_value(self, v)
        }
    }

    /// CPython's `UnicodeDecodeError.__init__` (`decode`) or
    /// `UnicodeEncodeError.__init__` on arguments `a`, a tuple (`e`'s
    /// `args`, or what the prelude's `_unicode_init` made of them): five,
    /// checked in its order (a decode's `object` last), kept as `e`'s
    /// fields. `Some(i)` when argument `i` needs Python code first, and
    /// nothing is kept: a `start` or `end` with its own `__index__`, or a
    /// decode's bytes-like `object` that is not a `bytes` (its copy is the
    /// field, made by `bytes()` a step at a time). Out of line: the call
    /// paths that reach it stay as they were for every other type.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn unicode_init(
        &mut self,
        e: Value,
        decode: bool,
        a: Value,
    ) -> Result<Option<usize>, Raised> {
        let n = self.tuple_len(a);
        if n != 5 {
            let msg = format!("function takes exactly 5 arguments ({n} given)");
            return Err(self.err(T::TypeError, &msg));
        }
        let order = if decode {
            [0, 2, 3, 4, 1]
        } else {
            [0, 1, 2, 3, 4]
        };
        let mut fields = [Value::NONE; 5];
        for i in order {
            let v = self.vslot(a, i as u32);
            let b = self.unbx(v);
            fields[i] = match i {
                2 | 3 => match self.unicode_ssize(v)? {
                    Some(n) => n,
                    None if self.uflags(v) & crate::class::f::INDEX != 0 => return Ok(Some(i)),
                    None => return Err(self.not_integer(v)),
                },
                1 if decode && Vm::is_bytes(b) => v,
                1 if decode && Vm::is_bytearray(b) => return Ok(Some(1)),
                1 if decode => return self.need_bytes(v).map(|_| None),
                _ if Vm::is_str(b) => v,
                _ => {
                    let tn = if v == Value::NONE {
                        "None"
                    } else {
                        self.type_name(v)
                    };
                    let msg = format!("argument {} must be str, not {tn}", i + 1);
                    return Err(self.err(T::TypeError, &msg));
                }
            };
        }
        let t = self.alloc_tuple(&fields)?;
        if let Some(r) = e.as_obj() {
            self.set_slot(r, HINT, t);
        }
        Ok(None)
    }

    /// Unicode error `e` made from its `args`, its fields kept
    /// ([`Vm::unicode_init`]); one that needs Python code first goes on in
    /// the prelude's `_unicode_init`, which gives `e` back.
    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn unicode_new(&mut self, e: Value, decode: bool) -> Result<Value, Raised> {
        let a = self.vslot(e, exc_slot::ARGS);
        if self.unicode_init(e, decode, a)?.is_none() {
            return Ok(e);
        }
        let d = Value::from_bool(decode);
        self.prelude_request("_unicode_init", vec![e, d, a, e], crate::cont::Cont::None)
    }

    /// `NameError.name`, `AttributeError.name` and `AttributeError.obj`;
    /// `None` for other attributes and exceptions.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn exc_name_attr(&mut self, e: Value, attr: &str) -> Option<Value> {
        let kind = self.hint_kind(e)?;
        let i = match (attr, kind) {
            ("name", _) => 1,
            ("obj", PENDING_ATTR) => 2,
            _ => return None,
        };
        Some(self.hint_data(e, kind).map_or(Value::NONE, |p| p[i]))
    }

    /// Sets `NameError.name`, `AttributeError.name` or `AttributeError.obj`;
    /// `false` for other attributes and exceptions.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn set_exc_name_attr(
        &mut self,
        e: Value,
        attr: &str,
        v: Value,
    ) -> Result<bool, Raised> {
        let Some(kind) = self.hint_kind(e) else {
            return Ok(false);
        };
        let i = match (attr, kind) {
            ("name", _) => 1,
            ("obj", PENDING_ATTR) => 2,
            _ => return Ok(false),
        };
        let mut p = self.hint_data(e, kind).unwrap_or_else(|| {
            vec![
                Value::int(kind).unwrap_or(Value::NONE),
                Value::NONE,
                Value::NONE,
                Value::NONE,
                Value::NONE,
            ]
        });
        p[i] = v;
        if kind == PENDING_NAME {
            self.render.name_error_built = true;
        }
        let t = self.alloc_tuple(&p)?;
        if let Some(r) = e.as_obj() {
            self.set_slot(r, HINT, t);
        }
        Ok(true)
    }

    /// A builtin exception constructor's keyword arguments, as CPython
    /// takes them: `name` for a `NameError`, `name` and `obj` for an
    /// `AttributeError`; none for the others (`tname`, the class called,
    /// says so; an unexpected keyword names the builtin base, as CPython's
    /// argument parser does).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn exc_init_kwargs(
        &mut self,
        e: Value,
        tname: &str,
        kws: &[(Value, Value)],
    ) -> Result<(), Raised> {
        if self.is_import_error(e) {
            // `name`, `path` and `name_from` live in the instance dict.
            for &(k, v) in kws {
                if !IMPORT_ATTRS.contains(&self.str_ref(k)) {
                    let msg = format!(
                        "ImportError() got an unexpected keyword argument '{}'",
                        self.str_ref(k)
                    );
                    return Err(self.err(T::TypeError, &msg));
                }
                self.inst_set(e, k, v)?;
            }
            return Ok(());
        }
        if self.hint_kind(e).is_none() {
            let msg = format!("{tname}() takes no keyword arguments");
            return Err(self.err(T::TypeError, &msg));
        }
        for &(k, v) in kws {
            let n = String::from(self.str_ref(k));
            if !self.set_exc_name_attr(e, &n, v)? {
                let base = if self.hint_kind(e) == Some(PENDING_NAME) {
                    "NameError"
                } else {
                    "AttributeError"
                };
                let msg = format!("{base}() got an unexpected keyword argument '{n}'");
                return Err(self.err(T::TypeError, &msg));
            }
        }
        Ok(())
    }

    /// Whether `raise e` should keep the frame's names: a `NameError`
    /// raised for the first time.
    pub(crate) fn wants_raise_names(&self, e: Value) -> bool {
        self.hint_kind(e) == Some(PENDING_NAME)
            && self
                .hint_data(e, PENDING_NAME)
                .is_none_or(|p| p[2] == Value::NONE)
    }

    /// At `raise` of a `NameError` instance: keeps the raising frame's
    /// globals and bound local names, which CPython's traceback reads from
    /// the last frame for the suggestion (the first raise only).
    pub(crate) fn note_raised_name_error(
        &mut self,
        e: Value,
        globals: Value,
        locals: &[String],
    ) -> Result<(), Raised> {
        let mut p = self.hint_data(e, PENDING_NAME).unwrap_or_else(|| {
            vec![
                Value::int(PENDING_NAME).unwrap_or(Value::NONE),
                Value::NONE,
                Value::NONE,
                Value::NONE,
                Value::NONE,
            ]
        });
        p[2] = globals;
        if !locals.is_empty() {
            p[3] = self.new_str(&locals.join("\n"))?;
        }
        let t = self.alloc_tuple(&p)?;
        if let Some(r) = e.as_obj() {
            self.set_slot(r, HINT, t);
        }
        Ok(())
    }

    /// Records the hint data of a missing module attribute: an
    /// `AttributeError` (`import`: false) or `from m import name`'s
    /// `ImportError`; `note` replaces the suggestion.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn set_module_hint_pending(&mut self, m: Value, name: Value, import: bool, note: Value) {
        let kind = if import { PENDING_MODULE } else { PENDING_ATTR };
        self.set_hint_pending(kind, name, m, Value::NONE, note);
    }

    /// Records the "Did you mean" hint of an `AttributeError` on `obj.name`
    /// (pending until rendered).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn set_attr_hint(&mut self, obj: Value, name: Value) {
        self.set_hint_pending(PENDING_ATTR, name, obj, Value::NONE, Value::NONE);
    }

    /// Records the hint of a `NameError` for `name` (pending until
    /// rendered); `locals` are the bound local names of the frame.
    pub(crate) fn set_name_hint(&mut self, name: Value, locals: &[String]) {
        let n = self.str_ref_hot(name);
        // Outside the subset (docs/spec.md §4): say so where a model reads
        // it, with or without a traceback.
        let note = if matches!(n, "eval" | "exec" | "compile") {
            let hint = format!(". micro-monty does not support {n}()");
            match self.new_str(&hint) {
                Ok(v) => v,
                Err(_) => return,
            }
        } else {
            Value::NONE
        };
        // The frame is gone by the time the report renders: keep its bound
        // names, one per line.
        let locals = if locals.is_empty() || note != Value::NONE {
            Value::NONE
        } else {
            match self.new_str(&locals.join("\n")) {
                Ok(v) => v,
                Err(_) => return,
            }
        };
        self.set_hint_pending(PENDING_NAME, name, self.code.globals, locals, note);
    }

    /// `(type name, str(exc))`.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn exception_parts(&mut self, exc: Value) -> (String, String) {
        let c = self.vslot(exc, exc_slot::TYPE);
        let name = self.class_report_name(c);
        let saved = self.exec.exc;
        self.render.host_text = true;
        let msg = if let Ok(m) = self.exc_str(exc) {
            m.text
        } else {
            self.exec.slow = false;
            String::from("<exception str() failed>")
        };
        self.render.host_text = false;
        self.exec.exc = saved;
        (name, msg)
    }

    /// `exc`'s traceback entries `(code, pc)`, innermost first.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn tb_entries(&self, exc: Value) -> Vec<(u32, u32)> {
        let tb = self.vslot(exc, exc_slot::TRACEBACK);
        if !tb.is_obj_kind(ty::LIST as u8) {
            return Vec::new();
        }
        self.list_items(tb)
            .into_iter()
            .filter_map(Value::as_int)
            .map(|i| {
                (
                    u32::try_from(i >> 28).unwrap_or(0),
                    u32::try_from(i & 0x0FFF_FFFF).unwrap_or(0),
                )
            })
            .collect()
    }

    /// A traceback object for entry `k` of `exc`'s traceback list.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn new_traceback(&mut self, exc: Value, k: usize) -> Result<Value, Raised> {
        let r = {
            let res = self.heap.alloc_init(ty::TRACEBACK, 0, &[exc], &[k as u64]);
            self.hx(res)
        }?;
        Ok(Value::from_ref(r, ty::TRACEBACK as u8))
    }

    /// `exc.__traceback__`: the outermost entry, or `None` before it is
    /// raised.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn traceback_of(&mut self, exc: Value) -> Result<Value, Raised> {
        match self.tb_entries(exc).len() {
            0 => Ok(Value::NONE),
            n => self.new_traceback(exc, n - 1),
        }
    }

    /// The exception and entry index of traceback object `tb`.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn traceback_parts(&self, tb: Value) -> Option<(Value, usize)> {
        let r = tb
            .as_obj()
            .filter(|_| tb.is_obj_kind(ty::TRACEBACK as u8))?;
        Some((
            self.slot(r, 0),
            usize::try_from(self.raw(r, 1)).unwrap_or(usize::MAX),
        ))
    }

    /// `exc.__traceback__ = v`: `None` empties the traceback; a traceback
    /// object makes it the entries from that one inward.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn set_traceback(&mut self, exc: Value, v: Value) -> Result<(), Raised> {
        let Some(r) = exc.as_obj() else { return Ok(()) };
        if v == Value::NONE {
            self.set_slot(r, exc_slot::TRACEBACK, Value::NONE);
            return Ok(());
        }
        let Some((owner, k)) = self.traceback_parts(v) else {
            return Err(self.err(T::TypeError, "__traceback__ must be a traceback or None"));
        };
        let tb = self.vslot(owner, exc_slot::TRACEBACK);
        let mut items = self.list_items(tb);
        items.truncate(k.saturating_add(1));
        self.burn(items.len() as u64);
        if owner == exc && tb.is_obj_kind(ty::LIST as u8) {
            self.list_set_items(tb, &items)
        } else {
            let l = self.new_list(&items)?;
            self.set_slot(r, exc_slot::TRACEBACK, l);
            Ok(())
        }
    }

    /// A traceback object's attributes.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn traceback_attr(
        &mut self,
        tb: Value,
        name: &str,
    ) -> Result<Option<Value>, Raised> {
        let Some((exc, k)) = self.traceback_parts(tb) else {
            return Ok(None);
        };
        let entry = self.tb_entries(exc).get(k).copied();
        Ok(match name {
            "tb_next" if k > 0 && entry.is_some() => Some(self.new_traceback(exc, k - 1)?),
            "tb_next" => Some(Value::NONE),
            "tb_lineno" => {
                let line = entry.map_or(0, |(ci, pc)| {
                    self.code
                        .codes
                        .get(ci as usize)
                        .and_then(|c| c.code.position(pc))
                        .map_or(0, |p| p.pos.line)
                });
                Some(self.new_int(i64::from(line))?)
            }
            _ => None,
        })
    }

    /// The full CPython 3.14 report of an uncaught exception, chained
    /// causes and contexts included.
    pub fn render_exception(&mut self, exc: Value, keep_end: bool) -> String {
        (self.modules.natives.hooks.render_exception)(self, exc, keep_end)
    }
}
