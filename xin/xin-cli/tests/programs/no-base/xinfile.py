import xin

data = xin.ingest("data.tsv")
# Every build names its base (D-16): there is no project-wide default.
xin.build("count", script=t"wc -l < {data} > n")
