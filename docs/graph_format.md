# The xin graph format (`xin.json`)

A project is described by one JSON document: named **nodes** and the references between
them. It is the interface between whatever generates the graph (Nickel via `nickel export`,
a script, a human) and xin, which evaluates it (D-36). Generators should pretty-print it
with sorted keys, so that diffs of the graph stay readable.

`xin build [-f xin.json] [job id…]` evaluates it. The file's directory is the **project
root**: relative paths are resolved against it, the project store defaults to
`.xin/store`, the lock file is `xin.lock`, and results appear in `xin-results/`.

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

Input and output names are `[A-Za-z0-9_]+`. Labels are `[A-Za-z0-9._-]+`.

Everything except `resources` (and the job id) is part of the node's identity (IH).
`resources` are hints: changing them doesn't trigger a rebuild.

**Inside the sandbox** (§7.2):
- `$in_<name>`: the input's path (relative for xin objects, absolute for Nix paths). A list
  gives space-separated paths, a labelled object gives paths in label order plus
  `$in_<name>_labels`.
- `$out_<name>`: the output directories (`../<name>`). The working directory is the first output.
- `$XIN_INPUTS` points to a JSON description of all inputs.

## Evaluation

1. Nodes are evaluated in dependency order. With job ids given on the command line, only those
   and what they need are evaluated.
2. `ingest` and `nix` nodes produce their value (an object or a store path).
3. A `build` node's recipe is assembled from its inputs' values, and its hash (IH) is looked up:
   - a realisation exists and all its outputs are present → **cached**;
   - the realisation is conflicted (non-deterministic outputs, D-4) → **blocked**, and dependents don't run;
   - otherwise it is **built**.
4. A failed node stops its dependents (**skipped**), not its siblings. Its outputs are kept for
   `xin failed enter`.
5. **Early cutoff:** dependents see the *outputs'* content hashes. A rebuild that produces
   identical outputs leaves everything downstream cached.
6. **The result view:** `xin-results/<job id>/<output>` is a relative symlink into the store, for
   build and ingest nodes.
   Links of nodes that failed, were skipped or were removed from the graph are deleted. The other
   links stay when building a subset.

## Not yet

Several graph files or includes; a node kind for downloads (`fetch`); snapshots and
history of evaluations; parallel execution; result links as GC roots.
