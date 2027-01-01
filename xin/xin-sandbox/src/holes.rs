//! The holes an impure job declares in its sandbox (D-197), and what they come to on this host.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use fs_err as fs;
use serde::{Deserialize, Serialize};
use xin_store::{NixPath, Value, from_value, to_value};

/// What a job declares, all of it unhashed: which GPU ran it doesn't change what it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Holes {
    /// Paths of the host, or globs of them.
    pub host_paths: BTreeSet<String>,
    /// Variables passed on from the caller's environment.
    pub host_env: BTreeSet<String>,
    /// The host's network, as a netbuild has it.
    pub network: bool,
    /// A shell command run in the same sandbox before the job; its output is recorded.
    pub info: Option<String>,
}

/// A path of the host that a pattern of `host_paths` leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPath {
    pub at: PathBuf,
    /// The store path it is in, links followed: its closure comes along.
    pub nix: Option<NixPath>,
    /// Bound with its devices (writable), not read-only.
    pub device: bool,
}

/// The holes as they are on this host, now.
#[derive(Clone, Debug, Default)]
pub struct Opened {
    pub holes: Holes,
    /// Sorted, so that a directory comes before what is in it.
    pub paths: Vec<HostPath>,
    /// Those of `host_env` that are set.
    pub env: BTreeMap<String, OsString>,
}

/// The sandbox's own places: neither they nor what they are in can come from the host.
const OURS: [&str; 7] = [
    "/bin/sh",
    "/dev",
    "/etc",
    "/homeless",
    "/nix/store",
    "/proc",
    "/tmp",
];

/// What the sandbox has in its `/dev`, and the names xin makes in its `/etc`.
const OUR_DEV: [&str; 13] = [
    "console", "core", "fd", "full", "null", "ptmx", "pts", "random", "shm", "stderr", "stdin",
    "stdout", "tty",
];
const OUR_DEV_TOO: [&str; 2] = ["urandom", "zero"];
const OUR_ETC: [&str; 6] = ["group", "hosts", "passwd", "resolv.conf", "ssl", "xin"];

fn is_glob(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

/// Why `path` can't be bound from the host, if so.
fn ours(path: &Path) -> Option<String> {
    let hides = |what: &str| {
        Some(format!(
            "{}: it would hide the sandbox's own {what}",
            path.display()
        ))
    };
    if let Some(o) = OURS.iter().find(|o| Path::new(o).starts_with(path)) {
        return hides(o);
    }
    for whole in ["/tmp", "/proc", "/homeless", "/bin/sh"] {
        if path.starts_with(whole) {
            return hides(whole);
        }
    }
    let mut parts = path
        .components()
        .skip(1)
        .map(|c| c.as_os_str().to_string_lossy());
    let (first, second) = (parts.next()?, parts.next());
    if first.starts_with("xin-") {
        return hides(&format!("/{first}"));
    }
    let second = second?;
    let taken = match &*first {
        "dev" => OUR_DEV.contains(&&*second) || OUR_DEV_TOO.contains(&&*second),
        "etc" => OUR_ETC.contains(&&*second),
        // The secrets' place (D-97).
        "run" => second == "secrets",
        _ => false,
    };
    taken
        .then(|| hides(&format!("/{first}/{second}")))
        .flatten()
}

/// Is `pattern` one `host_paths` can have? What can be said without looking at the host.
pub fn check_path(pattern: &str) -> Result<(), String> {
    if !pattern.starts_with('/') || pattern.contains('\0') {
        return Err(format!("{pattern:?}: expected an absolute path or glob"));
    }
    let parts: Vec<&str> = pattern[1..].split('/').collect();
    if parts.len() > 1 && parts.iter().any(|p| p.is_empty()) {
        return Err(format!("{pattern:?}: `//`, or a `/` at its end"));
    }
    if let Some(p) = parts.iter().find(|p| ["..", ".", "**"].contains(*p)) {
        return Err(format!("{pattern:?}: no `{p}`"));
    }
    for p in parts.iter().filter(|p| is_glob(p)) {
        globset::Glob::new(p).map_err(|e| format!("{pattern:?}: {e}"))?;
    }
    if !is_glob(pattern)
        && let Some(why) = ours(Path::new(pattern))
    {
        return Err(why);
    }
    Ok(())
}

/// Is `name` one `host_env` can have? Not one the sandbox sets itself.
pub fn check_env(name: &str) -> Result<(), String> {
    let ok = name
        .bytes()
        .enumerate()
        .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()));
    if name.is_empty() || !ok {
        return Err(format!("{name:?}: expected the name of a variable"));
    }
    let fixed = crate::bwrap::profile_env();
    if name == "PATH"
        || ["XIN_", "in_", "out_"].iter().any(|p| name.starts_with(p))
        || fixed.iter().any(|(k, _)| *k == name)
    {
        return Err(format!("{name:?}: the sandbox sets it itself"));
    }
    Ok(())
}

/// The paths of the host that match `pattern`, sorted. A `*` leaves out hidden names, as a shell's.
fn expand(pattern: &str) -> Result<Vec<PathBuf>, String> {
    let mut found = vec![PathBuf::from("/")];
    for part in pattern[1..].split('/') {
        if !is_glob(part) {
            for p in &mut found {
                p.push(part);
            }
            continue;
        }
        let m = globset::Glob::new(part)
            .map_err(|e| format!("{pattern:?}: {e}"))?
            .compile_matcher();
        let mut next = Vec::new();
        for dir in &found {
            // Not there, no directory, or not for us to read: nothing in it matches.
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            next.extend(
                entries
                    .flatten()
                    .map(|e| e.file_name())
                    .filter(|n| m.is_match(n))
                    .filter(|n| part.starts_with('.') || !n.as_encoded_bytes().starts_with(b"."))
                    .map(|n| dir.join(n)),
            );
        }
        found = next;
    }
    found.retain(|p| fs::symlink_metadata(p).is_ok());
    found.sort();
    Ok(found)
}

/// What `pattern` leads to here; nothing is an error.
pub fn look(pattern: &str) -> Result<Vec<HostPath>, String> {
    let found = expand(pattern)?;
    if found.is_empty() {
        return Err(format!("host_paths {pattern}: nothing here matches"));
    }
    found
        .into_iter()
        .map(|at| {
            if let Some(why) = ours(&at) {
                return Err(format!("host_paths {pattern}: {why}"));
            }
            let real = fs::canonicalize(&at).map_err(|e| format!("host_paths {pattern}: {e}"))?;
            let ty = fs::metadata(&real)
                .map_err(|e| format!("host_paths {pattern}: {e}"))?
                .file_type();
            let nix = real
                .strip_prefix("/nix/store")
                .ok()
                .and_then(|p| p.components().next())
                .and_then(|c| NixPath::from_basename(c.as_os_str().to_str()?).ok());
            Ok(HostPath {
                // A directory in `/dev` holds devices (`/dev/dri`).
                device: ty.is_char_device() || ty.is_block_device() || at.starts_with("/dev"),
                nix,
                at,
            })
        })
        .collect()
}

impl Holes {
    pub fn is_empty(&self) -> bool {
        *self == Holes::default()
    }

    /// As declared, for records and what is compared.
    pub fn value(&self) -> Value {
        to_value(self).expect("holes are plain data")
    }

    /// [`Holes::value`] read back.
    pub fn from_value(v: &Value) -> Option<Holes> {
        from_value(v).ok()
    }

    /// As declared: what they come to is for another host to say, which the job runs on (D-211).
    pub fn unopened(&self) -> Opened {
        Opened {
            holes: self.clone(),
            ..Opened::default()
        }
    }

    /// What they come to on this host, now. Every pattern has to lead somewhere: without its
    /// device a job might quietly do without.
    pub fn open(&self) -> Result<Opened, String> {
        let mut paths = BTreeMap::new();
        let mut wrong = Vec::new();
        for pattern in &self.host_paths {
            match look(pattern) {
                Ok(found) => paths.extend(found.into_iter().map(|p| (p.at.clone(), p))),
                Err(why) => wrong.push(why),
            }
        }
        if !wrong.is_empty() {
            return Err(wrong.join("\n"));
        }
        let env = self
            .host_env
            .iter()
            .filter_map(|k| Some((k.clone(), std::env::var_os(k)?)))
            .collect();
        Ok(Opened {
            holes: self.clone(),
            paths: paths.into_values().collect(),
            env,
        })
    }
}

impl Opened {
    /// What the job has of the host, a word each.
    pub fn words(&self) -> Vec<String> {
        let paths = self.paths.iter().map(|p| p.at.display().to_string());
        let env = self
            .env
            .iter()
            .map(|(k, v)| format!("{k}={}", v.to_string_lossy()));
        let net = self.holes.network.then(|| "network".to_owned());
        paths.chain(net).chain(env).collect()
    }

    /// For the execution record: as declared, what it came to, and what `info` printed.
    pub(crate) fn record(&self, info: Option<&Info>) -> Value {
        let paths = self.paths.iter().map(|p| {
            Value::object([
                ("path", Value::str(p.at.to_string_lossy())),
                (
                    "nix",
                    p.nix
                        .as_ref()
                        .map_or(Value::Null, |n| Value::str(n.as_str())),
                ),
                ("device", Value::Bool(p.device)),
            ])
        });
        let env = self
            .env
            .iter()
            .map(|(k, v)| (k.clone(), Value::str(v.to_string_lossy())));
        let info = info.map_or(Value::Null, |i| {
            Value::object([
                ("status", Value::str(&i.status)),
                ("output", Value::str(&i.output)),
            ])
        });
        Value::object([
            ("declared", self.holes.value()),
            ("paths", Value::Array(paths.collect())),
            ("env", Value::Object(env.collect())),
            ("info", info),
        ])
    }

    /// The holes an execution record has.
    pub(crate) fn declared_in(record: &Value) -> Option<Holes> {
        let Value::Object(m) = record else {
            return None;
        };
        let Some(Value::Object(h)) = m.get("holes") else {
            return None;
        };
        Holes::from_value(h.get("declared")?)
    }
}

/// What a job's `info` command did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Info {
    /// `ok`, else why it failed.
    pub status: String,
    /// Its stdout and stderr, the start of them.
    pub output: String,
}

impl Info {
    pub fn ok(&self) -> bool {
        self.status == "ok"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_that_hide_the_sandboxs_own_are_refused() {
        for p in [
            "/dev/nvidia*",
            "/dev/dri",
            "/run/opengl-driver",
            "/etc/OpenCL/vendors",
            "/nix/store/x",
            "/usr/lib/libcuda.so.[0-9]",
            "/run",
        ] {
            assert_eq!(check_path(p), Ok(()), "{p}");
        }
        for p in [
            "/",
            "/dev",
            "/dev/null",
            "/etc",
            "/etc/passwd",
            "/etc/ssl/certs",
            "/nix",
            "/nix/store",
            "/proc",
            "/proc/driver",
            "/tmp/x",
            "/bin",
            "/xin-base/x",
            "/run/secrets/token",
        ] {
            let e = check_path(p).unwrap_err();
            assert!(e.contains("hide the sandbox's own"), "{e}");
        }
        for p in ["dev/x", "/a//b", "/a/", "/a/../b", "/a/**", "/a/[", ""] {
            assert!(check_path(p).is_err(), "{p}");
        }
    }

    #[test]
    fn variables_the_sandbox_sets_are_refused() {
        for n in ["CUDA_VISIBLE_DEVICES", "_x", "LM_LICENSE_FILE"] {
            assert_eq!(check_env(n), Ok(()), "{n}");
        }
        for n in ["PATH", "HOME", "XIN_CORES", "in_x", "1a", "a b", ""] {
            assert!(check_env(n).is_err(), "{n}");
        }
    }

    #[test]
    fn globs_are_expanded_on_the_host() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        // Temporary directories are in the sandbox's own `/tmp`: only the expansion.
        for f in ["gpu1", "gpu0", ".gpu", "other"] {
            fs::write(dir.join(f), "").unwrap();
        }
        fs::create_dir(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/lib.so"), "").unwrap();
        let at = |p: &str| expand(&format!("{}/{p}", dir.display())).unwrap();
        assert_eq!(at("gpu*"), [dir.join("gpu0"), dir.join("gpu1")]);
        assert_eq!(at("*/lib.so"), [dir.join("sub/lib.so")]);
        assert_eq!(at(".g*"), [dir.join(".gpu")]);
        assert_eq!(at("gone*"), Vec::<PathBuf>::new());
        assert_eq!(at("gone"), Vec::<PathBuf>::new());
        let e = look(&format!("{}/other", dir.display())).unwrap_err();
        assert!(e.contains("hide the sandbox's own /tmp"), "{e}");
    }

    #[test]
    fn opening_names_every_pattern_without_a_match() {
        let holes = Holes {
            host_paths: ["/xyz-1", "/xyz-2*", "/usr"].map(String::from).into(),
            ..Default::default()
        };
        let e = holes.open().unwrap_err();
        assert_eq!(
            e,
            "host_paths /xyz-1: nothing here matches\nhost_paths /xyz-2*: nothing here matches"
        );
        assert_eq!(Holes::from_value(&holes.value()), Some(holes));
    }

    #[test]
    fn devices_are_told_from_files() {
        let holes = Holes {
            host_paths: ["/usr/bin", "/dev/loop-control*"].map(String::from).into(),
            network: true,
            ..Default::default()
        };
        // Not every machine has it.
        if let Ok(o) = holes.open() {
            assert_eq!(o.words(), ["/dev/loop-control", "/usr/bin", "network"]);
            assert_eq!(
                o.paths.iter().map(|p| p.device).collect::<Vec<_>>(),
                [true, false]
            );
        }
    }
}
