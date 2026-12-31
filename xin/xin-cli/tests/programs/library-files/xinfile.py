"""Nodes that are files: literals, ingests, fetches, and jobs that write files."""
import pathlib

import re

import xin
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


# Literals.
assert fields(xin.literal("l/one.txt", "x", export=True)) == {"files": {"one.txt": "x"}}
assert fields(xin.literal("l/named", "x", filename="d/f", executable=True)) == {"files": {"d/f": "x"}, "executable": ["d/f"]}
two = {"b": "1", "a": t"""
      {1:02d}
        {"x"!r}
    """}
assert fields(xin.literal("l/two", two, executable=["b", "a"])) == {
    "files": {"b": "1", "a": "01\n  'x'\n"},
    "executable": ["a", "b"],
}
one = xin.literal("l/node", "x")
fails("filename= is for one file; a dict names its files", xin.literal, "l", two, filename="x")
fails("name the file separately: xin.literal(\"spec\", text, filename='a b')", xin.literal, "l/a b", "x")
fails("the file is named after the job id, and '..' can't be one", xin.literal, "l/..", "x")
fails("l: a: the text is a str or a t-string, not int", xin.literal, "l", {"a": 1})
fails("executable=True is for one file; name the paths", xin.literal, "l", two, executable=True)
fails("executable= is True or a list of paths", xin.literal, "l", two, executable="a")
fails("{one} is a node: a literal is plain text", xin.literal, "l", t"{one}")
fails("{[one]} is a node: a literal is plain text", xin.literal, "l", t"{[one]}")
fails("a path next to the code", xin.literal, "l", t"{xin.here('x')}")

# Files of the project.
assert fields(xin.ingest("./data//a.txt")) == {"path": "data/a.txt", "name": "a.txt"}
with xin.under("prefix"):
    assert xin.ingest("data/a.txt").id == "prefix/data/a.txt"
    assert xin.ingest("raw", "data").id == "prefix/raw"
assert fields(xin.ingest("link", pathlib.Path("data/link.txt"))) == {"path": "data/link.txt", "name": "link.txt"}
assert fields(xin.reference("ref", "data/a.txt", name="b.txt")) == {"path": "data/a.txt", "name": "b.txt"}
assert fields(xin.ingest("dir", "data/")) == {"path": "data/"}
for path in ["../x", "/etc/hosts", ".", "", "a b", "a/../b"]:
    fails("can't be its own job id", xin.ingest, path)
for name in ["", ".", "..", "a/b", "a\0", 3]:
    fails("is not a file name (one path segment)", xin.ingest, "i", "data/a.txt", name=name)
    fails("is not a file name (one path segment)", xin.fetch, "f", url="https://x.org/a", name=name)
fails("data is a directory: only a file takes a name", xin.ingest, "i", "data", name="x")
fails("the job id is a str, not PosixPath: xin.ingest(\"raw/x\", 'data')", xin.ingest, pathlib.Path("i"), "data")
fails("nope doesn't exist", xin.ingest, "nope")


# Downloads: the file's name comes from the (first) URL.
def fetched(url, **kw):
    fetched.n += 1
    return fields(xin.fetch(f"f{fetched.n}/last", url=url, **kw)).get("name")


fetched.n = 0
for url, name, plain in [
    ("https://x.org/a/b.fa.gz", "b.fa.gz", "b.fa"),
    ("https://x.org/b.TGZ?x=/y#z/w", "b.TGZ", "b.tar"),
    ("https://x.org/b.tar.zst", "b.tar.zst", "b.tar"),
    ("https://x.org/a%20b.bgz", "a b.bgz", "a b"),
    ("https://x.org/a%2Fb", "a%2Fb", "a%2Fb"),
    ("https://x.org/%ff.gz", "%ff.gz", "%ff"),
    ("https://x.org/a%0Ab", "a%0Ab", "a%0Ab"),
    ("https://x.org/.gz", ".gz", ".gz"),
    ("https://x.org/gz", "gz", "gz"),
    ("https://x.org/b.txt", "b.txt", "b.txt"),
    ("https://x.org/", "last", "last"),
    ("https://x.org", "last", "last"),
    (["https://x.org/one", "https://y.org/two"], "one", "one"),
]:
    assert (fetched(url), fetched(url, unpack="decompress")) == (name, plain), url
assert fetched("https://x.org/a", name="b") == "b"
assert fetched("https://x.org/a.tar", unpack="tar") is None
assert fields(xin.fetch("m", url=("https://x.org/a", "https://y.org/a"), headers={"A": "b"}))["url"] == ["https://x.org/a", "https://y.org/a"]
fails("only a file takes a name", xin.fetch, "f", url="https://x.org/a", unpack="tar", name="x")
fails("only a file takes a name", xin.fetch, "f", git="https://x.org/a", name="x")

# Jobs that write files (`_write`).
sh = xin.with_base(one)
data = xin.ingest("data")


def script(n):
    """What the job runs, without the helpers in front."""
    long = fields(n).get("inputs", {}).get("script")  # a long one is a literal
    code = fields(xin.node(long))["files"]["script.sh"] if long else fields(n)["script"]
    return code.partition("exit 1\n  fi\n}\n")[2]


text = script(sh.build_text("t/cfg.txt", t"""
    a {data / "a.txt"}
      b {3:02d} {"it's"}  

    c"""))
assert text == (
    ": > cfg.txt\nprintf '%s' 'a ' >> cfg.txt\n" +
    "{ printf '%s' ''; _xin_p '' \"$in_data/a.txt\"; printf '%s' ''; } >> cfg.txt\n" +
    "printf '%s\\n' '' >> cfg.txt\nprintf '%s\\n' '  b 03 it'\"'\"'s' >> cfg.txt\n" +
    "printf '%s\\n' '' >> cfg.txt\nprintf '%s\\n' c >> cfg.txt\n"
), text
text = script(sh.build_text("t/dir", {"d/e/f": t"{data}", "g": "", "h": data / "a.txt"}, executable=["h", "g"]))
assert text == (
    "mkdir -p d/e\n: > d/e/f\n{ printf '%s' ''; _xin_p ../../ \"$in_data\"; printf '%s' ''; } >> d/e/f\n" +
    "printf '%s\\n' '' >> d/e/f\n: > g\ncp \"$in_h/a.txt\" h\nchmod u+w h\nchmod +x g\nchmod +x h\n"
).replace("in_h/", "in_file/"), text
assert script(sh.build_text("t/x", "a", executable=True)).endswith("chmod +x x\n")

class Read:
    def __await__(self):
        yield


for want, args, kw in [
    ("filename= is for one file; a dict names its files", [{"a": "b"}], {"filename": "x"}),
    ("no files", [{}], {}),
    ("the text is a str, a t-string or a file (a node), not int", [3], {}),
    ("{data!r} is a node: it is a path, with no conversion".replace("!r", ""), [t"{data!r}"], {}),
    ("with no conversion or format spec", [t"{data:x}"], {}),
    ("{[data]} isn't one node", [t"{[data]}"], {}),
    ("isn't one node", [t"{[data, 1]}"], {}),
    ("isn't one node", [t"{xin.secret('s')}"], {}),
    ("which wasn't awaited", [t"{Read()}"], {}),
    ("executable=True is for one file; name the paths", [{"a": "", "b": ""}], {"executable": True}),
    ("executable= is True or a list of paths", ["a"], {"executable": "w"}),
    ("executable= names 'x', 'y', which isn't one of the files", [{"a": ""}], {"executable": ["y", "a", "x"]}),
    *(("isn't a relative path", [{p: ""}], {}) for p in ["", "/a", "a/", "a//b", "./a", "../a", "a\nb", "a\0"]),
]:
    fails(want, sh.build_text, "w", *args, **kw)
    if args[0] != 3:
        fails("declared:\n    xinfile.py:", sh.build_text, "w", *args, **kw)

link = script(sh.symlink_join("j", {"": data, "x/y": data / "a.txt"}))
assert link.endswith('_xin_join "$in_join_0" \'\'\n_xin_join "$in_join_1/a.txt" x/y\n'), link
for want, nodes in [
    ("give a list of nodes, or a dict place → node", data),
    ("nothing to join", []),
    ("nothing to join", {}),
    ("w: 0 is str, not a node", ["x"]),
    ("w: 'a' is int, not a node", {"a": 1}),
    ("isn't a relative path", {"../a": data}),
]:
    fails(want, sh.symlink_join, "w", nodes)

picked = sh.pick_file("p/one", data / "a.txt")
assert repr(picked) == "Node('p/one').path('a.txt')" and script(picked.of) == 'cp "$in_file/a.txt" a.txt\nchmod u+w a.txt\n'
job = sh.build("job", script=t"true", outputs=["out", "log"])
for id, file, want in [
    ("p/two", xin.ingest("data/a.txt"), "a.txt"),
    ("p/three", xin.ingest("data/a.txt").out("out"), "a.txt"),
    ("p/four", job, "four"),
    ("p/five", job.out("log"), "five"),
    ("p/six", data / "sub/x/", "x"),
]:
    assert sh.pick_file(id, file).sub == want, id
assert sh.pick_file("p/named", data / "a.txt", name="b").sub == "b"
fails("the file is a node, an output or a path inside one, not str", sh.pick_file, "p", "data/a.txt")
for name in ["", ".", "..", "a/b", "a b", 3]:
    fails("a file name (letters, digits and ._+@%=,:-)", sh.pick_file, "p", data / "a.txt", name=name)

for name in ["", "a/b", ".x", "a b", ".."]:
    fails(f"name={name!r}: a file name", sh.script, "s", "true", name=name)
fails("path[1] is str, not a node", sh.script, "s", "true", path=[data, "x"])
launch = script(sh.script("s/run", "true", path=data))
assert "printf '%s' /bin/sh >> bin/run\nprintf '%s\\n' ' \"$_xin_here/.run-wrapped\" \"$@\"' >> bin/run\n" in launch, launch
assert "printf '%s' PATH= >> bin/run\n" in launch, launch
assert "PATH=" not in script(sh.script("s/plain", "true"))
