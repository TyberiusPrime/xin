"""Scale: 10 000 samples × (align, count) plus one summary; a glob mutation over all of them."""

import xin

xin.defaults(base="/nix/store/00000000000000000000000000000000-base")
ref = xin.ingest("raw/ref", "ref.txt")
counts: dict[str, xin.Node] = {}
for i in range(10_000):
    s = f"s{i:05}"
    reads = xin.ingest(f"raw/{s}", f"reads/{s}.fq")
    bam = xin.build(f"align/{s}", script=t"aligner {ref} {reads} > out.bam", outputs=["out"])
    counts[s] = xin.build(f"count/{s}", script=t"count {bam} > n.txt")
xin.tree["align/*"].set(cpus=4, memory="8G")
xin.build("summary", script=t"cat {counts:labels} > all.txt")
