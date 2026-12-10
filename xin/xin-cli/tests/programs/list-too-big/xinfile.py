import xin

sh = xin.with_base("/nix/store/00000000000000000000000000000000-base")
one = sh.build("one", script=t"echo 1 > n.txt")
many = [one] * 2000
# Too big for $in_many: give the job list_env=False and read $XIN_INPUTS instead (D-71).
sh.build("all", script=t"cat {many} > all.txt")
