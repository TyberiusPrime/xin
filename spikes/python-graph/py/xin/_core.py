"""Declare, mutate, resolve (D-59): the job-id tree and its rules."""

from __future__ import annotations

import contextlib
import contextvars
import hashlib
import json
import linecache
import os
import re
import sys
from collections.abc import Iterable, Iterator, Mapping, Sequence
from string.templatelib import Interpolation, Template
from typing import TYPE_CHECKING, Any, Literal, NamedTuple, TypedDict, Unpack

if TYPE_CHECKING:
    import asyncio

import _xin  # the host module (Rust)

PROJECT = ""  # set by _run.main

class Frame(NamedTuple):
    filename: str
    lineno: int

    @property
    def line(self) -> str:
        return linecache.getline(self.filename, self.lineno)


type Stack = tuple[Frame, ...]


class XinError(Exception):
    """A mistake in the graph program. The message names the line(s) it comes from."""


# ---------------------------------------------------------------- stacks


def is_user(filename: str) -> bool:
    if not PROJECT or not filename.startswith(PROJECT + "/"):
        return False
    return not filename[len(PROJECT) :].startswith("/.xin/")


def user_stack() -> Stack:
    """The user's frames, outermost first. (Not `traceback`: it costs 10 ms to import.)"""
    out: list[Frame] = []
    f = sys._getframe(1)  # pyright: ignore[reportPrivateUsage]
    while f is not None:
        if is_user(f.f_code.co_filename):
            out.append(Frame(f.f_code.co_filename, f.f_lineno or 0))
        f = f.f_back
    return tuple(reversed(out))


def where(stack: Stack, title: str) -> str:
    if not stack:
        return f"  {title}: (no user code)"
    lines = [f"  {title}:"]
    for f in stack:
        rel = os.path.relpath(f.filename, PROJECT)
        lines.append(f"    {rel}:{f.lineno}" + (f"   {f.line.strip()}" if f.line else ""))
    return "\n".join(lines)


# ---------------------------------------------------------------- references


class Node:
    """A node of the graph, referred to by its job id.

    The reference is resolved when the graph is written, so it sees every later `set`.
    As an input (or in a script, `{node}`) it means the node's output `out`; `node.out("x")`
    picks another one. A node can't be turned into text: `f"{node}"` and `str(node)` are errors,
    use a t-string.
    """

    __slots__ = ("id",)
    id: str
    """The job id, e.g. `"align/s01"`: the node's name (where results appear is up to `results`)."""

    def __init__(self, id: str) -> None:
        self.id = id

    def out(self, name: str) -> Output:
        """The output `name` of this node, as declared in `build(outputs=[...])`."""
        return Output(self.id, name)

    def __truediv__(self, path: str) -> OutputPath:
        """A path inside the output `out`, for `results`: `node / "counts.tsv"`."""
        return OutputPath(self.id, "out", _check_path(path, "a path inside an output"))

    def set(self, *, override: bool = False, **fields: Unpack[Fields]) -> Node:
        """Change fields of this node; takes the keyword arguments of `build`.

        A field that was already given (in `build` or another `set`) can only be changed with
        `override=True`; otherwise it is an error naming both lines. A node whose output was
        `read` can't have its recipe changed any more (resources and placement still can).
        """
        STATE.add_set(self.id, dict(fields), override, user_stack(), exact=True)
        return self

    def __repr__(self) -> str:
        return f"Node({self.id!r})"

    def __str__(self) -> str:
        raise XinError(f"{self!r} can't be turned into text: interpolate it into a t-string")

    def __format__(self, spec: str) -> str:
        raise XinError(f"{self!r} can't be formatted: an f-string? Use a t-string (t\"…\")")


class Output:
    """One named output of a node: `node.out("stats")`. Usable wherever a node is."""

    __slots__ = ("id", "name")
    id: str
    """The node's job id."""
    name: str
    """The output's name."""

    def __init__(self, id: str, name: str) -> None:
        self.id, self.name = id, name

    def __truediv__(self, path: str) -> OutputPath:
        """A path inside this output, for `results`: `node.out("pdf") / "fig2.pdf"`."""
        return OutputPath(self.id, self.name, _check_path(path, "a path inside an output"))

    def __repr__(self) -> str:
        return f"Output({self.id!r}, {self.name!r})"


class OutputPath:
    """A file or directory inside a node's output: `node.out("pdf") / "fig2.pdf"`. Only for
    `results`: a job's input is always a whole output."""

    __slots__ = ("id", "name", "path")
    id: str
    """The node's job id."""
    name: str
    """The output's name."""
    path: str
    """The path inside the output."""

    def __init__(self, id: str, name: str, path: str) -> None:
        self.id, self.name, self.path = id, name, path

    def __truediv__(self, path: str) -> OutputPath:
        """A path further down."""
        return OutputPath(self.id, self.name, f"{self.path}/{_check_path(path, 'a path inside an output')}")

    def __repr__(self) -> str:
        return f"OutputPath({self.id!r}, {self.name!r}, {self.path!r})"

    def __str__(self) -> str:
        raise XinError(f"{self!r} is only for `results`; in a script, write `{{node}}/{self.path}`")

    def __format__(self, spec: str) -> str:
        raise XinError(f"{self!r} is only for `results`; in a script, write `{{node}}/{self.path}`")

    def __eq__(self, other: object) -> bool:
        return isinstance(other, OutputPath) and (self.id, self.name, self.path) == (other.id, other.name, other.path)

    def __hash__(self) -> int:
        return hash((self.id, self.name, self.path))


_PATH = re.compile(r"[A-Za-z0-9._+-]+")


def _check_path(path: str, what: str) -> str:
    """`/`-separated segments of `[A-Za-z0-9._+-]`, no `.`/`..` (as xin checks)."""
    segs = path.split("/")
    if not path or any(s in ("", ".", "..") or not _PATH.fullmatch(s) for s in segs):
        raise XinError(f"{path!r} is not {what}: `/`-separated names of [A-Za-z0-9._+-], no `.` or `..`")
    return path

    def __str__(self) -> str:
        raise XinError(f"{self!r} can't be turned into text: interpolate it into a t-string")

    def __format__(self, spec: str) -> str:
        raise XinError(f"{self!r} can't be formatted: an f-string? Use a t-string (t\"…\")")


class Code:
    """Python code made importable by `use`.

    It can also be a job's input (`{code}` in a script, or `inputs=`): the job then gets
    exactly the files the graph program loaded.
    """

    __slots__ = ("name", "source")
    name: str
    """The module name to `import`."""

    def __init__(self, name: str, source: str | Output) -> None:
        self.name, self.source = name, source

    def _graph_ref(self) -> str:
        if isinstance(self.source, Output):
            return _ref(self.source)
        id = f"code/{self.name}"
        if id not in STATE.nodes:
            STATE.declare(id, "ingest", {"path": self.source}, user_stack(), absolute=True)
        return id

    def __repr__(self) -> str:
        return f"Code({self.name!r})"


type Ref = Node | Output | Code | str
type InputValue = Ref | Sequence[Ref] | Mapping[str, Ref]


def _ref(v: object) -> str:
    match v:
        case Node():
            return v.id
        case Output():
            return f"{v.id}:{v.name}"
        case Code():
            return v._graph_ref()  # pyright: ignore[reportPrivateUsage]
        case str() if v.startswith(("oh_", "/nix/store/")):
            return v
        case OutputPath():
            raise XinError(f"{v!r}: a path inside an output is only for `results`; a job's input is a whole output")
        case Results():
            raise XinError(f"{v!r}: a result tree can't be an input (what it holds depends on which jobs failed)")
        case _:
            raise XinError(f"not a reference: {v!r} (a node, an output, oh_… or /nix/store/…)")


def _input(v: object) -> Any:
    if isinstance(v, (list, tuple)):
        return [_ref(x) for x in v]  # pyright: ignore[reportUnknownVariableType]
    if isinstance(v, Mapping):
        return {str(k): _ref(x) for k, x in v.items()}  # pyright: ignore[reportUnknownVariableType]
    return _ref(v)


def _refs_in(v: Any) -> Iterator[str]:
    if isinstance(v, str):
        yield v
    elif isinstance(v, list):
        for x in v:  # pyright: ignore[reportUnknownVariableType]
            yield from _refs_in(x)
    elif isinstance(v, dict):
        for x in v.values():  # pyright: ignore[reportUnknownVariableType]
            yield from _refs_in(x)


def _job_of(ref: str) -> str | None:
    if ref.startswith(("oh_", "/nix/store/")):
        return None
    return ref.split(":", 1)[0]


# ---------------------------------------------------------------- fields


class Fields(TypedDict, total=False):
    """The keyword arguments of `build`, which `set` can change."""

    script: Template
    argv: Sequence[str]
    inputs: Mapping[str, InputValue]
    outputs: Sequence[str]
    path: Sequence[str | Node | Output]
    env: Mapping[str, str]
    base: Ref
    salt: str
    cpus: int | Literal["all", "exclusive"]
    memory: int | str
    pids: int
    walltime: int | str
    store: str
    group: str
    trace: bool


DRV = ("script", "argv", "base", "inputs", "path", "outputs", "env", "salt")
RESOURCES = ("cpus", "memory", "pids", "walltime")
META = ("store", "group", "trace")


class NodeDef:
    __slots__ = ("also", "fields", "group", "id", "kind", "stack")

    def __init__(self, id: str, kind: str, fields: dict[str, Any], stack: Stack, group: str | None = None) -> None:
        self.id, self.kind, self.fields, self.stack = id, kind, fields, stack
        self.group = group  # the generator's automatic group (from a template's shape)
        self.also: list[Stack] = []  # further, identical declarations

    def declared(self) -> str:
        """Where the node was declared: every place, so a merged declaration stays traceable."""
        return "\n".join([where(self.stack, "declared")] + [where(s, "also declared") for s in self.also])


def _diff(a: NodeDef, b: NodeDef) -> str:
    lines: list[str] = []
    if a.kind != b.kind:
        lines.append(f"    kind: {a.kind} vs {b.kind}")
    fa, fb = dict(a.fields), dict(b.fields)
    if a.group != b.group:
        fa["(template)"], fb["(template)"] = a.group, b.group
    for k in sorted(set(fa) | set(fb)):
        va, vb = fa.get(k, "(not given)"), fb.get(k, "(not given)")
        if va != vb:
            lines.append(f"    {k}: {_short(va)}\n    {' ' * len(k)}  vs {_short(vb)}")
    return "\n".join(lines)


def _short(v: object) -> str:
    r = repr(v)
    return r if len(r) <= 90 else r[:87] + "..."


class SetOp:
    __slots__ = ("fields", "override", "pattern", "rx", "stack", "used")

    def __init__(self, pattern: str, fields: dict[str, Any], override: bool, stack: Stack) -> None:
        self.pattern, self.fields, self.override, self.stack = pattern, fields, override, stack
        self.rx = _glob(pattern)
        self.used = False


def _glob(pattern: str) -> re.Pattern[str]:
    out = ""
    i = 0
    while i < len(pattern):
        if pattern.startswith("**", i):
            out += ".*"
            i += 2
        elif pattern[i] == "*":
            out += "[^/]*"
            i += 1
        elif pattern[i] == "?":
            out += "[^/]"
            i += 1
        else:
            out += re.escape(pattern[i])
            i += 1
    return re.compile(out)


# ---------------------------------------------------------------- the tree


class State:
    def __init__(self) -> None:
        self.nodes: dict[str, NodeDef] = {}
        self.sets: list[SetOp] = []
        self.base: str | None = None
        self.base_stack: Stack = ()
        self.frozen: dict[str, tuple[Any, Stack]] = {}
        self.pending: list[tuple[str, str, str, asyncio.Future[str]]] = []
        self.flush_scheduled = False
        self.modules: dict[str, str] = {}  # name → file or package dir (xin.use)
        self.cache: dict[str, dict[str, Any]] = {}  # effective fields; cleared by every change
        self.trees: dict[str, TreeDef] = {}  # result trees (D-60)
        self.default: tuple[str, Stack] | None = None

    # declaring

    def declare(
        self, id: str, kind: str, fields: dict[str, Any], stack: Stack, *, absolute: bool = False, group: str | None = None
    ) -> Node:
        """Declare a node. Declaring the same job id again with the same fields (as declared, not
        as changed by `set` since) returns the same node; with other fields it is an error."""
        id = id if absolute else absolute_id(id)
        n = NodeDef(id, kind, {k: v for k, v in fields.items() if v is not None}, stack, group)
        if old := self.nodes.get(id):
            if d := _diff(old, n):
                raise XinError(f"{id} is declared twice, differently:\n{d}\n{old.declared()}\n{where(stack, 'again')}")
            old.also.append(stack)
            return Node(id)
        self.check(n, n.fields, [])
        self.nodes[id] = n
        self.cache.clear()
        return Node(id)

    def same_leaves(self) -> list[str]:
        """Leaves with one recipe under several ids: usually a catalog function called inside a
        `under` with a relative id (use `/tools/…`)."""
        seen: dict[str, list[str]] = {}
        for n in self.nodes.values():
            if n.kind != "build":
                key = json.dumps([n.kind, n.fields], sort_keys=True)
                seen.setdefault(key, []).append(n.id)
        return [
            f"warning: one {self.nodes[ids[0]].kind} recipe under {len(ids)} job ids: {', '.join(ids)}"
            + " (called inside `under`? an absolute id starts with `/`)"
            for ids in seen.values()
            if len(ids) > 1
        ]

    def add_set(self, pattern: str, fields: dict[str, Any], override: bool, stack: Stack, *, exact: bool) -> None:
        conv = convert_fields(fields)
        op = SetOp(pattern, conv, override, stack)
        recipe = [k for k in conv if k in DRV or (pattern in self.nodes and self.nodes[pattern].kind != "build")]
        if exact and pattern in self.frozen and recipe:
            raise XinError(
                f"{pattern} can't be changed: it was read before (rule 3: reading freezes)\n"
                f"{where(self.frozen[pattern][1], 'read')}\n{where(stack, 'changed')}"
            )
        self.sets.append(op)
        self.cache.clear()

    # resolving

    def effective(self, n: NodeDef) -> dict[str, Any]:
        if (hit := self.cache.get(n.id)) is not None:
            return hit
        vals = dict(n.fields)
        prov: dict[str, tuple[bool, Stack]] = {k: (False, n.stack) for k in vals}  # first declaration
        ops = [op for op in self.sets if op.rx.fullmatch(n.id)]
        for op in ops:
            op.used = True
            for k, v in op.fields.items():
                if k not in prov:
                    vals[k], prov[k] = v, (op.override, op.stack)
                    continue
                pover, pstack = prov[k]
                if vals[k] == v:
                    if op.override:
                        prov[k] = (True, op.stack)
                elif op.override and not pover:
                    vals[k], prov[k] = v, (True, op.stack)
                elif pover and not op.override:
                    pass
                else:
                    raise XinError(
                        f"{n.id}: {k} is set twice (rule 2; mark one `override=True`)\n"
                        f"{where(pstack, f'{k} = {vals[k]!r}')}\n{where(op.stack, f'{k} = {v!r}')}"
                    )
        if ops:
            self.check(n, vals, ops)
        self.cache[n.id] = vals
        return vals

    def check(self, n: NodeDef, vals: dict[str, Any], ops: list[SetOp]) -> None:
        if n.kind == "build":
            bad = [k for k in vals if k not in DRV + RESOURCES + META]
        else:
            bad = [k for k in vals if k not in KIND_FIELDS[n.kind]]
        try:
            if bad:
                raise ValueError(f"unknown field {bad[0]!r} for a node of kind {n.kind}")
            _xin.check_node(n.id, json.dumps(emit(n, vals)))
        except ValueError as e:
            places = [n.declared()] + [where(op.stack, "changed") for op in ops]
            raise XinError(f"{n.id}: {e}\n" + "\n".join(places)) from None

    def closure(self, roots: list[str]) -> list[str]:
        seen: set[str] = set()
        todo = list(roots)
        while todo:
            id = todo.pop()
            if id in seen:
                continue
            n = self.nodes.get(id)
            if n is None:
                raise XinError(f"{id!r} is used but never declared")
            seen.add(id)
            vals = self.effective(n)
            refs = list(_refs_in(vals.get("inputs", {})))
            if n.kind == "build":
                refs.append(vals.get("base", self.base or ""))
            for r in refs:
                if r and (j := _job_of(r)):
                    if j not in self.nodes:
                        raise XinError(f"{id}: refers to {j!r}, which is never declared\n{n.declared()}")
                    todo.append(j)
        return sorted(seen)

    def graph(self, roots: list[str] | None = None) -> dict[str, Any]:
        ids = self.closure(roots) if roots is not None else sorted(self.nodes)
        nodes = {id: emit(self.nodes[id], self.effective(self.nodes[id])) for id in ids}
        g: dict[str, Any] = {"xin": 1, "nodes": nodes}
        if self.base:
            g["defaults"] = {"drv": {"base": self.base}}
        return g

    def freeze(self, job: str, stack: Stack) -> list[str]:
        ids = self.closure([job])
        for id in ids:
            if id not in self.frozen:
                self.frozen[id] = (emit(self.nodes[id], self.effective(self.nodes[id])), stack)
        return ids

    def resolve(self) -> dict[str, Any]:
        self.closure(sorted(self.nodes))  # every reference must name a declared node
        for id, t in self.trees.items():
            if id in self.nodes:
                raise XinError(f"{id} is both a node and a result tree\n{self.nodes[id].declared()}\n{where(t.stack, 'tree')}")
        trees = {id: t.entries(self) for id, t in sorted(self.trees.items())}
        self._tree_cycles(trees)
        g = self.graph()
        for id, entries in trees.items():
            g["nodes"][id] = {"kind": "tree", "entries": entries}
        if self.default:
            g["default"] = self.default[0]
        for op in self.sets:
            if not op.used:
                raise XinError(f"{op.pattern!r} matches no node\n{where(op.stack, 'set')}")
        for id, (snap, stack) in self.frozen.items():
            if g["nodes"][id]["drv"] != snap["drv"]:  # meta (resources, placement) may still change
                ops = [where(op.stack, "changed") for op in self.sets if op.rx.fullmatch(id)]
                raise XinError(f"{id} was changed after it was read (rule 3)\n{where(stack, 'read')}\n" + "\n".join(ops))
        return g


    def _tree_cycles(self, trees: dict[str, dict[str, str]]) -> None:
        done: set[str] = set()

        def visit(id: str, path: list[str]) -> None:
            if id in path:
                cycle = " -> ".join([*path[path.index(id) :], id])
                raise XinError(f"result trees nest in a cycle: {cycle}\n{where(self.trees[id].stack, id)}")
            if id in done:
                return
            done.add(id)
            for t in trees[id].values():
                if t in trees:
                    visit(t, [*path, id])

        for id in trees:
            visit(id, [])


KIND_FIELDS: dict[str, tuple[str, ...]] = {
    "ingest": ("path",),
    "nix": ("flake", "attr", "expr"),
    "fetch": ("url", "git", "sha256", "unpack", "strip", "rev", "submodules"),
}


def emit(n: NodeDef, vals: dict[str, Any]) -> dict[str, Any]:
    if n.kind != "build":
        return {"kind": n.kind, "drv": dict(sorted(vals.items()))}
    drv = {k: vals[k] for k in DRV if k in vals}
    meta: dict[str, Any] = {k: vals[k] for k in META if k in vals}
    res = {k: vals[k] for k in RESOURCES if k in vals}
    if res:
        meta["resources"] = res
    if "group" not in meta and n.group:
        meta["group"] = n.group
    out: dict[str, Any] = {"kind": "build", "drv": drv}
    if meta:
        out["meta"] = meta
    return out


STATE = State()


# ---------------------------------------------------------------- prefixes (rule 5)

_prefix: contextvars.ContextVar[str] = contextvars.ContextVar("xin_prefix", default="")


def absolute_id(id: str) -> str:
    """`id` under the current prefix (`under`); an id starting with `/` is absolute (for shared nodes such
    as tools, which must be one node wherever they are used)."""
    if id.startswith("/"):
        return id[1:]
    p = _prefix.get()
    return f"{p}/{id}" if p else id


@contextlib.contextmanager
def under(prefix: str) -> Iterator[None]:
    """Put everything declared inside under `prefix/`.

    This is how a library's jobs are used more than once:

        with xin.under("qc/a"):
            qc.qc(reads_a)      # declares qc/a/count, qc/a/summary
        xin.tree["qc/*/count"].set(cpus=2)

    Job ids given to `build`, `node` and `tree[...]` inside are relative to the prefix, unless
    they start with `/`. `under` nests.
    """
    tok = _prefix.set(absolute_id(prefix))
    try:
        yield
    finally:
        _prefix.reset(tok)


class Selection:
    """The nodes a `tree[...]` pattern matches."""

    __slots__ = ("pattern",)
    pattern: str
    """The pattern, with the current prefix (`under`)."""

    def __init__(self, pattern: str) -> None:
        self.pattern = pattern

    def set(self, *, override: bool = False, **fields: Unpack[Fields]) -> None:
        """Change fields of every matching node; takes the keyword arguments of `build`.

        The pattern is matched when the graph is written, so nodes declared later are included.
        A pattern that matches nothing is an error. As for `Node.set`, changing a field that is
        already given needs `override=True`.
        """
        exact = not any(c in self.pattern for c in "*?")
        STATE.add_set(self.pattern, dict(fields), override, user_stack(), exact=exact)


class Tree:
    """All nodes, by job id: `tree["align/*"]`. Use the instance `xin.tree`."""

    def __getitem__(self, pattern: str) -> Selection:
        """Select by job id: `*` matches within one segment, `**` across segments, `?` one
        character. Relative to the current `under`."""
        return Selection(absolute_id(pattern))


tree = Tree()


# ---------------------------------------------------------------- result trees (D-60)


type Entry = Node | Output | OutputPath | Results | str


class TreeOp:
    __slots__ = ("args", "op", "stack")

    def __init__(self, op: str, args: tuple[Any, ...], stack: Stack) -> None:
        self.op, self.args, self.stack = op, args, stack


class TreeDef:
    __slots__ = ("also", "id", "ops", "stack")

    def __init__(self, id: str, stack: Stack) -> None:
        self.id, self.stack = id, stack
        self.ops: list[TreeOp] = []
        self.also: list[Stack] = []

    def entries(self, state: State) -> dict[str, str]:
        """Apply the operations in order: path → target, checked as xin checks them."""
        out: dict[str, tuple[str, Stack]] = {}
        here = f"result tree {self.id}"

        def put(path: str, target: str, stack: Stack) -> None:
            old = out.get(path)
            if old and old[0] != target:
                raise XinError(f"{here}: {path!r} is given twice, differently ({old[0]} vs {target})\n{where(old[1], 'first')}\n{where(stack, 'again')}")
            out[path] = (target, stack)

        for op in self.ops:
            match op.op:
                case "add":
                    path, target = op.args
                    put(path, _entry(state, target, op.stack, here), op.stack)
                case "jobs":
                    (sel,) = op.args
                    ids = _select(state, sel, op.stack)
                    for id in ids:
                        n = state.nodes[id]
                        outs = state.effective(n).get("outputs", ["out"]) if n.kind == "build" else ["out"]
                        for o in outs:
                            put(f"{id}/{o}", id if o == "out" else f"{id}:{o}", op.stack)
                case _:
                    old, new = op.args
                    moved = {p: v for p, v in out.items() if p == old or p.startswith(old + "/")}
                    if not moved:
                        raise XinError(f"{here}: rename {old!r}: no entry is there (or below)\n{where(op.stack, 'renamed')}")
                    for p in moved:
                        del out[p]
                    for p, (t, st) in moved.items():
                        put(new + p[len(old) :], t, st)
        paths = set(out)
        for p, (_, st) in sorted(out.items()):
            parent = p
            while "/" in parent:
                parent = parent.rsplit("/", 1)[0]
                if parent in paths:
                    raise XinError(
                        f"{here}: {p!r} lies inside {parent!r}, which is an entry of its own (a link can't hold entries)\n"
                        f"{where(out[parent][1], parent)}\n{where(st, p)}"
                    )
        return {p: t for p, (t, _) in sorted(out.items())}


def _entry(state: State, v: object, stack: Stack, here: str) -> str:
    """A tree entry's target, as the graph writes it; nodes must be declared, outputs exist."""
    match v:
        case Results():
            if v.id not in state.trees:
                raise XinError(f"{here}: no result tree {v.id!r}\n{where(stack, 'added')}")
            return v.id
        case str() if v.startswith(("oh_", "/nix/store/")):
            return v
        case Node() | Output() | OutputPath():
            n = state.nodes.get(v.id)
            if n is None:
                raise XinError(f"{here}: {v.id!r} is never declared\n{where(stack, 'added')}")
            name = "out" if isinstance(v, Node) else v.name
            outs = state.effective(n).get("outputs", ["out"]) if n.kind == "build" else ["out"]
            if name not in outs:
                raise XinError(f"{here}: {v.id} has no output {name!r} (it has: {', '.join(outs)})\n{where(stack, 'added')}")
            ref = v.id if name == "out" and not isinstance(v, OutputPath) else f"{v.id}:{name}"
            return f"{ref}/{v.path}" if isinstance(v, OutputPath) else ref
        case _:
            raise XinError(f"{here}: not something a result tree can hold: {v!r}\n{where(stack, 'added')}")


def _select(state: State, sel: object, stack: Stack) -> list[str]:
    match sel:
        case Selection():
            rx = _glob(sel.pattern)
            ids = [id for id in sorted(state.nodes) if rx.fullmatch(id)]
            if not ids:
                raise XinError(f"{sel.pattern!r} matches no node\n{where(stack, 'add_jobs')}")
            return ids
        case Node():
            return [sel.id]
        case _ if isinstance(sel, Iterable):
            out: list[str] = []
            for n in sel:  # pyright: ignore[reportUnknownVariableType]
                if not isinstance(n, Node):
                    raise XinError(f"add_jobs takes nodes, not {n!r}\n{where(stack, 'add_jobs')}")
                out.append(n.id)
            return out
        case _:
            raise XinError(f"add_jobs takes `xin.tree[...]`, a node or nodes, not {sel!r}\n{where(stack, 'add_jobs')}")


class Results:
    """A result tree (D-60): what a view of the results shows, and where.

    Its entries map paths in the view to nodes, outputs, paths inside outputs
    (`node.out("pdf") / "fig2.pdf"`) or other result trees (a subdirectory). `xin build` builds
    the default tree (`xin.default`) and only what it reaches, into `xin-results/`;
    `xin build <tree id>` builds another one, into `xin-results-<tree id>/`.
    """

    __slots__ = ("id",)
    id: str
    """The tree's id (the namespace of job ids)."""

    def __init__(self, id: str) -> None:
        self.id = id

    def add(self, path: str, target: Entry) -> Results:
        """Link `target` at `path`: a node (its output `out`), an output, a path inside an
        output, another `Results` (as a subdirectory), or an `oh_…`/`/nix/store/…` literal.
        The same path twice is an error unless the target is the same; so is a path inside
        another entry's."""
        STATE.trees[self.id].ops.append(TreeOp("add", (_check_path(path, "a path in a view"), target), user_stack()))
        return self

    def add_jobs(self, nodes: Selection | Node | Iterable[Node]) -> Results:
        """Add jobs the way `xin build <job id>` shows them: each output at `<job id>/<output>`.
        `xin.tree["qc/*"]` is matched when the graph is written; matching nothing is an error."""
        STATE.trees[self.id].ops.append(TreeOp("jobs", (nodes,), user_stack()))
        return self

    def rename(self, old: str, new: str) -> Results:
        """Move the entry at `old`, and every entry below it, to `new`: `rename("qc", "fastqc")`.
        Applies to what was added before; naming no entry is an error."""
        op = TreeOp("rename", (_check_path(old, "a path in a view"), _check_path(new, "a path in a view")), user_stack())
        STATE.trees[self.id].ops.append(op)
        return self

    def __repr__(self) -> str:
        return f"Results({self.id!r})"


def results(id: str, entries: Mapping[str, Entry] | None = None) -> Results:
    """Declare a result tree, with `entries` (path → target, as for `Results.add`).

    Declaring the same id again returns the same tree, so functions can add to it.

        paper = xin.results("/results/paper", {"fig2.pdf": plot.out("pdf") / "fig2.pdf"})
        paper.add_jobs(xin.tree["qc/*"]).rename("qc", "quality")
        xin.default(paper)
    """
    stack = user_stack()
    id = absolute_id(id)
    if id in STATE.trees:
        STATE.trees[id].also.append(stack)
    else:
        STATE.trees[id] = TreeDef(id, stack)
    r = Results(id)
    for path, target in (entries or {}).items():
        STATE.trees[id].ops.append(TreeOp("add", (_check_path(path, "a path in a view"), target), stack))
    return r


def default(tree: Results) -> None:
    """Make `tree` what `xin build` builds without targets, in `xin-results/`. At most once;
    without it, the default view holds the sinks (jobs nothing else uses) at
    `<job id>/<output>`."""
    stack = user_stack()
    if STATE.default:
        raise XinError(f"the default tree is set twice\n{where(STATE.default[1], 'first')}\n{where(stack, 'again')}")
    STATE.default = (tree.id, stack)


def node(path: str) -> Node:
    """A reference to the node with this job id, which may be declared later.

    Relative to the current `under`. Referring to a node that is never declared is an error
    when the graph is written.
    """
    return Node(absolute_id(path))


# ---------------------------------------------------------------- templates


def _name(expr: str) -> str:
    if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", expr):
        return expr
    return re.sub(r"[^A-Za-z0-9_]+", "_", expr).strip("_") or "x"


def dedent(s: str) -> str:
    if s.startswith("\n"):
        s = s[1:]
    lines = s.split("\n")
    ind = min((len(ln) - len(ln.lstrip(" \t")) for ln in lines if ln.strip()), default=0)
    return "\n".join(ln[ind:].rstrip() for ln in lines).strip("\n") + "\n"


def _is_ref(v: object) -> bool:
    if isinstance(v, (Node, Output, Code)):
        return True
    if isinstance(v, (list, tuple)) and v:
        return all(isinstance(x, (Node, Output, Code)) for x in v)  # pyright: ignore[reportUnknownVariableType]
    if isinstance(v, Mapping) and v:
        return all(isinstance(x, (Node, Output, Code)) for x in v.values())  # pyright: ignore[reportUnknownVariableType]
    return False


def render(t: Template, inputs: dict[str, Any], env: dict[str, str]) -> tuple[str, str]:
    """A script template → (script text, shape). Nodes and outputs become inputs (`$in_<name>`),
    `{v:env}` goes through the environment (`"$p_<name>"`), other values are inserted as text."""
    parts: list[str] = []
    subst: list[str] = []
    shape: list[str] = []
    for item in t:
        if isinstance(item, str):
            parts.append(item)
            shape.append(item)
            continue
        assert isinstance(item, Interpolation)
        v, spec = item.value, item.format_spec
        if isinstance(v, (OutputPath, Results)):
            raise XinError(f"{{{item.expression}}}: {v!r} can't be a job's input; a script gets whole outputs (`{{node}}/path`)")
        if _is_ref(v) or spec == "labels":
            if item.conversion:
                raise XinError(f"{{{item.expression}!{item.conversion}}}: a node can't be converted")
            want = _input(v)
            name = _name(item.expression)
            if name in inputs and inputs[name] != want and isinstance(want, str):
                # The same expression with another value (a template built in a loop): name the
                # input after the job it refers to.
                name = _name(want.split(":")[0].rsplit("/", 1)[-1])
            base, i = name, 2
            while name in inputs and inputs[name] != want:
                name, i = f"{base}_{i}", i + 1
            inputs[name] = want
            if spec == "labels":
                text = f"$in_{name}_labels"
            elif spec == "":
                text = f"$in_{name}"
            else:
                raise XinError(f"{{{item.expression}:{spec}}}: a node takes no format spec but `labels`")
            shape.append(f"<in:{name}:{spec}>")
        elif spec == "env":
            name = "p_" + _name(item.expression)
            val = v if isinstance(v, str) else repr(v) if item.conversion == "r" else str(v)
            if name in env and env[name] != val:
                raise XinError(f"{{{item.expression}:env}} has two values in one script")
            env[name] = val
            text = f'"${name}"'
            shape.append(f"<env:{name}>")
        else:
            conv = {"r": repr, "s": str, "a": ascii}.get(item.conversion or "", lambda x: x)
            text = format(conv(v), spec)
            shape.append("<text>")
        parts.append(f"\x00{len(subst)}\x00")
        subst.append(text)
    script = dedent("".join(parts))
    script = re.sub(r"\x00(\d+)\x00", lambda m: subst[int(m.group(1))], script)
    return script, "\x00".join(shape)


def convert_fields(fields: dict[str, Any]) -> dict[str, Any]:
    """User values → graph values (references to strings). Templates are rendered by `build`."""
    out: dict[str, Any] = {}
    for k, v in fields.items():
        if v is None:
            continue
        if k == "script":
            if not isinstance(v, Template):
                raise XinError(
                    "script must be a t-string (t\"…\", rt\"\"\"…\"\"\"), not "
                    + type(v).__name__  # pyright: ignore[reportUnknownArgumentType, reportUnknownMemberType]
                )
            out[k] = v
        elif k == "inputs":
            out[k] = {str(name): _input(x) for name, x in v.items()}
        elif k == "base":
            out[k] = _ref(v)
        elif k in ("argv", "outputs"):
            out[k] = [str(x) for x in v]
        elif k == "env":
            out[k] = {str(a): str(b) for a, b in v.items()}
        else:
            out[k] = v
    return out


def build_node(id: str, fields: dict[str, Any], stack: Stack) -> Node:
    conv = convert_fields(fields)
    inputs: dict[str, Any] = dict(conv.get("inputs", {}))
    env: dict[str, str] = dict(conv.get("env", {}))
    group = None
    if isinstance(t := conv.get("script"), Template):
        script, shape = render(t, inputs, env)
        conv["script"] = script
        # The script text changes with plain values, so D-53's own automatic group would split
        # a parameterized job; the template's shape doesn't.
        # The id as declared, without the prefix: a library's jobs are alike under any prefix.
        rel = id.lstrip("/")
        parent = rel.rsplit("/", 1)[0] if "/" in rel else "t"
        h = hashlib.sha256((shape + "\x01" + ",".join(sorted(inputs))).encode()).hexdigest()[:12]
        group = f"{parent}/t-{h}"
    if "path" in conv:
        names: list[str] = []
        for p in conv["path"]:
            if isinstance(p, str):
                names.append(p)
                continue
            r = _ref(p)
            hit = [k for k, v in inputs.items() if v == r]
            if not hit:
                hit = [_name(r.split("/")[-1].split(":")[0])]
                inputs[hit[0]] = r
            names.append(hit[0])
        conv["path"] = names
    if inputs:
        conv["inputs"] = inputs
    if env:
        conv["env"] = env
    return STATE.declare(id, "build", conv, stack, group=group)
