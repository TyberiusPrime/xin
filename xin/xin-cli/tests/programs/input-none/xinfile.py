import xin

base = xin.nix("tools/base", flake="github:NixOS/nixpkgs/1111111111111111111111111111111111111111", attr="bash")


def tool(name):
    xin.nix(f"tools/{name}", flake="github:NixOS/nixpkgs/1111111111111111111111111111111111111111", attr=name)


xin.build(
    "count",
    base=base,
    script=t"wc -l $in_x > n",
    inputs={"x": [tool("gawk")]},
)
