"""The child's driver: policy, loading, running, resolving (D-59)."""

from __future__ import annotations

import builtins
import importlib.abc
import importlib.machinery
import importlib.util
import inspect
import io
import json
import os
import re
import sys
import textwrap
from collections.abc import Coroutine, Sequence
from types import ModuleType
from typing import Any

from . import _code

# What the generator can't import (restricted stdlib). Our own modules may; user code may not.
DENY: dict[str, str] = {
    **dict.fromkeys(
        ["socket", "ssl", "http", "urllib", "ftplib", "smtplib", "imaplib", "poplib", "xmlrpc", "webbrowser"],
        "no network in the generator: downloads are fetch nodes",
    ),
    **dict.fromkeys(
        ["subprocess", "multiprocessing", "threading", "_thread", "concurrent", "signal", "ctypes", "pty"],
        "no processes or threads in the generator: computing is for jobs",
    ),
    **dict.fromkeys(
        ["time", "datetime", "zoneinfo", "calendar"], "no clock: the graph must not depend on when it was made"
    ),
    **dict.fromkeys(["secrets", "uuid"], "no randomness: the graph must be reproducible (`random` is seeded)"),
    **dict.fromkeys(["tempfile", "shutil"], "the generator doesn't write files"),
    **dict.fromkeys(["importlib", "runpy", "pkgutil", "zipimport"], "code comes in through xin.use"),
}
BLOCKED_EVENTS = (
    "subprocess.Popen",
    "os.system",
    "os.exec",
    "os.posix_spawn",
    "os.spawn",
    "os.fork",
    "os.forkpty",
    "socket.connect",
    "socket.bind",
    "socket.getaddrinfo",
)

PROJECT = ""


def _is_user(filename: object) -> bool:
    from . import _core

    return isinstance(filename, str) and _core.is_user(filename)


def _core_show_path(filename: str) -> str:
    from . import _core

    return _core.show_path(filename)


def _in_project(p: str) -> str | None:
    """`p` relative to the project (`.` for the project itself), or None if outside it."""
    p = os.path.abspath(p)
    if p == PROJECT:
        return "."
    return p[len(PROJECT) + 1 :] if p.startswith(PROJECT + "/") else None


def _audit(event: str, args: tuple[Any, ...]) -> None:
    # The sandbox has no project files (D-75): these calls would fail anyway; the hook says
    # what to write instead (D-67). PermissionError: code that tolerates OSError still does.
    if event == "open" and isinstance(args[0], str) and (r := _in_project(args[0])) is not None:
        raise PermissionError(
            f"xin: the program can't read {r}: data comes in as a node, "
            f"`data = xin.ingest({r!r})` (or xin.reference), then `await xin.read_text(data)`"
        )
    if event in ("os.listdir", "os.scandir"):
        r = _in_project(args[0] if args and isinstance(args[0], str) else ".")
        if r is not None:
            raise PermissionError(
                f"xin: the program can't list {r}: a directory comes in as a node, "
                f"`d = xin.reference({r!r})` (or xin.ingest), then `await xin.read_dir(d)`"
            )
    elif event.startswith(BLOCKED_EVENTS):
        raise RuntimeError(f"xin: {event} isn't allowed in the generator")


_real_import = builtins.__import__


def _guarded_import(
    name: str,
    globals: dict[str, Any] | None = None,
    locals: dict[str, Any] | None = None,
    fromlist: Sequence[str] = (),
    level: int = 0,
) -> ModuleType:
    if level == 0 and globals and _is_user(globals.get("__file__")):
        top = name.split(".")[0]
        if top in DENY:
            raise ImportError(f"xin: {top!r} isn't available in the generator: {DENY[top]}", name=name)
    return _real_import(name, globals, locals, fromlist, level)


class _SortedScandir:
    def __init__(self, entries: list[os.DirEntry[Any]]) -> None:
        self._it = iter(entries)

    def __iter__(self) -> _SortedScandir:
        return self

    def __next__(self) -> os.DirEntry[Any]:
        return next(self._it)

    def __enter__(self) -> _SortedScandir:
        return self

    def __exit__(self, *a: object) -> None:
        pass

    def close(self) -> None:
        pass


def _no_urandom(size: int) -> bytes:
    raise RuntimeError("xin: os.urandom isn't available in the generator: the graph must be reproducible (`random` is seeded)")


def _install_policy() -> None:
    # D-76: `random` is seeded, so a program may use it (and `statistics`); `os.urandom`, built
    # into the interpreter and not audited, is replaced.
    import random

    random.seed(0)
    os.urandom = _no_urandom
    sys.addaudithook(_audit)
    builtins.__import__ = _guarded_import
    real_listdir, real_scandir = os.listdir, os.scandir

    def listdir(path: Any = ".") -> list[Any]:
        return sorted(real_listdir(path))

    def scandir(path: Any = ".") -> _SortedScandir:
        with real_scandir(path) as it:
            return _SortedScandir(sorted(it, key=lambda e: e.name))

    os.listdir = listdir
    os.scandir = scandir  # type: ignore[assignment]


# ---------------------------------------------------------------- loading user code


class LintError(Exception):
    pass


class UserLoader(importlib.abc.Loader):
    """Loads a user module from the source the parent served (D-75), after the checks of
    `_lint` (D-59)."""

    def __init__(self, path: str) -> None:
        self.path = path

    def create_module(self, spec: importlib.machinery.ModuleSpec) -> None:
        return None

    def exec_module(self, module: ModuleType) -> None:
        from . import _lint

        src = _code.SOURCES[self.path]
        problems = _lint.check(src, _core_show_path(self.path))
        if problems:
            raise LintError("\n".join(problems))
        from . import _core

        code = compile(src, self.path, "exec", dont_inherit=True)
        if self.path == _core.PROGRAM:
            exec(code, module.__dict__)
            return
        with _core.importing(module.__name__, self.path):
            exec(code, module.__dict__)

    def get_source(self, fullname: str) -> str:
        return _code.SOURCES[self.path]


def _spec(name: str, loc: str) -> importlib.machinery.ModuleSpec | None:
    """The spec of a loaded file or package directory `loc`."""
    if loc in _code.DIRS:
        init = os.path.join(loc, "__init__.py")
        if init not in _code.SOURCES:
            return None
        spec = importlib.machinery.ModuleSpec(name, UserLoader(init), origin=init, is_package=True)
        spec.submodule_search_locations = [loc]
    else:
        spec = importlib.machinery.ModuleSpec(name, UserLoader(loc), origin=loc)
    spec.has_location = True
    return spec


class UseFinder(importlib.abc.MetaPathFinder):
    """`import <name>` for what `xin.use` registered, and the submodules of such packages."""

    def find_spec(self, name: str, path: Sequence[str] | None, target: ModuleType | None = None) -> Any:
        from ._core import STATE

        if "." not in name:
            loc = STATE.modules.get(name)
            return _spec(name, loc) if loc else None
        if not path or name.split(".")[0] not in STATE.modules:
            return None
        last = name.rsplit(".", 1)[1]
        for d in path:
            # A folder without `__init__.py` is not a package: a module of its name comes first.
            if os.path.join(d, last, "__init__.py") in _code.SOURCES:
                return _spec(name, os.path.join(d, last))
            if os.path.join(d, last + ".py") in _code.SOURCES:
                return _spec(name, os.path.join(d, last + ".py"))
        return None


class HintFinder(importlib.abc.MetaPathFinder):
    """Last on the path: a project file imported without `xin.use` gets a hint, not just
    'No module named'."""

    def find_spec(self, name: str, path: Sequence[str] | None, target: ModuleType | None = None) -> Any:
        if path is None:
            from ._core import STATE

            # A module of a used package, imported as if it were top-level (`from nixr import …`
            # in `helpers/__init__.py`): Python wants it relative.
            pkgs = sorted(
                (m, loc) for m, loc in STATE.modules.items() if not loc.endswith(".py") and _in_project(loc) is not None
            )
            inside = [os.path.join(loc, f) for _, loc in pkgs for f in (f"{name}.py", f"{name}/__init__.py")]
            for i, there in enumerate(_code.exists(inside) if inside else []):
                if there:
                    pkg = pkgs[i // 2][0]
                    raise ImportError(
                        f"no top-level module {name!r}, but package {pkg!r} has one: inside {pkg}, "
                        f"import it relatively (`from .{name} import …`); elsewhere as `{pkg}.{name}`",
                        name=name,
                    )
            cands = [f"{name}.py", f"{name}/__init__.py", f"lib/{name}.py"]
            for cand, there in zip(cands, _code.exists([os.path.join(PROJECT, c) for c in cands]), strict=True):
                if there:
                    raise ImportError(
                        f"{name!r} is a project file but wasn't loaded with xin.use: "
                        f"write `xin.use({cand.removesuffix('/__init__.py')!r})` before the import",
                        name=name,
                    )
        return None


# ---------------------------------------------------------------- running


def _printable(s: str) -> str:
    """`s` with a lone surrogate (from `errors="surrogateescape"`, say) as `\\udcff`: the parent
    takes only text there is a UTF-8 for."""
    return s.encode("utf-8", "backslashreplace").decode()


class _Lines(io.TextIOBase):
    """`sys.stdout` and `sys.stderr` of the program (D-77): each line goes to the parent as a
    `print` event, so that xin can mark it as the program's, in order with its requests."""

    def __init__(self, stream: str) -> None:
        self.stream = stream
        self.buf = ""

    def writable(self) -> bool:
        return True

    def write(self, s: str) -> int:
        self.buf += s
        *lines, self.buf = self.buf.split("\n")
        for line in lines:
            self._send(line)
        return len(s)

    def flush(self) -> None:
        if self.buf:
            line, self.buf = self.buf, ""
            self._send(line)

    def _send(self, line: str) -> None:
        import _xin

        _xin.send(json.dumps({"t": "print", "stream": self.stream, "text": _printable(line)}))


def _send_profile(prof: Any, program: str) -> None:
    """The program's profile (D-131): a report of where its time went, and the statistics as
    `pstats` writes them (marshal), for snakeviz and the like."""
    if prof is None:
        return
    prof.disable()
    prof.create_stats()
    import base64
    import marshal

    import _xin

    from . import _core

    stats: dict[tuple[str, int, str], tuple[int, int, float, float, Any]] = prof.stats
    total = sum(tt for _, _, tt, _, _ in stats.values()) or 1e-9

    def label(key: tuple[str, int, str]) -> str:
        file, line, func = key
        if file == "~":  # a built-in: `<built-in method _xin.request>` is waiting for xin
            return func
        where = _core.show_path(file) if _core.is_user(file) else "/".join(file.split("/")[-2:])
        return f"{func}  {where}:{line}"

    def row(key: tuple[str, int, str], t: float, calls: int) -> str:
        return f"    {t:8.3f}s {100 * t / total:5.1f}% {calls:8d}  {label(key)}"

    shown = 15
    mine = sorted(((k, v) for k, v in stats.items() if k[0] != "~" and _core.is_user(k[0])), key=lambda kv: -kv[1][3])
    own = sorted(stats.items(), key=lambda kv: -kv[1][2])
    name = os.path.basename(program)
    lines = [
        f"--- profile of {name}: {total:.2f}s in Python (waiting for xin included)",
        "  your code, by time with what it calls:      time      %    calls",
        *(row(k, ct, nc) for k, (_, nc, _, ct, _) in mine[:shown]),
        "  everything, by its own time:",
        *(row(k, tt, nc) for k, (_, nc, tt, _, _) in own[:shown]),
    ]
    for s in (sys.stdout, sys.stderr):
        s.flush()
    data = base64.b64encode(marshal.dumps(stats)).decode()
    _xin.send(json.dumps({"t": "profile", "report": "\n".join(lines) + "\n", "pstats": data}))


def _message(level: str, text: str) -> None:
    """An error or warning from xin about the program (D-77)."""
    import _xin

    for s in (sys.stdout, sys.stderr):
        s.flush()  # what the program printed before comes first
    _xin.send(json.dumps({"t": "message", "level": level, "text": _printable(text)}))


def _run_async(main: Coroutine[Any, Any, object]) -> None:
    """Run `main()`. Tasks it started must be done by then, and their errors seen: what they
    didn't declare would be missing from the graph, without a word."""
    import asyncio

    from . import _core

    tasks: list[asyncio.Task[Any]] = []

    def start(loop: asyncio.AbstractEventLoop, coro: Any, **kw: Any) -> asyncio.Task[Any]:
        tasks.append(_task(loop, coro, **kw))
        return tasks[-1]

    loop = asyncio.new_event_loop()
    loop.set_task_factory(start)
    try:
        loop.run_until_complete(main)
        # `_log_traceback`: nobody has asked for the task's exception.
        lost = [t for t in tasks if t.done() and not t.cancelled() and t._log_traceback]  # type: ignore[attr-defined]  # pyright: ignore
        errors = [e for t in lost if (e := t.exception()) is not None]
        if len(errors) == 1:
            raise errors[0]
        if errors:
            raise BaseExceptionGroup("tasks that main() didn't await failed", errors)
        for t in tasks:
            if not t.done() and not t.cancelling():
                coro: Any = t.get_coro()
                stack = tuple(_core.Frame(f, n) for f, n, _ in reversed(coro.cr_origin or ()) if _is_user(f))
                raise _core.XinError(
                    f"main() returned while a task it started, {coro.__qualname__}(), was still running: "
                    f"await it (or use an asyncio.TaskGroup)\n{_core.where(stack, 'started')}"
                )
    finally:
        for t in tasks:  # reported above, or main's own error is: asyncio needn't log them
            if not t.done():
                t._log_destroy_pending = False  # type: ignore[attr-defined]  # pyright: ignore
            elif not t.cancelled():
                t.exception()
        loop.close()


def _unawaited_reads() -> None:
    """Report the reads the program made but never awaited: their answers are lost."""
    from . import _core

    for r in _core.STATE.reads:
        if r.fut.done() and not r.fut.cancelled():
            r.fut.exception()  # retrieved: asyncio would log it as never retrieved
        if not r.awaited:
            _message("warning", f"{r.what} was never awaited: its answer is lost (`await` it)\n{_core.where(r.stack, 'asked')}")


def _showwarning(message: Warning | str, category: type[Warning], filename: str, lineno: int, file: Any = None, line: str | None = None) -> None:
    """Python's warnings, as xin's: a coroutine never awaited names the user's line it was
    made at (its origin), not where it was collected."""
    from . import _core

    text = str(message)
    if category is RuntimeWarning and "was never awaited" in text:
        first, _, origin = text.partition("\n")
        stack = tuple(
            _core.Frame(f, int(n)) for f, n in re.findall(r'File "([^"]+)", line (\d+)', origin) if _is_user(f)
        )
        _message("warning", f"{first}: write `await …`, or drop the call\n{_core.where(stack, 'made')}")
        return
    where = f"{_core_show_path(filename)}:{lineno}" if _is_user(filename) else f"{filename}:{lineno}"
    _message("warning", f"{category.__name__}: {text}\n  at: {where}")


def _report(e: BaseException) -> None:
    try:
        text = _error_text(e)
    except Exception:  # noqa: BLE001 (a failure here must not hide the program's error)
        text = _traceback_short(e)
    _message("error", text)


def _error_text(e: BaseException) -> str:
    from ._core import XinError

    if isinstance(e, XinError) and "\n  " in _text(e):  # already says where
        return "\n".join([_text(e), *_notes(e)])
    if isinstance(e, LintError):
        return f"the program breaks a rule of the loader:\n{e}"
    return _traceback(e)


def _kind(e: BaseException) -> str:
    from ._core import XinError

    return "" if isinstance(e, XinError) else f"{type(e).__name__}: "


def _text(e: BaseException) -> str:
    """The exception's message: `str` of it may fail too, being the program's code."""
    try:
        return str(e)
    except Exception as x:  # noqa: BLE001
        return f"<str() failed: {type(x).__name__}>"


def _notes(e: BaseException) -> list[str]:
    """What `e.add_note` added, as Python shows it: below the message."""
    return [str(n) for n in getattr(e, "__notes__", [])]


def _traceback_short(e: BaseException) -> str:
    """One `file:line   code` line per frame of the user's code, then the error."""
    import linecache

    lines = []
    tb = e.__traceback__
    while tb is not None:
        fn = tb.tb_frame.f_code.co_filename
        if _is_user(fn):
            line = linecache.getline(fn, tb.tb_lineno).strip()
            lines.append(f"    {_core_show_path(fn)}:{tb.tb_lineno}   {line}")
        tb = tb.tb_next
    return "\n".join(["Traceback (most recent call last):", *lines, f"{_kind(e)}{_text(e)}"] if lines else [f"{_kind(e)}{_text(e)}"])


_CAUSE = "The above exception was the direct cause of the following exception:"
_CONTEXT = "During handling of the above exception, another exception occurred:"


def _traceback(e: BaseException) -> str:
    """As Python shows it, most recent call last and the exception at the bottom (an exception
    it was raised from, or while handling, first): each frame of the user's code with its source
    around the line (`>`), the failing expression underlined, the innermost function's locals."""
    chain: list[tuple[BaseException, str]] = []  # newest first; with how the newer one followed
    seen: set[int] = set()
    cur: BaseException | None = e
    while cur is not None and id(cur) not in seen:
        seen.add(id(cur))
        if cur.__cause__ is not None:
            nxt, how = cur.__cause__, _CAUSE
        elif cur.__context__ is not None and not cur.__suppress_context__:
            nxt, how = cur.__context__, _CONTEXT
        else:
            nxt, how = None, ""
        chain.append((cur, how))
        cur = nxt
    out: list[str] = []
    for i, (x, _) in enumerate(reversed(chain)):
        if i:
            out += ["", chain[len(chain) - 1 - i][1], ""]
        frames = _frames(x)
        if frames:
            out += ["Traceback (most recent call last):", *frames]
        out += [f"{_kind(x)}{_text(x)}", *_notes(x)]
        if isinstance(x, BaseExceptionGroup):  # a task group's: what went wrong is in it
            subs: tuple[BaseException, ...] = x.exceptions  # pyright: ignore[reportUnknownVariableType, reportUnknownMemberType]
            for k, sub in enumerate(subs[:_SUBS_MAX], 1):
                out += ["", f"  {k} of {len(subs)}:", textwrap.indent(_error_text(sub), "    ")]
            if len(subs) > _SUBS_MAX:
                out += ["", f"  … and {len(subs) - _SUBS_MAX} more"]
    return "\n".join(out)


_CONTEXT_BEFORE, _CONTEXT_AFTER = 2, 1
_SUBS_MAX = 10
_FRAMES_ENDS = 10


def _frames(e: BaseException) -> list[str]:
    import linecache

    tbs = []
    tb = e.__traceback__
    while tb is not None:
        f = tb.tb_frame
        # `__tracebackhide__ = True` (pytest's convention) in a function or a module: a library
        # whose errors are about its caller's arguments keeps its own frames out.
        hide = f.f_locals.get("__tracebackhide__") or f.f_globals.get("__tracebackhide__")
        if _is_user(f.f_code.co_filename) and not hide:
            tbs.append(tb)
        tb = tb.tb_next
    out: list[str] = []
    for i, tb in enumerate(tbs):
        if len(tbs) > 2 * _FRAMES_ENDS and _FRAMES_ENDS <= i < len(tbs) - _FRAMES_ENDS:
            if i == _FRAMES_ENDS:  # endless recursion: how it began and ended tells enough
                out.append(f"  … {len(tbs) - 2 * _FRAMES_ENDS} calls more")
            continue
        code, n = tb.tb_frame.f_code, tb.tb_lineno
        fn = code.co_filename
        where = f"  {_core_show_path(fn)}:{n}"
        out.append(where if code.co_name == "<module>" else f"{where}  in {code.co_name}()")
        # A call over several lines is shown whole (up to _SPAN_MAX lines), each line marked.
        span_end = min(_span_end(tb), n + _SPAN_MAX - 1)
        first, last = max(1, n - _CONTEXT_BEFORE), span_end + _CONTEXT_AFTER
        src = [(k, linecache.getline(fn, k).rstrip()) for k in range(first, last + 1)]
        while src and not src[-1][1] and src[-1][0] > span_end:  # no blank lines around it
            src.pop()
        while src and not src[0][1] and src[0][0] < n:
            src.pop(0)
        width = len(str(src[-1][0])) if src else 1
        for k, line in src:
            out.append(f"    {'>' if n <= k <= span_end else ' '} {k:>{width}}  {line}".rstrip())
            if k == n and (carets := _carets(tb, line)):
                out.append(f"      {' ' * width}  {carets}")
        if i == len(tbs) - 1 and code.co_name != "<module>":
            out += _locals(tb.tb_frame.f_locals)
    return out


_SPAN_MAX = 15


def _position(tb: object) -> tuple[int | None, int | None, int | None, int | None] | None:
    """(line, end line, column, end column) of the instruction that failed."""
    positions = list(tb.tb_frame.f_code.co_positions())  # type: ignore[attr-defined]
    i = tb.tb_lasti // 2  # type: ignore[attr-defined]
    return positions[i] if 0 <= i < len(positions) else None


def _span_end(tb: object) -> int:
    """The last line of the failing expression (a call over several lines)."""
    p = _position(tb)
    n: int = tb.tb_lineno  # type: ignore[attr-defined]
    if p is None or p[0] != n or p[1] is None:
        return n
    return max(n, p[1])


def _carets(tb: object, line: str) -> str:
    """`^^^` under the expression that failed, if it is only part of the line."""
    p = _position(tb)
    if p is None:
        return ""
    start, end, col, end_col = p
    if start != tb.tb_lineno or end != start or col is None or end_col is None:  # type: ignore[attr-defined]
        return ""
    # Columns count UTF-8 bytes.
    raw = line.encode()
    col, end_col = len(raw[:col].decode(errors="replace")), len(raw[:end_col].decode(errors="replace"))
    indent = len(line) - len(line.lstrip())
    code = re.sub(r"\s+#[^'\"]*$", "", line)  # without a trailing comment
    if col <= indent and end_col >= len(code.rstrip()):
        return ""  # the whole line: nothing to point at
    return " " * col + "^" * max(1, end_col - col)


_LOCAL_WIDTH = 100


def _locals(scope: dict[str, object]) -> list[str]:
    import types

    out: list[str] = []
    for k in sorted(scope):
        v = scope[k]
        if k.startswith("_") or isinstance(v, (types.ModuleType, types.FunctionType, type)):
            continue
        try:
            r = repr(v)
        except Exception as x:  # noqa: BLE001
            r = f"<repr failed: {type(x).__name__}>"
        r = r.replace("\n", "\\n")
        if len(r) > _LOCAL_WIDTH:
            r = r[: _LOCAL_WIDTH - 1] + "…"
        out.append(f"      {k} = {r}")
    return ["    locals:"] + out if out else []


def _task(loop: Any, coro: Any, *, context: Any = None, **kwargs: Any) -> Any:
    """A task that remembers whose code started it (D-200): its own stack begins with it."""
    import asyncio
    import contextvars

    from . import _core

    chain = _core.code_chain()
    context = contextvars.copy_context() if context is None else context
    context.run(_core._caller.set, chain)  # pyright: ignore[reportPrivateUsage]
    return asyncio.Task(coro, loop=loop, context=context, **kwargs)


def main(project: str, program: str, stubs: bool, profile: bool = False, nested: str | None = None) -> int:
    """Run the graph program `program` (`xinfile.py`, D-74) and send the graph to the parent.
    `stubs`: send the stubs too (`.xin/py/xin/__init__.pyi`). `profile`: under cProfile, and
    send where its time went (D-131), also when it fails. `nested`: for the program of another
    project, which has this one in that folder (D-205): send the nodes for `xin.nest` instead."""
    global PROJECT
    PROJECT = project
    import _xin

    from . import _core

    _core.PROJECT, _core.PROGRAM, _core.SHOWN = project, program, nested or ""
    sys.stdout, sys.stderr = _Lines("stdout"), _Lines("stderr")
    prof = None
    if profile:
        import cProfile

        prof = cProfile.Profile()
    _install_policy()
    # A coroutine never awaited is reported where it was made (see `_showwarning`).
    sys.set_coroutine_origin_tracking_depth(64)
    import warnings

    warnings.showwarning = _showwarning
    sys.meta_path.insert(0, UseFinder())
    sys.meta_path.append(HintFinder())
    try:
        if prof is not None:
            prof.enable()
        if _code.load(program) != "file":
            raise _core.XinError(f"{os.path.relpath(program, project)}: not found")
        spec = _spec("xinfile", program)
        assert spec and spec.loader
        mod = importlib.util.module_from_spec(spec)
        sys.modules["xinfile"] = mod
        spec.loader.exec_module(mod)
        fn = getattr(mod, "main", None)
        if inspect.iscoroutinefunction(fn):
            _run_async(fn())
            _unawaited_reads()
        elif callable(fn):
            made = fn()
            if inspect.isgenerator(made) or inspect.isasyncgen(made):
                code = made.gi_code if inspect.isgenerator(made) else made.ag_code
                at = (_core.Frame(code.co_filename, code.co_firstlineno),)
                raise _core.XinError(
                    f"main() has a `yield`, so calling it runs nothing: declare the jobs without\n{_core.where(at, 'defined')}"
                )
        graph = _core.STATE.resolve()
        for root, (job, _, stack) in _core.STATE.editors.items():
            if job not in graph["nodes"]:
                raise _core.XinError(f"xin.project.editor: {job} (for {root!r}) is not a node of the graph\n{_core.where(stack, 'declared')}")
        packed = None
        if nested is not None:
            from . import _nest

            packed = _nest.pack(graph)
        for w in () if nested is not None else _core.STATE.flake_warnings() + _core.STATE.replace_warnings() + _core.STATE.redeclared():
            _message("warning", w.removeprefix("warning: "))
    except BaseException as e:  # noqa: BLE001
        _report(e)
        _send_profile(prof, program)
        return 1
    _send_profile(prof, program)
    if packed is not None:
        _xin.send(json.dumps({"t": "done", "nested": packed}))
        return 0
    modules = [{"name": n, "path": p} for n, p in sorted(_core.STATE.modules.items())]
    msg: dict[str, Any] = {
        "t": "done",
        "graph": graph,
        "modules": modules,
        "editors": [{"root": r, "language": "python", "job": j, "output": o} for r, (j, o, _) in sorted(_core.STATE.editors.items())],
    }
    if stubs:
        from . import _stubs

        msg["stubs"] = _stubs.render()
    for s in (sys.stdout, sys.stderr):
        s.flush()
    _xin.send(json.dumps(msg))
    return 0
