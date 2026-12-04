//! The build sandbox (design doc D-29, D-31, D-32): bubblewrap for isolation, cgroup v2
//! for resource limits and accounting, and the executor that runs a `build` job and
//! commits its outputs to a store.

pub mod bwrap;
pub mod cgroup;
pub mod exec;

pub use cgroup::{CoresMethod, Limits, Supervisor, Usage};
pub use exec::{BuildJob, Failure, Hints, Input, Outcome, Status, enter_failed, ingest_busybox, run_build};
