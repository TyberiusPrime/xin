---
title: Find inputs a job doesn't use
weight: 31
---

# Find inputs a job doesn't use

A job reruns whenever any of its inputs changes, also one it doesn't read. To find those,
trace it:

```python
xin.node("report").set(trace=True)
# or for many: xin.tree["align/*"].set(trace=True)
```

Switching tracing on runs a built job once more, to trace it. Then:

```console
$ xin job accessed report
$ xin job accessed report --paths    # which paths, too
```

It lists, per input, what the job opened or executed, and what it only looked at (a `stat`,
or a path that didn't exist). An input with nothing opened may be unneeded: take it out of the
job and its reruns stop.

Tracing slows a job down a little. Switch it off when you're done.
