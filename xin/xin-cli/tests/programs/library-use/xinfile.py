"""`xin.use` of code from nodes, and what it refuses."""
import re

import xin


def said(e):
    """An error's message without the program lines it quotes: `want` is in those."""
    return re.sub(r"(?m)^( +\S+\.py:\d+) .*", r"\1", str(e))


def fails(want, f, *args, **kwargs):
    try:
        got = f(*args, **kwargs)
    except xin.XinError as e:
        assert want in said(e) and "xinfile.py:" in str(e), f"{want!r} is not in {e}"
    else:
        raise AssertionError(f"no error, but {got!r}; expected {want!r}")


lib = xin.ingest("the/pkg-1.0", "lib/pkg", export=True)
assert xin.use(lib).name == "pkg_1_0"
import pkg_1_0

# Code beside it: a file, a package, and what is neither.
assert xin.use(pkg_1_0.HELPER).name == "helper"
import helper

assert helper.X == "helper"
assert xin.use(pkg_1_0.here("more"), name="extra").name == "extra"
import extra

assert extra.Y == "more"
for bad in ["notes.txt", "nope.py", "nope"]:
    fails("no .py file or package there", xin.use, pkg_1_0.here(bad))
fails("is code in the output of Node('the/pkg-1.0'): a job takes that node as its input", xin.use(pkg_1_0.HELPER)._graph_ref)

# A path beside it, as data.
at = pkg_1_0.here("notes.txt")
fails("the job id is a str, not Here", xin.ingest, at, at)
fails("and keeps its name there", xin.ingest, "notes", at, name="x")
fails("export that node, not a path in it", xin.ingest, at, export=True)
assert xin.ingest(pkg_1_0.here(".")) is pkg_1_0.here(".").at

# Modules in a directory without `__init__.py`, by name.
loose = xin.ingest("loose", "lib/loose")
assert xin.use(loose, name="two").name == "two"
import two

assert two.Z == 2
fails("neither __init__.py nor loose.py; its .py files: one.py, two.py (name=\"x\" imports x.py)", xin.use, loose)
fails("no .py files at its top", xin.use, xin.ingest("empty", "lib/empty"))
one = xin.ingest("one", "lib/loose/one.py")
assert xin.use(one).name == "one"
import one as single

assert single.Z == 1
fails("the name 'two' is already used for", xin.use, one, name="two")
fails("'a-b' is not a module name; pass name=", xin.use, one, name="a-b")
fails("'lib/nope.py' doesn't exist", xin.use, "lib/nope.py")
fails("is outside the project", xin.use, "/etc/x.py")

# One file has nothing next to it.
xin.use(xin.ingest("single", "lib/alone/single.py"), name="alone")
import alone

fails("the code is single, one file: nothing is next to it", alone.beside)

# What a used package doesn't have is a plain ImportError, which code may expect.
for missing in ["pkg_1_0.nope", "pkg_1_0.nope.deeper", "helper.nope", "nowhere"]:
    try:
        __import__(missing)
    except ModuleNotFoundError as e:
        assert missing.startswith(e.name or "?"), (missing, e)
    else:
        raise AssertionError(missing)
