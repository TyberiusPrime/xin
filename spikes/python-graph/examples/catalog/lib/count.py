"""A pipeline library: it uses tools from the catalog and is used once per sample, under its own prefix."""

import xin

xin.use("lib/tools.py")
import tools


def count(reads: xin.Node) -> xin.Node:
    gawk = tools.tool("gawk")
    return xin.build("count", script=t"awk 'END {{print NR}}' {reads} > n.txt", path=[gawk],
                     base = xin.CALLER

                     )
