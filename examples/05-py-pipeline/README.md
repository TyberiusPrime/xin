# 05: the pipeline as a graph program

`01-pipeline` written in Python (`xinfile.py`): an ingest, a nix base, builds, and a
helper module loaded with `xin.use("stats.py")`.

```sh
xin build                  # runs xinfile.py, writes xin.json, builds the default export
xin eval                   # only runs the program: compare xin.json with ../01-pipeline/xin.json
xin watch                  # edit xinfile.py or stats.py: a new version on every save
```
