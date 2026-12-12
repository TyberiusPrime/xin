---
title: Explanation
weight: 40
bookCollapseSection: true
---

# Explanation

Why xin works the way it does. Read these to understand xin, not to get a task done: they
explain the ideas and the trade-offs behind them.

- [Identity by content](identity/): two hashes, early cutoff, and what a job id is for.
- [The sandbox](sandbox/): why jobs see nothing but their inputs.
- [Pins and the lock file](locks/): trust on first use, and why pins aren't in your program.
- [The graph program](graph-program/): Python that declares, and a graph that can depend on
  data.
- [Stores](stores/): one per project, shared ones, servers, and how they combine.
- [Snapshots and history](history/): every build kept, and what garbage collection may take.
- [Reproducibility](reproducibility/): when the same job gives different results.
- [Why Python](language-choice/): the languages considered for the graph.

The full reasoning, decision by decision, is in the design document, `docs/design.md` in
xin's repository.
