---
title: Keep the program from waiting on reads
weight: 24
---

# Keep the program from waiting on reads

A read of a job's output (`await xin.read(…)`, `xin.read_tsv`, `xin.read_dir`, a nix node's
`.version`) builds that job first, and the program waits for the answer. Waiting one read at a
time adds every job's time up; under `xin watch` that wait comes back on every save.

How xin answers reads:

- **A read is asked when you call it**, not when you await it.
- **When nothing in the program can go on** (every task awaits something), xin gets all the
  reads asked since the last time, and builds what they need, all at once.
- **Each read is answered as soon as its own job is done.** The code waiting for it goes on
  right away, while the other jobs keep building, and the reads it asks next join the same build.

So: ask everything you can before you await anything, and let independent chains run side by
side.

## See how long the program waits

Each batch of reads that needs new jobs prints a line, and the program's end says how long it
waited, set off by a blank line from the build that follows:

```console
$ xin build
--- IFD: building ref/index
--- IFD: building qc/s1
--- IFD: building qc/s2
…

--- IFD done: waited 3.80s for reads, of 4.10s for the program
```

A line per sample, one after the other, means the reads were asked one at a time.

Reads of `xin.ingest` and `xin.reference` nodes need no build: xin reads those files where
they are. Only reads of builds, fetches and nix nodes wait for one.

## Ask first, await later

This loop waits for each sample's job before it asks for the next:

```python
for s in samples:
    n = int(await xin.read(counts[s], "n.txt"))   # waits here, every time
    declare_more(s, n)
```

This one asks for all of them, and they build together:

```python
reads = {s: xin.read(counts[s], "n.txt") for s in samples}   # all asked now
for s, r in reads.items():
    declare_more(s, int(await r))                           # waits for this one only
```

A read never awaited is a warning when the program ends: its answer is lost, and its job, if it
is still running, is stopped.

`asyncio.gather` does the same, if you prefer it:

```python
ns = await asyncio.gather(*(xin.read(counts[s], "n.txt") for s in samples))
```

## Run chains side by side

Often a read leads to another read: list a directory, then read a file in it; get an
environment, then read something it built. The steps of one chain wait for each other, and that
can't be avoided. But the chains of different samples don't have to. Write one chain as an
`async def`, and run them all with `asyncio.gather`:

```python
async def sample(s: str) -> None:
    files = await xin.read_dir(demux[s], suffix=".fq.gz")
    stats = sh.build(f"stats/{s}", script=t"…")
    n = int(await xin.read(stats, "reads.txt"))
    if n > 1_000_000:
        sh.build(f"deep/{s}", script=t"…")

async def main() -> None:
    await asyncio.gather(*(sample(s) for s in samples))
```

Each `sample` runs until it waits for a read, and goes on as soon as its own answer is there: a
sample whose demultiplexing is done starts its stats while the others' still run. The program
takes about as long as its slowest chain, not the sum of them.

`asyncio.create_task(sample(s))` works too, for a coroutine like `sample(s)`. Await the task before
`main` returns: one still running then, or one that failed unseen, is an error. A read itself
isn't a coroutine: pass reads to `gather` or await them, but don't give them to `create_task`.

## When a job fails

A job built for a read that fails ends the program right away: the read raises its error at its
`await`, the other jobs building for reads are stopped, and every other read gets an error too.
You don't wait for the slow jobs to find out that a quick one failed. With several failing at
once, which one is reported depends on which failed first.

## Libraries: let the caller gather

The same applies to functions from libraries. Awaiting `lib.something(…)` calls one after
another chains them. xinkit's `UV2Nix.env` reads the interpreter's version, for example, so

```python
a = await py.env("2025-10-30", ["pandas"], name="py/a")
b = await py.env("2025-10-30", ["polars"], name="py/b")
```

builds `b`'s interpreter only once `a`'s is done:

```python
a, b = await asyncio.gather(
    py.env("2025-10-30", ["pandas"], name="py/a"),
    py.env("2025-10-30", ["polars"], name="py/b"),
)
```

When you write a library:

- Ask all of a function's reads before its first `await`, as above.
- Keep a read you need in several places. A `Read` can be awaited any number of times, so a
  cached function that returns one asks once:

  ```python
  @functools.cache
  def genome_size(genome: xin.Node) -> xin.types.Read[str]:
      return xin.read(genome, "size.txt")

  size = int(await genome_size(g))
  ```

  Don't cache an `async def` like this: a coroutine can be awaited only once.

## Read less

The cheapest read is the one you don't need:

- **Read only what shapes the graph.** If a value only goes into a script, pass the node as
  an input (`{counts}` in the t-string) and let the job read the file. The program needs to
  read only what decides which jobs exist or what their arguments are.
- **Read one summary, not many files.** A job that writes one table of what you need is one
  read, and the table is in the results to look at.
- **Read the sample sheet, not the samples.** An ingested or referenced file needs no build.
  Data that a job produces does.
- **`xin.use` of a node waits right where it is called**: it has to build the code before
  Python can import it. Put such calls at the top of the program, not in a loop.

## `xin eval`

`xin eval` doesn't run builds itself: it builds each batch of reads with a `xin build` of its
own, one after the other, and answers the batch's reads when that build is done. The advice is
the same; only the chains wait for each other there.

## Related

- [The graph program](../../explanation/graph-program/): why reads build first, and what a
  read freezes.
- [Python API: reading outputs](../../reference/python-api/reads/).
- [Profiling the program](../../explanation/graph-program/#a-graph-that-depends-on-data):
  `xin eval --profile` shows where the rest of its time goes.
