---
title: Run a job that can't run in the sandbox (GPUs, clusters)
weight: 15
---

# Run a job that can't run in the sandbox (GPUs, clusters)

Some work doesn't fit into a build job: it needs a GPU, a cluster's queue, a licensed program or an
instrument. Declare it as an *impure* job. xin doesn't run it. You run it, wherever it can run, and
give xin the result; everything before and after it is built as usual.

```python
hits = sh.impure(
    "gpu/hits",
    script=t"search --db {db} --query {reads} --out hits.tsv",
    path=search,
)
sh.build("table", script=t"summarise {hits}/hits.tsv > table.tsv", path=tools, export=True)
```

It takes what `build` takes, except `outputs` (it has one, `out`), `store`, `ephemeral`, `trace` and
`watch`.

## Build jobs have no GPU

A build job sees no GPU, even on a machine that has one: no device files and no driver. Many
tools don't fail then. They quietly use the CPU, and take a hundred times as long. If a job is
much slower than it should be, look at its log for a line about a missing CUDA device.

## Give it its result

```console
$ xin build
waiting   gpu/hits  (ih_675004f44508)  impure, not run by a build: "xin lock adopt 'gpu/hits' <dir>" gives it its result
held      table: waits for gpu/hits
--- graph done: ✔ 6 nodes (1 waiting, 1 held) in 41.2s; snapshot eb641afa
```

Everything else is built, the inputs of `gpu/hits` too: `xin job show gpu/hits` lists where they
are, and the script. Run it yourself, in an empty directory:

```console
$ mkdir /scratch/hits; cd /scratch/hits
$ search --db … --query … --out hits.tsv
```

Then hand over the directory, in the project:

```console
$ xin lock adopt gpu/hits /scratch/hits
gpu/hits: pinned oh_5baac5be… in xin.lock, copied into the store
it is the result of ih_675004f44508, what its latest build waited for or used
$ xin build
```

The directory is the job's output, so its files need the names the script gives them. Commit
`xin.lock` with your program. Build right after adopting: until a build uses the result, `xin store gc`
may remove it again.

If `xin watch` runs, it takes the result at once and builds what waited for it.

## What the result is for

The result belongs to exactly these inputs, this script and these tools. Change one, and the
job waits again; change it back, and the old result is used again.

If you edit the program while the job runs somewhere, its latest build may be of other inputs by the
time you adopt. Name the job by the hash its `waiting` line had when you started, and the result is
filed under the right inputs whatever the program says now:

```console
$ xin lock adopt ih_675004f44508 /scratch/hits
```

xin can't know whether the directory really came from these inputs. `xin job log gpu/hits` says
that the result was adopted, and from where.

To replace a result, adopt another directory. To forget it, `xin lock update gpu/hits`.

## When the program reads the result

A program that reads an impure job's output (`await xin.read_text(hits, "hits.tsv")`) stops there
until the job has its result. There is no graph yet that has the job, so adopt it by its hash: the
`waiting` line has the command.

## Reproducibility

`xin check` never runs an impure job. It lists it as `unverified`, so you see which of your results
rest on one.

If the store loses the result (after `xin store gc`, or in a fresh clone without a
[shared store](../shared-store/) or [cache server](../cache-server/)), nothing happens as long as
only finished jobs used it. Once a job that uses it has to run, it is `waiting` again, and says that
its pinned result is gone. Keep results that took long somewhere the project's stores or servers have them.

## In scripts

`xin build` ends with exit code 3 if nothing failed and only impure jobs' results are missing. The
other codes are in the [reference](../../reference/project/#exit-codes).
