import xin

xin.build("a/one", script=t"true", cpus=1)
xin.tree["a/*"].set(cpus=4)
xin.tree["*/one"].set(cpus=2)
