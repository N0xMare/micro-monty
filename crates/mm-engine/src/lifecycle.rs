//! Reclaim loaded programs between cells, when no executing frame can hold
//! a code-table index. Functions, generators and saved exceptions keep their
//! entire compilation unit alive, including nested functions not yet made.

use alloc::sync::Arc;
use core::mem::size_of;
use mm_compile::bytecode::Code;
use mm_core::{ObjectCursor, Ref, Value, copy_vec};

use crate::class::{Shape, inst};
use crate::generator::g;
use crate::host::RegisteredHostModule;
use crate::types::ty;
use crate::vm::{CodeObj, Frame, Ic, Raised, Ready, Source, TICKS, Task, Vm, exc_slot, fn_slot};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reference {
    Code,
    Traceback,
    Shape,
}

impl CodeObj {
    /// Admission upper bound: clone buffers, materialized constants/names,
    /// Arc allocation, new code/cache entries and restore verifier workspace.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn load_bytes(code: &Code) -> u64 {
        code.buffer_bytes()
            + code.verify_scratch_bytes() as u64
            + (size_of::<Self>() + 3 * size_of::<usize>()) as u64
            + (code.consts.len() + code.names.len()) as u64 * size_of::<Value>() as u64
            + u64::from(code.n_ics) * size_of::<Ic>() as u64
    }
}

/// What a session counts that a host or a cell can observe: the next host
/// call id, the tasks numbered (`Task-N`) and the safepoint phase, where
/// regular checks fall (`Vm::reset_ticks`). A session that restarts from
/// a state captured elsewhere ([`Vm::adopt`]) continues the call ids and
/// task numbers, not the capture's; a reset's new VM keeps its own phase,
/// a new session's ([`Vm::prepare_reset`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    calls: u64,
    tasks: u64,
    phase: i32,
}

impl Counters {
    /// These counters with a new session's safepoint phase.
    #[must_use]
    pub fn with_new_phase(self) -> Counters {
        Counters { phase: 0, ..self }
    }

    /// These counters moved on as they did from `from` to `to`.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn advanced(self, from: Counters, to: Counters) -> Counters {
        Counters {
            calls: self.calls.wrapping_add(to.calls.wrapping_sub(from.calls)),
            tasks: self.tasks.wrapping_add(to.tasks.wrapping_sub(from.tasks)),
            phase: (self.phase + to.phase - from.phase).rem_euclid(TICKS),
        }
    }
}

impl Vm {
    /// [`Counters`] now (between cells).
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn counters(&self) -> Counters {
        let used = i32::try_from(self.ticks_used()).unwrap_or(0);
        Counters {
            calls: self.host.next_call,
            tasks: self.sched.task_counter,
            phase: (self.limits.sp_phase + used) % TICKS,
        }
    }

    /// A new session's VM gets ready to take the place of `old` as its
    /// reset, before the host's definitions are given to it again: the
    /// host side's settings are copied over (as [`Vm::adopt`] copies
    /// them), and the call ids, task numbers and the count of outside
    /// reads ([`Vm::outside_reads`]) continue; the safepoint phase and the
    /// collector's counts stay a new session's. The host function ids
    /// stay: when `redefined`, the ids the host's definitions give again
    /// in their order, are `old`'s, the definitions make them as in a new
    /// session; else (a definition dropped or replaced a function) `old`'s
    /// are copied first, so no id changes. [`Vm::finish_reset`] then moves
    /// the rest. `old` is not changed, so a reset that fails here or in a
    /// definition leaves it as it was.
    ///
    /// # Errors
    ///
    /// A `MemoryError` if `old`'s host call names or a hint override do not
    /// fit.
    pub fn prepare_reset(
        &mut self,
        old: &Vm,
        redefined: &[alloc::string::String],
    ) -> Result<(), Raised> {
        let counters = Counters {
            calls: old.host.next_call,
            tasks: old.sched.task_counter,
            phase: self.counters().phase,
        };
        // Counted before the definitions that make them, they moved the
        // reclamation count (`code_kept`) from a new session's.
        if old.host.host_ids != redefined {
            self.host.host_ids = copy_vec(&old.host.host_ids);
            self.reserve_code(0)?;
        }
        self.host.outside_reads = old.host.outside_reads;
        self.adopt_settings(old, counters)
    }

    /// Ends a reset [`Vm::prepare_reset`] began, once the definitions are
    /// given: the host side's handles move over from `old` (as
    /// [`Vm::adopt`] moves them) and the local time zone stays.
    pub fn finish_reset(&mut self, old: &mut Vm) {
        self.take_host_side(old);
        self.host.local_zone = old.host.local_zone.take();
    }

    /// This VM, read from an image, takes the place of `old` between
    /// cells: it keeps what a reset of `old` would have kept and an image
    /// does not hold or holds as of its capture. Moved over: the host
    /// side (output, clocks, deadline, entropy, zone source, park flag,
    /// module cache, GC testing modes and incremental settings), the fuel
    /// set for the next cell,
    /// the settings (host arguments, hint overrides) and `old`'s host call
    /// names when this image's are a prefix of them. `counters` replace
    /// this image's, and the call log's ids move with them. The recursion
    /// limit is the image's (what a reset and the setup leave), within
    /// `old`'s ceiling.
    ///
    /// Fallible steps come first: on an error `old` is untouched.
    ///
    /// # Errors
    ///
    /// A `MemoryError` if `old`'s host call names or a hint override do not
    /// fit.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn adopt(&mut self, old: &mut Vm, counters: Counters) -> Result<(), Raised> {
        if old.host.host_ids.len() > self.host.host_ids.len() {
            self.host.host_ids.clone_from(&old.host.host_ids);
            self.reserve_code(0)?;
        }
        self.adopt_settings(old, counters)?;
        self.take_host_side(old);
        Ok(())
    }

    /// What [`Vm::adopt`] copies from `old`: hint overrides (the step
    /// that can fail, first), `counters`, the recursion ceiling, the fuel
    /// state, GC modes, the deadline, the park flag and settings.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn adopt_settings(&mut self, old: &Vm, counters: Counters) -> Result<(), Raised> {
        for group in crate::HintGroup::ALL {
            let text = old.hint_override(group);
            if text != self.hint_override(group) {
                self.set_hint(group, text.as_deref())?;
            }
        }
        let shift = counters.calls.wrapping_sub(self.host.next_call);
        for e in &mut self.host.call_log {
            e.0 = e.0.wrapping_add(shift);
        }
        self.host.next_call = counters.calls;
        self.sched.task_counter = counters.tasks;
        // The image holds its own ceiling; a template's engine may have
        // allowed more than the session's.
        self.limits.recursion_ceiling = old.limits.recursion_ceiling;
        self.limits.recursion_limit = self
            .limits
            .recursion_limit
            .min(old.limits.recursion_ceiling);
        self.limits.fuel = old.limits.fuel;
        self.limits.fuel_overdraft = old.limits.fuel_overdraft;
        self.gc.gc_off = old.gc.gc_off;
        self.gc.gc_yield = old.gc.gc_yield;
        self.heap.copy_incremental(&old.heap);
        if old.gc.gc_stress {
            self.set_gc_stress(true);
        }
        if old.gc.gc_inc_stress {
            self.set_gc_inc_stress(true);
        }
        // Phase `counters.phase` with no safepoint run since, and a period
        // that ends by the next multiple of `TICKS` from there.
        self.limits.ticks = self.limits.tick_period;
        self.limits.tick_spare = 0;
        self.limits.sp_phase = counters.phase;
        self.reset_ticks();
        self.host.deadline = old.host.deadline;
        self.host.park = Arc::clone(&old.host.park);
        self.modules.known_modules = old.modules.known_modules;
        self.host.host_args = old.host.host_args;
        Ok(())
    }

    /// What [`Vm::adopt`] moves from `old`: the host's handles.
    fn take_host_side(&mut self, old: &mut Vm) {
        self.host.output = old.host.output.take();
        self.host.park_poll = old.host.park_poll.take();
        self.host.clock = old.host.clock.take();
        self.host.wall_clock = old.host.wall_clock.take();
        self.host.entropy = old.host.entropy.take();
        self.host.zone_source = old.host.zone_source.take();
        self.host.module_cache = old.host.module_cache.take();
    }

    /// Whether a session in `old`'s place may take this image's state
    /// ([`Vm::adopt`]): the same host modules (name, functions, constants,
    /// spec, in order), host call names one a prefix of the other, so no
    /// function id changes, and the same local time zone, which modules
    /// the setup imported have read.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn adoptable(&self, old: &Vm) -> bool {
        let n = self.host.host_ids.len().min(old.host.host_ids.len());
        self.same_host_modules(old)
            && self.host.host_ids[..n] == old.host.host_ids[..n]
            && self.host.local_zone == old.host.local_zone
    }

    /// Exact-sized tables that never grow after construction, plus the park
    /// flag's shared allocation (including its counters and alignment).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn fixed_bytes(modules: usize) -> u64 {
        (crate::types::NTYPES * (size_of::<Value>() + size_of::<u32>())
            + modules * (size_of::<Option<(u32, u32, u32)>>() + size_of::<Value>())
            + 3 * size_of::<usize>()) as u64
    }

    /// The walk of `codes` that `code_bytes` adds: `from` (`code_sums`)
    /// extended over the codes appended since.
    fn code_sums(&self, from: (usize, u64, u64)) -> (usize, u64, u64) {
        let (mut n, mut sum, mut verify) = from;
        if n > self.code.codes.len() {
            (n, sum, verify) = (0, 0, 0);
        }
        for c in &self.code.codes[n..] {
            verify = verify.max(c.code.verify_scratch_bytes() as u64);
            sum += c.code.buffer_bytes()
                + (size_of::<CodeObj>()
                    + 2 * size_of::<usize>()
                    + (c.consts.capacity() + c.names.capacity()) * size_of::<Value>())
                    as u64;
        }
        n = self.code.codes.len();
        (n, sum, verify)
    }

    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn code_bytes(&self) -> u64 {
        let (_, sum, verify) = self.code_sums(self.code.code_sums);
        (self.code.codes.capacity() * size_of::<Arc<CodeObj>>()
            + self.code.sources.capacity() * size_of::<Source>()
            + self.code.ics.capacity() * size_of::<Ic>()
            + self.code.synth.capacity() * size_of::<u32>()
            + self.code.shapes.capacity() * size_of::<Shape>()
            + self.host.host_modules.capacity() * size_of::<Arc<RegisteredHostModule>>()) as u64
            + Self::fixed_bytes(self.modules.stdlib.len())
            + self.modules.std_scratch
            + self.host.host_modules.iter().map(|m| m.bytes).sum::<u64>()
            + (self.host.host_ids.capacity() * size_of::<alloc::string::String>()) as u64
            + self.host.host_ids.iter().map(|n| n.len() as u64).sum::<u64>()
            + self
                .host.host_modules
                .iter()
                .map(|m| m.scratch)
                .max()
                .unwrap_or(0)
            + self
                .code.shapes
                .iter()
                .map(|s| {
                    (s.names.capacity() * size_of::<Value>()
                        + s.trans.capacity() * size_of::<(Value, u32)>()) as u64
                })
                .sum::<u64>()
            + self
                .code.sources
                .iter()
                .map(|s| (s.name.capacity() + s.text.capacity()) as u64)
                .sum::<u64>()
            // Restore verifies one code at a time. Keep its maximum workspace
            // available even when other session storage exhausts the budget.
            + verify
            + sum
    }

    /// Checks that `parked_bytes` is in step with the task table. It walks
    /// every task, so it runs only where that is O(1) amortized: when the
    /// table doubles, when tasks are dropped, and when a snapshot is taken.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub(crate) fn check_parked_bytes(&self) {
        debug_assert_eq!(
            self.sched.parked_bytes,
            self.sched
                .tasks
                .iter()
                .flatten()
                .map(Task::buffer_bytes)
                .sum::<u64>(),
            "parked task bytes out of step"
        );
    }

    pub(crate) fn execution_bytes(&self) -> u64 {
        (self.exec.stack.capacity() * size_of::<Value>()
            + self.exec.specials.capacity() * size_of::<Frame>()) as u64
            + self.render.sbuf.capacity() as u64
            + self.sched.parked_bytes
            + (self.exec.conts.capacity() * size_of::<Option<crate::cont::Cont>>()
                + self.exec.cont_free.capacity() * size_of::<u32>()
                + self.sched.tasks.capacity() * size_of::<Option<Task>>()
                + self.sched.ready.capacity() * size_of::<Ready>()
                + self.sched.blocked.capacity() * size_of::<usize>()
                + self.sched.unretrieved.capacity() * size_of::<Value>()
                + self.sched.gathers.capacity() * size_of::<Value>()
                + self.exec.consumed.capacity()
                    * size_of::<(Value, crate::scratch::NativeValues)>()
                + self.sched.futures.capacity() * size_of::<(u64, Value)>()
                + self.host.call_log.capacity() * size_of::<crate::host::CallEntry>()
                + self.sched.fresh.capacity() * size_of::<Value>()
                + self.gc.gens.capacity() * size_of::<Value>()
                + self.render.shared_chars.capacity() * size_of::<Value>()) as u64
    }

    // One shared copy: inlined, it would add hundreds of bytes to each of
    // the many growth paths that call it.
    #[inline(never)]
    pub(crate) fn reserve_execution(&mut self, additional: u64) -> Result<(), Raised> {
        let res = self.heap.set_external_bytes(
            self.code
                .code_charge
                .saturating_add(self.execution_bytes())
                .saturating_add(additional),
        );
        self.hx_hot(res)
    }

    /// The code charge (the session's code table, bundled workspace and
    /// loaded programs) and how many codes a restore left without their
    /// instructions; for tests.
    #[doc(hidden)]
    #[must_use]
    pub fn code_state(&self) -> (u64, usize) {
        let deferred = self
            .code
            .codes
            .iter()
            .filter(|c| c.code.bytecode_deferred())
            .count();
        (self.code_bytes(), deferred)
    }

    /// Decodes the instructions of restored bundled code `ci` before it
    /// first runs or is read ([`crate::vm::load_bytecode_in`]); nothing for
    /// any other code. It burns no fuel and charges nothing (the restore
    /// charged the full decode), so a cell runs the same whether its
    /// session was restored or not.
    pub(crate) fn load_bytecode(&mut self, ci: u32) -> Result<(), Raised> {
        if self
            .code
            .codes
            .get(ci as usize)
            .is_some_and(|c| c.code.bytecode_deferred())
        {
            return self.decode_bytecode(ci);
        }
        Ok(())
    }

    /// [`Vm::load_bytecode`] for the frame at `pc` of code `ci`, whose
    /// fetch in the dispatch loop's copy of the table found the
    /// placeholder ([`mm_compile::bytecode::DEFERRED`]); `SystemError` if
    /// the code holds opcode 255 there once decoded, which no compiled code
    /// does. Out of line, so the dispatch loop's registers stay as they are.
    #[cold]
    #[inline(never)]
    pub(crate) fn load_frame_code(&mut self, ci: u32, pc: usize) -> Result<(), Raised> {
        use mm_compile::bytecode::DEFERRED;
        self.load_bytecode(ci)?;
        if self
            .code
            .codes
            .get(ci as usize)
            .and_then(|c| c.code.bytecode.get(pc))
            .is_none_or(|&w| w & 0xff == DEFERRED & 0xff)
        {
            return Err(self.err(crate::types::T::SystemError, "bad opcode 255 (length 1)"));
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(mm_shipped, optimize(size))]
    fn decode_bytecode(&mut self, ci: u32) -> Result<(), Raised> {
        let cache = self.host.module_cache.clone();
        crate::vm::load_bytecode_in(
            &mut Arc::make_mut(&mut self.code.codes)[..],
            ci as usize,
            &self.code.sources,
            self.modules.stdlib,
            cache.as_deref(),
            &mut self.modules.unpackers,
        )
        .map_err(|_| {
            self.err(
                crate::types::T::SystemError,
                "micro-monty: a bundled module is corrupt",
            )
        })
    }

    /// Reserve before loading; reconcile unused clone/table capacity afterward.
    /// Cache this cold scan so stack growth never walks every loaded code.
    pub(crate) fn reserve_code(&mut self, additional: u64) -> Result<(), Raised> {
        let bytes = self.code_bytes().saturating_add(additional);
        self.code.code_sums = self.code_sums(self.code.code_sums);
        // The full walk is O(loaded codes): only where their count reaches a
        // power of two, so loading N codes stays O(N) with debug assertions
        // on (the `snapshot_restore` fuzz target took 80 s under ASan with a
        // walk per load).
        debug_assert!(
            !self.code.codes.len().is_power_of_two()
                || self.code.code_sums == self.code_sums((0, 0, 0)),
            "code_sums out of step"
        );
        let res = self
            .heap
            .set_external_bytes(bytes.saturating_add(self.execution_bytes()));
        self.hx_hot(res)?;
        self.code.code_charge = bytes;
        Ok(())
    }

    /// The code loaded so far is the session's setup: [`Vm::prepare_cell`]'s
    /// reclamation trigger counts only what is loaded from here on. A setup
    /// (host definitions, a bootstrap cell's functions) stays reachable, so
    /// counted, it brought the first reclamation's collection forward to
    /// the first few cells, which freed nothing. It stays charged to the
    /// memory limit, and the next reclamation frees what a cell dropped of
    /// it. Between cells.
    pub fn setup_done(&mut self) {
        self.code.code_kept = self.code.code_charge;
    }

    /// Cancels the previous cell and releases its transient execution state
    /// and, once enough has accumulated, unreachable loaded programs.
    /// Previously returned code indices may change; call this before loading
    /// the next program, never before resuming.
    pub fn prepare_cell(&mut self) {
        self.cancel();
        self.exec.exc = Value::NONE;
        self.render.post = None;
        self.render.completion_text = None;
        // Reclamation is a full collection plus a heap scan, so it waits
        // until the code and shapes loaded since the last one reach an
        // eighth of the live heap (at least 16 KiB) or a quarter of the
        // memory left, or the heap would be collected at a safepoint
        // anyway: a cell then pays in proportion to what it loaded and
        // allocated, not to the data the session keeps, and dead code
        // (also in images) stays under that bound. Under `gc_off` no
        // collection starts by itself, this one included.
        //
        // A cell that ends with the heap at its wall leaves what it or a
        // later cell drops (`del xs` after a fill) to no safepoint: none
        // runs before the next cell's first object, its load's included,
        // and every later cell was refused for room. Collected here in
        // full and uncharged, as every collection between cells is. With
        // live data at the wall each start pays it once
        // (`Heap::idle`). That collection is reclamation's, so dead code
        // goes before the next load whatever the triggers above say. It is
        // the start's one
        // collection; the constants of the code it drops are collected by
        // `Vm::between_cells`' rerun if the start is refused.
        let debt = self.code.code_charge.saturating_sub(self.code.code_kept);
        let wall = !self.gc.gc_off && !self.heap.idle() && self.heap.at_wall();
        if wall
            || !self.gc.gc_off
                && (debt > (self.heap.stats().live_bytes / 8).max(16 << 10)
                    || debt > self.heap.available_bytes() / 4
                    || (self.heap.should_collect_major() && !self.heap.incremental()))
        {
            let collected = self.reclaim_code();
            self.code.code_kept = self.code.code_charge;
            if wall && !collected {
                self.collect_now();
            }
        } else if !self.gc.gc_off
            && !self.gc.gc_pending
            && !self.code.codes.is_empty()
            && self.heap.request_minor_if_due()
        {
            self.collect_now();
            // A minor collection leaves dead old objects for a full retry.
            self.heap.idle_collected = false;
        }
    }

    /// Returns whether it collected.
    #[cold]
    pub(crate) fn reclaim_code(&mut self) -> bool {
        let live_bit: u32 = 1 << 31;
        let idx_mask: u32 = !live_bit;
        if !self.sched.tasks.is_empty() || self.exec.saved.is_some() || self.exec.request.is_some()
        {
            return false;
        }
        // Synthesized functions are hidden from tracebacks like the prelude,
        // but only live functions keep their code. Bundled source and the
        // continuation trampoline remain available for future cells.
        let n = self.code.codes.len();
        let all_kept = self
            .code
            .codes
            .iter()
            .enumerate()
            .all(|(i, c)| i == self.exec.tramp as usize || (c.prelude && c.source != u32::MAX));
        if all_kept && self.code.shapes.len() <= 1 {
            return false;
        }
        let mut map = alloc::vec![0u32; n];
        for (i, c) in self.code.codes.iter().enumerate() {
            if i == self.exec.tramp as usize || (c.prelude && c.source != u32::MAX) {
                map[i] = live_bit;
            }
        }
        self.exec.stack.fill(Value::UNDEFINED);
        self.exec.consumed.clear();
        self.exec.partial = None;
        self.collect_now();
        for s in &mut self.code.shapes {
            s.reclaim_index = u32::MAX;
        }
        self.code.shapes[0].reclaim_index = 0;

        // Constants cannot contain functions, generators or exceptions, so
        // rooting historical constants for this GC cannot retain dead code.
        // Their heap storage is reclaimed by a subsequent collection.
        let mut tracebacks = false;
        self.visit_references(|vm, r, i, kind| {
            if kind == Reference::Shape {
                if let Some(i) = vm.slot(r, i).as_int()
                    && let Some(s) = vm.code.shapes.get_mut(i as usize)
                {
                    s.reclaim_index = 0;
                }
                return;
            }
            let ci = if kind == Reference::Traceback {
                tracebacks = true;
                vm.slot(r, i).as_int().map(|n| (n >> 28) as u64)
            } else {
                Some(vm.raw(r, i))
            }
            .and_then(|n| usize::try_from(n).ok());
            if let Some(base) = ci.and_then(|ci| vm.code.codes.get(ci).map(|c| c.module_base))
                && let Some(m) = map.get_mut(base as usize)
            {
                *m |= live_bit;
            }
        });
        for i in 0..n {
            let base = self.code.codes[i].module_base as usize;
            if map.get(base).is_some_and(|&m| m & live_bit != 0) {
                map[i] |= live_bit;
            }
        }

        // Prefix counts also map exclusive ends of prelude/stdlib ranges.
        let mut count = 0u32;
        for m in &mut map {
            let live = *m & live_bit;
            *m = live | count;
            count += u32::from(live != 0);
        }
        let codes_changed = count as usize != n;
        let shapes_changed = self.map_shapes();
        if !codes_changed && !shapes_changed {
            return true;
        }
        // The collection above ran before the dead code's constants are let
        // go below: a refused load collects them (`Heap::idle_collected`).
        self.heap.idle_collected = false;
        // Dropping only trailing records does not change any live reference.
        // This is the usual case for transient cells; avoid a second heap scan.
        let codes_moved = map
            .iter()
            .enumerate()
            .any(|(i, &m)| m & live_bit != 0 && (m & idx_mask) as usize != i);
        let shapes_moved = self
            .code
            .shapes
            .iter()
            .enumerate()
            .any(|(i, s)| s.reclaim_index != u32::MAX && s.reclaim_index as usize != i);
        if codes_moved || shapes_moved {
            self.visit_references(|vm, r, i, kind| {
                if kind == Reference::Shape {
                    if shapes_moved
                        && let Some(old) = vm.slot(r, i).as_int()
                        && let Some(s) = vm.code.shapes.get(old as usize)
                    {
                        let shape = Value::int(i64::from(s.reclaim_index)).unwrap_or(Value::NONE);
                        vm.set_slot(r, i, shape);
                    }
                } else if !codes_moved {
                    // Shape-only reclamation does not touch code references.
                } else if kind == Reference::Traceback {
                    // Shared traceback lists must be remapped only once. Invert
                    // nonnegative packed entries until the following pass; no
                    // allocation, GC, callback or snapshot can observe this tag.
                    if let Some(n) = vm.slot(r, i).as_int()
                        && n >= 0
                        && let Some(&m) = map.get((n >> 28) as usize)
                        && let Some(v) =
                            Value::int(!((i64::from(m & idx_mask) << 28) | (n & 0x0fff_ffff)))
                    {
                        vm.set_slot(r, i, v);
                    }
                } else if let Some(&m) = map.get(vm.raw(r, i) as usize) {
                    vm.set_raw(r, i, u64::from(m & idx_mask));
                }
            });
        }
        if codes_moved && tracebacks {
            self.visit_references(|vm, r, i, kind| {
                if kind == Reference::Traceback
                    && let Some(n) = vm.slot(r, i).as_int()
                    && n < 0
                    && let Some(v) = Value::int(!n)
                {
                    vm.set_slot(r, i, v);
                }
            });
        }
        if shapes_changed {
            self.compact_shapes();
        }
        if !codes_changed {
            let _ = self.reserve_code(0);
            return true;
        }
        let remap = |ci: u32| map.get(ci as usize).map_or(count, |&m| m & idx_mask);
        self.exec.tramp = remap(self.exec.tramp);
        for (first, end, entry) in self.modules.std_codes.iter_mut().flatten() {
            *first = remap(*first);
            *end = remap(*end);
            *entry = remap(*entry);
        }
        self.code
            .synth
            .retain(|&ci| map[ci as usize] & live_bit != 0);
        for ci in &mut self.code.synth {
            *ci = remap(*ci);
        }

        for s in &mut self.code.sources {
            s.reclaim_index = u32::MAX;
        }
        for (i, c) in self.code.codes.iter().enumerate() {
            if map[i] & live_bit != 0
                && let Some(s) = self.code.sources.get_mut(c.source as usize)
            {
                s.reclaim_index = 0;
            }
        }
        let mut next = 0;
        for s in &mut self.code.sources {
            if s.reclaim_index != u32::MAX {
                s.reclaim_index = next;
                next += 1;
            }
        }
        // Read mappings before compacting either table. Copy-on-write only
        // clones a shared `CodeObj` (from a forked template) if its module or
        // source index actually moved.
        let codes = Arc::make_mut(&mut self.code.codes);
        for (i, code) in codes.iter_mut().enumerate() {
            if map[i] & live_bit == 0 {
                continue;
            }
            let base = map[code.module_base as usize] & idx_mask;
            let source = self
                .code
                .sources
                .get(code.source as usize)
                .map_or(u32::MAX, |s| s.reclaim_index);
            if code.module_base != base || code.source != source {
                let c = Arc::make_mut(code);
                c.module_base = base;
                c.source = source;
            }
        }
        self.code.code_sums = (0, 0, 0);
        let mut idx = 0usize;
        codes.retain(|_| {
            let keep = map[idx] & live_bit != 0;
            idx += 1;
            keep
        });
        // The codes are renumbered: a dead set the collection above (or an
        // earlier one) cached under an old index would be another code's.
        // Nothing between that collection and here collects.
        self.gc.dead_cache.clear();
        self.code.sources.retain(|s| s.reclaim_index != u32::MAX);
        self.code.ics.clear();
        for code in codes.iter_mut() {
            let base = u32::try_from(self.code.ics.len()).unwrap_or(u32::MAX);
            if code.ic_base != base {
                Arc::make_mut(code).ic_base = base;
            }
            self.code
                .ics
                .extend(core::iter::repeat_n(Ic::Empty, code.code.n_ics as usize));
        }
        codes.shrink_to_fit();
        self.code.sources.shrink_to_fit();
        self.code.ics.shrink_to_fit();
        self.code.synth.shrink_to_fit();
        // Reclamation only decreases the reservation.
        let _ = self.reserve_code(0);
        true
    }

    /// Visits code and shape references in one heap scan without copying
    /// addresses. The visitor may rewrite slots and metadata, not allocate
    /// or collect. Keep the visitor inline in this cold, data-proportional loop.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn visit_references(&mut self, mut visit: impl FnMut(&mut Vm, Ref, u32, Reference)) {
        self.heap.finish_sweep();
        let mut cursor = ObjectCursor::default();
        while let Some((r, h)) = self.heap.next_object(&mut cursor) {
            match h.type_id() {
                ty::FUNC => visit(self, r, fn_slot::CODE, Reference::Code),
                ty::GEN => visit(self, r, g::CODE, Reference::Code),
                ty::INST => visit(self, r, inst::SHAPE, Reference::Shape),
                ty::EXC => {
                    let tb = self.slot(r, exc_slot::TRACEBACK);
                    if let Some((buf, n)) = self.list_parts(tb) {
                        for i in 0..u32::try_from(n).unwrap_or(0) {
                            visit(self, buf, i, Reference::Traceback);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Add transition ancestors to the marked instance shapes, then number
    /// survivors. Only between cells: no inline cache retains an old id.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn map_shapes(&mut self) -> bool {
        // Transitions always point to newer shapes, including after compaction.
        for i in (0..self.code.shapes.len()).rev() {
            if self.code.shapes[i]
                .trans
                .iter()
                .any(|&(_, to)| self.code.shapes[to as usize].reclaim_index != u32::MAX)
            {
                self.code.shapes[i].reclaim_index = 0;
            }
        }
        let mut count = 0;
        for s in &mut self.code.shapes {
            if s.reclaim_index != u32::MAX {
                s.reclaim_index = count;
                count += 1;
            }
        }
        count as usize != self.code.shapes.len()
    }

    /// Instances have been remapped. Compact their shape table in place.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn compact_shapes(&mut self) {
        // Cached guards and transition targets use old shape ids even when
        // all code survives and reclamation skips rebuilding the IC table.
        self.code.ics.fill(Ic::Empty);
        // Rewrite transitions before retaining shapes, while old indices
        // still address the complete mapping.
        for i in 0..self.code.shapes.len() {
            if self.code.shapes[i].reclaim_index != u32::MAX {
                for j in 0..self.code.shapes[i].trans.len() {
                    let to = self.code.shapes[i].trans[j].1 as usize;
                    self.code.shapes[i].trans[j].1 = self.code.shapes[to].reclaim_index;
                }
            }
        }
        self.code.shapes.retain_mut(|s| {
            let keep = s.reclaim_index != u32::MAX;
            if keep {
                s.trans.retain(|&(_, to)| to != u32::MAX);
                s.trans.shrink_to_fit();
            }
            keep
        });
        self.code.shapes.shrink_to_fit();
    }
}
