"""The stubs editors get (`xin._stubs`): they parse, and say what the modules have."""
import ast
import builtins
import inspect
from annotationlib import Format
from typing import TypeAliasType

import xin
from xin import _core, _stubs

xin.literal("text", "x", export=True)
wrong = []


def signature(f):
    """A stub's parameters: name → (kind, is it annotated, has it a default)."""
    a, out = f.args, {}
    pos = [*a.posonlyargs, *a.args]
    for i, p in enumerate(pos):
        out[p.arg] = ("pos", p.annotation is not None, i >= len(pos) - len(a.defaults))
    if a.vararg:
        out[a.vararg.arg] = ("*", True, False)
    for p, d in zip(a.kwonlyargs, a.kw_defaults, strict=True):
        out[p.arg] = ("kw", p.annotation is not None, d is not None)
    if a.kwarg:
        out[a.kwarg.arg] = ("**", True, False)
    return out


def expected(f):
    out = {}
    kinds = ["pos", "pos", "*", "kw", "**"]
    for p in inspect.signature(f, annotation_format=Format.STRING).parameters.values():
        ann = str(p.annotation)
        if p.kind is p.VAR_KEYWORD and ann.startswith("Unpack["):
            fields = getattr(_core, ann[len("Unpack[") : -1])
            skip = _core.NOT_UNDER if fields is _core.UnderFields else ()
            out |= {k: ("kw", True, True) for k in [*fields.__required_keys__, *fields.__optional_keys__] if k not in skip}
        else:
            var = p.kind in (p.VAR_KEYWORD, p.VAR_POSITIONAL)
            out[p.name] = (kinds[p.kind], var or p.annotation is not p.empty, p.default is not p.empty)
    return out


def function(at, stub, f):
    if signature(stub) != expected(f):
        wrong.append(f"{at}: {signature(stub)} is not {expected(f)}")
    ret = inspect.signature(f, annotation_format=Format.STRING).return_annotation
    ret = {"Iterator[None]": "AbstractContextManager[None]", inspect.Signature.empty: ""}.get(ret, ret)
    if (ast.unparse(stub.returns) if stub.returns else "") != (ast.unparse(ast.parse(ret)) if ret else ""):
        wrong.append(f"{at}: returns {ast.unparse(stub.returns) if stub.returns else None}, not {ret}")
    if isinstance(stub, ast.AsyncFunctionDef) != inspect.iscoroutinefunction(f):
        wrong.append(f"{at}: async or not")
    params = inspect.signature(f, annotation_format=Format.STRING).parameters
    a = stub.args
    defaults = dict(zip([p.arg for p in [*a.posonlyargs, *a.args]][::-1], a.defaults[::-1], strict=False))
    defaults |= dict(zip([p.arg for p in a.kwonlyargs], a.kw_defaults, strict=True))
    for p in params.values():
        if p.default is not p.empty:
            plain = p.default is None or isinstance(p.default, (bool, int, str))
            if ast.literal_eval(defaults[p.name]) != (p.default if plain else ...):
                wrong.append(f"{at}: the default of {p.name}")
    doc, want = ast.get_docstring(stub) or "", inspect.getdoc(f) or ""
    fields = [p for p in expected(f) if p not in inspect.signature(f).parameters]
    if not (doc.startswith(want.strip()) if fields else doc == want.strip()):
        wrong.append(f"{at}: its docstring differs")
    wrong.extend(f"{at}: `{o}` isn't described" for o in fields if f"\n- `{o}`: " not in doc)


def names(tree):
    """The names used in annotations, bases and aliases, but for a definition's own type parameters."""
    params = {p.name for n in ast.walk(tree) for p in getattr(n, "type_params", [])}
    return {n.id for n in ast.walk(tree) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Load)} - params


stubs = _stubs.render()
assert sorted(stubs) == ["__init__", "project", "types"]
for mod, key in [(xin, "__init__"), (xin.project, "project"), (xin.types, "types")]:
    tree = ast.parse(stubs[key])
    if ast.get_docstring(tree) != inspect.getdoc(mod).strip():
        wrong.append(f"{key}: its docstring differs")
    defined, imported = {}, set()
    for s in tree.body:
        match s:
            case ast.ImportFrom() | ast.Import():
                imported |= {a.asname or a.name for a in s.names}
            case ast.TypeAlias():
                defined[s.name.id] = s
            case ast.AnnAssign():
                defined[s.target.id] = s
            case ast.FunctionDef() | ast.AsyncFunctionDef() | ast.ClassDef():
                defined[s.name] = s
    if set(defined) != set(mod.__all__):
        wrong.append(f"{key}: not both in the stub and in __all__: {set(defined) ^ set(mod.__all__)}")
    if unknown := names(tree) - set(defined) - imported - set(dir(builtins)):
        wrong.append(f"{key}: not defined there: {sorted(unknown)}")
    for name, s in defined.items():
        obj, at = getattr(mod, name), f"{key}.{name}"
        if isinstance(obj, TypeAliasType):
            assert isinstance(s, ast.TypeAlias), at
        elif isinstance(obj, type):
            assert isinstance(s, ast.ClassDef), at
            if (ast.get_docstring(s) or "") != (inspect.getdoc(obj) or "").strip():
                wrong.append(f"{at}: its docstring differs")
            methods = {f.name: f for f in s.body if isinstance(f, (ast.FunctionDef, ast.AsyncFunctionDef))}
            values = {a.target.id for a in s.body if isinstance(a, ast.AnnAssign)}
            if issubclass(obj, Exception) != ("Exception" in [ast.unparse(b) for b in s.bases]):
                wrong.append(f"{at}: its bases")
            if missing := set(obj.__annotations__) - values:
                wrong.append(f"{at}: without {missing}")
            for attr, val in obj.__dict__.items():
                if attr.startswith("_") or inspect.ismemberdescriptor(val) and attr not in values:
                    continue  # a slot without a type isn't for users
                kind = {staticmethod: "staticmethod", property: "property"}.get(type(val))
                if attr in methods:
                    decorators = [d.id for d in methods[attr].decorator_list]
                    if decorators != ([kind] if kind else []):
                        wrong.append(f"{at}.{attr}: decorators {decorators}")
                    function(f"{at}.{attr}", methods[attr], getattr(val, "__func__", None) or getattr(val, "fget", None) or val)
                elif attr not in values:
                    wrong.append(f"{at}.{attr} is missing")
        elif callable(obj):
            function(at, s, obj)
        else:
            assert isinstance(s, ast.AnnAssign) and s.annotation.id == type(obj).__name__, at
assert not wrong, "\n".join(["the stubs are wrong:", *wrong])
assert max(map(len, stubs["__init__"].splitlines())) < 200
assert "\n    ...\n" not in stubs["__init__"].replace(":\n    ...\n", "")
assert all(not ln.endswith(" ") for text in stubs.values() for ln in text.splitlines())
E = _stubs._quote
assert E("one", "  ") == '  """one"""\n' and E("one\n\ntwo", "  ") == '  """one\n\n  two\n  """\n'
