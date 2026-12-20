use super::{merge_lt, sort_lt, sort_values};
use crate::nstep;
use crate::scratch::NativeValues;
use crate::types::{T, ty};
use crate::vm::{CallArgs, Raised, Vm};
use alloc::vec::Vec;
use mm_core::Value;

/// Visits one native step of a long sort spends merging before it hands
/// the rest to `_sort_rest`, a slice per loop step, so a fuel limit,
/// deadline or park request is honoured between slices (docs/spec.md §5).
pub(super) const SORT_SLICE: u64 = 1 << 17;

/// The visits a sort spends comparing str and other keys in one go (a
/// short sort, or a long sort's runs in one step) before the rest is left
/// to the prelude's `_sort_keys`, a comparison per safepoint ([`sort_lt`]).
pub(super) const SORT_CAP: u32 = 1 << 20;

/// Items one native step of a long sort copies into its output at most.
pub(super) const TAIL_SLICE: usize = 1 << 17;

/// A long sort first sorts runs of `1 << SORT_RUN_BITS` items in place, a
/// run at a time (even, so the merge passes start from the first array).
pub(super) const SORT_RUN_BITS: usize = 10;

/// The pass number of a long sort's last step, which reverses (`reverse`)
/// or maps indexes to items (`key=`) in the merged array: `a`'s, or `b`'s.
pub(super) const FINISH_A: usize = 62;
pub(super) const FINISH_B: usize = 63;

/// How a sort's keys compare, found once per sort: all small ints, all
/// strs or all floats compare directly (CPython's pre-checked
/// `unsafe_long_compare`, `unsafe_latin_compare`, `unsafe_float_compare`);
/// anything else through [`Vm::order_pure`].
pub(super) mod kind {
    pub const ANY: i64 = 0;
    pub const INTS: i64 = 1;
    pub const STRS: i64 = 2;
    pub const FLOATS: i64 = 3;
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn sort_kind(keys: &(impl Iterator<Item = Value> + Clone)) -> i64 {
    let all = |p: fn(Value) -> bool| keys.clone().all(p);
    if all(Value::is_int) {
        kind::INTS
    } else if all(Vm::is_str) {
        kind::STRS
    } else if all(Value::is_float) {
        kind::FLOATS
    } else {
        kind::ANY
    }
}

/// The key of `v` in a sort: `v` itself, or with `keys` the key at index `v`.
#[inline]
fn sort_key(keys: Option<&[u64]>, v: Value) -> Value {
    let Some(kw) = keys else { return v };
    // XOR away the SmallInt tag: non-integers and negative ints then
    // have a payload far past the end of any list.
    let zero = Value::int(0).unwrap_or(Value::NONE).to_bits();
    let j = usize::try_from(v.to_bits() ^ zero).unwrap_or(usize::MAX);
    kw.get(j)
        .and_then(|&x| Value::from_bits(x))
        .unwrap_or(Value::NONE)
}

/// Use the same comparator type for short sorts and long-sort runs so
/// `merge_sort` has one instantiation, with no indirect comparison calls.
pub(super) fn sort_comparator<'a>(
    vm: &'a Vm,
    kind: i64,
    keys: Option<&'a [u64]>,
    visits: &'a mut u64,
    left: &'a mut u32,
    failure: &'a mut Option<crate::ops::OrdErr>,
) -> impl FnMut(&Value, &Value) -> bool + 'a {
    move |x, y| {
        // After a failure the sort only finishes its passes.
        if failure.is_some() {
            return false;
        }
        let (x, y) = (sort_key(keys, *x), sort_key(keys, *y));
        match sort_lt(vm, kind, x, y, visits, left) {
            Ok(b) => b,
            Err(e) => {
                *failure = Some(e);
                false
            }
        }
    }
}

/// Whether sorting `n` items may take more than one slice of visits: such
/// a sort runs as [`Vm::sort_by_keys`] slices.
#[cfg_attr(mm_shipped, optimize(size))]
pub(crate) fn sort_is_long(n: usize) -> bool {
    let n = n as u64;
    n.saturating_mul(u64::from(64 - n.leading_zeros())) > SORT_SLICE
}

/// What one slice of a sort came to.
pub(crate) enum Sorted {
    /// The sorted list.
    Done(Value),
    /// More slices to go, from the state list.
    More(Value),
    /// The keys do not order natively.
    Fail(crate::ops::OrdErr),
}

impl Vm {
    /// The sort's allocation (`b`, or the room a slice writes) did not fit
    /// at pass `pass` and positions `at`, `e` pending, after `visits` of
    /// work. Unless it waited for a collection already, the sort waits for
    /// one (`Vm::oom_defer`) and goes on from there at its next step,
    /// `waited` in its state `st`, so in the image too: a failure again
    /// before a slice writes its output stands.
    #[cold]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(super) fn sort_wait(
        &mut self,
        st: Value,
        waited: bool,
        e: Raised,
        pass: usize,
        at: [usize; 4],
        visits: u64,
    ) -> Result<Sorted, Raised> {
        self.burn(visits);
        if waited || !self.oom_defer() {
            return Err(e);
        }
        let int = |x: usize| Value::int(x as i64).unwrap_or(Value::NONE);
        let state = [int(pass), int(at[0]), int(at[1]), int(at[2]), int(at[3])];
        if let Some(buf) = self.list_buf(st) {
            let res = self.heap.set_values(buf, 2, &state);
            self.hx(res)?;
            let res = self.heap.set_values(buf, 9, &[Value::TRUE]);
            self.hx(res)?;
        }
        Ok(Sorted::More(st))
    }

    #[inline(never)]
    pub(super) fn sort_pause(
        &mut self,
        st: Value,
        visits: u64,
        state: &[Value],
    ) -> Result<Sorted, Raised> {
        self.burn(visits);
        if let Some(buf) = self.list_buf(st) {
            let res = self.heap.set_values(buf, 2, state);
            self.hx(res)?;
        }
        Ok(Sorted::More(st))
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments, reason = "pass-0 sort state")]
    pub(super) fn sort_pass0(
        &mut self,
        xs: Value,
        keys: Value,
        a: Value,
        st: Value,
        n: usize,
        rev: bool,
        keyed: bool,
        kind: i64,
        mut i: usize,
        visits: &mut u64,
    ) -> Result<Option<Sorted>, Raised> {
        let mut left = SORT_CAP;
        let run = (n - i).min(1 << SORT_RUN_BITS);
        let _scratch = self.hx(self.heap.reserve_scratch(2 * run * size_of::<Value>()))?;
        let (mut items, mut buf) = (Vec::new(), Vec::new());
        if items.try_reserve_exact(run).is_err() || buf.try_reserve_exact(run).is_err() {
            return Err(self.err(T::MemoryError, ""));
        }
        buf.resize(run, Value::NONE);
        // Runs of `1 << SORT_RUN_BITS` items sorted in place first, each in
        // one go: the merge passes over the arrays in the heap start from there.
        while i < n {
            if *visits >= SORT_SLICE {
                let state = [
                    Value::int(0).unwrap_or(Value::NONE),
                    Value::int(i as i64).unwrap_or(Value::NONE),
                ];
                return Ok(Some(self.sort_pause(st, *visits, &state)?));
            }
            let hi = (i + (1 << SORT_RUN_BITS)).min(n);
            // CPython's reverse sort: reverse, stable ascending sort,
            // reverse again (equal items keep their original order);
            // the first reversal is in where each run reads from.
            let at = |p: usize| if rev { n - 1 - p } else { p };
            items.clear();
            if keyed {
                items.extend((i..hi).map(|p| Value::int(at(p) as i64).unwrap_or(Value::NONE)));
            } else {
                let xw = self.seq_words(xs);
                items.extend((i..hi).map(|p| {
                    xw.get(at(p))
                        .and_then(|&w| Value::from_bits(w))
                        .unwrap_or(Value::NONE)
                }));
            }
            let mut failure = None;
            {
                let kw = keyed.then(|| self.seq_words(keys));
                let mut lt = sort_comparator(self, kind, kw, visits, &mut left, &mut failure);
                merge_sort(&mut items, &mut buf[..hi - i], false, &mut lt);
            }
            *visits += self.limits.text_over.take();
            if let Some(e) = failure {
                self.burn(*visits);
                return Ok(Some(Sorted::Fail(e)));
            }
            if let Some(buf) = self.list_buf(a) {
                let res = self.heap.set_values(buf, i as u32, &items);
                self.hx(res)?;
            }
            i = hi;
        }
        Ok(None)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments, reason = "finishing pass sort state")]
    pub(super) fn sort_finish(
        &mut self,
        xs: Value,
        done: Value,
        st: Value,
        pass: usize,
        n: usize,
        rev: bool,
        keyed: bool,
        p0: usize,
        room: usize,
        visits: &mut u64,
    ) -> Result<Sorted, Raised> {
        // The merged array is the result, in place: no second list of
        // garbage the size of the input. A reverse sort reverses it, and a
        // keyed one maps indexes to items, a slice per step.
        let end = match (rev, keyed) {
            (false, false) => 0,
            (true, _) => n.div_ceil(2),
            (false, true) => n,
        };
        let mut p = p0;
        while p < end {
            // A slice of the merge, or of this pass, per step.
            if *visits >= SORT_SLICE || p >= p0 + room {
                let int = |x: usize| Value::int(x as i64).unwrap_or(Value::NONE);
                return self.sort_pause(st, *visits, &[int(pass), int(p)]);
            }
            // Items `p..p + m` take items `n - 1 - p..` reversed
            // (`reverse`), mapped from indexes to items (`key=`), and the
            // other way round: read first, then written (where the halves
            // meet, both write the same middle item). A visit per 16.
            let m = (end - p).min(256).min(p0 + room - p);
            let (mut front, mut back) = ([Value::NONE; 256], [Value::NONE; 256]);
            {
                let (dw, xw) = (self.seq_words(done), self.seq_words(xs));
                let xw = keyed.then_some(xw);
                let item = |w: u64| sort_key(xw, Value::from_bits(w).unwrap_or(Value::NONE));
                for t in 0..m {
                    let q = if rev { n - 1 - p - t } else { p + t };
                    front[t] = item(dw.get(q).copied().unwrap_or(0));
                    if rev {
                        back[m - 1 - t] = item(dw.get(p + t).copied().unwrap_or(0));
                    }
                }
            }
            if let Some(buf) = self.list_buf(done) {
                if rev {
                    let res = self.heap.set_values(buf, (n - p - m) as u32, &back[..m]);
                    self.hx(res)?;
                }
                let res = self.heap.set_values(buf, p as u32, &front[..m]);
                self.hx(res)?;
            }
            *visits += ((p + m) / 16 - p / 16) as u64;
            p += m;
        }
        self.burn(*visits);
        Ok(Sorted::Done(done))
    }

    #[cold]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(super) fn bad_sort(&mut self) -> Raised {
        self.err(T::SystemError, "micro-monty: bad sort state")
    }
}

/// Whether `at` (`[i, l, r, k]`) is where a slice of pass `pass` of a
/// long sort of `n` items (`(reverse, key=)`) can stop: pass 0 at the
/// start of a run; a merge pass inside a run pair, its read positions in
/// their runs and the write position what they have read; a last pass
/// (`i` alone) before its end. Another position completed the sort
/// unsorted [M].
pub(super) fn sort_at_ok(
    pass: usize,
    [i, l, r, k]: [usize; 4],
    n: usize,
    how: (bool, bool),
) -> bool {
    if pass == 0 {
        return i % (1 << SORT_RUN_BITS) == 0;
    }
    if pass >= FINISH_A {
        let end = match how {
            (false, false) => 0,
            (true, _) => n.div_ceil(2),
            (false, true) => n,
        };
        return i < end;
    }
    let (Some(w), Some(n)) = (1u64.checked_shl(pass as u32), u64::try_from(n).ok()) else {
        return false;
    };
    let [i, l, r, k] = [i, l, r, k].map(|x| x as u64);
    let (mid, hi) = ((i + w).min(n), (i + 2 * w).min(n));
    w < n
        && i < n
        && i % (2 * w) == 0
        && (i..=mid).contains(&l)
        && (mid..=hi).contains(&r)
        && k + mid == l + r
}

/// How a slice of a long sort's merging stopped.
pub(super) enum Merge {
    /// The pass is complete.
    Pass,
    /// Out of visits part way through.
    Paused,
    /// Two keys do not order natively.
    Fail(crate::ops::OrdErr),
    /// The output ran out of memory.
    Oom,
}

/// Merges the run pairs of `width` items of one pass of a long sort, its
/// source words `s`, from `at` (`[i, l, r, k]`: the pair's start, the read
/// positions, the write position) into `out` (pre-reserved to `(n - k0).min(room)`)
/// until the pass ends or the step spends `room` output items or [`SORT_SLICE`]
/// visits. Kept out of line and non-generic so `sort_more` does not inline four
/// copies of the outer loop and OOM paths.
#[inline(never)]
#[allow(clippy::too_many_arguments, reason = "one merge step's state")]
pub(super) fn merge_slice(
    vm: &Vm,
    s: &[u64],
    kw: Option<&[u64]>,
    kind: i64,
    width: usize,
    at: &mut [usize; 4],
    out: &mut NativeValues,
    room: usize,
    visits: &mut u64,
) -> Merge {
    let n = s.len();
    let item = |j: usize| {
        s.get(j)
            .and_then(|&x| Value::from_bits(x))
            .unwrap_or(Value::NONE)
    };
    let [mut i, mut l, mut r, mut k] = *at;
    let end = k + room;
    let mut skips = Skips::default();
    let stop = 'pass: loop {
        if i >= n {
            break Merge::Pass;
        }
        if *visits >= SORT_SLICE || k == end {
            break Merge::Paused;
        }
        let mid = (i + width).min(n);
        let hi = (i + 2 * width).min(n);
        // A fresh left run starts on a multiple of 16, so its tail-copy
        // charge is one visit for each complete group of 16 items.
        let copy = ((mid - i) / 16) as u64;
        if l == i
            && r == mid
            && mid < hi
            && mid <= end
            && *visits + 1 + copy <= SORT_SLICE
            && skips.worth()
        {
            *visits += 1;
            match merge_lt(
                vm,
                kind,
                sort_key(kw, item(mid)),
                sort_key(kw, item(mid - 1)),
                visits,
            )
            .map(|b| skips.hit(!b))
            {
                Err(e) => break Merge::Fail(e),
                // Nontrivial comparisons can add visits of their own.
                Ok(true) if *visits + copy <= SORT_SLICE => {
                    for j in i..mid {
                        if !out.push_within(item(j)) {
                            break 'pass Merge::Oom;
                        }
                    }
                    *visits += copy;
                    (l, k) = (mid, mid);
                }
                Ok(_) => {}
            }
        }
        if l < mid && r < hi {
            // The two items compared next, decoded once, with their keys.
            let (mut xl, mut xr) = (item(l), item(r));
            let (mut kl, mut kr) = (sort_key(kw, xl), sort_key(kw, xr));
            if kind == kind::INTS {
                loop {
                    if *visits >= SORT_SLICE || k == end {
                        break 'pass Merge::Paused;
                    }
                    *visits += 1;
                    let right = kr.as_int() < kl.as_int();
                    if !out.push_within(if right { xr } else { xl }) {
                        break 'pass Merge::Oom;
                    }
                    k += 1;
                    if right {
                        r += 1;
                        if r == hi {
                            break;
                        }
                        xr = item(r);
                        kr = sort_key(kw, xr);
                    } else {
                        l += 1;
                        if l == mid {
                            break;
                        }
                        xl = item(l);
                        kl = sort_key(kw, xl);
                    }
                }
            } else {
                loop {
                    if *visits >= SORT_SLICE || k == end {
                        break 'pass Merge::Paused;
                    }
                    *visits += 1;
                    let right = match merge_lt(vm, kind, kr, kl, visits) {
                        Ok(b) => b,
                        Err(e) => break 'pass Merge::Fail(e),
                    };
                    if !out.push_within(if right { xr } else { xl }) {
                        break 'pass Merge::Oom;
                    }
                    k += 1;
                    if right {
                        r += 1;
                        if r == hi {
                            break;
                        }
                        xr = item(r);
                        kr = sort_key(kw, xr);
                    } else {
                        l += 1;
                        if l == mid {
                            break;
                        }
                        xl = item(l);
                        kl = sort_key(kw, xl);
                    }
                }
            }
        }
        // The rest of the run left over, a visit per 16 items, at most a
        // slice's worth per step.
        while l < mid || r < hi {
            if *visits >= SORT_SLICE || k == end {
                break 'pass Merge::Paused;
            }
            let j = if l < mid { &mut l } else { &mut r };
            if !out.push_within(item(*j)) {
                break 'pass Merge::Oom;
            }
            *j += 1;
            k += 1;
            *visits += u64::from(k % 16 == 0);
        }
        i = hi;
        (l, r, k) = (i, (i + width).min(n), i);
    };
    *at = [i, l, r, k];
    stop
}

/// Whether a merge pass still tries two runs for being in order already
/// (one comparison that saves the merge of sorted input): while at least
/// a quarter of the tries have paid, after the first eight.
#[derive(Default)]
struct Skips {
    tried: u32,
    paid: u32,
}

impl Skips {
    #[cfg_attr(mm_shipped, optimize(size))]
    fn worth(&self) -> bool {
        self.tried < 8 || self.paid * 4 >= self.tried
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    fn hit(&mut self, in_order: bool) -> bool {
        self.tried += 1;
        self.paid += u32::from(in_order);
        in_order
    }
}

/// Stable merge sort calling only `lt`, as CPython's sort does; with
/// `reverse` the order is reversed while keeping stability.
pub(super) fn merge_sort<'a, F: FnMut(&Value, &Value) -> bool>(
    mut items: &'a mut [Value],
    mut buf: &'a mut [Value],
    reverse: bool,
    lt: &mut F,
) {
    if reverse {
        items.reverse();
    }
    let n = items.len();
    let mut swapped = false;
    let mut width = 1;
    while width < n {
        let mut i = 0;
        let mut skips = Skips::default();
        while i < n {
            let mid = (i + width).min(n);
            let hi = (i + 2 * width).min(n);
            // Two runs already in order (sorted input) take one comparison.
            if mid < hi && skips.worth() && skips.hit(!lt(&items[mid], &items[mid - 1])) {
                buf[i..hi].copy_from_slice(&items[i..hi]);
                i += 2 * width;
                continue;
            }
            let (mut l, mut r, mut k) = (i, mid, i);
            while l < mid && r < hi {
                // CPython's reverse sort: reverse, stable ascending sort,
                // reverse again (equal items keep their original order).
                if lt(&items[r], &items[l]) {
                    buf[k] = items[r];
                    r += 1;
                } else {
                    buf[k] = items[l];
                    l += 1;
                }
                k += 1;
            }
            while l < mid {
                buf[k] = items[l];
                l += 1;
                k += 1;
            }
            while r < hi {
                buf[k] = items[r];
                r += 1;
                k += 1;
            }
            i += 2 * width;
        }
        core::mem::swap(&mut items, &mut buf);
        swapped = !swapped;
        width *= 2;
    }
    if reverse {
        items.reverse();
    }
    if swapped {
        buf.copy_from_slice(items);
    }
}

/// The truth of keyword flag `v` (`reverse`, `strict`), false when it is
/// not given. One whose truth needs Python code (a user `__bool__` or
/// `__len__`) hands the call to the prelude, which takes it first, as
/// CPython's argument parser does.
#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn flag_arg(vm: &mut Vm, v: Value) -> Result<bool, Raised> {
    if v == Value::UNDEFINED {
        return Ok(false);
    }
    vm.truthy_fast(v).ok_or_else(|| vm.need_py())
}

#[cfg_attr(mm_shipped, optimize(size))]
pub(super) fn bi_sorted(vm: &mut Vm, a: CallArgs) -> Result<Value, Raised> {
    let key = vm.kwarg(&a, 0);
    let reverse = flag_arg(vm, vm.kwarg(&a, 1))?;
    let key = if key == Value::UNDEFINED {
        Value::NONE
    } else {
        key
    };
    let src = vm.arg_o(&a, 0);
    if vm.seq_items_len(src).is_some_and(sort_is_long) || key != Value::NONE {
        // A long sort without `key=` runs no Python code, so it reads a
        // list in place (it never writes it); otherwise a copy, as
        // CPython's: `key` may change the list.
        let xs = if key == Value::NONE && src.is_obj_kind(ty::LIST as u8) {
            src
        } else if vm.seq_items_len(src).is_some() {
            vm.seq_copy(src)?
        } else {
            let items = vm.collect(src)?;
            vm.new_list(&items)?
        };
        return vm.sort_start(xs, key, reverse, Value::NONE);
    }
    let mut items = vm.collect(src)?;
    if sort_is_long(items.len()) {
        let xs = vm.new_list(&items)?;
        return vm.sort_start(xs, key, reverse, Value::NONE);
    }
    sort_values(vm, &mut items, reverse, true)?;
    vm.new_list(&items)
}
/// Snapshot validator for `op::SORT_KEYS` and `op::SORT_DONE`: slot 3 is the
/// target list for `list.sort` (or `None`).
#[allow(
    clippy::inline_always,
    reason = "single restore-only caller in check_steps, inherits caller size codegen"
)]
#[inline(always)]
pub(crate) fn sort_step_ok(_: &Vm, vals: &[u64], _: &[u64]) -> bool {
    let t = nstep::step_val(vals, 3);
    t == Value::NONE || t.is_obj_kind(ty::LIST as u8)
}
