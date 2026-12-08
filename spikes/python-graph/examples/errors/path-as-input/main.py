# `node.path(...)` is a path for scripts; an input is always a whole output.
import xin

tools = xin.nix("tools/perl", flake="nixpkgs", attr="perl^out")
xin.build("a", inputs={"perl": tools.path("bin/perl")}, script=t"$in_perl -v > v")
