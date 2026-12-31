---
title: The graph program
weight: 40
---

# The graph program

## It declares; it doesn't run

`xinfile.py` doesn't run your analysis. It runs first, declares nodes, and when it's done the
result is a graph: a JSON document, `xin.json`. xin then decides what to run.

That split is what makes the rest possible. The graph can be compared with the last one, so
xin knows which jobs changed before running any. The jobs in it that nothing asked for aren't
built. And anything that writes the JSON format can drive xin: Python is the convenient way,
not the only one.

## Python in a box

The program runs in its own sandbox: an embedded Python, the standard library without the parts
that reach outside (files, network, processes), and nothing else. Your program can't read
a file directly or call a server, because then the graph would depend on something xin
doesn't know about. Even `random` is seeded the same way every time.

It can read *through nodes*: `await xin.read(node)`, `xin.read_tsv`, `xin.read_dir`. Those are
inputs xin tracks: an ingested sample sheet, a referenced directory, a job's output. The
snapshot records the program and every module it loaded, so a graph can always be traced back
to the code that made it.

## A graph that depends on data

Often the shape of the analysis depends on the data: one job per sample in a sample sheet, per
chromosome in an index, per cluster a job found. In `async def main()`, the program can await
reads. A read of a job's output builds that job first (*IFD*, for "import from derivation", as
Nix calls it), then the program goes on with the content.

When the program waits (no task can go on), all the reads asked since it last waited are sent
together, and their jobs build in parallel, in one build that runs beside the program. Each read
is answered as soon as its own job is done: the code that waited for it goes on while the rest
build, and what it asks next joins the same build. A job that fails ends the program right
away. After a read, the node read and what it depends on can't be changed any more: the graph
would no longer match what was read.

Under `xin watch`, the program runs again when it or one of its modules changes, or a source it
depended on: a file it read, or one that a job it read needs. A file that only other jobs use (the
text of a manuscript, say) starts those jobs at once, without running the program. The same
goes for pins changed in `xin.lock` (by `xin lock update`, say). After a run that failed, any
of these changes runs it again.

Keep the builds for reads short: the program waits for them. Under `xin watch`, a save of any of
these files while the program runs stops it (the jobs building for its
reads are cancelled, as by Ctrl-C) and runs it again, so a slow job behind a read is started
over on every save. A file the program reads that changed after it read it is a change too, even
when the program read it for the first time: the program runs again when it is done.

Don't wait for one read at a time, either. [Keep the program from waiting on
reads](../../how-to/waiting-for-reads/) shows how to ask many at once and run chains side by
side.

A program that takes long to run (it runs on every build) can be profiled: `xin eval
--profile` (or `xin build --profile`) runs it under Python's profiler, shows your functions by the time they took with
what they call, and everything by its own time, and writes the statistics to
`.xin/profile.pstats` (for `snakeviz` or `python -m pstats`). A library function called in a
loop that declares the same nodes each time is a common find: keep its result.

## Declaring is idempotent

Declaring a job id again with the same arguments returns the same node; with other arguments,
it's an error that shows the difference. So a library offers nodes through functions that can
be called from anywhere, and a tool used in ten places is one node.

## Changing what was declared

A project often needs to adjust what a library declared: more memory here, a tracing switch
there. `set` changes fields of a node or of every node a pattern matches, whenever they're
declared. `under` does the same for everything declared inside its block: one use of a library.

Who wins follows from who asks, not from the order or a flag: a change wins over the
declaration, the project over its libraries, one named job over a pattern, and that over a whole
`under`. Whoever uses the
code has the last word, because only they know what it is used for. Where that doesn't settle
it, xin asks: two different values are an error that names both places. And because a change
far away is hard to see, `xin job show` names the line behind every changed field.

`replace` swaps a node for another one in the jobs it is called on, and only there. xin never
copies a job to do that: a shared environment with the old tool inside stays as it is, and a
warning says so.

So a library's choices, its base included, are defaults. A library doesn't have to foresee what a
project will want to change, and it can also choose nothing: a job without a base asks for one
from whoever uses it.

To have both, the old and the new, say so with `clone`: it makes a second job, or a second group of
jobs, under an id you choose. So a copy always has a name you can see in the program.

## Composition is Python's job

How does a project combine libraries, pick tool versions, configure options? With functions,
arguments and modules: what Python already has. xin adds `under` (a prefix, and changes for one use of a library),
`follow` (one revision of a flake for all) and exports, and stays out of the rest. A
configuration language of its own would be one more thing to learn and would never be as good
as the language around it.
