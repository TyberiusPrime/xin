"""Counts the data rows of a TSV: `count.py <table> <out>`. A plain script: xin substitutes
nothing in it, so it runs (and lints) outside xin the same way."""

import sys

table, out = sys.argv[1], sys.argv[2]
with open(table) as f, open(out, "w") as o:
    print(sum(1 for _ in f) - 1, file=o)
