import xin

xin.use("lib/json.py", name="ours")
import ours

assert ours.X == 1
try:
    xin.use("lib/xin")
except xin.XinError as e:
    print(e)
xin.use("lib/json.py")
