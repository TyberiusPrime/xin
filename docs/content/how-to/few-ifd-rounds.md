---
title: Keep IFD rounds few
weight: 24
---

# Keep IFD rounds few

A read of a job's output (`await xin.read(…)`, `xin.read_tsv`, `xin.ls`, a nix node's
`.version`) builds that job first, in an *IFD round*. The program waits until the round is done.
Rounds run one after the other, so a program with twenty rounds waits twenty times, even when
every job in them is cached. Under `xin watch` that wait comes back on every save.

The rule behind all of this: **a round starts only when nothing in the program can go on without
an answer, and it answers every read asked so far.** So ask everything you can before you
await anything.

## See how many rounds you have

Each round prints a line, and the program's end prints a total:

```console
$ xin build
--- IFD round 1: building ref/index
    IFD round 1: 0.31s
--- IFD round 2: building qc/s1
    IFD round 2: 0.12s
…
    14 IFD rounds: 3.80s, of 4.10s for the program
```

A round that builds the jobs of one sample at a time, round after round, means the reads were
asked one at a time.

Reads of `xin.ingest` and `xin.reference` nodes don't count: xin reads those files where they
are, with no round. Only reads of builds, fetches and nix nodes do.

## Ask first, await later

A read is asked when you call it, not when you await it. This loop takes one round per sample:

```python
for s in samples:
    n = int(await xin.read(counts[s], "n.txt"))   # waits here, every time
    declare_more(s, n)
```

This one takes one round for all of them:

```python
reads = {s: xin.read(counts[s], "n.txt") for s in samples}   # all asked now
for s, r in reads.items():
    declare_more(s, int(await r))                           # the first await runs one round
```

The first `await` starts the round, and the round answers every read in `reads`. The later
awaits have their answer already. A read never awaited is a warning when the program ends: its
answer is lost.

`asyncio.gather` does the same, if you prefer it:

```python
ns = await asyncio.gather(*(xin.read(counts[s], "n.txt") for s in samples))
```

## Run chains side by side

Often a read leads to another read: list a directory, then read a file in it; get an
environment, then read something it built. Each step of a chain is a round, and that can't be
avoided. But the chains of different samples don't have to wait for each other. Write one
chain as an `async def`, and run them all with `asyncio.gather`:

```python
async def sample(s: str) -> None:
    files = await xin.ls(demux[s], suffix=".fq.gz")          # round 1, for every sample
    stats = sh.build(f"stats/{s}", script=t"…")
    n = int(await xin.read(stats, "reads.txt"))               # round 2, for every sample
    if n > 1_000_000:
        sh.build(f"deep/{s}", script=t"…")

async def main() -> None:
    await asyncio.gather(*(sample(s) for s in samples))
```

Each `sample` runs until it waits for a read. When all of them wait, one round answers them all.
The program takes as many rounds as the longest chain (two here), not the sum over the samples.

`asyncio.create_task(sample(s))` works too, for a coroutine like `sample(s)`. A read itself
isn't a coroutine: pass reads to `gather` or await them, but don't give them to `create_task`.

## Libraries: let the caller gather

The same applies to functions from libraries. Every `await lib.something(…)` that reads is a
round, and awaiting them one after another adds those rounds up. xinkit's `UV2Nix.env` reads the
interpreter's version, for example, so

```python
a = await py.env("2025-10-30", ["pandas"], name="py/a")
b = await py.env("2025-10-30", ["polars"], name="py/b")
```

takes two rounds where one would do:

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
  def genome_size(genome: xin.Node) -> xin.Read[str]:
      return xin.read(genome, "size.txt")

  size = int(await genome_size(g))
  ```

  Don't cache an `async def` like this: a coroutine can be awaited only once.

## Read less

The cheapest round is the one you don't need:

- **Read only what shapes the graph.** If a value only goes into a script, pass the node as
  an input (`{counts}` in the t-string) and let the job read the file. The program needs to
  read only what decides which jobs exist or what their arguments are.
- **Read one summary, not many files.** Fifty reads gathered are one round, but a job that
  writes one table of what you need is one read, and the table is in the results to look at.
- **Read the sample sheet, not the samples.** An ingested or referenced file needs no round.
  Data that a job produces does.
- **`xin.use` of a node is a round of its own**, right where it is called: it has to build the
  code before Python can import it. Put such calls at the top of the program, not in a loop.

## Related

- [The graph program](../../explanation/graph-program/): why reads build first, and what a
  read freezes.
- [Python API: reading outputs](../../reference/python-api/#read).
- [Profiling the program](../../explanation/graph-program/#a-graph-that-depends-on-data):
  `xin eval --profile` shows where the rest of its time goes.
