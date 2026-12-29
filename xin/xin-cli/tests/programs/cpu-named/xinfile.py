import typing

import xin
from xin import _core

data = xin.ingest("data.tsv")
# Every name the type has, the graph knows.
names = typing.get_args(typing.get_type_hints(_core.RecipeFields)["cpu"])
for name in names:
    xin.build(f"x/{name}", base=data, script=t"true", cpu=name)
xin.build("y", base=data, script=t"true")
xin.tree["y"].set(cpu=names[0])
xin.netbuild("z", base=data, script=t"true", cpu=names[0])
