# 02: tools from Nix

- `tools/python`: a Python with numpy, from an `expr` on a pinned nixpkgs.
- `tools/jq`: `attr: "jq^bin"` (jq has several outputs; a nix node must select exactly one).
- `summary` runs `scripts/summarize.py` (ingested like data, so editing it rebuilds) with
  `path: ["python"]`.
- `mean` gets `jq` on its `PATH`, but not python: only the inputs listed in `path` are,
  and only their closures are mounted. See `xin-results/mean/tools.txt`.
- `results`: the default tree (D-60), what `xin-results/` shows: one file out of `summary`'s
  output and all of `mean`'s.

```sh
xin build
cat xin-results/summary.json xin-results/mean/*.txt
xin lock list                   # the pinned flake and store paths
```

Try: add `ps.scipy` to the python expression. `tools/python` resolves to a new store path,
`summary` rebuilds, and if its output is unchanged, `mean` stays cached.
