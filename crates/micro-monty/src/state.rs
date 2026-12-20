//! Build-independent idle logical snapshots (`MMSTATE\0\x01`, Phase C1).
//!
//! Exports and imports the value graph reachable from an idle session's
//! `__main__` globals without binding to a build id, heap layout, or bytecode
//! version. Preserves object identity, sharing, and cyclic mutable containers
//! via `u32` node IDs.
//!
//! Compiled at `opt-level = "z"` as part of `micro-monty`.

use std::fmt;

use mm_core::{Reader, Value};
use mm_engine::{
    Raised, Vm,
    bigint::Big,
    types::{T, ty},
};

use crate::{Engine, Phase, PyException, Session, Since, cold_vm};

/// Magic prefix of every logical state snapshot.
const STATE_MAGIC: [u8; 9] = *b"MMSTATE\0\x01";

/// Logical state binary format version.
pub const STATE_FORMAT: u16 = 1;

/// Maximum nesting depth of immutable composite containers on decode.
const MAX_STATE_DEPTH: usize = 1000;

/// Fuel cap for internal helper cells (`ensure_stdlib_loaded` and
/// `run_slow_insert`) when the session has no tighter fuel limit.
const INTERNAL_PY_FUEL: u64 = 100_000_000;

/// Builtin module dunders skipped automatically without reporting in `skipped`.
const SKIPPED_DUNDERS: [&str; 7] = [
    "__builtins__",
    "__name__",
    "__file__",
    "__doc__",
    "__package__",
    "__loader__",
    "__spec__",
];

/// Compact 1-byte internal error codes used across scan/validate/import helpers
/// so 40-byte `StateError` values are constructed at one single boundary.
const E_PY: u8 = 0;
const E_TOO_LARGE: u8 = 1;
const E_MALFORMED: u8 = 2;
const E_RANGE: u8 = 3;
const E_CYCLIC: u8 = 4;
const E_UNHASH: u8 = 5;
const E_CYC_UNHASH: u8 = 6;
const E_FUEL: u8 = 7;

/// How [`Session::export_state`] handles a global whose value graph contains
/// an unsupported object (a function, class, module, generator, user object, …).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum StatePolicy {
    /// Skip globals that cannot be exported and record `(name, reason)` in
    /// [`StateExport::skipped`].
    #[default]
    Skip,
    /// Fail with [`StateError::Unsupported`] on the first non-exportable global.
    Strict,
}

/// The result of [`Session::export_state`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StateExport {
    /// Binary `MMSTATE\0\x01` payload with trailing `xxh64` checksum.
    pub bytes: Vec<u8>,
    /// Globals omitted under [`StatePolicy::Skip`], as `(global_name, reason)`.
    pub skipped: Vec<(String, String)>,
}

impl StateExport {
    /// A state export, for hosts that decode one (a wasm host).
    #[must_use]
    pub fn new(bytes: Vec<u8>, skipped: Vec<(String, String)>) -> Self {
        Self { bytes, skipped }
    }
}

/// Why [`Session::export_state`] or [`Session::import_state`] failed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StateError {
    /// The session is stopped mid-cell (`phase() != Phase::Idle`).
    Busy,
    /// A value (under [`StatePolicy::Strict`]) or required stdlib module is not
    /// supported.
    Unsupported {
        /// The global or module name.
        name: String,
        /// Why it could not be exported or imported.
        reason: String,
    },
    /// Export output exceeded `max_bytes` or decoded state exceeded limits.
    TooLarge,
    /// Input is not a valid logical state snapshot (bad magic, truncated,
    /// checksum mismatch, out-of-range fields, cyclic immutable container, or
    /// unhashable key/element).
    Corrupt {
        /// Which part failed validation.
        what: String,
    },
    /// Input uses a logical state format version this build does not support.
    Incompatible {
        /// The format version read from the header.
        format: u16,
    },
    /// A Python exception (such as `MemoryError` or poisoned `SystemError`)
    /// occurred during export or import.
    Py(PyException),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StateError::Busy => f.write_str("session is busy (not idle)"),
            StateError::Unsupported { name, reason } => {
                write!(f, "unsupported logical state '{name}': {reason}")
            }
            StateError::TooLarge => f.write_str("logical state exceeds size limit"),
            StateError::Corrupt { what } => write!(f, "corrupt logical state ({what})"),
            StateError::Incompatible { format } => {
                write!(f, "incompatible logical state format version {format}")
            }
            StateError::Py(e) => write!(f, "{}: {}", e.type_name, e.message),
        }
    }
}

impl std::error::Error for StateError {}

/// Node tags in `MMSTATE\0\x01`.
mod tag {
    pub const NONE: u8 = 0;
    pub const FALSE: u8 = 1;
    pub const TRUE: u8 = 2;
    pub const INT: u8 = 3;
    pub const BIGINT: u8 = 4;
    pub const FLOAT: u8 = 5;
    pub const STR: u8 = 6;
    pub const BYTES: u8 = 7;
    pub const BYTEARRAY: u8 = 8;
    pub const RANGE: u8 = 9;
    pub const SLICE: u8 = 10;
    pub const LIST: u8 = 11;
    pub const TUPLE: u8 = 12;
    pub const DICT: u8 = 13;
    pub const SET: u8 = 14;
    pub const FROZENSET: u8 = 15;
    pub const TIMEDELTA: u8 = 16;
    pub const DATE: u8 = 17;
    pub const TIMEZONE: u8 = 18;
    pub const TIME: u8 = 19;
    pub const DATETIME: u8 = 20;
    pub const DECIMAL: u8 = 21;
}

/// Indices into [`StdClasses::dt`].
const DT_TD: usize = 0;
const DT_DATE: usize = 1;
const DT_TIME: usize = 2;
const DT_DT: usize = 3;
const DT_TZ: usize = 4;

/// Shared `(attr_name, lo, hi)` metadata for `datetime` types:
/// - `0..3`: `date` (`_year`, `_month`, `_day`)
/// - `3..8`: `time` (`_hour`, `_minute`, `_second`, `_microsecond`, `_fold`)
/// - `0..8`: `datetime`
/// - `8..11`: `timedelta` (`_days`, `_seconds`, `_microseconds`)
const DT_ATTRS: [(&str, i64, i64); 11] = [
    ("_year", 1, 9999),
    ("_month", 1, 12),
    ("_day", 1, 31),
    ("_hour", 0, 23),
    ("_minute", 0, 59),
    ("_second", 0, 59),
    ("_microsecond", 0, 999_999),
    ("_fold", 0, 1),
    ("_days", -999_999_999, 999_999_999),
    ("_seconds", 0, 86_399),
    ("_microseconds", 0, 999_999),
];

/// Authentic stdlib class objects resolved from `Vm::std_module_globals`.
#[derive(Default)]
struct StdClasses {
    dt: [Option<Value>; 5],
    timezone_utc: Option<Value>,
    decimal: Option<Value>,
}

impl StdClasses {
    #[inline(never)]
    fn from_vm(vm: &Vm) -> Self {
        let mut out = StdClasses::default();
        let get_cls = |g, name| {
            vm.find_interned_val(name)
                .and_then(|k| vm.dict_get_str(g, k))
                .filter(|&v| vm.is_plain_class(v))
        };
        if let Some(dt) = vm.std_module_globals("datetime") {
            const NAMES: [&str; 5] = ["timedelta", "date", "time", "datetime", "timezone"];
            for (slot, name) in out.dt.iter_mut().zip(NAMES) {
                *slot = get_cls(dt, name);
            }
            if let Some(tz_cls) = out.dt[DT_TZ] {
                out.timezone_utc = vm
                    .class_attr_str(tz_cls, "utc")
                    .filter(|&u| vm.user_class(u) == Some(tz_cls));
            }
        }
        if let Some(dec) = vm.std_module_globals("decimal") {
            out.decimal = get_cls(dec, "Decimal");
        }
        out
    }
}

fn days_in_month(y: u16, m: u8) -> u8 {
    if m == 2 {
        28 + u8::from((y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400))
    } else if (1..=12).contains(&m) {
        30 + ((m + (m >> 3)) & 1)
    } else {
        0
    }
}

fn valid_timedelta(days: i32, seconds: i32, microseconds: i32) -> bool {
    days.unsigned_abs() <= 999_999_999
        && (0..86_400).contains(&seconds)
        && (0..1_000_000).contains(&microseconds)
}

fn valid_tz_offset(days: i32, seconds: i32, microseconds: i32) -> bool {
    valid_timedelta(days, seconds, microseconds)
        && (days == 0 || (days == -1 && (seconds > 0 || microseconds > 0)))
}

fn valid_decimal_digits(kind: u8, digits: &[u8]) -> bool {
    digits.iter().all(u8::is_ascii_digit)
        && match kind {
            0 | 1 => !digits.is_empty() && (digits.len() == 1 || digits[0] != b'0'),
            2 => digits == b"0",
            3 | 4 => digits.is_empty() || digits[0] != b'0',
            _ => false,
        }
}

fn valid_date(y: u16, m: u8, d: u8) -> bool {
    (1..=9999).contains(&y) && (1..=12).contains(&m) && (1..=days_in_month(y, m)).contains(&d)
}

fn valid_time(h: u8, mi: u8, s: u8, us: u32, fold: u8) -> bool {
    h < 24 && mi < 60 && s < 60 && us < 1_000_000 && fold <= 1
}

#[inline(never)]
fn big_to_sign_mag(b: &Big) -> (bool, Vec<u8>) {
    let neg = b.cmp(&Big::zero()).is_lt();
    let abs = b.abs();
    let nbytes = usize::try_from(abs.bit_length().div_ceil(8)).unwrap_or(0);
    (neg, abs.to_bytes_le(nbytes, false).unwrap_or_default())
}

#[inline(never)]
fn sign_mag_to_big(neg: bool, mag: &[u8]) -> Big {
    let b = Big::from_bytes_le(mag, false);
    if neg && !b.is_zero() { b.neg() } else { b }
}

#[inline(never)]
fn join_parts(parts: &[&str]) -> String {
    let mut s = String::new();
    for p in parts {
        s.push_str(p);
    }
    s
}

fn utf8(b: &[u8]) -> &str {
    core::str::from_utf8(b).unwrap_or("")
}

#[cold]
#[inline(never)]
fn corrupt(what: &str) -> StateError {
    StateError::Corrupt {
        what: what.to_owned(),
    }
}

fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(b[off..off + 2].try_into().unwrap_or([0; 2]))
}

#[inline(never)]
fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap_or([0; 4]))
}

fn i32_at(b: &[u8], off: usize) -> i32 {
    u32_at(b, off).cast_signed()
}

#[inline(never)]
fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap_or([0; 8]))
}

fn i64_at(b: &[u8], off: usize) -> i64 {
    u64_at(b, off).cast_signed()
}

fn read_u16(r: &mut Reader<'_>) -> Option<u16> {
    Some(u16::from_le_bytes(r.take(2)?.try_into().ok()?))
}

fn read_i32(r: &mut Reader<'_>) -> Option<i32> {
    r.u32().map(u32::cast_signed)
}

fn read_i64(r: &mut Reader<'_>) -> Option<i64> {
    r.u64().map(u64::cast_signed)
}

/// Minimal tombstone-free open-addressed index table for exporter identity
/// deduplication. Keys live in `Exporter::queue`; `slots` stores only 4-byte
/// queue indices (`u32::MAX` = empty), and growth drops the old table before
/// allocating the new one so rehashes never double peak memory.
struct IdMap {
    slots: Vec<u32>,
}

impl IdMap {
    fn new() -> Self {
        IdMap { slots: Vec::new() }
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "hash index masked to power-of-two table length"
    )]
    fn hash_slot(k: u64, mask: usize) -> usize {
        let h = k.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ((h ^ (h >> 32)) as usize) & mask
    }

    #[inline(never)]
    fn rebuild(&mut self, queue: &[Value], cap: usize) {
        self.slots = Vec::new();
        if cap == 0 {
            return;
        }
        self.slots.resize(cap, u32::MAX);
        let mask = cap - 1;
        for (idx, &v) in queue.iter().enumerate() {
            let mut i = Self::hash_slot(v.to_bits(), mask);
            while self.slots[i] != u32::MAX {
                i = (i + 1) & mask;
            }
            self.slots[i] = u32::try_from(idx).unwrap_or(u32::MAX);
        }
    }

    #[inline(never)]
    fn get_or_insert(&mut self, queue: &[Value], k: u64, next_id: u32) -> (u32, bool) {
        if queue.len().saturating_mul(10) >= self.slots.len().saturating_mul(6) {
            let cap = (self.slots.len() * 2).max(16);
            self.rebuild(queue, cap);
        }
        let mask = self.slots.len() - 1;
        let mut i = Self::hash_slot(k, mask);
        loop {
            let sv = self.slots[i];
            if sv == u32::MAX {
                self.slots[i] = next_id;
                return (next_id, true);
            }
            if queue[sv as usize].to_bits() == k {
                return (sv, false);
            }
            i = (i + 1) & mask;
        }
    }
}

/// Zero-IR BFS streaming exporter: writes the 15-byte header + nodes directly
/// into `buf`, then appends roots and trailing `xxh64` in place.
struct Exporter<'a> {
    vm: &'a Vm,
    std: StdClasses,
    buf: Vec<u8>,
    queue: Vec<Value>,
    id_map: IdMap,
    max_bytes: usize,
    est_bytes: usize,
    /// Minimum wire bytes committed to nodes already queued in `queue[head..]`
    /// so huge graphs hit `EXP_TOO_LARGE` before growing `queue` or `id_map`.
    pending_bytes: usize,
    fail: Option<String>,
}

const EXP_TOO_LARGE: u8 = 0;
const EXP_UNSUP: u8 = 1;

impl<'a> Exporter<'a> {
    fn new(vm: &'a Vm, max_bytes: usize) -> Self {
        let mut buf = Vec::new();
        buf.extend_from_slice(&STATE_MAGIC);
        buf.extend_from_slice(&STATE_FORMAT.to_le_bytes());
        buf.extend_from_slice(&[0; 4]);
        Exporter {
            vm,
            std: StdClasses::from_vm(vm),
            buf,
            queue: Vec::new(),
            id_map: IdMap::new(),
            max_bytes,
            // Header (15) + root_count (4) + checksum (8)
            est_bytes: STATE_MAGIC.len() + 2 + 4 + 4 + 8,
            pending_bytes: 0,
            fail: None,
        }
    }

    #[cold]
    #[inline(never)]
    fn fail_str(&mut self, msg: &str) -> u8 {
        self.fail = Some(msg.to_owned());
        EXP_UNSUP
    }

    fn check_budget(&self) -> Result<(), u8> {
        match self.est_bytes.checked_add(self.pending_bytes) {
            Some(total) if total <= self.max_bytes => Ok(()),
            _ => Err(EXP_TOO_LARGE),
        }
    }

    fn charge(&mut self, bytes: usize) -> Result<(), u8> {
        self.est_bytes = self.est_bytes.checked_add(bytes).ok_or(EXP_TOO_LARGE)?;
        self.check_budget()
    }

    /// Lower bound on wire bytes `encode_node(v)` will emit (`0` for
    /// unsupported values so `StatePolicy::Skip` skips rather than failing
    /// with `TooLarge` right at a cap).
    #[allow(
        clippy::cast_possible_truncation,
        reason = "ty::* built-in kind tags fit in u8"
    )]
    fn min_node_bytes(&self, v: Value) -> usize {
        if v == Value::NONE || v == Value::FALSE || v == Value::TRUE {
            1
        } else if self.vm.int_of(v).is_some() || v.as_float().is_some() {
            9
        } else if v.is_obj_kind(ty::INT as u8) {
            1
        } else if Vm::is_str(v) {
            5usize.saturating_add(self.vm.str_ref(v).len())
        } else if Vm::is_bytes(v) {
            5usize.saturating_add(self.vm.bytes_data(v).len())
        } else if let Some(b) = self.vm.bytearray_bytes_of(v) {
            5usize.saturating_add(b.len())
        } else if self.vm.range_parts_of(v).is_some() {
            25
        } else if self.vm.slice_parts_of(v).is_some() {
            13
        } else if v.is_obj_kind(ty::LIST as u8) || v.is_obj_kind(ty::TUPLE as u8) {
            5usize.saturating_add(self.vm.seq_words(v).len().saturating_mul(4))
        } else if v.is_obj_kind(ty::DICT as u8) || self.vm.set_words_of(v).is_some() {
            5
        } else if let Some(cls) = self.vm.user_class(v)
            && (self.std.dt.contains(&Some(cls)) || Some(cls) == self.std.decimal)
        {
            1
        } else {
            0
        }
    }

    #[inline(never)]
    fn emit(&mut self, b: &[u8]) -> Result<(), u8> {
        self.charge(b.len())?;
        self.buf.extend_from_slice(b);
        Ok(())
    }

    fn emit_u8(&mut self, x: u8) -> Result<(), u8> {
        self.emit(&[x])
    }

    fn emit_u32(&mut self, x: u32) -> Result<(), u8> {
        self.emit(&x.to_le_bytes())
    }

    #[inline(never)]
    fn emit_i64s(&mut self, t: Option<u8>, xs: &[i64]) -> Result<(), u8> {
        if let Some(tag) = t {
            self.emit_u8(tag)?;
        }
        for x in xs {
            self.emit(&x.to_le_bytes())?;
        }
        Ok(())
    }

    #[inline(never)]
    fn emit_len_bytes(&mut self, t: Option<u8>, b: &[u8]) -> Result<(), u8> {
        if let Some(tag) = t {
            self.emit_u8(tag)?;
        }
        self.emit_u32(u32::try_from(b.len()).unwrap_or(u32::MAX))?;
        self.emit(b)
    }

    #[inline(never)]
    fn enqueue(&mut self, v: Value) -> Result<u32, u8> {
        let next = u32::try_from(self.queue.len())
            .ok()
            .filter(|&n| n < u32::MAX)
            .ok_or(EXP_TOO_LARGE)?;
        let (id, added) = self.id_map.get_or_insert(&self.queue, v.to_bits(), next);
        if added {
            let min = self.min_node_bytes(v);
            self.pending_bytes = self.pending_bytes.checked_add(min).ok_or(EXP_TOO_LARGE)?;
            self.queue.push(v);
            self.check_budget()?;
        }
        Ok(id)
    }

    #[inline(never)]
    fn emit_id(&mut self, v: Value) -> Result<(), u8> {
        let id = self.enqueue(v)?;
        self.emit_u32(id)
    }

    #[inline(never)]
    fn emit_big_body(&mut self, b: &Big) -> Result<(), u8> {
        let (neg, mag) = big_to_sign_mag(b);
        self.emit_u8(u8::from(neg))?;
        self.emit_len_bytes(None, &mag)
    }

    fn rebuild_ids(&mut self) {
        let cap = if self.queue.is_empty() {
            0
        } else {
            ((self.queue.len().saturating_mul(10) / 6) + 1)
                .next_power_of_two()
                .max(16)
        };
        self.id_map.rebuild(&self.queue, cap);
    }

    fn export_value(&mut self, root: Value) -> Result<u32, u8> {
        let mut head = self.queue.len();
        let root_id = self.enqueue(root)?;
        while head < self.queue.len() {
            let v = self.queue[head];
            head += 1;
            self.pending_bytes -= self.min_node_bytes(v);
            self.encode_node(v)?;
        }
        Ok(root_id)
    }

    #[inline(never)]
    fn read_attrs(
        &mut self,
        o: Value,
        range: core::ops::Range<usize>,
        out: &mut [i64],
    ) -> Result<(), u8> {
        for (dst, &(attr, lo, hi)) in out.iter_mut().zip(&DT_ATTRS[range]) {
            let Some(n) = self
                .vm
                .inst_get_str(o, attr)
                .and_then(|v| self.vm.int_of(v))
                .filter(|n| (lo..=hi).contains(n))
            else {
                return Err(self.fail_str("invalid stdlib value"));
            };
            *dst = n;
        }
        Ok(())
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "bounds checked by DT_ATTRS"
    )]
    fn emit_date_or_time(&mut self, obj: Value, has_date: bool, has_time: bool) -> Result<(), u8> {
        let mut fields = [0i64; 8];
        if has_date {
            self.read_attrs(obj, 0..3, &mut fields[0..3])?;
            let (y, m, d) = (fields[0] as u16, fields[1] as u8, fields[2] as u8);
            if !valid_date(y, m, d) {
                return Err(self.fail_str("invalid stdlib value"));
            }
            let yb = y.to_le_bytes();
            self.emit(&[yb[0], yb[1], m, d])?;
        }
        if has_time {
            self.read_attrs(obj, 3..8, &mut fields[3..8])?;
            let tz = match self.vm.inst_get_str(obj, "_tzinfo") {
                None | Some(Value::NONE) => None,
                Some(tz)
                    if let Some(tz_cls) = self.std.dt[DT_TZ]
                        && self.vm.user_class(tz) == Some(tz_cls) =>
                {
                    Some(tz)
                }
                Some(tz) => {
                    self.fail = Some(join_parts(&[
                        "unsupported tzinfo '",
                        self.vm.type_name(tz),
                        "'",
                    ]));
                    return Err(EXP_UNSUP);
                }
            };
            let u = (fields[6] as u32).to_le_bytes();
            self.emit(&[
                fields[3] as u8,
                fields[4] as u8,
                fields[5] as u8,
                u[0],
                u[1],
                u[2],
                u[3],
                fields[7] as u8,
                u8::from(tz.is_some()),
            ])?;
            if let Some(tzv) = tz {
                self.emit_id(tzv)?;
            }
        }
        Ok(())
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "bounds checked by DT_ATTRS"
    )]
    fn emit_td(&mut self, o: Value, check_tz: bool) -> Result<(), u8> {
        let mut f = [0i64; 3];
        self.read_attrs(o, 8..11, &mut f)?;
        let (d, s, us) = (f[0] as i32, f[1] as i32, f[2] as i32);
        if check_tz && !valid_tz_offset(d, s, us) {
            return Err(self.fail_str("invalid stdlib value"));
        }
        for x in [d, s, us] {
            self.emit(&x.to_le_bytes())?;
        }
        Ok(())
    }

    /// Pre-charges the container's tag, length, and ID table up front so a
    /// container whose IDs + queued items exceed `max_bytes` fails before
    /// growing `queue`, `id_map`, or `buf`.
    fn begin_container(&mut self, t: u8, len: usize, id_bytes: usize) -> Result<(), u8> {
        let total = len
            .checked_mul(id_bytes)
            .and_then(|n| n.checked_add(5))
            .ok_or(EXP_TOO_LARGE)?;
        self.charge(total)?;
        self.buf.push(t);
        self.buf
            .extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_le_bytes());
        Ok(())
    }

    fn push_precharged_id(&mut self, v: Value) -> Result<(), u8> {
        let id = self.enqueue(v)?;
        self.buf.extend_from_slice(&id.to_le_bytes());
        Ok(())
    }

    #[inline(never)]
    #[allow(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "single flat encoder over all exportable Python types"
    )]
    fn encode_node(&mut self, v: Value) -> Result<(), u8> {
        if v == Value::NONE || v == Value::FALSE || v == Value::TRUE {
            return self.emit_u8(if v == Value::NONE {
                tag::NONE
            } else if v == Value::TRUE {
                tag::TRUE
            } else {
                tag::FALSE
            });
        }
        if let Some(i) = self.vm.int_of(v) {
            return self.emit_i64s(Some(tag::INT), &[i]);
        }
        if v.is_obj_kind(ty::INT as u8)
            && let Some(b) = self.vm.big_of(v)
        {
            self.emit_u8(tag::BIGINT)?;
            return self.emit_big_body(&b);
        }
        if let Some(f) = v.as_float() {
            return self.emit_i64s(Some(tag::FLOAT), &[f.to_bits().cast_signed()]);
        }
        if let Some((t, b)) = if Vm::is_str(v) {
            Some((tag::STR, self.vm.str_ref(v).as_bytes()))
        } else if Vm::is_bytes(v) {
            Some((tag::BYTES, self.vm.bytes_data(v)))
        } else {
            self.vm.bytearray_bytes_of(v).map(|b| (tag::BYTEARRAY, b))
        } {
            return self.emit_len_bytes(Some(t), b);
        }
        if let Some((a, b, c)) = self.vm.range_parts_of(v) {
            return self.emit_i64s(Some(tag::RANGE), &[a, b, c]);
        }
        if let Some([a, b, c]) = self.vm.slice_parts_of(v) {
            self.emit_u8(tag::SLICE)?;
            for x in [a, b, c] {
                self.emit_id(x)?;
            }
            return Ok(());
        }
        if v.is_obj_kind(ty::LIST as u8) || v.is_obj_kind(ty::TUPLE as u8) {
            let t = if v.is_obj_kind(ty::TUPLE as u8) {
                tag::TUPLE
            } else {
                tag::LIST
            };
            let words = self.vm.seq_words(v);
            self.begin_container(t, words.len(), 4)?;
            for &w in words {
                let item = Value::from_bits(w).unwrap_or(Value::UNDEFINED);
                self.push_precharged_id(item)?;
            }
            return Ok(());
        }
        if v.is_obj_kind(ty::DICT as u8) {
            let empty = Value::UNDEFINED.to_bits();
            let pairs = self.vm.dict_entry_words(v).as_chunks::<2>().0;
            let len = pairs.iter().filter(|[k, _]| *k != empty).count();
            self.begin_container(tag::DICT, len, 8)?;
            for &[kw, vw] in pairs {
                if kw != empty {
                    let k = Value::from_bits(kw).unwrap_or(Value::UNDEFINED);
                    let val = Value::from_bits(vw).unwrap_or(Value::UNDEFINED);
                    self.push_precharged_id(k)?;
                    self.push_precharged_id(val)?;
                }
            }
            return Ok(());
        }
        if let Some((frozen, words)) = self.vm.set_words_of(v) {
            let empty = Value::UNDEFINED.to_bits();
            let len = words.iter().filter(|&&w| w != empty).count();
            self.begin_container(if frozen { tag::FROZENSET } else { tag::SET }, len, 4)?;
            for &w in words {
                if w != empty {
                    let item = Value::from_bits(w).unwrap_or(Value::UNDEFINED);
                    self.push_precharged_id(item)?;
                }
            }
            return Ok(());
        }
        if let Some(cls) = self.vm.user_class(v) {
            if let Some(dt_idx) = self.std.dt.iter().position(|&c| c == Some(cls)) {
                return match dt_idx {
                    DT_TD => {
                        self.emit_u8(tag::TIMEDELTA)?;
                        self.emit_td(v, false)
                    }
                    DT_DATE | DT_TIME | DT_DT => {
                        self.emit_u8([tag::DATE, tag::TIME, tag::DATETIME][dt_idx - 1])?;
                        self.emit_date_or_time(v, dt_idx != DT_TIME, dt_idx != DT_DATE)
                    }
                    _ => {
                        let Some(off) = self.vm.inst_get_str(v, "_offset").filter(|&x| {
                            let Some(td_cls) = self.std.dt[DT_TD] else {
                                return false;
                            };
                            self.vm.user_class(x) == Some(td_cls)
                        }) else {
                            return Err(self.fail_str("invalid stdlib value"));
                        };
                        let name = match self.vm.inst_get_str(v, "_name") {
                            None | Some(Value::NONE) => None,
                            Some(nv) if Vm::is_str(nv) => Some(self.vm.str_ref(nv)),
                            _ => return Err(self.fail_str("invalid stdlib value")),
                        };
                        self.emit_u8(tag::TIMEZONE)?;
                        self.emit_td(off, true)?;
                        self.emit_u8(u8::from(name.is_some()))?;
                        if let Some(n) = name {
                            self.emit_len_bytes(None, n.as_bytes())?;
                        }
                        Ok(())
                    }
                };
            }
            if Some(cls) == self.std.decimal {
                let Some(sign) = self
                    .vm
                    .inst_get_str(v, "_sign")
                    .and_then(|x| self.vm.int_of(x))
                    .filter(|&s| s == 0 || s == 1)
                else {
                    return Err(self.fail_str("invalid stdlib value"));
                };
                let Some(digits) = self
                    .vm
                    .inst_get_str(v, "_int")
                    .filter(|&x| Vm::is_str(x))
                    .map(|x| self.vm.str_ref(x))
                else {
                    return Err(self.fail_str("invalid stdlib value"));
                };
                let Some(exp_v) = self.vm.inst_get_str(v, "_exp") else {
                    return Err(self.fail_str("invalid stdlib value"));
                };
                let (kind, i64_exp, big_exp) =
                    if self.vm.inst_get_str(v, "_is_special") == Some(Value::TRUE) {
                        let k = match Some(exp_v)
                            .filter(|&x| Vm::is_str(x))
                            .map(|x| self.vm.str_ref(x))
                        {
                            Some("F") => 2u8,
                            Some("n") => 3,
                            Some("N") => 4,
                            _ => return Err(self.fail_str("invalid stdlib value")),
                        };
                        (k, 0, None)
                    } else if let Some(i) = self.vm.int_of(exp_v) {
                        (0, i, None)
                    } else if exp_v.is_obj_kind(ty::INT as u8)
                        && let Some(b) = self.vm.big_of(exp_v)
                    {
                        (1, 0, Some(b))
                    } else {
                        return Err(self.fail_str("invalid stdlib value"));
                    };
                if !valid_decimal_digits(kind, digits.as_bytes()) {
                    return Err(self.fail_str("invalid stdlib value"));
                }
                self.emit(&[tag::DECIMAL, sign as u8, kind])?;
                self.emit_len_bytes(None, digits.as_bytes())?;
                if kind == 0 {
                    return self.emit_i64s(None, &[i64_exp]);
                }
                if let Some(b) = big_exp {
                    return self.emit_big_body(&b);
                }
                return Ok(());
            }
        }
        self.fail = Some(join_parts(&[
            "unsupported type '",
            self.vm.type_name(v),
            "'",
        ]));
        Err(EXP_UNSUP)
    }

    fn finish(mut self, roots: &[(&str, u32)]) -> Result<Vec<u8>, StateError> {
        let n_nodes = u32::try_from(self.queue.len()).unwrap_or(u32::MAX);
        self.buf[11..15].copy_from_slice(&n_nodes.to_le_bytes());
        let n_roots = u32::try_from(roots.len()).unwrap_or(u32::MAX);
        self.buf.extend_from_slice(&n_roots.to_le_bytes());
        for &(name, id) in roots {
            let nl = u32::try_from(name.len()).unwrap_or(u32::MAX);
            self.buf.extend_from_slice(&nl.to_le_bytes());
            self.buf.extend_from_slice(name.as_bytes());
            self.buf.extend_from_slice(&id.to_le_bytes());
        }
        if self.buf.len().saturating_add(8) > self.max_bytes {
            return Err(StateError::TooLarge);
        }
        let sum = mm_core::xxh64(&self.buf, 0);
        self.buf.extend_from_slice(&sum.to_le_bytes());
        Ok(self.buf)
    }
}

fn charge_u8(budget: &mut u64, bytes: u64) -> Result<(), u8> {
    *budget = budget.checked_sub(bytes).ok_or(E_TOO_LARGE)?;
    Ok(())
}

#[inline(never)]
fn scan_bytes<'a>(
    r: &mut Reader<'a>,
    budget: &mut u64,
    max_obj: u64,
    utf8: bool,
) -> Result<&'a [u8], u8> {
    let b = r.bytes().ok_or(E_MALFORMED)?;
    if b.len() as u64 > max_obj {
        return Err(E_TOO_LARGE);
    }
    charge_u8(budget, b.len() as u64)?;
    if utf8 && core::str::from_utf8(b).is_err() {
        return Err(E_MALFORMED);
    }
    Ok(b)
}

fn scan_date_time(r: &mut Reader<'_>, has_date: bool, has_time: bool) -> Result<(), u8> {
    if has_date {
        let y = read_u16(r).ok_or(E_MALFORMED)?;
        let m = r.u8().ok_or(E_MALFORMED)?;
        let d = r.u8().ok_or(E_MALFORMED)?;
        if !valid_date(y, m, d) {
            return Err(E_MALFORMED);
        }
    }
    if has_time {
        let h = r.u8().ok_or(E_MALFORMED)?;
        let mi = r.u8().ok_or(E_MALFORMED)?;
        let s = r.u8().ok_or(E_MALFORMED)?;
        let us = r.u32().ok_or(E_MALFORMED)?;
        let fold = r.u8().ok_or(E_MALFORMED)?;
        if !valid_time(h, mi, s, us, fold) {
            return Err(E_MALFORMED);
        }
        if r.bool().ok_or(E_MALFORMED)? {
            r.u32().ok_or(E_MALFORMED)?;
        }
    }
    Ok(())
}

/// Validates one node payload in place using 1-byte error codes.
#[inline(never)]
fn scan_one(r: &mut Reader<'_>, t: u8, budget: &mut u64, max_obj: u64) -> Result<(), u8> {
    match t {
        tag::NONE | tag::FALSE | tag::TRUE => Ok(()),
        tag::INT | tag::FLOAT => r.take(8).map(|_| ()).ok_or(E_MALFORMED),
        tag::SLICE => r.take(12).map(|_| ()).ok_or(E_MALFORMED),
        tag::BIGINT => {
            r.bool().ok_or(E_MALFORMED)?;
            scan_bytes(r, budget, max_obj, false).map(|_| ())
        }
        tag::STR => scan_bytes(r, budget, max_obj, true).map(|_| ()),
        tag::BYTES | tag::BYTEARRAY => scan_bytes(r, budget, max_obj, false).map(|_| ()),
        tag::RANGE => {
            read_i64(r).ok_or(E_MALFORMED)?;
            read_i64(r).ok_or(E_MALFORMED)?;
            (read_i64(r).ok_or(E_MALFORMED)? != 0)
                .then_some(())
                .ok_or(E_RANGE)
        }
        tag::LIST | tag::TUPLE | tag::SET | tag::FROZENSET | tag::DICT => {
            let stride = if t == tag::DICT { 8 } else { 4 };
            let count = r.count(stride).ok_or(E_MALFORMED)?;
            // Tuples and slow hash inserts stage one Value per item.
            let item_bytes = if t == tag::LIST {
                stride
            } else {
                size_of::<Value>()
            };
            charge_u8(budget, count as u64 * item_bytes as u64)?;
            r.take(count * stride).map(|_| ()).ok_or(E_MALFORMED)
        }
        tag::TIMEDELTA | tag::TIMEZONE => {
            let d = read_i32(r).ok_or(E_MALFORMED)?;
            let s = read_i32(r).ok_or(E_MALFORMED)?;
            let us = read_i32(r).ok_or(E_MALFORMED)?;
            let ok = if t == tag::TIMEZONE {
                valid_tz_offset(d, s, us)
            } else {
                valid_timedelta(d, s, us)
            };
            if !ok {
                return Err(E_MALFORMED);
            }
            if t == tag::TIMEZONE && r.bool().ok_or(E_MALFORMED)? {
                scan_bytes(r, budget, max_obj, true)?;
            }
            Ok(())
        }
        tag::DATE => scan_date_time(r, true, false),
        tag::TIME => scan_date_time(r, false, true),
        tag::DATETIME => scan_date_time(r, true, true),
        tag::DECIMAL => {
            let sign = r.u8().ok_or(E_MALFORMED)?;
            let kind = r.u8().ok_or(E_MALFORMED)?;
            let digits = scan_bytes(r, budget, max_obj, true)?;
            if sign > 1 || !valid_decimal_digits(kind, digits) {
                return Err(E_MALFORMED);
            }
            match kind {
                0 => r.take(8).map(|_| ()).ok_or(E_MALFORMED),
                1 => {
                    r.bool().ok_or(E_MALFORMED)?;
                    scan_bytes(r, budget, max_obj, false).map(|_| ())
                }
                _ => Ok(()),
            }
        }
        _ => Err(E_MALFORMED),
    }
}

fn decode_vec<T>(len: usize) -> Result<Vec<T>, u8> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| E_TOO_LARGE)?;
    Ok(v)
}

type ScannedState<'a> = (Vec<(u8, &'a [u8])>, Vec<(&'a str, u32)>);

/// Zero-copy structural validation pass: checks magic, version, checksum,
/// budget, UTF-8, numeric ranges, and slices every node payload in place.
#[inline(never)]
fn scan_state(bytes: &[u8], memory_limit: u64) -> Result<ScannedState<'_>, StateError> {
    let Some((body, trailer)) = bytes.split_last_chunk::<8>() else {
        return Err(corrupt("truncated"));
    };
    let mut r = Reader::new(body);
    if r.take(STATE_MAGIC.len()) != Some(STATE_MAGIC.as_slice()) {
        return Err(corrupt("not a micro-monty state snapshot"));
    }
    let format = read_u16(&mut r).ok_or_else(|| corrupt("truncated"))?;
    if format != STATE_FORMAT {
        return Err(StateError::Incompatible { format });
    }
    if mm_core::xxh64(body, 0) != u64::from_le_bytes(*trailer) {
        return Err(corrupt("checksum"));
    }
    let max_obj = mm_core::MAX_OBJECT_BYTES.min(memory_limit);
    let mut budget = memory_limit;
    let inner = (|| -> Result<ScannedState<'_>, u8> {
        let n_nodes = r.count(1).ok_or(E_MALFORMED)?;
        // Validation drops its colors and DFS stack before reconstruction
        // allocates Values. Charge the larger of these two live sets.
        let stack = n_nodes.min(MAX_STATE_DEPTH) * size_of::<(usize, usize)>();
        let validation = n_nodes as u64 + stack as u64;
        let values = n_nodes as u64 * size_of::<Value>() as u64;
        charge_u8(
            &mut budget,
            n_nodes as u64 * size_of::<(u8, &[u8])>() as u64 + validation.max(values),
        )?;
        let mut spans = decode_vec(n_nodes)?;
        for _ in 0..n_nodes {
            let t = r.u8().ok_or(E_MALFORMED)?;
            let before = *r.rest_mut();
            scan_one(&mut r, t, &mut budget, max_obj)?;
            if matches!(t, tag::TUPLE | tag::FROZENSET | tag::SLICE) {
                charge_u8(&mut budget, size_of::<u32>() as u64)?; // topological order
            }
            spans.push((t, &before[..before.len() - r.remaining()]));
        }
        let n_roots = r.count(8).ok_or(E_MALFORMED)?;
        // Root names and the undo log coexist during the commit.
        let per_root = size_of::<(&str, u32)>() + size_of::<(Value, Option<Value>)>();
        charge_u8(&mut budget, n_roots as u64 * per_root as u64)?;
        let mut roots = decode_vec(n_roots)?;
        for _ in 0..n_roots {
            let name = core::str::from_utf8(scan_bytes(&mut r, &mut budget, max_obj, true)?)
                .map_err(|_| E_MALFORMED)?;
            roots.push((name, r.u32().ok_or(E_MALFORMED)?));
        }
        (r.remaining() == 0)
            .then_some((spans, roots))
            .ok_or(E_MALFORMED)
    })();
    inner.map_err(code_to_err)
}

#[cold]
#[inline(never)]
fn code_to_err(code: u8) -> StateError {
    match code {
        E_TOO_LARGE => StateError::TooLarge,
        E_RANGE => corrupt("range step is zero"),
        E_CYCLIC => corrupt("cyclic immutable container"),
        E_UNHASH => corrupt("unhashable key or set element"),
        E_CYC_UNHASH => corrupt("cyclic unhashable key or set element"),
        E_FUEL => corrupt("fuel limit exceeded"),
        _ => corrupt("malformed"),
    }
}

fn span_child(t: u8, p: &[u8], idx: usize) -> Option<u32> {
    match t {
        tag::SLICE => (idx < 3).then(|| u32_at(p, idx * 4)),
        tag::LIST | tag::TUPLE | tag::SET | tag::FROZENSET => {
            (idx < u32_at(p, 0) as usize).then(|| u32_at(p, 4 + idx * 4))
        }
        tag::DICT => (idx < u32_at(p, 0) as usize * 2).then(|| u32_at(p, 4 + idx * 4)),
        tag::TIME => (idx == 0 && p[8] == 1).then(|| u32_at(p, 9)),
        tag::DATETIME => (idx == 0 && p[12] == 1).then(|| u32_at(p, 13)),
        _ => None,
    }
}

#[inline(never)]
fn dfs_graph(
    spans: &[(u8, &[u8])],
    start: usize,
    color: &mut [u8],
    stack: &mut Vec<(usize, usize)>,
    hash_mode: bool,
    order: &mut Vec<u32>,
) -> Result<(), u8> {
    if color[start] != 0 {
        return Ok(());
    }
    stack.clear();
    color[start] = 1;
    stack.push((start, 0));
    while let Some((u, idx)) = stack.last_mut() {
        let (t, p) = spans[*u];
        if hash_mode && matches!(t, tag::LIST | tag::DICT | tag::SET | tag::BYTEARRAY) {
            return Err(E_UNHASH);
        }
        let recurse_this = matches!(t, tag::TUPLE | tag::FROZENSET | tag::SLICE);
        let child = if recurse_this {
            span_child(t, p, *idx)
        } else {
            None
        };
        if let Some(cid) = child {
            *idx += 1;
            let c = cid as usize;
            if hash_mode || matches!(spans[c].0, tag::TUPLE | tag::FROZENSET | tag::SLICE) {
                if color[c] == 1 {
                    return Err(if hash_mode { E_CYC_UNHASH } else { E_CYCLIC });
                }
                if color[c] == 0 {
                    if stack.len() >= MAX_STATE_DEPTH {
                        return Err(E_MALFORMED);
                    }
                    color[c] = 1;
                    stack.push((c, 0));
                }
            }
        } else {
            color[*u] = 2;
            if !hash_mode {
                order.push(u32::try_from(*u).unwrap_or(u32::MAX));
            }
            stack.pop();
        }
    }
    Ok(())
}

/// Validates node ID bounds, `tzinfo` target tags, immutable composite DAG
/// acyclicity (returning topological construction order), and dict-key /
/// set-element hashability directly over zero-copy `spans`.
#[inline(never)]
fn validate_graph(
    spans: &[(u8, &[u8])],
    roots: &[(&str, u32)],
) -> Result<(Vec<u32>, bool, bool), u8> {
    let n = spans.len();
    let mut imm_count = 0;
    let mut needs_dt = false;
    let mut needs_dec = false;
    for &(t, p) in spans {
        match t {
            tag::TIMEDELTA | tag::DATE | tag::TIMEZONE => needs_dt = true,
            tag::TIME | tag::DATETIME => {
                needs_dt = true;
                if let Some(tid) = span_child(t, p, 0)
                    && spans.get(tid as usize).map(|s| s.0) != Some(tag::TIMEZONE)
                {
                    return Err(E_MALFORMED);
                }
            }
            tag::DECIMAL => needs_dec = true,
            _ => {
                imm_count += usize::from(matches!(t, tag::TUPLE | tag::FROZENSET | tag::SLICE));
                let mut i = 0;
                while let Some(cid) = span_child(t, p, i) {
                    if cid as usize >= n {
                        return Err(E_MALFORMED);
                    }
                    i += 1;
                }
            }
        }
    }
    for &(_, id) in roots {
        if id as usize >= n {
            return Err(E_MALFORMED);
        }
    }

    let mut color = decode_vec(n)?;
    color.resize(n, 0);
    let mut order = decode_vec(imm_count)?;
    // Each active node is distinct and dfs_graph checks depth before pushing.
    let mut stack = decode_vec(n.min(MAX_STATE_DEPTH))?;
    for start in 0..n {
        if matches!(spans[start].0, tag::TUPLE | tag::FROZENSET | tag::SLICE) {
            dfs_graph(spans, start, &mut color, &mut stack, false, &mut order)?;
        }
    }
    color.fill(0);
    for &(t, p) in spans {
        let stride = match t {
            tag::DICT => 8usize,
            tag::SET | tag::FROZENSET => 4usize,
            _ => continue,
        };
        for i in 0..u32_at(p, 0) as usize {
            dfs_graph(
                spans,
                u32_at(p, 4 + i * stride) as usize,
                &mut color,
                &mut stack,
                true,
                &mut order,
            )?;
        }
    }
    Ok((order, needs_dt, needs_dec))
}

impl Session {
    /// Exports the value graph reachable from `__main__` globals as a
    /// build-independent binary snapshot (`MMSTATE\0\x01`).
    ///
    /// Requires the session to be idle (`self.phase() == Phase::Idle`).
    /// Automatically omits built-in module dunders (`__builtins__`, `__name__`,
    /// `__file__`, `__doc__`, `__package__`, `__loader__`, `__spec__`) and
    /// top-level host functions/modules.
    ///
    /// # Errors
    ///
    /// Returns [`StateError::Busy`] if a cell is currently stopped,
    /// [`StateError::Unsupported`] under [`StatePolicy::Strict`] if a global
    /// contains a non-exportable value, [`StateError::TooLarge`] if the output
    /// exceeds `max_bytes`, or [`StateError::Py`] if the session is poisoned.
    #[inline(never)]
    pub fn export_state(
        &mut self,
        policy: StatePolicy,
        max_bytes: u64,
    ) -> Result<StateExport, StateError> {
        self.guarded(|s| s.export_state_unguarded(policy, max_bytes))
            .map_err(StateError::Py)?
    }

    fn export_state_unguarded(
        &mut self,
        policy: StatePolicy,
        max_bytes: u64,
    ) -> Result<StateExport, StateError> {
        self.check_idle_state()?;
        crate::test_hooks::point("export_state");
        let cap = usize::try_from(max_bytes).unwrap_or(usize::MAX);
        let mut exp = Exporter::new(&self.vm, cap);
        if exp.est_bytes > cap {
            return Err(StateError::TooLarge);
        }
        let empty = Value::UNDEFINED.to_bits();
        let mut roots: Vec<(&str, u32)> = Vec::new();
        let mut skipped: Vec<(String, String)> = Vec::new();
        for &[kw, vw] in self
            .vm
            .dict_entry_words(self.vm.globals_val())
            .as_chunks::<2>()
            .0
        {
            if kw == empty {
                continue;
            }
            let k = Value::from_bits(kw).unwrap_or(Value::UNDEFINED);
            let v = Value::from_bits(vw).unwrap_or(Value::NONE);
            let (name, err_reason) = if Vm::is_str(k) {
                let name = self.vm.str_ref(k);
                if SKIPPED_DUNDERS.contains(&name)
                    || Vm::is_host_fn_value(v)
                    || self.vm.is_host_module_value(v)
                {
                    continue;
                }
                let (saved_buf, saved_q, saved_est) =
                    (exp.buf.len(), exp.queue.len(), exp.est_bytes);
                if exp.charge(8 + name.len()).is_err() {
                    return Err(StateError::TooLarge);
                }
                match exp.export_value(v) {
                    Ok(id) => {
                        roots.push((name, id));
                        continue;
                    }
                    Err(EXP_TOO_LARGE) => return Err(StateError::TooLarge),
                    Err(_) => {
                        exp.buf.truncate(saved_buf);
                        exp.est_bytes = saved_est;
                        exp.pending_bytes = 0;
                        if exp.queue.len() > saved_q {
                            exp.queue.truncate(saved_q);
                            exp.rebuild_ids();
                        }
                        (name, Some(exp.fail.take().unwrap_or_default()))
                    }
                }
            } else {
                (
                    "<non-str>",
                    Some(join_parts(&[
                        "non-string global key '",
                        self.vm.type_name(k),
                        "'",
                    ])),
                )
            };
            if let Some(reason) = err_reason {
                if policy == StatePolicy::Strict {
                    return Err(StateError::Unsupported {
                        name: name.to_owned(),
                        reason,
                    });
                }
                skipped.push((name.to_owned(), reason));
            }
        }
        let bytes = exp.finish(&roots)?;
        Ok(StateExport { bytes, skipped })
    }

    /// Imports a build-independent logical state snapshot (`MMSTATE\0\x01`)
    /// into this idle session's `__main__` globals.
    ///
    /// In a clean session, a failed commit rolls back its root bindings.
    /// Imports can still load modules and allocate heap objects. In a modified
    /// session, side effects of user-defined `__hash__` or `__eq__` during
    /// container reconstruction are not rolled back.
    ///
    /// # Errors
    ///
    /// Returns [`StateError::Busy`] if a cell is currently stopped,
    /// [`StateError::Incompatible`] for an unknown format version,
    /// [`StateError::Corrupt`] for malformed/forged/cyclic-immutable inputs,
    /// [`StateError::Unsupported`] if a required stdlib module (`datetime` or
    /// `decimal`) is not enabled in this build, [`StateError::TooLarge`] if the
    /// payload exceeds decode limits, or [`StateError::Py`] on `MemoryError` or
    /// a poisoned session.
    #[inline(never)]
    pub fn import_state(&mut self, bytes: &[u8]) -> Result<(), StateError> {
        self.guarded(|s| s.import_state_unguarded(bytes))
            .map_err(StateError::Py)?
    }

    fn import_state_unguarded(&mut self, bytes: &[u8]) -> Result<(), StateError> {
        self.check_idle_state()?;
        let (spans, roots) = scan_state(bytes, self.vm.heap.memory_limit())?;
        let (imm_order, needs_dt, needs_dec) =
            validate_graph(&spans, &roots).map_err(code_to_err)?;
        // Even a failed import can leave loaded modules or heap allocations.
        self.since = Since::More;
        crate::test_hooks::point("import_state");
        if needs_dt {
            self.ensure_stdlib_loaded("datetime")?;
        }
        if needs_dec {
            self.ensure_stdlib_loaded("decimal")?;
        }
        let std = StdClasses::from_vm(&self.vm);
        for (needed, name, missing) in [
            (needs_dt, "datetime", std.dt.iter().any(Option::is_none)),
            (needs_dec, "decimal", std.decimal.is_none()),
        ] {
            if needed && missing {
                return Err(StateError::Unsupported {
                    name: name.to_owned(),
                    reason: "module unavailable".to_owned(),
                });
            }
        }
        match self.import_py(&std, &spans, &imm_order, &roots) {
            Ok(()) => Ok(()),
            Err(E_PY) => Err(self.state_py_err()),
            Err(code) => Err(code_to_err(code)),
        }
    }

    /// Four-pass atomic graph reconstruction returning 1-byte error codes (`E_PY`
    /// leaves the Python exception pending for `import_state` to capture once).
    #[inline(never)]
    fn import_py(
        &mut self,
        std: &StdClasses,
        spans: &[(u8, &[u8])],
        imm_order: &[u32],
        roots: &[(&str, u32)],
    ) -> Result<(), u8> {
        let mut vals = decode_vec(spans.len())?;
        vals.resize(spans.len(), Value::NONE);
        // Pass 1 (leaves, mutable shells, non-tz stdlib) and 1b (`time`/`datetime`).
        for pass in 0..2 {
            for (i, &(t, p)) in spans.iter().enumerate() {
                let is_tdt = matches!(t, tag::TIME | tag::DATETIME);
                let run = if pass == 0 {
                    !is_tdt && !matches!(t, tag::NONE | tag::TUPLE | tag::FROZENSET | tag::SLICE)
                } else {
                    is_tdt
                };
                if run {
                    vals[i] = self.decode_leaf(std, t, p, &vals).map_err(|_| E_PY)?;
                }
            }
        }
        // Pass 2: immutable composites in topological order.
        for &id in imm_order {
            let i = id as usize;
            let (t, p) = spans[i];
            vals[i] = match t {
                tag::TUPLE => {
                    let len = u32_at(p, 0) as usize;
                    let mut items = decode_vec(len)?;
                    for j in 0..len {
                        items.push(vals[u32_at(p, 4 + j * 4) as usize]);
                    }
                    cold_vm::alloc_tuple(&mut self.vm, &items).map_err(|_| E_PY)?
                }
                tag::SLICE => self
                    .vm
                    .new_slice_val([
                        vals[u32_at(p, 0) as usize],
                        vals[u32_at(p, 4) as usize],
                        vals[u32_at(p, 8) as usize],
                    ])
                    .map_err(|_| E_PY)?,
                tag::FROZENSET => {
                    let s = self.vm.new_set_val().map_err(|_| E_PY)?;
                    self.populate_hashed(s, p, &vals, false)?;
                    self.vm.set_freeze_val(s);
                    s
                }
                _ => vals[i],
            };
        }
        // Pass 3: populate mutable containers.
        for (i, &(t, p)) in spans.iter().enumerate() {
            match t {
                tag::LIST => {
                    for j in 0..u32_at(p, 0) as usize {
                        cold_vm::list_push(
                            &mut self.vm,
                            vals[i],
                            vals[u32_at(p, 4 + j * 4) as usize],
                        )
                        .map_err(|_| E_PY)?;
                    }
                }
                tag::DICT => self.populate_hashed(vals[i], p, &vals, true)?,
                tag::SET => self.populate_hashed(vals[i], p, &vals, false)?,
                _ => {}
            }
        }
        // Pass 4: atomically commit root bindings into `__main__` globals.
        let globals = self.vm.globals_val();
        let mut prev_roots = decode_vec(roots.len())?;
        for &(name, _) in roots {
            let k = cold_vm::new_str(&mut self.vm, name).map_err(|_| E_PY)?;
            prev_roots.push((k, self.vm.dict_get_str(globals, k)));
        }
        for (applied, (&(_, id), &(k, _))) in roots.iter().zip(&prev_roots).enumerate() {
            if cold_vm::dict_set(&mut self.vm, globals, k, vals[id as usize]).is_err() {
                for &(pk, prev) in prev_roots[..applied].iter().rev() {
                    if let Some(old) = prev {
                        let _ = cold_vm::dict_set(&mut self.vm, globals, pk, old);
                    } else {
                        let _ = self.vm.dict_del_val(globals, pk);
                    }
                }
                return Err(E_PY);
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn check_idle_state(&mut self) -> Result<(), StateError> {
        if self.phase() != Phase::Idle {
            return Err(StateError::Busy);
        }
        self.clear_reserved();
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn state_py_err(&mut self) -> StateError {
        let e = self.exception();
        self.vm.clear_exc();
        let _ = self.vm.heap.take_refused();
        StateError::Py(e)
    }

    #[inline(never)]
    fn build_std_obj(
        &mut self,
        cls: Value,
        dt_range: core::ops::Range<usize>,
        dt_vals: &[i64],
        hashcode: bool,
        extra: &[(&str, Value)],
    ) -> Result<Value, Raised> {
        let obj = self.vm.alloc_of_class(cls, &[])?;
        for (&(attr, _, _), &n) in DT_ATTRS[dt_range].iter().zip(dt_vals) {
            let v = cold_vm::new_int(&mut self.vm, n)?;
            let k = self.vm.intern(attr)?;
            self.vm.inst_set(obj, k, v)?;
        }
        if hashcode {
            let v = cold_vm::new_int(&mut self.vm, -1)?;
            let k = self.vm.intern("_hashcode")?;
            self.vm.inst_set(obj, k, v)?;
        }
        for &(attr, v) in extra {
            let k = self.vm.intern(attr)?;
            self.vm.inst_set(obj, k, v)?;
        }
        Ok(obj)
    }

    fn decode_big(&mut self, p: &[u8]) -> Result<Value, Raised> {
        let neg = p[0] != 0;
        let mag = &p[5..];
        let len = mag.len().next_multiple_of(size_of::<u32>());
        if len <= 16 {
            return cold_vm::new_big(&mut self.vm, &sign_mag_to_big(neg, mag));
        }
        // Build large magnitudes directly in the charged heap. int_of_block
        // takes whole little-endian limbs and reuses a normalized block.
        let block = self.vm.heap.alloc_bytes_zeroed(len);
        let block = self.vm.hx(block)?;
        let Ok(dst) = self.vm.heap.bytes_mut(block) else {
            return Err(self.vm.err(T::SystemError, "invalid integer block"));
        };
        dst[..mag.len()].copy_from_slice(mag);
        self.vm.int_of_block(neg, block)
    }

    /// Allocates one leaf, empty mutable container, or stdlib object directly
    /// from pre-validated span `p` using zero-size `Raised` errors.
    #[inline(never)]
    #[allow(
        clippy::too_many_lines,
        reason = "flat leaf and stdlib decoder over all MMSTATE node tags"
    )]
    fn decode_leaf(
        &mut self,
        std: &StdClasses,
        t: u8,
        p: &[u8],
        vals: &[Value],
    ) -> Result<Value, Raised> {
        match t {
            tag::FALSE => Ok(Value::FALSE),
            tag::TRUE => Ok(Value::TRUE),
            tag::INT => cold_vm::new_int(&mut self.vm, i64_at(p, 0)),
            tag::BIGINT => self.decode_big(p),
            tag::FLOAT => Ok(Value::float(f64::from_bits(u64_at(p, 0)))),
            tag::STR => cold_vm::new_str(&mut self.vm, utf8(&p[4..])),
            tag::BYTES => cold_vm::new_bytes(&mut self.vm, &p[4..]),
            tag::BYTEARRAY => self.vm.new_bytearray_val(&p[4..]),
            tag::RANGE => self
                .vm
                .new_range_val(i64_at(p, 0), i64_at(p, 8), i64_at(p, 16)),
            tag::LIST => cold_vm::new_list(&mut self.vm, &[]),
            tag::DICT => cold_vm::new_dict(&mut self.vm),
            tag::SET => self.vm.new_set_val(),
            tag::TIMEDELTA | tag::DATE | tag::TIME | tag::DATETIME => {
                let mut f = [0i64; 8];
                let (dt_idx, rng, slice, tz) = if t == tag::TIMEDELTA {
                    for (j, slot) in f[..3].iter_mut().enumerate() {
                        *slot = i64::from(i32_at(p, j * 4));
                    }
                    (DT_TD, 8..11, &f[..3], None)
                } else {
                    let has_d = t != tag::TIME;
                    let has_t = t != tag::DATE;
                    if has_d {
                        f[0] = i64::from(u16_at(p, 0));
                        f[1] = i64::from(p[2]);
                        f[2] = i64::from(p[3]);
                    }
                    let tz = if has_t {
                        let off = usize::from(has_d) * 4;
                        f[3] = i64::from(p[off]);
                        f[4] = i64::from(p[off + 1]);
                        f[5] = i64::from(p[off + 2]);
                        f[6] = i64::from(u32_at(p, off + 3));
                        f[7] = i64::from(p[off + 7]);
                        Some(if p[off + 8] != 0 {
                            vals[u32_at(p, off + 9) as usize]
                        } else {
                            Value::NONE
                        })
                    } else {
                        None
                    };
                    let (idx, rng, sl) = match t {
                        tag::DATE => (DT_DATE, 0..3, &f[..3]),
                        tag::TIME => (DT_TIME, 3..8, &f[3..8]),
                        _ => (DT_DT, 0..8, &f[..]),
                    };
                    (idx, rng, sl, tz)
                };
                let tz_arr = [("_tzinfo", tz.unwrap_or(Value::NONE))];
                let extra = if tz.is_some() { &tz_arr[..] } else { &[] };
                self.build_std_obj(
                    std.dt[dt_idx].unwrap_or(Value::NONE),
                    rng,
                    slice,
                    true,
                    extra,
                )
            }
            tag::TIMEZONE => {
                let has_name = p[12] != 0;
                if i32_at(p, 0) == 0
                    && i32_at(p, 4) == 0
                    && i32_at(p, 8) == 0
                    && !has_name
                    && let Some(utc) = std.timezone_utc
                {
                    return Ok(utc);
                }
                let off = self.decode_leaf(std, tag::TIMEDELTA, &p[..12], vals)?;
                let nv = if has_name {
                    cold_vm::new_str(&mut self.vm, utf8(&p[17..]))?
                } else {
                    Value::NONE
                };
                self.build_std_obj(
                    std.dt[DT_TZ].unwrap_or(Value::NONE),
                    0..0,
                    &[],
                    false,
                    &[("_offset", off), ("_name", nv)],
                )
            }
            tag::DECIMAL => {
                let sv = cold_vm::new_int(&mut self.vm, i64::from(p[0]))?;
                let kind = p[1];
                let dlen = u32_at(p, 2) as usize;
                let dv = cold_vm::new_str(&mut self.vm, utf8(&p[6..6 + dlen]))?;
                let rest = &p[6 + dlen..];
                let (ev, special) = match kind {
                    0 => (cold_vm::new_int(&mut self.vm, i64_at(rest, 0))?, false),
                    1 => (self.decode_big(rest)?, false),
                    _ => {
                        let s = ["F", "n", "N"][usize::from(kind.saturating_sub(2).min(2))];
                        (cold_vm::new_str(&mut self.vm, s)?, true)
                    }
                };
                self.build_std_obj(
                    std.decimal.unwrap_or(Value::NONE),
                    0..0,
                    &[],
                    false,
                    &[
                        ("_sign", sv),
                        ("_int", dv),
                        ("_exp", ev),
                        ("_is_special", Value::from_bool(special)),
                    ],
                )
            }
            _ => Ok(Value::NONE),
        }
    }

    #[inline(never)]
    fn populate_hashed(
        &mut self,
        target: Value,
        p: &[u8],
        vals: &[Value],
        is_dict: bool,
    ) -> Result<(), u8> {
        let len = u32_at(p, 0) as usize;
        for i in 0..len {
            let res = if is_dict {
                let k = vals[u32_at(p, 4 + i * 8) as usize];
                let v = vals[u32_at(p, 8 + i * 8) as usize];
                cold_vm::dict_set(&mut self.vm, target, k, v)
            } else {
                self.vm
                    .set_add_val(target, vals[u32_at(p, 4 + i * 4) as usize])
            };
            if res.is_err() {
                if self.vm.take_slow_flag() {
                    self.vm.clear_exc();
                    return self.run_slow_insert(target, p, i, len, vals, is_dict);
                }
                if self.vm.is_memory_error(self.vm.exception()) {
                    return Err(E_PY);
                }
                self.vm.clear_exc();
                return Err(E_UNHASH);
            }
        }
        Ok(())
    }

    /// Runs a short internal helper cell on this idle session without leaving
    /// traces in globals, fuel counters, or call log.
    #[inline(never)]
    fn run_internal_py(&mut self, src: &str, arg: Option<Value>) -> Result<(), u8> {
        let globals = self.vm.globals_val();
        let k = self.vm.intern("__mm_st").map_err(|_| E_PY)?;
        let saved = self.vm.dict_get_str(globals, k);
        // Root `arg`, `saved`, and `k` in `globals[k]` across `load` and `run`
        // so GC (including `gc_stress` and `between_cells` OOM retries) cannot
        // collect any of them while the helper cell executes.
        let slot = if let Some(a) = arg {
            cold_vm::alloc_tuple(&mut self.vm, &[a, saved.unwrap_or(Value::NONE), k])
        } else {
            cold_vm::alloc_tuple(&mut self.vm, &[saved.unwrap_or(Value::NONE), k])
        }
        .map_err(|_| E_PY)?;
        cold_vm::dict_set(&mut self.vm, globals, k, slot).map_err(|_| E_PY)?;

        let saved_fuel = self.vm.fuel();
        let saved_next_fuel = self.next_fuel;
        let saved_fuel_total = self.fuel_total;
        let saved_ret = self.returns_last_expr;
        let saved_want = self.want_value;
        let saved_gc_yield = self.vm.set_gc_yield(false);

        let grant = self.next_fuel.unwrap_or(self.cell_fuel);
        let grant = match self.fuel_total {
            Some(total) => Some(grant.map_or(total, |g| g.min(total))),
            None => grant,
        };
        let cap = grant.map_or(INTERNAL_PY_FUEL, |g| g.min(INTERNAL_PY_FUEL));

        let outcome = match Engine::compile_unguarded(src, "<state>") {
            Ok(code) => {
                self.vm.set_fuel(Some(cap));
                self.next_fuel = None;
                self.fuel_total = None;
                self.returns_last_expr = false;
                self.want_value = false;
                self.vm.set_want_completion_text(false);

                match self.vm.load(&code.program, &code.filename, &code.source) {
                    Ok(ep) => match self.vm.run(ep) {
                        mm_engine::Exit::Complete(_) => Ok(()),
                        mm_engine::Exit::Error => {
                            if arg.is_some()
                                && self.vm.type_name(self.vm.exception()) == "TypeError"
                            {
                                self.vm.clear_exc();
                                Err(E_UNHASH)
                            } else {
                                Err(E_PY)
                            }
                        }
                        mm_engine::Exit::Parked(mm_engine::ParkReason::Fuel) => {
                            let _ = self.vm.cancel();
                            self.vm.clear_exc();
                            Err(E_FUEL)
                        }
                        _ => {
                            let _ = self.vm.cancel();
                            self.vm.clear_exc();
                            Err(E_MALFORMED)
                        }
                    },
                    Err(_) => Err(E_PY),
                }
            }
            Err(_) => Err(E_MALFORMED),
        };

        let restored = if let Some(v) = saved {
            cold_vm::dict_set(&mut self.vm, globals, k, v)
        } else {
            self.vm.dict_del_val(globals, k)
        };
        self.vm.set_gc_yield(saved_gc_yield);
        self.vm.set_fuel(saved_fuel);
        self.next_fuel = saved_next_fuel;
        self.fuel_total = saved_fuel_total;
        self.returns_last_expr = saved_ret;
        self.want_value = saved_want;
        restored.map_err(|_| E_PY)?;
        outcome
    }

    #[inline(never)]
    fn ensure_stdlib_loaded(&mut self, name: &str) -> Result<(), StateError> {
        if self.vm.std_module_globals(name).is_some() {
            return Ok(());
        }
        if !self.vm.has_std_module(name) {
            return Err(StateError::Unsupported {
                name: name.to_owned(),
                reason: join_parts(&["module '", name, "' is not enabled"]),
            });
        }
        // `import` compiles directly to `op::IMPORT_NAME` (bypassing
        // `builtins.__import__`), and binding inside a local function keeps
        // `name` out of `__main__` globals while capturing `__mm_st` in the
        // default keeps the saved slot tuple GC-rooted across the import.
        let src = join_parts(&["def __mm_st(_=__mm_st):\n import ", name, "\n__mm_st()\n"]);
        match self.run_internal_py(&src, None) {
            Ok(()) => Ok(()),
            Err(E_PY) => Err(self.state_py_err()),
            Err(c) => Err(code_to_err(c)),
        }
    }

    #[inline(never)]
    fn run_slow_insert(
        &mut self,
        target: Value,
        p: &[u8],
        from: usize,
        len: usize,
        vals: &[Value],
        is_dict: bool,
    ) -> Result<(), u8> {
        let mut items_vec = decode_vec(len - from)?;
        for i in from..len {
            let item = if is_dict {
                let k = vals[u32_at(p, 4 + i * 8) as usize];
                let v = vals[u32_at(p, 8 + i * 8) as usize];
                cold_vm::alloc_tuple(&mut self.vm, &[k, v]).map_err(|_| E_PY)?
            } else {
                vals[u32_at(p, 4 + i * 4) as usize]
            };
            items_vec.push(item);
        }
        let items = cold_vm::alloc_tuple(&mut self.vm, &items_vec).map_err(|_| E_PY)?;
        let vals_root = cold_vm::alloc_tuple(&mut self.vm, vals).map_err(|_| E_PY)?;
        let arg =
            cold_vm::alloc_tuple(&mut self.vm, &[target, items, vals_root]).map_err(|_| E_PY)?;
        let src = if is_dict {
            "[None for t,s,_r in [(__mm_st[0][0],__mm_st[0][1],__mm_st)] for k,v in s if t.__setitem__(k,v)]\n"
        } else {
            "[None for t,s,_r in [(__mm_st[0][0],__mm_st[0][1],__mm_st)] for x in s if t.add(x)]\n"
        };
        self.run_internal_py(src, Some(arg))
    }
}
