//! Running one `build` job end to end:
//! recipe → stage → bwrap inside a job cgroup → kill the tree → seal and commit
//! outputs → execution record → realisation claim (D-28 ordering).
//! Failed outputs are kept for inspection (`failed/`) and can be entered again.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::serde_as;

use fs_err as fs;

use xin_store::{
    CanonBytes, Capture, ClaimOutcome, Digest, Forbidden, Ih, Log, NixPath, Oh, ScanSpec, Snap,
    Stage, Store, StoreError, Value, from_value, to_value,
};
use xin_store::{Pass, Passed, Report};

use crate::bwrap::{self, SandboxSpec};
use crate::cgroup::{CgroupError, CoresMethod, JobCgroup, Limits, Supervisor, Usage};
use crate::cpu;
use crate::deadlock;
use crate::fork::{Fork, HostSpec};
use crate::holes::{Holes, Info, Opened};
use crate::host::{self, Event, Host, Phase};
use crate::secrets::{self, Redactor, Secret, SecretError};
use crate::trace::{self, Seen, TraceError, Tracer};

pub const PLATFORM: &str = "x86_64-linux";
/// Where the machine-readable input description lives inside the sandbox.
pub const INPUTS_FILE: &str = "/etc/xin/inputs.json";
/// A shell script re-running the job's command (for `xin job enter`).
pub const RERUN_FILE: &str = "/etc/xin/rerun";
/// A `script`'s text, run as a file rather than `sh -c <script>` (D-71).
pub const SCRIPT_FILE: &str = "/etc/xin/script";
/// Linux's limit for one string of a command line or environment (MAX_ARG_STRLEN).
const MAX_ARG_STRLEN: usize = 128 * 1024;
/// bwrap refuses more arguments than this (`MAX_ARGS` in bubblewrap.c), from any source.
const BWRAP_MAX_ARGS: usize = 9000;
/// `/bin/sh -e -o pipefail -c <script>`: how a recipe runs a script (D-58).
pub const SCRIPT_PREFIX: [&[u8]; 5] = [b"/bin/sh", b"-e", b"-o", b"pipefail", b"-c"];

/// A script and its arguments, from a recipe's argv: `/bin/sh -e -o pipefail -c <script>`,
/// or with arguments `… -c <script> /etc/xin/script <arg>…` (D-134: `$0` is the file the
/// script runs from, the arguments are `"$@"`). `None`: a command, not a script.
pub fn split_script(argv: &[Vec<u8>]) -> Option<(&[u8], &[Vec<u8>])> {
    let n = SCRIPT_PREFIX.len();
    if argv.len() <= n || !argv.iter().zip(SCRIPT_PREFIX).all(|(a, p)| a == p) {
        return None;
    }
    match &argv[n + 1..] {
        [] => Some((&argv[n], &[])),
        [zero, args @ ..] if zero == SCRIPT_FILE.as_bytes() => Some((&argv[n], args)),
        _ => None,
    }
}

/// One part of a job's argument (D-134): text, or the path of an input (`sub`: a path inside
/// it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgPart {
    Text(String),
    Input { name: String, sub: Option<String> },
}

/// One item of a job's `args` (D-134): its parts, joined into one argument. An item that is
/// one input is an argument per path of it (a list or labelled input has several).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arg(pub Vec<ArgPart>);

impl Arg {
    /// Its arguments, with `inputs`' paths as the job sees them (as `$in_<name>` has them).
    /// The names are the job's inputs (checked where the graph is read); one that isn't is
    /// left out.
    pub fn resolve(&self, inputs: &BTreeMap<String, Input>) -> Vec<Vec<u8>> {
        let paths = |name: &str, sub: &Option<String>| -> Vec<Vec<u8>> {
            let Some(input) = inputs.get(name) else {
                return vec![];
            };
            input
                .refs()
                .iter()
                .map(|r| {
                    let mut p = r.sandbox_path().into_vec();
                    if let Some(s) = sub {
                        p.push(b'/');
                        p.extend_from_slice(s.as_bytes());
                    }
                    p
                })
                .collect()
        };
        match self.0.as_slice() {
            [ArgPart::Input { name, sub }] => paths(name, sub),
            parts => {
                let mut one = Vec::new();
                for p in parts {
                    match p {
                        ArgPart::Text(t) => one.extend_from_slice(t.as_bytes()),
                        ArgPart::Input { name, sub } => {
                            one.extend(paths(name, sub).into_iter().next().unwrap_or_default())
                        }
                    }
                }
                vec![one]
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error(transparent)]
    Nix(#[from] Passed<crate::NixError>),
    #[error(transparent)]
    Store(#[from] Passed<StoreError>),
    #[error(transparent)]
    Cgroup(#[from] Passed<CgroupError>),
    #[error(transparent)]
    Trace(#[from] Passed<TraceError>),
    #[error(transparent)]
    Secret(#[from] Passed<SecretError>),
    #[error("{0}")]
    Invalid(String),
    /// Inputs that are paths inside an output which it doesn't have (D-181, D-188).
    #[error("{}", lines(.0))]
    NotInside(Vec<NotInside>),
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
    /// Process management (spawn, wait), which has no path to report.
    #[error("{what}: {source}")]
    Process { what: String, source: io::Error },
}

/// An input that is a path inside an output which it doesn't have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotInside {
    pub input: String,
    /// Which of the input's references ([`Input::refs`]).
    pub nth: usize,
    /// The input as a program names it: `logs`, `logs[0]`, `logs["s1"]`.
    pub place: String,
    /// The object or store path.
    pub of: String,
    pub sub: String,
}

impl std::fmt::Display for NotInside {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {} has nothing at {}", self.place, self.of, self.sub)
    }
}

/// One per line, the first ten.
pub fn lines<T: std::fmt::Display>(items: &[T]) -> String {
    let mut out: Vec<String> = items.iter().take(10).map(T::to_string).collect();
    if items.len() > out.len() {
        out.push(format!("… and {} more", items.len() - out.len()));
    }
    out.join("\n")
}

pub(crate) fn io_ctx(what: impl Into<String>) -> impl FnOnce(io::Error) -> ExecError {
    let what = what.into();
    move |source| ExecError::Process { what, source }
}

pub(crate) type Result<T, E = Report<ExecError>> = std::result::Result<T, E>;

/// Something a job depends on: a xin object or an imported Nix store path (D-35), or, as an
/// input, a path inside an object (D-181) or a store path (D-188).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ref {
    Object(Oh),
    Nix(NixPath),
    /// A path inside an object: the job binds the object and sees this path in it (a file an
    /// ingest holds under its name). The path is relative, `/`-separated, without empty, `.` or
    /// `..` segments ([`inside_ok`]).
    Inside(Oh, String),
    /// A path inside a Nix store path (D-188), as [`Ref::Inside`].
    InsideNix(NixPath, String),
}

/// Whether `sub` can be the path of a [`Ref::Inside`]: relative, `/`-separated, without empty,
/// `.` or `..` segments, and without NUL.
pub fn inside_ok(sub: &str) -> bool {
    !sub.contains('\0')
        && sub
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

impl From<Oh> for Ref {
    fn from(id: Oh) -> Self {
        Ref::Object(id)
    }
}

impl From<NixPath> for Ref {
    fn from(p: NixPath) -> Self {
        Ref::Nix(p)
    }
}

/// In a recipe: `"oh_…"`, `"oh_…/<path>"` (D-181), `"/nix/store/…"` (the store path is the
/// identity, D-14) or `"/nix/store/…/<path>"` (D-188).
impl Serialize for Ref {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Ref::Object(id) => id.serialize(s),
            Ref::Nix(p) => p.serialize(s),
            Ref::Inside(id, sub) => format!("{id}/{sub}").serialize(s),
            Ref::InsideNix(p, sub) => format!("{p}/{sub}").serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Ref {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let s = String::deserialize(d)?;
        let checked = |sub: &str| {
            if inside_ok(sub) {
                Ok(sub.to_owned())
            } else {
                Err(D::Error::custom(format!(
                    "{s:?}: a bad path inside the object"
                )))
            }
        };
        if s.starts_with('/') {
            // `/nix/store/<hash>-<name>`, then the path inside it.
            let end = s.match_indices('/').nth(3).map_or(s.len(), |(i, _)| i);
            let p = NixPath::new(&s[..end]).map_err(D::Error::custom)?;
            match s.get(end + 1..) {
                None => Ok(Ref::Nix(p)),
                Some(sub) => Ok(Ref::InsideNix(p, checked(sub)?)),
            }
        } else if let Some((id, sub)) = s.split_once('/') {
            let id = Oh::parse(id).map_err(D::Error::custom)?;
            Ok(Ref::Inside(id, checked(sub)?))
        } else {
            Oh::parse(&s).map(Ref::Object).map_err(D::Error::custom)
        }
    }
}

impl Ref {
    /// The xin object it binds.
    pub fn object(&self) -> Option<Oh> {
        match self {
            Ref::Object(oh) | Ref::Inside(oh, _) => Some(*oh),
            Ref::Nix(_) | Ref::InsideNix(..) => None,
        }
    }

    /// The Nix store path it binds.
    pub fn nix(&self) -> Option<&NixPath> {
        match self {
            Ref::Nix(p) | Ref::InsideNix(p, _) => Some(p),
            Ref::Object(_) | Ref::Inside(..) => None,
        }
    }

    /// The path as seen from the job's cwd: relative for xin objects (§5.2), absolute
    /// for Nix paths (fixed and content-addressed, D-9.3).
    fn sandbox_path(&self) -> OsString {
        match self {
            Ref::Object(id) => bwrap::relative_object_path(&id.digest.sharded_path()),
            Ref::Inside(id, sub) => {
                let mut p = bwrap::relative_object_path(&id.digest.sharded_path());
                p.push("/");
                p.push(sub);
                p
            }
            Ref::Nix(p) => p.as_str().into(),
            Ref::InsideNix(p, sub) => format!("{p}/{sub}").into(),
        }
    }

    /// Its `bin/` as an absolute path, for `PATH`.
    fn bin_dir(&self, nonce: &str) -> String {
        match self {
            Ref::Object(id) => format!("/xin-{nonce}/o/{}/bin", id.digest.sharded_path()),
            Ref::Inside(id, sub) => {
                format!("/xin-{nonce}/o/{}/{sub}/bin", id.digest.sharded_path())
            }
            Ref::Nix(p) => format!("{p}/bin"),
            Ref::InsideNix(p, sub) => format!("{p}/{sub}/bin"),
        }
    }

    /// As in a recipe.
    fn describe_short(&self) -> String {
        match self {
            Ref::Object(id) => id.to_string(),
            Ref::Nix(p) => p.as_str().to_owned(),
            Ref::Inside(id, sub) => format!("{id}/{sub}"),
            Ref::InsideNix(p, sub) => format!("{p}/{sub}"),
        }
    }

    fn describe(&self) -> Described {
        let kind = match self {
            Ref::Object(_) | Ref::Inside(..) => "xin",
            Ref::Nix(_) | Ref::InsideNix(..) => "nix",
        };
        Described {
            kind,
            path: self.sandbox_path().into_vec(),
        }
    }
}

/// A reference as `$XIN_INPUTS` describes it.
#[serde_as]
#[derive(Serialize)]
struct Described {
    kind: &'static str,
    #[serde_as(as = "CanonBytes")]
    path: Vec<u8>,
}

/// An input as `$XIN_INPUTS` describes it.
#[derive(Serialize)]
#[serde(untagged)]
enum DescribedInput {
    One(Described),
    List(Vec<Described>),
    Labelled(BTreeMap<String, Described>),
}

/// One named input of a build job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Input {
    /// `$in_<name>` is the path.
    One(Ref),
    /// `$in_<name>` is the paths in order, space-separated. Order is part of IH.
    List(Vec<Ref>),
    /// `$in_<name>` is the paths in label order, `$in_<name>_labels` the labels.
    Labelled(BTreeMap<String, Ref>),
}

impl Input {
    pub fn one(r: impl Into<Ref>) -> Self {
        Input::One(r.into())
    }

    pub fn list<R: Into<Ref>>(rs: impl IntoIterator<Item = R>) -> Self {
        Input::List(rs.into_iter().map(Into::into).collect())
    }

    pub fn labelled<R: Into<Ref>>(rs: impl IntoIterator<Item = (String, R)>) -> Self {
        Input::Labelled(rs.into_iter().map(|(k, r)| (k, r.into())).collect())
    }

    pub fn refs(&self) -> Vec<Ref> {
        match self {
            Input::One(r) => vec![r.clone()],
            Input::List(v) => v.clone(),
            Input::Labelled(m) => m.values().cloned().collect(),
        }
    }

    /// Its references, each with what tells it from the others of the input: its index in a
    /// list, its label; nothing for a single one.
    pub(crate) fn places(&self) -> Vec<(Option<String>, &Ref)> {
        match self {
            Input::One(r) => vec![(None, r)],
            Input::List(v) => v
                .iter()
                .enumerate()
                .map(|(i, r)| (Some(i.to_string()), r))
                .collect(),
            Input::Labelled(m) => m.iter().map(|(k, r)| (Some(k.clone()), r)).collect(),
        }
    }

    /// The value of `$in_<name>`, and the description for `$XIN_INPUTS`. `mirrored`: its name,
    /// if an extern has it in its mirror (D-208).
    fn render(&self, mirrored: Option<&str>) -> (OsString, DescribedInput) {
        let mut each: Vec<Described> = self
            .places()
            .into_iter()
            .map(|(place, r)| match mirrored {
                None => r.describe(),
                Some(name) => Described {
                    kind: "xin",
                    path: crate::externs::sandbox_path(name, place.as_deref(), r).into_vec(),
                },
            })
            .collect();
        let paths: Vec<&[u8]> = each.iter().map(|d| d.path.as_slice()).collect();
        let val = OsString::from_vec(paths.join(&b' '));
        let json = match self {
            Input::One(_) => DescribedInput::One(each.remove(0)),
            Input::List(_) => DescribedInput::List(each),
            Input::Labelled(m) => DescribedInput::Labelled(m.keys().cloned().zip(each).collect()),
        };
        (val, json)
    }
}

/// The kinds of job that run user code, by how they are identified.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JobKind {
    /// No network: its recipe's hash is the IH.
    #[default]
    Build,
    /// With network, and identified by its output (D-83): its recipe hash
    /// ([`BuildJob::recipe`], `kind: netbuild`) is the lock key, not the IH.
    Netbuild,
    /// Identified as a netbuild is, and never run by a build on its own (D-197).
    Impure,
}

impl JobKind {
    pub const ALL: [JobKind; 3] = [JobKind::Build, JobKind::Netbuild, JobKind::Impure];

    /// Its name in graphs, recipes and the lock.
    pub fn as_str(self) -> &'static str {
        match self {
            JobKind::Build => "build",
            JobKind::Netbuild => "netbuild",
            JobKind::Impure => "impure",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Identified by its one output, which the lock pins for its recipe (D-83).
    pub fn by_output(self) -> bool {
        self != JobKind::Build
    }

    /// The identity record of a job of this kind whose output is `oh` (D-83): its hash is the
    /// IH. Only for those identified [by their output](Self::by_output).
    pub fn identity(self, oh: &Oh) -> Value {
        debug_assert!(self.by_output(), "a build is identified by its recipe");
        Value::object([
            ("v", Value::Int(1)),
            ("kind", Value::str(self.as_str())),
            ("outputs", Value::object([("out", Value::id(*oh))])),
        ])
    }

    /// The IH of a job of this kind whose output is `oh` (D-83).
    pub fn ih(self, oh: &Oh) -> Ih {
        self.identity(oh).encode_with_id::<Ih>().1
    }
}

/// The hashed part of a `build` job (D-2, D-30).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildJob {
    /// Base environment (D-16): provides `bin/sh` etc. A xin object or a Nix path.
    pub base: Ref,
    pub argv: Vec<Vec<u8>>,
    pub env: BTreeMap<String, Vec<u8>>,
    pub inputs: BTreeMap<String, Input>,
    /// Inputs whose `bin/` goes on `PATH`, in this order, before the base environment.
    pub path: Vec<String>,
    /// Output names. Exposed as `$out_<name>`; the job's cwd is the first output.
    pub outputs: Vec<String>,
    pub salt: String,
    /// `$in_<name>` (and `_labels`) for list and labelled inputs; `false`: only in
    /// `$XIN_INPUTS` (D-71: big lists don't fit into the environment).
    pub list_env: bool,
    pub kind: JobKind,
    /// The secrets a netbuild reads (D-97), by name: part of the recipe, their values not.
    /// Each is the file `/run/secrets/<name>` in the sandbox.
    pub secrets: BTreeSet<String>,
    /// The CPU it is shown, wherever it runs (D-210).
    pub cpu: Option<cpu::Model>,
}

/// The recipe of a build job (the shape that is hashed).
#[derive(Serialize, Deserialize)]
struct Recipe {
    v: u32,
    kind: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    sandbox: String,
    base: Ref,
    builder: Builder,
    inputs: BTreeMap<String, Input>,
    path: Vec<String>,
    outputs: Vec<String>,
    salt: String,
    /// Only when false, so recipes from before D-71 keep their hash.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    list_env: bool,
    /// A netbuild's secrets (D-97), by name. Only when there are some, so that other recipes
    /// keep their hash.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    secrets: BTreeSet<String>,
    /// The CPU it names (D-210). Only when it does, for the same reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cpu: Option<cpu::Model>,
}

fn yes() -> bool {
    true
}

pub(crate) fn is_true(b: &bool) -> bool {
    *b
}

/// What a recipe runs: the command line and the environment (bytes, as Linux has them).
#[serde_as]
#[derive(Serialize, Deserialize)]
pub(crate) struct Builder {
    #[serde_as(as = "Vec<CanonBytes>")]
    pub(crate) argv: Vec<Vec<u8>>,
    #[serde_as(as = "BTreeMap<_, CanonBytes>")]
    pub(crate) env: BTreeMap<String, Vec<u8>>,
}

impl BuildJob {
    /// The resolved recipe whose hash is the IH.
    pub fn recipe(&self) -> Value {
        to_value(&Recipe {
            v: 1,
            kind: self.kind.as_str().into(),
            platform: PLATFORM.into(),
            sandbox: bwrap::PROFILE.into(),
            base: self.base.clone(),
            builder: self.builder(),
            inputs: self.inputs.clone(),
            path: self.path.clone(),
            outputs: self.outputs.clone(),
            salt: self.salt.clone(),
            list_env: self.list_env,
            secrets: self.secrets.clone(),
            cpu: self.cpu,
        })
        .expect("a recipe is plain data")
    }

    pub(crate) fn builder(&self) -> Builder {
        Builder {
            argv: self.argv.clone(),
            env: self.env.clone(),
        }
    }

    /// Parse a stored recipe back (for `xin job enter`).
    pub fn from_recipe(v: &Value) -> Result<Self> {
        let bad = |w: &str| ExecError::Invalid(format!("recipe: {w}"));
        let r: Recipe = from_value(v).map_err(|e| bad(&e.to_string()))?;
        let kind = JobKind::parse(&r.kind).ok_or_else(|| Report::new(bad("not a build recipe")))?;
        Ok(BuildJob {
            base: r.base,
            argv: r.builder.argv,
            env: r.builder.env,
            inputs: r.inputs,
            path: r.path,
            outputs: r.outputs,
            salt: r.salt,
            list_env: r.list_env,
            kind,
            secrets: r.secrets,
            cpu: r.cpu,
        })
    }

    /// The CPU to show it, if it names one (D-210): an error where this machine can't.
    pub(crate) fn shown(&self) -> Result<Option<cpu::Shown>> {
        let Some(m) = self.cpu else { return Ok(None) };
        let shown = cpu::Shown::Model(m);
        shown.check().map_err(|why| {
            Report::new(ExecError::Invalid(format!(
                "it names its CPU (cpu={:?}), which this machine can't show it: {why}",
                m.as_str()
            )))
        })?;
        Ok(Some(shown))
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let name_ok =
            |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        let label_ok = |n: &str| {
            !n.is_empty()
                && n.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if self.outputs.is_empty() {
            return Err(Report::new(ExecError::Invalid(
                "a build job needs at least one output".into(),
            )));
        }
        for n in self.inputs.keys().chain(&self.outputs) {
            if !name_ok(n) {
                return Err(Report::new(ExecError::Invalid(format!(
                    "invalid input/output name {n:?} ([A-Za-z0-9_]+)"
                ))));
            }
        }
        for input in self.inputs.values() {
            if let Input::Labelled(m) = input
                && let Some(l) = m.keys().find(|l| !label_ok(l))
            {
                return Err(Report::new(ExecError::Invalid(format!(
                    "invalid label {l:?} ([A-Za-z0-9._-]+)"
                ))));
            }
        }
        for (i, n) in self.path.iter().enumerate() {
            if !self.inputs.contains_key(n) {
                return Err(Report::new(ExecError::Invalid(format!(
                    "path entry {n:?} is not an input"
                ))));
            }
            if self.path[..i].contains(n) {
                return Err(Report::new(ExecError::Invalid(format!(
                    "duplicate path entry {n:?}"
                ))));
            }
        }
        let mut seen = BTreeSet::new();
        for n in &self.outputs {
            if !seen.insert(n) {
                return Err(Report::new(ExecError::Invalid(format!(
                    "duplicate output {n:?}"
                ))));
            }
        }
        if self.argv.is_empty() {
            return Err(Report::new(ExecError::Invalid("empty argv".into())));
        }
        if self.kind.by_output() && self.outputs != ["out"] {
            return Err(Report::new(ExecError::Invalid(format!(
                "its kind ({}) has one output, `out`",
                self.kind.as_str()
            ))));
        }
        if self.kind != JobKind::Netbuild && !self.secrets.is_empty() {
            return Err(Report::new(ExecError::Invalid(
                "only a netbuild takes secrets: a build's output would depend on what its identity doesn't record".into(),
            )));
        }
        if let Some(n) = self.secrets.iter().find(|n| !secrets::valid_name(n)) {
            return Err(Report::new(ExecError::Invalid(format!(
                "invalid secret name {n:?} ([A-Za-z0-9._-]+, not starting with '.')"
            ))));
        }
        Ok(())
    }

    /// Everything the job depends on directly: inputs and base.
    pub fn all_refs(&self) -> Vec<Ref> {
        self.inputs
            .values()
            .flat_map(Input::refs)
            .chain([self.base.clone()])
            .collect()
    }
}

/// Unhashed execution hints (D-2).
#[derive(Clone, Debug, Default)]
pub struct Hints {
    pub job_id: Option<String>,
    /// Which jobs are alike, for estimates (D-53).
    pub group: Option<String>,
    pub limits: Limits,
    pub timeout: Option<Duration>,
    /// Extra strings that must not appear in outputs (project root, `$HOME`, …).
    pub forbidden: Vec<Forbidden>,
    /// The snapshot the job was started for (D-53).
    pub snapshot: Option<Snap>,
    /// Set to stop the job: it is killed and reported as [`Failure::Cancelled`] (D-53).
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Trace which files the job opens and executes (D-57): `accessed` in the record.
    pub trace: bool,
    /// How long a process must be provably deadlocked before the job is killed (D-82);
    /// `None` is [`deadlock::AFTER`].
    pub deadlock_after: Option<Duration>,
    /// A netbuild's expected output (D-83): from the graph or the lock. A different one
    /// is [`Failure::Mismatch`].
    pub expected: Option<Oh>,
    /// A job with a prelude (D-91): its parts, and the host to fork it from.
    pub fork: Option<ForkHint>,
    /// The reproducibility check that runs it again (D-93): its session, `check` in the
    /// record.
    pub check: Option<String>,
    /// Show it another CPU (D-209), unless it names its own (D-210). The job runs cold.
    pub cpu: Option<cpu::Shown>,
    /// An impure job's holes (D-197), as they are on this host.
    pub holes: Option<std::sync::Arc<Opened>>,
}

/// A job with a prelude (D-91): what `meta.fork` says, and the fork host to run it in. Without
/// a host, or whenever the host can't run it before the job's code starts, it runs cold;
/// the execution record says which, and why.
#[derive(Clone, Debug)]
pub struct ForkHint {
    pub fork: Fork,
    pub host: Option<std::sync::Arc<Host>>,
    /// Why it runs cold (when there is no host).
    pub cold: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Exit(i32),
    Signal(i32),
    /// Killed by the OOM killer: the memory limit was too small (D-32).
    OutOfMemory,
    /// It ran longer than its `timeout`, this long.
    Timeout(Duration),
    /// Cancelled: it is no longer wanted (D-53).
    Cancelled,
    /// A process of the job waited on a lock nothing can release (D-82): which one.
    Deadlock(String),
    /// The outputs could not be committed (capture, closure violation, …).
    Commit(String),
    /// A reference it read (D-62) changed while it ran: its result can't be trusted.
    InputChanged(String),
    /// A netbuild's output is not the expected one (D-83).
    Mismatch {
        expected: Oh,
        got: Oh,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Built {
        outputs: BTreeMap<String, Oh>,
        claim: ClaimOutcome,
    },
    Failed(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub ih: Ih,
    pub status: Status,
    pub usage: Usage,
    pub wall: Duration,
    /// Store-relative path of the execution record.
    pub record: String,
    pub stdout: Log,
    pub stderr: Log,
    /// Store-relative path of the kept failed outputs (`failed/<ih-prefix>/<attempt>`, D-79).
    pub failed: Option<String>,
    /// Captured absolute paths (at most [`xin_store::MAX_CAPTURES`]) and their total.
    pub captures: Vec<Capture>,
    pub captures_total: u64,
    /// A job with a prelude (D-91): `forked`, or `cold: <why>`.
    pub fork: Option<String>,
    /// What an impure job's `info` did (D-197).
    pub info: Option<Info>,
}

/// How a job's process ended.
#[derive(Clone, Copy, Debug)]
struct Exit {
    code: Option<i32>,
    signal: Option<i32>,
}

impl From<ExitStatus> for Exit {
    fn from(s: ExitStatus) -> Self {
        Exit {
            code: s.code(),
            signal: s.signal(),
        }
    }
}

/// Per-run sandbox setup shared by builds and `enter_failed`.
#[derive(Debug)]
pub(crate) struct Prepared {
    pub(crate) spec: SandboxSpec,
    pub(crate) closure: BTreeSet<Oh>,
    pub(crate) nix_closure: BTreeSet<NixPath>,
    _scratch: Stage,
    _etc: Stage,
    _cpuinfo: Option<Stage>,
}

impl Prepared {
    /// Give the sandbox the `/proc/cpuinfo` of the CPU it is shown (D-209). `CPUID` itself is
    /// [`cpu::pre_exec_hook`]'s.
    pub(crate) fn show(&mut self, store: &Store, shown: cpu::Shown) -> Result<()> {
        let st = dir_stage(store)?;
        let p = st.payload().join("cpuinfo");
        let text = fs::read_to_string("/proc/cpuinfo").pass()?;
        fs::write(&p, shown.cpuinfo(&text)).pass()?;
        self.spec.cpuinfo = Some(p);
        self._cpuinfo = Some(st);
        Ok(())
    }

    /// Open an impure job's holes (D-197).
    fn open(&mut self, holes: &Opened) -> Result<()> {
        if holes.holes.network {
            self.spec.net = true;
            let env = host_network(&self.spec.etc)?;
            self.spec.env.extend(env);
        }
        let env = holes.env.iter();
        self.spec
            .env
            .extend(env.map(|(k, v)| (k.into(), v.clone())));
        // From the host's store as it is: Nix keeps what the host uses.
        let roots: BTreeSet<&NixPath> = holes.paths.iter().filter_map(|p| p.nix.as_ref()).collect();
        for p in crate::nix::host_closure(&roots).pass()? {
            if !self.nix_closure.contains(&p) {
                let at = p.as_str().to_owned();
                self.spec.nix.push((p.as_path().to_owned(), at));
            }
        }
        for p in &holes.paths {
            // The closure has it.
            if p.at.starts_with("/nix/store") {
                continue;
            }
            // `/etc` is read-only when bwrap would make the place in it.
            if let Ok(rel) = p.at.strip_prefix("/etc") {
                let at = self.spec.etc.join(rel);
                if p.at.is_dir() {
                    fs::create_dir_all(&at).pass()?;
                } else {
                    fs::create_dir_all(at.parent().expect("a file in /etc")).pass()?;
                    fs::write(&at, "").pass()?;
                }
            }
            self.spec.host_paths.push((p.at.clone(), p.device));
        }
        Ok(())
    }
}

/// The inputs that are paths inside an output which it doesn't have (D-181, D-188): the job would
/// see a missing input. All of them, so that one run names them all.
fn not_inside(store: &Store, job: &BuildJob) -> Result<Vec<NotInside>> {
    let mut gone = Vec::new();
    for (input, i) in &job.inputs {
        for (nth, r) in i.refs().iter().enumerate() {
            let (root, of, sub) = match r {
                Ref::Inside(oh, sub) => (store.object_path(oh), oh.to_string(), sub),
                Ref::InsideNix(p, sub) => (store.nix_mount_source(p).pass()?, p.to_string(), sub),
                Ref::Object(_) | Ref::Nix(_) => continue,
            };
            if has_inside(&root, sub) {
                continue;
            }
            gone.push(NotInside {
                input: input.clone(),
                nth,
                place: match i {
                    Input::One(_) => input.clone(),
                    Input::List(_) => format!("{input}[{nth}]"),
                    Input::Labelled(m) => {
                        format!("{input}[{:?}]", m.keys().nth(nth).expect("as many labels"))
                    }
                },
                of,
                sub: sub.clone(),
            });
        }
    }
    Ok(gone)
}

/// Whether there is something at `root`/`sub`. Yes too if a directory on the way is a link that
/// leads nowhere here: into a Nix path that may be there only in the sandbox (an archived one).
fn has_inside(root: &Path, sub: &str) -> bool {
    if fs::symlink_metadata(root.join(sub)).is_ok() {
        return true;
    }
    let mut p = root.to_owned();
    let dirs = sub.rsplit_once('/').map_or("", |(d, _)| d);
    dirs.split('/').filter(|s| !s.is_empty()).any(|seg| {
        p.push(seg);
        p.is_symlink() && !p.exists()
    })
}

/// The sandbox that runs `argv` with what `job` has.
pub(crate) fn prepare(
    store: &Store,
    job: &BuildJob,
    nonce: &str,
    outputs: Vec<(String, PathBuf)>,
    limits: &Limits,
    argv: Vec<OsString>,
    interactive: bool,
) -> Result<Prepared> {
    let mirrored = BTreeSet::new();
    prepare_mirrored(
        store,
        job,
        nonce,
        outputs,
        limits,
        argv,
        interactive,
        &mirrored,
    )
}

/// [`prepare`], with the inputs named in `mirrored` where an extern's mirror has them (D-208).
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_mirrored(
    store: &Store,
    job: &BuildJob,
    nonce: &str,
    outputs: Vec<(String, PathBuf)>,
    limits: &Limits,
    argv: Vec<OsString>,
    interactive: bool,
    mirrored: &BTreeSet<String>,
) -> Result<Prepared> {
    let refs = job.all_refs();
    // In a shared store, nothing we mount may be collected meanwhile (D-42). GC closes
    // temp roots over `refs` and Nix references, so the direct ones suffice.
    store.protect(refs.iter().filter_map(Ref::object)).pass()?;
    store.protect_nix(refs.iter().filter_map(Ref::nix)).pass()?;
    let mut objects = Vec::new();
    let mut nix_roots = Vec::new();
    for r in refs {
        match r {
            Ref::Object(oh) if store.available(&oh) => objects.push(oh),
            Ref::Object(oh) => {
                return Err(Report::new(ExecError::Invalid(format!(
                    "{oh} is not available in this store"
                ))));
            }
            Ref::Inside(oh, _) if store.available(&oh) => objects.push(oh),
            Ref::Inside(oh, _) => {
                return Err(Report::new(ExecError::Invalid(format!(
                    "{oh} is not available in this store"
                ))));
            }
            Ref::Nix(p) | Ref::InsideNix(p, _) if store.nix_available(&p) => nix_roots.push(p),
            Ref::Nix(p) | Ref::InsideNix(p, _) => {
                return Err(Report::new(ExecError::Invalid(format!(
                    "Nix path {p} is not imported into this store (resolve its nix node first)"
                ))));
            }
        }
    }
    let gone = not_inside(store, job)?;
    if !gone.is_empty() {
        return Err(Report::new(ExecError::NotInside(gone)));
    }
    let closure = store.closure(objects).pass()?;
    // Runtime Nix dependencies of xin objects come along too.
    for oh in &closure {
        nix_roots.extend(store.nix_refs(oh).pass()?);
    }
    let nix_closure = store.nix_closure(nix_roots).pass()?;
    crate::nix::ensure_available(store, &nix_closure).pass()?;
    let scratch = dir_stage(store)?;
    let etc = dir_stage(store)?;
    for (name, content) in bwrap::etc_files() {
        let p = etc.payload().join(name);
        fs::write(&p, content).pass()?;
    }
    let xin_etc = etc.payload().join("xin");
    fs::create_dir(&xin_etc).pass()?;
    let mut env = match job.kind {
        JobKind::Netbuild => host_network(&etc.payload())?,
        _ => Vec::new(),
    };

    let mut described: BTreeMap<String, DescribedInput> = BTreeMap::new();
    for (name, input) in &job.inputs {
        let (val, json) = input.render(mirrored.contains(name).then_some(name));
        let many = !matches!(input, Input::One(_));
        if many && !job.list_env {
            described.insert(name.clone(), json);
            continue; // D-71: only in $XIN_INPUTS
        }
        env.push((format!("in_{name}").into(), val));
        if let Input::Labelled(m) = input {
            let labels: Vec<&str> = m.keys().map(String::as_str).collect();
            env.push((format!("in_{name}_labels").into(), labels.join(" ").into()));
        }
        described.insert(name.clone(), json);
    }
    fs::write(
        xin_etc.join("inputs.json"),
        to_value(&described).pass::<StoreError>().pass()?.pretty(),
    )
    .pass()?;
    // A script runs from a file, so its length doesn't count against the command line (D-71).
    // Its arguments follow (D-134).
    let bytes: Vec<Vec<u8>> = argv.iter().map(|a| a.as_bytes().to_vec()).collect();
    let argv = match split_script(&bytes) {
        Some((script, args)) => {
            fs::write(xin_etc.join("script"), script).pass()?;
            SCRIPT_PREFIX[..4]
                .iter()
                .map(|p| p.to_vec())
                .chain([SCRIPT_FILE.as_bytes().to_vec()])
                .chain(args.iter().cloned())
                .map(OsString::from_vec)
                .collect()
        }
        None => argv,
    };
    fs::write(xin_etc.join("rerun"), shell_script(&job.argv)).pass()?;
    env.push(("XIN_INPUTS".into(), INPUTS_FILE.into()));
    env.push(("XIN_ROOT".into(), format!("/xin-{nonce}/o").into()));
    for name in &job.outputs {
        env.push((format!("out_{name}").into(), format!("../{name}").into()));
    }
    if !limits.cpus.is_empty() {
        env.extend(cores_env(limits.cpus.len()));
    }
    for (k, v) in &job.env {
        env.push((k.into(), OsString::from_vec(v.clone())));
    }
    check_sizes(&env, &argv)?;

    let objects: Vec<(PathBuf, String)> = closure
        .iter()
        .map(|oh| store.mount(oh).pass())
        .collect::<Result<_>>()?;
    let nix = nix_closure
        .iter()
        .map(|p| Ok((store.nix_mount_source(p).pass()?, p.as_str().to_owned())))
        .collect::<Result<_>>()?;
    let mut path: Vec<String> = job
        .path
        .iter()
        .flat_map(|n| job.inputs[n].refs())
        .map(|r| r.bin_dir(nonce))
        .collect();
    let (base, bin_sh) = match &job.base {
        Ref::Object(oh) => {
            path.push("/xin-base/bin".into());
            (
                Some(store.mount_source(oh).pass()?),
                "/xin-base/bin/sh".to_owned(),
            )
        }
        Ref::Nix(p) => {
            path.push(format!("{p}/bin"));
            (None, format!("{p}/bin/sh"))
        }
        Ref::Inside(..) | Ref::InsideNix(..) => {
            return Err(Report::new(ExecError::Invalid(format!(
                "the base is {}: a base is a whole object",
                job.base.describe_short()
            ))));
        }
    };
    let spec = SandboxSpec {
        nonce: nonce.to_owned(),
        objects,
        base,
        bin_sh: Some(bin_sh),
        nix,
        path: path.join(":"),
        mirror: None,
        outputs,
        scratch: scratch.payload(),
        etc: etc.payload(),
        env,
        argv,
        interactive,
        net: job.kind == JobKind::Netbuild,
        secrets: vec![],
        fork_host: None,
        host_paths: vec![],
        cpuinfo: None,
    };
    Ok(Prepared {
        spec,
        closure,
        nix_closure,
        _scratch: scratch,
        _etc: etc,
        _cpuinfo: None,
    })
}

/// What a job with the host's network gets with it (D-83): the host's name resolution and
/// certificates, written into `etc`, and its proxies.
fn host_network(etc: &Path) -> Result<Vec<(OsString, OsString)>> {
    let mut env = Vec::new();
    if let Ok(r) = fs::read("/etc/resolv.conf") {
        fs::write(etc.join("resolv.conf"), r).pass()?;
    }
    if let Some(ca) = bwrap::host_ca_bundle() {
        let at = etc.join(bwrap::CA_BUNDLE.trim_start_matches("/etc/"));
        fs::create_dir_all(at.parent().expect("a file in a directory")).pass()?;
        fs::copy(&ca, &at).pass()?;
        env.push(("SSL_CERT_FILE".into(), bwrap::CA_BUNDLE.into()));
    }
    for k in bwrap::PROXY_VARS {
        if let Some(v) = std::env::var_os(k) {
            env.push((k.into(), v));
        }
    }
    Ok(env)
}

/// What tells a job how many CPUs it has.
pub(crate) fn cores_env(n: usize) -> impl Iterator<Item = (OsString, OsString)> {
    [
        "XIN_CORES",
        "OMP_NUM_THREADS",
        "MKL_NUM_THREADS",
        "OPENBLAS_NUM_THREADS",
    ]
    .into_iter()
    .map(move |k| (k.into(), n.to_string().into()))
}

/// One memfd per secret, holding its value, read from the start (D-97). Close-on-exec.
fn secret_memfds(values: &[Secret]) -> Result<Vec<std::os::fd::OwnedFd>> {
    use std::io::{Seek, Write};
    values
        .iter()
        .map(|s| {
            let fd = rustix::fs::memfd_create("xin-secret", rustix::fs::MemfdFlags::CLOEXEC)
                .map_err(|e| ExecError::Process {
                    what: "memfd_create for a secret".into(),
                    source: e.into(),
                })?;
            let mut f = std::fs::File::from(fd);
            f.write_all(s.value())
                .and_then(|()| f.rewind())
                .map_err(io_ctx("writing a secret to its memfd"))?;
            Ok(f.into())
        })
        .collect()
}

/// Hands the secrets' memfds to bwrap (D-97). They are close-on-exec, so that no other job's
/// process inherits them; this clears the flag in bwrap's process only.
fn pass_secrets(cmd: &mut Command, spec: &SandboxSpec) {
    if spec.secrets.is_empty() {
        return;
    }
    let fds: Vec<i32> = spec.secrets.iter().map(|(_, fd)| *fd).collect();
    // SAFETY: fcntl(2) is async-signal-safe, and the closure allocates nothing.
    unsafe {
        cmd.pre_exec(move || {
            for fd in &fds {
                if libc::fcntl(*fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        })
    };
}

/// Whether the file at `p` holds a secret's value, read in pieces (a failed download may be
/// large).
fn file_holds(p: &Path, values: &[Secret]) -> Result<bool> {
    let keep = values.iter().map(|s| s.value().len()).max().unwrap_or(1) - 1;
    let mut f = fs::File::open(p).pass()?;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut chunk).pass()?;
        if n == 0 {
            return Ok(false);
        }
        buf.extend_from_slice(&chunk[..n]);
        if values
            .iter()
            .any(|s| memchr::memmem::find(&buf, s.value()).is_some())
        {
            return Ok(true);
        }
        let cut = buf.len().saturating_sub(keep);
        buf.drain(..cut);
    }
}

/// Whether a file of the outputs holds a secret's value (D-97).
fn holds_secret(stages: &[(String, Stage)], values: &[Secret]) -> Result<bool> {
    fn walk(dir: &Path, values: &[Secret]) -> Result<bool> {
        for e in fs::read_dir(dir).pass()? {
            let e = e.pass()?;
            let ty = e.file_type().pass()?;
            let p = e.path();
            let hit = if ty.is_dir() {
                walk(&p, values)?
            } else if ty.is_symlink() {
                let t = fs::read_link(&p).pass()?;
                let t = t.as_os_str().as_bytes();
                values
                    .iter()
                    .any(|s| memchr::memmem::find(t, s.value()).is_some())
            } else if ty.is_file() {
                file_holds(&p, values)?
            } else {
                false
            };
            if hit {
                return Ok(true);
            }
        }
        Ok(false)
    }
    if values.is_empty() {
        return Ok(false);
    }
    for (_, st) in stages {
        if walk(&st.payload(), values)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Run one build job in the sandbox and commit its outputs to `store`.
pub fn run_build(
    store: &Store,
    sup: &Supervisor,
    job: &BuildJob,
    hints: &Hints,
) -> Result<Outcome> {
    run_build_into(store, store, sup, job, hints)
}

/// Run one build job with the inputs of `store` and commit its outputs to `target`, an
/// attached store (placement, D-43). The outputs are staged in `target`, so committing
/// them is a rename on its filesystem; what they reference is copied there first (D-10).
/// The realisation is claimed in `target`, and `store` gets glue stubs for the outputs.
/// The execution record, logs and a failed attempt stay in `store`.
pub fn run_build_into(
    store: &Store,
    target: &Store,
    sup: &Supervisor,
    job: &BuildJob,
    hints: &Hints,
) -> Result<Outcome> {
    job.validate()?;
    let placed = target.header().store_id != store.header().store_id;
    // A netbuild's recipe hash is not its IH (D-83): that is known once the output is,
    // from the graph or the lock, or after the run.
    let recipe_ih = store.put_recipe(&job.recipe()).pass()?;
    let shown = job.shown()?.or(hints.cpu);
    let mut ih = match (job.kind.by_output(), hints.expected) {
        (true, Some(oh)) => job.kind.ih(&oh),
        _ => recipe_ih,
    };
    // A job with a prelude forks from its host if it can (D-91); otherwise, and when the
    // host can't take it, it runs cold, and the record says why.
    let fork = match &hints.fork {
        Some(f) => {
            let why = if placed {
                Some("its outputs go to another store")
            } else if hints.trace {
                Some("it is traced")
            } else if shown.is_some() && job.cpu.is_none() {
                // The host's prelude has seen the whole CPU.
                Some("it is shown another CPU (xin check --vary-cpu)")
            } else {
                None
            };
            match (why, &f.host) {
                (Some(w), _) => Some((f, None, Some(w.to_owned()))),
                (None, Some(h)) => Some((f, Some(h.clone()), None)),
                (None, None) => Some((
                    f,
                    None,
                    Some(f.cold.clone().unwrap_or_else(|| "no host".into())),
                )),
            }
        }
        None => None,
    };
    let host = fork.as_ref().and_then(|(_, h, _)| h.clone());
    let nonce = host
        .as_ref()
        .map_or_else(|| random_hex(8), |h| h.nonce().to_owned());

    let out_stages: Vec<(String, Stage)> = job
        .outputs
        .iter()
        .map(|n| Ok((n.clone(), dir_stage(target)?)))
        .collect::<Result<_>>()?;
    let argv = job
        .argv
        .iter()
        .map(|a| OsString::from_vec(a.clone()))
        .collect();
    let outputs = out_stages
        .iter()
        .map(|(n, st)| (n.clone(), st.payload()))
        .collect();
    let mut prep = prepare(store, job, &nonce, outputs, &hints.limits, argv, false)?;
    // D-97: the values come from the user's sources only now that the job runs. bwrap reads
    // each from a memfd into its tmpfs root.
    let secret_values: Vec<Secret> = job
        .secrets
        .iter()
        .map(|n| secrets::resolve(n).pass())
        .collect::<Result<_>>()?;
    let secret_fds = secret_memfds(&secret_values)?;
    prep.spec.secrets = secret_values
        .iter()
        .zip(&secret_fds)
        .map(|(s, fd)| (s.name.clone(), fd.as_raw_fd()))
        .collect();
    if let Some(shown) = shown {
        prep.show(store, shown)?;
    }
    let mut info = None;
    if let Some(holes) = &hints.holes {
        prep.open(holes)?;
        if let Some(command) = &holes.holes.info {
            info = Some(run_info(store, sup, &prep.spec, command, hints)?);
        }
    }

    let logs = dir_stage(store)?;
    let (stdout_p, stderr_p) = (logs.payload().join("stdout"), logs.payload().join("stderr"));
    let mut limits = hints.limits.clone();
    if shown.is_some() && host.is_none() {
        // The supervisor (D-209) is one more process. (A forked job's is the host's.)
        limits.pids = limits.pids.map(|n| n + 1);
    }
    let cg = sup.job(&random_hex(8), &limits).pass()?;
    let open_log =
        |p: &Path| -> Result<std::fs::File> { Ok(fs::File::create(p).pass()?.into_file()) };
    let fork_outcome = fork.as_ref().map(|(_, _, why)| {
        why.as_ref()
            .map_or_else(|| "forked".to_owned(), |w| format!("cold: {w}"))
    });
    let start_wall = Timestamp::now();
    let start = Instant::now();
    let mut ran = None;
    if let (Some((f, _, _)), Some(h)) = (&fork, &host) {
        let (out, err) = (open_log(&stdout_p)?, open_log(&stderr_p)?);
        let args = split_script(&job.argv).map_or(&[][..], |(_, a)| a);
        match run_forked(h, &f.fork, args, &prep, &cg, [&out, &err], hints, start)? {
            Ok(r) if matches!(r.1, Some(Failure::Deadlock(_))) => {
                // A deadlock in a forked job may be the fork's doing: the host forks no more,
                // and the job runs cold (D-82). If it deadlocks again, it is its own.
                h.poison();
                cg.kill_and_wait(Duration::from_secs(10)).pass()?;
                return run_build_into(
                    store,
                    target,
                    sup,
                    job,
                    &cold(hints, "it deadlocked in the fork host"),
                );
            }
            Ok(r) => ran = Some(r),
            Err(why) => {
                cg.kill_and_wait(Duration::from_secs(10)).pass()?;
                return run_build_into(store, target, sup, job, &cold(hints, &why));
            }
        }
    }
    let mut tracer = None;
    let (exit, stopped) = match ran {
        Some(r) => r,
        None => {
            let args = bwrap::args(&prep.spec);
            check_total(&args)?;
            let mut cmd = Command::new("bwrap");
            cmd.args(args)
                .stdin(Stdio::null())
                .stdout(open_log(&stdout_p)?)
                .stderr(open_log(&stderr_p)?)
                // A process group of its own: the terminal's Ctrl-C is for xin, which cancels
                // the job (it would die of the signal, and look like it failed).
                .process_group(0);
            let hook = cg.pre_exec_hook().pass()?;
            // SAFETY: the hook only calls write(2) and sched_setaffinity(2).
            unsafe { cmd.pre_exec(hook) };
            if let Some(shown) = shown {
                // After the cgroup's: the supervisor is one of the job's processes, on its CPUs.
                // SAFETY: the hook only makes system calls.
                unsafe { cmd.pre_exec(cpu::pre_exec_hook(shown)) };
            }
            pass_secrets(&mut cmd, &prep.spec);
            if hints.trace {
                let t = Tracer::start().pass()?;
                // SAFETY: prctl(2), seccomp(2), sendmsg(2) and close(2). It runs last: the calls
                // it traces wait for the tracer thread from then on.
                unsafe { cmd.pre_exec(t.pre_exec_hook()) };
                tracer = Some(t);
            }
            run_cold(cmd, &mut tracer, &cg, hints, start)?
        }
    };
    let wall = start.elapsed();
    // Sealing requires that no process of the job survives (D-28 step 2).
    cg.kill_and_wait(Duration::from_secs(10)).pass()?;
    let usage = cg.usage().pass()?;
    drop(cg);
    let accessed = match tracer {
        Some(t) => accessed(&t.finish().pass()?, job, &prep, &nonce),
        None => Value::Null,
    };

    drop(secret_fds);
    // D-97: no secret goes into the store with the logs.
    let redactor = Redactor::new(&secret_values);
    redactor.redact_file(&stdout_p).pass()?;
    redactor.redact_file(&stderr_p).pass()?;
    let stdout = store.put_log_file(&stdout_p).pass()?;
    let stderr = store.put_log_file(&stderr_p).pass()?;

    let mut failure = if stopped == Some(Failure::Cancelled) {
        stopped
    } else if usage.oom_kills > 0 {
        Some(Failure::OutOfMemory)
    } else if stopped.is_some() {
        stopped
    } else if let Some(code) = exit.code {
        (code != 0).then_some(Failure::Exit(code))
    } else {
        Some(Failure::Signal(exit.signal.unwrap_or(0)))
    };

    // The data of references can change underneath a running job (D-62).
    if failure.is_none() {
        for oh in prep.closure.iter().filter(|o| store.is_reference(o)) {
            if let Some(c) = store.reference_changed(oh).pass()? {
                let at = c.path.display();
                failure = Some(Failure::InputChanged(format!(
                    "{at} changed while the job ran: {}\n{}",
                    c.describe(),
                    c.details().join("\n")
                )));
                break;
            }
        }
    }

    // Commit outputs (only on success).
    let mut outputs = BTreeMap::new();
    let (mut captures, mut captures_total) = (Vec::new(), 0);
    if failure.is_none() {
        let mut forbidden = vec![
            Forbidden::new("sandbox root", format!("/xin-{nonce}").into_bytes()),
            Forbidden::new("store root", store.root().as_os_str().as_bytes().to_vec()),
        ];
        if placed {
            forbidden.push(Forbidden::new(
                "store root",
                target.root().as_os_str().as_bytes().to_vec(),
            ));
        }
        forbidden.extend(hints.forbidden.iter().cloned());
        // D-97: a secret in an output fails the job; redacting would change the content.
        forbidden.extend(
            secret_values
                .iter()
                .map(|s| Forbidden::secret(&s.name, s.value().to_vec())),
        );
        let scan = ScanSpec {
            candidates: prep.closure.iter().map(|oh| oh.digest).collect(),
            nix: prep
                .nix_closure
                .iter()
                .map(|p| (p.hash_part(), p.clone()))
                .collect(),
            forbidden,
        };
        // The Nix paths the outputs may reference must be imported in the target.
        if placed && let Err(e) = import_nix_into(store, target, job, &prep.closure) {
            failure = Some(Failure::Commit(format!(
                "placing into store {}: {e}",
                target.root().display()
            )));
        }
        // D-164: a file passed on from an input is shared with it, not kept twice.
        let inputs: Vec<Oh> = job.all_refs().iter().filter_map(Ref::object).collect();
        for (name, st) in out_stages.iter().filter(|_| failure.is_none()) {
            match target.commit_from(st, &scan, store, &inputs) {
                Ok(c) => {
                    outputs.insert(name.clone(), c.oh);
                }
                Err(e) => {
                    if let StoreError::Capture { captures: c, total } = e.current_context() {
                        captures = c.clone();
                        captures_total = *total;
                    }
                    failure = Some(Failure::Commit(format!("output {name}: {e}")));
                    break;
                }
            }
        }
    }
    if job.kind.by_output() && failure.is_none() {
        let got = outputs["out"];
        match hints.expected {
            Some(expected) if expected != got => {
                failure = Some(Failure::Mismatch { expected, got })
            }
            _ => ih = job.kind.ih(&got),
        }
    }

    // Keep what the failed job left behind, for `xin job enter`.
    let mut failed = None;
    // Not one that holds a secret (D-97): it would stay on disk.
    if failure.as_ref().is_some_and(|f| *f != Failure::Cancelled)
        && !holds_secret(&out_stages, &secret_values)?
    {
        let attempt = format!("{}-{}", unix_now(), random_hex(4));
        for (name, st) in out_stages {
            failed = Some(store.keep_failed(st, &recipe_ih, &attempt, &name).pass()?);
        }
        if let Some(rel) = &failed {
            store.link_failed_logs(rel, &stdout, &stderr).pass()?;
        }
    }

    let record = exec_record(&ExecInfo {
        ih: &ih,
        hints,
        shown,
        cores_method: sup.cores_method(),
        usage: &usage,
        wall,
        start: start_wall,
        failure: &failure,
        outputs: &outputs,
        stdout,
        stderr,
        failed: failed.as_deref(),
        captures: &captures,
        captures_total,
        accessed,
        secrets: &job.secrets,
        fork: match (&hints.fork, &fork_outcome) {
            (Some(f), Some(o)) => Some(ForkRef {
                host: HostSpec::of(job, &f.fork, hints.limits.cpus.len()).identity(),
                id: &f.fork.host,
                outcome: o,
            }),
            _ => None,
        },
    });
    let record = match record {
        Value::Object(mut m) if job.kind.by_output() => {
            m.insert("kind".into(), Value::str(job.kind.as_str()));
            m.insert("recipe".into(), Value::id(recipe_ih));
            Value::Object(m)
        }
        r => r,
    };
    let record = match (record, &hints.holes) {
        (Value::Object(mut m), Some(holes)) => {
            m.insert("holes".into(), holes.record(info.as_ref()));
            Value::Object(m)
        }
        (r, _) => r,
    };
    let record_path = store.put_exec_record(&ih, &record).pass()?;

    let status = match failure {
        Some(f) => Status::Failed(f),
        None if placed => {
            target.put_recipe(&job.recipe()).pass()?;
            if job.kind.by_output() {
                target
                    .put_recipe(&job.kind.identity(&outputs["out"]))
                    .pass()?;
            }
            let claim = target.claim(&ih, &outputs, None).pass()?;
            let outs: Vec<Oh> = outputs.values().copied().collect();
            if !store.glue_closure(target, &outs).pass()? {
                return Err(Report::new(ExecError::Invalid(format!(
                    "outputs placed into {} vanished",
                    target.root().display()
                ))));
            }
            Status::Built { outputs, claim }
        }
        None => {
            if job.kind.by_output() {
                store
                    .put_recipe(&job.kind.identity(&outputs["out"]))
                    .pass()?;
            }
            let claim = store.claim(&ih, &outputs, Some(&record_path)).pass()?;
            Status::Built { outputs, claim }
        }
    };
    Ok(Outcome {
        ih,
        status,
        usage,
        wall,
        record: record_path,
        stdout,
        stderr,
        failed,
        captures,
        captures_total,
        fork: fork_outcome,
        info,
    })
}

/// How long an `info` command may take, and how much of its output is recorded.
const INFO_TIMEOUT: Duration = Duration::from_secs(60);
const INFO_OUTPUT: usize = 64 << 10;

/// Run an impure job's `info` command (D-197) in the job's sandbox, but with outputs and a
/// `/tmp` of its own: it leaves nothing for the job.
fn run_info(
    store: &Store,
    sup: &Supervisor,
    job: &SandboxSpec,
    command: &str,
    hints: &Hints,
) -> Result<Info> {
    let mut spec = job.clone();
    let scratch = dir_stage(store)?;
    spec.scratch = scratch.payload();
    let mut stages = Vec::new();
    for (_, path) in &mut spec.outputs {
        let st = dir_stage(store)?;
        *path = st.payload();
        stages.push(st);
    }
    spec.argv = SCRIPT_PREFIX
        .iter()
        .map(|p| OsString::from_vec(p.to_vec()))
        .chain([command.into()])
        .collect();
    let args = bwrap::args(&spec);
    check_total(&args)?;
    let log = dir_stage(store)?;
    let out_path = log.payload().join("out");
    let out = fs::File::create(&out_path).pass()?.into_file();
    let cg = sup.job(&random_hex(8), &hints.limits).pass()?;
    let mut cmd = Command::new("bwrap");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(out.try_clone().map_err(io_ctx("info's output"))?)
        .stderr(out)
        .process_group(0);
    let hook = cg.pre_exec_hook().pass()?;
    // SAFETY: the hook only calls write(2) and sched_setaffinity(2).
    unsafe { cmd.pre_exec(hook) };
    let limits = Hints {
        timeout: Some(INFO_TIMEOUT),
        cancel: hints.cancel.clone(),
        ..Default::default()
    };
    let (exit, stopped) = run_cold(cmd, &mut None, &cg, &limits, Instant::now())?;
    cg.kill_and_wait(Duration::from_secs(10)).pass()?;
    let status = match (stopped, exit) {
        (Some(Failure::Timeout(_)), _) => format!("took longer than {}s", INFO_TIMEOUT.as_secs()),
        (Some(Failure::Cancelled), _) => "cancelled".to_owned(),
        (Some(Failure::Deadlock(d)), _) => format!("deadlocked: {d}"),
        (Some(f), _) => format!("{f:?}"),
        (None, Exit { code: Some(0), .. }) => "ok".to_owned(),
        (None, Exit { code: Some(c), .. }) => format!("exit code {c}"),
        (None, Exit { signal, .. }) => format!("killed by signal {}", signal.unwrap_or(0)),
    };
    let mut head = Vec::new();
    io::Read::read_to_end(
        &mut io::Read::take(fs::File::open(&out_path).pass()?, INFO_OUTPUT as u64),
        &mut head,
    )
    .pass()?;
    Ok(Info {
        status,
        output: String::from_utf8_lossy(&head).into_owned(),
    })
}

/// `hints` for running the job cold after its host couldn't take it.
fn cold(hints: &Hints, why: &str) -> Hints {
    let mut h = hints.clone();
    if let Some(f) = &mut h.fork {
        f.host = None;
        f.cold = Some(why.to_owned());
    }
    h
}

/// Run a job's sandbox (bwrap) and wait for it: until it exits, or is cancelled, runs out of
/// timeout or deadlocks (then it is killed).
fn run_cold(
    mut cmd: Command,
    tracer: &mut Option<Tracer>,
    cg: &JobCgroup,
    hints: &Hints,
    start: Instant,
) -> Result<(Exit, Option<Failure>)> {
    let spawned = cmd.spawn();
    if let Some(t) = tracer {
        t.spawned();
    }
    let mut child = spawned.map_err(io_ctx("spawning bwrap"))?;
    let mut watchdog = deadlock::Watchdog::new(hints.deadlock_after.unwrap_or(deadlock::AFTER));
    loop {
        if let Some(st) = child.try_wait().map_err(io_ctx("waiting for bwrap"))? {
            return Ok((st.into(), None));
        }
        if let Some(stopped) = should_stop(hints, start, &mut watchdog, cg)? {
            cg.kill_and_wait(Duration::from_secs(10)).pass()?;
            return Ok((
                child.wait().map_err(io_ctx("waiting for bwrap"))?.into(),
                Some(stopped),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether a running job must be stopped, and why.
fn should_stop(
    hints: &Hints,
    start: Instant,
    watchdog: &mut deadlock::Watchdog,
    cg: &JobCgroup,
) -> Result<Option<Failure>> {
    let cancelled = hints
        .cancel
        .as_ref()
        .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    Ok(if cancelled {
        Some(Failure::Cancelled)
    } else if let Some(t) = hints.timeout.filter(|t| start.elapsed() > *t) {
        Some(Failure::Timeout(t))
    } else {
        watchdog
            .poll(|| cg.procs())
            .pass()?
            .map(|s| Failure::Deadlock(s.describe()))
    })
}

/// Run a job in its fork host (D-91) and wait for it, as [`run_cold`] does. `Err(why)`: the
/// host couldn't run it before any of its code ran (or went away while it ran): it runs
/// cold instead.
#[allow(clippy::too_many_arguments)]
fn run_forked(
    host: &Host,
    fork: &Fork,
    args: &[Vec<u8>],
    prep: &Prepared,
    cg: &JobCgroup,
    logs: [&std::fs::File; 2],
    hints: &Hints,
    start: Instant,
) -> Result<std::result::Result<(Exit, Option<Failure>), String>> {
    use std::os::fd::AsFd;
    use std::sync::mpsc::RecvTimeoutError;
    if host.phase() != Phase::Ready {
        return Ok(Err(format!("the host is not ready: {}", host.phase())));
    }
    host::write_parts(&prep.spec.scratch, fork)?;
    let procs = cg.procs_fd().pass()?;
    let (_, events) = match host.submit(
        &prep.spec,
        &host::body_word(fork),
        args,
        procs.as_fd(),
        cg.affinity(),
        [logs[0].as_fd(), logs[1].as_fd()],
    )? {
        Ok(x) => x,
        Err(why) => return Ok(Err(why)),
    };
    let mut watchdog = deadlock::Watchdog::new(hints.deadlock_after.unwrap_or(deadlock::AFTER));
    let mut stopped: Option<(Failure, Instant)> = None;
    loop {
        match events.recv_timeout(Duration::from_millis(20)) {
            Ok(Event::Started) => {}
            Ok(Event::Exit { code, signal }) => {
                return Ok(Ok((Exit { code, signal }, stopped.map(|s| s.0))));
            }
            Ok(Event::Failed(e)) => {
                return Ok(Err(format!("setting it up in the fork host failed: {e}")));
            }
            Ok(Event::Gone(why)) => {
                if let Some((f, _)) = stopped {
                    // Killed by us: what the host says no longer matters.
                    return Ok(Ok((
                        Exit {
                            code: None,
                            signal: Some(9),
                        },
                        Some(f),
                    )));
                }
                return Ok(Err(format!("the fork host went away ({why})")));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Ok(Err("the fork host went away".into()));
            }
        }
        match &stopped {
            None => {
                if let Some(f) = should_stop(hints, start, &mut watchdog, cg)? {
                    cg.kill_and_wait(Duration::from_secs(10)).pass()?;
                    stopped = Some((f, Instant::now()));
                }
            }
            // The host reaps the child and says so; if it doesn't, the job ended anyway.
            Some((f, at)) if at.elapsed() > Duration::from_secs(10) => {
                return Ok(Ok((
                    Exit {
                        code: None,
                        signal: Some(9),
                    },
                    Some(f.clone()),
                )));
            }
            Some(_) => {}
        }
    }
}

/// Import into `target` the Nix paths a placed job's outputs may reference: the job's own
/// Nix inputs and the Nix references of its object closure (D-43). Rooted, like a
/// resolve (D-14); paths already imported there are skipped.
fn import_nix_into(
    store: &Store,
    target: &Store,
    job: &BuildJob,
    closure: &BTreeSet<Oh>,
) -> Result<(), Report<crate::NixError>> {
    let mut paths: BTreeSet<NixPath> = job
        .all_refs()
        .into_iter()
        .filter_map(|r| r.nix().cloned())
        .collect();
    for oh in closure {
        paths.extend(store.nix_refs(oh).pass()?);
    }
    let missing: Vec<NixPath> = paths
        .into_iter()
        .filter(|p| !target.nix_available(p))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    crate::nix::import_rooted(target, &missing)
}

/// Re-create the sandbox of a failed attempt (`failed/<ih-prefix>/<attempt>`, D-79), with its
/// outputs mounted **writable** from the kept failure, and run `argv` in it
/// (default: an interactive shell). The job's own command is in `/etc/xin/rerun`.
pub fn enter_failed(
    store: &Store,
    sup: &Supervisor,
    failed: &str,
    argv: Option<Vec<OsString>>,
) -> Result<ExitStatus> {
    let bad = || {
        ExecError::Invalid(format!(
            "not a failed attempt: {failed:?} (expected failed/<ih-prefix>/<attempt>)"
        ))
    };
    let mut parts = failed.trim_end_matches('/').split('/');
    let (Some("failed"), Some(name), Some(_attempt), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Report::new(bad()));
    };
    let ih = store.failed_ih(name).pass()?.ok_or_else(bad)?;
    let job = stored_job(store, &ih)?;
    let dir = store.root().join(failed);
    let mut outputs = Vec::new();
    for name in &job.outputs {
        let p = dir.join(name);
        if !p.exists() {
            fs::create_dir(&p).pass()?;
        }
        outputs.push((name.clone(), p));
    }
    if argv.is_none() {
        eprintln!(
            "xin: entering failed attempt {failed}\n     outputs are writable; the job's command is in {RERUN_FILE} (`sh {RERUN_FILE}`)"
        );
    }
    let holes = last_holes(store, &ih)?;
    let label = format!("failed {name}");
    enter(store, sup, &job, outputs, &label, argv, holes)
}

/// The holes the last run of `ih` was given (D-197): a recipe doesn't have them.
fn last_holes(store: &Store, ih: &Ih) -> Result<Holes> {
    let records = store.exec_records(ih).pass()?;
    let mut last = records.iter().rev();
    Ok(last
        .find_map(|(_, r)| Opened::declared_in(r))
        .unwrap_or_default())
}

/// The job a recipe in `d/` describes.
/// The job behind `ih`: its recipe in `d/`; for a netbuild or impure job (whose `d/` entry is its identity,
/// D-83), the recipe its latest run here recorded.
pub fn stored_job(store: &Store, ih: &Ih) -> Result<BuildJob> {
    let missing = || ExecError::Invalid(format!("the recipe of {ih} is not in this store"));
    let v = store.recipe(ih).pass()?.ok_or_else(missing)?;
    let is_identity = matches!(&v, Value::Object(m) if !m.contains_key("builder")
        && matches!(m.get("kind"), Some(Value::Str(k)) if JobKind::parse(k).is_some_and(JobKind::by_output)));
    if !is_identity {
        return BuildJob::from_recipe(&v);
    }
    let recipe = store
        .exec_records(ih)
        .pass()?
        .into_iter()
        .rev()
        .find_map(|(_, rec)| match rec {
            Value::Object(m) => match m.get("recipe") {
                Some(Value::Str(r)) => Ih::parse(r).ok(),
                _ => None,
            },
            _ => None,
        });
    let Some(recipe) = recipe else {
        return Err(Report::new(ExecError::Invalid(format!(
            "{ih} is identified by its output, and didn't run in this store: its recipe is not known here"
        ))));
    };
    BuildJob::from_recipe(&store.recipe(&recipe).pass()?.ok_or_else(missing)?)
}

/// Re-create the sandbox of a built job, with **writable copies** of its outputs in a temporary
/// directory (removed afterwards), and run `argv` in it (default: an interactive shell).
/// Nothing done there changes the job's result.
pub fn enter_built(
    store: &Store,
    sup: &Supervisor,
    ih: &Ih,
    built: &BTreeMap<String, Oh>,
    argv: Option<Vec<OsString>>,
) -> Result<ExitStatus> {
    let job = stored_job(store, ih)?;
    let scratch = dir_stage(store)?;
    let mut outputs = Vec::new();
    for name in &job.outputs {
        let p = scratch.payload().join(name);
        match built.get(name) {
            Some(oh) => copy_writable(&store.object_path(oh), &p)?,
            None => fs::create_dir(&p).pass()?,
        }
        outputs.push((name.clone(), p));
    }
    if argv.is_none() {
        eprintln!(
            "xin: entering a copy of {}'s sandbox\n     outputs are writable copies, removed on exit; the job's command is in {RERUN_FILE} (`sh {RERUN_FILE}`)",
            &ih.digest.to_hex()[..12]
        );
    }
    // The stage (and the copies in it) is removed when it goes out of scope.
    enter(
        store,
        sup,
        &job,
        outputs,
        &format!("copy {}", &ih.digest.to_hex()[..12]),
        argv,
        last_holes(store, ih)?,
    )
}

/// Copy a store object (read-only) to `to`, owner-writable.
fn copy_writable(from: &Path, to: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(from).pass()?;
    if meta.file_type().is_symlink() {
        fs_err::os::unix::fs::symlink(fs::read_link(from).pass()?, to).pass()?;
    } else if meta.is_dir() {
        fs::create_dir(to).pass()?;
        for e in fs::read_dir(from).pass()? {
            let e = e.pass()?;
            copy_writable(&e.path(), &to.join(e.file_name()))?;
        }
        fs::set_permissions(
            to,
            std::fs::Permissions::from_mode(meta.permissions().mode() | 0o700),
        )
        .pass()?;
    } else {
        fs::copy(from, to).pass()?;
        fs::set_permissions(
            to,
            std::fs::Permissions::from_mode(meta.permissions().mode() | 0o600),
        )
        .pass()?;
    }
    Ok(())
}

/// Run `argv` (default: an interactive shell) in a job's sandbox with these output directories.
fn enter(
    store: &Store,
    sup: &Supervisor,
    job: &BuildJob,
    outputs: Vec<(String, PathBuf)>,
    label: &str,
    argv: Option<Vec<OsString>>,
    holes: Holes,
) -> Result<ExitStatus> {
    let opened = holes
        .open()
        .map_err(|e| Report::new(ExecError::Invalid(e)))?;
    let interactive = argv.is_none();
    let shown = job.shown()?;
    let argv = argv.unwrap_or_else(|| vec!["/bin/sh".into(), "-i".into()]);
    let nonce = random_hex(8);
    let mut prep = prepare(
        store,
        job,
        &nonce,
        outputs,
        &Limits::default(),
        argv,
        interactive,
    )?;
    if let Some(shown) = shown {
        prep.show(store, shown)?;
    }
    prep.open(&opened)?;
    prep.spec
        .env
        .push(("PS1".into(), format!("[xin {label}] \\w $ ").into()));
    // D-97: the secrets again, from their sources; one that can't be had is left out.
    let mut values = Vec::new();
    for n in &job.secrets {
        match secrets::resolve(n) {
            Ok(v) => values.push(v),
            Err(e) => eprintln!(
                "xin: {} is left out: {e}",
                secrets::DIR.to_owned() + "/" + n
            ),
        }
    }
    let fds = secret_memfds(&values)?;
    prep.spec.secrets = values
        .iter()
        .zip(&fds)
        .map(|(s, fd)| (s.name.clone(), fd.as_raw_fd()))
        .collect();
    let cg = sup.job(&nonce, &Limits::default()).pass()?;
    let mut cmd = Command::new("bwrap");
    let args = bwrap::args(&prep.spec);
    check_total(&args)?;
    cmd.args(args);
    let hook = cg.pre_exec_hook().pass()?;
    // SAFETY: the hook only calls write(2) and sched_setaffinity(2).
    unsafe { cmd.pre_exec(hook) };
    if let Some(shown) = shown {
        // SAFETY: the hook only makes system calls.
        unsafe { cmd.pre_exec(cpu::pre_exec_hook(shown)) };
    }
    pass_secrets(&mut cmd, &prep.spec);
    let status = cmd.status().map_err(io_ctx("spawning bwrap"))?;
    cg.kill_and_wait(Duration::from_secs(10)).pass()?;
    Ok(status)
}

struct ExecInfo<'a> {
    ih: &'a Ih,
    hints: &'a Hints,
    shown: Option<cpu::Shown>,
    cores_method: CoresMethod,
    usage: &'a Usage,
    wall: Duration,
    start: Timestamp,
    failure: &'a Option<Failure>,
    outputs: &'a BTreeMap<String, Oh>,
    stdout: Log,
    stderr: Log,
    failed: Option<&'a str>,
    captures: &'a [Capture],
    captures_total: u64,
    accessed: Value,
    /// The secrets the run was given (D-97): names only.
    secrets: &'a BTreeSet<String>,
    fork: Option<ForkRef<'a>>,
}

/// `fork` of an execution record: the host the job was forked from, and how it went.
#[derive(Serialize)]
struct ForkRef<'a> {
    host: Ih,
    id: &'a str,
    outcome: &'a str,
}

/// `cpu` of an execution record (D-209): the x86-64 level the job saw, the CPU it
/// was shown (`null`: the machine's own), and the machine's.
#[derive(Serialize)]
struct CpuRef<'a> {
    level: Option<&'static str>,
    shown: Option<&'static str>,
    model: Option<&'a str>,
}

/// An execution record of a `build` job.
#[serde_as]
#[derive(Serialize)]
struct ExecRecord<'a> {
    v: u32,
    ih: &'a Ih,
    job_id: Option<&'a str>,
    group: Option<&'a str>,
    snapshot: Option<Snap>,
    check: Option<&'a str>,
    start_ms: i64,
    wall_ms: i64,
    status: &'a str,
    detail: Option<Detail<'a>>,
    host: String,
    uid: u32,
    xin: &'a str,
    scanner: &'a str,
    resources: Resources<'a>,
    logs: Logs,
    outputs: Option<&'a BTreeMap<String, Oh>>,
    failed: Option<&'a str>,
    captures: Vec<CaptureRecord<'a>>,
    captures_total: i64,
    accessed: &'a Value,
    cpu: CpuRef<'a>,
    fork: &'a Option<ForkRef<'a>>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    secrets: &'a BTreeSet<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Detail<'a> {
    Code(i32),
    Text(&'a str),
    Mismatch { expected: Oh, got: Oh },
}

#[derive(Serialize)]
struct Resources<'a> {
    requested: Requested,
    used: ResourcesUsed<'a>,
}

#[derive(Serialize)]
struct Requested {
    cpus: Vec<i64>,
    memory_bytes: Option<i64>,
    pids: Option<i64>,
    timeout_ms: Option<i64>,
}

#[derive(Serialize)]
struct ResourcesUsed<'a> {
    method: &'a str,
    cores_method: &'a str,
    cpu_user_us: i64,
    cpu_system_us: i64,
    memory_peak_bytes: i64,
    read_bytes: i64,
    write_bytes: i64,
    pids_peak: i64,
    oom_kills: i64,
}

#[derive(Serialize)]
struct Logs {
    stdout: Log,
    stderr: Log,
}

#[serde_as]
#[derive(Serialize)]
struct CaptureRecord<'a> {
    #[serde_as(as = "CanonBytes")]
    path: Vec<u8>,
    offset: i64,
    pattern: &'a str,
    excerpt: &'a str,
}

/// A count as a record's integer: within what a [`Value`] holds.
fn int(x: u64) -> i64 {
    i64::try_from(x)
        .unwrap_or(i64::MAX)
        .min(xin_store::canon::MAX_SAFE_INT)
}

fn exec_record(i: &ExecInfo) -> Value {
    let (status, detail) = match i.failure {
        None => ("ok", None),
        Some(Failure::Exit(c)) => ("exit", Some(Detail::Code(*c))),
        Some(Failure::Signal(s)) => ("signal", Some(Detail::Code(*s))),
        Some(Failure::OutOfMemory) => ("oom", None),
        Some(Failure::Timeout(_)) => ("timeout", None),
        Some(Failure::Cancelled) => ("cancelled", None),
        Some(Failure::Deadlock(d)) => ("deadlock", Some(Detail::Text(d))),
        Some(Failure::Commit(e)) => ("commit", Some(Detail::Text(e))),
        Some(Failure::InputChanged(e)) => ("input_changed", Some(Detail::Text(e))),
        Some(Failure::Mismatch { expected, got }) => (
            "mismatch",
            Some(Detail::Mismatch {
                expected: *expected,
                got: *got,
            }),
        ),
    };
    let (l, u) = (&i.hints.limits, i.usage);
    let hostname = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    to_value(&ExecRecord {
        v: 1,
        ih: i.ih,
        job_id: i.hints.job_id.as_deref(),
        group: i.hints.group.as_deref(),
        snapshot: i.hints.snapshot,
        check: i.hints.check.as_deref(),
        start_ms: i.start.as_millisecond(),
        wall_ms: int(i.wall.as_millis() as u64),
        status,
        detail,
        host: hostname.trim().to_owned(),
        uid: unsafe { libc::getuid() },
        xin: env!("CARGO_PKG_VERSION"),
        scanner: env!("CARGO_PKG_VERSION"),
        resources: Resources {
            requested: Requested {
                cpus: l.cpus.iter().map(|c| int(*c as u64)).collect(),
                memory_bytes: l.memory_bytes.map(int),
                pids: l.pids.map(int),
                timeout_ms: i.hints.timeout.map(|w| int(w.as_millis() as u64)),
            },
            used: ResourcesUsed {
                method: "cgroup2",
                cores_method: i.cores_method.as_str(),
                cpu_user_us: int(u.cpu_user_usec),
                cpu_system_us: int(u.cpu_system_usec),
                memory_peak_bytes: int(u.memory_peak_bytes),
                read_bytes: int(u.read_bytes),
                write_bytes: int(u.write_bytes),
                pids_peak: int(u.pids_peak),
                oom_kills: int(u.oom_kills),
            },
        },
        logs: Logs {
            stdout: i.stdout,
            stderr: i.stderr,
        },
        outputs: i.failure.is_none().then_some(i.outputs),
        failed: i.failed,
        captures: i
            .captures
            .iter()
            .map(|c| CaptureRecord {
                path: c.path.as_os_str().as_bytes().to_vec(),
                offset: int(c.offset),
                pattern: &c.pattern,
                excerpt: &c.excerpt,
            })
            .collect(),
        captures_total: int(i.captures_total),
        accessed: &i.accessed,
        cpu: CpuRef {
            level: match i.shown {
                Some(s) => Some(s.level()),
                None => cpu::cpu().level,
            }
            .map(cpu::Level::as_str),
            shown: i.shown.map(cpu::Shown::as_str),
            model: cpu::cpu().model.as_deref(),
        },
        fork: &i.fork,
        secrets: i.secrets,
    })
    .expect("a record is plain data")
}

/// Paths kept per object in `accessed`; `total` has the full count.
pub const MAX_ACCESSED_PATHS: usize = 1000;

/// The `accessed` field (D-57): per mounted object or Nix path the job used, the paths it
/// opened or executed (relative to its root, `""` the root itself; sorted, at most
/// [`MAX_ACCESSED_PATHS`]), their number, and the number of further paths only looked up.
fn accessed(seen: &Seen, job: &BuildJob, prep: &Prepared, nonce: &str) -> Value {
    let objects = format!("/xin-{nonce}/o/");
    // A root and the rest of the path below it, if any.
    fn below(p: &[u8]) -> Option<&[u8]> {
        match p {
            [] => Some(&[]),
            [b'/', rest @ ..] => Some(rest),
            _ => None,
        }
    }
    let locate = |p: &'_ [u8]| -> Option<String> {
        if let Some(rest) = p.strip_prefix(objects.as_bytes()) {
            // <sh>/<hex>[/…]; `_out/…` (the outputs) is no input and doesn't parse.
            let hex = rest.split(|&b| b == b'/').nth(1)?;
            let oh = Oh::new(Digest::from_hex(std::str::from_utf8(hex).ok()?).ok()?);
            prep.closure.contains(&oh).then(|| oh.to_string())
        } else if let (Some(rest), Ref::Object(base)) = (p.strip_prefix(b"/xin-base"), &job.base) {
            below(rest).map(|_| base.to_string())
        } else if let Some(rest) = p.strip_prefix(b"/nix/store/") {
            let end = rest.iter().position(|&b| b == b'/').unwrap_or(rest.len());
            let np = NixPath::new(std::str::from_utf8(&p[..11 + end]).ok()?).ok()?;
            prep.nix_closure
                .contains(&np)
                .then(|| np.as_str().to_owned())
        } else {
            None
        }
    };
    // The path relative to the root `locate` found.
    let relative = |p: &'_ [u8], key: &str| -> Vec<u8> {
        let root_len = if p.starts_with(objects.as_bytes()) {
            objects.len() + 3 + 64
        } else if p.starts_with(b"/xin-base") {
            "/xin-base".len()
        } else {
            key.len()
        };
        below(&p[root_len.min(p.len())..])
            .unwrap_or_default()
            .to_vec()
    };
    let mut by_ref: BTreeMap<String, Used> = BTreeMap::new();
    for p in &seen.opened {
        if let Some(key) = locate(p) {
            let rel = relative(p, &key);
            by_ref.entry(key).or_default().opened.insert(rel);
        }
    }
    for p in seen.looked_up.iter().filter(|p| !seen.opened.contains(*p)) {
        if let Some(key) = locate(p) {
            by_ref.entry(key).or_default().looked_up += 1;
        }
    }
    accessed_record(seen.calls as usize, by_ref)
}

#[derive(Default)]
struct Used {
    opened: BTreeSet<Vec<u8>>,
    looked_up: usize,
}

#[serde_as]
#[derive(Serialize)]
struct AccessedUse {
    opened: i64,
    #[serde_as(as = "Vec<CanonBytes>")]
    paths: Vec<Vec<u8>>,
    looked_up: i64,
}

fn accessed_record(calls: usize, by_ref: BTreeMap<String, Used>) -> Value {
    #[derive(Serialize)]
    struct Accessed {
        method: &'static str,
        calls: i64,
        objects: BTreeMap<String, AccessedUse>,
    }
    let objects = by_ref
        .into_iter()
        .map(|(k, u)| {
            let use_ = AccessedUse {
                opened: int(u.opened.len() as u64),
                paths: u.opened.into_iter().take(MAX_ACCESSED_PATHS).collect(),
                looked_up: int(u.looked_up as u64),
            };
            (k, use_)
        })
        .collect();
    to_value(&Accessed {
        method: trace::METHOD,
        calls: int(calls as u64),
        objects,
    })
    .expect("a record is plain data")
}

/// Single-quote each argument for /bin/sh.
/// Fail with an explanation where Linux would refuse to start the job (`E2BIG`, D-71).
fn check_sizes(env: &[(OsString, OsString)], argv: &[OsString]) -> Result<()> {
    let kib = |n: usize| n.div_ceil(1024);
    for (k, v) in env {
        let n = k.len() + 1 + v.len() + 1;
        if n <= MAX_ARG_STRLEN {
            continue;
        }
        let k = k.to_string_lossy();
        let input = k
            .strip_prefix("in_")
            .map(|i| i.strip_suffix("_labels").unwrap_or(i));
        return Err(Report::new(ExecError::Invalid(match input {
            Some(i) => format!(
                "input {i}: ${k} is {} KiB, more than Linux allows for one environment variable ({} KiB); \
                 give the job list_env=False and read the paths from $XIN_INPUTS (D-71)",
                kib(n),
                kib(MAX_ARG_STRLEN)
            ),
            None => format!(
                "env {k} is {} KiB, more than Linux allows for one environment variable ({} KiB)",
                kib(n),
                kib(MAX_ARG_STRLEN)
            ),
        })));
    }
    if let Some((i, a)) = argv
        .iter()
        .enumerate()
        .find(|(_, a)| a.len() + 1 > MAX_ARG_STRLEN)
    {
        return Err(Report::new(ExecError::Invalid(format!(
            "argument {i} of the command is {} KiB, more than Linux allows for one argument ({} KiB): pass it in a file",
            kib(a.len() + 1),
            kib(MAX_ARG_STRLEN)
        ))));
    }
    Ok(())
}

/// Fail with an explanation if bwrap's command line (mounts, environment, command) is longer
/// than Linux allows in all (`ARG_MAX`, less our own environment).
pub(crate) fn check_total(args: &[OsString]) -> Result<()> {
    // SAFETY: sysconf has no preconditions.
    let max =
        usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) }).unwrap_or(2 * 1024 * 1024);
    let ours: usize = std::env::vars_os()
        .map(|(k, v)| k.len() + v.len() + 2 + 8)
        .sum();
    // bwrap's own limit (MAX_ARGS in bubblewrap.c): each mounted object takes three.
    if args.len() > BWRAP_MAX_ARGS {
        let objects = args.iter().filter(|a| *a == "--ro-bind").count();
        return Err(Report::new(ExecError::Invalid(format!(
            "the job's sandbox needs {} bwrap arguments ({objects} mounts: its inputs and everything they refer to), \
             more than bwrap allows ({BWRAP_MAX_ARGS}); a job can use about {} objects",
            args.len(),
            BWRAP_MAX_ARGS / 3 - 50
        ))));
    }
    let need: usize = args.iter().map(|a| a.len() + 1 + 8).sum::<usize>() + 16;
    if need + ours > max {
        return Err(Report::new(ExecError::Invalid(format!(
            "the job's sandbox needs a {} KiB command line (its mounts, environment and command), \
             more than Linux allows ({} KiB, less {} KiB of xin's own environment); \
             with many list inputs, give the job list_env=False (D-71)",
            need / 1024,
            max / 1024,
            ours / 1024
        ))));
    }
    Ok(())
}

fn shell_script(argv: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"#!/bin/sh\n# the command of this job\n".to_vec();
    for (i, a) in argv.iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        out.push(b'\'');
        for &b in a {
            if b == b'\'' {
                out.extend_from_slice(b"'\\''");
            } else {
                out.push(b);
            }
        }
        out.push(b'\'');
    }
    out.push(b'\n');
    out
}

pub(crate) fn dir_stage(store: &Store) -> Result<Stage> {
    let st = store.stage().pass()?;
    fs::create_dir(st.payload()).pass()?;
    Ok(st)
}

pub(crate) fn unix_now() -> i64 {
    Timestamp::now().as_second()
}

pub(crate) fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .expect("/dev/urandom");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Build a base environment object (D-16) from a static busybox: `bin/busybox` plus
/// one symlink per applet.
pub fn ingest_busybox(store: &Store, busybox: &Path, applets: &[&str]) -> Result<Oh> {
    let st = store.stage().pass()?;
    let bin = st.payload().join("bin");
    fs::create_dir_all(&bin).pass()?;
    fs::copy(busybox, bin.join("busybox")).pass()?;
    for a in applets {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).pass()?;
    }
    Ok(store.commit(&st, &ScanSpec::default()).pass()?.oh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_are_told_from_commands() {
        let argv = |rest: &[&str]| -> Vec<Vec<u8>> {
            let rest = rest.iter().map(|a| a.as_bytes().to_vec());
            SCRIPT_PREFIX
                .iter()
                .map(|p| p.to_vec())
                .chain(rest)
                .collect()
        };
        let none: &[Vec<u8>] = &[];
        assert_eq!(split_script(&argv(&["x"])), Some((&b"x"[..], none)));
        assert_eq!(
            split_script(&argv(&["x", SCRIPT_FILE, "a", "b"])),
            Some((&b"x"[..], &[b"a".to_vec(), b"b".to_vec()][..]))
        );
        // Another `$0` than the script's file: someone's own command.
        assert_eq!(split_script(&argv(&["x", "me", "a"])), None);
        assert_eq!(split_script(&argv(&[])), None);
        assert_eq!(split_script(&[b"true".to_vec()]), None);
    }

    /// The command line of a sandbox, to the byte: what Linux allows, less our environment.
    #[test]
    fn a_command_line_too_long() {
        // SAFETY: sysconf has no preconditions.
        let max = unsafe { libc::sysconf(libc::_SC_ARG_MAX) } as usize;
        // Each string takes its NUL and a pointer; both lists end with a null pointer.
        let ours: usize = std::env::vars_os()
            .map(|(k, v)| k.len() + 1 + v.len() + 1 + 8)
            .sum();
        let two = |n: usize| [OsString::from("x".repeat(n - 100)), "y".repeat(100).into()];
        let fits = max - ours - 16 - 2 * 9;
        assert!(check_total(&two(fits)).is_ok());
        let e = check_total(&two(fits + 1)).unwrap_err().to_string();
        assert!(e.contains(&format!("less {} KiB", ours / 1024)), "{e}");
        assert!(
            e.contains(&format!("a {} KiB command", (max - ours) / 1024)),
            "{e}"
        );
    }

    /// A secret is found wherever it is in a file, also across the pieces it is read in; not a
    /// part of one.
    #[test]
    fn a_secret_across_pieces() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("f");
        let secrets = [
            Secret::test("a", b"short-one"),
            Secret::test("b", b"a-much-longer-secret"),
        ];
        let piece = 1 << 20;
        for s in &secrets {
            let v = s.value();
            for before in [0, 1, piece - v.len(), piece - v.len() + 1, piece - 1, piece] {
                let mut text = vec![b'.'; before];
                text.extend(v);
                text.extend([b'.'; 100]);
                fs::write(&f, &text).unwrap();
                assert!(file_holds(&f, &secrets).unwrap(), "{s:?} at {before}");
                text.remove(before + 3);
                fs::write(&f, &text).unwrap();
                assert!(!file_holds(&f, &secrets).unwrap(), "{s:?} at {before}");
            }
        }
        fs::write(&f, "").unwrap();
        assert!(!file_holds(&f, &secrets).unwrap());
    }

    /// Something there, or a link on the way that may lead somewhere only in the sandbox.
    #[test]
    fn what_is_inside_an_output() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("d")).unwrap();
        fs::write(root.join("d/f"), "").unwrap();
        for (to, link) in [("d", "good"), ("/nix/store/nowhere", "gone")] {
            fs_err::os::unix::fs::symlink(to, root.join(link)).unwrap();
        }
        for sub in ["d", "d/f", "good/f", "gone", "gone/a", "gone/a/b"] {
            assert!(has_inside(root, sub), "{sub}");
        }
        for sub in ["x", "d/x", "x/f", "good/x", "d/f/x"] {
            assert!(!has_inside(root, sub), "{sub}");
        }
    }

    /// As much as Linux takes for one string, and no more: asked of the kernel itself.
    #[test]
    fn the_longest_string_of_a_command() {
        let starts = |env: &[(OsString, OsString)], argv: &[OsString]| {
            let r = Command::new("/proc/self/exe")
                .args(["--list", "--exact"])
                .args(argv)
                .envs(env.iter().cloned())
                .stdout(std::process::Stdio::null())
                .status();
            assert!(
                !r.as_ref()
                    .is_err_and(|e| e.raw_os_error() != Some(libc::E2BIG))
            );
            r.is_ok()
        };
        let text = |n: usize| OsString::from("x".repeat(n));
        // With the 0 at the end, and for a variable `VAR=`.
        for (n, fits) in [(MAX_ARG_STRLEN, true), (MAX_ARG_STRLEN + 1, false)] {
            let argv = ["a".into(), text(n - 1)];
            assert_eq!(
                (starts(&[], &argv), check_sizes(&[], &argv).is_ok()),
                (fits, fits)
            );
            let env = [("VAR".into(), text(n - 5))];
            assert_eq!(
                (starts(&env, &[]), check_sizes(&env, &[]).is_ok()),
                (fits, fits)
            );
        }
        let e = |env: &[(OsString, OsString)], argv: &[OsString]| {
            check_sizes(env, argv).unwrap_err().to_string()
        };
        let long = 200 * 1024;
        assert_eq!(
            e(&[], &["a".into(), text(long)]),
            "argument 1 of the command is 201 KiB, more than Linux allows for one argument (128 KiB): pass it in a file"
        );
        assert_eq!(
            e(&[("VAR".into(), text(long))], &[]),
            "env VAR is 201 KiB, more than Linux allows for one environment variable (128 KiB)"
        );
        for name in ["in_logs", "in_logs_labels"] {
            let e = e(&[(name.into(), text(long))], &[]);
            assert!(
                e.starts_with(&format!("input logs: ${name} is 201 KiB")),
                "{e}"
            );
        }
    }

    #[test]
    fn at_most_ten_lines() {
        let gone = |n: usize| NotInside {
            input: "logs".into(),
            nth: n,
            place: format!("logs[{n}]"),
            of: "oh_1".into(),
            sub: "a/b".into(),
        };
        assert_eq!(lines(&[gone(3)]), "logs[3]: oh_1 has nothing at a/b");
        let all = |n: usize| lines(&(0..n).collect::<Vec<_>>());
        let ten = "0\n1\n2\n3\n4\n5\n6\n7\n8\n9";
        assert_eq!(all(10), ten);
        assert_eq!(all(12), format!("{ten}\n… and 2 more"));
    }

    /// bwrap takes at most 9,000 arguments, three per mounted object: a job with more inputs
    /// fails before it starts, saying so (instead of bwrap's "Exceeded maximum number of
    /// arguments"). A unit test: an end-to-end one would commit thousands of objects.
    #[test]
    fn too_many_mounts_is_explained() {
        let spec = |n: usize| bwrap::SandboxSpec {
            nonce: "abc".into(),
            objects: (0..n)
                .map(|i| {
                    (
                        format!("/st/o/{:02x}/{i:064x}", i % 256).into(),
                        format!("{:02x}/{i:064x}", i % 256),
                    )
                })
                .collect(),
            base: Some("/st/o/11/1100".into()),
            bin_sh: Some("/xin-base/bin/sh".into()),
            nix: vec![],
            path: "/xin-base/bin".into(),
            mirror: None,
            outputs: vec![("out".into(), "/st/tmp/l/s1/obj".into())],
            scratch: "/st/tmp/l/s3/obj".into(),
            etc: "/st/tmp/l/s4/obj".into(),
            env: vec![],
            argv: vec!["/bin/sh".into(), "-c".into(), "true".into()],
            interactive: false,
            net: false,
            secrets: vec![],
            fork_host: None,
            host_paths: vec![],
            cpuinfo: None,
        };
        let about = BWRAP_MAX_ARGS / 3 - 50;
        check_total(&bwrap::args(&spec(about))).unwrap();
        let err = check_total(&bwrap::args(&spec(3_200)))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("(3202 mounts: its inputs") && err.contains("more than bwrap allows"),
            "{err}"
        );
    }

    #[test]
    fn shell_quoting() {
        let s = shell_script(&[
            b"/bin/sh".to_vec(),
            b"-c".to_vec(),
            b"echo 'hi' $x".to_vec(),
        ]);
        assert!(s.ends_with(b"'/bin/sh' '-c' 'echo '\\''hi'\\'' $x'\n"));
    }

    #[test]
    fn recipe_roundtrip() {
        let oh = |s: &[u8]| Oh::new(Digest::of(s));
        let tool = NixPath::new("/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool").unwrap();
        let job = BuildJob {
            base: oh(b"base").into(),
            argv: vec![b"/bin/sh".to_vec(), vec![0xff]],
            env: [("A".to_string(), b"1".to_vec())].into(),
            inputs: [
                ("one".to_string(), Input::one(oh(b"1"))),
                (
                    "list".to_string(),
                    Input::List(vec![oh(b"2").into(), tool.clone().into()]),
                ),
                (
                    "lab".to_string(),
                    Input::labelled([("s1".to_string(), oh(b"3"))]),
                ),
                ("tool".to_string(), Input::one(tool.clone())),
                // D-188: a path inside a store path.
                (
                    "bin".to_string(),
                    Input::one(Ref::InsideNix(tool, "bin/a b".into())),
                ),
                // D-181: a path inside an object.
                (
                    "file".to_string(),
                    Input::one(Ref::Inside(oh(b"4"), "a/b.txt".into())),
                ),
            ]
            .into(),
            path: vec!["tool".into()],
            outputs: vec!["out".into(), "plots".into()],
            salt: "x".into(),
            list_env: false,
            kind: JobKind::Build,
            secrets: BTreeSet::new(),
            cpu: None,
        };
        let v = Value::decode_canonical(&job.recipe().encode()).unwrap();
        assert_eq!(BuildJob::from_recipe(&v).unwrap(), job);
        // Listed inputs in the environment are the default, and not in the recipe.
        assert!(job.recipe().encode().windows(8).any(|w| w == b"list_env"));
        let listed = BuildJob {
            list_env: true,
            ..job.clone()
        };
        assert!(
            !listed
                .recipe()
                .encode()
                .windows(8)
                .any(|w| w == b"list_env")
        );
        assert_eq!(BuildJob::from_recipe(&listed.recipe()).unwrap(), listed);
        // No secrets: no `secrets` in the recipe, so older recipes keep their hash.
        assert!(!job.recipe().encode().windows(7).any(|w| w == b"secrets"));
        // Likewise the CPU it names (D-210).
        assert!(!job.recipe().encode().windows(6).any(|w| w == b"\"cpu\":"));
        let shown = BuildJob {
            cpu: Some(cpu::Model::Zen3),
            ..job.clone()
        };
        let text = shown.recipe().encode();
        assert!(text.windows(12).any(|w| w == b"\"cpu\":\"zen3\""));
        assert_eq!(BuildJob::from_recipe(&shown.recipe()).unwrap(), shown);
        let net = BuildJob {
            kind: JobKind::Netbuild,
            outputs: vec!["out".into()],
            secrets: ["globus".to_string()].into(),
            ..job
        };
        let v = Value::decode_canonical(&net.recipe().encode()).unwrap();
        assert_eq!(BuildJob::from_recipe(&v).unwrap(), net);
    }
}
