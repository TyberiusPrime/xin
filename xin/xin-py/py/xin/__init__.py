"""Describe a xin project's graph in Python.

The graph program (`xinfile.py`) declares nodes, may change them with `set`, and when it ends the
graph is written to `xin.json`. A node is a job: `ingest` (local data, copied), `reference`
(local data used where it is), `fetch` (a download), `nix` (tools) or `build` (a script run in
the sandbox). Nodes are referred to by their job id.
What a build is for is an export: a named list of jobs, shown by job id.

    import xin

    reads = xin.ingest("data/reads.fq")  # the job id is the path
    count = xin.build("count", script=t"wc -l < {reads} > n.txt", export=True)

Every node can be exported where it is declared (`export=True`, or `export="qc"`) or later:
`samtools.export()`, `plot.out("pdf").export("figures")`, `xin.export("qc", xin.tree["qc/*"])`.
An export can take in another (`xin.export("default", xin.exports["qc"])`), and
`xin.unexport` takes out what was added, a library's exports too. A library's exports can be
sent elsewhere or dropped where it is used: `with xin.under("qc", export="qc"): …`.

`xin build` builds the `default` export and what it needs, nothing else, and links its jobs into
`results/` (`results/count`); `xin build qc` builds the export `qc`, into
`results-qc/`. Without a `default` export it builds every job, and `results/` shows
those nothing else uses (but not ingested or referenced data: that is in the project already).
Declaring a job id again with the same arguments returns the same node
(the declaration with other arguments is an error showing the difference), so a library
offers nodes through functions that can be called from anywhere. A node meant to be shared,
such as a tool, gets an absolute id, starting with `/`, so that it stays one node inside
`under`:

    def samtools() -> xin.Node:
        return xin.nix("/tools/samtools", flake=nixpkgs, attr="samtools")

If `xinfile.py` defines `async def main()`, it is run too; there, `await xin.read(...)` reads a
built output and the graph can depend on what it contains.
"""

from __future__ import annotations

import json
import os
import re
import sys
from collections.abc import Callable, Mapping, Sequence
from string.templatelib import Template
from typing import TYPE_CHECKING, Any, Literal, Unpack, overload

if TYPE_CHECKING:
    import asyncio

import _xin

from . import _code, _core, _nix
from ._core import (
    CALLER,
    STATE,
    Arg,
    Builder,
    BuildFields,
    Caller,
    Code,
    Export,
    Here,
    Exportable,
    ExportMap,
    ExportRef,
    Exports,
    InputValue,
    NetbuildFields,
    Node,
    Output,
    Read,
    Ref,
    Remote,
    Secret,
    Selection,
    Store,
    SubPath,
    Tree,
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
from ._io import lines, ls, read_csv, read_json, read_text, read_toml, read_tsv
from ._nix import Flake, NixValue, Packages
from ._write import build_text, pick_file, symlink_join

__all__ = [
    "CALLER",
    "Arg",
    "Builder",
    "Caller",
    "Code",
    "ExportMap",
    "ExportRef",
    "Export",
    "Here",
    "Exportable",
    "Exports",
    "Flake",
    "InputValue",
    "NixValue",
    "Node",
    "Output",
    "Packages",
    "Read",
    "Ref",
    "Remote",
    "Secret",
    "Selection",
    "Store",
    "SubPath",
    "Tree",
    "XinError",
    "build",
    "build_text",
    "configure_fetch",
    "editor",
    "export",
    "exports",
    "fetch",
    "flake",
    "follow",
    "here",
    "ingest",
    "lines",
    "literal",
    "ls",
    "netbuild",
    "nix",
    "node",
    "pick_file",
    "read",
    "read_csv",
    "read_json",
    "read_text",
    "read_toml",
    "read_tsv",
    "reference",
    "remote",
    "retention",
    "secret",
    "store",
    "symlink_join",
    "tree",
    "under",
    "unexport",
    "use",
    "with_base",
]


_ID_SEGMENT = re.compile(r"[A-Za-z0-9._+-]+")


def flake(name: str, url: str, *, override_inputs: Mapping[str, str | Flake] | None = None) -> Flake:
    """A named flake with this pin: `nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<rev>")`.
    Its packages: `nixpkgs.pkg("python3")` (job `/nixpkgs/python3`), `nixpkgs.expr(id, "pkgs: …")`,
    configured with `nixpkgs.with_(under="/unfree", allow_unfree=True, overlays=[…])`
    (`xin.Packages`); or `xin.nix(…, flake=nixpkgs)`. Its source, as a job: `nixpkgs.source_node()`.
    `name` isn't a job id but the key `xin.follow` matches: one word. A library pins its own this way and
    works on its own; the project can make every flake of a name one with `xin.follow`.
    One name with several pins (and no `follow`) is a warning.

    `override_inputs` replaces the flake's own inputs, those its `flake.lock` pins, as Nix's
    `--override-input` does: input path → a flake url, or a flake declared here (its url, after
    `xin.follow`):

    ```python
    nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<rev>")
    labtools = xin.flake("labtools", "github:ourlab/tools/<rev>",
                         override_inputs={"nixpkgs": nixpkgs})
    ```

    `labtools`' packages are then built from this nixpkgs, and so is every input of it that
    `follows` its nixpkgs. An input path is the input's name in the flake's `flake.nix`, or a
    path into an input's own inputs (`"utils/nixpkgs"`). A url is pinned as the flake is: a
    branch is resolved on first use and kept in `xin.lock`. The overrides are part of the pin:
    the same flake with other overrides is another pin, with its own packages.

    In an `expr`, `f` is the flake with its inputs replaced (`f.inputs.nixpkgs` too)."""
    return STATE.flake(name, url, user_stack(), override_inputs)


def follow(name: str, url: str) -> None:
    """Every flake named `name`, the libraries' too, uses `url`, like Nix flakes'
    `inputs.nixpkgs.follows`: one nixpkgs revision for all, so their packages are shared. A
    library may break on a revision it wasn't tested with: that's the project's choice.
    Applies to nodes declared before it too, but a node the program already read can't change: follow before the first read."""
    STATE.follow(name, url, user_stack())


def store(
    name: str, path: str | None = None, *, id: str | None = None, default: bool = False, local: bool = False
) -> Store:
    """Another store of the project: `lab = xin.store("lab", "/data/shared/xin/lab",
    id="<store_id>")`. Builds, pinned fetches and ingests look there for what the project store
    doesn't have and use it instead of building, downloading or copying; `build(store=lab)`
    puts outputs there. `path` is absolute or relative to the project root; `id` (recommended,
    as `xin store init` prints it) makes another store at `path` an error. `default=True`:
    builds that name no store put their outputs here. The lookup order is the order of
    declaration. Declaring it again with the same values (e.g. in a library) is fine. Another
    name with the same path is that store too: two libraries' names for one lab store.

    `local=True` (no path): the name stands for the project store. A library's jobs that put
    their outputs into `store="shared"` put them into this project's own store after
    `xin.store("shared", local=True)`."""
    stack = user_stack()
    if local:
        if path is not None or id is not None or default:
            raise XinError(f"xin.store({name!r}, local=True): the project store: no path, id or default\n{where(stack, 'declared')}")
        s = STATE.declare_store(Store(name, "", None, False, stack, local=True))
        assert isinstance(s, Store)
        return s
    if path is None:
        raise XinError(f"xin.store({name!r}): give its path, or local=True for the project store\n{where(stack, 'declared')}")
    if path.startswith("~"):
        raise XinError(
            f"xin.store({name!r}, {path!r}): a path starting with ~ is taken literally, not as a home directory; "
            f"write the path out, or use os.path.expanduser({path!r})\n{where(stack, 'declared')}"
        )
    s = STATE.declare_store(Store(name, path, id, default, stack))
    assert isinstance(s, Store)
    return s


def retention(
    *, days: int | None = 30, last: int | None = None, last_per_target: int | None = None, prune_pins: bool = True
) -> None:
    """Which builds `xin store gc --trim` keeps the results of, and `--prune` keeps at all:
    HEAD and bookmarks always, and every snapshot one of these rules keeps:
    - `days`: today's builds, those of the last earlier day with changes, and the first and the
      median build of this many earlier days with changes; `None`: none of these;
    - `last`: the latest builds;
    - `last_per_target`: the latest builds of each set of targets (`xin build qc`, `xin build`).
    `prune_pins=False`: `xin store gc --prune` leaves `xin.lock` alone. Once per program; without
    it, `days=30` alone. `xin.retention(days=None, last=10)` keeps the last ten builds."""
    for name, v, least in (("days", days, 0), ("last", last, 1), ("last_per_target", last_per_target, 1)):
        if v is not None and (not isinstance(v, int) or isinstance(v, bool) or v < least):
            raise XinError(f"xin.retention({name}={v!r}): expected a whole number of at least {least}, or None")
    if not isinstance(prune_pins, bool):
        raise XinError(f"xin.retention(prune_pins={prune_pins!r}): expected True or False")
    policy: dict[str, Any] = {"days": days, "prune_pins": prune_pins}
    if last is not None:
        policy["last"] = last
    if last_per_target is not None:
        policy["last_per_target"] = last_per_target
    STATE.declare_retention(policy, user_stack())


def configure_fetch(host: str, *, concurrent: int = 1, delay: int | str | None = None) -> None:
    """How fetches download from `host` (`"example.org"`, as in its URLs), and netbuilds that
    name it (`hosts=`): `xin.configure_fetch("example.org", concurrent=2)`.

    - `concurrent`: how many at once. Without it, one: servers that limit requests per client
      refuse a burst of them. All fetches together are limited to four at once, whatever the
      hosts allow.
    - `delay`: quiet between them, in seconds or as `"2s"`, `"1m"`: each starts this long after
      the last one to the server started and after the last one ended. For a server that still
      refuses one download right after another. Default none.

    A host is matched exactly (`files.example.org` is another one); a fetch with mirrors counts
    against each of their hosts."""
    what = f"xin.configure_fetch({host!r}, concurrent={concurrent!r}, delay={delay!r})"
    if not isinstance(host, str) or not host or not re.fullmatch(r"[A-Za-z0-9._~%!$&'()*+,;=:-]+", host) or "://" in host:  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(f"{what}: give the host alone, as in the URL https://<host>/…: \"example.org\"")
    if isinstance(concurrent, bool) or not isinstance(concurrent, int) or concurrent < 1:  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(f"{what}: concurrent is a whole number of at least 1")
    settings: dict[str, Any] = {"concurrent": concurrent}
    if isinstance(delay, int) and not isinstance(delay, bool) and delay >= 0:
        if delay:
            settings["delay"] = f"{delay}s"
    elif isinstance(delay, str) and re.fullmatch(r"[1-9][0-9]*[smhd]", delay.strip()):
        settings["delay"] = delay.strip()
    elif delay is not None:
        raise XinError(f"{what}: delay is a whole number of seconds, or a duration: \"2s\", \"1m\"")
    STATE.configure_fetch(host.lower(), settings, user_stack())


def remote(name: str, url: str, *, keys: Sequence[str], ssh: str | None = None) -> Remote:
    """A xin server (`xin serve`), asked after the stores: results signed by one of
    `keys` (`<name>:<base64>`, as `xin key public` prints them) count as built, and are
    downloaded only where needed. `ssh` (`[user@]host:/absolute/store/path`) is where
    `xin push <name>` copies results to."""
    if isinstance(keys, str):
        raise XinError(f"xin.remote({name!r}, …): keys= is a list of keys")
    s = STATE.declare_store(Remote(name, url, tuple(keys), ssh, user_stack()))
    assert isinstance(s, Remote)
    return s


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

    `flake` is a named flake (`xin.flake`, which the project can `follow`), or any flake
    reference (`github:NixOS/nixpkgs/<rev>`, `./tools/x`). `attr` picks a
    package (`"samtools"`), `expr` applies a function to the package set instead
    (`"pkgs: pkgs.python3.withPackages (ps: [ ps.pandas ])"`); without either, the flake's default
    package. The package set is the flake's own `legacyPackages.<system>` (or `packages.<system>`),
    so it is nixpkgs only when the flake is nixpkgs. In `expr`, `f` is the whole flake, for
    its other outputs: `"_: f.lib.mkTool { … }"`.

    `expr` may be a t-string: each `{value}` becomes a Nix value (None, bools, numbers,
    strings, and lists and dicts of them), so Python data goes in as is:
    `t"_: f.R_by_date {{ date = {date}; r_pkg_names = {names}; }}"` (Nix's own braces doubled).
    A t-string among the values is Nix code, put in as written (in parentheses), its own values
    again Nix values: `{"src": t"builtins.fetchurl {{ url = {url}; sha256 = {sha}; }}"}`.
    Use the node as a build's `base`, in `path=[...]`, or interpolate it (`{tool}/bin/x`).

    Without `flake`, `expr` is a plain Nix function of an attribute set: `inputs` (nodes: a lock
    file a netbuild made, nixpkgs as a `fetch`, another nix node) by name, and `system`:
    `xin.nix("tools/env", expr="{ nixpkgs, ws, system }: …", inputs={"nixpkgs": np, "ws": lock})`.
    It is evaluated in Nix's pure mode, so everything it reads comes from its inputs (or from a
    `builtins.fetchTree` with a `narHash`); each input is a source path in the Nix store.

    With `flake` and `expr`, `inputs` are in scope as `inputs.<name>`, next to `f` and the
    package set: sources xin fetched (and pinned) for the flake's functions, e.g.
    `expr="pkgs: f.buildTool { src = inputs.src; }", inputs={"src": xin.fetch(…)}`.
    """
    if isinstance(flake, Packages):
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
    """Small files written from text in the program: a `pyproject.toml` made from a package
    list, a config, a sample sheet. Nothing runs; the text is stored in the graph definition
    intermediary, so this is for small files.

    The output is always a directory, with one file or several in it. A store object is named
    by its hash, so a file on its own would lose its name.

    **One file**: pass the text. The file is named after the job id's last segment:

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

    - In a script, `args=` and reads, a literal with **one** file is that file:
      `cp {pyproject} .` copies `pyproject.toml`, and `await xin.read_toml(pyproject)` reads
      it.
    - A literal with **several** files is the directory there: `{spec}` is the directory, and
      `{spec.path("src/env/__init__.py")}` a file in it.
    - In `inputs=` and Nix expressions it is **always the directory**, one file or several
      (unlike an ingested file, D-163). Add the file name yourself: `"$in_cfg/cfg.toml"` in a
      script, `"${inputs.cfg}/cfg.toml"` in Nix.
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


def _data(
    kind: str, id: str | os.PathLike[str], path: str | os.PathLike[str] | None, export: Export, name: str | None
) -> Node | Output | SubPath:
    if name is not None and (
        not isinstance(name, str) or name in ("", ".", "..") or "/" in name or "\0" in name  # pyright: ignore[reportUnnecessaryIsInstance]
    ):
        raise XinError(f"xin.{kind}: name={name!r} is not a file name (one path segment)\n{where(user_stack(), 'declared')}")
    if isinstance(h := id if path is None else path, Here) and h.at is not None:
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
        return SubPath(h.at, h.sub) if h.sub else h.at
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
        return _named(kind, STATE.declare(id, kind, {"path": path}, stack), path, file, name, stack)
    # One argument: the path, which is also the job id. Not under the current prefix: the data
    # is the same wherever it is used, so it is one node.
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
    return _named(kind, STATE.declare("/" + path, kind, {"path": path}, stack), path, file, name, stack)


def _named(kind: str, node: Node, path: str, file: bool, name: str | None, stack: _core.Stack) -> Node:
    """A file is seen by jobs under its name, or `name` (D-163)."""
    if file:
        _core.name_file(node, name or os.path.basename(path.rstrip("/")), stack)
    elif name is not None:
        raise XinError(f"xin.{kind}({path!r}, name={name!r}): {path} is a directory: only a file takes a name\n{where(stack, 'declared')}")
    return node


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
    """A file or directory of the project (relative to its root, or absolute), copied into the
    store. Its identity is its content: editing the data rebuilds what uses it.

    With one argument, the path is also the job id (`xin.ingest("data/a.fq")`), even inside
    `under`; an absolute path, or one leaving the project, needs an id: `xin.ingest("ref/hg38",
    "/data/hg38.fa")`. The path may be a `pathlib.Path` (any `os.PathLike`).

    A file keeps its name in jobs (D-163): they see it as `…/tool.py`, alone in its directory
    (`{tool}`, `inputs=`, `args=`, `script=`), so `PYTHONPATH=$(dirname {tool})` imports it as
    `tool`. The object is the file; a Nix expression gets just that. `name="tool.py"` gives it
    another name (only for a file: one path segment); the object, and so the build, is the same.

    A path next to the code, `xin.ingest(xin.here("adapters.fa"))`, is this node in a project
    file, but in code from a node (`xin.use(<node>)`) it is the path in that node's output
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
    """A file or directory of the project (relative to its root, or absolute) used where it is,
    not copied: for data too big to copy. Its content is pinned in `xin.lock` on first use; when
    the data changes, the node fails until `xin lock update <id>` accepts the new content.

    The id may be left out as for `ingest`: `xin.reference("data/run7")`. The path must exist
    when the node is declared, as for `ingest`; a file keeps its name in jobs (or takes `name=`),
    and `xin.here` works, as for `ingest`."""
    return _data("reference", id, path, export, name)


def here(sub: str = "") -> Here:
    """A path relative to the file this is written in, not to the project's root (D-162), for a
    library to find its own files wherever it is: `xin.ingest(xin.here("adapters.fa"))`.

    In a project file (`lib/qc.py`) it is the project's path, `lib/adapters.fa`, which every
    path argument takes (`xin.ingest`, `xin.reference`, `xin.use`; `os.fspath` gives it). In
    code from a node (`xin.use(xin.fetch(...))`), it is a path in that node's output, which only
    `xin.ingest` and `xin.reference` take: they give `node / "adapters.fa"`, for scripts. So
    the library reads the same in both places. `xin.here()` is the file's directory;
    `xin.here("data") / "a.fq"` goes further down.

    It is a path, not a node: in a script, `args`, `env` or a literal's text it is an error
    (the job wouldn't see the file); hand the job `xin.ingest(xin.here(...))`."""
    return _core.here_of(sys._getframe(1).f_code.co_filename, sub)  # pyright: ignore[reportPrivateUsage]


def fetch(
    id: str,
    *,
    url: str | Sequence[str] | None = None,
    git: str | None = None,
    sha256: str | None = None,
    unpack: Literal["none", "tar", "zip", "decompress"] | None = None,
    strip: int | None = None,
    rev: str | None = None,
    submodules: bool | None = None,
    user_agent: str | None = None,
    headers: Mapping[str, str] | None = None,
    ephemeral: bool | None = None,
    store: str | Store | None = None,
    export: Export = False,
) -> Node:
    """A download, done by xin outside the sandbox (jobs have no network).

    Either `url` or `git` (e.g. "https://github.com/TyberiusPrime/xin", with `rev`: a branch, tag or commit). Without `sha256` or a commit,
    the first download is pinned in `xin.lock`, and later downloads must match it.

    `unpack` says what becomes the output of a `url`:
    - `"none"` (the default): the downloaded file itself.
    - `"tar"`: a directory, the file unpacked as a tar archive, compressed or not (gzip, bzip2,
      xz, zstd: whatever the host's `tar` reads).
    - `"zip"`: a directory, the file unpacked as a zip archive (by xin itself: files,
      directories, symlinks and the executable bit).
    - `"decompress"`: a file, the download decompressed (by xin itself): gzip (bgzip and
      concatenated members included), bzip2, xz or zstd, told apart by the file's first bytes.
      For `genome.fa.gz` when only `genome.fa` is wanted; no job, and the `.gz` isn't kept.
      Recompressing (to bgzip, say) is a job's work.

    `strip` (only with `"tar"` or `"zip"`) drops that many leading path components, as
    `tar --strip-components` does: `strip=1` for the usual `tool-1.2/` top directory of a
    release archive. The sha256 is that of the downloaded file, not of what it unpacks to.

    `url` may be a list of mirrors of the same file, tried in order until one downloads:
    `[".../contrib/x_1.0.tar.gz", ".../contrib/Archive/x/x_1.0.tar.gz"]`. The pin holds for
    all of them.

    For servers that turn xin away, `user_agent` replaces `xin/<version>` and `headers` adds
    request headers: `headers={"Referer": "https://example.org/"}`. They don't change the pin.
    They are in the graph and the job log: no secrets.

    `ephemeral`: a download too big to keep (a large archive only unpacked by a job): the
    build removes it once every job that uses it has succeeded (`xin store gc` collects it
    otherwise), unless a result view links it, and it is downloaded again (and checked against its pin) only when a job that uses it has to run.
    Changing it never downloads again; `node.set(ephemeral=True)` sets it later.

    `store`: which of the project's stores the download goes to (`xin.store`), as for `build`;
    default: the project store, or the one declared with `default=True`. Content found
    elsewhere stays where it is; `xin store locations` moves it.
    """
    f = {"url": url if url is None or isinstance(url, str) else list(url), "git": git, "sha256": sha256, "unpack": unpack, "strip": strip, "rev": rev, "submodules": submodules, "user_agent": user_agent, "headers": None if headers is None else dict(headers), "ephemeral": ephemeral, "store": store}
    return _core.export_as(STATE.declare(id, "fetch", f, user_stack()), export)


def build(id: str, *, export: Export = False, **fields: Unpack[BuildFields]) -> Node:
    """A job: a script run in the sandbox, with its inputs read-only and no network.

    `script` is a t-string (`t"…"`, or `rt'''…'''` so backslashes stay), run with
    `/bin/sh -e -o pipefail`. Indentation is stripped. In it,
    - `{node}`, `{node.out("x")}`, or a list or dict of them, is an input: inserted as
      `$in_<name>`, its path (a list: the paths separated by spaces; `{d:labels}`: a dict's keys);
    - `{value:env}` is passed through the environment: inserted as `"$p_<name>"`;
    - `{value}` is inserted as text.
    The job runs in its first output's directory; awk's braces are written `{{ }}`.
    A plain string is used as written: nothing substituted, indentation kept (inputs then come
    in through `inputs=`, as `$in_<name>`). `script` may also be a file (a node: `xin.ingest("scripts/prep.sh")`), run as
    `/bin/sh -e -o pipefail <file> "$@"`; nothing is substituted in it. `args` is a list, one
    item per argument (`[reads, "out.txt", t"--min={cutoff}"]`), the script's `"$@"`: text as it is
    (no shell splits, globs or expands it), a node its path, a list of nodes one argument per path. Scripts in other languages:
    `python.builder("bin/python3").build(…)` (`Builder`).
    A script longer than 1 KiB (as rendered) is kept once, as a literal node
    (`xin-scripts/<hash>`), and run as a file: jobs whose scripts are the same text share it.
    So pass what differs per job as `{value:env}` or `args=`, not as text in the script.

    What the job computes (changing it rebuilds):
    - `script` or `argv`: the command, one of the two;
    - `inputs`: more inputs, name to node (or a list or dict of nodes), as `$in_<name>`;
    - `outputs`: the output names, default `["out"]`; each is a directory, `$out_<name>`;
    - `path`: tools whose `bin/` goes on `PATH`, in this order (one needs no list: `path=samtools`);
    - `env`: more environment variables;
    - `base`: the base environment (`/bin/sh` and the end of `PATH`), required; bind it once
      with `xin.with_base(base)` (a builder) or `functools.partial(xin.build, base=…)`;
      `xin.CALLER`: the base of the enclosing `xin.under(…, base=)`;
    - `salt`: any text, to force a rebuild;
    - `list_env`: `False` puts lists and dicts of inputs only into `$XIN_INPUTS`
      (`/etc/xin/inputs.json`), not into `$in_<name>`: for lists too big for the environment
      (about 1,500 paths). Python and R builders read them from there anyway.

    Hints (changing them never rebuilds):
    - `cpus`: a number (default 1), `"all"` or `"exclusive"`;
    - `memory`: a limit, in bytes or as `"8G"`; `pids`; `walltime`: seconds or `"2h"`;
    - `store`: which of the project's stores the outputs go to (`xin.store`; default: the
      project store, or the one declared with `default=True`);
    - `group`: which jobs are alike, for time and memory estimates (default: the same template);
    - `trace`: record which inputs the job actually uses (`xin job accessed`);
    - `ephemeral`: an intermediate too big to keep: the build removes its outputs once every job
      that uses them has succeeded (`xin store gc` collects them otherwise), unless a result
      view links them, and a build makes them again only when a job that uses them has to run.

    `export` adds the job to an export (`Export`, as every node's `export=` and `node.export()`):
    `True` its `out` to `default`, `"qc"` its `out` to `qc`, `{"pdf": True, "png": True}` those
    outputs to `default`.
    """
    _core.check_kwargs("build", fields, BuildFields.__optional_keys__)
    return _build(id, {k: v for k, v in fields.items() if v is not None}, export, None)


def secret(name: str) -> Secret:
    """A secret a netbuild reads, by name: a token or a password that must not be in the
    program, the graph, the store or the logs (D-97).

        token = xin.secret("globus")
        xin.netbuild("raw/run42", script=t"fetch --token-file {token} …")

    In a netbuild's script, `{token}` is the path of a read-only file holding the value,
    `/run/secrets/globus`, and the job gets the secret; a netbuild that doesn't write it into its
    script names it in `secrets=`. Only netbuilds take secrets: they are identified by their
    output, so a token that gives other data fails against the pin instead of passing unnoticed.

    The value comes from your configuration when the job runs, never before (a result found in
    a store needs none). `~/.config/xin/secrets.toml`, or the file `$XIN_SECRETS_FILE` names,
    says where from (mode 0600, yours):

        [globus]
        command = ["pass", "show", "globus/token"]   # or value = "…", env = "GLOBUS_TOKEN", file = "~/.globus-token"

    The job's logs show it as `[secret globus]`; an output that holds it fails the job.
    """
    return Secret(name)


def netbuild(id: str, *, export: Export = False, **fields: Unpack[NetbuildFields]) -> Node:
    """A job with network: for what xin's fetchers can't download, such as other version control
    systems or a resolution that looks things up (`uv lock --exclude-newer <date>`).

    It takes what `xin.build` takes, except `outputs`: it has one output, `out`. It runs in the
    sandbox, with the host's network, DNS, CA certificates and proxy variables.

    It is identified by its output, not by its recipe: the first run pins the output in
    `xin.lock` (for this recipe), and later builds use the pinned result without running it.
    Changing the recipe (a new date) resolves again; the same answer rebuilds nothing
    downstream. A run whose output differs from the pin fails; `xin lock update <id>` accepts the
    new one. `oh` (`"oh_…"`) writes the expected output into the graph instead.

    `hosts`: the servers it downloads from (`"example.org"`, or a list), as a hint: it waits for
    their fetches and netbuilds as a fetch does, one at a time unless `xin.configure_fetch` allows
    more. Changing it never runs it again.

    `secrets`: the secrets it reads (`xin.secret`), each a read-only file `/run/secrets/<name>`;
    those written into the script (`{token}`) need not be named here. Their names are part of
    the recipe, their values aren't.

    `ephemeral`: as for `build`, an output too big to keep: removed once every job that uses it
    has succeeded (or by `xin store gc`), and made again (and checked against its pin) only when a job that
    uses it has to run.
    """
    _core.check_kwargs("netbuild", fields, NetbuildFields.__optional_keys__)
    return _build(id, {k: v for k, v in fields.items() if v is not None}, export, None, kind="netbuild")


def _build(
    id: str, fields: dict[str, object], export: Export, builder: Builder | None, kind: str = "build"
) -> Node:
    caller = isinstance(fields.get("base"), Caller)
    if caller:  # D-65: the base of the innermost `under(base=)`, if any
        given = _core._under_base.get()  # pyright: ignore[reportPrivateUsage]
        if given is None:
            del fields["base"]
        else:
            fields["base"] = given
    if "store" not in fields and (store := _core._under_store.get()) is not None:  # pyright: ignore[reportPrivateUsage]
        fields["store"] = store  # D-65: a default; the build's own store= wins
    n = _core.build_node(id, fields, user_stack(), builder, kind)
    if caller:
        STATE.nodes[n.id].caller = True
    return _core.export_as(n, export)


def with_base(base: Ref | Caller) -> Builder:
    """A builder for shell scripts with `base` bound: `sh = xin.with_base(base)`,
    then `sh.build("count", script=t"…")` is `xin.build("count", base=base, script=t"…")`.

    Every build names its base; there is no project-wide default, so a library's jobs always
    get the base the library chose. Bind it once per library (or project) this way.
    `sh.builder(python, "bin/python3")` makes an interpreter builder with the same base.

    `xin.with_base(xin.CALLER)`: a library that takes the caller's base, given with
    `with xin.under(prefix, base=…)` where the library is used."""
    if not isinstance(base, Caller):
        _core._ref(base)  # pyright: ignore[reportPrivateUsage]  # a reference, checked now
    return Builder(None, None, base)


def _target(target: Node | Output) -> tuple[str, str]:
    if isinstance(target, Node):
        return target.id, "out"
    if isinstance(target, Output):  # pyright: ignore[reportUnnecessaryIsInstance]
        return target.id, target.name
    raise XinError(f"expected a node or an output, not {target!r}")


# ---------------------------------------------------------------- data IFD


def read(target: Node | Output, path: str = "") -> Read[str]:
    """The text of the file `path` in a node's output (`""`: the output itself, if it is a file,
    or the one file in it, if it is a directory holding just that).

    Any node: an ingested sample sheet as well as a build's output. Awaited: `await
    xin.read(data)`. The read is asked when it is made; all reads made before the program waits
    are sent together, and each is answered when its job is done: `a, b = xin.read(x),
    xin.read(y)` then `await a, await b`, or `asyncio.gather`. One that needs no build waits for
    nothing. A read never awaited is reported. After a read, the node and what it depends on
    can't have their recipe changed: the graph would no longer match what was read.
    """
    return _read(target, path, "read", "xin.read", str)


def _read[T](target: Node | Output, path: str, mode: str, fn: str, post: Callable[[Any], T]) -> Read[T]:
    what = f"{fn}({target!r}" + (f", {path!r})" if path else ")")
    return _core.start_read(target, path, mode, user_stack(), what, post)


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
        jobs = sorted({j for j, _, _, _, _ in reqs})
        sent: list[dict[str, Any]] = []
        for j, o, p, m, fut in reqs:
            STATE.read_ids += 1
            STATE.waiting[STATE.read_ids] = fut
            sent.append({"id": STATE.read_ids, "job": j, "output": o, "path": p, "ls": m == "ls", "real": m == "real"})
        _xin.send(json.dumps({"t": "read", "graph": STATE.graph(jobs), "reqs": sent}))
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
    """Make Python code importable, then `import` it as usual:

        xin.use("lib/qc.py")
        import qc

    `source` is a `.py` file or a package directory of the project, or a node (or output) whose
    output is one; a node is built first. Code from outside the project comes in through a
    symlink in the project (snapshots keep it, and `xin snapshot clone` restores it), or as a
    pinned node: `xin.use(xin.fetch("kit", git=..., rev=...))`. The module's name is the file's (or the job's last
    segment), unless `name` is given. Editors find these modules through `.xin/py/`.
    """
    stack = user_stack()
    if isinstance(source, Here) and source.at is not None:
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
        code = Code(nm, source)
    else:
        job, out = _target(source)
        ids = STATE.freeze(job, stack)
        g = STATE.graph(ids)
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
        if kind == "dir" and os.path.join(loc, "__init__.py") not in _code.SOURCES:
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
        code = Code(nm, Output(job, out))
    return _module(nm, loc, code, stack)


def _use_here(source: Here, name: str | None, stack: _core.Stack) -> Code:
    """`xin.use(xin.here("helper.py"))` in code from a node (D-162): code in the same output,
    whose files came along with it."""
    root = next(r for r, o in _core.USED_OUTPUTS.items() if o is source.at)
    loc = os.path.join(root, source.sub) if source.sub else root
    if loc not in _code.SOURCES and (loc not in _code.DIRS or os.path.join(loc, "__init__.py") not in _code.SOURCES):
        raise XinError(f"xin.use: {source!r}: no .py file or package there\n{where(stack, 'used')}")
    nm = name or os.path.basename(loc).removesuffix(".py")
    return _module(nm, loc, Code(nm, source), stack)


def _module(nm: str, loc: str, code: Code, stack: _core.Stack) -> Code:
    if not nm.isidentifier():
        raise XinError(f"xin.use: {nm!r} is not a module name; pass name=\n{where(stack, 'used')}")
    old = STATE.modules.get(nm)
    if old is not None and old != loc:
        raise XinError(f"xin.use: the name {nm!r} is already used for {old}\n{where(stack, 'used')}")
    STATE.modules[nm] = loc
    return code


# ---------------------------------------------------------------- editors


def editor(node: Node | Output | Builder, *, root: str, language: Literal["python"] = "python") -> None:
    """Let editors see `node`'s Python in the files under `root`, a directory of the project:

        env = await UV2Nix(nixpkgs, hash_seed=0).env("2025-10-30", ["pandas"])
        xin.editor(env, root="scripts")

    A builder stands for the node its interpreter is in: `xin.editor(python, root="scripts")`
    for `python = sh.builder(env, "bin/python3")`.

    After the program, the node is built (in a build of its own, into
    `.xin/views/xin-editor/`), and `pyproject.toml` gets a pyright `executionEnvironments`
    entry for `root`: the output's `lib/python3.X/site-packages` (or the output itself, if it
    has none) as `extraPaths`, and `pythonVersion`. pyright and basedpyright then complete
    `import pandas` in `scripts/`. Entries xin wrote for roots no longer declared are removed;
    the user's own stay. `language` is "python", the only one so far.
    """
    stack = user_stack()
    if language != "python":  # pyright: ignore[reportUnnecessaryComparison]
        raise XinError(f"xin.editor: language {language!r} isn't supported yet, only \"python\"\n{where(stack, 'declared')}")
    if isinstance(node, Builder):
        if node.program is None:
            raise XinError(
                f"xin.editor: this builder runs the base's /bin/sh, not an interpreter from a node: "
                f"pass the node with the Python, or a builder made from it (`env.builder(\"bin/python3\")`)\n{where(stack, 'declared')}"
            )
        node = node.program.of
    job, out = _target(node)
    if not isinstance(root, str) or not root:  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(f"xin.editor: root is a directory of the project, e.g. \"scripts\", not {root!r}\n{where(stack, 'declared')}")
    norm = os.path.normpath(root).rstrip("/")
    if os.path.isabs(norm) or norm == "." or norm == ".." or norm.startswith("../") or norm.startswith(".xin"):
        raise XinError(
            f"xin.editor: root {root!r} is not a directory below the project (relative to it, like \"scripts\")\n{where(stack, 'declared')}"
        )
    old = STATE.editors.get(norm)
    if old is not None and old[:2] != (job, out):
        what = old[0] if old[1] == "out" else f"{old[0]}:{old[1]}"
        raise XinError(f"xin.editor: {norm!r} already sees {what}\n{where(old[2], 'first')}\n{where(stack, 'again')}")
    STATE.editors[norm] = (job, out, stack)


# A builder has the rest of the module too, so a library can work with `sh = xin.with_base(…)`
# alone. Static methods: the functions themselves, one signature, no extra frame.
for _name in __all__:
    _obj = globals()[_name]
    if _name not in ("build", "netbuild") and callable(_obj) and not isinstance(_obj, type) and not hasattr(Builder, _name):
        setattr(Builder, _name, staticmethod(_obj))
Builder.tree = tree  # pyright: ignore[reportAttributeAccessIssue]
Builder.exports = exports  # pyright: ignore[reportAttributeAccessIssue]
del _name, _obj
