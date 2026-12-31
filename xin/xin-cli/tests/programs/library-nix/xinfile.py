"""Nix values and flakes' package sets, as Nix code (no Nix needed: the nodes are only declared)."""
import re

import xin
from xin._core import STATE
from xin._nix import nix_value, parse_drv_name, render_nix


def said(e):
    """An error's message without the program lines it quotes: `want` is in those."""
    return re.sub(r"(?m)^( +\S+\.py:\d+) .*", r"\1", str(e))


def fails(want, f, *args, **kwargs):
    try:
        got = f(*args, **kwargs)
    except (xin.XinError, TypeError) as e:
        assert want in said(e), f"{want!r} is not in {e}"
    else:
        raise AssertionError(f"no error, but {got!r}; expected {want!r}")


def value(v):
    return nix_value(v, "here")


for v, want in [
    (None, "null"),
    (True, "true"),
    (False, "false"),
    (0, "0"),
    (7, "7"),
    (-1, "(-1)"),
    (2**63 - 1, "9223372036854775807"),
    (1 - 2**63, "(-9223372036854775807)"),
    (0.0, "0.0"),
    (1.5, "1.5"),
    (-1.5, "(-1.5)"),
    (1e20, "1.0e+20"),
    (2.2250738585072014e-308, "2.2250738585072014e-308"),
    ("a", '"a"'),
    ('\\ " ${x} $y \n\r\t', r'"\\ \" \${x} $y \n\r\t"'),
    ([], "[ ]"),
    ([1, (-2, "x")], '[ 1 [ (-2) "x" ] ]'),
    ({}, "{ }"),
    ({"a b": 1, "c": {"d": None}}, '{ "a b" = 1; "c" = { "d" = null; }; }'),
    (t"f {1} {'x'}", '(f 1 "x")'),
]:
    assert value(v) == want, (v, value(v))
node = xin.literal("text", "x", export=True)
for v, want in [
    (2**63, "here: 9223372036854775808 doesn't fit"),
    (-(2**63), "doesn't fit"),
    (float("nan"), "nan has no Nix value"),
    (float("inf"), "inf has no Nix value"),
    (float("-inf"), "-inf has no Nix value"),
    (5e-324, "has no Nix value"),
    ({1: 2}, "string keys, not 1"),
    ({1}, "a set has no Nix value"),
    ([node], "a node can't go into a Nix expression"),
    (t"{node}", "{node}: a node can't go into"),
]:
    fails(want, value, v)
assert render_nix(t"{'a':nix} {3!s} {'b'!r}") == '"a" "3" "\'b\'"'
fails("in a Nix expression a value becomes a Nix value; no format spec", render_nix, t"{3:03d}")


async def forgotten():
    pass


waiting = forgotten()
fails("which wasn't awaited", render_nix, t"{waiting}")
waiting.close()

for name, want in [
    ("python3-3.13.11", ("python3", "3.13.11")),
    ("gcc-wrapper-13.2.0", ("gcc-wrapper", "13.2.0")),
    ("hello", ("hello", "")),
    ("a-b", ("a-b", "")),
    ("a-", ("a-", "")),
    ("x-1", ("x", "1")),
    ("nix--1", ("nix", "-1")),
    ("", ("", "")),
]:
    assert parse_drv_name(name) == want, (name, parse_drv_name(name))

# Flakes: equal by what they are, one object for one pin.
pkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/0")
assert pkgs == xin.flake("nixpkgs", "github:NixOS/nixpkgs/0") and hash(pkgs) == hash(xin.flake("nixpkgs", "github:NixOS/nixpkgs/0"))
other = xin.flake("other", "github:a/b/0", override_inputs={"nixpkgs": pkgs})
assert other != xin.flake("other", "github:a/b/0") and pkgs != "nixpkgs"
assert repr(pkgs) == "flake('nixpkgs', 'github:NixOS/nixpkgs/0')"
assert repr(other) == "flake('other', 'github:a/b/0', override_inputs={'nixpkgs': flake('nixpkgs', 'github:NixOS/nixpkgs/0')})"


def fields(n):
    f = STATE.nodes[n.id].fields
    return n.id, f.get("attr"), f.get("expr"), f.get("inputs")


assert fields(pkgs.pkg("hello")) == ("nixpkgs/hello", "hello", None, None)
assert fields(pkgs.pkg("perl^out,dev")) == ("nixpkgs/perl", "perl^out,dev", None, None)
assert fields(pkgs.pkg("a.b", id="ab")) == ("ab", "a.b", None, None)
fails("a job id doesn't start with `/`", pkgs.pkg, "a.b", id="/ab")
assert fields(pkgs.pkg()) == ("nixpkgs", None, None, None)
assert fields(pkgs.pkg(id="d")) == ("d", None, None, None)
assert fields(pkgs.source_node()) == ("flakes/nixpkgs", None, "_: f.outPath", None)
assert fields(pkgs.source_node("flake-src")) == ("flake-src", None, "_: f.outPath", None)
assert fields(pkgs.expr("e", t"p: {1}")) == ("e", None, "p: 1", None)
for bad in ["", ".a", "a.", "a..b", "^out", "a^", "a^out,", "a^o t", 3]:
    fails("an attribute (path) of the package set", pkgs.pkg, bad)
fails("expr('f', …): Nix code (a str or t-string), not int", pkgs.expr, "f", 3)
exported = len(STATE.exports)
pkgs.expr("unexported", "_: 1")
assert len(STATE.exports) == exported

conf = pkgs.with_(config={"cudaSupport": True}, allow_unfree=True)
assert repr(conf) == f"Packages({pkgs!r}, under='nixpkgs', config={{'cudaSupport': True, 'allowUnfree': True}})"
assert pkgs.with_(config={"a": 1}).with_(config={"b": 2}).config == {"a": 1, "b": 2}
assert conf.with_(allow_unfree=False).config["allowUnfree"] is False
over = pkgs.with_(under="u/v", overlays="aa").with_(overlays=[t"b {2}", "c"])
assert (over.under, over.overlays) == ("u/v", ("aa", "b 2", "c"))
assert pkgs.with_(under="u", overlays=t"a{1}").overlays == ("a1",)
assert repr(over) == f"Packages({pkgs!r}, under='u/v', 3 overlay(s))"
id, attr, expr, _ = fields(conf.pkg("a.b"))
assert (id, attr) == ("nixpkgs/a.b", None)
assert 'config = xin_base.config // { "cudaSupport" = true; "allowUnfree" = true; }' in expr, expr
assert expr.endswith('in (xin_pkgs: xin_pkgs."a"."b") xin_pkgs'), expr
assert "overlays = xin_base.overlays ++ [ ];" in expr, expr
id, _, expr, _ = fields(over.pkg("p^*"))
assert id == "u/v/p" and "let xin_ovs = [ (aa) (b 2) (c) ]; in if xin_base ? appendOverlays" in expr, expr
assert expr.endswith('(xin_pkgs: map (o: (xin_pkgs."p").${o}) (xin_pkgs."p").outputs) xin_pkgs'), expr
_, _, expr, _ = fields(over.pkg("q^out,dev"))
assert expr.endswith('(xin_pkgs: [ (xin_pkgs."q")."out" (xin_pkgs."q")."dev" ]) xin_pkgs'), expr

src, two = xin.literal("src", "s"), xin.literal("two", "t")
ins = pkgs.with_(inputs={"src": src})
assert fields(ins.expr("i", "_: inputs.src", inputs={"src": xin.node("src"), "more": two}))[3] == {"src": "src:out/src", "more": "two:out/two"}
fails("'src' is already an input of these packages, another node", ins.expr, "j", "_: 1", inputs={"src": two})
fails("'src' is already an input", ins.with_, inputs={"src": src.out("doc")})
fails("a dict of names to nodes, not list", pkgs.with_, inputs=[src])
fails("a node (xin.fetch, xin.ingest, …), not str", pkgs.with_, inputs={"src": "src"})
fails("give under=, config=", pkgs.with_)
fails("a job id prefix", pkgs.with_, under="a//b")
fails("a job id doesn't start with `/`", pkgs.with_, under="/")
fails("a dict of nixpkgs config, not list", pkgs.with_, config=[1])
fails("with_(config=…): a set has no Nix value", pkgs.with_, config={"a": {1}})
fails("True or False", pkgs.with_, allow_unfree=1)
fails("disagree", pkgs.with_, allow_unfree=True, config={"allowUnfree": False})
pkgs.with_(allow_unfree=True, config={"allowUnfree": True})
fails("with_(overlays=…)[1]: Nix code", pkgs.with_, overlays=["a", 3])
fails("the flake's default package doesn't come from the package set", conf.pkg)


async def main():
    fails("only a nix node has one (its store path's name); this is literal", lambda: src.version)
    fails("this is undeclared", lambda: xin.node("nope").version)
    fails("a flake isn't a job", pkgs.export)
