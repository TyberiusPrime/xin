//! Nix cut off from the host (D-193): an empty Nix store in a temporary directory, and Nix
//! run in a sandbox that has no network and sees nothing else of the host but Nix itself. What
//! evaluates there evaluates from what was put into that store, and from nothing else: not
//! from the host's `/nix/store`, its download caches or a directory a flake's lock names.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use fs_err as fs;
use xin_store::{NixPath, Pass, Report, Store, Value};

use super::{NixError, Result, run};

pub struct Offline {
    _dir: tempfile::TempDir,
    /// Its path without links on the way, as Nix reports paths.
    at: PathBuf,
    /// The arguments of `bwrap` up to the program.
    sandbox: Vec<OsString>,
    /// The host's experimental features: its configuration isn't seen inside.
    features: String,
}

impl Drop for Offline {
    fn drop(&mut self) {
        // A Nix store is read-only, which stops `TempDir`.
        let _ = xin_store::store::force_remove(&self.at);
    }
}

/// `nix` as found on `PATH`, links resolved: in `/nix/store`.
fn find_nix() -> io::Result<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|d| d.join("nix"))
        .find(|p| p.is_file())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "nix is not on PATH"))
        .and_then(fs::canonicalize)
}

fn failed(what: &str) -> impl Fn(io::Error) -> Report<NixError> + '_ {
    move |source| {
        Report::new(NixError::Spawn {
            cmd: what.to_owned(),
            source,
        })
    }
}

impl Offline {
    /// An empty Nix store below the system's temporary directory, which needs room for the
    /// sources put into it. Removed when dropped.
    pub fn new() -> Result<Offline> {
        let nix = find_nix().map_err(failed("nix"))?;
        let bin = nix.parent().unwrap_or(Path::new("/")).to_owned();
        let top: PathBuf = nix.components().take(4).collect();
        let mut cmd = Command::new("nix-store");
        cmd.args(["--query", "--requisites"]).arg(&top);
        let closure = run::paths(&mut cmd)?;
        let features = run::run(run::nix_cmd().args(["config", "show", "experimental-features"]))
            .map(|o| String::from_utf8_lossy(&o).trim().to_owned())
            .unwrap_or_default();

        let what = "creating an empty Nix store";
        let dir = tempfile::Builder::new()
            .prefix("xin-nix-")
            .tempdir()
            .map_err(failed(what))?;
        let at = fs::canonicalize(dir.path()).map_err(failed(what))?;
        for d in ["home", "tmp"] {
            fs::create_dir(at.join(d)).map_err(failed(what))?;
        }
        let mut sandbox: Vec<OsString> = ["--unshare-net", "--die-with-parent"]
            .map(OsString::from)
            .into();
        // Nix's own build sandbox, inside this one, needs a /proc with nothing mounted over it.
        // For root bwrap does that to a new one, so root gets the host's, and its rights.
        // SAFETY: geteuid(2) has no preconditions.
        let proc = if unsafe { libc::geteuid() } == 0 {
            &["--cap-add", "ALL", "--bind", "/proc", "/proc"][..]
        } else {
            &["--unshare-pid", "--proc", "/proc"]
        };
        sandbox.extend(proc.iter().map(OsString::from));
        for p in &closure {
            sandbox.extend(["--ro-bind", p.as_str(), p.as_str()].map(OsString::from));
        }
        sandbox.extend(
            ["--dev", "/dev", "--dev-bind-try", "/dev/kvm", "/dev/kvm"].map(OsString::from),
        );
        sandbox.push("--bind".into());
        sandbox.extend([at.clone().into(), at.clone().into()]);
        sandbox.extend(["--chdir".into(), at.clone().into(), "--clearenv".into()]);
        for (k, v) in [
            ("HOME", at.join("home")),
            ("TMPDIR", at.join("tmp")),
            ("PATH", bin),
        ] {
            sandbox.extend(["--setenv".into(), k.into(), v.into()]);
        }
        Ok(Offline {
            _dir: dir,
            at,
            sandbox,
            features,
        })
    }

    /// The directory all of it is in; seen inside at the same path.
    pub(super) fn dir(&self) -> &Path {
        &self.at
    }

    fn command(&self, program: &str) -> Command {
        let mut c = Command::new("bwrap");
        c.args(&self.sandbox).arg(program);
        c.arg("--store").arg(self.dir());
        c
    }

    /// `nix` inside, on the empty store. What would build while evaluating (import from
    /// derivation) is an error: it isn't part of an archive.
    pub(crate) fn nix(&self) -> Command {
        let mut c = self.command("nix");
        c.args(["--extra-experimental-features", "nix-command flakes"])
            .args(["--extra-experimental-features", &self.features])
            .args(["--offline", "--option", "substituters", ""])
            .args(["--option", "allow-import-from-derivation", "false"]);
        c
    }

    /// `nix-store` inside, on the empty store.
    pub(crate) fn nix_store(&self) -> Command {
        self.command("nix-store")
    }

    /// Build `drv` inside, in Nix's build sandbox, from what the store has. The host's limits on
    /// jobs and cores hold.
    pub(super) fn realise(&self, drv: &NixPath) -> Command {
        let mut c = self.nix_store();
        for (k, v) in [
            ("substituters", ""),
            ("build-users-group", ""),
            ("sandbox", "true"),
            ("sandbox-fallback", "false"),
        ] {
            c.args(["--option", k, v]);
        }
        for k in ["max-jobs", "cores"] {
            let Ok(v) = run::run(run::nix_cmd().args(["config", "show", k])) else {
                continue;
            };
            let v = String::from_utf8_lossy(&v).trim().to_owned();
            // No jobs: all builds go to other machines, which can't be reached from here.
            if (k, v.as_str()) != ("max-jobs", "0") {
                c.args(["--option", k, &v]);
            }
        }
        c.args(["--realise", drv.as_str()]);
        c
    }

    /// Put the tree at `from` into the store as a source (named by its content and `name`);
    /// where it is on disk.
    pub(super) fn add(&self, from: &Path, name: &str) -> Result<PathBuf> {
        Ok(self.on_disk(&self.add_as(from, name)?))
    }

    fn add_as(&self, from: &Path, name: &str) -> Result<NixPath> {
        // Reads the xin store, so on the host; it only copies.
        let mut cmd = run::nix_cmd();
        cmd.args(["store", "add", "--name", name, "--store"])
            .arg(self.dir())
            .arg(from);
        let mut got = run::paths(&mut cmd)?;
        got.pop().ok_or_else(|| {
            Report::new(NixError::Parse {
                cmd: run::describe(&cmd),
                why: "no path".to_owned(),
            })
        })
    }

    pub(super) fn on_disk(&self, p: &NixPath) -> PathBuf {
        self.dir().join("nix/store").join(p.basename())
    }

    /// Is `p` in the store? It may itself be a link, to where only the store's builds see.
    pub(super) fn has(&self, p: &NixPath) -> bool {
        fs::symlink_metadata(self.on_disk(p)).is_ok()
    }

    /// Put the copy of the source `p` into the store, where it must get the same path.
    pub(super) fn add_source(&self, store: &Store, p: &NixPath) -> Result<()> {
        if self.has(p) {
            return Ok(());
        }
        let got = self.add_as(&store.nix_mount_source(p).pass()?, p.name())?;
        if got != *p {
            return Err(Report::new(NixError::Input {
                name: p.to_string(),
                why: format!("not a source: put into an empty Nix store it is {got}"),
            }));
        }
        Ok(())
    }

    /// The flake whose source is `p` (put into the store before), which needs no network:
    /// Nix downloads a `github:` reference though the store has its source.
    pub(super) fn flake_ref(
        &self,
        store: &Store,
        p: &NixPath,
        info: &BTreeMap<String, Value>,
    ) -> Result<String> {
        let mut url = format!("path:{}", escape(&self.on_disk(p).to_string_lossy()));
        let hash = store.nix_import(p).pass()?.map(|r| Value::Str(r.nar_hash));
        let hash = hash.as_ref().map(|h| ("narHash", h));
        for (i, (k, v)) in info
            .iter()
            .map(|(k, v)| (k.as_str(), v))
            .chain(hash)
            .enumerate()
        {
            let v = match v {
                Value::Int(n) => n.to_string(),
                Value::Str(s) => escape(s),
                _ => continue,
            };
            url.push(if i == 0 { '?' } else { '&' });
            url.push_str(&format!("{k}={v}"));
        }
        Ok(url)
    }
}

/// Percent-encode for a URL's path or a value in its query.
pub(super) fn escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_escaped() {
        assert_eq!(escape("sha256-a+b/c="), "sha256-a%2Bb/c%3D");
        assert_eq!(escape("/tmp/é x"), "/tmp/%C3%A9%20x");
    }
}
