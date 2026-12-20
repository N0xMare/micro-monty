//! The host surface: [`HostModule`]s of host functions, host classes and
//! constants ([`Session::define`]), and their `.pyi` stubs ([Host functions
//! and host modules](crate#host-functions-and-host-modules)).
//!
//! Typed functions and methods are host functions with binding tables
//! ([`mm_engine::HostBinding`]): calls bind arguments in the engine as a
//! Python function would (CPython's rules and messages), check annotations
//! visible at the boundary, and report every parameter in order, without
//! running Python. Host classes and exception classes are constructed
//! directly as engine `ty::CLASS` objects in [`mm_engine::Vm::define_host_module`],
//! kept across `reset` and saved in snapshots with zero generated Python.
//! `.pyi` stubs are rendered lazily on demand by [`Session::stubs`] and
//! `help()`.

use crate::{PyException, Session, Since};
use mm_engine::text::debug_quoted;
use mm_engine::{HostBindParam, HostBinding, HostCheck, HostValue};

pub use mm_engine::{HostClass, HostException, HostModule, HostParam, HostSignature, ParamKind};

/// Why [`Session::define`] refused a module. Nothing changes then: the
/// module's previous definition, if any, stays.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DefineError {
    /// The definition is invalid, the host's mistake: a bad, repeated or
    /// reserved name (a module named like one of micro-monty's own), a bad
    /// parameter list, a value nested too deep. The text says which.
    Invalid(String),
    /// A cell is stopped: finish or cancel it first.
    Busy,
    /// Python raised while defining it: `MemoryError` when the definition
    /// does not fit the memory limit.
    Raised(PyException),
    /// An engine panic poisoned the session (see the crate docs); the text
    /// is the panic's report.
    Poisoned(String),
}

impl std::fmt::Display for DefineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DefineError::Invalid(message) | DefineError::Poisoned(message) => f.write_str(message),
            DefineError::Busy => f.write_str(
                "cannot define a host module while a cell is stopped; finish or cancel it first",
            ),
            DefineError::Raised(e) => write!(f, "{}: {}", e.type_name, e.message),
        }
    }
}

impl std::error::Error for DefineError {}

/// Deepest nesting of a constant or default value (the engine's ceiling on
/// host values).
const MAX_VALUE_DEPTH: usize = 1000;

/// Whether `v` nests containers deeper than [`MAX_VALUE_DEPTH`], checked
/// on an explicit stack before anything clones or converts it.
fn too_deep(v: &HostValue) -> bool {
    let mut stack = vec![(v, 0usize)];
    while let Some((v, depth)) = stack.pop() {
        let items: Vec<&HostValue> = match v {
            HostValue::List(items) | HostValue::Tuple(items) => items.iter().collect(),
            HostValue::Dict(fields)
            | HostValue::Record { fields, .. }
            | HostValue::Object { fields, .. } => fields.iter().map(|(_, v)| v).collect(),
            _ => continue,
        };
        if depth >= MAX_VALUE_DEPTH {
            return true;
        }
        stack.extend(items.into_iter().map(|v| (v, depth + 1)));
    }
    false
}

/// Rejects invalid identifier names, `_host`-prefixed names, and Python's
/// keywords, which no attribute or parameter can be named.
fn check_ident(what: &str, name: &str) -> Result<(), DefineError> {
    // Bytes, not chars: a byte of a non-ASCII char fails as the char would.
    let ok = name
        .bytes()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && !name.starts_with("_host");
    if !ok {
        return Err(value_error(&format!(
            "invalid {what} name {}",
            debug_quoted(name)
        )));
    }
    if is_keyword(name) {
        return Err(value_error(&format!(
            "invalid {what} name {}: a Python keyword",
            debug_quoted(name)
        )));
    }
    Ok(())
}

/// The first of `names` that an earlier one equals, through an index of
/// those seen (no quadratic scan for a large module).
fn first_repeat<'a>(names: &[&'a str]) -> Option<&'a str> {
    let mut seen = mm_core::name_index(names.len());
    for (i, n) in names.iter().enumerate() {
        let slot = mm_core::name_slot(&seen, n, &|j| names.get(j as usize).copied());
        if seen[slot] != u32::MAX {
            return Some(n);
        }
        seen[slot] = u32::try_from(i).unwrap_or(u32::MAX);
    }
    None
}

/// The error for `name`, defined twice.
fn twice(name: &str) -> DefineError {
    value_error(&format!("{} is defined twice", debug_quoted(name)))
}

fn value_error(message: &str) -> DefineError {
    DefineError::Invalid(message.to_owned())
}

/// Splits `a | b[c | d]` at top-level `|`.
fn union_parts(annotation: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, c) in annotation.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            '|' if depth == 0 => {
                parts.push(annotation[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(annotation[start..].trim());
    parts
}

/// What a parameter annotated `annotation` accepts at the call, or
/// nothing (no check) when some `|` part is not checkable. `class` gives
/// the `_host_defs` keys a host class name may have, none for a name that
/// cannot name one.
fn checks(annotation: &str, class: &mut dyn FnMut(&str) -> Vec<String>) -> Vec<HostCheck> {
    if annotation.trim().is_empty() {
        return Vec::new();
    }
    let mut alternatives = Vec::new();
    for part in union_parts(annotation) {
        let base = part.split('[').next().unwrap_or(part).trim();
        alternatives.push(match base {
            "None" => HostCheck::None,
            "str" => HostCheck::Str,
            "bytes" => HostCheck::Bytes,
            "bool" => HostCheck::Bool,
            "int" => HostCheck::Int,
            "dict" => HostCheck::Dict,
            "float" => HostCheck::Float,
            "list" | "tuple" => HostCheck::Sequence,
            other => match class(other) {
                keys if keys.is_empty() => return Vec::new(),
                keys => HostCheck::Class(keys),
            },
        });
    }
    alternatives
}

/// Whether `name` (a checked identifier) is one of Python's keywords (not
/// the soft ones, which are names). A define checks every name it is
/// given: a scan of the keywords as strings cost a recorded session's
/// defines about 13k Ir [M], so a name of up to 8 bytes, as each keyword
/// is, is looked up as one word among theirs, by halves.
fn is_keyword(name: &str) -> bool {
    name.len() <= 8 && KEYWORDS.binary_search(&word(name)).is_ok()
}

/// The bytes of `s`, of at most 8, as a word (zero past them; an
/// identifier holds no zero byte).
const fn word(s: &str) -> u64 {
    let b = s.as_bytes();
    let (mut w, mut i) = (0, 0);
    while i < b.len() {
        w |= (b[i] as u64) << (8 * i);
        i += 1;
    }
    w
}

/// Python's keywords, as [`word`]s, sorted.
const KEYWORDS: [u64; 35] = {
    let names = [
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
        "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
        "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
        "try", "while", "with", "yield",
    ];
    let mut words = [0; 35];
    let mut i = 0;
    while i < 35 {
        // An insertion sort, at compile time.
        let (w, mut j) = (word(names[i]), i);
        while j > 0 && words[j - 1] > w {
            words[j] = words[j - 1];
            j -= 1;
        }
        words[j] = w;
        i += 1;
    }
    words
};

/// One typed callable: its checks and binding table.
struct Callable<'a> {
    sig: &'a HostSignature,
    /// What error messages call it (`read`, `Entry.read`).
    shown: String,
    /// The receiver parameter of a method.
    receiver: Option<&'a str>,
}

impl Callable<'_> {
    fn check(&self) -> Result<(), DefineError> {
        let mut seen_default = false;
        let mut seen_kwonly = false;
        for p in &self.sig.params {
            check_ident("parameter", &p.name)?;
            if self.receiver == Some(p.name.as_str()) {
                return Err(value_error(&format!(
                    "parameter {} is the receiver",
                    debug_quoted(&p.name)
                )));
            }
            match p.kind {
                ParamKind::VarPositional | ParamKind::VarKeyword => {
                    return Err(value_error(&format!(
                        "{}: *args and **kwargs are only supported as the untyped form \
                         (*args, **kwargs)",
                        self.shown
                    )));
                }
                ParamKind::KeywordOnly => seen_kwonly = true,
                ParamKind::PositionalOrKeyword if seen_kwonly => {
                    return Err(value_error("keyword-only parameters must come last"));
                }
                ParamKind::PositionalOrKeyword => {
                    if p.default.is_some() {
                        seen_default = true;
                    } else if seen_default {
                        return Err(value_error(
                            "a parameter without a default follows one with a default",
                        ));
                    }
                }
                _ => return Err(value_error("unsupported parameter kind")),
            }
        }
        // CPython's `SyntaxError` for `def f(a, a)`.
        let names: Vec<&str> = self.sig.params.iter().map(|p| p.name.as_str()).collect();
        if let Some(n) = first_repeat(&names) {
            return Err(value_error(&format!(
                "{}: duplicate argument {} in function definition",
                self.shown,
                debug_quoted(n)
            )));
        }
        Ok(())
    }

    /// The engine's binding table, called `call`; `method_of` is the
    /// class key of a method.
    fn binding(
        &self,
        call: String,
        method_of: Option<String>,
        class: &mut dyn FnMut(&str) -> Vec<String>,
    ) -> HostBinding {
        // A method's receiver is an instance of its class, also when the
        // method is called on the class (`Point.norm(p)`).
        let receiver = self.receiver.map(|r| HostBindParam {
            name: r.to_owned(),
            keyword_only: false,
            default: None,
            // `shown` is `Class.method`.
            annotation: self
                .shown
                .get(..self.shown.len() - self.sig.name.len() - 1)
                .unwrap_or_default()
                .to_owned(),
            checks: method_of
                .iter()
                .map(|c| HostCheck::Class(vec![c.clone()]))
                .collect(),
        });
        let params = receiver
            .into_iter()
            .chain(self.sig.params.iter().map(|p| HostBindParam {
                name: p.name.clone(),
                keyword_only: p.kind == ParamKind::KeywordOnly,
                default: p.default.clone(),
                annotation: p.annotation.clone(),
                checks: checks(&p.annotation, class),
            }))
            .collect();
        HostBinding {
            call,
            name: self.sig.name.clone(),
            qualname: self.shown.clone(),
            method_of,
            params,
            dict_as_kwargs: self.sig.dict_as_kwargs,
        }
    }
}

/// A host function [`Session::define`] defined: its call name (what
/// [`crate::Progress::HostCall`] reports as `name`) and its id (`function`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct HostFunctionRef {
    /// `function`, `module.function` or `module.Class.method`.
    pub name: String,
    /// Stable per name for the session's lifetime, snapshots and templates
    /// included.
    pub id: u32,
}

impl HostFunctionRef {
    /// A reference, for hosts that build [`HostCallRecord`](crate::HostCallRecord)s themselves
    /// (tests, replay).
    pub fn new(name: impl Into<String>, id: u32) -> Self {
        HostFunctionRef {
            name: name.into(),
            id,
        }
    }
}

/// The host call names of `module`'s functions and methods, in the order
/// [`Session::define`] gives them ids.
pub(crate) fn call_names(module: &HostModule) -> Vec<String> {
    let name = module.name.as_str();
    module
        .functions
        .iter()
        .map(|f| key(name, &f.name))
        .chain(module.classes.iter().flat_map(|c| {
            c.methods
                .iter()
                .map(|m| key(name, &format!("{}.{}", c.name, m.name)))
        }))
        .collect()
}

/// Appends the host call names of `module`'s functions and methods in
/// the order [`Session::define`] gives new ones ids: the methods, then the
/// typed functions, then the untyped ones. Plain loops, out of line: as an
/// iterator chain, or inlined into `Session::reset`, the guests grew about
/// 2 KB [M].
#[inline(never)]
pub(crate) fn id_order(module: &HostModule, out: &mut Vec<String>) {
    let name = module.name.as_str();
    for c in &module.classes {
        for m in &c.methods {
            out.push(key(name, &format!("{}.{}", c.name, m.name)));
        }
    }
    for untyped in [false, true] {
        for f in &module.functions {
            if f.is_untyped() == untyped {
                out.push(key(name, &f.name));
            }
        }
    }
}

/// `module.attr`, or `attr` for the builtins module.
fn key(module: &str, attr: &str) -> String {
    if module.is_empty() {
        attr.to_owned()
    } else {
        format!("{module}.{attr}")
    }
}

impl Session {
    /// Defines host module `module` ([Host functions and host
    /// modules](crate#host-functions-and-host-modules)), replacing whatever was defined under its name before,
    /// whole: functions, classes and constants not in `module` are gone.
    /// `name == ""` defines builtins, visible in every cell; other names
    /// are modules for `import` (calls report `module.function`).
    /// Definitions survive [`Session::reset`], snapshots and templates.
    /// Call it between cells.
    ///
    /// An untyped function ([`HostSignature::any`]) reports its arguments
    /// as given. A typed one binds them as a Python function would (CPython's
    /// `TypeError`s for missing, extra or unknown arguments), then raises
    /// `TypeError` in place for a parameter whose checkable annotation (see
    /// [`HostParam::annotation`]) does not match; otherwise its
    /// [`crate::Progress::HostCall`] carries every parameter positionally,
    /// in order, defaults filled, and no `kwargs`. A host class is an
    /// immutable value with named fields (a `tuple` subclass, like a named
    /// tuple) whose methods are typed host functions; an instance crosses
    /// the boundary as [`HostValue::Object`].
    ///
    /// The engine has no ambient I/O: the stdlib's OS operations call
    /// untyped builtins (functions of module `""`) under these names, and
    /// raise a `PermissionError` (filesystem) or `RuntimeError` (anything
    /// else) naming the function when none is defined, except
    /// `os.getcwd()`, which then returns `'/'`. Arguments are path strings
    /// unless noted: `open(path, mode, ...)`; `Path.exists`,
    /// `Path.is_file`, `Path.is_dir`, `Path.is_symlink`, `Path.read_text`,
    /// `Path.read_bytes`, `Path.stat` (a 10-item `os.stat_result`
    /// sequence), `Path.iterdir` (paths), `Path.resolve`, `Path.unlink`,
    /// `Path.rmdir`, `Path.write_text(path, str)`, `Path.write_bytes(path,
    /// bytes)`, `Path.mkdir(path, parents, exist_ok)`, `Path.rename(src,
    /// dst)`, `Path.scan(path, kind, pattern)` (`kind` `glob`/`rglob`:
    /// matching paths; `walk`: `(dirpath, dirnames, filenames)` triples;
    /// `scandir`: entries), `os.path.ismount`; `os.getenv(key, default)`,
    /// `os.environ()` (a dict), `os.putenv`, `os.unsetenv`, `os.getcwd()`,
    /// `os.chdir`, `os.system`. Defining `os.getcwd()`, `os.urandom(n)`,
    /// `time.sleep(secs)` or `asyncio.sleep(delay[, result])` replaces the
    /// built-in default: the root `'/'`, entropy, virtual sleep and virtual
    /// async sleep.
    ///
    /// Returns a [`HostFunctionRef`] per host function: its call name (what
    /// [`crate::Progress::HostCall`] reports) and id, functions first, then
    /// each class's methods. An id is stable per call name for the
    /// session's lifetime: redefining keeps it, and snapshots and
    /// templates carry it.
    ///
    /// # Errors
    ///
    /// [`DefineError::Invalid`] for an invalid, repeated or reserved name
    /// (a Python keyword, a parameter, method or field named twice, or a
    /// name another host module also names: a submodule beside a parent's
    /// attribute of its name, a module beside a dotted builtin under it),
    /// an invalid parameter list or a value nested more than 1000
    /// containers deep; [`DefineError::Busy`] while a cell is stopped;
    /// [`DefineError::Raised`] with a `MemoryError` if the definition does
    /// not fit. The previous definition then stays.
    pub fn define(&mut self, module: &HostModule) -> Result<Vec<HostFunctionRef>, DefineError> {
        let name = module.name.as_str();
        if self.phase() != crate::Phase::Idle {
            return Err(DefineError::Busy);
        }
        self.clear_reserved();
        let names = check_names(module)?;
        self.check_owner(module, &names)?;
        let typed = build_bindings(module, &mut |c| self.vm.host_class_defined(c))?;
        let calls = call_names(module);
        // A first definition is what a reset gives again; a redefinition or
        // a failed one is not ([`Session::reset`]).
        let first = self.since != Since::More && !self.vm.host_module_defined(name);
        self.since = Since::More;
        self.guarded(|s| {
            crate::test_hooks::point("define");
            let vm = &mut s.vm;
            let defined = vm
                .define_host_module(mm_engine::HostDefinition {
                    module,
                    typed: &typed,
                    calls: &calls,
                })
                .map(|ids| {
                    calls
                        .into_iter()
                        .zip(ids)
                        .map(|(c, id)| HostFunctionRef::new(c, id))
                        .collect()
                });
            if first && defined.is_ok() {
                s.since = Since::Defines;
            }
            defined.map_err(|_: mm_engine::Raised| DefineError::Raised(s.exception()))
        })
        .unwrap_or_else(|e| Err(DefineError::Poisoned(e.message)))
    }

    /// Refuses `module` when it and another host module would name the
    /// same thing: an attribute and a submodule of that name (the
    /// submodule hides it, and a method `m.C.f` has the call name of
    /// submodule `m.C`'s `f`), or a dotted builtin `m.f` and a function
    /// of module `m` (one call name). Each host call name then has one
    /// owner.
    fn check_owner(&self, module: &HostModule, own: &[&str]) -> Result<(), DefineError> {
        // The attribute of `parent` that submodule `child` is, if it is one.
        fn attr_of<'a>(child: &'a str, parent: &str) -> Option<&'a str> {
            let rest = child.strip_prefix(parent)?.strip_prefix('.')?;
            (!parent.is_empty() && !rest.contains('.')).then_some(rest)
        }
        let name = module.name.as_str();
        // A dotted builtin under module `m`.
        let under = |f: &str, m: &str| {
            !m.is_empty() && f.strip_prefix(m).is_some_and(|r| r.starts_with('.'))
        };
        for (other, mut attrs) in self.vm.host_module_attrs() {
            let clash = if other == name {
                false
            } else if let Some(a) = attr_of(other, name) {
                own.contains(&a)
            } else if let Some(a) = attr_of(name, other) {
                attrs.any(|o| o == a)
            } else if other.is_empty() {
                attrs.any(|f| under(f, name))
            } else {
                name.is_empty() && own.iter().any(|f| under(f, other))
            };
            if clash {
                return Err(value_error(&format!(
                    "host module {} and host module {} name the same attribute or call",
                    debug_quoted(name),
                    debug_quoted(other)
                )));
            }
        }
        Ok(())
    }

    /// Every host module defined, as given to [`Session::define`] (the
    /// builtins module `""` first, then by name). Restored sessions and
    /// sessions from a template have their definitions too.
    #[must_use]
    pub fn host_modules(&self) -> Vec<HostModule> {
        // Sorted by name as they are collected, stably: a slice sort of
        // `HostModule`s costs about 8 KB in the guest [M].
        let mut out: Vec<HostModule> = Vec::new();
        for m in self.vm.host_modules() {
            let at = out.partition_point(|o| o.name <= m.name);
            out.insert(at, m);
        }
        out
    }

    /// Every host module defined, as given to [`Session::define`], in the
    /// order they were last defined: what [`Session::reset`] defines again.
    pub(crate) fn host_modules_defined(&self) -> Vec<HostModule> {
        self.vm.host_modules()
    }

    /// The id of host function `call_name` (as
    /// [`crate::Progress::HostCall`] reports it), if it was ever defined in
    /// this session.
    #[must_use]
    pub fn host_function_id(&self, call_name: &str) -> Option<u32> {
        self.vm.find_host_id(call_name)
    }

    /// The call name of host function id `id`.
    #[must_use]
    pub fn host_function_name(&self, id: u32) -> Option<&str> {
        self.vm.host_id_name(id)
    }

    /// `.pyi` stubs for everything the host defined, as `(module, text)`
    /// pairs: first `""` for the builtins, then one per host module, by
    /// name. Each lists the constants, classes and functions in definition
    /// order; untyped functions take `*args: Any, **kwargs: Any`. The OS
    /// hooks (dotted builtins) are not guest-visible names and are left
    /// out. For the model's prompt or an external type checker; the engine
    /// itself checks only at the call.
    #[must_use]
    pub fn stubs(&self) -> Vec<(String, String)> {
        let mut modules = self.host_modules();
        if modules.first().is_none_or(|m| !m.name.is_empty()) {
            modules.insert(0, HostModule::default());
        }
        modules
            .into_iter()
            .map(|m| {
                let text = mm_natives::hostmod::render_module_stub(&m);
                (m.name, text)
            })
            .collect()
    }
}

/// Rejects invalid or repeated names in `module` before anything runs;
/// else returns its attribute names: functions, classes, exceptions, then
/// constants.
fn check_names(module: &HostModule) -> Result<Vec<&str>, DefineError> {
    let name = module.name.as_str();
    if !name.is_empty() {
        for part in name.split('.') {
            check_ident("module", part)?;
        }
        // `import` finds micro-monty's own modules first, so a host module
        // of such a name could never be reached.
        if matches!(name, "builtins" | "_mm")
            || mm_engine::is_bundled(name)
            || mm_stdlib::MODULES.iter().any(|m| m.name == name)
        {
            return Err(value_error(&format!(
                "cannot define host module {}: micro-monty has a module of that name, \
                 which `import` finds first; choose another name",
                debug_quoted(name)
            )));
        }
    }
    for (k, v) in &module.constants {
        if too_deep(v) {
            return Err(value_error(&format!(
                "constant {} nests deeper than {MAX_VALUE_DEPTH} containers",
                debug_quoted(k)
            )));
        }
    }
    let defaults = module
        .functions
        .iter()
        .chain(module.classes.iter().flat_map(|c| c.methods.iter()))
        .flat_map(|f| f.params.iter().map(move |p| (f, p)));
    for (f, p) in defaults {
        if p.default.as_ref().is_some_and(too_deep) {
            return Err(value_error(&format!(
                "the default of {}'s parameter {} nests deeper than {MAX_VALUE_DEPTH} containers",
                f.name,
                debug_quoted(&p.name)
            )));
        }
    }
    for f in &module.functions {
        let hook = name.is_empty() && f.is_untyped();
        for part in f.name.split('.').take(if hook { usize::MAX } else { 1 }) {
            check_ident("function", part)?;
        }
        if !hook && f.name.contains('.') {
            return Err(value_error(&format!(
                "invalid function name {}",
                debug_quoted(&f.name)
            )));
        }
    }
    for (k, _) in &module.constants {
        check_ident("constant", k)?;
    }
    let attrs: Vec<&str> = module
        .functions
        .iter()
        .map(|f| f.name.as_str())
        .chain(module.classes.iter().map(|c| c.name.as_str()))
        .chain(module.exceptions.iter().map(|e| e.name.as_str()))
        .collect();
    let names: Vec<&str> = attrs
        .iter()
        .copied()
        .chain(module.constants.iter().map(|(k, _)| k.as_str()))
        .collect();
    if let Some(n) = first_repeat(&names) {
        return Err(twice(n));
    }
    for c in &module.classes {
        check_ident("class", &c.name)?;
        let fields: Vec<&str> = c.fields.iter().map(|(f, _)| f.as_str()).collect();
        let methods: Vec<&str> = c.methods.iter().map(|m| m.name.as_str()).collect();
        if let Some(n) = first_repeat(&fields).or_else(|| first_repeat(&methods)) {
            return Err(twice(&format!("{}.{n}", c.name)));
        }
    }
    for e in &module.exceptions {
        check_ident("exception", &e.name)?;
    }
    Ok(names)
}

/// Validates class fields, methods and typed function signatures and builds
/// their engine binding tables (methods first, then typed functions).
fn build_bindings(
    module: &HostModule,
    builtin: &mut dyn FnMut(&str) -> bool,
) -> Result<Vec<HostBinding>, DefineError> {
    let name = module.name.as_str();
    let classes: Vec<String> = module.classes.iter().map(|c| key(name, &c.name)).collect();
    let mut class_key = |annotation: &str| class_keys(annotation, name, &classes, builtin);
    let mut typed = Vec::new();
    for (j, class) in module.classes.iter().enumerate() {
        let base = class.name.as_str();
        for (f, _) in &class.fields {
            check_ident("field", f)?;
        }
        for m in &class.methods {
            check_ident("method", &m.name)?;
            if class.fields.iter().any(|(f, _)| *f == m.name) {
                return Err(value_error(&format!(
                    "method {} has a field's name",
                    debug_quoted(&m.name)
                )));
            }
            let callable = Callable {
                sig: m,
                shown: format!("{base}.{}", m.name),
                receiver: Some("self"),
            };
            callable.check()?;
            typed.push(callable.binding(
                key(name, &callable.shown),
                Some(classes[j].clone()),
                &mut class_key,
            ));
        }
    }
    for f in &module.functions {
        if f.is_untyped() {
            continue;
        }
        let callable = Callable {
            sig: f,
            shown: f.name.clone(),
            receiver: None,
        };
        callable.check()?;
        typed.push(callable.binding(key(name, &f.name), None, &mut class_key));
    }
    Ok(typed)
}

/// The `_host_defs` keys host class `annotation` may have as module
/// `module` names it, looked up at each call: one of `own` (the module's
/// classes); for a dotted name another module's (a submodule's by its
/// relative name first), so its check does not depend on the order modules
/// were defined; for a bare name a class the builtins module defines now
/// (`builtin`), else none: a bare name is resolved at the define, so one
/// naming no class (`Any`) costs a call nothing.
fn class_keys(
    annotation: &str,
    module: &str,
    own: &[String],
    builtin: &mut dyn FnMut(&str) -> bool,
) -> Vec<String> {
    let full = key(module, annotation);
    if own.contains(&full) {
        vec![full]
    } else if !annotation.contains('.') {
        // The builtins module's own classes are in `own`.
        if !module.is_empty() && builtin(annotation) {
            vec![annotation.to_owned()]
        } else {
            Vec::new()
        }
    } else if own.iter().any(|o| o == annotation) || full == annotation {
        vec![annotation.to_owned()]
    } else {
        vec![full, annotation.to_owned()]
    }
}
