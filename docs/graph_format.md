# The xin graph format (`xin.json`)

A project is described by one JSON document: named **nodes** and the references between
them. It is the interface between whatever generates the graph (Nickel via `nickel export`,
a script, a human) and xin, which evaluates it (D-36). Generators should pretty-print it
with sorted keys, so that diffs of the graph stay readable.

`xin build [-f xin.json] [job id…]` evaluates it. The file's directory is the **project
root**: relative paths are resolved against it, the project store defaults to
`.xin/store`, the lock file is `xin.lock`, and results appear in `xin-results/`.
Other stores (e.g. a lab's shared store) are attached per machine with `xin store attach`
(`.xin/stores.json`); builds, pinned fetches and ingests look there for results and data the
project store doesn't have, and glue them in instead of building, downloading or copying (D-42).

## Example

```json
{
  "xin": 1,
  "defaults": {"base": "tools/base"},
  "nodes": {
    "tools/base": {"kind": "nix", "flake": "github:NixOS/nixpkgs/<rev>",
                   "expr": "pkgs: pkgs.buildEnv { name = \"base\"; paths = [ pkgs.bash pkgs.coreutils ]; }"},
    "tools/samtools": {"kind": "nix", "flake": "github:NixOS/nixpkgs/<rev>", "attr": "samtools"},
    "tools/aligner":  {"kind": "nix", "flake": "./tools/aligner"},

    "raw/reads":  {"kind": "ingest", "path": "data/reads"},
    "raw/genome": {"kind": "ingest", "path": "/data/shared/genome.fa"},

    "align/s1": {
      "kind": "build",
      "inputs": {"reads": "raw/reads", "genome": "raw/genome",
                 "aligner": "tools/aligner", "samtools": "tools/samtools"},
      "path": ["aligner", "samtools"],
      "script": "aligner $in_genome $in_reads/s1.fq | samtools sort -o aligned.bam -; samtools flagstat aligned.bam > $out_stats/flagstat.txt",
      "outputs": ["out", "stats"],
      "resources": {"cpus": 8, "memory": "32G", "walltime": "4h"}
    },
    "report": {
      "kind": "build",
      "inputs": {"stats": {"s1": "align/s1:stats"}},
      "script": "for s in $in_stats_labels; do echo $s; done > samples.txt"
    }
  }
}
```

## Top level

| Field | | |
|---|---|---|
| `xin` | required | format version, `1` |
| `nodes` | required | object: job id → node |
| `defaults.base` | optional | the base environment for build nodes that don't name one |
| `defaults.store` | optional | the attached store for build nodes that don't name one (D-43) |

**Job ids** (§3.7) are `/`-separated segments of `[A-Za-z0-9._+-]`, for example `align/sample_07`.
They are the node's identity across edits and its place in the result view. They are not part
of any hash: renaming a node costs no computation.

Unknown fields are errors everywhere, so typos fail early. Errors name the node and the field.

## References

A reference is a string:

| Form | Means |
|---|---|
| `"align/s1"` | output `out` of node `align/s1` |
| `"align/s1:stats"` | output `stats` of node `align/s1` |
| `"oh_<64 hex>"` | a literal xin object |
| `"/nix/store/<hash>-<name>"` | a literal Nix store path (must already be imported) |

## Node kinds

### `ingest`: local data
```json
{"kind": "ingest", "path": "data/reads"}
```
A file or directory, relative to the project root or absolute. It is copied into the store
(reflinked where the filesystem can; never hardlinked) and identified by its content (OH).
A stat cache avoids re-reading unchanged data. Output: `out`.

### `nix`: tools from Nix (D-35)
```json
{"kind": "nix", "flake": "<flake ref>", "attr": "<attribute>"}
{"kind": "nix", "flake": "<flake ref>", "expr": "pkgs: <nix expression>"}
```
- `flake`: any flake reference: `github:owner/repo/<rev>`, `./tools/x` (relative to the project
  root), `git+file:…`.
- `attr` (optional): an installable fragment such as `hello`, `packages.x86_64-linux.tool` or
  `curl^bin`. If omitted, the flake's default package is used.
- `expr`: a function applied to the flake's package set (`legacyPackages.<system>`, else
  `packages.<system>`). `attr` and `expr` are mutually exclusive.
- It must select exactly one store path. Output: `out`, the absolute store path.
- The result is pinned in `xin.lock`. Remote flakes stay pinned. Local flakes are re-checked on each
  build, and editing them (or their `flake.lock`) re-pins.

### `fetch`: downloads (D-39)
```json
{"kind": "fetch", "url": "https://…/data.csv"}
{"kind": "fetch", "url": "https://…/tool-1.2.tar.gz", "sha256": "<hex or sha256-…>", "unpack": "tar", "strip": 1}
{"kind": "fetch", "git": "https://github.com/org/repo", "rev": "v1.2"}
```
| Field | | |
|---|---|---|
| `url` *or* `git` | required | what to download (curl), or the repository to check out (git) |
| `sha256` | optional, url | the file's expected SHA-256 (hex, or SRI `sha256-<base64>`) |
| `unpack` | optional, url | `none` (default: the file is the output) or `tar` (any compression) |
| `strip` | optional, tar | leading path components to drop (`1` for most release tarballs) |
| `rev` | optional, git | branch, tag or full commit; default: the remote's default branch |
| `submodules` | optional, git | `true` to check out submodules too |

- Output: `out`. A git checkout has no `.git` directory.
- Fetches run outside the sandbox, with network. Build jobs never have network.
- Identity is the content (sha256 or commit), not the URL: a mirror with the same hash is a cache
  hit, and a known fetch never touches the network.
- Without `sha256` (or with a branch or tag), the first build pins what it got in `xin.lock`
  (trust on first use). Later downloads must match the pin: a mismatch is an error.
  `xin lock update <job id>` forgets the pin; `xin lock list` shows the pins.

### `build`: a computation in the sandbox
| Field | | |
|---|---|---|
| `script` *or* `argv` | required | `script` runs as `/bin/sh -ec <script>`; `argv` is the command as a list |
| `base` | required unless `defaults.base` | the base environment: provides `/bin/sh` and the tail of `PATH` |
| `inputs` | optional | name → reference, list of references, or labelled object of references |
| `path` | optional | input names whose `bin/` goes on `PATH`, in order |
| `outputs` | optional | output names, default `["out"]` |
| `env` | optional | extra environment variables (strings). It can't override the fixed profile or `PATH` |
| `salt` | optional | a string mixed into the hash, to force a rebuild |
| `resources` | optional | `cpus` (count), `memory` (bytes or `"8G"`), `pids`, `walltime` (seconds or `"2h"`) |
| `store` | optional | the attached store the outputs go to (default: `defaults.store`, else the project store; D-43) |

Input and output names are `[A-Za-z0-9_]+`. Labels are `[A-Za-z0-9._-]+`.

Everything except `resources`, `store` (and the job id) is part of the node's identity (IH).
`resources` and `store` are hints: changing them doesn't trigger a rebuild.

**Inside the sandbox** (§7.2):
- `$in_<name>`: the input's path (relative for xin objects, absolute for Nix paths). A list
  gives space-separated paths, a labelled object gives paths in label order plus
  `$in_<name>_labels`.
- `$out_<name>`: the output directories (`../<name>`). The working directory is the first output.
- `$XIN_INPUTS` points to a JSON description of all inputs.

## Evaluation

1. Nodes are evaluated in dependency order. With job ids given on the command line, only those
   and what they need are evaluated.
2. `ingest`, `fetch` and `nix` nodes produce their value (an object or a store path).
3. A `build` node's recipe is assembled from its inputs' values, and its hash (IH) is looked up:
   - a realisation exists and all its outputs are present → **cached**;
   - the realisation is conflicted (non-deterministic outputs, D-4) → **blocked**, and dependents don't run;
   - otherwise it is **built**.
4. A failed node stops its dependents (**skipped**), not its siblings. Its outputs are kept for
   `xin failed enter`.
5. **Early cutoff:** dependents see the *outputs'* content hashes. A rebuild that produces
   identical outputs leaves everything downstream cached.
6. **The result view:** `xin-results/<job id>/<output>` is a relative symlink into the store, for
   build, ingest and fetch nodes.
   Links of nodes that failed, were skipped or were removed from the graph are deleted. The other
   links stay when building a subset.

## Not yet

Several graph files or includes; parallel execution; result links as GC roots; pruning
unused lock entries.

## After evaluation

Every `xin build` records a snapshot (D-38): the graph, the lock before and after, and each
evaluated job's state and outputs. `xin history [job]`, `xin show`, `xin diff`, `xin bookmark`.
