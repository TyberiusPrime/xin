"""Describe a xin project's graph in Python.

The graph program (`xinfile.py`) declares nodes, may change them with `set`, and when it ends the
graph is written to `xin.json`. A node is a job: `ingest` (local data, copied), `reference`
(local data used where it is), `fetch` (a download), `nix` (tools) or `build` (a script run in
the sandbox). Nodes are referred to by their job id.
What a build is for is an export: a named list of jobs, shown by job id.

```python
import xin

sh = xin.with_base(xin.nix("tools/base", flake="github:NixOS/nixpkgs/<rev>", attr="busybox"))
reads = xin.ingest("data/reads.fq")  # the job id is the path
count = sh.build("count", script=t"wc -l < {reads} > n.txt", export=True)
```

**Exports.** Every node can be exported where it is declared (`export=True`, or `export="qc"`) or later:
`samtools.export()`, `plot.out("pdf").export("figures")`, `xin.export("qc", xin.tree["qc/*"])`.
An export can take in another (`xin.export("default", xin.exports["qc"])`), and
`xin.unexport` takes out what was added, a library's exports too. A library's exports can be
sent elsewhere or dropped where it is used: `with xin.under("qc", export="qc"): …`.

**Building.** `xin build` builds the `default` export and what it needs, nothing else, and links its jobs into
`results/` (`results/count`); `xin build qc` builds the export `qc`, into
`results-qc/`. Without a `default` export it builds every job, and `results/` shows
those nothing else uses (but not ingested or referenced data: that is in the project already).

**Declaring twice.** Declaring a job id again with the same arguments returns the same node
(the declaration with other arguments is an error showing the difference), so a library
offers nodes through functions that can be called from anywhere:

```python
def samtools() -> xin.Node:
    return xin.nix("tools/samtools", flake=nixpkgs, attr="samtools")
```

**Ids are labels.** Inside `with xin.under("qc/a")` every job id is below `qc/a`, also a tool's:
`qc/a/tools/samtools`. Nothing is done twice for that: the same recipe is built once, whatever
its ids.

**Reading results.** If `xinfile.py` defines `async def main()`, it is run too; there, `await xin.read(...)` reads a
built output and the graph can depend on what it contains.

**Project settings**, such as other stores and one nixpkgs for all, are in `xin.project`; types for annotations in `xin.types`.
"""

from __future__ import annotations

import json
import os
import re
import sys
from collections.abc import Callable, Mapping, Sequence
from string.templatelib import Template
from typing import TYPE_CHECKING, Any, Literal, NoReturn, Unpack, overload

if TYPE_CHECKING:
    import asyncio

    # Not at run time: a name here would be one of `xin` (D-179).
    from .types import Base, Code, Export, Here, Read, Secret, Store, SubPath

import _xin

from . import _code, _core, _nix
from . import project as project
from . import types as types
from ._core import (
    STATE,
    Builder,
    BuildFields,
    ImpureFields,
    NetbuildFields,
    Node,
    Output,
    XinError,
    export,
    exports,
    node,
    tree,
    under,
    unexport,
    user_stack,
    where,
)
from ._io import read_csv, read_dir, read_json, read_lines, read_text, read_toml, read_tsv
from ._nest import nest
from ._nix import Flake
from ._write import build_text, pick_file, symlink_join

__all__ = [
    "Builder",
    "Flake",
    "Node",
    "Output",
    "XinError",
    "build",
    "build_text",
    "export",
    "exports",
    "fetch",
    "flake",
    "here",
    "impure",
    "ingest",
    "literal",
    "nest",
    "netbuild",
    "nix",
    "node",
    "pick_file",
    "read",
    "read_csv",
    "read_dir",
    "read_json",
    "read_lines",
    "read_text",
    "read_toml",
    "read_tsv",
    "reference",
    "secret",
    "symlink_join",
    "tree",
    "under",
    "unexport",
    "use",
    "with_base",
]


_ID_SEGMENT = re.compile(r"[A-Za-z0-9._+-]+")


def flake(name: str, url: str, *, override_inputs: Mapping[str, str | Flake] | None = None) -> Flake:
    """A named, pinned flake, to take packages from.

    ```python
    nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<rev>")
    python = nixpkgs.pkg("python3")                    # the job nixpkgs/python3
    base = nixpkgs.expr("tools/base", "pkgs: pkgs.buildEnv { … }")
    unfree = nixpkgs.with_(under="unfree", allow_unfree=True)
    ```

    `name` isn't a job id but the key `xin.project.follow` matches: one word. A library pins its own flake
    and works on its own; the project can make every flake of a name one with `xin.project.follow`. One name
    with several pins (and no `follow`) is a warning. `url` is any flake reference; a branch is
    resolved on first use and kept in `xin.lock`.

    `override_inputs` replaces the flake's own inputs, those its `flake.lock` pins, as Nix's
    `--override-input` does: input path → a flake url, or a flake declared here (its url, after
    `xin.project.follow`):

    ```python
    labtools = xin.flake("labtools", "github:ourlab/tools/<rev>",
                         override_inputs={"nixpkgs": nixpkgs})
    ```

    `labtools`' packages are then built from this nixpkgs, and so is every input of it that
    `follows` its nixpkgs. An input path is the input's name in the flake's `flake.nix`, or a
    path into an input's own inputs (`"utils/nixpkgs"`). The overrides are part of the pin:
    the same flake with other overrides is another pin, with its own packages. In an `expr`, `f` is
    the flake with its inputs replaced (`f.inputs.nixpkgs` too)."""
    return STATE.flake(name, url, user_stack(), override_inputs)


def nix(
    id: str,
    *,
    flake: str | Flake | None = None,
    attr: str | None = None,
    expr: str | Template | None = None,
    inputs: Mapping[str, Node | Output] | None = None,
    export: Export = False,
) -> Node:
    """Tools from Nix: one store path, pinned in `xin.lock` on first use.

    ```python
    samtools = xin.nix("tools/samtools", flake=nixpkgs, attr="samtools")
    py = xin.nix("tools/py", flake=nixpkgs,
                 expr="pkgs: pkgs.python3.withPackages (ps: [ ps.pandas ])")
    ```

    Use the node as a job's `base`, in its `path=[...]`, or in a script (`{samtools}/bin/samtools`).
    `nixpkgs.pkg("samtools")` (`Flake.pkg`) is shorter for a package.

    **From a flake**: `flake` is a named flake (`xin.flake`, which the project can `xin.project.follow`), or
    any flake reference (`github:NixOS/nixpkgs/<rev>`, `./tools/x`). `attr` picks a package, `expr`
    applies a function to the package set instead; without either, the flake's default package. The
    package set is the flake's own `legacyPackages.<system>` (or `packages.<system>`), so it is
    nixpkgs only when the flake is nixpkgs. In `expr`, `f` is the whole flake, for its other
    outputs: `"_: f.lib.mkTool { … }"`.

    **Python values in `expr`**: in a t-string, each `{value}` becomes a Nix value (None, bools,
    numbers, strings, and lists and dicts of them); Nix's own braces are doubled:

    ```python
    xin.nix("r", flake=nixr, expr=t"_: f.R_by_date {{ date = {date}; r_pkg_names = {names}; }}")
    ```

    A t-string among the values is Nix code, put in as written (in parentheses), its own values
    again Nix values: `{"src": t"builtins.fetchurl {{ url = {url}; sha256 = {sha}; }}"}`.

    **Sources xin fetched**: `inputs` are in scope in `expr` as `inputs.<name>`, next to `f` and the
    package set:

    ```python
    xin.nix("tool", flake=f, expr="pkgs: f.buildTool { src = inputs.src; }",
            inputs={"src": xin.fetch("src/tool", git="…", rev="…")})
    ```

    **Without `flake`**, `expr` is a plain Nix function of an attribute set: `inputs` by name (a lock
    file a netbuild made, nixpkgs as a `fetch`, another nix node), and `system`:

    ```python
    xin.nix("tools/env", expr="{ nixpkgs, ws, system }: …", inputs={"nixpkgs": np, "ws": lock})
    ```

    It is evaluated in Nix's pure mode, so everything it reads comes from its inputs (or from a
    `builtins.fetchTree` with a `narHash`); each input is a source path in the Nix store.
    """
    if isinstance(flake, _nix.Packages):
        raise XinError(f"xin.nix({id!r}, flake=…): that's a package set; use its own .pkg(attr) or .expr(id, expr)")
    if isinstance(expr, Template):
        expr = _nix.render_nix(expr)
    if flake is None and expr is None:
        raise XinError(f"xin.nix({id!r}): give flake= (with attr= or expr=), or expr= over inputs=")
    conv = _core.convert_fields({"inputs": inputs}, f"{id}: ") if inputs is not None else {}
    return _core.export_as(STATE.declare(id, "nix", {"flake": flake, "attr": attr, "expr": expr, **conv}, user_stack()), export)


def literal(
    id: str,
    text: str | Template | Mapping[str, str | Template],
    *,
    filename: str | None = None,
    executable: bool | Sequence[str] = False,
    export: Export = False,
) -> Node:
    """Small files written from text in the program: a config, a sample sheet, a `pyproject.toml`.

    Nothing runs; the text is stored in the graph itself, so this is for small files.

    The output is always a directory, with one file or several in it. A store object is named
    by its hash, so a file on its own would lose its name.

    **One file**: pass its `text`. The file is named after the job id's last segment:

    ```python
    pyproject = xin.literal("pyproject.toml", text)  # pyproject.toml
    sheet = xin.literal("qc/sheet", text, filename="sample sheet.csv")  # sample sheet.csv
    ```

    `filename=` names it otherwise: for a name that can't be a job id segment (spaces, `@`),
    or to choose the id freely.

    **Several files**: pass a dict from path to text. The paths are relative and `/`-separated;
    directories are created as needed:

    ```python
    spec = xin.literal("py/spec", {
        "pyproject.toml": pyproject_text,
        "src/env/__init__.py": "",
    })
    ```

    **The text**: a plain `str` is written as it is. A t-string is treated like a script's:
    values are inserted as text (format spec and conversion as in an f-string), and common
    indentation is stripped. A node in it is an error: a literal runs nothing, so a node has
    no path to write. `xin.build_text` takes the same arguments and writes the text in a job,
    where a node's path is known.

    `executable`: `True` (one file only), or the list of paths that get the executable bit.

    **Using it**: what a literal stands for depends on where it is used.

    - A literal with **one** file is that file: `cp {pyproject} .` copies `pyproject.toml`,
      and `await xin.read_toml(pyproject)` reads it. The same in a list or dict of nodes, in
      `args=` and `inputs=` (`"$in_cfg"`), and in a Nix expression (`"${inputs.cfg}"`).
    - A literal with **several** files is the directory: `{spec}` is the directory, and
      `{spec.path("src/env/__init__.py")}` a file in it.
    - `base=` and `path=` take a directory, so there it is always that; so is an export.
    """
    stack = user_stack()
    if isinstance(text, Mapping):
        if filename is not None:
            raise XinError(f"xin.literal({id!r}, {{…}}): filename= is for one file; a dict names its files\n{where(stack, 'declared')}")
        files: Mapping[str, str | Template] = text
    else:
        if filename is None:
            last = id.rstrip("/").rsplit("/", 1)[-1]
            if not _ID_SEGMENT.fullmatch(last) or last in (".", ".."):
                raise XinError(
                    f"xin.literal({id!r}, …): the file is named after the job id, and {last!r} can't be one "
                    f"(job ids are /-separated segments of [A-Za-z0-9._+-]); name the file separately: "
                    f"xin.literal(\"spec\", text, filename={last!r})\n{where(stack, 'declared')}"
                )
            filename = last
        files = {filename: text}
    out: dict[str, str] = {}
    for path, t in files.items():
        if isinstance(t, Template):
            out[path] = _core.render_text(t, f"{id}: {path}")
        elif isinstance(t, str):  # pyright: ignore[reportUnnecessaryIsInstance]
            out[path] = t
        else:
            raise XinError(f"{id}: {path}: the text is a str or a t-string, not {type(t).__name__}\n{where(stack, 'declared')}")
    fields: dict[str, object] = {"files": out}
    if executable is True:
        if len(out) != 1:
            raise XinError(f"{id}: executable=True is for one file; name the paths\n{where(stack, 'declared')}")
        fields["executable"] = list(out)
    elif isinstance(executable, str):
        raise XinError(f"{id}: executable= is True or a list of paths\n{where(stack, 'declared')}")
    elif executable:
        fields["executable"] = sorted(executable)
    return _core.export_as(STATE.declare(id, "literal", fields, stack), export)


def _file_name(name: object) -> bool:
    return isinstance(name, str) and name not in ("", ".", "..") and "/" not in name and "\0" not in name


def _data(
    kind: str, id: str | os.PathLike[str], path: str | os.PathLike[str] | None, export: Export, name: str | None
) -> Node | Output | SubPath:
    if name is not None and not _file_name(name):
        raise XinError(f"xin.{kind}: name={name!r} is not a file name (one path segment)\n{where(user_stack(), 'declared')}")
    if isinstance(h := id if path is None else path, _core.Here) and h.at is not None:
        # D-162: the data is in the output the code came from, which pins it: no node of its own.
        if path is not None and not isinstance(id, str):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"xin.{kind}: the job id is a str, not {type(id).__name__}\n{where(user_stack(), 'declared')}")
        if name is not None:
            raise XinError(
                f"xin.{kind}({h!r}, name={name!r}): the path is in {h.at!r}, which the code came from, "
                f"and keeps its name there\n{where(user_stack(), 'declared')}"
            )
        if export is not False:
            raise XinError(
                f"xin.{kind}({h!r}): the path is in {h.at!r}, which the code came from: "
                f"export that node, not a path in it\n{where(user_stack(), 'declared')}"
            )
        return _core.SubPath(h.at, h.sub) if h.sub else h.at
    return _core.export_as(_project_data(kind, id, path, name), export)


def _project_data(kind: str, id: str | os.PathLike[str], path: str | os.PathLike[str] | None, name: str | None) -> Node:
    if path is not None:
        if not isinstance(id, str):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(
                f"xin.{kind}: the job id is a str, not {type(id).__name__}: "
                f"xin.{kind}(\"raw/x\", {os.fspath(path)!r})\n{where(user_stack(), 'declared')}"
            )
        path = os.fspath(path)
        stack = user_stack()
        file = _there(kind, f"{id!r}, {path!r}", path, stack)
        return STATE.declare(id, kind, _source(kind, path, file, name, stack), stack)
    # One argument: the path, which is also the job id.
    path = os.fspath(id)
    parts = [p for p in path.split("/") if p not in ("", ".")]
    if path.startswith("/") or ".." in parts or not parts or not all(_ID_SEGMENT.fullmatch(p) for p in parts):
        raise XinError(
            f"{path!r} can't be its own job id (only a relative path inside the project, of "
            f"[A-Za-z0-9._+-] segments, can); name it: xin.{kind}(\"raw/x\", {path!r})"
        )
    path = "/".join(parts)
    stack = user_stack()
    file = _there(kind, repr(os.fspath(id)), path, stack)
    return STATE.declare(path, kind, _source(kind, path, file, name, stack), stack)


def _source(kind: str, path: str, file: bool, name: str | None, stack: _core.Stack) -> dict[str, object]:
    """The fields of an ingest or reference. A file is stored under its name as the path is
    written (a link `tool.py -> v3.py` is `tool.py`), or under `name` (D-181)."""
    if file:
        name = name or os.path.basename(path.rstrip("/"))
    elif name is not None:
        raise XinError(f"xin.{kind}({path!r}, name={name!r}): {path} is a directory: only a file takes a name\n{where(stack, 'declared')}")
    return {"path": path, "name": name}


def _there(kind: str, args: str, path: str, stack: _core.Stack) -> bool:
    """Fail where the data is declared if it isn't there (D-137; the build looks again).
    Whether it is a file."""
    reply = json.loads(_xin.request(json.dumps({"t": "source", "path": path})))
    if "err" in reply:
        raise XinError(f"xin.{kind}({args}): {reply['err']}\n{where(stack, 'declared')}")
    return reply.get("file") is True


@overload
def ingest(id: Here, path: None = None, *, export: Export = False, name: str | None = None) -> Node | Output | SubPath: ...  # pyright: ignore[reportOverlappingOverload]
@overload
def ingest(id: str, path: Here, *, export: Export = False, name: str | None = None) -> Node | Output | SubPath: ...  # pyright: ignore[reportOverlappingOverload]
@overload
def ingest(
    id: str | os.PathLike[str], path: str | os.PathLike[str] | None = None, *, export: Export = False, name: str | None = None
) -> Node: ...
def ingest(
    id: str | os.PathLike[str],
    path: str | os.PathLike[str] | None = None,
    *,
    export: Export = False,
    name: str | None = None,
) -> Node | Output | SubPath:
    """A file or directory of the project, copied into the store.

    ```python
    reads = xin.ingest("data/a.fq")                       # the path is also the job id
    hg38 = xin.ingest("ref/hg38", "/data/hg38.fa")        # an absolute path needs an id
    adapters = xin.ingest(xin.here("adapters.fa"))        # next to this .py file
    ```

    Its identity is its content: editing the data rebuilds what uses it. `path` is relative to the
    project's root, or absolute, and may be a `pathlib.Path` (any `os.PathLike`). With one argument
    the path is also the job id; an absolute path, or one leaving the project,
    needs an id of its own.

    **A file keeps its name in jobs**: they see it as `…/tool.py`, alone in its directory
    (`{tool}`, `inputs=`, `args=`, `script=`), so `PYTHONPATH=$(dirname {tool})` imports it as
    `tool`. In the store it is a directory holding that one file. A Nix expression gets just the
    file. `name="tool.py"` gives it another name (only for a file: one path segment).

    **In a library**, `xin.ingest(xin.here("adapters.fa"))` is this node in a project file, but in
    code from a node (`xin.use(<node>)`) it is the path in that node's output
    (`node / "adapters.fa"`), which needs no node of its own; any id given is then not used.

    The path must exist when the node is declared (`xin watch` runs the program again once it
    does); the build looks again."""
    return _data("ingest", id, path, export, name)


@overload
def reference(id: Here, path: None = None, *, export: Export = False, name: str | None = None) -> Node | Output | SubPath: ...  # pyright: ignore[reportOverlappingOverload]
@overload
def reference(id: str, path: Here, *, export: Export = False, name: str | None = None) -> Node | Output | SubPath: ...  # pyright: ignore[reportOverlappingOverload]
@overload
def reference(
    id: str | os.PathLike[str], path: str | os.PathLike[str] | None = None, *, export: Export = False, name: str | None = None
) -> Node: ...
def reference(
    id: str | os.PathLike[str],
    path: str | os.PathLike[str] | None = None,
    *,
    export: Export = False,
    name: str | None = None,
) -> Node | Output | SubPath:
    """A file or directory used where it is, not copied: for data too big to copy.

    ```python
    run7 = xin.reference("data/run7")
    ```

    Its content is pinned in `xin.lock` on first use; when the data changes, the node fails until
    `xin lock update <id>` accepts the new content.

    `path`, the id that may be left out, `name=` and `xin.here` are as for `xin.ingest`, and the path
    must exist when the node is declared."""
    return _data("reference", id, path, export, name)


def here(sub: str = "") -> Here:
    """A path next to the file this is written in, for a library to find its own files.

    ```python
    adapters = xin.ingest(xin.here("adapters.fa"))
    ```

    `sub` is relative to the file's directory, not to the project's root. In a project file
    (`lib/qc.py`) the result is the project's path, `lib/adapters.fa`, which every path argument takes
    (`xin.ingest`, `xin.reference`, `xin.use`; `os.fspath` gives it). In code from a node
    (`xin.use(xin.fetch(...))`), it is a path in that node's output, which only `xin.ingest` and
    `xin.reference` take: they give `node / "adapters.fa"`, for scripts. So the library reads the same
    in both places. `xin.here()` is the file's directory; `xin.here("data") / "a.fq"` goes further
    down.

    It is a path, not a node: in a script, `args`, `env` or a literal's text it is an error
    (the job wouldn't see the file); hand the job `xin.ingest(xin.here(...))`."""
    return _core.here_of(sys._getframe(1).f_code.co_filename, sub)  # pyright: ignore[reportPrivateUsage]


def _url_name(url: str, decompress: bool) -> str | None:
    """The name of the file at `url` (D-182): its path's last segment, decoded; decompressed, without
    the compression's suffix. `None` if it has none."""
    from urllib.parse import unquote

    path = re.split(r"[?#]", url, maxsplit=1)[0].partition("://")[2]
    raw = path.partition("/")[2].rsplit("/", 1)[-1]
    try:
        name = unquote(raw, errors="strict")
    except UnicodeDecodeError:
        name = raw
    if not name.isprintable() or not _file_name(name):
        name = raw
    if decompress:
        stem, dot, ext = name.rpartition(".")
        if stem and dot:
            tar = {"tgz", "tbz", "tbz2", "txz", "tzst"}
            packed = {"gz", "bgz", "bgzf", "bz2", "xz", "zst", "zstd"}
            name = f"{stem}.tar" if ext.lower() in tar else stem if ext.lower() in packed else name
    return name if _file_name(name) else None


def fetch(
    id: str,
    *,
    url: str | Sequence[str] | None = None,
    git: str | None = None,
    sha256: str | None = None,
    unpack: Literal["none", "tar", "zip", "decompress"] | None = None,
    strip: int | None = None,
    name: str | None = None,
    rev: str | None = None,
    submodules: bool | None = None,
    user_agent: str | None = None,
    headers: Mapping[str, str] | None = None,
    ephemeral: bool | None = None,
    store: str | Store | None = None,
    export: Export = False,
) -> Node:
    """A download, done by xin outside the sandbox (jobs have no network).

    ```python
    genome = xin.fetch("genome", url="https://example.org/hg38.fa.gz", unpack="decompress")
    tool = xin.fetch("tool", url="https://example.org/tool-1.2.tar.gz", unpack="tar", strip=1)
    lib = xin.fetch("lib", git="https://github.com/TyberiusPrime/xin", rev="<commit>")
    ```

    Give either `url` or `git`. Without `sha256` or a commit, the first download is pinned in
    `xin.lock`, and later downloads must match it.

    **From git**: `rev` is a branch, tag or commit; `submodules=True` fetches the submodules too.

    **From a url**, `unpack` says what becomes the output:
    - `"none"` (the default): the downloaded file, as it is.
    - `"tar"`: a directory, the file unpacked as a tar archive, compressed or not (gzip, bzip2,
      xz, zstd: whatever the host's `tar` reads).
    - `"zip"`: a directory, the file unpacked as a zip archive (by xin itself: files,
      directories, symlinks and the executable bit).
    - `"decompress"`: a file, the download decompressed (by xin itself): gzip (bgzip and
      concatenated members included), bzip2, xz or zstd, told apart by the file's first bytes.
      For `genome.fa.gz` when only `genome.fa` is wanted; no job, and the `.gz` isn't kept.
      Recompressing (to bgzip, say) is a job's work.

    **A file keeps its name in jobs**, as an ingested one does: they see `…/hg38.fa.gz`, alone in its
    directory. It is the last part of the (first) URL's path, without a `?query`; with
    `"decompress"` also without the compression's suffix (`hg38.fa`), and the job id's last segment if
    the URL has none. `name="hg38.fa"` gives it another name (one path segment; not for archives and
    git), which downloads nothing again while the file is in the store. In the store it is a directory
    holding that one file; a Nix expression gets just the file.

    `strip` (only with `"tar"` or `"zip"`) drops that many leading path components, as
    `tar --strip-components` does: `strip=1` for the usual `tool-1.2/` top directory of a
    release archive. `sha256` is that of the downloaded file, not of what it unpacks to.

    **Mirrors**: `url` may be a list of places of the same file, tried in order until one downloads:
    `[".../contrib/x_1.0.tar.gz", ".../contrib/Archive/x/x_1.0.tar.gz"]`. The pin holds for
    all of them.

    **Servers that turn xin away**: `user_agent` replaces `xin/<version>` and `headers` adds
    request headers: `headers={"Referer": "https://example.org/"}`. They don't change the pin.
    They are in the graph and the job log: no secrets. `xin.project.configure_fetch` spaces the downloads.

    **Where it is kept**: `store` is which of the project's stores the download goes to
    (`xin.project.store`; default: the project store, or the one declared with `default=True`). Content found
    elsewhere stays where it is; `xin store locations` moves it. `ephemeral=True` is for a download
    too big to keep (a large archive only unpacked by a job): the build removes it once every job that
    uses it has succeeded (`xin store gc` collects it otherwise), unless a result view links it, and
    downloads it again (checked against its pin) only when a job that uses it has to run. Changing it
    never downloads again; `node.set(ephemeral=True)` sets it later.
    """
    if git is None and url and unpack in (None, "none", "decompress"):
        if name is None:
            name = _url_name(url if isinstance(url, str) else url[0], unpack == "decompress") or id.rstrip("/").rsplit("/", 1)[-1]
        elif not _file_name(name):
            raise XinError(f"xin.fetch({id!r}): name={name!r} is not a file name (one path segment)\n{where(user_stack(), 'declared')}")
    elif name is not None:
        raise XinError(
            f"xin.fetch({id!r}, name={name!r}): only a file takes a name (`url`, with unpack \"none\" or \"decompress\")\n"
            f"{where(user_stack(), 'declared')}"
        )
    f = {"url": url if url is None or isinstance(url, str) else list(url), "git": git, "sha256": sha256, "unpack": unpack, "strip": strip, "name": name, "rev": rev, "submodules": submodules, "user_agent": user_agent, "headers": None if headers is None else dict(headers), "ephemeral": ephemeral, "store": store}
    return _core.export_as(STATE.declare(id, "fetch", f, user_stack()), export)


def build(id: str, *, export: Export = False, **fields: Unpack[BuildFields]) -> Node:
    """A job: a script run in the sandbox, with its inputs read-only and no network.

    ```python
    sh = xin.with_base(base)  # once: every job needs a base
    sh.build("count", script=t"wc -l < {reads} > n.txt", export=True)
    sh.build("align", script=t"bwa mem {genome} {reads} > a.sam", path=bwa, cpus=8, memory="32G")
    ```

    **The script** is a t-string (`t"…"`, or `rt'''…'''` so backslashes stay), run with
    `/bin/sh -e -o pipefail` in the job's first output directory. Indentation is stripped. In it,
    - `{node}`, `{node.out("x")}`, `{node / "a.txt"}`, or a list or dict of them, is an input: inserted as
      `$in_<name>`, its path (a list: the paths separated by spaces; `{d:labels}`: a dict's keys);
    - `{value:env}` is passed through the environment: inserted as `"$p_<name>"`;
    - `{value}` is inserted as text;
    - awk's braces are written `{{ }}`.

    A plain string is used as written: nothing substituted, indentation kept (inputs then come
    in through `inputs=`, as `$in_<name>`).

    **A script file** is a node, `script=xin.ingest("scripts/prep.sh")`, run as
    `/bin/sh -e -o pipefail <file> "$@"`. Nothing is substituted in it: it gets its inputs through
    `args` or `inputs`.

    **Other languages**: `python.builder("bin/python3").build(…)`, see `Builder`.

    **Many jobs from one script**: pass what differs as `{value:env}` or `args=`, not as text in
    the script. A script longer than 1 KiB (as rendered) is kept once, as a literal node
    (`xin-scripts/<hash>`), and jobs whose scripts are the same text share it.
    """
    _core.check_kwargs("build", fields, BuildFields.__optional_keys__)
    return _build(id, {k: v for k, v in fields.items() if v is not None}, export, None)


def secret(name: str) -> Secret:
    """A secret a netbuild reads, by name: a token or a password.

    ```python
    token = xin.secret("globus")
    xin.netbuild("raw/run42", script=t"fetch --token-file {token} …")
    ```

    For what must not be in the program, the graph, the store or the logs. In a netbuild's script,
    `{token}` is the path of a read-only file holding the value, `/run/secrets/globus` (after the
    secret's `name`), and the job gets the secret; a netbuild that doesn't write it into its script
    names it in `secrets=`. Only netbuilds take secrets: they are identified by their output, so a
    token that gives other data fails against the pin instead of passing unnoticed.

    The value comes from your configuration when the job runs, never before (a result found in
    a store needs none). `~/.config/xin/secrets.toml`, or the file `$XIN_SECRETS_FILE` names,
    says where from (mode 0600, yours):

    ```toml
    [globus]
    command = ["pass", "show", "globus/token"]   # or value = "…", env = "GLOBUS_TOKEN", file = "~/.globus-token"
    ```

    The job's logs show it as `[secret globus]`; an output that holds it fails the job.
    """
    return _core.Secret(name)


def netbuild(id: str, *, export: Export = False, **fields: Unpack[NetbuildFields]) -> Node:
    """A job with network: for what xin's fetchers can't download, such as other version control
    systems or a resolution that looks things up.

    ```python
    lock = sh.netbuild("lock", script=t"uv lock --exclude-newer {date}", path=uv)
    ```

    It takes the options of `xin.build`, except `outputs`: it has one output, `out`. It runs in
    the sandbox, with the host's network, DNS, CA certificates and proxy variables.

    **Pinned by its output**, not by its recipe: the first run pins the output in `xin.lock` (for
    this recipe), and later builds use the pinned result without running it. Changing the recipe
    (a new date) resolves again; the same answer rebuilds nothing downstream. A run whose output
    differs from the pin fails; `xin lock update <id>` accepts the new one. An `ephemeral` one made
    again is checked against its pin.
    """
    _core.check_kwargs("netbuild", fields, NetbuildFields.__optional_keys__)
    return _build(id, {k: v for k, v in fields.items() if v is not None}, export, None, kind="netbuild")


def impure(id: str, *, export: Export = False, **fields: Unpack[ImpureFields]) -> Node:
    """A job that needs something of the machine it runs on, such as a GPU: it runs only where you name
    it.

    ```python
    hits = sh.impure(
        "gpu/hits",
        script=t"search --gpu {db} {reads} > hits.tsv",
        path=search,
        host_paths=["/dev/nvidia*", "/run/opengl-driver"],
    )
    sh.build("table", script=t"summarise {hits}/hits.tsv > table.tsv", export=True)
    ```

    **It gets what it declares, and nothing else.** Its sandbox is a build's, with these holes:
    `host_paths`, `host_env` and `network`.

    **A build runs it only if the command line says so**: `xin run gpu/hits`, or `xin build --run
    gpu/hits`. Otherwise, without a result, it is `waiting`, what needs it is `held`, and the
    rest is built; nothing failed, and `xin build` ends with exit code 3. `xin job impure` shows what
    each of these jobs would get. A result made elsewhere (on a cluster, by an instrument) comes in with
    `xin lock adopt gpu/hits <dir>`.

    **The result is for exactly these inputs, this script and these tools**, and is pinned in `xin.lock`.
    If one of them changes, the job waits for another run; if the change is undone, the old result is used
    again. The same run may give another result next time: nothing checks that.

    The program can't read its output, nor that of a job that uses it (`await xin.read…`).

    It takes the options of `xin.build`, except `outputs` (it has one output, `out`), `store`,
    `ephemeral`, `trace` and `watch`.
    """
    _core.check_kwargs("impure", fields, ImpureFields.__optional_keys__)
    return _build(id, {k: v for k, v in fields.items() if v is not None}, export, None, kind="impure")


def _build(
    id: str, fields: dict[str, object], export: Export, builder: Builder | None, kind: str = "build"
) -> Node:
    n = _core.build_node(id, fields, user_stack(), builder, kind)
    return _core.export_as(n, export)


def with_base(base: Base) -> Builder:
    """A builder for shell scripts with `base` bound.

    ```python
    sh = xin.with_base(base)
    sh.build("count", script=t"…")  # xin.build("count", base=base, script=t"…")
    py = sh.builder(python, "bin/python3")  # an interpreter, with the same base
    ```

    Bind it once per library or project this way: there is no project-wide default. For a library's
    jobs it is the default: whoever uses the library may give another, `with xin.under(…, base=other)`.
    A library whose jobs have no base at all (`xin.build`) needs one from there.

    `base` may be a function that makes it: `xin.with_base(base)` after `def base(): return nixpkgs.expr(…)`.
    It is called where a job is declared. A library needs it so, for a module declares nothing
    while it is imported.
    """
    if not callable(base):
        _core._ref(base)  # pyright: ignore[reportPrivateUsage]  # a reference, checked now
    return Builder(None, None, base)


# ---------------------------------------------------------------- data IFD


def read(target: Node | Output, path: str = "") -> Read[str]:
    """The text of the file `path` in a node's output.

    ```python
    async def main():
        a, b = xin.read(x, "n.txt"), xin.read(y, "n.txt")  # asked together
        total = int(await a) + int(await b)
    ```

    `target` is any node or output: an ingested sample sheet as well as a build's. `path=""` is the output itself,
    if it is a file, or the one file in it, if it is a directory holding just that.

    The read is asked when it is made; all reads made before the program waits are sent together, and
    each is answered when its job is done. One that needs no build waits for nothing. A read never
    awaited is reported. After a read, the node and what it depends on can't have their recipe
    changed: the graph would no longer match what was read.
    """
    return _read(target, path, "read", "xin.read", str)


def _read[T](target: Node | Output, path: str, mode: str, fn: str, post: Callable[[Any], T]) -> Read[T]:
    what = f"{fn}({target!r}" + (f", {path!r})" if path else ")")
    return _core.start_read(target, path, mode, user_stack(), what, post)


type _Request = tuple[str, str, str, str, asyncio.Future[Any]]


def _graph_to_read(jobs: list[str]) -> dict[str, Any]:
    """The graph of `jobs`, whose outputs the program reads or imports. None may come from an impure
    job (D-197): the program would stop until someone ran that, with no graph to show for it."""
    graph = STATE.graph(jobs)
    for id, n in graph["nodes"].items():
        if n["kind"] == "impure":
            of = "its output" if id in jobs else f"what {', '.join(jobs)} makes from its output"
            raise XinError(
                f"{id} is an impure job: the program can't read {of}, as no build runs the job. "
                f"Read it in a job's script\n{STATE.nodes[id].declared()}"
            )
    return graph


def _graph_for(reqs: list[_Request]) -> tuple[dict[str, Any], list[_Request], bool]:
    """The graph the reads `reqs` need, those of them it has, and whether it refuses any: a job
    that can't be built (without a base, say) or read is its read's error. Raised in the event loop's
    callback, it would only be logged, and the read never answered."""
    try:
        return _graph_to_read(sorted({r[0] for r in reqs})), reqs, False
    except XinError:
        pass
    good: list[_Request] = []
    for r in reqs:
        try:
            _graph_to_read([r[0]])
            good.append(r)
        except XinError as e:
            if not r[4].done():
                r[4].set_exception(e)
    return STATE.graph(sorted({r[0] for r in good})), good, True


def _check(loop: asyncio.AbstractEventLoop) -> None:
    # Only once nothing else can run (`_ready` is private): every task waits. Send the reads
    # asked since the last time, then ask for answers: xin replies with those it has, or when
    # the next job is done (D-139); the tasks they wake run, and this comes again.
    if loop._ready:  # type: ignore[attr-defined]  # pyright: ignore
        loop.call_soon(_check, loop)
        return
    STATE.flush_scheduled = False
    if STATE.pending:
        reqs, STATE.pending = STATE.pending, []
        graph, reqs, refused = _graph_for(reqs)
        sent: list[dict[str, Any]] = []
        for j, o, p, m, fut in reqs:
            STATE.read_ids += 1
            STATE.waiting[STATE.read_ids] = fut
            sent.append({"id": STATE.read_ids, "job": j, "output": o, "path": p, "ls": m == "ls", "real": m == "real"})
        if sent:
            _xin.send(json.dumps({"t": "read", "graph": graph, "reqs": sent}))
        if refused:  # their tasks run first
            STATE.flush_scheduled = True
            loop.call_soon(_check, loop)
            return
    # The program is done (`main` returned, `_stopping` is private too): what is still asked
    # is for reads never awaited, reported as such.
    if not STATE.waiting or loop._stopping:  # type: ignore[attr-defined]  # pyright: ignore
        return
    for a in json.loads(_xin.request('{"t":"wait"}'))["answers"]:
        fut = STATE.waiting.pop(a["id"])
        if fut.done():
            continue
        if "ok" in a:
            fut.set_result(a["ok"])
        else:
            fut.set_exception(XinError(a["err"]))
    if STATE.waiting:
        STATE.flush_scheduled = True
        loop.call_soon(_check, loop)


# ---------------------------------------------------------------- code


def use(source: str | os.PathLike[str] | Node | Output, *, name: str | None = None) -> Code:
    """Make Python code importable, then `import` it as usual.

    ```python
    xin.use("lib/qc.py")
    import qc
    ```

    `source` is a `.py` file or a package directory of the project, or a node (or output) whose
    output is one; a node is built first. Code from outside the project comes in through a
    symlink in the project (snapshots keep it, and `xin snapshot clone` restores it), or as a
    pinned node: `xin.use(xin.fetch("kit", git=..., rev=...))`.

    The module's name is the file's (or the job's last segment), unless `name` is given. Editors find
    these modules through `.xin/py/`.

    A module offers functions. Only `xinfile.py` declares jobs at its top level: in a module, jobs,
    `set`, `replace`, `clone` and `export` outside a function are an error, because they would run
    once, wherever the module is used, out of reach of `under`. Flakes (`xin.flake`) are no jobs,
    and `xin.use(xin.fetch(…))` is allowed, to load another library.
    """
    stack = user_stack()
    if isinstance(source, _core.Here) and source.at is not None:
        return _use_here(source, name, stack)
    if isinstance(source, os.PathLike):
        source = os.fspath(source)  # a project file (`xin.here("qc.py")`, D-162) or a `Path`
    if isinstance(source, str):
        loc = os.path.normpath(os.path.join(_core.PROJECT, source))
        if os.path.commonpath([loc, _core.PROJECT]) != _core.PROJECT:
            # D-75: a snapshot keeps the project's code (`sources`), and `xin snapshot clone`
            # restores only that. A link into the project is the project's code.
            link = os.path.basename(loc)
            raise XinError(
                f"xin.use: {source!r} is outside the project ({loc}): snapshots keep only the project's code.\n"
                f"  Link it into the project (`ln -s {source.rstrip('/')} {link}`, then xin.use({json.dumps(link)})),\n"
                f"  or use a pinned node, e.g. xin.use(xin.fetch({json.dumps(link.removesuffix('.py'))}, git=..., rev=...))\n"
                f"{where(stack, 'used')}"
            )
        try:
            kind = _code.load(loc)  # served by the parent (D-75)
        except _code.CodeError as e:
            raise XinError(f"xin.use: {source!r}: {e}\n{where(stack, 'used')}") from None
        if kind is None:
            raise XinError(f"xin.use: {source!r} doesn't exist\n{where(stack, 'used')}")
        nm = name or os.path.basename(loc).removesuffix(".py")
        code = _core.Code(nm, source)
    else:
        job, out = _core.job_output(source)
        ids = STATE.freeze(job, stack)
        try:
            g = _graph_to_read([job])
        except XinError as e:
            raise XinError(f"{e}\n{where(stack, 'used')}") from None
        if STATE.importing:  # D-202: what it takes to load a library may be declared by one
            STATE.importing[-1].code.update(ids)
        reply = json.loads(_xin.request(json.dumps({"t": "use", "graph": g, "job": job, "output": out})))
        if "err" in reply:
            raise XinError(f"{reply['err']}\n{where(stack, 'used')}")
        loc = reply["path"]
        kind = _code.take(loc, reply)  # the output's code, sent along (D-75)
        _core.USED_NODES[loc] = job if out == "out" else f"{job}:{out}"  # its frames are the user's
        _core.USED_OUTPUTS[loc] = source
        nm = name or job.rsplit("/", 1)[-1].replace("-", "_").replace(".", "_")
        if kind is None:
            raise XinError(f"xin.use: nothing to import from {job}:{out}: it has nothing at {loc}\n{where(stack, 'used')}")
        if out == "out" and (file := _core.sole_file(job)) is not None and os.path.join(loc, file) in _code.SOURCES:
            loc = os.path.join(loc, file)  # a fetched file (D-182), a literal's
        elif kind == "dir" and os.path.join(loc, "__init__.py") not in _code.SOURCES:
            if os.path.join(loc, f"{nm}.py") in _code.SOURCES:
                loc = os.path.join(loc, f"{nm}.py")
            else:
                top = sorted(os.path.basename(f) for f in _code.SOURCES if os.path.dirname(f) == loc)
                has = (
                    f"its .py files: {', '.join(top)} (name=\"x\" imports x.py)"
                    if top
                    else "no .py files at its top"
                )
                raise XinError(
                    f"xin.use: nothing to import from {job}:{out}: it is a directory ({loc}) with "
                    f"neither __init__.py nor {nm}.py; {has}\n{where(stack, 'used')}"
                )
        code = _core.Code(nm, Output(job, out))
    return _module(nm, loc, code, stack)


def _use_here(source: Here, name: str | None, stack: _core.Stack) -> Code:
    """`xin.use(xin.here("helper.py"))` in code from a node (D-162): code in the same output,
    whose files came along with it."""
    assert source.at is not None  # `use` asks only then
    at = _core.job_output(source.at)
    root = next(r for r, o in _core.USED_OUTPUTS.items() if _core.job_output(o) == at)
    loc = os.path.join(root, source.sub) if source.sub else root
    if loc not in _code.SOURCES and (loc not in _code.DIRS or os.path.join(loc, "__init__.py") not in _code.SOURCES):
        raise XinError(f"xin.use: {source!r}: no .py file or package there\n{where(stack, 'used')}")
    nm = name or os.path.basename(loc).removesuffix(".py")
    return _module(nm, loc, _core.Code(nm, source), stack)


def _module(nm: str, loc: str, code: Code, stack: _core.Stack) -> Code:
    if not nm.isidentifier():
        raise XinError(f"xin.use: {nm!r} is not a module name; pass name=\n{where(stack, 'used')}")
    old = STATE.modules.get(nm)
    if old is not None and old != loc:
        raise XinError(f"xin.use: the name {nm!r} is already used for {old}\n{where(stack, 'used')}")
    if old is None and nm in sys.modules:
        raise XinError(
            f"xin.use: {nm!r} is the name of a module already (Python's or xin's), which `import {nm}` gives: "
            f"pass name=\n{where(stack, 'used')}"
        )
    STATE.modules[nm] = loc
    return code


def __getattr__(name: str) -> NoReturn:
    """Only for names that aren't here: say where they are."""
    there = next((m.__name__ for m in (project, types) if name in m.__all__), None)
    hint = f": it is {there}.{name}" if there else ""
    raise AttributeError(f"module 'xin' has no attribute {name!r}{hint}", name=name, obj=sys.modules[__name__])


# A builder has the rest of the module too, so a library can work with `sh = xin.with_base(…)`
# alone. Static methods: the functions themselves, one signature, no extra frame.
# `xin.project` isn't forwarded: its settings are the project's, not a library's.
for _name in __all__:
    _obj = globals()[_name]
    if _name not in ("build", "netbuild", "impure") and callable(_obj) and not isinstance(_obj, type) and not hasattr(Builder, _name):
        setattr(Builder, _name, staticmethod(_obj))
Builder.tree = tree  # pyright: ignore[reportAttributeAccessIssue]
Builder.exports = exports  # pyright: ignore[reportAttributeAccessIssue]
del _name, _obj
