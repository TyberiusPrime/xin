"""Not an error, a warning: a tool function with a relative id, called inside `under`."""

import xin

NIXPKGS = "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b"
sh = xin.with_base("/nix/store/00000000000000000000000000000000-base")


def gawk() -> xin.Node:
    return xin.nix("tools/gawk", flake=NIXPKGS, attr="gawk")  # no leading `/`


for name in ["a", "b"]:
    with xin.under(f"qc/{name}"):
        sh.build("count", script=t"awk 'END {{print NR}}' /dev/null > n.txt", path=[gawk()])
