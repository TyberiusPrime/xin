---
title: Speed up many small Python jobs
weight: 22
---

# Speed up many small Python jobs

When hundreds of Python jobs each start by importing pandas or loading the same index, most
of their time goes into that. A *prelude* does it once:

```python
fast = python.prelude("analysis/prelude", t"""
    import pandas as pd
    index = load_index({index})
""")

for s in samples:
    fast.build(f"analysis/{s}", script=t"""
        df = pd.read_csv({tables[s]})
        …
    """)
```

Each job means "the prelude, then my script", and its result is the same as if it ran that
way. But when several of them are ready, xin runs the prelude once, in a *fork host*, and
forks it for each job: the imports and the loaded data are paid for once.

Only Python builders have preludes. `xin job log analysis/prelude` shows what the prelude
printed.

## Rules for a prelude

A job may run in a fork host or not, and must come out the same. So a prelude must not:

- write files or change the working directory;
- leave threads or processes running when it ends (a fork host refuses to fork with threads
  alive);
- depend on what belongs to one job: its inputs, variables or arguments.

`xin check --cold` runs jobs without their fork host, to compare.
