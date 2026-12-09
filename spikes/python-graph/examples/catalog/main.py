"""A catalog used under two prefixes and from the top level: each tool is one node. Only
what the default result tree reaches is built."""

import xin

xin.use("lib/tools.py")
xin.use("lib/count.py")
import count
import tools


NIXPKGS = "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b"
xin = xin.with_base(tools.base())

counts = []
for name in ["a", "b"]:
    reads = xin.reference(f"raw/{name}", f"data/{name}.fq")
    with xin.under(f"count/{name}", base=tools.base()):
        counts.append(count.count(reads))

gawk = tools.tool("gawk")  # the same node as inside `under`
total = xin.build(
    "total",
    script=t"echo awk '{{s += $1}} END {{print s}}' {[x.path('n.txt') for x in counts]} > total.txt",
    path=[gawk],
)

# Declared, but nothing the default tree reaches uses them: never built (D-60).
for attr in ["gnused", "ripgrep"]:
    tools.tool(attr)

# counts = xin.results("/results/counts").add_jobs(xin.tree["count/*/count"])
#
xin.build("count/shu/count", script=t"""cat $XIN_INPUTS""")

perl = tools.tool("perl").path("bin/perl")
j = xin.build(
    "envX",
    script=xin.ingest("env.sh"),
    path=[tools.tool("jq", "bin"), tools.tool("perl")],
    export="env",
    inputs={"raw": xin.node("raw/a")},
)


python = tools.tool("python3").builder("bin/python", base=tools.base())
python.build(
    "pytest",
    script=t"""
             import sys
             data = open(sys.argv[0]).read()
             open("out.py",'w').write(data)

             file_A = '{xin.node("raw/a")}'
             """,
)
#
xin.export("default", total, xin.tree["count/*/count"])
xin.export("tools", tools.tool("ripgrep"))
# xin.export("env", j)
# xin.default(xin.results("/results/all", {"total.txt": total / "total.txt", "counts": counts}))
