//! Keeping a dry run (D-147) from writing, even through a bug: Landlock, which a process can
//! put on itself without privileges.

use landlock::{
    ABI, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetCreatedAttr,
    RulesetStatus, path_beneath_rules,
};

use crate::style;

/// Where a dry run may still write: `/dev/null` (a child's discarded output), and Nix's own
/// cache (`nix flake metadata` reads a local flake's source, D-147).
fn allowed() -> Vec<std::path::PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".cache")));
    std::iter::once("/dev/null".into())
        .chain(cache.map(|c| c.join("nix")))
        .filter(|p| p.exists())
        .collect()
}

/// From now on, this thread and the threads and processes it starts can't write files
/// (create, change, remove, rename), but for [`allowed`]. Whether that holds: on a kernel
/// without Landlock it doesn't, and the user hears so.
pub(crate) fn no_writes() -> bool {
    let abi = ABI::V6;
    // Writing, as Landlock sees it; device ioctls aren't writes.
    let write = AccessFs::from_write(abi) & !AccessFs::IoctlDev;
    let status = Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(write)
        .and_then(|r| r.create())
        .and_then(|r| r.add_rules(path_beneath_rules(allowed(), write)))
        .and_then(|r| r.restrict_self());
    let why = match status {
        Ok(s) if s.ruleset != RulesetStatus::NotEnforced => return true,
        Ok(_) => "this kernel has no Landlock".to_owned(),
        Err(e) => e.to_string(),
    };
    eprintln!(
        "xin: {} the dry run can't fence itself off from writing ({why}); it writes nothing all the same",
        style::warning()
    );
    false
}
