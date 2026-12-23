import xin

NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/1111111111111111111111111111111111111111")
xin.nix("/tools/gawk", flake=NIXPKGS, attr="gawk")
xin.project.follow("nixpgks", "github:NixOS/nixpkgs/2222222222222222222222222222222222222222")
