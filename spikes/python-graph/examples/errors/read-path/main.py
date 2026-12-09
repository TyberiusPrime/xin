import xin


async def main() -> None:
    rows = await xin.read_tsv("samples.tsv")  # pyright: ignore[reportArgumentType]  # a path, not a node
