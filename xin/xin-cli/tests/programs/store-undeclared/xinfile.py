import xin

sh = xin.with_base("/nix/store/00000000000000000000000000000000-base")
xin.project.store("lab", "/data/xin/lab")
sh.build("a", script=t"echo a > a", store="labb")
