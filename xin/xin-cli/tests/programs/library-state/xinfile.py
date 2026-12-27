"""What a program's declarations add up to: warnings, overrides, and code used from a node."""
import re

import xin
from xin import _core
from xin._core import STATE, NodeDef, State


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


def eq(got, want):
    assert got == want, f"\n{got!r}\n--- is not\n{want!r}"


def frames(*lines):
    return tuple(_core.Frame(_core.PROJECT + "/xinfile.py", n) for n in lines)


# Flakes: one name, several pins.
s = State()
one = s.flake("nixpkgs", "github:a/b/1", frames(1))
assert s.flake("nixpkgs", "github:a/b/1", frames(2)) is one
s.flake("other", "github:a/b/1", frames(3))
eq(s.flake_warnings(), [])
s.flake("nixpkgs", "github:a/b/2", frames(4))
(w,) = s.flake_warnings()
assert w.startswith("warning: flake 'nixpkgs' has 2 pins") and "\n  github:a/b/1\n" in w and "\n  github:a/b/2\n" in w, w
s.follow("nixpkgs", "github:a/b/3", frames(5))
s.follow("nixpkgs", "github:a/b/3", frames(6))
eq((s.flake_warnings(), s.flake_url(one)), ([], "github:a/b/3"))
fails("xin.project.follow('nixpkgs'): two urls\n  github:a/b/3\n", s.follow, "nixpkgs", "github:a/b/4", frames(7))
fails("one word of letters, digits and . _ + - (like 'my-pkgs')", s.flake, "x/my pkgs", "github:a/b", ())
fails("one word of letters, digits and . _ + - (like 'nixpkgs')", s.flake, 3, "github:a/b", ())

# Declared again and again.
s = State()
for i, (id, times, stack) in enumerate([
    ("a", 5, frames(1)),
    ("b", 6, frames(2, 3)),
    ("c", 7, frames(2, 9)),
    ("d", 6, frames(2)),
    ("e", 6, frames(2, 4)),
    ("f", 6, frames(8)),
    ("g", 6, ()),
]):
    for _ in range(times):
        s.declare(id, "literal", {"files": {"x": str(i)}}, stack)
told = [w.split(":")[0] for w in s.redeclared()]
eq(told, ["c (7 times), d (6 times), b (6 times) and 1 more", "f (6 times)", "g (6 times)"])

# One recipe under several ids, one of them relative inside `under`.
s = State()
x, y = {"files": {"x": "x"}}, {"files": {"y": "y"}}
s.declare("a", "literal", x, ())
s.declare("/b", "literal", x, ())
with xin.under("p"):
    s.declare("/c", "literal", x, ())
    s.declare("d", "literal", x, (), absolute=True)
    s.declare("e", "literal", y, ())
    s.declare("j1", "build", {"argv": ["x"]}, ())
    s.declare("j2", "build", {"argv": ["x"]}, ())
eq((sorted(s.nodes), s.same_leaves()), (["a", "b", "c", "d", "p/e", "p/j1", "p/j2"], []))
with xin.under("q"):
    s.declare("e", "literal", y, ())
(w,) = s.same_leaves()
assert w.startswith("warning: one literal recipe under 2 job ids: p/e, q/e (called inside `under`?"), w


# Sets: the last one wins only with override, and once.
def cpus(*sets, given=None):
    s = State()
    s.nodes["n"] = NodeDef("n", "build", {"script": "x", "base": "oh_1"} | ({} if given is None else {"cpus": given}), ())
    for value, override in sets:
        s.add_set("n", {"cpus": value}, override, (), exact=True)
    return s.effective(s.nodes["n"])["cpus"]


eq(cpus((1, False)), 1)
eq(cpus((1, False), (1, False), given=1), 1)
eq(cpus((2, True), given=1), 2)
eq(cpus((2, True), (3, False), given=1), 2)
eq(cpus((3, False), (2, True)), 2)
eq(cpus((1, True), (3, False), given=1), 1)  # said again with override: it holds
eq(cpus((2, True), (2, True), given=1), 2)
for sets, given in [([(2, False)], 1), ([(1, False), (2, False)], None), ([(2, True), (3, True)], 1), ([(1, False), (2, False)], 1)]:
    fails("n: cpus is set twice (rule 2; mark one `override=True`)", cpus, *sets, given=given)

# What was read stays as it was, but for where it runs.
s = State()
s.nodes["n"] = NodeDef("n", "build", {"script": "x", "base": "oh_1"}, ())
s.nodes["f"] = NodeDef("f", "fetch", {"url": "https://x.org"}, ())
s.freeze("n", ())
s.freeze("f", ())
s.add_set("n", {"cpus": 2}, False, (), exact=True)
s.add_set("f", {"ephemeral": True}, False, (), exact=True)
fails("n can't be changed: the program read it before", s.add_set, "n", {"base": "oh_2"}, True, (), exact=True)
fails("f can't be changed: the program read it before", s.add_set, "f", {"cpus": 2}, True, (), exact=True)


class Later:
    def __await__(self):
        yield


fails("n: env is", State().add_set, "n", {"env": {"a": Later()}}, False, frames(1), exact=True)
fails("n: args is Later(…), which wasn't awaited: write `await Later(…)`\n  declared:\n    xinfile.py:1", State().declare, "n", "build", {"args": Later()}, frames(1))

# Stores: the line that names one, among several.
s = State()
s.declare_store(_core.Remote("srv", "https://x.org", (), None, ()))
s.declare_store(_core.Store("lab", "/lab", None, True, ()))
s.declare_store(_core.Store("old", "/old", None, False, ()))
s.nodes["n"] = NodeDef("n", "build", {"script": "x", "base": "oh_1"}, frames(1))
s.nodes["m"] = NodeDef("m", "build", {"script": "x", "base": "oh_1"}, frames(1))
s.add_set("n", {"store": "nope"}, False, frames(2), exact=True)
s.add_set("n", {"cpus": 1}, False, frames(3), exact=True)
s.add_set("m", {"store": "lab"}, False, frames(4), exact=True)
fails("n: store='nope' is not declared: `xin.project.store('nope', path)` (declared: lab, old)\n  given:\n    xinfile.py:2", s.graph, ["n"])
eq(s.graph(["m"])["defaults"], {"meta": {"store": "lab"}})

# `xin.under(export=…)` maps.
for bad in [3, {"a": 1}, {1: "a"}, {"": "a"}, {"a": "/"}, ""]:
    fails("xin.under(export=", _core._check_export_map, bad, ())
eq(_core._check_export_map({"/a": "/b", "*": True, "c": False}, ()), {"a": "b", "*": True, "c": False})


async def main():
    lib = xin.ingest("the/lib", "lib/pkg")
    code = xin.use(lib, name="tool")
    import tool
    from tool.sub import deep

    eq((repr(tool.HERE), repr(tool.ROOT)), ("xin.here(Node('the/lib'), 'data/a.txt')", "xin.here(Node('the/lib'), '')"))
    eq(repr(deep.UP), "xin.here(Node('the/lib'), 'data')")
    fails("leaves the output of Node('the/lib'), which the code is in", tool.here, "..")
    fails("leaves the output of Node('the/lib'), which the code is in", deep.here, "../../x")
    eq(repr(xin.ingest(tool.HERE)), "Node('the/lib').path('data/a.txt')")
    eq(code._graph_ref(), "the/lib:out")
    assert _core.is_user(tool.__file__) and _core.show_path(tool.__file__) == "the/lib/__init__.py", _core.show_path(tool.__file__)
    tool.make("made")
    eq([_core.show_path(f.filename) for f in STATE.nodes["made"].stack], ["xinfile.py", "the/lib/__init__.py"])
    xin.export("default", lib)
