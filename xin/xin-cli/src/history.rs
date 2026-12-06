//! `xin history`, `xin show`, `xin view`, `xin diff`, `xin bookmark` (§4.7, D-38, D-55).

use std::collections::BTreeMap;
use std::path::Path;

use fs_err as fs;
use xin_store::{HashKind, HistoryEntry, Id, Store, Value};

use crate::Res;
use crate::log::utc;

type Jobs = BTreeMap<String, BTreeMap<String, Value>>;

/// `HEAD`, `HEAD~n` (n entries back in the history), a bookmark, or a snapshot hash
/// prefix (`snap_…` or bare hex).
pub fn resolve_snap(store: &Store, what: &str) -> Res<Id> {
    if let Some(rest) = what.strip_prefix("HEAD") {
        let n: usize = match rest {
            "" => 0,
            r => r.strip_prefix('~').and_then(|n| n.parse().ok()).ok_or_else(|| format!("bad snapshot {what:?}"))?,
        };
        let h = store.history()?;
        return h
            .iter()
            .rev()
            .nth(n)
            .map(|e| e.snap)
            .ok_or_else(|| format!("{what}: the history has only {} entries", h.len()).into());
    }
    if let Ok(Some(id)) = store.bookmark(what) {
        return Ok(id);
    }
    let prefix = what.strip_prefix("snap_").unwrap_or(what).to_ascii_lowercase();
    if prefix.len() >= 4 && prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut found: Vec<Id> = store.history()?.into_iter().map(|e| e.snap).filter(|s| s.digest.to_hex().starts_with(&prefix)).collect();
        found.sort();
        found.dedup();
        match &found[..] {
            [id] => return Ok(*id),
            [] => {}
            _ => return Err(format!("{what:?} is ambiguous").into()),
        }
    }
    Err(format!("no snapshot, bookmark or HEAD~n matches {what:?}").into())
}

fn obj(v: &Value) -> Option<&BTreeMap<String, Value>> {
    match v {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn s<'a>(m: &'a BTreeMap<String, Value>, k: &str) -> &'a str {
    match m.get(k) {
        Some(Value::Str(x)) => x,
        _ => "",
    }
}

fn short(id_str: &str) -> String {
    match id_str.split_once('_') {
        Some((k, h)) if h.len() > 12 => format!("{k}_{}", &h[..12]),
        _ => id_str.to_owned(),
    }
}

pub fn jobs(store: &Store, snap: &Id) -> Res<(BTreeMap<String, Value>, Jobs)> {
    let v = store.snapshot(snap)?;
    let m = obj(&v).ok_or("snapshot is not an object")?.clone();
    let jobs = m
        .get("jobs")
        .and_then(obj)
        .map(|j| j.iter().filter_map(|(k, v)| Some((k.clone(), obj(v)?.clone()))).collect())
        .unwrap_or_default();
    Ok((m, jobs))
}

/// Link the outputs of `snap` into `dir` (D-55) and say what couldn't be linked.
pub fn view(store: &Store, snap: &Id, dir: &Path, project: Option<&Path>) -> Res<()> {
    let (m, jobs) = jobs(store, snap)?;
    if m.get("finished") != Some(&Value::Bool(true)) {
        return Err(format!("snapshot {} has no result (interrupted, or still running)", short(&snap.to_string())).into());
    }
    let mut outputs = BTreeMap::new();
    let mut without = Vec::new();
    for (id, job) in &jobs {
        match job.get("outputs").and_then(obj) {
            Some(o) => {
                let o: BTreeMap<String, Id> = o
                    .iter()
                    .filter_map(|(k, v)| match v {
                        Value::Str(x) => Some((k.clone(), Id::parse_as(HashKind::Oh, x).ok()?)),
                        _ => None,
                    })
                    .collect();
                outputs.insert(id.clone(), o);
            }
            None if s(job, "state") != "resolved" => without.push(format!("{id} ({})", s(job, "state"))),
            None => {}
        }
    }
    let upd = xin_graph::results::view(dir, store, &outputs)?;
    println!(
        "{}/: {} link(s) to snapshot {}{}",
        dir.display(),
        upd.linked,
        short(&snap.to_string()),
        if upd.removed > 0 { format!(", {} old link(s) removed", upd.removed) } else { String::new() }
    );
    if !upd.missing.is_empty() {
        println!(
            "not in the store any more (collected, or only on a remote or another store): {}",
            upd.missing.join(" ")
        );
    }
    if !without.is_empty() {
        println!("no outputs in that snapshot: {}", without.join(" "));
    }
    // Only views in the project root are known to `xin gc`.
    let protected = project.is_some_and(|root| {
        let canon = |p: &Path| fs::canonicalize(p).ok();
        dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(xin_graph::results::VIEW_PREFIX))
            && dir.parent().map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p }).and_then(canon) == canon(root)
    });
    if !protected {
        println!(
            "note: xin gc doesn't know this directory; its targets can be collected (views it keeps: <project>/{}<name>/)",
            xin_graph::results::VIEW_PREFIX
        );
    }
    Ok(())
}

fn outputs_str(job: &BTreeMap<String, Value>) -> String {
    match job.get("outputs").and_then(obj) {
        Some(o) => o
            .iter()
            .map(|(k, v)| format!("{k}={}", short(match v {
                Value::Str(x) => x,
                _ => "?",
            })))
            .collect::<Vec<_>>()
            .join(" "),
        None => String::new(),
    }
}

fn job_line(job: &BTreeMap<String, Value>) -> String {
    let mut parts = vec![format!("{:<9}", s(job, "state"))];
    if !s(job, "ih").is_empty() {
        parts.push(short(s(job, "ih")));
    }
    let outs = outputs_str(job);
    if !outs.is_empty() {
        parts.push(outs);
    }
    if !s(job, "nix_path").is_empty() {
        parts.push(s(job, "nix_path").to_owned());
    }
    if !s(job, "store").is_empty() {
        parts.push(format!("[store {}]", s(job, "store")));
    }
    if !s(job, "why").is_empty() {
        parts.push(format!("({})", s(job, "why").lines().next().unwrap_or("")));
    }
    if job.get("conflict") == Some(&Value::Bool(true)) {
        parts.push("CONFLICT".into());
    }
    parts.join("  ")
}

fn markers(store: &Store, snap: &Id, head: Option<Id>) -> Res<String> {
    let mut m = Vec::new();
    if head == Some(*snap) {
        m.push("HEAD".to_owned());
    }
    for (name, id) in store.bookmarks()? {
        if id == *snap {
            m.push(format!("bookmark {name}"));
        }
    }
    Ok(if m.is_empty() { String::new() } else { format!("  [{}]", m.join(", ")) })
}

fn vcs_str(m: &BTreeMap<String, Value>) -> String {
    match m.get("project_vcs").and_then(obj) {
        Some(v) => format!(
            "git {}{}",
            &s(v, "git")[..s(v, "git").len().min(10)],
            if v.get("dirty") == Some(&Value::Bool(true)) { " (dirty)" } else { "" }
        ),
        None => String::new(),
    }
}

/// `xin history [job]`: newest first.
pub fn history(store: &Store, job: Option<&str>, limit: usize) -> Res<()> {
    let entries: Vec<HistoryEntry> = store.history()?.into_iter().rev().take(limit).collect();
    if entries.is_empty() {
        println!("no history yet (run `xin build`)");
        return Ok(());
    }
    let head = store.head()?;
    match job {
        None => {
            for e in &entries {
                let (m, jobs) = jobs(store, &e.snap)?;
                let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
                for j in jobs.values() {
                    *counts.entry(s(j, "state")).or_default() += 1;
                }
                let summary = counts.iter().map(|(k, n)| format!("{n} {k}")).collect::<Vec<_>>().join(", ");
                let targets = match m.get("targets") {
                    Some(Value::Array(t)) if !t.is_empty() => format!("  targets: {}", t.iter().filter_map(|x| match x {
                        Value::Str(s) => Some(s.as_str()),
                        _ => None,
                    }).collect::<Vec<_>>().join(" ")),
                    _ => String::new(),
                };
                println!(
                    "{} UTC  {}  {summary}{targets}  {}{}",
                    utc(e.time_ms),
                    short(&e.snap.to_string()),
                    vcs_str(&m),
                    markers(store, &e.snap, head)?
                );
            }
        }
        Some(job) => {
            // Oldest first internally, to mark changes; printed newest first.
            let mut lines = Vec::new();
            let mut prev: Option<String> = None;
            for e in entries.iter().rev() {
                let (_, jobs) = jobs(store, &e.snap)?;
                let Some(j) = jobs.get(job) else { continue };
                let result = format!("{}{}", outputs_str(j), s(j, "nix_path"));
                let changed = prev.as_ref().is_some_and(|p| *p != result && !result.is_empty());
                if !result.is_empty() {
                    prev = Some(result);
                }
                lines.push(format!(
                    "{} UTC  {}  {} {}{}",
                    utc(e.time_ms),
                    short(&e.snap.to_string()),
                    if changed { "*" } else { " " },
                    job_line(j),
                    markers(store, &e.snap, head)?
                ));
            }
            if lines.is_empty() {
                println!("{job}: not in the last {limit} snapshots");
            }
            for l in lines.iter().rev() {
                println!("{l}");
            }
            println!("(* = outputs changed since the previous entry)");
        }
    }
    Ok(())
}

/// `xin show [snap]`.
pub fn show(store: &Store, snap: &Id) -> Res<()> {
    let (m, jobs) = jobs(store, snap)?;
    let time = match m.get("time_ms") {
        Some(Value::Int(t)) => format!("{} UTC", utc(*t)),
        _ => "?".into(),
    };
    println!("snapshot {snap}{}", markers(store, snap, store.head()?)?);
    println!("  time    {time}");
    if let Some(Value::Str(p)) = m.get("parent") {
        println!("  parent  {}", short(p));
    }
    let vcs = vcs_str(&m);
    if !vcs.is_empty() {
        println!("  vcs     {vcs}");
    }
    println!("  graph   {}", short(s(&m, "graph")));
    let (before, after) = (s(&m, "config_before"), s(&m, "config_after"));
    println!(
        "  lock    {}{}",
        if after.is_empty() { "(none)".to_owned() } else { short(after) },
        if before != after { "  (changed by this run: pinned on first use)" } else { "" }
    );
    for (id, j) in &jobs {
        println!("  {id:<24} {}", job_line(j));
    }
    Ok(())
}

/// `xin diff a b`: by job id (§4.7).
pub fn diff(store: &Store, a: &Id, b: &Id) -> Res<()> {
    let (ma, ja) = jobs(store, a)?;
    let (mb, jb) = jobs(store, b)?;
    println!("--- {}\n+++ {}", short(&a.to_string()), short(&b.to_string()));
    if s(&ma, "graph") != s(&mb, "graph") {
        println!("~ the graph changed");
    }
    if s(&ma, "config_after") != s(&mb, "config_after") {
        println!("~ the lock file changed");
    }
    let mut same = 0;
    let ids: std::collections::BTreeSet<&String> = ja.keys().chain(jb.keys()).collect();
    for id in ids {
        match (ja.get(id), jb.get(id)) {
            (None, Some(j)) => println!("+ {id:<24} {}", job_line(j)),
            (Some(j), None) => println!("- {id:<24} {}", job_line(j)),
            (Some(x), Some(y)) => {
                let mut what = Vec::new();
                if s(x, "state") != s(y, "state") && !(is_ok(x) && is_ok(y)) {
                    what.push(format!("{} → {}", s(x, "state"), s(y, "state")));
                }
                let (ox, oy) = (outputs_str(x), outputs_str(y));
                if ox != oy && !oy.is_empty() && !ox.is_empty() {
                    what.push(format!("outputs {ox} → {oy}"));
                } else if ox == oy && !ox.is_empty() && s(x, "ih") != s(y, "ih") && !s(y, "ih").is_empty() && !s(x, "ih").is_empty() {
                    what.push("recipe changed, same outputs (early cutoff)".into());
                }
                if s(x, "nix_path") != s(y, "nix_path") {
                    what.push(format!("{} → {}", s(x, "nix_path"), s(y, "nix_path")));
                }
                if what.is_empty() {
                    same += 1;
                } else {
                    println!("~ {id:<24} {}", what.join("; "));
                }
            }
            (None, None) => unreachable!(),
        }
    }
    println!("({same} job(s) unchanged)");
    Ok(())
}

fn is_ok(j: &BTreeMap<String, Value>) -> bool {
    matches!(s(j, "state"), "built" | "cached" | "ingested" | "fetched" | "resolved")
}

/// The most recent snapshot entry for `job`: (snapshot, entry).
pub fn latest_job(store: &Store, job: &str) -> Res<Option<(Id, BTreeMap<String, Value>)>> {
    let mut seen = std::collections::BTreeSet::new();
    for e in store.history()?.iter().rev() {
        if !seen.insert(e.snap) {
            continue;
        }
        let (_, jobs) = jobs(store, &e.snap)?;
        if let Some(j) = jobs.get(job) {
            return Ok(Some((e.snap, j.clone())));
        }
    }
    Ok(None)
}

pub fn parse_id(kind: HashKind, s: &str) -> Option<Id> {
    Id::parse_as(kind, s).ok()
}
