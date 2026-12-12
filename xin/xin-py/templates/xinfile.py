"""A xin project: this program declares the jobs, xin runs them.

    xin build            # run this file, build the `default` export, link it into xin-results/
    xin build species    # the export `species`, into xin-results-species/
    xin watch            # the same, and again on every save (of this file or of the data)
    xin job log <id>     # what a job printed; `xin --help` for the rest

Each job runs in a sandbox: its inputs read-only, no network, nothing from your environment.
Results are kept by content: a job runs again only when its script or its inputs change.
"""

import xin

# Tools come from Nix, from one pinned nixpkgs (resolved once, then recorded in xin.lock).
nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")
# Unfree packages, nixpkgs config or overlays: a configured set of its own, e.g.
# unfree = nixpkgs.with_(under="/unfree", allow_unfree=True); unfree.pkg("…")

# Every job names its base environment: /bin/sh, and the tools at the end of its PATH.
base = nixpkgs.expr(
    "/tools/base",
    'pkgs: pkgs.buildEnv { name = "base"; paths = with pkgs; [ bash coreutils gawk gnugrep gnused ]; }',
)
sh = xin.with_base(base)  # builds shell scripts on this base
python3 = nixpkgs.pkg("python3")  # the job /nixpkgs/python3
python = sh.builder(python3, "bin/python3")  # builds Python scripts, same base

# Data from the internet, downloaded by xin (jobs have no network). Without a sha256, the
# first download is pinned in xin.lock, and every later one must match it.
penguins = xin.fetch(
    "data/penguins",
    url="https://raw.githubusercontent.com/allisonhorst/palmerpenguins/"
    + "156daa4301838d9fdcc5b018b29b9149bf975552/inst/extdata/penguins.csv",
)

# Your own data is copied into the store; editing it rebuilds what uses it:
# samples = xin.ingest("data/samples.tsv")
# Data too big to copy is used where it is, and pinned in xin.lock:
# runs = xin.reference("/data/sequencing/run7")

# Helper libraries are fetched like data (pinned in xin.lock on first use) and imported with
# `xin.use`. xinkit makes whole environments as of a date: Python from PyPI (`UV2Nix`), R from
# CRAN and Bioconductor (`NixR`). See `main` below for their use.
# xin.use(xin.fetch("xinkit", git="https://github.com/TyberiusPrime/xinkit", rev="main"))
# from xinkit import NixR, UV2Nix

# A shell job. `{penguins}` makes the download an input (`$in_penguins` in the script).
# rt"""…""" is a raw t-string: `$`, `\t` and `\n` reach the shell and awk as written;
# awk's own braces are doubled: {{ }}. The job runs in its output directory.
complete = sh.build(
    "complete",
    script=rt"""
        # the penguins with every measurement, tab-separated
        awk -F, -v OFS='\t' 'NR == 1 || !/NA/ {{ $1 = $1; print }}' {penguins} > penguins.tsv
    """,
)


async def main() -> None:
    # Reading an output: the graph can depend on data. xin builds `complete` first.
    rows = await xin.read_tsv(complete, "penguins.tsv")
    species = sorted({row["species"] for row in rows})

    # One job per species, from one template. Under `species/<name>/`, so `stats` is
    # `species/Adelie/stats`, …; `{name:env}` passes a value through the environment.
    mass: dict[str, xin.Node] = {}
    for name in species:
        with xin.under(f"species/{name}"):
            mass[name] = sh.build(
                "stats",
                script=rt"""
                    awk -F'\t' -v species={name:env} '$1 == species {{ n++; sum += $6 }}
                        END {{ printf "%s\t%d\t%.0f\n", species, n, sum / n }}' \
                        {complete.path("penguins.tsv")} > mass.tsv
                """,
            )
    # Hints (cpus, memory, walltime) never cause a rebuild; set them on many jobs at once.
    xin.tree["species/*/stats"].set(memory="256M")
    xin.export("species", xin.tree["species/*/stats"])

    # With xinkit (above): environments as PyPI and CRAN had them on a day. `env` is awaited
    # (it reads the Python version first); the result is a node, like any tool.
    # py_env = await UV2Nix(nixpkgs, hash_seed=0).env("2025-10-30", ["pandas"])
    # r_env = await NixR().env("2025-10-30", ["dplyr"])
    # pandas = sh.builder(py_env, "bin/python3")  # builds Python scripts with pandas
    # pandas.build("table", script=t"import pandas; pandas.read_csv({penguins}).describe().to_csv('table.csv')")
    # R packages get options the same way: `NixR(overrides={"glue": {"version": …, "source": …}})`,
    # Python ones `UV2Nix(nixpkgs, hash_seed=0, overrides={"dppd": {"attrs": {…}}})`.

    # A Python job. A dict of nodes is an input too: in Python, a dict of label → path.
    # `export=True`: part of the `default` export, which `xin build` builds.
    python.build(
        "report",
        export=True,
        script=t"""
            with open("report.md", "w") as out:
                print("| species | penguins | mean body mass (g) |", file=out)
                print("|---|---:|---:|", file=out)
                for _, path in sorted({mass}.items()):
                    with open(path + "/mass.tsv") as f:
                        name, n, grams = f.read().split("\\t")
                    print(f"| {{name}} | {{n}} | {{grams.strip()}} |", file=out)
        """,
    )
