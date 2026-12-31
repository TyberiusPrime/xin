"""What a program declares, as the graph has it: scripts, args, sets, exports, `xin.under`."""
import re

import xin
from xin import _core
from xin._core import STATE, State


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


def eff(n):
    return STATE.effective(STATE.nodes[n.id])


def eq(got, want):
    assert got == want, f"\n{got!r}\n--- is not\n{want!r}"


base = xin.literal("base", "b")
sh = xin.with_base(base)
a, b = xin.ingest("in/a", "."), xin.ingest("in/b", ".")
one, two = xin.literal("one", "1"), xin.literal("two", {"x": "", "y": ""})
odd = xin.literal("odd", {"a b": ""})
token = xin.secret("token")


# Scripts, by language.
def render(t, lang="sh", **kw):
    inputs, env = {}, {}
    script, shape = _core.render(t, inputs, env, lang, **kw)
    return script.removesuffix("\n"), inputs, env, shape.split("\0")


eq(render(t"cat {a} {b.out('dev')}"), ("cat $in_a $in_b_out_dev", {"a": "in/a", "b_out_dev": "in/b:dev"}, {}, ["cat ", "<in:a:>", " ", "<in:b_out_dev:>"]))
eq(render(t"{one} {two} {one.out('out')}")[:2], ("$in_one/one $in_two $in_one_out_out/one", {"one": "one", "two": "two", "one_out_out": "one:out"}))
eq(render(t"{token} {token!s} {token!r}"), ("/run/secrets/token /run/secrets/token xin.secret('token')", {}, {}, ["<secret:token>", " ", "<text>", " ", "<text>"]))
eq(render(t"{a / 'x/y'} {a.path('z')}")[:2], ("$in_a/x/y $in_a_path_z/z", {"a": "in/a", "a_path_z": "in/a"}))
eq(render(t"{a.out('o') / 'x'}")[1], {"a_out_o": "in/a:o"})
xs = [a / "n", b, two.out("out") / "x"]
eq(render(t"{[x for x in xs]}"), ("$in_xs_1/n $in_xs_2 $in_xs_3/x", {"xs_1": "in/a", "xs_2": "in/b", "xs_3": "two:out"}, {}, ["<in:xs_1:/n>", "<in:xs_2:/>", "<in:xs_3:/x>"]))
eq(render(t"{xs} {xs[:1]}")[1], {"xs_1": "in/a", "xs_2": "in/b", "xs_3": "two:out", "xs_1_1": "in/a"} | {})
eq(render(t"{xs}", "python")[0], "[" + ", ".join(_core.LANGS["python"].sub.format(e=_core.LANGS["python"].one.format(n=f"xs_{i}"), s=s) if s else _core.LANGS["python"].one.format(n=f"xs_{i}") for i, s in [(1, "n"), (2, ""), (3, "x")]) + "]")
assert render(t"{xs}", "R")[0].startswith("c(") and render(t"{xs}", "perl")[0].startswith("(")
py = _core.LANGS["python"]
eq(render(t"{a} {[a, b]} {({'k': a})} {({'k': a}):labels} {base.id:env}", "python")[0], " ".join([py.one.format(n="a"), py.many.format(n="a_b"), py.labelled.format(n="k_a"), py.labels.format(n="k_a"), py.env.format(n="p_base_id")]))
labelled = {"s": a / "Log/", "t": b, "u": b.out("o") / "x"}
eq(render(t"{labelled} {labelled:labels}")[:2], ("$in_labelled $in_labelled_labels", {"labelled": {"s": "in/a:out/Log", "t": "in/b", "u": "in/b:o/x"}}))
eq(render(t"{'x y':env} {3:env} {('q',)!r:env} {1.5:.2f} {'v'!r} {'ü'!a} {'t':>3}"), ("\"$p_x_y\" \"$p_3\" \"$p_q\" 1.50 'v' '\\xfc'   t", {}, {"p_x_y": "x y", "p_3": "3", "p_q": "('q',)"}, ["<env:p_x_y>", " ", "<env:p_3>", " ", "<env:p_q>", " ", "<text>", " ", "<text>", " ", "<text>", " ", "<text>"]))
# The same expression with another value: named after its job, then numbered.
inputs = {}
for n in (a, b, b, xin.node("other/b"), xin.node("third/b")):
    _core.render(t"{n}", inputs, {})
eq(inputs, {"n": "in/a", "b": "in/b", "b_2": "other/b", "b_3": "third/b"})
inputs = {"xs_1": "other"}
_core.render(t"{xs}", inputs, {})
eq(sorted(inputs), ["xs_1", "xs_1_", "xs_2", "xs_3"])
eq(render(t"\n    if x\n      {'y'}  \n\n    fi\n\n")[0], "if x\n  y\n\nfi")
eq(render(t"  x ", strip=False)[0], "  x ")
eq(_core.dedent("\n\t a\n\t\n\t  b"), "a\n\n b\n")
for want, t in [
    ("a list of paths takes no format spec or conversion", t"{xs:x}"),
    ("a list of paths takes no format spec or conversion", t"{xs!r}"),
    ("holds nodes or paths mixed with other values, or nested", t"{[a, 1]}"),
    ("holds nodes or paths mixed with other values, or nested", t"{[[a]]}"),
    ("holds nodes or paths mixed with other values, or nested", t"{({'k': {'l': a}})}"),
    ("{a / 'x':labels}: a path takes no format spec", t"{a / 'x':labels}"),
    ("{a!r}: a node can't be converted", t"{a!r}"),
    ("{a:x}: a node takes no format spec but `labels`", t"{a:x}"),
    ("'a b' can't go into a script unquoted", t"{odd}"),
]:
    fails(want, render, t)
fails("with list_env=False, a list of inputs has no $in_a_b", render, t"{[a, b]}", lists=False)
eq(render(t"{[a, b]}", "python", lists=False)[1], {"a_b": ["in/a", "in/b"]})


# Arguments: each is one, whatever is in it.
def args(*items):
    inputs, env = {}, {}
    out, _ = _core.render_args(_core._check_args(list(items)), inputs, env)
    return list(out), inputs


eq(args("a b", 1, 2.5, t"", t"x={'y'}z"), (["a b", "1", "2.5", "", "x=yz"], {}))
eq(args(a, a / "x", one, token), ([{"input": "a"}, {"input": "a", "path": "x"}, {"input": "one", "path": "one"}, "/run/secrets/token"], {"a": "in/a", "one": "one"}))
eq(args([a, b], {"k": a}), ([{"input": "in"}, {"input": "in_2"}], {"in": ["in/a", "in/b"], "in_2": {"k": "in/a"}}))
eq(args([a, two])[1], {"args": ["in/a", "two"]})
eq(args(t"--in={a}:{b / 'x'},{'v':env}"), ([["--in=", {"input": "a"}, ":", {"input": "b", "path": "x"}, ",v"]], {"a": "in/a", "b": "in/b"}))
named = {"t": a, "n": b}
eq(args(t"{named:labels}", t"-l{named:labels}")[0], ["t n", "-lt n"])
fails("args[0]: {named} is a list of nodes, which is several arguments", args, t"-l{named}")
# Labels are a dict's keys: nothing else has any.
both = [a, b]
for t in [t"{a:labels}", t"{both:labels}"]:
    fails(":labels}`: the keys of a dict of nodes, which this isn't", render, t)
    fails(":labels}`: the keys of a dict of nodes, which this isn't", args, t)
once = iter("xy")
fails("{next(once):env} has two values in one script", render, t"{next(once):env} {next(once):env}")
eq(render(t"{str(1):env} {str(1):env}")[2], {"p_str_1": "1"})

# A script up to 1024 bytes is in the job; a longer one is a literal, one per text.
short, long = "#" * 1023 + "\n", "#" * 1024 + "\n"
eq(STATE.nodes[sh.build("s/short", script=short).id].fields["script"], short)
eq([STATE.nodes[sh.build(i, script=long).id].fields["inputs"] for i in ["s/long", "s/again"]][0], STATE.nodes["s/again"].fields["inputs"])
assert "#" not in STATE.nodes["s/long"].fields["script"]
fails("{[a, b]} is a list of nodes, which is several arguments", args, t"{[a, b]}")
fails("{xs} is several paths, which are several arguments", args, t"{xs}")
for bad, kind in [("x", "a string"), (t"x", "a t-string"), (3, "int")]:
    fails(f"j: args is a list, one item per argument ({_core._ARGS_FORM}), not {kind}", _core._check_args, bad, "j: ")
for bad in [True, None, [1], b"x"]:
    fails(f"args[1] is {bad!r} ({type(bad).__name__}): an argument is a string", _core._check_args, ["x", bad])

# `set`: a job's by its id wins over a pattern's, both over the declaration.
job = sh.build("job", script=t"cat {a}", cpus=1, outputs=["out", "log"])
job.set(memory="1G")
xin.tree["jo?"].set(cpus=3)
eq((eff(job)["cpus"], eff(job)["memory"]), (3, "1G"))
job.set(cpus=2)
eq(eff(job)["cpus"], 2)
assert STATE.effective(STATE.nodes["job"]) is eff(job)
job.set(script=t"cat {b}")
eq((eff(job)["script"], eff(job)["inputs"]), ("cat $in_b\n", {"b": "in/b"}))
twice = sh.build("twice", script="x")
twice.set(cpus=1)
twice.set(cpus=1)
eq(eff(twice)["cpus"], 1)
clash = State()
clash.nodes = {"n": _core.NodeDef("n", "build", {"cpus": 1}, ())}
clash.add_set("n", {"cpus": 2}, (), exact=True)
clash.add_set("n", {"cpus": 3}, (), exact=True)
fails("n: cpus is set twice, differently", clash.effective, clash.nodes["n"])
fails("'nope' is used but never declared", State().closure, ["nope"])
# `replace` of a node that stands for its one file, a literal's too: the new one's file, whatever its name.
old, new = xin.literal("r/old", "1", filename="a.toml"), xin.literal("r/new", "2", filename="b.toml")
user = sh.build("r/job", script="true", inputs={"x": old}).replace(old, new)
eq(eff(user)["inputs"], {"x": "r/new:out/b.toml"})

# `under`.
lab = xin.project.store("lab", "/lab")
with xin.under("u", base=b, store=lab):
    inner = xin.build("x", script="x")
    assert (inner.id, eff(inner)["base"], eff(inner)["store"].name) == ("u/x", "in/b", "lab")
    with xin.under("v", base=a):
        eq((xin.node("y").id, eff(xin.build("z", script="x"))["base"]), ("u/v/y", "in/a"))
        eq(eff(sh.build("given", script="x"))["base"], "in/a")  # a library's own is a default
        eq(xin.tree["*"].pattern, "u/v/*")
    with xin.under(base=a):
        eq(xin.node("y").id, "u/y")
        eq(eff(xin.build("over", script="x"))["base"], "in/a")
    eq(eff(xin.build("w", script="x"))["base"], "in/b")
eq(xin.node("y").id, "y")
assert "store" not in eff(sh.build("plain", script="x"))


def under(**kw):
    with xin.under(**kw):
        pass


srv = xin.project.remote("srv", "https://x.org", keys=["k:" + "A" * 43 + "="])
fails("xin.under(): give a prefix, or something to change", under)
fails("xin.under(store='srv'): a remote: outputs get there with `xin push`", under, store=srv)
fails("base is 3 (int), not a node, an output", under, base=3)
fails("maps 'plots', but nothing inside exported to it", under, export={"plots": False, "*": True})
fails("`**` only as a whole segment", lambda: xin.tree["a**"])


# Exports, in a graph of their own.
def exported(f):
    global STATE
    kept = STATE.exports, STATE.unexports
    STATE.exports, STATE.unexports = {}, {}
    try:
        f()
        for name in STATE.unexports:
            assert name in STATE.exports, name
        return {name: {as_: sorted(r.outputs) for as_, r in STATE._export(name).items()} for name in sorted(STATE.exports)}
    finally:
        STATE.exports, STATE.unexports = kept


def every():
    xin.export("all", xin.tree["in/*"], job.out("log"), "job", job)
    xin.export("/some", xin.exports["all"], twice)
    xin.unexport("some", job.out("out"), xin.tree["in/a"])
    xin.export("less", xin.exports["some"], base)
    xin.unexport("less", xin.exports["all"], twice)
    xin.export("none", twice)
    xin.unexport("none", "twice")


eq(exported(every), {
    "all": {"in/a": ["out"], "in/b": ["out"], "job": ["log", "out"]},
    "less": {"base": ["out"]},
    "none": {},
    "some": {"in/b": ["out"], "job": ["log"], "twice": ["out"]},
})


def mapped():
    with xin.under(export={"default": "qc", "plots": False, "*": True}):
        a.export()
        b.export("plots")
        two.export("same")
        with xin.under(export="default"):
            one.export("deep")
    with xin.under(export=False):
        base.export()
    job.export({"log": True, "out": False})


eq(exported(mapped), {"default": {"job": ["log"]}, "qc": {"in/a": ["out"], "one": ["out"]}, "same": {"two": ["out"]}})
for want, ops in [
    ("'nope/*' matches no node", lambda: xin.export("e", xin.tree["nope/*"])),
    ("exports 'nope', which is never declared", lambda: xin.export("e", "nope")),
    ("export 'e': job has no output 'pdf' (it has: out, log)\n", lambda: xin.export("e", job.out("pdf"))),
    ("xin.exports['x']: there is no such export (exports: e)", lambda: xin.export("e", xin.exports["x"])),
    ("exports take each other in: e → f → e", lambda: (xin.export("e", xin.exports["f"]), xin.export("f", xin.exports["e"]))),
    ("'in/a' lies inside 'in', which is exported too", lambda: xin.export("e", xin.literal("in", "x"), a)),
    ("export 'base': a node has this id too", lambda: xin.export("base", a)),
    ("names can't be `adhoc` or end in `-live` or `-partial`", lambda: xin.export("adhoc", a)),
    ("names can't be `adhoc` or end in `-live` or `-partial`", lambda: xin.export("x-live", a)),
    ("xin.unexport('e'): in/b isn't in the export", lambda: (xin.export("e", a), xin.unexport("e", b))),
    ("xin.unexport('e'): in/a:x isn't in the export", lambda: (xin.export("e", a), xin.unexport("e", a.out("x")))),
    ("xin.unexport('e'): nothing that 'x*' matches isn't in the export", lambda: (xin.export("e", a), xin.unexport("e", xin.tree["x*"]))),
    ("xin.exports['x']: there is no such export (exports: e)", lambda: (xin.export("e", a), xin.unexport("e", xin.exports["x"]))),
    ("nothing of export 'f' isn't in the export", lambda: (xin.export("e", a), xin.export("f", b), xin.unexport("e", xin.exports["f"]))),
    ("export 'e': can't export 3 (a node, an output, a job id, xin.tree[...] or xin.exports[...])", lambda: xin.export("e", 3)),
    ("the export's name is a non-empty str (\"default\", \"qc\"), not '/'", lambda: xin.export("/", a)),
    ("an export's name is a non-empty str, not ''", lambda: xin.exports[""]),
    ("an export's name is a non-empty str, not 3", lambda: xin.exports[3]),
]:
    fails(want, exported, ops)
eq((repr(xin.exports["/qc"]), _core.known_exports(State())), ("xin.exports['qc']", " (there are none)"))
eq((_core.job_output(a), _core.job_output(a.out("x"))), (("in/a", "out"), ("in/a", "x")))
fails("expected a node or an output, not 3", _core.job_output, 3)

# The rest of the graph.
for bad in ["a b", ""]:
    fails("a name of [A-Za-z0-9._-]", xin.project.store, bad, "/x")
eq([s["name"] for s in STATE.top_level()["stores"]], ["lab"])
eq(sorted(STATE.top_level()), ["remotes", "stores"])
eq(State().top_level(), {})
net = sh.netbuild("net", script=t"curl -H @{token}", hosts=["X.org", "a.org", "x.ORG"])
node = _core.emit(STATE.nodes["net"], eff(net))
eq((node["meta"]["hosts"], node["drv"]["secrets"]), (["a.org", "x.org"], ["token"]))
node = _core.emit(STATE.nodes["job"], eff(job))
eq((node["meta"]["resources"], node["meta"]["group"]), ({"cpus": 2, "memory": "1G"}, STATE.nodes["job"].group))
eq(_core.emit(STATE.nodes["base"], eff(base)), {"kind": "literal", "drv": {"files": {"base": "b"}}})
xin.export("default", job)


# Nothing is exported unless it says so.
def declared():
    nix = xin.flake("quiet", "github:NixOS/nixpkgs/x")
    quiet = [
        xin.literal("q/literal", "x"),
        xin.ingest("q/ingest", "."),
        xin.reference("q/reference", "."),
        xin.fetch("q/fetch", url="https://x.org/a"),
        nix.pkg("hello", id="q/pkg"),
        nix.expr("q/expr", "pkgs: pkgs.hello"),
        nix.source_node(),
        xin.build("q/build", script="x", base=base),
        xin.netbuild("q/netbuild", script="x", base=base),
        sh.build("q/b", script="x"),
        sh.netbuild("q/n", script="x"),
        a.builder("bin/python3", base=base).script("q/script", "x"),
        sh.build_text("q/text", "x"),
        xin.build_text("q/text2", "x", base=base),
        sh.symlink_join("q/join", [a]),
        xin.symlink_join("q/join2", [a], base=base),
        sh.pick_file("q/pick", a / "x"),
        xin.pick_file("q/pick2", a / "x", base=base),
    ]
    assert STATE.exports == {}, list(STATE.exports.values())
    assert len({getattr(n, "of", n).id for n in quiet}) == len(quiet)


eq(exported(declared), {})
for name in ["q/text", "q/text2", "q/script", "q/join", "q/join2", "q/pick", "q/pick2"]:
    eq(eff(xin.node(name))["base"], "base")
