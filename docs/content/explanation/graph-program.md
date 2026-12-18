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

It can read *through nodes*: `await xin.read(node)`, `xin.read_tsv`, `xin.ls`. Those are
inputs xin tracks: an ingested sample sheet, a referenced directory, a job's output. The
snapshot records the program and every module it loaded, so a graph can always be traced back
to the code that made it.

## A graph that depends on data

Often the shape of the analysis depends on the data: one job per sample in a sample sheet, per
chromosome in an index, per cluster a job found. In `async def main()`, the program can await
reads. A read of a job's output builds that job first (an *IFD round*, for "import from
derivation", as Nix calls it), then the program goes on with the content.

All reads made before the program waits are answered in one round, so independent reads build
in parallel. After a read, the node read and what it depends on can't be changed any more: the
graph would no longer match what was read.

Keep IFD rounds short: the program waits for them. Under `xin watch`, a save while one runs
(of the program, its modules, or a file it ingests) stops it (its running jobs are cancelled,
as by Ctrl-C) and runs the program again, so a slow round is started over on every save. A
file the program reads that changed after it read it is a change too, even when the program
read it for the first time: the program runs again when the round is done.

Keep them few, too: each one is a wait. [Keep IFD rounds few](../../how-to/few-ifd-rounds/)
shows how to ask many reads at once.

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
declared. To keep that from turning into action at a distance, a field that was already given
can only be changed with `override=True`, and an error names both places.

## Composition is Python's job

How does a project combine libraries, pick tool versions, configure options? With functions,
arguments and modules: what Python already has. xin adds `under` (prefixes and defaults),
`follow` (one revision of a flake for all) and exports, and stays out of the rest. A
configuration language of its own would be one more thing to learn and would never be as good
as the language around it.
