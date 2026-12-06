//! Snapshot images written by an earlier build, kept in `tests/golden/`
//! (docs/spec.md §9.3, "Compatibility"). Under the snapshot build id that
//! wrote them, each image restores and continues exactly as the session
//! that wrote it did, however the code changed since: the id covers what
//! an image's meaning rests on, not the source. Under another id (after a
//! layout, table, bytecode or codec change) an image is refused before
//! anything else is read, as `Incompatible`.
//!
//! A change that moves the id blesses the images again in the same commit:
//!
//! ```text
//! MM_BLESS=1 cargo test --release --locked -p micro-monty --test golden
//! ```
//!
//! It runs each scenario afresh and writes its image again, but writes
//! nothing and fails if a session's continuation differs from the
//! committed transcript (`*.txt`), so blessing never hides a change in
//! behavior. To change a transcript on purpose, delete it and bless again;
//! the commit then shows the new one. `cargo xtask check` runs this test
//! the same way and fails while the images carry another id, or while a
//! fresh run of a scenario writes other bytes than its committed image
//! (a change that moved an image without moving the id: bless again).
//! Debug builds skip it: under `cargo test --workspace`, mm-cli's opt-in
//! modules unify into the facade and give it another id.
#![allow(clippy::expect_used, clippy::panic, reason = "tests")]

use micro_monty::{
    Engine, EngineConfig, HostModule, HostParam, HostSignature, HostValue, ParkReason, Progress,
    Resume, Session, SessionTemplate, SnapshotError,
};
use std::{
    fmt::Write as _,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// A cell that parks at its first host call, inside a keyed sort, over a
/// heap of most builtin types, user classes, closures, a suspended
/// generator and live iterators.
const SYNC: &str = r#"
import json
from collections import OrderedDict, defaultdict, Counter, deque, namedtuple

class Shape:
    count = 0
    def __init__(self, name, *dims):
        self.name = name
        self.dims = dims
        Shape.count += 1
    def area(self):
        r = 1
        for d in self.dims:
            r *= d
        return r
    def __repr__(self):
        return f"{type(self).__name__}({self.name!r}, {self.dims})"

class Square(Shape):
    def __init__(self, side):
        super().__init__("square", side, side)
    @property
    def side(self):
        return self.dims[0]
    @staticmethod
    def unit():
        return Square(1)
    @classmethod
    def named(cls):
        return cls.__name__

Point = namedtuple("Point", "x y")

def squares(n):
    for i in range(n):
        yield i * i

def counter_from(start):
    count = start
    def bump(by=1):
        nonlocal count
        count += by
        return count
    return bump

gen = squares(10)
first = [next(gen), next(gen)]
bump = counter_from(100)
bump()
bump(5)
it = iter([10, 20, 30])
next(it)
en = enumerate("xyz")
next(en)
zp = zip("ab", [1, 2])
rv = reversed([1, 2, 3])
next(rv)
data = {
    "ints": [1, -2, 3 ** 80, 2 ** 64],
    "floats": (0.5, -1e300, float("inf")),
    "nested": {"a": [1, {"b": (2, 3)}], (1, 2): frozenset({4, 5})},
    "bytes": b"\x00\xffmm",
    "ba": bytearray(b"hello"),
    "r": range(3, 30, 4),
    "s": slice(1, None, 2),
    "set": {1, "two", (3,)},
}
od = OrderedDict(a=1, b=2)
dd = defaultdict(list)
dd["k"].append(1)
ctr = Counter("abracadabra")
dq = deque([1, 2, 3], maxlen=5)
shapes = [Shape("box", 2, 3, 4), Square(5), Square.unit()]
pt = Point(3, 4)
try:
    {}["missing"]
except KeyError as e:
    caught = e
view = data.keys()
text = json.dumps({"k": [1, 2, {"x": None}]}, sort_keys=True)
words = ["pear", "fig", "banana", "kiwi"]
ranked = sorted(words, key=lookup)
rest = [next(gen), next(it), next(en), list(zp), next(rv)]
print(first, rest, bump(), ranked)
print(sorted(data), data["ints"][2] % 1000, data["r"][2], data["s"])
print(od, dict(dd), ctr.most_common(2), dq, pt, pt._replace(x=9))
print([repr(s) for s in shapes], [s.area() for s in shapes], shapes[1].side, Square.named(), Shape.count)
print(repr(caught), sorted(view, key=str), text, data["ba"].upper(), data["bytes"].hex())
f"{len(ranked)}:{ranked[0]}"
"#;

/// A cell whose tasks all wait on host futures under `asyncio.gather`.
const ASYNC: &str = r#"
import asyncio

async def get(k):
    v = await fetch(k)
    return k, v * 2

async def main():
    pairs = await asyncio.gather(get("a"), get("bb"), get("ccc"))
    return dict(pairs)

out = await main()
print(sorted(out.items()))
out
"#;

const SCENARIOS: [(&str, &str); 2] = [("sync", SYNC), ("async", ASYNC)];

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn engine() -> Engine {
    Engine::new(EngineConfig::default())
}

/// `lookup(key: str) -> int` (answered with the key's length) and the
/// async `fetch(key: str) -> int` (answered by call id), in the builtins.
fn host() -> HostModule {
    let typed = |name: &str| HostSignature {
        name: name.to_owned(),
        params: vec![HostParam {
            name: "key".to_owned(),
            annotation: "str".to_owned(),
            ..HostParam::default()
        }],
        returns: "int".to_owned(),
        ..HostSignature::default()
    };
    HostModule {
        name: String::new(),
        functions: vec![typed("lookup"), typed("fetch")],
        ..HostModule::default()
    }
}

/// Collects the session's output.
fn capture(s: &mut Session) -> Arc<Mutex<String>> {
    let out = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&out);
    s.set_output(Box::new(move |t| {
        if let Ok(mut o) = sink.lock() {
            o.push_str(t);
        }
    }));
    out
}

/// Runs `s` from stop `p` to the end of its cell, answering every host
/// call by the script, and returns the transcript: each stop, the output
/// and how the cell ended.
fn finish(s: &mut Session, mut p: Progress, out: &Mutex<String>) -> String {
    let mut t = String::new();
    loop {
        let resume = match p {
            Progress::HostCall {
                call, name, args, ..
            } => {
                let _ = writeln!(t, "call {call} {name} {args:?}");
                match (name.as_str(), args.first()) {
                    ("lookup", Some(HostValue::Str(k))) => {
                        Resume::Value(HostValue::Int(i64::try_from(k.len()).unwrap_or(0)))
                    }
                    _ => Resume::Future,
                }
            }
            Progress::Waiting { calls } => {
                let _ = writeln!(t, "waiting {calls:?}");
                Resume::Batch(
                    calls
                        .iter()
                        .map(|&c| (c, Ok(HostValue::Int(i64::try_from(c).unwrap_or(0) * 10))))
                        .collect(),
                )
            }
            Progress::Parked { .. } => Resume::Continue,
            Progress::Complete(c) => {
                let out = out.lock().map_or_default(|o| o.clone());
                let _ = writeln!(t, "output:\n{out}complete {:?}", c.map(|c| c.repr));
                return t;
            }
            Progress::Error(e) => {
                let _ = writeln!(t, "error {}", e.traceback);
                return t;
            }
            other => panic!("unexpected {other:?}"),
        };
        p = s.resume(resume).expect("resume");
    }
}

/// A scenario run afresh: its image at its first stop for the host, and the
/// transcript of the session's continuation from there. The same bytes on
/// every run of one build: the scenarios read no clock and no entropy.
fn fresh(name: &str, cell: &str) -> (Vec<u8>, String) {
    let e = engine();
    let mut s = Session::new(&e).expect("session");
    s.define(&host()).expect("define");
    let out = capture(&mut s);
    let mut p = s.start(&e.compile(cell, &format!("{name}.py")).expect("compile"));
    while let Progress::HostCall { ref name, .. } = p
        && name == "fetch"
    {
        p = s.resume(Resume::Future).expect("resume");
    }
    assert!(
        matches!(p, Progress::HostCall { .. } | Progress::Waiting { .. }),
        "{name}: {p:?}"
    );
    let image = s.snapshot().expect("snapshot");
    if let Ok(mut o) = out.lock() {
        o.clear();
    }
    let transcript = finish(&mut s, p, &out);
    (image, transcript)
}

/// Writes each scenario's image at its first stop for the host, once the
/// session that wrote it has continued from there to the committed
/// transcript in every scenario (a missing transcript is written).
fn bless() {
    fs::create_dir_all(dir()).expect("tests/golden");
    let mut blessed = Vec::new();
    let mut changed = String::new();
    for (name, cell) in SCENARIOS {
        let (image, transcript) = fresh(name, cell);
        let txt = dir().join(format!("{name}.txt"));
        if txt.exists() {
            let committed = fs::read_to_string(&txt).expect("transcript");
            if committed != transcript {
                let _ = write!(
                    changed,
                    "\n{name}.txt, committed:\n{committed}{name}, now:\n{transcript}"
                );
            }
        } else {
            fs::write(&txt, &transcript).expect("write transcript");
        }
        blessed.push((name, image));
    }
    assert!(
        changed.is_empty(),
        "nothing blessed: a continuation differs from its committed transcript. \
         If the change is intended, delete the transcript, bless again and say \
         why in the commit.{changed}"
    );
    for (name, image) in blessed {
        fs::write(dir().join(format!("{name}.mmsnap")), image).expect("write image");
    }
}

fn golden(name: &str) -> (Vec<u8>, [u8; 32]) {
    let image = fs::read(dir().join(format!("{name}.mmsnap"))).expect("a blessed image");
    let id = micro_monty::image_build_id(&image).expect("an image");
    (image, id)
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only, in the facade's own build: \
              cargo test --release --locked -p micro-monty --test golden"
)]
fn golden_images_continue_under_the_build_id_that_wrote_them() {
    if std::env::var_os("MM_BLESS").is_some() {
        bless();
    }
    for (name, cell) in SCENARIOS {
        let (image, id) = golden(name);
        assert!(
            &id == micro_monty::build_id(),
            "{name}: the golden images carry snapshot build id {:02x?}…, this \
             build has {:02x?}…. A change to a hashed codec, layout, table or \
             bytecode, or to SNAPSHOT_EPOCH, moved it (docs/spec.md §9.3); bless \
             them again in the same commit: \
             MM_BLESS=1 cargo test --release --locked -p micro-monty --test golden",
            &id[..4],
            &micro_monty::build_id()[..4]
        );
        // The committed image is the one this build writes: a change that
        // moves what a session holds at the stop without moving the id
        // would otherwise leave an image no build writes any more.
        let (now, _) = fresh(name, cell);
        assert!(
            now == image,
            "{name}: this build writes another image for the scenario ({} bytes) than \
             the committed one ({} bytes), under the same build id. Bless again in the \
             same commit: \
             MM_BLESS=1 cargo test --release --locked -p micro-monty --test golden; \
             and if a session restored from the old image would not continue as one \
             from the new, SNAPSHOT_EPOCH is due too (docs/spec.md §9.3)",
            now.len(),
            image.len()
        );
        let expected = fs::read_to_string(dir().join(format!("{name}.txt"))).expect("txt");
        // Restored checked, and instantiated trusted from a template the
        // same engine checked: the same session, which continues the same.
        let e = engine();
        let template = SessionTemplate::from_image(&e, image.clone()).expect("a template");
        let mut sessions = [
            e.restore(&image)
                .expect("an image of this build id restores"),
            template.instantiate().expect("instantiates trusted"),
        ];
        let [checked, trusted] = &mut sessions;
        assert!(
            checked.snapshot().expect("snapshot") == trusted.snapshot().expect("snapshot"),
            "{name}: a trusted instantiation's image differs from a checked restore's"
        );
        for s in &mut sessions {
            s.set_fuel_total(Some(1 << 40));
            let out = capture(s);
            let p = s.pending().expect("stopped for the host");
            assert_eq!(finish(s, p, &out), expected, "{name}");
        }
        assert_eq!(sessions[0].fuel_total(), sessions[1].fuel_total(), "{name}");
    }
}

/// Runs cell `src` in `s` to its end, refuelling parks; `false` if it
/// stopped for the host.
fn run_to_end(s: &mut Session, e: &Engine, src: &str, name: &str) -> bool {
    let Ok(code) = e.compile(src, name) else {
        return true;
    };
    let mut p = s.start(&code);
    loop {
        match p {
            Progress::Parked {
                reason: ParkReason::Fuel,
            } => {
                s.set_fuel(Some(1 << 30));
                p = s.resume(Resume::Continue).expect("resume");
            }
            Progress::Parked { .. } => p = s.resume(Resume::Continue).expect("resume"),
            Progress::Complete(_) | Progress::Error(_) => return true,
            _ => return false,
        }
    }
}

/// A cell that reads every global of a session's state.
const SURVEY: &str = r"
import gc
gc.collect()
for _k in sorted(k for k in globals() if not k.startswith('_')):
    _v = globals()[_k]
    try:
        _r = repr(_v)[:300]
    except BaseException as _x:
        _r = type(_x).__name__
    print(_k, type(_v).__name__, _r)
";

/// TPL-1's acceptance: for each own case's end state, the image a
/// template captured restores checked, the template's trusted
/// instantiation gives the image that checked restore gives, and both
/// continue with the same output and fuel.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release --locked -p micro-monty --test golden"
)]
fn templates_of_own_case_end_states_instantiate_trusted_as_restored_checked() {
    let own = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance/own");
    let mut cases: Vec<_> = fs::read_dir(&own)
        .expect("conformance/own")
        .map(|d| d.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "py"))
        .collect();
    cases.sort();
    assert!(cases.len() > 250, "{} own cases", cases.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let compared = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some(path) =
                    cases.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    if trusted_matches_checked(path) {
                        compared.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            });
        }
    });
    let compared = compared.into_inner();
    assert!(compared > 250, "only {compared} own cases end idle");
}

/// [`templates_of_own_case_end_states_instantiate_trusted_as_restored_checked`]
/// for the case at `path`; `false` if it does not end idle.
fn trusted_matches_checked(path: &std::path::Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).expect("a name");
    let src = fs::read_to_string(path).expect("source");
    let e = engine();
    let mut s = Session::new(&e).expect("session");
    if !run_to_end(&mut s, &e, &src, name) {
        return false;
    }
    let Ok(template) = SessionTemplate::capture(&e, &mut s) else {
        return false;
    };
    drop(s);
    let mut sessions = [
        e.restore(template.image()).expect("restores checked"),
        template.instantiate().expect("instantiates trusted"),
    ];
    let [checked, trusted] = &mut sessions;
    assert!(
        checked.snapshot().expect("snapshot") == trusted.snapshot().expect("snapshot"),
        "{name}: a trusted instantiation's image differs from a checked restore's"
    );
    let mut ends = Vec::new();
    for s in &mut sessions {
        s.set_fuel_total(Some(1 << 40));
        let out = capture(s);
        assert!(run_to_end(s, &e, SURVEY, "survey.py"), "{name}");
        let out = out.lock().map_or_default(|o| o.clone());
        ends.push((out, s.fuel_total(), s.snapshot().expect("snapshot")));
    }
    assert!(
        ends[0] == ends[1],
        "{name}: the sessions continue differently"
    );
    true
}

trait NewImage {
    /// The image of a new session of this engine.
    fn snapshot_of_new(&self) -> Vec<u8>;
}

impl NewImage for Engine {
    fn snapshot_of_new(&self) -> Vec<u8> {
        Session::new(self)
            .expect("session")
            .snapshot()
            .expect("snapshot")
    }
}

/// Settings whose clock and entropy give every session the same reads
/// (as `mm exec --digest` pins them).
fn pinned() -> micro_monty::SessionSettings {
    let mut settings = micro_monty::SessionSettings::default();
    settings.wall_clock = Some(Box::new(|| 1_794_000_000.0));
    let mut n = 0u64;
    settings.entropy = Some(Box::new(move |buf: &mut [u8]| {
        for byte in buf {
            n += 1;
            *byte = n.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_be_bytes()[0];
        }
    }));
    settings
}

/// An engine whose next session copies its kept new-session state: its
/// first two sessions are made and dropped (the second builds and keeps it).
fn copying_engine() -> Engine {
    let e = engine();
    for _ in 0..2 {
        drop(Session::new(&e).expect("session"));
    }
    e
}

/// A session copied from an engine's kept new-session state is the
/// session a build makes: the same image before any cell, and for every
/// own case the same output, fuel and end-state image (heap addresses,
/// free lists and capacities included, which the image records).
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release --locked -p micro-monty --test golden"
)]
fn copied_new_sessions_are_built_ones_on_every_own_case() {
    let own = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance/own");
    let mut cases: Vec<_> = fs::read_dir(&own)
        .expect("conformance/own")
        .map(|d| d.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "py"))
        .collect();
    cases.sort();
    assert!(cases.len() > 250, "{} own cases", cases.len());
    let fresh = Session::new(&engine())
        .expect("session")
        .snapshot()
        .expect("snapshot");
    assert_eq!(
        copying_engine().snapshot_of_new(),
        fresh,
        "a copied new session's image differs from a built one's"
    );
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some(path) =
                    cases.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    let name = path.file_name().and_then(|n| n.to_str()).expect("a name");
                    let src = fs::read_to_string(path).expect("source");
                    let mut ends = Vec::new();
                    for e in [engine(), copying_engine()] {
                        let mut s = Session::new_with(&e, pinned()).expect("session");
                        s.set_fuel_total(Some(1 << 40));
                        let out = capture(&mut s);
                        let idle = run_to_end(&mut s, &e, &src, name);
                        let out = out.lock().map_or_default(|o| o.clone());
                        let image = idle.then(|| s.snapshot().expect("snapshot"));
                        ends.push((out, s.fuel_total(), s.pending().is_some(), image));
                    }
                    assert!(
                        ends[0] == ends[1],
                        "{name}: a copied session ran differently"
                    );
                }
            });
        }
    });
}

/// Code reclamation, which no own case reaches (it waits for 16 KiB of
/// code loaded since the last), compacts a copied session's code as a
/// built one's: the same images after it, and each restores checked.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release --locked -p micro-monty --test golden"
)]
fn copied_sessions_reclaim_code_as_built_ones() {
    let mut images = Vec::new();
    for e in [engine(), copying_engine()] {
        let mut s = Session::new_with(&e, pinned()).expect("session");
        for cell in 0..60 {
            let mut src = String::new();
            for f in 0..20 {
                let _ = writeln!(
                    src,
                    "def f{f}(x):\n    return [x * {cell} + i for i in range({f})]"
                );
            }
            let _ = writeln!(src, "keep{cell} = f3 if {cell} % 7 == 0 else None");
            assert!(run_to_end(&mut s, &e, &src, "cell.py"));
        }
        let image = s.snapshot().expect("snapshot");
        e.restore(&image).expect("restores checked");
        images.push(image);
    }
    assert!(
        images[0] == images[1],
        "a copied session reclaimed code differently"
    );
}

/// Whatever a session does to its builtins, type objects, interned
/// strings, modules and prelude, the next session copied from the same
/// engine starts as a built one: the copy shares nothing mutable with the
/// kept state.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release --locked -p micro-monty --test golden"
)]
fn a_session_changes_nothing_in_the_next_copy() {
    let e = copying_engine();
    let fresh = Session::new(&engine())
        .expect("session")
        .snapshot()
        .expect("snapshot");
    let mut s = Session::new(&e).expect("session");
    s.define(&HostModule::untyped("", &["extra"]))
        .expect("define");
    let src = "
import sys, asyncio, json, dataclasses
for t in (int, str, list, dict, ValueError, object):
    try:
        t.attr = 1
    except (TypeError, AttributeError):
        pass
class C(Exception): pass
C.attr = 1
@dataclasses.dataclass
class D:
    x: int = 1
async def f():
    return 1
asyncio.run(f())
print(type(extra).__name__, len(sys.modules) > 1)
";
    // 5,000 new names: the intern table and the globals grow past what a
    // new session reserved.
    let mut names = String::new();
    for i in 0..5000 {
        let _ = writeln!(names, "n{i} = {i}");
    }
    let src = format!("{src}{names}");
    let out = capture(&mut s);
    assert!(run_to_end(&mut s, &e, &src, "mutate.py"));
    let printed = out.lock().map_or_default(|o| o.clone());
    assert!(printed.ends_with("True\n"), "{printed}");
    drop(s);
    for _ in 0..2 {
        let mut s = Session::new(&e).expect("session");
        assert_eq!(
            s.snapshot().expect("snapshot"),
            fresh,
            "a copy saw an earlier session's changes"
        );
        let out = capture(&mut s);
        let check = "
import sys
try:
    extra
    print('extra')
except NameError:
    print('no extra')
print(sorted(sys.modules), hasattr(int, 'attr'), 'n4999' in globals())
";
        assert!(run_to_end(&mut s, &e, check, "check.py"));
        assert_eq!(
            out.lock().map_or_default(|o| o.clone()),
            "no extra\n['sys'] False False\n"
        );
    }
}

/// An image whose id another build wrote (as after a layout change) is
/// refused as `Incompatible` before anything else is read.
#[test]
fn a_golden_image_under_another_build_id_is_incompatible() {
    if std::env::var_os("MM_BLESS").is_some() {
        return; // the other test is writing the images
    }
    let (mut image, _) = golden("sync");
    image[10] ^= 0x5a;
    let n = image.len();
    let sum = mm_core::xxh64(&image[..n - 8], 0);
    image[n - 8..].copy_from_slice(&sum.to_le_bytes());
    let id = micro_monty::image_build_id(&image).expect("an image");
    assert_ne!(&id, micro_monty::build_id());
    assert_eq!(
        engine().restore(&image).err(),
        Some(SnapshotError::Incompatible {
            format: micro_monty::SNAPSHOT_FORMAT,
            build_id: id
        })
    );
}

/// A capture collects the session first: what the setup dropped is not in
/// the template, which every session made from it reads whole.
#[test]
fn a_template_is_captured_from_a_collected_session() {
    let e = engine();
    let mut s = Session::new(&e).expect("session");
    // The previous collection's live count selects lazy sweeping. Keep
    // enough reachable bytes across both collections to exercise that path.
    assert!(run_to_end(
        &mut s,
        &e,
        "ballast = 'x' * (34 << 20)",
        "big.py"
    ));
    let initial = SessionTemplate::capture(&e, &mut s).expect("large setup");
    assert!(initial.image().len() > 32 << 20);
    drop(initial);
    assert!(run_to_end(
        &mut s,
        &e,
        "mark = ''.join(['qzqz', 'dropped', 'qzqz'])\npairs = [(mark * 400 + str(i), 'keep' * 400 + str(i)) for i in range(512)]\nkept = [p[1] for p in pairs]\ndel pairs, mark",
        "m.py"
    ));
    let before = s.snapshot().expect("snapshot");
    assert!(before.windows(15).any(|w| w == b"qzqzdroppedqzqz"));
    let collections = s.gc_collections();
    let template = SessionTemplate::capture(&e, &mut s).expect("captured");
    assert_eq!(s.gc_collections(), collections + 1);
    assert!(!s.gc_sweeping());
    assert!(
        !template
            .image()
            .windows(15)
            .any(|w| w == b"qzqzdroppedqzqz")
    );
    assert!(template.image().len() + 512 * 6000 < before.len());
    // The captured session goes on as the template's sessions do.
    assert!(s.snapshot().expect("snapshot") == template.image());
    let mut made = template.instantiate().expect("instantiates");
    assert!(made.snapshot().expect("snapshot") == template.image());
}

/// A template's image is read trusted, [`SessionTemplate::capture`]'s
/// from its first instantiation, without the checksum or the walks. Bytes
/// that come from outside go through a checked read, [`Engine::restore`]'s
/// and [`SessionTemplate::from_image`]'s: its walks refuse a change the
/// checksum does not see (resealed here), its checksum any changed byte.
#[test]
fn a_corrupted_captured_template_is_refused() {
    let reseal = |image: &mut Vec<u8>| {
        let n = image.len();
        let sum = mm_core::xxh64(&image[..n - 8], 0);
        image[n - 8..].copy_from_slice(&sum.to_le_bytes());
    };
    let e = engine();
    let mut s = Session::new(&e).expect("session");
    assert!(run_to_end(
        &mut s,
        &e,
        "marker = 'qzqzmarkerqzqz' * 3",
        "m.py"
    ));
    let template = SessionTemplate::capture(&e, &mut s).expect("captured");

    // Invalid UTF-8 in a str, under a valid checksum: only a checked
    // read's walk of the heap sees it.
    let mut image = template.image().to_vec();
    let at = image
        .windows(14)
        .position(|w| w == b"qzqzmarkerqzqz")
        .expect("the str's bytes");
    image[at] = 0xff;
    reseal(&mut image);
    assert!(
        matches!(e.restore(&image), Err(SnapshotError::Corrupt { .. })),
        "a checked restore walks the heap"
    );
    assert!(
        matches!(
            SessionTemplate::from_image(&e, image),
            Err(SnapshotError::Corrupt { .. })
        ),
        "a template from an image is checked"
    );

    // Any changed byte: a checked read's checksum.
    let mut image = template.image().to_vec();
    let n = image.len();
    image[n / 2] ^= 1;
    let checksum = SnapshotError::Corrupt {
        what: "checksum".to_owned(),
    };
    assert_eq!(e.restore(&image).err(), Some(checksum.clone()));
    assert_eq!(SessionTemplate::from_image(&e, image).err(), Some(checksum));
    template
        .instantiate()
        .expect("the template itself is intact");
}

#[test]
fn fresh_copy_retargets_across_limits() {
    use micro_monty::Limits;
    let base = Engine::new(EngineConfig::new());
    // Populate `FreshVm` (kept from the 2nd session onward).
    drop(Session::new(&base).expect("first"));
    drop(Session::new(&base).expect("second"));

    let make_limits = |memory, recursion_depth, fuel| {
        let mut l = Limits::default();
        l.memory = memory;
        l.recursion_depth = recursion_depth;
        l.fuel = fuel;
        l
    };
    let variants = [
        make_limits(2 << 20, 50, Some(500)),
        make_limits(4 << 20, 200, Some(10_000)),
        make_limits(8 << 20, 100, None),
    ];
    for lim in variants {
        let e_copy = base.with_limits(lim);
        let e_fresh = Engine::with_module_cache(EngineConfig::new().with_limits(lim), 0);
        let mut s_copy = Session::new(&e_copy).expect("copied session");
        let mut s_fresh = Session::new(&e_fresh).expect("fresh session");
        let code = e_fresh
            .compile("x = sum(range(40))\nx", "t.py")
            .expect("compile");
        let p_copy = s_copy.start(&code);
        let p_fresh = s_fresh.start(&code);
        assert_eq!(p_copy, p_fresh, "progress must match for limits {lim:?}");
        assert_eq!(
            s_copy.snapshot().expect("snap copy"),
            s_fresh.snapshot().expect("snap fresh"),
            "post-cell snapshot must match byte-for-byte for limits {lim:?}"
        );
    }

    // Too-small memory limit must still fail cleanly with MemoryError.
    let tiny = base.with_limits(make_limits(1024, 100, None));
    assert!(Session::new(&tiny).is_err(), "tiny memory limit must fail");
}

#[test]
fn template_fork_idle_matches_checked_restore() {
    let e = engine();
    let mut s = Session::new(&e).expect("session");
    assert!(run_to_end(
        &mut s,
        &e,
        "import json, re\nDATA = json.loads('[1, 2, 3]')\nPAT = re.compile(r'\\d+')\ndef f(x):\n    return sum(DATA) + len(PAT.findall(x))\n",
        "setup.py"
    ));
    let t_cap = SessionTemplate::capture(&e, &mut s).expect("capture");
    let t_img = SessionTemplate::from_image(&e, t_cap.image().to_vec()).expect("from_image");

    let code = e.compile("f('a1b22c333')", "cell.py").expect("compile");
    let mut s_checked = e.restore(t_cap.image()).expect("checked restore");
    let mut s_cap = t_cap.instantiate().expect("instantiate capture");
    let mut s_img = t_img.instantiate().expect("instantiate from_image");

    let p_checked = s_checked.start(&code);
    assert_eq!(s_cap.start(&code), p_checked);
    assert_eq!(s_img.start(&code), p_checked);
    assert_eq!(
        s_cap.snapshot().expect("snap cap"),
        s_checked.snapshot().expect("snap checked")
    );
    assert_eq!(
        s_img.snapshot().expect("snap img"),
        s_checked.snapshot().expect("snap checked")
    );

    // Mutate `s_cap`, then `reset_to` both templates across enough uses to
    // exercise both the cold restore path and the promoted cached-fork path.
    for _ in 0..5 {
        assert!(run_to_end(&mut s_cap, &e, "DATA.append(99)", "mut.py"));
        s_cap.reset_to(&t_cap).expect("reset_to capture");
        assert_eq!(s_cap.start(&code), p_checked);
        assert_eq!(
            s_cap.snapshot().expect("snap reset_to cap"),
            s_checked.snapshot().expect("snap checked")
        );
    }
    let mut s_cap_cached = t_cap.instantiate().expect("instantiate promoted capture");
    assert_eq!(s_cap_cached.start(&code), p_checked);
    assert_eq!(
        s_cap_cached.snapshot().expect("snap promoted cap"),
        s_checked.snapshot().expect("snap checked")
    );
    // Delete a setup function and trigger code reclamation on a forked copy;
    // the template's shared `Arc<CodeObj>` records must stay intact.
    assert!(run_to_end(
        &mut s_cap_cached,
        &e,
        "del inc\nfor _ in range(30):\n    def tmp(x): return x + 1\n    del tmp\n",
        "reclaim.py",
    ));
    let mut s_after = t_cap.instantiate().expect("instantiate after reclaim");
    assert_eq!(s_after.start(&code), p_checked);
    assert_eq!(
        s_after.snapshot().expect("snap after reclaim"),
        s_checked.snapshot().expect("snap checked")
    );
    assert!(run_to_end(&mut s_cap, &e, "DATA.append(99)", "mut2.py"));
    s_cap.reset_to(&t_img).expect("reset_to from_image");
    assert_eq!(s_cap.start(&code), p_checked);
}

#[test]
fn reset_to_cached_template_keeps_image_memory_limit_clamp() {
    use micro_monty::Limits;

    let saved_engine =
        Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(8 << 20)));
    let mut saved_session = Session::new(&saved_engine).expect("8 MiB session");
    assert!(run_to_end(
        &mut saved_session,
        &saved_engine,
        "x = 42",
        "init.py"
    ));
    let img = saved_session.snapshot().expect("snapshot");

    // Load the 8 MiB image as a template under a 64 MiB engine and `reset_to` a
    // 64 MiB session: the native cached fork path must keep the 8 MiB clamp
    // (matching `image::read`), never escalating to 64 MiB.
    let big_engine =
        Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(64 << 20)));
    let template = SessionTemplate::from_image(&big_engine, img.clone()).expect("from_image");
    let restored = big_engine.restore(&img).expect("checked restore");
    assert_eq!(restored.limits().memory, 8 << 20);

    let mut big_session = Session::new(&big_engine).expect("64 MiB session");
    big_session.reset_to(&template).expect("reset_to");
    assert_eq!(big_session.limits().memory, 8 << 20);

    let alloc_12m = big_engine
        .compile("big = 'a' * (12 << 20)\nlen(big)", "big.py")
        .expect("compile");
    assert!(
        matches!(big_session.start(&alloc_12m), Progress::Error(ref err) if err.type_name == "MemoryError"),
        "12 MiB allocation must hit the clamped 8 MiB limit"
    );

    // Tightening further via a 4 MiB session must clamp down to 4 MiB.
    let tight_engine =
        Engine::new(EngineConfig::new().with_limits(Limits::new().with_memory(4 << 20)));
    let mut tight_session = Session::new(&tight_engine).expect("4 MiB session");
    tight_session.reset_to(&template).expect("reset_to 4 MiB");
    assert_eq!(tight_session.limits().memory, 4 << 20);
}
