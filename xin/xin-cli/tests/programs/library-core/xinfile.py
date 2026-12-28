"""Nodes, outputs, paths, builders, stores and secrets: what they are as values, and their errors."""
import re

import xin
from xin import _core
from xin._core import STATE


def said(e):
    """An error's message without the program lines it quotes: `want` is in those."""
    return re.sub(r"(?m)^( +\S+\.py:\d+) .*", r"\1", str(e))


def fails(want, f, *args, **kwargs):
    try:
        got = f(*args, **kwargs)
    except (xin.XinError, TypeError) as e:
        assert want in said(e), f"{want!r} is not in {e}"
    else:
        raise AssertionError(f"no error, but {got!r}; expected {want!r}")


def fields(n):
    return STATE.nodes[n.id].fields


node = xin.literal("base", "b", export=True)
tree = xin.ingest("tree", "lib")
out = tree.out("dev")
sub = tree / "a/b"
mod, pkg = xin.use("lib/mod.py"), xin.use("lib/pkg")
token = xin.secret("token")

# As values.
for v, text in [
    (node, "Node('base')"),
    (out, "Output('tree', 'dev')"),
    (sub, "Node('tree').path('a/b')"),
    (sub / "c", "Node('tree').path('a/b/c')"),
    (tree.path("a/") / "c", "Node('tree').path('a/c')"),
    (out.path("x"), "Output('tree', 'dev').path('x')"),
    (out / "x", "Output('tree', 'dev').path('x')"),
    (xin.here("x"), "xin.here('x')"),
    (xin.here(".") / "x" / "y", "xin.here('./x/y')"),
    (_core.Here(None, "") / "x", "xin.here('x')"),
    (_core.Here(tree, "x") / "y", "xin.here(Node('tree'), 'x/y')"),
    (xin.CALLER, "xin.CALLER"),
    (token, "xin.secret('token')"),
    (mod, "Code('mod')"),
    (xin.with_base(node), "with_base(Node('base'))"),
    (tree.builder("bin/python3"), "Node('tree').builder('bin/python3')"),
    (tree.builder("bin/python3").prelude("p", "x"), "Node('tree').builder('bin/python3').prelude('p', …)"),
    (out.builder("bin/x", lang="R"), "Output('tree', 'dev').builder('bin/x')"),
]:
    assert repr(v) == text, (repr(v), text)
for v in [node, sub]:
    fails("can't be turned into text: interpolate it into a t-string", str, v)
    fails("can't be formatted: an f-string? Use a t-string (t\"…\")", format, v)
for v in [node, out, sub, xin.here("x")]:
    fails("unsupported operand", lambda v=v: v / 3)
assert node.set() is node and node.export(False) is node and (whole := tree.out("out")).export("trees") is whole
assert str(token) == token.path == "/run/secrets/token"
assert token == xin.secret("token") and token != xin.secret("t") and token != "token"
assert len({token, xin.secret("token"), xin.secret("t")}) == 2
fails("want a relative path without '.', '..' or '//'", tree.path, "a/../b")
fails("only letters, digits and ._+@%=,:-/", tree.path, "a b")
fails("a secret's name is letters, digits and ._-", xin.secret, ".x")
fails("is in the output of Node('tree'), not a file of the project", str, _core.Here(tree, "x"))
fails("want a path relative to this file, not '/x'", xin.here, "/x")

# Where: the program's own lines, relative to the project.
assert _core.where((), "made") == "  made: (no user code)"
assert _core.show_path(_core.PROJECT + "/lib/mod.py") == "lib/mod.py"
for f, mine in [("xinfile.py", True), ("lib/mod.py", True), (".xin/py/x.py", False)]:
    assert _core.is_user(f"{_core.PROJECT}/{f}") is mine, f
assert not _core.is_user(_core.PROJECT + "2/x.py") and not _core.is_user("<string>")
fails("/etc/x.py is neither a file of the project nor code from a node", _core.here_of, "/etc/x.py", "x")

# Code as an input: the files the program loaded, by their names.
sh = xin.with_base(node)
job = sh.build("job", script=t"cat {mod} {pkg}")
assert fields(job)["inputs"] == {"mod": "code/mod:out/mod.py", "pkg": "code/pkg"}, fields(job)
assert fields(xin.node("/code/mod")) == {"path": "lib/mod.py", "name": "mod.py"}
assert fields(xin.node("/code/pkg")) == {"path": "lib/pkg"}
sh.build("job2", script=t"cat {mod}")
assert not STATE.nodes["code/mod"].also

# What isn't a reference.
fails("Node('tree').path('a/b') is only usable in a script; as an input, pass Node('tree')", _core._ref, sub)
fails("i[0] is None, not a node: does the function that should give it `return` it?", _core._ref, None, "i[0]")
fails("not a reference: 3 (int)", _core._ref, 3)
fails("i is " + repr("x" * 78) + " (str), not a node", _core._ref, "x" * 78, "i")
fails("i is '" + "x" * 78 + "… (str), not a node", _core._ref, "x" * 79, "i")
assert _core._ref("oh_1") == "oh_1" and _core._ref(out) == "tree:dev"

# Secrets.
assert _core._secret_names([token, "b"], "") == ["token", "b"] and _core._secret_names("b", "") == ["b"]
fails("j: secrets: a secret (xin.secret(\"name\")), a name, or a list of them, not int", _core._secret_names, 3, "j: ")
fails("j: secrets: 3 is not a secret (xin.secret(\"name\"))", _core._secret_names, [3], "j: ")
assert _core._secrets_in(t"{token} {node}", [xin.secret("a"), t"{xin.secret('b')}", "c"]) == {"token", "a", "b"}
assert _core._secrets_in(token, None) == {"token"}

# Builders: which language, and what they refuse.
for prog, lang in [("python", "python"), ("python3.14", "python"), ("Rscript", "R"), ("perl5.4", "perl"), ("sh", "sh")]:
    assert tree.builder("bin/" + prog).lang == lang
for prog in ["bash", "dash", "zsh"]:
    assert tree.builder(prog).lang == "sh"
fails("`R` doesn't run script files; use bin/Rscript", tree.builder, "bin/R")
fails("which language is 'awk'? pass lang= (", tree.builder, "bin/awk")
fails("unknown lang 'awk' (", tree.builder, "bin/awk", lang="awk")
py = tree.builder("bin/python3", base=node)
for build, name in [(py.build, "build"), (py.netbuild, "netbuild")]:
    fails(f"{name}('x'): give script= (argv= runs no interpreter", build, "x")
    fails(f"{name}('x'): give script= (argv= runs no interpreter", build, "x", argv=["a"], script="b")
    fails(f"Builder.{name}() got an unexpected keyword argument 'scrip'. Did you mean 'script'?", build, "x", scrip="b")
fails("a netbuild has no prelude", py.prelude("p", "x").netbuild, "x", script="b")
other = xin.literal("other", "o")
assert fields(py.build("own", script="x", base=other))["base"] == "other"
assert fields(py.build("inherited", script="x", base=None))["base"] == "base"
assert fields(py.netbuild("net", script="x"))["base"] == "base"
fails("only a Python builder has a prelude", sh.prelude, "p", "x")
fails("only a Python builder has a prelude", tree.builder("bin/perl").prelude, "p", "x")
for bad in ["", "/", "a//b", "a/../b", "a b"]:
    fails("the id is a job id: `/`-separated segments", py.prelude, bad, "x")
fails("the prelude is a t-string, a plain string or a file (a node), not int", py.prelude, "p", 3)
with xin.under("lab"):
    assert (py.prelude("p", "x").host, py.prelude("/p", "x").host) == ("lab/p", "p")
twice = py.prelude("p", "x").prelude("q", t"y")
assert len(twice.preludes) == 2 and twice.host == "q" and not py.preludes

# Stores and servers.
lab = xin.project.store("lab", "/lab", id="s1")
own = xin.project.store("own", local=True)
srv = xin.project.remote("srv", "https://x.org", keys=["k:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="], ssh="h:/s")
plain = xin.project.remote("plain", "https://y.org", keys=["k:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="])
assert [repr(s) for s in (lab, own, srv)] == ["store('lab', '/lab')", "store('own', local=True)", "remote('srv', 'https://x.org')"]
assert lab._emit() == {"name": "lab", "path": "/lab", "id": "s1"}
assert srv._emit() == {"name": "srv", "url": "https://x.org", "keys": ["k:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="], "ssh": "h:/s"}
assert plain._emit() == {"name": "plain", "url": "https://y.org", "keys": ["k:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="]}
assert xin.project.remote("srv", "https://x.org", keys=["k:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="], ssh="h:/s") is srv
fails("'srv' is declared twice, differently", xin.project.remote, "srv", "https://x.org", keys=["k:BAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="], ssh="h:/s")
fails("'srv' is declared twice, differently", xin.project.remote, "srv", "https://x.org", keys=["k:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="])

# Declared again.
fails("kind: literal vs ingest", xin.ingest, "base", "lib")
xin.literal("long", "x" * 88)
fails("vs {'long': '" + "y" * 77 + "...", xin.literal, "long", "y" * 88)
shape = [sh.build("shape", script=t"echo {n}", inputs={"a": node}) for n in [1]]
assert STATE.nodes["shape"].group

# Globs, as gitignore has them.
for glob, yes, no in [
    ("**", ["a", "a/b"], []),
    ("a/**", ["a/b", "a/b/c"], ["a", "ab/c", "x/a/b"]),
    ("**/a", ["a", "b/a", "b/c/a"], ["ba", "a/b"]),
    ("a/**/b", ["a/b", "a/x/b", "a/x/y/b"], ["ab", "a/xb", "x/a/b"]),
    ("a*/b?", ["a/bc", "ax/bc"], ["a/b", "a/x/bc", "a/b/c"]),
    ("a.b", ["a.b"], ["axb"]),
]:
    rx = _core._glob(glob)
    assert [s for s in yes + no if rx.fullmatch(s)] == yes, glob
for bad in ["a**", "a/**b/c"]:
    fails("`**` only as a whole segment", _core.check_glob, bad)
_core.check_glob("a/**/b")


class Later:
    def __await__(self):
        yield


for v in [Later(), [1, Later()], {"a": (Later(),)}, t"x {Later()}", {3, Later()}]:
    fails("which wasn't awaited: write `await Later(…)`", _core.unawaited, v, "at")
    fails("at", _core.unawaited, v, "at")
_core.unawaited([1, "a", b"b", 2.5, node, out, sub, {"a": None}], "at")
for v in [xin.here("x"), [xin.here("x")], {"a": xin.here("x")}]:
    fails("at is xin.here('x'), a path next to the code: a job doesn't see it", _core.no_here, v, "at")
fails("not a reference: 3 (int)", xin.with_base, 3)


def main():
    """Not `async`: called as it is."""
    xin.literal("from-main", "m", export=True)
