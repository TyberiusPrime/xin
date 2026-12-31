import xin

# (as if in a library) leaves the base to its user
data = xin.ingest("data.tsv")
with xin.under("qc"):  # no base=
    xin.build("count", script=t"wc -l < {data} > n")
