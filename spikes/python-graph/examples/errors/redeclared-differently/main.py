import xin

NIXPKGS = "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b"


def samtools() -> xin.Node:
    return xin.nix("/tools/samtools", flake=NIXPKGS, attr="samtools")


samtools()
samtools()  # the same: fine
xin.nix("/tools/samtools", flake=NIXPKGS, attr="samtools_0_1_19")  # another library's idea of samtools
