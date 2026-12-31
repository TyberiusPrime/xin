//! The build sandbox (design doc D-29, D-31, D-32): bubblewrap for isolation, cgroup v2
//! for resource limits and accounting, and the executors: `build` jobs run in the
//! sandbox and commit their outputs to a store; `nix` nodes (D-35) are resolved by Nix
//! and imported; `fetch` nodes (D-39) download URLs and git checkouts.

pub mod bwrap;
pub mod cgroup;
pub mod cpu;
pub mod deadlock;
pub mod exec;
pub mod externs;
pub mod fetch;
pub mod fork;
pub mod holes;
pub mod host;
pub mod nix;
pub mod place;
pub mod secrets;
pub mod trace;

pub use cgroup::{CoresMethod, Limits, Supervisor, Usage};
pub use exec::{
    Arg, ArgPart, BuildJob, Failure, ForkHint, Hints, Input, JobKind, Outcome, Ref, Status,
    enter_built, enter_failed, ingest_busybox, run_build, run_build_into, split_script, stored_job,
};
pub use fetch::{
    Download, FetchError, FetchSpec, Fetched, Http, Unpack, fetch, fetch_from, url_host,
};
pub use holes::{Holes, HostPath, Info, Opened};
pub use nix::{
    ExprInput, ExprSpec, How, NixError, NixSpec, Resolved, Select, resolve, resolve_expr,
};
