//! The host surface: [`HostModule`]s of host functions, host classes and
//! constants ([`Session::define`]), and their `.pyi` stubs ([Host functions
//! and host modules](crate#host-functions-and-host-modules)).
//!
//! A typed function or method is a host function with a binding table
//! ([`mm_engine::HostBinding`]): its call binds the arguments in the engine
//! as a Python function of its parameters would (CPython's rules and
//! messages), checks them against the annotations the boundary can see, and
//! reports every parameter in order, all without running Python. Host
//! classes and exception classes are Python the facade generates, one
//! program per module, and the engine runs once, between cells, in the
//! prelude's globals ([`mm_engine::Vm::define_host_module`]): hidden from
//! tracebacks, kept across `reset`, saved in snapshots. A host class is a
//! tuple subclass with named fields, which crosses the boundary as
//! [`HostValue::Object`]. The engine keeps
//! each module's definition as a plain value, for [`Session::stubs`] and
//! [`Session::host_modules`].

use crate::{PyException, Session, Since};
use mm_engine::text::debug_quoted;
use mm_engine::{HostBindParam, HostBinding, HostCheck, HostErrorKind, HostProgram, HostValue};
use std::fmt::Write as _;
use std::sync::Arc;

/// How a parameter of a host function is passed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParamKind {
    /// By position or by keyword (the default).
    #[default]
    PositionalOrKeyword,
    /// By keyword only (after `*`).
    KeywordOnly,
    /// `*args`: only in the untyped form `(*args, **kwargs)`
    /// ([`HostSignature::any`]).
    VarPositional,
    /// `**kwargs`: only in the untyped form `(*args, **kwargs)`.
    VarKeyword,
}

/// A parameter of a [`HostSignature`]. Build it with
/// `..HostParam::default()` for the fields you leave out, so later fields
/// do not break your code.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostParam {
    /// The name: an ASCII identifier, not a Python keyword, not starting
    /// with `_host`.
    pub name: String,
    /// A type annotation as Python text (`str`, `int | None`,
    /// `list[str]`, a host class name), or empty for `Any`. It is checked
    /// at the call when every `|` part is one of `None`, `str`, `bytes`,
    /// `bool`, `int`, `float` (also accepts `int`), `list`/`tuple`
    /// (either), `dict` or a defined host class; otherwise it only appears
    /// in the stubs.
    pub annotation: String,
    /// The default value; positional parameters with defaults come last.
    pub default: Option<HostValue>,
    /// How it is passed.
    pub kind: ParamKind,
}

/// A host function or host class method.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostSignature {
    /// The bare name (the module comes from [`HostModule::name`]). Untyped
    /// functions of the builtins module may also use the dotted names of
    /// the OS hooks (`os.getenv`, `Path.read_text`; see
    /// [`Session::define`]).
    pub name: String,
    /// The parameters, keyword-only ones last (a method's `self` is
    /// implicit). Exactly `*args, **kwargs` makes the function untyped
    /// ([`HostSignature::any`]).
    pub params: Vec<HostParam>,
    /// The return annotation for the stubs (not checked); empty for `Any`.
    pub returns: String,
    /// The docstring: `__doc__`, `help()` and the stubs.
    pub doc: String,
    /// Whether a typed function also accepts one positional `dict` as its
    /// keyword arguments: `f({'path': 'a', 'limit': 3})` binds as
    /// `f(path='a', limit=3)`, then checks the annotations as usual.
    /// Off by default: it is ambiguous for a function whose only
    /// parameter is itself a dict. Untyped functions ignore it (they
    /// report a dict as given).
    pub dict_as_kwargs: bool,
}

impl HostSignature {
    /// An untyped host function, `name(*args: Any, **kwargs: Any) -> Any`:
    /// its call reports the arguments as given, keyword arguments in
    /// `kwargs`.
    #[must_use]
    pub fn any(name: &str) -> Self {
        let param = |name: &str, kind| HostParam {
            name: name.to_owned(),
            annotation: String::new(),
            default: None,
            kind,
        };
        HostSignature {
            name: name.to_owned(),
            params: vec![
                param("args", ParamKind::VarPositional),
                param("kwargs", ParamKind::VarKeyword),
            ],
            returns: String::new(),
            doc: String::new(),
            dict_as_kwargs: false,
        }
    }

    /// Whether this is the untyped form `(*args, **kwargs)`.
    #[must_use]
    pub fn is_untyped(&self) -> bool {
        matches!(
            self.params.as_slice(),
            [a, k] if a.kind == ParamKind::VarPositional && k.kind == ParamKind::VarKeyword
        )
    }
}

/// A host class: plain data with named fields whose methods are host
/// functions ([Host classes](crate#host-classes)).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostClass {
    /// The bare class name.
    pub name: String,
    /// Field names and annotations (for the stubs), in order.
    pub fields: Vec<(String, String)>,
    /// Methods, all typed: a call reports `<class>.<method>` (with the
    /// module prefix) with the instance (as [`HostValue::Object`]) as the
    /// first argument, then the parameters.
    pub methods: Vec<HostSignature>,
    /// The docstring.
    pub doc: String,
}

/// A host exception class ([Host errors](crate#host-errors)): a subclass of
/// `base` that cells can catch by name (`except ToolError as e:`). A
/// [`HostError`](crate::HostError) whose `class` names it raises an
/// instance whose `tool` attribute is the call name and `data` the
/// error's payload; both are `None` on instances built in Python.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostException {
    /// The bare class name.
    pub name: String,
    /// The built-in exception class it derives from (default
    /// `Exception`).
    pub base: HostErrorKind,
    /// The docstring.
    pub doc: String,
}

/// Everything the host defines in one module, given to [`Session::define`]
/// as a whole. Plain data: build it once and define it in every session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostModule {
    /// `""` for the builtins (visible in every cell, shadowable by
    /// globals), else the module name for `import`; a dotted name is a
    /// submodule, also an attribute of its parent.
    pub name: String,
    /// Host functions: typed, or untyped ([`HostSignature::any`]).
    pub functions: Vec<HostSignature>,
    /// Host classes.
    pub classes: Vec<HostClass>,
    /// Constant attributes.
    pub constants: Vec<(String, HostValue)>,
    /// Exception classes for [`HostError::class`](crate::HostError::class).
    pub exceptions: Vec<HostException>,
}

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

/// Rejects names that would not be safe to place in generated Python,
/// and Python's keywords, which no attribute or parameter can be named:
/// `m.for` and `def f(import)` do not compile.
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

/// One typed callable: its checks, binding table and stub.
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

    /// The `def` line of the stub, at `indent`.
    fn stub(&self, indent: &str) -> String {
        let mut params: Vec<String> = self.receiver.iter().map(|r| (*r).to_owned()).collect();
        let mut star = false;
        for p in &self.sig.params {
            if p.kind == ParamKind::KeywordOnly && !star {
                params.push("*".to_owned());
                star = true;
            }
            let mut text = match p.kind {
                ParamKind::VarPositional => format!("*{}", p.name),
                ParamKind::VarKeyword => format!("**{}", p.name),
                _ => p.name.clone(),
            };
            let annotation = if p.annotation.is_empty() && text.starts_with('*') {
                "Any"
            } else {
                &p.annotation
            };
            if !annotation.is_empty() {
                let _ = write!(text, ": {annotation}");
            }
            if p.default.is_some() {
                text.push_str(if annotation.is_empty() {
                    "=..."
                } else {
                    " = ..."
                });
            }
            params.push(text);
        }
        let returns = if self.sig.returns.is_empty() {
            "Any"
        } else {
            &self.sig.returns
        };
        let mut out = format!(
            "{indent}def {}({}) -> {returns}:",
            self.sig.name,
            params.join(", ")
        );
        if self.sig.doc.is_empty() {
            out.push_str(" ...\n");
        } else {
            let _ = write!(out, "\n{indent}    {}\n", docstring(&self.sig.doc));
        }
        out
    }
}

/// `doc` as a Python string literal for a stub.
fn docstring(doc: &str) -> String {
    let escaped = doc.replace('\\', "\\\\").replace("\"\"\"", "\\\"\\\"\\\"");
    format!("\"\"\"{escaped}\"\"\"")
}

/// A host function [`Session::define`] defined: its call name (what
/// [`crate::Progress::HostCall`] reports as `name`) and its id (`function`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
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

impl HostModule {
    /// Module `name` (`""` for the builtins) of untyped functions.
    #[must_use]
    pub fn untyped(name: &str, functions: &[&str]) -> Self {
        HostModule {
            name: name.to_owned(),
            functions: functions.iter().map(|f| HostSignature::any(f)).collect(),
            ..HostModule::default()
        }
    }
}

/// The shared code of module `name`'s generated `src`: the program the
/// Engine's cache holds under its key, else compiled now and offered to
/// the cache, with the hash `definition` gives of the definition and the
/// recipe ([`HostProgram::definition_hash`]).
fn host_program(
    cache: Option<&Arc<dyn mm_engine::ModuleCache>>,
    name: &str,
    src: &str,
    recipe: Vec<String>,
    definition: &dyn Fn(&[String]) -> u64,
) -> Result<Arc<HostProgram>, DefineError> {
    let key = crate::image::host_key(src);
    if let Some(p) = cache.and_then(|c| c.host_program(&key)) {
        return Ok(p);
    }
    // Host definitions are the host's own input: no source limit.
    let code = crate::Engine::compile_source(src, "<host>").map_err(|e| {
        DefineError::Invalid(format!(
            "module {} does not compile: {}: {}",
            debug_quoted(name),
            e.type_name,
            e.message
        ))
    })?;
    let mut program = code.program;
    for c in &mut program.codes {
        if let Some(c) = Arc::get_mut(c) {
            c.bytecode.shrink_to_fit();
            c.consts.shrink_to_fit();
            c.positions.shrink_to_fit();
            c.live.shrink_to_fit();
            c.unset.shrink_to_fit();
        }
    }
    let p = Arc::new(HostProgram {
        key,
        code: HostProgram::code_hash(&program),
        program,
        definition: definition(&recipe),
        recipe,
    });
    if let Some(c) = cache {
        c.offer_host_program(&p);
    }
    Ok(p)
}

/// The code a restored image's host module `name` (`spec`) ran,
/// for an Engine whose cache does not hold it for this definition:
/// generated again, then taken from the cache by key or compiled (and
/// cached). [`mm_engine::Vm::read_snapshot`] refuses it unless its key is
/// the image's.
pub(crate) fn rebuild_host_program(
    cache: Option<&Arc<dyn mm_engine::ModuleCache>>,
    name: &str,
    spec: &HostValue,
) -> Option<Arc<HostProgram>> {
    let module = decode_module(spec).filter(|m| m.name == name)?;
    let g = generate(&module, &mut |_| false).ok()?;
    host_program(cache, name, &g.src, g.recipe, &|recipe| {
        HostProgram::definition_hash(name, spec, recipe)
    })
    .ok()
}

/// A hash (xxh64) of [`probe_code`]: the spec an image stores for a
/// definition that uses every kind of parameter, defaults, annotations,
/// `dict_as_kwargs`, an untyped function, a class with a method and an
/// exception, the source [`Session::define`] generates from that spec, and
/// the encoded program it compiles to. Part of the snapshot build id
/// ([`crate::build_id`]): a restored image's host modules are generated and
/// compiled again from their specs unless it holds their code, and their
/// frames resume in that code, so a build whose spec codec, generator or
/// compiler gives other code must not restore the image. (A restore also
/// checks each rebuilt program's key and code hash, `HostProgram::code`.)
///
/// Recorded, so that `build_id()` compiles nothing at run time: when the
/// spec codec, the generator or the compiler change the probe's code, the
/// test `the_codegen_probe_matches_its_recorded_hash` fails and prints the
/// new value to set here, which changes the build id.
pub(crate) const CODEGEN_PROBE: u64 = 0x1ea5_08fe_5ed1_0932;

/// What [`CODEGEN_PROBE`] hashes, or why the probe definition does not
/// generate or compile (a bug).
#[cfg(test)]
fn probe_code() -> Result<Vec<u8>, String> {
    let p = |name: &str, annotation: &str, default: Option<HostValue>, kind| HostParam {
        name: name.to_owned(),
        annotation: annotation.to_owned(),
        default,
        kind,
    };
    let f = HostSignature {
        name: "fetch".to_owned(),
        params: vec![
            p("url", "str", None, ParamKind::PositionalOrKeyword),
            p(
                "limit",
                "int | None",
                Some(HostValue::None),
                ParamKind::PositionalOrKeyword,
            ),
            p("tags", "list[str]", None, ParamKind::KeywordOnly),
            p(
                "at",
                "Point | None",
                Some(HostValue::None),
                ParamKind::KeywordOnly,
            ),
        ],
        returns: "dict".to_owned(),
        doc: "Fetch.".to_owned(),
        dict_as_kwargs: true,
    };
    let method = HostSignature {
        name: "scaled".to_owned(),
        params: vec![p(
            "k",
            "float",
            Some(HostValue::Float(1.5)),
            ParamKind::PositionalOrKeyword,
        )],
        ..HostSignature::default()
    };
    let module = HostModule {
        name: "probe".to_owned(),
        functions: vec![f, HostSignature::any("log")],
        classes: vec![HostClass {
            name: "Point".to_owned(),
            fields: vec![
                ("x".to_owned(), "int".to_owned()),
                ("y".to_owned(), String::new()),
            ],
            methods: vec![method],
            doc: String::new(),
        }],
        constants: vec![("LIMIT".to_owned(), HostValue::Int(10))],
        exceptions: vec![HostException {
            name: "ToolError".to_owned(),
            base: HostErrorKind::ValueError,
            doc: String::new(),
        }],
    };
    // As a restore rebuilds it: from the spec an image stores.
    let spec = encode_module(&module);
    let module = decode_module(&spec).ok_or("the spec does not decode")?;
    let g = generate(&module, &mut |_| false).map_err(|e| format!("{e:?}"))?;
    let code = crate::Engine::compile_source(&g.src, "<host>").map_err(|e| e.message)?;
    let mut out = Vec::new();
    mm_engine::put_host_value(&mut out, &spec);
    out.extend_from_slice(g.src.as_bytes());
    out.extend_from_slice(&code.program.encode());
    Ok(out)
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
        if !self.stop.is_empty() {
            return Err(DefineError::Busy);
        }
        let names = check_names(module)?;
        self.check_owner(module, &names)?;
        let Generated {
            src,
            typed,
            data,
            recipe,
        } = generate(module, &mut |c| self.vm.host_class_defined(c))?;
        // The spec (what `help` and stubs read, kept with snapshots), made
        // before the code only if the code is compiled now.
        let spec = std::cell::OnceCell::new();
        let program = if module.classes.is_empty() && module.exceptions.is_empty() {
            None
        } else {
            Some(host_program(
                self.vm.module_cache(),
                name,
                &src,
                recipe,
                &|recipe| {
                    let spec = spec.get_or_init(|| encode_module(module));
                    HostProgram::definition_hash(name, spec, recipe)
                },
            )?)
        };
        let spec = spec.into_inner().unwrap_or_else(|| encode_module(module));
        let attrs = &names[..names.len() - module.constants.len()];
        let constants: Vec<(&str, HostValue)> = module
            .constants
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect();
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
                    name,
                    attrs,
                    constants: &constants,
                    spec,
                    program: program.as_ref(),
                    data: &HostValue::List(data),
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
        // Sorted by name as they are decoded, stably: a slice sort of
        // `HostModule`s costs about 8 KB in the guest [M].
        let mut out: Vec<HostModule> = Vec::new();
        for (_, constants, spec) in self.vm.host_module_specs() {
            if let Some(mut m) = decode_module(&spec) {
                m.constants = constants;
                let at = out.partition_point(|o| o.name <= m.name);
                out.insert(at, m);
            }
        }
        out
    }

    /// Every host module defined, as given to [`Session::define`], in the
    /// order they were last defined: what [`Session::reset`] defines again.
    pub(crate) fn host_modules_defined(&self) -> Vec<HostModule> {
        self.vm
            .host_module_specs()
            .into_iter()
            .filter_map(|(_, constants, spec)| {
                let mut m = decode_module(&spec)?;
                m.constants = constants;
                Some(m)
            })
            .collect()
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
                let text = module_stub(&m);
                (m.name, text)
            })
            .collect()
    }
}

/// Appends `module`'s exception classes to the program inside
/// `_host_make`, with their docstrings after the classes' in `docs`.
fn write_exceptions(
    src: &mut String,
    make: &mut String,
    module: &HostModule,
    docs: &mut Vec<HostValue>,
) {
    let name = module.name.as_str();
    for (k, e) in module.exceptions.iter().enumerate() {
        let j = module.classes.len() + k;
        let _ = writeln!(src, "def _host_exc{k}(_host_data):");
        let _ = writeln!(src, "    class {}({}):", e.name, e.base.name());
        let _ = writeln!(src, "        __module__ = _host_module");
        let _ = writeln!(src, "        __qualname__ = '{}'", e.name);
        src.push_str("        tool = None\n        data = None\n");
        let _ = writeln!(src, "    {}.__doc__ = _host_data[{j}] or None", e.name);
        let _ = writeln!(src, "    return {}", e.name);
        let _ = writeln!(
            make,
            "    _host_new['{}'] = _host_exc{k}(_host_data)",
            key(name, &e.name)
        );
        docs.push(HostValue::Str(e.doc.clone()));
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

/// The program [`Session::define`] runs and what it binds.
struct Generated {
    src: String,
    /// The typed functions and methods, methods first.
    typed: Vec<HostBinding>,
    /// The docstrings of the classes, then of the exceptions.
    data: Vec<HostValue>,
    /// The other modules' classes `src` refers to, in order of first use:
    /// with the module, all [`generate`] needs to write `src` again.
    recipe: Vec<String>,
}

/// `module` (without its constants, which the engine keeps itself) as
/// the plain value the engine stores for [`decode_module`].
fn encode_module(module: &HostModule) -> HostValue {
    let s = |t: &str| HostValue::Str(t.to_owned());
    let sig = |f: &HostSignature| {
        let params = f
            .params
            .iter()
            .map(|p| {
                let kind = match p.kind {
                    ParamKind::PositionalOrKeyword => 0,
                    ParamKind::KeywordOnly => 1,
                    ParamKind::VarPositional => 2,
                    ParamKind::VarKeyword => 3,
                };
                HostValue::List(vec![
                    s(&p.name),
                    s(&p.annotation),
                    HostValue::Int(kind),
                    HostValue::List(p.default.iter().cloned().collect()),
                ])
            })
            .collect();
        HostValue::List(vec![
            s(&f.name),
            HostValue::List(params),
            s(&f.returns),
            s(&f.doc),
            HostValue::Bool(f.dict_as_kwargs),
        ])
    };
    let classes = module
        .classes
        .iter()
        .map(|c| {
            let fields = c
                .fields
                .iter()
                .map(|(f, a)| HostValue::List(vec![s(f), s(a)]))
                .collect();
            HostValue::List(vec![
                s(&c.name),
                HostValue::List(fields),
                HostValue::List(c.methods.iter().map(sig).collect()),
                s(&c.doc),
            ])
        })
        .collect();
    let exceptions = module
        .exceptions
        .iter()
        .map(|e| HostValue::List(vec![s(&e.name), s(e.base.name()), s(&e.doc)]))
        .collect();
    // `help()` and `__doc__` read `[stub, doc]` per attribute ("" is the
    // module), the last item, in the engine.
    let entry = |stub: String, doc: &str| HostValue::List(vec![HostValue::Str(stub), s(doc)]);
    let mut help = vec![(String::new(), entry(module_stub(module), ""))];
    for f in module.functions.iter().filter(|f| !f.name.contains('.')) {
        let callable = Callable {
            sig: f,
            shown: f.name.clone(),
            receiver: None,
        };
        help.push((f.name.clone(), entry(callable.stub(""), &f.doc)));
    }
    for c in &module.classes {
        help.push((c.name.clone(), entry(class_stub(c), &c.doc)));
        for m in &c.methods {
            let callable = Callable {
                sig: m,
                shown: String::new(),
                receiver: Some("self"),
            };
            help.push((
                format!("{}.{}", c.name, m.name),
                entry(callable.stub(""), &m.doc),
            ));
        }
    }
    for e in &module.exceptions {
        help.push((e.name.clone(), entry(exception_stub(e), &e.doc)));
    }
    HostValue::List(vec![
        s(&module.name),
        HostValue::List(module.functions.iter().map(sig).collect()),
        HostValue::List(classes),
        HostValue::List(exceptions),
        HostValue::Dict(help),
    ])
}

/// The `.pyi` text of `module`.
fn module_stub(m: &HostModule) -> String {
    let mut text = String::from("from typing import Any\n\n");
    for (k, v) in &m.constants {
        let _ = writeln!(text, "{k}: {}", type_of(v));
    }
    for e in &m.exceptions {
        text.push_str(&exception_stub(e));
    }
    for c in &m.classes {
        text.push_str(&class_stub(c));
    }
    for f in m.functions.iter().filter(|f| !f.name.contains('.')) {
        let callable = Callable {
            sig: f,
            shown: f.name.clone(),
            receiver: None,
        };
        text.push_str(&callable.stub(""));
    }
    text
}

/// The stub of host exception class `e`.
fn exception_stub(e: &HostException) -> String {
    let mut stub = format!("class {}({}):\n", e.name, e.base.name());
    if !e.doc.is_empty() {
        let _ = writeln!(stub, "    {}", docstring(&e.doc));
    }
    stub.push_str("    tool: str | None\n    data: Any\n");
    stub
}

/// The [`HostModule`] [`encode_module`] made (no constants).
fn decode_module(v: &HostValue) -> Option<HostModule> {
    fn list(v: &HostValue) -> Option<&[HostValue]> {
        match v {
            HostValue::List(items) => Some(items),
            _ => None,
        }
    }
    fn s(v: &HostValue) -> Option<String> {
        match v {
            HostValue::Str(t) => Some(t.clone()),
            _ => None,
        }
    }
    fn sig(v: &HostValue) -> Option<HostSignature> {
        let [name, params, returns, doc, dict_as_kwargs] = list(v)? else {
            return None;
        };
        let mut decoded = Vec::new();
        for p in list(params)? {
            let [name, annotation, kind, default] = list(p)? else {
                return None;
            };
            decoded.push(HostParam {
                name: s(name)?,
                annotation: s(annotation)?,
                kind: match kind {
                    HostValue::Int(0) => ParamKind::PositionalOrKeyword,
                    HostValue::Int(1) => ParamKind::KeywordOnly,
                    HostValue::Int(2) => ParamKind::VarPositional,
                    _ => ParamKind::VarKeyword,
                },
                default: list(default)?.first().cloned(),
            });
        }
        Some(HostSignature {
            name: s(name)?,
            params: decoded,
            returns: s(returns)?,
            doc: s(doc)?,
            dict_as_kwargs: matches!(dict_as_kwargs, HostValue::Bool(true)),
        })
    }
    fn sigs(v: &HostValue) -> Option<Vec<HostSignature>> {
        let mut decoded = Vec::new();
        for v in list(v)? {
            decoded.push(sig(v)?);
        }
        Some(decoded)
    }
    let [name, functions, classes, exceptions, _help] = list(v)? else {
        return None;
    };
    let mut decoded_exceptions = Vec::new();
    for e in list(exceptions)? {
        let [name, base, doc] = list(e)? else {
            return None;
        };
        decoded_exceptions.push(HostException {
            name: s(name)?,
            base: HostErrorKind::from_name(&s(base)?)?,
            doc: s(doc)?,
        });
    }
    let mut decoded_classes = Vec::new();
    for c in list(classes)? {
        let [name, fields, methods, doc] = list(c)? else {
            return None;
        };
        let mut decoded_fields = Vec::new();
        for f in list(fields)? {
            let [f, a] = list(f)? else {
                return None;
            };
            decoded_fields.push((s(f)?, s(a)?));
        }
        decoded_classes.push(HostClass {
            name: s(name)?,
            fields: decoded_fields,
            methods: sigs(methods)?,
            doc: s(doc)?,
        });
    }
    Some(HostModule {
        name: s(name)?,
        functions: sigs(functions)?,
        classes: decoded_classes,
        constants: Vec::new(),
        exceptions: decoded_exceptions,
    })
}

/// The `class` statement of host class `class`, inside its
/// `_host_class{j}` helper: fields, constructor, accessors, `repr` and
/// immutability.
fn class_body_at(class: &HostClass, module: &str, base: &str) -> String {
    let fields: Vec<&str> = class.fields.iter().map(|(f, _)| f.as_str()).collect();
    let tuple = |names: &[&str]| {
        let mut t = names
            .iter()
            .map(|n| format!("'{n}'"))
            .collect::<Vec<_>>()
            .join(", ");
        if names.len() == 1 {
            t.push(',');
        }
        format!("({t})")
    };
    let mut src = String::new();
    let _ = writeln!(src, "    class {base}(tuple):");
    let _ = writeln!(
        src,
        "        __module__ = '{}'",
        if module.is_empty() {
            "builtins"
        } else {
            module
        }
    );
    let _ = writeln!(src, "        __qualname__ = '{base}'");
    let _ = writeln!(src, "        _fields = {}", tuple(&fields));
    src.push_str("        __match_args__ = _fields\n");
    let _ = writeln!(
        src,
        "        __host_class__ = '{}'",
        key(module, &class.name)
    );
    let params: Vec<&str> = std::iter::once("_host_cls")
        .chain(fields.iter().copied())
        .collect();
    let _ = writeln!(src, "        def __new__({}):", params.join(", "));
    let comma = if fields.len() == 1 { "," } else { "" };
    let _ = writeln!(
        src,
        "            return tuple.__new__(_host_cls, ({}{comma}))",
        fields.join(", ")
    );
    for (i, f) in fields.iter().enumerate() {
        let _ = writeln!(
            src,
            "        {f} = property(lambda _host_s: tuple.__getitem__(_host_s, {i}))"
        );
    }
    src.push_str("        def __repr__(self):\n");
    let parts: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(i, f)| format!("'{f}=' + repr(tuple.__getitem__(self, {i}))"))
        .collect();
    let joined = if parts.is_empty() {
        "''".to_owned()
    } else {
        parts.join(" + ', ' + ")
    };
    let _ = writeln!(src, "            return '{base}(' + {joined} + ')'");
    src.push_str("        def __setattr__(self, name, value):\n");
    src.push_str("            raise AttributeError(f'cannot assign to field {name!r}')\n");
    src.push_str("        def __delattr__(self, name):\n");
    src.push_str("            raise AttributeError(f'cannot delete field {name!r}')\n");
    src
}

/// The stub of host class `class` (`base` without its module).
fn class_stub(class: &HostClass) -> String {
    let mut stub = format!("class {}:\n", class.name);
    if !class.doc.is_empty() {
        let _ = writeln!(stub, "    {}", docstring(&class.doc));
    }
    for (f, a) in &class.fields {
        let _ = writeln!(stub, "    {f}: {}", if a.is_empty() { "Any" } else { a });
    }
    let init: Vec<String> = class
        .fields
        .iter()
        .map(|(f, a)| format!("{f}: {}", if a.is_empty() { "Any" } else { a }))
        .collect();
    let _ = writeln!(
        stub,
        "    def __init__(self, {}) -> None: ...",
        init.join(", ")
    );
    for sig in &class.methods {
        let m = Callable {
            sig,
            shown: String::new(),
            receiver: Some("self"),
        };
        stub.push_str(&m.stub("    "));
    }
    stub
}

/// A host value's type for a stub.
fn type_of(v: &HostValue) -> &str {
    match v {
        HostValue::None => "None",
        HostValue::Bool(_) => "bool",
        HostValue::Int(_) | HostValue::BigInt(_) => "int",
        HostValue::Float(_) => "float",
        HostValue::Str(_) => "str",
        HostValue::Bytes(_) => "bytes",
        HostValue::List(_) => "list[Any]",
        HostValue::Dict(_) => "dict[str, Any]",
        HostValue::Record { .. } | HostValue::Tuple(_) => "tuple[Any, ...]",
        HostValue::Object { class, .. } => class,
        _ => "Any",
    }
}

/// The program defining `module`'s classes and typed functions. Each
/// class, exception and typed function is built by its own top-level
/// helper, so no function's locals grow with the module (a function
/// holds at most 250).
/// `builtin` says whether the builtins module defines a class of a name
/// now; only the bindings read it, so a rebuild of the code passes any.
fn generate(
    module: &HostModule,
    builtin: &mut dyn FnMut(&str) -> bool,
) -> Result<Generated, DefineError> {
    const ARGS: &str = "(_host_data, _host_new)";
    let name = module.name.as_str();
    let classes: Vec<String> = module.classes.iter().map(|c| key(name, &c.name)).collect();
    let mut class_key = |annotation: &str| class_keys(annotation, name, &classes, builtin);

    let mut src = String::new();
    let shown_module = if name.is_empty() { "builtins" } else { name };
    let _ = writeln!(src, "_host_module = '{shown_module}'");
    // The body of `_host_make`.
    let mut make = String::from("def _host_make(_host_data):\n    _host_new = {}\n");
    let mut typed = Vec::new();
    let mut docs = Vec::new();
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
        let _ = writeln!(src, "def _host_class{j}{ARGS}:");
        src.push_str(&class_body_at(class, name, base));
        let _ = writeln!(src, "    {base}.__doc__ = _host_data[{j}] or None");
        let _ = writeln!(src, "    return {base}");
        let _ = writeln!(
            make,
            "    _host_new['{}'] = _host_class{j}{ARGS}",
            classes[j]
        );
        docs.push(HostValue::Str(class.doc.clone()));
    }
    write_exceptions(&mut src, &mut make, module, &mut docs);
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
    src.push_str(&make);
    src.push_str("    return _host_new\n_host_make(_host_data)\n");
    Ok(Generated {
        src,
        typed,
        data: docs,
        recipe: Vec::new(),
    })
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

#[cfg(test)]
mod tests {
    #[test]
    fn the_codegen_probe_matches_its_recorded_hash() {
        let probe = super::probe_code();
        assert!(probe.as_ref().is_ok_and(|b| b.len() > 1000), "{probe:?}");
        let h = probe.map_or(0, |b| mm_core::xxh64(&b, 0));
        assert!(
            h == super::CODEGEN_PROBE,
            "the spec codec, host-module generator or compiler changed the \
             probe's code: set CODEGEN_PROBE to 0x{:04x}_{:04x}_{:04x}_{:04x} \
             (this changes the snapshot build id)",
            h >> 48,
            (h >> 32) & 0xffff,
            (h >> 16) & 0xffff,
            h & 0xffff
        );
    }
}
