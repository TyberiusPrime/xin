"""Not an error, a warning: a tool function with a relative id, called inside mounts."""

import xin

NIXPKGS = "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b"


def gawk() -> xin.Node:
    return xin.nix("tools/gawk", flake=NIXPKGS, attr="gawk")  # no leading `/`


for name in ["a", "b"]:
    with xin.mount(f"qc/{name}"):
        xin.build("count", script=t"awk 'END {{print NR}}' /dev/null > n.txt", path=[gawk()])
