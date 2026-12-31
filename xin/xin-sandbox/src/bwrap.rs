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

/// Where an extern's inputs are (D-208), beside the objects. No object's directory is called so:
/// those are two hex digits.
pub const MIRROR: &str = "_in";

/// Everything that varies per job.
#[derive(Clone, Debug)]
pub struct SandboxSpec {
    /// Random per build; the store set is mounted at `/xin-<nonce>` (§5.2).
    pub nonce: String,
    /// Read-only objects: (host path, `<sh>/<hex>` below `/xin-<nonce>/o/`; a referenced file
    /// (D-181) at `<sh>/<hex>/<name>`).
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
    /// An extern's inputs (D-208), mounted read-only at `/xin-<nonce>/o/_in`. xin changes them
    /// from outside while it runs.
    pub mirror: Option<PathBuf>,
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
    /// A netbuild's secrets (D-97): (name, file descriptor holding the value). bwrap copies
    /// each into a read-only file `/run/secrets/<name>` on its own tmpfs root: never on disk.
    /// The descriptors must reach bwrap (no close-on-exec in the child).
    pub secrets: Vec<(String, i32)>,
    /// A fork host (D-91): the host directories its children bind from, each at
    /// `<root>/.host/<i>` (read-write if `true`).
    pub fork_host: Option<Vec<(PathBuf, bool)>>,
    /// An impure job's paths of the host (D-197), each at its own place; `true`: with the devices
    /// in it, and writable. One in `/etc` has its mount point in `etc`.
    pub host_paths: Vec<(PathBuf, bool)>,
    /// What the job sees as `/proc/cpuinfo`, if part of the CPU is hidden from it (D-209).
    pub cpuinfo: Option<PathBuf>,
}

/// One entry of a sandbox's file system, in the order bwrap makes them (after `/proc`,
/// `/dev` and `/homeless`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mount {
    /// Read-only bind: host path, path in the sandbox.
    Ro(PathBuf, String),
    /// Read-write bind.
    Rw(PathBuf, String),
    /// Read-write bind of a device, or of a directory with devices, which work there.
    Dev(PathBuf, String),
    /// A symlink: target, path in the sandbox.
    Symlink(String, String),
}

impl SandboxSpec {
    pub fn root(&self) -> String {
        format!("/xin-{}", self.nonce)
    }

    /// The job's working directory: its first output. A fork host's is at the same depth
    /// (`_out/_host`), so relative input paths resolve the same.
    pub fn cwd(&self) -> String {
        if self.fork_host.is_some() {
            return format!("{}/o/_out/_host", self.root());
        }
        let first = self.outputs.first().map_or("out", |(n, _)| n.as_str());
        format!("{}/o/_out/{first}", self.root())
    }

    /// Where a fork host's children build their root (D-91).
    pub fn fork_root(&self) -> String {
        format!("{}/.host/root", self.root())
    }

    /// The sandbox's files, but for `/proc`, `/dev` and `/homeless`.
    pub fn mounts(&self) -> Vec<Mount> {
        let root = self.root();
        let mut m = vec![
            Mount::Ro(self.etc.clone(), "/etc".into()),
            Mount::Rw(self.scratch.clone(), "/tmp".into()),
        ];
        if let Some(base) = &self.base {
            m.push(Mount::Ro(base.clone(), "/xin-base".into()));
        }
        for (host, at) in &self.nix {
            m.push(Mount::Ro(host.clone(), at.clone()));
        }
        if let Some(sh) = &self.bin_sh {
            m.push(Mount::Symlink(sh.clone(), "/bin/sh".into()));
        }
        for (host, rel) in &self.objects {
            m.push(Mount::Ro(host.clone(), format!("{root}/o/{rel}")));
        }
        if let Some(mirror) = &self.mirror {
            m.push(Mount::Ro(mirror.clone(), format!("{root}/o/{MIRROR}")));
        }
        for (path, device) in &self.host_paths {
            let at = path.to_string_lossy().into_owned();
            m.push(match device {
                true => Mount::Dev(path.clone(), at),
                false => Mount::Ro(path.clone(), at),
            });
        }
        if let Some(host) = &self.cpuinfo {
            m.push(Mount::Ro(host.clone(), "/proc/cpuinfo".into()));
        }
        for (name, host) in &self.outputs {
            m.push(Mount::Rw(host.clone(), format!("{root}/o/_out/{name}")));
        }
        m
    }

    /// The job's environment: the fixed profile, `PATH`, then its own variables (which may
    /// not override the others).
    pub fn environment(&self) -> Vec<(OsString, OsString)> {
        let fixed = profile_env();
        let mut env: Vec<(OsString, OsString)> = fixed.iter().map(|(k, v)| (s(k), s(v))).collect();
        env.push((s("PATH"), s(&self.path)));
        for (k, v) in &self.env {
            if k == "PATH" || fixed.iter().any(|(fk, _)| OsStr::new(fk) == k) {
                continue;
            }
            env.push((k.clone(), v.clone()));
        }
        env
    }
}

/// Contents of the generated `/etc` files.
pub fn etc_files() -> [(&'static str, String); 3] {
    [
        (
            "passwd",
            format!(
                "xin:x:{SANDBOX_UID}:{SANDBOX_GID}:xin:/homeless:/bin/sh\nnobody:x:65534:65534:nobody:/:/bin/false\n"
            ),
        ),
        (
            "group",
            format!("users:x:{SANDBOX_GID}:\nnogroup:x:65534:\n"),
        ),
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
    let from_env = ["SSL_CERT_FILE", "NIX_SSL_CERT_FILE"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from);
    let usual = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
    ]
    .map(PathBuf::from);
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
    // A fork host keeps the cgroup namespace, so that its children can move into their jobs'
    // cgroups (D-91), and CAP_SYS_ADMIN in its user namespace, to build their roots.
    let unshare: &[&str] = match spec.fork_host {
        None => &["--unshare-all"],
        Some(_) => &[
            "--unshare-user",
            "--unshare-ipc",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-uts",
            "--cap-add",
            "CAP_SYS_ADMIN",
        ],
    };
    let mut a: Vec<OsString> = unshare.iter().map(|x| s(x)).collect();
    a.extend(
        [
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
        .map(|x| s(x)),
    );
    if !spec.interactive {
        a.push(s("--new-session"));
    }
    if spec.net {
        a.push(s("--share-net"));
    }

    for m in spec.mounts() {
        match m {
            Mount::Ro(host, at) => a.extend([s("--ro-bind"), p(&host), s(&at)]),
            Mount::Rw(host, at) => a.extend([s("--bind"), p(&host), s(&at)]),
            Mount::Dev(host, at) => a.extend([s("--dev-bind"), p(&host), s(&at)]),
            Mount::Symlink(to, at) => a.extend([s("--symlink"), s(&to), s(&at)]),
        }
    }
    if let Some(dirs) = &spec.fork_host {
        a.extend([s("--dir"), s(&spec.cwd()), s("--dir"), s(&spec.fork_root())]);
        for (i, (host, rw)) in dirs.iter().enumerate() {
            a.extend([
                s(if *rw { "--bind" } else { "--ro-bind" }),
                p(host),
                s(&format!("{root}/.host/{i}")),
            ]);
        }
    }
    for (name, fd) in &spec.secrets {
        a.extend([
            s("--perms"),
            s("0400"),
            s("--ro-bind-data"),
            s(&fd.to_string()),
            s(&format!("{}/{name}", crate::secrets::DIR)),
        ]);
    }
    // bwrap's own root is a tmpfs: make it read-only so nothing can be written to memory
    // except /dev/shm. The binds above stay as they are.
    a.extend([s("--remount-ro"), s("/")]);
    a.extend([s("--chdir"), s(&spec.cwd())]);

    for (k, v) in spec.environment() {
        a.extend([s("--setenv"), k, v]);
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
            nix: vec![(
                "/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool".into(),
                "/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool".into(),
            )],
            path: "/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool/bin:/xin-base/bin".into(),
            mirror: None,
            outputs: vec![
                ("out".into(), "/st/tmp/l/s1/obj".into()),
                ("plots".into(), "/st/tmp/l/s2/obj".into()),
            ],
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
            secrets: vec![],
            fork_host: None,
            host_paths: vec![],
            cpuinfo: None,
        }
    }

    fn joined(a: &[OsString]) -> String {
        a.iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
            .replace(" --", "\n--")
    }

    #[test]
    fn profile_shape() {
        let a = joined(&args(&spec()));
        insta::assert_snapshot!(a, @"
        --unshare-all
        --die-with-parent
        --clearenv
        --hostname xin
        --uid 1000
        --gid 100
        --proc /proc
        --dev /dev
        --dir /homeless
        --new-session
        --ro-bind /st/tmp/l/s4/obj /etc
        --bind /st/tmp/l/s3/obj /tmp
        --ro-bind /st/o/11/1100 /xin-base
        --ro-bind /nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool /nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool
        --symlink /xin-base/bin/sh /bin/sh
        --ro-bind /st/o/af/af00 /xin-abc/o/af/af00
        --bind /st/tmp/l/s1/obj /xin-abc/o/_out/out
        --bind /st/tmp/l/s2/obj /xin-abc/o/_out/plots
        --remount-ro /
        --chdir /xin-abc/o/_out/out
        --setenv HOME /homeless
        --setenv USER xin
        --setenv LOGNAME xin
        --setenv TZ UTC
        --setenv LC_ALL C
        --setenv SOURCE_DATE_EPOCH 315532800
        --setenv TMPDIR /tmp
        --setenv GIT_CONFIG_COUNT 1
        --setenv GIT_CONFIG_KEY_0 safe.directory
        --setenv GIT_CONFIG_VALUE_0 *
        --setenv PATH /nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-tool/bin:/xin-base/bin
        --setenv in_reads ../../af/af00
        -- /bin/sh -c true
        ");
    }

    #[test]
    fn fork_hosts_keep_the_cgroup_namespace() {
        let spec = SandboxSpec {
            fork_host: Some(vec![("/st/o".into(), false), ("/st/tmp".into(), true)]),
            ..spec()
        };
        let a = joined(&args(&spec));
        assert!(a.starts_with("--unshare-user\n--unshare-ipc\n--unshare-pid\n--unshare-net\n--unshare-uts\n--cap-add CAP_SYS_ADMIN\n--die-with-parent"), "{a}");
        assert!(
            a.contains("--dir /xin-abc/o/_out/_host\n--dir /xin-abc/.host/root"),
            "{a}"
        );
        assert!(
            a.contains("--ro-bind /st/o /xin-abc/.host/0\n--bind /st/tmp /xin-abc/.host/1"),
            "{a}"
        );
        assert!(a.contains("--chdir /xin-abc/o/_out/_host"), "{a}");
    }

    #[test]
    fn holes_are_bound_at_their_own_places() {
        let a = joined(&args(&SandboxSpec {
            host_paths: vec![
                ("/dev/nvidia0".into(), true),
                ("/run/opengl-driver".into(), false),
            ],
            ..spec()
        }));
        assert!(
            a.contains("--dev-bind /dev/nvidia0 /dev/nvidia0\n--ro-bind /run/opengl-driver /run/opengl-driver"),
            "{a}"
        );
        assert!(a.find("--dev /dev") < a.find("--dev-bind"), "{a}");
        assert!(a.find("--ro-bind /run/") < a.find("--remount-ro"), "{a}");
    }

    #[test]
    fn a_hidden_cpu_has_a_cpuinfo_of_its_own() {
        let a = joined(&args(&SandboxSpec {
            cpuinfo: Some("/st/tmp/l/s5/obj/cpuinfo".into()),
            ..spec()
        }));
        let (proc, own) = (
            a.find("--proc /proc"),
            a.find("--ro-bind /st/tmp/l/s5/obj/cpuinfo /proc/cpuinfo"),
        );
        assert!(own.is_some() && proc < own, "{a}");
    }

    #[test]
    fn netbuilds_share_the_network() {
        let a = joined(&args(&SandboxSpec {
            net: true,
            ..spec()
        }));
        assert!(a.contains("--unshare-all\n--die-with-parent"));
        assert!(a.contains("--share-net"));
    }

    #[test]
    fn secrets_are_files_from_descriptors() {
        let a = joined(&args(&SandboxSpec {
            net: true,
            secrets: vec![("globus".into(), 7), ("ena".into(), 8)],
            ..spec()
        }));
        assert!(
            a.contains(
                "--perms 0400\n--ro-bind-data 7 /run/secrets/globus\n--perms 0400\n--ro-bind-data 8 /run/secrets/ena\n--remount-ro /"
            ),
            "{a}"
        );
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
        assert_eq!(
            relative_object_path("af/af00"),
            OsString::from("../../af/af00")
        );
    }
}
