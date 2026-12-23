---
title: Introduction
type: docs
---

# xin: a scientific build system

{{% columns %}}
- ## A granular build system that tracks everything

  Scientific analysis should be cheap to branch, safe to experiment with, and
  possible to reproduce exactly.

- ## Not Nix, but built on it

    Per-project and shared stores, output tracking,
    referenced inputs, Python instead of the Nix language.

{{% /columns %}}


## Exploring other design spaces

[Nix](https://en.wikipedia.org/wiki/Nix_(package_manager)) is an excellent build system
for software, but not the right tool for scientific (bioinformatic) workflows.

xin tries some new ideas to give scientists a friendly system that still
guarantees soundness. The big ones are multiple stores, Python instead of the Nix language,
and tracking by output.

Nix has one store per system, plus remote caches it can download from.
xin has one store per project,
any number of stores shared on one machine, and remote stores. Each job
can say which store it goes into. That way your
large genome downloads and indices can live in a shared place.

The Nix language is, at best, somewhat esoteric. Its greatest strength is the composability
it gives. xin uses Python instead, which nearly everyone already knows.
There are [trade-offs](explanation/language-choice/).

Once a Nix graph is defined, Nix knows exactly where each output
will go: outputs are named by a Merkle tree over their inputs.
If you change something trivial upstream, everything downstream rebuilds.
xin names results by their content instead.
A node whose input changed but whose output stayed the same
insulates everything downstream of it from the change.


## An example

```python
import xin

nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")
sh = xin.with_base(nixpkgs.expr("/tools/base", 'pkgs: pkgs.buildEnv { name = "base"; paths = with pkgs; [ bash coreutils ]; }'))

reads = xin.ingest("data/reads.txt")                       # your data, copied into the store
count = sh.build("count", script=t"wc -l < {reads} > n.txt", export=True)
```

```console
$ xin build
xin: creating the project store /home/you/project/.xin/store
ingested  data/reads.txt  02eebd93ca61
nix       tools/base  /nix/store/l5j5yqkz5hyvdq4nmk7v0r9sn1ambh66-base (Resolved)
built     count  bf16359d54d9  0.0s
--- graph done: ✔ 3 nodes in 0.4s; snapshot 7ae3c9b1
    results/: 1 entry
$ cat results/count/n.txt
3
```

The job ran in a sandbox: its input was read-only, it had no network, and its tools came
from a pinned nixpkgs. Its result is kept by content, and `results/count` links to it.
Every build is a snapshot you can list, compare and go back to.


## Packages as of a date: xinkit

[xinkit](https://github.com/TyberiusPrime/xinkit) is xin's companion library: Python
environments from PyPI and R environments from CRAN and Bioconductor, as they were on a given
date, built reproducibly through Nix. See
[Python and R environments as of a date](how-to/xinkit/), and
[xinkit's documentation](https://tyberiusprime.github.io/xinkit/) for all of it.


## How these docs are organised

The docs follow [Diátaxis](https://diataxis.fr/): four kinds of page for four needs.

| | |
|---|---|
| [**Tutorials**](tutorials/) | Learn xin by building a small project, step by step. Start here. |
| [**How-to guides**](how-to/) | Recipes for a task: use a tool from Nix, download data, share a store, debug a failed job. |
| [**Reference**](reference/) | The facts: every command, the Python API, the graph format, the job's environment, the store's layout. |
| [**Explanation**](explanation/) | Why xin works the way it does: identity by content, the sandbox, stores, locks, history. |
| [**FAQ**](faq/) | Short answers to questions that come up. |

The source is at [github.com/TyberiusPrime/xin](https://github.com/TyberiusPrime/xin).
