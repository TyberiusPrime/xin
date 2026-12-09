"""A small library: functions with parameters that add jobs. It binds the base its scripts are
written for (bash, coreutils, gawk; D-16), under its own id: whatever base the project uses,
these jobs get this one."""

from string.templatelib import Template

import xin
from xin import Node

# The library's own pin; a project can make it its own with `xin.follow("nixpkgs", …)` (D-64).
NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")
sh = xin.with_base(
    xin.nix(
        "/stats/tools/base",
        flake=NIXPKGS,
        expr='pkgs: pkgs.buildEnv { name = "stats-base"; paths = [ pkgs.bashInteractive pkgs.coreutils pkgs.gawk ]; }',
    )
)


def means(id: str, table: Node, digits: int) -> Node:
    """Mean of column 3 per group (column 2), with `digits` decimals."""
    return sh.build(
        id,
        script=rt"""
            tail -n +2 {table} \
              | awk -F'\t' '{{s[$2]+=$3; n[$2]++}} END {{for (g in s) printf "%s\t%.{digits}f\n", g, s[g]/n[g]}}' \
              | sort > means.tsv
        """,
    )


def report(id: str, sections: list[tuple[str, Node]]) -> Node:
    """One markdown file with a section per (title, job)."""
    script: Template = t""
    for title, job in sections:
        script += t"echo '# {title}' >> report.md; cat {job}/* >> report.md\n"
    script += t"echo 'report written' >&2\n"
    return sh.build(id, script=script)
