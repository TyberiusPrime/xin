"""A library that declares a subtree. It doesn't know which prefix it is used under, and its jobs
have no base: whoever uses it gives one, with `under(base=)`. Only `/bin/sh` comes from there. Its
tools come from its own flake, which a project can make its own with
`xin.project.follow("nixpkgs", …)`, or replace one by one: `coreutils` is a function for that."""

import xin
from xin import Node

nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")


def coreutils() -> Node:
    # Below the prefix like the jobs, and built once however often the library is used.
    return nixpkgs.pkg("coreutils", id="tools/coreutils")


def qc(reads: Node) -> Node:
    with xin.under(path=[coreutils()], memory="1G"):  # no prefix: only for the jobs in here
        counts = xin.build("count", script=t"wc -l < {reads} > n.txt")
        return xin.build("summary", script=t"echo lines: $(cat {counts}/n.txt) > summary.txt")
