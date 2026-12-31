---
title: The sandbox
weight: 20
---

# The sandbox

The input hash of a job claims to capture everything that determines its result. That's only
true if the job can't reach anything else. So every job runs in a sandbox (bubblewrap) that
gives it its inputs, its tools, an empty output directory, and nothing more.

## No network, ever

A job that could download would have an input that isn't in its hash: whatever the server
sent that day. So build jobs have no network, and there's no switch to give it to them.

Downloads are a separate kind of node, `fetch`, done by xin itself and checked against a hash.
For computations that really need the network, there's `netbuild`: it runs user code with the
network, but is identified by its *output* and pinned on first run, so what it got is fixed
from then on. The impurity is explicit, and contained.

What needs something of the machine itself, such as a GPU, is an
[`impure`](../../how-to/impure-jobs/) job. It declares the holes in its sandbox (`host_paths`, `host_env`,
`network`), and runs only where the command line names it: a library may declare such a job, but only you
decide that it runs. What it got is in the run's record, and its result is filed under its
exact inputs, script and tools. A result made elsewhere, on a cluster say, is filed the same way.

## Nothing ambient

Nothing of your system is visible: not your tools, not your home directory, not your
environment variables. Every job names its *base environment* (a shell and core tools from
Nix), and its other tools explicitly. There's no project-wide default base, so a library's
jobs always run on the base the library chose.

That's tedious once, and saves you from the classic: a pipeline that works on your machine
because of something installed there, and nowhere else.

## The person and the machine don't leak in

Many tools write who ran them and when: tar records owners, compilers write timestamps,
locales change sort order. The sandbox fixes all of that: every job runs as the same user,
with the same umask, time zone, locale and `SOURCE_DATE_EPOCH`. Two people building the same
job get the same bytes.

Paths too: a job sees its inputs through relative paths, so tools that write their input paths
into the output (BAM headers do) write the same thing everywhere. An absolute path of the
sandbox found in an output fails the job, because it would make the output depend on where it
was built.

## Limits

Each job runs in its own cgroup, with its CPUs, memory and process count limited. xin refuses
to run without it: a job that silently eats all memory, or a measurement of memory use that
includes other processes, is worse than an error. The limits are what make the estimates xin
learns (time, peak memory) trustworthy.

## When a job fails

Its outputs are kept, and `xin job enter` rebuilds its sandbox around them, so you can look
at exactly what the job saw. The sandbox is reproducible enough to be reconstructed later.
