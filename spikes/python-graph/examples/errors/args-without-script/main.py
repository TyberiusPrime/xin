import xin

data = xin.ingest("data.tsv")
xin.defaults(base=data)
xin.build("x", argv=["true"], args=t"{data}")
