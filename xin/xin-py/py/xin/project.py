"""Settings of the whole project: its stores and servers, one pin for all flakes of a name, how
downloads are spaced, what the garbage collector keeps, what editors see.

They declare no job. They belong in the project's own `xinfile.py`: a library that calls them
decides for every project that uses it.
"""

from __future__ import annotations

import os
import re
from collections.abc import Sequence
from typing import Any, Literal

from ._core import STATE, Builder, Node, Output, Remote, Store, XinError, job_output, user_stack, where

__all__ = ["configure_fetch", "editor", "follow", "remote", "retention", "store"]


def store(
    name: str, path: str | None = None, *, id: str | None = None, default: bool = False, local: bool = False
) -> Store:
    """Another store of the project: for its results, and to put outputs in.

    ```python
    lab = xin.project.store("lab", "/data/shared/xin/lab", id="<store_id>")
    sh.build("align", script=t"…", store=lab)
    ```

    Builds, pinned fetches and ingests look there for what the project store doesn't have and use
    it instead of building, downloading or copying. The lookup order is the order of declaration.

    - `path`: absolute, or relative to the project root;
    - `id`: the store's id, as `xin store init` prints it (recommended): another store at `path` is
      then an error;
    - `default=True`: builds that name no store put their outputs here;
    - `local=True` (no `path`): the name stands for the project store. A library's jobs that put
      their outputs into `store="shared"` put them into this project's own store after
      `xin.project.store("shared", local=True)`.

    Declaring it again with the same values (e.g. in a library) is fine. Another `name` with the same
    path is that store too: two libraries' names for one lab store."""
    stack = user_stack()
    if local:
        if path is not None or id is not None or default:
            raise XinError(f"xin.project.store({name!r}, local=True): the project store: no path, id or default\n{where(stack, 'declared')}")
        s = STATE.declare_store(Store(name, "", None, False, stack, local=True))
        assert isinstance(s, Store)
        return s
    if path is None:
        raise XinError(f"xin.project.store({name!r}): give its path, or local=True for the project store\n{where(stack, 'declared')}")
    if path.startswith("~"):
        raise XinError(
            f"xin.project.store({name!r}, {path!r}): a path starting with ~ is taken literally, not as a home directory; "
            f"write the path out, or use os.path.expanduser({path!r})\n{where(stack, 'declared')}"
        )
    s = STATE.declare_store(Store(name, path, id, default, stack))
    assert isinstance(s, Store)
    return s


def remote(name: str, url: str, *, keys: Sequence[str], ssh: str | None = None) -> Remote:
    """A xin server (`xin serve`) to take signed results from, asked after the stores.

    ```python
    cache = xin.project.remote("cache", "https://xin.example.org", keys=["lab-server-1:Zl4o/57P…"])
    ```

    Results signed by one of `keys` (`<name>:<base64>`, as `xin key public` prints them) count as
    built, and are downloaded from `url` only where needed. `ssh` (`[user@]host:/absolute/store/path`)
    is where `xin push <name>` copies results to; `name` is the remote's name there."""
    if isinstance(keys, str):
        raise XinError(f"xin.project.remote({name!r}, …): keys= is a list of keys")
    s = STATE.declare_store(Remote(name, url, tuple(keys), ssh, user_stack()))
    assert isinstance(s, Remote)
    return s


def follow(name: str, url: str) -> None:
    """Make every flake named `name`, the libraries' too, use `url`.

    ```python
    xin.project.follow("nixpkgs", "github:NixOS/nixpkgs/<rev>")
    ```

    Like Nix flakes' `inputs.nixpkgs.follows`: one nixpkgs revision for all, so their packages are
    shared. A library may break on a revision it wasn't tested with: that's the project's choice.
    Applies to nodes declared before it too, but a node the program already read can't change:
    follow before the first read."""
    STATE.follow(name, url, user_stack())


def configure_fetch(host: str, *, concurrent: int = 1, delay: int | str | None = None) -> None:
    """How downloads from one server are spaced: how many at once, how long between them.

    ```python
    xin.project.configure_fetch("example.org", concurrent=2)
    ```

    For fetches from `host` (`"example.org"`, as in their URLs), and netbuilds that name it (`hosts=`).
    - `concurrent`: how many at once. Without it, one: servers that limit requests per client
      refuse a burst of them. All fetches together are limited to four at once, whatever the
      hosts allow.
    - `delay`: quiet between them, in seconds or as `"2s"`, `"1m"`: each starts this long after
      the last one to the server started and after the last one ended. For a server that still
      refuses one download right after another. Default none.

    A host is matched exactly (`files.example.org` is another one); a fetch with mirrors counts
    against each of their hosts."""
    what = f"xin.project.configure_fetch({host!r}, concurrent={concurrent!r}, delay={delay!r})"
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


def retention(
    *, days: int | None = 30, last: int | None = None, last_per_target: int | None = None, prune_pins: bool = True
) -> None:
    """Which builds the garbage collector keeps the results of.

    ```python
    xin.project.retention(days=None, last=10)  # the last ten builds
    ```

    `xin store gc --trim` keeps the results, and `--prune` the snapshots at all, of HEAD and
    bookmarks always, and of every snapshot one of these rules keeps:
    - `days`: today's builds, those of the last earlier day with changes, and the first and the
      median build of this many earlier days with changes; `None`: none of these;
    - `last`: the latest builds;
    - `last_per_target`: the latest builds of each set of targets (`xin build qc`, `xin build`).

    `prune_pins=False`: `xin store gc --prune` leaves `xin.lock` alone. Once per program; without
    it, `days=30` alone."""
    for name, v, least in (("days", days, 0), ("last", last, 1), ("last_per_target", last_per_target, 1)):
        if v is not None and (not isinstance(v, int) or isinstance(v, bool) or v < least):
            raise XinError(f"xin.project.retention({name}={v!r}): expected a whole number of at least {least}, or None")
    if not isinstance(prune_pins, bool):
        raise XinError(f"xin.project.retention(prune_pins={prune_pins!r}): expected True or False")
    policy: dict[str, Any] = {"days": days, "prune_pins": prune_pins}
    if last is not None:
        policy["last"] = last
    if last_per_target is not None:
        policy["last_per_target"] = last_per_target
    STATE.declare_retention(policy, user_stack())


def editor(node: Node | Output | Builder, *, root: str, language: Literal["python"] = "python") -> None:
    """Let editors see a node's Python packages in the files of a directory.

    ```python
    env = await UV2Nix(nixpkgs, hash_seed=0).env("2025-10-30", ["pandas"])
    xin.project.editor(env, root="scripts")  # `import pandas` completes in scripts/
    ```

    `root` is a directory of the project. `node` is the node with the Python; a builder stands for the
    node its interpreter is in: `xin.project.editor(python, root="scripts")` for
    `python = sh.builder(env, "bin/python3")`.

    After the program, the node is built (in a build of its own, into
    `.xin/views/xin-editor/`), and `pyproject.toml` gets a pyright `executionEnvironments`
    entry for `root`: the output's `lib/python3.X/site-packages` (or the output itself, if it
    has none) as `extraPaths`, and `pythonVersion`. pyright and basedpyright then complete
    `import pandas` in `scripts/`. Entries xin wrote for roots no longer declared are removed;
    the user's own stay. `language` is "python", the only one so far.
    """
    stack = user_stack()
    if language != "python":  # pyright: ignore[reportUnnecessaryComparison]
        raise XinError(f"xin.project.editor: language {language!r} isn't supported yet, only \"python\"\n{where(stack, 'declared')}")
    if isinstance(node, Builder):
        if node.program is None:
            raise XinError(
                f"xin.project.editor: this builder runs the base's /bin/sh, not an interpreter from a node: "
                f"pass the node with the Python, or a builder made from it (`env.builder(\"bin/python3\")`)\n{where(stack, 'declared')}"
            )
        node = node.program.of
    job, out = job_output(node)
    if not isinstance(root, str) or not root:  # pyright: ignore[reportUnnecessaryIsInstance]
        raise XinError(f"xin.project.editor: root is a directory of the project, e.g. \"scripts\", not {root!r}\n{where(stack, 'declared')}")
    norm = os.path.normpath(root).rstrip("/")
    if os.path.isabs(norm) or norm == "." or norm == ".." or norm.startswith("../") or norm.startswith(".xin"):
        raise XinError(
            f"xin.project.editor: root {root!r} is not a directory below the project (relative to it, like \"scripts\")\n{where(stack, 'declared')}"
        )
    old = STATE.editors.get(norm)
    if old is not None and old[:2] != (job, out):
        what = old[0] if old[1] == "out" else f"{old[0]}:{old[1]}"
        raise XinError(f"xin.project.editor: {norm!r} already sees {what}\n{where(old[2], 'first')}\n{where(stack, 'again')}")
    STATE.editors[norm] = (job, out, stack)
