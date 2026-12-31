//! A job's sandbox as a directory (D-211): its root file system, for a virtual machine to run
//! the job in, and a script that has Rewind VM (rewindvm.dev) look for what its result depends
//! on. Nothing runs here: it needs neither bubblewrap nor cgroups.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use fs_err as fs;
use xin_store::report::Report;
use xin_store::{Ih, Pass, Store};

use crate::bwrap::{Mount, SandboxSpec};
use crate::cgroup::Limits;
use crate::exec::{ExecError, Result, prepare, stored_job};

/// The root file system, in the image's directory.
pub const ROOT: &str = "root";
/// The script that runs the job in Rewind VM.
pub const CHECK: &str = "rewind-check";
/// The program that compares two runs' outputs, for [`CHECK`].
pub const SAME_OUTPUTS: &str = "same-outputs";

/// Write the sandbox of the job behind `ih` to the new directory `dir`, for a machine that shows
/// the job `cpus` CPUs: its inputs are copies, its outputs empty.
pub fn image(store: &Store, ih: &Ih, dir: &Path, cpus: usize) -> Result<()> {
    let job = stored_job(store, ih)?;
    if job.net {
        return Err(Report::new(ExecError::Invalid(
            "a netbuild needs the network, which the machine doesn't have".into(),
        )));
    }
    // The nonce is in the job's paths: always the same, so that every image of a job is too.
    let nonce = &ih.digest.to_hex()[..16];
    let limits = Limits {
        cpus: (0..cpus).collect(),
        ..Limits::default()
    };
    // Of an output only the place is used.
    let outputs = job.outputs.iter().map(|n| (n.clone(), "".into())).collect();
    let argv = job.argv.iter().map(|a| OsStr::from_bytes(a).to_owned());
    let prep = prepare(store, &job, nonce, outputs, &limits, argv.collect(), false)?;
    let check = check_script(&prep.spec, cpus)?;

    fs::create_dir(dir).pass()?;
    let root = dir.join(ROOT);
    fs::create_dir_all(root.join("homeless")).pass()?;
    for m in prep.spec.mounts() {
        let (Mount::Ro(_, at) | Mount::Rw(_, at) | Mount::Symlink(_, at)) = &m;
        let to = root.join(at.trim_start_matches('/'));
        fs::create_dir_all(to.parent().expect("below the root")).pass()?;
        match m {
            // As a bind mount does, follow a link at the top (but none below).
            Mount::Ro(host, _) => copy(&fs::canonicalize(host).pass()?, &to)?,
            Mount::Rw(..) => fs::create_dir_all(&to).pass()?,
            Mount::Symlink(target, _) => fs_err::os::unix::fs::symlink(target, &to).pass()?,
        }
    }
    for (name, text) in [
        (CHECK, check.as_str()),
        (SAME_OUTPUTS, include_str!("same_outputs.py")),
    ] {
        let p = dir.join(name);
        fs::write(&p, text).pass()?;
        fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).pass()?;
    }
    Ok(())
}

/// Copy a tree as it is, but for its directories: writable, so that they can be deleted.
fn copy(from: &Path, to: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(from).pass()?;
    if meta.is_symlink() {
        fs_err::os::unix::fs::symlink(fs::read_link(from).pass()?, to).pass()?;
    } else if meta.is_dir() {
        fs::create_dir(to).pass()?;
        for e in fs::read_dir(from).pass()? {
            let e = e.pass()?;
            copy(&e.path(), &to.join(e.file_name()))?;
        }
        let mode = meta.permissions().mode() | 0o700;
        fs::set_permissions(to, std::fs::Permissions::from_mode(mode)).pass()?;
    } else {
        fs::copy(from, to).pass()?;
    }
    Ok(())
}

/// The script around `rewind check`: the job's command, environment and directory, and the
/// comparison of its outputs, which `rewind check` leaves out for a root file system.
fn check_script(spec: &SandboxSpec, cpus: usize) -> Result<String> {
    let text = |x: &OsStr| -> Result<String> {
        let x = x.to_str().ok_or_else(|| {
            Report::new(ExecError::Invalid(format!(
                "{} is not UTF-8, which Rewind VM needs",
                x.display()
            )))
        })?;
        Ok(format!("'{}'", x.replace('\'', "'\\''")))
    };
    let mut s = format!(
        "#!/bin/sh\n\
         # Runs this job in Rewind VM under many thread schedules, and compares its outputs.\n\
         # Arguments are passed on to `rewind check`, e.g. --dirents 4 --seeds 4 --mem 8192.\n\
         here=$(cd \"$(dirname \"$0\")\" && pwd) || exit\n\
         XIN_OUTPUTS='{}/o/_out'\n\
         export XIN_OUTPUTS\n\
         exec rewind check --root \"$here/{ROOT}\" --cores {cpus} \\\n  \
         --property same-outcome --property \"script=$here/{SAME_OUTPUTS}\" \\\n  \
         --cwd {} \\\n",
        spec.root(),
        text(OsStr::new(&spec.cwd()))?,
    );
    for (k, v) in spec.environment() {
        let mut kv = k;
        kv.push("=");
        kv.push(v);
        s += &format!("  --env {} \\\n", text(&kv)?);
    }
    s += "  \"$@\" --";
    for a in &spec.argv {
        s += " ";
        s += &text(a)?;
    }
    s.push('\n');
    Ok(s)
}
