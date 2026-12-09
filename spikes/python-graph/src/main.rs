//! Spike (D-59): a Python program generates `xin.json`. See README.md.
//!
//! `xin-py-spike [--watch] <project dir>`: runs `<project>/main.py` and writes `<project>/xin.json`.
//! `xin-py-spike --stubs <dir>`: writes `<dir>/xin/__init__.pyi`, the library's public API with
//! types and docstrings (also done for every project, into `.xin/py/`).
//!
//! The parent (this process) starts a child in bwrap: the project and the Nix store read-only,
//! no network, a cleared environment. The child embeds Python through pyo3, with an isolated
//! configuration (fixed hash seed, no site, no `PYTHON*` variables), and runs `xin._run.main`.
//! Child and parent talk over the child's stdin/stdout: length-prefixed JSON messages.
//! - `read`: data IFD. The parent builds the requested jobs with one `xin build` (one IFD
//!   round, as in the Rune spike) and answers with the files' contents.
//! - `use`: code from a node's output. The same, for one job; the answer is the output's path.
//! - `done`: the graph, the files that made it, the modules for the `.xin/py/` tree, timings.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pyo3::prelude::*;
use serde_json::{Value as J, json};

const PY_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/py");

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--child") {
        child(&args[2], &args[3]);
    }
    if args.get(1).map(String::as_str) == Some("--stubs") {
        let Some(dir) = args.get(2) else {
            eprintln!("usage: xin-py-spike --stubs <dir>");
            std::process::exit(2);
        };
        stubs(dir);
    }
    let (watch, dir) = match args.get(1).map(String::as_str) {
        Some("--watch") => (true, args.get(2)),
        _ => (false, args.get(1)),
    };
    let Some(dir) = dir else {
        eprintln!("usage: xin-py-spike [--watch] <project dir>");
        std::process::exit(2);
    };
    let dir = std::fs::canonicalize(dir).expect("project dir");
    if !watch {
        let ok = evaluate(&dir).is_some();
        std::process::exit(if ok { 0 } else { 1 });
    }
    watch_loop(&dir);
}

// ---------------------------------------------------------------- messages

fn send(w: &mut impl Write, v: &J) -> std::io::Result<()> {
    let b = serde_json::to_vec(v)?;
    w.write_all(&(b.len() as u32).to_le_bytes())?;
    w.write_all(&b)?;
    w.flush()
}

fn recv(r: &mut impl Read) -> std::io::Result<Option<J>> {
    let mut n = [0u8; 4];
    match r.read_exact(&mut n) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut b = vec![0u8; u32::from_le_bytes(n) as usize];
    r.read_exact(&mut b)?;
    Ok(Some(serde_json::from_slice(&b)?))
}

// ---------------------------------------------------------------- the parent

struct Outcome {
    made_from: Vec<PathBuf>,
}

/// One evaluation: start the child, serve its requests, write `xin.json`.
fn evaluate(dir: &Path) -> Option<Outcome> {
    let t0 = Instant::now();
    let exe = std::env::current_exe().expect("own path");
    let main_py = dir.join("main.py");
    let s = |p: &Path| p.to_str().expect("utf-8 path").to_owned();
    let mut cmd = Command::new("bwrap");
    cmd.args(["--unshare-all", "--die-with-parent", "--clearenv"])
        .args(["--ro-bind", "/nix/store", "/nix/store"])
        .args(["--ro-bind", &s(dir), &s(dir)])
        .args(["--ro-bind", PY_DIR, PY_DIR])
        .args(["--ro-bind", &s(&exe), &s(&exe)])
        .args(["--proc", "/proc", "--dev", "/dev", "--chdir", &s(dir)])
        .arg(&exe)
        .args(["--child", &s(dir), &s(&main_py)])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut ch = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("can't start bwrap: {e}");
            return None;
        }
    };
    let mut to = ch.stdin.take().unwrap();
    let mut from = ch.stdout.take().unwrap();
    let (mut rounds, mut t_ifd) = (0, Duration::ZERO);
    let mut outcome = None;
    loop {
        let msg = match recv(&mut from) {
            Ok(Some(m)) => m,
            Ok(None) => break,
            Err(e) => {
                eprintln!("protocol error: {e}");
                break;
            }
        };
        match msg["t"].as_str() {
            Some("read") => {
                let t = Instant::now();
                let reqs = msg["reqs"].as_array().cloned().unwrap_or_default();
                // Reads of ingest and reference nodes need no build: their content is the file
                // at their path now, which is what the build then ingests (or checks against
                // the pin). Only the rest need an IFD round.
                let leaf = |job: &str| -> Option<PathBuf> {
                    let n = &msg["graph"]["nodes"][job];
                    matches!(n["kind"].as_str(), Some("ingest" | "reference")).then(|| dir.join(n["drv"]["path"].as_str().unwrap_or("")))
                };
                let wanted: Vec<(&str, &str)> = reqs
                    .iter()
                    .filter_map(|r| Some((r["job"].as_str()?, r["output"].as_str()?)))
                    .filter(|(job, _)| leaf(job).is_none())
                    .collect();
                let ok = wanted.is_empty() || {
                    rounds += 1;
                    xin_build(dir, &msg["graph"], &wanted, rounds)
                };
                let answers: Vec<J> = reqs
                    .iter()
                    .map(|r| {
                        let (job, out, path) = (r["job"].as_str().unwrap(), r["output"].as_str().unwrap(), r["path"].as_str().unwrap());
                        let base = match leaf(job) {
                            Some(src) => src,
                            None if !ok => return json!({"err": format!("building {job} for xin.read failed")}),
                            None => ifd_path(dir, &wanted, job, out),
                        };
                        let p = if path.is_empty() { base } else { base.join(path) };
                        if r["ls"].as_bool() == Some(true) {
                            // A listing (D-67): the names, sorted.
                            return match std::fs::read_dir(&p) {
                                Ok(it) => {
                                    let mut names: Vec<String> =
                                        it.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                                    names.sort();
                                    json!({"ok": names})
                                }
                                Err(e) => json!({"err": format!("xin.ls {job}:{out} {path:?}: {e}")}),
                            };
                        }
                        match std::fs::read_to_string(&p) {
                            Ok(s) => json!({"ok": s}),
                            Err(e) => json!({"err": format!("xin.read {job}:{out} {path:?}: {e}")}),
                        }
                    })
                    .collect();
                t_ifd += t.elapsed();
                if send(&mut to, &json!({"answers": answers})).is_err() {
                    break;
                }
            }
            Some("use") => {
                rounds += 1;
                let t = Instant::now();
                let (job, out) = (msg["job"].as_str().unwrap(), msg["output"].as_str().unwrap());
                let reply = if xin_build(dir, &msg["graph"], &[(job, out)], rounds) {
                    let p = ifd_path(dir, &[(job, out)], job, out);
                    json!({"path": p.to_str().unwrap()})
                } else {
                    json!({"err": format!("building {job} for xin.use failed")})
                };
                t_ifd += t.elapsed();
                if send(&mut to, &reply).is_err() {
                    break;
                }
            }
            Some("done") => {
                let made_from: Vec<PathBuf> =
                    msg["made_from"].as_array().unwrap().iter().map(|p| PathBuf::from(p.as_str().unwrap())).collect();
                let rel: Vec<String> =
                    made_from.iter().map(|p| p.strip_prefix(dir).unwrap_or(p).display().to_string()).collect();
                // What the graph was made from: `xin build` keeps these files in the snapshot (D-66).
                let mut g = msg["graph"].clone();
                g["sources"] = serde_json::json!(rel);
                let graph = serde_json::to_string_pretty(&g).unwrap() + "\n";
                std::fs::write(dir.join("xin.json"), graph).expect("write xin.json");
                let _ = std::fs::remove_file(dir.join(".xin-ifd.json"));
                py_tree(dir, msg["modules"].as_array().map(Vec::as_slice).unwrap_or_default());
                let tm = &msg["times"];
                let wall = t0.elapsed();
                eprintln!(
                    "xin.json: {} nodes; {:.0} ms wall ({:.0} ms without IFD builds): interpreter {:.1} ms, \
                     import xin {:.1} ms, evaluate {:.1} ms; {rounds} IFD round(s), {:.2} s in xin build",
                    msg["graph"]["nodes"].as_object().map_or(0, |n| n.len()),
                    wall.as_secs_f64() * 1e3,
                    (wall - t_ifd).as_secs_f64() * 1e3,
                    tm["init_ms"].as_f64().unwrap_or(0.0),
                    tm["import_ms"].as_f64().unwrap_or(0.0),
                    tm["eval_ms"].as_f64().unwrap_or(0.0),
                    t_ifd.as_secs_f64()
                );
                eprintln!("made from: {}", rel.join(", "));
                outcome = Some(Outcome { made_from });
            }
            other => eprintln!("unknown message {other:?}"),
        }
    }
    drop(to);
    let st = ch.wait().expect("wait for child");
    if !st.success() {
        return None;
    }
    outcome
}

/// The export an IFD round builds (D-61), and its view: the outputs that were asked for. A view
/// of its own, so the user's views stay as they are.
const IFD_EXPORT: &str = "xin-ifd";
const IFD_VIEW: &str = "xin-results-xin-ifd";

/// The outputs an IFD round exports, by job.
fn ifd_export<'a>(wanted: &[(&'a str, &'a str)]) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut export: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (j, o) in wanted {
        export.entry(j).or_default().insert(o);
    }
    export
}

/// Where `job:out` is in the IFD view: at the job id if the job exports only `out` (D-61).
fn ifd_path(dir: &Path, wanted: &[(&str, &str)], job: &str, out: &str) -> PathBuf {
    let base = dir.join(IFD_VIEW).join(job);
    if ifd_export(wanted)[job].iter().eq(["out"].iter()) { base } else { base.join(out) }
}

/// One IFD round: write the graph so far with an export of the wanted outputs, build it.
fn xin_build(dir: &Path, graph: &J, wanted: &[(&str, &str)], round: usize) -> bool {
    let export = ifd_export(wanted);
    eprintln!("── IFD round {round}: building {}", export.keys().copied().collect::<Vec<_>>().join(", "));
    let mut graph = graph.clone();
    graph["exports"] = json!({IFD_EXPORT: export});
    let text = serde_json::to_string_pretty(&graph).unwrap() + "\n";
    std::fs::write(dir.join(".xin-ifd.json"), text).expect("write .xin-ifd.json");
    let xin = std::env::var("XIN").unwrap_or_else(|_| "xin".into());
    let out = Command::new(xin).current_dir(dir).args(["build", "-f", ".xin-ifd.json", IFD_EXPORT]).output();
    match out {
        Ok(o) if o.status.success() => true,
        Ok(o) => {
            eprintln!("── IFD round {round}: xin build failed:\n{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            false
        }
        Err(e) => {
            eprintln!("── IFD round {round}: can't run xin: {e}");
            false
        }
    }
}

/// `.xin/py/`: what language servers need to resolve `import` after `xin.use` (D-59): stubs
/// of the `xin` package (its public API, not its source) and every module the evaluation used,
/// as symlinks.
fn py_tree(dir: &Path, modules: &[J]) {
    let tree = dir.join(".xin/py");
    std::fs::create_dir_all(&tree).expect("create .xin/py");
    // Generated, like the store next to it: out of git and jj (as `xin build` does, D-66).
    let ignore = dir.join(".xin/.gitignore");
    if !ignore.exists() {
        let _ = std::fs::write(&ignore, "# Written by xin: everything here is generated.\n*\n");
    }
    for e in std::fs::read_dir(&tree).expect("read .xin/py").flatten() {
        let p = e.path();
        if e.file_name() != "xin" || p.is_symlink() {
            let _ = std::fs::remove_file(&p);
        }
    }
    if stubs_stale(&tree.join("xin/__init__.pyi")) {
        let t = Instant::now();
        let exe = std::env::current_exe().expect("own path");
        match Command::new(exe).arg("--stubs").arg(&tree).status() {
            Ok(s) if s.success() => eprintln!("stubs: .xin/py/xin/__init__.pyi ({:.0} ms)", t.elapsed().as_secs_f64() * 1e3),
            _ => eprintln!("stubs: writing .xin/py/xin failed"),
        }
    }
    let link = |target: &Path, name: &str| {
        let _ = std::os::unix::fs::symlink(target, tree.join(name));
    };
    for m in modules {
        let (name, path) = (m["name"].as_str().unwrap(), Path::new(m["path"].as_str().unwrap()));
        if path.is_dir() {
            link(path, name);
        } else {
            link(path, &format!("{name}.py"));
        }
    }
}

/// Stubs are rewritten when the binary or the library's source is newer than they are.
fn stubs_stale(stub: &Path) -> bool {
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(have) = mtime(stub) else { return true };
    let exe = std::env::current_exe().ok();
    let lib = std::fs::read_dir(Path::new(PY_DIR).join("xin")).into_iter().flatten().flatten().map(|e| e.path());
    exe.into_iter().chain(lib).any(|p| mtime(&p).is_some_and(|t| t > have))
}

/// `--stubs <dir>`: the embedded interpreter writes the stubs (no sandbox: it writes files).
fn stubs(dir: &str) -> ! {
    pyo3::append_to_inittab!(_xin);
    init_python();
    let r = Python::attach(|py| -> PyResult<String> {
        py.import("sys")?.getattr("path")?.call_method1("insert", (0, PY_DIR))?;
        py.import("xin._stubs")?.call_method1("write", (dir,))?.extract()
    });
    match r {
        Ok(_) => std::process::exit(0),
        Err(e) => {
            Python::attach(|py| e.print(py));
            std::process::exit(1)
        }
    }
}

fn watch_loop(dir: &Path) {
    use inotify::{Inotify, WatchMask};
    let mut last: Vec<PathBuf> = vec![dir.join("main.py")];
    loop {
        if let Some(o) = evaluate(dir) {
            last = o.made_from;
        }
        // Wait for a change to one of the files that made the graph. A failed evaluation keeps
        // watching what the last good one was made from, plus main.py.
        let mut ino = Inotify::init().expect("inotify");
        let mut dirs: Vec<&Path> = last.iter().filter_map(|p| p.parent()).collect();
        dirs.push(dir);
        dirs.sort();
        dirs.dedup();
        for d in &dirs {
            let _ = ino.watches().add(d, WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO | WatchMask::CREATE);
        }
        let names: Vec<PathBuf> = last.iter().cloned().chain([dir.join("main.py")]).collect();
        let mut buf = [0u8; 4096];
        'wait: loop {
            let evs = ino.read_events_blocking(&mut buf).expect("inotify read");
            for e in evs {
                if let Some(n) = e.name {
                    // Which directory? Compare by name only: good enough for the spike.
                    if names.iter().any(|p| p.file_name() == Some(n)) {
                        break 'wait;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20)); // editors write in several steps
        eprintln!("──────── change detected, re-evaluating");
    }
}

// ---------------------------------------------------------------- the child

/// The protocol pipe: the child's original stdin and stdout. Python's own stdout goes to stderr.
static PROTO: Mutex<Option<(File, File)>> = Mutex::new(None);

fn child(project: &str, main_py: &str) -> ! {
    let t0 = Instant::now();
    unsafe {
        let pin = libc::dup(0);
        let pout = libc::dup(1);
        libc::dup2(2, 1);
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
        libc::dup2(null, 0);
        *PROTO.lock().unwrap() = Some((File::from_raw_fd(pin), File::from_raw_fd(pout)));
    }
    pyo3::append_to_inittab!(_xin);
    init_python();
    let init_ms = t0.elapsed().as_secs_f64() * 1e3;
    let code = Python::attach(|py| -> PyResult<i32> {
        py.import("sys")?.getattr("path")?.call_method1("insert", (0, PY_DIR))?;
        let t = Instant::now();
        let run = py.import("xin._run")?;
        let import_ms = t.elapsed().as_secs_f64() * 1e3;
        run.call_method1("main", (project, main_py, init_ms, import_ms))?.extract()
    });
    let code = code.unwrap_or_else(|e| {
        Python::attach(|py| e.print(py));
        1
    });
    std::process::exit(code);
}

/// Initialise CPython from an isolated configuration: nothing from the environment, a fixed hash
/// seed, no site packages, no bytecode written (D-59, the determinism table).
fn init_python() {
    use pyo3::ffi;
    unsafe {
        let mut pre: ffi::PyPreConfig = std::mem::zeroed();
        ffi::PyPreConfig_InitIsolatedConfig(&mut pre);
        pre.utf8_mode = 1;
        check(ffi::Py_PreInitialize(&pre));
        let mut cfg: ffi::PyConfig = std::mem::zeroed();
        ffi::PyConfig_InitIsolatedConfig(&mut cfg);
        cfg.use_hash_seed = 1;
        cfg.hash_seed = 0;
        cfg.site_import = 0;
        cfg.user_site_directory = 0;
        cfg.write_bytecode = 0;
        cfg.install_signal_handlers = 1;
        let home = std::ffi::CString::new(env!("XIN_PY_HOME")).unwrap();
        check(ffi::PyConfig_SetBytesString(&mut cfg, &mut cfg.home, home.as_ptr()));
        check(ffi::Py_InitializeFromConfig(&cfg));
        ffi::PyConfig_Clear(&mut cfg);
    }
}

unsafe fn check(st: pyo3::ffi::PyStatus) {
    if unsafe { pyo3::ffi::PyStatus_Exception(st) } != 0 {
        let msg = if st.err_msg.is_null() {
            "?".into()
        } else {
            unsafe { std::ffi::CStr::from_ptr(st.err_msg) }.to_string_lossy().into_owned()
        };
        eprintln!("can't initialise Python: {msg}");
        std::process::exit(1);
    }
}

/// The host functions (D-59). The graph logic that is easier in Python is in `py/xin/`.
#[pymodule]
mod _xin {
    use super::*;
    use pyo3::exceptions::{PyRuntimeError, PyValueError};

    /// Send a message to the parent and wait for its answer (JSON text both ways). Releases the
    /// interpreter while waiting.
    #[pyfunction]
    fn request(py: Python<'_>, msg: &str) -> PyResult<String> {
        let v: J = serde_json::from_str(msg).map_err(|e| PyValueError::new_err(e.to_string()))?;
        py.detach(|| {
            let mut g = PROTO.lock().unwrap();
            let (r, w) = g.as_mut().ok_or_else(|| PyRuntimeError::new_err("no parent"))?;
            super::send(w, &v).map_err(|e| PyRuntimeError::new_err(format!("parent: {e}")))?;
            match recv(r) {
                Ok(Some(a)) => Ok(a.to_string()),
                Ok(None) => Err(PyRuntimeError::new_err("parent went away")),
                Err(e) => Err(PyRuntimeError::new_err(format!("parent: {e}"))),
            }
        })
    }

    /// Send a message that has no answer.
    #[pyfunction]
    fn send(msg: &str) -> PyResult<()> {
        let v: J = serde_json::from_str(msg).map_err(|e| PyValueError::new_err(e.to_string()))?;
        let mut g = PROTO.lock().unwrap();
        let (_, w) = g.as_mut().ok_or_else(|| PyRuntimeError::new_err("no parent"))?;
        super::send(w, &v).map_err(|e| PyRuntimeError::new_err(format!("parent: {e}")))
    }

    /// Validate one node of the graph format (`docs/graph_format.md`). Raises ValueError with
    /// a message naming the field.
    #[pyfunction]
    fn check_node(id: &str, node: &str) -> PyResult<()> {
        let v: J = serde_json::from_str(node).map_err(|e| PyValueError::new_err(e.to_string()))?;
        super::check_node(id, &v).map_err(PyValueError::new_err)
    }
}

// ---------------------------------------------------------------- validation

fn seg_ok(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}
pub fn job_id_ok(s: &str) -> bool {
    s.split('/').all(seg_ok)
}
fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}
fn label_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn check_ref(what: &str, v: &J) -> Result<(), String> {
    match v.as_str() {
        Some(s) if s.starts_with("oh_") || s.starts_with("/nix/store/") => Ok(()),
        Some(s) => {
            let (job, out) = s.split_once(':').unwrap_or((s, "out"));
            if !job_id_ok(job) {
                return Err(format!("{what}: {job:?} is not a job id"));
            }
            if !name_ok(out) {
                return Err(format!("{what}: {out:?} is not an output name"));
            }
            Ok(())
        }
        None => Err(format!("{what}: expected a reference, got {v}")),
    }
}

fn fields(what: &str, v: &J, allowed: &[&str]) -> Result<(), String> {
    let o = v.as_object().ok_or(format!("{what} must be an object"))?;
    for k in o.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!("{what}: unknown field {k:?} (known: {})", allowed.join(", ")));
        }
    }
    Ok(())
}

fn check_node(id: &str, n: &J) -> Result<(), String> {
    if !job_id_ok(id) {
        return Err(format!("{id:?} is not a job id: `/`-separated segments of [A-Za-z0-9._+-]"));
    }
    let kind = n["kind"].as_str().unwrap_or("");
    let drv = &n["drv"];
    let (d, m): (&[&str], &[&str]) = match kind {
        "build" => (&["script", "argv", "base", "inputs", "path", "outputs", "env", "salt", "list_env"], &["resources", "store", "group", "trace"]),
        "ingest" | "reference" => (&["path"], &[]),
        "nix" => (&["flake", "attr", "expr"], &[]),
        "fetch" => (&["url", "git", "sha256", "unpack", "strip", "rev", "submodules"], &[]),
        _ => return Err(format!("unknown kind {kind:?}")),
    };
    fields("drv", drv, d)?;
    if !n["meta"].is_null() {
        fields("meta", &n["meta"], m)?;
    }
    match kind {
        "build" => {
            if drv["script"].is_null() == drv["argv"].is_null() {
                return Err("a build needs exactly one of `script` and `argv`".into());
            }
            if let Some(ins) = drv["inputs"].as_object() {
                for (k, v) in ins {
                    if !name_ok(k) {
                        return Err(format!("input name {k:?}: use [A-Za-z0-9_]"));
                    }
                    match v {
                        J::Array(a) => a.iter().try_for_each(|x| check_ref(&format!("input {k}"), x))?,
                        J::Object(o) => o.iter().try_for_each(|(l, x)| {
                            if !label_ok(l) {
                                return Err(format!("input {k}: label {l:?}: use [A-Za-z0-9._-]"));
                            }
                            check_ref(&format!("input {k}[{l}]"), x)
                        })?,
                        x => check_ref(&format!("input {k}"), x)?,
                    }
                }
            }
            for o in drv["outputs"].as_array().into_iter().flatten() {
                if !o.as_str().is_some_and(name_ok) {
                    return Err(format!("output name {o}: use [A-Za-z0-9_]"));
                }
            }
            for p in drv["path"].as_array().into_iter().flatten() {
                let p = p.as_str().unwrap_or("");
                if drv["inputs"].get(p).is_none() {
                    return Err(format!("path: {p:?} is not one of the inputs"));
                }
            }
            if !drv["base"].is_null() {
                check_ref("base", &drv["base"])?;
            }
            if let Some(g) = n["meta"]["group"].as_str()
                && !job_id_ok(g)
            {
                return Err(format!("group {g:?} is not in job id syntax"));
            }
            if !n["meta"]["resources"].is_null() {
                fields("resources", &n["meta"]["resources"], &["cpus", "memory", "pids", "walltime"])?;
            }
        }
        "nix" if !drv["attr"].is_null() && !drv["expr"].is_null() => return Err("nix: `attr` and `expr` exclude each other".into()),
        "fetch" if drv["url"].is_null() == drv["git"].is_null() => return Err("fetch: needs exactly one of `url` and `git`".into()),
        _ => {}
    }
    Ok(())
}
