import asyncio

import xin


async def sample(id):
    await asyncio.sleep(0)
    await asyncio.sleep(0)
    xin.literal(id, "x", export=True)


async def main():
    dropped = asyncio.create_task(sample("dropped"))
    dropped.cancel()
    asyncio.create_task(sample("a"))
