"""A library that declares a subtree. It doesn't know which prefix it is used under, and it
binds the base its scripts are written for (D-16): the caller's can't leak in."""

import xin
from xin import Node

# The library's own pin; a project can make it its own with `xin.follow("nixpkgs", …)` (D-64).
NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")
# An absolute id: one node however often the library is used. The same declaration as the
# project's own base, so it is the same node; a different one would be an error naming both.
sh = xin.with_base(
    xin.nix(
        "/tools/base",
        flake=NIXPKGS,
        expr='pkgs: pkgs.buildEnv { name = "xin-base"; paths = [ pkgs.bashInteractive pkgs.coreutils ]; }',
    )
)


def qc(reads: Node) -> Node:
    counts = sh.build("count", script=t"wc -l < {reads} > n.txt")
    sh.tree["*"].set(memory="1G")  # relative to the prefix: this subtree only
    return sh.build("summary", script=t"echo lines: $(cat {counts}/n.txt) > summary.txt")
