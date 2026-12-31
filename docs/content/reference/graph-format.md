---
title: "Graph format (xin.json)"
weight: 30
---

# The xin graph format (`xin.json`)

A project is described by one JSON document: named **nodes** and the references between
them. It is the interface between whatever generates the graph (the Python generator,
a script, a human) and xin, which evaluates it. Generators should pretty-print it
with sorted keys, so that diffs of the graph stay readable.

`xin build [-f xin.json] [target…]` evaluates it (targets: exports, job ids, or globs as
`xin.tree` has them, e.g. `'align/*'`). The file's directory is the **project
root**: relative paths are resolved against it, the project store defaults to
`.xin/store`, the lock file is `xin.lock`, and results appear in `results/`: the jobs of
the `default` export, by job id (see Exports below).
`xin watch` does the same and then keeps going: when the graph file or the source of an ingest
node (or a project-local flake) changes, it takes the new version at once. So does a
change of `xin.lock` that removes or changes pins (`xin lock update`), or gives a job without a result one
(`xin lock adopt`): the jobs that use them are evaluated anew. Jobs whose
recipe and inputs are unchanged keep running or keep their result; running jobs that are no
longer wanted are cancelled. A graph that doesn't parse is reported; the previous version
goes on. When the graph declares other `stores` or `remotes`, `xin watch` starts again by
itself: the running jobs that are still wanted finish first, and no others start until then.
Other stores (e.g. a lab's shared store) are declared in the graph's `stores`. Builds, pinned
fetches and ingests look there for results and data the project store doesn't have, and glue
them in instead of building, downloading or copying. Build nodes can place their outputs
there. xin servers (remote caches) are declared in `remotes`: their signed results
count as built, and are downloaded only where they are needed.

Every node has a `kind`, a **`drv`** (everything that determines its result; for a build that
is exactly what goes into its hash, IH) and an optional **`meta`** (hints that don't change the
result: resources, placement). Editing `meta` never causes a rebuild, except switching on
`trace`, which runs a built job once more to trace it.

## Example

```json
{
  "xin": 1,
  "stores": [{"name": "lab", "path": "/data/shared/xin/lab", "id": "<store_id>"}],
  "nodes": {
    "tools/base": {"kind": "nix", "drv": {"flake": "github:NixOS/nixpkgs/<rev>",
                   "expr": "pkgs: pkgs.buildEnv { name = \"base\"; paths = [ pkgs.bash pkgs.coreutils ]; }"}},
    "tools/samtools": {"kind": "nix", "drv": {"flake": "github:NixOS/nixpkgs/<rev>", "attr": "samtools"}},
    "tools/aligner":  {"kind": "nix", "drv": {"flake": "./tools/aligner"}},

    "raw/reads":  {"kind": "ingest", "drv": {"path": "data/reads"}},
    "raw/genome": {"kind": "ingest", "drv": {"path": "/data/shared/genome.fa"}},

    "align/s1": {
      "kind": "build",
      "drv": {
        "base": "tools/base",
        "inputs": {"reads": "raw/reads", "genome": "raw/genome",
                   "aligner": "tools/aligner", "samtools": "tools/samtools"},
        "path": ["aligner", "samtools"],
        "script": "aligner $in_genome $in_reads/s1.fq | samtools sort -o aligned.bam -; samtools flagstat aligned.bam > $out_stats/flagstat.txt",
        "outputs": ["out", "stats"]
      },
      "meta": {"resources": {"cpus": 8, "memory": "32G", "timeout": "4h"}, "store": "lab"}
    },
    "report": {
      "kind": "build",
      "drv": {
        "base": "tools/base",
        "inputs": {"stats": {"s1": "align/s1:stats"}},
        "script": "for s in $in_stats_labels; do echo $s; done > samples.txt"
      }
    }
  }
}
```

## Top level

| Field | | |
|---|---|---|
| `xin` | required | format version, `1` |
| `nodes` | required | object: job id → node |
| `exports` | optional | export name → its results: what builds are for, and the views |
| `stores` | optional | the project's other stores, in lookup order: `[{"name", "path", "id"}]` |
| `remotes` | optional | xin servers, in lookup order after `stores`: `[{"name", "url", "keys", "ssh"}]` |
| `sources` | optional | the files the graph was made from (relative to the project root, or absolute): each snapshot keeps them (`xin snapshot show --source <path>`). Not part of any recipe |
| `changes` | optional | job id → field → the lines (`"xinfile.py:12"`) that gave the field its value after the job was declared: `xin job show` shows them. Not part of any recipe |
| `nested` | optional | job id → `{"project": "runs/b", "job": "counts"}`: the node is from a nested project (`xin.nest`), whose folder that is (relative to the project root, or absolute), and unchanged. Its pin is in `runs/b/xin.lock`, as that project makes it: for the job id there, and without `runs/b/` before its path or local flake. Not part of any recipe |
| `nested_reads` | optional | job ids that are in the graph only because a nested project's program read them: without a `default` export, `results/` doesn't show them |
| `fetch` | optional | how fetches (and netbuilds with `meta.hosts`) ask servers: `{"hosts": {"example.org": {"concurrent": 2, "delay": "2s"}}}`, each optional. `concurrent`: how many one host gets at once (default 1; at most 4 fetches run in all); `delay`: each starts that long after the last one to the host started and ended (default none). A host as its URLs name it: lowercase, no port |
| `retention` | optional | which snapshots `xin store gc --trim` keeps the results of and `--prune` keeps: `{"days": 30, "last": 10, "last_per_target": 3, "prune_pins": true}`, each optional; `days: null` turns the activity window off. Read from HEAD's graph |
| `locations` | optional | job id → where the node was declared, `"<file>:<line>"` each, outermost call first: messages about the node name them. Not part of any recipe |
| `defaults.meta.store` | optional | the store for build, netbuild and fetch nodes that don't name one |

**Stores** are an array because the order is the lookup order. `name` is `[A-Za-z0-9._-]+`;
`path` is relative to the project root or absolute; `id` (optional, recommended) is the store's
`store_id`, as `xin store init` prints it: a different store at `path` is then an error instead
of a silent switch. A missing store is an error; after a move, fix `path` and run `xin store attach`.
Removing a store from the graph leaves the project's root in it until it goes stale or
`xin --store <path> store unroot <project id>` removes it.
Two entries with the same `path` are one store under two names: the later name is an
alias, and nodes naming it are placed under the first (their `id`s must agree). Two different
paths that lead to the same store are an error.

**Remotes** are xin servers (`xin serve`), asked after the local stores. `name` shares
the namespace of `stores`; `url` is `http://` or `https://`; `keys` (required) are the public
keys, `<name>:<base64>` as `xin key public` prints them, whose signatures the project trusts.
A claim signed by none of them is a miss. A remote can't be a build's `meta.store`: results
get onto a server with `xin push <remote> [job…]`, which copies them into its store over ssh;
`ssh` (optional) says where: `[user@]host:/absolute/path/of/the/store`.

**Job ids** are `/`-separated segments of `[A-Za-z0-9._+-]`, for example `align/sample_07`.
They are the node's identity across edits. They are not part of any hash: renaming a node
costs no computation. Exported jobs appear in the views at their job id.

Unknown fields are errors everywhere, so typos fail early. Errors name the node and the field.

## References

A reference is a string:

| Form | Means |
|---|---|
| `"align/s1"` | output `out` of node `align/s1` |
| `"align/s1:stats"` | output `stats` of node `align/s1` |
| `"oh_<64 hex>"` | a literal xin object |
| `"/nix/store/<hash>-<name>"` | a literal Nix store path (must already be imported) |
| `"align/s1:out/a/b.txt"` | the path `a/b.txt` inside output `out` of `align/s1`: only as an input of a build or a Nix expression. `align/s1` may be a Nix node too. The job binds the whole object and sees that path (`$in_<name>`), Nix gets `"${tree}/a/b.txt"` (just the file, if it is all there is in the output) |

## Node kinds

### `ingest`: local data
```json
{"kind": "ingest", "drv": {"path": "data/reads"}}
```
A file or directory, relative to the project root or absolute. It is copied into the store
(reflinked where the filesystem can; never hardlinked) and identified by its content (OH).
A per-file stat cache avoids re-reading unchanged files. When the data changes, the next
build copies the new content. Output: `out`.

With a `name`, the data is a file, and the output a directory holding it under that name:

```json
{"kind": "ingest", "drv": {"path": "data/a.txt", "name": "a.txt"}}
```
Its users name the file, `"raw/a:out/a.txt"`, and see `…/<sh>/<hex>/a.txt`. `xin.ingest` and
`xin.reference` of a file write both. Without a `name`, the output is the bare file, which has
only its hash for a name.

### `reference`: local data used where it is
```json
{"kind": "reference", "drv": {"path": "/data/sequencer/run7"}}
```
Like `ingest`, but nothing is copied: for data too big to copy. It takes a `name` too. Jobs see it read-only, as if
it were an object. Its content (OH) is pinned in `xin.lock` on first use, keyed by
`{"kind": "reference", "path": <path as written>}`. When the data changes, the node fails,
naming the changed, added and removed files, until `xin lock update <job>` accepts the new
content. A job that read it fails if it changed while the job ran. Output: `out`.

### `literal`: files whose text is in the graph
```json
{"kind": "literal", "drv": {"files": {"pyproject.toml": "[project]\nname = \"env\"\n", "bin/run": "#!/bin/sh\n…"},
                            "executable": ["bin/run"]}}
```
- `files` (required, at least one): path → text. Paths are relative, `/` makes directories;
  no empty, `.` or `..` segments. A path can't be a file and a directory at once.
- `executable` (optional): the paths that get the executable bit.
- Output: `out`, a directory holding the files. Identified by its content, as an ingest: the
  same files are the same object, and editing the text rebuilds what uses it. For small files:
  the text lives in the graph.

### `nix`: tools from Nix
```json
{"kind": "nix", "drv": {"flake": "<flake ref>", "attr": "<attribute>"}}
{"kind": "nix", "drv": {"flake": "<flake ref>", "expr": "pkgs: <nix expression>"}}
```
- `flake`: any flake reference: `github:owner/repo/<rev>`, `./tools/x` (relative to the project
  root), `git+file:…`.
- `attr` (optional): an installable fragment such as `hello`, `packages.x86_64-linux.tool` or
  `curl^bin`. If omitted, the flake's default package is used.
- `expr`: a function applied to the flake's package set (`legacyPackages.<system>`, else
  `packages.<system>`). `f`, the whole flake, is in scope: `"_: f.lib.mkTool { … }"`. `attr`
  and `expr` are mutually exclusive.
- `inputs` (optional, with `expr` only): name → one reference, as below. The expression
  sees them as `inputs.<name>` (locked trees in the Nix store), next to `f`:
  `"pkgs: f.buildTool { src = inputs.src; }"`. The node runs once they are done.
- `override_inputs` (optional): input path → flake reference, replacing the flake's own
  inputs as `--override-input` does: `{"nixpkgs": "github:NixOS/nixpkgs/<rev>"}`. A path is an
  input's name in the flake's `flake.nix`, or `/` into an input's own inputs
  (`utils/nixpkgs`). Each is locked when the node is pinned; in an `expr`, `f` is the flake
  with them in place.
- It must select exactly one store path. Output: `out`, the absolute store path.
- The result is pinned in `xin.lock`, keyed with the inputs' hashes when there are some (and the
  overrides as written). Remote flakes stay pinned. Local flakes, and flakes with a local
  override, are re-checked on each build, and editing them (or their `flake.lock`) re-pins; their
  remote parts (a remote override of a local flake, or the other way round) stay as pinned.

**Without a flake: an expression over store objects.**
```json
{"kind": "nix", "drv": {"inputs": {"nixpkgs": "src/nixpkgs", "ws": "py/lock"},
                        "expr": "{ nixpkgs, ws, system }: …"}}
```
- `expr` is a function of an attribute set: each input by name, and `system`. `attr` is not
  allowed; `inputs`: name → one reference (`[A-Za-z0-9_]`, not `system`).
- It is evaluated in Nix's pure mode (`nix build --pure-eval`): no `NIX_PATH`, `getEnv` or
  unlocked fetches. Each input is passed as a locked tree (`builtins.fetchTree` with its NAR
  hash), which Nix copies into its store as a source. nixpkgs is an input like any other (a
  `fetch` of a release tarball with `unpack: tar`, `strip: 1`), or fetched by the expression
  itself with a locked `fetchTree`.
- The node runs once its inputs are done. The result is pinned in `xin.lock`, keyed by the
  expression and its inputs' hashes: new inputs evaluate again.

### `fetch`: downloads
```json
{"kind": "fetch", "drv": {"url": "https://…/data.csv"}}
{"kind": "fetch", "drv": {"url": "https://…/tool-1.2.tar.gz", "sha256": "<hex or sha256-…>", "unpack": "tar", "strip": 1}}
{"kind": "fetch", "drv": {"git": "https://github.com/org/repo", "rev": "v1.2"}}
```
| Field | | |
|---|---|---|
| `url` *or* `git` | required | what to download (curl), or the repository to check out (git). `url` may be a list of mirrors of the same file, tried in order until one downloads; the lock key is the first |
| `sha256` | optional, url | the file's expected SHA-256 (hex, or SRI `sha256-<base64>`) |
| `unpack` | optional, url | what the output is: `none` (default) the file itself; `tar` a directory, the file unpacked as a tar archive (any compression the host's `tar` reads); `zip` a directory, the file unpacked as a zip archive (by xin itself); `decompress` a file, the download decompressed (gzip, bgzip, bzip2, xz or zstd, told by its first bytes; by xin itself) |
| `name` | optional, `none`/`decompress` | store the file under this name: the output is a directory holding it, and its users name it, `"dl/a:out/a.txt"`, as for an [ingest](#ingest-local-data). Without it, the output is the bare file. `xin.fetch` always writes one |
| `strip` | optional, tar/zip | leading path components to drop, as `tar --strip-components`; entries with no more than that are left out (`1` for most release archives; default `0`) |
| `rev` | optional, git | branch, tag or full commit; default: the remote's default branch |
| `submodules` | optional, git | `true` to check out submodules too |
| `user_agent` | optional | the `User-Agent` to send instead of `xin/<version>`, for servers that turn xin away |
| `headers` | optional | more request headers, `{"Referer": "https://…/"}`; not for secrets (they are in the job log). `User-Agent` goes in `user_agent` |

- Output: `out`. A git checkout has no `.git` directory.
- Unpacking keeps files, directories, symlinks and the executable bit. A zip entry naming a
  path outside the archive (absolute, `..`) is an error.
- `sha256` is the hash of the downloaded file, whatever `unpack` says. The unpack mode (with
  `strip`) is part of the identity: one file unpacked two ways makes two objects.
- So is the `name`, but the pin isn't of it: under another name, the file is taken from the store
  if it is there, not downloaded again.
- Fetches run outside the sandbox, with network. Build jobs never have network (netbuilds do).
- Identity is the content (sha256 or commit), not the URL, user agent or headers: a mirror with the same hash is a cache
  hit, and a known fetch never touches the network.
- Without `sha256` (or with a branch or tag), the first build pins what it got in `xin.lock`
  (trust on first use). Later downloads must match the pin: a mismatch is an error.
  `xin lock update <job id>` forgets the pin; `xin lock list` shows the pins.
- `meta.ephemeral`: `true` for a download too big to keep (`{"kind": "fetch", "drv": {…},
  "meta": {"ephemeral": true}}`): the build removes its output once every job that uses it
  has succeeded, and no snapshot keeps it in `xin store gc`, unless the result view
  links it; once it is gone, a build counts the fetch as known and downloads
  it again (checked against its pin) only when a job that uses it has to run and no server has
  it. Not part of the identity.
- `meta.store`: one of `stores`, where a download goes (default: `defaults.meta.store`, else
  the project store), as a build's. Content found elsewhere is used where it is.
  Not part of the identity.

The fields in this section's tables are those of `drv`. Of these kinds only `fetch` has `meta`
fields: `ephemeral` and `store`.

### `netbuild`: a computation with network
```json
{"kind": "netbuild", "drv": {"base": "tools/base", "inputs": {"uv": "tools/uv", "spec": "spec"}, "path": ["uv"],
                             "script": "cp $in_spec/pyproject.toml . && uv lock --exclude-newer 2025-11-01"}}
```
For what the fetchers can't download: other version control systems, or a resolution that
looks things up. It is a `build` (same `drv` fields and `meta`), with two differences:
- **Network:** it runs in the sandbox with the host's network, `/etc/resolv.conf` and CA
  bundle (`$SSL_CERT_FILE`), and xin's proxy variables (`http_proxy`, `https_proxy`,
  `all_proxy`, `no_proxy`, upper case too). None of these are part of the recipe.
- **Identity is the output:** it has one output, `out` (no `outputs` field). The first run pins
  its OH in `xin.lock`, keyed by the recipe; later builds use the pinned result without running.
  A new recipe (a new date, a new tool) runs it again and pins anew; the same output rebuilds
  nothing downstream. A run whose output differs from the pin fails (`xin lock update <job id>`
  accepts the new one).

| Field | | |
|---|---|---|
| `oh` | optional | the expected output, `oh_<64 hex>`: the pin in the graph instead of the lock |
| `secrets` | optional | the secrets it reads, by name: `["globus"]` (`[A-Za-z0-9._-]`, not starting with `.`; not for a build). Each is the read-only file `/run/secrets/<name>` in the sandbox, its value from the user's configuration when the job runs. The names are part of the recipe, the values never |

### `impure`: a computation with holes in its sandbox
```json
{"kind": "impure", "drv": {"base": "tools/base", "inputs": {"db": "db", "search": "tools/search"}, "path": ["search"],
                           "script": "search --db $in_db --out hits.tsv"},
 "meta": {"host_paths": ["/dev/nvidia*", "/run/opengl-driver"], "host_env": ["CUDA_VISIBLE_DEVICES"], "info": "cat /proc/driver/nvidia/version"}}
```
For what needs something of the machine, such as a GPU. Its `drv` is a `build`'s, without
`outputs`: it has one output, `out`. Its `meta` can have `resources`, `group` and the holes, none of which is part
of its identity:

| Field | |
|---|---|
| `host_paths` | paths of the machine, absolute, or globs per path segment (`*` leaves out hidden names, no `**`). Expanded when the job starts; no match is an error. Devices, and all of a directory in `/dev`, are bound with access to the devices; everything else read-only. A path that leads into `/nix/store` brings its closure. Refused: what would hide the sandbox's own |
| `host_env` | names of variables passed on from xin's environment, if set |
| `network` | `true`: the machine's network, as for a `netbuild` |
| `info` | a shell command run in the same sandbox before the job, for the execution record |

- **It runs only where the command line names it** (`xin run <job>`, `xin build --run <job>`), one such job at a
  time. `xin lock adopt <job> <dir>` takes a result made elsewhere.
- **Identity is the output,** as a netbuild's: its OH is pinned in `xin.lock`, keyed by the recipe.
- **Without a pin it is `waiting`,** and what needs it `held`. The same if a job needs the pinned
  output's bytes and no store or server has them.

### `build`: a computation in the sandbox
`drv`, all of it part of the node's identity (IH):

| Field | | |
|---|---|---|
| `script` *or* `argv` | required | `script` runs as `/bin/sh -e -o pipefail -c <script>`; `argv` is the command as a list |
| `args` | optional | the arguments, a list: `"text"` as it is; `{"input": <name>}` (with `"path": "x.txt"`, a path inside it): the paths of one of the job's inputs, an argument per path; or a list of those, joined into one argument. A `script` gets them as `"$@"` (`$0` is `/etc/xin/script`); an `argv` has them appended |
| `base` | required | the base environment: provides `/bin/sh` and the tail of `PATH`. Every build names its own: there is no graph-wide default, so a library's jobs can't get another base than the one they were written for |
| `inputs` | optional | name → reference, list of references, or labelled object of references |
| `list_env` | optional | `false`: lists and labelled objects of inputs only in `$XIN_INPUTS`, not in `$in_<name>` (for lists too big for the environment). Part of the recipe |
| `path` | optional | input names whose `bin/` goes on `PATH`, in order |
| `outputs` | optional | output names, default `["out"]` |
| `env` | optional | extra environment variables (strings). It can't override the fixed profile or `PATH` |
| `salt` | optional | a string mixed into the hash, to force a rebuild |
| `cpu` | optional | the CPU the job sees on every machine, `"nehalem"`, `"haswell"` or `"zen3"`: vendor, model, features and caches (default: the machine's). Where it can't be shown, the job fails. Part of the recipe |

`meta`, hints that don't change the result (no rebuild when they change, except for `trace`):

| Field | | |
|---|---|---|
| `resources` | optional | `cpus`: a count (default 1), `"all"` or `"exclusive"`; `memory` (bytes or `"8G"`), `pids`, `timeout` (seconds or `"2h"`). See below. |
| `store` | optional | one of `stores`: where the outputs go (default: `defaults.meta.store`, else the project store) |
| `group` | optional | which jobs are alike (job id syntax), for time and memory estimates. Set it for the jobs one parameterized definition makes. Default: the job id's parent path plus the recipe's shape (base, script or command, input/output/env names), shown as `<parent>/*~<hex>` |
| `watch` | optional | a tool's own watcher, a script for the job's shell, that `xin watch` runs in place of the job when asked to (the key `e`). It names inputs as `script` does (`$in_<name>`, only those the job has) and gets the job's environment, but not its `args`. Not for a netbuild |
| `trace` | optional | `true`: record which input objects the job uses and which files it opens, shown by `xin job accessed <job>`. A job already built runs once more to get a trace |
| `hosts` | optional | a netbuild's servers, `["example.org"]` (not for a build): it waits for them as a fetch does, one fetch or netbuild per server at a time unless the top-level `fetch.hosts` allows more |
| `ephemeral` | optional | `true`: the build removes the outputs once every job that uses them has succeeded, and no snapshot keeps them in `xin store gc`, unless the result view links them; once they are gone, a build counts the job as known and runs it again only when a job that uses it has to run and no server has them. A netbuild run again must give its pin |
| `fork` | optional | the parts of a job with a prelude, so that it can run in a fork host: `{"host": <id>, "lang": "python", "interpreter": <shell path>, "prelude": [part, …], "body": part, "inputs": [<the prelude's inputs>], "env": [<the prelude's variables>]}`, where a part is `{"text": <code>}` or `{"file": <shell path, e.g. "$in_lib">}`. Written by `builder.prelude(…)`. The script rendered from it (its body followed by `"$@"` when the job has `args`) must be byte-identical to `drv.script` (an error otherwise); the host id can't be a job's. Not for a netbuild. Whenever a host isn't used, the job runs cold, with the same meaning |

**Resources and parallel builds.** Builds run in parallel within a budget: the CPUs
xin may use and 90% of the memory available at the start (`xin build -j N --memory 16G`
lower both).
- `cpus: n` pins the job to n CPUs no other counted job uses; the default is 1.
- `"all"`: every CPU; at most one single-CPU job runs beside it.
- `"exclusive"`: every CPU, and nothing else runs meanwhile.
- `memory` is a limit (an OOM kills the job) and its reservation. Without it, the job is not
  limited, and reserves its peak from the last run plus a quarter; a job without history
  reserves the biggest recent peak of its `group` plus a quarter, or 1 GiB.
- Jobs start in order of the longest chain of work that depends on them. When the next one
  doesn't fit yet, a job behind it starts only if that can't delay it: a single-CPU job
  runs beside an `"all"` job while another `"all"` job waits.

Changing `meta.store` doesn't move existing results: `xin store locations verify` lists jobs that
aren't where the graph wants them, and `xin store locations makeitso [--remove]` moves them.

Input and output names are `[A-Za-z0-9_]+`. Labels are `[A-Za-z0-9._-]+`.

**Inside the sandbox**:
- `$in_<name>`: the input's path (relative for xin objects, absolute for Nix paths). A list
  gives space-separated paths, a labelled object gives paths in label order plus
  `$in_<name>_labels`.
- `$out_<name>`: the output directories (`../<name>`). The working directory is the first output.
- `$XIN_INPUTS` points to a JSON description of all inputs (`/etc/xin/inputs.json`); with
  `list_env: false`, the only place lists are.
- A `script` runs from a file, `/etc/xin/script`: its length doesn't count against
  Linux's command-line limits. One environment variable is limited to 128 KiB, about 1,500
  paths in a list; a job over it fails before it starts, saying so.

## Exports
```json
"exports": {
  "default": {
    "counts": {"job": "align/count", "outputs": ["out"]},
    "plot": ["pdf", "png"]
  },
  "qc": {"qc/s1": ["out"], "qc/s2": ["out"]}
}
```
An export names the results a build is for: result's name → its `job`, and which of the job's
`outputs` it shows. A list is short for the outputs of the job with that id. A result that is
only `out` appears at `<name>`, otherwise each exported output at `<name>/<output>`:
`results/counts`, `results/plot/pdf`. Output lists are non-empty
and name declared outputs; nix, fetch, ingest, literal, netbuild and impure nodes have only `out`.

Names look like job ids. Within one export no name may be a `prefix/` of another (`a` and `a/b`).
A job may have several names. Export names share
the namespace of job ids (a node and an export can't have the same id) and can't be `adhoc` or
end in `-live` or `-partial`; two names whose views collide (`a/b` and `a-b`) are an error.

## Evaluation

1. **Every build targets one export**, and evaluates its jobs and what they need, in
   dependency order:
   - `xin build`: the `default` export; without one, every node no other node uses, with all
     its outputs, except ingest and reference nodes (their data is already in the project) (a prefix collision there, `a` and `a/b`, is an error that asks for a
     `default` export);
   - `xin build <export>`: that export;
   - `xin build <id> <id>…` with job ids or several exports: their union (a named job with all
     its outputs).
2. `ingest`, `fetch` and `nix` nodes produce their value (an object or a store path).
3. A `build` node's recipe is assembled from its inputs' values, and its hash (IH) is looked up:
   - a realisation exists and all its outputs are present → **cached**;
   - not here, but in one of `stores` (glued in) or on one of `remotes` (signed by a trusted
     key) → **cached**, `from` that store. A remote's outputs are downloaded only when a build
     here needs them as inputs, or when the node is a target (named on the command line, or,
     without targets, a node nothing else depends on). A remote that doesn't answer is skipped
     for 5 minutes; jobs decided meanwhile are listed after the build;
   - the realisation is conflicted (non-deterministic outputs) → **blocked**, and dependents don't run;
   - otherwise it is **built**.
4. A failed node stops its dependents (**skipped**), not its siblings. Its outputs are kept for
   `xin job enter`.
5. **Early cutoff:** dependents see the *outputs'* content hashes. A rebuild that produces
   identical outputs leaves everything downstream cached.
6. **The view** of the target export is assembled live, in `<view>-live/`: an entry is linked as
   soon as its job succeeds (relative links into the store; Nix paths absolute). Entries whose
   job failed, was skipped or blocked, or whose output is only on a remote are left out. At the
   end the directory becomes `<view>/` when every entry is there (replacing the previous one
   atomically, and removing `<view>-partial/`), and `<view>-partial/` otherwise (`<view>/` keeps the last complete view). `<view>` is
   `results` for the `default` (or implicit) export, `results-<name with / as ->` for
   another export, and `results-adhoc` for a union of targets.
   `xin snapshot link <snapshot> [dir]` lays out any snapshot the way its build did (`--jobs`: every job at
   `<job id>/<output>`; default directory `results@<bookmark>` or `results@<8 hex digits>`),
   and every bookmark has one, `results@<name>/`. Every view directory in the
   project root (`results/`, `results-*/`, `results@*/`) keeps its outputs alive in `xin store gc`.

## Not yet

Several graph files or includes; result links as GC roots; pruning
unused lock entries.

## After evaluation

Every `xin build` (and every version `xin watch` takes) records a snapshot when it starts:
the graph and the lock before; when it is done, the lock after and each
evaluated job's state and outputs (`held` for what a watcher ran in place of, `superseded` for what a newer version took over or
cancelled). `xin snapshot list|show|diff|bookmark`, `xin job history <job>`.
