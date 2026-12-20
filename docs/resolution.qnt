// The resolution model (D-146, docs/resolution-spec.md Part III and VI): identity first,
// bytes on demand. Check it (properties, witnesses, mutants) with
//   python3 tools/resolution_check.py
// or one property with
//   quint run docs/resolution.qnt --invariant=all_props --max-samples=20000 --max-steps=40
//
// Abstractions (each says what is left out, and why that is safe for what is checked):
// - An IH is (node, epoch): the epoch is the version in which the node or one of its
//   ancestors last changed. Jobs are deterministic, so equal epochs mean equal inputs.
// - An OH is (node, epoch, run). Run 0 is the job's bytes; run 1 the other bytes a
//   nondeterministic job (`differs`) gives when run *again* (a remake). Its first run is
//   run 0 wherever it happens: the conflict path (D-4, O-1) is a remake that differs.
// - One output per job. Waves, admission and priorities are left out: they batch and order
//   work, they don't decide what is done. Interrupt and drain are out of scope.
// - Tiers: P (the project store), S (an attached store), remotes r1, r2, asked in that order.
//   A realisation in P or S counts without its bytes (D-146, O-3); a remote answers only
//   claims whose outputs it has (D-48). A remote is down or up, changing at any time.
// - Sources of a demanded object, in order (Q-20, O-7): S has it (glue); the first remote
//   that has it, is up and hasn't failed for it this version (download, with its closure);
//   its producer known in this version (remake; a pinned fetch downloading upstream is the
//   same); else it is gone, and what needs it fails.
module resolution {
  // ---------------------------------------------------------------- an instance
  pure val NODES: Set[str] = Set("a", "b", "c", "d", "e")
  pure val DEPS: str -> Set[str] =
    Map("a" -> Set(), "b" -> Set("a"), "c" -> Set("b"), "d" -> Set("a", "c"), "e" -> Set("a"))
  // The inputs a job's output refers to: its runtime closure.
  pure val REFS: str -> Set[str] =
    Map("a" -> Set(), "b" -> Set("a"), "c" -> Set(), "d" -> Set("c"), "e" -> Set("a"))
  pure val WANTED: Set[str] = Set("d", "e")
  pure val REMOTES: List[str] = List("r1", "r2")
  pure val REMOTE_SET: Set[str] = Set("r1", "r2")
  pure val TIERS: List[str] = List("P", "S", "r1", "r2")
  pure val MAX_VERSION: int = 1

  // ---------------------------------------------------------------- types
  type IH = (str, int)
  type OH = (str, int, int)

  type Phase =
    | Waiting
    | MustRun
    | Running
    | Known(OH)
    | Built(OH)
    | Failed
    | Skipped
    | Blocked

  type Src =
    | Idle
    | Downloading(str)
    | Remaking
    | Gone

  type Hit =
    | NoHit
    | Conflicted
    | Found(OH)

  type State = {
    // the world
    real: str -> Set[(IH, OH)],
    bytes: str -> Set[OH],
    refs: OH -> Set[OH],
    down: Set[str],
    fails: Set[str],
    differs: Set[str],
    // the evaluator
    version: int,
    epoch: str -> int,
    phase: str -> Phase,
    demand: Set[OH],
    src: OH -> Src,
    tried: OH -> Set[str],
    producer: OH -> IH,
    remakes: Set[str],
    running: Set[str],
    remakeFor: str -> OH,
    remakeInputs: str -> Set[OH],
    // bookkeeping for the properties
    p0: Set[OH],
    everDemanded: Set[OH],
    built: Set[OH],
    downloads: OH -> int,
  }

  var s: State

  // ---------------------------------------------------------------- helpers
  pure def closure(refs: OH -> Set[OH], xs: Set[OH]): Set[OH] =
    range(0, 6).foldl(xs, (acc, _i) =>
      acc.union(acc.map(o => if (refs.keys().contains(o)) refs.get(o) else Set()).flatten()))

  pure def descendants(c: str): Set[str] =
    range(0, 6).foldl(Set(c), (acc, _i) =>
      acc.union(NODES.filter(n => DEPS.get(n).exists(d => acc.contains(d)))))

  pure def ok(p: Phase): bool = match p {
    | Known(_) => true
    | Built(_) => true
    | _ => false
  }

  pure def settled(p: Phase): bool = match p {
    | Waiting => false
    | MustRun => false
    | Running => false
    | _ => true
  }

  pure def valueOf(st: State, n: str): Set[OH] = match st.phase.get(n) {
    | Known(o) => Set(o)
    | Built(o) => Set(o)
    | _ => Set()
  }

  // A job's inputs, with their closure.
  pure def inputs(st: State, n: str): Set[OH] =
    closure(st.refs, DEPS.get(n).map(d => valueOf(st, d)).flatten())

  pure def here(st: State): Set[OH] = st.bytes.get("P")

  pure def srcOf(st: State, o: OH): Src =
    if (st.src.keys().contains(o)) st.src.get(o) else Idle

  pure def triedOf(st: State, o: OH): Set[str] =
    if (st.tried.keys().contains(o)) st.tried.get(o) else Set()

  pure def lookupIn(st: State, t: str, ih: IH): Hit =
    if (st.down.contains(t)) NoHit
    else {
      val outs = st.real.get(t).filter(p => p._1 == ih).map(p => p._2)
      if (outs.size() == 0) NoHit
      else if (outs.size() > 1) Conflicted
      else {
        val o = outs.getOnlyElement()
        // A server answers only claims whose outputs it has (D-48).
        if (REMOTE_SET.contains(t) and not(closure(st.refs, Set(o)).subseteq(st.bytes.get(t))))
          NoHit
        else Found(o)
      }
    }

  pure def lookup(st: State, ih: IH): Hit =
    TIERS.foldl(NoHit, (acc, t) => if (acc == NoHit) lookupIn(st, t, ih) else acc)

  pure def demanded(st: State, xs: Set[OH]): State =
    { ...st, demand: st.demand.union(xs), everDemanded: st.everDemanded.union(xs) }

  // The producer is known in this version, with these outputs: it can run again.
  pure def remakeable(st: State, o: OH): bool =
    st.producer.keys().contains(o) and {
      val ih = st.producer.get(o)
      st.epoch.get(ih._1) == ih._2 and st.phase.get(ih._1) == Known(o)
    }

  // ---------------------------------------------------------------- transitions
  pure def decided(st: State, n: str): State =
    if (DEPS.get(n).exists(d => not(ok(st.phase.get(d)))))
      { ...st, phase: st.phase.set(n, Skipped) }
    else {
      val ih = (n, st.epoch.get(n))
      match lookup(st, ih) {
        | NoHit => demanded({ ...st, phase: st.phase.set(n, MustRun) }, inputs(st, n))
        | Conflicted => { ...st, phase: st.phase.set(n, Blocked) }
        | Found(o) => {
          val want: Set[OH] = if (WANTED.contains(n)) closure(st.refs, Set(o)) else Set()
          demanded({ ...st, phase: st.phase.set(n, Known(o)), producer: st.producer.put(o, ih) }, want)
        }
      }
    }

  pure def canDecide(st: State, n: str): bool =
    st.phase.get(n) == Waiting and DEPS.get(n).forall(d => settled(st.phase.get(d)))

  action decide(n: str): bool = all { canDecide(s, n), s' = decided(s, n) }

  // A demanded object that isn't here gets a source (in the order of the module docs).
  pure def sourced(st: State, o: OH): State =
    if (st.bytes.get("S").contains(o))
      { ...st, bytes: st.bytes.set("P", here(st).union(closure(st.refs, Set(o)))) }
    else {
      val rs = REMOTES.select(r =>
        not(st.down.contains(r)) and st.bytes.get(r).contains(o) and not(triedOf(st, o).contains(r)))
      if (rs.length() > 0) { ...st, src: st.src.put(o, Downloading(rs[0])) }
      else if (remakeable(st, o)) {
        val n = st.producer.get(o)._1
        val ins = inputs(st, n)
        demanded({
          ...st,
          src: st.src.put(o, Remaking),
          remakes: st.remakes.union(Set(n)),
          remakeFor: st.remakeFor.put(n, o),
          remakeInputs: st.remakeInputs.put(n, ins),
        }, ins)
      } else { ...st, src: st.src.put(o, Gone) }
    }

  pure def canSource(st: State, o: OH): bool =
    st.demand.contains(o) and not(here(st).contains(o)) and srcOf(st, o) == Idle

  action source(o: OH): bool = all { canSource(s, o), s' = sourced(s, o) }

  pure def downloadingFrom(st: State, o: OH): str = match srcOf(st, o) {
    | Downloading(r) => r
    | _ => ""
  }

  action downloadOk(o: OH): bool = {
    val r = downloadingFrom(s, o)
    all {
      r != "",
      val n = if (s.downloads.keys().contains(o)) s.downloads.get(o) else 0
      s' = {
        ...s,
        bytes: s.bytes.set("P", here(s).union(closure(s.refs, Set(o)))),
        src: s.src.put(o, Idle),
        downloads: s.downloads.put(o, n + 1),
      },
    }
  }

  action downloadFails(o: OH): bool = {
    val r = downloadingFrom(s, o)
    all {
      r != "",
      s' = { ...s, src: s.src.put(o, Idle), tried: s.tried.put(o, triedOf(s, o).union(Set(r))) },
    }
  }

  pure def canStartRun(st: State, n: str): bool =
    st.phase.get(n) == MustRun and inputs(st, n).subseteq(here(st))

  action startRun(n: str): bool = all {
    canStartRun(s, n),
    s' = { ...s, phase: s.phase.set(n, Running) },
  }

  pure def ran(st: State, n: str): State = {
    val ih = (n, st.epoch.get(n))
    if (st.fails.contains(n)) { ...st, phase: st.phase.set(n, Failed) }
    else {
      val o = (n, ih._2, 0)
      val others = st.real.get("P").filter(p => p._1 == ih and p._2 != o)
      val refsO = REFS.get(n).map(d => valueOf(st, d)).flatten()
      val st2 = {
        ...st,
        real: st.real.set("P", st.real.get("P").union(Set((ih, o)))),
        bytes: st.bytes.set("P", here(st).union(Set(o))),
        built: st.built.union(Set(o)),
        refs: st.refs.put(o, refsO),
        producer: st.producer.put(o, ih),
      }
      // Another claim for the IH: a conflict, which blocks (D-4, D-22).
      if (others.size() > 0) { ...st2, phase: st2.phase.set(n, Blocked) }
      else { ...st2, phase: st2.phase.set(n, Built(o)) }
    }
  }

  action endRun(n: str): bool = all {
    s.phase.get(n) == Running,
    s' = ran(s, n),
  }

  pure def canStartRemake(st: State, n: str): bool =
    st.remakes.contains(n) and not(st.running.contains(n))
      and st.remakeInputs.get(n).subseteq(here(st))

  action startRemake(n: str): bool = all {
    canStartRemake(s, n),
    s' = { ...s, running: s.running.union(Set(n)) },
  }

  pure def remade(st: State, n: str): State = {
    val o = st.remakeFor.get(n)
    val ih = (o._1, o._2)
    val base = { ...st, running: st.running.exclude(Set(n)), remakes: st.remakes.exclude(Set(n)) }
    if (st.fails.contains(n)) { ...base, src: base.src.put(o, Gone) }
    else if (st.differs.contains(n)) {
      // Other bytes: a conflict, recorded in the store. The job keeps its identity for this
      // version (its users were decided against it), the object is gone, and what needs it
      // fails naming it (resolution spec O-1, O-2). The next version's lookup blocks the job.
      val o2 = (o._1, o._2, 1)
      {
        ...base,
        src: base.src.put(o, Gone),
        real: base.real.set("P", base.real.get("P").union(Set((ih, o2)))),
        bytes: base.bytes.set("P", here(base).union(Set(o2))),
        built: base.built.union(Set(o2)),
        refs: base.refs.put(o2, if (base.refs.keys().contains(o)) base.refs.get(o) else Set()),
      }
    } else {
      {
        ...base,
        src: base.src.put(o, Idle),
        real: base.real.set("P", base.real.get("P").union(Set((ih, o)))),
        bytes: base.bytes.set("P", here(base).union(Set(o))),
        built: base.built.union(Set(o)),
      }
    }
  }

  action endRemake(n: str): bool = all {
    s.running.contains(n),
    s' = remade(s, n),
  }

  pure def gone(st: State, o: OH): bool = srcOf(st, o) == Gone and not(here(st).contains(o))

  // What needs a gone object fails: a job that must run, a wanted job, a queued remake.
  pure def canFailMissing(st: State, n: str): bool =
    st.phase.get(n) == MustRun and inputs(st, n).exists(i => gone(st, i))

  pure def canFailWanted(st: State, n: str): bool =
    WANTED.contains(n) and ok(st.phase.get(n))
      and closure(st.refs, valueOf(st, n)).exists(i => gone(st, i))

  pure def canFailRemake(st: State, n: str): bool =
    st.remakes.contains(n) and not(st.running.contains(n))
      and st.remakeInputs.get(n).exists(i => gone(st, i))

  action failMissing(n: str): bool = all {
    canFailMissing(s, n),
    s' = { ...s, phase: s.phase.set(n, Failed) },
  }

  action failWanted(n: str): bool = all {
    canFailWanted(s, n),
    s' = { ...s, phase: s.phase.set(n, Failed) },
  }

  action failRemake(n: str): bool = all {
    canFailRemake(s, n),
    s' = {
      ...s,
      remakes: s.remakes.exclude(Set(n)),
      src: s.src.put(s.remakeFor.get(n), Gone),
    },
  }

  action flip(r: str): bool = all {
    s' = { ...s, down: if (s.down.contains(r)) s.down.exclude(Set(r)) else s.down.union(Set(r)) },
  }

  // A new version (D-53): job `c` changed, so did everything downstream of it. Kept jobs keep
  // an ok status (a wanted one only with its bytes here) or go on running; the rest is
  // decided again. Downloads and running remakes go on; what is per version is forgotten:
  // demand, failed sources, queued remakes (resolution spec O-1, O-5).
  pure def kept(st: State, n: str): bool =
    ok(st.phase.get(n))
      and not(WANTED.contains(n) and not(closure(st.refs, valueOf(st, n)).subseteq(here(st))))

  pure def versioned(st: State, c: str): State = {
    val v = st.version + 1
    val ch = descendants(c)
    {
      ...st,
      version: v,
      epoch: NODES.mapBy(n => if (ch.contains(n)) v else st.epoch.get(n)),
      phase: NODES.mapBy(n =>
        if (ch.contains(n)) Waiting
        else if (st.phase.get(n) == Running) Running
        else if (kept(st, n)) st.phase.get(n)
        else Waiting),
      demand: Set(),
      src: st.src.keys().mapBy(o => match st.src.get(o) {
        | Downloading(r) => Downloading(r)
        | Remaking => if (st.running.exists(m => st.remakeFor.get(m) == o)) Remaking else Idle
        | _ => Idle
      }),
      tried: st.tried.keys().mapBy(_o => Set()),
      remakes: st.running,
    }
  }

  action newVersion: bool = all {
    s.version < MAX_VERSION,
    nondet c = NODES.oneOf()
    s' = versioned(s, c),
  }

  // ---------------------------------------------------------------- the start
  pure val REFS0: OH -> Set[OH] =
    NODES.map(n => (n, 0, 0)).mapBy(o => REFS.get(o._1).map(d => (d, 0, 0)))

  pure def objects(ns: Set[str]): Set[OH] = ns.map(n => (n, 0, 0))

  // A tier holds an object only with its closure (A-1, the commit order).
  pure def closed(ns: Set[str]): Set[OH] =
    objects(ns).filter(o => closure(REFS0, Set(o)).subseteq(objects(ns)))

  pure def claims(ns: Set[str]): Set[(IH, OH)] = ns.map(n => ((n, 0), (n, 0, 0)))

  action init: bool = {
    nondet rP = NODES.powerset().oneOf()
    nondet cP = NODES.powerset().oneOf()
    nondet rS = NODES.powerset().oneOf()
    nondet r1 = NODES.powerset().oneOf()
    nondet r2 = NODES.powerset().oneOf()
    nondet bP = NODES.powerset().oneOf()
    nondet bS = NODES.powerset().oneOf()
    nondet b1 = NODES.powerset().oneOf()
    nondet b2 = NODES.powerset().oneOf()
    nondet fails = NODES.powerset().oneOf()
    nondet differs = NODES.powerset().oneOf()
    nondet down = REMOTE_SET.powerset().oneOf()
    // `cP`: jobs with a second, conflicting claim in the project store.
    val alt: Set[(IH, OH)] = cP.intersect(rP).map(n => ((n, 0), (n, 0, 1)))
    s' = {
      real: Map("P" -> claims(rP).union(alt), "S" -> claims(rS), "r1" -> claims(r1), "r2" -> claims(r2)),
      bytes: Map("P" -> closed(bP), "S" -> closed(bS), "r1" -> closed(b1), "r2" -> closed(b2)),
      refs: REFS0,
      down: down,
      fails: fails,
      differs: differs,
      version: 0,
      epoch: NODES.mapBy(_n => 0),
      phase: NODES.mapBy(_n => Waiting),
      demand: Set(),
      src: Map(),
      tried: Map(),
      producer: Map(),
      remakes: Set(),
      running: Set(),
      remakeFor: Map(),
      remakeInputs: Map(),
      p0: closed(bP),
      everDemanded: Set(),
      built: Set(),
      downloads: Map(),
    }
  }

  pure val ALL_OH: Set[OH] = tuples(NODES, 0.to(MAX_VERSION), 0.to(1))

  val allSettled: bool = NODES.forall(n => settled(s.phase.get(n)))

  val busy: bool =
    s.running.size() > 0 or s.remakes.size() > 0
      or s.src.keys().exists(o => match s.src.get(o) {
        | Downloading(_) => true
        | Remaking => true
        | _ => false
      })

  val done: bool = allSettled and not(busy)
    and s.demand.forall(o => here(s).contains(o) or gone(s, o))
    and NODES.forall(n => not(WANTED.contains(n) and ok(s.phase.get(n)))
      or closure(s.refs, valueOf(s, n)).forall(i => here(s).contains(i)))

  action step: bool = any {
    nondet n = NODES.oneOf()
    any {
      decide(n),
      startRun(n),
      endRun(n),
      startRemake(n),
      endRemake(n),
      failMissing(n),
      failWanted(n),
      failRemake(n),
    },
    nondet o = ALL_OH.oneOf()
    any { source(o), downloadOk(o), downloadFails(o) },
    nondet r = REMOTE_SET.oneOf()
    flip(r),
    newVersion,
    all { done, s' = s },
  }

  // ---------------------------------------------------------------- properties
  // Some step other than a remote going up or down can be taken.
  val canMove: bool =
    NODES.exists(n => or {
      canDecide(s, n), canStartRun(s, n), s.phase.get(n) == Running,
      canStartRemake(s, n), s.running.contains(n),
      canFailMissing(s, n), canFailWanted(s, n), canFailRemake(s, n),
    })
    or ALL_OH.exists(o => canSource(s, o) or downloadingFrom(s, o) != "")

  // L-1: a version always ends. Until it is done, something can happen (a remote that is down
  // stays down here as long as the run likes: it is skipped, never waited for).
  val noStuck: bool = done or canMove

  // I-2, demand: bytes are demanded only for a reason. Derived from the phases, not from how
  // demand was built: the inputs of jobs that must run (or ran), the outputs of wanted jobs
  // with their closure, the inputs of remakes. Per version: a new version forgets demand.
  pure def justified(st: State): Set[OH] = {
    val ran = NODES.filter(n => match st.phase.get(n) {
      | MustRun => true
      | Running => true
      | Built(_) => true
      | Failed => true
      | Blocked => true
      | _ => false
    })
    val wantedOuts = st.producer.keys().filter(o => {
      val ih = st.producer.get(o)
      WANTED.contains(ih._1) and st.epoch.get(ih._1) == ih._2
    })
    val remade = st.remakeFor.keys().filter(n => {
      val o = st.remakeFor.get(n)
      st.epoch.get(n) == o._2
    })
    ran.map(n => inputs(st, n)).flatten()
      .union(closure(st.refs, wantedOuts))
      .union(remade.map(n => st.remakeInputs.get(n)).flatten())
  }

  val demandJustified: bool = s.demand.subseteq(justified(s))

  // I-1: a job runs only with its inputs here.
  val runsHaveInputs: bool =
    NODES.forall(n => s.phase.get(n) == Running implies inputs(s, n).subseteq(here(s)))

  // I-3: an object is downloaded once.
  val downloadedOnce: bool = s.downloads.keys().forall(o => s.downloads.get(o) <= 1)

  // I-2: bytes come only when demanded (or were here, or were built here).
  val noNeedlessBytes: bool =
    here(s).subseteq(s.p0.union(closure(s.refs, s.everDemanded)).union(s.built))

  // I-4: a skipped job has an input that didn't succeed.
  val skipsAreExact: bool =
    NODES.forall(n => s.phase.get(n) == Skipped implies DEPS.get(n).exists(d => not(ok(s.phase.get(d)))))

  // At the end, a wanted job that succeeded has its bytes here, with their closure.
  val wantedHere: bool =
    done implies NODES.forall(n => not(WANTED.contains(n) and ok(s.phase.get(n)))
      or closure(s.refs, valueOf(s, n)).subseteq(here(s)))

  // I-1 for remakes.
  val remakesHaveInputs: bool = s.running.forall(m => s.remakeInputs.get(m).subseteq(here(s)))

  // ---------------------------------------------------------------- witnesses
  // States the properties must be checked in. Each is reachable: `quint run
  // --invariant=no_<name>` must find a violation (tools/resolution_check.py checks it).
  // A job known without its bytes at the end: identity first, bytes on demand.
  val known_without_bytes: bool =
    done and NODES.exists(n => match s.phase.get(n) {
      | Known(o) => not(here(s).contains(o))
      | _ => false
    })
  // A download failed and the next remote gave the object (O-7).
  val next_remote: bool =
    s.downloads.keys().exists(o => s.tried.keys().contains(o) and s.tried.get(o).size() > 0)
  // A demanded object came from running its producer again.
  val remade_ok: bool =
    s.built.exists(o => s.producer.keys().contains(o) and s.phase.get(o._1) == Known(o))
  // A second version finished, with a wanted job ok.
  val second_version_done: bool =
    done and s.version == 1 and WANTED.forall(n => ok(s.phase.get(n)))

  val no_known_without_bytes: bool = not(known_without_bytes)
  val no_next_remote: bool = not(next_remote)
  val no_remade_ok: bool = not(remade_ok)
  val no_second_version_done: bool = not(second_version_done)

  val all_props: bool = and {
    noStuck,
    demandJustified,
    runsHaveInputs,
    downloadedOnce,
    noNeedlessBytes,
    skipsAreExact,
    wantedHere,
    remakesHaveInputs,
  }
}
