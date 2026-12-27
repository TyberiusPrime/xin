//! `xin init` (D-74): set a project up for the graph program. Safe to run again, e.g. in a
//! fresh clone: it writes what is missing and never overwrites the program.

use std::path::Path;

use fs_err as fs;
use toml_edit::{Array, DocumentMut, Item, Table, Value as TomlValue};

use crate::{PROGRAM, PyError, Result};
use xin_store::{Pass, passed};

/// The example program (D-74): builds as written.
pub const EXAMPLE: &str = include_str!("../templates/xinfile.py");

/// The Python the graph program is written in.
const PYTHON: &str = "3.14";
/// Where editors find the `xin` stubs and the `xin.use` modules.
const PY_TREE: &str = ".xin/py";
/// Lines `.gitignore` gets: generated files. (`xin.lock` is committed, D-23.)
const IGNORED: &[&str] = &["/results/", "/results-*/", "/results@*/", "xin.json"];

/// What `xin init` did, as lines for the user, and what it warns about.
#[derive(Debug, Default)]
pub struct Report {
    pub done: Vec<String>,
    pub warnings: Vec<String>,
}

/// Set up the project at `dir` (created if missing).
pub fn init(dir: &Path) -> Result<Report> {
    let mut r = Report::default();
    fs::create_dir_all(dir).pass()?;
    let program = dir.join(PROGRAM);
    if program.exists() {
        r.done.push(format!("{PROGRAM}: kept"));
    } else {
        fs::write(&program, EXAMPLE).pass()?;
        r.done
            .push(format!("{PROGRAM}: an example (`xin build` runs it)"));
    }

    let path = dir.join("pyproject.toml");
    let old = match fs::read_to_string(&path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(passed(e)),
    };
    let (new, warnings) = pyproject(old.as_deref()).map_err(|why| PyError::Toml {
        path: path.clone(),
        why,
    })?;
    r.warnings
        .extend(warnings.into_iter().map(|w| format!("pyproject.toml: {w}")));
    match &old {
        Some(o) if *o == new => r.done.push("pyproject.toml: up to date".into()),
        Some(_) => {
            fs::write(&path, &new).pass()?;
            r.done
                .push("pyproject.toml: updated (type checkers and ruff)".into());
        }
        None => {
            fs::write(&path, &new).pass()?;
            r.done
                .push("pyproject.toml: written (type checkers and ruff)".into());
        }
    }

    let path = dir.join(".gitignore");
    let old = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(passed(e)),
    };
    let new = gitignore(&old);
    if new != old {
        fs::write(&path, &new).pass()?;
        r.done
            .push(format!(".gitignore: ignores {}", IGNORED.join(", ")));
    }

    crate::ignore_xin_dir(dir).pass()?;
    if crate::ensure_stubs(dir)? {
        r.done.push(format!(
            "{PY_TREE}/xin: stubs for editors and type checkers"
        ));
    }
    Ok(r)
}

/// `.gitignore` with the generated files added (those not listed already).
pub fn gitignore(old: &str) -> String {
    let have: Vec<&str> = old.lines().map(str::trim).collect();
    let missing: Vec<&str> = IGNORED
        .iter()
        .copied()
        .filter(|l| !have.contains(l))
        .collect();
    if missing.is_empty() {
        return old.to_owned();
    }
    let mut out = old.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("# xin: generated (xin.lock is not: commit it)\n");
    for l in missing {
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// `pyproject.toml` (or a new one) with what the graph program needs, formatting kept, and
/// the warnings. `Err` when a value it needs to change has an unexpected type.
pub fn pyproject(old: Option<&str>) -> Result<(String, Vec<String>), String> {
    let mut doc: DocumentMut = old
        .unwrap_or("")
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let mut warnings = Vec::new();
    if let Some(Item::Value(TomlValue::String(s))) =
        doc.get("project").and_then(|p| p.get("requires-python"))
    {
        let spec = s.value();
        if admits(spec, &[3, 14]) == Some(false) {
            warnings.push(format!(
                "requires-python = {spec:?} excludes Python {PYTHON}, which the graph program ({PROGRAM}) is \
                 checked with: the type checkers' settings below apply to the whole project"
            ));
        }
    }
    // ty
    let ty = table(&mut doc, &["tool", "ty", "environment"])?;
    add_to_array(ty, "extra-paths", &[PY_TREE])?;
    set_version(ty, "python-version", "tool.ty.environment", &mut warnings)?;
    // pyright (and basedpyright, which reads the same table)
    let pyright = table(&mut doc, &["tool", "pyright"])?;
    add_to_array(pyright, "extraPaths", &[PY_TREE])?;
    set_version(pyright, "pythonVersion", "tool.pyright", &mut warnings)?;
    // ruff: the loader's two rules (D-59), and t-strings in the program only
    let lint = table(&mut doc, &["tool", "ruff", "lint"])?;
    add_to_array(lint, "extend-select", &["ISC001", "ISC002", "B023"])?;
    let ignores = table(&mut doc, &["tool", "ruff", "lint", "per-file-ignores"])?;
    add_to_array(ignores, PROGRAM, &["E402", "E501"])?;
    let target = table(&mut doc, &["tool", "ruff", "per-file-target-version"])?;
    if target.get(PROGRAM).is_none() {
        target.insert(PROGRAM, toml_edit::value("py314"));
    }
    Ok((doc.to_string(), warnings))
}

/// The table at `path`, created (without a header of its own for the parents) if missing.
fn table<'a>(
    doc: &'a mut DocumentMut,
    path: &[&str],
) -> Result<&'a mut dyn toml_edit::TableLike, String> {
    let mut t: &mut dyn toml_edit::TableLike = doc.as_table_mut();
    for (i, key) in path.iter().enumerate() {
        if t.get(key).is_none() {
            let mut new = Table::new();
            // Parents only hold subtables: no `[tool]` header of their own.
            new.set_implicit(i + 1 < path.len());
            t.insert(key, Item::Table(new));
        }
        let at = path[..=i].join(".");
        t = t
            .get_mut(key)
            .and_then(Item::as_table_like_mut)
            .ok_or_else(|| format!("{at} is not a table"))?;
    }
    Ok(t)
}

/// Add `values` to the string array `key` (created if missing), each unless it is there.
fn add_to_array(
    t: &mut dyn toml_edit::TableLike,
    key: &str,
    values: &[&str],
) -> Result<(), String> {
    if t.get(key).is_none() {
        t.insert(key, toml_edit::value(Array::new()));
    }
    let Some(a) = t.get_mut(key).and_then(Item::as_array_mut) else {
        return Err(format!("{key} is not an array"));
    };
    for v in values {
        if !a.iter().any(|x| x.as_str() == Some(v)) {
            a.push(*v);
        }
    }
    Ok(())
}

/// Set the Python version `key` to 3.14, warning when it replaces another one.
fn set_version(
    t: &mut dyn toml_edit::TableLike,
    key: &str,
    at: &str,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    match t.get(key) {
        None => {}
        Some(Item::Value(TomlValue::String(s))) if s.value() == PYTHON => return Ok(()),
        Some(Item::Value(TomlValue::String(s))) => warnings.push(format!(
            "{at}.{key} was {:?}, now {PYTHON:?}: the graph program needs Python {PYTHON}",
            s.value()
        )),
        Some(_) => return Err(format!("{at}.{key} is not a string")),
    }
    t.insert(key, toml_edit::value(PYTHON));
    Ok(())
}

/// Does the version specifier `spec` (PEP 440, e.g. `>=3.10,<3.13`) admit a patch version of
/// `minor` (`[3, 14]`: 3.14.0, 3.14.1, …)? `None` if it isn't understood.
fn admits(spec: &str, minor: &[u64]) -> Option<bool> {
    for patch in 0..100 {
        if admits_exactly(spec, &[minor, &[patch]].concat())? {
            return Some(true);
        }
    }
    Some(false)
}

fn admits_exactly(spec: &str, version: &[u64]) -> Option<bool> {
    let cmp = |v: &[u64]| {
        let n = v.len().max(version.len());
        let at = |x: &[u64], i: usize| x.get(i).copied().unwrap_or(0);
        (0..n)
            .map(|i| at(version, i).cmp(&at(v, i)))
            .find(|o| o.is_ne())
            .unwrap_or(std::cmp::Ordering::Equal)
    };
    let prefix = |v: &[u64]| {
        version.iter().take(v.len()).eq(v.iter())
            || v.len() > version.len() && v[version.len()..].iter().all(|&x| x == 0)
    };
    let mut all = true;
    for clause in spec.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        let op_len = clause
            .find(|c: char| c.is_ascii_digit() || c.is_whitespace())
            .unwrap_or(clause.len());
        let (op, v) = clause.split_at(op_len);
        let v = v.trim();
        let (v, wildcard) = match v.strip_suffix(".*") {
            Some(v) => (v, true),
            None => (v, false),
        };
        let parts: Vec<u64> = v
            .split('.')
            .map(|p| p.parse().ok())
            .collect::<Option<_>>()?;
        use std::cmp::Ordering::*;
        let ok = match (op, wildcard) {
            (">=", false) => cmp(&parts) != Less,
            (">", false) => cmp(&parts) == Greater,
            ("<=", false) => cmp(&parts) != Greater,
            ("<", false) => cmp(&parts) == Less,
            ("==", false) | ("===", false) => cmp(&parts) == Equal,
            ("!=", false) => cmp(&parts) != Equal,
            ("==", true) => prefix(&parts),
            ("!=", true) => !prefix(&parts),
            ("~=", false) if parts.len() >= 2 => {
                cmp(&parts) != Less && prefix(&parts[..parts.len() - 1])
            }
            _ => return None,
        };
        all &= ok;
    }
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        let v = [3, 14];
        assert_eq!(admits(">=3.10", &v), Some(true));
        assert_eq!(admits(">=3.10,<3.13", &v), Some(false));
        assert_eq!(admits(">=3.15", &v), Some(false));
        assert_eq!(admits("~=3.12", &v), Some(true));
        assert_eq!(admits("~=3.12.1", &v), Some(false));
        assert_eq!(admits("==3.14.*", &v), Some(true));
        assert_eq!(admits("==3.13.*", &v), Some(false));
        assert_eq!(admits("!=3.14.*", &v), Some(false));
        assert_eq!(admits("<4", &v), Some(true));
        assert_eq!(admits("bogus", &v), None);
    }

    /// `requires-python` leaves Python 3.14 in if it leaves any 3.14.x in.
    #[test]
    fn a_patch_version_is_enough() {
        for yes in [
            ">=3.14.1",
            ">3.14",
            "!=3.14.0",
            "~=3.14.2",
            "==3.14.5",
            "===3.14.5",
            "<3.14.1",
            "<=3.14",
            "!=3.13",
            ">=3.10, <4,",
            "",
            "!=3.14.1.*",
        ] {
            assert_eq!(admits(yes, &[3, 14]), Some(true), "{yes}");
        }
        for no in [
            ">=3.14.3,<3.14.2",
            ">3.15",
            "<3.14",
            "<3.14.0",
            "<=3.13.9",
            "==3.13",
            "===3.13",
            "~=3.13.0",
            "!=3.14.*",
        ] {
            assert_eq!(admits(no, &[3, 14]), Some(false), "{no}");
        }
        for unknown in ["~=3", ">=3.x", "3.14", ">=3.14.*"] {
            assert_eq!(admits(unknown, &[3, 14]), None, "{unknown}");
        }
    }

    #[test]
    fn new_pyproject() {
        let (text, warnings) = pyproject(None).unwrap();
        assert!(warnings.is_empty());
        insta::assert_snapshot!(text, @r#"
        [tool.ty.environment]
        extra-paths = [".xin/py"]
        python-version = "3.14"

        [tool.pyright]
        extraPaths = [".xin/py"]
        pythonVersion = "3.14"

        [tool.ruff.lint]
        extend-select = ["ISC001", "ISC002", "B023"]

        [tool.ruff.lint.per-file-ignores]
        "xinfile.py" = ["E402", "E501"]

        [tool.ruff.per-file-target-version]
        "xinfile.py" = "py314"
        "#);
        // Again: nothing changes.
        assert_eq!(pyproject(Some(&text)).unwrap().0, text);
    }

    #[test]
    fn existing_pyproject_is_merged() {
        let old = r#"# my project
[project]
name = "analysis"
requires-python = ">=3.11,<3.13"

[tool.ruff]
line-length = 100  # wide

[tool.ruff.lint]
select = ["E", "F"]
extend-select = ["B023"]

[tool.ty.environment]
extra-paths = ["src"]
python-version = "3.12"
"#;
        let (text, warnings) = pyproject(Some(old)).unwrap();
        insta::assert_snapshot!(text, @r#"
        # my project
        [project]
        name = "analysis"
        requires-python = ">=3.11,<3.13"

        [tool.ruff]
        line-length = 100  # wide

        [tool.ruff.lint]
        select = ["E", "F"]
        extend-select = ["B023", "ISC001", "ISC002"]

        [tool.ruff.lint.per-file-ignores]
        "xinfile.py" = ["E402", "E501"]

        [tool.ruff.per-file-target-version]
        "xinfile.py" = "py314"

        [tool.ty.environment]
        extra-paths = ["src", ".xin/py"]
        python-version = "3.14"

        [tool.pyright]
        extraPaths = [".xin/py"]
        pythonVersion = "3.14"
        "#);
        insta::assert_debug_snapshot!(warnings, @r#"
        [
            "requires-python = \">=3.11,<3.13\" excludes Python 3.14, which the graph program (xinfile.py) is checked with: the type checkers' settings below apply to the whole project",
            "tool.ty.environment.python-version was \"3.12\", now \"3.14\": the graph program needs Python 3.14",
        ]
        "#);
        let (again, warnings) = pyproject(Some(&text)).unwrap();
        assert_eq!(again, text);
        assert_eq!(
            warnings.len(),
            1,
            "only requires-python is left: {warnings:?}"
        );
    }

    #[test]
    fn unexpected_types_are_errors() {
        let e = pyproject(Some("[tool.ty.environment]\nextra-paths = \".xin/py\"\n")).unwrap_err();
        assert_eq!(e, "extra-paths is not an array");
        let e = pyproject(Some("tool = 1\n")).unwrap_err();
        assert_eq!(e, "tool is not a table");
    }

    #[test]
    fn gitignore_lines() {
        insta::assert_snapshot!(gitignore(""), @"
        # xin: generated (xin.lock is not: commit it)
        /results/
        /results-*/
        /results@*/
        xin.json
        ");
        insta::assert_snapshot!(gitignore("target"), @"
        target
        # xin: generated (xin.lock is not: commit it)
        /results/
        /results-*/
        /results@*/
        xin.json
        ");
        let both = "xin.json\n/results/\n/results-*/\n/results@*/\n";
        assert_eq!(gitignore(both), both);
    }

    /// The example's nixpkgs is xin's own (D-74): a cache hit.
    #[test]
    fn example_uses_xins_nixpkgs() {
        let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../flake.lock");
        let Ok(lock) = fs::read_to_string(&lock) else {
            return;
        };
        let lock = xin_store::Value::decode_lenient(lock.as_bytes()).unwrap();
        let rev = |v: &xin_store::Value| -> Option<String> {
            let mut v = v;
            for k in ["nodes", "nixpkgs", "locked", "rev"] {
                let xin_store::Value::Object(o) = v else {
                    return None;
                };
                v = o.get(k)?;
            }
            match v {
                xin_store::Value::Str(s) => Some(s.clone()),
                _ => None,
            }
        };
        let rev = rev(&lock).expect("flake.lock has nixpkgs' rev");
        assert!(
            EXAMPLE.contains(&format!("github:NixOS/nixpkgs/{rev}\"")),
            "update the example's nixpkgs to {rev}"
        );
    }

    /// Parents get no header of their own, the table itself does.
    #[test]
    fn only_the_table_itself_gets_a_header() {
        let mut doc = DocumentMut::new();
        table(&mut doc, &["a", "b", "c"]).unwrap();
        assert_eq!(doc.to_string(), "[a.b.c]\n");
        let mut doc: DocumentMut = "a = 1\n".parse().unwrap();
        assert_eq!(
            table(&mut doc, &["a", "b"]).err().unwrap(),
            "a is not a table"
        );
    }

    #[test]
    fn gitignore_keeps_what_is_there() {
        let all = gitignore("");
        assert!(all.starts_with("# xin: generated"), "{all}");
        assert_eq!(gitignore(&all), all);
        assert_eq!(gitignore("x"), format!("x\n{all}"));
        assert_eq!(gitignore("x\n"), format!("x\n{all}"));
    }

    /// A file that is there but can't be read is an error, and stays as it is: it isn't missing.
    #[test]
    fn files_it_cannot_read_are_kept() {
        for name in ["pyproject.toml", ".gitignore"] {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join(name);
            fs::write(&p, b"# caf\xe9\n").unwrap();
            let e = init(d.path()).expect_err(name);
            assert!(format!("{e}").contains(name), "{e}");
            assert_eq!(fs::read(&p).unwrap(), b"# caf\xe9\n");
        }
    }
}
