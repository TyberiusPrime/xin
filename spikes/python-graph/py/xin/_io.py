"""The extended part of the generator's stdlib: reading the project (D-59). Paths are relative
to the project root. Listings are sorted."""

from __future__ import annotations

import csv
import json
import os
import tomllib
from typing import Any

from . import _core


def _path(p: str) -> str:
    return os.path.normpath(os.path.join(_core.PROJECT, p))


def read_text(path: str) -> str:
    """A text file of the project (relative to its root). Editing it re-runs the program
    under `xin watch`, as for every file read here."""
    with open(_path(path), encoding="utf-8") as f:
        return f.read()


def read_tsv(path: str) -> list[dict[str, str]]:
    """The rows of a tab-separated file, as dicts keyed by its header line."""
    with open(_path(path), encoding="utf-8", newline="") as f:
        return list(csv.DictReader(f, delimiter="\t"))


def read_csv(path: str) -> list[dict[str, str]]:
    """The rows of a comma-separated file, as dicts keyed by its header line."""
    with open(_path(path), encoding="utf-8", newline="") as f:
        return list(csv.DictReader(f))


def read_json(path: str) -> Any:
    """A JSON file of the project."""
    with open(_path(path), encoding="utf-8") as f:
        return json.load(f)


def read_toml(path: str) -> dict[str, Any]:
    """A TOML file of the project."""
    with open(_path(path), "rb") as f:
        return tomllib.load(f)


def ls(path: str = ".", suffix: str = "") -> list[str]:
    """The names in a project directory, sorted, without hidden ones; only those ending in
    `suffix` if given (`ls("data", suffix=".fq.gz")`)."""
    return [n for n in sorted(os.listdir(_path(path))) if n.endswith(suffix) and not n.startswith(".")]


def lines(text: str) -> list[str]:
    """The non-empty lines of a text, e.g. of `await read(...)`."""
    return [ln for ln in text.split("\n") if ln.strip()]
