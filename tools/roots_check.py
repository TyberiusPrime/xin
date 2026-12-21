#!/usr/bin/env python3
"""Check the roots model, docs/roots.qnt (D-42, D-43, D-115), with `quint run`.

The model follows the code; its `FIX_*` switches model the fixes of known bugs (false: the
code as it is). This checks:

1. With every fix, the properties hold (`all_props`) over many random runs.
2. Each known bug is still there: with its fix off (the others on), a run breaks a property.
   Once a bug is fixed in the code, its switch becomes true in the model and its entry here
   moves to MUTANTS.
3. Each witness is reachable: the runs do get to the states that matter.
4. Each mutant (a bug planted on purpose) is caught: the properties are strong enough to see it.

Needs `quint` on PATH (the dev shell has it). Usage:
    python3 tools/roots_check.py [--samples N] [--seed S]
"""

import argparse
import pathlib
import subprocess
import sys
import tempfile

MODEL = pathlib.Path(__file__).resolve().parent.parent / "docs" / "roots.qnt"

FIXES = ["FIX_REFRESH_LOCK", "FIX_ROOT_FIRST"]

# fix -> the bug it fixes (D-152)
KNOWN_BUGS = {
    "FIX_REFRESH_LOCK": "a refresh replaces the root with stubs it read before another "
    "process glued more: S collects them once that process is gone",
    "FIX_ROOT_FIRST": "stubs of an interrupted or killed build are in no root: S collects "
    "what its snapshot has, or what a later build uses or refers to",
}

WITNESSES = ["overlap", "ephemeral_collected", "placed_kept", "wanted_copy", "glued_onto_known"]

# name -> (what the bug is, [(old, new)] replacements in the model, with every fix on).
# Not here: S's GC ignoring temp roots. With FIX_ROOT_FIRST glueing roots what it glues in the
# same step, so in the model temp roots decide nothing; in the code they cover the time between
# commit and root.
MUTANTS = {
    "wanted-keeps-ephemeral": (
        "the root wants the placed outputs of ephemeral jobs: S never collects them (C-1; "
        "fixed in wanted_in)",
        [("placed.exclude(eph).intersect(doneOuts(st))", "placed.intersect(doneOuts(st))")],
    ),
    "s-gc-without-refs": (
        "S's GC doesn't follow refs (S closure-complete)",
        [("s.sReal.intersect(closure(s.sRoot.union(allTemp(s))))",
          "s.sReal.intersect(s.sRoot.union(allTemp(s)))")],
    ),
    "glue-only-the-output": (
        "glueing stubs the output, not its closure (K-3)",
        [("      pStub: st.pStub.union(c.exclude(st.pReal)),\n",
          "      pStub: st.pStub.union(Set(j).exclude(st.pReal)),\n")],
    ),
    "p-gc-drops-ephemeral-refs": (
        "P's GC drops ephemeral outputs even when a kept output refers to them (K-3)",
        [("closure(st.snaps.foldl(Set(), (acc, sn) => acc.union(snapRoots(sn))))",
          "closure(st.snaps.foldl(Set(), (acc, sn) => acc.union(snapRoots(sn)))).exclude(\n"
          "      st.snaps.foldl(Set(), (acc, sn) => acc.union(sn.eph)).exclude(\n"
          "        st.snaps.foldl(Set(), (acc, sn) => acc.union(sn.outs.exclude(sn.eph)))))")],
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


def with_fixes(text: str, on: list[str]) -> str:
    for f in FIXES:
        old = f"pure val {f}: bool = false"
        if text.count(old) != 1:
            sys.exit(f"the model changed: no single `{old}`")
        if f in on:
            text = text.replace(old, f"pure val {f}: bool = true")
    return text


def edited(text: str, name: str, edits: list[tuple[str, str]]) -> str:
    for old, new in edits:
        if text.count(old) != 1:
            sys.exit(f"{name}: the model changed, update its edit:\n{old}")
        text = text.replace(old, new)
    return text


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--samples", type=int, default=20000)
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    bad = []
    text = MODEL.read_text()

    with tempfile.TemporaryDirectory() as tmp:
        path = pathlib.Path(tmp) / "roots.qnt"
        fixed = with_fixes(text, FIXES)

        path.write_text(fixed)
        ok = run(path, "all_props", a.samples, a.seed)
        print(f"properties over {a.samples} runs, every fix on: {'hold' if ok else 'VIOLATED'}")
        if not ok:
            bad.append("all_props")

        for fix, what in KNOWN_BUGS.items():
            path.write_text(with_fixes(text, [f for f in FIXES if f != fix]))
            seen = not run(path, "all_props", a.samples, a.seed)
            print(f"known bug without {fix}: {'seen' if seen else 'NOT SEEN'} ({what})")
            if not seen:
                bad.append(fix)

        path.write_text(fixed)
        for w in WITNESSES:
            reached = not run(path, f"no_{w}", a.samples, a.seed)
            print(f"witness {w}: {'reached' if reached else 'NOT REACHED'}")
            if not reached:
                bad.append(w)

        for name, (what, edits) in MUTANTS.items():
            path.write_text(edited(fixed, name, edits))
            caught = not run(path, "all_props", a.samples, a.seed)
            print(f"mutant {name}: {'caught' if caught else 'MISSED'} ({what})")
            if not caught:
                bad.append(name)

    if bad:
        sys.exit(f"failed: {', '.join(bad)}")


if __name__ == "__main__":
    main()
