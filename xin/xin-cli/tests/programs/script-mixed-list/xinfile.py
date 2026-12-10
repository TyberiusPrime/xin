import xin

sh = xin.with_base("/nix/store/00000000000000000000000000000000-base")
a = sh.build("a", script=t"echo a > n.txt")
# A list of nodes, or of `.path()`s, is fine; mixed with plain values it is an error.
sh.build("bad", script=t"cat {[a, 'x']} > all")
