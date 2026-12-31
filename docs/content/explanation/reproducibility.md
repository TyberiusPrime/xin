---
title: Reproducibility
weight: 70
---

# Reproducibility

The sandbox removes the usual reasons a job gives different results on different machines.
What's left is in the job itself: timestamps written into files, an unseeded random number
generator, output whose order depends on threads, the last bits of numbers, which can depend on
the CPU, file names listed in the order the file system gives them.

## The first result wins

When the same input hash produces different outputs on two runs, xin keeps the first as *the*
result, and records the other. It doesn't pick silently and move on: it's a *conflict*, and
the jobs that use the result wait until it's resolved. The rest of the graph goes on. The first
result may be a remote's: if its files can't be downloaded and the job runs again here, it has
to give the same.

Why block? Because a result that changes from run to run defeats everything else. Early cutoff
stops working downstream of it. A shared store or a server would give different projects
different answers to the same question. And a paper's numbers would depend on which run
happened to finish first.

There's no switch to declare a job nondeterministic. The fix is in the job: seed the
generator, sort the output, use the tool's option for reproducible output. The new recipe gets
a new input hash, and a clean start.

## Checking on purpose

Conflicts show up whenever a job happens to run twice. `xin check` runs jobs again on purpose,
starting with the jobs checked least, and records how often each result was reproduced. It can
change the CPU count between runs to catch results that depend on it, show the job another CPU
(numerical libraries choose their code by it, and round differently), or run jobs without
their fork host. A job whose result depends on the CPU can name the one it sees (`cpu=`).

Downloads and netbuilds are checked differently: what the network gives can change without
the job being at fault. A difference there is reported, and the pin stays. An [impure job](../../how-to/impure-jobs/) can't be
checked at all, and a check says so.
