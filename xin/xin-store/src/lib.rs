//! xin store primitives: typed hash ids, the canonical record encoding, object
//! hashing, sealing and the on-disk store. The normative description is
//! `docs/design.md`; the golden vectors in `tests/vectors/` freeze the hashing rules.

pub mod archive;
pub mod canon;
pub mod codec;
pub mod gc;
pub mod hash;
pub mod history;
pub mod history_prune;
pub mod ingest;
pub mod keep;
pub mod lock;
pub mod nar;
pub mod nix;
pub mod place;
pub mod prune;
pub mod reference;
pub mod report;
pub mod seal;
pub mod shared;
pub mod source_check;
pub mod store;
pub mod tree;
pub mod walk;

/// What xin says it is to servers it downloads from (curl, git, remotes): its name and
/// version, nothing about the user or the machine.
pub const USER_AGENT: &str = concat!("xin/", env!("CARGO_PKG_VERSION"));

pub use canon::{CanonError, Value};
pub use codec::{CanonBytes, from_slice, from_value, to_value};
pub use gc::{
    GcLock, GcOptions, GcReport, Keep, Policy, Retention, RootStatus, Snapshots, SweepReport,
};
pub use hash::{Blob, Digest, HashKind, Id, IdError, Ih, Lock, Log, Oh, Snap, TypedId};
pub use history::{HistoryEntry, Worktree};
pub use history_prune::{PruneMarker, PruneOptions, PruneReport};
pub use ingest::Ingested;
pub use keep::PinsUsed;
pub use lock::{LockEntry, LockError, LockFile};
pub use nix::{ImportMode, NixArchive, NixImport, NixPath};
pub use place::{
    Content, Opts, place_atomically_first_wins, place_atomically_overwrite, sibling_tmp,
};
pub use prune::Pruned;
pub use reference::{RefChanged, Referenced};
pub use report::{AsContext, Pass, Passed, Report, io_kind, passed, passed_as};
pub use seal::{Capture, Forbidden, MAX_CAPTURES, NORMALIZED_MTIME, ReadPolicy, ScanSpec};
pub use shared::{AttachedHit, Attachment, ProjectRoot, open_attached, open_attached_unleased};
pub use source_check::{SourceChecked, SourceKind, source_identity, source_ih};
pub use store::{
    ClaimOutcome, Committed, InitOptions, Partial, Producer, Realisation, Stage, Store, StoreError,
};
pub use tree::{Node, TreeError, hash_path};
