# Graph resolution: a spec, testing and fuzzing (2026-12-19)

Export of a Claude Code session, written by Claude: the user's messages verbatim, Claude's
replies in full, tool use summarised in brackets.

---

❯ We have a very complicated graph resolution system with regards to downloads, and I must
  admit, I haven't tested it at all yet. The 'wave' nature of resolution, the fact that the
  server can supply us with manifests that require us to materialize more nodes, and so on just
  suggests we need some way to encode all possible varations in a language both for testing
  and for fuzzying. Start by reading the design documents, and the revelant sections of code,
  then let's first discuss wether we need a more formal (possibly verifiable?) draft.

[Read docs/design.md §3.2–3.6a, §4.4–4.5, §6, D-46, D-47, D-48, D-49, D-50, D-108, D-115;
xin-graph/src/eval/{mod,engine,lookup,transfers,run,deps,build}.rs; the test list of
xin-graph/tests/graph.rs.]

● **What I read**

- `docs/design.md`: §3.2 (the two lookups: is there a realisation, is the object here),
  D-22/D-4 (conflicts), D-46 (scheduler), D-47 (waves, remote tiers, soft misses, down marks),
  D-49/D-50 (closure transfers, build without the bytes, "wanted" nodes), D-53 (new graph
  versions while running), D-115 (ephemeral jobs made again), and D-108 for IFD.
- `xin-graph/src/eval/`: `engine.rs` (the event loop), `lookup.rs` (`lookup_wave`),
  `transfers.rs` (downloads plus remakes), `deps.rs` (`Sched`), `run.rs` (`supersede`,
  `wanted`, `lazy`).

**How I'd describe the system**

There is one thread. It looks at its state, decides what to do, then reacts to whatever
`Done` message arrives next. A node's lifecycle:

```
waiting(n deps) → ready(IH) → deciding ─┬→ hit(local | attached | remote | lazy-ephemeral | blocked)
                                         │     └─ wanted remote hit → needs objects → settled
                                         └→ miss → needs objects (download | remake E) → queued → running → settled
```

Three parts of the world can feed new work back into this loop: remote answers (a lookup
returns a closure, which changes what can be downloaded later), collected ephemerals (a miss
can turn a node already settled as `cached` back into a build, recursively), and new versions
(`supersede` carries some state over and drops the rest, while downloads and remakes already
running continue).

All the nondeterminism comes from the order in which `Done` messages arrive, plus how the
world behaves. The engine's decisions are deterministic. There is almost no test coverage:
`lookup.rs`, `engine.rs` and `run.rs` have zero unit tests, `transfers.rs` has 4, remotes have
one integration test.

**Two fragile spots:** `Transfers::makers` is never cleared across versions (a remake from an
old version can index a job id that's gone, and panic); and remakes rewrite a status after it
was settled (the only exception to "a settled status is final").

**Do we need a formal draft? Yes, at two levels.** (1) An abstract spec of the resolution
semantics: state, events, invariants, liveness, confluence over the order of events.
(2) Machine-checking only the abstract model (Quint/TLA+), not the Rust. (3) A scenario
language plus deterministic simulation of the real engine: replace the tasks with a simulator
that delivers `Done` messages in a seeded order; the scenario format is both the regression
test syntax and the fuzzer's genome. The prerequisite is seams: `Context` holds a concrete
`Store`, `Remote` and `Supervisor`.

Questions: include versions and interrupt/drain? What does "manifests that require us to
materialize more nodes" mean? Where should the spec live?

---

❯ 1. yes on superseed, no on interrupt/drain. 2. I think that's a whole in our design. We're
  currently building everything in the export's input tree, I believe. We technically only
  need the bytes to the  nodes in it's minimal build closure, plus their runtime closures,
  whilst having the names (manifests) of everything. That means when the remote keeps
  supplying us with manifests, an earlier node can go from 'we know the manifest, but don't
  need the bytes' can go to 'we know the manifest, and we need the bytes (from the remote))'.
  3. Prose/pseudocode first, then your suggested order.

[Read eval/leaf.rs, xin-sandbox fetch_from, xin-store lookup_attached/glue_closure, engine
idle/done logic.]

● Part of what you describe already exists, and part of it is a real gap. Builds that are
remote hits already work the lazy way. The gap: a local realisation counts only if its
objects are present (outputs GC collected make a job run again; only `ephemeral=True` avoids
it), and a pinned fetch never asks the remotes.

A likely real bug, from reading: if re-running an ephemeral job fails or gives other bytes,
`making` still holds it, so a job that needs its outputs later in the same version waits
forever; the engine goes idle with the version unfinished, `xin build` panics
(`expect("one version, evaluated")`), `xin watch` never reports it.

[Wrote docs/resolution-spec.md: Part I the evaluator as implemented (world, state,
transitions T1–T5, events E1–E5, new versions, properties I-1…I-9, L-1, L-2, C-1, C-2),
Part II divergences O-1…O-6, Part III the proposal "identity first, bytes on demand",
Part IV what a scenario must express. Added D-146 and Q-20…Q-22 to docs/design.md.]

---

❯ q-20: download first for now. Q-21: Yes, GC keeps them, prune removes them. Q-22: Probably
  'known'.

  Regarding: "A local realisation counts only if its objects are present.", yeah that's not
  how I want this.

[Checked: a pruned clone (D-144) already holds manifests without objects; `has_object`
requires both; the server and client use `available`/`has_object`; `Store::trash` removes the
manifest.]

● Folded in: a local realisation counts whether or not its objects are here; download before
remake; GC keeps manifests, `xin store prune` removes those of absent objects no kept
snapshot needs; a node resolved without its outputs here at the version's end is `known`
(a success). D-146 marked decided, not implemented. Left open: `xin store forget`, and
shared stores' GC.

---

❯ let's go with 'xin store forget' keeps them 'xin store forget --include-manifests' removes
  them. shared stores keep their manifests unless pruned. Commit along the way, included an
  export of this chat, and I'll keep step out for a bit and check on you later

● Recorded in the spec and D-146; committed with this export. Then on to the seams and the
simulator (see the following commits).

[The user stepped away. Work continued, committed step by step:]

1. **O-1 confirmed and fixed** (`a_failed_remake_fails_later_users_too` in
   xin-graph/tests/graph.rs reproduced it with the real sandbox: `xin build` panicked).
   `Transfers` remembers per version what a failed remake didn't make; a later user fails
   at once. Safety net: jobs still waiting for objects when nothing runs or is queued fail,
   saying it is a bug in xin, so a version always ends.
2. **Seams:** `Context.sup` is a `Builder` (Supervisor implements it), `Context.remotes` a
   list of `RemoteTier`s (Remote implements it). No behaviour change.
3. **Simulator:** `eval::simulate` holds the engine's tasks and runs one at a time, chosen by
   a seed; new versions arrive after k tasks. `xin_graph::sim`: a builder writing outputs
   through the real store (deterministic, fixed, differs, fails; refs for closures),
   remotes that are stores with a script (down, failing downloads), `World`, and checks of
   the spec's properties. Removing the O-1 fix makes the simulator report
   `L-1: top2 waited for objects nothing would bring`.
4. **O-5 confirmed and fixed** (a new version used an old version's maker and panicked),
   together with **O-4** (an input nothing can bring is glued from an attached store, or
   the job fails at once naming it).
5. **Scenario language and fuzzer:** `xin-graph/src/sim/scenario.rs` (reference in its module
   docs), scenarios in `xin-graph/tests/scenarios/*.scn`, `sim::generate` for random ones
   (`fuzz_small_worlds`). The fuzzer's first failures were all in the checker (I-2 too
   strict for superseded versions and failed waiters; a closure over absent objects), and
   one unrealistic world (a remote whose objects referred to collected ones: `trash` now
   collects as GC would). New finding **O-7**: D-50's download fallback to "the next remote
   that announced the object" rarely has anywhere to go, because later remotes are never
   asked for what an earlier one had.

---

❯ o-7: ask the next remote. yeah, that stray file is my bug, I' will clean it up later. O-3.
  Not sure how that'd be an unusual scenaria, after a gc in an attached store? Then the
  attached store only provides the manifest, but not the bytes, and we're back to the 'can
  we download this, do we need to build it, where is it placed' decision. O-6 needs
  correction - we should prefer our remotes to upstream, upstream bitrots. I think a formal
  quint model before the implementation might be useful?

● Agreed on all four. Recorded: O-7 decided (a failed download asks the later remotes for the
producer's IH, one lookup per remote for all such IHs); O-3 reframed as the mainstream case
of an attached store after its GC; O-6 corrected (our stores and remotes before upstream,
also when the bytes are needed); placement opened as Q-23 (proposed: where the producer is
placed, D-43). A Quint model of the target semantics before implementing: yes.

❯ don't forget to add quint to the nix flake then.

● Added `pkgs.quint` to the dev shell. Wrote `docs/resolution.qnt` (D-146 with supersede,
O-3, O-7) and `tools/resolution_check.py`: properties over random runs, witnesses (the
interesting states are reached), mutants (planted bugs are caught). The model found one
thing: a remake that gives other bytes must not block its job within the running version.
Details in the spec, Part VI.

---

❯ Go on

● Implementing D-146 in the evaluator. On the way: with an export, `wanted` was its whole
input tree (`target.jobs`), so every remote hit in it was downloaded; now it is the jobs the
view links and those nothing evaluated uses.

[Changed lookup.rs (a realisation counts without its bytes; an attached one without bytes is
`AttachedHit::Known`), transfers.rs (sources in D-146 order: announced remote, probe of the
remotes not asked yet, remake, fail; O-7), engine.rs (probe step; remakes wait apart from the
job; downloads start after remakes are queued), run.rs (wanted, lazy, `known` at the report,
supersede doesn't carry a non-lazy job without its bytes). New state `known` in the CLI and
snapshots.]

Found while doing it: a remake waited under the job's own id and overwrote a wanted job's
wait for its outputs; downloads queued by a remake started only after the next event (in the
simulator, never: the run ended unreported; with threads, after a timeout); a probe marked
all remotes as asked although it stops at the first hit, so O-7 failed again on that path.

[Then the store's half: GC keeps manifests (`Store::trash`), `trash_with_manifest` for
`xin store forget --include-manifests` and objects replaced; `xin store prune` removes the
manifests of absent objects no kept snapshot or needed job reaches. Build lines say `known`
as a job settles without its bytes. Test: `gc_keeps_manifests_and_prune_removes_them`.]

❯ continue

[O-6: a pinned fetch whose content isn't here or in an attached store asks each remote by
its IH and downloads the closure from the first that has it, before upstream (`leaf.rs`,
`from_remotes`). Still eager: a pinned fetch known without its bytes is left for later.
Test: upstream deleted, the fetch comes from the remote; without the remote it fails.]

[Fuzzing 1,500 more worlds found one stall (seed 1654): a wanted job made again while a new
version arrives that keeps it; the new version takes the running remake over, nothing in it
waits for the outputs, and the job never settled. Now the remake settles it (built, or
failed). Kept as `remake-taken-over.scn`; the 1,500 worlds pass.]

❯ "Now it's the jobs the result view links, plus the jobs nothing else uses." - please
  explain the 'jobs nothing else uses' part, why are they wanted.

● The sinks are D-50's old rule, kept as the fallback for evaluations without a view (the
library's `evaluate` without targets, the simulator). In the CLI every evaluation names an
export, evaluates only its input tree, and links its leaves: the jobs nothing else evaluated
uses are exactly those leaves, so the rule adds nothing there.

❯ that's fine. continue,

[Lazy pinned fetches: a pinned fetch only builds use is known from a realisation (project,
attached, remote) and its bytes come on demand: from a remote, else downloaded again (our
remotes, then upstream, against the pin), reported as `fetched`. Makers are builds or
fetches now. Found: fetches queued by a remake started only in the next round, and with no
fork hosts or interrupt flag the loop blocks in `recv()` for good: fetches and downloads now
start last in the round. Tests: `a_collected_fetch_is_downloaded_again_only_when_needed`,
the remote test extended.]

❯ I want the safety net, then the simulator extension. For Q-23, tell me what's a producer

● An object's producer is the job whose run made it (build, fetch, ingest): the node whose
realisation maps its IH to outputs including the object. "Bytes go where their producer is
placed" means a build with `store=` (D-43) gets its outputs back into that attached store
when they are downloaded or made again, closure first; without `store=`, the project store.

[Safety net: with nothing running, work queued and no delay pending, the loop takes one more
round, then fails what waits as a bug in xin, so the version ends. Checked by breaking fetch
starts on purpose: the test then fails at once with that message instead of hanging. The
simulator gets no second round.]

[Simulator extension: fetch nodes are real `file://` fetches from the world's `upstream/`
folder; the language gains `fetch`, `upstream <id> changes|gone|back` and `expect fetches`;
the generator makes up to two fetches. I-2 now covers upstream downloads. A lazy fetch
hidden by a down remote is now a soft miss. The fuzzer found:
- seed 65: a checker gap (a soft-missed fetch fetched from a remote counted as unneeded);
- seed 320: a real bug: a remake was a task of the version that started it, so a new
  version cancelled it and a job of the new version waiting for its objects failed
  "cancelled". Remakes now go on across versions, like downloads; the seed-1654 arms are
  gone, since no version takes a remake over any more. Scenario
  `remake-outlives-its-version.scn`; also a checker gap for inputs of known inputs' remakes.]

[Fuzz seed 663: a generator mistake (a URL that goes makes results depend on whether a
down remote answered): such scenarios aren't confluent. 1,000 worlds from 663 pass.]

❯ on Q-23, yes place them where their producers say

[Q-23: a placed job's downloaded outputs go into its store (if writable) and are glued
home; remakes already placed. Statuses cached/known/fetched carry `into`, recorded as the
snapshot's `store` (fixing a remote hit recording the remote's name there, which `xin
check` looked for as an attached store). Objects that come in another's closure go with
it (fuzz seed 35); the status then says where they are. Simulator: placement in the
builder and the language (`in <store>`, `expect p in <store>`), property P-1,
`placed-downloads.scn`; a mutation (downloads at home) is caught by P-1.]

❯ what happens when an url delivers the wrong data for a pinned fetch, but we still have
  further mirrors in the list? I think it should fail, and it be up to the user to remove the
  offending url if the other mirrors are still good.

● It already fails (D-88): the first URL that downloads is used, and content that differs
from the pin is an error, not a reason to try the next. But the hint said "upstream
changed? `xin lock update` to re-pin", which with mirrors would pin the wrong content: with
mirrors listed it now says to remove that URL if the others still serve the pinned content.
Test: a bad first URL before a good mirror fails, naming the first.

[Fuzz seed 2451 (with placement): `forget` took a glue stub a glued object still referred
to (it scanned only manifests here), and with it the only manifest the project could read:
the closure broke. Glued objects are referrers now; a trashed stub keeps its manifest here.]

[Fuzz seed 2470: a checker false positive (a later version gave f1 another URL; knowable is
keyed by IH now). Seed 2959: two jobs make the same object and one uses the other; the one
asked to make it again waited for itself (the stall net caught it as L-1). Every job that
makes an object is kept as a maker, and one whose remake waits for the object is passed
over.]

[Fuzz seed 3890: a checker gap (a wanted fetch superseded mid-download: credited by its
pinned IH now).]

❯ For the remote hits not being 'claimed locally', what's the hold up for xin check? and yes,
  if we can't write to the remote store, that's certainly a top level warning to the user

● `xin check` compares a rerun with the result's claim in the store, and skips a job without
one (D-93); D-50 wrote no local claim for remote hits, so trust stayed revocable (drop a
key, its results stop counting). Asked how check should cover them: "Write plain local
claims".

[Remote hits are claimed locally once their outputs are here (in the placed store if they
went there); a hit whose bytes never came is asked again next run. A placed job whose store
can't be written to gets its bytes in the project store, listed in `Evaluation::unplaced`,
and `xin build` warns. Simulator: read-only attached stores (fills and GC through a writable
handle), `expect unplaced`; scenarios `remote-hit-claimed.scn`, `placed-readonly.scn`.]

