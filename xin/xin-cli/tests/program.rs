//! The graph program (D-59, D-74) through the `xin` binary: `xin init`, and `xin eval` on the
//! programs in `tests/programs/`, each a mistake and the message it must give.
//!
//! `xin eval` runs the program in bwrap: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available. None of these programs needs a build, except the example
//! (`example_builds`, ignored: Nix, network and a delegated cgroup scope).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[macro_use]
mod common;

use fs_err as fs;

const XIN: &str = env!("CARGO_BIN_EXE_xin");

fn sandbox_tests() -> bool {
    std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_none()
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            fs::copy(e.path(), &target).unwrap();
        }
    }
}

fn xin(dir: &Path, args: &[&str]) -> Output {
    Command::new(XIN)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Each case: the program's directory under `tests/programs/`, and what its output must
/// contain (`ok`: it succeeds).
const CASES: &[(&str, Option<&[&str]>)] = &[
    (
        "args-without-script",
        Some(&["args= needs script=", "xinfile.py:4"]),
    ),
    (
        "args-list-in-t-string",
        Some(&[
            "args[0]: {samples} is a list of nodes, which is several arguments",
            "xinfile.py:6",
        ]),
    ),
    (
        "args-t-string",
        Some(&[
            "args is a list, one item per argument",
            "not a t-string",
            "xinfile.py:4",
        ]),
    ),
    (
        "store-tilde",
        Some(&[
            "a path starting with ~ is taken literally",
            "os.path.expanduser('~/xin/lab')",
            "xinfile.py:3",
        ]),
    ),
    (
        "bad-label",
        Some(&[
            r#"a: drv.inputs.x: invalid label "bad/label""#,
            "xinfile.py:4",
        ]),
    ),
    (
        "builder-language",
        Some(&["which language is 'run'? pass lang="]),
    ),
    (
        "caller-without-base",
        Some(&["qc/count: no base: it takes the caller's"]),
    ),
    (
        "changed-after-read",
        Some(&[
            "raw/samples can't be changed: the program read it before",
            "read:\n    xinfile.py:6",
            "changed:\n    xinfile.py:7",
        ]),
    ),
    (
        "conflict",
        Some(&["a/one: cpus is set twice", "xinfile.py:3", "xinfile.py:4"]),
    ),
    (
        "dangling",
        Some(&["report: refers to 'align/s1', which is never declared"]),
    ),
    (
        "export-collision",
        Some(&["'align/s1' lies inside 'align'"]),
    ),
    (
        "export-without-out",
        Some(&["plot has no output 'out' (it has: pdf, png)"]),
    ),
    ("flake-pins", None),
    (
        "follow-conflict",
        Some(&["xin.project.follow('nixpkgs'): two urls"]),
    ),
    (
        "follow-nothing",
        Some(&["xin.project.follow('nixpgks'): no flake has this name (declared: nixpkgs)"]),
    ),
    (
        "f-string",
        Some(&["can't be formatted: an f-string? Use a t-string"]),
    ),
    (
        "follow-after-read",
        Some(&[
            "xin.project.follow('nixpkgs') would change tools/base, which the program read before",
            "read:\n    xinfile.py:9",
            "followed:\n    xinfile.py:11",
        ]),
    ),
    (
        "glob-after-read",
        Some(&[
            "raw/samples was changed after the program read it",
            "read:\n    xinfile.py:6",
            "changed:\n    xinfile.py:7",
        ]),
    ),
    ("glob-double-star", Some(&["`**` only as a whole segment"])),
    ("glob-matches-nothing", Some(&["'algin/*' matches no node"])),
    (
        "implicit-concat",
        Some(&["xinfile.py:3: two string literals next to each other"]),
    ),
    (
        "import-time",
        Some(&["'time' isn't available in the generator: no clock"]),
    ),
    (
        "import-without-use",
        Some(&["'helpers' is a project file but wasn't loaded with xin.use"]),
    ),
    ("ingest-without-id", Some(&["can't be its own job id"])),
    (
        "input-none",
        Some(&[
            "count: inputs['x'][0] is None, not a node: does the function that should give it `return` it?",
            "  xinfile.py:10\n    > 10  xin.build(\n    > 11      \"count\",\n",
            "    > 15  )\n",
        ]),
    ),
    (
        "list-directory",
        Some(&["the program can't list data: a directory comes in as a node"]),
    ),
    ("library-code", None),
    ("library-project", None),
    ("library-lint", None),
    ("library-nix", None),
    ("library-reads", None),
    ("library-files", None),
    ("library-stubs", None),
    ("library-core", None),
    ("library-report", None),
    ("library-graph", None),
    ("library-state", None),
    ("library-use", None),
    ("listing", None),
    ("literal-is-its-file", None),
    ("used-twice", None),
    ("env-conversion", None),
    ("text-after-node", None),
    ("env-names-alike", None),
    (
        "field-is-a-string",
        Some(&[
            "j: argv is a list of strings, not a string: argv=['true']",
            "j: outputs is a list of strings, not a string: outputs=['bam']",
            "j: env is a dict, not list",
            "j: inputs is a dict, not list",
            ".set(outputs=\"bam\")\nj: outputs is a list of strings, not a string: outputs=['bam']",
        ]),
    ),
    (
        "redeclared-long",
        Some(&[
            "run is declared twice, differently",
            "    files: ...",
            "input.bam > a.cram'}\n",
            "           vs ...",
            "input.bam > b.cram'}\n",
        ]),
    ),
    (
        "deep-recursion",
        Some(&[
            "xinfile.py:12\n",
            "  … 9",
            " calls more\n",
            "locals:\n      n = ",
            "RecursionError: maximum recursion depth exceeded",
        ]),
    ),
    (
        "lone-surrogate",
        Some(&["printed a\\udcffb", "ValueError: raised a\\udcffb"]),
    ),
    (
        "error-without-text",
        Some(&[
            "error: Traceback",
            "xinfile.py:10  in check()",
            "sample = 's1'",
            "Odd: <str() failed: AttributeError>",
        ]),
    ),
    (
        "main-yields",
        Some(&[
            "error: main() has a `yield`",
            "defined:\n    xinfile.py:4   def main():",
        ]),
    ),
    (
        "main-yields-async",
        Some(&[
            "error: main() has a `yield`",
            "defined:\n    xinfile.py:4   async def main():",
        ]),
    ),
    (
        "task-left-running",
        Some(&[
            "main() returned while a task it started, sample(), was still running",
            "started:\n    xinfile.py:15   asyncio.create_task(sample(\"a\"))",
        ]),
    ),
    (
        "task-failed-unseen",
        Some(&["error: Traceback", "in sample()", "ValueError: no lost"]),
    ),
    (
        "code-id-taken",
        Some(&[
            "code/helper is declared twice, differently",
            "kind: literal vs ingest",
            "declared:\n    xinfile.py:4",
            "again:\n    xinfile.py:6",
        ]),
    ),
    (
        "read-invalid",
        Some(&[
            "stray: store='lap' is not declared",
            "error: baseless: no base: give base=",
            "read:\n    xinfile.py:15",
        ]),
    ),
    (
        "use-python-module",
        Some(&[
            "xin.use: 'xin' is the name of a module already",
            "xin.use: 'json' is the name of a module already",
            "used:\n    xinfile.py:11",
        ]),
    ),
    (
        "task-group",
        Some(&[
            "ExceptionGroup: unhandled errors in a TaskGroup (2 sub-exceptions)\n\n  1 of 2:\n    Traceback (most recent call last):\n      xinfile.py:9  in declare()\n",
            "    ValueError: bad 0\n\n  2 of 2:\n    xin.project.store('lab'): give its path, or local=True for the project store\n      declared:\n",
        ]),
    ),
    (
        "exception-note",
        Some(&[
            "ValueError: invalid literal for int() with base 10: 'NA'\nin samples.tsv:\nline 3\n",
        ]),
    ),
    ("main-is-a-node", None),
    ("main-partial", None),
    (
        "list-too-big",
        Some(&[
            "more than Linux allows for one environment variable",
            "list_env=False",
        ]),
    ),
    (
        "loop-closure",
        Some(&["xinfile.py:5: the function uses the loop variable 'name'"]),
    ),
    ("loop-closure-of-its-own", None),
    (
        "nix-expr-node",
        Some(&[
            "{data}: a node can't go into a Nix expression",
            "xinfile.py:4",
        ]),
    ),
    ("no-base", Some(&["count: no base: give base="])),
    ("node-subclass", None),
    (
        "open-data",
        Some(&["the program can't read samples.tsv: data comes in as a node"]),
    ),
    (
        "package-absolute-import",
        Some(&[
            "helpers/__init__.py:1",
            "ImportError: no top-level module 'nixr', but package 'helpers' has one: inside helpers, import it relatively (`from .nixr import …`)",
        ]),
    ),
    (
        "path-as-input",
        Some(&["is only usable in a script; as an input, pass Node('tools/perl')"]),
    ),
    (
        "path-escapes",
        Some(&["want a relative path without '.', '..' or '//'"]),
    ),
    ("read-path", Some(&["'samples.tsv': reads take a node"])),
    (
        "redeclared-differently",
        Some(&[
            "tools/samtools is declared twice, differently:",
            "vs 'samtools_0_1_19'",
        ]),
    ),
    (
        "script-mixed-list",
        Some(&["holds nodes or paths mixed with other values"]),
    ),
    (
        "set-args-without-script",
        Some(&["x: args= can only be set together with script="]),
    ),
    ("store-is-remote", Some(&["store='cache' is a remote"])),
    (
        "store-twice",
        Some(&["'lab' is declared twice, differently"]),
    ),
    (
        "store-two-defaults",
        Some(&["two default stores, 'lab' and 'scratch'"]),
    ),
    ("store-undeclared", Some(&["store='labb' is not declared"])),
    (
        "system",
        Some(&["os.system isn't allowed in the generator", "xinfile.py:5"]),
    ),
    ("tool-under-prefix", None),
    (
        "traceback-hide",
        Some(&[
            "error: Traceback (most recent call last):\n  xinfile.py:4\n      2  xin.use(\"lib.py\")\n      3  import lib\n    > 4  lib.check(-1)\nValueError: n must be positive\n",
        ]),
    ),
    (
        "traceback",
        Some(&[
            "error: Traceback (most recent call last):\n  xinfile.py:10\n",
            "      total = 1\nValueError: invalid literal for int() with base 10: 'NA'\n\nThe above exception was the direct cause of the following exception:\n\nTraceback (most recent call last):\n  xinfile.py:12\n",
            "    > 12      raise RuntimeError(\"bad row\") from e\nRuntimeError: bad row\n",
            "  xinfile.py:6  in mass()\n      4  def mass(row):\n      5      total = 1\n    > 6      return total + int(row[\"m\"])\n                            ^^^^^^^^^^^^^\n",
            "    locals:\n      row = {'m': 'NA'}\n      total = 1\n",
        ]),
    ),
    // Code from a node (`xin.use(<node>)`) is the user's: its frames are shown, by job id.
    (
        "traceback-used-node",
        Some(&[
            "  kit/__init__.py:2  in f()\n",
            "    > 2      return undefined_name",
            "NameError: name 'undefined_name' is not defined",
        ]),
    ),
    (
        "typo-in-build",
        Some(&[
            "unexpected keyword argument 'scirpt'. Did you mean 'script'?",
            "xinfile.py:3",
        ]),
    ),
    (
        "typo-in-set",
        Some(&[
            "a: unknown field 'scirpt' for a node of kind build",
            "xinfile.py:4",
        ]),
    ),
];

#[test]
fn every_program_case_is_listed() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut listed: Vec<String> = CASES.iter().map(|c| c.0.to_owned()).collect();
    listed.sort();
    assert_eq!(names, listed);
}

#[test]
fn programs_and_their_messages() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut failures = Vec::new();
    for (case, expected) in CASES {
        let dir = tmp.path().join(case);
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/programs")
                .join(case),
            &dir,
        );
        let o = xin(&dir, &["eval"]);
        let out = text(&o);
        match expected {
            None if !o.status.success() => failures.push(format!("{case}: failed:\n{out}")),
            None => {
                let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
                assert!(
                    graph.contains("\"sources\": [\n") && graph.contains("\n    \"xinfile.py\""),
                    "{case}: {graph}"
                );
            }
            Some(_) if o.status.success() => failures.push(format!("{case}: succeeded:\n{out}")),
            Some(want) => {
                for w in *want {
                    if !out.contains(w) {
                        failures.push(format!("{case}: no {w:?} in:\n{out}"));
                    }
                }
                // The error ends the output, as in Python; no line of xin's after it.
                assert!(!out.contains("the graph program failed"), "{case}: {out}");
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// Python writes `__pycache__` beside a module it imports: into `.xin/py`, for one imported
/// through the links there. The next run replaces its links, and leaves that.
#[test]
fn a_pycache_beside_the_module_links() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("lib")).unwrap();
    fs::write(dir.join("lib/helper.py"), "X = 1\n").unwrap();
    let program = "import xin\nxin.use(\"lib/helper.py\")\n";
    fs::write(dir.join("xinfile.py"), program).unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let py = dir.join(".xin/py");
    assert!(py.join("helper.py").is_symlink());
    fs::create_dir(py.join("__pycache__")).unwrap();
    fs::write(py.join("__pycache__/helper.cpython-314.pyc"), "x").unwrap();
    fs::write(dir.join("xinfile.py"), "import xin\n").unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!py.join("helper.py").is_symlink());
    assert!(py.join("__pycache__/helper.cpython-314.pyc").exists());
}

/// `expr` as a t-string: Python values become Nix values; a plain string is used as written.
#[test]
fn nix_expr_values() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

F = "github:NixOS/nixpkgs/1111111111111111111111111111111111111111"
date, names = "2025-11-06", ["dplyr", 'say "hi" ${x}']
opts = {"n": -3, "x": 1e20, "on": True, "none": None, "deep": {"l": [1.5]}}
xin.nix("tools/t", flake=F, expr=t"_: f.R {{ date = {date}; pkgs = {names:nix}; o = {opts}; }}")
xin.nix("tools/s", flake=F, expr="pkgs: pkgs.hello")
url = "https://example.org/a.tgz"
xin.nix("tools/c", flake=F, expr=t"_: f.g {{ src = {t"builtins.fetchurl {{ url = {url}; }}"}; o = {[t"old: old"]}; }}")
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let want = r#"_: f.R { date = "2025-11-06"; pkgs = [ "dplyr" "say \"hi\" \${x}" ]; o = { "n" = (-3); "x" = 1.0e+20; "on" = true; "none" = null; "deep" = { "l" = [ 1.5 ]; }; }; }"#;
    let json_escaped = want.replace('\\', "\\\\").replace('"', "\\\"");
    assert!(
        graph.contains(&format!("\"expr\": \"{json_escaped}\"")),
        "{graph}"
    );
    assert!(graph.contains(r#""expr": "pkgs: pkgs.hello""#), "{graph}");
    // A t-string among the values is Nix code, in parentheses.
    assert!(graph.contains(r#""expr": "_: f.g { src = (builtins.fetchurl { url = \"https://example.org/a.tgz\"; }); o = [ (old: old) ]; }""#), "{graph}");
}

/// The keyword arguments of `build` and `netbuild` are the fields the graph format reads for
/// those kinds (`xin_graph::format::kind_fields`), but for `args` (rendered into `script`) and
/// `fork` (set by a builder with a prelude): a field added to one side only fails here.
#[test]
fn job_fields_match_the_graph_format() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r#"import json
import _xin
from xin import _core

t = json.loads(_xin.node_fields())

def fields(kind):
    k = t["kinds"][kind]
    return set(k["drv"]) | set(k["meta"]) - {"resources", "fork"} | set(t["resources"]) | {"args"}

for kind, td in [("build", _core.BuildFields), ("netbuild", _core.NetbuildFields)]:
    py = set(td.__optional_keys__)
    if py != fields(kind):
        raise SystemExit(f"{kind}: only in Python: {sorted(py - fields(kind))}, only in the format: {sorted(fields(kind) - py)}")
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
}

/// `xin.netbuild` and a builder's `netbuild` (D-83): kind `netbuild`, one output, `oh` in `drv`.
#[test]
fn netbuild_nodes() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("base")).unwrap();
    let oh = format!("oh_{}", "a".repeat(64));
    fs::write(
        dir.join("xinfile.py"),
        format!(
            r#"import xin

sh = xin.with_base(xin.ingest("base"))
lock = sh.netbuild("lock", script=t"uv lock --exclude-newer 2025-11-01", memory="2G")
xin.netbuild("pinned", base=xin.ingest("base"), script=t"true", oh="{oh}")
sh.build("use", script=t"cat {{lock}}/uv.lock > out.txt", export=True)
tool = xin.ingest("tool", "base")
sh.build("one-tool", script=t"true", path=tool)
sh.netbuild("one-tool-net", script=t"true", path=tool)
sh.build("two-tools", script=t"true", path=[tool, lock])
"#
        ),
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(graph.contains(r#""kind": "netbuild""#), "{graph}");
    assert!(graph.contains(&format!(r#""oh": "{oh}""#)), "{graph}");
    assert!(graph.contains(r#""memory": "2G""#), "{graph}");
    // `path=` takes one tool as well as a list.
    for (id, path) in [
        ("one-tool", r#"["tool"]"#),
        ("one-tool-net", r#"["tool"]"#),
        ("two-tools", r#"["tool","lock"]"#),
    ] {
        let node = &graph[graph.find(&format!(r#""{id}": {{"#)).unwrap()..];
        let node = &node[..node.find("\n    },").unwrap_or(node.len())];
        let compact: String = node.split_whitespace().collect();
        assert!(
            compact.contains(&format!(r#""path":{path}"#)),
            "{id}: {node}"
        );
    }

    // `outputs` is not one of its fields.
    fs::write(dir.join("xinfile.py"), "import xin\nxin.netbuild(\"x\", base=xin.ingest(\"base\"), script=t\"true\", outputs=[\"a\"])\n").unwrap();
    let o = xin(dir, &["eval"]);
    assert!(
        !o.status.success() && text(&o).contains("unexpected keyword argument 'outputs'"),
        "{}",
        text(&o)
    );
}

/// Secrets (D-97): a name in the graph, a file in the script, only for netbuilds.
#[test]
fn netbuild_secrets() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("base")).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

sh = xin.with_base(xin.ingest("base"))
token = xin.secret("globus")
sh.netbuild("in-script", script=t"curl -H @{token} https://example.org > x")
sh.netbuild("named", script=t"true", secrets=[xin.secret("ena"), "globus"])
sh.netbuild("both", script=t"cat {token}", secrets="ena")
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph: String = fs::read_to_string(dir.join("xin.json"))
        .unwrap()
        .split_whitespace()
        .collect();
    assert!(
        graph.contains(r#"curl-H@/run/secrets/globushttps"#),
        "{graph}"
    );
    for (id, secrets) in [
        ("in-script", r#"["globus"]"#),
        ("named", r#"["ena","globus"]"#),
        ("both", r#"["ena","globus"]"#),
    ] {
        let node = &graph[graph.find(&format!(r#""{id}":{{"#)).unwrap()..];
        let node = &node[..node.find("}},").unwrap_or(node.len())];
        assert!(
            node.contains(&format!(r#""secrets":{secrets}"#)),
            "{id}: {node}"
        );
    }

    for (program, says) in [
        (
            "sh.build(\"b\", script=t\"cat {xin.secret('globus')}\")",
            "b: only a netbuild takes secrets (globus)",
        ),
        (
            "sh.netbuild(\"n\", script=t\"true\", secrets=[\"a/b\"])",
            "xin.secret('a/b'): a secret's name is letters, digits and ._-",
        ),
        (
            "sh.netbuild(\"n\", script=t\"true\", secrets=[1])",
            "n: secrets: 1 is not a secret",
        ),
    ] {
        fs::write(
            dir.join("xinfile.py"),
            format!("import xin\nsh = xin.with_base(xin.ingest(\"base\"))\n{program}\n"),
        )
        .unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(says),
            "{says}: {}",
            text(&o)
        );
    }
}

/// D-187: a dict of paths inside outputs is a labelled input, as a dict of nodes is.
#[test]
fn a_dict_of_paths_in_a_script() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let program = r##"import xin

sh = xin.with_base(xin.ingest("base"))
al = {k: sh.build(f"al/{k}", script=t"mkdir -p d; echo {k} > d/Log.final.out; echo stats-{k} > $out_stats/x", outputs=["out", "stats"]) for k in ["s2", "s1"]}
logs = {k: n / "d/Log.final.out" for k, n in al.items()}
logs["stats"] = al["s1"].out("stats") / "x"
logs["whole"] = xin.ingest("data/a.txt")
sh.build("qc", script=t"cat {logs} > out.txt; echo {logs:labels} >> out.txt", export=True)
sh.build("arg", script="cat \"$@\" > out.txt", args=[t"{logs['s2']}"], export=True)
py = sh.builder(xin.ingest("interp", "base"), "bin/python3")
py.build("py", script=t"f({logs})")
"##;
    write_project(dir, program);
    let o = xin(dir, &["build", "qc", "arg"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    for want in [
        r#""s2": "al/s2:out/d/Log.final.out""#,
        r#""stats": "al/s1:stats/x""#,
    ] {
        assert!(graph.contains(want), "{want}: {graph}");
    }
    let out = |j: &str| {
        let r = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path().join(j).join("out.txt"))
            .find(|p| p.exists());
        fs::read_to_string(r.unwrap()).unwrap()
    };
    assert_eq!(out("qc"), "s1\ns2\nstats-s1\nA\ns1 s2 stats whole\n");
    assert_eq!(out("arg"), "s2\n");

    // Paths that aren't in the output: the job that names them doesn't run, and says which, of
    // which job (D-188).
    fs::write(
        dir.join("xinfile.py"),
        format!(
            "{program}logs[\"gone\"] = al[\"s1\"] / \"d/nope.txt\"\n\
             logs[\"also\"] = al[\"s2\"].out(\"stats\") / \"y\"\n\
             sh.build(\"gone\", script=t\"cat {{logs}} > out.txt\", export=True)\n"
        ),
    )
    .unwrap();
    let o = xin(dir, &["build", "gone"]);
    let out = text(&o);
    assert!(
        !o.status.success()
            && out.contains("logs[\"gone\"]: al/s1 has nothing at d/nope.txt (oh_")
            && out.contains("logs[\"also\"]: al/s2:stats has nothing at y (oh_")
            && out.contains("FAILED    gone"),
        "{out}"
    );
    let log = xin(dir, &["job", "log", "gone"]);
    assert!(text(&log).contains("no runs recorded"), "{}", text(&log));

    // Mixed with other values, it still isn't one.
    let bad = r#"sh.build("x", script=t"cat {dict(logs, n=3)}")"#;
    fs::write(dir.join("xinfile.py"), format!("{program}{bad}\n")).unwrap();
    let o = xin(dir, &["eval"]);
    assert!(
        !o.status.success() && text(&o).contains("holds nodes or paths mixed with other values"),
        "{}",
        text(&o)
    );
}

/// `node / "sub"` is `node.path("sub")`, and chains (D-123).
#[test]
fn slash_is_a_path() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("data")).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

data = xin.ingest("data")
xin.build("a", base=data, script=t"cat {data / 'x.txt'} {data / 'sub' / 'y.txt'} {data.out('out') / 'z'} > out")
script = t""
for name in ["p", "q"]:
    script += t"cp {data / name} .;"
xin.build("b", base=data, script=script)
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(
        graph.contains("cat $in_data/x.txt $in_data/sub/y.txt $in_data_out_out/z > out"),
        "{graph}"
    );
    // One input for every file of a loop.
    assert!(
        graph.contains("cp $in_data/p .;cp $in_data/q .;"),
        "{graph}"
    );

    fs::write(
        dir.join("xinfile.py"),
        "import xin\ndata = xin.ingest(\"data\")\nxin.build(\"a\", base=data, script=t\"cat {data / '../x'}\")\n",
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(
        !o.status.success() && text(&o).contains("want a relative path without '.', '..' or '//'"),
        "{}",
        text(&o)
    );
}

/// `xin.ingest` and `xin.reference` take an `os.PathLike` path, as id or as path; the id is a str.
#[test]
fn data_paths_are_path_like() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("data")).unwrap();
    fs::write(dir.join("data/a.txt"), "A\n").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"from pathlib import Path
import xin

a = xin.ingest(Path("data") / "a.txt")
xin.ingest("data/a.txt")  # the same node
xin.ingest("raw/a", Path("data/a.txt"))
xin.reference(Path("data"))
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    for id in ["data/a.txt", "raw/a", "data"] {
        assert!(graph.contains(&format!("\"{id}\"")), "{id}: {graph}");
    }

    for (program, want) in [
        (
            "xin.ingest(Path(\"/abs/x\"))",
            "'/abs/x' can't be its own job id",
        ),
        (
            "xin.ingest(Path(\"raw/a\"), Path(\"data/a.txt\"))",
            "xin.ingest: the job id is a str, not PosixPath",
        ),
        (
            "xin.ingest(Path(\"data/missing\"))",
            "xin.ingest('data/missing'): ",
        ),
    ] {
        fs::write(
            dir.join("xinfile.py"),
            format!("from pathlib import Path\nimport xin\n{program}\n"),
        )
        .unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{program}: {}",
            text(&o)
        );
    }
}

/// `xin.here` (D-162): a path next to the code. In a project file it is the project's path;
/// in code from a node, a path in that node's output, which `xin.ingest` gives as `node / sub`.
#[test]
fn here_is_next_to_the_code() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // The same library twice: in `lib/` (project files) and in `kit/` (used as a node).
    let lib = r#"import xin

helper = __import__(xin.use(xin.here("helper.py"), name=f"{__name__}_helper").name)


def qc(name: str) -> xin.Node:
    adapters = xin.ingest(xin.here("adapters.fa"))
    db = xin.reference("db", xin.here() / "db")
    return xin.build(name, base=xin.node("base"), script=t"cat {adapters} {db} > out # {helper.N}")
"#;
    for d in ["lib", "kit"] {
        fs::create_dir_all(dir.join(d).join("db")).unwrap();
        fs::write(dir.join(d).join("adapters.fa"), ">a\nAC\n").unwrap();
        fs::write(dir.join(d).join("helper.py"), "N = 7\n").unwrap();
    }
    fs::write(dir.join("lib/qc.py"), lib).unwrap();
    fs::write(dir.join("kit/__init__.py"), lib).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

xin.literal("base", "x")
xin.use("lib/qc.py")
xin.use(xin.ingest("kit"))
import kit  # noqa: E402
import qc  # noqa: E402

qc.qc("in-project")
kit.qc("in-node")
assert str(xin.here("lib")) == "lib"
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    // In the project: nodes of the project's paths.
    assert!(graph.contains(r#""lib/adapters.fa": {"#), "{graph}");
    assert!(graph.contains(r#""path": "lib/db""#), "{graph}");
    assert!(
        graph.contains(r#""script": "cat $in_adapters $in_db > out # 7\n""#),
        "{graph}"
    );
    // In the node: paths in its output, no nodes of their own.
    assert!(
        graph.contains(r#""script": "cat $in_adapters/adapters.fa $in_db/db > out # 7\n""#),
        "{graph}"
    );
    assert!(!graph.contains(r#""kit/adapters.fa""#), "{graph}");

    for (code, want) in [
        (
            "xin.ingest(xin.here(\"../x\"))",
            "xin.here('../x') leaves the output of Node('kit'), which the code is in",
        ),
        (
            "xin.ingest(xin.here(\"adapters.fa\"), export=True)",
            "export that node, not a path in it",
        ),
        (
            "print(str(xin.here(\"x\")))",
            "is in the output of Node('kit'), not a file of the project",
        ),
        ("xin.here(\"/abs\")", "want a path relative to this file"),
    ] {
        fs::write(dir.join("kit/__init__.py"), format!("import xin\n{code}\n")).unwrap();
        fs::write(
            dir.join("xinfile.py"),
            "import xin\nxin.use(xin.ingest(\"kit\"))\nimport kit\n",
        )
        .unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{code}: {}",
            text(&o)
        );
    }

    // Text for a job: a `xin.here` would be a path the job doesn't see; the error says how.
    let fix = "a job doesn't see it. Hand it the file as a node: xin.ingest(xin.here('tool.py'))";
    for code in [
        "xin.build(\"j\", base=xin.node(\"base\"), script=t\"python {xin.here('tool.py')}\")",
        "xin.build(\"j\", base=xin.node(\"base\"), script=t\"{[xin.here('tool.py')]:env}\")",
        "xin.build(\"j\", base=xin.node(\"base\"), script=\"x\", args=[t\"--t={xin.here('tool.py')}\"])",
        "xin.build(\"j\", base=xin.node(\"base\"), script=\"x\", env={\"T\": xin.here('tool.py')})",
        "xin.literal(\"l\", t\"{xin.here('tool.py')}\")",
        "xin.build_text(\"j\", base=xin.node(\"base\"), text=t\"{xin.here('tool.py')}\")",
    ] {
        fs::write(
            dir.join("xinfile.py"),
            format!("import xin\nxin.literal(\"base\", \"x\")\n{code}\n"),
        )
        .unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(fix),
            "{code}: {}",
            text(&o)
        );
    }
}

/// `xin.nix` without a flake (D-84): `expr` over `inputs`, references in the graph.
#[test]
fn nix_over_inputs() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("ws")).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

ws = xin.ingest("ws")
xin.nix("tools/env", expr="{ ws, system }: builtins.toFile \"x\" ws", inputs={"ws": ws})
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(
        graph.contains(r#""inputs": {"#) && graph.contains(r#""ws": "ws""#),
        "{graph}"
    );
    assert!(!graph.contains(r#""flake""#), "{graph}");

    for (bad, want) in [
        (
            r#"xin.nix("t", expr="{ system }: 1", inputs={"system": xin.ingest("ws")})"#,
            "no input can be named `system`",
        ),
        (
            r#"xin.nix("t", expr="{ a-b }: 1", inputs={"a-b": xin.ingest("ws")})"#,
            "input names are letters, digits and _ only (e.g. \"a_b\")",
        ),
        (
            r#"xin.nix("t", flake="github:a/b", attr="x", inputs={"ws": xin.ingest("ws")})"#,
            "only with an `expr` (it gets them as `inputs`), not an `attr`",
        ),
        (r#"xin.nix("t")"#, "give flake="),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{bad}\n")).unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{bad}: {}",
            text(&o)
        );
    }
}

/// A fetch's user agent and headers go into the graph; bad ones are refused there (D-120).
#[test]
fn fetch_user_agent_and_headers() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let program = |headers: &str| {
        fs::write(
            dir.join("xinfile.py"),
            format!(
                r#"import xin
xin.fetch("f", url="https://example.org/f", user_agent="Mozilla/5.0", headers={headers}, export=True)
"#
            ),
        )
        .unwrap();
    };
    program(r#"{"Referer": "https://example.org/"}"#);
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph: String = fs::read_to_string(dir.join("xin.json"))
        .unwrap()
        .split_whitespace()
        .collect();
    for want in [
        r#""user_agent":"Mozilla/5.0""#,
        r#""headers":{"Referer":"https://example.org/"}"#,
    ] {
        assert!(graph.contains(want), "{want}: {graph}");
    }
    program(r#"{"User-Agent": "x"}"#);
    let o = xin(dir, &["eval"]);
    assert!(!o.status.success());
    assert!(
        text(&o).contains("f: drv.headers.User-Agent: set it with `user_agent`"),
        "{}",
        text(&o)
    );
}

/// A server that answers each request after a while, and counts the most it had open at once.
fn slow_server() -> (
    u16,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::Arc<std::sync::Mutex<Vec<std::time::Instant>>>,
) {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (open, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let most2 = most.clone();
    let times: Arc<std::sync::Mutex<Vec<std::time::Instant>>> = Arc::default();
    let times2 = times.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let conn = conn.unwrap();
            times2.lock().unwrap().push(std::time::Instant::now());
            let (open, most) = (open.clone(), most2.clone());
            std::thread::spawn(move || {
                let now = open.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                let mut r = BufReader::new(&conn);
                let mut first = String::new();
                r.read_line(&mut first).unwrap();
                loop {
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
                open.fetch_sub(1, Ordering::SeqCst);
                let body = format!("{first}\n");
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                (&conn).write_all(head.as_bytes()).unwrap();
                (&conn).write_all(body.as_bytes()).unwrap();
            });
        }
    });
    (port, most, times)
}

/// Fetches from one server run one at a time, unless `xin.project.configure_fetch` allows more (D-121).
#[test]
fn fetches_per_host() {
    if !sandbox_tests() {
        return;
    }
    for (configure, want) in [
        ("", 1),
        (
            "xin.project.configure_fetch(\"127.0.0.1\", concurrent=2)",
            2,
        ),
    ] {
        let (port, most, _) = slow_server();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(
            dir.join("xinfile.py"),
            format!(
                r#"import xin
{configure}
for i in range(4):
    xin.fetch(f"f{{i}}", url=f"http://127.0.0.1:{port}/{{i}}", export=True)
"#
            ),
        )
        .unwrap();
        let o = xin(dir, &["build"]);
        assert!(o.status.success(), "{}", text(&o));
        assert_eq!(
            most.load(std::sync::atomic::Ordering::SeqCst),
            want,
            "{configure}"
        );
    }
}

/// A netbuild's `hosts=`: one as a str, lowercased, into `meta.hosts`; a build has none (D-121).
#[test]
fn netbuild_hosts() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let program = |kind: &str| {
        fs::write(
            dir.join("xinfile.py"),
            format!(
                "import xin\nxin.{kind}(\"n\", base=xin.ingest(\"b\", \"xinfile.py\"), script=\"true\", \
                 hosts=\"Example.org\", export=True)\n"
            ),
        )
        .unwrap();
    };
    program("netbuild");
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph: String = fs::read_to_string(dir.join("xin.json"))
        .unwrap()
        .split_whitespace()
        .collect();
    assert!(graph.contains(r#""hosts":["example.org"]"#), "{graph}");
    program("build");
    let o = xin(dir, &["eval"]);
    assert!(!o.status.success());
    assert!(
        text(&o).contains("unexpected keyword argument 'hosts'"),
        "{}",
        text(&o)
    );
}

/// `delay`: each fetch from the server starts that long after the last one ended (D-121).
#[test]
fn fetch_delay() {
    if !sandbox_tests() {
        return;
    }
    let (port, _, times) = slow_server();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        format!(
            r#"import xin
xin.project.configure_fetch("127.0.0.1", delay=1)
for i in range(3):
    xin.fetch(f"f{{i}}", url=f"http://127.0.0.1:{port}/{{i}}", export=True)
"#
        ),
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let times = times.lock().unwrap();
    assert_eq!(times.len(), 3);
    // Each one answered after 300 ms, then a second of quiet.
    for w in times.windows(2) {
        let gap = w[1] - w[0];
        assert!(gap >= std::time::Duration::from_millis(1300), "{gap:?}");
    }
}

/// `xin.project.configure_fetch` again with another value names both places (D-121).
#[test]
fn configure_fetch_twice() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nxin.project.configure_fetch(\"Example.org\", concurrent=2)\n\
         xin.project.configure_fetch(\"example.org\", concurrent=2)\n\
         xin.project.configure_fetch(\"example.org\", concurrent=3)\n",
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(!o.status.success());
    let t = text(&o);
    assert!(
        t.contains("xin.project.configure_fetch('example.org'): concurrent=2 and concurrent=3")
            && t.contains("xinfile.py:2")
            && t.contains("xinfile.py:4"),
        "{t}"
    );
}

/// `export=` on every kind of node, and `node.export()` (D-90).
#[test]
fn export_from_any_node() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("a.txt"), "a").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin
p = xin.flake("nixpkgs", "github:a/b")
p.pkg("hello", export=True)
p.with_(under="/u", allow_unfree=True).pkg("jq").export("tools")
p.pkg("curl").export(True)
p.pkg("wget").export(False)
p.expr("/tools/e", "pkgs: pkgs.hello", export="tools")
xin.nix("x/hi", flake=p, attr="hello", export="tools")
xin.ingest("a.txt", export=True)
xin.reference("r", "a.txt").export()
xin.fetch("f", url="https://example.org/f", export=True)
xin.literal("note", "n\n", export=True)
b = xin.build("two", base=xin.node("x/hi"), script="true", outputs=["one", "two"])
b.out("two").export("figures")
b.export({"one": True})
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let exports = &graph[graph.find(r#""exports""#).unwrap()..];
    for want in [
        r#""default": {"a.txt": ["out"], "f": ["out"], "nixpkgs/curl": ["out"], "nixpkgs/hello": ["out"], "note": ["out"], "r": ["out"], "two": ["one"]}"#,
        r#""figures": {"two": ["two"]}"#,
        r#""tools": {"tools/e": ["out"], "u/jq": ["out"], "x/hi": ["out"]}"#,
    ] {
        assert!(
            exports
                .replace('\n', "")
                .split_whitespace()
                .collect::<String>()
                .contains(&want.split_whitespace().collect::<String>()),
            "{want}: {exports}"
        );
    }
    for (bad, want) in [
        (
            r#"xin.ingest("a.txt", export=1)"#,
            "a.txt: export is True, False, an export's name, or a dict of outputs, not 1",
        ),
        (
            r#"xin.build("b", base=xin.ingest("a.txt"), script="true", export=None)"#,
            "or a dict of outputs, not None",
        ),
        (
            r#"xin.ingest("a.txt").export(3)"#,
            "a.txt: export is True, False, an export's name, or a dict of outputs, not 3",
        ),
        (
            r#"xin.ingest("a.txt").export({"out": "yes"})"#,
            "export= as a dict maps output names to True or False",
        ),
        (
            r#"xin.ingest("a.txt").out("out").export({"out": True})"#,
            "a.txt^out: export is True, False or an export's name",
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{bad}\n")).unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{bad}: {}",
            text(&o)
        );
    }
}

/// A library's exports where it is used: `under(export=)`, `xin.exports[...]` taken into
/// another export, and `xin.unexport` (D-98).
#[test]
fn library_exports_mapped_nested_and_removed() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin
def lib():
    xin.literal("a", "a\n", export=True)
    xin.literal("b", "b\n", export="plots")
    xin.literal("c", "c\n", export="extra")
xin.unexport("default", xin.tree["one/c"])  # before what it removes: applied last
with xin.under("one", export="qc"):
    lib()
with xin.under("two", export={"default": "qc2", "plots": False, "*": True}):
    lib()
with xin.under("three", export=False):
    lib()
xin.literal("top", "t\n", export=True)
xin.export("default", xin.exports["qc"])
xin.unexport("qc", "one/b")
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let exports: String = graph
        [graph.find(r#""exports""#).unwrap()..graph.find(r#""locations""#).unwrap()]
        .split_whitespace()
        .collect();
    for want in [
        r#""default":{"one/a":["out"],"top":["out"]}"#,
        r#""extra":{"two/c":["out"]}"#,
        r#""qc":{"one/a":["out"],"one/c":["out"]}"#,
        r#""qc2":{"two/a":["out"]}"#,
    ] {
        assert!(exports.contains(want), "{want}: {exports}");
    }
    assert!(
        !exports.contains(r#""plots""#) && !exports.contains("three/"),
        "{exports}"
    );

    let lib = "def lib():\n    xin.literal(\"a\", \"a\\n\", export=True)\n    xin.literal(\"b\", \"b\\n\", export=\"plots\")\n";
    for (bad, want) in [
        (
            r#"with xin.under("q", export={"default": "qc"}): lib()"#,
            "export 'plots' is made inside `under(export=…)`, which doesn't say where it goes",
        ),
        (
            r#"with xin.under("q", export={"default": "qc", "plots": False, "figs": "f"}): lib()"#,
            "maps 'figs', but nothing inside exported to it",
        ),
        (
            r#"with xin.under("q", export=True): lib()"#,
            "xin.under(export=…): False (no exports)",
        ),
        (
            "lib()\nxin.unexport(\"default\", \"b\")",
            "xin.unexport('default'): b isn't in the export",
        ),
        (
            "lib()\nxin.unexport(\"default\", xin.node(\"a\").out(\"dev\"))",
            "a:dev isn't in the export",
        ),
        (
            "lib()\nxin.unexport(\"figures\", \"a\")",
            "xin.unexport('figures'): there is no such export (exports: default, plots)",
        ),
        (
            "lib()\nxin.export(\"default\", xin.exports[\"qc\"])",
            "xin.exports['qc']: there is no such export",
        ),
        (
            "lib()\nxin.export(\"x\", xin.exports[\"y\"])\nxin.export(\"y\", xin.exports[\"x\"])",
            "exports take each other in: x → y → x",
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{lib}{bad}\n")).unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{bad}: {}",
            text(&o)
        );
    }
}

/// A flake whose package set is extensible (as `lib.makeExtensible` makes it), and a plain one;
/// both without inputs. Packages are files (`builtins.toFile`): no builder needed.
const EXT_FLAKE: &str = r#"{
  outputs = { self }: let
    ext = rattrs: let s = rattrs s // { extend = f: ext (final: let prev = rattrs final; in prev // f final prev); }; in s;
  in {
    legacyPackages.x86_64-linux = ext (self: { msg = "base"; tool = builtins.toFile "tool" self.msg; });
  };
}
"#;
const PLAIN_FLAKE: &str = r#"{ outputs = { self }: { packages.x86_64-linux = { tool = builtins.toFile "tool" "plain"; default = builtins.toFile "default" "the default"; }; }; }
"#;

/// Package sets (D-89): `flake.pkg/expr`, `with_(under=, config=, overlays=, inputs=)`.
#[test]
fn package_sets() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for f in ["f", "g"] {
        fs::write(dir.join(f), "x").unwrap();
    }
    for bad in [
        (
            "p = xin.flake('ext', 'github:a/b')\np.with_()",
            "give under=, config=, allow_unfree=, overlays= or inputs=",
        ),
        (
            "p = xin.flake('ext', 'github:a/b')\np.with_(under='a//b')",
            "with_(under='a//b'): a job id prefix",
        ),
        (
            "p = xin.flake('ext', 'github:a/b')\np.with_(overlays=[1])",
            "with_(overlays=…)[0]: Nix code",
        ),
        (
            "p = xin.flake('ext', 'github:a/b')\np.with_(allow_unfree=True, config={'allowUnfree': False})",
            "disagree",
        ),
        (
            "p = xin.flake('ext', 'github:a/b')\np.with_(config={'x': xin.ingest('f')})",
            "a node can't go into a Nix expression",
        ),
        (
            "p = xin.flake('ext', 'github:a/b')\nq = p.with_(inputs={'s': xin.ingest('f')})\nq.expr('t', 'p: 1', inputs={'s': xin.ingest('g')})",
            "'s' is already an input",
        ),
        (
            "p = xin.flake('ext', 'github:a/b')\nxin.nix('t', flake=p.with_(allow_unfree=True), attr='x')",
            "that's a package set; use its own .pkg",
        ),
        (
            "p = xin.flake('ext', 'github:a/b')\np.pkg('a..b')",
            "pkg('a..b'): an attribute (path)",
        ),
        (
            "p = xin.flake('ext', 'github:a/b')\np.with_(allow_unfree=True).pkg()",
            "the flake's default package doesn't come from the package set",
        ),
        // A flake's name is the key `follow` matches, not a job id; a flake isn't a job.
        (
            "xin.flake('flakes/caveman', 'github:a/b')",
            "It isn't a job id: it is the key `xin.project.follow` matches",
        ),
        (
            "xin.flake('flakes/caveman', 'github:a/b')",
            "caveman.source_node() (at /flakes/caveman)",
        ),
        ("xin.flake('ext', '')", "the second argument is a flake url"),
        (
            "xin.flake('ext', 'github:a/b').export()",
            "a flake isn't a job, it is a pin its jobs come from. Export one of them: its source with ext.source_node(export=True)",
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{}\n", bad.0)).unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(bad.1),
            "{}: {}",
            bad.0,
            text(&o)
        );
    }

    // Ids: `/<flake name>/<attr>`, `under=` absolute or relative to `xin.under`; the default
    // package at `/<flake name>`.
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin
p = xin.flake("ext", "github:a/b")
p.pkg()
p.source_node()
p.source_node(id="/src")
p.pkg("tool")
p.with_(under="/mine").pkg("a.b")
with xin.under("lib"):
    p.with_(under="rel", config={"x": 1}).pkg("tool")
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    for id in [
        r#""ext": {"#,
        r#""flakes/ext": {"#,
        r#""src": {"#,
        r#""ext/tool": {"#,
        r#""mine/a.b": {"#,
        r#""lib/rel/tool": {"#,
    ] {
        assert!(graph.contains(id), "{id}: {graph}");
    }
    assert!(
        graph.contains(r#""attr": "a.b""#),
        "an unconfigured set is `attr`, as xin.nix's: {graph}"
    );

    let nix = Command::new("nix")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !nix || std::env::var_os("XIN_SKIP_NIX_TESTS").is_some() {
        eprintln!("skipped the builds: needs Nix");
        return;
    }
    for (name, text) in [("ext", EXT_FLAKE), ("plain", PLAIN_FLAKE)] {
        let flake = dir.join("flakes").join(name);
        fs::create_dir_all(&flake).unwrap();
        fs::write(flake.join("flake.nix"), text).unwrap();
        let st = Command::new("nix")
            .args([
                "--extra-experimental-features",
                "nix-command flakes",
                "flake",
                "lock",
            ])
            .current_dir(&flake)
            .status()
            .unwrap();
        assert!(st.success());
    }
    fs::write(dir.join("msg"), "from xin").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin
p = xin.flake("ext", "./flakes/ext")
xin.export("default", p.pkg("tool"))
patched = p.with_(under="/patched", overlays=[t"final: prev: {{ msg = {'patched, '} + builtins.readFile inputs.msg; }}"],
                  inputs={"msg": xin.ingest("msg")})
xin.export("default", patched.pkg("tool"))
xin.export("config", p.with_(under="/c", config={"x": True}).pkg("tool"))
written = p.with_(under="/written", overlays=["final: prev: { msg = builtins.readFile inputs.msg; }"],
                  inputs={"msg": xin.literal("text", "a literal's file")})
xin.export("default", written.pkg("tool"))
plain = xin.flake("plain", "./flakes/plain")
xin.export("plain-tool", plain.pkg("tool"))
xin.export("plain-ov", plain.with_(under="/o", overlays=["final: prev: { }"]).pkg("tool"))
plain.pkg(export="plain-default")
plain.source_node(export="source")
"#,
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let read = |p: &str| fs::read_to_string(dir.join("results").join(p)).unwrap();
    assert_eq!(read("ext/tool"), "base");
    assert_eq!(
        read("patched/tool"),
        "patched, from xin",
        "an overlay, with an input"
    );
    assert_eq!(read("written/tool"), "a literal's file");
    let o = xin(dir, &["build", "plain-tool"]);
    assert!(o.status.success(), "a plain set's packages: {}", text(&o));
    // The default package, linked at the flake's name: no `packages.<system>.default` folder.
    let o = xin(dir, &["build", "plain-default"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("results-plain-default/plain")).unwrap(),
        "the default"
    );
    // The flake's source, as a job.
    let o = xin(dir, &["build", "source"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("results-source/flakes/plain/flake.nix")).unwrap(),
        PLAIN_FLAKE
    );

    // Config needs a nixpkgs package set; overlays an extensible one (the default is `packages`).
    let o = xin(dir, &["build", "config"]);
    assert!(
        !o.status.success() && text(&o).contains("flake 'ext': its package set isn't nixpkgs'"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["build", "plain-ov"]);
    assert!(
        !o.status.success()
            && text(&o).contains("flake 'plain': its package set takes no overlays"),
        "{}",
        text(&o)
    );
}

/// `xin.literal` (D-85): a str as written, a t-string rendered and de-indented; no nodes.
#[test]
fn literal_nodes() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r##"import xin

deps = ["pandas", "numpy"]
xin.literal("spec", {
    "pyproject.toml": t"""
        [project]
        dependencies = {deps!r}
    """,
    "raw.txt": "  kept {as} is\n",
})
xin.literal("one", "#!/bin/sh\n", filename="run.sh", executable=True)
pyproject = xin.literal("tools/pyproject.toml", t"[project]\n")
sh = xin.with_base(xin.literal("base", "x"))
sh.build("cp", script=t"cp {pyproject} .")
sh.build("dir", script=t"ls {xin.node('spec')}")
sh.build("explicit", script=t"ls $in_p", inputs={"p": pyproject})
"##,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(
        graph.contains(r#""pyproject.toml": "[project]\ndependencies = ['pandas', 'numpy']\n""#),
        "{graph}"
    );
    assert!(
        graph.contains(r#""raw.txt": "  kept {as} is\n""#),
        "{graph}"
    );
    assert!(
        graph.contains(r#""executable": ["#) && graph.contains(r#""kind": "literal""#),
        "{graph}"
    );

    // A one-file literal is its file; several files, the directory.
    assert!(
        graph.contains(r#""script": "cp $in_pyproject/pyproject.toml .\n""#),
        "{graph}"
    );
    assert!(
        graph.contains(r#""script": "ls $in_xin_node_spec\n""#),
        "{graph}"
    );
    assert!(graph.contains(r#""script": "ls $in_p\n""#), "{graph}");
    assert!(graph.contains(r##""run.sh": "#!/bin/sh\n""##), "{graph}");

    for (program, want) in [
        (
            "d = xin.literal(\"d\", \"x\")\nxin.literal(\"e\", t\"{d}\")",
            "e: e: {d} is a node: a literal is plain text",
        ),
        (
            "xin.literal(\"my file.txt\", \"x\")",
            "name the file separately: xin.literal(\"spec\", text, filename='my file.txt')",
        ),
        (
            "xin.literal(\"d\", {\"a\": \"x\"}, filename=\"b\")",
            "filename= is for one file",
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{program}\n")).unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{program}: {}",
            text(&o)
        );
    }
}

/// A project with a busybox base (`base/`, the applets the D-140 helpers need) and `data/a.txt`.
fn write_project(dir: &Path, program: &str) {
    let bin = dir.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(
        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
        bin.join("busybox"),
    )
    .unwrap();
    for a in [
        "sh", "echo", "cat", "printf", "mkdir", "cp", "chmod", "find", "sed", "ln", "readlink",
        "dirname",
    ] {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
    }
    fs::create_dir_all(dir.join("data")).unwrap();
    fs::write(dir.join("data/a.txt"), "A\n").unwrap();
    fs::write(dir.join("xinfile.py"), program).unwrap();
}

/// D-181: an ingested or referenced file is a directory holding it under its name, and a job
/// gets the file in it wherever it is used: in a script, as `script=`, in `inputs=` and in
/// `args=`. A path to it written into a file (a config, by `build_text`) holds in the jobs that
/// get only that file, and outside the sandbox. A snapshot's clone gets the file back as it is.
#[test]
fn an_ingested_or_referenced_file_keeps_its_name() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    write_project(
        &dir,
        r##"import xin

sh = xin.with_base(xin.ingest("base"))
tool = xin.ingest(xin.here("tool.sh"))
a = xin.ingest("raw/a", "data/a.txt")
r = xin.reference("raw/r", "data/r.txt")
r2 = xin.reference("raw/r2", "data/r.txt", name="ref.txt")
sh.build("run", script=tool, export=True)
sh.build("seen", script=t"""
    basename {tool} > out.txt
    ls $(dirname {tool}) >> out.txt
    basename $in_c >> out.txt
    basename "$1" >> out.txt
    cat {a} >> out.txt
    ls $(dirname {r}) >> out.txt
    cat {r} >> out.txt
    ls $(dirname {r2}) >> out.txt
    """, inputs={"c": a}, args=[a], export=True)
cfg = sh.build_text("cfg", {"etc/files": t"{a}\n{r}\n{r2}\n"}, export=True)
sh.build("via_cfg", script=t"""
    d={cfg}/etc
    while read f; do basename $f; ls $(dirname $d/$f); cat $d/$f; done < $d/files > out.txt
    """, export=True)
"##,
    );
    for applet in ["basename", "ls"] {
        fs_err::os::unix::fs::symlink("busybox", dir.join("base/bin").join(applet)).unwrap();
    }
    fs::write(dir.join("tool.sh"), "echo ran > out.txt\n").unwrap();
    fs::write(dir.join("data/r.txt"), "R\n").unwrap();
    let o = xin(&dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(graph.contains(r#""tool.sh:out/tool.sh""#), "{graph}");
    assert!(graph.contains(r#""raw/a:out/a.txt""#), "{graph}");
    assert!(graph.contains(r#""raw/r:out/r.txt""#), "{graph}");
    assert!(graph.contains(r#""raw/r2:out/ref.txt""#), "{graph}");
    assert_eq!(
        fs::read_to_string(dir.join("results/run/out.txt")).unwrap(),
        "ran\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("results/seen/out.txt")).unwrap(),
        "tool.sh\ntool.sh\na.txt\na.txt\nA\nr.txt\nR\nref.txt\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("results/via_cfg/out.txt")).unwrap(),
        "a.txt\na.txt\nA\nr.txt\nr.txt\nR\nref.txt\nref.txt\nR\n"
    );
    // Outside the sandbox: `../../<sh>/<hex>/<name>`, from where the file is.
    let etc = fs::canonicalize(dir.join("results/cfg/etc")).unwrap();
    let files = fs::read_to_string(etc.join("files")).unwrap();
    let got: Vec<String> = files
        .lines()
        .map(|f| fs::read_to_string(etc.join(f)).unwrap())
        .collect();
    assert_eq!(got, ["A\n", "R\n", "R\n"], "{files}");
    assert!(!files.contains('@'), "{files}");

    // The pin is of the data, not of its directory: a second build changes nothing, and
    // another name is not a change of the data.
    let lock = fs::read_to_string(dir.join("xin.lock")).unwrap();
    let data = xin_store::tree::Node::file(false, b"R\n").oh().to_string();
    assert!(lock.contains(&data), "{data}: {lock}");
    let program = fs::read_to_string(dir.join("xinfile.py")).unwrap();
    let renamed = program.replace("name=\"ref.txt\"", "name=\"other.txt\"");
    assert_ne!(renamed, program);
    fs::write(dir.join("xinfile.py"), renamed).unwrap();
    let o = xin(&dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(fs::read_to_string(dir.join("xin.lock")).unwrap(), lock);

    let o = xin(&dir, &["snapshot", "clone", "HEAD", "../clone"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(tmp.path().join("clone/data/a.txt")).unwrap(),
        "A\n"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("clone/tool.sh")).unwrap(),
        "echo ran > out.txt\n"
    );

    // A path inside a file is nothing.
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nxin.ingest(\"data/a.txt\") / \"x\"\n",
    )
    .unwrap();
    let o = xin(&dir, &["eval"]);
    assert!(
        !o.status.success() && text(&o).contains("is a file, a.txt: there is nothing inside it"),
        "{}",
        text(&o)
    );

    // `name=` is for a file, one path segment, and one node has one name.
    for (program, error) in [
        (
            r#"xin.ingest("data", name="d")"#,
            "data is a directory: only a file takes a name",
        ),
        (
            r#"xin.ingest("data/a.txt", name="x/y")"#,
            "name='x/y' is not a file name",
        ),
        (
            r#"xin.ingest("data/a.txt", name="..")"#,
            "name='..' is not a file name",
        ),
        (
            "xin.ingest(\"data/a.txt\")\nxin.ingest(\"data/a.txt\", name=\"b.txt\")",
            "data/a.txt is declared twice, differently:\n    name: 'a.txt'\n          vs 'b.txt'",
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{program}\n")).unwrap();
        let o = xin(&dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(error),
            "{program}: {}",
            text(&o)
        );
    }
}

/// D-182: a fetched file is named too, after its URL or by `name=`: in jobs, in a file that lists
/// it, for a job that gets only that file, and outside the sandbox.
#[test]
fn a_fetched_file_keeps_its_name() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let up = tmp.path().join("up");
    fs::create_dir(&up).unwrap();
    fs::write(up.join("a b.txt"), "A\n").unwrap();
    fs::write(up.join("helper-1.py"), "N = 7\n").unwrap();
    assert!(
        std::process::Command::new("sh")
            .args(["-c", "echo G | gzip > g.fa.gz"])
            .current_dir(&up)
            .status()
            .unwrap()
            .success()
    );
    let program = r##"import xin

UP = "file://@UP@"
sh = xin.with_base(xin.ingest("base"))
a = xin.fetch("dl/a", url=f"{UP}/a%20b.txt")
g = xin.fetch("dl/g", url=f"{UP}/g.fa.gz", unpack="decompress")
n = xin.fetch("dl/n", url=f"{UP}/g.fa.gz", name="reads.gz")
xin.use(xin.fetch("helper", url=f"{UP}/helper-1.py"))
import helper

sh.build("seen", script=t"""
    basename "{g}" > out.txt
    ls $(dirname {g}) >> out.txt
    cat {g} >> out.txt
    basename "$in_c" >> out.txt
    basename "$1" >> out.txt
    echo {helper.N} >> out.txt
    """, inputs={"c": a}, args=[n], export=True)
cfg = sh.build_text("cfg", {"etc/files": t"{a}\n{g}\n{n}\n"}, export=True)
sh.build("via_cfg", script=t"""
    d={cfg}/etc
    while read f; do basename "$f"; wc -c < "$d/$f"; done < $d/files > out.txt
    """, export=True)


async def main() -> None:
    print("got", (await xin.read_text(g)).strip())
"##
    .replace("@UP@", &up.display().to_string());
    write_project(&dir, &program);
    for applet in ["basename", "ls", "wc"] {
        fs_err::os::unix::fs::symlink("busybox", dir.join("base/bin").join(applet)).unwrap();
    }
    let o = xin(&dir, &["build"]);
    assert!(
        o.status.success() && text(&o).contains("got G"),
        "{}",
        text(&o)
    );
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    for want in [
        r#""dl/a:out/a b.txt""#,
        r#""dl/g:out/g.fa""#,
        r#""dl/n:out/reads.gz""#,
    ] {
        assert!(graph.contains(want), "{want}: {graph}");
    }
    assert_eq!(
        fs::read_to_string(dir.join("results/seen/out.txt")).unwrap(),
        "g.fa\ng.fa\nG\na b.txt\nreads.gz\n7\n"
    );
    let size = fs::metadata(up.join("g.fa.gz")).unwrap().len();
    assert_eq!(
        fs::read_to_string(dir.join("results/via_cfg/out.txt")).unwrap(),
        format!("a b.txt\n2\ng.fa\n2\nreads.gz\n{size}\n")
    );
    let etc = fs::canonicalize(dir.join("results/cfg/etc")).unwrap();
    let files = fs::read_to_string(etc.join("files")).unwrap();
    for (f, name) in files.lines().zip(["a b.txt", "g.fa", "reads.gz"]) {
        assert!(etc.join(f).is_file() && f.ends_with(name), "{files}");
    }

    // Another name: the pin holds, and nothing is downloaded (upstream is gone).
    let lock = fs::read_to_string(dir.join("xin.lock")).unwrap();
    fs::remove_dir_all(&up).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        program.replace("reads.gz", "other.gz"),
    )
    .unwrap();
    let o = xin(&dir, &["build", "--dry-run"]);
    assert!(!text(&o).contains("fetch"), "{}", text(&o));
    let o = xin(&dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(fs::read_to_string(dir.join("xin.lock")).unwrap(), lock);
    assert!(
        fs::read_to_string(dir.join("results/seen/out.txt"))
            .unwrap()
            .contains("other.gz")
    );

    // The name of the URL, and names refused.
    let eval = |call: &str| {
        fs::write(
            dir.join("xinfile.py"),
            format!("import xin\nxin.fetch(\"x/last\", {call}, export=True)\n"),
        )
        .unwrap();
        let o = xin(&dir, &["eval"]);
        let graph: String = fs::read_to_string(dir.join("xin.json")).unwrap();
        (o.status.success(), text(&o), graph)
    };
    for (call, name) in [
        (r#"url="https://e.org/f/x.fa.gz?download=1#y""#, "x.fa.gz"),
        (
            r#"url=["https://e.org/m.gz", "https://e.org/o.gz"]"#,
            "m.gz",
        ),
        (r#"url="https://e.org/x.TGZ", unpack="decompress""#, "x.tar"),
        (r#"url="https://e.org/.gz", unpack="decompress""#, ".gz"),
        (r#"url="https://e.org/a%2Fb""#, "a%2Fb"),
        (r#"url="https://e.org/f/""#, "last"),
        (r#"url="https://e.org""#, "last"),
    ] {
        let (ok, out, graph) = eval(call);
        assert!(ok, "{call}: {out}");
        assert!(
            graph.contains(&format!("\"name\": \"{name}\"")),
            "{call}: {graph}"
        );
    }
    let (ok, out, graph) = eval(r#"url="https://e.org/x.tgz", unpack="tar""#);
    assert!(ok && !graph.contains("\"name\""), "{out}\n{graph}");
    for (call, error) in [
        (r#"url="https://e.org/x", name="a/b""#, "is not a file name"),
        (
            r#"url="https://e.org/x.tgz", unpack="tar", name="a""#,
            "only a file takes a name",
        ),
        (
            r#"git="https://e.org/x", name="a""#,
            "only a file takes a name",
        ),
    ] {
        let (ok, out, _) = eval(call);
        assert!(!ok && out.contains(error), "{call}: {out}");
    }
}

/// D-140: `build_text` writes a node as its path relative to the file it is in, so the path
/// holds in a job that uses the file (the node comes along, as a runtime reference) and in the
/// store outside the sandbox.
#[test]
fn build_text_writes_paths_relative_to_the_file() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_project(
        dir,
        r##"import xin

sh = xin.with_base(xin.ingest("base"))
data = xin.ingest("data")
one = xin.literal("one.txt", "1\n")
n = 7
cfg = sh.build_text("cfg", {
    "top.txt": t"""
        data: {data}
        file: {data / "a.txt"}
        one: {one}
        n: {n:03d} {"it's"!r}
          indented
        """,
    "etc/deep/x.txt": t"{data}/a.txt",
    "copy.txt": one,
}, export=True)
sh.build("use", script=t"""
    d={cfg}/etc/deep
    cat "$d/$(cat $d/x.txt)" {cfg}/copy.txt > out.txt
    """, export=True)
"##,
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("results/use/out.txt")).unwrap(),
        "A\n1\n"
    );
    let top = fs::read_to_string(dir.join("results/cfg/top.txt")).unwrap();
    let lines: Vec<&str> = top.lines().collect();
    assert_eq!(lines.len(), 5, "{top}");
    assert!(
        lines[0].starts_with("data: ../../") && !lines[0].contains("$"),
        "{top}"
    );
    assert!(
        lines[1].starts_with("file: ../../") && lines[1].ends_with("/a.txt"),
        "{top}"
    );
    assert!(
        lines[2].starts_with("one: ../../") && lines[2].ends_with("/one.txt"),
        "{top}"
    );
    assert_eq!(lines[3], "n: 007 \"it's\"", "{top}");
    assert_eq!(lines[4], "  indented", "{top}");

    // Outside the sandbox, from where the file is.
    let deep = fs::canonicalize(dir.join("results/cfg/etc/deep")).unwrap();
    let rel = fs::read_to_string(deep.join("x.txt")).unwrap();
    let rel = rel.trim_end();
    assert!(rel.starts_with("../../../../"), "{rel}");
    assert_eq!(fs::read_to_string(deep.join(rel)).unwrap(), "A\n");

    for (program, want) in [
        (
            "d = [xin.ingest(\"data\")]\nxin.build_text(\"e\", t\"{d}\", base=xin.ingest(\"base\"))",
            "e: e: {d} isn't one node",
        ),
        (
            "xin.build_text(\"e\", {\"../x\": \"\"}, base=xin.ingest(\"base\"))",
            "'../x' isn't a relative path",
        ),
        (
            "d = xin.ingest(\"data\")\nxin.literal(\"e\", t\"{d}\")",
            "xin.build_text writes text with nodes in it",
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{program}\n")).unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{program}: {}",
            text(&o)
        );
    }
}

/// D-140: `Builder.script` makes `bin/<name>`, a launcher that finds itself and runs the
/// interpreter on the script, with `path=`'s tools on `PATH`; nodes in the script resolve
/// against the script's own location, whatever the working directory.
#[test]
fn scripts_find_their_interpreter_from_where_they_are() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_project(
        dir,
        r##"import xin

sh = xin.with_base(xin.ingest("base"))
data = xin.ingest("data")
greet = sh.build_text("greet", {"bin/greet": "#!/bin/sh\necho greeted\n"}, executable=["bin/greet"])
qc = sh.script("tools/qc", t"""
    cat {data / "a.txt"}
    greet
    echo "$1"
    """, path=[greet], export=True)
sh.build("run", script=t"""
    qc one > out.txt
    q=$(readlink -f {qc / "bin/qc"})
    mkdir sub
    cd sub
    "$q" two >> ../out.txt
    """, path=[qc], export=True)
py = sh.builder(xin.ingest("data"), "a.txt", lang="python")
py.script("tools/pyqc", t"print(open({data / 'a.txt'}).read())", name="pyqc", export=True)
"##,
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("results/run/out.txt")).unwrap(),
        "A\ngreeted\none\nA\ngreeted\ntwo\n"
    );
    let launcher = fs::read_to_string(dir.join("results/tools/qc/bin/qc")).unwrap();
    assert!(launcher.starts_with("#!/bin/sh\n"), "{launcher}");
    assert!(
        launcher.contains(r#"exec /bin/sh "$_xin_here/.qc-wrapped" "$@""#),
        "{launcher}"
    );
    let py = fs::read_to_string(dir.join("results/tools/pyqc/bin/.pyqc-wrapped")).unwrap();
    assert!(py.starts_with("import os as _xin_os\n"), "{py}");
    assert!(
        py.contains(r#"print(open(_xin_p("../../../"#) && py.contains(r#"/a.txt")).read())"#),
        "{py}"
    );
    let launcher = fs::read_to_string(dir.join("results/tools/pyqc/bin/pyqc")).unwrap();
    assert!(
        launcher.contains(r#"exec "$(_xin_p '../../../"#),
        "{launcher}"
    );
}

/// The inputs of the job `id` in `xin.json`, and which of them are on its `PATH`.
fn tools_of(dir: &Path, id: &str) -> String {
    use xin_store::Value;
    let text = |v: &Value| match v {
        Value::Str(s) => s.clone(),
        v => panic!("{v:?}"),
    };
    let mut v = Value::decode_lenient(&fs::read(dir.join("xin.json")).unwrap()).unwrap();
    for k in ["nodes", id, "drv"] {
        let Value::Object(mut o) = v else {
            panic!("{v:?}")
        };
        v = o.remove(k).unwrap();
    }
    let Value::Object(drv) = v else {
        panic!("{v:?}")
    };
    let (Value::Object(inputs), Value::Array(path)) = (&drv["inputs"], &drv["path"]) else {
        panic!("{drv:?}")
    };
    let inputs: Vec<String> = inputs
        .iter()
        .map(|(k, v)| format!("{k}={}", text(v)))
        .collect();
    let path: Vec<String> = path.iter().map(text).collect();
    format!("{} PATH={}", inputs.join(" "), path.join(":"))
}

/// `path=` gives each tool an input of its own, also where one has its name already: the
/// script's `{samtools}` stays what it says, and two versions of a tool can be on `PATH`.
#[test]
fn a_tool_never_takes_an_inputs_name() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let oh = format!("oh_{}", "0".repeat(64));
    fs::write(
        dir.join("xinfile.py"),
        format!(
            r##"import xin

sh = xin.with_base("{oh}")
samtools = sh.build("old/samtools", script=t"true")
new = sh.build("new/samtools", script=t"true")
sh.build("script", script=t"cat {{samtools}}/x", path=[new], export=True)
sh.build("inputs", script=t"true", inputs={{"samtools": samtools}}, path=new, export=True)
sh.build("both", script=t"true", path=[samtools, new], export=True)
sh.build("same", script=t"cat {{new}}/x", path=[new], export=True)
"##
        ),
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let two = "samtools=old/samtools samtools_2=new/samtools";
    assert_eq!(tools_of(dir, "script"), format!("{two} PATH=samtools_2"));
    assert_eq!(tools_of(dir, "inputs"), format!("{two} PATH=samtools_2"));
    assert_eq!(
        tools_of(dir, "both"),
        format!("{two} PATH=samtools:samtools_2")
    );
    assert_eq!(tools_of(dir, "same"), "new=new/samtools PATH=new");
}

/// `set(path=…)` takes what `build(path=…)` does: the tools replace the declared ones, whose
/// inputs go; the script's stay, and a builder's interpreter stays first.
#[test]
fn set_changes_the_tools() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let oh = format!("oh_{}", "0".repeat(64));
    fs::write(
        dir.join("xinfile.py"),
        format!(
            r##"import xin

sh = xin.with_base("{oh}")
a, b, python = (sh.build(x, script=t"true") for x in ["tools/a", "tools/b", "python"])
py = sh.builder(python, "bin/python3")
sh.build("added", script=t"true", export=True).set(path=[a, b.out("out")])
sh.build("one", script=t"true", export=True).set(path=a)
sh.build("replaced", script=t"true", path=[a], export=True).set(path=[b], override=True)
sh.build("used", script=t"cat {{a}}/x", path=[a], export=True).set(path=[b], override=True)
sh.build("script", script=t"cat {{a}}/x", path=[b], export=True).set(path=[a], script=t"cat {{b}}/x", override=True)
py.build("py", script=t"print({{a}})", export=True)
xin.tree["p?"].set(path=[b])
sh.build("twice", script=t"true", export=True).set(path=[a]).set(path=[xin.node("tools/a")])
sh.build("again", script=t"true", inputs={{"b": a}}, export=True).set(path=[b])
"##
        ),
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    for (id, want) in [
        ("added", "a=tools/a b=tools/b:out PATH=a:b"),
        ("one", "a=tools/a PATH=a"),
        ("replaced", "b=tools/b PATH=b"),
        ("used", "a=tools/a b=tools/b PATH=b"),
        ("script", "a=tools/a b=tools/b PATH=a"),
        ("py", "a=tools/a b=tools/b builder=python PATH=builder:b"),
        ("twice", "a=tools/a PATH=a"),
        ("again", "b=tools/a b_2=tools/b PATH=b_2"),
    ] {
        assert_eq!(tools_of(dir, id), want, "{id}");
    }
}

/// The helper a node in a Python script needs goes below what has to come first in one: its
/// docstring and `from __future__` imports.
#[test]
fn a_python_scripts_first_statements_stay_first() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_project(
        dir,
        r##"import xin

sh = xin.with_base(xin.ingest("base"))
data = xin.ingest("data")
py = sh.builder(data, "a.txt", lang="python")
py.script("future", t'''
    #!/usr/bin/env python3
    """Reads {data}."""

    from __future__ import (
        annotations,
    )
    print(open({data / "a.txt"}).read())
    ''', export=True)
py.script("plain", t"import sys\nprint({data})", export=True)
py.script("not-python", t"%magic\nprint({data})", export=True)
"##,
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let script =
        |n: &str| fs::read_to_string(dir.join(format!("results/{n}/bin/.{n}-wrapped"))).unwrap();
    let future = script("future");
    let lines: Vec<&str> = future.lines().collect();
    assert_eq!(lines[0], "#!/usr/bin/env python3");
    assert!(lines[1].starts_with("\"\"\"Reads _xin_p("), "{future}");
    assert_eq!(
        lines[2..7],
        [
            "",
            "from __future__ import (",
            "    annotations,",
            ")",
            "import os as _xin_os"
        ]
    );
    assert!(
        lines.last().unwrap().starts_with("print(open(_xin_p("),
        "{future}"
    );
    // Nothing that comes first, or nothing we can read: at the top.
    for n in ["plain", "not-python"] {
        let s = script(n);
        assert!(s.starts_with("import os as _xin_os\n"), "{s}");
    }
}

/// D-140: `symlink_join` links each node's files under its place, relative links, first wins.
#[test]
fn symlink_join_merges_trees() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_project(
        dir,
        r##"import xin

sh = xin.with_base(xin.ingest("base"))
data = xin.ingest("data")
a = sh.build_text("a", {"bin/x": "a-x\n", "share/a": "a\n"})
b = sh.build_text("b", {"bin/x": "b-x\n", "bin/y": "b-y\n"})
both = sh.symlink_join("both", [a, b], export=True)
farm = sh.symlink_join("farm", {"": a, "cfg/one.txt": xin.literal("one.txt", "1\n"), "d": data}, export=True)
sh.build("use", script=t"cat {both}/bin/x {both}/bin/y {both}/share/a {farm}/cfg/one.txt {farm}/d/a.txt {farm}/bin/x > out.txt", export=True)
"##,
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("results/use/out.txt")).unwrap(),
        "a-x\nb-y\na\n1\nA\na-x\n"
    );
    let farm = fs::canonicalize(dir.join("results/farm")).unwrap();
    let link = fs::read_link(farm.join("d/a.txt")).unwrap();
    assert!(link.to_str().unwrap().starts_with("../../../"), "{link:?}");
    assert_eq!(fs::read_to_string(farm.join("d/a.txt")).unwrap(), "A\n");
}

/// A literal with one file is that file for a job too: in a list, in `inputs=`, in `args=`.
#[test]
fn a_one_file_literal_is_a_file_for_jobs() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_project(
        dir,
        r##"import xin

sh = xin.with_base(xin.ingest("base"))
a, b = xin.literal("a", "A\n", filename="sub/a.txt"), xin.literal("b", "B\n")
sh.build("use", script=t"""
    cat {[a, b]} $in_named "$@" {a} {a / "sub/a.txt"} > out.txt
""", inputs={"named": a}, args=[[b, a]], export=True)
"##,
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("results/use/out.txt")).unwrap(),
        "A\nB\nA\nB\nA\nA\nA\n"
    );
}

/// D-164: `pick_file` passes one file of a node on, so the jobs that use it rerun only when
/// that file changes; the copies are hard links of the input's file.
#[test]
fn pick_file_cuts_off_reruns_and_costs_no_space() {
    use std::os::unix::fs::MetadataExt;
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_project(
        dir,
        r##"import xin

sh = xin.with_base(xin.ingest("base"))
data = xin.ingest("data")
pick = sh.pick_file("pick", data / "big.bin", export=True)
sh.build("use", script=t"cat {pick} > again.bin", export=True)
"##,
    );
    let big: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(dir.join("data/big.bin"), &big).unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let ino = |p: &str| fs::metadata(dir.join(p)).unwrap().ino();
    assert_eq!(fs::read(dir.join("results/pick/big.bin")).unwrap(), big);
    assert_eq!(ino("results/pick/big.bin"), ino("results/use/again.bin"));
    assert_eq!(
        fs::metadata(dir.join("results/pick/big.bin"))
            .unwrap()
            .nlink(),
        3
    );

    // Another file of `data` changes: `pick` runs again, `use` doesn't.
    fs::write(dir.join("data/a.txt"), "changed\n").unwrap();
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("built     pick") && !out.contains("built     use"),
        "{out}"
    );
}

/// D-141: `xin.flake(…, override_inputs=)` goes into each of its nodes as `override_inputs`;
/// a flake given as an override is its url after `follow`, also a `follow` declared later.
#[test]
fn flake_input_overrides() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r##"import xin

np = xin.flake("nixpkgs", "github:NixOS/nixpkgs/aaa")
lt = xin.flake("labtools", "github:lab/tools/bbb",
               override_inputs={"nixpkgs": np, "utils/nixpkgs": "github:x/y"})
lt.pkg("tool")
np.pkg("hello")
xin.project.follow("nixpkgs", "github:NixOS/nixpkgs/ccc")
"##,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(
        graph.contains(
            r#""flake": "github:lab/tools/bbb",
        "override_inputs": {
          "nixpkgs": "github:NixOS/nixpkgs/ccc",
          "utils/nixpkgs": "github:x/y"
        }"#
        ),
        "{graph}"
    );
    assert_eq!(graph.matches("override_inputs").count(), 1, "{graph}");

    for (program, want) in [
        (
            "xin.flake(\"t\", \"github:a/b\", override_inputs={\"../x\": \"github:c/d\"}).pkg(\"x\")",
            "an input path is the input's name",
        ),
        (
            "a = xin.flake(\"a\", \"github:a/b\", override_inputs={\"x\": \"github:c/d\"})\n\
             xin.flake(\"t\", \"github:a/b\", override_inputs={\"a\": a}).pkg(\"x\")",
            "has inputs overridden itself",
        ),
        (
            "xin.flake(\"t\", \"github:a/b\", override_inputs={\"x\": 3}).pkg(\"x\")",
            "a flake url, or a flake (xin.flake), not 3",
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{program}\n")).unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{program}: {}",
            text(&o)
        );
    }
}

/// D-115, D-43: a fetch can be ephemeral and placed, where it is declared or later with `set`
/// (as a build can); it takes no other build hints.
#[test]
fn fetch_hints() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

xin.fetch("a", url="https://example.org/a", ephemeral=True)
b = xin.fetch("b", url="https://example.org/b")
b.set(ephemeral=True)
xin.fetch("c/d", url="https://example.org/d")
xin.tree["c/*"].set(ephemeral=True)
xin.fetch("e", url="https://example.org/e")
lab = xin.project.store("lab", "/srv/lab")
xin.fetch("p", url="https://example.org/p", store=lab)
xin.fetch("q", url="https://example.org/q").set(store="lab")
xin.fetch("r", url="https://example.org/r", store="here")
xin.project.store("here", local=True)
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let json = fs::read_to_string(dir.join("xin.json")).unwrap();
    let graph = xin_graph::parse(&json).unwrap_or_else(|e| panic!("{e:?}\n{json}"));
    assert_eq!(graph.ephemeral_jobs(), ["a", "b", "c/d"], "{json}");
    let placed = |id: &str| graph.nodes[id].placed();
    assert_eq!(
        [placed("p"), placed("q"), placed("r"), placed("a")],
        [Some("lab"), Some("lab"), None, None],
        "{json}"
    );

    fs::write(
        dir.join("xinfile.py"),
        "import xin\nxin.fetch(\"f\", url=\"https://example.org/f\").set(cpus=2)\n",
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(
        !o.status.success() && text(&o).contains("unknown field 'cpus' for a node of kind fetch"),
        "{}",
        text(&o)
    );
}

/// A plain-string script is used as written: no substitution, no de-indenting; in a builder's
/// language too. A node in an f-string is still caught.
#[test]
fn plain_string_scripts() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("base")).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

sh = xin.with_base(xin.ingest("base"))
data = xin.ingest("base")
sh.build("awk", script="  awk '{ print $1 }' $in_d > out.txt", inputs={"d": data})
py = sh.builder(xin.ingest("base"), "bin/python3")
py.build("py", script="print({1: 2})")
sh.build("later", script=t"echo {data}")
xin.tree["later"].set(script="echo set", override=True)
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(
        graph.contains(r#""script": "  awk '{ print $1 }' $in_d > out.txt""#),
        "{graph}"
    );
    assert!(graph.contains(r"print({1: 2})\nXIN_"), "{graph}");
    assert!(graph.contains(r#""script": "echo set""#), "{graph}");

    fs::write(
        dir.join("xinfile.py"),
        "import xin\nd = xin.ingest(\"base\")\nxin.build(\"x\", base=d, script=f\"cat {d}\")\n",
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(
        !o.status.success() && text(&o).contains("can't be formatted: an f-string? Use a t-string"),
        "{}",
        text(&o)
    );
}

/// A builder with a prelude (D-91): the job's script runs the runner with the prelude and the
/// body, and `meta.fork` says which part is which, and which inputs are the prelude's.
#[test]
fn preludes() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("base")).unwrap();
    fs::write(dir.join("setup.py"), "X = 1\n").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

sh = xin.with_base(xin.ingest("base"))
index = xin.ingest("index", "base")
reads = xin.ingest("reads", "setup.py")
py = sh.builder(xin.ingest("python", "base"), "bin/python3")
fast = py.prelude("align/prelude", t"idx = open({index}).name\nn = {4:env}").prelude("align/prelude", xin.ingest("setup.py"))
fast.build("align/s1", script=t"print(idx, open({reads}).read())", args=[reads, "out.txt"])
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    for want in [
        r#""host": "align/prelude""#,
        r#""inputs": [
            "builder",
            "index",
            "prelude"
          ]"#,
        r#""env": [
            "p_4"
          ]"#,
        r#""args": [{"input": "reads"}, "out.txt"]"#,
        r#"{
            "file": "$in_prelude"
          }"#,
        "cat > /tmp/xin-prelude-1.py <<",
        r#"exec $in_builder/bin/python3 /tmp/xin-run.py /tmp/xin-prelude-1.py $in_prelude -- /tmp/xin-script.py \"$@\"\n"#,
    ] {
        let flat = |s: &str| s.split_whitespace().collect::<String>();
        assert!(flat(&graph).contains(&flat(want)), "{want}\n{graph}");
    }

    for (program, want) in [
        (
            "sh.prelude('h', t'x = 1')",
            "only a Python builder has a prelude",
        ),
        ("py.prelude('a/../b', t'x = 1')", "the id is a job id"),
        (
            "py.prelude('index', t'x = 1').build('j', script=t'print(x)')",
            "\"index\" is a job: a fork host's id can't be one",
        ),
        (
            "py.prelude('h', t'x = 1').netbuild('j', script=t'print(x)')",
            "a netbuild has no prelude",
        ),
    ] {
        fs::write(
            dir.join("xinfile.py"),
            format!("import xin\n\nsh = xin.with_base(xin.ingest('base'))\nindex = xin.ingest('index', 'base')\npy = sh.builder(xin.ingest('python', 'base'), 'bin/python3')\n{program}\n"),
        )
        .unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{program}: {}",
            text(&o)
        );
    }
}

/// `node.version` of a nix node: its store path's name, split as Nix's parseDrvName does.
#[test]
fn nix_node_versions() {
    if !sandbox_tests()
        || std::env::var_os("XIN_SKIP_NIX_TESTS").is_some()
        || !xin_sandbox::nix::available()
    {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

hello = xin.nix("hello", expr='{ system }: builtins.toFile "hello-1.2.3-rc1" "x"')
plain = xin.nix("plain", expr='{ system }: builtins.toFile "plain-tool" "x"')


async def main() -> None:
    print("version:", await hello.version)
    await plain.version
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    let out = text(&o);
    assert!(out.contains("version: 1.2.3-rc1"), "{out}");
    assert!(
        !o.status.success() && out.contains("has no version in its name ('plain-tool')"),
        "{out}"
    );
}

/// A read of a file the job didn't write says what its output has instead: nothing, or its
/// entries (of the deepest directory of the path that exists).
#[test]
fn reads_of_missing_files() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let bin = dir.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(
        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
        bin.join("busybox"),
    )
    .unwrap();
    for a in ["sh", "touch", "mkdir", "true"] {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
    }
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

sh = xin.with_base(xin.ingest("base"))
empty = sh.build("empty", script=t"true")
some = sh.build("some", script=t"touch a.txt; mkdir sub; touch sub/b.txt")


async def main() -> None:
    for n, p in [(empty, "x.txt"), (some, "x.txt"), (some, "sub/c.txt"), (some, "no/c.txt")]:
        try:
            await xin.read_text(n, p)
        except xin.XinError as e:
            print("ERR", e)
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    for want in [
        r#"xin.read empty:out "x.txt": not there: the output is empty (did the job write "x.txt"?)"#,
        r#"xin.read some:out "x.txt": not there: the output has a.txt, sub/"#,
        r#"xin.read some:out "sub/c.txt": not there: "sub" has b.txt"#,
        r#"xin.read some:out "no/c.txt": not there: the output has a.txt, sub/"#,
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }
}

/// D-149: a read without a path of an output holding one file reads that file; otherwise it
/// says what the output has.
#[test]
fn reads_of_sole_files() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let bin = dir.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(
        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
        bin.join("busybox"),
    )
    .unwrap();
    for a in ["sh", "echo", "mkdir", "true", "touch"] {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
    }
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

sh = xin.with_base(xin.ingest("base"))
one = sh.build("one", script=t"echo '[3]' > n.json")
empty = sh.build("empty", script=t"true")
two = sh.build("two", script=t"touch a.txt b.txt")
sub = sh.build("sub", script=t"mkdir d")


async def main() -> None:
    print("GOT", (await xin.read_json(one))[0], repr(await xin.read(one)))
    for n in [empty, two, sub]:
        try:
            await xin.read_text(n)
        except xin.XinError as e:
            print("ERR", e)
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    for want in [
        r#"GOT 3 '[3]\n'"#,
        "xin.read empty:out: the output is an empty directory, so there is no file to read",
        "xin.read two:out: the output is a directory, not a single file; name the file to read: it has a.txt, b.txt",
        "xin.read sub:out: the output is a directory, not a single file; name the file to read: it has d/",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }
}

/// The build for reads is evaluated in the build's process and writes no snapshot: a build is
/// one snapshot, whose lock before is the lock from before the program ran, so the pins made for
/// reads are its changes.
#[test]
fn rounds_write_no_snapshot() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let served = tmp.path().join("served.txt");
    fs::write(&served, "hello").unwrap();
    fs::create_dir(dir.join("p")).unwrap();
    let dir = dir.join("p");
    fs::write(
        dir.join("xinfile.py"),
        format!(
            r#"import xin

f = xin.fetch("f", url="file://{}")


async def main() -> None:
    print("got", await xin.read_text(f))
"#,
            served.display()
        ),
    )
    .unwrap();
    let o = xin(&dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("--- IFD: building f") && out.contains("got hello"),
        "{out}"
    );
    assert!(dir.join("xin.lock").exists(), "{out}");
    let store = xin_store::Store::open(&dir.join(".xin/store"), None).unwrap();
    let history = store.history().unwrap();
    assert_eq!(history.len(), 1, "{out}");
    let rec = store.snapshot_record(&history[0].snap).unwrap();
    let xin_store::Value::Object(m) = rec else {
        panic!("a snapshot is an object")
    };
    assert_eq!(m.get("config_before"), Some(&xin_store::Value::Null));
    // The snapshot records the job built for the read as that build left it (D-126): the
    // build then found it cached.
    assert_eq!(
        job_state(&store, &history[0].snap, "f").as_deref(),
        Some("fetched"),
        "{out}"
    );
}

/// The state a snapshot's result records for `job`.
fn job_state(store: &xin_store::Store, snap: &xin_store::Snap, job: &str) -> Option<String> {
    let Some(xin_store::Value::Object(r)) = store.snapshot_result(snap).unwrap() else {
        panic!("no result for the snapshot")
    };
    let Some(xin_store::Value::Object(jobs)) = r.get("jobs") else {
        panic!("a result has jobs")
    };
    match jobs.get(job)? {
        xin_store::Value::Object(j) => match j.get("state") {
            Some(xin_store::Value::Str(s)) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// D-145: a job built only for a read or for the editors, which no target needs, is in the
/// snapshot too; one a target needs as well is recorded as the build for reads left it
/// (built), not as the build then found it (cached).
#[test]
fn jobs_built_for_reads_alone_are_in_the_snapshot() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let served = tmp.path().join("served.txt");
    fs::write(&served, "hello").unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir(&dir).unwrap();
    busybox_base(&dir);
    fs::write(
        dir.join("xinfile.py"),
        format!(
            r#"import xin

sh = xin.with_base(xin.ingest("base"))
f = xin.fetch("f", url="file://{}")
b = sh.build("b", script="echo b > out.txt", export=True)
ed = sh.build("ed", script="echo X=1 > foo.py")
xin.project.editor(ed, root="scripts")


async def main() -> None:
    await xin.read_text(b, "out.txt")
    xin.literal("note", await xin.read_text(f), export=True)
"#,
            served.display()
        ),
    )
    .unwrap();
    let o = xin(&dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let store = xin_store::Store::open(&dir.join(".xin/store"), None).unwrap();
    let history = store.history().unwrap();
    assert_eq!(history.len(), 1, "{out}");
    let snap = &history[0].snap;
    assert_eq!(
        job_state(&store, snap, "f").as_deref(),
        Some("fetched"),
        "{out}"
    );
    assert_eq!(
        job_state(&store, snap, "note").as_deref(),
        Some("written"),
        "{out}"
    );
    assert_eq!(
        job_state(&store, snap, "b").as_deref(),
        Some("built"),
        "{out}"
    );
    assert!(out.contains("for editors: building ed"), "{out}");
    assert_eq!(
        job_state(&store, snap, "ed").as_deref(),
        Some("built"),
        "{out}"
    );
    // Its pin is the snapshot's too (D-100).
    let Some(xin_store::Value::Object(r)) = store.snapshot_result(snap).unwrap() else {
        panic!("no result")
    };
    let Some(xin_store::Value::Object(jobs)) = r.get("jobs") else {
        panic!("no jobs")
    };
    let Some(xin_store::Value::Object(f)) = jobs.get("f") else {
        panic!("no f")
    };
    assert!(
        matches!(f.get("lock"), Some(xin_store::Value::Array(a)) if !a.is_empty()),
        "{f:?}"
    );
    // And the commands that look jobs up find it, by id or by its output's path.
    let o = xin(&dir, &["job", "history", "f"]);
    assert!(o.status.success(), "{}", text(&o));
    let Some(xin_store::Value::Object(outs)) = f.get("outputs") else {
        panic!("no outputs")
    };
    let Some(xin_store::Value::Str(oh)) = outs.get("out") else {
        panic!("no out")
    };
    let path = store.object_path(&xin_store::Oh::parse(oh).unwrap());
    let o = xin(&dir, &["job", "history", path.to_str().unwrap()]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("output out of job f"),
        "{out}"
    );
    // The snapshot's own objects say what they are.
    let xin_store::Value::Object(rec) = store.snapshot_record(snap).unwrap() else {
        panic!("a snapshot is an object")
    };
    let Some(xin_store::Value::Str(graph)) = rec.get("graph") else {
        panic!("no graph")
    };
    let path = store.object_path(&xin_store::Oh::parse(graph).unwrap());
    let o = xin(&dir, &["job", "show", path.to_str().unwrap()]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("\nis       the graph of snapshot "),
        "{out}"
    );
    // The same by hash, as `xin job log` takes it.
    let o = xin(&dir, &["job", "show", graph]);
    assert!(
        o.status.success() && text(&o).contains("\nis       the graph of snapshot "),
        "{}",
        text(&o)
    );
    let Some(xin_store::Value::Str(f_ih)) = f.get("ih") else {
        panic!("no ih")
    };
    for given in [oh.as_str(), &oh[..10], f_ih.as_str(), &f_ih[3..11]] {
        let o = xin(&dir, &["job", "show", given]);
        let out = text(&o);
        assert!(
            o.status.success() && out.contains("job      f\n"),
            "{given}: {out}"
        );
    }
    // A fetch shows where it came from, as a job does its recipe.
    let o = xin(&dir, &["job", "show", "f"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("state    fetched") && out.contains("from     file://"),
        "{out}"
    );
}

/// A job built for a read fails, and so does the program: no snapshot records that run (D-145),
/// so the `FAILED` block names it by its ih, which the commands it gives take (D-153). The job
/// id would find the earlier run, the one the last snapshot has. A job built for a read names
/// its ih too.
#[test]
fn a_failed_read_names_its_run_by_ih() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir(&dir).unwrap();
    busybox_base(&dir);
    let program = |script: &str| {
        fs::write(
            dir.join("xinfile.py"),
            format!(
                r#"import xin

sh = xin.with_base(xin.ingest("base"))
a = sh.build("a", script="{script}")


async def main() -> None:
    got = await xin.read_text(a, "out.txt")
    if got != "1\n":
        raise ValueError("not what b needs: " + repr(got))
    xin.literal("note", got, export=True)
"#
            ),
        )
        .unwrap();
    };
    program("echo first; echo 1 > out.txt");
    let o = xin(&dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    // A job that builds but gives what makes the program fail: its line names its run by ih.
    program("echo other; echo 2 > out.txt");
    let o = xin(&dir, &["build"]);
    let out = text(&o);
    assert!(
        !o.status.success() && out.contains("not what b needs"),
        "{out}"
    );
    let line = &out[out.find("built     a (ih_").expect(&out)..];
    let ih = &line["built     a (".len()..][..15];
    let o = xin(&dir, &["job", "log", ih, "--stdout"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "other\n",
        "{}",
        text(&o)
    );
    program("echo second; exit 1");
    let o = xin(&dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    let failed = &out[out.find("FAILED    a (ih_").expect(&out)..];
    let ih = &failed["FAILED    a (".len()..][..15];
    assert!(
        failed.contains(&format!("\"xin job log {ih} --stdout\"")),
        "{out}"
    );
    // The run that failed, not the one the snapshot has.
    let o = xin(&dir, &["job", "log", ih, "--stdout"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "second\n",
        "{}",
        text(&o)
    );
    let o = xin(&dir, &["job", "log", "a", "--stdout"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "first\n",
        "{}",
        text(&o)
    );
    // `xin job show` makes do with its run record.
    let o = xin(&dir, &["job", "show", ih]);
    let shown = text(&o);
    assert!(o.status.success(), "{shown}");
    assert!(
        shown.contains("job      a\n")
            && shown.contains(
                "state    failed: exit 1  (in no snapshot: built for the graph program's reads)\n"
            )
            && shown.contains("echo second"),
        "{shown}"
    );
    let o = xin(&dir, &["job", "show", ih, "--json"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("\"snapshot\": null"), "{}", text(&o));
    let o = xin(&dir, &["job", "history", ih]);
    assert!(
        !o.status.success() && text(&o).contains("in no snapshot"),
        "{}",
        text(&o)
    );
}

/// A project with a busybox base (`sh`, `sleep`, `echo`, `false`) in `base/`.
fn busybox_base(dir: &Path) {
    let bin = dir.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(
        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
        bin.join("busybox"),
    )
    .unwrap();
    for a in ["sh", "sleep", "echo", "false"] {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
    }
}

/// D-139: each read is answered when its job is done, not when every read asked with it is:
/// a short chain goes all the way while a long job of another builds.
#[test]
fn reads_are_answered_as_their_jobs_finish() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    busybox_base(dir);
    fs::write(
        dir.join("xinfile.py"),
        r#"import asyncio
import xin

sh = xin.with_base(xin.ingest("base"))


async def chain(name: str, waits: list[str]) -> None:
    prev = ""
    for i, w in enumerate(waits):
        n = sh.build(f"{name}{i}", script=t"sleep {w}; echo {name}{i}{prev} > out.txt")
        prev = (await xin.read_text(n, "out.txt")).strip()
        print("got", prev)


async def main() -> None:
    await asyncio.gather(chain("a", ["0.1", "0.1", "0.1"]), chain("b", ["3"]))
"#,
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("{s}: {out}"));
    assert!(at("got a2a1a0") < at("got b0"), "{out}");
    for want in [
        "--- IFD: building a0, b0",
        "--- IFD: building a1",
        "--- IFD: building a2",
        "\n--- IFD done: waited ",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }
    assert!(!out.contains("superseded"), "{out}");
}

/// D-139: a job built for reads that fails ends the program at once: what else builds for its
/// reads is cancelled, and the program fails at the read of the job that failed.
#[test]
fn a_failed_build_for_reads_fails_the_program_at_once() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    busybox_base(dir);
    fs::write(
        dir.join("xinfile.py"),
        r#"import asyncio
import xin

sh = xin.with_base(xin.ingest("base"))


async def main() -> None:
    slow = sh.build("slow", script=t"sleep 120; echo x > out.txt")
    bad = sh.build("bad", script=t"sleep 0.2; false")
    await asyncio.gather(xin.read_text(slow, "out.txt"), xin.read_text(bad, "out.txt"))
"#,
    )
    .unwrap();
    let t = std::time::Instant::now();
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(t.elapsed() < std::time::Duration::from_secs(60), "{out}");
    assert!(!o.status.success(), "{out}");
    assert!(
        out.contains("building bad for xin.read failed: bad failed (see above)")
            && out.contains("slow  (was running: cancelled)"),
        "{out}"
    );
}

/// D-139: what builds for reads never awaited is cancelled when the program ends (`slow` isn't
/// exported: the build after the program doesn't build it either).
#[test]
fn builds_for_unawaited_reads_end_with_the_program() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    busybox_base(dir);
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

sh = xin.with_base(xin.ingest("base"))
quick = sh.build("quick", script=t"echo q > out.txt")


async def main() -> None:
    xin.read_text(sh.build("slow", script=t"sleep 120; echo x > out.txt"), "out.txt")
    xin.export("default", quick)
    print("got", await xin.read_text(quick, "out.txt"))
"#,
    )
    .unwrap();
    let t = std::time::Instant::now();
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(t.elapsed() < std::time::Duration::from_secs(60), "{out}");
    assert!(
        o.status.success() && out.contains("got q") && out.contains("was never awaited"),
        "{out}"
    );
}

/// A node declared the same way more than 5 times is a warning, one per place in the program
/// the declarations come from, naming the node declared most often.
#[test]
fn redeclared_nodes() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin


def tool():
    xin.literal("helper.sh", "echo hi")
    return xin.literal("tool.sh", "echo tool")


def often():
    return xin.literal("often.txt", "x")


for i in range(6):
    tool()
for i in range(5):
    often()
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("warning: helper.sh (6 times), tool.sh (6 times): declared again and again")
            && out.contains("@functools.cache")
            && out.contains("xinfile.py:14")
            && out.matches("declared again and again").count() == 1,
        "{out}"
    );
}

/// A script longer than 1 KiB is a literal node the job runs: one per text, however many jobs
/// run it, and they build as before; with `args=` too.
#[test]
fn long_scripts_are_literals() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let bin = dir.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(
        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
        bin.join("busybox"),
    )
    .unwrap();
    for a in ["sh", "echo", "cat"] {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
    }
    fs::write(
        dir.join("xinfile.py"),
        r##"import xin

sh = xin.with_base(xin.ingest("base"))
pad = "# " + "x" * 1100
for n in ["a", "b", "c"]:
    sh.build(f"long/{n}", script=t"""
        {pad}
        echo {n:env} > out.txt
        """, export=True)
    sh.build(f"args/{n}", script=t"""
        {pad}
        echo "$1" > out.txt
        """, args=[n], export=True)
sh.build("short", script=t"echo short > out.txt", export=True)
"##,
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert_eq!(graph.matches(r#""kind": "literal""#).count(), 2, "{graph}");
    assert_eq!(graph.matches(&"x".repeat(1100)).count(), 2, "{graph}");
    for n in ["a", "b", "c"] {
        for job in ["long", "args"] {
            let got = fs::read_to_string(dir.join(format!("results/{job}/{n}/out.txt"))).unwrap();
            assert_eq!(got, format!("{n}\n"), "{job}/{n}");
        }
    }
    assert!(
        graph.contains(r#""script": "echo short > out.txt"#),
        "{graph}"
    );
}

/// `args=` is a list, one argument per item (D-133), and so is the graph's `args` (D-134): text
/// as it is, nodes as their inputs, a list of nodes one argument per path, a t-string one
/// argument of parts. The script gets them as `"$@"`.
#[test]
fn args_are_one_word_each() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

reads = xin.ingest("reads", "xinfile.py")
samples = [xin.ingest(f"samples/{n}", "xinfile.py") for n in "ab"]
cutoff = "it's 5"
xin.build("x", base=reads, script=t"echo \"$@\" > out.txt",
          args=["a b", "*", "$HOME", 3, reads, samples, t"--min={cutoff}", t"--in={reads}", ""])
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let flat = |s: &str| s.split_whitespace().collect::<String>();
    for want in [
        r#"exec /bin/sh -e -o pipefail /tmp/xin-script.sh \"$@\"\n"#,
        r#""args": ["a b", "*", "$HOME", "3", {"input": "reads"}, {"input": "samples"},
            "--min=it's 5", ["--in=", {"input": "reads"}], ""]"#,
    ] {
        assert!(flat(&graph).contains(&flat(want)), "{want}\n{graph}");
    }
}

/// `watch=` (D-194): shell in every builder, by the names the job has for its inputs; it is no
/// part of the recipe and brings nothing into it.
#[test]
fn a_watch_script_uses_the_jobs_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir_all(dir.join("base/bin")).unwrap();
    fs::write(dir.join("base/bin/python3"), "").unwrap();
    fs::create_dir(dir.join("doc")).unwrap();
    fs::write(dir.join("doc/a.typ"), "").unwrap();
    let eval = |program: &str| {
        let program = format!(
            "import xin\n\nb = xin.ingest(\"b\", \"base\")\ndoc = xin.ingest(\"doc\", \"doc\")\n\
             sh = xin.with_base(b)\nother = xin.ingest(\"other\", \"xinfile.py\")\n{program}"
        );
        fs::write(dir.join("xinfile.py"), program).unwrap();
        let o = xin(dir, &["eval"]);
        let graph = fs::read_to_string(dir.join("xin.json")).unwrap_or_default();
        (o.status.success(), text(&o), graph)
    };
    let watch = |program: &str| {
        let (ok, out, graph) = eval(program);
        assert!(ok, "{out}");
        let at = graph.find("\"watch\": ").expect(&graph) + 9;
        graph[at..].lines().next().unwrap().to_owned()
    };
    // The same node under another name: the job's name for it.
    let py = r#"py = b.builder("bin/python3", base=b)
same = doc
py.build("x", script=t"print({doc})", watch=t"typst watch {same / 'a.typ'} $out_out/p {'q'}")
"#;
    assert_eq!(watch(py), r#""typst watch $in_doc/a.typ $out_out/p q\n""#);
    let set = r#"sh.build("x", script=t"cat {doc}", inputs={"o": other})
xin.tree["x"].set(watch=t"tail -f {other}")
"#;
    assert_eq!(watch(set), r#""tail -f $in_o\n""#);
    for (program, want) in [
        (
            r#"sh.build("x", script=t"cat {doc}", watch=t"tail {other}")"#,
            "x: watch= uses 'other', which is no input of the job",
        ),
        (
            r#"sh.build("x", script=t"cat {doc}", watch=t"tail {1:env}")"#,
            "x: watch= has {1:env}, which the job's environment doesn't have",
        ),
        (
            r#"sh.build("x", script=t"cat {doc}", watch=doc)"#,
            "x: watch must be a t-string",
        ),
        (
            "sh.build(\"x\", script=t\"cat {doc}\", watch=t\"cat {doc}\")\n\
             xin.tree[\"x\"].set(script=t\"cat {other}\", override=True)",
            "`$in_doc`: the job has no input \"doc\"",
        ),
        (
            r#"sh.netbuild("x", script=t"cat {doc}", watch=t"cat {doc}")"#,
            "watch",
        ),
    ] {
        let (ok, out, _) = eval(program);
        assert!(!ok && out.contains(want), "{program}\n{want}\n{out}");
        assert!(out.contains("xinfile.py:7"), "{out}");
    }
}

/// The arguments reach the script as given (D-134): no shell splits, globs or expands them, for
/// an inline script and for a script file alike.
#[test]
fn args_reach_the_script_as_given() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let bin = dir.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(
        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
        bin.join("busybox"),
    )
    .unwrap();
    for a in ["sh", "echo", "cat"] {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
    }
    fs::write(
        dir.join("each.sh"),
        "for a in \"$@\"; do echo \"[$a]\"; done > out.txt\n",
    )
    .unwrap();
    fs::write(dir.join("reads"), "r\n").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

sh = xin.with_base(xin.ingest("base"))
reads = xin.ingest("reads")
args = ["a b", "*", "$HOME", "it's", reads, t"--in={reads}/x", ""]
sh.build("inline", script=t'for a in "$@"; do echo "[$a]"; done > out.txt', args=args, export=True)
sh.build("file", script=xin.ingest("each.sh"), args=args, export=True)
"#,
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    for job in ["inline", "file"] {
        let got = fs::read_to_string(dir.join(format!("results/{job}/out.txt"))).unwrap();
        let lines: Vec<&str> = got.lines().collect();
        assert_eq!(
            lines[..4],
            ["[a b]", "[*]", "[$HOME]", "[it's]"],
            "{job}: {got}"
        );
        assert!(lines[4].starts_with("[../../"), "{job}: {got}");
        assert!(
            lines[5].starts_with("[--in=../../") && lines[5].ends_with("/x]"),
            "{job}: {got}"
        );
        assert_eq!(lines[6..], ["[]"], "{job}: {got}");
    }
}

/// `xin job show`: what a job is, top to bottom (exports, recipe, base, inputs by job and store
/// path, arguments, outputs, its run and what it used, its script file), without hints; and
/// all of it as JSON.
#[test]
fn job_show_says_what_a_job_is() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let bin = dir.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(
        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
        bin.join("busybox"),
    )
    .unwrap();
    for a in ["sh", "cat"] {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
    }
    fs::write(dir.join("copy.sh"), "cat \"$1\" > \"$2\"\n").unwrap();
    fs::write(dir.join("reads"), "r\n").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

sh = xin.with_base(xin.ingest("base"))
reads = xin.ingest("reads")
sh.build("copy", script=xin.ingest("copy.sh"), args=[reads, "out.txt"], env={"MODE": "fast"}, export=True)
"#,
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    let o = xin(dir, &["job", "show", "copy"]);
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success(), "{}", text(&o));
    let heads: Vec<&str> = out
        .lines()
        .filter_map(|l| l.split_whitespace().next().filter(|_| !l.starts_with(' ')))
        .collect();
    assert_eq!(
        heads,
        [
            "job", "state", "trace", "exports", "ih", "recipe", "base", "inputs", "args", "env",
            "outputs", "ran", "used", "script"
        ],
        "{out}"
    );
    let line = |head: &str| {
        out.lines()
            .find(|l| l.starts_with(&format!("{head:<9}")))
            .unwrap_or_else(|| panic!("no {head} in {out}"))
            .to_owned()
    };
    assert_eq!(line("exports"), "exports  default");
    assert_eq!(line("trace"), "trace    xinfile.py:5");
    assert!(
        line("ih").starts_with("ih       ih_") && line("ih").len() == 9 + 67,
        "{out}"
    );
    assert!(
        line("recipe").starts_with("recipe   .xin/store/d/"),
        "{out}"
    );
    assert!(
        line("base").starts_with("base     base  .xin/store/o/"),
        "{out}"
    );
    assert!(
        line("inputs").starts_with("inputs   reads   reads  .xin/store/o/"),
        "{out}"
    );
    assert!(
        out.contains("\n         script  copy.sh  .xin/store/o/"),
        "{out}"
    );
    assert!(
        line("args").starts_with("args     .xin/store/o/") && line("args").ends_with("  (reads)"),
        "{out}"
    );
    assert!(out.contains("\n         out.txt\n"), "{out}");
    assert_eq!(line("env"), "env      MODE=fast");
    assert!(
        line("outputs").starts_with("outputs  out  .xin/store/o/"),
        "{out}"
    );
    assert!(line("ran").ends_with(", ok  (run 1 of 1)"), "{out}");
    assert!(line("used").starts_with("used     cpu  "), "{out}");
    assert!(out.contains("\n         memory "), "{out}");
    assert!(
        line("script").starts_with("script   copy.sh  .xin/store/o/"),
        "{out}"
    );
    assert!(!out.contains("xin job"), "no hints: {out}");

    let o = xin(dir, &["job", "show", "copy", "--script"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "exec /bin/sh -e -o pipefail $in_script \"$@\"\n"
    );

    use xin_store::Value;
    let o = xin(dir, &["job", "show", "copy", "--json"]);
    assert!(o.status.success(), "{}", text(&o));
    let Value::Object(m) = Value::decode_lenient(&o.stdout).unwrap() else {
        panic!("not an object")
    };
    for k in [
        "job",
        "state",
        "snapshot",
        "exports",
        "ih",
        "recipe",
        "base",
        "path",
        "inputs",
        "args",
        "env",
        "outputs",
        "runs",
        "latest_run",
        "script",
        "script_file",
        "argv",
    ] {
        assert!(m.contains_key(k), "{k} in {m:?}");
    }
    assert_eq!(m["runs"], Value::Int(1));
    let Value::Array(args) = &m["args"] else {
        panic!()
    };
    let Value::Object(first) = &args[0] else {
        panic!()
    };
    assert_eq!(first["input"], Value::str("reads"));
    let Value::Str(p) = &first["path"] else {
        panic!()
    };
    assert!(p.starts_with('/') && p.contains("/.xin/store/o/"), "{p}");
    let Value::Object(outs) = &m["outputs"] else {
        panic!()
    };
    let Value::Object(out) = &outs["out"] else {
        panic!()
    };
    assert!(matches!(&out["oh"], Value::Str(oh) if oh.starts_with("oh_")));
}

/// `xin.use` of an ingest is served from the project, as `xin.use("lib/x.py")` is: no IFD round.
#[test]
fn use_of_an_ingest_needs_no_round() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("lib")).unwrap();
    fs::write(dir.join("lib/helper.py"), "VALUE = 42\n").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nxin.use(xin.ingest(\"lib/helper.py\", \"lib/helper.py\"), name=\"helper\")\n\
         import helper\nprint(\"got\", helper.VALUE)\n",
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("got 42") && !out.contains("IFD round"),
        "{out}"
    );
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(graph.contains(r#""lib/helper.py""#), "{graph}");
}

/// Data that isn't there fails where it is declared, saying where its path pointed; the build
/// and `xin.use` look again (it may go meanwhile). A directory `xin.use` can't import from says
/// what it holds.
#[test]
fn missing_data_fails_where_declared() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir(&dir).unwrap();
    let gone = tmp.path().join("kit");
    for (program, want) in [
        (
            "xin.use(xin.ingest(\"kit\", \"lib/../../kit/\"))",
            format!(
                "xin.ingest('kit', 'lib/../../kit/'): {} doesn't exist",
                gone.display()
            ),
        ),
        (
            "xin.reference(\"data/run7\")",
            format!(
                "xin.reference('data/run7'): {} doesn't exist",
                dir.join("data/run7").display()
            ),
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{program}\n")).unwrap();
        let o = xin(&dir, &["eval"]);
        let out = text(&o);
        assert!(!o.status.success(), "{out}");
        assert!(
            out.contains(&want) && out.contains("declared:\n    xinfile.py:2"),
            "{out}"
        );
    }
    fs::create_dir_all(gone.join("sub")).unwrap();
    fs::write(gone.join("a.py"), "").unwrap();
    fs::write(gone.join("b.py"), "").unwrap();
    fs::write(gone.join("sub/c.py"), "").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nxin.use(xin.ingest(\"kit\", \"../kit\"))\n",
    )
    .unwrap();
    let o = xin(&dir, &["eval"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(
        out.contains("with neither __init__.py nor kit.py; its .py files: a.py, b.py (name=\"x\" imports x.py)"),
        "{out}"
    );
}

/// `xin.project.store(name, local=True)`: the name stands for the project store, so jobs that name it
/// (a library's `store="shared"`) put their outputs there, as jobs naming no store do.
#[test]
fn local_store_names() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("base")).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

shared = xin.project.store("shared", local=True)
xin.project.store("shared", local=True)  # again, the same: fine
sh = xin.with_base(xin.ingest("base"))
sh.build("by-name", script=t"true", store="shared")
sh.build("by-object", script=t"true", store=shared)
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(
        !graph.contains(r#""store""#) && !graph.contains(r#""stores""#),
        "{graph}"
    );
    for (bad, want) in [
        (
            r#"xin.project.store("shared", "/x", local=True)"#,
            "xin.project.store('shared', local=True): the project store: no path, id or default",
        ),
        (
            r#"xin.project.store("shared")"#,
            "xin.project.store('shared'): give its path, or local=True for the project store",
        ),
        (
            "xin.project.store(\"shared\", local=True)\nxin.project.store(\"shared\", \"/x\")",
            "'shared' is declared twice, differently",
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{bad}\n")).unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{bad}: {}",
            text(&o)
        );
    }
}

/// `xin build --profile` (and `xin eval --profile`): the program runs under cProfile; xin shows where its time went (the
/// user's functions by their place) and writes the statistics for pstats. Also when the
/// program fails.
#[test]
fn profile() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin


def busy():
    return sum(i * i for i in range(200000))


busy()
xin.literal("note.txt", "n", export=True)
"#,
    )
    .unwrap();
    let o = xin(dir, &["build", "--profile"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("--- profile of xinfile.py:")
            && out.contains("busy  xinfile.py:4")
            && out.contains("statistics: .xin/profile.pstats"),
        "{out}"
    );
    assert!(fs::metadata(dir.join(".xin/profile.pstats")).unwrap().len() > 0);
    // `xin eval --profile` too.
    fs::remove_file(dir.join(".xin/profile.pstats")).unwrap();
    let o = xin(dir, &["eval", "--profile"]);
    assert!(
        o.status.success() && text(&o).contains("busy  xinfile.py:4"),
        "{}",
        text(&o)
    );
    assert!(dir.join(".xin/profile.pstats").exists());
    // Without --profile: no report.
    let o = xin(dir, &["build"]);
    assert!(!text(&o).contains("--- profile"), "{}", text(&o));
    // A program that fails is profiled too.
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nraise ValueError('no')\n",
    )
    .unwrap();
    let o = xin(dir, &["build", "--profile"]);
    let out = text(&o);
    assert!(
        !o.status.success()
            && out.contains("ValueError")
            && out.contains("--- profile of xinfile.py:"),
        "{out}"
    );
}

/// Reads are asked when made (reads made together share a round), and a forgotten `await` is
/// caught: a read or coroutine in a script, text or field is an error; one never awaited, a
/// warning naming the line it was made at.
#[test]
fn unawaited_reads() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

a = xin.literal("a.txt", "A")
b = xin.literal("b.txt", "B")


async def helper() -> None:
    pass


async def main() -> None:
    xin.read_text(a, "a.txt")
    helper()
    ra, rb = xin.read_text(a), xin.read_text(b, "b.txt")
    print("got", await ra, await rb)
"#,
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("--- IFD: building a.txt, b.txt") && out.matches("--- IFD:").count() == 1,
        "{out}"
    );
    assert!(out.contains("got A B"), "{out}"); // a one-file literal is its file, for reads too
    // D-112: the round's view is xin's own, not in the project root.
    assert!(dir.join(".xin/views/xin-ifd/a.txt").exists() && !dir.join("results-xin-ifd").exists());
    assert!(
        out.contains("xin.read_text(Node('a.txt'), 'a.txt') was never awaited")
            && out.contains("xinfile.py:12"),
        "{out}"
    );
    assert!(
        out.contains("coroutine 'helper' was never awaited") && out.contains("xinfile.py:13"),
        "{out}"
    );

    let head = "import xin\na = xin.literal(\"a.txt\", \"A\")\nsh = xin.with_base(a)\nasync def h():\n    pass\nasync def main():\n";
    for (body, want) in [
        (
            "    sh.build(\"x\", script=t\"cat {xin.read_text(a)}\")",
            "x: script {xin.read_text(a)} is xin.read_text(Node('a.txt')), a read that wasn't awaited",
        ),
        (
            "    sh.build(\"x\", script=t\"cat\", env={\"V\": xin.read_text(a)})",
            "x: env is xin.read_text(Node('a.txt')), a read",
        ),
        (
            "    xin.literal(\"t\", t\"{xin.read_text(a)}\")",
            "t: t: {xin.read_text(a)} is xin.read_text",
        ),
        (
            "    sh.build(\"x\", script=t\"echo {h()}\")",
            "x: script {h()} is h(…), which wasn't awaited",
        ),
        (
            "    sh.build(\"x\", script=f\"cat {xin.read_text(a)}\")",
            "a read that wasn't awaited: write `await xin.read_text(Node('a.txt'))`",
        ),
        (
            "    pass\nxin.read_text(a)",
            "reads are awaited, in `async def main()`",
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("{head}{body}\n")).unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{body}: {}",
            text(&o)
        );
    }
}

/// The program loads its modules (`xin.use`), and the graph lists them as sources (D-66);
/// `.xin/py/` links them for editors, next to the stubs.
#[test]
fn use_and_py_tree() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("lib")).unwrap();
    fs::write(
        dir.join("lib/tools.py"),
        "import xin\n\ndef busybox() -> xin.Node:\n    return xin.nix(\"/tools/base\", flake=\"github:NixOS/nixpkgs/x\", attr=\"busybox\")\n",
    )
    .unwrap();
    fs::write(
        dir.join("xinfile.py"),
        "import xin\n\nxin.use(\"lib/tools.py\")\nimport tools\n\nsh = xin.with_base(tools.busybox())\nsh.build(\"hello\", script=t\"echo hi > hi.txt\", export=True)\n",
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(
        graph.contains("\"sources\": [\n    \"lib/tools.py\",\n    \"xinfile.py\"\n  ]"),
        "{graph}"
    );
    assert_eq!(
        fs::read_link(dir.join(".xin/py/tools.py")).unwrap(),
        dir.join("lib/tools.py")
    );
    let stubs = fs::read_to_string(dir.join(".xin/py/xin/__init__.pyi")).unwrap();
    assert!(stubs.starts_with("# xin library "), "{stubs}");
    assert!(stubs.contains("def build("), "{stubs}");
    // One file per public module; what is in `xin.project` isn't in `xin` itself.
    assert!(stubs.contains("from . import project as project\n"));
    assert!(!stubs.contains("def configure_fetch("), "{stubs}");
    let project = fs::read_to_string(dir.join(".xin/py/xin/project/__init__.pyi")).unwrap();
    assert!(project.contains("def configure_fetch("), "{project}");
    let types = fs::read_to_string(dir.join(".xin/py/xin/types/__init__.pyi")).unwrap();
    assert!(types.contains("class Selection:"), "{types}");
    assert!(!stubs.contains("class Selection:"), "{stubs}");
    // Unchanged: not rewritten (`xin watch` would wake itself up).
    let before = fs::metadata(dir.join("xin.json"))
        .unwrap()
        .modified()
        .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::metadata(dir.join("xin.json"))
            .unwrap()
            .modified()
            .unwrap(),
        before
    );
}

/// The project's settings are in `xin.project` (D-178): not in `xin`, whose error says so, and
/// not on a builder.
#[test]
fn project_settings_are_in_a_module_of_their_own() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for (program, says) in [
        ("xin.project.retention(last=3)", None),
        ("from xin.project import retention\nretention(last=3)", None),
        (
            "xin.retention(last=3)",
            Some("module 'xin' has no attribute 'retention': it is xin.project.retention"),
        ),
        ("xin.nope", Some("module 'xin' has no attribute 'nope'\n")),
        (
            "xin.with_base(xin.literal(\"base\", \"x\")).retention(last=3)",
            Some("'Builder' object has no attribute 'retention'"),
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("import xin\n{program}\n")).unwrap();
        let o = xin(dir, &["eval"]);
        let t = text(&o);
        assert_eq!(o.status.success(), says.is_none(), "{program}: {t}");
        assert!(says.is_none_or(|s| t.contains(s)), "{program}: {t}");
    }
}

/// The program's sandbox holds the interpreter and nothing else (D-75): no project files (its
/// code comes over the pipe, packages with their submodules), no stores, a few Nix paths; of
/// the extension modules only the allowed ones, `random` seeded, no `os.urandom` (D-76).
#[test]
fn the_sandbox_holds_the_interpreter_only() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir_all(dir.join("lib/pkg")).unwrap();
    fs::write(dir.join("lib/pkg/__init__.py"), "from . import sub\n").unwrap();
    fs::write(dir.join("lib/pkg/sub.py"), "ANSWER = 42\n").unwrap();
    fs::write(dir.join("data.tsv"), "a\n").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import os

import xin

xin.use("lib/pkg")
import pkg

assert pkg.sub.ANSWER == 42
assert os.getcwd() == xin._core.PROJECT  # pyright: ignore
assert not os.path.exists("data.tsv"), "a project file"
assert not os.path.exists(".xin"), "the project store"
store = os.listdir("/nix/store")
assert len(store) < 10, f"more than the interpreter's libraries: {store}"
# D-76: only the allowed extension modules, random seeded, no os.urandom
import random
import sys

dynload = sorted(n.split(".")[0] for n in os.listdir(f"{sys.prefix}/lib/python3.14/lib-dynload"))
assert "_asyncio" in dynload and "_ctypes" not in dynload and "_ssl" not in dynload, dynload
assert random.random() == 0.8444218515250481
try:
    os.urandom(4)
except RuntimeError as e:
    print("refused:", e)
try:
    open("xinfile.py")
except PermissionError as e:
    print("refused:", e)
"#,
    )
    .unwrap();
    fs::create_dir(dir.join(".xin")).unwrap();
    let o = xin(dir, &["eval"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("refused: xin: the program can't read xinfile.py: data comes in as a node"),
        "{out}"
    );
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(
        graph.contains("\"sources\": [\n    \"lib/pkg/__init__.py\",\n    \"lib/pkg/sub.py\",\n    \"xinfile.py\"\n  ]"),
        "{graph}"
    );
    assert!(
        out.contains("refused: xin: os.urandom isn't available in the generator"),
        "{out}"
    );

    // Code outside the project is refused, with the reason.
    fs::write(
        dir.join("xinfile.py"),
        "import xin\n\nxin.use(\"../elsewhere.py\")\n",
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(!o.status.success());
    assert!(
        text(&o).contains("is outside the project (")
            && text(&o).contains(
                r#"Link it into the project (`ln -s ../elsewhere.py elsewhere.py`, then xin.use("elsewhere.py"))"#
            ),
        "{}",
        text(&o)
    );
}

/// A clone has each ingested path once, also where they overlap: a source that is an input too,
/// data ingested twice, a file of an ingested directory, sources inside one; and one written
/// `./…`. What it ingests again is what the snapshot had.
#[test]
fn a_clone_with_overlapping_data() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    for d in ["data/sub", "scripts/sub"] {
        fs::create_dir_all(dir.join(d)).unwrap();
    }
    for (f, t) in [
        ("tool.py", "N = 1\n"),
        ("scripts/lib.py", "M = 1\n"),
        ("scripts/run.sh", "echo\n"),
        ("scripts/sub/x.sh", "echo x\n"),
        ("data/a.txt", "a\n"),
        ("data/sub/b.txt", "b\n"),
        ("dot.txt", "dot\n"),
    ] {
        fs::write(dir.join(f), t).unwrap();
    }
    fs_err::os::unix::fs::symlink("run.sh", dir.join("scripts/link.sh")).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin
xin.use("tool.py")
xin.use("scripts/lib.py")
xin.ingest("tool", "tool.py")
xin.ingest("again", "tool.py")
xin.ingest("a-file", "data/sub/b.txt")
xin.ingest("data", "data")
xin.ingest("sub", "data/sub")
xin.ingest("scripts", "scripts")
xin.ingest("dot", "./dot.txt")
"#,
    )
    .unwrap();
    let nodes = ["tool", "again", "a-file", "data", "sub", "scripts", "dot"];
    let build = |dir: &Path| {
        let o = xin(dir, &[&["build"], &nodes[..]].concat());
        assert!(o.status.success(), "{}", text(&o));
        let o = xin(dir, &["snapshot", "show"]);
        let shown = text(&o);
        let jobs = shown.split_once("\n\n").unwrap().1;
        jobs.lines()
            .filter_map(|l| l.split_once("out=").map(|(_, oh)| oh.to_owned()))
            .collect::<Vec<_>>()
    };
    let had = build(&dir);
    assert_eq!(had.len(), nodes.len(), "{had:?}");

    let o = xin(&dir, &["snapshot", "clone", "HEAD", "../clone"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("7 ingested input(s) linked"),
        "{out}"
    );
    assert!(!out.contains("left out"), "{out}");
    let clone = tmp.path().join("clone");
    // Sources are files of their own, to edit, with what else is in their directory.
    for f in ["tool.py", "scripts/lib.py", "scripts/sub/x.sh"] {
        let m = fs::symlink_metadata(clone.join(f)).unwrap();
        assert!(m.is_file() && !m.permissions().readonly(), "{f}: {m:?}");
    }
    assert!(clone.join("data").is_symlink() && clone.join("dot.txt").is_symlink());
    assert_eq!(build(&clone), had);
}

/// Data another store has already is linked from there, not copied: it is as much in the store
/// as any other, for a clone (also under sources of the program), `xin job show`, and the
/// command `xin job diff` gives.
#[test]
fn data_linked_from_another_store_is_there() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let lab = tmp.path().join("lab");
    let o = xin(
        tmp.path(),
        &["store", "init", "--shared", lab.to_str().unwrap()],
    );
    assert!(o.status.success(), "{}", text(&o));
    fs::create_dir_all(dir.join("some data")).unwrap();
    fs::write(dir.join("some data/lib.py"), "M = 1\n").unwrap();
    let version = |n: &str| {
        fs::write(dir.join("some data/a file"), format!("{n}\n")).unwrap();
        let tar = tmp.path().join("data.tar");
        let o = Command::new("tar")
            .args(["-cf", tar.to_str().unwrap(), "-C", dir.to_str().unwrap()])
            .arg("some data")
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", text(&o));
        fs::write(
            dir.join("xinfile.py"),
            format!(
                r#"import xin
xin.use("some data/lib.py")
lab = xin.project.store("lab", "{}")
xin.fetch("there", url="file://{}#{n}", unpack="tar", strip=1, store=lab)
xin.ingest("data", "some data")
"#,
                lab.display(),
                tar.display()
            ),
        )
        .unwrap();
        for job in ["there", "data"] {
            let o = xin(&dir, &["build", job]);
            assert!(o.status.success(), "{}", text(&o));
        }
    };
    version("1");
    version("22");
    let o = xin(&dir, &["job", "show", "data"]);
    let out = text(&o);
    assert!(
        out.contains("outputs  out  ") && !out.contains("not in the store"),
        "{out}"
    );

    let o = xin(&dir, &["job", "diff", "data"]);
    let out = text(&o);
    assert!(out.contains("differs: a file  (2 B vs 3 B)"), "{out}");
    // The command works as it is.
    let compare = out
        .split_once("compare: \"")
        .and_then(|(_, c)| c.split_once("\"\n"))
        .unwrap_or_else(|| panic!("no command: {out}"))
        .0;
    if let Some(args) = compare.strip_prefix("diff ") {
        let o = Command::new("sh")
            .args(["-c", &format!("diff {args}")])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(text(&o), "1c1\n< 1\n---\n> 22\n");
    }

    let o = xin(&dir, &["snapshot", "clone", "HEAD", "../clone"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("1 ingested input(s) linked"),
        "{out}"
    );
    let clone = tmp.path().join("clone/some data");
    assert_eq!(fs::read(clone.join("a file")).unwrap(), b"22\n");
    assert_eq!(fs::read(clone.join("lib.py")).unwrap(), b"M = 1\n");
}

/// A literal is an input, as in the other commands: `xin snapshot list` counts it when it
/// changed, and not as a job.
#[test]
fn an_edited_literal_is_a_changed_input() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for t in ["n", "n", "m"] {
        fs::write(
            dir.join("xinfile.py"),
            format!("import xin\nxin.literal(\"n.txt\", \"{t}\", export=True)\n# {t}\n"),
        )
        .unwrap();
        assert!(xin(dir, &["build"]).status.success());
    }
    let o = xin(dir, &["snapshot", "list"]);
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    let rows: Vec<Vec<&str>> = out.lines().map(|l| l.split('\t').collect()).collect();
    assert!(!rows[0].contains(&"WRITTEN"), "{out}");
    let at = rows[0].iter().position(|c| *c == "INPUTS").unwrap();
    let inputs: Vec<&str> = rows[1..].iter().map(|r| r[at]).collect();
    assert_eq!(inputs, ["1", "0", "1"], "{out}");
}

/// A bookmark may begin like `HEAD`, but isn't called that: `HEAD` is the latest snapshot.
#[test]
fn bookmarks_like_head() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nxin.literal(\"n.txt\", \"n\", export=True)\n",
    )
    .unwrap();
    if !sandbox_tests() {
        return;
    }
    assert!(xin(dir, &["build"]).status.success());
    assert!(
        xin(dir, &["snapshot", "bookmark", "HEADroom"])
            .status
            .success()
    );
    for what in ["HEADroom", "HEAD", "HEAD~0"] {
        let o = xin(dir, &["snapshot", "show", what]);
        assert!(o.status.success(), "{what}: {}", text(&o));
    }
    for what in ["HEADs", "HEAD~x"] {
        assert!(!xin(dir, &["snapshot", "show", what]).status.success());
    }
    let o = xin(dir, &["snapshot", "bookmark", "HEAD"]);
    assert!(
        !o.status.success() && text(&o).contains("HEAD is the latest snapshot"),
        "{}",
        text(&o)
    );
    assert!(!dir.join("results@HEAD").exists());
}

/// Code from outside the project, as the error for `xin.use("../kit")` suggests: a symlink in
/// the project. Its files are served through the link and recorded as the project's sources (so
/// snapshots keep them, and a clone gets the snapshot's version); edits to them count.
#[test]
fn use_of_code_outside_the_project() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    fs::create_dir_all(tmp.path().join("kit/mykit")).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::write(tmp.path().join("kit/mykit/__init__.py"), "N = 1\n").unwrap();
    fs_err::os::unix::fs::symlink("../kit/mykit", dir.join("mykit")).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        "import xin\n\nxin.use(\"mykit\")\nimport mykit\n\nprint('N', mykit.N)\nxin.literal(\"n.txt\", \"n\", export=True)\n",
    )
    .unwrap();
    let o = xin(&dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success() && out.contains("N 1"), "{out}");
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    assert!(graph.contains("\"mykit/__init__.py\""), "{graph}");
    fs::write(tmp.path().join("kit/mykit/__init__.py"), "N = 2\n").unwrap();
    let o = xin(&dir, &["build"]);
    assert!(text(&o).contains("N 2"), "{}", text(&o));
    // The clone has the snapshot's version, a file of its own.
    let o = xin(&dir, &["snapshot", "clone", "HEAD", "../clone"]);
    assert!(o.status.success(), "{}", text(&o));
    fs::write(tmp.path().join("kit/mykit/__init__.py"), "N = 3\n").unwrap();
    let cloned = tmp.path().join("clone/mykit/__init__.py");
    assert!(
        !fs::symlink_metadata(tmp.path().join("clone/mykit"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(cloned).unwrap(), "N = 2\n");
}

/// What the program prints is marked (`│ `), xin's messages are not, and they come in the
/// order they happened; colour only with a terminal or `--color always` (D-77).
#[test]
fn program_output_is_marked() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        "import sys\n\nimport xin\n\nprint(\"hello\")\nprint(\"to stderr\", file=sys.stderr)\nprint(\"no newline\", end=\"\")\nxin.tree[\"nothing/*\"].set(cpus=2)\n",
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!err.contains('\x1b'), "no colour in a pipe: {err:?}");
    let want = "│ hello\n│ to stderr\n│ no newline\nerror: 'nothing/*' matches no node\n  set:\n    xinfile.py:8   ";
    assert!(err.starts_with(want), "{err}");

    let o = xin(dir, &["--color", "always", "eval"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.starts_with("\x1b[2m│ \x1b[0mhello\n"), "{err:?}");
    assert!(
        err.contains("\x1b[1;31merror:\x1b[0m 'nothing/*' matches no node"),
        "{err:?}"
    );
    assert!(err.contains("\x1b[36mxinfile.py:8\x1b[0m"), "{err:?}");
}

/// `xin init` sets a project up, and running it again changes nothing (D-74).
#[test]
fn init_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir: PathBuf = tmp.path().join("project");
    let o = xin(tmp.path(), &["init", "project"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = text(&o);
    snap!(out, @"
    xinfile.py: an example (`xin build` runs it)
    pyproject.toml: written (type checkers and ruff)
    .gitignore: ignores /results/, /results-*/, /results@*/, xin.json
    .xin/py/xin: stubs for editors and type checkers
    next: cd project && xin build
    ");
    let pyproject = fs::read_to_string(dir.join("pyproject.toml")).unwrap();
    assert!(
        pyproject.contains("extra-paths = [\".xin/py\"]"),
        "{pyproject}"
    );
    assert!(
        fs::read_to_string(dir.join(".gitignore"))
            .unwrap()
            .contains("xin.json\n")
    );
    assert!(
        fs::read_to_string(dir.join(".xin/.gitignore"))
            .unwrap()
            .contains('*')
    );
    assert!(
        fs::read_to_string(dir.join(".xin/py/xin/__init__.pyi"))
            .unwrap()
            .contains("def read(")
    );

    // Edited program, pyproject from another project: kept and merged.
    fs::write(dir.join("xinfile.py"), "import xin\n").unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname = \"x\"\nrequires-python = \">=3.10,<3.13\"\n",
    )
    .unwrap();
    let o = xin(&dir, &["init"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = text(&o);
    snap!(out, @r#"
    xinfile.py: kept
    pyproject.toml: updated (type checkers and ruff)
    next: xin build
    xin: warning: pyproject.toml: requires-python = ">=3.10,<3.13" excludes Python 3.14, which the graph program (xinfile.py) is checked with: the type checkers' settings below apply to the whole project
    "#);
    assert_eq!(
        fs::read_to_string(dir.join("xinfile.py")).unwrap(),
        "import xin\n"
    );
    let o = xin(&dir, &["init"]);
    snap!(text(&o), @r#"
    xinfile.py: kept
    pyproject.toml: up to date
    next: xin build
    xin: warning: pyproject.toml: requires-python = ">=3.10,<3.13" excludes Python 3.14, which the graph program (xinfile.py) is checked with: the type checkers' settings below apply to the whole project
    "#);
}

/// The example `xin init` writes builds as written: fetch, Nix, IFD, a Python job (D-74).
/// Needs Nix, the network and a delegated cgroup scope (`xin build` re-executes itself in one
/// via systemd-run): `cargo test --test program example_builds -- --ignored`.
#[test]
#[ignore]
fn example_builds() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    assert!(xin(dir, &["init"]).status.success());
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let report = fs::read_to_string(dir.join("results/report/report.md")).unwrap();
    assert!(report.contains("| Gentoo | 119 |"), "{report}");
    let o = xin(dir, &["build", "species"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        dir.join("results-species/species/Adelie/stats/mass.tsv")
            .exists()
    );
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(dir)
        .status()
        .unwrap();
}

/// Jobs with a shared prelude build in a fork host (D-91): the build output has a line for
/// it, and `xin job log` / `xin job show` find it by its id.
#[test]
fn fork_host_lines_and_logs() {
    use xin_store::Value;
    if !sandbox_tests()
        || std::env::var_os("XIN_SKIP_NIX_TESTS").is_some()
        || !xin_sandbox::nix::available()
    {
        return;
    }
    let Some(python) = std::env::var("PYO3_PYTHON")
        .ok()
        .filter(|p| p.starts_with("/nix/store/"))
    else {
        return;
    };
    let python = python.split('/').take(4).collect::<Vec<_>>().join("/");
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let bin = dir.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(
        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
        bin.join("busybox"),
    )
    .unwrap();
    for a in ["sh", "cat"] {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
    }
    for (n, t) in [("r1", "one"), ("r2", "two"), ("r3", "three")] {
        fs::write(dir.join(n), t).unwrap();
    }
    // The interpreter comes from Nix: imported into the project store first.
    let store =
        xin_store::Store::init(&dir.join(".xin/store"), xin_store::InitOptions::default()).unwrap();
    xin_sandbox::nix::import_rooted(&store, &[xin_store::NixPath::new(&python).unwrap()]).unwrap();
    drop(store);
    // The graph as a program writes it (`py.prelude(…)`), with a Nix path as the interpreter:
    // the script is what `meta.fork` renders to.
    let body = "import sys\nopen('f', 'w').write(str(N) + open(sys.argv[1]).read())\n";
    let write_graph = |prelude: &str| {
        let fork = xin_sandbox::fork::Fork {
            host: "align/prelude".into(),
            lang: "python".into(),
            interpreter: "$in_py/bin/python3".into(),
            prelude: vec![xin_sandbox::fork::Part::Text(prelude.into())],
            body: xin_sandbox::fork::Part::Text(body.into()),
            args: true,
            inputs: vec!["py".into()],
            env: vec![],
        };
        let obj = |pairs: Vec<(&str, Value)>| {
            Value::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
        };
        let ingest = |p: &str| {
            obj(vec![
                ("kind", Value::str("ingest")),
                ("drv", obj(vec![("path", Value::str(p))])),
            ])
        };
        let mut nodes = vec![("base".to_owned(), ingest("base"))];
        for n in ["r1", "r2", "r3"] {
            nodes.push((n.to_owned(), ingest(n)));
            let meta_fork = obj(vec![
                ("host", Value::str("align/prelude")),
                ("lang", Value::str("python")),
                ("interpreter", Value::str("$in_py/bin/python3")),
                (
                    "prelude",
                    Value::Array(vec![obj(vec![("text", Value::str(prelude))])]),
                ),
                ("body", obj(vec![("text", Value::str(body))])),
                ("inputs", Value::Array(vec![Value::str("py")])),
            ]);
            let drv = obj(vec![
                ("base", Value::str("base")),
                ("script", Value::str(fork.script(true))),
                (
                    "inputs",
                    obj(vec![("py", Value::str(&python)), ("reads", Value::str(n))]),
                ),
                (
                    "args",
                    Value::Array(vec![obj(vec![("input", Value::str("reads"))])]),
                ),
            ]);
            nodes.push((
                format!("align/{n}"),
                obj(vec![
                    ("kind", Value::str("build")),
                    ("drv", drv),
                    ("meta", obj(vec![("fork", meta_fork)])),
                ]),
            ));
        }
        let graph = obj(vec![
            ("xin", Value::Int(1)),
            ("nodes", Value::Object(nodes.into_iter().collect())),
        ]);
        fs::write(dir.join("xin.json"), graph.pretty()).unwrap();
    };
    write_graph("import sys\nprint('prelude ran', file=sys.stderr)\nN = 42\n");

    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("host      align/prelude  started in "),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("results/align/r2/f")).unwrap(),
        "42two"
    );

    let o = xin(dir, &["job", "log", "align/prelude", "--stdout"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "",
        "the prelude printed to stderr"
    );
    let o = xin(dir, &["job", "log", "align/prelude", "--stderr"]);
    assert!(text(&o).contains("prelude ran"), "{}", text(&o));
    let o = xin(dir, &["job", "log", "align/prelude", "--list"]);
    assert!(
        text(&o).contains("host, 1 cpu(s), prelude ") && !text(&o).contains("unfinished"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["job", "show", "align/prelude"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("host     align/prelude")
            && out.contains("ok; prelude ")
            && out.contains("3 job(s) forked"),
        "{out}"
    );
    assert!(
        out.contains("/tmp/xin-run.py /tmp/xin-prelude-1.py --"),
        "{out}"
    );

    let o = xin(dir, &["job", "show", "align/prelude", "--json"]);
    let out = String::from_utf8_lossy(&o.stdout);
    let Value::Object(v) = Value::decode_lenient(out.as_bytes()).unwrap() else {
        panic!("{out}");
    };
    let Value::Array(hosts) = &v["hosts"] else {
        panic!("{out}");
    };
    let [Value::Object(host)] = &hosts[..] else {
        panic!("{out}");
    };
    assert_eq!(host["cpus"], Value::Int(1), "{out}");
    assert_eq!(host["runs"], Value::Int(1), "{out}");
    let Value::Str(script) = &host["script"] else {
        panic!("{out}");
    };
    let o = xin(dir, &["job", "show", "align/prelude", "--script"]);
    assert_eq!(&String::from_utf8_lossy(&o.stdout), script);
    assert!(script.contains("/tmp/xin-run.py"), "{script}");

    // Rebuilt cold: the same.
    let o = xin(dir, &["check", "--cold", "align/r2"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("same      align/r2") && out.contains("its result's run: forked"),
        "{out}"
    );

    // A forgotten output: the job runs again.
    let o = xin(dir, &["store", "forget", "align/r3"]);
    assert!(
        o.status.success() && text(&o).contains("forgot    align/r3"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["build"]);
    assert!(
        text(&o).contains("built     align/r3") && !text(&o).contains("built     align/r1"),
        "{}",
        text(&o)
    );

    // A glob: build jobs only (not the ingested `r1` … `r3`); a dry run first.
    let o = xin(dir, &["store", "forget", "-n", "align/*"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.matches("would go").count() == 3 && out.contains("dry run"),
        "{out}"
    );
    let o = xin(dir, &["store", "forget", "**"]);
    let out = text(&o);
    assert!(
        o.status.success()
            && out.matches("forgot    align/").count() == 3
            && !out.contains("forgot    r1"),
        "{out}"
    );
    let o = xin(dir, &["build"]);
    assert_eq!(
        text(&o).matches("built     align/").count(),
        3,
        "{}",
        text(&o)
    );
    let o = xin(dir, &["store", "forget", "nope/*"]);
    assert!(
        !o.status.success() && text(&o).contains("matches no build job"),
        "{}",
        text(&o)
    );

    // A prelude that reads the body's inputs: in the host, they aren't there.
    write_graph("import json\nN = len(json.load(open('/etc/xin/inputs.json')))\n");
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["check", "--cold", "align/r1"]);
    let out = text(&o);
    assert!(
        !o.status.success() && out.contains("DIFFERS   align/r1"),
        "{out}"
    );
    let o = xin(dir, &["check", "--cold", "r1"]);
    assert!(
        !o.status.success() && text(&o).contains("r1: no job to check"),
        "{}",
        text(&o)
    );
}

/// `xin.project.editor` (D-102): after the program, the nodes are built into their own view and
/// `pyproject.toml` gets a pyright execution environment per root, pointing into the store;
/// the user's entries stay, and xin's go when the program no longer declares them.
#[test]
fn editor_environments() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let dir = dir.as_path();
    fs::write(dir.join("pyproject.toml"), "[tool.pyright]\npythonVersion = \"3.14\"\n\n[[tool.pyright.executionEnvironments]]\nroot = \"mine\"\n").unwrap();
    let program = r#"import xin

env = xin.literal("env", {"lib/python3.12/site-packages/foo.py": "X = 1\n"})
mods = xin.literal("mods", {"bar.py": "Y = 2\n"})
xin.project.editor(env, root="scripts")
xin.project.editor(xin.with_base(env).builder(mods, "bar.py", lang="python"), root="./scripts/old/")  # a builder: its node
"#;
    fs::write(dir.join("xinfile.py"), program).unwrap();
    let o = xin(dir, &["eval"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("for editors: building env, mods"), "{out}");
    assert!(
        out.contains("pyproject.toml: editors see .xin/store/o/") && out.contains(" in scripts/\n"),
        "{out}"
    );
    let py = fs::read_to_string(dir.join("pyproject.toml")).unwrap();
    // Deeper roots first, then the user's.
    let (old, scripts, mine) = (
        py.find("root = \"scripts/old\"").unwrap(),
        py.find("root = \"scripts\"\n").unwrap(),
        py.find("root = \"mine\"").unwrap(),
    );
    assert!(old < scripts && scripts < mine, "{py}");
    assert!(
        py.contains("pythonVersion = \"3.12\"\nextraPaths = [\".xin/store/o/"),
        "{py}"
    );
    let site = py.lines().find(|l| l.contains("site-packages")).unwrap();
    let site = site.split('"').nth(1).unwrap();
    assert!(dir.join(site).join("foo.py").is_file(), "{site}");
    // The environment's own files see it too: an entry rooted at it.
    assert!(
        py.contains(&format!(
            "root = \"{site}\"\npythonVersion = \"3.12\"\nextraPaths = [\"{site}\"]"
        )),
        "{py}"
    );
    assert!(!out.contains(&format!("in {site}/")), "{out}");
    assert!(
        dir.join(".xin/views/xin-editor/env").exists() && !dir.join("results-xin-editor").exists()
    );

    // Again: nothing changes, nothing said.
    let o = xin(dir, &["eval"]);
    assert!(
        o.status.success() && !text(&o).contains("pyproject.toml:"),
        "{}",
        text(&o)
    );
    assert_eq!(fs::read_to_string(dir.join("pyproject.toml")).unwrap(), py);

    // Not declared any more: xin's entries and the view go, the user's stays.
    fs::write(
        dir.join("xinfile.py"),
        "import xin\n\nxin.literal(\"env\", \"x\")\n",
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(
        o.status.success() && text(&o).contains("scripts/ no longer has an environment of its own"),
        "{}",
        text(&o)
    );
    assert_eq!(
        fs::read_to_string(dir.join("pyproject.toml")).unwrap(),
        "[tool.pyright]\npythonVersion = \"3.14\"\n\n[[tool.pyright.executionEnvironments]]\nroot = \"mine\"\n"
    );
    assert!(!dir.join(".xin/views/xin-editor").exists());

    let head = "import xin\na = xin.literal(\"a\", \"A\")\nb = xin.literal(\"b\", \"B\")\n";
    for (body, want) in [
        (
            "xin.project.editor(a, root=\"r\", language=\"r\")",
            "language 'r' isn't supported yet, only \"python\"",
        ),
        (
            "xin.project.editor(a, root=\"../x\")",
            "root '../x' is not a directory below the project",
        ),
        (
            "xin.project.editor(a, root=\".\")",
            "root '.' is not a directory below the project",
        ),
        (
            "xin.project.editor(xin.with_base(a), root=\"s\")",
            "this builder runs the base's /bin/sh, not an interpreter from a node",
        ),
        (
            "xin.project.editor(a, root=\"s\")\nxin.project.editor(b, root=\"s/\")",
            "xin.project.editor: 's' already sees a",
        ),
        (
            "xin.project.editor(xin.node(\"nope\"), root=\"s\")",
            "xin.project.editor: nope (for 's') is not a node of the graph",
        ),
    ] {
        fs::write(dir.join("xinfile.py"), format!("{head}{body}\n")).unwrap();
        let o = xin(dir, &["eval"]);
        assert!(
            !o.status.success() && text(&o).contains(want),
            "{body}: {}",
            text(&o)
        );
    }
}

/// D-112: views of xin's own exports from before are removed by the next evaluation (their links
/// and the directories that leaves empty; anything else in them stays).
#[test]
fn old_views_of_xins_own_exports_go() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for d in [
        "results-xin-ifd/x",
        "results-xin-ifd-partial",
        "results-xin-editor",
    ] {
        fs::create_dir_all(dir.join(d)).unwrap();
        fs_err::os::unix::fs::symlink("/nowhere", dir.join(d).join("link")).unwrap();
    }
    fs::write(dir.join("results-xin-editor/mine.txt"), "kept").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nxin.literal(\"a\", \"A\")\n",
    )
    .unwrap();
    let o = xin(dir, &["eval"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!dir.join("results-xin-ifd").exists() && !dir.join("results-xin-ifd-partial").exists());
    assert!(!dir.join("results-xin-editor/link").exists());
    assert_eq!(
        fs::read_to_string(dir.join("results-xin-editor/mine.txt")).unwrap(),
        "kept"
    );
}

/// D-112: xin-py's view paths are the views `xin build` makes for those exports.
#[test]
fn own_views_agree() {
    assert_eq!(
        xin_py::IFD_VIEW,
        xin_graph::format::view_name(xin_py::IFD_EXPORT)
    );
    assert_eq!(
        xin_py::editor::EDITOR_VIEW,
        xin_graph::format::view_name(xin_py::editor::EDITOR_EXPORT)
    );
}
