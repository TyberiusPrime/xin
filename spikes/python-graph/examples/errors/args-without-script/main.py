import xin

data = xin.ingest("data.tsv")
xin.build("x", base=data, argv=["true"], args=t"{data}")
