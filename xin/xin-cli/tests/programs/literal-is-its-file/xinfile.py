"""A literal with one file is that file wherever it is used; one with several, the directory."""
import xin
from xin._core import STATE

cfg = xin.literal("tools/cfg", "x = 1\n", filename="etc/cfg.toml")
code = xin.literal("mod", "X = 1\n", filename="mod.py")
two = xin.literal("two", {"a": "", "b": ""})
sh = xin.with_base(xin.literal("base", "b"))
CFG, MOD = "tools/cfg:out/etc/cfg.toml", "mod:out/mod.py"
wrong = []


def check(what, node, inputs, script=None):
    f = STATE.effective(STATE.nodes[node.id])
    if f["inputs"] != inputs:
        wrong.append(f"{what}: {f['inputs']}, not {inputs}")
    if script is not None and f["script"] != script + "\n":
        wrong.append(f"{what}: {f['script']!r}, not {script!r}")


check("list", sh.build("list", script=t"cat {[cfg, code, two]}"), {"cfg_code_two": [CFG, MOD, "two"]}, "cat $in_cfg_code_two")
check("dict", sh.build("dict", script=t"cat {({'a': cfg})}"), {"a_cfg": {"a": CFG}})
check("labels", sh.build("labels", script=t"cat {({'a': cfg, 'b': two / 'a'})}"), {"a_cfg_b_two_a": {"a": CFG, "b": "two:out/a"}})
check("inputs", sh.build("inputs", script="x", inputs={"a": cfg, "b": [cfg.out("out")], "c": two}), {"a": CFG, "b": [CFG], "c": "two"})
check("args", sh.build("args", script="x", args=[[cfg, code]]), {"args": [CFG, MOD]})
nix = xin.flake("f", "github:a/b/0123456789012345678901234567890123456789")
check("nix", nix.expr("nix", "x: x", inputs={"c": cfg, "t": two}), {"c": CFG, "t": "two"})
late = sh.build("late", script="x")
late.set(inputs={"a": cfg})
check("set", late, {"a": CFG})

# As before: the file by itself, in its directory; and a path in that.
check("alone", sh.build("alone", script=t"cat {cfg}"), {"cfg": "tools/cfg"}, "cat $in_cfg/etc/cfg.toml")
check("path", sh.build("path", script=t"cat {cfg / 'etc/cfg.toml'}"), {"cfg": "tools/cfg"}, "cat $in_cfg/etc/cfg.toml")
if (name := sh.pick_file("pick", cfg).sub) != "cfg.toml":
    wrong.append(f"pick_file: {name}")
assert not wrong, "\n".join(wrong)
assert xin.use(code, name="other").name == "other"
import other

assert other.X == 1
