---
title: "Store layout"
weight: 60
---

# xin store structure

An overview of the on-disk layout of a xin store. The normative text is `docs/design.md`
(decisions are referenced as D-n). The hashing rules are frozen by
`xin/xin-store/tests/vectors/`. This document only describes; where it disagrees with the
design doc or the code, those win.

## At a glance

```
<store-root>/
├── xin-store.json                       header; written last, so a directory without it is not a store
├── .gitignore                           `*`: a store in a repository stays out of git and jj (D-160)
│
├── o/<sh>/<oh>                          objects: a directory tree or a single file, read-only
├── m/<sh>/<oh>.json                     manifests (without the tree); the commit marker of the object
├── m/<sh>/<oh>.tree                     the manifest's tree, compact; written before the manifest (D-94)
│
├── d/<sh>/<ih>.json                     resolved recipes; b3sum of the file = IH (also fork hosts, D-91)
├── r/<sh>/<ih>.json                     canonical realisation claim (IH → outputs)
├── r/<sh>/<ih>.alt/<hash>.json          alternate claims with different outputs
├── r/<sh>/<ih>.conflict                 empty conflict marker (nondeterminism)
├── x/<sh>/<ih>/<ts>-<rand>.json         execution records: one per attempt, including failures
├── l/<sh>/<hex>                         logs (stdout/stderr), content-addressed
├── p/<sh>/<oh>/<ih-hex>                 "produced by": jobs whose claims name the object
├── p/<sh>/<oh>/ingest-<h>.json          …or the path it was ingested from
│
├── n/<sh>/<nix-hash>-<name>.json        Nix import records, one per Nix store path
├── n/<sh>/<nix-hash>-<name>.archive.json  how an archived Nix path was made (D-106)
├── roots/nix/<nix-hash>-<name>          indirect Nix GC roots (symlinks into /nix/store)
├── roots/tmp/<rand>                     leases of processes that have the store open
├── roots/<project id>.json              roots of the projects that use this store (D-42)
├── roots/<project id>.add               objects glued since that root was refreshed (D-152)
├── roots/<project id>.lock              flock: changing (exclusive) or reading (shared) a root
├── gc.lock                              exists while `xin store gc` runs (D-41)
│
├── s/<sh>/<hex>.json                     snapshots: one per `xin build` / watched version (D-38, D-53)
├── s/<sh>/<hex>.result.json              what happened to a snapshot's jobs (pretty JSON)
├── s/<sh>/<hex>.journal                  a snapshot's jobs as they settle, until its result (D-170)
├── refs/HEAD                            the latest snapshot
├── refs/history/<ms>-<snap-hex>         dated history, one empty file per entry
├── refs/history/<ms>-pruned-<rand>.json where `xin store gc --prune` removed entries (D-105)
├── refs/bookmarks/<name>                named snapshots (shared by all working directories)
├── refs/worktrees/<id>/                 a clone's HEAD, history/ and root (D-68)
├── refs/checks/<ms>-<session>.json      reproducibility checks: one record per `xin check` (D-93)
│
├── failed/<ih-prefix>/<ts>-<rand>/<output> outputs of failed attempts, writable, for inspection
├── failed/<ih-prefix>/<ts>-<rand>/stdout.log, stderr.log   its logs: symlinks into l/ (D-79)
├── failed/<ih-prefix>/ih                the full IH (the prefix: shortest unique, D-79)
├── ext/<sh>/<oh>.json                   references: where the data of a reference stub is (D-62)
├── cache/ingest/<hash of path>.json     per-file stat cache for ingested data (rebuildable)
├── cache/reference/<hash of path>.json  …and for referenced data (D-62)
├── cache/estimates/<hash of group>.json the last runs of a job group, for estimates (D-53)
├── cache/job-estimates/<hash of job>.json  a job's last run, read when it is queued (D-171)
├── tmp/<rand>/…                         staging areas, one per lease
├── tmp/<rand>/roots                     temp roots of that lease (shared stores, D-42)
│
├── glue/   acks/   b/                   created, but not used yet
```

`<sh>` is the shard: the first two characters of the hash, so 256 shard directories per
kind and no "millions of entries in one directory". In paths, hashes are bare lowercase hex,
64 characters (BLAKE3-256). In records they carry a typed prefix: `oh_…`, `ih_…`, `blob_…`,
`log_…`, `snap_…`, `lock_…` (D-25). Nix paths are sharded by the first two characters
of their own (base32) hash.

## The identifiers

| Id | What is hashed | Where it shows up |
|---|---|---|
| **OH** (`oh_`) | an object's Merkle tree (D-7): names, file content, exec bit, symlink targets | `o/`, `m/`, recipe inputs, realisation outputs |
| **IH** (`ih_`) | the canonical bytes of the resolved recipe (D-24) | `d/`, `r/`, `x/`, `failed/` |
| `blob_` | one file's content | manifests (`"h"`) |
| `log_` | a log file's bytes | execution records |
| `lock_` | a TOFU spec (the unpinned input) | `xin.lock` (in the project, not in the store) |

**JSON layout:** `d/` recipes and `s/` snapshots are canonical JSON on one line, because their
id is the hash of the file. Every other JSON file is pretty-printed, deterministically (D-40).

The core indirection: a **job** has an IH. Building it produces **objects** with OHs, and a
**realisation** maps IH → {output name → OH}. Downstream jobs hash the OH of their inputs, not
the IH, so a rebuild that produces the same bytes stops there (early cutoff).

## Header — `xin-store.json`

```json
{"created":1796380200,"encoding":"hex","hash":"blake3-256","kind":"materialized",
 "read":"group","shard_chars":2,"shared":false,"store_id":"<uuid>","xin_store":2}
```
- `store_id` identifies the store when it moves: projects keep name → id plus a path hint.
- `read`: `group` (files 0440, dirs/executables 0550) or `world` (0444/0555) (D-26).
- Opening refuses unknown versions, hashes, encodings or shard widths.

## Objects and manifests — `o/`, `m/`

- An object is a **directory tree** or a **single file**, stored verbatim. Everything is
  read-only, and mtimes are normalized to 1980-01-01 (315532800). Ownership, xattrs and ACLs are not part of
  the object (D-26).
- **An object exists if and only if its manifest exists.** A directory in `o/` without a manifest is a
  leftover from a crash, and the next writer of the same object repairs it. A manifest without
  its object is not an object: it describes one that GC or `xin store forget` removed (they keep
  manifests, so what it referred to stays known, D-146), or that a pruned clone left out
  (D-144). `xin store gc --prune` removes those no kept snapshot names;
  `xin store forget --include-manifests` removes them at once.
- The manifest is deterministic: a pure function of the object's bytes and the scan rules.
  ```json
  {"v":1,"oh":"oh_…","size":1234,"files":3,
   "tree":{"t":"d","e":[["counts.tsv",{"t":"f","x":false,"size":1234,"h":"blob_…"}],
                        ["link",{"t":"l","to":"counts.tsv"}]]},
   "refs":["oh_…"],
   "nix_refs":["/nix/store/…-greet"],
   "abs_refs":[]}
  ```
  - `refs`: other xin objects whose hash occurs in the content (the runtime closure edges).
  - `nix_refs`: Nix store paths whose hash part occurs in the content (D-35).
  - `abs_refs`: allowed ambient absolute paths (D-9.4). Always empty so far.
  - Names and symlink targets that are not UTF-8 are written as `{"b64": "…"}` (D-24).
  - **The tree is kept apart** (D-94): `m/<sh>/<oh>.json` holds everything but `tree`;
    `m/<sh>/<oh>.tree` holds `{"v":1,"oh":"oh_…","tree":{…}}` in the compact encoding. The
    whole manifest above is what remotes send. Format 1 stores (tree inside) are converted by
    `xin store upgrade`.
- **Objects share files** (D-164): a file of 64 KiB or more of a job's output that is a file of
  one of the job's input objects in the same store (content and exec bit) is committed as a
  hard link of it. Objects are read-only, so neither can change the other; removing one
  removes one name.
- **References between objects are relative**: `../../<sh>/<oh>/…` from an object's top level.
  Every object sits at the same depth, so these paths work in any store and in the sandbox.
- **Closure invariant** (D-10): every `ref` resolves to a sibling in the same `o/`, either a real
  object or a **glue stub** (`o/<sh>/<oh>` → a symlink into another store). Every `nix_ref` must
  have an import record in `n/`.
- **References** (D-62): `o/<sh>/<oh>` can also be a symlink to the user's data, outside every
  store, with a manifest in `m/` like any object and `ext/<sh>/<oh>.json` (`{"v":1,"oh":…,
  "path":…}`) saying where the data is. A stub is a reference only while it points where its
  `ext/` record says. Jobs get the data bind-mounted read-only like an object; GC removes the
  stub, the manifest and the record, never the data. When newer content of the same path is
  pinned, the stubs of older content are removed (they would show the new data).

## Jobs — `d/`, `r/`, `x/`, `l/`

- **`d/<sh>/<ih>.json`** holds the recipe exactly as hashed, so `b3sum` of the file is the IH.
  For a build job:
  ```json
  {"v":1,"kind":"build","platform":"x86_64-linux","sandbox":"xin-sandbox-1",
   "base":"oh_…",                                  // or "/nix/store/…"
   "builder":{"argv":["/bin/sh","-e","-o","pipefail","-c","…"],"env":{}},
   "inputs":{"reads":"oh_…",                       // one
             "samples":["oh_…","oh_…"],            // list (order matters)
             "lab":{"s1":"oh_…"},                  // labelled
             "lib":"oh_…/lib/x.py",                // a path inside an object (D-163)
             "tool":"oh_…@tool.py",                // a file seen as …/<hex>@tool.py/tool.py (D-163)
             "py":"/nix/store/…-python3-env"},     // Nix path
   "path":["py"],                                  // inputs whose bin/ goes on PATH
   "outputs":["out"],"salt":""}
  ```
  A fork host's identity (D-91; not implemented yet) is a recipe of its own kind, with no
  outputs and never claimed; its starts are attempts in `x/` like a job's, and its logs hold
  the prelude's output:
  ```json
  {"v":1,"kind":"fork-host","platform":"x86_64-linux","sandbox":"xin-sandbox-1",
   "base":"oh_…",
   "builder":{"argv":["/bin/sh","-e","-o","pipefail","-c","…"],  // the job's script without the body
              "env":{"p_n":"4"}},                     // the prelude's variables only
   "inputs":{"index":"oh_…","builder":"/nix/store/…-python3-env"},  // the prelude's
   "path":["builder"],"cpus":4}
  ```
- **`r/<sh>/<ih>.json`** is the canonical claim, `{v, ih, outputs, by, first_seen, exec, sig}`.
  The first writer wins (`link(2)`). A later build with *different* outputs goes to
  `<ih>.alt/<hash>.json` and creates `<ih>.conflict`, which blocks downstream jobs (D-4, D-22).
  There are no acknowledgements: the job must be made deterministic, which gives it a new IH (D-93).
- **`x/<sh>/<ih>/<ts>-<rand>.json`** has one record per attempt: status (`ok`, `exit`, `signal`,
  `oom`, `timeout`, `commit`, `mismatch`: a netbuild's output wasn't its pin, `detail: {expected,
  got}`), host, uid, xin version, requested and used resources (cgroup v2: CPU,
  peak memory, IO, pids, OOM kills), log ids, outputs, the `failed/` location, and captured
  absolute paths (up to 100 with excerpts, plus a total). `snapshot` names the build it was started
  for, `check` the `xin check` session that ran it again (D-93), else `null`. A result's
  reproducibility is read from these: the successful runs whose outputs are the canonical claim's,
  and those (or `mismatch` records) that gave others. A placed job's records are in the project
  store, its claim in the store it is placed in.
- **`l/<sh>/<hex>`** holds stdout and stderr, content-addressed. Uncompressed for now (zstd is planned).
- **`p/<sh>/<oh>/`** is the way back from an object to where it came from (D-37). There is one empty
  file per producing job, named by IH and written right after the claim, plus `ingest-<h>.json`
  (`{path, first_seen}`) per ingest source. It is many-to-many, because identical outputs from different jobs
  share one object.

**From an object to its logs:** `o/<sh>/<oh>` → `p/<sh>/<oh>/<ih>` → `x/<sh>/<ih>/*.json` (the runs
whose `outputs` contain the OH) → `logs.stderr` / `logs.stdout` → `l/<sh>/<hex>`. Or simply
`xin job log <job id | oh prefix | ih prefix>`.

## Nix — `n/`, `roots/nix/`

- **`n/<sh>/<nix-basename>.json`**: one record per imported Nix store path (D-14):
  ```json
  {"v":1,"store_path":"/nix/store/…-msg","nar_hash":"sha256-…","nar_size":128,
   "nix_refs":[],"sigs":[],"mode":"rooted","oh":null}
  ```
  `mode` is `rooted` (the content stays in the host's `/nix/store`) or `copied` (a xin object `oh`,
  made by `xin store nix archive`, D-106). A closure is the transitive `nix_refs`, so environments that share
  dependencies share records.
- **`n/<sh>/<nix-basename>.archive.json`**: how an archived Nix path was made (D-106):
  ```json
  {"v":1,"store_path":"/nix/store/…-hello-2.12.2","drv":"/nix/store/…-hello-2.12.2.drv",
   "sources":{"":"/nix/store/…-source","nixpkgs":"/nix/store/…-source"},
   "paths":["/nix/store/…-hello-2.12.2.drv","/nix/store/…-hello-2.12.2.tar.gz",…],"at_ms":…}
  ```
  `paths`: its derivations, plain sources, FOD outputs and evaluation sources, all imported as
  `copied`. GC and pruned clones keep them with the path; jobs don't mount them.
- **`roots/nix/<nix-basename>`**: symlinks registered as indirect Nix GC roots, one per
  *requested* path. Nix keeps the rest of the closure alive.
- What a `nix` node resolved to is pinned in the project's `xin.lock`, not in the store (D-23, D-35).

**Fetches** (D-39) are jobs too: their recipe in `d/` is the content identity
(`{kind: fetch, type: url, sha256, unpack}` or `{…, type: git, commit, submodules}`), they get a
realisation, and every download writes an `x/` record (`kind: fetch`) with the stderr of curl/git/tar.
Its `status` is `ok`, `failed` (`detail`: the error), or `mismatch` when the content isn't the pin
(`detail: {expected, got}`, sha256 hashes or commits); `check` names the check session (D-93)
that downloaded it again, else `null`.

**Ingests and references** have no recipe, but `xin check --include ingests,references` (D-144)
reads their data again: its records (`kind: ingest|reference`, `status: ok|mismatch`, `detail:
{expected, got}`, `check`, `source`) are kept by the IH of `{v, kind, outputs: {out: oh}}`, whose
recipe goes to `d/`. Content that differs gets its manifest in `m/` without an object, so
`xin job diff --conflict` can name the files.

## Snapshots and history — `s/`, `refs/` (D-38)

A **snapshot** is written when a graph arrives (every `xin build`, every version `xin watch`
takes, D-53): `s/<sh>/<hex>.json` (`snap_` id, canonical JSON) holds what was given:
```json
{"v":2,"parent":"snap_…","time_ms":…,"project_vcs":{"git":"<commit>","dirty":false},
 "graph":"oh_…","config_before":"oh_…","targets":[],"sources":{"main.py":"oh_…"},
 "target_outputs":{"report":["out"]}}
```
`graph` is the graph file and `config_before` the lock file, stored as single-file objects in
`o/`. `sources` (D-66; only if the graph names any) are the files the graph was made from,
stored the same way (`null`: the file was gone). `target_outputs` (D-114) are the job outputs
the build's result view links, by job id: what GC keeps of an older snapshot. `ephemeral`
(D-115) lists the ephemeral jobs, whose outputs GC keeps only where `target_outputs` names them. In a jj repository, `project_vcs` is
`{"jj":{"change":"…","commit":"…","op":"…"}}`: the working-copy commit and the operation
after jj snapshotted it. Then `refs/history/<ms, 15 digits>-<snap hex>` (empty; the name is the entry) and
`refs/HEAD` (`snap_…\n`, written to a temporary file and renamed) are written. Build execution
records name the snapshot they were started for. When that version is done, superseded or
stopped (Ctrl-C or `x`: its unfinished jobs are `interrupted`),
its **result** `s/<sh>/<hex>.result.json` (pretty JSON, written once) says what happened:
```json
{"v":1,"end_ms":…,"config_after":"oh_…",
 "jobs":{"count":{"state":"built","ih":"ih_…","outputs":{"out":"oh_…"},"store":null,"wall_ms":12,"conflict":false},
         "analyse":{"state":"failed","ih":"ih_…","why":"exit code 2","record":"x/…","kept":"failed/…"},
         "slow":{"state":"superseded","ih":"ih_…"},
         "tools/jq":{"state":"resolved","nix_path":"/nix/store/…"}}}
```
A snapshot without a result was killed (or is still running). Readers see both merged.
While it runs, the build appends each job's entry as it settles to its **journal**
`s/<sh>/<hex>.journal`: one line per job, `{"entry":{…},"job":"…"}` in canonical JSON, the entry
as the result will have it (the last line for a job wins; a line cut short is skipped). It is
removed once the result is written; a killed build leaves it. `xin snapshot failed` reads it.
Bookmarks are files like HEAD. Read them with `xin snapshot list|show|diff|bookmark` and
`xin job history <job>`; `xin job log <job id>` uses them to find failed jobs.

A **check session** (D-93) is `refs/checks/<ms, 15 digits>-<session>.json` (pretty JSON), written
when `xin check` starts running jobs (every job `pending`) and again when it is done (`end_ms`
set; still `null`: interrupted). Precious, like the rest of `refs/`:
```json
{"v":1,"session":"9f3c…","start_ms":…,"end_ms":…,"snapshot":"snap_…","argv":["check","--times","2"],
 "host":"…","times":2,"cold":false,"vary_cores":false,"kinds":["builds","placed"],
 "skip":["qc/**"],"skipped":["qc/fastqc"],
 "jobs":{"align/s1":{"ih":"ih_…","group":"align","outcome":"same"},
         "rand":{"ih":"ih_…","group":"…","outcome":"differs","before":{"out":"oh_…"},"outputs":{"out":"oh_…"}},
         "slow":{"ih":"ih_…","group":"…","outcome":"unchecked","why":"the time budget (--budget) was used up","cpus":2}}}
```
`outcome` is `same`, `differs`, `failed`, `unchecked`, `skipped` or `pending`; `cpus` is set when
`--vary-cores` changed the count. A netbuild or fetch that differs has `before` and `outputs` as
`{"out": "oh_…"}` (netbuild) or `{"sha256": "<hex>"}` (fetch): the pin and what came. `kinds`
are the kinds of job checked (`--include`, `--exclude`). `xin check report` and `xin job diff --conflict` read these and the
execution records.

## Process state — `roots/tmp/`, `tmp/`, `failed/`

- **`roots/tmp/<rand>`**: a lease `{host, boot_id, pid, since}` for each process that has the
  store open for writing. On opening, leases of dead processes on the same host are removed.
- **`tmp/<rand>/`**: that lease's staging areas. Builds write their outputs here (bind-mounted into
  the sandbox), so a commit is a same-filesystem `rename`. `tmp/` is always inside the store.
- **`failed/<ih-prefix>/<attempt>/<output>`**: the outputs of a failed attempt, made writable
  again. The directory is named by the IH's shortest prefix (8 hex digits or more) no other
  job of the store shares, chosen at its first failure; `failed/<ih-prefix>/ih` holds the full
  IH (D-79). `xin failed list | gc [-n] [--yes]`, `xin job enter <job | attempt>` (D-34).

- **`cache/ingest/`** maps an ingested path to its OH, with the stat data (size, mtime, ctime,
  inode, device, mode) and `blob_` hash of every file (D-62):
  `{"v":2,"path":…,"oh":…,"files":[["rel/path","<stat>","blob_…"],…]}`. A file whose stat
  differs is read again; the others keep their hash. A changed object is staged from the
  previous one: its unchanged files are hard links of the previous object's files. `cache/reference/`
  is the same for references. Deleting `cache/` is always safe: everything is read once.

The project around the store (D-36) holds `xin.json` (the graph), `xin.lock` (pins) and
the result views (D-60, D-61): `results/` for the default export, `results-<export>/` and
`results-adhoc/` for other targets, their `-live` and `-partial` states, all relative
symlinks into `o/`, and views of other snapshots in `results@<name>/` (D-55). None of
them is in the store. See `docs/content/reference/graph-format.md`.

## Shared stores (D-42)

A store created with `xin store init --shared` is meant for several users and projects. A
project uses it by declaring it in its graph's `stores` (`{name, path, id}`, in lookup order;
see `docs/content/reference/graph-format.md`). When a build node's IH has no usable realisation in the project store, the attached
stores are asked in order (also for fetch nodes with a known pin, and for ingested data by its
hash). A hit is **glued** in: a stub `o/<sh>/<oh>` → the object in the
shared store for every object of the outputs' runtime closure, plus copies of the `n/` records
of its Nix closure. A shared store never holds stubs itself.

- **`roots/<project id>.json`** in the shared store: `{v, project, path, host, uid, updated,
  objects}`, the project store's stubs into this store. The project id is the project store's
  `store_id` (a clone's: `<store_id>-<clone id>`). It is rewritten after every `xin build` and
  `xin store gc` of the project, and removed when the project has no stubs there any more, or by
  `xin store unroot`.
- **`roots/<project id>.add`**: `oh_…` lines, the objects the project glued since its root was
  last rewritten. Glueing appends them *before* it makes the stubs, so a process that dies
  before rewriting the root leaves no stub the store's GC may take from under it (D-152);
  rewriting the root folds them in and removes the file. GC reads both.
- **`roots/<project id>.lock`**: an `flock` held exclusively while a root is glued to or
  rewritten (the rewrite reads the project's stubs under it), shared while GC reads it.
- **`tmp/<lease>/roots`**: `oh_…` and `/nix/store/…` lines, appended by the lease's process
  before it uses an object (commits, cache hits, build inputs, glue, Nix imports). Then it waits
  for a running GC, then it checks the object is there.
- `xin store list` (the project's stores), `xin store roots` and `xin store unroot <id>` (a
  store's project roots).
- **Placement** (D-43): a build node with `meta.store` stages its outputs in that store,
  copies in what they reference (objects and Nix imports), commits and claims there; the
  project store gets stubs. Logs, the execution record and failed attempts stay in the project.
- **Locations** (D-45): `xin store locations verify` lists jobs whose latest result isn't held
  and claimed by the store `meta.store` names; `xin store locations makeitso [--remove]` copies
  them there (an `x/` record with `kind: copy` in both stores, and a snapshot with state
  `placed`) and with `--remove` drops the other copies (a GC of each other store limited to
  those objects).
- **Moving:** stubs and Nix GC roots (`roots/nix/*`) hold absolute paths. After a shared store
  moved, fix its `path` in the graph; then (as after the project moved) `xin store attach`
  re-registers the Nix roots and repoints broken stubs.

## How an object gets in (D-28)

1. The job writes into `tmp/<lease>/<stage>/`.
2. **Seal**: one pass that rejects special files, normalizes modes and mtimes, hashes and scans for
   references (xin and Nix) and captured absolute paths (sandbox root, store root, …).
3. **Closure check** against `o/` and `n/`.
4. `syncfs`.
5. **Place**: `rename` the directory to `o/<sh>/<oh>` (already there means a duplicate, which is fine), or
   `link` a single file.
6. **Commit**: rename the manifest to `m/<sh>/<oh>.json`.

Then the execution record goes to `x/`, and on success the claim goes to `r/`. Readers can rely on
*objects → manifests → realisation*: nothing points at something that wasn't committed first.

## Not used yet

These directories are created by `xin store init` but nothing writes to them yet:

| Dir | Planned for |
|---|---|
| `glue/` | registry of glue stubs (the stubs themselves live in `o/`) (§5.3) |
| `acks/` | nothing: conflict acknowledgements were dropped (D-93) |
| `b/` | blob representation for remote stores (§6.3) |

## Removing things

Objects are read-only by design, so `rm -rf` fails. Use `xin store rm [PATH] --yes`; it refuses
while other processes hold leases (`--force` doesn't). Use `xin failed gc --yes` for kept
failures. `xin store forget <job|export|glob>` removes their outputs as GC does, keeping their manifests
(D-92, D-146); a build brings them back when it needs them, from a remote or by running the job
again. `--include-manifests` removes the manifests too. An object deleted by hand counts as
absent and is put back by the next build that makes it. `xin store rm`, `xin failed gc` and
`xin store gc` with `--trim`, `--prune` or `--failed` only say what they would do without
`--yes` (D-148).

`xin store gc [-n] [--trim] [--prune] [--failed] [--yes] [--days N | --before DATE] [-v]`
(D-41, D-148) deletes the objects that no snapshot in a history, result link or snapshot
graph/lock needs. A snapshot keeps its build closure: every job's outputs (but those of
ephemeral jobs its view doesn't link, D-115), Nix path and recipe inputs and base. With
`--trim`, only the snapshots inside the retention window do: HEADs, bookmarks, snapshots named
by a `results@<snap>/` view, today, the last earlier day with changes, and the earliest and
median build of each of the 30 days with changes before that (or with `--before`, those made
since DATE); the others keep their graph, lock and sources. It removes unused `roots/nix`
links, and keeps unused *ingested* objects whose source has changed or is gone (possibly the
only copy), unless pruning; those whose source still holds them (by the
ingest stat cache, nothing read) are deleted (D-143). `--failed` empties `failed/`.
Deletion is two-phase: the manifest goes, the object is renamed to `.trash-*` within its shard,
then the owner sweeps it (also on every open); `xin store sweep` (as root, e.g. from cron)
sweeps all trash, for users who never come back. Realisations and all records stay (until
`--prune`, below). GC of a project
store needs the store to itself: it refuses while other processes have it open, and builds that
start meanwhile wait for it.

`xin store gc --prune` (D-105, D-148) is the only thing that deletes snapshots. Before
collecting as `--trim` does, it removes the history entries and `s/` files of the snapshots
outside the retention window, then the `d/` recipes, `x/` records and kept failed attempts
of every IH that no kept snapshot has and whose realisation's outputs are gone, the failed
records of a job (by `job_id`) that has a later successful one, and every `l/` log no remaining
record names, and from the project's `xin.lock` the entries no kept snapshot used that were
pinned before the oldest kept one (D-113). Each run of removed entries gets a marker,
`refs/…/history/<first ms>-pruned-<rand>.json` (`{"v":1,"first_ms","last_ms","count","at_ms"}`),
which readers of entries skip: its name has no snapshot hash. Realisations (`r/`, `p/`) stay.

GC also honours the project roots (`roots/*.json`) of every store, and the temp roots of every
other lease. In a **shared store** it doesn't need the store to itself: it takes `gc.lock`, then
reads the temp roots, while users write their temp root, then check the lock (D-42). Roots not
refreshed for `--stale-days` (90) are reported but honoured; `xin store unroot` drops one. Of
`failed/`, a shared store's `xin failed gc` removes only the user's own attempts.
