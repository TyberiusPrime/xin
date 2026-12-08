# A path inside an output can't leave it.
import xin

tools = xin.nix("tools/perl", flake="nixpkgs", attr="perl^out")
xin.build("a", script=t"{tools.path('../other/bin/perl')} -v > v")
