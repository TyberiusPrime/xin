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
