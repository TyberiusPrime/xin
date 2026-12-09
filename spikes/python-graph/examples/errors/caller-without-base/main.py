import xin

# (as if in a library) takes the caller's base
sh = xin.with_base(xin.CALLER)
data = xin.ingest("data.tsv")
with xin.under("qc"):  # no base=
    sh.build("count", script=t"wc -l < {data} > n")
