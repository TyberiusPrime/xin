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
    """The text of a file in a node's output (`path` inside it; `""`: the output itself, or
    the one file in it):
    `await xin.read_text(xin.ingest("notes.txt"))`. Any node, always awaited."""
    return _parsed(target, path, "read_text", str)


def read_tsv(target: Node | Output, path: str = "") -> Read[list[dict[str, str]]]:
    """The rows of a tab-separated file, as dicts keyed by its header line:
    `await xin.read_tsv(xin.ingest("samples.tsv"))`."""
    return _parsed(target, path, "read_tsv", lambda t: list(csv.DictReader(io.StringIO(t, newline=""), delimiter="\t")))


def read_csv(target: Node | Output, path: str = "") -> Read[list[dict[str, str]]]:
    """The rows of a comma-separated file, as dicts keyed by its header line."""
    return _parsed(target, path, "read_csv", lambda t: list(csv.DictReader(io.StringIO(t, newline=""))))


def read_json(target: Node | Output, path: str = "") -> Read[Any]:
    """A JSON file."""
    return _parsed(target, path, "read_json", json.loads)


def read_toml(target: Node | Output, path: str = "") -> Read[dict[str, Any]]:
    """A TOML file."""
    return _parsed(target, path, "read_toml", tomllib.loads)


def ls(target: Node | Output, path: str = "", suffix: str = "") -> Read[list[str]]:
    """The names in a directory of a node's output, sorted, without hidden ones; only those
    ending in `suffix` if given: `await xin.ls(xin.reference("data/run7"), suffix=".fq.gz")`.
    A changed directory is a changed input: repin (reference) or re-ingest."""

    def names(ns: list[str]) -> list[str]:
        return [n for n in ns if n.endswith(suffix) and not n.startswith(".")]

    return _request(target, path, "ls", "ls", names)


def _parsed[T](target: Node | Output, path: str, fn: str, parse: Callable[[str], T]) -> Read[T]:
    return _request(target, path, "read", fn, parse)


def _request[T](target: Node | Output, path: str, mode: str, fn: str, post: Callable[[Any], T]) -> Read[T]:
    _node(target)
    what = f"xin.{fn}({target!r}" + (f", {path!r})" if path else ")")
    return start_read(target, path, mode, user_stack(), what, post)


def lines(text: str) -> list[str]:
    """The non-empty lines of a text, e.g. of `await read(...)`."""
    return [ln for ln in text.split("\n") if ln.strip()]
