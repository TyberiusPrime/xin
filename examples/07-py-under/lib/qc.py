"""A library that declares a subtree. It doesn't know which prefix it is used under, and it
takes the caller's base (D-65): only `/bin/sh` comes from there. Its tools come from its own
flake, which a project can make its own with `xin.follow("nixpkgs", …)` (D-64)."""

import xin
from xin import Node

nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")
sh = xin.with_base(xin.CALLER)  # the base of `with xin.under(…, base=…)` where qc() is called


def qc(reads: Node) -> Node:
    # An absolute id: one node however often the library is used.
    coreutils = sh.nix("/qc/tools/coreutils", flake=nixpkgs, attr="coreutils")
    counts = sh.build("count", script=t"wc -l < {reads} > n.txt", path=[coreutils])
    sh.tree["*"].set(memory="1G")  # relative to the prefix: this subtree only
    return sh.build("summary", script=t"echo lines: $(cat {counts}/n.txt) > summary.txt", path=[coreutils])
