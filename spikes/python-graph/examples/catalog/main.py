"""A catalog used under two prefixes and from the top level: each tool is one node. Only
what the default result tree reaches is built."""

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
total = xin.build(
    "total",
    script=t"awk '{{s += $1}} END {{print s}}' {xin.node('count/a/count')}/n.txt {xin.node('count/b/count')}/n.txt > total.txt",
    path=[gawk],
)

# Declared, but nothing the default tree reaches uses them: never built (D-60).
for attr in ["gnused", "ripgrep"]:
    tools.tool(attr)

#counts = xin.results("/results/counts").add_jobs(xin.tree["count/*/count"])
#
xin.build("count/shu/count",
          script = t'''cat $XIN_INPUTS'''
          )

#perl = tools.tool("perl").path("bin/perl")
perl = xin.nix(f"/tools/perl", flake=tools.NIXPKGS, attr='perl')
xin.build('env', script = t'''
env | {perl} -pe 's~/~:~g'
''')
#
xin.export("default", total, xin.tree["count/*/count"])
xin.export("tools", tools.tool("ripgrep"))
# xin.default(xin.results("/results/all", {"total.txt": total / "total.txt", "counts": counts}))
