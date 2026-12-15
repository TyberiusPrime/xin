"""Declare, mutate, resolve (D-59): the job-id tree and its rules."""

from __future__ import annotations

import contextlib
import contextvars
import hashlib
import inspect
import json
import linecache
import os
import re
import sys
from collections.abc import Callable, Generator, Iterator, Mapping, Sequence
from string.templatelib import Interpolation, Template
from typing import TYPE_CHECKING, Any, Literal, NamedTuple, NoReturn, TypedDict, Unpack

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


USED_NODES: dict[str, str] = {}
"""Code loaded with `xin.use(<node>)`: the output's path (in a store) → its name for people, the
job id (`<job>:<output>` for another output than `out`). Its frames are the user's too."""


def _used_node(filename: str) -> tuple[str, str] | None:
    for root, name in USED_NODES.items():
        if filename == root or filename.startswith(root + "/"):
            return root, name
    return None


def parse_drv_name(name: str) -> tuple[str, str]:
    """Nix's `builtins.parseDrvName`: the version starts after the first `-` that isn't followed
    by a letter. `("python3", "3.13.11")`; no version: `(name, "")`."""
    for i, c in enumerate(name[:-1]):
        if c == "-" and not name[i + 1].isalpha():
            return name[:i], name[i + 1 :]
    return name, ""


def _nix_version(node: Node, stack: Stack) -> Read[str]:
    n = STATE.nodes.get(node.id)
    what = f"{node!r}.version"
    if n is None or n.kind != "nix":
        kind = n.kind if n is not None else "undeclared"
        raise XinError(f"{what}: only a nix node has one (its store path's name); this is {kind}\n{where(stack, 'asked')}")

    def version(real: Any) -> str:
        base = os.path.basename(real)
        name = base.split("-", 1)[1] if "-" in base else base  # without the hash
        pname, v = parse_drv_name(name)
        if not v:
            raise XinError(f"{what}: {real} has no version in its name ({pname!r})")
        return v

    return start_read(node, "", "real", stack, what, version)


class Read[T]:
    """A question to xin about a node's output (`xin.read_text`, `xin.ls`, `node.version`, …),
    asked when it is made, so reads made before any is awaited share an IFD round. Awaited for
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
    """Ask the parent about a node's output now (`mode`: `read`, `ls`, or `real`: where it
    really is); the answer comes in the next IFD round (D-67)."""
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


def is_user(filename: str) -> bool:
    if _used_node(filename) is not None:
        return True
    if not PROJECT or not filename.startswith(PROJECT + "/"):
        return False
    return not filename[len(PROJECT) :].startswith("/.xin/")


def show_path(filename: str) -> str:
    """A file of the program for people: relative to the project, or, for code from a node
    (`xin.use(<node>)`), below its job id: `xinkit/uv2nix.py`."""
    if (hit := _used_node(filename)) is not None:
        root, name = hit
        return name + filename[len(root) :]
    return os.path.relpath(filename, PROJECT)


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
        rel = show_path(f.filename)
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
        return _nix_version(self, user_stack())

    def path(self, sub: str) -> SubPath:
        """A path inside the output `out`, for scripts: `perl = tools.path("bin/perl")`, then
        `t"{perl} -pe …"` gives `$in_perl/bin/perl`. The job still gets the whole output."""
        return SubPath(self, sub)

    def builder(self, sub: str, *, lang: str | None = None, base: Ref | Caller | None = None) -> Builder:
        """The interpreter at `sub` in the output `out` (`python.builder("bin/python3")`), to run
        scripts in its language: `py.build("stats", script=t"…")`. The language comes
        from the program's name (python*, Rscript, perl*, sh/bash/dash/zsh) or `lang`. `base`:
        the base environment of its jobs (unless a job gives its own), so a library's builder
        carries everything its jobs need."""
        return Builder(SubPath(self, sub), lang, base)

    def export(self, export: Export = True) -> Node:
        """Add this node to an export, as `export=` where it is declared does (`Export`): `True`
        its `out` to `default`, `"tools"` to `tools`, `{"out": True, "dev": True}` those outputs
        to `default`, `False` nothing. The node, for chaining:
        `tool = nixpkgs.pkg("samtools").export()`."""
        return export_as(self, export)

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

    def path(self, sub: str) -> SubPath:
        """A path inside this output, for scripts; see `Node.path`."""
        return SubPath(self, sub)

    def builder(self, sub: str, *, lang: str | None = None, base: Ref | Caller | None = None) -> Builder:
        """The interpreter at `sub` in this output; see `Node.builder`."""
        return Builder(SubPath(self, sub), lang, base)

    def export(self, export: Export = True) -> Output:
        """Add this output to an export: `True` to `default`, `"figures"` to `figures`, `False`
        nothing; see `Node.export`."""
        export_as(self, export)
        return self

    def __repr__(self) -> str:
        return f"Output({self.id!r}, {self.name!r})"


class SubPath:
    """A path inside an output: `node.path("bin/perl")`. In a script it becomes
    `$in_<name>/bin/perl`; the job's input is the whole output, so its IH doesn't depend on
    which paths the script names (the script text does). Only usable in scripts."""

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
        self.of, self.sub = of, sub

    def __repr__(self) -> str:
        return f"{self.of!r}.path({self.sub!r})"

    def __str__(self) -> str:
        raise XinError(f"{self!r} can't be turned into text: interpolate it into a t-string")

    def __format__(self, spec: str) -> str:
        raise XinError(f"{self!r} can't be formatted: an f-string? Use a t-string (t\"…\")")


class Caller:
    """The type of `xin.CALLER`: `xin.with_base(xin.CALLER)` is a builder whose jobs take
    the base of the enclosing `xin.under(prefix, base=…)`, the caller's."""

    __slots__ = ()

    def __repr__(self) -> str:
        return "xin.CALLER"


CALLER = Caller()


class Flake:
    """A named flake, from `xin.flake(name, url)`: use it as `xin.nix(…, flake=)`. The
    project's `xin.follow(name, url)` replaces `url` for every flake of that name."""

    __slots__ = ("name", "stack", "url")
    name: str
    """The name `xin.follow` matches."""
    url: str
    """The pin of whoever declared it (a library's own, unless the project follows)."""

    def __init__(self, name: str, url: str, stack: Stack) -> None:
        self.name, self.url, self.stack = name, url, stack

    def __eq__(self, other: object) -> bool:
        return isinstance(other, Flake) and (other.name, other.url) == (self.name, self.url)

    def __hash__(self) -> int:
        return hash((self.name, self.url))

    def __repr__(self) -> str:
        return f"flake({self.name!r}, {self.url!r})"

    def pkg(self, attr: str | None = None, *, id: str | None = None, export: Export = False) -> Node:
        """One package of the flake: `nixpkgs.pkg("python3")`, under `/<flake name>/` (here
        `/nixpkgs/python3`) unless `id=` names it. The same as `xin.nix(id, flake=, attr=)`.
        Without `attr`, the flake's default package (`packages.<system>.default`), at
        `/<flake name>`: `xin.flake("caveman", url).pkg()` is `/caveman`."""
        return Packages(self).pkg(attr, id=id, export=export)

    def expr(
        self, id: str, expr: str | Template, *, inputs: Mapping[str, Node | Output] | None = None, export: Export = False
    ) -> Node:
        """A Nix function of the flake's package set: `nixpkgs.expr("/tools/base", "pkgs:
        pkgs.buildEnv { … }")`. The same as `xin.nix(id, flake=, expr=, inputs=)`."""
        return Packages(self).expr(id, expr, inputs=inputs, export=export)

    def source_node(self, id: str | None = None, *, export: Export = False) -> Node:
        """The flake's source tree, as Nix fetched it (its `outPath`), as a job: to export,
        read, or give to a job as input. At `/flakes/<flake name>` unless `id=` names it:
        `xin.flake("caveman", url).source_node(export=True)` is `/flakes/caveman`. It follows
        `xin.follow` as the flake's packages do. The same as
        `xin.nix(id, flake=, expr="_: f.outPath")`."""
        return Packages(self).expr(id if id is not None else f"/flakes/{self.name}", "_: f.outPath", export=export)

    def export(self, *_: object, **__: object) -> NoReturn:
        """A flake isn't a job, so it can't be exported: export one of its jobs. Its source is
        `flake.source_node().export()`, its default package `flake.pkg().export()`."""
        raise XinError(
            f"{self!r}.export(): a flake isn't a job, it is a pin its jobs come from. Export one of them: "
            f"its source with {self.name}.source_node(export=True) (at /flakes/{self.name}), "
            f"its default package with {self.name}.pkg(export=True) (at /{self.name}), a package with {self.name}.pkg('tool', export=True)"
            f"\n{where(user_stack(), 'called')}"
        )

    def with_(
        self,
        *,
        under: str | None = None,
        config: Mapping[str, Any] | None = None,
        allow_unfree: bool | None = None,
        overlays: Sequence[str | Template] = (),
        inputs: Mapping[str, Node | Output] | None = None,
    ) -> Packages:
        """The flake's packages, configured: see `Packages.with_`."""
        return Packages(self).with_(under=under, config=config, allow_unfree=allow_unfree, overlays=overlays, inputs=inputs)


# D-89: lowered to `nix` nodes; Python only.
class Packages:
    """A flake's package set, perhaps configured (nixpkgs' `config`, overlays): from
    `flake.with_(…)`. Declares nix nodes with `pkg` and `expr`, as the flake does.

        unfree = nixpkgs.with_(under="/unfree", allow_unfree=True)
        unfree.pkg("ipmiview")          # /unfree/ipmiview

    Config and overlays are part of each node's expression, so changing them rebuilds what
    uses them. Which flakes take them:
    - `config` (and `allow_unfree`) needs a nixpkgs package set (nixpkgs, a fork, or a flake
      that re-exports `import nixpkgs { … }`): it is imported again with the flake's config and
      yours over it, and its overlays followed by yours;
    - `overlays` alone need an extensible set: nixpkgs' (`appendOverlays`), or one made with
      `lib.makeExtensible` (`extend`) or `lib.makeScope` (`overrideScope`);
    - a plain attribute set takes neither (Nix reports it when it evaluates the node).
    """

    __slots__ = ("config", "flake", "inputs", "overlays", "under")
    flake: Flake
    under: str
    """The prefix of default ids, as `xin.under`'s: absolute with a leading `/`."""
    config: dict[str, Any]
    overlays: tuple[str, ...]
    """Each rendered to Nix code."""
    inputs: dict[str, Node | Output]

    def __init__(
        self,
        flake: Flake,
        under: str | None = None,
        config: dict[str, Any] | None = None,
        overlays: tuple[str, ...] = (),
        inputs: dict[str, Node | Output] | None = None,
    ) -> None:
        self.flake, self.under = flake, under or f"/{flake.name}"
        self.config, self.overlays, self.inputs = config or {}, overlays, inputs or {}

    def __repr__(self) -> str:
        parts = [repr(self.flake), f"under={self.under!r}"]
        if self.config:
            parts.append(f"config={self.config!r}")
        if self.overlays:
            parts.append(f"{len(self.overlays)} overlay(s)")
        return f"Packages({', '.join(parts)})"

    def with_(
        self,
        *,
        under: str | None = None,
        config: Mapping[str, Any] | None = None,
        allow_unfree: bool | None = None,
        overlays: Sequence[str | Template] = (),
        inputs: Mapping[str, Node | Output] | None = None,
    ) -> Packages:
        """These packages, changed (this set stays as it is):
        - `under`: the prefix of default ids (`/unfree` → `/unfree/<attr>`), as `xin.under`'s
          (relative: under the `xin.under` where a package is declared). Only ids change:
          `xin.follow` still matches the flake's name;
        - `config`: nixpkgs' config, over this set's (`{"cudaSupport": True}`);
          `allow_unfree=True` is `config={"allowUnfree": True}`;
        - `overlays`: Nix code, `final: prev: { … }`, after this set's. A t-string's values become
          Nix values; sources go in by name with `inputs`, as `inputs.<name>`:
          `with_(overlays=[t"final: prev: {{ tool = prev.tool.overrideAttrs {{ src = inputs.src; }}; }}"],
          inputs={"src": xin.fetch(…)})`.
        """
        if under is None and config is None and allow_unfree is None and not overlays and inputs is None:
            raise XinError("with_(): give under=, config=, allow_unfree=, overlays= or inputs=")
        if under is not None:
            segs = under.removeprefix("/").split("/")
            if not isinstance(under, str) or not all(re.fullmatch(r"[A-Za-z0-9._+-]+", x) for x in segs):  # pyright: ignore[reportUnnecessaryIsInstance]
                raise XinError(f"with_(under={under!r}): a job id prefix, segments of [A-Za-z0-9._+-] (absolute with a leading /)")
        cfg = dict(self.config)
        if config is not None:
            if not isinstance(config, Mapping):  # pyright: ignore[reportUnnecessaryIsInstance]
                raise XinError(f"with_(config=…): a dict of nixpkgs config, not {type(config).__name__}")
            nix_value(config, "with_(config=…)")  # checked here, where it's written
            cfg.update(config)
        if allow_unfree is not None:
            if not isinstance(allow_unfree, bool):  # pyright: ignore[reportUnnecessaryIsInstance]
                raise XinError(f"with_(allow_unfree={allow_unfree!r}): True or False")
            if config is not None and "allowUnfree" in config and config["allowUnfree"] != allow_unfree:
                raise XinError("with_(): allow_unfree= and config['allowUnfree'] disagree")
            cfg["allowUnfree"] = allow_unfree
        if isinstance(overlays, (str, Template)):
            overlays = [overlays]
        ovs = list(self.overlays)
        for i, o in enumerate(overlays):
            if isinstance(o, Template):
                ovs.append(render_nix(o))
            elif isinstance(o, str):  # pyright: ignore[reportUnnecessaryIsInstance]
                ovs.append(o)
            else:
                raise XinError(f"with_(overlays=…)[{i}]: Nix code (a str or t-string: final: prev: {{ … }}), not {type(o).__name__}")
        ins = _merge_inputs(self.inputs, inputs, "with_(inputs=…)")
        return Packages(self.flake, under or self.under, cfg, tuple(ovs), ins)

    def pkg(self, attr: str | None = None, *, id: str | None = None, export: Export = False) -> Node:
        """One package: `pkgs.pkg("python3")` is `<under>/python3`, or `id=`. `attr` may be a
        path, `"python3Packages.numpy"`, and pick outputs as Nix does: `"perl^out"`,
        `"openssl^out,dev"`, `"openssl^*"` (the id leaves them out: `<under>/perl`).
        Without `attr`, the flake's default package, at `<under>` itself (not configured
        sets: their config and overlays apply to the package set, not to the flake's packages).
        `export`: where it goes (`Export`), as `node.export()`."""
        if attr is None:
            if self._configured():
                raise XinError(
                    f"{self!r}.pkg(): the flake's default package doesn't come from the package set, so config and overlays "
                    f"don't reach it: name the package (pkg('hello')), or take the default from the flake itself ({self.flake.name}.pkg())"
                )
            return export_as(STATE.declare(id if id is not None else self.under, "nix", {"flake": self.flake}, user_stack()), export)
        path, hat, outs = attr.partition("^") if isinstance(attr, str) else ("", "", "")  # pyright: ignore[reportUnnecessaryIsInstance]
        names = outs.split(",")
        if not path or not all(path.split(".")) or (hat and outs != "*" and not all(re.fullmatch(r"[A-Za-z0-9_-]+", o) for o in names)):
            raise XinError(
                f"pkg({attr!r}): an attribute (path) of the package set, like 'python3' or 'python3Packages.numpy', "
                "perhaps with outputs: 'perl^out', 'openssl^out,dev', 'openssl^*'"
            )
        id = id if id is not None else f"{self.under}/{path}"
        if not self._configured():
            return export_as(STATE.declare(id, "nix", {"flake": self.flake, "attr": attr}, user_stack()), export)
        sel = "xin_pkgs" + "".join("." + nix_value(a, "attr") for a in path.split("."))
        if outs == "*":
            sel = f"map (o: ({sel}).${{o}}) ({sel}).outputs"
        elif hat:
            sel = "[ " + "".join(f"({sel}).{nix_value(o, 'attr')} " for o in names) + "]"
        return export_as(self._declare(id, f"xin_pkgs: {sel}", None), export)

    def expr(
        self, id: str, expr: str | Template, *, inputs: Mapping[str, Node | Output] | None = None, export: Export = False
    ) -> Node:
        """A Nix function of the package set (with `f`, the flake, and `inputs` in scope, as in
        `xin.nix`): `pkgs.expr("/tools/base", "pkgs: pkgs.buildEnv { … }")`."""
        if isinstance(expr, Template):
            expr = render_nix(expr)
        if not isinstance(expr, str):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"expr({id!r}, …): Nix code (a str or t-string), not {type(expr).__name__}")
        return export_as(self._declare(id, expr, inputs), export)

    def _configured(self) -> bool:
        return bool(self.config or self.overlays)

    def _declare(self, id: str, expr: str, inputs: Mapping[str, Node | Output] | None) -> Node:
        ins = _merge_inputs(self.inputs, inputs, f"{id}: inputs")
        if self._configured():
            expr = f"xin_base: let xin_pkgs = {self._pkgs()}; in ({expr}) xin_pkgs"
        conv = convert_fields({"inputs": ins}, f"{id}: ") if ins else {}
        return STATE.declare(id, "nix", {"flake": self.flake, "expr": expr, **conv}, user_stack())

    def _pkgs(self) -> str:
        """Nix: the configured package set, from the flake's (`xin_base`)."""
        ovs = "[ " + "".join(f"({o}) " for o in self.overlays) + "]"
        if self.config:
            cfg = nix_value(self.config, "config")
            why = nix_value(f"flake {self.flake.name!r}: its package set isn't nixpkgs' (no path, config, overlays), so it takes no config", "")
            return (
                "if xin_base ? path && xin_base ? config && xin_base ? overlays "
                f"then import xin_base.path {{ system = s; config = xin_base.config // {cfg}; overlays = xin_base.overlays ++ {ovs}; }} "
                f"else throw {why}"
            )
        why = nix_value(
            f"flake {self.flake.name!r}: its package set takes no overlays (no appendOverlays, extend or overrideScope)", ""
        )
        return (
            f"let xin_ovs = {ovs}; in if xin_base ? appendOverlays then xin_base.appendOverlays xin_ovs "
            "else if xin_base ? extend then builtins.foldl' (p: o: p.extend o) xin_base xin_ovs "
            "else if xin_base ? overrideScope then builtins.foldl' (p: o: p.overrideScope o) xin_base xin_ovs "
            f"else throw {why}"
        )


def _ref_key(v: Node | Output) -> tuple[str, str]:
    return (v.id, v.name if isinstance(v, Output) else "out")


def _merge_inputs(
    have: Mapping[str, Node | Output], more: Mapping[str, Node | Output] | None, at: str
) -> dict[str, Node | Output]:
    out = dict(have)
    if more is None:
        return out
    if not isinstance(more, Mapping):  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(f"{at}: a dict of names to nodes, not {type(more).__name__}")
    for k, v in more.items():
        if not isinstance(v, (Node, Output)):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"{at}[{k!r}]: a node (xin.fetch, xin.ingest, …), not {type(v).__name__}")
        if k in out and _ref_key(out[k]) != _ref_key(v):
            raise XinError(f"{at}: {k!r} is already an input of these packages, another node")
        out[k] = v
    return out


class Store:
    """One of the project's other stores, from `xin.store(name, path)`: lookup for
    builds, fetches and ingests, and a place for outputs (`build(store=lab)`)."""

    __slots__ = ("default", "id", "name", "path", "stack")
    name: str
    path: str
    """Absolute, or relative to the project root."""
    id: str | None
    """Its `store_id`: another store at `path` is an error instead of a silent switch."""
    default: bool
    """Builds that name no store put their outputs here."""

    def __init__(self, name: str, path: str, id: str | None, default: bool, stack: Stack) -> None:
        self.name, self.path, self.id, self.default, self.stack = name, path, id, default, stack

    def _key(self) -> tuple[object, ...]:
        return (self.name, self.path, self.id, self.default)

    def __repr__(self) -> str:
        return f"store({self.name!r}, {self.path!r})"

    def emit(self) -> dict[str, Any]:
        return {"name": self.name, "path": self.path} | ({"id": self.id} if self.id else {})


class Remote:
    """A xin server, from `xin.remote(name, url, keys=)`: its signed results
    count as built and are downloaded where needed. Not a place for outputs: `xin push`."""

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

    def emit(self) -> dict[str, Any]:
        return {"name": self.name, "url": self.url, "keys": list(self.keys)} | ({"ssh": self.ssh} if self.ssh else {})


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
# What a nix node's `expr` t-string takes: data, or Nix code as a t-string (`nix_value`).
type NixValue = None | bool | int | float | str | Template | Sequence[NixValue] | Mapping[str, NixValue]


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
    """Runs scripts with a bound interpreter and base. `py = python.builder("bin/python3",
    base=b)`, then `py.build("stats", script=t"…")` runs Python; `sh = xin.with_base(b)`, then
    `sh.build(…)` runs shell scripts with `/bin/sh` of `b`. A library binds its base this way
    once, and its calls are checked like `xin.build`'s.

    It has the rest of the module too (`sh.ingest`, `sh.nix`, `sh.tree`, `sh.under`, …), so a
    library can use the builder alone."""

    __slots__ = ("base", "host", "lang", "preludes", "program")
    program: SubPath | None
    """The interpreter: a path inside a node's output (`None`: the base's `/bin/sh`)."""
    lang: str
    """Its language: `python`, `R`, `perl` or `sh`."""
    base: Ref | Caller | None
    """The base environment of its jobs, unless a job gives `base=`; `xin.CALLER`: the base of
    the enclosing `xin.under(…, base=)`."""

    def __init__(self, program: SubPath | None, lang: str | None, base: Ref | Caller | None = None) -> None:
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

    def build(
        self,
        id: str,
        *,
        script: Template | str | Node | Output | None = None,
        args: Template | None = None,
        argv: Sequence[str] | None = None,
        inputs: Mapping[str, InputValue] | None = None,
        outputs: Sequence[str] | None = None,
        path: Sequence[str | Node | Output] | None = None,
        env: Mapping[str, str] | None = None,
        base: Ref | Caller | None = None,
        salt: str | None = None,
        list_env: bool | None = None,
        cpus: int | Literal["all", "exclusive"] | None = None,
        memory: int | str | None = None,
        pids: int | None = None,
        walltime: int | str | None = None,
        store: str | Store | None = None,
        group: str | None = None,
        trace: bool | None = None,
        ephemeral: bool | None = None,
        export: Export = False,
    ) -> Node:
        """A job whose script is in this builder's language, with its base; takes what `xin.build`
        takes. (A `with_base` builder runs shell scripts, or `argv`, exactly as `xin.build`.)

        `script` is a t-string in the language, or a file (a node such as
        `xin.ingest("scripts/qc.py")`), run as `<interpreter> <file> <args>`. In a t-string, a
        node becomes an expression of the language for its path, read from
        `/etc/xin/inputs.json`: `open({table})` in Python, `readLines({table})` in R (which needs
        `jsonlite`); a list a list, a dict a label → path mapping. Other values are inserted as
        text (`{name!r}` for a Python string). Nothing is substituted in a file: it gets its
        inputs through `args` (a t-string in shell syntax: `t"{reads} out.txt"`) or `inputs=`.
        The builder's node goes on `PATH` first; `base` defaults to the builder's (`builder(…, base=)`).
        """
        fields = {k: v for k, v in locals().items() if k not in ("self", "id", "export") and v is not None}
        if base is None and self.base is not None:
            fields["base"] = self.base
        if self.program is not None and (argv is not None or script is None):
            raise XinError(f"{self!r}.build({id!r}): give script= (argv= runs no interpreter: use xin.with_base)")
        from . import _build  # pyright: ignore[reportPrivateUsage]

        return _build(id, fields, export, self if self.program is not None else None)

    def netbuild(
        self,
        id: str,
        *,
        script: Template | str | Node | Output | None = None,
        args: Template | None = None,
        argv: Sequence[str] | None = None,
        inputs: Mapping[str, InputValue] | None = None,
        path: Sequence[str | Node | Output] | None = None,
        env: Mapping[str, str] | None = None,
        base: Ref | Caller | None = None,
        oh: str | None = None,
        salt: str | None = None,
        list_env: bool | None = None,
        cpus: int | Literal["all", "exclusive"] | None = None,
        memory: int | str | None = None,
        pids: int | None = None,
        walltime: int | str | None = None,
        store: str | Store | None = None,
        group: str | None = None,
        trace: bool | None = None,
        export: Export = False,
    ) -> Node:
        """`xin.netbuild` with this builder's language and base: a job with network, identified by
        its one output (`out`), which is pinned in `xin.lock` on first run."""
        fields = {k: v for k, v in locals().items() if k not in ("self", "id", "export") and v is not None}
        if base is None and self.base is not None:
            fields["base"] = self.base
        if self.program is not None and (argv is not None or script is None):
            raise XinError(f"{self!r}.netbuild({id!r}): give script= (argv= runs no interpreter: use xin.with_base)")
        if self.preludes:
            raise XinError(f"{self!r}.netbuild({id!r}): a netbuild has no prelude (it always runs in a sandbox of its own)")
        from . import _build  # pyright: ignore[reportPrivateUsage]

        return _build(id, fields, export, self if self.program is not None else None, kind="netbuild")

    def builder(self, of: Node | Output, sub: str, *, lang: str | None = None) -> Builder:
        """Another builder with this one's base: `sh.builder(python, "bin/python3")`."""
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
        rel = id[1:] if id.startswith("/") else id
        if not rel or not all(re.fullmatch(r"[A-Za-z0-9._+-]+", seg) and seg not in (".", "..") for seg in rel.split("/")):
            raise XinError(f"{what}: the id is a job id: `/`-separated segments of [A-Za-z0-9._+-]")
        if isinstance(script, str):
            script = Plain(script)
        elif not isinstance(script, (Template, Node, Output, Code)):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"{what}: the prelude is a t-string, a plain string or a file (a node), not {type(script).__name__}")
        b = Builder(self.program, self.lang, self.base)
        b.preludes = (*self.preludes, script)
        b.host = absolute_id(id)
        return b

    def __repr__(self) -> str:
        if self.program is None:
            return f"with_base({self.base!r})"
        pre = f".prelude({self.host!r}, …)" if self.host else ""
        return f"{self.program.of!r}.builder({self.program.sub!r}){pre}"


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


def _input(v: object, at: str = "") -> Any:
    if isinstance(v, (list, tuple)):
        return [_ref(x, f"{at}[{i}]") for i, x in enumerate(v)]  # pyright: ignore[reportUnknownVariableType, reportUnknownArgumentType]
    if isinstance(v, Mapping):
        return {str(k): _ref(x, f"{at}[{k!r}]") for k, x in v.items()}  # pyright: ignore[reportUnknownVariableType]
    return _ref(v, at)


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

    script: Template | Node | Output
    args: Template
    argv: Sequence[str]
    inputs: Mapping[str, InputValue]
    outputs: Sequence[str]
    path: Sequence[str | Node | Output]
    env: Mapping[str, str]
    base: Ref
    salt: str
    list_env: bool
    cpus: int | Literal["all", "exclusive"]
    memory: int | str
    pids: int
    walltime: int | str
    store: str | Store
    group: str
    trace: bool


DRV = ("script", "argv", "base", "inputs", "path", "outputs", "env", "salt", "list_env")
NET_DRV = tuple(k for k in DRV if k != "outputs") + ("oh",)  # D-83: one output; `oh` pins it
BUILDS = ("build", "netbuild")
RESOURCES = ("cpus", "memory", "pids", "walltime")
META = ("store", "group", "trace", "fork", "ephemeral")


class NodeDef:
    __slots__ = ("also", "builder", "caller", "derived", "fields", "group", "id", "kind", "prefixed", "stack")

    def __init__(self, id: str, kind: str, fields: dict[str, Any], stack: Stack, group: str | None = None) -> None:
        self.id, self.kind, self.fields, self.stack = id, kind, fields, stack
        self.group = group  # the generator's automatic group (from a template's shape)
        self.also: list[Stack] = []  # further, identical declarations
        # For a build: its builder (D-63), and the inputs and env names its script made, which
        # a `set(script=…)` replaces.
        self.builder: Builder | None = None
        self.derived: set[str] = set()
        self.prefixed = False  # a relative id under a `under` prefix
        self.caller = False  # from a `xin.CALLER` builder: takes the base of `under(base=)` (D-65)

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
        self.frozen: dict[str, tuple[Any, Stack]] = {}
        self.pending: list[tuple[str, str, str, str, asyncio.Future[Any]]] = []  # job, output, path, mode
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

    # declaring

    def declare(
        self, id: str, kind: str, fields: dict[str, Any], stack: Stack, *, absolute: bool = False, group: str | None = None
    ) -> Node:
        """Declare a node. Declaring the same job id again with the same fields (as declared, not
        as changed by `set` since) returns the same node; with other fields it is an error."""
        prefixed = not absolute and not id.startswith("/") and _prefix.get() != ""
        id = id if absolute else absolute_id(id)
        for k, v in fields.items():
            try:
                unawaited(v, f"{id}: {k}")
            except XinError as e:
                raise XinError(f"{e}\n{where(stack, 'declared')}") from None
        n = NodeDef(id, kind, {k: v for k, v in fields.items() if v is not None}, stack, group)
        n.prefixed = prefixed
        if old := self.nodes.get(id):
            if d := _diff(old, n):
                raise XinError(f"{id} is declared twice, differently:\n{d}\n{old.declared()}\n{where(stack, 'again')}")
            old.also.append(stack)
            return Node(id)
        self.check(n, n.fields, [])
        self.nodes[id] = n
        self.cache.clear()
        return Node(id)

    # named flakes (D-64)

    def flake(self, name: str, url: str, stack: Stack) -> Flake:
        if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z0-9._+-]+", name):  # pyright: ignore[reportUnnecessaryIsInstance]
            word = re.sub(r"[^A-Za-z0-9._+-]+", "-", name.rsplit("/", 1)[-1]).strip("-") if isinstance(name, str) else ""  # pyright: ignore[reportUnnecessaryIsInstance]
            word = word or "nixpkgs"
            raise XinError(
                f"xin.flake({name!r}, …): a flake's name is one word of letters, digits and . _ + - (like {word!r}).\n"
                "It isn't a job id: it is the key `xin.follow` matches, the same for every library (like an input's name in a "
                "Nix flake), so it can't be put under a prefix.\n"
                f"Where its jobs go is up to you: {word}.pkg('tool', id='/flakes/{word}/tool'), "
                f"{word}.with_(under='/flakes/{word}').pkg('tool'), and its source as a job: {word}.source_node() "
                f"(at /flakes/{word})\n{where(stack, 'declared')}"
            )
        if not isinstance(url, str) or not url:  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"xin.flake({name!r}, {url!r}): the second argument is a flake url, like 'github:NixOS/nixpkgs/<rev>' or './flakes/{name}'\n{where(stack, 'declared')}")
        f = Flake(name, url, stack)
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
        stores = [s.emit() for s in self.stores.values() if isinstance(s, Store)]
        remotes = [r.emit() for r in self.stores.values() if isinstance(r, Remote)]
        if stores:
            out["stores"] = stores
        if remotes:
            out["remotes"] = remotes
        default = next((s.name for s in self.stores.values() if isinstance(s, Store) and s.default), None)
        if default:
            out["defaults"] = {"meta": {"store": default}}
        if self.retention is not None:
            out["retention"] = self.retention[0]
        return out

    def declare_retention(self, policy: dict[str, Any], stack: Stack) -> None:
        """`xin.retention` (D-116): once per program."""
        if self.retention is not None:
            raise XinError(f"xin.retention is declared twice\n{where(self.retention[1], 'declared')}\n{where(stack, 'declared')}")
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
            for op in self.sets:
                if op.rx.fullmatch(id) and op.fields.get("store") is not None:
                    stack = op.stack
            if isinstance(decl, Remote):
                raise XinError(f"{id}: store={name!r} is a remote: outputs get there with `xin push`, not store=\n{where(stack, 'given')}")
            known = ", ".join(n for n, d in self.stores.items() if isinstance(d, Store)) or "none"
            raise XinError(
                f"{id}: store={name!r} is not declared: `xin.store({name!r}, path)` (declared: {known})\n{where(stack, 'given')}"
            )

    def flake_url(self, f: Flake) -> str:
        follow = self.follows.get(f.name)
        return follow[0] if follow else f.url

    def follow(self, name: str, url: str, stack: Stack) -> None:
        if (old := self.follows.get(name)) is not None:
            if old[0] != url:
                raise XinError(
                    f"xin.follow({name!r}): two urls\n  {old[0]}\n{where(old[1], 'followed')}\n  {url}\n{where(stack, 'followed')}"
                )
            return
        for id, (_, rstack) in self.frozen.items():
            f = self.nodes[id].fields.get("flake")
            if isinstance(f, Flake) and f.name == name and self.flake_url(f) != url:
                raise XinError(
                    f"xin.follow({name!r}) would change {id}, which the program read before: what it read came "
                    f"from the old url, so follow before the first read\n{where(rstack, 'read')}\n{where(stack, 'followed')}"
                )
        self.follows[name] = (url, stack)
        self.cache.clear()

    def flake_warnings(self) -> list[str]:
        out: list[str] = []
        for name, pins in sorted(self.flakes.items()):
            if len(pins) > 1 and name not in self.follows:
                places = "\n".join(f"  {f.url}\n{where(f.stack, 'declared')}" for f in pins)
                out.append(
                    f"warning: flake {name!r} has {len(pins)} pins, each with its own packages; "
                    f"`xin.follow({name!r}, url)` makes them one\n{places}"
                )
        return out

    def same_leaves(self) -> list[str]:
        """Leaves with one recipe under several ids, one of them from a relative id under a prefix:
        a catalog function called inside `under` (use `/tools/…`). Absolute ids with one recipe
        are fine: a library's `/qc/tools/gawk` that follows the project's flake (D-64)."""
        seen: dict[str, list[str]] = {}
        for n in self.nodes.values():
            if n.kind not in BUILDS:
                key = json.dumps([n.kind, emit(n, n.fields)], sort_keys=True)
                seen.setdefault(key, []).append(n.id)
        return [
            f"warning: one {self.nodes[ids[0]].kind} recipe under {len(ids)} job ids: {', '.join(ids)}"
            + " (called inside `under`? an absolute id starts with `/`)"
            for ids in seen.values()
            if len(ids) > 1 and any(self.nodes[i].prefixed for i in ids)
        ]

    def add_set(self, pattern: str, fields: dict[str, Any], override: bool, stack: Stack, *, exact: bool) -> None:
        for k, v in fields.items():
            try:
                unawaited(v, f"{pattern}: {k}")
            except XinError as e:
                raise XinError(f"{e}\n{where(stack, 'set')}") from None
        conv = convert_fields(fields, f"{pattern}: ")
        op = SetOp(pattern, conv, override, stack)
        recipe = [k for k in conv if k in DRV + ("oh",) or (pattern in self.nodes and self.nodes[pattern].kind not in BUILDS)]
        if exact and pattern in self.frozen and recipe:
            raise XinError(
                f"{pattern} can't be changed: the program read it before, and what it read came from the recipe as it was\n"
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
        if n.kind in BUILDS and (isinstance(vals.get("script"), (Template, Plain, Node, Output, Code)) or "args" in vals):
            vals = rerender(n, vals, [op.stack for op in ops])
        if ops:
            self.check(n, vals, ops)
        self.cache[n.id] = vals
        return vals

    def check(self, n: NodeDef, vals: dict[str, Any], ops: list[SetOp]) -> None:
        if n.kind in BUILDS:
            bad = [k for k in vals if k not in _drv(n.kind) + RESOURCES + META]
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
            if n.kind in BUILDS:
                refs.append(vals.get("base", ""))
            for r in refs:
                if r and (j := _job_of(r)):
                    if j not in self.nodes:
                        raise XinError(f"{id}: refers to {j!r}, which is never declared\n{n.declared()}")
                    todo.append(j)
        return sorted(seen)

    def graph(self, roots: list[str] | None = None) -> dict[str, Any]:
        """The graph of `roots` and what they need (for a `read`, every base is checked), or of
        everything (`resolve` checks the bases last, after the more specific errors)."""
        ids = self.closure(roots) if roots is not None else sorted(self.nodes)
        if roots is not None:
            self.check_bases(ids)
        nodes = {id: emit(self.nodes[id], self.effective(self.nodes[id])) for id in ids}
        if roots is not None:
            self.check_stores(nodes)
        return {"xin": 1, **self.top_level(), "nodes": nodes}

    def check_bases(self, ids: list[str]) -> None:
        for id in ids:
            n = self.nodes[id]
            if n.kind in BUILDS and "base" not in self.effective(n):
                if n.caller:
                    raise XinError(
                        f"{id}: no base: it takes the caller's (xin.CALLER): declare it inside "
                        f"`with xin.under(prefix, base=…)`, or set it: `xin.tree[…].set(base=…)`\n{n.declared()}"
                    )
                raise XinError(
                    f"{id}: no base: give base= (the environment with /bin/sh), or bind it once for a "
                    f"library or project: `sh = xin.with_base(base)`, then `sh.build(…)`\n{n.declared()}"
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
                raise XinError(f"xin.follow({name!r}): no flake has this name (declared: {known})\n{where(stack, 'followed')}")
        self.closure(sorted(self.nodes))  # every reference must name a declared node
        g = self.graph()
        for name, ops in self.unexports.items():
            if name not in self.exports:
                raise XinError(f"xin.unexport({name!r}): there is no such export{known_exports(self)}\n{where(ops[0].stack, 'unexported')}")
        if self.exports:
            g["exports"] = {name: self._export(name) for name in sorted(self.exports)}
        for op in self.sets:
            if not op.used:
                raise XinError(f"{op.pattern!r} matches no node\n{where(op.stack, 'set')}")
        for id, (snap, stack) in self.frozen.items():
            if g["nodes"][id]["drv"] != snap["drv"]:  # meta (resources, placement) may still change
                ops = [where(op.stack, "changed") for op in self.sets if op.rx.fullmatch(id)]
                raise XinError(f"{id} was changed after the program read it: what it read came from the recipe as it was\n{where(stack, 'read')}\n" + "\n".join(ops))
        self.check_bases(sorted(self.nodes))
        self.check_stores(g["nodes"])
        # Where each node was declared, for messages about it (not part of any recipe).
        g["locations"] = {
            id: [f"{show_path(f.filename)}:{f.lineno}" for f in self.nodes[id].stack]
            for id in sorted(self.nodes)
            if self.nodes[id].stack
        }
        return g


    def export_jobs(self, name: str, chain: tuple[str, ...]) -> dict[str, tuple[set[str], Stack]]:
        """Export `name`'s jobs: job id → (outputs, where it was added). Its additions (other
        exports, `xin.exports[...]`, taken in whole), then its removals (`xin.unexport`).
        `chain`: the exports that take this one in, to find cycles."""
        if name in chain:
            raise XinError(f"exports take each other in: {' → '.join((*chain, name))}\n{where(self.exports[name][0].stack, 'exported')}")
        jobs: dict[str, tuple[set[str], Stack]] = {}
        for op in self.exports[name]:
            for id, out in op.resolve(self, (*chain, name)):
                n = self.nodes[id]
                outs = self.effective(n).get("outputs", ["out"]) if n.kind in BUILDS else ["out"]
                if out not in outs:
                    hint = ': name the outputs (`export={"pdf": True}`, or `node.out("pdf")`)' if out == "out" else ""
                    raise XinError(f"export {name!r}: {id} has no output {out!r} (it has: {', '.join(outs)}){hint}\n{where(op.stack, 'exported')}")
                jobs.setdefault(id, (set(), op.stack))[0].add(out)
        for op in self.unexports.get(name, []):
            op.remove(self, name, jobs, (*chain, name))
        return jobs

    def _export(self, name: str) -> dict[str, list[str]]:
        """An export as the graph writes it, checked as xin checks it, with stacks."""
        ops = self.exports[name]
        if name in self.nodes:
            raise XinError(f"export {name!r}: a node has this id too\n{self.nodes[name].declared()}\n{where(ops[0].stack, 'exported')}")
        if name == "adhoc" or name.endswith(("-live", "-partial")):
            raise XinError(f"export {name!r}: names can't be `adhoc` or end in `-live` or `-partial`\n{where(ops[0].stack, 'exported')}")
        jobs = self.export_jobs(name, ())
        for id, (_, st) in sorted(jobs.items()):
            parent = id
            while "/" in parent:
                parent = parent.rsplit("/", 1)[0]
                if parent in jobs:
                    raise XinError(
                        f"export {name!r}: {id!r} lies inside {parent!r}, which is exported too (a link can't hold entries)\n"
                        f"{where(jobs[parent][1], parent)}\n{where(st, id)}"
                    )
        return {id: sorted(outs) for id, (outs, _) in sorted(jobs.items())}


KIND_FIELDS: dict[str, tuple[str, ...]] = {
    "ingest": ("path",),
    "reference": ("path",),
    "nix": ("flake", "attr", "expr", "inputs"),
    "fetch": ("url", "git", "sha256", "unpack", "strip", "rev", "submodules"),
    "literal": ("files", "executable"),
}


def _drv(kind: str) -> tuple[str, ...]:
    return NET_DRV if kind == "netbuild" else DRV


def emit(n: NodeDef, vals: dict[str, Any]) -> dict[str, Any]:
    if n.kind not in BUILDS:
        drv = {k: STATE.flake_url(v) if isinstance(v, Flake) else v for k, v in sorted(vals.items())}
        return {"kind": n.kind, "drv": drv}
    drv = {k: vals[k] for k in _drv(n.kind) if k in vals}
    meta: dict[str, Any] = {k: vals[k] for k in META if k in vals}
    if isinstance(meta.get("store"), (Store, Remote)):
        meta["store"] = meta["store"].name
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
_under_base: contextvars.ContextVar[Ref | None] = contextvars.ContextVar("xin_under_base", default=None)  # D-65
_under_store: contextvars.ContextVar[str | Store | None] = contextvars.ContextVar("xin_under_store", default=None)

type ExportMap = Literal[False] | str | Mapping[str, bool | str]
"""`under(export=)` (D-98): `False` drops the exports made inside, a name sends them all there,
a dict maps them by name (`"*"`: every name it doesn't mention; `True` keeps the name)."""


class _Mapping(NamedTuple):
    map: ExportMap
    stack: Stack
    used: set[str]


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
                f"export {name!r} is made inside `under(export=…)`, which doesn't say where it goes: "
                f"add {name!r}: \"<name>\" (or False), or \"*\" for every other name\n{where(stack, 'exported')}\n{where(m.stack, 'under')}"
            )
        m.used.add(key)
        v = m.map[key]
        if v is False:
            return None
        if isinstance(v, str):
            name = v.lstrip("/")
    return name


def _check_export_map(m: object, stack: Stack) -> ExportMap:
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
        "xin.under(export=…): False (no exports), an export's name (all go there), or a dict "
        f"export name → new name, True or False (\"*\" for the rest), not {m!r}\n{where(stack, 'called')}"
    )


def absolute_id(id: str) -> str:
    """`id` under the current prefix (`under`); an id starting with `/` is absolute (for shared nodes such
    as tools, which must be one node wherever they are used)."""
    if id.startswith("/"):
        return id[1:]
    p = _prefix.get()
    return f"{p}/{id}" if p else id


@contextlib.contextmanager
def under(
    prefix: str | None = None, *, base: Ref | None = None, store: str | Store | None = None, export: ExportMap | None = None
) -> Iterator[None]:
    """Defaults for what is declared inside:
    - `prefix`: put it under `prefix/`;
    - `base`: the base of the jobs of libraries that take the caller's
      (`xin.with_base(xin.CALLER)`). Other jobs keep theirs: a plain `xin.build` without a
      base stays an error;
    - `store`: where builds that don't name a store put their outputs (`xin.store`);
    - `export`: where the exports made inside go, a library's included: `False` nowhere,
      `"qc"` all into the export `qc`, or by name, `{"default": "qc", "plots": False}`. A
      name the dict doesn't mention is an error, unless it has `"*"` (`"*": True` keeps the
      rest as they are); a key nothing inside exported to is an error too.

    This is how a library's jobs are used more than once:

        with xin.under("qc/a"):
            qc.qc(reads_a)      # declares qc/a/count, qc/a/summary
        xin.tree["qc/*/count"].set(cpus=2)

    and how its outputs go elsewhere, ids unchanged: `with xin.under(store=lab): …`.

    Job ids given to `build`, `node` and `tree[...]` inside are relative to the prefix, unless
    they start with `/`. `under` nests; the innermost value of each wins.
    """
    if prefix is None and base is None and store is None and export is None:
        raise XinError(f"xin.under(): give a prefix, base=, store= or export=\n{where(user_stack(), 'called')}")
    mapping = _Mapping(_check_export_map(export, user_stack()), user_stack(), set()) if export is not None else None
    if base is not None:
        _ref(base)  # a reference, checked now
    if isinstance(store, Remote):  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(f"xin.under(store={store.name!r}): a remote: outputs get there with `xin push`\n{where(user_stack(), 'called')}")
    tok = _prefix.set(absolute_id(prefix)) if prefix is not None else None
    btok = _under_base.set(base) if base is not None else None
    stok = _under_store.set(store) if store is not None else None
    etok = _under_export.set((*_under_export.get(), mapping)) if mapping is not None else None
    try:
        yield
        if mapping is not None and isinstance(mapping.map, Mapping):
            unused = sorted(k for k in mapping.map if k != "*" and k not in mapping.used)
            if unused:
                raise XinError(f"xin.under(export=…) maps {', '.join(map(repr, unused))}, but nothing inside exported to it\n{where(mapping.stack, 'under')}")
    finally:
        if etok is not None:
            _under_export.reset(etok)
        if stok is not None:
            _under_store.reset(stok)
        if btok is not None:
            _under_base.reset(btok)
        if tok is not None:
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
        """Select nodes by job id, matched against the whole id, as gitignore matches paths: `*`
        any characters within one segment, `?` one character (not `/`), `**` as a whole segment
        zero or more segments; everything else is literal (no `[...]` or `{a,b}`).
        `tree["align/*"]` matches `align/s1`, not `align/s1/bam`; `qc/**` everything below `qc`
        (not `qc` itself); `a/**/b` matches `a/b` and `a/x/y/b`; `**/report` every `report`.

        Relative to the current `under`; a leading `/` makes it absolute. Matched when the graph
        is written, so nodes declared later are included; matching nothing is an error."""
        try:
            check_glob(pattern)
        except XinError as e:
            raise XinError(f"{e}\n{where(user_stack(), 'selected')}") from None
        return Selection(absolute_id(pattern))


tree = Tree()


# ---------------------------------------------------------------- exports (D-61)


type Exportable = Node | Output | Selection | ExportRef | str


class ExportOp:
    __slots__ = ("stack", "what")

    def __init__(self, what: Exportable, stack: Stack) -> None:
        self.what, self.stack = what, stack

    def resolve(self, state: State, chain: tuple[str, ...]) -> list[tuple[str, str]]:
        """(job id, output) pairs; globs, ids and other exports are matched now, when the graph
        is written."""
        match self.what:
            case ExportRef():
                if self.what.name not in state.exports:
                    raise XinError(f"xin.exports[{self.what.name!r}]: there is no such export{known_exports(state)}\n{where(self.stack, 'exported')}")
                jobs = state.export_jobs(self.what.name, chain)
                return [(id, out) for id, (outs, _) in sorted(jobs.items()) for out in sorted(outs)]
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
        return pairs

    def remove(self, state: State, name: str, jobs: dict[str, tuple[set[str], Stack]], chain: tuple[str, ...]) -> None:
        """Take this out of export `name`'s `jobs` (`xin.unexport`): a node, id or glob the whole
        job, an output that output, an export what it has. What isn't in it is an error."""
        def missing(what: str) -> XinError:
            return XinError(f"xin.unexport({name!r}): {what} isn't in the export\n{where(self.stack, 'unexported')}")

        match self.what:
            case Output():
                outs = jobs.get(self.what.id, (set[str](), ()))[0]
                if self.what.name not in outs:
                    raise missing(f"{self.what.id}:{self.what.name}")
                outs.discard(self.what.name)
                if not outs:
                    del jobs[self.what.id]
            case Selection():
                rx = _glob(self.what.pattern)
                ids = [id for id in jobs if rx.fullmatch(id)]
                if not ids:
                    raise missing(f"nothing that {self.what.pattern!r} matches")
                for id in ids:
                    del jobs[id]
            case ExportRef():
                if self.what.name not in state.exports:
                    raise XinError(f"xin.exports[{self.what.name!r}]: there is no such export{known_exports(state)}\n{where(self.stack, 'unexported')}")
                pairs = [(id, out) for id, (outs, _) in state.export_jobs(self.what.name, chain).items() for out in outs]
                if not any(out in jobs.get(id, (set[str](), ()))[0] for id, out in pairs):
                    raise missing(f"nothing of export {self.what.name!r}")
                for id, out in pairs:
                    if id in jobs:
                        jobs[id][0].discard(out)
                        if not jobs[id][0]:
                            del jobs[id]
            case Node() | str():
                id = self.what.id if isinstance(self.what, Node) else self.what
                if id not in jobs:
                    raise missing(id)
                del jobs[id]


class ExportRef:
    """An export, to take into another (`xin.export("default", xin.exports["qc"])`) or take out
    of one (`xin.unexport`). Use `xin.exports[name]`."""

    __slots__ = ("name",)

    def __init__(self, name: str) -> None:
        self.name = name

    def __repr__(self) -> str:
        return f"xin.exports[{self.name!r}]"


class Exports:
    """All exports, by name: `xin.exports["qc"]`. Use the instance `xin.exports`."""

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
    """Add to the export `name`: what `xin build <name>` builds, and shows in
    `xin-results-<name>/` (`default`: what `xin build` builds, in `xin-results/`).

    Each of `what` is a node (its output `out`), an output (`node.out("pdf")`), a job id, or
    `xin.tree["qc/*"]` (each match's `out`); ids and globs are resolved when the graph is
    written. A job that exports only `out` appears at its job id, otherwise each output at
    `<job id>/<output>`. Exporting a job twice adds up its outputs; a job id inside another
    exported one (`a` and `a/b`) is an error.

        xin.export("qc", xin.tree["qc/*"])
        xin.export("default", plot.out("pdf"), report)
    """
    stack = user_stack()
    _export_ops(STATE.exports, "export", name, what, stack)


def unexport(name: str, *what: Exportable) -> None:
    """Take out of the export `name` what was added to it, here or by a library: the escape
    hatch for a library's exports you don't want.

    Each of `what` is a node or job id (the whole job), an output (that output), a glob
    `xin.tree["qc/*"]` (every job of the export it matches) or `xin.exports["other"]` (what
    that export has). Removals apply after all additions, when the graph is written, so it
    doesn't matter whether the library is called before or after. Taking out what isn't in
    the export is an error.

        xin.unexport("default", xin.tree["qc/*/plot"])
    """
    _export_ops(STATE.unexports, "unexport", name, what, user_stack())


def _export_ops(into: dict[str, list[ExportOp]], verb: str, name: str, what: Sequence[Exportable], stack: Stack) -> None:
    if not isinstance(name, str) or not name.strip("/"):  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(f"{verb}: the export's name is a non-empty str (\"default\", \"qc\"), not {name!r}\n{where(stack, verb + 'ed')}")
    mapped = mapped_export(name.lstrip("/"), stack)
    if mapped is None:  # `under(export=…)` drops it
        return
    ops = into.setdefault(mapped, [])
    for w in what:
        if isinstance(w, str):
            w = absolute_id(w)
        elif not isinstance(w, (Node, Output, Selection, ExportRef)):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(
                f"{verb} {mapped!r}: can't {verb} {w!r} (a node, an output, a job id, xin.tree[...] or xin.exports[...])\n{where(stack, verb + 'ed')}"
            )
        ops.append(ExportOp(w, stack))


type Export = bool | str | Mapping[str, bool]
"""Where a node goes, for every declarer's `export=` and `node.export()` (D-90): `True` its
`out` to the `default` export, an export's name (`"tools"`) its `out` there, a dict of outputs
(`{"pdf": True, "png": True}`) those to `default`, `False` nowhere."""


def export_as[N: (Node, Output)](n: N, export_: Export) -> N:
    """Apply an `Export` to `n`, a node or one output; `n`, for chaining."""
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
        name = f"{n.id}^{n.name}" if isinstance(n, Output) else n.id
        raise XinError(f"{name}: export is {what}, not {export_!r}\n{where(user_stack(), 'declared')}")
    return n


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


_XIN_VALUES = (Node, Output, Code, SubPath)

# How a language writes a sequence of path expressions (a list of `.path()`s).
_SEQ = {"sh": ("", " ", ""), "python": ("[", ", ", "]"), "R": ("c(", ", ", ")"), "perl": ("(", ", ", ")")}


def _holds_xin(v: object) -> bool:
    """Does a container hold xin values (which `format` would turn into their repr)?"""
    if isinstance(v, (list, tuple, set, frozenset)):
        return any(isinstance(x, _XIN_VALUES) or _holds_xin(x) for x in v)  # pyright: ignore[reportUnknownVariableType]
    if isinstance(v, Mapping):
        return any(isinstance(x, _XIN_VALUES) or _holds_xin(x) for x in v.values())  # pyright: ignore[reportUnknownVariableType]
    return False


def nix_value(v: object, at: str) -> str:
    """A Python value as a Nix value: None, bools, ints, floats, strings, and lists, tuples and
    dicts (str keys) of them. A t-string is Nix code, inserted as written (its own values
    become Nix values): `t"builtins.fetchurl {{ url = {url}; sha256 = {sha}; }}"`.
    `at` names the value in errors."""
    if isinstance(v, Template):
        return "(" + render_nix(v) + ")"
    if v is None:
        return "null"
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, int):
        if not -(2**63) < v < 2**63:  # (Nix can't write -2**63 either)
            raise XinError(f"{at}: {v} doesn't fit in a Nix integer (64 bits)")
        return str(v) if v >= 0 else f"({v})"  # `[ 1 (-1) ]`, not `[ 1 -1 ]` (a subtraction)
    if isinstance(v, float):
        if v != v or v in (float("inf"), float("-inf")) or 0 < abs(v) < 2.2250738585072014e-308:
            raise XinError(f"{at}: {v} has no Nix value")  # (Nix can't read subnormal floats either)
        m, e, x = repr(abs(v)).partition("e")
        r = (m if "." in m else m + ".0") + e + x  # Nix wants the point: `1.0e+20`, not `1e+20`
        return r if v >= 0 else f"(-{r})"
    if isinstance(v, str):
        esc = v.replace("\\", "\\\\").replace('"', '\\"').replace("${", "\\${")
        return '"' + esc.replace("\n", "\\n").replace("\r", "\\r").replace("\t", "\\t") + '"'
    if isinstance(v, _XIN_VALUES):
        raise XinError(f"{at}: a node can't go into a Nix expression (Nix evaluates it before xin builds anything)")
    if isinstance(v, (list, tuple)):
        items = [nix_value(x, at) for x in v]  # pyright: ignore[reportUnknownVariableType]
        return "[ " + " ".join(items) + " ]" if items else "[ ]"
    if isinstance(v, Mapping):
        parts: list[str] = []
        for k, x in v.items():  # pyright: ignore[reportUnknownVariableType]
            if not isinstance(k, str):
                raise XinError(f"{at}: a Nix attribute set has string keys, not {k!r}")
            parts.append(f"{nix_value(k, at)} = {nix_value(x, at)};")
        return "{ " + " ".join(parts) + " }" if parts else "{ }"
    raise XinError(f"{at}: a {type(v).__name__} has no Nix value (give None, a bool, number or str, or a list or dict of them)")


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
        if isinstance(v, _XIN_VALUES) or _is_ref(v) or _holds_xin(v):
            raise XinError(
                f"{at}: {{{item.expression}}} is a node: a literal is plain text, and a node's path differs "
                "per run; pass the node as an input of the job and use its path there"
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
            "script unquoted (letters, digits and ._+@%=,:-/ only); rename the file, or use the directory: "
            f'"$in_<name>/{path}" with inputs=, or {{{expression}.path(…)}} for a plain name'
        )
    return path


def render_nix(t: Template) -> str:
    """A Nix expression template: every `{value}` (or `{value:nix}`) becomes a Nix value."""
    parts: list[str] = []
    for item in t:
        if isinstance(item, str):
            parts.append(item)
            continue
        if item.format_spec not in ("", "nix"):
            raise XinError(f"{{{item.expression}:{item.format_spec}}}: in a Nix expression a value becomes a Nix value; no format spec")
        unawaited(item.value, f"{{{item.expression}}}")
        conv = {"r": repr, "s": str, "a": ascii}.get(item.conversion or "", lambda x: x)
        parts.append(nix_value(conv(item.value), f"{{{item.expression}}}"))
    return "".join(parts)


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
    for item in t:
        if isinstance(item, str):
            parts.append(item)
            shape.append(item)
            continue
        assert isinstance(item, Interpolation)
        v, spec = item.value, item.format_spec
        sub = None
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
                want = _ref(el)
                name = f"{base}_{i}"
                while name in inputs and inputs[name] != want:
                    name += "_"
                inputs[name] = want
                text = lg.one.format(n=name)
                texts.append(text if esub is None else lg.sub.format(e=text, s=esub))
                shape.append(f"<in:{name}:/{esub or ''}>")
            open_, sep, close = _SEQ.get(lang, _SEQ["python"])
            parts.append(f"\x00{len(subst)}\x00")
            subst.append(open_ + sep.join(texts) + close)
            continue
        if spec == "" and (one := _one_file(v, item.expression)) is not None:
            v = SubPath(v, one)  # D-85: a literal with one file is that file  # pyright: ignore[reportArgumentType]
        if not _is_ref(v) and not isinstance(v, SubPath) and spec != "env" and _holds_xin(v):
            raise XinError(
                f"{{{item.expression}}}: holds nodes or paths mixed with other values, or nested; "
                "a script takes a node, an output, a `.path()`, or a list or dict of nodes, or a list of `.path()`s"
            )
        if isinstance(v, SubPath):
            if spec:
                raise XinError(f"{{{item.expression}:{spec}}}: a path takes no format spec")
            v, sub = v.of, v.sub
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
            val = v if isinstance(v, str) else repr(v) if item.conversion == "r" else str(v)
            if name in env and env[name] != val:
                raise XinError(f"{{{item.expression}:env}} has two values in one script")
            env[name] = val
            text = lg.env.format(n=name)
            shape.append(f"<env:{name}>")
        else:
            conv = {"r": repr, "s": str, "a": ascii}.get(item.conversion or "", lambda x: x)
            text = format(conv(v), spec)
            shape.append("<text>")
        parts.append(f"\x00{len(subst)}\x00")
        subst.append(text)
    script = dedent("".join(parts)) if strip else "".join(parts)
    script = re.sub(r"\x00(\d+)\x00", lambda m: subst[int(m.group(1))], script)
    return script, "\x00".join(shape)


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
        if k == "script":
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
            if not isinstance(v, Template):
                raise XinError("args must be a t-string in shell syntax (t\"{reads} out.txt\")")
            out[k] = v
        elif k == "inputs":
            out[k] = {str(name): _input(x, f"{who}inputs[{str(name)!r}]") for name, x in v.items()}
        elif k == "base":
            out[k] = _ref(v, f"{who}base")
        elif k in ("argv", "outputs"):
            out[k] = [str(x) for x in v]
        elif k == "env":
            out[k] = {str(a): str(b) for a, b in v.items()}
        else:
            out[k] = v
    return out


def _script(
    conv: dict[str, Any], builder: Builder | None, inputs: dict[str, Any], env: dict[str, str]
) -> tuple[str, str, dict[str, Any] | None] | None:
    """The `script` text and shape of a build (D-63): a t-string in shell, or in the builder's
    language, or a file; with `args`. And with a prelude, its `meta.fork` (D-91)."""
    script, args = conv.get("script"), conv.pop("args", None)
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
        return (*render(script, inputs, env, strip=strip, lists=lists), None)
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
            delim = "XIN_" + hashlib.sha256(code.encode()).hexdigest()[:12]
            texts.append(f"cat > /tmp/xin-script.sh <<'{delim}'\n{code}{delim}\n")
            shapes.append(shape)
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
            delim = "XIN_" + hashlib.sha256(code.encode()).hexdigest()[:12]
            texts.append(f"cat > /tmp/xin-script.{ext} <<'{delim}'\n{code}{delim}\n")
            shapes.append(shape)
            sh("exec ", prog, f" /tmp/xin-script.{ext}")
        else:
            sh("exec ", prog, " ", Interpolation(script, "script"))
    if args is not None:
        text, shape = render(args, inputs, env, lists=lists)
        texts.append(" " + " ".join(text.split("\n")).strip())
        shapes.append(shape)
    return "".join(texts).rstrip("\n") + "\n", "\x01".join(shapes), None


def _fork_script(
    script: Template | Plain | Node | Output | Code,
    args: Template | None,
    builder: Builder,
    inputs: dict[str, Any],
    env: dict[str, str],
    lists: bool,
) -> tuple[str, str, dict[str, Any]]:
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
    args_text = ""
    if args is not None:
        text, shape = render(args, inputs, env, lists=lists)
        args_text = " ".join(text.split("\n")).strip()
        shapes.append(shape)
    fork = {
        "host": builder.host,
        "lang": builder.lang,
        "interpreter": interpreter,
        "prelude": [{k: v} for k, v in prelude],
        "body": {body[0]: body[1]},
        "args": args_text,
        "inputs": pre_inputs,
        "env": pre_env,
    }
    return _xin.fork_script(interpreter, prelude, body, args_text), "\x01".join(shapes), fork


def rerender(n: NodeDef, vals: dict[str, Any], stacks: list[Stack]) -> dict[str, Any]:
    """`set(script=…)` on a build: render the new script (in the node's language, D-63) in place
    of the declared one, whose inputs and environment go."""
    vals = dict(vals)
    if not isinstance(vals.get("script"), (Template, Plain, Node, Output, Code)):
        changed = "\n".join(where(st, "changed") for st in stacks)
        raise XinError(f"{n.id}: args= can only be set together with script=\n{n.declared()}\n{changed}")
    inputs = {k: v for k, v in vals.get("inputs", {}).items() if k not in n.derived}
    env = {k: v for k, v in vals.get("env", {}).items() if k not in n.derived}
    conv = {"script": vals["script"], "args": vals.pop("args", None)}
    if conv["args"] is None:
        del conv["args"]
    rendered = _script(conv, n.builder, inputs, env)
    assert rendered is not None
    vals["script"] = rendered[0]
    if rendered[2] is None:
        vals.pop("fork", None)
    else:
        vals["fork"] = rendered[2]
    for k, v in (("inputs", inputs), ("env", env)):
        if v:
            vals[k] = v
        else:
            vals.pop(k, None)
    return vals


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
    for k, v in fields.items():
        try:
            unawaited(v, f"{id}: {k}")
        except XinError as e:
            raise XinError(f"{e}\n{where(stack, 'declared')}") from None
    conv = convert_fields(fields, f"{id}: ")
    inputs: dict[str, Any] = dict(conv.get("inputs", {}))
    env: dict[str, str] = dict(conv.get("env", {}))
    group = None
    if builder is not None:
        # The interpreter's own tools come first on PATH.
        assert builder.program is not None
        conv["path"] = [builder.program.of, *conv.get("path", [])]
    rendered = _script(conv, builder, inputs, env)
    # What the script (not `inputs=`, `env=` or `path=`) brought in: a `set(script=…)` replaces it.
    derived = (set(inputs) - set(conv.get("inputs", {}))) | (set(env) - set(conv.get("env", {})))
    if rendered is not None:
        script, shape, fork = rendered
        conv["script"] = script
        if fork is not None:
            conv["fork"] = fork
        # The script text changes with plain values, so D-53's own automatic group would split
        # a parameterized job; the template's shape doesn't.
        # The id as declared, without the prefix: a library's jobs are alike under any prefix.
        rel = id.lstrip("/")
        parent = rel.rsplit("/", 1)[0] if "/" in rel else "t"
        h = hashlib.sha256((shape + "\x01" + ",".join(sorted(inputs))).encode()).hexdigest()[:12]
        group = f"{parent}/t-{h}"
    if "path" in conv:
        names: list[str] = []
        for i, p in enumerate(conv["path"]):
            if isinstance(p, str):
                names.append(p)
                continue
            r = _ref(p, f"{id}: path[{i}]")
            hit = [k for k, v in inputs.items() if v == r]
            if not hit:
                hit = [_name(r.split("/")[-1].split(":")[0])]
                inputs[hit[0]] = r
            names.append(hit[0])
        conv["path"] = names
        derived -= set(names)  # `path=` needs them whatever the script
    if inputs:
        conv["inputs"] = inputs
        if conv.get("list_env", True) is not False:
            check_list_env(id, inputs, stack)
    if env:
        conv["env"] = env
    if conv.get("list_env") is True:
        del conv["list_env"]  # the default: not written, so the graph doesn't change
    node = STATE.declare(id, kind, conv, stack, group=group)
    nd = STATE.nodes[node.id]
    nd.builder, nd.derived = builder, derived
    return node
