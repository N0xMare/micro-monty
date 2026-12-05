# micro-monty user guide

`micro-monty` is a Python 3.14 subset that runs inside your Rust process.
It has no ambient I/O: files, network, clocks and randomness reach Python only
through functions you provide. A running cell can stop at any safepoint, at
any call depth, and continue later: in the same process, on another
thread, or from a snapshot in another process or on another target.

This guide is the `micro-monty` crate's documentation, and its examples
are its doctests. It covers the Rust embedding API, the `mm` command line,
WebAssembly hosts, snapshots, the optional stdlib modules and the known
differences from CPython. The design is in the
[spec](https://github.com/N0xMare/micro-monty/blob/main/docs/spec.md).
Numbers are labelled \[M\] measured, \[S\] sourced or \[E\] estimated;
measurements are of 0.0.1 or the builds just before it, on x86_64 Linux
release builds, unless stated.

```toml
[dependencies]
micro-monty = "0.0.4"   # or { git = "https://github.com/N0xMare/micro-monty" }
```

Releases are `0.0.x`, and Cargo treats each one as incompatible with the
next: `"0.0.4"` never upgrades to 0.0.5 on its own. With no compatibility
layers between releases, moving is a deliberate change, and its snapshots
follow [Upgrading: drain old builds](#upgrading-drain-old-builds).

The crate is pure Rust: no C toolchain and no files beside it. The bundled
stdlib is compiled in. It builds for `wasm32-wasip1` and
`wasm32-unknown-unknown` too. Depend on `micro-monty` only: `mm-core`,
`mm-compile`, `mm-parse`, `mm-engine` and `mm-stdlib` are its internal
crates, published for it alone, with no semver guarantees.

## A first cell

```rust
# fn main() -> Result<(), Box<dyn std::error::Error>> {
use micro_monty::{
    Engine, EngineConfig, HostError, HostErrorKind, HostModule, HostValue, Limits, ParkReason,
    Progress, Resume, Session,
};

let limits = Limits::default().with_memory(64 << 20).with_fuel(Some(1_000_000));
let engine = Engine::new(EngineConfig::default().with_limits(limits));
let mut session = Session::new(&engine)?;
session.set_output(Box::new(|text| print!("{text}")));
# let printed = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
# let sink = std::sync::Arc::clone(&printed);
# session.set_output(Box::new(move |text| sink.lock().unwrap().push_str(text)));
session.define(&HostModule::untyped("", &["lookup"]))?;
session.define(&HostModule {
    constants: vec![("ROOT".into(), HostValue::Str("/work".into()))],
    ..HostModule::untyped("fs", &["read"])
})?;

let code = engine.compile(
    "import fs\nprice = lookup('apple') * 3\nprint(fs.ROOT, fs.read('a.txt'))\nprice",
    "cell.py",
)?;
let mut progress = session.start(&code);
# let mut done = None;
loop {
    progress = match progress {
        Progress::HostCall { name, args, .. } => {
            let answer = match (name.as_str(), args.as_slice()) {
                ("lookup", [HostValue::Str(item)]) if item == "apple" => {
                    Resume::Value(HostValue::Int(2))
                }
                ("fs.read", [HostValue::Str(path)]) => {
                    Resume::Value(HostValue::Str(format!("<{path}>")))
                }
                _ => Resume::Error(HostError::new(
                    HostErrorKind::ValueError,
                    format!("unknown call {name}"),
                )),
            };
            session.resume(answer)?
        }
        Progress::Parked { reason: ParkReason::Fuel } => {
            session.set_fuel(Some(1_000_000));
            session.resume(Resume::Continue)?
        }
        Progress::Complete(value) => {
            let repr = value.map(|c| c.repr);
            println!("=> {repr:?}");
#           done = repr;
            break;
        }
        Progress::Error(e) => break eprint!("{}", e.traceback),
        _ => unreachable!("no futures in this cell"),
    }
}
// prints "/work <a.txt>", then `=> Some("6")`
# assert_eq!(*printed.lock().unwrap(), "/work <a.txt>\n");
# assert_eq!(done.as_deref(), Some("6"));
# Ok(()) }
```

The engine runs on the caller's thread until it reaches one of the events in
`Progress`. There are no callbacks into your code except output, clocks and
entropy, so the driving loop above is the whole integration.
[Driving a session](#driving-a-session) shows a shorter form.

## Engine, code and sessions

| Type | Role | Threads |
|---|---|---|
| `Engine` | Holds the `EngineConfig` (limits) and the cache of decoded bundled modules its sessions share. Clones share the cache, and so does `engine.with_limits(limits)`, an engine for sessions with other limits. Compiles and restores. | `Send + Sync` |
| `Code` | `Engine::compile(source, filename)` output, or `Session::compile`'s (the same, charged to that session's memory limit): parsed and compiled once, reusable in any session. `warnings()` lists `SyntaxWarning`s. | `Send + Sync` |
| `Session` | One Python interpreter: heap, globals, imported modules, the running cell. | `Send`, not `Sync` |

- **Cells.** `Session::start(&code)` runs one cell in the session's globals.
  Later cells see what earlier ones defined, as in a notebook. A cell whose
  last statement is an expression completes with `Completion { repr, str,
  type_name, value }`, where `value` is the result as a `HostValue` when it
  converts. `set_last_expr_value(false)` turns that off for scripts, so no
  user `__repr__` runs. `start` cancels a cell that is still stopped.
- **Reset.** `Session::reset()` makes the session a new session of its
  engine and gives it the host's definitions again, in the order they
  were last defined: the next cell reports, is charged and spends the
  fuel it would in a new session with the same definitions, at the
  memory limit too (the heap is a new session's, so is its layout). It
  is a boundary: nothing a cell did stays, its globals, imports and the
  code it loaded included, so an import after a reset charges what a
  first import does. The session keeps its host side (limits, settings,
  the local time zone, hint overrides, host arguments, fuel state, host
  function ids, `outside_reads`), and
  two things a cell can see continue: host call ids and `Task-N`
  numbers. A reset takes the VM `Session::new` takes, a copy the engine
  keeps from its second session on (natively) or a new build, and gives
  the old session's memory back whole. A reset of a session that has run
  no cell since it was made or last reset returns at once when the session
  is already what it would make (each module defined once, after the hint
  overrides). A reset that fails (a definition that does not fit the new
  session) leaves the session as it was, a stopped cell included: the new
  session gets the definitions before it takes the old one's place.
  `set_module_dunders` sets `__name__` and
  `__file__` (a new session runs as `__main__`).
- **Errors.** `CompileError` (a `SyntaxError`, including "micro-monty does not
  support X", or a `RecursionError` for nesting too deep) carries the line,
  column and a CPython-format `rendered` report. An uncaught exception ends
  the cell with `Progress::Error(PyException { type_name, message,
  traceback, truncated })`, with the traceback in CPython 3.14's format.
  The host's own mistakes are `DefineError`, `ResumeError` (with the
  session's `Phase`) and `SnapshotError`. The error and result types are
  `#[non_exhaustive]`: match them with a wildcard arm, and build the plain
  structs a host constructs with `..Default::default()` (`HostError` with
  `..HostError::new(..)`).
- **Threads.** A session can be stopped on one thread and resumed on another,
  so every callback it holds must be `Send`. On tokio, move the session
  into `spawn_blocking` for each step, or give it fuel in slices so each step
  returns quickly. Share one `Engine` and its `Code` across tasks with `Arc`.
- **Many sessions.** Sessions share no mutable state, so one process can
  run many with independent limits. A new session is cheap: `mm run
  print(0)` costs 0.90M instructions for the whole process \[M\]. Sessions
  of one `Engine` (or its clones) share decoded stdlib bytecode, so keep one
  `Engine` for the process. On native targets, from an Engine's second
  session on, `Session::new` copies a new session the Engine keeps instead
  of building one: 2.1 µs against 20.9 µs on a warm Engine \[M\] (spec
  §10.3).

## Limits

| Resource | Setting | When it runs out |
|---|---|---|
| Heap | `Limits::memory` (default 256 MiB): arena, retained code and sources, caches, frames, task stacks, the generator registry (8 to 9 bytes a generator, dead ones counted until a collection prunes them), host-module definitions | catchable `MemoryError`; big allocations (`*`, `pow`, `<<`, `join`, ...) are checked before they start |
| CPU | `Limits::fuel` per cell (default unlimited); `Session::set_fuel` for the next cell or a parked one; `Session::set_fuel_total` for all of a session's cells together. One unit per call or backward jump, plus proportional charges by long natives | parks: `Parked { reason: Fuel }` |
| Wall time | `Session::set_deadline(Some(instant))`, or `set_deadline_with(now, deadline)` with your own clock | parks: `Parked { reason: Deadline }` (one-shot; set it again before resuming) |
| Python stack | `Limits::recursion_depth` (default 1000) | `RecursionError` |
| Rust stack | running code keeps its nesting in the arena; the parser and compiler are depth-counted | `RecursionError`, never a stack overflow |
| Source | `MAX_SOURCE_BYTES` = 256 KiB; nesting and per-function limits in [Code size limits](#code-size-limits) | `CompileError` |
| Host arguments | `Session::set_host_args(HostArgs { max_bytes, max_depth, lenient })` (default 16 MiB, depth 100, strict) | an exception in Python before the host sees the call (`ValueError` past `max_bytes`, `RecursionError` past `max_depth`, `TypeError` for a value with no host form or a non-`str` dict key, `MemoryError` past the memory limit), or `HostValue::Unconverted` pieces when `lenient` |
| Completion text | `Session::set_text_limit(bytes)` (default 1 MiB, or the memory limit if less), `set_text_cut(TextCut)`; printed output is not cut | `repr`/`str` cut (see "Long results" under [Messages for models](#messages-for-models)); `value` stays whole |
| int ↔ str | CPython's 4300-digit limit | `ValueError`; `set_int_bits_text(true)` renders `<int with N bits>` in completions instead |
| One object | 64 MiB of a `str`'s or `bytes`' data, or of a list's, tuple's, dict's or set's slots, whatever `Limits::memory` is: at most 8,388,608 list items, 2,097,152 dict entries, 5,033,164 set items \[M\] | catchable `MemoryError` |
| `json.dumps` result | min(0.48 × `Limits::memory`, 64 MiB) of text \[M\]: the old and new buffers coexist while it grows. At a 16 MiB limit, about 7.7 MiB | catchable `MemoryError` |
| Starred displays, calls and f-strings | the largest result beside inputs as large as itself, as a fraction of `Limits::memory` (at most 64 MiB) \[M\]: `[*a, *b]` 0.35; `(*a, *b)`, unpacking and `f(*a, *b)` 0.25; an f-string 0.30 | catchable `MemoryError` |
| Int size and int work | 2^26 bits per int; a superlinear int operation (`*`, `//`, `%`, `divmod`, `**`, `pow(a, e, m)`, `math.factorial`/`comb`/`perm`/`isqrt`/`gcd`/`lcm`, ...) estimated to take more than about 45 ms; reducing an int of any size by a modulus of up to 128 bits (`%`, `//`, `divmod`, `pow(a, e, m)`'s base, `gcd`) is not refused | `MemoryError` before it starts (`integer operation too large` for the work cap), whatever the fuel |
| `ast.parse` / `tokenize` source | 32 KiB / 64 KiB | `MemoryError` |
| Snapshot output | `snapshot_with_limit(max_bytes)` (default: the memory limit) | `SnapshotError::TooLarge` |

Every byte count the API takes is a `u64` on every target; a limit larger
than the address space (`u64::MAX` included) means no limit, never a panic.
Copied class names and opaque type names in host arguments count toward
the memory limit, both during conversion and when restoring a host call.
`Limits::memory` bounds what the session retains, not process RSS
([Embedding guarantees](#embedding-guarantees)). Ordinary collections keep
the empty allocation segment of each space ready for reuse. A guest
`gc.collect()` or collection for an allocation retry returns those empty
segments to the shared budget. It does not move live objects or make free
space in a partly occupied segment usable by the other space.

Fuel bounds work; bounded native steps bound latency. A native operation
charges fuel in proportion to its work. One whose work a guest can make
large runs in steps of at most 2^17 units, parking between them (spec §5.1).
Large int operations and long sorts park before starting when the fuel left
cannot pay their estimate. When merging runs that are already in order, a
long sort charges for the copy as well as the comparison. A forced
`gc.collect()` is charged like the collection a retry after `MemoryError`
waits for: a unit per 64 bytes of the memory limit, at most 2^20 units.

Set lookups compare colliding keys in probe order, even when the exact object
is already in the set. When a comparison deletes a slot the insertion probe
has already passed, `add` does not go back to reuse it. Set methods that take
several iterables process them in order. If a key's hash or comparison raises,
the remaining items of that iterator stay unread.
`update` and `difference_update` keep the changes already made;
`intersection_update` replaces the set only after all inputs succeed.
Like CPython, `difference_update` and `-=` intersect with a much larger
set before they remove anything. An intersection can leave a non-set
iterator partly unread. It scans a set source to exhaustion, even if
a key comparison shrinks the set being probed.
For a built-in set `s`, `s -= s` and `s ^= s` clear it; `s |= s` leaves
it unchanged without comparing keys.

If an item's `__eq__` changes either list during `==` or `!=`, the
comparison uses the new lengths to decide whether to keep comparing items,
as CPython does.

**Fuel is per cell.** Each `start` gives the cell `Limits::fuel`, unless
`set_fuel` was called since the last cell (then the next cell gets that,
once). On a parked cell, `set_fuel` refuels it before `Continue`. With
`set_fuel_total(Some(n))`, each cell starts with the smaller of its budget
and what is left of `n`, and every unit charged under a fuel limit comes
off the total; once it is spent, every cell parks on fuel at its first
safepoint and `fuel_total()` is `Some(0)`. Refuelling a parked cell is the
host's decision and is not capped. Snapshots and templates keep what is
left of the total, and a budget `set_fuel` set for the next cell.

```rust
# use micro_monty::*; fn main() -> Result<(), Box<dyn std::error::Error>> {
# let engine = &Engine::new(EngineConfig::default()); let session = &mut Session::new(engine)?;
# let code = &engine.compile("x = 1\n", "cell.py")?; let budget = 1_000_000_u64; let _ = (engine, code, budget); let _ = {
session.set_fuel_total(Some(50 * budget));   // every cell of the session together
if let Progress::Parked { reason: ParkReason::Fuel } = session.start(code) {
    if session.fuel_total() == Some(0) {
        session.cancel();                     // the session's budget is spent
    }
}
# }; Ok(()) }
```

## Output

`set_output(Box<dyn FnMut(&str) + Send>)` receives `print`, `sys.stdout` and
`sys.stderr` writes merged, in production order. `set_output_streams` does
the same with each piece tagged `Stream::Stdout` or `Stream::Stderr`. Output
is delivered synchronously as it is produced and is never cut, so the host
enforces its own caps; a code-mode worker typically caps a cell's output at
about 1 MiB. `micro_monty::head_tail(text, max_bytes)` cuts collected output
to its head and tail.

## Host functions and host modules

The host surface is plain data: a `HostModule` per module (`name`, where
`""` is the builtins and `"fs.meta"` a submodule; `functions`, `classes`,
`constants` and `exceptions`), defined with `Session::define`.

```rust
# use micro_monty::*; fn main() -> Result<(), Box<dyn std::error::Error>> {
# let engine = &Engine::new(EngineConfig::default()); let session = &mut Session::new(engine)?;
# let code = &engine.compile("x = 1\n", "cell.py")?; let budget = 1_000_000_u64; let _ = (engine, code, budget); let _ = {
let ids = session.define(&HostModule::untyped("", &["lookup"]))?;  // builtins; globals may shadow them
session.define(&HostModule {
    constants: vec![("ROOT".into(), HostValue::Str("/".into()))],
    ..HostModule::untyped("fs", &["read", "write"])
})?;
session.define(&HostModule::untyped("fs.meta", &["stat"]))?;      // also the attribute `fs.meta`
# }; Ok(()) }
```

- **Whole-module replacement.** Each `define` replaces everything under that
  name, so nothing from an earlier definition lingers.
  `HostModule::untyped(name, &[])` empties a module. Untyped functions,
  `HostSignature::any(name)`, take `(*args: Any, **kwargs: Any)` and report
  the arguments as given.
- **Between cells only.** `define` refuses while a cell is stopped
  (`DefineError::Busy`). It validates the whole module first
  (`DefineError::Invalid` with the reason), so a refused definition changes
  nothing; `DefineError::Raised` carries a `MemoryError` when it does not
  fit the memory limit, and the earlier definition then stays whole too
  (its functions, classes, builtins and imported copy). Names are
  identifiers that are not Python keywords; a parameter, method or field
  named twice is refused, and so are two modules that would name one
  thing: a submodule `fs.Entry` beside a class, function or constant
  `Entry` of `fs` (a method `fs.Entry.read` and the submodule's `read`
  would share a call name), or a module `Path` beside the dotted builtin
  `Path.exists`. A module named like a bundled module (`json`,
  `json.decoder`, `builtins`, enabled in this build or not) is refused;
  names under a bundled package that are not its modules (`json.tools`)
  are the host's.
- **Not a cell's work.** A typed function is a host function that
  carries its signature as a table: `define` generates and runs no
  Python for it. The Python a host class or exception is made of runs
  inside `define`, to its end: off the session's fuel
  (`fuel()` and the total read the same after it, and a budget set with
  `set_fuel` is still the next cell's, whole), with no deadline, and
  through a park request, which stays for the next cell. Its length is the
  definition's: a few calls per class and field, none into code a cell
  wrote.
- **Runs to completion.** A `define` cannot be parked or timed out:
  generating and compiling a module's classes was never interruptible,
  and their run is not either. One call \[M\] (native: a release build;
  wasm: the shipped default guest), where a function has two checked
  parameters, a class 10 fields and 3 such methods, cold is an Engine's
  first define of the module and warm a later session's (while the
  classes' code fits the Engine's module cache, 8 MiB by default; the
  wasm guest has no warm path):

  | Module | Native, cold | Native, warm | wasm guest under Node |
  |---|---:|---:|---:|
  | 100 functions | 0.4 ms | 0.4 ms | 1.5 ms |
  | 1,000 functions | 5.2 ms | 5.2 ms | 11 ms |
  | 10,000 functions | 0.10 s | 0.10 s | 0.12 s |
  | 100 classes | 39 ms | 5.7 ms | 54 ms |
  | 1,000 classes | 0.51 s | 0.47 s | 0.57 s |

  A host that needs every define under about 50 ms (about 4,000
  functions or 90 classes on the wasm guest \[E\]) splits its surface
  into modules and checks its own deadline between `define` calls.
- **Size.** A module may have any number of functions, classes and
  exceptions that fit the memory limit. Host functions, classes and
  exceptions are built natively in the engine with zero generated Python
  source and zero compilation overhead, and `.pyi` stubs are rendered
  lazily only when `stubs()` or `help()` is called.
- **Persistence.** Definitions survive `reset` and are part of snapshots and
  templates; `session.host_modules()` returns them. Typed function binding
  tables, host classes and host exceptions live directly in the snapshot
  heap and typed `HostModule` records, so images restore on any `Engine` of
  the build with zero host-code recompilation.

A call from any frame (a loop, a comprehension, a sort key, a dunder, a
generator) converts its arguments to `HostValue`s and stops the cell with
`Progress::HostCall { call, function, name, args, kwargs }`. `name` is the
call name: `function` for builtins, `module.function`, or
`module.Class.method`. `function` is a `u32` id to dispatch on: `define`
returns a `HostFunctionRef { name, id }` per function (functions first,
then each class's methods), ids stay stable per call name for the session's
lifetime and across snapshots, and `host_function_id(name)` and
`host_function_name(id)` map between them. `call` increases per session.
Answer with one of:

- `Resume::Value(v)`: the call returns `v` in place. Calls are synchronous by
  default: models write `text = fs.read(p)`, and a forgotten `await` cannot
  happen.
- `Resume::Error(HostError::new(kind, message))`: the call raises
  `kind(message)` in place. `HostErrorKind` covers 18 built-in classes, from
  `ValueError` to `FileNotFoundError`; `from_name` maps a class name. See
  [Host errors](#host-errors) for payloads and host-named classes.
- `Resume::Future`: the call returns an awaitable. When every task is
  blocked on futures, or asleep while host calls are pending, the cell stops
  with `Progress::Waiting { calls }` (while a task sleeps, `calls` also
  lists calls nothing awaits). Answer any subset with
  `Resume::Batch(vec![(call, Ok(v)), (call, Err(e))])`; the cell waits again
  for the rest. A batch may answer any unsettled call of the cell, so put
  every answer you have in it: a cell polling `f.done()` then sees `f` done,
  as in CPython. `asyncio.gather` over host calls yields one batch to run
  concurrently.

Whether a host function is sync, async or both is your API decision; the
engine supports both for every function. A refused answer
(`ResumeError::{Unexpected, UnknownCall, AlreadySettled}`) changes nothing.

**Return structured values, not JSON strings.** A tool whose result is a
`HostValue::Dict` or `List` saves the model a `json.loads` and a class of
parse errors: of 396 model-written code-mode solutions against string
results (`conformance/codemode`), 311 parsed them with `json.loads` first
\[M\]. Raw text (a file, a log) stays a `Str`.

**Timeouts.** Time a host call out on the host side and answer
`Resume::Error(HostError::new(HostErrorKind::TimeoutError, "fetch timed out
after 30 s"))`, so the cell sees `TimeoutError`, the class models already
catch. For a whole cell, set a deadline: it parks rather than raising, so
the host decides whether to resume with a new deadline or `cancel()` and
report that the cell timed out.

### Typed host functions

```rust
# use micro_monty::*; fn main() -> Result<(), Box<dyn std::error::Error>> {
# let engine = &Engine::new(EngineConfig::default()); let session = &mut Session::new(engine)?;
# let code = &engine.compile("x = 1\n", "cell.py")?; let budget = 1_000_000_u64; let _ = (engine, code, budget); let _ = {
use micro_monty::{HostModule, HostParam, HostSignature, HostValue, ParamKind};

session.define(&HostModule {
    name: "fs".into(),
    functions: vec![HostSignature {
        name: "read".into(),
        params: vec![
            HostParam { name: "path".into(), annotation: "str".into(), default: None,
                        kind: ParamKind::PositionalOrKeyword },
            HostParam { name: "limit".into(), annotation: "int | None".into(),
                        default: Some(HostValue::None), kind: ParamKind::KeywordOnly },
        ],
        returns: "str".into(),
        doc: "Read a text file.".into(),
        ..HostSignature::default()                 // dict_as_kwargs: false
    }],
    ..HostModule::default()
})?;
# }; Ok(()) }
```

A typed host function binds its arguments as a Python `def` with that
signature would, raising CPython's `TypeError`s at the call. Annotations
made of `None`, `str`, `bytes`, `bool`, `int`, `float`, `list`, `tuple`,
`dict` and host classes joined by `|` are checked (`list[str]` checks only
`list`); others only appear in the stubs. A mismatch raises `TypeError:
read() argument 'path' must be str, not int` at the caller's line.
Binding and checking happen in the call itself, in Rust, with no Python
run: a typed call spends the fuel an untyped one does.

The host then receives every parameter positionally, in declaration order,
with defaults filled and no `kwargs`: `fs.read('a')` arrives as
`HostCall { name: "fs.read", args: [Str("a"), None], kwargs: [], .. }`.
`*args` and `**kwargs` exist only in the untyped form. There is no static
check before the cell runs: for "type errors; nothing ran", run a checker
over `stubs()` on the host side first.

**One dict as the keyword arguments.** With `dict_as_kwargs: true`, a call
with exactly one positional `dict` and nothing else binds that dict's items
as keyword arguments, then checks them as usual: `fs.read({"path": "a",
"limit": 3})` is `fs.read(path="a", limit=3)`. This accepts both
conventions models write \[S\]. It is off by default because it is
ambiguous for a function whose only parameter is itself a `dict`. On a
method it applies after `self`.

Host functions have `__name__`, `__qualname__`, `__module__` and `__doc__`,
and `help(f)` prints the stub `stubs()` renders for it, also for a host
class's method (`help(files.Entry.read)`). `mm-cell-worker`'s cell
protocol carries only untyped tool names; a host that wants typed
functions or host classes embeds the crate.

### Host classes

```rust
# use micro_monty::*; fn main() -> Result<(), Box<dyn std::error::Error>> {
# let engine = &Engine::new(EngineConfig::default()); let session = &mut Session::new(engine)?;
# let code = &engine.compile("x = 1\n", "cell.py")?; let budget = 1_000_000_u64; let _ = (engine, code, budget); let _ = {
use micro_monty::{HostClass, HostModule, HostSignature};

session.define(&HostModule {
    name: "files".into(),
    functions: vec![HostSignature::any("listdir")],
    classes: vec![HostClass {
        name: "Entry".into(),
        fields: vec![("path".into(), "str".into()), ("size".into(), "int".into())],
        methods: vec![HostSignature { name: "read".into(), returns: "bytes".into(),
                                      ..HostSignature::default() }],
        doc: "A directory entry.".into(),
    }],
    ..HostModule::default()
})?;
# }; Ok(()) }
```

A host class is an immutable value with named fields. In Python,
`files.Entry('a.txt', 3)` builds one, and fields read as attributes or by
index. Instances compare and hash by value, match `case Entry(path, size)`,
and refuse assignment; they are `tuple` subclasses, like named tuples.

An instance crosses the boundary in either direction as `HostValue::Object {
class: "files.Entry", fields: [("path", ..), ("size", ..)] }`, with fields
in the class's order. `class` is the module-qualified name, or the bare name
for a class of the builtins module. Methods are typed host functions:
`e.read()` reports `HostCall { name: "files.Entry.read", args: [Object {..},
...], .. }`. The receiver is checked as a parameter annotated with the
class: `files.Entry.read('a')` raises `TypeError: Entry.read() argument
'self' must be Entry, not str`, and an instance of a subclass passes. A
function's default can be an instance of a class of its own module. An `Object` of an undefined class, or with other fields, raises
`TypeError` where the host answer arrives. A dotted annotation naming a
class of another module is looked up at the call, so the order modules
are defined in does not matter: `use(e: files.Entry)` checks
`files.Entry` once `files` defines it, whether `files` came before or
after, and a reset or restore checks what a new session given the same
definitions would. While no module defines the class (never defined, or
a later `define` removed it) the parameter is not checked, as for an
annotation that names no class. A bare annotation naming a class of the
builtins module (`""`), `use(e: Entry)`, is the one exception: it is
resolved when the function is defined, so it is checked only if the
builtins module defined `Entry` before the function's module was last
defined (a reset defines the modules in that order, so it agrees), and a
bare name that names no class then, such as `Any`, is not checked. There are no proxy objects whose attribute
access calls the host, so every value stays snapshot-safe: a
handle (a job, a file revision) is a host class whose fields hold an id.

### Host errors

`HostError` has two optional fields beside `kind` and `message`: `data`, a
`HostValue` that becomes the exception's `data` attribute, and `class`, a
host exception class that replaces `kind`. A host exception class is
declared with the module, as a subclass of one of the `HostErrorKind`
classes:

```rust
# use micro_monty::*; fn main() -> Result<(), Box<dyn std::error::Error>> {
# let engine = &Engine::new(EngineConfig::default()); let session = &mut Session::new(engine)?;
# let code = &engine.compile("x = 1\n", "cell.py")?; let budget = 1_000_000_u64; let _ = (engine, code, budget); let _ = {
session.define(&HostModule {
    exceptions: vec![HostException { name: "ToolError".into(), base: HostErrorKind::RuntimeError,
                                     doc: "A tool failed.".into() }],
    ..HostModule::untyped("tools", &["fetch"])
})?;
// ...at the host call:
Resume::Error(HostError {
    class: Some("tools.ToolError".into()),          // `ToolError` for the builtins module
    data: Some(HostValue::Dict(vec![("status".into(), HostValue::Int(404))])),
    ..HostError::new(HostErrorKind::RuntimeError, "not found")
})
# }; Ok(()) }
```

```python
from tools import ToolError, fetch
try:
    page = fetch("https://example.com")
except ToolError as e:            # also caught by `except RuntimeError`
    print(e, e.tool, e.data["status"])   # not found tools.fetch 404
```

- With `class` or `data` set, the exception has `tool` (the call name) and
  `data` (the payload converted to Python, or `None`). Instances built in
  Python have both as `None`.
- It is an ordinary exception object in the heap, so it survives snapshots
  like any value.
- An unknown `class` raises `TypeError: unknown host exception class 'x'` at
  the call: the mistake is the host's.
- Failures of the bridge itself stay plain built-in exceptions: an unknown
  name is `NameError`, a refused argument `TypeError` before the call, a
  missing OS hook `PermissionError` (filesystem) or `RuntimeError` (any
  other).

Prefer raising for failures and returning values for expected outcomes such
as "not found" in a search: models check a returned error less reliably
than they catch an exception \[E\].

### Values

| Python | `HostValue` | Notes |
|---|---|---|
| `None`, `bool`, `float`, `str`, `bytes` | `None`, `Bool`, `Float`, `Str`, `Bytes` | |
| `int` | `Int(i64)`, or `BigInt(String)` in decimal past `i64` | |
| `list`, `tuple` | `List`, `Tuple` | a value that goes host → guest → host comes back unchanged |
| `dict` with `str` keys | `Dict(Vec<(String, HostValue)>)` | insertion order kept |
| named tuple | `Record { name, fields }` | a `Record` from the host becomes a named tuple instance; its name and field names must be ones `collections.namedtuple` accepts without renaming (identifiers, not keywords; fields not starting with `_`, none repeated), else `ValueError` in the guest with namedtuple's message; two fields NFKC makes equal (`ﬁ`, `fi`), or a field holding a character whose NFKC micro-monty does not carry (`ℌ`), raise `SyntaxError` |
| host class instance | `Object { class, fields }` | see [Host classes](#host-classes) |
| anything else (sets, functions, instances, non-`str` keys) | none: strict mode raises `TypeError` in Python before the call | with `HostArgs { lenient: true }` it arrives as `Unconverted::{Opaque, KeyNotStr, TooDeep, TooLarge}` |

### Stubs

`session.stubs()` returns `.pyi` text as `(module, text)` pairs, derived from
the same `HostModule` values: first `""` for the builtins, then one per host
module, by name, each listing its constants, classes and functions in
definition order. Typed functions and classes show their signatures and
docstrings; untyped functions take `*args: Any, **kwargs: Any` and return
`Any`; the OS hooks are left out. Use them in the model's prompt, or with
an external type checker.

### The stdlib's OS hooks

The bundled stdlib has no ambient I/O. Its OS operations call untyped
builtins (functions of module `""`) defined under fixed names: `open`, the
`Path.*` family (`Path.read_text`, `Path.write_bytes`, `Path.iterdir`, ...),
`os.getenv`, `os.environ`, `os.getcwd`, `os.system` and others. These are
the only dotted function names `define` accepts; `Session::define`
documents the full list and argument shapes. When none is defined the
operation raises `PermissionError` (filesystem) or `RuntimeError` naming it:
`open() is not available: this sandbox has no ambient filesystem. Use a
tool for files, environment variables and commands` (the second sentence is
the `HintGroup::OsHooks` hint). Four have a built-in default instead, which
defining the hook replaces: `os.getcwd()` returns `'/'` (so `Path.cwd()`,
`os.path.abspath` and `os.path.relpath` of relative paths compute against
the root, as CPython-written code expects a working directory to exist),
and `os.urandom`, `time.sleep` and `asyncio.sleep` use the built-in
entropy, virtual sleep and virtual async sleep. When `"asyncio.sleep"` is
defined, `asyncio.sleep(delay, result=None)` validates `delay` like CPython,
clamps negative delays to `0.0`, and returns a genuine coroutine that calls
the host function with the float delay: answering `Resume::Future` awaits the
host timer (supporting `asyncio.create_task`, `asyncio.gather`, cancellation,
arbitrary Python `result` objects and snapshots), answering
`Resume::Value(HostValue::None)` yields one event-loop turn, and answering
`Resume::Error` raises in Python.

The remaining ambient state is configurable:

- `set_wall_clock(Some(Box::new(|| secs_since_epoch)))` is what `time.time()`
  and `datetime.now()` read. The default is the system clock;
  `wasm32-unknown-unknown` has none, and `None` makes the readers raise
  `RuntimeError`. `time.sleep` advances this session's clocks without waiting.
- `set_entropy(Some(Box::new(|buf| ...)))` feeds `os.urandom`, unseeded
  `random`, `SystemRandom` and `uuid4`. The default is OS randomness.
- `set_local_timezone(Some(tzif_bytes))` sets the zone for `time.localtime`
  and naive `datetime` conversions. The default is UTC. Snapshots carry it.
- `set_zone_source(Some(Box::new(|key| ...)))` serves `zoneinfo.ZoneInfo(key)`:
  return the zone's TZif bytes, for example
  `std::fs::read(Path::new("/usr/share/zoneinfo").join(key)).ok()`, or
  `None` for an unknown key. Keys arrive validated as CPython validates them.
  Without a source only `ZoneInfo('UTC')` loads. The source is not session
  state, but the zones a session loaded are: a restored session answers
  them from its cache with or without a source.

## Driving a session

For the common case, a `HostHandler` answers each stop, and `Session::drive`
resumes the session until the cell completes or raises, or the handler
returns `Step::Stop`:

```rust
# use micro_monty::*; fn main() -> Result<(), Box<dyn std::error::Error>> {
# let engine = &Engine::new(EngineConfig::default()); let session = &mut Session::new(engine)?;
# let code = &engine.compile("x = 1\n", "cell.py")?; let budget = 1_000_000_u64; let _ = (engine, code, budget); let _ = {
use micro_monty::{Call, HostError, HostErrorKind, HostHandler, HostModule, HostValue, ParkReason, Resume, Session, Step};

struct Tools { lookup: u32 }

impl HostHandler for Tools {
    fn host_call(&mut self, _: &mut Session, call: Call<'_>) -> Step {
        Step::Resume(if call.function == self.lookup {
            Resume::Value(HostValue::Int(2))
        } else {
            Resume::Error(HostError::new(HostErrorKind::ValueError, call.name))
        })
    }
    // Optional; both default to Step::Stop.
    fn waiting(&mut self, _: &mut Session, calls: &[u64]) -> Step { /* Resume::Batch */ Step::Stop }
    fn parked(&mut self, s: &mut Session, reason: ParkReason) -> Step {
        s.set_fuel(Some(1_000_000));
        Step::Resume(Resume::Continue)
    }
}

let ids = session.define(&HostModule::untyped("", &["lookup"]))?;
let mut tools = Tools { lookup: ids[0].id };
# let code = &engine.compile("lookup('apple') * 3", "cell.py")?;
let progress = session.run(&code, &mut tools)?;   // start + drive
# let Progress::Complete(Some(c)) = progress else { panic!("{progress:?}") };
# assert_eq!(c.repr, "6");
# }; Ok(()) }
```

- **The session is lent to the handler at each stop**, so it can snapshot
  it, refuel it or look up ids before it answers. `Step::Stop` makes `drive`
  return that `Progress` unchanged. A wrong answer is a `ResumeError`, and
  the session stays at that stop.
- **`AsyncHostHandler` with `run_async`/`drive_async`** is the same for
  async hosts, on any executor. Handler methods return `BoxFuture<'_, Step>`
  (a pinned, boxed `Send` future), so a tokio host can await a tool call
  before it answers.
- **Fuel slices keep the executor responsive.** The async driver runs the
  cell in slices of `ASYNC_SLICE_FUEL` (10,000) fuel units: when a slice
  runs out, the future wakes itself and returns `Pending`, and the next poll
  continues where it parked, so sessions on one thread interleave. Slicing
  does not change the session's fuel budget, which is charged exactly; only
  its own exhaustion reaches `parked`.
- **A collection step ends a slice too.** `drive_async` turns on
  `Session::set_gc_yield`: a slice also ends after a safepoint that ran a
  step of a garbage collection, which charges no fuel. A host that slices
  with `set_fuel` itself can turn it on too; a `Fuel` park with fuel left is
  such a yield. It changes no results and is not in a snapshot.

Neither handler needs a feature or a dependency; `drive` takes
`&mut dyn HostHandler`.

**After the setup, say so.** A host that prepares each session before its
first cell (defines host functions, runs a bootstrap cell that defines
helpers or imports modules) calls `session.setup_done()` once that is
done, and again after a setup it runs again following `reset()`. When a
cell starts, the session frees the code no function refers to any more,
with a full collection, once enough code was loaded since it last did
(docs/spec.md §11, "Session lifetime"); a setup's code is in use for the
whole session, so counting it only makes that collection run during the
first few cells and free nothing. `setup_done` takes the code loaded so
far out of the count, and collects the session in full, uncharged, as
`SessionTemplate::capture` does, so the garbage the setup left is freed
once, before the first cell: `reset()`, the setup and `setup_done()` then
leave what a new session, the same setup and `setup_done()` leave, and
what a `reset_to` of a template captured after them leaves. It keeps the setup's code: that stays charged to the memory
limit, and if a cell later drops part of it (`del helper`), the next
reclamation frees it. The mark is
part of a snapshot: a session restored from an image taken after the call
(a template's `instantiate`, `reset_to`, `Engine::restore`) is marked as
the original was, and needs no call; one restored from an image taken
before it counts its code as the original did.

## Parking, deadlines and cancel

A cell parks at a safepoint: a call, a backward jump, a step of a long
native operation, or a check the compiler puts in long straight-line code.
The engine looks at the fuel, the deadline and park requests every 256
safepoints, or at every one once less fuel than that is left, so a park
request or deadline is noticed within 256 calls or loop iterations.
`Session::fuel()` read from a host call is the fuel as of the last look; at
a park it is exact. Parking works at any depth and in any frame kind,
including generators, coroutines, dunders and comprehensions. Every frame
stays in the arena, so parking costs nothing and `Resume::Continue`
continues exactly where the cell stopped.

| Reason | Trigger |
|---|---|
| `ParkReason::Fuel` | fuel ran out: call `set_fuel(Some(n))`, then `Continue`. With `set_gc_yield(true)`, also after a collection step, with fuel left: `Continue` as is |
| `ParkReason::Deadline` | `set_deadline`'s instant passed |
| `ParkReason::Requested` | `ParkHandle::request()` from any thread (`session.park_handle()`, `Send + Clone`), or `request_park()` |

`Session::cancel()` ends a stopped cell (parked, at a host call or waiting)
without running more of it. No `finally` blocks run and pending futures are
dropped. Globals keep what the cell assigned, so the session stays usable. To
stop a cell running on another thread, request a park, then cancel the
parked cell.

A park request stays until a cell parks for it. Neither `start`, `cancel`
nor `define` drops it, so a host that requests a park and then sees the cell
end on its own gets one more `Parked { reason: Requested }` from the next
cell, and answers it with `Continue`. `Session::phase()` says what the
session is stopped at (`Idle`, `HostCall`, `Waiting` or `Parked`), and so
which `Resume` it takes. `Session::pending()` re-reports the stop itself, as
`start` or `resume` reported it (a host call with its id, function, name and
arguments, the calls still pending, or the park reason); `None` between
cells. Snapshots carry it, so a restored session says which call it waits
for and with what arguments.

## Messages for models

What a model reads after a failure decides its next attempt, so the engine
keeps CPython's wording and adds a sentence where the sandbox differs.

**Redirect messages.** An import of something micro-monty does not have
keeps CPython's `No module named 'x'` and adds, in the report only (not in
`str(e)`, like CPython's "Did you mean"), one sentence for its group. The
`OsHooks` sentence ends the refused hook's own message, so `str(e)` carries
it too.

| `HintGroup` | Covers | Default sentence |
|---|---|---|
| `DataLibraries` | `numpy`, `pandas`, `scipy`, `sklearn`, `polars`, `pyarrow`, `matplotlib`, `seaborn`, `sympy`, `networkx`, `torch` | micro-monty runs a Python subset without third-party packages; use lists, dicts and the math, statistics, csv and json modules, or a tool |
| `Network` | `requests`, `httpx`, `aiohttp`, `urllib3`, `urllib.request`, `urllib.error`, `http`, `socket`, `ssl`, `smtplib`, `ftplib`, `websockets` | There is no network in this sandbox; call a tool to fetch data |
| `Processes` | `subprocess`, `multiprocessing`, `threading`, `_thread`, `concurrent`, `signal`, `pty` | There are no processes or threads in this sandbox; run commands with a tool, and run tool calls concurrently with asyncio.gather |
| `Filesystem` | `shutil`, `glob`, `zipfile`, `tarfile`, `gzip`, `bz2`, `lzma`, `sqlite3`, `pickle`, `shelve`, `fileinput` | There is no filesystem in this sandbox; read and write files with a tool |
| `Timezone` | `dateutil`, `pytz`, `tzdata` | Use zoneinfo.ZoneInfo, or datetime with timezone.utc or fixed timedelta offsets |
| `Validation` | `pydantic`, `attrs`, `attr`, `marshmallow` | Use dataclasses |
| `Yaml` | `yaml`, `ruamel` | Use json, or tomllib for TOML |
| `HtmlParsing` | `bs4`, `lxml`, `html5lib` | Use re and str methods on the text, or a tool |
| `XmlEmail` | covers no modules; its key stays for hosts that set it | micro-monty does not bundle '{module}'; use re and str methods on the text, or a tool |
| `NotEnabled` | a bundled module whose `mod-*` feature this build leaves out | '{module}' is not enabled in this build of micro-monty |
| `Asyncio` | a name `asyncio` lacks; its streams get `Network`, and `create_subprocess_*`, `to_thread`, `run_coroutine_threadsafe` get `Processes` | micro-monty's asyncio has ALL_COMPLETED, Barrier, ... ; pass coroutines to asyncio.gather (the list is generated) |
| `OsHooks` | a refused OS hook (`open`, `Path.*`, `os.environ`, `tempfile`) | Use a tool for files, environment variables and commands |

`Session::set_hint(group, Some(text))` replaces a sentence (`{module}`
stands for the module), `Some("")` drops it and `None` restores the
default; a code-mode host might say "use the nested tools". The choice is
session state: it survives `reset` and snapshots.

**Did you mean.** A missing module attribute gets CPython 3.14's
suggestion (`AttributeError: module 'json' has no attribute 'lods'. Did
you mean: 'loads'?`), for bundled and host modules alike, and so does
`from json import lods`.

**Did you forget to import.** A `NameError` for the name of a module
`import` finds in this build (a bundled module whose feature is on, or one
the session's stdlib adds) ends its report with CPython 3.14's `. Did you
forget to import 'json'?`, after its "Did you mean" when one applies
(`Did you mean: 'jsons'? Or did you forget to import 'json'?`). A name of
a module the sandbox leaves out (the `Network`, `Processes` and
`Filesystem` groups above) gets the sentence its import would add instead
(`NameError: name 'subprocess' is not defined. There are no processes or
threads in this sandbox; ...`), as the host set or blanked it; the
third-party clients of `Network` (`requests`, `httpx`, `aiohttp`,
`urllib3`, `websockets`) get it too, where CPython adds nothing. Any other
name gets no module sentence, so a hint never leads to an import that
fails: CPython names every one of its 297 `sys.stdlib_module_names`, and
the ones micro-monty cannot import and does not redirect (`cmd`,
`argparse`, `weakref`, `inspect`, ...) get none here: 213 with the default
module set, which leaves out `ast`, `unicodedata` and `uuid`, and 210 with
`mm`'s \[M\]. Nor does a bundled module whose feature is off.

**JavaScript-ism hints.** When a cell raises a `SyntaxError` whose line
contains common JavaScript syntax (`const`/`let`/`var` assignments, `function`
declarations, `=>`, `===`/`!==`, `&&`/`||`, leading `//` comments, backtick
template literals, or `import(...)`), `CompileError::rendered` appends a
`Hint: This is Python, not JavaScript; ...` line while `CompileError::message`
stays CPython-exact. Likewise, an undefined `null`, `undefined`, `console` or
`JSON` `NameError` appends a short Python hint to the rendered traceback only.

**Did you forget 'await'.** A `TypeError` or `AttributeError` raised
because a coroutine, a host future or an `asyncio.gather` was used where a
value was expected keeps CPython's message and adds `. Did you forget
'await'?` to the report's last line, as the redirect sentences are added:
`PyException::traceback` and `traceback.format_exception*` show it;
`str(e)`, `e.args` and `PyException::message` are CPython's. The engine
decides when the report is rendered, from the message of a `TypeError` or
`AttributeError` itself (not a subclass's): the message must be one of
CPython's in which `coroutine`, `Future` or `_GatheringFuture` is the
wrong value's type, and at most 256 bytes long (decided before the
message is read, so a long message costs nothing).

| CPython's message | Raised by, for example |
|---|---|
| `'T' object is not subscriptable` (iterable, callable, has no attribute 'x', ...) | `coro['k']`, `for x in coro`, `coro()`, `coro.get('k')` |
| `object of type 'T' has no len()` | `len(coro)` |
| `argument of type 'T' is not a container or iterable` | `1 in coro` |
| `cannot unpack non-iterable T object` | `a, b = coro` |
| `Object of type T is not JSON serializable` | `json.dumps(coro)` |
| `type T doesn't define __round__ method` | `round(coro)` |
| `can't concat T to bytes` | `b'a' + coro` |
| `unsupported operand type(s) for +: 'T' and 'int'` (either side), `bad operand type for unary -: 'T'` | `coro + 1`, `-coro`, `abs(coro)` |
| `'<' not supported between instances of 'T' and 'int'` (either side) | `coro < 1` |
| `can only concatenate str (not "T") to str` (list, tuple) | `'n: ' + coro` |
| `sequence item 0: expected str instance, T found` | `','.join([coro])` |
| `unsupported format string passed to T.__format__` | `format(coro, '>3')` |
| `descriptor 'upper' for 'str' objects doesn't apply to a 'T' object` | `str.upper(coro)` |
| `..., not 'T'` or `..., not T` | `int(coro)`, `json.loads(coro)`, `'ab'[coro]` |
| `..., got 'T'` or `..., got T` | `re.search('a', coro)`, `async for x in coro` |
| `... of type 'T'` | `'x' * coro`, `iter()` of a class whose `__iter__` returns a coroutine |
| `cannot convert 'T' object to ...` | `bytes(coro)`, `bytearray(coro)` |
| `...: a 'T' object cannot be passed to the host` | `tool(tool())` |

A `Task`, an async generator (which `async for` iterates), a type wanted
(`a coroutine was expected`, `asyncio.wait(coro)`'s `expect a list of
futures, not coroutine`), a parameter, keyword or attribute named
`coroutine`, a class whose name merely contains one of the three names
(`MyFuture`) and a subclass's message get none. Messages that name the
wrong value without one of these templates get none either:
`ord(coro)`, `datetime.timedelta(seconds=coro)` and three-argument
`pow(coro, 2, 3)`. Three false positives remain: a typo of an awaitable's
own method (`fut.set_resul`, where CPython's "Did you mean" is not shown
either), an instance of a user class named `Future`, and a program's own
`raise TypeError("'coroutine' object ...")`. Using a coroutine where
any object will do raises nothing, so it cannot be hinted: an f-string
(`f"{coro}"`), `str(coro)` and `print(coro)` show `<coroutine object ...>`
(and the cell ends with the "never awaited" warning below). The sentence
cannot be replaced or blanked.

**Coroutines never awaited.** When a cell completes or raises, the engine
writes `<sys>:0: RuntimeWarning: coroutine 'fetch' was never awaited` to
stderr for each coroutine or host future of the cell that was never
started, scheduled or awaited. It is a scan at the end of the cell, not a
finalizer, so it does not depend on GC timing.

**What already ran.** `Session::call_log()` lists the host calls of the
running cell, or of the last one, as `HostCallRecord { call, function,
name, status }` in call order. `CallStatus` is `Returned`, `Raised`,
`Pending` or `Abandoned` (the cell ended before an answer). `start` and
`reset` begin a new log, call ids keep counting up across both, and
snapshots carry the log, so a host can tell the model which calls
ran before a failure and are not undone.

**Environment summary.** `Engine::environment()` returns a few lines for a
prompt, generated from the build: the modules that import, what is never
available, the asyncio surface, the limits and the calling conventions.
`Session::environment()` gives the session's own limits (a restored
session's memory limit and recursion depth may be smaller) and what is
left of its fuel total.
Add `Session::stubs()` for the host's own functions.

**The error report.** `PyException::traceback` is what a host shows the
model for an uncaught error (`message` is `str(e)`, for classifying it).
Its contract:
1. CPython 3.14's shape: the header, each frame as `File "...", line N,
   in f` with its source line and carets, `ExcType: message` last, both
   chaining forms, and `add_note` notes after the message
   (`conformance/own/575`, compared with CPython).
2. The same text for the same failure in every run, parked, snapshotted
   or restored (the durability gate compares the own cases' reports).
   What can differ: an address-derived value in a message (a default
   `<X object at 0x…>` repr, `id()`), and where a report is cut when
   rendering passes the deadline (`truncated` is then set).
3. About the program only: the cell's frames down to the line that
   failed. A host call's error shows the calling line and the host's class
   and message, sync or awaited, in `asyncio.run` or a task; no frame of
   the prelude, the bundled stdlib or the engine shows, where CPython would
   show the stdlib's own frames (`json/decoder.py`, `asyncio/runners.py`).
4. Bounded: identical consecutive lines collapse to `[Previous line
   repeated N more times]`, as in CPython; a cycle of functions or a long
   chain of distinct ones does not (a three-function cycle at the default
   recursion limit renders about 92 KB), and the text limit
   (`Session::set_text_limit`) bounds the whole report and sets
   `truncated`. `TextCut::Head` keeps the beginning, so a cut report loses
   its `ExcType: message` line; `TextCut::HeadTail` keeps the beginning and
   the end, which is that line unless notes follow it. Rendering stops
   past eight times the text limit (at least 1 MiB): under `HeadTail`,
   frames, notes and chained exceptions stop at a quarter of that, the
   text says `... [more omitted]` there, and the report still ends with
   the last `ExcType: message` line and its notes.
5. Named by the embedder: frames show the file name each cell was compiled
   with (`File "<cell 3>", line 2`), also for a function defined in an
   earlier cell.

**Long results.** A completion's `repr` and `str` are cut at the text limit
(1 MiB by default, or the memory limit if that is less): `TextCut::Head`
keeps the beginning, `TextCut::HeadTail` both ends around `... [N bytes
omitted] ...`, and a list, tuple, dict or record keeps its shape
(`[{'id': 0}, {'id': 1}, ...(+998 items)]`). `Completion::value` keeps the
whole `HostValue`, so the host can store it and hand the model a reference.
`PyException::message` and `traceback` are bounded the same way (and
rendering also stops when the deadline passes); `truncated` is `true` when
either was cut. A report under the limit is exactly CPython's.

## Session templates

A template is a session saved after its setup (host definitions, a
bootstrap cell, common imports) and restored for each new session:

```rust
# use micro_monty::*; fn main() -> Result<(), Box<dyn std::error::Error>> {
# let engine = &Engine::new(EngineConfig::default()); let session = &mut Session::new(engine)?;
# let code = &engine.compile("x = 1\n", "cell.py")?; let budget = 1_000_000_u64; let _ = (engine, code, budget); let _ = {
let mut setup = Session::new(&engine)?;
setup.define(&HostModule::untyped("fs", &["read"]))?;
// Load the modules, then delete the names: instances see clean globals.
setup.start(&engine.compile("import json, zoneinfo\ndel json, zoneinfo\n", "setup.py")?);
let template = SessionTemplate::capture(&engine, &mut setup)?;   // between cells
let mut session = template.instantiate()?;   // a restore, not a re-run
session.set_fuel(Some(budget));               // the first cell's budget; then the list below
# let probe = engine.compile("'json' in globals()", "probe.py")?;
# let Progress::Complete(Some(c)) = session.start(&probe) else { panic!() };
# assert_eq!(c.repr, "False");
# }; Ok(()) }
```

Instances are independent: a change in one is invisible to every other, and
templates are `Send + Sync`. `image()` and `from_image` store a template
and load it back in a process of a build with the same build id.
`from_image` checks the bytes in full, checksum included, as
`Engine::restore` does; after that, and after `capture`, `instantiate` and
`reset_to` read the template's own copy without the checksum or the
validation walks. They do not detect that copy changing in memory later
(a hardware fault); a host that needs that keeps the image and calls
`Engine::restore` on it instead.

**Rules for the setup:**

- **Leave no names behind** (`del` after `import`). Otherwise a cell that
  forgets `import asyncio` works from the template and fails in a fresh
  session.
- **Reseed `random`** with a `random.seed()` cell after `instantiate()` if
  the setup loaded it, directly or through `statistics` or `uuid`.
  Otherwise every instance draws the same numbers.
- **Capture with the clock the instances use:** `time` keeps import-time
  readings, so an earlier clock makes `monotonic()` stand still.

**Not in the image**, as after any restore: the host-side settings (pass a
`SessionSettings` to `instantiate_with(settings)`; `instantiate()` uses the
defaults), the deadline and `park_handle()` (take it again), and a cell
budget other than the engine's `Limits::fuel`. **Kept in the image:**
module dunders, `set_last_expr_value`, `set_host_args`, `set_text_limit`,
`set_hint`, `set_local_timezone`, host definitions, what is left of the
fuel total and the limits (the memory limit and the recursion depth
become the smaller of the image's and the restoring engine's).

**Invalidation.** A template image carries the build id like any snapshot,
and a build with another id refuses it (`SnapshotError::Incompatible`).
Rebuild templates from their setup code whenever the build id changes
instead of draining them. Key them by build id and setup code, not by their
bytes: captures differ where imports read the clock or entropy. A template
written natively restores on both wasm targets of the same build id.

`capture` collects the setup session first (in full, uncharged), so the
template holds none of the garbage the setup left: every session made from
it reads the whole image. `setup_done` runs the same collection, and a
capture right after it does not collect again.

**Say the template is the setup.** Call `session.setup_done()` before
capturing the template ("Driving a session"). The template holds the
mark, so every session made from it with `instantiate()` and every
`reset_to` starts marked. A template captured without the call counts
all its code as loaded since it last freed dead code, and each session
made from it starts with a full collection that frees nothing.

The wasm hosts offer the same capture, instantiate and reset operations
within a guest instance; see [WebAssembly hosts](#webassembly-hosts).

**Resetting to a template.** A host that resets a session and runs the same
setup before every cell (a presentation whose cells start fresh) calls
`session.reset_to(&template)` instead: the setup's state is restored into
the session it already holds, so its output callback, clock, entropy,
deadline, park handle, limits, fuel total, host arguments and hint
overrides stay as a reset leaves them, and call ids and `Task-N` names
continue; the setup's recursion limit and call log are restored with
the session's call ids. As after `reset`, nothing earlier cells loaded
stays, and a template captured after `reset()` and the setup is the one a
new session and the setup give: the next cells report, are charged and
spend fuel as after `reset()` and a rerun of the setup. A setup that reads the clock or entropy
(`import random`, `time.time()`) would give every cell the captured values:
`Session::outside_reads` tells a host when its setup did. The session must
have the limits, host definitions and local time zone the template was
captured with; otherwise `reset_to` returns `SnapshotError::Mismatch`.
Every error leaves the session as it was.

**Recipe: keep one template per tool set.** Define the host functions and
run the helper cell once, then capture the setup; the wasm hosts have the
same template API (ABI 3, "Session templates in wasm"). Reuse a session
with `reset_to` before each isolated cell. In a native code-mode fixture,
`instantiate` from the configured template instead of rebuilding the setup
took setup from 56.8 to 20.6 µs \[M\].

```rust
# use micro_monty::*; fn main() -> Result<(), Box<dyn std::error::Error>> {
# let engine = Engine::new(EngineConfig::default());
let mut setup = Session::new(&engine)?;
setup.define(&HostModule::untyped("fs", &["read"]))?;
let helper = engine.compile(
    "def read_config():\n    import fs\n    return fs.read('config')\n",
    "setup.py",
)?;
assert!(matches!(setup.start(&helper), Progress::Complete(_)));
let template = SessionTemplate::capture(&engine, &mut setup)?;

let mut session = template.instantiate()?; // once per reusable session
// Before each isolated cell:
session.reset_to(&template)?;
session.setup_done();
# let cell = engine.compile("read_config()", "cell.py")?;
# assert!(matches!(session.start(&cell), Progress::HostCall { .. }));
# Ok(()) }
```

**Recipe: warm only what the profile uses.** For a native tool set that
runs awaited calls, run a no-op event loop in the helper cell before
capture rather than just importing `asyncio`:

```python
import asyncio
async def _warm():
    pass
asyncio.run(_warm())
del _warm, asyncio
```

In the awaited-call fixture, the sequential and fan-out cells took 27.7
and 33.6 µs after the no-op run, vs. 63.9 and 69.1 µs after import alone;
resetting to the warmed template added about 39 µs \[M\]. For a JSON-heavy
profile, `import json` before capture took the fresh JSON fixture from
346.7 to 254.6 µs end to end, but added 13,494 B to the template and
11.2 µs to its restore \[M\]. Leave it out of profiles that rarely use JSON.

**When it pays.** With a warm module cache, instantiating a template that
imported json, asyncio, re, collections and datetime takes about 1.1 ms,
and one with decimal, statistics, zoneinfo, html.parser and tomllib about
2.7 ms \[M\]. Use one when most cells import its modules, especially heavy
ones: a broad template made the code-mode suite's median cell slower (2.1
→ 4.6 ms), because most cells import only `json` \[M\]. There is no pool:
instantiate on demand, or keep spares on your own executor.

## Snapshots

```rust
# use micro_monty::*; fn main() -> Result<(), Box<dyn std::error::Error>> {
# let engine = &Engine::new(EngineConfig::default().with_limits(Limits::default().with_fuel(Some(1_000))));
# let session = &mut Session::new(engine)?;
# let code = engine.compile("n = 0\nwhile n < 5000:\n    n += 1\n", "loop.py")?;
# assert!(matches!(session.start(&code), Progress::Parked { reason: ParkReason::Fuel }));
# let _ = {
let bytes: Vec<u8> = session.snapshot()?;     // any time the session is not running
// Host-side settings are not saved: give them to the restore.
let mut settings = SessionSettings::default();
settings.output = Some(Box::new(|_, t| print!("{t}")));
let mut session = engine.restore_with(&bytes, settings)?;  // any process, same build id
let progress = session.resume(Resume::Continue)?;  // or whatever the cell was stopped for
# assert!(matches!(progress, Progress::Parked { reason: ParkReason::Fuel }));
# }; Ok(()) }
```

A snapshot is the session's exact image: the heap as it is (garbage and
the collector's progress included), code, frames, tasks, pending host calls
with their ids, globals, limits and settings. Taking one changes nothing in
the session, and a restored session goes on as the original does: the same
output, outcomes and fuel, near the memory limit too. Restore validates every
structure before use (bounds, block headers, bytecode, frame states) and
charges the result against the restoring engine's memory limit
(`TooLarge`). The image can be larger than the live state: it includes
objects not yet collected, so a restore can collect them at the same point.

The host still owns some state, because no engine can make it durable:

- Output: what was printed before the snapshot stays printed.
- In-flight host calls: a restored session waits for the same `call` ids,
  and `pending()` reports the call it is stopped at, with its arguments.
  Whether the side effect already happened is the host's to know.
- Host-side settings: the output, clock, entropy and zone source
  callbacks, the text cut and `int_bits_text` are a [`SessionSettings`]
  value, which `Session::new_with`, `Engine::restore_with` and
  `SessionTemplate::instantiate_with` take. Build it in one function and
  pass it to each (`restore` uses the defaults: no output, no zone source).
  Set the deadline and take the park handle again.
- Work done after the snapshot is redone after a restore.

### Storing snapshots

Images are not compressed, and the engine writes only full images. Make
them small where you store them:

1. **Get the base image once per build:** a fresh session's snapshot, with
   nothing run in it.

   ```rust
   # use micro_monty::*; fn main() -> Result<(), Box<dyn std::error::Error>> {
   let base = Session::new(&Engine::new(EngineConfig::default()))?.snapshot()?;
   # assert_eq!(base, Session::new(&Engine::new(EngineConfig::default()))?.snapshot()?);
   # assert_eq!(&base[10..42], build_id().as_slice());
   # Ok(()) }
   ```

   It is byte-identical across processes and targets for the same build
   \[M\] (on mm-wasm: `mm_session_new` with default options, then
   `mm_snapshot`). Store it, or regenerate it at start-up.
2. **Compress each image with zstd level 1, the base as a raw prefix and the
   frame checksum on**: `ZSTD_CCtx_refPrefix` / `ZSTD_DCtx_refPrefix` in
   libzstd, `zstd -1 --check --patch-from=base.mmsnap` on the command line.
   Decompress with the same base. zstd-1 alone shrinks parked sessions about
   3.6× and large heaps of small dicts 17–19× \[M\]; the base prefix makes
   small parked sessions another 1.3–1.4× smaller (code-mode parks' median
   102.8 KB → 19.7 KB) \[M\].
   For parks from a native tool set, use the configured template's
   `image()` as the shared prefix instead. One fixture's park went from
   69,578 to 9,454 B (excluding the shared base and envelope), at about
   120 µs to compress and 41 µs to decompress \[M\].
3. **Store with each blob:** the codec, the engine build id
   (`micro_monty::build_id()`, `mm_build_id`) and the hash of the exact
   base bytes, plus the full-image length. A raw-prefix frame does not
   record its base, and the build id alone does not identify a configured
   template. Verify the base hash, bound the decoded length before
   allocating, and check the resulting length against the stored length.
   Pass the decoded bytes to the normal checked restore (`Engine::restore`
   natively) so the checksum, structure and limits of the full image are
   still checked.
4. **Optional:** a zstd dictionary trained on your own parks, used together
   with the base, reached 8.1× against the full image on held-out code-mode
   parks, against 4.0× for zstd-1 alone \[M\]. Version it per build like
   the base.

An image's build id is its bytes 10..42 (after the 8-byte magic and the
2-byte format version). With the frame checksum on, zstd refuses a frame
decoded with the wrong base \[M\]; without it, `Engine::restore` refuses
the wrong bytes on the image's own checksum (`SnapshotError::Corrupt`).

**Authenticating persisted snapshots.** The image's built-in checksum catches
accidental corruption, and `Engine::restore` performs full structural
validation as defense in depth, but the engine has no crypto dependency and
does not carry keys. If snapshots leave trusted process memory (disk, object
storage, cache, or network), wrap the compressed blob in an AEAD cipher
(AES-256-GCM / ChaCha20-Poly1305) or HMAC-SHA256 using
`micro_monty::build_id()` (plus session/tenant id and base-image hash) as
associated data, and verify the tag before decompressing or calling
`Engine::restore`. Reserve trusted/template restoration strictly for images
kept in trusted memory or verified by such a host MAC.

### Compatibility: the build id

A snapshot carries a 32-byte **build id**: a hash of what the image's
meaning rests on (the snapshot format and codecs, the engine's declared
layouts, its tables, the prelude's and enabled stdlib modules' bytecode,
the stdlib features, and what `Session::define` generates; spec §9.3).
It does not cover the version or other function bodies: two builds that
differ only there share an id and restore each other's snapshots.

A snapshot restores only on a build with the same build id.
`Engine::restore` returns `SnapshotError::Incompatible { format, build_id }`,
naming the image's format version and build id, otherwise.
`micro_monty::image_build_id(&image)` reads the id without restoring, and
`SNAPSHOT_FORMAT` is this build's format. Snapshots are never migrated, and
source is never re-run to rebuild state.

- Pin the micro-monty revision and features of anything that must read
  your snapshots, and store `micro_monty::build_id()` beside each one.
- Stdlib features are part of the id. `mm` enables the four opt-in modules
  (`uuid`, `unicodedata`, `html.entities`, `ast`), so its id differs from a
  default build's. Cargo unifies features across a build, so a binary built
  together with `mm` gets mm's modules and mm's id.
- `mm version`, `mm-cell-worker --version` and the wasip1 `roundtrip`
  example print the id. Release notes list it for every shipped binary.
- Corruption and truncation are `SnapshotError::Corrupt`, never a panic. The
  stop the header names (idle, a host call, a wait, a park) must match the
  VM (`Corrupt { what: "stop" }`), and a waiting image must answer every
  pending call (a cancelled future counts). An engine panic while restoring
  is `SnapshotError::Internal`: the image may be sound, so keep it.

### Upgrading: drain old builds

An upgrade that changes nothing the build id covers keeps the id, and its
old images restore on the new build. When the id changes, drain:

1. Store each image with its build id (bytes 10..42 of the image,
   `micro_monty::build_id()`, `mm_build_id`).
2. On upgrade, start new sessions on the new build and keep the old build
   loaded or installed, keyed by build id.
3. Restore each stored image on the build its id names. When every image of
   the old build has completed, been cancelled or been given up, retire it.
4. An image whose build is no longer available (or that fails with
   `SnapshotError::Incompatible`) is a crashed cell, an unknown outcome the
   host reconciles: do not retry it on another build or re-run its source.

Ways to keep the old build:

- **wasm:** one `mm_wasm_host::Runtime` (or `hosts/js` `Runtime`) holds
  several guest modules keyed by build id. `Runtime::load` adds one and
  makes it current for new sessions, `Runtime::restore` picks the module
  the image's id names (`Error::UnknownBuild(id)` when none is loaded), and
  `Runtime::unload` retires a drained build. An old build is an old `.wasm`
  file.
- **Native, in-process:** a process links one micro-monty, so keep the old
  host binary (or the old `mm-cell-worker`) running or installed beside the
  new one, and route old images to it until they drain.
- **Native, through the old build's wasm guest:** native and wasm builds of
  one revision and feature set share a build id, so a native host can drain
  old snapshots under `mm-wasm-host` with each shipped build's guest.

**Carrying an idle session instead.** Between cells, a host can move a
session to a new build in ordinary cells, with no snapshot: export the
globals as records on the old build and rebuild them on the new one.
`conformance/codemode/real/carry.py` is the reference; its README says how,
and what does not carry (lambdas, closures, class instances, coroutines,
generators, tasks: drain those sessions). It carries 1,136 of 1,136 recorded
code-mode cells from v0.0.1 with their output unchanged \[M\].

### Cross-target restore

Nothing in the build id depends on the target, so a snapshot written on
one target restores on another with the same id:

- The ids agree across x86_64 Linux, aarch64 Linux and wasm32 \[M\], and
  images restore across native, wasip1 and unknown-unknown in every
  direction (`crates/mm-wasm-host` tests; `cargo xtask durability
  --cross-target` continues every own case's parks on the other target).
  The format is explicit little-endian; guest counts and lengths are 64-bit
  on every target (`sys.maxsize` is `2**63 - 1` on wasm32 too).
- Memory accounting charges native struct sizes, which differ between 32-
  and 64-bit targets, so a session near its limit on wasm32 can be
  `TooLarge` on a 64-bit target; leave headroom. Text and host-argument
  limits clamp to the 32-bit range on wasm32. On `wasm32-unknown-unknown`,
  set the wall clock and entropy again after restoring.

## Embedding guarantees

What a host running sessions in its own process can rely on, each tested.

**Panics: build with `panic = "unwind"`.** No guest input should panic:
clippy denies `unwrap`, `expect`, `panic!` and `todo!` in engine crates,
and the libFuzzer targets in `fuzz/` look for the rest. If an engine bug
panics anyway, then with unwinding the facade catches it and poisons that
session (every later call returns a `SystemError`, `is_poisoned()` is
true), and every other session keeps working (`tests/panics.rs`). This
workspace's `panic = "abort"` and the shipped `panic=immediate-abort`
(spec §6) kill the whole host instead. Builds for a wasm runtime or a child
process, where that boundary contains the fault, can keep them; an
in-process embedder sets:

```toml
[profile.release]
panic = "unwind"
```

**A bounded Rust stack.** Running code keeps its nesting in the arena, and
walks over nested data use explicit stacks, raising `RecursionError` at the
depth limit. Parsing and compiling recurse natively, bounded by the nesting
limit ([Code size limits](#code-size-limits)): compiling at that limit
needs 650 KiB of thread stack in release and 3.7 MiB in debug, running a
session 40 KiB \[M\]. Give threads that run sessions at least 256 KiB and
threads that compile at least 1 MiB in release builds.

**Guest-driven allocations are charged to `Limits::memory`.** The arena,
code, frames, scheduler tables, collector scratch, host-module definitions
and the `HostValue` trees of host-call arguments and completions reserve
from the session budget before they allocate, and fail with `MemoryError`
(spec §11). `Session::compile` reserves 512 bytes per source byte + 16 KiB.
Not charged, but bounded otherwise: `Engine::compile` (at most 512 bytes per
source byte + 8 MiB \[M\]; compile model-written cells with
`Session::compile`), snapshot buffers (`snapshot_with_limit`) and output
(your callback).

**The Rust heap stays within 2.5 × `Limits::memory` + 16 MiB while a cell
runs, for any guest input.** That is the arena, about one transient native
copy of the largest value a native reads, and fixed tables. The measured
worst case is 2.01 × the limit over 73 probes at 16, 64 and 256 MiB \[M\];
the release gate and allocation-sensitive dev-tier changes replay them with
a counting allocator, and the `memory_bound` fuzz target searches for inputs
that break the bound.
Writing or restoring a snapshot holds the image once on top: at most the
limit + the image + 16 MiB \[M\]. Give a wasm instance about 3 × the session
limit + 16 MiB of linear memory, which covers both; a guest that runs out
of linear memory aborts instead of raising `MemoryError`.

**The module cache is the Engine's.** The first session of an `Engine` that
imports or restores a bundled module decodes its bytecode, which the Engine
keeps for every later session of it and its clones, on any thread. A
restore decodes a bundled module's instructions only when its code first
runs, so a process or wasm instance that restores on a fresh `Engine`
unpacks the instructions of the modules a session reaches, not of every
module it imported. A session is charged the same with the cache cold,
warm or off, and whether its bundled code is decoded yet or not, so its
results do not change (`tests/sessions.rs`). The cache lives outside every
session's limit, up to `Engine::with_module_cache(config, max_bytes)`
(`Engine::new`: `DEFAULT_MODULE_CACHE`, 8 MiB; 0 turns it off; past it a
session keeps its own copy). `Engine::module_cache_bytes()` reports its
size, host code included; sizes and savings are in spec §10.3.

**New sessions are copies.** On native targets the cache also keeps the
session an Engine's second `Session::new` built, for the limits it was
built with, and later sessions with those limits copy it instead of
building the builtins and prelude bindings again. A copy is the built
session exactly: the same image, charge and fuel, and nothing shared that
either can change. The kept session takes 109,888 bytes \[M\] outside the
cache's cap and `module_cache_bytes()`, and is freed with the Engine. A
process with one session keeps nothing; an Engine without a module cache,
or one whose sessions keep changing limits, builds each session. wasm
builds always build: each instance usually holds one session, and the
copy's code does not fit the size budget.

**Bound CPU with fuel slices.** Run cells with a fuel budget and resume them
slice by slice. On `Parked { reason: Fuel }`, read `Session::fuel_wanted()`
before granting more: it is non-zero when the next native operation (a
large int operation, a big-int builtin, one big-int addition or product of
`sum` or `math.prod`, `sorted` of a long list) parked
before starting because it needs more fuel than was left, and resuming runs
it whatever fuel is then set. A host that enforces a budget stops the cell
instead when the wanted fuel is more than the cell may still spend. Any
other native operation runs in bounded steps: a slice is overdrawn by at
most 2^21 + 2^17 units, and a park request or deadline waits at most about
50 ms at the default limits, with or without a fuel limit, on every
measured row \[M\]
(`crates/micro-monty/tests/steps.rs`).
The membership table for `str.strip(chars)` is built in steps and counts
against the same session memory limit as its inputs. So does the whitespace
index built by `strptime`'s ASCII native fast path for long data and formats.
The `strptime` rows do not cover the Python regex fallback for unsupported
formats, non-ASCII input, or parse errors.
Outside that bound are full garbage collections over a large heap, about
0.4 ms per MiB live natively and 1.3–1.6 times that on wasm \[M\]. So
is a greedy `re` repeat over an alternation with a group, such as
`re.match('(a|b)*c', s)`: ending a slice copies its backtrack stack, so
one native step grows with the input and passes the 50 ms bound from
about 300,000 characters, in this release and in 0.0.1 alike, with a
deadline or with fuel slices \[M\]. Possessive and atomic forms and
lookaheads (`(a|b)*+c`, `(?>(a|b)*)c`, `(?=(a|b)*)c`) stay bounded in
this release, and patterns like `^(?:(\w+),)*$` stay under the bound to
600,000 characters \[M\]. One
runs, uncharged, when a cell starts on a heap at its wall: the memory left
holds no fresh 1 MiB segment for a space whose free blocks are under an
eighth of the limit, or not the mark stack's next doubling, as a cell
that filled memory and dropped its data leaves it. At 256 MiB that start
takes 7–34 ms over garbage and 38–105 ms over live data natively \[M\]
(1.3–1.6 times that on wasm \[E\]), and it repeats at every cell start
while the heap stays at the wall, even when the cells succeed: with 256 MiB
filled by live strings and bytes, 200 cells of `n += 1` take 25.8–32.0 ms
a start, 6.9–7.1 s in all against 1.1–1.2 s without it \[M\]. A
session kept below its limit (90% of 256 MiB live: none in 200 starts
\[M\]) never pays it. Within one cell,
an `except MemoryError` handler that first drops the data that filled
memory (`xs = None`, or a fill inside a function the error left) can
allocate again: a list, tuple, set, dict or slice display, a string
operation or f-string, a lambda or `def`, `str`, `int` or `float` of a
number, str or bytes, a builtin exception and `str` of one made from such
values, an instance of a class without
`__init__` or `__new__`, a call of a Python function (its frame waits
too), the stack a builtin call needs (a builtin called first in a deep
function), and anything after such a call or a loop iteration, each waiting
once for a collection, charged as
below \[M\]. Any other first statement may still raise `MemoryError`
there, for example an instance of a class with `__init__`, `raise E`
without a call, a failing `assert`, `object()`, `range(5)`, `slice(1, n)`
or `import json` \[M\]. A handler that keeps the data has only the room the fill left,
which may be none: expect `MemoryError` again from anything it allocates,
and drop the data first. Ending the cell recovers in either case. Count
what a cell was charged from a fuel total (`set_fuel_total`; refuel with
`Some(n)`, not `None`), not granted fuel less `fuel()`, which stops at 0
and misses overdrafts; `hosts/js`'s driver does.

**A snapshot or restore is not a step.** `Session::snapshot` cannot park:
about 1.4 ms per MiB of image natively, under wasmtime and on V8 (about
250 ms at 170 MiB) \[M\]. A restore costs about as
much: 1.2–1.5 ms per MiB of small objects natively, 0.6–0.9 of large
blocks, up to 1.7 for a process's first restore \[M\] (wasm: spec §9.3).
A park request or deadline stops neither; a host timeout must not cover
them either: cutting one loses the image, and in wasm the instance.

**By target.** What bounds a cell's CPU and memory (spec §5.1, §11):

| | Native (the facade) | wasmtime (`mm-wasm-host`) | Node (`hosts/js`) | Cloudflare Workers (`hosts/js`) |
|---|---|---|---|---|
| Longest step between two safepoints | 50 ms at the default limits on every `Bounded` row of `tests/steps.rs`, with glibc and with musl \[M\] | about 1.5–3× native \[E\]; a park request not honoured within 100 ms + 0.75 ms per MiB of the memory limit (292 ms at 256 MiB), in wall time and in epoch ticks the guest runs through, traps the instance | no time bound: one step at most 102 ms at a 16 MiB limit, 1.7 s at 256 MiB \[M\] | as Node: 132 ms / 2.1 s \[M\] |
| Fuel overdraft per slice | at most 2^21 + 2^17 units | the same: fuel counts are identical across targets | the same | the same |
| Deadline | noticed at the next check, never inside one step | the same, plus the grace trap above | on `performance.now()`; only the platform stops one long step | never fires while a cell runs: the clock stands still during synchronous wasm, so fuel is the only CPU bound |
| Memory, `Limits::memory` = L | Rust heap at most 2.5 × L + 16 MiB | linear memory about 3 × L + 16 MiB; it never shrinks | as wasmtime | as wasmtime |
| Time per fuel unit, bench programs | 0.014–0.25 µs \[M\] | 0.032–0.47 µs \[M\] | 0.024–0.38 µs \[M\] | 0.029–0.45 µs in workerd \[M\] |

So CPU per cell on V8 is at most about a fixed part (compiling, imports: up
to 8 ms for the 22 code-mode tasks) + 0.5 µs × the fuel budget (the dearest
native, `str.upper`, takes 0.48 µs a unit in workerd \[M\]) + one native
step + a collection (5 ms at 16 MiB, 85 ms at 256 MiB) \[E\]. Results do not
depend on how a host slices the run: output, exceptions and values are the
same unparked, in fuel slices of any size and across restores on either
target (`cargo xtask durability`), except for a `MemoryError` a snapshot
moves in an operation not retried and for address-derived values such as
`id()` ([Other differences from CPython](#other-differences-from-cpython)).

### Many sessions in one process

The facade registers no global allocator and starts no threads. On glibc's
`malloc`, one thread per session is costly: each thread that allocates gets
an arena of its own (up to 8 per core), and freed memory stays in it. 64
sessions in one process, each on its own thread, replaying recorded agent
cells with about 14 MB of live engine heap among them \[M\]:

| Host allocator | RSS under load | RSS with no sessions left | Per-cell p99 |
|---|---:|---:|---:|
| glibc | 702 MiB | 609 MiB | 4.1 ms |
| glibc, `MALLOC_ARENA_MAX=2` | 333 MiB | 242 MiB | 280–400 ms |
| mimalloc | 418 MiB | 48 MiB | 3.8 ms |
| jemalloc | 385 MiB | 35 MiB | 3.8 ms |

Register mimalloc or jemalloc as the host binary's `#[global_allocator]`,
or run sessions on a fixed pool of threads (a session stopped on one thread
resumes on another), so the number of arenas follows the pool.

**On musl, register an allocator even for one session.** musl's `malloc`
maps every allocation of 128 KiB or more with its own `mmap` and unmaps it
when it is freed. The engine makes such allocations at every snapshot,
restore and large object, so each one costs page faults. The 158 typical
recorded agent sessions ran one at a time on one core of an x86_64 Xeon,
through `mm-cell-worker`'s protocol loop, on static
`x86_64-unknown-linux-musl` and glibc builds of the same commit \[M\]:

| Engine time | glibc | musl | musl + mimalloc |
|---|---:|---:|---:|
| in memory | 2.5 s | 3.9 s | 2.9 s |
| durable (snapshot and restore on a fresh `Engine` at every host call) | 19.5 s | 35.6 s | 27.5 s |
| restore, p50 per host call | 1.11 ms | 1.91 ms | 1.31 ms |
| snapshot, p50 per host call | 0.32 ms | 0.96 ms | 0.89 ms |

The durable run made 644 K `mmap` calls on musl against 2.5 K on glibc
\[M\]. What mimalloc leaves is mostly musl's `memcpy`, which the snapshot
writer calls for each small field. mimalloc builds for musl with a musl C
compiler (`musl-gcc`, Debian's `musl-tools`) and `CFLAGS=-mpopcnt`;
without `-mpopcnt`, the link lacks `__popcountdi2` \[M\]. This
repository's `mm` and `mm-cell-worker` do so on musl
(`#[cfg(target_env = "musl")]`; `.cargo/config.toml` names the compiler
and the flag). Over the 158 typical sessions, the worker binaries as the
release builds them took 3.3 s of cell time on glibc, 4.8 s on musl with
musl's `malloc` and 3.8 s with mimalloc, protocol included; mimalloc adds
146 KiB to the static binary \[M\].

By default `mm-wasm-host` gives every session and restore a new instance.
With many sessions in one process its page faults make a snapshot and restore cost
far more than natively: 4.9 ms per swap at 8 sessions and about 144 ms at
64, against 1.6 ms natively (0.4 MiB images) \[M\]. Spread wasm sessions over
processes, or set `RuntimeConfig::pool_instances` (wasmtime's pooling
allocator; at 64 sessions a 128-slot pool took 15.3 ms per swap at a peak
RSS of 1,153 MB, against 799 MB on demand \[M\]). Size the pool at about
twice the sessions that swap; with every slot in use, a start or restore
fails with `Error::Trap` before any guest code runs and can be retried.
Every slot used keeps about 4.1 MiB resident after its session ends
(wasmtime's `pool_keep_resident`, 4 MiB by default), and a reused slot
starts with all its linear memory resident \[M\]; an on-demand instance
faults in only the pages it touches.
For swaps within one build, [reuse the current instance](#webassembly-hosts)
with `Session::restore` instead.

## The `mm` command line

`mm` runs Python files on micro-monty. It is built with the four opt-in
stdlib modules (`uuid`, `unicodedata`, `html.entities`, `ast`) and the
default limits (256 MiB, no fuel limit). Get it from a release's archive
(`micro-monty-<target>.tar.gz` for macOS arm64 and x86_64, Linux x86_64
and arm64 with glibc 2.36 or newer, and Linux x86_64 with musl, static; with
`mm-cell-worker` beside it), or build it:

```text
cargo install --locked --git https://github.com/N0xMare/micro-monty mm-cli
```

```text
mm run FILE
mm version
mm exec --json [--recursion-limit N] [--host-fixtures] [--report-fuel]
               [--main-module] [--snapshot-every N --snapshot-dir DIR] FILE
mm resume --json DIR
```

- **`mm run FILE`** runs the file as `python FILE` does: `__name__` is
  `'__main__'` and `__file__` its absolute path. Output goes to stdout and
  stderr in order, compile warnings and an uncaught exception's traceback
  (CPython's format) to stderr. It exits 0, 1 on an error, and 2 when the
  file cannot be read or the arguments are wrong. The value of a last
  expression is not printed.
- **`mm version`** (or `--version`) prints `mm <version>` and `build_id
  <hex>`: `mm resume` restores only snapshots written under the same id.
- **`mm exec --json FILE`** prints one JSON object describing the run:
  `stdout` (stdout and stderr merged), `result` (`repr`, `str` and `type`
  of a final expression statement, or `null`), `error` (`type`, `message`,
  `traceback`, or `null`) and `exit` (1 when there was an error). The
  process exits 0 once it has printed a report. The file runs in a
  namespace without `__name__` unless `--main-module` sets both dunders.
  `--recursion-limit N`, right after `--json`, sets the frame depth limit;
  `--report-fuel` adds `fuel`, the units an unlimited run used.
  `--host-fixtures` provides the host functions and small virtual
  filesystem of Monty's test fixtures, for the conformance corpus.
- **Durable runs.** With `--snapshot-every N --snapshot-dir DIR`, `exec`
  runs N fuel units per slice. At each park (and with `--host-fixtures`, at
  every host call and every wait on futures) it saves the session to
  `DIR/session.mmsnap` and the host's side (output so far, the answer owed)
  to `DIR/state.json`, prints `{"park": K, "reason": ..., "bytes": ...,
  "stdout": ...}` and exits. **`mm resume --json DIR`** restores both in a
  new process and continues to the next park, or prints the report `exec
  --json` prints for an unparked run. `cargo xtask durability` drives this
  over every passing case.

`TZ` sets the local time zone (a zoneinfo name, a path, or a POSIX rule; UTC
without it), and `zoneinfo` reads `$TZDIR` or `/usr/share/zoneinfo`. `mm`
defines no other host functions, so `open()`, `os.getenv` and the like
raise, and `os.getcwd()` returns its default, `'/'`. The `MM_GC_STRESS`,
`MM_GC_YIELD` and `MM_STEP_MS` variables are for the engine's own test
gates.

## WebAssembly hosts

`crates/mm-wasm-guest` builds micro-monty as a wasm module for
`wasm32-unknown-unknown` or `wasm32-wasip1` speaking the `mm-wasm` interface
(`crates/mm-wasm-abi`, `ABI_VERSION` 5): a host sizes an input buffer, calls
exports such as `mm_session_new`, `mm_define`, `mm_start`, `mm_resume` and
`mm_snapshot`, and answers the `mm_host` imports (clock, `park_poll`, wall
clock, entropy, output, time zones). The guest reads no WASI clock,
randomness or files. micro-monty is 0.0.x with no compatibility layers: any
change to the interface, a new option tag or optional export included, bumps
`ABI_VERSION`, and a host and a guest must agree on it. A session's options
(its limits, and the settings an image does not carry) are a tagged record
that `mm_session_new` and `mm_session_restore` both take.

`mm_setup_done` is `Session::setup_done` ("Driving a session"): a host
calls it once a session's setup is done, after `mm_define` and the
bootstrap cell's `mm_start` have finished and before the first cell, and
again after a setup it runs again following `mm_reset`. The mark is in an
image, so an `mm_session_restore` of an image taken after the call needs
none. The
reference host has `Session::setup_done`, the JavaScript host
`session.setupDone()`.

Four guests are built:

- **`mm_wasm_guest.wasm`**, the default guest: the stdlib and prelude
  bytecode is in its data segments.
- **`mm_wasm_guest_bundle.wasm`**, the bundle guest: the stdlib and prelude
  bytecode is in the custom sections `mm.prelude` and `mm.stdlib`, which the
  host reads once per loaded module and serves through the import
  `mm_host.bundle_read`. It loads a module's bytecode when a session first
  needs it; a typical cell's 5 modules (55 KB) take 26 µs to read from
  memory \[M\]. Its data per instance falls from about 450 KB to about
  120 KB, and on V8/workerd each idle session uses about 340 KiB less memory
  \[S, measured 2026-11-09\]. A host must provide `mm_host.bundle_read` to
  run it (both reference hosts below do): without that import it fails to
  instantiate. Both guests of a build have the same build id, so snapshots
  cross between them. **On V8 and Workers, use a bundle guest:** V8 copies a
  module's data segments into every instance.
- **`mm_wasm_guest_codemode.wasm`**, the code-mode guest: the default guest
  with the `codemode` module preset (see "Smaller module sets for code-mode
  agents") instead of the default modules. It is about 204 KB smaller
  (185 KB after brotli) \[M\], and as its stdlib bytecode is in its data
  segments, that is also about 183 KB less data in each instance \[M\]. It
  is for hosts that run the plain guest, such as wasmtime without
  `mm_host.bundle_read`. Its build id is the preset's, shared with
  `mm_wasm_guest_codemode_bundle.wasm`.
- **`mm_wasm_guest_codemode_bundle.wasm`**, the code-mode bundle guest: the
  `codemode` module preset combined with `host-bundle` custom sections
  (`mm.prelude` and `mm.stdlib`), giving both the smaller code-mode module
  set and the bundle guest's lower per-instance RSS on V8/Workers. Built and
  size-gated by `cargo xtask size` (and individually via
  `cargo xtask wasm-codemode-bundle`; tested by `cargo xtask wasm-host`);
  snapshots cross freely with `mm_wasm_guest_codemode.wasm`.

Releases attach the guests (`mm_wasm_guest-wasm32-unknown-unknown.wasm`,
`mm_wasm_guest_bundle-wasm32-unknown-unknown.wasm`,
`mm_wasm_guest_codemode-wasm32-unknown-unknown.wasm` and
`mm_wasm_guest_codemode_bundle-wasm32-unknown-unknown.wasm`); restore
snapshots on the guests of the release that wrote them. `cargo xtask size`
builds all four as shipped (release, `panic=immediate-abort`,
binaryen's `wasm-opt -Oz --converge`) under `target/wasm32-unknown-unknown/shipped/`,
`target/mm-wasm-bundle/wasm32-unknown-unknown/shipped/`,
`target/mm-wasm-codemode/wasm32-unknown-unknown/shipped/`, and
`target/mm-wasm-codemode-bundle/wasm32-unknown-unknown/shipped/`.

**wasmtime: `crates/mm-wasm-host`.** A synchronous reference host with an
API close to `Session`: sessions start in their own wasmtime store and
instance unless explicitly instantiated from a template. It is its own
cargo workspace and not published; depend on it by path or git.
`cargo xtask wasm-host` tests it against the shipped guests (the
code-mode guest with the host's `codemode` feature, which builds its native
facade with the same modules).

```rust ignore
use mm_wasm_host::{Runtime, RuntimeConfig, SessionOptions};

let rt = Runtime::new(Path::new("mm_wasm_guest.wasm"), RuntimeConfig::default())?;
let options = SessionOptions::new().with_limits(Limits::new().with_memory(64 << 20));
let mut s = rt.session(&options)?;
s.set_output(Box::new(|_stream, text| print!("{text}")));
s.define(&HostModule::untyped("", &["lookup"]))?;
let progress = s.start("lookup('apple') * 3", "cell.py")?;   // a micro_monty::Progress
// ... answer with s.resume(&Resume::Value(..)), as natively
let image = s.snapshot(None)?;
let again = rt.restore(&image, &options)?;   // picks the loaded build by the image's id
```

`RuntimeConfig` sets the store's linear-memory ceiling (default 784 MiB, for
the default 256 MiB session limit), the park grace interrupt, an optional
per-call budget, a precompiled `.cwasm` cache beside the module (on by
default) and the pooling allocator. A park request
(`Session::park_handle()`) parks at the next park check (every 256
safepoints). The grace interrupt traps when the park has not happened
after the grace in wall time and in epoch ticks the guest ran through
(the grace over `epoch_tick`, rounded up): one native operation or
collection that outlasts it traps; one stretch the guest does not run
(its thread preempted, or one slow call to a host import such as the
output sink) counts as one tick however long. A sink called many times
before the next park check counts a tick at every call that crosses one,
so a sink slower than about 2.3 ms a call can still trap a cell that
prints in a loop (64 MiB limit, 65 `print` calls to the next park check
\[M\]).
Only `start` and `resume` run a cell, so only they count a pending park
request toward the grace. Every other call cannot park, `define`, `reset`,
`setup_done` and `snapshot` included: a request waits for the next
`start` or `resume`, and only `call_budget` bounds those calls.
After `Error::Trap`, restore the last image into a new session.
`set_deadline(None)` clears a deadline; a zero delay requests an immediate
one, and a delay past the host clock's range clamps to its last finite tick.
`SessionOptions`' default host-argument depth is 1000, where the native
`HostArgs` default is 100.

**Node and Workers: `hosts/js` (`@micro-monty/wasm`).** A TypeScript host for V8
that follows the wasmtime host call for call, with an async driver for code
mode (tools may be sync or `async` JS functions and default to synchronous
Python calls `x = tool(...)`; pass `{ fn, async: true }` or `async: new Set(...)`
for awaitable `asyncio.gather` fan-outs, fuel slices with yields and a fuel
budget). It is currently marked private; copy `hosts/js/src` or build `dist/`
with `npm run build`. Node 23.6 or later runs the sources as they are, and
Wrangler's esbuild strips the types for Workers (`hosts/js/README.md`).

```ts
import { untypedModule } from "./src/abi.ts";
import { Runtime, sessionOptions } from "./src/host.ts";
import { run } from "./src/driver.ts";

// Node: bytes. Workers: `import guest from "./mm_wasm_guest_codemode_bundle.wasm"`.
const rt = await Runtime.create(bytes);
const s = rt.session(sessionOptions({ limits: { memory: 32 << 20 } }));
s.define(untypedModule("", ["get_order"]));
const r = await run(s, "get_order(1)", {
	tools: { get_order: async (c) => ({ id: c.args[0] }) },
	fuelSlice: 10_000, // yield to the event loop every 10k fuel
	fuelBudget: 5_000_000, // stop the cell (before a big native operation) past this
});
const image = s.snapshot(); // store the image, drop the session
const again = rt.restore(image); // later, in any isolate with the same build loaded
```

The driver starts only on an idle session and owns it until the run settles,
including while it awaits tools or yields. Only own callable tool entries
are used. Pass `sleep: true` (or `{ maxSeconds }`) with `"asyncio.sleep"`
defined (`SLEEP_TOOL`) to back `asyncio.sleep` with real non-blocking
`setTimeout` timers, and `yieldTimeMs` + `onYield` to cooperatively pause or
stream progress across both compute deadlines and async tool waits. A tool's own failure (a sync throw or a rejected promise) reaches
the cell as a Python exception; an answer that does not encode or a resume
the guest refuses rejects `run`, with the stopped cell cancelled. `fuelBudget`
applies with or without slicing, and never supersedes a smaller remaining
session total. Exhaustion ends a stopped cell but does not replace a
completed result. In unsliced mode the guest chooses the per-cell grant and
its saturating total may hide an overdraft at exhaustion; if so, the driver
does not restore an unverified session balance.

V8 has no epoch interruption and no store limits: `mm_host.park_poll`
cooperatively interrupts bytecode safepoints and long chunked native/regex
steps (via `requestPark()` or `RuntimeConfig.parkSignal`) without trapping,
while truly uninterruptible work is bounded by fuel slices and `fuelWanted()`
(the driver does) and the platform as the last resort. In JS, `setDeadline(null)` clears a deadline, zero or a
negative delay requests an immediate one, and a delay outside the clock's
range is rejected. On deployed Workers, `performance.now()` stands still
while wasm runs, so future deadlines fire only after I/O; use fuel there.
The JS host rejects invalid input widths and reserved values before Wasm
calls, checks cancel and setter failures, and refuses fuel reads that would
round to an unsafe JavaScript number. `toJs()` makes mapping keys own data
properties, not prototype setters.
`RuntimeConfig.sessionsPerInstance` lets one instance hold several sessions
(an idle session costs about 1.57 MB of linear memory alone in an instance,
about 0.1 MB as one more in a shared one \[M\]), but a trap then loses all
of them, and the instance's memory must hold the sum of their bounds.
That linear memory is reserved, not resident. After a `print(0)` cell a
solo instance of the default guest has about 240 KiB resident on wasmtime,
about 100 KiB of it private when many instances share the module's memory
image; on V8, which copies data segments into each instance, the bundle
guest has 228 KiB resident and the default guest 564 KiB. At 16 sessions
per instance on V8, a session's resident memory falls from 228 to 79 KiB
after `print(0)` and from 856 to 372 KiB after a typical recorded session
(bundle guest) \[M\].
A callback cannot re-enter an active instance, including for input or
dispose; it can still request a park. An exception escaping from a guest
export invalidates all affected handles. `Runtime.stats()` includes live
template-only instances and excludes trapped instances and their sessions
and memory immediately.

**Session templates in wasm.** Define host modules and run the bootstrap once,
then, between cells, capture the setup with `SessionTemplate::capture(&mut s)`
in Rust or `SessionTemplate.capture(s)` in JavaScript. `s.reset_to(&template)`
(`s.resetTo(template)`) returns the existing session to the captured Python
state, keeping its host-side settings. Or use `template.instantiate()` to get
an independent session in the same instance. Rust's `instantiate_with(&options)`
and JavaScript's `instantiate(options)` accept fresh host-side options; limits
come from the captured session. A template captured after `setup_done`
(`setupDone`) keeps the mark; neither operation needs the call again.

The guest's engine keeps its compiled host code across sessions in the same
instance. Capture fails with `SnapshotError::Busy` while a cell is stopped;
using a template in another instance, or one whose limits or host
definitions are not the session's, is `SnapshotError::Mismatch` (JavaScript
reports `kind: "snapshot"`, `detail.kind: "mismatch"`). A trap invalidates every
session and template in the instance. Drop the template in Rust or call
`template.dispose()` in JavaScript when finished with it; already instantiated
sessions stay alive. Calls into a shared instance must not overlap; account
for the combined linear memory and shared trap boundary even when the runtime
would otherwise give each session its own instance.

The guest exports `mm_template_capture`, `mm_template_instantiate`,
`mm_reset_to`, and `mm_template_drop`. Template ids are not portable.
For another instance or isolate, use a snapshot instead: it still carries
compiled typed definitions and restores on any guest of the same build id.

**Swapping parked sessions.** To reuse the current instance, first copy
out the outgoing snapshot, then call `s.restore(&incoming, &options)`
in Rust or `s.restore(incoming, options)` in JavaScript. This drops the old
session before restoring the incoming same-build image. The old handle is
gone even on error; keep the snapshots so you can retry with
`Runtime::restore` (`rt.restore`) after an error, a trap, or when changing
builds. Set the new session's host callbacks and get a new park handle as
after any restore. Instance linear memory does not shrink while reused.

## Binary size

Sizes of the shipped builds at v0.0.4 (`cargo xtask size`: release,
`panic=immediate-abort`, `wasm-opt -Oz` on wasm) \[M\]: `hello.wasm` (the
facade's example, `wasm32-unknown-unknown`) 2,247,358 B, native `hello`
(x86_64 Linux) 2,414,904 B, `mm_wasm_guest.wasm` 2,345,446 B,
`mm_wasm_guest_bundle.wasm` 2,344,709 B and `mm_wasm_guest_codemode.wasm`
2,140,873 B.

**Native RELR.** Shipped GNU/Linux executables use packed relative
relocations and require glibc 2.36 or newer. Embedders enable RELR at their
own final link with `-Clink-arg=-Wl,-z,pack-relative-relocs`; library crates
cannot pass this flag on.

**An allocator for `wasm32-unknown-unknown` (optional).** There, std's
allocator is the `dlmalloc` crate, whose `free` and `realloc` check the
layout with assertions that fat LTO inlines into every deallocation site:
about 84 KB of `hello.wasm` and 97 KB of the guest \[M\].
`crates/mm-wasm-alloc` is the same dlmalloc without the checks. To use it,
register it in the binary (a git or path dependency; not published):

```rust ignore
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[global_allocator]
static ALLOCATOR: mm_wasm_alloc::Allocator = mm_wasm_alloc::Allocator::new();
```

It is empty on other targets and is for single-threaded modules (no
`atomics` target feature, rustc's default).

## Optional stdlib modules

The default build bundles `json`, `re`, `collections`, `itertools`,
`functools`, `datetime`, `random`, `asyncio`, `typing`, `base64`, `hashlib`,
`dataclasses`, `operator`, `copy`, `heapq`, `bisect`, `string`, `textwrap`,
`enum`, `abc`, `binascii`, `time`, `os`, `pathlib`, `fnmatch`, `posixpath`,
`csv`, `io`, `gc`, `types`, `contextlib`, `traceback`, `logging`,
`urllib.parse`, `pprint`, `shlex`, `difflib`, `struct`, `html` (with
`html.parser`), `warnings`, `codecs`, `platform`, `tempfile`, `decimal`,
`numbers`, `contextvars`, `fractions`, `statistics`, `tomllib`, `calendar`,
`hmac`, `zlib` (checksums only), `zoneinfo`, `tokenize` with `token`,
`xml.etree.ElementTree` (its own non-validating parser, not expat),
`email.utils` (the date functions only) and `cmath`, plus `sys`, `math` and
the builtins, which are always built. `complex` numbers (the type, `1j` and
their arithmetic) are part of the language and work without `cmath`. The
engine's internal `_mm` is hidden: importing it raises
`ModuleNotFoundError`.

Every bundled module has a `mod-*` feature on `micro-monty` (dots and
underscores become `-`: `mod-html-entities`; `urllib.parse` is `mod-urllib`,
and `token` and `html.parser` come with `mod-tokenize` and `mod-html`).
`uuid`, `unicodedata`, `html.entities` and `ast` are opt-in; without one,
importing it raises `ModuleNotFoundError: No module named 'ast'. 'ast' is
not enabled in this build of micro-monty`. Without `html.entities` (the
default build), `html.unescape` resolves numeric references and HTML 4's 252
named references, but not names only HTML 5 defines. `ast` is CPython's
`ast` over micro-monty's own parser (`parse`, `dump`, `walk`, `NodeVisitor`,
`NodeTransformer`, `literal_eval`, ...; no `unparse` and no `compile()` of a
tree) and adds about 48 KB to `hello.wasm` \[M\]. To enable one, list it:

```toml
micro-monty = { version = "0.0.4", features = ["mod-uuid", "mod-ast"] }
```

To leave default modules out, turn off the default features and list the
modules to keep; a module brings the modules it imports (`mod-datetime`
brings `time`, `re`, `warnings` and `operator`). A few functions import a
module only when called and need it listed too: `time.strptime` needs
`mod-datetime`, `Fraction.from_decimal` `mod-decimal`,
`os.path.expandvars` `mod-re`, and `types.coroutine` on a plain function
`mod-functools`. Without `mod-asyncio` (about 51 KB of `hello.wasm` \[M\]),
`async def`, `await` and awaited host functions still work. Every module
feature changes the build id.

```toml
micro-monty = { version = "0.0.4", default-features = false, features = ["mod-re", "mod-collections"] }
```

### Smaller module sets for code-mode agents

A preset and two lists measured against 2,841 cells from real code-mode
sessions (`conformance/codemode/real`) and 1,782 one-shot solutions to API
and data tasks (`conformance/codemode`); take the one that fits. Each set
holds every module its modules import, also inside functions: asyncio's
report of a task exception nobody retrieved imports `traceback`, `typing`
imports `contextlib` and `re` warns through `warnings`, so a set without
them raises `ModuleNotFoundError` on those paths. Leaving modules out
changes no speed \[M\], but a first import of a Python stdlib module runs
0.3–0.6% more instructions in a smaller set (its strings are shared with
fewer modules) \[M\].

**The `codemode` preset** (26 features): the modules the recorded real
cells import, with the modules they import: `abc`, `asyncio`, `base64`,
`binascii`, `bisect`, `collections`, `contextlib`, `contextvars`,
`fnmatch`, `functools`, `hashlib`, `heapq`, `io`, `itertools`, `json`,
`operator`, `os`, `pathlib`, `random`, `re`, `struct`, `textwrap`,
`tokenize`, `traceback`, `typing` and `warnings`, plus `sys` and `math`
(no recorded cell imports `cmath`). Every recorded session replays on it
exactly as on the default build \[M\]. It saves about 204 KB of
`hello.wasm` and the guest (9%; 185 KB after brotli, 18%) and 208 KB of
native `hello` \[M\]. On the default guest that is also 183 KB less data
that V8 copies into each instance; the bundle guest keeps the stdlib out
of its instances already. `cargo xtask size` ships the default guest built
with it.

```toml
micro-monty = { version = "0.0.4", default-features = false, features = ["codemode"] }
```

**The `codemode-shell` preset** (12 features, zero transitive drag): the minimal
shell/filesystem code-mode set (`asyncio`, `base64`, `binascii`, `collections`,
`fnmatch`, `io`, `json`, `os`, `pathlib`, `re`, `textwrap`, `time`, plus `math`
and `sys`). `collections` no longer pulls `collections.abc` (`mod-collections-abc`),
`abc`, or `heapq`, and `os`/`time` use `_mm.index` when `operator` is absent.

```toml
micro-monty = { version = "0.0.4", default-features = false, features = ["codemode-shell"] }
```

**The `codemode-ptc` preset** (27 root modules; 37 with transitive dependencies):
passes all 1,793 synthetic programmatic-tool-calling solutions
(`conformance/codemode`) while leaving out 20 unused default modules (`cmath`,
`codecs`, `collections-abc`, `contextlib`, `copy`, `dataclasses`, `difflib`,
`fnmatch`, `gc`, `heapq`, `logging`, `pathlib`, `platform`, `posixpath`,
`pprint`, `string`, `tempfile`, `tokenize`, `traceback`, `typing`, `warnings`).

```toml
micro-monty = { version = "0.0.4", default-features = false, features = ["codemode-ptc"] }
```

**Code mode** (37 features): every module that at least 2% of either corpus
imports, every module a recorded real cell imports, the modules those
import, and `textwrap`, `hmac` and `zlib`. It saves about 90 KB of
`hello.wasm` (4%), 93 KB of native `hello` and 90 KB of the guest \[M\].
No real cell changes from the default build; 42 of the 1,782 synthetic
solutions (2.4%) fail on an import (`zoneinfo` 21, `calendar` 9, `tomllib`
9, `shlex` 3).

```toml
micro-monty = { version = "0.0.4", default-features = false, features = [
    "mod-json", "mod-re", "mod-collections", "mod-itertools", "mod-functools",
    "mod-datetime", "mod-random", "mod-asyncio", "mod-typing", "mod-base64",
    "mod-hashlib", "mod-operator", "mod-heapq", "mod-bisect", "mod-textwrap",
    "mod-abc", "mod-binascii", "mod-time", "mod-os", "mod-pathlib",
    "mod-fnmatch", "mod-csv", "mod-io", "mod-urllib", "mod-struct", "mod-html",
    "mod-warnings", "mod-decimal", "mod-numbers", "mod-contextvars",
    "mod-fractions", "mod-statistics", "mod-hmac", "mod-zlib", "mod-tokenize",
    "mod-contextlib", "mod-traceback",
] }
```

**Code review** (19 features; `mod-abc` comes with `mod-collections`): the
smallest set that every recorded real cell still succeeds on. It saves
about 220 KB of `hello.wasm` (10%), 230 KB of native `hello` and 220 KB of
the guest \[E: 211, 221 and 211 KB measured before `cmath`, which it leaves
out too, had a feature, plus its 9 to 11 KB\], but 549 of the 1,782 synthetic solutions (31%) fail on an
import, mostly `datetime`, `csv`, `statistics`, `html`, `urllib.parse` and
`decimal`. Use it only for agents that read and search code.

```toml
micro-monty = { version = "0.0.4", default-features = false, features = [
    "mod-json", "mod-re", "mod-collections", "mod-itertools", "mod-functools",
    "mod-random", "mod-asyncio", "mod-typing", "mod-base64", "mod-hashlib",
    "mod-operator", "mod-heapq", "mod-bisect", "mod-binascii", "mod-os",
    "mod-pathlib", "mod-fnmatch", "mod-io", "mod-struct",
] }
```

## Known differences from CPython

micro-monty aims at the Python that agents write, with output equal to
CPython 3.14 wherever a feature is supported: 546 of the 568 CPython-scored
cases of Monty's test corpus pass \[M\] (`conformance/results/micro-monty.md`).
Unsupported syntax fails at compile time with "micro-monty does not support
X".

### Left out by design

These follow from the sandbox and the snapshot contract (spec §1, §4).

- **Ambient I/O.** No filesystem, network, subprocess, clock or randomness
  except through host functions. `tempfile` imports, but everything in it
  that would create or find a file raises `PermissionError`, as `open()`
  does without a host `open`. `threading`, `socket`, `subprocess`,
  `multiprocessing`, `ctypes` and `sqlite3` do not exist.
- **Threads and `weakref`** would make scheduling or GC timing observable.
  `async` is the concurrency model. `gc.disable()` only sets the flag
  `gc.isenabled()` reports, and `gc.collect()` returns 0.
- **`__del__` and `__slots__`** are rejected at compile time, and so is a
  user `__getattribute__` in a class body (one added later is ignored).
  Objects that refuse new attributes in CPython (slotted classes,
  `datetime`) accept them here. `__getattr__`, properties and descriptors
  work.
- **`exec`, `eval` and `compile`** are not defined; code arrives only as
  cells. For a missing name, the rendered `NameError` report adds a hint
  such as `micro-monty does not support exec()`. The hint does not change
  a caught exception's `str(e)`, `repr(e)` or `e.args`.
  `__import__(name, globals, locals, fromlist, level)` works over the same
  modules as `import`. **`globals()`** is a read-only view, not a `dict`:
  reads and iteration work as on CPython, and any write raises `TypeError`.
  **`locals()`** and **`vars()` with no argument** use the same live,
  read-only view at module level and in a class body. In a function they
  return a fresh dict of that caller's bound names, including captured
  variables. Writing to it does not change the variables. Its key order
  follows the engine's registers and may differ from CPython's.
- **Imports** are limited to bundled and host-defined modules. `sys.path` is
  an empty list that imports never search; there are no packages on disk,
  no relative imports and no C extensions. A first import of a native
  module charges fuel for the entries in its namespace, in addition to
  normal allocation and loading costs.
- **Platform and version.** `sys.platform` is always `'linux'`;
  `sys.version_info` describes the emulated Python version rather than the
  host, and `sys.version` reports that version followed by ` (micro-monty)`.
  `platform` likewise reports fixed values
  (`system()` is `'Linux'`, `python_implementation()` `'micro-monty'`).
- **Surrogates.** A `str` is UTF-8, so it cannot hold a lone surrogate
  (U+D800 to U+DFFF). A surrogate escape in a literal (`'\ud800'`) is a
  `SyntaxError`, and `chr()`, `'%c'` and `format(n, 'c')` raise
  `ValueError` for one; write the character, or `'\U0001f600'`.
  `errors='surrogateescape'` raises `NotImplementedError` at the first
  undecodable byte, and `surrogatepass` decodes as `strict`. `json.loads`
  decodes an escaped pair to its character and raises `JSONDecodeError` at
  a lone surrogate escape.
- **`unicodedata.normalize`** and `is_normalized` cap a run with no
  normalization boundary at 65,536 characters after decomposition
  (`MemoryError` past it, where CPython's `is_normalized` returns `True`);
  UAX #15 text allows at most 30 non-starters in a row.
- **t-strings** (PEP 750) are rejected. Annotations are parsed and never
  evaluated. There is no type checker in the engine: host functions check
  their own arguments.

### Not supported

- PEP 695 `type` aliases (a compile error); `memoryview`; `inspect`;
  a metaclass with `__prepare__` (other metaclasses work).
- The builtin `type` methods `__subclasses__`, `__prepare__`,
  `__instancecheck__`, `__subclasscheck__` and `__sizeof__` are not provided.
  `type.__new__` is callable with an explicit metaclass, but has no `__self__`.
- **Evaluated annotations.** Class annotations are kept as source text:
  `C.__annotations__` can be `{'x': 'int'}`, and on such classes
  `typing.get_type_hints` and `dataclasses.Field.type` give strings.
  Ordinary guest functions have no `__annotations__` by default, so
  `typing.get_type_hints` returns `{}` for them. Registered host signatures
  do not supply evaluated annotations to `typing.get_type_hints`.
  For `Required`, `NotRequired`, or
  `ReadOnly` in a `TypedDict` field, use the functional form, such as
  `TypedDict('Row', {'id': Required[int]})`. Class syntax rejects the
  qualifiers it recognizes by the names an annotation reads, looked up as
  CPython would: in the class, the functions it is defined in, then the
  module. `functools.singledispatch`'s `register`
  cannot take the type from an annotation (`@f.register` over
  `def _(x: int)` raises `TypeError`); name it: `@f.register(int)`.
- **`bytearray`** works (constructors, item and slice assignment, the
  list-like mutators, the bytes methods, `struct.pack_into`), but not its
  subclasses, `bytearray % args`, bytearray host values, or bytearray
  arguments to `hashlib`, `re` and `json`. Contiguous slice edits charge
  fuel for the incoming bytes and any tail moved in place, not for the
  untouched portion of the bytearray. `remove` also charges for the bytes
  it inspects, even when the value is absent.
- **`struct`** can pause while scanning a pack or unpack format or
  processing repeated scalar fields or a wide `s` field, including in
  mixed formats. A pack conversion such as
  `__index__` does not rerun earlier conversions or reread earlier byte
  fields. The public buffer API is unchanged.
- **Parts of bundled modules:** `logging.handlers`, `logging.config` and
  file handlers; `difflib.HtmlDiff`; `zlib` beyond `crc32` and `adler32` (no
  deflate; `gzip` and `zipfile` do not exist); `calendar` locales other than
  C; incremental and stream codecs (and codecs from `codecs.register` are
  not seen by `str.encode`); `zoneinfo.available_timezones()`; caller
  locations in log records. `hmac.compare_digest` is not constant-time.
- **Codecs** other than UTF-8 (and `utf-8-sig`), UTF-16, UTF-32, ASCII and
  Latin-1 raise `LookupError`.
- **`input()`** raises `EOFError: input(): there is no stdin in this
  sandbox; put the value in the code or get it from a tool`, where CPython
  reads stdin: it is the error CPython raises with stdin at its end
  (`EOF when reading a line`), so an `except EOFError` fallback is taken,
  and the prompt is written first, as there. `exit()` and `quit()` are `sys.exit`: they raise
  `SystemExit` with the status given (`exit()` has empty `args`, CPython's
  `(None,)`; `code=` by keyword is refused).
- **Missing names:** the builtins `breakpoint`, `copyright`, `credits` and
  `license`; `sys.stdin`; the exceptions
  `BlockingIOError`, `BrokenPipeError`, `ChildProcessError`,
  `ConnectionError` and its subclasses, `InterruptedError`,
  `ProcessLookupError`, `PythonFinalizationError` and
  `UnicodeTranslateError`; the module `builtins`; `__builtins__`, `__spec__`
  and a module's `__doc__`; `sys.getsizeof`, `sys.intern` and
  `sys.getrefcount`; `function.__globals__` and `__code__`; `traceback`'s
  stack-walking functions; `string.Formatter`; `re.Scanner`;
  `functools.Placeholder`; the dunders of builtin types as type or instance
  attributes (`dict.__or__`, `{}.__ior__`, `(1.5).__round__`); the data
  descriptors of builtin types as type attributes (`int.real`), so
  `getattr(int, 'real', d)` silently gives `d`; a generator's `gi_frame`
  and `gi_yieldfrom`; a dict view's `mapping`; `xml`'s DOM, SAX and
  expat, and ElementTree's `iterparse`, `XMLPullParser`, C14N,
  `ElementInclude` and DTD validation
  (`parse` and `write` of a file name need a host `open`); `email` beyond
  `email.utils`'s date functions.
- **Subclassing** `frozenset`, `complex`, `property`, `classmethod`,
  `staticmethod`, `zip`, `enumerate` or `super`; `map`, `filter` and
  `reversed` are functions, not types.
- **Named Unicode escapes** (`'\N{BULLET}'`) are a `SyntaxError`.
- **`__class__` assignment.** An object's class never changes:
  `o.__class__ = B` raises `TypeError: micro-monty does not support
  __class__ assignment: create an instance of 'B' instead`, where CPython
  switches the class. Assigning the class the object already has does
  nothing, and the assignments CPython refuses raise CPython's own
  `TypeError` (a builtin type on either side, user classes with different
  builtin bases, a value that is not a class, `del o.__class__`).
- **Module registry:** `sys.modules` is live but read-only. The engine's
  private helpers are not an importable module. `importlib` provides only
  `import_module` (including relative names with a package), using the
  session's importer without path or loader hooks.

**asyncio** follows CPython 3.14 for `run`, `gather`, `sleep`,
`create_task`, `wait_for`, `wait`, `as_completed`, `shield`, `TaskGroup`,
`timeout`/`timeout_at`, the locks, events, conditions, semaphores and
barriers, the queues, `Runner`, `current_task`, `all_tasks`, the running
loop's `time()`, `create_future`, `call_soon`, `call_later` and `call_at`,
`contextvars` contexts per task, cancellation and `ExceptionGroup`s. What
differs:

- `import asyncio` makes `events`, `exceptions`, `futures`, `locks`,
  `queues`, `runners`, `taskgroups`, `tasks` and `timeouts` available as
  attributes and in `sys.modules`. Their supported exports are built on
  first use (`vars()` builds all of that module's exports; `dir()` does
  not). `asyncio.Lock` and `asyncio.locks.Lock` start as the same object,
  but assignment or deletion in one module does not affect the other.
- Event-loop policies, threads (`to_thread`, `run_in_executor`),
  subprocesses, streams, sockets and eager task factories are not
  available; they raise with the `Processes` or `Network` hint.
  `asyncio.Future` is a function, not a type; futures, tasks and gathers
  have no `__await__` or `__iter__` (`yield from fut` in a `types.coroutine`
  generator raises `TypeError`); `run_forever()` raises.
- Time is virtual, and host calls take none of it: every sleep and timeout
  waits for the cell's pending host calls, so a timeout over a loop of host
  calls never fires unless the loop sleeps (then output is CPython's). Time
  out slow host calls on the host side. `sleep(0)` lets in no time and no
  host answer: `while not t.done(): await asyncio.sleep(0)` never ends. A
  host future awaited in a later cell than its own raises the scheduler's
  `RuntimeError`.
- `create_task` outside a running loop raises CPython's `RuntimeError: no
  running event loop` (a cell whose top level awaits has a running loop
  from its start), and the text goes on where CPython's ends: `; await in
  this cell, or create the task inside asyncio.run()`, so at the calls
  that make a task `str(e) == 'no running event loop'` is false where it
  is true on CPython; match the start of the text. `ensure_future(coro)`
  and `shield(coro)` there raise the same text, not CPython's `There is no
  current event loop`, and `gather(coro)` there is
  still accepted. Tasks left at the end of `asyncio.run`, the timers
  behind `call_later` and `wait_for` included, are cancelled in creation
  order (CPython 3.14.7 cancels them in the iteration order of
  `asyncio.all_tasks()`, a set of tasks hashed by identity, which no rule
  fixes: `asyncio/runners.py`, `_cancel_all_tasks`, `for task in
  to_cancel: task.cancel()`; so the order in which their `except
  CancelledError` blocks run can differ, and differs between CPython runs
  that lay tasks out differently), "Task exception was never retrieved" is reported when it ends, and
  task reprs and reports have no `coro=<...>` or source locations.
- A cancel hands its message to the gathers whose last child the
  cancelled task is, which reads the task's waiters. A task with very
  many done callbacks, cancelled very many times by separate `cancel()`
  calls, takes about 3.4 times as long as before for those calls, at the
  same fuel; no single step is long.
- A task that awaits itself gets CPython's `RuntimeError: Task cannot
  await on itself: <Task …>` at its next step. Two things differ after
  it. On CPython 3.14.7 any later `await` of that task while it is
  pending, by itself or by another task, raises `RuntimeError: await
  wasn't used with future`; here a second self-await raises the
  self-await error again and another task awaits it normally and gets
  its result. And the task's repr in the message lists no callbacks
  (CPython adds `cb=[…]` when the task has done callbacks), as it has no
  `coro=`.
- A `SystemExit` or `KeyboardInterrupt` that leaves a task ends the run
  and `asyncio.run` raises it, as on CPython, with two differences in
  what the other tasks see. CPython then cancels every pending task
  directly as well as through the main task, so a task that the main
  task's cancel also reaches counts two cancels (`cancelling()` is 2
  where it is 1 here). And when the exception leaves in the loop
  iteration where the main coroutine ends, with another task pending,
  CPython 3.14.7 raises `RuntimeError: Event loop stopped before Future
  completed.` in place of it; here `asyncio.run` raises the
  `SystemExit` or `KeyboardInterrupt`.
- When `asyncio.run`'s main coroutine has ended with no task left and
  an async generator to close, the run makes fewer loop iterations
  than CPython before it stops: a `call_soon` callback that queues the
  next one runs links 0 to 3 here and 0 to 7 on CPython 3.14.7, so a
  callback queued that late is dropped here.
- A cancelled gather raises the `CancelledError` of its last listed
  child. When that child is a task that cancelled itself with a
  message, caught it and returned before the gather was made, CPython
  3.14.7 gives the error that message; here it is `CancelledError()`.
- Near the memory limit the loop drops nothing it accepted. A done
  callback, a `call_soon` or timer callback, or a task's first step that
  has no room to start waits for one collection and is tried again; if it
  still does not fit it stays queued and `MemoryError` is raised at the
  main task's `await` (inside `asyncio.run`, at its main coroutine's
  `await`, or from `asyncio.run` itself once that coroutine has returned).
  Free memory and await again, and it runs. CPython would complete there.
  When the collection frees what earlier callbacks left behind, the start
  succeeds and the `await` returns normally, but each such collection is
  charged (a unit per 64 bytes of the memory limit), so a long queue run
  near the limit can cost far more fuel than the same queue with room;
  when it frees nothing, every `await` raises until memory is dropped.
  Which of the two a program meets moves with the heap's layout.
  `asyncio.sleep`, `loop.create_future()`, `call_soon`'s queueing,
  `add_done_callback` and settling a future wait for a collection after
  `MemoryError` and run once more, so they succeed after `pad = None`
  without `gc.collect()`; `create_task`, `gather` and making an `Event`,
  `Lock` or `Queue` do not, so call `gc.collect()` first.
- A loop future's done callbacks take their queue room when it settles:
  `set_result`, `set_exception` and `cancel` (of a future, or of a task or
  gather that cancels one) reserve it first, and with no room left raise
  `MemoryError` with nothing changed, where CPython completes. Free memory
  and settle it again.
- An unfinished async generator is closed, and its `finally` run, by
  `aclose()` and at the end of the `asyncio.run` (or `Runner`) it first
  stepped in, after the left-over tasks are cancelled, as CPython's
  `shutdown_asyncgens` does. There are no finalizers, so one that became
  garbage during the run is closed at the run's end, not when it is
  collected, and is kept alive until then; the closes run in order of
  first iteration, 256 at a time (CPython: all at once), and those first
  stepped while the others were closed (in a `finally`) are closed in one
  second pass; one first stepped during that pass is not closed. Where each
  `finally` steps a new generator, a chain of five, CPython 3.14.7 runs
  the `finally` of the first four and here the first two run. A close
  that raises `KeyboardInterrupt` or `SystemExit` stops the closing on
  CPython; here every `finally` still runs and `asyncio.run` then raises
  that exception. A generator suspended inside `try`/`except
  GeneratorExit` that becomes garbage as the main coroutine ends, with no
  loop iteration left, has its handler run by the run's end here and not
  on CPython. The run keeps
  only generators with something to run when closed: one suspended at a
  `yield` that no `try`, `with` or `async with` covers is dropped from
  its list, so its memory is freed when the program lets go of it, and if
  the program still holds it at the run's end it is not closed (it can be
  iterated on afterwards, where CPython's is finished). Nothing closes one
  in a cell whose top level awaits (no run ends there), one driven outside
  a loop, one whose `asyncio.run` the cell left unfinished, or one a cell
  left on a loop it did not close (`run_until_complete()`, a `Runner`
  without `close()`): no later cell's run closes an earlier cell's
  generators. Use `contextlib.aclosing` where the cleanup must run at a
  known point. Each generator first stepped inside a run costs one fuel
  unit, and each `asyncio.run` one.
- Callbacks still queued when `asyncio.run`'s main coroutine has ended
  run in the loop iterations its shutdown makes, as in CPython.
  `run_until_complete()` and `Runner.run()` drop them with the tasks they
  leave, where CPython runs them in the loop's next run or at `close()`.
- A task's first step and a loop callback start with the exception being
  handled where `asyncio.run` was called, as in CPython (`None` for a
  cell whose top level awaits).
- An object that is not callable passed to `add_done_callback` is
  reported with CPython's `TypeError` when the future is done, but
  `remove_done_callback` does not find it (0, CPython 1).
- Coroutines have no `cr_frame`, `cr_await` or `cr_code`.

### Other differences from CPython

- **Stdlib and host functions and classes are read-only.** Setting or
  deleting an attribute of a function or class defined by the engine's own
  stdlib code (`asyncio.Lock.x = 1`, `json.dumps.cache = {}`,
  `del asyncio.Queue.put`) or by the host (`Session::define`: a typed host
  function, a host class or host exception class, their methods:
  `fetch.calls = 0`, `Entry.__repr__ = f`) raises CPython's error for a
  builtin function or an immutable type, where CPython allows it for
  Python-level objects: these objects are shared by every reset of a
  session, so a change would reach the next cell. For the same reason a
  host function has no `__defaults__`, `__kwdefaults__` or `__dict__`, a
  stdlib function's `__kwdefaults__` and a class's `__annotations__` are
  copies, and `sys.version_info` and the other `sys` struct sequences
  refuse attribute writes, as CPython's do. Instances, subclasses and
  module attributes (`json.dumps = my_dumps`, gone after a reset) work as
  in CPython; wrap a host function in your own to keep state beside it.
  The class of a record from the host (a named tuple) refuses them too,
  which CPython's namedtuple classes do not: subclass it to add to it.
  A reset drops the record classes; the next record of a name gets a new
  one, as in a new session.
  A reset builds the builtins module's list, dict and record constants
  again, so a cell's change to one in place does not last, and forgets
  the loop `asyncio.set_event_loop` set. A stdlib method called through
  its class on one of these objects is refused as well
  (`json.JSONEncoder.__init__(json.JSONEncoder, default=f)` raises the
  `TypeError`; CPython sets the attributes on the class): make an
  instance or a subclass. `type(fetch)` is `function` and its `repr` a
  function's, though the messages name a builtin. Subclassing a stdlib
  or host class works as in CPython. A subclass of one of your own
  classes that you delete stays in memory as long as its base does.

- **Sorting.** `sorted` and `list.sort` are a stable merge sort that calls
  only `<`. For a total order the result is CPython's, but `__lt__` is
  called on other pairs and a different number of times, and a mixed-type
  list can fail on another pair first. Inconsistent comparisons, such as
  floats containing NaN or a cyclic `__lt__`, can produce a different
  order from CPython's. The sort stays stable for equal keys, and calls
  the key function once per item in input order.
  If a callback inserts into the detached list, `list.sort` raises
  `ValueError: list modified during sort` when sorting completes, even if
  the callback removes the inserted items. A callback exception takes
  precedence. An empty operation such as `clear()` on the detached list
  does not count. Extending it with an empty generator is also a no-op
  here: unlike CPython, we do not preallocate from a length hint.
- **NaN.** Floats are NaN-boxed and are not objects with an identity of
  their own: every NaN of one sign is the same object, where on CPython
  each `float('nan')` call makes another. `x == y` is `False` as in
  CPython, but everything CPython decides by identity before `==` sees
  two NaNs as the same one. With `x = float('nan')` and
  `y = float('nan')` \[M\]:
  - `x is y` is `True`, and so is `x is math.nan` and `x is x + 1`
    (CPython: `False` each).
  - Sequences compare equal and order by what follows: `[x] == [y]` and
    `(x,) == (y,)` are `True`, `[x] < [y, 1]` and `[x, 1] < [y, 2]` are
    `True` (CPython: `False`, since the NaNs differ and `x < y` is
    `False`), and the same for `deque`s and named tuples. So `sorted` of
    rows that hold NaNs, `max` of tuples and `==` of parsed records can
    give another answer than CPython, without an error.
  - Membership finds it: `y in [x]` is `True`, `[x].count(y)` is 1 and
    `[x].index(y)` is 0 (CPython: `False`, 0 and `ValueError`).
  - Sets and dicts hold one: `len({float('nan'), float('nan')})` is 1 and
    `{float('nan'): 1, float('nan'): 2}` is `{nan: 2}` (CPython: 2 and
    two keys), so counting distinct values or grouping by a key that can
    be NaN gives one group where CPython gives one per NaN object.

  A NaN with the sign bit set (`-x`, `float('-nan')`, and on x86-64
  `inf - inf`) is a second object, the same for all of them, and any
  other payload becomes the canonical one (`struct.unpack` of
  `7ff8000000000001` packs back as `7ff8000000000000`). Test with
  `math.isnan`, which is CPython's everywhere.
- **Deep comparisons** raise `RecursionError` past 1,000 levels whatever
  `Limits::recursion_depth` is.
- **A generator resumed at the recursion limit.** When `next(g)`,
  `g.send()` or `g.throw()` has no room for the generator's own frame, the
  `RecursionError` is raised at the call and the generator stays
  suspended, where CPython ends it; a later `next(g)` continues it. Each
  `yield from` level a resumption passes through counts as a frame, so a
  delegating generator is refused one level earlier per delegation than
  CPython's; refused below its own frame, it ends with the
  `RecursionError`, as CPython's does.
- **Numbers.** `math.cbrt`, `exp`, `log`, the trigonometric and hyperbolic
  functions, `erf`, `gamma`, `atan2` and float `**` can differ from glibc's
  results in the last digit (108 of 92,000 random calls \[M\]). `range`
  bounds must fit in 64 bits: `range(2**63)` raises `OverflowError`.
- **Objects.** One object holds at most 64 MiB whatever the memory limit.
  `namedtuple` and dataclasses take at most 126 fields.
- **`namedtuple` field names** that NFKC makes equal raise CPython's
  `SyntaxError` only where micro-monty carries the mapping (fullwidth
  ASCII, mathematical Latin letters and digits, the Latin ligatures, `ſ`,
  `ª`, `º`, `µ`): those characters are replaced and the rest kept, so
  other such pairs are accepted, each field reading as itself: 2,879 of
  the 3,640 single code points whose pair CPython refuses
  (`['ℌ', 'H']`), and composed sequences (`['é', 'e\u0301']`). Where a
  refused field keeps a character CPython's NFKC changes, the
  `SyntaxError` names micro-monty's key (`'e\u0301'` for CPython's
  `'é'` in `['ｅ\u0301', 'e\u0301']`) at CPython's offsets.
- **`json.loads` with hooks** parses the whole document before calling any
  hook, and nesting deeper than CPython's recursion limit parses.
- **`dir()`** of a builtin type lists its method table plus a fixed set of
  dunders, not CPython's list exactly. `help()` prints a short stub.
  `UnicodeDecodeError`'s and `UnicodeEncodeError`'s five fields are not
  in `dir()` or on the class (`hasattr(UnicodeDecodeError, 'start')` is
  `False`), a value written to an instance's `__dict__` under one of their
  names shadows it, a class with one of the two as a later base, not
  its first, has none, and an encode error of a `str` subclass instance
  holds the plain `str` as its `object`.
- **SyntaxError text** follows CPython 3.14, except that a misspelt keyword
  gets no "Did you mean", a missing comma between the items of a dict
  display gets no "Perhaps you forgot a comma?" (`{"a": 1 "b": 2}`; in a
  list, tuple or set display and in a call it does \[M\]), and a few
  carets differ.
- **`MemoryError` beside uncollected garbage.** Most operations whose
  allocation fails wait for a full collection and run once more: copies,
  constructors over a container, slices and list comprehensions succeed
  where the result fits (three dropped `s.copy()` of a 2M-item set at 256
  MiB, as in CPython \[M\]), and so do displays, function objects and
  simple constructors, so an `except MemoryError` handler that drops its
  data first can build its report (Embedding guarantees, above). A retry's collection is charged, a unit per 64
  bytes of `Limits::memory` up to 2^20, so a loop that catches `MemoryError`
  pays for each; every retry pays, also one made while another collection
  was already asked for. An iterator moves past an item before it makes
  it, as CPython's do: after a `MemoryError` making a `str`, `range` or
  dict items iterator's next item, reading on gives the item after it,
  and the refused one is not given again. A suspended generator keeps no
  dead temporary its yield saved past the next collection. Snapshots and restores do not move
  these outcomes or fuel totals; the GC mode (stress, incremental) can.
- **Address-derived values.** Which address a new object gets depends on
  when collections run (GC stress and mode, the session's limits, the
  target), so `id()`, default `repr`s and the order of sets of
  identity-hashed objects can differ between such runs \[M\].
  `id` stays unique among live objects and fixed for an object's life across
  parks and restores; `is` and value-hashed containers are unaffected.
  An address is not given out again as soon as its object dies, as
  CPython's reference counting does: `id([]) == id([])` and
  `id(object()) == id(object())` are `False` (CPython: `True`, the second
  object takes the first one's block) \[M\]. Two objects whose lives do
  not overlap can share an `id` only after a collection in between, so
  code that keeps `id`s of dead objects as keys meets fewer collisions
  than on CPython, not more.
- **An `__eq__` that changes the dict or set being searched.** A lookup
  follows CPython's rule: it goes on from where it is, and starts again
  when the compare replaced the table or the key it compared, so it
  finds a key that is present. CPython tells a replaced table by its
  address: after a compare that clears and refills the container, its
  lookup goes on or starts again by whether its allocator gave the new
  table the old one's block, which the program does not decide, and where
  it goes on it can miss a key that is there and store a second equal
  key; mm starts again. Where mm's dict table is laid out unlike
  CPython's, `__eq__` calls after such a mutation can still differ, and
  with them which keys the walk passes: a dict of 8 entries or fewer,
  whose table mm keeps in another form, and a table that grows at other
  sizes than CPython's (mm grows a small table fourfold), so an insert by
  `__eq__` replaces it at other points \[M\]. A merge of a dict into one
  that is empty when it starts (`dict(d)`, `d.copy()`, `{**d}`,
  `{} | d`) compares the keys whose hashes collide, where CPython copies
  a source with few or no deleted entries without comparing: an `__eq__`
  with a side effect runs on mm only, and one that changes the source's
  size there ends the merge with `RuntimeError: dict mutated during
  update` where CPython's copy completes \[M\].
- **A `NameError`'s import hint** names only a module this build
  imports; one the sandbox leaves out gets its redirect sentence instead,
  and the other stdlib module names CPython hints (213 with the default
  modules) get none ("Did you forget to import" above).
- **Special methods and builtins with other errors or results.** Loud
  where CPython is, with another type or text \[M, the 0.0.3 class and
  container generators and the 0.0.4 difffuzz blocks\]:
  - `del obj.a` for a data descriptor with `__set__` and no `__delete__`
    raises `AttributeError: 'K' object has no attribute 'a'` (CPython:
    `AttributeError: __delete__`).
  - `len(o)` and `bool(o)` for a `__len__` that returns an int past 64
    bits raise `TypeError: 'int' object cannot be interpreted as an
    integer` (CPython: `OverflowError: cannot fit 'int' into an
    index-sized integer`), so an `except OverflowError` misses it.
  - `reversed(o)` for a class with `__reversed__ = None` raises
    `TypeError: 'NoneType' object is not callable` (CPython: `'C' object
    is not reversible`).
  - A unary operator the class lacks, when it defines another unary
    dunder (`-o` with only `__abs__`), raises `TypeError: 'unary' not
    supported between instances of 'U' and 'U'` (CPython: `bad operand
    type for unary -: 'U'`); with no unary dunder at all the text is
    CPython's.
  - `e.add_note(note)` of a `str` subclass instance raises CPython's
    `TypeError` for a non-str (`add_note() argument must be str, not
    S`), where CPython adds it; pass `str(note)`.
  - An `OrderedDict` changed while it is iterated raises `RuntimeError:
    dictionary changed size during iteration` (CPython: `OrderedDict
    mutated during iteration`), also where CPython goes on: when the
    iterator is at the last item, or the dict has one.
  - `hash`, `len` and `iter` of an instance of a builtin type's
    subclass that does not support them name the base type:
    `unhashable type: 'list'`, `object of type 'int' has no len()`,
    `'int' object is not iterable` (CPython names the subclass, `'LS'`).
    So do `len` and `iter` of a class whose metaclass is `M`:
    `object of type 'type' has no len()` (CPython: `'M'`).
  - `type('D', (1,), {})` raises `bases must be types, not int` (CPython:
    `metaclass conflict: the metaclass of a derived class must be a
    (non-strict) subclass of the metaclasses of all its bases`).
  - In a key or element error, a class defined in a function is named
    without its qualifier: `cannot use 'P' as a set element (unhashable
    type: 'P')` (CPython: `'f.<locals>.P'`).
  - `object(1)` raises `object() takes no arguments (1 given)` (CPython:
    `object() takes no arguments`), and `filter(None)` `filter() missing 1
    required positional argument: 'iterable'` (CPython: `filter expected
    2 arguments, got 1`).
  - In Monty's `args__macro_errors.py`, 28 calls to the bundled Python
    wrappers in `bisect` and `datetime` raise `TypeError` on both engines
    but get different messages \[M\]:
    - `bisect_left`, `bisect_right`, `insort_left`, and `insort_right`
      (20 calls): with neither required argument or only `a`, with five
      positional arguments, or with `a` or `lo` passed twice, the Python
      binder uses different missing, excess, or duplicate argument wording.
    - `datetime.date` and `datetime.datetime` constructors (5 calls): a
      non-integer `year` can lose to a missing `month` or duplicate `hour`,
      and a non-integer `month` to a missing `day`. An unknown keyword can
      win over a duplicate `year`, and the first duplicate in keyword
      order can win over an earlier parameter in the signature. CPython
      converts slots in parameter order as it binds them, so `__index__`
      can run before a later duplicate or unknown keyword is rejected.
      The bundled wrappers finish binding before converting, and check
      leftover keywords in the order the caller supplied them.
    - Bound `date.isoformat` (3 calls): an extra keyword, an extra
      positional argument plus a keyword, or an extra positional argument
      alone gets a Python argument error instead of the C method's `takes
      no keyword arguments` or `takes no arguments` wording.
  - An unknown format code for a `bool` or an `int` subclass names
    `'int'`: `format(True, 's')` raises `Unknown format code 's' for
    object of type 'int'` (CPython: `'bool'`, or the subclass's name). A
    str spec with grouping and a precision, such as
    `'{:.8_n}'.format('')`, raises `Unknown format code 'n' for object of
    type 'str'` (CPython: `Cannot specify '_' with 'n'.`).
  - `heapq.heappop([])` raises `IndexError: pop from empty list`
    (CPython: `index out of range`).
  - `itertools.islice(it, start, stop)` with `stop` below -1 raises
    `Stop argument for islice() must be None or an integer: 0 <= x <=
    sys.maxsize.` (CPython: `Indices for islice() ...`, and `Stop
    argument` only for -1).
  - `range(2 ** 70, 'ab')` raises `OverflowError: Python int too large
    to convert to C ssize_t` (CPython: `TypeError: 'str' object cannot be
    interpreted as an integer`): an argument past 64 bits is refused
    before a later one's type is checked.
  - `str % x` for a right operand that is a `bytearray` raises
    `TypeError: not all arguments converted during string formatting`,
    where CPython takes it as a mapping with nothing to look up
    (`'3' % bytearray(b'q')` is `'3'`).
  - `slice` objects do not order: `slice(1, 2) < slice(1, 3)` raises
    `TypeError: '<' not supported between instances of 'slice' and
    'slice'` (CPython compares them as tuples), so a `sorted()` of slices
    raises.
  - A `typing.Protocol` class and an ABC as bases of one class
    (`class C(SizedProto, abc.ABC)`, or a `collections.abc` class) raise
    `TypeError: metaclass conflict: ...`: CPython's protocol metaclass
    derives from `ABCMeta`, micro-monty's from `type`.

  Five are silent:
  - `isinstance` against a `@runtime_checkable` protocol tests each
    member with `hasattr`, where CPython looks it up statically: an
    object whose `__getattr__` answers every name matches, a member set
    to `None` counts as present, and a property that raises passes its
    exception on (CPython: `False`, `False`, `True`). `issubclass`
    against a protocol is nominal: `issubclass(list, SizedProto)` is
    `False` (CPython checks a protocol of methods structurally). A class
    that derives from a protocol with an `abc.abstractmethod` and leaves
    it abstract can be instantiated (CPython: `TypeError`).
  - `type(C.__hash__)` and `type(C().__init__)` are
    `builtin_function_or_method` (CPython: `wrapper_descriptor` and
    `method-wrapper`).
  - `type(reversed(t))` of a tuple is `list_reverseiterator`, and of an
    object reversed through its `__len__` and `__getitem__` (a tuple
    subclass that overrides them too) `generator` (CPython: `reversed`
    for both); neither has `__length_hint__`.
  - `type(iter(o))` of an object that has only `__getitem__` is
    `generator` (CPython: `iterator`).
  - `map` and `filter` objects, and `zip` and `enumerate` objects over an
    iterator that is not builtin (or a strict `zip`, or an `enumerate`
    start with `__index__`), are generators too (`type(map(f, xs))` is
    `generator`). They and the `__getitem__` iterator above behave as
    CPython's iterators after an exception from the function or the
    iterator they read: it reaches the caller of `next()`, and the next
    `next()` goes on (a strict `zip` or `map` checks the lengths again).
    Once their iterator has raised `StopIteration` they end for good,
    where CPython asks it again, which only an iterator that goes on
    after its `StopIteration` tells apart. `map` of one iterable, `filter`
    and `enumerate` call the `__iter__` of the iterator they read once
    more than CPython does, and again after each exception it raised.
  - A `deque`'s iterator that has reached the end raises `StopIteration`
    when the deque changes afterwards (CPython: `RuntimeError: deque
    mutated during iteration`).
  - `list(o)`, `sorted(o)`, `bytes(o)` and `list.extend(o)`
    do not call `__len__` or `__length_hint__` as a length hint, so a
    hint that is negative (CPython: `ValueError: __len__() should return
    >= 0`) or past 64 bits (`OverflowError`) is never seen and the items
    are read as usual. Only a broken `__len__` meets it.
- **Did you forget 'await'.** A `TypeError` or `AttributeError` over a
  coroutine, a host future or a gather ends its report with `. Did you forget
  'await'?`, which CPython does not print; `str(e)` and `e.args` are
  CPython's ("Did you forget 'await'" above).
- **Smaller ones.** `~` on a bool writes no `DeprecationWarning` (CPython
  3.14 warns that it is deprecated); `io.StringIO.seek` accepts a float;
  a set display of constants whose hashes collide can iterate in another
  order; a dataclass's generated `__doc__` shows an annotation as written
  (`typing.Optional[int]`, CPython's `int | None`; a user class `R`,
  CPython's `__main__.R`; `typing.Any` written so, CPython's `Any`) and is `None` with `init=False` and a hand-written
  `__init__`; a dataclass's `InitVar` with `init=False` reaches
  `__post_init__` as that name in the globals of the module that applied
  the decorator, else `NameError`, where CPython reads the class's own
  module and then the builtins (an `InitVar` named `id` gets the builtin
  there); `re`'s ignore-case matching
  misses a few case folds (`ﬅ`/`ﬆ`, the Kelvin sign in a class range);
  `OSError(errno, msg)` gives CPython's subclass for the errnos whose
  classes exist (1, 2, 13, 17, 20, 21, 110) and stays `OSError` for the
  others, and its `args` keeps a file name (`OSError(2, 'x', 'f').args`
  is `(2, 'x', 'f')`, CPython's `(2, 'x')`); `gen.throw(cls)` runs the
  class's constructor in `throw()`'s caller, so its frames are not under
  the generator's in a traceback; a Python descriptor stored as a special
  method is bound, except as `__init__`, as `__index__` under `hex()` and
  as `__bytes__`, and a `property` there is refused; the
  duplicate-keyword `TypeError` of a `functools.partial` and of an
  instance with `__call__` names `function`, where CPython prints the
  object's repr; a guest that formats a `NameError`'s name hint through
  `traceback` pays 3 fuel units more than in 0.0.2 for each, for the
  builtins `exit`, `quit` and `input` \[M\].
- Stdlib index conversion normalizes `__index__` results of type `bool`
  or a strict `int` subclass without CPython's `DeprecationWarning`.

### Code size limits

Source CPython compiles can fail to compile on micro-monty past these
limits, always with a `CompileError`, never a crash:

- **Nesting, 200 levels** (`RecursionError: maximum recursion depth
  exceeded during compilation`). Each bracket, call, conditional arm,
  unary operator, `**` and block counts one, a lambda two. A chain is one
  level whatever its length: operators (`a + b - c * d`), attribute,
  subscript and call chains (`x.f(1)[0].g()`), conditional expressions
  chained in their `else`, `elif` arms, f-string fields and string
  concatenation, up to 100,000 chain operators per expression.
- **255 registers per function** (`SyntaxError: micro-monty does not support
  expressions needing more than 255 registers`). Every value an expression
  holds while computing another takes one: unpacking into more than about
  250 targets, more than about 250 decorators on one definition, nested
  calls more than 85 deep or nested dicts more than 127 deep. Lists, tuples,
  dicts, sets, call arguments and f-strings of any length do not.
- **250 local variables per function** (`SyntaxError: micro-monty does not
  support functions with more than 250 local variables`). Module and class
  bodies are not limited.
