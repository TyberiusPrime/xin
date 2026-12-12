---
title: "1. Your first pipeline"
weight: 10
---

# Your first pipeline

In this tutorial you'll make a project with a small table of measurements and three jobs
that summarise it. On the way you'll see how xin runs jobs, where their results go, and why
it often doesn't need to run them at all.

## Create the project

```console
$ xin init weights
xinfile.py: an example (`xin build` runs it)
pyproject.toml: written (type checkers and ruff)
.gitignore: ignores xin-results*, xin.json
.xin/py/xin: stubs for editors and type checkers
next: cd weights && xin build
$ cd weights
```

`xin init` writes an example program, `xinfile.py`. You'll replace it with your own, so
have a look at it some other time: it shows a lot of what xin can do.

Now the data. Make a directory `data` and put this table into `data/samples.tsv` (the
columns are separated by tabs):

```text
sample	group	weight
s1	control	4.2
s2	control	3.9
s3	treated	7.1
s4	treated	6.8
s5	treated	7.4
```

## Write the program

A xin project is described by a Python program, `xinfile.py`. It doesn't run your analysis:
it *declares* the jobs that do, and xin runs them. Replace the example with this:

```python
import xin

nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")
base = nixpkgs.expr(
    "/tools/base",
    'pkgs: pkgs.buildEnv { name = "base"; paths = with pkgs; [ bash coreutils gawk ]; }',
)
sh = xin.with_base(base)

samples = xin.ingest("data/samples.tsv")
```

Three things happen here:

- `xin.flake` names a pinned version of nixpkgs, the package collection your tools come
  from. The long hex string is a commit: everyone who builds this project gets exactly the
  same tools.
- `base` is the *base environment* of your jobs: a shell, the core utilities and awk. A job
  sees nothing of your own system, so it has to be told what it can use.
- `samples` is your table, *ingested*: copied into xin's store. Its job id is its path,
  `data/samples.tsv`.

Now add the first job. It counts the samples in each group:

```python
sizes = sh.build(
    "sizes",
    script=rt"""
        tail -n +2 {samples} | cut -f2 | sort | uniq -c \
          | awk '{{ print $2 "\t" $1 }}' > sizes.tsv
    """,
)
```

`sh.build` declares a job named `sizes` that runs a shell script. The script is a
*t-string* (`t"…"`, Python 3.14's template strings; `rt"…"` keeps backslashes as they are).
`{samples}` is replaced by the path of the input, and that's what makes `samples` an input
of `sizes`. awk's own braces are doubled, `{{ }}`, so Python leaves them alone.

The job runs in its own empty output directory, so `sizes.tsv` is written there.

Add two more jobs: the mean weight per group, and a report that combines both.

```python
means = sh.build(
    "means",
    script=rt"""
        tail -n +2 {samples} \
          | awk -F'\t' '{{ s[$2] += $3; n[$2]++ }}
                END {{ for (g in s) printf "%s\t%.1f\n", g, s[g] / n[g] }}' \
          | sort > means.tsv
    """,
)

report = sh.build(
    "report",
    script=t"""
        echo '# Group sizes' > report.md
        cat {sizes}/sizes.tsv >> report.md
        echo '# Mean weight' >> report.md
        cat {means}/means.tsv >> report.md
    """,
    export=True,
)
```

`{sizes}` is the output directory of the job `sizes`. `export=True` says that `report`
is what this project is *for*: it goes into the `default` export, and that's what `xin build`
builds.

## Build it

```console
$ xin build
xin: creating the project store /home/you/weights/.xin/store
ingested  data/samples.tsv  38ec9cba9b39
nix       tools/base  /nix/store/658yx7hcmhshn6ip6c9cgfxfj9fiy3zq-base (Resolved)
built     means  e9c52915563a  0.0s
built     sizes  088e2facb9ee  0.0s
built     report  f39f8b06a2a0  0.0s
--- graph done: 5 node(s), 0 failed; snapshot ec4fceda
    xin-results/: 1 entry
```

The first time, resolving nixpkgs can take a minute. Then xin copied the table into the
store, got the tools from Nix, and ran the three jobs, `means` and `sizes` side by side.
The hex number after each job is the start of its output's hash: its result is named by its
content.

Look at the result:

```console
$ ls -l xin-results/
report -> ../.xin/store/o/f3/f39f8b06a2a091b54d2e577da9a25ab43005bac61fe704780b02f5643973148f
$ cat xin-results/report/report.md
# Group sizes
control	2
treated	3
# Mean weight
control	4.0
treated	7.1
```

`xin-results/` holds a link for each job of the export, named by its job id. The link points
into the store, where results are read-only. You never write there; xin does.

The project has a few new files too: `xin.json` is the graph your program declared (xin
writes it on every build, and you don't edit it), and `xin.lock` records the exact Nix
paths of your tools. Commit `xin.lock` along with your program and your data.

## Build it again

```console
$ xin build
ingested  data/samples.tsv  38ec9cba9b39 (unchanged)
nix       tools/base  /nix/store/658yx7hcmhshn6ip6c9cgfxfj9fiy3zq-base (Pinned)
cached    means  e9c52915563a
cached    sizes  088e2facb9ee
cached    report  f39f8b06a2a0
--- graph done: 5 node(s), 0 failed; snapshot 06f01bfa
    xin-results/: 1 entry
```

Nothing ran. Every job's script and inputs were the same as before, so xin already had
their results: *cached*. The tools weren't resolved again either: they are *pinned* now, in
`xin.lock`.

## Change the data, a little

Change the weight of `s5` from `7.4` to `7.43`, and build:

```console
$ xin build
ingested  data/samples.tsv  0b13b1010a61
nix       tools/base  /nix/store/658yx7hcmhshn6ip6c9cgfxfj9fiy3zq-base (Pinned)
built     sizes  088e2facb9ee  0.0s  (same output as before)
built     means  e9c52915563a  0.0s  (same output as before)
cached    report  f39f8b06a2a0
--- graph done: 5 node(s), 0 failed; snapshot 99d430f3
    xin-results/: 1 entry
```

The table has a new hash, so both jobs that read it ran again. But they gave the same output
as before, and xin says so: the group sizes didn't change, and the mean of the treated group
is still `7.1` to one decimal. So `report`, whose inputs are those two outputs, was cached.

This is the heart of xin: a job is identified by the *content* of its inputs, not by what
happened upstream. A change that doesn't change a result stops there.

## Change the data for real

Now change `s2` from `3.9` to `5.9`:

```console
$ xin build
ingested  data/samples.tsv  8a4b51ab9065
nix       tools/base  /nix/store/658yx7hcmhshn6ip6c9cgfxfj9fiy3zq-base (Pinned)
built     sizes  088e2facb9ee  0.0s  (same output as before)
built     means  e29be97667bb  0.0s
built     report  e3bb0fa8acea  0.0s
--- graph done: 5 node(s), 0 failed; snapshot f62b87d8
    xin-results/: 1 entry
$ cat xin-results/report/report.md
# Group sizes
control	2
treated	3
# Mean weight
control	5.0
treated	7.1
```

The control mean changed, so `means` has a new output and `report` ran again. `sizes`
ran but gave the same output as before.

## What you've learned

- A project is a program, `xinfile.py`, that declares jobs; `xin build` runs them.
- Data comes in with `xin.ingest`; tools come from a pinned nixpkgs.
- An input is whatever you put into a script with `{…}`.
- The results are in the store, and `xin-results/` links to the exported ones.
- A job runs again only when its script or the content of its inputs changes.

Every build you just made was recorded. In the [next tutorial](../history-and-failures/)
you'll look back at them, and break a job on purpose.
