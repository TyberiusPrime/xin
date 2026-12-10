"""examples/01-pipeline as a Python program."""

import xin

xin.use("stats.py")
import stats

NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")

base = xin.nix(
    "tools/base",
    flake=NIXPKGS,
    expr='pkgs: pkgs.buildEnv { name = "xin-base"; paths = [ pkgs.bashInteractive pkgs.coreutils '
    + "pkgs.diffutils pkgs.gnugrep pkgs.gnused pkgs.gawk pkgs.findutils pkgs.gnutar pkgs.gzip ]; }",
)
sh = xin.with_base(base)  # every build names its base (D-16): bind it once

samples = xin.ingest("raw/samples", "data/samples.tsv")

# A raw t-string: shell's `$` and awk's `\t` need nothing; awk's braces are doubled.
groups = sh.build(
    "groups",
    script=rt"""
        tail -n +2 {samples} | cut -f2 | sort | uniq -c \
          | awk '{{print $2"\t"$1}}' > counts.tsv
    """,
)

means = stats.means("means", samples, digits=2)
stats.report("report", [("group sizes", groups), ("means", means)])


sh.build("test", script=t"echo 'hello' >hello.txt")
