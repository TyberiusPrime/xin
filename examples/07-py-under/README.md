# 07: one library under two prefixes

`lib/qc.py` declares a few jobs; `xinfile.py` uses it twice, `with xin.under("qc/a")` and
`"qc/b"`, then changes them: one job by id, all of them by glob (`xin.tree["qc/*/count"]`).
Globs match when the graph is written, so jobs declared later are included. The export `qc`
goes to its own view.

```sh
xin build                  # the default export, into xin-results/
xin build qc               # the export qc, into xin-results-qc/
```
