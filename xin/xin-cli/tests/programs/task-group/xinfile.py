import asyncio

import xin


async def declare(n):
    if n == 1:
        xin.project.store("lab")
    raise ValueError(f"bad {n}")


async def main():
    async with asyncio.TaskGroup() as tg:
        for n in range(2):
            tg.create_task(declare(n))
