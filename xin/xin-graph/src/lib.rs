//! The graph layer (D-36): the JSON graph format, evaluating a graph against a store
//! (ingest and resolve the leaves, then build what isn't realised yet), and the
//! result views (D-60).

pub mod adopt;
pub mod eval;
pub mod format;
pub mod glob;
pub mod hosts;
pub mod locations;
pub mod results;
pub mod sched;
pub mod sim;
pub mod snapshot;
pub mod speed;
pub mod worker;
pub mod world;

/// `s` as one shell word, single-quoted (a `'` inside as `'\''`), for a command in a hint
/// that is meant to be pasted (D-78).
pub fn shell_word(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub use eval::{
    Check, CheckJob, Context, EvalError, Evaluation, Load, Plan, Planned, Source, Status, Task,
    evaluate, evaluate_with,
};
pub use format::{
    BuildNode, Cpus, Export, Exported, FormatError, Graph, InputExpr, Leaf, Needs, Node, RefExpr,
    RemoteDecl, Resources, StoreDecl, Target, parse, topo_order,
};
pub use sched::Budget;
pub use world::{Builder, RemoteTier};

#[cfg(test)]
mod tests {
    #[test]
    fn shell_word() {
        assert_eq!(super::shell_word("align/s1"), "'align/s1'");
        assert_eq!(super::shell_word("it's"), "'it'\\''s'");
    }
}
