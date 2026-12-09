import xin

data = xin.ingest("data.tsv")
xin.build("x", base=data, script=t"wc -l < {data} > n")
# args belong to a script: set them together.
xin.tree["x"].set(args=t"{data}")
