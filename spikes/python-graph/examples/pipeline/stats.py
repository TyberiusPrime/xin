"""A small library: functions with parameters that add jobs."""

from string.templatelib import Template

import xin
from xin import Node


def means(id: str, table: Node, digits: int) -> Node:
    """Mean of column 3 per group (column 2), with `digits` decimals."""
    return xin.build(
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
    return xin.build(id, script=script)
