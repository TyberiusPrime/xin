#!/usr/bin/env python3
"""Check the resolution model, docs/resolution.qnt (D-146), with `quint run`.

1. The properties hold (`all_props`) over many random runs.
2. Each witness is reachable: the runs do get to the states that matter (otherwise
   the properties could hold because nothing interesting ever happens).
3. Each mutant (a bug planted on purpose) is caught: the properties are strong enough
   to see it.

Needs `quint` on PATH (the dev shell has it). Usage:
    python3 tools/resolution_check.py [--samples N] [--seed S]
"""

import argparse
import pathlib
import subprocess
import sys
import tempfile

MODEL = pathlib.Path(__file__).resolve().parent.parent / "docs" / "resolution.qnt"

WITNESSES = ["known_without_bytes", "next_remote", "remade_ok", "second_version_done"]

# name -> (what the bug is, [(old, new)] replacements in the model)
MUTANTS = {
    "o1-failed-remake-keeps-waiters": (
        "a failed remake leaves its object 'remaking': its users wait forever (O-1)",
        [("if (st.fails.contains(n)) { ...base, src: base.src.put(o, Gone) }",
          "if (st.fails.contains(n)) { ...base, src: base.src.put(o, Remaking) }")],
    ),
    "eager-remote-hits": (
        "every remote hit demands its bytes, not only wanted ones (I-2)",
        [("val want: Set[OH] = if (WANTED.contains(n)) closure(st.refs, Set(o)) else Set()",
          "val want: Set[OH] = closure(st.refs, Set(o))")],
    ),
    "download-again": (
        "an object here is sourced again (I-3)",
        [("st.demand.contains(o) and not(here(st).contains(o)) and srcOf(st, o) == Idle",
          "st.demand.contains(o) and srcOf(st, o) == Idle")],
    ),
    "run-without-inputs": (
        "a job runs before its inputs are here (I-1)",
        [("st.phase.get(n) == MustRun and inputs(st, n).subseteq(here(st))",
          "st.phase.get(n) == MustRun")],
    ),
    "skip-known-inputs": (
        "a job whose input is known (not built here) is skipped (I-4)",
        [("if (DEPS.get(n).exists(d => not(ok(st.phase.get(d)))))",
          "if (DEPS.get(n).exists(d => match st.phase.get(d) { | Built(_) => false | _ => true }))")],
    ),
    "keep-wanted-without-bytes": (
        "a new version keeps a wanted job whose bytes are gone, and never brings them (L-1)",
        [("    ok(st.phase.get(n))\n      and not(WANTED.contains(n) and not(closure(st.refs, valueOf(st, n)).subseteq(here(st))))",
          "    ok(st.phase.get(n))")],
    ),
    "gone-without-failing": (
        "a job whose input is gone is not failed: the version never ends (L-1)",
        [("st.phase.get(n) == MustRun and inputs(st, n).exists(i => gone(st, i))",
          "false")],
    ),
}


def run(model: pathlib.Path, invariant: str, samples: int, seed: int) -> bool:
    """True if the invariant held in every run."""
    p = subprocess.run(
        ["quint", "run", str(model), f"--invariant={invariant}",
         f"--max-samples={samples}", "--max-steps=40", f"--seed={seed}", "--verbosity=1"],
        capture_output=True, text=True,
    )
    out = p.stdout + p.stderr
    if "[ok]" in out:
        return True
    if "[violation]" in out:
        return False
    sys.exit(f"quint failed on {model} ({invariant}):\n{out}")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--samples", type=int, default=20000)
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    bad = []

    ok = run(MODEL, "all_props", a.samples, a.seed)
    print(f"properties over {a.samples} runs: {'hold' if ok else 'VIOLATED'}")
    if not ok:
        bad.append("all_props")

    for w in WITNESSES:
        reached = not run(MODEL, f"no_{w}", a.samples, a.seed)
        print(f"witness {w}: {'reached' if reached else 'NOT REACHED'}")
        if not reached:
            bad.append(w)

    text = MODEL.read_text()
    with tempfile.TemporaryDirectory() as tmp:
        for name, (what, edits) in MUTANTS.items():
            m = text
            for old, new in edits:
                if m.count(old) != 1:
                    sys.exit(f"mutant {name}: the model changed, update its edit:\n{old}")
                m = m.replace(old, new)
            path = pathlib.Path(tmp) / "resolution.qnt"
            path.write_text(m)
            caught = not run(path, "all_props", a.samples, a.seed)
            print(f"mutant {name}: {'caught' if caught else 'MISSED'} ({what})")
            if not caught:
                bad.append(name)

    if bad:
        sys.exit(f"failed: {', '.join(bad)}")


if __name__ == "__main__":
    main()
