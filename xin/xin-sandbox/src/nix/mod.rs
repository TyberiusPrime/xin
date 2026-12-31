//! `nix` nodes (D-35): resolve a flake attribute or an expression over a flake's
//! package set to Nix store paths, pin the answer in the lock file (D-23), and import
//! the closure into a xin store (D-14); archive what the pinned paths were made from
//! (D-106, [`archive`]). Nix does the building, outside the xin sandbox and in its own; xin
//! only consumes the resulting store paths. Everything that runs Nix is in this module
//! (the commands in `run`); Nix store paths and the records of imports are
//! `xin_store::nix`.

pub mod archive;
mod content;
pub mod offline;
pub mod rebuild;
pub mod restore;
pub(crate) mod run;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use fs_err as fs;
use serde::{Deserialize, Serialize};

use xin_store::{
    LockError, LockFile, NixPath, Oh, Pass, Passed, Report, Store, StoreError, Value, from_value,
    to_value,
};

use crate::exec::PLATFORM;
use run::nix_string;
pub use run::{available, build_log};

#[derive(Debug, thiserror::Error)]
pub enum NixError {
    #[error(transparent)]
    Store(#[from] Passed<StoreError>),
    #[error(transparent)]
    Lock(#[from] Passed<LockError>),
    #[error("running `{cmd}`: {source}")]
    Spawn { cmd: String, source: io::Error },
    // The command, then its error on lines of their own: it is shown as a job's failure.
    #[error("`{cmd}`\n{stderr}")]
    Failed { cmd: String, stderr: String },
    /// The flake's own `flake.lock` doesn't match its inputs. xin doesn't re-lock
    /// (D-35); `changes` is what Nix would change, from a `--no-write-lock-file` probe.
    #[error(
        "`{cmd}`\n{stderr}\n\n{flake}: its flake.lock is missing or stale; Nix would make these changes:\n{changes}\n\
         xin evaluates a flake only with its own lock file: update it with `nix flake lock` \
         (for a remote flake: in a checkout, then commit and push flake.lock)"
    )]
    StaleFlakeLock {
        cmd: String,
        stderr: String,
        flake: String,
        changes: String,
    },
    #[error(
        "the expression's pinned result was {pinned:?}, but evaluating it now gives {got:?}; \
         its inputs are the same, so the expression is not pure (`xin lock update <job>` re-pins)"
    )]
    ExprPinMismatch {
        pinned: Vec<NixPath>,
        got: Vec<NixPath>,
    },
    #[error(
        "{node}: evaluating it again gives {drvs:?}, which doesn't make the pinned {path}; \
         the lock file is stale or was edited (`xin lock update` re-pins)"
    )]
    ArchiveMismatch {
        node: String,
        path: NixPath,
        drvs: Vec<NixPath>,
    },
    #[error(
        "{0} is neither in this store nor in Nix's; \
         `xin store nix archive` has Nix get it again, and copies it"
    )]
    Gone(NixPath),
    #[error("input {name}: {why}")]
    Input { name: String, why: String },
    #[error("unexpected output from `{cmd}`: {why}")]
    Parse { cmd: String, why: String },
    #[error(
        "{flake}: the pinned result was {pinned:?}, but evaluating the pinned flake now gives {got:?}; \
         the lock file is stale or was edited (`xin lock` to re-pin)"
    )]
    PinMismatch {
        flake: String,
        pinned: Vec<NixPath>,
        got: Vec<NixPath>,
    },
}

type Result<T, E = Report<NixError>> = std::result::Result<T, E>;

/// What to take from the flake.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Select {
    /// An installable fragment (`hello`, `packages.x86_64-linux.tool`, `curl^bin`);
    /// `None` is the flake's default package.
    Attr(Option<String>),
    /// A Nix function applied to the flake's package set: `legacyPackages.<system>`
    /// if it has one, else `packages.<system>`. E.g.
    /// `pkgs: pkgs.python3.withPackages (ps: [ ps.pandas ])`.
    Expr(String),
}

/// A `nix` node: the unpinned spec. Its canonical value is the lock key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NixSpec {
    /// A flake reference as Nix understands it: `github:NixOS/nixpkgs/<rev>`,
    /// `path:./tools/aligner`, `git+file:///…`, …
    pub flake: String,
    pub select: Select,
    /// Directory that relative flake references are resolved against (the project
    /// root). Not part of the lock key: the reference is keyed as written.
    pub dir: Option<PathBuf>,
    /// Store objects (or Nix paths) the expression gets as `inputs.<name>` (D-87), as a
    /// plain expression's inputs (D-84). Only with `Select::Expr`.
    pub inputs: BTreeMap<String, ExprInput>,
    /// The flake's own inputs replaced (D-141): input path (`nixpkgs`, `utils/nixpkgs`) →
    /// flake reference, as written; locked when resolved, as the flake itself.
    pub overrides: BTreeMap<String, String>,
}

impl NixSpec {
    pub fn attr(flake: &str, attr: Option<&str>) -> Self {
        NixSpec {
            flake: flake.to_owned(),
            select: Select::Attr(attr.map(str::to_owned)),
            dir: None,
            inputs: BTreeMap::new(),
            overrides: BTreeMap::new(),
        }
    }

    pub fn expr(flake: &str, expr: &str) -> Self {
        NixSpec {
            flake: flake.to_owned(),
            select: Select::Expr(expr.to_owned()),
            dir: None,
            inputs: BTreeMap::new(),
            overrides: BTreeMap::new(),
        }
    }

    pub fn value(&self) -> Value {
        #[derive(Serialize)]
        struct Key<'a> {
            kind: &'a str,
            flake: &'a str,
            #[serde(flatten)]
            select: &'a Select,
            system: &'a str,
            /// Only when there are some: the keys of flake nodes without inputs stay as they were.
            #[serde(skip_serializing_if = "BTreeMap::is_empty")]
            inputs: &'a BTreeMap<String, ExprInput>,
            /// Likewise (D-141).
            #[serde(skip_serializing_if = "BTreeMap::is_empty")]
            override_inputs: &'a BTreeMap<String, String>,
        }
        to_value(&Key {
            kind: "nix",
            flake: &self.flake,
            select: &self.select,
            system: PLATFORM,
            inputs: &self.inputs,
            override_inputs: &self.overrides,
        })
        .expect("a key is plain data")
    }

    /// A Nix command over the selection from the flake locked as `locked`, its inputs
    /// overridden by `overrides` (locked): `args`, then the installable. With overrides, an
    /// expression reads the flake through a wrapper flake in a temporary directory, which
    /// the command holds: keep it until the command has run.
    pub(crate) fn command(
        &self,
        store: &Store,
        locked: &str,
        overrides: &BTreeMap<String, String>,
        args: &[&str],
    ) -> Result<NixCommand> {
        let inputs = input_attrs(store, &self.inputs, &Ok)?;
        let tmp = std::env::temp_dir();
        let mut c = self.command_with(&run::nix_cmd, &tmp, locked, overrides, &inputs, args)?;
        if let Some(d) = &self.dir {
            c.cmd.current_dir(d);
        }
        Ok(c)
    }

    /// [`command`](Self::command) by `nix`, which finds `tmp`, with the expression's inputs as
    /// [`input_attrs`] gave them.
    fn command_with(
        &self,
        nix: run::Nix,
        tmp: &Path,
        locked: &str,
        overrides: &BTreeMap<String, String>,
        inputs: &str,
        args: &[&str],
    ) -> Result<NixCommand> {
        let mut cmd = nix();
        cmd.args(args).arg("--no-update-lock-file");
        let wrapper = match (&self.select, overrides.is_empty()) {
            (Select::Expr(_), false) => Some(run::wrapper_flake(nix, tmp, locked, overrides)?),
            _ => None,
        };
        let url = wrapper.as_ref().map(|(_, u)| u.as_str());
        run::installable(&mut cmd, locked, overrides, url, &self.select, inputs);
        Ok(NixCommand {
            cmd,
            _wrapper: wrapper.map(|(d, _)| d),
        })
    }

    /// Evaluate and build the selection from the locked flake; the output paths.
    pub(crate) fn build(
        &self,
        store: &Store,
        locked: &str,
        overrides: &BTreeMap<String, String>,
    ) -> Result<Vec<NixPath>> {
        let mut c = self.command(store, locked, overrides, &["build", "--no-link", "--json"])?;
        run::build_json(&mut c.cmd)
    }

    /// A local flake is re-checked on every resolve: editing it (or its `flake.lock`)
    /// changes its NAR hash. Remote refs stay pinned until the lock entry is updated. A
    /// flake with a local input override is local too (D-141).
    pub fn is_local(&self) -> bool {
        is_local_ref(&self.flake) || self.overrides.values().any(|u| is_local_ref(u))
    }

    /// The flake's locked URL and source NAR hash, and its overrides, locked (D-141). What is
    /// local is read where it is; what is remote stays as `pinned` has it, and without a pin
    /// asks upstream, not Nix's cache of recent downloads.
    fn lock(
        &self,
        pinned: Option<&Resolved>,
    ) -> Result<(String, String, BTreeMap<String, String>)> {
        let ask =
            |r: &str| run::flake_metadata(&run::nix_cmd, self.dir.as_deref(), r, !is_local_ref(r));
        let (url, nar_hash) = match pinned {
            Some(p) if !is_local_ref(&self.flake) => (p.locked.clone(), p.source_nar_hash.clone()),
            _ => ask(&self.flake)?,
        };
        let mut overrides = BTreeMap::new();
        for (path, r) in &self.overrides {
            let locked = match pinned.and_then(|p| p.overrides.get(path)) {
                Some(l) if !is_local_ref(r) => l.clone(),
                _ => ask(r)?.0,
            };
            overrides.insert(path.clone(), locked);
        }
        Ok((url, nar_hash, overrides))
    }
}

/// A Nix command, and what it reads that must last as long as it runs (a wrapper flake).
pub(crate) struct NixCommand {
    pub cmd: Command,
    _wrapper: Option<tempfile::TempDir>,
}

impl From<Command> for NixCommand {
    fn from(cmd: Command) -> Self {
        NixCommand {
            cmd,
            _wrapper: None,
        }
    }
}

/// Is this flake reference in the local file system (re-read on every resolve)?
fn is_local_ref(f: &str) -> bool {
    ["path:", "git+file:", "file:", "/", "."]
        .iter()
        .any(|p| f.starts_with(p))
}

/// An input of a plain-expression `nix` node (D-84): a xin object, a Nix store path, or a path
/// inside one (D-181: a file an ingest holds under its name; D-188). In the lock key as
/// [`Ref`](crate::Ref) is in a recipe: `"oh_…"` or `"/nix/store/…"`, with `/<path>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExprInput {
    Object(Oh),
    Nix(NixPath),
    Inside(Oh, String),
    InsideNix(NixPath, String),
}

impl From<crate::Ref> for ExprInput {
    fn from(r: crate::Ref) -> Self {
        match r {
            crate::Ref::Object(oh) => ExprInput::Object(oh),
            crate::Ref::Nix(p) => ExprInput::Nix(p),
            crate::Ref::Inside(oh, sub) => ExprInput::Inside(oh, sub),
            crate::Ref::InsideNix(p, sub) => ExprInput::InsideNix(p, sub),
        }
    }
}

impl From<&ExprInput> for crate::Ref {
    fn from(i: &ExprInput) -> Self {
        match i {
            ExprInput::Object(oh) => crate::Ref::Object(*oh),
            ExprInput::Nix(p) => crate::Ref::Nix(p.clone()),
            ExprInput::Inside(oh, sub) => crate::Ref::Inside(*oh, sub.clone()),
            ExprInput::InsideNix(p, sub) => crate::Ref::InsideNix(p.clone(), sub.clone()),
        }
    }
}

impl Serialize for ExprInput {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        crate::Ref::from(self).serialize(s)
    }
}

impl<'de> Deserialize<'de> for ExprInput {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        crate::Ref::deserialize(d).map(ExprInput::from)
    }
}

/// A `nix` node without a flake (D-84): `expr` is a function of an attribute set, the inputs
/// by name and `system`, evaluated purely. Its canonical value is the lock key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExprSpec {
    pub expr: String,
    pub inputs: BTreeMap<String, ExprInput>,
}

fn locked_tree(path: &str, nar_hash: &str) -> String {
    format!(
        "builtins.fetchTree {{ type = \"path\"; path = {}; narHash = {}; }}",
        nix_string(path),
        nix_string(nar_hash)
    )
}

/// The inputs as Nix attributes, each a locked tree (pure mode refuses plain paths, even in
/// `/nix/store`): `"name" = builtins.fetchTree { … }; …`. `place`: where Nix finds what is at
/// a path here (`Ok`: there).
fn input_attrs(
    store: &Store,
    inputs: &BTreeMap<String, ExprInput>,
    place: &dyn Fn(PathBuf) -> Result<PathBuf>,
) -> Result<String> {
    // Nix takes no relative path, and the store may be at one (`.xin/store`).
    let place = |p: PathBuf| place(std::path::absolute(p).pass::<StoreError>().pass()?);
    let mut attrs = String::new();
    for (name, input) in inputs {
        let failed = |why: String| NixError::Input {
            name: name.clone(),
            why,
        };
        let (path, nar_hash) = match input {
            ExprInput::Object(oh) | ExprInput::Inside(oh, _) => {
                // D-181: of an ingested or referenced file, Nix gets the file, not its directory.
                if let ExprInput::Inside(_, sub) = input
                    && let Some((path, hash)) = store.nix_file(oh, sub).pass()?
                {
                    let tree = locked_tree(&place(path)?.to_string_lossy(), &hash);
                    attrs.push_str(&format!("{} = {tree}; ", nix_string(name)));
                    continue;
                }
                if store.named_reference(oh).is_some() {
                    // What is in the store is a link to the data: Nix would take the link.
                    return Err(Report::new(failed(
                        "it is a referenced file: name the file, `<job>:out/<name>`".to_owned(),
                    )));
                }
                let p = store.mount_source(oh).pass()?;
                (p, store.object_nar_hash(oh).pass()?)
            }
            ExprInput::Nix(p) | ExprInput::InsideNix(p, _) => match store.nix_import(p).pass()? {
                // Its copy, if there is one (D-106): Nix may have collected the path.
                Some(rec) => match store.nix_copy(p) {
                    Some(oh) => (store.mount_source(&oh).pass()?, rec.nar_hash),
                    None => (p.as_path().to_owned(), rec.nar_hash),
                },
                None => {
                    return Err(Report::new(failed(format!(
                        "{p} is not imported into this store"
                    ))));
                }
            },
        };
        let tree = locked_tree(&place(path)?.to_string_lossy(), &nar_hash);
        let value = match input {
            // A path inside it: a string with the tree's context, as `"${tree}/sub"`.
            ExprInput::Inside(_, sub) | ExprInput::InsideNix(_, sub) => {
                format!("({tree}).outPath + {}", nix_string(&format!("/{sub}")))
            }
            _ => tree,
        };
        attrs.push_str(&format!("{} = {value}; ", nix_string(name)));
    }
    Ok(attrs)
}

/// The store objects among `inputs`: protected from GC while Nix reads them.
fn input_objects(inputs: &BTreeMap<String, ExprInput>) -> impl Iterator<Item = Oh> + '_ {
    inputs.values().filter_map(|i| match i {
        ExprInput::Object(oh) | ExprInput::Inside(oh, _) => Some(*oh),
        ExprInput::Nix(_) | ExprInput::InsideNix(..) => None,
    })
}

impl ExprSpec {
    pub fn value(&self) -> Value {
        #[derive(Serialize)]
        struct Key<'a> {
            kind: &'a str,
            expr: &'a str,
            inputs: &'a BTreeMap<String, ExprInput>,
            system: &'a str,
        }
        to_value(&Key {
            kind: "nix",
            expr: &self.expr,
            inputs: &self.inputs,
            system: PLATFORM,
        })
        .expect("a key is plain data")
    }

    /// A Nix command over the expression, evaluated purely: `args`, then the expression.
    pub(crate) fn command(&self, store: &Store, args: &[&str]) -> Result<Command> {
        let attrs = input_attrs(store, &self.inputs, &Ok)?;
        Ok(self.command_with(&run::nix_cmd, &attrs, args))
    }

    /// [`command`](Self::command) by `nix`, with the inputs as [`input_attrs`] gave them.
    fn command_with(&self, nix: run::Nix, attrs: &str, args: &[&str]) -> Command {
        let mut cmd = nix();
        cmd.args(args)
            .args(["--pure-eval", "--expr", &self.wrapped(attrs)]);
        cmd
    }

    /// Evaluate and build the expression; the output paths.
    pub(crate) fn build(&self, store: &Store) -> Result<Vec<NixPath>> {
        run::build_json(&mut self.command(store, &["build", "--no-link", "--json"])?)
    }

    /// The expression Nix evaluates: `expr` applied to the inputs and `system`.
    fn wrapped(&self, attrs: &str) -> String {
        format!(
            "let inputs = {{ {attrs}system = {}; }}; in ({}) inputs",
            nix_string(PLATFORM),
            self.expr
        )
    }
}

/// Resolve a plain-expression `nix` node (D-84): from the lock when its paths are still
/// there, otherwise evaluate purely and build. Everything it reads is content-addressed,
/// so the pin is a cache: a different answer later is an impure expression.
pub fn resolve_expr(
    store: &Store,
    lock: &mut LockFile,
    spec: &ExprSpec,
    used_by: Option<&str>,
) -> Result<Resolved> {
    let key = spec.value();
    let pinned = lock.get(&key).map(|e| parse_paths(&e.pin)).transpose()?;
    store.protect(input_objects(&spec.inputs)).pass()?;
    let (paths, how) = match pinned {
        Some(p) if p.iter().all(|p| present(store, p)) => (p, How::Pinned),
        pinned => {
            let got = spec.build(store)?;
            if let Some(p) = pinned
                && p != got
            {
                return Err(Report::new(NixError::ExprPinMismatch { pinned: p, got }));
            }
            (got, How::Resolved)
        }
    };
    lock.pin(
        &key,
        to_value(&PathsPin {
            paths: paths.clone(),
        })
        .expect("a pin is plain data"),
        used_by,
    );
    import_rooted(store, &paths)?;
    Ok(Resolved {
        paths,
        locked: String::new(),
        source_nar_hash: String::new(),
        overrides: BTreeMap::new(),
        how,
    })
}

/// A pin in `xin.lock`: the paths Nix gave (all an expression node keeps).
#[derive(Serialize, Deserialize)]
struct PathsPin {
    paths: Vec<NixPath>,
}

fn bad_pin(e: impl std::fmt::Display) -> NixError {
    NixError::Parse {
        cmd: "xin.lock".into(),
        why: e.to_string(),
    }
}

pub(crate) fn parse_paths(v: &Value) -> Result<Vec<NixPath>> {
    Ok(from_value::<PathsPin>(v).map_err(bad_pin)?.paths)
}

/// How a resolve was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// From the lock file, without asking Nix to evaluate.
    Pinned,
    /// A local flake whose source hash is unchanged since pinning.
    Unchanged,
    /// Evaluated and (re-)pinned.
    Resolved,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// The selected outputs, in Nix's order.
    pub paths: Vec<NixPath>,
    /// The locked flake URL the paths were built from (empty for an expression, D-84).
    pub locked: String,
    /// NAR hash of the flake's source (covers its `flake.lock`; empty for an expression).
    pub source_nar_hash: String,
    /// The flake's overridden inputs, locked (D-141): input path → locked URL.
    pub overrides: BTreeMap<String, String>,
    pub how: How,
}

/// Resolve `spec`: answer from `lock` when possible, otherwise evaluate and build with
/// Nix and pin the result. The paths and their closures are then imported into
/// `store` (rooted, D-35). The lock is modified in memory only; the caller saves it.
pub fn resolve(
    store: &Store,
    lock: &mut LockFile,
    spec: &NixSpec,
    used_by: Option<&str>,
) -> Result<Resolved> {
    let key = spec.value();
    let pinned = lock.get(&key).map(|e| parse_pin(&e.pin)).transpose()?;
    store.protect(input_objects(&spec.inputs)).pass()?;
    let build =
        |locked: &str, overrides: &BTreeMap<String, String>| spec.build(store, locked, overrides);

    let resolved = match pinned {
        Some(p) if !spec.is_local() => Resolved {
            how: How::Pinned,
            ..p
        },
        _ => {
            let (url, nar_hash, overrides) = spec.lock(pinned.as_ref())?;
            match pinned {
                Some(p) if p.source_nar_hash == nar_hash && p.overrides == overrides => Resolved {
                    how: How::Unchanged,
                    ..p
                },
                _ => Resolved {
                    paths: build(&url, &overrides)?,
                    locked: url,
                    source_nar_hash: nar_hash,
                    overrides,
                    how: How::Resolved,
                },
            }
        }
    };
    // A pin is only a record of what Nix said; make sure the paths really exist (they
    // may have been garbage-collected) by building the locked flake again.
    if resolved.how != How::Resolved && !resolved.paths.iter().all(|p| present(store, p)) {
        let got = build(&resolved.locked, &resolved.overrides)?;
        if got != resolved.paths {
            return Err(Report::new(NixError::PinMismatch {
                flake: spec.flake.clone(),
                pinned: resolved.paths,
                got,
            }));
        }
    }
    lock.pin(&key, pin_value(&resolved), used_by);
    import_rooted(store, &resolved.paths)?;
    Ok(resolved)
}

/// What [`resolve`] would give, for a dry run (D-147): the pinned paths, if the pin holds,
/// without building, importing or pinning anything. A local flake's source (and its
/// overrides) is still asked of Nix, which builds nothing for that. `None`: it would be
/// resolved (no pin, or a local flake that changed).
pub fn planned(lock: &LockFile, spec: &NixSpec) -> Result<Option<Vec<NixPath>>> {
    let Some(p) = lock
        .get(&spec.value())
        .map(|e| parse_pin(&e.pin))
        .transpose()?
    else {
        return Ok(None);
    };
    if !spec.is_local() {
        return Ok(Some(p.paths));
    }
    let (_, nar_hash, overrides) = spec.lock(Some(&p))?;
    Ok((p.source_nar_hash == nar_hash && p.overrides == overrides).then_some(p.paths))
}

/// What [`resolve_expr`] would give, for a dry run (D-147): the pinned paths. `None`: it
/// would be evaluated.
pub fn planned_expr(lock: &LockFile, spec: &ExprSpec) -> Result<Option<Vec<NixPath>>> {
    lock.get(&spec.value())
        .map(|e| parse_paths(&e.pin))
        .transpose()
}

/// A flake node's pin in `xin.lock`.
#[derive(Serialize, Deserialize)]
struct Pin {
    locked: String,
    source_nar_hash: String,
    /// D-141: only when there are some, so other pins stay as they were.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    overrides: BTreeMap<String, String>,
    paths: Vec<NixPath>,
}

fn pin_value(r: &Resolved) -> Value {
    to_value(&Pin {
        locked: r.locked.clone(),
        source_nar_hash: r.source_nar_hash.clone(),
        overrides: r.overrides.clone(),
        paths: r.paths.clone(),
    })
    .expect("a pin is plain data")
}

pub(crate) fn parse_pin(v: &Value) -> Result<Resolved> {
    let p: Pin = from_value(v).map_err(bad_pin)?;
    Ok(Resolved {
        paths: p.paths,
        locked: p.locked,
        source_nar_hash: p.source_nar_hash,
        overrides: p.overrides,
        how: How::Pinned,
    })
}

/// Is `p` there to use: copied into `store` (D-106), or in the host's `/nix/store`?
fn present(store: &Store, p: &NixPath) -> bool {
    store.nix_copy(p).is_some() || p.as_path().exists()
}

/// Import Nix paths and their closures into `store` as `rooted` (D-14): one import
/// record per path, one indirect Nix GC root per requested path (Nix keeps the rest
/// of each closure alive). Paths already copied (D-106) are left as they are, unless their
/// copy is gone (`xin store forget`, D-196): then they are rooted again.
pub fn import_rooted(store: &Store, paths: &[NixPath]) -> Result<()> {
    let paths: Vec<NixPath> = paths
        .iter()
        .filter(|p| store.nix_copy(p).is_none())
        .cloned()
        .collect();
    if paths.is_empty() {
        return Ok(());
    }
    let paths = &paths[..];
    // A concurrent GC of a shared store must not release the roots we are adding (D-42).
    store.protect_nix(paths).pass()?;
    for p in paths {
        let link = store.nix_root_link(p).pass()?;
        if !link.exists() {
            run::add_root(p, &link)?;
        }
    }
    // A path's closure never changes: once imported, it and its closure have their records
    // (import records are never collected), and Nix needn't be asked again. But a record may
    // name a copy that is gone.
    let mut new = Vec::new();
    for p in paths {
        if !store.nix_available(p) {
            new.push(p);
        }
    }
    if new.is_empty() {
        return Ok(());
    }
    let mut cmd = run::nix_cmd();
    cmd.args(["path-info", "--json", "--recursive"])
        .args(new.iter().map(|p| p.as_str()));
    let infos = run::path_info(&mut cmd)?;
    for rec in infos {
        // An existing copied import stays copied.
        if store.nix_copy(&rec.path).is_none() {
            store.put_nix_import(&rec).pass()?;
        }
    }
    Ok(())
}

/// The closure of `roots`, paths of the host's Nix store that an impure job gets as they are
/// (D-197): nothing is imported.
pub(crate) fn host_closure(roots: &BTreeSet<&NixPath>) -> Result<Vec<NixPath>> {
    if roots.is_empty() {
        return Ok(vec![]);
    }
    let mut cmd = Command::new("nix-store");
    cmd.args(["--query", "--requisites"])
        .args(roots.iter().map(|p| p.as_str()));
    run::paths(&mut cmd)
}

/// Make all of `closure`, which a job is to use, available: of a path whose copy is gone (D-196),
/// the host's Nix may have the original.
pub fn ensure_available<'a>(
    store: &Store,
    closure: impl IntoIterator<Item = &'a NixPath>,
) -> Result<()> {
    let gone: Vec<NixPath> = closure
        .into_iter()
        .filter(|p| !store.nix_available(p))
        .cloned()
        .collect();
    if let Some(p) = gone.iter().find(|p| !p.as_path().exists()) {
        return Err(Report::new(NixError::Gone(p.clone())));
    }
    import_rooted(store, &gone)
}

/// Where Nix keeps its indirect GC roots: one link per registered root link.
const AUTO_ROOTS: &str = "/nix/var/nix/gcroots/auto";

/// Re-register the indirect Nix GC roots of `store` (`roots/nix/*`) that Nix doesn't
/// know at their current location, e.g. after the store moved (D-14, `xin store attach`).
/// Nix records the *path* of each root link, so a moved link is no root at all.
/// Returns the paths re-registered.
pub fn reregister_roots(store: &Store) -> Result<Vec<NixPath>> {
    let links = store.nix_root_links().pass()?;
    if links.is_empty() {
        return Ok(Vec::new());
    }
    // The registered link paths, with their directory resolved (the links themselves
    // resolve into /nix/store). Unreadable: re-register everything.
    let mut known = std::collections::BTreeSet::new();
    if let Ok(it) = fs::read_dir(AUTO_ROOTS) {
        for e in it.flatten() {
            let Ok(t) = fs::read_link(e.path()) else {
                continue;
            };
            if let (Some(dir), Some(name)) = (t.parent(), t.file_name())
                && let Ok(dir) = fs::canonicalize(dir)
            {
                known.insert(dir.join(name));
            }
        }
    }
    let dir = fs::canonicalize(store.nix_roots_dir())
        .pass::<StoreError>()
        .pass()?;
    let mut done = Vec::new();
    for (link, p) in links {
        if known.contains(&dir.join(link.file_name().expect("a root link has a name"))) {
            continue;
        }
        store.protect_nix([&p]).pass()?;
        run::add_root(&p, &link)?;
        done.push(p);
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_keys() {
        let a = NixSpec::attr("github:NixOS/nixpkgs/abc", Some("hello"));
        let b = NixSpec::expr("github:NixOS/nixpkgs/abc", "pkgs: pkgs.hello");
        assert_ne!(LockFile::key(&a.value()), LockFile::key(&b.value()));
        assert!(!a.is_local());
        assert!(NixSpec::attr("path:./tools/x", None).is_local());
        assert_eq!(nix_string(r#"a"b\${c}"#), r#""a\"b\\\${c}""#);
    }
}
