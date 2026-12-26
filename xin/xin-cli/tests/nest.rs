//! `xin.nest` (D-194) through the `xin` binary: a project's results in another.
//!
//! They build in the sandbox: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not available.

use std::path::{Path, PathBuf};
use std::process::Command;

use fs_err as fs;

const XIN: &str = env!("CARGO_BIN_EXE_xin");

/// A project `outer` with nested ones in `runs/`.
struct Projects {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

/// What the nested projects are: `counts` (from `data/reads.txt`), which is in `default`;
/// `plot` of two outputs, in `qc`; `unused`, which nothing uses; `got`, a netbuild.
const RUN: &str = r#"import xin

xin.use("helper.py")
from helper import upper

sh = xin.with_base(xin.ingest("base"))
reads = xin.ingest("data/reads.txt")
got = sh.netbuild("got", script=t"echo net > out.txt")
counts = sh.build("counts", script=t"cat {reads} {got}/out.txt > n.txt", export=True)
plot = sh.build("fig/plot", script=t"echo pdf > $out_pdf/p; echo png > $out_png/p", outputs=["pdf", "png"])
xin.export("qc", plot.out("pdf"), plot.out("png"))
upper(sh, "unused")
"#;

impl Projects {
    fn new() -> Option<Self> {
        if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
            return None;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap().join("outer");
        fs::create_dir(&root).unwrap();
        let p = Projects { _tmp: tmp, root };
        p.base("");
        Some(p)
    }

    fn base(&self, project: &str) {
        let bin = self.root.join(project).join("base/bin");
        fs::create_dir_all(&bin).unwrap();
        let busybox = std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP");
        fs::copy(busybox, bin.join("busybox")).unwrap();
        for a in ["sh", "cat", "echo", "false"] {
            fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
        }
    }

    /// A nested project in `runs/<name>`.
    fn run(&self, name: &str, program: &str) {
        let at = format!("runs/{name}");
        self.base(&at);
        self.write(
            &format!("{at}/data/reads.txt"),
            &format!("reads of {name}\n"),
        );
        self.write(
            &format!("{at}/helper.py"),
            "def upper(sh, id):\n    return sh.build(id, script=t'false')\n",
        );
        self.write(&format!("{at}/xinfile.py"), program);
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).unwrap_or_default()
    }

    /// The outer program.
    fn program(&self, text: &str) {
        let head = "import xin\n\nsh = xin.with_base(xin.ingest(\"base\"))\n";
        self.write("xinfile.py", &format!("{head}{text}"));
    }

    /// `xin <args>` in the project `at`: whether it succeeded, and its output.
    fn xin_in(&self, at: &str, args: &[&str]) -> (bool, String) {
        let o = Command::new(XIN)
            .args(args)
            .current_dir(self.root.join(at))
            .output()
            .unwrap();
        let text = [&o.stdout[..], &o.stderr[..]].concat();
        (
            o.status.success(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (ok, out) = self.xin_in("", args);
        assert!(ok, "xin {args:?}: {out}");
        out
    }

    fn fails(&self, args: &[&str], with: &[&str]) {
        let (ok, out) = self.xin_in("", args);
        assert!(!ok, "xin {args:?}: {out}");
        for w in with {
            assert!(out.contains(w), "{w}: {out}");
        }
    }
}

fn history(project: &Path) -> Vec<xin_store::HistoryEntry> {
    let store = xin_store::Store::open(&project.join(".xin/store"), None).unwrap();
    store.history().unwrap()
}

#[test]
fn results_of_two_projects_in_one() {
    let Some(p) = Projects::new() else { return };
    p.run("a", RUN);
    p.run("b", RUN);
    p.program(
        r#"
runs = [xin.nest(n, f"runs/{n}") for n in ("a", "b")]
assert list(runs[0]) == ["counts"] and "qc" in runs[0].exports
assert list(runs[0].exports["qc"]) == ["fig/plot/pdf", "fig/plot/png"]
pdf = runs[0].exports["qc"]["fig/plot/pdf"]
a, b = [r["counts"] for r in runs]
sh.build("all", script=t"cat {a}/n.txt {b}/n.txt {pdf}/p > all.txt", export=True)
"#,
    );
    let out = p.ok(&["build"]);
    assert_eq!(
        p.read("results/all/all.txt"),
        "reads of a\nnet\nreads of b\nnet\npdf\n",
        "{out}"
    );
    // Only what ours needs is in the graph; nothing of theirs is in our results.
    let graph = p.read("xin.json");
    assert!(
        graph.contains("\"a/counts\"") && !graph.contains("a/unused"),
        "{graph}"
    );
    let results = fs::read_dir(p.root.join("results")).unwrap();
    assert_eq!(results.count(), 1);
    // Their pins are in their locks, by their names; nothing else is written there.
    for run in ["runs/a", "runs/b"] {
        let lock = p.read(&format!("{run}/xin.lock"));
        assert!(
            lock.contains("\"got\"") && !lock.contains("a/got"),
            "{lock}"
        );
        assert!(!p.root.join(run).join("xin.json").exists());
        assert!(!p.root.join(run).join(".xin").exists());
    }
    assert!(!p.read("xin.lock").contains("got"));
    // Again: nothing to do, and the locks stay.
    let before = p.read("runs/a/xin.lock");
    let out = p.ok(&["build"]);
    assert!(!out.contains("built "), "{out}");
    assert_eq!(p.read("runs/a/xin.lock"), before);
    // Alone, the same: its lock is as it would have made it.
    let (_, out) = p.xin_in("runs/a", &["build"]);
    assert_eq!(
        p.read("runs/a/results/counts/n.txt"),
        "reads of a\nnet\n",
        "{out}"
    );
    assert_eq!(p.read("runs/a/xin.lock"), before);
    // The snapshot has their sources and locks.
    p.ok(&["snapshot", "clone", "HEAD", "../copy"]);
    for f in [
        "runs/a/xinfile.py",
        "runs/a/helper.py",
        "runs/b/data/reads.txt",
        "runs/a/xin.lock",
    ] {
        assert_eq!(p.read(&format!("../copy/{f}")), p.read(f), "{f}");
    }
    let out = p.ok(&["lock", "show", "a/got"]);
    assert!(out.contains("got"), "{out}");
    let (ok, out) = p.xin_in("", &["check", "a/got", "--include", "netbuilds"]);
    assert!(ok, "{out}");
    // A pruned clone has the locks as well.
    p.ok(&["store", "pruned-clone", "../paper"]);
    let paper = xin_store::Store::open(&p.root.join("../paper"), None).unwrap();
    let snap = paper.history().unwrap()[0].snap;
    let xin_store::Value::Object(m) = paper.snapshot(&snap).unwrap() else {
        panic!("a snapshot is an object")
    };
    let Some(xin_store::Value::Object(locks)) = m.get("nested_locks") else {
        panic!("no nested locks: {m:?}")
    };
    let xin_store::Value::Str(oh) = &locks["runs/a"] else {
        panic!("{locks:?}")
    };
    let lock = paper.object_path(&xin_store::Oh::parse(oh).unwrap());
    assert_eq!(fs::read_to_string(lock).unwrap(), before);
    // Forgetting a pin is for its lock, too.
    p.ok(&["lock", "update", "a/got"]);
    assert!(!p.read("runs/a/xin.lock").contains("got"));
    p.ok(&["build"]);
    assert!(p.read("runs/a/xin.lock").contains("got"));
}

/// A nested project's own store is looked into, and we are one of its roots.
#[test]
fn a_store_of_its_own() {
    let Some(p) = Projects::new() else { return };
    p.run("a", &RUN.replace("upper(sh, \"unused\")", ""));
    let (ok, out) = p.xin_in("runs/a", &["build"]);
    assert!(ok, "{out}");
    p.program("xin.nest('a', 'runs/a', export=True)\n");
    let out = p.ok(&["build"]);
    assert!(!out.contains("built a/"), "{out}");
    assert_eq!(
        p.read("results/a/counts/n.txt"),
        "reads of a\nnet\n",
        "{out}"
    );
    let out = p.ok(&["build", "qc"]);
    assert!(p.read("results-qc/a/fig/plot/pdf/p") == "pdf\n", "{out}");
    // What its GC keeps for us.
    fs::write(p.root.join("runs/a/data/reads.txt"), "other\n").unwrap();
    let (ok, out) = p.xin_in("runs/a", &["store", "gc"]);
    assert!(ok, "{out}");
    assert_eq!(p.read("results/a/counts/n.txt"), "reads of a\nnet\n");
}

/// Changes from outside: what they change is pinned in ours, and theirs stays as it was.
#[test]
fn changed_from_outside() {
    let Some(p) = Projects::new() else { return };
    p.run("a", RUN);
    p.program(
        r#"
trimmed = sh.build("trimmed", script=t"echo trimmed > reads.txt")
one = xin.nest("one", "runs/a", export="both")
two = xin.nest("two", "runs/a", export={"default": "both", "*": False}, env={"NEW": "1"})
xin.tree["one/**"].replace(xin.node("one/data/reads.txt"), trimmed)
"#,
    );
    let out = p.ok(&["build", "both"]);
    assert_eq!(
        p.read("results-both/one/counts/n.txt"),
        "trimmed\nnet\n",
        "{out}"
    );
    assert_eq!(
        p.read("results-both/two/counts/n.txt"),
        "reads of a\nnet\n",
        "{out}"
    );
    let graph = p.read("xin.json");
    assert!(
        graph.contains("\"one/got\": {\"job\"") || graph.contains("\"one/got\""),
        "{graph}"
    );
    // `two/got` has another environment: a netbuild that project doesn't have.
    let (ours, theirs) = (p.read("xin.lock"), p.read("runs/a/xin.lock"));
    assert!(
        ours.contains("two/got") && !ours.contains("one/got"),
        "{ours}"
    );
    assert!(theirs.contains("\"got\""), "{theirs}");
    assert_eq!(theirs.matches("\"used_by\"").count(), 1, "{theirs}");
}

#[test]
fn reads_and_deeper_nesting() {
    let Some(p) = Projects::new() else { return };
    p.run("a", RUN);
    p.run(
        "mid",
        r#"import xin

sh = xin.with_base(xin.ingest("base"))
inner = xin.nest("in", "../a")
names = sh.build("names", script=t"echo x y > names")


async def main():
    for n in (await xin.read_text(names, "names")).split():
        sh.build(f"per/{n}", script=t"echo {n} > n; cat {inner['counts']}/n.txt >> n", export=True)
"#,
    );
    // `xin eval` builds for reads into our store, too.
    p.program("xin.nest('m', 'runs/mid')\n");
    p.ok(&["eval"]);
    assert!(p.root.join(".xin/store").exists() && !p.root.join("runs/mid/.xin/store").exists());
    let before = history(&p.root).len();
    p.program("r = xin.nest('m', 'runs/mid', export=True)\nassert list(r) == ['per/x', 'per/y'], list(r)\n");
    let out = p.ok(&["build"]);
    assert_eq!(p.read("results/m/per/y/n"), "y\nreads of a\nnet\n", "{out}");
    // Two levels down, the pin is still that project's.
    assert!(p.read("runs/a/xin.lock").contains("\"got\""));
    assert!(!p.read("runs/mid/xin.lock").contains("got") && !p.read("xin.lock").contains("got"));
    // The job built for the read is in our snapshot.
    let snaps = history(&p.root);
    assert_eq!(snaps.len(), before + 1);
    p.ok(&["job", "history", "m/names"]);
    assert!(!p.root.join("results/m/names").exists());
}

#[test]
fn mistakes() {
    let Some(p) = Projects::new() else { return };
    p.run("a", RUN);
    p.run("bad", "import xin\nxin.fail\n");
    p.run("loop", "import xin\nxin.nest('again', '../../runs/loop')\n");
    let nest = |what: &str| p.program(&format!("{what}\n"));
    nest("xin.nest('a', 'runs/none')");
    p.fails(&["eval"], &["runs/none is no folder", "xinfile.py:4"]);
    nest("xin.nest('a', 'runs')");
    p.fails(&["eval"], &["runs has no xinfile.py", "xinfile.py:4"]);
    nest("xin.nest('a', xin.ingest('runs/a'))");
    p.fails(
        &["eval"],
        &["the folder of a project, not", "give the folder itself"],
    );
    nest("xin.nest('a', 'runs/bad')");
    p.fails(
        &["eval"],
        &[
            "runs/bad/xinfile.py:2",
            "its program failed (see above)",
            "xinfile.py:4",
        ],
    );
    nest("xin.nest('a', 'runs/loop')");
    p.fails(&["eval"], &["a project can't be nested in itself", " → "]);
    nest("xin.nest('a', 'runs/a')['count']");
    p.fails(
        &["eval"],
        &["has no result 'count': it has counts", "xinfile.py:4"],
    );
    nest("xin.nest('a', 'runs/a').exports['qc']['fig/plot']");
    p.fails(&["eval"], &["it has fig/plot/pdf, fig/plot/png"]);
    nest("xin.nest('a', 'runs/a').exports['q']");
    p.fails(&["eval"], &["has no export 'q': it has "]);
    nest("xin.nest('a', 'runs/a')\nxin.nest('a', 'runs/a')");
    p.fails(&["eval"], &["is taken already", "xinfile.py:5"]);
    nest("xin.nest('a', 'runs/a', export={'nope': 'x', '*': False})");
    p.fails(&["eval"], &["xin.nest(export=…)", "'nope'"]);
    // One that evaluates, with none of its nodes used.
    nest("xin.nest('a', 'runs/a')\nsh.build('x', script=t'true')");
    p.ok(&["eval"]);
    assert!(!p.read("xin.json").contains("a/counts"));
}

/// Flakes are the nested project's own; what we change in its jobs starts from what they are.
#[test]
fn flakes_and_patches() {
    let Some(p) = Projects::new() else { return };
    p.run(
        "f",
        r#"import xin

nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/1111")
xin.project.follow("nixpkgs", "github:NixOS/nixpkgs/2222")
own = xin.flake("own", "./flakes/own", override_inputs={"nixpkgs": nixpkgs, "x": "path:./x"})
sh = xin.with_base(nixpkgs.pkg("busybox"))
tool, more = own.pkg("tool"), nixpkgs.pkg("more")
one = sh.build("one", script=t"{tool}/bin/tool > a", path=[more], export=True)
"#,
    );
    p.program(
        r#"
nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/3333")
xin.project.follow("nixpkgs", "github:NixOS/nixpkgs/4444")
r = xin.nest("f", "runs/f", export=True)
s = xin.nest("s", "runs/f")
xin.node("f/one").clone("again").export()
xin.node("f/one").set(cpus=3)
xin.node("s/one").set(script=t"echo {nixpkgs.pkg('less')}", path=lambda old: [*old, nixpkgs.pkg("less")])
s["one"].export("s")
"#,
    );
    p.ok(&["eval"]);
    let graph = xin_graph::parse(&p.read("xin.json")).unwrap();
    let nix = |id: &str| match &graph.nodes[id] {
        xin_graph::Node::Nix {
            flake,
            override_inputs,
            ..
        } => (flake.as_str(), override_inputs.clone()),
        n => panic!("{id}: {n:?}"),
    };
    assert_eq!(nix("f/nixpkgs/more").0, "github:NixOS/nixpkgs/2222");
    assert_eq!(nix("nixpkgs/less").0, "github:NixOS/nixpkgs/4444");
    let (flake, inputs) = nix("f/own/tool");
    assert_eq!(flake, "./runs/f/./flakes/own");
    assert_eq!(inputs["nixpkgs"], "github:NixOS/nixpkgs/2222");
    assert_eq!(inputs["x"], "path:./runs/f/./x");
    let tool = &graph.nested["f/own/tool"];
    assert_eq!((&*tool.project, &*tool.job), ("runs/f", "own/tool"));
    assert_eq!(tool.own_flake(flake), "./flakes/own");
    for id in ["f/one", "again", "s/one"] {
        assert!(graph.nodes.contains_key(id), "{id}");
    }
    let deps = |id: &str| -> Vec<String> {
        let mut d: Vec<String> = graph.nodes[id]
            .deps()
            .into_iter()
            .map(str::to_owned)
            .collect();
        d.sort();
        d.dedup();
        d
    };
    let own = ["f/nixpkgs/busybox", "f/nixpkgs/more", "f/own/tool"];
    assert_eq!(deps("f/one"), own);
    assert_eq!(deps("again"), own);
    assert_eq!(
        deps("s/one"),
        ["nixpkgs/less", "s/nixpkgs/busybox", "s/nixpkgs/more"]
    );
}

/// What is ephemeral in the nested project (D-115) is in ours, whichever store it was built in, and
/// what its own store has isn't copied.
#[test]
fn ephemeral_jobs_stay_so() {
    let Some(p) = Projects::new() else { return };
    let program = r#"import xin

sh = xin.with_base(xin.ingest("base"))
big = sh.build("big", script=t"echo big > b", ephemeral=True)
mid = sh.build("mid", script=t"cat {big}/b > m")
sh.build("counts", script=t"cat {mid}/m > n.txt", export=True)
"#;
    p.run("shared", program);
    p.run("own", &program.replace("echo big", "echo own"));
    let (ok, out) = p.xin_in("runs/own", &["build"]);
    assert!(ok, "{out}");
    p.program("for n in ('shared', 'own'):\n    xin.nest(n, f'runs/{n}', export=True)\n");
    p.ok(&["build"]);
    p.ok(&["store", "gc"]);
    let out = p.ok(&["build"]);
    assert!(!out.contains("built "), "{out}");
    for run in ["shared", "own"] {
        let big = p.ok(&["job", "show", &format!("{run}/big")]);
        assert!(
            big.contains("ephemeral") && big.contains("not in the store"),
            "{big}"
        );
        let mid = p.ok(&["job", "show", &format!("{run}/mid")]);
        assert!(!mid.contains("not in the store"), "{mid}");
        assert_eq!(
            mid.contains("runs/own/.xin/store/o/"),
            run == "own",
            "{mid}"
        );
    }
}
