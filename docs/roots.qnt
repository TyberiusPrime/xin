// The roots model (D-41, D-42, D-43, D-45, D-115, D-146): what keeps a placed result alive in
// a shared store, and when a GC there may take it. Check it (properties, known bugs, witnesses,
// mutants) with
//   python3 tools/roots_check.py
// or one property with
//   quint run docs/roots.qnt --invariant=all_props --max-samples=20000 --max-steps=40
//
// It follows the code, not the design: each action names what it stands for. The `FIX_*`
// switches model the fixes of the bugs it found (D-152): true, as the code is now; false, as it
// was (tools/roots_check.py checks that each one off breaks a property).
//
// Abstractions (each says what is left out, and why that is safe for what is checked):
// - One project store P and one shared store S it attaches. A job has one output, the same
//   object whenever it runs (deterministic, one version): an object is named by its job.
//   So a job's recipe inputs are always outputs of the same snapshot, and P's rooting of
//   recipe inputs never decides anything here. Other projects' roots in S only keep more
//   alive: left out.
// - P holds an object as a real object or as a stub into S (glue, D-10). It is *available*
//   if real, or a stub whose object S has.
// - S's liveness: the project's root (`roots/<project>.json`) and the temp roots of running
//   processes, closed over `refs` (`Store::gc`). P's liveness (`Snapshots::All`): every
//   snapshot's outputs but its ephemeral jobs', and the recipe inputs of its jobs but those
//   (`snapshot_roots`), closed over `refs`. The result view's links are left out: they only
//   keep more alive in P.
// - Builders A and B are `xin build`s (or `xin watch` versions) of the same project, which
//   may overlap: nothing serialises them. A job settles after the jobs it depends on, in the
//   same build: with its bytes (found, glued, built), or known without them (D-146: a
//   realisation is known, nothing needs the bytes). G is `xin store gc` in P: exclusive while
//   it collects (`gc.lock`, no other leases), then it refreshes the roots after letting go of
//   the lock.
// - A root refresh (`refresh_root_in`) is two steps: read P's stubs into S and what the graph
//   wants placed there (`wanted_in`, from the history), then replace the root file.
// - Within one action a process sees the store as it is: protect-then-check against GC
//   (`protect` waits for a running GC) makes glueing and committing atomic with respect to
//   S's GC. Trimming, pruning, D-151's removal (P's own copies only) and failed attempts are
//   left out.
module roots {
  // ---------------------------------------------------------------- an instance
  pure val JOBS: Set[str] = Set("x", "y", "z")
  // A job's recipe inputs (`inputs`), and the inputs its output refers to (`refs`).
  pure val DEPS: str -> Set[str] = Map("x" -> Set(), "y" -> Set("x"), "z" -> Set("y"))
  pure val REFS: str -> Set[str] = Map("x" -> Set(), "y" -> Set("x"), "z" -> Set())
  pure val BUILDERS: Set[str] = Set("A", "B")
  pure val PROCS: Set[str] = Set("A", "B", "G")
  pure val MAX_SNAPS: int = 4

  // ---------------------------------------------------------------- fixes (D-152; false: the code before)
  // Both are needed (D-152). Not enough instead: an interrupted build refreshing too (a killed
  // one doesn't), or a build protecting in S what it uses through a stub (already gone).
  // F-1: a refresh reads the stubs and replaces the root in one step, under a lock that glueing
  // (F-2) takes too.
  pure val FIX_REFRESH_LOCK: bool = true
  // F-2: glueing adds the objects to the project's root before it makes the stubs, so the root
  // covers every stub even if the process dies before refreshing.
  pure val FIX_ROOT_FIRST: bool = true

  // ---------------------------------------------------------------- types
  type Phase =
    | Idle
    | Running
    | Read(Set[str])
    | Wrote

  type Proc = {
    phase: Phase,
    snap: int,
    made: Set[str],
    // the graph it builds: which jobs are placed in S, which are ephemeral
    placed: Set[str],
    eph: Set[str],
  }

  type Snapshot = { outs: Set[str], eph: Set[str], done: bool }

  type State = {
    pReal: Set[str],
    pStub: Set[str],
    sReal: Set[str],
    sRoot: Set[str],
    temp: str -> Set[str],
    snaps: List[Snapshot],
    procs: str -> Proc,
    // the graph now
    placed: Set[str],
    eph: Set[str],
    // bookkeeping for the properties: since P's GC, nothing but its refresh and S's GC
    // happened; its refresh was written; the last step was S's GC after that.
    dirty: bool,
    gcRefreshed: bool,
    checked: bool,
    // in the state before: what P's snapshots keep that was available; what each running
    // build had settled with its bytes
    prevKept: Set[str],
    prevUsed: str -> Set[str],
  }

  var s: State

  // ---------------------------------------------------------------- helpers
  pure def refsOf(xs: Set[str]): Set[str] = xs.map(j => REFS.get(j)).flatten()

  pure def closure(xs: Set[str]): Set[str] = {
    val a = xs.union(refsOf(xs))
    val b = a.union(refsOf(a))
    b.union(refsOf(b))
  }

  pure def available(st: State): Set[str] = st.pReal.union(st.pStub.intersect(st.sReal))

  pure def doneOuts(st: State): Set[str] =
    st.snaps.foldl(Set(), (acc, sn) => if (sn.done) acc.union(sn.outs) else acc)

  // `snapshot_roots`: the outputs of every job but the ephemeral ones, and every job's recipe
  // inputs but the ephemeral jobs' outputs.
  pure def snapRoots(sn: Snapshot): Set[str] = {
    val dropped = sn.outs.intersect(sn.eph)
    sn.outs.exclude(dropped).union(sn.outs.map(j => DEPS.get(j)).flatten().exclude(dropped))
  }

  // What P's GC keeps (`Snapshots::All`).
  pure def pLive(st: State): Set[str] =
    closure(st.snaps.foldl(Set(), (acc, sn) => acc.union(snapRoots(sn))))

  // `wanted_in`: the latest results of the jobs the graph places in S, ephemeral ones left out
  // (D-115).
  pure def wanted(st: State, placed: Set[str], eph: Set[str]): Set[str] =
    placed.exclude(eph).intersect(doneOuts(st))

  pure def allTemp(st: State): Set[str] = PROCS.map(p => st.temp.get(p)).flatten()

  pure def isRead(ph: Phase): bool = match ph { | Read(_) => true | _ => false }
  pure def readSet(ph: Phase): Set[str] = match ph { | Read(rd) => rd | _ => Set() }

  pure def busy(st: State, p: str): bool = st.procs.get(p).phase != Idle

  pure def used(st: State, p: str): Set[str] =
    if (busy(st, p)) closure(st.procs.get(p).made).intersect(available(st)) else Set()

  // Every step goes from `st` to `nx`: remember what `st` kept and used.
  pure def after(st: State, nx: State): State =
    { ...nx, prevKept: pLive(st).intersect(available(st)), prevUsed: BUILDERS.mapBy(p => used(st, p)) }

  pure def touched(st: State): State = { ...st, dirty: true, checked: false }

  // ---------------------------------------------------------------- a build
  // `snapshot::begin`: the snapshot is in the history at once (HEAD advances), its jobs only
  // when the version is done.
  action start(p: str): bool = all {
    BUILDERS.contains(p),
    not(busy(s, p)),
    s.snaps.length() < MAX_SNAPS,
    s' = after(s, touched({
      ...s,
      snaps: s.snaps.append({ outs: Set(), eph: s.eph, done: false }),
      procs: s.procs.set(p, { phase: Running, snap: s.snaps.length(), made: Set(), placed: s.placed, eph: s.eph }),
    })),
  }

  // Settling job `j` with its bytes: found in P (no temp root: `protect` on a project store
  // does nothing), glued from S (`lookup_attached`: protect, then stubs for its closure),
  // built into S if placed (`copy_closure_from` its refs, commit, glue), else built into P.
  // Also a job settled as known whose bytes are then needed (D-146: made again).
  pure def made(st: State, p: str, j: str): State = {
    val pr = st.procs.get(p)
    val c = closure(Set(j))
    val glued = {
      ...st,
      temp: st.temp.set(p, st.temp.get(p).union(c)),
      pStub: st.pStub.union(c.exclude(st.pReal)),
      sRoot: if (FIX_ROOT_FIRST) st.sRoot.union(c.exclude(st.pReal)) else st.sRoot,
    }
    val st2 =
      if (available(st).contains(j)) st
      else if (st.sReal.contains(j)) glued
      else if (pr.placed.contains(j)) { ...glued, sReal: st.sReal.union(c) }
      else { ...st, pReal: st.pReal.union(Set(j)), pStub: st.pStub.exclude(Set(j)) }
    touched({ ...st2, procs: st2.procs.set(p, { ...pr, made: pr.made.union(Set(j)) }) })
  }

  pure def canMake(st: State, p: str, j: str): bool = {
    val pr = st.procs.get(p)
    and {
      BUILDERS.contains(p),
      pr.phase == Running,
      DEPS.get(j).subseteq(pr.made),
      not(pr.made.contains(j)) or not(available(st).contains(j)),
      // Running it needs its inputs' bytes (they would be made again first).
      available(st).contains(j) or st.sReal.contains(j)
        or closure(DEPS.get(j)).subseteq(available(st)),
    }
  }

  action make(p: str, j: str): bool = all { canMake(s, p, j), s' = after(s, made(s, p, j)) }

  // Settling job `j` as known (D-146): a realisation of it is known, its bytes aren't here,
  // and nothing needs them yet.
  action know(p: str, j: str): bool = {
    val pr = s.procs.get(p)
    all {
      BUILDERS.contains(p),
      pr.phase == Running,
      DEPS.get(j).subseteq(pr.made),
      not(pr.made.contains(j)),
      doneOuts(s).contains(j),
      not(available(s).contains(j)),
      s' = after(s, touched({ ...s, procs: s.procs.set(p, { ...pr, made: pr.made.union(Set(j)) }) })),
    }
  }

  // `refresh_roots`, the read: stubs into S, and what the graph wants there as far as S has it.
  action refreshRead(p: str): bool = {
    val pr = s.procs.get(p)
    all {
      pr.phase == Running,
      val rd = s.pStub.union(wanted(s, pr.placed, pr.eph).intersect(s.sReal))
      if (FIX_REFRESH_LOCK) s' = after(s, { ...s, sRoot: rd, procs: s.procs.set(p, { ...pr, phase: Wrote }) })
      else s' = after(s, { ...s, procs: s.procs.set(p, { ...pr, phase: Read(rd) }) }),
    }
  }

  // ... and the write: the root is replaced.
  action refreshWrite(p: str): bool = {
    val pr = s.procs.get(p)
    all {
      isRead(pr.phase),
      s' = after(s, { ...s, sRoot: readSet(pr.phase), procs: s.procs.set(p, { ...pr, phase: Wrote }) }),
    }
  }

  pure def ended(st: State, p: str): State = {
    val pr = st.procs.get(p)
    {
      ...st,
      snaps: st.snaps.replaceAt(pr.snap, { outs: pr.made, eph: pr.eph, done: true }),
      temp: st.temp.set(p, Set()),
      procs: st.procs.set(p, { ...pr, phase: Idle, made: Set() }),
    }
  }

  // The version is done: its snapshot is finished (`finish_with_view`), the lease ends.
  action finish(p: str): bool = all {
    BUILDERS.contains(p),
    s.procs.get(p).phase == Wrote,
    s' = after(s, touched(ended(s, p))),
  }

  // Interrupted (Ctrl-C): `done` finishes the snapshot with what settled, and returns before
  // `refresh_roots`.
  action interrupt(p: str): bool = all {
    BUILDERS.contains(p),
    s.procs.get(p).phase == Running,
    s' = after(s, touched(ended(s, p))),
  }

  // Killed (SIGKILL, OOM, power): the lease ends, nothing else happens. The snapshot was
  // begun but never finished: it names no jobs, so it keeps nothing. The stubs stay.
  action crash(p: str): bool = all {
    BUILDERS.contains(p),
    busy(s, p),
    s' = after(s, touched({
      ...s,
      temp: s.temp.set(p, Set()),
      procs: s.procs.set(p, { ...s.procs.get(p), phase: Idle, made: Set() }),
    })),
  }

  // ---------------------------------------------------------------- the GCs
  // `xin store gc` in P: exclusive (no build runs), collects, lets go of `gc.lock`, then
  // refreshes the roots with the graph as it is then.
  action pGc: bool = all {
    PROCS.forall(p => not(busy(s, p))),
    val live = pLive(s)
    s' = after(s, {
      ...s,
      pReal: s.pReal.intersect(live),
      pStub: s.pStub.intersect(live),
      procs: s.procs.set("G", { phase: Running, snap: 0, made: Set(), placed: s.placed, eph: s.eph }),
      dirty: false,
      gcRefreshed: false,
      checked: false,
    }),
  }

  action gcDone: bool = all {
    s.procs.get("G").phase == Wrote,
    s' = after(s, {
      ...s,
      procs: s.procs.set("G", { ...s.procs.get("G"), phase: Idle }),
      gcRefreshed: not(s.dirty),
      checked: false,
    }),
  }

  // `xin store gc` in S: any time (not exclusive); the roots and temp roots, closed over refs.
  action sGc: bool = all {
    s' = after(s, {
      ...s,
      sReal: s.sReal.intersect(closure(s.sRoot.union(allTemp(s)))),
      checked: s.gcRefreshed and not(s.dirty),
    }),
  }

  // ---------------------------------------------------------------- the graph and moves
  action place(j: str): bool = all {
    s' = after(s, touched({ ...s, placed: if (s.placed.contains(j)) s.placed.exclude(Set(j)) else s.placed.union(Set(j)) })),
  }

  action ephemeral(j: str): bool = all {
    s' = after(s, touched({ ...s, eph: if (s.eph.contains(j)) s.eph.exclude(Set(j)) else s.eph.union(Set(j)) })),
  }

  // `xin store locations makeitso` (D-45), as one step while nothing else runs: every placed
  // job's latest result whose closure P has goes up into S (P keeps its copy); with `remove`,
  // P's copies of what S now has become stubs. Then the roots are refreshed.
  action makeItSo(remove: bool): bool = all {
    PROCS.forall(p => not(busy(s, p))),
    val up = s.placed.intersect(doneOuts(s)).filter(j => closure(Set(j)).subseteq(available(s)))
    val sReal2 = s.sReal.union(closure(up))
    val moved = if (remove) s.placed.intersect(doneOuts(s)).intersect(s.pReal).intersect(sReal2) else Set()
    val st2 = { ...s, sReal: sReal2, pReal: s.pReal.exclude(moved), pStub: s.pStub.union(moved) }
    s' = after(s, touched({ ...st2, sRoot: st2.pStub.union(wanted(st2, st2.placed, st2.eph).intersect(st2.sReal)) })),
  }

  // ---------------------------------------------------------------- the start
  action init: bool = all {
    s' = {
      pReal: Set(),
      pStub: Set(),
      sReal: Set(),
      sRoot: Set(),
      temp: PROCS.mapBy(_p => Set()),
      snaps: List(),
      procs: PROCS.mapBy(_p => { phase: Idle, snap: 0, made: Set(), placed: Set(), eph: Set() }),
      placed: Set(),
      eph: Set(),
      dirty: false,
      gcRefreshed: false,
      checked: false,
      prevKept: Set(),
      prevUsed: BUILDERS.mapBy(_p => Set()),
    },
  }

  action step: bool = any {
    nondet p = PROCS.oneOf()
    any { start(p), refreshRead(p), refreshWrite(p), finish(p), interrupt(p), crash(p) },
    nondet p = BUILDERS.oneOf()
    nondet j = JOBS.oneOf()
    any { make(p, j), know(p, j) },
    pGc,
    gcDone,
    sGc,
    nondet j = JOBS.oneOf()
    any { place(j), ephemeral(j) },
    nondet r = Set(true, false).oneOf()
    makeItSo(r),
  }

  // ---------------------------------------------------------------- properties
  // K-1: what P's snapshots keep and is available stays available: a stub into S whose object
  // S collected is a result lost (the view's links into S dangle, `xin job show` says "not in
  // the store"). (A snapshot may name a result known without its bytes, D-146: that one was
  // never available.)
  val snapshotsKept: bool = s.prevKept.subseteq(available(s))

  // K-2: what a running build settled with its bytes stays available while it runs.
  val buildsKept: bool =
    BUILDERS.forall(p => busy(s, p) implies s.prevUsed.get(p).subseteq(available(s)))

  // K-3: P is closure-complete: what is available has what it refers to available (a job
  // mounting it sees all of it).
  val pClosed: bool = closure(available(s)).subseteq(available(s))

  // C-1: after P's GC with its refresh, then S's GC, with nothing in between, S holds only
  // what P's snapshots keep or what the graph wants placed there (ephemeral jobs not:
  // D-115), with their closure.
  val collected: bool =
    s.checked implies s.sReal.subseteq(closure(pLive(s).union(s.placed.exclude(s.eph).intersect(doneOuts(s)))))

  // S is closure-complete (D-43): it never holds an object without what it refers to.
  val sClosed: bool = closure(s.sReal).subseteq(s.sReal)

  // ---------------------------------------------------------------- witnesses
  // States the properties must be checked in. Each is reachable: `quint run
  // --invariant=no_<name>` must find a violation (tools/roots_check.py checks it).
  // Two builds of the project overlap.
  val overlap: bool = BUILDERS.forall(p => busy(s, p))
  // A placed ephemeral output was collected from S by a checked GC.
  val ephemeral_collected: bool =
    s.checked and s.eph.intersect(s.placed).exists(j => doneOuts(s).contains(j) and not(s.sReal.contains(j)))
  // A checked GC of S kept a placed result that P has a stub for.
  val placed_kept: bool = s.checked and s.pStub.intersect(s.sReal).intersect(pLive(s)).size() > 0
  // makeitso without --remove: P and S both hold a placed result, and S's root wants it.
  val wanted_copy: bool = s.pReal.intersect(s.sReal).intersect(s.sRoot).size() > 0
  // A build settled a job as known, then glued a job that refers to it from S.
  val glued_onto_known: bool =
    BUILDERS.exists(p => busy(s, p) and s.procs.get(p).made.contains("y") and s.pStub.contains("y") and s.sReal.contains("y"))

  val no_overlap: bool = not(overlap)
  val no_ephemeral_collected: bool = not(ephemeral_collected)
  val no_placed_kept: bool = not(placed_kept)
  val no_wanted_copy: bool = not(wanted_copy)
  val no_glued_onto_known: bool = not(glued_onto_known)

  val all_props: bool = and {
    snapshotsKept,
    buildsKept,
    pClosed,
    collected,
    sClosed,
  }
}
