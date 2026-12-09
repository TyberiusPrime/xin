import xin

NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")
sh = xin.with_base(xin.nix("/tools/base", flake=NIXPKGS, attr="busybox"))


async def main() -> None:
    hi = sh.build("hi", script=t"echo hi > hi.txt")
    print(await xin.read(hi, "hi.txt"))
    # Too late: `hi` was built with the other revision.
    xin.follow("nixpkgs", "github:NixOS/nixpkgs/2222222222222222222222222222222222222222")
