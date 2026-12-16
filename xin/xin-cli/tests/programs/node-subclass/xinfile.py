import xin


# A library's node with more to it (xinkit's environments): still a node everywhere.
class Env(xin.Node):
    __slots__ = ("date",)

    def __init__(self, id: str, date: str) -> None:
        super().__init__(id)
        self.date = date


base = xin.nix("tools/base", flake="github:NixOS/nixpkgs/1111111111111111111111111111111111111111", expr="pkgs: pkgs.bash")
sh = xin.with_base(base)
made = xin.nix("env", flake="github:NixOS/nixpkgs/1111111111111111111111111111111111111111", expr="pkgs: pkgs.hello")
env = Env(made.id, "2025-10-30")

sh.build("script", script=t"ls {env} {env / 'bin'} {env.out('out')} > $out", export=True)
sh.build("input", script="ls $in_env > $out", inputs={"env": env, "list": [env]})
env.export("tools")
match env:
    case xin.Node():
        pass
