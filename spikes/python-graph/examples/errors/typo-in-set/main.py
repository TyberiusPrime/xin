import xin

xin.build("a", script=t"true")
xin.tree["a"].set(scirpt=t"false")  # pyright reports this too: `set` takes Fields
