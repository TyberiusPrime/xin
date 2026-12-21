#!/usr/bin/env python3
"""Check the roots model, docs/roots.qnt (D-42, D-43, D-115), with `quint run`.

The model follows the code; its `FIX_*` switches model the fixes of the bugs it found (D-152),
on as the code is now. This checks:

1. The properties hold (`all_props`) over many random runs.
2. Each witness is reachable: the runs do get to the states that matter.
3. Each mutant (a bug planted on purpose, among them each fix switched off) is caught: the
   properties are strong enough to see it.

Needs `quint` on PATH (the dev shell has it). Usage:
    python3 tools/roots_check.py [--samples N] [--seed S]
"""

import argparse
import pathlib
import subprocess
import sys
import tempfile

MODEL = pathlib.Path(__file__).resolve().parent.parent / "docs" / "roots.qnt"

WITNESSES = ["overlap", "ephemeral_collected", "placed_kept", "wanted_copy", "glued_onto_known"]

# name -> (what the bug is, [(old, new)] replacements in the model).
# Not here: S's GC ignoring temp roots. With FIX_ROOT_FIRST glueing roots what it glues in the
# same step, so in the model temp roots decide nothing; in the code they cover the time between
# commit and root.
MUTANTS = {
    "no-refresh-lock": (
        "a refresh replaces the root with stubs it read before another process glued more: S "
        "collects them once that process is gone (the code before D-152)",
        [("pure val FIX_REFRESH_LOCK: bool = true", "pure val FIX_REFRESH_LOCK: bool = false")],
    ),
    "no-root-first": (
        "stubs of an interrupted or killed build are in no root: S collects what its snapshot "
        "has, or what a later build uses or refers to (the code before D-152)",
        [("pure val FIX_ROOT_FIRST: bool = true", "pure val FIX_ROOT_FIRST: bool = false")],
    ),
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

    ok = run(MODEL, "all_props", a.samples, a.seed)
    print(f"properties over {a.samples} runs: {'hold' if ok else 'VIOLATED'}")
    if not ok:
        bad.append("all_props")

    for w in WITNESSES:
        reached = not run(MODEL, f"no_{w}", a.samples, a.seed)
        print(f"witness {w}: {'reached' if reached else 'NOT REACHED'}")
        if not reached:
            bad.append(w)

    with tempfile.TemporaryDirectory() as tmp:
        path = pathlib.Path(tmp) / "roots.qnt"
        for name, (what, edits) in MUTANTS.items():
            path.write_text(edited(text, name, edits))
            caught = not run(path, "all_props", a.samples, a.seed)
            print(f"mutant {name}: {'caught' if caught else 'MISSED'} ({what})")
            if not caught:
                bad.append(name)

    if bad:
        sys.exit(f"failed: {', '.join(bad)}")


if __name__ == "__main__":
    main()
