//! Cold `int` and `float` methods compiled at `opt-level = "z"`.

use alloc::format;
use mm_core::Value;
use mm_engine::bigint::Big;
use mm_engine::bytes::{Job, R_BYTES, W_A, W_O, job};
use mm_engine::class::Dn;
use mm_engine::types::{T, ty};
use mm_engine::vm::{CallArgs, Raised, Vm};

fn int_self(vm: &mut Vm, a: &CallArgs, name: &str) -> Result<Big, Raised> {
    let v = vm.arg_o(a, 0);
    if let Some(b) = vm.big_of(v) {
        vm.burn_bytes(b.mag.len() * 4);
        return Ok(b);
    }
    let msg = format!(
        "descriptor '{name}' for 'int' objects doesn't apply to a '{}' object",
        vm.type_name(v)
    );
    Err(vm.err(T::TypeError, &msg))
}

pub(crate) fn int_bit_length(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let b = int_self(vm, &a, "bit_length")?;
    vm.new_int(b.bit_length() as i64)
}

pub(crate) fn int_bit_count(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let b = int_self(vm, &a, "bit_count")?;
    vm.new_int(b.count_ones() as i64)
}

pub(crate) fn int_conjugate(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let b = int_self(vm, &a, "conjugate")?;
    vm.new_big(&b)
}

pub(crate) fn int_is_integer(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    int_self(vm, &a, "is_integer")?;
    Ok(Value::TRUE)
}

pub(crate) fn int_as_integer_ratio(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let b = int_self(vm, &a, "as_integer_ratio")?;
    let n = vm.new_big(&b)?;
    vm.alloc_tuple(&[n, Value::int(1).unwrap_or(Value::NONE)])
}

/// `byteorder` of `to_bytes`/`from_bytes` (`name`): `true` for
/// little-endian.
fn byteorder(vm: &mut Vm, v: Value, name: &str) -> Result<bool, Raised> {
    if v == Value::UNDEFINED {
        return Ok(false);
    }
    if !Vm::is_str(v) {
        let msg = format!(
            "{name}() argument 'byteorder' must be str, not {}",
            if v == Value::NONE {
                "None"
            } else {
                vm.type_name(v)
            }
        );
        return Err(vm.err(T::TypeError, &msg));
    }
    match vm.str_ref(v) {
        "little" => Ok(true),
        "big" => Ok(false),
        _ => Err(vm.err(T::ValueError, "byteorder must be either 'little' or 'big'")),
    }
}

pub(crate) fn int_to_bytes(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    // A heap int's magnitude is read in place (`mag`), a small one's from
    // `small`: no guest-sized copy besides the result.
    let v = vm.arg_o(&a, 0);
    let (neg, mag, small) = if let Some(r) = v.as_obj().filter(|_| Vm::is_heap_int(v)) {
        (vm.raw(r, 1) == 1, vm.slot(r, 0).as_byte_ref(), [0; 8])
    } else {
        let b = int_self(vm, &a, "to_bytes")?;
        let m = b.abs().to_bytes_le(8, false).unwrap_or_default();
        (b.neg, None, m.try_into().unwrap_or([0; 8]))
    };
    let len = match vm.arg_o(&a, 1) {
        Value::UNDEFINED => 1,
        v => vm.int_arg(v, "length")?,
    };
    let little = byteorder(vm, vm.arg_o(&a, 2), "to_bytes")?;
    let signed = {
        let s = vm.kwarg(&a, 0);
        s != Value::UNDEFINED && vm.truthy(s)
    };
    if len < 0 {
        return Err(vm.err(T::ValueError, "length argument must be non-negative"));
    }
    let len = usize::try_from(len).unwrap_or(usize::MAX);
    if len > (1 << 30) || !vm.heap.would_fit(len as u64) {
        return Err(vm.err(T::MemoryError, ""));
    }
    if neg && !signed {
        return Err(vm.err(T::OverflowError, "can't convert negative int to unsigned"));
    }
    // Its bytes, and whether it fits: a negative one may be `-2**(8n-1)`.
    let fit = |own: &[u8]| {
        let n = own.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        let top = own.get(n.wrapping_sub(1)).copied().unwrap_or(0);
        let bits = (n as u64 * 8).saturating_sub(u64::from(top.leading_zeros()));
        let low = own.get(..n.saturating_sub(1)).unwrap_or(&[]);
        let pow2 = top.is_power_of_two() && low.iter().all(|&b| b == 0);
        (own.len(), n, bits, pow2)
    };
    let (size, n, bits, pow2) = match mag {
        Some(m) => fit(vm.heap.bytes(m).unwrap_or(&[])),
        None => fit(&small),
    };
    vm.burn_bytes(size);
    let (bits, room) = (i128::from(bits), len as i128 * 8 - i128::from(signed));
    if bits > room.max(0) && !(neg && pow2 && bits == room + 1) {
        return Err(vm.err(T::OverflowError, "int too big to convert"));
    }
    let at = if little { 0 } else { len - n };
    vm.burn_result(len, true);
    let block = {
        let res = vm.heap.alloc_bytes_zeroed(len);
        vm.hx(res)
    }?;
    if let Some(m) = mag
        && vm.heap.copy_bytes(m, 0, block, at, n).is_err()
    {
        return Err(vm.bad_step());
    }
    let Ok(d) = vm.heap.bytes_mut(block) else {
        return Err(vm.bad_step());
    };
    if let Some(o) = d.get_mut(at..at + n)
        && mag.is_none()
        && let Some(m) = small.get(..n)
    {
        o.copy_from_slice(m);
    }
    // A long sign padding (a negative int in many bytes) is filled a step
    // at a time: in one go, 64 MiB of fresh pages took 41-58 ms [M].
    let pad = len - n;
    if neg && pad >= 1 << 20 {
        let mag = if little {
            d.get_mut(..n)
        } else {
            d.get_mut(pad..)
        };
        mm_engine::intops::finish_bytes_block(mag.unwrap_or_default(), n, true, little, !little);
        let (from, to) = if little { (n, len) } else { (0, pad) };
        let mut j = Job::new(job::PAD, Value::NONE, 0, 0, R_BYTES);
        j.v[2] = Value::from_byte_ref(block);
        j.w[W_O] = from as u64;
        j.w[W_A] = to as u64;
        j.w[W_A + 1] = 0xFF;
        return vm.job_run(j);
    }
    mm_engine::intops::finish_bytes_block(d, n, neg, little, !little);
    if neg {
        vm.burn_bytes(len);
    }
    bytes_of_block(vm, block)
}

/// `int.from_bytes` of the long bytes in block `src`, read in place:
/// copied into the result's block in its byte order, then negated
/// there if it is signed and negative.
fn int_of_bytes(
    vm: &mut Vm,
    src: mm_core::ByteRef,
    n: usize,
    little: bool,
    signed: Value,
) -> Result<Value, Raised> {
    let signed = signed != Value::UNDEFINED && vm.truthy(signed);
    vm.burn_bytes(n);
    let block = {
        let res = vm.heap.alloc_bytes_zeroed(n.div_ceil(4) * 4);
        vm.hx(res)
    }?;
    if vm.heap.copy_bytes(src, 0, block, 0, n).is_err() {
        return Err(vm.bad_step());
    }
    let Some(d) = vm.heap.bytes_mut(block).ok().and_then(|d| d.get_mut(..n)) else {
        return Err(vm.bad_step());
    };
    let sign_byte = if little { d.last() } else { d.first() };
    let neg = signed && sign_byte.is_some_and(|&b| b & 0x80 != 0);
    mm_engine::intops::finish_bytes_block(d, n, neg, true, !little);
    vm.int_of_block(neg, block)
}

/// The `bytes` object over byte block `b`.
fn bytes_of_block(vm: &mut Vm, b: mm_core::ByteRef) -> Result<Value, Raised> {
    let res = vm
        .heap
        .alloc_init(ty::BYTES, 0, &[Value::from_byte_ref(b)], &[]);
    let r = vm.hx(res)?;
    Ok(Value::from_ref(r, ty::BYTES as u8))
}

/// `int.from_bytes(bytes, byteorder='big', *, signed=False)`: a `bytes`
/// or `bytearray` object's block read in place, another iterable's bytes put
/// in one.
pub(crate) fn int_from_bytes(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let src = vm.arg_o(&a, 1);
    // CPython reads the byte order before the bytes.
    let little = byteorder(vm, vm.arg_o(&a, 2), "from_bytes")?;
    // A `bytes` block whole, a `bytearray`'s up to its length: read in
    // place, in one go (32 ms at 64 MiB [M]).
    let held = if Vm::is_bytes(src) {
        vm.vslot(src, 0).as_byte_ref().map(|b| {
            let n = vm.heap.bytes(b).map_or(0, <[u8]>::len);
            (b, n)
        })
    } else if let Some(r) = src
        .as_obj()
        .filter(|_| src.is_obj_kind(ty::BYTEARRAY as u8))
    {
        let n = usize::try_from(vm.raw(r, 1)).unwrap_or(0);
        vm.slot(r, 0).as_byte_ref().map(|b| (b, n))
    } else {
        None
    };
    let (block, n) = match held {
        Some(b) => b,
        _ if Vm::is_str(src) || Vm::is_intlike(src) || src.is_float() => {
            let msg = format!("cannot convert '{}' object to bytes", vm.type_name(src));
            return Err(vm.err(T::TypeError, &msg));
        }
        // `bytes(src)` in `_int_from_bytes`, as CPython's `PyObject_Bytes`.
        _ if vm.vm_user_method(src, Dn::Bytes).is_some() => {
            return Err(vm.need_py());
        }
        _ => {
            // As `bytes()` reads it; `__index__` in `_int_from_bytes`.
            let items = vm.collect(src)?;
            let (_scratch, out) = vm.ints_to_bytes(&items, false)?;
            let res = vm.heap.alloc_bytes(&out);
            (vm.hx(res)?, out.len())
        }
    };
    let v = int_of_bytes(vm, block, n, little, vm.kwarg(&a, 0))?;
    // CPython calls a subclass, `bool` included, with the value.
    let cls = vm.arg_o(&a, 0);
    if Vm::is_type(cls) && cls != vm.type_obj(T::int) {
        return Ok(vm.request_call(cls, alloc::vec![v], mm_engine::cont::Cont::None));
    }
    Ok(v)
}

#[allow(clippy::unnecessary_wraps, reason = "the native calling convention")]
pub(crate) fn float_is_integer(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let f = vm.arg_o(&a, 0).as_float().unwrap_or(0.0);
    Ok(Value::from_bool(
        f.is_finite() && mm_engine::ops::fract(f) == 0.0,
    ))
}

#[allow(clippy::unnecessary_wraps, reason = "the native calling convention")]
pub(crate) fn float_conjugate(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    Ok(Value::float(vm.arg_o(&a, 0).as_float().unwrap_or(0.0)))
}

pub(crate) fn float_as_integer_ratio(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let f = vm.arg_o(&a, 0).as_float().unwrap_or(0.0);
    if f.is_nan() {
        return Err(vm.err(T::ValueError, "cannot convert NaN to integer ratio"));
    }
    if f.is_infinite() {
        return Err(vm.err(T::OverflowError, "cannot convert Infinity to integer ratio"));
    }
    // f = mant * 2^e exactly; reduce by the common power of two.
    let bits = f.to_bits();
    let exp = ((bits >> 52) & 0x7FF) as i64;
    let mut mant = bits & ((1 << 52) - 1);
    let mut e = if exp == 0 {
        -1074
    } else {
        mant |= 1 << 52;
        exp - 1075
    };
    if mant == 0 {
        let z = Value::int(0).unwrap_or(Value::NONE);
        return vm.alloc_tuple(&[z, Value::int(1).unwrap_or(Value::NONE)]);
    }
    let tz = i64::from(mant.trailing_zeros());
    mant >>= tz;
    e += tz;
    let neg = f < 0.0;
    let (num, den) = if e >= 0 {
        (Big::from_u64(mant, neg).shl(e as u64), Big::from_i64(1))
    } else {
        (Big::from_u64(mant, neg), Big::from_i64(1).shl((-e) as u64))
    };
    let n = vm.new_big(&num)?;
    let d = vm.new_big(&den)?;
    vm.alloc_tuple(&[n, d])
}
