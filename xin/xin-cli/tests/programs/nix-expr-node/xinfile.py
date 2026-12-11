import xin

data = xin.ingest("data/x")
xin.nix("tools/r", flake="github:NixOS/nixpkgs/1111111111111111111111111111111111111111", expr=t"_: {data}")
