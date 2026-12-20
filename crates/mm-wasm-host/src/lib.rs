//! The reference wasmtime host for the `mm-wasm` guest
//! (`crates/mm-wasm-guest`, docs/spec.md §10.3), with an API
//! close to `micro_monty::Session`. A session has its own instance unless
//! instantiated from a template; a trap loses every session and template
//! of that instance. Calls into a shared instance must not overlap.
//!
//! Stopping a running cell from another thread ([`ParkHandle::request`])
//! does not trap: the guest polls `mm_host.park_poll` at every engine safepoint
//! check (every 256 safepoints) and at mid-native step boundaries, parking
//! cleanly as `ParkReason::Requested`. The epoch deadline callback is the last
//! resort: when a requested park has not happened within the grace period (by default
//! 100 ms plus 0.75 ms per MiB of the session's memory limit: the cell is
//! inside one long native operation or collection), measured in wall time
//! and in epoch ticks the guest runs through: one stretch it does not run
//! (its thread preempted, or one host import such as an output sink)
//! counts as one tick however long, while an import called in a loop
//! counts a tick at every call that crosses one, or a
//! call outran [`RuntimeConfig::call_budget`] (off by default, an opt-in
//! backstop), it interrupts the instance, which traps. Only
//! [`Session::start`] and [`Session::resume`] run a cell, so only their
//! calls can park. A request pending during any other call waits for the
//! next of those instead, whatever that call does: a snapshot, which
//! writes the whole image in one call (about 1 ms per MiB \[E\], past the
//! grace for an image of a few hundred MiB), a definition, a reset, or
//! [`Session::setup_done`]'s collection; only `call_budget` bounds them.
//! A restore runs before the session's [`ParkHandle`] exists.
//!
//! A host that bounds CPU runs cells in fuel slices: on
//! `Parked { reason: Fuel }` it checks [`Session::fuel_wanted`] before
//! granting more, and stops the cell instead when the next native
//! operation would need more than the cell may still spend. That is how a
//! long native operation is refused before it starts; in native mode it is
//! the only defence, and here it keeps the grace interrupt rare.

use std::{
    hash::{BuildHasher, Hasher, RandomState},
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, TryLockError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub use micro_monty::{
    CallStatus, CompileError, DefineError, HintGroup, HostArgs, HostCallRecord, HostClass,
    HostError, HostErrorKind, HostException, HostFunctionRef, HostModule, HostParam, HostSignature,
    HostValue, Limits, ParamKind, ParkReason, Phase, Progress, PyException, Resume, ResumeError,
    STATE_FORMAT, SnapshotError, StateError, StateExport, StatePolicy, Stream, TextCut,
    Unconverted, ZoneSource, image_build_id,
};
pub use mm_wasm_abi::SessionOptions;
use mm_wasm_abi::{
    ABI_VERSION, Reader, event, export, get_call_log, get_compile_error, get_define_error,
    get_exception, get_function_refs, get_modules, get_progress_with_mem, get_resume_error,
    get_snapshot_error, get_state_error, get_state_export, get_stubs, import, op, phase_from_code,
    put_bool, put_len, put_module, put_opt_bytes, put_opt_str, put_options, put_reserved_handle,
    put_resume, put_str, put_u8, put_u64, put_value, state_policy_code, status, text_cut_code,
    value_tag,
};
use sha2::{Digest, Sha256};
use wasmtime::{
    Caller, Config, Engine, InstanceAllocationStrategy, InstancePre, Linker, Memory, Module,
    PoolingAllocationConfig, Store, StoreLimits, StoreLimitsBuilder, TypedFunc, UpdateDeadline,
};
use wasmtime_wasi::{WasiCtxBuilder, p1::WasiP1Ctx};

/// Why a call failed.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Error {
    /// The instance trapped (stack exhaustion, an engine panic, a failed
    /// allocation at the store limit, an epoch interrupt). The session is
    /// gone; restore its last snapshot into a new one. From
    /// `Runtime::session` or `Runtime::restore`, an instance that could
    /// not be created (a full pool, `RuntimeConfig::pool_instances`) is a
    /// `Trap` too: no session existed yet, nothing is lost, and the call can
    /// be retried once a session is dropped.
    Trap(String),
    /// `start`: the source did not compile.
    Compile(CompileError),
    /// `resume`: the answer was refused; the session is unchanged.
    Resume(ResumeError),
    /// `reset`, `set_hint`, `set_module_dunders`, a new session.
    Py(PyException),
    /// `define`: the module was refused; the previous definition stays.
    Define(DefineError),
    /// `snapshot`, `restore`.
    Snapshot(SnapshotError),
    /// `export_state`, `import_state`.
    State(StateError),
    /// Guest linear memory exhausted (e.g. `mm_input` returned `0`) without
    /// trapping the instance.
    OutOfMemory(String),
    /// The module or a message broke the interface.
    Abi(String),
    /// `restore`: the image was written by a build this runtime has not
    /// loaded ([`Runtime::load`] its guest module to drain it). Under the
    /// upgrade policy (docs/user-guide.md, "Upgrading: drain old builds"), a cell
    /// no loaded build can resume is treated like a crash.
    UnknownBuild(BuildId),
}

/// A snapshot build id: what `op::BUILD_ID` returns and what an image
/// carries in its bytes 10..42 (after the 8-byte magic and the 2-byte
/// format version).
pub type BuildId = [u8; 32];

fn hex(id: &BuildId) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(id.len() * 2);
    for byte in id {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Trap(m) => write!(f, "instance trapped: {m}"),
            Error::Compile(e) => f.write_str(&e.rendered),
            Error::Resume(e) => write!(f, "{e}"),
            Error::Py(e) => write!(f, "{}: {}", e.type_name, e.message),
            Error::Define(e) => write!(f, "{e}"),
            Error::Snapshot(e) => write!(f, "{e}"),
            Error::State(e) => write!(f, "{e}"),
            Error::OutOfMemory(m) => write!(f, "guest out of memory: {m}"),
            Error::Abi(m) => write!(f, "mm-wasm interface: {m}"),
            Error::UnknownBuild(id) => write!(
                f,
                "the snapshot was written by build {}, which this runtime has not loaded",
                hex(id)
            ),
        }
    }
}

impl std::error::Error for Error {}

/// A byte count as this platform's `usize`: past the address space is no
/// limit.
fn clamp(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn abi(e: impl std::fmt::Display) -> Error {
    Error::Abi(e.to_string())
}

/// Fills an entropy request from any session on this runtime.
pub type Entropy = Arc<dyn Fn(&mut [u8]) + Send + Sync>;

/// How the runtime configures wasmtime.
#[derive(Clone)]
#[non_exhaustive]
pub struct RuntimeConfig {
    /// Unix seconds for Python wall time, shared by all sessions. Defaults to
    /// [`SystemTime::now`]. Deadlines and park grace use a separate monotonic clock.
    pub wall_clock: Option<Arc<dyn Fn() -> f64 + Send + Sync>>,
    /// Fill every byte requested by Python. Defaults to a per-store
    /// [`RandomState`], not a cryptographically secure random source.
    pub entropy: Option<Entropy>,
    /// `Config::max_wasm_stack` (wasmtime's default, 512 KiB, is too small
    /// for some native recursion).
    pub max_wasm_stack: u64,
    /// The store's linear-memory ceiling: about 3 × the guest session's
    /// `Limits::memory` + 16 MiB (the memory bound, docs/spec.md §11; a
    /// guest past it aborts instead of raising `MemoryError`). The default,
    /// 784 MiB, fits the default 256 MiB session limit.
    pub memory_limit: u64,
    /// The epoch ticker's period. A requested park's grace needs as many
    /// ticks the guest runs through as the grace spans (rounded up), so it
    /// bounds a guest that does not park at the ticker's rate: a tick its
    /// thread does not run through is not counted, and a sleep that
    /// overshoots makes ticks come later. Near the scheduler's resolution
    /// (tens of µs) the overshoot dominates the period and the grace in
    /// guest time grows with it; zero spins the ticker and needs the
    /// grace's nanoseconds as ticks (about 3 × 10^8 at 256 MiB). Use
    /// milliseconds.
    pub epoch_tick: Duration,
    /// How long a requested park may take before the instance is
    /// interrupted (trap), plus [`RuntimeConfig::park_grace_per_mib`] for
    /// each MiB of the session's `Limits::memory`: this much wall time
    /// since the request, and as many epoch ticks the guest ran through
    /// (see [`RuntimeConfig::epoch_tick`]). Default 100 ms. Applied
    /// only during [`Session::start`] and [`Session::resume`], the calls
    /// that can park.
    pub park_grace: Duration,
    /// Grace added per MiB of the session's memory limit, because a
    /// garbage collection cannot park and its pause grows with the live
    /// heap: about 0.55 ms per live MiB of small containers on the guest
    /// \[M\]. Default 0.75 ms: 292 ms at the default 256 MiB limit.
    pub park_grace_per_mib: Duration,
    /// Longest single export call before the instance is interrupted;
    /// `None` (the default) is unlimited. An opt-in backstop: fuel slices
    /// and park requests stop cells without losing the instance.
    pub call_budget: Option<Duration>,
    /// Load `<module stem>.<key>.mmw.cwasm` instead of compiling the module
    /// at start; it is written on first use. The key is a SHA-256 of the
    /// module's bytes, wasmtime's version and configuration, so a changed
    /// module gets a new cache. The module's directory must be writable
    /// only by the host: a cache file is loaded as trusted native code.
    pub precompiled: bool,
    /// Fill each new instance's shadow stack with a pattern before its
    /// first call, so [`Session::stack_high_water`] can report the deepest
    /// stack use (tests; off by default). Needs a guest that exports
    /// `__stack_pointer`, as the shipped guest does.
    pub paint_stack: bool,
    /// Instances in wasmtime's pooling allocator, which keeps a slot's
    /// linear memory mapped after its session ends so the next session or
    /// restore reuses it, instead of mapping and faulting in fresh pages
    /// per instance. For hosts that swap many sessions per process
    /// (snapshot, then restore into a new instance): over 10 minutes at 64
    /// sessions, a 128-slot pool took 15 ms per swap instead of 144, at a
    /// peak RSS of 1.15 GB instead of 0.80 \[M\]. Size it near the most
    /// instances alive at once, counting a restore's new instance before
    /// the old one is dropped (two per swapping session): more than that
    /// fail to start or restore, and a much larger pool keeps more slots
    /// resident and costs more (1000 slots there: 37 ms per swap, 1.6 GB).
    /// Each slot reserves 4 GiB of address space, not memory. With every
    /// slot in use, `Runtime::session` and `Runtime::restore` fail with
    /// `Error::Trap` before any guest code runs: the image and every live
    /// session are unchanged, and the call can be retried once a session is
    /// dropped. Default `None`: wasmtime's on-demand allocator.
    pub pool_instances: Option<u32>,
    /// Bytes at the start of each pooled linear memory reset with `memset`
    /// and kept resident when its session ends; the rest is returned to the
    /// kernel. Without it a pooled slot's pages are faulted in again as on
    /// demand, at the same cost. Every slot used keeps this much resident,
    /// touched or not. Default 4 MiB; over a minute at 64 sessions, 2 MiB
    /// took 8.1 ms per swap and 8 MiB 4.2 ms at a peak RSS of 1.5 GB \[M\].
    pub pool_keep_resident: u64,
}

impl std::fmt::Debug for RuntimeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeConfig")
            .field("wall_clock", &self.wall_clock.is_some())
            .field("entropy", &self.entropy.is_some())
            .field("max_wasm_stack", &self.max_wasm_stack)
            .field("memory_limit", &self.memory_limit)
            .field("epoch_tick", &self.epoch_tick)
            .field("park_grace", &self.park_grace)
            .field("park_grace_per_mib", &self.park_grace_per_mib)
            .field("call_budget", &self.call_budget)
            .field("precompiled", &self.precompiled)
            .field("paint_stack", &self.paint_stack)
            .field("pool_instances", &self.pool_instances)
            .field("pool_keep_resident", &self.pool_keep_resident)
            .finish()
    }
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        RuntimeConfig {
            wall_clock: None,
            entropy: None,
            max_wasm_stack: 4 << 20,
            memory_limit: 784 << 20,
            epoch_tick: Duration::from_millis(10),
            park_grace: Duration::from_millis(100),
            park_grace_per_mib: Duration::from_micros(750),
            call_budget: None,
            precompiled: true,
            paint_stack: false,
            pool_instances: None,
            pool_keep_resident: 4 << 20,
        }
    }
}

/// Shared between a session and its [`ParkHandle`]s.
#[derive(Debug)]
struct ParkState {
    base: Instant,
    /// Nanoseconds since `base` (at least 1) when a park was requested, or 0.
    requested: AtomicU64,
}

impl ParkState {
    fn now(&self) -> u64 {
        u64::try_from(self.base.elapsed().as_nanos())
            .unwrap_or(u64::MAX)
            .max(1)
    }
}

/// Parks the session's running cell at its next safepoint, from any thread.
#[derive(Clone, Debug)]
pub struct ParkHandle(Arc<ParkState>);

impl ParkHandle {
    /// Requests the park (`ParkReason::Requested`); if the cell has not
    /// parked after the grace period, the instance is interrupted.
    pub fn request(&self) {
        let _ =
            self.0
                .requested
                .compare_exchange(0, self.0.now(), Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// A requested park's grace: `wall` nanoseconds of wall time since the
/// request (or the call's start, if later) and `ticks` epoch ticks the
/// guest ran through with the request pending, both reached before the
/// instance is interrupted.
#[derive(Clone, Copy, Debug)]
struct Grace {
    wall: u64,
    ticks: u64,
}

impl Grace {
    /// The grace `wall` in nanoseconds on a ticker of period `tick`: the
    /// ticks are `wall / tick` rounded up, at least one. A zero `tick`
    /// counts as 1 ns, so its ticks are the grace's nanoseconds.
    fn new(wall: u128, tick: u128) -> Self {
        let ticks = wall.div_ceil(tick.max(1)).max(1);
        Self {
            wall: u64::try_from(wall).unwrap_or(u64::MAX),
            ticks: u64::try_from(ticks).unwrap_or(u64::MAX),
        }
    }
}

impl RuntimeConfig {
    fn grace(&self, memory: u64) -> Grace {
        let wall = self.park_grace.as_nanos().saturating_add(
            self.park_grace_per_mib
                .as_nanos()
                .saturating_mul(u128::from(memory >> 20)),
        );
        Grace::new(wall, self.epoch_tick.as_nanos())
    }
}

/// One export call's clock for the park grace. The epoch callback runs at
/// the guest's first epoch check after the ticker moves, never inside a
/// host import, so a stretch the guest does not run (its thread preempted,
/// or one host import) counts as one tick however long it is; stretches
/// shorter than a tick (an output sink called in a loop) count one each
/// whenever they cross a tick. Wall time alone trapped a guest that was
/// about to park when its thread was held past the grace (`tests/parity.rs`).
#[derive(Clone, Copy, Debug, Default)]
struct ParkClock {
    /// When the current export call started, in `ParkState::base`
    /// nanoseconds.
    started: u64,
    /// Epoch callbacks in this call with a park request pending.
    ticks: u64,
}

impl ParkClock {
    /// A new export call at `now`: no ticks counted.
    fn start(&mut self, now: u64) {
        self.started = now;
        self.ticks = 0;
    }

    /// One epoch callback at `now`, with `asked` the time of the pending
    /// park request (`None` with none pending, or in a call that cannot
    /// park, which restarts the count). True when the grace has run out.
    fn tick(&mut self, now: u64, asked: Option<u64>, grace: Grace) -> bool {
        let Some(asked) = asked else {
            self.ticks = 0;
            return false;
        };
        self.ticks = self.ticks.saturating_add(1);
        self.ticks >= grace.ticks && now.saturating_sub(asked.max(self.started)) >= grace.wall
    }
}

/// Output in production order.
pub type Output = Box<dyn FnMut(Stream, &str) + Send>;

/// A store's host state.
pub struct Ctx {
    wasi: WasiP1Ctx,
    limits: StoreLimits,
    active: HostState,
    /// The current export call's start and its count of ticks toward a
    /// requested park's grace.
    clock: ParkClock,
    /// True only during the export call of a `start` or `resume`, the
    /// calls that can park: a park request pending during any other call
    /// (and the input and output transfers around those two) does not
    /// interrupt it.
    parkable: bool,
    /// Timestamp observed by `mm_host.park_poll` during the current `start`
    /// or `resume` call; cleared via CAS only when that call returns
    /// `Progress::Parked { reason: ParkReason::Requested }`.
    park_seen: u64,
    rng: (RandomState, u64),
    /// The bundle guest's custom sections, served to
    /// `mm_host.bundle_read` (empty for the default guest).
    bundle: Bundle,
}

/// The active session's host settings, selected before entering wasm.
struct HostState {
    park: ParkHandle,
    grace: Grace,
    output: Option<Output>,
    zones: Option<ZoneSource>,
    /// The last zone, so the guest's second call for larger data sees it again.
    zone_cache: Option<(String, Option<Vec<u8>>)>,
}

impl HostState {
    fn new(grace: Grace) -> Self {
        Self {
            park: ParkHandle(Arc::new(ParkState {
                base: Instant::now(),
                requested: AtomicU64::new(0),
            })),
            grace,
            output: None,
            zones: None,
            zone_cache: None,
        }
    }
}

/// The bundle guest's regions: its `mm.prelude` and `mm.stdlib` custom
/// sections, read once per loaded module; empty for the default guest,
/// which does not import `mm_host.bundle_read`.
type Bundle = Arc<[Vec<u8>; 2]>;

/// The bundle regions of the module at `wasm`. Only the custom sections it
/// names are read; the walk seeks past every other section.
fn bundle_of(wasm: &Path) -> std::io::Result<Bundle> {
    use std::io::{Read, Seek, SeekFrom};
    fn leb(f: &mut impl Read) -> std::io::Result<Option<u64>> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let mut b = [0u8];
            if f.read(&mut b)? == 0 {
                return Ok(None);
            }
            v |= u64::from(b[0] & 0x7f) << shift;
            if b[0] & 0x80 == 0 {
                return Ok(Some(v));
            }
            shift += 7;
            if shift > 63 {
                return Ok(None);
            }
        }
    }
    let mut f = std::io::BufReader::new(std::fs::File::open(wasm)?);
    let mut out: [Vec<u8>; 2] = Default::default();
    f.seek(SeekFrom::Start(8))?;
    loop {
        let mut id = [0u8];
        if f.read(&mut id)? == 0 {
            break;
        }
        let Some(size) = leb(&mut f)? else { break };
        let start = f.stream_position()?;
        if id[0] == 0
            && let Some(n) = leb(&mut f)?
            && n <= 64
        {
            let mut name = vec![0u8; usize::try_from(n).unwrap_or(0)];
            f.read_exact(&mut name)?;
            let region = [mm_wasm_abi::section::PRELUDE, mm_wasm_abi::section::STDLIB]
                .iter()
                .position(|s| s.as_bytes() == name.as_slice());
            if let Some(r) = region {
                let body = size.saturating_sub(f.stream_position()? - start);
                out[r] = vec![0u8; usize::try_from(body).unwrap_or(0)];
                f.read_exact(&mut out[r])?;
            }
        }
        f.seek(SeekFrom::Start(start.saturating_add(size)))?;
    }
    Ok(Arc::new(out))
}

/// The byte [`RuntimeConfig::paint_stack`] fills the shadow stack with.
const STACK_PAINT: u8 = 0xa5;

/// `len` bytes of guest memory at `ptr`, if in bounds.
fn guest(data: &[u8], ptr: u32, len: u32) -> Option<&[u8]> {
    data.get(ptr as usize..(ptr as usize).checked_add(len as usize)?)
}

// The imported clock is signed (`i64`) and `u64::MAX` clears a deadline.
const MAX_CLOCK_NS: u64 = i64::MAX.cast_unsigned();

fn deadline_ns(elapsed: Duration, after: Duration) -> u64 {
    u64::try_from(elapsed.as_nanos() + after.as_nanos())
        .unwrap_or(MAX_CLOCK_NS)
        .min(MAX_CLOCK_NS)
}

fn transfer_len(payload: usize, overhead: usize) -> Result<u32, Error> {
    payload
        .checked_add(overhead)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| abi("input length does not fit a u32"))
}

/// One loaded guest module.
struct Guest {
    load_time: Duration,
    pre: InstancePre<Ctx>,
    build_id: BuildId,
    bundle: Bundle,
}

/// The wasmtime engine and the loaded guest modules, keyed by build id;
/// shared by all sessions. New sessions run on the current (last loaded)
/// module; [`Runtime::restore`] picks the module whose build wrote the
/// image, so a host that upgrades keeps the old module loaded until the
/// old build's parked snapshots have drained (docs/user-guide.md, "Upgrading:
/// drain old builds").
pub struct Runtime {
    engine: Engine,
    /// Loaded guests, the current one last.
    guests: Mutex<Vec<Arc<Guest>>>,
    config: RuntimeConfig,
    ticker_stop: Arc<AtomicBool>,
    /// Initial module load time. For hot loads see [`Runtime::current_load_time`].
    pub load_time: Duration,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.ticker_stop.store(true, Ordering::Relaxed);
    }
}

fn link_sources(l: &mut Linker<Ctx>, config: &RuntimeConfig) -> Result<(), Error> {
    let m = mm_wasm_abi::IMPORT_MODULE;
    l.func_wrap(m, import::NOW_NS, |c: Caller<'_, Ctx>, _s: u32| -> i64 {
        deadline_ns(c.data().active.park.0.base.elapsed(), Duration::ZERO).cast_signed()
    })
    .map_err(abi)?;
    l.func_wrap(
        m,
        import::PARK_POLL,
        |mut c: Caller<'_, Ctx>, _s: u32| -> u32 {
            let ts = c.data().active.park.0.requested.load(Ordering::SeqCst);
            if ts != 0 {
                c.data_mut().park_seen = ts;
                1
            } else {
                0
            }
        },
    )
    .map_err(abi)?;
    let wall_clock = config.wall_clock.clone();
    let entropy = config.entropy.clone();
    l.func_wrap(
        m,
        import::WALL_CLOCK,
        move |_: Caller<'_, Ctx>, _s: u32| -> f64 {
            if let Some(clock) = &wall_clock {
                return clock();
            }
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64())
        },
    )
    .map_err(abi)?;
    l.func_wrap(
        m,
        import::ENTROPY,
        move |mut c: Caller<'_, Ctx>, _s: u32, ptr: u32, len: u32| {
            let Some(mem) = c
                .get_export("memory")
                .and_then(wasmtime::Extern::into_memory)
            else {
                return;
            };
            let (data, ctx) = mem.data_and_store_mut(&mut c);
            let Some(buf) = data.get_mut(ptr as usize..(ptr as usize).saturating_add(len as usize))
            else {
                return;
            };
            if let Some(fill) = &entropy {
                fill(buf);
                return;
            }
            for chunk in buf.chunks_mut(8) {
                ctx.rng.1 += 1;
                let mut h = ctx.rng.0.build_hasher();
                h.write_u64(ctx.rng.1);
                chunk.copy_from_slice(&h.finish().to_le_bytes()[..chunk.len()]);
            }
        },
    )
    .map_err(abi)?;
    Ok(())
}

fn linker(engine: &Engine, config: &RuntimeConfig) -> Result<Linker<Ctx>, Error> {
    let mut l: Linker<Ctx> = Linker::new(engine);
    // wasm32-wasip1 guests import WASI for std's start-up. A default context
    // grants no files, environment or stdio (it still has clocks and
    // randomness, which the guest replaces with `mm_host` imports).
    wasmtime_wasi::p1::add_to_linker_sync(&mut l, |c: &mut Ctx| &mut c.wasi).map_err(abi)?;
    let m = mm_wasm_abi::IMPORT_MODULE;
    link_sources(&mut l, config)?;
    l.func_wrap(
        m,
        import::BUNDLE_READ,
        |mut c: Caller<'_, Ctx>, region: u32, offset: u32, ptr: u32, len: u32| -> u32 {
            let Some(mem) = c
                .get_export("memory")
                .and_then(wasmtime::Extern::into_memory)
            else {
                return 0;
            };
            let (data, ctx) = mem.data_and_store_mut(&mut c);
            let src = ctx
                .bundle
                .get(region as usize)
                .and_then(|r| r.get(offset as usize..(offset as usize).checked_add(len as usize)?));
            let dst = data.get_mut(ptr as usize..(ptr as usize).saturating_add(len as usize));
            match (src, dst) {
                (Some(s), Some(d)) => {
                    d.copy_from_slice(s);
                    1
                }
                _ => 0,
            }
        },
    )
    .map_err(abi)?;
    l.func_wrap(
        m,
        import::OUTPUT,
        |mut c: Caller<'_, Ctx>, _s: u32, stream: u32, ptr: u32, len: u32| {
            let Some(mem) = c
                .get_export("memory")
                .and_then(wasmtime::Extern::into_memory)
            else {
                return;
            };
            let (data, ctx) = mem.data_and_store_mut(&mut c);
            let text = data
                .get(ptr as usize..(ptr as usize).saturating_add(len as usize))
                .and_then(|b| std::str::from_utf8(b).ok());
            if let (Some(text), Some(out)) = (text, ctx.active.output.as_mut()) {
                out(
                    if stream == 1 {
                        Stream::Stderr
                    } else {
                        Stream::Stdout
                    },
                    text,
                );
            }
        },
    )
    .map_err(abi)?;
    l.func_wrap(
        m,
        import::ZONE,
        |mut c: Caller<'_, Ctx>, _s: u32, key: u32, key_len: u32, buf: u32, cap: u32| -> i64 {
            let Some(mem) = c
                .get_export("memory")
                .and_then(wasmtime::Extern::into_memory)
            else {
                return -1;
            };
            let (data, ctx) = mem.data_and_store_mut(&mut c);
            let Some(key) = guest(data, key, key_len).and_then(|k| std::str::from_utf8(k).ok())
            else {
                return -1;
            };
            let cached = ctx.active.zone_cache.as_ref().filter(|(k, _)| k == key);
            let tzif = if let Some((_, tzif)) = cached {
                tzif.clone()
            } else {
                let tzif = ctx.active.zones.as_mut().and_then(|source| source(key));
                ctx.active.zone_cache = Some((key.to_owned(), tzif.clone()));
                tzif
            };
            let Some(tzif) = tzif else {
                return -1;
            };
            if tzif.len() <= cap as usize {
                let Some(out) = data.get_mut(buf as usize..buf as usize + tzif.len()) else {
                    return -1;
                };
                out.copy_from_slice(&tzif);
            }
            i64::try_from(tzif.len()).unwrap_or(-1)
        },
    )
    .map_err(abi)?;
    Ok(l)
}

impl Runtime {
    /// A runtime with the guest module at `wasm` (either target) as its
    /// current module.
    ///
    /// # Errors
    ///
    /// Fails if the engine cannot be configured or the initial guest cannot load.
    pub fn new(wasm: &Path, config: RuntimeConfig) -> Result<Runtime, Error> {
        let mut c = Config::new();
        c.epoch_interruption(true);
        let stack = clamp(config.max_wasm_stack);
        c.max_wasm_stack(stack);
        // Validated against max_wasm_stack even though calls are sync.
        c.async_stack_size(stack.saturating_add(1 << 20));
        if let Some(n) = config.pool_instances {
            let mut p = PoolingAllocationConfig::new();
            let keep = clamp(config.pool_keep_resident);
            p.total_core_instances(n)
                .total_memories(n)
                .total_tables(n)
                .max_memory_size(clamp(config.memory_limit.min(4 << 30)))
                .linear_memory_keep_resident(keep)
                .table_keep_resident(keep);
            c.allocation_strategy(InstanceAllocationStrategy::Pooling(p));
        }
        let engine = Engine::new(&c).map_err(abi)?;
        let ticker_stop = Arc::new(AtomicBool::new(false));
        {
            let (engine, stop, tick) =
                (engine.clone(), Arc::clone(&ticker_stop), config.epoch_tick);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(tick);
                    engine.increment_epoch();
                }
            });
        }
        let mut runtime = Runtime {
            engine,
            guests: Mutex::default(),
            config,
            ticker_stop,
            load_time: Duration::ZERO,
        };
        runtime.load_time = runtime.load_guest(wasm)?.load_time;
        Ok(runtime)
    }

    /// Loads the guest module at `wasm` (each module path has its own
    /// precompiled `.cwasm`) and makes it current: new sessions run on it.
    /// Modules loaded earlier stay loaded for [`Runtime::restore`]. Returns
    /// its build id; loading a build that is already loaded replaces that
    /// module.
    ///
    /// # Errors
    ///
    /// Fails on I/O, compilation, linking or guest validation errors.
    /// A failed load leaves the current build unchanged.
    pub fn load(&self, wasm: &Path) -> Result<BuildId, Error> {
        Ok(self.load_guest(wasm)?.build_id)
    }

    // Only publication and lookup hold the lock. An in-flight restore keeps
    // its module alive even if another thread unloads that build.
    fn guests(&self) -> MutexGuard<'_, Vec<Arc<Guest>>> {
        self.guests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn load_guest(&self, wasm: &Path) -> Result<Arc<Guest>, Error> {
        let (pre, load_time) = self.compile(wasm)?;
        // The bundle guest's bytecode, read once; a bundle guest without
        // both sections is refused here, not at its first import.
        let needs_bundle = pre
            .module()
            .imports()
            .any(|i| i.module() == mm_wasm_abi::IMPORT_MODULE && i.name() == import::BUNDLE_READ);
        let bundle = if needs_bundle {
            let b = bundle_of(wasm).map_err(abi)?;
            if b.iter().any(Vec::is_empty) {
                return Err(abi(format!(
                    "the module imports {}.{} but lacks its {} or {} section",
                    mm_wasm_abi::IMPORT_MODULE,
                    import::BUNDLE_READ,
                    mm_wasm_abi::section::PRELUDE,
                    mm_wasm_abi::section::STDLIB
                )));
            }
            b
        } else {
            Bundle::default()
        };
        // No session: only the build id is read.
        let id = self.instance(&pre, &bundle, 0)?.build_id()?;
        let build_id: BuildId = id
            .try_into()
            .map_err(|_| abi("OP_BUILD_ID is not 32 bytes"))?;
        let guest = Arc::new(Guest {
            load_time,
            pre,
            build_id,
            bundle,
        });
        let mut guests = self.guests();
        guests.retain(|g| g.build_id != build_id);
        guests.push(Arc::clone(&guest));
        Ok(guest)
    }

    /// Unloads build `id` once its snapshots have drained. The current
    /// build stays (load another first); returns whether `id` was unloaded.
    pub fn unload(&self, id: &BuildId) -> bool {
        let mut guests = self.guests();
        if guests.last().is_some_and(|g| g.build_id == *id) {
            return false;
        }
        let before = guests.len();
        guests.retain(|g| g.build_id != *id);
        guests.len() < before
    }

    /// Compile or deserialize time of the current module.
    #[must_use]
    pub fn current_load_time(&self) -> Duration {
        self.guests().last().map_or(Duration::ZERO, |g| g.load_time)
    }

    /// The build new sessions run on.
    #[must_use]
    pub fn current_build(&self) -> BuildId {
        self.guests().last().map_or([0; 32], |g| g.build_id)
    }

    /// Every loaded build, the current one last.
    #[must_use]
    pub fn builds(&self) -> Vec<BuildId> {
        self.guests().iter().map(|g| g.build_id).collect()
    }

    fn current(&self) -> Result<Arc<Guest>, Error> {
        self.guests()
            .last()
            .cloned()
            .ok_or_else(|| abi("no module loaded"))
    }

    fn compile(&self, wasm: &Path) -> Result<(InstancePre<Ctx>, Duration), Error> {
        let engine = &self.engine;
        let start = Instant::now();
        let module = if self.config.precompiled {
            // The cache is keyed on content: SHA-256 over the module's
            // bytes and `precompile_compatibility_hash` (target, compiler
            // flags, tunables, features and wasmtime's version). The key
            // names the file. The module is hashed in chunks and read whole
            // only to compile it: a 2.4 MB read on every load stayed
            // resident under allocators that keep freed memory (macOS's),
            // about +2.4 MiB per runtime [M].
            struct Sha(Sha256);
            impl Hasher for Sha {
                fn write(&mut self, b: &[u8]) {
                    self.0.update(b);
                }
                fn finish(&self) -> u64 {
                    0
                }
            }
            let mut sha = Sha(Sha256::new());
            {
                use std::io::Read;
                let mut file = std::fs::File::open(wasm).map_err(abi)?;
                let len = file.metadata().map_err(abi)?.len();
                sha.0.update(len.to_le_bytes());
                let (mut buf, mut read) = (vec![0u8; 64 << 10], 0u64);
                loop {
                    let n = file.read(&mut buf).map_err(abi)?;
                    if n == 0 {
                        break;
                    }
                    sha.0.update(&buf[..n]);
                    read += n as u64;
                }
                if read != len {
                    return Err(abi("the module changed while it was hashed"));
                }
            }
            std::hash::Hash::hash(&engine.precompile_compatibility_hash(), &mut sha);
            let key: [u8; 32] = sha.0.finalize().into();
            let hex = hex(&key);
            let cwasm = wasm.with_extension(format!("{hex}.mmw.cwasm"));
            // Loaded from the file, not from bytes: wasmtime then maps the
            // file and builds each instance's linear memory copy-on-write
            // from it. From bytes, macOS has no copy-on-write source (no
            // memfd), so every instance copied the 600 KB data segment
            // eagerly (+470 KiB idle RSS per instance [M]).
            // SAFETY: trust model: the cache directory (the module's) must be
            // writable only by this host, so every `.cwasm` there is what
            // `precompile_module` wrote, and files are replaced only by
            // rename, never modified in place (the mapping stays valid). The
            // key in the name (module content, wasmtime version and
            // configuration) guards against a stale or mismatched cache, not
            // a hostile writer: native code from a writer to that directory
            // is not verified and is trusted. wasmtime checks its own
            // version and configuration again in the file.
            #[allow(unsafe_code, reason = "loads the precompiled module this host wrote")]
            let load = |p: &Path| unsafe { Module::deserialize_file(engine, p) };
            let start = Instant::now();
            // A missing or unreadable cache is compiled again.
            let m = if let Ok(m) = load(&cwasm) {
                m
            } else {
                static TMP: AtomicU64 = AtomicU64::new(0);
                let bytes = std::fs::read(wasm).map_err(abi)?;
                let compiled = engine.precompile_module(&bytes).map_err(abi)?;
                // Written beside it and renamed, so a concurrent loader
                // never reads a partial file.
                let n = TMP.fetch_add(1, Ordering::Relaxed);
                let tmp = cwasm.with_extension(format!("{}.{n}.tmp", std::process::id()));
                std::fs::write(&tmp, &compiled).map_err(abi)?;
                std::fs::rename(&tmp, &cwasm).map_err(abi)?;
                load(&cwasm).map_err(abi)?
            };
            (m, start.elapsed())
        } else {
            (
                Module::from_file(engine, wasm).map_err(abi)?,
                start.elapsed(),
            )
        };
        let (module, load_time) = module;
        for name in export::REQUIRED {
            if module.get_export(name).is_none() {
                return Err(abi(format!(
                    "the module lacks export {name}: not an mm-wasm v{ABI_VERSION} guest"
                )));
            }
        }
        let pre = linker(engine, &self.config)?
            .instantiate_pre(&module)
            .map_err(abi)?;
        Ok((pre, load_time))
    }

    /// A new session in a new instance of the current module.
    ///
    /// # Errors
    ///
    /// Fails if the instance cannot start or the guest rejects the settings.
    pub fn session(&self, options: &SessionOptions) -> Result<Session, Error> {
        let g = self.current()?;
        let mut s = self.instance(&g.pre, &g.bundle, options.limits.memory)?;
        let mut input = Vec::new();
        put_options(&mut input, options);
        s.write(&input)?;
        let id = s.op_i32(op::SESSION_NEW, 0, 0, 0)?;
        let id = s.created(id, false)?;
        Ok(s.into_session(id))
    }

    /// A session restored from `image` in a new instance of the module
    /// whose build wrote it ([`image_build_id`]); [`Error::UnknownBuild`]
    /// when that build is not loaded. The limits and host-side settings of
    /// `options` apply; the text limit, the last expression's value and
    /// host-call conversion come from the image.
    ///
    /// # Errors
    ///
    /// Fails if the image cannot be restored under the supplied limits.
    pub fn restore(&self, image: &[u8], options: &SessionOptions) -> Result<Session, Error> {
        let guest = match image_build_id(image) {
            Some(id) => self
                .guests()
                .iter()
                .find(|g| g.build_id == id)
                .cloned()
                .ok_or(Error::UnknownBuild(id))?,
            // Not an image: the current module reports it as corrupt.
            None => self.current()?,
        };
        let mut s = self.instance(&guest.pre, &guest.bundle, options.limits.memory)?;
        let id = s.restore(image, options)?;
        Ok(s.into_session(id))
    }

    /// A new instance for a session whose memory limit is `memory` bytes.
    fn instance(
        &self,
        pre: &InstancePre<Ctx>,
        bundle: &Bundle,
        memory: u64,
    ) -> Result<Instance, Error> {
        let ctx = Ctx {
            wasi: WasiCtxBuilder::new().build_p1(),
            limits: StoreLimitsBuilder::new()
                .memory_size(clamp(self.config.memory_limit))
                .instances(1)
                .build(),
            active: HostState::new(self.config.grace(memory)),
            clock: ParkClock::default(),
            parkable: false,
            park_seen: 0,
            rng: (RandomState::new(), 0),
            bundle: Arc::clone(bundle),
        };
        let mut store = Store::new(&self.engine, ctx);
        store.limiter(|c| &mut c.limits);
        store.set_epoch_deadline(1);
        let budget = self
            .config
            .call_budget
            .map(|b| u64::try_from(b.as_nanos()).unwrap_or(u64::MAX));
        // Checked at the guest's first epoch check after each tick: trap
        // only for a park that did not happen within the grace period
        // (`ParkClock::tick`), or a call past its budget (wall time).
        store.epoch_deadline_callback(move |mut state| {
            let c = state.data_mut();
            let now = c.active.park.0.now();
            let asked = c.active.park.0.requested.load(Ordering::SeqCst);
            let pending = (c.parkable && asked != 0).then_some(asked);
            if c.clock.tick(now, pending, c.active.grace)
                || budget.is_some_and(|b| now.saturating_sub(c.clock.started) >= b)
            {
                Ok(UpdateDeadline::Interrupt)
            } else {
                Ok(UpdateDeadline::Continue(1))
            }
        });
        let instance = pre
            .instantiate(&mut store)
            .map_err(|e| Error::Trap(format!("{e:#}")))?;
        // The stack grows down from its top toward address 0.
        let stack_top = instance
            .get_global(&mut store, "__stack_pointer")
            .and_then(|g| g.get(&mut store).i32())
            .and_then(|top| usize::try_from(top).ok())
            .filter(|_| self.config.paint_stack);
        if let (Some(top), Some(m)) = (stack_top, instance.get_memory(&mut store, "memory"))
            && let Some(stack) = m.data_mut(&mut store).get_mut(..top)
        {
            stack.fill(STACK_PAINT);
        }
        if let Ok(init) = instance.get_typed_func::<(), ()>(&mut store, "_initialize") {
            init.call(&mut store, ())
                .map_err(|e| Error::Trap(format!("{e:#}")))?;
        }
        macro_rules! f {
            ($name:expr) => {
                instance
                    .get_typed_func(&mut store, $name)
                    .map_err(|e| abi(format!("{}: {e}", $name)))?
            };
        }
        let version: TypedFunc<(), u32> = f!(export::ABI_VERSION);
        let got = version
            .call(&mut store, ())
            .map_err(|e| Error::Trap(format!("{e:#}")))?;
        if got != ABI_VERSION {
            return Err(abi(format!(
                "guest speaks mm-wasm {got}, this host {ABI_VERSION}"
            )));
        }
        let f = Funcs {
            input: f!(export::INPUT),
            call: f!(export::CALL),
        };
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| abi("no memory export"))?;
        Ok(Instance {
            store,
            f,
            memory,
            config: self.config.clone(),
            dead: Arc::new(OnceLock::new()),
            stack_top,
        })
    }
}

struct Funcs {
    input: TypedFunc<u32, u32>,
    call: TypedFunc<(u32, u32, u64, u64), u64>,
}

struct Instance {
    store: Store<Ctx>,
    f: Funcs,
    memory: Memory,
    config: RuntimeConfig,
    dead: Arc<OnceLock<String>>,
    /// The shadow stack's top, when it was painted.
    stack_top: Option<usize>,
}

/// Minimum byte length for automatic inbound `OP_RESERVE_STR`/`OP_RESERVE_BYTES`.
const RESERVE_THRESHOLD: usize = 4096;

impl Instance {
    fn restore(&mut self, image: &[u8], options: &SessionOptions) -> Result<u32, Error> {
        let mut input = Vec::new();
        put_options(&mut input, options);
        transfer_len(image.len(), input.len())?;
        input.extend_from_slice(image);
        self.write(&input)?;
        let id = self.op_i32(op::SESSION_RESTORE, 0, 0, 0)?;
        self.created(id, true)
    }

    fn call<T>(
        &mut self,
        f: impl FnOnce(&mut Instance) -> wasmtime::Result<T>,
    ) -> Result<T, Error> {
        if let Some(d) = self.dead.get() {
            return Err(Error::Trap(d.clone()));
        }
        let now = self.store.data().active.park.0.now();
        self.store.data_mut().clock.start(now);
        f(self).map_err(|e| {
            let message = match e.downcast_ref::<wasmtime::Trap>() {
                Some(trap) => trap.to_string(),
                None => format!("{e:#}"),
            };
            let _ = self.dead.set(message.clone());
            Error::Trap(message)
        })
    }

    fn op(&mut self, op_code: u32, id: u32, a: u64, b: u64) -> Result<u64, Error> {
        self.call(|s| s.f.call.call(&mut s.store, (op_code, id, a, b)))
    }

    #[allow(clippy::cast_possible_truncation, reason = "u32 status/event codes")]
    fn op_u32(&mut self, op_code: u32, id: u32, a: u64, b: u64) -> Result<u32, Error> {
        Ok(self.op(op_code, id, a, b)? as u32)
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "i32 session/template ids sign-extended to u64"
    )]
    fn op_i32(&mut self, op_code: u32, id: u32, a: u64, b: u64) -> Result<i32, Error> {
        Ok(self.op(op_code, id, a, b)?.cast_signed() as i32)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let len = transfer_len(bytes.len(), 0)?;
        let at = self.call(|s| s.f.input.call(&mut s.store, len))?;
        if at == 0 {
            let msg = self
                .read()
                .ok()
                .and_then(|o| Reader::new(&o).string().ok())
                .unwrap_or_else(|| "MemoryError".to_owned());
            return Err(Error::OutOfMemory(msg));
        }
        if bytes.is_empty() {
            return Ok(());
        }
        self.memory
            .write(&mut self.store, at as usize, bytes)
            .map_err(abi)
    }

    /// Calls `op::START` or `op::RESUME` of session `id`, with a
    /// pending park request counted toward its grace (`Ctx::parkable`):
    /// the cell it runs parks at its next park check. No other call can
    /// park, so none counts a request. Clears the observed park request
    /// via CAS only when the cell actually returns `Parked { Requested }`.
    fn parkable(&mut self, op_code: u32, id: u32) -> Result<Progress, Error> {
        self.store.data_mut().parkable = true;
        self.store.data_mut().park_seen = 0;
        let code = self.op_u32(op_code, id, 0, 0);
        self.store.data_mut().parkable = false;
        let progress = self.progress(code?)?;
        if matches!(
            progress,
            Progress::Parked {
                reason: ParkReason::Requested
            }
        ) {
            let seen = self.store.data().park_seen;
            if seen != 0 {
                let _ = self.store.data().active.park.0.requested.compare_exchange(
                    seen,
                    0,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
            }
        }
        Ok(progress)
    }

    fn output_span(&mut self) -> Result<(usize, usize), Error> {
        let packed = self.op(op::OUTPUT, 0, 0, 0)?;
        Ok(((packed >> 32) as usize, (packed & 0xffff_ffff) as usize))
    }

    fn read(&mut self) -> Result<Vec<u8>, Error> {
        let (at, len) = self.output_span()?;
        self.memory
            .data(&self.store)
            .get(at..at.saturating_add(len))
            .map(<[u8]>::to_vec)
            .ok_or_else(|| abi("output out of bounds"))
    }

    fn created(&mut self, id: i32, restore: bool) -> Result<u32, Error> {
        if id >= 0 {
            return Ok(id.cast_unsigned());
        }
        let out = self.read()?;
        let r = &mut Reader::new(&out);
        Err(match (id, restore) {
            (-1, false) => Error::Py(get_exception(r).map_err(|e| abi(e.0))?),
            (-1, true) => Error::Snapshot(get_snapshot_error(r).map_err(|e| abi(e.0))?),
            _ => Error::Abi(r.string().unwrap_or_default()),
        })
    }

    fn failure(&mut self, code: u32) -> Error {
        let out = match self.read() {
            Ok(out) => out,
            Err(e) => return e,
        };
        let r = &mut Reader::new(&out);
        let decoded = match code {
            status::PY_ERROR => get_exception(r).map(Error::Py),
            status::SNAPSHOT_ERROR => get_snapshot_error(r).map(Error::Snapshot),
            status::DEFINE_ERROR => get_define_error(r).map(Error::Define),
            status::STATE_ERROR => get_state_error(r).map(Error::State),
            status::OUT_OF_MEMORY => r.string().map(Error::OutOfMemory),
            _ => r.string().map(Error::Abi),
        };
        decoded.unwrap_or_else(|e| abi(e.0))
    }

    fn check_status(&mut self, code: u32) -> Result<(), Error> {
        if code == status::OK {
            Ok(())
        } else {
            Err(self.failure(code))
        }
    }

    fn progress(&mut self, code: u32) -> Result<Progress, Error> {
        let (at, len) = self.output_span()?;
        let mem = self.memory.data(&self.store);
        let out = mem
            .get(at..at.saturating_add(len))
            .ok_or_else(|| abi("output out of bounds"))?;
        let r = &mut Reader::new(out);
        match code {
            event::COMPILE_ERROR => {
                Err(Error::Compile(get_compile_error(r).map_err(|e| abi(e.0))?))
            }
            event::RESUME_ERROR => Err(Error::Resume(get_resume_error(r).map_err(|e| abi(e.0))?)),
            event::OUT_OF_MEMORY => Err(Error::OutOfMemory(r.string().unwrap_or_default())),
            event::BAD_REQUEST => Err(Error::Abi(r.string().unwrap_or_default())),
            _ => get_progress_with_mem(code, r, mem).map_err(|e| abi(e.0)),
        }
    }

    fn build_id(&mut self) -> Result<Vec<u8>, Error> {
        let code = self.op_u32(op::BUILD_ID, 0, 0, 0)?;
        self.check_status(code)?;
        self.read()
    }

    /// Reserves a `str` or `bytes` block in session `id` and writes `bytes`
    /// directly into guest memory. Returns `Ok(Some(handle))` on success,
    /// `Ok(None)` if the guest refused due to session limits (caller may fall
    /// back to inline encoding so Python catches `MemoryError`), or `Err` on
    /// trap/ABI failure. Sets `*used_reserve = true` immediately upon a
    /// non-`u64::MAX` guest reply so cleanup runs even if writing memory fails.
    fn try_reserve_write(
        &mut self,
        id: u32,
        bytes: &[u8],
        is_str: bool,
        used_reserve: &mut bool,
    ) -> Result<Option<u32>, Error> {
        let Ok(len) = u32::try_from(bytes.len()) else {
            return Ok(None);
        };
        let op_code = if is_str {
            op::RESERVE_STR
        } else {
            op::RESERVE_BYTES
        };
        let packed = self.op(op_code, id, u64::from(len), 0)?;
        if packed == u64::MAX {
            return Ok(None);
        }
        *used_reserve = true;
        let handle = (packed >> 32) as u32;
        let ptr = (packed & 0xffff_ffff) as usize;
        if !bytes.is_empty() {
            self.memory
                .write(&mut self.store, ptr, bytes)
                .map_err(abi)?;
        }
        Ok(Some(handle))
    }

    /// Reserves a `str` or `bytes` block explicitly, returning `(handle, ptr)`
    /// or decoding the guest error payload on failure.
    fn reserve_write_at(
        &mut self,
        id: u32,
        bytes: &[u8],
        is_str: bool,
    ) -> Result<(u32, u32), Error> {
        let len = transfer_len(bytes.len(), 0)?;
        let op_code = if is_str {
            op::RESERVE_STR
        } else {
            op::RESERVE_BYTES
        };
        let packed = self.op(op_code, id, u64::from(len), 0)?;
        if packed == u64::MAX {
            let out = self.read()?;
            let r = &mut Reader::new(&out);
            let st = u32::from(r.u8().map_err(|e| abi(e.0))?);
            let err = match st {
                status::PY_ERROR => get_exception(r).map(Error::Py),
                status::OUT_OF_MEMORY => r.string().map(Error::OutOfMemory),
                _ => r.string().map(Error::Abi),
            };
            return Err(err.unwrap_or_else(|e| abi(e.0)));
        }
        let handle = (packed >> 32) as u32;
        let ptr = (packed & 0xffff_ffff) as u32;
        if !bytes.is_empty() {
            self.memory
                .write(&mut self.store, ptr as usize, bytes)
                .map_err(abi)?;
        }
        Ok((handle, ptr))
    }

    /// Encodes `v` into `out`, automatically using `OP_RESERVE_STR` /
    /// `OP_RESERVE_BYTES` for strings/bytes `>= RESERVE_THRESHOLD`. Returns
    /// `Ok(false)` if any reserve call was refused (caller falls back to inline).
    fn encode_value_with_reserve(
        &mut self,
        id: u32,
        v: &HostValue,
        out: &mut Vec<u8>,
        used_reserve: &mut bool,
        depth: u32,
    ) -> Result<bool, Error> {
        if depth >= 64 {
            return Ok(false);
        }
        match v {
            HostValue::Str(s) if s.len() >= RESERVE_THRESHOLD => {
                let Some(h) = self.try_reserve_write(id, s.as_bytes(), true, used_reserve)? else {
                    return Ok(false);
                };
                put_reserved_handle(out, h);
                Ok(true)
            }
            HostValue::Bytes(b) if b.len() >= RESERVE_THRESHOLD => {
                let Some(h) = self.try_reserve_write(id, b, false, used_reserve)? else {
                    return Ok(false);
                };
                put_reserved_handle(out, h);
                Ok(true)
            }
            HostValue::List(items) | HostValue::Tuple(items) => {
                put_u8(
                    out,
                    if matches!(v, HostValue::Tuple(_)) {
                        value_tag::TUPLE
                    } else {
                        value_tag::LIST
                    },
                );
                put_len(out, items.len());
                for item in items {
                    if !self.encode_value_with_reserve(id, item, out, used_reserve, depth + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            HostValue::Dict(fields) => {
                put_u8(out, value_tag::DICT);
                put_len(out, fields.len());
                for (k, val) in fields {
                    put_str(out, k);
                    if !self.encode_value_with_reserve(id, val, out, used_reserve, depth + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            HostValue::Record { name, fields } => {
                put_u8(out, value_tag::RECORD);
                put_str(out, name);
                put_len(out, fields.len());
                for (k, val) in fields {
                    put_str(out, k);
                    if !self.encode_value_with_reserve(id, val, out, used_reserve, depth + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            HostValue::Object { class, fields } => {
                put_u8(out, value_tag::OBJECT);
                put_str(out, class);
                put_len(out, fields.len());
                for (k, val) in fields {
                    put_str(out, k);
                    if !self.encode_value_with_reserve(id, val, out, used_reserve, depth + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            _ => {
                put_value(out, v);
                Ok(true)
            }
        }
    }

    fn encode_error_with_reserve(
        &mut self,
        id: u32,
        error: &HostError,
        out: &mut Vec<u8>,
        used_reserve: &mut bool,
    ) -> Result<bool, Error> {
        put_str(out, error.kind.name());
        put_str(out, &error.message);
        put_bool(out, error.data.is_some());
        if let Some(data) = &error.data
            && !self.encode_value_with_reserve(id, data, out, used_reserve, 0)?
        {
            return Ok(false);
        }
        put_opt_str(out, error.class.as_deref());
        Ok(true)
    }

    fn encode_resume_with_reserve(
        &mut self,
        id: u32,
        resume: &Resume,
        out: &mut Vec<u8>,
        used_reserve: &mut bool,
    ) -> Result<(), Error> {
        let ok = match resume {
            Resume::Value(v) => {
                put_u8(out, 1);
                self.encode_value_with_reserve(id, v, out, used_reserve, 0)?
            }
            Resume::Error(e) => {
                put_u8(out, 2);
                self.encode_error_with_reserve(id, e, out, used_reserve)?
            }
            Resume::Batch(items) => {
                put_u8(out, 4);
                put_len(out, items.len());
                let mut all_ok = true;
                for (call, res) in items {
                    put_u64(out, *call);
                    put_bool(out, res.is_err());
                    all_ok = match res {
                        Ok(v) => self.encode_value_with_reserve(id, v, out, used_reserve, 0)?,
                        Err(e) => self.encode_error_with_reserve(id, e, out, used_reserve)?,
                    };
                    if !all_ok {
                        break;
                    }
                }
                all_ok
            }
            _ => {
                put_resume(out, resume);
                true
            }
        };
        if !ok {
            if *used_reserve {
                let _ = self.op_u32(op::RELEASE_RESERVED, id, 0, 0);
                *used_reserve = false;
            }
            out.clear();
            put_resume(out, resume);
        }
        Ok(())
    }

    fn into_session(mut self, id: u32) -> Session {
        let grace = self.store.data().active.grace;
        let host = std::mem::replace(&mut self.store.data_mut().active, HostState::new(grace));
        let shared = Arc::new(Shared {
            dead: Arc::clone(&self.dead),
            instance: Mutex::new(self),
            dropped: Mutex::new(Vec::new()),
        });
        Session { shared, id, host }
    }
}

struct Shared {
    instance: Mutex<Instance>,
    dead: Arc<OnceLock<String>>,
    dropped: Mutex<Vec<Dropped>>,
}

enum Dropped {
    Session(u32),
    Template(u32),
}

impl Shared {
    fn lock(&self) -> Result<MutexGuard<'_, Instance>, Error> {
        match self.instance.try_lock() {
            Ok(mut inst) => {
                self.collect(&mut inst);
                Ok(inst)
            }
            Err(TryLockError::WouldBlock) => Err(abi("the instance is already running")),
            Err(TryLockError::Poisoned(_)) => Err(Error::Trap("host callback panicked".into())),
        }
    }

    fn collect(&self, inst: &mut Instance) {
        let mut dropped = self
            .dropped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for handle in dropped.drain(..) {
            let _ = match handle {
                Dropped::Session(id) => inst.op_u32(op::SESSION_DROP, id, 0, 0),
                Dropped::Template(id) => inst.op_u32(op::TEMPLATE_DROP, id, 0, 0),
            };
        }
    }

    fn release(&self, handle: Dropped) {
        // A host callback may drop another handle of the active instance.
        self.dropped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(handle);
        if let Ok(mut inst) = self.instance.try_lock() {
            self.collect(&mut inst);
        }
    }
}

/// A saved idle session. It and the sessions it instantiates share an instance
/// and its traps. Dropping it releases the saved state, not those sessions.
pub struct SessionTemplate {
    shared: Arc<Shared>,
    id: u32,
    grace: Grace,
}

impl SessionTemplate {
    /// Captures the session's state between cells (otherwise `SnapshotError::Busy`).
    ///
    /// # Errors
    ///
    /// Fails if the session cannot be captured or its instance is busy.
    pub fn capture(session: &mut Session) -> Result<Self, Error> {
        let id = session.with(|inst, sid| {
            let id = inst.op_i32(op::TEMPLATE_CAPTURE, sid, 0, 0)?;
            inst.created(id, true)
        })?;
        Ok(Self {
            id,
            shared: Arc::clone(&session.shared),
            grace: session.host.grace,
        })
    }

    /// Instantiates with default host settings, keeping the template's limits.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::instantiate_with`].
    pub fn instantiate(&self) -> Result<Session, Error> {
        self.instantiate_with(&SessionOptions::new())
    }

    /// Instantiates with the host-side settings of `options`; limits and Python
    /// state, including `setup_done`, come from the template.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy or the guest cannot create the session.
    pub fn instantiate_with(&self, options: &SessionOptions) -> Result<Session, Error> {
        let mut inst = self.shared.lock()?;
        let mut input = Vec::new();
        put_options(&mut input, options);
        inst.write(&input)?;
        let id = inst.op_i32(op::TEMPLATE_INSTANTIATE, self.id, 0, 0)?;
        let id = inst.created(id, true)?;
        Ok(Session {
            shared: Arc::clone(&self.shared),
            id,
            host: HostState::new(self.grace),
        })
    }
}

impl Drop for SessionTemplate {
    fn drop(&mut self) {
        self.shared.release(Dropped::Template(self.id));
    }
}

/// One micro-monty session. Only sessions made from a template share a store.
pub struct Session {
    shared: Arc<Shared>,
    id: u32,
    host: HostState,
}

impl Drop for Session {
    fn drop(&mut self) {
        if Arc::strong_count(&self.shared) > 1 {
            self.shared.release(Dropped::Session(self.id));
        }
    }
}

impl Session {
    fn with<T>(
        &mut self,
        f: impl FnOnce(&mut Instance, u32) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut inst = self.shared.lock()?;
        std::mem::swap(&mut self.host, &mut inst.store.data_mut().active);
        let result = f(&mut inst, self.id);
        std::mem::swap(&mut self.host, &mut inst.store.data_mut().active);
        self.shared.collect(&mut inst);
        result
    }

    /// Whether a trap ended the shared instance.
    #[must_use]
    pub fn is_dead(&self) -> bool {
        self.shared.dead.get().is_some() || self.shared.instance.is_poisoned()
    }

    /// The guest's snapshot build id.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn build_id(&mut self) -> Result<Vec<u8>, Error> {
        self.shared.lock()?.build_id()
    }

    /// Where `print` and `sys.stdout`/`stderr` writes go. Host-side, so
    /// set it again after a restore.
    pub fn set_output(&mut self, out: Output) {
        self.host.output = Some(out);
    }

    /// `Session::define`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Define`] for a refused definition or a guest call error.
    pub fn define(&mut self, module: &HostModule) -> Result<Vec<HostFunctionRef>, Error> {
        self.with(|inst, id| {
            let mut input = Vec::new();
            put_module(&mut input, module);
            inst.write(&input)?;
            match inst.op_u32(op::DEFINE, id, 0, 0)? {
                status::OK => {
                    let out = inst.read()?;
                    get_function_refs(&mut Reader::new(&out)).map_err(|e| abi(e.0))
                }
                code => Err(inst.failure(code)),
            }
        })
    }

    /// Compiles `source` in the guest and starts it (compile + `start`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Compile`] for invalid source or a guest call error.
    /// Python exceptions during execution are reported in [`Progress`].
    pub fn start(&mut self, source: &str, filename: &str) -> Result<Progress, Error> {
        self.with(|inst, id| {
            let header = transfer_len(filename.len(), 8)? as usize;
            let mut input = Vec::with_capacity(transfer_len(source.len(), header)? as usize);
            put_str(&mut input, filename);
            put_str(&mut input, source);
            inst.write(&input)?;
            inst.parkable(op::START, id)
        })
    }

    /// `Session::resume` (automatically uses `OP_RESERVE_STR`/`OP_RESERVE_BYTES`
    /// for `>= 4 KiB` strings and byte buffers, falling back cleanly if refused).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Resume`] for an invalid answer or a guest call error.
    pub fn resume(&mut self, resume: &Resume) -> Result<Progress, Error> {
        self.with(|inst, id| {
            let mut input = Vec::new();
            let mut used_reserve = false;
            let result = (|| {
                inst.encode_resume_with_reserve(id, resume, &mut input, &mut used_reserve)?;
                inst.write(&input)?;
                inst.parkable(op::RESUME, id)
            })();
            // A rejected answer leaves handles live for raw-wire retries.
            // Typed retries encode afresh and cannot reuse those handles.
            if result.is_err() && used_reserve && inst.dead.get().is_none() {
                let _ = inst.op_u32(op::RELEASE_RESERVED, id, 0, 0);
            }
            result
        })
    }

    /// Reserves a `str` staging block in the guest heap and copies `raw_utf8`
    /// into it (`OP_RESERVE_STR`), returning its handle for [`value_tag::RESERVED_HANDLE`].
    ///
    /// # Errors
    ///
    /// Fails outside a host stop or if the guest cannot reserve the bytes.
    pub fn reserve_str_raw(&mut self, raw_utf8: &[u8]) -> Result<u32, Error> {
        self.with(|inst, id| inst.reserve_write_at(id, raw_utf8, true).map(|(h, _)| h))
    }

    /// Testing: like [`Session::reserve_str_raw`], returning `(handle, guest_ptr)`.
    #[doc(hidden)]
    pub fn reserve_str_raw_with_ptr(&mut self, raw_utf8: &[u8]) -> Result<(u32, u32), Error> {
        self.with(|inst, id| inst.reserve_write_at(id, raw_utf8, true))
    }

    /// Testing: writes `bytes` directly to guest linear memory at `ptr`.
    #[doc(hidden)]
    pub fn write_guest_memory(&mut self, ptr: u32, bytes: &[u8]) -> Result<(), Error> {
        self.with(|inst, _| {
            inst.memory
                .write(&mut inst.store, ptr as usize, bytes)
                .map_err(abi)
        })
    }

    /// Testing: invokes `mm_call(op_code, self.id, a, b)` directly and returns the raw `u64`.
    #[doc(hidden)]
    pub fn raw_call(&mut self, op_code: u32, a: u64, b: u64) -> Result<u64, Error> {
        self.with(|inst, id| inst.op(op_code, id, a, b))
    }

    /// Reserves a `bytes` staging block in the guest heap and copies `data`
    /// into it (`OP_RESERVE_BYTES`), returning its handle for [`value_tag::RESERVED_HANDLE`].
    ///
    /// # Errors
    ///
    /// Fails outside a host stop or if the guest cannot reserve the bytes.
    pub fn reserve_bytes(&mut self, data: &[u8]) -> Result<u32, Error> {
        self.with(|inst, id| inst.reserve_write_at(id, data, false).map(|(h, _)| h))
    }

    /// Releases all unconsumed reserved staging handles (`OP_RELEASE_RESERVED`).
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn release_reserved(&mut self) -> Result<(), Error> {
        self.with(|inst, id| {
            let code = inst.op_u32(op::RELEASE_RESERVED, id, 0, 0)?;
            inst.check_status(code)
        })
    }

    /// Resumes the stopped session using raw encoded `Resume` wire bytes.
    ///
    /// # Errors
    ///
    /// Fails for invalid wire bytes, an unexpected answer or a guest call error.
    pub fn resume_raw(&mut self, wire_bytes: &[u8]) -> Result<Progress, Error> {
        self.with(|inst, id| {
            inst.write(wire_bytes)?;
            inst.parkable(op::RESUME, id)
        })
    }

    /// Calls `mm_input(len)` directly and returns the guest pointer or
    /// `Error::OutOfMemory` when `mm_input` returns `0`.
    ///
    /// # Errors
    ///
    /// Fails if the guest traps or cannot allocate the requested input.
    pub fn alloc_input_bytes(&mut self, len: u32) -> Result<u32, Error> {
        self.with(|inst, _| {
            let at = inst.call(|s| s.f.input.call(&mut s.store, len))?;
            if at == 0 {
                let msg = inst
                    .read()
                    .ok()
                    .and_then(|o| Reader::new(&o).string().ok())
                    .unwrap_or_else(|| "MemoryError".to_owned());
                return Err(Error::OutOfMemory(msg));
            }
            Ok(at)
        })
    }

    /// Exports idle logical state (`MMSTATE\0\x01`, `OP_EXPORT_STATE`).
    /// `None` (or `Some(u64::MAX)`) uses the session's [`Limits::memory`],
    /// not the store's linear-memory ceiling.
    ///
    /// # Errors
    ///
    /// Returns [`Error::State`] for a rejected export, including
    /// [`StateError::TooLarge`] if the image exceeds the cap.
    pub fn export_state(
        &mut self,
        policy: StatePolicy,
        max_bytes: Option<u64>,
    ) -> Result<StateExport, Error> {
        self.with(|inst, id| {
            let p = u64::from(state_policy_code(policy));
            let cap = max_bytes.unwrap_or(u64::MAX);
            match inst.op_u32(op::EXPORT_STATE, id, p, cap)? {
                status::OK => {
                    let out = inst.read()?;
                    get_state_export(&mut Reader::new(&out)).map_err(|e| abi(e.0))
                }
                code => Err(inst.failure(code)),
            }
        })
    }

    /// Imports idle logical state (`MMSTATE\0\x01`, `OP_IMPORT_STATE`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::State`] for invalid input or a rejected import.
    pub fn import_state(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.with(|inst, id| {
            inst.write(bytes)?;
            let code = inst.op_u32(op::IMPORT_STATE, id, 0, 0)?;
            inst.check_status(code)
        })
    }

    /// `Session::cancel`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn cancel(&mut self) -> Result<bool, Error> {
        self.with(|inst, id| match inst.op_u32(op::CANCEL, id, 0, 0)? {
            0 => Ok(false),
            1 => Ok(true),
            code => Err(inst.failure(code)),
        })
    }

    /// `Session::reset`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn reset(&mut self) -> Result<(), Error> {
        self.with(|inst, id| match inst.op_u32(op::RESET, id, 0, 0)? {
            status::OK => Ok(()),
            code => Err(inst.failure(code)),
        })
    }

    /// Resets Python state to `template`, keeping this session's host settings.
    /// A template from another instance is a `SnapshotError::Mismatch`.
    ///
    /// # Errors
    ///
    /// Fails if the template belongs to another instance or the reset fails.
    pub fn reset_to(&mut self, template: &SessionTemplate) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.shared, &template.shared) {
            return Err(Error::Snapshot(SnapshotError::Mismatch));
        }
        self.with(
            |inst, id| match inst.op_u32(op::RESET_TO, id, u64::from(template.id), 0)? {
                status::OK => Ok(()),
                code => Err(inst.failure(code)),
            },
        )
    }

    /// Drops this session, then restores a same-build image in its instance.
    /// The old session is lost even on error. A successful restore starts
    /// with new host settings and a new park handle, as `Runtime::restore` does.
    ///
    /// # Errors
    ///
    /// Fails if the image cannot be restored under the supplied limits.
    pub fn restore(self, image: &[u8], options: &SessionOptions) -> Result<Self, Error> {
        let shared = Arc::clone(&self.shared);
        drop(self);
        let mut inst = shared.lock()?;
        let id = inst.restore(image, options)?;
        let host = HostState::new(inst.config.grace(options.limits.memory));
        drop(inst);
        Ok(Self { shared, id, host })
    }

    /// `Session::setup_done`: the code loaded so far (definitions, a
    /// bootstrap cell) is the session's setup and does not count toward
    /// reclaiming unreachable code when a cell starts. Call it after the
    /// setup and before the first cell, and after a setup run again
    /// following [`Session::reset`]. The mark is in an image: a
    /// [`Runtime::restore`] of an image taken after the call needs none.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn setup_done(&mut self) -> Result<(), Error> {
        self.with(|inst, id| {
            let code = inst.op_u32(op::SETUP_DONE, id, 0, 0)?;
            inst.check_status(code)
        })
    }

    /// `Session::snapshot` (`max_bytes` `None`: capped at the memory limit).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Snapshot`] if the image cannot be saved within the cap.
    pub fn snapshot(&mut self, max_bytes: Option<u64>) -> Result<Vec<u8>, Error> {
        self.with(|inst, sid| {
            let max = max_bytes.unwrap_or(u64::MAX);
            // A snapshot cannot park: a request waits for the next call
            // that can (`Instance::parkable`).
            match inst.op_u32(op::SNAPSHOT, sid, max, 0)? {
                status::OK => inst.read(),
                code => Err(inst.failure(code)),
            }
        })
    }

    /// `Session::set_fuel`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn set_fuel(&mut self, fuel: Option<u64>) -> Result<(), Error> {
        self.with(|inst, sid| {
            let f = fuel.unwrap_or(u64::MAX);
            let code = inst.op_u32(op::SET_FUEL, sid, f, 0)?;
            inst.check_status(code)
        })
    }

    /// `Session::fuel`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn fuel(&mut self) -> Result<Option<u64>, Error> {
        self.with(|inst, id| Ok(Some(inst.op(op::FUEL, id, 0, 0)?).filter(|f| *f != u64::MAX)))
    }

    /// `Session::fuel_wanted`: after `Parked { reason: Fuel }`, the fuel
    /// the next native operation will charge when that is more than was
    /// left (0 after an ordinary fuel park). Check it before granting
    /// another fuel slice.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn fuel_wanted(&mut self) -> Result<u64, Error> {
        self.with(|inst, id| inst.op(op::FUEL_WANTED, id, 0, 0))
    }

    /// `Session::set_fuel_total`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn set_fuel_total(&mut self, total: Option<u64>) -> Result<(), Error> {
        self.with(|inst, sid| {
            let t = total.unwrap_or(u64::MAX);
            let code = inst.op_u32(op::SET_FUEL_TOTAL, sid, t, 0)?;
            inst.check_status(code)
        })
    }

    /// `Session::fuel_total`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn fuel_total(&mut self) -> Result<Option<u64>, Error> {
        self.with(
            |inst, id| Ok(Some(inst.op(op::FUEL_TOTAL, id, 0, 0)?).filter(|t| *t != u64::MAX)),
        )
    }

    /// `Session::pending`: the stop the session is at, as it was reported
    /// (a restored session's too).
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn pending(&mut self) -> Result<Option<Progress>, Error> {
        self.with(|inst, id| {
            let code = inst.op_u32(op::PENDING, id, 0, 0)?;
            match inst.progress(code)? {
                Progress::Complete(None) => Ok(None),
                p => Ok(Some(p)),
            }
        })
    }

    /// `Session::phase`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn phase(&mut self) -> Result<Phase, Error> {
        self.with(|inst, id| {
            let code = inst.op_u32(op::PHASE, id, 0, 0)?;
            phase_from_code(code).map_err(|e| abi(e.0))
        })
    }

    /// `Session::set_hint`.
    ///
    /// # Errors
    ///
    /// Fails if the guest rejects the hint or the call fails.
    pub fn set_hint(&mut self, group: HintGroup, text: Option<&str>) -> Result<(), Error> {
        self.with(|inst, id| {
            let mut input = Vec::new();
            put_str(&mut input, group.key());
            put_opt_str(&mut input, text);
            inst.write(&input)?;
            match inst.op_u32(op::SET_HINT, id, 0, 0)? {
                status::OK => Ok(()),
                code => Err(inst.failure(code)),
            }
        })
    }

    /// `Session::set_text_cut`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn set_text_cut(&mut self, cut: TextCut) -> Result<(), Error> {
        self.with(|inst, sid| {
            let cut = u64::from(text_cut_code(cut));
            let code = inst.op_u32(op::SET_TEXT_CUT, sid, cut, 0)?;
            inst.check_status(code)
        })
    }

    /// `Session::set_local_timezone` (session state: snapshots carry it).
    ///
    /// # Errors
    ///
    /// Fails if the guest rejects the zone data or the call fails.
    pub fn set_local_timezone(&mut self, tzif: Option<&[u8]>) -> Result<(), Error> {
        self.with(|inst, id| {
            if let Some(bytes) = tzif {
                transfer_len(bytes.len(), 5)?;
            }
            let mut input = Vec::new();
            put_opt_bytes(&mut input, tzif);
            inst.write(&input)?;
            let code = inst.op_u32(op::SET_LOCAL_TIMEZONE, id, 0, 0)?;
            inst.check_status(code)
        })
    }

    /// `Session::set_zone_source`. Host-side, so set it again after a
    /// restore; it answers only when [`SessionOptions::zone_source`] was on.
    pub fn set_zone_source(&mut self, source: Option<ZoneSource>) {
        self.host.zones = source;
        self.host.zone_cache = None;
    }

    /// `Session::call_log`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn call_log(&mut self) -> Result<Vec<HostCallRecord>, Error> {
        self.with(|inst, id| {
            let code = inst.op_u32(op::CALL_LOG, id, 0, 0)?;
            inst.check_status(code)?;
            let out = inst.read()?;
            get_call_log(&mut Reader::new(&out)).map_err(|e| abi(e.0))
        })
    }

    /// `Session::environment`: this session's limits and fuel total.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn environment(&mut self) -> Result<String, Error> {
        self.with(|inst, id| {
            let code = inst.op_u32(op::ENVIRONMENT, id, 0, 0)?;
            inst.check_status(code)?;
            let out = inst.read()?;
            Reader::new(&out).string().map_err(|e| abi(e.0))
        })
    }

    /// `Session::stubs`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn stubs(&mut self) -> Result<Vec<(String, String)>, Error> {
        self.with(|inst, id| {
            let code = inst.op_u32(op::STUBS, id, 0, 0)?;
            inst.check_status(code)?;
            let out = inst.read()?;
            get_stubs(&mut Reader::new(&out)).map_err(|e| abi(e.0))
        })
    }

    /// `Session::host_modules`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn host_modules(&mut self) -> Result<Vec<HostModule>, Error> {
        self.with(|inst, id| {
            let code = inst.op_u32(op::HOST_MODULES, id, 0, 0)?;
            inst.check_status(code)?;
            let out = inst.read()?;
            get_modules(&mut Reader::new(&out)).map_err(|e| abi(e.0))
        })
    }

    /// `Session::set_module_dunders`.
    ///
    /// # Errors
    ///
    /// Fails if the guest rejects the module settings or the call fails.
    pub fn set_module_dunders(
        &mut self,
        name: Option<&str>,
        file: Option<&str>,
    ) -> Result<(), Error> {
        self.with(|inst, id| {
            let mut input = Vec::new();
            put_opt_str(&mut input, name);
            put_opt_str(&mut input, file);
            inst.write(&input)?;
            match inst.op_u32(op::SET_MODULE_DUNDERS, id, 0, 0)? {
                status::OK => Ok(()),
                code => Err(inst.failure(code)),
            }
        })
    }

    /// `Session::set_int_bits_text`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn set_int_bits_text(&mut self, on: bool) -> Result<(), Error> {
        self.with(|inst, sid| {
            let code = inst.op_u32(op::SET_INT_BITS_TEXT, sid, u64::from(on), 0)?;
            inst.check_status(code)
        })
    }

    /// `Session::set_gc_stress` (engine testing; very slow).
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn set_gc_stress(&mut self, on: bool) -> Result<(), Error> {
        self.with(|inst, sid| {
            let code = inst.op_u32(op::SET_GC_STRESS, sid, u64::from(on), 0)?;
            inst.check_status(code)
        })
    }

    /// `Session::set_gc_yield`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn set_gc_yield(&mut self, on: bool) -> Result<(), Error> {
        self.with(|inst, sid| {
            let code = inst.op_u32(op::SET_GC_YIELD, sid, u64::from(on), 0)?;
            inst.check_status(code)
        })
    }

    /// Parks with `Deadline` at the first safepoint `after` from now
    /// (`None` clears it). Delays beyond the clock range clamp to its last
    /// finite tick. One-shot, as `Session::set_deadline`.
    ///
    /// # Errors
    ///
    /// Fails if the instance is busy, traps or returns an invalid response.
    pub fn set_deadline(&mut self, after: Option<Duration>) -> Result<(), Error> {
        self.with(|inst, id| {
            let at = after.map_or(u64::MAX, |d| {
                deadline_ns(inst.store.data().active.park.0.base.elapsed(), d)
            });
            let code = inst.op_u32(op::SET_DEADLINE, id, at, 0)?;
            inst.check_status(code)
        })
    }

    /// A handle that parks the running cell from another thread.
    #[must_use]
    pub fn park_handle(&self) -> ParkHandle {
        self.host.park.clone()
    }

    /// Requests a cooperative park at the next safepoint.
    pub fn request_park(&self) {
        self.park_handle().request();
    }

    /// The deepest shadow-stack use since the instance started and the
    /// stack's size, in bytes, with [`RuntimeConfig::paint_stack`]: the
    /// stack below the lowest byte that no longer holds the paint. `None`
    /// without it or while another session is using the instance.
    #[must_use]
    pub fn stack_high_water(&self) -> Option<(u64, u64)> {
        let inst = self.shared.instance.try_lock().ok()?;
        let top = inst.stack_top?;
        let stack = inst.memory.data(&inst.store).get(..top)?;
        let untouched = stack.iter().take_while(|&&b| b == STACK_PAINT).count();
        Some((top.checked_sub(untouched)? as u64, top as u64))
    }

    /// Instance linear memory in bytes, or zero while the store is in use.
    #[must_use]
    pub fn memory_bytes(&self) -> u64 {
        self.shared.instance.try_lock().map_or(0, |inst| {
            u64::try_from(inst.memory.data_size(&inst.store)).unwrap_or(u64::MAX)
        })
    }

    /// Fault injection, when the guest was built with `test-hooks`.
    #[doc(hidden)]
    pub fn test_panic(&mut self, op_kind: u32) -> Result<(), Error> {
        self.with(|inst, _| {
            let code = inst.op_u32(op::TEST_PANIC, op_kind, 0, 0)?;
            inst.check_status(code)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Duration, Error, Grace, MAX_CLOCK_NS, ParkClock, ParkReason, Progress, Resume, Runtime,
        RuntimeConfig, SessionOptions, TextCut, deadline_ns, transfer_len,
    };

    #[test]
    fn standalone_error_uses_handles_instead_of_inline_payloads() -> Result<(), Error> {
        use super::{HostError, HostErrorKind, HostModule, HostValue, RESERVE_THRESHOLD};
        let Some(path) = std::env::var_os("MM_WASM_GUEST") else {
            return Ok(());
        };
        let rt = Runtime::new(std::path::Path::new(&path), RuntimeConfig::default())?;
        let mut session = rt.session(&SessionOptions::new())?;
        session.define(&HostModule::untyped("", &["fetch"]))?;
        assert!(matches!(
            session.start("fetch()", "error.py")?,
            Progress::HostCall { .. }
        ));
        let mut error = HostError::new(HostErrorKind::ValueError, "failed");
        error.data = Some(HostValue::Tuple(vec![
            HostValue::Str("x".repeat(RESERVE_THRESHOLD)),
            HostValue::Bytes(vec![0; RESERVE_THRESHOLD]),
        ]));
        session.with(|inst, id| {
            let mut wire = Vec::new();
            let mut reserved = false;
            inst.encode_resume_with_reserve(id, &Resume::Error(error), &mut wire, &mut reserved)?;
            assert!(reserved && wire.len() < RESERVE_THRESHOLD);
            Ok(())
        })
    }

    #[test]
    fn deadline_addition_and_clock_saturate_to_the_same_finite_tick() {
        let n = Duration::from_nanos;
        assert_eq!(deadline_ns(n(42), Duration::ZERO), 42);
        assert_eq!(deadline_ns(n(MAX_CLOCK_NS - 7), n(6)), MAX_CLOCK_NS - 1);
        assert_eq!(deadline_ns(n(MAX_CLOCK_NS - 7), n(8)), MAX_CLOCK_NS);
        assert_eq!(deadline_ns(n(42), Duration::MAX), MAX_CLOCK_NS);
        assert_eq!(deadline_ns(Duration::MAX, Duration::ZERO), MAX_CLOCK_NS);
    }

    #[test]
    fn oversized_transfer_is_refused_before_narrowing() {
        let limit = u32::MAX as usize;
        assert_eq!(transfer_len(limit - 5, 5), Ok(u32::MAX));
        assert!(matches!(transfer_len(limit - 4, 5), Err(Error::Abi(_))));
        assert!(matches!(transfer_len(usize::MAX, 1), Err(Error::Abi(_))));
    }

    #[test]
    #[allow(clippy::unwrap_used, reason = "tests")]
    fn deadlines_and_existing_failure_statuses_cross_the_guest_boundary() {
        let Some(path) = std::env::var_os("MM_WASM_GUEST") else {
            return;
        };
        let rt = Runtime::new(std::path::Path::new(&path), RuntimeConfig::default()).unwrap();
        let mut s = rt.session(&SessionOptions::new()).unwrap();
        let source = "for i in range(2000): pass";
        s.set_deadline(Some(Duration::MAX)).unwrap();
        assert!(matches!(
            s.start(source, "cell.py"),
            Ok(Progress::Complete(_))
        ));
        s.set_deadline(Some(Duration::ZERO)).unwrap();
        assert!(matches!(
            s.start(source, "cell.py"),
            Ok(Progress::Parked {
                reason: ParkReason::Deadline
            })
        ));
        s.set_deadline(None).unwrap();
        assert!(matches!(
            s.resume(&Resume::Continue),
            Ok(Progress::Complete(_))
        ));
        assert_eq!(s.cancel(), Ok(false));

        // Inject the guest's existing bad-request branch without dropping a live handle.
        let id = std::mem::replace(&mut s.id, u32::MAX);
        let want = Err(Error::Abi("no such session".into()));
        assert_eq!(s.cancel(), Err(Error::Abi("no such session".into())));
        assert_eq!(s.setup_done(), want);
        assert_eq!(s.set_fuel(Some(10)), want);
        assert_eq!(s.set_fuel_total(None), want);
        assert_eq!(s.set_deadline(None), want);
        assert_eq!(s.set_text_cut(TextCut::Head), want);
        assert_eq!(s.set_local_timezone(None), want);
        assert_eq!(s.set_int_bits_text(true), want);
        assert_eq!(s.set_gc_stress(false), want);
        assert_eq!(
            s.set_gc_yield(true),
            Err(Error::Abi("no such session".into()))
        );
        // The getters check the status before reading their result.
        assert_eq!(s.call_log(), Err(Error::Abi("no such session".into())));
        assert_eq!(s.environment(), Err(Error::Abi("no such session".into())));
        assert_eq!(s.stubs(), Err(Error::Abi("no such session".into())));
        assert_eq!(s.host_modules(), Err(Error::Abi("no such session".into())));
        s.id = id;
        assert!(!s.is_dead());
        assert_eq!(s.cancel(), Ok(false));
    }

    const MS: u64 = 1_000_000;

    /// 150 ms on a 10 ms ticker: 15 ticks.
    fn grace() -> Grace {
        Grace::new(150 * u128::from(MS), 10 * u128::from(MS))
    }

    /// Callbacks at `times` (ms) with the park asked at `asked` (ms):
    /// which ones interrupt.
    fn run(clock: &mut ParkClock, asked: Option<u64>, times: &[u64]) -> Vec<bool> {
        times
            .iter()
            .map(|t| clock.tick(t * MS, asked.map(|a| a * MS), grace()))
            .collect()
    }

    #[test]
    fn the_grace_is_ticks_rounded_up_and_at_least_one() {
        let ms = u128::from(MS);
        assert_eq!(Grace::new(148 * ms, 10 * ms).ticks, 15);
        assert_eq!(Grace::new(150 * ms, 10 * ms).ticks, 15);
        assert_eq!(Grace::new(ms, 10 * ms).ticks, 1);
        assert_eq!(Grace::new(0, 10 * ms).ticks, 1);
        // A zero tick counts the grace's nanoseconds.
        assert_eq!(Grace::new(150 * ms, 0).ticks, 150 * MS);
        assert_eq!(Grace::new(150 * ms, 0).wall, 150 * MS);
    }

    #[test]
    fn a_held_thread_counts_one_tick_however_long() {
        // The guest runs through one tick, then its thread is held for
        // 400 ms: 2 ticks counted, the wall time far past the grace.
        let mut c = ParkClock::default();
        c.start(MS);
        assert_eq!(run(&mut c, Some(2), &[10, 410]), [false, false]);
        // It runs on: the 15th tick interrupts, not the 14th.
        let ticks: Vec<u64> = (1..=12).map(|i| 410 + 10 * i).collect();
        assert!(run(&mut c, Some(2), &ticks).iter().all(|i| !i));
        assert_eq!(run(&mut c, Some(2), &[540]), [true]);
    }

    #[test]
    fn ticks_alone_do_not_interrupt_before_the_wall_time() {
        // A burst of 20 callbacks within 20 ms (a ticker that ran ahead).
        let mut c = ParkClock::default();
        c.start(0);
        let ticks: Vec<u64> = (1..=20).collect();
        assert!(run(&mut c, Some(1), &ticks).iter().all(|i| !i));
        assert_eq!(run(&mut c, Some(1), &[150]), [false]);
        assert_eq!(run(&mut c, Some(1), &[151]), [true]);
    }

    #[test]
    fn a_request_made_before_the_call_counts_wall_time_from_its_start() {
        let mut c = ParkClock::default();
        c.start(500 * MS);
        let ticks: Vec<u64> = (1..=15).map(|i| 500 + 10 * i).collect();
        let interrupts = run(&mut c, Some(1), &ticks);
        assert_eq!(interrupts.last(), Some(&true));
        assert!(interrupts[..14].iter().all(|i| !i));
        let mut c = ParkClock::default();
        c.start(500 * MS);
        let ticks: Vec<u64> = (1..=15).map(|i| 500 + 9 * i).collect();
        assert!(run(&mut c, Some(1), &ticks).iter().all(|i| !i));
    }

    #[test]
    fn no_request_pending_restarts_the_count() {
        let mut c = ParkClock::default();
        c.start(0);
        let ticks: Vec<u64> = (1..=14).map(|i| 10 * i).collect();
        assert!(run(&mut c, Some(1), &ticks).iter().all(|i| !i));
        // The park was taken (or the call cannot park): the count restarts.
        assert_eq!(run(&mut c, None, &[150]), [false]);
        // A new request, then the thread held past the grace: 2 ticks.
        assert_eq!(run(&mut c, Some(155), &[160, 400]), [false, false]);
        let ticks: Vec<u64> = (41..=52).map(|i| 10 * i).collect();
        assert!(run(&mut c, Some(155), &ticks).iter().all(|i| !i));
        assert_eq!(run(&mut c, Some(155), &[530]), [true]);
    }

    #[test]
    fn a_new_call_restarts_the_count() {
        let mut c = ParkClock::default();
        c.start(0);
        let ticks: Vec<u64> = (1..=14).map(|i| 10 * i).collect();
        assert!(run(&mut c, Some(1), &ticks).iter().all(|i| !i));
        // The next export call, the request still pending: 15 more ticks.
        c.start(145 * MS);
        let ticks: Vec<u64> = (1..=14).map(|i| 300 + 10 * i).collect();
        assert!(run(&mut c, Some(1), &ticks).iter().all(|i| !i));
        assert_eq!(run(&mut c, Some(1), &[450]), [true]);
    }
}
