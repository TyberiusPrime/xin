import xin

lib = xin.ingest("lib", "lib/pkg", export=True)
xin.use(lib, name="tool")
import tool

xin.use(xin.node("lib"), name="tool")  # the same, by its id
assert xin.use(tool.HELPER).name == "helper"
import helper

assert helper.X == 1
