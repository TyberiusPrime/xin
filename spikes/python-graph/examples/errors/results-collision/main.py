import xin

a = xin.build("a", script=t"echo a > f")
b = xin.build("b", script=t"echo b > f")
qc = xin.results("/results/qc").add("summary", a)
qc.add("summary/b.txt", b / "f")  # inside the entry `summary`
