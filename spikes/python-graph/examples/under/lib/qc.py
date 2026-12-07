"""A library that declares a subtree. It doesn't know which prefix it is used under."""

import xin
from xin import Node


def qc(reads: Node) -> Node:
    counts = xin.build("count", script=t"wc -l < {reads} > n.txt")
    xin.tree["*"].set(memory="1G")  # relative to the prefix: this subtree only
    return xin.build("summary", script=t"echo lines: $(cat {counts}/n.txt) > summary.txt")
