import xin
from xin._core import STATE

bam = xin.ingest("bam", "xinfile.py", name=None)
sh = xin.with_base(bam)
sample, var = "s1", "$in_bam"
tree = xin.literal("tree", {"a": "", "b": ""})
wrong = []
d = {"t": tree}
for i, (script, want) in enumerate([
    (t"{tree}_sorted", "${in_tree}_sorted"),
    (t"{tree}{sample}", "${in_tree}s1"),
    (t"{tree}{tree}2", "$in_tree${in_tree}2"),
    (t"{[tree, tree]}x", "${in_tree_tree}x"),
    (t"{d:labels}_x", "${in_d_labels}_x"),
    # As before where the name ends anyway: the script is part of a job's identity.
    (t"{tree}.bai {tree}/x {tree}-1 '{tree}'", "$in_tree.bai $in_tree/x $in_tree-1 '$in_tree'"),
    (t"{tree / 'a'}_1", "$in_tree/a_1"),
    (t"{var}_x", "$in_bam_x"),  # text is text
]):
    job = sh.build(f"j{i}", script=script)
    got = STATE.effective(STATE.nodes[job.id])["script"]
    if got != want + "\n":
        wrong.append(f"{got!r}, not {want!r}")
assert not wrong, "\n".join(wrong)
