//! `nix` nodes (D-35): resolve a flake attribute or an expression over a flake's
//! package set to Nix store paths, pin the answer in the lock file (D-23), and import
//! the closure into a xin store (D-14). Nix does the building, outside the xin sandbox
//! and in its own; xin only consumes the resulting store paths.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use fs_err as fs;
use serde::{Deserialize, Serialize};

use xin_store::{
    Id, ImportMode, LockError, LockFile, NixImport, NixPath, Pass, Passed, Report, Store,
    StoreError, Value, from_value, to_value,
};

use crate::exec::PLATFORM;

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
}

impl NixSpec {
    pub fn attr(flake: &str, attr: Option<&str>) -> Self {
        NixSpec {
            flake: flake.to_owned(),
            select: Select::Attr(attr.map(str::to_owned)),
            dir: None,
            inputs: BTreeMap::new(),
        }
    }

    pub fn expr(flake: &str, expr: &str) -> Self {
        NixSpec {
            flake: flake.to_owned(),
            select: Select::Expr(expr.to_owned()),
            dir: None,
            inputs: BTreeMap::new(),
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
        }
        to_value(&Key {
            kind: "nix",
            flake: &self.flake,
            select: &self.select,
            system: PLATFORM,
            inputs: &self.inputs,
        })
        .expect("a key is plain data")
    }

    /// A local flake is re-checked on every resolve: editing it (or its `flake.lock`)
    /// changes its NAR hash. Remote refs stay pinned until the lock entry is updated.
    pub fn is_local(&self) -> bool {
        let f = self.flake.as_str();
        ["path:", "git+file:", "file:", "/", "."]
            .iter()
            .any(|p| f.starts_with(p))
    }
}

/// An input of a plain-expression `nix` node (D-84): a xin object or a Nix path.
#[serde_with::serde_as]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ExprInput {
    Object(#[serde_as(as = "xin_store::Oh")] Id),
    Nix(NixPath),
}

/// A `nix` node without a flake (D-84): `expr` is a function of an attribute set, the inputs
/// by name and `system`, evaluated purely. Its canonical value is the lock key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExprSpec {
    pub expr: String,
    pub inputs: BTreeMap<String, ExprInput>,
}

/// The inputs as Nix attributes, each a locked tree (pure mode refuses plain paths, even in
/// `/nix/store`): `"name" = builtins.fetchTree { … }; …`.
pub(crate) fn input_attrs(store: &Store, inputs: &BTreeMap<String, ExprInput>) -> Result<String> {
    let mut attrs = String::new();
    for (name, input) in inputs {
        let failed = |why: String| NixError::Input {
            name: name.clone(),
            why,
        };
        let (path, nar_hash) = match input {
            ExprInput::Object(oh) => {
                let p = store.mount_source(oh).pass()?;
                (
                    p.to_string_lossy().into_owned(),
                    store.object_nar_hash(oh).pass()?,
                )
            }
            ExprInput::Nix(p) => match store.nix_import(p).pass()? {
                Some(rec) => (p.as_str().to_owned(), rec.nar_hash),
                None => {
                    return Err(Report::new(failed(format!(
                        "{p} is not imported into this store"
                    ))));
                }
            },
        };
        attrs.push_str(&format!(
            "{} = builtins.fetchTree {{ type = \"path\"; path = {}; narHash = {}; }}; ",
            nix_string(name),
            nix_string(&path),
            nix_string(&nar_hash)
        ));
    }
    Ok(attrs)
}

/// The store objects among `inputs`: protected from GC while Nix reads them.
fn input_objects(inputs: &BTreeMap<String, ExprInput>) -> impl Iterator<Item = Id> + '_ {
    inputs.values().filter_map(|i| match i {
        ExprInput::Object(oh) => Some(*oh),
        ExprInput::Nix(_) => None,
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

    /// The expression Nix evaluates: `expr` applied to the inputs and `system`.
    pub(crate) fn wrapped(&self, store: &Store) -> Result<String> {
        let attrs = input_attrs(store, &self.inputs)?;
        Ok(format!(
            "let inputs = {{ {attrs}system = {}; }}; in ({}) inputs",
            nix_string(PLATFORM),
            self.expr
        ))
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
            let mut cmd = nix_cmd();
            cmd.args([
                "build",
                "--no-link",
                "--json",
                "--pure-eval",
                "--expr",
                &spec.wrapped(store)?,
            ]);
            let got = build_json(&mut cmd)?;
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
    let build = |locked: &str| {
        build(
            spec.dir.as_deref(),
            locked,
            &spec.select,
            &input_attrs(store, &spec.inputs)?,
        )
    };

    let resolved = match pinned {
        Some(p) if !spec.is_local() => Resolved {
            how: How::Pinned,
            ..p
        },
        _ => {
            let (url, nar_hash) = flake_metadata(spec.dir.as_deref(), &spec.flake)?;
            match pinned {
                Some(p) if p.source_nar_hash == nar_hash => Resolved {
                    how: How::Unchanged,
                    ..p
                },
                _ => Resolved {
                    paths: build(&url)?,
                    locked: url,
                    source_nar_hash: nar_hash,
                    how: How::Resolved,
                },
            }
        }
    };
    // A pin is only a record of what Nix said; make sure the paths really exist (they
    // may have been garbage-collected) by building the locked flake again.
    if resolved.how != How::Resolved && !resolved.paths.iter().all(|p| present(store, p)) {
        let got = build(&resolved.locked)?;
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

/// A flake node's pin in `xin.lock`.
#[derive(Serialize, Deserialize)]
struct Pin {
    locked: String,
    source_nar_hash: String,
    paths: Vec<NixPath>,
}

fn pin_value(r: &Resolved) -> Value {
    to_value(&Pin {
        locked: r.locked.clone(),
        source_nar_hash: r.source_nar_hash.clone(),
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
        how: How::Pinned,
    })
}

/// Is `p` there to use: copied into `store` (D-106), or in the host's `/nix/store`?
fn present(store: &Store, p: &NixPath) -> bool {
    copied(store, p) || p.as_path().exists()
}

/// Copied into `store`, closure and all (D-106): it needs neither the host's Nix nor a root.
pub(crate) fn copied(store: &Store, p: &NixPath) -> bool {
    matches!(store.nix_import(p), Ok(Some(NixImport { mode: ImportMode::Copied(oh), .. })) if store.available(&oh))
}

/// Import Nix paths and their closures into `store` as `rooted` (D-14): one import
/// record per path, one indirect Nix GC root per requested path (Nix keeps the rest
/// of each closure alive). Paths already copied (D-106) are left as they are.
pub fn import_rooted(store: &Store, paths: &[NixPath]) -> Result<()> {
    let paths: Vec<NixPath> = paths
        .iter()
        .filter(|p| !copied(store, p))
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
            nix(Command::new("nix-store")
                .arg("--realise")
                .arg(p.as_str())
                .arg("--add-root")
                .arg(&link))?;
        }
    }
    let mut cmd = nix_cmd();
    cmd.args(["path-info", "--json", "--recursive"])
        .args(paths.iter().map(NixPath::as_str));
    let infos = path_info(&mut cmd)?;
    for rec in infos {
        // An existing copied import stays copied.
        if store
            .nix_import(&rec.path)
            .pass()?
            .is_none_or(|old| old.mode == ImportMode::Rooted)
        {
            store.put_nix_import(&rec).pass()?;
        }
    }
    Ok(())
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
    let dir = fs::canonicalize(store.root().join("roots/nix"))
        .pass::<StoreError>()
        .pass()?;
    let mut done = Vec::new();
    for (link, p) in links {
        if known.contains(&dir.join(link.file_name().expect("a root link has a name"))) {
            continue;
        }
        store.protect_nix([&p]).pass()?;
        nix(Command::new("nix-store")
            .arg("--realise")
            .arg(p.as_str())
            .arg("--add-root")
            .arg(&link))?;
        done.push(p);
    }
    Ok(done)
}

pub(crate) fn nix_cmd() -> Command {
    let mut c = Command::new("nix");
    c.args(["--extra-experimental-features", "nix-command flakes"]);
    c
}

/// A command as one line of shell: quoted where needed, so it reads (and pastes) as one;
/// an argument with newlines or other control characters as `$'…'`.
pub(crate) fn describe(cmd: &Command) -> String {
    let mut parts = vec![cmd.get_program().to_string_lossy().into_owned()];
    parts.extend(cmd.get_args().map(|a| shell_quote(&a.to_string_lossy())));
    parts.join(" ")
}

fn shell_quote(a: &str) -> String {
    if !a.is_empty()
        && a.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=+@#^,%".contains(&b))
    {
        a.to_owned()
    } else if a.chars().any(char::is_control) {
        let mut q = String::from("$'");
        for c in a.chars() {
            match c {
                '\n' => q.push_str("\\n"),
                '\t' => q.push_str("\\t"),
                '\\' | '\'' => {
                    q.push('\\');
                    q.push(c);
                }
                c if c.is_control() => q.push_str(&format!("\\x{:02x}", c as u32)),
                c => q.push(c),
            }
        }
        q.push('\'');
        q
    } else {
        format!("'{}'", a.replace('\'', "'\\''"))
    }
}

/// nixpkgs refused a package for its config: Nix's advice (environment variables,
/// `~/.config/nixpkgs`) doesn't reach a xin node, so say what does (D-89).
fn config_hint(stderr: &str) -> Option<&'static str> {
    if stderr.contains("has an unfree license") {
        Some(
            "In xin, take it from a package set that allows it: `nixpkgs.with_(under=\"/unfree\", allow_unfree=True).pkg(…)`.",
        )
    } else if stderr.contains("is marked as insecure") {
        Some(
            "In xin, allow it in a package set: `nixpkgs.with_(config={\"permittedInsecurePackages\": [\"<name>-<version>\"]})`.",
        )
    } else if stderr.contains("is marked as broken") {
        Some("In xin, allow it in a package set: `nixpkgs.with_(config={\"allowBroken\": True})`.")
    } else {
        None
    }
}

/// Run a Nix command; stdout on success, stderr (tail) in the error otherwise.
pub(crate) fn nix(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd.output().map_err(|source| NixError::Spawn {
        cmd: describe(cmd),
        source,
    })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = err.lines().collect();
        let mut stderr = lines[lines.len().saturating_sub(25)..].join("\n");
        if let Some(hint) = config_hint(&err) {
            stderr.push_str("\n\n");
            stderr.push_str(hint);
        }
        return Err(Report::new(NixError::Failed {
            cmd: describe(cmd),
            stderr,
        }));
    }
    Ok(out.stdout)
}

pub(crate) fn json(cmd: &mut Command) -> Result<Value> {
    let out = nix(cmd)?;
    Value::decode_lenient(&out).map_err(|e| {
        Report::new(NixError::Parse {
            cmd: describe(cmd),
            why: e.to_string(),
        })
    })
}

/// The locked URL and source NAR hash of a flake. `--no-update-lock-file`: a flake
/// whose `flake.lock` is missing entries or out of date is an error, not silently
/// re-locked (that would make the result depend on upstream state).
pub(crate) fn flake_metadata(dir: Option<&Path>, flake: &str) -> Result<(String, String)> {
    let mut cmd = nix_cmd();
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    cmd.args([
        "flake",
        "metadata",
        "--json",
        "--no-update-lock-file",
        flake,
    ]);
    let v = match json(&mut cmd) {
        Err(e) if matches!(e.current_context(), NixError::Failed { stderr, .. } if needs_relock(stderr)) =>
        {
            let NixError::Failed { cmd, stderr } = e.current_context() else {
                unreachable!()
            };
            return Err(match lock_changes(dir, flake) {
                Some(changes) => {
                    let stale = NixError::StaleFlakeLock {
                        cmd: cmd.clone(),
                        stderr: stderr.clone(),
                        flake: flake.to_owned(),
                        changes,
                    };
                    e.change_context(stale)
                }
                None => e,
            });
        }
        r => r?,
    };
    let bad = |why: &str| NixError::Parse {
        cmd: describe(&cmd),
        why: why.to_owned(),
    };
    let Value::Object(m) = v else {
        return Err(Report::new(bad("not an object")));
    };
    let Some(Value::Str(url)) = m.get("url") else {
        return Err(Report::new(bad("no locked url")));
    };
    let Some(Value::Object(locked)) = m.get("locked") else {
        return Err(Report::new(bad("no locked")));
    };
    let Some(Value::Str(nar_hash)) = locked.get("narHash") else {
        return Err(Report::new(bad("no narHash")));
    };
    Ok((url.clone(), nar_hash.clone()))
}

/// Does this `--no-update-lock-file` failure mean the flake's lock file needs changes?
/// Nix words it one way for a flake it could write to and another for one it can't.
fn needs_relock(stderr: &str) -> bool {
    stderr.contains("requires lock file changes but they're not allowed")
        || stderr.contains("cannot write modified lock file")
}

/// What Nix would change in the flake's `flake.lock`: the same metadata call with
/// `--no-write-lock-file`, which re-locks in memory and lists the changes as a warning.
/// `None` if that fails too or lists nothing (then the original error stands).
fn lock_changes(dir: Option<&Path>, flake: &str) -> Option<String> {
    let mut cmd = nix_cmd();
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    cmd.args(["flake", "metadata", "--json", "--no-write-lock-file", flake]);
    let out = cmd.output().ok()?;
    parse_lock_changes(&String::from_utf8_lossy(&out.stderr))
}

/// The change list of Nix's `warning: not writing modified lock file …:` (bullets and
/// their indented continuation lines).
fn parse_lock_changes(stderr: &str) -> Option<String> {
    let mut lines = stderr
        .lines()
        .skip_while(|l| !l.starts_with("warning: not writing modified lock file"));
    lines.next()?;
    let changes: Vec<&str> = lines
        .take_while(|l| l.starts_with('•') || l.starts_with(char::is_whitespace))
        .collect();
    (!changes.is_empty()).then(|| changes.join("\n"))
}

/// Quote a string as a Nix string literal.
fn nix_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '$' => out.push_str("\\$"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Evaluate and build the selection from the locked flake; the output paths. `inputs`: Nix
/// attributes the expression sees as `inputs` (D-87).
pub(crate) fn build(
    dir: Option<&Path>,
    locked: &str,
    select: &Select,
    inputs: &str,
) -> Result<Vec<NixPath>> {
    let mut cmd = nix_cmd();
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    cmd.args(["build", "--no-link", "--json", "--no-update-lock-file"]);
    installable(&mut cmd, locked, select, inputs);
    build_json(&mut cmd)
}

/// The selection from the locked flake as the installable arguments of a Nix command.
pub(crate) fn installable(cmd: &mut Command, locked: &str, select: &Select, inputs: &str) {
    match select {
        Select::Attr(None) => {
            cmd.arg(locked);
        }
        Select::Attr(Some(a)) => {
            cmd.arg(format!("{locked}#{a}"));
        }
        Select::Expr(e) => {
            let expr = format!(
                "let f = builtins.getFlake {url}; inputs = {{ {inputs}}}; s = {sys}; pkgs = f.legacyPackages.${{s}} or f.packages.${{s}}; in ({e}) pkgs",
                url = nix_string(locked),
                sys = nix_string(PLATFORM),
            );
            cmd.args(["--expr", &expr]);
        }
    }
}

/// Run `nix build --json …`; the output paths.
pub(crate) fn build_json(cmd: &mut Command) -> Result<Vec<NixPath>> {
    let v = json(cmd)?;
    let bad = |why: &str| NixError::Parse {
        cmd: describe(cmd),
        why: why.to_owned(),
    };
    let Value::Array(results) = v else {
        return Err(Report::new(bad("not an array")));
    };
    let mut paths = Vec::new();
    for r in &results {
        // A store path that is no derivation's output (`builtins.toFile`, a source) is itself.
        if let Value::Str(p) = r {
            paths.push(NixPath::new(p).map_err(|e| bad(&e.to_string()))?);
            continue;
        }
        let Value::Object(m) = r else {
            return Err(Report::new(bad("result is not an object")));
        };
        let Some(Value::Object(outputs)) = m.get("outputs") else {
            return Err(Report::new(bad("no outputs")));
        };
        for p in outputs.values() {
            let Value::Str(p) = p else {
                return Err(Report::new(bad("output path")));
            };
            paths.push(NixPath::new(p).map_err(|e| bad(&e.to_string()))?);
        }
    }
    if paths.is_empty() {
        return Err(Report::new(bad("no output paths")));
    }
    Ok(paths)
}

/// `nix path-info --json` → import records (rooted). Accepts both the object form
/// (keyed by path, Nix ≥ 2.19) and the older array form.
pub(crate) fn path_info(cmd: &mut Command) -> Result<Vec<NixImport>> {
    let v = json(cmd)?;
    let bad = |why: String| NixError::Parse {
        cmd: describe(cmd),
        why,
    };
    let entries: Vec<(String, &Value)> = match &v {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Value::Array(a) => a
            .iter()
            .map(|e| match e {
                Value::Object(m) => match m.get("path") {
                    Some(Value::Str(p)) => Ok((p.clone(), e)),
                    _ => Err(Report::new(bad("entry without path".into()))),
                },
                _ => Err(Report::new(bad("entry is not an object".into()))),
            })
            .collect::<Result<_>>()?,
        _ => return Err(Report::new(bad("not an object or array".into()))),
    };
    entries
        .into_iter()
        .map(|(p, info)| {
            let path = NixPath::new(&p).map_err(|e| bad(e.to_string()))?;
            let Value::Object(m) = info else {
                return Err(Report::new(bad(format!("{p}: not valid in the Nix store"))));
            };
            let strs = |k: &str| match m.get(k) {
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|x| match x {
                        Value::Str(s) => Ok(s.clone()),
                        _ => Err(Report::new(bad(format!("{p}: {k}")))),
                    })
                    .collect::<Result<Vec<_>>>(),
                None | Some(Value::Null) => Ok(vec![]),
                _ => Err(Report::new(bad(format!("{p}: {k}")))),
            };
            let refs = strs("references")?
                .iter()
                .filter(|r| **r != p)
                .map(|r| NixPath::new(r).map_err(|e| Report::new(bad(e.to_string()))))
                .collect::<Result<Vec<_>>>()?;
            Ok(NixImport {
                nar_hash: match m.get("narHash") {
                    Some(Value::Str(h)) => h.clone(),
                    _ => return Err(Report::new(bad(format!("{p}: narHash")))),
                },
                nar_size: match m.get("narSize") {
                    Some(Value::Int(n)) if *n >= 0 => *n as u64,
                    _ => return Err(Report::new(bad(format!("{p}: narSize")))),
                },
                refs,
                sigs: strs("signatures")?,
                mode: ImportMode::Rooted,
                path,
            })
        })
        .collect()
}

/// Is `nix` usable here (for tests and diagnostics)?
pub fn available() -> bool {
    Path::new("/nix/store").is_dir()
        && nix_cmd()
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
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

    #[test]
    fn shell_quote_keeps_one_line() {
        assert_eq!(shell_quote("build"), "build");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(
            shell_quote("x:\n  f 'a' \\ b\tc"),
            "$'x:\\n  f \\'a\\' \\\\ b\\tc'"
        );
        assert_eq!(shell_quote("\u{7}"), "$'\\x07'");
    }

    #[test]
    fn stale_lock_changes() {
        let stderr = "unpacking 'github:o/r/26eb' into the Git cache...\n\
            warning: not writing modified lock file of flake 'github:o/r':\n\
            • Added input 'nixpkgs_26_05':\n    'github:NixOS/nixpkgs/8c50?narHash=sha256-md0' (2026-05-30)\n\
            • Removed input 'old'\n\
            {\"locked\": {}}\n";
        assert_eq!(
            parse_lock_changes(stderr).as_deref(),
            Some(
                "• Added input 'nixpkgs_26_05':\n    'github:NixOS/nixpkgs/8c50?narHash=sha256-md0' (2026-05-30)\n• Removed input 'old'"
            )
        );
        assert_eq!(
            parse_lock_changes("warning: not writing modified lock file of flake 'x':\n"),
            None
        );
        assert_eq!(parse_lock_changes("error: something else"), None);
        assert!(needs_relock(
            "error: cannot write modified lock file of flake 'github:o/r' (use '--no-write-lock-file' to ignore)"
        ));
        assert!(needs_relock(
            "error: flake 'path:/f' requires lock file changes but they're not allowed due to '--no-update-lock-file'"
        ));
        assert!(!needs_relock("error: attribute 'x' missing"));
    }
}
