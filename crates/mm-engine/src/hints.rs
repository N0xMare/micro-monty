//! Redirect hints: a sentence after CPython's message for code that reaches
//! past the sandbox, such as `import numpy` or `asyncio.create_task`, that
//! names the alternative (docs/user-guide.md, "Redirect messages"). The engine
//! ships full-build defaults, narrowed at render time to the available
//! modules. The host replaces or blanks a sentence per group
//! ([`Vm::set_hint`]). Overrides live in the prelude's globals, so they
//! survive `reset` and snapshots.

use crate::vm::{Raised, Vm};
use alloc::string::String;
use mm_core::Value;

/// A group of unsupported modules or features that shares one hint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HintGroup {
    /// Third-party data libraries: `numpy`, `pandas`, `scipy`, ...
    DataLibraries,
    /// Network clients: `requests`, `httpx`, `socket`, `urllib.request`, ...
    Network,
    /// Processes and threads: `subprocess`, `threading`, ...
    Processes,
    /// Filesystem modules: `shutil`, `glob`, `sqlite3`, `pickle`, ...
    Filesystem,
    /// Third-party time zone libraries: `dateutil`, `pytz`.
    Timezone,
    /// `pydantic`, `attrs`.
    Validation,
    /// `yaml`.
    Yaml,
    /// `bs4`, `lxml`.
    HtmlParsing,
    /// No modules since 0.0.2, which bundles `xml` and `email`; the key
    /// (`xml`) stays so that hosts that set it keep working.
    XmlEmail,
    /// A bundled module whose feature this build does not enable.
    NotEnabled,
    /// A name `asyncio` lacks.
    Asyncio,
    /// A refused OS hook (`open`, `Path.*`, `os.environ`, `tempfile`).
    OsHooks,
}

/// Packed group table in [`HintGroup::ALL`] order: one `\n`-separated row per
/// group, `<key>\0<comma-separated modules>\0<default_text>` (zero pointer
/// tables or relocations in `.rodata`). `{module}` stands for the module,
/// `{names}` for `asyncio`'s public names.
const GROUPS_BLOB: &str = "\
data\0numpy,pandas,scipy,sklearn,polars,pyarrow,matplotlib,seaborn,sympy,networkx,torch\0micro-monty runs a Python subset without third-party packages; use lists, dicts and the math, statistics, csv and json modules, or a tool\n\
network\0requests,httpx,aiohttp,urllib3,urllib.request,urllib.error,http,socket,ssl,smtplib,ftplib,websockets\0There is no network in this sandbox; call a tool to fetch data\n\
processes\0subprocess,multiprocessing,threading,_thread,concurrent,signal,pty\0There are no processes or threads in this sandbox; run commands with a tool, and run tool calls concurrently with asyncio.gather\n\
filesystem\0shutil,glob,zipfile,tarfile,gzip,bz2,lzma,sqlite3,pickle,shelve,fileinput\0There is no filesystem in this sandbox; read and write files with a tool\n\
timezone\0dateutil,pytz,tzdata\0Use zoneinfo.ZoneInfo, or datetime with timezone.utc or fixed timedelta offsets\n\
validation\0pydantic,attrs,attr,marshmallow\0Use dataclasses\n\
yaml\0yaml,ruamel\0Use json, or tomllib for TOML\n\
html\0bs4,lxml,html5lib\0Try html.parser or xml.etree.ElementTree. Use re and str methods on the text, or a tool\n\
xml\0\0micro-monty does not bundle '{module}'; use re and str methods on the text, or a tool\n\
not_enabled\0\0'{module}' is not enabled in this build of micro-monty\n\
asyncio\0\0micro-monty's asyncio has {names}; pass coroutines to asyncio.gather\n\
os\0\0Use a tool for files, environment variables and commands";

#[allow(clippy::cast_possible_truncation, reason = "GROUPS_BLOB is ~1.2 KiB")]
const fn group_offsets() -> [[u16; 4]; 12] {
    let b = GROUPS_BLOB.as_bytes();
    let mut out = [[0u16; 4]; 12];
    let mut start = 0usize;
    let mut row = 0usize;
    while row < 12 {
        let mut end = start;
        while end < b.len() && b[end] != b'\n' {
            end += 1;
        }
        let mut p1 = start;
        while p1 < end && b[p1] != 0 {
            p1 += 1;
        }
        let mut p2 = if p1 < end { p1 + 1 } else { end };
        while p2 < end && b[p2] != 0 {
            p2 += 1;
        }
        out[row] = [start as u16, p1 as u16, p2 as u16, end as u16];
        start = if end < b.len() { end + 1 } else { end };
        row += 1;
    }
    out
}

static GROUP_OFFSETS: [[u16; 4]; 12] = group_offsets();

impl HintGroup {
    /// Every group.
    pub const ALL: [HintGroup; 12] = [
        HintGroup::DataLibraries,
        HintGroup::Network,
        HintGroup::Processes,
        HintGroup::Filesystem,
        HintGroup::Timezone,
        HintGroup::Validation,
        HintGroup::Yaml,
        HintGroup::HtmlParsing,
        HintGroup::XmlEmail,
        HintGroup::NotEnabled,
        HintGroup::Asyncio,
        HintGroup::OsHooks,
    ];

    #[cfg_attr(mm_shipped, optimize(size))]
    fn row(self) -> (&'static str, &'static str, &'static str) {
        let [start, p1, p2, end] = GROUP_OFFSETS[self as usize];
        let (start, p1, p2, end) = (start as usize, p1 as usize, p2 as usize, end as usize);
        (
            GROUPS_BLOB.get(start..p1).unwrap_or(""),
            GROUPS_BLOB.get((p1 + 1).min(end)..p2).unwrap_or(""),
            GROUPS_BLOB.get((p2 + 1).min(end)..end).unwrap_or(""),
        )
    }

    /// The group's key (what `_mm.hint` takes).
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn key(self) -> &'static str {
        self.row().0
    }

    /// The modules the group covers (empty for the computed groups).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn modules(self) -> impl Iterator<Item = &'static str> {
        self.row().1.split(',').filter(|s| !s.is_empty())
    }

    /// The full-build default sentence, with its `{module}`/`{names}` placeholders.
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn default_text(self) -> &'static str {
        self.row().2
    }

    /// Looks up a group by its [`HintGroup::key`].
    #[doc(hidden)]
    #[must_use]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn from_key(key: &str) -> Option<HintGroup> {
        Self::ALL.into_iter().find(|g| g.key() == key)
    }
}

impl Vm {
    /// Sets every bundled module name, enabled in this build or not, so
    /// that importing a disabled one says so ([`HintGroup::NotEnabled`]).
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn set_known_modules(&mut self, names: &'static [&'static str]) {
        self.modules.known_modules = names;
    }

    /// Replaces group `group`'s sentence (`Some("")` blanks it, `None`
    /// restores the default). `{module}` in it stands for the module.
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn set_hint(&mut self, group: HintGroup, text: Option<&str>) -> Result<(), Raised> {
        // Retried after a collection when refused, as a start is
        // (`Vm::between_cells`); not idle before the step, which can release
        // the old text before it allocates.
        self.heap.idle_collected = false;
        let set = self.between_cells(|vm| {
            let d = vm.hint_dict()?;
            let k = vm.intern(group.key())?;
            match text {
                Some(t) => {
                    let v = vm.new_str(t)?;
                    vm.dict_set(d, k, v)
                }
                None => vm.dict_del(d, k).map(|_| ()),
            }
        });
        // The text this replaces is released (`Heap::idle`), also when the
        // step was refused.
        self.heap.idle_collected = false;
        set
    }

    /// The prelude's override table, made on first use.
    #[cfg_attr(mm_shipped, optimize(size))]
    fn hint_dict(&mut self) -> Result<Value, Raised> {
        let k = self.intern("_hints")?;
        let pg = self.code.prelude_globals;
        if let Some(d) = self.dict_get_str(pg, k) {
            return Ok(d);
        }
        let d = self.new_dict()?;
        self.dict_set(pg, k, d)?;
        Ok(d)
    }

    /// The sentence the host set for `group` ([`Vm::set_hint`]), if any.
    #[doc(hidden)]
    #[cfg_attr(mm_shipped, optimize(size))]
    pub fn hint_override(&self, group: HintGroup) -> Option<String> {
        self.find_interned("_hints")
            .and_then(|k| self.dict_get_str(self.code.prelude_globals, k))
            .zip(self.find_interned(group.key()))
            .and_then(|(d, k)| self.dict_get_str(d, k))
            .filter(|v| Vm::is_str(*v))
            .map(|v| String::from(self.str_ref(v)))
    }

    /// The hint of `No module named 'name'`, if one applies.
    pub(crate) fn import_hint(&mut self, name: &str) {
        (self.modules.natives.hooks.import_hint)(self, name);
    }

    /// The "Did you mean" of a missing module attribute, as CPython 3.14
    /// gives it, else the asyncio hint for a missing `asyncio` name.
    pub(crate) fn module_attr_hint(&mut self, m: Value, name: Value, import: bool) {
        (self.modules.natives.hooks.module_attr_hint)(self, m, name, import);
    }
}
