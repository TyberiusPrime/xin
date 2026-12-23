---
title: Use large data where it is
weight: 13
---

# Use large data where it is

`xin.ingest` copies data into the store (as a reflink where the file system can, which costs
no space).
For data too big to copy, use a reference instead:

```python
run7 = xin.reference("raw/run7", "/data/sequencing/run7")
```

The data stays where it is. Jobs see it read-only, exactly as they'd see an ingested copy.

## What's pinned

On first use, xin hashes the data and pins the hash in `xin.lock`. Later builds check it with
a cheap look at the files (size, modification time) and hash again only what changed.

When the data changes, the node fails: the results that were made from it don't match it any
more. If the change is intended, accept it:

```console
$ xin lock update raw/run7
$ xin build
```

## The files of a directory in the program

```python
async def main() -> None:
    names = await xin.read_dir(run7, suffix=".fq.gz")
    for n in names:
        with xin.under(f"qc/{n.removesuffix('.fq.gz')}"):
            sh.build("fastqc", script=t"fastqc -o . {run7 / n}", path=[fastqc])
```

`{run7 / n}` is the path of the file `n` in `run7` (`$in_run7/<n>` in the script); a name with
characters a script can't take unquoted (a space, say) is an error.

## Depend on one file of a big output

A job that uses `genome / "hg38.fa"` depends on all of `genome`: it runs again whenever
anything in `genome` changes. To make the jobs depend on that file alone, take it out with
`pick_file`:

```python
ref = sh.pick_file("ref/hg38", genome / "hg38.fa")
sh.build("index", script=t"bwa index {ref}")
```

`ref` is the file's path in the output of a small job that copies it. That job runs again
when `genome` changes, but the jobs after it only do when `hg38.fa` itself changes.

The copy costs no space once it is stored. A file of 64 KiB or more that a job passes on
unchanged from one of its inputs is kept as a hard link of the input's file, on any local
file system. (A symlink would not do instead of a copy: a link counts as the path it points
to, which names `genome`.)

## Keep in mind

- A reference is only as reproducible as the place it points to: someone can change or delete
  the data. The pin catches a change; it can't bring the old data back.
- A copy of the project on another machine needs the data at the same path. A
  [pruned clone](../publish/) can take the data into the store instead
  (`--ingest-references`).
- Ingest smaller data: a copy in the store can't change behind your back.
