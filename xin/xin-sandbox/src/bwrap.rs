//! The bubblewrap profile (design doc D-29, D-31). Pure: builds an argument vector.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// uid/gid inside the sandbox (D-29).
pub const SANDBOX_UID: u32 = 1000;
pub const SANDBOX_GID: u32 = 100;
/// `SOURCE_DATE_EPOCH` and normalized mtime (D-26).
pub const SOURCE_DATE_EPOCH: &str = "315532800";
/// Version of this profile. It is part of the recipe (and therefore of IH): changing
/// anything that can influence a job's output must bump it.
pub const PROFILE: &str = "xin-sandbox-1";

/// Everything that varies per job.
#[derive(Clone, Debug)]
pub struct SandboxSpec {
    /// Random per build; the store set is mounted at `/xin-<nonce>` (§5.2).
    pub nonce: String,
    /// Read-only objects: (host path, `<sh>/<hex>` below `/xin-<nonce>/o/`).
    pub objects: Vec<(PathBuf, String)>,
    /// A base environment that is a xin object (D-16): host path, mounted at `/xin-base`.
    pub base: Option<PathBuf>,
    /// Target of the `/bin/sh` symlink (in the base environment).
    pub bin_sh: Option<String>,
    /// Nix store paths (the job's Nix closure): (host path, path in the sandbox).
    /// Each is bind-mounted at its own `/nix/store/…` path, nothing else of the store.
    pub nix: Vec<(PathBuf, String)>,
    /// `PATH`: the job's tool inputs in order, then the base environment's `bin/`.
    pub path: String,
    /// Writable outputs: (name, host path), mounted at `/xin-<nonce>/o/_out/<name>`.
    pub outputs: Vec<(String, PathBuf)>,
    /// Writable scratch on disk, mounted at `/tmp` (never tmpfs: jobs write terabytes).
    pub scratch: PathBuf,
    /// Generated `/etc` files (passwd, group, hosts), mounted read-only at `/etc`.
    pub etc: PathBuf,
    /// Environment of the job; added to the fixed profile environment.
    pub env: Vec<(OsString, OsString)>,
    pub argv: Vec<OsString>,
    /// An interactive session (`xin job enter`): keeps the controlling terminal, so
    /// `--new-session` (which protects against TIOCSTI from untrusted jobs) is omitted.
    pub interactive: bool,
    /// A netbuild (D-83): the host's network namespace.
    pub net: bool,
}

impl SandboxSpec {
    pub fn root(&self) -> String {
        format!("/xin-{}", self.nonce)
    }

    /// The job's working directory: its first output.
    pub fn cwd(&self) -> String {
        let first = self.outputs.first().map_or("out", |(n, _)| n.as_str());
        format!("{}/o/_out/{first}", self.root())
    }
}

/// Contents of the generated `/etc` files.
pub fn etc_files() -> [(&'static str, String); 3] {
    [
        ("passwd", format!("xin:x:{SANDBOX_UID}:{SANDBOX_GID}:xin:/homeless:/bin/sh\nnobody:x:65534:65534:nobody:/:/bin/false\n")),
        ("group", format!("users:x:{SANDBOX_GID}:\nnogroup:x:65534:\n")),
        ("hosts", "127.0.0.1 localhost\n::1 localhost\n".to_owned()),
    ]
}

/// Where the generated `/etc` of a netbuild has the host's CA certificates (D-83).
pub const CA_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";

/// Proxy variables passed from xin's environment into a netbuild (D-83): not part of the
/// recipe, not in the execution record.
pub const PROXY_VARS: [&str; 8] = [
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
];

/// The host's CA bundle: `SSL_CERT_FILE`, `NIX_SSL_CERT_FILE`, or a usual place.
pub fn host_ca_bundle() -> Option<PathBuf> {
    let from_env = ["SSL_CERT_FILE", "NIX_SSL_CERT_FILE"].into_iter().filter_map(std::env::var_os).map(PathBuf::from);
    let usual = ["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/cert.pem"].map(PathBuf::from);
    from_env.chain(usual).find(|p| p.is_file())
}

/// The fixed environment of the profile (D-29). Job variables come after and may not
/// override these.
pub fn profile_env() -> Vec<(&'static str, &'static str)> {
    vec![
        ("HOME", "/homeless"),
        ("USER", "xin"),
        ("LOGNAME", "xin"),
        ("TZ", "UTC"),
        ("LC_ALL", "C"),
        ("SOURCE_DATE_EPOCH", SOURCE_DATE_EPOCH),
        ("TMPDIR", "/tmp"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "safe.directory"),
        ("GIT_CONFIG_VALUE_0", "*"),
    ]
}

fn s(x: &str) -> OsString {
    OsString::from(x)
}

fn p(x: &Path) -> OsString {
    x.as_os_str().to_owned()
}

/// The full bwrap argument vector (without the `bwrap` executable itself).
pub fn args(spec: &SandboxSpec) -> Vec<OsString> {
    let root = spec.root();
    let mut a: Vec<OsString> = [
        "--unshare-all",
        "--die-with-parent",
        "--clearenv",
        "--hostname",
        "xin",
        "--uid",
        &SANDBOX_UID.to_string(),
        "--gid",
        &SANDBOX_GID.to_string(),
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--dir",
        "/homeless",
    ]
    .iter()
    .map(|x| s(x))
    .collect();
    if !spec.interactive {
        a.push(s("--new-session"));
    }
    if spec.net {
        a.push(s("--share-net"));
    }

    a.extend([s("--ro-bind"), p(&spec.etc), s("/etc")]);
    a.extend([s("--bind"), p(&spec.scratch), s("/tmp")]);
    if let Some(base) = &spec.base {
        a.extend([s("--ro-bind"), p(base), s("/xin-base")]);
    }
    for (host, at) in &spec.nix {
        a.extend([s("--ro-bind"), p(host), s(at)]);
    }
    if let Some(sh) = &spec.bin_sh {
        a.extend([s("--symlink"), s(sh), s("/bin/sh")]);
    }
    for (host, rel) in &spec.objects {
        a.extend([s("--ro-bind"), p(host), s(&format!("{root}/o/{rel}"))]);
    }
    for (name, host) in &spec.outputs {
        a.extend([s("--bind"), p(host), s(&format!("{root}/o/_out/{name}"))]);
    }
    // bwrap's own root is a tmpfs: make it read-only so nothing can be written to memory
    // except /dev/shm. The binds above stay as they are.
    a.extend([s("--remount-ro"), s("/")]);
    a.extend([s("--chdir"), s(&spec.cwd())]);

    let fixed = profile_env();
    for (k, v) in &fixed {
        a.extend([s("--setenv"), s(k), s(v)]);
    }
    a.extend([s("--setenv"), s("PATH"), s(&spec.path)]);
    for (k, v) in &spec.env {
        if k == "PATH" || fixed.iter().any(|(fk, _)| OsStr::new(fk) == k) {
            continue;
        }
        a.extend([s("--setenv"), k.clone(), v.clone()]);
    }
    a.push(s("--"));
    a.extend(spec.argv.iter().cloned());
    a
}

/// `../../<sh>/<hex>`: the path of an object relative to the job's cwd (§5.2).
pub fn relative_object_path(sharded: &str) -> OsString {
    OsString::from_vec([b"../../", OsStr::new(sharded).as_bytes()].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> SandboxSpec {
        SandboxSpec {
            nonce: "abc".into(),
            objects: vec![("/st/o/af/af00".into(), "af/af00".into())],
            base: Some("/st/o/11/1100".into()),
            bin_sh: Some("/xin-base/bin/sh".into()),
            nix: vec![("/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool".into(), "/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool".into())],
            path: "/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool/bin:/xin-base/bin".into(),
            outputs: vec![("out".into(), "/st/tmp/l/s1/obj".into()), ("plots".into(), "/st/tmp/l/s2/obj".into())],
            scratch: "/st/tmp/l/s3/obj".into(),
            etc: "/st/tmp/l/s4/obj".into(),
            env: vec![
                ("in_reads".into(), "../../af/af00".into()),
                ("TZ".into(), "Europe/Berlin".into()),
                ("PATH".into(), "/evil".into()),
            ],
            argv: vec!["/bin/sh".into(), "-c".into(), "true".into()],
            interactive: false,
            net: false,
        }
    }

    fn joined(a: &[OsString]) -> String {
        a.iter().map(|x| x.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn profile_shape() {
        let a = joined(&args(&spec()));
        for needle in [
            "--unshare-all --die-with-parent --clearenv",
            "--new-session",
            "--uid 1000 --gid 100",
            "--bind /st/tmp/l/s3/obj /tmp",
            "--ro-bind /st/o/af/af00 /xin-abc/o/af/af00",
            "--bind /st/tmp/l/s1/obj /xin-abc/o/_out/out",
            "--bind /st/tmp/l/s2/obj /xin-abc/o/_out/plots",
            "--chdir /xin-abc/o/_out/out",
            "--setenv SOURCE_DATE_EPOCH 315532800",
            "--setenv in_reads ../../af/af00",
            "--ro-bind /nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool /nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool",
            "--symlink /xin-base/bin/sh /bin/sh",
            "--setenv PATH /nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool/bin:/xin-base/bin",
            "-- /bin/sh -c true",
        ] {
            assert!(a.contains(needle), "missing {needle:?} in {a}");
        }
        assert!(!a.contains("--share-net"));
        assert!(!a.contains("tmpfs"), "no tmpfs anywhere (D-31)");
        assert!(a.contains("--remount-ro / --chdir"));
        // Job env may not override the fixed profile.
        assert!(!a.contains("Europe/Berlin") && !a.contains("/evil"));
    }

    #[test]
    fn netbuilds_share_the_network() {
        let a = joined(&args(&SandboxSpec { net: true, ..spec() }));
        assert!(a.contains("--unshare-all --die-with-parent"));
        assert!(a.contains("--share-net"));
    }

    #[test]
    fn interactive_keeps_the_terminal() {
        let a = joined(&args(&SandboxSpec {
            interactive: true,
            ..spec()
        }));
        assert!(!a.contains("--new-session"));
    }

    #[test]
    fn relative_paths_line_up() {
        // From /xin-n/o/_out/<name>, ../../af/af00 is /xin-n/o/af/af00.
        assert_eq!(relative_object_path("af/af00"), OsString::from("../../af/af00"));
    }
}
