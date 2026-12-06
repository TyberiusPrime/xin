//! The graph layer (D-36): the JSON graph format, evaluating a graph against a store
//! (ingest and resolve the leaves, then build what isn't realised yet), and the
//! result view.

pub mod eval;
pub mod format;
pub mod locations;
pub mod results;
pub mod snapshot;

pub use eval::{Context, EvalError, Evaluation, Status, evaluate};
pub use format::{BuildNode, FormatError, Graph, InputExpr, Node, RefExpr, Resources, StoreDecl, parse, topo_order};
