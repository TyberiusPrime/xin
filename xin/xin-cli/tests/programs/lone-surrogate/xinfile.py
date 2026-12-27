import xin

name = b"a\xffb".decode(errors="surrogateescape")
print("printed", name)
xin.literal("b", "x", export=True)
raise ValueError(f"raised {name}")
