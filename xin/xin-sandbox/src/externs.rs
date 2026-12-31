//! Externs (D-208): a tool's own watcher in a build job's sandbox, in place of the job, while
//! `xin watch` runs. Its inputs are files that xin changes while it runs (the [`Mirror`]); its
//! outputs are plain directories. Nothing of it enters the store: no recipe, no realisation, no
//! execution record.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, PipeReader, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use fs_err as fs;
use xin_store::{Digest, NixPath, Oh, Pass, Stage, Store, io_kind};

use crate::bwrap;
use crate::cgroup::{JobCgroup, Limits, Supervisor};
use crate::cpu;
use crate::exec::{
    BuildJob, Input, Prepared, Ref, Result, SCRIPT_PREFIX, check_total, cores_env, dir_stage,
    io_ctx, prepare_mirrored, random_hex,
};

/// Objects larger than this aren't copied into the mirror: they are mounted as for a job, and a
/// change of one starts the extern again.
pub const MIRROR_MAX: u64 = 256 << 20;

/// How long an extern has to end after SIGTERM.
const GRACE: Duration = Duration::from_secs(2);

/// What an extern runs, and what it sees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    /// The job it stands for: base, environment, inputs, outputs. Its command is not run.
    pub job: BuildJob,
    /// The script it runs, as a job's (`meta.watch`).
    pub watch: String,
    pub memory_bytes: Option<u64>,
    pub pids: Option<u64>,
    /// What it is told in `$XIN_CORES`; it isn't pinned to any.
    pub cores: usize,
}

/// What of a [`Spec`] can't change while the extern runs: another shape starts it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shape {
    /// The spec, without what the mirrored inputs are and what an extern doesn't have.
    fixed: Spec,
    /// The inputs that are in the mirror.
    pub mirrored: BTreeSet<String>,
    /// What the mirrored objects refer to: mounted, as links in them lead there.
    beside: (BTreeSet<Oh>, BTreeSet<NixPath>),
}

/// Where the mirror has a reference of input `name`; `place`: its index or label, if it has
/// several. At the same depth as an object, so that links from one object into another lead to
/// the same place.
pub fn entry(name: &str, place: Option<&str>) -> String {
    match place {
        None => name.to_owned(),
        Some(p) => format!("{name}.{p}"),
    }
}

/// The path of a mirrored reference as the extern sees it, from its working directory.
pub(crate) fn sandbox_path(name: &str, place: Option<&str>, r: &Ref) -> OsString {
    let mut p = format!("../../{}/{}", bwrap::MIRROR, entry(name, place));
    if let Ref::Inside(_, sub) = r {
        p.push('/');
        p.push_str(sub);
    }
    p.into()
}

impl Spec {
    /// The mirrored references of `shape` as they are in this spec: each one's entry in the
    /// mirror, and the object it is (or is in).
    pub fn mirrored(&self, shape: &Shape) -> Vec<(String, Oh)> {
        self.job
            .inputs
            .iter()
            .filter(|(name, _)| shape.mirrored.contains(*name))
            .flat_map(|(name, input)| {
                input.places().into_iter().filter_map(|(place, r)| {
                    let oh = match r {
                        Ref::Object(oh) | Ref::Inside(oh, _) => *oh,
                        Ref::Nix(_) | Ref::InsideNix(..) => return None,
                    };
                    Some((entry(name, place.as_deref()), oh))
                })
            })
            .collect()
    }

    /// Its shape. An input is mirrored unless it is a tool on `PATH`, or something of it is a
    /// Nix path, a reference (D-62: used where it is) or larger than [`MIRROR_MAX`].
    pub fn shape(&self, store: &Store) -> Result<Shape> {
        let mut mirrored = BTreeSet::new();
        for (name, input) in &self.job.inputs {
            if !self.job.path.contains(name) && can_mirror(store, input)? {
                mirrored.insert(name.clone());
            }
        }
        let mut fixed = self.clone();
        fixed.job.argv.clear();
        fixed.job.salt.clear();
        let mut objects = BTreeSet::new();
        for name in &mirrored {
            let input = fixed.job.inputs.get_mut(name).expect("one of them");
            for r in refs_mut(input) {
                if let Ref::Object(oh) | Ref::Inside(oh, _) = r {
                    objects.insert(std::mem::replace(oh, Oh::new(Digest([0; 32]))));
                }
            }
        }
        let closure = store.closure(objects.iter().copied()).pass()?;
        let mut nix = BTreeSet::new();
        for oh in &closure {
            nix.extend(store.nix_refs(oh).pass()?);
        }
        let beside = closure.difference(&objects).copied().collect();
        Ok(Shape {
            fixed,
            mirrored,
            beside: (beside, nix),
        })
    }
}

fn refs_mut(input: &mut Input) -> Vec<&mut Ref> {
    match input {
        Input::One(r) => vec![r],
        Input::List(v) => v.iter_mut().collect(),
        Input::Labelled(m) => m.values_mut().collect(),
    }
}

fn can_mirror(store: &Store, input: &Input) -> Result<bool> {
    for r in input.refs() {
        let (Ref::Object(oh) | Ref::Inside(oh, _)) = r else {
            return Ok(false);
        };
        if store.is_reference(&oh) {
            return Ok(false);
        }
        let mut left = MIRROR_MAX;
        if !fits(&store.mount_source(&oh).pass()?, &mut left)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the files at `path` take no more than `left` bytes, which they are taken off.
fn fits(path: &Path, left: &mut u64) -> Result<bool> {
    let m = fs::symlink_metadata(path).pass()?;
    if m.is_dir() {
        for e in fs::read_dir(path).pass()? {
            if !fits(&e.pass()?.path(), left)? {
                return Ok(false);
            }
        }
    } else if m.is_file() {
        match left.checked_sub(m.len()) {
            Some(l) => *left = l,
            None => return Ok(false),
        }
    }
    Ok(true)
}

/// The inputs of an extern as files that change in place: tools watch files with inotify, by
/// inode, and lose a file that is replaced (measured for Typst, D-208).
#[derive(Debug)]
pub struct Mirror {
    stage: Stage,
}

impl Mirror {
    /// An empty one, in the store's `tmp/`; removed when dropped.
    pub fn new(store: &Store) -> Result<Mirror> {
        Ok(Mirror {
            stage: dir_stage(store)?,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.stage.payload()
    }

    /// Make `entry` what `from` is now: only what differs is touched. Whether anything did.
    pub fn sync(&self, entry: &str, from: &Path) -> Result<bool> {
        sync(from, &self.path().join(entry))
    }
}

fn sync(from: &Path, to: &Path) -> Result<bool> {
    let now = fs::symlink_metadata(from).pass()?;
    let before = match fs::symlink_metadata(to) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).pass()?,
    };
    if now.is_symlink() {
        let target = fs::read_link(from).pass()?;
        if before.as_ref().is_some_and(|m| m.is_symlink()) && fs::read_link(to).pass()? == target {
            return Ok(false);
        }
        clear(to, before.as_ref())?;
        fs_err::os::unix::fs::symlink(target, to).pass()?;
        return Ok(true);
    }
    if now.is_dir() {
        let mut changed = false;
        if !before.as_ref().is_some_and(|m| m.is_dir()) {
            clear(to, before.as_ref())?;
            fs::create_dir(to).pass()?;
            changed = true;
        }
        let mut names = BTreeSet::new();
        for e in fs::read_dir(from).pass()? {
            let name = e.pass()?.file_name();
            match sync(&from.join(&name), &to.join(&name)) {
                Ok(c) => changed |= c,
                // Gone since it was listed: an editor's file, there for a moment.
                Err(e) if io_kind(&e) == Some(io::ErrorKind::NotFound) => continue,
                Err(e) => return Err(e),
            }
            names.insert(name);
        }
        for e in fs::read_dir(to).pass()? {
            let e = e.pass()?;
            if !names.contains(&e.file_name()) {
                let meta = fs::symlink_metadata(e.path()).pass()?;
                clear(&e.path(), Some(&meta))?;
                changed = true;
            }
        }
        return Ok(changed);
    }
    if !now.is_file() {
        // A socket or a device: an ingest refuses it.
        return Ok(false);
    }
    let content = fs::read(from).pass()?;
    let mode = 0o644 | (now.permissions().mode() & 0o111);
    let mut changed = false;
    match before.filter(|m| m.is_file()) {
        Some(m) => {
            if m.len() != content.len() as u64 || fs::read(to).pass()? != content {
                overwrite(to, &content, m.len())?;
                changed = true;
            }
            if m.permissions().mode() & 0o777 == mode {
                return Ok(changed);
            }
        }
        None => {
            let there = fs::symlink_metadata(to).ok();
            clear(to, there.as_ref())?;
            fs::write(to, &content).pass()?;
        }
    }
    fs::set_permissions(to, std::fs::Permissions::from_mode(mode)).pass()?;
    Ok(true)
}

/// Write `content` over the file, then cut off what is left of the `before` bytes it had: a
/// reader never finds it empty, as it would after `O_TRUNC`.
fn overwrite(to: &Path, content: &[u8], before: u64) -> Result<()> {
    let mut f = fs::OpenOptions::new().write(true).open(to).pass()?;
    f.write_all(content).pass()?;
    if before > content.len() as u64 {
        f.set_len(content.len() as u64).pass()?;
    }
    Ok(())
}

/// Remove what is at `path` (`there`: what that is, if anything).
fn clear(path: &Path, there: Option<&std::fs::Metadata>) -> Result<()> {
    match there {
        None => Ok(()),
        Some(m) if m.is_dir() => fs::remove_dir_all(path).pass(),
        Some(_) => fs::remove_file(path).pass(),
    }?;
    Ok(())
}

/// A running extern. Dropping it doesn't end it: [`Extern::end`] does; it dies with the thread
/// that started it (bubblewrap's `--die-with-parent`).
#[derive(Debug)]
pub struct Extern {
    child: Child,
    cgroup: JobCgroup,
    /// `child` is the supervisor that shows it a CPU (D-210), and bubblewrap a child of that.
    supervised: bool,
    _sandbox: Prepared,
}

/// Start an extern of `shape` with the inputs in `mirror` and the `outputs` (name, host
/// directory); what it writes to stdout and stderr comes out of the pipe.
pub fn start(
    store: &Store,
    sup: &Supervisor,
    spec: &Spec,
    shape: &Shape,
    mirror: &Mirror,
    outputs: Vec<(String, PathBuf)>,
) -> Result<(Extern, PipeReader)> {
    spec.job.validate()?;
    let shown = spec.job.shown()?;
    let argv = SCRIPT_PREFIX
        .iter()
        .map(|a| a.to_vec())
        .chain([spec.watch.clone().into_bytes()])
        .map(OsString::from_vec)
        .collect();
    let mut limits = Limits {
        cpus: vec![],
        memory_bytes: spec.memory_bytes,
        pids: spec.pids,
    };
    let nonce = random_hex(8);
    let mut prep = prepare_mirrored(
        store,
        &spec.job,
        &nonce,
        outputs,
        &limits,
        argv,
        false,
        &shape.mirrored,
    )?;
    // First: the job's own variables win.
    prep.spec.env.splice(0..0, cores_env(spec.cores));
    prep.spec.mirror = Some(mirror.path());
    if let Some(shown) = shown {
        prep.show(store, shown)?;
        // The supervisor is one more process.
        limits.pids = limits.pids.map(|n| n + 1);
    }
    let cgroup = sup.job(&nonce, &limits).pass()?;
    let args = bwrap::args(&prep.spec);
    check_total(&args)?;
    let (reader, writer) = io::pipe().map_err(io_ctx("a pipe for an extern's output"))?;
    let mut cmd = Command::new("bwrap");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(writer.try_clone().map_err(io_ctx("a pipe"))?)
        .stderr(writer)
        // The terminal's Ctrl-C is for xin, which ends it.
        .process_group(0);
    let hook = cgroup.pre_exec_hook().pass()?;
    // SAFETY: the hook only calls write(2) and sched_setaffinity(2).
    unsafe { cmd.pre_exec(hook) };
    if let Some(shown) = shown {
        // SAFETY: the hook only makes system calls.
        unsafe { cmd.pre_exec(cpu::pre_exec_hook(shown)) };
    }
    let child = cmd.spawn().map_err(io_ctx("spawning bwrap"))?;
    // `cmd` holds the pipe's writing ends: it goes here, so that the reader sees the end.
    Ok((
        Extern {
            child,
            cgroup,
            supervised: shown.is_some(),
            _sandbox: prep,
        },
        reader,
    ))
}

impl Extern {
    /// How it ended, if it did.
    pub fn ended(&mut self) -> Result<Option<ExitStatus>> {
        Ok(self.child.try_wait().map_err(io_ctx("waiting for bwrap"))?)
    }

    /// End it: SIGTERM to its processes, and after a while SIGKILL. How it ended.
    pub fn end(mut self) -> Result<ExitStatus> {
        let start = Instant::now();
        // Not bwrap itself, which would kill the rest at once, nor its supervisor.
        let child = self.child.id() as i32;
        for pid in self.cgroup.procs().pass()? {
            if pid != child && !(self.supervised && parent(pid) == Some(child)) {
                // SAFETY: kill(2); at worst the process is gone.
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
        }
        while self.ended()?.is_none() && start.elapsed() < GRACE {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.cgroup.kill_and_wait(Duration::from_secs(10)).pass()?;
        Ok(self.child.wait().map_err(io_ctx("waiting for bwrap"))?)
    }
}

/// The parent of a process; `None` if it is gone.
fn parent(pid: i32) -> Option<i32> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix("PPid:"))?;
    line.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// Changed files keep their inode, others aren't touched; what is new comes, what is gone
    /// goes, also when a file becomes a directory.
    #[test]
    fn a_mirror_changes_files_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
        let put = |p: &str, text: &str| {
            let p = from.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        };
        put("main.typ", "a long first text");
        put("same", "same");
        put("gone", "x");
        put("dir/fig", "1");
        put("becomes", "a file");
        fs_err::os::unix::fs::symlink("same", from.join("link")).unwrap();
        assert!(sync(&from, &to).unwrap());
        assert!(!sync(&from, &to).unwrap(), "nothing changed");
        let ino = |p: &str| fs::symlink_metadata(to.join(p)).unwrap().ino();
        let mtime = |p: &str| {
            fs::symlink_metadata(to.join(p))
                .unwrap()
                .modified()
                .unwrap()
        };
        let before = (ino("main.typ"), ino("dir/fig"), mtime("same"));

        put("main.typ", "short");
        put("dir/fig", "22");
        put("dir/new", "n");
        fs::remove_file(from.join("gone")).unwrap();
        fs::remove_file(from.join("becomes")).unwrap();
        put("becomes/a", "directory");
        fs::remove_file(from.join("link")).unwrap();
        fs_err::os::unix::fs::symlink("dir", from.join("link")).unwrap();
        let run = std::fs::Permissions::from_mode(0o755);
        fs::set_permissions(from.join("same"), run).unwrap();
        assert!(sync(&from, &to).unwrap());
        assert_eq!(before, (ino("main.typ"), ino("dir/fig"), mtime("same")));
        let read = |p: &str| fs::read_to_string(to.join(p)).unwrap();
        assert_eq!(read("main.typ"), "short");
        assert_eq!(
            (read("dir/fig"), read("link/new")),
            ("22".into(), "n".into())
        );
        assert_eq!(read("becomes/a"), "directory");
        assert!(!to.join("gone").exists());
        let mode = fs::metadata(to.join("same")).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111);
        assert!(!sync(&from, &to).unwrap());
    }

    #[test]
    fn a_list_has_an_entry_each() {
        let oh = Oh::new(Digest([1; 32]));
        let inside = Ref::Inside(oh, "a/b.typ".into());
        let path = |name, place, r: &Ref| sandbox_path(name, place, r).into_string().unwrap();
        assert_eq!(path("doc", None, &inside), "../../_in/doc/a/b.typ");
        assert_eq!(path("figs", Some("3"), &oh.into()), "../../_in/figs.3");
    }
}
