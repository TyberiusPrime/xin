"""Rule 5: one library subtree used under two prefixes and mutated; rule 4: glob mutations."""

import xin

xin.use("lib/qc.py")
import qc

NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")

base = xin.nix(
    "tools/base",
    flake=NIXPKGS,
    expr='pkgs: pkgs.buildEnv { name = "xin-base"; paths = [ pkgs.bashInteractive pkgs.coreutils ]; }',
)
sh = xin.with_base(base)  # every build names its base (D-16): bind it once

for name in ["a", "b"]:
    reads = xin.ingest(f"raw/{name}", f"data/{name}.txt")
    with xin.under(f"qc/{name}", base=base):  # qc takes the caller's base (D-65)
        qc.qc(reads)

# Applies to what matches when the tree is resolved, so a later `under` would be included too.
xin.tree["qc/*/count"].set(cpus=2)
# The library set memory for its subtree; changing it again needs override (rule 2).
xin.tree["qc/b/summary"].set(memory="2G", override=True)

# What `xin build` builds and shows (D-61): the report, and each sample's summary, in
# xin-results/ at their job ids. `xin build counts` builds just the counts.
report = sh.build(
    "report",
    script=t"cat {xin.node('qc/a/summary')}/summary.txt {xin.node('qc/b/summary')}/summary.txt > report.txt",
    export=True,
)
xin.export("default", xin.tree["qc/*/summary"])
xin.export("counts", xin.tree["qc/*/count"])
