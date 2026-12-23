---
title: Python and R environments as of a date (xinkit)
weight: 15
---

# Python and R environments as of a date (xinkit)

nixpkgs has one version of each Python and R package, and a set of packages that fits a
pinned commit may not be the set you need. [xinkit](https://github.com/TyberiusPrime/xinkit)
is a xin library that builds whole environments the way the package indexes had them on a
given day:

- `UV2Nix`: Python packages from PyPI, resolved by uv as of a date, built with uv2nix on your
  nixpkgs' Python;
- `NixR`: R with CRAN and Bioconductor as of a date, from
  [nixR](https://github.com/TyberiusPrime/nixR).

Same date and packages, same environment: on your machine, on a colleague's, in a year.

This page is the short version. xinkit has
[documentation of its own](https://tyberiusprime.github.io/xinkit/): a tutorial, how-to
guides, its full API, and how an environment is made.

## Load it

xinkit is fetched like data, pinned in `xin.lock` on first use, and loaded with `xin.use`:

```python
xin.use(xin.fetch("xinkit", git="https://github.com/TyberiusPrime/xinkit", rev="main"))
from xinkit import NixR, UV2Nix, fetch_cran
```

The first build says which commit `main` was frozen at:

```console
fetched   xinkit  fe2209ade5a6  (downloaded, pinned in xin.lock; fa5eb1d67ae3)
          git without a commit: pinned to fa5eb1d67ae3, what main names now; "xin lock update 'xinkit'" takes the newest
```

Later builds use that commit until you run `xin lock update xinkit`. Use a commit in `rev` to
pin it in the program instead.

## A Python environment

```python
nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<commit>")
sh = xin.with_base(base)


async def main() -> None:
    py_env = await UV2Nix(nixpkgs, hash_seed=0).env("2025-10-30", ["pandas", "scipy>=1.14"])
    pandas = sh.builder(py_env, "bin/python3")
    pandas.build("table", script=t"import pandas; pandas.read_csv({penguins}).describe().to_csv('table.csv')")
```

`env` is awaited: it reads the Python version first. The resolution is a
[netbuild](../network-jobs/), so its result is pinned in `xin.lock`: the same date gives the
same lock, even if PyPI changes.

`hash_seed` is required: the environment's Python runs with `PYTHONHASHSEED` set to it, so
that anything iterated in hash order (a set of strings) comes out the same every run. Any
number does; another one is another environment.

For completion of the environment's packages in your scripts, add
`xin.project.editor(py_env, root="scripts")`: see [Get completion for your scripts' packages in the
editor](../editor-completion/).

## An R environment

```python
async def main() -> None:
    r_env = await NixR().env("2025-10-30", ["dplyr", "ggplot2", "DESeq2"])
    r = sh.builder(r_env, "bin/Rscript")
    r.build("plots", script=xin.ingest("plots.R"))
```

`"cran"` or `"bioc_software"` instead of a list gives all of the repository.

## A variant of an environment

An environment remembers its date, its packages and the builder that made it
(`env.date`, `env.packages`, `env.maker`). `adjust` makes another one from them, with packages
added (one already there is replaced: `"scipy>=1.15"` changes its requirement) or removed (by
name). Give the new one its own name:

```python
    plots = await py_env.adjust(add=["plotnine"], remove=["scipy"], name="py/plots")
    lean = await r_env.adjust(remove=["DESeq2"], name="R/lean")
```

Both still use the same builder, with its overrides. To use another builder:
`await py_env.maker.override({…}).env(py_env.date, list(py_env.packages), name=…)`.

## When a package needs help

Each builder takes per-package changes, in one place:

```python
py = UV2Nix(nixpkgs, hash_seed=0, overrides={
    "dppd": {
        "source": xin.fetch("src/dppd", git="https://github.com/TyberiusPrime/dppd", rev="<commit>"),
        "build_systems": ["setuptools"],
        "attrs": {"doCheck": False},
    },
})
r = NixR(overrides={
    "AsyK": {"version": "1.5.3", "source": fetch_cran("AsyK", "1.5.3"), "deps": ["ks", "locfit"]},
    "Rcpp": {"attrs": {"doCheck": False}},
})
```

A package from another date than the rest: `UV2Nix(…).env(date, packages, newer={"pandas": "2024-10-01"})`.
Another Python: `UV2Nix(nixpkgs, python="python312", hash_seed=0)`.

Each method returns a new builder, so a configured one can be shared between projects and
refined. [xinkit's documentation](https://tyberiusprime.github.io/xinkit/) has the rest:
[fixing a Python package](https://tyberiusprime.github.io/xinkit/how-to/fix-python-package/),
[an R package](https://tyberiusprime.github.io/xinkit/how-to/fix-r-package/), and
[the full API](https://tyberiusprime.github.io/xinkit/reference/python-api/).

## A server that only answers wget

Some servers refuse curl, and so `xin.fetch`, even with another `user_agent` (a 403, or no
answer at all), but document wget and answer it. `fetch_wget` downloads with nixpkgs' wget, in a
[netbuild](../network-jobs/):

```python
from xinkit import fetch_wget

genome = fetch_wget(nixpkgs, "ref/genome", "https://example.org/files/genome.fa.gz")
sh.build("index", script=t"bwa index -p idx {genome.path('genome.fa.gz')}")
```

The output is a directory holding the file, named after the URL (or `filename=`). It takes
what `xin.fetch` takes for a URL: mirrors as a list, `unpack="tar"` or `"zip"` and `strip=1`,
`user_agent=` (default wget's own) and `headers=`, and also `wget_args=` (`["--timeout=600"]`).

It takes turns at its server with the fetches there: one download at a time, unless
`xin.project.configure_fetch` allows more. A server that turns away one request right after another
wants a pause: `xin.project.configure_fetch("example.org", delay="2s")`.

The first download is pinned in `xin.lock`, and later builds use the pin. Unlike a fetch, it
is identified by its recipe until then: another URL or another nixpkgs downloads again (the
same bytes keep the pin, and nothing downstream rebuilds). Use `xin.fetch` where it works.
