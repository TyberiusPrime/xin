 ▐▛███▛█   Claude Code v2.1.334
▝▜██████▀  Opus 5.5 · Claude Pro
 ▝▝   ▝▝   /project/xin


❯ When the user goes 'xin check <node>', we start by checking it's upstreams.   
  That's probably not what the user had it mind. Also, should 'xin check diff'  
  be 'xin job diff'?                                                            

  Searched for 2 patterns, listed 1 directory, ran 4 shell commands (ctrl+o to expand)
  ⎿  Loaded CLAUDE.md

● Checking how xin check resolves targets and what xin job subcommands exist.

  Searched for 3 patterns, ran 2 shell commands (ctrl+o to expand)

● You're right on the first one. The second I'd only half-agree with, because of
  a naming clash.

  1. xin check <node> checks everything the node needs

  scope() (xin-cli/src/check.rs:468) passes the targets to graph.target() and
  keeps t.jobs. That is the whole closure, as xin build uses it. The order rule
  then makes it worse: jobs checked least go first, and the upstream jobs are
  usually the ones checked least. So xin check align/s1 spends its time (and its
  --budget) on fetches, references and so on before it gets to align/s1. Also,
  if an upstream job differs, the job you named is skipped ("its input …
  differs"), so you never learn anything about the job you asked for.

  Taking from build the rule "a target brings what it needs" was a mistake. A
  build needs the inputs; a check doesn't. It reuses the existing results as
  cache hits, which the code already relies on ("a checked job that one of them
  needs is only its input now"). D-93 also has "nothing is checked downstream of
  a difference", but that's about what goes after a job that differs. It isn't
  a reason to pull upstream jobs into a check.

  What I'd change:
  - Targets mean only the jobs named: the target's leaves, meaning the job ids,
    the jobs a glob matches, and the jobs an export lists.
  - --deps opts into the closure, for "is this whole subtree reproducible?"
  - No targets stays as it is: every job of the build.
  - xin check report <targets> does the same, so the report covers exactly what
    a check with the same arguments would run.
  - D-93 gets amended.

  2. xin check diff → xin job diff?

  It does belong under xin job: it's about one job, like show and log, while
  check report is about a whole tree. D-93 already plans to put "reproduced ×n"
  into xin job show.

  The catch is that xin snapshot diff <from> <to> already exists and compares
  two builds. Next to it, xin job diff <job> reads like "how did this job change
  between snapshots", which is a command we may well want later. So I'd move it
  but give it a name that says what it compares, e.g. xin job differs <job> or
  xin job runs --diff <job>. I'd keep xin check diff as a hidden alias for a
  while. About 25 places in code and docs mention it.

  Should I implement part 1 as described, and which name do you want for part 2?

✻ Worked for 32s · done 9:19 AM

❯ Agree on 1.                                                                   
  on 2, yes there's two questions here. How did a job's definition change (i.e. 
  diffing the json nodes), and 'How did it's output change between jobs'        
  (essentially just a recursive diff of the o/ folders).                        
  And then theres 'how do it's conflicting outputs differ', which is what xin   
  check has.                                                                    

  Ran 1 shell command (ctrl+o to expand)

● Part 1 is agreed, so I'll implement it now and lay out a proposal for part 2
  at the end.

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin/xin-cli/src/check.rs'…)
  ⎿  Updated xin/xin-cli/src/check.rs +35 -8
      30  pub(crate) struct CheckArgs {
      31      #[command(subcommand)]
      32      cmd: Option<CheckCmd>,
      33 -    /// Exports, job ids or globs (quoted: `'align/*'`), with t
         -he jobs they need, as for `build`                              
      34 -    /// (default: every job of the build checked).             
      33 +    /// Exports, job ids or globs (quoted: `'align/*'`): their 
         +jobs, not what they need (that                                 
      34 +    /// too with `--deps`). Default: every job of the build.   
      35      #[arg(add = ArgValueCompleter::new(complete::jobs))]
      36      targets: Vec<String>,
      37 +    /// Check the jobs the targets need too, as `build` would b
         +uild them.                                                     
      38 +    #[arg(long)]                                               
      39 +    deps: bool,                                                
      40      /// Check this build: `HEAD`, `HEAD~n`, a bookmark or a sna
          pshot hash prefix [default: the
      41      /// latest].
      42      #[arg(add = ArgValueCompleter::new(complete::snapshots), lo
          ng, visible_alias = "snapshot")]
     ...
       98          /// Exports, job ids or globs, as for `xin check` (def
           ault: every job of the build).
       99          #[arg(add = ArgValueCompleter::new(complete::jobs))]
      100          targets: Vec<String>,
      101 +        /// The jobs the targets need too, as for `xin check -
          +-deps`.                                                       
      102 +        #[arg(long)]                                          
      103 +        deps: bool,                                           
      104          /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash pr
           efix [default: the latest].
      105          #[arg(add = ArgValueCompleter::new(complete::snapshots
           ), long, visible_alias = "snapshot")]
      106          snap: Option<String>,
     ...
      126      match &a.cmd {
      127          Some(CheckCmd::Report {
      128              targets,
      129 +            deps,                                             
      130              snap,
      131              json,
      132              kinds,
     ...
      138                  &cx.store_path,
      139                  snap.as_ref(),
      140                  targets,
      141 +                *deps,                                        
      142                  &kinds.kinds(),
      143                  *json,
      144              )
     ...
      396      entries: BTreeMap<String, BTreeMap<String, Value>>,
      397      /// The jobs of the kinds asked for, sorted.
     … +66 lines (ctrl+o to expand)

● That above expression came out convoluted; simplifying it.

● Bash(python3 - <<'EOF'
      p='xin/xin-cli/src/check.rs'…)
  ⎿  575:fn evidences(store: &Store, sc: &Scope) -> Res<BTreeMap<String, Re
     sult<Evidence, String>>> {
     697:    let evs = evidences(store, &sc)?;
     1390:    for (id, ev) in evidences(store, &sc)? {
  ⎿  Updated xin/xin-cli/src/check.rs +2 -7
      521          if deps {
      522              (closure, vec![])
      523          } else {
      524 -            let named: BTreeSet<&String> = t.jobs.iter().colle
          -ct();                                                         
      525 -            let above = closure.iter().filter(|id| !named.cont
          -ains(id)).cloned();                                           
      526 -            (above.clone().collect::<Vec<_>>(), vec![])       
      527 -                .0                                            
      528 -                .is_empty()                                   
      529 -                .then(|| ())                                  
      530 -                .map_or((t.jobs.clone(), above.collect()), |_|
          - (t.jobs.clone(), vec![]))                                    
      524 +            let above = closure.into_iter().filter(|id| !t.job
          +s.contains(id));                                              
      525 +            (t.jobs.clone(), above.collect())                 
      526          }
      527      };
      528      above.retain(|id| matches!(kinds.admit(&graph.nodes[id]),
           Some(Ok(()))));

● Now make evidences take the ids to look at, so the run can use the jobs above
  the targets for its "an input differs" rule.

  Ran 3 shell commands · 1 failed (ctrl+o to expand)

● Builds cleanly. Now the tests: what xin-cli/tests/check.rs asserts about
  targets.

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Updating the test that relied on the closure, and adding assertions for the
  new behaviour.

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/check.rs'…)
  ⎿  fn checks_find_what_differs_and_remember_what_was_reproduced() {
         if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
             return;
     … +137 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/check.rs +14 -5
      408      );
      409      let o = xin(dir, &["build"]);
      410      assert!(o.status.success(), "{}", text(&o));
      411 -    let o = xin(dir, &["check", "a"]);                        
      412 -    assert!(o.status.success(), "{}", text(&o));              
      411 +    // A target is checked without what it needs.             
      412 +    let o = xin(dir, &["check", "b"]);                        
      413 +    let out = text(&o);                                       
      414 +    assert!(o.status.success(), "{out}");                     
      415 +    assert!(out.contains("1 same, 0 differ;"), "{out}");      
      416 +    let o = xin(dir, &["check", "report", "b"]);              
      417 +    let out = text(&o);                                       
      418 +    assert!(out.contains(": 1 job"), "{out}");                
      419 +    let o = xin(dir, &["check", "report", "--deps", "b"]);    
      420 +    let out = text(&o);                                       
      421 +    assert!(out.contains(": 2 jobs"), "{out}");               
      422 
      414 -    // `a` needs one more run, `b` two: in round 2, `a` is onl
          -y `b`'s input (a cache hit),                                  
      415 -    // and stays checked.                                     
      416 -    let o = xin(dir, &["check", "--times", "2", "b"]);        
      423 +    // With --deps, `a` needs one more run, `b` two: in round 
          +2, `a` is only `b`'s input (a                                 
      424 +    // cache hit), and stays checked.                         
      425 +    let o = xin(dir, &["check", "--deps", "--times", "2", "b"]
          +);                                                            
      426      let out = text(&o);
      427      assert!(o.status.success(), "{out}");
      428      assert!(out.contains("--- round 2: 1 job again"), "{out}")
           ;

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/check.rs'…)
  ⎿     Compiling xin-cli v0.1.0 (/project/xin/xin/xin-cli)
         Finished `test` profile [unoptimized + debuginfo] target(s) in 2.2
     2s
     … +16 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/check.rs +8
      257          "{out}"
      258      );
      259 
      260 +    // Named on its own, what uses a job that differs still is
          +n't checked.                                                  
      261 +    let o = xin(dir, &["check", "after"]);                    
      262 +    let out = text(&o);                                       
      263 +    assert!(                                                  
      264 +        out.contains("unchecked after: its input rand differs"
          +) && !out.contains("rand  known"),                            
      265 +        "{out}"                                               
      266 +    );                                                        
      267 +                                                              
      268      // More runs on request; --per-group limits them.
      269      let o = xin(dir, &["check", "--times", "2", "--per-group",
            "1", "det/*"]);
      270      let out = text(&o);
  ⎿  (timeout 10m)

● They pass suspiciously fast. Checking whether the sandbox tests actually ran.

  Searched for 1 pattern (ctrl+o to expand)

● The tests ran for real. Now the docs: the D-93 text, a new decision, the
  how-to, and the generated reference.

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='docs/design.md'…)
  ⎿  docs/content/how-to/check-reproducibility.md:14:$ xin check --deps fig
     ures      # these, and what they need
     docs/content/reference/ui/status-line.md:95:The counts are those of th
     e jobs being checked now, with the jobs they need. `f` lists the
  ⎿  Updated docs/design.md +17 -2
      2939  a conflict (D-22). `xin verify` stays the name for rehashing
            objects (§6.2): "are the bytes
      2940  intact?", not "does it reproduce?".
      2941  - **What is checked:** the jobs of a snapshot (HEAD, or `--sn
            ap`): the targets as `xin build`
      2942 -  takes them (exports, job ids, globs) with the jobs they nee
           -d, or without targets every job                              
      2943 -  that build evaluated. Which kinds: `--include`/`--exclude` 
           -with `builds`, `placed`,                                     
      2942 +  takes them (exports, job ids, globs), but not the jobs they
           + need unless `--deps` (D-165), or                            
      2943 +  without targets every job that build evaluated. Which kinds
           +: `--include`/`--exclude` with `builds`, `placed`,           
      2944    `netbuilds`, `fetches` (repeatable or comma-separated). The
             default is builds and placed
      2945    builds; netbuilds and fetches only on request, as their res
            ult is what the network gave, and
      2946    so a difference there says more about a source than about t
            he project. `ingests` and
     ...
      4573    name now).
      4574  - **Not (yet):** a one-file literal in `inputs=` stays the di
            rectory (D-85).
      4575 
      4576 +**D-165. `xin check <targets>` checks the targets, not what t
           +hey need** (refines D-93;                                    
      4577 +implemented: `scope` in `xin-cli/src/check.rs`; the test     
      4578 +`a_later_round_leaves_the_inputs_it_needs_as_checked`). D-93 
           +took the targets as `xin build`                              
      4579 +does, with their closure. A build needs its inputs; a check d
           +oesn't, as the inputs' results                               
      4580 +are there (a cache hit, or rebuilt when forgotten). With the 
           +closure, `xin check align/s1` spent                          
      4581 +its time and `--budget` on the fetches and references upstrea
           +m first, since the least checked                             
      4582 +go first, and when one of those differed, it never got to the
           + job asked about.                                            
      4583 +- **Targets are their jobs:** the jobs named, matched by a gl
           +ob, or listed by an export.                                  
      4584 +  `--deps` adds what they need, as before. Without targets no
           +thing changes: every job of the                              
      4585 +  build. `xin check report` takes `--deps` too, so it reports
           + what a check with the same                                  
      4586 +  arguments would run.                                       
      4587 +- **An input that differs still stops a check** of what uses 
           +it (D-93's "downstream of a                                  
      4588 +  difference"): the jobs the targets need, of the kinds check
           +ed, are looked at for that,                                  
      4589 +  though not run.                                            
      4590 +                                                             
      4591  **D-164. An output's file that is a file of an input is a har
            d link of it; `xin.pick_file`
      4592  takes one file out of a node** (implemented: `seal_sharing` a
            nd `link_over` in
      4593  `xin-store/src/seal.rs`, `Store::shareable` and `commit_from`
             in `store.rs`, the call in
  ⎿  Updated docs/content/how-to/check-reproducibility.md +2 -1
      10 
      11  ```console
      12  $ xin check                     # every job of the latest build
      13 -$ xin check figures 'align/*'   # these, and what they need    
      13 +$ xin check figures 'align/*'   # only these jobs              
      14 +$ xin check --deps figures      # these, and what they need    
      15  $ xin check --times 3           # until each result was reprodu
          ced three times
      16  ```
      17 

  Ran 1 shell command (ctrl+o to expand)

● That status-line note is about the evaluation's counts, which still include
  the inputs as cache hits, so it stays. Regenerating the reference and running
  the full suite and clippy:

● Bash(python3 docs/gen_reference.py 2>&1 | tail -3 && cd xin && cargo clippy -q
      --all-targets 2>&1 | tail -20 && cargo nextest run 2>&1 | tail -6)
  ⎿      Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.09
     s
     wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     … +10 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/cli.md +15 -9
      540 
      541  Arguments:
      542    [TARGETS]...
      543 -          Exports, job ids or globs (quoted: `'align/*'`), wit
          -h the jobs they need, as for `build`                          
      544 -          (default: every job of the build checked)           
      543 +          Exports, job ids or globs (quoted: `'align/*'`): the
          +ir jobs, not what they need (that too                         
      544 +          with `--deps`). Default: every job of the build     
      545 
      546  Options:
      547        --store <STORE>
     ...
      554            [default: auto]
      555            [possible values: auto, always, never]
      556 
      557 +      --deps                                                  
      558 +          Check the jobs the targets need too, as `build` woul
          +d build them                                                  
      559 +                                                              
      560        --no-status
      561            No status line at the bottom of the terminal (`build
           `, `watch`, `check`)
      562 
     ...
      635            Exports, job ids or globs, as for `xin check` (defau
           lt: every job of the build)
      636 
      637  Options:
      635 -      --snap <SNAP>                                           
      636 -          `HEAD`, `HEAD~n`, a bookmark or a snapshot hash pref
          -ix [default: the latest]                                      
      637 -                                                              
      638 -          [alias: --snapshot]                                 
      638 +      --deps                                                  
      639 +          The jobs the targets need too, as for `xin check --d
          +eps`                                                          
      640 
      641        --store <STORE>
      642            The store to operate on [default: `.xin/store` in th
           e project root (for `build`) or in the
     ...
      648            [default: auto]
      649            [possible values: auto, always, never]
      650 
      651 +      --snap <SNAP>                                           
      652 +          `HEAD`, `HEAD~n`, a bookmark or a snapshot hash pref
          +ix [default: the latest]                                      
      653 +                                                              
      654 +          [alias: --snapshot]                                 
      655 +                                                              
      656        --json
     … +17 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

  Ran 2 shell commands (ctrl+o to expand)

● I've done part 1 and committed it (swnzkmux).

  Part 1: xin check <targets> now checks only the targets
  - Without --deps: a target means the jobs named, the jobs a glob matches, or
    the jobs an export lists. Their inputs are used as they are, or rebuilt if
    they were forgotten.
  - With --deps: the targets plus everything they need, as before.
  - No targets: every job of the build, unchanged.
  - xin check report takes --deps as well, so it reports the same set a check
    with the same arguments would run.
  - An input that already differs still blocks the job that uses it, even when
    the input isn't part of the check. Otherwise xin check after would spend a
    run on a job whose recipe is going to change anyway.
  - Docs: D-165 is new and the D-93 text is amended. I also updated the how-to
    and regenerated the CLI reference.
  - Tests: one test relied on the old behaviour and now uses --deps. I added
    assertions for "a target only", for report with and without --deps, and for
    "a named job whose input differs isn't run". The full test suite passes
    (sandbox tests included) and clippy is clean.

  Part 2: the three questions

  Two of your three questions are the same operation. "How did its output change
  between versions" and "how do its conflicting outputs differ" both compare
  two output trees of one job; they only pick the two sides differently. The
  definition diff is a different kind of comparison, but it belongs next to the
  output diff when comparing versions. I'd make it one command:

  - xin job diff <job> [<from>] [<to>] compares two versions of the job across
    snapshots (HEAD~n, bookmarks, hash prefixes). The default would be the
    version before its last change against the latest one.
    - Definition: a diff of the node JSON. It also needs to name inputs whose
      recipe changed. A node's JSON can be identical while an input's recipe
      changed, because inputs are referenced by job id. So it would print
      something like input align/s1: new recipe (xin job diff align/s1).
    - Outputs: the recursive file diff, built from the stored file listings,
      with a diff/diffoscope command for the first file that differs.
    - --recipe or --outputs shows only one of the two parts.
  - xin job diff <job> --conflict compares the job's accepted result with each
    other result its runs gave. That is today's xin check diff, using the same
    output-diff code. The recipe is the same by definition, so there's no
    definition part. The DIFFERS line in xin check's output would suggest this
    command.
  - xin check diff would be removed.

  Three things to decide:
  1. Conflicts: a --conflict flag, or its own subcommand like xin job conflict 
     <job>? I lean towards the flag, because it's the same output with different
     sides.
  2. Removing xin check diff: drop it outright, or keep it as a hidden alias for
     a while?
  3. Default when there's a conflict: should xin job diff <job> with no
     snapshots show the conflict when the job has one? That's convenient, but
     the meaning of the command would then depend on the job's state. I'd keep
     the default as the version comparison.

✻ Baked for 2m 38s · done 9:26 AM
❯ --conflict flag. remove xin check diff. default is always 'last vs 2nd to     
  last successfull' run, comparison with conflict always needs --conflict. What 
  if we ran check thrice and now have 2 conflicting outputs (3 counting the     
  original one)                                                                 

● Before designing the three-output case, I'll check how today's xin check diff
  handles more than one other result.

  Ran 1 shell command (ctrl+o to expand)

● Today's xin check diff compares the accepted result with each other result in
  turn. If three checks gave two different outputs besides the original, you get
  two blocks, each against the accepted result. Runs that gave the same output
  are merged into one. That works, but the reader has to work out across blocks
  which files vary and in how many ways.

  Proposal for --conflict with several results:

  $ xin job diff rand --conflict
  rand: 3 results from 4 runs (same recipe)
    A  oh_3f…  runs 1, 3   accepted
    B  oh_9c…  run 2
    C  oh_51…  run 4

  files that vary:
    noise       3 versions (A, B, C)
    stats.tsv   2 versions (A, C; B = A)

  A vs B:
    differs: noise  (32 B each)
    compare: "diffoscope …/A/noise …/B/noise"
  A vs C:
    differs: noise, stats.tsv
    compare: …

  - The run list comes first: each distinct output gets a letter, with the runs
    that gave it. The run numbers are the ones in xin job log --list, so each
    one leads to its log. When two results differ, the logs usually show why (a
    seed, a timestamp, the thread count).
  - Then the files that vary across all results. With three or more results this
    is the useful view: it shows which files are nondeterministic and which
    only appear to be.
  - Then each other result against the accepted one. Diffing every pair would
    grow quadratically and mostly repeat itself.
  - --conflict B C picks one pair, by letter or by run number.

  Open question about the default: "last vs second-to-last successful run"
  clashes with your rule that conflicts need --conflict. Right after xin check 
  --times 3, the last two successful runs are both check runs of the same
  recipe. So the default would either show nothing or show a conflict. I'd have
  the default compare the latest run with the latest successful run of a
  different recipe. Check runs of the same recipe would never count, and the
  default always answers "what changed since the job last changed": the
  definition first, then the outputs. Is that what you meant?

  If you agree with both, I'll implement it: xin job diff and --conflict, xin 
  check diff removed, its hint in xin check's output changed, a new D-166, and
  the tests moved over.

✻ Cooked for 20s · done 9:31 AM

❯ agreed                                                                        

● Implementing it. I'll start with how xin job log lists and numbers runs.

  Searched for 2 patterns, ran 4 shell commands (ctrl+o to expand)

● Still in the design stage: I'm working out how to read and diff two versions
  of a job's definition. Checking whether graph JSON can hold floats, which the
  store's JSON reader rejects.

  Ran 1 shell command (ctrl+o to expand)

● Graphs hold no floats, so the store's JSON reader will do. I'll put xin job 
  diff in its own module and move the output-tree comparison there from
  check.rs. Next, the helpers it uses:

  Ran 2 shell commands (ctrl+o to expand)

● Next I'll look at how the tree helpers are used inside check.rs before moving
  them.

  Ran 1 shell command (ctrl+o to expand)

● Now the xin job dispatch, jobs/latest_job, and Node::deps:

  Ran 1 shell command (ctrl+o to expand)

● Before writing the module I need to know whether three results of one recipe
  can arise at all: a check doesn't rerun a job already known to differ.
  Checking the store's claim and record API:

  Searched for 1 pattern (ctrl+o to expand)

● Within one store a check can't produce a third result, so the extra results
  must come from claims made elsewhere; I'm adding a unit test with made-up
  trees for the grouping logic. Next I'm writing a shared run list in log.rs so
  the run numbers match xin job log. · summary

● Bash(python3 - <<'EOF'
      p='xin-cli/src/log.rs'…)
  ⎿  4:mod accessed;
     5:mod build;
     6:mod check;
     … +22 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/log.rs +21 -7
      546 
      547  /// Every IH job `job` had in the snapshots of the history, in
            the order they first appear.
      548  /// A renamed job (D-95) starts over: the old id's runs are un
           der the old id.
      549 -fn versions(store: &Store, job: &str) -> Res<Vec<Ih>> {       
      549 +pub(crate) fn versions(store: &Store, job: &str) -> Res<Vec<Ih
          +>> {                                                          
      550      let mut seen = std::collections::BTreeSet::new();
      551      let mut ihs = Vec::new();
      552      for e in store.history().pass()? {
     ...
      566      Ok(ihs)
      567  }
      568 
      569 -struct Run {                                                  
      570 -    ih: Ih,                                                   
      571 -    rel: String,                                              
      572 -    rec: BTreeMap<String, Value>,                             
      569 +pub(crate) struct Run {                                       
      570 +    pub(crate) ih: Ih,                                        
      571 +    pub(crate) rel: String,                                   
      572 +    pub(crate) rec: BTreeMap<String, Value>,                  
      573  }
      574 
      575 +/// The runs of `ihs`, in the order `xin job log` numbers them
          + (by start time).                                             
      576 +pub(crate) fn runs_of(store: &Store, ihs: &[Ih]) -> Res<Vec<Ru
          +n>> {                                                         
      577 +    let mut runs = Vec::new();                                
      578 +    for ih in ihs {                                           
      579 +        for (rel, rec) in store.exec_records(ih).pass()? {    
      580 +            if let Value::Object(rec) = rec {                 
      581 +                runs.push(Run { ih: *ih, rel, rec });         
      582 +            }                                                 
      583 +        }                                                     
      584 +    }                                                         
      585 +    runs.sort_by_key(|r| r.int("start_ms"));                  
      586 +    Ok(runs)                                                  
      587 +}                                                             
      588 +                                                              
      589  impl Run {
      576 -    fn int(&self, k: &str) -> i64 {                           
      590 +    pub(crate) fn int(&self, k: &str) -> i64 {                
      591          match self.rec.get(k) {
      592              Some(Value::Int(i)) => *i,
     … +8 lines (ctrl+o to expand)

● Now the module itself:

● Write(xin/xin-cli/src/job_diff.rs)
  ⎿  Wrote 893 lines to xin/xin-cli/src/job_diff.rs
       1 //! `xin job diff` (D-166): two results of one job, side by side
         . By default its latest successful
       2 //! run and the latest one of an earlier recipe: how the definit
         ion changed (the graph's node,
       3 //! and which inputs got a new recipe), then which files of the 
         outputs differ. With `--conflict`
       4 //! the results one recipe gave (D-93): the accepted one and eac
         h other, and with three or more
       5 //! the files that vary between them.
       6 
     … +887 lines (ctrl+o to expand)

● Now removing the old check diff from check.rs and pointing its hints to the
  new command:

● Bash(python3 - <<'EOF'
      import re…)
  ⎿  xin-cli/src/main.rs:121:    /// made deterministic. `xin check report`
     : how far a tree is checked; `xin check diff
         // D-93
     … +14 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/check.rs +11 -253
      1  //! `xin check` (D-93): run jobs again and compare their outputs
          with their result. A
      2  //! difference is a conflict (D-4, D-22): the jobs that use it w
         ait until the job is made
      3  //! deterministic. Which jobs, in which order: those reproduced 
         least first, one per group
      4 -//! before the rest of it. `xin check report` says how far a tre
        -e is checked, `xin check diff`                                  
      5 -//! which files differ.                                         
      4 +//! before the rest of it. `xin check report` says how far a tre
        +e is checked; which files differ is                             
      5 +//! `xin job diff --conflict`'s (D-166).                        
      6 
      7  use crate::err;
      8  use crate::error::{Context, Wrap};
     ...
      110          #[command(flatten)]
      111          kinds: KindArgs,
      112      },
      113 -    /// Which files differ between a job's result and the othe
          -r outputs its runs gave.                                      
      114 -    Diff {                                                    
      115 -        /// A job id.                                         
      116 -        #[arg(add = ArgValueCompleter::new(complete::jobs))]  
      117 -        job: String,                                          
      118 -        /// Look it up in this snapshot instead of the latest 
          -one that has it.                                              
      119 -        #[arg(add = ArgValueCompleter::new(complete::snapshots
          -), long, visible_alias = "snapshot")]                         
      120 -        snap: Option<String>,                                 
      121 -    },                                                        
      113  }
      114 
      115  /// `xin check …`.
     ...
      134                  *json,
      135              )
      136          }
      146 -        Some(CheckCmd::Diff { job, snap }) => {               
      147 -            let s = cx.open()?;                               
      148 -            let snap = resolve_given(&s, snap.as_deref())?;   
      149 -            diff(&s, &cx.store_path, job, snap.as_ref())      
      150 -        }                                                     
      137          None => {
      138              // First: it may re-execute us in a delegated scop
           e, which would lose an open store's lease.
      139              let sup = supervisor()?;
     ...
      177      }
      178  }
      179 
      194 -fn get<'a>(m: &'a BTreeMap<String, Value>, k: &str) -> Option<
          -&'a Value> {                                                  
     … +296 lines (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  error[E0603]: type alias `Jobs` is private
        --> xin-cli/src/job_diff.rs:216:56
         |
     … +36 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/main.rs +3 -2
      12  mod format;
      13  mod interrupt;
      14  mod job;
      15 +mod job_diff;                                                  
      16  mod keys;
      17  mod lock;
      18  mod log;
     ...
      119      /// The jobs reproduced least go first, and one of each gr
           oup before the rest of it. Each
      120      /// job is run until its result was reproduced `--times` t
           imes; an interrupted check goes on
      121      /// next time. Different outputs are a conflict: the jobs 
           that use it wait until the job is
      121 -    /// made deterministic. `xin check report`: how far a tree
          - is checked; `xin check diff                                  
      122 -    /// <job>`: which files differ.                           
      122 +    /// made deterministic. `xin check report`: how far a tree
          + is checked; `xin job diff                                    
      123 +    /// <job> --conflict`: which files differ.                
      124      Check(Box<check::CheckArgs>),
      125      // D-72
      126      /// Snapshots (every build is one): list, show, diff, link
           , clone, bookmark.
  ⎿  Updated xin/xin-cli/Cargo.toml +1
      20  xin-store = { version = "0.1.0", path = "../xin-store" }
      21  zstd.workspace = true
      22  landlock = "0.4.8"
      23 +similar = "2.7"                                                
      24 
      25  [[bin]]
      26  name = "xin"
  ⎿  Updated xin/xin-cli/src/job.rs +46
      106          #[arg(add = ArgValueCompleter::new(complete::snapshots
           ), long, visible_alias = "snapshot")]
      107          snap: Option<String>,
      108      },
      109 +    /// How a job's result changed: its definition and its out
          +puts' files.                                                  
      110 +    ///                                                       
      111 +    /// By default its latest successful run against the lates
          +t successful run of an earlier                                
      112 +    /// recipe: the node's fields that changed, the inputs wit
          +h a new recipe, then per output                               
      113 +    /// the files that differ. With `--conflict`, the results 
          +its recipe gave (the accepted one                             
      114 +    /// and the others runs gave, lettered A, B, …), the files
          + that vary between them, and each                             
      115 +    /// against the accepted one.                             
      116 +    Diff {                                                    
      117 +        /// A job id.                                         
      118 +        #[arg(add = ArgValueCompleter::new(complete::jobs))]  
      119 +        job: String,                                          
      120 +        /// What to compare: run numbers (the N of `run N/M` i
          +n `xin job log <job> --history                                
      121 +        /// --list`; one: it against the latest). With `--conf
          +lict`, results: a letter or a run                             
      122 +        /// number of `xin job log <job> --list` (one: it agai
          +nst the accepted result).                                     
      123 +        #[arg(num_args = 0..=2, value_name = "RUN")]          
      124 +        sides: Vec<String>,                                   
      125 +        /// Compare the results one recipe gave: a conflict, a
          +s `xin check` finds it.                                       
      126 +        #[arg(long)]                                          
      127 +        conflict: bool,                                       
      128 +        /// With `--conflict`: the job's recipe in this snapsh
          +ot instead of the latest one that                             
      129 +        /// has it.                                           
      130 +        #[arg(                                                
      131 +            add = ArgValueCompleter::new(complete::snapshots),
      132 +            long,                                             
      133 +            visible_alias = "snapshot",                       
      134 +            requires = "conflict"                             
      135 +        )]                                                    
      136 +        snap: Option<String>,                                 
      137 +    },                                                        
      138      /// A job's states and outputs over the snapshots.
      139      ///
      140      /// With a glob (quoted: `'align/*'`), every matching job'
           s.
     ...
      236                  run,
      237              )?
      238          }
      239 +        JobCmd::Diff {                                        
      240 +            job,                                              
     … +18 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/check.rs +8 -3
      404      /// An ingest or reference: its kind, and the content the 
           build read (D-144).
      405      fn source(&self, id: &str) -> Option<(SourceKind, Oh)> {
      406          match self.graph.nodes.get(id)? {
      407 -            Node::Ingest { .. } | Node::Reference { .. } => cr
          -ate::job_diff::entry_source(self.entries.get(id)?),           
      407 +            Node::Ingest { .. } | Node::Reference { .. } => { 
      408 +                crate::job_diff::entry_source(self.entries.get
          +(id)?)                                                        
      409 +            }                                                 
      410              _ => None,
      411          }
      412      }
     ...
      446  }
      447 
      448  /// The graph of snapshot `snap`.
      447 -pub(crate) fn snapshot_graph(store: &Store, snap: &Snap, m: &B
          -TreeMap<String, Value>) -> Res<Graph> {                       
      449 +pub(crate) fn snapshot_graph(                                 
      450 +    store: &Store,                                            
      451 +    snap: &Snap,                                              
      452 +    m: &BTreeMap<String, Value>,                              
      453 +) -> Res<Graph> {                                             
      454      match m.get("graph") {
      455          Some(Value::Str(g)) => {
      456              let oh = Oh::parse(g).pass()?;
     ...
      1536          ExitCode::SUCCESS
      1537      })
      1538  }
      1533 -                                                             
  ⎿  Updated xin/xin-cli/src/job_diff.rs +14 -16
      12  use fs_err as fs;
      13  use xin_store::{Ih, Oh, Pass, Snap, SourceKind, Store, Value, s
          ource_ih};
      14 
      15 +use crate::Res;                                                
      16  use crate::check::{evidence, get, snapshot_graph, source_eviden
          ce, str_of};
      17  use crate::context::project_of;
      18  use crate::format::{outs, plural, short, snap8, utc};
      19  use crate::log::{Run, runs_of, versions};
      20  use crate::snapshot::{jobs, latest_job, parse_id};
      20 -use crate::Res;                                                
      21 
      22  /// `xin job diff <job> [a] [b]`, or with `conflict` `xin job d
          iff <job> --conflict [a] [b]`.
      23  pub fn diff(
     ...
      127                       `xin job log {q} --history --list`)"
      128                  )
      129              })?;
      130 -            ok.iter()                                         
      131 -                .find(|(i, ..)| *i == n)                      
      132 -                .cloned()                                     
      133 -                .with_context(|| {                            
      134 -                    format!(                                  
      135 -                        "{job} has no successful run {n} (see 
          -`xin job log {q} --history --list`)"                          
      136 -                    )                                         
      137 -                })                                            
      130 +            ok.iter().find(|(i, ..)| *i == n).cloned().with_co
          +ntext(|| {                                                    
      131 +                format!("{job} has no successful run {n} (see 
          +`xin job log {q} --history --list`)")                         
      132 +            })                                                
      133          };
      134          let latest = ok.last().expect("not empty").clone();
      135          let (a, b) = match sides {
     ...
      162          (side(a)?, side(b)?)
      163      };
      164 
      170 -    let ih = |s: &Side| s.ih.map(|ih| format!(", ih_{}", short
          -(&ih))).unwrap_or_default();                                  
      165 +    let ih = |s: &Side| {                                     
      166 +        s.ih.map(|ih| format!(", ih_{}", short(&ih)))         
      167 +            .unwrap_or_default()                              
      168 +    };                                                        
      169      println!("--- {}  {}{}", a.label, a.when, ih(&a));
      170      println!("+++ {}  {}{}", b.label, b.when, ih(&b));
     … +25 lines (ctrl+o to expand)
  ⎿  … +1 file changed
     xin/Cargo.lock

● Bash(sed -i 's/^type Jobs = /pub(crate) type Jobs = /' xin-cli/src/snapshot.rs
      && sed -n 19p xin-cli/src/snapshot.rs && sed -i 's/^    fn state(&self)
      -> &'"'"'stati…)
  ⎿  pub(crate) type Jobs = BTreeMap<String, BTreeMap<String, Value>>;
  ⎿  Updated xin/xin-cli/src/snapshot.rs +1 -1
      16  use crate::format::utc;
      17  use crate::{Res, complete};
      18 
      19 -type Jobs = BTreeMap<String, BTreeMap<String, Value>>;         
      19 +pub(crate) type Jobs = BTreeMap<String, BTreeMap<String, Value>
         +>;                                                             
      20 
      21  #[derive(Subcommand)]
      22  pub(crate) enum SnapshotCmd {
  ⎿  Updated xin/xin-cli/src/check.rs +2 -2
      21 
      22  use crate::context::{Ctx, project_of};
      23  use crate::format::{outs, plural, short, snap8, status};
      24 -use crate::snapshot::{jobs, latest_job, parse_id, resolve_given
         -};                                                             
      24 +use crate::snapshot::{jobs, parse_id, resolve_given};          
      25  use crate::util::{parse_duration, parse_memory, supervisor};
      26  use crate::{Res, complete, interrupt, keys, statusbar, style};
      27 
     ...
      164 
      165  impl Evidence {
      166      /// The word for the state: `differs`, `reproduced`, `unch
           ecked`, `no local runs`.
      167 -    fn state(&self) -> &'static str {                         
      167 +    pub(crate) fn state(&self) -> &'static str {              
      168          if self.conflicted || self.differ > 0 {
      169              "differs"
      170          } else if self.agree >= 2 {
  ⎿  (timeout 10m)

● It builds. Now the unit tests:

  Ran 1 shell command (ctrl+o to expand)

● The unit tests pass. Now the integration tests that used xin check diff:

  Searched for 1 pattern (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      import re…)
  ⎿       Summary [   6.583s] 124 tests run: 124 passed, 1 skipped
  ⎿  Updated xin/xin-cli/tests/check.rs +7 -7
      235          det.iter().filter(|&&d| d < rand).count() == 1,
      236          "one det job before rand, the rest after: {out}"
      237      );
      238 -    assert!(out.contains("files: \"xin check diff 'rand'\""), 
          -"{out}");                                                     
      238 +    assert!(out.contains("files: \"xin job diff 'rand' --confl
          +ict\""), "{out}");                                            
      239      // What uses a job that differs isn't checked: fixing that
            changes its recipe.
      240      assert!(
      241          out.contains("skipped   after: its input rand is confl
           icted"),
     ...
      302      );
      303 
      304      // Which files differ.
      305 -    let o = xin(dir, &["check", "diff", "rand"]);             
      305 +    let o = xin(dir, &["job", "diff", "rand", "--conflict"]); 
      306      let out = text(&o);
      307      assert!(o.status.success(), "{out}");
      308      assert!(
      309          out.contains("differs: noise") && out.contains("compar
           e: "),
      310          "{out}"
      311      );
      312 -    let o = xin(dir, &["check", "diff", "det/s1"]);           
      312 +    let o = xin(dir, &["job", "diff", "det/s1", "--conflict"])
          +;                                                             
      313      assert!(
      314          text(&o).contains("no run gave other outputs (") && te
           xt(&o).contains("; reproduced)"),
      315          "{}",
     ...
      502              && out.contains("same      here"),
      503          "{out}"
      504      );
      505 -    let o = xin(dir, &["check", "diff", "lab/rand"]);         
      505 +    let o = xin(dir, &["job", "diff", "lab/rand", "--conflict"
          +]);                                                           
      506      assert!(text(&o).contains("differs: noise"), "{}", text(&o
           ));
      507 
      508      // Asked for: the source served other content than the pin
           , the netbuild gave other
     ...
      533          out.contains("DIFFERS   net  the network gave other co
           ntent: pinned out"),
      534          "{out}"
      535      );
      536 -    let o = xin(dir, &["check", "diff", "src"]);              
      536 +    let o = xin(dir, &["job", "diff", "src", "--conflict"]);  
      537      assert!(
      538          text(&o).contains("served content with hash"),
      539          "{}",
     … +15 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/prune.rs +2 -2
      385      let out = text(&o);
      386      assert!(o.status.success(), "{out}");
      387      assert!(out.contains("2 jobs not run again yet"), "{out}")
           ;
      388 -    let o = xin(dir, &["check", "diff", "c"]);                
      388 +    let o = xin(dir, &["job", "diff", "c", "--conflict"]);    
      389      assert!(
      390          text(&o).contains("no run gave other outputs"),
      391          "{}",
     ...
      483          "{out}"
      484      );
      485      assert!(!dir.join("results").exists(), "{out}");
      486 -    let o = xin(dir, &["check", "diff", "rand"]);             
      486 +    let o = xin(dir, &["job", "diff", "rand", "--conflict"]); 
      487      assert!(text(&o).contains("differs: noise"), "{}", text(&o
           ));
      488 
      489      // The next build finds the conflict at once.
  ⎿  Updated xin/xin-cli/tests/failed.rs +1 -1
      62          &["job", "show", "shrt"][..],
      63          &["job", "log", "shrt"],
      64          &["job", "enter", "shrt"],
      65 -        &["check", "diff", "shrt"],                            
      65 +        &["job", "diff", "shrt", "--conflict"],                
      66      ] {
      67          let o = xin(dir, cmd);
      68          assert!(
  ⎿  (timeout 10m)

● Everything passes. Next a test for the default mode, and a look at the real
  output. First the test helpers:

  Ran 1 shell command (ctrl+o to expand)

● I'll write the test with loose assertions first and print the real output:
● Bash(cat >> xin-cli/tests/check.rs <<'EOF'…)
  ⎿  ────────────
            START [         ] (1/1) xin-cli::check job_diff_shows_how_a_job
     _changed
     … +92 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/check.rs +53
      694      assert!(o.status.success(), "{out}");
      695      assert!(out.contains("same      big"), "{out}");
      696  }
      697 +                                                              
      698 +#[test]                                                       
      699 +fn job_diff_shows_how_a_job_changed() {                       
      700 +    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() { 
      701 +        return;                                               
      702 +    }                                                         
      703 +    let tmp = tempfile::tempdir().unwrap();                   
      704 +    let dir = tmp.path();                                     
      705 +    let jobs = |script: &str| {                               
      706 +        project(                                              
      707 +            dir,                                              
      708 +            &[                                                
      709 +                ("a", &[("r", "r1")], script, ""),            
      710 +                ("b", &[("a", "a")], "cat $in_a/f > g", ""),  
      711 +            ],                                                
      712 +        )                                                     
      713 +    };                                                        
      714 +    jobs("cat $in_r > f");                                    
      715 +    let o = xin(dir, &["build"]);                             
      716 +    assert!(o.status.success(), "{}", text(&o));              
      717 +    let o = xin(dir, &["job", "diff", "b"]);                  
      718 +    println!("=== one version\n{}", text(&o));                
      719 +                                                              
      720 +    // New data upstream.                                     
      721 +    let o = xin(dir, &["build"]);                             
      722 +    assert!(o.status.success(), "{}", text(&o));              
      723 +    fs::write(dir.join("r1"), "uno").unwrap();                
      724 +    let o = xin(dir, &["build"]);                             
      725 +    assert!(o.status.success(), "{}", text(&o));              
      726 +    for j in ["a", "b", "r1"] {                               
      727 +        let o = xin(dir, &["job", "diff", j]);                
      728 +        println!("=== {j}\n{}", text(&o));                    
      729 +    }                                                         
      730 +    // A new script.                                          
      731 +    jobs("cat $in_r $in_r > f");                              
      732 +    let o = xin(dir, &["build"]);                             
      733 +    assert!(o.status.success(), "{}", text(&o));              
     … +16 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

● The output looks right apart from three cosmetic fixes: "inputs:" sits under
  an empty "definition:", an ingest with changed data is mislabeled, and "the
  build 6dd54d17" should say "snapshot". The 63-second test is next on my list
  to profile. · summary

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● The stat-based ingest cache missed the one to uno change because the size and
  mtime second stayed the same, which is a test artefact rather than a bug in my
  code. I'll rewrite the test with content of a different length, then make the
  three output fixes. · summary

  Ran 1 shell command (ctrl+o to expand)

● Now the test with real assertions in place of the prints:

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/check.rs'…)
  ⎿          FAIL [   2.619s] (1/1) xin-cli::check job_diff_shows_how_a_job
     _changed
         test job_diff_shows_how_a_job_changed ... FAILED
     … +24 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/check.rs +55 -18
      235          det.iter().filter(|&&d| d < rand).count() == 1,
      236          "one det job before rand, the rest after: {out}"
      237      );
      238 -    assert!(out.contains("files: \"xin job diff 'rand' --confl
          -ict\""), "{out}");                                            
      238 +    assert!(                                                  
      239 +        out.contains("files: \"xin job diff 'rand' --conflict\
          +""),                                                          
      240 +        "{out}"                                               
      241 +    );                                                        
      242      // What uses a job that differs isn't checked: fixing that
            changes its recipe.
      243      assert!(
      244          out.contains("skipped   after: its input rand is confl
           icted"),
     ...
      718      let o = xin(dir, &["build"]);
      719      assert!(o.status.success(), "{}", text(&o));
      720      let o = xin(dir, &["job", "diff", "b"]);
      718 -    println!("=== one version\n{}", text(&o));                
      721 +    let out = text(&o);                                       
      722 +    assert!(                                                  
      723 +        o.status.success() && out.contains("all its successful
          + runs (1) had the same recipe"),                              
      724 +        "{out}"                                               
      725 +    );                                                        
      726 
      720 -    // New data upstream.                                     
      727 +    // New data upstream: `a` reads other content, `b` uses an
          + `a` with a new recipe.                                       
      728 +    fs::write(dir.join("r1"), "uno, dos").unwrap();           
      729      let o = xin(dir, &["build"]);
      730      assert!(o.status.success(), "{}", text(&o));
      723 -    fs::write(dir.join("r1"), "uno").unwrap();                
      724 -    let o = xin(dir, &["build"]);                             
      725 -    assert!(o.status.success(), "{}", text(&o));              
      726 -    for j in ["a", "b", "r1"] {                               
      727 -        let o = xin(dir, &["job", "diff", j]);                
      728 -        println!("=== {j}\n{}", text(&o));                    
      729 -    }                                                         
      730 -    // A new script.                                          
      731 +    let o = xin(dir, &["job", "diff", "a"]);                  
      732 +    let out = text(&o);                                       
      733 +    assert!(                                                  
      734 +        out.contains("--- run 1 ")                            
      735 +            && out.contains("+++ run 2 ")                     
      736 +            && out.contains("  the node is the same\n  input r
          +1: new content")                                              
     … +54 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

● That failure is the test's doing, not the code's: project() rewrites r1 to
  "one", so the input really did change again. I'll restore the data after
  rewriting the project.

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/check.rs'…)
  ⎿          PASS [   1.826s] (1/1) xin-cli::check job_diff_shows_how_a_job
     _changed
          Summary [   1.826s] 1 test run: 1 passed, 7 skipped
  ⎿  Updated xin/xin-cli/tests/check.rs +1
      754 
      755      // A new script: the field that changed; run numbers pick 
           the sides.
      756      jobs("cat $in_r $in_r > f");
      757 +    fs::write(dir.join("r1"), "uno, dos").unwrap();           
      758      let o = xin(dir, &["build"]);
      759      assert!(o.status.success(), "{}", text(&o));
      760      let o = xin(dir, &["job", "diff", "a"]);
  ⎿  (timeout 10m)

● Passes. Now tightening the existing conflict test to cover the new layout:

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/check.rs'…)
  ⎿          PASS [  17.743s] (1/1) xin-cli::check checks_find_what_differs
     _and_remember_what_was_reproduced
          Summary [  17.744s] 1 test run: 1 passed, 7 skipped
  ⎿  Updated xin/xin-cli/tests/check.rs +14 -1
      309      let out = text(&o);
      310      assert!(o.status.success(), "{out}");
      311      assert!(
      312 -        out.contains("differs: noise") && out.contains("compar
          -e: "),                                                        
      312 +        out.contains("rand: 2 results from 2 runs (one recipe,
          + ih_")                                                        
      313 +            && out.contains("run 1   accepted")               
      314 +            && out.contains("\nA vs B:\n")                    
      315 +            && out.contains("differs: noise")                 
      316 +            && out.contains("compare: "),                     
      317          "{out}"
      318      );
      319 +    // A pair by run number: the same.                        
      320 +    let o = xin(dir, &["job", "diff", "rand", "--conflict", "1
          +", "2"]);                                                     
      321 +    assert!(text(&o).contains("\nA vs B:\n"), "{}", text(&o));
      322 +    let o = xin(dir, &["job", "diff", "rand", "--conflict", "C
          +"]);                                                          
      323 +    assert!(                                                  
      324 +        !o.status.success() && text(&o).contains("C: not a res
          +ult: a letter (A to B)"),                                     
      325 +        "{}",                                                 
      326 +        text(&o)                                              
      327 +    );                                                        
      328      let o = xin(dir, &["job", "diff", "det/s1", "--conflict"])
           ;
      329      assert!(
      330          text(&o).contains("no run gave other outputs (") && te
           xt(&o).contains("; reproduced)"),
  ⎿  (timeout 10m)

● It passes, but took 17.7 s where it took 1.4 s before. Rerunning to see
  whether that's noise:

  Ran 1 shell command (ctrl+o to expand)

● That was noise: 1.8 s on both reruns. Now the docs that mention xin check 
  diff:

  Ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      import re…)
  ⎿  Updated docs/content/how-to/check-reproducibility.md +8 -3
      38  deterministic; the rest of the graph goes on. See which files d
          iffer:
      39 
      40  ```console
      41 -$ xin check diff align/s07                                     
      41 +$ xin job diff align/s07 --conflict                            
      42  ```
      43 
      44 +It lists the results the job's recipe gave (A, the accepted one
         +, B, C, …) with the runs that                                  
      45 +gave each (`xin job log align/s07 --run N` shows a run's log), 
         +then the files that differ from                                
      46 +A. With three or more results, it also lists the files that var
         +y between them. `xin job diff                                  
      47 +align/s07 --conflict B C` compares two of them.                
      48 +                                                               
      49  Usual causes: timestamps written into files, an unseeded random
           number generator, output
      50  whose order depends on threads, or file names listed in directo
          ry order. Fix the job (seed the
      51  generator, sort the output, set the tool's option for reproduci
          ble output), and its new recipe
     ...
      61  ```
      62 
      63  Data is read again every time you ask, from every file, since i
          t can change at any time. A
      59 -difference isn't a conflict: put the data back, or build with t
         -he new data. `xin check diff                                   
      60 -<ingest>` names the files that differ.                         
      64 +difference isn't a conflict: put the data back, or build with t
         +he new data. `xin job diff                                     
      65 +<ingest> --conflict` names the files that differ.              
  ⎿  Updated docs/design.md +6 -6
      2953      downloaded again and checked against their pin (sha256, c
            ommit). Other content is not a
      2954      conflict: no claim is made for it, and the pin stays what
             the project builds with. The run's
      2955      execution record says `status: "mismatch"` with `detail:
            {expected, got}` (a fetch's are
      2956 -    hashes, a netbuild's OHs; a netbuild's other output stays
           - in the store for `xin check                                 
      2957 -    diff` until collected, a fetch's isn't kept). That record
           - is the evidence: the job                                    
      2956 +    hashes, a netbuild's OHs; a netbuild's other output stays
           + in the store for `xin job                                   
      2957 +    diff --conflict` until collected, a fetch's isn't kept). 
           +That record is the evidence: the job                         
      2958      *differs*, and the user decides whether to take the new c
            ontent (`xin lock update`). A git
      2959      fetch whose commit checks out to another tree does confli
            ct (same commit, other content).
      2960    - Jobs are left out by name on the command line only (`--sk
            ip <glob>`, repeatable), never in
     ...
      3002    anything differs or failed.
      3003  - **Viewing:** one line per job as it settles (`same`, `DIFFE
            RS`, `FAILED`, `unchecked`,
      3004    `skipped`); `xin check report [targets]`, a table by group
            (reproduced, unchecked, differ, no
      3005 -  result), the jobs that differ, the last session, `--json`; 
           -`xin check diff <job>`, per other                            
      3005 +  result), the jobs that differ, the last session, `--json`; 
           +`xin job diff <job> --conflict` (D-166; was `xin job diff --c
           +onflict`), per other                                         
      3006    result the files that differ (from the manifests), and a `d
            iff`/`diffoscope` command for the
      3007    first one. Later: `xin job show` saying "reproduced ×n (hos
            ts …)".
      3008  - **The only way out of a conflict is a deterministic job** (
            resolves Q-19; replaces D-22's
     ...
      3021  file count (in the pretty form about 550 bytes a file: 14 MB
            for a 26k-file source tree), and
      3022  most readers don't need it: closures, GC, `forget` and a serv
            er's lookups want `refs`,
      3023  `nix_refs` and `size`, and decoded every tree to get them. On
            ly sending an object (push, a
      3024 -server's `/v1/o`, a fetch), `xin check diff` and an ingest's 
           -reuse of known file hashes read                              
      3024 +server's `/v1/o`, a fetch), `xin job diff --conflict` and an 
           +ingest's reuse of known file hashes read                     
      3025  the tree.
      3026  - **Layout:** `m/<sh>/<hex>.json` is the manifest without `tr
            ee` (pretty, D-40), still the commit
      3027    marker; `m/<sh>/<hex>.tree` is `{"v": 1, "oh", "tree"}`, co
            mpact (`Value::encode`): the OH is
     ...
      4815    No shorthand for several kinds: each is a different questio
            n, so it is spelled out.
      4816  - **Left out:** the outputs of the kept jobs whose recipe kin
            d is one of those (`build`, placed
      4817    ones included; `netbuild`; `fetch`), or whose state is `ing
            ested` or `referenced`. Their manifest (with `.tree`) and `p/
            ` entries are copied,
      4818 -  so `xin check diff` can name the files that differ, and the
           - claim, recipe, execution record and                         
      4818 +  so `xin job diff --conflict` can name the files that differ
           +, and the claim, recipe, execution record and                
      4819    logs as in any pruned clone.
      4820  - **Kept:** everything else: ingested data and references unl
            ess left out (references as
      4821    references unless `--ingest-references`), `literal` outputs
            , Nix imports and archives, the snapshot's own objects
     ...
      4841      compares the OH with the snapshot's. Same: it is taken in
             as a build would (ingested, or the
      4842      reference's stub made), and the check goes on. Other: `DI
            FFERS`, no conflict (the data can be
      4843      put right), the jobs that use it get no value and are ski
            pped. The new content's manifest is
      4844 -    written without its object, so `xin check diff` names the
           - files that differ without copying                           
      4844 +    written without its object, so `xin job diff --conflict` 
           +names the files that differ without copying                  
      4845      the data in.
     … +2 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/store-layout.md +2 -2
      222  reads their data again: its records (`kind: ingest|reference`,
            `status: ok|mismatch`, `detail:
      223  {expected, got}`, `check`, `source`) are kept by the IH of `{v
           , kind, outputs: {out: oh}}`, whose
      224  recipe goes to `d/`. Content that differs gets its manifest in
            `m/` without an object, so
      225 -`xin check diff` can name the files.                          
      225 +`xin job diff --conflict` can name the files.                 
      226 
      227  ## Snapshots and history — `s/`, `refs/` (D-38)
      228 
     ...
      269  `outcome` is `same`, `differs`, `failed`, `unchecked`, `skippe
           d` or `pending`; `cpus` is set when
      270  `--vary-cores` changed the count. A netbuild or fetch that dif
           fers has `before` and `outputs` as
      271  `{"out": "oh_…"}` (netbuild) or `{"sha256": "<hex>"}` (fetch):
            the pin and what came. `kinds`
      272 -are the kinds of job checked (`--include`, `--exclude`). `xin 
          -check report` and `xin check diff` read these and the         
      272 +are the kinds of job checked (`--include`, `--exclude`). `xin 
          +check report` and `xin job diff --conflict` read these and the
      273  execution records.
      274 
      275  ## Process state — `roots/tmp/`, `tmp/`, `failed/`

● The blanket replace also rewrote my "was xin check diff" note. Fixing that:

● Bash(sed -i 's/(D-166; was `xin job diff --conflict`)/(D-166; was `xin check
      diff`)/' docs/design.md && grep -n "D-166; was" docs/design.md)
  ⎿  3005:  result), the jobs that differ, the last session, `--json`; `xin
      job diff <job> --conflict` (D-166; was `xin check diff`), per other
  ⎿  Updated docs/design.md +1 -1
      3002    anything differs or failed.
      3003  - **Viewing:** one line per job as it settles (`same`, `DIFFE
            RS`, `FAILED`, `unchecked`,
      3004    `skipped`); `xin check report [targets]`, a table by group
            (reproduced, unchecked, differ, no
      3005 -  result), the jobs that differ, the last session, `--json`; 
           -`xin job diff <job> --conflict` (D-166; was `xin job diff --c
           -onflict`), per other                                         
      3005 +  result), the jobs that differ, the last session, `--json`; 
           +`xin job diff <job> --conflict` (D-166; was `xin check diff`)
           +, per other                                                  
      3006    result the files that differ (from the manifests), and a `d
            iff`/`diffoscope` command for the
      3007    first one. Later: `xin job show` saying "reproduced ×n (hos
            ts …)".
      3008  - **The only way out of a conflict is a deterministic job** (
            resolves Q-19; replaces D-22's

● Now the D-166 entry itself, after D-165:

● Bash(python3 - <<'EOF'
      p='docs/design.md'…)
  ⎿  wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     /content/reference/python-api.md (with /project/xin/xin/target_claude/
     debug/xin)
     … +12 lines (ctrl+o to expand)
  ⎿  Updated docs/design.md +37
      4588    difference"): the jobs the targets need, of the kinds check
            ed, are looked at for that,
      4589    though not run.
      4590 
      4591 +**D-166. `xin job diff`: how a job's result changed, and how 
           +its conflicting results differ**                             
      4592 +(refines D-93; implemented: `xin-cli/src/job_diff.rs`; the te
           +sts                                                          
      4593 +`job_diff_shows_how_a_job_changed`, `checks_find_what_differs
           +_and_remember_what_was_reproduced`                           
      4594 +and the module's own). There are three questions about one jo
           +b: how its definition changed,                               
      4595 +how its outputs changed with it, and how the outputs one reci
           +pe gave differ (a conflict). The                             
      4596 +first two compare two versions; the second and third compare 
           +output trees. `xin check diff`                               
      4597 +answered the third only, under `check`, though it is about on
           +e job, as `show` and `log` are.                              
      4598 +`xin snapshot diff` compares whole builds.                   
      4599 +- **`xin job diff <job>`: two versions.** Its latest successf
           +ul run against the latest                                    
      4600 +  successful run of another recipe before it (check runs of t
           +he same recipe don't count, so                               
      4601 +  the default always answers "what changed since the job last
           + changed"). Run numbers pick other                           
      4602 +  sides: those of `xin job log <job> --history --list`; one i
           +s compared with the latest.                                  
      4603 +  - *Definition:* the graph node's fields that differ (`drv.i
           +nputs.x: "p" → "q"`; a text of                               
      4604 +    several lines, a script, as a line diff), from the latest
           + snapshot that has each recipe.                              
      4605 +    Inputs are named by job id, so a node can stay the same w
           +hile an input changes: the inputs                            
      4606 +    whose recipe (or a source's content) differs between thos
           +e snapshots are listed, each with                            
      4607 +    its own `xin job diff`. With neither, what the build reso
           +lved differs (pins, settings).                               
      4608 +  - *Outputs:* per output, the files that differ, from the tr
           +ees (D-94), and a `diff` or                                  
      4609 +    `diffoscope` command for the first.                      
      4610 +  - An ingest or reference has no runs: its latest two conten
           +ts the builds read are compared.                             
      4611 +- **`--conflict`: the results of one recipe** (the snapshot's
           +, or `--snap`'s). They are lettered:                         
      4612 +  A the accepted one (a source's: what the build read), then 
           +the others in the order a run                                
      4613 +  first gave them, and claims whose runs are recorded elsewhe
           +re (D-22's alternates). Each                                 
      4614 +  lists the runs that gave it, numbered as `xin job log <job>
           +` numbers them, so the logs are                              
      4615 +  one command away. A fetch's other content, which a check do
           +esn't keep, is listed by its run.                            
      4616 +  - Then each other result against A. Not every pair: that gr
           +ows with the square and mostly                               
      4617 +    repeats.                                                 
      4618 +  - With three or more results, first the files that vary bet
           +ween them, each with the                                     
      4619 +    results grouped by content (`noise  3 versions: A D | B |
           + C`): what is nondeterministic,                              
      4620 +    and what only looks so.                                  
      4621 +  - `--conflict B C` (letters or run numbers) compares one pa
           +ir; `--conflict B`, B with A.                                
      4622 +- Comparing with a conflict is always asked for (`--conflict`
           +): the default never changes                                 
      4623 +  meaning with the job's state. `xin check diff` is gone; `xi
           +n check` points at                                           
      4624 +  `xin job diff <job> --conflict`.                           
      4625 +- A check reruns no job known to differ (D-93), so in one sto
           +re a recipe has at most two                                  
      4626 +  results from checks; more come from other stores' claims or
           + the network (netbuilds).                                    
      4627 +                                                             
     … +3 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/cli.md +50 -24
      19    - [`xin job log`](#xin-job-log)
      20    - [`xin job accessed`](#xin-job-accessed)
      21    - [`xin job enter`](#xin-job-enter)
      22 +  - [`xin job diff`](#xin-job-diff)                            
      23    - [`xin job history`](#xin-job-history)
      24  - [`xin check`](#xin-check)
      25    - [`xin check report`](#xin-check-report)
      25 -  - [`xin check diff`](#xin-check-diff)                        
      26  - [`xin snapshot`](#xin-snapshot)
      27    - [`xin snapshot list`](#xin-snapshot-list)
      28    - [`xin snapshot show`](#xin-snapshot-show)
     ...
      289    log       The runs behind an object or job, and their logs
      290    accessed  What the latest traced run of a job used, per inpu
           t
      291    enter     A shell in a job's sandbox, its command in /etc/xi
           n/rerun
      292 +  diff      How a job's result changed: its definition and its
          + outputs' files                                               
      293    history   A job's states and outputs over the snapshots
      294    help      Print this message or the help of the given subcom
           mand(s)
      295 
     ...
      483            Print help (see a summary with '-h')
      484  ```
      485 
      486 +### xin job diff {#xin-job-diff}                              
      487 +                                                              
      488 +```text                                                       
      489 +How a job's result changed: its definition and its outputs' fi
          +les.                                                          
      490 +                                                              
      491 +By default its latest successful run against the latest succes
          +sful run of an earlier recipe: the                            
      492 +node's fields that changed, the inputs with a new recipe, then
          + per output the files that differ.                            
      493 +With `--conflict`, the results its recipe gave (the accepted o
          +ne and the others runs gave, lettered                         
      494 +A, B, …), the files that vary between them, and each against t
          +he accepted one.                                              
      495 +                                                              
      496 +Usage: xin job diff [OPTIONS] <JOB> [RUN]...                  
      497 +                                                              
      498 +Arguments:                                                    
      499 +  <JOB>                                                       
      500 +          A job id                                            
      501 +                                                              
      502 +  [RUN]...                                                    
      503 +          What to compare: run numbers (the N of `run N/M` in 
          +`xin job log <job> --history --list`;                         
      504 +          one: it against the latest). With `--conflict`, resu
          +lts: a letter or a run number of `xin                         
     … +73 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

● Fixing the clippy warning, and dropping a claim in D-166 that wasn't right: a
  netbuild known to differ isn't rerun either.

● Bash(sed -i '621s/t.into_iter().flat_map/t.iter().flat_map/'
      xin-cli/src/job_diff.rs && sed -i 's/  results from checks; more come from
      other stores'"'"' claims or t…)
  ⎿  4626:  results from checks; more come from other stores' claims (a pus
     h, a shared store).
          Summary [  30.544s] 383 tests run: 383 passed, 2 skipped
  ⎿  Updated xin/xin-cli/src/job_diff.rs +1 -1
      618              .collect();
      619          let paths: BTreeSet<&String> = have
      620              .iter()
      621 -            .flat_map(|(_, t)| t.into_iter().flat_map(|t| t.ke
          -ys()))                                                        
      621 +            .flat_map(|(_, t)| t.iter().flat_map(|t| t.keys())
          +)                                                             
      622              .collect();
      623          let rows: Vec<(String, Vec<Vec<&str>>, bool)> = paths
      624              .into_iter()
  ⎿  Updated docs/design.md +1 -1
      4623    meaning with the job's state. `xin check diff` is gone; `xi
            n check` points at
      4624    `xin job diff <job> --conflict`.
      4625  - A check reruns no job known to differ (D-93), so in one sto
            re a recipe has at most two
      4626 -  results from checks; more come from other stores' claims or
           - the network (netbuilds).                                    
      4626 +  results from checks; more come from other stores' claims (a
           + push, a shared store).                                      
      4627 
      4628  **D-164. An output's file that is a file of an input is a har
            d link of it; `xin.pick_file`
      4629  takes one file out of a node** (implemented: `seal_sharing` a
            nd `link_over` in
  ⎿  (timeout 10m)

● All 383 tests pass and clippy is clean. Committing:

  Ran 1 shell command (ctrl+o to expand)

● xin job diff is in, xin check diff is gone, and it's committed as utmlwsxl on
  top of the targets change (swnzkmux). All 383 tests pass and clippy is clean.

  About your three-checks example: in one store it can't happen today. Once a
  job's result differs, xin check never runs it again (D-93: "a job known to
  differ is reported, not run again"). So within one store a recipe gets at most
  two results from checks. A third or later result comes only from a claim made
  elsewhere, such as a push or a shared store. The display handles any number
  of results, but I could only test the three-result case with a unit test on
  made-up file listings, not end to end. If you want to collect more results on
  purpose, for example to see whether a job varies in one file or in several,
  that needs a way to make a check run a job that's known to differ, say xin 
  check --again <job>. That's a separate decision; tell me if you want it.

  Default: xin job diff <job>
  - What it compares: the latest successful run against the latest successful
    run of a different recipe. Check runs of the same recipe don't count. Run
    numbers (from xin job log <job> --history --list) pick other sides; with one
    number, that run is compared with the latest.
  - Definition: the node's fields that changed, e.g. drv.script: "cat $in_r > f"
    → "cat $in_r $in_r > f". A multi-line script is shown as a line diff.
  - Inputs: each input whose recipe or content changed, as input r1: new content
       "xin job diff 'r1'". This matters because a node can be identical while
    one of its inputs changed.
  - Outputs: the files that differ, plus a diff or diffoscope command for the
    first one.
  - Ingests and references: they have no runs, so it compares the latest two
    contents the builds read.

  xin job diff <job> --conflict
  - Results: a lettered list. A is the accepted result, then the others, each
    with the runs that gave it. The run numbers match xin job log <job>, so each
    run's log is one command away.
  - Files that vary: only with three or more results, e.g. noise  3 versions: A 
    D | B | C.
  - Comparisons: each other result against A. --conflict B C (letters or run
    numbers) compares one pair.
  - --snap is accepted only together with --conflict.

  The hints xin check prints now point to xin job diff <job> --conflict. The new
  module is xin-cli/src/job_diff.rs. I added the similar crate to xin-cli for
  the line diffs; it was already in Cargo.lock through insta.

  Docs: D-166 is new, and the mentions of xin check diff in D-93, the other
  decisions, the store-layout page and the how-to are updated. The CLI reference
  is regenerated. I left docs/api_questions.md as it is, because it records
  past answers.

  While writing the test I saw a separate issue: rewriting an ingested file with
  content of the same size in the same second (one → uno) went unnoticed by the
  next build. The test now writes content of a different length, so it doesn't
  depend on this.

✻ Crunched for 8m 48s · done 9:43 AM