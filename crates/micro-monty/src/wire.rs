//! Direct wire streaming across the wasm boundary (Phase A6) and reserved
//! zero-copy arena staging buffers (`OP_RESERVE_STR` / `OP_RESERVE_BYTES`).
//!
//! Compiled at `opt-level = "z"` as part of `micro-monty`, keeping wire-codec
//! bloat out of `mm-engine`'s `opt-level = 3` hot path and ensuring native
//! callers such as `hello` dead-code-strip all wire logic.

use mm_core::{Reader, Value};
use mm_engine::{
    Exit, HostCall, HostConv, HostErrorKind, HostValue, HostWire, MAX_HOST_DEPTH, ParkReason,
    Raised, ReservedBuf, ReservedKind, Unconverted, Vm, types::T,
};

use crate::{
    Code, Phase, Progress, PyException, ResumeError, Session, Since, TextCut, cold_vm, image,
    test_hooks,
};

/// Maximum structural nesting accepted when validating an inbound wire value.
const MAX_WIRE_DEPTH: usize = 1000;

/// Minimum byte length of a live `str`/`bytes` emitted as `STR_VIEW`/`BYTES_VIEW`
/// when `DIRECT_VIEWS` is enabled.
const DIRECT_VIEW_MIN: usize = 4096;

/// Event codes matching `mm_wasm_abi::event`.
const EV_COMPLETE: u32 = 0;
const EV_HOST_CALL: u32 = 1;
const EV_WAITING: u32 = 2;
const EV_PARKED: u32 = 3;
const EV_ERROR: u32 = 4;

/// A stopped `HostCall` whose wire bytes contain `STR_VIEW`/`BYTES_VIEW` tags
/// pointing at live `Value`s in the VM heap. Never written into snapshots:
/// [`Session::materialize_stop`] replaces views with inline bytes first.
pub(crate) struct PendingViews {
    pub(crate) wire: Vec<u8>,
    /// `(offset_of_ptr_u32_in_wire, live_Value)` in strictly ascending offset order.
    pub(crate) views: Vec<(usize, Value)>,
    /// Function pointer so native binaries that never construct `PendingViews`
    /// dead-strip `materialize_pending_views` and its byte-space helpers.
    pub(crate) materialize: fn(&Vm, &PendingViews, &mut Vec<u8>),
}

/// Lazily allocated wasm wire-streaming state on [`Session`]. Native Rust
/// callers never allocate this.
pub(crate) struct WireState {
    pub(crate) direct_views: bool,
    pub(crate) reserved: Vec<Option<ReservedBuf>>,
    pub(crate) pending_views: Option<PendingViews>,
    pub(crate) sink: Option<Box<HostWire>>,
}

impl WireState {
    #[allow(
        clippy::unnecessary_box_returns,
        reason = "Session holds Option<Box<WireState>> to keep native sessions slim"
    )]
    fn new() -> Box<Self> {
        Box::new(WireState {
            direct_views: false,
            reserved: Vec::new(),
            pending_views: None,
            sink: None,
        })
    }
}

/// Failure from [`Session::resume_wire`].
#[doc(hidden)]
pub enum WireResumeErr {
    /// Malformed wire input, invalid handle, or invalid UTF-8 in a reserved `str`.
    Bad(&'static str),
    /// Phase mismatch or unknown/duplicate/settled future call id.
    Resume(ResumeError),
}

/// Failure from [`Session::reserve_buf`].
#[doc(hidden)]
pub enum ReserveErr {
    /// Session or guest memory limit rejected the reservation (zero-alloc path).
    OutOfMemory,
    /// Session is not stopped at `HostCall` or `Waiting`.
    InvalidPhase,
    /// Session is poisoned (`SystemError`).
    Poisoned(PyException),
}

#[inline(never)]
fn put_u32(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
}

#[inline(never)]
fn put_u64(out: &mut Vec<u8>, n: u64) {
    out.extend_from_slice(&n.to_le_bytes());
}

#[inline(never)]
fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, b.len());
    out.extend_from_slice(b);
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_bytes(out, s.as_bytes());
}

#[inline(never)]
fn put_exception(out: &mut Vec<u8>, e: &PyException) {
    put_str(out, &e.type_name);
    put_str(out, &e.message);
    put_str(out, &e.traceback);
    out.push(u8::from(e.truncated));
}

#[inline(never)]
fn put_hv_unconverted(out: &mut Vec<u8>, h: &HostValue) {
    let HostValue::Unconverted(u) = h else {
        out.push(0);
        return;
    };
    match u {
        Unconverted::Opaque { type_name, repr } => {
            out.push(13);
            put_str(out, type_name);
            put_str(out, repr);
        }
        Unconverted::KeyNotStr => out.push(14),
        Unconverted::TooDeep => out.push(15),
        Unconverted::TooLarge { type_name } => {
            out.push(16);
            put_str(out, type_name);
        }
        _ => out.push(0),
    }
}

/// Charges `(cost, held)` against `conv` and writes any lenient unconverted
/// marker straight to `bytes`, keeping `HostValue` drop glue out of the
/// encoder loop.
#[inline(never)]
fn charge_or_mark(
    vm: &mut Vm,
    conv: &mut HostConv,
    x: Value,
    func: &str,
    cost: usize,
    held: usize,
    bytes: &mut Vec<u8>,
) -> Result<bool, Raised> {
    if let Some(m) = vm.wire_conv_charge(conv, x, func, cost, held)? {
        put_hv_unconverted(bytes, &m);
        return Ok(false);
    }
    Ok(true)
}

#[inline(never)]
fn emit_marker(bytes: &mut Vec<u8>, res: Result<HostValue, Raised>) -> Result<(), Raised> {
    let m = res?;
    put_hv_unconverted(bytes, &m);
    Ok(())
}

fn decimal_len(i: i64) -> usize {
    let mut n = usize::from(i < 0) + 1;
    let mut x = i.unsigned_abs();
    while x >= 10 {
        x /= 10;
        n += 1;
    }
    n
}

#[inline(never)]
fn r_u64(r: &mut Reader<'_>) -> Option<u64> {
    r.u64()
}

#[inline(never)]
fn r_str<'a>(r: &mut Reader<'a>) -> Option<&'a str> {
    r.str()
}

#[inline(never)]
fn r_bytes<'a>(r: &mut Reader<'a>) -> Option<&'a [u8]> {
    r.bytes()
}

#[inline(never)]
fn r_count(r: &mut Reader<'_>, min: usize) -> Option<usize> {
    r.count(min)
}

/// Maximum reserved inbound staging handles held per session at once
/// (caps `WireState::reserved` to <= 12 KiB on wasm32 / 16 KiB on 64-bit).
const MAX_RESERVED_HANDLES: usize = 1024;

/// Per-call validation entry for one reserved handle: `0` = unseen, `1` = seen
/// `Bytes`, `2 | (chars << 2) | ascii` = seen & validated `Str`.
type WireCheck<'a> = (&'a Vm, &'a [Option<ReservedBuf>], &'a mut [u64]);

fn r_opt_str<'a>(r: &mut Reader<'a>) -> Result<Option<&'a str>, ()> {
    if r.bool().ok_or(())? {
        Ok(Some(r_str(r).ok_or(())?))
    } else {
        Ok(None)
    }
}

#[cold]
#[inline(never)]
fn bad_wire(vm: &mut Vm) -> Raised {
    vm.err(T::ValueError, "invalid wire value")
}

/// Active container frame during outbound wire encoding.
struct WireFrame {
    count_off: usize,
    written: u32,
    copies: usize,
    kind: WireFrameKind,
}

enum WireFrameKind {
    Seq(Vec<Value>, usize),
    /// `(owner_if_record, pairs, cursor)`: `Some(rec)` for `Record`/`Object`,
    /// `None` for `Dict`.
    Pairs(Option<Value>, Vec<(Value, Value)>, usize),
}

#[inline(never)]
#[allow(clippy::too_many_arguments, reason = "shared container frame opener")]
fn open_container(
    vm: &mut Vm,
    conv: &mut HostConv,
    x: Value,
    func: &str,
    tag: u8,
    name_val: Option<Value>,
    n: usize,
    copies: usize,
    kept: usize,
    bytes: &mut Vec<u8>,
) -> Result<Option<usize>, Raised> {
    if !charge_or_mark(
        vm,
        conv,
        x,
        func,
        n.saturating_sub(1) + 2,
        kept + copies,
        bytes,
    )? {
        return Ok(None);
    }
    bytes.push(tag);
    if let Some(nv) = name_val {
        put_str(bytes, vm.str_ref(nv));
    }
    let count_off = bytes.len();
    put_u32(bytes, 0);
    Ok(Some(count_off))
}

#[inline(never)]
fn push_wire_frame(
    stack: &mut Vec<WireFrame>,
    count_off: usize,
    copies: usize,
    kind: WireFrameKind,
) {
    stack.push(WireFrame {
        count_off,
        written: 0,
        copies,
        kind,
    });
}

#[inline(never)]
fn emit_wire_arg(
    vm: &mut Vm,
    v: Value,
    func: &str,
    conv: &mut HostConv,
    wire: &mut HostWire,
) -> Result<(), Raised> {
    if conv.stopped() {
        wire.bytes.push(0);
        return Ok(());
    }
    let direct = wire.direct_views;
    encode_val_to_wire(vm, v, func, conv, &mut wire.bytes, &mut wire.views, direct)
}

/// Streams Python value `root` directly into canonical wire bytes without
/// building an intermediate `HostValue` tree.
#[inline(never)]
#[allow(
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    reason = "iterative outbound wire encoder over all Python host value types"
)]
fn encode_val_to_wire(
    vm: &mut Vm,
    root: Value,
    func: &str,
    conv: &mut HostConv,
    bytes: &mut Vec<u8>,
    views: &mut Vec<(usize, Value)>,
    direct_views: bool,
) -> Result<(), Raised> {
    let mut stack: Vec<WireFrame> = Vec::new();
    let mut next = Some(root);
    loop {
        if let Some(x) = next.take() {
            if u32::try_from(stack.len()).unwrap_or(u32::MAX) > conv.args().max_depth {
                emit_marker(bytes, vm.wire_conv_too_deep(conv))?;
            } else if x == Value::NONE || x == Value::TRUE || x == Value::FALSE {
                if charge_or_mark(vm, conv, x, func, 4, 4, bytes)? {
                    bytes.push(if x == Value::NONE {
                        0
                    } else if x == Value::TRUE {
                        2
                    } else {
                        1
                    });
                }
            } else if let Some(i) = vm.int_of(x) {
                let cost = decimal_len(i);
                if charge_or_mark(vm, conv, x, func, cost, cost, bytes)? {
                    bytes.push(3);
                    put_u64(bytes, i.cast_unsigned());
                }
            } else if let Some(f) = x.as_float() {
                if charge_or_mark(vm, conv, x, func, 1, 1, bytes)? {
                    bytes.push(5);
                    put_u64(bytes, f.to_bits());
                }
            } else if let Some(res) = vm.wire_big_decimal(x) {
                let t = res?;
                if charge_or_mark(vm, conv, x, func, t.len(), t.len(), bytes)? {
                    bytes.push(4);
                    put_str(bytes, &t);
                }
            } else if let Some((len, is_str)) =
                vm.live_byte_slice(x).map(|(s, is_s)| (s.len(), is_s))
            {
                let cost = len + if is_str { 2 } else { 3 };
                let is_view = direct_views && len >= DIRECT_VIEW_MIN;
                let held = if is_view { 9 } else { cost };
                if charge_or_mark(vm, conv, x, func, cost, held, bytes)?
                    && let Some((data, _)) = vm.live_byte_slice(x)
                {
                    if is_view {
                        bytes.push(if is_str { 17 } else { 18 });
                        views.push((bytes.len(), x));
                        put_u32(bytes, data.as_ptr() as usize);
                        put_u32(bytes, data.len());
                    } else {
                        bytes.push(if is_str { 6 } else { 7 });
                        put_bytes(bytes, data);
                    }
                }
            } else {
                let frame = size_of::<WireFrame>();
                if let Some((nv, n, back, fields, is_obj)) = vm.wire_record_info(x) {
                    let copies = frame + n * (size_of::<Value>() + size_of::<String>());
                    let kept = n * size_of::<(String, HostValue)>() + vm.str_ref(nv).len();
                    if let Some(count_off) = open_container(
                        vm,
                        conv,
                        x,
                        func,
                        if is_obj { 12 } else { 11 },
                        Some(nv),
                        n,
                        copies,
                        kept,
                        bytes,
                    )? {
                        push_wire_frame(
                            &mut stack,
                            count_off,
                            copies,
                            WireFrameKind::Pairs(Some(x), vm.wire_record_items(back, fields), 0),
                        );
                    }
                } else if let Some((is_tuple, n)) = vm.wire_seq_info(x) {
                    let copies = frame + n * size_of::<Value>();
                    if let Some(count_off) = open_container(
                        vm,
                        conv,
                        x,
                        func,
                        if is_tuple { 9 } else { 8 },
                        None,
                        n,
                        copies,
                        n * size_of::<HostValue>(),
                        bytes,
                    )? {
                        push_wire_frame(
                            &mut stack,
                            count_off,
                            copies,
                            WireFrameKind::Seq(vm.seq_items(x).unwrap_or_default(), 0),
                        );
                    }
                } else if let Some(n) = vm.wire_dict_len(x) {
                    let copies = frame + n * size_of::<(Value, Value)>();
                    if let Some(count_off) = open_container(
                        vm,
                        conv,
                        x,
                        func,
                        10,
                        None,
                        n,
                        copies,
                        n * size_of::<(String, HostValue)>(),
                        bytes,
                    )? {
                        push_wire_frame(
                            &mut stack,
                            count_off,
                            copies,
                            WireFrameKind::Pairs(None, vm.dict_items_vec(x), 0),
                        );
                    }
                } else {
                    emit_marker(bytes, vm.wire_conv_opaque(conv, x, func))?;
                }
            }
        }
        let Some(top) = stack.last_mut() else {
            return Ok(());
        };
        let mut done_frame = conv.stopped();
        if !done_frame {
            match &mut top.kind {
                WireFrameKind::Seq(items, pos) => {
                    if *pos < items.len() {
                        next = Some(items[*pos]);
                        *pos += 1;
                        top.written += 1;
                    } else {
                        done_frame = true;
                    }
                }
                WireFrameKind::Pairs(owner, items, pos) => {
                    if *pos < items.len() {
                        let (k, v) = items[*pos];
                        *pos += 1;
                        top.written += 1;
                        if Vm::is_str(k) {
                            let kn = vm.str_ref(k).len();
                            let mark_off = bytes.len();
                            put_str(bytes, "");
                            if charge_or_mark(
                                vm,
                                conv,
                                owner.unwrap_or(k),
                                func,
                                kn + 3,
                                kn,
                                bytes,
                            )? {
                                bytes.truncate(mark_off);
                                put_str(bytes, vm.str_ref(k));
                                next = Some(v);
                            }
                        } else {
                            let res = vm.wire_conv_key_not_str(conv, k, func);
                            put_str(bytes, "");
                            emit_marker(bytes, res)?;
                        }
                    } else {
                        done_frame = true;
                    }
                }
            }
        }
        if done_frame && let Some(f) = stack.pop() {
            bytes[f.count_off..f.count_off + 4].copy_from_slice(&f.written.to_le_bytes());
            vm.wire_conv_release(conv, f.copies);
        }
    }
}

/// Callback installed in `HostState::call_hook` so `Vm::host_call` streams
/// arguments directly into `wire.bytes` at `opt-level = "z"`.
fn wire_call_hook(
    vm: &mut Vm,
    function: u32,
    name_val: Value,
    args: usize,
    npos: usize,
    kwnames: Value,
) -> Result<HostCall, Raised> {
    let Some(mut wire) = vm.take_host_wire() else {
        return Err(vm.wire_mem_err());
    };
    let res = wire_call_inner(vm, &mut wire, function, name_val, args, npos, kwnames);
    let _ = vm.set_host_wire(Some(wire));
    res
}

fn wire_call_inner(
    vm: &mut Vm,
    wire: &mut HostWire,
    function: u32,
    name_val: Value,
    args: usize,
    npos: usize,
    kwnames: Value,
) -> Result<HostCall, Raised> {
    let name = String::from(vm.str_ref(name_val));
    let mut conv = vm.wire_conv_new(true);
    let nkw = vm.wire_kw_len(kwnames);
    let slots = npos
        .saturating_mul(size_of::<HostValue>())
        .saturating_add(nkw.saturating_mul(size_of::<(String, HostValue)>()));
    if !vm.wire_conv_hold(&mut conv, slots) {
        return Err(vm.wire_mem_err());
    }
    wire.bytes.clear();
    wire.views.clear();
    put_u64(&mut wire.bytes, 0);
    put_u32(&mut wire.bytes, function as usize);
    put_str(&mut wire.bytes, &name);
    put_u32(&mut wire.bytes, npos);
    for i in 0..npos {
        let v = vm.wire_stack_val(args + i);
        emit_wire_arg(vm, v, &name, &mut conv, wire)?;
    }
    put_u32(&mut wire.bytes, nkw);
    for k in 0..nkw {
        let kn = vm.wire_kw_at(kwnames, k);
        let klen = vm.str_ref(kn).len();
        if !vm.wire_conv_hold(&mut conv, klen) {
            return Err(vm.wire_mem_err());
        }
        put_str(&mut wire.bytes, vm.str_ref(kn));
        let v = vm.wire_stack_val(args + npos + k);
        emit_wire_arg(vm, v, &name, &mut conv, wire)?;
    }
    let id = vm.wire_commit_call(function)?;
    wire.bytes[0..8].copy_from_slice(&id.to_le_bytes());
    Ok(HostCall {
        id,
        function,
        name: String::new(),
        args: Vec::new(),
        kwargs: Vec::new(),
    })
}

/// Updates every recorded `STR_VIEW`/`BYTES_VIEW` `(ptr, len)` slot in `wire`
/// from the VM's current live byte pointers (handles any `Space::grow_bump`
/// reallocation that occurred later during the same encoding pass).
#[inline(never)]
fn refresh_views(vm: &Vm, wire: &mut [u8], views: &[(usize, Value)]) {
    for &(ptr_off, val) in views {
        if let Some((ptr, len)) = vm.live_byte_ptr(val)
            && let Some(slot) = wire.get_mut(ptr_off..ptr_off + 8)
        {
            let packed = u64::from(ptr) | (u64::from(len) << 32);
            slot.copy_from_slice(&packed.to_le_bytes());
        }
    }
}

#[inline(never)]
fn encode_complete_val(vm: &mut Vm, v: Value, direct_views: bool, out: &mut Vec<u8>) -> bool {
    let saved_exc = vm.wire_swap_exc(Value::NONE);
    let start_len = out.len();
    let mut conv = vm.wire_conv_new(false);
    let mut views = Vec::new();
    let ok = encode_val_to_wire(vm, v, "result", &mut conv, out, &mut views, direct_views).is_ok();
    let _ = vm.wire_swap_exc(saved_exc);
    if ok {
        refresh_views(vm, out, &views);
    } else {
        out.truncate(start_len);
    }
    ok
}

/// Validates (or skips when `check` is `None`) a canonical wire value
/// iteratively without mutating the VM.
#[inline(never)]
fn scan_wire_value(r: &mut Reader<'_>, mut check: Option<WireCheck<'_>>) -> Option<()> {
    let mut stack: Vec<(usize, bool)> = Vec::new();
    loop {
        match r.u8()? {
            0..=2 | 14 | 15 => {}
            3 | 5 => {
                r_u64(r)?;
            }
            4 | 6 | 16 => {
                r_str(r)?;
            }
            7 => {
                r_bytes(r)?;
            }
            tag @ 8..=12 => {
                if stack.len() >= MAX_WIRE_DEPTH {
                    return None;
                }
                if tag >= 11 {
                    r_str(r)?;
                }
                let keyed = tag >= 10;
                let n = r_count(r, if keyed { 5 } else { 1 })?;
                if n > 0 {
                    stack.push((n, keyed));
                }
            }
            13 => {
                r_str(r)?;
                r_str(r)?;
            }
            19 => {
                let handle = r.u32()? as usize;
                if let Some((vm, reserved, validated)) = check.as_mut() {
                    let slot = reserved.get(handle)?.as_ref()?;
                    let entry = validated.get_mut(handle)?;
                    if *entry != 0 {
                        return None;
                    }
                    *entry = if slot.kind == ReservedKind::Str {
                        let (chars, ascii) = vm.heap.validate_reserved_str(slot.block).ok()?;
                        2 | (chars << 2) | u64::from(ascii)
                    } else {
                        1
                    };
                }
            }
            _ => return None,
        }
        while stack.last().is_some_and(|(rem, _)| *rem == 0) {
            stack.pop();
        }
        let Some((rem, keyed)) = stack.last_mut() else {
            return Some(());
        };
        *rem -= 1;
        if *keyed {
            r_str(r)?;
        }
    }
}

#[inline(never)]
fn scan_wire_item(r: &mut Reader<'_>, is_err: bool, check: Option<WireCheck<'_>>) -> Option<()> {
    if !is_err {
        return scan_wire_value(r, check);
    }
    HostErrorKind::from_name(r_str(r)?)?;
    r_str(r)?;
    if r.bool()? {
        scan_wire_value(r, check)?;
    }
    r_opt_str(r).ok()?;
    Some(())
}

#[inline(never)]
fn validate_wire_resume(
    vm: &Vm,
    tag: u8,
    payload: &[u8],
    reserved: &[Option<ReservedBuf>],
) -> Option<(Vec<u64>, Vec<u64>)> {
    let mut vr = Reader::new(payload);
    let mut validated = Vec::with_capacity(reserved.len());
    while validated.len() < reserved.len() {
        validated.push(0);
    }
    match tag {
        0 | 3 => Some((Vec::new(), validated)),
        1 | 2 => {
            scan_wire_item(&mut vr, tag == 2, Some((vm, reserved, &mut validated)))?;
            Some((Vec::new(), validated))
        }
        4 => {
            let n = r_count(&mut vr, 10)?;
            let mut calls = Vec::with_capacity(n.min(1024));
            for _ in 0..n {
                let call = r_u64(&mut vr)?;
                let is_err = vr.bool()?;
                scan_wire_item(&mut vr, is_err, Some((vm, reserved, &mut validated)))?;
                calls.push(call);
            }
            Some((calls, validated))
        }
        _ => None,
    }
}

#[inline(never)]
#[allow(
    clippy::cast_possible_truncation,
    reason = "MAX_OBJECT_BYTES / 8 fits in usize"
)]
fn try_val_vec(vm: &mut Vm, n: usize) -> Result<Vec<Value>, u8> {
    let max_n = (vm.heap.memory_limit().min(mm_core::MAX_OBJECT_BYTES) / 8) as usize;
    let mut out = Vec::new();
    if n > max_n || out.try_reserve_exact(n).is_err() {
        let _ = vm.wire_mem_err();
        return Err(0);
    }
    Ok(out)
}

fn try_str_vec<'a>(vm: &mut Vm, n: usize) -> Result<Vec<&'a str>, u8> {
    let mut out = Vec::new();
    if out.try_reserve_exact(n).is_err() {
        let _ = vm.wire_mem_err();
        return Err(0);
    }
    Ok(out)
}

/// Per-call reserved handle table + local UTF-8 validation metadata passed
/// through wire decoding as a single pointer.
struct DecodeReserved<'a> {
    slots: &'a mut [Option<ReservedBuf>],
    validated: &'a [u64],
}

/// Decodes a pre-validated canonical wire value directly into `mm-core`
/// [`Value`]s without building intermediate `HostValue` trees.
/// Returns 1-byte error codes (`0 = Raised`, `1 = bad wire`, `2 = too deep`,
/// `3 = unconverted`) so exception construction lives at one boundary.
#[inline(never)]
fn decode_py_inner(
    vm: &mut Vm,
    r: &mut Reader<'_>,
    res: &mut DecodeReserved<'_>,
    depth: u32,
) -> Result<Value, u8> {
    if depth > MAX_HOST_DEPTH {
        return Err(2);
    }
    match r.u8().ok_or(1u8)? {
        0 => Ok(Value::NONE),
        1 => Ok(Value::FALSE),
        2 => Ok(Value::TRUE),
        3 => cold_vm::new_int(vm, r_u64(r).ok_or(1u8)?.cast_signed()).map_err(|_| 0),
        4 => vm.py_bigint_from_str(r_str(r).ok_or(1u8)?).map_err(|_| 0),
        5 => Ok(Value::float(f64::from_bits(r_u64(r).ok_or(1u8)?))),
        6 => cold_vm::new_str(vm, r_str(r).ok_or(1u8)?).map_err(|_| 0),
        7 => cold_vm::new_bytes(vm, r_bytes(r).ok_or(1u8)?).map_err(|_| 0),
        tag @ (8 | 9) => {
            let n = r_count(r, 1).ok_or(1u8)?;
            let mut items = try_val_vec(vm, n)?;
            for _ in 0..n {
                items.push(decode_py_inner(vm, r, res, depth + 1)?);
            }
            if tag == 9 {
                cold_vm::alloc_tuple(vm, &items)
            } else {
                cold_vm::new_list(vm, &items)
            }
            .map_err(|_| 0)
        }
        10 => {
            let n = r_count(r, 5).ok_or(1u8)?;
            let dict = cold_vm::new_dict(vm).map_err(|_| 0)?;
            for _ in 0..n {
                let k = cold_vm::new_str(vm, r_str(r).ok_or(1u8)?).map_err(|_| 0)?;
                let v = decode_py_inner(vm, r, res, depth + 1)?;
                cold_vm::dict_set(vm, dict, k, v).map_err(|_| 0)?;
            }
            Ok(dict)
        }
        tag @ (11 | 12) => {
            let name = r_str(r).ok_or(1u8)?;
            let n = r_count(r, 5).ok_or(1u8)?;
            let mut vals = try_val_vec(vm, n)?;
            let mut names = try_str_vec(vm, n)?;
            for _ in 0..n {
                names.push(r_str(r).ok_or(1u8)?);
                vals.push(decode_py_inner(vm, r, res, depth + 1)?);
            }
            vm.py_record_or_object(tag == 12, name, &names, &vals)
                .map_err(|_| 0)
        }
        13..=16 => Err(3),
        19 => {
            let handle = r.u32().ok_or(1u8)? as usize;
            let buf = res
                .slots
                .get_mut(handle)
                .and_then(Option::take)
                .ok_or(1u8)?;
            let entry = res.validated.get(handle).copied().unwrap_or(0);
            let meta = (entry >= 2).then_some((entry >> 2, (entry & 1) != 0));
            vm.promote_reserved(&buf, meta).map_err(|_| 0)
        }
        _ => Err(1),
    }
}

#[inline(never)]
fn decode_py_value(
    vm: &mut Vm,
    r: &mut Reader<'_>,
    res: &mut DecodeReserved<'_>,
) -> Result<Value, Raised> {
    decode_py_inner(vm, r, res, 0).map_err(|code| match code {
        0 => Raised,
        2 => vm.err(
            T::RecursionError,
            "maximum recursion depth exceeded while converting a host value",
        ),
        3 => vm.err(
            T::TypeError,
            "an unconverted host value cannot be returned to Python",
        ),
        _ => bad_wire(vm),
    })
}

#[inline(never)]
fn decode_resume_item(
    vm: &mut Vm,
    is_err: bool,
    r: &mut Reader<'_>,
    res: &mut DecodeReserved<'_>,
    call: u64,
) -> Result<Value, Raised> {
    if !is_err {
        return decode_py_value(vm, r, res);
    }
    let kind = r_str(r)
        .and_then(HostErrorKind::from_name)
        .ok_or_else(|| bad_wire(vm))?;
    let message = r_str(r).ok_or_else(|| bad_wire(vm))?;
    let data = if r.bool().ok_or_else(|| bad_wire(vm))? {
        Some(decode_py_value(vm, r, res)?)
    } else {
        None
    };
    let class = r_opt_str(r).map_err(|()| bad_wire(vm))?;
    vm.host_exception_parts(kind, message, data, class, call)
}

/// Rewrites `pv` (whose `wire` contains `STR_VIEW`/`BYTES_VIEW` payloads at
/// `pv.views`) into a self-contained `[1, ...]` stop buffer with inline
/// `STR`/`BYTES`.
#[inline(never)]
fn materialize_pending_views(vm: &Vm, pv: &PendingViews, out: &mut Vec<u8>) {
    out.clear();
    out.push(1);
    let mut cursor = 0usize;
    for &(ptr_off, val) in &pv.views {
        let tag_off = ptr_off.saturating_sub(1);
        if tag_off < cursor || ptr_off + 8 > pv.wire.len() {
            continue;
        }
        out.extend_from_slice(&pv.wire[cursor..tag_off]);
        if let Some((slice, is_str)) = vm.live_byte_slice(val) {
            out.push(if is_str { 6 } else { 7 });
            put_bytes(out, slice);
        } else {
            out.push(0);
        }
        cursor = ptr_off + 8;
    }
    if cursor <= pv.wire.len() {
        out.extend_from_slice(&pv.wire[cursor..]);
    }
}

impl Session {
    /// Enables or disables `DIRECT_VIEWS` (`STR_VIEW`/`BYTES_VIEW`) outbound
    /// wire streaming on this session.
    #[doc(hidden)]
    pub fn set_direct_views(&mut self, on: bool) {
        if on || self.wire.is_some() {
            self.wire.get_or_insert_with(WireState::new).direct_views = on;
        }
    }

    /// Whether `DIRECT_VIEWS` is enabled on this session.
    #[doc(hidden)]
    #[must_use]
    pub fn direct_views(&self) -> bool {
        self.wire.as_ref().is_some_and(|w| w.direct_views)
    }

    /// Whether a stopped `HostCall` is held in [`PendingViews`] (instead of
    /// materialized `self.stop`).
    pub(crate) fn has_pending_views(&self) -> bool {
        self.wire
            .as_ref()
            .is_some_and(|w| w.pending_views.is_some())
    }

    /// Drops all unconsumed reserved staging handles.
    #[inline(never)]
    pub(crate) fn clear_reserved(&mut self) {
        if let Some(w) = self.wire.as_mut() {
            if w.reserved.capacity() > 64 {
                w.reserved = Vec::new();
            } else {
                w.reserved.clear();
            }
        }
    }

    /// Drops `pending_views` (called by `Session::drop_stop`).
    pub(crate) fn drop_pending_views(&mut self) {
        if let Some(w) = self.wire.as_mut() {
            w.pending_views = None;
        }
    }

    /// Resolves any `PendingViews` stop into self-contained bytes inside
    /// `self.stop` so snapshots NEVER contain `STR_VIEW`/`BYTES_VIEW` pointers.
    pub(crate) fn materialize_stop(&mut self) {
        let Some(pv) = self.wire.as_mut().and_then(|w| w.pending_views.take()) else {
            return;
        };
        self.stop_charge = None;
        (pv.materialize)(&self.vm, &pv, &mut self.stop);
        self.charge_stop();
    }

    /// Materializes `PendingViews` immutably for [`Session::pending`].
    pub(crate) fn pending_from_views(&self) -> Option<Progress> {
        let pv = self.wire.as_ref()?.pending_views.as_ref()?;
        let mut buf = Vec::new();
        (pv.materialize)(&self.vm, pv, &mut buf);
        let mut budget = u64::MAX;
        image::read_stop(&mut Reader::new(&buf), &mut budget)
            .ok()
            .flatten()
    }

    /// Reserves a `str` (`is_str = true`) or `bytes` (`is_str = false`) block in
    /// the session's heap for direct host writes (`OP_RESERVE_STR`/`OP_RESERVE_BYTES`).
    /// Returns `(handle, ptr)`.
    ///
    /// # Errors
    ///
    /// Returns [`ReserveErr::InvalidPhase`] if the session is not stopped at
    /// `HostCall` or `Waiting`, [`ReserveErr::OutOfMemory`] if limits reject
    /// `len` or handle capacity, or [`ReserveErr::Poisoned`] if the session is
    /// poisoned.
    #[doc(hidden)]
    #[inline(never)]
    #[allow(
        clippy::cast_possible_truncation,
        reason = "cur < MAX_RESERVED_HANDLES fits in u32"
    )]
    pub fn reserve_buf(&mut self, len: usize, is_str: bool) -> Result<(u32, u32), ReserveErr> {
        let kind = if is_str {
            ReservedKind::Str
        } else {
            ReservedKind::Bytes
        };
        self.guarded(|s| {
            if !matches!(s.phase(), Phase::HostCall | Phase::Waiting) {
                return Err(ReserveErr::InvalidPhase);
            }
            let w = s.wire.get_or_insert_with(WireState::new);
            let cur = w.reserved.len();
            if cur >= MAX_RESERVED_HANDLES {
                return Err(ReserveErr::OutOfMemory);
            }
            let Ok((block, ptr)) = s.vm.reserve_buf(len, is_str) else {
                return Err(ReserveErr::OutOfMemory);
            };
            w.reserved.push(Some(ReservedBuf {
                kind,
                block,
                byte_len: len,
            }));
            Ok((cur as u32, ptr))
        })
        .map_err(ReserveErr::Poisoned)?
    }

    /// Drops all unconsumed reserved staging handles (`OP_RELEASE_RESERVED`).
    #[doc(hidden)]
    pub fn release_reserved(&mut self) {
        self.clear_reserved();
    }

    #[inline(never)]
    fn emit_wire_err(&mut self, out: &mut Vec<u8>) -> u32 {
        let err = self.exception();
        put_exception(out, &err);
        EV_ERROR
    }

    /// Compiles & runs `code`, streaming the resulting `Progress` directly
    /// into `out` and returning its `mm_wasm_abi::event` code.
    #[doc(hidden)]
    pub fn start_to_wire(&mut self, code: &Code, out: &mut Vec<u8>) -> u32 {
        self.since = Since::More;
        self.clear_reserved();
        let direct = self.direct_views();
        match self.guarded(|s| {
            s.drop_stop();
            s.vm.prepare_cell();
            s.vm.clear_call_log();
            s.refuel();
            let Ok(entry) = s.vm.load(&code.program, &code.filename, &code.source) else {
                return s.emit_wire_err(out);
            };
            s.returns_last_expr = code.program.returns_last_expr && s.want_value;
            s.vm.set_want_completion_text(s.returns_last_expr);
            let sink = s.take_or_make_sink(direct);
            let _ = s.vm.set_host_wire(Some(sink));
            s.vm.set_host_call_hook(Some(wire_call_hook));
            let exit = s.metered(|vm| vm.run(entry));
            let sink = s.vm.take_host_wire();
            test_hooks::point("start");
            s.finish_wire_exit(exit, sink, direct, out)
        }) {
            Ok(ev) => ev,
            Err(e) => {
                out.clear();
                put_exception(out, &e);
                EV_ERROR
            }
        }
    }

    /// Resumes a stopped cell from canonical wire `Resume` bytes (`input`),
    /// decoding values directly into `mm-core` without intermediate `HostValue`
    /// trees, and streaming the resulting `Progress` into `out`.
    ///
    /// # Errors
    ///
    /// Returns [`WireResumeErr::Bad`] for malformed input or invalid reserved
    /// handles, or [`WireResumeErr::Resume`] for phase/call-id mismatches.
    #[doc(hidden)]
    #[inline(never)]
    pub fn resume_wire(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<u32, WireResumeErr> {
        let mut r = Reader::new(input);
        let tag = r.u8().ok_or(WireResumeErr::Bad("resume tag"))?;
        let payload = *r.rest_mut();
        let reserved_slice = self.wire.as_deref().map_or(&[][..], |w| &w.reserved);
        let Some((batch_calls, validated)) =
            validate_wire_resume(&self.vm, tag, payload, reserved_slice)
        else {
            return Err(WireResumeErr::Bad("invalid wire resume"));
        };
        if let Some(e) = self.poisoned_exc() {
            self.clear_reserved();
            put_exception(out, &e);
            return Ok(EV_ERROR);
        }
        if let Err(e) = self.check_resume_phase(tag) {
            return Err(WireResumeErr::Resume(e));
        }
        if tag == 4 {
            let mut first = None;
            let mut seen = Vec::new();
            for &call in &batch_calls {
                if let Err(e) = self.check_resume_batch_call(call, &mut first, &mut seen) {
                    return Err(WireResumeErr::Resume(e));
                }
            }
        }

        let mut reserved = self
            .wire
            .as_mut()
            .map_or_default(|w| core::mem::take(&mut w.reserved));
        let direct = self.direct_views();
        match self.guarded(|s| {
            s.drop_stop();
            let sink = s.take_or_make_sink(direct);
            let _ = s.vm.set_host_wire(Some(sink));
            s.vm.set_host_call_hook(Some(wire_call_hook));
            let exit = s.metered(|vm| {
                let mut dr = Reader::new(payload);
                let mut res = DecodeReserved {
                    slots: &mut reserved,
                    validated: &validated,
                };
                match tag {
                    0 => vm.resume(),
                    1 | 2 => {
                        let is_err = tag == 2;
                        vm.resume_with_py(is_err, &mut |vm, call| {
                            decode_resume_item(vm, is_err, &mut dr, &mut res, call)
                        })
                    }
                    3 => vm.resume_future(),
                    4 => {
                        let n = dr.count(10).unwrap_or(0);
                        for _ in 0..n {
                            let (Some(call), Some(is_err)) = (dr.u64(), dr.bool()) else {
                                break;
                            };
                            if !vm.is_host_future_pending(call) {
                                let _ = scan_wire_item(&mut dr, is_err, None);
                                continue;
                            }
                            let (ok, val) =
                                match decode_resume_item(vm, is_err, &mut dr, &mut res, call) {
                                    Ok(v) => (!is_err, v),
                                    Err(Raised) => (false, vm.exception()),
                                };
                            vm.settle_host_future_py(call, ok, val);
                        }
                        reserved.clear();
                        vm.run_next_after_batch()
                    }
                    _ => Exit::Error,
                }
            });
            let sink = s.vm.take_host_wire();
            test_hooks::point("resume");
            s.finish_wire_exit(exit, sink, direct, out)
        }) {
            Ok(ev) => Ok(ev),
            Err(e) => {
                out.clear();
                put_exception(out, &e);
                Ok(EV_ERROR)
            }
        }
    }

    /// Streams `Session::pending` directly into `out` and returns its event code.
    #[doc(hidden)]
    pub fn pending_to_wire(&self, out: &mut Vec<u8>) -> u32 {
        if let Some(pv) = self.wire.as_ref().and_then(|w| w.pending_views.as_ref()) {
            let base = out.len();
            out.extend_from_slice(&pv.wire);
            refresh_views(&self.vm, &mut out[base..], &pv.views);
            return EV_HOST_CALL;
        }
        if let Some((&phase @ 1..=3, rest)) = self.stop.split_first() {
            out.extend_from_slice(rest);
            u32::from(phase)
        } else {
            out.push(0);
            EV_COMPLETE
        }
    }

    #[allow(
        clippy::unnecessary_box_returns,
        reason = "Vm::set_host_wire takes Option<Box<HostWire>> to avoid growing HostState"
    )]
    fn take_or_make_sink(&mut self, direct_views: bool) -> Box<HostWire> {
        let w = self.wire.get_or_insert_with(WireState::new);
        let mut sink = w
            .sink
            .take()
            .unwrap_or_else(|| Box::new(HostWire::new(direct_views)));
        sink.direct_views = direct_views;
        sink.bytes.clear();
        sink.views.clear();
        sink
    }

    fn store_sink(&mut self, mut sink: Box<HostWire>) {
        if sink.bytes.capacity() > 64 << 10 {
            sink.bytes = Vec::new();
        } else {
            sink.bytes.clear();
        }
        sink.views.clear();
        self.wire.get_or_insert_with(WireState::new).sink = Some(sink);
    }

    fn store_pending_views(&mut self, sink: &mut HostWire) {
        let wire = core::mem::take(&mut sink.bytes);
        let views = core::mem::take(&mut sink.views);
        let charge = wire.len().saturating_add(size_of_val(views.as_slice()));
        let pv = PendingViews {
            wire,
            views,
            materialize: materialize_pending_views,
        };
        self.wire.get_or_insert_with(WireState::new).pending_views = Some(pv);
        self.charge_stop_bytes(charge);
    }

    #[inline(never)]
    fn finish_wire_exit(
        &mut self,
        exit: Exit,
        sink: Option<Box<HostWire>>,
        direct_views: bool,
        out: &mut Vec<u8>,
    ) -> u32 {
        self.drop_stop();
        if let Exit::HostCall(_) = exit {
            let Some(mut sink) = sink else {
                return self.emit_wire_err(out);
            };
            refresh_views(&self.vm, &mut sink.bytes, &sink.views);
            out.extend_from_slice(&sink.bytes);
            if sink.views.is_empty() {
                self.stop.clear();
                self.stop.reserve(1 + sink.bytes.len());
                self.stop.push(1);
                self.stop.extend_from_slice(&sink.bytes);
                self.charge_stop();
            } else {
                self.store_pending_views(&mut sink);
            }
            self.store_sink(sink);
            return EV_HOST_CALL;
        }
        if let Some(sink) = sink {
            self.store_sink(sink);
        }
        match exit {
            Exit::Waiting(calls) => {
                self.stop.clear();
                self.stop.push(2);
                put_u32(&mut self.stop, calls.len());
                for c in calls {
                    put_u64(&mut self.stop, c);
                }
                self.charge_stop();
                out.extend_from_slice(&self.stop[1..]);
                EV_WAITING
            }
            Exit::Parked(r) => {
                let code = match r {
                    ParkReason::Fuel => 0,
                    ParkReason::Requested => 1,
                    ParkReason::Deadline => 2,
                };
                self.stop.clear();
                self.stop.extend_from_slice(&[3, code]);
                self.charge_stop();
                out.push(code);
                EV_PARKED
            }
            Exit::Complete(v) => {
                if !self.returns_last_expr {
                    out.push(0);
                    return EV_COMPLETE;
                }
                let Ok(text) = self.completion_text_raw(v) else {
                    return self.emit_wire_err(out);
                };
                let hv = if self.text_cut == TextCut::HeadTail && text.0.0.len() > self.text_limit {
                    let mut tmp = Vec::new();
                    if encode_complete_val(&mut self.vm, v, false, &mut tmp) {
                        let mut budget = u64::MAX;
                        mm_engine::read_host_value(&mut Reader::new(&tmp), &mut budget).ok()
                    } else {
                        None
                    }
                } else {
                    None
                };
                let (repr, str, repr_truncated, str_truncated) =
                    self.cut_completion_text(text, hv.as_ref());
                out.push(1);
                put_str(out, &repr);
                put_str(out, &str);
                put_str(out, self.vm.type_name_of(v));
                out.push(u8::from(repr_truncated));
                out.push(u8::from(str_truncated));
                let has_pos = out.len();
                out.push(0);
                if encode_complete_val(&mut self.vm, v, direct_views, out) {
                    out[has_pos] = 1;
                }
                EV_COMPLETE
            }
            Exit::Error | Exit::HostCall(_) => self.emit_wire_err(out),
        }
    }
}
