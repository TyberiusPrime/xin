"""The child's driver: policy, loading, running, resolving (D-59)."""

from __future__ import annotations

import builtins
import importlib.abc
import importlib.machinery
import importlib.util
import json
import os
import sys
from collections.abc import Sequence
from types import ModuleType
from typing import Any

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
    **dict.fromkeys(["random", "secrets", "uuid"], "no randomness: the graph must be reproducible"),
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
made_from: set[str] = set()


def _is_user(filename: object) -> bool:
    from . import _core

    return isinstance(filename, str) and _core.is_user(filename)


def _importing() -> bool:
    """Is this call Python's import machinery (which lists and opens what it imports), rather
    than the program? Whichever is nearer the call wins: `xinfile.py` itself runs under it."""
    f = sys._getframe(2)  # pyright: ignore[reportPrivateUsage]
    while f is not None:
        name = f.f_code.co_filename
        if name.startswith("<frozen importlib"):
            return True
        if _is_user(name):
            return False
        f = f.f_back
    return False


def _audit(event: str, args: tuple[Any, ...]) -> None:
    if event == "open":
        p = args[0]
        if isinstance(p, str):
            p = os.path.abspath(p)
            rel = p[len(PROJECT) :]
            if p.startswith(PROJECT + "/") and not rel.startswith(("/.xin/", "/xin-results", "/.xin-ifd")) and "/__pycache__/" not in rel:
                # D-67: the program opens code only; data comes in as nodes.
                if not p.endswith(".py"):
                    r = rel[1:]
                    raise RuntimeError(
                        f"xin: the program can't read {r}: data comes in as a node, "
                        f"`data = xin.ingest({r!r})` (or xin.reference), then `await xin.read_text(data)` (D-67)"
                    )
                made_from.add(p)
    elif event in ("os.listdir", "os.scandir"):
        p = os.path.abspath(args[0] if args and isinstance(args[0], str) else ".")
        if (p == PROJECT or p.startswith(PROJECT + "/")) and not _importing():
            r = p[len(PROJECT) + 1 :] or "."
            raise RuntimeError(
                f"xin: the program can't list {r}: a directory comes in as a node, "
                f"`d = xin.reference({r!r})` (or xin.ingest), then `await xin.ls(d)` (D-67)"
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


def _install_policy() -> None:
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


class UserLoader(importlib.machinery.SourceFileLoader):
    """Loads a user module after the checks of `_lint` (D-59). Always from source: a cached
    `.pyc` would skip the checks (and nothing is written: the project is read-only)."""

    def get_code(self, fullname: str) -> Any:  # pyright: ignore
        path = self.get_filename(fullname)
        return self.source_to_code(self.get_data(path), path)

    def source_to_code(self, data: Any, path: Any, *args: Any, **kw: Any) -> Any:  # pyright: ignore
        from . import _lint

        src = data.decode("utf-8") if isinstance(data, bytes) else str(data)
        problems = _lint.check(src, os.path.relpath(path, PROJECT))
        if problems:
            raise LintError("\n".join(problems))
        return super().source_to_code(data, path, *args, **kw)  # pyright: ignore


def _spec(name: str, loc: str) -> importlib.machinery.ModuleSpec | None:
    if os.path.isdir(loc):
        init = os.path.join(loc, "__init__.py")
        return importlib.util.spec_from_file_location(
            name, init, loader=UserLoader(name, init), submodule_search_locations=[loc]
        )
    return importlib.util.spec_from_file_location(name, loc, loader=UserLoader(name, loc))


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
            for cand in (os.path.join(d, last), os.path.join(d, last + ".py")):
                if os.path.exists(cand) and (cand.endswith(".py") or os.path.isdir(cand)):
                    return _spec(name, cand)
        return None


class HintFinder(importlib.abc.MetaPathFinder):
    """Last on the path: a project file imported without `xin.use` gets a hint, not just
    'No module named'."""

    def find_spec(self, name: str, path: Sequence[str] | None, target: ModuleType | None = None) -> Any:
        if path is None:
            for cand in (f"{name}.py", f"{name}/__init__.py", f"lib/{name}.py"):
                if os.path.exists(os.path.join(PROJECT, cand)):
                    raise ImportError(
                        f"{name!r} is a project file but wasn't loaded with xin.use: "
                        f"write `xin.use({cand.removesuffix('/__init__.py')!r})` before the import",
                        name=name,
                    )
        return None


# ---------------------------------------------------------------- running


def _report(e: BaseException) -> None:
    from ._core import XinError

    if isinstance(e, XinError) and "\n  " in str(e):  # already says where
        print(f"error: {e}", file=sys.stderr)
        return
    if isinstance(e, LintError):
        print(f"error: the program breaks a rule of the loader:\n{e}", file=sys.stderr)
        return
    import linecache

    kind = "" if isinstance(e, XinError) else f"{type(e).__name__}: "
    print(f"error: {kind}{e}", file=sys.stderr)
    tb = e.__traceback__
    while tb is not None:
        fn = tb.tb_frame.f_code.co_filename
        if _is_user(fn):
            line = linecache.getline(fn, tb.tb_lineno).strip()
            print(f"    {os.path.relpath(fn, PROJECT)}:{tb.tb_lineno}   {line}", file=sys.stderr)
        tb = tb.tb_next


def main(project: str, program: str, stubs: bool) -> int:
    """Run the graph program `program` (`xinfile.py`, D-74) and send the graph to the parent.
    `stubs`: send the stubs too (`.xin/py/xin/__init__.pyi`)."""
    global PROJECT
    PROJECT = project
    import _xin

    from . import _core

    _core.PROJECT = project
    _install_policy()
    sys.meta_path.insert(0, UseFinder())
    sys.meta_path.append(HintFinder())
    try:
        spec = _spec("xinfile", program)
        assert spec and spec.loader
        mod = importlib.util.module_from_spec(spec)
        sys.modules["xinfile"] = mod
        spec.loader.exec_module(mod)
        fn = getattr(mod, "main", None)
        if fn is not None and fn.__code__.co_flags & 0x80:  # CO_COROUTINE: an async def
            import asyncio

            loop = asyncio.new_event_loop()
            try:
                loop.run_until_complete(fn())
            finally:
                loop.close()
        elif callable(fn):
            fn()
        graph = _core.STATE.resolve()
        for w in _core.STATE.flake_warnings() + _core.STATE.same_leaves():
            print(w, file=sys.stderr)
    except BaseException as e:  # noqa: BLE001
        _report(e)
        return 1
    modules = [{"name": n, "path": p} for n, p in sorted(_core.STATE.modules.items())]
    msg: dict[str, Any] = {
        "t": "done",
        "graph": graph,
        "made_from": sorted(made_from | {program}),
        "modules": modules,
    }
    if stubs:
        from . import _stubs

        msg["stubs"] = _stubs.render()
    _xin.send(json.dumps(msg))
    return 0
