//! Editors see a node's Python (D-102): after the program, the nodes `xin.project.editor` declared are
//! built into a view of their own, and `pyproject.toml` gets a pyright execution environment
//! per root, pointing at each output's `site-packages`.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use fs_err as fs;
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, TableLike, Value as TomlValue};
use xin_store::Value;
use xin_store::{Pass, passed};

use crate::{Host, IFD_GRAPH, Level, PyError, Result, field, get, str_field};

/// The export the editors' nodes are built in, and its view (a GC root, D-41).
pub const EDITOR_EXPORT: &str = "xin-editor";
pub const EDITOR_VIEW: &str = ".xin/views/xin-editor";
/// The roots whose `executionEnvironments` entries xin wrote: the next evaluation's to replace.
const MANAGED: &str = ".xin/editor.json";

/// One `xin.project.editor` declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Editor {
    pub root: String,
    pub job: String,
    pub output: String,
}

/// One execution environment, as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub root: String,
    pub extra_path: String,
    pub python_version: Option<String>,
}

/// The editors of the child's `done` message.
pub fn declared(done: &Value) -> Result<Vec<Editor>> {
    let Some(Value::Array(es)) = get(done, "editors") else {
        return Ok(Vec::new());
    };
    es.iter()
        .map(|e| {
            Ok(Editor {
                root: str_field(e, "root")?.to_owned(),
                job: str_field(e, "job")?.to_owned(),
                output: str_field(e, "output")?.to_owned(),
            })
        })
        .collect()
}

/// Build the editors' nodes of `graph` (the evaluated graph) and bring `pyproject.toml` in step.
/// A failed build is a warning: `pyproject.toml` stays as it was.
pub fn update(root: &Path, graph: &Value, editors: &[Editor], host: &mut dyn Host) -> Result<()> {
    let managed = read_managed(root)?;
    if editors.is_empty() {
        if !managed.is_empty() {
            apply(root, &managed, &[], host)?;
        }
        remove_view(root).pass()?;
        return write_managed(root, &[]);
    }
    let mut export: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for e in editors {
        export.entry(&e.job).or_default().insert(&e.output);
    }
    let mut g = graph.clone();
    if let Value::Object(o) = &mut g {
        let entries = export.iter().map(|(j, outs)| {
            (
                *j,
                Value::Array(outs.iter().map(|o| Value::str(*o)).collect()),
            )
        });
        o.insert(
            "exports".into(),
            Value::object([(EDITOR_EXPORT, Value::object(entries))]),
        );
    }
    let file = root.join(IFD_GRAPH);
    fs::write(&file, g.pretty()).pass()?;
    let jobs: Vec<&str> = export.keys().copied().collect();
    let built = host.editor(&jobs, &file);
    let _ = fs::remove_file(&file);
    if let Err(why) = built {
        host.message(Level::Warning, &format!("building the editors' environments failed ({why}): pyproject.toml is left as it was"));
        return Ok(());
    }
    let mut entries = Vec::new();
    for e in editors {
        let only_out = export[e.job.as_str()].iter().eq(["out"].iter());
        let link = root.join(EDITOR_VIEW).join(&e.job);
        let link = if only_out { link } else { link.join(&e.output) };
        match entry(root, e, &link) {
            Ok(x) => entries.push(x),
            Err(why) => {
                host.message(
                    Level::Warning,
                    &format!(
                        "editor for {}/: {why}: pyproject.toml is left as it was",
                        e.root
                    ),
                );
                return Ok(());
            }
        }
    }
    let entries = with_libraries(entries);
    apply(root, &managed, &entries, host)?;
    let roots: Vec<String> = entries.iter().map(|e| e.root.clone()).collect();
    write_managed(root, &roots)
}

/// `entries` and one more per environment, rooted at its own path: pyright applies an execution
/// environment by where a file is, and the environment's files (`pandas/__init__.py` importing
/// `pandas.core`) are outside the user's root. Without it, they resolve nothing, and what they
/// define is Unknown.
fn with_libraries(entries: Vec<Entry>) -> Vec<Entry> {
    let mut out = entries.clone();
    for e in entries {
        if !out.iter().any(|x| x.root == e.extra_path) {
            out.push(Entry {
                root: e.extra_path.clone(),
                ..e
            });
        }
    }
    out
}

/// An entry for an environment's own files ([`with_libraries`]), not one the user declared: its
/// root is a store path (a declared root can't be absolute or under `.xin`).
fn is_library(root: &str) -> bool {
    root.starts_with('/') || root.starts_with(".xin/")
}

/// The execution environment for `e`, whose output the view links at `link`.
fn entry(root: &Path, e: &Editor, link: &Path) -> Result<Entry, String> {
    let what = if e.output == "out" {
        e.job.clone()
    } else {
        format!("{}:{}", e.job, e.output)
    };
    let (path, real) = located(root, link).map_err(|err| format!("can't find {what}: {err}"))?;
    let (sub, version) = site_packages(&real).map_err(|err| format!("{what}: {err}"))?;
    let extra_path = match sub {
        Some(s) => format!("{path}/{s}"),
        None => path,
    };
    Ok(Entry {
        root: e.root.clone(),
        extra_path,
        python_version: version,
    })
}

/// The output's own path as `pyproject.toml` gets it (D-102), and where it really is: a Nix
/// path as it is; an object of the project store relative to the project; an object of another
/// store through the project store's glue stub, if there is one; else its absolute path.
fn located(root: &Path, link: &Path) -> io::Result<(String, PathBuf)> {
    let target = fs::read_link(link)?;
    if target.starts_with("/nix/store") {
        return Ok((target.to_string_lossy().into_owned(), target));
    }
    let real = fs::canonicalize(link)?;
    if let Ok(rel) = real.strip_prefix(root) {
        return Ok((rel.to_string_lossy().into_owned(), real));
    }
    let parts: Vec<String> = real
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if let [.., o, sh, hex] = parts.as_slice()
        && o == "o"
        && hex.starts_with(sh.as_str())
    {
        let stub = format!(".xin/store/o/{sh}/{hex}");
        if fs::symlink_metadata(root.join(&stub)).is_ok() {
            return Ok((stub, real));
        }
    }
    Ok((real.to_string_lossy().into_owned(), real))
}

/// `lib/python3.X/site-packages` in `dir` and its `3.X`; `(None, None)` if there is none (the
/// output is itself a directory of modules). Two such directories are an error.
fn site_packages(dir: &Path) -> Result<(Option<String>, Option<String>), String> {
    let lib = dir.join("lib");
    if !lib.is_dir() {
        return Ok((None, None));
    }
    let mut found = Vec::new();
    for e in fs::read_dir(&lib).map_err(|e| e.to_string())? {
        let name = e
            .map_err(|e| e.to_string())?
            .file_name()
            .to_string_lossy()
            .into_owned();
        let Some(version) = name.strip_prefix("python") else {
            continue;
        };
        let numeric = version.split('.').count() == 2
            && version
                .split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if numeric && lib.join(&name).join("site-packages").is_dir() {
            found.push((format!("lib/{name}/site-packages"), version.to_owned()));
        }
    }
    found.sort();
    match found.as_slice() {
        [] => Ok((None, None)),
        [(sub, v)] => Ok((Some(sub.clone()), Some(v.clone()))),
        more => Err(format!(
            "it has more than one site-packages ({}): which one is meant?",
            more.iter()
                .map(|(s, _)| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Write `entries` into `pyproject.toml`, replacing those of `managed` roots and of the roots
/// declared now, and say what changed.
fn apply(root: &Path, managed: &[String], entries: &[Entry], host: &mut dyn Host) -> Result<()> {
    let path = root.join("pyproject.toml");
    let old = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(passed(e)),
    };
    let (new, before) = pyproject(&old, managed, entries).map_err(|why| PyError::Toml {
        path: path.clone(),
        why,
    })?;
    if new == old {
        return Ok(());
    }
    fs::write(&path, &new).pass()?;
    for e in entries.iter().filter(|e| !is_library(&e.root)) {
        if before.get(&e.root) != Some(e) {
            host.note(&format!(
                "pyproject.toml: editors see {} in {}/",
                e.extra_path, e.root
            ));
        }
    }
    for r in managed.iter().filter(|r| !is_library(r)) {
        if !entries.iter().any(|e| &e.root == r) {
            host.note(&format!(
                "pyproject.toml: {r}/ no longer has an environment of its own"
            ));
        }
    }
    Ok(())
}

/// `pyproject.toml` (`old`) with the editors' execution environments, and the entries the
/// replaced ones were. Ours come first, deeper roots before their parents: pyright takes the
/// first entry whose root holds the file.
pub fn pyproject(
    old: &str,
    managed: &[String],
    entries: &[Entry],
) -> Result<(String, BTreeMap<String, Entry>), String> {
    let mut doc: DocumentMut = old
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let ours: BTreeSet<&str> = managed
        .iter()
        .map(String::as_str)
        .chain(entries.iter().map(|e| e.root.as_str()))
        .collect();
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by(|a, b| {
        depth(&b.root)
            .cmp(&depth(&a.root))
            .then(a.root.cmp(&b.root))
    });
    let mut before = BTreeMap::new();
    let has = doc
        .get("tool")
        .and_then(|t| t.get("pyright"))
        .and_then(|p| p.get("executionEnvironments"))
        .is_some();
    if !has && entries.is_empty() {
        return Ok((doc.to_string(), before));
    }
    let pyright = pyright_table(&mut doc)?;
    let key = "executionEnvironments";
    match pyright.get_mut(key) {
        None => {
            pyright.insert(key, Item::ArrayOfTables(ArrayOfTables::new()));
        }
        Some(Item::ArrayOfTables(_)) | Some(Item::Value(TomlValue::Array(_))) => {}
        Some(_) => return Err("tool.pyright.executionEnvironments is not an array".into()),
    }
    match pyright.get_mut(key).expect("there now") {
        Item::ArrayOfTables(aot) => {
            let mut kept = Vec::new();
            for t in aot.iter() {
                match root_of(t.get("root").and_then(Item::as_str)) {
                    Some(r) if ours.contains(r.as_str()) => {
                        before.insert(
                            r.clone(),
                            read_entry(
                                r,
                                t.get("extraPaths").and_then(Item::as_array),
                                t.get("pythonVersion").and_then(Item::as_str),
                            ),
                        );
                    }
                    _ => kept.push(t.clone()),
                }
            }
            let mut new = ArrayOfTables::new();
            for e in &sorted {
                new.push(table(e));
            }
            for t in kept {
                new.push(t);
            }
            if new.is_empty() {
                pyright.remove(key);
            } else {
                *aot = new;
            }
        }
        Item::Value(TomlValue::Array(arr)) => {
            let mut kept = Vec::new();
            for v in arr.iter() {
                let t = v.as_inline_table();
                match root_of(t.and_then(|t| t.get("root")).and_then(TomlValue::as_str)) {
                    Some(r) if ours.contains(r.as_str()) => {
                        let t = t.expect("has a root");
                        before.insert(
                            r.clone(),
                            read_entry(
                                r,
                                t.get("extraPaths").and_then(TomlValue::as_array),
                                t.get("pythonVersion").and_then(TomlValue::as_str),
                            ),
                        );
                    }
                    _ => kept.push(v.clone()),
                }
            }
            let mut new = Array::new();
            for e in &sorted {
                new.push(TomlValue::InlineTable(table(e).into_inline_table()));
            }
            for v in kept {
                new.push(v);
            }
            if new.is_empty() {
                pyright.remove(key);
            } else {
                *arr = new;
            }
        }
        _ => unreachable!("checked above"),
    }
    Ok((doc.to_string(), before))
}

/// `tool.pyright`, created if missing (without a `[tool]` header of its own); it may be
/// an inline one.
fn pyright_table(doc: &mut DocumentMut) -> Result<&mut dyn TableLike, String> {
    if doc.get("tool").is_none() {
        let mut t = Table::new();
        t.set_implicit(true);
        doc.insert("tool", Item::Table(t));
    }
    let tool = doc
        .get_mut("tool")
        .and_then(Item::as_table_like_mut)
        .ok_or("tool is not a table")?;
    if tool.get("pyright").is_none() {
        let mut t = Table::new();
        t.set_implicit(true);
        tool.insert("pyright", Item::Table(t));
    }
    tool.get_mut("pyright")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| "tool.pyright is not a table".into())
}

/// A root as written (`scripts/`, `./scripts`) as `xin.project.editor` normalizes it; an absolute
/// one (an environment's own files, [`with_libraries`]) stays absolute.
fn root_of(r: Option<&str>) -> Option<String> {
    let r = r?;
    let parts: Vec<&str> = r
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let top = if r.starts_with('/') { "/" } else { "" };
    Some(format!("{top}{}", parts.join("/")))
}

fn depth(root: &str) -> usize {
    root.split('/').count()
}

fn read_entry(root: String, extra: Option<&Array>, version: Option<&str>) -> Entry {
    let extra_path = extra
        .and_then(|a| a.iter().next())
        .and_then(TomlValue::as_str)
        .unwrap_or("")
        .to_owned();
    Entry {
        root,
        extra_path,
        python_version: version.map(str::to_owned),
    }
}

fn table(e: &Entry) -> Table {
    let mut t = Table::new();
    t.insert("root", toml_edit::value(e.root.as_str()));
    if let Some(v) = &e.python_version {
        t.insert("pythonVersion", toml_edit::value(v.as_str()));
    }
    let mut a = Array::new();
    a.push(e.extra_path.as_str());
    t.insert("extraPaths", toml_edit::value(a));
    t
}

fn read_managed(root: &Path) -> Result<Vec<String>> {
    let text = match fs::read(root.join(MANAGED)) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(passed(e)),
    };
    let v = Value::decode_lenient(&text).pass()?;
    match field(&v, "python")? {
        Value::Array(a) => Ok(a
            .iter()
            .filter_map(|x| {
                if let Value::Str(s) = x {
                    Some(s.clone())
                } else {
                    None
                }
            })
            .collect()),
        _ => Ok(Vec::new()),
    }
}

fn write_managed(root: &Path, roots: &[String]) -> Result<()> {
    let p = root.join(MANAGED);
    if roots.is_empty() {
        match fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(passed(e)),
        }
        return Ok(());
    }
    crate::ignore_xin_dir(root).pass()?;
    let v = Value::object([(
        "python",
        Value::Array(roots.iter().map(Value::str).collect()),
    )]);
    fs::write(&p, v.pretty()).pass()?;
    Ok(())
}

/// No editors: their view goes (links and directories only), so its objects are no longer roots.
fn remove_view(root: &Path) -> io::Result<()> {
    for suffix in ["", "-live", "-partial"] {
        match fs::remove_dir_all(root.join(format!("{EDITOR_VIEW}{suffix}"))) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(root: &str, path: &str, v: Option<&str>) -> Entry {
        Entry {
            root: root.into(),
            extra_path: path.into(),
            python_version: v.map(Into::into),
        }
    }

    #[test]
    fn writes_entries_deepest_first_and_keeps_the_users() {
        let old = "[tool.pyright]\nextraPaths = [\".xin/py\"]\n\n[[tool.pyright.executionEnvironments]]\nroot = \"mine\"\n";
        let entries = [
            e(
                "scripts",
                "/nix/store/x-env/lib/python3.12/site-packages",
                Some("3.12"),
            ),
            e("scripts/old", "lib", None),
        ];
        let (text, before) = pyproject(old, &[], &entries).unwrap();
        assert!(before.is_empty());
        assert_eq!(
            text,
            r#"[tool.pyright]
extraPaths = [".xin/py"]

[[tool.pyright.executionEnvironments]]
root = "scripts/old"
extraPaths = ["lib"]

[[tool.pyright.executionEnvironments]]
root = "scripts"
pythonVersion = "3.12"
extraPaths = ["/nix/store/x-env/lib/python3.12/site-packages"]

[[tool.pyright.executionEnvironments]]
root = "mine"
"#
        );
        // Again: the same text, and what was there.
        let (again, before) =
            pyproject(&text, &["scripts".into(), "scripts/old".into()], &entries).unwrap();
        assert_eq!(again, text);
        assert_eq!(before["scripts"], entries[0]);
        // No editors any more: ours go, the user's stays.
        let (gone, _) = pyproject(&text, &["scripts".into(), "scripts/old".into()], &[]).unwrap();
        assert_eq!(
            gone,
            "[tool.pyright]\nextraPaths = [\".xin/py\"]\n\n[[tool.pyright.executionEnvironments]]\nroot = \"mine\"\n"
        );
        // And without the user's, the key goes too.
        let (empty, _) = pyproject("[tool.pyright]\npythonVersion = \"3.14\"\n", &[], &[]).unwrap();
        assert_eq!(empty, "[tool.pyright]\npythonVersion = \"3.14\"\n");
    }

    #[test]
    fn inline_arrays_and_a_declared_root_replaces_the_users() {
        let old = "[tool.pyright]\nexecutionEnvironments = [{ root = \"./scripts/\" }, { root = \"other\" }]\n";
        let (text, before) = pyproject(old, &[], &[e("scripts", "p", Some("3.11"))]).unwrap();
        assert_eq!(before["scripts"], e("scripts", "", None));
        assert_eq!(
            text,
            "[tool.pyright]\nexecutionEnvironments = [{ root = \"scripts\", pythonVersion = \"3.11\", extraPaths = [\"p\"] }, { root = \"other\" }]\n"
        );
    }

    #[test]
    fn environments_get_an_entry_of_their_own() {
        let p = "/nix/store/x-env/lib/python3.12/site-packages";
        let out = with_libraries(vec![
            e("a", p, Some("3.12")),
            e("b", p, Some("3.12")),
            e("c", "m", None),
        ]);
        assert_eq!(out[3..], [e(p, p, Some("3.12")), e("m", "m", None)]);
        assert!(is_library(p) && is_library(".xin/store/o/ab/abcd") && !is_library("scripts"));
    }

    /// The entry of an environment's own files has an absolute root: it is found again too.
    #[test]
    fn an_environments_own_entry_is_replaced() {
        let old = "/nix/store/x-env/lib/python3.12/site-packages";
        let new = "/nix/store/y-env/lib/python3.12/site-packages";
        let entries = |p| with_libraries(vec![e("scripts", p, Some("3.12"))]);
        let managed = ["scripts".to_owned(), old.to_owned()];
        let (text, _) = pyproject("", &[], &entries(old)).unwrap();
        let (again, before) = pyproject(&text, &managed, &entries(old)).unwrap();
        assert_eq!(again, text);
        assert_eq!(before[old], entries(old)[1]);
        // Another environment: nothing of the old one stays.
        let (text, _) = pyproject(&text, &managed, &entries(new)).unwrap();
        assert_eq!(text, pyproject("", &[], &entries(new)).unwrap().0);
    }

    /// `pyright = {..}` is a table too, as `xin init` takes it.
    #[test]
    fn an_inline_pyright_table() {
        let old = "[tool]\npyright = { pythonVersion = \"3.14\" }\n";
        let entries = [e("a", "p", None)];
        let (text, _) = pyproject(old, &[], &entries).unwrap();
        let env = "executionEnvironments = [{ root = \"a\", extraPaths = [\"p\"] }]";
        assert_eq!(
            text,
            format!("[tool]\npyright = {{ pythonVersion = \"3.14\" , {env} }}\n")
        );
        let (again, before) = pyproject(&text, &["a".into()], &entries).unwrap();
        assert_eq!((again, &before["a"]), (text, &entries[0]));
    }

    #[test]
    fn a_new_pyproject() {
        let (text, _) = pyproject("", &[], &[e("a", "p", None)]).unwrap();
        assert_eq!(
            text,
            "[[tool.pyright.executionEnvironments]]\nroot = \"a\"\nextraPaths = [\"p\"]\n"
        );
    }

    #[test]
    fn finds_site_packages() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(site_packages(d.path()).unwrap(), (None, None));
        fs::create_dir_all(d.path().join("lib/python3.12/site-packages")).unwrap();
        fs::create_dir_all(d.path().join("lib/pkgconfig")).unwrap();
        assert_eq!(
            site_packages(d.path()).unwrap(),
            (
                Some("lib/python3.12/site-packages".into()),
                Some("3.12".into())
            )
        );
        fs::create_dir_all(d.path().join("lib/python3.13/site-packages")).unwrap();
        insta::assert_snapshot!(site_packages(d.path()).unwrap_err().replace(&d.path().display().to_string(), "[dir]"), @"it has more than one site-packages (lib/python3.12/site-packages, lib/python3.13/site-packages): which one is meant?");
    }

    #[test]
    fn locates_outputs() {
        let d = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(d.path()).unwrap();
        let obj = root.join(".xin/store/o/ab/abcd");
        fs::create_dir_all(&obj).unwrap();
        fs::create_dir_all(root.join("v")).unwrap();
        fs_err::os::unix::fs::symlink("../.xin/store/o/ab/abcd", root.join("v/env")).unwrap();
        assert_eq!(
            located(&root, &root.join("v/env")).unwrap().0,
            ".xin/store/o/ab/abcd"
        );
        // In another store, with a glue stub in the project's.
        let other = tempfile::tempdir().unwrap();
        let elsewhere = fs::canonicalize(other.path()).unwrap().join("o/cd/cdef");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(root.join(".xin/store/o/cd")).unwrap();
        fs_err::os::unix::fs::symlink(&elsewhere, root.join(".xin/store/o/cd/cdef")).unwrap();
        fs_err::os::unix::fs::symlink(&elsewhere, root.join("v/shared")).unwrap();
        assert_eq!(
            located(&root, &root.join("v/shared")).unwrap().0,
            ".xin/store/o/cd/cdef"
        );
        // A Nix path, as it is.
        fs_err::os::unix::fs::symlink("/nix/store/aaaa-env", root.join("v/nix")).unwrap();
        assert_eq!(
            located(&root, &root.join("v/nix")).unwrap().0,
            "/nix/store/aaaa-env"
        );
    }

    /// `lib/python3.X/site-packages` only: a name that isn't a version, or without
    /// `site-packages`, doesn't count.
    #[test]
    fn only_a_python_version_has_site_packages() {
        let d = tempfile::tempdir().unwrap();
        let d = d.path();
        assert_eq!(site_packages(d).unwrap(), (None, None));
        for other in [
            "python3",
            "python3.",
            "python3.x",
            "python3.1.4",
            "pythonx.y",
            "perl5.4",
        ] {
            fs::create_dir_all(d.join("lib").join(other).join("site-packages")).unwrap();
        }
        fs::create_dir_all(d.join("lib/python3.12")).unwrap();
        assert_eq!(site_packages(d).unwrap(), (None, None));
        fs::create_dir_all(d.join("lib/python3.14/site-packages")).unwrap();
        assert_eq!(
            site_packages(d).unwrap(),
            (
                Some("lib/python3.14/site-packages".into()),
                Some("3.14".into())
            )
        );
        fs::create_dir_all(d.join("lib/python3.12/site-packages")).unwrap();
        assert_eq!(
            site_packages(d).unwrap_err(),
            "it has more than one site-packages (lib/python3.12/site-packages, lib/python3.14/site-packages): which one is meant?"
        );
    }

    /// An environment that can't be found is named by its job, and its output unless `out`.
    #[test]
    fn names_the_output_it_cannot_find() {
        let d = tempfile::tempdir().unwrap();
        for (output, want) in [("out", "can't find env: "), ("dev", "can't find env:dev: ")] {
            let e = Editor {
                root: "scripts".into(),
                job: "env".into(),
                output: output.into(),
            };
            let err = entry(d.path(), &e, &d.path().join("no")).unwrap_err();
            assert!(err.starts_with(want), "{err}");
        }
    }

    struct Notes(Vec<String>);

    impl Host for Notes {
        fn nest(&mut self, _: &str, _: &Path, _: &str) -> crate::Nested {
            unreachable!()
        }
        fn ifd_asked(&mut self, _: &[&str]) {
            unreachable!()
        }
        fn editor(&mut self, _: &[&str], _: &Path) -> Result<(), String> {
            unreachable!()
        }
        fn note(&mut self, text: &str) {
            self.0.push(text.into());
        }
        fn output(&mut self, _: &str, _: bool) {
            unreachable!()
        }
        fn message(&mut self, _: Level, _: &str) {
            unreachable!()
        }
    }

    /// What changed is said once; a file that can't be read isn't taken for a missing one.
    #[test]
    fn says_what_changed_and_keeps_what_it_cannot_read() {
        let d = tempfile::tempdir().unwrap();
        let d = d.path();
        let mut n = Notes(Vec::new());
        let entries = [e("a", ".xin/x", Some("3.14")), e("b", ".xin/y", None)];
        let managed = ["a".to_owned(), "b".to_owned()];
        apply(d, &[], &entries, &mut n).unwrap();
        assert_eq!(
            std::mem::take(&mut n.0),
            [
                "pyproject.toml: editors see .xin/x in a/",
                "pyproject.toml: editors see .xin/y in b/"
            ]
        );
        apply(d, &managed, &entries, &mut n).unwrap();
        assert!(n.0.is_empty(), "{:?}", n.0);
        apply(d, &managed, &entries[..1], &mut n).unwrap();
        assert_eq!(
            n.0,
            ["pyproject.toml: b/ no longer has an environment of its own"]
        );
        let p = d.join("pyproject.toml");
        fs::write(&p, b"# \xff\n").unwrap();
        assert!(apply(d, &managed, &entries, &mut n).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"# \xff\n");

        // The list of managed roots: none if missing; anything but a file there is an error.
        assert!(read_managed(d).unwrap().is_empty());
        write_managed(d, &[]).unwrap();
        write_managed(d, &managed).unwrap();
        assert_eq!(read_managed(d).unwrap(), managed);
        write_managed(d, &[]).unwrap();
        assert!(!d.join(MANAGED).exists());
        fs::create_dir_all(d.join(MANAGED).join("x")).unwrap();
        assert!(read_managed(d).is_err());
        assert!(write_managed(d, &[]).is_err());

        // The view: its links go, all three of them.
        remove_view(d).unwrap();
        for suffix in ["", "-live", "-partial"] {
            fs::create_dir_all(d.join(format!("{EDITOR_VIEW}{suffix}/x"))).unwrap();
        }
        remove_view(d).unwrap();
        for suffix in ["", "-live", "-partial"] {
            assert!(!d.join(format!("{EDITOR_VIEW}{suffix}")).exists());
        }
        fs::write(d.join(EDITOR_VIEW), "a file").unwrap();
        assert!(remove_view(d).is_err());
    }
}
