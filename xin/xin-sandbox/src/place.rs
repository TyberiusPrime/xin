//! Copying a job's result between a project's stores (D-45): "up" from the project store
//! into one of its other stores, "down" back into the project store, or across. It copies
//! the outputs with their runtime closure (D-10), imports the Nix paths they reference,
//! copies the recipe and claims the realisation at the destination. Every copy is logged
//! with an execution record (`kind: copy`) in the project store and at the destination,
//! like builds and fetches.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use jiff::Timestamp;

use serde::Serialize;
use xin_store::{ClaimOutcome, Id, NixPath, Pass, Passed, Report, Store, Value, to_value};

use crate::nix::NixError;

#[derive(Debug, thiserror::Error)]
pub enum PlaceError {
    #[error(transparent)]
    Store(#[from] Passed<xin_store::StoreError>),
    #[error("importing Nix paths into {store}: {source}")]
    Nix {
        store: String,
        source: Passed<NixError>,
    },
    #[error("{0}")]
    Invalid(String),
}

type Result<T, E = Report<PlaceError>> = std::result::Result<T, E>;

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
    let start = Timestamp::now();
    let t0 = Instant::now();
    let outs: Vec<Id> = outputs.values().copied().collect();
    for oh in &outs {
        if !project.available(oh) {
            return Err(Report::new(PlaceError::Invalid(format!(
                "{oh} is not available in the project store"
            ))));
        }
    }
    // The Nix paths the outputs' closure references need a GC root at the destination.
    let mut nix: BTreeSet<NixPath> = BTreeSet::new();
    for oh in project.closure(outs.iter().copied()).pass()? {
        nix.extend(project.nix_refs(&oh).pass()?);
    }
    let unrooted: Vec<NixPath> = nix
        .into_iter()
        .filter(|p| !to.root().join("roots/nix").join(p.basename()).exists())
        .collect();
    if !unrooted.is_empty() {
        crate::nix::import_rooted(to, &unrooted).map_err(|e| {
            let nix = PlaceError::Nix {
                store: to.root().display().to_string(),
                source: Passed::new(e.to_string()),
            };
            e.change_context(nix)
        })?;
    }
    let objects = to.copy_closure_from(project, outs.iter().copied()).pass()?;
    if let Some(recipe) = project.recipe(ih).pass()? {
        to.put_recipe(&recipe).pass()?;
    }
    let rec = copy_record(
        ih,
        job_id,
        from,
        to_name,
        &to.header().store_id,
        objects,
        start,
        t0.elapsed().as_millis(),
        outputs,
    );
    let record = project.put_exec_record(ih, &rec).pass()?;
    let at_dest = if to.header().store_id == project.header().store_id {
        record.clone()
    } else {
        to.put_exec_record(ih, &rec).pass()?
    };
    let claim = to.claim(ih, outputs, Some(&at_dest)).pass()?;
    Ok(Copied {
        objects,
        claim,
        record,
    })
}

#[allow(clippy::too_many_arguments)]
fn copy_record(
    ih: &Id,
    job_id: Option<&str>,
    from: Option<&str>,
    to_name: Option<&str>,
    to_store_id: &str,
    objects: usize,
    start: Timestamp,
    wall_ms: u128,
    outputs: &BTreeMap<String, Id>,
) -> Value {
    #[derive(Serialize)]
    struct Record<'a> {
        v: u32,
        ih: &'a Id,
        kind: &'a str,
        job_id: Option<&'a str>,
        from: Option<&'a str>,
        to: Option<&'a str>,
        to_store_id: &'a str,
        objects: i64,
        start_ms: i64,
        wall_ms: i64,
        status: &'a str,
        detail: Option<&'a str>,
        xin: &'a str,
        outputs: &'a BTreeMap<String, Id>,
    }
    to_value(&Record {
        v: 1,
        ih,
        kind: "copy",
        job_id,
        from,
        to: to_name,
        to_store_id,
        objects: objects as i64,
        start_ms: start.as_millisecond(),
        wall_ms: wall_ms.min(xin_store::canon::MAX_SAFE_INT as u128) as i64,
        status: "ok",
        detail: None,
        xin: env!("CARGO_PKG_VERSION"),
        outputs,
    })
    .expect("a record is plain data")
}
