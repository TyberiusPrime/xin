import xin

xin.build("align", script=t"echo a > f", export=True)
xin.build("align/s1", script=t"echo b > f")
xin.export("default", "align/s1")  # inside the exported job `align`
