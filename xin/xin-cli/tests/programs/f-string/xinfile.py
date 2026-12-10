import xin

samples = xin.ingest("raw/samples", "data.tsv")
xin.build("count", script=f"wc -l < {samples} > n.txt")
