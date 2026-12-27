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

#[cfg(test)]
mod tests {
    use std::io::ErrorKind::PermissionDenied;

    use fs_err as fs;

    #[test]
    fn a_fenced_thread_reads_and_does_not_write() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("old");
        fs::write(&old, "x").unwrap();
        // Only that thread: the fence can't be taken down.
        let fenced = std::thread::scope(|s| {
            s.spawn(|| {
                if !super::no_writes() {
                    return false;
                }
                let denied = |r: std::io::Result<()>| r.unwrap_err().kind() == PermissionDenied;
                assert!(denied(fs::write(tmp.path().join("new"), "")));
                assert!(denied(fs::write(&old, "y")));
                assert!(denied(fs::remove_file(&old)));
                assert!(denied(fs::rename(&old, tmp.path().join("moved"))));
                assert!(denied(fs::create_dir(tmp.path().join("dir"))));
                assert_eq!(fs::read_to_string(&old).unwrap(), "x");
                fs::write("/dev/null", "x").unwrap();
                // So is what it starts.
                let sh = std::process::Command::new("sh")
                    .args(["-c", "echo y 2>/dev/null > \"$0\""])
                    .arg(&old)
                    .stderr(std::process::Stdio::null())
                    .status()
                    .unwrap();
                assert!(!sh.success());
                true
            })
            .join()
            .unwrap()
        });
        // Where the kernel has Landlock, it holds. (LANDLOCK_CREATE_RULESET_VERSION is 1.)
        // SAFETY: with this flag, landlock_create_ruleset(2) only gives its version.
        let version = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<libc::c_void>(),
                0usize,
                1u32,
            )
        };
        assert_eq!(fenced, version > 0, "Landlock version {version}");
        assert_eq!(fs::read_to_string(&old).unwrap(), "x");
        fs::write(tmp.path().join("new"), "").unwrap();
    }
}
