//! Secrets (D-97): inputs xin knows by name and never keeps. A netbuild names them in its
//! recipe; their values come from the user's configuration when the job runs, are mounted
//! read-only at `/run/secrets/<name>`, and are kept out of logs, records and outputs.
//!
//! Where a value comes from: the file `$XIN_SECRETS_FILE`, else
//! `$XDG_CONFIG_HOME/xin/secrets.toml` (else `~/.config/xin/secrets.toml`), one table per
//! secret with one of `value`, `env`, `file` or `command`. Nothing else: a secret is always
//! named in that file, never found by convention.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use fs_err as fs;

use xin_store::{Pass, Passed, Report, io_kind};

/// Where a netbuild finds its secrets.
pub const DIR: &str = "/run/secrets";
/// Shorter values can't be kept out of logs and outputs: they turn up by chance.
pub const MIN_LEN: usize = 6;

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error(
        "secret {name:?} is not set: add a [{name}] table to {} (value = \"…\", env = \"…\", file = \"…\" or command = [\"…\"])",
        config.display()
    )]
    Missing { name: String, config: PathBuf },
    #[error("secret {name:?}: {why}")]
    Source { name: String, why: String },
    #[error("{}: {why}", path.display())]
    Config { path: PathBuf, why: String },
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
}

pub type Result<T, E = Report<SecretError>> = std::result::Result<T, E>;

/// A secret's name: what the graph holds, and the file name under [`DIR`].
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && !n.starts_with('.')
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// The user's secrets configuration, and whether `$XIN_SECRETS_FILE` chose it (then it must
/// exist).
pub fn config_path() -> (PathBuf, bool) {
    if let Some(f) = std::env::var_os(SECRETS_FILE).filter(|v| !v.is_empty()) {
        return (PathBuf::from(f), true);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    (base.join("xin").join("secrets.toml"), false)
}

/// The variable that names another secrets file than the user's own (a project's, say).
pub const SECRETS_FILE: &str = "XIN_SECRETS_FILE";

/// A secret's value. It never prints: `Debug` shows the name only.
#[derive(Clone)]
pub struct Secret {
    pub name: String,
    value: Arc<Vec<u8>>,
}

impl Secret {
    pub fn value(&self) -> &[u8] {
        &self.value
    }

    #[cfg(test)]
    pub(crate) fn test(name: &str, value: &[u8]) -> Secret {
        Secret {
            name: name.into(),
            value: Arc::new(value.to_vec()),
        }
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret({:?})", self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    /// Written in the secrets file itself (D-161), which is private as a `file` source is.
    Value(Vec<u8>),
    Env(String),
    File(PathBuf),
    Command(Vec<String>),
}

/// Values already resolved in this process: a command (`pass show`) may ask for a passphrase,
/// once.
static RESOLVED: Mutex<BTreeMap<String, Arc<Vec<u8>>>> = Mutex::new(BTreeMap::new());

/// The secret `name`'s value, from its source in the secrets file.
pub fn resolve(name: &str) -> Result<Secret> {
    if !valid_name(name) {
        return Err(Report::new(SecretError::Source {
            name: name.into(),
            why: "not a secret name ([A-Za-z0-9._-]+, not starting with '.')".into(),
        }));
    }
    let mut cache = RESOLVED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = cache.get(name) {
        return Ok(Secret {
            name: name.into(),
            value: v.clone(),
        });
    }
    let (config, chosen) = config_path();
    let sources = read_config(&config, chosen)?;
    let value = match sources.get(name) {
        Some(s) => from_source(name, s)?,
        None => {
            return Err(Report::new(SecretError::Missing {
                name: name.into(),
                config,
            }));
        }
    };
    if value.len() < MIN_LEN {
        return Err(Report::new(SecretError::Source {
            name: name.into(),
            why: format!(
                "its value is shorter than {MIN_LEN} bytes: too short to keep out of logs and outputs"
            ),
        }));
    }
    let value = Arc::new(value);
    cache.insert(name.into(), value.clone());
    Ok(Secret {
        name: name.into(),
        value,
    })
}

/// `must`: the file was chosen with `$XIN_SECRETS_FILE`, so a missing one is an error.
fn read_config(path: &Path, must: bool) -> Result<BTreeMap<String, Source>> {
    let text = match read_private(path) {
        Ok(t) => String::from_utf8(t).map_err(|_| {
            Report::new(SecretError::Config {
                path: path.to_owned(),
                why: "not UTF-8".into(),
            })
        })?,
        Err(e) if !must && io_kind(&e) == Some(io::ErrorKind::NotFound) => {
            return Ok(BTreeMap::new());
        }
        Err(e) => return Err(e),
    };
    parse_config(path, &text)
}

/// A file only its owner may read: yours, mode 0600 or 0400. The secrets configuration and
/// the files it names hold values, or say where to get them.
fn read_private(path: &Path) -> Result<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    let mut f = fs::File::open(path).pass()?;
    // The open file's own: it can't be swapped between the check and the read.
    let meta = f.metadata().pass()?;
    let bad = |why: String| {
        Report::new(SecretError::Config {
            path: path.to_owned(),
            why,
        })
    };
    // SAFETY: geteuid(2) can't fail.
    let me = unsafe { libc::geteuid() };
    if meta.uid() != me {
        return Err(bad(format!(
            "owned by uid {}, not by you (uid {me}): a file of secrets must be yours",
            meta.uid()
        )));
    }
    let mode = meta.mode() & 0o7777;
    if mode != 0o600 && mode != 0o400 {
        return Err(bad(format!(
            "mode {mode:04o}: others may read or change it; run `chmod 600 {}`",
            path.display()
        )));
    }
    let mut out = Vec::new();
    f.read_to_end(&mut out).pass()?;
    Ok(out)
}

fn parse_config(path: &Path, text: &str) -> Result<BTreeMap<String, Source>> {
    let bad = |why: String| {
        Report::new(SecretError::Config {
            path: path.to_owned(),
            why,
        })
    };
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e| bad(format!("{e}")))?;
    let mut out = BTreeMap::new();
    for (name, item) in doc.iter() {
        if !valid_name(name) {
            return Err(bad(format!(
                "[{name}]: not a secret name ([A-Za-z0-9._-]+, not starting with '.')"
            )));
        }
        let Some(t) = item.as_table_like() else {
            return Err(bad(format!(
                "{name}: want a table, [{name}] with value, env, file or command"
            )));
        };
        let mut found = Vec::new();
        for (k, v) in t.iter() {
            let s = match k {
                "value" => Source::Value(
                    v.as_str()
                        .ok_or_else(|| bad(format!("[{name}] value: want a string")))?
                        .into(),
                ),
                "env" => Source::Env(
                    v.as_str()
                        .ok_or_else(|| bad(format!("[{name}] env: want a variable name")))?
                        .into(),
                ),
                "file" => {
                    let f = v
                        .as_str()
                        .ok_or_else(|| bad(format!("[{name}] file: want a path")))?;
                    Source::File(match f.strip_prefix("~/") {
                        Some(rest) => {
                            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest)
                        }
                        None => PathBuf::from(f),
                    })
                }
                "command" => {
                    let argv: Option<Vec<String>> = v
                        .as_array()
                        .map(|a| a.iter().map(|x| x.as_str().map(str::to_owned)).collect())
                        .unwrap_or(None);
                    match argv {
                        Some(a) if !a.is_empty() => Source::Command(a),
                        _ => {
                            return Err(bad(format!(
                                "[{name}] command: want a list of arguments, [\"pass\", \"show\", \"{name}\"]"
                            )));
                        }
                    }
                }
                other => {
                    return Err(bad(format!(
                        "[{name}] {other}: unknown key (value, env, file or command)"
                    )));
                }
            };
            found.push(s);
        }
        match <[Source; 1]>::try_from(found) {
            Ok([s]) => {
                out.insert(name.to_owned(), s);
            }
            Err(_) => {
                return Err(bad(format!(
                    "[{name}]: give exactly one of value, env, file or command"
                )));
            }
        }
    }
    Ok(out)
}

/// A file's or a command's value loses one trailing newline: `echo`, editors and `pass show`
/// add it, and it is never part of a token.
fn chomp(mut v: Vec<u8>) -> Vec<u8> {
    if v.ends_with(b"\n") {
        v.pop();
        if v.ends_with(b"\r") {
            v.pop();
        }
    }
    v
}

fn from_source(name: &str, s: &Source) -> Result<Vec<u8>> {
    let fail = |why: String| {
        Report::new(SecretError::Source {
            name: name.into(),
            why,
        })
    };
    match s {
        // As written: a TOML string's end is explicit, so nothing to chomp.
        Source::Value(v) => Ok(v.clone()),
        Source::Env(var) => std::env::var_os(var)
            .map(|v| v.into_encoded_bytes())
            .ok_or_else(|| fail(format!("the environment variable {var} is not set"))),
        Source::File(p) => Ok(chomp(read_private(p)?)),
        Source::Command(argv) => {
            // stdin and stderr stay the terminal's: the command may ask for a passphrase.
            let out = Command::new(&argv[0])
                .args(&argv[1..])
                .stdin(Stdio::inherit())
                .stderr(Stdio::inherit())
                .output()
                .map_err(|e| fail(format!("running {}: {e}", argv[0])))?;
            if !out.status.success() {
                return Err(fail(format!("{} failed: {}", argv.join(" "), out.status)));
            }
            Ok(chomp(out.stdout))
        }
    }
}

/// The forms of a value that are kept out of logs: as it is, %-encoded, and in base64 (as in
/// `Authorization: Basic …`, at each of the three offsets it may start at in a longer encoded
/// text: the characters that depend on the value alone).
pub fn forms(value: &[u8]) -> Vec<Vec<u8>> {
    let mut out = vec![value.to_vec()];
    for upper in [true, false] {
        let enc = percent(value, upper);
        if enc != value {
            out.push(enc);
        }
    }
    for engine in [
        &base64::engine::general_purpose::STANDARD_NO_PAD,
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ] {
        for pad in 0..3usize {
            let mut b = vec![0u8; pad];
            b.extend_from_slice(value);
            let enc = engine.encode(&b).into_bytes();
            // The first characters hold the padding's bits, the last one may hold the next
            // byte's: only the whole groups of the value in between are certain.
            let start = (pad * 8).div_ceil(6);
            let end = (b.len() * 8) / 6;
            if end > start && end - start >= MIN_LEN {
                out.push(enc[start..end].to_vec());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn percent(v: &[u8], upper: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len());
    for &b in v {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b);
        } else if upper {
            out.extend_from_slice(format!("%{b:02X}").as_bytes());
        } else {
            out.extend_from_slice(format!("%{b:02x}").as_bytes());
        }
    }
    out
}

/// Replaces secrets (in all their [`forms`]) by `[secret <name>]`.
pub struct Redactor {
    /// (form, replacement), longest form first.
    patterns: Vec<(Vec<u8>, Vec<u8>)>,
    first: [bool; 256],
    longest: usize,
}

impl Redactor {
    pub fn new(secrets: &[Secret]) -> Redactor {
        let mut patterns: Vec<(Vec<u8>, Vec<u8>)> = secrets
            .iter()
            .flat_map(|s| {
                let with = format!("[secret {}]", s.name).into_bytes();
                forms(s.value()).into_iter().map(move |f| (f, with.clone()))
            })
            .collect();
        patterns.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(&b.0)));
        let mut first = [false; 256];
        for (p, _) in &patterns {
            first[usize::from(p[0])] = true;
        }
        let longest = patterns.first().map_or(0, |p| p.0.len());
        Redactor {
            patterns,
            first,
            longest,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// Redacts `buf[..limit]` into `out`, matching up to the end of `buf`; returns where it
    /// stopped (a match may run past `limit`).
    fn step(&self, buf: &[u8], limit: usize, out: &mut Vec<u8>) -> usize {
        let mut i = 0;
        while i < limit {
            if self.first[usize::from(buf[i])]
                && let Some((p, with)) = self.patterns.iter().find(|(p, _)| buf[i..].starts_with(p))
            {
                out.extend_from_slice(with);
                i += p.len();
                continue;
            }
            out.push(buf[i]);
            i += 1;
        }
        i
    }

    pub fn redact(&self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        self.step(data, data.len(), &mut out);
        out
    }

    /// Redacts a file in place (a job's log), reading it in pieces.
    pub fn redact_file(&self, path: &Path) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        let tmp = path.with_extension("redacting");
        {
            let mut r = fs::File::open(path).pass()?;
            let mut w = io::BufWriter::new(fs::File::create(&tmp).pass()?);
            let mut buf: Vec<u8> = Vec::new();
            let mut chunk = vec![0u8; 1 << 20];
            let mut out = Vec::new();
            loop {
                let n = r.read(&mut chunk).pass()?;
                buf.extend_from_slice(&chunk[..n]);
                // Positions this close to the end may start a match that isn't all here yet.
                let limit = if n == 0 {
                    buf.len()
                } else {
                    buf.len().saturating_sub(self.longest - 1)
                };
                let done = self.step(&buf, limit, &mut out);
                w.write_all(&out).pass()?;
                out.clear();
                buf.drain(..done);
                if n == 0 {
                    break;
                }
            }
            w.flush().pass()?;
        }
        fs::rename(&tmp, path).pass()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_variables() {
        assert!(valid_name("globus"));
        assert!(valid_name("ena.token-2_x"));
        for bad in ["", ".hidden", "a/b", "a b", &"x".repeat(65)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn config_has_one_source_per_secret() {
        let p = Path::new("/x/secrets.toml");
        let c = parse_config(
            p,
            "[a]\nenv = \"A\"\n[b]\nfile = \"/run/b\"\n[c]\ncommand = [\"pass\", \"show\", \"c\"]\n[d]\nvalue = \"hunter22\\n\"\n",
        )
        .unwrap();
        assert_eq!(c["a"], Source::Env("A".into()));
        assert_eq!(c["b"], Source::File("/run/b".into()));
        assert_eq!(
            c["c"],
            Source::Command(vec!["pass".into(), "show".into(), "c".into()])
        );
        assert_eq!(c["d"], Source::Value(b"hunter22\n".to_vec()));
        // An inline value is taken as written, its newline too.
        assert_eq!(from_source("d", &c["d"]).unwrap(), b"hunter22\n");
        for (text, why) in [
            ("[a]\nenv = \"A\"\nfile = \"/b\"\n", "exactly one"),
            ("[a]\n", "exactly one"),
            ("[a]\nurl = \"x\"\n", "unknown key"),
            ("[a]\ncommand = \"pass show a\"\n", "list of arguments"),
            ("[a]\ncommand = []\n", "list of arguments"),
            ("[a]\nvalue = 123456\n", "want a string"),
            ("[a]\nvalue = \"hunter22\"\nenv = \"A\"\n", "exactly one"),
            ("a = 1\n", "want a table"),
            ("[\".a\"]\nenv = \"A\"\n", "not a secret name"),
        ] {
            let e = parse_config(p, text).unwrap_err().to_string();
            assert!(
                e.contains(why) && e.starts_with("/x/secrets.toml: "),
                "{text:?}: {e}"
            );
        }
    }

    /// Too short to keep out of logs: refused. In a process of its own, for its environment.
    #[test]
    fn a_short_secret_is_refused() {
        if std::env::var_os("XIN_TEST_SECRETS").is_some() {
            let e = resolve("short").unwrap_err().to_string();
            assert!(e.contains("shorter than 6 bytes"), "{e}");
            assert!(!e.contains("12345"), "{e}");
            assert_eq!(resolve("enough").unwrap().value(), b"123456");
            assert!(matches!(
                resolve("other").unwrap_err().current_context(),
                SecretError::Missing { .. }
            ));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("secrets.toml");
        let text = "[short]\nvalue = \"12345\"\n[enough]\nvalue = \"123456\"\n";
        fs::write(&p, text).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "secrets::tests::a_short_secret_is_refused"])
            .env(SECRETS_FILE, &p)
            .env("XIN_TEST_SECRETS", "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
    }

    #[test]
    fn files_of_secrets_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("secrets.toml");
        fs::write(&p, "[a]\nenv = \"A\"\n").unwrap();
        for (mode, ok) in [
            (0o600, true),
            (0o400, true),
            (0o640, false),
            (0o644, false),
            (0o700, false),
        ] {
            fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            let r = read_config(&p, true);
            assert_eq!(r.is_ok(), ok, "{mode:o}: {r:?}");
            if !ok {
                let e = r.unwrap_err().to_string();
                assert!(
                    e.contains(&format!("mode {mode:04o}")) && e.contains("chmod 600"),
                    "{e}"
                );
            }
        }
        // A file source too.
        let f = dir.path().join("token");
        fs::write(&f, "hunter22\n").unwrap();
        fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        let e = from_source("a", &Source::File(f.clone()))
            .unwrap_err()
            .to_string();
        assert!(e.contains("mode 0644"), "{e}");
        fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(from_source("a", &Source::File(f)).unwrap(), b"hunter22");
        // No configuration at all is fine.
        assert!(
            read_config(&dir.path().join("none.toml"), false)
                .unwrap()
                .is_empty()
        );
        // Unless $XIN_SECRETS_FILE named it.
        let e = read_config(&dir.path().join("none.toml"), true)
            .unwrap_err()
            .to_string();
        assert!(e.contains("none.toml"), "{e}");
    }

    #[test]
    fn values_and_missing_ones() {
        assert_eq!(chomp(b"tok\r\n".to_vec()), b"tok");
        assert_eq!(chomp(b"tok\n\n".to_vec()), b"tok\n");
        let e = from_source("x", &Source::Env("XIN_TEST_SURELY_UNSET".into()))
            .unwrap_err()
            .to_string();
        assert!(e.contains("XIN_TEST_SURELY_UNSET is not set"), "{e}");
        let v = from_source(
            "x",
            &Source::Command(vec!["printf".into(), "%s\\n".into(), "hunter22".into()]),
        )
        .unwrap();
        assert_eq!(v, b"hunter22");
        let e = from_source("x", &Source::Command(vec!["false".into()]))
            .unwrap_err()
            .to_string();
        assert!(e.contains("false failed"), "{e}");
    }

    #[test]
    fn every_form_is_redacted() {
        let s = Secret::test("tok", b"s3cr3t/value+x");
        let r = Redactor::new(&[s]);
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"user:s3cr3t/value+x");
        let text = format!(
            "plain s3cr3t/value+x, url s3cr3t%2Fvalue%2Bx, header Authorization: Basic {b64}\n"
        );
        let out = String::from_utf8(r.redact(text.as_bytes())).unwrap();
        assert!(!out.contains("s3cr3t"), "{out}");
        assert_eq!(out.matches("[secret tok]").count(), 3, "{out}");
        // In base64 only what depends on the value alone goes: the rest is the user name.
        assert!(out.contains("Basic dXNlcjp"), "{out}");
    }

    #[test]
    fn files_are_redacted_across_pieces() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("log");
        let secret = b"0123456789abcdef";
        // A value across the 1 MiB boundary of the reads, and one at the very end.
        let mut data = vec![b'.'; (1 << 20) - 5];
        data.extend_from_slice(secret);
        data.extend_from_slice(b"middle");
        data.extend_from_slice(secret);
        fs::write(&p, &data).unwrap();
        Redactor::new(&[Secret::test("k", secret)])
            .redact_file(&p)
            .unwrap();
        let got = fs::read(&p).unwrap();
        assert_eq!(&got[..(1 << 20) - 5], &data[..(1 << 20) - 5]);
        assert_eq!(&got[(1 << 20) - 5..], b"[secret k]middle[secret k]");
    }
}
