"""The mutants of the `xin` package's Python (xin/xin-py/py/xin): for tools/mutants_py.sh.

    mutants_py.py list <old results or ""> <results> <limit or 0> <files…>   → JSON
    mutants_py.py run <mutants.json> <results> <xin binary> <i>/<n>

A mutant is one span of the source replaced. Not mutated: annotations, docstrings, messages
(f-strings, what is raised) and `if TYPE_CHECKING`. `run` tests shard i of n in the current
directory, a workspace built by mutants_py.sh, and appends a line per mutant to the results:
outcome, seconds, `file:line`, change, and the test that noticed, separated by tabs."""

import ast
import json
import marshal
import os
import re
import subprocess
import sys
import time

OPS = {
    ast.Eq: "!=", ast.NotEq: "==", ast.Lt: "<=", ast.LtE: "<", ast.Gt: ">=", ast.GtE: ">",
    ast.Is: "is not", ast.IsNot: "is", ast.In: "not in", ast.NotIn: "in",
}  # fmt: skip


class Mutator:
    def __init__(self, file):
        self.file = file
        with open(file, "rb") as f:
            self.src = f.read()
        self.starts = [0]
        for line in self.src.split(b"\n"):
            self.starts.append(self.starts[-1] + len(line) + 1)
        self.out = []

    def start(self, n):
        return self.starts[n.lineno - 1] + n.col_offset

    def end(self, n):
        return self.starts[n.end_lineno - 1] + n.end_col_offset

    def add(self, n, new, kind, start=None, end=None):
        """Replace `n`, or from `start` to `end`, by `new`."""
        a = self.start(n) if start is None else start
        e = self.end(n) if end is None else end
        old = self.src[a:e].decode()
        what = f"{kind}: {old[:90]!r} -> {new[:60]!r}"
        if kind == "bool":
            what += f" before {self.src[e : e + 50].decode(errors='replace')!r}"
        line = self.src.count(b"\n", 0, a) + 1
        self.out.append({"file": self.file, "line": line, "start": a, "end": e, "new": new, "what": what})

    def swap(self, left, right, old, new, kind):
        """The operator between two operands."""
        a, e = self.end(left), self.start(right)
        gap = self.src[a:e].decode()
        if re.sub(r"[()]", " ", gap).split() == old.split():  # `(a or b) and c`
            self.add(left, gap.replace(old, new), kind, a, e)

    def condition(self, test):
        if not isinstance(test, ast.Constant):
            self.add(test, "True", "cond")
            self.add(test, "False", "cond")

    def visit(self, n, in_function=False):
        match n:
            case ast.JoinedStr() | ast.TemplateStr() | ast.TypeAlias():
                return
            case ast.If(test=ast.Name(id="TYPE_CHECKING")):
                return
            case ast.Raise():
                self.add(n, "pass", "raise")
                return
            case ast.If() | ast.While() | ast.IfExp():
                self.condition(n.test)
            case ast.comprehension():
                for test in n.ifs:
                    self.condition(test)
            case ast.Compare(ops=[op]):
                old = {"IsNot": "is not", "NotIn": "not in", "Is": "is", "In": "in"}.get(type(op).__name__)
                old = old or {ast.Eq: "==", ast.NotEq: "!=", ast.Lt: "<", ast.LtE: "<=", ast.Gt: ">", ast.GtE: ">="}[type(op)]
                self.swap(n.left, n.comparators[0], old, OPS[type(op)], "op")
            case ast.BoolOp():
                old, new = ("and", "or") if isinstance(n.op, ast.And) else ("or", "and")
                for left, right in zip(n.values, n.values[1:]):
                    self.swap(left, right, old, new, "bool")
            case ast.UnaryOp(op=ast.Not()):
                self.add(n, "", "not", end=self.start(n.operand))
            case ast.BinOp(op=ast.Add() | ast.Sub()):
                text = isinstance(n.left, (ast.JoinedStr, ast.Constant)) or isinstance(n.right, ast.JoinedStr)
                if not text:
                    old, new = ("+", "-") if isinstance(n.op, ast.Add) else ("-", "+")
                    self.swap(n.left, n.right, old, new, "arith")
            case ast.Constant() if type(n.value) is int:
                self.add(n, str(n.value + 1), "int")
            case ast.Return(value=ast.expr() as v) if not (isinstance(v, ast.Constant) and v.value is None):
                self.add(n, "return None", "return")
            case ast.Expr(value=ast.Constant()):
                return
            case ast.Expr(value=ast.Call()) | ast.Continue() | ast.Break():
                self.add(n, "pass", "drop")
            case ast.Assign() | ast.AugAssign() if in_function:
                target = n.targets[0] if isinstance(n, ast.Assign) else n.target
                if not isinstance(target, (ast.Name, ast.Tuple)):
                    self.add(n, "pass", "drop")
            case ast.arguments():
                for d in [*n.defaults, *n.kw_defaults]:
                    if isinstance(d, ast.Constant) and isinstance(d.value, bool):
                        self.add(d, str(not d.value), "default")
                    elif d is not None and not isinstance(d, ast.Constant):
                        self.visit(d, in_function)
                return
            case ast.AnnAssign():
                if n.value:
                    self.visit(n.value, in_function)
                return
        inner = in_function or isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda))
        for name, value in ast.iter_fields(n):
            if name not in ("returns", "decorator_list", "type_params"):
                for child in value if isinstance(value, list) else [value]:
                    if isinstance(child, ast.AST):
                        self.visit(child, inner)

    def mutants(self):
        self.visit(ast.parse(self.src))
        seen = {self.src}
        for m in self.out:
            new = mutated(self.src, m)
            if new in seen:
                continue
            seen.add(new)
            try:
                compile(new, self.file, "exec")
            except SyntaxError:
                continue
            yield m


def mutated(src, m):
    return src[: m["start"]] + m["new"].encode() + src[m["end"] :]


def list_mutants(old, results, limit, files):
    """The mutants of `files` as JSON. With `old`, earlier results: only what they don't have as
    caught; the caught ones are copied to `results`, so that those are complete again."""
    found = [m for f in files for m in Mutator(f).mutants()]
    if old:
        # Known by file and change: lines may have moved since.
        outcomes, lines = {}, []
        with open(old) as f:
            for line in f:
                outcome, _, at, what, _ = line.rstrip("\n").split("\t")
                key = (at.rsplit(":", 1)[0], what)
                outcomes.setdefault(key, set()).add(outcome)
                lines.append((key, line))
        keys = [(os.path.basename(m["file"]), m["what"]) for m in found]
        names, here = {os.path.basename(f) for f in files}, set(keys)
        with open(results, "a") as f:
            for key, line in lines:
                if key[0] not in names or (key in here and outcomes[key] == {"caught"}):
                    f.write(line)
        found = [m for m, key in zip(found, keys) if outcomes.get(key) != {"caught"}]
    if limit:
        found = found[:: max(1, len(found) // limit)]
    json.dump(found, sys.stdout)


def run(mutants, results, xin, shard):
    i, n = map(int, shard.split("/"))
    with open(mutants) as f:
        todo = json.load(f)[i::n]
    size = os.path.getsize(xin)

    def put(module=None, src=b""):
        """Make `src` the source of `module` in the binary: appended, where the patched
        `lib_code` (mutants_py.sh) finds it. None: as built."""
        data = b""
        if module:
            code = marshal.dumps(compile(src, f"<xin>/xin/{module}.py", "exec", dont_inherit=True))
            name = "xin" if module == "__init__" else f"xin.{module}"
            data = name.encode() + b"\0" + len(src).to_bytes(4, "little") + src + code
            data += len(data).to_bytes(4, "little") + b"XINMUT01"
        for attempt in range(50):
            try:
                with open(xin, "r+b") as f:
                    f.truncate(size)
                    f.seek(size)
                    f.write(data)
                return
            except OSError as e:  # ETXTBSY: the last test's processes are just ending
                if e.errno != 26 or attempt == 49:
                    raise
                time.sleep(0.1)

    def test(which, *options):
        """(None if all pass, else the outcome; the output)"""
        cmd = ["cargo", "nextest", "run", "--binaries-metadata", "bm.json", "--cargo-metadata", "cm.json"]
        try:
            r = subprocess.run(
                [*cmd, "--profile", "mutants-py", *options, "-E", which],
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=600,
            )  # fmt: skip
        except subprocess.TimeoutExpired:
            return "timeout", ""
        return {0: None, 100: "caught"}.get(r.returncode, "error"), r.stdout

    def failed(output):
        lines = [ln.split() for ln in output.splitlines() if re.match(r" *(TRY \d+ )?(FAIL|TIMEOUT|SIG\w+|ABORT) +\[", ln)]
        return [(ln[-2], ln[-1]) for ln in lines]

    began = time.time()
    programs, rest = "binary(program)", "package(xin-cli) - binary(program)"
    put()
    for which in (programs, rest):
        outcome, output = test(which)
        if outcome:
            sys.exit(f"{output[-4000:]}\nthe tests fail without a mutant ({outcome})")
    # Only tests that use the library can notice a mutant: those a broken one fails. That both
    # fail shows too that a mutant gets into the binary at all.
    put("_run", b'raise RuntimeError("mutant")')
    first, _ = test(programs)
    outcome, output = test(rest, "--no-fail-fast", "--retries", "0")
    put()
    if first != "caught" or outcome != "caught":
        sys.exit(f"a broken library goes unnoticed ({first}, {outcome})")
    rest = " + ".join(f"(binary_id(={b}) & test(={t}))" for b, t in sorted(set(failed(output))))
    print(f"shard {shard}: ready after {time.time() - began:.0f}s, {len(todo)} mutants", flush=True)

    for m in todo:
        began = time.time()
        with open(m["file"], "rb") as f:
            src = f.read()
        file = os.path.basename(m["file"])
        put(file.removesuffix(".py"), mutated(src, m))
        outcome, output = test(programs)
        if not outcome:
            outcome, output = test(rest)
        if outcome == "error":
            print(output[-1500:], flush=True)
        by = next((t for _, t in failed(output)), "") if outcome else ""
        line = [outcome or "MISSED", f"{time.time() - began:.0f}s", f"{file}:{m['line']}", m["what"], by]
        with open(results, "a") as f:
            f.write("\t".join(line) + "\n")
    put()


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["list", old, results, limit, *files]:
            list_mutants(old, results, int(limit), files)
        case ["run", mutants, results, xin, shard]:
            run(mutants, results, xin, shard)
        case _:
            sys.exit(__doc__)
