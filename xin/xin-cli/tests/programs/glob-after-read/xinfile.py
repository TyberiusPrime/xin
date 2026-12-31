import xin


async def main() -> None:
    samples = xin.ingest("raw/samples", "data.tsv")
    await xin.read(samples, "")
    xin.tree["raw/*"].set(path="other.tsv")  # a glob: found when the tree is resolved
