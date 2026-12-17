//! `xin job accessed`: what a traced run of a job used, per input (D-57, H-2).

use crate::err;
use crate::error::Context;
use std::collections::BTreeMap;
use std::path::Path;

use xin_sandbox::{Input, Ref};
use xin_store::{HashKind, Id, Pass, Producer, Store, Value};

use crate::Res;
use crate::log::{Target, find, utc};

pub fn accessed(store: &Store, results: &Path, what: &str, show_paths: bool) -> Res<bool> {
    let ih = match find(store, results, what, None)? {
        Target::Job(ih) => ih,
        Target::Nix { .. } => {
            return Err(err!(
                "{what} is a nix node: Nix built it, not xin, so no run of it was traced"
            ));
        }
        Target::Hosts(_) => {
            return Err(err!(
                "{what} is a fork host: it runs its jobs' prelude, which is not traced"
            ));
        }
        Target::Object(oh) | Target::Ingested { oh, .. } => store
            .producers(&oh)
            .pass()?
            .into_iter()
            .find_map(|p| match p {
                Producer::Job(ih) => Some(ih),
                Producer::Ingest { .. } => None,
            })
            .with_context(|| format!("oh_{}: no job produced it", short(&oh)))?,
    };
    // The latest successful traced run.
    let run = store
        .exec_records(&ih)
        .pass()?
        .into_iter()
        .filter_map(|(_, r)| match r {
            Value::Object(m) if m.get("status") == Some(&Value::str("ok")) => {
                match m.get("accessed") {
                    Some(Value::Object(a)) => Some((m.clone(), a.clone())),
                    _ => None,
                }
            }
            _ => None,
        })
        .max_by_key(|(m, _)| int(m.get("start_ms")));
    let Some((rec, acc)) = run else {
        eprintln!(
            "ih_{}: no traced run. Set \"trace\": true in the job's meta and build: a job that is \
             already built runs once more, traced.",
            short(&ih)
        );
        return Ok(false);
    };
    let job = xin_sandbox::stored_job(store, &ih).pass()?;
    let empty = BTreeMap::new();
    let objects = match acc.get("objects") {
        Some(Value::Object(o)) => o,
        _ => &empty,
    };

    let job_id = match rec.get("job_id") {
        Some(Value::Str(s)) => format!("{s} "),
        _ => String::new(),
    };
    println!(
        "traced run of {job_id}(ih_{}), {} UTC: {} calls traced ({})",
        short(&ih),
        utc(int(rec.get("start_ms"))),
        int(acc.get("calls")),
        match acc.get("method") {
            Some(Value::Str(s)) => s.as_str(),
            _ => "?",
        }
    );
    // Each declared input (list items and labels separately), then the base environment.
    let mut rows: Vec<(String, Ref)> = Vec::new();
    for (name, input) in &job.inputs {
        match input {
            Input::One(r) => rows.push((name.clone(), r.clone())),
            Input::List(v) => rows.extend(
                v.iter()
                    .enumerate()
                    .map(|(i, r)| (format!("{name}[{i}]"), r.clone())),
            ),
            Input::Labelled(m) => {
                rows.extend(m.iter().map(|(l, r)| (format!("{name}.{l}"), r.clone())))
            }
        }
    }
    rows.push(("(base)".into(), job.base.clone()));
    let width = rows.iter().map(|(n, _)| n.len()).max().unwrap_or(0).max(5);
    println!(
        "\n  {:width$}  {:>7}  {:>9}  ref",
        "input", "opened", "looked up"
    );
    let mut never = Vec::new();
    for (name, r) in &rows {
        let e = objects.get(&ref_key(r)).map(entry);
        let (opened, looked_up) = match &e {
            Some(e) => (e.opened.to_string(), e.looked_up.to_string()),
            None => ("-".to_owned(), "-".to_owned()),
        };
        println!(
            "  {name:width$}  {opened:>7}  {looked_up:>9}  {}",
            display(r)
        );
        match e {
            None if name != "(base)" => never.push(name.as_str()),
            Some(e) if show_paths => print_paths(&e),
            _ => {}
        }
    }
    // What was opened in the closure of the inputs, not in the inputs themselves.
    let declared: Vec<String> = rows.iter().map(|(_, r)| ref_key(r)).collect();
    let others: Vec<(&String, Entry)> = objects
        .iter()
        .filter(|(k, _)| !declared.contains(k))
        .map(|(k, v)| (k, entry(v)))
        .collect();
    if !others.is_empty() {
        let n: usize = others.iter().map(|(_, e)| e.opened).sum();
        println!(
            "\n  through the inputs' runtime dependencies: {} objects or Nix paths, {n} paths opened",
            others.len()
        );
        if show_paths {
            for (k, e) in &others {
                println!("  {}", display_key(k));
                print_paths(e);
            }
        }
    }
    if !never.is_empty() {
        println!(
            "\nnot used: {}\n  Nothing in {} was opened, executed or looked up. Dropping an unused input saves \
             reruns when it changes.",
            never.join(", "),
            if never.len() == 1 { "it" } else { "them" }
        );
    }
    Ok(true)
}

/// The key of a ref in `accessed.objects`.
fn ref_key(r: &Ref) -> String {
    match r {
        Ref::Object(id) => id.to_string(),
        Ref::Nix(p) => p.as_str().to_owned(),
    }
}

fn display(r: &Ref) -> String {
    display_key(&ref_key(r))
}

fn display_key(k: &str) -> String {
    match Id::parse_as(HashKind::Oh, k) {
        Ok(id) => format!("oh_{}", short(&id)),
        Err(_) => k.to_owned(),
    }
}

/// One entry of `accessed.objects`.
struct Entry {
    opened: usize,
    /// The opened paths kept (at most 1000).
    paths: Vec<String>,
    looked_up: usize,
}

fn entry(v: &Value) -> Entry {
    let Value::Object(m) = v else {
        return Entry {
            opened: 0,
            paths: vec![],
            looked_up: 0,
        };
    };
    let paths = match m.get("paths") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|p| {
                p.as_bytes()
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default()
            })
            .collect(),
        _ => vec![],
    };
    Entry {
        opened: int(m.get("opened")) as usize,
        paths,
        looked_up: int(m.get("looked_up")) as usize,
    }
}

fn print_paths(e: &Entry) {
    for p in &e.paths {
        println!("      {}", if p.is_empty() { "." } else { p });
    }
    if e.opened > e.paths.len() {
        println!("      … and {} more", e.opened - e.paths.len());
    }
}

fn int(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Int(i)) => *i,
        _ => 0,
    }
}

fn short(id: &Id) -> String {
    id.digest.to_hex()[..12].to_owned()
}
