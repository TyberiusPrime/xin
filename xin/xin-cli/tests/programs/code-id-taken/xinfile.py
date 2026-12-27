import xin

base = xin.literal("base", "b")
xin.literal("code/helper", "something else")
code = xin.use("lib/helper.py")
xin.build("j", script=t"cat {code}", base=base, export=True)
