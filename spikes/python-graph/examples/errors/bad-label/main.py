import xin

samples = xin.ingest("raw/samples", "data.tsv")
xin.build("a", script=t"cat {xin.node('raw/samples')}", inputs={"x": {"bad/label": samples}})
