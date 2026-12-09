"""The extended part of the generator's stdlib: reading data, which comes in as nodes (D-59,
D-67). Every read is awaited. Listings are sorted."""

from __future__ import annotations

import csv
import io
import json
import tomllib
from typing import Any

from ._core import Node, Output, XinError, user_stack


def _node(target: Node | Output) -> None:
    if not isinstance(target, (Node, Output)):  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(
            f"{target!r}: reads take a node (D-67): `data = xin.ingest({target!r})` (or xin.reference), "
            "then `await xin.read_text(data)`"
        )


async def read_text(target: Node | Output, path: str = "") -> str:
    """The text of a file in a node's output (`path` inside it; `""`: the output itself):
    `await xin.read_text(xin.ingest("notes.txt"))`. Any node, always awaited (D-67)."""
    from . import read

    _node(target)
    return await read(target, path)


async def read_tsv(target: Node | Output, path: str = "") -> list[dict[str, str]]:
    """The rows of a tab-separated file, as dicts keyed by its header line:
    `await xin.read_tsv(xin.ingest("samples.tsv"))`."""
    return list(csv.DictReader(io.StringIO(await read_text(target, path), newline=""), delimiter="\t"))


async def read_csv(target: Node | Output, path: str = "") -> list[dict[str, str]]:
    """The rows of a comma-separated file, as dicts keyed by its header line."""
    return list(csv.DictReader(io.StringIO(await read_text(target, path), newline="")))


async def read_json(target: Node | Output, path: str = "") -> Any:
    """A JSON file."""
    return json.loads(await read_text(target, path))


async def read_toml(target: Node | Output, path: str = "") -> dict[str, Any]:
    """A TOML file."""
    return tomllib.loads(await read_text(target, path))


async def ls(target: Node | Output, path: str = "", suffix: str = "") -> list[str]:
    """The names in a directory of a node's output, sorted, without hidden ones; only those
    ending in `suffix` if given: `await xin.ls(xin.reference("data/run7"), suffix=".fq.gz")`.
    A changed directory is a changed input: repin (reference) or re-ingest (D-67)."""
    from . import _request  # pyright: ignore[reportPrivateUsage]

    _node(target)
    names = await _request(target, path, True, user_stack())
    return [n for n in names if n.endswith(suffix) and not n.startswith(".")]


def lines(text: str) -> list[str]:
    """The non-empty lines of a text, e.g. of `await read(...)`."""
    return [ln for ln in text.split("\n") if ln.strip()]
