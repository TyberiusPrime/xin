//! The graph layer (D-36): the JSON graph format, evaluating a graph against a store
//! (ingest and resolve the leaves, then build what isn't realised yet), and the
//! result views (D-60).

pub mod eval;
pub mod format;
pub mod glob;
pub mod locations;
pub mod results;
pub mod sched;
pub mod snapshot;

pub use eval::{Context, EvalError, Evaluation, Status, evaluate, evaluate_with};
pub use sched::Budget;
pub use format::{BuildNode, Cpus, Export, FormatError, Graph, InputExpr, Leaf, Node, RefExpr, RemoteDecl, Resources, StoreDecl, Target, parse, topo_order};
