import xin

a = xin.ingest("samples/a", "xinfile.py")
b = xin.ingest("samples/b", "xinfile.py")
samples = [a, b]
xin.build("x", base=a, script=t"cat $@ > out.txt", args=[t"--in={samples}"])
