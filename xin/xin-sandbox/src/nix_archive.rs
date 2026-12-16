//! Archiving `nix` nodes (D-106): copy what their pinned paths were made from into the
//! xin store (the derivations, the plain sources, the outputs of the fixed-output
//! derivations, the flake's sources), so that the store has the whole picture and needs
//! neither the host's Nix store nor the network to know how a tool was built.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::path::Path;
use std::process::Command;

use fs_err as fs;

use serde::Deserialize;
use xin_store::{
    LockFile, NixArchive, NixImport, NixPath, Pass, Report, Store, Value, from_value, passed,
};

use crate::nix::{
    self, ExprInput, ExprSpec, NixError, NixSpec, Select, copied, installable, json, nix_cmd,
    path_info,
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
    /// A flake node (D-35), with its locked URL.
    Flake { spec: NixSpec, locked: String },
    /// A plain expression (D-84).
    Expr(ExprSpec),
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
                let pin = nix::parse_pin(&e.pin)?;
                PinnedNode::Flake {
                    spec: NixSpec {
                        flake,
                        select,
                        dir: Some(dir.to_owned()),
                        inputs: k.inputs,
                    },
                    locked: pin.locked,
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
            paths: nix::parse_paths(&e.pin)?,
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

/// Archive the pinned paths of `node` that aren't archived yet (D-106). Returns one entry
/// per path archived now.
pub fn archive(store: &Store, node: &Pinned) -> Result<Vec<Archived>> {
    let todo: Vec<&NixPath> = node
        .paths
        .iter()
        .filter(|p| !matches!(store.nix_archive(p), Ok(Some(_))))
        .collect();
    if todo.is_empty() {
        return Ok(Vec::new());
    }
    // The pinned paths themselves must exist on the host to be copied (and, for paths a
    // derivation makes, to be checked against it): Nix builds or downloads them again.
    let input_attrs = |spec_inputs| nix::input_attrs(store, spec_inputs);
    let (dir, mut eval): (Option<&Path>, Command) = match &node.node {
        PinnedNode::Flake { spec, locked } => {
            if !todo.iter().all(|p| p.as_path().exists()) {
                let got = nix::build(
                    spec.dir.as_deref(),
                    locked,
                    &spec.select,
                    &input_attrs(&spec.inputs)?,
                )?;
                check_pin(&node.describe(), &node.paths, &got)?;
            }
            let mut cmd = nix_cmd();
            if let Some(d) = spec.dir.as_deref() {
                cmd.current_dir(d);
            }
            cmd.args(["path-info", "--derivation", "--no-update-lock-file"]);
            installable(&mut cmd, locked, &spec.select, &input_attrs(&spec.inputs)?);
            (spec.dir.as_deref(), cmd)
        }
        PinnedNode::Expr(spec) => {
            if !todo.iter().all(|p| p.as_path().exists()) {
                let mut cmd = nix_cmd();
                cmd.args([
                    "build",
                    "--no-link",
                    "--json",
                    "--pure-eval",
                    "--expr",
                    &spec.wrapped(store)?,
                ]);
                let got = nix::build_json(&mut cmd)?;
                check_pin(&node.describe(), &node.paths, &got)?;
            }
            let mut cmd = nix_cmd();
            cmd.args([
                "path-info",
                "--derivation",
                "--pure-eval",
                "--expr",
                &spec.wrapped(store)?,
            ]);
            (None, cmd)
        }
    };
    // 1. The derivations (re-created if Nix collected them or never had them).
    let drvs: Vec<NixPath> = lines(&nix::nix(&mut eval)?, &eval)?
        .into_iter()
        .filter(|p| p.name().ends_with(".drv"))
        .collect();
    let mut drv_of: BTreeMap<NixPath, NixPath> = BTreeMap::new();
    for d in &drvs {
        let mut cmd = Command::new("nix-store");
        cmd.args(["--query", "--outputs", d.as_str()]);
        for out in lines(&nix::nix(&mut cmd)?, &cmd)? {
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
        graph.extend(lines(&nix::nix(&mut cmd)?, &cmd)?);
    }
    let all_drvs: Vec<NixPath> = graph
        .iter()
        .filter(|p| p.name().ends_with(".drv"))
        .cloned()
        .collect();

    // 3. The fixed-output derivations, and their outputs (Nix downloads what it hasn't got).
    let fods = fixed_output(&all_drvs)?;
    let mut fod_out: BTreeMap<NixPath, NixPath> = BTreeMap::new();
    if !fods.is_empty() {
        let mut cmd = Command::new("nix-store");
        cmd.arg("--realise").args(fods.iter().map(NixPath::as_str));
        nix::nix(&mut cmd)?;
        // A fixed-output derivation has exactly one output; Nix answers in argument order.
        let mut cmd = Command::new("nix-store");
        cmd.args(["--query", "--outputs"])
            .args(fods.iter().map(NixPath::as_str));
        let outs = lines(&nix::nix(&mut cmd)?, &cmd)?;
        if outs.len() != fods.len() {
            return Err(Report::new(NixError::Parse {
                cmd: nix::describe(&cmd),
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
        PinnedNode::Flake { spec, locked } => {
            let mut cmd = nix_cmd();
            if let Some(d) = dir {
                cmd.current_dir(d);
            }
            cmd.args([
                "flake",
                "archive",
                "--json",
                "--no-update-lock-file",
                locked,
            ]);
            flake_sources(&json(&mut cmd)?, "", &mut sources).map_err(|why| NixError::Parse {
                cmd: nix::describe(&cmd),
                why,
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
    let mut cmd = nix_cmd();
    cmd.args(["path-info", "--json", "--recursive"])
        .args(wanted.iter().map(NixPath::as_str));
    let infos: BTreeMap<NixPath, NixImport> = path_info(&mut cmd)?
        .into_iter()
        .map(|r| (r.path.clone(), r))
        .collect();
    store.protect_nix(infos.keys()).pass()?;
    let (copied_now, copied_bytes) = copy_closure(store, &infos)?;

    // Records, and the copies replace the roots.
    let at_ms = jiff::Timestamp::now().as_millisecond();
    let closure = |roots: &mut dyn Iterator<Item = &NixPath>| -> BTreeSet<NixPath> {
        let mut seen = BTreeSet::new();
        let mut stack: Vec<NixPath> = roots.cloned().collect();
        while let Some(p) = stack.pop() {
            if let Some(r) = infos.get(&p)
                && seen.insert(p)
            {
                stack.extend(r.refs.iter().cloned());
            }
        }
        seen
    };
    let mut done = Vec::new();
    for p in todo {
        let drv = drv_of.get(p).cloned();
        let (mine, derivations, fod_count) = match &drv {
            Some(d) => {
                // This path's own build graph (a node with several outputs shares one).
                let mine = closure(&mut std::iter::once(d));
                let n = mine.iter().filter(|x| x.name().ends_with(".drv")).count();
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
        store
            .put_nix_archive(&NixArchive {
                path: p.clone(),
                drv: drv.clone(),
                sources: sources.clone(),
                paths: paths.into_iter().collect(),
                at_ms,
            })
            .pass()?;
        let link = store.root().join("roots/nix").join(p.basename());
        match fs::remove_file(&link) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(passed(passed::<_, xin_store::StoreError>(e))),
        }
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
        if copied(store, &rec.path) {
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
fn fixed_output(drvs: &[NixPath]) -> Result<BTreeSet<NixPath>> {
    let mut out = BTreeSet::new();
    // In chunks: a big build graph has thousands of derivations.
    for chunk in drvs.chunks(500) {
        let mut cmd = nix_cmd();
        cmd.args(["derivation", "show"])
            .args(chunk.iter().map(NixPath::as_str));
        let v = json(&mut cmd)?;
        let bad = |why: &str| NixError::Parse {
            cmd: nix::describe(&cmd),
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
                k.clone()
            } else {
                format!("/nix/store/{k}")
            };
            let p = NixPath::new(&p).map_err(|e| bad(&e.to_string()))?;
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

/// Store paths, one per line.
fn lines(out: &[u8], cmd: &Command) -> Result<Vec<NixPath>> {
    String::from_utf8_lossy(out)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            NixPath::new(l.trim()).map_err(|e| {
                Report::new(NixError::Parse {
                    cmd: nix::describe(cmd),
                    why: e.to_string(),
                })
            })
        })
        .collect()
}
