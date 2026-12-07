"""A catalog used under two prefixes and from the top level: each tool is one node."""

import xin

xin.use("lib/tools.py")
xin.use("lib/count.py")
import count
import tools

xin.defaults(base=tools.base())

for name in ["a", "b"]:
    reads = xin.ingest(f"raw/{name}", f"data/{name}.fq")
    with xin.under(f"count/{name}"):
        count.count(reads)

gawk = tools.tool("gawk")  # the same node as inside `under`
xin.build(
    "total",
    script=t"awk '{{s += $1}} END {{print s}}' {xin.node('count/a/count')}/n.txt {xin.node('count/b/count')}/n.txt > total.txt",
    path=[gawk],
)
