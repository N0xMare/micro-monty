use crate::cont::Cont;
use crate::nstep;
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Vm};
use alloc::format;
use alloc::vec::Vec;
use core::cmp::Ordering;
use mm_core::Value;

/// A fold's kind: raw word 1 of an `nstep::op::FOLD` state.
pub(super) mod fold {
    pub const ANY: u64 = 0;
    pub const ALL: u64 = 1;
    pub const MIN: u64 = 2;
    pub const MAX: u64 = 3;
    pub const SUM: u64 = 4;
}

/// `sum`'s stage, raw word 2 of a fold: CPython's `builtin_sum_impl` runs
/// these blocks in order, each while its total keeps its type and the
/// item is one it takes, then adds that item with `+` and goes on in the
/// first later block whose type the total has, never back. Their totals
/// sit in raw words 3 to 6: an `i64`; a float and its Neumaier
/// compensation; a complex number's two such pairs. `prelude.py`'s
/// `_sum_rest` runs the same blocks.
mod stage {
    pub const INT: u64 = 0;
    pub const FLOAT: u64 = 1;
    pub const ANY: u64 = 2;
}

/// Fold `kind` over iterator `it` from `acc` (`UNDEFINED` for `min`/`max`
/// before an item); `extra` is `min`/`max`'s `default`. Each item is
/// taken as it is pulled, one fuel unit each, [`nstep::STEP_WORK`] units a
/// step; a longer fold goes on in `_steps` (`nstep::op::FOLD`), so an
/// endless range parks. An item, or a `next`, that needs Python code
/// hands the rest to the prelude with the result so far, so the iterator
/// is left where CPython leaves it when an item fails (docs/spec.md §5.1).
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn fold_start(
    vm: &mut Vm,
    kind: u64,
    it: Value,
    acc: Value,
    extra: Value,
) -> Result<Value, Raised> {
    if it.is_obj_kind(ty::GEN as u8) && vm.gen_state(it) != crate::generator::g::RUNNING {
        let fast = match kind {
            fold::SUM if acc.is_int() => Some((3, acc)),
            fold::ANY => Some((1, Value::TRUE)),
            fold::ALL => Some((1, Value::FALSE)),
            _ => None,
        };
        if let Some((fuel, val)) = fast {
            if vm.limits.fuel.is_some() {
                vm.burn(fuel);
            }
            return Ok(vm.request_call(it, Vec::new(), Cont::GenFold { gn: it, val }));
        }
    }
    let mut st = [acc, extra];
    let mut raw = [kind, stage::ANY, 0, 0, 0, 0];
    if kind == fold::SUM {
        raw[1] = sum_enter(vm, acc, stage::INT, &mut raw);
    }
    if let Some(v) = fold_run(vm, it, &mut st, &mut raw, false)? {
        return Ok(v);
    }
    vm.chunk_rest(nstep::op::FOLD, &[it, st[0], st[1]], &raw)
}

impl Vm {
    /// The total and the next item of the `sum` fold in `state` (`_more`'s
    /// argument), while its total is an int, when its iterator is a
    /// list's or tuple's: the first addition its next step may run. A
    /// total in a machine word counts as 0: an addition of at least
    /// `STOP_MIN` units is the item's size whatever it adds to.
    pub(crate) fn fold_next_addition(&self, state: Value) -> Option<(Value, Value)> {
        let ([it, acc, _], [_, kind, stg, ..]) = self.nstate_get::<3, 7>(nstep::op::FOLD, state)?;
        let acc = match stg {
            _ if kind != fold::SUM => return None,
            stage::INT => Value::int(0)?,
            stage::ANY => acc,
            _ => return None,
        };
        Some((acc, self.iter_peek(it)?))
    }
}

/// One step of a fold ([`fold_start`]).
#[inline(never)]
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn fold_step(vm: &mut Vm, state: Value) -> Result<nstep::Step, Raised> {
    let Some(([it, acc, extra], [_, kind, stg, w0, w1, w2, w3])) =
        vm.nstate_get::<3, 7>(nstep::op::FOLD, state)
    else {
        return Err(vm.bad_step());
    };
    let mut st = [acc, extra];
    let mut raw = [kind, stg, w0, w1, w2, w3];
    if let Some(v) = fold_run(vm, it, &mut st, &mut raw, true)? {
        return Ok(nstep::Step::Done(v));
    }
    if let Some(r) = state.as_obj() {
        vm.set_slot(r, 1, st[0]);
    }
    vm.nstate_put(state, 1, &raw);
    Ok(nstep::Step::More)
}

/// The first `sum` stage from `from` on whose type total `acc` has, its
/// total set in `raw[2..]`.
#[cfg_attr(mm_shipped, optimize(size))]
fn sum_enter(vm: &Vm, acc: Value, from: u64, raw: &mut [u64; 6]) -> u64 {
    raw[2..].fill(0);
    let int = acc != Value::TRUE && acc != Value::FALSE;
    if from == stage::INT
        && int
        && let Some(i) = vm.int_of_o(acc)
    {
        raw[2] = i.cast_unsigned();
        stage::INT
    } else if from <= stage::FLOAT
        && let Some(f) = acc.as_float()
    {
        raw[2] = f.to_bits();
        stage::FLOAT
    } else {
        stage::ANY
    }
}

/// Neumaier's step, CPython's `cs_add`: `x` added to the float total in
/// `w[0]` with its compensation in `w[1]`.
#[cfg_attr(mm_shipped, optimize(size))]
fn cs_add(w: &mut [u64], x: f64) {
    let (hi, mut lo) = (f64::from_bits(w[0]), f64::from_bits(w[1]));
    let t = hi + x;
    if hi.abs() >= x.abs() {
        lo += (hi - t) + x;
    } else {
        lo += (x - t) + hi;
    }
    w[0] = t.to_bits();
    w[1] = lo.to_bits();
}

/// A compensated total's value, CPython's `cs_to_double`.
#[cfg_attr(mm_shipped, optimize(size))]
fn cs_end(w: &[u64]) -> f64 {
    let (hi, lo) = (f64::from_bits(w[0]), f64::from_bits(w[1]));
    if lo != 0.0 && lo.is_finite() {
        hi + lo
    } else {
        hi
    }
}

/// A `sum` total as a value.
#[cfg_attr(mm_shipped, optimize(size))]
fn sum_value(vm: &mut Vm, acc: Value, raw: &[u64; 6]) -> Result<Value, Raised> {
    let w = &raw[2..];
    match raw[1] {
        stage::INT => vm.new_int(w[0].cast_signed()),
        stage::FLOAT => Ok(Value::float(cs_end(w))),
        _ => Ok(acc),
    }
}

/// A `sum` total as `_sum_rest` takes it: the value and the
/// compensation, still apart.
#[cfg_attr(mm_shipped, optimize(size))]
fn sum_total(vm: &mut Vm, acc: Value, raw: &[u64; 6]) -> Result<(Value, Value), Raised> {
    let w = &raw[2..];
    Ok(match raw[1] {
        stage::INT => (vm.new_int(w[0].cast_signed())?, Value::float(0.0)),
        stage::FLOAT => (
            Value::float(f64::from_bits(w[0])),
            Value::float(f64::from_bits(w[1])),
        ),
        _ => (acc, Value::float(0.0)),
    })
}

/// A step of a fold: `st` its result so far and `default`, `raw` its
/// kind and `sum`'s stage and totals ([`stage`]); `priced` when its
/// `_more` call priced its first addition (`Vm::native_short`). The
/// value, or `None` with more to go.
#[cfg_attr(mm_shipped, optimize(size))]
fn fold_run(
    vm: &mut Vm,
    it: Value,
    st: &mut [Value; 2],
    raw: &mut [u64; 6],
    priced: bool,
) -> Result<Option<Value>, Raised> {
    let start = vm.limits.work.get();
    let kind = raw[0];
    let mut n = 0u64;
    loop {
        if vm.step_should_yield(n + vm.limits.work.get().wrapping_sub(start)) {
            vm.burn(n);
            return Ok(None);
        }
        let x = match vm.iter_next(it) {
            Ok(Some(x)) => x,
            Ok(None) => break,
            Err(e) => {
                vm.burn(n);
                if !vm.exec.slow
                    || matches!(kind, fold::MIN | fold::MAX) && st[0] == Value::UNDEFINED
                {
                    // Before an item `min`/`max` starts over in its twin.
                    return Err(e);
                }
                // `next` needs Python code: the rest goes on in the
                // prelude from the iterator, which it left unmoved.
                let (rest, args) = match kind {
                    fold::ANY => ("_any_rest", alloc::vec![Value::FALSE, it]),
                    fold::ALL => ("_all_rest", alloc::vec![Value::TRUE, it]),
                    fold::MIN | fold::MAX => {
                        let gt = Value::from_bool(kind == fold::MAX);
                        (
                            "_minmax_rest",
                            alloc::vec![st[0], vm.render.missing, it, gt],
                        )
                    }
                    _ => {
                        let (total, lo) = sum_total(vm, st[0], raw)?;
                        let stg = Value::int(raw[1].cast_signed()).unwrap_or(Value::NONE);
                        (
                            "_sum_rest",
                            alloc::vec![total, vm.render.missing, it, stg, lo],
                        )
                    }
                };
                vm.exec.slow = false;
                let f = vm.prelude_fn(rest)?;
                return Ok(Some(vm.request_call(f, args, Cont::None)));
            }
        };
        n += 1;
        let (rest, args) = match kind {
            fold::ANY | fold::ALL => {
                let stop = kind == fold::ANY;
                match vm.truthy_fast(x) {
                    Some(t) if t == stop => {
                        vm.burn(n);
                        return Ok(Some(Value::from_bool(stop)));
                    }
                    Some(_) => continue,
                    None if stop => ("_any_rest", alloc::vec![x, it]),
                    None => ("_all_rest", alloc::vec![x, it]),
                }
            }
            fold::MIN | fold::MAX => {
                if st[0] == Value::UNDEFINED {
                    st[0] = x;
                    continue;
                }
                // CPython compares item < best for min and item > best for
                // max.
                let (want, sym) = if kind == fold::MIN {
                    (Ordering::Less, "<")
                } else {
                    (Ordering::Greater, ">")
                };
                match vm.order(x, st[0], sym) {
                    Ok(o) => {
                        if o == Some(want) {
                            st[0] = x;
                        }
                        continue;
                    }
                    Err(Raised) if vm.exec.slow => {
                        let gt = Value::from_bool(kind == fold::MAX);
                        ("_minmax_rest", alloc::vec![st[0], x, it, gt])
                    }
                    Err(e) => {
                        vm.burn(n);
                        return Err(e);
                    }
                }
            }
            _ => {
                let stg = raw[1];
                let w = &mut raw[2..];
                let taken = match stg {
                    stage::INT => match vm.int_of_o(x) {
                        Some(b) if let Some(t) = w[0].cast_signed().checked_add(b) => {
                            w[0] = t.cast_unsigned();
                            true
                        }
                        _ => false,
                    },
                    // Unlike the integer stage, compensation takes exact ints, not bools.
                    // Check `as_float` first so pure-float sums skip both the bool check
                    // and the `num_to_f64` call.
                    stage::FLOAT => {
                        let re = if let Some(f) = x.as_float() {
                            Some(f)
                        } else if x == Value::TRUE || x == Value::FALSE {
                            None
                        } else {
                            match vm.num_to_f64(x) {
                                Ok(f) => f,
                                Err(e) => {
                                    vm.burn(n);
                                    return Err(e);
                                }
                            }
                        };
                        if let Some(re) = re {
                            cs_add(&mut w[..2], re);
                        }
                        re.is_some()
                    }
                    _ => false,
                };
                if taken {
                    continue;
                }
                // The stage ends at this item: its total as a value, `+`
                // the item, the next stage from the sum's type.
                let acc = sum_value(vm, st[0], raw)?;
                // An addition that may park first starts a step of its own,
                // priced at its `_more` call (`Vm::costly`): the item goes
                // back into its list's or tuple's iterator.
                if n > u64::from(priced)
                    && vm.limits.fuel.is_some()
                    && vm.costly(mm_compile::ast::BinOp::Add, acc, x)
                    && vm.iter_unpull(it)
                {
                    vm.burn(n - 1);
                    return Ok(None);
                }
                match vm.binop(mm_compile::ast::BinOp::Add, acc, x, false) {
                    Ok(v) => {
                        st[0] = v;
                        if stg != stage::ANY {
                            raw[1] = sum_enter(vm, v, stg + 1, raw);
                        }
                        continue;
                    }
                    Err(Raised) if vm.exec.slow => {
                        let s = Value::int(stg.cast_signed()).unwrap_or(Value::NONE);
                        ("_sum_rest", alloc::vec![acc, x, it, s, Value::float(0.0)])
                    }
                    Err(e) => {
                        vm.burn(n);
                        return Err(e);
                    }
                }
            }
        };
        vm.exec.slow = false;
        vm.burn(n);
        let f = vm.prelude_fn(rest)?;
        return Ok(Some(vm.request_call(f, args, Cont::None)));
    }
    vm.burn(n);
    Ok(Some(match kind {
        fold::ANY => Value::FALSE,
        fold::ALL => Value::TRUE,
        fold::MIN | fold::MAX if st[0] == Value::UNDEFINED => {
            if st[1] != Value::UNDEFINED {
                return Ok(Some(st[1]));
            }
            let name = if kind == fold::MIN { "min" } else { "max" };
            let msg = format!("{name}() iterable argument is empty");
            return Err(vm.err(T::ValueError, &msg));
        }
        fold::MIN | fold::MAX => st[0],
        _ => sum_value(vm, st[0], raw)?,
    }))
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_sum(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let start = vm.arg_o(&a, 1);
    let acc = if start == Value::UNDEFINED {
        Value::int(0).unwrap_or(Value::NONE)
    } else {
        start
    };
    let src = vm.arg_o(&a, 0);
    let itv = vm.get_iter(src)?;
    // Then CPython refuses these starts and their subclasses' instances,
    // whatever the items, none included.
    let b = vm.unbx(acc);
    let refused = if Vm::is_str(b) {
        "sum() can't sum strings [use ''.join(seq) instead]"
    } else if Vm::is_bytes(b) {
        "sum() can't sum bytes [use b''.join(seq) instead]"
    } else if Vm::is_bytearray(b) {
        "sum() can't sum bytearray [use b''.join(seq) instead]"
    } else {
        ""
    };
    if !refused.is_empty() {
        return Err(vm.err(T::TypeError, refused));
    }
    if Vm::is_bytearray(src)
        && let (Some(start), Some(iter)) = (acc.as_int(), itv.as_obj())
    {
        let bytes = vm.bytearray_data(src);
        let n = bytes.len() as u64;
        if n < nstep::STEP_WORK {
            let sum = bytes.iter().map(|&b| i64::from(b)).sum::<i64>();
            // Leave the same exhausted iterator in the heap as the fold.
            vm.set_raw(iter, 2, n);
            vm.set_slot(iter, 0, Value::NONE);
            vm.burn(n);
            return vm.new_int(start + sum);
        }
    }
    if src.is_obj_kind(ty::RANGE as u8)
        && let Some(start) = acc.as_int()
        && let Some(total) = vm.range_sum(itv).and_then(|s| s.checked_add(start.into()))
        && let Ok(total) = i64::try_from(total)
    {
        // A range sums in closed form, however long.
        return vm.new_int(total);
    }
    fold_start(vm, fold::SUM, itv, acc, Value::UNDEFINED)
}

/// Snapshot validator for `op::FOLD`: a `sum` stage is one of `0..=2`.
#[allow(
    clippy::inline_always,
    reason = "single restore-only caller in check_steps, inherits caller size codegen"
)]
#[inline(always)]
pub(crate) fn fold_step_ok(_: &Vm, _: &[u64], raw: &[u64]) -> bool {
    nstep::step_word(raw, 1) <= 2
}
