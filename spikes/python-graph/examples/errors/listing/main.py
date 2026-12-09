"""Not an error: listings are sorted, and the files read show up in 'made from'."""

import xin

sh = xin.with_base("/nix/store/00000000000000000000000000000000-base")
for name in xin.ls("data", suffix=".tsv"):
    rows = xin.read_tsv(f"data/{name}")
    sh.build(f"n/{name.removesuffix('.tsv')}", script=t"echo {len(rows)} > n.txt")
