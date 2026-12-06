//! Copying a job's result between a project's stores (D-45): "up" from the project store
//! into one of its other stores, "down" back into the project store, or across. It copies
//! the outputs with their runtime closure (D-10), imports the Nix paths they reference,
//! copies the recipe and claims the realisation at the destination. Every copy is logged
//! with an execution record (`kind: copy`) in the project store and at the destination,
//! like builds and fetches.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use xin_store::{ClaimOutcome, Id, NixPath, Store, Value};

use crate::nix::NixError;

#[derive(Debug, thiserror::Error)]
pub enum PlaceError {
    #[error(transparent)]
    Store(#[from] xin_store::StoreError),
    #[error("importing Nix paths into {store}: {source}")]
    Nix { store: String, source: NixError },
    #[error("{0}")]
    Invalid(String),
}

type Result<T, E = PlaceError> = std::result::Result<T, E>;

/// What [`copy_result`] did.
#[derive(Debug)]
pub struct Copied {
    /// Objects copied (the outputs and what they reference, as far as missing there).
    pub objects: usize,
    pub claim: ClaimOutcome,
    /// The execution record in the project store (store-relative).
    pub record: String,
}

/// Copy the result of `ih` (`outputs`, as the project store `project` sees them: real
/// objects or glue stubs) into `to`, which is `project` itself or one of its other stores,
/// and claim it there. `from` and `to_name` name the stores for the log (`None`: the
/// project store). The project's own view is not changed here.
pub fn copy_result(
    project: &Store,
    to: &Store,
    ih: &Id,
    outputs: &BTreeMap<String, Id>,
    job_id: Option<&str>,
    from: Option<&str>,
    to_name: Option<&str>,
) -> Result<Copied> {
    let start = SystemTime::now();
    let t0 = Instant::now();
    let outs: Vec<Id> = outputs.values().copied().collect();
    for oh in &outs {
        if !project.available(oh) {
            return Err(PlaceError::Invalid(format!("{oh} is not available in the project store")));
        }
    }
    // The Nix paths the outputs' closure references need a GC root at the destination.
    let mut nix: BTreeSet<NixPath> = BTreeSet::new();
    for oh in project.closure(outs.iter().copied())? {
        nix.extend(project.nix_refs(&oh)?);
    }
    let unrooted: Vec<NixPath> =
        nix.into_iter().filter(|p| !to.root().join("roots/nix").join(p.basename()).exists()).collect();
    if !unrooted.is_empty() {
        crate::nix::import_rooted(to, &unrooted).map_err(|source| PlaceError::Nix {
            store: to.root().display().to_string(),
            source,
        })?;
    }
    let objects = to.copy_closure_from(project, outs.iter().copied())?;
    if let Some(recipe) = project.recipe(ih)? {
        to.put_recipe(&recipe)?;
    }
    let ms = |d: u128| Value::Int(d.min(xin_store::canon::MAX_SAFE_INT as u128) as i64);
    let name = |n: Option<&str>| n.map_or(Value::Null, Value::str);
    let rec = Value::object([
        ("v", Value::Int(1)),
        ("ih", Value::id(*ih)),
        ("kind", Value::str("copy")),
        ("job_id", name(job_id)),
        ("from", name(from)),
        ("to", name(to_name)),
        ("to_store_id", Value::str(&to.header().store_id)),
        ("objects", Value::Int(objects as i64)),
        ("start_ms", ms(start.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis()))),
        ("wall_ms", ms(t0.elapsed().as_millis())),
        ("status", Value::str("ok")),
        ("detail", Value::Null),
        ("xin", Value::str(env!("CARGO_PKG_VERSION"))),
        ("outputs", Value::object(outputs.iter().map(|(k, v)| (k.clone(), Value::id(*v))))),
    ]);
    let record = project.put_exec_record(ih, &rec)?;
    let at_dest = if to.header().store_id == project.header().store_id {
        record.clone()
    } else {
        to.put_exec_record(ih, &rec)?
    };
    let claim = to.claim(ih, outputs, Some(&at_dest))?;
    Ok(Copied { objects, claim, record })
}
