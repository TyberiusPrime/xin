import xin

data = xin.ingest("data.tsv")
xin.build("x", base=data, script=t"true", cpu="zen9")
