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


def _params(f: ast.Lambda | ast.FunctionDef | ast.AsyncFunctionDef) -> set[str]:
    a = f.args
    names = [x.arg for x in a.posonlyargs + a.args + a.kwonlyargs]
    names += [x.arg for x in (a.vararg, a.kwarg) if x]
    return set(names)


def _late_bound(funcs: list[ast.AST], loop_vars: set[str], out: list[tuple[int, str]]) -> None:
    for f in funcs:
        for fn in ast.walk(f):
            if not isinstance(fn, (ast.Lambda, ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            own = _params(fn)
            body = fn.body if isinstance(fn.body, list) else [fn.body]
            for stmt in body:
                for n in ast.walk(stmt):
                    if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Load) and n.id in loop_vars - own:
                        out.append(
                            (
                                n.lineno,
                                f"the function uses the loop variable {n.id!r}, which it sees as of when it "
                                f"is called, not when it was made: pass it as a parameter "
                                f"(`{n.id}={n.id}`)",
                            )
                        )


def loop_closures(tree: ast.AST) -> list[tuple[int, str]]:
    out: list[tuple[int, str]] = []
    for node in ast.walk(tree):
        if isinstance(node, (ast.For, ast.AsyncFor)):
            _late_bound(list(node.body), _targets(node.target), out)
        elif isinstance(node, (ast.ListComp, ast.SetComp, ast.GeneratorExp, ast.DictComp)):
            vars = set().union(*(_targets(g.target) for g in node.generators))
            elts: list[ast.AST] = [node.key, node.value] if isinstance(node, ast.DictComp) else [node.elt]
            _late_bound(elts, vars, out)
    return sorted(set(out))


def check(src: str, filename: str) -> list[str]:
    tree = ast.parse(src, filename)
    found = implicit_concatenation(src) + loop_closures(tree)
    return [f"{filename}:{line}: {msg}" for line, msg in sorted(found)]
