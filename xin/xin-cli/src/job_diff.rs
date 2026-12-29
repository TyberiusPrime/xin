//! `xin job diff` (D-166): two results of one job, side by side. By default its latest successful
//! run and the latest one of an earlier recipe: how the definition changed (the graph's node,
//! and which inputs got a new recipe), then which files of the outputs differ. The sides can be
//! runs or builds (D-186). With `--conflict`
//! the results one recipe gave (D-93): the accepted one and each other, and with three or more
//! the files that vary between them.

use crate::err;
use crate::error::{Context, Wrap};
use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;

use fs_err as fs;
use xin_store::{Ih, Oh, Pass, Snap, SourceKind, Store, Value, source_ih};

use crate::Res;
use crate::check::{evidence, get, snapshot_graph, source_evidence, str_of};
use crate::context::project_of;
use crate::format::{outs, plural, short, snap8, utc};
use crate::log::{Run, runs_of, versions};
use crate::snapshot::{jobs, latest_job, parse_id, resolve_snap};

/// `xin job diff <job> [a] [b]`, or with `conflict` `xin job diff <job> --conflict [a] [b]`.
pub fn diff(
    store: &Store,
    store_path: &std::path::Path,
    job: &str,
    sides: &[String],
    conflict: bool,
    snap: Option<&Snap>,
) -> Res<ExitCode> {
    if conflict {
        conflicts(store, store_path, job, sides, snap)
    } else {
        versions_diff(store, job, sides)
    }
}

// ---------------------------------------------------------------------------------------------
// Two versions.

/// One side of a comparison of versions: a run, or for a source a build's reading.
struct Side {
    /// `run 7`, `build 24d6d1a7`.
    label: String,
    /// When: `2026-12-20 10:00 UTC`.
    when: String,
    ih: Option<Ih>,
    /// The snapshot its definition is read from (`None`: none has it any more).
    snap: Option<Snap>,
    /// Given as a snapshot (D-186), not as a run.
    by_build: bool,
    outputs: BTreeMap<String, Oh>,
}

/// A successful run's outputs (`None`: it isn't one: failed, a copy, a mismatch).
fn run_outputs(r: &Run) -> Option<BTreeMap<String, Oh>> {
    if r.str("status") != "ok" || xin_store::is_copy(&r.rec) {
        return None;
    }
    match r.rec.get("outputs") {
        Some(Value::Object(o)) if !o.is_empty() => o
            .iter()
            .map(|(k, v)| match v {
                Value::Str(s) => Some((k.clone(), parse_id::<Oh>(s)?)),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// The latest snapshot whose entry for `job` has recipe `ih`.
fn snap_with(store: &Store, job: &str, ih: &Ih) -> Res<Option<Snap>> {
    let mut seen = BTreeSet::new();
    for e in store.history().pass()?.iter().rev() {
        if !seen.insert(e.snap) {
            continue;
        }
        let (_, entries) = jobs(store, &e.snap)?;
        if entries
            .get(job)
            .is_some_and(|j| parse_id::<Ih>(str_of(j, "ih")).as_ref() == Some(ih))
        {
            return Ok(Some(e.snap));
        }
    }
    Ok(None)
}

/// What a side was given as (D-186): a run (its index), or a snapshot.
enum Given {
    Run(usize),
    Build(Snap),
}

/// A number the job has a run of is that run; anything else is a snapshot (`HEAD~n`, a
/// bookmark, a hash prefix, which may be all digits too).
fn given(store: &Store, job: &str, what: &str, runs: usize) -> Res<Given> {
    let number = what.parse::<usize>().ok().filter(|n| n.to_string() == what);
    if let Some(n) = number.filter(|n| (1..=runs).contains(n)) {
        return Ok(Given::Run(n - 1));
    }
    match resolve_snap(store, what) {
        Ok(snap) => Ok(Given::Build(snap)),
        Err(_) if number.is_some() => Err(err!(
            "{job} has no run {what} (it has {runs}, see `xin job log {} --list`), and no snapshot matches it",
            xin_graph::shell_word(job)
        )),
        Err(e) => Err(e).wrap(|e| format!("{what}: not a run number, and {e}")),
    }
}

/// The result `job` had in snapshot `snap`, as a side (D-186): also one no run is recorded of
/// here (from a remote), and a source's content.
fn build_side(store: &Store, job: &str, snap: &Snap, runs: &[Run]) -> Res<Side> {
    let build = snap8(snap);
    let (m, mut entries) = jobs(store, snap)?;
    if m.get("finished") != Some(&Value::Bool(true)) {
        return Err(err!(
            "build {build} has no result yet (still running, or xin was killed)"
        ));
    }
    let entry = entries.remove(job).with_context(|| {
        format!(
            "{job} is not a job of build {build}{}",
            crate::snapshot::did_you_mean(store, job, Some(snap))
        )
    })?;
    let state = str_of(&entry, "state");
    let outputs: BTreeMap<String, Oh> = match entry.get("outputs") {
        Some(Value::Object(o)) => o
            .iter()
            .filter_map(|(k, v)| match v {
                Value::Str(s) => Some((k.clone(), parse_id::<Oh>(s)?)),
                _ => None,
            })
            .collect(),
        _ => BTreeMap::new(),
    };
    if outputs.is_empty() {
        let why = match (state, str_of(&entry, "why").lines().next()) {
            ("resolved", _) => ", provided by Nix: xin has no outputs of it to compare".to_owned(),
            (_, Some(why)) => format!(": {why}"),
            _ => String::new(),
        };
        return Err(err!("{job} has no result in build {build} ({state}{why})"));
    }
    let int = |k: &str| match m.get(k) {
        Some(Value::Int(i)) => Some(*i),
        _ => None,
    };
    let from = crate::snapshot::run_behind(store, snap, &entry, int("end_ms").unwrap_or(i64::MAX))?
        .map(|r| {
            let n = runs.iter().position(|x| x.rel == r.rel);
            let name = n.map_or_else(|| "a run".to_owned(), |n| format!("run {}", n + 1));
            format!(" ({name}, started {} UTC)", utc(r.int("start_ms")))
        })
        .unwrap_or_default();
    Ok(Side {
        label: format!("build {build}"),
        when: format!(
            "of {} UTC, {state}{from}",
            utc(int("time_ms").unwrap_or_default())
        ),
        ih: parse_id::<Ih>(str_of(&entry, "ih")),
        snap: Some(*snap),
        by_build: true,
        outputs,
    })
}

/// The latest build of the history that had a result of `job`.
fn latest_with_result(store: &Store, job: &str) -> Res<Option<Snap>> {
    let mut seen = BTreeSet::new();
    for e in store.history().pass()?.iter().rev() {
        if seen.insert(e.snap)
            && let Some(j) = jobs(store, &e.snap)?.1.get(job)
            && matches!(j.get("outputs"), Some(Value::Object(o)) if !o.is_empty())
        {
            return Ok(Some(e.snap));
        }
    }
    Ok(None)
}

/// A run as a side.
fn run_side(store: &Store, job: &str, runs: &[Run], i: usize) -> Res<Side> {
    let (n, r) = (i + 1, &runs[i]);
    let outputs = run_outputs(r).with_context(|| {
        format!(
            "{job} has no successful run {n} (see `xin job log {} --list`)",
            xin_graph::shell_word(job)
        )
    })?;
    // When the job started, and the build it ran in: `xin job history` has that one's time.
    let build = store
        .history()
        .pass()?
        .iter()
        .find(|e| e.snap.to_string() == r.str("snapshot"))
        .map(|e| format!(" in build {} of {} UTC", snap8(&e.snap), utc(e.time_ms)))
        .unwrap_or_default();
    Ok(Side {
        label: format!("run {n}"),
        when: format!("started {} UTC{build}", utc(r.int("start_ms"))),
        ih: Some(r.ih),
        snap: snap_with(store, job, &r.ih)?,
        by_build: false,
        outputs,
    })
}

/// The sides without any given: the latest successful run, and the latest one of an earlier
/// recipe. `None`: there is no such pair (it said so).
fn default_sides(store: &Store, job: &str, runs: &[Run]) -> Res<Option<(Side, Side)>> {
    let ok: Vec<usize> = (0..runs.len())
        .filter(|&i| run_outputs(&runs[i]).is_some())
        .collect();
    let Some(&latest) = ok.last() else {
        return Err(err!(
            "{job}: no successful run of it is recorded in this store (nothing ran here: \
             a nix node, or a result from another store); name two builds to compare its \
             results in them"
        ));
    };
    let Some(&before) = ok.iter().rev().find(|&&i| runs[i].ih != runs[latest].ih) else {
        println!(
            "{job}: all its successful runs ({}) had the same recipe, ih_{}: \
             nothing to compare (results of that recipe that differ: \
             \"xin job diff {} --conflict\")",
            ok.len(),
            short(&runs[latest].ih),
            xin_graph::shell_word(job)
        );
        return Ok(None);
    };
    Ok(Some((
        run_side(store, job, runs, before)?,
        run_side(store, job, runs, latest)?,
    )))
}

/// The sides given (D-186): one is compared with the latest of its kind.
fn given_sides(
    store: &Store,
    job: &str,
    sides: &[String],
    source: bool,
    runs: &[Run],
) -> Res<(Side, Side)> {
    let q = xin_graph::shell_word(job);
    // Nothing runs for a source: a number can only be a snapshot's.
    let parse = |what: &str| match source {
        true if what.parse::<usize>().is_ok() && resolve_snap(store, what).is_err() => Err(err!(
            "{job} is an ingest or reference: nothing runs, so there are no runs to name; \
             name builds (`HEAD~n`, a bookmark, a snapshot hash prefix)"
        )),
        _ => given(store, job, what, runs.len()),
    };
    let ok = |i: &usize| run_outputs(&runs[*i]).is_some();
    let a = parse(&sides[0])?;
    let b = match (sides.get(1), &a) {
        (Some(b), _) => parse(b)?,
        (None, Given::Run(i)) => Given::Run((0..runs.len()).rev().find(ok).unwrap_or(*i)),
        (None, Given::Build(_)) => Given::Build(
            latest_with_result(store, job)?
                .with_context(|| format!("{job} has no result in any build of the history"))?,
        ),
    };
    match (&a, &b) {
        (Given::Run(i), Given::Run(j)) if i == j => {
            // Not a successful one: say that.
            run_side(store, job, runs, *i)?;
            let which = match sides {
                [_] => format!("run {} is {job}'s latest successful run", i + 1),
                _ => format!("both are run {}", i + 1),
            };
            let others: Vec<String> = (0..runs.len())
                .filter(|k| k != i && ok(k))
                .map(|k| (k + 1).to_string())
                .collect();
            return Err(match others.is_empty() {
                true => err!("{which}, and there is no other to compare it with"),
                false => err!(
                    "{which}: nothing to compare. Its other successful runs: {} (see `xin job log {q} --list`)",
                    others.join(", ")
                ),
            });
        }
        (Given::Build(x), Given::Build(y)) if x == y => {
            let which = match sides {
                [_] => format!("build {} is the latest with a result of {job}", snap8(x)),
                _ => format!("both are build {}", snap8(x)),
            };
            return Err(err!(
                "{which}: nothing to compare (its builds: `xin job history {q}`)"
            ));
        }
        _ => {}
    }
    let side = |g: &Given| match g {
        Given::Run(i) => run_side(store, job, runs, *i),
        Given::Build(snap) => build_side(store, job, snap, runs),
    };
    Ok((side(&a)?, side(&b)?))
}

fn versions_diff(store: &Store, job: &str, sides: &[String]) -> Res<ExitCode> {
    let (_, entry) = latest_job(store, job)?.with_context(|| {
        format!(
            "{job}: not a job of any snapshot in the history (built yet?){}",
            crate::snapshot::did_you_mean(store, job, None)
        )
    })?;
    let q = xin_graph::shell_word(job);
    let source = entry_source(&entry).is_some();
    let runs = match source {
        true => vec![],
        false => runs_of(store, &versions(store, job)?)?,
    };
    let found = match (sides, source) {
        ([], true) => {
            let ab = source_sides(store, job)?;
            if ab.is_none() {
                println!("{job}: every build read the same content");
            }
            ab
        }
        ([], false) => default_sides(store, job, &runs)?,
        _ => Some(given_sides(store, job, sides, source, &runs)?),
    };
    let Some((a, b)) = found else {
        return Ok(ExitCode::SUCCESS);
    };

    let ih = |s: &Side| {
        s.ih.map(|ih| format!(", ih_{}", short(&ih)))
            .unwrap_or_default()
    };
    println!("--- {}  {}{}", a.label, a.when, ih(&a));
    println!("+++ {}  {}{}", b.label, b.when, ih(&b));
    if a.ih == b.ih && a.outputs == b.outputs {
        // One recipe's results conflict only if they are different (D-185).
        println!(
            "\n{}",
            match (a.ih.is_some(), a.by_build || b.by_build) {
                (false, _) => "the same content",
                (_, true) => "the same recipe and the same result",
                _ => "the same recipe, and it gave the same outputs both times",
            }
        );
        return Ok(ExitCode::SUCCESS);
    }
    if a.ih.is_some() && a.ih == b.ih {
        println!("\nthe same recipe: their outputs conflict (\"xin job diff {q} --conflict\")");
    } else {
        definition(store, job, &a, &b)?;
    }
    println!("\noutputs:");
    outputs_diff(store, &a.outputs, &b.outputs, &a.label, &b.label);
    Ok(ExitCode::SUCCESS)
}

/// A source's latest two contents (D-144): the builds that read them.
fn source_sides(store: &Store, job: &str) -> Res<Option<(Side, Side)>> {
    let mut seen = BTreeSet::new();
    // Newest first: (snapshot, time, content).
    let mut read: Vec<(Snap, i64, Oh)> = vec![];
    for e in store.history().pass()?.iter().rev() {
        if !seen.insert(e.snap) {
            continue;
        }
        let (_, entries) = jobs(store, &e.snap)?;
        let Some((_, oh)) = entries.get(job).and_then(entry_source) else {
            continue;
        };
        if read.last().is_none_or(|(_, _, last)| *last != oh) {
            if read.len() == 2 {
                break;
            }
            read.push((e.snap, e.time_ms, oh));
        }
    }
    let [(bs, bt, bo), (as_, at, ao)] = read[..] else {
        return Ok(None);
    };
    let side = |snap: Snap, t: i64, oh: Oh| Side {
        label: format!("snapshot {}", snap8(&snap)),
        when: format!("{} UTC", utc(t)),
        ih: None,
        snap: Some(snap),
        by_build: false,
        outputs: [("out".to_owned(), oh)].into(),
    };
    Ok(Some((side(as_, at, ao), side(bs, bt, bo))))
}

/// The graph's node `job` in snapshot `snap` (as written, and parsed), and the snapshot's
/// entries.
type Defn = (Value, xin_graph::Graph, crate::snapshot::Jobs);

fn defn(store: &Store, snap: &Snap) -> Res<Defn> {
    let (m, entries) = jobs(store, snap)?;
    let graph = snapshot_graph(store, snap, &m)?;
    let Some(Value::Str(g)) = m.get("graph") else {
        return Err(err!("snapshot {} has no graph", snap8(snap)));
    };
    let text = fs::read(store.object_path(&Oh::parse(g).pass()?)).pass()?;
    let raw = Value::decode_lenient(&text)
        .wrap(|e| format!("the graph of snapshot {}: {e}", snap8(snap)))?;
    Ok((raw, graph, entries))
}

fn node_of<'a>(raw: &'a Value, job: &str) -> Option<&'a Value> {
    match raw {
        Value::Object(m) => match m.get("nodes")? {
            Value::Object(n) => n.get(job),
            _ => None,
        },
        _ => None,
    }
}

/// How the definition changed: the node's fields, then the inputs with a new recipe (an input
/// is named by job id, so its node can stay the same while what it is changes).
fn definition(store: &Store, job: &str, a: &Side, b: &Side) -> Res<()> {
    println!("\ndefinition:");
    let (Some(sa), Some(sb)) = (a.snap, b.snap) else {
        let gone = if a.snap.is_none() { &a.label } else { &b.label };
        println!("  (the version of {gone} is in no snapshot any more: its node is unknown)");
        return Ok(());
    };
    let (ra, ga, ea) = defn(store, &sa)?;
    let (rb, gb, eb) = defn(store, &sb)?;
    let mut lines = vec![];
    value_diff("", node_of(&ra, job), node_of(&rb, job), &mut lines);
    let mut deps: BTreeSet<&str> = BTreeSet::new();
    for g in [&ga, &gb] {
        if let Some(n) = g.nodes.get(job) {
            deps.extend(n.deps());
        }
    }
    // What an input is in a snapshot: its recipe, or a source's content.
    let what = |e: &crate::snapshot::Jobs, id: &str| {
        e.get(id).map(|j| match entry_source(j) {
            Some((_, oh)) => (false, oh.to_string()),
            None => (true, str_of(j, "ih").to_owned()),
        })
    };
    // Between two builds, an input is compared between them too.
    let builds = match a.by_build && b.by_build {
        true => format!(" {} {}", snap8(&sa), snap8(&sb)),
        false => String::new(),
    };
    let mut inputs = vec![];
    for id in deps {
        if let (Some((build, x)), Some((_, y))) = (what(&ea, id), what(&eb, id))
            && x != y
        {
            let how = if build { "a new recipe" } else { "new content" };
            inputs.push(format!(
                "input {id}: {how}    \"xin job diff {}{builds}\"",
                xin_graph::shell_word(id)
            ));
        }
    }
    if lines.is_empty() && inputs.is_empty() {
        println!(
            "  {}",
            if a.ih.is_none() {
                "the same node: the data it names changed"
            } else {
                "the node and its inputs are the same: what differs is what the build resolved \
                 for it (pins in xin.lock, a store's or tool's settings)"
            }
        );
    } else if lines.is_empty() {
        println!("  the node is the same");
    }
    for l in lines.iter().chain(&inputs) {
        println!("  {l}");
    }
    Ok(())
}

/// A value as one line (or more, indented by `hang`), as `Value::pretty` writes it.
fn shown(v: Option<&Value>, hang: usize) -> String {
    match v {
        None => "(none)".to_owned(),
        Some(v) => String::from_utf8_lossy(&v.pretty())
            .trim_end()
            .replace('\n', &format!("\n{}", " ".repeat(hang))),
    }
}

/// The differences between `a` and `b`, by field (`drv.inputs.reads: "a" → "b"`); a text of
/// several lines as a line diff.
fn value_diff(path: &str, a: Option<&Value>, b: Option<&Value>, out: &mut Vec<String>) {
    if a == b {
        return;
    }
    let at = |k: &str| {
        if path.is_empty() {
            k.to_owned()
        } else {
            format!("{path}.{k}")
        }
    };
    match (a, b) {
        (Some(Value::Object(x)), Some(Value::Object(y))) => {
            let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            for k in keys {
                value_diff(&at(k), x.get(k), y.get(k), out);
            }
        }
        (Some(Value::Array(x)), Some(Value::Array(y))) if x.len() == y.len() => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                value_diff(&format!("{path}[{i}]"), Some(p), Some(q), out);
            }
        }
        (Some(Value::Str(x)), Some(Value::Str(y))) if x.contains('\n') || y.contains('\n') => {
            out.push(format!("{path}:"));
            let d = similar::TextDiff::from_lines(x.as_str(), y.as_str());
            for (i, group) in d.grouped_ops(2).iter().enumerate() {
                if i > 0 {
                    out.push("  ...".to_owned());
                }
                for op in group {
                    for c in d.iter_changes(op) {
                        let sign = match c.tag() {
                            similar::ChangeTag::Delete => '-',
                            similar::ChangeTag::Insert => '+',
                            similar::ChangeTag::Equal => ' ',
                        };
                        out.push(format!("  {sign} {}", c.value().trim_end_matches('\n')));
                    }
                }
            }
        }
        _ => {
            let hang = path.len() + 4;
            out.push(format!("{path}: {}", shown(a, hang)));
            out.push(format!("{}→ {}", " ".repeat(path.len()), shown(b, hang)));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The results of one recipe.

/// One of the outputs a recipe gave, and the runs that gave it.
struct Res1 {
    outputs: BTreeMap<String, Oh>,
    runs: Vec<usize>,
    /// The CPU levels its runs saw (D-192).
    cpus: BTreeSet<String>,
    note: &'static str,
}

/// `A`, `B`, …, `Z`, `AA`, …
fn letter(mut i: usize) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'A' + (i % 26) as u8);
        if i < 26 {
            break;
        }
        i = i / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).expect("ascii")
}

fn conflicts(
    store: &Store,
    store_path: &std::path::Path,
    job: &str,
    pick: &[String],
    given: Option<&Snap>,
) -> Res<ExitCode> {
    let (snap, entry) = match given {
        Some(s) => (
            *s,
            jobs(store, s)?.1.remove(job).with_context(|| {
                format!(
                    "{job} is not a job of snapshot {}{}",
                    snap8(s),
                    crate::snapshot::did_you_mean(store, job, Some(s))
                )
            })?,
        ),
        None => latest_job(store, job)?.with_context(|| {
            format!(
                "{job}: not a job of any snapshot in the history (built yet?){}",
                crate::snapshot::did_you_mean(store, job, None)
            )
        })?,
    };
    // An ingest or reference (D-144): checked by reading its data again.
    let source = entry_source(&entry);
    let ih = match source {
        Some((kind, oh)) => source_ih(kind, &oh),
        None => parse_id::<Ih>(str_of(&entry, "ih"))
            .with_context(|| format!("{job} has no recipe (state {})", str_of(&entry, "state")))?,
    };
    // A placed job (D-43) is claimed in the store it is placed in.
    let attached = match (str_of(&entry, "store"), project_of(store_path)) {
        ("", _) | (_, None) => vec![],
        (_, Some(root)) => snapshot_graph(store, &snap, &jobs(store, &snap)?.0)?
            .open_stores_unleased(&root, store)
            .pass()?,
    };
    let claims = match str_of(&entry, "store") {
        "" => store,
        name => attached
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, s)| s)
            .with_context(|| format!("{job}: its result is in store {name}, which isn't open"))?,
    };
    let ev = match source {
        Some((_, oh)) => source_evidence(store, &ih, &oh)?,
        None => evidence(store, claims, &ih)?
            .with_context(|| format!("{job} has no result in this store"))?,
    };

    // The results, the accepted one first, each with the runs (numbered as `xin job log`
    // numbers them) that gave it.
    let mut results = vec![Res1 {
        outputs: ev.outputs.clone(),
        runs: vec![],
        cpus: BTreeSet::new(),
        note: if source.is_some() {
            "what the build read"
        } else {
            "accepted"
        },
    }];
    // Fetches the network answered differently, with what came (a check doesn't keep it).
    let mut unkept = vec![];
    let runs = runs_of(store, &[ih])?;
    for (i, r) in runs.iter().enumerate() {
        let n = i + 1;
        let got = match r.str("status").as_str() {
            "mismatch" => {
                let Some(Value::Object(d)) = r.rec.get("detail") else {
                    continue;
                };
                match parse_id::<Oh>(str_of(d, "got")) {
                    Some(oh) => [("out".to_owned(), oh)].into(),
                    None => {
                        unkept.push((
                            n,
                            r.str("source"),
                            str_of(d, "expected").to_owned(),
                            str_of(d, "got").to_owned(),
                        ));
                        continue;
                    }
                }
            }
            _ => match run_outputs(r) {
                Some(o) => o,
                None => continue,
            },
        };
        let level: Option<String> = match r.rec.get("cpu") {
            Some(Value::Object(c)) => Some(str_of(c, "level").to_owned()).filter(|l| !l.is_empty()),
            _ => None,
        };
        match results.iter_mut().find(|x| x.outputs == got) {
            Some(x) => {
                x.runs.push(n);
                x.cpus.extend(level);
            }
            None => results.push(Res1 {
                outputs: got,
                runs: vec![n],
                cpus: level.into_iter().collect(),
                note: "",
            }),
        }
    }
    // Claims whose runs were elsewhere (a push, another store's check).
    for alt in claims.alternates(&ih).pass()? {
        if !results.iter().any(|x| x.outputs == alt) {
            results.push(Res1 {
                outputs: alt,
                runs: vec![],
                cpus: BTreeSet::new(),
                note: "claimed, its run is recorded elsewhere",
            });
        }
    }
    if results.len() == 1 && unkept.is_empty() {
        println!(
            "{job}: no run gave other outputs ({}; {})",
            plural(ev.agree, "run", "runs"),
            ev.state()
        );
        return Ok(ExitCode::SUCCESS);
    }
    let ran: usize = results.iter().map(|x| x.runs.len()).sum::<usize>() + unkept.len();
    println!(
        "{job}: {} from {} (one recipe, ih_{})",
        plural(results.len() + unkept.len(), "result", "results"),
        plural(ran, "run", "runs"),
        short(&ih)
    );
    let w = results
        .iter()
        .map(|x| outs(&x.outputs).len())
        .max()
        .unwrap_or(0);
    // Which CPU gave which result, when the runs saw different ones.
    let cpus: BTreeSet<&String> = results.iter().flat_map(|x| &x.cpus).collect();
    let several_cpus = cpus.len() > 1;
    for (i, x) in results.iter().enumerate() {
        let on = if several_cpus && !x.cpus.is_empty() {
            let cpus: Vec<&str> = x.cpus.iter().map(String::as_str).collect();
            format!(" on {}", cpus.join(", "))
        } else {
            String::new()
        };
        let runs = match &x.runs[..] {
            [] => "no run here".to_owned(),
            [n] => format!("run {n}"),
            ns => format!(
                "runs {}",
                ns.iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        let note = if x.note.is_empty() {
            String::new()
        } else {
            format!("   {}", x.note)
        };
        println!(
            "  {:<2} {:<w$}  {runs}{on}{note}",
            letter(i),
            outs(&x.outputs)
        );
    }
    for (n, source, expected, got) in &unkept {
        println!(
            "  run {n}: {source} served content with hash {got}, pinned {expected}; a check \
             doesn't keep content that isn't the pin"
        );
    }

    // Which results to compare: a pair named, or each against the accepted one.
    let find = |given: &str| -> Res<usize> {
        if let Ok(n) = given.parse::<usize>() {
            return results
                .iter()
                .position(|x| x.runs.contains(&n))
                .with_context(|| {
                    format!(
                        "run {n} gave none of these results (see `xin job log ih_{} --list`)",
                        short(&ih)
                    )
                });
        }
        (0..results.len())
            .find(|&i| letter(i).eq_ignore_ascii_case(given))
            .with_context(|| {
                format!(
                    "{given}: not a result: a letter (A to {}) or a run number",
                    letter(results.len() - 1)
                )
            })
    };
    let pairs: Vec<(usize, usize)> = match pick {
        [] => (1..results.len()).map(|i| (0, i)).collect(),
        [b] => vec![(0, find(b)?)],
        [a, b] => vec![(find(a)?, find(b)?)],
        _ => unreachable!("clap takes at most two"),
    };
    if pick.is_empty() && results.len() >= 3 {
        let trees: Vec<(String, BTreeMap<String, Option<Tree>>)> = results
            .iter()
            .enumerate()
            .map(|(i, x)| {
                let t = x
                    .outputs
                    .iter()
                    .map(|(name, oh)| (name.clone(), tree_of(store, oh)))
                    .collect();
                (letter(i), t)
            })
            .collect();
        println!("\nfiles that vary:");
        let lines = varying(&trees);
        if lines.is_empty() {
            println!("  none (the outputs differ only in what is no longer in the store)");
        }
        for l in lines {
            println!("  {l}");
        }
    }
    for (a, b) in pairs {
        let (la, lb) = (letter(a), letter(b));
        println!("\n{la} vs {lb}:");
        outputs_diff(store, &results[a].outputs, &results[b].outputs, &la, &lb);
    }
    if source.is_none() {
        println!(
            "\nlogs of every run: \"xin job log ih_{} --all\"",
            short(&ih)
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// The files whose content isn't the same in every result: by output (when there are several)
/// and path, the results grouped by content (`noise  3 versions: A | B | C`). `trees`: per
/// result, its letter and its outputs' trees (`None`: collected).
fn varying(trees: &[(String, BTreeMap<String, Option<Tree>>)]) -> Vec<String> {
    let names: BTreeSet<&String> = trees.iter().flat_map(|(_, t)| t.keys()).collect();
    let several = names.len() > 1;
    let mut out = vec![];
    let mut gone: BTreeSet<&str> = BTreeSet::new();
    for name in names {
        let have: Vec<(&str, Option<&Tree>)> = trees
            .iter()
            .filter_map(|(l, t)| match t.get(name) {
                Some(Some(tree)) => Some((l.as_str(), Some(tree))),
                Some(None) => {
                    gone.insert(l);
                    None
                }
                None => Some((l.as_str(), None)),
            })
            .collect();
        let paths: BTreeSet<&String> = have
            .iter()
            .flat_map(|(_, t)| t.iter().flat_map(|t| t.keys()))
            .collect();
        let rows: Vec<(String, Vec<Vec<&str>>, bool)> = paths
            .into_iter()
            .filter_map(|p| {
                // Groups of results with the same content, in letter order; absent last.
                let mut groups: Vec<(Option<&FileInfo>, Vec<&str>)> = vec![];
                for (l, t) in &have {
                    let f = t.and_then(|t| t.get(p));
                    match groups.iter_mut().find(|(g, _)| *g == f) {
                        Some((_, ls)) => ls.push(l),
                        None => groups.push((f, vec![l])),
                    }
                }
                if groups.len() < 2 {
                    return None;
                }
                let absent = groups.iter().any(|(f, _)| f.is_none());
                groups.sort_by_key(|(f, _)| f.is_none());
                let label = if several {
                    format!("{name}: {}", show(p))
                } else {
                    show(p).to_owned()
                };
                Some((
                    label,
                    groups.into_iter().map(|(_, ls)| ls).collect(),
                    absent,
                ))
            })
            .collect();
        let w = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
        for (label, groups, absent) in rows {
            let n = groups.len() - usize::from(absent);
            let parts: Vec<String> = groups.iter().map(|ls| ls.join(" ")).collect();
            let shown = if absent {
                let (last, rest) = parts.split_last().expect("two groups");
                format!("{} | {last} (absent)", rest.join(" | "))
            } else {
                parts.join(" | ")
            };
            out.push(format!(
                "{label:<w$}  {}: {shown}",
                plural(n, "version", "versions")
            ));
        }
    }
    if !gone.is_empty() {
        out.push(format!(
            "(not counted: {} no longer in the store)",
            gone.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Output trees.

/// A file's kind and content, for a diff: `(what, size)`.
type FileInfo = (String, u64);
/// An output's files by path (`""`: the output itself, when it is a file).
type Tree = BTreeMap<String, FileInfo>;

fn files(n: &xin_store::tree::Node, prefix: &str, out: &mut Tree) {
    use xin_store::tree::Node as T;
    match n {
        T::File {
            exec, size, blob, ..
        } => {
            out.insert(
                prefix.to_owned(),
                (
                    format!("{}{}", blob.to_hex(), if *exec { "x" } else { "" }),
                    *size,
                ),
            );
        }
        T::Symlink { target, .. } => {
            out.insert(
                prefix.to_owned(),
                (format!("-> {}", String::from_utf8_lossy(target)), 0),
            );
        }
        T::Dir { entries, .. } => {
            if entries.is_empty() && !prefix.is_empty() {
                out.insert(format!("{prefix}/"), ("dir".into(), 0));
            }
            for (name, child) in entries {
                let name = String::from_utf8_lossy(name);
                let p = if prefix.is_empty() {
                    name.into_owned()
                } else {
                    format!("{prefix}/{name}")
                };
                files(child, &p, out);
            }
        }
    }
}

fn tree_of(store: &Store, oh: &Oh) -> Option<Tree> {
    let node = store.tree(oh).ok()?;
    let mut out = BTreeMap::new();
    files(&node, "", &mut out);
    Some(out)
}

fn show(p: &str) -> &str {
    if p.is_empty() {
        "(the output itself)"
    } else {
        p
    }
}

/// Per output, the files that differ between `a` and `b` (called `la`, `lb`), and a command to
/// compare the first.
fn outputs_diff(
    store: &Store,
    a: &BTreeMap<String, Oh>,
    b: &BTreeMap<String, Oh>,
    la: &str,
    lb: &str,
) {
    let diffoscope = std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("diffoscope").exists()));
    let names: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    for name in names {
        let (Some(before), Some(now)) = (a.get(name), b.get(name)) else {
            let only = if a.contains_key(name) { la } else { lb };
            println!("  {name}: only in {only}");
            continue;
        };
        if now == before {
            println!("  {name}: the same");
            continue;
        }
        let (Some(x), Some(y)) = (tree_of(store, before), tree_of(store, now)) else {
            println!(
                "  {name}: {} vs {}: one of them is no longer in the store (collected)",
                short(before),
                short(now)
            );
            continue;
        };
        println!("  {name}: {} vs {}", short(before), short(now));
        let mut changed = vec![];
        for (p, f) in &x {
            match y.get(p) {
                None => println!("    only in {la}: {}", show(p)),
                Some(g) if g != f => {
                    let sizes = if f.1 == g.1 {
                        format!("{} B each", f.1)
                    } else {
                        format!("{} B vs {} B", f.1, g.1)
                    };
                    println!("    differs: {}  ({sizes})", show(p));
                    changed.push(p.clone());
                }
                _ => {}
            }
        }
        for p in y.keys().filter(|p| !x.contains_key(*p)) {
            println!("    only in {lb}: {}", show(p));
        }
        // The data a source held is where it was, not in the store.
        if let Some(p) = changed
            .first()
            .filter(|_| store.available(before) && store.available(now))
        {
            let at = |oh: &Oh| {
                let base = store.object_path(oh);
                let at = if p.is_empty() { base } else { base.join(p) };
                xin_graph::shell_word(&at.to_string_lossy())
            };
            let tool = if diffoscope { "diffoscope" } else { "diff" };
            println!("    compare: \"{tool} {} {}\"", at(before), at(now));
        }
    }
}

/// A snapshot entry of an ingest or reference: its kind, and the content the build read.
pub(crate) fn entry_source(entry: &BTreeMap<String, Value>) -> Option<(SourceKind, Oh)> {
    let kind = match str_of(entry, "state") {
        "ingested" => SourceKind::Ingest,
        "referenced" => SourceKind::Reference,
        _ => return None,
    };
    match get(entry, "outputs")? {
        Value::Object(o) => match o.get("out")? {
            Value::Str(s) => Some((kind, parse_id::<Oh>(s)?)),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> Option<Tree> {
        Some(
            files
                .iter()
                .map(|(p, c)| (p.to_string(), (c.to_string(), 1)))
                .collect(),
        )
    }

    #[test]
    fn letters() {
        assert_eq!(
            [0, 1, 25, 26, 27, 701, 702].map(letter),
            ["A", "B", "Z", "AA", "AB", "ZZ", "AAA"]
        );
    }

    #[test]
    fn three_results_group_by_file() {
        let one = |t| [("out".to_owned(), t)].into();
        let trees = vec![
            (
                "A".into(),
                one(tree(&[("noise", "1"), ("stats", "s"), ("same", "x")])),
            ),
            (
                "B".into(),
                one(tree(&[("noise", "2"), ("stats", "s"), ("same", "x")])),
            ),
            (
                "C".into(),
                one(tree(&[("noise", "3"), ("stats", "t"), ("same", "x")])),
            ),
            ("D".into(), one(tree(&[("noise", "1"), ("same", "x")]))),
            ("E".into(), one(None)),
        ];
        assert_eq!(
            varying(&trees),
            [
                "noise  3 versions: A D | B | C",
                "stats  2 versions: A B | C | D (absent)",
                "(not counted: E no longer in the store)",
            ]
        );
    }

    #[test]
    fn fields_and_script_lines() {
        let v = |s: &str| Value::decode_lenient(s.as_bytes()).unwrap();
        let a = v(r#"{"kind": "build", "drv": {"script": "a\nb\nc\n", "inputs": {"x": "p"}}}"#);
        let b = v(r#"{"kind": "build", "drv": {"script": "a\nB\nc\n", "inputs": {"x": "q"}}}"#);
        let mut out = vec![];
        value_diff("", Some(&a), Some(&b), &mut out);
        assert_eq!(
            out,
            [
                "drv.inputs.x: \"p\"",
                "            → \"q\"",
                "drv.script:",
                "    a",
                "  - b",
                "  + B",
                "    c",
            ]
        );
    }

    /// Lists of one length item by item, others whole; the changed places of a long script.
    #[test]
    fn lists_and_long_scripts() {
        let v = |s: &str| Value::decode_lenient(s.as_bytes()).unwrap();
        let diff = |a: &Value, b: &Value| {
            let mut out = vec![];
            value_diff("x", Some(a), Some(b), &mut out);
            out
        };
        assert_eq!(
            diff(&v(r#"["a", "b"]"#), &v(r#"["a", "c"]"#)),
            ["x[1]: \"b\"", "    → \"c\""]
        );
        // The second line of a value is under its first.
        assert_eq!(
            diff(&v(r#"["a"]"#), &v("[]")),
            ["x: [\n       \"a\"\n     ]", " → []"]
        );
        let lines = |changed: &[usize]| {
            let l = (0..20).map(|i| match changed.contains(&i) {
                true => format!("new {i}\n"),
                false => format!("{i}\n"),
            });
            Value::str(l.collect::<String>())
        };
        let out = diff(&lines(&[]), &lines(&[0, 19]));
        assert_eq!(
            out,
            [
                "x:",
                "  - 0",
                "  + new 0",
                "    1",
                "    2",
                "  ...",
                "    17",
                "    18",
                "  - 19",
                "  + new 19",
            ]
        );
        // One line that became several is a line diff too.
        assert_eq!(
            diff(&Value::str("a\n"), &Value::str("b")),
            ["x:", "  - a", "  + b"]
        );
    }
}
