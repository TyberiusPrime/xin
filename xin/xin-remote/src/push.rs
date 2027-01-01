//! Push (D-52): copy jobs' results into a server's store over ssh. `xin push` runs
//! `ssh <host> xin --store <path> store receive` and talks to it over the pipe; the server
//! (`xin serve`) then hands the new claims out, signed, like any other. Access control is
//! ssh's: whoever may write the store may push.
//!
//! What is copied is D-45's copy: the outputs' runtime closure (each object checked: it must
//! hash the same), every Nix path it references as a *copied* import (D-14, D-47: a pushed
//! result must be usable from that store alone), the recipe, an execution record
//! (`kind: copy`) and the claim. Only what the receiver lacks is sent.
//!
//! The protocol (version 1): messages are a 4-byte big-endian length and a JSON document
//! (`Value::pretty`); an object travels as its manifest in a message, followed by its
//! content stream (D-49) of exactly the manifest's size.
//! - → `{"v": 1, "xin-push": 1}` ← `{"v": 1, "store_id"}`
//! - → `{"have?": {"objects": [oh…], "nix": [path…]}}` ← `{"missing": {"objects", "nix"}}`
//! - → per missing Nix path `{"nix": <import record>, "layout"}` + content, read straight
//!   from `/nix/store` (or `"manifest"` instead of `"layout"` for a path the sender has as
//!   a copied import); the receiver checks it against the record's `nar_hash`
//! - → per missing object, references first: `{"object": oh, "manifest"}` + content
//! - → per job `{"claim": {"job", "ih", "outputs", "recipe", "record"}}`
//! - → `{"done": true}` ← `{"claims": {ih: "new" | "same" | "conflict"}}`
//!
//! The receiver answers `{"error": why}` and stops at the first problem.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use xin_store::{ClaimOutcome, Ih, Oh, Pass, Report, Store, Value, io_kind};

pub use crate::wire::PushError;
use crate::wire::{Result, Wanted, answer, dec, msg, offer, read_msg, write_msg};

/// A job's result to push.
#[derive(Clone, Debug)]
pub struct PushJob {
    pub job: String,
    pub ih: Ih,
    pub outputs: BTreeMap<String, Oh>,
}

/// What [`send`] did.
#[derive(Clone, Debug, Default)]
pub struct Pushed {
    /// The receiving store's `store_id`.
    pub store_id: String,
    pub objects: usize,
    /// Nix paths copied.
    pub nix: usize,
    /// Content bytes sent.
    pub bytes: u64,
    /// Per job: the claim's outcome there.
    pub claims: Vec<(String, String)>,
}

/// The `claim` message: a job's result, with the recipe (or `null`) and the execution record.
#[derive(Serialize, Deserialize)]
struct ClaimMsg {
    #[serde(default)]
    job: String,
    ih: Ih,
    outputs: BTreeMap<String, Oh>,
    #[serde(default = "null")]
    recipe: Value,
    #[serde(default = "null")]
    record: Value,
}

fn null() -> Value {
    Value::Null
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Push `jobs` from `project` to the receiver at the other end of `r`/`w`, which `to`
/// names for the log. Each job's outputs must be in `project` (real objects or glue).
/// Writes an execution record per job in `project` too.
pub fn send(
    project: &Store,
    jobs: &[PushJob],
    to: &str,
    mut r: impl Read,
    mut w: impl Write,
) -> Result<Pushed> {
    let result = send_inner(project, jobs, to, &mut r, &mut w);
    // A receiver that stopped mid-stream says why; a broken pipe on our side doesn't.
    match result {
        Err(e)
            if matches!(e.current_context(), PushError::Io(_))
                && io_kind(&e) == Some(io::ErrorKind::BrokenPipe) =>
        {
            match read_msg(&mut r) {
                Ok(Some(m)) => match m.get("error") {
                    Some(Value::Str(why)) => Err(e.change_context(PushError::Refused(why.clone()))),
                    _ => Err(e),
                },
                _ => Err(e),
            }
        }
        r => r,
    }
}

fn send_inner(
    project: &Store,
    jobs: &[PushJob],
    to: &str,
    r: &mut impl Read,
    w: &mut impl Write,
) -> Result<Pushed> {
    let start_ms = now_ms();
    let t0 = Instant::now();
    let mut done = Pushed::default();
    write_msg(
        w,
        &Value::object([("v", Value::Int(1)), ("xin-push", Value::Int(1))]),
    )
    .pass()?;
    w.flush().pass()?;
    done.store_id = match answer(r)?.get("store_id") {
        Some(Value::Str(s)) => s.clone(),
        _ => return Err(Report::new(PushError::Protocol("no store_id".into()))),
    };

    for j in jobs {
        if let Some(oh) = j.outputs.values().find(|oh| !project.available(oh)) {
            return Err(Report::new(PushError::Job {
                job: j.job.clone(),
                why: format!("its output {oh} is not here"),
            }));
        }
    }
    let objects = project
        .closure(jobs.iter().flat_map(|j| j.outputs.values().copied()))
        .pass()?;
    let mut nix = BTreeSet::new();
    for oh in &objects {
        nix.extend(project.nix_refs(oh).pass()?);
    }
    let nix = project.nix_closure(nix).pass()?;
    let sent = offer(project, &objects, &nix, r, w)?;
    done.objects = sent.objects;
    done.nix = sent.nix;
    done.bytes = sent.bytes;

    let ms = |d: u128| Value::Int(d.min(xin_store::canon::MAX_SAFE_INT as u128) as i64);
    let mut records = Vec::new();
    for j in jobs {
        let outputs = Value::object(j.outputs.iter().map(|(k, v)| (k.clone(), Value::id(*v))));
        let record = Value::object([
            ("v", Value::Int(1)),
            ("ih", Value::id(j.ih)),
            ("kind", Value::str("copy")),
            ("job_id", Value::str(&j.job)),
            ("from", Value::Null),
            ("to", Value::str(to)),
            ("to_store_id", Value::str(&done.store_id)),
            ("objects", Value::Int(done.objects as i64)),
            ("start_ms", Value::Int(start_ms)),
            ("wall_ms", ms(t0.elapsed().as_millis())),
            ("status", Value::str("ok")),
            ("detail", Value::Null),
            ("xin", Value::str(env!("CARGO_PKG_VERSION"))),
            ("outputs", outputs.clone()),
        ]);
        let recipe = project.recipe(&j.ih).pass()?.unwrap_or(Value::Null);
        let claim = ClaimMsg {
            job: j.job.clone(),
            ih: j.ih,
            outputs: j.outputs.clone(),
            recipe,
            record: record.clone(),
        };
        write_msg(w, &msg("claim", &claim)?).pass()?;
        records.push(record);
    }
    write_msg(w, &Value::object([("done", Value::Bool(true))])).pass()?;
    w.flush().pass()?;
    let end = answer(r)?;
    let Some(Value::Object(claims)) = end.get("claims") else {
        return Err(Report::new(PushError::Protocol("expected `claims`".into())));
    };
    for (j, record) in jobs.iter().zip(&records) {
        let outcome = match claims.get(&j.ih.to_string()) {
            Some(Value::Str(s)) => s.clone(),
            _ => {
                return Err(Report::new(PushError::Protocol(format!(
                    "no claim outcome for {}",
                    j.ih
                ))));
            }
        };
        project.put_exec_record(&j.ih, record).pass()?;
        done.claims.push((j.job.clone(), outcome));
    }
    Ok(done)
}

/// Serve one push into `store` (`xin store receive`): answer on `w`, read from `r`. A
/// problem is also told to the sender before it is returned.
pub fn receive(store: &Store, mut r: impl Read, mut w: impl Write) -> Result<()> {
    let result = receive_inner(store, &mut r, &mut w);
    if let Err(e) = &result {
        let _ = write_msg(
            &mut w,
            &Value::object([("error", Value::str(e.to_string()))]),
        );
        let _ = w.flush();
    }
    result
}

fn receive_inner(store: &Store, r: &mut impl Read, w: &mut impl Write) -> Result<()> {
    let next = |r: &mut _| {
        read_msg(r)?.ok_or_else(|| Report::new(PushError::Protocol("the sender hung up".into())))
    };
    let hello = next(r)?;
    if hello.get("xin-push") != Some(&Value::Int(1)) {
        return Err(Report::new(PushError::Protocol(
            "not a version 1 push".into(),
        )));
    }
    write_msg(
        w,
        &Value::object([
            ("v", Value::Int(1)),
            ("store_id", Value::str(&store.header().store_id)),
        ]),
    )
    .pass()?;
    w.flush().pass()?;

    let have = next(r)?;
    let Some(have) = have.get("have?") else {
        return Err(Report::new(PushError::Protocol("expected `have?`".into())));
    };
    let wanted = Wanted::answer(store, have, w)?;

    let mut claims = BTreeMap::new();
    loop {
        let m = next(r)?;
        if m.contains_key("done") {
            break;
        }
        if wanted.take(store, &m, r)?.is_some() {
            continue;
        }
        if let Some(c) = m.get("claim") {
            let ClaimMsg {
                ih,
                outputs,
                recipe,
                record,
                ..
            } = dec(c)?;
            for oh in outputs.values() {
                if !store.available(oh) {
                    return Err(Report::new(PushError::Protocol(format!(
                        "claim of {ih}: output {oh} is not here"
                    ))));
                }
            }
            if recipe != Value::Null && store.put_recipe(&recipe).pass()? != ih {
                return Err(Report::new(PushError::Protocol(format!(
                    "the recipe sent for {ih} hashes differently"
                ))));
            }
            let record = match &record {
                Value::Object(_) => Some(store.put_exec_record(&ih, &record).pass()?),
                _ => None,
            };
            let outcome = match store.claim(&ih, &outputs, record.as_deref()).pass()? {
                ClaimOutcome::New => "new",
                ClaimOutcome::Same => "same",
                ClaimOutcome::Conflict { .. } => "conflict",
            };
            claims.insert(ih.to_string(), Value::str(outcome));
        } else {
            return Err(Report::new(PushError::Protocol(format!(
                "unknown message with {:?}",
                m.keys().collect::<Vec<_>>()
            ))));
        }
    }
    write_msg(w, &Value::object([("claims", Value::Object(claims))])).pass()?;
    w.flush().pass()?;
    Ok(())
}
