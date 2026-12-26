"""A tool catalog: one function per tool. Nothing is declared until a function is called, and
calling one again returns the same node; inside an `under`, one below its prefix, with the same recipe."""

import xin

nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")


def tool(attr: str, output: str = "out") -> xin.Node:
    """Any package of the pinned nixpkgs, as `tools/<attr>`: its main output (`^out`), since a
    nix node must select one store path and many packages also have `man`, `doc`, …"""
    return nixpkgs.pkg(f"{attr}^{output}", id=f"tools/{attr}")


def base() -> xin.Node:
    return nixpkgs.expr(
        "tools/base",
        'pkgs: pkgs.buildEnv { name = "xin-base"; paths = [ pkgs.bashInteractive pkgs.coreutils ]; }',
    )
