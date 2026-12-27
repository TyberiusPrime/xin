import asyncio

import xin


async def sample(id):
    raise ValueError(f"no {id}")


async def main():
    seen = asyncio.create_task(sample("seen"))
    lost = asyncio.create_task(sample("lost"))
    await asyncio.wait([seen, lost])
    assert str(seen.exception()) == "no seen"
    xin.literal("b", "x", export=True)
