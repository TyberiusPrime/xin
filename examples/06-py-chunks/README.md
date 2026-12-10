# 06: data IFD in two rounds

The graph's shape depends on what jobs produce: `await xin.read(...)` builds what it reads (an
IFD round, into `xin-results-xin-ifd/`) and the program continues with its content. Here the
groups come from one job, and each group's names from another, so `xin build` shows two IFD
rounds before the build. The awk scripts are raw t-strings: only awk's braces are doubled.

```sh
xin build
xin build                  # the rounds are cached now
```
