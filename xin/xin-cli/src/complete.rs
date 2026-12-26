//! Shell completion (D-96): bash, zsh and fish ask the `xin` binary itself on every Tab
//! (`source <(COMPLETE=bash xin)`), so job ids, exports and snapshots come from the project as
//! it is now. A completer sees only the word being completed, not the rest of the line: it
//! reads the project in the current directory (`xin.json`, `.xin/store`), as the commands do
//! without `--store`. Anything unreadable gives no candidates rather than an error.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;

use clap_complete::engine::CompletionCandidate;
use fs_err as fs;
use xin_store::{Store, Value};

/// Snapshots offered as `HEAD~n`: the most recent ones.
const RECENT: usize = 10;

fn store() -> Option<Store> {
    Store::open_unleased(Path::new(".xin/store"), None).ok()
}

/// The project's graph as last written (`xin.json`), if any.
fn graph() -> Option<BTreeMap<String, Value>> {
    match Value::decode_lenient(&fs::read("xin.json").ok()?).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn keys(m: &BTreeMap<String, Value>, k: &str) -> Vec<String> {
    match m.get(k) {
        Some(Value::Object(o)) => o.keys().cloned().collect(),
        _ => vec![],
    }
}

fn str_of<'a>(m: &'a BTreeMap<String, Value>, k: &str) -> &'a str {
    match m.get(k) {
        Some(Value::Str(s)) => s,
        _ => "",
    }
}

fn candidate(value: &str, help: &str) -> CompletionCandidate {
    CompletionCandidate::new(value).help((!help.is_empty()).then(|| help.to_owned().into()))
}

/// The jobs of the latest build with a result, each with its state there.
fn latest_jobs(s: &Store) -> BTreeMap<String, BTreeMap<String, Value>> {
    let Ok(Some(head)) = crate::snapshot::latest_with_result(s) else {
        return BTreeMap::new();
    };
    crate::snapshot::jobs(s, &head)
        .map(|(_, j)| j)
        .unwrap_or_default()
}

/// Job ids (with their state in the latest build; jobs of the graph not built yet say so) and
/// export names. After a `:`, that job's outputs (`job:output`, as `xin job log` takes).
pub fn jobs(current: &OsStr) -> Vec<CompletionCandidate> {
    let current = current.to_string_lossy();
    let built = store().map(|s| latest_jobs(&s)).unwrap_or_default();
    if let Some((job, _)) = current.split_once(':') {
        let Some(Value::Object(outs)) = built.get(job).and_then(|j| j.get("outputs")) else {
            return vec![];
        };
        return outs
            .keys()
            .map(|o| format!("{job}:{o}"))
            .filter(|v| v.starts_with(&*current))
            .map(|v| candidate(&v, "output"))
            .collect();
    }
    let g = graph().unwrap_or_default();
    let mut out: BTreeMap<String, String> = built
        .iter()
        .map(|(id, j)| (id.clone(), str_of(j, "state").to_owned()))
        .collect();
    for id in keys(&g, "nodes") {
        out.entry(id).or_insert_with(|| "not built yet".into());
    }
    for e in keys(&g, "exports") {
        out.insert(e, "export".into());
    }
    by_level(&current, out)
}

/// Like paths: below what is typed, one level at a time. Ids deeper down are offered as their
/// next directory (`align/`, with how many jobs are in it), so a large graph lists a screenful.
/// When no id starts with what is typed, the ids that contain it anywhere (ignoring case),
/// whole: `bwa` finds `tools/bwa`.
fn by_level(current: &str, ids: BTreeMap<String, String>) -> Vec<CompletionCandidate> {
    if !current.is_empty() && !ids.keys().any(|v| v.starts_with(current)) {
        let lower = current.to_lowercase();
        return ids
            .iter()
            .filter(|(v, _)| v.to_lowercase().contains(&lower))
            .map(|(id, help)| candidate(id, help))
            .collect();
    }
    let mut dirs: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = Vec::new();
    for (id, help) in ids.iter().filter(|(v, _)| v.starts_with(current)) {
        match id[current.len()..].find('/') {
            // Typed inside a segment that the id continues past: complete the segment.
            Some(i) => {
                *dirs
                    .entry(id[..current.len() + i + 1].to_owned())
                    .or_default() += 1
            }
            None => out.push(candidate(id, help)),
        }
    }
    out.extend(
        dirs.into_iter()
            .map(|(d, n)| candidate(&d, &format!("{n} job{}", if n == 1 { "" } else { "s" }))),
    );
    out
}

/// `HEAD`, `HEAD~n` for the recent builds, and bookmarks; each with its snapshot and time.
pub fn snapshots(current: &OsStr) -> Vec<CompletionCandidate> {
    let current = current.to_string_lossy();
    let Some(s) = store() else { return vec![] };
    let when = |ms: i64| {
        jiff::Timestamp::from_millisecond(ms)
            .map(|t| {
                jiff::tz::TimeZone::UTC
                    .to_datetime(t)
                    .strftime("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    let history = s.history().unwrap_or_default();
    for (n, e) in history.iter().rev().take(RECENT).enumerate() {
        let name = if n == 0 {
            "HEAD".to_owned()
        } else {
            format!("HEAD~{n}")
        };
        out.push((
            name,
            format!("{} {}", &e.snap.digest.to_hex()[..8], when(e.time_ms)),
        ));
    }
    for (name, snap) in s.bookmarks().unwrap_or_default() {
        let t = s
            .bookmark_time_ms(&name)
            .ok()
            .flatten()
            .map(when)
            .unwrap_or_default();
        out.push((
            name,
            format!("bookmark: {} {t}", &snap.digest.to_hex()[..8]),
        ));
    }
    out.iter()
        .filter(|(v, _)| v.starts_with(&*current))
        .map(|(v, h)| candidate(v, h))
        .collect()
}

/// The graph's remotes.
pub fn remotes(current: &OsStr) -> Vec<CompletionCandidate> {
    let current = current.to_string_lossy();
    let Some(Value::Array(rs)) = graph().and_then(|g| g.get("remotes").cloned()) else {
        return vec![];
    };
    rs.iter()
        .filter_map(|r| match r {
            Value::Object(m) => Some(str_of(m, "name").to_owned()),
            _ => None,
        })
        .filter(|n| !n.is_empty() && n.starts_with(&*current))
        .map(|n| candidate(&n, "remote"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(current: &str, ids: &[&str]) -> Vec<String> {
        let ids = ids.iter().map(|i| (i.to_string(), String::new())).collect();
        by_level(current, ids)
            .iter()
            .map(|c| c.get_value().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn prefix_by_level_else_substring() {
        let ids = ["align/a", "align/b", "tools/bwa", "tools/samtools", "qc"];
        assert_eq!(values("", &ids), ["qc", "align/", "tools/"]);
        assert_eq!(values("tools/", &ids), ["tools/bwa", "tools/samtools"]);
        assert_eq!(values("bwa", &ids), ["tools/bwa"]);
        assert_eq!(values("SAM", &ids), ["tools/samtools"]);
        assert_eq!(values("tools", &ids), ["tools/"]);
        assert!(values("zzz", &ids).is_empty());
    }
}
