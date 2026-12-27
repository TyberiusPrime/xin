"""How the program's errors and warnings are shown (`xin._run`)."""
import asyncio
import os
import sys
import textwrap

import re

import xin
from xin import _core, _run

shown = xin.use("lib/shown.py")
import shown

node = xin.literal("text", "x", export=True)


def said(e):
    """An error's message without the program lines it quotes: `want` is in those."""
    return re.sub(r"(?m)^( +\S+\.py:\d+) .*", r"\1", str(e))


def report(f, *args):
    try:
        f(*args)
    except Exception as e:
        return e
    raise AssertionError("no error")


def same(got, want):
    want = textwrap.dedent(want).strip("\n")
    assert got == want, f"\n{got}\n--- is not\n{want}"


def below(e):
    """The report without this file's own frame."""
    text = _run._traceback(e)
    first, mark, rest = text.partition("  lib/shown.py")
    assert first.startswith("Traceback (most recent call last):\n  xinfile.py:"), first
    return mark + rest


same(below(report(shown.deep, {}, "ab")), f"""
  lib/shown.py:7  in deep()
      5      _hidden, text = 1, "x" * 120
      6      module = __import__("json")
    > 7      return label + str(n["missing"])  # not there
                                ^^^^^^^^^^^^
    locals:
      label = 'ab'
      n = {{}}
      text = '{"x" * 98}…
KeyError: 'missing'
""")


# A call over several lines is marked whole, and blank lines around are left out.
class Wide:
    def __repr__(self):
        raise RuntimeError

    def __call__(self, *a):
        raise ValueError("called")


e = report(shown.several, 3)
same(below(e), """
  lib/shown.py:11  in several()
      10  def several(call):
    > 11      return call(
    > 12          1,
    > 13          2,
    > 14      )
    locals:
      call = 3
TypeError: 'int' object is not callable
""")
text = _run._traceback(report(shown.several, Wide()))
assert "\n  lib/shown.py:11  in several()\n" in text and "    locals:\n      a = (1, 2)\n      self = <repr failed: RuntimeError>\n" in text, text
assert text.count("locals:") == 1, text  # the innermost function's only

# What an exception came from is shown first.
FIRST, SECOND = "KeyError: 'missing'", "ValueError: second"
for f, how in [
    (shown.handling, "During handling of the above exception, another exception occurred:"),
    (shown.caused, "The above exception was the direct cause of the following exception:"),
]:
    text = _run._traceback(report(f))
    assert f"\n{FIRST}\n\n{how}\n\nTraceback (most recent call last):\n  xinfile.py:" in text, text
    assert text.endswith("\n" + SECOND) and text.count("Traceback") == 2, text
text = _run._traceback(report(shown.quiet))
assert FIRST not in text and text.endswith("\n" + SECOND) and text.count("Traceback") == 1, text
one, two = ValueError("one"), ValueError("two")
one.__context__, two.__context__ = two, one  # a loop ends
assert _run._traceback(one).count("ValueError: one") == 1

# A group's: ten of them.
group = ExceptionGroup("many", [ValueError(f"e{i}") for i in range(12)])
text = _run._traceback(group)
assert text.startswith("ExceptionGroup: many (12 sub-exceptions)\n\n  1 of 12:\n    ValueError: e0\n\n  2 of 12:\n"), text
assert text.endswith("\n  10 of 12:\n    ValueError: e9\n\n  … and 2 more"), text
assert "more" not in _run._traceback(ExceptionGroup("ten", [ValueError(f"e{i}") for i in range(10)]))

# One line per frame, for an error in the report itself.
same(_run._traceback_short(report(shown.deep, {})).split("\n", 2)[2], """
    lib/shown.py:7   return label + str(n["missing"])  # not there
KeyError: 'missing'
""".rstrip())
assert _run._traceback_short(xin.XinError("bare")) == "bare"
assert _run._error_text(xin.XinError("told\n  declared:\n    x:1")) == "told\n  declared:\n    x:1"
assert _run._error_text(_run.LintError("x:1: no")) == "the program breaks a rule of the loader:\nx:1: no"

# Names a program may expect elsewhere.
for name, hint in [
    ("shown_too", "'shown_too' is a project file but wasn't loaded with xin.use: write `xin.use('lib/shown_too.py')` before the import"),
    ("top", "write `xin.use('top')` before the import"),
    ("inner", "no top-level module 'inner', but package 'package' has one: inside package, import it relatively (`from .inner import …`); elsewhere as `package.inner`"),
    ("no_such_module", "No module named 'no_such_module'"),
]:
    if name == "inner":
        xin.use("lib/package")
    try:
        __import__(name)
    except ImportError as e:
        assert hint in str(e), str(e)
        assert e.name == name
    else:
        raise AssertionError(name)


# A read that isn't awaited.
def refused(want, f, *args):
    e = report(f, *args)
    assert want in said(e), f"{want!r} is not in {e}"


refused("reads are awaited, in `async def main()`", xin.read, node)


# Listing: sorted, and not the project, which the program doesn't see.
names = os.listdir("/proc/self")
assert len(names) > 5 and names == sorted(names)
with os.scandir("/proc/self") as entries:
    listed = [e.name for e in entries]
assert listed == names, listed
assert iter(it := os.scandir("/proc/self")) is it and next(it).name == names[0]
for f, args, path in [
    (os.listdir, (), "."),
    (os.scandir, (), "."),
    (os.listdir, (_core.PROJECT,), "."),
    (os.listdir, (_core.PROJECT + "/lib/",), "lib"),
    (open, ("lib/shown.py",), "lib/shown.py"),
]:
    e = report(f, *args)
    assert isinstance(e, PermissionError) and f"{path!r}" in str(e), str(e)
for path in [_core.PROJECT + "2", "/no"]:
    assert isinstance(report(os.listdir, path), FileNotFoundError)
assert sys.stdout.writable() and sys.stdout.write("two\nlines") == 9

# Warnings, as they would be printed.
def message_of(f, *args):
    """The one message `f` sends."""
    said, real = [], _run._message
    _run._message = lambda level, text: said.append((level, text))
    try:
        f(*args)
    finally:
        _run._message = real
    (message,) = said
    return message


def warned(*args):
    level, text = message_of(_run._showwarning, *args)
    assert level == "warning"
    return text


here = _core.PROJECT + "/lib/shown.py"
same(warned(UserWarning("old"), UserWarning, here, 6), "UserWarning: old\n  at: lib/shown.py:6")
same(warned("old", DeprecationWarning, "/usr/x.py", 6), "DeprecationWarning: old\n  at: /usr/x.py:6")
same(warned("too fast", RuntimeWarning, "/usr/x.py", 6), "RuntimeWarning: too fast\n  at: /usr/x.py:6")
same(warned("x was never awaited", UserWarning, "/x.py", 6), "UserWarning: x was never awaited\n  at: /x.py:6")
origin = f'\nCoroutine created at (most recent call last)\n  File "/usr/x.py", line 3, in y\n  File "{here}", line 6, in z\n    code'
same(
    warned("coroutine 'f' was never awaited" + origin, RuntimeWarning, "/x.py", 1),
    "coroutine 'f' was never awaited: write `await …`, or drop the call\n"
    + "  made:\n    lib/shown.py:6   module = __import__(\"json\")",
)


async def wrong(text):
    raise ValueError(text)


async def two_lost():
    tasks = [asyncio.create_task(wrong(t)) for t in ("one", "two", "three")]
    await asyncio.wait(tasks)
    tasks[1].exception()


e = report(_run._run_async, two_lost())
assert isinstance(e, ExceptionGroup) and [str(x) for x in e.exceptions] == ["one", "three"], e
assert str(e).startswith("tasks that main() didn't await failed")


async def fine():
    gone = asyncio.create_task(wrong("gone"))
    gone.cancel()
    late = asyncio.create_task(asyncio.sleep(60))
    late.cancel()
    assert await asyncio.gather(asyncio.sleep(0, 1), asyncio.sleep(0, 2)) == [1, 2]


_run._run_async(fine())


async def main():
    r = xin.read(node)
    assert repr(r) == "xin.read(Node('text'))", repr(r)
    for f in (str, bool, format):
        refused("xin.read(Node('text')) is a read that wasn't awaited", f, r)
    refused("at is xin.read(Node('text')), a read that wasn't awaited", _core.unawaited, [r], "at")
    refused("expected a node or an output, not 3\n  asked:", xin.read, 3)
    assert await r == await xin.read(node.out("out")) == "x"
    lost = xin.read_dir(node)
    level, text = message_of(_run._unawaited_reads)
    assert level == "warning" and text.startswith("xin.read_dir(Node('text')) was never awaited: its answer is lost"), text
    assert await lost == ["text"]
