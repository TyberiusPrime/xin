import xin


async def main() -> None:
    samples = xin.ingest("raw/samples", "data.tsv")
    print("rows:", len(await xin.read_lines(samples, "")))
    samples.set(path="other.tsv")
