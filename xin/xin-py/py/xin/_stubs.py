"""Renders the stubs, `xin/__init__.pyi` and one for each public submodule: the public API with
its types and docstrings, for editors and type checkers (`.xin/py/xin/`). Generated from the loaded module, so it can't drift.

`**fields: Unpack[Fields]` (and `BuildFields`, `NetbuildFields`) is written out as keyword parameters: that reads better in a hover,
and checkers that don't handle `Unpack` (ty) still catch a misspelled field."""

from __future__ import annotations

import annotationlib
import ast
import inspect
import re
from annotationlib import Format
from collections.abc import Callable
from types import ModuleType
from typing import Any, TypeAliasType

import xin
from xin import _core

PUBLIC: tuple[ModuleType, ...] = (xin, xin.project, xin.types)
"""The public modules, `xin` first; each has an `__all__`."""

HEADER = '''\
import os
from collections.abc import Callable, Generator, Mapping, Sequence
from contextlib import AbstractContextManager
from string.templatelib import Template
from typing import Any, Literal, NoReturn
'''


VALUE_DOCS = {
    "tree": 'All nodes, by job id: `xin.tree["align/*"].set(cpus=4)`.',
    "exports": 'All exports, by name: `xin.export("default", xin.exports["qc"])`.',
}


SET_OLD = {
    "inputs": "dict[str, Any]",
    "path": "list[Any]",
    "env": "dict[str, str]",
    "outputs": "list[str]",
    "secrets": "list[str]",
}
"""What a function given to `set` gets, where it isn't the option's own type or `None` (`_core._as_given`)."""


def _quote(d: str, indent: str) -> str:
    if "\n" not in d:
        return f'{indent}"""{d}"""\n'
    first, rest = d.split("\n", 1)
    body = "\n".join((indent + ln) if ln else "" for ln in rest.split("\n"))
    return f'{indent}"""{first}\n{body}\n{indent}"""\n'


def _doc(obj: object, indent: str) -> str:
    d = inspect.getdoc(obj)
    return _quote(d, indent) if d else ""


def _attr_docs(cls: type) -> dict[str, str]:
    """Docstrings after annotated attributes (`x: int` then `\"\"\"…\"\"\"`): Python drops them."""
    out: dict[str, str] = {}
    body = ast.parse(inspect.getsource(cls)).body[0]
    assert isinstance(body, ast.ClassDef)
    for a, b in zip(body.body, body.body[1:], strict=False):
        if (
            isinstance(a, ast.AnnAssign)
            and isinstance(a.target, ast.Name)
            and isinstance(b, ast.Expr)
            and isinstance(b.value, ast.Constant)
            and isinstance(b.value.value, str)
        ):
            out[a.target.id] = inspect.cleandoc(b.value.value)
    return out


def job_options(fields: type) -> str:
    """The options a `**fields: Unpack[…]` stands for, as a list for the docstring: a hover then
    says what each does. From the groups they are declared in (`_core.RecipeFields`, …)."""
    out: list[str] = []
    groups: tuple[type, ...] = fields.__orig_bases__  # type: ignore[attr-defined]
    for group in groups:
        out.append(f"\n**{inspect.getdoc(group)}**\n")
        for name, d in _attr_docs(group).items():
            if fields is _core.UnderFields and name in _core.NOT_UNDER:
                continue
            out.append(f"- `{name}`: " + d.replace("\n", "\n  "))
    return "\n".join(out)


def _default(v: object) -> str:
    if v is None or isinstance(v, (bool, int, str)):
        return repr(v)
    return "..."


def _params(fn: Callable[..., Any], *, method: bool) -> tuple[list[str], str]:
    sig = inspect.signature(fn, annotation_format=Format.STRING)
    out: list[str] = []
    star = False
    for p in sig.parameters.values():
        ann = p.annotation if p.annotation is not inspect.Parameter.empty else None
        if p.kind is p.VAR_KEYWORD and ann is not None and ann.startswith("Unpack["):
            if not star:
                out.append("*")
                star = True
            fields = getattr(_core, ann.removeprefix("Unpack[").removesuffix("]"))
            for name, t in annotationlib.get_annotations(fields, format=Format.STRING).items():
                if fields is _core.UnderFields and name in _core.NOT_UNDER:
                    continue
                if fields in (_core.Fields, _core.UnderFields) and name not in _core.NOT_UNDER:  # or a function
                    t += f" | Callable[[{SET_OLD.get(name, f'{t} | None')}], {t}]"
                out.append(f"{name}: {t} | None = None")
            continue
        if p.kind is p.KEYWORD_ONLY and not star:
            out.append("*")
            star = True
        prefix = {p.VAR_POSITIONAL: "*", p.VAR_KEYWORD: "**"}.get(p.kind, "")
        if p.kind is p.VAR_POSITIONAL:
            star = True  # what follows is keyword-only already
        text = prefix + (p.name if ann is None else f"{p.name}: {ann}")
        if p.default is not inspect.Parameter.empty:
            text += f" = {_default(p.default)}"
        out.append(text)
    ret = sig.return_annotation
    if getattr(fn, "__wrapped__", None) is not None and ret == "Iterator[None]":
        ret = "AbstractContextManager[None]"  # a @contextmanager
    return out, "" if ret is inspect.Signature.empty else f" -> {ret}"


def _function(fn: Callable[..., Any], name: str, indent: str = "", method: bool = False) -> str:
    params, ret = _params(fn, method=method)
    kw = "async def" if inspect.iscoroutinefunction(fn) else "def"
    head = f"{indent}{kw} {name}({', '.join(params)}){ret}:"
    if len(head) > 100:  # one parameter per line
        inner = "".join(f"{indent}    {p},\n" for p in params)
        head = f"{indent}{kw} {name}(\n{inner}{indent}){ret}:"
    text = inspect.getdoc(fn) or ""
    for p in inspect.signature(fn, annotation_format=Format.STRING).parameters.values():
        if p.kind is p.VAR_KEYWORD and str(p.annotation).startswith("Unpack["):
            fields = getattr(_core, str(p.annotation).removeprefix("Unpack[").removesuffix("]"))
            text += "\n" + job_options(fields)
    doc = _quote(text, indent + "    ") if text else ""
    return f"{head}\n{doc}" if doc else f"{head} ...\n"


def _class(cls: type, name: str) -> str:
    out = []
    bases = "TypedDict, total=False" if cls is _core.Fields else ("Exception" if issubclass(cls, Exception) else "")
    params = "".join(f"[{', '.join(t.__name__ for t in cls.__type_params__)}]" if cls.__type_params__ else "")
    out.append(f"class {name}{params}({bases}):\n" if bases else f"class {name}{params}:\n")
    out.append(_doc(cls, "    "))
    anns = annotationlib.get_annotations(cls, format=Format.STRING)
    docs = _attr_docs(cls) if anns else {}
    for a, t in anns.items():
        out.append(f"    {a}: {t}\n")
        if a in docs:
            out.append(_quote(docs[a], "    "))
    for attr, val in cls.__dict__.items():
        if attr.startswith("_") and attr not in ("__getitem__", "__truediv__", "__await__"):
            continue
        if isinstance(val, property) and val.fget is not None:  # `node.version`
            out.append("    @property\n" + _function(val.fget, attr, "    ", method=True))
        elif isinstance(val, staticmethod):  # a module function forwarded on `Builder`
            out.append("    @staticmethod\n" + _function(val.__func__, attr, "    "))
        elif callable(val):
            out.append(_function(val, attr, "    ", method=True))
        elif attr not in anns and not inspect.isdatadescriptor(val):  # a module value: `tree`
            out.append(f"    {attr}: {type(val).__name__}\n")
    if len(out) == 2 and not anns and not out[1]:
        out.append("    ...\n")
    return "".join(out)


def _module(mod: ModuleType, home: dict[str, str]) -> str:
    """The stub of one public module. `home`: where each public name is defined."""
    aliases: list[str] = []
    classes: list[str] = []
    funcs: list[str] = []
    values: list[str] = []
    for name in sorted(mod.__all__, key=lambda n: (n[0].islower(), n)):
        obj = getattr(mod, name)
        if isinstance(obj, TypeAliasType):
            value = annotationlib.call_evaluate_function(obj.evaluate_value, Format.STRING)
            aliases.append(f"type {name} = {value}\n")
        elif isinstance(obj, type):
            classes.append(_class(obj, name))
        elif callable(obj):
            funcs.append(_function(obj, name))
        else:
            values.append(f"{name}: {type(obj).__name__}\n" + _quote(VALUE_DOCS.get(name, ""), "") * (name in VALUE_DOCS))
    body = "".join("\n" + "\n".join(group) for group in (aliases, classes, funcs, values) if group)
    # The types of the other modules, without `as`: a stub doesn't export such a name, so
    # `xin.project.Node` is as unknown to a checker as it should be.
    used = set(re.findall(r"\w+", body))
    imports = ""
    for other in PUBLIC:
        names = sorted(n for n, m in home.items() if m == other.__name__ and other is not mod and n in used and n[0].isupper())
        if names:
            imports += f"from {other.__name__} import {', '.join(names)}\n"
    if mod is xin:
        imports += "".join(f"from . import {n} as {n}\n" for n in (m.__name__.removeprefix("xin.") for m in PUBLIC[1:]))
    return "# Generated by xin from its own module; don't edit.\n" + _quote(inspect.getdoc(mod) or "", "") + HEADER + imports + body


def render() -> dict[str, str]:
    """The stubs, by module: `__init__` for `xin`, `project` for `xin.project`."""
    home = {name: m.__name__ for m in PUBLIC for name in m.__all__}
    return {m.__name__.removeprefix("xin").lstrip(".") or "__init__": _module(m, home) for m in PUBLIC}
