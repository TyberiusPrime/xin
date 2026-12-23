"""Nix in the graph program (D-35, D-64, D-89): named flakes and their package sets, which
declare `nix` nodes, Python values as Nix code, and a nix node's version. The nodes themselves
are resolved by xin (`xin_sandbox::nix`)."""

from __future__ import annotations

import os
import re
from collections.abc import Mapping, Sequence
from string.templatelib import Template
from typing import Any, NoReturn

from ._core import (
    _XIN_VALUES,
    STATE,
    Export,
    Node,
    Output,
    Read,
    Stack,
    XinError,
    convert_fields,
    export_as,
    start_read,
    unawaited,
    user_stack,
    where,
)

type NixValue = None | bool | int | float | str | Template | Sequence[NixValue] | Mapping[str, NixValue]
"""What a Nix expression's t-string takes as a value: data, or Nix code as a t-string."""


class Flake:
    """A named flake, from `xin.flake`: its packages with `Flake.pkg`, `Flake.expr` and `Flake.with_`.

    Or as `xin.nix(…, flake=)`. The project's `xin.project.follow` replaces `url` for every flake of that
    name."""

    __slots__ = ("name", "override_inputs", "stack", "url")
    name: str
    """The name `xin.project.follow` matches."""
    url: str
    """The pin of whoever declared it (a library's own, unless the project follows)."""
    override_inputs: tuple[tuple[str, str | Flake], ...]
    """The flake's own inputs replaced, by input path, sorted."""

    def __init__(
        self, name: str, url: str, stack: Stack, override_inputs: tuple[tuple[str, str | Flake], ...] = ()
    ) -> None:
        self.name, self.url, self.stack, self.override_inputs = name, url, stack, override_inputs

    def __eq__(self, other: object) -> bool:
        return isinstance(other, Flake) and (other.name, other.url, other.override_inputs) == (
            self.name,
            self.url,
            self.override_inputs,
        )

    def __hash__(self) -> int:
        return hash((self.name, self.url, self.override_inputs))

    def __repr__(self) -> str:
        if not self.override_inputs:
            return f"flake({self.name!r}, {self.url!r})"
        return f"flake({self.name!r}, {self.url!r}, override_inputs={dict(self.override_inputs)!r})"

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
        `xin.project.follow` as the flake's packages do. The same as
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
    """A flake's package set, configured (nixpkgs' `config`, overlays): from `Flake.with_`.

    ```python
    unfree = nixpkgs.with_(under="/unfree", allow_unfree=True)
    unfree.pkg("ipmiview")          # /unfree/ipmiview
    ```

    Declares nix nodes with `pkg` and `expr`, as the flake does.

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
          `xin.project.follow` still matches the flake's name;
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
        """A node from `expr`, a Nix function of the package set (with `f`, the flake, and `inputs` in scope, as in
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


def parse_drv_name(name: str) -> tuple[str, str]:
    """Nix's `builtins.parseDrvName`: the version starts after the first `-` that isn't followed
    by a letter. `("python3", "3.13.11")`; no version: `(name, "")`."""
    for i, c in enumerate(name[:-1]):
        if c == "-" and not name[i + 1].isalpha():
            return name[:i], name[i + 1 :]
    return name, ""


def nix_version(node: Node, stack: Stack) -> Read[str]:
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
