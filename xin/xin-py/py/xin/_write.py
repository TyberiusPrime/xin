"""Files written by a job, so nodes can go into their text (D-140): `build_text`,
`Builder.script`, `symlink_join`, `pick_file` (D-164). Each is a shell job whose script writes the files; a node's
path is written relative to the file it is in (D-9.2), a Nix path as it is (D-9.3)."""

import ast
import re
import shlex
import warnings
from collections.abc import Mapping, Sequence
from string.templatelib import Interpolation, Template
from typing import Any

from ._core import (
    Builder,
    Caller,
    Code,
    Export,
    Node,
    Output,
    Ref,
    Secret,
    SubPath,
    XinError,
    _holds_xin,  # pyright: ignore[reportPrivateUsage]
    _is_ref,  # pyright: ignore[reportPrivateUsage]
    dedent,
    sole_file,
    no_here,
    unawaited,
    user_stack,
    where,
)

type Piece = str | Interpolation
"""A part of a file's text: text, or a node whose path the job writes."""

type Wrap = tuple[str, str]
"""Text written before and after a node's relative path (an expression of a language)."""

# Defines `_xin_p <prefix> <path>`: a path relative to the job's directory, as seen from a file
# `prefix` (`../` per directory) deep; an absolute (Nix) path as it is.
_JOB_HELPERS = """\
_xin_p() { case $2 in /*) printf '%s' "$2";; *) printf '%s' "$1$2";; esac; }
_xin_link() {
  if [ -e "$2" ] || [ -L "$2" ]; then return 0; fi
  case $2 in */*) mkdir -p "${2%/*}";; esac
  case $1 in /*) t=$1;; *) t=$(printf '%s' "$2" | sed 's|[^/]*/|../|g; s|[^/]*$||')$1;; esac
  ln -s "$t" "$2"
}
_xin_join() {
  if [ -d "$1" ]; then
    (cd "$1" && find . ! -type d) | while IFS= read -r f; do _xin_link "$1/${f#./}" "${2:+$2/}${f#./}"; done
  elif [ -n "$2" ]; then
    _xin_link "$1" "$2"
  else
    echo "symlink_join: $1 is a file: give it a place ({\\"name\\": node})" >&2; exit 1
  fi
}
"""

# In a script's own text: how a language resolves a path relative to the script's location
# (defined at its top), and how it spells a call of that.
_HERE: dict[str, tuple[str, Wrap]] = {
    "sh": (
        (
            '_xin_here=$(dirname "$(readlink -f "$0")")\n'
            "_xin_p() { case $1 in /*) printf '%s' \"$1\";; *) printf '%s' \"$_xin_here/$1\";; esac; }\n"
        ),
        ("\"$(_xin_p '", "')\""),
    ),
    "python": (
        (
            "import os as _xin_os\n"
            "_xin_here = _xin_os.path.dirname(_xin_os.path.realpath(__file__))\n"
            "def _xin_p(p): return _xin_os.path.join(_xin_here, p)\n"
        ),
        ('_xin_p("', '")'),
    ),
    "R": (
        (
            '.xin_here <- dirname(normalizePath(sub("^--file=", "", grep("^--file=", commandArgs(FALSE), value = TRUE)[1])))\n'
            '.xin_p <- function(p) if (startsWith(p, "/")) p else file.path(.xin_here, p)\n'
        ),
        ('.xin_p("', '")'),
    ),
    "perl": (
        "use FindBin ();\nsub _xin_p { my $p = shift; $p =~ m{^/} ? $p : \"$FindBin::RealBin/$p\" }\n",
        ("_xin_p('", "')"),
    ),
}

_PLAIN: Wrap = ("", "")


def _pieces(t: Template, at: str) -> list[Piece]:
    """A t-string's text with values inserted (as a literal's, D-85) and indentation stripped;
    nodes, outputs and `.path()`s stay, for the job to write as paths."""
    parts: list[str] = []
    held: list[Piece] = []
    for item in t:
        if isinstance(item, str):
            parts.append(item)
            continue
        v = item.value
        unawaited(v, f"{at}: {{{item.expression}}}")
        no_here(v, f"{at}: {{{item.expression}}}")
        if isinstance(v, (Node, Output, SubPath)):
            if item.conversion or item.format_spec:
                raise XinError(f"{at}: {{{item.expression}}} is a node: it is a path, with no conversion or format spec")
            held.append(item)
        elif isinstance(v, (Code, Secret)) or _is_ref(v) or _holds_xin(v):
            raise XinError(
                f"{at}: {{{item.expression}}} isn't one node: a path in the text is one node, output or "
                "`.path()` per {…} (a list of nodes has no single path)"
            )
        else:
            conv = {"r": repr, "s": str, "a": ascii}.get(item.conversion or "", lambda x: x)
            held.append(format(conv(v), item.format_spec))
        parts.append(f"\x00{len(held) - 1}\x00")
    out: list[Piece] = []
    for i, chunk in enumerate(re.split(r"\x00(\d+)\x00", dedent("".join(parts)))):
        p = held[int(chunk)] if i % 2 else chunk
        if isinstance(p, str) and out and isinstance(out[-1], str):
            out[-1] += p
        elif p != "":
            out.append(p)
    return out


def _text(text: object, at: str) -> list[Piece] | Interpolation:
    """A file's content: pieces of text, or a node (a file) to copy."""
    if isinstance(text, Template):
        return _pieces(text, at)
    if isinstance(text, str):
        return [text] if text else []
    if isinstance(text, (Node, Output, SubPath)):
        return Interpolation(text, "file")
    raise XinError(f"{at}: the text is a str, a t-string or a file (a node), not {type(text).__name__}")


def _check_path(path: str, at: str) -> None:
    parts = path.split("/")
    if not path or any(p in ("", ".", "..") for p in parts) or "\x00" in path or "\n" in path:
        raise XinError(f"{at}: {path!r} isn't a relative path (`/`-separated, without empty, '.' or '..' segments)")


def _write(path: str, content: list[Piece] | Interpolation, wrap: Wrap) -> list[Piece]:
    """Shell that writes `content` to `path` (relative to the job's directory). Text goes in a
    line at a time, so no line of the script ends in a quoted newline or whitespace (scripts
    are dedented and their lines stripped)."""
    q = shlex.quote
    sh: list[Piece] = []
    if "/" in path:
        sh.append(f"mkdir -p {q(path.rsplit('/', 1)[0])}\n")
    if isinstance(content, Interpolation):
        return [*sh, 'cp "', content, f'" {q(path)}\nchmod u+w {q(path)}\n']
    up = "../" * path.count("/")
    sh.append(": > " + q(path) + "\n")
    for p in content:
        if isinstance(p, Interpolation):
            sh += [f"{{ printf '%s' {q(wrap[0])}; _xin_p {q(up)} \"", p, f"\"; printf '%s' {q(wrap[1])}; }} >> {q(path)}\n"]
            continue
        lines = p.split("\n")
        for ln in lines[:-1]:
            sh.append(f"printf '%s\\n' {q(ln)} >> {q(path)}\n")
        if lines[-1]:
            sh.append(f"printf '%s' {q(lines[-1])} >> {q(path)}\n")
    return sh


def _job(id: str, sh: list[Piece], base: Ref | Caller | None, export: Export) -> Node:
    from . import _build  # pyright: ignore[reportPrivateUsage]

    fields: dict[str, Any] = {"script": Template(_JOB_HELPERS, *sh)}
    if base is not None:
        fields["base"] = base
    return _build(id, fields, export, None)


def _executable(executable: bool | Sequence[str], paths: list[str], id: str) -> list[str]:
    if executable is True:
        if len(paths) != 1:
            raise XinError(f"{id}: executable=True is for one file; name the paths")
        return paths
    if isinstance(executable, str):
        raise XinError(f"{id}: executable= is True or a list of paths")
    if not executable:
        return []
    unknown = sorted(set(executable) - set(paths))
    if unknown:
        raise XinError(f"{id}: executable= names {', '.join(map(repr, unknown))}, which isn't one of the files")
    return sorted(executable)


def build_text(
    id: str,
    text: str | Template | Node | Output | Mapping[str, str | Template | Node | Output],
    *,
    filename: str | None = None,
    executable: bool | Sequence[str] = False,
    base: Ref | Caller | None = None,
    export: Export = False,
) -> Node:
    """Files whose text names other nodes: a config that points at a tool, a sample sheet of paths.

    ```python
    cfg = sh.build_text("qc/cfg.yaml", t'''
        reference: {genome / "hg38.fa"}
        aligner: {bwa}/bin/bwa
        threads: {threads}
        ''')
    ```

    A job writes them (in the sandbox, with `base`'s shell), so unlike in `xin.literal` the text may
    hold nodes. Otherwise it takes what that takes: one file, named after the job id's last segment
    or `filename=`, or a dict from path to text for several. Its output is a directory holding them.

    **A node in the text is its path relative to the file it is written into**: here
    `../../<sh>/<oh>/hg38.fa`. That path holds wherever the file is, in any store or sandbox,
    and the node goes with the file: whoever uses `cfg` gets `genome` and `bwa` too. A Nix node
    is its absolute `/nix/store/…` path. Mind the reader: a tool that resolves paths in its
    config against the file's directory gets them right; one that resolves them against its
    working directory doesn't.

    Other values in `text` are inserted as text (format spec and conversion as in an f-string), and
    indentation is stripped, as in a literal. A node, an output, a `.path()` or a one-file
    literal (its file) are paths; a list of nodes is an error (it has no single path).

    The text may also be a file (a node: `xin.ingest("templates/cfg.yaml")`), copied as it is;
    nothing in it is substituted. To fill in a template file, do it in the job that reads it
    (`sed "s|@REF@|{genome}|" {template} > cfg.yaml`).

    `executable`: `True` for the one file, or the paths of the files that get the executable bit.
    `base`: the base environment of the job, as `xin.build`'s (`sh.build_text` binds it); it
    needs `sh`, `printf`, `mkdir`, `cp` and `chmod`.
    """
    stack = user_stack()
    try:
        if isinstance(text, Mapping):
            if filename is not None:
                raise XinError(f"xin.build_text({id!r}, {{…}}): filename= is for one file; a dict names its files")
            files = dict(text)
        else:
            if filename is None:
                filename = id.rstrip("/").rsplit("/", 1)[-1]
            files = {filename: text}
        if not files:
            raise XinError(f"xin.build_text({id!r}, {{}}): no files")
        sh: list[Piece] = []
        for path, t in files.items():
            _check_path(path, f"{id}")
            sh += _write(path, _text(t, f"{id}: {path}"), _PLAIN)
        for path in _executable(executable, list(files), id):
            sh.append(f"chmod +x {shlex.quote(path)}\n")
    except XinError as e:
        raise XinError(f"{e}\n{where(stack, 'declared')}") from None
    return _job(id, sh, base, export)


def script_for(
    self: Builder,
    id: str,
    text: str | Template | Node | Output,
    *,
    name: str | None = None,
    path: Node | Output | Sequence[Node | Output] | None = None,
    base: Ref | Caller | None = None,
    export: Export = False,
) -> Node:
    stack = user_stack()
    try:
        name = name if name is not None else id.rstrip("/").rsplit("/", 1)[-1]
        if not name or "/" in name or name.startswith(".") or not re.fullmatch(r"[A-Za-z0-9._+@%=,:-]+", name):
            raise XinError(f"{id}: name={name!r}: a file name (letters, digits and ._+@%=,:-, not starting with '.')")
        prelude, wrap = _HERE[self.lang]
        body = _text(text, f"{id}: {name}")
        if isinstance(body, list) and any(isinstance(p, Interpolation) for p in body):
            body = _insert(body, _first_lines(body, self.lang, wrap), prelude)
        tools = [] if path is None else [path] if isinstance(path, (Node, Output)) else list(path)
        sh_prelude, sh_wrap = _HERE["sh"]
        launcher: list[Piece] = ["#!/bin/sh\n" + sh_prelude]
        if tools:
            launcher.append("PATH=")
            for i, tool in enumerate(tools):
                if not isinstance(tool, (Node, Output)):  # pyright: ignore[reportUnnecessaryIsInstance]
                    raise XinError(f"{id}: path[{i}] is {type(tool).__name__}, not a node")
                launcher += [Interpolation(tool, f"path_{i}"), "/bin:"]
            launcher.append('"$PATH"\nexport PATH\n')
        launcher.append("exec ")
        launcher.append("/bin/sh" if self.program is None else Interpolation(self.program, "interpreter"))
        launcher.append(f' "$_xin_here/.{name}-wrapped" "$@"\n')
        # In the launcher, nodes are spelled for sh; in the body, for the script's language.
        sh = _write(f"bin/.{name}-wrapped", body, wrap)
        sh += _write(f"bin/{name}", launcher, sh_wrap)
        sh.append(f"chmod +x bin/{name}\n")
    except XinError as e:
        raise XinError(f"{e}\n{where(stack, 'declared')}") from None
    return _job(id, sh, base if base is not None else self.base, export)


def _first_lines(body: list[Piece], lang: str, wrap: Wrap) -> int:
    """How many of the script's lines have to stay first: a shebang, and in Python the docstring
    and the `from __future__` imports."""
    text = "".join(p if isinstance(p, str) else wrap[0] + wrap[1] for p in body)
    first = int(text.startswith("#!"))
    if lang != "python":
        return first
    try:
        with warnings.catch_warnings():  # the script's own, not the program's
            warnings.simplefilter("ignore")
            stmts = ast.parse(text).body
    except (SyntaxError, ValueError):  # IPython's, say, or for another Python
        return first
    for i, s in enumerate(stmts):
        doc = i == 0 and isinstance(s, ast.Expr) and isinstance(s.value, ast.Constant) and isinstance(s.value.value, str)
        if not doc and not (isinstance(s, ast.ImportFrom) and s.module == "__future__"):
            break
        first = s.end_lineno or first
    return first


def _insert(body: list[Piece], line: int, text: str) -> list[Piece]:
    """`body` with `text` (lines) after its first `line` lines."""
    if line == 0:
        return [text, *body]
    for i, p in enumerate(body):
        if not isinstance(p, str):
            continue
        lines = p.split("\n")
        if line < len(lines):
            at = len("\n".join(lines[:line])) + 1
            return [*body[:i], p[:at] + text + p[at:], *body[i + 1 :]]
        line -= len(lines) - 1
    return [*body, "\n" + text]


def symlink_join(
    id: str,
    nodes: Sequence[Node | Output | SubPath] | Mapping[str, Node | Output | SubPath],
    *,
    base: Ref | Caller | None = None,
    export: Export = False,
) -> Node:
    """One tree of symlinks into several nodes, as Nix's `symlinkJoin` and `linkFarm`.

    ```python
    tools = sh.symlink_join("tools", [samtools, bwa, qc])
    run = sh.symlink_join("run/a", {"": reads, "config.yaml": cfg, "ref": genome})
    ```

    For several tools as one `path=` entry, or a config next to the data for a tool that wants one
    directory. In `nodes`, a list links every file of each node at its own path in the tree. A dict puts each node's
    files under its place (`""`: the root); a node that is one file (a one-file literal, a
    `.path()` to a file) is linked at its place. Directories are made as needed; when two nodes
    have the same file, the first one wins, as on `PATH`.

    The links are relative (`../../<sh>/<oh>/bin/samtools`; Nix paths absolute), so the tree
    holds in any store, and the nodes go with it. `base`: as `xin.build`'s (`sh.symlink_join`
    binds it); it needs `sh`, `find`, `sed`, `mkdir` and `ln`.
    """
    stack = user_stack()
    try:
        if isinstance(nodes, (str, Node, Output, SubPath)):
            raise XinError(f"xin.symlink_join({id!r}, …): give a list of nodes, or a dict place → node")
        items = list(nodes.items()) if isinstance(nodes, Mapping) else [("", n) for n in nodes]
        if not items:
            raise XinError(f"xin.symlink_join({id!r}, …): nothing to join")
        sh: list[Piece] = []
        for i, (place, n) in enumerate(items):
            if not isinstance(n, (Node, Output, SubPath)):  # pyright: ignore[reportUnnecessaryIsInstance]
                raise XinError(f"{id}: {place or i!r} is {type(n).__name__}, not a node")
            if place:
                _check_path(place, id)
            sh += ['_xin_join "', Interpolation(n, f"join_{i}"), f'" {shlex.quote(place)}\n']
    except XinError as e:
        raise XinError(f"{e}\n{where(stack, 'declared')}") from None
    return _job(id, sh, base, export)


def pick_file(
    id: str,
    file: Node | Output | SubPath,
    *,
    name: str | None = None,
    base: Ref | Caller | None = None,
    export: Export = False,
) -> SubPath:
    """One file of a node, on its own: jobs that use it rerun only when that file changes.

    ```python
    ref = sh.pick_file("ref/hg38", genome / "hg38.fa")
    sh.build("align", script=t"bwa index {ref}")  # reruns only when hg38.fa changes
    ```

    A job that names `genome / "hg38.fa"` depends on all of `genome`; one that names `ref`
    depends on the file's content alone. A symlink wouldn't do: a link's identity is the path
    it points to, which names `genome`. So this copies, but the copy costs no space: the store
    keeps a file that a job passes on from its input as a hard link of the input's file
    (files of 64 KiB or more, on any local file system).

    `file`: a path inside a node (`node / "a.fq"`), or a node or output that is a file.
    Returns the copy's path in the job's output, `name` (default: the file's own name).
    `base`: as `xin.build`'s (`sh.pick_file` binds it); it needs `sh`, `cp` and `chmod`.
    """
    stack = user_stack()
    try:
        if not isinstance(file, (Node, Output, SubPath)):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"xin.pick_file({id!r}, …): the file is a node, an output or a path inside one, not {type(file).__name__}")
        if name is None:
            if isinstance(file, SubPath):
                name = file.sub.removesuffix("/").rsplit("/", 1)[-1]
            elif isinstance(file, Node) or file.name == "out":
                name = sole_file(file.id)
                name = name and name.rsplit("/", 1)[-1]
            if name is None:
                name = id.rstrip("/").rsplit("/", 1)[-1]
        if not isinstance(name, str) or name in (".", "..") or not re.fullmatch(r"[A-Za-z0-9._+@%=,:-]+", name):  # pyright: ignore[reportUnnecessaryIsInstance]
            raise XinError(f"xin.pick_file({id!r}, …): name={name!r}: a file name (letters, digits and ._+@%=,:-)")
        sh = _write(name, Interpolation(file, "file"), _PLAIN)
    except XinError as e:
        raise XinError(f"{e}\n{where(stack, 'declared')}") from None
    return _job(id, sh, base, export) / name
