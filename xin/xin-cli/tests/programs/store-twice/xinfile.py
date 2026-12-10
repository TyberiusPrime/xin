import xin

xin.store("lab", "/data/xin/lab")
xin.store("lab", "/data/xin/lab")  # the same again: fine (a library may declare it too)
xin.store("lab", "/scratch/xin/lab")
