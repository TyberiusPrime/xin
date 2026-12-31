"""A pipeline library: it uses tools from the catalog and is used once per sample, under its own
prefix. Its job has no base: `under(base=)` gives it one."""

import xin

xin.use("lib/tools.py")
import tools


def count(reads: xin.Node) -> xin.Node:
    gawk = tools.tool("gawk")
    return xin.build("count", script=t"awk 'END {{print NR}}' {reads} > n.txt", path=[gawk])
