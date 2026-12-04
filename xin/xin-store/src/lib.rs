//! xin store primitives: typed hash ids, the canonical record encoding and object
//! hashing. The normative description is `docs/design.md` (D-7, D-24, D-25); the
//! golden vectors in `tests/vectors/` freeze it.

pub mod canon;
pub mod hash;
pub mod tree;

pub use canon::{CanonError, Value};
pub use hash::{Digest, HashKind, Id, IdError};
pub use tree::{Node, TreeError, hash_path};
