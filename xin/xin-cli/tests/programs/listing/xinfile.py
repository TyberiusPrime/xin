"""Not an error: data comes in as a node, listings are sorted (D-67)."""

import xin

sh = xin.with_base("/nix/store/00000000000000000000000000000000-base")


async def main() -> None:
    data = xin.ingest("data")
    for name in await xin.read_dir(data, suffix=".tsv"):
        rows = await xin.read_tsv(data, name)
        sh.build(f"n/{name.removesuffix('.tsv')}", script=t"echo {len(rows)} > n.txt")
