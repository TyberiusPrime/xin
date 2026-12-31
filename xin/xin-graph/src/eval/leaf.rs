//! Nodes that are no build: ingest, literal, reference, `nix` and fetch (the leaves).

use std::collections::BTreeMap;

use fs_err as fs;
use xin_sandbox::{ExprInput, ExprSpec, NixSpec, Ref};
use xin_store::{
    Ingested, LockFile, NixPath, Oh, Pass, Report, Store, StoreError, Value, passed_as,
};

use super::pins::NodePins;
use super::{Context, EvalError, NodeResult, Plan, Planned, Source, Status, failed, out};
use crate::format::Node;

/// The error for a `nix` node that selects several outputs of one package (`perl` gives
/// `out` and `man`): name them and show how to pick one. The pin has only paths, so the names
/// come from Nix's naming rule: `out` is `<name>`, any other output `<name>-<output>`.
fn several_outputs(select: &xin_sandbox::Select, paths: &[NixPath]) -> String {
    let names: Vec<&str> = paths.iter().map(NixPath::name).collect();
    let base = package_name(&names);
    let outputs: Vec<&str> = names
        .iter()
        .map(|n| match n.strip_prefix(base) {
            Some("") => "out",
            Some(o) => o.strip_prefix('-').unwrap_or(n),
            None => n,
        })
        .collect();
    let pick = outputs.iter().find(|o| **o == "out").unwrap_or(&outputs[0]);
    let how = match select {
        xin_sandbox::Select::Attr(a) => {
            let a = a
                .as_deref()
                .map_or("default", |a| a.split_once('^').map_or(a, |(a, _)| a));
            format!("pick one with `attr: \"{a}^{pick}\"`")
        }
        xin_sandbox::Select::Expr(_) => format!("pick one in the expression, e.g. `(…).{pick}`"),
    };
    let list: String = outputs
        .iter()
        .zip(paths)
        .map(|(o, p)| format!("\n  {o:<8} {p}"))
        .collect();
    format!("selects {} outputs of {base}; {how}:{list}", paths.len())
}

/// The package whose outputs have these names: the shortest, if it is `out` (all others are
/// `<it>-<output>`), else what they share up to a `-` (openssl's `bin` and `man`).
fn package_name<'a>(names: &[&'a str]) -> &'a str {
    let Some(shortest) = names.iter().copied().min_by_key(|n| n.len()) else {
        return "";
    };
    let is_out = names.iter().all(|n| {
        n.strip_prefix(shortest)
            .is_some_and(|o| o.is_empty() || o.starts_with('-'))
    });
    if is_out {
        return shortest;
    }
    // Names in the Nix store are ASCII: any index is a character's.
    let shared = (0..shortest.len())
        .find(|i| {
            names
                .iter()
                .any(|n| n.as_bytes()[*i] != shortest.as_bytes()[*i])
        })
        .unwrap_or(shortest.len());
    shortest[..shared]
        .rfind('-')
        .map_or(shortest, |i| &shortest[..i])
}

/// Evaluate a node that is no build: `inputs` are those of a `nix` expression node (D-84).
pub(super) fn eval_leaf(
    cx: &Context,
    lock: &mut NodePins,
    id: &str,
    node: &Node,
    inputs: Option<BTreeMap<String, ExprInput>>,
) -> NodeResult {
    if let Some(plan) = cx.plan {
        return plan_leaf(cx, plan, lock, id, node, inputs);
    }
    match node {
        Node::Ingest { path, name } => {
            let p = cx.root.join(path);
            if !p.exists() {
                return failed(format!("{} does not exist", p.display()));
            }
            if let Some(why) = not_a_file(&p, name) {
                return failed(why);
            }
            let (oh, how) = cx
                .store
                .ingest_named(&p, name.as_deref(), cx.attached)
                .pass()?;
            Ok((Status::Ingested { oh, how }, out(Ref::Object(oh))))
        }
        Node::Literal { files } => {
            let (oh, new) = write_literal(cx.store, files)?;
            Ok((Status::Written { oh, new }, out(Ref::Object(oh))))
        }
        Node::Reference { path, name } => {
            let p = cx.root.join(path);
            if !p.exists() {
                return failed(format!("{} does not exist", p.display()));
            }
            if let Some(why) = not_a_file(&p, name) {
                return failed(why);
            }
            // Keyed by the path as written: relative to the project root where it is (D-62).
            let own = lock.own_path(path);
            let spec = reference_key(&own);
            let pin = reference_pin(&lock.lock, &own);
            match cx
                .store
                .reference(&p, name.as_deref(), pin.as_ref())
                .pass()?
            {
                Ok((oh, how)) => {
                    // The data's hash, not its directory's: the pin holds whatever the name.
                    let data = cx.store.reference_data(&oh, name.as_deref());
                    let job = lock.job(id).to_owned();
                    let pin = Value::object([("oh", Value::id(data))]);
                    lock.lock.pin(&spec, pin, Some(&job));
                    Ok((Status::Referenced { oh, how }, out(Ref::Object(oh))))
                }
                Err(c) => failed(format!(
                    "reference {id} changed: {}; `xin lock update {}` accepts the new content\n{}",
                    c.describe(),
                    crate::shell_word(id),
                    c.details().join("\n")
                )),
            }
        }
        Node::Nix {
            flake,
            select,
            override_inputs,
            ..
        } => {
            let spec = nix_spec(cx, lock, flake, select, inputs, override_inputs);
            let job = lock.job(id).to_owned();
            match xin_sandbox::resolve(cx.store, &mut lock.lock, &spec, Some(&job)) {
                Ok(r) => match <[NixPath; 1]>::try_from(r.paths) {
                    Ok([path]) => Ok((
                        Status::Resolved {
                            path: path.clone(),
                            how: r.how,
                        },
                        out(Ref::Nix(path)),
                    )),
                    Err(paths) => failed(several_outputs(select, &paths)),
                },
                Err(e) if matches!(e.current_context(), xin_sandbox::NixError::Store(_)) => {
                    Err(passed_as::<StoreError, _, _>(e))
                }
                Err(e) => failed(e.to_string()),
            }
        }
        Node::NixExpr { expr, .. } => {
            let spec = ExprSpec {
                expr: expr.clone(),
                inputs: inputs.unwrap_or_default(),
            };
            let job = lock.job(id).to_owned();
            match xin_sandbox::resolve_expr(cx.store, &mut lock.lock, &spec, Some(&job)) {
                Ok(r) => match <[NixPath; 1]>::try_from(r.paths) {
                    Ok([path]) => Ok((
                        Status::Resolved {
                            path: path.clone(),
                            how: r.how,
                        },
                        out(Ref::Nix(path)),
                    )),
                    Err(paths) => failed(format!(
                        "the expression gives {} store paths ({}); a nix node is one: select one output",
                        paths.len(),
                        paths
                            .iter()
                            .map(NixPath::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                },
                Err(e) if matches!(e.current_context(), xin_sandbox::NixError::Store(_)) => {
                    Err(passed_as::<StoreError, _, _>(e))
                }
                Err(e) => failed(e.to_string()),
            }
        }
        Node::Fetch { spec, store, .. } => {
            // Placement (D-43): a download goes to an attached store.
            let target = match cx.target(store.as_deref()) {
                Ok(s) => s,
                Err(why) => return failed(why),
            };
            if let Some(found) = from_remotes(cx, &lock.lock, spec, target, store)? {
                return Ok(found);
            }
            let job = lock.job(id).to_owned();
            match xin_sandbox::fetch::fetch_into(
                cx.store,
                target,
                cx.attached,
                &mut lock.lock,
                spec,
                Some(&job),
            ) {
                Ok(f) => Ok((
                    Status::Fetched {
                        oh: f.oh,
                        ih: f.ih,
                        // Glued in from an attached store: its bytes are there. Downloaded:
                        // where it is placed. Found here: here.
                        into: match (&f.from, &f.how) {
                            (Some(from), _) => Some(from.clone()),
                            (None, xin_sandbox::fetch::How::Cached) => None,
                            (None, _) => store.clone(),
                        },
                        how: f.how,
                        pin: f.pin,
                        from: f.from,
                        download: f.download,
                    },
                    out(Ref::Object(f.oh)),
                )),
                Err(e) if matches!(e.current_context(), xin_sandbox::FetchError::Store(_)) => {
                    Err(passed_as::<StoreError, _, _>(e))
                }
                Err(e) => failed(e.to_string()),
            }
        }
        Node::Build(_) => unreachable!("builds are not leaves"),
    }
}

/// A leaf in a dry run (D-147): what [`eval_leaf`] would give, nothing written. Sources are
/// hashed (with the stat cache, which isn't written); literals hashed; Nix nodes known from
/// their pins; fetches from their pins and a realisation in some tier. What would be made
/// here counts as here, what would be glued or downloaded is noted in `plan`.
fn plan_leaf(
    cx: &Context,
    plan: &Plan,
    lock: &mut NodePins,
    id: &str,
    node: &Node,
    inputs: Option<BTreeMap<String, ExprInput>>,
) -> NodeResult {
    let resolve = || {
        Ok((
            Status::Planned {
                ih: None,
                what: Planned::Resolve,
            },
            None,
        ))
    };
    match node {
        Node::Ingest { path, name } => {
            let p = cx.root.join(path);
            if !p.exists() {
                return failed(format!("{} does not exist", p.display()));
            }
            if let Some(why) = not_a_file(&p, name) {
                return failed(why);
            }
            let (oh, unchanged) = cx.store.ingest_hash(&p, name.as_deref()).pass()?;
            let how = if cx.available(&oh) {
                if unchanged {
                    Ingested::Cached
                } else {
                    Ingested::Copied
                }
            } else if let Some(from) = super::plan::glue_from_attached(cx, plan, &oh)? {
                Ingested::Glued { from }
            } else {
                plan.made(oh);
                Ingested::Copied
            };
            Ok((Status::Ingested { oh, how }, out(Ref::Object(oh))))
        }
        Node::Literal { files } => {
            let oh = literal_oh(files)?;
            let new = !cx.available(&oh);
            plan.made(oh);
            Ok((Status::Written { oh, new }, out(Ref::Object(oh))))
        }
        Node::Reference { path, name } => {
            let p = cx.root.join(path);
            if !p.exists() {
                return failed(format!("{} does not exist", p.display()));
            }
            if let Some(why) = not_a_file(&p, name) {
                return failed(why);
            }
            let pin = reference_pin(&lock.lock, &lock.own_path(path));
            match cx
                .store
                .reference_hash(&p, name.as_deref(), pin.as_ref())
                .pass()?
            {
                Ok((oh, how)) => {
                    plan.made(oh);
                    Ok((Status::Referenced { oh, how }, out(Ref::Object(oh))))
                }
                Err(c) => failed(format!(
                    "reference {id} changed: {}; `xin lock update {}` accepts the new content\n{}",
                    c.describe(),
                    crate::shell_word(id),
                    c.details().join("\n")
                )),
            }
        }
        Node::Nix {
            flake,
            select,
            override_inputs,
            ..
        } => {
            let spec = nix_spec(cx, lock, flake, select, inputs, override_inputs);
            match xin_sandbox::nix::planned(&lock.lock, &spec) {
                Ok(Some(paths)) => match <[NixPath; 1]>::try_from(paths) {
                    Ok([path]) => pinned_nix(path),
                    Err(paths) => failed(several_outputs(select, &paths)),
                },
                Ok(None) => resolve(),
                Err(e) => failed(e.to_string()),
            }
        }
        Node::NixExpr { expr, .. } => {
            let spec = ExprSpec {
                expr: expr.clone(),
                inputs: inputs.unwrap_or_default(),
            };
            match xin_sandbox::nix::planned_expr(&lock.lock, &spec) {
                Ok(Some(paths)) => match <[NixPath; 1]>::try_from(paths) {
                    Ok([path]) => pinned_nix(path),
                    Err(paths) => failed(format!(
                        "the expression gives {} store paths; a nix node is one: select one output",
                        paths.len()
                    )),
                },
                Ok(None) => resolve(),
                Err(e) => failed(e.to_string()),
            }
        }
        Node::Fetch { spec, .. } => plan_fetch(cx, plan, &lock.lock, id, spec),
        Node::Build(_) => unreachable!("builds are not leaves"),
    }
}

/// A flake node's spec, as the project its pin is of has it (D-205).
fn nix_spec(
    cx: &Context,
    pins: &NodePins,
    flake: &str,
    select: &xin_sandbox::Select,
    inputs: Option<BTreeMap<String, ExprInput>>,
    overrides: &BTreeMap<String, String>,
) -> NixSpec {
    NixSpec {
        flake: pins.own_flake(flake),
        select: select.clone(),
        dir: Some(pins.root(cx)),
        inputs: inputs.unwrap_or_default(),
        overrides: overrides
            .iter()
            .map(|(at, f)| (at.clone(), pins.own_flake(f)))
            .collect(),
    }
}

fn pinned_nix(path: NixPath) -> NodeResult {
    Ok((
        Status::Resolved {
            path: path.clone(),
            how: xin_sandbox::How::Pinned,
        },
        out(Ref::Nix(path)),
    ))
}

/// A fetch in a dry run (D-147), in the order a build tries (D-146, resolution spec O-6): its
/// content here, glued from an attached store, downloaded from a remote, or, known here
/// without its bytes, downloaded again from upstream. Not pinned, or pinned and known nowhere,
/// it would be fetched: what needs it is unknown.
fn plan_fetch(
    cx: &Context,
    plan: &Plan,
    lock: &LockFile,
    id: &str,
    spec: &xin_sandbox::fetch::FetchSpec,
) -> NodeResult {
    let would = |ih| {
        Ok((
            Status::Planned {
                ih,
                what: Planned::Fetch,
            },
            None,
        ))
    };
    let Some(pin) = xin_sandbox::fetch::pin_of(lock, spec).ok().flatten() else {
        return would(None);
    };
    let ih = xin_sandbox::fetch::ih_of(spec, &pin);
    let fetched = |oh: Oh, from: Option<String>, into: Option<String>| {
        Ok((
            Status::Fetched {
                oh,
                ih,
                how: xin_sandbox::fetch::How::Cached,
                pin: pin.clone(),
                from,
                into,
                download: None,
            },
            out(Ref::Object(oh)),
        ))
    };
    let out_of = |r: Option<xin_store::Realisation>| {
        r.filter(|r| !r.conflicted)
            .and_then(|r| r.outputs.get("out").copied())
    };
    let mine = out_of(cx.store.lookup(&ih).pass()?);
    if let Some(oh) = mine
        && cx.available(&oh)
    {
        return fetched(oh, None, None);
    }
    for (name, s) in cx.attached {
        if let Some(oh) = out_of(s.lookup(&ih).pass()?)
            && super::plan::glue_from_attached(cx, plan, &oh)?.is_some()
        {
            return fetched(oh, Some(name.clone()), Some(name.clone()));
        }
    }
    // Here under another name (D-182): stored under this one, without a download.
    if let Some((_, _, oh)) =
        xin_sandbox::fetch::under_other_name(cx.store, cx.attached, spec, &pin)
            .map_err(passed_as::<StoreError, _, _>)?
    {
        plan.made(oh);
        return fetched(oh, None, None);
    }
    for remote in cx.remotes {
        let answer = remote.lookup_many(&[ih]);
        let Some(oh) = answer
            .hits
            .get(&ih)
            .filter(|h| !h.conflicted)
            .and_then(|h| h.outputs.get("out").copied())
        else {
            continue;
        };
        if mine.is_some_and(|m| m != oh) {
            continue;
        }
        let mut todo = vec![oh];
        while let Some(o) = todo.pop() {
            if cx.available(&o) {
                continue;
            }
            let info = answer.objects.get(&o);
            let how = Source::Download {
                remote: remote.name().to_owned(),
                bytes: info.map_or(0, |i| i.size),
            };
            plan.bring([o], &how);
            todo.extend(info.into_iter().flat_map(|i| i.refs.iter().copied()));
        }
        return fetched(oh, Some(remote.name().to_owned()), None);
    }
    match mine {
        // Known here, its bytes gone: downloaded again from upstream, checked against its pin.
        Some(oh) => {
            plan.bring([oh], &Source::Again(id.to_owned()));
            fetched(oh, None, None)
        }
        None => would(Some(ih)),
    }
}

/// A source with a `name` is a file (D-181): the program saw one when it declared it.
fn not_a_file(p: &std::path::Path, name: &Option<String>) -> Option<String> {
    (name.is_some() && !p.is_file()).then(|| {
        format!(
            "{} is no longer a file, as it was when the program declared it: run it again",
            p.display()
        )
    })
}

/// The OH a literal's files (D-85) would be committed as.
fn literal_oh(files: &BTreeMap<String, (String, bool)>) -> Result<Oh, Report<EvalError>> {
    use xin_store::tree::Node as Tree;
    #[derive(Default)]
    struct Dir(BTreeMap<String, Entry>);
    enum Entry {
        File(Tree),
        Dir(Dir),
    }
    let mut root = Dir::default();
    for (path, (text, exec)) in files {
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let name = parts.pop().unwrap_or_default();
        let mut d = &mut root;
        for p in parts {
            let e =
                d.0.entry(p.to_owned())
                    .or_insert_with(|| Entry::Dir(Dir::default()));
            d = match e {
                Entry::Dir(d) => d,
                Entry::File(_) => {
                    let why = format!("literal file {path}: a file is in its way");
                    return Err(StoreError::Invalid(why)).pass();
                }
            };
        }
        d.0.insert(
            name.to_owned(),
            Entry::File(Tree::file(*exec, text.as_bytes())),
        );
    }
    fn tree(d: Dir) -> Result<Tree, Report<EvalError>> {
        let entries =
            d.0.into_iter()
                .map(|(n, e)| {
                    Ok((
                        n.into_bytes(),
                        match e {
                            Entry::File(t) => t,
                            Entry::Dir(d) => tree(d)?,
                        },
                    ))
                })
                .collect::<Result<Vec<_>, Report<EvalError>>>()?;
        Tree::dir(entries)
            .map_err(|e| StoreError::Invalid(format!("a literal's files: {e}")))
            .pass()
    }
    Ok(tree(root)?.oh())
}

/// The content at the lock's pin of the reference to `path` (D-62), if pinned.
fn reference_pin(lock: &LockFile, path: &std::path::Path) -> Option<Oh> {
    lock.get(&reference_key(path)).and_then(|e| match &e.pin {
        Value::Object(m) => match m.get("oh") {
            Some(Value::Str(s)) => Oh::parse(s).ok(),
            _ => None,
        },
        _ => None,
    })
}

/// The lock key of a reference: the path as written, relative to the project root (D-62).
fn reference_key(path: &std::path::Path) -> Value {
    Value::object([
        ("kind", Value::str("reference")),
        ("path", Value::bytes(path.as_os_str().as_encoded_bytes())),
    ])
}

/// A pinned fetch whose content isn't here or in an attached store comes from our remotes
/// before upstream (D-146, resolution spec O-6): upstream bitrots, our remotes keep what we
/// used. Asked by the fetch's IH, in order; the first with it gives the object and its
/// closure, and the fetch is realised here. `None`: not pinned, here already, or no remote
/// has it (then [`xin_sandbox::fetch_from`] goes on as before).
fn from_remotes(
    cx: &Context,
    lock: &LockFile,
    spec: &xin_sandbox::fetch::FetchSpec,
    target: &Store,
    place: &Option<String>,
) -> Result<Option<super::Settled>, Report<EvalError>> {
    if cx.remotes.is_empty() {
        return Ok(None);
    }
    // A pin that doesn't parse: `fetch_from` says so.
    let Some(pin) = xin_sandbox::fetch::pin_of(lock, spec).ok().flatten() else {
        return Ok(None);
    };
    let ih = xin_sandbox::fetch::ih_of(spec, &pin);
    // What the project store says it is, if it has a realisation (bytes gone).
    let mine = match cx.store.lookup(&ih).pass()? {
        Some(r) => match r.outputs.get("out") {
            Some(oh) if cx.store.available(oh) => return Ok(None),
            o => o.copied(),
        },
        None => None,
    };
    for (_, s) in cx.attached {
        if let Some(r) = s.lookup(&ih).pass()?
            && r.outputs.get("out").is_some_and(|oh| s.has_object(oh))
        {
            return Ok(None);
        }
    }
    if xin_sandbox::fetch::under_other_name(cx.store, cx.attached, spec, &pin)
        .map_err(passed_as::<StoreError, _, _>)?
        .is_some()
    {
        return Ok(None);
    }
    for remote in cx.remotes {
        let answer = remote.lookup_many(&[ih]);
        let Some(hit) = answer.hits.get(&ih).filter(|h| !h.conflicted) else {
            continue;
        };
        let Some(oh) = hit.outputs.get("out").copied() else {
            continue;
        };
        if mine.is_some_and(|m| m != oh) {
            continue;
        }
        // Downloaded where it is placed (D-43), and claimed there.
        let t0 = std::time::Instant::now();
        let received = match remote.fetch_closure(target, oh) {
            Ok(f) => (f.received, t0.elapsed()),
            Err(e) if matches!(e.current_context(), xin_remote::FetchError::Store(_)) => {
                return Err(passed_as::<StoreError, _, _>(e));
            }
            // The next remote, else upstream.
            Err(_) => continue,
        };
        if place.is_some() && !cx.store.glue_closure(target, &[oh]).pass()? {
            // Its GC took it as it came: the next remote, else upstream.
            continue;
        }
        target.put_recipe(&spec.identity(&pin)).pass()?;
        target
            .claim(&ih, &[("out".to_owned(), oh)].into(), None)
            .pass()?;
        xin_sandbox::fetch::remember_file(target, spec, &pin, &oh)
            .map_err(passed_as::<StoreError, _, _>)?;
        return Ok(Some((
            Status::Fetched {
                oh,
                ih,
                how: xin_sandbox::fetch::How::Cached,
                pin,
                from: Some(remote.name().to_owned()),
                into: place.clone(),
                download: Some(xin_sandbox::fetch::Download {
                    wall: t0.elapsed(),
                    received: Some(received),
                }),
            },
            out(Ref::Object(oh)),
        )));
    }
    // A remote may have the bare file, from before it had a name (D-182): brought here, it is
    // found under its other name, and stored under this one.
    if let Some(bare) = spec.nameless() {
        from_remotes(cx, lock, &bare, target, place)?;
    }
    Ok(None)
}

/// Write a literal's files (D-85) into a stage and commit them: the object and whether it is new.
fn write_literal(
    store: &Store,
    files: &BTreeMap<String, (String, bool)>,
) -> Result<(Oh, bool), Report<EvalError>> {
    use std::os::unix::fs::PermissionsExt;
    let st = store.stage().pass()?;
    let root = st.payload();
    fs::create_dir(&root)
        .pass::<xin_store::StoreError>()
        .pass()?;
    for (path, (text, exec)) in files {
        let p = root.join(path);
        fs::create_dir_all(p.parent().expect("below the root"))
            .pass::<xin_store::StoreError>()
            .pass()?;
        fs::write(&p, text).pass::<xin_store::StoreError>().pass()?;
        let mode = if *exec { 0o755 } else { 0o644 };
        fs::set_permissions(&p, std::fs::Permissions::from_mode(mode))
            .pass::<xin_store::StoreError>()
            .pass()?;
    }
    let c = store.commit(&st, &xin_store::ScanSpec::default()).pass()?;
    Ok((c.oh, !c.already_present))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `nix` node that selects several outputs: each by the name that picks it, also where
    /// `out` isn't among them (nixpkgs' openssl installs `bin` and `man`).
    #[test]
    fn several_outputs_by_name() {
        use xin_sandbox::Select;
        let paths = |names: &[&str]| -> Vec<NixPath> {
            names
                .iter()
                .map(|n| NixPath::from_basename(&format!("{}-{n}", "a".repeat(32))).unwrap())
                .collect()
        };
        let attr = |a: Option<&str>| Select::Attr(a.map(str::to_owned));
        // What it says: the first line, and the outputs' names.
        let said = |select: &Select, names: &[&str]| {
            let text = several_outputs(select, &paths(names));
            let mut lines = text.lines();
            let first = lines.next().unwrap().to_owned();
            let outputs: Vec<String> = lines
                .map(|l| l.split_whitespace().next().unwrap().to_owned())
                .collect();
            (first, outputs.join(" "))
        };
        assert_eq!(
            said(&attr(Some("perl")), &["perl-5.40.0-man", "perl-5.40.0"]),
            (
                "selects 2 outputs of perl-5.40.0; pick one with `attr: \"perl^out\"`:".into(),
                "man out".into()
            )
        );
        assert_eq!(
            said(&attr(None), &["x", "x-dev"]).0,
            "selects 2 outputs of x; pick one with `attr: \"default^out\"`:"
        );
        assert_eq!(
            said(
                &attr(Some("openssl^bin,man")),
                &["openssl-3.0.15-bin", "openssl-3.0.15-man"]
            ),
            (
                "selects 2 outputs of openssl-3.0.15; pick one with `attr: \"openssl^bin\"`:"
                    .into(),
                "bin man".into()
            )
        );
        // Names that begin alike.
        assert_eq!(
            said(
                &Select::Expr("e".into()),
                &["zlib-1.3-doc", "zlib-1.3-dev", "zlib-1.3-devdoc"]
            ),
            (
                "selects 3 outputs of zlib-1.3; pick one in the expression, e.g. `(…).doc`:".into(),
                "doc dev devdoc".into()
            )
        );
    }

    #[test]
    fn a_literal_is_hashed_as_it_would_be_committed() {
        // D-147: a dry run hashes a literal instead of writing it.
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let files: BTreeMap<String, (String, bool)> = [
            ("run.sh".to_owned(), ("echo hi\n".to_owned(), true)),
            ("conf/a/b.toml".to_owned(), ("x = 1\n".to_owned(), false)),
            ("conf/c".to_owned(), (String::new(), false)),
        ]
        .into();
        let (committed, _) = write_literal(&store, &files).unwrap();
        assert_eq!(literal_oh(&files).unwrap(), committed);
    }

    /// D-181: a source with a name was a file when the program declared it.
    #[test]
    fn a_named_source_is_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("f");
        fs::write(&file, "x").unwrap();
        let name = Some("f".to_owned());
        assert_eq!(not_a_file(&file, &name), None);
        assert_eq!(not_a_file(tmp.path(), &None), None);
        let why = not_a_file(tmp.path(), &name).unwrap();
        assert!(why.contains("is no longer a file"), "{why}");
    }
}
