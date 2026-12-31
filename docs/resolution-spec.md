# Resolution: a specification of the evaluator's semantics

Status: draft (D-146: decided and implemented). Part I describes the evaluator before D-146. Prose and pseudocode. It is the reference that tests, the simulator and
the fuzzer check the evaluator against, and the source of a machine-checked model later.

Part I specifies the evaluator **as implemented** (`xin-graph/src/eval/`), abstracted from
I/O. Part II lists where the code diverges from Part I or is suspected to. Part III specifies
the change D-146 decides: identity first, bytes on demand. Part IV says what a test scenario must
be able to express.

**In scope:** waves of lookups over the store tiers (D-47), attached stores (D-42), remotes
and their downloads (D-50), ephemeral jobs (D-115), skipping and blocking (D-22), netbuild pins
(D-83), new versions while running (D-53).
**Out of scope:** interrupt and drain (D-122), reproducibility checks (D-93), fork hosts
(D-91), admission and priorities (D-46: abstracted as *queued → running*), traces (D-57), the
Nix node's own resolution (taken as a leaf that gives a path), IFD (D-59: for the evaluator,
a round is a new version).

---

## Part I. The evaluator as implemented

### 1. The world

The evaluator acts on a world it doesn't control. A scenario fixes the world. The
evaluator only observes it through these operations.

```
Tier       = Project | Attached(name) | Remote(name)
tiers      : [Project, Attached(a1)…, Remote(r1)…]          -- lookup order (D-12, D-50)

real[t]    : IH ⇀ { outputs: name → OH, conflicted: bool }  -- realisations of tier t
has[t]     : set OH                                         -- objects tier t holds
refs       : OH → set OH                                    -- runtime closure edges (manifests)
up[r]      : time → bool                                    -- a remote answers, or is down
download(r, oh) → ok | fail                                 -- may fail even if up
run(node, inputs) → outputs | fail                          -- the executor
leaf(node) → value | fail                                   -- ingest, literal, reference, nix, fetch
```

- `closure(S)` is the reflexive-transitive closure of `S` over `refs`.
- **Commit order (assumption A-1):** an object is in `has[t]` only with its closure
  (references are committed first, §4.10). Glue (D-42) counts: `available(oh)` in the
  project store is `oh ∈ has[Project] ∪ glued`.
- **Determinism (assumption A-2, D-4/D-93):** `run` should be a function of the IH. A
  scenario may break that on purpose; the evaluator must then report a conflict, never
  silently use either result.
- A remote lookup answers, per hit, the realisation and `objects`: the closure of the hit's
  outputs, each with its `refs` (D-48). **Remote claims count only if signed by a trusted
  key**; the model treats an untrusted claim as absent.

### 2. The graph and a version

```
Node     = Build{deps, outputs, ephemeral, net, expect?} | Leaf{kind, deps}
deps(n)  : set node                       -- via inputs and base, `job:output` references
order    : topological order of the targets and what they need (by job id)
wanted   = targets, or else the sinks of `order`                     (run.rs `wanted`)
linked   : nodes the result view links (given with the version)
lazy     = { n ∈ Build | n.ephemeral ∧ ¬n.net ∧ n ∉ linked
                       ∧ users(n) ≠ ∅ ∧ ∀u ∈ users(n): u is Build }  (run.rs `lazy`)
```

`IH(n)` is the hash of `n`'s recipe with every dependency replaced by its *value* (`name → OH`
or Nix path). It is defined only once every dependency has a value: hence the waves.

### 3. State of one version

```
phase[n] ∈ Waiting(k)          -- k dependencies without a status
         | Deciding(IH)        -- in `lookups`: the next wave asks the tiers
         | Fetching            -- a leaf queued or running
         | NeedsObjects(S, after)  -- in Transfers.pending: waits for S ⊆ OH
         | Queued | Running
         | Settled(status, value?)
value[n] : name → Ref          -- present iff n settled successfully (`Sched::values`)

sources  : OH → [remote]       -- remotes that announced the object (kept across versions)
tried    : OH → index          -- the download of OH: which source is tried
makers   : OH → Build          -- objects a lazy job can make again (kept across versions)
making   : set node            -- lazy jobs asked to run again, this version
waiters  : OH → [node]
```

### 4. Transitions

The engine is one loop. Each turn applies T1–T5 until nothing changes, then blocks for one
event (E1–E5) and applies everything that has arrived. **The only nondeterminism is the order of
events and what the world answers.** The engine's own choices are a function of its state.

```
T1 start(n)  when phase[n] = Waiting(0):
     if ∃d ∈ deps(n): value[d] undefined  → Settled(Skipped(why), –)       (deps.rs `start`)
     elif n is Build                      → Deciding(IH(n))
     else                                 → Fetching

T2 wave()  when some nodes are Deciding:  W = all of them, taken together  (engine `look_up`)
     -- netbuilds (D-83): pinned → IH := ih_of(pin); unpinned → miss, no lookup
     L  = real[Project] on W
     usable(n) = L[n] defined ∧ (L[n].conflicted
                                 ∨ (names match ∧ outputs ⊆ available))
     R0 = { n ∈ W | ¬usable(n) }
     for each attached a, in order, while R0 ≠ ∅:  E_a = real[a] on R0;  R0 -= E_a
     for each remote r, in order, while R0 ≠ ∅:
         if ¬up[r]: soft_miss(r, R0 at the end); continue
         H_r = real[r] on R0 (signed);  sources[oh] += r for oh in its `objects`;  R0 -= H_r
     for each n in W, the first rule that applies:
         a. L[n].conflicted                                     → hit Blocked
         b. usable(n)                                           → hit Cached(local)
         c. n ∈ ⋃E_a: first attached a with real[a][n]:
              conflicted → hit Blocked
              names match ∧ outputs ⊆ has[a] → glue closure; hit Cached(a)
              otherwise → MISS                                   -- see O-3
         d. n ∈ H_r (first r):  conflicted → hit Blocked
                                names match → hit Cached(r)      -- no bytes yet
         e. n ∈ lazy ∧ L[n] defined ∧ names match → hit Cached(local);
              makers[oh] := n for its outputs                    -- D-115
         f. otherwise → MISS
     after the wave, go back to T1 (hits may make nodes ready) before T3.

T3 decided(n, hit)                                              (engine `decided`)
     hit = Blocked               → Settled(Blocked)
     hit = Cached(…) with outputs O:
         if n ∈ wanted ∧ n ∉ lazy: need(n, Finish, O \ available)
         else Settled(Cached, value = O)
     MISS                        → queue_build(n)

T4 queue_build(n):  need(n, Run, inputs(n) \ available)      -- inputs: base + inputs, objects only

   need(n, after, M):                                            (Transfers::need)
     M := { oh ∈ M | oh ∈ sources ∨ oh ∈ makers }                -- others are dropped, O-4
     if M = ∅: proceed(n, after)
     for oh ∈ M:
         if oh ∉ sources:              -- a lazy job makes it again
             m = makers[oh]; if m ∉ making: making += m; queue_build(m as remake for n)
         elif oh ∉ tried: tried[oh] := 0; enqueue download(sources[oh][0], oh)
         waiters[oh] += n
     phase[n] := NeedsObjects(M, after)

   proceed(n, Run)    → Queued, later Running (admission, abstracted)
   proceed(n, Finish(s, v)) → Settled(s, v)

T5 settle(n, s, v): record; for each user u of n: k(u) -= 1    -- then T1 for u at 0
```

Events:

```
E1 leaf n ended:   ok v   → Settled(Fetched|Ingested|…, v);  fail → Settled(Failed)
E2 build n ended:  ok O   → claim IH(n) → O in the project store (first claim wins, D-4)
                             conflict → Settled(Built{conflict}) with no value
                             else     → Settled(Built, O)
                   fail   → Settled(Failed)
E3 remake m ended (for expected outputs X):                       (engine `remade`)
     if ok: status[m] := Built{again_for}     -- overwrites the settled Cached, O-2
     for oh ∈ X: oh available → arrived(oh) else failed(oh, why)
E4 download(r, oh) ended:
     ok   → arrived(oh): drop oh from each waiter's M; at M = ∅ proceed(waiter)
     fail → next source of sources[oh] after tried[oh]: enqueue there
            none left → every waiter of oh: Settled(Failed(why))
     a store error stops the evaluation
E5 a new version v' arrives → §5
```

A version is **done** when every node of `order` is `Settled`; it is then reported once.

### 5. A new version (D-53)

```
kept = ∅
for n in order(v'):            -- topological, so deps are decided first
    if n ∈ order(v) ∧ same_recipe(n) ∧ deps(n) ⊆ kept ∧ n ∉ changed ∧ ¬trace_turned_on(n):
        kept += n
running tasks of kept nodes move to v' (their results settle in v'); others are cancelled
for n ∈ kept with an ok status in v: settle in v' as from the store
     (Built → Cached, Ingested(copied) → Ingested(cached), Fetched → Fetched(cached), …)
queue, fetch queue: cleared
Transfers: pending, waiters, making, to_make cleared; downloads go on;
           sources, tried, makers KEPT
lock: reloaded (D-108)
```

### 6. Properties

The properties are what tests and the fuzzer assert on every run. They must be checkable from a trace of
events and the final evaluation.

**Safety**

- **I-1 (inputs present):** a build is admitted to run only when `closure(inputs(n)) ⊆
  available`. (By A-1, `inputs ⊆ available` suffices.)
- **I-2 (no needless bytes):** an object is downloaded only if it is in the closure of the
  outputs of a wanted, non-lazy hit, or of the inputs of a build that runs (a miss or a
  remake). Above all, a chain of remote hits downloads only its end.
- **I-3 (once):** within one version, each object is downloaded at most once per remote it
  was tried at, and each lazy job is remade at most once.
- **I-3b (one recipe runs once, D-201):** of the builds of one version with the same IH, at most
  one is `Deciding` or beyond at a time; the others wait for it before T2. If it is settled with a
  value, they are looked up then, and hit; if not, they are `Settled` as it is, unless their resources
  differ (then they are looked up). Leaves that are the same likewise. (`twins.rs`)
- **I-4 (skip is exact):** `Skipped` nodes are exactly the nodes with a dependency that has no
  value, and their reason names those dependencies.
- **I-5 (conflicts stop):** no node gets a value computed from the outputs of a `Blocked` node
  or of a `Built{conflict}`.
- **I-6 (lookups are batched):** within one wave, each tier gets at most one `lookup_many`,
  and the attached and remote tiers are asked only for the earlier tiers' misses.
- **I-7 (soft misses are reported):** every node that missed everywhere while a remote was
  down is listed in that remote's soft misses.
- **I-8 (a settled status is final)**, except for E3 (O-2).
- **I-9 (claims):** every `Built` writes a claim; no `Cached(r)` from a remote writes one, but
  it stores the recipe.

**Liveness**

- **L-1 (every version ends):** if no new version arrives, the current one is eventually
  done. Every node in `NeedsObjects` waits only for objects with a running or queued download
  or remake. Equivalently: *idle ∧ nothing queued ⇒ done.*
- **L-2 (superseded versions end):** each version is reported exactly once, as done or as
  superseded.

**Confluence**

- **C-1:** for a fixed world in which every remote stays up and no download fails, the final
  `(job id → state, outputs)` doesn't depend on the order of events. The exceptions are `from`
  (which tier an equal hit came from) and timing.
- **C-2 (version equivalence):** evaluating `v` then `v'` with `v'` arriving at any moment
  gives, for `v'`, the same `(job id → ok?, outputs)` as evaluating `v'` alone on the store
  `v` left. (Statuses may differ: `built` vs `cached`.)

---

## Part II. Divergences, found by reading

Found by reading. Each is the first scenario to write; confirmed ones say so.

- **O-1 (hang, then panic): a failed remake leaves `making` set.** E is lazy and collected,
  and B1 and B2 both miss and need E's output. B1 needs it first: E is remade and fails (or
  gives other bytes). B1 fails. B2 becomes ready later (it also waits on a slow X). `need`
  then finds `makers[oh]` but `E ∈ making`, so it only adds a waiter, and nothing will ever
  call `arrived` or `failed` for that object. The engine is idle with nothing queued
  (`Transfers::idle` doesn't count `pending`). `xin build` leaves the loop without reporting the
  version, and `evaluate_with`'s `expect("one version, evaluated")` panics. `xin watch` never
  reports it. This breaks L-1.
  **Confirmed and fixed:** test `a_failed_remake_fails_later_users_too`. `Transfers` remembers
  per version what a failed remake didn't make (`unmade`), and a later user fails at once with
  the same reason. A safety net for L-1 as a whole: when the engine is idle, nothing is
  queued and jobs still wait for objects, they fail (`Transfers::abandon`), saying it is a
  bug in xin, so the version still ends.
- **O-2 (a settled status changes):** E3 replaces E's `Cached` with `Built{…}` after E's users
  started with E's value. This is intended (D-115), but it is the only exception to I-8, so it must
  stay explicit. When the remake conflicts, users that already settled keep their results.
- **O-3 (an attached realisation hides the remote):** a realisation in an attached store
  whose objects are gone (or whose output names differ) removes the node from `R0`. The
  remotes are not asked for it, and rule c gives a MISS: the job runs although a remote has it.
  The same applies to a lazy job (rule e is never reached).
  **Not a corner case:** it is every attached store after its own GC, which keeps manifests
  (Q-21) and realisations but not bytes. Under D-146 the attached realisation gives the
  identity (the node is known), and the bytes, if demanded, take the usual way: the
  attached store if it still has them, a remote, or the job run again; where they go is
  placement (Q-23).
- **O-4 (unsourced objects are dropped):** `need` silently drops missing objects that have
  neither a source nor a maker, and the job goes on. This is safe only under A-1 and only if
  every missing input really is announced by a remote or made by a lazy job. A violation
  turns into a build failure at mount time, with an unhelpful message.
  **Fixed:** a missing object is first glued in from an attached store (as D-146's sources
  say); one that no store, remote or maker can bring fails the job at once, naming it.
  (Test `a_maker_of_an_old_version_is_not_used`.)
- **O-5 (`makers` outlives its version):** `makers` holds `Ready`s of earlier versions. A
  remake started from one indexes `run.priority[id]` and `graph.nodes[id]` of the current
  version (`queue_build`) and panics if that job is gone. This needs an object that is still
  needed in a later version that no longer has its maker (e.g. a literal `oh_…` reference).
  **Confirmed and fixed:** `a_maker_of_an_old_version_is_not_used` panicked
  (`graph.nodes[id]`). A new version keeps only the makers of ephemeral jobs it took over as
  they were (`Transfers::keep_makers`); `a_kept_ephemeral_job_is_made_again_for_the_new_version`
  checks that those still work.
- **O-6 (a pinned fetch never asks the remotes):** `fetch_from` looks at the project and
  attached stores only. A pinned fetch whose object is gone downloads from upstream, even
  when a remote has it. That costs bytes nothing may need, but worse: **upstream bitrots**
  (URLs move, data portals retire releases), and our remotes keep what we used. So a pinned
  fetch asks our stores and remotes first, always, also when its bytes are needed;
  upstream comes last. (Part III.) **Implemented**, lazily for pinned fetches only builds use;
  tests `a_pinned_fetch_comes_from_our_remote_before_upstream`,
  `a_collected_fetch_is_downloaded_again_only_when_needed`.

- **O-7 (the download fallback rarely has anywhere to go):** D-50 says a failed download
  tries "the next remote that announced the object". But remotes are asked in order, and only
  for what the earlier tiers lacked: once r1 has a hit, r2 is never asked for it and so never
  announces its objects. The fallback only works for an object that happens to be in the
  closure of hits from two remotes. A failed download thus fails its jobs (the next run asks
  again). Scenario `failing-download.scn` shows it.
  **Decided: ask the next remote.** When a download fails and no other remote announced the
  object, the remotes after the one that failed are asked for the IH of the object's
  producer (one `lookup_many` per remote, for all such IHs at once, as a wave); a hit there
  with the same outputs gives a new source. Only when no remote is left do the waiting jobs
  fail (or, under D-146, the producer runs again).

---

## Part III. Decided: identity first, bytes on demand (D-146)

### The gap

Resolution answers two questions per node, and today the answers are tied together:

1. **Identity:** what are the node's output OHs? This is needed by everything downstream, to compute
   its IH.
2. **Bytes:** must those objects be here? This is needed only for (a) the outputs of wanted
   nodes, (b) the inputs of a node that runs, and (c) the closure of both.

A lookup counts a *local* realisation only if its objects are present (`usable`). Remote hits
alone (and D-115's lazy jobs) separate the two questions. So a job whose outputs were
collected runs again even if nothing will read them, and a pinned fetch whose object is gone
downloads again. The evaluator needs the **identity of everything** in the targets' input
tree, but the **bytes only of the minimal build closure** (the nodes that must run) **plus
the wanted outputs, with their runtime closures**.

### The rule

```
known(n)   : n's outputs are known: a realisation in any tier, its objects present or not
             (a local one included: GC'd outputs don't make a job run again), a pinned
             fetch's realisation, or n ran.
demand     : set OH, grows monotonically during a version:
             seeds:  closure(outputs(n)) for n ∈ wanted
             grows:  closure(inputs(n)) when n must run (miss, or made again)
source(oh) : for oh ∈ demand \ available, the first that applies (Q-20: download first):
               an attached store has it      → glue           (free)
               a remote announced it         → download       (D-50; a remote that is down
                                                               is skipped; one that fails:
                                                               the next remote is asked, O-7)
               its producer is known locally → run it again   (a remake; a pinned fetch
                                                               downloads from upstream,
                                                               checked against its pin:
                                                               upstream bitrots, so it is
                                                               last, O-6)
               none                          → the nodes that need it fail, naming it
```

- **Closures are known without the bytes (Q-21):** GC keeps the manifest of an object it
  collects, and removes the object only. `xin store prune` (D-105) removes the manifests of
  absent objects that no kept snapshot needs. So `refs` and sizes of a collected object are
  known locally, as a remote's lookup answer gives them for its objects. `closure` in
  `demand` is computed before any byte arrives, and the downloads and remakes of a whole
  closure are planned at once. A manifest without its object is what a pruned clone (D-144)
  already holds. `has_object`/`available` require both (they already do), so a kept
  manifest never passes for a present object.
- **Remakes recurse:** making a producer again puts its inputs into `demand`. A node that
  was *known, bytes not needed* turns into *known, bytes needed*, from a remote or by
  running again. This is the general case of D-115. D-115's `lazy` becomes the default for
  every build. `ephemeral` keeps only its GC meaning (its outputs are no root).
- **Fetches get the remote tier:** a pinned fetch has its IH before downloading. It is
  looked up in the waves like a build, and a hit gives its OH without bytes. When its bytes
  are demanded, they come from our stores and remotes before upstream (O-6: upstream
  bitrots). An unpinned fetch must download (its identity is its content); once pinned, it
  is a pinned fetch.
- **Placement (Q-23, decided, implemented):** bytes go where their producer is placed (D-43): the project
  store by default, the job's `store` if it names one, for downloads and remakes alike. So an
  attached store that GC emptied fills again with what its projects demand.
- **Nix nodes stay as they are:** they are resolved (realised) eagerly. D-50's argument that
  remote results need no Nix transfer relies on that.
- **A remake that differs is a conflict (D-4, D-190),** whichever tier claims the outputs it should
  have made: the producer is `Blocked`, and every node
  waiting for those objects, now or later in the version, fails and says why. A source that
  failed is remembered per object for the version, so no later waiter can wait forever
  (fixes O-1 by construction).
- **Demand is per version.** A new version starts again from its own wanted set. Downloads
  and remakes in flight go on and settle into the store.
- **State `known` (Q-22):** a resolved node whose outputs are not all here when the version is
  reported is `known`, not `cached`. The state is that of the version's end: a node
  that settled as known and was then downloaded or made again for a job that ran reports
  `cached` (or `built`, again for that job, as D-115 says). Snapshots record `known`.
  `Status::ok` holds for it: its users run.

### What changes in Part I

- T2 rule b becomes *L[n] defined ∧ names match* (objects not required). Rule e disappears.
  Rule c falls through to the remotes when the attached store lacks the objects (fixes O-3).
- `makers` holds every locally known producer whose outputs aren't available, per version
  (fixes O-5).
- T3: a hit's outputs enter `demand` only if the node is wanted.
- I-2 becomes: **an object is materialized only if it is in `demand`.**
- New liveness property L-3: every object in `demand \ available` has a source in progress,
  or its waiters have failed.
- The store: `Store::trash` (GC's first phase) keeps the manifest and its tree file; prune
  removes those of absent objects. `xin store forget` (D-92) keeps them too;
  `xin store forget --include-manifests` removes them. A shared store's GC keeps its
  manifests as well; only pruning that store removes them.

---

## Part IV. What a scenario must express

Implemented as the scenario language of `xin-graph/src/sim/scenario.rs` (its module docs are
the reference), with scenarios in `xin-graph/tests/scenarios/*.scn` and a generator of random
ones (`sim::generate`, test `fuzz_small_worlds`). The requirements it was written to:

A scenario is a world (§1), a graph (§2) and a script of the world's behaviour over the run.
The simulator runs the real engine against it with a seeded order of events. Each run
checks the properties of §6. Equal scenarios with different seeds check C-1. A scenario must
be able to say:

- the graph: nodes, kinds, dependencies, outputs, `ephemeral`, `net`, targets, linked;
- per tier: realisations (with outputs, or conflicted), objects present, `refs`;
- the remotes: which keys sign, when a remote is down (after its k-th lookup, during an
  interval), which downloads fail (by object and attempt);
- the executor: per node, ok with outputs (deterministic) or with different outputs per run,
  or a failure, and a relative duration (to shape the interleaving);
- leaves: their value or failure, pinned or not;
- versions: a new graph after event k, with `changed`;
- expectations: per job, state and outputs; downloaded objects; runs; soft misses; and the
  properties that must hold (all, by default).

The fuzzer generates scenarios from small worlds (≤ 8 nodes, ≤ 2 attached, ≤ 2 remotes,
≤ 2 versions). That is where most protocol bugs show up, and shrinking keeps failing cases
readable.

---

## Part V. Seams and the simulator (implemented)

- **Seams** (`xin-graph/src/world.rs`): `Context.sup` is a `Builder` (runs a build that missed,
  commits and claims its outputs; the sandbox's `Supervisor` implements it) and
  `Context.remotes` a list of `RemoteTier`s (`lookup_many`, `fetch_closure`; `Remote`
  implements it). Fork hosts need the sandbox: a builder without a supervisor runs every job
  cold.
- **Deterministic tasks** (`eval::simulate`, `engine::Sim`): every task the engine starts
  (fetch, leaf, build, download) goes through one `spawn`. Simulated, it is held; when the
  engine waits, one held task runs on the evaluating thread, chosen by a seeded generator,
  and the message it sends is the next event. New versions arrive after a given number of
  tasks ended. With nothing held and nothing due, the run ends: a version that never ends
  shows up as one not reported (L-2), not as a hang. The budget is fixed (8 CPUs, 64 GiB).
- **The simulated world** (`xin-graph/src/sim.rs`): `World` holds real stores in a
  directory (project, attached, one per remote). `SimBuilder` writes a build's outputs from
  its IH (or fixed bytes, or other bytes each run, or a failure: `Behaviour`), optionally
  referring to inputs, so objects have closures, and commits and claims them through the
  store. `SimRemote` answers lookups from its store (claims whose outputs it has, with their
  closure) and downloads by copying the closure; scripted: down for given lookups or from
  one on, failing downloads per object. Fetch nodes are real fetches of `file://` URLs in
  the world's `upstream/` folder (curl, no sandbox), pinned in the world's lock. `check`
  tests a run against L-1, L-2, I-1, I-2, I-3, I-4; `results` gives the end state for C-1
  and C-2. I-2 covers upstream too: a pinned fetch some tier knew before the run
  (`Outcomes::knowable`) is downloaded from its URL only if needed; a fetch that missed
  because a remote was down is a soft miss, and may be fetched (from our remotes first).
  What a superseded or failed job needed includes, through inputs that were only known,
  what their remakes needed.
- **Scenarios** (`xin-graph/tests/sim.rs`): plain tests, no sandbox. Each runs under many
  seeds. Removing the O-1 fix makes `a_failed_remake_fails_later_users_too` fail with
  `L-1: top2 waited for objects nothing would bring`.
- **The language and the fuzzer** (`xin-graph/src/sim/scenario.rs`, `fuzz.rs`): line-based
  steps (build and fetch nodes, job behaviours, remotes and attached stores, filling them,
  collecting outputs, downs, failing downloads, URLs that change or go, changes, new
  versions, runs, expectations); each
  scenario runs under several seeds in fresh worlds, every run checked against the
  properties, `confluent` ones compared across seeds. `sim::generate` writes random small
  scenarios in the same language, so a failure prints a scenario ready for
  `tests/scenarios/`. `XIN_FUZZ=n XIN_FUZZ_SEED=k cargo test -p xin-graph --test sim
  fuzz_small_worlds` runs n of them from k (default: 50 from 0).
- **Found by the fuzzer with fetches:** a remake was a task of the version that started it,
  so a new version that didn't keep its job cancelled it, and a job of the new version that
  waited for its objects failed ("cancelled"). Remakes now go on across versions, as
  downloads do (`remake-outlives-its-version.scn`).
- **Placement** (Q-23): `node p <- a in shared` places p (fills place nothing); the sim
  builder copies what the outputs refer to into the target and glues them home, as the
  sandbox does. P-1: a cached or built job whose status names an attached store has its
  bytes there.
- **A dry run** (D-147, `Context::plan`): the same engine; a miss isn't run but settles as
  `would run`, and demanded objects are recorded where they would come from instead of being
  glued, downloaded or made again. The simulator checks the plan against the build that
  follows it in the same world.
- **Not covered yet:** ingest and Nix leaves, unpinned fetches changing upstream between
  runs of a version, netbuilds, fork hosts, checks (D-93), interrupt and drain.

## Part VI. A formal model of D-146 (Quint)

`docs/resolution.qnt` models the decided semantics (Part III), before they are implemented:
the target, not the engine as it is. `tools/resolution_check.py` checks it with `quint run`
(random simulation; Apalache's exhaustive checking would need Java). Quint is in the dev
shell.

**What it covers:** a small fixed graph (`a`; `b <- a`; `c <- b`; `d <- a c`; `e <- a`;
`d` and `e` wanted), refs for closures, a project store, an attached store, two remotes,
all filled at random. Realisations in the project or attached store count without their
bytes (O-3). Remotes are down or up at any time, and their downloads can fail. Jobs can
fail or give other bytes when run again. There can be conflicting claims, and one new
version (any job changed, with its descendants). Sources follow Part III: attached glue,
then the first remote not yet tried (O-7: a failed download asks the next one), then a
remake, else gone.

**Left out:** waves and batching, admission, priorities (they order work, they don't
decide it), several outputs per job, fetch/nix/ingest leaves (a pinned fetch's upstream is
a remake here), placement (Q-23), interrupt and drain.

**Properties:**
- L-1 as progress: until the version is done, some step can be taken.
- I-2 in two halves: demand is justified, derived from the phases (the inputs of jobs
  that must run, the closures of wanted outputs, the inputs of remakes), and the bytes
  here are within the demand.
- I-1 for runs and remakes, I-3 (one download per object), I-4 (exact skips).
- At the end, the wanted jobs have their bytes here.

**Checked against itself:**
- Witnesses: the runs reach a job known without bytes at the end, a download from the
  next remote after a failure, a successful remake, and a finished second version.
- Mutants: seven planted bugs (O-1's lost waiters, eager remote hits, a second download,
  a run before its inputs, skipping on known inputs, a new version keeping a wanted job
  without its bytes, gone inputs that fail nothing) are each caught. The last-but-one was
  missed at first: the graph had a single wanted sink, so no wanted job was ever kept
  across a version; hence `e`.

**What it found:** a remake that gives other bytes must not change its job's status in
the running version (an earlier draft blocked it, which took the value away from users
already decided against it, so they could run without it). The job keeps its identity;
the object is gone for this version, and its users fail naming it; the conflict is in the
store, so the next version's lookup blocks the job. The engine already behaves like this
(the failed remake marks the object unmade, O-1's fix).

The simulator's properties (Part V) and the model's are the same list. With D-146
implemented, scenarios cover each witness: a job known without its bytes
(`remote-chain.scn`, `ephemeral.scn`), a download from the next remote after a failure
(`failing-download.scn`), a successful remake (`failing-download.scn`,
`o3-attached-hides-remote.scn`), a finished second version (`a_new_version_at_any_moment`
in `tests/sim.rs`).

