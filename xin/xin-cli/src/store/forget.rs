//! `xin store forget` (D-92): remove jobs' outputs from the store; a build brings them back
//! when it needs them (D-146). Their manifests stay, unless `--include-manifests`.

use crate::err;
use crate::format::short;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;

use fs_err as fs;
use xin_graph::Node;
use xin_store::{Ih, ImportMode, NixPath, Oh, Pass, Snap, Store, Value};

use crate::Res;
use crate::format::snap8;
use crate::log::{Target, find};
use crate::snapshot::{jobs, parse_id};

/// The object `p` was copied to (D-196).
fn nix_object(store: &Store, p: &NixPath) -> Res<Oh> {
    match store.nix_import(p).pass()?.map(|r| r.mode) {
        Some(ImportMode::Copied(oh)) => Ok(oh),
        Some(ImportMode::Rooted) => Err(err!(
            "{p} is only in Nix's store: xin has no copy of it to forget"
        )),
        None => Err(err!("{p}: no job of this store uses it")),
    }
}

/// Each of `what`: a Nix path (its copy); an export (its jobs), a glob over job ids (`'align/*'`, `qc/**`): build jobs
/// only, in snapshot `snap` (default: the latest build with a result). Otherwise what `xin job log` takes: a
/// job id (all its outputs), `job:output`, a path in the result view, a hash prefix.
pub fn forget(
    store: &Store,
    what: &[String],
    given: Option<&Snap>,
    dry_run: bool,
    include_manifests: bool,
) -> Res<ExitCode> {
    let snap = match given {
        Some(s) => Some(*s),
        None => crate::snapshot::latest_with_result(store)?,
    };
    // The snapshot's graph and job entries, for exports and globs.
    let (graph, entries) = match &snap {
        Some(s) => {
            let (m, entries) = jobs(store, s)?;
            crate::snapshot::need_result(s, &m)?;
            let graph = match m.get("graph") {
                Some(Value::Str(g)) => {
                    let oh = Oh::parse(g).pass()?;
                    fs::read_to_string(store.object_path(&oh))
                        .ok()
                        .and_then(|t| xin_graph::parse(&t).ok())
                }
                _ => None,
            };
            (graph, entries)
        }
        None => (None, BTreeMap::new()),
    };
    // What to forget: object → the job (or name) it is for.
    let mut wanted: BTreeMap<Oh, String> = BTreeMap::new();
    let mut notes: Vec<String> = vec![];
    let mut nix = false;
    for w in what {
        if w.starts_with("/nix/store/") {
            wanted.insert(nix_object(store, &NixPath::new(w).pass()?)?, w.clone());
            nix = true;
            continue;
        }
        let named: Option<Vec<String>> = match &graph {
            Some(g) if g.exports.contains_key(w) => {
                Some(g.exports[w].values().map(|r| r.job.clone()).collect())
            }
            Some(g) if xin_graph::glob::is_glob(w) => {
                let glob = xin_graph::glob::glob_matcher(w).pass()?;
                Some(
                    g.nodes
                        .keys()
                        .filter(|id| glob.is_match(id))
                        .cloned()
                        .collect(),
                )
            }
            None if xin_graph::glob::is_glob(w) => {
                return Err(err!(
                    "{w}: a glob needs a build to match against (none yet)"
                ));
            }
            _ => None,
        };
        let Some(ids) = named else {
            // One thing, as `xin job log` finds it.
            match find(store, Path::new(xin_graph::results::RESULTS_DIR), w, given)? {
                Target::Object(oh) | Target::Ingested { oh, .. } => {
                    wanted.insert(oh, w.clone());
                }
                Target::Job(ih) => match store.lookup(&ih).pass()? {
                    Some(r) => wanted.extend(r.outputs.into_values().map(|oh| (oh, w.clone()))),
                    None => notes.push(format!("{w}: no result in this store")),
                },
                Target::Hosts(_) => return Err(err!("{w} is a fork host: it has no outputs")),
                Target::Nix { path, .. } => {
                    wanted.insert(nix_object(store, &NixPath::new(&path).pass()?)?, w.clone());
                    nix = true;
                }
            }
            continue;
        };
        let g = graph.as_ref().expect("named from the graph");
        let builds: Vec<&String> = ids
            .iter()
            .filter(|id| matches!(g.nodes.get(*id), Some(Node::Build(_))))
            .collect();
        if builds.is_empty() {
            return Err(err!(
                "{w}: matches no build job (ingest, fetch and Nix nodes only by name)"
            ));
        }
        for id in builds {
            let ih = entries.get(id).and_then(|e| match e.get("ih") {
                Some(Value::Str(s)) => parse_id::<Ih>(s),
                _ => None,
            });
            match ih.map(|ih| store.lookup(&ih)).transpose().pass()?.flatten() {
                Some(r) => wanted.extend(r.outputs.into_values().map(|oh| (oh, id.clone()))),
                None => notes.push(format!("{id}: no result in this store")),
            }
        }
    }
    for n in &notes {
        println!("{n}");
    }
    // With --include-manifests, also outputs already gone whose manifest stayed.
    let here: BTreeSet<Oh> = wanted
        .keys()
        .copied()
        .filter(|oh| {
            store.has_object(oh) || (include_manifests && store.manifest_path(oh).exists())
        })
        .collect();
    for (oh, w) in &wanted {
        if !here.contains(oh) {
            println!("{w}: {} is not here", short(oh));
        }
    }
    let result = store.forget(&here, dry_run, include_manifests).pass()?;
    let mut ok = true;
    let verb = if dry_run { "would go" } else { "forgot   " };
    for (oh, by) in &result {
        let w = &wanted[oh];
        if by.is_empty() {
            println!("{verb} {w}  {}", short(oh));
        } else {
            ok = false;
            let names: Vec<String> = by.iter().take(5).map(short).collect();
            let more = if by.len() > 5 {
                format!(" and {} more", by.len() - 5)
            } else {
                String::new()
            };
            println!(
                "{}",
                crate::format::status(
                    "kept",
                    &format!(
                        "{w}  {}: other objects that stay refer to it ({}{more})",
                        short(oh),
                        names.join(", ")
                    )
                )
            );
        }
    }
    if nix && !dry_run {
        println!("(`xin store nix archive` copies Nix paths again)");
    }
    if dry_run && let Some(s) = snap {
        println!(
            "(dry run: nothing removed; names and globs from snapshot {})",
            snap8(&s)
        );
    }
    Ok(if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
