"""A tool catalog: one function per tool. Nothing is declared until a function is called, and
calling one again (from anywhere, inside any `under`) returns the same node."""

import xin

NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")


def tool(attr: str, output: str = "out") -> xin.Node:
    """Any package of the pinned nixpkgs, as `/tools/<attr>`: its main output (`^out`), since a
    nix node must select one store path and many packages also have `man`, `doc`, …"""
    return xin.nix(f"/tools/{attr}", flake=NIXPKGS, attr=f"{attr}^{output}")


def base() -> xin.Node:
    return xin.nix(
        "/tools/base",
        flake=NIXPKGS,
        expr='pkgs: pkgs.buildEnv { name = "xin-base"; paths = [ pkgs.bashInteractive pkgs.coreutils ]; }',
    )
