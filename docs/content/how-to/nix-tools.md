---
title: Use tools from Nix
weight: 10
---

# Use tools from Nix

Jobs see no tools of your system. Their tools come from Nix: packages from a pinned nixpkgs,
or anything else a flake provides.

## Name your nixpkgs

```python
nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b")
```

Pin a commit. A branch (`nixos-unstable`) is resolved on first use and the result is pinned
in `xin.lock`, so it doesn't move on its own either, but the graph then doesn't say which
commit it is.

## The base environment

Every build names a *base*: it provides `/bin/sh` and the end of the job's `PATH`. Make one
from nixpkgs and bind it once:

```python
base = nixpkgs.expr(
    "/tools/base",
    'pkgs: pkgs.buildEnv { name = "base"; paths = with pkgs; [ bash coreutils gawk gnused ]; }',
)
sh = xin.with_base(base)
reads = xin.ingest("data/reads.fq")
sh.build("count", script=t"wc -l < {reads} > n.txt")
```

Keep the base small (a shell and the core utilities) and give jobs their tools with `path=`.
Changing the base rebuilds every job that uses it. The examples below use this `sh`.

## One package

```python
samtools = nixpkgs.pkg("samtools")             # job id /nixpkgs/samtools
numpy = nixpkgs.pkg("python3Packages.numpy")   # an attribute path
perl = nixpkgs.pkg("perl^out", id="/tools/perl")
```

A package with several outputs (`bin`, `out`, `dev`, …) needs one picked: `"jq^bin"`, or
several, `"openssl^out,dev"`. Nix tells you when it's needed.

Give the package to a job:

```python
bam = xin.ingest("data/aligned.bam")
sh.build("sorted", script=t"samtools sort -o sorted.bam {bam}", path=[samtools])
```

`path=[…]` puts each node's `bin/` on the job's `PATH`. A tool can also go into the script
directly: `t"{samtools}/bin/samtools sort …"`, or `samtools / "bin/samtools"` (the same as `samtools.path("bin/samtools")`).

## An environment of several packages

Use a Nix expression over the package set:

```python
py = nixpkgs.expr("/tools/python", "pkgs: pkgs.python3.withPackages (ps: [ ps.numpy ps.pandas ])")
```

The expression is a function of the package set. Python values go into it with a t-string;
Nix's own braces are doubled:

```python
pkgs_list = ["numpy", "scipy"]
py = nixpkgs.expr("/tools/python", t"pkgs: pkgs.python3.withPackages (ps: map (n: ps.${{n}}) {pkgs_list})")
```

## Python or R packages of a given date

nixpkgs has one version of each package. For Python packages from PyPI, or R packages from
CRAN and Bioconductor, as they were on a date, use
[xinkit](../xinkit/).

## Unfree packages, nixpkgs config, overlays

```python
unfree = nixpkgs.with_(under="/unfree", allow_unfree=True)
tool = unfree.pkg("some-unfree-tool")          # /unfree/some-unfree-tool

cuda = nixpkgs.with_(under="/cuda", config={"cudaSupport": True})
patched = nixpkgs.with_(
    under="/patched",
    overlays=[t"final: prev: {{ mytool = prev.mytool.overrideAttrs {{ src = inputs.src; }}; }}"],
    inputs={"src": xin.fetch("src/mytool", git="https://example.org/mytool.git", rev="v2.1")},
)
```

## Another flake

```python
tools = xin.flake("labtools", "github:ourlab/tools/<commit>")
aligner = tools.pkg("aligner")
local = xin.nix("/tools/mine", flake="path:./nix/mytool")     # a flake in the project
```

Keep local flakes of the project in subdirectories, not in the project root: the root changes with
every eval and build (`xin.json`, `xin.lock`, `.xin/`), so a flake there would be resolved
again every time.

## Replace a flake's own inputs

A flake pins its inputs in its `flake.lock`; `labtools` may be built from a nixpkgs other than
yours. Replace one, as Nix's `--override-input` does:

```python
nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<commit>")
tools = xin.flake("labtools", "github:ourlab/tools/<commit>",
                  override_inputs={"nixpkgs": nixpkgs})
```

`labtools`' packages are then built from your nixpkgs (and shared with yours), and so is
every input of it that follows its nixpkgs. The value is a flake declared here (its url, also
after `xin.project.follow`) or a url; an input of an input is `"utils/nixpkgs"`. The flake may not
work with another revision of its input: that's the choice you make here.

## One nixpkgs for all libraries

A library pins its own nixpkgs (`xin.flake("nixpkgs", …)`). To make every flake of that name
use one revision, so their packages are shared, say so in the project:

```python
xin.project.follow("nixpkgs", "github:NixOS/nixpkgs/<commit>")
```

This changes the `xin.flake("nixpkgs", …)` calls, the project's and every library's, and
nothing on the Nix side: a flake's own inputs stay as its `flake.lock` pins them. A
`xin.flake("labtools", …)` whose packages are built from its own nixpkgs keeps building them
from that one, whatever `nixpkgs` follows, unless it overrides that input with your
`nixpkgs` flake ([above](#replace-a-flakes-own-inputs)): then it follows too.

## A package's version in the program

```python
version = await python.version      # "3.13.11", in async def main()
```

## Update the tools

Change the commit in `xin.flake`. Or, for a pin that came from the lock (a branch), forget it:

```console
$ xin lock update tools/base         # this job's pin
$ xin lock update --all              # every pin
```

The next build resolves again. Jobs whose tools came out the same don't run.

## Keep the tools in the project's store

By default xin keeps the tools in this machine's Nix store: it only stops Nix from deleting
them. A store moved to another machine, or a clone given away, then still needs them from Nix.
To make the project's store carry them itself:

```console
$ xin store nix archive -n          # what it would copy
$ xin store nix archive             # every nix node of xin.lock
$ xin store nix archive tools/base  # only the pins these jobs use
```

For each tool this copies into the xin store:

- the tool and everything it needs at run time; jobs then use these copies, even after Nix
  has deleted its own;
- what it was made from: its derivations, the downloads its build started from, and the
  flake's source with all its inputs (nixpkgs included), so it can be built again later;
- Nix's build log, which `xin job log <nix node>` then shows from the store.

Later, or after copying the store elsewhere, check that all of it is still there, undamaged:

```console
$ xin store nix verify             # every nix node of xin.lock
$ xin store nix verify tools/base  # only the pins these jobs use
```

This reads every copy and compares it with the hash Nix recorded, without Nix or the network.
`xin store nix archive` copies again what is missing.

A damaged copy is named by its Nix path. To replace it, forget it and archive again, as the message
says:

```console
$ xin store forget /nix/store/…-hello-2.12.3.tar.gz
$ xin store nix archive
```

The new copy comes from this machine's `/nix/store`, or Nix downloads or builds it again. If Nix no
longer has the path, `verify` says so: then see first that Nix can still get it, since the damaged
copy may be the only one left.

To see which file of it is damaged, compare the copy with the original, if Nix still has it.
`verify` prints where the copy is:

```console
$ diff -r --no-dereference /nix/store/…-source /home/me/project/.xin/store/o/3f/3f09…
```

If `diff` finds nothing, a file has lost or gained its executable bit: the hash covers it, and `diff`
doesn't look at it.

To check that the archive is also *enough* to build the tools again:

```console
$ xin store nix verify --eval
```

This puts the archived sources into an empty, temporary Nix store and evaluates each tool there,
without network and without seeing the rest of this machine. The result must be exactly the
derivation that was archived, and every source and download its build starts from must be in the
archive. It needs Nix, and room for the sources in the temporary directory (nixpkgs: about
500 MB; set `TMPDIR` to put it elsewhere).

It doesn't build anything, so it can't tell whether the build would succeed. To find out, build
the tools:

```console
$ TMPDIR=/scratch xin store nix verify --rebuild tools/base
```

After the checks above, this builds the tool in the temporary Nix store, without network, from the
archived sources and downloads alone. Nothing built before is used, so for a tool from nixpkgs it
starts with building a compiler: expect hours, and tens of GB in `TMPDIR`. The store is removed at the
end, also when you stop it with Ctrl-C, and the next run starts from the beginning.

`rebuilt: identical` means that the tool and all it needs at run time came out as archived, to the
byte. With `not identical`, the paths that differ are listed. That is no failure: many builds
include a date, or the order in which things happened to finish. If the tool isn't in the list
itself, only something it uses differs.

A tool whose flake builds something while it is being evaluated (import from derivation)
is reported: the archive doesn't have what that takes.

An archive made by an older xin may lack what this check needs; run `xin store nix archive` once
more to add it.

## Put archived tools back into Nix

When Nix has deleted a tool, or on another machine, copy it back from the project's store, without
network:

```console
$ xin store nix restore -n          # what it would copy
$ xin store nix restore             # every nix node of xin.lock, with what it needs at run time
$ xin store nix restore tools/base
```

Jobs don't need this: they use the copies in the project's store. It is for using a tool outside
of xin, and for links in `results/` that lead to a Nix path.

Nix checks what it is given. Sources, downloads and derivations are named by their content, and
what came from a binary cache has its signature. A tool that was built on your machine, such as a
Python environment with the packages you chose, has neither, and is listed as `INCOMPLETE`. Then
either build it again:

```console
$ xin store nix restore --all tools/py   # also its derivations, sources and downloads
$ nix-store --realise /nix/store/…-python3-env.drv   # as the message says
```

or, if you trust this store and Nix trusts you (`trusted-users` in its configuration), take the
copy as it is:

```console
$ xin store nix restore --no-check-sigs tools/py
```

`--to` restores into another Nix store: `--to /mnt/nix` (a directory), `--to ssh://host`.

## After updating a pin

Run `archive` again after updating a pin: only what is new is copied. It needs Nix (and, for what Nix
doesn't have any more, the network); using the copies doesn't. A
[pruned clone](../publish/) warns when a tool is not archived.
