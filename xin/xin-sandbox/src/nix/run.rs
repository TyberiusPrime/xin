//! Running Nix (D-35): the commands, their errors as a job shows them, and what their
//! output means. Every `nix` and `nix-store` call of xin goes through [`run`].

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use fs_err as fs;

use xin_store::{ImportMode, NixImport, NixPath, Report, Value};

use super::{NixError, Result, Select};
use crate::exec::PLATFORM;

pub(crate) fn nix_cmd() -> Command {
    let mut c = Command::new("nix");
    c.args(["--extra-experimental-features", "nix-command flakes"]);
    c
}

/// How to start a `nix` command: on the host ([`nix_cmd`]), or cut off from it
/// ([`Offline::nix`](super::offline::Offline::nix)).
pub(crate) type Nix<'a> = &'a dyn Fn() -> Command;

/// Nix's build log of `path` and where it came from (`daemon` when built here, else a binary
/// cache's URL), as `nix log` finds it: binary caches are asked too (network). `None` when Nix
/// has none, or isn't there.
pub fn build_log(path: &str) -> Option<(Vec<u8>, String)> {
    let out = nix_cmd()
        .args(["log", path])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let from = err
        .lines()
        .find_map(|l| l.rsplit_once(" from '"))
        .map(|(_, f)| f.trim_end_matches('\'').to_owned());
    Some((out.stdout, from.unwrap_or_else(|| "Nix".to_owned())))
}

/// A command as one line of shell: quoted where needed, so it reads (and pastes) as one;
/// an argument with newlines or other control characters as `$'…'`.
pub(crate) fn describe(cmd: &Command) -> String {
    let mut parts = vec![cmd.get_program().to_string_lossy().into_owned()];
    parts.extend(cmd.get_args().map(|a| shell_quote(&a.to_string_lossy())));
    parts.join(" ")
}

fn shell_quote(a: &str) -> String {
    if !a.is_empty()
        && a.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=+@#^,%".contains(&b))
    {
        a.to_owned()
    } else if a.chars().any(char::is_control) {
        let mut q = String::from("$'");
        for c in a.chars() {
            match c {
                '\n' => q.push_str("\\n"),
                '\t' => q.push_str("\\t"),
                '\\' | '\'' => {
                    q.push('\\');
                    q.push(c);
                }
                c if c.is_control() => q.push_str(&format!("\\x{:02x}", c as u32)),
                c => q.push(c),
            }
        }
        q.push('\'');
        q
    } else {
        format!("'{}'", a.replace('\'', "'\\''"))
    }
}

/// nixpkgs refused a package for its config: Nix's advice (environment variables,
/// `~/.config/nixpkgs`) doesn't reach a xin node, so say what does (D-89).
fn config_hint(stderr: &str) -> Option<&'static str> {
    if stderr.contains("has an unfree license") {
        Some(
            "In xin, take it from a package set that allows it: `nixpkgs.with_(under=\"/unfree\", allow_unfree=True).pkg(…)`.",
        )
    } else if stderr.contains("is marked as insecure") {
        Some(
            "In xin, allow it in a package set: `nixpkgs.with_(config={\"permittedInsecurePackages\": [\"<name>-<version>\"]})`.",
        )
    } else if stderr.contains("is marked as broken") {
        Some("In xin, allow it in a package set: `nixpkgs.with_(config={\"allowBroken\": True})`.")
    } else {
        None
    }
}

/// Run a Nix command (`nix`, `nix-store`); stdout on success, stderr (tail) in the error otherwise.
pub(crate) fn run(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd.output().map_err(|source| NixError::Spawn {
        cmd: describe(cmd),
        source,
    })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = err.lines().collect();
        let mut stderr = lines[lines.len().saturating_sub(25)..].join("\n");
        if let Some(hint) = config_hint(&err) {
            stderr.push_str("\n\n");
            stderr.push_str(hint);
        }
        return Err(Report::new(NixError::Failed {
            cmd: describe(cmd),
            stderr,
        }));
    }
    Ok(out.stdout)
}

pub(crate) fn json(cmd: &mut Command) -> Result<Value> {
    let out = run(cmd)?;
    Value::decode_lenient(&out).map_err(|e| {
        Report::new(NixError::Parse {
            cmd: describe(cmd),
            why: e.to_string(),
        })
    })
}

/// The locked URL and source NAR hash of a flake. `--no-update-lock-file`: a flake
/// whose `flake.lock` is missing entries or out of date is an error, not silently
/// re-locked (that would make the result depend on upstream state). `refresh`: ignore Nix's
/// download cache, which otherwise answers for a branch or tag (`github:o/r`) with what it
/// fetched within the last `tarball-ttl`, however much upstream moved since: pinning means
/// "what it is now".
pub(crate) fn flake_metadata(
    nix: Nix,
    dir: Option<&Path>,
    flake: &str,
    refresh: bool,
) -> Result<(String, String)> {
    let mut cmd = nix();
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    cmd.args(["flake", "metadata", "--json", "--no-update-lock-file"]);
    if refresh {
        cmd.arg("--refresh");
    }
    cmd.arg(flake);
    let v = match json(&mut cmd) {
        Err(e) if matches!(e.current_context(), NixError::Failed { stderr, .. } if needs_relock(stderr)) =>
        {
            let NixError::Failed { cmd, stderr } = e.current_context() else {
                unreachable!()
            };
            return Err(match lock_changes(dir, flake) {
                Some(changes) => {
                    let stale = NixError::StaleFlakeLock {
                        cmd: cmd.clone(),
                        stderr: stderr.clone(),
                        flake: flake.to_owned(),
                        changes,
                    };
                    e.change_context(stale)
                }
                None => e,
            });
        }
        r => r?,
    };
    let bad = |why: &str| NixError::Parse {
        cmd: describe(&cmd),
        why: why.to_owned(),
    };
    let Value::Object(m) = v else {
        return Err(Report::new(bad("not an object")));
    };
    let Some(Value::Str(url)) = m.get("url") else {
        return Err(Report::new(bad("no locked url")));
    };
    let Some(Value::Object(locked)) = m.get("locked") else {
        return Err(Report::new(bad("no locked")));
    };
    let Some(Value::Str(nar_hash)) = locked.get("narHash") else {
        return Err(Report::new(bad("no narHash")));
    };
    Ok((url.clone(), nar_hash.clone()))
}

/// What Nix knows of a locked flake's source beyond its content (D-193): what a `path:`
/// reference to that source must be told to be the same flake.
pub(crate) fn source_info(dir: Option<&Path>, locked: &str) -> Result<BTreeMap<String, Value>> {
    let mut cmd = nix_cmd();
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    cmd.args(["flake", "metadata", "--json", "--no-update-lock-file"])
        .arg(locked);
    let v = json(&mut cmd)?;
    let Value::Object(mut m) = v else {
        return Ok(BTreeMap::new());
    };
    let Some(Value::Object(l)) = m.remove("locked") else {
        return Err(Report::new(NixError::Parse {
            cmd: describe(&cmd),
            why: "no locked".to_owned(),
        }));
    };
    let keep = ["dir", "lastModified", "rev", "revCount"];
    Ok(l.into_iter()
        .filter(|(k, _)| keep.contains(&k.as_str()))
        .collect())
}

/// Does this `--no-update-lock-file` failure mean the flake's lock file needs changes?
/// Nix words it one way for a flake it could write to and another for one it can't.
fn needs_relock(stderr: &str) -> bool {
    stderr.contains("requires lock file changes but they're not allowed")
        || stderr.contains("cannot write modified lock file")
}

/// What Nix would change in the flake's `flake.lock`: the same metadata call with
/// `--no-write-lock-file`, which re-locks in memory and lists the changes as a warning.
/// `None` if that fails too or lists nothing (then the original error stands).
fn lock_changes(dir: Option<&Path>, flake: &str) -> Option<String> {
    let mut cmd = nix_cmd();
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    cmd.args(["flake", "metadata", "--json", "--no-write-lock-file", flake]);
    let out = cmd.output().ok()?;
    parse_lock_changes(&String::from_utf8_lossy(&out.stderr))
}

/// The change list of Nix's `warning: not writing modified lock file …:` (bullets and
/// their indented continuation lines).
fn parse_lock_changes(stderr: &str) -> Option<String> {
    let mut lines = stderr
        .lines()
        .skip_while(|l| !l.starts_with("warning: not writing modified lock file"));
    lines.next()?;
    let changes: Vec<&str> = lines
        .take_while(|l| l.starts_with('•') || l.starts_with(char::is_whitespace))
        .collect();
    (!changes.is_empty()).then(|| changes.join("\n"))
}

/// Quote a string as a Nix string literal.
pub(crate) fn nix_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '$' => out.push_str("\\$"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `--override-input <path> <url>` for each overridden input of the flake (D-141).
pub(crate) fn override_args(cmd: &mut Command, overrides: &BTreeMap<String, String>) {
    for (path, url) in overrides {
        cmd.args(["--override-input", path, url]);
    }
}

/// The selection from the locked flake as the installable arguments of a Nix command.
/// `overrides`: the flake's overridden inputs, locked. An attribute takes them as
/// `--override-input`; an expression reads the flake with `builtins.getFlake`, which ignores
/// that flag, so it reads it through `wrapper` instead: a flake whose one input is this one,
/// with its inputs overridden ([`wrapper_flake`]).
pub(crate) fn installable(
    cmd: &mut Command,
    locked: &str,
    overrides: &BTreeMap<String, String>,
    wrapper: Option<&str>,
    select: &Select,
    inputs: &str,
) {
    match select {
        Select::Attr(None) => {
            cmd.arg(locked);
            override_args(cmd, overrides);
        }
        Select::Attr(Some(a)) => {
            cmd.arg(format!("{locked}#{a}"));
            override_args(cmd, overrides);
        }
        Select::Expr(e) => {
            let flake = match wrapper {
                Some(w) => format!("(builtins.getFlake {}).inputs.target", nix_string(w)),
                None => format!("builtins.getFlake {}", nix_string(locked)),
            };
            let expr = format!(
                "let f = {flake}; inputs = {{ {inputs}}}; s = {sys}; pkgs = f.legacyPackages.${{s}} or f.packages.${{s}}; in ({e}) pkgs",
                sys = nix_string(PLATFORM),
            );
            cmd.args(["--expr", &expr]);
        }
    }
}

/// A flake whose one input, `target`, is the flake `locked` with `overrides` (input path →
/// locked URL) in place of its own inputs, locked by Nix in a temporary directory: its
/// `inputs.target` is the flake as `--override-input` would give it, with its inputs (and
/// what `follows` them) replaced. The directory, in `parent`, must outlive the commands that read it; the
/// returned URL is locked (`path:…?narHash=…`), so pure evaluation takes it.
pub(crate) fn wrapper_flake(
    nix: Nix,
    parent: &Path,
    locked: &str,
    overrides: &BTreeMap<String, String>,
) -> Result<(tempfile::TempDir, String)> {
    let io = |what: &str| {
        let what = what.to_owned();
        move |source| Report::new(NixError::Spawn { cmd: what, source })
    };
    let dir = tempfile::Builder::new()
        .prefix("xin-flake-")
        .tempdir_in(parent)
        .map_err(io("creating a wrapper flake's directory"))?;
    let mut text = format!("{{\n  inputs.target.url = {};\n", nix_string(locked));
    for (path, url) in overrides {
        let attr: String = path
            .split('/')
            .map(|seg| format!(".inputs.{}", nix_string(seg)))
            .collect();
        text.push_str(&format!(
            "  inputs.target{attr}.url = {};\n",
            nix_string(url)
        ));
    }
    text.push_str("  outputs = _: { };\n}\n");
    fs::write(dir.path().join("flake.nix"), text).map_err(io("writing a wrapper flake"))?;
    let url = format!("path:{}", dir.path().display());
    let mut cmd = nix();
    cmd.args(["flake", "lock", &url]);
    run(&mut cmd)?;
    let (locked, _) = flake_metadata(nix, None, &url, false)?;
    Ok((dir, locked))
}

/// Run `nix build --json …`; the output paths.
pub(crate) fn build_json(cmd: &mut Command) -> Result<Vec<NixPath>> {
    let v = json(cmd)?;
    let bad = |why: &str| NixError::Parse {
        cmd: describe(cmd),
        why: why.to_owned(),
    };
    let Value::Array(results) = v else {
        return Err(Report::new(bad("not an array")));
    };
    let mut paths = Vec::new();
    for r in &results {
        // A store path that is no derivation's output (`builtins.toFile`, a source) is itself.
        if let Value::Str(p) = r {
            paths.push(NixPath::new(p).map_err(|e| bad(&e.to_string()))?);
            continue;
        }
        let Value::Object(m) = r else {
            return Err(Report::new(bad("result is not an object")));
        };
        let Some(Value::Object(outputs)) = m.get("outputs") else {
            return Err(Report::new(bad("no outputs")));
        };
        for p in outputs.values() {
            let Value::Str(p) = p else {
                return Err(Report::new(bad("output path")));
            };
            paths.push(NixPath::new(p).map_err(|e| bad(&e.to_string()))?);
        }
    }
    if paths.is_empty() {
        return Err(Report::new(bad("no output paths")));
    }
    Ok(paths)
}

/// `nix path-info --json` → import records (rooted). Accepts both the object form
/// (keyed by path, Nix ≥ 2.19) and the older array form.
pub(crate) fn path_info(cmd: &mut Command) -> Result<Vec<NixImport>> {
    let v = json(cmd)?;
    let bad = |why: String| NixError::Parse {
        cmd: describe(cmd),
        why,
    };
    let entries: Vec<(String, &Value)> = match &v {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Value::Array(a) => a
            .iter()
            .map(|e| match e {
                Value::Object(m) => match m.get("path") {
                    Some(Value::Str(p)) => Ok((p.clone(), e)),
                    _ => Err(Report::new(bad("entry without path".into()))),
                },
                _ => Err(Report::new(bad("entry is not an object".into()))),
            })
            .collect::<Result<_>>()?,
        _ => return Err(Report::new(bad("not an object or array".into()))),
    };
    entries
        .into_iter()
        .map(|(p, info)| {
            let path = NixPath::new(&p).map_err(|e| bad(e.to_string()))?;
            let Value::Object(m) = info else {
                return Err(Report::new(bad(format!("{p}: not valid in the Nix store"))));
            };
            let strs = |k: &str| match m.get(k) {
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|x| match x {
                        Value::Str(s) => Ok(s.clone()),
                        _ => Err(Report::new(bad(format!("{p}: {k}")))),
                    })
                    .collect::<Result<Vec<_>>>(),
                None | Some(Value::Null) => Ok(vec![]),
                _ => Err(Report::new(bad(format!("{p}: {k}")))),
            };
            let refs = strs("references")?
                .iter()
                .filter(|r| **r != p)
                .map(|r| NixPath::new(r).map_err(|e| Report::new(bad(e.to_string()))))
                .collect::<Result<Vec<_>>>()?;
            Ok(NixImport {
                nar_hash: match m.get("narHash") {
                    Some(Value::Str(h)) => h.clone(),
                    _ => return Err(Report::new(bad(format!("{p}: narHash")))),
                },
                nar_size: match m.get("narSize") {
                    Some(Value::Int(n)) if *n >= 0 => *n as u64,
                    _ => return Err(Report::new(bad(format!("{p}: narSize")))),
                },
                refs,
                sigs: strs("signatures")?,
                mode: ImportMode::Rooted,
                path,
            })
        })
        .collect()
}

/// `nix-store --realise <p> --add-root <link>`: `link` becomes an indirect GC root of `p`
/// (Nix builds or downloads `p` if it must).
pub(crate) fn add_root(p: &NixPath, link: &Path) -> Result<()> {
    run(Command::new("nix-store")
        .arg("--realise")
        .arg(p.as_str())
        .arg("--add-root")
        .arg(link))?;
    Ok(())
}

/// Store paths, one per line.
fn lines(out: &[u8], cmd: &Command) -> Result<Vec<NixPath>> {
    String::from_utf8_lossy(out)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            NixPath::new(l.trim()).map_err(|e| {
                Report::new(NixError::Parse {
                    cmd: describe(cmd),
                    why: e.to_string(),
                })
            })
        })
        .collect()
}

/// Run a Nix command that prints store paths, one per line.
pub(crate) fn paths(cmd: &mut Command) -> Result<Vec<NixPath>> {
    let out = run(cmd)?;
    lines(&out, cmd)
}

/// Is `nix` usable here (for tests and diagnostics)?
pub fn available() -> bool {
    Path::new("/nix/store").is_dir()
        && nix_cmd()
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_keeps_one_line() {
        assert_eq!(shell_quote("build"), "build");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(
            shell_quote("x:\n  f 'a' \\ b\tc"),
            "$'x:\\n  f \\'a\\' \\\\ b\\tc'"
        );
        assert_eq!(shell_quote("\u{7}"), "$'\\x07'");
    }

    /// A command that prints `text`, in place of Nix.
    fn says(text: &str) -> Command {
        let mut c = Command::new("printf");
        c.args(["%s", text]);
        c
    }

    /// Both forms of `nix path-info --json`; what isn't as expected is an error.
    #[test]
    fn path_infos() {
        let p = format!("/nix/store/{}-a", "a".repeat(32));
        let q = format!("/nix/store/{}-b", "b".repeat(32));
        let info = |size: i64| {
            format!(r#""narHash":"sha256-x","narSize":{size},"references":["{p}","{q}"]"#)
        };
        let new = path_info(&mut says(&format!(r#"{{"{p}":{{{}}}}}"#, info(7)))).unwrap();
        let old = format!(r#"[{{"path":"{p}","signatures":null,{}}}]"#, info(7));
        assert_eq!(path_info(&mut says(&old)).unwrap(), new);
        let [i] = &new[..] else { panic!("{new:?}") };
        assert_eq!((i.path.as_str(), i.nar_size), (p.as_str(), 7));
        let refs: Vec<&str> = i.refs.iter().map(|r| r.as_str()).collect();
        assert_eq!(refs, [q.as_str()], "not itself");
        assert!(i.sigs.is_empty());

        for (text, why) in [
            ("3".to_owned(), "not an object or array"),
            ("[3]".to_owned(), "entry is not an object"),
            ("[{}]".to_owned(), "entry without path"),
            (format!(r#"{{"{p}":null}}"#), "not valid in the Nix store"),
            (format!(r#"{{"{p}":{{{}}}}}"#, info(-1)), "narSize"),
        ] {
            let e = path_info(&mut says(&text)).unwrap_err().to_string();
            assert!(e.contains(why) && e.contains("printf %s"), "{text}: {e}");
        }
    }

    /// A failed command: its stderr, and what to do about a package nixpkgs refuses.
    #[test]
    fn failures_say_what_to_do() {
        let fails = |stderr: &str| {
            let mut c = Command::new("sh");
            c.args(["-c", "printf '%s' \"$1\" >&2; exit 1", "sh", stderr]);
            run(&mut c).unwrap_err().to_string()
        };
        for (said, hint) in [
            ("'x' has an unfree license", "allow_unfree=True"),
            ("'x' is marked as insecure", "permittedInsecurePackages"),
            ("'x' is marked as broken", "allowBroken"),
        ] {
            let e = fails(said);
            assert!(e.contains(said) && e.contains(hint), "{e}");
        }
        assert!(!fails("no such attribute").contains("In xin"));
    }

    #[test]
    fn stale_lock_changes() {
        let stderr = "unpacking 'github:o/r/26eb' into the Git cache...\n\
            warning: not writing modified lock file of flake 'github:o/r':\n\
            • Added input 'nixpkgs_26_05':\n    'github:NixOS/nixpkgs/8c50?narHash=sha256-md0' (2026-05-30)\n\
            • Removed input 'old'\n\
            {\"locked\": {}}\n";
        assert_eq!(
            parse_lock_changes(stderr).as_deref(),
            Some(
                "• Added input 'nixpkgs_26_05':\n    'github:NixOS/nixpkgs/8c50?narHash=sha256-md0' (2026-05-30)\n• Removed input 'old'"
            )
        );
        assert_eq!(
            parse_lock_changes("warning: not writing modified lock file of flake 'x':\n"),
            None
        );
        assert_eq!(parse_lock_changes("error: something else"), None);
        assert!(needs_relock(
            "error: cannot write modified lock file of flake 'github:o/r' (use '--no-write-lock-file' to ignore)"
        ));
        assert!(needs_relock(
            "error: flake 'path:/f' requires lock file changes but they're not allowed due to '--no-update-lock-file'"
        ));
        assert!(!needs_relock("error: attribute 'x' missing"));
    }
}
