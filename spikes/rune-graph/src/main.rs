//! Spike: a Rune program generates `xin.json`, with IFD (`xin::read`) that doesn't stop the world.
//!
//! `xin-rune-spike <main.rn> [--no-build]`
//!
//! The program's `main` builds the graph through the `xin` module. `xin::read(job, path)` is
//! async: it returns the content of a file in a job's output. Reads are collected until every
//! task of the program is waiting; then the graph so far is written to `.xin-ifd.json` and one
//! `xin build` makes all requested jobs at once (one IFD round). The final graph goes to
//! `xin.json` next to `main.rn`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskCx, Poll, Wake, Waker};
use std::time::Instant;

use futures::channel::oneshot;
use rune::compile::{FileSourceLoader, SourceLoader};
use rune::Item;
use rune::runtime::{Object, VmResult};
use rune::termcolor::{ColorChoice, StandardStream};
use rune::{Any, Context, Diagnostics, Module, Source, Sources, TypeHash, Value, Vm};
use serde_json::{Value as J, json};

// ---------------------------------------------------------------- the graph being built

#[derive(Default)]
struct Graph {
    nodes: BTreeMap<String, J>,
    defaults: Option<J>,
}

static GRAPH: Mutex<Option<Graph>> = Mutex::new(None);

type Reply = oneshot::Sender<Result<String, String>>;
struct Request {
    job: String,
    output: String,
    path: String,
    reply: Reply,
}
static PENDING: Mutex<Vec<Request>> = Mutex::new(Vec::new());

fn with_graph<T>(f: impl FnOnce(&mut Graph) -> T) -> T {
    f(GRAPH.lock().unwrap().get_or_insert_with(Graph::default))
}

/// A node, as a value in Rune. Used as an input, it means its output `out`.
#[derive(Any, Clone)]
#[rune(item = ::xin)]
struct Node {
    #[rune(get)]
    id: String,
}

/// One named output of a node: `node.out("stats")`.
#[derive(Any, Clone)]
#[rune(item = ::xin)]
struct Output {
    id: String,
    name: String,
}

#[rune::function(instance)]
fn out(this: &Node, name: &str) -> Output {
    Output { id: this.id.clone(), name: name.to_owned() }
}

/// Rune value → graph JSON. Nodes and outputs become references.
fn to_json(v: &Value) -> Result<J, String> {
    let h = v.type_hash();
    if h == Node::HASH {
        return Ok(J::String(v.borrow_ref::<Node>().map_err(|e| e.to_string())?.id.clone()));
    }
    if h == Output::HASH {
        let o = v.borrow_ref::<Output>().map_err(|e| e.to_string())?;
        return Ok(J::String(if o.name == "out" { o.id.clone() } else { format!("{}:{}", o.id, o.name) }));
    }
    if let Ok(s) = v.borrow_string_ref() {
        return Ok(J::String(s.to_string()));
    }
    if h == Object::HASH {
        let o = v.borrow_ref::<Object>().map_err(|e| e.to_string())?;
        let mut m = serde_json::Map::new();
        for (k, v) in o.iter() {
            m.insert(k.to_string(), to_json(v)?);
        }
        return Ok(J::Object(m));
    }
    if h == rune::runtime::Vec::HASH {
        let xs = v.borrow_ref::<rune::runtime::Vec>().map_err(|e| e.to_string())?;
        return xs.iter().map(to_json).collect::<Result<Vec<_>, _>>().map(J::Array);
    }
    if let Ok(i) = rune::from_value::<i64>(v.clone()) {
        return Ok(J::from(i));
    }
    if let Ok(b) = rune::from_value::<bool>(v.clone()) {
        return Ok(J::Bool(b));
    }
    Err(format!("can't put a {} into the graph", v.type_info()))
}

/// Strip the common indentation of a multi-line script (and a leading newline).
fn dedent(s: &str) -> String {
    let s = s.strip_prefix('\n').unwrap_or(s);
    let ind = s
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out: String = s.lines().map(|l| l.get(ind..).unwrap_or("").trim_end().to_owned() + "\n").collect();
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

fn add(id: &str, node: J) -> VmResult<Node> {
    let dup = with_graph(|g| g.nodes.insert(id.to_owned(), node).is_some());
    if dup {
        return VmResult::panic(format!("job id {id:?} is defined twice"));
    }
    VmResult::Ok(Node { id: id.to_owned() })
}

fn spec(v: &Value) -> VmResult<serde_json::Map<String, J>> {
    match to_json(v) {
        Ok(J::Object(m)) => VmResult::Ok(m),
        Ok(_) => VmResult::panic("expected an object #{...}"),
        Err(e) => VmResult::panic(e),
    }
}

/// `xin::nix(id, #{flake, expr | attr})`
#[rune::function]
fn nix(id: &str, drv: Value) -> VmResult<Node> {
    let drv = rune::vm_try!(spec(&drv));
    add(id, json!({"kind": "nix", "drv": drv}))
}

/// `xin::ingest(id, path)`
#[rune::function]
fn ingest(id: &str, path: &str) -> VmResult<Node> {
    add(id, json!({"kind": "ingest", "drv": {"path": path}}))
}

const META: [&str; 4] = ["resources", "store", "group", "trace"];

/// `xin::build(id, #{inputs, script, outputs, path, env, salt, base, resources, group, store, trace})`
#[rune::function]
fn build(id: &str, s: Value) -> VmResult<Node> {
    let s = rune::vm_try!(spec(&s));
    let (mut drv, mut meta) = (serde_json::Map::new(), serde_json::Map::new());
    for (k, v) in s {
        match (k.as_str(), v) {
            ("script", J::String(t)) => drop(drv.insert(k, J::String(dedent(&t)))),
            (m, v) if META.contains(&m) => drop(meta.insert(k, v)),
            (_, v) => drop(drv.insert(k, v)),
        }
    }
    let mut node = json!({"kind": "build", "drv": drv});
    if !meta.is_empty() {
        node["meta"] = J::Object(meta);
    }
    add(id, node)
}

/// `xin::defaults(#{drv: #{base}})`
#[rune::function]
fn defaults(d: Value) -> VmResult<()> {
    let d = rune::vm_try!(spec(&d));
    with_graph(|g| g.defaults = Some(J::Object(d)));
    VmResult::Ok(())
}

/// `xin::read(job_or_output, path).await`: a file of a built output (IFD).
#[rune::function]
async fn read(target: Value, path: String) -> VmResult<String> {
    let (job, output) = if target.type_hash() == Output::HASH {
        let o = rune::vm_try!(target.borrow_ref::<Output>());
        (o.id.clone(), o.name.clone())
    } else if target.type_hash() == Node::HASH {
        (rune::vm_try!(target.borrow_ref::<Node>()).id.clone(), "out".to_owned())
    } else {
        return VmResult::panic(format!("xin::read wants a node or an output, not a {}", target.type_info()));
    };
    let (tx, rx) = oneshot::channel();
    PENDING.lock().unwrap().push(Request { job, output, path, reply: tx });
    match rx.await {
        Ok(Ok(s)) => VmResult::Ok(s),
        Ok(Err(e)) => VmResult::panic(e),
        Err(_) => VmResult::panic("read cancelled"),
    }
}

fn module() -> Result<Module, rune::ContextError> {
    let mut m = Module::with_crate("xin")?;
    m.ty::<Node>()?;
    m.ty::<Output>()?;
    m.function_meta(out)?;
    m.function_meta(nix)?;
    m.function_meta(ingest)?;
    m.function_meta(build)?;
    m.function_meta(defaults)?;
    m.function_meta(read)?;
    Ok(m)
}

// ---------------------------------------------------------------- sources

/// Loads `mod x;` from files like Rune's own loader, and remembers what it loaded: the files
/// that made this graph (for the snapshot).
struct Recording {
    inner: FileSourceLoader,
    loaded: Arc<Mutex<Vec<PathBuf>>>,
}

impl SourceLoader for Recording {
    fn load(&mut self, root: &Path, item: &Item, span: &dyn rune::ast::Spanned) -> rune::compile::Result<Source> {
        let src = self.inner.load(root, item, span)?;
        if let Some(p) = src.path() {
            self.loaded.lock().unwrap().push(p.to_owned());
        }
        Ok(src)
    }
}

// ---------------------------------------------------------------- driving the program

struct Flag(AtomicBool);
impl Wake for Flag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn graph_json() -> String {
    with_graph(|g| {
        let mut top = json!({"xin": 1, "nodes": g.nodes});
        if let Some(d) = &g.defaults {
            top["defaults"] = d.clone();
        }
        serde_json::to_string_pretty(&top).unwrap() + "\n"
    })
}

/// One IFD round: build what was asked for, answer the requests.
fn ifd_round(dir: &Path, reqs: Vec<Request>, round: usize) {
    let mut jobs: Vec<&str> = reqs.iter().map(|r| r.job.as_str()).collect();
    jobs.sort();
    jobs.dedup();
    eprintln!("── IFD round {round}: building {}", jobs.join(", "));
    std::fs::write(dir.join(".xin-ifd.json"), graph_json()).unwrap();
    let xin = std::env::var("XIN").unwrap_or_else(|_| "xin".into());
    let t = Instant::now();
    let st = std::process::Command::new(xin).current_dir(dir).args(["build", "-f", ".xin-ifd.json"]).args(&jobs).status();
    eprintln!("── IFD round {round}: xin build took {:.2}s", t.elapsed().as_secs_f64());
    if let Err(e) = &st {
        eprintln!("── IFD round {round}: can't run xin: {e}");
    }
    let ok = matches!(st, Ok(s) if s.success());
    for r in reqs {
        let p = dir.join("xin-results").join(&r.job).join(&r.output).join(&r.path);
        let answer = if !ok {
            Err(format!("building {} for xin::read failed", r.job))
        } else {
            std::fs::read_to_string(&p).map_err(|e| format!("xin::read {}:{} {:?}: {e}", r.job, r.output, r.path))
        };
        let _ = r.reply.send(answer);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let main_rn = PathBuf::from(args.get(1).ok_or("usage: xin-rune-spike <main.rn>")?);
    let dir = match main_rn.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let t0 = Instant::now();

    let mut context = Context::with_default_modules()?;
    context.install(module()?)?;
    let runtime = Arc::new(context.runtime()?);

    let mut sources = Sources::new();
    sources.insert(Source::from_path(&main_rn)?)?;
    let loaded = Arc::new(Mutex::new(vec![main_rn.clone()]));
    let mut loader = Recording { inner: FileSourceLoader::new(), loaded: loaded.clone() };
    let mut diagnostics = Diagnostics::new();
    let unit = rune::prepare(&mut sources)
        .with_context(&context)
        .with_diagnostics(&mut diagnostics)
        .with_source_loader(&mut loader)
        .build();
    let mut err = StandardStream::stderr(ColorChoice::Auto);
    if !diagnostics.is_empty() {
        diagnostics.emit(&mut err, &sources)?;
    }
    let unit = match unit {
        Ok(u) => u,
        Err(_) => std::process::exit(1),
    };
    let t_compile = t0.elapsed();

    let mut vm = Vm::new(runtime, Arc::new(unit));
    let flag = Arc::new(Flag(AtomicBool::new(true)));
    let waker = Waker::from(flag.clone());
    let mut cx = TaskCx::from_waker(&waker);
    let mut fut = pin!(vm.async_call(["main"], ()));
    let mut round = 0;
    let mut t_eval = std::time::Duration::ZERO;
    let mut t = Instant::now();
    let result = loop {
        flag.0.store(false, Ordering::SeqCst);
        if let Poll::Ready(r) = fut.as_mut().poll(&mut cx) {
            break r;
        }
        if flag.0.load(Ordering::SeqCst) {
            continue; // something woke up meanwhile: keep going
        }
        // Every task is waiting: only reads can make progress.
        let reqs = std::mem::take(&mut *PENDING.lock().unwrap());
        if reqs.is_empty() {
            eprintln!("stuck: the program waits for something that isn't a xin::read");
            std::process::exit(1);
        }
        t_eval += t.elapsed();
        round += 1;
        ifd_round(&dir, reqs, round);
        t = Instant::now();
    };
    t_eval += t.elapsed();
    if let Err(e) = result {
        e.emit(&mut err, &sources)?;
        std::process::exit(1);
    }
    std::fs::write(dir.join("xin.json"), graph_json())?;
    let _ = std::fs::remove_file(dir.join(".xin-ifd.json"));
    let n = with_graph(|g| g.nodes.len());
    eprintln!(
        "xin.json: {n} nodes; compile {:.1} ms, evaluate {:.1} ms, {round} IFD round(s)",
        t_compile.as_secs_f64() * 1e3,
        t_eval.as_secs_f64() * 1e3
    );
    eprintln!("made from: {}", loaded.lock().unwrap().iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
    Ok(())
}
