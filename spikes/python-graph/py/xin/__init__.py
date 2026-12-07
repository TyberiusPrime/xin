"""xin's graph library (D-59 spike).

Declare nodes into the job-id tree, mutate them, and the tree is resolved into `xin.json`
when the program ends. Scripts are t-strings: `{node}` declares an input and inserts
`$in_<name>`, `{value}` inserts text, `{value:env}` passes it through the environment.
"""

from __future__ import annotations

import json
import os
from collections.abc import Mapping, Sequence
from string.templatelib import Template
from typing import TYPE_CHECKING, Literal

if TYPE_CHECKING:
    import asyncio

import _xin

from . import _core
from ._core import (
    STATE,
    Code,
    Fields,
    InputValue,
    Node,
    Output,
    Ref,
    XinError,
    mount,
    node,
    tree,
    user_stack,
    where,
)
from ._io import lines, ls, read_csv, read_json, read_text, read_toml, read_tsv

__all__ = [
    "Code",
    "Fields",
    "InputValue",
    "Node",
    "Output",
    "Ref",
    "XinError",
    "build",
    "defaults",
    "fetch",
    "ingest",
    "lines",
    "ls",
    "mount",
    "nix",
    "node",
    "read",
    "read_csv",
    "read_json",
    "read_text",
    "read_toml",
    "read_tsv",
    "tree",
    "use",
]


def nix(id: str, *, flake: str, attr: str | None = None, expr: str | None = None) -> Node:
    """Tools from Nix (D-35)."""
    return STATE.declare(id, "nix", {"flake": flake, "attr": attr, "expr": expr}, user_stack())


def ingest(id: str, path: str) -> Node:
    """Local data, relative to the project root (D-18)."""
    return STATE.declare(id, "ingest", {"path": path}, user_stack())


def fetch(
    id: str,
    *,
    url: str | None = None,
    git: str | None = None,
    sha256: str | None = None,
    unpack: Literal["none", "tar"] | None = None,
    strip: int | None = None,
    rev: str | None = None,
    submodules: bool | None = None,
) -> Node:
    """A download (D-39)."""
    f = {"url": url, "git": git, "sha256": sha256, "unpack": unpack, "strip": strip, "rev": rev, "submodules": submodules}
    return STATE.declare(id, "fetch", f, user_stack())


def build(
    id: str,
    *,
    script: Template | None = None,
    argv: Sequence[str] | None = None,
    inputs: Mapping[str, InputValue] | None = None,
    outputs: Sequence[str] | None = None,
    path: Sequence[str | Node | Output] | None = None,
    env: Mapping[str, str] | None = None,
    base: Ref | None = None,
    salt: str | None = None,
    cpus: int | Literal["all", "exclusive"] | None = None,
    memory: int | str | None = None,
    pids: int | None = None,
    walltime: int | str | None = None,
    store: str | None = None,
    group: str | None = None,
    trace: bool | None = None,
) -> Node:
    """A computation in the sandbox. `script` is a t-string; see the module docstring."""
    fields = {k: v for k, v in locals().items() if k != "id" and v is not None}
    return _core.build_node(id, fields, user_stack())


def defaults(*, base: Ref) -> None:
    """The base environment of build nodes that don't name one (D-16)."""
    if STATE.frozen:
        raise XinError("defaults can't change after a node was read (rule 3)")
    STATE.base = _core._ref(base)  # pyright: ignore[reportPrivateUsage]
    STATE.base_stack = user_stack()


def _target(target: Node | Output) -> tuple[str, str]:
    if isinstance(target, Node):
        return target.id, "out"
    if isinstance(target, Output):  # pyright: ignore[reportUnnecessaryIsInstance]
        return target.id, target.name
    raise XinError(f"expected a node or an output, not {target!r}")


# ---------------------------------------------------------------- data IFD


async def read(target: Node | Output, path: str) -> str:
    """The text of a file in a node's output. Builds it if needed; only this task waits.
    Reading freezes the node and everything it depends on (rule 3)."""
    stack = user_stack()
    job, out = _target(target)
    STATE.freeze(job, stack)
    import asyncio

    loop = asyncio.get_running_loop()
    fut: asyncio.Future[str] = loop.create_future()
    STATE.pending.append((job, out, path, fut))
    if not STATE.flush_scheduled:
        STATE.flush_scheduled = True
        loop.call_soon(_check, loop)
    try:
        return await fut
    except XinError as e:
        raise XinError(f"{e}\n{where(stack, 'read')}") from None


def _check(loop: asyncio.AbstractEventLoop) -> None:
    # Flush only once nothing else can run: every task waits for a read (one IFD round
    # answers all of them). `_ready` is private: fine for the spike.
    if loop._ready:  # type: ignore[attr-defined]  # pyright: ignore
        loop.call_soon(_check, loop)
        return
    STATE.flush_scheduled = False
    reqs, STATE.pending = STATE.pending, []
    jobs = sorted({j for j, _, _, _ in reqs})
    msg = {
        "t": "read",
        "graph": STATE.graph(jobs),
        "reqs": [{"job": j, "output": o, "path": p} for j, o, p, _ in reqs],
    }
    answers = json.loads(_xin.request(json.dumps(msg)))["answers"]
    for (_, _, _, fut), a in zip(reqs, answers, strict=True):
        if "ok" in a:
            fut.set_result(a["ok"])
        else:
            fut.set_exception(XinError(a["err"]))


# ---------------------------------------------------------------- code


def use(source: str | Node | Output, *, name: str | None = None) -> Code:
    """Make Python code importable: a project file or package directory, or a node's output.
    Follow it with an ordinary `import <name>`. A node is built first (this stops the world)."""
    stack = user_stack()
    if isinstance(source, str):
        loc = os.path.normpath(os.path.join(_core.PROJECT, source))
        if not os.path.exists(loc):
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
        nm = name or job.rsplit("/", 1)[-1].replace("-", "_").replace(".", "_")
        if os.path.isdir(loc) and not os.path.exists(os.path.join(loc, "__init__.py")):
            if os.path.exists(os.path.join(loc, f"{nm}.py")):
                loc = os.path.join(loc, f"{nm}.py")
            else:
                raise XinError(f"xin.use: {job}:{out} has neither __init__.py nor {nm}.py\n{where(stack, 'used')}")
        code = Code(nm, Output(job, out))
    if not nm.isidentifier():
        raise XinError(f"xin.use: {nm!r} is not a module name; pass name=\n{where(stack, 'used')}")
    old = STATE.modules.get(nm)
    if old is not None and old != loc:
        raise XinError(f"xin.use: the name {nm!r} is already used for {old}\n{where(stack, 'used')}")
    STATE.modules[nm] = loc
    return code
