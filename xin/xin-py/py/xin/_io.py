"""The extended part of the generator's stdlib: reading data, which comes in as nodes (D-59,
D-67). Every read is awaited. Listings are sorted."""

from __future__ import annotations

import csv
import io
import json
import tomllib
from collections.abc import Callable
from typing import Any

from ._core import Node, Output, Read, XinError, start_read, user_stack


def _node(target: Node | Output) -> None:
    if not isinstance(target, (Node, Output)):  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(
            f"{target!r}: reads take a node: `data = xin.ingest({target!r})` (or xin.reference), "
            "then `await xin.read_text(data)`"
        )


def read_text(target: Node | Output, path: str = "") -> Read[str]:
    """The text of a file: `await xin.read_text(xin.ingest("notes.txt"))`.

    `target` is any node or output, `path` a file inside it (`""`: the output itself, or the one
    file in it). The same as `xin.read`, which says when reads are asked and answered."""
    return _parsed(target, path, "read_text", str)


def read_lines(target: Node | Output, path: str = "") -> Read[list[str]]:
    """The lines of a text file, without the empty ones.

    ```python
    for name in await xin.read_lines(names, "names.txt"):
        sh.build(f"sample/{name}", script=t"…")
    ```

    A line of spaces is empty too. `target` and `path` as for `xin.read_text`."""
    return _parsed(target, path, "read_lines", lambda t: [ln for ln in t.split("\n") if ln.strip()])


def read_tsv(target: Node | Output, path: str = "") -> Read[list[dict[str, str]]]:
    """The rows of a tab-separated file, as dicts keyed by its header line.

    ```python
    for row in await xin.read_tsv(xin.ingest("samples.tsv")):
        align(row["sample"], row["fastq"])
    ```

    `target` and `path` as for `xin.read_text`."""
    return _parsed(target, path, "read_tsv", lambda t: list(csv.DictReader(io.StringIO(t, newline=""), delimiter="\t")))


def read_csv(target: Node | Output, path: str = "") -> Read[list[dict[str, str]]]:
    """The rows of a comma-separated file, as dicts keyed by its header line.

    `target` and `path` as for `xin.read_text`."""
    return _parsed(target, path, "read_csv", lambda t: list(csv.DictReader(io.StringIO(t, newline=""))))


def read_json(target: Node | Output, path: str = "") -> Read[Any]:
    """A JSON file, as Python data.

    `target` and `path` as for `xin.read_text`."""
    return _parsed(target, path, "read_json", json.loads)


def read_toml(target: Node | Output, path: str = "") -> Read[dict[str, Any]]:
    """A TOML file, as a dict.

    `target` and `path` as for `xin.read_text`."""
    return _parsed(target, path, "read_toml", tomllib.loads)


def read_dir(target: Node | Output, path: str = "", suffix: str = "") -> Read[list[str]]:
    """The names in a directory of a node's output, sorted, without hidden ones.

    ```python
    names = await xin.read_dir(xin.reference("data/run7"), suffix=".fq.gz")
    ```

    `target` is any node or output, `path` a directory inside it (`""`: the output itself). With
    `suffix`, only the names ending in it. A changed directory is a changed input: repin
    (reference) or re-ingest."""

    def names(ns: list[str]) -> list[str]:
        return [n for n in ns if n.endswith(suffix) and not n.startswith(".")]

    return _request(target, path, "ls", "read_dir", names)


def _parsed[T](target: Node | Output, path: str, fn: str, parse: Callable[[str], T]) -> Read[T]:
    return _request(target, path, "read", fn, parse)


def _request[T](target: Node | Output, path: str, mode: str, fn: str, post: Callable[[Any], T]) -> Read[T]:
    _node(target)
    what = f"xin.{fn}({target!r}" + (f", {path!r})" if path else ")")
    return start_read(target, path, mode, user_stack(), what, post)
