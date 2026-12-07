import xin

a = xin.build("a", script=t"echo a > f")
xin.default(xin.results("/results/one", {"a": a}))
xin.default(xin.results("/results/two", {"a": a}))
