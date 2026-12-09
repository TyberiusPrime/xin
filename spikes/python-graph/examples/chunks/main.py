"""IFD: the graph's shape depends on what jobs produce (port of the Rune spike's chunks)."""

import asyncio

import xin
from xin import Node

NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")


base = xin.nix(
    "tools/base",
    flake=NIXPKGS,
    expr='pkgs: pkgs.buildEnv { name = "xin-base"; '
    + "paths = [ pkgs.bashInteractive pkgs.coreutils pkgs.gnugrep pkgs.gawk ]; }",
)
sh = xin.with_base(base)  # every build names its base (D-16): bind it once


async def main() -> None:
    samples = xin.ingest("raw/samples", "data/samples.tsv")

    groups = sh.build("list/groups", script=t"tail -n +2 {samples} | cut -f2 | sort -u > groups.txt")
    names = sh.build("list/names", script=t"tail -n +2 {samples} | cut -f1 > names.txt")

    # Two independent reads: one IFD round builds both.
    per_group, per_sample = await asyncio.gather(by_group(samples, groups), by_sample(samples, names))

    # Round two: which groups have at least 3 samples? One read per group, all in one round.
    counts = await asyncio.gather(*(count(g, job) for g, job in per_group))
    big = {g: job for g, job, n in counts if n >= 3}

    sh.build(
        "summary",
        script=t"""
            echo {big:labels} > big.txt
            for s in {per_sample}; do cat $s/value.txt; done > all.txt
        """,
    )


async def by_group(samples: Node, groups: Node) -> list[tuple[str, Node]]:
    gs = xin.lines(await xin.read(groups, "groups.txt"))
    # {g:env}: the value goes through the environment, quoted for sh.
    return [
        (g, sh.build(f"group/{g}", script=rt"awk -F'\t' -v g={g:env} '$2 == g' {samples} > rows.tsv"))
        for g in gs
    ]


async def by_sample(samples: Node, names: Node) -> list[Node]:
    ns = xin.lines(await xin.read(names, "names.txt"))
    # {n}: the value is inserted as text, as in Nix.
    return [sh.build(f"sample/{n}", script=t'grep -w "^{n}" {samples} | cut -f3 > value.txt') for n in ns]


async def count(g: str, job: Node) -> tuple[str, Node, int]:
    rows = xin.lines(await xin.read(job, "rows.tsv"))
    return g, job, len(rows)
