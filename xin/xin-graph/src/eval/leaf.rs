//! Nodes that are no build: ingest, literal, reference, `nix` and fetch (the leaves).

use std::collections::BTreeMap;

use fs_err as fs;
use xin_sandbox::{ExprInput, ExprSpec, NixSpec, Ref};
use xin_store::{
    HashKind, Id, LockFile, NixPath, Pass, Report, Store, StoreError, Value, passed_as,
};

use super::{Context, EvalError, NodeResult, Status, failed, out};
use crate::format::Node;

/// The error for a `nix` node that selects several outputs of one package (`perl` gives
/// `out` and `man`): name them and show how to pick one. The pin has only paths, so the names
/// come from Nix's naming rule: `out` is `<name>`, any other output `<name>-<output>`.
fn several_outputs(select: &xin_sandbox::Select, paths: &[NixPath]) -> String {
    let names: Vec<&str> = paths.iter().map(NixPath::name).collect();
    let base = names.iter().copied().min_by_key(|n| n.len()).unwrap_or("");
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

/// Evaluate a node that is no build: `inputs` are those of a `nix` expression node (D-84).
pub(super) fn eval_leaf(
    cx: &Context,
    lock: &mut LockFile,
    id: &str,
    node: &Node,
    inputs: Option<BTreeMap<String, ExprInput>>,
) -> NodeResult {
    match node {
        Node::Ingest { path } => {
            let p = cx.root.join(path);
            if !p.exists() {
                return failed(format!("{} does not exist", p.display()));
            }
            let (oh, how) = cx.store.ingest_from(&p, cx.attached).pass()?;
            Ok((Status::Ingested { oh, how }, out(Ref::Object(oh))))
        }
        Node::Literal { files } => {
            let (oh, new) = write_literal(cx.store, files)?;
            Ok((Status::Written { oh, new }, out(Ref::Object(oh))))
        }
        Node::Reference { path } => {
            let p = cx.root.join(path);
            if !p.exists() {
                return failed(format!("{} does not exist", p.display()));
            }
            // Keyed by the path as written: relative to the project root where it is (D-62).
            let spec = Value::object([
                ("kind", Value::str("reference")),
                ("path", Value::bytes(path.as_os_str().as_encoded_bytes())),
            ]);
            let pin = lock.get(&spec).and_then(|e| match &e.pin {
                Value::Object(m) => match m.get("oh") {
                    Some(Value::Str(s)) => Id::parse_as(HashKind::Oh, s).ok(),
                    _ => None,
                },
                _ => None,
            });
            match cx.store.reference(&p, pin.as_ref()).pass()? {
                Ok((oh, how)) => {
                    lock.pin(&spec, Value::object([("oh", Value::id(oh))]), Some(id));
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
            let spec = NixSpec {
                flake: flake.clone(),
                select: select.clone(),
                dir: Some(cx.root.to_owned()),
                inputs: inputs.unwrap_or_default(),
                overrides: override_inputs.clone(),
            };
            match xin_sandbox::resolve(cx.store, lock, &spec, Some(id)) {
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
            match xin_sandbox::resolve_expr(cx.store, lock, &spec, Some(id)) {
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
        Node::Fetch(spec) => {
            match xin_sandbox::fetch_from(cx.store, cx.attached, lock, spec, Some(id)) {
                Ok(f) => Ok((
                    Status::Fetched {
                        oh: f.oh,
                        ih: f.ih,
                        how: f.how,
                        pin: f.pin,
                        from: f.from,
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

/// Write a literal's files (D-85) into a stage and commit them: the object and whether it is new.
fn write_literal(
    store: &Store,
    files: &BTreeMap<String, (String, bool)>,
) -> Result<(Id, bool), Report<EvalError>> {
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
