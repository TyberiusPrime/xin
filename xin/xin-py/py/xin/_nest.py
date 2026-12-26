"""`xin.nest`: another project's nodes and results in this one (D-194).

Its program runs in a child of its own, as `xin build` in its folder would run it, and sends its
nodes (`pack`); here they are declared below a name (`nest`), as `clone` copies nodes."""

from __future__ import annotations

import base64
import difflib
import json
import linecache
import os
import pickle
from collections.abc import Iterator, Mapping
from typing import Any, NamedTuple, Unpack

import _xin

from . import _code
from ._core import (
    BUILDS,
    SCRIPTS,
    STATE,
    USED_NODES,
    Builder,
    ExportMap,
    Frame,
    NestedIn,
    Node,
    NodeDef,
    Output,
    Ref,
    Remote,
    Stack,
    Store,
    UnderFields,
    XinError,
    _blocks,  # pyright: ignore[reportPrivateUsage]
    _map_refs,  # pyright: ignore[reportPrivateUsage]
    changed_inside,
    export_ops,
    own_id,
    user_stack,
    where,
)
from ._nix import Flake

_THEIRS = "_/"
"""Before each job id in a packed reference: no id of ours starts so."""


class _Packed(NamedTuple):
    nodes: list[NodeDef]
    reads: set[str]  # what its program read, and those nested in it
    nested: dict[str, NestedIn]  # those from a project nested in it, as that has them
    exports: dict[str, dict[str, tuple[str, list[str]]]]  # export → result → job, outputs
    stores: list[Store | Remote]
    hosts: dict[str, dict[str, Any]]  # `configure_fetch`
    code: dict[str, str]  # its program's files, for messages
    used: dict[str, str]  # `USED_NODES`


# ---------------------------------------------------------------- the nested project's child


def pack(graph: dict[str, Any]) -> str:
    """This program's nodes as they are now, `graph` being all of them, for the program that nests
    it."""

    def moved(ref: str) -> str:
        return ref if ref.startswith(("oh_", "/nix/store/", SCRIPTS)) else _THEIRS + ref

    nodes: list[NodeDef] = []
    for id in graph["nodes"]:
        n = STATE.nodes[id]
        c = NodeDef(id, n.kind, {}, n.stack, n.group)
        for k, v in STATE.effective(n).items():
            if k == "store":  # where outputs go is for the outer project to say
                continue
            if isinstance(v, Flake):  # its url here, after `follow`
                c.fields |= {k: STATE.flake_url(v)}
                if v.override_inputs:
                    c.fields["override_inputs"] = STATE.flake_overrides(v)
            else:
                c.fields[k] = _map_refs(v, moved) if k == "inputs" or (k == "base" and n.kind in BUILDS) else v
        STATE.move_parts(n, c, moved)
        if c.builder is not None:
            c.builder.base = None  # used up; it may be a function
        c.changes = STATE.changes.get(id, {})
        nodes.append(c)
    exports = {
        name: {as_: (r.job, sorted(r.outputs)) for as_, r in STATE.export_results(name, ()).items()} for name in sorted(STATE.exports)
    }
    if "default" not in exports:  # as `xin build` has it without one (D-61, D-156)
        used = {j for n in STATE.nodes.values() for j in STATE.needs(n, STATE.effective(n))}
        exports["default"] = {
            n.id: (n.id, sorted(n.fields.get("outputs", ["out"])) if n.kind in BUILDS else ["out"])
            for n in nodes
            if n.id not in used and n.kind not in ("ingest", "reference")
        }
    packed = _Packed(
        nodes,
        STATE.frozen.keys() | STATE.nested_reads,
        {id: NestedIn(of["project"], of["job"], "") for id, of in graph.get("nested", {}).items()},
        exports,
        [s for s in STATE.stores.values() if not (isinstance(s, Store) and s.local)],
        {host: settings for host, (settings, _) in STATE.fetch_hosts.items()},
        dict(_code.SOURCES),
        dict(USED_NODES),
    )
    return base64.b64encode(pickle.dumps(packed)).decode()


# ---------------------------------------------------------------- the outer program


class Results(Mapping[str, Node | Output]):
    """The results of an export of a nested project, by their place in its `results/`."""

    __slots__ = ("_results", "_what")

    def __init__(self, what: str, results: dict[str, Node | Output]) -> None:
        self._what, self._results = what, results

    def __getitem__(self, name: str) -> Node | Output:
        """The result at `name`: `r["counts"]`, or `r["plot/pdf"]` for one of a job's several
        outputs."""
        if name in self._results:
            return self._results[name]
        raise XinError(f"{self._what} has no result {name!r}{_known(name, self._results)}\n{where(user_stack(), 'asked')}")

    def get(self, name: str, default: Any = None) -> Any:
        """The result at `name`, or `default` if there is none."""
        return self._results.get(name, default)

    def __contains__(self, name: object) -> bool:
        return name in self._results

    def __iter__(self) -> Iterator[str]:
        return iter(self._results)

    def __len__(self) -> int:
        return len(self._results)

    def __repr__(self) -> str:
        return f"<results of {self._what}: {', '.join(self._results) or 'none'}>"


class _Exports(dict[str, Results]):
    def __init__(self, what: str, exports: dict[str, Results]) -> None:
        super().__init__(exports)
        self.what = what

    def __missing__(self, name: str) -> Results:
        raise XinError(f"{self.what} has no export {name!r}{_known(name, self)}\n{where(user_stack(), 'asked')}")


def _known(name: object, names: Mapping[str, object]) -> str:
    if not names:
        return " (it has none)"
    below = [n for n in names if n.startswith(f"{name}/")]
    if close := below or difflib.get_close_matches(str(name), list(names), n=3):
        return f": it has {', '.join(close)}"
    shown = list(names)[:10]
    return f": it has {', '.join(shown)}" + (f" and {len(names) - 10} more" if len(names) > 10 else "")


class Nested(Results):
    """A nested project, from `xin.nest`: the results of its `default` export, by name."""

    __slots__ = ("exports",)
    exports: Mapping[str, Results]
    """The results of each of its exports: `r.exports["qc"]["counts"]`."""

    def __init__(self, what: str, exports: dict[str, Results]) -> None:
        self.exports = _Exports(what, exports)
        super().__init__(what, dict(exports["default"]))


def nest(
    name: str,
    folder: str | os.PathLike[str],
    *,
    replace: Mapping[Ref, Ref] | None = None,
    export: ExportMap | bool | None = None,
    **fields: Unpack[UnderFields],
) -> Nested:
    """Another xin project, with its jobs and results, as part of this one.

    ```python
    runs = [xin.nest(name, f"runs/{name}") for name in ("batch1", "batch2")]
    sh.build("all", script=t"cat {[r['counts'] for r in runs]} > all.txt")
    ```

    `folder` is a project's root, the folder with its `xinfile.py`. That program knows nothing of
    ours: it runs as `xin build` in its folder runs it, with its own paths, modules, flakes and
    `xin.lock`. Its jobs are then below `name` here (`batch1/counts`). Only those that something here
    uses, exports or reads are built, in one queue with ours.

    `r["counts"]` is a result of its `default` export, by its place in its `results/`;
    `r.exports["qc"]["counts"]` one of another export.

    - `export`: where its exports go. Without it, nowhere. `True`: each into ours of the same name;
      `"qc"`: all into that one; or by name, as for `xin.under`. The results are below
      `name` there;
    - `replace` and the job options change its jobs, as for `xin.under`: `base=`, `cpus=`, … So do
      `xin.tree["batch1/**"].set(…)` and `.replace(…)`, `xin.node("batch1/count").clone(…)`.

    To give it data of ours, replace the node of its data:

    ```python
    xin.tree["batch1/**"].replace(xin.node("batch1/data/reads.fq"), trimmed)
    ```

    (a job, `trimmed`, that writes a file of the same name, `reads.fq`).

    That changes what its jobs get, not what its program reads itself (`await xin.read`).

    **What is already built** there isn't built again: its store is looked into, if it isn't the one
    this project has. What is new is built into ours. Where it places outputs (`store=`) and
    `xin.project.retention` don't count here.

    **Its pins** stay in its `xin.lock`, also new ones, so that it makes the same results alone. A job
    changed from here is pinned in ours.

    `folder` is relative to this project (or absolute), not a node: a project has a lock and results,
    which a downloaded copy lacks. For one in a repository, clone it into a folder.
    """
    stack = user_stack()
    STATE.not_in_a_function("nest", stack)
    if not isinstance(folder, (str, os.PathLike)):  # pyright: ignore[reportUnnecessaryIsInstance]
        hint = ": a node is a copy without its lock and results; give the folder itself" if isinstance(folder, (Node, Output)) else ""
        raise XinError(f"xin.nest({name!r}, …): the folder of a project, not {folder!r}{hint}\n{where(stack, 'nested')}")
    folder = os.path.normpath(os.fspath(folder))
    id = own_id(name, "xin.nest", "a name, the prefix of its job ids", "nested", stack)
    what = f"xin.nest({name!r}, {folder!r})"
    reply = json.loads(_xin.request(json.dumps({"t": "nest", "id": id, "folder": folder})))
    if "err" in reply:
        raise XinError(f"{what}: {reply['err']}\n{where(stack, 'nested')}")
    packed: _Packed = pickle.loads(base64.b64decode(reply["nested"]))
    _declare_stores(id, folder, reply["store"], packed, stack)
    with changed_inside("nest", name, replace, None if export is None else {"*": True} if export is True else export, dict(fields), stack):
        _Import(id, folder, reply["root"], stack).declare(packed)
        found = {
            exp: Results(
                f"{what}.exports[{exp!r}]" if exp != "default" else what,
                {
                    as_ if outputs == ["out"] else f"{as_}/{o}": Node(f"{id}/{job}") if o == "out" else Output(f"{id}/{job}", o)
                    for as_, (job, outputs) in results.items()
                    for o in outputs
                },
            )
            for exp, results in packed.exports.items()
        }
        if export is not None:
            for exp, results in packed.exports.items():
                for as_, (job, outputs) in results.items():
                    export_ops(STATE.exports, "export", exp, [Output(f"{id}/{job}", o) for o in outputs], stack, f"{id}/{as_}")
    return Nested(what, found)


def _declare_stores(id: str, folder: str, own: str | None, packed: _Packed, stack: Stack) -> None:
    """Where its results may be: its own store, and those it declares. Ours by that name or at that
    place count."""
    label = "".join(c if c.isalnum() or c in "._-" else "-" for c in id)
    stores: list[Store | Remote] = [Store(label, own, None, False, stack)] if own is not None else []
    for s in packed.stores:
        if isinstance(s, Remote):
            stores.append(Remote(f"{label}.{s.name}", s.url, s.keys, s.ssh, stack))
        else:
            stores.append(Store(f"{label}.{s.name}", os.path.normpath(os.path.join(folder, s.path)), s.id, False, stack))

    def at(s: Store | Remote) -> str:
        return s.url if isinstance(s, Remote) else s.path

    there = {at(s) for s in STATE.stores.values()}
    for s in stores:
        if at(s) not in there:
            there.add(at(s))
            STATE.declare_store(s)
    for host, settings in packed.hosts.items():
        STATE.fetch_hosts.setdefault(host, (settings, stack))


class _Import:
    """Declares the nodes of the project in `folder` (really at `root`) below `id`."""

    def __init__(self, id: str, folder: str, root: str, stack: Stack) -> None:
        from . import _core

        self.id, self.folder, self.root, self.stack = id, folder, root, stack
        self.at = os.path.normpath(os.path.join(_core.PROJECT, folder))  # by the path given: it may be a link

    def declare(self, packed: _Packed) -> None:
        for path, text in packed.code.items():
            if (path := self.file(path)) not in linecache.cache:
                linecache.cache[path] = (len(text), None, text.splitlines(True), path)
        for path, name in packed.used.items():
            USED_NODES.setdefault(path, f"{self.id}/{name}")
        STATE.nested_reads |= {f"{self.id}/{r}" for r in packed.reads}
        blocks = _blocks.get()
        theirs: list[NodeDef] = []
        for n in packed.nodes:
            job = n.id
            if job.startswith(SCRIPTS):  # named by its text
                STATE.nodes.setdefault(job, n)
                continue
            n.id = f"{self.id}/{job}"
            if (old := STATE.nodes.get(n.id)) is not None:
                raise XinError(f"xin.nest: {n.id} is taken already\n{old.declared()}\n{where(self.stack, 'nested')}")
            inner = packed.nested.get(job)
            self.move(n, inner)
            if inner is not None:
                n.nested = NestedIn(self.path(inner.project), inner.job, "")
            else:
                n.nested = NestedIn(self.folder, job, "")
            n.theirs, n.blocks = True, blocks
            STATE.nodes[n.id] = n
            for b in blocks:
                b.nodes[n.id] = None
            theirs.append(n)
        STATE.changed()
        for n in theirs:
            assert n.nested is not None
            n.nested = n.nested._replace(recipe=STATE.recipe(n.id))

    def move(self, n: NodeDef, inner: NestedIn | None) -> None:
        """Everything in `n` as our project has it."""
        n.stack = (*self.stack, *self.frames(n.stack))
        n.changes = {k: [self.frames(s) for s in stacks] for k, stacks in n.changes.items()}
        f = n.fields
        if "inputs" in f:
            f["inputs"] = _map_refs(f["inputs"], self.ref)
        if n.kind in BUILDS and "base" in f:
            f["base"] = self.ref(f["base"])
        if n.kind in ("ingest", "reference"):
            f["path"] = self.path(f["path"])
        if "flake" in f:
            f["flake"] = self.flake(f["flake"], inner)
        if "override_inputs" in f:
            f["override_inputs"] = {k: self.flake(v, inner) for k, v in f["override_inputs"].items()}
        if (fork := f.get("fork")) is not None:
            f["fork"] = fork | {"host": f"{self.id}/{fork['host']}"}
        host = n.builder.host if n.builder is not None else None
        STATE.move_parts(n, n, self.ref)
        if isinstance(n.builder, Builder) and host is not None:
            n.builder.host = f"{self.id}/{host}"

    def ref(self, ref: str) -> str:
        return f"{self.id}/{ref[len(_THEIRS) :]}" if ref.startswith(_THEIRS) else ref

    def path(self, path: str) -> str:
        """Its path as ours: its folder, `/`, and just what it has. The lock's keys are made of that
        (`xin_graph::format::Nested`)."""
        return path if path.startswith("/") else f"{self.folder}/{path}"

    def flake(self, url: str, inner: NestedIn | None) -> str:
        """A flake url of its as ours: a local one is a path."""
        scheme = next((s for s in ("path:", "git+file:", "file:") if url.startswith(s)), "")
        at = url[len(scheme) :]
        if at.startswith("/") or not (scheme or at.startswith(".")):
            return url
        if inner is not None and at.startswith(f"./{inner.project}/"):
            at = at[2:]  # so that it starts with the project it is from
        return f"{scheme}{'' if self.folder.startswith('/') else './'}{self.folder}/{at}"

    def file(self, name: str) -> str:
        """A file of its program, by the path our project gives."""
        return self.at + name[len(self.root) :] if name.startswith(self.root + "/") else name

    def frames(self, stack: Stack) -> Stack:
        return tuple(Frame(self.file(f.filename), f.lineno) for f in stack)
