//! Fetches through the `xin` binary: what `xin build` says about them.
//!
//! Offline (a local git repository), but needs `git` on the host, and the sandbox as
//! `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not available.

mod common;

use std::process::Command;

use common::{text, xin};
use fs_err as fs;

fn git(dir: &std::path::Path, args: &[&str]) {
    let st = Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

/// D-111: a git fetch without a commit says, when it is pinned, what it was pinned to and how to
/// move on; later builds say nothing more.
#[test]
fn a_git_fetch_without_a_commit_says_what_it_pinned() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("a.txt"), "A").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "one"]);
    for (rev, what) in [
        ("", "the default branch's head now"),
        (r#", "rev": "main""#, "what main names now"),
    ] {
        let dir = tmp
            .path()
            .join(if rev.is_empty() { "none" } else { "main" });
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("xin.json"),
            format!(r#"{{"xin": 1, "nodes": {{"src/lib": {{"kind": "fetch", "drv": {{"git": "file://{}"{rev}}}}}}}}}"#, repo.display()),
        )
        .unwrap();
        let o = xin(&dir, &["build"]);
        let out = text(&o);
        assert!(o.status.success(), "{out}");
        let want = "\n          git without a commit: pinned to ";
        let at = out.find(want).unwrap_or_else(|| panic!("{out}"));
        let line = out[at + 1..].lines().next().unwrap();
        assert!(
            line.contains(&format!(
                ", {what}; \"xin lock update 'src/lib'\" takes the newest"
            )),
            "{line}"
        );
        let again = text(&xin(&dir, &["build"]));
        assert!(!again.contains("git without a commit"), "{again}");
    }
}
