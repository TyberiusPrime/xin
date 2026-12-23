import xin

NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/1111111111111111111111111111111111111111")
sh = xin.with_base(xin.nix("/tools/base", flake=NIXPKGS, attr="busybox"))


async def main() -> None:
    hi = sh.build("hi", script=t"echo hi > hi.txt")
    asked = xin.read(hi, "hi.txt")  # asking already freezes hi and what it is built from
    # Too late: what is read comes from the first revision.
    xin.project.follow("nixpkgs", "github:NixOS/nixpkgs/2222222222222222222222222222222222222222")
    print(await asked)
