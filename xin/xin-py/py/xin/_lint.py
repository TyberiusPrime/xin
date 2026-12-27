"""Checks the loader runs on every user module before it runs (D-59): ppg2's two traps."""

from __future__ import annotations

import ast
import io
import tokenize

STRING_START = {tokenize.STRING, tokenize.FSTRING_START, tokenize.TSTRING_START}
STRING_END = {tokenize.STRING, tokenize.FSTRING_END, tokenize.TSTRING_END}
SKIP = {tokenize.NL, tokenize.COMMENT}


def implicit_concatenation(src: str) -> list[tuple[int, str]]:
    """`"a" "b"`: two string literals next to each other, usually a missing comma."""
    out: list[tuple[int, str]] = []
    depth = 0
    prev_end = False
    for tok in tokenize.generate_tokens(io.StringIO(src).readline):
        if tok.type in SKIP:
            continue
        starts = tok.type in STRING_START
        if depth == 0 and starts and prev_end:
            out.append((tok.start[0], "two string literals next to each other: a missing comma? (write `+`)"))
        if tok.type in (tokenize.FSTRING_START, tokenize.TSTRING_START):
            depth += 1
        elif tok.type in (tokenize.FSTRING_END, tokenize.TSTRING_END):
            depth -= 1
        prev_end = depth == 0 and tok.type in STRING_END
    return out


def _targets(t: ast.AST) -> set[str]:
    return {n.id for n in ast.walk(t) if isinstance(n, ast.Name)}


type _Func = ast.Lambda | ast.FunctionDef | ast.AsyncFunctionDef
_FUNCS = (ast.Lambda, ast.FunctionDef, ast.AsyncFunctionDef)
_COMPS = (ast.ListComp, ast.SetComp, ast.GeneratorExp, ast.DictComp)


def _params(f: _Func) -> set[str]:
    a = f.args
    names = [x.arg for x in a.posonlyargs + a.args + a.kwonlyargs]
    names += [x.arg for x in (a.vararg, a.kwarg) if x]
    return set(names)


def _assigned(scope: ast.AST, body: list[ast.AST]) -> tuple[set[str], set[str]]:
    """The names `body` makes local to its function or class `scope`, and those it declares
    `global`."""
    local = {p.name for p in getattr(scope, "type_params", [])}
    global_: set[str] = set()
    outer: set[str] = set()

    def visit(n: ast.AST, comp: bool) -> None:
        match n:
            case ast.Name(ctx=ast.Store() | ast.Del()) if not comp:
                local.add(n.id)
            case ast.NamedExpr():  # in a comprehension it is the function's, too
                local.add(n.target.id)
            case ast.Global():
                global_.update(n.names)
            case ast.Nonlocal():
                outer.update(n.names)
            case ast.alias():
                local.add(n.asname or n.name.split(".")[0])
            case ast.ExceptHandler(name=str(name)) | ast.MatchAs(name=str(name)) | ast.MatchStar(name=str(name)):
                local.add(name)
            case ast.MatchMapping(rest=str(name)):
                local.add(name)
            case ast.FunctionDef() | ast.AsyncFunctionDef() | ast.ClassDef():
                local.add(n.name)
                return
            case ast.Lambda():
                return
            case _:
                pass
        for c in ast.iter_child_nodes(n):
            visit(c, comp or isinstance(n, _COMPS))

    for stmt in body:
        visit(stmt, False)
    return local - global_ - outer, global_


def _late_bound(nodes: list[ast.AST], loop_vars: set[str], out: list[tuple[int, str]]) -> None:
    """The uses of `loop_vars` in functions made in `nodes`, unless the name is another variable
    there: a parameter or local of the function, or of one around it."""

    def visit(n: ast.AST, bound: set[str], in_class: set[str], late: bool) -> None:
        if isinstance(n, ast.Name):
            if late and isinstance(n.ctx, ast.Load) and n.id in loop_vars - bound - in_class:
                out.append(
                    (
                        n.lineno,
                        f"the function uses the loop variable {n.id!r}, which it sees as of when it "
                        f"is called, not when it was made: pass it as a parameter "
                        f"(`{n.id}={n.id}`)",
                    )
                )
            return
        inner: list[ast.AST] = []
        if isinstance(n, (*_FUNCS, ast.ClassDef)):
            inner = list(n.body) if isinstance(n.body, list) else [n.body]
            own, global_ = _assigned(n, inner)
            if isinstance(n, ast.ClassDef):
                # A class's names are not those of the functions in it.
                for c in inner:
                    visit(c, bound - global_, own, late)
            else:
                for c in inner:
                    visit(c, (bound - global_) | own | _params(n), set(), True)
        elif isinstance(n, _COMPS):
            # The first iterable is evaluated outside.
            inner = [n.generators[0].iter]
            visit(inner[0], bound, in_class, late)
            bound = bound.union(*(_targets(g.target) for g in n.generators))
            for g in n.generators:
                inner.append(g)
                for c in ast.iter_child_nodes(g):
                    if c is not inner[0]:
                        visit(c, bound, set(), late)
        # The rest: a function's defaults and decorators are evaluated where it is made.
        for c in ast.iter_child_nodes(n):
            if not any(c is x for x in inner):
                visit(c, bound, in_class, late)

    for n in nodes:
        visit(n, set(), set(), False)


def loop_closures(tree: ast.AST) -> list[tuple[int, str]]:
    out: list[tuple[int, str]] = []
    for node in ast.walk(tree):
        if isinstance(node, (ast.For, ast.AsyncFor)):
            _late_bound(list(node.body), _targets(node.target), out)
        elif isinstance(node, _COMPS):
            vars = set().union(*(_targets(g.target) for g in node.generators))
            elts: list[ast.AST] = [node.key, node.value] if isinstance(node, ast.DictComp) else [node.elt]
            _late_bound(elts, vars, out)
    return sorted(set(out))


def check(src: str, filename: str) -> list[str]:
    tree = ast.parse(src, filename)
    found = implicit_concatenation(src) + loop_closures(tree)
    return [f"{filename}:{line}: {msg}" for line, msg in sorted(found)]
