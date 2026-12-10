import xin


async def main() -> None:
    samples = xin.ingest("raw/samples", "data.tsv")
    print("rows:", len(xin.lines(await xin.read(samples, ""))))
    samples.set(path="other.tsv")
