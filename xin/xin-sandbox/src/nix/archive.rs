//! Archiving `nix` nodes (D-106): copy what their pinned paths were made from into the
//! xin store (the derivations, the plain sources, the outputs of the fixed-output
//! derivations, the flake's sources), so that the store has the whole picture and needs
//! neither the host's Nix store nor the network to know how a tool was built.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::path::Path;
use std::process::Command;

use serde::Deserialize;
use xin_store::{
    LockFile, Log, NixArchive, NixFault, NixImport, NixPath, Pass, Report, Store, Value, from_value,
};

use super::{
    ExprInput, ExprSpec, NixCommand, NixError, NixSpec, Select, input_attrs, offline::Offline,
    parse_paths, parse_pin, run,
};

type Result<T, E = Report<NixError>> = std::result::Result<T, E>;

/// A `nix` node of the lock file, as it was pinned.
#[derive(Clone, Debug)]
pub struct Pinned {
    /// The jobs that use it.
    pub used_by: BTreeSet<String>,
    pub node: PinnedNode,
    pub paths: Vec<NixPath>,
}

#[derive(Clone, Debug)]
pub enum PinnedNode {
    /// A flake node (D-35), with its locked URL and its overridden inputs, locked (D-141).
    Flake {
        spec: NixSpec,
        locked: String,
        overrides: BTreeMap<String, String>,
    },
    /// A plain expression (D-84).
    Expr(ExprSpec),
}

impl PinnedNode {
    /// A Nix command over the node, as pinned: `args`, then the installable or expression.
    fn command(&self, store: &Store, args: &[&str]) -> Result<NixCommand> {
        match self {
            PinnedNode::Flake {
                spec,
                locked,
                overrides,
            } => spec.command(store, locked, overrides, args),
            PinnedNode::Expr(spec) => Ok(spec.command(store, args)?.into()),
        }
    }

    /// What evaluating the flake from its archived sources must be told of them (D-193).
    fn source_info(&self) -> Result<BTreeMap<String, BTreeMap<String, Value>>> {
        let PinnedNode::Flake {
            spec,
            locked,
            overrides,
        } = self
        else {
            return Ok(BTreeMap::new());
        };
        let flake = [("", locked)].into_iter();
        flake
            .chain(overrides.iter().map(|(at, url)| (at.as_str(), url)))
            .map(|(at, url)| Ok((at.to_owned(), run::source_info(spec.dir.as_deref(), url)?)))
            .collect()
    }

    /// The derivations (or plain paths) the node evaluates to in `off`, from the sources of its
    /// archive `a`, which this puts there (D-193).
    fn evaluate(&self, store: &Store, off: &Offline, a: &NixArchive) -> Result<Vec<NixPath>> {
        let inputs = match self {
            PinnedNode::Flake { spec, .. } => &spec.inputs,
            PinnedNode::Expr(spec) => &spec.inputs,
        };
        for (at, p) in &a.sources {
            // An expression's inputs are put there as it takes them, below.
            if at
                .strip_prefix("inputs.")
                .is_none_or(|n| !inputs.contains_key(n))
            {
                off.add_source(store, p)?;
            }
        }
        let attrs = input_attrs(store, inputs, &|p| off.add(&p, "source"))?;
        let nix = || off.nix();
        let (spec, overrides) = match self {
            PinnedNode::Flake {
                spec, overrides, ..
            } => (spec, overrides),
            PinnedNode::Expr(spec) => {
                return evaluated(|args| Ok(spec.command_with(&nix, &attrs, args).into()));
            }
        };
        let at = |at: &str| {
            let none = BTreeMap::new();
            let info = a.source_info.get(at).unwrap_or(&none);
            match a.sources.get(at) {
                Some(p) => off.flake_ref(store, p, info),
                None => Err(Report::new(NixError::Input {
                    name: at.to_owned(),
                    why: "its source is not in the archive".to_owned(),
                })),
            }
        };
        let flake = at("")?;
        let overrides = overrides
            .keys()
            .map(|k| Ok((k.clone(), at(k)?)))
            .collect::<Result<_>>()?;
        evaluated(|args| spec.command_with(&nix, off.dir(), &flake, &overrides, &attrs, args))
    }

    /// Evaluate and build the node, as pinned; the output paths.
    fn build(&self, store: &Store) -> Result<Vec<NixPath>> {
        match self {
            PinnedNode::Flake {
                spec,
                locked,
                overrides,
            } => spec.build(store, locked, overrides),
            PinnedNode::Expr(spec) => spec.build(store),
        }
    }
}

/// The derivations a node evaluates to, or the path itself if no derivation makes it
/// (`builtins.toFile`, a source). `command`: a Nix command over the node, from its arguments.
fn evaluated(command: impl Fn(&[&str]) -> Result<NixCommand>) -> Result<Vec<NixPath>> {
    match run::paths(&mut command(&["path-info", "--derivation"])?.cmd) {
        Err(e) if matches!(e.current_context(), NixError::Failed { stderr, .. } if stderr.contains("does not have a known deriver")) => {
            run::paths(&mut command(&["path-info"])?.cmd)
        }
        r => r,
    }
}

impl Pinned {
    /// How it reads in a message: the flake and attribute, or the expression.
    pub fn describe(&self) -> String {
        match &self.node {
            PinnedNode::Flake { spec, .. } => match &spec.select {
                Select::Attr(None) => spec.flake.clone(),
                Select::Attr(Some(a)) => format!("{}#{a}", spec.flake),
                Select::Expr(e) => format!("{} ({})", spec.flake, one_line(e)),
            },
            PinnedNode::Expr(e) => one_line(&e.expr),
        }
    }
}

fn one_line(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match s.char_indices().nth(60) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s,
    }
}

/// A `nix` node's lock key, as far as `xin nix archive` reads it.
#[derive(Deserialize)]
struct LockedSpec {
    #[serde(default)]
    inputs: BTreeMap<String, ExprInput>,
    flake: Option<String>,
    attr: Option<String>,
    expr: Option<String>,
    #[serde(default)]
    override_inputs: BTreeMap<String, String>,
}

/// The `nix` nodes pinned in `lock`, those used by one of `jobs` if any are given.
/// `dir`: the project root, which relative flake references are resolved against.
pub fn pinned_nodes(lock: &LockFile, dir: &Path, jobs: &[String]) -> Result<Vec<Pinned>> {
    let mut out = Vec::new();
    for (_, e) in lock.entries() {
        let Value::Object(k) = &e.spec else { continue };
        if k.get("kind") != Some(&Value::str("nix")) {
            continue;
        }
        if !jobs.is_empty() && !e.used_by.iter().any(|u| jobs.contains(u)) {
            continue;
        }
        let bad = |why: &str| NixError::Parse {
            cmd: "xin.lock".into(),
            why: why.to_owned(),
        };
        let k: LockedSpec = from_value(&e.spec).map_err(|e| bad(&e.to_string()))?;
        let node = match k.flake {
            Some(flake) => {
                let select = match (k.attr, k.expr) {
                    (_, Some(e)) => Select::Expr(e),
                    (a, None) => Select::Attr(a),
                };
                let pin = parse_pin(&e.pin)?;
                PinnedNode::Flake {
                    spec: NixSpec {
                        flake,
                        select,
                        dir: Some(dir.to_owned()),
                        inputs: k.inputs,
                        overrides: k.override_inputs,
                    },
                    locked: pin.locked,
                    overrides: pin.overrides,
                }
            }
            None => PinnedNode::Expr(ExprSpec {
                expr: k.expr.ok_or_else(|| bad("expr"))?,
                inputs: k.inputs,
            }),
        };
        out.push(Pinned {
            used_by: e.used_by.clone(),
            node,
            paths: parse_paths(&e.pin)?,
        });
    }
    Ok(out)
}

/// What archiving one pinned path did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Archived {
    pub path: NixPath,
    pub drv: Option<NixPath>,
    /// Derivations in its build graph, and how many of them are fixed-output (downloads).
    pub derivations: usize,
    pub fods: usize,
    /// Flake sources (the flake and its inputs).
    pub sources: usize,
    /// Nix paths copied into the store now (not before), and their NAR size.
    pub copied: usize,
    pub copied_bytes: u64,
}

/// The pinned paths of `node` without an archive, or whose archive has lost copies (or can't
/// be read): what [`archive`] makes anew.
pub fn unarchived<'a>(store: &Store, node: &'a Pinned) -> Vec<&'a NixPath> {
    let done = |p: &NixPath| store.nix_archived(p).unwrap_or(false);
    node.paths.iter().filter(|p| !done(p)).collect()
}

/// What [`verify`] found of one pinned path.
#[derive(Clone, Debug)]
pub struct Verified {
    pub path: NixPath,
    /// Nix paths its archive consists of.
    pub paths: usize,
    /// What is wrong, by path.
    pub faults: Vec<(NixPath, NixFault)>,
}

/// Copies already read, and what was wrong with them: tools share most of their paths.
#[derive(Default)]
pub struct Checked {
    faults: BTreeMap<NixPath, Option<NixFault>>,
    /// The NAR size of the copies read.
    pub bytes: u64,
}

impl Checked {
    /// How many Nix paths were looked at.
    pub fn paths(&self) -> usize {
        self.faults.len()
    }

    fn check(&mut self, store: &Store, p: &NixPath) -> Result<Option<NixFault>> {
        if let Some(f) = self.faults.get(p) {
            return Ok(f.clone());
        }
        let fault = store.check_nix_copy(p).pass()?;
        if matches!(fault, None | Some(NixFault::Damaged { .. }))
            && let Some(rec) = store.nix_import(p).pass()?
        {
            self.bytes += rec.nar_size;
        }
        self.faults.insert(p.clone(), fault.clone());
        Ok(fault)
    }
}

/// Is everything the archives of `node` consist of here, as Nix had it (D-192)? One entry per
/// pinned path. Reads every copy; needs neither Nix nor the network. With `offline`: do the
/// archives also have all that evaluating the node and starting its build takes (D-193)? That
/// needs Nix; a node with something missing or damaged isn't evaluated.
pub fn verify(
    store: &Store,
    node: &Pinned,
    checked: &mut Checked,
    offline: Option<&Offline>,
) -> Result<Vec<Verified>> {
    let mut out = Vec::new();
    for p in &node.paths {
        out.push(verify_copies(store, p, checked)?);
    }
    if let Some(off) = offline
        && out.iter().all(|v| v.faults.is_empty())
    {
        verify_eval(store, node, off, &mut out)?;
    }
    Ok(out)
}

/// The copies of the archive of `p`, and its log.
fn verify_copies(store: &Store, p: &NixPath, checked: &mut Checked) -> Result<Verified> {
    let mut v = Verified {
        path: p.clone(),
        paths: 0,
        faults: Vec::new(),
    };
    let Some(a) = store.nix_archive(p).pass()? else {
        v.faults.push((p.clone(), NixFault::NotArchived));
        return Ok(v);
    };
    let closure = store.nix_archive_closure(&a).pass()?;
    v.paths = closure.len();
    for q in closure {
        if let Some(f) = checked.check(store, &q)? {
            v.faults.push((q, f));
        }
    }
    if let Some(log) = a.log
        && store.read_log_bytes(&log).is_none()
    {
        v.faults.push((p.clone(), NixFault::NoLog(log)));
    }
    Ok(v)
}

/// Evaluate `node` in `off` from its archived sources. It must give the archived derivations;
/// their names are hashes of all they are made of, so then the whole build graph is the same.
/// Whatever that graph starts from (plain sources, downloads) must be in the archive.
fn verify_eval(store: &Store, node: &Pinned, off: &Offline, out: &mut [Verified]) -> Result<()> {
    // All paths of a node were made from the same sources.
    let mut got: Option<Result<Vec<NixPath>, String>> = None;
    for v in out {
        let Some(a) = store.nix_archive(&v.path).pass()? else {
            continue;
        };
        if a.source_info.is_empty() && matches!(node.node, PinnedNode::Flake { .. }) {
            v.faults.push((v.path.clone(), NixFault::NoSourceInfo));
            continue;
        }
        let got = match &mut got {
            Some(g) => g,
            none => {
                let r = match node.node.evaluate(store, off, &a) {
                    Ok(paths) => Ok(paths),
                    Err(e) => match e.current_context() {
                        NixError::Failed { stderr, .. } => Err(why_not_evaluated(stderr)),
                        NixError::Input { .. } => Err(e.to_string()),
                        _ => return Err(e),
                    },
                };
                none.insert(r)
            }
        };
        let want = a.drv.as_ref().unwrap_or(&a.path);
        match got {
            Err(why) => {
                let fault = NixFault::NotEvaluated(why.clone());
                v.faults.push((v.path.clone(), fault));
            }
            Ok(got) if !got.contains(want) => {
                let fault = NixFault::OtherDerivation { got: got.clone() };
                v.faults.push((want.clone(), fault));
            }
            Ok(_) => {
                let has = store.nix_archive_closure(&a).pass()?;
                if let Some(drv) = &a.drv {
                    v.faults.extend(
                        needed(off, drv)?
                            .into_iter()
                            .filter(|p| !has.contains(p))
                            .map(|p| (p, NixFault::NotInArchive)),
                    );
                }
            }
        }
    }
    Ok(())
}

/// What building `drv`, evaluated in `off`, takes: the derivations and plain sources of its
/// build graph, and what its fixed-output derivations download.
fn needed(off: &Offline, drv: &NixPath) -> Result<BTreeSet<NixPath>> {
    let mut cmd = off.nix_store();
    cmd.args(["--query", "--requisites", drv.as_str()]);
    let mut all: BTreeSet<NixPath> = run::paths(&mut cmd)?.into_iter().collect();
    let drvs: Vec<NixPath> = all.iter().filter(|p| p.is_drv()).cloned().collect();
    let fods = fixed_output(&|| off.nix(), &drvs)?;
    if !fods.is_empty() {
        let mut cmd = off.nix_store();
        cmd.args(["--query", "--outputs"])
            .args(fods.iter().map(NixPath::as_str));
        all.extend(run::paths(&mut cmd)?);
    }
    Ok(all)
}

/// The error at the end of Nix's trace, and what it means here.
fn why_not_evaluated(stderr: &str) -> String {
    let at = stderr.rfind("error: ").unwrap_or(0);
    let mut why = stderr[at..].trim().to_owned();
    if why.contains("allow-import-from-derivation") {
        why.push_str(
            "\nIt builds something while it is being evaluated (import from derivation), \
             and the archive doesn't have what that takes",
        );
    }
    why
}

/// Archive the pinned paths of `node` that aren't archived yet (D-106). Returns one entry
/// per path archived now.
pub fn archive(store: &Store, node: &Pinned) -> Result<Vec<Archived>> {
    // Archives made before their build logs, or what evaluating again needs, were kept get
    // them now.
    for p in &node.paths {
        let Ok(Some(mut a)) = store.nix_archive(p) else {
            continue;
        };
        let old = a.clone();
        if a.log.is_none() && a.drv.is_some() {
            a.log = keep_log(store, p)?;
        }
        if a.source_info.is_empty() {
            a.source_info = node.node.source_info()?;
        }
        if a != old {
            store.put_nix_archive(&a).pass()?;
        }
    }
    let todo = unarchived(store, node);
    if todo.is_empty() {
        return Ok(Vec::new());
    }
    // The pinned paths themselves must exist on the host to be copied (and, for paths a
    // derivation makes, to be checked against it): Nix builds or downloads them again.
    if !todo.iter().all(|p| p.as_path().exists()) {
        let got = node.node.build(store)?;
        check_pin(&node.describe(), &node.paths, &got)?;
    }
    // 1. The derivations (re-created if Nix collected them or never had them).
    let drvs: Vec<NixPath> = evaluated(|args| node.node.command(store, args))?
        .into_iter()
        .filter(NixPath::is_drv)
        .collect();
    let mut drv_of: BTreeMap<NixPath, NixPath> = BTreeMap::new();
    for d in &drvs {
        let mut cmd = Command::new("nix-store");
        cmd.args(["--query", "--outputs", d.as_str()]);
        for out in run::paths(&mut cmd)? {
            drv_of.insert(out, d.clone());
        }
    }
    for p in &todo {
        if !drv_of.contains_key(*p) && !drvs.is_empty() {
            return Err(Report::new(NixError::ArchiveMismatch {
                node: node.describe(),
                path: (*p).clone(),
                drvs: drvs.clone(),
            }));
        }
    }

    // 2. The build graph: every derivation and plain source the derivations depend on.
    let mut graph: BTreeSet<NixPath> = BTreeSet::new();
    if !drvs.is_empty() {
        let mut cmd = Command::new("nix-store");
        cmd.args(["--query", "--requisites"])
            .args(drvs.iter().map(NixPath::as_str));
        graph.extend(run::paths(&mut cmd)?);
    }
    let all_drvs: Vec<NixPath> = graph.iter().filter(|p| p.is_drv()).cloned().collect();

    // 3. The fixed-output derivations, and their outputs (Nix downloads what it hasn't got).
    let fods = fixed_output(&run::nix_cmd, &all_drvs)?;
    let mut fod_out: BTreeMap<NixPath, NixPath> = BTreeMap::new();
    if !fods.is_empty() {
        let mut cmd = Command::new("nix-store");
        cmd.arg("--realise").args(fods.iter().map(NixPath::as_str));
        run::run(&mut cmd)?;
        // A fixed-output derivation has exactly one output; Nix answers in argument order.
        let mut cmd = Command::new("nix-store");
        cmd.args(["--query", "--outputs"])
            .args(fods.iter().map(NixPath::as_str));
        let outs = run::paths(&mut cmd)?;
        if outs.len() != fods.len() {
            return Err(Report::new(NixError::Parse {
                cmd: run::describe(&cmd),
                why: format!(
                    "{} outputs for {} fixed-output derivations",
                    outs.len(),
                    fods.len()
                ),
            }));
        }
        fod_out.extend(fods.iter().cloned().zip(outs));
    }

    // 4. What evaluation read.
    let mut sources: BTreeMap<String, NixPath> = BTreeMap::new();
    let inputs = match &node.node {
        PinnedNode::Flake {
            spec,
            locked,
            overrides,
        } => {
            let mut cmd = run::nix_cmd();
            if let Some(d) = &spec.dir {
                cmd.current_dir(d);
            }
            cmd.args([
                "flake",
                "archive",
                "--json",
                "--no-update-lock-file",
                locked,
            ]);
            run::override_args(&mut cmd, overrides);
            flake_sources(&run::json(&mut cmd)?, "", &mut sources).map_err(|why| {
                NixError::Parse {
                    cmd: run::describe(&cmd),
                    why,
                }
            })?;
            &spec.inputs
        }
        PinnedNode::Expr(spec) => &spec.inputs,
    };
    for (name, i) in inputs {
        if let ExprInput::Nix(p) = i {
            sources.insert(format!("inputs.{name}"), p.clone());
        }
    }

    let source_info = node.node.source_info()?;

    // Copy all of it, closed over Nix references, references first.
    let made_from: BTreeSet<NixPath> = graph
        .iter()
        .chain(fod_out.values())
        .chain(sources.values())
        .cloned()
        .collect();
    let wanted: BTreeSet<NixPath> = made_from
        .iter()
        .chain(todo.iter().copied())
        .cloned()
        .collect();
    store.protect_nix(wanted.iter()).pass()?;
    let mut cmd = run::nix_cmd();
    cmd.args(["path-info", "--json", "--recursive"])
        .args(wanted.iter().map(NixPath::as_str));
    let infos: BTreeMap<NixPath, NixImport> = run::path_info(&mut cmd)?
        .into_iter()
        .map(|r| (r.path.clone(), r))
        .collect();
    store.protect_nix(infos.keys()).pass()?;
    let (copied_now, copied_bytes) = copy_closure(store, &infos)?;

    // Records, and the copies replace the roots.
    let at_ms = jiff::Timestamp::now().as_millisecond();
    // The paths of `infos` that `roots` reach.
    let known = |ps: &mut dyn Iterator<Item = &NixPath>| -> Vec<NixPath> {
        ps.filter(|p| infos.contains_key(*p)).cloned().collect()
    };
    let closure = |roots: &mut dyn Iterator<Item = &NixPath>| -> BTreeSet<NixPath> {
        xin_store::walk::reach(known(roots), |p| {
            Ok::<_, Infallible>(known(&mut infos[p].refs.iter()))
        })
        .unwrap_or_else(|e| match e {})
    };
    let mut done = Vec::new();
    for p in todo {
        let drv = drv_of.get(p).cloned();
        let (mine, derivations, fod_count) = match &drv {
            Some(d) => {
                // This path's own build graph (a node with several outputs shares one).
                let mine = closure(&mut std::iter::once(d));
                let n = mine.iter().filter(|x| x.is_drv()).count();
                let outs: Vec<NixPath> = mine
                    .iter()
                    .filter_map(|d| fod_out.get(d))
                    .cloned()
                    .collect();
                let f = outs.len();
                // Their outputs, with what those reference (rarely anything).
                let mut all = closure(&mut outs.iter());
                all.extend(mine);
                (all, n, f)
            }
            None => (BTreeSet::new(), 0, 0),
        };
        let mut paths: BTreeSet<NixPath> = mine;
        paths.extend(sources.values().cloned());
        paths.remove(p);
        // Its build log: Nix keeps it only as long as it keeps the path (a cache's, as long
        // as the cache does). A path no derivation makes was never built.
        let log = match &drv {
            Some(_) => keep_log(store, p)?,
            None => None,
        };
        store
            .put_nix_archive(&NixArchive {
                path: p.clone(),
                drv: drv.clone(),
                sources: sources.clone(),
                source_info: source_info.clone(),
                paths: paths.into_iter().collect(),
                at_ms,
                log,
            })
            .pass()?;
        store.remove_nix_root(p).pass()?;
        done.push(Archived {
            path: p.clone(),
            drv,
            derivations,
            fods: fod_count,
            sources: sources.len(),
            copied: 0,
            copied_bytes: 0,
        });
    }
    // What was copied is counted once, on the first path.
    if let Some(first) = done.first_mut() {
        first.copied = copied_now;
        first.copied_bytes = copied_bytes;
    }
    Ok(done)
}

/// Nix's build log of `p`, stored in `l/`, if Nix has one.
fn keep_log(store: &Store, p: &NixPath) -> Result<Option<Log>> {
    match run::build_log(p.as_str()) {
        Some((text, _)) if !text.is_empty() => Ok(Some(store.put_log(&text).pass()?)),
        _ => Ok(None),
    }
}

/// Copy every path of `infos` into `store`, each after its references. Returns how many
/// were copied now and their NAR size.
fn copy_closure(store: &Store, infos: &BTreeMap<NixPath, NixImport>) -> Result<(usize, u64)> {
    let (mut n, mut bytes) = (0, 0);
    // Depth-first, references first; Nix paths have no reference cycles other than to themselves.
    // A path without a record (outside `infos`) is not copied.
    let order = xin_store::walk::post_order(infos.keys(), |p| {
        Ok::<_, Infallible>(infos.get(p).into_iter().flat_map(|rec| rec.refs.iter()))
    })
    .unwrap_or_else(|e| match e {});
    for rec in order.into_iter().filter_map(|p| infos.get(p)) {
        if store.nix_copy(&rec.path).is_some() {
            continue;
        }
        store.copy_nix_import(rec).pass()?;
        n += 1;
        bytes += rec.nar_size;
    }
    Ok((n, bytes))
}

/// The derivations among `drvs` with a fixed output hash (`nix derivation show`; both the
/// older format, keyed by path, and the newer, under `derivations` and keyed by basename).
pub(super) fn fixed_output(nix: run::Nix, drvs: &[NixPath]) -> Result<BTreeSet<NixPath>> {
    let mut out = BTreeSet::new();
    // In chunks: a big build graph has thousands of derivations.
    for chunk in drvs.chunks(500) {
        let mut cmd = nix();
        cmd.args(["derivation", "show"])
            .args(chunk.iter().map(NixPath::as_str));
        let v = run::json(&mut cmd)?;
        let bad = |why: &str| NixError::Parse {
            cmd: run::describe(&cmd),
            why: why.to_owned(),
        };
        let all = match &v {
            Value::Object(m) => match m.get("derivations") {
                Some(Value::Object(d)) => d,
                _ => m,
            },
            _ => return Err(Report::new(bad("not an object"))),
        };
        for (k, d) in all {
            let p = if k.starts_with('/') {
                NixPath::new(k)
            } else {
                NixPath::from_basename(k)
            };
            let p = p.map_err(|e| bad(&e.to_string()))?;
            let Value::Object(d) = d else {
                return Err(Report::new(bad("derivation is not an object")));
            };
            let Some(Value::Object(outputs)) = d.get("outputs") else {
                return Err(Report::new(bad("no outputs")));
            };
            let fixed = outputs.values().any(|o| matches!(o, Value::Object(o) if o.contains_key("hash") && !o.contains_key("impure")));
            if fixed {
                out.insert(p);
            }
        }
    }
    Ok(out)
}

/// The store paths of `nix flake archive --json`: `{path, inputs: {name: {path, inputs}}}`,
/// by input path (`""` the flake itself, `nixpkgs`, `a/b`).
fn flake_sources(
    v: &Value,
    prefix: &str,
    out: &mut BTreeMap<String, NixPath>,
) -> Result<(), String> {
    let Value::Object(m) = v else {
        return Err("not an object".into());
    };
    if let Some(Value::Str(p)) = m.get("path") {
        out.insert(
            prefix.to_owned(),
            NixPath::new(p).map_err(|e| e.to_string())?,
        );
    }
    if let Some(Value::Object(inputs)) = m.get("inputs") {
        for (name, i) in inputs {
            let key = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            flake_sources(i, &key, out)?;
        }
    }
    Ok(())
}

fn check_pin(node: &str, pinned: &[NixPath], got: &[NixPath]) -> Result<()> {
    if pinned != got {
        return Err(Report::new(NixError::PinMismatch {
            flake: node.to_owned(),
            pinned: pinned.to_vec(),
            got: got.to_vec(),
        }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The nodes `xin nix archive` takes from a lock: all, or those the named jobs use, and how
    /// messages call them.
    #[test]
    fn nodes_of_a_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
        let path = format!("/nix/store/{}-x", "a".repeat(32));
        let pin = Value::object([
            ("locked", Value::str("github:o/r/1")),
            ("source_nar_hash", Value::str("sha256-x")),
            ("paths", Value::Array(vec![Value::str(path)])),
        ]);
        let long = format!("pkgs:\n  pkgs.{}", "é".repeat(80));
        let expr = ExprSpec {
            expr: "{ system, ... }:\n  1".into(),
            inputs: BTreeMap::new(),
        };
        for (key, job) in [
            (NixSpec::attr("github:o/r", None).value(), "a"),
            (NixSpec::attr("github:o/r", Some("tool")).value(), "b"),
            (NixSpec::expr("github:o/r", &long).value(), "b"),
            (expr.value(), "c"),
            (Value::object([("kind", Value::str("url"))]), "b"),
        ] {
            lock.pin(&key, pin.clone(), Some(job));
        }
        let names = |jobs: &[&str]| {
            let jobs: Vec<String> = jobs.iter().map(|j| j.to_string()).collect();
            let nodes = pinned_nodes(&lock, tmp.path(), &jobs).unwrap();
            nodes.iter().map(Pinned::describe).collect::<BTreeSet<_>>()
        };
        let set = |n: &[&str]| n.iter().map(|n| n.to_string()).collect::<BTreeSet<_>>();
        let cut = format!("github:o/r (pkgs: pkgs.{}…)", "é".repeat(49));
        assert_eq!(names(&["b"]), set(&["github:o/r#tool", &cut]));
        assert_eq!(names(&["c"]), set(&["{ system, ... }: 1"]));
        assert_eq!(names(&[]).len(), 4);
    }

    #[test]
    fn the_last_error_says_why() {
        let trace = "error:\n  … while calling\n\n       error: attribute 'x' missing\n";
        assert_eq!(why_not_evaluated(trace), "error: attribute 'x' missing");
        assert_eq!(why_not_evaluated("killed\n"), "killed");
        let ifd = "error: cannot build 'a.drv^out' during evaluation because the option \
                   'allow-import-from-derivation' is disabled";
        assert!(why_not_evaluated(ifd).contains("(import from derivation)"));
    }

    #[test]
    fn a_pin_must_be_what_nix_gives() {
        let p = |c: &str| NixPath::new(&format!("/nix/store/{}-x", c.repeat(32))).unwrap();
        assert!(check_pin("n", &[p("a")], &[p("a")]).is_ok());
        assert!(check_pin("n", &[p("a")], &[p("b")]).is_err());
    }
}
