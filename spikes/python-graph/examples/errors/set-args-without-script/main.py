import xin

data = xin.ingest("data.tsv")
xin.defaults(base=data)
xin.build("x", script=t"wc -l < {data} > n")
# args belong to a script: set them together.
xin.tree["x"].set(args=t"{data}")
