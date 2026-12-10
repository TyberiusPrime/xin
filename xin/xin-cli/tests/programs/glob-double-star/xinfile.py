import xin

sh = xin.with_base("/nix/store/00000000000000000000000000000000-base")
sh.build("qc2/x", script=t"echo x > x")
xin.tree["qc**"].set(cpus=2)  # `**` only as a whole segment: qc*/** or qc/**
