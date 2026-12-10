"""Code the program loads, served by the parent (D-75): the sandbox has no project files and
no stores, so the program, its `xin.use` files and packages, and the code of nodes all come
over the pipe and are kept here, in memory, by absolute file name."""

from __future__ import annotations

import json
import linecache
import os

import _xin

SOURCES: dict[str, str] = {}
"""Source by absolute file name."""
DIRS: set[str] = set()
"""The directories of loaded packages (and of their subpackages)."""


def add_file(path: str, text: str) -> None:
    SOURCES[path] = text
    # mtime None: `linecache.checkcache` keeps it (there's no file to compare with).
    linecache.cache[path] = (len(text), None, text.splitlines(True), path)


def add_tree(root: str, files: dict[str, str]) -> None:
    DIRS.add(root)
    for rel, text in files.items():
        add_file(os.path.join(root, rel), text)
        d = os.path.dirname(rel)
        while d:
            DIRS.add(os.path.join(root, d))
            d = os.path.dirname(d)


def take(path: str, reply: dict[str, object]) -> str | None:
    """Keep what a reply holds for `path`: `"file"`, `"dir"`, or None if it is missing."""
    if "file" in reply:
        text = reply["file"]
        assert isinstance(text, str)
        add_file(path, text)
        return "file"
    if "package" in reply:
        files = reply["package"]
        assert isinstance(files, dict)
        add_tree(path, files)  # pyright: ignore[reportUnknownArgumentType]
        return "dir"
    return None


class CodeError(Exception):
    pass


def load(path: str) -> str | None:
    """Ask the parent for the project file or package directory at `path` (absolute):
    `"file"`, `"dir"`, or None if there is none."""
    if path in SOURCES:
        return "file"
    if path in DIRS:
        return "dir"
    reply = json.loads(_xin.request(json.dumps({"t": "code", "path": path})))
    if "err" in reply:
        raise CodeError(reply["err"])
    return take(path, reply)


def exists(paths: list[str]) -> list[bool]:
    """Which of these project files exist (for hints only: nothing is loaded)."""
    reply = json.loads(_xin.request(json.dumps({"t": "exists", "paths": paths})))
    return reply["exists"]
