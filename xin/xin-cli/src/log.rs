//! `xin log`: find the runs behind an object or a job and show their logs (D-37).

use std::io::Write;
use std::path::Path;

use fs_err as fs;
use xin_store::{Digest, HashKind, Id, Producer, Store, Value};

use crate::Res;

/// What the user asked about.
pub(crate) enum Target {
    Object(Id),
    Job(Id),
    /// An ingest node (or a reference, D-62): its object, and when the build that last
    /// ingested (checked) it ran.
    Ingested { oh: Id, snap: Id, time_ms: i64, changed: bool, reference: bool },
}

/// Where `nix log` finds the build log of `path` (`daemon`, a binary cache URL), if anywhere.
/// Asks Nix the same way the user would, so binary caches are consulted too (network).
fn nix_log_source(path: &str) -> Option<String> {
    let out = std::process::Command::new("nix")
        .args(["--extra-experimental-features", "nix-command", "log", path])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let from = err.lines().find_map(|l| l.rsplit_once(" from '")).map(|(_, f)| f.trim_end_matches('\'').to_owned());
    Some(from.unwrap_or_else(|| "Nix".to_owned()))
}

/// `job[:output]` (its latest appearance in the history, or in snapshot `snap`), a path in the
/// result view `results`, or a hex prefix of an OH or IH (optionally `oh_`/`ih_`-prefixed).
pub(crate) fn find(store: &Store, results: &Path, what: &str, snap: Option<&Id>) -> Res<Target> {
    let (job, output) = what.split_once(':').unwrap_or((what, "out"));
    // A job id: its latest appearance in the history (failed runs included), or its entry in
    // the snapshot asked for.
    let found = match snap {
        None => crate::history::latest_job(store, job)?,
        Some(snap) => match crate::history::jobs(store, snap)?.1.remove(job) {
            Some(j) => Some((*snap, j)),
            None => return Err(format!("{job} is not a job of snapshot snap_{} (see `xin history {job}`)", short(snap)).into()),
        },
    };
    if let Some((snap, j)) = found {
        let get = |k: &str| match j.get(k) {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        };
        // Nodes xin runs nothing for have no logs: say what they are instead.
        match get("state").as_deref() {
            Some("resolved") => {
                let path = get("nix_path").unwrap_or_default();
                let nix = match nix_log_source(&path) {
                    Some(from) => format!("Nix has its build log (from {from}): nix log {path}"),
                    None => "Nix has no build log for it either".to_owned(),
                };
                return Err(format!("{job} is a nix node: Nix provided {path}; xin ran nothing for it, so xin has no log.\n{nix}").into());
            }
            Some(state @ ("ingested" | "referenced")) => {
                let oh = match j.get("outputs") {
                    Some(Value::Object(o)) => match o.get("out") {
                        Some(Value::Str(oh)) => Id::parse_as(HashKind::Oh, oh)?,
                        _ => return Err(format!("{job}: snapshot entry without an output").into()),
                    },
                    _ => return Err(format!("{job}: snapshot entry without an output").into()),
                };
                let time_ms = store.history()?.iter().rev().find(|e| e.snap == snap).map_or(0, |e| e.time_ms);
                let changed = j.get("changed") == Some(&Value::Bool(true));
                let reference = state == "referenced";
                return Ok(Target::Ingested { oh, snap, time_ms, changed, reference });
            }
            _ => {}
        }
        if !what.contains(':')
            && let Some(ih) = get("ih").and_then(|s| crate::history::parse_id(HashKind::Ih, &s))
        {
            return Ok(Target::Job(ih));
        }
        if let Some(Value::Object(outs)) = j.get("outputs") {
            return match outs.get(output) {
                Some(Value::Str(oh)) => Ok(Target::Object(Id::parse_as(HashKind::Oh, oh)?)),
                _ => Err(format!(
                    "{job} has no output {output:?}; pick one with {job}:<output> ({})",
                    outs.keys().cloned().collect::<Vec<_>>().join(", ")
                )
                .into()),
            };
        }
        let state = get("state").unwrap_or_default();
        let why = get("why").map(|w| format!(": {w}")).unwrap_or_default();
        return Err(format!("{job} has no log: it was {state} in its latest snapshot{why}").into());
    }
    // A path in the result view (D-60): the object its link points into.
    if let Ok(target) = fs::canonicalize(results.join(what))
        && let Some(oh) = xin_graph::results::object_of(&target)
    {
        return Ok(Target::Object(oh));
    }

    let (kinds, prefix): (&[HashKind], &str) = match what.split_once('_') {
        Some(("oh", p)) => (&[HashKind::Oh], p),
        Some(("ih", p)) => (&[HashKind::Ih], p),
        _ => (&[HashKind::Oh, HashKind::Ih], what),
    };
    if prefix.len() < 4 || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "{what:?}: not a job, not a path in {} and not a hash prefix (≥ 4 hex characters). \
             Failed jobs have no result; use the ih from `xin build` or `xin failed list`",
            results.display()
        )
        .into());
    }
    let prefix = prefix.to_ascii_lowercase();
    let mut found = Vec::new();
    for kind in kinds {
        let dir = match kind {
            HashKind::Oh => "o",
            _ => "x",
        };
        let Ok(it) = fs::read_dir(store.root().join(dir).join(&prefix[..2])) else { continue };
        for e in it.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix)
                && let Ok(d) = Digest::from_hex(&name)
            {
                found.push(Id::new(*kind, d));
            }
        }
    }
    match &found[..] {
        [] => Err(format!("nothing in the store matches {what:?}").into()),
        [id] if id.kind == HashKind::Oh => Ok(Target::Object(*id)),
        [id] => Ok(Target::Job(*id)),
        many => Err(format!(
            "{what:?} is ambiguous: {}",
            many.iter().map(|i| format!("{}_{}", i.kind.prefix(), &i.digest.to_hex()[..12])).collect::<Vec<_>>().join(", ")
        )
        .into()),
    }
}

struct Run {
    ih: Id,
    rel: String,
    rec: std::collections::BTreeMap<String, Value>,
}

impl Run {
    fn int(&self, k: &str) -> i64 {
        match self.rec.get(k) {
            Some(Value::Int(i)) => *i,
            _ => 0,
        }
    }
    fn str(&self, k: &str) -> String {
        match self.rec.get(k) {
            Some(Value::Str(s)) => s.clone(),
            Some(Value::Int(i)) => i.to_string(),
            _ => String::new(),
        }
    }
    fn log(&self, which: &str) -> Option<Id> {
        let Some(Value::Object(logs)) = self.rec.get("logs") else { return None };
        match logs.get(which) {
            Some(Value::Str(s)) => Id::parse_as(HashKind::Log, s).ok(),
            _ => None,
        }
    }
    fn produced(&self, oh: &Id) -> bool {
        matches!(self.rec.get("outputs"), Some(Value::Object(m)) if m.values().any(|v| *v == Value::id(*oh)))
    }
}

/// `streams`: which logs to print, in order (`stdout`, `stderr`). With both (or `all`), each
/// gets a header on stderr, and an empty one is only named; one stream alone is printed bare.
pub fn log(store: &Store, results: &Path, what: &str, snap: Option<&Id>, streams: &[&str], list_only: bool, all: bool) -> Res<bool> {
    let target = find(store, results, what, snap)?;
    let mut runs = Vec::new();
    let mut ingested = false;
    let mut err = std::io::stderr().lock();
    match target {
        Target::Ingested { oh, snap, time_ms, changed, reference: true } => {
            writeln!(err, "{what} is a reference node: xin uses the data where it is, nothing ran, so there is no log.")?;
            writeln!(err, "  content   oh_{} (pinned in xin.lock)", short(&oh))?;
            match store.reference_path(&oh) {
                Some(p) => writeln!(err, "  at        {}", p.display())?,
                None => writeln!(err, "  at        (no longer: the data changed or the store forgot it)")?,
            }
            let new = if changed { ", newly pinned" } else { ", unchanged" };
            writeln!(err, "  checked   by the build started {} UTC (snap_{}{new})", utc(time_ms), short(&snap))?;
            return Ok(true);
        }
        Target::Ingested { oh, snap, time_ms, changed, .. } => {
            writeln!(err, "{what} is an ingest node: xin copied it in, nothing ran, so there is no log.")?;
            writeln!(err, "  content   oh_{}", short(&oh))?;
            for p in store.producers(&oh)? {
                if let Producer::Ingest { path, first_seen } = p {
                    writeln!(
                        err,
                        "  from      {}  (this content first seen there {} UTC)",
                        String::from_utf8_lossy(&path),
                        utc(first_seen * 1000)
                    )?;
                }
            }
            let new = if changed { ", new content" } else { ", unchanged" };
            writeln!(err, "  ingested  by the build started {} UTC (snap_{}{new})", utc(time_ms), short(&snap))?;
            return Ok(true);
        }
        Target::Object(oh) => {
            let producers = store.producers(&oh)?;
            if producers.is_empty() {
                writeln!(err, "oh_{}: no producer recorded", short(&oh))?;
            }
            for p in producers {
                match p {
                    Producer::Ingest { path, first_seen } => {
                        ingested = true;
                        writeln!(
                            err,
                            "oh_{}: ingested from {} (first seen {} UTC)",
                            short(&oh),
                            String::from_utf8_lossy(&path),
                            utc(first_seen * 1000)
                        )?;
                    }
                    Producer::Job(ih) => {
                        for (rel, rec) in store.exec_records(&ih)? {
                            let Value::Object(rec) = rec else { continue };
                            let r = Run { ih, rel, rec };
                            if r.produced(&oh) {
                                runs.push(r);
                            }
                        }
                    }
                }
            }
        }
        Target::Job(ih) => {
            for (rel, rec) in store.exec_records(&ih)? {
                if let Value::Object(rec) = rec {
                    runs.push(Run { ih, rel, rec });
                }
            }
            if runs.is_empty() {
                writeln!(err, "ih_{}: no runs recorded", short(&ih))?;
            }
        }
    }
    runs.sort_by_key(|r| r.int("start_ms"));
    for (i, r) in runs.iter().enumerate() {
        let detail = r.str("detail");
        let mut status = if detail.is_empty() { r.str("status") } else { format!("{} ({detail})", r.str("status")) };
        // Copies between stores (D-45) are runs too, without logs.
        if r.str("kind") == "copy" {
            let to = r.str("to");
            status = format!("copied to {} ({})", if to.is_empty() { "(project)" } else { &to }, status);
        }
        writeln!(
            err,
            "run {}/{}  {} UTC  {:>7.1}s  {}  job {}  ih_{}  {}",
            i + 1,
            runs.len(),
            utc(r.int("start_ms")),
            r.int("wall_ms") as f64 / 1000.0,
            status,
            r.str("job_id"),
            short(&r.ih),
            r.rel
        )?;
    }
    if list_only || runs.is_empty() {
        return Ok(ingested || !runs.is_empty());
    }
    let with_logs = |r: &&Run| r.log("stdout").is_some() || r.log("stderr").is_some();
    let shown: Vec<&Run> = if all { runs.iter().collect() } else { runs.iter().rfind(with_logs).into_iter().collect() };
    let n = runs.len();
    let mut out = std::io::stdout().lock();
    for (i, r) in shown.iter().enumerate() {
        let idx = if all { i + 1 } else { runs.iter().position(|x| std::ptr::eq(x, *r)).map_or(n, |p| p + 1) };
        for which in streams {
            let log = r.log(which).map(|id| store.log_path(&id));
            let size = match &log {
                Some(p) => fs::metadata(p)?.len(),
                None => 0,
            };
            let empty = match (&log, size) {
                (None, _) => " (none recorded)",
                (Some(_), 0) => " (empty)",
                _ => "",
            };
            // A single stream of a single run is printed bare.
            if streams.len() > 1 || all {
                writeln!(err, "── {which} of run {idx}/{n}{empty} ──")?;
                err.flush()?;
            }
            if let Some(p) = log.filter(|_| size > 0) {
                std::io::copy(&mut fs::File::open(p)?, &mut out)?;
                out.flush()?;
            }
        }
        out.flush()?;
    }
    Ok(true)
}

fn short(id: &Id) -> String {
    id.digest.to_hex()[..12].to_owned()
}

/// `YYYY-MM-DD HH:MM:SS` (UTC) from Unix milliseconds.
pub(crate) fn utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    #[test]
    fn utc_dates() {
        assert_eq!(super::utc(0), "1970-01-01 00:00:00");
        assert_eq!(super::utc(315_532_800_000), "1980-01-01 00:00:00");
        assert_eq!(super::utc(1_796_396_803_000), "2026-12-04 15:06:43");
    }
}
