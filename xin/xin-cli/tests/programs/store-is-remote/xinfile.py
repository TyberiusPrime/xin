import xin

sh = xin.with_base("/nix/store/00000000000000000000000000000000-base")
xin.project.remote("cache", "https://xin.example.org", keys=["cache:AAAA"])
sh.build("a", script=t"echo a > a", store="cache")
