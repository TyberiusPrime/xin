import xin

xin.project.store("lab", "/data/xin/lab")
xin.project.store("lab", "/data/xin/lab")  # the same again: fine (a library may declare it too)
xin.project.store("lab", "/scratch/xin/lab")
