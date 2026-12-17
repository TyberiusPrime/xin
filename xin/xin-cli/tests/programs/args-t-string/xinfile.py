import xin

data = xin.ingest("data", "xinfile.py")
xin.build("x", base=data, script=t"cat $1 > out.txt", args=t"{data}")
