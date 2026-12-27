import xin

fine = xin.literal("fine", "x")
stray = xin.build("stray", script=t"true", base=fine, store="lap")
baseless = xin.build("baseless", script=t"true")


async def main():
    ok, bad = xin.read(fine), xin.read(stray)
    try:
        await bad
    except xin.XinError as e:
        print(e)
    assert await ok == "x"
    await xin.read(baseless)
