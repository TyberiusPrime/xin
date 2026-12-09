"""Builders (D-63): scripts in Python and Perl, inline or as files."""

import xin

NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")

base = xin.nix(
    "tools/base",
    flake=NIXPKGS,
    expr='pkgs: pkgs.buildEnv { name = "xin-base"; paths = [ pkgs.bashInteractive pkgs.coreutils pkgs.gnused ]; }',
)
sh = xin.with_base(base)  # shell scripts; the builders below get the same base

py = sh.builder(xin.nix("tools/python", flake=NIXPKGS, attr="python3"), "bin/python3")
perl = xin.nix("tools/perl", flake=NIXPKGS, attr="perl^out").builder("bin/perl", base=base)
# R: `xin.nix(…, expr="pkgs: pkgs.rWrapper.override { packages = [ pkgs.rPackages.jsonlite ]; }")
# .builder("bin/Rscript", base=base)`; inputs are read with jsonlite.

samples = xin.ingest("data/samples.tsv")  # the job id is the path
min_reads = 100

# Inline Python: `{samples}` is a Python expression for the input's path, `{min_reads}` text.
py.build(
    "deep",
    export=True,
    script=t"""
        import csv
        with open({samples}) as f, open("deep.tsv", "w") as out:
            for row in csv.DictReader(f, delimiter="\\t"):
                if int(row["reads"]) >= {min_reads}:
                    print(row["sample"], row["reads"], sep="\\t", file=out)
    """,
)

# A Python file: nothing is substituted in it; it gets its inputs as arguments.
py.build("count", export=True, script=xin.ingest("scripts/count.py"), args=t"{samples} n.txt")

# Inline Perl; a dict of inputs is a list of label, path pairs.
perl.build(
    "sizes",
    export=True,
    script=t"""
        my %in = {dict(samples=samples, again=samples)};
        open(my $o, ">", "sizes.txt") or die;
        for my $label (sort keys %in) {{ print $o $label, "\\t", -s $in{{$label}}, "\\n"; }}
    """,
)

# A shell file, run by the base's /bin/sh.
sh.build("first", export=True, script=xin.ingest("scripts/head.sh"), args=t"{samples} first.tsv")
