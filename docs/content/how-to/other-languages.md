---
title: Run scripts in Python, R or Perl
weight: 11
---

# Run scripts in Python, R or Perl

A *builder* runs scripts with an interpreter. Make one from a node and the path of the
interpreter in it, on your base:

```python
sh = xin.with_base(base)
python = sh.builder(nixpkgs.pkg("python3"), "bin/python3")
perl = sh.builder(nixpkgs.pkg("perl^out"), "bin/perl")
r = sh.builder(
    nixpkgs.expr("/tools/R", "pkgs: pkgs.rWrapper.override { packages = with pkgs.rPackages; [ jsonlite ggplot2 ]; }"),
    "bin/Rscript",
)
```

The language comes from the program's name (`python*`, `Rscript`, `perl*`, `sh`, `bash`):
pass `lang="python"` if it can't be told.

R needs `jsonlite` in its environment: that's how scripts find their inputs.

## Packages as of a date: xinkit

nixpkgs has one version of each package. For a Python or R with the packages as PyPI, CRAN
and Bioconductor had them on a given day, use [xinkit](../xinkit/), a xin library: it builds
the environment, and you make a builder from it the same way:

```python
xin.use(xin.fetch("xinkit", git="https://github.com/TyberiusPrime/xinkit", rev="main"))
from xinkit import NixR, UV2Nix


async def main() -> None:
    py_env = await UV2Nix(nixpkgs, hash_seed=0).env("2025-10-30", ["pandas", "scipy>=1.14"])
    python = sh.builder(py_env, "bin/python3")
    r = sh.builder(await NixR().env("2025-10-30", ["jsonlite", "ggplot2"]), "bin/Rscript")
```

Same date and packages, same environment, on any machine and in a year.
[xinkit's documentation](https://tyberiusprime.github.io/xinkit/) has the rest.

## Completion in the editor

`xin.project.editor(py_env, root="scripts")` lets your editor complete the environment's packages in
the scripts under `scripts/`: see [Get completion for your scripts' packages in the
editor](../editor-completion/).

## Inline scripts

```python
python.build(
    "deep",
    script=t"""
        import csv
        with open({samples}) as f, open("deep.tsv", "w") as out:
            for row in csv.DictReader(f, delimiter="\\t"):
                if int(row["reads"]) >= {min_reads}:
                    print(row["sample"], row["reads"], sep="\\t", file=out)
    """,
)
```

In the script:

- a node, `{samples}`, becomes an expression of the language that gives the input's path:
  `open({samples})` in Python, `readLines({samples})` in R, `open(my $f, "<", {samples})` in
  Perl;
- a list of nodes becomes a list of paths, a dict of nodes a mapping of label to path
  (a named list in R, a hash in Perl); paths inside nodes work the same way:
  `{s: n / "Log.final.out" for s, n in aligned.items()}`;
- other values are put in as text: `{min_reads}` gives `100`. For a string, write the
  language's literal: `{name!r}` in Python.

Indentation is stripped. The script runs in the job's output directory, so files written
with relative names are the output. `xin job show <job> --script` prints the script as it
ran.

## Script files

```python
python.build("count", script=xin.ingest("scripts/count.py"), args=[samples, "n.txt"])
```

The file is ingested like data: editing it rebuilds the job. Nothing is substituted in it;
it gets its inputs as arguments (`args`, a list: one item per argument, text taken literally,
nodes as their paths) or by name from
`/etc/xin/inputs.json` (see [the job's environment](../../reference/job-environment/)).
Shell script files work the same with `sh.build(…, script=xin.ingest("scripts/run.sh"))`.

## Several outputs

```python
fig = python.build("plot", outputs=["pdf", "png"], script=t"…")
```

Each output is a directory; the job starts in the first one. In a shell script, the others
are `$out_<name>`. Consumers take one: `fig.out("png")`. A job that uses only `png` isn't
rebuilt when only `pdf` changes.

## A command without a script

```python
sh.build("version", argv=["python3", "-c", "import sys; open('v.txt', 'w').write(sys.version)"], path=[python3])
```

`argv` runs a program directly, without a shell. Inputs then come in with `inputs=` and are
found through the environment (`$in_<name>`) or `/etc/xin/inputs.json`.
