import functools

import xin


async def declare(id):
    xin.literal(id, await xin.read(xin.literal("text", "x")), export=True)


main = functools.partial(declare, "a")
