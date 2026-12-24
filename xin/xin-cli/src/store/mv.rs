//! `xin store mv` (D-168): move a store, then repair what pointed at its old place, as far as
//! it is this user's on this host; list the rest, with what to run there.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use fs_err as fs;
use xin_store::{Content, Moved, Opts, Pass, Store, place_atomically_overwrite, sibling_tmp};

use crate::context::{Ctx, project_of};
use crate::error::Wrap;
use crate::{Res, err, interrupt};

/// `xin store mv [FROM] TO`.
pub(crate) fn mv(cx: &Ctx, paths: &[PathBuf]) -> Res<ExitCode> {
    let (from, to) = match paths {
        [to] => (cx.store_path.clone(), to.clone()),
        [from, to] => (from.clone(), to.clone()),
        _ => {
            return Err(err!(
                "give the new path (and, first, the store's, else --store)"
            ));
        }
    };
    let link = fs::symlink_metadata(&from).is_ok_and(|m| m.file_type().is_symlink());
    let project = project_of(&from);
    let mut store = Ctx::new(Some(from.clone())).open()?;
    let old = fs::canonicalize(store.root()).pass()?;
    let id = store.header().store_id.clone();
    let roots = store.project_roots().pass()?;
    let clones = store.worktrees().pass()?;

    // Back to where its link is (the project store from another disk into `.xin/store`): the
    // link makes room for it, and comes back if the move fails.
    let onto_link = link && std::path::absolute(&to).ok() == std::path::absolute(&from).ok();
    if onto_link {
        drop(store);
        store = Store::open(&old, Some(&id)).pass()?;
        fs::remove_file(&from).pass()?;
    }
    interrupt::install();
    let moved = store.relocate(&to, &interrupt::interrupted);
    let moved = match moved {
        Ok(m) => m,
        Err(e) => {
            if onto_link {
                fs_err::os::unix::fs::symlink(&old, &from).pass()?;
            }
            return Err(e).pass();
        }
    };
    let new = fs::canonicalize(&to).pass()?;
    match moved {
        Moved::Renamed => println!(
            "moved store {id} from {} to {}",
            old.display(),
            new.display()
        ),
        Moved::Copied { files, bytes } => println!(
            "moved store {id} from {} to {} (another filesystem: copied {files} file(s), {}, then removed the original)",
            old.display(),
            new.display(),
            crate::format::human(bytes)
        ),
    }

    // The path it was opened by leads to it again: its link, or the project's `.xin/store`.
    if (link || project.is_some()) && !onto_link {
        place_atomically_overwrite(
            &sibling_tmp(&from),
            &from,
            Content::Symlink(&new),
            Opts::default(),
        )
        .pass()?;
        println!("{} is a link to it now", from.display());
    }
    let opened = if project.is_some() || onto_link {
        from.clone()
    } else {
        new.clone()
    };
    let moved = Store::open(&opened, Some(&id)).pass()?;
    let n = xin_sandbox::nix::reregister_roots(&moved).pass()?.len();
    if n > 0 {
        println!("re-registered {n} Nix GC root(s)");
    }

    let mut todo = Vec::new();
    if let Some(root) = &project {
        drop(moved);
        repair_project(root, &mut todo);
        // Clones (`xin snapshot clone`) lead to the project's store too.
        for wt in clones {
            let Some(r) = wt.root.filter(|r| r != root) else {
                continue;
            };
            repair_clone(&r, &old, &new, &mut todo);
        }
    } else {
        // A shared store: the projects that use it, as its project roots name them.
        let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let uid = i64::from(unsafe { libc::getuid() });
        for r in roots {
            let path = PathBuf::from(String::from_utf8_lossy(&r.path).into_owned());
            let fix = format!(
                "change the path of this store in its xin.project.store(…) to {}, then run `xin store attach` there",
                new.display()
            );
            if r.host != host.trim() || r.uid != uid {
                todo.push(format!(
                    "{} (uid {} on {}): {fix}",
                    path.display(),
                    r.uid,
                    r.host
                ));
                continue;
            }
            match repair_user(&path, &r.project, &moved) {
                Ok((glue, views)) => {
                    println!(
                        "{}: pointed {glue} link(s) into the store and {views} result link(s) at its new place",
                        path.display()
                    );
                    todo.push(format!(
                        "{}: change the path of this store in its xin.project.store(…) to {}",
                        path.display(),
                        new.display()
                    ));
                }
                Err(e) => todo.push(format!("{} (not repaired: {e}): {fix}", path.display())),
            }
        }
    }
    if !todo.is_empty() {
        println!("still to do:");
        for t in &todo {
            println!("  {t}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `xin store attach` in the project at `root`, after its store moved. Without a graph (`xin.json`
/// is generated, and ignored by git) its other stores aren't known, but they didn't move: only
/// its result links are to repair.
fn repair_project(root: &Path, todo: &mut Vec<String>) {
    let cx = Ctx::new(Some(root.join(".xin/store")));
    let (repaired, again) = if root.join("xin.json").exists() {
        (super::attach(&cx), "")
    } else {
        let links = cx
            .open()
            .and_then(|s| super::repair_result_links(root, &s, &[&s]));
        (links, "`xin build`, then ")
    };
    if let Err(e) = repaired {
        todo.push(format!(
            "{}: repairing its links failed ({e}): once that is fixed, run {again}`xin store attach` there",
            root.display()
        ));
    }
}

/// A clone whose `.xin/store` led to the store's old place: lead it to the new one (relative,
/// as `xin snapshot clone` makes it) and repair the clone, if the link is ours.
fn repair_clone(root: &Path, old: &Path, new: &Path, todo: &mut Vec<String>) {
    let link = root.join(".xin/store");
    let Ok(m) = fs::symlink_metadata(&link) else {
        return; // the clone is gone
    };
    let Ok(target) = fs::read_link(&link) else {
        return;
    };
    let led = xin_store::lexical(&root.join(".xin").join(&target));
    if led != old || fs::metadata(&link).is_ok() {
        return; // it leads elsewhere, or still to a store
    }
    if m.uid() != unsafe { libc::getuid() } {
        todo.push(format!(
            "{}: a clone of the project: `ln -sfn {} {}`, then `xin store attach` there",
            root.display(),
            new.display(),
            link.display()
        ));
        return;
    }
    let rel = xin_graph::results::relative_to(new, &root.join(".xin"));
    let r = place_atomically_overwrite(
        &sibling_tmp(&link),
        &link,
        Content::Symlink(&rel),
        Opts::default(),
    );
    match r {
        Ok(()) => {
            println!(
                "{}: the clone's store link leads to the new place",
                root.display()
            );
            repair_project(root, todo);
        }
        Err(e) => todo.push(format!(
            "{}: could not repoint its store link: {e}",
            root.display()
        )),
    }
}

/// In another project of this user, which uses the moved shared store: point its links into the
/// store (glue stubs) and its result links at the new place. Returns how many of each.
fn repair_user(root: &Path, id: &str, moved: &Store) -> Res<(usize, usize)> {
    let ps = Store::open(&root.join(".xin/store"), None).pass()?;
    if ps.root_id() != id {
        return Err(err!(
            "its store is another project's now ({})",
            ps.root_id()
        ));
    }
    let glue = ps.repoint_glue(moved).pass()?;
    let references: Vec<_> = ps.references().pass()?.into_values().collect();
    let r = xin_graph::results::repair_views(root, &[&ps, moved], &references)
        .wrap(|e| format!("repairing the result links: {e}"))?;
    Ok((glue, r.fixed))
}
