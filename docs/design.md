# xin — design document

Status: **draft, round 4 (2026-12-04)**. The focus of this round is the **store format** (§4–§6),
because it is the hardest thing to change later. Everything else is sketched only far
enough to make sure the format has the hooks it needs.

Conventions: **D-n** marks a decision, which can still be revised until the format is frozen.
**Q-n** marks an open question (collected in §11). **H-n** marks a format *hook*: a field or
slot that exists now so a later feature doesn't need a format change.

---

## 1. Goals and non-goals

### Goals
1. **Output-content-based tracking.** A node's identity is derived from the *content* of
   its inputs, not from their definitions. A node whose inputs were rebuilt but came out
   byte-identical is not rebuilt (early cutoff).
2. **A flexible store topology.** Project-local stores, shared on-disk stores, read-only
   remote stores and pushable remote stores, several of them used by one project. Stores
   are **relocatable**: `mv` a store or project, and it still works.
3. **Iterative scientific work.** This covers provenance, reproducibility checks, history with
   rollback and diff, an interactive rebuild loop, resource-aware scheduling, cost-aware GC,
   fork hosts, and input-reduction hints.

### Non-goals (for now)
- Building general software *for now*. Toolchains come from **Nix** and are imported into
  xin stores (§6.4). Building software in xin is in scope **long term**, so the format must not
  rule it out. See the self-reference caveat in §5.1.
- ~~A composition story for input configurations.~~ Composition is the graph program's job
  (D-99); flakes are the cautionary example, and D-99 says why.
- Windows. macOS is "nice to have", Linux (incl. HPC clusters without root) is the target.
- A daemon. xin must work on HPC clusters where users have no root and can't run services.
- Stores and projects on network file shares (NFS, SMB): D-56. A store lives on local disk
  (SSDs); other machines reach it through `xin serve` and remotes.

---

## 2. Glossary

| Term | Meaning |
|---|---|
| **Object** | An immutable file or directory tree in a store, named by its output hash. |
| **OH** (output hash) | The Merkle hash of an object's content (§4.3). |
| **Recipe** | The full description of how to produce one or more named outputs. |
| **Resolved recipe** | A recipe in which every input is given by its **OH**. |
| **IH** (input hash) | The hash of the canonical encoding of a *resolved* recipe. |
| **Realisation** | A claim: "recipe IH produced outputs {name → OH}". |
| **Job id** | The stable name of a node across edits of the graph (`align/sample_07`). It is *not* part of IH. See §3.7. |
| **FOD** | A fixed-output recipe (a download): its output hash is declared up front. See §3.6. |
| **Snapshot** | A record of one evaluation of the project graph: job id → (IH, outputs), plus the configuration. |
| **Store** | One physical location that holds objects and/or metadata. |
| **Store set** | The ordered set of stores that one project uses: the "virtual combined store". |
| **Runtime closure** | The objects an object references (found by scanning), transitively. |
| **Build closure** | Everything needed to *produce* an object: inputs, the tools, and their runtime closures. |

---

## 3. The core model

### 3.1 Two hashes, one indirection
```
 recipe (unresolved) ──resolve inputs to OHs──▶ resolved recipe ──hash──▶ IH
                                                                         │
                                       realisation table: IH ──▶ {out: OH, ...}
                                                                         │
                                                  object lookup: OH ──▶ which store has it?
```
This is the same model as Nix's *content-addressed derivations* (RFC 62: "resolved
derivations" + realisations), Bazel's action cache + CAS, and Shake's early cutoff.
That model is proven. What's new in xin is the store topology and the workflow layer, so
we should copy the core model's known-good parts and avoid its known pitfalls (self-references
and realisation trust; see §5 and §6.4).

### 3.2 Resolution: the "one-and-a-half problems"
For each node, in topological order:
1. **Do we know the outputs for this IH?** Look IH up in the realisation tables of the store set.
   This requires every input's OH, so resolution walks the graph from the roots downward.
2. **Do we *have* those outputs mountable?** Look the OH up in the object stores.

The "half" problem has a useful consequence. **If a node is realised and *its* consumers are
realised too, the node's object is never needed.** We only need the objects on the frontier
the user actually wants, plus the build closures of the nodes we really have to run. Bazel calls
this "build without the bytes". It means:

- **D-1:** Realisations and objects are separate, and they are replicated and garbage-collected
  independently. Realisations are tiny and precious; objects are large and disposable.
- Pulling from a remote store is lazy: fetch the realisation records eagerly and the objects only when needed.

### 3.3 What goes into IH and what doesn't
**D-2.** The resolved recipe is split into a hashed part and an unhashed part:

| Hashed (identity) | Not hashed (execution hints / metadata) |
|---|---|
| recipe format version | job id, description, tags |
| platform (`x86_64-linux`) | resources: cores, RAM, GPU, timeout |
| builder: tool refs (Nix paths / xin OHs), argv, explicit env | store placement (which store the outputs go to) |
| **base environment** (D-16): `drv.base`, usually a Nix node | whether a fork host is used (§7) |
| **prelude** (fork-host code and its deps, §7) | |
| inputs: name → OH | priority, retry policy |
| declared output names | the precious/disposable GC class |
| sandbox profile (D-29: uid/gid, umask, env defaults, ambient path allowlist) | fork-host eligibility |
| a user-bumpable `salt` (to force a rebuild) | |
| the CPU it names, if any (D-210) | |

If a resource setting *does* change the result (e.g. a multithreaded reduction with
non-associative floats), the user has to promote it to an explicit, hashed parameter. That makes
the nondeterminism visible instead of silently folding it into the identity.

**D-29. Build jobs don't talk to the outside world. Period.** There is no network and no opt-out.
Downloads are not build jobs. They are `fetch` jobs, run by xin itself *outside* the sandbox
(D-30). The sandbox profile is part of IH and fixes everything that would otherwise leak the
invoking user into the bytes:
- uid/gid inside the user namespace are 1000:100, with a fixed `/etc/passwd`/`/etc/group`
  (user `xin`). `tar`, `zip` and `cpio` record owners, so a real uid would make outputs depend on
  who ran the build.
- `umask 022`, `SOURCE_DATE_EPOCH=315532800`, `TZ=UTC`, `LC_ALL=C`, `HOME=/homeless`.
- Objects committed by other users show up as `nobody` inside the namespace. The profile sets
  `git config safe.directory '*'` so that git doesn't refuse them.

`d/<sh>/<ih>.json` holds **exactly the hashed part**, byte for byte. The unhashed part travels
with the snapshot and the execution records, where job id, resources and placement are
recorded.

### 3.3a Canonical encoding of hashed records
**D-24.** Every JSON record whose hash is its identity is encoded as **RFC 8785 canonical JSON
(JCS)**, with these restrictions. It applies to resolved recipes (IH), snapshots (`s/`), TOFU
lock keys (D-23), and any future content-addressed record.

1. **The hash is computed over the file's bytes.** IH = BLAKE3-256 of the file's bytes, with no wrapper or
   prefix. Because the encoding is hex (Q-9), `b3sum d/<sh>/<ih>.json` prints `<ih>`, so anyone can
   verify a recipe with standard tools. Object hashes (D-7) are domain-separated by their
   `xin-file`/`xin-dir`/`xin-link` tags, so they can't collide with record hashes.
2. **Bytes:** a value that may hold arbitrary bytes (file names, argv, env values) is written as a
   plain JSON string **if and only if** it is valid UTF-8, and as `{"b64": "<RFC 4648 base64,
   padded>"}` otherwise. The "only if" part is what makes the encoding canonical: valid UTF-8 written as b64 is
   rejected on read. The schema says which fields are "string-or-b64", so a user value
   that merely looks like `{"b64": …}` is never misread. This is the same convention as the manifests (§4.3).
3. **Numbers:** integers only, within ±(2^53 − 1). **Floats are not allowed in hashed
   records.** A float parameter is passed as a string, so the user decides whether `0.1`
   and `0.10` are the same parameter. This sidesteps JCS's number-serialization edge
   cases completely.
4. **Unicode is not normalized.** Strings are hashed as the bytes they are. NFC and NFD
   forms of the same text are different identities, consistent with treating file names as raw bytes.
5. **Every record has a version field.** A record carries `"v"` (P4), so a format change creates new hashes and never
   reinterprets old ones.
6. **Readers check everything.** A reader that loads a hashed record re-encodes it and compares the bytes
   and the hash. A mismatch means the record is corrupt or was written by a non-canonical
   writer, and it is rejected. The writer is tested against golden vectors.

Non-hashed records (manifests, realisations, execution records, acks) use the same encoder
for consistency, but they are never re-verified byte for byte.

D-7, D-24 and D-25 are frozen by the golden vectors in `xin/xin-store/tests/vectors/`.
They are checked by the Rust implementation (`cargo test`) and by an independent Python one
(`tools/xin_ref.py`). **Any change to `expected.json` is a store-format change.**

### 3.3b Typed hash prefixes
**D-25.** Whenever a hash appears as a **value** (in JSON records, CLI output, logs, error
messages), it carries a type prefix with `_` as separator:

| Prefix | What | Computed as |
|---|---|---|
| `oh_` | object (output) hash | Merkle root, D-7 |
| `ih_` | input hash = resolved recipe | BLAKE3 of the record bytes, D-24 |
| `blob_` | raw file content | plain BLAKE3 of the content (`b/`, per-file hashes in manifests) |
| `snap_` | snapshot | BLAKE3 of the record bytes |
| `log_` | log | BLAKE3 of the stored (compressed) bytes |
| `lock_` | TOFU lock key | BLAKE3 of the canonical unpinned spec, D-23 |

- **Why:** the same file has two different 64-hex hashes, its `oh_` as a single-file object
  and its `blob_`. Without prefixes these are indistinguishable when debugging.
- **`_`, not `:`:** most terminals treat `:` as a word boundary. With `_`, double-clicking
  `oh_3fa9…` selects the whole id.
- **No prefixes in filenames inside the store.** The directory already gives the type
  (`o/`, `d/`, `s/`, `b/`, `l/`). Bare names keep `b3sum d/<sh>/<ih>.json` printing exactly the
  filename. References *inside objects* (`../../<sh>/<hex>/…`) are bare hex too, and
  the reference scanner looks for 64-hex runs.
- **Part of the hashed bytes:** recipes hold `oh_` values for their inputs, so this is frozen
  together with D-24. Readers reject a prefix in a field that expects a different type.
  In the code each kind is its own type (`Oh`, `Ih`, `Blob`, `Snap`, `Log`, `Lock` in
  `xin-store/src/hash.rs`), so mixing them up doesn't compile; reading one refuses another
  prefix. The untyped `Id` is only for places that accept several kinds.
- **Abbreviations:** the CLI accepts unique prefixes of the hex part (`xin show oh_3fa9`). The
  type tells it which table to search, so `oh_3fa9` can't be confused with `ih_3fa9`.
- **The algorithm is not in the prefix.** The store header pins BLAKE3-256 and every record is
  versioned. If the hash algorithm ever changes, it gets a new prefix generation (`oh2_`, …).
- In this document, placeholders like `<oh>` inside JSON examples stand for the prefixed value
  (`"oh_…"`). In paths they stand for the bare hex.

### 3.4 Granularity: named outputs
A job writes several files, and consumers often use only some of them. If a consumer depended on
the whole output tree, a change to `plot.png` would invalidate a consumer of `counts.tsv`.

**D-3.** A recipe declares **named outputs**. Each output is a *separate object* with its own OH,
and a dependency edge points at one `(producer, output-name)`. The default output is `out`.
We cannot depend on a *subtree* of a single object, because references in the consumer's
output would then point at an object whose identity is not in the consumer's IH (see §5.1).

### 3.5 Non-determinism
One IH can be realised to different OHs (an unseeded RNG, timestamps, thread races).

- **D-4 (decided):** nondeterminism is the main enemy. **The first claim wins.** A later,
  different claim is kept as an *alternate*, and a **conflict marker** is written (§4.5). xin then
  **complains loudly**: on every run that touches a conflicted IH, in `xin status`, and in the
  reproducibility report. Detection comes for free on every rebuild, and `xin check` rebuilds on purpose to compare.
- **D-22: a conflict blocks downstream jobs** (decided, Q-12). Consumers of a conflicted IH
  are not run until the conflict is **acknowledged**. Independent parts of the graph keep
  building. An acknowledgement is a precious, project-local record,
  `acks/<sh>/<ih>.json` = {who, when, choice} (**replaced by D-93: there are no
  acknowledgements; the job must be made deterministic**). The choice was one of:
  - `accept`: use the canonical claim,
  - `rebuild-and-compare`: gather more evidence first,
  - `declare-nondeterministic`: this also sets the flag on the job.
  Acknowledgements are per project, not per store: a conflict found in a shared store blocks every
  project that uses that IH, and each of them decides for itself. (→ Q-15)
- ~~A job can be declared `nondeterministic = true`.~~ Dropped by D-93: tools that cannot be made
  deterministic are not supported.
- A nondeterministic node defeats early cutoff for everything downstream. The tool should report
  these "cutoff breakers" prominently, because they are what make iteration slow.

### 3.6 Fixed-output recipes (downloads)
**D-17.** A FOD declares its expected output in the **upstream's** hash format, because that is
what data providers publish (`sha256`, sometimes `md5`, of a single file, or a tree hash).
- It is a `fetch` job (D-30): xin's own fetcher downloads it, outside the sandbox. The URL and mirrors are *not* in IH. IH = H(kind=fixed, expected
  hash(es), output names, unpack mode), so moving to a different mirror changes nothing.
- After the fetch, xin verifies the declared hash, computes the xin OH and records an
  ordinary realisation IH → OH. "Do we have sha256:abc…?" is then simply a realisation lookup.
- The leaves of every build graph are FODs, sources (§4.8) and Nix imports (§6.4). That is
  what makes push selectors like "everything needed to rebuild offline" well defined (§6.5).

### 3.6a Job kinds
**D-30.** We avoid Nix's "everything is one kind of derivation" trap. Each **kind** is its own
declaration, with its own record schema, identity rule and execution path:

| Kind | Network | Inputs | Identity (IH) | Executed by |
|---|---|---|---|---|
| `build` | none, ever (D-29) | store objects | resolved recipe (D-2) | user code in the sandbox (D-31) |
| `fetch`, pinned | yes | none | expected hash(es) and unpack mode (D-17) | xin's built-in fetcher, outside the sandbox |
| `fetch`, unpinned (TOFU) | yes | none | URL spec = lock key (D-23) | same; the result is pinned into the lock |
| `ingest` | n/a | a local path | its OH | nothing runs: hash and reflink/copy (D-18) |
| `nix` | Nix's | a flake (+ attr or expr), or an expr over store objects (D-84) | the resulting store path(s) | Nix evaluates and builds; xin pins (D-23) and imports (D-14, D-35) |
| `netbuild` | yes | store objects | its output's OH (D-83) | user code in the sandbox, with network |
| `literal` | n/a | text in the graph | its OH | nothing runs: the files are written and committed (D-85) |
| `impure` | if declared | store objects, and declared paths and devices of the host | its output's OH (D-197) | user code in the sandbox with the declared holes, only when the command line says so |

- Pinned and unpinned are two *states* of one `fetch` declaration. The lock file moves a fetch
  from one state to the other. Downstream jobs never notice, because they key on the OH.
- **Fetchers are xin-provided only, and declarative** (URL + unpack mode): http(s) first,
  others later. There are no user-written fetch scripts. Otherwise fetch jobs would become
  the back door for computing with network access. Computing with network access is the
  separate, explicitly impure kind `netbuild` (D-83): user code in the sandbox, with network,
  identified by its output alone.
- **Credentials** (tokens for data portals) are secrets (D-97): opaque inputs known by name,
  only for fetches (as an http header) and netbuilds. Proxy variables are passed to netbuilds
  (D-83). Today's built-in fetchers run in the xin process with the user's environment.
- The leaves of every build graph are `fetch`, `ingest` and `nix` nodes. (A `nix` node with
  inputs, D-84, and a `netbuild` are not leaves: they consume objects.)

### 3.7 Job ids
A **job id** is the identity of a node *across edits of the graph*. IH can't play that role
because every edit changes it.

- **Syntax:** `/`-separated segments of `[A-Za-z0-9._+-]`, for example `align/sample_07`. A job
  id is unique within one snapshot.
- **Who assigns it:** the graph definition. The first proposal was **the job's location in the
  project's result view**: the job's outputs appear at `<result-view>/<job id>/<output name>`.
  Scientists think in "where is my output", so one string serves as both the node name and the
  navigation path. D-60 dropped that for declared trees; D-61's exports bring it back for
  the exported jobs only: an export lays its jobs out by job id. How ids are assigned: D-95.
- **What uses it:** history and diff ("what changed for `align/sample_07` between
  run 3 and run 4"), the interactive mode (matching a running job to a node of the new graph),
  resource learning (the last max RSS of the same job id), GC weighting, and the execution records.
- **What it is not:** it is not part of IH. Renaming a job costs no compute, because the
  realisation is found by IH. Two job ids with identical recipes share one build.
- **Renames:** a snapshot entry may carry `renamed_from`, so the history stays connected.
  Without it, a rename reads as a deletion plus an addition.

**The identifiers of a node.** Each one answers a different question:

| Id | Answers | Lifetime | Stored where |
|---|---|---|---|
| **job id** | "which node of *my project* is this, over time?" | as long as the user keeps the name | snapshots, execution records |
| **IH** | "have we (or anyone) done *this exact computation* before?" | forever, global | `d/`, `r/`, `x/` |
| **OH** (one per named output) | "do we have *this data*?" | forever, global | `o/`, `m/`, `b/` |

The relation is job id →(per snapshot)→ IH →(realisation)→ {name → OH}. These are not
redundant: Nix has only the last two and gets away with it because it has neither early cutoff
nor history. The job id is the only one a user ever types. The other two appear in the
navigator only as short prefixes.

A fourth, internal-only hash exists during evaluation: the hash of the *unresolved* recipe
(inputs given by upstream job id + output name). Its only use is to tell, before upstream jobs
have finished, whether a node has changed (interactive mode, §7). It is never stored as an
identity.

---

## 4. Store format v1 (today's focus)

### 4.1 Principles
- **P1. Plain files are the source of truth.** There is no database as an authority. Plain
  files, write-once records and atomic `rename(2)` need no server process, rsync cleanly, and can
  be served over dumb HTTP as a read-only remote (§6.3). (This was first argued from shared
  stores on NFS; network file shares are out of scope now, D-56.) Any index (SQLite, etc.) is a **rebuildable cache** that lives on local
  disk.
- **P2. Nothing in the store metadata contains an absolute path.** That is what makes a store
  relocatable. The single exception is *glue* (stub symlinks, §5.3). Glue is machine-local, marked
  as such, and regenerable.
- **P3. Write-once.** A record or object is never modified after it is committed. Corrections
  are new records.
- **P4. Every record carries a format version.** Readers refuse versions they don't know, and they
  never guess.

### 4.2 Layout
```
<store-root>/
  xin-store.json            store header (D-5)
  o/<sh>/<oh>               objects: materialized trees or single files (D-6).
  m/<sh>/<oh>.json          manifests: sizes, references. Commit marker for o/<sh>/<oh>.
  m/<sh>/<oh>.tree          the manifest's Merkle tree, compact (D-94); written before the manifest
  d/<sh>/<ih>.json          resolved recipes: the exact hashed bytes (D-24), b3sum = IH
  r/<sh>/<ih>.json          canonical realisation claim
  r/<sh>/<ih>.alt/<hash>.json   alternate (differing) claims
  r/<sh>/<ih>.conflict      conflict marker (D-4)
  p/<sh>/<oh>/<ih>          "produced by" index: the jobs whose claims name this object (D-37)
  p/<sh>/<oh>/ingest-<h>.json   …and the paths it was ingested from
  acks/<sh>/<ih>.json       conflict acknowledgements (D-22); project stores only
  x/<sh>/<ih>/<ts>-<rand>.json  execution records: every attempt, including failures
  l/<sh>/<hash>.zst         logs (content-addressed, zstd)
  s/<sh>/<hash>.json        snapshots (content-addressed)
  refs/                     mutable named pointers (project stores: history, HEAD)
  roots/                    GC roots registered by projects using this store
  glue/                     machine-local stub symlinks (§5.3); never copied, never served
  n/<sh>/<nix-basename>.json  Nix imports, sharded by the Nix hash (§6.4)
  ext/<sh>/<oh>.json        pinned external sources (§4.8); project stores only
  b/<sh>/<blobhash>         (dropped by D-49: remotes transfer manifest + content stream)
  tmp/                      staging; same filesystem as o/, so rename is atomic
  cache/                    optional rebuildable indices; never authoritative
```
`<sh>` is the first two characters of the hash (a shard). Hashes are the full 256 bits. The
encoding is **lowercase hex** (64 characters; decided, Q-9). With 2-character shards there are 256 shard directories.

**D-5. Store header** (`xin-store.json`):
```json
{ "xin_store": 1, "store_id": "<uuid>", "hash": "blake3-256", "encoding": "hex", "shard_chars": 2,
  "kind": "materialized", "read": "group", "shared": false, "created": 1796380200 }
```
Projects refer to stores by **name → store_id** plus a *path hint*. If the path changes, the store
is re-found by its id, so relocation is a config update and not a rewrite.

**D-6. `o/` is sharded like everything else, `o/<sh>/<oh>`, but conceptually flat.** A
shard is a pure function of the hash, so the relative path from any object to any other is
still fixed and computable: `../../<sh>/<oh>/...` from an object's top level. Every object
sits at the same depth, so "siblings" in §5 means "same `o/` root". Huge single directories
are avoided, unlike in `/nix/store`.

### 4.3 Hashing objects
**D-7.** BLAKE3-256, as a Merkle tree over a canonical model:

```
node   := file | dir | symlink
file   := H("xin-file\0"  || exec_bit(1 byte) || size(u64 le) || blake3(content))
symlink:= H("xin-link\0"  || target bytes)
dir    := H("xin-dir\0"   || for each entry sorted bytewise by name:
                               name || "\0" || node_hash)
OH     := root node hash
```
- Only these are hashed: content, the executable bit, symlink targets, the directory structure, and
  names. mtime, owner, group, other permission bits, xattrs and ACLs are not.
- Names are **arbitrary bytes** except `/` and `\0`, and must not be `.` or `..`. Names are
  hashed as raw bytes. Nothing is enforced about encoding or case (decided, Q-6): a move to a
  different platform breaks reproducibility anyway. Materializing an object on a filesystem that
  can't represent it (case collisions on APFS, non-UTF-8 names on some filesystems) is a
  *runtime* error at that moment, not a format error.
- JSON records (manifests) can't hold arbitrary bytes. A name is written as a JSON string if it
  is valid UTF-8, and otherwise as `{"b64": "..."}`.
- Special files (devices, FIFOs, sockets) are rejected. Hardlinks inside an output are treated as
  separate files.
- On commit, objects are normalized according to D-26 (§4.3a).
- A single-file output is stored as a file at `o/<sh>/<oh>`, not wrapped in a directory.

The per-file hashes are kept **outside** the object directory, in its manifest (`m/`, §4.4).
The object folder contains exactly the payload and nothing else.

Why a Merkle tree and not a flat archive hash (like Nix's NAR): per-file hashes come for free. That
enables file-level dedup, partial remote fetches, verifying one file of a 2 TB output, and
**file-level diffs between two realisations of the same job**. The diffs are central to the
"what changed between run 3 and run 4" workflow.

**D-8. The object path has no human-readable name** (it is `o/<sh>/<oh>`, not `o/<sh>/<oh>-counts`). **Decided.**. Two
jobs that produce identical bytes share one object. Names live in recipes, snapshots and a
regenerable `cache/by-name/` symlink farm. A navigation tool (`xin ls`, `xin show`) has to make up
for the less readable `ls`. (→ Q-5)

### 4.3a File metadata: everything that isn't bytes
**D-26.** Only content, the owner-execute bit, symlink targets and names are identity.
Everything else is **normalized on commit, ignored on read, and never trusted**.

| Attribute | Hashed? | Materialized as |
|---|---|---|
| exec bit (`S_IXUSR`) | yes | `r-x` if set, `r--` if not |
| write bits | no | **never set**, not even for the owner, on files *or directories* |
| group/other read | no | the store's `read` policy: `group` (the default) or `world` |
| setuid/setgid/sticky | no | stripped |
| owner uid/gid | no | whoever committed it; never consulted |
| mtime | no | **315532800** (1980-01-01T00:00:00Z) on files, dirs and symlinks |
| atime, ctime, birth time | no | uncontrollable; ignored |
| xattrs, POSIX ACLs | no | not copied between stores |
| hardlinks inside an object | no | separate files |
| sparseness | no | may be re-sparsified when copied |

So a materialized file is `0440`/`0550` (group read) or `0444`/`0555` (world read), and a
directory is `0550`/`0555`.

- **Why read-only includes directories:** scientific tools write sidecar files next to their inputs
  (`samtools faidx` → `.fai`, `tabix` → `.tbi`, Python → `__pycache__`). Inside the sandbox,
  read-only bind mounts stop this. Outside it, for example when a user works directly on store paths,
  permission bits are the only guard.
- **Why 1980 and not 1:** zip can't represent dates before 1980. Committed objects have this
  mtime, and so `SOURCE_DATE_EPOCH` in the sandbox is the same value. Uniform mtimes also keep
  tools like gzip (which records the input's mtime) and Python's `.pyc` invalidation deterministic.
  Within a running build, new files have real mtimes, so `make` inside a job works.
- **GC never uses atime.** atime is unreliable under `noatime`/`relatime` and on NFS. Access
  information comes from xin's own records (execution records, navigator).
- **Copying between stores and deduplication:** prefer reflink, then a hardlink *if we own the file*, then a plain copy.
  `protected_hardlinks=1` (the Linux default) forbids hardlinking files owned by others.
- **Never hardlink user files on ingest** (D-18). An in-place edit of the original would silently
  corrupt the store object, and making it read-only would also change the user's own file.
  Ingest reflinks or copies.
- **Default ACLs** on a store's directories can override the permission bits through the ACL
  mask. `xin store init` and opening a store detect them and warn.

### 4.4 Manifests (`m/`)
A manifest is written for each object. It is the **validity marker**: an object without a manifest
does not exist.
```json
{ "v": 1, "oh": "...", "size": 123456789, "files": 42,
  "tree": {"t":"d","e":[["counts.tsv", {"t":"f","x":false,"size":1234,"h":"blob_..."}],
                        ["sub", {"t":"d","e":[["link", {"t":"l","to":"../counts.tsv"}]]}]]},
  "refs":      ["<oh>", ...],              // xin objects referenced (runtime closure edges)
  "nix_refs":  ["/nix/store/<hash>-...", ...],
  "abs_refs":  ["/usr/bin/env", ...] }     // allowed ambient absolute paths that were found (D-15)
```
Directory entries are an **array of `[name, node]` pairs in bytewise name order**, not a JSON
object. Names are arbitrary bytes (D-24 b64 convention), and a JSON object key can't be a b64
object. Symlink targets (`"to"`) are bytes values too.

**Manifests are deterministic:** a pure function of the object's bytes and the scan rules,
with no timestamps or tool versions (those go into the execution record). Any two writers of
the same object therefore produce byte-identical manifests, which is what makes the commit
protocol (§4.10) race-free.
The store keeps the `tree` in a file of its own, `m/<sh>/<oh>.tree`, for every object (D-94):
what is shown above is the whole manifest as remotes send it.

How an object and its manifest get committed is described in §4.10 (D-28).

### 4.5 Realisations (`r/`)
```json
{ "v": 1, "ih": "...", "outputs": {"out": "<oh>", "plots": "<oh>"},
  "first_seen": "...", "by": {"store_id": "...", "host": "...", "user": "..."},
  "exec": "x/<sh>/<ih>/<ts>-<rand>.json",
  "sig": null }                                                         // H-1: signatures
```
- The canonical claim is created with `link(2)`/`O_EXCL` semantics, so the first writer wins.
- If a later build produces *different* outputs, its claim goes to `<ih>.alt/<hash-of-outputs>.json`,
  and `r/<sh>/<ih>.conflict` is created (empty, `O_EXCL`). That way a lookup finds the conflict with one
  extra `stat`/`GET` and doesn't have to list a directory. A rebuild that produces *the same* outputs
  only adds an execution record.
- Lookups take one `GET`/`stat` of a known path, which suits HTTP remotes.

### 4.6 Execution records (`x/`): provenance and costs
Every attempt is recorded, successful or not:
```json
{ "v": 1, "ih": "...", "job_id": "align/sample_07", "snapshot": "<s-hash>",
  "start": "...", "end": "...", "exit": 0,
  "host": "...", "user": "...", "xin": "0.1.0",
  "resources": {"requested": {"cores": 8, "ram_gb": 32},
                "used": {"wall_s": 812.4, "cpu_s": 5911.0, "max_rss_b": 2.1e10,
                         "read_b": 0, "write_b": 0}},
  "logs": {"stdout": "<l-hash>", "stderr": "<l-hash>"},
  "outputs": {"out": "<oh>"},
  "scanner": "xin 0.1.0",                                                 // version of the scan rules
  "accessed": null }                                                     // H-2: input reduction
```
This one record type covers:
- **provenance** (who, where, when, with which xin version),
- **GC cost** (`wall_s × cores` = the cost to reproduce),
- **resource learning** for the scheduler (H-3: it predicts RAM from past `max_rss`),
- **input reduction**: if the sandbox can trace file accesses, `accessed` lists the input paths
  that were actually opened. Declared inputs that were never opened become a hint to drop them.
  Implemented as traced execution (D-57): `null` unless the job's `meta.trace` is set.

### 4.7 Snapshots and history (`s/`, `refs/`)
A snapshot is a content-addressed record of one evaluation of the graph:
```json
{ "v": 1, "parent": "<snap>|null", "time_ms": 1796399814000,
  "project_vcs": {"git": "<commit>", "dirty": true} | {"jj": {"change", "commit", "op"}} | null,  // D-66
  "graph": "<oh of xin.json as read>", "targets": ["report"],
  "sources": {"main.py": "<oh>|null"},                           // what the graph was made from (D-66)
  "config_before": "<oh>|null", "config_after": "<oh>|null",   // the lock file (§4.7a)
  "jobs": { "align/sample_07": {"state": "built", "ih": "...", "outputs": {"out": "<oh>"}, ...}, ... } }
```
**D-38. Every `xin build` writes a snapshot** (amended by D-53: written when the graph arrives,
its jobs in a separate result; implemented: `xin-store/src/history.rs`,
`xin-graph/src/snapshot.rs`). It is a canonical record in `s/<sh>/<hex>.json` (`snap_` id) of the
jobs that the run evaluated (with targets given, only those and what they need). Then a history
entry `refs/history/<ms, 15 digits>-<snap hex>` and `refs/HEAD` are written.
- A job entry has `state` (built, cached, ingested, fetched, resolved, failed, blocked, skipped)
  and what identifies its result: `ih`, `outputs`, `nix_path`, and for outputs the `store` they
  are in (D-43). Failures carry `why`, the exec
  record and the kept failed directory. **Failed jobs are recorded with their IH**, so
  `xin job log <job id>` finds them by name, which the result view can't (it has no failed links).
- The graph and the lock (before and after) are stored as single-file objects. A snapshot
  is the full state of a run; the history is when.
- Commands: `xin snapshot list` and `xin job history <job>` (a table, oldest first so the newest is next to the
  prompt, as in a shell's `history`; a line on top says when older snapshots aren't shown;
  for a job, `*` marks a change of its outputs); `xin snapshot show [snap]`; `xin snapshot diff <a> [b]` (headed by each snapshot's build time and names, D-72; by job id: state changes, output changes,
  "recipe changed, same outputs" = early cutoff); `xin snapshot bookmark [name [snap]] [-d | -f]` (an existing name is
  moved only with `-f`). A snapshot is
  named by `HEAD`, `HEAD~n` (n entries back in the history), a bookmark, or a hash prefix.
- `xin snapshot link <snapshot> [dir]` links any snapshot's outputs like the result view (D-55).
- Not yet: rollback (`HEAD` → old snapshot plus restoring the result view, i.e. `xin snapshot link`
  into `xin-results/`) and
  collapsing TOFU-only steps in the history display. Which snapshots keep their outputs alive:
  D-41.
- The project store's history is one file per entry, `refs/history/<ts>-<snap>`. It is not an
  append-only log file, because `O_APPEND` isn't atomic on NFS. `refs/HEAD` and bookmarks are written to
  `tmp/` and renamed into place (the last writer wins, which is right for a pointer). `refs/HEAD`
  points to the current snapshot. A rollback writes a new HEAD that points at an old snapshot. A diff
  is computed *by job id* (stable across changes), then by IH, then by file-level manifest diff.
- Snapshots, recipes, realisations, execution records, logs and *source/config objects* are
  **precious**: GC does not delete them by default. Only `xin store gc --prune` does (D-105, D-148).
- **Bookmarks:** `refs/bookmarks/<name>` → snapshot hash. They are user-created, named and mutable (like git
  tags). Rollback and diff accept bookmark names.
- **Keeping a snapshot ≠ keeping its outputs alive (D-21).** Every snapshot is kept as metadata
  (until pruned, D-105).
  However, in watch mode a snapshot is created for every change, and if all of them kept their outputs alive, GC
  could never delete anything. Only **HEAD, bookmarks, and a recent window of history** act as GC
  roots for outputs. The window is user policy. **GC only runs on command, never automatically** (a build removes only the outputs of ephemeral jobs it is done with, D-151).
  The default window is activity-based (D-41, resolving Q-14). Older snapshots can still be rebuilt, since their recipes and
  realisations are kept.

### 4.7a Trust on first use (TOFU) and before/after capture
Some inputs are written *unpinned* by the user, e.g. a download without a hash. On first use xin
fetches it, computes the hash and records the pin.

**D-23. Pins go into a lock file (`xin.lock`), not into the user's sources** (decided, Q-13). The jobs
will eventually be generated by a higher-level language (Python, D-59), so xin can't
rewrite the user's source reliably. A lock file is the only option that can be automated.
A lock file has known problems, and each one is addressed:
- **"Renaming a job loses the pin":** lock entries are **keyed by the unpinned spec, not
  by job id.** The key is H(kind, URL(s), unpack mode, output names). Renaming a job doesn't touch the lock.
  Two jobs that fetch the same URL share one pin.
- **"Changing the URL keeps the stale hash":** this can't happen, because the URL is part of the key.
  A changed URL is a new key, so it is fetched again and pinned again. If the content is the same,
  the OH is the same and nothing downstream rebuilds. All it costs is one download.
- **"It hides what is going on":**
  - every entry carries the job ids that used it, as a non-key annotation;
  - `xin lock explain` shows the pins for the current graph;
  - the navigator shows the pin next to every unpinned input;
  - `xin lock promote <job>` prints the pinned spec, ready to paste into the source and make it explicit.
- **Format:** entries sorted by key, one self-contained block per entry, deterministic
  serialization. That keeps diffs minimal and makes VCS merge conflicts rare and local.
- **The project's lock is never pruned by builds** (corrected; this said "pruned on write"
  before; `xin store prune` does, D-113). Which
  entries the graph still uses isn't knowable from the graph alone (a netbuild's key is its
  recipe, known only once its inputs are built; a partial build never asks most nodes), and a
  pin dropped by mistake is silently re-pinned to whatever the source serves then: exactly what
  the pin is there to catch. Unused entries cost a few lines. What leaves the project is cut
  down instead: a pruned clone keeps only the pins its jobs used (D-100).
- A lock entry is generic: `{key, kind, spec, pin, used_by, first_pinned}`. Downloads are
  the first kind. Others (e.g. resolving "latest" versions, Nix flake-like inputs) can come later.
  Netbuilds (D-83) are one: the key is their recipe, the pin their output's OH.

- **Identity of an unpinned FOD:** before pinning, its IH can't be H(expected hash) (D-17), because there
  is no expected hash yet. It is temporarily H(kind=tofu, url, unpack mode). After pinning
  it becomes an ordinary FOD. **No downstream job is affected**, because consumers hash the
  OH and not the FOD's IH. This is exactly where output-based tracking pays off.
- **Capture:** each run records **two** configuration states. `config_before` is the user's
  configuration plus the lock as it was before the run, and `config_after` is the same with the lock
  after TOFU. Both are content-addressed
  objects that are precious. They are recorded in the snapshot:
  ```json
  { ..., "config_before": "<oh>", "config_after": "<oh>", "pinned": [{"what": "...", "oh": "..."}] }
  ```
  If nothing was pinned, `config_before == config_after`, and the two cost nothing extra.
- **Watch mode:** each detected change of the configuration produces a snapshot with the same
  before/after capture, so "before/after every change" is just the general case. Snapshots
  that differ only in TOFU pins should be shown as one step in history.
- **A pin mismatch later** (the upstream file changed under the same URL) is a hard error. It
  is the same class of problem as D-4 and is reported the same way.

### 4.8 Sources (user inputs)
**D-18.** (Refined by D-62: `ingest` and `reference` node kinds, per-file tracking.) There are two ways in:
1. **Ingest:** hash the data, then reflink, hardlink or copy it into `o/`. This is the default.
2. **Pinned external source** (for multi-TB raw data that can't be moved): the data stays
   where it is. The project store records `ext/<sh>/<oh>.json`:
   ```json
   { "v": 1, "oh": "...", "path": "../../raw/run_2026_11",          // relative to the project root if possible
     "stat": [{"rel": "a.fastq.gz", "size": 123, "mtime_ns": 0, "ino": 0, "dev": 0}, ...] }
   ```
   Recipes refer to the data by **OH only**, so IH is unaffected by where it lives. The stat
   cache avoids rehashing on every run, and any stat mismatch forces a rehash. Relocating the
   data is a manual step: `xin source relocate <oh> <new path>` updates the path and then
   rehashes to verify. In the sandbox the data is bind-mounted read-only at its sibling
   position (`o/<sh>/<oh>`), so jobs can't tell the difference.
   External sources can't be pushed to closure-complete stores unless they are ingested there.

### 4.9 Creating and opening a store
**D-27.**
- **Init** (`xin store init`) creates the directories and writes `xin-store.json` **last**,
  through `tmp/` and a rename. A directory without a header is not a store. The header records
  `read: group|world` (D-26) and whether the store is `shared`. For a shared store, the setgid bit
  is set on all directories xin creates *outside* objects, so they inherit the store group.
- **Open:**
  1. *Locate.* The project config maps store name → (`store_id`, path hint). Read the header.
     Refuse an unknown `xin_store` version, hash or encoding. If `store_id` doesn't match or the
     path is gone, report "store moved, run `xin store attach`". Never search silently.
  2. *Capabilities.* Is the store writable (can we create a stage in `tmp/`)? Is it materialized
     or a blob store? Is it shared? Are there default ACLs (warn)?
  3. *Lease.* Create `roots/tmp/<rand>`, containing `{host, boot_id, pid, since}`, plus its
     staging directory `tmp/<rand>/`. The lease holds this process's temp roots (§6.2) and marks
     our stages as alive. Host names can contain any separator, so this information goes in the file and
     not in the name. If `gc.lock` exists, wait (project stores only; in a shared store the use of objects
     waits instead, D-42).
  4. *Glue* (writable project stores only). Regenerate stub symlinks whose targets vanished (§5.3).
  5. *Recovery* (best effort). Delete stages and leases from *this* host whose boot id or pid is
     dead. Leases from other hosts are only reported once they're stale. Sweep `.trash-*`
     entries we own (§6.2). Commands that only show something skip steps 3 to 5 (D-189).
- **Removal** (`xin store rm`) asks for confirmation (or `--yes`). It refuses while other processes hold a lease
  (`--force` overrides), and it makes the read-only objects writable before deleting them. In a
  shared store, objects owned by other users make it fail.
- **`tmp/` is always inside the store**, so every commit is a same-filesystem `rename(2)`. Builds
  stage **directly in the target store's `tmp/`**: the sandbox's `o/_out/<name>` is a bind
  mount of `<target store>/tmp/<stage>/<name>`. A job placed in a shared store writes straight
  into that store's filesystem, and committing it never copies. The system `/tmp` is never used.

### 4.10 Commit protocol
**D-28.** No locks are needed, so it works on NFS. The ordering invariant is **objects → manifests →
realisation → snapshot → refs**: a record only ever points at things that were already committed
when it was written. Realisations can outlive their objects (D-1), so that is the only guarantee
a reader gets.

*Object:*
1. **Stage:** the build writes into `tmp/<lease>/<rand>/`.
2. **Seal** (only after the sandbox's process tree is dead): one pass that rejects special files,
   normalizes metadata (D-26), hashes (D-7) and scans for references and captured absolute paths (§5.2).
   **The root directory stays owner-writable** until step 5. Linux requires write
   permission on a directory *itself* to move it to a different parent, because its `..` entry changes.
   Its final mode and mtime are set right after placement.
3. **Closure check:** every `ref` is committed in this store or is a glue stub (D-10). If not,
   abort; the caller copies the missing references first.
4. **Durability:** a single `syncfs()` on the store's filesystem, so the data is on disk before anything
   points at it.
5. **Place:** for a directory, `rename(stage, o/<sh>/<oh>)`, creating the shard directory if needed.
   `EEXIST`/`ENOTEMPTY` means the object is already there and complete (a rename never exposes a
   half-written tree), and our copy is discarded. For a **single-file** object, use `link(2)`,
   because `rename` would silently replace an existing file (and change its owner).
6. **Commit:** write the manifest into the stage, `rename` it to `m/<sh>/<oh>.json`, and fsync the
   shard directory. **The object exists from this point on.** If a crash happens between 5 and 6, a
   manifest-less `o/<sh>/<oh>` remains. The next writer of the same object writes the identical
   manifest. `xin fsck` can also re-hash the object and write it.

*Realisation* (only after all of its outputs are committed):

7. Write the claim into the stage, then `link(stage, r/<sh>/<ih>.json)`. This gives first-writer-wins
   without overwriting. `rename` would overwrite, and `RENAME_NOREPLACE` doesn't work on NFS.
   On NFS, `link` can report failure after succeeding on a retransmit. So on `EEXIST`, check
   whether our staged file's link count is 2. If it is, the claim is ours. Comparing bytes is not
   enough: two identical claims written in the same second are byte-identical.
8. If the existing claim has the same outputs, nothing more is written. If the outputs differ,
   `link` our claim to `<ih>.alt/<hash>.json` and create `<ih>.conflict` with `O_EXCL` (D-4, D-22).

*Everything else:* execution records, snapshots and logs have unique or content-derived names,
so they are written to the stage and placed atomically, in a first writer wins fashion.

---

## 5. References and relocation

### 5.1 The rule
**D-9.** An object may refer to other things only as follows:
1. **Inside itself:** with relative paths.
2. **To another xin object:** with the relative path `../../<sh>/<oh>/...` (plus one `../` per directory level inside the referring object). That
   object becomes a runtime reference and is recorded in the manifest's `refs`.
3. **Into `/nix/store`:** with the absolute path. This is allowed because `/nix/store` is globally
   fixed and content-addressed. It is recorded in `nix_refs`, and those paths get registered as
   Nix GC roots while the object is alive.
4. **To an allowlist of ambient absolute paths** (`/usr/bin/env`, `/bin/sh` in shebangs, …), which
   is configurable. These are recorded in `abs_refs` and reported as impurities.

Anything else is an **absolute-path capture** and fails the build by default.

The rule has some useful consequences:
- **Self-references are not a problem.** Software often writes its own install location into its
  output: an RPATH `/nix/store/<h>-foo/lib`, `prefix=` lines in `.pc` files, `sys.prefix`. In a
  content-addressed store that is circular, because the path contains the output hash, the hash is computed over
  the content, and the content contains the path. Nix CA derivations solve this by building at a
  placeholder path, hashing with the self-references masked, then rewriting the placeholder to the
  final hash. xin never needs to do this: an object can only refer to itself with relative paths
  (`./lib`), so its content never contains its own OH.
  - *Long-term caveat:* once xin builds software, tools that insist on absolute self-paths
    become captures. The fix is the relocatable-build toolbox: `$ORIGIN` RPATHs,
    `${pcfiledir}`, a relocatable Python, and so on. Masking and rewriting the way Nix does would
    only be needed as a last resort. The format doesn't block either option.
- A relative path works **outside the sandbox too**, provided the objects are siblings (§5.3).

### 5.2 Detecting captures and references
After every build, one pass over the output does both the hashing and the scanning, so each
byte of a 100 GB BAM is read only once:
- **Reference scan:** search for the OH strings of every object in the *build closure*, the way
  Nix does it. Each hit becomes a `refs` edge. Build-time-only inputs that are never referenced
  don't end up in the runtime closure.
- **Capture scan:** search for the following:
  - the **sandbox nonce**. The sandbox mounts the store set at `/xin-<random-nonce>/`, a fresh
    path for every build, so any absolute path into the sandbox's store contains a string we can
    find, and it would be nondeterministic anyway.
  - every **physical store root** of the store set,
  - the project root, `$HOME` and the build's tmpdir.
- **Help the job get it right in the first place:** the job runs with `cwd` set to its output
  directory, and the paths to its inputs are passed as *relative* paths (`../../<sh>/<oh>/counts.tsv`).
  When a tool writes "the path it was given" into its output, the path is relative automatically.

Text-embedded paths are covered. Compressed or encoded paths (e.g. inside a gzipped
header) are not; we accept that and document it. Scanning inside them is declined for now
(Q-8): there are too many encodings to chase, and a captured path that matters shows up as a
difference when `xin check` builds the job again elsewhere (D-93).

### 5.3 Turning the store set into one flat namespace
Relative `../../<sh>/<oh>` references need all the referenced objects to be **physical siblings**.
Symlinks alone don't provide that: if `view/A → /shared/o/A`, then `..` inside A resolves to
`/shared/o/` and not to `view/`. This is the main trap in "relocatable + multiple stores".

**D-10. The closure invariant:** for every object in store S, each `ref` must resolve as a sibling
in S's `o/`, in one of two ways:
- **a real object:** this is required for read-only, remote and *shared* stores. Such stores are
  closure-complete, so they make sense on their own and stay relocatable.
- **a glue stub:** `o/<sh>/<oh> → <absolute path in another store>`. This is allowed only in
  *writable* stores and only for "upward" references, i.e. into stores of the same project's
  store set. Stubs are recorded in `glue/` and are machine-local. `xin store attach` regenerates them
  after a store has moved. They are never copied, pushed or served.

Inside the sandbox none of this matters: bubblewrap bind-mounts every object in the build closure
at `/xin-<nonce>/o/<sh>/<oh>`, the same shape as a store. Each output dir is mounted at the same
depth (`/xin-<nonce>/o/_out/<name>`), so relative references written during the build resolve
exactly as they will later.

**Consequence for placement (D-11, D-43):** a job placed in shared store S needs its *runtime*
closure copied into S (reflink or hardlink where possible). Its *build* closure does not have to
be in S. For data products, runtime closures are almost always empty or tiny.

---

## 6. Store topology

### 6.1 Store kinds
| Kind | Writes | Representation | Typical location |
|---|---|---|---|
| project-local | yes | materialized (`o/`) | `<project>/.xin/store` |
| shared on-disk | yes (group) | materialized | `/data/shared/xin/genomes` |
| remote, read-only | no | blob (`b/`) + metadata, static HTTP | lab web server, S3 |
| remote, pushable | yes | blob + metadata | S3, an SSH host |

**D-12.** A project's **store set** is an ordered list, which is used for lookups (realisations and
objects). In addition there are **placement rules** for writes (default: the project-local store; a job can
say `store = "genomes"`). Lookups are cheapest-first: local, then shared, then remote.

### 6.2 Shared on-disk stores without a daemon
- Objects are fully read-only (D-26), and they are owned by whoever committed them. Inside objects,
  only the owner can chmod, so **only the owner can physically delete an object's
  contents**. The directories *outside* objects (`o/<sh>/`, `m/<sh>/`, `r/<sh>/`, …) are
  group-writable with setgid and **without** the sticky bit. Verification (`xin verify`) catches tampering.
- **Two-phase GC (decided):**
  1. *Logical deletion, by anyone with write access:* `rename(o/<sh>/<oh>, o/<sh>/.trash-<oh>-<rand>)`,
     and remove the manifest. Renaming a directory *within the same parent* needs write permission on the parent only.
     The object is gone from the store immediately.
  2. *Physical reclaim:* each user's xin sweeps the trash entries they own whenever it opens the store to write (D-189).
     For users who never come back, a root-run `xin store gc --sweep` (e.g. from cron) reclaims the rest.
- **Roots:** every project that uses a shared store registers a root at
  `roots/<project-uuid>.json`, containing the objects it keeps alive plus a last-seen
  path hint and a timestamp (D-42). **Anyone with write access may run GC** (decided). GC must honour
  every registered root, and treats stale roots (not refreshed for N days) as reportable, not
  as deletable. Removing a stale root is an explicit, separate command.
- **The GC race** (a builder is about to reference an object while GC deletes it): GC takes a store-wide
  lock file. Builders record *temp roots* in their lease (`tmp/<lease>/roots`, D-27, D-42) before they use an object.
  Both use `O_EXCL` files, which works on NFS. GC is rare and builds are frequent, so this is cheap.

### 6.3 Remote stores: blobs instead of trees
A directory can't be `GET`. **D-13** (transfer form revised by D-49: no per-file blobs).
Remotes transfer an object as its **manifest** plus its **content stream** (the file
contents in tree order). The manifest reconstructs the tree; verification uses the per-file
hashes; transfers resume at a byte offset. Metadata (`r/`, `d/`,
`x/`, `s/`, `l/`) uses the same layout as on disk. A read-only remote is just a static file server
of that layout. Pushing means uploading blobs and manifest first, then the realisation
(commit order again).

Realisation trust: a remote's claim "IH → OH" can't be verified without a rebuild. H-1 (`sig`)
reserves room for ed25519 signatures. The project config lists which keys it trusts for which
stores.

### 6.4 Nix integration
**D-14.** Tools come from Nix for now. A recipe refers to `/nix/store/<hash>-python3-…` by its
Nix store path, and that path is part of IH. The Nix path is the identity, because that is what
Nix's own references use. xin keeps such paths alive by *importing* them. Each import is
recorded per path in `n/<sh>/<nix-basename>.json` (`<sh>`: the first two characters of the Nix hash):
```json
{ "v": 1, "store_path": "/nix/store/<h>-python3-3.12.8", "nar_hash": "sha256-…", "nar_size": 123,
  "nix_refs": ["/nix/store/…", …], "sigs": ["cache.nixos.org-1:…"],
  "mode": "copied", "oh": "<xin OH of the verbatim tree>" }
```
`nar_hash` is Nix's SRI form; `nix_refs` are the direct references without the path itself.
- **`copied`:** a verbatim copy of the tree is stored as an ordinary xin object. It is lossless,
  because Nix's file model (files, exec bit, symlinks, dirs) is a subset of D-7's. In the sandbox
  it is bind-mounted back at its *original* `/nix/store/...` path, so it needs neither the host's
  Nix nor its store. Absolute `/nix/store` references inside are expected and allowed (D-9.3). It
  is not subject to Nix GC.
- **`rooted`:** this is the cheap mode and the default (D-35). Nothing is copied. xin registers an indirect Nix GC root
  at `roots/nix/<nix-basename>` in the xin store, one per *requested* path (Nix keeps the rest of
  its closure alive). If the xin store moves, that root dangles, so `xin store attach` has
  to re-register it.
  `xin store nix archive` turns rooted imports into copied ones (D-106).
- **Placing back into Nix** (`xin store nix restore`, D-194): a NAR is reconstructed from the copied
  tree (`nar_hash` verifies it) and imported with `nix copy --from file://…`. Without trusted-user
  rights that takes the narinfo signatures (`sigs`), which is why they are stored, or a path named by
  its content.
- A Nix import always brings in its whole Nix closure (`nix_refs`): one record per path, so
  environments that share most of their closure (two Python environments on the same nixpkgs)
  share those records, and copies, roots and pushes work per path.

**D-35. `nix` nodes.** A `nix` node asks Nix for store paths; xin never builds Nix derivations.
- **Forms.** A node names a **flake** (`github:NixOS/nixpkgs/<rev>`, `path:./tools/aligner`,
  `git+file:…`) and either
  - an **`attr`**: an installable fragment (`hello`, `packages.x86_64-linux.tool`, `curl^bin`);
    none means the flake's default package; or
  - an **`expr`**: a Nix function applied to the flake's package set (`legacyPackages.<system>`,
    else `packages.<system>`), e.g. `pkgs: pkgs.python3.withPackages (ps: [ ps.pandas ])`.
  
  Existing flakes can be used as they are. A pinned nixpkgs is just a flake reference with a
  revision; nixpkgs as a xin `fetch` object comes with fetch jobs.
- **Resolution is TOFU** (D-23). The lock key is the spec `{kind: nix, flake, attr|expr, system}`. The pin is
  `{locked, source_nar_hash, paths}`: the locked flake URL, the NAR hash of the flake's source
  (which covers its `flake.lock`) and the resulting store paths.
  - **Remote refs** are answered from the pin, without evaluation, until the entry is updated.
    Pinning one asks upstream (`nix flake metadata --refresh`): without it Nix answers a branch
    or tag from its download cache for `tarball-ttl`, so `xin lock update` followed by a build
    could pin the same old commit again.
  - **Local flakes** (`path:`, `git+file:`, a plain path) are re-checked on every resolve: their
    source hash is cheap to compute (`nix flake metadata`). A changed hash, from editing the flake or its
    `flake.lock`, means re-evaluation and a new pin. That is a local edit and not upstream drift, so it is not an error.
  - Evaluation runs with `--no-update-lock-file`: a flake whose `flake.lock` is missing or stale
    is an error. Otherwise the result would depend on upstream state.
    The error keeps Nix's message and adds the changes Nix would make, from a second call with
    `--no-write-lock-file` (which re-locks in memory only), and says to run `nix flake lock` in the flake.
  - A pin whose paths are gone from the host (Nix GC) is rebuilt from the locked flake. A
    different result is a hard error (`PinMismatch`).
- **Granularity.** Change tracking is per node: each environment (each tool, each Python env) is its own
  node, and a build job's IH contains only the top-level paths it uses, so changing one
  environment rebuilds only its users. Storage is per store path (D-14).
- **Nix paths are ordinary inputs.** In the recipe, an input (or a list/labelled element, D-33)
  is `"oh_…"` for a xin object or `"/nix/store/…"` for a Nix path. `$in_<name>` is the absolute
  store path; that is fine, because `/nix/store` is fixed (D-9.3). There is no separate `$nix_*` namespace.
- **`PATH` is explicit.** The recipe's `path` lists input names. Their `bin/` directories go on
  `PATH` in that order, before the base environment's. Nothing else is on `PATH`, and the job's `env` can't
  override it. Nix setup hooks don't apply: use self-contained, wrapped environments
  (`withPackages`, `buildEnv`, `rWrapper`).
- **Only the closure is mounted:** each path of the job's Nix closure is bind-mounted read-only at
  its own `/nix/store/…` path, and nothing else of `/nix/store`. The closure is the Nix inputs, the
  base, and the `nix_refs` of every xin object in the build closure, followed through the import records.
  A path that isn't imported into the store fails the job before it starts.
- **Runtime references:** outputs are scanned for the 32-character hash parts of the Nix closure,
  as Nix does it. Hits go into the manifest's `nix_refs`. Committing an object whose `nix_refs`
  aren't imported fails (closure invariant, D-10). Downstream jobs get those paths mounted
  without declaring them.
- **The base environment may be a Nix path** (D-16), e.g. `buildEnv { paths = [ bash coreutils ]; }`
  from the pinned nixpkgs. Then `/bin/sh` points to its `bin/sh`, and `/xin-base` doesn't exist. The
  ingested static busybox remains for bootstrapping without Nix.
- **Not yet:** the `xin lock` commands (explain, promote, update);
  overriding a flake's `nixpkgs` input with the project's (`--override-input`), opt-in; a
  warning when two `path` entries provide the same command.

**D-16. The base environment is explicit.** Nothing is ambient in the sandbox. Every build
names its base (`drv.base`) and there is no implicit or graph-wide one: a build without it is
rejected. It is visible in the recipe, part of IH, and replaceable per job. (A graph-wide
default made a library's jobs run on whatever base the project chose, not the one they were
written for. In Python, a library binds its base once: `xin.with_base(…)`, a builder's `base=`
(D-63), or `functools.partial(xin.build, base=…)`.) It provides `/bin/sh` (which runs `script`, D-58) and
the end of `PATH`. Usually it is a Nix node (D-35), e.g. a `buildEnv` of `bashInteractive`
and `coreutils`. A static busybox, ingested as an object, serves the sandbox tests, which
need a base without Nix. Shell environments from the caller never leak in.

**D-15.** The ambient absolute paths allowlist (D-9.4) is part of the *sandbox profile*, and
therefore part of IH.

### 6.5 Push selectors
**D-19.** A push (or copy between stores) takes a set of **roots** (job ids, globs, a
snapshot) and a **selector**. The selector is a union of these atoms:

| Atom | Contents |
|---|---|
| `out` | the roots' output objects |
| `runtime` | the runtime closure of everything selected (via manifest `refs`, `nix_refs`) |
| `build` | the roots' direct inputs, plus their runtime closures: enough to rebuild the roots |
| `build*` | the transitive version of `build`: every intermediate output back to the leaves |
| `fod` | the FOD, source and Nix-import leaves of the roots' transitive build graph: enough to rebuild from scratch **offline** |
| `fod-all` | the FODs of every job in the snapshot |
| `prov` | execution records and logs (opt-in, because logs can be large) |

- **Metadata always travels.** Recipes and realisations for the whole transitive build graph
  of the roots are always pushed, because they are small and they make "is this rebuildable?"
  answerable at the destination.
- **The closure invariant (D-10) is enforced at the destination.** Into a closure-complete
  store, `runtime` is implied. "Just the job" is only allowed if the destination already holds
  the runtime closure. Otherwise the push is refused, or `runtime` is added with a notice.
- Examples: `xin push lab-remote 'align/*' out` and `xin push archive @snapshot fod,build*,prov`
  (a full archival copy).

---

## 7. Interactive / iterative execution (D-53 implements the first part)
- **Graph diffing on change** (D-53, `xin watch`): a node is kept if its job id, its
  unresolved recipe and (transitively) its dependencies are unchanged. Running jobs that are
  kept keep running; other running jobs are cancelled. Everything else is evaluated anew.
- **Resources:** each job declares `cpus ∈ {n, all, exclusive}` and optionally RAM. The scheduler
  packs jobs within the machine budget and learns from execution records (H-3; D-46). Measuring and enforcing
  them is described in §7.1.
- **Units of work:** sandboxed shell scripts come first. Python code sent to a forked process is
  in scope.
- **Fork hosts are transparent (D-20).** A recipe that is fork-eligible has a **prelude**
  (the fork-host code) and a **body** (the job code). The *meaning* of the recipe is "run the
  prelude, then the body, with the union of the prelude's and the job's dependencies". That is
  what IH hashes: prelude, body and the union of deps. Whether execution actually reuses a warm
  forked host is an unhashed execution hint. A fork host produces no files, so it has no OH of
  its own. Its identity is H(prelude, prelude deps), which is only used to decide which jobs can share a host.
  - Requirements for transparency: every job forks from the pristine parent, and children are
    never reused. The prelude must not write anything that the job's outputs could depend on,
    apart from process memory.
  - The requirements are **testable**: `xin check --cold <job>` runs prelude and body in a
    fresh process and compares the OH with the forked run. A mismatch means the transparency is
    broken. It is reported like nondeterminism (§3.5).
  - Implementation note: the forked child enters a new mount namespace for its own inputs,
    which needs the host to run inside a user namespace. This is not a format issue.
  - A host with other threads alive at the fork isn't used, and a forked job that deadlocks is
    run cold (D-82).
  - The design of the hosts, the runner and the prelude API: D-91.
- **Input reduction:** H-2. A traced sandbox records which input objects were used, and the
  files that were opened: seccomp user notification, opt-in per job (D-57), reported by `xin job accessed`.

### 7.1 Sandbox and resource control
**Target platform for now:** Linux workstations with systemd. Distributed execution
(SLURM etc.) is out of focus.

**D-31. The sandbox is bubblewrap, and xin refuses to run without it.** If unprivileged user
namespaces are unavailable (`user.max_user_namespaces=0`, AppArmor restrictions), xin
refuses to run build jobs. There is no unsandboxed fallback.

The profile:
- `--unshare-all` (user, ipc, pid, net, uts, cgroup), `--die-with-parent`, `--new-session`,
  `--clearenv` plus the explicit environment, uid/gid and `/etc` files from D-29.
- Read-only binds: the build closure at `/xin-<nonce>/o/<sh>/<hex>`, and Nix imports at their
  original `/nix/store/...` paths. The base environment (D-16) provides `/bin/sh` and friends.
- Read-write binds: each output at `/xin-<nonce>/o/_out/<name>`, which is
  `<target store>/tmp/<stage>/<name>`.
- **No tmpfs anywhere.** Jobs must be able to write terabytes, and tmpfs pages would count against the
  memory limit. `/tmp` and `$TMPDIR` are a scratch directory in the target store's stage, on disk,
  deleted after the build.
- Minimal `/dev` and a fresh `/proc`. `--unshare-pid` means that when the namespace's init dies,
  every process dies, which is the precondition for sealing (D-28 step 2).

**D-32. Resources go through cgroup v2, delegated by systemd.** xin runs in, or re-executes itself
into, a delegated scope (`systemd-run --user --scope -p Delegate=yes`). For each job:
- xin creates a child cgroup and starts bwrap directly inside it (`clone3` with
  `CLONE_INTO_CGROUP`), so no process starts outside the cgroup.
- **No internal processes:** the cgroup v2 rule is that domain controllers (memory, io) can only be
  enabled in `cgroup.subtree_control` once no process lives in that cgroup itself. So at startup xin moves
  itself into a `supervisor/` leaf of its scope, enables `+memory +pids +cpu +io`, and creates job
  cgroups as siblings of `supervisor/`.
- **Enforced:**
  - `memory.max` from the declared RAM, **together with `memory.swap.max=0` and `memory.zswap.max=0`**.
    Without those, an over-limit job is silently pushed into swap and keeps running (verified:
    400 MB under a 256 MB limit succeeded on a machine with swap). Also `memory.oom.group=1`, so an
    OOM kills the whole job and never leaves half a process tree.
  - cores (decided): **cpuset is the supported configuration, with a fallback.**
    - With `cpuset` delegated: `cpuset.cpus` pins the job to n CPUs.
    - Without it: `sched_setaffinity` on the job's first process (so `nproc` is right) plus
      `cpu.max` = n × period as a hard cap. xin warns once per run and names the fix.
    - The method is recorded in the execution record (`"cores_method": "cpuset" | "affinity"`).
    - systemd does **not** delegate `cpuset` to user sessions by default. Enabling it is a one-time,
      host-wide, root-owned change: `Delegate=cpu cpuset io memory pids` on `user@.service`
      (NixOS: `systemd.services."user@".serviceConfig.Delegate = "cpu cpuset io memory pids";`).
      It only lets each user divide *their own* CPU time, so it's harmless to others, and it takes effect
      when the user manager restarts.
  - `pids.max`, and the timeout via `cgroup.kill`.
- **Measured into the execution record:** `cpu.stat` (user and system time), `memory.peak` (true
  peak of the whole tree), `io.stat`, `pids.peak` and `memory.events`. The record has
  `"used": {"method": "cgroup2", …}`, so that other methods can be added later and still be distinguished.
- **An OOM kill is its own failure class** ("killed: memory limit 32 GB"). The scheduler can retry with
  more memory instead of reporting a build error.
- **So is a provable deadlock** (D-82): every thread of a process waits on a lock nothing can
  release, for 10 s. The job is killed then, not at its timeout.
- Thread-count variables (`OMP_NUM_THREADS`, `MKL_NUM_THREADS`, …) are set from the allocated cores and
  are **not** in IH (D-2). If they change results, D-4 catches it.
- **Fork hosts:** each forked job gets its own child cgroup. Copy-on-write pages are charged to
  whoever touches them first, so the job is charged only its *incremental* memory. That is the right
  figure for scheduling fork-hosted jobs. The host's own peak is recorded separately.
- Without a delegated cgroup v2, xin refuses to run, consistent with D-31. A getrusage/affinity
  fallback for cluster nodes is parked until distributed execution is in focus.

### 7.2 The job interface (as implemented in `xin-sandbox`)
- **The recipe of a `build` job** (the hashed part, D-24):
  `{v, kind:"build", platform, sandbox:"xin-sandbox-1", base:oh_, builder:{argv:[bytes], env:{k:bytes}}, inputs:{name:oh_}, outputs:[name], salt}`.
  `sandbox` names the profile version. Any change to the profile that can influence outputs must bump it.
- **Inputs** appear as `$in_<name>` and **outputs** as `$out_<name>`. Both are *relative* paths
  (`../../<sh>/<hex>` and `../<name>`). The cwd is the first output. Names are `[A-Za-z0-9_]+`.
  Relative paths are deliberate: tools record their input paths in outputs (e.g. the BAM header's `@PG`
  line), and relative paths keep those outputs deterministic and free of captured absolute paths.
- **D-33. Input shapes.** An input is one of:
  - one object: `"oh_…"`, so `$in_x` is its path;
  - a list: `["oh_…", …]`, so `$in_x` holds the paths in order, space-separated (safe, because the
    paths are hex, `/` and `.` only). The order is part of IH.
  - a labelled map: `{"sample_07": "oh_…", …}`, so `$in_x` holds the paths in label order and
    `$in_x_labels` the labels. Labels are `[A-Za-z0-9._-]+`.
  
  `$XIN_INPUTS` (`/etc/xin/inputs.json`) describes all inputs with the same structure, for
  programs. `$XIN_ROOT` (`/xin-<nonce>/o`) is the absolute root, for scripts that `cd`
  elsewhere. Absolute paths built from it that end up in an output fail as captures, as intended.
- **Inputs from other stores** are glue stubs (D-10) in the project store. The executor resolves
  each stub to its target and bind-mounts the target directory at the sibling position, because absolute stub
  targets don't exist inside the sandbox. A stub's closure is read from the manifest in the store it points
  into.
- **The base environment** (D-16) is a xin object mounted at `/xin-base`, or a Nix path (D-35).
  Its `bin/` comes last on `PATH`, and `/bin/sh` is a symlink to its `bin/sh` (the ambient shebang path).
- **Nix inputs** (D-35) are absolute `/nix/store/…` paths in `$in_<name>`. Entries in
  `$XIN_INPUTS` are `{"kind": "xin"|"nix", "path": …}`, in the input's shape.
- **bwrap's own root** (a tmpfs) is remounted read-only after setup. The only memory-backed
  writable place is `/dev/shm`. `$HOME` (`/homeless`) is not writable.
- **Thread variables** (`XIN_CORES`, `OMP_NUM_THREADS`, `MKL_NUM_THREADS`, `OPENBLAS_NUM_THREADS`) are set when
  `cores` is limited. They are not part of IH.
- **Logs** (stdout, stderr) go to `l/` as `log_` ids. They are zstd compressed.
- **Order on success:** outputs committed → execution record → claim. On failure there's an execution record
  only, and no realisation.

### 7.3 Failed builds
**D-34.**
- **Every failure keeps its outputs** (non-zero exit, signal, OOM, timeout, failed commit) at
  `failed/<name>/<unix-ts>-<rand>/<output>` (`<name>`: the IH's shortest unique prefix, D-79). They are made owner-writable again. The execution record
  points to the attempt (`"failed"`).
- **Captured absolute paths** are reported in the execution record: up to 100 occurrences
  (`path`, `offset`, `pattern` such as "sandbox root" or "store root", and an `excerpt` with 40 bytes of context
  on each side), plus `captures_total`.
- **`xin failed list`** shows each kept attempt with its status. **`xin failed gc [--keep N]`** deletes
  all but the newest N per IH (default: all of them). Failed attempts are disposable for the main GC as well.
  (D-148: no `--keep`, only with `--yes`; the main GC leaves them to `xin store gc --failed`.)
- **`xin job enter <job | attempt | ih-prefix>`** rebuilds the attempt's sandbox from its stored recipe:
  - the same inputs at the same relative paths, the same environment and profile, and a new nonce;
  - the kept outputs mounted **writable** as the cwd, and the job's command in `/etc/xin/rerun`;
  - an interactive shell. The interactive profile keeps the controlling terminal, so it omits `--new-session`.
  
  The session runs in a job cgroup without limits.
- **Delegation check:** xin accepts its cgroup as a delegated scope only if it is owned by the user
  **and contains no other processes**. Otherwise it re-executes itself via
  `systemd-run --user --scope -p Delegate=yes`.

### 7.4 The graph and its evaluation
**D-36. The graph is a JSON document** (`xin.json`, specified in `docs/content/reference/graph-format.md`). It is the
interface between the layer that composes jobs (the Python generator of D-59, scripts, by hand)
and xin. xin reads JSON, so the composition layer can change without touching xin. Generators
pretty-print with sorted keys, so the graph diffs well. TOML was rejected: it is awkward for nested graph data and
adds nothing once a generator exists.
- **Nodes** by job id (§3.7), of kind `build`, `ingest`, `fetch` or `nix`, each with a `drv` and a `meta`
  part (D-44). **References** are strings: `job:output`,
  or literal `oh_…` / `/nix/store/…`. Inputs have the D-33 shapes. Every build names its base (D-16). Parsing is strict: unknown fields, dangling references and cycles are
  errors, reported with node and field.
- **The project root** is the graph file's directory. It holds `.xin/store` (the default project store,
  created on first build), `xin.lock` (D-23) and the result view `xin-results/`.
- **Evaluation** happens in dependency order (deterministic, by job id). Leaves are ingested (D-18, with a
  stat cache in `cache/ingest/`) or resolved (D-35). For a build node, IH is computed from its
  resolved recipe, followed by a lookup: realised with all outputs present → cache hit; conflicted → blocked
  (D-22); else build. A build whose claim conflicts (outputs forgotten or never copied, built again
  with other bytes) has failed: its dependents don't run on the other outputs, in the build that
  found it as in later ones (D-22). A failure skips the node's dependents and nothing else. Resource requests are
  hints. The project root and `$HOME` are forbidden in outputs (§5.2).
- **The result view** was `xin-results/<job id>/<output>`, relative symlinks into the store, for build
  nodes and for ingest nodes (`out`). Links of
  failed, skipped and removed nodes are deleted: a stale result next to a failed rebuild is
  worse than none. A job's links are updated as soon as it settles (D-54). Other snapshots can
  be viewed the same way, in `xin-results@<name>/` (D-55). Since D-60/D-61, views show a declared export.
- **Later:**
  - parallel scheduling: done (D-46, D-47);
  - remote stores and runtime closures: done (D-50); downloading a remote hit's closure as soon
    as it is known, rather than when a downstream job asks, is still open;
  - registering pushed jobs as GC roots on a server, for archives (D-52).

### 7.4a Fetch nodes
**D-39. `fetch` nodes, URL and git** (implemented: `xin-sandbox/src/fetch.rs`). They are the
D-17/D-30 FODs. xin runs them outside the sandbox with the host's `curl`, `git` and `tar`: these
are well-tested tools, and the fetchers stay declarative (no user code).
- **URL:** `{url, sha256?, unpack: none|tar|zip, strip?}`. IH = H(kind fetch, type url, sha256,
  unpack). `sha256` accepts hex or SRI. `unpack: none` makes the file itself the object; `zip`
  is unpacked by xin itself (D-124).
- **git:** `{git, rev?, submodules?}`. `rev` is a branch, tag or full commit (default: the remote's
  HEAD). IH = H(kind fetch, type git, commit, submodules). Branches and tags are resolved with
  `git ls-remote` (annotated tags peeled). The fetch is a shallow fetch of the commit, with a full
  fetch as fallback. The checkout has no `.git`, LFS smudging is off, and `core.autocrlf=false`.
- **Identity is the content, never the source:** the URL is not in IH, so a mirror with the same
  sha256 is a cache hit, and a git checkout and a tarball of the same tree have the same OH.
- **TOFU (D-23):** without `sha256` or a commit, the lock key is `{kind: fetch|fetch-git, url,
  unpack | rev, submodules}` and the pin is `{sha256}` or `{commit}`. **A pinned or explicit
  fetch whose IH is realised never touches the network.** A download that doesn't match is a hard
  error (it names the lock, if the pin came from there). `xin lock update <job>…` drops the pins those
  jobs used, `--all` every pin (one of the two is required), and the next build re-pins (a
  branch moves to its current commit).
  `xin lock list` shows the pins, `xin lock show <job>` those one job uses; a job id with no pins gets the ids that look like it. An unpinned fetch has no IH before its first download, so a failed
  first download leaves no exec record. Its error is reported in the build output.
- Every download that knows its IH writes an exec record (`kind: fetch`, source, the stderr of
  the commands as a log), failed ones included, so `xin job log <job>` works for fetches too.
- Downloads say they are xin: user agent `xin/<version>` for curl, git over http(s) and the
  remote client (`xin_store::USER_AGENT`), nothing about the user or the machine. Data portals
  ask tools to identify themselves, and the request no longer depends on the host's curl. It
  is not part of the IH. A fetch may set its own (`user_agent`, D-120).
- Not yet: mirrors lists, other hash algorithms (md5 of data providers, D-17), zip, git LFS,
  content-defined resumable downloads, fetching through a remote store first.

### 7.4b How xin writes JSON
**D-40. One pretty form for all JSON that isn't content-addressed.** `Value::pretty()`
(`xin-store/src/canon.rs`) is the only writer for that JSON. It is deterministic: keys in
canonical (RFC 8785) order, canonical string escaping, two-space indent, `[]`/`{}` for empty
values, and a final newline. It covers the store header, manifests (`m/`), claims (`r/`),
execution records (`x/`), Nix import records (`n/`), `p/` ingest entries, leases, the ingest
cache, `xin.lock`, the jobs' `$XIN_INPUTS`, and JSON printed by the CLI.
- **Exception:** a record whose id *is* the hash of its file bytes stays in canonical form
  (D-24): recipes in `d/` (`b3sum` = IH) and snapshots in `s/` (`snap_`). Lock keys and conflict
  file names are hashes of canonical encodings, but they are never written as JSON.
- Readers of pretty files parse leniently (any layout, same value rules: no floats, safe
  integers). Readers of `d/` and `s/` still require the canonical bytes.
- `xin.lock` is still deterministic and sorted by key (D-23), now one indented block per entry.

### 7.5 From an object to its logs
**D-37. The "produced by" index `p/`.** Manifests can't say where an object came from (they are
deterministic), and `r/` only maps IH → OH. So every claim also creates
`p/<sh>/<oh>/<ih-hex>`, an empty file, for each of its outputs. That covers alternate claims too.
Ingest creates `p/<sh>/<oh>/ingest-<hash of the path>.json` with `{path, first_seen}`.
- It is many-to-many: one object can come from several jobs (early cutoff, identical recipes
  under different job ids, conflicts), and each job has several runs in `x/`.
- Entries are written once, after the claim, so they only ever point at existing claims. A crash
  in between loses an entry; `xin fsck` will rebuild `p/` from `r/`. It is a real directory and not
  `cache/`, because remote stores must answer it as a lookup path (one listing).
- **`xin job log <job id[:output] | path | oh/ih prefix>`** (job ids via the latest snapshot that has them,
  failed runs included (D-38), then a path into the store, any view, D-103): object → `p/` → IHs → `x/<sh>/<ih>/` →
  the runs that produced *this* output → `logs` → `l/`. It lists the runs (time, wall time, CPU time and peak
  memory (D-103), status, job id) on stderr and prints the latest run's stdout and then its stderr to stdout, each under a header on
  stderr (an empty one is only named); `--stdout` or `--stderr` prints just one, without a header. `--all` prints every run's log,
  `--run N` the log of run N of the list (D-103), `--list` only lists. For an IH it shows all runs, failed ones included. `--snap <ref>` looks the
  job id up in that snapshot (`HEAD~n`, a bookmark, a hash prefix) instead of the latest one that has it.

## 8. Garbage collection (format implications only)
- Classes: **precious** (recipes, realisations, execution records, logs, snapshots, sources,
  config) and **disposable** (job outputs).
- Disposable objects are ranked by `cost_to_reproduce / size`, weighted by age and by
  distance from the snapshots the user cares about. `cost` comes from the execution records, and
  `size` from the manifests. Both are already in the format.
- Deleting an object never deletes its realisation (D-1). The realisation is what lets us skip
  the object entirely later.

**D-41. `xin store gc`, first version: reachability from an activity-based window** (implemented:
`xin-store/src/gc.rs`; project stores only, no ranking yet). Since D-148 this is `xin store gc
--trim`; plain `xin store gc` keeps the outputs of every snapshot.
- **Kept snapshots (resolves Q-14):** HEAD and bookmarks; *all* snapshots of today; *all* of the
  last earlier day with changes; and for each of the 30 (`--days`) earlier days with changes,
  that day's earliest and median changing snapshot (the upper median of an even count, since
  D-105: so a day thinned to those two keeps both). Days are UTC calendar days, but only days
  with changes count, so a month of holiday doesn't empty the window. A snapshot *changes*
  something if the graph or the lock differ from the previous snapshot, or if a job's success,
  outputs or Nix path differ from what that job last had.
- **Live:**
  - the outputs, Nix paths and recipe inputs/base (`d/`) of every job in a kept snapshot;
  - the graph and lock objects of *every* snapshot, which are tiny and needed to rebuild it;
  - the result view's targets (with D-60: every `xin-results*/` in the project root);
  - all closed over manifest `refs` and `nix_refs`. Copied Nix imports count as objects.
- **Deleted:** every other object in `o/` (two-phase: manifest, rename to `.trash-*`, sweep).
  Realisations, recipes, run records, logs, snapshots, `p/` and `n/` records stay. A collected
  output is rebuilt (or re-fetched from its pin) on demand. A nondeterministic job then
  produces a conflict (D-4), as it should.
- **Ingested copies are protected:** a dead object whose only producers are ingests may be the
  last copy of data whose source has changed. `xin store gc` lists them with their source paths and
  deletes them only with `--remove-ingested`. One whose source still holds it is collected (D-143). (Ingests that merely point at data, D-18 external
  sources, will be collected freely once they exist.)
- **Fetched objects are disposable**: the pin lets them be re-fetched. If upstream vanishes,
  they are gone. Teaching bookmarks what to protect (the build closure versus the runtime
  closure) is for later.
- **Nix:** a `roots/nix/<path>` link is removed when its Nix closure has no live path. Nix's own
  GC may then collect it; xin never runs it.
- **`failed/` is emptied.**
- **Exclusive:** GC creates `gc.lock` (`O_EXCL`, with lease info), *then* checks for other
  live leases and refuses if there are any. `Store::open` takes its lease *first*, then waits
  while a live `gc.lock` exists. So either the GC sees the lease, or the opener sees the lock. A
  stale `gc.lock` of a dead process on this host is ignored. `--dry-run` takes no lock.
- Later: ranking by cost to reproduce divided by size, with a size target. Shared stores: D-42.

**D-42. Shared stores: attachments, project roots, temp roots** (implemented:
`xin-store/src/shared.rs`, `gc.rs`). The first slice that lets a project *use* a shared store,
and the GC that goes with it.
- **Attaching:** the graph's `stores` lists the project's other stores, in lookup order
  (D-12): `[{name, path, id}]`, `path` relative to the project root or absolute, `id` the
  optional `store_id` (D-44; this replaced a machine-local `.xin/stores.json`: the stores a
  project uses are part of its definition and belong in VCS). `xin store list` shows them. A
  declared store that is missing or has another `store_id` is an error ("store moved"), never a
  silent search; so are the project store itself and one store declared twice.
- **Lookups fall through:** a build node whose IH has no usable realisation in the project store
  is looked up in the attached stores, in order. On a hit, the outputs' runtime closure is glued
  into the project store (D-10: stubs for every object, import records for its Nix closure), the
  recipe is copied to `d/`, and the node counts as cached. A conflicted claim there blocks, as
  at home (D-22). Shared stores never hold glue stubs themselves (they are closure-complete).
  The project keeps no realisation of its own for such a hit; it asks again next time (one lookup).
- **Fetch nodes** fall through the same way, but only with a known pin (graph or lock): without
  one the identity isn't known before the download. A conflicted claim elsewhere doesn't block a
  fetch, because the download is checked against the pin anyway.
- **Ingest nodes** glue data that an attached store already has instead of copying it. That
  needs the hash before the copy, so on a stat-cache miss with attached stores, changed data is
  read twice when no attached store has it. (Multi-TB data should be an external source, D-18.)
  The stat cache then answers for the stub as for a copy.
- **The project id** is the `store_id` of the project store. It survives moving the project; a
  re-created project store is a new project, and its old roots go stale.
- **Project roots:** `roots/<project id>.json` in each attached store,
  `{v, project, path, host, uid, updated, objects}`. `objects` are the project store's glue
  stubs that point into this store. It is not the snapshot list §6.2 first proposed: the snapshots
  live in the project store, which other users of the shared store usually can't read, and the
  project's own GC already knows what it needs. `path` (the project root) is a hint for humans only
  (who to ask), so P2 is not affected. The root is rewritten (temp file, rename) after every
  `xin build` and after the project's `xin store gc`, which deletes dead stubs first; so a root
  over-approximates between two project GCs and shrinks with them. A project without stubs into the
  store removes its root.
- **Temp roots:** a process with a lease on a shared store appends what it is about to use to
  `tmp/<lease>/roots`, one `oh_…` or `/nix/store/…` per line (one writer, so appending is safe on
  NFS). Then, if a GC is running, it waits for it to finish, and only then checks that the object is
  there. Users: glueing (the outputs), commits (after sealing, before placing), cache hits of
  builds, fetches and ingests, the inputs and Nix closure of a build, and Nix imports.
- **GC of a shared store** (`header.shared`) is not exclusive: it takes `gc.lock`, *then* reads
  the project roots and every lease's temp roots. A writer writes its temp root *then* checks the lock.
  So either GC sees the temp root, or the writer sees the lock and re-checks after the GC. Opening a
  shared store doesn't wait for a GC; only the use of objects does. Live in addition to D-41
  (which still applies to the store's own history, if any): every project root (closed over
  `refs` and `nix_refs`) and every temp root. Of `failed/` only the attempts the GC's user owns are removed.
  Trash is swept by its owners (§6.2).
- **Stale roots** (not refreshed for `--stale-days`, default 90) are reported, never ignored.
  `xin store roots` lists the roots of a store; `xin store unroot <project id>` removes one
  explicitly. A store removed from the graph keeps the project's root until then.
- **Moving** (`xin store attach`): stubs and Nix GC roots hold absolute paths. Nix records where a
  root *link* is, so a moved store's `roots/nix/*` are no roots at all until registered again.
  After a store moved, its `path` in the graph is edited (its `id` stays). Then, as after the
  project itself moved, `xin store attach` re-registers every Nix root that Nix doesn't
  know at its current path (in each store we can write), points each broken stub at the attached
  store that has its object (content addressing makes any such store a correct target) and
  refreshes the project roots. Nothing is searched for: the user names the new path.
- **`xin store gc --sweep`** deletes all trash of a store, whoever owns it, and nothing else: no
  collection, no lock (trash is already out of the store). Other users' objects can only be made
  writable by root (D-26), so it is meant for root's cron; what it can't remove is reported and
  the exit status is non-zero. Failed attempts of users who never come back stay (later).
- Placement (building *into* an attached store): D-43.

**D-43. Placement** (implemented: `xin-sandbox/src/exec.rs` `run_build_into`,
`xin-store/src/shared.rs`). Which store a build's outputs go to (§6.1, D-12). It is not part
of IH (D-2).
- **In the graph:** a build, netbuild or fetch node's `meta.store`, or `defaults.meta.store`
  (for all three), names one of the
  graph's `stores` (D-42, D-44; an undeclared name is a parse error). Not writable for us: the
  node fails and says so. Without it, outputs go to the project store.
- **Changing `meta.store` moves nothing by itself;** `xin store locations` verifies and fixes (D-45).
- **Snapshots record where each job's outputs are:** `store` in every job entry with outputs,
  the store's name or null for the project store (built into, or found in, D-38).
- **Fetches place too:** a download is staged in the target and claimed there, the execution
  record and log stay home, and the project store gets a glue stub: a big download goes to
  the big disk. `xin check` downloads a placed fetch again there, against that claim.
- **Only a job that makes its result places, and demanded bytes** (Q-23, D-146): a result whose bytes are
  downloaded or made again goes where its job is placed. A result that already exists (in the project store or an attached
  one) is used where it is; placement doesn't move it.
- **The job runs as usual** against the project store: inputs, mounts, logs, execution
  record and a failed attempt all live there (`xin job log`, `xin job enter` work unchanged;
  a failed attempt is copied home if the target is on another filesystem).
- **The outputs are staged in the target's `tmp/`**, so the commit is a rename on its
  filesystem. Before the closure check, the Nix paths the outputs may reference (the job's
  Nix inputs and the Nix references of its object closure) are imported there (rooted, D-14),
  and each missing object reference is copied there with its closure (re-sealed, must hash the
  same). That is D-10's "runtime closure, not build closure": the base environment and inputs
  the outputs don't reference stay home.
- **The claim and the recipe go to the target**, with no execution record (that stays in the
  project store; the claim's `by` says who built it). The project store gets glue stubs for the
  runtime closure and no claim of its own: later builds find the result in the attached store
  (D-42), and the project root there keeps it alive.

**D-44. Node definitions are split into `drv` and `meta`; stores are part of the graph**
(implemented: `xin-graph/src/format.rs`). The graph format is still fluid (greenfield).
- **`drv`** is everything that determines a node's result. For a build it is exactly the
  hashed recipe (D-2): base, script/argv, env, inputs, path, outputs, salt. For leaves it is
  what they get: ingest `path`, nix `flake`/`attr`/`expr`, fetch `url`/`git`/`sha256`/`unpack`/
  `strip`/`rev`/`submodules`. (A fetch's identity is narrower than its `drv`: the URL is
  how, the pin is what, D-39.)
- **`meta`** is hints that never change a result: build `resources` and `store`. Editing
  `meta` never rebuilds. Leaves have no `meta` fields yet. Unknown fields are errors in both
  parts, so a hint put into `drv` (or the reverse) fails to parse instead of silently changing,
  or not changing, the hash.
- `defaults` has the same split; it holds only `defaults.meta.store` (no base: D-16).
- **`stores`** (top level, an array: the lookup order) declares the project's other stores
  (D-42). They are part of the project's definition and live in VCS with it; paths may be
  relative to the project root. `xin store init --shared` prints a ready declaration.

**D-45. Verifying and fixing where results are: `xin store locations`** (implemented:
`xin-graph/src/locations.rs`, `xin-sandbox/src/place.rs`). Placement (D-43) only applies when a
job is built; after `meta.store` changes, results stay where they are until moved.
- **A job's location** is that of its *latest result* (the newest snapshot entry with an IH and
  outputs; a job never built has none). A store *holds* it if it has every output as a real
  object, and *claims* it if it has a realisation of the IH to exactly these outputs. It is
  **placed** when its wanted store (`meta.store`, else the project store) does both. Other
  holders are extra copies.
- **`xin store locations verify [-a]`** lists misplaced jobs (exit status 1), with their
  holders, extra copies and outputs that are gone.
- **Copying** is one primitive in every direction (up into one of the project's stores, down
  into the project store, across): from the project store's view (its objects, or stubs into
  any of its stores) into the destination, with the runtime closure (copied and re-sealed,
  D-43), GC roots for the Nix paths it references, the recipe, and a claim there.
- **Logged like everything else:** every copy writes an execution record (`kind: copy`,
  `from`, `to`, objects copied, times) in the project store and at the destination, and
  `xin job log` lists it with the job's runs. It is no run (`xin_store::is_copy`): it
  reproduces nothing for `xin check`. `makeitso` writes a **snapshot** whose job entries
  have state `placed` (`ih`, `outputs`, `from`, `store`), so `xin snapshot list` shows the move.
- **`xin store locations makeitso`** copies every misplaced job to its wanted store. The
  project then uses that copy: its stubs are pointed there; a copy down replaces stubs with
  real objects. Without `--remove` the project keeps its own copy of a result placed elsewhere,
  and its root there also lists the outputs of jobs placed there (`wanted`), so that store's
  GC keeps them although the project has no stubs to them.
- **`--remove`** drops the other copies. The project's own copy becomes a stub into the wanted
  store; that swap needs the project store to ourselves (`gc.lock` and no other leases, as
  D-41). In every other store holding it, the project's root is refreshed and a **GC limited
  to these outputs** runs (`GcOptions::only`): liveness is computed as always (other projects'
  roots, temp roots, the store's own history), so only what nobody else needs is deleted.
  Realisations stay (D-1). Result links that led to a copy that went, in the project and its
  clones, are pointed at the one that stays (as D-138 repairs them).

**D-46. Parallel evaluation within a budget** (implemented: `xin-graph/src/eval/`,
`sched.rs`).
- **The engine:** one scheduler thread owns the graph; nodes run on worker threads (builds
  block in `run_build`, so OS threads suffice, no async runtime). A node is *ready* when its
  dependencies are done; a build then has its IH and is looked up (D-47); a miss queues for
  the machine. **Ingest and Nix nodes queue for the machine too**, one CPU each (ingest
  hashes and copies every byte; a Nix evaluation takes a CPU and, for nixpkgs, gigabytes:
  they reserve 256 MiB and 2 GiB). They run in xin's own thread, pinned to the granted CPU
  by thread affinity, which the `nix` processes they start inherit. Builds the Nix *daemon*
  runs for a resolve are outside our cgroups and budget: the daemon's own `cores`/`max-jobs`
  govern them. **Fetches** wait on the network, not on CPUs: they run in 4 slots of their
  own, at most one per server unless the program allows more (D-121). Each leaf task works on a copy of the lock file; its pins are merged when it finishes. Store errors stop new work;
  running jobs finish first. `progress` reports nodes as they finish; the evaluation lists
  them in graph order.
- **The budget:** the CPUs this process may run on and 90% of `MemAvailable` at the start;
  `xin build -j N --memory SIZE` lowers either.
- **`cpus`** (meta, unhashed): a count, default **1**: that many CPUs no other counted job
  holds (cpuset or affinity, D-32), so parallel jobs never share CPUs. **`"all"`**: every
  CPU, with at most one single-CPU job beside it. **`"exclusive"`**: every CPU, and
  nothing else meanwhile. A count beyond the budget fails that job.
- **Memory:** declared `memory` is the limit and the reservation. Undeclared, the job is not
  limited, but reserves its last peak (`memory_peak_bytes` of the execution record behind
  its latest result, H-3) plus 25%, or 1 GiB if it has none. Reservations of running jobs
  must fit the budget, except that a job runs alone if it's bigger than the whole budget.
- **Order:** longest remaining path first: each build weighs its last wall time (at least
  1 ms), summed along the longest chain of dependents. **The head of the queue is not
  overtaken:** when it doesn't fit, nothing behind it starts, so a big job is not starved
  by a stream of small ones (it reserves the room it waits for). *Refined by D-198:* what
  can't delay it may start.
- **Not yet:** learning ingest and Nix reservations. (Per-remote download slots: D-50; OOM
  retry: D-51.)

**D-47. Lookups in waves; remote stores** (waves implemented; the remote is design).
- **Waves:** with output addressing, a build's IH is only known once its inputs' outputs
  are, so lookups can't all go out at once, but everything that becomes ready together is
  looked up together: every tier is asked through `lookup_many(ihs)`, the next tier only
  for the previous one's misses (local, then the graph's `stores`, then remotes). A
  10,000-sample pipeline five deep costs about five requests per tier, not 50,000.
- **A miss is a miss.** Nothing is negative-cached or re-asked within a run, and a store
  only has what was built into it or explicitly pushed there for caching; there is no
  "maybe it's being built elsewhere".
- **The remote that comes first is a xin server** (static HTTP/S3 later, behind the same
  interface). One `POST /lookup {ihs}` answers per hit:
  - the realisation with its **signature** (H-1). **Remote claims must be signed**: a hit
    counts only if signed by a key the project trusts for that store; unsigned or
    untrusted claims are misses;
  - the outputs' **runtime closure**: every object reachable through `refs`, with sizes
    and blob lists (D-13), and the Nix closure (store paths with `nar_hash`, signatures).
- **Build without the bytes:** a chain of remote hits resolves from this metadata alone. An
  object is downloaded only when a *local* job needs it as an input (or the user asks for
  it); the result view links what is present.
- **Runtime dependencies of a remote result a local job needs:** the whole closure from the
  lookup answer is planned at once, minus what any local tier has. Objects come as blobs
  (file-level dedup, resumable) into the project store and are sealed as usual (they must
  hash the same). **Nix paths, in this order:** the machine's `/nix/store` (already there:
  only rooted); our stores' copied imports (D-14), local and shared before remote, in the
  graph's `stores` order; **only then** Nix's substituters (`nix-store --realise`, narinfo
  signatures checked). Our stores come first because they are under our control and keep
  what the project used; the machine's own store comes before any remote because it costs
  nothing.
- **Push includes the Nix paths:** pushing a result pushes its whole runtime closure,
  Nix paths included as copied imports, whether or not some substituter also has them. A
  signed claim on a server is then resolvable from that server alone, also after
  cache.nixos.org has dropped a path or for flakes that exist only on someone's disk.
- A local job is admitted only once its inputs' closure is present; downloads are scheduler
  tasks with their own slots per remote, started when the miss decision is made, so they
  overlap running builds.
- **A failing remote is blacklisted for 5 minutes,** at the first failure (connection
  refused or timed out, TLS, 5xx; not a 404, which is a miss). Connect timeouts are short
  (seconds). The mark is a file with its expiry in the user's cache
  (`$XDG_CACHE_HOME/xin/down/<store id>`), so the jobs of this run, parallel runs and the next
  run all skip it instead of each paying the timeout: no per-job retry-and-time-out as Nix
  does with a dead substituter. While it is down its lookups are **soft misses**: the job
  goes on to the next tier and may be built locally, but nothing remembers that answer: no
  negative cache, no "the remote lacks X" anywhere, and the next lookup after the 5 minutes
  asks again. The evaluation reports which jobs were decided while a store was down. Its
  downloads go to the next source. Running transfers that fail resume from another source if there is
  one, else the job that needs them fails (not "skipped", so a rerun after 5 minutes picks
  it up). `xin store status` shows marks; a lookup that succeeds clears one.

**D-48. The xin server, first slice** (implemented: `xin-remote`; `xin serve`, `xin key`).
- **One process serves one store** (`xin serve <store> --listen host:port --key <file>`):
  synchronous, a few worker threads, like the rest of xin (`tiny_http`); the client uses
  `ureq` (rustls with aws-lc). **Plain HTTP:** TLS and access control come from a reverse
  proxy in front of it for now.
- **The server signs** the claims it hands out, with its own ed25519 key (`xin key generate
  <name> --out <file>`, printed as `<name>:<base64>` like Nix's keys). It signs on the fly at
  lookup, so nothing changes in the store format. The signed message is the canonical
  `{"xin-claim": 1, "ih", "outputs"}`: it names no store, so a signature stays valid when the
  claim is copied (a pusher's or builder's own signature can be added later: `sigs` is a list).
  A signature means "this server vouches for it"; what a server vouches for is a matter of
  who may push to it (next slice).
- **Protocol v1** (`xin-remote/src/proto.rs`): `GET /v1/info`; `POST /v1/lookup {ihs}` with
  at most 10,000 IHs per request → hits (outputs, conflicted, sigs) whose outputs are all on
  the server, plus `objects`: the runtime closure of all hits' outputs, each once, with size,
  file count, `refs` and `nix_refs` (from the manifests). JSON through `Value::pretty()`
  (D-40).
- **The client** keeps a hit only if one of the project's trusted keys signed it; others are
  misses, listed as `untrusted`. Closure metadata of untrusted hits is dropped.
- **Down marks** as in D-47: any failure (connect, a 3 s connect timeout, a 10 s lookup
  timeout, TLS, an error status, an unreadable answer) writes `$XDG_CACHE_HOME/xin/down/<hash
  of the URL>` with `until` = now + 5 minutes; while it holds, lookups don't touch the network
  and return soft misses with the reason; a successful lookup removes it. A server that
  accepts connections but never answers (seen in the test: a kept-alive connection to a
  stopped server) costs one lookup timeout per 5 minutes per user, not one per job.
- **Next slices:** remotes in the graph and as a tier in the evaluator's waves, with
  remote-only results: done (D-50). Push and Nix paths from the server: D-50.

**D-49. Objects travel whole: manifest plus content stream** (implemented:
`xin-store/src/archive.rs`; `GET /v1/m/<oh>`, `GET /v1/o/<oh>?offset=N`;
`Remote::fetch_closure`). Replaces per-file blobs (D-13) for transfers.
- **Why not file by file:** outputs with many small files (environments, per-sample
  results) would cost a request each (100,000 files at 20 ms is over half an hour); one
  stream runs at line speed and reads the disk sequentially. Jobs bind whole objects, so
  partial fetches don't help them; cross-object file dedup would need a local index by
  content hash that no store keeps. The cost: a rerun that changes one file of many
  transfers the whole object (a delta request against an object the client has can be added
  later without changing the format).
- **The content stream** is the contents of the object's files concatenated in tree order
  (depth first, entries in bytewise name order, as hashed, D-7), nothing else: names,
  types, sizes, exec bits and symlink targets come from the manifest. The stream is
  therefore a pure function of the OH.
- **Receiving:** fetch the manifest; rebuild the tree from it and **compute its OH, which
  must be the one asked for**, before any content is read. Create the skeleton (directories,
  symlinks), then fill the files from the stream, each hashed as it is written and checked
  against its blob hash when complete (a damaged file is named). Commit as usual (sealing,
  D-28): it must hash the same. References come first (the manifest lists them); the Nix
  paths it references must be on the machine already (else the download fails, naming
  them).
- **Resume:** the receiver's offset is the bytes it has written and hashed; after a broken
  connection it asks for `?offset=N` (up to 5 resumes per object, as long as each attempt
  made progress). A connection that fails without progress marks the remote down (D-47).
  What arrived survives the process (D-51).
- **Compression** is a transfer encoding of the stream (offsets count uncompressed
  bytes, so resume is unaffected): zstd, D-51.
- **Static remotes** (later) store the same: `m/` manifests and `o/<oh>` as the (compressed)
  content stream, resumed with HTTP `Range`.

**D-50. Remotes in the evaluator; push is a copy over ssh** (implemented: `remotes` in
`xin-graph/src/format.rs`, `Transfers` in `eval/transfers.rs`).
- **Declared in the graph's `remotes`** (`[{"name", "url", "keys"}]`), not in `stores`:
  remotes are always asked after every local store (D-47), can't be placed into and hold no
  project roots, so one array with an order rule would only invite mistakes. Names share
  one namespace. `keys` is required: without a trusted key no claim could ever count.
- **The tier:** each wave asks the remotes, in order, for what no local store had (one
  request per remote per wave). A hit signed by a trusted key with the job's outputs is
  **cached, `from` the remote**; a conflicted one blocks (D-22). The recipe is stored in
  `d/`. Once its outputs are here (downloaded), the hit (a build's, or a pinned fetch's) is
  **claimed locally** (D-146): in
  the store the job is placed in if they went there, else the project store; so the next
  run finds it at home, and `xin check` has a claim to compare a rerun with (D-93). A hit
  whose bytes never came is asked again next run. (Before, no claim was written, to keep a
  remote's results revocable by dropping its key; decided against: a downloaded result
  counts as built here.) The lookup answer's closure (`objects`) records which remote has
  which object.
- **Build without the bytes:** dependents compute their IH from the remote outputs' OHs, so a
  chain of remote hits needs no transfer. Objects are downloaded (D-49, closure included)
  only when (a) a build that missed needs them as inputs: it is queued for the machine only
  once they are here (D-47), or (b) the node is *wanted*: a target named on the command line,
  or without targets a node nothing in the graph depends on. Intermediate results stay remote;
  naming them as targets downloads them. The result view links only what is here.
- **Downloads are scheduler tasks,** 2 slots per remote, one task per object (with its
  closure), however many jobs wait for it. A failed download tries the next remote that
  announced the object; when none is left, the jobs waiting for it **fail** (not skipped, and
  nothing remembers it, so the next run tries again). A content stream that stalls for 60 s is
  broken and resumed (D-49). Store errors stop the evaluation as usual.
- **Soft misses are reported:** the evaluation lists each remote that was down, why, and the
  jobs that then missed everywhere (`xin build` prints them).
- **Nix paths need no transfer:** an IH includes its Nix inputs by path, and a build can only
  reference Nix paths in the closure of its inputs. Those come from the graph's own Nix
  nodes, which every client resolves (realises and roots) before any build is looked up; so
  every Nix path a remote result references is already on the machine, down a chain of remote
  hits too. The exception is a literal `/nix/store/…` reference in the graph that is not on
  the machine: the download then fails naming the path (`MissingNix`, D-49). Hence the
  "Nix paths from the server" slice of D-48 is dropped.
- **Push is a copy over ssh, not an HTTP upload:** the server's store is a store like a shared
  one, so filling it is D-45's copy primitive (closure re-sealed, Nix paths as copied
  imports, GC roots, recipe, claim) with the destination reached over ssh; access control is
  ssh's. The server keeps signing whatever its store claims. Implemented: D-52.

**D-51. Follow-ups to D-46 and D-49.**
- **Out of memory without a declared limit: once more, alone** (implemented: `eval/engine.rs`). An
  undeclared memory is only a reservation (D-46), so an OOM kill may be another job's fault
  (a peak bigger than last time, or a neighbour's). Such a job is queued once more with the
  whole memory budget reserved, so it runs alone (at the head of the queue nothing overtakes
  it, D-46, D-198). If it is killed again, it fails ("…; also when run alone"). A declared `memory` is
  a limit: running out of it fails at once (raise it). Not tested end to end: a global OOM kill
  can't be provoked reliably in a test.
- **Content streams are zstd-compressed** (implemented: `server.rs`, `client.rs`) when the client
  sends `Accept-Encoding: zstd` (ours always does): level 3, compressed on the fly from the
  requested offset, sent chunked with `Content-Encoding: zstd`. Offsets still count uncompressed
  bytes (D-49), so resuming starts a new compressed stream there. Level 3 runs at about disk
  speed on one core and costs little on data that is already compressed (BAM, gzip); text
  shrinks several-fold. `Fetched.received` counts bytes on the wire; `xin build` prints both.
- **Partial downloads survive the process** (implemented: `Store::partial`,
  `Unpacker::resume`). An object is unpacked into `cache/partial/<oh>` (rebuildable data,
  never authoritative), not into a stage, under an exclusive `flock` on
  `cache/partial/<oh>.lock`: the kernel drops it when the process dies (Ctrl-C included), and
  a second process that wants the same object waits, then finds it in the store. The next
  attempt re-hashes what is there in stream order: complete files that hash right count, a
  shorter file is re-hashed and appended to, and the stream resumes at that offset; anything
  else is written again. Finished, the tree is renamed into a stage and committed as before
  (it must hash the same). Received data that doesn't match its hash is thrown away. `xin store gc`
  removes partials no process holds (`partial:` in its report).
  In a shared store (D-42) each user has their own, `<oh>.<uid>`, and a GC removes only those of
  the user who runs it (as for failed attempts, D-148): the files are that user's, so nobody else
  could go on with them, lock them or remove them.

**D-52. `xin push`: a store copy over ssh** (implemented: `xin-remote/src/push.rs`,
`xin push`, `xin store receive`).
- **Where to:** a remote's optional `ssh` in the graph, `[user@]host:/absolute/store/path`.
  `xin push <remote> [job…]` runs `ssh <host> xin --store <path> store receive` (`XIN_SSH`
  replaces `ssh`, e.g. to add options) and talks to it over the pipe. The receiver opens the
  store like any writer (lease, temp roots, D-42), so it works next to a running `xin serve`.
- **What:** each job's latest result (from the snapshots, as `xin store locations`, D-45), by
  default every job of the graph that has one. Jobs whose outputs are only on a remote are
  skipped and named. Ingested data is not pushed (it has no claim; consumers ingest their own).
- **The copy is D-45's,** carried over the pipe: the outputs' runtime closure, every Nix path
  in its Nix closure as a **copied** import (D-14, D-47: usable from that store alone; the
  record's `nar_hash`, refs and sigs are kept), the recipe (it must hash to the IH), an
  execution record `kind: copy` on both sides, and the claim. A conflicting claim there is
  reported and makes `xin push` fail (D-4).
- **Only what is missing travels:** the sender offers the closure (object ids and Nix paths);
  the receiver answers what it lacks. Nix paths come first, then objects, references first,
  each as its manifest plus content stream (D-49) and committed as usual (sealed; it must hash
  the same).
- **Nix paths are checked against Nix, not against us:** a path in `/nix/store` is sent as its
  *layout* (names, types, sizes, exec bits, symlink targets: a walk, no reading) and its content
  stream, so the sender reads it once. A hash the sender computed would only prove the bytes
  survived the pipe (ssh does that already). The receiver instead computes the **NAR hash** of
  what arrived (`xin-store/src/nar.rs`, checked against `nix hash path`) and requires the import
  record's `nar_hash`, which Nix computed and narinfo signatures cover; a mismatch is refused,
  naming the path, and nothing of it is kept. Then it commits the tree (computing its OH) and
  records the import as copied. A path the sender has as a copied import is sent as that
  object's manifest, checked both ways.
- **The protocol** (version 1) is length-prefixed `Value::pretty` messages, each object's
  content stream following its manifest; the receiver answers `{"error"}` at the first problem
  and stops, and the sender reports that. No resume: a broken push is simply repeated, and what
  was committed is not sent again.
- **GC on the server: nothing pushed is a root yet.** `xin store receive` writes no history
  entry and no project root, and clients register nothing (D-50), so a `xin store gc` on a server's
  store deletes every pushed output (claims, recipes and records stay). That degrades rather than
  corrupts: lookups only answer hits whose outputs are there, so clients then miss and rebuild,
  and a download already under way fails its jobs for this run. Don't run `xin store gc` on a server
  store until the following exists. **Decided:** no retention by time or use on a server: no
  "keep what was looked up in the last N days", no access tracking. A time rule is a trap that
  goes off months later. **If a server is to be an archive,** pushed jobs can be registered as GC
  roots explicitly, with metadata: project, user, host, date, job ids and outputs, perhaps a
  name. They stay until removed explicitly, like D-42's project roots. Later (not needed for the
  alpha).

**D-53. Iterative execution: job groups, estimates, snapshots on arrival, `xin watch`.**
- **Job groups** say which jobs are alike, for estimates. `meta.group` (unhashed, job-id
  syntax) is set by the composition layer for the jobs one parameterized definition makes
  (`align` for `align/sample_01..96`). Without it, the **automatic group** is the job id's
  parent path plus the recipe's *shape*: H(`base`, the `script` (for `argv`: its first word),
  input names, output names, env *keys*), leaving out what usually carries the parameters
  (references, env values, the rest of `argv`). `align/s01..s96` with one script are one
  group; `qc/fastqc` and `qc/multiqc` are not. Its name is `<parent>/*~<12 hex of shape>`.
  Execution records carry `group`.
- **Estimates** (H-3, D-46): same job id (its last run, read when it is queued: D-171), else
  its group, else the defaults. A group's memory estimate is the **maximum** of its recent peaks (an OOM costs a
  run; plus 25% as for a job's own peak), its time estimate the **median** wall time. Sources:
  the graph's other members of the group with history, and `cache/estimates/<H(group)>.json`
  (the last 32 runs per group, written after each run; derived, deletable), so a new batch of
  samples is estimated from the last one. Later: scaling by input size.
- **A snapshot is written when a graph arrives, not when it is done** (amends D-38). Every
  job then started knows where it comes from: execution records carry `snapshot`. The snapshot
  holds what was given: parent, time, VCS, graph, lock before, targets; HEAD and a history
  entry advance at once. What happened is the snapshot's **result**, written once when that
  version is done or superseded: `s/<shard>/<snap>.result.json` (pretty; named after the
  snapshot, not its own hash) with `jobs` and the lock after. Jobs not finished when it was
  superseded are `superseded` (with their IH if known; the cancelled ones also have an
  execution record `status: cancelled`). A snapshot without result was interrupted. Readers
  see the two merged (`Store::snapshot`, with `finished`). (Fetch and Nix records don't carry
  the snapshot yet.)
- **`xin watch [targets…]`** evaluates like `xin build`, then keeps watching: the graph file and
  the paths of ingest nodes (and project-local flakes) are watched with **inotify** (their
  directories, all of a source tree's; new ones are added as they appear; also the directory
  of every link on the way to one, which may be pointed elsewhere). An event only
  prompts a look: whether something changed is decided by the graph text and the sources'
  fingerprints, so writes of xin's own (`xin.lock`, `xin-results/`) make no version. No
  polling fallback: network file shares are out of scope (D-56). A graph
  that doesn't parse is reported and the running version continues (a generator may be
  half-way through writing it). Each change makes a new version, with a snapshot.
- **Taking a new version while running.** A node is **kept** if the new graph has a node of
  the same job id with the same recipe (`drv`; `meta` may change), all its dependencies are
  kept, and for an ingest node its source didn't change. A kept node's finished status carries
  over (as `cached`: nothing was done for it in this version), and a kept running node keeps
  running and finishes into the new version. Every other
  running job is **cancelled at once** (its cgroup killed; execution record `status: cancelled`),
  and everything else is evaluated anew (cheap for what is done: lookups and the ingest stat
  cache). Downloads in flight finish (they are store-level); fetch, ingest and Nix tasks that are
  no longer wanted finish and are dropped. Each job's result links are set as it settles
  (D-54), also in a version that is superseded later; removing stale links waits for a version
  that finishes. Implemented: `evaluate_versions` and `supersede` in `xin-graph/src/eval/`,
  `xin-cli/src/watch.rs`.
- **Other `stores` or `remotes`: `xin watch` starts again by itself.** Those of an evaluation are
  open for all of it. A graph that declares others is handed over as a version that starts nothing
  (`Version::starts_nothing`): the running jobs it keeps finish, the others are cancelled (as by any
  version), and then the evaluation ends and `xin watch` loads the graph anew, with its stores and
  remotes open and a snapshot. Edits meanwhile are taken as usual: one that declares what is open
  again goes on without starting again. Cancelling everything, as Ctrl-C and a new start by hand
  would, could cost hours of work. A store that doesn't open is waited out like a graph that doesn't
  load, also at the start.
- **Not yet:** rename detection across versions (`renamed_from`), size-scaled estimates,
  an ETA in the progress display.

**D-54. The result view is updated per job, as each settles** (replaced by D-60: views are
declared trees, assembled live in `<view>-live/`). A user wants to look at a
job's output while the rest of the graph is still running (a long `xin build`, or `xin watch`
where the last job may be minutes away). So when a job succeeds (built, cached, placed,
ingested, fetched), `xin-results/<job id>/<output>` is linked at once; when it fails, is
skipped or is blocked, its links are removed at once (no earlier result next to a failed
rebuild, as before). When a version finishes, the full update runs as before and also removes
the links of nodes no longer in the graph and of outputs no longer declared. Until a job
settles, its link is the previous build's. `xin job log <job id>` follows the link, so it shows a
finished job's run right away. The progress lines of built and cached jobs show their output
hashes (`name=hash` when a job has more outputs than `out`). Implemented:
`results::job_settled`, called from the CLI's progress callback.

**D-55. Browsable snapshots are views made on demand, not trees kept in the store** (with
D-60, laid out by the snapshot's target tree; the per-job layout is `xin snapshot link --jobs`). A
snapshot's result already maps each job to its outputs; a stored symlink tree per snapshot
would duplicate that, pile up (`xin watch` makes a snapshot per change) and dangle once GC has
collected the outputs of snapshots outside the kept window (D-41). Instead `xin snapshot link <snapshot>
[dir]` makes the tree when asked: `<dir>/<job id>/<output>`, relative symlinks, laid out like
`xin-results/`. Outputs no longer in the store are listed (collected, or only on a remote or
another store), and so are jobs without outputs in that snapshot (failed, skipped). Running it
again updates the view: it removes links that are no longer part of it, and only ever symlinks
and empty directories. The default directory is `<root>/xin-results@<bookmark>` (or
`@<8 hex digits of the snapshot>`, as `xin snapshot list` shows it). Every `<root>/xin-results@*/` is a GC root like `xin-results/` (it keeps what
it links alive, D-41); a view elsewhere is not. `xin snapshot link` says which it is ("protected" /
"not protected"). **A bookmark is such a
view:** `xin snapshot bookmark <name> [snapshot]` also writes `xin-results@<name>/`, moving the bookmark
rewrites it (`--force`), and deleting the bookmark removes it (its links; other files stay). A view of a
snapshot without a result (interrupted, or still running) is refused. Outputs in an attached
store are linked through the project store's stubs. A view keeps those stubs alive, and through
them the project root keeps the objects in the attached store (D-42). Not yet: when an old
snapshot's stub was already collected, the view lists the output as missing even if the
attached store still has it (it could make the stub again). Implemented: `results::{view, remove_view,
view_dirs}`, `xin-cli/src/snapshot.rs`.

**D-56. Network file shares are out of scope.** A store on NFS, SMB or another file share is
slow (many small files, metadata round trips) and fragile (locking, `O_APPEND`, `link` retries,
inotify blind to other hosts' writes) compared with local SSDs. xin does not support stores
or project trees on them. A store is on local disk. Several users of one machine can share
it (§6.2); other machines use `xin serve`, remotes and `xin push` (D-48, D-50, D-52). New
work doesn't consider network file shares (example: `xin watch` uses inotify with no
polling fallback, D-53). What was built for them (`link` on `EEXIST` rechecked, no append-only
log files, `O_EXCL` lock files) stays while it costs nothing, and can be simplified when that
code is touched anyway.

**D-57. Traced execution: `meta.trace`, seccomp user notification, `xin job accessed`.** H-2's
`accessed` field is filled when a build node sets `"trace": true` in its `meta`. Tracing is a hint
(D-2): not hashed, and it changes nothing the job sees. **Input reduction works on objects**: the
question is which inputs a job uses at all. The paths it opened are recorded as a bonus.
- **Mechanism: a seccomp filter with a user-notification listener.** It is installed in xin's
  child just before it executes bwrap (`PR_SET_NO_NEW_PRIVS`, `SECCOMP_FILTER_FLAG_NEW_LISTENER`),
  so it covers bwrap and every process of the job. The listener goes to a tracer thread over
  a socket pair. Calls that take a path wait until the tracer has read the path
  (`/proc/<pid>/mem`) and resolved it, then continue unchanged (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`).
  The traced calls are `open`, `openat`, `openat2`, `execve`, `execveat`, `stat`, `lstat`,
  `newfstatat`, `statx`, `access`, `faccessat`, `faccessat2`, `readlink` and `readlinkat`.
  Rejected: fanotify (mount marks and permission events need privileges; inode marks on every
  input file don't scale), `LD_PRELOAD` (misses static binaries, the busybox base among them),
  ptrace (slower, and it conflicts with debuggers in the job). bwrap's `--seccomp` can't be used,
  because it doesn't return a listener.
- **No seccomp crate.** `seccompiler` has no user-notification action, listener flag or
  ioctls. The `libseccomp` crate binds the C library, and its filter loading builds the BPF
  in the forked child, which must not allocate. So the BPF program is built by hand (and tested
  with a small interpreter), and the few seccomp syscalls are in `trace::notify`. Everything
  else (socket pair, `SCM_RIGHTS`, `poll`, `openat2`, `no_new_privs`) goes through `rustix`.
- **What counts as using an object.** Opening or executing a path in it (**opened**). Also
  looking at one without opening it (**looked up**): its metadata (stat, access, readlink), or a
  path that doesn't exist, which counts for its nearest existing ancestor. A file's size and the
  absence of a file are properties of the object as much as its bytes are
  (`[ -f $in_ref/genome.fai ] || samtools faidx …`). This means a `PATH` search uses every tool
  input it looks in, which is strictly true: the result depends on what is not there.
- **Paths are resolved as the job sees them**: relative to its cwd or `dirfd`, then by
  `openat2(RESOLVE_IN_ROOT)` in `/proc/<pid>/root`, following the final symlink where the call
  does. So a symlink into another object counts for its target, and a buildEnv-style base counts
  for the packages it links to. Calls while bwrap sets up the sandbox are not counted: counting
  starts with the first `execve` of a process other than the one that became bwrap.
- **Not seen:** `fstat`-like calls with `AT_EMPTY_PATH`, which the filter lets through without a stop
  (glibc's `fstat`; the file's open was seen), 32-bit processes and the x32 ABI.
- **Cost:** every traced call stops for the tracer. Measured with a release build: about 30 µs
  per call, so 20 000 runs of a dynamically linked `cat` (760 000 traced calls, mostly the dynamic
  loader) went from 16 s to 40 s. That is why tracing is opt-in. Cheaper would be keeping the
  `/proc/<pid>` descriptors per process and `process_vm_readv` (not done).
- **The record**: `"accessed": {"method": "seccomp-notify-2", "calls": n, "objects": {<oh_… or
  /nix/store/…>: {"opened": n, "paths": [...], "looked_up": m}}}`, for every object and Nix path
  of the sandbox (inputs, base and their closures) that the job used. `paths` are the opened ones,
  relative to the object (`""` is its root), sorted, at most 1000 kept, and `opened` counts all of
  them. `looked_up` is the number of further paths that were only looked up. An object that isn't
  listed was not used.
- **A job that is already built runs once more** when `meta.trace` is set and the project store has
  no successful traced run of its IH. Otherwise turning tracing on would do nothing until the
  inputs change. The rerun is an ordinary rebuild, so nondeterminism shows up as a conflict (D-4).
  `xin watch` doesn't keep a node whose `meta.trace` was switched on (D-53). Switching it off does
  nothing, and neither does switching it on again while a traced run exists.
- **`xin job accessed <job>`** shows the latest traced run per declared input (list items and labels
  separately, then the base): paths opened and paths looked up, and with `--paths`, the opened
  paths themselves. It also shows what was reached through the inputs' runtime dependencies, and
  lists the inputs that were not used at all as candidates to drop.
- Implemented: `xin-sandbox/src/trace.rs`, `accessed` in `xin-sandbox/src/exec.rs`, `traced` and
  `trace_turned_on` in `xin-graph/src/eval/run.rs`, and `xin-cli/src/accessed.rs`.

**D-58. Scripts run with `pipefail`.** A `script` runs as `/bin/sh -e -o pipefail -c <script>`.
With `-e` alone a pipeline's status is its last command's, so `broken | sort > out` "succeeds"
with an empty output and is recorded as built. The invocation is the start of the recipe's
`argv`, so it is hashed: the change gave every script job a new IH (one rebuild each), as it
should, since the same script text now means something else. A base whose `/bin/sh` lacks
`pipefail` fails every script job at once, which is visible rather than silent. Shell is not
meant to be the main interface; this only makes the default one safe. Implemented:
`SCRIPT_PREFIX` in `xin-graph/src/format.rs`.

**D-59. The graph language is Python with t-strings, embedded with pyo3, run in a sandboxed
child.** Decided in direction; the details below are what the spike (`spikes/python-graph/`)
has to confirm or change. Python is a *generator* in the sense of D-36: its product is
`xin.json`, which snapshots record and replay. Graphs written by hand or by other generators
still work, so this decision can be reversed without touching the format.
- **Why Python, after trying the alternatives** (2026-12-04 to 12-07):
  - Rune failed on strings (spike, `spikes/rune-graph/`): no raw strings, and template
    literals reject every `$` not followed by `{` and process escapes, which breaks shell and awk.
  - Nickel's evaluator can't be hooked into xin's asynchronous evaluation, so it can't do IFD.
  - Roc's strings are unusable for inline scripts.
  - Dhall is total, without general recursion.
  - Rust's edit-compile latency is too high for `xin watch`.
  - A custom DSL loses LLM support and the audience.
  - TypeScript (Deno) has tagged templates, but scientists write Python and R.

  Python has the audience. Its known traps (ppg2's lessons) are handled below.
- **Template strings** (PEP 750, Python 3.14+) are what makes the choice work: the library gets
  the literal parts and the interpolated values separately and decides what each `{…}` means.
  - `script` must be a `Template`. A `str` or an f-string is rejected, and `__str__` and
    `__format__` of jobs and outputs raise an error, so a job can't silently end up in a script as
    its `repr`. (`argv` may still be a list of strings.)
  - `{job}` / `{job.stats}` **declares the input** and inserts its path, as Nix's string
    context does. Inserting the literal relative path works in any language; inserting
    `$in_<name>` keeps the script text the same across samples (D-53's automatic groups hash the
    script). The spike chooses (or hashes the group shape over the literal parts only).
  - `{value}` inserts the value as text, as in Nix. `{value:env}` passes it through `env`
    instead. Further format specs can be added (e.g. lists).
  - `rt"""…"""` (raw) is the recommended form, so backslashes reach awk and sed unchanged;
    braces are written `{{ }}`. Indentation is stripped from the literal parts.
- **Embedded with pyo3, in a sandboxed child.** xin starts a child process that initialises
  the interpreter and runs the project's code. The host functions (`xin.build`, `xin.read`, …)
  are xin-graph's Rust, so validation errors (an unknown field, a `/` in a label) are raised at
  the Python call that caused them, and the evaluator can't drift from the format.
  - The child runs in bwrap: the project is read-only, there is no network (network only
    through `fetch` nodes), and the environment is cleared. It is **traced (D-57)**: the files it
    opens are `xin watch`'s watch set and the list of files that made the graph.
  - The child is single-threaded and talks to its parent over a pipe. That keeps a later fork
    server (a warm parent, forked for each evaluation, like D-20) safe.
  - The interpreter version is fixed when xin is built. The stdlib comes from the same pinned
    nixpkgs, and its path goes into the snapshot.
- **The generator doesn't compute.** It reads sample sheets and lists directories, and it
  doesn't do pandas-sized work (that is what jobs are for). So it gets a **restricted and
  extended standard library**:
  - restricted: no network or subprocesses, and nothing that makes the graph nondeterministic;
  - extended: xin's builtins for reading the project (CSV/TSV, JSON, TOML; directory listings,
    sorted).
  - Third-party code arrives through `xin.use` in xin's own packaging format (later).
- **Determinism**: set before any user code runs, in `PyConfig` and the sandbox:

  | Source | Fix |
  |---|---|
  | `str`/`bytes` hashing (set order) | a fixed hash seed |
  | `sys.path`, user site, `PYTHON*` variables, locale | isolated mode, UTF-8 mode, a fixed `sys.path` |
  | directory listings, globs | sorted in xin's builtins; the raw calls are not available |
  | clock, `random`, `uuid`, `secrets`, `os.urandom` | removed, or seeded with a constant |
  | environment, cwd, `cpu_count`, pid | cleared or fixed by the sandbox |
  | the order in which awaited reads complete | conflicting mutations are errors (below) |

  Whatever nondeterminism is left shows up as a graph diff between snapshots, not as hidden state.
- **Imports are a function call:** `helpers = xin.use("lib/helpers.py")` (a local file or
  directory, which becomes an ingest node) or `xin.use(node)` (the output of a fetch, build or
  nix node). The loaded code is content-addressed, and the same object can be a job's input, so the
  generator and a Python job can't disagree about which version ran. Loading code stops the
  world (code dependencies are few and shallow). xin keeps a symlink tree `.xin/py/` of what
  was used and the configuration that lets language servers find it.
- **Data IFD is `await`:** `await xin.read(node, "groups.txt")`, with `asyncio.gather` for
  independent reads. Only the awaiting task waits, so the rest of the evaluation continues. This
  is the Rune spike's model.
- **Declare, mutate, resolve.** The program declares nodes into the job-id tree, mutates them,
  and the tree is resolved into `xin.json` at the end. Mutations replace Nix's
  `final: prev:` fixpoint and follow these rules:
  1. References are to tree paths and are resolved late, so a downstream node sees every
     mutation of its upstream.
  2. Two writes to the same field are an error that shows both stacks, unless the second is an
     explicit override. That also makes the order in which awaited reads complete irrelevant.
     (D-200 replaces this: who wins follows from who asks, without a flag.)
  3. Reading freezes a node: after `await xin.read(node)`, the node and its dependencies can't be
     mutated (an error that shows both stacks), because the data came from that recipe.
  4. A glob mutation (`tree["align/*"].meta.cpus = 8`) applies to what matches at resolve
     time, not when the call is made.
  5. A subtree can be declared under a prefix (`with xin.under("qc/a")`) and then mutated. That is the first answer to
     composition (Q-11, now D-99), and the tree path is the job id (Q-10).
- **Strictness:**
  - Code is formatted and linted with ruff, including implicit string concatenation
    (`ISC`) and closures that capture loop variables (`B023`).
  - Typing is strict, checked by a fast type checker that runs beside the evaluation.
  - The loader checks the AST itself, before running a module.
- **Errors** carry the stack where the node was created, rendered like rich tracebacks.
- **Spike results** (`spikes/python-graph/README.md`, 2026-12-07; the spike is folded into
  `xin-py` and removed by D-74, so its README is in git history):
  - A cold evaluation takes about 25 ms, with no fork server.
  - `{node}` inserts `$in_<name>`: a literal path would need placeholder substitution in xin
    (a format change), because OHs aren't known when the graph is generated.
  - The generator sets `meta.group` from the template's shape.
  - Rule 3 freezes `drv` only.
  - ty works through `.xin/py`; pyrefly can't parse t-strings yet.
- **Open:** ~~the exact restricted stdlib (deny list or allow list)~~ (both, D-76); the
  packaging format; which type checker.

**D-60. Result views are trees: declared nodes, assembled live** (the tree nodes, `default`
and `xin.results` are replaced by D-61's exports; the live assembly, the view names, roots, GC
and `xin snapshot link` stand, implemented in `xin-graph` `results.rs` (`Live`, `assemble`) and the
CLI's `build`, `watch`, `view` and `show`; replaces D-54's forest, changes D-55 and §3.7).
D-54 linked every job at `xin-results/<job id>/<output>`, which uses the job namespace as a file
layout:
- every path carries the output level (`out`);
- a job `A` with an output `B` and a job `A/B` claim the same path, and nothing checked it;
- a big graph puts tens of thousands of links into the project, rewritten as jobs settle;
- what the user wants to look at, a handful of results, is mixed with every intermediate.

So the graph declares what a view shows, and where, and every build targets one view:
- **Tree nodes** (`"kind": "tree"`, no `drv`/`meta`) map a path in the view to a target:
  `"entries": {"figures/fig2.pdf": "plot:pdf/fig2.pdf", "qc": "results/qc"}`. A target is
  `<job id>[:<output>[/<path inside the output>]]`, `oh_…[/<path>]`, a `/nix/store/…` path, or
  another tree's id: a nested tree becomes a subdirectory, which is how trees compose. Paths are
  `/`-separated segments (`[A-Za-z0-9._+-]`, no `.`/`..`). Two entries where one path lies inside
  the other (`qc` and `qc/a`: a link can't hold entries) are an error, and so are cycles of
  trees. Tree ids share the job id namespace.
- **Trees are not jobs.** Nothing runs, nothing is hashed, and no node can take a tree as an
  input: a tree's content depends on which jobs failed, and the rest of the graph must not.
  That keeps "failable dependencies" inside this one kind.
- **The top-level `default`** names the tree `xin build` builds without targets.
- **Every build has one target tree:**
  - no targets: the `default` tree; without one, an implicit tree of the sinks (build, ingest
    and fetch nodes no other node uses) at `<job id>/<output>`. Not every node: an intermediate
    in the view would have to be on disk, so remote hits (D-50) would be downloaded or make the
    view partial. A collision there is an error that says to declare a tree;
  - one target that is a tree: that tree;
  - anything else (job ids, several trees, a mix): an implicit tree with a tree target at its
    id and a job's outputs at `<job id>/<output>`.
- **Roots:** a build evaluates the jobs the target tree reaches and what they need, nothing
  else. A declared node that no entry reaches isn't built, so a tool catalog costs nothing.
- **Where:** the default tree (also the implicit one) is `xin-results/`; a tree target
  `results/qc` is `xin-results-results-qc/` (its id with `/` → `-`); an implicit tree of
  targets is `xin-results-adhoc/`. Tree ids whose names collide, or that end in `-live` or
  `-partial`, or that are `adhoc`, are parse errors.
- **Live:** an evaluation starts an empty `<view>-live/` and links each entry as soon as its job
  settles successfully (in `xin watch`, entries of jobs carried over from the previous version
  at once). Links into the store are relative (outputs of attached stores through the project
  store's glue stubs, D-10); Nix paths are absolute. An entry whose job failed, was skipped or
  blocked, whose output is only on a remote, or whose path doesn't exist in the output, is left
  out.
- **At the end** the live directory is renamed:
  - to `<view>/` when every entry is there, replacing the previous one atomically
    (`renameat2(RENAME_EXCHANGE)`, then the old tree's links are removed); a `<view>-partial/`
    is removed;
  - else to `<view>-partial/`, replacing an older partial one; `<view>/` keeps the last complete
    tree. The snapshot's result records the view and its missing entries.
  - A superseded version (`xin watch`) leaves it to the next version's `<view>-live/`; an
    interrupted build leaves `<view>-live/` until the next build of that view.
- **GC:** every `xin-results*` directory in the project root is a root (D-41).
- **`xin job log`/`xin job accessed <job id>`** look the job up in HEAD's snapshot, not in a view.
- **`xin snapshot link <snapshot>`** (D-55) lays a snapshot out by its own graph and targets, like the
  build did; `--jobs` gives D-55's per-job layout, for browsing every job by id.
- **Python (D-59):** `xin.results(id, entries)` declares a tree and returns it; `Results.add`,
  `add_jobs` (the `<job id>/<output>` layout for a selection) and `rename` (move an entry or a
  prefix) assemble it, and the collision check happens there, with the stack of each entry
  (the parser checks again, for hand-written graphs). `node.out("pdf") / "fig2.pdf"` is a path
  inside an output; it is only valid in a tree. `xin.default(tree)` must be called at most
  once (twice is an error with both stacks); without it the default is a tree of the sinks
  (build, ingest and fetch nodes nothing else uses), in the `<job id>/<output>` layout.
  ```python
  qc = xin.results("/results/qc").add_jobs(xin.tree["qc/*"]).rename("qc", "fastqc")
  paper = xin.results("/results/paper", {"fig2.pdf": plot.out("pdf") / "fig2.pdf", "qc": qc})
  xin.default(paper)
  ```
- **Job ids** are no longer result paths (§3.7): they name nodes, trees name files. Q-10 is
  about job ids only.

**D-61. Exports: named lists of jobs, laid out by job id** (results may have names of their own: D-204;
implemented: `xin-graph`
`format.rs` (`exports`, `Graph::target`), the Python spike's `xin.export` and `build(export=)`;
replaces D-60's tree nodes, `default` and `xin.results`). Trying D-60 on the spike's examples, declaring a tree was
cumbersome: every result needed a path, renames and nested trees were machinery for a layout
the job ids already give, and paths inside outputs were rarely wanted. What remains useful is
choosing *which* jobs a build is for (scientific work usually has several final results) and
the live view. So, like a flake's `outputs`, a graph names **exports**: lists of jobs and the
outputs of each.
- **Format:** a top-level `"exports": {"default": {"align/s1": ["out"], "plot": ["pdf",
  "png"]}, "qc": {…}}`: export name → job id → the outputs it exports (non-empty, declared by
  the node). Any node kind can be exported; nix, fetch and ingest nodes have only `out`.
- **Layout by job id:** a job that exports only `out` is linked at `<job id>`; otherwise each
  exported output at `<job id>/<output>`. (Exporting `dev` as well moves `out` from `a` to
  `a/out`.)
- **No job id in one export may be a `prefix/` of another** (`a` and `a/b`: a link can't hold
  entries). That's the only collision rule; different exports don't interact.
- **Names** share the job id namespace (`xin build qc` names an export, so a node `qc` and an
  export `qc` are an error), are valid job ids, and can't be `adhoc` or end in `-live` or
  `-partial`; two names whose views collide (`a/b`, `a-b`) are an error.
- **Every build targets one export** (D-60's roots, live assembly and renaming stand):
  - no targets: `default`, in `xin-results/`. Without a `default` export, an implicit one of
    every node nothing depends on (all of its outputs, nix nodes included; since D-156 not
    ingests and references): a graph without exports builds everything. A prefix collision there is an error that asks for a `default`
    export;
  - one export: that export, in `xin-results-<name with / as ->/` (`default` in `xin-results/`);
  - anything else (job ids, several exports, a mix): the union in `xin-results-adhoc/`. A named
    job exports all its outputs; a job in several exports gets the union of their outputs; the
    prefix rule applies to the union.
- **Python (D-59):**
  - `xin.build(…, export=True)` exports the job's `out` to `default`; `export="qc"` to `qc`;
    `export={"out": True, "dev": True}` chooses outputs (to `default`).
  - `xin.export(name, *what)` adds to an export: a node (its `out`; a node without one is an
    error asking for outputs), a job id, a glob (`xin.tree["qc/*"]`, each match's `out`), or
    an output (`job.output["dev"]`). Globs and ids are resolved when the graph is written.
  - The same job exported twice into one list gets the union of the outputs. A prefix
    collision is an error with the stack of both exports.
  - An export can take in another (`xin.exports["qc"]`), `xin.unexport` takes out, and
    `under(export=)` says where a library's exports go (D-98).
  ```python
  plot = xin.build("plot", outputs=["pdf", "png"], …, export={"pdf": True, "png": True})
  xin.export("qc", xin.tree["qc/*"])
  ```

**D-62. `ingest` copies, `reference` points; both track files one by one** (refines D-18). D-18's two ways in become two node kinds the user picks:
- **`ingest`** (as now): the data is copied into the store, and a change is simply a new
  object: the next build copies anew and everything downstream sees the new OH.
- **`reference`** (D-18's pinned external source, opt-in): the data stays where it is and
  nothing is copied. Its first content is **pinned** (TOFU, D-23) and a later change is an
  **error** until the user unpins it: big raw data that changes is almost always a mistake
  (a re-run of the sequencer into the same folder, a half-finished copy), not an edit.
  - **Pin:** `xin.lock` entry keyed `{kind: reference, path}` (the path as written in the
    graph: relative to the project root where it is), pin `{oh}`; `used_by` as for every entry.
    The per-file stat list is machine-local and rebuildable: `cache/reference/` (as
    `cache/ingest/`, below).
  - **Check on every build:** stat every entry against the record. Unchanged: the pinned OH,
    nothing read. Stat changed: re-hash *the changed files* (below); the same OH (a `touch`, a
    copy back) quietly updates the record; another OH fails the node, naming the changed,
    added and removed files: `reference raw/run7 changed (3 files); xin lock update raw/run7
    accepts the new content`. Unpinning is that command (D-23); the next build pins again.
    While the pin is wrong, the stat list of the pinned content is kept, so each build can say
    again what differs (re-reading only those files).
  - **In the sandbox** the data is bind-mounted read-only at its object position
    (`o/<sh>/<oh>`): the project store holds a stub `o/<sh>/<oh> → <path>`, like a glue stub
    (D-10) but pointing outside every store, a manifest in `m/` as for any object, and
    `ext/<sh>/<oh>.json` (`{v, oh, path}`); a stub is a reference only while it points where
    that record says. Jobs can't tell it from an object. Because the files can still change
    underneath a running job, consumers re-check the stat list after the job exits, before
    anything is committed or claimed; a change fails the job (`input_changed` in its execution
    record: its result can't be trusted). When new content of a path is pinned, the stubs of
    its older content are removed: they would show the new data. Only a project store holds
    references (a shared store must be closure-complete, D-42).
  - **GC** never touches the data; a dead reference's stub, manifest and `ext/` record are
    deleted freely (`xin store gc` keeps the lock pin, which is the user's). **Push/serve/copy** read
    a reference's content through its stub, so the receiving store gets a real object: it is
    ingested there (D-18).
  - Moving the data: `xin lock update <job>` after editing the path is a new key anyway (the
    path is in the key), and the same content gives the same OH, so nothing rebuilds.
- **Per-file change tracking for both.** The fingerprint is no longer one hash of the whole
  tree: the stat cache (`cache/ingest/`, and `ext/` for references) keeps a stat entry and the
  `blob_` hash per file. A build re-reads only files whose stat changed (and new ones); their
  hashes plus the unchanged files' cached hashes give the new manifest and OH. For an ingest,
  the new object is staged from the old one: unchanged files are hard-linked from the
  previous object (store objects are immutable and read-only, so this is safe, unlike
  hard-linking user files, D-18), and only changed files are copied from the source.
- **Python (D-59):** `xin.ingest(id, path)` and `xin.reference(id, path)`; both are leaves with
  one output `out` and are used, exported and `.path()`-ed the same way.

**D-63. Builders: scripts in other languages, and script files.** A build's `script` runs as
`/bin/sh` (D-58). For anything else, the interpreter is a node, and the script is either text
(a t-string) or a file (a node).
- **Python (D-59):** `py = python.builder("bin/python3")` (on a node or an output) is a
  `Builder`. `py.build(id, script=…, args=…, …)` takes everything `xin.build` takes. The
  builder's node is an input and goes on `PATH` first. The language comes from the
  interpreter's name: `python*` → python, `Rscript` → R, `perl*` → perl, `sh`/`bash`/`dash`/`zsh`
  → sh; `lang=` names it when the name doesn't. `bin/R` is refused: use `bin/Rscript`.
- **Inline script (a t-string)** in the builder's language. An interpolated node becomes an
  *expression* of that language for its path, read from `/etc/xin/inputs.json` (no
  environment variables: one is at most 128 KiB, all together about 2 MiB, which a list of
  some thousand inputs exceeds). So `open({table})` works without quoting:

  | | `{x}` | `{xs}` (a list) | `{d}` (labelled) | `{d:labels}` | `{v:env}` | `{x.path("a/b")}`, `{x / "a/b"}` |
  |---|---|---|---|---|---|---|
  | python | `J["x"]["path"]` | list of paths | dict label → path | list of labels | `os.environ["p_v"]` | `(… + "/a/b")` |
  | R | `J[["x"]][["path"]]` | character vector | named character vector | `names(…)` | `Sys.getenv("p_v")` | `file.path(…, "a/b")` |
  | perl | `J->{x}{path}` | list of paths | list label, path, … | sorted labels | `$ENV{p_v}` | `(… . "/a/b")` |

  where `J` is the language's inline read of the file (python `json`, perl `JSON::PP`, both
  built in; R `jsonlite`, which the interpreter's environment must have). Other values are
  inserted as text (`{n}`, and `{name!r}` for a Python string literal). In shell, as before:
  `$in_x`; `${in_x}` where a letter, digit or `_` follows (`{x}_sorted`), which would otherwise
  name another, empty variable. Only there: the script is part of the job's identity. Braces of the language itself are doubled (`{{`), as in every t-string; inside a
  Python f-string, `f"{{{x}}}"` renders `f"{<expr>}"`.
  The job writes the code to `/tmp/xin-script.<ext>` and runs `<interpreter>
  /tmp/xin-script.<ext> <args>`, so error messages name a real file, and stdin stays free.
- **Script file (a node, usually `xin.ingest("scripts/qc.py")`)**: run as `<interpreter>
  <file> <args>`; with `xin.build`, `/bin/sh -e -o pipefail <file> <args>`. **Nothing is
  substituted in a file**: it stays valid in its own language, so it can be run, linted and
  tested outside xin. It gets its inputs as arguments (`args=`) or from
  `/etc/xin/inputs.json` (`inputs=`). Shebang lines don't apply (there is no `/usr/bin/env`).
- **A base per builder:** `python.builder("bin/python3", base=b)`: its jobs get `b` unless they
  give `base=`. `xin.with_base(b)` is the builder for shell scripts (`/bin/sh` of the base),
  and its `.builder(node, "bin/python3")` makes interpreter builders with the same base. A
  library binds its base this way once, and its calls stay type-checked (D-16). A builder
  also has the rest of the module (`sh.ingest`, `sh.nix`, `sh.tree`, `sh.under`, …, as static
  methods in the stubs), so a library can work with its builder alone.
- **`args=`**: a t-string in shell syntax (`t"{reads} report.txt"`), appended to the command.
  For inline scripts and files, with `builder.build` and `xin.build`.
- Generated code is ordinary `script` text in the graph (D-2, D-58): the graph format and the
  executor don't change, and the recipe shows exactly what runs.

**D-64. Named flakes: a library pins its own, the project can unify them** (Python API; the
graph format doesn't change). Libraries own their base and tools (D-16): what a library's
scripts need is in its base by construction. Two bases share their packages only if they
come from the same nixpkgs revision, though. A `buildEnv` is cheap; another revision means
other packages throughout. So what the caller controls is the revision, not the base. This is
the Nix flakes model (`inputs.nixpkgs.follows`), and it works for every `nix` node, not only
bases.
- **`xin.flake(name, url)`** declares a named flake with the declarer's pin. Use it as
  `xin.nix(…, flake=NIXPKGS)`. A library that pins this way works, and is reproducible, on its
  own.
- **`xin.follow(name, url)`** (the project): every flake of that name uses `url`. Names are
  global, so one call unifies all libraries. A library that must not follow uses another name.
  The flake is resolved when the graph is written (and for a `read`), so `follow` also applies
  to nodes declared before it.
- **Different pins under one name**, without a `follow`: each keeps its own. A warning lists
  them and where they were declared, so the duplication is visible and one line removes it.
- **Errors:** two `follow`s of one name with different urls; a `follow` of a name that no
  flake has; a `follow` that would change a node already read (rule 3).
- The lock key (D-35) has the resolved url. A `follow` changes it, so the next evaluation pins
  again (TOFU, D-23).
- Following trades a library's tested revision for sharing: a library may break on the
  project's revision. Only the project can make that choice, and it does so explicitly.
- **A flake is a pin, not a node** (added 2026-12-15). Its name is that global key, not a
  job id: one word, no `/`, not under `xin.under`'s prefix (else a library's `under("qc")`
  would stop it from following). The error says so and how to place its jobs
  (`pkg(id=)`, `with_(under=)`). What the flake gives as jobs: its packages (`pkg`, `pkg()`
  for the default one, D-89) and its source tree, `flake.source_node(id="/flakes/<name>")`
  (`xin.nix(id, flake=, expr="_: f.outPath")`), which can be exported or used as an input.
  `flake.export()` is an error that points to these.

**D-65. A library may take the caller's base: `xin.CALLER` and `under(base=)`** (Python API;
refines D-16; replaced by D-203: `xin.CALLER` is gone, `under(base=)` and `under(store=)` win over the job's own).
Some libraries don't care which base they get, as long as it has `/bin/sh`.
Their tools come through `path=` from a flake the project can follow (D-64), so this costs
no extra packages. Such a library declares it once: `sh = xin.with_base(xin.CALLER)`. Its
functions stay plain functions. The caller provides the base where it uses the library:
`with xin.under("qc", base=b): qc.run(…)`.
- **A job's base, in order:** its own `base=`; its builder's base; for a `CALLER` builder, the
  innermost enclosing `under(base=)` when the job is declared; `tree[…].set(base=)`; else an
  error. For a `CALLER` job, the error says that the library takes the caller's base.
- **Only `CALLER` builders take it.** A plain `xin.build` without a base stays an error, even
  inside `under(base=)`, and a library that bound its own base keeps it. So a library
  can't get the caller's base by accident (forgetting to choose one); only by declaring it.
  This is the difference from the rejected graph-wide default.
- Builders made from a `CALLER` builder (`sh.builder(python, "bin/python3")`) are `CALLER`
  builders too. A single job can take it as well: `xin.build(…, base=xin.CALLER)` (or a
  builder's `.build(…, base=xin.CALLER)`).
- Every job's resolved base is in its recipe, as before (D-16): the graph doesn't change.
- **`under(store=)`** (D-69): where the builds declared inside put their outputs, as a
  default. In order: `tree[…].set(store=)`; the build's own `store=`; the innermost
  `under(store=)`; the default store; the project store. No opt-in as for `base`: a store is
  placement, not part of a recipe, so it can't change a result.
- **The prefix is optional:** `with xin.under(store=lab):` keeps the ids. The prefix names
  (ids that don't collide, a group in views, something for `tree` globs to match); `base=`
  and `store=` are defaults for what is built inside. One context manager, not two that nest
  in confusing ways. `under()` with none of the three (or `export=`, D-98) is an error.

**D-66. A snapshot keeps the program it was made from; jj states are recorded as jj states**
(refines D-38, D-53). A snapshot recorded the graph and the project's git commit with a dirty
flag, but not the program that wrote the graph. While iterating, the tree is dirty most of the
time, so the program behind an old snapshot was usually lost.
- **`sources` in the graph** (top level, optional): the files the graph was made from, as
  paths relative to the project root (or absolute). It's not part of any recipe, so no ids
  change. The Python evaluation writes its "made from" list: the program, its `xin.use`
  modules, and the files read with `xin.read_*`. A hand-written graph needs none, because the
  graph itself is the source.
- **The snapshot stores them:** `"sources": {path: oh}`, single-file objects like the graph.
  A file missing when the snapshot is written is `null`. They are content-addressed, so an
  unchanged file is stored once across snapshots. GC keeps them as long as the snapshot's
  graph (every snapshot in the history).
- The files are read when the snapshot is written. In the spike, the evaluation and
  `xin build` are separate steps, so an edit in between is recorded as it is at build time.
  Once xin runs the program itself (D-59), it reads them at evaluation.
- **`xin snapshot show [snap]`** lists the sources; `xin snapshot show [snap] --source <path>` prints one, and
  `--graph` prints the graph. `xin snapshot link <snap> [dir]` links a snapshot's results (D-55;
  formerly `xin link`). A copy of the whole run, to rebuild or branch off from, is `xin snapshot clone`
  (planned; it replaces the short-lived `xin view sources`).
- **No sources outside the project:** the program runs in bwrap with only the project,
  `/nix/store` and xin's own Python visible (D-59), so it can't read anything else. Data from
  elsewhere comes in as nodes (`xin.reference`, `xin.ingest`), which the graph pins. Code
  too: `xin.use("../kit")` is refused, since a snapshot keeps only the project's sources and
  `xin snapshot clone` restores only those (D-68). A symlink in the project to the code
  (`kit -> ../kit`) works: it's served through the link, recorded as `kit/…` in `sources`, and
  a clone gets a copy of the snapshot's version. Not an ingest of `../kit`: it is never built
  (nothing depends on it), and a clone leaves an outside ingest where it was. A library with
  a repository of its own: a pinned `xin.fetch(git=…, rev=…)` node.
- **jj:** in a jj repository (colocated with git, too), `project_vcs` is
  `{"jj": {"change", "commit", "op"}}`, not git's `{git, dirty}`. In a colocated repo, git's
  `HEAD` is the parent of the working-copy commit and "dirty" is nearly always true, so git
  says little there. xin runs `jj` like any jj command does: jj first snapshots the working
  copy, so `commit` holds exactly the files of that moment and there is no "dirty". `op` is
  the operation after that snapshot (`jj --at-op <op>`, `jj op restore`). This snapshot is
  the one side effect: a new operation, only if the working copy changed since the last jj
  command, as `jj st` would do. If `jj` is missing or fails, xin records git as before.

**D-67. The program reads data only through nodes, and every read is awaited** (refines D-59,
D-66). D-59 let the program read project files directly (`xin.read_tsv("samples.tsv")`,
`xin.ls("data")`), so the graph depended on files that were neither nodes nor pinned. They
had to be tracked separately (the "made from" list), watched separately, and kept separately
in snapshots, and a materialized snapshot lacked them.
- **Data the graph's shape depends on is a node:** `sheet = xin.ingest("samples.tsv")`, then
  `await xin.read_tsv(sheet)`. Likewise `read`, `read_text`, `read_csv`, `read_json`,
  `read_toml` and `ls`, each taking a node or output and an optional path inside it. A
  directory listing comes from a node too (`await xin.ls(xin.reference("data/run7"))`), so a
  changed directory has to be repinned (or re-ingested), like any changed input.
- **Always awaited,** whatever the node's kind. Otherwise a caller would have to know whether
  a node needs a build, and a library that gets a `Node` can't know that. Reads that are
  pending together are answered in one round, and a read that needs no build waits for
  nothing. Functions that read are `async def`; that also marks where the graph's shape
  depends on data. (A top-level `await` in `main.py` would be nicer, but ty and pyright reject
  it: `async def main()`.)
- **The program may only open Python files in the project.** Opening any other project file,
  or listing a project directory, is an error that names the node to use instead. That makes
  the snapshot's sources (D-66) exactly the code: `main.py` and what `xin.use` loaded. (In
  the spike, an audit hook enforces this inside bwrap. It's a guard against mistakes, not a
  security boundary: the program is the user's own code.)
- **Reads of `ingest` and `reference` nodes need no build:** their content is the file at
  their path now, which is what the build then ingests (or checks against the pin; a changed
  reference still fails there). The evaluator answers them directly, without an IFD round.
  Only reads of `fetch`, `nix` and build outputs wait for a round.
- A snapshot is then fully described by its code, graph and lock, plus the store objects of
  its ingested nodes: enough for `xin snapshot clone` (planned) to recreate the run directory.

**D-68. `xin snapshot clone`: another working directory over the same project store** (refines D-38,
D-41, D-55, D-66). `xin snapshot clone <snapshot> <dir>` recreates a snapshot's run directory, to
rebuild it or branch off from it, like `git worktree`:
- **What it writes:** the snapshot's sources (copies, editable), `xin.json` (its graph) and
  `xin.lock` (the lock after that run); each ingested node's path as a symlink to that
  snapshot's ingested object; `xin-results/` linked as `xin snapshot link` would. Where such paths
  overlap, the outer link has the inner one; a directory with sources of ours in it gets the rest
  as copies, since links in a tree would make it another object. Reference nodes
  stay at their absolute paths (the lock says whether they changed since). `dir` must not
  exist. It may be inside the project: branching an analysis off and keeping both in one
  repository is a use case, so there is no default name.
- **One store, many working directories.** `<dir>/.xin/store` is a relative symlink to the
  original project store, and `<dir>/.xin/worktree` holds a random id. So a build there finds
  everything already built (same recipes, same inputs: cache hits), and the original project
  is never touched. The project root of a store opened at `<dir>/.xin/store` is `<dir>`,
  never the symlink's target.
- **History per working directory, bookmarks shared** (like git worktrees: one object store,
  a `HEAD` each). The original project keeps `refs/HEAD` and `refs/history/`; a clone has
  `refs/worktrees/<id>/HEAD`, `refs/worktrees/<id>/history/` and `refs/worktrees/<id>/root`
  (its absolute path, refreshed on every build). `Store::open` picks the worktree from
  `.xin/worktree` next to the store path it is given. A clone's history starts with the
  cloned snapshot. Bookmarks (`refs/bookmarks/`) are one namespace for all of them.
- **GC keeps what every working directory needs:** each one's HEAD, history window and
  result links (`xin-results*` in its root). A clone whose directory is gone (or holds another
  id) keeps its refs but its links can't be read; `xin store gc` reports it. A clone that is built
  again records its new place. Deleting a clone is a plain `rm -rf`: nothing in it is a store
  object. (Dropping a deleted clone's refs is for a later command.)
- **Moving:** the store link is relative, so a repository holding project and clones moves as
  one. A clone moved on its own fails to build with a message saying so; fix the link.
- A hash names a snapshot of any working directory (`xin snapshot show`, `xin snapshot clone <hash>`);
  `HEAD~n` is always our own history.
- **Roots in attached stores** (D-42) are per working directory: a clone registers as
  `roots/<store id>-<worktree id>.json`, so it doesn't overwrite the original's.
- Not refs in the clone's own `.xin/`: then GC would have to find every clone to know what
  it keeps, and a "store" would be split across directories.

**D-69. The program declares the project's stores and remotes** (the Python side of D-42,
D-43, D-50). The graph format has `stores`, `remotes` and `defaults.meta.store`; the program
writes them:
- `lab = xin.store("lab", "/data/shared/xin/lab", id="<store_id>")` declares an attached
  store, `cache = xin.remote("cache", "https://…", keys=["…"], ssh="host:/path")` a xin server.
  Both return a handle for `build(store=lab)`, which also takes the name. The lookup order is
  the order of declaration: stores first, then remotes.
- `xin.store(…, default=True)`: build nodes that don't name a store put their outputs there
  (`defaults.meta.store`). At most one default.
- Declaring the same name again with the same values returns the same handle (a library and
  the project may both declare the lab store); other values are an error naming both places.
  Stores and remotes share one namespace, as in the graph.
- `build(store="x")` with an undeclared name is an error at the end of the evaluation, with
  where it was given. A remote can't be a build's store (D-50): error.
- Placement and lookup don't change any recipe: declaring a store after a read is fine.
- IFD rounds (D-59) get the stores and remotes too, so a read can glue in or download what
  another store or a server has instead of building it.
- The project store itself (`.xin/store`) is not declared: where it lives is a matter of the
  machine, not of the analysis (it can be a symlink to a bigger disk, as a clone's is, D-68).

**D-70. One job's commands are under `xin job`** (refines §7.5, D-37, D-57). What a job did
was spread over `xin log`, `xin accessed`, `xin history <job>` and `xin failed enter`, and
nothing showed its script. Now:
- `xin job show <job> [--snap S] [--script]`: state, IH, outputs, store, base, `path`, every
  input by name with the job (and output) it comes from, env, salt, the latest run (when,
  how long, how it ended), and the script as it ran (`$in_…` names). `--script` prints only
  the script, for piping. Since 2026-12 the state line ends in `, ephemeral` for an ephemeral
  job (D-115), and an output no longer in the store (removed by D-151 or GC) is marked
  `(not in the store)`; `--json` has `ephemeral` and each output's `present`. For a job placed in
  another store (D-43) the `store` line has the store's path too (from the snapshot's graph),
  and its outputs are shown and checked there (`store_path` in `--json`).
- `xin job log`, `xin job accessed`, `xin job history <job|glob>`: what `xin log`,
  `xin accessed` and `xin history <job>` were. `xin history` (snapshots) stays top-level (until D-72).
- `xin job enter <job>`: a shell in the job's sandbox for any job with a recipe here. A
  failed one: its newest kept attempt, outputs writable (what `xin failed enter` was). A
  built one: writable copies of its outputs in a temporary directory, removed on exit, so
  nothing done there changes its result. A job that never ran here has no recipe in the
  store: build it first. Kept attempts (`failed/<ih-prefix>/<attempt>`, as `xin failed list` and a build print them, D-79) and ih prefixes work too.
- The old commands are gone, without aliases. `xin failed list` and `xin failed gc` stay:
  they are store housekeeping, not about one job.

**D-71. Big input lists: the script as a file, a clear error, `list_env=False`.** Linux limits
what a process gets on its command line and in its environment: 128 KiB per string, about
2 MB in all. A list input's `$in_<name>` is one string, about 75 bytes per path, so a list of
about 1,500 inputs failed with "spawning bwrap: Argument list too long", whatever the
script's language. The script itself was in the command line too (`sh -c <script>`, with a
builder's script in a heredoc inside it).
- **The script is a file:** for a recipe whose command is `/bin/sh -e -o pipefail -c <script>`,
  the sandbox writes the script to `/etc/xin/script` and runs `/bin/sh -e -o pipefail
  /etc/xin/script`. The recipe (and IH) is unchanged; only `$0` differs.
- **A clear error, twice:** the generator estimates each list's variable and fails at the
  `build(…)` line; the sandbox checks the exact sizes before it starts the job and fails it
  naming the input and the limit. Both say what to do: `list_env=False`.
- **`list_env=False`** (graph: the build's `drv.list_env`, recipe: `list_env: false`, written
  only when false, so existing IHs stay): lists and dicts of inputs get no `$in_<name>` and
  `$in_<name>_labels`; the script reads them from `$XIN_INPUTS` (`/etc/xin/inputs.json`), as
  python, R and perl scripts do anyway. Single inputs keep their variable: one path can't
  get big, and builders and `path=` use it. In a shell script, `{bams}` for a list with
  `list_env=False` is an error.
- Not a directory of symlinks per list: its order would be the directory's sort order,
  not the list's.
- **bwrap's own limit is lower:** it refuses more than 9,000 arguments (`MAX_ARGS`), from the
  command line and from `--args` alike, and every object in a job's input closure is one
  `--ro-bind` (three arguments). So a job can mount about 2,950 objects; passing the
  arguments through a file (`--args`) doesn't help, and the 2 MB command-line limit is never
  reached first. xin checks the count before starting and says so. Raising it is open (Q-n
  below).

**D-72. The snapshot commands are under `xin snapshot`** (refines §4.7, D-38, D-55, D-68,
like D-70 for jobs). Six top-level commands were about snapshots; now they are
`xin snapshot <cmd>` (or `xin snap <cmd>`, a visible alias, matching the `--snap` flags of
`xin job`), with the same arguments as before:
- `xin snapshot list [-n N]`: what `xin history` was (the dated table, newest last). A job's
  history stays `xin job history <job|glob>` (D-70).
- `xin snapshot show [snap] [--source P | --graph]`, `xin snapshot diff <a> [b]`,
  `xin snapshot link <snap> [dir] [--jobs]`, `xin snapshot clone <snap> <dir>` and
  `xin snapshot bookmark [name [snap]] [-d | -f]`: what `xin show`, `diff`, `link`, `clone`
  and `bookmark` were.
- **`xin snapshot diff`'s header says which snapshots these are**, not just their hashes: per
  side, when it was built (its first appearance in any working directory's history, D-68; and
  the latest, if it was recorded more than once), `HEAD`, the `HEAD~n` it was given as, and
  its bookmarks with when each was set:
  ```
  --- 5459e336 built 2026-12-10 06:56:58 UTC  HEAD~1, first (set 2026-12-10 07:02:11 UTC)
  +++ 1245d0b1 built 2026-12-10 06:58:40 UTC  HEAD
  ```
- The old commands are gone, without aliases (as in D-70). `xin gc` stayed top-level: it is
  store housekeeping, even though it decides which snapshots to keep (moved under `xin store`
  by D-104).
- The CLI module is `xin-cli/src/snapshot.rs` (was `history.rs`).

**D-73. `xin attach` is `xin store attach`** (refines D-42). It repairs the project's links
into its stores after it or one of them moved: Nix GC roots, glue stubs, the project's roots
in the stores. That is store housekeeping, next to `xin store roots` and `unroot`. Same
behaviour; the old name is gone, without an alias. (Long ago `xin store attach <name> <path>`
declared a store; the graph's `stores` replaced that, D-44.)

**D-74. The graph program is `xinfile.py`; `xin init` sets a project up** (refines D-36, D-59;
the spike `spikes/python-graph/` becomes the crate `xin-py`: its library moves there, its
error cases become `xin-cli/tests/programs/`, its examples `examples/05-py-*` to `09-py-*`).
- **The name is `xinfile.py`**, in the project root. One fixed name, like a Snakefile, with
  `.py` so that editors and checkers treat it as Python. Rejected:
  - `default.xin.py`: `default` is already the default export (D-61), and `*.xin.py` suggests
    several entry files per root, but a root has one `xin.json`, one `xin.lock` and one
    store;
  - `xin.py`: it shadows the `xin` package (`python xin.py` imports itself, and a checker that
    puts the root first resolves `import xin` to it);
  - `main.py` (the spike's): too generic to mark a xin project.
- **`xin build` and `xin watch`** take `xinfile.py` if it is there, else `xin.json`; `-f` names
  either (`.py`: a program). The project root is the file's directory (D-36); nothing is
  searched upwards (for now). A program's graph is written to `<root>/xin.json`, with its
  `sources` (D-66), and only when it changed, so `xin watch` doesn't wake itself.
  `xin watch` re-runs the program when one of the files it was made from, or the source of an
  ingest or reference node, changed (since D-206: a source the program depended on).
- **`xin eval [-f xinfile.py]`** runs the program and writes `xin.json` without building it
  (what the program reads is still built). For checking a program, and for the tests
  (`xin-cli/tests/program.rs`: every mistake in `tests/programs/` and its message).
- **IFD rounds** (D-59's `await xin.read`) are, for now, a child `xin build -f .xin/ifd.json
  xin-ifd` (under `xin build` and `xin watch` evaluated in xin's own process since D-126), as in the spike, in the same cgroup scope (job cgroups are named by nonce). Its
  view is `xin-results-xin-ifd/`. Under `xin watch` its jobs don't count against the
  parent's budget. Moving reads into the evaluator's waves stays open (D-59).
- **The interpreter and the library.** `xin-py` links the Python 3.14 named by `PYO3_PYTHON`
  at build time (the dev shell sets it) and bakes in its prefix. The `xin` package (`py/xin/`) is
  embedded in the binary, compiled at build time, with its source (for tracebacks and stubs).
  The program's child is `xin` itself (a hidden subcommand) in bwrap, as in the spike.
- **Stubs:** `.xin/py/xin/__init__.pyi`, rewritten when the library's hash in its first line
  differs, by `xin init` and by every evaluation.
- **`xin init [dir]`** sets up a project and is safe to run again, e.g. in a fresh clone:
  1. writes an example `xinfile.py` if there is none (never overwritten);
  2. creates or updates `pyproject.toml`, keeping its formatting (`toml_edit`): `.xin/py` is
     added to ty's `extra-paths` and pyright's `extraPaths`, both get Python 3.14, and ruff
     gets `ISC001`, `ISC002`, `B023` (`extend-select`) and, for `xinfile.py` only, the target
     `py314` and the ignores `E402` and `E501`. Another Python version, or a
     `requires-python` that excludes 3.14, is replaced or kept with a warning, not refused:
     the graph program needs 3.14;
  3. adds `xin-results*` and `xin.json` (generated) to `.gitignore`; `xin.lock` is committed
     (D-23);
  4. writes `.xin/.gitignore` and the stubs. The store is still created by the first build.
- **The example** builds as written and shows a fetch (pinned in `xin.lock`), Nix tools, a
  raw t-string shell script, a Python builder, data IFD, `under` with a glob mutation, and
  exports; an ingest is shown commented out. Its nixpkgs is xin's own pin (a test keeps them
  in step), so it is a cache hit.

**D-75. The program's sandbox holds the interpreter and nothing else; code comes over the
pipe** (refines D-59, D-67, D-74). D-74's child saw the whole project read-only, and with it
the project store, and all of `/nix/store`. The audit hook that enforces D-67 skipped `.xin/`
and `xin-results*` (for the import machinery), so `open(".xin/store/o/…")` read a store
object without an await, and without it being recorded. And `xin.use(node)` imported from the
output's path, which failed for an output in an attached store outside the project. So:
- **Code comes from the parent**, as data does (D-67): the program itself, the files and
  packages of `xin.use("lib/qc.py")` and the outputs of `xin.use(node)`. The child asks for a
  path (`code`), and the parent answers with the source: a file, or every `.py` file of a
  package directory, by relative path. The child loads modules from memory (lint, compile,
  and the source into `linecache` for tracebacks). A project path must lie inside the
  project. Whether a file exists (the hint for an `import` without `xin.use`) is a request
  too.
- **What the graph was made from** (`sources`, D-66, and `xin watch`'s files) is what the
  parent served from the project, not what the audit hook saw opened.
- **The sandbox** holds the `xin` binary, the runtime closure of the interpreter
  (`nix-store -qR` of its prefix, 23 store paths for 3.14.2, cached in `.xin/py-closure` under
  the prefix's name) plus the Nix store paths of the libraries the parent has mapped, `/proc`,
  `/dev`, and an empty directory at the project's path as the working directory. If
  `nix-store` fails, all of `/nix/store` is bound, with a warning. No project files, no
  stores.
- **The audit hook** stays for its messages only: opening or listing anything under the
  project's path is an error that names the node to declare (D-67), raised as a
  `PermissionError`, so that stdlib code that tolerates `OSError` (`linecache`) still does.
  Without the hook, the same calls would fail as missing files.
- **Later:** binding the stdlib without the extension modules the restricted stdlib denies
  (`_ssl`, `_sqlite3`, `_socket`, …), which would enforce the deny list in the filesystem
  and decide D-59's allow-list question (done: D-76).

**D-76. The restricted stdlib: an allow list of extension modules in the filesystem, the deny
list for the rest; `random` seeded** (refines D-59, D-75; decides D-59's allow-list
question). Measured on Python 3.14.2:
- **What the filesystem can enforce:** extension modules (`lib-dynload/*.so`). The sandbox
  binds the interpreter's prefix with an empty `lib-dynload`, and into it only these:
  - `_asyncio`, `_socket`, `select`, `_posixsubprocess`: `asyncio` (D-59's `await`) doesn't
    import without them. Harmless here: the child has no network (its own namespace) and
    nothing worth executing;
  - `_json`, `_csv`, `_struct`, `binascii`, `_heapq`, `math`: the `xin` library, its readers,
    `struct` and `base64`;
  - `_sha2`, `_blake2`, `_md5`, `_sha1`, `_sha3`, `_hmac`: `hashlib` without openssl (it falls
    back to these);
  - `_bisect`, `unicodedata`, `array`, `cmath`, `_statistics`, `_random`: harmless, and
    plausible in a program.

  Everything else is missing, for the program and for the stdlib alike: `_ctypes` (which
  could call libc past the audit hook), `_ssl` and `_hashlib`, `_sqlite3`, `_decimal`
  (`decimal` falls back to `_pydecimal`), `_pickle`, `pyexpat`, `zlib` and the other
  compression modules, `_zoneinfo`, `_uuid`, the codecs, the terminal modules, the
  `_interpreters` family, `_multiprocessing`, `mmap`, `resource`, `syslog`, the `_test*`.
- **The libraries** come from the binaries: the dynamic dependencies (`DT_NEEDED`, resolved
  through `RUNPATH`) of the `xin` binary, its ELF interpreter, libpython and the allowed
  modules, read from their ELF headers. The sandbox binds their store paths: glibc, gcc-lib,
  zlib (for `binascii`) and the Python, about 5 instead of D-75's 23; no `nix-store` call, no
  cache. If the headers can't be read, all of `/nix/store` is bound, with a warning.
- **What it can't:** modules built into libpython (`time`, `_datetime`, `_thread`,
  `_signal`, `posix` with `fork`, `exec`, `system` and `urandom`). The import guard and the
  audit hook stay for these, and the deny list for its messages. `os.urandom` (not audited)
  is replaced with a function that raises.
- **`random` is seeded** with 0 before the program runs, so it may be imported:
  deterministic, and `statistics` works. `secrets` and `uuid` stay denied (they draw from
  `os.urandom`).
- **Binary data isn't decoded in the program.** Reads return text (D-67), and the modules
  for zip, xml or xlsx aren't there. A sample sheet in xlsx is converted by a job (e.g.
  Python with openpyxl from Nix) into a TSV that the program reads: cached, and with pinned
  tools. A `xin.read_xlsx(node)` that declares that job is possible later.

**D-77. What the program prints is marked; xin's output has colour** (refines D-59, D-74).
The program's `print` went to the terminal unmarked, between xin's build lines, and the
child's own errors and warnings (xin's, about the program) came the same way.
- **Two kinds of events from the child**, over the protocol pipe, in order with its
  requests: `print` (a line the program wrote to `sys.stdout` or `sys.stderr`, which the
  child replaces) and `message` (an error or warning from xin about the program, with its
  locations). Only what bypasses Python's streams (a crash of the interpreter) still reaches
  the terminal directly.
- **The program's lines** are printed on stderr behind a gutter, `│ `, dim on a terminal:
  marked in text, so that logs keep the difference too.
- **Colour** is for xin's own output, in one place (`xin-cli/src/style.rs`): `error:` red,
  `warning:` yellow, locations (`file:line`) cyan, a build line's state (`built` green,
  `cached` dim, `FAILED`/`BLOCKED` red, `skipped` yellow, leaves blue), `---` headers bold.
  On when the stream is a terminal; `NO_COLOR` turns it off, `CLICOLOR_FORCE` on, and
  `--color auto|always|never` (global) decides over both. An IFD round's `xin build` gets the
  parent's decision. Text never changes with colour, only its escapes.

**D-78. An IFD round shows what it did; commands in hints are quoted** (refines D-74, D-77).
- **`xin build -q` (`--quiet`)** shows only the jobs that did something or went wrong: built,
  downloaded, copied, evaluated by Nix, placed, failed, blocked, skipped. Cache hits, leaves
  that were already there, and the summary and view lines are left out, unless something
  failed. An IFD round's `xin build` is quiet, so an IFD round whose jobs are all cached is
  one line, its header.
- **A command in a hint** names job ids shell-quoted (`'a/b'`, a `'` inside as `'\''`), so it
  can be pasted as it is, also once ids may hold characters a shell treats specially. In a
  build's `FAILED` lines, each command is in double quotes as a whole:
  `script: "xin job show 'align/s1'"`. Hints in prose keep
  their backticks: `` `xin job history 'align/s1'` ``.

**D-79. A failed job says where its outputs are** (refines D-34, D-78).
- **A kept attempt's directory is named short:** `failed/<name>/<attempt>/<output>`, where
  `<name>` is the shortest prefix of the IH (at least 8 hex digits) that no other job of the
  store shares (no other recipe in `d/`, no other directory in `failed/`), chosen when the IH
  first fails and kept for its later attempts. `failed/<name>/ih` holds the full IH. The
  directory is created complete (in the lease's `tmp/`, then renamed), so two processes
  failing at once agree on it. A recipe added later may share the prefix: the name stays
  what it is, and stays unique among the directories.
- **The attempt's logs are in its directory:** `stdout.log` and `stderr.log`, relative
  symlinks to the logs in `l/` (content-addressed, never collected): no copy, and removing
  the attempt removes only the links. Output names are `[A-Za-z0-9_]+`, so they can't clash
  and no name is reserved. `xin job enter` mounts only the outputs.
- **A build's `FAILED` line** names the attempt's directory on a line of its own, before the
  commands, as a path (relative to the current directory when it is inside it):
  `outputs: .xin/store/failed/a7a8fc30/1796913191-f46994aa/`.
- **Status lines and blocks go through `xin-cli/src/format.rs`:** `status(outcome, message)`
  pads the outcome to the message's column (10, at least one space), and `Block` adds lines
  under it (indented, `name: value` fields, log lines behind a gutter). On a terminal, a line
  too long for it wraps at a space with its continuation indented to where it belongs (the
  message's column, a field's value, the gutter); never between the outcome and the message;
  a word longer than a line stays whole, and a `->` ends a line rather than starting one. Piped
  output is never wrapped.
- **Where a job was declared is a trace,** outermost call first as in a Python traceback (the
  program's own call site leads, the line that declared the node ends it), a file named only
  where it changes (`xin_graph::format::trace_lines`): on one line
  `(trace: xinfile.py:110 -> :114 -> :120 -> other.py:6)` (a skipped job, messages); in a
  block or `xin job show`, a new line where the file changes:
  `trace: xinfile.py:110 -> :114 -> :120 ->` / `other.py:6`. `--json` keeps the whole stack
  (`declared`, outermost first).
- **The `FAILED` block** (`Progress::failed`, a `format::Block`): under the job id,
  indented to its column, the error, then one `name: value` line each (a value's further
  lines aligned under its first): `time-till-failure`, `trace` (where the program declared it), `stderr` (its last 10 lines behind a gutter, with
  how many there are and the command for all of them; or `(empty)`), `stdout` (how many lines
  and the command; or `(empty)`), `outputs`, `script`, `inspect`. A line without a value is
  left out; a job that never ran (no ih) has only the error. `xin job show` has the same
  `trace` (`--json`: `declared`, the whole stack as a list).
- **`xin job show`** of a failed job has a `failed` line with the same path, or says it is
  gone (`xin failed gc`), and how to enter it. Its `ran` line already says how the run ended.
- **`xin job enter`** takes a job id, that path (or the store-relative `failed/<name>/<attempt>`,
  what `xin failed list` prints), `failed/<name>` (the newest attempt), or an IH prefix.

**D-80. `xin watch` says when and why it runs the program, before it does** (refines D-53,
D-74, D-77). The program's output came before the line saying the program had changed, and an
edit that didn't change the graph (a `print`) ended in silence.
- **Before a rerun:** `--- 16:07:04 xinfile.py changed: running xinfile.py` (or `the sources
  of <ids> changed`), local time, so that scrolling back shows when each run started. The IFD
  rounds and the program's lines follow it.
- **After it:** `--- new version, snapshot <snap>` and the build, or `--- the same graph:
  nothing to do`.
- **A build ends in `--- graph done: ✔ <n> nodes in 3.2s; snapshot <snap>`**, or
  `✘ <n> nodes (<f> failed, <s> skipped) in …` when a node went wrong (the label bold, marked
  like the `--- IFD round` lines; the mark bold green or red; the result tree's line and what it
  left out follow, indented). Failed (or blocked, or differing) and skipped nodes are counted
  apart: a skip is a consequence, not a second failure. The time is the version's evaluation's;
  in `xin watch` the local time it ended follows (`in 3.2s at 16:07:09`), and the status line
  (D-107) says the same while it waits. Counts are pluralized (`1 node`, `2 nodes`). In
  `xin watch` then `watching for changes`, dim: it says what xin is doing, not what happened.
  A failed run is its error, then what happens meanwhile (D-107).
- Without a program (a graph file), a change is one line, also with the time:
  `--- 16:07:04 xin.json changed: new version, snapshot <snap>`.
- The program runs on the watcher's thread: when it is changed while a build runs, its lines
  come between that build's; they are marked (D-77).

**D-81. Paths are links on a terminal** (refines D-77, D-79). A path xin prints for a person
to open (for now: a kept attempt's directory, in a build's `FAILED` line and `xin job show`) is
an OSC 8 hyperlink, `file://<absolute path>` (no host; percent-encoded), whenever stdout has
colour (`--color`, `NO_COLOR`, D-77): the terminal opens it on a click (kitty: per
`open-actions.conf`). The text is unchanged; terminals without OSC 8 show it plain.
- **No hostname:** xin on another machine is assumed to have its project where the terminal's
  machine sees it too (a shared mount, the same path). With a hostname, kitty fetches a
  remote file over ssh instead, which fails behind a jump host and is not what is wanted for
  a mounted directory. Where the path isn't mounted, the click finds nothing.
- **`XIN_LINK_PREFIX=<from>=<to>[:<from>=<to>…]`** rewrites a link's path where the terminal's
  machine mounts it elsewhere: the longest `<from>` the path starts with (whole components)
  becomes `<to>`. Only the link changes, not the text. An entry without `=` is reported and
  ignored.
- Clickable commands (a `xin://` scheme with a restricted `xin open-link`) are possible later.

**D-82. Hung jobs: fork hosts refuse to fork with threads alive, and a provable deadlock
is killed** (refines D-20, D-32). The classic failure of a fork host: `fork()` copies only
the calling thread, so a lock that another thread held at that moment stays held in the
child, with nobody left to release it, and the child waits forever, using no CPU. Because a fork host is an
unhashed hint (D-20), xin doesn't have to fail the job when it suspects this: it can kill the
forked child and run the job cold, which means the same thing. That makes strict
prevention cheap.
- **Prevent (fork hosts): no thread but the forking one may be alive when the host forks.**
  (How, in the end: D-91's server, after one throwaway fork.) The host stub (xin's binary) calls `pthread_atfork` at startup, before libpython or the
  prelude load. Prepare handlers run in reverse order of registration, so xin's runs *last*, after
  every library's own handler (OpenBLAS, for example, shuts its thread pool down in its prepare handler,
  so `import numpy` in a prelude is fine). It counts `/proc/self/task`, briefly retrying for a
  thread that was just joined. More than one: it sets a flag the child inherits, the child exits at once
  with "fork-unsafe", the host is marked unsafe and the job runs cold. The warning names the
  threads (`/proc/self/task/*/comm`, e.g. `openblas_thread`), so the prelude can be fixed.
  This rules out the classic case, not just makes it unlikely.
- **An unsafe verdict is stored**, keyed by the host identity H(prelude, prelude deps): later
  runs don't fork from that prelude and don't pay for finding out again. A changed prelude is a
  new identity, so nothing needs clearing.
- **Detect (every build job): a deadlock that can be proven.** A process all of whose threads
  wait on a *private* futex (`FUTEX_PRIVATE_FLAG`) *without a timeout* can never run again: only
  threads sharing its memory can wake it, and all of them are waiting. `pthread_mutex` and
  `pthread_cond` waits, Rust's `std::sync` and CPython's locks are private.
  - `/proc/<pid>/task/<tid>/syscall` shows it: the syscall (`futex`), the operation word with
    the private flag (`FUTEX_WAIT`, `WAIT_BITSET`, `WAIT_REQUEUE_PI`, `LOCK_PI`, `LOCK_PI2`), and
    whether the timeout pointer is null. Not counted as stuck: a pending signal (`SigPnd`,
    `ShdPnd` in `/proc/<pid>/status`) or a POSIX timer (`/proc/<pid>/timers`), either of which
    could wake it; `futex_waitv` (its private flag is in memory); a file that can't be read.
  - **Stuck for 10 s, with no CPU time used** (`utime + stime` in `/proc/<pid>/stat`,
    unchanged), so that the thread-by-thread reads can't be a race. xin scans the
    processes of the job's cgroup once a second (a quarter of the duration, if that is
    shorter: tests use one well under a second), in the loop that enforces the timeout.
  - **Then the job is killed** (`cgroup.kill`), whether it is forked or cold, even if the stuck
    process is a child whose parent might give up on it later. It is its own failure class,
    `deadlock` in the execution record ("deadlocked: python3 (pid 7): its thread waits on a lock
    nothing can release"), like an OOM kill (D-32). The pid is the one the job sees.
  - **A forked job** that deadlocks is run cold instead, and its host is marked unsafe. If the
    cold run deadlocks too, the deadlock is the job's own and it fails.
  - **Not seen:** a wait with a timeout (a retry loop around a timed wait), a process-shared
    futex whose owner is gone, a spin lock (it uses CPU), a thread waiting in
    `pthread_join` (glibc waits on the thread id with a *shared* futex, so a process with a
    deadlocked thread and a joining main thread isn't proven stuck), and a `CLONE_VM` sibling
    process that could wake a private futex (`vfork` children; short-lived). `alarm` and
    `setitimer` aren't visible in `/proc`: such a process is killed as deadlocked before its
    alarm fires. The timeout stays the backstop for all of these.
- **Implemented:** the detection, for every build job (`xin-sandbox` `deadlock.rs`). The
  prevention, the stored verdict and the cold rerun come with the fork hosts.
- The evaluation fork server D-59 mentions isn't covered: its parent is xin's own code, single-threaded
  by construction, and it isn't planned.

**D-83. `netbuild`: user code with network, identified by its output** (resolves Q-16 in
part; refines D-17, D-23, D-30). Some fixed outputs can't be fetched declaratively: other
VCSs, and resolutions that look things up, such as `uv lock --exclude-newer <date>` turning a
package list and a date into a lock file. A netbuild is a build job that may use the network,
treated as a FOD: what identifies it is its output, not how it was made.
- **Declared like a build** (`kind: netbuild`): `base`, `script`/`argv`, `inputs`, `path`,
  `env`, `salt`, `list_env`, and the same `meta`. It has one output, `out` (no `outputs`).
  `oh` (optional) is the expected output, `oh_…`: the pin written into the graph.
- **The sandbox is a build's** (D-29, D-31): inputs read-only, no project, cgroup limits,
  capture scan of the output; plus the host's network namespace (`--share-net`), the
  host's `/etc/resolv.conf` and a CA bundle (`/etc/ssl/certs/ca-certificates.crt`,
  `SSL_CERT_FILE`) in the generated `/etc`. xin's own proxy variables (`http_proxy`,
  `https_proxy`, `all_proxy`, `no_proxy`, and their upper-case forms) are passed in: not part of
  the recipe and not in the execution record. A job's `env` can override them.
- **Two hashes.** The **recipe hash** R is a build's IH computed over the recipe, with
  `kind: netbuild` instead of `build` (so no build has the same one). It is the TOFU lock key,
  `{kind: netbuild, recipe: R}`, with the pin `{oh}`. The **IH** is
  H(`{v: 1, kind: netbuild, outputs: {out: <OH>}}`), the expected output only: a new uv
  version or a reworded script that gives the same lock file is the same netbuild, as a mirror
  is the same fetch (D-17). Two netbuilds with the same output share the IH; that is correct,
  since they have the same content.
- **Evaluation.** The expected OH is `drv.oh`, else the lock's pin.
  - Known: the IH is looked up like a build's (project store, attached stores, remotes). A hit
    is cached and touches no network.
  - A miss, or no pin yet: the job runs. Its output must be the expected OH; otherwise it
    fails with its own failure class, `mismatch`, naming the pin and `xin lock update <job>`
    (upstream changed, or the resolution isn't reproducible). The output is committed by
    then, so the message names the object (its path in the store) for comparison.
  - Unpinned (TOFU): the result is pinned under R. The date, the package list and the tools'
    OHs are all in R, so moving the date forward is a new key: a new resolution and pin. The
    date works like a version.
  - Dependents see the OH as always: a re-resolution that gives the same lock file rebuilds
    nothing downstream.
- **Records.** The recipe goes into `d/` under R (so a kept attempt can be entered), the
  identity record under the IH (as a fetch's). The claim and the execution record are under
  the IH, `kind: netbuild` in the record. A failed run without a pin records under R.
- **The pin is what makes it reproducible**, not the job. Once pinned, the result is a content
  hash like any download: rebuilding from scratch needs the network only if no store or
  remote has the object. The push selectors of §6.5 (not implemented yet) count netbuilds with the FODs.
- **Not yet:** `oh` written by `xin lock promote`; checking a netbuild by running it again;
  credentials (D-97).

**D-84. `nix` nodes over store objects: a plain expression, evaluated purely** (refines
D-35). uv2nix and similar tools read a lock file *while Nix evaluates*, so the lock (a
netbuild's output, D-83) must reach the evaluation. A flake node only takes a flake
reference. Generating a wrapper flake for each node would work, but it is a detour (a
temporary directory, and Nix's VCS handling of it), and a plain expression needs none of it.
- **Form:** `{"kind": "nix", "drv": {"expr": "<function>", "inputs": {"<name>": <ref>}}}`,
  without `flake`. `expr` is a function of an attribute set: the inputs by name and
  `system`: `{ system, nixpkgs, workspace, ... }: …`. Inputs are references (D-36): xin
  objects or Nix paths. `system` is not an input name. (With a `flake`: D-87.)
- **Evaluated in pure mode** (`nix build --pure-eval --expr`): no `NIX_PATH`, `getEnv`,
  `currentTime`, or reads outside the inputs. Pure mode also refuses plain absolute paths, even
  those in `/nix/store`, so each input is passed as a locked tree:
  `builtins.fetchTree { type = "path"; path = "<where the object is>"; narHash = "sha256-…"; }`.
  Nix checks the NAR hash and copies the input into its store as a source.
  - xin computes the NAR hash of an object itself (`xin-store`'s NAR writer, with the object's
    executable bits and symlinks). It is cached per OH, because nixpkgs as an object is a big
    tree. For a Nix path it comes from the import record.
  - nixpkgs is an input like any other: a `fetch` of a release tarball (unpack `tar`, `strip`
    1), or a `nix` node's path. Or the expression fetches it itself with a locked `fetchTree`.
- **Identity and lock:** the key is `{kind: nix, expr, inputs: {name: OH or path}, system}`
  and the pin is `{paths}`. Every input is content-addressed and evaluation is pure, so the key
  determines the result. The pin is an evaluation cache and not a guard against upstream drift.
  Paths gone from the host are rebuilt from the key, and a different answer is a `PinMismatch`.
- **Dependencies:** its inputs are edges of the graph. The node runs once they are done, and it
  fails or is skipped like a build when they fail.
- The flake form (`xin.nix(flake=…)`) stays as it is.
- **`await node.version`** (Python, either form): the version in the resolved store path's name,
  split as Nix's `builtins.parseDrvName` does (after the first `-` not followed by a letter):
  `3.13.11` for `…-python3-3.13.11`. It is a read (D-67): the node is resolved first, and the
  parent answers with the path the IFD link resolves to. Other kinds, and names without a
  version, are errors.

**D-85. `literal` nodes: files whose text is in the graph** (refines D-30). Jobs often need a
small generated file: a `pyproject.toml` built from a package list, a config, a sample sheet.
Written by a heredoc in the script, it is fragile (the terminator must stand alone after the
script is de-indented) and invisible to editors. As a node it is data like any other input.
- **Form:** `{"kind": "literal", "drv": {"files": {"<path>": "<text>"}, "executable": ["<path>"]}}`.
  The output, `out`, is a directory holding the files: a store object's own name is its hash, so
  a lone file would lose its name, and one literal can hold several files (`src/env/__init__.py`
  creates `src/env/`).
- **Paths** are relative, `/`-separated, without empty, `.` or `..` segments or NUL; nothing else
  is restricted (spaces are fine). A path can't be both a file and a directory. `executable`
  (optional) names files that get the executable bit.
- **Identity is the content (OH)**, as for an ingest: no IH, no lock. Each evaluation writes the
  files and commits them; an object already in the store is `unchanged`. Two literals with the
  same files are one object.
- **The text lives in `xin.json`**: for small files. Big data is ingested from the project.
- **Python:** `xin.literal("pyproject.toml", text)` for one file, named after the job id's last
  segment; `filename=` names it otherwise (a name that isn't a job id segment: the error says
  so). Several files: `xin.literal(id, {"pyproject.toml": text, …})`. `executable=True` (one file)
  or a list of paths. A plain `str` is written as it is. A t-string gets the treatment of a
  script: values inserted as text (with format spec and conversion), indentation stripped. A
  node in it is an error: its path in the sandbox differs per run. The call keeps the file name
  next to the text, so an editor's injection query can pick the language from the extension.
- **In a script, a literal with one file is that file:** `{pyproject}` renders as
  `$in_pyproject/pyproject.toml` (as `.path("pyproject.toml")` would), so `cp {pyproject} .`
  needs no name. Several files: the directory. The same holds wherever it is an input:
  in a list or dict, in `args=`, `inputs=` and Nix expressions, where the graph names it
  `"<job>:out/<path>"`, as an ingested file (D-181; `sole_file` in `xin-py`; the tests
  `a_one_file_literal_is_a_file_for_jobs` and `literal-is-its-file`). (At first `inputs=`, Nix and
  lists had the directory.) `{pyproject}` alone keeps its text, which names the file in the
  directory: it is the same file, and the recipes of the jobs that have one stay as they are. The store
  object doesn't change. `base=` and `path=` take the directory. Reads (D-67) do the
  same: `await xin.read_toml(pyproject)` reads the file; `xin.ls` still lists the directory.
- **Not:** promoting `script=t"…"` to a literal (the script is the recipe's command, and its
  shape drives D-53's groups), nor taking t-strings as inputs directly. (A long script is one
  since D-128; its shape still comes from the template.) `script=` accepts a
  literal like any node.
- **`script=` takes a plain `str` too, as `xin.literal` does:** used as written, nothing
  substituted and no de-indenting (inputs come in through `inputs=`). A node in an f-string is
  still an error (`Node.__format__`), so the old reason to refuse strings doesn't hold.

**D-86. Reads are asked when made, and a forgotten `await` is caught** (refines D-67). A read
(`xin.read`, `read_text`/`tsv`/`csv`/`json`/`toml`, `ls`, a nix node's `.version`) returns a
`xin.Read[T]`, not a coroutine: the request is queued when the read is made, so reads made
before the program waits share one IFD round (`a, b = x.version, y.version` then
`await a, await b`), as `asyncio.gather` already did. Rounds stay sequential: one starts when
every task waits for a read, and builds all of its jobs in parallel.
- **A read or other awaitable put into the graph is an error:** in a field (`env=`, …), a
  script's t-string, a literal's or a Nix expression's. Its text would be `<coroutine object …>`.
  `str()`, f-strings and `bool()` of a `Read` raise too.
- **A read never awaited is a warning when the program ends**, naming the line it was asked at.
  Python's own "coroutine … was never awaited" (the program's `async def`s) is shown as xin's
  warning too, at the line the coroutine was made (origin tracking), not where it was collected.
- A `Read` isn't a coroutine: `asyncio.gather` takes it, `asyncio.create_task` doesn't.

**D-87. A flake node's expression may take inputs** (refines D-35, D-84). Flake libraries take
sources as arguments: nixR's `R_by_date` builds packages it doesn't have from a `src`. Those
sources should be xin's own, fetched and pinned on first use (D-23), not Nix fetchers that want
a hash up front. A plain expression (D-84) would have to rebuild the flake's inputs from its
`flake.lock` by hand (flake-compat), and nixR's are 19 period nixpkgs.
- **Form:** `{"kind": "nix", "drv": {"flake": …, "expr": "pkgs: …", "inputs": {"<name>": <ref>}}}`.
  The inputs are passed as in D-84, each a locked tree
  (`builtins.fetchTree { type = "path"; path; narHash; }`), bound as `inputs` next to `f` and
  the package set: `pkgs: f.R_by_date { additional_packages = { x = { src = inputs.x; }; }; }`.
  Not with `attr`: there is no expression to give them to.
- **Lock:** the key gains `inputs: {name: OH or path}`, only when there are some (the keys of
  flake nodes without inputs don't change). A remote flake stays pinned per key; new input
  content is a new key and evaluates again. A local flake is re-checked as before.
- **Dependencies:** the inputs are graph edges, as in D-84.
- Evaluation stays as for any flake node (`builtins.getFlake` of the locked reference, not pure
  mode as a whole): the inputs are locked trees either way.

**D-88. A fetch's `url` may be a list of mirrors** (refines D-39). Some files move: CRAN keeps
a package's newest version in `src/contrib/` and moves it to `src/contrib/Archive/<name>/` at
the next release; Bioconductor has the same split. A pinned project that downloads again
later (a new store, a GC'd object) must find the file where it is now. Nix's `fetchurl` takes
`urls` for this.
- **Form:** `"url": ["<first>", "<mirror>", …]`, non-empty; a single string as before.
  Python: `xin.fetch(id, url=[…])`.
- **Tried in order:** the first that downloads is used. A download whose content differs
  from the pin is a mismatch, as for one URL: a mirror with other content is an error, not
  skipped. When none downloads, the error lists every URL's failure. With mirrors, the
  error names the URL and says to remove it from the list if the others still serve the
  pinned content, not to re-pin (which would pin the wrong content).
- **Identity and lock:** the identity is the content (D-17), as before. The lock key is the
  first URL only: adding or reordering mirrors keeps the pin.

**D-89. A flake is a package set: `pkg`, `expr`, and configured sets with `with_`** (refines
D-64, D-87). Every tool used to repeat `flake=nixpkgs`. Unfree packages, nixpkgs config and
overlays had no place to go: a flake's `legacyPackages` is nixpkgs evaluated with the default
config.
- **Form:** `nixpkgs.pkg("python3")` is `xin.nix("/nixpkgs/python3", flake=nixpkgs,
  attr="python3")`, and `nixpkgs.expr(id, expr, inputs=)` is `xin.nix(id, flake=nixpkgs,
  expr=, inputs=)`: the same node and the same lock key. A default id is
  `/<flake name>/<attr path>`, without any `^outputs`; `id=` overrides it. `xin.nix` stays,
  for flakes and expressions that need none of this.
- **The default package** (added 2026-12-15): `flake.pkg()` without an attr is the flake's
  default package (`xin.nix(id, flake=)` without `attr`), at `/<flake name>`. Before, the only
  way was `pkg("packages.x86_64-linux.default")`: the system written into the program, and
  the result one folder too deep (`caveman/packages.x86_64-linux.default`). A configured set's
  `pkg()` is an error: config and overlays apply to the package set, not to the flake's
  `packages`.
- **Configured sets:** `flake.with_(under=, config=, allow_unfree=, overlays=, inputs=)`
  returns a `xin.Packages` with the same `pkg`, `expr` and `with_`. Each `with_` adds to the
  set's settings: config keys are laid over, overlays appended, inputs merged (the same name
  for another node is an error). The original set is unchanged.
  - `under`: the prefix of default ids, with the rules of `xin.under` (absolute with a
    leading `/`, otherwise relative to the `xin.under` where the package is declared). It is
    not called `name`, because the flake's name is what `xin.follow` matches; `follow` still
    applies to every configured set.
  - `allow_unfree=True` is `config={"allowUnfree": True}`.
  - Overlays are Nix code (a str, or a t-string whose values become Nix values). Sources
    reach them as `inputs.<name>`, through D-87's inputs.
- **Lowering (Python only, no graph format change):** a configured set's nodes are
  `expr` nodes. The set is built from the flake's own set (`xin_base`), and the user's
  function is applied to the result:
  - with config: `import xin_base.path { system; config = xin_base.config // cfg;
    overlays = xin_base.overlays ++ ovs; }`. This needs a nixpkgs package set (nixpkgs, a
    fork, or a flake that re-exports `import nixpkgs { … }`), and keeps that flake's own
    config and overlays;
  - overlays only: `appendOverlays` (nixpkgs), `extend` (`lib.makeExtensible`) or
    `overrideScope` (`lib.makeScope`), with no second import;
  - otherwise a Nix `throw` names the flake and what its set lacks. Python can't see into
    the flake, so this is checked when Nix evaluates the node.
  Config and overlays are part of the expression, and so of the node's identity and lock
  key: changing them evaluates again. A configured nixpkgs is imported a second time, which
  costs a few seconds of evaluation for each such node.
- **Hint:** when nixpkgs refuses a package (unfree, insecure, broken), Nix's advice
  (`NIXPKGS_ALLOW_UNFREE`, `~/.config/nixpkgs`) doesn't reach a xin node. xin adds a line
  that names the `with_` call to use instead.
- `xin.nix(flake=<a Packages>)` is an error that points to the set's own `pkg` and `expr`.

**D-90. Any node can be exported where it is declared** (refines D-61). `export=` was on
`build` and `netbuild` only, so a tool (`nix`), a download or a literal needed a separate
`xin.export` call naming the node again.
- **`export=`** on `nix`, `fetch`, `ingest`, `reference`, `literal`, and a package set's
  `pkg` and `expr`: `True` (the `default` export) or an export's name. Builds keep their
  third form, a dict of outputs.
- **`node.export(export=True)`** and `node.out("pdf").export(…)` add to an export later.
  Each returns its receiver, so a call can be chained:
  `samtools = nixpkgs.pkg("samtools").export("tools")`. Nodes from helpers (`UV2Nix(…).env`)
  are exported this way too.
- **One type, `xin.Export`**, for every `export=` and `.export()` (refined 2026-12-15: the
  method took only a name, so `.export(True)` and `.export(flag)` failed): `True` (`out` to
  `default`), `False` (nowhere), an export's name, or a dict of outputs to `default` (on a node
  only: an `Output` is one output).
- Anything else is an error naming the node; an export's name must be a non-empty str.

**D-91. Fork hosts: a prelude, a runner with a fork point, and a host per identity**
(implements D-20; refines D-32, D-63, D-82). Many jobs of a group start the same way:
importing pandas, or loading a genome index. A fork host does that once and forks a child
for each job.
- **In the program:** `fast = py.prelude("align/prelude", script)` is a builder (D-63) whose
  jobs run `script` first and then their own. The id names the host (below), in the job-id tree. `script` is a t-string or a file node (`xin.ingest(…)`),
  as in `build(script=…)`, and the job's script may be either, too. Interpolations in a prelude
  work as in a body: `{index}` declares an input (data in the prelude is the point:
  `genome = load_index({index})`), `{v:env}` an environment variable. `.prelude()` on a
  builder that has one appends: the parts run in order. For now only Python has a runner;
  `prelude` on other builders is an error.
- **The recipe is the cold run** (D-20: the meaning is "prelude, then body"). The rendered
  script writes the prelude and the body to `/tmp/xin-prelude.py` and `/tmp/xin-script.py` (or
  names their file inputs) and executes xin's **runner**:
  ```python
  run(prelude, argv=[prelude])  # in __main__'s globals
  fork_point()
  run(body, argv=[body, *args])  # the same globals
  ```
  Cold, `fork_point()` returns at once. In a host it serves: it returns only in a forked
  child, set up for its job. So a forked run executes the same code as a cold one, and file
  names and line numbers in tracebacks are real. The runner is part of the hashed script
  (a new runner version rebuilds these jobs, like a sandbox profile); the server code it loads
  in a host is not.
- **The graph says which part is which**, in an unhashed hint: `meta.fork` names the language,
  the interpreter input, the prelude parts and the body (each text, or an input), `args`, and
  which inputs and environment variables are the prelude's. xin renders the script from
  `meta.fork` with the same code the program uses (a host function, D-59), and a `meta.fork`
  whose rendering isn't byte-identical to `drv.script` is an error when the graph is read: a
  wrong hint can't change a result. A netbuild has no prelude.
- **The host identity** is the hash of a `fork-host` record in `d/` (a new recipe kind) of
  what the prelude can see, shaped like a build's recipe: `{v, kind:"fork-host", platform,
  sandbox, base, builder:{argv, env}, inputs, path, cpus}`. The script in `argv` is the job's
  without the body and its arguments (it starts the runner with the prelude parts only); the
  inputs are the prelude's (the interpreter and `path` entries among them); `env` holds the
  prelude's variables only. `cpus` is there
  because thread pools are sized when the prelude imports them (`OMP_NUM_THREADS`, …, D-32):
  a job forks only from a host started with its own allocation. Jobs made from one `prelude`
  call differ in body and body inputs only, so they share a host; nothing is named or
  declared for that.
- **A host is a job without outputs, not a graph node.** A node would always run, and its jobs
  would depend on it; a host runs only for 2 or more jobs, and they must be able to run without
  it. It produces no files, so it has no OH (D-20). But it is recorded like a job: each start is
  an attempt with an execution record in `x/<sh>/<identity>/` (start time, how long the prelude
  took, memory, outcome) and its logs, which hold the prelude's output, once, instead of in
  every job's log. `xin job log <id>` and `xin job show <id>` find a host by its id through the
  current version, like a job; one id with several hosts in one version (jobs of one prelude
  with different CPU counts) shows each, labelled by its CPU count. Each job's `meta.fork`
  names its host's id. The build output has a line per host start (`host align/prelude:
  started in 2.1 s`), and a failed prelude's error is shown there, once.
- **What the prelude must not do** (D-20, now concrete): write files, depend on the body's
  inputs or variables (it sees neither in a host, but does cold), change the cwd, start
  threads that are alive at the fork (D-82), or start processes. `xin check --cold` finds the
  violations that matter (they change an output).
- **The host** is a sandbox like a job's (D-31), for the host identity's closure, with:
  - its cwd at the depth of a job's (`/xin-<nonce>/o/_out/_host`), so relative input paths
    resolve the same;
  - the project store's `o/` (read-only) and `tmp/` (read-write: stages for outputs, `/tmp`
    and `/etc`) and `/nix/store` (read-only), bound at a private path (`/xin-<nonce>/.host/<i>`),
    from which children bind their own. A job with a path outside them (outputs placed into
    another store, D-43; an input glued from a shared store) runs cold;
  - `CAP_SYS_ADMIN` in its own user namespace (`bwrap --cap-add`, verified unprivileged),
    **permitted but not effective**, so the prelude doesn't run with it;
  - xin's **server** (Python, `fork_host.py`), which the runner loads in a host only
    (`XIN_FORK_HOST`, removed from the environment before the prelude runs). Loading it clears the
    ambient capabilities and leaves `CAP_SYS_ADMIN` permitted only; its own imports happen after
    the prelude. Everything the child needs is in Python: `os.unshare`, `os.sched_setaffinity`,
    `socket.recv_fds`, and `mount`, `pivot_root`, `capset` and `prctl` through `ctypes`. That
    replaces a native preloaded library (and D-82's "host stub (xin's binary)"), which would have
    had to load into whatever glibc the job's interpreter has. R would need its own server.
  - **The fork guard of D-82, without hooking `fork`:** after the prelude, if other threads
    are alive, the server forks once and lets that child exit at once: every library's fork
    handlers run (OpenBLAS stops its pool then, and starts it again only when used). What still
    runs after that is what matters: then, and before each fork, any thread but its own
    makes the host unsafe (a throwaway child that doesn't exit within 5 s does too).
- **A job in a host.** xin sends over the host's socket: the job's cgroup, its log files
  (descriptors), its objects, outputs and scratch, its `/etc/xin`, environment and the body.
  The host forks; the child, before any of the job's code runs:
  1. moves itself into the job's cgroup (D-32), starts a new session, dies with the host;
  2. unshares its mount and IPC namespaces;
  3. builds a root of its own as bwrap builds a cold job's: a tmpfs with `/proc`, `/dev`, its
     `/etc`, `/tmp`, base, Nix paths, objects and outputs bound from the private path at the
     paths a cold run has, read-only where bwrap's are; then `pivot_root` into it (the private
     path stays behind);
  4. sets its cwd and environment (the cold run's, computed by the same code), makes the log
     files its stdout and stderr; the descriptors the prelude opened stay open, as cold;
  5. drops all capabilities and sets `no_new_privs`;
  6. expands its body path and arguments with the base's `/bin/sh` (as the cold script's `exec`
     line would) and returns them from `fork_point()`.

  The child tells the host over a pipe whether its setup worked; if not, nothing of the job
  ran, and it runs cold. The host reaps the child and reports its status. Killing, the timeout, the deadlock watchdog,
  accounting and sealing work on the job's cgroup, as for a cold job.
- **cgroups:** the host's cgroup is a sibling of the jobs' (`job-host-<nonce>`), and the host
  keeps the cgroup namespace (bwrap's flags without `--unshare-cgroup`), so a child can move
  into its job's cgroup through the descriptor xin sends. Limits, accounting, the deadlock
  watchdog and sealing are a cold job's. Copy-on-write pages are charged to whoever touches
  them first (D-32).
- **The environment:** the shell that starts the runner adds variables of its own (`PWD`,
  `SHLVL`, bash's `_`; it differs between shells), which a forked child doesn't have. The
  runner removes them, cold and forked, so both see the same environment.
- **Differences from a cold run that are accepted:** the child shares the host's pid
  namespace (other jobs of the host are visible in `/proc`, and pids differ), its
  `/proc/self/cgroup` shows the real path, the host's server modules are imported (`json`,
  `socket`, …), and the prelude can see the private path. The test `fork_host_runs_jobs_as_cold`
  checks that a job that records its root, `/tmp`, cwd, environment, user, hostname, inputs
  and capabilities comes out byte-identical forked and cold.
- **Scheduling (D-46):** when a job with a prelude is admitted, it uses the running host of its
  identity; if there is none, one is started if another job of its host id is still to run in
  this version (queued, waiting for its inputs, or running), and the job waits for its
  prelude. The last job of a host id to run runs cold (`cold: it was the last job of its host
  to run`). "Ready together" was the first rule; it rarely holds, because jobs' inputs finish
  one by one. A host is started for jobs that then turn out cached at most once per identity,
  and costs about what one cold run of its job does. The host's cgroup gets the first job's
  CPUs; its memory limit is the largest one its host id's jobs declare (none if one declares
  none). Its resident memory (measured once the prelude has run) counts against the budget
  while it lives, without CPUs; its children are charged their incremental memory. Estimates
  (H-3) learn from cold runs only: a forked run's record says `forked`, and is skipped.
- **Lifetime:** a host lives as long as the evaluation (the xin process). `xin watch` keeps it
  across versions while its identity is unchanged. A host without running jobs is kept as
  long as a job of its host id is still to run in the current version (queued, or waiting for
  its inputs, which may take hours upstream); once none is, it is stopped after an hour
  (mostly `xin watch` waiting for the next edit). Earlier only when a job doesn't fit and no
  queued job needs it: memory is the only reason to stop a host that may still be used. There is no daemon shared
  between xin runs. A host that becomes unusable (its prelude failed, threads, deadlock) is
  stopped once its jobs are done, and no other host of that identity is started in that
  evaluation; one found unsafe because of threads isn't started again later either (its
  record says `unsafe`; a deadlock in a forked job says `poisoned`, which isn't held
  against the prelude).
- **Everything that goes wrong runs cold**, with a warning once per host (the job's record says
  `cold: <why>`): the host doesn't start,
  the prelude raises (its error is the host's, in its log and its line; the jobs then run cold
  and show it again as their own), the fork guard finds threads (D-82; the verdict is stored per identity), a child
  deadlocks (D-82), the host dies (its running children are killed and rerun cold), `meta.fork`
  Traced jobs (D-57) run cold for now.
- **A job's execution record** gets `"fork": {"host": <identity>, "outcome": "forked" | "cold:
  <reason>"}`.
- **`xin check --cold <job>`** rebuilds a job without a host (its record says `cold: checked
  cold (xin check --cold)`) and claims its outputs as any rebuild does (§3.5): the same, or a
  conflict (D-4), which blocks the job's dependents until it is acknowledged (D-22). It says
  how the job's latest run ran (forked, or cold and why). A prelude that writes files fails in
  the host (its cwd is read-only), so its jobs run cold; one that reads the body's inputs or
  variables differs, and this check finds it. Nothing is checked cold automatically; that
  comes with verification.

**D-92. Objects can be forgotten; an object is there only if its entry in `o/` is** (refines
D-26, §6.2). To make jobs run again, `xin store forget` removes their outputs as GC's first
phase does: the manifest, then the object (`Store::trash`). It takes the targets `xin build`
takes: exports (their jobs only, not what they need) and job-id globs (`'align/*'`,
`'qc/**'`), resolved in the latest build's graph (or `--snap`), and matching build jobs only
(forgetting a fetch means downloading it again: name it to do that). And what `xin job log`
takes: a job id, `job:output`, a result-view path, a hash prefix. `-n` says what would go. An
object that another object staying in the store references is kept (that closure would
break), and named; objects given together go together (dependents with their inputs). One
pass over the manifests finds the referrers. The
claims stay: the next build finds the outputs absent, runs the job, and its claim is the same
(or a conflict, if it isn't reproducible). Objects were deleted by hand before there was a
command for it, leaving their manifests: `has_object` now also needs the entry in `o/` (not
followed: a reference's or glue stub's link counts). A commit of an object whose manifest is
there but whose entry isn't puts the object back (step 5 places it; step 6 keeps the
manifest), so such a store repairs itself on the next build.

**D-93. Reproducibility checks: `xin check [targets…]`** (implements D-4's "`xin check`
rebuilds on purpose to compare"; generalizes D-91's `xin check --cold`; implemented:
`xin-cli/src/check.rs`, `Check` in `xin-graph/src/eval/check.rs`). A check reruns jobs whose result
exists, skipping the lookup, and claims their outputs as any rebuild does (§3.5): the same, or
a conflict (D-22). `xin verify` stays the name for rehashing objects (§6.2): "are the bytes
intact?", not "does it reproduce?".
- **What is checked:** the jobs of a snapshot (HEAD, or `--snap`): the targets as `xin build`
  takes them (exports, job ids, globs), but not the jobs they need unless `--deps` (D-165), or
  without targets every job that build evaluated. Which kinds: `--include`/`--exclude` with `builds`, `placed`,
  `netbuilds`, `fetches` (repeatable or comma-separated). The default is builds and placed
  builds; netbuilds and fetches only on request, as their result is what the network gave, and
  so a difference there says more about a source than about the project. `ingests` and
  `references` too, on request: their data is read again (D-144). `literal` and `nix` nodes have
  nothing to check (a Nix rebuild check is for later).
  - *Placed jobs* (`meta.store`, D-43) are compared with their claim in the store they are
    placed in; a rerun claims there, so a difference is a conflict in that store. Their
    execution records are the project store's, as for any placed build.
  - *Netbuilds* run again with their pin as the expected output (D-83); *fetches* are
    downloaded again and checked against their pin (sha256, commit). Other content is not a
    conflict: no claim is made for it, and the pin stays what the project builds with. The run's
    execution record says `status: "mismatch"` with `detail: {expected, got}` (a fetch's are
    hashes, a netbuild's OHs; a netbuild's other output stays in the store for `xin job
    diff --conflict` until collected, a fetch's isn't kept). That record is the evidence: the job
    *differs*, and the user decides whether to take the new content (`xin lock update`). A git
    fetch whose commit checks out to another tree does conflict (same commit, other content).
  - Jobs are left out by name on the command line only (`--skip <glob>`, repeatable), never in
    the job's definition: what goes unchecked is the checker's decision, written into the
    session record (`kinds`, `skip`), not a property a job can give itself.
- **It runs the snapshot's graph**, evaluated as a build would be (the scheduler, `-j`,
  `--memory`, fork hosts, downloads), with a copy of that build's lock. A job to check runs if
  its IH is the snapshot's. Nothing new is built: a job whose recipe changed (an ingested file
  changed since) is skipped, and so is anything without a claim. Forgotten inputs (`gc`,
  `forget`) are built again, which compares them too.
- **The evidence is the execution records** (§4.6), no new format: a result is *reproduced*
  when two or more successful runs gave its outputs, *unchecked* with one, *differs* with a
  conflict, a run that gave others, or a mismatch record. A claim that came from a push or a
  remote without its records counts as unchecked. A check's records (builds' and fetches')
  carry `check`: its session.
- **Order:** the least-checked first; within that, one job per group (D-53) before the
  second of any group, each group's cheapest (by its last run's wall time) first, since a
  nondeterministic script is so for all its samples. Once a job differs, the rest of its group
  goes last. The goal is `--times n` reproductions (default 1); a job that needs more runs gets
  them in later rounds (each round runs every job once). `--per-group k` checks only k per
  group (a smoke test), `--budget 2h` (or `500ms`) starts no job after that long (the rest
  stay unchecked). An interrupted check resumes by itself next time, as the least-checked
  come first.
- **Downstream of a difference nothing is checked:** fixing the job gives everything that uses
  it new recipes, so their checks would be wasted. A job known to differ is reported, not run
  again.
- **Fork hosts:** a check runs a job as a build would (forked, if it has a prelude). `--cold`
  runs prelude jobs without a host, as before (D-91), and says how the result's run ran.
- **`--vary-cores`:** run with another CPU count than the run compared against (n > 1: n/2,
  rounded up; n = 1: 2), so a job whose result depends on its thread count shows up as a
  conflict. That is D-2's rule tested: resources are not hashed, so a resource that changes
  the result must become a hashed parameter. The idea is reprotest's (Debian's reproducible
  builds tool, which varies time, locale, uid, paths, CPU count, file order between two builds);
  the sandbox profile already fixes most of those (D-29). Varying the order inputs are listed
  in is parked (§9).
- **`--vary-cpu`:** run as on another CPU (D-209).
- **Python's hash seed is not fixed by the sandbox:** each Python process picks a random one,
  so a job whose result depends on the order of a set or dict of strings (str hashes) differs
  between runs, and a check finds it. That is what a check is for; the fix is the job's, a
  seed. xinkit's `UV2Nix` requires one (`hash_seed=`): its environment's `python` sets
  PYTHONHASHSEED, so the seed is part of the recipe.
- **A session record:** `refs/checks/<ms, 15 digits>-<session>.json` (precious; layout in
  `docs/content/reference/store-layout.md`), written when the check starts (jobs `pending`) and when it is done: its
  arguments, the snapshot, and per job the outcome (same, differs, failed, unchecked, skipped).
  A rerun that fails says nothing either way and is reported as failed. Exit status 1 if
  anything differs or failed.
- **Viewing:** one line per job as it settles (`same`, `DIFFERS`, `FAILED`, `unchecked`,
  `skipped`); `xin check report [targets]`, a table by group (reproduced, unchecked, differ, no
  result), the jobs that differ, the last session, `--json`; `xin job diff <job> --conflict` (D-166; was `xin check diff`), per other
  result the files that differ (from the manifests), and a `diff`/`diffoscope` command for the
  first one. Later: `xin job show` saying "reproduced ×n (hosts …)".
- **The only way out of a conflict is a deterministic job** (resolves Q-19; replaces D-22's
  acknowledgements and D-4's `nondeterministic` flag, neither of which was implemented). The
  user fixes the recipe (a seed, the thread count as a hashed parameter, a sorted listing), which
  gives a new IH and leaves the conflict behind. There is no command to accept a conflict, and
  tools that cannot be made deterministic are not supported. A `salt` also makes a new IH; it
  fixes nothing, and the next check of the job finds the same. What remains for a result that
  can't be made again is to stop calling it a job: copy one result out (`xin snapshot link
  --jobs`) and ingest it. The ingested tree is the same object (an ingest and a build commit
  through the same scan), so the jobs that use it keep their recipes and results; the data is
  then an input, with no claim to reproduce (`docs/api_questions.md`).

**D-94. A manifest's tree is a file of its own, always** (resolves Q-7; store format 2;
implemented: `Store::write_manifest`, `Store::tree`, `store::upgrade`). The tree grows with the
file count (in the pretty form about 550 bytes a file: 14 MB for a 26k-file source tree), and
most readers don't need it: closures, GC, `forget` and a server's lookups want `refs`,
`nix_refs` and `size`, and decoded every tree to get them. Only sending an object (push, a
server's `/v1/o`, a fetch), `xin job diff --conflict` and an ingest's reuse of known file hashes read
the tree.
- **Layout:** `m/<sh>/<hex>.json` is the manifest without `tree` (pretty, D-40), still the commit
  marker; `m/<sh>/<hex>.tree` is `{"v": 1, "oh", "tree"}`, compact (`Value::encode`): the OH is
  the Merkle hash of that tree, so the file is named by what it holds, as recipes and
  snapshots are (D-40). The tree file is written (and its directory synced) before the
  manifest; both are deterministic, so §4.10's commit stays race-free. Trash removes the
  manifest, then the tree file, then moves the object.
- **No threshold:** one layout for every object. A threshold would give every tree reader two
  layouts, chosen by size, and a line nothing tests crossing. The price is a second small file
  per object.
- **The wire is unchanged:** a remote still sends one manifest with its tree (D-49), assembled
  when sent (`Store::wire_manifest`), so servers and clients of either format talk.
- **Format 1 stores** are refused with a pointer to `xin store upgrade`, which moves each
  manifest's tree out (tree file, then manifest, each by rename), then writes the header. It is
  refused while another process holds a lease, and an interrupted run goes on where it stopped.

**D-95. Job ids are written or derived, never generated** (resolves Q-10; rules 2 to 5 replaced by
D-201; implemented:
`full_id`, `under` in `xin-py/py/xin/_core.py`, `_data` in
`xin-py/py/xin/__init__.py`; the rename line in `xin-cli/src/snapshot.rs`; for users:
`docs/api_questions.md`, "Relative and absolute job ids" and "What do I lose when I rename a job?").
1. **Every id is written by the user or derived from a stable name; none is generated.** A
   counter, a hash or a position in the program would change with unrelated edits, and ids
   exist for what lasts across edits: history (`xin job history`, `xin snapshot diff`),
   resource estimates (D-46, D-53), matching running jobs in `xin watch`, the layout of exports
   (D-61). So there are no anonymous jobs: every declaring call takes an id.
2. **Relative and absolute.** An id is relative unless it starts with `/`. A relative id goes
   under the innermost `xin.under` prefix; prefixes nest. An absolute id ignores every prefix,
   as does an absolute prefix (`under("/top")`). Names that refer to jobs are relative too:
   `xin.node`, `xin.tree[…]`, `xin.export`'s ids.
3. **Derived defaults are absolute**, because what they name is one thing wherever it is used:
   - `ingest` and `reference` with one argument: the path, which must be relative and inside
     the project (anything else needs an id). The `/` of the two-argument form's id makes the
     *id* absolute; with one argument a leading `/` is a filesystem path, and refused.
   - `flake.pkg(attr)`: `/<flake name>/<attr>`, or `<prefix>/<attr>` with `with_(under=…)`,
     whose prefix is relative or absolute as written.
   - A written id (`id=`, the two-argument form) is relative like any other.
4. **Libraries:** what a library shares across uses (tools, downloads) gets absolute ids under
   the library's name (`/uv2nix/tools/uv`, `/src/pypi/<name>/<version>`); jobs that exist once
   per use get relative ids, so the caller's `under` places them.
5. **The safety net:** one leaf recipe under several ids, one of them relative under a prefix,
   is a warning; it is almost always a shared thing declared with a relative id.
6. **Renames cost no compute** (results are found by IH). `xin snapshot diff` shows a rename as
   one line (`~ new   renamed from old`) when exactly one gone and one new job share an IH.
   Resource estimates survive a plain rename (the next snapshot records the new id with the
   same IH); a rename and a recipe change in one edit lose them to the group's (D-53).
   `xin job history` stays by id.

**D-96. Finding jobs is shell completion** (resolves Q-18; implemented: `xin-cli/src/complete.rs`
with `clap_complete`'s dynamic engine, `Store::open_unleased`). Q-18 wanted a fuzzy finder
(skim or fzf) over job ids with a preview. The shells already have a finder: on Tab, bash, zsh
and fish (also elvish, PowerShell) run `xin` itself with `COMPLETE=<shell>`, and it answers
from the project as it is at that moment. Set up once in the shell's startup file: `source
<(COMPLETE=bash xin)`, `source <(COMPLETE=zsh xin)`, `COMPLETE=fish xin | source` (said under
`xin --help`).
- **What completes:** job ids and export names wherever a command takes jobs (`build`,
  `watch`, `check` and its `--skip`, `check report`/`diff`, `job …`, `store forget`, `push`,
  `lock update`); `job:output` after a colon; snapshots (`HEAD`, `HEAD~1`…`HEAD~9`, bookmarks)
  for `--snap` and the `snapshot` commands; remotes for `push`.
- **Descriptions** are the preview: a job's state in the latest build (`built`, `cached`,
  `failed`, `not built yet` for a node of `xin.json` without one), an export, a directory's
  job count, a snapshot's hash and time. fish and zsh show them; bash shows values only.
- **One level at a time, like paths:** below what is typed, ids deeper down are offered as their
  next directory (`align/`, "12 jobs"), so a large graph lists a screenful. When no id starts
  with what is typed, the ids containing it anywhere (ignoring case) are offered whole
  (`bwa` → `tools/bwa`), as fish users expect.
- **Where from:** a completer sees only the word being completed, so it reads the project in
  the current directory (`xin.json`, `.xin/store`), as commands without `--store` do, and the
  latest build (not a `--snap` given earlier on the line). It opens the store without a lease,
  recovery or waiting for GC, and leaves nothing behind; anything unreadable (no project, a
  store of an older format) gives no candidates, not an error.
- What Q-18 also asked is covered elsewhere: a job's log `xin job log`, its states over the
  snapshots `xin job history`, two snapshots `xin snapshot diff`. Interactive selection
  beyond that is the shell's (fish's pager, zsh's menu select, fzf-tab).

**D-97. Secrets: opaque inputs, only for jobs identified by their output** (resolves Q-16;
refines D-17, D-83; implemented for netbuilds: `xin-sandbox/src/secrets.rs`, `run_build_into`,
`Forbidden::secret`, `xin.secret`; not yet for fetches). A secret is an input xin knows by name and must
never hold: a token for a data portal, an API key for a service a netbuild asks. Its content
is not tracked, not hashed, not copied into the store.
- **Only `fetch` and `netbuild` take secrets.** Both are identified by their output and
  pinned (D-17, D-83), so a secret that changed what comes back (another account, other data)
  shows as a pin mismatch, not as a silently different cache entry. A `build` never gets one:
  its output would depend on an input outside its IH.
- **Declared by name.** The graph holds the name only (`xin.secret("zenodo")` in the
  xinfile), so `xinfile.py` and `xin.json` can be shared and committed. The name is part of
  the recipe (a netbuild's recipe hash R, a fetch's spec): renaming the secret is a new
  recipe, a new value is not.
- **The value comes from outside the project**, from a per-user configuration mapping names
  to a source: an environment variable of xin's process, a file, or a command (`pass show …`,
  `secret-tool lookup …`). A missing one is an error naming the secret and where to set it.
- **Resolved only when the job runs.** A cache hit, an attached store's or a remote's, never
  asks for it: whoever lacks the token can still rebuild from a store that has the object.
  `xin check` running a fetch or netbuild again (D-93) needs it.
- **How it is used.** A fetch sets an http(s) header from a secret (e.g. `Authorization:
  Bearer <secret>`), handed to curl through a file (`-H @file`), never on its command line. A
  netbuild sees each secret as a read-only file `/run/secrets/<name>` on a tmpfs, not as an
  environment variable (those leak into `/proc`, child processes and error messages).
- **Where its content must not end up:**
  - records: an execution record names the secrets a run used; no hash of the value (a hash
    confirms a guess);
  - logs: before a log is stored, the value (and its URL- and base64-encoded forms) is
    replaced by `[secret <name>]`;
  - outputs: the value in an output fails the job (redacting would change the content), by
    the same scan as captured paths (§5.2);
  - kept failed attempts (D-79) and `xin job enter`: the secret is not kept; entering mounts
    it again from its source, or leaves it out;
  - remotes and pushes carry names only; a server that runs jobs needs its own sources.
- **Proxies** stay as D-83 has them: xin's own proxy variables, host configuration, passed
  in and not recorded. A proxy that needs credentials is the host's to configure.
- **As implemented** (netbuilds):
  - The graph has `drv.secrets: [names]` (a netbuild's only); the recipe has `secrets` only
    when there are some, so other recipes keep their hash. Names are `[A-Za-z0-9._-]{1,64}`,
    not starting with `.`. In the xinfile, `xin.secret("globus")` written into a netbuild's
    script (`{token}`) is its file's path and adds it; `secrets=` names others.
  - Sources: `$XDG_CONFIG_HOME/xin/secrets.toml` (else `~/.config/xin/secrets.toml`), a table
    per secret with exactly one of `value = "…"` (the value itself, D-161), `env = "VAR"`,
    `file = "path"` (`~/` allowed) or `command = ["argv", …]` (run with the terminal's stdin
    and stderr, for a passphrase).
    `$XIN_SECRETS_FILE` names another file (a project's; it must exist then). There is no
    fallback by convention (an earlier `XIN_SECRET_<NAME>` was dropped): a variable of that
    name would become a secret unasked, and xin's environment reaches every process it starts
    (curl, git, nix; jobs not, their environment is cleared). CI names its variables with
    `env = "…"` in a file it writes. `secrets.toml` and
    `file` sources must be the user's own, mode 0600 or 0400 (checked on the open file); xin
    refuses others with the `chmod` that fixes them. The location is the user's, not the
    program's: a project can't point xin at another file. A file's or a
    command's value loses one trailing newline. Each value is resolved once per xin process.
  - A value shorter than 6 bytes is refused: it would turn up in logs and outputs by chance.
  - In the sandbox: a memfd per value (close-on-exec, cleared in bwrap's child only, so no
    other job inherits it), copied by bwrap's `--ro-bind-data` into `/run/secrets/<name>`
    (mode 0400) on its tmpfs root; the descriptor doesn't reach the job.
  - Redacted forms in logs: the value, %-encoded (upper and lower case hex), and base64
    (standard and URL-safe, at each of the three offsets, the characters that depend on the
    value alone). Excerpts of captures show any secret, also one cut by the excerpt's ends, as
    `[secret <name>]`.
  - A failed attempt is kept unless one of its files holds a value (checked in pieces).
  - `xin job enter` resolves the secrets again; one that can't be had is left out, with a
    note.
  - Not yet: secrets for fetches (a header from a secret, handed to curl through a file).

**D-98. A library's exports where it is used: `under(export=)`, nested exports, `unexport`**
(refines D-61, D-65, D-90; implemented in `xin-py/py/xin/_core.py`; names for results:
D-204). Export names are global:
`under` doesn't prefix them, so a library's `export=True` lands in the project's `default`,
and once there is a `default` export a plain `xin build` builds only that (D-61). The project
needs to say where a library's exports go, and to take out what it doesn't want.
- **`under(…, export=)`** maps the export calls made inside the block (a library's
  `export=`, `node.export()`, `xin.export`), not the nodes declared there: the project
  exporting a library's node from outside is untouched.
  - `export=False`: nothing made inside is exported.
  - `export="qc"`: everything made inside goes to the export `qc`, whatever the library named
    it; its split is merged.
  - `export={"default": "qc", "plots": False}`: by name, to a new name, `False` (dropped) or
    `True` (kept as it is). A name the dict doesn't mention is an error naming it and both
    places, unless the dict has `"*"` (the rest: `"*": True` keeps them, `"*": False` drops
    them). A library that adds an export in a new version so fails loudly instead of landing
    in the project's `default`. A key nothing inside exported to is an error too (a typo).
  - Nested `under`s map from the inside out, each level knowing only its own names.
- **Nested exports.** `xin.exports["qc"]` is an export, taken in whole:
  `xin.export("default", xin.exports["qc"])` adds its jobs and outputs (after its own
  removals). Resolved when the graph is written; the graph format keeps flat lists. A name
  that doesn't exist and a cycle (`x → y → x`) are errors. The explicit `xin.exports[…]`,
  not a bare string, because a string is a job id.
- **`xin.unexport(name, *what)`**, the escape hatch: takes out of an export what was added to
  it. A node or job id takes out the whole job, an output that output, a glob
  (`xin.tree["qc/*"]`) every job of the export it matches, `xin.exports[…]` what that export
  has. Removals apply after all additions, when the graph is written, so it doesn't matter
  whether the library is called before or after; taking out what isn't there, or from an
  export that doesn't exist, is an error. An export left empty stays, empty (it doesn't fall
  back to the implicit `default`). Inside `under(export=…)` its name is mapped like an
  export's.
- **Not done:** prefixing a library's export names under `under("qc")` (`qc/default`). A
  library's export usually *is* the project's result; with the mapping and nested exports,
  a prefix is one `export="qc/default"` away.

**D-99. Composition is the graph program's job** (resolves Q-11). Q-11 asked how input
configurations compose: a pipeline written elsewhere, configured and placed into a project,
sharing what it can. The answer is not a new mechanism but the graph program (D-59): Python
functions and builder classes, plus a handful of calls that each settle one part.

| What composing needs | How |
|---|---|
| Reuse a pipeline written elsewhere | `xin.use(xin.fetch(…, git=…))`: its code, fetched, pinned in `xin.lock` (D-23), imported (D-59) |
| Configure it | Python: function arguments, builder classes with defaults (D-63) |
| Place it in the project | `with xin.under("qc/a")`: its jobs under a prefix (D-59 rule 5) |
| Give it the project's base or store | `under(base=, store=, …)` (D-203) |
| Make libraries share one nixpkgs | `xin.flake(name, url)` and one `xin.follow(name, url)` (D-64) |
| Change something inside it | `under(cpus=8, replace={…})` for one use (D-203); `tree["qc/*"].set(cpus=8)` until the graph is written (D-59 rules 4, 5); `replace`, `clone` (D-200) |
| Share a tool or download between uses | Nothing to do: the same recipe is the same thing (D-201) |
| Decide which of its results are the project's | `under(export=)`, `xin.exports[…]`, `xin.unexport` (D-98) |
| Bring in a whole project and its results | `xin.nest` (D-205) |
| Two versions of one library | `xin.use(…, name="lib_old")` |

**Why flakes are the cautionary example** (the Non-goals' note): each point is a row above.
1. **No arguments.** A flake's outputs are a function of its pinned inputs only; configuring
   one means swapping an input (the `nix-systems` trick) or forking it. A function takes
   arguments.
2. **Inputs are literals,** read before any code runs, so they can't be computed. The graph
   program decides what to `use`, as it decides everything else.
3. **Unifying by hand at every level.** Each flake locks its own nixpkgs; the consumer must
   know a dependency's internals to write `follows = "a/b/nixpkgs"`, or carry several
   nixpkgs. Flake names here are global: one `follow` unifies every library.
4. **Identity by source, not content.** Two revisions that give the same file are still two
   inputs. Here two libraries downloading the same reference genome share one object without
   anyone saying so; an IH or OH is what counts, not where a recipe came from.
5. **Overriding is narrow.** Overlays and `overrideAttrs` reach what the author exposed. A
   library's jobs here are jobs in the project's tree until the graph is written: the project
   can change any of them, and a conflicting change is an error naming both lines.

**Left open, not pressing:** a library can't declare which xin or xinkit version it expects; on
a mismatch it simply breaks. When it matters, a `requires=` on `xin.use` is the place.

**D-100. A pruned clone: a new store with what one build of some targets needs**
(`xin store pruned-clone <dir> [targets…] [--snap S] [--ingest-references]`; the first piece of making a store
publishable, §9; implemented: `xin-store/src/prune.rs`, `xin-cli/src/store/pruned_clone.rs`). The targets
are what `xin build` takes (exports, job ids, globs; none: what a plain build builds), resolved
in the latest build's graph (or `--snap`), and closed over what they need. Every one of those
jobs must have a result in that snapshot; a failed, blocked or skipped one (or one the build
didn't evaluate) is an error naming them all, and nothing is made. The new store (its own
`store_id`, the source's `read` policy, never shared) gets:
- per job: its recipe (`d/`), its canonical claim with alternates, conflict marker and
  acknowledgement if any, and the execution record the claim names with that record's logs:
  the attempt that made the result, not the other attempts;
- objects: the jobs' outputs, what their recipes read (base, inputs), the snapshot's graph,
  locks and source files, closed over `refs`; their Nix imports (`n/`) closed over Nix
  references, copied imports as objects, and the GC root links of rooted ones (registered with
  Nix afterwards, as `xin store attach` does); the `p/` entries of the kept jobs and the ingest
  records;
- the snapshot, its locks (`config_before`, `config_after`) cut down to the pins these jobs
  used, and its `targets` the clone's (so its view, `xin snapshot link`, is what was
  cloned), so it is a new snapshot with `pruned_from` naming the original; its result cut down to
  these jobs and marked `pruned` (the source store and snapshot, the job count before); as
  HEAD, at the original's time. Which pins a job used is in the snapshot result: each job
  entry lists the lock keys it pinned or found pinned (`lock`; every use of a pin goes through
  `LockFile::pin`), and `lock_per_job: true` says the result has them. A result from before
  that keeps the pins whose `used_by` names a kept job (stale pins of those jobs included),
  and the report says so.

Each object is copied and sealed again, and must hash the same: a clone is also a check of
every byte it holds. Results placed in attached stores (D-43) are copied from there, so the
clone holds no glue stubs. References (D-62) stay references (stub, manifest, `ext/` record):
the data is not the store's, and the report lists where it is. With `--ingest-references`
their data is copied in and they become ingested objects (an ingest record with the data's
path): the store then holds everything. The data must still be what the build read, or the
clone fails and says to build again. Not copied: other snapshots,
bookmarks, clones' histories, checks, failed attempts, project roots, caches (`cache/` is
rebuilt; ingested data is hashed once more on the next build).

Used as a project's `.xin/store`, a build of the same targets finds everything there and runs
nothing; `xin snapshot clone` from it writes the cut-down lock as `xin.lock`. Decided: the
graph object stays whole (the program that wrote it, `xinfile.py`, can't be cut down either),
and ingest records keep the paths data came from (provenance).

**D-101. A `built` line says when the outputs came out as before** (refines D-78; implemented:
`xin-cli/src/snapshot.rs` `Before`, `xin-cli/src/build.rs`). Early cutoff was visible only
afterwards (`xin snapshot diff`: "recipe changed, same outputs"). Now the build's own line says
it: `built  means  e9c52915563a  0.0s  (same output as before)`; with several outputs, `(same
outputs as before)` or `(same as before: pdf)` for some. "Before" is the job id's outputs in
the latest *finished* snapshot of this working directory's history in which it had outputs
(a failed or untargeted build in between is passed over; the running build is unfinished).
Each snapshot is read once per build; `xin watch` re-reads the history per version, so a
version compares with the last one. A job built for the first time, or whose claim conflicts,
gets no remark. It is a remark only: unreadable snapshots are passed over, never an error.

**D-102. Editors see a node's Python: `xin.editor(node, root=…)`** (implemented:
`xin-py/py/xin/__init__.py` `editor`, `xin-py/src/editor.rs`). Scripts in a project often run
in an environment the graph program builds (a uv2nix virtualenv, a `python.withPackages`), and
an editor editing them should complete against that environment, not against Python 3.14 with
the `xin` stubs that `xin init` configures for `xinfile.py`. `xin.editor(node, root="scripts")`
says so; `language` is `"python"`, the only one so far (another is an error). A builder
stands for the node (or output) its interpreter is in; one without (the base's `/bin/sh`) is
an error.
- **When it is built.** After the program is done, the declared nodes are built in one round of
  their own, the export `xin-editor`, into the view `xin-results-xin-editor/` (a view: so its
  objects and Nix paths are GC roots, D-41). Every evaluation does it (cache hits after the
  first), whatever `xin build` targets. The program doesn't wait for it: `editor` is a
  declaration, not an IFD read. A failed round is a warning, and `pyproject.toml` stays as it was.
- **What the editor is told.** pyright's (and basedpyright's) `executionEnvironments`, one per
  root, in `pyproject.toml`: `root`, `extraPaths` with the output's
  `lib/python3.X/site-packages` (the output itself if it has none) and `pythonVersion` (`3.X`,
  if found). A file under `root` then sees that environment, and not the top level's
  `.xin/py` and 3.14. Entries for deeper roots come first (pyright takes the first that matches).
- **The environment's own files need an entry too.** pyright picks the execution environment by
  where a file is, and the environment's files are not under `root`: `pandas/__init__.py`, under
  the top level's settings, can't import `pandas.core`, and `DataFrame` is Unknown. So each
  environment gets a second entry, rooted at its `extraPaths` path, with the same settings.
- **The path is the output's own**, no link of ours: a Nix output's `/nix/store/…` path (the same
  on every machine for the same recipe), a xin object's `.xin/store/o/<sh>/<oh>` (relative,
  through the glue stub if it lives in a shared store), or, with a store outside the project,
  the object's absolute path. So the committed `pyproject.toml` changes when the environment
  does, and says which one the editor uses. Rejected: a link `.xin/editor/<root>` that would keep
  `pyproject.toml` still, at the cost of hiding which environment it is.
- **Which entries are xin's.** The roots xin wrote are listed in `.xin/editor.json`; the next
  evaluation replaces or removes those, and an entry for a root the program declares. Other
  entries are the user's and stay. A program without `editor` calls removes xin's entries and the view.
- ty gets nothing: it has one environment per project, as far as its configuration goes.

**D-103. `xin job log` shows what runs used, any run's log, and takes any path into the store**
(implemented: `xin-cli/src/log.rs` `usage_short`, `usage_detail`, `path_object`, `job_of_path`).
What a run used (D-32) was in its execution record only.
- **Usage.** Each line of the run list has the run's CPU time (user + system) and peak memory
  between wall time and status, fixed width, blank for runs without a measurement (copies, fork
  hosts). `xin job show` adds a `used` line for the latest run: CPU (user, system), peak memory
  against the memory reserved, bytes read and written, peak process count, OOM kills.
- **`--run N`** prints the log of run N of the list (as numbered there, so with `--history`
  over all versions), after a `run N/M used …` line on stderr. A run without the stream asked
  for says so on stderr rather than printing nothing.
- **Paths.** `xin job log` took a path in `xin-results/` only. Now `what` is first taken as a
  path itself (from the current directory, links followed: any view, `xin-results-<export>/`,
  `xin-results@<snap>/`, or a path inside a store object), then inside `xin-results/`.
  `xin job history` takes such a path too: the job that has the object as an output, in the
  newest snapshot that has one (a job id or glob of the history wins over a path of that name).

**D-104. `xin gc` is `xin store gc`** (refines D-41, D-72). Collecting garbage is something
done to a store, like `pruned-clone`, `forget` and `rm`, so it lives with them. Same
options, `--sweep` included (D-148: now `xin store sweep`). The old name is gone, without an alias (as in D-70, D-72).

**D-105. `xin store prune` forgets old snapshots** (D-148: now `xin store gc --prune`; implemented: `xin-store/src/history_prune.rs`,
`xin-cli/src/store/prune.rs`, `xin-cli/src/snapshot.rs` `prune_notes`; refines D-21,
D-41). GC never shrinks the history: snapshots, recipes, execution records and logs stay
forever, and `xin watch` makes a snapshot per change. A pruned clone (D-100) drops history,
but only as a new store.
- **Which snapshots.** By default those whose outputs GC doesn't keep (D-41's window, same
  `--days`), so that after a prune and a GC every snapshot left still has its outputs. Or, with
  `--before <UTC date or time>`, every snapshot made before it. Always kept: every working
  directory's HEAD, bookmarks, and snapshots a result view in the project or a clone is named
  after (`xin-results@<8 hex>/`, D-55). A snapshot is kept in all histories if it is kept in
  one.
- **What goes with them.** Their history entries and `s/` files (record and result). Then,
  with *live* IHs being those of the jobs of kept snapshots, those whose realisation's outputs
  are all still in the store (the cache, and what `xin job log <path>` finds, D-103), and any IH
  a live IH's records name (fork hosts, D-91): the recipes, execution records and kept failed
  attempts of every other IH. Of live IHs, the failed records (any status but `ok` and
  `mismatch`, which is evidence for `xin check`) of a job that has a later successful run,
  by `job_id` (IH for records without one). Then every log no remaining record names.
  Realisations (`r/`, `p/`) and import records stay: they are the cache and the
  nondeterminism check (D-4). Check sessions (D-93) stay. The graph, lock and source objects of
  pruned snapshots are left to the next GC, which keeps only those of snapshots in a history.
- **A marker per gap.** Each run of consecutive pruned entries in a history gets
  `refs/…/history/<first ms>-pruned-<rand>.json`, `{v, first_ms, last_ms, count, at_ms}`.
  Readers of entries skip it (no snapshot hash in its name; older xins too). `xin snapshot
  list` and `xin job history` show a line where it falls, markers with nothing left between
  them merged: `┄┄ 3 snapshots pruned on 2026-12-13, made … to … UTC ┄┄`. `HEAD~n` counts the
  entries left.
- **Not part of GC, and confirmed.** GC deletes nothing that can't be rebuilt; prune deletes
  history for good. So it is its own command, asks first (`-y` doesn't; on a non-terminal it
  needs `-y`), prints what it would do with `-n`, and needs the project store to itself as GC
  does. A shared store has no history and is refused.
- **Idempotent window.** D-41's median of an even count is the upper one now: a day thinned to
  its earliest and median keeps both on the next run, so pruning twice prunes nothing more
  (until days age out of the window).

**D-106. Copied Nix imports and `xin store nix archive`** (implemented: `xin-sandbox/src/nix/archive.rs`,
`xin-cli/tests/nix_archive.rs`; refines D-14, D-35; prior art:
the-nix-archivist). A `rooted` import keeps a path alive in the host's `/nix/store` only, so a
store that moves to another machine, or a pruned clone (D-100), depends on that host. And even
a copied runtime closure says nothing about how the paths were made: the derivations, the
downloads (FODs) and the Nix expressions behind them stay with Nix, which collects them as soon
as nothing roots them. `xin store nix archive` captures both.
- **Copied imports (D-14's `copied`).** A Nix path is staged from `/nix/store` as it is,
  committed as an ordinary object without a reference scan (its Nix references are in its
  import record), and its NAR hash (`xin-store`'s NAR writer) must match the `nar_hash` Nix
  reported, else nothing is recorded. The record becomes `mode: copied, oh: …`. Always a whole
  Nix closure: a copied path's references are copied too.
  - A copied path is *available* to xin without the host's Nix: resolving a pinned `nix` node
    whose paths are all copied asks Nix nothing, adds no root and doesn't rebuild them, even if
    Nix has collected them; the sandbox mounts the object (D-35).
  - Its `roots/nix` link is removed: the copy is the authority, and Nix may collect the path.
- **The archive of a `nix` node**, for each path its lock entry pins (the paths of the
  project's `xin.lock`, D-23):
  1. **Derivation.** The pinned flake (or expression, D-84) is evaluated again for the
     derivation (`nix path-info --derivation`, which re-creates a `.drv` Nix collected or
     never had, a substituted path). Its outputs must include the pinned path, else the
     archive fails as a pin mismatch. A path that is no derivation's output
     (`builtins.toFile`, a source) has no derivation: its archive is the path itself.
  2. **Build graph.** `nix-store --query --requisites` of the `.drv`: every derivation it
     depends on and every plain source (`src = ./.`, patches). `.drv` files are store paths
     like any other, so they are imported (copied) like any other.
  3. **FODs.** The derivations with a fixed output hash (`nix derivation show`: an output
     with a `hash`; floating content-addressed ones have none): the upstream downloads, nixpkgs' bootstrap tools included. Their
     outputs are realised (Nix downloads them; usually from a binary cache) and copied. With
     them, a rebuild from the archive needs no network. The intermediate *build* outputs
     (compilers, …) are not archived: they can be rebuilt, and would multiply the size.
  4. **Evaluation inputs.** For a flake node, `nix flake archive --json` of the locked flake:
     the flake's source and every input's, nixpkgs included, by input path (`nixpkgs`,
     `a/b`). For a plain expression (D-84) its inputs, which are store objects or imported
     Nix paths already. Sources fetched *during* evaluation (`fetchTree` in an expression,
     import-from-derivation) are not seen (§9, "Flake issues").
  
  5. **Build log.** Nix's build log of the path (`nix log`: the daemon's, or a binary
     cache's), stored in `l/` like a job's. Nix drops it with the path, a cache whenever it
     likes; `xin job log <nix node>` reads the archived one first. Archives made before
     logs were kept get theirs on the next `xin store nix archive`.
  
  Each archived path is recorded in `n/<sh>/<nix-basename>.archive.json`:
  `{v, store_path, drv, sources: {"": …, "<input path>": …}, paths: [...], at_ms, log?}`;
  `paths` is everything of steps 1–4 (closed over Nix references by the import records). GC
  (D-41), history pruning (D-105) and pruned clones (D-100) follow it: a live Nix path keeps
  its archive and its log. The sandbox doesn't: a job still mounts only the runtime closure.
- **Command.** `xin store nix archive [JOB…]` archives the `nix` nodes of `xin.lock` (those
  used by the given jobs), `-n` lists what it would do. Archived paths are skipped, so running
  it again after a re-pin archives only what is new. It needs the host's Nix and, for what
  Nix doesn't have, the network; the archive itself doesn't.
- **Pruned clones warn** about `nix` nodes whose paths are only rooted, not copied: the clone
  then depends on the host's `/nix/store`, and `xin store nix archive` before cloning makes it
  self-contained.
- **Evaluating offline (tested with Nix 2.35; `xin store nix restore` puts the paths back, D-194).** A locked `github:` flake
  ref is not evaluated without network even if its source is in the store, `narHash` or not
  (see "Flake issues" in §9). The
  same source as `path:/nix/store/…-source?narHash=…` evaluates offline to the same `.drv`;
  locked *inputs* with a `narHash` are then found in the store. So a restore puts the archived
  sources back into a Nix store (`nix store add`: content-addressed, no trust needed), the
  FOD outputs likewise (they are content-addressed), and evaluates the flake as a `path:`
  ref, which writes the `.drv` files again (the archived ones are the check that it gives the
  same). Doing this in an empty Nix store without network is `verify --eval` (D-193).
- **Not deduplicated across objects:** each copied path is its own object (cross-object file
  dedup needs a local index, §6.3), so two nixpkgs revisions cost two copies of the source.

**D-107. A status line for `xin build` and `xin watch`** (implemented: `xin-cli/src/statusbar.rs`,
`Load` in `xin-graph/src/eval/mod.rs`; refines D-53, D-77, D-80). Between two lines of output a
long build said nothing: was it working, waiting for memory, stuck? And `xin watch` couldn't be
started on a program that didn't run yet.
- **On a terminal, the bottom row says what goes on now**, redrawn a few times a second:
  `⠹ 12/40 · 3 run · 2 queued · 1 lookup · 22 blocked · 1 failed 0:42 │ cpu 7.3/16 mem
  3.1 GiB`. A spinner turns while anything runs; counts that are zero are left out (but
  `run`). Short words, so that it fits a terminal (the long form was ~120 columns): Enter's
  report spells them out, and `docs/content/ui/status-line.md` explains each. *lookup*: ready jobs being asked of
  the stores whether their result exists or they must run. `stopping`: jobs of a
  superseded version (D-53) that are being killed. In `xin watch` the watcher's step comes
  first (`change seen: checking what changed`, `running xinfile.py`), then `done: … · watching`, and `xinfile.py failed` (yellow) while the latest change didn't load.
- **CPU and memory are those of xin's cgroup scope** (D-32): `cpu.stat`'s `usage_usec` over the
  last interval (CPUs in use, of the budget's), `memory.current`. xin and every job it runs.
- **A scroll region keeps the row free**: everything else, also the output of child processes
  (the graph program, IFD rounds), scrolls above it. The line is drawn with the cursor saved
  and restored, so it never splits a line of output. It is taken away when xin ends, also on
  Ctrl-C (a signal handler writes the reset, then re-raises), and while xin is stopped by Ctrl-Z
  or runs on in the background (`bg`): drawn again on `fg` (`stoppable` in
  `xin-cli/src/interrupt.rs`). Only when stdout is a terminal
  (not `TERM=dumb`); `--no-status` turns it off; the `xin build` of an IFD round runs with it,
  so that there is one line.
- **The evaluator reports `Load`** (`Context::load`) whenever it may have changed: counts of
  the current version's nodes, from its scheduler. The CLI keeps the latest; the watcher asks it
  whether jobs still run.
- **`xin watch` starts on a broken program or graph file**: it says why, then waits for a change
  of the files the program read (it reports them also when it fails: `Host::loaded`), and tries
  again: `--- 16:07:04 xinfile.py changed: trying again`. Attached stores and remotes come from
  the first graph that loads.
- **A failed run says what happens meanwhile**: `the previous version's jobs keep running`
  only when jobs do run, else `nothing runs until the next change` (was always "still
  evaluating the previous version"). A rerun's failure is shown once; the program's own error
  isn't repeated by xin.
- **Every run the watcher starts begins with an empty line**, before its `---` line: runs stand
  apart when scrolling back.
- **Keys** (`xin-cli/src/keys.rs`), with the status line, when stdin is the terminal and xin
  is in its foreground: the terminal is non-canonical without echo (a key counts when pressed;
  Ctrl-C and Ctrl-Z still signal), and gets its settings back when xin ends, on Ctrl-Z (again
  ours on `fg`) and on a deadly signal. `Load` carries the running jobs and when each started.
  - **Enter:** `--- 16:07:04 running: 3 job(s) (12/40 done, 22 waiting for inputs)`, then a
    line per running job, `   0:42  groups/a`, longest-running first; or `nothing is running:
    40/40 done; watching for changes`. The watch header names it and `?`: `(Enter: what runs
    now, ?: more keys, Ctrl-C to stop)`.
  - **`f`:** the current version's jobs that went wrong (failed, blocked, differing from their
    pin), each with the first line of why and `logs: "xin job log <id>"`, and how many were
    skipped for it. Collected by the CLI from the jobs' statuses, anew for each version.
  - **`?`:** the keys. Another key says it does nothing; escape sequences (arrow keys) are
    ignored.
  - **No key to quit at once:** Ctrl-C is it. (`x` finishes what runs, D-122; `q` in `xin
    watch` finishes the version, then exits, D-169.)
- **Ctrl-C stops cleanly** (`xin-cli/src/interrupt.rs`, `Context::interrupt`): the first one
  (or SIGTERM) says `xin: stopping (Ctrl-C again to kill)`; the
  evaluator then does what a new version that keeps nothing would (D-53): running builds are
  cancelled (leaves and fetches finish), nothing new starts, no new version is taken. The
  version is reported as interrupted: its snapshot gets a result, the jobs that weren't done
  recorded as `interrupted` (a new state; the last column of `xin snapshot list`, so piped
  tables keep their columns), and `--- interrupted: <k> of <n> node(s) done, <f> failed, <m>
  not done; cancelled: <ids>; snapshot <snap>`. Exit code 130. A second Ctrl-C kills at once
  (as before: terminal given back first, no result). SIGHUP and SIGQUIT kill too.
  - **Jobs are not in the terminal's process group** (`process_group(0)` for a cold job's
    bwrap and a fork host): Ctrl-C reaches xin only, which cancels them. Before, a job died of
    the SIGINT itself and was reported as `failed: killed by signal 2`. When xin is killed,
    its jobs die with it (`--die-with-parent`). A job that fails after the interrupt was
    asked for, before the evaluator acted on it (a leaf whose `nix` or `curl` got the
    SIGINT), counts as cancelled too; one that succeeds then keeps its result.
  - The interactive `xin job enter` shell stays in the foreground group: Ctrl-C is for it.

**D-108. `xin.lock` belongs to everyone who writes it; `xin watch` takes its changes**
(implemented: `LockFile::save`/`reload` in `xin-store/src/lock.rs`, `lock_changes` in
`xin-cli/src/watch.rs`; refines D-23, D-53). The evaluator read `xin.lock` once, when `xin build` or `xin watch`
started, and wrote what it held back at the end of every version. Under `xin watch` that undid
what others wrote meanwhile: `xin lock update dl` removed `dl`'s pin, and the next version's
save brought it back; pins an IFD round's `xin build` (a child process, D-74) made were dropped
from the file again. And the watcher didn't look at `xin.lock` at all: `xin lock update` woke
nothing, the jobs it was meant for stayed as they were until something else changed.
- **A save merges** (`LockFile::save`): the lock remembers the pins as it last read or wrote
  them, and which keys this process pinned, re-used or removed since. Saving reads the file
  again and changes only those keys: what someone else changed meanwhile stays. A key both
  changed: the newer pin wins (as when parallel tasks merge, D-83); a key someone else removed
  that this process only re-used, not pinned anew, stays removed. Writes are a rename, as before.
  `xin lock update` (removes keys) saves the same way.
- **Tasks take part as before**: a task works on a copy of the lock; merging it back takes only
  the keys the task pinned or re-used, so a copy made before a key was removed doesn't bring it
  back.
- **Each new version reads the file again** (`xin watch`), before it starts any job: it uses
  the pins as they are now, its own unsaved pins included.
- **The watcher reads `xin.lock` as a source of the version.** It is in the project root, which
  is watched anyway. When it changed, the jobs whose pins are gone or different (an entry's
  `used_by`, those in the graph) are evaluated anew, as an ingest whose source changed is:
  `--- 16:07:04 xin.lock changed for dl: new version, snapshot …`. New keys change nothing (the
  evaluator's own saves, an IFD round's pins), so xin doesn't wake itself. A new version's
  snapshot records the lock as it found it (`config_before`, D-53). With a graph program, such a
  change runs the program again first (`--- 16:07:04 xin.lock changed for dl: running
  xinfile.py`): its IFD rounds may use those pins (since D-207: only if they do). A `xin.lock` that doesn't load is reported
  once, like a graph file that doesn't parse, and nothing new starts until it does.
- Not a lock on the lock file (`flock`): the writers are short read-merge-rename steps, and a
  lost race between two of them loses at most a pin made in the same instant, which the next
  build makes again; holding a lock across a long build would block `xin lock update`.
- **Also after a run of the program**: while it runs, the watcher takes the events itself and looks
  only at the program's files and sources (D-110), so a lock changed meanwhile woke nothing.

**D-109. `xin watch` remembers the program's files as they were read** (implemented:
`xin_py::MadeFrom`, `Program` in `xin-cli/src/watch.rs`; refines D-53, D-74, D-107). After running the graph program, the watcher fingerprinted the files it had read, to
see them change. An edit saved while the program ran (an IFD round builds for minutes; an
editor saves twice; a formatter rewrites the file after the save) was taken for what the
graph was made from: the watcher said `--- the same graph: nothing to do` (or showed the
graph without the edit) and never ran the program for it, while `xin build` did. The same
after a failed run (`Host::loaded`), and in `xin watch`'s wait for a broken program to load.
- **The fingerprint is taken before the file is read:** the program's, before its child
  starts; each file of its code (D-75), when it is first served. `xin_py::Evaluation::made_from`
  and `Host::loaded` carry them (`MadeFrom`: path → fingerprint). The watcher compares the
  files with those; a file that changed after it was read is a change, and the program runs
  again.
- A file that changes between its fingerprint and its read runs the program once more than
  needed; never once too few.

**D-110. `xin watch` stops the graph program when what it reads changes** (implemented:
`Stopper` and `FileWatch::rerun` in `xin-cli/src/watch.rs`, `Host::child` in `xin-py`; refines
D-53, D-59, D-107, D-109). A new version stops what the current one no longer wants (D-53), but
running the program came before that and couldn't be stopped: an edit saved while
`xinfile.py` ran, an IFD round's builds included, waited for the whole run, then ran it again
(D-109). A slow IFD round held every edit back by its length.
- **While the program runs, the watcher keeps watching.** The program runs on a thread of its
  own; the watcher waits for inotify events as it does between runs. When a file the program is
  made from (as last known: the previous run's, with their fingerprints, and the program) or a
  source of the current graph changed, the run is stopped and started again:
  `--- 16:07:04 xinfile.py changed: stopping xinfile.py, running it again`.
- **Stopping:** the program's child (bwrap, D-75) is killed: it is pure, nothing is lost. An
  IFD round's `xin build` (and the editors' build, D-102) gets SIGTERM, which stops it as the
  first Ctrl-C does (D-107): its running jobs are cancelled, what finished stays in the store and
  is found again as cached. Its `--- interrupted` lines are shown; a SIGTERM doesn't print
  `xin: stopping (Ctrl-C again to kill)` (that line is for the person at the terminal).
- The previous version's jobs keep running meanwhile, as before: a version is replaced only by
  a new one.
- Ctrl-C while the program runs stops the run the same way, then xin.
- **A program that is gone is an error, not the end of xin:** `xin_py::evaluate` blocks SIGPIPE
  on its thread while it talks to the child (xin otherwise dies of SIGPIPE, for `xin … |
  head`): answering a killed program, or one that crashed during an IFD round, killed xin
  (`xin build` too) without a word.
- **An IFD round's `xin build` ends with xin** (`PR_SET_PDEATHSIG`, SIGTERM): one left behind by
  a killed `xin watch` kept building.
- Not: keeping an IFD round's jobs that the next run wants too. They are a separate process
  (D-59's child `xin build`); a slow IFD round is the program's to avoid.

**D-111. A git fetch without a commit says what it was pinned to** (implemented: the
`fetched` line in `xin-cli/src/build.rs`; refines D-23, D-39). A git
fetch without `rev`, or with a branch or tag, is pinned on first use like any fetch without a
hash: the build line said `(downloaded, pinned in xin.lock; fa5eb1d67ae3)`, which doesn't say
that a moving name was frozen, nor how to move on.
- **When it is pinned** (only then: later builds take the pin silently), a second line under
  it: `          git without a commit: pinned to fa5eb1d67ae3, the default branch's head now;
  "xin lock update 'xinkit'" takes the newest` (with a branch or tag: `what main names now`).
  Also from an IFD round's `xin build`, whose pins are shown as before.
- Not an error: naming a branch and pinning it is the intended way to follow a library
  (`how-to/xinkit.md`); the program states the commit only when it wants it in the code.

**D-112. xin's own views live in `.xin/views/`** (implemented: `view_name` and `OWN_EXPORTS`
in `xin-graph/src/format.rs`, `remove_old_own_views` in `xin-cli`; refines D-59, D-61, D-102). The view of an
IFD round's export `xin-ifd` was `xin-results-xin-ifd/`, the editors' export `xin-editor`'s
`xin-results-xin-editor/`, both in the project root, next to the user's results. Nobody looks
at them: they exist so that what they link to is a GC root (D-41), and the program reads its
IFD results through them. They cluttered the project and its completions.
- **`view_name` puts xin's own exports** (`xin-ifd`, `xin-editor`, `OWN_EXPORTS` in
  `xin-graph`) **under `.xin/views/`**: `.xin/views/xin-ifd/`, with its `-live` and `-partial`
  states next to it. `.xin/` is git-ignored already (`xin init`).
- **GC keeps reading them** (`results::view_dirs`): the root's `xin-results*/` and
  `.xin/views/*/`.
- **The old directories go:** the next evaluation of the program removes
  `xin-results-xin-ifd*/` and `xin-results-xin-editor*/` (their links and the directories that
  leaves empty, as `remove_view` does), so existing projects are cleaned up too.

**D-113. `xin store prune` forgets the pins only pruned snapshots used** (implemented:
`pins_to_prune` in `xin-cli/src/store/prune.rs`, `PinsUsed` in `xin-store/src/keep.rs`; refines D-23, D-100, D-105). The project's `xin.lock` was never pruned (D-23): which entries the graph still uses
can't be told from the graph alone, and a pin dropped by mistake is silently pinned again to
whatever the source serves then. So it only grew: every URL, branch and netbuild recipe ever
tried stayed. Prune knows better than the graph: snapshot results name the lock keys each job
used (D-100), and prune decides which snapshots stay.
- **What goes:** entries of the project's `xin.lock` (the store's project root) that no kept
  snapshot used, in any history of the store, and that were pinned before the oldest kept
  snapshot. A kept snapshot's result names its keys per job (`lock_per_job`); one from before
  that keeps the entries whose `used_by` names one of its jobs (as a pruned clone does); one
  without a result (killed) keeps every entry of the lock it started with (`config_before`).
  An entry pinned since the oldest kept snapshot stays whatever used it (a check).
- **Said and confirmed with the rest:** `pins:      12 in xin.lock, 3 would be removed (used only
  by pruned snapshots)`, with `-v` each one's kind and jobs. The lock is written as other
  writers do (D-108). It is committed, so the removal shows in its diff and can be undone
  there; a pin removed and needed again is pinned anew, with the build's `pinned in xin.lock`.
- Other working copies' `xin.lock` (clones, D-68) are theirs: prune in each.
- **`--keep-pins`** leaves `xin.lock` as it is: `pins:      kept (--keep-pins)`. For a lock that
  others share (a lab's template project), or to prune history now and pins later.
- D-23's "never pruned" stays true of builds: nothing else removes entries.

**D-114. Older snapshots keep their targets' runtime closure, not their build closure**
(superseded by D-148: a snapshot keeps its build closure or nothing)
(implemented: `full` in `xin-store/src/keep.rs`, `snapshot_roots` in `xin-store/src/gc.rs`, `target_outputs` in
`xin-graph/src/snapshot.rs`; refines D-41, D-53, D-61). GC kept, for every snapshot in its window, the outputs of every job
and every job's recipe inputs: the whole build closure. Under `xin watch` every save is a
snapshot and all of today's are kept, so every version of every intermediate made today stayed,
and two per active day for a month. xin knows better: a manifest's `refs` and `nix_refs` (found
by scanning the output for hashes, D-35) are what an output needs at run time; everything else
in its recipe was needed only to build it.
- **Snapshots record their targets' outputs:** the record gets `target_outputs`, `{job id:
  [output names]}`, the leaves of the build's view (D-61: what `xin-results…/` links), written
  when the graph arrives (D-53).
- **Full snapshots keep the build closure, as before:** each working directory's HEAD, every
  bookmark, and the latest snapshot of each target set (`targets`) in each history: alternating
  `xin build qc` and `xin build report` then rebuilds neither's intermediates. Also every
  snapshot without `target_outputs` (made before this).
- **Other kept snapshots keep their targets' runtime closure:** the outputs in
  `target_outputs` (the Nix path, for a nix node), closed over `refs` and `nix_refs`. Not the
  other jobs' outputs, not recipe inputs or bases. Going back to such a snapshot rebuilds its
  intermediates from their recipes (`d/` stays).
- `xin store gc -v` says which: `HEAD, today (build closure)`, `today (targets)`.
- Later: a policy to choose (D-116), and where the runtime closure ends for nested projects.

**D-115. Ephemeral jobs: outputs nothing keeps, made again only when needed** (implemented:
`lazy` and `Transfers::makers` in `xin-graph/src/eval/`, `xin-store/src/gc.rs`; refines D-41,
D-114). Some intermediates are too big to keep even for HEAD: an unpacked archive, an unsorted
BAM. Leaving them to GC alone is not enough: a build makes a collected output again whether or
not anything needs it, so the next `xin build` would run the job again.
- **Declared:** `xin.build(…, ephemeral=True)`, `meta.ephemeral` in the graph. Not hashed: it
  changes no recipe.
- **Fetches and netbuilds too:** `xin.fetch(…, ephemeral=True)`, `meta.ephemeral` of a fetch
  node: a big download only a job unpacks; `xin.netbuild(…, ephemeral=True)` likewise. Both are
  identified by their pinned output, so a collected one is made again when demanded (D-146) and
  checked against its pin: a different answer fails the job that needed it, naming
  `xin lock update`. `node.set(ephemeral=True)` works on all three kinds (not a recipe change,
  so also after a `read`).
- **GC:** an ephemeral job's outputs are no root of any snapshot, HEAD and bookmarks included,
  unless they are among its `target_outputs` (a view links them). Nor are they kept as a recipe
  input of the jobs that use them. What a kept output refers to (`refs`) stays, as always.
  Snapshots record them: `ephemeral`, a list of job ids. Nor does the project's root in a
  store they are placed in list them among the outputs it wants kept there (D-45's `wanted`):
  that store's GC collects them (test
  `an_ephemeral_fetch_placed_in_another_store_goes_with_its_gc`).
- **Builds:** an ephemeral job whose realisation is known but whose outputs are gone counts as
  `cached` (its outputs' hashes are known: the jobs that use it get their recipes and are looked
  up as usual) when only build jobs use it in this evaluation and the view doesn't link it.
  Should one of them have to run, the ephemeral job runs first and that job after it, as a
  remote object is downloaded first (D-50). Its line then says `built … (ephemeral, its outputs were collected: <job> needs
  them)`, naming one job that needed it. If that run fails, or
  gives other outputs than before (nondeterministic: D-4), the job that needed it fails and
  says why, with both outputs and what to do (make the job deterministic, or drop
  `ephemeral`); the ephemeral job is then `blocked`, as any conflict.
- Removing the outputs as soon as every job that uses them has succeeded, without waiting for
  GC: D-151.

**D-116. The project declares how long its history keeps results: `xin.retention`**
(implemented: `Retention` in `xin-store/src/keep.rs`, `declared_retention` in
`xin-cli/src/store/gc.rs`; refines
D-41, D-105, D-113, D-114). GC's activity window (D-41) suits a project worked on now and then;
one built by a cron job every hour, or a test project, wants "the last 10". The policy belongs
to the project, like its stores (D-69), not to each `xin store gc` command line: it is
committed and shared, and snapshots record it with their graph.
- **Declared:** `xin.retention(days=30, last=None, last_per_target=None, prune_pins=True)`,
  once per program; in the graph, `retention: {days, last, last_per_target, prune_pins}`
  (`days: null`: no activity window). Without it, the defaults.
- **Kept snapshots are the union of the rules:** HEAD and bookmarks always; the activity window
  with `days` earlier days with changes (`days=None`: none of it, not even today); the `last`
  latest snapshots of each history; the `last_per_target` latest of each set of targets
  (`targets`) in each history. `xin store gc -v` names the rule: `last 10`, `last 3 of its
  targets`.
- **Not a Python callback:** gc reads the policy from HEAD's graph and never runs the program
  (it has no clock, and a shared store's admin collects many projects); rules xin knows can be
  explained per snapshot. More rules when a real policy needs one.
- `xin store prune` prunes what the policy no longer keeps, and keeps the pins if
  `prune_pins=False`. The command line overrides: `--days`, `--keep-pins`, `--before`.
- What older snapshots keep (their targets' runtime closure, D-114) is not configurable yet;
  nested projects will need a say there.

**D-117. What the graph program read of the sources is what it was made from** (implemented:
`Parent::sources` in `xin-py`, `FileWatch::poll` in `xin-cli/src/watch.rs`; refines
D-67, D-109, D-110). A program that reads an ingest or reference node (`await
xin.read_text(xin.ingest("samples.tsv"))`, D-67) reads the file where it is, without a build;
one that reads a build's output builds it in an IFD round, which ingests what the build uses.
Either way the graph depends on the source's content at that moment. The watcher saw the
sources only through the graph: fingerprinted after the program ran (at `xin watch`'s start,
after its first run), and watched while a run went on (D-110) only if the previous version
had them. An edit saved after the program read the source, while a slow IFD round still ran,
was taken as what the graph was made from: the build ingested the new content, but the graph
was the old one's, and the program never ran again for it.
- **The sources of the graph so far are fingerprinted before the program reads anything:** at
  each `xin.read…`, `xin.ls` and `xin.use` request, every ingest and reference path of the
  graph it sends (the node it reads included) goes into `made_from`, with its fingerprint as
  first seen (D-109). The watcher compares them as it does the program's code: a source that
  changed since is a change, the program runs again, and a run still going is stopped
  (D-110).
- ~~All the graph's sources, not only those a read needed~~: the graph sent with a read is what the
  jobs read need, and since D-206 no other source runs the program.
- After a run, a file the run was made from that changed already (in a directory not yet
  watched while it ran) is looked at at once, without waiting for another event.

**D-118. Refactoring: DRY, and the ecosystem where it does as well** (planned:
`docs/refactor-plan.md`). The codebase grew a decision at a time; the same traversals,
syscall wrappers and record conversions were written several times, and much of it by hand
where a maintained crate does the same.
- **No feature goes and no behaviour changes;** the store format stays byte-identical (the
  golden vectors are the check). One commit per step, each green.
- **Crates where they fit:** `serde` (derive) for records and the graph format, with hashed
  records still encoded canonically through `Value` (D-24); `petgraph` for the job graph; one
  fallible, lazy traversal helper in `xin-store` for store objects; `rustix`, `inotify`,
  `signal-hook`, `anstyle`/`anstream`, `getrandom`, `bytesize` and `jiff`'s duration parsing in
  place of raw `libc` and duplicate helpers.
- **One copy of each mechanism:** one removal engine (roots to keep, then sweep) under gc,
  `store prune`, `forget` and pruned clones; a scheduling core in `eval.rs` with checks and
  transfers as hooks; Nix code in one place; the node kinds' fields defined once for Rust and
  Python.
- **The CLI's commands in one module per group** (`build.rs`, `job.rs`, `check.rs`,
  `snapshot.rs`, `store/`, …), each with its clap types; what they start from (the store,
  the project, its graph, other stores and lock file) in one place, `context.rs`.
- **Kept ours:** hashing, sealing and the content stream (they are the format), cgroup v2,
  bubblewrap, the deadlock watchdog, fetching through the real tools (D-29).

**D-119. Files are placed atomically through one helper** (`xin_store::place`). Every file
xin writes for others to read (records, refs, manifests, logs, `xin.lock`, `xin.json`, glue
and reference symlinks) is written in full under a temporary name, synced, then moved into
place in one step: `place_atomically_overwrite` (`rename`, replaces) or
`place_atomically_first_wins` (`link`, keeps the file already there: write-once records and
content-addressed files). The content is bytes, a file to copy or a symlink; the options are
an exact mode and zstd compression. Inside a store the temporary file is in the lease's
directory (`Store::put_immutable`, `Store::put_replace`); elsewhere it is a hidden sibling,
`.<name>.tmp-<random>`, which listings that skip dot files don't see.
- Files written outside a store (`xin.lock`, `xin.json`, stubs, remote marks) are now synced
  before the rename too.
- A claim no longer checks the staged file's link count after `link` reports `EEXIST`: that
  was an NFS workaround, and network filesystems are out of scope (D-56).

**D-120. A fetch may set its user agent and request headers** (refines D-30, D-39; plain
headers ahead of D-97's secret ones). Some servers turn away `xin/<version>` (or any
non-browser agent), or want a `Referer` or an `Accept`.
- **Form:** `"user_agent": "<agent>"` and `"headers": {"<name>": "<value>"}` in a fetch's
  `drv`, for `url` and `git` alike. Python: `xin.fetch(id, …, user_agent=, headers=)`.
- **Used:** curl `--user-agent` and `--header`, for every mirror; git `http.userAgent` and
  `http.extraHeader` (http(s) remotes only), for `ls-remote`, fetch and submodules.
- **Not identity, not the lock key:** like mirrors (D-88), they say how to ask, not what the
  content is (D-17). Changing them keeps the pin; content that differs is a mismatch as ever.
- **Checked when the graph is read:** a header name is an HTTP token, a value and the agent
  are one line (no header smuggling); `User-Agent` in `headers` is refused, use `user_agent`.
- **Not for secrets:** they are in the graph, the recipe's command line and the job log.
  Tokens wait for D-97.

**D-121. Fetches from one server, one at a time** (refines D-46; follows D-120). A server
that limits requests per client turns away a burst: four fetches from one host starting at
once got 403s or no answer, where one at a time would have worked.
- **Default 1 per host:** a fetch starts when a fetch slot is free (still 4 in all) and every
  host it may ask is below its limit. A fetch with mirrors (D-88) counts against each of their
  hosts, since any of them may be asked. Fetches from other servers run meanwhile: the queue is
  in order, but one waiting for its server doesn't hold up the rest.
- **The host:** what the URL names, lowercase, without user or port (`xin_sandbox::url_host`);
  git's `user@host:path` too. `file://` and local paths have none and aren't limited.
  Subdomains are other hosts.
- **Override:** `xin.configure_fetch("example.org", concurrent=2)`, as the graph's top-level
  `fetch: {hosts: {"example.org": {concurrent: 2}}}`. Like a store, a library and the project
  may both say it; two values for one host are an error naming both places. Not part of any
  recipe, IH or lock key: it says how to ask, not what. Read from the current graph version.
- **Netbuilds say their servers:** `meta.hosts` (`xin.netbuild(…, hosts="example.org")`), a hint
  like `group`: not hashed. Only a netbuild's (a build has no network). xin can't know which
  servers user code asks, so a netbuild without it isn't limited. One with it counts against
  those servers with the fetches: a queued netbuild whose server is busy is passed over, and
  the queue goes on in priority order behind it. It holds the servers while it runs, as it holds
  its CPUs. The 4 fetch slots stay the fetches' own.
- **A delay, not by default:** `xin.configure_fetch(host, delay="2s")` (`fetch.hosts.<host>.delay`,
  a duration as `timeout` takes it). A fetch or netbuild to the server starts that long after
  the last one to it started and after the last one ended: with one at a time, a pause between
  downloads (wget's `--wait`); with more, starts spaced too. Not by default: most servers
  don't need it, and it would slow every project with many small fetches. The loop wakes when a
  delay is over (nothing else would wake it).
- **Not yet:** the limit for downloads from xin servers (D-50); a retry after a refusal (curl
  retries timeouts, 429 and 5xx, not a 403).

**D-122. `x`: finish what runs, start nothing new** (implemented: `Context::drain` in
`xin-graph/src/eval/mod.rs`, the engine's `draining`/`report_drained`, `DRAIN` in
`xin-cli/src/interrupt.rs`, `keys.rs`; refines D-107). Ctrl-C cancels the running jobs: an
hour-long job nearly done is lost. Wanted: stop handing out work, but let what runs end.
- **The key `x`** (in `xin build` and `xin watch`, with the other keys) sets the flag; xin says
  `--- x: finishing the jobs running now, starting no new ones; then stopping` (`then waiting
  for the next change` in `xin watch`).
- **The evaluator starts nothing** while it is set: no leaves queued, no fetches, no lookups, no
  downloads, no admissions. Running jobs, fetches and downloads finish and settle as usual
  (a failure is a failure, not a cancellation). Once nothing runs, the version is reported as
  interrupted, `drained`, nothing cancelled: snapshot as for Ctrl-C (unfinished jobs
  `interrupted`), `--- stopped (x): <k> of <n> node(s) done, …`, the jobs that hadn't started.
- **`xin build` then ends**, exit code 130 as for Ctrl-C (stopped by you, not done). **`xin
  watch` waits** for the next change: `watching for changes`; the next version clears the flag
  and runs as usual. A change while jobs are still finishing is a new version at once (D-53).
- **The status line** says `x: finishing` while jobs end, then `stopped
  (x): <k>/<n> done · watching`. `Load::draining`; the watcher's `busy` counts only
  what runs.
- Ctrl-C after `x` still cancels what runs.
- **`x` again lifts it** (D-169).

**D-123. `node / "sub"` is `node.path("sub")`** (implemented: `__truediv__` on `Node`, `Output`,
`SubPath` and `_SLASH` in `xin-py/py/xin/_core.py`; refines D-59). Iterating over a listing
read `t"cp {data}/{name} ."`, which puts the name into the script as text next to the node. With
`/`, the path goes in as a path: `for name in await xin.ls(data): … t"cp {data / name} ."`.
- `node / "a"`, `output / "a"` and `node / "a" / "b"` (= `node.path("a/b")`) all make a
  `SubPath`, with its checks: no `.`, `..` or `//`, only `[A-Za-z0-9._+@%=,:/-]`.
- **The input is named after the left operand** (`{data / name}` → `$in_data/<name>`), not the
  whole expression as for `{x.path("a")}` (`$in_x_path_a`), so a loop's paths share one input.
  The left operand is a name, maybe dotted, maybe with one string argument (`data.out("x")`);
  anything else falls back to the whole expression.

**D-124. `unpack: zip`** (implemented: `Unpack::Zip` and `unzip` in
`xin-sandbox/src/fetch.rs`; extends D-39). Zip archives are common for data and Windows-first
tools, and GNU tar can't read them.
- **Unpacked in-process with the `zip` crate**, not the host's `unzip`: one host tool fewer,
  and `unzip` has no `--strip-components`. Methods: stored, deflate(64), bzip2, lzma, xz, zstd.
- `strip` as for `tar`: entries with no more components than that are left out.
- Files, directories, symlinks (made last, so no entry is written through one) and the executable
  bit; other modes, owners and times are not kept (the store normalizes them anyway). An entry
  naming a path outside the archive (absolute, `..`) is an error.
- Identity: `unpack` is `{"zip": {"strip": n}}` in IH and the lock key, beside
  `{"tar": {"strip": n}}`, so the same download unpacked either way are different objects.

**D-125. `Node` may be subclassed** (implemented: the `Node` docstring; the test program
`xin-cli/tests/programs/node-subclass`; refines D-59). A library's helper returns a node that
also carries what made it: xinkit's environments (`PyEnv`, `REnv`) keep their date, packages
and builder, so `env.adjust(add=…, remove=…, name=…)` can make a variant.
- A subclass is a node wherever one is taken (inputs, t-strings, `/`, `out`, `set`, `export`,
  `match`): xin checks with `isinstance` / `case Node()`, never `type(x) is Node`. Keep it so.
- Subclasses give `__slots__` and call `super().__init__(id)`. xin itself never makes one: it
  keeps only the job id, so the graph is the same as for a plain node.
- Rejected: a wrapper holding the node (every use site changes: `env.node`); a free-form `meta`
  dict on every `Node` (untyped, and a reference becomes a bag).

**D-126. IFD rounds are evaluated in xin's process and write no snapshot** (implemented:
`Rounds` in `xin-cli/src/build.rs`, the test `rounds_write_no_snapshot`; refines D-74, D-110).
Each round was a child `xin build`: a process, the store opened again, the graph checked
again, a snapshot written and HEAD advanced. 60–250 ms for a round whose jobs were all cached,
and a program with 8 rounds left 8 `xin-ifd` snapshots per run (per save under `xin watch`)
before its own, in `xin snapshot list`, `xin job history` and `HEAD~n`.
- **`xin build` and `xin watch` open the project store before the program runs** and evaluate
  each round with it and their supervisor: `evaluate_versions` on the round's graph, the
  export `xin-ifd`, quiet (D-78), into its view (D-112). The editors' build (D-102) too.
- **No snapshot for a round.** The final graph holds every job a round built (a round's graph
  is the graph so far), and the build's snapshot records them (D-145: also those its target
  doesn't need). Their execution records name no
  snapshot. The snapshot's lock before is read before the program runs, so the pins its rounds
  made show as its changes.
- **GC:** what a round made stays protected by the build's temp roots until the process ends
  (it used to be the round's snapshot). After a program that failed, nothing keeps it; it is
  found again as cached unless a GC ran in between.
- **Stopping** (D-110): the round's evaluation stops on the run's stop flag (`Stopper`), or on
  Ctrl-C, as the first Ctrl-C stops a build: running jobs are cancelled.
- **`xin eval`** has no supervisor (it doesn't build): its rounds stay child `xin build`s, with
  their snapshots.
- **With it:** importing a Nix path asks Nix for its closure (`nix path-info --recursive`,
  ~90 ms) only when the store has no import record for it: a path's closure never changes.
  Every evaluation (each round, and the build) asked again.
- Under `xin watch` a round's jobs still don't count against the build's budget.

**D-127. A node declared the same way more than 5 times is a warning** (implemented:
`State.redeclared` in `xin-py/py/xin/_core.py`, the test `redeclared_nodes`). Declaring a node
again with the same fields is allowed (libraries share nodes), but each declaration after the
first records where it came from and is compared with it. A library function called in a loop
(`genome.dna()` per colony: 675 times for 4 nodes) spent a third of a program's time on that.
- **When the program ends**, one warning per place in the program the declarations come from
  (the outermost frame), so the nodes one call makes come together. It names the nodes declared
  most often, and shows where the one nearest that call was declared: the function to keep.
- **It suggests** making the node once and keeping it: the call outside the loop, or the
  function cached (`@functools.cache`). xin offers no cache of its own: Python's is enough.
- Not an error: the graph is right, only slower to make.

**D-128. A script longer than 1 KiB is a literal node the job runs** (implemented:
`_script_literal` and `SCRIPT_LITERAL` in `xin-py/py/xin/_core.py`, the test
`long_scripts_are_literals`; amends D-85's "not a literal"). Every job carried its whole script
in the graph and in its recipe (`d/`): `dev/larger`'s 1809 scripts were 1.6 MB of a 4 MB graph,
from 782 distinct texts, and scripts of a megabyte run by hundreds of jobs are coming. Each copy
is parsed, hashed and stored again.
- **The program, not the store, does it:** a rendered script over 1 KiB becomes a literal
  `xin-scripts/<sha256, 16 hex>` with one file (`script.sh`, or the builder language's
  extension), declared once per text; the job runs it as a script file is run (`exec /bin/sh -e
  -o pipefail $in_script/script.sh`, `exec <interpreter> <file> <args>`). Its text is in the graph
  and the store once; recipes name its output. No format change.
- **The group (D-53)** still comes from the template's shape.
- **Jobs share a literal only when their scripts are the same text:** what differs per job goes
  in as `{x:env}` or `args=` (the docs say so). In `dev/larger` 675 scripts of 1-2 KiB were 22
  texts: the graph went from 4.0 to 2.9 MB.
- A job's recipe changes when its script crosses the threshold: it builds again once.
- **Not yet:** scripts with a prelude (D-91, `meta.fork`) keep their text.

**D-129. A store name may stand for the project store** (implemented: `xin.store(name,
local=True)`, `emit` in `xin-py/py/xin/_core.py`, the test `local_store_names`; refines D-42,
D-69). A library names the store its outputs go to (`ensembl.py`: `store="shared"`, a lab's
reference store). A project without that store had to declare one: there was no way to say
"here, that's my own store".
- **`xin.store("shared", local=True)`**: no path, id or default. Jobs naming the store (by name
  or by the returned `Store`) are emitted without `meta.store`, as if they named none: their
  outputs go to the project store (or the project's default store, D-69).
- The graph doesn't know the name: no `stores` entry, nothing in the recipe (placement never
  was), so a project can switch between a real store and `local=True` without rebuilding.
- Declaring the name otherwise too (a library's `xin.store("shared", "/data/…")`) is an error,
  as for any store declared twice differently.

**D-130. Two store names with the same path are one store** (implemented: `parse_stores` and
`parse_store_name` in `xin-graph/src/format.rs`, the test `store_aliases`; refines D-42).
Libraries name the store their outputs go to, and two libraries may name the same lab store
differently. Declaring both names with one path was refused when the stores were opened (`the
same store`), so a project couldn't use both libraries with its one store.
- **When the graph is parsed**, a `stores` entry whose path is that of an earlier one (compared
  by path components: `/data/lab/` is `/data/lab`) becomes an alias of it: `StoreDecl::aliases`.
  Nodes (and `defaults.meta.store`) naming an alias get the first name, so placement, the
  project's roots in the store, `xin store locations` and the rest see one store under one name.
- **Ids must agree:** two different ids for one path are an error; an id given once is the
  store's.
- **Not by store id:** two different paths that lead to the same store (a symlink, a second mount)
  stay an error, now saying to declare both with the same path. Found only when the stores are
  opened, after the graph is parsed, an alias then would have to be applied everywhere a store
  name is compared; without it, `xin store locations makeitso` would see the one store twice,
  hold a result "elsewhere" and remove it from the store that should keep it.
- `xin store list` shows the other names: `also named other_shared`.

**D-131. `xin eval --profile` and `xin build --profile` profile the graph program** (implemented: `_send_profile` in
`xin-py/py/xin/_run.py`, `ProgramHost::profiled` in `xin-cli/src/program.rs`, the test
`profile`). A program runs on every build; a large one (`dev/larger`: 0.4 s for 1852 nodes) is
worth profiling, and its child is hard to reach: py-spy has to follow it into bwrap, Python
3.15's sampling profiler (PEP 799) can't attach to xin's embedded 3.14 interpreter, and the
sandbox lacked cProfile's extension.
- **cProfile in the child:** `--profile` goes to `xin py-child`, which profiles from loading the
  program to its resolved graph (IFD rounds included: time in `_xin.request` is waiting for
  xin). `_lsprof` joins the allowed extension modules (D-76): harmless.
- **The report**, from the child (a `profile` message, before `done`; also when the program
  failed): the user's functions by cumulative time and everything by own time, 15 each, places
  as error messages show them (`lib/ensembl.py:89`, `xinkit/wget.py:66`).
- **The statistics** (`marshal`ed, as `pstats` writes them) go to `.xin/profile.pstats`, for
  snakeviz and `python -m pstats`. File names in it are as the child saw them (store paths for
  `xin.use(node)` code, `<xin>/xin/…` for the library).
- On `xin eval` (the program alone: the natural place) and `xin build`; not on `watch`, where
  every save would print a report. Later: Python 3.15's sampler, once xin embeds 3.15.

**D-132. `xin fetch <url>`: download, pin and store a URL from the command line** (proposed,
not implemented; refines D-17, D-23, D-83). Large downloads are started by hand today: wget in a
terminal, then `xin.ingest` (which loses where the file came from), or a build that does
nothing else. Data also moves between hosts and tools (a portal moves its files to Globus), and
a pin should follow it without downloading again.
- **`xin fetch <url> [--unpack tar|zip] [--strip n] [--user-agent …] [--header …]`** downloads
  with xin's own fetcher, exactly as a `xin.fetch(url=…)` node with those fields would. The
  object goes into the project store (`--store`), and the pin goes into `xin.lock` under the
  key that node would have (`{kind: fetch, url, unpack}`), with `used_by: ["xin fetch"]`. It
  prints the line to paste, `xin.fetch("<id>", url="…", sha256="…")`, and the object's path.
  A later build of an unpinned `xin.fetch` of that URL is a lock hit with the object present:
  no network. Writing the pinned line makes the lock entry unnecessary.
- **It is a fetch node, run alone.** Same code path (`xin-sandbox::fetch`), same exec record
  (`kind: fetch`, its log), same rules: an existing pin that the download doesn't match is a
  hard error, `--update` re-pins. Mirrors: the URL may be repeated.
- **`--from <file>`: adopt a download done elsewhere.** The file is hashed and ingested as the
  fetch's object, and pinned under the URL's key, without network. It is the URL's content
  only by the user's word, so the lock entry says `"adopted": true`. `xin lock list` shows it.
  `xin check --include fetches <job>` (D-93) and `xin lock update` download for real and
  settle it: a different file is the usual mismatch. This is how a wget or browser download (behind a login, a
  click-through licence) becomes an ordinary pinned fetch.
- **Extending it to netbuilds.** A netbuild has no URL. Its lock key is its recipe hash R,
  known only once its inputs are built (D-83). So the command names a job of the graph
  instead:
  - `xin fetch --job <id>…` builds only those fetch and netbuild nodes (and the inputs they
    need, such as the tools), pins them, and prints `oh=` lines to paste. It is a narrow
    `xin build`, useful for starting the big downloads first.
  - `xin fetch --job <id> --from <dir>` adopts an existing directory as a netbuild's output:
    R is evaluated, the directory ingested, and its OH pinned under R (`adopted`, as above).
  - **Pins that carry over to a new recipe.** A netbuild's IH is its OH, so two netbuilds with
    the same output are one object: a new netbuild given an old one's pin as `oh=` is a cache
    hit without network (tried with two xinkit download helpers whose outputs have the same
    layout). Two ways to do it without copying hashes:
    - `xin lock carry <old-job> <new-job>`: write the old job's pin under the new job's R
      (`adopted`, `carried_from: <old key>`). The program stays free of hashes.
    - When a netbuild's R has no pin but the lock has a pin for the same job id under another
      key, the build says so and names `xin lock carry` instead of downloading at once. This is
      opt-in per run (`--carry`), because a silent carry would hide a genuine change of
      recipe.
  - `xin check --include netbuilds` of an adopted or carried netbuild runs it and compares,
    as for any netbuild.
    That is the proof that the new source serves the same bytes.
- **Not decided:** whether `xin fetch` without a project (no `xin.lock`) should write to a
  shared store only and print the pinned line; a `--id` that writes a job into a file is out
  (D-23: xin doesn't edit the program).

**D-133. `args=` is a list, one item per argument** (implemented: `render_args` and
`_check_args` in `xin-py/py/xin/_core.py`, the test `args_are_one_word_each`; refines D-63). `args` was a t-string in
shell syntax, appended to the command: the shell split and globbed it, so `args=t"*"` expanded
to the job's files, `$(…)` ran, and a value with a space became two arguments. Nothing needs
that: a script that wants to split or glob does it itself, where it can be seen. And `args` is
how a script's text stays the same across jobs (D-128: what differs goes in as `{x:env}` or
`args`), so it is used for plain values from the program, which are exactly what shouldn't be
parsed.
- **Form:** `args=[reads, "out.txt", t"--min={cutoff}"]`, a list (or tuple). Each item is one
  argument:
  - a `str`, `int` or `float`: its text, quoted for the shell (`shlex.quote`);
  - a node, an output, a `.path()` or a one-file literal (D-85): its path, as in a script;
  - a list or dict of nodes: one argument per path (`$in_<name>`, whose paths are restricted to
    characters the shell leaves alone);
  - a t-string: one argument made of its parts: text quoted, nodes as their paths, `{x:env}` as
    the variable. A list of nodes in it is an error (one argument can't be several paths): give
    the list as an item of its own.
- **Inputs are named** after the node's job id (its last segment) for a bare item, after the
  expression in a t-string, as in scripts.
- ~~**The graph doesn't change:** the arguments are rendered into the `script` text (and into
  `meta.fork.args`, D-91) as before, only quoted.~~ Superseded by D-134: the graph has the list.
- **A t-string or a `str` as `args` is an error** that shows the list form. No shell-syntax
  escape hatch: a script that wants `$HOME` or `*` writes them itself.
- The group (D-53) comes from the items' shapes, as from the template's before.

**D-134. A build's arguments are a list in the graph and in the recipe** (implemented:
`render_args` in `xin-py/py/xin/_core.py`, `parse_args` in `xin-graph/src/format.rs`,
`Arg`/`split_script` in `xin-sandbox/src/exec.rs`; tests `args_are_one_word_each`,
`args_reach_the_script_as_given`, `fork_host_runs_jobs_as_cold`; amends D-133 and D-91).
D-133 made `args=` a list, but the program still rendered it into shell text appended to the
script, so the list was gone by the graph: `xin job show` couldn't say what the arguments were,
a fork host expanded them with a shell again (`meta.fork.args`), and the script text differed
per job by its arguments.
- **Graph:** a build's `drv.args` is a list, one item per argument: text as it is;
  `{"input": <name>}` (and `"path"`: a path inside it), the paths of one of the job's inputs, one
  argument per path; or a list of those parts, joined into one argument (its inputs one path
  each). `meta.fork.args` is gone: a job with a prelude has `drv.args` like any other.
- **Recipe:** the arguments are resolved into `argv` when the inputs are known, each input as
  the path the job sees (`$in_<name>`'s): a script with arguments is `/bin/sh -e -o pipefail -c
  <script> /etc/xin/script <arg>…`. `$0` is the file the executor runs the script from (D-71),
  so `-c` and the file mean the same, and the script reads the arguments as `"$@"`. No new
  field: the recipe's shape is the same, and a script without arguments keeps its argv (and
  IH). A command (`argv=`) gets them appended.
- **The program** writes the launcher line with `"$@"` (`exec $in_builder/bin/python3 $in_script
  "$@"`), so it is the same text for all jobs of one definition. `{x:env}` in an argument is
  its value, `{x:labels}` the labels' text: nothing is left for a shell to expand.
  Labels are a dict's keys: of anything else, here or in a script, they are an error (in a
  script they were a variable that is never set).
- **A fork host** gets the arguments as a list and appends them to the body's path; only that
  path (`$in_script`, `/tmp/xin-script.py`) is still expanded by the base's shell.
- Jobs with `args=` get a new IH once (the arguments moved from the script into argv).

**D-135. `xin check` has the status line, keys and clean Ctrl-C of `xin build`** (implemented:
`run` in `xin-cli/src/check.rs`, `Status::went_wrong` in `xin-cli/src/statusbar.rs`; refines
D-93, D-107, D-122). A check runs the same jobs a build does, for as long, but said nothing
between two lines, had no keys, and Ctrl-C killed it outright, its running jobs with it.
- **The status line and keys of D-107**, on a terminal (`--no-status` turns both off): the
  counts are those of the round being run; with more than one round (`--times`), `round 2 of 3`
  comes first, in bold. Enter lists what runs; `f` lists the jobs that failed or differ (a
  re-run that gave other outputs: `differs from its result`), over all rounds.
- **Ctrl-C stops cleanly, `x` finishes what runs** (D-122): the jobs not checked then are
  `unchecked` in the check's record (`the check was interrupted`, `… stopped (x)`), the
  summary says `--- check interrupted:` or `--- check stopped (x):`, no further round starts, and
  xin exits 130, as `xin build` does. Their next check takes them first (D-93's order: least
  checked first).

**D-136. The status line in groups, with marks instead of words** (implemented: `Status::line`
and `layout` in `xin-cli/src/statusbar.rs`, `Load` and `Task` in `xin-graph/src/eval/mod.rs`;
refines D-107, D-122, D-135, D-77). D-107's line was one run of short words, `12/40 · 3 run · 2 queued · 1
lookup · 22 blocked · 1 failed 0:42`, which grew by appending: the time hung on the last count
without a separator, `failed` came after the live counts, `xinfile.py failed` near the end. The
words looked self-explanatory and weren't (*lookup*, *dl*). And one time wasn't enough: how long
the build has run, but also whether jobs still start (or the last one started long ago) and
whether one runs for very long.
- **Fixed groups in a fixed order**, a dim `│` between groups, `·` within one:
  `x: finishing │ ✔25 ✘1+3 ∑40 │ ▸3 ↓5 ⋯2 ∘22 │ 4:10 · 0:03–1:58 │ cpu 7.3/16 mem 3.1 GiB`.
  1. **Messages**, only when there are any: the phase (`round 2 of 3` in `xin check`, the
     watcher's step in `xin watch`; bold), `x: finishing` (yellow), `xinfile.py failed`
     (yellow), in that order. First, because they change how the numbers read (nothing new
     starts; they are the old version's).
  2. **Where the nodes ended up**: `✔` ok (green: everything with a status that didn't fail
     and wasn't skipped, cache and store hits included), `✘` failed (red; dim at 0), `+N`
     skipped (the colour of a `skipped` line; only when there are any), `∑` all nodes. All
     three are always there, so they stay in place.
  3. **What goes on now**, all four always there, in this order: `▸` running on this machine
     (builds, ingests, `nix` nodes, which may download from substituters unseen), `↓` the
     network (store and remote lookups, downloads, fetches waiting for their host or running,
     netbuilds running), `⋯` waiting for CPUs or memory (netbuilds too, until they start),
     `∘` waiting for inputs. Then `↯` (dim): jobs of a superseded version stopping, in `xin
     watch`, when there are any.
  4. **Times**: how long the current version has been built (D-53; in `xin watch` it starts
     anew with each version), then the age of the newest and of the oldest running task,
     `0:03–1:58`, or one time with one task, none with none. Tasks are what `▸` and `↓`'s
     fetches and netbuilds count; a lookup or download isn't one. A job carried over from an
     earlier version can be older than the total; that is right. All times count to the same
     "now", which moves in whole seconds from the version's start, so they change together:
     each counting its own seconds, they turned over up to a second apart, which looked wrong.
  5. **CPU and memory**, as D-107; only while something runs (`↯` included).
- **Marks, not words**: words looked as if they explained themselves; a mark says there is a
  legend. Each is one column wide (no emoji-style glyphs, which terminals draw two wide).
- **When it doesn't fit**, messages and the two count groups stay; if times and CPU
  don't both fit after them, they take turns, three seconds each, without a cue. Still too
  narrow: the messages are cut with `…`, then the line is cut at the edge.
- **When nothing runs**, the end goes into the messages, the live group is left out when all of
  it is zero (after `x` it isn't: what never started), the time is how long the version took
  and when it ended, CPU and memory give way to a dim `watching` in `xin watch`:
  `✔ done │ ✔40 ✘0 ∑40 │ 1:12 at 14:03 │ watching`, `stopped (x) │ ✔14 ✘1 ∑40 │ ⋯2 ∘23 │
  0:52`, `watching for changes`. The line `xin build` prints when a version is done stays a
  sentence (`✔ 40 nodes in 1m12s at 14:03`): it is read in the scrollback, without a legend.
- **The keys explain the marks**: `?` adds a legend under the keys. Enter's report follows the
  groups, in words: `✔ 25 ok, ✘ 1 failed, 3 skipped, of ∑ 40`, then `▸ 3 running · ↓ 5
  network (1 looking up, 2 downloading, 2 fetching) · ⋯ 2 waiting for CPU/memory · ∘ 22
  waiting for inputs`, then one line per running task, oldest first, with its mark (`1:58  ↓
  fetch/zlib-src`).
- **`Load` says it** (`xin-graph`): a `network` count (lookups, downloads, fetches queued or
  running, netbuilds running) next to `running` (the rest of the tasks), `queued` without the
  waiting fetches, and each running task marked local or network.
- **No spinner**: the line starts with its first group. A braille spinner turned while
  anything ran (`·` when nothing did); it said little the clocks don't, and drew the eye.
- **`∘` for waiting for inputs**, not `◌` (dotted circle): many fonts draw `◌` below the
  middle of the line, next to `⋯`, which sits on it; `∘` (ring operator) sits on the same
  axis as `⋯`.
- **Colours by role** (D-77): `style.rs` names them (`OK`, `FAILED`, `SKIPPED`, …), and the
  status lines, the status bar and `xin check` use the names, so a role's colour is set once.

**D-137. Data that isn't there fails where it is declared** (implemented: `_there` in
`xin-py/py/xin/__init__.py`, `Parent::source` in `xin-py`; refines D-117). `xin.ingest` and
`xin.reference` took any path; a missing one failed only when the node was built, or, through
`xin.use` (which reads an ingest where it is, without a build), with a message about the wrong
thing (*neither a .py file nor a directory*), far from the typo.
- **At declaration, xin looks:** the program asks for the path (a `source` request); a missing
  one is an error with the path as written, where it points (`..` taken out), and the line that
  declared it. A dangling link is said to be one.
- **A missing path is a source** (D-117), fingerprinted as missing: the program's failure
  leaves it watched, and `xin watch` runs the program again once it appears.
- **The later checks stay:** the build and `xin.use` look again, since the data may go between
  declaration and use.
- One request per declaration: cheap next to what a source costs anyway (fingerprinting,
  ingesting); a path that exists is not fingerprinted here.

**D-149. A read without a path of a directory holding one file reads that file** (implemented:
`answer` and `sole_file` in `xin-py/src/lib.rs`; the test `reads_of_sole_files`; refines D-67).
A build's output is a directory, so a job that writes one file still needed its name at every
read: `await xin.read_text(sorted_, "sorted.txt")`, the name repeated from the script.
- **`read`, `read_text`, `read_tsv`, `read_csv`, `read_json`, `read_toml` with `path=""`**
  read the output if it is a file (as before), and the file in it if it is a directory with
  exactly one entry and that entry is a file. Hidden files count: an output with `.log` and
  `x.txt` is ambiguous.
- **Otherwise it is an error** that lists the entries (the empty directory, several entries, a
  single subdirectory), as for a missing path: name the file. No guessing by suffix.
- `ls` and `node.version` are unchanged: without a path they mean the output itself.

**D-150. `unpack: decompress`: a compressed file, decompressed at fetch time** (implemented:
`Unpack::Decompress` and `decompress` in `xin-sandbox/src/fetch.rs`; extends D-39, D-124). Many
downloads are one compressed file (`.fa.gz`, `.vcf.bgz`, `.tsv.xz`) whose compressed form nobody
wants. An ephemeral fetch (D-115) plus a job that decompresses keeps the download around until
GC, for a step with nothing to decide.
- **One mode, the format from the magic bytes:** gzip, bzip2, xz, zstd, as `tar` detects its
  compression; not the URL's suffix. Anything else is an error that names `tar`/`zip`. Decoded
  in-process (`flate2`, `bzip2`, `lzma-rust2`, `zstd`, the crates `zip` already brings in).
- **Every member:** concatenated gzip members (bgzip's blocks), bzip2 and xz streams and zstd
  frames are all read, as `gunzip` does. A decoder that stops after the first member would
  silently truncate a bgzipped file.
- The object is the decompressed file (no directory, like `none`). No `strip`.
- Identity: `unpack` is `"decompress"` in IH and the lock key; `sha256` stays that of the
  download.
- **Decoding only, never encoding.** Recompressing (gzip → bgzip, a level, a block size) is a
  build job: an encoder's bytes depend on its implementation and version, so a fetch that
  encoded could give other bytes for the same IH after an xin upgrade, and the fetcher would
  become computation (D-39). Decoding is defined by the format alone.

**D-151. A build removes an ephemeral job's outputs once it is done with them** (implemented:
`Evaluation::spent_ephemeral` in `xin-graph/src/eval/mod.rs`, `Rounds::remove_spent` in
`xin-cli/src/build.rs`; the tests `ephemeral_outputs_stay_while_still_wanted`,
`ephemeral_outputs_go_after_each_version`; refines D-115). An ephemeral fetch plus a job that
converts it (gzip → bgzip) kept the download until the next `xin store gc`, and running GC
after every build would do far more than that (trim old snapshots' outputs, release Nix
roots, clear partials), against "GC only runs on command" (§4.7).
- **When:** a version that is done (not interrupted, not superseded), after its snapshot and
  view are written. `xin build` and each version of `xin watch`; not the program's builds for
  reads (D-139), which write no snapshot of their own.
- **What:** the outputs of the version's ephemeral jobs in the project store, if every job of
  the version that uses them succeeded. A failed (or skipped) user keeps them: once it is
  fixed it needs them again. Outputs in attached stores are left to their GC.
- **Unless something keeps them:** GC decides, restricted to these objects
  (`GcOptions::only`, as `xin store locations makeitso --remove` does): the result links of the
  project and its clones, every snapshot's roots, `refs`, other processes' temp roots. With
  `only`, GC visits only those objects, not all of `o/`, and touches no Nix roots or partials.
- **Skipped, not waited for,** while another process has the project store (GC's `InUse`) or
  while the program's builds for reads evaluate in this process (they may be reading them):
  `xin store gc` collects them later. An error is a warning; the build still succeeds.
- **The next version under `xin watch`:** a status whose outputs are gone is not carried over
  (D-53); the job is looked up again, so a job that has to run finds what makes them again
  (D-115, D-146). Before, a lazy job's status was carried with its bytes gone, and a job that
  needed them failed with nothing to make them.
- Said in one line after the summary: `removed the outputs of ephemeral <jobs> (<size>): what
  uses them is done`.

**D-152. A model of what keeps placed results alive in a shared store** (implemented:
`docs/roots.qnt`, checked by `tools/roots_check.py`; refines D-42, D-43, D-45, D-115). Placed
results, stubs, the project's root in a shared store, temp roots and the two stores' GCs had
only integration tests, and one such test found a bug (`wanted_in` rooted the placed outputs of
ephemeral jobs, so the shared store's GC never collected them: fixed, D-115).
- **The model follows the code,** not the design: one project store P, one shared store S,
  builds of the project that may overlap (nothing serialises them), `xin store gc` in P (its
  root refresh after `gc.lock` is let go), S's GC at any time, interrupted and killed builds,
  graph changes, `makeitso`. Jobs settle with their bytes or known without them (D-146).
- **Properties:** what P's snapshots keep and is available stays available (K-1); what a
  running build settled with its bytes stays available (K-2); P is closure-complete (K-3);
  after P's GC and refresh, S's GC leaves only what P's snapshots keep or the graph wants
  placed there, ephemeral jobs not (C-1); S is closure-complete. Witnesses show the runs reach
  the states that matter; planted mutants show the properties catch them.
- **Bugs it found** (fixed, below): (1) `refresh_root_in` reads the stubs, then replaces the root
  file: a refresh that read earlier (another build's, or `xin store gc`'s after its lock) drops
  the stubs a build glued meanwhile, and S collects them once that build is gone. (2) Only a
  finished version refreshes the roots: an interrupted build (`done` returns before
  `refresh_roots`) or a killed one leaves stubs in no root, so S collects them: results a
  snapshot has (K-1), inputs a later build finds in P through those stubs (their `protect`
  goes to the project store, where it does nothing: K-2), and what an output in P refers to
  (a hit in P checks the outputs, not their closure: K-3).
- **The fix, checked in the model** (switches `FIX_REFRESH_LOCK`, `FIX_ROOT_FIRST`; each off is a
  mutant the checker must catch): glueing adds the objects to the project's root before it makes
  the stubs, and a refresh reads the stubs and writes the root under one lock that glueing takes
  too. Both are needed. Not enough instead: refreshing on interrupt (a killed build doesn't), or
  protecting in S what a build uses through a stub (it may be gone already).
- **Implemented** (`glue_rooted`, `refresh_root_in`, `project_roots` in
  `xin-store/src/shared.rs`; the test `glued_objects_are_rooted_before_any_refresh`): the lock is
  an `flock` on `roots/<project>.lock`, exclusive to change the root, shared for GC to read it.
  Glueing appends to a journal, `roots/<project>.add` (fsynced; a copy replaces it if another
  user of the project made it), so a build's many glues don't each rewrite the root; GC reads
  the root and its journal; a refresh writes the root and removes the journal; `xin store unroot`
  removes both. `replace_with_glue` (`makeitso --remove`) and `repoint_glue` (`xin store attach`)
  root first too. A shared store the project can't write gets no root, as before.

## 9. Parked topics
Provenance export (W3C PROV / RO-Crate), cluster execution (SLURM). (Remote execution: D-211.)

- **Making a store and project publishable (later).** What to clean up before handing results
  on. Done: a store with only what some targets need, and only the pins they used
  (`xin store pruned-clone`, D-100).
(The graph-definition language is no longer parked: D-59.)

- **Varying the order of directory listings in a check (`--vary-order`; esoteric).** Inputs
  are store objects mounted read-only from the store, so a job lists a directory in the order
  the store's filesystem gives: hash order on ext4 (keyed by a seed per filesystem) and XFS,
  creation order on btrfs and tmpfs. That order is the same on every rerun on one store, so a
  check can't see a job that depends on it (`os.listdir`, `find`, `glob.glob` unsorted); it
  shows only when another machine's store builds the job. Shell globs are sorted (`LC_ALL=C`),
  outputs' order doesn't matter (manifests are sorted), argument order is in the recipe. Ways,
  cheapest first: (1) copy the inputs for a check run in reversed or shuffled creation order:
  changes btrfs/tmpfs/short XFS directories, not ext4, so unreliable; (2) a FUSE layer over
  the input mounts returning entries reversed or shuffled (Debian's disorderfs, which reprotest
  uses): works on any filesystem, needs FUSE in or beside the sandbox; (3) an LD_PRELOAD
  shuffling `readdir`: light, but static binaries and Go don't see it. If ever: (2).

- **A web viewer for results (todo, mostly UI work).** A browser view of `xin-results/` that
  refreshes a job's outputs as `xin watch` settles them (D-54). A variant is a notebook-like
  scroll view: the outputs of the latest version in graph order, newest results in place.

### Flake issues
Problems with Nix flakes (and Nix evaluation) that xin runs into, with what we know so far.

- **A locked `github:` flake doesn't evaluate offline, even with its source in the store**
  (Nix 2.35; affects restoring an archive, D-106). With no network and an empty fetcher
  cache, `nix eval github:NixOS/nixpkgs/<rev>#hello.drvPath` fails trying to download the
  tarball, with or without `?narHash=…` in the ref, although
  `/nix/store/…-source` with that NAR hash is valid. So does `builtins.fetchTree { type =
  "github"; …; narHash = …; }`. Nix finds the source only through its fetcher cache
  (`~/.cache/nix/fetcher-cache-v*.sqlite`: rev → tree hash → store path), which the
  archivist's todo also hits. **Workaround, tested:** the same source as
  `path:/nix/store/…-source?narHash=…` evaluates offline to the identical `.drv`; the flake's
  locked *inputs* that have a `narHash` are then found in the store without network (a local
  flake with a `github:` nixpkgs input evaluated offline as is, and with `--override-input
  nixpkgs path:…`). So a restore rewrites only the top-level ref. Untested: inputs without a
  `narHash` (`git` inputs locked by `rev` only), and `dir=` inputs, which the archivist saw fail.
- **Import-from-derivation is an evaluation input, not a build input.** A derivation built
  *during* evaluation (`import gen`, `readFile "${gen}/…"`) needn't appear in the result's
  build graph: tested, `final = … "echo ${import gen} > $out"` has no input derivations and
  `nix-store -qR final.drv` doesn't list `gen`; its value is baked into `final.drv` as a
  string. This is how cabal2nix/crate2nix-style generated code works. So D-106's archive
  (the `.drv` graph) can rebuild the result but may lack what *re-evaluating* the flake
  needs. Catching it means watching the evaluation: what Nix builds while evaluating
  (its log), or an evaluation with `allow-import-from-derivation = false` to detect it and
  warn. What the generated code points at (`fetchurl`s) is in the build graph and archived.

## 10. Prior art to borrow from
- **Nix CA derivations (RFC 62):** realisations, resolved derivations, self-reference rewriting
  (which D-9 avoids), and signatures on realisations.
- **Bazel / REAPI:** action cache vs CAS, build without the bytes, Merkle directory digests.
- **Shake, redo:** early cutoff.
- **git:** Merkle trees, plain-file object stores, refs and reflog.
- **pypipegraph2, Snakemake, Nextflow:** the scientific workflow UX, and what users actually iterate on.
- **DVC:** a data CAS next to a VCS, cache placement on shared drives.

---

## 11. Open questions

### Resolved in round 1
- ~~Q-1~~ Nix supplies the toolchains for now, through imports (D-14). Building software is in scope
  long term.
- ~~Q-2~~ Shell scripts come first, and Python callables in forked processes are in scope. Fork hosts are transparent (D-20).
- ~~Q-3~~ Both ingest and pinned external sources are supported (D-18).
- ~~Q-4~~ Anyone with write access may run GC. GC honours all roots (§6.2).
- ~~Q-5~~ Object paths carry no name, and the navigator takes care of readability (D-8).
- ~~Q-9~~ Hashes are the full 256 bits, in lowercase hex.
- ~~Q-6~~ Names are arbitrary bytes; nothing is enforced about encoding or case (§4.3).
- ~~Q-12~~ Conflicts block downstream jobs until acknowledged (D-22).
- ~~Q-13~~ TOFU pins go into a lock file keyed by the unpinned spec (D-23).
- ~~Q-14~~ The history window that keeps outputs alive is activity-based: today, the last day with changes, then the earliest and median build of each of 30 earlier days with changes (D-41).
- ~~Recipe serialization~~ RFC 8785 JSON, b64 for non-UTF-8 bytes, no floats, integers within ±2^53 (D-24).
- ~~Hash prefixes~~ Typed `oh_`/`ih_`/`blob_`/`snap_`/`log_`/`lock_` in values, bare hex in paths (D-25).

### Open
- ~~Q-7~~ A manifest's tree is always a file of its own; no threshold (D-94).
- ~~Q-8~~ No scanning inside compressed outputs for now: too many encodings, and `xin check`
  shows a captured path as a difference (§5.2).
- ~~Q-10~~ Job ids are written or derived from a stable name, never generated; all go under
  `xin.under` (D-95, D-201).
- ~~Q-11~~ Composition is the graph program's: functions, builders, `use`, `under`, `follow`,
  tree mutations, export mapping; why not flakes is written down (D-99).
- ~~Q-15~~ Moot: there are no acknowledgements (D-93).
- ~~Q-16~~ Secrets are opaque inputs known by name, never stored or hashed, only for
  `fetch` (an http header) and `netbuild` (a file in `/run/secrets`), never for `build` (D-97).
- ~~Q-17~~ Out of scope: cluster nodes without systemd/cgroup delegation (a getrusage + affinity
  tier, SLURM integration).
- ~~Q-18~~ No finder of our own: the shells' Tab completion, asking `xin` (D-96).
- **Q-19. Who decides a library's flakes.** `xin.follow` (D-64) rewrites the url of every
  `xin.flake` of a name and nothing else; a flake's own inputs are overridden per flake in
  `xin.flake(…, override_inputs=)` (D-141). `follow` itself is the base composition problem
  again (D-16, D-65): a global switch by name, where the caller can't pick per library and a
  library can't take its flake from the caller (as it can the base, D-203). Open:
  whether a library's flakes should be passed in like its base rather than matched by name.
- ~~Q-20~~ A demanded object that is both on a remote and makeable again is downloaded first
  (D-146).
- ~~Q-21~~ GC keeps the manifests of the objects it collects; `xin store prune` removes those of
  absent objects no kept snapshot needs (D-146).
- ~~Q-22~~ A node whose outputs are known but not here at the version's end is `known` (D-146).
- **Q-23. Where demanded bytes go** (D-146): decided, where their producer is placed (D-43):
  the project store, or the job's `store`, for downloads and remakes alike, so an attached
  store that GC emptied fills again. Implemented (D-146).
- ~~Q-24~~ Placed results are rooted before they are glued, and a root is refreshed under a lock
  glueing takes too (D-152).
- **Q-25. A machine that can't show the CPU a job names** (D-210): its job fails. A virtual machine
  could run it: KVM where only `cpuid_fault` is missing, emulation where features are (slow; QEMU
  has everything up to v3). It would need the store in the guest and the job's limits applied there.

**D-153. A `FAILED` block names the run by its ih** (implemented: `Progress::failed` in
`xin-cli/src/build.rs`, `PathIs::Run` in `xin-cli/src/log.rs`, `show_run` in
`xin-cli/src/job.rs`; the tests
`a_failed_job_shows_the_end_of_its_stderr`,
`a_failed_read_names_its_run_by_ih`; refines D-78, D-145). A job built for a read of the
graph program (`await xin.read_text(a)`) can fail, or give what makes the program fail (a URL
built from its output). Then the program writes no graph and no snapshot (D-145), and
`xin job log a` resolves the job id through the snapshots: it shows the run the last good
build had, not the one the `FAILED` block was about.
- **The header is `<job id> (ih_<12 hex>)`, and its commands take the ih:** `xin job log
  ih_… --stdout`/`--stderr`, `xin job show ih_…`, `xin job enter ih_…`. Each finds exactly the
  run that failed, in a snapshot or not. A block without an ih (nothing ran: a nix node, an
  input that failed to resolve) keeps the job id.
- **A job built for the program names its ih too:** `built     a (ih_…)  <outputs>  <time>`,
  for the builds for reads and for the editors (the build's own lines don't: a snapshot has
  them). A job that builds fine but gives what makes the program fail (B's URL from A's
  output) gets no `FAILED` block: this line is where its ih is. (A note under the program's
  traceback listing what its reads ran was tried and dropped: it only repeated these lines,
  and confused more than it helped.)
- **`xin job show ih_…` of a run no snapshot has** shows it from its latest run record: the job
  id, `failed: <status>` or `built`, its outputs and kept attempt; state says `in no snapshot:
  built for the graph program's reads`, and there is no trace, exports or producers of its
  inputs (they come from a snapshot's graph). `--json` has `"snapshot": null`. `xin job
  history ih_…` says it is in no snapshot and points at `xin job log`.
- **Not done: a snapshot for a program that failed**, so that the job id would find the run.
  Its graph would be partial (what the program declared before it failed): HEAD would be a
  graph that isn't the project, and GC, `snapshot diff`, `check` and the "same output as
  before" comparison would each need a rule for it (keep what its reads made, or nothing: then
  GC can collect the output being debugged). And it would fix only the jobs the program
  reached: a job declared after the failure would still be found, by its id, as the last full
  build had it, as unaware of the new program as before. Only the build knows the new ihs, so
  the build says them.

**D-154. A fetch whose content was known reports `cached`** (implemented: the `Fetched` line
in `xin-cli/src/build.rs`; the test
`checks_cover_placed_jobs_and_on_request_fetches_and_netbuilds`; refines D-42, D-147). A
build's line for a fetch node said `fetched` whether it downloaded or found its content
already known: in the project store, glued in from an attached store, or from a remote. A job found the same way says `cached`, so a fetch from a
secondary store read as different work from a job from the same store. Now a fetch whose
content was known (`How::Cached`) says `cached`, with where it was in parentheses as before
(`in store`, `from store s`, `from remote s`); `fetched` means a download from upstream.
Only the build's output changes: a snapshot still records the job's state as `fetched`, which
`xin job`, prune and the leaf checks key on.

**D-155. The end of the builds for reads is a header** (implemented: `run_program_loaded` in
`xin-cli/src/program.rs`; the test `reads_are_answered_as_their_jobs_finish` in
`xin-cli/tests/program.rs`; refines D-139). After a program's IFD rounds, `xin build` and
`xin watch` printed only a dim, indented `waited …s for reads, of …s for the program` before
the build's own lines, so where the rounds ended and the actual run began was hard to see,
the more so as the build lists the read jobs again as `cached`. That line is now a header
after a blank line, `--- IFD done: waited …s for reads, of …s for the program`, like the
`--- IFD: building …` lines that open each round and the `--- graph done:` that ends the
build. A program without reads prints nothing, as before.

**D-156. The implicit `default` export leaves out ingests and references** (implemented:
`Graph::target` in `xin-graph/src/format.rs`, its test `exports_and_targets`; refines D-61).
Without a `default` export, a build exported every node nothing depends on, data nodes
included. A program that only looks at a folder, `xin.ls(xin.reference("data/run7"))`, so
built the reference: it hashed every file in the folder to pin it, though the `ls` was
answered from the folder itself without a build (D-139), and all the program wanted was the
names. An unused ingest was copied into the store the same way. Neither earns its place in
`results/`: the data is the project's own and already where the user put it. So the implicit
export leaves out ingest and reference nodes. Fetches stay, as a download is something the
project doesn't have yet. Named as a target (`xin build data/run7`), or exported, a data node
is built as before.

**D-158. `xin job show` names a running build its entry may not be** (implemented:
`unfinished_with` and `warn_unfinished` in `xin-cli/src/snapshot.rs`, used by `entry` and
`enter` in `xin-cli/src/job.rs` and `find` in `xin-cli/src/log.rs`; the test
`a_running_build_is_named_when_an_older_entry_is_shown`). A build writes its jobs' entries
when it ends (D-53), so while one runs, `xin job show`, `job log` and `job enter` of a job
show its entry in an earlier build: a job that hadn't succeeded showed as `superseded` or
`failed` there, perhaps with inputs no longer the ones it runs with. Now a newer build with
no result yet (still running, or killed: the history can't tell them apart) whose graph has
the job gets a warning on stderr. It names that build and the one shown, and the state there.
It is left out when the entry succeeded and the job and everything it depends on have the
same recipe in both graphs (the files an ingest names aren't compared). A job in no finished
build is said to be in the unfinished one, not "built yet?". With a snapshot given (`--snapshot`) nothing
is said. Not done: recording the running build's jobs as they go, so `job show` could
show the job as it runs; the warning was enough for now.

**D-157. A job's recipe is in `d/` once its IH is known** (implemented: `look_up` in
`xin-graph/src/eval/engine.rs`, `put_recipe` in `xin-graph/src/eval/lookup.rs`; checked by
the simulator's `check` for every status of every version; refines D-24, D-53). `d/` got a
recipe when the job ran or a hit was found elsewhere. A job looked up but not run, because it
was superseded or interrupted while it was queued, or it failed waiting for an input, left a
snapshot entry with an IH whose recipe was nowhere. So `xin job show` of a job that hadn't
succeeded yet, the latest finished snapshot naming it so, said "its recipe ih_… is not in
this store", and could not show its inputs, also while the job ran in the current build.
Now each wave writes the recipes of its jobs before the lookup (after netbuilds are pinned,
so a pinned one's identity is written, D-83), skipped in a dry run (D-147). It costs a stat
per job looked up; a recipe already there is not written again.

**D-159. `xin lock adopt`: data the user supplies as a netbuild's output** (implemented:
`adopt_netbuild` in `xin-graph/src/adopt.rs`, `adopt` in `xin-cli/src/lock.rs`; the tests
`adopted_data_is_the_netbuilds_result_and_pin`, `adopted_data_replaces_a_netbuilds_pin`;
refines D-83, D-23). A source that served damaged data (an S3 error page in the middle of a
gzip) got that data pinned, and can't serve it again: the netbuild doesn't reproduce until the
source is fixed. Repairing the data downstream (a patch job) keeps both copies, and leaves the
netbuild pinned to what is wrong; rewriting the object in place breaks its OH (D-7) and keeps
every result made from the damaged data, as their IHs don't change. Since a netbuild is
identified by its output (D-83), its result needs no run:
- **`xin lock adopt <job> <path>`** takes a directory, laid out as the netbuild's output (its
  script writes into it, so every netbuild's output is one); a file is refused, since as a
  single-file object it would break its users' paths (`$in_n/<name>`) and no later run could
  match it. It ingests the path (a reflink where the file system can), writes the identity `{v, kind: netbuild, outputs: {out}}` to `d/`,
  an execution record, and the claim under that IH; then pins the OH for the netbuild's recipe
  hash. The next build finds the result like any pinned netbuild's: nothing runs, and what used
  the old output builds again (new input OH).
- **The record says what it is:** `status: adopted`, `detail` the absolute source path,
  `replaces` the old pin (or `null`), `recipe` the lock key's recipe hash, and no logs.
  `xin job log` and `job show` show it as a run's status; `xin check` counts only `ok` runs as
  agreeing, so an adopted result is never evidence that the netbuild reproduces, and a check
  still runs it against the pin (D-93). History pruning keeps it as it keeps successful runs.
- **Which lock entry:** the recipe the job's latest build ran without a pin (its entry's IH is the
  recipe hash, D-83), else the netbuild pin that entry lists (D-100), else the one netbuild pin whose
  `used_by` names it (several: an error, build first). The unpinned recipe comes first because the
  pins of earlier recipes stay in the lock and name the job too (and `xin watch` lists those of all
  its versions): the data would replace an earlier recipe's pin, and the new one stay unpinned.
  A netbuild the graph pins (`drv.oh`) gets
  the result but no lock entry: the message gives the `oh=` to write, since the program can't be
  rewritten (D-23).
- **Only netbuilds, for now.** A URL fetch could be adopted the same way: its pin is the
  SHA-256 of the download and its identity names no URL, so the repaired download would be
  hashed, unpacked as the fetcher does (`unpack`, `strip`), claimed under that identity and
  pinned; a later download from a fixed server then matches. Not implemented yet. A git fetch
  can't be: its pin is a commit, which names its own content. A placed netbuild (`meta.store`,
  D-43) is refused for now.
- **Not rooted until a build uses it:** the object is a copied ingest no snapshot names, which
  GC removes while its source still holds it. The message says to build next; adopting again
  is idempotent (a second adoption of the current pin writes nothing).
- Not: removing the old output (`xin store forget` does, the message names it), adopting into
  remotes (push does that like any result).

**D-160. A store ignores itself in git and jj** (implemented: `Store::init` in
`xin-store/src/store.rs`; the test `init_and_open`). A project's own store sits in `.xin/`,
which ignores itself (D-66), but `xin store init <dir>` makes a store anywhere, often next to
a project in its repository (a shared store for a group's checkouts). There git saw its objects
as new files and jj's working-copy snapshot took them in, gigabytes of them. `init` writes
`.gitignore` with `*` in the store root, before the header, with the store's file mode (D-42).
Stores made before this have none: add it by hand. Not a format change: nothing reads it.

**D-161. A secret's value may be written into `secrets.toml`** (refines D-97; implemented:
`Source::Value` in `xin-sandbox/src/secrets.rs`; the test `config_has_one_source_per_secret`).
D-97 took values only from elsewhere (an environment variable, a file, a command), so that
`secrets.toml` would say where secrets are and hold none. That was assumed, never argued, and
what was built since undoes it: `secrets.toml` must be the user's own and mode 0600 or 0400,
exactly as a `file` source must, so `[x] file = "~/x.token"` guards the value no better than
the value written in `secrets.toml` itself, and only adds a second file to make and `chmod`.
- `[name] value = "…"`, a TOML string, as one more source; still exactly one per secret.
- Taken as written: no trailing newline is dropped (a TOML string ends where it says).
- Everything else holds as for any source: resolved only when a job runs, at least 6 bytes,
  redacted from logs, refused in outputs. A password manager (`command`) stays the advice for
  values that should be encrypted at rest.

**D-162. `xin.here`: a path relative to the file it is written in** (implemented: `here` in
`xin-py/py/xin/__init__.py`, `Here` and `here_of` in `_core.py`; the test
`here_is_next_to_the_code` in `xin-cli/tests/program.rs`). Every path in the graph program is
relative to the project's root (D-137), wherever it is written, so a library could not name
its own files (adapter sequences, helper code) without knowing where it sits, and a library
fetched as a node could not name them at all. Nix resolves `./x` where it is written; that is
what libraries need, so xin has it too, but as an explicit opt-in: root-relative stays the rule.
- **Resolved where it is written, not where the path is used:** `xin.here` takes the file of
  its direct caller (`sys._getframe(1)`). A helper that passes a path on (`def load(p):
  xin.ingest(p)`) doesn't change it; making `xin.ingest` look at its caller would, which is why
  `ingest` itself stays root-relative.
- **In a project file** it is the project's path (`lib/qc.py`: `xin.here("a.fa")` is
  `lib/a.fa`), an `os.PathLike`, which `ingest`, `reference` and `use` take (as they take a
  `pathlib.Path`). With one argument it is also the job id, so it is one node from wherever
  it is used. A path leaving the project needs an id, as any other.
- **In code from a node** (`xin.use(<node>)`, `USED_OUTPUTS`) it is a path in that node's
  output. `xin.ingest`/`xin.reference` of it give `node / sub` (a `SubPath`; the node itself
  for `xin.here()` at the top), no node of their own: the node pins its content already. An id
  given is not used. `xin.use` of it loads that file of the output, whose source came along
  with the node; as a job's input such a `Code` is refused (the job would get the whole
  output). `os.fspath` of it, `export=` and a path leaving the output are errors.
- So a library reads the same in the project (during development, `xin.use("lib/qc")`) and
  fetched (`xin.use(xin.fetch(…))`).
- **A path, not a node:** in text for a job (a script, `args`, `env`, a literal's or
  `build_text`'s text) it is refused (`no_here` in `_core.py`). `str` of it would put a path
  of the project there, which the job doesn't see; the error names `xin.ingest(xin.here(…))`.
- Not checked when declared (unlike D-137): a path in a node's output is only seen by the
  build. The program has only the node's `.py` files.
- `ingest` and `reference` return `Node | Output | SubPath` for a `Here` (`@overload`s keep
  `Node` for everything else); the reference generator shows the implementation's signature.

**D-163. A job sees an ingested or referenced file under its name; an input may be a path
inside an object** (the names: replaced by D-181, `@<name>` is gone; paths inside objects hold; implemented: `Ref::Inside`, `Ref::Named` and `named_path` in
`xin-sandbox/src/exec.rs`, `ExprInput::Inside` in `nix/mod.rs`; `At` and `parse_input_ref` in
`xin-graph/src/format.rs`; `_in_ref` and `name_file` in `xin-py`; the tests
`an_ingested_or_referenced_file_keeps_its_name` in `xin-cli/tests/program.rs`,
`paths_inside_outputs_and_names`). A store object's own name is its hash, so a job got an
ingested file as `…/o/<sh>/<hex>`: Python can't import that, a tool that looks at extensions
can't read it, and it differed from the same file in code from a node (`node / "x.py"`, D-162).
- **The name is the job's, not the object's:** an input `"<job>:<output>@<name>"` (in the recipe
  `"oh_…@<name>"`, `Ref::Named`) is the object, a file, which the sandbox binds once more at
  `o/<sh>/<hex>@<name>/<name>` (beside the objects, which have no `@`; a directory per name, so a file named twice in one job is alone in each): `$in_x`, `$XIN_INPUTS` and
  `args` give that path, alone in its directory. The name is in the recipe, so the IH covers
  everything the job sees.
- **Not a directory object** (what this decision first did, for ingests): a reference is a stub
  symlink to the data where it is, so a directory holding it has no place on disk without a copy
  (and hardlinks of the user's files are out, D-18); and the OH of every file reference, pinned in
  `xin.lock`, would have changed. Named at the job, objects, pins, snapshots, `xin check` and GC
  stay as they were. A Nix expression gets the file (Nix stores a fetched file as `…-source`).
- **Python names every input of an ingest or reference of a file** (`_in_ref`): `{x}` in a
  script, `inputs=`, `args=`, `script=x`, a list of them, a `Code` of a project file
  (`xin.use("lib/x.py")` as a job's input), Nix inputs. It knows a file from the parent's answer
  to `source` (D-137), and names it as the path is written: a link `tool.py -> v3.py` is
  `tool.py`. Nothing of it is in the node, so hand-written graphs keep their meaning. A `.path()`
  into such a node is an error (it is a file). Reads and `xin.use` are served from the project.
- **`name=` on `xin.ingest` and `xin.reference`** names the file otherwise (one path segment;
  a directory is an error). The object is the same, so only the jobs' recipes change. One node
  has one name: the same id declared again under another name is an error, as other fields are
  (`_diff`). Code from a node keeps its name there (`name=` with a `xin.here` into it is an
  error).
- **A path inside an object:** `"<job>:<output>/<path>"` (`"oh_…/<path>"`, `Ref::Inside`): the
  job binds the object and sees that path; Nix gets `(fetchTree {…}).outPath + "/<path>"`. The
  path must be in the object, or the job is refused before it runs. Python doesn't make it yet
  (`.path()` in `inputs=` is still refused, D-123 keeps it for scripts).
- Both only as an input of a build or a Nix expression: not a base nor into a Nix node's output
  (a whole store path). Recipes without them are as before: their hashes hold.
- **Costs:** a job that gets an ingested or referenced file runs once more (its recipe has the
  name now).
- A one-file literal is named the same way (D-85).

**D-165. `xin check <targets>` checks the targets, not what they need** (refines D-93;
implemented: `scope` in `xin-cli/src/check.rs`; the test
`a_later_round_leaves_the_inputs_it_needs_as_checked`). D-93 took the targets as `xin build`
does, with their closure. A build needs its inputs; a check doesn't, as the inputs' results
are there (a cache hit, or rebuilt when forgotten). With the closure, `xin check align/s1` spent
its time and `--budget` on the fetches and references upstream first, since the least checked
go first, and when one of those differed, it never got to the job asked about.
- **Targets are their jobs:** the jobs named, matched by a glob, or listed by an export.
  `--deps` adds what they need, as before. Without targets nothing changes: every job of the
  build. `xin check report` takes `--deps` too, so it reports what a check with the same
  arguments would run.
- **An input that differs still stops a check** of what uses it (D-93's "downstream of a
  difference"): the jobs the targets need, of the kinds checked, are looked at for that,
  though not run.

**D-166. `xin job diff`: how a job's result changed, and how its conflicting results differ**
(refines D-93; implemented: `xin-cli/src/job_diff.rs`; the tests
`job_diff_shows_how_a_job_changed`, `checks_find_what_differs_and_remember_what_was_reproduced`
and the module's own). There are three questions about one job: how its definition changed,
how its outputs changed with it, and how the outputs one recipe gave differ (a conflict). The
first two compare two versions; the second and third compare output trees. `xin check diff`
answered the third only, under `check`, though it is about one job, as `show` and `log` are.
`xin snapshot diff` compares whole builds.
- **`xin job diff <job>`: two versions.** Its latest successful run against the latest
  successful run of another recipe before it (check runs of the same recipe don't count, so
  the default always answers "what changed since the job last changed"). Run numbers pick other
  sides: those of `xin job log <job> --history --list`; one is compared with the latest.
  - *Definition:* the graph node's fields that differ (`drv.inputs.x: "p" → "q"`; a text of
    several lines, a script, as a line diff), from the latest snapshot that has each recipe.
    Inputs are named by job id, so a node can stay the same while an input changes: the inputs
    whose recipe (or a source's content) differs between those snapshots are listed, each with
    its own `xin job diff`. With neither, what the build resolved differs (pins, settings).
  - *Outputs:* per output, the files that differ, from the trees (D-94), and a `diff` or
    `diffoscope` command for the first.
  - An ingest or reference has no runs: its latest two contents the builds read are compared.
- **`--conflict`: the results of one recipe** (the snapshot's, or `--snap`'s). They are lettered:
  A the accepted one (a source's: what the build read), then the others in the order a run
  first gave them, and claims whose runs are recorded elsewhere (D-22's alternates). Each
  lists the runs that gave it, numbered as `xin job log <job>` numbers them, so the logs are
  one command away. A fetch's other content, which a check doesn't keep, is listed by its run.
  - Then each other result against A. Not every pair: that grows with the square and mostly
    repeats.
  - With three or more results, first the files that vary between them, each with the
    results grouped by content (`noise  3 versions: A D | B | C`): what is nondeterministic,
    and what only looks so.
  - `--conflict B C` (letters or run numbers) compares one pair; `--conflict B`, B with A.
- Comparing with a conflict is always asked for (`--conflict`): the default never changes
  meaning with the job's state. `xin check diff` is gone; `xin check` points at
  `xin job diff <job> --conflict`.
- A check reruns no job known to differ (D-93), so in one store a recipe has at most two
  results from checks; more come from other stores' claims (a push, a shared store).

**D-164. An output's file that is a file of an input is a hard link of it; `xin.pick_file`
takes one file out of a node** (implemented: `seal_sharing` and `link_over` in
`xin-store/src/seal.rs`, `Store::shareable` and `commit_from` in `store.rs`, the call in
`xin-sandbox/src/exec.rs`; `pick_file` in `xin-py/py/xin/_write.py`; the tests
`a_job_output_shares_big_files_of_its_inputs`, `pick_file_cuts_off_reruns_and_costs_no_space`;
refines D-7, D-18, D-26, D-28, D-140, D-163). A job
that needs one file of a big output reruns whenever anything else in that output changes: its
recipe names the whole object (`"node:out/a.fq"` too, D-163). A job between them that passes the
file on should cut that off, but only a copy does: a symlink's hash is its target (D-7), which
names the upstream object, so it changes with it, and its reference keeps the whole upstream in
the closure. A copy costs the file's size again; reflinks would make it free but are not
everywhere (ext4 has none; ZFS only with block cloning switched on).
- **At commit, a file of an output whose content and exec bit are those of a file of one of the
  job's direct input objects (inputs and base) becomes a hard link of that file**: it is
  replaced, after it was hashed and scanned (so nothing about the object changes), by a link
  made beside it and renamed over it. Both are sealed files of the same store, with the same
  mode and mtime (D-26), read-only and never changed in place, so sharing the inode is safe;
  the input's file is checked to be so (mode, mtime) before it is linked. The re-ingest of
  D-62 already links unchanged files this way. Removing either object removes one name.
- **Only real objects of the committing store:** not a glue stub (another store, maybe another
  user's file system or owner), not a reference (the user's data: never hard-linked, D-18), not
  a Nix path. A job placed into another store (D-43) links only what is in the target.
- **Only files of at least 64 KiB:** small files cost little, and the most common ones (the
  empty file) would reach a file system's link limit (ext4: 65 000). A link that fails for any
  reason (`EXDEV`, `EMLINK`, `EPERM`) leaves the copy: it is an optimisation, never an error.
- **Where to look:** the trees of the direct input objects (`m/<sh>/<oh>.tree`, D-94), only for files
  of at least 64 KiB, read once per job and only when an output has such a file. Not the
  closure (it can be big, and a file passed on comes from what the job was given), nor the
  whole store (that needs an index by blob, §6.3).
- **Works on every local file system** (hard links are POSIX), unlike reflinks. The job still
  writes the copy first (a hard link from inside the sandbox can't be made: inputs are other
  mounts, `EXDEV`), so the space is needed while the job runs, not after. Where `cp` uses
  `copy_file_range` (coreutils ≥ 9) and the file system can clone, not even then.
- **`xin.pick_file(id, file, name=, base=, export=)`:** a shell job (D-140) that copies one
  file (`node / "a.fq"`, a node or output that is a file) into its output, a directory, as
  `name` (default: the file's last segment), and returns that path (`out / name`). Jobs that
  use it rerun only when that file changes, and the copy costs no space once committed. The
  base needs `sh`, `mkdir`, `cp` and `chmod`, as `build_text`'s.
- **Not:** a symlink whose hash follows its target's content (it would still hold the whole
  upstream in its closure), nor an output that is the file itself (a job's output is a
  directory it writes into).

**D-138. `xin store attach` repairs the result views** (implemented: `repair_views` in
`xin-graph/src/results.rs`, called by `attach` in `xin-cli/src/store/mod.rs`; refines D-42, D-60,
D-73). View links are relative between canonical paths, so those that lead out of the project
(a project store that is a symlink to another disk, a shared store, referenced data elsewhere)
broke when the project moved, and stayed broken after `attach` until the next build of each
export; views that no build writes again (`xin-results@<name>/`) stayed broken.
- **Only broken relative links are touched:** one that resolves is left alone, also when it
  points into a store; absolute links (`/nix/store`) are not the project's to move.
- **A link into a store names its object** (`…/o/<sh>/<hex>`, as `object_of` reads it): the object
  is looked up in the project store, then the attached ones, and linked as a build would link it.
- **A link to referenced data names no object.** The project store's references (`ext/`) record
  each one's absolute path; the link's path without its leading `..` must be the end of exactly
  one of them that exists. Otherwise, or with no such object, the link is left and listed: the
  next build of its export rewrites it.
- Not: re-assembling views from snapshots. It would need the snapshot each view came from
  (`-live` views have none), and would remove links that resolve but whose source can't be
  re-resolved (an in-project reference's stub still names the old path until the next build).


**D-139. Reads are answered as their jobs finish, not by rounds** (implemented: `_check` in
`xin-py/py/xin/__init__.py`, `Parent::serve` in `xin-py/src/lib.rs`, `Rounds::serve_reads` in
`xin-cli/src/build.rs`, `Builds::children` in `xin-cli/src/program.rs`; the tests
`reads_are_answered_as_their_jobs_finish`, `a_failed_build_for_reads_fails_the_program_at_once`,
`builds_for_unawaited_reads_end_with_the_program`; refines D-67, D-74, D-110, D-126). An IFD round answered all the reads asked before the program waited, once
all of them were built: chains gathered side by side moved in lockstep, each step as slow as the
slowest chain's, and a program took the sum over its rounds of each round's slowest job. Now
each read is answered when its own job is done, and the program goes on with it while the rest
build.
- **One IFD build for the whole run of the program.** When the program waits (no task can go
  on), it sends the reads it asked since it last waited (as before: one message, so the builds
  they need are known together). xin adds them to a build that runs while the program does:
  each message is a new version of its graph (D-53): the graph so far (the union of what the
  messages sent: a node read and what it needs can't change, D-67) with the export `xin-ifd`
  of every output asked so far. What runs keeps running; what is done stays done.
- **The program asks for answers.** Sending reads gets no reply; when the program waits it asks
  (`wait`), and xin replies with every answer it has, at once if it has one, else when the
  next job is done. So the pipe stays one request, one reply, as the program sees it: an answer
  never arrives while it waits for code or a `use`. A read of an ingest or a reference needs no
  build and is answered at the next `wait`; so is one of a job already done.
- **A failed job fails the program, at once.** The first job of the IFD build that fails (or
  can't be built: a dependency failed, a pin differs) answers its reads with the failure, and
  stops the build: running jobs are cancelled (as by Ctrl-C) and every other read, waiting or
  asked later, is answered with "stopped: <job> failed". The program ends at the next await, with
  the read's line; it doesn't wait for the rest. Which failure it sees first depends on timing.
- **`xin.use(node)`** waits for its job in the same build: what runs meanwhile goes on, and
  answers that come are kept for the next `wait`.
- **The end of the program ends the build:** jobs still running for reads never awaited are
  cancelled. A stop (Ctrl-C, a save under `xin watch`, D-110) stops it too.
- **Stores and remotes** are opened for the build's first version. A later version naming other
  stores or remotes starts a build of its own once the current one is done (rare: stores are
  declared before reads).
- **`xin eval`** (no supervisor, D-126): each message is built by a child `xin build` of the
  export so far, one after the other, and its reads answered when it ends: the old rounds, with
  the same protocol.
- **Reporting:** `--- IFD: building <jobs>` when reads ask for jobs not asked before, the
  build's failures as before (quiet, D-78), and at the end how long the program waited for
  answers, of its time. There are no round numbers.
- **Answers point into the store:** a job's outputs as its status names them (store objects,
  Nix paths), not the view, which a later version rewrites. `.xin/views/xin-ifd/` is still
  written when a version is done (D-112).
- **Tasks end before `main` does** (implemented: `_run_async` in `xin-py/py/xin/_run.py`). A task
  still running when `main` returns, or one that failed without anyone asking for its error, is an
  error: the nodes it didn't declare would be missing from the graph without a word. A cancelled
  task is fine. So is an error the program looked at (`task.exception()`, `gather(…,
  return_exceptions=True)`).
- Long jobs behind reads are the user's choice: under `xin watch` a save restarts the program
  and its build (D-110), as before.
- Not: sending each read the moment it is asked. The program's own time is short next to the
  builds; sending when it waits keeps one graph check per batch, and the reads of one step go
  together.

**D-140. Text with nodes is written by a job: `build_text`, `Builder.script`, `symlink_join`**
(implemented: `xin-py/py/xin/_write.py`; the tests `build_text_writes_paths_relative_to_the_file`,
`scripts_find_their_interpreter_from_where_they_are`, `symlink_join_merges_trees`; refines D-9,
D-85). A literal can't hold a node (D-85): nothing runs, so there is no path to write. Nix's
`writeText` can, because a store path is absolute and fixed; xin's references are relative
(D-9.2), so a node's path in a file depends on where the file is. These helpers are small jobs
(shell, with a `base`) that write the files in the sandbox, where the paths are known.
- **A node in the text is its path relative to the file it is written into** (D-9.2): for
  `out/etc/x.conf`, `../../../<sh>/<oh>`. The reference scan records it, so the object travels
  with the file (runtime closure) and the path holds in every store and every sandbox. A Nix node
  is its absolute `/nix/store/…` path (D-9.3). A reader that resolves paths against its working
  directory instead of the file's gets them wrong: the docs say so.
- **`xin.build_text(id, text | {path: text}, executable=, base=)`:** the arguments of `literal`.
  In a t-string a node, an output or a `.path()` is a path as above; a one-file literal is its
  file; other values are text (format spec, conversion), and indentation is stripped. A list of
  nodes has no single path: an error. The text may be a file (a node, e.g. an ingested template):
  copied as it is. Not: substituting placeholders in a file at the definition level
  (`replaceVars`); that is the reading job's business, as Nix's `substituteInPlace` is a shell
  helper.
- **`Builder.script(id, text, name=, path=, base=)`:** an executable `bin/<name>` that runs
  `text` with the builder's interpreter (`/bin/sh` for `with_base`), usable in `path=[…]`. A
  shebang can't name an interpreter by a relative path (the kernel resolves it against the
  working directory), so `bin/<name>` is a `/bin/sh` launcher (D-9.4) that finds itself
  (`readlink -f "$0"`), puts `path=`'s tools on `PATH` and runs the interpreter on
  `bin/.<name>-wrapped` (Nix's `wrapProgram` naming). In the script's text a node is an
  expression of its language that resolves the relative path against the script's own location
  (`_xin_p("…")` in Python, `.xin_p("…")` in R, defined at its top). Running it needs
  `readlink` and `dirname` on the caller's `PATH` (any base has them).
- **`xin.symlink_join(id, [nodes] | {place: node}, base=)`** (Nix's `symlinkJoin` and
  `linkFarm`): one tree of relative symlinks. Each node's files are linked at their paths under
  its place (`""`: the root; a list puts all at the root); a file node is linked at its place.
  On a clash the first wins, as on `PATH`. For one `path=` entry holding several tools, or a
  config next to data for a tool that wants one directory.
- **The base needs** `sh`, `printf`, `mkdir`, `cp`, `chmod`, `find`, `sed` and `ln` (busybox
  or coreutils).

**D-141. A flake's own inputs are overridden in `xin.flake`** (implemented: `override_inputs`
in `xin-py/py/xin/_nix.py` and `State.flake` in `_core.py`, `parse_override_inputs` in
`xin-graph/src/format.rs`, `NixSpec::overrides`, `run::installable` and `run::wrapper_flake` in
`xin-sandbox/src/nix/`; the tests `nix_flake_input_overrides`, `flake_input_overrides`; refines
D-35, D-64, D-87; Q-19's first half). A flake pins its inputs in its `flake.lock`, so a
library's `labtools` builds from its own nixpkgs whatever the project's is, and `follow`
(D-64) can't change that: it only rewrites `xin.flake` urls. Nix's answer is
`--override-input` (`inputs.x.inputs.nixpkgs.follows` in a `flake.nix`); per flake, so it
belongs to the flake's declaration, not to `follow`.
- **Python:** `xin.flake(name, url, override_inputs={"nixpkgs": nixpkgs, "utils/nixpkgs":
  "github:…"})`: input path → a url, or a flake declared with `xin.flake` (its url after
  `follow`, so following `nixpkgs` moves `labtools`' nixpkgs too). A flake with overrides of
  its own can't be one (Nix replaces an input by a reference): the error says to write the
  inner path. The overrides are part of the flake's identity: the same url with other
  overrides is another pin, and the several-pins warning counts it.
- **Graph:** `override_inputs: {path: ref}` in a flake `nix` node's `drv`, only with `flake`.
  Paths are `/`-separated input names (`[A-Za-z0-9_-]`).
- **Lock:** the key has the overrides as written (only when there are some: other keys stay);
  the pin has each locked (`nix flake metadata`, as the flake), `overrides: {path: locked
  url}`. A local override makes the node local (re-checked each build; an edit re-pins). Only
  its local parts are read again (`NixSpec::lock`): a remote flake with a local override, or a
  remote override of a local flake, stays as pinned, also when an edit of the other re-pins the
  node (the test `nix_remote_parts_of_a_local_flake_stay_pinned`). A pinned remote node is
  rebuilt from the locked urls.
- **Evaluation:** an attribute is `nix build <locked>#<attr> --override-input <path> <url>`
  (with `--no-update-lock-file`, which Nix allows with overrides). An expression reads the
  flake with `builtins.getFlake`, which takes no overrides and silently ignores the flag, so
  it reads it through a **wrapper flake**: a temporary directory with
  `inputs.target.url = <locked>; inputs.target.inputs.<path…>.url = <locked override>;`, locked
  by `nix flake lock`, then `f = (builtins.getFlake <wrapper, locked>).inputs.target`. Nix
  computes the override and what `follows` it, and `f` is the whole flake as overridden
  (`f.inputs.nixpkgs`, `f.outPath`). D-84 called a wrapper a detour for plain expressions; here
  it is the only way to get Nix's own locking. Not: `nix eval <locked>#. --apply`, which takes
  overrides but gives only the outputs (no `outPath`, `inputs`) and no build.
- **Archive** (D-106): `nix flake archive` and the re-evaluation take the same overrides, so
  the overridden inputs' sources are archived.
- **Not:** overriding a flake's inputs by `follow`. `follow` stays the global switch by name
  (Q-19).

**D-142. Result views are `results/`, `results-<export>/`, `results@<snapshot>/`** (implemented:
`RESULTS_DIR`, `ADHOC_VIEW` in `xin-graph/src/format.rs`, `VIEW_PREFIX` and `is_view_name` in
`xin-graph/src/results.rs`; the test `view_names`; renames D-54, D-55, D-60's views). They were
`xin-results…`: next to `xinfile.py`, `xin.json`, `xin.lock` and `.xin/`, every name in the project
root began with `xin`, and a shell's completion stopped after `xin` each time.
- **Which directories are views:** `results`, and `results-` or `results@` followed by anything.
  Before, every `xin-results*` was one; with the plainer name, a user's own `results_old/` or
  `resultsets/` would have become a GC root (and a view `xin` rewrites), so it no longer matches.
  A user directory `results-<something>/` still does: don't keep one in the project root.
- **`xin init`** ignores `/results/`, `/results-*/`, `/results@*/` (root-anchored, directories
  only) instead of `xin-results*`.
- **No migration:** old `xin-results*/` directories are no longer views (nor GC roots); delete them.
  The next build writes `results/`.

**D-143. GC collects unused ingests that their source still holds** (implemented:
`oh_from_stats` and `Store::ingest_source_holds` in `xin-store/src/ingest.rs`,
`GcReport::ingests_at_source`; the test `gc_deletes_ingests_still_at_their_source`; refines §8's
protection of ingested copies). The protection is for data whose source changed: the copy may be
the last one. A copy whose source is still there and unchanged is no more precious than a fetched
object, and listing it under a warning taught users to ignore the warning.
- **Unchanged** is judged from the ingest stat cache (`cache/ingest/`, D-62) without reading any
  data: the source is walked, every file must have the recorded stat (new files or changed stats
  fail), symlinks are read, and the tree built from the cached hashes must have the dead
  object's OH. Any recorded source path will do.
- **Conservative:** a `touch`, a copy back, a source never ingested into this store's cache (or
  whose stat changed while it was ingested) counts as changed. The object is then kept and
  listed, as before; `--remove-ingested` still deletes it (D-148: not listed; `--prune` deletes it).
- **Output:** `xin store gc` counts the collected ones (`ingested:  N unused object(s) deleted:
  still unchanged at their source`); the warning lists only those whose source changed or is
  gone. (D-148: neither line; only `--prune` counts what it deletes.)

**D-144. A pruned clone can leave out job outputs: what checking a build needs, without the
build's outputs** (implemented: `leave_out` in `Store::pruned_clone`, `xin-store/src/prune.rs`;
`Sources::described` in `xin-store/src/keep.rs`; `xin store pruned-clone --leave-out <kinds>`;
the tests in `xin-cli/tests/prune.rs`; refines D-100, uses D-1). A full pruned clone hands over
the results; one that leaves out outputs hands over the claims, so that someone else can check
them. `xin build` in it reproduces the results (or stops where they don't), with no special
mode: a claim whose outputs aren't in `o/` is not a hit, the job runs, and its outputs are
claimed against the existing claim (D-93's "forgotten inputs are built again, which compares
them too"); a pinned fetch whose object is gone is downloaded again and checked against its pin.
- **`--leave-out <kinds>`**, named as `xin check --include` names them, one question each:
  `builds` (do the jobs reproduce? the reviewer needs CPU), `netbuilds` and `fetches` (do the
  downloads still give their pins? the reviewer needs the network and the sources still up),
  `ingests` and `references` (is the reviewer's copy of the data the one used? below).
  No shorthand for several kinds: each is a different question, so it is spelled out.
- **Left out:** the outputs of the kept jobs whose recipe kind is one of those (`build`, placed
  ones included; `netbuild`; `fetch`), or whose state is `ingested` or `referenced`. Their manifest (with `.tree`) and `p/` entries are copied,
  so `xin job diff --conflict` can name the files that differ, and the claim, recipe, execution record and
  logs as in any pruned clone.
- **Kept:** everything else: ingested data and references unless left out (references as
  references unless `--ingest-references`), `literal` outputs, Nix imports and archives, the snapshot's own objects
  (graph, lock, sources), the lock's pins, and the outputs of kinds not left out. An object that
  is also one of these (an ingest with a job output's bytes) is kept, as is anything a kept
  object references, so the clone still holds every object its objects reference.
- **Refused with a conflict:** if a job whose outputs are left out has a conflict marker, the
  clone's build would stop at it; the job must be made deterministic first. A full clone still
  takes conflicts along.
- **The store's rule is relaxed by one case:** a manifest without its object, which was already
  read as "absent" (`has_object` wants both) and which committing the object again repairs. A
  pruned clone's closure walk follows such an object's references from its manifest; a full
  clone of such a store is refused (by job: "not in this store, only described"), one that
  leaves the same outputs out works. GC leaves the manifests alone.
- **The evidence comes along:** the claim's execution record is the author's run; the
  reviewer's build adds one, so `xin check report` counts every job it ran as reproduced.
- **The data itself** (`--leave-out ingests,references`): the reviewer brings it, put where the
  graph reads it. It has no recipe and no pin, only its OH in the snapshot, and a build can't
  tell other data from the right one: it gives new IHs downstream, built fresh, unclaimed and
  unreported. So such a clone goes with `xin check --include ingests,references`, which checks
  the data and every job built from it in one go:
  - *A check of a source* hashes it again from every file (the stat cache is not used) and
    compares the OH with the snapshot's. Same: it is taken in as a build would (ingested, or the
    reference's stub made), and the check goes on. Other: `DIFFERS`, no conflict (the data can be
    put right), the jobs that use it get no value and are skipped. The new content's manifest is
    written without its object, so `xin job diff --conflict` names the files that differ without copying
    the data in.
  - *Evidence:* records in `x/<ih>/` (`kind: ingest|reference`, `status: ok|mismatch`, `detail:
    {expected, got}`), keyed by the IH of `{v, kind, outputs: {out: oh}}` (as a netbuild's, D-83),
    whose recipe is put in `d/`. The build's own reading counts as the first; only the readings
    since the last mismatch count, in `start_ms` order, so the last decides.
  - *Every time:* asked for, a source is read again whatever its evidence, since data can change
    after it was reproduced. Not by default: reading terabytes is a decision.
  - `--ingest-references` with `--leave-out references` is refused. Leaving out ingests leaves
    out the base too, if it is one: the reviewer's project has it.
- **Not done:** `xin job show` lists a left-out output's path without saying it is absent, and
  `xin snapshot link` says "only on a remote?" for it.

**D-145. A snapshot records the jobs built for the program while it ran** (implemented:
`ProgramBuilds` and `finish_with_view` in `xin-graph/src/snapshot.rs`, `Rounds::hand_builds_to` in
`xin-cli/src/build.rs`; the tests `rounds_write_no_snapshot`,
`jobs_built_for_reads_alone_are_in_the_snapshot`; refines D-102, D-126, D-139). D-126 said the build's
snapshot records every job a round built, as the final graph holds them all. But a snapshot
records what its evaluation visited, which is the target export and what it needs: a job built
only for a read (`await interpreter.version`) or for the editors (`xin.editor(env, …)`: the
lock and the sources behind it), which no export needs, was in the graph, its outputs in the
store, and in no snapshot. `xin job show`, `xin job history` and
`xin snapshot diff` didn't know it, and GC kept it only until the process ended.
- **The builds for reads and for the editors keep what they settle** (`Rounds`): per job its
  first final status, not superseded ones, and the lock keys their jobs used. A read node can't
  change in a run (D-67): a later version (the next batch of reads) or the editors' build that
  finds it cached doesn't replace where it was built. The graph the run then writes gets them
  with its snapshot, and its result records them next to the build's jobs, only those of its
  graph.
- **A job in both is recorded as the program's builds settled it:** that is where it ran
  (built, pinned); the build then found it cached. Its lock keys are the union of both.
- **Every run of the program starts afresh** (`xin watch`, and `xin build` waiting for a broken
  program): what an earlier run's reads built goes to no snapshot.
- **No snapshot, no record:** a program that fails or is stopped (Ctrl-C while it runs) writes
  no graph and so no snapshot, as before; its jobs' runs are in `x/` (D-153: the `FAILED` block
  names them by ih). Ctrl-C once the program is
  done stops the build, whose snapshot records them as above.
- `xin job show` and `xin job history` take what `xin job log` takes: a path into the store,
  `oh_…`, `ih_…` or a bare hex prefix (one that matches nothing is taken as a job id). `job
  show` shows the job as the snapshot it was found in had it, not as its latest version.
- `xin job show` takes a path into the store too, as `xin job history` does. A path to one of
  a snapshot's own objects (its graph, `xin.lock` before or after, a file the program was made
  from) is no error: `job show`, `job history` and `job log` say what it is in `job show`'s
  columns (`object`, `oh`, `is`, `see`: the `xin snapshot show` that prints it).
- **`xin job show` of a leaf** (fetched, written, ingested, referenced, resolved; a failed
  fetch) shows what it has instead of failing for want of a script: state, trace, exports, ih
  and recipe if any, `from` (a fetch's URL, an ingest's path), `nix` (a Nix path), outputs and
  its latest run. `--script` still says it has none.

**D-146. The evaluator's semantics are specified; identity first, bytes on demand** (decided,
implemented; spec:
`docs/resolution-spec.md`; refines D-47, D-50, D-53, D-115). The rules
for waves, tiers, downloads, ephemeral remakes and new versions were spread over many
decisions and barely tested: `lookup.rs`, `engine.rs` and `run.rs` have no unit tests, and
remotes have one integration test.
- **A specification first** (`docs/resolution-spec.md`): the world, a version's state, the
  transitions, and the properties every run must have (safety, liveness, confluence over the
  order of events). Interrupt and drain are out of scope; new versions are in.
- **Then seams and a simulator:** the evaluator reaches the stores, remotes and executors
  through small traits, so a deterministic simulator can run the real engine against a
  scripted world with a seeded order of events. Scenarios written in a small language serve
  both as regression tests and as the fuzzer's input. A model checked by a tool (Quint or
  TLA+) only if the prose shows enough subtle interleavings to justify it.
- **Identity first, bytes on demand:** a node is resolved once its outputs' OHs are known,
  from a realisation in any tier, whether or not its objects are present. Bytes are demanded
  only for wanted outputs and the inputs of nodes that run, each with its closure; a
  demanded object comes from an attached store, a remote, or its producer run again (a
  pinned fetch: downloaded again, checked against its pin). Remakes recurse, so a node known
  without its bytes can come to need them. D-115's ephemeral remakes become the general case;
  `ephemeral` keeps its GC meaning. Pinned fetches get the remote tier. Nix nodes stay eager.
- **A local realisation counts whether or not its objects are here:** outputs GC collected
  don't make a job run again; they are made again (or downloaded) only when demanded.
- **Download before remake** (Q-20): a demanded object a remote announced is downloaded;
  its producer runs again only when no remote has it (or the remote is down).
- **GC keeps manifests** (Q-21): collecting an object removes the object, not its manifest,
  so a collected object's `refs` and sizes stay known and a closure can be planned before
  its bytes arrive. `xin store prune` (D-105) removes the manifests of absent objects that no
  kept snapshot needs. A manifest without its object is what a pruned clone holds already
  (D-144); `has_object` requires both. `xin store forget` (D-92) keeps manifests too;
  `--include-manifests` removes them. A shared store's GC keeps them; only a prune of that
  store removes them.
- **State `known`** (Q-22): a node resolved without its outputs here at the version's end;
  it counts as a success. Snapshots record it.
- **An attached store's realisation counts without its bytes** (spec O-3): after an attached
  store's own GC (which keeps manifests) the node is known, and demanded bytes come from
  the attached store, a remote, or the job run again.
- **Pinned fetches: our stores and remotes before upstream**, also when the bytes are needed
  (spec O-6): upstream bitrots, our remotes keep what we used. Upstream is the last source.
- **A failed download asks the next remote** (spec O-7): when no other remote announced the
  object, the later remotes are asked for its producer's IH, all such IHs of a wave at once;
  the jobs fail (or the producer runs again) only when no remote is left.
- **Wanted** are the jobs the result view links and those nothing evaluated uses, not the
  whole input tree of an export (which made every remote hit in it download). A build is
  *lazy* (its bytes come only on demand) unless it is wanted or a node other than a build
  uses it (a Nix expression reads its input's bytes itself).
- **Remotes are asked on demand:** a demanded object no remote announced is asked for by its
  producer's IH, of the remotes not asked yet, in order (a *probe*: one lookup per remote for
  all such IHs). A known job's realisation here or in an attached store thus still finds its
  bytes on a remote before it runs again.
- **A job made again waits apart from the job itself**, which may wait for its own outputs
  (a wanted job known without them). If the remake's inputs can't be had, what waited for
  its outputs fails.
- **Build lines say `known`** for a hit whose outputs aren't here as it settles, not only at
  the version's end.
- **Pinned fetches ask our remotes before upstream** (O-6): a fetch leaf whose pinned
  content isn't in the project or an attached store asks each remote for its IH and
  downloads the closure from the first that has it, realising the fetch here; upstream
  comes after.
- **A pinned fetch only builds use is lazy** like a build: known from a realisation in the
  project store, an attached store or on a remote (asked by its IH when it is ready), its
  bytes come only when a job that runs needs them: from a remote, else downloaded again
  (our remotes, then upstream, checked against the pin). Its "remake" is that download; it
  then reports `fetched`. Unpinned fetches, wanted ones and those `xin check` checks stay
  eager.
- **Fetches and downloads start last in the evaluator's round**, after lookups, probes and
  remakes have queued theirs: starting them earlier left one queued with nothing running,
  and without fork hosts or an interrupt flag the loop then waited for good.
- **Remakes outlive the version that started them**, as downloads do (D-53): they serve
  whoever waits for their objects, which are content-addressed, so a new version neither
  cancels nor takes them over. The job is reported `built` again by the version whose job
  has the remake's IH. An interrupt still cancels them.
- **A lazy fetch that a down remote hid is a soft miss**, as a build is: it is fetched (our
  remotes first), and the remote shows in the soft misses.
- **Demanded bytes go where their producer is placed** (Q-23, D-43): a placed job's outputs,
  downloaded, go into its store (if we can write there; else the project store) and are
  glued into the project store; made again, they go there as any placed build's do. An
  object that comes in another object's closure goes with that closure. Statuses `cached`,
  `known` and `fetched` carry `into`, the store their bytes are in (or go to), and snapshots
  record that as the job's `store`: before, a remote hit recorded the remote's name there,
  which `xin check` then looked for as an attached store. (A remote hit isn't claimed
  locally, so `xin check` still finds no result for one.) Simulator: `node p <- a in
  shared`, `expect p in shared`, property P-1, `placed-downloads.scn`.
- **Glue stubs in `forget` and GC's trash:** `forget` found referrers among objects with a
  manifest here only, so it removed an object a glued one still referred to; glued objects
  are referrers now. A trashed stub keeps a copy of its manifest here (it lived in the store
  the stub pointed into), as an object of our own keeps its manifest (fuzz seed 2451,
  `forget-glued.scn`).
- **Every job that makes an object is a maker:** jobs with the same outputs make the same
  objects, and one whose remake waits for the object (directly or through other remakes)
  can't make it. Such a maker is passed over for the next; with only one maker, it is
  skipped and the jobs waiting fail. Before, the last one registered was asked, and could
  wait for itself (fuzz seed 2959, `same-object-two-makers.scn`, caught by the stall net).
- **A placed job whose store can't be written to** (read-only for us, or not open): its
  downloaded bytes go to the project store, and the evaluation lists it
  (`Evaluation::unplaced`); `xin build` warns at the top level, naming the store and jobs.
  Simulator: `attach <name> readonly`, `expect unplaced`, `placed-readonly.scn`.
- **Remote hits are claimed locally once their outputs are here** (D-50, D-93): see D-50.
  `remote-hit-claimed.scn`.
- **A stalled loop fails instead of hanging**: when nothing runs, work waits to start and no
  delay will end, no message would ever come. The loop takes one more round (to start what
  was queued late); if that starts nothing, the waiting work fails as a bug in xin, and what
  waits for it fails or is skipped, so the version still ends. The simulator gets no second
  round: there, a late start is itself a bug to report.
- Implemented: all of the above. `Store::trash` keeps the manifest; `trash_with_manifest` is for `forget
  --include-manifests`, an object replaced by glue, and stale references; gluing over a kept
  manifest removes it (a stub reads its manifest from the other store).
- Q-23, placement of demanded bytes: decided and implemented (where their producer is placed).

**D-147. `xin build -n`: what a build would do, without doing it** (implemented:
`xin-graph/src/eval/plan.rs`, `Context::plan`, `xin-cli/src/plan.rs`; the tests
`xin-cli/tests/plan.rs`, and `sim::check_plan` in every simulator run). We can evaluate a
graph (`xin eval`, which writes `xin.json`) and build it, but we can't ask what a build of an
export would take: what is here already, what comes from an attached store, what from a
remote, what has to run. Only part of that can be known. Behind the first job that has to
run, every IH waits for that job's outputs, so the rest is unknown until it runs.
- **`xin build -n [targets…]`** takes the same targets as `xin build`. It reads the graph
  file (`xin.json`, or `--file`) and doesn't run the graph program, as that may build
  (`await xin.read…`). A program newer than its `xin.json` gets a warning: run `xin eval`
  first. `xin watch` and `xin check` have no `-n`.
- **The real evaluator, dry** (`Context::plan`, a `Plan`): the waves, store tiers, trusted keys,
  netbuild pins, demand, probes and remakes are those of `xin build` (D-146), so the plan
  can't drift from what a build does. Only the effects are replaced:
  - a build that misses doesn't run: it is `would run` (`Status::Planned`); what needs it is
    `unknown` (`Status::Unknown`, with the nodes it waits for), not skipped;
  - a demanded object isn't glued, downloaded or made again: the plan records where it would
    come from (`Source`: glue from attached store *name*, download from remote *name* with its
    size, the job run again), and from then on the plan counts it as here
    (`Context::available`), so the evaluation goes on as a build's would. A download brings
    the closure the remote's lookup answer gave. A job run again is assumed to give its known
    outputs (D-93: jobs are deterministic);
  - leaves: ingests are hashed through the stat cache, which isn't written, and their sources
    aren't copied. Literals are hashed and not committed. A reference is hashed and compared
    with its pin. A Nix node is known from its pin (a local flake's source is still asked of
    Nix, which builds nothing for that); unpinned, it is `would resolve`, and what needs it is
    unknown. A pinned fetch is known from a realisation in any tier, as when lazy (D-146);
    else, and when unpinned, it is `would fetch`.
- **Nothing is written**: no store object, glue, recipe, realisation or claim, no lock file,
  no snapshot, no result view, no stat or estimates cache. Remotes are only asked (lookups);
  nothing is downloaded. A project without a store yet is planned against an empty scratch
  store, which is thrown away: `-n` creates no `.xin/store`. Fetch servers' limits (D-121)
  don't apply: no server is asked.
- **Fenced off from writing, so even a bug can't** (`xin-cli/src/fence.rs`): stores are opened
  without a lease (`Store::open_unleased`, `Graph::open_stores_unleased`: no lease, no temp
  roots; writing through them fails), remotes read down marks but write none
  (`Remote::reading_marks_only`), and the dry run runs in a thread that puts Landlock on
  itself first: it and every thread and process it starts can't create, change, remove or
  rename a file. Landlock is per thread: the main thread stays free to remove the scratch
  store after. Allowed: `/dev/null`, and Nix's own cache (`~/.cache/nix`: `nix flake
  metadata` of a local flake). What Nix copies into `/nix/store` goes through its daemon,
  which the fence doesn't cover. A write the fence stops fails the dry run with the path,
  and a hint that it is a bug in xin. Without Landlock (kernel before 5.13, or switched off)
  the dry run warns and goes on. Checked: a write put into the dry run on purpose is refused;
  under strace a dry run opens no file for writing.
- **What it says:** a line per node that would do something (glue, download, run again, run,
  fetch, resolve), and per node that would fail or is blocked by a conflict (D-4: conflicts
  show here too). Then a summary: how many nodes are here, glued from each attached store,
  downloaded from each remote (with bytes), run again, known and not needed, would run (with
  the time they took before, where known), unknown. Remotes that were down are named: what
  they might have had counts as `would run`, as in a build (D-47).
- **Exit code:** 0 when there is nothing to do (everything is here, or known and not
  needed), 1 when a node would fail or is blocked (or skipped), 2 when anything would be done
  (glued, downloaded, ingested or written, run, run again, fetched, resolved). A script can
  then ask "is this export up to date?".
- **Its check** (simulator, `sim::check_plan`): every scenario `run` of one version is
  planned first in the same world. Every object the plan would download from a remote comes
  from that remote, every one it would glue from a store is glued from there; every job it
  says would run (or run again) runs, and a fetch it would fetch is fetched; a node it knows
  settles with the same outputs; one it says fails doesn't succeed. A job that runs although
  the plan didn't say so must be unknown to it, or known without its bytes (what turned out to
  run may need them). What it can't foresee is left out: a remote that goes down or fails a
  download (scripted), and upstream content that changed (the job then fails, and so does
  what needed it). Making the plan ignore remote hits fails the scenarios ("would run, but
  didn't").

**D-148. `xin store gc` deletes only what no snapshot reaches; trimming, pruning and failed
runs are asked for** (implemented: `Snapshots` and `Policy` in `xin-store/src/gc.rs` and
`keep.rs`, `Store::gc_failed`, `xin-cli/src/store/gc.rs`, `prune.rs`, `failed.rs`; the tests
`trim_deletes_the_outputs_of_snapshots_outside_the_window`, `deleting_failed_attempts_needs_yes`;
supersedes D-114, refines D-34, D-41, D-104, D-105, D-143). `xin store gc` deleted the outputs
of every snapshot outside D-41's window, all intermediates of the snapshots inside it but HEAD,
bookmarks and the latest of each target set (D-114), and every failed attempt. `xin store
prune` was a command of its own that asked on a terminal, `--remove-ingested` a flag of gc's,
`--sweep` a mode of gc's. A user couldn't run a GC of what they no longer cared about without
losing something they might.
- **Plain `xin store gc`** deletes what no snapshot in a history reaches: ephemeral outputs
  (D-115), objects of forgotten or pruned snapshots, unused Nix roots, unused ingested data
  still unchanged at its source (D-143). Every snapshot keeps its build closure. Nothing a
  snapshot has is lost, so it needs no confirmation; `-n` says what it would do. Failed attempts
  stay. Ingested data whose source changed or is gone stays too, unmentioned: a changing source
  is how a program evolves, and D-143's warning was noise; so was its count of deleted ingests
  still at their source, which are just objects. `--prune`, which deletes the others, counts
  them in one line.
- **`--trim`**: the snapshots outside the retention window lose their outputs (they keep
  graph, lock and sources, so they can be built again). Inside the window: HEADs, bookmarks,
  snapshots a result view is named after (as for prune), D-41's activity window and D-116's
  rules, or with `--before DATE` the snapshots made since. Three levels, no more: HEAD and
  bookmarks, inside, outside. Every snapshot inside keeps its build closure: D-114's
  targets-only snapshots are gone, as hard to explain.
- **`--prune`**: D-105's prune of the snapshots outside the same window, then the collection
  `--trim` does. Since both use one window, `--prune --trim` is `--prune`. Ingested data whose
  source changed or is gone goes too (it was `--remove-ingested`), also what was unreachable
  before. `--keep-pins` only with it. A dry run of the collection leaves out the graph, lock
  and sources of the snapshots the prune would forget, so it says what the real run does.
- **`--failed`**: what `xin failed gc` does (already its name), which loses `--keep`. In a
  shared store, the user's own attempts.
- **Order:** prune, trim (the collection), failed. They combine; the plain collection always runs.
- **Confirmation:** harmless or specific requests (plain gc, `xin store forget`, `xin store
  sweep`) do it and take `-n`. The others (`--trim`, `--prune`, `--failed`, `xin failed gc`, `xin
  store rm`) default to a dry run and do it with `-y/--yes`; a combination is a dry run if any
  part is. No interactive question. A dry run by default ends with `dry run: nothing was
  deleted; add --yes to do it`; an explicit `-n` wins over `--yes`. `--force` stays only on
  `xin store rm`, for leases.
- **`xin store sweep [-n]`** replaces `xin store gc --sweep`; `xin store prune` and
  `--remove-ingested` are gone, without aliases (as in D-70, D-72).

**D-167. Glueing repoints a stub into a store that moved; store-moved errors say where to
fix it** (implemented: `glue_rooted` and `repoint_stub` in `xin-store/src/shared.rs`,
`open_attached_as` there, `broken_link` in `xin-cli/src/context.rs`; tests
`glueing_repoints_a_stub_into_a_moved_store`, `a_store_link_to_nothing_says_how_to_repair_it`;
refines D-42, D-73, D-138).
- **A build no longer takes a moved store's object for gone.** After a shared store moved and
  its new path was declared, but before `xin store attach`, its objects' stubs in the project
  store dangle. Glueing skipped any oh that already had a stub, so the job was `known … in store
  lab, without its bytes`, although that store had them. Now glueing a closure from `shared`
  points a dangling stub at `shared`, as `repoint_glue` does: the object is content-addressed, so
  any store that has it is a correct target. `xin store attach` is still what re-registers Nix GC
  roots and repairs result views.
- **A declared store that isn't there** is reported once, with no graph file prefix (that file
  may be `.xin-ifd.json`, made from the program). The path is given without `..`, the message says
  whether nothing is there or something that isn't a store, and it says to change the path in
  `xin.store(name, …)` in the program (not in "the graph"), then run `xin store attach`.
- **A project store that is a link to nothing** (`.xin/store` on another disk that moved on, or a
  clone, D-68, moved away from its project) is reported by every command that opens it, `xin store
  attach` included: where the link leads (absolute), whether anything is there, and `ln -sfn
  <new place> .xin/store`, then `xin store attach`. Before, `xin build` called every such link a
  clone's, and `attach` only said `not a xin store (no xin-store.json)`.

**D-168. `xin store mv` moves a store and repairs what leads to it** (implemented: `relocate` in
`xin-store/src/relocate.rs`, `xin-cli/src/store/mv.rs`; tests `a_store_moves_whole`,
`a_store_move_that_cant_finish_leaves_it_where_it_was`,
`a_store_moves_and_a_project_store_leaves_a_link`; refines D-26, D-42, D-68, D-73, D-164).
Moving a store by hand took four or five steps. And the obvious one, `mv` to another
filesystem, copies the store, then fails to delete the read-only original and leaves it half
deleted.
- **`xin store mv [FROM] TO`** (FROM: `--store`, default the project store). TO must not exist,
  and must not be inside the store. The store must be ours alone: the GC lock is taken and
  other leases refuse the move (others that open it meanwhile wait, then find nothing at the
  old path). Our own lease is dropped before the move, so none moves along.
- **One filesystem: `rename`.** Another (`EXDEV`): a copy of regular files, directories and
  symlinks with modes and mtimes, hard links kept as hard links (by (dev, ino)), without the GC
  lock. Every entry must be ours: a copy would make another user's files ours, so a store of
  several users moves to another filesystem only as root, by hand. The copy is checked against
  the original (each entry's kind, mode, size, symlink target, and which entry it is a hard link
  of). Only then is the original removed, its header first, so nothing opens half of it.
  Ctrl-C between files, or any error, removes the copy: the store stays where it was.
- **A project store** (`<root>/.xin/store`) leaves a link to its new place at `.xin/store`
  (absolute). A link at FROM (the store on another disk) is replaced. Moving it back onto its
  link (`xin store mv .xin/store`) removes the link first, and puts it back if the move fails.
  Then `xin store attach` runs in the project and in each clone (`refs/worktrees/*/root`): a
  clone's link that led to the old place, and is ours, is pointed (relative, as `xin snapshot
  clone` makes it) at the new one first.
- **A shared store's** project roots name the projects that use it (path, host, uid, the id of
  the project store or clone). Those of this user on this host are repaired: their glue stubs
  are repointed and their result views repaired. The program is theirs to change, so each is
  listed with "change the path of this store in its `xin.store(…)`". The others are listed with
  that and `xin store attach`. Nix GC roots of the moved store are registered again.
- **GC after a move:** a moved store is in no project, so the result links that keep results
  (D-55) are found from where it is opened: the project's `.xin/store`. A clone's link leads
  straight to the store, which doesn't say where the project is, so `xin store gc` in a clone
  of a moved store is an error that says to run it in the project
  (`a_collection_after_a_move_keeps_what_is_linked`).
- **Not:** searching for a moved store, rewriting programs, or `mv` into an existing directory
  (the new path is the store's own).

**D-169. `x` toggles; `q` in `xin watch`: finish, then exit** (implemented: `Context::exit` and
`Run::drained` in `xin-graph/src/eval/`, `EXIT` in `xin-cli/src/interrupt.rs`, `drain`/`quit` in
`keys.rs`; refines D-122). `x` could not be taken back, and `xin watch` could only be left with
Ctrl-C, which cancels what runs: "build what I have, then stop watching" had no key.
- **`x` toggles.** Pressed again before the version stopped, `--- x off: starting new jobs
  again`, and the version goes on to its end. Once the version was reported drained it stays
  stopped (its snapshot is written): `--- x off: this version has stopped already; the next
  change starts the next one`. The engine remembers that per version (`Run::drained`), so a
  lifted flag never restarts a reported version.
- **`q` (only in `xin watch`) toggles "then exit":** `--- q: finishing this version, then
  exiting (q again: keep watching)`; with `x` on, `finishing the jobs running now, then
  exiting`; when the version is already over, `--- q: exiting`. The evaluation ends once the
  current version is reported, done or drained, instead of waiting for the next. A change seen
  before that is still a new version (D-53): `q` finishes the newest. The status line says `q:
  then exit`; the version's summary ends in `exiting (q)` instead of `watching for changes`.
  While the program doesn't load (`until_loaded`), `q` exits at once. Exit code as for `xin
  build`: 0, 1 when nodes failed, 130 when stopped by `x`. `q` again: `--- q off: watching for
  changes after this version`.
- In `xin build` and `xin check`, `q` is a key that does nothing: they end after the graph anyway.

**D-170. `xin snapshot failed`: the failed jobs of a build, also while it runs** (implemented:
`failed` in `xin-cli/src/snapshot.rs`, `Journal` in `xin-store/src/history.rs`, `Progress::settled`
in `xin-cli/src/build.rs`; the tests `the_failed_jobs_of_a_build_finished_or_running`,
`a_journal_until_the_result`; refines D-53, D-153). A large graph's failures scroll out of the
terminal, and a snapshot's jobs were only known once its result was written (at the end of the
version): what had failed in a build still running could not be asked for at all.
- **A journal per running snapshot:** `s/<sh>/<hex>.journal`. The build appends each job's
  entry (as the result will have it, `job_entry`) the moment it settles: `{"job":…,"entry":…}`,
  one line of canonical JSON each, one `write` with `O_APPEND`, so a reader takes a file still
  being written; the last line for a job wins, a line cut short (xin killed mid-write) is
  skipped. It is a log, not a record, so not pretty JSON (an exception to D-40, as JSON lines
  must be). It is removed once the result is written (`put_snapshot_result`) and by `--prune`;
  a killed build leaves it, so its failures stay findable. Appending costs O(1) per job; a
  file rewritten (throttled) would cost O(n) per write and lag.
- **`xin snapshot failed [SNAPSHOT]`** (alias `errors`; default `HEAD`, which a build advances
  when it starts, so it is the running build): the result's jobs, else the journal's. Lists the
  jobs in state `failed` or `differs` with the short ih of their run (`xin job log <ih>
  --stderr`, `xin job enter <ih>`, D-153) and the first line of why; skipped and blocked jobs
  are only counted. A header says finished or "no result yet (still running, or xin was
  killed)" and how many nodes settled so far. Piped, the table alone is on stdout. `--json`:
  `snapshot`, `finished`, `settled`, `skipped`, `blocked` and `failed` (job id → its entry).
- **Not:** telling "running" from "killed" (that needs a liveness check of the build's
  process), jobs built for the graph program's reads (they settle in a build of their own, with
  no snapshot, D-153), and the journal in `xin snapshot show` (it shows results only).
- **Without a result, nothing is called changed or gone** (`has_result`, `lock_of`; the test
  `a_build_without_a_result_changed_nothing`): `xin snapshot show` gives the lock from before the
  run and says that there is no result, `xin snapshot diff` compares the graph and the lock but
  no jobs, and the `INPUTS` of `xin snapshot list` count against the last build with a result.
  A command that works on "the latest build" takes the latest with a result
  (`latest_with_result`; the test `the_latest_build_is_one_with_a_result`): `xin check`,
  `xin store forget` and `pruned-clone`, completion, "did you mean". `HEAD` stays the latest
  build of all; a command that needs a result says so when given one without.

**D-171. A job's own estimate is read when it is queued, not when the graph arrives**
(implemented: `learn`, `Estimates::load_job` in `xin-graph/src/eval/estimates.rs`,
`build_priority` in `xin-graph/src/eval/engine.rs`; the test
`a_jobs_own_run_is_read_when_asked`; refines D-53). Before reporting anything, each version read
every job's latest result from *all* snapshots in the history, then each such job's execution
records: on a cached 20,000-job graph that took 0.5 s (files in the page cache) to 4.6 s (not),
between the program's end and the first job line, and it grew with each build. Nearly all of it
was for cached jobs, which are never queued, so need no memory reservation; and in a priority a
cached job's last wall time is the wrong figure anyway (it costs nothing now).
- **When a version arrives**, only the groups' runs are read (`cache/estimates/`, one file per
  group): the critical-path priorities start from group estimates.
- **A job's own last run** is kept in `cache/job-estimates/<H(job id)>.json` (memory peak and
  wall time; written after each run, like the group's; derived, deletable) and read once, when
  the job is queued. Its reservation uses it, and its priority swaps the group's wall time for
  its own (not under `xin check`, whose ranks are the priorities). A store from before has no
  such files: its jobs fall back to their groups until they run once.
- **Given up:** exact per-job priorities from the start. A job's own wall time no longer
  reaches the priorities of what comes before it, only its group's; priorities only order the
  queue, so this costs at most some wall time, never a result.

**D-172. `xin job show` and `xin snapshot show` in colour: the frame and the long ids recede** (implemented: `label`,
`faint`, `job`, `state`, `run_status`, `heed`, `trace` in `xin-cli/src/style.rs`; refines D-77,
D-136). Its rows read as a wall of hashes: the 64-digit IH, the recipe's and every input's and
output's store path look like the values that matter.
- **Dim:** the labels, the IH, store paths (recipe, base, inputs, outputs, args that are an
  input's path, a script file), the interpreter (`/bin/sh -e -o pipefail -c`) and the
  `(snapshot …)` after the state.
- **Bold:** the job shown and the job each input, the base or a script file comes from.
- **By role (D-136):** the state (`built`, `cached` green; leaves blue; `failed`, `blocked`
  red; `skipped` yellow) and how the latest run ended (`ok` green, else red); `(not in the
  store)`, a deleted kept attempt and a store that can't be opened yellow.
- **Cyan:** the trace's locations, as in messages (D-77).
- The script's text and the rest stay plain. As everywhere, the text is the same without colour.
- **`xin snapshot show`** the same way: dim labels, ids (`oh_…`, a job's `ih_…` and outputs,
  Nix paths) and hints (`(--graph prints it)`); the snapshot's id with its 8 digits bold, the
  rest dim; `HEAD` and bookmarks bold; each job's id bold and its state by role (also in
  `xin snapshot diff`'s `+`/`-` lines, which share the job line); `(gone)`, `left out` yellow,
  `CONFLICT` red. A blank line parts the head from the jobs, and the sources are one a line,
  the first with the hint, the others below it in the value column.
- **Build lines** (`built     means  af06c01359d3  0.0s`): the hashes on a line's first line
  dim (12 hex digits, `ih_…`, `name=…`, a Nix store path), as `style::status` paints the state;
  the job's id stays as it is, and so do the lines of a `FAILED` block below its first.

**D-173. Tables of jobs are as wide as their ids** (implemented: `id_width`, `id_cell` in
`xin-cli/src/format.rs`, `Cols` in `xin-cli/src/snapshot.rs`; refines D-172). `xin snapshot
show` and `xin snapshot diff` padded job ids to 24 columns: short ids left a gap, longer ones
pushed their line out of the table.
- **The id column is as wide as the longest id.** On a terminal (its width from `TIOCGWINSZ`)
  at most what leaves about 44 columns for the rest of the line (state, IH, one output), and at
  least 16; a longer id is alone on its line, and the rest of it starts on the next, in the
  column. In a pipe there is no cap: one line a job, for `grep` and `awk`.
- **The state column is as wide as the longest state** (`referenced` is 10), and a job without
  an IH (a leaf) leaves its IH cell blank when others have one, so outputs and Nix paths line up.

**D-174. `xin snapshot failed` prints the build's `FAILED` blocks** (implemented: `failed_block`
in `xin-cli/src/build.rs`, `failed` in `xin-cli/src/snapshot.rs`; refines D-170). D-170's table
(job, ih, the first line of why) sent one to `xin job log` for every job to see what had gone
wrong, while the build had already said it.
- **Each failed job's block, as the build printed it**, from the same code: the error, how long
  it ran, where it was declared (the snapshot's declarations), the end of its stderr, its
  stdout, where its outputs are, and the commands (by ih, D-153). A snapshot entry has all of
  it (`why`, `ih`, `record`, `kept`, `wall`). A job that `differs`: its `DIFFERS` line. Skipped
  and blocked jobs are still only counted, in the header.
- **The header** (`build <snap> [HEAD]: …`) goes with the blocks on a terminal, on stderr when
  piped, as before. The tab-separated table is gone: `--json` is for scripts, unchanged.

**D-175. Enter's report says how long each running job is expected to take** (implemented:
`Task::expected` in `xin-graph/src/eval/mod.rs`, `running_report` in `xin-cli/src/statusbar.rs`;
refines D-53, D-107, D-136). The estimates of D-53/D-171 ordered the queue and sized memory
reservations, but a person looking at a long job couldn't tell whether it was nearly done.
- **Each running build: `1:02 of ~3:05`**, its elapsed time and its expected wall time: the
  job's own last run, else the median of its group's runs (the same figure the queue's
  priorities use). It is a guess, hence the `~`; a job past it simply shows more than it.
- **Jobs without an estimate** (fetches, a group's first members) leave the column blank; when
  none has one the report is as before. The status line itself stays as it is: no room.

**D-176. The Python API reference is a page per topic, made from the package** (implemented:
`PAGES` in `docs/gen_reference.py`; `RecipeFields`, `LimitFields`, `RunFields` in
`xin-py/py/xin/_core.py`; `job_options` in `_stubs.py`). It was one page of 10,000 words, where the
job parameters' signature stood eight times and their meaning in one bullet list.
- **An index** with every name and its docstring's first sentence, then one page per topic. So a
  docstring starts with one short sentence, then an example, then the details.
- **Job options are documented once,** on the TypedDicts' fields, grouped by what changing one
  does (rebuilds; a limit; scheduling and storage). The site makes a page with tables of them and
  `build`, `netbuild` and `set` link there; the stubs write them into those docstrings, as a hover
  can't follow a link.
- **Names in backticks are links.** The generator fails on a public name without a page and on a
  parameter or option without documentation.

**D-177. `walltime` is `timeout`** (implemented: `ResourcesRaw` in `xin-graph/src/format.rs`,
`Failure::Timeout` in `xin-sandbox/src/exec.rs`; the tests `a_job_over_its_timeout_fails`,
`an_old_graphs_walltime_is_its_timeout`). `walltime` read like an estimate, all the more as one of
the "hints", but the job is killed. Not `max_walltime`: `memory` and `pids` are maxima too and don't
say so.
- **No alias in the Python API,** as in D-70. The graph parser alone still reads `walltime`:
  snapshots keep their graphs, and `xin job show`, `xin store gc` and pruned clones parse them.
- **The message names the limit:** `timed out after 2h (raise timeout=)`; those about memory say
  `memory=`, as one writes it.
- **The docs call `memory`, `pids` and `timeout` limits,** not hints. They are as unhashed as before.
- An execution record says `timeout_ms` (was `walltime_ms`; nothing reads it).

**D-178. `xin.project` holds what configures the project; `xin` what declares jobs** (implemented:
`py/xin/project.py`, `PUBLIC` in `_stubs.py`, `write_stubs` in `xin-py/src/lib.rs`; the test
`project_settings_are_in_a_module_of_their_own`). `xin` had 61 public names on one level.
- **The rule:** what declares no job and decides something for the whole project is in
  `xin.project`: `store`, `remote`, `follow`, `configure_fetch`, `retention`, `editor`. `flake`
  stays in `xin`: a library pins its own.
- **Not on a builder.** `Builder` has the functions of `xin` (`sh.ingest`), so that a library can
  use the builder alone; `sh.retention` was there only because everything was.
- **No aliases** (as in D-70): `xin.store` is an error that says where it is. Decisions before this
  one use the old names.
- **A stub per public module,** each a package (`.xin/py/xin/project/__init__.pyi`: pyright finds
  no source for an imported `project.pyi` and says so). Their names come from the child, which runs
  the program, so the parent takes only identifiers.

**D-179. `xin.types` holds the types for annotations** (implemented: `py/xin/types.py`; the test
`project_settings_are_in_a_module_of_their_own`). 26 of the 61 names were types and constants, seven
of them about exports (`export`, `exports`, `Export`, `Exports`, `ExportRef`, …).
- **`xin` keeps** what a program makes and names: `Node`, `Output`, `Builder`, `Flake`, `XinError`,
  `CALLER`. The other 20 are in `xin.types` and only there: `xin.Selection` is an error that says so.
- `py/xin/__init__.py` imports them for its annotations only under `TYPE_CHECKING`, else they
  would be names of `xin` at run time.

**D-180. `read_dir` and `read_lines`** (implemented: `py/xin/_io.py`). `ls` and `lines` were the two
readers not called `read_…`.
- **`ls` is `read_dir`,** unchanged.
- **`read_lines(node, path)` is a read like the others,** awaited, instead of `lines(text)`, a helper
  on a string: every use was `xin.lines(await xin.read(…))`. No aliases (as in D-70).

**D-181. An ingested or referenced file is a directory holding it under its name** (replaces
`@<name>` of D-163; implemented: `under_name` and `ingest_named` in `xin-store/src/ingest.rs`,
`place_reference` and `named_reference` in `reference.rs`, `Store::mount`, `copy_content`,
`link_target` and `nix_file` in `store.rs`, `name` of `Node::Ingest` and `Node::Reference` in
`xin-graph/src/format.rs`, `_source` and `_in_ref` in `xin-py`; the tests
`an_ingested_or_referenced_file_keeps_its_name`, `a_file_ingested_under_a_name`,
`a_file_referenced_under_a_name`). With D-163 the object was the bare file `o/<sh>/<hex>`, and only
the sandbox of a job with the input `oh_…@<name>` had a `<hex>@<name>/<name>`. A job that wrote that
path into its output (`build_text`, a config's list of reads) wrote one that existed nowhere else:
not in the store, nor in a job that got only the config, whose closure brings the object, not the
name. Paths between objects have to hold everywhere (§5.2), so the name belongs to the object.
- **The object is the directory `{<name>: file}`**, for ingests and references alike:
  `o/<sh>/<hex>/<name>`, in the store and in every sandbox. The node has the `name` (Python: the
  path's last segment as written, or `name=`), and its users the input `"raw/a:out/a.txt"`
  (`Ref::Inside`). In the graph the name is optional: without it, the bare file, as before.
- **A reference still copies nothing.** D-163 held that such a directory has no place on disk; it
  has: the stub leads (relatively, stores move) to `ext/named/<sh>/<oh>/`, where `<name>` is a
  symlink to the data. A sandbox gets the data itself bound at `<sh>/<hex>/<name>`. What copies or
  hashes an object's content (pruned clones, copies between stores, Nix) takes the data, not the
  link.
- **The pin is the data's hash, not the directory's**, so every pin in `xin.lock` made before holds,
  and another `name=` is no change of the data. The stat caches too are of the source alone. One
  path referenced under two names is two objects; new content removes both.
- **Nix gets just the file**, as before: of an input that is all there is in its object, the file is
  the fetched tree. A whole referenced directory of this kind as an input is an error.
- **An exported ingest or reference of a file** is a directory in the result view
  (`results/raw/a/a.txt`), as every job's output is.
- **Costs:** jobs that get an ingested or referenced file run once more, and ingested files are
  stored once more (the bare ones are garbage once no snapshot has them; on the same file system
  they are hard-linked while they are there). A snapshot whose graph has `@<name>` doesn't parse any
  more: no alias, D-163 was hours old.
- A fetched file followed in D-182.

**D-182. A fetched file is a directory holding it under its name** (refines D-39, D-150, extends
D-181; implemented: `name` of `FetchSpec::Url`, `under_other_name` and `remember_file` in
`xin-sandbox/src/fetch.rs`, `store_renamed` in `xin-store/src/ingest.rs`, `_url_name` in `xin-py`; the
tests `a_fetched_file_keeps_its_name`, `a_file_fetched_under_a_name`). A download used to be the
bare `o/<sh>/<hex>`: its path held everywhere, but tools that go by the suffix (`.fa.gz`) saw none.
- **`name` of a `fetch`** with `unpack` `none` or `decompress` (an error otherwise): the output is
  `{<name>: file}`, and its users name `"dl/a:out/a.txt"`. Without it, the bare file, as before.
- **Python always gives one:** `name=`, else the last segment of the first URL's path (decoded, no
  query; decompressed: without `.gz` and the like, `.tgz` → `.tar`), else the job id's last segment.
  Not from the server (`Content-Disposition`): the name has to be known before the download.
- **The name is in the identity, not in the lock key:** the output differs, the download doesn't.
  Every pin holds.
- **Another name is no download:** a store that has the file bare (from before this) or under another
  name gives it, hard-linked in the same store, copied from an attached one. `cache/fetch/` maps the
  bare file's IH to the last object with it; the bare one is found by its realisation, on remotes
  too. Under another name on a remote only, it is downloaded from its URL.
- **Costs:** jobs that get a fetched file run once more. A mirror put first whose file is called
  otherwise renames the file; `name=` keeps it.

**D-183. `xin snapshot times`: when each job of a build ran and how long it took** (implemented:
`times`, `run_behind` in `xin-cli/src/snapshot.rs`; the test `the_times_of_a_builds_jobs`; refines
D-170). The build's lines say it once and scroll away; `xin job log --list` says it per job.
- **From the execution records**, not the snapshot: its entries have a wall time only for jobs that
  ran, and no start. So nothing new is stored, and builds from before have their times too.
- **A cached job shows the run that made its result** (its last successful run from before the
  build's end), so every job has a time, whichever build made it; STATE tells the two apart. Runs of
  `xin check` and copies between stores made no result and don't count.
- **Jobs without a run** (skipped, blocked, a result from a remote) have empty cells; inputs without
  one are only counted. While a build runs: the jobs settled so far, from its journal.
- **The last one started is at the bottom**, next to the prompt; `--sort took`: the slowest. Piped:
  tab-separated, with seconds as a plain number. `--json` has milliseconds and the run's record.
- **`xin job history` has a TOOK column** by the same rule: the wall time of the run behind each row.
- **Not: the build's whole output again.** The times and `xin snapshot failed` say what one looks
  for in it, and each job's own log is kept (`xin job log`).

**D-184. `xin job log --list` has the runs of every version of a job** (implemented: `log` in
`xin-cli/src/log.rs`; the test `the_log_of_every_version_of_a_job`; refines D-38, D-103). For a job
id it had those of the current IH only, also with `--all`, while `xin job history` showed the others:
one had to know of `--history`.
- **`--list`, `--all` and `--run N` of a job id** cover each IH it had over the snapshots, with one
  numbering, which `xin job diff` takes too. With `--snap`, or for an IH: that version's only.
  `xin job diff --conflict` and `xin check` are about one recipe, so they name its IH.
- **The plain log stays the current version's** (what its result came from), and its lines have no
  run numbers: they would not be the ones `--run` takes, and finding those means reading every
  snapshot of the history. `--history` is left for one thing: the log of the literal last run.

**D-185. `xin job diff` compares two runs, and calls only different outputs a conflict** (implemented:
`diff` in `xin-cli/src/job_diff.rs`; tested in `xin-cli/tests/check.rs`). `xin job diff <job> N` with N
the latest run compared it with itself, and said "their outputs conflict" of any two runs of one recipe.
- **A run against itself is an error** that names the job's other successful runs.
- **One recipe, the same outputs:** it says so. "Conflict" is for different ones.
- **The two times are labelled:** when the job started, and the build it ran in with that one's
  time, which is what `xin job history` shows. In a long build they are hours apart.

**D-186. `xin job diff` takes builds as well as runs** (implemented: `given`, `build_side` in
`xin-cli/src/job_diff.rs`; the test `job_diff_shows_how_a_job_changed`; refines D-166, D-185). What one
has at hand is a snapshot, from `xin job history` or `xin snapshot diff`, not a run number.
- **A snapshot** (`HEAD~n`, a bookmark, a hash prefix) stands for the result the job had in that
  build: built there, cached (the header names the run that made it), or from a remote, which has no
  run here. The definition is read from that very snapshot. One alone is compared with the latest
  build that has a result; ingests and references can be compared so too.
- **A number is a run if the job has that run,** else a snapshot whose hash begins so. The two mix.
- **The same result in both** is said, not an error; a job without a result there (failed, skipped,
  not in it) is one, and so is a build against itself.
- **Between two builds, the hints for changed inputs name the two as well.**
- **`TIME (UTC)` is `BUILD STARTED (UTC)`** in `xin job history` and `xin snapshot list`: beside TOOK
  (D-183), "time" read as the job's.

**D-187. A dict of paths in a script is a labelled input** (refines D-63, D-123; implemented:
`_paths_by_label` in `xin-py/py/xin/_core.py`; the test `a_dict_of_paths_in_a_script`). A script took
a dict of nodes and a list of `.path()`s, but not `{s: n / "Log.final.out" for s, n in aligned.items()}`:
"holds nodes or paths mixed with other values".
- **One labelled input**, `{"s1": "aligned/s1:out/Log.final.out", …}` (a path inside an object,
  D-163), so all that a dict of nodes does holds: a mapping label → path, `{d:labels}`, `$in_d` in
  shell, and a path that isn't in the output is an error before the job runs. Nodes may be among them.
- ~~Not of a Nix node~~ (D-188).
- A list of paths stays as it is (an input per element): its recipes hold.

**D-188. An input may be a path inside a Nix node's store path; a path that isn't there names its job**
(refines D-163, D-181, D-187; implemented: `Ref::InsideNix`, `not_inside` in
`xin-sandbox/src/exec.rs`, `not_inside` in `xin-graph/src/eval/build.rs`; the tests
`a_dict_with_paths_inside_a_nix_node`, `a_dict_of_paths_in_a_script`). `{tool / "bin/x"}` and a list of
such worked, a dict (D-187) didn't: D-163 let an input be a path inside an object only.
- **`"<job>:out/<path>"` of a Nix node:** `"/nix/store/<hash>-<name>/<path>"` in the recipe. The job
  binds the whole store path with its closure, as before. Nix gets `(fetchTree {…}).outPath +
  "/<path>"`. Not a base, as before. Recipes without it are unchanged.
- **Paths that aren't there** are all reported at once, before the job runs, by input, label and job:
  `logs["s1"]: align/s1 has nothing at Log.final.out (oh_…)`; the first ten. A path through a link
  that leads nowhere on this host (into an archived Nix path) can't be judged, and isn't reported.
- **GC and pruned clones** take `oh_…/<path>` in a recipe as naming its object; they skipped it since
  D-163 (the job that made it nearly always kept the object).

**D-189. Commands that only show something open the store without a lease** (refines D-27, D-41,
D-147; implemented: `Ctx::open_to_read`, `Store::open_unleased`; the test
`commands_that_show_leave_no_trace`). `xin job show` listed every shard of `o/`: `Store::open` looks
for our trash there, and deletes it, so showing a job could take as long as removing what a GC left.
- **Which:** `xin job show|log|diff|accessed|history`, `xin snapshot list|show|failed|times|diff`,
  `xin snapshot bookmark` without a name, `xin check report`, `xin failed list`, `xin store
  list|roots`, `xin store locations verify`. The attached stores they read are opened so, too.
- **No lease, no recovery, no waiting:** they write nothing to the store, work while a GC runs, and
  don't make one refuse. Trash and dead leases wait for the next command that writes.
- **The price:** a GC may delete what is being read. The command then fails or says it isn't in the
  store; run again, it is right. `xin snapshot link` keeps its lease: the links it makes are roots.
- **Not dry runs** of commands that write (`xin store gc -n`, …): they open the store as the real run.

**D-190. A job made again that differs from a remote's result is a conflict** (refines D-4, D-115,
D-146; implemented: `differs_from` in `xin-graph/src/eval/engine.rs`, `Store::claimed_elsewhere`;
the scenarios `remake-differs-from-remote`, `remake-differs-from-attached`). A job known only from
a remote, or from an attached store without its bytes, runs again if they can't be had. Our store
had no claim to compare with, so other outputs counted as a new result, and the next run went on
with them.
- **Recorded where the run's claim is:** ours stays the canonical claim, with its run; the other
  tier's is the alternate, and the marker is set. The job is blocked from the next version on, and
  what waited for the old outputs fails in this one, as with any remake that differs.
- **The alternate's objects needn't be here,** nor ever have been: `xin job diff --conflict` lists it
  as claimed, its run recorded elsewhere.
- **A result only looked up isn't claimed** (D-50): dropping a remote's key still forgets it, until a
  rerun here has disagreed with it.

**D-191. A dependency's unreleased fix is carried as a copy in `xin/vendor/`** (refines D-48;
`[patch.crates-io]` in `xin/Cargo.toml`, `xin/vendor/README.md`; no copies at present). First one:
`tiny_http` 0.12.0. Of connections that arrived together, some were queued without a thread, and
got no answer until another client disconnected: `xin`, 60 s later, took the server for stalled.
- **Why a copy:** the fix is one line (upstream's pull request 291, open), and a branch elsewhere
  could disappear. Rejected: a client that closes each connection (slower for many small requests,
  and no help against a long transfer or another client), and another server library.
- **The copy is the published crate plus the fix,** each its own commit, and goes when a release has
  the fix. It is no workspace member, so nothing lints, formats or mutates it; the test is ours, in
  `xin-remote`.
- **`tiny_http`'s copy is gone:** 0.12.1 (2026-12-28) has the fix, and others against clients that
  crash or block a server. We take 0.12.2, which also rejects requests whose body's end is ambiguous
  (CVE-2026-66752, request smuggling: it matters behind a reverse proxy) and line breaks in headers
  (CVE-2026-66753). Rejected: the fork `tiny_http_dh`, which has these fixes too, but by default
  serves at most 64 connections at once and queues the rest, so an open connection again keeps
  another client waiting.

**D-192. `xin store nix verify`: is an archive whole, and is it enough?** (refines D-106; level 1
implemented: `verify` in `xin-sandbox/src/nix/archive.rs`, `Store::check_nix_copy`; the tests
`verify_finds_what_an_archive_lost`, `a_nix_archive_is_checked_against_its_copies`). `archive -n`
only said that an archive record exists. "Do I have everything to rebuild my tools?" is three
questions, each dearer than the one before:
1. **Present and undamaged** (`verify`): for each pin of `xin.lock` (or of the jobs given), every
   path of its archive, closed over the import records, is a copy here whose NAR hash, computed
   from the bytes, is the one Nix recorded; its build log is here. No Nix, no network. Each path is
   read once, however many tools share it.
   - Never answered from `cache/nar/`: that says what the copy was when it was made.
   - Every fault is listed, exit status 1. A job named that has no `nix` pin is an error.
   - It opens the store to read (D-189), so it works on one we can't write.
2. **Enough to evaluate and to start a build** (`--eval`): D-193.
3. **It builds** (`--rebuild`): D-195.
- **`archive` makes an incomplete archive anew.** Import and archive records outlive the objects a GC
  collects, so a pin whose tool had been dead for a while counted as archived with nothing there. It
  is archived only if every copy is here.
- Replacing a damaged copy: D-196.

**D-193. `xin store nix verify --eval`: a tool evaluates from its archive alone** (level 2 of D-192;
implemented: `xin-sandbox/src/nix/offline.rs`, `verify_eval` in `archive.rs`; the tests
`verify_eval_needs_nothing_but_the_archive`, `verify_eval_of_nixpkgs` (ignored: network)).
- **Cut off for real:** the archived sources go into an empty Nix store in a temporary directory
  (`nix store add`: content-addressed, so each must get its path again). Nix runs on it in a bwrap
  without network that has only Nix's own closure and that directory. `--offline` alone isn't
  enough: a `path:` input a lock names, the host's `/nix/store` or its fetcher cache would stand in
  for what the archive lacks. The host's Nix configuration isn't seen either; its experimental
  features are passed on.
- **What it shows:** the pinned node must evaluate to the archived `.drv`. A `.drv`'s name is a hash
  of all that goes into it, so the build graph is then the archived one. Every derivation and plain
  source in it, and every FOD's output, must be in the archive. The FODs' outputs aren't put into the
  temporary store: that they are what Nix had is level 1, which runs first; a node with faults there
  isn't evaluated.
- **The flake is a `path:` reference** to its source (§9, "Flake issues"), and must be told what the
  source doesn't say: `lastModified`, `rev`, `revCount`, `dir`. nixpkgs has the first two in
  `lib.version`; without them it is `19700101.dirty`, and whatever uses that is another derivation.
  The lock's `github:` URL has no `lastModified`, so archives keep these as `source_info`, for the
  flake and each overridden input (locked inputs have theirs in `flake.lock`). An archive without it
  is a fault that `xin store nix archive` mends.
- **Import from derivation is refused** (`allow-import-from-derivation = false`) and reported: what
  is built during evaluation isn't in the build graph, so its inputs aren't archived. Archiving them
  is open.
- **Cost:** `hello` from nixpkgs: 8 s, 500 MB in `TMPDIR`. One store serves all nodes, so a nixpkgs
  they share is put there once.
- Found with it, and fixed: `archive` gave Nix a relative path for an expression's inputs
  (`.xin/store/…`), failed for a `builtins.toFile` node, and never came to add a build log to an older
  archive. An archived path as an expression's input is now read from its copy.

**D-194. `xin store nix restore`: copies go back into a Nix store** (refines D-14, D-106; implemented:
`xin-sandbox/src/nix/restore.rs`, `content.rs`; the tests `restore_puts_an_archive_back_into_nix`,
`restore_nixpkgs` (ignored: network)). For each pin of `xin.lock`: its runtime closure; with
`--all` its whole archive. Into the host's Nix store, or `--to` another.
- **Nix does the checking.** The copies are written as a binary cache in a temporary directory
  (at most about 512 MB, or one path, at a time), and `nix copy` takes them, references first. We
  compute the NAR hash while writing: a damaged copy isn't offered. Rejected: `nix-store --import`,
  whose format carries no signatures; `nix store add`, which can't give a build's output its path.
- **Named by content:** Nix takes such a path from anyone, if the narinfo says how (`CA`). Import
  records don't have it, but it follows from the copy: the name computed from the content as a
  source, a text or a flat fixed output (SHA-256, SHA-512) must be the path's own. So archives made
  before this can be restored, and the derivations needn't be evaluated again.
- **A reference to itself** isn't in our records (D-14), but a signature covers it. It is found as
  Nix finds it, by the path's hash part in its NAR.
- **Unsigned builds** (most environments: `withPackages`, `buildEnv`) are left out by default, with
  whatever refers to them, listed, and the exit status is 1. Two ways on: `--all`, then
  `nix-store --realise` of the derivation; or `--no-check-sigs`, which Nix grants to its trusted
  users only. It isn't the default even for them: whoever wrote the xin store would decide what is
  at that path for everybody on the machine.
- A signature counts by its key's *name* among `trusted-public-keys`; whether it is right, Nix finds
  out, and then the command fails.
- **Roots:** in the host's store a restored tool gets its `roots/nix` link back, which `xin store gc`
  releases like any other. The rest of `--all` has none: Nix may collect it once it is unused.
- Jobs don't need any of this; they mount the copies.
- **Cost:** `hello` from nixpkgs with `--all`, 934 paths, 1.2 GiB: 9 s.

**D-195. `xin store nix verify --rebuild`: a tool builds from its archive alone** (level 3 of D-192;
implemented: `xin-sandbox/src/nix/rebuild.rs`; the tests `verify_rebuild_builds_from_the_archive`,
`verify_rebuild_of_nixpkgs` (ignored: network)).
- **After `--eval`, in the same empty Nix store**, which then has the derivations and plain sources. The
  downloads the build needs are put in from their copies, and `nix-store --realise` does the rest, in
  the bwrap without network of D-193: a download the archive lacked couldn't be made up for.
- **All tools are checked and evaluated before the first is built**: what is missing shows at once, not
  after hours. They share the store, so what they have in common is built once.
- **From scratch.** The archived runtime closure isn't used for building. It would save time and
  hide what is asked: can this be made again? Downloads are used as they are, and what fetched them
  (curl, …) isn't built.
- **Compared:** each path of the pinned path's runtime closure that was built, by NAR hash, with the
  import record. So it shows where a difference comes from: of a tool that is the same itself, only a
  library may differ. A difference isn't a fault and doesn't change the exit status. The question is
  whether the archive is enough, and much of nixpkgs doesn't build to the same bytes twice.
- **Nix's build sandbox inside ours** (`sandbox-fallback = false`: never without): mounting a `/proc` there
  takes one that nothing is mounted over. For root bwrap covers parts of a new one, so root gets the
  host's `/proc`, with all capabilities; other users a new one with their own process IDs.
- The host's `max-jobs` and `cores` hold; the rest of its Nix configuration, remote builders included,
  doesn't. `/dev/kvm` is there if the host has it.
- **Ctrl-C** ends the build and removes the temporary store, for `--eval` too. Nothing is kept for a
  next run. Keeping the store, to go on after a failure, is open.
- **Tried on nixpkgs:** `minimal-bootstrap.tinycc-mes.compiler`, a C compiler from 6 downloads and
  a few hundred bytes of machine code: 163 builds, 10 minutes, identical. Not tried: a tool that needs
  the whole stdenv (`hello`: 442 builds, gcc among them).

**D-196. A damaged copy of a Nix path is replaced by `xin store forget` and `xin store nix archive`**
(refines D-92, D-106, D-192; the test `a_forgotten_copy_comes_back`). No `repair` command: archiving
copies whatever is missing already, so all it took was a way to drop a copy by the name `verify` gives.
- `forget` takes a path in `/nix/store` (the copy of just that path) and a nix node's job id (the
  copy of its output). A path that is only rooted is an error: there is nothing of ours to remove.
- `verify` ends with the commands to run. For a path Nix doesn't have any more it says to try getting
  it first: `forget` can't know whether `archive` will find another, and part of a damaged source
  tree is better than none.
- `verify` prints where a damaged copy is, for `diff -r` with the original. It doesn't name the
  damaged file itself: Nix has one hash for the whole path. Our manifest has the tree, which would tell
  even without an original; not used for that so far.
- **An import record outlives its copy**, and builds must cope. Before, a node whose copy was gone kept
  its `copied` record and couldn't be used, even with the path in `/nix/store`. Now resolving it roots
  it again, and a job's whole runtime closure is looked at before it starts (`ensure_available`): what
  has no copy is rooted if the host has it, or else the error names the path and `archive`. Not on every
  resolve: that would read the records of each tool's closure in each build, also if nothing runs.

**D-197. `impure`: a job with declared holes in its sandbox, run only when asked; no GPUs in
build jobs** (steps 1 and 2 of the order of work below are implemented, the rest proposed; refines D-2, D-30, D-83,
D-108, D-159). Build jobs see no GPU: the sandbox
has bwrap's minimal `/dev` and no driver. It stays so:
- **Results vary.** Many GPU reductions add floats in the order threads arrive, and kernels are chosen
  by GPU model. A result that differs blocks what needs it (D-22), and nothing can be declared
  nondeterministic (D-93).
- **The driver is ambient** (against D-16): CUDA's user-space library must match the host's kernel
  module, and it contains a compiler.
- **Allocation:** devices would need a queue of their own (in the one queue, a job that waits for the GPU would hold
  up the CPU jobs behind it that could delay it, D-198) and a machine-wide lock (admission is per process); a cgroup can't limit NVIDIA's memory.
- A tool that finds no GPU often falls back to the CPU without failing: the user docs should say so.

What a build job can't do is an **`impure`** node: the escape hatch, visible as such. xin guarantees
which inputs a result was filed under, not that it can be made again.
- **Declared like a netbuild:** `sh.impure(id, script=…, inputs, path, env, salt, resources)`, one
  output, `out`. No `ephemeral` (it can't be made again on demand), no placement at first (as D-159).
- **Identity: a netbuild's scheme** (D-83), with `kind: impure`. R, the hash of the recipe with its
  resolved inputs, is the lock key; the pin is `{oh}`; the IH is the hash of the expected output.
  Changed inputs are another R without a pin, so an old result can't be used for them; undoing the
  change finds the old pin.
- **A result belongs to an R, never to a job id.** A run fixes its R when it starts and pins under it,
  whatever the graph says by then.

**"The host" is the machine the job runs on,** which may be a worker (D-211): often only that one has the
GPU. `host_paths`, `devices`, `host_env` and `info` are resolved there, and the record says what they came
to there. Later, a worker says which devices it has, so that `xin run` can choose one without the program naming
it. The result is brought home at once. If the connection is lost first, the job goes on and the worker keeps
its result, which can't be made again on demand, for the next `xin run` (D-211).

**The holes.** The sandbox is a build's (D-31), with its limits (D-32), layout, capture scan and `xin
job enter`, plus what the job declares. All of it is in `meta`, unhashed (which GPU was used doesn't
change what the job is), and what it came to on this host goes into the execution record. The
job's author declares it, often a library: xinkit knows CUDA, xin knows no vendor.
- **`host_paths`**: absolute paths of the host, or globs (`/dev/nvidia*`, `/run/opengl-driver`). The
  program can't look at the host (D-75), so xin expands them when the job starts. Device nodes
  are bound as devices (`--dev-bind`: a plain bind is `nodev`), the rest read-only. A path that
  leads into `/nix/store` brings the closure of what it leads to. A pattern without a match is an
  error, so there is no quiet fallback to the CPU. A path that would hide the sandbox's own (`/`,
  `/etc`, `/tmp`, `/proc`, `/xin-…`) is refused.
- **`devices`**: names of the Container Device Interface (CDI), `vendor/class` or
  `vendor/class=device` (`nvidia.com/gpu`). The vendor's tool describes each device in a file in
  `/etc/cdi` or `/var/run/cdi`: device nodes, mounts and variables, for the device and for all of
  its kind. So the list of driver files is the vendor's, on every distribution, and needs
  no pattern of ours. Without `=device`: all of them, unless the caller picks some
  (`--device nvidia.com/gpu=1`); only those are bound, which holds where a variable is just a request.
  - **JSON files only at first.** NixOS writes one (`hardware.nvidia-container-toolkit.enable`:
    `/run/cdi/nvidia-container-toolkit.json`, with `/run/opengl-driver` and the driver among its
    mounts). `nvidia-ctk cdi generate --format json` makes one elsewhere. A YAML file that has the
    device is named in the error, with that command.
  - **Hooks aren't run** (programs of the host, for a container runtime: `ldconfig`'s cache,
    links); the record says which were left out. Tools from nixpkgs look in
    `/run/opengl-driver/lib` and need none. Others may need `LD_LIBRARY_PATH`.
- **`host_env`**: names of variables passed from the caller's environment, if set. Their values are
  recorded, so they are not for secrets. What should change the identity belongs in `env`.
- **`network=True`**: the host's network, as a netbuild has it (a license server).
- **`info`**: a command run in the same sandbox before the script, its output recorded (`cat
  /proc/driver/nvidia/version …`). Not on the host: a library could run anything there. If it fails,
  that is a warning.
- **Rejected: running on the host without a sandbox.** Nothing a GPU needs asks for it, a script could
  use undeclared files, and only the sandbox makes the limits hold. What doesn't fit into a
  local sandbox (a cluster, an instrument) is run elsewhere and adopted.

**When it runs: only if the command line names it.** `xin build --run <glob>` and `xin watch --run
<glob>` (repeatable). A program can't ask for it, nor can a setting: a library's job could
declare `/home`, a run may take hours, and xin doesn't know who else uses the GPU. xin prints each
run's holes: `runs  gpu/hits  with: /dev/nvidia0 /dev/nvidiactl … /run/opengl-driver`.
- One impure job at a time per xin and machine (D-211), beside builds: its `resources` count for admission as a build's
  do. One run per R in a store (a lock in `cache/running/`): for a second xin the job waits, and it says which
  process runs it.
- **Under `xin watch`**, a change of its inputs cancels it, like any job (D-53).
- **`xin run <job|glob>…`** is `xin build <those> --run <those>`, for a run beside an `xin watch`,
  which doesn't cancel it: watch says that a run for older inputs is going on. If the graph
  wants another R at the end, `xin run` says that the job still waits.

**`xin job impure [<job|glob>…]` says what they would do,** so that a person or a script can decide
what to name. It runs nothing and builds nothing; without arguments it lists all of the graph's.
- **For each:** its state (waiting, pinned, running), where the program declares it (the project's file, or
  the library's), its script, `resources`, `host_env` (names, and which are set here), `network` and `info`;
  each `host_paths` pattern and each of `devices` as declared, and what it comes to on this host, or
  that nothing matches; when it last ran, where and for how long. A line per job, everything
  with `-v`.
- **`--json`** gives the same as JSON (`Value::pretty`, D-40), for a policy of one's own: "only `/dev/nvidia*`
  and no network", say. xin has no policy language: the script picks the ids and passes them to `--run`.
- **A decision holds for what was inspected.** The program may change between looking and running, and R
  doesn't cover the holes (they are unhashed). So each job has a **grant**, the hash of its recipe as the
  graph has it (inputs by name: known before they are built, and the same when only data changes) and of its
  declared holes. `--run <job>@<grant>` runs it only if that is still its grant; else it waits, and
  xin says that it changed since. A plain id or glob takes the job as it is.
- **A script from a file is in the grant by its content** (`script=xin.ingest("run.sh")`): editing it needs a
  new decision, as editing one in the program does. If a job, fetch or Nix node makes the file, there is no
  grant, and the listing says so (built or not: its content isn't the project's to look at). Tools (`path`, `base`) and data stay in by name: an update of
  a tool needs none. So a grant is no protection from a tool, or from code the script takes from
  another input.
- What a pattern comes to isn't in the grant: it differs between hosts, and is printed at each run.

**Not named, and without a pin, it waits** (a new state): `waiting   gpu/hits  (ih_…)  impure: "xin run
'gpu/hits'" runs it here, "xin lock adopt …" takes a result made elsewhere`. What needs it is `held`, as behind
an extern (D-208), not `skipped`, which counts as something wrong; if another input failed, it is skipped. The rest goes on. It holds no CPUs, memory or
task, and `xin watch` counts it as settled. The status line and the summary count it apart from failures.
- With a pin, it is looked up like a netbuild (stores, remotes). Pinned, but its bytes are nowhere: that
  matters only once a job that runs needs them. Until then it is `known`, like any result; then it
  waits, and says that the pinned result is gone. Naming it doesn't run it then, since another run may give
  other bytes than the pin: `xin lock update`, then `xin run`. The same if an ephemeral job has to be made again from it.
- **The program can't read one** (revised: step 1 let it, once there was a pin). A read (D-67) or `xin.use`
  of an impure job, or of anything built from one, is an error, pinned or not. Else there would be no graph until
  somebody ran the job, and nothing in it to name, inspect or grant; it needed its own ways to
  adopt, to wake `xin watch` and to end a build, for little use. A job reads the result instead.
- **`xin lock adopt ih_…`** (also a prefix) says for which inputs a result is when the graph has moved on, which
  an id can't: `adopt <job>` takes the latest build's R. A nested project's job is adopted by its id (D-205).
- **A first pin wakes `xin watch`.** New lock keys are ignored now (`lock_changes`, D-108), so that
  xin's own pins don't wake it. A new key that is the R of a waiting job, or of a netbuild that failed
  without a pin (the same gap for `xin lock adopt`), counts as a change.

**Again, and elsewhere** (`--again`, `--take` and `--prepare` are not implemented):
- `xin run --again` runs a pinned one. The same bytes: recorded. Others: reported, exit code 1, the
  object is kept and the pin stays; `--take oh_…` pins it. It's no conflict (the IH is the output's)
  and blocks nothing, so this is weaker than D-4, on purpose.
- `xin run <job> --prepare <dir>` writes the sandbox's layout with copies of the inputs, `run.sh` and R,
  and lists the Nix paths needed there. After it ran, `xin lock adopt <job> <dir>` reads R from it.
  `adopt` of a plain directory works as for netbuilds (D-159).
- **`xin check`** never runs one. It lists them as `unverified`, which doesn't change its exit code.
- **GC has no rule for them.** A result no snapshot reaches goes, also one for inputs the user has moved
  on from, as with adopted data. Rejected: rooting what `xin.lock` pins; `gc` only runs when asked.
- **Exit codes,** in a table in the user docs (only the dry run's are documented now):

| Code | `xin build`, `xin run` | `xin build -n` | `xin check` |
|---|---|---|---|
| 0 | all built | nothing to do | all reproduced |
| 1 | something failed, is blocked or isn't its pin, or an error | something would fail or is blocked, or an error | something differs or failed, or an error |
| 2 | bad command line (clap's) | something would be done, or bad command line | bad command line |
| 3 | only waiting for impure jobs | only waiting for impure jobs | – |
| 130 | interrupted, or stopped with `x` | – | interrupted, or stopped with `x` |

  130 wins; else the lowest nonzero one that applies: a failure hides that something waits.
- **Order of work:** (0) try the holes on a real GPU: `tools/gpu_holes.fish`, done (below); (1) the node
  kind, `waiting`, exit code 3, waking `xin watch`, `xin lock adopt`: implemented (below); (2) `--run`, `xin run` and `xin
  job impure`, with `host_paths`, `host_env`, `network`, `info`: implemented (below); (3) `devices`; (4) `--prepare`; (5) `cuda` in xinkit.
- **Step 0's result** (NixOS, RTX 3090, driver 620.73.04 with the open kernel module): in a build's sandbox
  `libcuda` isn't found; with `/dev/nvidia*` bound as devices and `/run/opengl-driver` with its closure, it
  loads, finds the GPU and reports CUDA 13050. The CDI file `/run/cdi/nvidia-container-toolkit.json` is there.
  An old nixpkgs' glibc against this driver (the known limit below) wasn't tried.
- **Step 1 as implemented:** `JobKind` in `xin-sandbox/src/exec.rs` (build, netbuild, impure; the last two are
  identified by their output), `Status::Waiting` in `xin-graph/src/eval`, `Transfers::by_hand` (outputs no run can
  make again), `ONLY_WAITING` in `xin-cli/src/build.rs`, `FileWatch::first_pins` in `watch.rs`, `adoptee_by_recipe` in
  `lock.rs`; tests: `an_impure_job_waits_…` and `a_collected_impure_result_…` in `xin-graph/tests/sim.rs`,
  `an_adopted_result_…` in `xin-cli/tests/watch.rs`, `a_result_is_adopted_for_a_recipe_hash` in `lock.rs`.
- **Step 2 as implemented:** `xin-sandbox/src/holes.rs` (the holes, what they come to, what is refused),
  `Hints::holes` and `run_info` in `exec.rs`, `running.rs` in `xin-store` (the lock per R), `Impure` in
  `xin-graph/src/eval` (`before_run` in `build.rs` reads `xin.lock` again under the lock), `xin-cli/src/impure.rs`
  (`--run`, grants, the listing). A run's pin is saved when it ends, not with the build's others: a build stopped
  later doesn't lose it. Tests: `impure_jobs_get_what_they_declare` in `xin-sandbox/tests/build.rs`,
  `an_impure_job_runs_…` in `xin-graph/tests/sim.rs`, `xin-cli/tests/impure.rs`,
  `a_program_reads_nothing_from_impure_jobs` in `program.rs`.
- **Known limit:** an output that names the host's driver by its store path isn't tracked: the driver is no input,
  so nothing keeps that path for it.
- **Known limit:** the host's driver may need a newer glibc than the job's tools bring (an old nixpkgs
  pin). No sandbox setting helps; a newer pin does.
- **Rejected:** a netbuild that always fails, plus `adopt` (it works, but says "failed" and claims a
  network it doesn't use); ingesting results made by hand (each project would have to write its own
  check that they fit the inputs).

**D-198. A job overtakes the head of the queue only where it can't delay it** (refines D-46;
implemented: `Admission::try_overtake` in `sched.rs`, `Engine::admit`). With an `"all"` job running
and another at the head, no single-CPU job started, though one may run beside either; likewise the
last CPU stayed idle when both take n-1.
- **The rule:** some running jobs block the head each by itself (it wouldn't fit beside that one
  alone), so it can't start before all of these have ended. A job behind the head starts if it fits
  now and the head will fit beside it and the other running jobs once the blockers are gone. Then
  the head starts as early as it would have. It needs no estimates of how long jobs take.
- **So:** one single-CPU job passes an `"all"` head while another `"all"` job runs; nothing passes an
  `"exclusive"` head or an OOM retry (D-51), nor a big job that waits for several small ones to end.
- **Memory** follows the same rule, with what fork hosts hold now (D-91). **Servers:** a netbuild
  doesn't overtake a head that needs the same server (D-121).
- **Rejected:** letting jobs pass while the head fits beside all that overtook it. Behind many small
  jobs, new ones would then take each CPU that is freed, and the head would wait for nearly all
  the old ones instead of the first few.

**D-199. `set(path=…)` takes what a build's `path=` takes** (refines D-59, D-63; implemented: `Tool`,
`place_tools` and `State.effective` in `xin-py/py/xin/_core.py`; the test `set_path`). A node in it was a
`TypeError` without a line: only the names of inputs worked.
- **The new list replaces the old one.** Its nodes become inputs; an input only the old `path=` brought
  in goes, one the script or `inputs=` names stays. A builder's own tools stay first, as where the job
  is declared.
- **Two nodes whose ids end the same are two inputs:** `path=[new]` with `new` at `new/samtools`, in a
  job whose script has `{samtools}` from `old/samtools`, replaced the script's input without a word, also
  where the job was declared. The second is now `samtools_2`. Only such jobs get another recipe.

**D-200. Changing what is there: `replace`, `clone`, `set` with a function; no `override=`** (implemented:
`SetOp`, `State.settle`, `State.assemble`, `code_level`, `ReplaceOp`, `State.redirect`, `keeps`,
`replace_warnings` and `State.clone` in `xin-py/py/xin/_core.py`, `_task` in `_run.py`, `Graph::changes`; the
tests `replace`, `set_functions_and_who_wins` and `clone_of_a_job_and_of_a_subtree`; replaces rule 2 of
D-59, refines D-99). D-99 says a project can change any of a library's
jobs. It can overwrite fields, but swapping one tool in one place means restating all of `inputs` by
generated names, `set(env={"X": "1"})` drops the library's `LC_ALL`, and a library's `override=True`
can't be overridden.

Each verb does one thing: `replace` and `set` change jobs, `clone` copies them, and nothing copies
unasked.

*`replace(old, new)`*, of a node and of a selection: `xin.tree["qc/a/**"].replace(samtools, old_samtools)`.
- **It changes the jobs it is called on,** in place: same ids, new recipes, and what uses them sees the new
  result. Every reference to `old` in script, `args`, `path`, `inputs` and `base` becomes one to `new`.
  Input names stay, so the script's text does too.
- A node stands for all its outputs (`old:dev` becomes `new:dev`), an output (`old.out("dev")`) for itself.
- **It is resolved with the graph,** after every `set`, and all at once: with A→B and B→C, a job that
  used A uses B. `new` and what it needs are left alone, so `new` may wrap `old` (Nix's `prev`).
- **It stops at the jobs it matches.** If one still gets `old` inside a tool that isn't matched (a shared
  `/tools/env` with samtools in it), that is a warning naming the way there. Not a private copy of
  `/tools/env`: it would need an id nobody chose, and hide a rebuild. A tool is what is on the job's
  `path` or its base, and what it holds is taken to be its inputs, but for its own `path` and base:
  the graph doesn't know what an output refers to. Data made with `old` (a BAM from an unmatched
  `align/`) is meant to stay, so an environment used only in the script (`{env}/bin/x`) isn't noticed.
- Paths inside a node stay (`old / "bin/x"` is then `new`'s), but for the file an ingest or a fetch is
  of (D-181), which becomes the new one's.
- **Of two replacements of one reference,** a job by its id wins over a glob, then an output over its whole
  node; else two different ones are an error. Before all that, the levels below.
- Errors: no matched job uses `old`; a matched job was read already (rule 3 of D-59).

*`clone(id)`*, of a node: `count.clone("count_old")`; of a subtree: `xin.tree["qc/a/**"].clone("qc/a_old")`.
- **A copy of the declaration as it is now,** with the `set`s and `replace`s made so far. Later changes to the
  original don't reach it, and those already in it aren't applied again, even if their glob matches the new
  id. Later globs match it like any job.
- **Inside a cloned subtree, references go to the clones;** what is outside (reads, tools) is shared. The
  pattern is `<prefix>/**`, matched when called, unlike `set`'s: a copy has to be of something.
- The id is relative to `under`; a taken one is the usual error. The clone is in no export, is in the
  original's `group`, and may be changed though the original was read.
- It gives a plain `Node`: a subclass's attributes (xinkit's `env.packages`) would describe the original.
- It starts from what the original is after `set` and `replace`: a function given to the clone's `set` gets the
  original's changed `env`, `inputs` and `path`, and a new script runs with the replaced interpreter.
- `xin job show` lists the original's changes for the clone too; errors name where the original was declared.
- With a function that declares the jobs, calling it again under another prefix is as good. `clone` is for
  when there is none: the library's author needn't have thought of it.

*`set` with a function:* `job.set(env=lambda old: old | {"X": "1"})`.
- It gets the value so far and returns the new one; run when the graph is resolved, maybe more than once.
  Not given: an empty `env`, `inputs` or `path`, `None` for others. Returning `None` for a value is an error:
  `old.update(…)` without a `return` would drop them all, what functions are there to prevent.
- It may declare nodes (a catalog's `tool("pigz")`; absolute ids, as no `under` is around it any more), but
  not `set` or `replace`.
- Nodes are equal if their ids are, so that `[t for t in old if t != samtools]` works.
- `old` is what a declaration would take, not what the graph has: nodes, not reference strings; without the
  inputs and variables made from the script, and without the builder's own tools.
- Not for `script` and `args`: they are rendered from templates. `replace` changes the nodes in them.
- A plain `set(inputs=…)` or `set(env=…)` replaces what `inputs=` or `env=` gave, and also leaves alone what
  the script and `path=` brought in. An input or variable under a name the script uses takes its place.

(D-201 changed how `old` is matched. D-203 adds `under` to the order below and makes patterns skip fields that
don't fit.)

*Who wins,* field by field, without `override=`. It asked "are you sure?" of a `set` that is already
explicit, and gave the project no way past a library's. From weak to strong:
1. the declaration;
2. a library's change, then the project's: the outer code wins over what it uses;
3. at the same level, a glob's, then that of one job by id.

- **The level** is how many times the call stack crosses into `xin.use`d code. The project's own helper
  modules count as libraries: a `set` in `xinfile.py` beats one in `lib/setup.py`. A task (`gather`) has lost
  its caller's stack, so it carries where it was started (a task factory). The code that counts is the one
  with the `set` in it: a function of `xinfile.py` called by a library is the project's.
- **A value drops what weaker functions made.** `args` go with the script they came with: a stronger
  `set(script=…)` drops a weaker one's `args`.
- **A tie of two different values is an error with both lines,** unless something stronger decides.
- **Functions** run on the value so far, those of a level and kind after its plain values, in the order
  called. That order isn't fixed between tasks, whose reads are answered as jobs finish (D-139): if two from
  different tasks change the same field, both orders must give the same, else it is an error. So the graph
  never depends on timing, which was rule 2's point.
- Two `replace`s of the same `old` follow the same order.
- **The cost:** a project can change what a library set on purpose, without being told. `xin job show` names the
  lines that gave each changed field (`changed`), from the graph's `changes`: not part of any recipe.
- `override=` becomes an error that says it isn't needed.

**Not:** numeric priorities or a module system (Nix's `mkForce`, `mkOrder`). Functions and dataclasses
configure a library, and many parts contributing to one value is rare in a pipeline.
**Open:** `follow` with a configured package set (D-89), so that a project's overlays reach a library's
nixpkgs (see Q-19).

**D-201. A job id is a label; what is shared is decided by content; no `/`** (replaces rules 2 to 5
of D-95 and D-200's matching by id; implemented: `full_id`, `State.recipe`, `State.kept`, `SetOp.context` in
`xin-py/py/xin/_core.py`, `xin-graph/src/eval/twins.rs`, `format::twins`, `Progress::once` in
`xin-cli/src/build.rs`; tests: `replace` in `xin-cli/tests/program.rs`, `one_recipe_under_several_ids_…`). A job id did five things: tell jobs apart, label
them in logs and history, lay out `results/`, find jobs from code, and decide what is shared. The last
came with D-95's absolute ids: a tool used for 40 samples should be one node, so it got an id that ignores
`under`. That breaks composition. Two libraries with different nixpkgs pins that both declare `/tools/samtools`
are an error ("declared twice, differently"), and so are two plain `pkg("samtools")`, whose default id is
absolute too, although D-64 says each keeps its own pin. No `under` helps, since `/` is made to escape it.

| To | use |
|---|---|
| refer to a job in code | the Python value |
| read logs, history, `xin job show` | the job id |
| name a result | its export name (D-204) |
| share work | nothing: the same recipe is the same thing |

- **Every id is relative** to the `under`s around it, default ids too: `ingest("data/r.txt")` and
  `pkg("samtools")` inside `under("qc/a")` are `qc/a/data/r.txt` and `qc/a/nixpkgs/samtools`. A leading `/`
  in an id, in `under` or in `with_(under=)` is an error that says to drop it. What isn't an id stays as it is:
  one-argument `ingest` still refuses a filesystem path that starts with `/`.
- **The same recipe is the same thing, under any number of ids.** It runs once: of several such jobs ready
  at the same time one runs and the others take its result (new: until now only a finished one was a hit).
  `xin build` and `xin watch` show them as one line with the number of ids. D-95's warning about one recipe
  under several ids goes.
- **Patching one leaves the others alone:** another samtools in `qc/a` is a new recipe there, and `qc/b` keeps
  the old. With an absolute id it was one node, changed for everyone.
- **`replace(old, new)` matches by content:** every reference to a node *declared* like `old`, whatever its id.
  Compared is the declaration without id, resources, placement and other `meta`, with references compared the
  same way, before any `set`, `replace` or `under`, so that no patch changes what another one matches.
- **Naming a node as `old` doesn't ask for it:** if nothing uses it and it isn't exported, it is left out of the
  graph, or the implicit `default` export would build the tool just replaced. So is what `replace` took
  from all jobs that used it, and a base or a tool on a `path` that `set` did.
- **If the one that runs fails,** the others failed the same way; only one with other resources is tried
  again (it may just need the memory).
- **One id has no prefix:** a long script's literal (D-128), named by the hash of its text: it can't clash.
- **Code finds jobs by id only to reach into code that didn't hand out the value:** `xin.node("…")`,
  `xin.tree["…"]`. That depends on the author's labels; a changed one is an error (no match), not a miss.
- A node declared by a function given to `set` goes where that `set` was called.
- **Costs:** the graph has a node per use, not per tool. Default ids inside `under` change, so `xin job history`
  starts anew for them (D-95 rule 6: nothing runs again).

**D-202. A library declares nothing when it is imported** (refines D-59, D-64; implemented: `importing`,
`made_base` in `xin-py/py/xin/_core.py`, `UserLoader` in `_run.py`; test: `libraries_declare_in_functions`).
What a module makes at its top level is made once, outside any `under`, which can't reach it: an environment
with samtools in it kept the old one. Its id was also the project's, for two libraries to clash over.
- **Only `xinfile.py` declares at its top level.** In a module loaded with `xin.use`, the project's own
  included, declaring, `set`, `replace`, `clone` and `export` while it is imported are errors: the line, and
  "put this in a function". `xin.flake` is a pin, not a node (D-64), and is fine.
- **`base=` takes a function too,** in `with_base`, `builder` and on a job: `sh = xin.with_base(base)` with
  `def base(): return nixpkgs.expr(…)`. It is called where a job is declared, and not at all if an `under`
  gives the base. Interpreters and preludes are nodes, so such builders are made in functions.
- **The exception is code:** `xin.use(xin.fetch(…))` at a library's top level is how it loads another library.
  So the check is made when the import ends: a node declared meanwhile that went only to `xin.use` is
  allowed. Its id is put under the module's name, for two libraries may want different versions.
- Calling `samtools()` twice in one `under` declares the same node twice, which is one (D-59); in two, D-201.
- A function given as `base=` is called once per `under`, not once per job.
- `set(base=function)` is another thing: there a function gets the old value (D-200).

**D-203. `under` is a prefix and a `set` for everything declared inside** (replaces D-65; refines D-69,
D-200; implemented: `Block`, `under`, `State.sets_of`, `State.fits` in `xin-py/py/xin/_core.py`; test:
`under_changes_what_is_declared_inside`).

```python
with xin.under("qc/a", base=b, cpus=4, replace={qc.samtools(): mine}):
    qc.qc(bam_a)
```

D-65 had it backwards. A library that wanted the caller's base had to say `xin.CALLER`, a job without a base
was refused one even inside `under(base=)`, and a library with its own base ignored the caller's without a
word. Of nested `under`s the innermost won, so the library beat the project, against D-200.
- **It applies to the jobs declared inside the block,** not to those below the prefix, so another job named
  `qc/a/…` isn't touched. Everything is said in the header; there is no `as`: something that patches jobs after
  its block has ended isn't what a `with` is.
- **It takes what `set` takes,** functions included (`path=lambda old: [*old, pigz]`), but for `script` and
  `args`; `replace={old: new}`; `store=` (D-69); `export=` (D-98). The prefix stays optional.
- **The base:** a job without one *requires* the caller's: if nobody gives it, the error shows the call into
  the library. A base the library gives, by `with_base` or on the job, is a *default*, and the caller's replaces
  it. No third kind that `under` leaves alone: what a job needs besides goes on its `path`. `xin.CALLER` goes.
- **Who wins** (D-200, with `under` in it): the declaration is weakest; then the outer code beats what it uses,
  whichever way each says it; in the same code, an outer `under`, an inner `under`, a pattern, a job by its id,
  from weak to strong. So a project's `under` beats a `set` inside the library.
- **What doesn't fit is skipped:** an ingest has no `cpus`. An argument that fits nothing declared inside, or a
  replacement of what nothing uses, is an error. The same for patterns: `xin.tree["qc/**"].set(cpus=2)` fails
  today if there is an ingest below `qc/`.
- **Reads see it.** The patches are known when a job is declared, so a library may `await xin.read` a job
  inside; a `set` after a read is an error (rule 3 of D-59).
- One job declared inside two `under`s without a prefix gets both; two different values are D-200's tie.
- A clone made inside a block is declared there.
- **Details:** what is in the header is read outside the block, so a node made there isn't below the prefix. A
  function given as `base=` by the library isn't called if an `under` gives a base; two jobs with the same such
  function have the same recipe, whatever took its place. An option of jobs (`path`, `inputs`) isn't applied to
  another kind's field of that name if a job is among the nodes. A script's literal (`xin-scripts/…`) is in no
  `under`, as jobs of several share it. `store=` is now a change like the others: it wins over the job's own.
- **Out of reach:** what is inside one Nix expression (`buildEnv` with samtools). Replace the environment.
- **The cost:** a library's job may lack a tool on the caller's base. That is what "overwritable" means.

**D-204. An export names its results** (refines D-61, D-90, D-98; implemented: `Exported` in `xin-graph`
`format.rs`, `Result`, `State.export_results` in `xin-py/py/xin/_core.py`; test: `exports_name_their_results`). An export was a list
of jobs, found and laid out by job id, so renaming a job moved the result, and whoever used it had to know
the id.
- **`count.export(name="counts")`** gives `results/counts`, also with an export's name before it
  (`count.export("qc", name="counts")`). The default is the job id, so nothing changes for who doesn't care.
- The name is relative to `under` like an id: a library used twice gives `qc/a/counts` and `qc/b/counts`.
- D-61's rules about layout (a job with several outputs, no name a `prefix/` of another) hold for the names.
  Two results of one name in an export are an error with both lines.
- **Format:** `"exports": {"default": {"counts": {"job": "align/count", "outputs": ["out"]}}}`. A result named
  after its job stays `"align/count": ["out"]`: the short form, which graphs in older snapshots have too.
- One job may have several names, also in one export. `unexport` goes by job, and takes out all of them; an
  export taken in keeps its names. `xin job show` says `exports  default as counts`.

**D-205. `xin.nest`: another project's results, in this one** (refines D-99).
`xin.use` loads functions written for others. `nest` takes a whole project that knows nothing of us, above
all to bring several finished runs (often clones of a snapshot, D-68) together in one:

```python
runs = [xin.nest(name, f"runs/{name}") for name in ("batch1", "batch2")]
sh.build("all", script=t"merge {[r['counts'] for r in runs]} > all.txt")
```

- **It takes a name, a folder, and what `under` takes,** and applies it the same way.
- **It gives the exports, by name:** `r["counts"]` of its `default` (D-61: also the implicit one),
  `r.exports["qc"]["counts"]` of another. They aren't in our results unless we export them (or `export=`).
- **Its jobs join our graph,** below the name: one queue, one set of limits, and `set`, `replace` and `clone`
  work on them. As a black box (an `xin build` in a job) they could be neither seen nor patched. Only what our
  targets need is built.
- **Inside, it is as if run in its own folder:** paths, module names, flake names, `follow`, `xin.node` and
  `xin.tree` are its own. Without `/` no id leads out. Our `follow` doesn't reach in: it would make other results.
- **Its own `xin.lock`.** A pin it would make when run alone is written there. A recipe that a patch of ours
  changed has its pin in ours: the project alone never has such a job.
- **Stores.** If it shares ours, what isn't patched is there. If it has its own, that one is read like an
  attached store, and what is new is built into ours. Not quite read-only: we register as one of its projects
  (D-42), or its GC would delete what we use. Its placement and `xin.retention` don't count here.
- **A folder, not a node.** A project has state (lock, store) and results; a fetched tree is a read-only copy
  without, and an ingest would take in its results. To nest a remote repository, clone it or add a submodule.
- **No trust question:** it is as running the project itself.
- **Giving it our data** needs nothing of its own, as its file is a node:
  `xin.tree["batch1/**"].replace(xin.node("batch1/data/reads.fq"), trimmed)`. It changes what jobs get, not
  what the nested program reads itself (`await xin.read`).
- A snapshot records the nested program's sources and lock with ours; `xin watch` watches them.
- One folder may be nested twice; one that nests itself is an error.

How it is made:
- **Its program runs in a child of its own,** as for its own build, so nothing of ours can leak in. The child
  sends its resolved nodes (after its own `set`, `follow`, …), and we declare them below the name as `clone`
  does. They can be patched since each keeps what a `set` starts from (the script's parts, the builder).
- **Results are named by their place in its results:** `r["counts"]`, and `r["fig/pdf"]` where a job exports
  several outputs. `r["fig"]` is then an error that names them.
- **A nested node that nothing of ours uses isn't in the graph,** or a finished run would fill it with jobs
  nobody asked for. What its program read is: the snapshot must keep it, or each GC would have it built again.
  It is no result of ours, so not in an implicit `default` (`nested_reads` in the graph).
- **Whose lock:** the graph's `nested` says for each node with a pin which project it is from and its id there. It
  is listed only while its recipe, dependencies included, is the one that project has. In that lock, the key is what
  the project itself writes: its path or flake without our folder.
- A snapshot's result has the nested locks after the build (`nested_locks`); `xin snapshot clone` and
  `xin check` use them. `xin lock show`, `update` and `adopt` find a nested job's lock.
- `xin store nix archive` covers our own lock only.
- **What our snapshots keep** of it follows the same rules as for our own jobs, and as in the project itself: the
  build closure (D-148) without what is `ephemeral` there (D-115). No cutoff at the nested exports: whoever finds
  an intermediate too big marks it, in the nested project or from outside (`set(ephemeral=True)`). What its own
  store has is used there, not copied; our root in that store keeps it.

**Open** (D-201 to D-205):
- Export names and job ids share a namespace on the command line (`xin build qc`; a job and an export `qc` are
  an error, D-61).

**D-206. `xin watch` runs the program again only for sources it depended on** (refines D-74, D-110,
D-117; implemented: `Relied` in `xin-py`, `Program::depends_on` in `xin-cli/src/watch.rs`; the tests
`only_sources_the_program_read_run_it_again`, `what_the_program_relied_on`,
`only_what_a_nested_program_read_runs_it_again`). Every edit of an ingested
file ran `xinfile.py`, for the case that it had read the file. A manuscript that only a job uses waited
for the program and its reads, which may take any time. The program can't open project files (D-75):
all it learns of them it asks xin for, so xin knows.
- **What it depended on:** the jobs it read (`xin.read…`, `xin.ls`, `xin.use`) and those of the editors'
  environments (D-102; built with the program), with all they need in the graph, so also a local flake
  behind a read; and whether each source declared is a file or a directory (D-181), or there at all
  (D-137).
- **Another source** makes a new version from the same graph, as with a graph file: `--- 16:07:04 the
  sources of paper.typ changed: new version, snapshot <snap>`. Nor does it stop a run of the program
  (D-110): the version after the run has it.
- **While the program runs,** what the previous run depended on stands for what this one will. A
  source it reads for the first time is compared once it is done (D-117).
- **A nested project's program** (D-205) counts as part of ours: the jobs it read are in our graph
  below its name, and its sources' kinds are compared too.
- **When in doubt, it runs:** after a failed run, or when a job it read isn't in the graph, any source
  counts, as before.
- **Not yet:** a job it read that comes out the same after the change still runs the program.

**D-207. A changed pin runs the program only if it read through it** (refines D-108, D-206;
implemented: `FileWatch::rerun` in `xin-cli/src/watch.rs`; the test
`only_pins_the_program_read_through_run_it_again`). Any pin that went or changed ran `xinfile.py`:
its reads may use it. The program never sees `xin.lock`; a pin reaches it only through a job it reads.
- **The jobs that use the pin** (`used_by`, which every use adds to, also of a pin that several jobs
  share) are filtered as changed sources are: if what the program read needs one of them, it runs.
  Else they are evaluated anew from the same graph.
- After a failed run, any changed pin runs it (D-206).

**D-208. Externs: in `xin watch`, a tool's own watcher in place of a job, fed by the graph** (implemented:
`xin-cli/src/externs.rs`, `xin-sandbox/src/externs.rs`; builds on D-53, D-206). `typst watch` recompiles in milliseconds, because it keeps its state between
compiles. A job can't: it starts from nothing, and what a process kept from earlier versions must not
get into a claim (D-20). Yet its figures come from the graph, so it can't just run beside xin either.
- **An extern is no job.** It consumes the graph, as the result view does (D-60), and claims nothing:
  no output of it enters the store, no execution record, no IH. So its inputs may change while it runs.
  The job itself is built as ever once the extern ends; only that is a result.
- **Declared with the job:** `sh.build("paper", script=t"typst compile …", watch=t"typst watch …")`,
  `meta.watch` in the graph: unhashed (D-44), a script run by the job's shell with its environment,
  base and variables, but without its `args`. It may name only inputs the job has: another would have to go into the recipe.
  Build nodes only. Declaring it starts nothing: `xin build`, and `xin watch` until `e`, build the
  job as any other.

*Inputs*
- **A mirror with stable paths.** An object's path holds its hash, so a changed input has another. An
  extern sees `$in_<name>` as `../../_in/<name>` (lists and labels: `<name>.<index>`, `<name>.<label>`),
  a directory in the project store's `tmp/`, bound read-only. Entries are as deep as objects are in
  `o/`, so that links between objects lead to them. The job's own paths differ, so a script
  that writes out an input's path instead of using the variable works in neither.
- **Changed files are written in place** (`write`, then `ftruncate`; no `O_TRUNC` first), only those
  whose content differs; new ones are created, gone ones removed. Measured with Typst 0.15.1:
  - a link pointed elsewhere is never noticed (0 of 10): inotify watches what it led to, and that,
    an object, never changes;
  - a rename over the file is lost if another came 110 to 250 ms before (0 of 45 seen): it ends the
    watch on the old inode, and Typst watches the new one only after its compile;
  - in place: all seen (60 of 60; through a read-only bind in bubblewrap 40 of 40, about 110 ms from
    the write to the PDF, 100 of them Typst's own wait for quiet).

  The price: a reader may find a file half-written. The last write wakes it again.
- **The project's files go first.** An input that is an ingested file or directory is copied to the
  mirror as soon as it has been quiet for 20 ms: before the 200 ms that make a version, before
  `xinfile.py` and any job. So an edit of the text never waits for the graph.
- **Built inputs follow as their jobs settle.** If one fails, the mirror keeps the last good one,
  and xin says so.
- **Not mirrored:** Nix paths, references, inputs on `PATH`, and those over 256 MiB (all of an input
  or none of it): bound as for a job; a change starts the
  extern again. It also starts again when `watch`, the environment, the base, the inputs' names or
  shapes, or the objects a mirrored one links to change. It first starts once all inputs are there.

*In `xin watch`*
- **The job is `held`:** it isn't built, nor is what needs it; the version is done without them. The
  snapshot's result records them as `held`, and the view stays partial (`results-partial/`). A job
  the graph program reads can't be an extern: the program would wait for it.
- **Its outputs** are in `.xin/watch/<job, / as ->/<output>/`, printed as a link (D-81), the same
  path for as long as xin runs, also across restarts of the extern, so that a viewer can stay open.
  Its first start in a run of `xin watch` empties them.
- **Its terminal is xin's:** stdin is empty; its lines are shown as `paper │ …`, without control
  sequences. The status line says `extern: paper`, or `extern: 2 jobs`.
- **The key `e` starts and ends externs,** as often as wanted, without leaving `xin watch`. Those to
  choose from are the current version's jobs with a `watch`:
  - none: it says so, and how to declare one;
  - one: `e` starts it, or ends it if it runs;
  - several: a numbered list, those that run marked; the next key (`1` to `9`, then `a` to `z`)
    starts or ends that one, `Esc` or any other does nothing. Several may run at once.
- **Starting** cancels the job if it is being built just then; from there on it is held.
- **Ending** (SIGTERM; the cgroup is killed after 2 s) builds the job from the sources as they are, and
  what waited for it. From there on it is a job as any other, built for every change, until `e` again.
- If an extern ends by itself, whatever its exit code, that counts as ending it: its last lines are
  shown, and the build says what is wrong.
- **A new version without the job, or its `watch`,** ends the extern, and says so.
- **Another id of the same recipe** (D-201) isn't held: it is built as ever, and has its own line.
- **`q`** (D-169) ends all of them, builds their jobs and exits. **Ctrl-C** stops xin as ever: the
  externs end, and it names the jobs that weren't built.
- **Resources:** a cgroup of its own, with the job's memory limit counted against the budget (D-46),
  but no CPUs: it mostly waits. No timeout.

*Rejected*
- Claiming the watcher's output: it depends on what the process saw before.
- Binding the project's directory itself: single files break when an editor saves by renaming.
- A command of its own (`xin job watch`): the inputs only change while `xin watch` evaluates.
- An option (`xin watch --extern paper`): a second way to say what `e` says, needed only to spare the
  one build of the job before the key is pressed. Without a terminal there are no externs.
- Updating `results/` without the held job: it would hold results that don't belong together.

*Open*
- Watchers that serve a page (Vite, Quarto) need a port, and the sandbox has no network. Not in the
  first version: it is for tools that write files, as Typst its PDF.
- Whether tools other than Typst notice in-place writes, and cope with reading half a file.

*Tests:* `a_watcher_runs_in_place_of_its_job`, `e_chooses_among_watchers`,
`an_extern_doesnt_hold_a_job_with_the_same_recipe`,
`what_the_program_reads_is_no_extern` (`xin-cli/tests/keys.rs`), `an_extern_sees_its_inputs_change`,
`an_extern_is_shown_its_jobs_cpu` (`xin-sandbox/tests/build.rs`), `extern.scn` (which jobs are held, and when they are built),
`a_watch_script_uses_the_jobs_inputs` (the `xin` package).

**D-209. `xin check --vary-cpu` runs a job as on another CPU** (refines D-93; implemented:
`xin-sandbox/src/cpu.rs`, `Evidence::on_another_cpu` in `xin-cli/src/check.rs`; the tests
`a_job_is_shown_an_older_cpu`, `a_check_on_another_cpu`). Libraries choose their code by the CPU,
and the variants differ in the last bit. Measured with numpy 2.6 on an AVX-512 Xeon, a million
doubles: `log2` differs in 102 of them from the same machine without AVX-512 (1 ulp each), `exp`,
`pow` and a matrix product differ too, `sin` once AVX2 and FMA are gone; `sum` and `sqrt` don't.
Three libraries choose, each on its own: numpy, glibc's libm and OpenBLAS.
- **How:** the kernel can make the `CPUID` instruction fault (`arch_prctl(ARCH_SET_CPUID)`, as rr
  uses it). A supervisor process between xin and bwrap traces the job (ptrace) and answers for the
  CPU, without the features beyond an x86-64 level. `/proc/cpuinfo` lacks them too. It costs a few
  stops per program started (60 ms for a Python with numpy), and none while the job computes.
- **A level,** `x86-64-v3` or `-v2` (without one, the highest below this CPU's): this CPU without the
  features beyond it. Those no level has (AMX, AVX-VNNI) are hidden at v3.
- **Or a complete CPU,** `nehalem` (v2), `haswell` or `zen3` (v3): vendor, family, model, features and
  caches are its own, the same on every machine. Vendor and model choose code too: MKL's matrix
  product and `exp` differ between `haswell` and `zen3`, whose features are the same. OpenBLAS
  sizes its blocks by the caches. Of xsave's memory layout only (leaf 0xd) the job sees the
  machine's: the hardware writes it, whatever a program reserved.
- **A CPU can only be shown features it has.** The complete CPUs have those of their level, and at v3
  AES and carry-less multiplication, which all such CPUs have; the real ones have more. So
  gcc's `-march=native` takes `zen3` for an older AMD CPU, but every v3 machine can show it.
- **Rejected: a virtual machine.** It needs KVM, a guest kernel, the store in the guest and a
  second way to account for resources, and shows no more: KVM can't add features either, and
  emulation is slow and has no AVX-512.
- **Not found by it:** instructions whose results the vendors define (`rcpps`, `rsqrtps`, x87's
  `fsin`). That takes another machine.
- **What can't be masked fails,** and says nothing about the result: a job that uses ptrace itself,
  or runs a 32-bit program. Where the CPU or its hypervisor can't fault `CPUID` (`cpuid_fault` in
  `/proc/cpuinfo`), the option is an error.
- **Jobs with a prelude run cold:** the host's prelude has seen the whole CPU (D-91).
- **Evidence:** an execution record says which CPU its job saw (`cpu: {level, shown, model}`).
  `--times` counts the runs on the CPU shown, so a job reproduced on this CPU only is run. If
  all its runs saw that one (the result was made on such a machine), it runs on this CPU as it is.
- **A difference is a conflict,** as any (D-93). `xin job diff --conflict` says which CPU gave
  which result.

**D-210. A job may name its CPU: `cpu="haswell"`** (refines D-2, D-91, D-209). A check finds a result
that depends on the CPU; the job then needs a way out (D-93). Variables for each library miss the
next library, and rounding only makes a difference rarer: two values one bit apart can lie on both
sides of any rounding step (`log2`, D-209: 102 of a million differ, 46 with the last bit dropped).
- **In the recipe** (`cpu`, in the graph `drv.cpu`), so it is part of the IH: the result is the one that
  CPU gives. Without it the recipe has no such field, and existing hashes stay.
- **The complete CPUs of D-209** (`nehalem`, `haswell`, `zen3`), not levels: with a level, the vendor,
  model and caches would be the machine's, and choose code. What a name answers is frozen by a
  test: another table is another name.
- **Always shown,** in builds, checks, fork hosts and `xin job enter`, also on a machine with that very
  CPU: a real one has more features, and other caches.
- **A machine that can't show it can't run the job:** it fails before it starts, and says what is
  missing. Its result from a remote or another store can be used on any machine. (Q-25)
- **Not the default,** nor a project setting, for now. It would change every recipe, and need
  `cpuid_fault` wherever a project is built. `xin.tree["stats/*"].set(cpu="haswell")` names
  it for many jobs.
- **Externs** (D-208) are shown it too: a job's watcher should give what the job will. Another CPU starts
  the extern again.
- **Fork hosts:** the host is shown the CPU, and its children with it. The CPU is part of the host's
  identity, so jobs with different ones don't share a host.
- **`xin check --vary-cpu` leaves such a job its CPU:** another would be another recipe. It is checked
  as without the option.
- **`cpus=` stays a hint** (D-2), though it can change results the same way: OpenBLAS splits a matrix
  product by the number of threads. `--vary-cores` finds that, and a fixed thread count in the job's
  environment fixes it. The names are close, so a number given to `cpu=` is an error that names `cpus=`.
- **What it doesn't fix:** instructions whose results the vendors define (D-209).

**D-211. Workers: other machines run jobs, and own nothing** (refines D-2, D-46, D-47, D-52; takes remote
execution out of §9; order of work below). One or two big machines the user reaches over ssh run
the jobs that don't fit here, or would take too long. They are places to compute, not stores:
results come home and are claimed there. A worker that vanishes costs time, no result.
- **Rejected: a worker as a lookup tier and a place where results stay.** That needs GC roots per project
  there, trust in its claims, and an answer to who cleans up. A machine whose store should be read
  is a remote (D-48).
- **Which machines** is the user's affair, not the project's: `~/.config/xin/workers.toml`
  (`$XIN_WORKERS_FILE` names another), a table each: `ssh` (the destination), `dir` (its directory
  there), and optionally `cpus`, `memory` (caps) and `cache`. Graphs and lock files never name one.
- **Which jobs:** `xin build --on bigbox='align/*'` (also `watch`; repeatable, the first match counts), or `--on bigbox`:
  xin chooses (below).
  Where a job runs isn't in its IH (D-2). Ingests, Nix nodes, fetches and netbuilds (their
  secrets) stay here; so do the program's own builds. A placed job with a prelude runs cold.
- **Trust is ssh's:** whoever may log in there may run things there. No signatures.

**How a job runs there.** xin runs `ssh <host> xin worker serve <dir>` once per build: a process in a
delegated scope of its own (D-32) that ends with the connection, once the jobs that run have. All jobs
share the connection, each on a channel, with flow control per channel so that none blocks the others.
- **Per job:** the inputs' closure goes up, Nix paths included (D-52's copy: only what is missing there,
  checked on arrival; the worker needs no Nix). It waits for CPUs and memory *there*, and runs as it
  would here (the same `run_build_into`, in the worker's scratch store). Its record, logs and
  outputs come back, are checked, and the result is claimed at home. The record names the worker and the bytes sent.
- **Each worker has a budget of its own** (D-46, D-198), held by the worker: a job in transfer holds no
  CPU. The evaluator sends a few jobs ahead of the running ones, so the next inputs travel while
  the CPUs are busy. At most two transfers per direction at a time: a single stream fills the link, and
  the second lets a small job past a big one.
- **Two xins on one worker** don't know of each other's jobs (as two on one machine don't).
- **A failed job** brings its logs home, not its half-made outputs: `xin job enter` needs a run here.
- **A cancelled job** (Ctrl-C, a new version) is killed there.
- **A lost connection** ends no job that runs (below).

**The cache.** Anything there that is also at home is cache: inputs, and outputs that were brought home.
Within a run everything stays, so a chain of jobs uploads its first input only. Between runs the worker
keeps the most recently used objects up to `cache` (default 100G, `"0"`: nothing). Nothing in it is
protected, and the next run sends what is gone.

**Bandwidth** (1 or 10 Gbit/s: 30 GB take about 4.5 minutes, or one).
- **Compression only where it pays:** at 10 Gbit/s zstd is slower than the link, and BAM and FASTQ.gz don't
  shrink at any speed. Each channel tries a block now and then, and compresses while the time the link
  saves is more than the time zstd takes. The link's speed is measured, never configured.
- **`xin build -n`** says how much the placed jobs would send (at most: it doesn't ask the worker).

**In the code** (step 1, implemented): `xin-remote/src/mux.rs` (the channels, flow control, compression) and
`wire.rs` (the messages and transfers of objects, which `xin push` uses too), `xin-graph/src/worker/` (the two
ends: `client.rs`, `server.rs` with the cache), `world::Site` (what the evaluator sees of a worker; placed jobs
skip its admission), `xin-cli/src/workers.rs` (`workers.toml`, `--on`, `ssh`). Two guards not foreseen above:
- A worker's directory has a marker file, `xin-worker`, and only a store with one is served: cleaning
  deletes everything that isn't used, which must not happen to a project's store named by mistake.
- A worker checks that the recipe it parsed gives the IH it was sent. Another version of xin, whose sandbox
  may differ, would otherwise run another job than the one the result is claimed for.

**Impure jobs** (implemented): `--run` says that one runs, `--on` where. The right to be a recipe's only run is
taken at home, where the pin is too. The holes go to the worker as declared, twice: before the inputs travel, so
that a missing device costs no transfer, and with the job, to be opened when it starts. What they come to there
is printed here (`runs  gpu/hits  on bigbox  with: …`) and is in the record. The IH and the pin are made at home
from the output. `Site::run`, `Holes::unopened`; test: `impure_jobs_get_the_holes_of_the_worker`.

**Dependents before the download** (implemented). A result is known once its job ended: it is claimed at home
without its bytes (`Store::claim_known`, D-146), and the worker is one more source of them, after the remotes
in `Transfers`.
- **Jobs on the same worker start at once** (`Sched::known`). The job itself is done, and is printed, when its
  outputs are home; jobs here and on other workers wait for that. A result that conflicts starts nothing (D-22).
- **`ephemeral` outputs only jobs use stay there** until a job that runs elsewhere needs them, and go with the worker. A
  later build that needs them asks the workers first, and makes them again if they are gone there. Others always come, also those D-146 would leave at a remote:
  a worker keeps nothing for us.
- **If an output can't be fetched,** its job is made again (D-115, D-146). If only the connection was lost, it
  is fetched once more over a new one: the worker's cache most likely has it.
- **Outputs that come first, and are claimed after:** those of impure jobs (they can't be made again), of jobs that
  are made again, and placed ones (D-43).
- A drain (D-122) lets what was made come home; an interrupt doesn't.
- Two outputs on their way may share what they refer to: the second waits for it, as uploads do.
- Tests: `xin-graph/tests/worker.rs`, with random graphs and lost connections in `random_graphs_are_built`.

**What a worker has is asked once** (implemented): its hello lists all objects in its store, and nothing is
evicted while a connection lasts. So nothing that is there is sent, and outputs of earlier builds are a source like
those just made. The workers are asked as `xin build` or `xin watch` starts, each on a thread of its own, beside the graph program
(`Site::learn`). Nothing waits for the answers but jobs that go there, and builds that need an object missing here
(`Engine::unasked`); a build that ends first doesn't wait either. `xin build -n` asks nobody.

**Results survive a lost connection** (implemented; `worker/left.rs`). What runs has a directory on the worker,
`cache/left/<home>.<recipe hash>`, with its state and, once it ended, its record and logs. `home` is the id of the
store it runs for, so projects don't see each other's.
- **A lost connection isn't a cancel.** The process there stays until its running jobs ended; those that still
  waited for room don't start. A new connection is another process: it follows a job through that
  directory, whose locks the kernel drops if a process dies.
- **At home** the build connects again for 10 minutes, and each job goes on where it was: one that started is asked for
  (`attach`), one that hadn't is sent again. Then the jobs fail, saying that they go on there. The next
  build's hello lists what was left, and its jobs ask for it before anything is sent.
- **Never evicted:** a result stays, with its outputs, until a build said at its end that it has them here, or that they
  needn't come (`forget`). One nobody asks for goes after 30 days: a changed job never asks for its old result.
- **Told once:** a build that had a result and runs the job again (D-51, D-115) names the run it had, and gets a new one. A
  failure isn't told to a build that gives the job another limit.
- **A cancel** kills the job if no other connection waits for it: two builds of a project share a run.
  While the connection is lost nothing can be cancelled; the user is told. Its directory is renamed first, so
  who asks for the job meanwhile starts it anew.
- **From the moment the directory is there** the job can be another connection's: that its own can't be told
  that it started doesn't end it. The worker's own errors are kept too (`error`), and told once.
- **A job gone with its worker** (a reboot) fails, and isn't started again by the same build: it may be what brought
  the worker down.
- **Checks** (D-93) share no runs, and theirs end with the connection.
- systemd ends a user's processes with the last login unless the user lingers: the hello says so, and it is printed.
- Followed jobs take their room in the new process too, but jobs nobody asks for are not counted.
- Rejected: a daemon there (something to install, and to keep at the right version), and a local one at
  home that holds the connection (it dies with a suspended laptop too).
- Tests: `a_job_outlives_its_connection` and those after it; `random_graphs_are_built` cuts at any time.

**xin chooses the worker** (implemented; `eval/place.rs`, `Engine::{offload, follow, bigger}`): `--on bigbox`, without a
glob. Globs go first (`Workers::of`); xin chooses for the other builds (`Workers::free`).
- **Where it ends sooner.** A job goes to a worker when
  `max(transfer, wait there) + run there + bring back + 1 s < wait here + run here`. The 1 s keeps a job from
  travelling for next to nothing. One that could start here now has to gain a tenth of its run time as well, since
  speeds are known roughly: between equal machines, what finds room here stays.
- **As late as possible.** One that has to wait is looked at again whenever something ends: until then it may go either
  way, so a bad estimate does little harm.
- **The waits are simulated** (`Machine`): what runs ends when its estimate (D-53) says, or goes on for as long as
  it already has; what is ahead in the queue starts in turn, without overtaking. A job without an estimate is taken for
  a minute. Only the first 200 queued jobs are looked at.
- **Machines differ** (`speed.rs`): a run takes `1 / (speed * cpus^0.9)`. `speed` is that of one CPU, next to one here;
  `cpus` what the job has there, so it matters for `cpus="all"` (16 times as many: 12 times as fast) and cancels out for a
  fixed number. Slightly less than linear is a guess for all jobs. Estimates note the speed and CPUs of the machine they
  were made on, and are converted for the one in question, here too (priorities, `xin build -n`); older ones count
  as made on one like it. A job nobody knows takes a minute *here*.
- **The speed is measured**, unless `workers.toml` says it (`speed = 1.6`): a fixed load (integers with branches, doubles,
  a walk through 4 MiB; the geometric mean) on all CPUs at once, a thread pinned to each. All, as in a build: one alone
  runs at a higher clock, and has its core for itself. CPU time, not wall time, and each CPU's best of 16 rounds: a
  disturbance only makes it slower. On a shared VM such a thing (the other half of a core is busy) halved single
  readings and outlasted the second a measurement takes, so it is repeated in the background in the next 4 builds,
  and the best is kept (`cache/speed.json`, on either side).
- Left for later: a factor per group, from jobs that ran on both machines. What it needs is noted.
- **The transfer:** sizes of objects and Nix paths the worker lacks (its hello says what it has, now with sizes), over the
  measured speed; the outputs' size is an estimate too (`output_bytes`). What waiting jobs send goes first.
- **Too big for here** (CPUs, or the memory it declares or used before): to a worker that has them, at any cost.
  So does one that ran out of memory, if a worker has more than this machine.
- **Data that is there only** draws a job there (`follow`): decided as it is queued, before anything is brought,
  if it ends sooner so than once the data is here.
- **A job left there** by a build that died goes there again, to be followed (above), though here is room: it is noted
  at home as it starts there (`cache/away/<recipe hash>`), since nothing waits for what the worker says.
- **A worker is a chance, not a need:** a job xin sent there runs here if the connection can't be made, at once if it
  hadn't started, else after the 10 minutes. Not if its process vanished there (above: it may be what brought the
  worker down), nor if it is too big for here. The build asks a worker it couldn't reach again after 5 minutes.
- **Nothing waits for its answer** but what is too big for here or needs an object from there, and, for a tenth of its
  time and at most 10 s, a job known to take long (`Engine::holds`): ssh takes a moment, and what is ready as the
  build starts would always stay on the slower machine.
- **Never chosen:** impure jobs (a hole may mean another device there) and jobs with a prelude (they share it here
  only): a glob names them.
- `xin build -n` says only that some may run there.
- Rejected: to divide the jobs as they become ready (wrong estimates stay wrong), and to take jobs back from a
  worker's queue (at most 8 wait there).

**Order of work.** (1) The above, (2) *dependents before the download*, (3) *results survive a lost connection*,
(4) impure jobs on workers (D-197), (5) *xin chooses the worker*: done.
