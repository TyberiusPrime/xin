"""Declare, mutate, resolve (D-59): the job-id tree and its rules."""

from __future__ import annotations

import builtins
import contextlib
import contextvars
import difflib
import hashlib
import inspect
import json
import linecache
import os
import re
import sys
from collections.abc import Callable, Generator, Iterator, Mapping, Sequence
from string.templatelib import Interpolation, Template
from typing import TYPE_CHECKING, Any, Literal, NamedTuple, TypedDict, Unpack

if TYPE_CHECKING:
    import asyncio

import _xin  # the host module (Rust)

PROJECT = ""  # set by _run.main
SHOWN = ""
"""Of a project nested in another (D-205): its folder there, which people see its files in."""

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


USED_NODES: dict[str, str] = {}
"""Code loaded with `xin.use(<node>)`: the output's path (in a store) → its name for people, the
job id (`<job>:<output>` for another output than `out`). Its frames are the user's too."""
USED_OUTPUTS: dict[str, Node | Output] = {}
"""The same paths → the node or output itself, for `xin.here` in its code (D-162)."""


def _used_node(filename: str) -> tuple[str, str] | None:
    for root, name in USED_NODES.items():
        if filename == root or filename.startswith(root + "/"):
            return root, name
    return None


class Read[T]:
    """A question to xin about a node's output, to await: from `xin.read`, `node.version`, ….

    It is asked when it is made, so reads made before any is awaited are sent together. Awaited for
    its answer; one never awaited is reported when the program ends, one put into a script or
    field is an error."""

    __slots__ = ("awaited", "fut", "post", "stack", "what")

    def __init__(self, fut: asyncio.Future[Any], stack: Stack, what: str, post: Callable[[Any], T]) -> None:
        self.fut, self.stack, self.what, self.post, self.awaited = fut, stack, what, post, False

    def __await__(self) -> Generator[Any, None, T]:
        self.awaited = True
        return self._answer().__await__()

    async def _answer(self) -> T:
        try:
            return self.post(await self.fut)
        except XinError as e:
            raise XinError(f"{e}\n{where(self.stack, 'read')}") from None

    def __repr__(self) -> str:
        return self.what

    def __str__(self) -> str:
        raise XinError(f"{self.what} is a read that wasn't awaited: write `await {self.what}`\n{where(self.stack, 'asked')}")

    def __format__(self, spec: str) -> str:
        return self.__str__()

    def __bool__(self) -> bool:
        raise XinError(f"{self.what} is a read that wasn't awaited (always true): write `await {self.what}`\n{where(self.stack, 'asked')}")


def start_read[T](target: Node | Output, path: str, mode: str, stack: Stack, what: str, post: Callable[[Any], T]) -> Read[T]:
    """Ask the parent about a node's output (`mode`: `read`, `ls`, or `real`: where it really
    is): sent when the program next waits, answered when its job is done (D-67, D-139)."""
    import asyncio

    try:
        loop = asyncio.get_running_loop()
    except RuntimeError:
        raise XinError(f"{what}: reads are awaited, in `async def main()` (or code it calls)\n{where(stack, 'asked')}") from None
    if isinstance(target, Node):
        job, out = target.id, "out"
    elif isinstance(target, Output):  # pyright: ignore[reportUnnecessaryIsInstance]
        job, out = target.id, target.name
    else:
        raise XinError(f"{what}: expected a node or an output, not {target!r}\n{where(stack, 'asked')}")
    if mode == "read" and path == "" and (one := literal_file(target)) is not None:
        path = one  # D-85: a literal with one file is that file
    STATE.freeze(job, stack)
    fut: asyncio.Future[Any] = loop.create_future()
    STATE.pending.append((job, out, path, mode, fut))
    if not STATE.flush_scheduled:
        STATE.flush_scheduled = True
        from . import _check  # pyright: ignore[reportPrivateUsage]

        loop.call_soon(_check, loop)
    r = Read(fut, stack, what, post)
    STATE.reads.append(r)
    return r


def source_is_file(path: str) -> bool:
    """Whether the project's `path` is a file (asked of the parent, who sees the project, D-117);
    `False` if it isn't there."""
    reply = json.loads(_xin.request(json.dumps({"t": "source", "path": path})))
    return reply.get("file") is True


def unawaited(v: object, at: str) -> None:
    """Raise if `v` (or a list, dict or t-string in it) holds something to await: a forgotten
    `await` would put `<coroutine object …>` into the graph."""
    if isinstance(v, Read):
        r: Read[Any] = v  # pyright: ignore[reportUnknownVariableType]
        raise XinError(f"{at} is {r.what}, a read that wasn't awaited: write `await {r.what}`\n{where(r.stack, 'asked')}")
    if isinstance(v, (str, bytes, int, float, Node, Output, SubPath)):
        return
    if inspect.isawaitable(v):
        name = getattr(v, "__qualname__", type(v).__name__)
        raise XinError(f"{at} is {name}(…), which wasn't awaited: write `await {name}(…)`")
    if isinstance(v, Template):
        for item in v.interpolations:
            unawaited(item.value, f"{at} {{{item.expression}}}")
    elif isinstance(v, (list, tuple, set, frozenset)):
        for x in v:  # pyright: ignore[reportUnknownVariableType]
            unawaited(x, at)
    elif isinstance(v, Mapping):
        for x in v.values():  # pyright: ignore[reportUnknownVariableType]
            unawaited(x, at)


_IS_USER: dict[str, bool] = {}
"""`is_user` by filename: asked for every frame of every declaration. Valid while `USED_NODES`
has as many entries (it only grows) and the project is the same: `_IS_USER_FOR`."""
_IS_USER_FOR: tuple[int, str] = (0, "")


def is_user(filename: str) -> bool:
    global _IS_USER_FOR
    if (len(USED_NODES), PROJECT) != _IS_USER_FOR:
        _IS_USER.clear()
        _IS_USER_FOR = (len(USED_NODES), PROJECT)
    hit = _IS_USER.get(filename)
    if hit is None:
        hit = _IS_USER[filename] = _is_user(filename)
    return hit


def _is_user(filename: str) -> bool:
    if _used_node(filename) is not None:
        return True
    if not PROJECT or not filename.startswith(PROJECT + "/"):
        return False
    return not filename[len(PROJECT) :].startswith("/.xin/")


def here_of(filename: str, sub: str) -> Here:
    """`xin.here(sub)` written in `filename` (D-162)."""
    if not isinstance(sub, str) or sub.startswith("/"):  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(f"xin.here: want a path relative to this file, not {sub!r}\n{where(user_stack(), 'asked')}")
    if (hit := _used_node(filename)) is not None:
        root, name = hit
        at = USED_OUTPUTS[root]
        if filename == root:
            raise XinError(f"xin.here({sub!r}): the code is {name}, one file: nothing is next to it\n{where(user_stack(), 'asked')}")
        rel = os.path.normpath(os.path.join(os.path.dirname(filename[len(root) + 1 :]), sub))
        if rel == ".." or rel.startswith("../"):
            raise XinError(f"xin.here({sub!r}) leaves the output of {at!r}, which the code is in\n{where(user_stack(), 'asked')}")
        return Here(at, "" if rel == "." else rel)
    if not is_user(filename):
        raise XinError(f"xin.here: {filename} is neither a file of the project nor code from a node\n{where(user_stack(), 'asked')}")
    return Here(None, os.path.normpath(os.path.join(os.path.relpath(os.path.dirname(filename), PROJECT), sub)))


def show_path(filename: str) -> str:
    """A file of the program for people: relative to the project, or, for code from a node
    (`xin.use(<node>)`), below its job id: `xinkit/uv2nix.py`."""
    if (hit := _used_node(filename)) is not None:
        root, name = hit
        return name + filename[len(root) :]
    return os.path.normpath(os.path.join(SHOWN, os.path.relpath(filename, PROJECT)))


def user_stack() -> Stack:
    """The user's frames, outermost first. (Not `traceback`: it costs 10 ms to import.)"""
    out: list[Frame] = []
    f = sys._getframe(1)  # pyright: ignore[reportPrivateUsage]
    while f is not None:
        if is_user(f.f_code.co_filename):
            out.append(Frame(f.f_code.co_filename, f.f_lineno or 0))
        f = f.f_back
    return tuple(reversed(out))


PROGRAM = ""
"""The graph program's file (`xinfile.py`), set by `_run.main`."""

_caller: contextvars.ContextVar[tuple[str, ...]] = contextvars.ContextVar("xin_caller", default=())
"""In an asyncio task: `code_chain` where it was started, which its own stack doesn't show."""


def code_chain() -> tuple[str, ...]:
    """Whose code is running, from the program (`""`) inwards: the modules loaded with `xin.use` the
    call goes through. Coming back to one is being there again."""
    chain = list(_caller.get())
    for f in user_stack():
        unit = _unit(f.filename)
        if unit in chain:
            del chain[chain.index(unit) + 1 :]
        else:
            chain.append(unit)
    return tuple(chain)


def _unit(filename: str) -> str:
    if filename == PROGRAM:
        return ""
    locs = [loc for loc in STATE.modules.values() if filename == loc or filename.startswith(loc + "/")]
    return max(locs, key=len, default=filename)


def code_level() -> int:
    """How far from the program the running code is: 0 is the program itself, 1 a library it uses,
    2 one which that library uses. The smaller wins (D-200)."""
    return sum(unit != "" for unit in code_chain())


def current_task() -> object:
    """The running asyncio task, if any (asyncio is only imported when the program has a `main`)."""
    if (asyncio_ := sys.modules.get("asyncio")) is None:
        return None
    try:
        return asyncio_.current_task()
    except RuntimeError:  # no loop runs
        return None


def place(stack: Stack) -> str:
    """The line itself, without its callers: `lib/qc.py:12`."""
    return f"{show_path(stack[-1].filename)}:{stack[-1].lineno}" if stack else "?"


def where(stack: Stack, title: str) -> str:
    if not stack:
        return f"  {title}: (no user code)"
    lines = [f"  {title}:"]
    for f in stack:
        rel = show_path(f.filename)
        lines.append(f"    {rel}:{f.lineno}" + (f"   {f.line.strip()}" if f.line else ""))
    return "\n".join(lines)


# ---------------------------------------------------------------- references


class Node:
    """A node of the graph, referred to by its job id.

    ```python
    sh.build("sort", script=t"{samtools}/bin/samtools sort {bam / 'a.bam'} > b.bam")
    ```

    As an input (or in a script, `{node}`) it means the node's output `out`; `node.out("x")`
    picks another one, `node / "a.bam"` a path inside it (`Node.path`). The reference is resolved
    when the graph is written, so it sees every later `set`. A node can't be turned into text:
    `f"{node}"` and `str(node)` are errors, use a t-string.

    A library may subclass it to return a node with more to it (xinkit's environments keep
    their date and packages): a subclass is a node everywhere one is taken. Give it `__slots__`
    and call `super().__init__(id)`.
    """

    __slots__ = ("id",)
    id: str
    """The job id, e.g. `"align/s01"`: the node's name, and where it appears when exported."""

    def __init__(self, id: str) -> None:
        self.id = id

    def out(self, name: str) -> Output:
        """The output `name` of this node, as declared in `build(outputs=[...])`."""
        return Output(self.id, name)

    @property
    def version(self) -> Read[str]:
        """The version of a `nix` node's package, from its store path's name as Nix splits it
        (`builtins.parseDrvName`): `"3.13.11"` for `/nix/store/…-python3-3.13.11`. Awaited, as a
        read is (the node is resolved first): `v = await python.version`."""
        return nix_version(self, user_stack())

    def path(self, sub: str) -> SubPath:
        """The path `sub` inside the output `out`, for scripts; shorter: `tools / "bin/perl"`.

        `perl = tools.path("bin/perl")`, then `t"{perl} -pe …"` gives `$in_perl/bin/perl`. The job
        still gets the whole output."""
        return SubPath(self, sub)

    def __truediv__(self, sub: str) -> SubPath:
        """`node / "bin/perl"` is `node.path("bin/perl")` (D-123): `t"cp {data / name} ."` for
        each `name` in `await xin.read_dir(data)`."""
        if not isinstance(sub, str):  # pyright: ignore[reportUnnecessaryIsInstance]
            return NotImplemented
        return SubPath(self, sub)

    def builder(self, sub: str, *, lang: str | None = None, base: Base | None = None) -> Builder:
        """The interpreter at `sub` in the output `out` (`python.builder("bin/python3")`), to run
        scripts in its language: `py.build("stats", script=t"…")`. The language comes
        from the program's name (python*, Rscript, perl*, sh/bash/dash/zsh) or `lang`. `base`:
        the base environment of its jobs (unless a job gives its own), so a library's builder
        carries everything its jobs need."""
        return Builder(SubPath(self, sub), lang, base)

    def export(self, export: Export = True, *, name: str | None = None) -> Node:
        """Add this node to an export, as `export=` where it is declared does (`Export`): `True`
        its `out` to `default`, `"tools"` to `tools`, `{"out": True, "dev": True}` those outputs
        to `default`, `False` nothing. The node, for chaining:
        `tool = nixpkgs.pkg("samtools").export()`.

        `name` is the result's name, its job id if not given: `count.export(name="counts")` is
        `results/counts`, whatever the job is called and however it is renamed. Like an id, it is
        below the current `under`. One export can't have two jobs under one name."""
        return export_as(self, export, name)

    def set(self, **fields: Unpack[Fields]) -> Node:
        """Change fields of this node; takes the keyword arguments of `build` (of a fetch:
        `ephemeral` and `store`).

        ```python
        count.set(memory="8G", env=lambda old: old | {"LC_ALL": "C"})
        ```

        A value may be a function, which gets the field as it is and returns the new one: `env`,
        `inputs` and `path` as a dict or list (empty if the job has none), without what the script
        itself brings in; other fields as given, or `None`. Not for `script` and `args`.

        The change wins over what the job was declared with. Of several, the project's
        (`xinfile.py`) wins over a library's, and a job named by its id over a pattern;
        otherwise two different values are an error naming both lines.

        A node whose output was `read` can't have its recipe changed any more (resources and
        placement still can). The node, for chaining.
        """
        STATE.add_set(self.id, dict(fields), user_stack(), exact=True)
        return self

    def replace(self, old: Ref, new: Ref) -> Node:
        """Make this job use `new` wherever it uses `old`: in its script, `args`, `path`, `inputs` and
        `base`. The job keeps its id, and what uses it sees the new result.

        ```python
        xin.node("qc/a/count").replace(samtools, old_samtools)
        ```

        A node stands for all its outputs (`old:dev` becomes `new:dev`), `old.out("dev")` for that one.
        Paths inside it stay: `{old / "bin/x"}` becomes `new`'s `bin/x`. `new` and what it needs keep
        using `old`, so `new` may be made from it.

        A job that doesn't use `old` is an error, and so is one whose output was `read` already.
        `xin.tree[…].replace` does it for many jobs. The node, for chaining.
        """
        STATE.add_replace(self.id, old, new, user_stack(), exact=True)
        return self

    def clone(self, id: str) -> Node:
        """A copy of this job under the job id `id`, to change while the original stays:

        ```python
        old = count.clone("count_old")
        old.replace(samtools, old_samtools)
        ```

        The copy is of the job as it is now, with every `set` and `replace` made so far; what
        happens to the original later doesn't reach it. Afterwards it is a job like any other:
        `set`, `replace` and patterns written later change it too. It is in no export.

        `id` is relative to the current `under`, as where a job is declared. The new node; a plain
        one also if this one's class is a library's. `xin.tree["qc/**"].clone` copies a whole
        group of jobs.
        """
        stack = user_stack()
        new = _clone_id(id, f"{self!r}.clone", stack)
        STATE.clone({self.id: new}, stack)
        return Node(new)

    def __eq__(self, other: object) -> bool:
        """Two references to the same job are equal: `[t for t in path if t != samtools]`."""
        return self.id == other.id if isinstance(other, Node) else NotImplemented

    def __hash__(self) -> int:
        return hash(self.id)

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

    def path(self, sub: str) -> SubPath:
        """A path inside this output, for scripts; see `Node.path`."""
        return SubPath(self, sub)

    def __truediv__(self, sub: str) -> SubPath:
        """`output / "a/b"` is `output.path("a/b")`."""
        if not isinstance(sub, str):  # pyright: ignore[reportUnnecessaryIsInstance]
            return NotImplemented
        return SubPath(self, sub)

    def builder(self, sub: str, *, lang: str | None = None, base: Base | None = None) -> Builder:
        """The interpreter at `sub` in this output; see `Node.builder`."""
        return Builder(SubPath(self, sub), lang, base)

    def export(self, export: Export = True, *, name: str | None = None) -> Output:
        """Add this output to an export: `True` to `default`, `"figures"` to `figures`, `False`
        nothing; see `Node.export`, also for `name`."""
        export_as(self, export, name)
        return self

    def __eq__(self, other: object) -> bool:
        return (self.id, self.name) == (other.id, other.name) if isinstance(other, Output) else NotImplemented

    def __hash__(self) -> int:
        return hash((self.id, self.name))

    def __repr__(self) -> str:
        return f"Output({self.id!r}, {self.name!r})"


class SubPath:
    """A path inside an output: `node / "bin/perl"`, or `node.path("bin/perl")`. Only for scripts.

    In a script it becomes `$in_<name>/bin/perl`; the job's input is the whole output, so its
    identity doesn't depend on which paths the script names (the script text does)."""

    __slots__ = ("of", "sub")
    of: Node | Output
    """The node or output the path is in."""
    sub: str
    """The relative path, e.g. `"bin/perl"`."""

    def __init__(self, of: Node | Output, sub: str) -> None:
        parts = sub.removesuffix("/").split("/")  # a trailing "/" is kept: `{d}foo` stays d/foo
        if any(p in ("", ".", "..") for p in parts):
            raise XinError(f"{of!r}.path({sub!r}): want a relative path without '.', '..' or '//'")
        if not re.fullmatch(r"[A-Za-z0-9._+@%=,:/-]+", sub):
            raise XinError(f"{of!r}.path({sub!r}): only letters, digits and ._+@%=,:-/ (it goes into a script unquoted)")
        if (isinstance(of, Node) or of.name == "out") and (name := file_name(of.id)) is not None:
            raise XinError(f"{of!r}.path({sub!r}): {of!r} is a file, {name}: there is nothing inside it; use it as it is")
        self.of, self.sub = of, sub

    def __truediv__(self, sub: str) -> SubPath:
        """A path further down: `node / "a" / "b"` is `node.path("a/b")`."""
        if not isinstance(sub, str):  # pyright: ignore[reportUnnecessaryIsInstance]
            return NotImplemented
        return SubPath(self.of, self.sub.removesuffix("/") + "/" + sub)

    def __repr__(self) -> str:
        return f"{self.of!r}.path({self.sub!r})"

    def __str__(self) -> str:
        raise XinError(f"{self!r} can't be turned into text: interpolate it into a t-string")

    def __format__(self, spec: str) -> str:
        raise XinError(f"{self!r} can't be formatted: an f-string? Use a t-string (t\"…\")")


class Here(os.PathLike[str]):
    """A path next to the code that wrote it, from `xin.here`.

    In a project file it is the project's path (relative to its root, what `os.fspath` gives); in
    code from a node (`xin.use(<node>)`) it is a path in that node's output (`at`), as `xin.ingest`
    and `xin.reference` take it."""

    __slots__ = ("at", "sub")
    at: Node | Output | None
    """The node or output the code came from, or None for a project file."""
    sub: str
    """The path: relative to the project's root, or inside `at` ("" for all of it)."""

    def __init__(self, at: Node | Output | None, sub: str) -> None:
        self.at, self.sub = at, sub

    def __fspath__(self) -> str:
        if self.at is not None:
            raise XinError(
                f"{self!r} is in the output of {self.at!r}, not a file of the project: pass it to "
                "xin.ingest (the path in that output, for scripts) or use the node itself"
            )
        return self.sub

    def __truediv__(self, sub: str) -> Here:
        """A path further down: `xin.here("data") / "a.fq"`."""
        if not isinstance(sub, str):  # pyright: ignore[reportUnnecessaryIsInstance]
            return NotImplemented
        return Here(self.at, f"{self.sub}/{sub}" if self.sub else sub)

    def __repr__(self) -> str:
        return f"xin.here({self.sub!r})" if self.at is None else f"xin.here({self.at!r}, {self.sub!r})"

    def __str__(self) -> str:
        return self.__fspath__()


def no_here(v: object, at: str) -> None:
    """Refuse a `xin.here` (D-162), alone or in a list or dict, where text goes to a job: it is
    a path next to the program's code, which the job doesn't see. `str` of it would put that
    path into the script; the job gets the file only through a node."""
    if isinstance(v, Here):
        raise XinError(
            f"{at} is {v!r}, a path next to the code: a job doesn't see it. Hand it the file as a node: "
            f"xin.ingest(xin.here({v.sub!r}))"
        )
    if isinstance(v, (list, tuple, set, frozenset)):
        for x in v:  # pyright: ignore[reportUnknownVariableType]
            no_here(x, at)
    elif isinstance(v, Mapping):
        for x in v.values():  # pyright: ignore[reportUnknownVariableType]
            no_here(x, at)


class Store:
    """One of the project's other stores, from `xin.project.store`.

    A lookup for builds, fetches and ingests, and a place for outputs (`build(store=lab)`)."""

    __slots__ = ("default", "id", "local", "name", "path", "stack")
    name: str
    path: str
    """Absolute, or relative to the project root; `""` for a local one."""
    id: str | None
    """Its `store_id`: another store at `path` is an error instead of a silent switch."""
    default: bool
    """Builds that name no store put their outputs here."""
    local: bool
    """The name stands for the project store: a library's store is this project's own."""

    def __init__(self, name: str, path: str, id: str | None, default: bool, stack: Stack, local: bool = False) -> None:
        self.name, self.path, self.id, self.default, self.stack = name, path, id, default, stack
        self.local = local

    def _key(self) -> tuple[object, ...]:
        return (self.name, self.path, self.id, self.default, self.local)

    def __repr__(self) -> str:
        return f"store({self.name!r}, local=True)" if self.local else f"store({self.name!r}, {self.path!r})"

    def _emit(self) -> dict[str, Any]:
        return {"name": self.name, "path": self.path} | ({"id": self.id} if self.id else {})


class Remote:
    """A xin server, from `xin.project.remote`.

    Its signed results count as built and are downloaded where needed. Not a place for outputs:
    `xin push`."""

    __slots__ = ("keys", "name", "ssh", "stack", "url")
    name: str
    url: str
    keys: tuple[str, ...]
    """The public keys (`<name>:<base64>`, as `xin key public` prints them) the project trusts."""
    ssh: str | None
    """Where `xin push` copies to: `[user@]host:/absolute/path/of/the/store`."""

    def __init__(self, name: str, url: str, keys: tuple[str, ...], ssh: str | None, stack: Stack) -> None:
        self.name, self.url, self.keys, self.ssh, self.stack = name, url, keys, ssh, stack

    def _key(self) -> tuple[object, ...]:
        return (self.name, self.url, self.keys, self.ssh)

    def __repr__(self) -> str:
        return f"remote({self.name!r}, {self.url!r})"

    def _emit(self) -> dict[str, Any]:
        return {"name": self.name, "url": self.url, "keys": list(self.keys)} | ({"ssh": self.ssh} if self.ssh else {})


class Secret:
    """A secret, by name, from `xin.secret`.

    A token or password a netbuild reads from the file `/run/secrets/<name>`. Only the name is in the
    graph; the value comes from your configuration when the job runs."""

    __slots__ = ("name",)

    def __init__(self, name: str) -> None:
        if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", name) or name.startswith("."):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"xin.secret({name!r}): a secret's name is letters, digits and ._- (not starting with '.')")
        self.name = name

    @property
    def path(self) -> str:
        """Where the job finds it: `/run/secrets/<name>`."""
        return f"/run/secrets/{self.name}"

    def __str__(self) -> str:
        return self.path

    def __repr__(self) -> str:
        return f"xin.secret({self.name!r})"

    def __eq__(self, other: object) -> bool:
        return isinstance(other, Secret) and other.name == self.name

    def __hash__(self) -> int:
        return hash(("secret", self.name))


def _secret_names(v: object, who: str) -> list[str]:
    """`secrets=`: a secret, a name, or a list of them → their names."""
    items = [v] if isinstance(v, (Secret, str)) else v
    if not isinstance(items, (list, tuple, set, frozenset)):
        raise XinError(f"{who}secrets: a secret (xin.secret(\"name\")), a name, or a list of them, not {type(v).__name__}")
    names: list[str] = []
    for x in items:  # pyright: ignore[reportUnknownVariableType]
        if isinstance(x, str):
            x = Secret(x)
        if not isinstance(x, Secret):
            raise XinError(f"{who}secrets: {x!r} is not a secret (xin.secret(\"name\"))")
        names.append(x.name)
    return names


def _secrets_in(script: object, args: object) -> set[str]:
    """The secrets written into a script or its args (`{token}`, or an item of `args`)."""
    items: list[object] = [script, *(args if isinstance(args, (list, tuple)) else [])]  # pyright: ignore[reportUnknownVariableType]
    found: set[str] = set()
    for t in items:
        if isinstance(t, Secret):
            found.add(t.name)
        elif isinstance(t, Template):
            found |= {i.value.name for i in t.interpolations if isinstance(i.value, Secret)}
    return found


class Code:
    """Python code made importable by `use`.

    It can also be a job's input (`{code}` in a script, or `inputs=`): the job then gets
    exactly the files the graph program loaded.
    """

    __slots__ = ("name", "source")
    name: str
    """The module name to `import`."""

    def __init__(self, name: str, source: str | Output | Here) -> None:
        self.name, self.source = name, source

    def _graph_ref(self) -> str:
        if isinstance(self.source, Here):
            # D-162: a file in another node's output; a job would get all of it, not the file.
            raise XinError(
                f"{self!r} is code in the output of {self.source.at!r}: a job takes that node as its input\n"
                f"{where(user_stack(), 'used')}"
            )
        if isinstance(self.source, Output):
            return _ref(self.source)
        id = full_id(f"code/{self.name}")
        old = STATE.nodes.get(id)
        if old is None or old.kind != "ingest" or old.fields.get("path") != self.source:
            # D-181: `import` finds a file by its name. Another job of this id is an error there.
            name = os.path.basename(self.source) if source_is_file(self.source) else None
            STATE.declare(id, "ingest", {"path": self.source, "name": name}, user_stack(), full=True)
        return id

    def __repr__(self) -> str:
        return f"Code({self.name!r})"


type Ref = Node | Output | Code | str
"""What stands for a job's output: a node, one of its outputs, code from `xin.use`, or a job id."""
type Base = Ref | Callable[[], Ref]
"""What `base=` takes: a node with `/bin/sh`, or a function that makes it, called where a job is
declared."""
type InputValue = Ref | Sequence[Ref] | Mapping[str, Ref]
"""One of a job's `inputs=`: a reference, or a list or dict of them."""
type Arg = str | int | float | Template | Node | Output | Code | SubPath | Secret | Sequence[Ref] | Mapping[str, Ref]
"""One item of a job's `args=`: one argument, or one per path for a list or dict of nodes."""  # D-133


class Lang(NamedTuple):
    """How a language spells an input's path (D-63): `J` is its read of `/etc/xin/inputs.json`."""

    ext: str
    one: str  # {n}: the input's name
    many: str
    labelled: str
    labels: str
    env: str  # {n}: the variable's name
    sub: str  # {e}: the path's expression, {s}: the relative path


_PY_J = '__import__("json").load(open("/etc/xin/inputs.json"))'
_R_J = 'jsonlite::fromJSON("/etc/xin/inputs.json", simplifyVector = FALSE)'
_PL_J = '(do {{ require JSON::PP; open(my $f, "<", "/etc/xin/inputs.json") or die "$!"; local $/; JSON::PP::decode_json(<$f>) }})'
LANGS: dict[str, Lang] = {
    "sh": Lang("sh", "$in_{n}", "$in_{n}", "$in_{n}", "$in_{n}_labels", '"${n}"', "{e}/{s}"),
    "python": Lang(
        "py",
        _PY_J + '["{n}"]["path"]',
        '[_x["path"] for _x in ' + _PY_J + '["{n}"]]',
        '{{_k: _v["path"] for _k, _v in ' + _PY_J + '["{n}"].items()}}',
        "list(" + _PY_J + '["{n}"])',
        '__import__("os").environ["{n}"]',
        '({e} + "/{s}")',
    ),
    "R": Lang(
        "R",
        _R_J + '[["{n}"]][["path"]]',
        "vapply(" + _R_J + '[["{n}"]], function(x) x[["path"]], "")',
        "vapply(" + _R_J + '[["{n}"]], function(x) x[["path"]], "")',
        "names(" + _R_J + '[["{n}"]])',
        'Sys.getenv("{n}")',
        'file.path({e}, "{s}")',
    ),
    "perl": Lang(
        "pl",
        _PL_J + "->{{{n}}}{{path}}",
        "(map {{ $_->{{path}} }} @{{" + _PL_J + "->{{{n}}}}})",
        "(do {{ my $h = " + _PL_J + "->{{{n}}}; map {{ ($_ => $h->{{$_}}{{path}}) }} sort keys %$h }})",
        "(sort keys %{{" + _PL_J + "->{{{n}}}}})",
        "$ENV{{{n}}}",
        '({e} . "/{s}")',
    ),
}
FORK_LANGS = ("python",)  # the languages with a runner for fork hosts (D-91)
_LANG_OF = [
    (re.compile(r"python[0-9.]*"), "python"),
    (re.compile(r"Rscript"), "R"),
    (re.compile(r"perl[0-9.]*"), "perl"),
    (re.compile(r"(ba|da|z)?sh"), "sh"),
]


class Builder:
    """Runs scripts with a bound interpreter and base.

    ```python
    sh = xin.with_base(b)                          # shell scripts, with /bin/sh of `b`
    py = python.builder("bin/python3", base=b)     # Python scripts
    py.build("stats", script=t"print(open({table}).read())")
    ```

    A library binds its base this way once, and its calls are checked like `xin.build`'s. It has the
    rest of the module too (`sh.ingest`, `sh.nix`, `sh.tree`, `sh.under`, …), so a library can use
    the builder alone."""

    __slots__ = ("base", "host", "lang", "preludes", "program")
    program: SubPath | None
    """The interpreter: a path inside a node's output (`None`: the base's `/bin/sh`)."""
    lang: str
    """Its language: `python`, `R`, `perl` or `sh`."""
    base: Base | None
    """The base environment of its jobs, unless a job gives `base=`
    the enclosing `xin.under(…, base=)`."""

    def __init__(self, program: SubPath | None, lang: str | None, base: Base | None = None) -> None:
        self.base = base
        self.preludes: tuple[Template | Plain | Node | Output | Code, ...] = ()
        self.host: str | None = None  # the fork host's id (D-91), with a prelude
        if program is None:
            self.program, self.lang = None, "sh"
            return
        name = program.sub.rsplit("/", 1)[-1]
        what = f"{program.of!r}.builder({program.sub!r})"
        if lang is None:
            if name == "R":
                raise XinError(f"{what}: `R` doesn't run script files; use bin/Rscript")
            lang = next((lg for rx, lg in _LANG_OF if rx.fullmatch(name)), None)
            if lang is None:
                raise XinError(f"{what}: which language is {name!r}? pass lang= ({', '.join(LANGS)})")
        if lang not in LANGS:
            raise XinError(f"{what}: unknown lang {lang!r} ({', '.join(LANGS)})")
        self.program, self.lang = program, lang

    def build(self, id: str, *, export: Export = False, **fields: Unpack[BuildFields]) -> Node:
        """A job whose script is in this builder's language, with its base; takes what `xin.build`
        takes. (A `with_base` builder runs shell scripts, or `argv`, exactly as `xin.build`.)

        `script` is a t-string in the language, or a file (a node such as
        `xin.ingest("scripts/qc.py")`), run as `<interpreter> <file> "$@"`. In a t-string, a
        node becomes an expression of the language for its path, read from
        `/etc/xin/inputs.json`: `open({table})` in Python, `readLines({table})` in R (which needs
        `jsonlite`); a list a list, a dict a label → path mapping. Other values are inserted as
        text (`{name!r}` for a Python string). Nothing is substituted in a file: it gets its
        inputs through `args` (a list, one item per argument: `[reads, "out.txt"]`) or `inputs=`.
        The builder's node goes on `PATH` first; `base` defaults to the builder's (`builder(…, base=)`).
        """
        check_kwargs("Builder.build", fields, BuildFields.__optional_keys__)
        given: dict[str, Any] = {k: v for k, v in fields.items() if v is not None}
        if "base" not in given and self.base is not None:
            given["base"] = self.base
        if self.program is not None and ("argv" in given or "script" not in given):
            raise XinError(f"{self!r}.build({id!r}): give script= (argv= runs no interpreter: use xin.with_base)")
        from . import _build  # pyright: ignore[reportPrivateUsage]

        return _build(id, given, export, self if self.program is not None else None)

    def netbuild(self, id: str, *, export: Export = False, **fields: Unpack[NetbuildFields]) -> Node:
        """`xin.netbuild` with this builder's language and base: a job with network, identified by
        its one output (`out`), which is pinned in `xin.lock` on first run."""
        check_kwargs("Builder.netbuild", fields, NetbuildFields.__optional_keys__)
        given: dict[str, Any] = {k: v for k, v in fields.items() if v is not None}
        if "base" not in given and self.base is not None:
            given["base"] = self.base
        if self.program is not None and ("argv" in given or "script" not in given):
            raise XinError(f"{self!r}.netbuild({id!r}): give script= (argv= runs no interpreter: use xin.with_base)")
        if self.preludes:
            raise XinError(f"{self!r}.netbuild({id!r}): a netbuild has no prelude (it always runs in a sandbox of its own)")
        from . import _build  # pyright: ignore[reportPrivateUsage]

        return _build(id, given, export, self if self.program is not None else None, kind="netbuild")

    def impure(self, id: str, *, export: Export = False, **fields: Unpack[ImpureFields]) -> Node:
        """`xin.impure` with this builder's language and base: a job that needs something of the
        machine, run only where you name it."""
        check_kwargs("Builder.impure", fields, ImpureFields.__optional_keys__)
        given: dict[str, Any] = {k: v for k, v in fields.items() if v is not None}
        if "base" not in given and self.base is not None:
            given["base"] = self.base
        if self.program is not None and ("argv" in given or "script" not in given):
            raise XinError(f"{self!r}.impure({id!r}): give script= (argv= runs no interpreter: use xin.with_base)")
        if self.preludes:
            raise XinError(f"{self!r}.impure({id!r}): an impure job has no prelude")
        from . import _build  # pyright: ignore[reportPrivateUsage]

        return _build(id, given, export, self if self.program is not None else None, kind="impure")

    def script(
        self,
        id: str,
        text: str | Template | Node | Output,
        *,
        name: str | None = None,
        path: Node | Output | Sequence[Node | Output] | None = None,
        base: Base | None = None,
        export: Export = False,
    ) -> Node:
        """A program: `text` in this builder's language, as an executable `bin/<name>` (`name`:
        the job id's last segment) to put on a job's `PATH` (`path=[qc]`) or call by its path
        (`{qc / "bin/qc"}`). As Nix's `writeScript`, but its text may hold nodes.

        ```python
        py = python.builder("bin/python3", base=b)
        qc = py.script("tools/qc", t'''
            import sys
            ref = {genome / "hg38.fa"}
            ...
            ''', path=[samtools])
        ```

        In the text, a node is an expression of the language for its path, wherever the script
        is: `_xin_p("../../<sh>/<oh>/hg38.fa")` in Python (`.xin_p(…)` in R, `_xin_p(…)` in
        Perl, `"$(_xin_p …)"` in shell), the path relative to the script, resolved against its
        own location by a helper defined at its top. A Nix node is its absolute path. Other
        values are inserted as text, and indentation is stripped, as in a job's script. The
        text may also be a file (a node), used as it is.

        `bin/<name>` is a small `/bin/sh` launcher: it finds itself, puts `path=`'s tools on
        `PATH` (before the caller's) and runs this builder's interpreter (a `with_base`
        builder: `/bin/sh`) on the script, `bin/.<name>-wrapped`, with its arguments. A shebang
        can't do it: it can't name the interpreter by a path relative to the script. The
        script, its interpreter and its tools go wherever it is used; the caller needs
        `readlink` and `dirname`.

        `base`: the base of the job that writes it (default: this builder's)."""
        from ._write import script_for

        return script_for(self, id, text, name=name, path=path, base=base, export=export)

    def build_text(
        self,
        id: str,
        text: str | Template | Node | Output | Mapping[str, str | Template | Node | Output],
        *,
        filename: str | None = None,
        executable: bool | Sequence[str] = False,
        base: Base | None = None,
        export: Export = False,
    ) -> Node:
        """`xin.build_text` with this builder's base."""
        from ._write import build_text

        b = base if base is not None else self.base
        return build_text(id, text, filename=filename, executable=executable, base=b, export=export)

    def symlink_join(
        self,
        id: str,
        nodes: Sequence[Node | Output | SubPath] | Mapping[str, Node | Output | SubPath],
        *,
        base: Base | None = None,
        export: Export = False,
    ) -> Node:
        """`xin.symlink_join` with this builder's base."""
        from ._write import symlink_join

        return symlink_join(id, nodes, base=base if base is not None else self.base, export=export)

    def pick_file(
        self,
        id: str,
        file: Node | Output | SubPath,
        *,
        name: str | None = None,
        base: Base | None = None,
        export: Export = False,
    ) -> SubPath:
        """`xin.pick_file` with this builder's base."""
        from ._write import pick_file

        return pick_file(id, file, name=name, base=base if base is not None else self.base, export=export)

    def builder(self, of: Node | Output, sub: str, *, lang: str | None = None) -> Builder:
        """Another builder with this one's base: `sh.builder(python, "bin/python3")`.

        `of` is the node with the interpreter, `sub` the path in it, `lang` its language if the
        program's name doesn't tell; see `Node.builder`."""
        return Builder(SubPath(of, sub), lang, self.base)

    def prelude(self, id: str, script: Template | str | Node | Output) -> Builder:
        """A builder whose jobs run `script` first, then their own: `fast = py.prelude("align/prelude",
        t"import pandas as pd")`. Its jobs mean exactly that, but when several of them are
        ready, xin runs the prelude once, in a fork host, and forks it for each job: imports and
        data the prelude loads (`index = load({index})`) are paid for once.

        `script` is what `build(script=…)` takes: a t-string (its nodes are inputs, `{v:env}`
        variables, as in a job's script) or a file. A prelude on a builder that has one runs
        after it. `id` names the host (`xin job log <id>` shows the prelude's output); it lives
        among the job ids, under the current prefix.

        A prelude must not write files, change the working directory, start threads or
        processes that are still running at its end, or depend on what is the job's own (its
        script's inputs and variables, its arguments): a job may run in a fork host or not, and
        must come out the same."""
        what = f"{self!r}.prelude({id!r}, …)"
        if self.program is None or self.lang not in FORK_LANGS:
            raise XinError(f"{what}: only a Python builder has a prelude (a fork host runs it once for many jobs)")
        if not all(re.fullmatch(r"[A-Za-z0-9._+-]+", seg) and seg not in (".", "..") for seg in no_slash(id).split("/")):
            raise XinError(f"{what}: the id is a job id: `/`-separated segments of [A-Za-z0-9._+-]")
        if isinstance(script, str):
            script = Plain(script)
        elif not isinstance(script, (Template, Node, Output, Code)):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"{what}: the prelude is a t-string, a plain string or a file (a node), not {type(script).__name__}")
        b = Builder(self.program, self.lang, self.base)
        b.preludes = (*self.preludes, script)
        b.host = full_id(id)
        return b

    def _moved(self, to: Callable[[str], str]) -> Builder:
        """This builder for a clone (D-200), whose references are changed by `to`."""
        if self.program is None:
            return self
        b = Builder(_move(self.program, to), self.lang, self.base)
        b.preludes = tuple(_move(p, to) for p in self.preludes)
        b.host = self.host
        return b

    def __repr__(self) -> str:
        if self.program is None:
            return f"with_base({self.base!r})"
        pre = f".prelude({self.host!r}, …)" if self.host else ""
        return f"{self.program.of!r}.builder({self.program.sub!r}){pre}"


def made_base(make: Callable[[], Ref], id: str) -> Ref:
    """The base a function given as `base=` makes, for the job `id` (D-202): called once per
    `under`, so not a declaration per job."""
    key = (make, _prefix.get(), _blocks.get())
    if key not in STATE.bases:
        try:
            made = make()
        except TypeError as e:
            if e.__traceback__ is not None and e.__traceback__.tb_next is None:  # the call itself
                raise XinError(f"{id}: base: a function that makes the base takes no arguments: {e}\n{where(user_stack(), 'declared')}") from None
            raise
        unawaited(made, f"{id}: base")
        _ref(made, f"{id}: base: what {getattr(make, '__name__', 'the function')}() returned")
        STATE.bases[key] = made
    return STATE.bases[key]


def _ref(v: object, at: str = "") -> str:
    """`v` as a reference; `at` names it in errors (`tools: inputs['shu'][0]`)."""
    match v:
        case Node():
            return v.id
        case Output():
            return f"{v.id}:{v.name}"
        case Code():
            return v._graph_ref()  # pyright: ignore[reportPrivateUsage]
        case SubPath():
            raise XinError(f"{v!r} is only usable in a script; as an input, pass {v.of!r}")
        case str() if v.startswith(("oh_", "/nix/store/")):
            return v
        case None:
            what = f"{at} is None" if at else "None"
            raise XinError(f"{what}, not a node: does the function that should give it `return` it?")
        case _:
            what = f"{at} is" if at else "not a reference:"
            r = repr(v)
            r = r if len(r) <= 80 else r[:79] + "…"
            raise XinError(f"{what} {r} ({type(v).__name__}), not a node, an output, oh_… or /nix/store/…")


def file_name(job: str) -> str | None:
    """The name of the file the ingest, reference or fetch `job` is of (D-181, D-182), `None` for any
    other node. Its output is a directory with just that file."""
    n = STATE.nodes.get(job)
    return n.fields.get("name") if n is not None and n.kind in ("ingest", "reference", "fetch") else None


def sole_file(job: str) -> str | None:
    """The path of the file in its output that the node `job` stands for: of an ingest, reference
    or fetch of a file, or a literal with one file (D-85); `None` for any other node."""
    return file_name(job) or literal_file(Node(job))


def _in_ref(v: object, at: str = "") -> str:
    """`_ref` for an input: of a node that stands for a file (`sole_file`), the file in its output
    (`"<job>:out/<name>"`, D-181), so `$in_<name>` is `…/<name>`, alone in its directory."""
    r = _ref(v, at)
    job = r.removesuffix(":out")
    if ":" not in job and (name := sole_file(job)) is not None:
        return f"{job}:out/{name}"
    return r


def _input(v: object, at: str = "") -> Any:
    """An input in the graph (of a build or a Nix expression)."""
    if isinstance(v, (list, tuple)):
        return [_in_ref(x, f"{at}[{i}]") for i, x in enumerate(v)]  # pyright: ignore[reportUnknownVariableType, reportUnknownArgumentType]
    if isinstance(v, Mapping):
        return {str(k): _in_ref(x, f"{at}[{k!r}]") for k, x in v.items()}  # pyright: ignore[reportUnknownVariableType]
    return _in_ref(v, at)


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


# The fields of jobs (D-36): which a node of each kind has, and where each goes (`drv`, `meta`,
# `meta.resources`), is the graph format's (`xin_graph::format`, through `_xin.node_fields()`);
# here is each field's Python type, once. `args` is Python's own (rendered into `script`),
# `fork` is set by a builder with a prelude. The test `job_fields_match_the_graph_format` checks
# that the two agree.


# Each group of options is a class: its docstring says what they have in common, the string
# after each field is its documentation. The stubs (`_stubs.job_options`) and the reference page
# (`docs/gen_reference.py`) are made from them. A last line `Default: …` is the default.


class RecipeFields(TypedDict, total=False):
    """What the job computes: changing one of these rebuilds it."""

    script: Template | str | Node | Output
    """What to run: a t-string in the builder's language (`/bin/sh` for `xin.build`), or a file
    (a node such as `xin.ingest("scripts/prep.sh")`). One of `script` and `argv` is required."""
    args: Sequence[Arg]
    """The script's arguments (`"$@"`), a list with one item per argument:
    `[reads, "out.txt", t"--min={cutoff}"]`. Text is passed as it is (no shell splits, globs or
    expands it), a node as its path, a list of nodes as one argument per path."""
    argv: Sequence[str]
    """A command to run without a shell, instead of `script`: `["/bin/tool", "--flag"]`."""
    inputs: Mapping[str, InputValue]
    """More inputs than those the script names: name to node (or a list or dict of nodes),
    `inputs={"ref": genome}`. The script finds each at `$in_<name>`."""
    path: str | Node | Output | Sequence[str | Node | Output]
    """Tools whose `bin/` goes on `PATH`, in this order: `path=[samtools, bwa]`. One needs no
    list: `path=samtools`."""
    env: Mapping[str, str]
    """More environment variables: `env={"LC_ALL": "C"}`."""
    base: Base
    """The base environment: `/bin/sh` and the end of `PATH`. Every job needs one; bind it once
    with `xin.with_base(base)`. It may be a function that makes it, called where the job is declared.
    That of an enclosing `xin.under(…, base=)` takes its place.
    Default: the builder's."""
    salt: str
    """Any text; changing it forces a rebuild."""
    cpu: Literal["nehalem", "haswell", "zen3"]
    """The CPU the job sees, on every machine: Intel's of 2008 (x86-64-v2) or 2013 (x86-64-v3), or
    AMD's of 2020 (x86-64-v3). For results whose last bits depend on the CPU
    (`xin check --vary-cpu` finds them): numpy, BLAS and the like choose their code by it. The job
    runs only where the CPU has the features of that one (and `cpuid_fault`, see
    `/proc/cpuinfo`). How many CPUs it gets is `cpus`.
    Default: the machine's own."""
    list_env: bool
    """`False` puts lists and dicts of inputs only into `$XIN_INPUTS` (`/etc/xin/inputs.json`),
    not into `$in_<name>`: for lists too big for the environment (about 1,500 paths). Python and
    R builders read them from there anyway.
    Default: `True`."""


class LimitFields(TypedDict, total=False):
    """Limits on the running job: one that goes over them fails. Changing them never rebuilds."""

    memory: int | str
    """The most memory the job may use, in bytes or as `"8G"`; also what xin reserves for it.
    A job over it is killed (`out of memory`).
    Default: no limit; xin reserves what earlier runs used."""
    pids: int
    """The most processes and threads the job may have at once; starting another one fails.
    Default: no limit."""
    timeout: int | str
    """The longest the job may run, in seconds or as `"90s"`, `"30m"`, `"2h"`, `"1d"` (one number
    and one unit: `"90m"`, not `"1h30m"`). It counts from the job's start, not while it waits in
    the queue. A job over it is killed, with every process it started, and fails; nothing of its
    output is kept as a result.
    Default: no limit."""


class ScheduleFields(TypedDict, total=False):
    """Scheduling: what the job gets of the machine, and which jobs are alike. Changing them never
    rebuilds."""

    cpus: int | Literal["all", "exclusive"]
    """How many CPUs the job gets, for itself. `"all"`: every CPU xin may use; `"exclusive"`: every
    CPU, and nothing else runs meanwhile. The job sees the number in `$XIN_CORES`.
    Default: `1`."""
    group: str
    """Which jobs are alike, for time and memory estimates: jobs with the same `group` are.
    Default: jobs from the same template."""


class StorageFields(TypedDict, total=False):
    """Storage: where the job's outputs are kept, and what else a run records. Not for an impure job.
    Changing them never rebuilds (`trace` runs a built job once more)."""

    store: str | Store
    """Which of the project's stores the outputs go to (`xin.project.store`).
    Default: the project store, or the one declared with `default=True`."""
    ephemeral: bool
    """For an intermediate too big to keep: the build removes the outputs once every job that uses
    them has succeeded (`xin store gc` collects them otherwise), unless a result view links them. A
    build makes them again only when a job that uses them has to run.
    Default: `False`."""
    trace: bool
    """Record which inputs the job actually uses, for `xin job accessed`. A job already built runs
    once more to get a trace.
    Default: `False`."""


class BuildOnlyFields(TypedDict, total=False):
    """Only for `build`."""

    outputs: Sequence[str]
    """The names of the outputs. Each is a directory, `$out_<name>` in the script; the job runs
    in the first. `node.out("pdf")` refers to one. Changing them rebuilds the job.
    Default: `["out"]`."""
    watch: Template | str
    """A shell script that `xin watch` can run in place of the job, when you press `e`: a tool's own
    watcher, `watch=t"typst watch {src}/main.typ $out_out/paper.pdf"`. It keeps running, and sees
    its inputs change. It gets the job's environment, but not its `args`, and may name only nodes
    that are inputs of the job. Nothing it writes is a result: when you end it, xin builds the
    job. Changing it never rebuilds."""


class NetbuildOnlyFields(TypedDict, total=False):
    """Only for `netbuild`."""

    oh: str
    """The expected output (`"oh_…"`), written into the graph instead of pinned in `xin.lock`."""
    hosts: str | Sequence[str]
    """The servers the job downloads from: `"example.org"`, or a list. It waits for their fetches
    and netbuilds as a fetch does, one at a time unless `xin.project.configure_fetch` allows more.
    Changing it never runs the job again."""
    secrets: Secret | str | Sequence[Secret | str]
    """The secrets the job reads (`xin.secret`), each a read-only file `/run/secrets/<name>`. Those
    written into the script (`{token}`) need not be named here. Their names are part of the
    recipe, their values aren't."""


class ImpureOnlyFields(TypedDict, total=False):
    """Only for `impure`: what the job gets of the machine it runs on. The rest of its sandbox is a
    build's. Changing them never runs the job again; each run records what they came to."""

    host_paths: str | Sequence[str]
    """Files, directories and devices of the machine, at their own places: absolute paths, or
    globs, `["/dev/nvidia*", "/run/opengl-driver"]`. Devices can be used, everything else is read-only. What a
    path into `/nix/store` needs comes along. A pattern that matches nothing when the job starts is an
    error; so is a path that would hide the sandbox's own (`/etc`, `/tmp`, `/proc`, …)."""
    host_env: str | Sequence[str]
    """Variables passed on from the environment xin was started in, if they are set there:
    `["CUDA_VISIBLE_DEVICES"]`. Their values are recorded, so none that are secret. What
    should change the result belongs in `env`."""
    network: bool
    """The machine's network, as a `netbuild` has it: for a license server, say.
    Default: `False`."""
    info: str
    """A shell command run in the same sandbox before the script, whose output is recorded:
    `"cat /proc/driver/nvidia/version"`. It may take a minute; if it fails, that is a warning."""


class BuildFields(RecipeFields, LimitFields, ScheduleFields, StorageFields, BuildOnlyFields, total=False):
    """The keyword arguments of `xin.build` and `Builder.build`."""


class NetbuildFields(RecipeFields, LimitFields, ScheduleFields, StorageFields, NetbuildOnlyFields, total=False):
    """The keyword arguments of `xin.netbuild` and `Builder.netbuild`."""


class ImpureFields(RecipeFields, LimitFields, ScheduleFields, ImpureOnlyFields, total=False):
    """The keyword arguments of `xin.impure` and `Builder.impure`."""


class Fields(
    RecipeFields, LimitFields, ScheduleFields, StorageFields, BuildOnlyFields, NetbuildOnlyFields, ImpureOnlyFields, total=False
):
    """The fields `set` can change: those of `build`, `netbuild` and `impure`."""


class UnderFields(
    RecipeFields, LimitFields, ScheduleFields, StorageFields, BuildOnlyFields, NetbuildOnlyFields, ImpureOnlyFields, total=False
):
    """What `under` changes for all jobs declared inside: `Fields` without `NOT_UNDER`."""


NOT_UNDER = ("script", "args")
"""What one job computes: no `under` gives it to several (D-203)."""
JOB_FIELDS = frozenset(k for f in (RecipeFields, BuildOnlyFields, NetbuildOnlyFields, ImpureOnlyFields) for k in f.__optional_keys__)
"""Options of builds; another kind's field of the same name (an ingest's `path`) is another thing."""


def check_kwargs(fn: str, given: Mapping[str, object], known: frozenset[str]) -> None:
    """Python's error for a keyword argument `fn` doesn't take, for a `**fields: Unpack[…]`."""
    for k in given:
        if k not in known:
            close = difflib.get_close_matches(k, sorted(known), n=1)
            hint = f". Did you mean {close[0]!r}?" if close else ""
            raise TypeError(f"{fn}() got an unexpected keyword argument {k!r}{hint}")


_NODE_FIELDS: dict[str, Any] = json.loads(_xin.node_fields())
KIND_FIELDS: dict[str, tuple[str, ...]] = {k: tuple(f["drv"]) for k, f in _NODE_FIELDS["kinds"].items()}
"""The fields of each kind's `drv`."""
KIND_META: dict[str, tuple[str, ...]] = {k: tuple(f["meta"]) for k, f in _NODE_FIELDS["kinds"].items()}
"""The fields of each kind's `meta` (a fetch's `ephemeral`; a build's, see `META`)."""
DRV = KIND_FIELDS["build"]
NET_DRV = KIND_FIELDS["netbuild"]  # D-83: one output; `oh` pins it
BUILDS = ("build", "netbuild", "impure")
RESOURCES: tuple[str, ...] = tuple(_NODE_FIELDS["resources"])
META = tuple(dict.fromkeys(m for k in BUILDS for m in _NODE_FIELDS["kinds"][k]["meta"] if m != "resources"))
"""A build's `meta`, but for `resources`: as one table for these kinds, the format then says
what a netbuild or impure job lacks."""


REDECLARED = 5
"""How often a node may be declared (the same way) before the program is told to keep it."""


class NestedIn(NamedTuple):
    """The project a nested node is from (D-205): its folder, the node's id there, and its recipe
    as that project has it."""

    project: str
    job: str
    recipe: str


class NodeDef:
    __slots__ = (
        "also", "blocks", "builder", "changes", "fields", "given", "group", "had", "id", "kind", "made_by", "nested",
        "origin", "script_env", "script_inputs", "stack", "theirs",
    )

    def __init__(self, id: str, kind: str, fields: dict[str, Any], stack: Stack, group: str | None = None) -> None:
        self.id, self.kind, self.fields, self.stack = id, kind, fields, stack
        self.group = group  # the generator's automatic group (from a template's shape)
        self.also: list[Stack] = []  # further, identical declarations
        # For a build: its builder (D-63); `inputs`, `env` and `path` as they were given, and the
        # inputs and variables its script uses: `fields` has them together, `set` apart (D-200).
        self.builder: Builder | None = None
        self.given: dict[str, Any] = {}
        self.script_inputs: dict[str, Any] = {}
        self.script_env: dict[str, str] = {}
        # For a clone (D-200): what it is a copy of, the changes already in it, which aren't made again,
        # and the lines that made them.
        self.origin: NodeDef | None = None
        self.had: frozenset[SetOp | ReplaceOp] = frozenset()
        self.changes: dict[str, list[Stack]] = {}
        self.blocks: tuple[Block, ...] = ()  # the `under`s it is declared in, outermost first (D-203)
        self.made_by: Callable[[], Ref] | None = None  # the function given as `base=` (D-202)
        self.nested: NestedIn | None = None
        self.theirs = False  # declared by a nested project's program: built only if ours uses it

    def declared(self) -> str:
        """Where the node was declared: every place, so a merged declaration stays traceable."""
        lines = [where(self.stack, "declared")] + [where(s, "also declared") for s in self.also]
        if self.origin is not None:
            lines.append(where(self.origin.stack, f"as a copy of {self.origin.id}, declared"))
        return "\n".join(lines)

    def takes(self, op: SetOp | ReplaceOp) -> bool:
        """Is this one of the jobs `op` is about?"""
        about = op.block in self.blocks if op.block is not None else op.rx.fullmatch(self.id) is not None
        return about and op not in self.had


def _diff(a: NodeDef, b: NodeDef) -> str:
    lines: list[str] = []
    if a.kind != b.kind:
        lines.append(f"    kind: {a.kind} vs {b.kind}")
    fa, fb = dict(a.fields), dict(b.fields)
    if a.made_by is not None and a.made_by is b.made_by:  # one of them in an `under` that gives the base
        fa.pop("base", None), fb.pop("base", None)
    if a.group != b.group:
        fa["(template)"], fb["(template)"] = a.group, b.group
    for k in sorted(set(fa) | set(fb)):
        va, vb = fa.get(k, "(not given)"), fb.get(k, "(not given)")
        if va != vb:
            sa, sb = _short_pair(repr(va), repr(vb))
            lines.append(f"    {k}: {sa}\n    {' ' * len(k)}  vs {sb}")
    return "\n".join(lines)


def _short_pair(a: str, b: str) -> tuple[str, str]:
    """Two different texts, each cut to 90 characters in which they differ."""
    same = next((i for i, (x, y) in enumerate(zip(a, b, strict=False)) if x != y), min(len(a), len(b)))
    start = 0 if same < 60 else same - 40
    return _cut(a, start), _cut(b, start)


def _short(v: object) -> str:
    return _cut(repr(v))


def _cut(r: str, start: int = 0) -> str:
    r = "..." + r[start:] if start else r
    return r if len(r) <= 90 else r[:87] + "..."


class Importing:
    """A module being imported (D-202): what it declares, and which of that is code it loads."""

    __slots__ = ("code", "declared", "path")

    def __init__(self, path: str) -> None:
        self.path = path
        self.declared: dict[str, Stack] = {}
        self.code: set[str] = set()

    def refuse(self, what: str, stack: Stack, how: str) -> XinError:
        return XinError(
            f"{show_path(self.path)} {what} while it is imported: put this in a function{how}. A module is imported "
            f"once, wherever it is used, so `under` doesn't reach what it does then; only xinfile.py declares "
            f"at its top level\n{where(stack, 'called')}"
        )


@contextlib.contextmanager
def importing(name: str, path: str) -> Iterator[None]:
    """Run a used module's code: outside any `under`, and declaring nothing but what it loads code
    from, which goes under the module's name (two libraries may want different versions)."""
    now = Importing(path)
    STATE.importing.append(now)
    token, btoken = _prefix.set(name.replace(".", "/")), _blocks.set(())
    try:
        yield
    finally:
        STATE.importing.pop()
        _prefix.reset(token)
        _blocks.reset(btoken)
    for id, stack in now.declared.items():
        if id not in now.code:
            how = ", like `def base(): return …` (`xin.with_base(base)` takes the function)" if STATE.nodes[id].kind == "nix" else ""
            raise now.refuse(f"declares {id.removeprefix(name.replace('.', '/') + '/')}", stack, how)


class Block:
    """A `with xin.under(…)` (D-203): what it changes, and the nodes declared inside."""

    __slots__ = ("depth", "nodes", "replaces", "set", "title")

    def __init__(self, title: str, depth: int) -> None:
        self.title, self.depth = title, depth
        self.nodes: dict[str, None] = {}
        self.set: SetOp | None = None
        self.replaces: list[ReplaceOp] = []


def _strength(exact: bool, block: Block | None) -> tuple[int, int]:
    """Of what the same code says: an outer `under`, an inner one, a pattern, a job by its id."""
    return (0, block.depth) if block is not None else (2 if exact else 1, 0)


class SetOp:
    """`set(…)` of the jobs `pattern` matches (D-200), or of those declared in `block` (D-203)."""

    __slots__ = ("block", "context", "exact", "fields", "fit", "functions", "level", "pattern", "rx", "stack", "task", "used")

    def __init__(
        self,
        pattern: str,
        fields: dict[str, Any],
        functions: dict[str, Callable[[Any], Any]],
        stack: Stack,
        *,
        exact: bool,
        block: Block | None = None,
    ) -> None:
        self.pattern, self.fields, self.functions, self.stack, self.exact = pattern, fields, functions, stack, exact
        self.block = block
        self.fit: set[str] = set()  # the fields that some node has
        self.level, self.task = code_level(), current_task()
        self.context = contextvars.copy_context()  # what a function declares is under the prefix here
        self.rx = _glob(pattern)
        self.used = False

    @property
    def rank(self) -> tuple[int, tuple[int, int]]:
        """Who wins: the greater."""
        return -self.level, _strength(self.exact, self.block)

    @property
    def what(self) -> str:
        return self.block.title if self.block is not None else repr(self.pattern)


class RefParts(NamedTuple):
    """A reference in the graph, `<job>[:<output>[/<path>]]`, taken apart; `oh_…` and store paths
    are all `job`."""

    job: str
    output: str
    path: str


def _split_ref(ref: str) -> RefParts:
    if _job_of(ref) is None:
        return RefParts(ref, "out", "")
    job, _, rest = ref.partition(":")
    output, _, path = rest.partition("/")
    return RefParts(job, output or "out", path)


class ReplaceOp:
    """`replace(old, new)` of the jobs `pattern` matches (D-200), or of those declared in `block` (D-203)."""

    __slots__ = ("block", "exact", "level", "new", "new_any", "old", "old_any", "pattern", "rx", "stack", "used")

    def __init__(self, pattern: str, old: Ref, new: Ref, stack: Stack, *, exact: bool, block: Block | None = None) -> None:
        self.block = block
        self.pattern, self.stack, self.exact, self.level = pattern, stack, exact, code_level()
        self.old = _split_ref(_ref(old, f"{pattern}: replace: old"))
        self.new = _split_ref(_ref(new, f"{pattern}: replace: new"))
        self.old_any, self.new_any = isinstance(old, Node), isinstance(new, Node)  # any output
        self.rx = _glob(pattern)
        self.used = False

    @property
    def rank(self) -> tuple[int, tuple[int, int], bool]:
        """Who wins: the greater. After the caller and the pattern, one output over a whole node."""
        return -self.level, _strength(self.exact, self.block), not self.old_any

    @property
    def what(self) -> str:
        return self.block.title if self.block is not None else repr(self.pattern)

    def takes(self, r: RefParts) -> bool:
        """Is `r` what is replaced: the same recipe (D-201)?"""
        return (self.old_any or r.output == self.old.output) and STATE.recipe(r.job) == STATE.recipe(self.old.job)

    def apply(self, ref: str, id: str) -> str:
        """What `ref`, which this op `takes`, becomes in the job `id`."""
        r = _split_ref(ref)
        output = r.output if self.old_any and self.new_any else self.new.output
        path = r.path
        if self.old_any and not self.new_any and r.output != "out":
            raise XinError(
                f"{id} uses {r.job}:{r.output}, and {self.show(self.new)} is one output: replace that output "
                f"by its own (`….replace(old.out({r.output!r}), …)`)\n{where(self.stack, 'replaced')}"
            )
        if _job_of(self.new.job) is None:
            if path:
                raise XinError(f"{id} uses {ref}, a path inside it: {self.new.job} can't take its place\n{where(self.stack, 'replaced')}")
            return self.new.job
        if path and output == "out" and path == sole_file(r.job):
            path = sole_file(self.new.job) or path  # the file an ingest or a fetch is of (D-181)
        if path:
            return f"{self.new.job}:{output}/{path}"
        return self.new.job if output == "out" else f"{self.new.job}:{output}"

    @staticmethod
    def show(r: RefParts) -> str:
        return r.job if r.output == "out" else f"{r.job}:{r.output}"


def _map_refs(v: Any, fn: Callable[[str], Any]) -> Any:
    if isinstance(v, str):
        return fn(v)
    if isinstance(v, list):
        return [_map_refs(x, fn) for x in v]  # pyright: ignore[reportUnknownVariableType]
    if isinstance(v, dict):
        return {k: _map_refs(x, fn) for k, x in v.items()}  # pyright: ignore[reportUnknownVariableType]
    return v


def _glob(pattern: str) -> re.Pattern[str]:
    """A job-id glob as gitignore has it: `*` and `?` within a segment, `**` as a whole segment
    for zero or more segments (`a/**/b` matches `a/b`; `qc/**` everything below `qc`)."""
    segs = pattern.split("/")
    out = ""
    for i, seg in enumerate(segs):
        last = i == len(segs) - 1
        if seg == "**":
            if len(segs) == 1:
                out += ".*"
            elif last:
                out += "/.+"  # everything below; not the directory itself, as in gitignore
            else:
                out += "(?:.*/)?" if i == 0 else "/(?:.*/)?"
            continue
        if i > 0 and segs[i - 1] != "**":
            out += "/"
        for c in seg:
            out += "[^/]*" if c == "*" else "[^/]" if c == "?" else re.escape(c)
    return re.compile(out)


def check_glob(pattern: str) -> None:
    """`**` only as a whole segment (gitignore's rule)."""
    if any("**" in seg and seg != "**" for seg in pattern.split("/")):
        raise XinError(f"{pattern!r}: `**` only as a whole segment (`qc/**`, `**/report`, `a/**/b`)")


# ---------------------------------------------------------------- the tree


class State:
    def __init__(self) -> None:
        self.nodes: dict[str, NodeDef] = {}
        self.sets: list[SetOp] = []
        self.replaces: list[ReplaceOp] = []  # D-200
        self.blocks: list[Block] = []  # D-203: every `under` that changes something
        self.set_cache: dict[str, dict[str, Any]] = {}  # fields after `set`, before `replace`
        self.keeps_cache: dict[ReplaceOp, set[str]] = {}  # `keeps`
        self.jobs_cache: dict[SetOp, bool] = {}  # `fits`: is a job among the nodes an op is about?
        self.nested_reads: set[str] = set()  # what nested projects' programs read (D-205)
        self.recipes: dict[str, str] = {}  # `recipe`, by job
        self.now_recipes: dict[str, str] = {}  # `recipe_now`, by job
        self.importing: list[Importing] = []  # the modules being imported, innermost last
        self.bases: dict[tuple[Any, ...], Any] = {}  # `made_base`
        self.changes: dict[str, dict[str, list[Stack]]] = {}  # job → field → what changed it last
        self.calling: SetOp | None = None  # whose function runs
        # job → its `given`, `script_inputs` and `script_env` after `set`, where one changed them
        self.parts: dict[str, tuple[dict[str, Any], dict[str, Any], dict[str, str]]] = {}
        self.frozen: dict[str, tuple[Any, Stack]] = {}
        self.pending: list[tuple[str, str, str, str, asyncio.Future[Any]]] = []  # job, output, path, mode
        self.waiting: dict[int, asyncio.Future[Any]] = {}  # D-139: reads sent, by id, not yet answered
        self.read_ids = 0
        self.reads: list[Read[Any]] = []  # every read, to report those never awaited
        self.flush_scheduled = False
        self.modules: dict[str, str] = {}  # name → file or package dir (xin.use)
        self.editors: dict[str, tuple[str, str, Stack]] = {}  # D-102: root → job, output, where
        self.cache: dict[str, dict[str, Any]] = {}  # effective fields; cleared by every change
        self.exports: dict[str, list[ExportOp]] = {}  # D-61
        self.unexports: dict[str, list[ExportOp]] = {}  # D-98: applied after all additions
        self.flakes: dict[str, list[Flake]] = {}  # D-64: by name, one per pin
        self.follows: dict[str, tuple[str, Stack]] = {}  # D-64: name → (url, where)
        self.stores: dict[str, Store | Remote] = {}  # D-69: in declaration order
        self.retention: tuple[dict[str, Any], Stack] | None = None  # D-116
        self.fetch_hosts: dict[str, tuple[dict[str, Any], Stack]] = {}  # D-121: host → (settings, where)

    def changed(self) -> None:
        self.cache.clear()
        self.set_cache.clear()
        self.keeps_cache.clear()
        self.jobs_cache.clear()
        self.recipes.clear()
        self.now_recipes.clear()

    def all_sets(self) -> list[SetOp]:
        return [*(b.set for b in self.blocks if b.set is not None), *self.sets]

    def all_replaces(self) -> list[ReplaceOp]:
        return [*(op for b in self.blocks for op in b.replaces), *self.replaces]

    def sets_of(self, n: NodeDef) -> list[SetOp]:
        """What changes `n`, but for `replace`: the `under`s it is in, then the patterns that match it."""
        return [op for op in (*(b.set for b in n.blocks if b.set is not None), *self.sets) if n.takes(op)]

    def replaces_of(self, n: NodeDef) -> list[ReplaceOp]:
        return [op for op in (*(op for b in n.blocks for op in b.replaces), *self.replaces) if n.takes(op)]

    def nodes_of(self, op: SetOp | ReplaceOp) -> list[str]:
        """The nodes `op` is about."""
        return [id for id in (self.nodes if op.block is None else op.block.nodes) if self.nodes[id].takes(op)]

    def recipe(self, id: str) -> str:
        """What tells whether two nodes are the same thing (D-201): the declaration of `id` without its
        id and `meta` (resources, placement), the nodes it uses compared the same way. As declared:
        no `set`, `replace` or `under` changes it. One never declared, or `oh_…`, is itself."""
        return self._recipe(id, self.recipes, lambda n: n.fields)

    def recipe_now(self, id: str) -> str:
        """`recipe` after every change."""
        return self._recipe(id, self.now_recipes, self.effective)

    def _recipe(self, id: str, known: dict[str, str], fields: Callable[[NodeDef], dict[str, Any]]) -> str:
        if (hit := known.get(id)) is not None:
            return hit
        if (n := self.nodes.get(id)) is None:
            return id
        known[id] = id  # nodes that need each other: an error elsewhere

        def ref(r: str) -> str:
            job, *rest = _split_ref(r)
            return json.dumps([self._recipe(job, known, fields), *rest])

        vals = {k: _map_refs(v, ref) if k == "inputs" or (k == "base" and n.kind in BUILDS) else v for k, v in fields(n).items()}
        if n.made_by is not None:  # a default an `under` may have taken the place of
            vals["base"] = f"made by {builtins.id(n.made_by)}"
        text = json.dumps([n.kind, emit(n, vals)["drv"]], sort_keys=True)
        known[id] = out = hashlib.sha256(text.encode()).hexdigest()
        return out

    # declaring

    def declare(
        self,
        id: str,
        kind: str,
        fields: dict[str, Any],
        stack: Stack,
        *,
        full: bool = False,
        group: str | None = None,
        made_by: Callable[[], Ref] | None = None,
    ) -> Node:
        """Declare a node. Declaring the same job id again with the same fields (as declared, not
        as changed by `set` since) returns the same node; with other fields it is an error.
        `full`: `id` has the prefix already, or none (a script's literal, named by its text)."""
        id = id if full else full_id(id)
        if self.importing:
            self.importing[-1].declared.setdefault(id, stack)
        for k, v in fields.items():
            try:
                unawaited(v, f"{id}: {k}")
            except XinError as e:
                raise XinError(f"{e}\n{where(stack, 'declared')}") from None
        n = NodeDef(id, kind, {k: v for k, v in fields.items() if v is not None}, stack, group)
        n.made_by = made_by
        if not full:  # a script's text is shared by all jobs: it is in no `under`
            n.blocks = _blocks.get()
            for b in n.blocks:
                b.nodes[id] = None
        if old := self.nodes.get(id):
            if d := _diff(old, n):
                raise XinError(f"{id} is declared twice, differently:\n{d}\n{old.declared()}\n{where(stack, 'again')}")
            old.also.append(stack)
            if new := tuple(b for b in n.blocks if b not in old.blocks):  # in both (D-203)
                old.blocks += new
                self.changed()
            return Node(id)
        self.check(n, n.fields, [])
        self.nodes[id] = n
        self.changed()
        return Node(id)

    # named flakes (D-64)

    def flake(self, name: str, url: str, stack: Stack, override_inputs: Mapping[str, str | Flake] | None = None) -> Flake:
        if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z0-9._+-]+", name):  # pyright: ignore[reportUnnecessaryIsInstance]
            word = re.sub(r"[^A-Za-z0-9._+-]+", "-", name.rsplit("/", 1)[-1]).strip("-") if isinstance(name, str) else ""  # pyright: ignore[reportUnnecessaryIsInstance]
            word = word or "nixpkgs"
            raise XinError(
                f"xin.flake({name!r}, …): a flake's name is one word of letters, digits and . _ + - (like {word!r}).\n"
                "It isn't a job id: it is the key `xin.project.follow` matches, the same for every library (like an input's name in a "
                "Nix flake), so it can't be put under a prefix.\n"
                f"Where its jobs go is up to you: {word}.pkg('tool', id='flakes/{word}/tool'), "
                f"{word}.with_(under='flakes/{word}').pkg('tool'), and its source as a job: {word}.source_node() "
                f"(at flakes/{word})\n{where(stack, 'declared')}"
            )
        if not isinstance(url, str) or not url:  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"xin.flake({name!r}, {url!r}): the second argument is a flake url, like 'github:NixOS/nixpkgs/<rev>' or './flakes/{name}'\n{where(stack, 'declared')}")
        overrides: list[tuple[str, str | Flake]] = []
        for path, r in sorted((override_inputs or {}).items()):
            at = f"xin.flake({name!r}, …, override_inputs={{{path!r}: …}})"
            if not isinstance(path, str) or not re.fullmatch(r"[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*", path):  # pyright: ignore[reportUnnecessaryIsInstance]
                raise XinError(
                    f"{at}: an input path is the input's name in the flake's flake.nix (`nixpkgs`), or a path "
                    f"into an input's own inputs (`utils/nixpkgs`)\n{where(stack, 'declared')}"
                )
            if isinstance(r, Flake):
                if r.override_inputs:
                    raise XinError(
                        f"{at}: {r!r} has inputs overridden itself; Nix replaces an input by a flake reference only, "
                        f"so give the inner override here: override_inputs={{'{path}/<input>': …}}\n{where(stack, 'declared')}"
                    )
            elif not isinstance(r, str) or not r:  # pyright: ignore[reportUnnecessaryIsInstance]
                raise XinError(f"{at}: a flake url, or a flake (xin.flake), not {r!r}\n{where(stack, 'declared')}")
            overrides.append((path, r))
        f = Flake(name, url, stack, tuple(overrides))
        pins = self.flakes.setdefault(name, [])
        for old in pins:
            if old == f:
                return old
        pins.append(f)
        return f

    def declare_store(self, new: Store | Remote) -> Store | Remote:
        what = "store" if isinstance(new, Store) else "remote"
        if not re.fullmatch(r"[A-Za-z0-9._-]+", new.name):
            raise XinError(f"xin.{what}({new.name!r}, …): a name of [A-Za-z0-9._-]\n{where(new.stack, 'declared')}")
        old = self.stores.get(new.name)
        if old is not None:
            if type(old) is type(new) and old._key() == new._key():  # pyright: ignore[reportPrivateUsage]
                return old
            raise XinError(
                f"{new.name!r} is declared twice, differently: {old!r} and {new!r}\n"
                f"{where(old.stack, 'declared')}\n{where(new.stack, 'declared')}"
            )
        if isinstance(new, Store) and new.default:
            for o in self.stores.values():
                if isinstance(o, Store) and o.default:
                    raise XinError(
                        f"two default stores, {o.name!r} and {new.name!r}\n{where(o.stack, 'declared')}\n{where(new.stack, 'declared')}"
                    )
        self.stores[new.name] = new
        return new

    def top_level(self) -> dict[str, Any]:
        """`stores`, `remotes` and `defaults` for the graph (D-69)."""
        out: dict[str, Any] = {}
        stores = [s._emit() for s in self.stores.values() if isinstance(s, Store) and not s.local]  # pyright: ignore[reportPrivateUsage]
        remotes = [r._emit() for r in self.stores.values() if isinstance(r, Remote)]  # pyright: ignore[reportPrivateUsage]
        if stores:
            out["stores"] = stores
        if remotes:
            out["remotes"] = remotes
        default = next((s.name for s in self.stores.values() if isinstance(s, Store) and s.default), None)
        if default:
            out["defaults"] = {"meta": {"store": default}}
        if self.retention is not None:
            out["retention"] = self.retention[0]
        if self.fetch_hosts:
            out["fetch"] = {"hosts": {h: settings for h, (settings, _) in sorted(self.fetch_hosts.items())}}
        return out

    def configure_fetch(self, host: str, settings: dict[str, Any], stack: Stack) -> None:
        """`xin.project.configure_fetch` (D-121): again with the same settings is fine (a library and
        the project may both say it), other ones are an error."""
        old = self.fetch_hosts.get(host)
        if old is not None and old[0] != settings:
            said = [", ".join(f"{k}={v!r}" for k, v in s.items()) for s in (old[0], settings)]
            raise XinError(
                f"xin.project.configure_fetch({host!r}): {said[0]} and {said[1]}\n"
                + f"{where(old[1], 'declared')}\n{where(stack, 'declared')}"
            )
        self.fetch_hosts.setdefault(host, (settings, stack))

    def declare_retention(self, policy: dict[str, Any], stack: Stack) -> None:
        """`xin.project.retention` (D-116): once per program."""
        if self.retention is not None:
            raise XinError(f"xin.project.retention is declared twice\n{where(self.retention[1], 'declared')}\n{where(stack, 'declared')}")
        self.retention = (policy, stack)

    def check_stores(self, nodes: dict[str, Any]) -> None:
        """Every `store=` names a declared store, not a remote (D-69)."""
        for id, n in nodes.items():
            name = n.get("meta", {}).get("store")
            if name is None:
                continue
            decl = self.stores.get(name)
            if isinstance(decl, Store):
                continue
            stack = self.nodes[id].stack
            for op in sorted(self.sets_of(self.nodes[id]), key=lambda op: op.rank):
                if op.fields.get("store") is not None:
                    stack = op.stack
            if isinstance(decl, Remote):
                raise XinError(f"{id}: store={name!r} is a remote: outputs get there with `xin push`, not store=\n{where(stack, 'given')}")
            known = ", ".join(n for n, d in self.stores.items() if isinstance(d, Store)) or "none"
            raise XinError(
                f"{id}: store={name!r} is not declared: `xin.project.store({name!r}, path)` (declared: {known})\n{where(stack, 'given')}"
            )

    def flake_url(self, f: Flake) -> str:
        follow = self.follows.get(f.name)
        return follow[0] if follow else f.url

    def flake_overrides(self, f: Flake) -> dict[str, str]:
        """A flake's overridden inputs as the graph has them (D-141): a flake given as one is
        its url, after `follow`."""
        return {p: self.flake_url(r) if isinstance(r, Flake) else r for p, r in f.override_inputs}

    def follow(self, name: str, url: str, stack: Stack) -> None:
        if (old := self.follows.get(name)) is not None:
            if old[0] != url:
                raise XinError(
                    f"xin.project.follow({name!r}): two urls\n  {old[0]}\n{where(old[1], 'followed')}\n  {url}\n{where(stack, 'followed')}"
                )
            return
        self.follows[name] = (url, stack)
        self.changed()
        # A node already read must come out the same: its flake, or a flake it overrides an
        # input with (D-141), may have this name.
        for id, (emitted, rstack) in self.frozen.items():
            n = self.nodes[id]
            if n.kind == "nix" and emit(n, self.effective(n)) != emitted:
                del self.follows[name]
                self.changed()
                raise XinError(
                    f"xin.project.follow({name!r}) would change {id}, which the program read before: what it read came "
                    f"from the old url, so follow before the first read\n{where(rstack, 'read')}\n{where(stack, 'followed')}"
                )

    def flake_warnings(self) -> list[str]:
        out: list[str] = []
        for name, pins in sorted(self.flakes.items()):
            if len(pins) > 1 and name not in self.follows:
                places = "\n".join(f"  {f.url}\n{where(f.stack, 'declared')}" for f in pins)
                out.append(
                    f"warning: flake {name!r} has {len(pins)} pins, each with its own packages; "
                    f"`xin.project.follow({name!r}, url)` makes them one\n{places}"
                )
        return out

    def redeclared(self) -> list[str]:
        """Nodes declared the same way more than `REDECLARED` times: each declaration after the
        first is compared with it, a cost a large program notices. One warning per place in the
        program they come from (a call in a loop): the nodes a call makes come together."""
        by_place: dict[Frame | None, list[NodeDef]] = {}
        for n in self.nodes.values():
            if len(n.also) + 1 > REDECLARED:
                by_place.setdefault(n.stack[0] if n.stack else None, []).append(n)
        out: list[str] = []
        for ns in by_place.values():
            # First the one declared most often, nearest the call: the function to keep.
            ns.sort(key=lambda n: (-len(n.also), len(n.stack), n.id))
            shown = ", ".join(f"{n.id} ({len(n.also) + 1} times)" for n in ns[:3])
            more = f" and {len(ns) - 3} more" if len(ns) > 3 else ""
            out.append(
                f"{shown}{more}: declared again and again, the same each time. Every declaration after "
                "the first is compared with it, which slows the program down: make the node once and "
                "keep it, e.g. call the function that makes it before the loop"
                f"\n{where(ns[0].stack, 'declared')}"
            )
        return out

    def not_in_a_function(self, what: str, stack: Stack) -> None:
        if self.importing:
            raise self.importing[-1].refuse(f"calls `{what}`", stack, "")
        if self.calling is not None:
            raise XinError(f"{what} inside a function given to `set`: it runs when the graph is written\n{where(stack, 'called')}")

    def add_set(self, pattern: str, fields: dict[str, Any], stack: Stack, *, exact: bool) -> None:
        self.not_in_a_function("set", stack)
        if "override" in fields:
            raise XinError(
                f"{pattern}: set has no override= any more: a change wins over the declaration, the project's over a "
                f"library's, and a job's by its id over a pattern's. Leave it out\n{where(stack, 'set')}"
            )
        op = self.set_op(pattern, fields, stack, exact=exact)
        n = self.nodes.get(pattern)
        recipe = [k for k in (*op.fields, *op.functions) if k in DRV + NET_DRV or (n is not None and n.kind not in BUILDS and k not in KIND_META[n.kind])]
        if exact and pattern in self.frozen and recipe:
            raise XinError(
                f"{pattern} can't be changed: the program read it before, and what it read came from the recipe as it was\n"
                f"{where(self.frozen[pattern][1], 'read')}\n{where(stack, 'changed')}"
            )
        self.sets.append(op)
        self.changed()

    @staticmethod
    def set_op(pattern: str, fields: dict[str, Any], stack: Stack, *, exact: bool, block: Block | None = None) -> SetOp:
        for k, v in fields.items():
            try:
                unawaited(v, f"{pattern}: {k}")
            except XinError as e:
                raise XinError(f"{e}\n{where(stack, 'set')}") from None
        functions = {k: v for k, v in fields.items() if callable(v)}
        for k in ("script", "args"):
            if k in functions:
                raise XinError(
                    f"{pattern}: {k}= can't be a function: scripts are rendered from templates. Give the whole {k}, or "
                    f"swap a node in it with `replace(old, new)`\n{where(stack, 'set')}"
                )
        conv = convert_fields({k: v for k, v in fields.items() if k not in functions}, f"{pattern}: ")
        return SetOp(pattern, conv, functions, stack, exact=exact, block=block)

    @staticmethod
    def replace_op(pattern: str, old: Ref, new: Ref, stack: Stack, *, exact: bool, block: Block | None = None) -> ReplaceOp:
        try:
            for what, v in (("old", old), ("new", new)):
                unawaited(v, f"{pattern}: replace: {what}")
            op = ReplaceOp(pattern, old, new, stack, exact=exact, block=block)
        except XinError as e:
            raise XinError(f"{e}\n{where(stack, 'replaced')}") from None
        if op.old == op.new:
            raise XinError(f"{pattern}: replace: old and new are both {op.show(op.old)}\n{where(stack, 'replaced')}")
        return op

    def add_replace(self, pattern: str, old: Ref, new: Ref, stack: Stack, *, exact: bool) -> None:
        self.not_in_a_function("replace", stack)
        op = self.replace_op(pattern, old, new, stack, exact=exact)
        if exact and pattern in self.frozen:
            raise XinError(
                f"{pattern} can't be changed: the program read it before, and what it read came from the recipe as it was\n"
                f"{where(self.frozen[pattern][1], 'read')}\n{where(stack, 'replaced')}"
            )
        self.replaces.append(op)
        self.changed()

    # resolving

    def effective(self, n: NodeDef) -> dict[str, Any]:
        """The fields of a node after every `set`, then every `replace`."""
        if (hit := self.cache.get(n.id)) is not None:
            return hit
        vals = self.after_sets(n)
        vals = self.replaced(n, vals)
        self.cache[n.id] = vals
        return vals

    def redirect(self, n: NodeDef, jobs: set[str] | None = None) -> Callable[[str], tuple[str, ReplaceOp | None]] | None:
        """What each reference of `n` becomes by `replace` (D-200), and by which: each once, whatever
        others do. `None`: nothing changes. `jobs`: those it refers to, to look no further."""
        if not (ops := self.replaces_of(n)):
            return None
        used = {self.recipe(j) for j in jobs} if jobs is not None else set[str]()
        ops = [
            op for op in ops if (jobs is None or self.recipe(op.old.job) in used) and self.recipe(n.id) not in self.keeps(op)
        ]
        if not ops:
            return None

        def fn(ref: str) -> tuple[str, ReplaceOp | None]:
            r = _split_ref(ref)
            hits = [op for op in ops if op.takes(r)]
            if not hits:
                return ref, None
            for op in hits:
                op.used = True
            best = max(op.rank for op in hits)
            hits = [op for op in hits if op.rank == best]
            new = hits[0].apply(ref, n.id)
            for op in hits[1:]:
                if (other := op.apply(ref, n.id)) != new:
                    raise XinError(
                        f"{n.id}: {ref} is replaced twice, differently\n"
                        f"{where(hits[0].stack, f'by {new}')}\n{where(op.stack, f'by {other}')}"
                    )
            return new, hits[0]

        return fn

    def replaced(self, n: NodeDef, vals: dict[str, Any]) -> dict[str, Any]:
        """`vals` with the references `replace` changes."""
        fields = [f for f in ("inputs", "base") if f in vals and (f != "base" or n.kind in BUILDS)]
        fn = self.redirect(n, {_job_of(r) or r for f in fields for r in _refs_in(vals[f])})
        if fn is None:
            return vals
        done: dict[ReplaceOp, None] = {}
        changes = dict(self.changes.get(n.id, {}))
        for f in fields:
            by: dict[ReplaceOp, None] = {}

            def one(ref: str, by: dict[ReplaceOp, None] = by) -> str:
                new, op = fn(ref)
                if op is not None:
                    by[op] = None
                return new

            vals = vals | {f: _map_refs(vals[f], one)}
            if by:
                changes[f] = [*changes.get(f, []), *(op.stack for op in by)]
                done |= by
        self.changes[n.id] = changes
        if done:
            self.check(n, vals, list(done))
        return vals

    def clone(self, ids: dict[str, str], stack: Stack) -> None:
        """Copy jobs as they are now (D-200), old id → new id; among themselves the copies refer to
        each other."""
        self.not_in_a_function("clone", stack)
        copies: list[NodeDef] = []

        def moved(ref: str) -> str:
            job = _job_of(ref)
            return ids[job] + ref[len(job) :] if job in ids else ref

        for id, new in ids.items():
            n = self.nodes.get(id)
            if n is None:
                raise XinError(f"{id} isn't declared (yet), so there is nothing to clone\n{where(stack, 'cloned')}")
            if id == new:
                raise XinError(f"{id}: a clone needs an id of its own\n{where(stack, 'cloned')}")
            vals = self.effective(n)
            c = NodeDef(new, n.kind, {k: _map_refs(v, moved) if k in ("inputs", "base") else v for k, v in vals.items()}, stack, n.group)
            # As they are after `set`, then `replace`, then the move: what a later `set` starts from.
            self.move_parts(n, c, moved)
            c.origin, c.changes, c.blocks, c.nested = n, self.changes.get(id, {}), _blocks.get(), n.nested
            c.had = n.had | {*self.sets_of(n), *self.replaces_of(n)}
            copies.append(c)
        for c in copies:
            if c.id in self.nodes:
                raise XinError(f"{c.id} is taken already\n{self.nodes[c.id].declared()}\n{where(stack, 'cloned')}")
            self.check(c, c.fields, [])
            self.nodes[c.id] = c
            for b in c.blocks:
                b.nodes[c.id] = None
        self.changed()

    def move_parts(self, n: NodeDef, into: NodeDef, moved: Callable[[str], str]) -> None:
        """Give `into` what a later `set` of `n` starts from: its inputs, variables, tools and builder
        as they are now, the references changed by `moved`."""
        given, script_inputs, script_env = self.parts.get(n.id, (n.given, n.script_inputs, n.script_env))
        fn = self.redirect(n)

        def to(ref: str) -> str:
            return moved(fn(ref)[0] if fn is not None else ref)

        into.given = dict(given)
        if "inputs" in given:
            into.given["inputs"] = _map_refs(given["inputs"], to)
        if isinstance(path := given.get("path"), list):
            into.given["path"] = [Tool(to(x.ref)) if isinstance(x, Tool) else x for x in path]  # pyright: ignore[reportUnknownVariableType]
        into.script_inputs, into.script_env = _map_refs(script_inputs, to), script_env
        into.builder = n.builder._moved(to) if n.builder is not None else None  # pyright: ignore[reportPrivateUsage]

    def keeps(self, op: ReplaceOp) -> set[str]:
        """The recipes `op` leaves alone: its `new` and what that needs, so that `new` may be
        made from `old` (as with Nix's `prev`)."""
        if (hit := self.keeps_cache.get(op)) is not None:
            return hit
        seen: set[str] = set()
        todo = [op.new.job]
        while todo:
            id = todo.pop()
            if id in seen or (n := self.nodes.get(id)) is None:  # not declared: `closure` says so
                continue
            seen.add(id)
            todo += self.needs(n, self.after_sets(n))
        self.keeps_cache[op] = keeps = {self.recipe(id) for id in seen}
        return keeps

    @staticmethod
    def needs(n: NodeDef, vals: dict[str, Any]) -> list[str]:
        refs = list(_refs_in(vals.get("inputs", {})))
        if n.kind in BUILDS:
            refs.append(vals.get("base", ""))
        return [j for r in refs if r and (j := _job_of(r))]

    def check_replaces(self) -> None:
        """Every `replace` replaced something."""
        for op in self.all_replaces():
            if op.used:
                continue
            old = op.show(op.old)
            if not (matched := self.nodes_of(op)):
                raise self.about_none(op, "replaced")
            users = sorted(
                id
                for id, n in self.nodes.items()
                if (v := self.after_sets(n)) and any(op.takes(_split_ref(r)) for f in ("inputs", "base") for r in _refs_in(v.get(f)))
            )
            if kept := [id for id in users if id in matched]:
                why = f"only {', '.join(kept[:3])}, which {op.show(op.new)} is made from (or is), and that keeps {old}"
            elif users:
                why = f"used by {', '.join(users[:3])}" + (f" and {len(users) - 3} more" if len(users) > 3 else "")
            else:
                why = "no job uses it"
            which = "no job declared inside" if op.block is not None else "no matching job"
            raise XinError(f"{op.what}: {which} uses {old} ({why})\n{where(op.stack, 'replaced')}")

    @staticmethod
    def about_none(op: SetOp | ReplaceOp, verb: str) -> XinError:
        why = "declares nothing inside, so there is nothing to change" if op.block is not None else "matches no node"
        return XinError(f"{op.what} {why}\n{where(op.stack, verb)}")

    def check_sets(self) -> None:
        """Every `set` and `under` changed something, by each of its fields (D-203)."""
        for op in self.all_sets():
            if not op.used:
                raise self.about_none(op, "set")
            for k in (*op.fields, *op.functions):
                if k in op.fit:
                    continue
                kinds = sorted({self.nodes[id].kind for id in self.nodes_of(op)})
                fields = {*Fields.__optional_keys__, *(f for kind in KIND_FIELDS for f in KIND_FIELDS[kind] + KIND_META[kind])}
                if k not in fields:
                    close = difflib.get_close_matches(k, sorted(fields), n=1)
                    why = f"unknown field {k!r}" + (f". Did you mean {close[0]!r}?" if close else "")
                else:
                    at = "what is declared inside" if op.block is not None else "what it matches"
                    why = f"{k}= fits nothing: {at} is of kind {', '.join(kinds)}"
                raise XinError(f"{op.what}: {why}\n{where(op.stack, 'set')}")

    def replace_warnings(self) -> list[str]:
        """Matched jobs that still get `old` inside a tool that isn't matched (D-200): on their `path`
        or as their base, and there among the inputs, at any depth. Data that was made with `old`
        isn't meant."""
        out: list[str] = []
        for op in self.all_replaces():
            found: list[list[str]] = []
            keeps = self.keeps(op)
            for id in sorted(self.nodes_of(op)):
                n = self.nodes[id]
                if n.kind not in BUILDS or self.recipe(id) in keeps:
                    continue
                vals = self.effective(n)
                inputs = vals.get("inputs", {})
                tools = [r for k in vals.get("path", []) for r in _refs_in(inputs.get(k))]
                if way := self.way_to(op, id, [*tools, vals.get("base", "")], keeps):
                    found.append(way)
            if found:
                more = f" (and {len(found) - 1} more jobs)" if len(found) > 1 else ""
                out.append(
                    f"{op.show(op.old)} is replaced in {op.what}, but still in a tool used there: "
                    f"{' → '.join(found[0])}{more}. That tool is as it was: replace it by one made with "
                    f"{op.show(op.new)}, or include it in the replacement\n{where(op.stack, 'replaced')}"
                )
        return out

    def way_to(self, op: ReplaceOp, id: str, refs: list[str], keeps: set[str]) -> list[str] | None:
        """How `id` gets `op.old` inside its tools `refs`, breadth first."""
        seen: set[str] = set()
        todo = [([id], r) for r in refs if r]
        for way, r in todo:  # grows
            parts = _split_ref(r)
            if len(way) > 1 and op.takes(parts):
                return [*way, op.show(parts)]
            if parts.job in seen or self.recipe(parts.job) in keeps or (n := self.nodes.get(parts.job)) is None:
                continue
            seen.add(parts.job)
            vals = self.effective(n)
            own = set(vals.get("path", []))  # what it was made with, not what it holds
            todo += [([*way, parts.job], x) for k, v in vals.get("inputs", {}).items() if k not in own for x in _refs_in(v)]
        return None

    def after_sets(self, n: NodeDef) -> dict[str, Any]:
        if (hit := self.set_cache.get(n.id)) is not None:
            return hit
        ops = sorted(self.sets_of(n), key=lambda op: op.rank)  # stable: then as called
        vals, won = dict(n.fields), dict[str, Any]()
        self.changes[n.id] = changes = dict(n.changes)
        if ops:
            known = self.known_fields(n)
            by_field: dict[str, list[SetOp]] = {}
            for op in ops:
                op.used = True
                for k in (*op.fields, *op.functions):
                    if op.exact:
                        if k not in known:
                            self.check(n, vals | {k: None}, [op])
                    elif not self.fits(k, n, op):
                        continue  # an ingest has no `cpus` (D-203); `check_sets`: one node must have it
                    op.fit.add(k)
                    by_field.setdefault(k, []).append(op)
            if "script" in by_field and "args" in by_field:
                # The args a weaker `set` gave with its script go with it.
                best = max(op.rank for op in by_field["script"])
                by_field["args"] = [op for op in by_field["args"] if op.rank >= best]
            for k, field_ops in by_field.items():
                if field_ops:
                    won[k], changes[k] = self.settle(n, k, field_ops)
            vals |= won
        if n.kind in BUILDS and won.keys() & {"script", "args", "inputs", "env", "path"}:
            self.assemble(n, vals, won, [op.stack for op in ops])
        vals = {k: v for k, v in vals.items() if v is not None}
        if isinstance(vals.get("watch"), (Template, Plain)):  # `set(watch=…)`
            vals["watch"] = _watch_script(
                n.id, vals["watch"], vals.get("inputs", {}), vals.get("env", {}), vals.get("list_env", True) is not False
            )
        if ops:
            self.check(n, vals, ops)
        self.set_cache[n.id] = vals
        return vals

    def settle(self, n: NodeDef, k: str, ops: list[SetOp]) -> tuple[Any, list[Stack]]:
        """The field `k` of `n` after `ops`, weakest first (D-200), and the lines that made it."""
        plain = [op for op in ops if k in op.fields]
        start: Any = None
        by: list[Stack] = []
        if plain:
            plain = [op for op in plain if op.rank == plain[-1].rank]
            for op in plain[1:]:
                if op.fields[k] != plain[0].fields[k]:
                    raise XinError(
                        f"{n.id}: {k} is set twice, differently, and neither wins (the project wins over a library, "
                        "a job by its id over a pattern, both over `under`)\n"
                        f"{where(plain[0].stack, f'{k} = {_short(plain[0].fields[k])}')}\n{where(op.stack, f'{k} = {_short(op.fields[k])}')}"
                    )
            start, by = plain[0].fields[k], [plain[0].stack]
        elif n.kind in BUILDS and k in ("inputs", "env", "path"):
            start = n.given.get(k)
        else:
            start = n.fields.get(k)
        fns = [op for op in ops if k in op.functions and (not plain or op.rank >= plain[0].rank)]
        out = start
        for op in fns:
            out = self.call(op, n, k, out)
        if len({id(op.task) for op in fns if op.task is not None}) > 1:
            # Tasks take turns as their reads are answered (D-139): the order must not matter.
            tasks = list(dict.fromkeys(id(op.task) for op in fns))
            other = start
            for op in sorted(fns, key=lambda op: (op.rank, -tasks.index(id(op.task)))):
                other = self.call(op, n, k, other)
            if other != out:
                places = "\n".join(where(op.stack, "set") for op in fns)
                raise XinError(
                    f"{n.id}: {k} is changed by functions in several tasks, and what comes out depends on which task is "
                    f"first ({_short(out)} or {_short(other)}): change it in one place\n{places}"
                )
        return out, by + [op.stack for op in fns]

    def call(self, op: SetOp, n: NodeDef, k: str, value: Any) -> Any:
        """The function `op` gives for `k`, on `value` as the graph has it."""
        old = _as_given(k, value)
        self.calling = op
        try:
            new = op.context.copy().run(op.functions[k], old)
        except XinError as e:
            raise XinError(f"{n.id}: {k}: in the function given to `set`: {e}\n{where(op.stack, 'set')}") from None
        except Exception as e:
            raise XinError(
                f"{n.id}: {k}: the function given to `set` failed on {_short(old)}: {type(e).__name__}: {e}\n{where(op.stack, 'set')}"
            ) from e
        finally:
            self.calling = None
        if new is None:
            if old is None:
                return None
            raise XinError(f"{n.id}: {k}: the function given to `set` returned None for {_short(old)}: does it `return`?\n{where(op.stack, 'set')}")
        try:
            unawaited(new, f"{n.id}: {k}")
            return convert_fields({k: new}, f"{n.id}: ")[k]
        except (XinError, TypeError, AttributeError) as e:
            raise XinError(f"{e}\n{where(op.stack, 'set')}") from None

    def assemble(self, n: NodeDef, vals: dict[str, Any], won: dict[str, Any], stacks: list[Stack]) -> None:
        """Put a build's inputs and variables together again after `set`: those given, those its
        script uses and the tools on its `path`. A new script is rendered (in the node's
        language, D-63)."""
        inputs = Named((won["inputs"] if "inputs" in won else n.given.get("inputs")) or {})
        env = Named((won["env"] if "env" in won else n.given.get("env")) or {})
        if "script" in won:
            conv = {k: won[k] for k in ("script", "args") if k in won} | {"list_env": vals.get("list_env", True)}
            rendered = _script(conv, n.builder, inputs, env, stacks[-1])
            assert rendered is not None
            # The args rendered for the declared script go with it (D-134).
            vals["script"], _, vals["fork"], vals["args"] = rendered
            used = dict(inputs.used), dict(env.used)
        elif "args" in won:
            changed = "\n".join(where(st, "changed") for st in stacks)
            raise XinError(f"{n.id}: args= can only be set together with script=\n{n.declared()}\n{changed}")
        else:
            for into, used in ((inputs, n.script_inputs), (env, n.script_env)):
                for name, v in used.items():
                    into.setdefault(name, v)  # one given under the script's name takes its place
            used = {k: inputs[k] for k in n.script_inputs}, {k: env[k] for k in n.script_env}
        self.parts[n.id] = (n.given | {k: won[k] for k in ("inputs", "env", "path") if k in won}, *used)
        path = won["path"] if "path" in won else n.given.get("path")
        if path is not None or n.builder is not None:
            for name in [path] if isinstance(path, str) else path or []:
                if isinstance(name, str) and name in (had := n.fields.get("inputs", {})):
                    inputs.setdefault(name, had[name])  # a name the declared `path=` made
            vals["path"] = place_tools(path or [], n.builder, inputs)
        vals["inputs"], vals["env"] = dict(inputs) or None, dict(env) or None

    @staticmethod
    def known_fields(n: NodeDef) -> tuple[str, ...]:
        if n.kind in BUILDS:
            return _drv(n.kind) + RESOURCES + META
        return KIND_FIELDS[n.kind] + KIND_META[n.kind]

    def fits(self, k: str, n: NodeDef, op: SetOp) -> bool:
        """Has `n` the field `k` that the pattern or `under` of `op` changes (D-203)? What it hasn't is
        skipped. An option of jobs is theirs if there is a job among the nodes: `path=` then isn't for
        an ingest, whose `path` is another thing."""
        if n.kind in BUILDS:
            meta = KIND_META[n.kind]
            return k in _drv(n.kind) or k == "args" or k in meta or ("resources" in meta and k in RESOURCES)
        if k not in KIND_FIELDS[n.kind] + KIND_META[n.kind]:
            return False
        if k not in JOB_FIELDS:
            return True
        if op not in self.jobs_cache:
            self.jobs_cache[op] = any(self.nodes[id].kind in BUILDS for id in self.nodes_of(op))
        return not self.jobs_cache[op]

    def check(self, n: NodeDef, vals: dict[str, Any], ops: Sequence[SetOp | ReplaceOp]) -> None:
        known = self.known_fields(n)
        bad = [k for k in vals if k not in known]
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
            for j in self.needs(n, self.effective(n)):
                if j not in self.nodes:
                    raise XinError(f"{id}: refers to {j!r}, which is never declared\n{n.declared()}")
                todo.append(j)
        return sorted(seen)

    def kept(self, exported: set[str]) -> list[str]:
        """The nodes the graph has: not those only there to be replaced (D-201), which would else be
        results of the implicit `default` export. That is what `replace` or, of bases and tools, `set`
        took from the jobs using it, or was named as `old`, and nothing uses now, nor is it exported
        or read. Of a nested project (D-205), those ours uses, and what its program read:
        the snapshot is to keep that."""
        now = {id: self.needs(n, self.effective(n)) for id, n in self.nodes.items()}
        gone = {op.old.job for op in self.all_replaces()}
        olds = {self.recipe(id) for id in gone}
        for id, n in self.nodes.items():
            if n.kind not in BUILDS or id not in self.changes:
                continue
            inputs = n.fields.get("inputs", {})
            tools = {n.fields.get("base"), *(r for k in n.fields.get("path", []) for r in _refs_in(inputs.get(k)))}
            jobs = {_job_of(r) for r in tools if r}
            gone.update(j for j in set(self.needs(n, n.fields)).difference(now[id]) if j in jobs or j.startswith(SCRIPTS) or self.recipe(j) in olds)

        def reach(ids: set[str]) -> set[str]:
            seen: set[str] = set()
            todo = list(ids)
            while todo:
                if (id := todo.pop()) not in seen and id in now:
                    seen.add(id)
                    todo += now[id]
            return seen

        ours = {id for id, n in self.nodes.items() if not n.theirs}
        if not gone and len(ours) == len(self.nodes):
            return sorted(self.nodes)
        return sorted(reach((ours - reach(gone)) | exported | self.frozen.keys() | self.nested_reads))

    def graph(self, roots: list[str], *, checked: bool = True) -> dict[str, Any]:
        """The graph of `roots` and what they need, every base checked (`resolve` does that last, after
        the more specific errors)."""
        ids = self.closure(roots)
        if checked:
            self.check_bases(ids)
        nodes = {id: emit(self.nodes[id], self.effective(self.nodes[id])) for id in ids}
        if checked:
            self.check_stores(nodes)
        out = {"xin": 1, **self.top_level(), "nodes": nodes}
        # Pinned in a nested project's lock (D-205), if they are as that project has them.
        if nested := {
            id: {"project": of.project, "job": of.job}
            for id in ids
            if (of := self.nodes[id].nested) is not None
            and self.nodes[id].kind in ("fetch", "impure", "netbuild", "nix", "reference")
            and self.recipe_now(id) == of.recipe
        }:
            out["nested"] = nested
        if reads := self.nested_reads.intersection(ids):
            out["nested_reads"] = sorted(reads)
        return out

    def check_bases(self, ids: list[str]) -> None:
        for id in ids:
            n = self.nodes[id]
            if n.kind in BUILDS and "base" not in self.effective(n):
                raise XinError(
                    f"{id}: no base: give base= (the environment with /bin/sh), or bind it once: "
                    "`sh = xin.with_base(base)`, then `sh.build(…)`. A library may leave it to its user: "
                    f"`with xin.under(…, base=base):` around the call\n{n.declared()}"
                )

    def freeze(self, job: str, stack: Stack) -> list[str]:
        ids = self.closure([job])
        for id in ids:
            if id not in self.frozen:
                self.frozen[id] = (emit(self.nodes[id], self.effective(self.nodes[id])), stack)
        return ids

    def resolve(self) -> dict[str, Any]:
        for name, (_, stack) in self.follows.items():
            if name not in self.flakes:
                known = ", ".join(sorted(self.flakes)) or "none"
                raise XinError(f"xin.project.follow({name!r}): no flake has this name (declared: {known})\n{where(stack, 'followed')}")
        declared = -1
        while declared != len(self.nodes):  # a function given to `set` may declare what it adds
            declared = len(self.nodes)
            for n in list(self.nodes.values()):
                self.after_sets(n)
        self.closure(sorted(self.nodes))  # every reference must name a declared node
        for name, ops in self.unexports.items():
            if name not in self.exports:
                raise XinError(f"xin.unexport({name!r}): there is no such export{known_exports(self)}\n{where(ops[0].stack, 'unexported')}")
        exported = {name: self._export(name) for name in sorted(self.exports)}
        kept = self.kept({r.job for results in exported.values() for r in results.values()})
        g = self.graph(kept, checked=False)
        if exported:
            g["exports"] = {
                name: {
                    # The short form for one named after its job.
                    as_: sorted(r.outputs) if as_ == r.job else {"job": r.job, "outputs": sorted(r.outputs)}
                    for as_, r in results.items()
                }
                for name, results in exported.items()
            }
        self.check_sets()
        self.check_replaces()
        for id, (snap, stack) in self.frozen.items():
            if g["nodes"][id]["drv"] != snap["drv"]:  # meta (resources, placement) may still change
                ops = [where(op.stack, "changed") for op in (*self.sets_of(self.nodes[id]), *self.replaces_of(self.nodes[id]))]
                raise XinError(f"{id} was changed after the program read it: what it read came from the recipe as it was\n{where(stack, 'read')}\n" + "\n".join(ops))
        self.check_bases(kept)
        self.check_stores(g["nodes"])
        # Where each node was declared, for messages about it (not part of any recipe).
        g["locations"] = {
            id: [f"{show_path(f.filename)}:{f.lineno}" for f in self.nodes[id].stack]
            for id in kept
            if self.nodes[id].stack
        }
        # And what changed it since: by field, the lines whose value it has.
        if changes := {
            id: {k: list(dict.fromkeys(map(place, by))) for k, by in sorted(fields.items())}
            for id in kept
            if (fields := self.changes.get(id))
        }:
            g["changes"] = changes
        return g


    def export_results(self, name: str, chain: tuple[str, ...]) -> dict[str, Result]:
        """Export `name`'s results, by their names (D-204). Its additions (other
        exports, `xin.exports[...]`, taken in whole), then its removals (`xin.unexport`).
        `chain`: the exports that take this one in, to find cycles."""
        if name in chain:
            raise XinError(f"exports take each other in: {' → '.join((*chain, name))}\n{where(self.exports[name][0].stack, 'exported')}")
        results: dict[str, Result] = {}
        for op in self.exports[name]:
            for as_, id, out in op.resolve(self, (*chain, name)):
                n = self.nodes[id]
                outs = self.effective(n).get("outputs", ["out"]) if n.kind in BUILDS else ["out"]
                if out not in outs:
                    hint = ': name the outputs (`export={"pdf": True}`, or `node.out("pdf")`)' if out == "out" else ""
                    raise XinError(f"export {name!r}: {id} has no output {out!r} (it has: {', '.join(outs)}){hint}\n{where(op.stack, 'exported')}")
                r = results.setdefault(as_, Result(id, set(), op.stack))
                if r.job != id:
                    raise XinError(
                        f"export {name!r}: two results are named {as_!r}, the jobs {r.job} and {id}\n"
                        f"{where(r.stack, r.job)}\n{where(op.stack, id)}"
                    )
                r.outputs.add(out)
        for op in self.unexports.get(name, []):
            op.remove(self, name, results, (*chain, name))
        return results

    def _export(self, name: str) -> dict[str, Result]:
        """An export's results, checked as xin checks them, with stacks."""
        ops = self.exports[name]
        if name in self.nodes:
            raise XinError(f"export {name!r}: a node has this id too\n{self.nodes[name].declared()}\n{where(ops[0].stack, 'exported')}")
        if name == "adhoc" or name.endswith(("-live", "-partial")):
            raise XinError(f"export {name!r}: names can't be `adhoc` or end in `-live` or `-partial`\n{where(ops[0].stack, 'exported')}")
        results = dict(sorted(self.export_results(name, ()).items()))
        for as_, r in results.items():
            parent = as_
            while "/" in parent:
                parent = parent.rsplit("/", 1)[0]
                if parent in results:
                    raise XinError(
                        f"export {name!r}: {as_!r} lies inside {parent!r}, which is exported too (a link can't hold entries)\n"
                        f"{where(results[parent].stack, parent)}\n{where(r.stack, as_)}"
                    )
        return results


def _drv(kind: str) -> tuple[str, ...]:
    return KIND_FIELDS[kind]


def _placed(meta: dict[str, Any]) -> dict[str, Any]:
    """`meta.store` as the graph names it (D-43): a store by its name; none for the project
    store (D-129), whose outputs go there as those naming no store."""
    if isinstance(meta.get("store"), (Store, Remote)):
        meta["store"] = meta["store"].name
    if isinstance(name := meta.get("store"), str) and isinstance(s := STATE.stores.get(name), Store) and s.local:
        del meta["store"]
    return meta


def emit(n: NodeDef, vals: dict[str, Any]) -> dict[str, Any]:
    if n.kind not in BUILDS:
        kmeta = KIND_META[n.kind]
        drv = {k: STATE.flake_url(v) if isinstance(v, Flake) else v for k, v in sorted(vals.items()) if k not in kmeta}
        if isinstance(f := vals.get("flake"), Flake) and f.override_inputs:
            drv["override_inputs"] = STATE.flake_overrides(f)
        node: dict[str, Any] = {"kind": n.kind, "drv": drv}
        if meta := _placed({k: vals[k] for k in kmeta if k in vals}):
            node["meta"] = meta
        return node
    drv = {k: vals[k] for k in _drv(n.kind) if k in vals}
    meta: dict[str, Any] = _placed({k: vals[k] for k in META if k in vals})
    if "hosts" in meta:  # D-121: one may be given as a str; matched as URLs name them
        hosts = [meta["hosts"]] if isinstance(meta["hosts"], str) else meta["hosts"]
        if isinstance(hosts, (list, tuple)):  # anything else: the format says what it expects
            meta["hosts"] = sorted({h.lower() if isinstance(h, str) else h for h in hosts}, key=str)
    for k in ("host_paths", "host_env"):  # D-197: the same
        if k in meta:
            given = [meta[k]] if isinstance(meta[k], (str, os.PathLike)) else meta[k]
            if isinstance(given, (list, tuple)):
                meta[k] = [os.fspath(p) if isinstance(p, os.PathLike) else p for p in given]
    res = {k: vals[k] for k in RESOURCES if k in vals}
    if res:
        meta["resources"] = res
    if "group" not in meta and n.group:
        meta["group"] = n.group
    out: dict[str, Any] = {"kind": n.kind, "drv": drv}
    if meta:
        out["meta"] = meta
    return out


STATE = State()


# ---------------------------------------------------------------- prefixes (rule 5)

_prefix: contextvars.ContextVar[str] = contextvars.ContextVar("xin_prefix", default="")
_blocks: contextvars.ContextVar[tuple[Block, ...]] = contextvars.ContextVar("xin_blocks", default=())  # D-203

type ExportMap = Literal[False] | str | Mapping[str, bool | str]
"""What `xin.under(export=)` takes. `False` drops the exports made inside, a name sends them all
there, a dict maps them by name (`"*"`: every name it doesn't mention; `True` keeps the name)."""  # D-98


class _Mapping(NamedTuple):
    map: ExportMap
    stack: Stack
    used: set[str]
    who: str


_under_export: contextvars.ContextVar[tuple[_Mapping, ...]] = contextvars.ContextVar("xin_under_export", default=())


def mapped_export(name: str, stack: Stack) -> str | None:
    """The export `name` becomes under the enclosing `under(export=…)`s, innermost first;
    `None` if one drops it."""
    for m in reversed(_under_export.get()):
        if m.map is False:
            return None
        if isinstance(m.map, str):
            name = m.map
            continue
        key = name if name in m.map else "*" if "*" in m.map else None
        if key is None:
            raise XinError(
                f"export {name!r} is made inside `{m.who}(export=…)`, which doesn't say where it goes: "
                f"add {name!r}: \"<name>\" (or False), or \"*\" for every other name\n{where(stack, 'exported')}\n{where(m.stack, m.who)}"
            )
        m.used.add(key)
        v = m.map[key]
        if v is False:
            return None
        if isinstance(v, str):
            name = v.lstrip("/")
    return name


def _check_export_map(m: object, who: str, stack: Stack) -> ExportMap:
    def name_ok(v: object) -> bool:
        return isinstance(v, str) and bool(v.strip("/"))

    if m is False:
        return False
    if isinstance(m, str) and name_ok(m):
        return m.lstrip("/")
    if isinstance(m, Mapping):
        bad = [(k, v) for k, v in m.items() if not name_ok(k) or not (v is True or v is False or name_ok(v))]  # pyright: ignore[reportUnknownVariableType]
        if not bad:
            return {k.lstrip("/") if k != "*" else k: v.lstrip("/") if isinstance(v, str) else v for k, v in m.items()}  # pyright: ignore[reportUnknownVariableType, reportUnknownMemberType]
    raise XinError(
        f"xin.{who}(export=…): False (no exports), an export's name (all go there), or a dict "
        f"export name → new name, True or False (\"*\" for the rest), not {m!r}\n{where(stack, 'called')}"
    )


def no_slash(id: str) -> str:
    """`id`, a job id or its prefix, refused if it starts with `/` (D-201; it once meant: not under
    the prefix)."""
    if id.startswith("/"):
        raise XinError(
            f"{id!r}: a job id doesn't start with `/`: leave it out. Every id is below the `under` it is declared in; "
            f"what has the same recipe is built once, whatever its ids\n{where(user_stack(), 'given')}"
        )
    return id


def full_id(id: str) -> str:
    """`id` below the current prefix (`under`)."""
    no_slash(id)
    p = _prefix.get()
    return f"{p}/{id}" if p else id


def _under_block(who: str, title: str, fields: dict[str, Any], replace: Mapping[Ref, Ref] | None, stack: Stack) -> Block | None:
    """What `under(…)` or `nest(…)` changes, read outside the block: ids in it aren't below its prefix yet."""
    for k in NOT_UNDER:
        if k in fields:
            raise XinError(f"xin.{who}({k}=…): that is one job's: `xin.node(id).set({k}=…)`\n{where(stack, 'called')}")
    check_kwargs(who, fields, UnderFields.__optional_keys__)
    fields = {k: v for k, v in fields.items() if v is not None}
    if isinstance(store := fields.get("store"), Remote):
        raise XinError(f"xin.{who}(store={store.name!r}): a remote: outputs get there with `xin push`\n{where(stack, 'called')}")
    if replace is not None and not isinstance(replace, Mapping):  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(f"xin.{who}(replace=…): a dict, old node → new node, not {replace!r}\n{where(stack, 'called')}")
    if not fields and not replace:
        return None
    block = Block(title, len(_blocks.get()))
    if fields:
        block.set = STATE.set_op(title, fields, stack, exact=False, block=block)
    for old, new in (replace or {}).items():
        block.replaces.append(STATE.replace_op(title, old, new, stack, exact=False, block=block))
    STATE.blocks.append(block)
    return block


@contextlib.contextmanager
def changed_inside(
    who: str,
    prefix: str | None,
    replace: Mapping[Ref, Ref] | None,
    export: ExportMap | None,
    fields: dict[str, Any],
    stack: Stack,
) -> Iterator[None]:
    """What `under` does, for `who`: it, or `nest` (D-205)."""
    mapping = _Mapping(_check_export_map(export, who, stack), stack, set(), who) if export is not None else None
    title = f"xin.{who}({prefix!r})" if prefix is not None else f"xin.{who}(…)"
    block = _under_block(who, title, fields, replace, stack)
    tok = _prefix.set(full_id(prefix)) if prefix is not None else None
    btok = _blocks.set((*_blocks.get(), block)) if block is not None else None
    etok = _under_export.set((*_under_export.get(), mapping)) if mapping is not None else None
    try:
        yield
        if mapping is not None and isinstance(mapping.map, Mapping):
            unused = sorted(k for k in mapping.map if k != "*" and k not in mapping.used)
            if unused:
                raise XinError(f"xin.{who}(export=…) maps {', '.join(map(repr, unused))}, but nothing inside exported to it\n{where(mapping.stack, who)}")
    finally:
        if etok is not None:
            _under_export.reset(etok)
        if btok is not None:
            _blocks.reset(btok)
        if tok is not None:
            _prefix.reset(tok)


@contextlib.contextmanager
def under(
    prefix: str | None = None,
    *,
    replace: Mapping[Ref, Ref] | None = None,
    export: ExportMap | None = None,
    **fields: Unpack[UnderFields],
) -> Iterator[None]:
    """A prefix, and changes, for everything declared inside: how a library is used more than
    once, and made to fit.

    ```python
    with xin.under("qc/a", base=base, cpus=4, replace={qc.samtools(): samtools}):
        qc.qc(reads_a)      # a library: declares qc/a/count, qc/a/summary
    ```

    Each argument is optional:
    - `prefix`: put job ids under `prefix/`. Ids given to `build`, `node` and `tree[...]` inside are
      below it, and so are the default ids of tools and data;
    - `replace`: `{old: new}`: the jobs use `new` wherever they use `old` (see `Node.replace`);
    - `export`: where the exports made inside go, a library's included: `False` nowhere,
      `"qc"` all into the export `qc`, or by name, `{"default": "qc", "plots": False}`. A
      name the dict doesn't mention is an error, unless it has `"*"` (`"*": True` keeps the
      rest as they are); a key nothing inside exported to is an error too;
    - the job options, as `Node.set` takes them, functions included
      (`path=lambda old: [*old, pigz]`), but for `script` and `args`.

    `base=` is the base of every job inside. A library's job may have none, then it needs one from
    here; the base a library gives is a default, which this one replaces.

    The changes are for the jobs declared inside, not for all below the prefix. An option a node
    doesn't have is skipped (an ingest has no `cpus`); one that fits nothing inside is an error, as
    is a replacement of what nothing inside uses.

    **Who wins:** a change wins over the declaration, and the project's over a library's. Of what the
    same code says, an outer `under` gives way to an inner one, that to a pattern
    (`xin.tree[...].set`), and that to a job named by its id.
    """
    stack = user_stack()
    if prefix is None and replace is None and export is None and not fields:
        raise XinError(f"xin.under(): give a prefix, or something to change: base=, replace=, export=, …\n{where(stack, 'called')}")
    with changed_inside("under", prefix, replace, export, dict(fields), stack):
        yield


def own_id(id: object, what: str, whose: str, verb: str, stack: Stack) -> str:
    if not isinstance(id, str) or not all(re.fullmatch(r"[A-Za-z0-9._+-]+", s) for s in no_slash(id).split("/")):
        raise XinError(f"{what}({id!r}): want {whose}: `/`-separated segments of [A-Za-z0-9._+-]\n{where(stack, verb)}")
    return full_id(id)


def _clone_id(id: object, what: str, stack: Stack) -> str:
    return own_id(id, what, "the copy's job id", "cloned", stack)


class Selection:
    """The nodes a `tree[...]` pattern matches."""

    __slots__ = ("pattern",)
    pattern: str
    """The pattern, with the current prefix (`under`)."""

    def __init__(self, pattern: str) -> None:
        self.pattern = pattern

    def set(self, **fields: Unpack[Fields]) -> None:
        """Change fields of every matching node; takes the keyword arguments of `build` (of a
        fetch: `ephemeral` and `store`).

        ```python
        xin.tree["align/*"].set(cpus=8)
        xin.tree["qc/**"].set(path=lambda old: [*old, pigz])
        ```

        A value may be a function, which gets the field as it is and returns the new one: `env`,
        `inputs` and `path` as a dict or list (empty if the job has none), without what the script
        itself brings in; other fields as given, or `None`. Not for `script` and `args`.

        The change wins over what the job was declared with. Of several, the project's
        (`xinfile.py`) wins over a library's, and a job named by its id over a pattern, which wins
        over `under`; otherwise two different values are an error naming both lines.

        A field that a matching node doesn't have is skipped (an ingest has no `cpus`); one that none
        of them has is an error. The pattern is matched when the graph is written, so nodes declared later are included.
        A pattern that matches nothing is an error.
        """
        exact = not any(c in self.pattern for c in "*?")
        STATE.add_set(self.pattern, dict(fields), user_stack(), exact=exact)

    def replace(self, old: Ref, new: Ref) -> None:
        """Make every matching job use `new` wherever it uses `old`: in its script, `args`, `path`,
        `inputs` and `base`. The jobs keep their ids, and what uses them sees the new results.

        `old` is known by its recipe, not its id: every node declared like it is replaced, so a
        library's samtools is found by calling the library's function for it, or declaring the same.
        Naming it doesn't build it.

        ```python
        xin.tree["qc/a/**"].replace(samtools, old_samtools)  # only the jobs below qc/a
        xin.tree["**"].replace(samtools, old_samtools)       # everywhere
        ```

        A node stands for all its outputs (`old:dev` becomes `new:dev`), `old.out("dev")` for that one.
        Paths inside it stay: `{old / "bin/x"}` becomes `new`'s `bin/x`. `new` and what it needs keep
        using `old`, so `new` may be made from it.

        Only matching jobs change. If one of them still gets `old` inside a tool that doesn't match
        (a shared environment on its `path`), a warning says so.

        The pattern is matched when the graph is written, after every `set`, so nodes declared
        later are included. It is an error if no matching job uses `old`. Of two replacements of
        the same node, the one naming a job by its id wins over a pattern; otherwise it's an error.
        """
        exact = not any(c in self.pattern for c in "*?")
        STATE.add_replace(self.pattern, old, new, user_stack(), exact=exact)

    def clone(self, prefix: str) -> Selection:
        """A copy of a whole group of jobs under another prefix, to change while the originals stay.
        The pattern is `<their prefix>/**`:

        ```python
        xin.tree["qc/a/**"].clone("qc/a_old").replace(samtools, old_samtools)
        # qc/a/count, qc/a/summary → qc/a_old/count, qc/a_old/summary
        ```

        The copies use each other: `qc/a_old/summary` reads `qc/a_old/count`. What they use from
        outside the group, such as data and tools, is shared.

        The copy is of the job as it is now, with every `set` and `replace` made so far; what
        happens to the original later doesn't reach it. Afterwards it is a job like any other:
        `set`, `replace` and patterns written later change it too. It is in no export.

        Unlike with `set` and `replace`, the pattern is matched now: jobs declared later aren't
        copied. `prefix` is relative to the current `under`. The selection of the copies, for
        chaining.
        """
        stack, what = user_stack(), f"xin.tree[{self.pattern!r}].clone"
        old = self.pattern.removesuffix("/**")
        if old == self.pattern or any(c in old for c in "*?"):
            raise XinError(
                f"{what}: a group of jobs is cloned by its prefix, `xin.tree[\"qc/a/**\"]`; one job by "
                f"`xin.node(…).clone(id)`\n{where(stack, 'cloned')}"
            )
        new = _clone_id(prefix, what, stack)
        ids = {id: new + id[len(old) :] for id in STATE.nodes if id.startswith(old + "/")}
        if not ids:
            raise XinError(f"{self.pattern!r} matches no node (declared so far: clone the jobs after declaring them)\n{where(stack, 'cloned')}")
        STATE.clone(ids, stack)
        return Selection(new + "/**")


class Tree:
    """All nodes, by job id, to change many at once: `xin.tree["align/*"].set(cpus=4)`."""

    def __getitem__(self, pattern: str) -> Selection:
        """Select the nodes whose job id matches `pattern`.

        The whole id is matched, as gitignore matches paths: `*` any characters within one segment, `?` one character (not `/`), `**` as a whole segment
        zero or more segments; everything else is literal (no `[...]` or `{a,b}`).
        `tree["align/*"]` matches `align/s1`, not `align/s1/bam`; `qc/**` everything below `qc`
        (not `qc` itself); `a/**/b` matches `a/b` and `a/x/y/b`; `**/report` every `report`.

        Relative to the current `under`. Matched when the graph
        is written, so nodes declared later are included; matching nothing is an error."""
        try:
            check_glob(pattern)
        except XinError as e:
            raise XinError(f"{e}\n{where(user_stack(), 'selected')}") from None
        return Selection(full_id(pattern))


tree = Tree()


# ---------------------------------------------------------------- exports (D-61)


type Exportable = Node | Output | Selection | ExportRef | str
"""What `xin.export` and `xin.unexport` take: a node, an output, `xin.tree[…]`, `xin.exports[…]` or
a job id."""


class Result(NamedTuple):
    """One of an export's results: a job's outputs, and where it was first added."""

    job: str
    outputs: set[str]
    stack: Stack


class ExportOp:
    __slots__ = ("name", "stack", "what")

    def __init__(self, what: Exportable, stack: Stack, name: str | None = None) -> None:
        self.what, self.stack, self.name = what, stack, name

    def resolve(self, state: State, chain: tuple[str, ...]) -> list[tuple[str, str, str]]:
        """(result's name, job id, output); globs, ids and other exports are matched now, when the graph
        is written."""
        match self.what:
            case ExportRef():
                if self.what.name not in state.exports:
                    raise XinError(f"xin.exports[{self.what.name!r}]: there is no such export{known_exports(state)}\n{where(self.stack, 'exported')}")
                results = state.export_results(self.what.name, chain)
                return [(as_, r.job, out) for as_, r in sorted(results.items()) for out in sorted(r.outputs)]
            case Node():
                pairs = [(self.what.id, "out")]
            case Output():
                pairs = [(self.what.id, self.what.name)]
            case Selection():
                rx = _glob(self.what.pattern)
                pairs = [(id, "out") for id in sorted(state.nodes) if rx.fullmatch(id)]
                if not pairs:
                    raise XinError(f"{self.what.pattern!r} matches no node\n{where(self.stack, 'exported')}")
            case str():
                pairs = [(self.what, "out")]
        for id, _ in pairs:
            if id not in state.nodes:
                raise XinError(f"exports {id!r}, which is never declared\n{where(self.stack, 'exported')}")
        return [(self.name or id, id, out) for id, out in pairs]

    def remove(self, state: State, name: str, results: dict[str, Result], chain: tuple[str, ...]) -> None:
        """Take this out of export `name`'s `results` (`xin.unexport`): a node, id or glob the whole
        job, an output that output, an export what it has. What isn't in it is an error."""
        def drop(as_: str, out: str) -> None:
            results[as_].outputs.discard(out)
            if not results[as_].outputs:
                del results[as_]

        def missing(what: str) -> XinError:
            return XinError(f"xin.unexport({name!r}): {what} isn't in the export\n{where(self.stack, 'unexported')}")

        match self.what:
            case Output():
                names = [as_ for as_, r in results.items() if r.job == self.what.id and self.what.name in r.outputs]
                if not names:
                    raise missing(f"{self.what.id}:{self.what.name}")
                for as_ in names:
                    drop(as_, self.what.name)
            case Selection():
                rx = _glob(self.what.pattern)
                names = [as_ for as_, r in results.items() if rx.fullmatch(r.job)]
                if not names:
                    raise missing(f"nothing that {self.what.pattern!r} matches")
                for as_ in names:
                    del results[as_]
            case ExportRef():
                if self.what.name not in state.exports:
                    raise XinError(f"xin.exports[{self.what.name!r}]: there is no such export{known_exports(state)}\n{where(self.stack, 'unexported')}")
                other = state.export_results(self.what.name, chain)
                both = [(as_, o) for as_, r in other.items() if as_ in results and results[as_].job == r.job for o in r.outputs & results[as_].outputs]
                if not both:
                    raise missing(f"nothing of export {self.what.name!r}")
                for as_, out in both:
                    drop(as_, out)
            case Node() | str():
                id = self.what.id if isinstance(self.what, Node) else self.what
                names = [as_ for as_, r in results.items() if r.job == id]
                if not names:
                    raise missing(id)
                for as_ in names:
                    del results[as_]


class ExportRef:
    """An export, from `xin.exports[name]`.

    To take into another (`xin.export("default", xin.exports["qc"])`) or take out of one
    (`xin.unexport`)."""

    __slots__ = ("name",)

    def __init__(self, name: str) -> None:
        self.name = name

    def __repr__(self) -> str:
        return f"xin.exports[{self.name!r}]"


class Exports:
    """All exports, by name, to take one into another: `xin.exports["qc"]`."""

    def __getitem__(self, name: str) -> ExportRef:
        """The export `name`, to take in whole: `xin.export("default", xin.exports["qc"])`.
        Export names are global: `under` neither prefixes nor maps them here. It must exist
        when the graph is written."""
        if not isinstance(name, str) or not name.strip("/"):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"xin.exports[...]: an export's name is a non-empty str, not {name!r}\n{where(user_stack(), 'used')}")
        return ExportRef(name.lstrip("/"))


exports = Exports()


def known_exports(state: State) -> str:
    return f" (exports: {', '.join(sorted(state.exports))})" if state.exports else " (there are none)"


def export(name: str, *what: Exportable) -> None:
    """Add jobs to the export `name`: what `xin build <name>` builds.

    ```python
    xin.export("qc", xin.tree["qc/*"])
    xin.export("default", plot.out("pdf"), report)
    ```

    Its results are shown in `results-<name>/`; `default` is what `xin build` builds, in `results/`.

    Each of `what` is a node (its output `out`), an output (`node.out("pdf")`), a job id, or
    `xin.tree["qc/*"]` (each match's `out`); ids and globs are resolved when the graph is
    written. A job that exports only `out` appears at its job id, otherwise each output at
    `<job id>/<output>`. Exporting a job twice adds up its outputs; a job id inside another
    exported one (`a` and `a/b`) is an error. For another name than the job id:
    `node.export("qc", name="counts")` (`Node.export`).
    """
    export_ops(STATE.exports, "export", name, what, user_stack())


def unexport(name: str, *what: Exportable) -> None:
    """Take out of the export `name` what was added to it, here or by a library.

    ```python
    xin.unexport("default", xin.tree["qc/*/plot"])
    ```

    The escape hatch for a library's exports you don't want. Each of `what` is a node or job id (the
    whole job), an output (that output), a glob `xin.tree["qc/*"]` (every job of the export it
    matches) or `xin.exports["other"]` (what that export has). Removals apply after all additions,
    when the graph is written, so it doesn't matter whether the library is called before or after.
    Taking out what isn't in the export is an error.
    """
    export_ops(STATE.unexports, "unexport", name, what, user_stack())


def export_ops(into: dict[str, list[ExportOp]], verb: str, name: str, what: Sequence[Exportable], stack: Stack, as_: str | None = None) -> None:
    if not isinstance(name, str) or not name.strip("/"):  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(f"{verb}: the export's name is a non-empty str (\"default\", \"qc\"), not {name!r}\n{where(stack, verb + 'ed')}")
    mapped = mapped_export(name.lstrip("/"), stack)
    if mapped is None:  # `under(export=…)` drops it
        return
    if STATE.importing:
        raise STATE.importing[-1].refuse(f"calls `{verb}`", stack, "")
    ops = into.setdefault(mapped, [])
    for w in what:
        if isinstance(w, str):
            w = full_id(w)
        elif not isinstance(w, (Node, Output, Selection, ExportRef)):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(
                f"{verb} {mapped!r}: can't {verb} {w!r} (a node, an output, a job id, xin.tree[...] or xin.exports[...])\n{where(stack, verb + 'ed')}"
            )
        ops.append(ExportOp(w, stack, as_))


type Export = bool | str | Mapping[str, bool]
"""Where a node goes: what `export=` and `Node.export` take. `True`: its `out` to the `default`
export; an export's name (`"tools"`): its `out` there; a dict of outputs (`{"pdf": True, "png":
True}`): those to `default`; `False`: nowhere."""  # D-90


def export_as[N: (Node, Output)](n: N, export_: Export, name: str | None = None) -> N:
    """Apply an `Export` to `n`, a node or one output; `n`, for chaining. `name`: of the result (D-204)."""
    stack = user_stack()
    as_ = own_id(name, f"{n!r}.export", "the result's name", "exported", stack) if name is not None else None

    def export(to: str, *what: Node | Output) -> None:
        export_ops(STATE.exports, "export", to, what, stack, as_)

    if export_ is True:
        export("default", n)
    elif isinstance(export_, str) and export_:
        export(export_, n)
    elif isinstance(export_, Mapping) and isinstance(n, Node):
        bad = [(o, on) for o, on in export_.items() if not isinstance(o, str) or not isinstance(on, bool)]  # pyright: ignore[reportUnnecessaryIsInstance]
        if bad or not export_:
            raise XinError(f"{n.id}: export= as a dict maps output names to True or False, like {{\"pdf\": True}}, not {export_!r}\n{where(user_stack(), 'declared')}")
        export("default", *(n.out(o) for o, on in export_.items() if on))
    elif export_ is not False:
        what = "True, False or an export's name" if isinstance(n, Output) else "True, False, an export's name, or a dict of outputs"
        at = f"{n.id}^{n.name}" if isinstance(n, Output) else n.id
        raise XinError(f"{at}: export is {what}, not {export_!r}\n{where(user_stack(), 'declared')}")
    return n


def node(path: str) -> Node:
    """The node with the job id `path`, which may be declared later.

    ```python
    sh.build("report", script=t"cat {xin.node('qc/summary')} > r.txt")
    ```

    Relative to the current `under`. Referring to a node that is never declared is an error
    when the graph is written.
    """
    return Node(full_id(path))


def job_output(target: Node | Output) -> tuple[str, str]:
    """The job id and the output's name."""
    if isinstance(target, Node):
        return target.id, "out"
    if isinstance(target, Output):  # pyright: ignore[reportUnnecessaryIsInstance]
        return target.id, target.name
    raise XinError(f"expected a node or an output, not {target!r}")


# ---------------------------------------------------------------- templates


def _name(expr: str) -> str:
    if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", expr):
        return expr
    return re.sub(r"[^A-Za-z0-9_]+", "_", expr).strip("_") or "x"


# The left operand of `node / …` in an interpolation: a name, maybe dotted, maybe with a call
# taking one string (`data.out("x")`).
_SLASH = re.compile(r"""\s*([A-Za-z_][\w.]*(?:\(\s*(?:'[^']*'|"[^"]*")\s*\))?)\s*/""")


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


_XIN_VALUES = (Node, Output, Code, SubPath)


def _paths_by_label(v: object) -> dict[str, str] | None:
    """A dict of paths inside outputs (`{s: n / "Log.final.out" for s, n in aligned.items()}`, nodes
    among them allowed) as a labelled input (D-187): label → `"<job>:<output>/<path>"`. `None` for
    anything else."""
    if not isinstance(v, Mapping):
        return None
    items: list[tuple[object, object]] = list(v.items())  # pyright: ignore[reportUnknownArgumentType, reportUnknownMemberType]
    if not any(isinstance(x, SubPath) for _, x in items) or not all(isinstance(x, _XIN_VALUES) for _, x in items):
        return None
    out: dict[str, str] = {}
    for k, x in items:
        if not isinstance(x, SubPath):
            out[str(k)] = _in_ref(x)
            continue
        output = x.of.name if isinstance(x.of, Output) else "out"
        out[str(k)] = f"{x.of.id}:{output}/{x.sub.removesuffix('/')}"
    return out

# How a language writes a sequence of path expressions (a list of `.path()`s).
_SEQ = {"sh": ("", " ", ""), "python": ("[", ", ", "]"), "R": ("c(", ", ", ")"), "perl": ("(", ", ", ")")}


def _holds_xin(v: object) -> bool:
    """Does a container hold xin values (which `format` would turn into their repr)?"""
    if isinstance(v, (list, tuple, set, frozenset)):
        return any(isinstance(x, _XIN_VALUES) or _holds_xin(x) for x in v)  # pyright: ignore[reportUnknownVariableType]
    if isinstance(v, Mapping):
        return any(isinstance(x, _XIN_VALUES) or _holds_xin(x) for x in v.values())  # pyright: ignore[reportUnknownVariableType]
    return False


def render_text(t: Template, at: str) -> str:
    """A literal's t-string (D-85): values inserted as text (format spec and conversion as in an
    f-string), indentation stripped as in a script. No nodes: their sandbox paths differ per run."""
    parts: list[str] = []
    subst: list[str] = []
    for item in t:
        if isinstance(item, str):
            parts.append(item)
            continue
        v = item.value
        unawaited(v, f"{at}: {{{item.expression}}}")
        no_here(v, f"{at}: {{{item.expression}}}")
        if isinstance(v, _XIN_VALUES) or _is_ref(v) or _holds_xin(v):
            raise XinError(
                f"{at}: {{{item.expression}}} is a node: a literal is plain text, and a node's path differs "
                "per run; xin.build_text writes text with nodes in it (a job, so their paths are known), or pass "
                "the node to the job that reads the file and use its path there"
            )
        conv = {"r": repr, "s": str, "a": ascii}.get(item.conversion or "", lambda x: x)
        parts.append(f"\x00{len(subst)}\x00")
        subst.append(format(conv(v), item.format_spec))
    text = dedent("".join(parts))
    return re.sub(r"\x00(\d+)\x00", lambda m: subst[int(m.group(1))], text)


def literal_file(v: object) -> str | None:
    """The path of a literal's only file (D-85): what a script or a read gets in place of the
    directory. `None` for anything else."""
    if not isinstance(v, (Node, Output)) or (isinstance(v, Output) and v.name != "out"):
        return None
    n = STATE.nodes.get(v.id)
    if n is None or n.kind != "literal":
        return None
    files = STATE.effective(n).get("files", {})
    if len(files) != 1:
        return None
    (path,) = files
    return path


def _one_file(v: object, expression: str) -> str | None:
    """The path of a literal's only file (D-85), which a script gets in place of the directory."""
    path = literal_file(v)
    if path is None:
        return None
    if not re.fullmatch(r"[A-Za-z0-9._+@%=,:/-]+", path):
        raise XinError(
            f"{{{expression}}}: a literal with one file is that file in a script, but {path!r} can't go into a "
            "script unquoted (letters, digits and ._+@%=,:-/ only); rename the file, or give it in inputs= "
            "and write \"$in_<name>\", in quotes"
        )
    return path


def _fill(script: str, subst: list[str], refs: set[int]) -> str:
    """`script` with its interpolated texts. A shell variable (one of `refs`) that a letter, digit
    or `_` follows gets braces: `{bam}_sorted` is `${in_bam}_sorted`, not another variable, which
    would be empty. Only then, as the script is part of the job's identity."""
    pieces = re.split(r"\x00(\d+)\x00", script)
    out = pieces[-1]
    for i in range(len(pieces) - 2, 0, -2):
        n = int(pieces[i])
        text = subst[n]
        if n in refs and re.match(r"[A-Za-z0-9_]", out):
            text = re.sub(r"\$(in_\w+)$", r"${\1}", text)
        out = pieces[i - 1] + text + out
    return out


def render(
    t: Template, inputs: dict[str, Any], env: dict[str, str], lang: str = "sh", strip: bool = True, lists: bool = True
) -> tuple[str, str]:
    """A script template → (script text, shape). Nodes and outputs become inputs (in shell
    `$in_<name>`, in other languages an expression for the path, D-63), `{v:env}` goes through
    the environment (`"$p_<name>"`), other values are inserted as text. `strip`: dedent."""
    lg = LANGS[lang]
    parts: list[str] = []
    subst: list[str] = []
    shape: list[str] = []
    env_of: dict[str, tuple[str, str | None]] = {}  # variable → the expression it is of
    refs: set[int] = set()  # those of `subst` that are inputs
    for item in t:
        if isinstance(item, str):
            parts.append(item)
            shape.append(item)
            continue
        assert isinstance(item, Interpolation)
        v, spec = item.value, item.format_spec
        conv = {"r": repr, "s": str, "a": ascii}.get(item.conversion or "", lambda x: x)
        no_here(v, f"{{{item.expression}}}")
        sub = None
        if isinstance(v, Secret) and spec == "" and not item.conversion:
            # D-97: its file; `build_node` adds it to the job's secrets.
            parts.append(v.path)
            shape.append(f"<secret:{v.name}>")
            continue
        if isinstance(v, (list, tuple)) and v and any(isinstance(x, SubPath) for x in v) and all(isinstance(x, _XIN_VALUES) for x in v):  # pyright: ignore[reportUnknownVariableType]
            # A list of paths inside outputs (`[x.path("n.txt") for x in counts]`): each element
            # is an input of its own, and the paths are written one by one.
            if spec or item.conversion:
                raise XinError(f"{{{item.expression}}}: a list of paths takes no format spec or conversion")
            # Named after what is iterated (`… for x in counts` → counts_1, counts_2, …).
            it = re.search(r"\bfor\b.+\bin\s+([A-Za-z_][A-Za-z0-9_]*)\s*\]?\s*$", item.expression)
            base = it.group(1) if it else _name(item.expression)
            texts: list[str] = []
            for i, x in enumerate(v, 1):  # pyright: ignore[reportUnknownVariableType, reportUnknownArgumentType]
                el, esub = (x.of, x.sub) if isinstance(x, SubPath) else (x, None)
                want = _ref(el) if esub is not None else _in_ref(el)
                name = f"{base}_{i}"
                while name in inputs and inputs[name] != want:
                    name += "_"
                inputs[name] = want
                text = lg.one.format(n=name)
                texts.append(text if esub is None else lg.sub.format(e=text, s=esub))
                shape.append(f"<in:{name}:/{esub or ''}>")
            open_, sep, close = _SEQ.get(lang, _SEQ["python"])
            parts.append(f"\x00{len(subst)}\x00")
            refs.add(len(subst))
            subst.append(open_ + sep.join(texts) + close)
            continue
        if spec == "" and (one := _one_file(v, item.expression)) is not None:
            v = SubPath(v, one)  # D-85: a literal with one file is that file  # pyright: ignore[reportArgumentType]
        by_label = _paths_by_label(v) if spec != "env" else None
        if by_label is None and not _is_ref(v) and not isinstance(v, SubPath) and spec != "env" and _holds_xin(v):
            raise XinError(
                f"{{{item.expression}}}: holds nodes or paths mixed with other values, or nested; "
                "a script takes a node, an output, a `.path()`, or a list or dict of them"
            )
        if isinstance(v, SubPath):
            if spec:
                raise XinError(f"{{{item.expression}:{spec}}}: a path takes no format spec")
            v, sub = v.of, v.sub
        if by_label is not None or _is_ref(v) or spec == "labels":
            if item.conversion:
                raise XinError(f"{{{item.expression}!{item.conversion}}}: a node can't be converted")
            want = by_label if by_label is not None else _input(v) if sub is None else _ref(v)
            if spec == "labels" and not isinstance(want, dict):
                raise XinError(f"`{{{item.expression}:labels}}`: the keys of a dict of nodes, which this isn't")
            name = _name(item.expression)
            if sub is not None and (left := _SLASH.match(item.expression)):
                name = _name(left.group(1))  # `{data / name}`: the input is `data` (D-123)
            if name in inputs and inputs[name] != want and isinstance(want, str):
                # The same expression with another value (a template built in a loop): name the
                # input after the job it refers to.
                name = _name(want.split(":")[0].rsplit("/", 1)[-1])
            base, i = name, 2
            while name in inputs and inputs[name] != want:
                name, i = f"{base}_{i}", i + 1
            inputs[name] = want
            refs.add(len(subst))
            if not lists and lang == "sh" and not isinstance(want, str):
                raise XinError(
                    f"{{{item.expression}}}: with list_env=False, a list of inputs has no $in_{name}: "
                    f"read its paths from $XIN_INPUTS (`jq -r '.{name}[].path' $XIN_INPUTS`), or use a python/R builder"
                )
            if spec == "labels":
                text = lg.labels.format(n=name)
            elif spec == "":
                form = lg.one if isinstance(want, str) else lg.many if isinstance(want, list) else lg.labelled
                text = form.format(n=name)
                if sub is not None:
                    text = lg.sub.format(e=text, s=sub)
            else:
                raise XinError(f"{{{item.expression}:{spec}}}: a node takes no format spec but `labels`")
            shape.append(f"<in:{name}:{spec}>" if sub is None else f"<in:{name}:/{sub}>")
        elif spec == "env":
            name = "p_" + _name(item.expression)
            val = str(conv(v))
            base, i = name, 2
            while name in env and env[name] != val:
                if env_of.get(name) == (item.expression, item.conversion):
                    raise XinError(f"{{{item.expression}:env}} has two values in one script")
                name, i = f"{base}_{i}", i + 1  # another expression of that name
            env[name] = val
            env_of[name] = (item.expression, item.conversion)
            text = lg.env.format(n=name)
            shape.append(f"<env:{name}>")
        else:
            text = format(conv(v), spec)
            shape.append("<text>")
        parts.append(f"\x00{len(subst)}\x00")
        subst.append(text)
    script = dedent("".join(parts)) if strip else "".join(parts)
    return _fill(script, subst, refs if lang == "sh" else set()), "\x00".join(shape)


_ARGS_FORM = 'args=[reads, "out.txt", t"--min={cutoff}"]'


def _check_args(v: object, who: str = "") -> list[Arg]:
    """`args=` as given (D-133): a list, each item one argument."""
    if isinstance(v, (Template, str)):
        raise XinError(
            f"{who}args is a list, one item per argument ({_ARGS_FORM}), not "
            + ("a t-string" if isinstance(v, Template) else "a string")
            + ": its items are passed as they are, not split or expanded by the shell"
        )
    if not isinstance(v, (list, tuple)):
        raise XinError(f"{who}args is a list, one item per argument ({_ARGS_FORM}), not {type(v).__name__}")
    items: list[Arg] = []
    for i, x in enumerate(v):  # pyright: ignore[reportUnknownVariableType, reportUnknownArgumentType]
        if isinstance(x, bool) or not (
            isinstance(x, (str, int, float, Template, Secret, SubPath, *_XIN_VALUES)) or _is_ref(x)
        ):
            raise XinError(
                f"{who}args[{i}] is {x!r} ({type(x).__name__}): an argument is a string, a number, a node, "  # pyright: ignore[reportUnknownArgumentType]
                "an output, a .path(), a list or dict of nodes, or a t-string"
            )
        items.append(x)  # pyright: ignore[reportUnknownArgumentType]
    return items


def _arg_name(v: object) -> str:
    """The name of the input a bare node in `args` becomes: its job id's last segment; for a
    list or dict of nodes, the last segment of the ids' common parent (`samples` for
    `samples/a`, `samples/b`)."""
    if isinstance(v, SubPath):
        v = v.of
    if isinstance(v, (Node, Output)):
        return _name(v.id.rsplit("/", 1)[-1])
    if isinstance(v, Code):
        return _name(v.name)
    if isinstance(v, (list, tuple, Mapping)):
        xs: list[object] = list(v.values() if isinstance(v, Mapping) else v)  # pyright: ignore[reportUnknownArgumentType, reportUnknownMemberType]
        ids = [x.id.split("/")[:-1] for x in xs if isinstance(x, (Node, Output))]
        common = os.path.commonprefix(ids) if ids else []
        if common:
            return _name(common[-1])
    return "args"


class RenderedArgs(list[Any]):
    """A build's `args` as the graph has them (D-134): what `render_args` made of `args=`, which a
    `set(…)` doesn't render again."""


_IN_SHAPE = re.compile(r"<in:([A-Za-z0-9_]+):(.*)>")


def _arg_parts(i: Interpolation, inputs: dict[str, Any], env: dict[str, str]) -> tuple[list[Any], str]:
    """One interpolation of `args` → its parts in the graph (D-134): text, or `{"input": name}`
    (`"path"`: a path inside it); and its shape. Nothing is left for a shell to expand: a
    variable (`{x:env}`) is its value, labels (`{x:labels}`) are their text."""
    text, shape = render(Template(i), inputs, env, strip=False, lists=True)
    parts: list[Any] = []
    for sh in shape.split("\x00"):
        if m := _IN_SHAPE.fullmatch(sh):
            name, rest = m.group(1), m.group(2)
            if rest == "labels":
                parts.append(" ".join(inputs[name]))
            elif rest.startswith("/") and rest != "/":
                parts.append({"input": name, "path": rest[1:]})
            else:
                parts.append({"input": name})
        elif sh.startswith("<env:"):
            parts.append(env[sh[len("<env:") : -1]])
        else:  # text, or a secret's file
            parts.append(text)
    return parts, shape


def render_args(args: list[Arg], inputs: dict[str, Any], env: dict[str, str]) -> tuple[RenderedArgs, str]:
    """`args=` (D-133) → the graph's `args` (D-134) and their shape. Each item is one argument:
    text as it is, a node its path (one argument per path for a list or dict of nodes, or a
    list of `.path()`s); a t-string one argument made of its parts."""
    out = RenderedArgs()
    shapes: list[str] = []
    for n, item in enumerate(args):
        if isinstance(item, Template):
            parts: list[Any] = []
            for p in item:
                if isinstance(p, str):
                    if p:
                        parts.append(p)
                    shapes.append(p)
                    continue
                v = p.value
                if isinstance(v, (list, tuple, Mapping)) and _is_ref(v) and p.format_spec != "labels":
                    raise XinError(
                        f"args[{n}]: {{{p.expression}}} is a list of nodes, which is several arguments, not part of "
                        f"one: give it as an item of its own (args=[{p.expression}, …])"
                    )
                ps, shape = _arg_parts(p, inputs, env)
                if sum(isinstance(x, dict) for x in ps) > 1:
                    raise XinError(
                        f"args[{n}]: {{{p.expression}}} is several paths, which are several arguments, not part of "
                        f"one: give it as an item of its own (args=[{p.expression}, …])"
                    )
                parts += ps
                shapes.append(shape)
            joined: list[Any] = []  # adjacent text as one part
            for x in parts:
                if isinstance(x, str) and joined and isinstance(joined[-1], str):
                    joined[-1] += x
                else:
                    joined.append(x)
            out.append(joined[0] if len(joined) == 1 else joined or "")
            continue
        if isinstance(item, (str, int, float)) and not isinstance(item, bool):
            out.append(str(item))
            shapes.append("<text>")
            continue
        ps, shape = _arg_parts(Interpolation(item, _arg_name(item)), inputs, env)
        out += ps  # each path an argument of its own
        shapes.append(shape)
    return out, "\x02".join(shapes)


class Plain:
    """A script given as a plain string: used as written (no substitution, no de-indenting), as
    `xin.literal` takes one. Kept apart from the rendered script, which is a `str` too."""

    __slots__ = ("text",)

    def __init__(self, text: str) -> None:
        self.text = text

    def __eq__(self, other: object) -> bool:
        return isinstance(other, Plain) and other.text == self.text

    def __hash__(self) -> int:
        return hash(self.text)

    def __repr__(self) -> str:
        return repr(self.text)


def convert_fields(fields: dict[str, Any], who: str = "") -> dict[str, Any]:
    """User values → graph values (references to strings). Templates are rendered by `build`.
    `who` (`"<job id>: "`) starts errors about a value."""
    out: dict[str, Any] = {}
    for k, v in fields.items():
        if v is None:
            continue
        if k in ("argv", "outputs") and isinstance(v, str):  # a sequence of str too: its letters
            raise XinError(f"{who}{k} is a list of strings, not a string: {k}=[{v!r}]")
        if k in ("inputs", "env") and not isinstance(v, Mapping):
            raise XinError(f"{who}{k} is a dict, not {type(v).__name__}")
        if k == "watch":  # D-208
            if not isinstance(v, (Template, str)):
                raise XinError(
                    f"{who}watch must be a t-string (t\"…\") or a plain string (used as written), a shell script; "
                    f"not {type(v).__name__}"
                )
            out[k] = Plain(v) if isinstance(v, str) else v
        elif k == "script":
            if isinstance(v, str):
                out[k] = Plain(v)  # as written: nothing substituted, indentation kept
                continue
            if not isinstance(v, (Template, Node, Output, Code)):
                raise XinError(
                    "script must be a t-string (t\"…\", rt\"\"\"…\"\"\"), a plain string (used as written) or a file "
                    "(a node: xin.ingest(\"scripts/x.sh\")), not "
                    + type(v).__name__  # pyright: ignore[reportUnknownArgumentType, reportUnknownMemberType]
                )
            out[k] = v
        elif k == "args":
            out[k] = _check_args(v, who)
        elif k == "inputs":
            out[k] = {str(name): _input(x, f"{who}inputs[{str(name)!r}]") for name, x in v.items()}
        elif k == "base":
            out[k] = _ref(v, f"{who}base")
        elif k in ("argv", "outputs"):
            out[k] = [str(x) for x in v]
        elif k == "env":
            no_here(v, f"{who}env")
            out[k] = {str(a): str(b) for a, b in v.items()}
        elif k == "secrets":
            out[k] = _secret_names(v, who)
        elif k == "path" and not isinstance(v, str):  # a str: an input's name, or an ingest's path
            tools = [v] if isinstance(v, (Node, Output, SubPath, Code)) else v
            out[k] = [x if isinstance(x, str) else Tool(_ref(x, f"{who}path[{i}]")) for i, x in enumerate(tools)]
        elif k == "cpu" and not isinstance(v, str):  # its names are the graph format's to check
            raise XinError(f"{who}cpu names the CPU the job sees (cpu=\"haswell\"); how many it gets is cpus={v!r}")
        else:
            out[k] = v
    return out


class Tool(NamedTuple):
    """An item of a build's `path=` given as a node: `place_tools` makes it an input."""

    ref: str


def place_tools(path: str | list[Any], builder: Builder | None, inputs: dict[str, Any]) -> list[str]:
    """A build's `path=` as the graph has it, names of inputs: those it lacks are added to
    `inputs`. A builder's own tools come first."""
    items: list[str | Tool] = [path] if isinstance(path, str) else list(path)  # one tool needs no list
    if builder is not None:
        assert builder.program is not None
        items.insert(0, Tool(_ref(builder.program.of)))
    names: list[str] = []
    for p in items:
        if isinstance(p, str):
            names.append(p)
            continue
        name = next((k for k, v in inputs.items() if v == p.ref), None)
        if name is None:
            base = name = _name(p.ref.split("/")[-1].split(":")[0])
            i = 2
            while name in inputs:  # another node whose id ends the same (D-199)
                name, i = f"{base}_{i}", i + 1
            inputs[name] = p.ref
        names.append(name)
    return names


class Named(dict[str, Any]):
    """A job's inputs or variables by name, while its script is rendered: `used` has those the
    script uses, also when they were there before (`render` assigns them all)."""

    def __init__(self, given: Mapping[str, Any]) -> None:
        super().__init__(given)
        self.used: dict[str, Any] = {}

    def __setitem__(self, name: str, v: Any) -> None:
        super().__setitem__(name, v)
        self.used[name] = v


def _node_of(ref: str) -> Node | Output | str:
    """A reference in the graph → what a program writes for it (of a file's path, its node)."""
    if _job_of(ref) is None:
        return ref
    r = _split_ref(ref)
    return Node(r.job) if r.output == "out" else Output(r.job, r.output)


def _move(v: Any, to: Callable[[str], str]) -> Any:
    """`v` as it stands in a program, a script's template too, with the references in it changed."""
    match v:
        case Node() | Output() | Code():
            return v if (new := to(ref := _ref(v))) == ref else _node_of(new)
        case SubPath():
            return SubPath(_move(v.of, to), v.sub)
        case Template():
            return Template(
                *(x if isinstance(x, str) else Interpolation(_move(x.value, to), x.expression, x.conversion, x.format_spec) for x in v)
            )
        case list() | tuple():
            return [_move(x, to) for x in v]  # pyright: ignore[reportUnknownVariableType]
        case dict():
            return {k: _move(x, to) for k, x in v.items()}  # pyright: ignore[reportUnknownVariableType]
        case _:
            return v


def _as_given(k: str, v: Any) -> Any:
    """A field as the graph has it → as a program gives it, for a function given to `set`: a copy,
    with nodes for references."""

    match k:
        case "inputs":
            return {name: _map_refs(x, _node_of) for name, x in (v or {}).items()}
        case "path":
            return [_node_of(x.ref) if isinstance(x, Tool) else x for x in ([v] if isinstance(v, str) else v or [])]
        case "env":
            return dict(v or {})
        case "outputs":
            return list(v or ["out"])
        case "secrets":
            return list(v or [])
        case "base":
            return _node_of(v) if isinstance(v, str) else v
        case _:
            return list(v) if isinstance(v, list) else v  # pyright: ignore[reportUnknownArgumentType]


SCRIPTS = "xin-scripts/"
"""Where the literals of long scripts are, named by their text: the same in every project."""
SCRIPT_LITERAL = 1024
"""A rendered script longer than this (bytes) is a literal node the job runs (D-128): its text
is in the graph and the store once, however many jobs run it."""


def _script_literal(code: str, ext: str, stack: Stack) -> Node:
    """The literal node holding the script `code`, named after its hash: one per text."""
    id = f"{SCRIPTS}{hashlib.sha256(code.encode()).hexdigest()[:16]}"
    if id not in STATE.nodes:  # declared once: the jobs that share it don't count as redeclaring it
        STATE.declare(id, "literal", {"files": {f"script.{ext}": code}}, stack, full=True)
    return Node(id)


def _script(
    conv: dict[str, Any], builder: Builder | None, inputs: dict[str, Any], env: dict[str, str], stack: Stack
) -> tuple[str, str, dict[str, Any] | None, RenderedArgs | None] | None:
    """The `script` text and shape of a build (D-63): a t-string in shell, or in the builder's
    language, or a file; with `args`, which the graph has as a list (D-134) and the script
    passes on as `"$@"`. And with a prelude, its `meta.fork` (D-91). A long script is a literal
    node the job runs (D-128)."""
    script, args = conv.get("script"), conv.pop("args", None) or None
    lists = conv.get("list_env", True) is not False
    # A plain string is a template without values, rendered without de-indenting.
    strip = not isinstance(script, Plain)
    if isinstance(script, Plain):
        script = Template(script.text)
    if script is None:
        if args is not None:
            raise XinError("args= needs script=")
        return None
    if builder is None and isinstance(script, Template) and args is None:
        code, shape = render(script, inputs, env, strip=strip, lists=lists)
        if len(code.encode()) <= SCRIPT_LITERAL:
            return code, shape, None, None
        if not code.endswith("\n"):
            code += "\n"
        lit = Interpolation(_script_literal(code, "sh", stack), "script")
        text, _ = render(Template("exec /bin/sh -e -o pipefail ", lit), inputs, env, strip=False, lists=lists)
        return text + "\n", shape, None, None
    if builder is not None and builder.preludes:
        return _fork_script(script, args, builder, inputs, env, lists)
    texts: list[str] = []
    shapes: list[str] = []

    def sh(*items: str | Interpolation) -> None:
        text, shape = render(Template(*items), inputs, env, strip=False, lists=lists)
        texts.append(text)
        shapes.append(shape)

    if builder is None:
        if isinstance(script, Template):  # with args: a script that takes arguments
            code, shape = render(script, inputs, env, strip=strip, lists=lists)
            if not code.endswith("\n"):
                code += "\n"
            shapes.append(shape)
            if len(code.encode()) > SCRIPT_LITERAL:
                sh("exec /bin/sh -e -o pipefail ", Interpolation(_script_literal(code, "sh", stack), "script"))
            else:
                delim = "XIN_" + hashlib.sha256(code.encode()).hexdigest()[:12]
                texts.append(f"cat > /tmp/xin-script.sh <<'{delim}'\n{code}{delim}\n")
                sh("exec /bin/sh -e -o pipefail /tmp/xin-script.sh")
        else:
            sh("exec /bin/sh -e -o pipefail ", Interpolation(script, "script"))
    else:
        assert builder.program is not None
        prog = Interpolation(builder.program, "builder")
        if isinstance(script, Template):
            ext = LANGS[builder.lang].ext
            code, shape = render(script, inputs, env, builder.lang, strip=strip, lists=lists)
            if not code.endswith("\n"):
                code += "\n"
            shapes.append(shape)
            if len(code.encode()) > SCRIPT_LITERAL:
                sh("exec ", prog, " ", Interpolation(_script_literal(code, ext, stack), "script"))
            else:
                delim = "XIN_" + hashlib.sha256(code.encode()).hexdigest()[:12]
                texts.append(f"cat > /tmp/xin-script.{ext} <<'{delim}'\n{code}{delim}\n")
                sh("exec ", prog, f" /tmp/xin-script.{ext}")
        else:
            sh("exec ", prog, " ", Interpolation(script, "script"))
    rendered = None
    if args:
        rendered, shape = render_args(args, inputs, env)
        texts.append(' "$@"')
        shapes.append(shape)
    return "".join(texts).rstrip("\n") + "\n", "\x01".join(shapes), None, rendered


def _watch_script(id: str, watch: Template | Plain, inputs: dict[str, Any], env: dict[str, str], lists: bool) -> str:
    """`watch=` as the graph has it (D-208): shell, whatever the builder's language. It names the
    job's inputs and has the job's environment, no others: they would have to go into the recipe,
    which it isn't part of."""
    if secrets := _secrets_in(watch, None):
        raise XinError(f"{id}: watch= takes no secrets ({', '.join(sorted(secrets))}): only a netbuild has them")
    t = Template(watch.text) if isinstance(watch, Plain) else watch
    more, vars = dict(inputs), dict(env)
    text, _ = render(t, more, vars, strip=not isinstance(watch, Plain), lists=lists)
    for name in more.keys() - inputs.keys():
        # The same node under another expression: the name the job has for it.
        same = next((k for k, v in inputs.items() if v == more[name]), None)
        if same is None:
            of = _job_of(more[name]) if isinstance(more[name], str) else None
            raise XinError(
                f"{id}: watch= uses {of or name!r}, which is no input of the job: use it in script= too, or name it "
                f"in inputs= (what the watcher sees must be what the job is built from)"
            )
        text = re.sub(rf"\$(\{{?)in_{name}(?![A-Za-z0-9_])", rf"$\1in_{same}", text)
        text = re.sub(rf"\$(\{{?)in_{name}_labels(?![A-Za-z0-9_])", rf"$\1in_{same}_labels", text)
    if new := sorted(k.removeprefix("p_") for k in vars.keys() - env.keys()):
        raise XinError(
            f"{id}: watch= has {{{new[0]}:env}}, which the job's environment doesn't have: write it without `:env`, "
            f"or set the variable with env="
        )
    return text


def _fork_script(
    script: Template | Plain | Node | Output | Code,
    args: list[Arg] | None,
    builder: Builder,
    inputs: dict[str, Any],
    env: dict[str, str],
    lists: bool,
) -> tuple[str, str, dict[str, Any], RenderedArgs | None]:
    """A job with a prelude (D-91): the runner runs the prelude parts, then the body, in one
    interpreter. The script is rendered by xin's executor code from the parts, which go into
    `meta.fork` with the inputs and variables that are the prelude's (the rest are the body's)."""
    assert builder.program is not None and builder.host is not None
    shapes: list[str] = []
    seen_in, seen_env = set(inputs), set(env)

    def sh(v: object, name: str) -> str:
        text, shape = render(Template(Interpolation(v, name)), inputs, env, strip=False, lists=lists)
        shapes.append(shape)
        return text

    def part(s: Template | Plain | Node | Output | Code, name: str) -> tuple[str, str]:
        if isinstance(s, (Template, Plain)):
            t = Template(s.text) if isinstance(s, Plain) else s
            code, shape = render(t, inputs, env, builder.lang, strip=not isinstance(s, Plain), lists=lists)
            shapes.append(shape)
            return "text", code
        return "file", sh(s, name)

    interpreter = sh(builder.program, "builder")
    prelude = [part(p, "prelude") for p in builder.preludes]
    pre_inputs, pre_env = sorted(set(inputs) - seen_in), sorted(set(env) - seen_env)
    body = part(script, "script")
    rendered = None
    if args:
        rendered, shape = render_args(args, inputs, env)
        shapes.append(shape)
    fork = {
        "host": builder.host,
        "lang": builder.lang,
        "interpreter": interpreter,
        "prelude": [{k: v} for k, v in prelude],
        "body": {body[0]: body[1]},
        "inputs": pre_inputs,
        "env": pre_env,
    }
    return _xin.fork_script(interpreter, prelude, body, rendered is not None), "\x01".join(shapes), fork, rendered


# Linux's limit for one environment variable (MAX_ARG_STRLEN), and what a path costs in
# `$in_<name>`: an object is `../../<2 hex>/<64 hex>` (73 bytes), plus a space.
_MAX_VAR = 128 * 1024
_OBJECT_PATH = 74


def check_list_env(id: str, inputs: dict[str, Any], stack: Stack) -> None:
    """A list input whose `$in_<name>` won't fit into the environment fails here, with where it
    was declared, rather than when the job starts (D-71). An estimate; the sandbox checks again."""
    for name, v in inputs.items():
        refs = v if isinstance(v, list) else list(v.values()) if isinstance(v, dict) else None
        if refs is None:
            continue
        size = len(name) + 4 + sum(len(r) + 1 if r.startswith("/nix/store/") else _OBJECT_PATH for r in refs)
        if size > _MAX_VAR:
            raise XinError(
                f"{id}: input {name!r} lists {len(refs)} paths, about {size // 1024} KiB in $in_{name}: more than "
                f"Linux allows for one environment variable ({_MAX_VAR // 1024} KiB). Give the job list_env=False "
                f"and read the paths from $XIN_INPUTS\n{where(stack, 'declared')}"
            )


def build_node(id: str, fields: dict[str, Any], stack: Stack, builder: Builder | None = None, kind: str = "build") -> Node:
    made_by: Callable[[], Ref] | None = None
    if callable(base := fields.get("base")):  # D-202; not called if an `under` gives the base (D-203)
        made_by = base
        given_here = any(b.set is not None and "base" in b.set.fields for b in _blocks.get())
        fields = fields | {"base": None if given_here else made_base(base, id)}
    for k, v in fields.items():
        try:
            unawaited(v, f"{id}: {k}")
        except XinError as e:
            raise XinError(f"{e}\n{where(stack, 'declared')}") from None
    conv = convert_fields(fields, f"{id}: ")
    # D-97: the secrets given, and those written into the script.
    secrets = set(conv.get("secrets", [])) | _secrets_in(fields.get("script"), fields.get("args"))
    if secrets:
        if kind != "netbuild":
            raise XinError(
                f"{id}: only a netbuild takes secrets ({', '.join(sorted(secrets))}): a build's output would depend "
                f"on what its identity doesn't record\n{where(stack, 'declared')}"
            )
        conv["secrets"] = sorted(secrets)
    else:
        conv.pop("secrets", None)
    given = {k: conv[k] for k in ("inputs", "env", "path") if k in conv}
    inputs, env = Named(given.get("inputs", {})), Named(given.get("env", {}))
    group = None
    rendered = _script(conv, builder, inputs, env, stack)
    if rendered is not None:
        script, shape, fork, args = rendered
        conv["script"] = script
        if fork is not None:
            conv["fork"] = fork
        if args is not None:
            conv["args"] = args
        # The script text changes with plain values, so D-53's own automatic group would split
        # a parameterized job; the template's shape doesn't.
        # The id as declared, without the prefix: a library's jobs are alike under any prefix.
        parent = id.rsplit("/", 1)[0] if "/" in id else "t"
        h = hashlib.sha256((shape + "\x01" + ",".join(sorted(inputs))).encode()).hexdigest()[:12]
        group = f"{parent}/t-{h}"
    script_inputs, script_env = inputs.used, env.used
    if "path" in conv or builder is not None:
        inputs = dict(inputs)
        conv["path"] = place_tools(conv.get("path", []), builder, inputs)
    if inputs:
        conv["inputs"] = dict(inputs)
        if conv.get("list_env", True) is not False:
            check_list_env(id, inputs, stack)
    if env:
        conv["env"] = dict(env)
    if "watch" in conv:
        try:
            conv["watch"] = _watch_script(id, conv["watch"], inputs, env, conv.get("list_env", True) is not False)
        except XinError as e:
            raise XinError(f"{e}\n{where(stack, 'declared')}") from None
    if conv.get("list_env") is True:
        del conv["list_env"]  # the default: not written, so the graph doesn't change
    node = STATE.declare(id, kind, conv, stack, group=group, made_by=made_by)
    nd = STATE.nodes[node.id]
    nd.builder, nd.given, nd.script_inputs, nd.script_env = builder, given, script_inputs, script_env
    return node


# Nix (D-35, D-64, D-89) builds on this module, so it comes last.
from ._nix import Flake, nix_version
