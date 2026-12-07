"""Not an error: listings are sorted, and the files read show up in 'made from'."""

import xin

for name in xin.ls("data", suffix=".tsv"):
    rows = xin.read_tsv(f"data/{name}")
    xin.build(f"n/{name.removesuffix('.tsv')}", script=t"echo {len(rows)} > n.txt")
