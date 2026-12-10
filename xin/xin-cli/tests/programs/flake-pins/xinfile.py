"""Not an error, a warning: two libraries pin flake "nixpkgs" differently (D-64)."""

import xin

# (as if in two libraries)
old = xin.flake("nixpkgs", "github:NixOS/nixpkgs/1111111111111111111111111111111111111111")
new = xin.flake("nixpkgs", "github:NixOS/nixpkgs/2222222222222222222222222222222222222222")
xin.nix("/qc/tools/gawk", flake=old, attr="gawk")
xin.nix("/stats/tools/gawk", flake=new, attr="gawk")
