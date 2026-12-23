---
title: FAQ
weight: 50
---

# Frequently asked questions

Short answers to questions that come up, with links to where more is explained.

## Do a job's run time and CPU time include hashing its outputs?

No. The times xin records for a job, which `xin job show` and `xin log` show, cover only the
job's own processes. The run time stops when they exit, and the CPU time counts only what they
used. After that, xin scans, hashes and stores the outputs in its own process, and that time is
in neither number. So a job that writes large outputs can take longer than its recorded time
says.

The live status line during `xin build` includes the hashing. Its clock for a running job
keeps going until the outputs are stored, and its CPU figure counts xin itself as well as the
jobs.

## How do I move a store without losing its hard links?

With `xin store mv`. Files in a store share space through hard links: a job's output that
passes a big file on from its input keeps it as a hard link, not a second copy. `xin store mv`
keeps them, also when it copies the store to another filesystem, where plain `mv` fails half
way (store objects are read-only, so it can't delete the original). It also repairs the links
that lead to the store. [Move a project or a store](../how-to/move/) shows how.
