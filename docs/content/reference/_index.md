---
title: Reference
weight: 30
bookCollapseSection: true
---

# Reference

The facts, to look up.

- [Command line](cli/): every command and option (generated from `xin --help`).
- [UI](ui/): documentation on the interactive UIs
- [Python API](python-api/): the `xin` package for `xinfile.py`, a page per topic (generated from its source).
- [Graph format](graph-format/): `xin.json`, the graph the program writes, or that you write
  yourself.
- [The job's environment](job-environment/): what a job sees when it runs.
- [Project files and names](project/): the files of a project, job ids, snapshot names, job
  states, environment variables.
- [Store layout](store-layout/): what's where in a store.
- [Interaction with other software](other-software/): what other programs need to work with
  xin's files (sshfs, …).

Two pages are generated: after changing the CLI or the `xin` package, run
`python3 docs/gen_reference.py path/to/xin`.
