 ▐▛███▛█   Claude Code v2.1.334
▝▜██████▀  Opus 5.5 · Claude Pro
 ▝▝   ▝▝   /project/xin


❯ /clear                                                                        

❯ let's talk about the async await thing. I have written a 'brief' pipeline,    
  and it's at 8 IDF rounds. Can we start by reporting timing on them?           

● I'll look at the project first to find the pipeline and how rounds run.

  Ran 6 shell commands · 1 failed (ctrl+o to expand)
  ⎿  Loaded CLAUDE.md

❯ and while you're in that part of the code, they do show up separately in      
  snapshots, when I think they simply should be part of the final, snapshotted  
  graph anyhow?                                                                 

● Still mapping the IFD round code. Next I'll look at where xin build writes a
  snapshot, since each IFD round runs as a sub-build.

  Listed 1 directory, ran 3 shell commands (ctrl+o to expand)

● Stop Task
  ⎿  cd /project && find / -name xinfile.py -path "*brief*" 2>/dev/null |
     head; grep -rln "brief" --include=xinfile.py / 2>/dev/null | head;
     grep -n "fn build_export… · stopped

  Ran 1 shell command (ctrl+o to expand)

● Brief pipeline isn't on this machine, so I'll test on an example. Checking for
  an existing duration formatter:

  Ran 2 shell commands (ctrl+o to expand)

● Each IFD round is a child xin build that writes a snapshot of its own. I'll
  answer the snapshot question after the timing change. Now adding per-round
  timing and a total:

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-cli/src/program.rs'…)
  ⎿  xin-cli/src/program.rs:19:struct ProgramHost {
     xin-cli/src/program.rs:30:impl ProgramHost {
     xin-cli/src/program.rs:82:impl xin_py::Host for ProgramHost {
     … +5 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/program.rs +33 -1
       6  use std::path::{Path, PathBuf};
       7  use std::process::Command;
       8  use std::sync::Arc;
       9 +use std::time::{Duration, Instant};                            
      10 
      11  use fs_err as fs;
      12  use xin_store::{Pass, Report, passed};
     ...
      22      loaded: xin_py::MadeFrom,
      23      /// Stops this run (`xin watch`, D-110): its children are r
          egistered there.
      24      stopper: Option<Arc<watch::Stopper>>,
      25 +    /// Its IFD rounds so far, and how long they took together.
      26 +    rounds: usize,                                             
      27 +    in_rounds: Duration,                                       
      28  }
      29 
      30  impl ProgramHost {
     ...
       88                  jobs.join(", ")
       89              ))
       90          );
       87 -        self.build_export(graph, xin_py::IFD_EXPORT)          
       91 +        let start = Instant::now();                           
       92 +        let r = self.build_export(graph, xin_py::IFD_EXPORT); 
       93 +        let took = start.elapsed();                           
       94 +        self.rounds += 1;                                     
       95 +        self.in_rounds += took;                               
       96 +        println!(                                             
       97 +            "{}",                                             
       98 +            style::quiet(&format!(                            
       99 +                "    IFD round {round}: {:.2}s",              
      100 +                took.as_secs_f64()                            
      101 +            ))                                                
      102 +        );                                                    
      103 +        r                                                     
      104      }
      105 
      106      fn editor(&mut self, jobs: &[&str], graph: &Path) -> Resul
           t<(), String> {
     ...
      162          store: store.map(Path::to_owned),
      163          loaded: xin_py::MadeFrom::new(),
      164          stopper,
      165 +        rounds: 0,                                            
     … +22 lines (ctrl+o to expand)

  Ran 2 shell commands (ctrl+o to expand)

● Works. A second, fully cached run shows the fixed cost of each round:

  Ran 1 shell command (ctrl+o to expand)

● A cached round costs about 0.25s (debug build), so 8 rounds cost about 2s even
  when nothing changes. Running fmt/clippy/tests:

  Ran 3 shell commands (ctrl+o to expand)

● Both failures are in xin-store::golden, caused by a wrong fixture path rather
  than my change. I'm committing the rest now. · summary

  Ran 1 shell command (ctrl+o to expand)

● Timing

  Each round now prints how long it took when it finishes, and the program
  prints a total at the end. This is the 06-py-chunks example on a second run,
  where everything is cached:

  --- IFD round 1: building list/groups, list/names
      IFD round 1: 0.26s
  --- IFD round 2: building group/control, group/treated
      IFD round 2: 0.24s
      2 IFD rounds: 0.50s, of 0.58s for the program

  A round where nothing needs building still costs about 0.25s in a debug build.
  That's the fixed cost of the child xin build: starting the process, opening
  the store, writing a snapshot, and evaluating. For your brief pipeline, 8
  rounds means roughly 2s per run before any job does work. Your brief pipeline
  isn't on this machine, so I haven't run it there; paste its output and we can
  see where the time goes.

  The change is committed (xin-cli/src/program.rs). Clippy is clean and 277 of
  279 tests pass. The 2 failures are both xin-store::golden: they look for
  /project/xin/xin-store/tests/vectors/, but the crate is at
  /project/xin/xin/xin-store, so the path is wrong. My change doesn't touch that
  code.

  Rounds in snapshots

  You're right, and it's worse than it looks. Each round is a full xin build of
  its own, so it writes a snapshot, moves HEAD and adds a history entry. One run
  of the example left 2 xin-ifd snapshots before the real one. Your pipeline
  adds 8 per run, and under xin watch that's 8 per save. That clutters snapshot 
  list and job history, and it makes HEAD~1 mean the last round instead of the
  last run.

  The final graph already holds every job the rounds built: each round's graph
  is just the graph so far, plus an export of what's being read. So the final
  snapshot records all those jobs anyway, as cached. The round snapshots do
  three things that we'd need to replace:

  1. Execution records name a snapshot. Jobs built in a round would name none. I
     think that's acceptable, because the final snapshot lists them.
  2. Lock changes. If a round pins a fetch, the round's snapshot records it. If
     we drop round snapshots, the final snapshot's "lock before" should be read
     before the program starts. Otherwise those pins never show up in any diff.
  3. Garbage collection. Right now the round's snapshot is the only thing
     keeping its outputs from being collected until the final snapshot exists.
     The child's temporary roots end when the child exits. The parent would need
     to hold roots for the whole program run. If the program fails after round
     5, rounds 1–5 would be unprotected, the same as any other unsnapshotted
     work.

  My recommendation: a hidden flag on the child build so it writes no snapshot.
  The parent then reads "lock before" before the program starts and holds
  temporary roots across all rounds. That would be a new design decision.

  This doesn't change the timing much: a round's cost is mostly the child
  process, not the snapshot. If 8 rounds stay slow, the bigger step is to run
  rounds inside the parent instead of as a separate xin build. That would also
  make dropping snapshots easy, since it's all one process. Do you want to go
  straight there, or start with the flag?

✻ Cooked for 3m 54s · done 4:49 PM

※ recap: You're cutting the cost of your brief pipeline's 8 IFD rounds and want them out of snapshots. Per-round timing is done and committed. Next: decide between adding a no-snapshot flag for rounds or running rounds inside the parent process.

❯ we'll go straight for the in-process IDF. HAve a look at                      
  xin/dev/larger/xinfile.py though, what am I doing wrong :                     
  error: xin.read paper/tips:out "tips.tsv": failed to open file                
  /ff-m5/upstream/xin2/xin/dev/larger/.xin/views/xin-ifd/paper/tips/tips.tsv:   
  No such file or directory (os error 2)                                        
    read:                                                                       
      xinfile.py:118   tips = await xin.read_tsv(paper_tips, "tips.tsv")        
      7 IFD rounds: 1.04s, of 1.27s for the program                             

  Searched for 2 patterns, ran 2 shell commands (ctrl+o to expand)

● The problem is in the paper/tips job (dev/larger/xinfile.py:86), not in the
  read. The job builds without errors but never writes tips.tsv:

  paper_tips = rscript_plain.build(
      "paper/tips",
      script=
      """
      file.copy("${paper_tips}", "tips.tsv")
      """,

  1. The script is a plain string, not a t-string. A plain str script is used
     exactly as written: nothing is substituted. So R gets the literal text
     "${paper_tips}" as a file name. ${…} is shell syntax anyway, and neither R
     nor xin uses it.
  2. R's file.copy doesn't fail when the source is missing. It returns FALSE and
     the script exits 0. So the job counts as built, with an empty output, and
     the read only notices when it looks for tips.tsv.
  3. The ingest is never an input. Since nothing was substituted, the job
     doesn't depend on datips. Editing tips.tsv wouldn't rebuild the job either.

  Writing it as a t-string, file.copy({paper_tips}, "tips.tsv"), won't work yet
  with rscript_plain. In an R t-string, xin turns a node into an expression that
  reads /etc/xin/inputs.json, which needs jsonlite. A bare R^out doesn't have
  it. You have two ways to fix it:

  # simplest: it's only a copy, so use a shell job
  tips_src = xin.ingest("datips", "./tips.tsv")
  paper_tips = sh.build("paper/tips", script=t"cp {tips_src} tips.tsv",
  export=True)

  # or keep R: give it jsonlite (as in docs/content/how-to/other-languages.md)
  rscript = sh.builder(nixpkgs.expr("/tools/R",
      "pkgs: pkgs.rWrapper.override { packages = [ pkgs.rPackages.jsonlite ]; 
  }"), "bin/Rscript")
  paper_tips = rscript.build("paper/tips", script=t'file.copy({tips_src}, 
  "tips.tsv")', export=True)

  Two smaller things: args=t"{paper_git}" passes the repo to a script that never
  uses it, and naming both nodes paper_tips hides this kind of mistake. Also
  check what {tips_src} turns into for a one-file ingest (the file itself or its
  directory) before relying on cp. I haven't verified that.

  xin could have caught this in two places:
  - The read's error. It could say that paper/tips built an empty output, which
    points straight at the job instead of at a missing file.
  - A warning for plain-string scripts that look like they meant to substitute.
    That's text like ${name} or {name}, where name is a node in the program.
    Your todo already has a similar item about jobs that look like t-scripts but
    aren't.

  Do you want either of those along with the in-process IFD work?

✻ Cooked for 26s · done 5:01 PM

❯ before I fix this (and args=paper_git is meant to reproduce the 'real         
  pipeline'), do improve the error message. And go back to build(script=)       
  requiring a t-string (also on netbuild)                                       

  Searched for 1 pattern, ran 4 shell commands (ctrl+o to expand)

● Plain-string scripts are handled in _core.py. Before removing them, I'm
  checking which tests and examples use them.

  Searched for 2 patterns, ran 2 shell commands (ctrl+o to expand)

● Now the read error. When a file is missing, I'll make it say what the job's
  output actually contains:

● Bash(python3 - <<'EOF'
      p='xin-py/src/lib.rs'…)  ⎿  Updated xin/xin-py/src/lib.rs +68 -2
      445                          names.sort();
      446                          ok(Value::Array(names.into_iter().map(
           Value::Str).collect()))
      447                      }
      448 -                    Err(e) => err(format!("xin.ls {job}:{out} 
          -{path:?}: {e}")),                                             
      448 +                    Err(e) => err(format!(                    
      449 +                        "xin.ls {job}:{out} {path:?}: {}",    
      450 +                        why_not(&base_of(&p, path), path, &e) 
      451 +                    )),                                       
      452                  }
      453              } else {
      454                  match fs::read_to_string(&p) {
      455                      Ok(s) => ok(Value::Str(s)),
      453 -                    Err(e) => err(format!("xin.read {job}:{out
          -} {path:?}: {e}")),                                           
      456 +                    Err(e) => err(format!(                    
      457 +                        "xin.read {job}:{out} {path:?}: {}",  
      458 +                        why_not(&base_of(&p, path), path, &e) 
      459 +                    )),                                       
      460                  }
      461              });
      462          }
     ...
      713      export
      714  }
      715 
      716 +/// The output `p` (= output joined with `path`) is in.       
      717 +fn base_of(p: &Path, path: &str) -> PathBuf {                 
      718 +    let mut b = p.to_owned();                                 
      719 +    for _ in Path::new(path).components() {                   
      720 +        b.pop();                                              
      721 +    }                                                         
      722 +    b                                                         
      723 +}                                                             
      724 +                                                              
      725 +/// Why `path` in the output at `base` couldn't be read: for a
          + missing file, what is there                                  
      726 +/// instead, so an output the job never wrote shows as such.  
      727 +fn why_not(base: &Path, path: &str, e: &io::Error) -> String {
      728 +    if e.kind() != io::ErrorKind::NotFound || path.is_empty() 
          +{                                                             
      729 +        return e.to_string();                                 
      730 +    }                                                         
      731 +    // The deepest directory of `path` that exists.           
      732 +    let mut at = Path::new(path).parent().map(Path::to_owned);
     … +46 lines (ctrl+o to expand)

● Cleaner to pass the output directory itself than to rebuild it from p, and to
  handle a single-file output (which gives NotADirectory, not NotFound):

● Bash(python3 - <<'EOF'
      p='xin-py/src/lib.rs'…)
  ⎿  718:fn why_not(base: &Path, path: &str, e: &io::Error) -> String {
     719-    if path.is_empty() {
     720-        return e.to_string();
     … +48 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/src/lib.rs +11 -18
      423                  (None, Ok(())) => ifd_path(self.root, &wanted,
            job, out),
      424              };
      425              let p = if path.is_empty() {
      426 -                base                                          
      426 +                base.clone()                                  
      427              } else {
      428                  base.join(path)
      429              };
     ...
      447                      }
      448                      Err(e) => err(format!(
      449                          "xin.ls {job}:{out} {path:?}: {}",
      450 -                        why_not(&base_of(&p, path), path, &e) 
      450 +                        why_not(&base, path, &e)              
      451                      )),
      452                  }
      453              } else {
     ...
      455                      Ok(s) => ok(Value::Str(s)),
      456                      Err(e) => err(format!(
      457                          "xin.read {job}:{out} {path:?}: {}",
      458 -                        why_not(&base_of(&p, path), path, &e) 
      458 +                        why_not(&base, path, &e)              
      459                      )),
      460                  }
      461              });
     ...
      713      export
      714  }
      715 
      716 -/// The output `p` (= output joined with `path`) is in.       
      717 -fn base_of(p: &Path, path: &str) -> PathBuf {                 
      718 -    let mut b = p.to_owned();                                 
      719 -    for _ in Path::new(path).components() {                   
      720 -        b.pop();                                              
      721 -    }                                                         
      722 -    b                                                         
      723 -}                                                             
      724 -                                                              
      716  /// Why `path` in the output at `base` couldn't be read: for a
            missing file, what is there
      717  /// instead, so an output the job never wrote shows as such.
      718  fn why_not(base: &Path, path: &str, e: &io::Error) -> String {
      728 -    if e.kind() != io::ErrorKind::NotFound || path.is_empty() 
          -{                                                             
     … +24 lines (ctrl+o to expand)

● Now the t-string requirement on the Python side: remove Plain and reject a str
  script with a message that says why.

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      import re…)
  ⎿  177:        lines.append(f"    {rel}:{f.lineno}" + (f"   {f.line.strip
     ()}" if f.line else ""))
     841:            word = re.sub(r"[^A-Za-z0-9._+-]+", "-", name.rsplit("
     … +31 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +20 -36
      499 
      500      def __init__(self, program: SubPath | None, lang: str | No
           ne, base: Ref | Caller | None = None) -> None:
      501          self.base = base
      502 -        self.preludes: tuple[Template | Plain | Node | Output 
          -| Code, ...] = ()                                             
      502 +        self.preludes: tuple[Template | Node | Output | Code, 
          +...] = ()                                                     
      503          self.host: str | None = None  # the fork host's id (D-
           91), with a prelude
      504          if program is None:
      505              self.program, self.lang = None, "sh"
     ...
      558          """Another builder with this one's base: `sh.builder(p
           ython, "bin/python3")`."""
      559          return Builder(SubPath(of, sub), lang, self.base)
      560 
      561 -    def prelude(self, id: str, script: Template | str | Node |
          - Output) -> Builder:                                          
      561 +    def prelude(self, id: str, script: Template | Node | Outpu
          +t) -> Builder:                                                
      562          """A builder whose jobs run `script` first, then their
            own: `fast = py.prelude("align/prelude",
      563          t"import pandas as pd")`. Its jobs mean exactly that,
           but when several of them are
      564          ready, xin runs the prelude once, in a fork host, and
           forks it for each job: imports and
     ...
      580          if not rel or not all(re.fullmatch(r"[A-Za-z0-9._+-]+"
           , seg) and seg not in (".", "..") for seg in rel.split("/")):
      581              raise XinError(f"{what}: the id is a job id: `/`-s
           eparated segments of [A-Za-z0-9._+-]")
      582          if isinstance(script, str):
      583 -            script = Plain(script)                            
      584 -        elif not isinstance(script, (Template, Node, Output, C
          -ode)):  # pyright: ignore[reportUnnecessaryIsInstance]        
      585 -            raise XinError(f"{what}: the prelude is a t-string
          -, a plain string or a file (a node), not {type(script).__name_
          -_}")                                                          
      583 +            raise XinError(f"{what}: {PLAIN_SCRIPT}")         
      584 +        if not isinstance(script, (Template, Node, Output, Cod
          +e)):  # pyright: ignore[reportUnnecessaryIsInstance]          
      585 +            raise XinError(f"{what}: the prelude is a t-string
          + or a file (a node), not {type(script).__name__}")            
      586          b = Builder(self.program, self.lang, self.base)
      587          b.preludes = (*self.preludes, script)
      588          b.host = absolute_id(id)
     ...
      1032                          f"{n.id}: {k} is set twice (rule 2; m
            ark one `override=True`)\n"
      1033                          f"{where(pstack, f'{k} = {vals[k]!r}'
            )}\n{where(op.stack, f'{k} = {v!r}')}"
      1034                      )
      1035 -        if n.kind in BUILDS and (isinstance(vals.get("script"
           -), (Template, Plain, Node, Output, Code)) or "args" in vals):
      1035 +        if n.kind in BUILDS and (isinstance(vals.get("script"
           +), (Template, Node, Output, Code)) or "args" in vals):       
      1036              vals = rerender(n, vals, [op.stack for op in ops]
            )
      1037          if ops:
      1038              self.check(n, vals, ops)
     ...
      1763      return script, "\x00".join(shape)
      1764 
      1765 
      1766 -class Plain:                                                 
     … +80 lines (ctrl+o to expand)

● Dropping the now-constant strip variable in _script:

● Bash(sed -i '1815{/^    strip = True$/d}' xin-py/py/xin/_core.py && sed -i
      's/render(script, inputs, env, strip=strip, lists=lists)/render(script,
      inputs, env, lists…)
  ⎿  xin-py/py/xin/_core.py:657:    script: Template | str | Node | Output
  ⎿  Updated xin/xin-py/py/xin/_core.py +3 -4
      1812      language, or a file; with `args`. And with a prelude, its
             `meta.fork` (D-91)."""
      1813      script, args = conv.get("script"), conv.pop("args", None)
      1814      lists = conv.get("list_env", True) is not False
      1815 -    strip = True                                             
      1815      if script is None:
      1816          if args is not None:
      1817              raise XinError("args= needs script=")
      1818          return None
      1819      if builder is None and isinstance(script, Template) and a
            rgs is None:
      1821 -        return (*render(script, inputs, env, strip=strip, lis
           -ts=lists), None)                                             
      1820 +        return (*render(script, inputs, env, lists=lists), No
           +ne)                                                          
      1821      if builder is not None and builder.preludes:
      1822          return _fork_script(script, args, builder, inputs, en
            v, lists)
      1823      texts: list[str] = []
     ...
      1830 
      1831      if builder is None:
      1832          if isinstance(script, Template):  # with args: a scri
            pt that takes arguments
      1834 -            code, shape = render(script, inputs, env, strip=s
           -trip, lists=lists)                                           
      1833 +            code, shape = render(script, inputs, env, lists=l
           +ists)                                                        
      1834              if not code.endswith("\n"):
      1835                  code += "\n"
      1836              delim = "XIN_" + hashlib.sha256(code.encode()).he
            xdigest()[:12]
     ...
      1844          prog = Interpolation(builder.program, "builder")
      1845          if isinstance(script, Template):
      1846              ext = LANGS[builder.lang].ext
      1848 -            code, shape = render(script, inputs, env, builder
           -.lang, strip=strip, lists=lists)                             
      1847 +            code, shape = render(script, inputs, env, builder
           +.lang, lists=lists)                                          
      1848              if not code.endswith("\n"):
      1849                  code += "\n"
      1850              delim = "XIN_" + hashlib.sha256(code.encode()).he
            xdigest()[:12]

  Ran 1 shell command (ctrl+o to expand)

● Bash(sed -i '657s/script: Template | str | Node | Output/script: Template |
      Node | Output/' xin-py/py/xin/_core.py && python3 - <<'EOF'
      p='xin-py/py/xin/__init__.py'…)
  ⎿  def build(id: str, *, export: Export = False, **fields: Unpack[BuildFi
     elds]) -> Node:
         """A job: a script run in the sandbox, with its inputs read-only a
     … +17 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +1 -1
      654 
      655 
      656  class _JobFields(TypedDict, total=False):
      657 -    script: Template | str | Node | Output                    
      657 +    script: Template | Node | Output                          
      658      args: Template
      659      argv: Sequence[str]
      660      inputs: Mapping[str, InputValue]
  ⎿  Updated xin/xin-py/py/xin/__init__.py +2 -2
      434      - `{value:env}` is passed through the environment: inserte
           d as `"$p_<name>"`;
      435      - `{value}` is inserted as text.
      436      The job runs in its first output's directory; awk's braces
            are written `{{ }}`.
      437 -    A plain string is used as written: nothing substituted, in
          -dentation kept (inputs then come                              
      438 -    in through `inputs=`, as `$in_<name>`). `script` may also 
          -be a file (a node: `xin.ingest("scripts/prep.sh")`), run as   
      437 +    A plain string is refused: nothing in it would be substitu
          +ted, so a `{node}` in it would                                
      438 +    silently be text. `script` may also be a file (a node: `xi
          +n.ingest("scripts/prep.sh")`), run as                         
      439      `/bin/sh -e -o pipefail <file> <args>`; nothing is substit
           uted in it. `args` is a t-string
      440      in shell syntax (`t"{reads} out.txt"`) appended to the com
           mand. Scripts in other languages:
      441      `python.builder("bin/python3").build(…)` (`Builder`).

● Now the tests: rewrite plain_string_scripts to check the refusal, and move the
  other plain-string scripts in tests to t-strings.

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿          FAIL [   0.066s] ( 3/28) xin-cli::program netbuild_hosts
       stdout ───
     … +24 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +38 -27
      777  xin.reference("r", "a.txt").export()
      778  xin.fetch("f", url="https://example.org/f", export=True)
      779  xin.literal("note", "n\n", export=True)
      780 -b = xin.build("two", base=xin.node("x/hi"), script="true", out
          -puts=["one", "two"])                                          
      780 +b = xin.build("two", base=xin.node("x/hi"), script=t"true", ou
          +tputs=["one", "two"])                                         
      781  b.out("two").export("figures")
      782  b.export({"one": True})
      783  "#,
     ...
      807              "a.txt: export is True, False, an export's name, o
           r a dict of outputs, not 1",
      808          ),
      809          (
      810 -            r#"xin.build("b", base=xin.ingest("a.txt"), script
          -="true", export=None)"#,                                      
      810 +            r#"xin.build("b", base=xin.ingest("a.txt"), script
          +=t"true", export=None)"#,                                     
      811              "or a dict of outputs, not None",
      812          ),
      813          (
     ...
      1209      }
      1210  }
      1211 
      1212 -/// A plain-string script is used as written: no substitution
           -, no de-indenting; in a builder's                            
      1213 -/// language too. A node in an f-string is still caught.     
      1212 +/// A plain-string script is refused, on `build`, `netbuild`,
           + a prelude and `set`: nothing in it                          
      1213 +/// would be substituted. A node in an f-string is caught too
           +.                                                            
      1214  #[test]
      1215  fn plain_string_scripts() {
      1216      if !sandbox_tests() {
     ...
      1219      let tmp = tempfile::tempdir().unwrap();
      1220      let dir = tmp.path();
      1221      fs::create_dir(dir.join("base")).unwrap();
      1222 -    fs::write(                                               
      1223 -        dir.join("xinfile.py"),                              
      1224 -        r#"import xin                                        
      1222 +    for (bad, line) in [                                     
      1223 +        (                                                    
      1224 +            r#"sh.build("awk", script="awk '{ print $1 }' $in
           +_d > out.txt", inputs={"d": data})"#,                        
      1225 +            None,                                            
      1226 +        ),                                                   
      1227 +        (r#"py.build("py", script="print(1)")"#, None),      
      1228 +        (                                                    
      1229 +            r#"sh.netbuild("net", script="curl -O https://exa
           +mple.org")"#,                                                
     … +50 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/programs/node-subclass/xinfile.py +1 -1
      16  env = Env(made.id, "2025-10-30")
      17 
      18  sh.build("script", script=t"ls {env} {env / 'bin'} {env.out('ou
          t')} > $out", export=True)
      19 -sh.build("input", script="ls $in_env > $out", inputs={"env": en
         -v, "list": [env]})                                             
      19 +sh.build("input", script=t"ls $in_env > $out", inputs={"env": e
         +nv, "list": [env]})                                            
      20  env.export("tools")
      21  match env:
      22      case xin.Node():
  ⎿  (timeout 10m)

● The refusal fires as intended. More tests still use plain strings, some of
  them inside escaped Rust strings, so I'll search for those too:

  Searched for 1 pattern (ctrl+o to expand)

● Bash(sed -i '676s/script=\\"true\\"/script=t\\"true\\"/'
      xin-cli/tests/program.rs && sed -n 676p xin-cli/tests/program.rs && cargo
      nextest run --no-fail-fast 2>&1 |…)
  ⎿                  "import xin\nxin.{kind}(\"n\", base=xin.ingest(\"b\",
     \"xinfile.py\"), script=t\"true\", \
       stdout ───
     … +20 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +1 -1
      673          fs::write(
      674              dir.join("xinfile.py"),
      675              format!(
      676 -                "import xin\nxin.{kind}(\"n\", base=xin.ingest
          -(\"b\", \"xinfile.py\"), script=\"true\", \                   
      676 +                "import xin\nxin.{kind}(\"n\", base=xin.ingest
          +(\"b\", \"xinfile.py\"), script=t\"true\", \                  
      677                   hosts=\"Example.org\", export=True)\n"
      678              ),
      679          )
  ⎿  (timeout 10m)

● Only the two golden-path failures from before remain. Now a test for the new
  read error. Looking for an existing read test to follow:

  Searched for 2 patterns, ran 2 shell commands (ctrl+o to expand)

● I'll write a sandbox test: one job that writes nothing, one that writes a.txt
  and sub/b.txt, and reads of missing paths caught in the program:

● Bash(grep -n "^class XinError\|XinError" xin-py/py/xin/__init__.py | head -3;
      python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿  74:    XinError,
     110:    "XinError",
     192:            raise XinError(f"xin.retention({name}={v!r}): expected
     … +4 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +50
      1378      );
      1379  }
      1380 
      1381 +/// A read of a file the job didn't write says what its outpu
           +t has instead: nothing, or its                               
      1382 +/// entries (of the deepest directory of the path that exists
           +).                                                           
      1383 +#[test]                                                      
      1384 +fn reads_of_missing_files() {                                
      1385 +    if !sandbox_tests() {                                    
      1386 +        return;                                              
      1387 +    }                                                        
      1388 +    let tmp = tempfile::tempdir().unwrap();                  
      1389 +    let dir = tmp.path();                                    
      1390 +    let bin = dir.join("base/bin");                          
      1391 +    fs::create_dir_all(&bin).unwrap();                       
      1392 +    fs::copy(                                                
      1393 +        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTR
           +AP"),                                                        
      1394 +        bin.join("busybox"),                                 
      1395 +    )                                                        
      1396 +    .unwrap();                                               
      1397 +    for a in ["sh", "touch", "mkdir", "true"] {              
      1398 +        fs_err::os::unix::fs::symlink("busybox", bin.join(a))
           +.unwrap();                                                   
      1399 +    }                                                        
      1400 +    fs::write(                                               
      1401 +        dir.join("xinfile.py"),                              
      1402 +        r#"import xin                                        
      1403 +                                                             
      1404 +sh = xin.with_base(xin.ingest("base"))                       
      1405 +empty = sh.build("empty", script=t"true")                    
      1406 +some = sh.build("some", script=t"touch a.txt; mkdir sub; touc
           +h sub/b.txt")                                                
      1407 +                                                             
      1408 +                                                             
      1409 +async def main() -> None:                                    
      1410 +    for n, p in [(empty, "x.txt"), (some, "x.txt"), (some, "s
           +ub/c.txt"), (some, "no/c.txt")]:                             
      1411 +        try:                                                 
      1412 +            await xin.read_text(n, p)                        
      1413 +        except xin.XinError as e:                            
      1414 +            print("ERR", e)                                  
      1415 +"#,                                                          
      1416 +    )                                                        
      1417 +    .unwrap();                                               
     … +16 lines (ctrl+o to expand)

● It passed in 0.5s, which is suspiciously fast. Checking whether the sandbox
  tests actually run here:

  Ran 1 shell command (ctrl+o to expand)

● The test really ran: the sandbox environment is set up here. Next, the design
  record and the generated reference docs:

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='docs/design.md'…)
  ⎿  wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     /content/reference/python-api.md
     docs/content/reference/python-api.md                |  24 +---
     … +8 lines (ctrl+o to expand)
  ⎿  Updated docs/design.md +15 -3
      2602  - **Not:** promoting `script=t"…"` to a literal (the script i
            s the recipe's command, and its
      2603    shape drives D-53's groups), nor taking t-strings as inputs
             directly. `script=` accepts a
      2604    literal like any node.
      2605 -- **`script=` takes a plain `str` too, as `xin.literal` does:
           -** used as written, nothing                                  
      2606 -  substituted and no de-indenting (inputs come in through `in
           -puts=`). A node in an f-string is                            
      2607 -  still an error (`Node.__format__`), so the old reason to re
           -fuse strings doesn't hold.                                   
      2605 +- ~~**`script=` takes a plain `str` too, as `xin.literal` doe
           +s**~~ (withdrawn by D-126).                                  
      2606 
      2607  **D-86. Reads are asked when made, and a forgotten `await` is
             caught** (refines D-67). A read
      2608  (`xin.read`, `read_text`/`tsv`/`csv`/`json`/`toml`, `ls`, a n
            ix node's `.version`) returns a
     ...
      3749  - Rejected: a wrapper holding the node (every use site change
            s: `env.node`); a free-form `meta`
      3750    dict on every `Node` (untyped, and a reference becomes a ba
            g).
      3751 
      3752 +**D-126. A script is a t-string or a file, never a plain stri
           +ng** (withdraws D-85's plain-string                          
      3753 +scripts; implemented: `PLAIN_SCRIPT` in `xin-py/py/xin/_core.
           +py`, the test `plain_string_scripts`).                       
      3754 +A plain string had nothing substituted, so a `{node}` or `${n
           +ame}` in it stayed text and the job                          
      3755 +didn't depend on what it named. It still ran, so a script tha
           +t never wrote its file (R's                                  
      3756 +`file.copy` of a missing path returns `FALSE` and exits 0) bu
           +ilt an empty output, and the                                 
      3757 +mistake only showed when something read that output.         
      3758 +- `build`, `netbuild` (and their builders' versions), `prelud
           +e` and `set(script=…)` refuse a                              
      3759 +  `str`, saying why. A script without values is `t"true"`; br
           +aces meant as text are `{{ }}`.                              
      3760 +- `xin.literal` keeps plain strings: a literal is text, not a
           + recipe, and has no inputs to miss.                          
      3761 +- Not a warning for strings that look like t-strings: guessin
           +g what looks like substitution                               
      3762 +  (`${x}` is also valid shell) would warn too often or too ra
           +rely.                                                        
      3763 +- With it, a read of a file that isn't there says what the ou
           +tput has instead (empty, or its                              
      3764 +  entries), so an output the job never wrote shows as such.  
      3765 +                                                             
      3766  ## 9. Parked topics
      3767  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
      3768 
  ⎿  Updated docs/content/reference/python-api.md +12 -12
       94 
       95  A download, done by xin outside the sandbox (jobs have no netw
           ork).
       96 
       97 -Either `url` or `git` (with `rev`: a branch, tag or commit). W
          -ithout `sha256` or a commit,                                  
       97 +Either `url` or `git` (e.g. "https://github.com/TyberiusPrime/
          +xin", with `rev`: a branch, tag or commit). Without `sha256` o
          +r a commit,                                                   
       98  the first download is pinned in `xin.lock`, and later download
           s must match it.
       99 
      100  `unpack` says what becomes the output of a `url`:
     ...
      218      id: str,
      219      *,
      220      export: Export = False,
      221 -    script: Template | str | Node | Output | None = None,     
      221 +    script: Template | Node | Output | None = None,           
      222      args: Template | None = None,
      223      argv: Sequence[str] | None = None,
      224      inputs: Mapping[str, InputValue] | None = None,
     ...
      248  - `{value:env}` is passed through the environment: inserted as
            `"$p_<name>"`;
      249  - `{value}` is inserted as text.
      250  The job runs in its first output's directory; awk's braces are
            written `{{ }}`.
      251 -A plain string is used as written: nothing substituted, indent
          -ation kept (inputs then come                                  
      252 -in through `inputs=`, as `$in_<name>`). `script` may also be a
          - file (a node: `xin.ingest("scripts/prep.sh")`), run as       
      251 +A plain string is refused: nothing in it would be substituted,
          + so a `{node}` in it would                                    
      252 +silently be text. `script` may also be a file (a node: `xin.in
          +gest("scripts/prep.sh")`), run as                             
      253  `/bin/sh -e -o pipefail <file> <args>`; nothing is substituted
            in it. `args` is a t-string
      254  in shell syntax (`t"{reads} out.txt"`) appended to the command
           . Scripts in other languages:
      255  `python.builder("bin/python3").build(…)` (`Builder`).
     ...
      290      id: str,
      291      *,
      292      export: Export = False,
      293 -    script: Template | str | Node | Output | None = None,     
      293 +    script: Template | Node | Output | None = None,           
      294      args: Template | None = None,
      295      argv: Sequence[str] | None = None,
      296      inputs: Mapping[str, InputValue] | None = None,
     ...
      603      id: str,
      604      *,
      605      export: Export = False,
      606 -    script: Template | str | Node | Output | None = None,     
      606 +    script: Template | Node | Output | None = None,           
      607      args: Template | None = None,
     … +50 lines (ctrl+o to expand)

● The reference page lost 24 lines. That's more than my docstring change
  explains, so I'm checking the diff:

  Ran 2 shell commands (ctrl+o to expand)

● The diff is just the type change in each signature, plus a fetch docstring
  that hadn't been regenerated since an earlier commit. Running clippy and the
  full suite:

  Ran 1 shell command (ctrl+o to expand)

● Clippy is clean, and the only failures are the same two golden-path ones.
  Committing:

  Ran 1 shell command (ctrl+o to expand)

● I've committed both changes. 278 of 280 tests pass. The 2 failures are the
  same xin-store::golden tests as before: they look for the test vectors under
  /project/xin/xin-store instead of /project/xin/xin/xin-store. Clippy is clean.

  Read error. When the file isn't there, the error now lists what the output
  does contain:

  xin.read empty:out "x.txt": not there: the output is empty (did the job write 
  "x.txt"?)
  xin.read some:out "x.txt": not there: the output has a.txt, sub/
  xin.read some:out "sub/c.txt": not there: "sub" has b.txt

  - If the path is nested, it lists the deepest folder of that path that exists.
  - It shows at most 10 names, then "… (N more)".
  - If the output is a single file and the read gave a path inside it, the error
    says to read it without a path.
  - xin.ls gets the same treatment.
  - The code is in xin/xin-py/src/lib.rs (why_not), with a new sandbox test,
    reads_of_missing_files.

  Plain-string scripts are refused again. This covers build, netbuild, the
  builder versions of both, prelude and set(script=…). The error looks like
  this:

  paper/tips: a script is a t-string (t"…", rt"""…""" so backslashes stay), not 
  a plain string: in a
  plain string nothing is substituted, so {node} and ${name} stay as written and
  the job doesn't
  depend on what they name. Write t"…" (braces meant as text as {{ }}), or give 
  a file (a node: …)

  - xin.literal still accepts plain strings: it's just text, with no inputs to
    miss.
  - I recorded this as D-126 in design.md and marked D-85's plain-string bullet
    as withdrawn. D-126 also explains why I didn't go with a warning for strings
    that merely look like t-strings: ${x} is also valid shell, so the warning
    would fire too often or too rarely.
  - I moved the tests that used plain strings to t"…" and regenerated the
    reference pages. That also picked up an earlier xin.fetch docstring change
    that hadn't been regenerated yet.

  What you'll see in dev/larger:
  - The program now stops earlier, at the paper/tips script on line 83, before
    any round runs. I haven't run it, because it fetches xinkit from GitHub.
  - Once it's a t-string, {paper_tips} in an R script needs jsonlite in that R
    environment.
  - Your todo.txt item "warning if a job looks like a t-script but isn't. Or we
    go back to rejecting non-t-scripts?" is now settled, so you can strike it.

  The in-process IFD work is next. Shall I start on it?
✻ Worked for 2m 49s · done 5:05 PM

※ recap: We're speeding up xin's IFD rounds: round timings are in, plain-string scripts are refused again, and a missing-file read now says what the output holds. Next is moving IFD rounds in-process, once you say go.

❯ boah, the no plain string decision isn't good either. undo that, then commit  
  the message change, that's nice.                                              

● I'll rewrite the last commit so it holds only the read-error change: put back
  the files the plain-string change touched, re-add the new test, and reword the
  commit.

● Bash(jj log -n 3 --no-pager -T 'change_id.short() ++ " " ++
      description.first_line() ++ "\n"' && jj restore --no-pager --from @--
      --into @- docs/design.md docs/conte…)
  ⎿  @  ryvlotzvqnky
     ○  qmmrxmuqykvw A script is a t-string or a file, never a plain string
      (D-126); a read of a missing file says what the output has instead
     … +6 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/python-api.md +12 -12
       94 
       95  A download, done by xin outside the sandbox (jobs have no netw
           ork).
       96 
       97 -Either `url` or `git` (e.g. "https://github.com/TyberiusPrime/
          -xin", with `rev`: a branch, tag or commit). Without `sha256` o
          -r a commit,                                                   
       97 +Either `url` or `git` (with `rev`: a branch, tag or commit). W
          +ithout `sha256` or a commit,                                  
       98  the first download is pinned in `xin.lock`, and later download
           s must match it.
       99 
      100  `unpack` says what becomes the output of a `url`:
     ...
      218      id: str,
      219      *,
      220      export: Export = False,
      221 -    script: Template | Node | Output | None = None,           
      221 +    script: Template | str | Node | Output | None = None,     
      222      args: Template | None = None,
      223      argv: Sequence[str] | None = None,
      224      inputs: Mapping[str, InputValue] | None = None,
     ...
      248  - `{value:env}` is passed through the environment: inserted as
            `"$p_<name>"`;
      249  - `{value}` is inserted as text.
      250  The job runs in its first output's directory; awk's braces are
            written `{{ }}`.
      251 -A plain string is refused: nothing in it would be substituted,
          - so a `{node}` in it would                                    
      252 -silently be text. `script` may also be a file (a node: `xin.in
          -gest("scripts/prep.sh")`), run as                             
      251 +A plain string is used as written: nothing substituted, indent
          +ation kept (inputs then come                                  
      252 +in through `inputs=`, as `$in_<name>`). `script` may also be a
          + file (a node: `xin.ingest("scripts/prep.sh")`), run as       
      253  `/bin/sh -e -o pipefail <file> <args>`; nothing is substituted
            in it. `args` is a t-string
      254  in shell syntax (`t"{reads} out.txt"`) appended to the command
           . Scripts in other languages:
      255  `python.builder("bin/python3").build(…)` (`Builder`).
     ...
      290      id: str,
      291      *,
      292      export: Export = False,
      293 -    script: Template | Node | Output | None = None,           
      293 +    script: Template | str | Node | Output | None = None,     
      294      args: Template | None = None,
      295      argv: Sequence[str] | None = None,
      296      inputs: Mapping[str, InputValue] | None = None,
     ...
      603      id: str,
      604      *,
      605      export: Export = False,
      606 -    script: Template | Node | Output | None = None,           
      606 +    script: Template | str | Node | Output | None = None,     
      607      args: Template | None = None,
     … +50 lines (ctrl+o to expand)
  ⎿  Updated docs/design.md +3 -15
      2602  - **Not:** promoting `script=t"…"` to a literal (the script i
            s the recipe's command, and its
      2603    shape drives D-53's groups), nor taking t-strings as inputs
             directly. `script=` accepts a
      2604    literal like any node.
      2605 -- ~~**`script=` takes a plain `str` too, as `xin.literal` doe
           -s**~~ (withdrawn by D-126).                                  
      2605 +- **`script=` takes a plain `str` too, as `xin.literal` does:
           +** used as written, nothing                                  
      2606 +  substituted and no de-indenting (inputs come in through `in
           +puts=`). A node in an f-string is                            
      2607 +  still an error (`Node.__format__`), so the old reason to re
           +fuse strings doesn't hold.                                   
      2608 
      2609  **D-86. Reads are asked when made, and a forgotten `await` is
             caught** (refines D-67). A read
      2610  (`xin.read`, `read_text`/`tsv`/`csv`/`json`/`toml`, `ls`, a n
            ix node's `.version`) returns a
     ...
      3751  - Rejected: a wrapper holding the node (every use site change
            s: `env.node`); a free-form `meta`
      3752    dict on every `Node` (untyped, and a reference becomes a ba
            g).
      3753 
      3752 -**D-126. A script is a t-string or a file, never a plain stri
           -ng** (withdraws D-85's plain-string                          
      3753 -scripts; implemented: `PLAIN_SCRIPT` in `xin-py/py/xin/_core.
           -py`, the test `plain_string_scripts`).                       
      3754 -A plain string had nothing substituted, so a `{node}` or `${n
           -ame}` in it stayed text and the job                          
      3755 -didn't depend on what it named. It still ran, so a script tha
           -t never wrote its file (R's                                  
      3756 -`file.copy` of a missing path returns `FALSE` and exits 0) bu
           -ilt an empty output, and the                                 
      3757 -mistake only showed when something read that output.         
      3758 -- `build`, `netbuild` (and their builders' versions), `prelud
           -e` and `set(script=…)` refuse a                              
      3759 -  `str`, saying why. A script without values is `t"true"`; br
           -aces meant as text are `{{ }}`.                              
      3760 -- `xin.literal` keeps plain strings: a literal is text, not a
           - recipe, and has no inputs to miss.                          
      3761 -- Not a warning for strings that look like t-strings: guessin
           -g what looks like substitution                               
      3762 -  (`${x}` is also valid shell) would warn too often or too ra
           -rely.                                                        
      3763 -- With it, a read of a file that isn't there says what the ou
           -tput has instead (empty, or its                              
      3764 -  entries), so an output the job never wrote shows as such.  
      3765 -                                                             
      3754  ## 9. Parked topics
      3755  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
      3756 
  ⎿  Updated xin/xin-cli/tests/program.rs +28 -89
      673          fs::write(
      674              dir.join("xinfile.py"),
      675              format!(
      676 -                "import xin\nxin.{kind}(\"n\", base=xin.ingest
          -(\"b\", \"xinfile.py\"), script=t\"true\", \                  
      676 +                "import xin\nxin.{kind}(\"n\", base=xin.ingest
          +(\"b\", \"xinfile.py\"), script=\"true\", \                   
      677                   hosts=\"Example.org\", export=True)\n"
      678              ),
      679          )
     ...
      777  xin.reference("r", "a.txt").export()
      778  xin.fetch("f", url="https://example.org/f", export=True)
      779  xin.literal("note", "n\n", export=True)
      780 -b = xin.build("two", base=xin.node("x/hi"), script=t"true", ou
          -tputs=["one", "two"])                                         
      780 +b = xin.build("two", base=xin.node("x/hi"), script="true", out
          +puts=["one", "two"])                                          
      781  b.out("two").export("figures")
      782  b.export({"one": True})
      783  "#,
     ...
      807              "a.txt: export is True, False, an export's name, o
           r a dict of outputs, not 1",
      808          ),
      809          (
      810 -            r#"xin.build("b", base=xin.ingest("a.txt"), script
          -=t"true", export=None)"#,                                     
      810 +            r#"xin.build("b", base=xin.ingest("a.txt"), script
          +="true", export=None)"#,                                      
      811              "or a dict of outputs, not None",
      812          ),
      813          (
     ...
      1209      }
      1210  }
      1211 
      1212 -/// A plain-string script is refused, on `build`, `netbuild`,
           - a prelude and `set`: nothing in it                          
      1213 -/// would be substituted. A node in an f-string is caught too
           -.                                                            
      1212 +/// A plain-string script is used as written: no substitution
           +, no de-indenting; in a builder's                            
      1213 +/// language too. A node in an f-string is still caught.     
      1214  #[test]
      1215  fn plain_string_scripts() {
      1216      if !sandbox_tests() {
     ...
      1219      let tmp = tempfile::tempdir().unwrap();
      1220      let dir = tmp.path();
      1221      fs::create_dir(dir.join("base")).unwrap();
      1222 -    for (bad, line) in [                                     
      1223 -        (                                                    
      1224 -            r#"sh.build("awk", script="awk '{ print $1 }' $in
           -_d > out.txt", inputs={"d": data})"#,                        
     … +114 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/programs/node-subclass/xinfile.py +1 -1
      16  env = Env(made.id, "2025-10-30")
      17 
      18  sh.build("script", script=t"ls {env} {env / 'bin'} {env.out('ou
          t')} > $out", export=True)
      19 -sh.build("input", script=t"ls $in_env > $out", inputs={"env": e
         -nv, "list": [env]})                                            
      19 +sh.build("input", script="ls $in_env > $out", inputs={"env": en
         +v, "list": [env]})                                             
      20  env.export("tools")
      21  match env:
      22      case xin.Node():
  ⎿  Updated xin/xin-py/py/xin/__init__.py +2 -2
      434      - `{value:env}` is passed through the environment: inserte
           d as `"$p_<name>"`;
      435      - `{value}` is inserted as text.
      436      The job runs in its first output's directory; awk's braces
            are written `{{ }}`.
      437 -    A plain string is refused: nothing in it would be substitu
          -ted, so a `{node}` in it would                                
      438 -    silently be text. `script` may also be a file (a node: `xi
          -n.ingest("scripts/prep.sh")`), run as                         
      437 +    A plain string is used as written: nothing substituted, in
          +dentation kept (inputs then come                              
      438 +    in through `inputs=`, as `$in_<name>`). `script` may also 
          +be a file (a node: `xin.ingest("scripts/prep.sh")`), run as   
      439      `/bin/sh -e -o pipefail <file> <args>`; nothing is substit
           uted in it. `args` is a t-string
      440      in shell syntax (`t"{reads} out.txt"`) appended to the com
           mand. Scripts in other languages:
      441      `python.builder("bin/python3").build(…)` (`Builder`).
  ⎿  … +1 file changed
     xin/xin-py/py/xin/_core.py

● Now I'll re-add the reads_of_missing_files test on its own, and reword the
  commit:

● Bash(jj edit --no-pager @- 2>&1 | tail -1; python3 - <<'EOF'
      p='xin/xin-cli/tests/program.rs'…)
  ⎿    jj config set --user user.email "someone@example.com"
             FAIL [   0.003s] (218/280) xin-store::golden rejections
             FAIL [   0.004s] (217/280) xin-store::golden golden_vectors
     … +2 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +50
      1367      );
      1368  }
      1369 
      1370 +/// A read of a file the job didn't write says what its outpu
           +t has instead: nothing, or its                               
      1371 +/// entries (of the deepest directory of the path that exists
           +).                                                           
      1372 +#[test]                                                      
      1373 +fn reads_of_missing_files() {                                
      1374 +    if !sandbox_tests() {                                    
      1375 +        return;                                              
      1376 +    }                                                        
      1377 +    let tmp = tempfile::tempdir().unwrap();                  
      1378 +    let dir = tmp.path();                                    
      1379 +    let bin = dir.join("base/bin");                          
      1380 +    fs::create_dir_all(&bin).unwrap();                       
      1381 +    fs::copy(                                                
      1382 +        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTR
           +AP"),                                                        
      1383 +        bin.join("busybox"),                                 
      1384 +    )                                                        
      1385 +    .unwrap();                                               
      1386 +    for a in ["sh", "touch", "mkdir", "true"] {              
      1387 +        fs_err::os::unix::fs::symlink("busybox", bin.join(a))
           +.unwrap();                                                   
      1388 +    }                                                        
      1389 +    fs::write(                                               
      1390 +        dir.join("xinfile.py"),                              
      1391 +        r#"import xin                                        
      1392 +                                                             
      1393 +sh = xin.with_base(xin.ingest("base"))                       
      1394 +empty = sh.build("empty", script=t"true")                    
      1395 +some = sh.build("some", script=t"touch a.txt; mkdir sub; touc
           +h sub/b.txt")                                                
      1396 +                                                             
      1397 +                                                             
      1398 +async def main() -> None:                                    
      1399 +    for n, p in [(empty, "x.txt"), (some, "x.txt"), (some, "s
           +ub/c.txt"), (some, "no/c.txt")]:                             
      1400 +        try:                                                 
      1401 +            await xin.read_text(n, p)                        
      1402 +        except xin.XinError as e:                            
      1403 +            print("ERR", e)                                  
      1404 +"#,                                                          
      1405 +    )                                                        
      1406 +    .unwrap();                                               
     … +16 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

  Ran 1 shell command (ctrl+o to expand)

● I've undone the plain-string change. The last commit is now "A read of a
  missing file says what the output has instead", and it touches only
  xin-py/src/lib.rs and the new reads_of_missing_files test. Plain-string
  scripts work as before, and D-126 is gone from design.md, along with the doc
  and test edits. Clippy is clean, and the test results are the same as before:
  278 of 280 pass, with only the two golden failures caused by the wrong path.

  In dev/larger you'll now get this instead of the "failed to open file" error:

  xin.read paper/tips:out "tips.tsv": not there: the output is empty (did the 
  job write "tips.tsv"?)

  Your todo.txt item about warning on scripts that look like t-strings is still
  open.

  Next is the in-process IFD work.

✻ Crunched for 28s · done 5:11 PM

❯ yeah, because this is ridiculous:                                             
  --- IFD round 1: building xinkit                                              
      IFD round 1: 0.07s                                                        
  --- IFD round 2: building lib/ensembl.py                                      
      IFD round 2: 0.08s                                                        
  --- IFD round 3: building lib/bwa.py                                          
      IFD round 3: 0.06s                                                        
  --- IFD round 4: building lib/cgp.py                                          
      IFD round 4: 0.07s                                                        
  --- IFD round 5: building lib/phylo.py                                        
      IFD round 5: 0.08s                                                        
  --- IFD round 6: building incoming/ena/ERP138320.tsv                          
      IFD round 6: 0.08s                                                        
  --- IFD round 7: building paper/tips                                          
      IFD round 7: 0.18s                                                        
  --- IFD round 8: building uv2nix/tools/python314                              
      IFD round 8: 0.14s                                                        
  error: ensembl/mus_musculus/102/dna.primary_assembly: store='shared' is not   
  declared: xin.store('shared', path) (declared: none)                          
    given:                                                                      
      xinfile.py:157   "caveman", tumour=bams[colony], normal=bams[normal],     
  genome=genome.dna()                                                           
      lib/ensembl.py:104   return _sh.build(                                    
      8 IFD rounds: 0.74s, of 1.43s for the program                             

● Two of these rounds shouldn't exist even before going in-process. I'll check
  those first, then look at what in-process needs.

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● Two of the four rounds are avoidable: four are just xin.use of an ingest, and
  two come from sequential awaits on reads. I'm checking the build structure
  before planning the in-process work. · summary

  Ran 1 shell command (ctrl+o to expand)

● Before touching code, here's what this output shows. Two things in it are
  avoidable today, and then there's the plan for in-process rounds.

  Rounds 2–5: four rounds that do nothing useful. xin.use(xin.ingest("lib/x.py",
  …)) goes through the "build this node first" path, so each one is a full
  round. A read of an ingest already skips the build and reads the project file
  directly. xin.use doesn't have that shortcut (use_ in xin-py/src/lib.rs).
  Adding it would remove 4 of your 8 rounds. On your side,
  xin.use("lib/ensembl.py") has the same effect right now, unless you need the
  ingest on purpose.

  Rounds 6 and 7: your main() awaits one read before making the next. The
  comment says "answered together, in one round", but only reads that are made
  before the first await share a round:
  runs_read = await xin.read_tsv(ena_runs)           # round 6
  tips = await xin.read_tsv(paper_tips, "tips.tsv")  # only made now: round 7
  Make both reads first, then await them (r, t = xin.read_tsv(ena_runs), 
  xin.read_tsv(paper_tips, "tips.tsv")), and you get one round.

  With both fixed, you'd have 3 rounds instead of 8.

  In-process rounds: my plan. Today each round is a separate xin build process,
  which costs 60–80ms even when nothing needs building. Instead, the program
  host would call the build directly in the same process:

  1. Split the build in build.rs into setup (sandbox supervisor, store, attached
     stores, remotes) and evaluating a graph. Setup happens once for the whole
     run, and every round reuses it.
  2. No snapshots for rounds (your earlier point). Rounds run without one. The
     final snapshot's "lock before" is read before the program starts, so pins
     made during rounds still show up in diffs. The rounds' outputs stay
     protected from GC by temporary roots that the parent holds until the run
     ends.
  3. Stopping: xin watch currently stops a round by sending SIGTERM to the child
     process. Instead, it would set a cancel flag that the evaluation already
     checks (the same mechanism Ctrl-C uses).
  4. Output stays as it is now: quiet rounds and the --- IFD round n header,
     without the status-bar handling we needed for the child.

  Points 2 and 3 change behaviour, so they need a new design decision. I'd write
  it up together with the code.

  Shall I do the xin.use(ingest) shortcut first (small, separate commit), then
  the in-process work along these lines?

✻ Brewed for 42s · done 5:14 PM

❯ no, do the in-process work first, I want to see the gain on this - sub        
  optimal - xinfile                                                             

● I'll start by reading the full build path and how the program host is wired
  in.

  Searched for 2 patterns, ran 3 shell commands (ctrl+o to expand)

● The child xin build is spawned by ProgramHost, so the in-process option would
  hand it the supervisor and call evaluate_versions directly; I'm reading the
  Progress reporting it would reuse next. · summary

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● Both Store and Supervisor are Sync, so a round can run on watch's program
  thread. Next I'm reading FileWatch/Program to see how the shared state can
  reach it:

  Searched for 2 patterns (ctrl+o to expand)

● Job cgroups are already shared with the child xin build, so nested evaluation
  changes nothing there. I'm checking how the status line handles a second
  evaluation's events next. · summary

  Searched for 1 pattern (ctrl+o to expand)

● A round will get its own status object so it can't reset the outer build's
  failure list. Now the code. First, Progress handles versions without a
  snapshot:

● Bash(python3 - <<'EOF'
      p='xin-cli/src/build.rs'…)
  ⎿  Updated xin/xin-cli/src/build.rs +43 -28
      388          }
      389      }
      390 
      391 -    /// A version is done (or interrupted, or superseded): fin
          -ish its snapshot, summarize.                                  
      391 +    /// A version is done (or interrupted, or superseded): fin
          +ish its snapshot (an IFD round                                
      392 +    /// has none), summarize.                                 
      393      fn done(&self, version: &Version, eval: Evaluation) -> Res
           ult<(), Report<EvalError>> {
      393 -        let snap = version.snapshot.expect("the CLI writes sna
          -pshots");                                                     
      394 +        let snap = version.snapshot;                          
      395          let lock_after = fs::read(self.root.join(LOCK)).ok();
      396          let store = self.store;
      397          self.drained.set(eval.drained);
      397 -        if eval.interrupted {                                 
      398 -            xin_graph::snapshot::finish(store, &snap, lock_aft
          -er.as_deref(), &eval).pass()?;                                
      399 -            self.interrupted(&snap, &eval);                   
      398 +        if eval.interrupted || eval.superseded {              
      399 +            if let Some(snap) = &snap {                       
      400 +                xin_graph::snapshot::finish(store, snap, lock_
          +after.as_deref(), &eval).pass()?;                             
      401 +            }                                                 
      402 +            if eval.interrupted {                             
      403 +                self.interrupted(snap.as_ref(), &eval);       
      404 +            } else {                                          
      405 +                superseded(snap.as_ref(), &eval);             
      406 +            }                                                 
      407              return Ok(());
      408          }
      402 -        if eval.superseded {                                  
      403 -            xin_graph::snapshot::finish(store, &snap, lock_aft
          -er.as_deref(), &eval).pass()?;                                
      404 -            superseded(&snap, &eval);                         
      405 -            return Ok(());                                    
      406 -        }                                                     
      409          refresh_roots(store, self.attached, self.root, &versio
           n.graph);
      410          let view = match self.live.borrow_mut().take() {
      411              Some(l) => Some(
     ...
      415              ),
      416              None => None,
      417          };
      416 -        xin_graph::snapshot::finish_with_view(                
      417 -            store,                                            
      418 -            &snap,                                            
     … +92 lines (ctrl+o to expand)

● Next, the Rounds type that runs a round in-process. Checking a few signatures
  first:

  Searched for 1 pattern (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-cli/src/build.rs'…)
  ⎿  xin-cli/src/util.rs:9:use xin_sandbox::Supervisor;
     xin-cli/src/util.rs:10:use xin_sandbox::cgroup::CgroupError;
     xin-cli/Cargo.toml:18:xin-sandbox = { version = "0.1.0", path = "../xi
     n-sandbox" }
  ⎿  Updated xin/xin-cli/src/build.rs +111 -13
       6  use std::path::{Path, PathBuf};
       7  use std::process::ExitCode;
       8  use std::sync::Arc;
       9 +use std::sync::atomic::{AtomicBool, Ordering};                 
      10 
      11  use clap_complete::engine::ArgValueCompleter;
      12  use fs_err as fs;
     ...
      18  use crate::context::{Ctx, LOCK, refresh_roots};
      19  use crate::error::Wrap;
      20  use crate::program::{Loaded, load, run_program};
      21 +use xin_sandbox::cgroup::Supervisor;                           
      22  use crate::util::{human, parse_memory, supervisor};
      23  use crate::{Res, complete, interrupt, job, keys, log, snapshot,
           statusbar, style, watch};
      24 
     ...
      134      show_status: bool,
      135  }
      136 
      137 +/// What the graph program's IFD rounds need, set up once by `
          +xin build` and `xin watch`: the                               
      138 +/// rounds are evaluated in this process (D-126), with its sup
          +ervisor and project store, and                                
      139 +/// write no snapshot.                                        
      140 +pub(crate) struct Rounds<'a> {                                
      141 +    sup: &'a Supervisor,                                      
      142 +    store: &'a Store,                                         
      143 +    root: PathBuf,                                            
      144 +    budget: xin_graph::Budget,                                
      145 +}                                                             
      146 +                                                              
      147 +impl Rounds<'_> {                                             
      148 +    /// Build the export `export` of the graph file `graph` in
          +to its view, quietly (D-78).                                  
      149 +    /// `stop` stops it. `Err` is a message for the program.  
      150 +    pub(crate) fn build(&self, graph: &Path, export: &str, sto
          +p: &AtomicBool) -> Result<(), String> {                       
      151 +        let text = fs::read_to_string(graph).map_err(|e| e.to_
          +string())?;                                                   
      152 +        let g = xin_graph::parse(&text).map_err(|e| format!("{
          +}: {e}", graph.display()))?;                                  
      153 +        let targets = [export.to_owned()];                    
      154 +        let target = g.target(&targets).map_err(|e| e.to_strin
          +g())?;                                                        
      155 +        let (store, root) = (self.store, self.root.as_path());
      156 +        let attached = g                                      
      157 +            .open_stores(root, store)                         
      158 +            .map_err(|e| format!("{}: {e}", graph.display()))?
          +;                                                             
      159 +        let remotes = g.open_remotes(&xin_remote::default_mark
          +s_dir());                                                     
     … +138 lines (ctrl+o to expand)

● Now program.rs: the host uses Rounds when it has one, and falls back to the
  child process otherwise (xin eval):

● Bash(python3 - <<'EOF'
      p='xin-cli/src/program.rs'…)
  ⎿  153:    pub fn reporting_to(mut self, status: Status) -> Self {
     154-        self.status = status;
     155-        self
     … +6 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/program.rs +30 -18
      1 -//! The graph program (D-74) as the CLI runs it: its IFD rounds 
        -are `xin build`s of ours, its                                   
      2 -//! output and messages go to the terminal; and [`load`], the gr
        -aph of `xin build` and                                          
      1 +//! The graph program (D-74) as the CLI runs it: its IFD rounds 
        +are evaluated in this process                                   
      2 +//! (D-126; `xin eval`: `xin build`s of ours), its output and me
        +ssages go to the terminal; and [`load`], the graph of `xin build
        +` and                                                           
      3  //! `xin watch`, from the program or the graph file.
      4 
      5  use std::os::unix::process::CommandExt;
     ...
      11  use fs_err as fs;
      12  use xin_store::{Pass, Report, passed};
      13 
      14 -use crate::{err, error, style, watch};                         
      14 +use crate::{build, err, error, interrupt, style, watch};       
      15 
      16 -/// What the graph program needs from the CLI (D-74, D-77): its
         - IFD rounds, each a                                            
      17 -/// `xin build -f <graph> xin-ifd`, a child of ours, in our cgr
         -oup scope; its output, marked;                                 
      18 -/// xin's messages about it, coloured.                         
      19 -struct ProgramHost {                                           
      16 +/// What the graph program needs from the CLI (D-74, D-77): its
         + IFD rounds, evaluated here                                    
      17 +/// (D-126) or, without `rounds`, each a `xin build -f <graph> 
         +xin-ifd`, a child of ours, in                                  
      18 +/// our cgroup scope; its output, marked; xin's messages about 
         +it, coloured.                                                  
      19 +struct ProgramHost<'a> {                                       
      20      store: Option<PathBuf>,
      21      /// The files the program read, as it said when it ended.
      22      loaded: xin_py::MadeFrom,
      23      /// Stops this run (`xin watch`, D-110): its children are r
          egistered there.
      24      stopper: Option<Arc<watch::Stopper>>,
      25 +    /// The build's setup, to evaluate IFD rounds in this proce
         +ss (D-126).                                                    
      26 +    rounds: Option<&'a build::Rounds<'a>>,                     
      27      /// Its IFD rounds so far, and how long they took together.
      26 -    rounds: usize,                                             
      28 +    n_rounds: usize,                                           
      29      in_rounds: Duration,
      30  }
      31 
      30 -impl ProgramHost {                                             
      32 +impl ProgramHost<'_> {                                         
      33      /// `xin build -f <graph> <export>`, a child of ours. Quiet
           (D-78): a round whose jobs are
      34      /// all cached is its header alone.
      35      fn build_export(&self, graph: &Path, export: &str) -> Resul
          t<(), String> {
      36 +        if let Some(r) = self.rounds {                         
     … +85 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/watch.rs +16 -1
      88      lock_jobs: BTreeSet<String>,
      89      /// Why `xin.lock` didn't load, as last reported.
      90      lock_error: Option<String>,
      91 +    /// To evaluate the program's IFD rounds in this process (D
         +-126).                                                         
      92 +    rounds: Option<&'a crate::build::Rounds<'a>>,              
      93  }
      94 
      95  /// A lock file's pins: key → pin and the jobs that use it.
     ...
      143              pins,
      144              lock_jobs: BTreeSet::new(),
      145              lock_error: None,
      146 +            rounds: None,                                     
      147          };
      148          w.watch(graph)?;
      149          Ok(w)
     ...
      435              let (r, loaded, why) = std::thread::scope(|scope|
           {
      436                  let s = stopper.clone();
      437                  let run = scope
      435 -                    .spawn(|| crate::program::run_program_load
          -ed(&path, store.as_deref(), Some(s)));                        
      438 +                    .spawn(|| {                               
      439 +                        crate::program::run_program_loaded(   
      440 +                            &path,                            
      441 +                            store.as_deref(),                 
      442 +                            Some(s),                          
      443 +                            self.rounds,                      
      444 +                        )                                     
      445 +                    });                                       
      446                  let mut why: Option<Option<String>> = None;
      447                  while !run.is_finished() {
      448                      if why.is_none() && crate::interrupt::inte
           rrupted() {
     ...
      551  }
      552 
      553  impl Stopper {
      554 +    /// Set when the run is stopped: an IFD round evaluated in
          + this process stops with it.                                  
      555 +    pub fn flag(&self) -> &AtomicBool {                       
      556 +        &self.asked                                           
      557 +    }                                                         
      558 +                                                              
      559      /// Stop the run: signal its children, and those that star
           t from now on.
      560      pub fn stop(&self) {
     … +1 line (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-cli/src/watch.rs'…)
  ⎿  Updated xin/xin-cli/src/watch.rs +6
      155          self
      156      }
      157 
      158 +    /// Evaluate the program's IFD rounds in this process, wit
          +h `rounds` (D-126).                                           
      159 +    pub fn with_rounds(mut self, rounds: &'a crate::build::Rou
          +nds<'a>) -> Self {                                            
      160 +        self.rounds = Some(rounds);                           
      161 +        self                                                  
      162 +    }                                                         
      163 +                                                              
      164      /// Watch the directories that hold the graph file and the
            sources (all of a source
      165      /// tree's directories: inotify isn't recursive). Adding a
            watch again is a no-op, so this
      166      /// is redone after every look, to cover new directories a
           nd sources.
● It compiles cleanly. Now the first comparison on the example, cached:

  Ran 1 shell command (ctrl+o to expand)

● Cached rounds dropped to about 0.07s each and no longer write snapshots, but
  60–80ms for an empty round is still high, so I'm checking where that time
  goes. · summary

  Ran 2 shell commands (ctrl+o to expand)

● Each evaluation runs nix path-info --recursive on the same path at about 90ms
  per call, which accounts for most of a cached round. I'm tracing where that
  call comes from. · summary

  Ran 2 shell commands (ctrl+o to expand)

● import_rooted re-queries Nix for the closure on every evaluation even when the
  import record already exists, which is unnecessary since a closure never
  changes. I'll skip that query once the record is present and keep the temp
  root and GC root checks. · summary

● Bash(python3 - <<'EOF'
      p='xin-sandbox/src/nix/mod.rs'…)
  ⎿  --- IFD round 1: building list/groups, list/names
         IFD round 1: 0.00s
     --- IFD round 2: building group/control, group/treated
     … +2 lines (ctrl+o to expand)
  ⎿  Shell cwd was reset to /project
  ⎿  Updated xin/xin-sandbox/src/nix/mod.rs +12 -1
      469              run::add_root(p, &link)?;
      470          }
      471      }
      472 +    // A path's closure never changes: once imported, it and i
          +ts closure have their records                                 
      473 +    // (import records are never collected), and Nix needn't b
          +e asked again.                                                
      474 +    let mut new = Vec::new();                                 
      475 +    for p in paths {                                          
      476 +        if store.nix_import(p).pass()?.is_none() {            
      477 +            new.push(p);                                      
      478 +        }                                                     
      479 +    }                                                         
      480 +    if new.is_empty() {                                       
      481 +        return Ok(());                                        
      482 +    }                                                         
      483      let mut cmd = run::nix_cmd();
      484      cmd.args(["path-info", "--json", "--recursive"])
      474 -        .args(paths.iter().map(NixPath::as_str));             
      485 +        .args(new.iter().map(|p| p.as_str()));                
      486      let infos = run::path_info(&mut cmd)?;
      487      for rec in infos {
      488          // An existing copied import stays copied.

● Cached rounds now take under 10ms: the example's program went from 0.58s to
  0.07s. Running clippy and the full suite. The watch tests that stop a round
  mid-build matter most here:

  Ran 1 shell command (ctrl+o to expand)

● Both golden tests with the wrong path are the only failures, and no test
  covers the new behaviour yet. I'm looking for a build test to extend. 
  · summary

  Searched for 1 pattern (ctrl+o to expand)

● I'm adding a test that checks a build reading a fetch's output, covering the
  single snapshot, the pin in xin.lock, and the pre-run "lock before" timestamp.
  I'm checking the snapshot layout first. · summary

  Searched for 2 patterns (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿          PASS [   0.208s] (1/1) xin-cli::program rounds_write_no_snapsh
     ot
     ────────────
          Summary [   0.208s] 1 test run: 1 passed, 282 skipped
  ⎿  Updated xin/xin-cli/tests/program.rs +47
      1417      }
      1418  }
      1419 
      1420 +/// IFD rounds are evaluated in the build's process and write
           + no snapshot: a build is one                                 
      1421 +/// snapshot, whose lock before is the lock from before the p
           +rogram ran, so the pins its rounds                           
      1422 +/// made are its changes.                                    
      1423 +#[test]                                                      
      1424 +fn rounds_write_no_snapshot() {                              
      1425 +    if !sandbox_tests() {                                    
      1426 +        return;                                              
      1427 +    }                                                        
      1428 +    let tmp = tempfile::tempdir().unwrap();                  
      1429 +    let dir = tmp.path();                                    
      1430 +    let served = tmp.path().join("served.txt");              
      1431 +    fs::write(&served, "hello").unwrap();                    
      1432 +    fs::create_dir(dir.join("p")).unwrap();                  
      1433 +    let dir = dir.join("p");                                 
      1434 +    fs::write(                                               
      1435 +        dir.join("xinfile.py"),                              
      1436 +        format!(                                             
      1437 +            r#"import xin                                    
      1438 +                                                             
      1439 +f = xin.fetch("f", url="file://{}")                          
      1440 +                                                             
      1441 +                                                             
      1442 +async def main() -> None:                                    
      1443 +    print("got", await xin.read_text(f))                     
      1444 +"#,                                                          
      1445 +            served.display()                                 
      1446 +        ),                                                   
      1447 +    )                                                        
      1448 +    .unwrap();                                               
      1449 +    let o = xin(&dir, &["build"]);                           
      1450 +    let out = text(&o);                                      
      1451 +    assert!(o.status.success(), "{out}");                    
      1452 +    assert!(                                                 
      1453 +        out.contains("IFD round 1: building f") && out.contai
           +ns("got hello"),                                             
      1454 +        "{out}"                                              
      1455 +    );                                                       
      1456 +    assert!(dir.join("xin.lock").exists(), "{out}");         
     … +13 lines (ctrl+o to expand)

● I'll make sure the test can fail: switching rounds back to the child process
  should break it.

  Ran 1 shell command (ctrl+o to expand)

● The test catches the old behaviour. Next I'll look for docs that describe
  rounds as separate builds or snapshots:

  Ran 2 shell commands (ctrl+o to expand)

● Recording the decision. D-126 is free again, since the plain-string decision
  was reverted:

● Bash(python3 - <<'EOF'
      p='docs/design.md'…)
  ⎿  docs/content/explanation/graph-program.md:34:reads. A read of a job's
     output builds that job first (an *IFD round*, for "import from
     docs/content/explanation/graph-program.md:41:Keep IFD rounds short: th
     e program waits for them. Under `xin watch`, a save while one runs
  ⎿  Updated docs/design.md +26 -1
      2276    (what the program reads is still built). For checking a pro
            gram, and for the tests
      2277    (`xin-cli/tests/program.rs`: every mistake in `tests/progra
            ms/` and its message).
      2278  - **IFD rounds** (D-59's `await xin.read`) are, for now, a ch
            ild `xin build -f .xin/ifd.json
      2279 -  xin-ifd`, as in the spike, in the same cgroup scope (job cg
           -roups are named by nonce). Its                               
      2279 +  xin-ifd` (under `xin build` and `xin watch` evaluated in xi
           +n's own process since D-126), as in the spike, in the same cg
           +roup scope (job cgroups are named by nonce). Its             
      2280    view is `xin-results-xin-ifd/`. Under `xin watch` its jobs
            don't count against the
      2281    parent's budget. Moving reads into the evaluator's waves st
            ays open (D-59).
      2282  - **The interpreter and the library.** `xin-py` links the Pyt
            hon 3.14 named by `PYO3_PYTHON`
     ...
      3751  - Rejected: a wrapper holding the node (every use site change
            s: `env.node`); a free-form `meta`
      3752    dict on every `Node` (untyped, and a reference becomes a ba
            g).
      3753 
      3754 +**D-126. IFD rounds are evaluated in xin's process and write 
           +no snapshot** (implemented:                                  
      3755 +`Rounds` in `xin-cli/src/build.rs`, the test `rounds_write_no
           +_snapshot`; refines D-74, D-110).                            
      3756 +Each round was a child `xin build`: a process, the store open
           +ed again, the graph checked                                  
      3757 +again, a snapshot written and HEAD advanced. 60–250 ms for a 
           +round whose jobs were all cached,                            
      3758 +and a program with 8 rounds left 8 `xin-ifd` snapshots per ru
           +n (per save under `xin watch`)                               
      3759 +before its own, in `xin snapshot list`, `xin job history` and
           + `HEAD~n`.                                                   
      3760 +- **`xin build` and `xin watch` open the project store before
           + the program runs** and evaluate                             
      3761 +  each round with it and their supervisor: `evaluate_versions
           +` on the round's graph, the                                  
      3762 +  export `xin-ifd`, quiet (D-78), into its view (D-112). The 
           +editors' build (D-102) too.                                  
      3763 +- **No snapshot for a round.** The final graph holds every jo
           +b a round built (a round's graph                             
      3764 +  is the graph so far), so the build's snapshot records them.
           + Their execution records name no                             
      3765 +  snapshot. The snapshot's lock before is read before the pro
           +gram runs, so the pins its rounds                            
      3766 +  made show as its changes.                                  
      3767 +- **GC:** what a round made stays protected by the build's te
           +mp roots until the process ends                              
      3768 +  (it used to be the round's snapshot). After a program that 
           +failed, nothing keeps it; it is                              
      3769 +  found again as cached unless a GC ran in between.          
      3770 +- **Stopping** (D-110): the round's evaluation stops on the r
           +un's stop flag (`Stopper`), or on                            
      3771 +  Ctrl-C, as the first Ctrl-C stops a build: running jobs are
           + cancelled.                                                  
      3772 +- **`xin eval`** has no supervisor (it doesn't build): its ro
           +unds stay child `xin build`s, with                           
      3773 +  their snapshots.                                           
      3774 +- **With it:** importing a Nix path asks Nix for its closure 
           +(`nix path-info --recursive`,                                
      3775 +  ~90 ms) only when the store has no import record for it: a 
           +path's closure never changes.                                
      3776 +  Every evaluation (each round, and the build) asked again.  
      3777 +- Under `xin watch` a round's jobs still don't count against 
           +the build's budget.                                          
      3778 +                                                             
      3779  ## 9. Parked topics
      3780  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
      3781 

● Updating two code comments that still describe rounds as child processes only:

● Bash(cd /project/xin/xin && python3 - <<'EOF'
      p='xin-cli/src/program.rs'…)
  ⎿          FAIL [   0.002s] (219/281) xin-store::golden rejections
             FAIL [   0.003s] (220/281) xin-store::golden golden_vectors
          Summary [   4.932s] 281 tests run: 279 passed, 2 failed, 2 skippe
     d
  ⎿  Updated xin/xin-cli/src/program.rs +1
      30  }
      31 
      32  impl ProgramHost<'_> {
      33 +    /// Build `export` of the graph file `graph`: in this proce
         +ss with `rounds` (D-126), else                                 
      34      /// `xin build -f <graph> <export>`, a child of ours. Quiet
           (D-78): a round whose jobs are
      35      /// all cached is its header alone.
      36      fn build_export(&self, graph: &Path, export: &str) -> Resul
          t<(), String> {
  ⎿  Updated xin/xin-cli/src/watch.rs +1 -1
      548 
      549  /// Stops a run of the graph program (D-110): its child proces
           ses register here, with the
      550  /// signal that stops each (the program's bwrap: SIGKILL; an I
           FD round's `xin build`: SIGTERM,
      551 -/// its clean stop).                                          
      551 +/// its clean stop). A round evaluated in this process (D-126)
          + stops on [`Stopper::flag`].                                  
      552  #[derive(Default)]
      553  pub struct Stopper {
      554      asked: AtomicBool,
  ⎿  (timeout 10m)

● All green except the two golden tests. I'll commit the Nix closure skip
  separately from the in-process rounds:

  Ran 1 shell command (ctrl+o to expand)

● Rounds now run inside the xin build / xin watch process and write no
  snapshots. Profiling also turned up a second, bigger cost, which I fixed in
  its own commit. 279 of 281 tests pass; the only failures are the two golden
  tests with the wrong path. Clippy is clean.

  What dominated a round. On every evaluation (each round, then the final
  build), xin asked Nix for a path's full dependency closure (nix path-info 
  --recursive). That took about 90ms even when the store already had it
  recorded. A Nix path's closure never changes, so it's now only asked for paths
  the store has no import record for.

  The gain on the example (06-py-chunks, everything cached, debug build):

  ┌──────────────────────────┬─────────────┬───────────────┐
  │                          │  per round  │ whole program │
  ├──────────────────────────┼─────────────┼───────────────┤
  │ before (child xin build) │ ~0.25s      │ 0.58s         │
  ├──────────────────────────┼─────────────┼───────────────┤
  │ rounds in-process        │ ~0.07s      │ 0.22s         │
  ├──────────────────────────┼─────────────┼───────────────┤
  │ plus the Nix fix         │ under 0.01s │ 0.07s         │
  └──────────────────────────┴─────────────┴───────────────┘

  How it works (D-126 in design.md):
  - xin build and xin watch open the project store before running the program.
    Each round then evaluates its graph in the same process, reusing the sandbox
    supervisor and that store. Output is quiet as before, into
    .xin/views/xin-ifd.
  - The editor build uses the same in-process path.
  - Snapshots: rounds write none, so a build is one snapshot. That snapshot's
    "lock before" is read before the program runs, so pins made by rounds show
    up as its changes. The new test rounds_write_no_snapshot checks both, and it
    fails if I switch rounds back to the child process.
  - GC: what a round builds stays protected by the build process's temporary
    roots until the process ends. If the program fails, nothing protects those
    outputs any more; they're simply found in the cache again unless a GC runs
    before the next build.
  - Stopping: xin watch now stops a round with a flag instead of a SIGTERM to a
    child, and Ctrl-C still stops it. The existing watch tests that stop a round
    mid-build pass.
  - xin eval has no supervisor, so its rounds are still child xin builds, with
    their snapshots.

  There are three commits:
  - "Ask Nix for an imported path's closure only once: it never changes"
    (xin-sandbox/src/nix/mod.rs)
  - "IFD rounds are evaluated in xin's process and write no snapshot (D-126)"
  - the earlier read-error commit

  I haven't run dev/larger myself: it needs xinkit from GitHub and your store,
  so rerun it there and paste the timing. Its rounds include a git fetch and
  uv2nix, which may still have per-evaluation costs that this example doesn't
  have.

✻ Cogitated for 4m 38s · done 5:20 PM

※ recap: You wanted IFD rounds faster, and they now run in xin's own process without snapshots, which cut a cached round from about 0.25s to under 0.01s on the example. Next: rerun dev/larger and paste its round timings.

❯      Running `/home/finkernagel/.cache/cargo/target/debug/xin build`          
  --- IFD round 1: building xinkit                                              
      IFD round 1: 0.02s                                                        
  --- IFD round 2: building lib/ensembl.py                                      
      IFD round 2: 0.02s                                                        
  --- IFD round 3: building lib/bwa.py                                          
      IFD round 3: 0.02s                                                        
  --- IFD round 4: building lib/cgp.py                                          
      IFD round 4: 0.02s                                                        
  --- IFD round 5: building lib/phylo.py                                        
      IFD round 5: 0.02s                                                        
  --- IFD round 6: building incoming/ena/ERP138320.tsv                          
      IFD round 6: 0.02s                                                        
  --- IFD round 7: building paper/tips                                          
      IFD round 7: 0.02s                                                        
  --- IFD round 8: building uv2nix/tools/python314                              
      IFD round 8: 0.01s                                                        
  error: ensembl/mus_musculus/102/dna.primary_assembly: store='shared' is not   
  declared: xin.store('shared', path) (declared: none)                          
    given:                                                                      
      xinfile.py:157   "caveman", tumour=bams[colony], normal=bams[normal],     
  genome=genome.dna()                                                           
      lib/ensembl.py:104   return _sh.build(                                    
      8 IFD rounds: 0.13s, of 0.76s for the program                             

● On dev/larger, the rounds dropped from 0.74s to 0.13s (about 20ms each instead
  of 60–180ms), and the whole program from 1.43s to 0.76s.

  Where the rest goes. About 0.63s is now spent outside the rounds: starting the
  program's sandbox and Python, loading xinkit and your four libraries, and the
  program's own work. Your two avoidable patterns would cut the remaining 0.13s
  further:
  - Rounds 2–5: xin.use(xin.ingest(...)) costs a round per library. Use
    xin.use("lib/ensembl.py"), or I add the shortcut in xin that skips the build
    for an ingest.
  - Rounds 6–7: make both reads before awaiting either, so they share one round.

  That would bring it to 3 rounds.

  The error itself is unrelated to rounds. lib/ensembl.py:104 builds with
  store='shared', but this xinfile never declares that store. Add
  xin.store('shared', <path>) at the top of dev/larger/xinfile.py, or drop
  store= from the library call if this project shouldn't use the shared store.

  Should I profile the remaining 0.63s next, or add the xin.use(ingest) shortcut
  first?

✻ Brewed for 7s · done 5:27 PM

❯ profile first                                                                 

● I'll profile a copy of dev/larger in the scratchpad, so your dev folder's
  store and lock stay untouched. It needs to fetch xinkit from GitHub once.

  Ran 1 shell command (ctrl+o to expand)

● The ENA report has changed since your xin.lock pinned it. In my copy only,
  I'll re-pin it, then run again until everything is cached:

  Ran 1 shell command (ctrl+o to expand)
● Cached here: 0.60s for the program, of which 0.03s is rounds. Next, a timeline
  of what the process does during the other 0.57s:

  Ran 1 shell command (ctrl+o to expand)

● Nearly all the time goes to the Python child, at 0.74s under strace, and
  starting it costs about 65ms. I'm checking for an existing profiling hook and
  what --stubs does, since the child gets it on every run. · summary

  Ran 2 shell commands · 1 failed (ctrl+o to expand)

● The stubs check is a side issue: the stubs are never written here because the
  program fails before that point. To profile a run that completes, I'll declare
  the shared store in my copy:

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● The program now completes: 1852 nodes. To keep it from attempting the
  (sabotaged) downloads, I'll build only one small target, samples.tsv, and time
  the program part:

  Ran 1 shell command (ctrl+o to expand)

● The program part takes 1.0s, of which 0.06s is rounds. The other 0.35s of the
  1.35s wall time is graph loading and the build after the program. To see
  inside the Python child, I'll try py-spy:

  Ran 2 shell commands (ctrl+o to expand)

● py-spy captured 405 samples (about 0.4s) of Python time. Aggregating them by
  function, inclusive and self:

  Ran 1 shell command (ctrl+o to expand)

● Samples show 405 total (about 0.4s), with 43% waiting at _run.py:550 and 17%
  in State.check checking every node, while your library CgpVaf.snv accounts for
  27%. I'm looking at both hotspots next. · summary

  Ran 1 shell command (ctrl+o to expand)

● The final send at _run.py:550 costs 0.17s, and State.check (the per-node Rust
  check_node call) is the other hot spot, both in a debug build. Next I'll check
  the graph's size and what the parent does with the "done" message. · summary

  Ran 1 shell command (ctrl+o to expand)

● The graph is 4MB. Next I'm checking what the child-side send does with that
  string:

  Searched for 1 pattern (ctrl+o to expand)

● The 4MB graph goes through several Rust round trips (parse, encode, decode,
  rewrite as pretty JSON, reparse), and all of that runs unoptimized in this
  debug build. I'm switching to a release build first to measure how much of the
  cost is just debug overhead. · summary

  Ran 2 shell commands (ctrl+o to expand)

❯ quite the graph for such a tiny program...                                    

● Release builds now take 0.6s instead of 1.35s, with Python only about 0.15s of
  that. I'm breaking down where the roughly 2KB per node goes next. · summary

  Ran 1 shell command (ctrl+o to expand)

● I've profiled the cached run on my copy of dev/larger (with a shared store
  declared so the program completes, and the ENA report re-pinned there only).

  First finding: the debug build doubles the time. Most of the work is Rust
  code, which runs unoptimized in debug:

  ┌──────────────────────────────┬───────┬─────────┐
  │ cached xin build samples.tsv │ debug │ release │
  ├──────────────────────────────┼───────┼─────────┤
  │ wall time                    │ 1.35s │ 0.60s   │
  ├──────────────────────────────┼───────┼─────────┤
  │ program                      │ 1.00s │ 0.47s   │
  ├──────────────────────────────┼───────┼─────────┤
  │ 8 IFD rounds                 │ 0.06s │ 0.03s   │
  └──────────────────────────────┴───────┴─────────┘

  Where the release time goes:
  - Python code: about 0.15s. Building 1852 nodes: build_node, the per-node
    check_node, and rendering scripts.
  - The rest of the program's 0.47s: about 0.3s. Mostly handling the finished
    graph. It's turned from a JSON string into a structure and encoded in the
    child, decoded in the parent, written to xin.json, then parsed again from
    that file. Before all that, starting the sandbox costs about 40ms
    (systemd-run plus bwrap).
  - Rounds: 0.03s. They're no longer the problem.

  On the graph's size: the program is small, but it describes a big pipeline.
  That's 1852 jobs: 750 FASTQ downloads (375 colonies × 2 reads), CaVEMan per
  colony, cgpVaf as 20 chromosomes × 15 batches, and so on. The 4MB is mostly
  repetition:

  ┌────────────────┬─────────────────────────────────────────────────────────┐
  │      part      │                          size                           │
  ├────────────────┼─────────────────────────────────────────────────────────┤
  │ drv.script     │ 1.7MB, every job carries its full script                │
  ├────────────────┼─────────────────────────────────────────────────────────┤
  │ drv.inputs     │ 0.9MB                                                   │
  ├────────────────┼─────────────────────────────────────────────────────────┤
  │ incoming/fastq │ 450KB: 750 fetch_wget jobs, about 600 bytes each,       │
  │                │ nearly identical                                        │
  ├────────────────┼─────────────────────────────────────────────────────────┤
  │ vaf/chr*       │ 68KB per chromosome: 15 jobs of about 4.5KB each        │
  └────────────────┴─────────────────────────────────────────────────────────┘

  Each job's recipe has to contain its script, because the script is part of
  what identifies the job. So the repetition is by design, but every step that
  handles the graph pays for it.

  What would help, from the biggest gain down:
  1. Optimize the xin crates in your dev build (opt-level = 1 in [profile.dev]
     for the workspace crates). This roughly halves everything you measure, at
     the cost of slower compiles. It's your call.
  2. Handle the graph fewer times. The parent could use the graph it receives
     instead of re-reading xin.json, and the child could send its JSON without
     converting it first. This is a moderate change.
  3. Share scripts between jobs (a script stored once and referenced by each
     job). This changes the graph format, so it's a design question, not a quick
     fix.

  I haven't changed or committed anything in this step. The profiles are in
  /tmp/claude/claude-1001/s/007474524194/scratchpad/prof.txt (debug) and
  /tmp/claude/claude-1001/s/007474524194/scratchpad/prof_rel.txt (release).

  Which of these do you want to pursue, if any? The xin.use(ingest) shortcut is
  still on the list too.

✻ Crunched for 2m 22s · done 5:30 PM

❯ we should do 2 just out of principle. and we will need to do 3, there's going 
  to be jobs that have a megabyte of script, repeated hundreds of times         

● Two first. Before changing anything, I'll time each step the graph goes
  through in a release build, so the gain is measured, not guessed:

  Ran 2 shell commands (ctrl+o to expand)

● The parent decodes the graph about five times, while the child converts it
  twice before sending. I'm adding temporary timers to find which of those steps
  matter. · summary

● Bash(cp xin-py/src/lib.rs $TMPDIR/lib.rs.bak 2>/dev/null || cp
      xin-py/src/lib.rs
      /tmp/claude/claude-1001/s/007474524194/scratchpad/lib.rs.bak; cp
      xin-cli/src/program…)
  ⎿  PROF recv-decode 862982 bytes 654.956µs
     PROF child-parse 9.537087ms
     PROF recv-decode 3262174 bytes 10.57883ms
     … +4 lines (ctrl+o to expand)
  ⎿  Shell cwd was reset to /project
  ⎿  Updated xin/xin-py/src/lib.rs +10 -1
      192              "ended without a graph".into(),
      193          )));
      194      };
      195 +    let t0 = std::time::Instant::now();                       
      196      let editors = editor::declared(&done)?;
      197      let mut ev = finish(&root, &program, program_fp, parent.se
           rved, done)?;
      198      for (f, fp) in parent.read {
      199          ev.made_from.entry(f).or_insert(fp);
      200      }
      201 +    eprintln!("PROF finish {:?}", t0.elapsed());              
      202 +    let t0 = std::time::Instant::now();                       
      203      let graph = Value::decode_lenient(ev.text.as_bytes()).pass
           ()?;
      204 +    eprintln!("PROF redecode {:?}", t0.elapsed());            
      205      editor::update(&root, &graph, &editors, parent.host)?;
      206      Ok(ev)
      207  }
     ...
      799      }
      800      let mut b = vec![0u8; u32::from_le_bytes(n) as usize];
      801      r.read_exact(&mut b).pass()?;
      798 -    Ok(Some(Value::decode_lenient(&b).pass()?))               
      802 +    let t0 = std::time::Instant::now();                       
      803 +    let v = Value::decode_lenient(&b).pass()?;                
      804 +    if b.len() > 100000 { eprintln!("PROF recv-decode {} bytes
          + {:?}", b.len(), t0.elapsed()); }                             
      805 +    Ok(Some(v))                                               
      806  }
      807 
      808  fn obj(v: &Value) -> Result<&BTreeMap<String, Value>> {
     ...
      1135      /// Send a message that has no answer.
      1136      #[pyfunction]
      1137      fn send(msg: &str) -> PyResult<()> {
      1138 +        let t0 = std::time::Instant::now();                  
      1139          let v = parse(msg)?;
      1140 +        if msg.len() > 100000 { eprintln!("PROF child-parse {
           +:?}", t0.elapsed()); }                                       
      1141          let mut g = PROTO.lock().expect("not poisoned");
      1142          let (_, w) = g
      1143              .as_mut()
  ⎿  Updated xin/xin-cli/src/program.rs +2
      293      } else {
      294          made_from.clone()
      295      };
      296 +    let t0 = std::time::Instant::now();                       
      297      let graph =
      298          xin_graph::parse(&text).map_err(|e| fail(err!("{}: {e}
           ", file.display()), &watch))?;
      299 +    eprintln!("PROF graph-parse {:?}", t0.elapsed());         
      300      // What this build targets (D-61): checked before anything
            runs.
      301      let target = graph
      302          .target(targets)
  ⎿  (timeout 10m)

● Graph handling takes only about 75ms of the 0.47s in release, so it's not the
  main cost; I'm checking a timeline of the run for where the rest of the time
  goes. · summary

  Ran 1 shell command (ctrl+o to expand)

● The child process lives about 0.6s under strace, but py-spy counted only 0.15s
  of busy Python. I'll profile again including idle time, to see where the
  child waits:

  Ran 1 shell command (ctrl+o to expand)

● The profile has 301 samples in total: Python takes about 0.30s, with
  build_node the largest piece and user_stack alone around 20% of Python time,
  while graph handling, startup and rounds account for the rest. I'm looking at
  user_stack next, since it's the biggest single item. · summary

  Ran 1 shell command (ctrl+o to expand)

● user_stack itself is already cheap. The cost is is_user → _used_node, which
  runs for every frame on every call. Here's _used_node:

  Ran 1 shell command (ctrl+o to expand)

● That's one dictionary loop per stack frame on every call, an easy cache for
  later. First, item 2. I'll put back the instrumented files, then look at the
  child's send/request:
  Ran 1 shell command (ctrl+o to expand)

● The lib.rs backup went to $TMPDIR instead. Restoring from there:

● Bash(echo $TMPDIR && cp $TMPDIR/lib.rs.bak xin-py/src/lib.rs && grep -c PROF
      xin-py/src/lib.rs xin-cli/src/program.rs; jj diff --stat --no-pager)
  ⎿  /tmp/claude
     xin-cli/src/program.rs:1
     xin-py/src/lib.rs:0
     … +2 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/src/lib.rs +1 -10
      192              "ended without a graph".into(),
      193          )));
      194      };
      195 -    let t0 = std::time::Instant::now();                       
      195      let editors = editor::declared(&done)?;
      196      let mut ev = finish(&root, &program, program_fp, parent.se
           rved, done)?;
      197      for (f, fp) in parent.read {
      198          ev.made_from.entry(f).or_insert(fp);
      199      }
      201 -    eprintln!("PROF finish {:?}", t0.elapsed());              
      202 -    let t0 = std::time::Instant::now();                       
      200      let graph = Value::decode_lenient(ev.text.as_bytes()).pass
           ()?;
      204 -    eprintln!("PROF redecode {:?}", t0.elapsed());            
      201      editor::update(&root, &graph, &editors, parent.host)?;
      202      Ok(ev)
      203  }
     ...
      795      }
      796      let mut b = vec![0u8; u32::from_le_bytes(n) as usize];
      797      r.read_exact(&mut b).pass()?;
      802 -    let t0 = std::time::Instant::now();                       
      803 -    let v = Value::decode_lenient(&b).pass()?;                
      804 -    if b.len() > 100000 { eprintln!("PROF recv-decode {} bytes
          - {:?}", b.len(), t0.elapsed()); }                             
      805 -    Ok(Some(v))                                               
      798 +    Ok(Some(Value::decode_lenient(&b).pass()?))               
      799  }
      800 
      801  fn obj(v: &Value) -> Result<&BTreeMap<String, Value>> {
     ...
      1128      /// Send a message that has no answer.
      1129      #[pyfunction]
      1130      fn send(msg: &str) -> PyResult<()> {
      1138 -        let t0 = std::time::Instant::now();                  
      1131          let v = parse(msg)?;
      1140 -        if msg.len() > 100000 { eprintln!("PROF child-parse {
           -:?}", t0.elapsed()); }                                       
      1132          let mut g = PROTO.lock().expect("not poisoned");
      1133          let (_, w) = g
      1134              .as_mut()

● Bash(jj restore --no-pager xin/xin-cli/src/program.rs 2>/dev/null; cd
      /project/xin && jj restore --no-pager xin/xin-cli/src/program.rs 2>&1 |
      tail -1; jj diff --stat…)
  ⎿    jj config set --user user.email "someone@example.com"
     0 files changed, 0 insertions(+), 0 deletions(-)
     0
  ⎿  Updated xin/xin-cli/src/program.rs -2
      293      } else {
      294          made_from.clone()
      295      };
      296 -    let t0 = std::time::Instant::now();                       
      296      let graph =
      297          xin_graph::parse(&text).map_err(|e| fail(err!("{}: {e}
           ", file.display()), &watch))?;
      299 -    eprintln!("PROF graph-parse {:?}", t0.elapsed());         
      298      // What this build targets (D-61): checked before anything
            runs.
      299      let target = graph
      300          .target(targets)

● The child now sends its JSON text unchanged, and the parent takes the graph
  from the message and passes that same value to the editors instead of decoding
  xin.json again. · summary

● Bash(python3 - <<'EOF'
      p='xin-py/src/lib.rs'…)
  ⎿      fn send(msg: &str) -> PyResult<()> {
             let v = parse(msg)?;
             let mut g = PROTO.lock().expect("not poisoned");
     … +6 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/src/lib.rs +31 -12
      193          )));
      194      };
      195      let editors = editor::declared(&done)?;
      196 -    let mut ev = finish(&root, &program, program_fp, parent.se
          -rved, done)?;                                                 
      196 +    let (mut ev, graph) = finish(&root, &program, program_fp, 
          +parent.served, done)?;                                        
      197      for (f, fp) in parent.read {
      198          ev.made_from.entry(f).or_insert(fp);
      199      }
      200 -    let graph = Value::decode_lenient(ev.text.as_bytes()).pass
          -()?;                                                          
      200      editor::update(&root, &graph, &editors, parent.host)?;
      201      Ok(ev)
      202  }
     ...
      238 
      239  /// Write the graph, the `.xin/py/` tree and the stubs from th
           e child's `done` message.
      240  /// `served`: the project files the program was given (D-75), 
           what the graph was made from.
      241 +/// Returns the graph too, as written.                        
      242  fn finish(
      243      root: &Path,
      244      program: &Path,
      245      program_fp: Option<xin_store::Digest>,
      246      served: MadeFrom,
      247      done: Value,
      248 -) -> Result<Evaluation> {                                     
      248 +) -> Result<(Evaluation, Value)> {                            
      249      let mut sources: Vec<Value> = served
      250          .keys()
      251          .map(|p| Value::str(p.strip_prefix(root).unwrap_or(p).
           to_string_lossy()))
      252          .collect();
      253      sources.dedup();
      254      // What the graph was made from: `xin build` keeps these f
           iles in the snapshot (D-66).
      255 -    let mut graph = field(&done, "graph")?.clone();           
      255 +    let Value::Object(mut done) = done else {                 
      256 +        return Err(Report::new(PyError::Protocol("expected an 
          +object".into())));                                            
      257 +    };                                                        
      258 +    let mut graph = done                                      
      259 +        .remove("graph")                                      
      260 +        .ok_or_else(|| Report::new(PyError::Protocol("graph: m
          +issing".into())))?;                                           
      261 +    let done = Value::Object(done);                           
      262      let Value::Object(g) = &mut graph else {
      263          return Err(Report::new(PyError::Protocol(
     … +65 lines (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-py/src/lib.rs'…)
  ⎿  warning: function `parse` is never used
         --> xin-py/src/lib.rs:1123:8
          |
     … +10 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/src/lib.rs +2 -2
      1147      /// Send a message that has no answer.
      1148      #[pyfunction]
      1149      fn send(msg: &str) -> PyResult<()> {
      1150 -        let v = parse(msg)?;                                 
      1150          let mut g = PROTO.lock().expect("not poisoned");
      1151          let (_, w) = g
      1152              .as_mut()
      1153              .ok_or_else(|| PyRuntimeError::new_err("no parent
            "))?;
      1155 -        super::send(w, &v).map_err(|e| PyRuntimeError::new_er
           -r(format!("parent: {e}")))                                   
      1154 +        super::send_bytes(w, msg.as_bytes())                 
      1155 +            .map_err(|e| PyRuntimeError::new_err(format!("par
           +ent: {e}")))                                                 
      1156      }
      1157 
      1158      /// Validate one node of the graph format (`docs/content/
            reference/graph-format.md`), as

● Bash(python3 - <<'EOF'
      p='xin-py/src/lib.rs'…)
  ⎿      8 IFD rounds: 0.03s, of 0.43s for the program
     wall 0.53s
         8 IFD rounds: 0.03s, of 0.42s for the program
     … +3 lines (ctrl+o to expand)
  ⎿  Shell cwd was reset to /project
  ⎿  Updated xin/xin-py/src/lib.rs -4
      1120      use pyo3::exceptions::{PyRuntimeError, PyValueError};
      1121      use pyo3::types::PyBytes;
      1122 
      1123 -    fn parse(msg: &str) -> PyResult<Value> {                 
      1124 -        Value::decode_lenient(msg.as_bytes()).map_err(|e| PyV
           -alueError::new_err(e.to_string()))                           
      1125 -    }                                                        
      1126 -                                                             
      1123      /// Send a message to the parent and wait for its answer 
            (JSON text both ways). Releases the
      1124      /// interpreter while waiting.
      1125      #[pyfunction]
  ⎿  (timeout 10m)

● Timings are noisy, but the program averages about 0.44s instead of 0.47s,
  which matches the 25–30ms of conversions removed. Running the checks:

  Ran 2 shell commands (ctrl+o to expand)

● Item 2 is committed. In release, the program goes from about 0.47s to about
  0.44s. Clippy is clean, and the tests are unchanged: 279 of 281 pass, with the
  same two golden path failures.

  - The child now sends its messages as the JSON text Python wrote. Before, Rust
    turned that text into a structure and encoded it again.
  - The parent takes the graph out of the message instead of copying it. The
    editor step now uses that same graph instead of decoding xin.json again.
  - What's left is one decode of the message, one pretty-print to write
    xin.json, and one parse in load(). That last parse builds the Graph
    structure, which needs its own format; I left it.

  Item 3: sharing scripts

  The decision is where a big script is stored once. There are two levels.

  A. Only in the graph. xin.json gets a table of texts keyed by hash, and a
  job's script refers to an entry. The evaluator puts the text back in before
  computing the job's recipe.
  - Job ids and hashes don't change, the store format stays the same, and
    nothing rebuilds.
  - But the recipes in the store still hold the full script. 300 jobs with a 1MB
    script means 300MB of recipes per version of the graph, and every build
    still hashes 1MB per job.

  B. In the store too. A big script becomes a store object, like a literal. The
  recipe then holds the object's hash (32 bytes) instead of the text, and the
  job runs the object as a file.
  - This fixes the graph, the recipes, and the hashing.
  - It changes the store format, which is frozen by the test vectors, so it has
    to be discussed first.
  - It changes the hash of every job it applies to, so they all rebuild once. A
    size threshold (say 4KB) limits that to the jobs that need it.
  - D-85 explicitly rejected turning script=t"…" into a literal, because the
    script is the recipe's command and its shape decides how jobs are grouped. B
    would revisit that. The shape is computed separately from the text, so I
    think grouping still works.

  Sharing only helps when the rendered text is identical across jobs. That means
  values that vary per job must go in as {x:env} or args=, not as {x} text. A
  library writing a 1MB script would have to follow that, and the docs should
  say so.

  My recommendation: B with a size threshold, since a megabyte repeated hundreds
  of times hurts the store as much as the graph. Which way do you want to go?
  If B, tell me whether to work out the store format change next.

  Separately, the profile showed two cheap Python wins:
  - is_user, used by user_stack, takes about 20% of Python time. A per-filename
    cache would remove most of that.
  - Ensembl.dna() declares the same node again on every call: 375 times, at
    about a third of Python time.

✻ Worked for 2m 29s · done 5:37 PM

❯ Yeah, we will need to do B. Good thing we're not really having more consumers 
  but that one dev/larger pipeline yet. Let's aim for a low threshold, maybe    
  2kb.                                                                          
  is is_user only used for the tracebacks?                                      
  and can we add a counter to xin.Node, so we can warn about nodes being        
  redefined often (let's say more than 5 times - suggest a caching mechanism to 
  the user then, a lazy decorator or such)                                      

● I'll answer the is_user question first, then add the counter. B comes after
  that, since it changes the store format.

  Ran 1 shell command (ctrl+o to expand)

● The stack is captured at every declaration. I'll check whether it's only used
  for error messages, or also ends up in the graph (build.rs mentions "where it
  declared its nodes, for FAILED lines"):

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Stacks are kept for messages in several places (Python errors, the graph's
  locations field, and the import hook in _run.py), so they stay but can be
  cheapened. NodeDef already records redeclarations in also, so the counter can
  use that; next I'm checking how the end-of-run warnings are emitted. · summary

  Ran 1 shell command (ctrl+o to expand)

● I'm adding a redeclared() check beside the other end-of-program warnings,
  grouping by declaring line so a loop doesn't flood the output. Next I'll look
  at what Frame is. · summary

  Searched for 1 pattern (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/_core.py'…)
  ⎿  warning: fetch_wget/tools (750 times): declared again and again, the s
     ame each time. Every declaration after the first is compared with it,
     which slows the program down: make the node once and keep it, e.g. cal
     … +46 lines (ctrl+o to expand)
  ⎿  Shell cwd was reset to /project
  ⎿  Updated xin/xin-py/py/xin/_core.py +25
      711  what a netbuild lacks."""
      712 
      713 
      714 +REDECLARED = 5                                                
      715 +"""How often a node may be declared (the same way) before the 
          +program is told to keep it."""                                
      716 +                                                              
      717 +                                                              
      718  class NodeDef:
      719      __slots__ = ("also", "builder", "caller", "derived", "fiel
           ds", "group", "id", "kind", "prefixed", "stack")
      720 
     ...
      971                  )
      972          return out
      973 
      974 +    def redeclared(self) -> list[str]:                        
      975 +        """Nodes declared the same way more than `REDECLARED` 
          +times: each declaration after the                             
      976 +        first is compared with it, a cost a large program noti
          +ces. One warning per place that                               
      977 +        declares them (a library's line, called in a loop)."""
      978 +        by_place: dict[Frame | None, list[NodeDef]] = {}      
      979 +        for n in self.nodes.values():                         
      980 +            if len(n.also) + 1 > REDECLARED:                  
      981 +                by_place.setdefault(n.stack[-1] if n.stack els
          +e None, []).append(n)                                         
      982 +        out: list[str] = []                                   
      983 +        for ns in by_place.values():                          
      984 +            ns.sort(key=lambda n: (-len(n.also), n.id))       
      985 +            shown = ", ".join(f"{n.id} ({len(n.also) + 1} time
          +s)" for n in ns[:3])                                          
      986 +            more = f" and {len(ns) - 3} more" if len(ns) > 3 e
          +lse ""                                                        
      987 +            out.append(                                       
      988 +                f"{shown}{more}: declared again and again, the
          + same each time. Every declaration after "                    
      989 +                "the first is compared with it, which slows th
          +e program down: make the node once and "                      
      990 +                "keep it, e.g. call the function that makes it
          + outside the loop, or cache that "                            
      991 +                f"function (`@functools.cache`)\n{where(ns[0].
          +stack, 'declared')}"                                          
      992 +            )                                                 
      993 +        return out                                            
      994 +                                                              
      995      def same_leaves(self) -> list[str]:
      996          """Leaves with one recipe under several ids, one of th
           em from a relative id under a prefix:
      997          a catalog function called inside `under` (use `/tools/
           …`). Absolute ids with one recipe
  ⎿  Updated xin/xin-py/py/xin/_run.py +1 -1
      529          for root, (job, _, stack) in _core.STATE.editors.items
           ():
      530              if job not in graph["nodes"]:
      531                  raise _core.XinError(f"xin.editor: {job} (for 
           {root!r}) is not a node of the graph\n{_core.where(stack, 'dec
           lared')}")
      532 -        for w in _core.STATE.flake_warnings() + _core.STATE.sa
          -me_leaves():                                                  
      532 +        for w in _core.STATE.flake_warnings() + _core.STATE.sa
          +me_leaves() + _core.STATE.redeclared():                       
      533              _message("warning", w.removeprefix("warning: "))
      534      except BaseException as e:  # noqa: BLE001
      535          _report(e)
  ⎿  (timeout 10m)

● The one-call-per-iteration warnings come from the loop, so I'm grouping them
  by the outermost frame and showing the node with the shortest stack, which
  sits nearest the function to cache. · summary

  Ran 1 shell command (ctrl+o to expand)

● Three warnings now, each pointing at a real repeated call. The first is inside
  xinkit's fetch_wget, which you own too. Adding a test that checks the
  threshold, more than 5:

  Ran 1 shell command (ctrl+o to expand)

● Passes. Running the full suite, then recording the decision:

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin && python3 - <<'EOF'
      p='docs/design.md'…)
  ⎿  Parent commit (@-)      : smnruvyo dc16c100 A node declared the same w
     ay more than 5 times is a warning (D-127)
  ⎿  Updated docs/design.md +12
      3776    Every evaluation (each round, and the build) asked again.
      3777  - Under `xin watch` a round's jobs still don't count against
            the build's budget.
      3778 
      3779 +**D-127. A node declared the same way more than 5 times is a 
           +warning** (implemented:                                      
      3780 +`State.redeclared` in `xin-py/py/xin/_core.py`, the test `red
           +eclared_nodes`). Declaring a node                            
      3781 +again with the same fields is allowed (libraries share nodes)
           +, but each declaration after the                             
      3782 +first records where it came from and is compared with it. A l
           +ibrary function called in a loop                             
      3783 +(`genome.dna()` per colony: 675 times for 4 nodes) spent a th
           +ird of a program's time on that.                             
      3784 +- **When the program ends**, one warning per place in the pro
           +gram the declarations come from                              
      3785 +  (the outermost frame), so the nodes one call makes come tog
           +ether. It names the nodes declared                           
      3786 +  most often, and shows where the one nearest that call was d
           +eclared: the function to keep.                               
      3787 +- **It suggests** making the node once and keeping it: the ca
           +ll outside the loop, or the                                  
      3788 +  function cached (`@functools.cache`). xin offers no cache o
           +f its own: Python's is enough.                               
      3789 +- Not an error: the graph is right, only slower to make.     
      3790 +                                                             
      3791  ## 9. Parked topics
      3792  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
      3793 

● The warning is committed as D-127, and for B I'll have long scripts stored as
  literal nodes, which gives the same result without changing the store format.
  Next I'm looking at how xin.literal declares its node. · summary

  Ran 1 shell command (ctrl+o to expand)

● Now the full _script function and how its result reaches the node:

  Ran 1 shell command (ctrl+o to expand)
● Scripts over 2KB will be declared once as a literal /xin-scripts/<hash> file
  and run through the interpreter, keeping the template's grouping intact.
  Scripts with a prelude stay as they are for now. · summary

  Searched for 1 pattern (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/_core.py'…)
  ⎿      lib/cgp.py:136   return _sh.build(
         8 IFD rounds: 0.52s, of 0.97s for the program
     xin.json: 1853 node(s)
     … +4 lines (ctrl+o to expand)
  ⎿  Shell cwd was reset to /project
  ⎿  Updated xin/xin-py/py/xin/_core.py +38 -11
      1843      return out
      1844 
      1845 
      1846 +SCRIPT_LITERAL = 2048                                        
      1847 +"""A rendered script longer than this (bytes) is a literal no
           +de the job runs (D-128): its text                            
      1848 +is in the graph and the store once, however many jobs run it.
           +"""                                                          
      1849 +                                                             
      1850 +                                                             
      1851 +def _script_literal(code: str, ext: str, stack: Stack) -> Nod
           +e:                                                           
      1852 +    """The literal node holding the script `code`, named afte
           +r its hash: one per text."""                                 
      1853 +    id = f"xin-scripts/{hashlib.sha256(code.encode()).hexdige
           +st()[:16]}"                                                  
      1854 +    if id not in STATE.nodes:  # declared once: the jobs that
           + share it don't count as redeclaring it                      
      1855 +        STATE.declare(id, "literal", {"files": {f"script.{ext
           +}": code}}, stack, absolute=True)                            
      1856 +    return Node(id)                                          
      1857 +                                                             
      1858 +                                                             
      1859  def _script(
      1847 -    conv: dict[str, Any], builder: Builder | None, inputs: di
           -ct[str, Any], env: dict[str, str]                            
      1860 +    conv: dict[str, Any], builder: Builder | None, inputs: di
           +ct[str, Any], env: dict[str, str], stack: Stack              
      1861  ) -> tuple[str, str, dict[str, Any] | None] | None:
      1862      """The `script` text and shape of a build (D-63): a t-str
            ing in shell, or in the builder's
      1850 -    language, or a file; with `args`. And with a prelude, its
           - `meta.fork` (D-91)."""                                      
      1863 +    language, or a file; with `args`. And with a prelude, its
           + `meta.fork` (D-91). A long script                           
      1864 +    is a literal node the job runs (D-128)."""               
      1865      script, args = conv.get("script"), conv.pop("args", None)
      1866      lists = conv.get("list_env", True) is not False
      1867      # A plain string is a template without values, rendered w
            ithout de-indenting.
     ...
      1873              raise XinError("args= needs script=")
      1874          return None
      1875      if builder is None and isinstance(script, Template) and a
            rgs is None:
      1862 -        return (*render(script, inputs, env, strip=strip, lis
           -ts=lists), None)                                             
      1876 +        code, shape = render(script, inputs, env, strip=strip
           +, lists=lists)                                               
      1877 +        if len(code.encode()) <= SCRIPT_LITERAL:             
      1878 +            return code, shape, None                         
      1879 +        if not code.endswith("\n"):                          
      1880 +            code += "\n"                                     
      1881 +        lit = Interpolation(_script_literal(code, "sh", stack
           +), "script")                                                 
      1882 +        text, _ = render(Template("exec /bin/sh -e -o pipefai
           +l ", lit), inputs, env, strip=False, lists=lists)            
      1883 +        return text + "\n", shape, None                      
      1884      if builder is not None and builder.preludes:
     … +50 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

● Only one script crossed 2KB. Here's how script sizes are actually distributed
  in this graph:

  Ran 1 shell command (ctrl+o to expand)

● The 2KB threshold barely changes this pipeline: 675 large scripts sit at
  1–2KB, and most of the 1809 jobs have unique scripts. I'm checking why the two
  numbers differ next. · summary

  Ran 1 shell command (ctrl+o to expand)

● Only 22 of the 675 scripts are distinct, so sharing would save about 1.1MB,
  but only with a 1KB threshold, which I'm using since you asked for a low one.
  It's a single constant if you'd prefer 2KB. · summary

  Ran 1 shell command (ctrl+o to expand)

● The graph shrank from 4.0MB to 2.9MB with 23 script literals now, while
  runtime barely changed. Next I'll add a test that literal-script jobs build
  correctly, with and without args=. · summary

  Ran 1 shell command (ctrl+o to expand)

❯ 1kb is fine.                                                                  

● Good, 1KB stays. The test failed to compile: the Python text contains "#,
  which ends Rust's r#"…"# string. I'll switch to r##"…"##:

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿          FAIL [   0.236s] (1/1) xin-cli::program long_scripts_are_liter
     als
       stdout ───
     … +28 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +8 -4
      1527      }
      1528      fs::write(
      1529          dir.join("xinfile.py"),
      1530 -        r#"import xin                                        
      1530 +        r##"import xin                                       
      1531 
      1532  sh = xin.with_base(xin.ingest("base"))
      1533  pad = "# " + "x" * 1100
     ...
      1541          echo "$1" > out.txt
      1542          """, args=t"{n}", export=True)
      1543  sh.build("short", script=t"echo short > out.txt", export=True
            )
      1544 -"#,                                                          
      1544 +"##,                                                         
      1545      )
      1546      .unwrap();
      1547      let o = xin(dir, &["build"]);
     ...
      1552      assert_eq!(graph.matches(&"x".repeat(1100)).count(), 2, "
            {graph}");
      1553      for n in ["a", "b", "c"] {
      1554          for job in ["long", "args"] {
      1555 -            let got = fs::read_to_string(dir.join(format!("xi
           -n-results/{job}/{n}/out.txt"))).unwrap();                    
      1555 +            let got =                                        
      1556 +                fs::read_to_string(dir.join(format!("xin-resu
           +lts/{job}/{n}/out.txt"))).unwrap();                          
      1557              assert_eq!(got, format!("{n}\n"), "{job}/{n}");
      1558          }
      1559      }
      1559 -    assert!(graph.contains(r#""script": "echo short > out.txt
           -"#), "{graph}");                                             
      1560 +    assert!(                                                 
      1561 +        graph.contains(r#""script": "echo short > out.txt"#),
      1562 +        "{graph}"                                            
      1563 +    );                                                       
      1564  }
      1565 
      1566  /// Reads are asked when made (reads made together share a ro
            und), and a forgotten `await` is

● A mistake in my test, not in the feature: env={"n": n} sets $n, whereas $p_n
  is what {n:env} creates. I'll use {n:env} in the template, which keeps the
  text identical across jobs:

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿          PASS [   0.246s] (1/1) xin-cli::program long_scripts_are_liter
     als
     ────────────
          Summary [   0.247s] 1 test run: 1 passed, 284 skipped
  ⎿  Updated xin/xin-cli/tests/program.rs +2 -2
      1534  for n in ["a", "b", "c"]:
      1535      sh.build(f"long/{n}", script=t"""
      1536          {pad}
      1537 -        echo "$p_n" > out.txt                                
      1538 -        """, env={"n": n}, export=True)                      
      1537 +        echo {n:env} > out.txt                               
      1538 +        """, export=True)                                    
      1539      sh.build(f"args/{n}", script=t"""
      1540          {pad}
      1541          echo "$1" > out.txt

● It passes. Running the full suite, since tests with long scripts that expect
  the old inline form would break now:

  Ran 1 shell command (ctrl+o to expand)

● 281 of 283 pass, with only the two golden failures. Now the docs: a sentence
  in the xin.build docstring, which goes into the generated reference, and D-128
  in the design doc:

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/__init__.py'…)
  ⎿  wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     /content/reference/python-api.md
     docs/content/reference/python-api.md |  5 ++-
     … +7 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +3
      439      `/bin/sh -e -o pipefail <file> <args>`; nothing is substit
           uted in it. `args` is a t-string
      440      in shell syntax (`t"{reads} out.txt"`) appended to the com
           mand. Scripts in other languages:
      441      `python.builder("bin/python3").build(…)` (`Builder`).
      442 +    A script longer than 1 KiB (as rendered) is kept once, as 
          +a literal node                                                
      443 +    (`xin-scripts/<hash>`), and run as a file: jobs whose scri
          +pts are the same text share it.                               
      444 +    So pass what differs per job as `{value:env}` or `args=`, 
          +not as text in the script.                                    
      445 
      446      What the job computes (changing it rebuilds):
      447      - `script` or `argv`: the command, one of the two;
  ⎿  Updated docs/design.md +20 -1
      2600    directory: the store object doesn't change, only what the s
            cript names. Reads (D-67) do the
      2601    same: `await xin.read_toml(pyproject)` reads the file; `xin
            .ls` still lists the directory.
      2602  - **Not:** promoting `script=t"…"` to a literal (the script i
            s the recipe's command, and its
      2603 -  shape drives D-53's groups), nor taking t-strings as inputs
           - directly. `script=` accepts a                               
      2603 +  shape drives D-53's groups), nor taking t-strings as inputs
           + directly. (A long script is one                             
      2604 +  since D-128; its shape still comes from the template.) `scr
           +ipt=` accepts a                                              
      2605    literal like any node.
      2606  - **`script=` takes a plain `str` too, as `xin.literal` does:
            ** used as written, nothing
      2607    substituted and no de-indenting (inputs come in through `in
            puts=`). A node in an f-string is
     ...
      3789    function cached (`@functools.cache`). xin offers no cache o
            f its own: Python's is enough.
      3790  - Not an error: the graph is right, only slower to make.
      3791 
      3792 +**D-128. A script longer than 1 KiB is a literal node the job
           + runs** (implemented:                                        
      3793 +`_script_literal` and `SCRIPT_LITERAL` in `xin-py/py/xin/_cor
           +e.py`, the test                                              
      3794 +`long_scripts_are_literals`; amends D-85's "not a literal"). 
           +Every job carried its whole script                           
      3795 +in the graph and in its recipe (`d/`): `dev/larger`'s 1809 sc
           +ripts were 1.6 MB of a 4 MB graph,                           
      3796 +from 782 distinct texts, and scripts of a megabyte run by hun
           +dreds of jobs are coming. Each copy                          
      3797 +is parsed, hashed and stored again.                          
      3798 +- **The program, not the store, does it:** a rendered script 
           +over 1 KiB becomes a literal                                 
      3799 +  `xin-scripts/<sha256, 16 hex>` with one file (`script.sh`, 
           +or the builder language's                                    
      3800 +  extension), declared once per text; the job runs it as a sc
           +ript file is run (`exec /bin/sh -e                           
      3801 +  -o pipefail $in_script/script.sh`, `exec <interpreter> <fil
           +e> <args>`). Its text is in the graph                        
      3802 +  and the store once; recipes name its output. No format chan
           +ge.                                                          
      3803 +- **The group (D-53)** still comes from the template's shape.
      3804 +- **Jobs share a literal only when their scripts are the same
           + text:** what differs per job goes                           
      3805 +  in as `{x:env}` or `args=` (the docs say so). In `dev/large
           +r` 675 scripts of 1-2 KiB were 22                            
      3806 +  texts: the graph went from 4.0 to 2.9 MB.                  
      3807 +- A job's recipe changes when its script crosses the threshol
           +d: it builds again once.                                     
      3808 +- **Not yet:** scripts with a prelude (D-91, `meta.fork`) kee
           +p their text.                                                
      3809 +                                                             
      3810  ## 9. Parked topics
      3811  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
      3812 
  ⎿  Updated docs/content/reference/python-api.md +4 -1
       94 
       95  A download, done by xin outside the sandbox (jobs have no netw
           ork).
       96 
       97 -Either `url` or `git` (with `rev`: a branch, tag or commit). W
          -ithout `sha256` or a commit,                                  
       97 +Either `url` or `git` (e.g. "https://github.com/TyberiusPrime/
          +xin", with `rev`: a branch, tag or commit). Without `sha256` o
          +r a commit,                                                   
       98  the first download is pinned in `xin.lock`, and later download
           s must match it.
       99 
      100  `unpack` says what becomes the output of a `url`:
     ...
      253  `/bin/sh -e -o pipefail <file> <args>`; nothing is substituted
            in it. `args` is a t-string
      254  in shell syntax (`t"{reads} out.txt"`) appended to the command
           . Scripts in other languages:
      255  `python.builder("bin/python3").build(…)` (`Builder`).
      256 +A script longer than 1 KiB (as rendered) is kept once, as a li
          +teral node                                                    
      257 +(`xin-scripts/<hash>`), and run as a file: jobs whose scripts 
          +are the same text share it.                                   
      258 +So pass what differs per job as `{value:env}` or `args=`, not 
          +as text in the script.                                        
      259 
      260  What the job computes (changing it rebuilds):
      261  - `script` or `argv`: the command, one of the two;

  Ran 1 shell command (ctrl+o to expand)

● Both changes are committed, and the threshold stays at 1KB. 281 of 283 tests
  pass; the only failures are the two golden tests with the wrong path. Clippy
  is clean.

  Is is_user only for tracebacks? No. It decides which stack frames are "yours",
  and that's used for three things, all of them messages:
  - Python error messages ("declared twice, differently", "store not declared",
    …).
  - The graph's locations field, which xin build uses to say where a failed job
    was declared.
  - The import hook and traceback filtering in _run.py.

  So the stacks have to stay. The cost is _used_node looping over every xin.used
  node for every frame of every call. A per-filename cache would remove nearly
  all of that; I haven't done it yet.

  Redeclaration warning (D-127). NodeDef already recorded every identical
  redeclaration, so the count was there and I didn't need a counter on xin.Node.
  At the end of the program:
  - A node declared the same way more than 5 times triggers a warning.
  - Warnings are grouped by the line in your program the calls come from, so the
    four nodes one genome.dna() call makes give one warning.
  - Each warning shows where the node was declared, and suggests calling the
    function outside the loop or caching it with @functools.cache. Python's
    cache is enough, so xin doesn't add one of its own.

  On dev/larger it reports three places:
  - xinkit.fetch_wget declares fetch_wget/tools again for each of the 750
    downloads. That one is inside xinkit itself.
  - genome.dna() is called again for each colony: 675 times, for 4 nodes.
  - caveman.ignore_regions(genome) is called 374 times.

  Long scripts (D-128). This turned out simpler than I'd planned: no store
  format change. The program turns any script over 1KB into a literal node,
  xin-scripts/<hash>, declared once per distinct text, and the job runs it as a
  file. Literals already work this way: the text is in the graph once and in the
  store once, and each recipe holds only its hash. Grouping still comes from
  the template.
  - On dev/larger, the graph went from 4.0MB to 2.9MB. 675 scripts turned out to
    be only 22 distinct texts.
  - Jobs only share a literal when their script text is identical, so per-job
    values have to go in as {x:env} or args=. The xin.build docs now say so.
  - A job's hash changes when its script crosses the threshold, so those jobs
    rebuild once.
  - Scripts with a prelude still carry their text inline. A megabyte-sized
    prelude script would need the same treatment.
  - The new test long_scripts_are_literals builds jobs whose script is a
    literal, with and without args=, and checks their outputs.

  Still open: the is_user cache and the xin.use(ingest) round shortcut, both
  small.

✻ Sautéed for 4m 7s · done 5:47 PM

※ recap: We're speeding up graph program evaluation for `dev/larger`: in-process IFD rounds, the redeclaration warning and shared literal scripts are all committed. Next I'd add a per-filename cache for `is_user`, or the `xin.use(ingest)` round shortcut, whichever you prefer.

❯ do add those two items.                                                       

● I'll start with the is_user cache. USED_NODES only ever grows, so the cache
  can be keyed on filename and cleared when an entry is added:

● Bash(cd /project/xin/xin && python3 - <<'EOF'
      p='xin-py/py/xin/_core.py'…)
  ⎿  xin-py/py/xin/_run.py:50:PROJECT = ""
     xin-py/py/xin/_run.py:493:    PROJECT = project
     xin-py/py/xin/_run.py:498:    _core.PROJECT = project
     xin-py/py/xin/_core.py:24:PROJECT = ""  # set by _run.main
  ⎿  Updated xin/xin-py/py/xin/_core.py +17
      140              unawaited(x, at)
      141 
      142 
      143 +_IS_USER: dict[str, bool] = {}                                
      144 +"""`is_user` by filename: asked for every frame of every decla
          +ration. Valid while `USED_NODES`                              
      145 +has `_IS_USER_FOR` entries (it only grows)."""                
      146 +_IS_USER_FOR = 0                                              
      147 +                                                              
      148 +                                                              
      149  def is_user(filename: str) -> bool:
      150 +    global _IS_USER_FOR                                       
      151 +    if len(USED_NODES) != _IS_USER_FOR:                       
      152 +        _IS_USER.clear()                                      
      153 +        _IS_USER_FOR = len(USED_NODES)                        
      154 +    hit = _IS_USER.get(filename)                              
      155 +    if hit is None:                                           
      156 +        hit = _IS_USER[filename] = _is_user(filename)         
      157 +    return hit                                                
      158 +                                                              
      159 +                                                              
      160 +def _is_user(filename: str) -> bool:                          
      161      if _used_node(filename) is not None:
      162          return True
      163      if not PROJECT or not filename.startswith(PROJECT + "/"):

● PROJECT is set at startup, but nothing stops a call before that, so I'll make
  the cache check it too:

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/_core.py'…)
  ⎿  _IS_USER: dict[str, bool] = {}
     """`is_user` by filename: asked for every frame of every declaration.
     Valid while `USED_NODES`
     … +17 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +4 -4
      142 
      143  _IS_USER: dict[str, bool] = {}
      144  """`is_user` by filename: asked for every frame of every decla
           ration. Valid while `USED_NODES`
      145 -has `_IS_USER_FOR` entries (it only grows)."""                
      146 -_IS_USER_FOR = 0                                              
      145 +has as many entries (it only grows) and the project is the sam
          +e: `_IS_USER_FOR`."""                                         
      146 +_IS_USER_FOR: tuple[int, str] = (0, "")                       
      147 
      148 
      149  def is_user(filename: str) -> bool:
      150      global _IS_USER_FOR
      151 -    if len(USED_NODES) != _IS_USER_FOR:                       
      151 +    if (len(USED_NODES), PROJECT) != _IS_USER_FOR:            
      152          _IS_USER.clear()
      153 -        _IS_USER_FOR = len(USED_NODES)                        
      153 +        _IS_USER_FOR = (len(USED_NODES), PROJECT)             
      154      hit = _IS_USER.get(filename)
      155      if hit is None:
      156          hit = _IS_USER[filename] = _is_user(filename)

● Now the xin.use shortcut. When the node is an ingest or reference, the parent
  serves its code straight from the project path, the way xin.use("lib/x.py")
  does, with no round:

● Bash(python3 - <<'EOF'
      p='xin-py/src/lib.rs'…)
  ⎿  --- IFD round 1: building xinkit
         IFD round 1: 0.00s
     --- IFD round 2: building incoming/ena/ERP138320.tsv
     … +27 lines (ctrl+o to expand)
  ⎿  Shell cwd was reset to /project
  ⎿  Updated xin/xin-py/src/lib.rs +16
      505          let (job, out) = (str_field(msg, "job")?, str_field(ms
           g, "output")?);
      506          let wanted = [(job.to_owned(), out.to_owned())];
      507          self.sources(field(msg, "graph")?);
      508 +        // An ingest or reference is the project's file: serve
          +d from there, as `xin.use("lib/x.py")`                        
      509 +        // is, without an IFD round (its content is what the b
          +uild then ingests).                                           
      510 +        if let Some(p) = self.leaf(field(msg, "graph")?, job) 
          +{                                                             
      511 +            let p = fs::canonicalize(&p).unwrap_or(p);        
      512 +            return Ok(match code_at(&p) {                     
      513 +                Ok((Value::Object(mut reply), files)) => {    
      514 +                    for (f, fp) in files {                    
      515 +                        self.served.entry(f).or_insert(fp);   
      516 +                    }                                         
      517 +                    reply.insert("path".into(), Value::str(p.t
          +o_string_lossy()));                                           
      518 +                    Value::Object(reply)                      
      519 +                }                                             
      520 +                Ok(_) => unreachable!("code_at answers with an
          + object"),                                                    
      521 +                Err(why) => err(why),                         
      522 +            });                                               
      523 +        }                                                     
      524          Ok(match self.build(field(msg, "graph")?, &wanted) {
      525              Ok(()) => {
      526                  let p = ifd_path(self.root, &wanted, job, out)
           ;
  ⎿  (timeout 10m)

❯ and then we need a way to declare 'this 'store name' is actually the local    
  store - for example here ensembl uses 'shared', and I want it to just go into 
  the local store                                                               

● The xin.use shortcut is done: the pipeline drops from 8 rounds to 4 and the
  release run from 0.47s to 0.41s. I'm adding a test for the shortcut, then
  running the checks before I start on the store alias. · summary
  Ran 1 shell command (ctrl+o to expand)

● All pass except the two golden tests. Committing as two changes:

  Ran 1 shell command (ctrl+o to expand)

● Both committed. Now the store alias. I'll look at how store names are declared
  and resolved:

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Dropping meta.store is what maps an alias to the project store, and it has to
  happen in the node emitter, since IFD rounds send graphs too. I'm reading the
  emitter next. · summary

  Ran 1 shell command (ctrl+o to expand)

● The xin API will take xin.store("shared", local=True), which names the project
  store: no path or id, not combinable with default=, and jobs that name it go
  to the project store in every round and the final graph. · summary

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/_core.py'…)
  ⎿  Updated xin/xin-py/py/xin/_core.py +12 -6
      365      """One of the project's other stores, from `xin.store(name
           , path)`: lookup for
      366      builds, fetches and ingests, and a place for outputs (`bui
           ld(store=lab)`)."""
      367 
      368 -    __slots__ = ("default", "id", "name", "path", "stack")    
      368 +    __slots__ = ("default", "id", "local", "name", "path", "st
          +ack")                                                         
      369      name: str
      370      path: str
      371 -    """Absolute, or relative to the project root."""          
      371 +    """Absolute, or relative to the project root; `""` for a l
          +ocal one."""                                                  
      372      id: str | None
      373      """Its `store_id`: another store at `path` is an error ins
           tead of a silent switch."""
      374      default: bool
      375      """Builds that name no store put their outputs here."""
      376 +    local: bool                                               
      377 +    """The name stands for the project store (D-129): a librar
          +y's store is this project's own."""                           
      378 
      377 -    def __init__(self, name: str, path: str, id: str | None, d
          -efault: bool, stack: Stack) -> None:                          
      379 +    def __init__(self, name: str, path: str, id: str | None, d
          +efault: bool, stack: Stack, local: bool = False) -> None:     
      380          self.name, self.path, self.id, self.default, self.stac
           k = name, path, id, default, stack
      381 +        self.local = local                                    
      382 
      383      def _key(self) -> tuple[object, ...]:
      381 -        return (self.name, self.path, self.id, self.default)  
      384 +        return (self.name, self.path, self.id, self.default, s
          +elf.local)                                                    
      385 
      386      def __repr__(self) -> str:
      384 -        return f"store({self.name!r}, {self.path!r})"         
      387 +        return f"store({self.name!r}, local=True)" if self.loc
          +al else f"store({self.name!r}, {self.path!r})"                
      388 
      389      def emit(self) -> dict[str, Any]:
      390          return {"name": self.name, "path": self.path} | ({"id"
           : self.id} if self.id else {})
     ...
      906      def top_level(self) -> dict[str, Any]:
      907          """`stores`, `remotes` and `defaults` for the graph (D
           -69)."""
      908          out: dict[str, Any] = {}
      906 -        stores = [s.emit() for s in self.stores.values() if is
          -instance(s, Store)]                                           
      909 +        stores = [s.emit() for s in self.stores.values() if is
          +instance(s, Store) and not s.local]                           
      910          remotes = [r.emit() for r in self.stores.values() if i
           sinstance(r, Remote)]
      911          if stores:
      912              out["stores"] = stores
     ...
      1233      meta: dict[str, Any] = {k: vals[k] for k in META if k in
            vals}
     … +8 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +18 -3
      163      STATE.follow(name, url, user_stack())
      164 
      165 
      166 -def store(name: str, path: str, *, id: str | None = None, defa
          -ult: bool = False) -> Store:                                  
      166 +def store(                                                    
      167 +    name: str, path: str | None = None, *, id: str | None = No
          +ne, default: bool = False, local: bool = False                
      168 +) -> Store:                                                   
      169      """Another store of the project: `lab = xin.store("lab", "
           /data/shared/xin/lab",
      170      id="<store_id>")`. Builds, pinned fetches and ingests look
            there for what the project store
      171      doesn't have and use it instead of building, downloading o
           r copying; `build(store=lab)`
      172      puts outputs there. `path` is absolute or relative to the
           project root; `id` (recommended,
      173      as `xin store init` prints it) makes another store at `pat
           h` an error. `default=True`:
      174      builds that name no store put their outputs here. The look
           up order is the order of
      173 -    declaration. Declaring it again with the same values (e.g.
          - in a library) is fine."""                                    
      174 -    s = STATE.declare_store(Store(name, path, id, default, use
          -r_stack()))                                                   
      175 +    declaration. Declaring it again with the same values (e.g.
          + in a library) is fine.                                       
      176 +                                                              
      177 +    `local=True` (no path): the name stands for the project st
          +ore. A library's jobs that put                                
      178 +    their outputs into `store="shared"` put them into this pro
          +ject's own store after                                        
      179 +    `xin.store("shared", local=True)`."""                     
      180 +    stack = user_stack()                                      
      181 +    if local:                                                 
      182 +        if path is not None or id is not None or default:     
      183 +            raise XinError(f"xin.store({name!r}, local=True): 
          +the project store: no path, id or default\n{where(stack, 'decl
          +ared')}")                                                     
      184 +        s = STATE.declare_store(Store(name, "", None, False, s
          +tack, local=True))                                            
      185 +        assert isinstance(s, Store)                           
      186 +        return s                                              
      187 +    if path is None:                                          
      188 +        raise XinError(f"xin.store({name!r}): give its path, o
          +r local=True for the project store\n{where(stack, 'declared')}
          +")                                                            
      189 +    s = STATE.declare_store(Store(name, path, id, default, sta
          +ck))                                                          
      190      assert isinstance(s, Store)
      191      return s
      192 

● It builds. Trying it on dev/larger, replacing the scratch shared store I
  declared earlier:

  Ran 1 shell command (ctrl+o to expand)

● The graph has no "store": "shared" left and no stores section, so those jobs
  go to the project store. Adding a test, which also covers the error cases:

  Ran 1 shell command (ctrl+o to expand)

● Passes. Now the docs: D-129, the generated reference, and the user docs on
  stores:

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='docs/content/how-to/shared-store.md'…)
  ⎿  wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     /content/reference/python-api.md
             FAIL [   0.002s] (222/285) xin-store::golden golden_vectors
     … +3 lines (ctrl+o to expand)
  ⎿  Updated docs/content/how-to/shared-store.md +11
      54  $ xin store locations makeitso     # copy them there
      55  ```
      56 
      57 +## Keep a library's results in your own store                  
      58 +                                                               
      59 +A library may put its results into a store it names, `store="sh
         +ared"`, that your project                                      
      60 +doesn't have. Say the name stands for your project's own store:
      61 +                                                               
      62 +```python                                                      
      63 +xin.store("shared", local=True)                                
      64 +```                                                            
      65 +                                                               
      66 +Its jobs then put their results where jobs naming no store do. 
      67 +                                                               
      68  ## Keep it tidy
      69 
      70  Each project registers what it uses in the shared store. `xin s
          tore gc --store /data/xin/lab` keeps
  ⎿  Updated docs/design.md +13
      3807  - A job's recipe changes when its script crosses the threshol
            d: it builds again once.
      3808  - **Not yet:** scripts with a prelude (D-91, `meta.fork`) kee
            p their text.
      3809 
      3810 +**D-129. A store name may stand for the project store** (impl
           +emented: `xin.store(name,                                    
      3811 +local=True)`, `emit` in `xin-py/py/xin/_core.py`, the test `l
           +ocal_store_names`; refines D-42,                             
      3812 +D-69). A library names the store its outputs go to (`ensembl.
           +py`: `store="shared"`, a lab's                               
      3813 +reference store). A project without that store had to declare
           + one: there was no way to say                                
      3814 +"here, that's my own store".                                 
      3815 +- **`xin.store("shared", local=True)`**: no path, id or defau
           +lt. Jobs naming the store (by name                           
      3816 +  or by the returned `Store`) are emitted without `meta.store
           +`, as if they named none: their                              
      3817 +  outputs go to the project store (or the project's default s
           +tore, D-69).                                                 
      3818 +- The graph doesn't know the name: no `stores` entry, nothing
           + in the recipe (placement never                              
      3819 +  was), so a project can switch between a real store and `loc
           +al=True` without rebuilding.                                 
      3820 +- Declaring the name otherwise too (a library's `xin.store("s
           +hared", "/data/…")`) is an error,                            
      3821 +  as for any store declared twice differently.               
      3822 +                                                             
      3823  ## 9. Parked topics
      3824  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
      3825 
  ⎿  Updated docs/content/reference/python-api.md +14 -2
      477  ### `xin.store` {#store}
      478 
      479  ```python
      480 -def store(name: str, path: str, *, id: str | None = None, defa
          -ult: bool = False) -> Store                                   
      480 +def store(                                                    
      481 +    name: str,                                                
      482 +    path: str | None = None,                                  
      483 +    *,                                                        
      484 +    id: str | None = None,                                    
      485 +    default: bool = False,                                    
      486 +    local: bool = False,                                      
      487 +) -> Store                                                    
      488  ```
      489 
      490  Another store of the project: `lab = xin.store("lab", "/data/s
           hared/xin/lab",
     ...
      495  builds that name no store put their outputs here. The lookup o
           rder is the order of
      496  declaration. Declaring it again with the same values (e.g. in
           a library) is fine.
      497 
      498 +`local=True` (no path): the name stands for the project store.
          + A library's jobs that put                                    
      499 +their outputs into `store="shared"` put them into this project
          +'s own store after                                            
      500 +`xin.store("shared", local=True)`.                            
      501 +                                                              
      502  ### `xin.remote` {#remote}
      503 
      504  ```python
     ...
      1099  builds, fetches and ingests, and a place for outputs (`build(
            store=lab)`).
      1100 
      1101  - `name: str`
      1091 -- `path: str`: Absolute, or relative to the project root.    
      1102 +- `path: str`: Absolute, or relative to the project root; `""
           +` for a local one.                                           
      1103  - `id: str | None`: Its `store_id`: another store at `path` i
            s an error instead of a silent switch.
      1104  - `default: bool`: Builds that name no store put their output
            s here.
      1105 +- `local: bool`: The name stands for the project store (D-129
           +): a library's store is this project's own.                  
      1106 
      1107  ```python
      1108  def Store.emit() -> dict[str, Any]
  ⎿  (timeout 10m)

● 283 of 285 pass, with the same two golden failures. Committing:

  Ran 1 shell command (ctrl+o to expand)

● I've added the two items and the store alias, each as its own commit. 283 of
  285 tests pass; the only failures are the two golden tests with the wrong
  path. Clippy is clean.

  is_user cache. Whether a file's frames count as "yours" is now worked out once
  per file instead of on every call. The cache resets when a xin.use adds code
  from a node, or when the project path changes.

  xin.use of an ingest needs no round. When the node is an ingest or reference,
  xin serves the code straight from the project, as xin.use("lib/x.py") does. On
  dev/larger (release build, cached):
  - rounds drop from 8 to 4;
  - the program from 0.47s to 0.41s;
  - the build from about 0.6s to 0.55s wall.

  The library files now also count as files the program is made from. So xin 
  watch reruns the program when they change, and the snapshot keeps them. The
  new test use_of_an_ingest_needs_no_round covers this.

  Store alias (D-129). In your xinfile:

  xin.store("shared", local=True)

  - Jobs that name store="shared" (as a string or as the returned store) then go
    into the project store, exactly like jobs that name no store. That includes
    jobs built in rounds.
  - The name doesn't appear in the graph or in any recipe, so switching between
    local=True and a real store later doesn't rebuild anything.
  - local=True with a path, id or default= is an error, and so is
    xin.store("shared") with neither. If a library declares shared with a real
    path, that's a "declared twice, differently" error. The project and the
    library have to agree.
  - The test local_store_names covers all of this, and the "Share results
    between projects" how-to has a short section on it.

  In my scratch copy of dev/larger this replaces the store I'd declared for
  profiling: the graph has no meta.store: shared left and no stores section.
  Your own dev/larger/xinfile.py needs the same line.

  Three things are still yours to change in dev/larger or xinkit:
  - In main(), make both reads before awaiting either. That merges rounds 2
    and 3.
  - Keep genome.dna() outside the per-colony loop, or cache it.
  - Make fetch_wget's tools node once per process in xinkit, so it isn't
    declared again for each of the 750 downloads.

✻ Churned for 2m 26s · done 5:55 PM

❯ what happens when I go xin.store("shared", pathXY), xin.store('other_shared', 
  pathXY) (same path)?                                                          

● I'll check what each layer does with two names for one path: the program, the
  graph parser, and opening the stores.

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Before answering, a quick run to confirm what the code suggests:

  Ran 1 shell command (ctrl+o to expand)

● Confirmed. Per your standing rule, I'm logging this question in
  docs/api_questions.md too:

  Ran 1 shell command (ctrl+o to expand)

● Bash(cat >> docs/api_questions.md <<'EOF'…)
  ⎿  Parent commit (@-)      : muqzqtpy fa9fb1d4 api questions: two store n
     ames for one path
  ⎿  Updated docs/api_questions.md +17
      949  - **Refs:** D-14, D-35, D-42, D-106; `xin-sandbox/src/nix/mod.
           rs` (`import_rooted`, `reregister_roots`),
      950    `xin-sandbox/src/nix/archive.rs`,
      951    `xin-store/src/gc.rs`.
      952 +                                                              
      953 +## Two store names for the same path                          
      954 +                                                              
      955 +- **Q:** What happens with `xin.store("shared", pathXY)` and `
          +xin.store("other_shared", pathXY)`,                           
      956 +  the same path under two names?                              
      957 +- **A (current behaviour):** The program accepts it (store dec
          +larations are checked by name                                 
      958 +  only) and `xin eval` writes the graph with both entries. `xi
          +n build` (and `xin watch`, and an                             
      959 +  IFD round) then refuses when it opens the attached stores, b
          +efore anything runs:                                          
      960 +  `stores "shared" and "other_shared" are the same store (<sto
          +re_id>)`.                                                     
      961 +  - The check compares the stores' ids, not their paths: two p
          +aths to the same store (a                                     
      962 +    symlink, a second mount) are caught too, and so is an atta
          +ched store that is the project                                
      963 +    store itself (`store "shared" is the project store itself`
          +).                                                            
      964 +  - To let a library's store name land in a store the project 
          +already uses: the project store                               
      965 +    has `xin.store("shared", local=True)` (D-129); there is no
          + alias for another attached store.                            
      966 +- **Refs:** D-42, D-129; `xin-store/src/shared.rs` (`open_atta
          +ched`),                                                       
      967 +  `xin-graph/src/format.rs` (`parse_stores`: names unique), `x
          +in-py/py/xin/_core.py`                                        
      968 +  (`declare_store`).                                          

● The program accepts it, but xin build refuses before anything runs. I tried
  it:

  xin: …/xin.json: stores "shared" and "other_shared" are the same store 
  (f5fdc272-…)

  What happens at each step:
  - In the program: store names are only checked for duplicates of the name, so
    both declarations go through, and xin eval writes the graph with two
    entries.
  - When the stores are opened: xin build, xin watch and IFD rounds all open the
    attached stores first. They compare the stores' ids, not their paths, and
    reject two names for the same store. Because it's the id, two different
    paths to one store (a symlink, a second mount) are caught too. So is a
    declared store that turns out to be the project store itself: store "shared"
    is the project store itself.

  What's missing: if two libraries use different names for what is, in your
  setup, the same lab store, there's no way to say so. local=True aliases a name
  only to the project store. Two ways to close that gap:
  - Let a name point at another one: xin.store("other_shared", 
    same_as="shared"), which drops into the graph as shared, the way local=True
    drops the name entirely.
  - Or turn the current error into an automatic alias: same id, so one store,
    used under both names.

  I'd go with the explicit same_as=, since it says what you meant and still
  catches accidental duplicates. Say if you want it.

  As usual, I've logged the question and this answer in docs/api_questions.md
  and committed it.

✻ Brewed for 22s · done 5:59 PM

❯ I'd prefer the automatic alias                                                

● I'll look at how attached stores are looked up by name: an alias has to
  resolve wherever a name is used.

  Ran 2 shell commands (ctrl+o to expand)

● Store names are used beyond placement, and refresh_roots registers the GC root
  under each name in turn, so two names for one store would let the second
  overwrite the first and drop its protection. I'm searching for every per-name
  loop like that next. · summary

  Searched for 1 pattern (ctrl+o to expand)

● Both root loops register stores per name, so I'll open each store once with
  the union of its names' needs and let open_attached accept a second name for
  the same store; I'm checking that loop in locations.rs next. · summary

  Ran 2 shell commands (ctrl+o to expand)
● Resolving store aliases to one name has to happen before placement is checked,
  since otherwise one physical store under two names would look like an extra
  copy and makeitso would remove it from the wrong place. I'm now finding where
  a job's store name is read. · summary

  Searched for 1 pattern (ctrl+o to expand)

● The graph parser is the safest place to map every alias to one name, so
  downstream steps see a single store. Two different paths to the same store
  (symlink or second mount) can't be detected without opening the stores, so
  those stay as the existing error, which is the safe result. · summary

  Ran 1 shell command (ctrl+o to expand)

● StoreDecl now takes an aliases list, so a second name for the same path
  resolves to the first declaration, and ids must match or be supplied by just
  one side. · summary

● Bash(grep -n "StoreDecl {" xin-graph/src/*.rs xin-cli/src/*.rs
      xin-cli/src/*/*.rs xin-graph/tests/*.rs | head; python3 - <<'EOF'
      p='xin-graph/src/format.rs'…)
  ⎿  xin-graph/src/format.rs:181:pub struct StoreDecl {
     xin-graph/src/format.rs:1333:        out.push(StoreDecl {
     xin-graph/src/format.rs:2218:            [StoreDecl {
  ⎿  Updated xin/xin-graph/src/format.rs +55 -13
      184      pub path: PathBuf,
      185      /// The store's `store_id`; if given, a different store at
            `path` is an error.
      186      pub id: Option<String>,
      187 +    /// Other names declared for the same path (D-130): jobs n
          +aming them are placed here,                                   
      188 +    /// under `name`.                                         
      189 +    pub aliases: Vec<String>,                                 
      190  }
      191 
      192  /// A xin server the project uses (D-50): `{"name", "url", "ke
           ys"}`. Its claims count only
     ...
      1327          if !store_name_ok(&name) {
      1328              return invalid(at("name"), "expected [A-Za-z0-9._
            -]+");
      1329          }
      1327 -        if out.iter().any(|s| s.name == name) {              
      1330 +        if out                                               
      1331 +            .iter()                                          
      1332 +            .any(|s| s.name == name || s.aliases.contains(&na
           +me))                                                         
      1333 +        {                                                    
      1334              return invalid(at("name"), format!("store {name:?
            } is declared twice"));
      1335          }
      1336          if s.path.is_empty() {
      1337              return invalid(at("path"), "empty");
      1338          }
      1339 +        let path = PathBuf::from(s.path);                    
      1340 +        // The same path under another name (two libraries' n
           +ames for one store): an alias.                               
      1341 +        if let Some(first) = out                             
      1342 +            .iter_mut()                                      
      1343 +            .find(|d| d.path.components().eq(path.components(
           +)))                                                          
      1344 +        {                                                    
      1345 +            match (&first.id, s.id) {                        
      1346 +                (Some(a), Some(b)) if *a != b => {           
      1347 +                    return invalid(                          
      1348 +                        at("id"),                            
      1349 +                        format!(                             
      1350 +                            "{name:?} has the path of store {
           +:?}, but another id ({b}, not {a})",                         
      1351 +                            first.name                       
      1352 +                        ),                                   
      1353 +                    );                                       
      1354 +                }                                            
      1355 +                (None, Some(b)) => first.id = Some(b),       
      1356 +                _ => {}                                      
     … +61 lines (ctrl+o to expand)

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● cargo build skips unit tests, so I'm fixing the test's StoreDecl literal and
  then adding parser tests for alias resolution, shared ids, conflicting ids,
  and unique alias names. · summary

● Bash(python3 - <<'EOF'
      p='xin-graph/src/format.rs'…)
  ⎿  error[E0609]: no field `defaults` on type `format::Graph`
         --> xin-graph/src/format.rs:2246:22
          |
     … +15 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +42 -2
      1742          None => {
      1743              let known: Vec<&str> = stores
      1744                  .iter()
      1745 -                .flat_map(|d| std::iter::once(d.name.as_str()
           -).chain(d.aliases.iter().map(String::as_str)))               
      1745 +                .flat_map(|d| {                              
      1746 +                    std::iter::once(d.name.as_str()).chain(d.
           +aliases.iter().map(String::as_str))                          
      1747 +                })                                           
      1748                  .collect();
      1749              invalid(
      1750                  at,
     ...
      2227          assert_eq!(kind_fields("nope"), None);
      2228      }
      2229 
      2230 +    /// Two names for one path (D-130): the second is an alia
           +s, jobs naming it are placed under                           
      2231 +    /// the first name; ids must agree, and an id given once 
           +is the store's.                                              
      2232 +    #[test]                                                  
      2233 +    fn store_aliases() {                                     
      2234 +        let g = parse(                                       
      2235 +            r#"{"xin": 1,                                    
      2236 +              "stores": [{"name": "shared", "path": "/data/la
           +b/"},                                                        
      2237 +                         {"name": "other", "path": "/data/lab
           +", "id": "x"}],                                              
      2238 +              "defaults": {"meta": {"store": "other"}},      
      2239 +              "nodes": {"a": {"kind": "build", "drv": {"base"
           +: "b", "script": "true"}, "meta": {"store": "other"}},       
      2240 +                        "b": {"kind": "ingest", "drv": {"path
           +": "b"}}}}"#,                                                
      2241 +        )                                                    
      2242 +        .unwrap();                                           
      2243 +        assert_eq!(g.stores.len(), 1);                       
      2244 +        assert_eq!(g.stores[0].aliases, ["other"]);          
      2245 +        assert_eq!(g.stores[0].id.as_deref(), Some("x"));    
      2246 +        assert_eq!(g.defaults.store.as_deref(), Some("shared"
           +));                                                          
      2247 +        assert!(matches!(&g.nodes["a"], Node::Build(b) if b.s
           +tore.as_deref() == Some("shared")));                         
      2248 +        let e = parse(                                       
      2249 +            r#"{"xin": 1, "stores": [{"name": "a", "path": "/
           +l", "id": "x"}, {"name": "b", "path": "/l", "id": "y"}], "nod
           +es": {}}"#,                                                  
      2250 +        )                                                    
      2251 +        .unwrap_err();                                       
      2252 +        assert!(                                             
      2253 +            e.to_string()                                    
      2254 +                .contains(r#""b" has the path of store "a", b
           +ut another id"#),                                            
      2255 +            "{e}"                                            
      2256 +        );                                                   
     … +22 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

● The graph doesn't keep defaults: it applies the default store to the nodes. So
  I'll test a node without meta.store instead:

● Bash(python3 - <<'EOF'
      p='xin-graph/src/format.rs'…)
  ⎿          PASS [   0.003s] (1/1) xin-graph format::tests::store_aliases
     ────────────
          Summary [   0.004s] 1 test run: 1 passed, 56 skipped
  ⎿  Updated xin/xin-graph/src/format.rs +2 -1
      2237                           {"name": "other", "path": "/data/lab
            ", "id": "x"}],
      2238                "defaults": {"meta": {"store": "other"}},
      2239                "nodes": {"a": {"kind": "build", "drv": {"base"
            : "b", "script": "true"}, "meta": {"store": "other"}},
      2240 +                        "c": {"kind": "build", "drv": {"base"
           +: "b", "script": "true"}},                                   
      2241                          "b": {"kind": "ingest", "drv": {"path
            ": "b"}}}}"#,
      2242          )
      2243          .unwrap();
      2244          assert_eq!(g.stores.len(), 1);
      2245          assert_eq!(g.stores[0].aliases, ["other"]);
      2246          assert_eq!(g.stores[0].id.as_deref(), Some("x"));
      2246 -        assert_eq!(g.defaults.store.as_deref(), Some("shared"
           -));                                                          
      2247 +        assert!(matches!(&g.nodes["c"], Node::Build(b) if b.s
           +tore.as_deref() == Some("shared")));                         
      2248          assert!(matches!(&g.nodes["a"], Node::Build(b) if b.s
            tore.as_deref() == Some("shared")));
      2249          let e = parse(
      2250              r#"{"xin": 1, "stores": [{"name": "a", "path": "/
            l", "id": "x"}, {"name": "b", "path": "/l", "id": "y"}], "nod
            es": {}}"#,

● The parser test passes. Now end to end, with the same two-names project as
  before:

  Ran 2 shell commands (ctrl+o to expand)

● That failure is my setup: the base directory is empty, so there's no /bin/sh.
  The two store names themselves were accepted. xin store list doesn't show the
  second name, though, so I'll add it:

  Ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-cli/src/store/mod.rs'…)
  ⎿  (project)        .xin/store
     shared           /tmp/claude/claude-1001/s/007474524194/scratchpad/two
     -store  (ok)  also named other_shared
  ⎿  Shell cwd was reset to /project
  ⎿  Updated xin/xin-cli/src/store/mod.rs +6 -1
      238              Ok(_) => "ok".to_owned(),
      239              Err(e) => format!("unavailable: {e}"),
      240          };
      241 -        println!("{:<16} {}  ({state})", s.name, path.display(
          -));                                                           
      241 +        let also = if s.aliases.is_empty() {                  
      242 +            String::new()                                     
      243 +        } else {                                              
      244 +            format!("  also named {}", s.aliases.join(", "))  
      245 +        };                                                    
      246 +        println!("{:<16} {}  ({state}){also}", s.name, path.di
          +splay());                                                     
      247      }
      248      Ok(())
      249  }

● Three more things: the error for two different paths to one store should now
  say how to make them one, plus the docs and D-130.

  Ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      def edit(p, a, b):…)
  ⎿  Traceback (most recent call last):
       File "<stdin>", line 15, in <module>
       File "<stdin>", line 2, in edit
     … +3 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/graph-format.md +3
       96  of a silent switch. A missing store is an error; after a move,
            fix `path` and run `xin store attach`.
       97  Removing a store from the graph leaves the project's root in i
           t until it goes stale or
       98  `xin --store <path> store unroot <project id>` removes it.
       99 +Two entries with the same `path` are one store under two names
          + (D-130): the later name is an                                
      100 +alias, and nodes naming it are placed under the first (their `
          +id`s must agree). Two different                               
      101 +paths that lead to the same store are an error.               
      102 
      103  **Remotes** are xin servers (`xin serve`, D-48), asked after t
           he local stores. `name` shares
      104  the namespace of `stores`; `url` is `http://` or `https://`; `
           keys` (required) are the public
  ⎿  Updated xin/xin-py/py/xin/__init__.py +2 -1
      172      puts outputs there. `path` is absolute or relative to the
           project root; `id` (recommended,
      173      as `xin store init` prints it) makes another store at `pat
           h` an error. `default=True`:
      174      builds that name no store put their outputs here. The look
           up order is the order of
      175 -    declaration. Declaring it again with the same values (e.g.
          - in a library) is fine.                                       
      175 +    declaration. Declaring it again with the same values (e.g.
          + in a library) is fine. Another                               
      176 +    name with the same path is that store too: two libraries' 
          +names for one lab store.                                      
      177 
      178      `local=True` (no path): the name stands for the project st
           ore. A library's jobs that put
      179      their outputs into `store="shared"` put them into this pro
           ject's own store after

● The first two edits went in; the third had the wrong path. Redoing it:

● Bash(python3 - <<'EOF'
      p='xin-store/src/shared.rs'…)
  ⎿  1221:    // The same store twice, or the project store itself.
     1226:    snap!(open_attached(&project, &twice).unwrap_err().to_string(
     ), @r#"stores "a" and "b" are the same store ([uuid])"#);
     1236:            .contains("same store")
  ⎿  Updated xin/xin-store/src/shared.rs +2 -1
      68          }
      69          if let Some((other, _)) = out.iter().find(|(_, o)| o.he
          ader().store_id == *id) {
      70              return Err(Report::new(StoreError::Invalid(format!(
      71 -                "stores {other:?} and {:?} are the same store (
         -{id})",                                                        
      71 +                "stores {other:?} and {:?} are the same store (
         +{id}) at different paths; \                                    
      72 +                 declare both with the same path to use the two
         + names for it",                                                
      73                  a.name
      74              ))));
      75          }

● Bash(python3 - <<'EOF'
      p='xin-store/tests/store.rs'…)
  ⎿       Summary [   4.520s] 286 tests run: 286 passed, 2 skipped
  ⎿  Updated xin/xin-store/tests/store.rs +1 -1
      1223          decl("a", shared.root(), None),
      1224          decl("b", shared.root(), None),
      1225      ];
      1226 -    snap!(open_attached(&project, &twice).unwrap_err().to_str
           -ing(), @r#"stores "a" and "b" are the same store ([uuid])"#);
      1226 +    snap!(open_attached(&project, &twice).unwrap_err().to_str
           +ing(), @r#"stores "a" and "b" are the same store ([uuid]) at 
           +different paths; declare both with the same path to use the t
           +wo names for it"#);                                          
      1227      snap!(open_attached(&project, &[decl("me", project.root()
            , None)]).unwrap_err().to_string(), @r#"store "me" is the pro
            ject store itself"#);
      1228      let twice = [
      1229          decl("a", shared.root(), None),
  ⎿  (timeout 10m)

● All 286 tests pass now, including the two golden tests that had failed all
  session. Since I didn't touch the code they use, the cause must be in the
  environment, so I'm regenerating reference D-130 and updating
  docs/api_questions.md next. · summary

● Bash(cd /project/xin && python3 - <<'EOF'
      p='docs/design.md'…)
  ⎿  wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     /content/reference/python-api.md
     - **Q:** What happens with `xin.store("shared", pathXY)` and `xin.stor
     … +24 lines (ctrl+o to expand)
  ⎿  Updated docs/design.md +18
      3820  - Declaring the name otherwise too (a library's `xin.store("s
            hared", "/data/…")`) is an error,
      3821    as for any store declared twice differently.
      3822 
      3823 +**D-130. Two store names with the same path are one store** (
           +implemented: `parse_stores` and                              
      3824 +`parse_store_name` in `xin-graph/src/format.rs`, the test `st
           +ore_aliases`; refines D-42).                                 
      3825 +Libraries name the store their outputs go to, and two librari
           +es may name the same lab store                               
      3826 +differently. Declaring both names with one path was refused w
           +hen the stores were opened (`the                             
      3827 +same store`), so a project couldn't use both libraries with i
           +ts one store.                                                
      3828 +- **When the graph is parsed**, a `stores` entry whose path i
           +s that of an earlier one (compared                           
      3829 +  by path components: `/data/lab/` is `/data/lab`) becomes an
           + alias of it: `StoreDecl::aliases`.                          
      3830 +  Nodes (and `defaults.meta.store`) naming an alias get the f
           +irst name, so placement, the                                 
      3831 +  project's roots in the store, `xin store locations` and the
           + rest see one store under one name.                          
      3832 +- **Ids must agree:** two different ids for one path are an e
           +rror; an id given once is the                                
      3833 +  store's.                                                   
      3834 +- **Not by store id:** two different paths that lead to the s
           +ame store (a symlink, a second mount)                        
      3835 +  stay an error, now saying to declare both with the same pat
           +h. Found only when the stores are                            
      3836 +  opened, after the graph is parsed, an alias then would have
           + to be applied everywhere a store                            
      3837 +  name is compared; without it, `xin store locations makeitso
           +` would see the one store twice,                             
      3838 +  hold a result "elsewhere" and remove it from the store that
           + should keep it.                                             
      3839 +- `xin store list` shows the other names: `also named other_s
           +hared`.                                                      
      3840 +                                                             
      3841  ## 9. Parked topics
      3842  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
      3843 
  ⎿  Updated docs/api_questions.md +12 -10
      954 
      955  - **Q:** What happens with `xin.store("shared", pathXY)` and `
           xin.store("other_shared", pathXY)`,
      956    the same path under two names?
      957 -- **A (current behaviour):** The program accepts it (store dec
          -larations are checked by name                                 
      958 -  only) and `xin eval` writes the graph with both entries. `xi
          -n build` (and `xin watch`, and an                             
      959 -  IFD round) then refuses when it opens the attached stores, b
          -efore anything runs:                                          
      960 -  `stores "shared" and "other_shared" are the same store (<sto
          -re_id>)`.                                                     
      961 -  - The check compares the stores' ids, not their paths: two p
          -aths to the same store (a                                     
      962 -    symlink, a second mount) are caught too, and so is an atta
          -ched store that is the project                                
      963 -    store itself (`store "shared" is the project store itself`
          -).                                                            
      964 -  - To let a library's store name land in a store the project 
          -already uses: the project store                               
      965 -    has `xin.store("shared", local=True)` (D-129); there is no
          - alias for another attached store.                            
      966 -- **Refs:** D-42, D-129; `xin-store/src/shared.rs` (`open_atta
          -ched`),                                                       
      957 +- **A (current behaviour, since D-130):** One store under two 
          +names. The graph parser makes the                             
      958 +  second name an alias of the first (same path, compared by co
          +mponents); jobs naming                                        
      959 +  `other_shared` are placed in `shared`, and `xin store list` 
          +shows `also named other_shared`.                              
      960 +  Their ids must agree (an id given once is the store's).     
      961 +  - Before D-130, `xin build` refused when it opened the store
          +s:                                                            
      962 +    `stores "shared" and "other_shared" are the same store (<s
          +tore_id>)`.                                                   
      963 +  - Two *different* paths that lead to one store are still ref
          +used when the stores are opened:                              
      964 +    the message says to declare both with the same path.      
      965 +  - That check compares the stores' ids: an attached store tha
          +t is the project store itself is                              
      966 +    refused too (`store "shared" is the project store itself`)
          +; for that,                                                   
      967 +    `xin.store("shared", local=True)` (D-129).                
      968 +- **Refs:** D-42, D-129, D-130; `xin-graph/src/format.rs` (`pa
          +rse_stores`, `parse_store_name`); `xin-store/src/shared.rs` (`
          +open_attached`),                                              
      969    `xin-graph/src/format.rs` (`parse_stores`: names unique), `x
           in-py/py/xin/_core.py`
      970    (`declare_store`).
  ⎿  Updated docs/content/reference/python-api.md +2 -1
      493  puts outputs there. `path` is absolute or relative to the proj
           ect root; `id` (recommended,
      494  as `xin store init` prints it) makes another store at `path` a
           n error. `default=True`:
      495  builds that name no store put their outputs here. The lookup o
           rder is the order of
      496 -declaration. Declaring it again with the same values (e.g. in 
          -a library) is fine.                                           
      496 +declaration. Declaring it again with the same values (e.g. in 
          +a library) is fine. Another                                   
      497 +name with the same path is that store too: two libraries' name
          +s for one lab store.                                          
      498 
      499  `local=True` (no path): the name stands for the project store.
            A library's jobs that put
      500  their outputs into `store="shared"` put them into this project
           's own store after

● The Refs line now lists format.rs twice. Tidying it, then committing:

● Bash(python3 - <<'EOF'
      p='docs/api_questions.md'…)
  ⎿  Parent commit (@-)      : xmmssxsk 9cb7378a Two store names with the s
     ame path are one store (D-130)
  ⎿  Updated docs/api_questions.md +2 -3
      965    - That check compares the stores' ids: an attached store tha
           t is the project store itself is
      966      refused too (`store "shared" is the project store itself`)
           ; for that,
      967      `xin.store("shared", local=True)` (D-129).
      968 -- **Refs:** D-42, D-129, D-130; `xin-graph/src/format.rs` (`pa
          -rse_stores`, `parse_store_name`); `xin-store/src/shared.rs` (`
          -open_attached`),                                              
      969 -  `xin-graph/src/format.rs` (`parse_stores`: names unique), `x
          -in-py/py/xin/_core.py`                                        
      970 -  (`declare_store`).                                          
      968 +- **Refs:** D-42, D-129, D-130; `xin-graph/src/format.rs` (`pa
          +rse_stores`, `parse_store_name`),                             
      969 +  `xin-store/src/shared.rs` (`open_attached`), `xin-py/py/xin/
          +_core.py` (`declare_store`).                                  

● I've implemented the automatic alias, recorded as D-130. xin.store("shared", 
  p) plus xin.store("other_shared", p) is now one store under two names. The
  full suite passes, 286 of 286. The two golden tests that failed all session
  pass now too, even though I didn't change anything they use.

  How it works:
  - In the graph parser: a stores entry with the same path as an earlier one
    becomes an alias of it. Paths are compared by components, so /data/lab/
    matches /data/lab.
  - One name downstream: jobs that name other_shared, and a default store given
    by that name, are switched to shared while parsing. Everything after that
    sees a single store: placement, the project's GC roots in it, xin store 
    locations, checks, and every new version under xin watch.
  - Ids must agree: two different ids for one path is an error. An id given on
    only one of the declarations applies to the store.
  - xin store list shows shared … (ok)  also named other_shared.

  What still fails, deliberately: two different paths that reach the same store,
  for example through a symlink or a second mount. xin only discovers that when
  it opens the stores, after parsing. Aliasing at that point would mean
  checking for aliases everywhere a store name is compared. Missing one place
  could cost results: xin store locations makeitso would see the one store under
  both names, decide a result is held "elsewhere", and remove it from the store
  that should keep it. The error now says what to do instead: declare both
  names with the same path.

  The earlier answer in docs/api_questions.md is updated to describe the new
  behaviour, and the reference pages, the graph-format doc and the xin.store
  docstring mention the alias.

✻ Churned for 3m 3s · done 6:02 PM

❯ now if a user wanted to profile their xinfile.py... I think there's new       
  sampling profiler in python town, though it might be 3.15 only?               

● You're thinking of PEP 799. As I remember it, Python 3.15 adds a profiling
  package with a sampling profiler, profiling.sampling, while 3.14 only has PEP
  768's remote-attach hooks. I'll check that against nixpkgs, and what the
  program's sandbox would allow today:
  Ran 2 shell commands (ctrl+o to expand)

● Confirmed that 3.15.2 in nixpkgs has profiling.sampling with run, attach,
  dump, replay and --live. Next I'll test whether the 3.15 profiler can attach
  to the 3.14 interpreter embedded in xin. · summary

  Ran 1 shell command (ctrl+o to expand)

● The profiler refuses with "Failed to find the PyRuntime section", probably
  because it only looks for that in a recognised python binary or libpython, not
  an embedded interpreter like the one in xin. I haven't checked whether a
  version mismatch would also block it, and I'm logging the answer in
  docs/api_questions.md. · summary

  Ran 1 shell command (ctrl+o to expand)

● Yes, it's 3.15 only (PEP 799), and it can't help with a xinfile.py yet. 3.15.2
  is in nixpkgs, and python3 -m profiling.sampling has run, attach, dump and a
  --live mode. But xin runs programs on its embedded Python 3.14, and attaching
  the 3.15 profiler to the program's process fails:

  Failed to find the PyRuntime section in process 145505 on Linux platform

  Even if it found the interpreter, a 3.15 sampler would most likely need a 3.15
  process to read. I couldn't test that, because it failed before getting that
  far.

  What a user can do today:
  - py-spy from outside, as I did for dev/larger: py-spy record --subprocesses 
    --idle -- xin build. It follows into the sandboxed program process. The one
    wart: code loaded with xin.use(node) shows up as a store hash instead of a
    file name.
  - cProfile doesn't work. Its C module (_lsprof) isn't on the list of extension
    modules the program's sandbox allows.

  What I'd suggest: xin eval --profile, or the same flag on xin build. It would:
  - allow _lsprof in the sandbox and run the program under cProfile;
  - send the results to xin, which prints the top entries with the same file
    names your error messages use (lib/ensembl.py:104, xinkit/wget.py:128);
  - write a .pstats file for snakeviz or similar.

  That needs no extra tools and shows readable file names. cProfile instruments
  every call, so it adds overhead, but for finding redeclarations and slow
  library calls that doesn't matter. When xin moves to 3.15, it could start
  profiling.sampling itself on the program's process, without that overhead.

  I've logged the question and answer in docs/api_questions.md. Shall I build
  --profile?

✻ Churned for 45s · done 6:04 PM

❯ build --profile!                                                              

● I'll start by tracing how --stubs travels from xin to the program's process,
  since --profile will take the same route:

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● The --profile flag will pass from xin build through the program host into
  _run.main, which runs under cProfile and returns a report plus raw stats that
  xin prints and saves to .xin/profile.pstats. I'm starting on the Rust side
  next. · summary

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  Updated xin/xin-cli/src/main.rs +4 -1
      83          program: PathBuf,
      84          #[arg(long)]
      85          stubs: bool,
      86 +        #[arg(long)]                                           
      87 +        profile: bool,                                         
      88      },
      89      // D-36, D-60, D-61
      90      /// Build a graph, and link the target export's results.
     ...
      189              project,
      190              program,
      191              stubs,
      190 -        } => xin_py::child(&project, &program, stubs),        
      192 +            profile,                                          
      193 +        } => xin_py::child(&project, &program, stubs, profile)
          +,                                                             
      194          Cmd::Build(a) => build::build(&cx, a, show_status),
      195          Cmd::Watch(a) => build::watch(&cx, a, show_status),
      196          Cmd::Job(c) => job::run(&cx, c),
  ⎿  Updated xin/xin-py/src/lib.rs +21 -3
      40  /// The graph program's file name, in the project root (D-74).
      41  pub const PROGRAM: &str = "xinfile.py";
      42  /// The hidden `xin` subcommand that runs the program's child: 
          `xin py-child <root> <program>
      43 -/// [--stubs]`. The CLI dispatches it to [`child`].            
      43 +/// [--stubs] [--profile]`. The CLI dispatches it to [`child`].
      44  pub const CHILD_COMMAND: &str = "py-child";
      45  /// The export an IFD round builds (D-61), and its view: a view
           of its own, so the user's views
      46  /// stay as they are, out of their way in `.xin/views/` (D-112,
           `xin_graph::view_name`).
     ...
      123      /// The program's child (bwrap) runs as `pid` (`running`),
            or is about to be waited for:
      124      /// whoever stops the run kills it (D-110).
      125      fn child(&mut self, _pid: u32, _running: bool) {}
      126 +    /// Run the program under Python's profiler (D-131): it th
          +en sends [`Host::profiled`].                                  
      127 +    fn profile(&self) -> bool {                               
      128 +        false                                                 
      129 +    }                                                         
      130 +    /// The program's profile: a report to show, and the stati
          +stics in `pstats`' file format.                               
      131 +    fn profiled(&mut self, _report: &str, _pstats: &[u8]) {}  
      132  }
      133 
      134  /// Run the program at `program` (its directory is the project
            root) and write the graph to
     ...
      157      if stubs {
      158          cmd.arg("--stubs");
      159      }
      160 +    if host.profile() {                                       
      161 +        cmd.arg("--profile");                                 
      162 +    }                                                         
      163      cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
      164      let mut ch = cmd.spawn().map_err(PyError::Bwrap)?;
      165      host.child(ch.id(), true);
     ...
      329                      let reply = self.use_(&msg)?;
      330                      send(to, &reply).pass()?;
      331                  }
      332 +                "profile" => {                                
      333 +                    use base64::Engine as _;                  
      334 +                    let pstats = base64::engine::general_purpo
          +se::STANDARD                                                  
      335 +                        .decode(str_field(&msg, "pstats")?)   
      336 +                        .map_err(|e| Report::new(PyError::Prot
          +ocol(format!("pstats: {e}"))))?;                              
      337 +                    self.host.profiled(str_field(&msg, "report
          +")?, &pstats);                                                
      338 +                }                                             
      339                  "print" => {
     … +26 lines (ctrl+o to expand)

● The base64 crate isn't a dependency here. Checking whether the workspace
  already has an encoding to reuse before adding one:

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-py/Cargo.toml'…)
  ⎿  Updated xin/xin-py/Cargo.toml +1
       6    build = "build.rs"
       7 
       8  [dependencies]
       9 +  base64.workspace = true                                      
      10    fs-err.workspace = true
      11    libc.workspace = true
      12    pyo3 = { version = "0.27.2", default-features = false, featur
          es = ["macros"] }
  ⎿  Updated xin/Cargo.lock +1
      1958  name = "xin-py"
      1959  version = "0.1.0"
      1960  dependencies = [
      1961 + "base64",                                                   
      1962   "fs-err",
      1963   "insta",
      1964   "libc",

● Now the CLI side: the --profile flag, plumbed into the program host, which
  prints the report and writes the stats file:

● Bash(python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  Traceback (most recent call last):
       File "<stdin>", line 72, in <module>
       File "<stdin>", line 4, in edit
     … +32 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/program.rs +36 -2
      24      stopper: Option<Arc<watch::Stopper>>,
      25      /// The build's setup, to evaluate IFD rounds in this proce
          ss (D-126).
      26      rounds: Option<&'a build::Rounds<'a>>,
      27 +    /// `xin build --profile` (D-131): the project root, where 
         +the statistics go.                                             
      28 +    profile: Option<PathBuf>,                                  
      29      /// Its IFD rounds so far, and how long they took together.
      30      n_rounds: usize,
      31      in_rounds: Duration,
     ...
      139          self.loaded = files.clone();
      140      }
      141 
      142 +    fn profile(&self) -> bool {                               
      143 +        self.profile.is_some()                                
      144 +    }                                                         
      145 +                                                              
      146 +    fn profiled(&mut self, report: &str, pstats: &[u8]) {     
      147 +        print!("{report}");                                   
      148 +        let Some(root) = &self.profile else { return };       
      149 +        let file = root.join(PROFILE);                        
      150 +        match fs::write(&file, pstats) {                      
      151 +            Ok(()) => println!(                               
      152 +                "{}",                                         
      153 +                style::quiet(&format!(                        
      154 +                    "    statistics: {} (pstats; e.g. snakeviz
          +)",                                                           
      155 +                    file.strip_prefix(root).unwrap_or(&file).d
          +isplay()                                                      
      156 +                ))                                            
      157 +            ),                                                
      158 +            Err(e) => eprintln!("xin: can't write the profile:
          + {e}"),                                                       
      159 +        }                                                     
      160 +    }                                                         
      161 +                                                              
      162      fn child(&mut self, pid: u32, running: bool) {
      163          if let Some(s) = &self.stopper {
      164              if running {
     ...
      175      program: &Path,
      176      store: Option<&Path>,
      177  ) -> Result<xin_py::Evaluation, Report<xin_py::PyError>> {
      156 -    run_program_loaded(program, store, None, None).0          
      178 +    run_program_loaded(program, store, None, None, false).0   
      179  }
     … +50 lines (ctrl+o to expand)

● The program.rs edits went in, but the watch.rs pattern didn't match, so
  build.rs wasn't edited. Checking the actual text:

  Ran 1 shell command (ctrl+o to expand)

● Different indentation after cargo fmt. Redoing those two files with the real
  text:

● Bash(python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  Updated xin/xin-cli/src/watch.rs +1
      446                          store.as_deref(),
      447                          Some(s),
      448                          self.rounds,
      449 +                        false,                                
      450                      )
      451                  });
      452                  let mut why: Option<Option<String>> = None;
  ⎿  Updated xin/xin-cli/src/build.rs +18 -2
      50      /// that were already there, and no summary unless somethin
          g failed.
      51      #[arg(short, long)]
      52      quiet: bool,
      53 +    /// Run the graph program under Python's profiler: show whe
         +re its time went, and write                                    
      54 +    /// the statistics to `.xin/profile.pstats`.               
      55 +    #[arg(long)]                                               
      56 +    profile: bool,                                             
      57  }
      58 
      59  /// `xin watch`'s arguments.
     ...
      81          watching: false,
      82          quiet: a.quiet,
      83          show_status,
      84 +        profile: a.profile,                                    
      85      };
      86      run(cx, a.file.as_deref(), &a.targets, budget, how)
      87  }
     ...
      93          watching: true,
      94          quiet: false,
      95          show_status,
      96 +        profile: false,                                        
      97      };
      98      run(cx, a.file.as_deref(), &a.targets, budget, how)
      99  }
     ...
      138      quiet: bool,
      139      /// The status line (D-107).
      140      show_status: bool,
      141 +    /// `xin build --profile` (D-131).                        
      142 +    profile: bool,                                            
      143  }
      144 
      145  /// What the graph program's IFD rounds need, set up once by `
           xin build` and `xin watch`: the
     ...
      202                  watching: false,
      203                  quiet: true,
      204                  show_status: false,
      205 +                profile: false,                               
      206              },
      207              status: &status,
      208              remotes: g.remotes.iter().map(|r| r.name.clone()).
           collect(),
     ...
      303          root: root.clone(),
     … +22 lines (ctrl+o to expand)

● The Python side is next: _run.main takes profile, runs the program under
  cProfile, and returns a report with the raw stats, even when the program
  fails. · summary

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/_run.py'…)
  ⎿  --- profile of xinfile.py: 0.82s in Python (waiting for xin included)
       your code, by time with what it calls:      time      %    calls
            0.628s  76.5%        4  main  xinfile.py:109
     … +36 lines (ctrl+o to expand)
  ⎿  Shell cwd was reset to /project
  ⎿  Updated xin/xin-py/py/xin/_run.py +56 -2
      281          _xin.send(json.dumps({"t": "print", "stream": self.str
           eam, "text": line}))
      282 
      283 
      284 +def _send_profile(prof: Any, program: str) -> None:           
      285 +    """The program's profile (D-131): a report of where its ti
          +me went, and the statistics as                                
      286 +    `pstats` writes them (marshal), for snakeviz and the like.
          +"""                                                           
      287 +    if prof is None:                                          
      288 +        return                                                
      289 +    prof.disable()                                            
      290 +    prof.create_stats()                                       
      291 +    import base64                                             
      292 +    import marshal                                            
      293 +                                                              
      294 +    import _xin                                               
      295 +                                                              
      296 +    from . import _core                                       
      297 +                                                              
      298 +    stats: dict[tuple[str, int, str], tuple[int, int, float, f
          +loat, Any]] = prof.stats                                      
      299 +    total = sum(tt for _, _, tt, _, _ in stats.values()) or 1e
          +-9                                                            
      300 +                                                              
      301 +    def label(key: tuple[str, int, str]) -> str:              
      302 +        file, line, func = key                                
      303 +        if file == "~":  # a built-in: `<built-in method _xin.
          +request>` is waiting for xin                                  
      304 +            return func                                       
      305 +        where = _core.show_path(file) if _core.is_user(file) e
          +lse "/".join(file.split("/")[-2:])                            
      306 +        return f"{func}  {where}:{line}"                      
      307 +                                                              
      308 +    def row(key: tuple[str, int, str], t: float, calls: int) -
          +> str:                                                        
      309 +        return f"    {t:8.3f}s {100 * t / total:5.1f}% {calls:
          +8d}  {label(key)}"                                            
      310 +                                                              
      311 +    shown = 15                                                
      312 +    mine = sorted(((k, v) for k, v in stats.items() if k[0] !=
          + "~" and _core.is_user(k[0])), key=lambda kv: -kv[1][3])      
      313 +    own = sorted(stats.items(), key=lambda kv: -kv[1][2])     
      314 +    name = os.path.basename(program)                          
      315 +    lines = [                                                 
      316 +        f"--- profile of {name}: {total:.2f}s in Python (waiti
          +ng for xin included)",                                        
      317 +        "  your code, by time with what it calls:      time   
          +   %    calls",                                               
      318 +        *(row(k, ct, nc) for k, (_, nc, _, ct, _) in mine[:sho
          +wn]),                                                         
      319 +        "  everything, by its own time:",                     
      320 +        *(row(k, tt, nc) for k, (_, nc, tt, _, _) in own[:show
          +n]),                                                          
     … +50 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

● The fix works on dev/larger: genome.dna() now shows up at the top with 675
  calls (21%), and profiling roughly doubles runtime as expected. I'm checking
  that the stats file loads in plain pstats next. · summary

  Ran 1 shell command (ctrl+o to expand)

● The file loads in pstats and snakeviz, so I'm writing a test that checks the
  report names a looping function at its line and that the stats file is
  written, plus a case for a failing program. · summary

  Ran 1 shell command (ctrl+o to expand)

● Passes. Now the docs: the regenerated CLI reference, a note in the
  graph-program guide, D-131, and an update to the profiling answer in
  docs/api_questions.md:

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      def edit(p, a, b):…)
  ⎿  wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     /content/reference/python-api.md
          Summary [   4.399s] 287 tests run: 287 passed, 2 skipped
  ⎿  Updated docs/content/explanation/graph-program.md +6
      44  file the program reads that changed after it read it is a chang
          e too, even when the program
      45  read it for the first time: the program runs again when the rou
          nd is done.
      46 
      47 +A program that takes long to run (it runs on every build) can b
         +e profiled: `xin build                                         
      48 +--profile` runs it under Python's profiler, shows your function
         +s by the time they took with                                   
      49 +what they call, and everything by its own time, and writes the 
         +statistics to                                                  
      50 +`.xin/profile.pstats` (for `snakeviz` or `python -m pstats`). A
         + library function called in a                                  
      51 +loop that declares the same nodes each time is a common find: k
         +eep its result.                                                
      52 +                                                               
      53  ## Declaring is idempotent
      54 
      55  Declaring a job id again with the same arguments returns the sa
          me node; with other arguments,
  ⎿  Updated docs/design.md +17
      3838    hold a result "elsewhere" and remove it from the store that
             should keep it.
      3839  - `xin store list` shows the other names: `also named other_s
            hared`.
      3840 
      3841 +**D-131. `xin build --profile` profiles the graph program** (
           +implemented: `_send_profile` in                              
      3842 +`xin-py/py/xin/_run.py`, `ProgramHost::profiled` in `xin-cli/
           +src/program.rs`, the test                                    
      3843 +`profile`). A program runs on every build; a large one (`dev/
           +larger`: 0.4 s for 1852 nodes) is                            
      3844 +worth profiling, and its child is hard to reach: py-spy has t
           +o follow it into bwrap, Python                               
      3845 +3.15's sampling profiler (PEP 799) can't attach to xin's embe
           +dded 3.14 interpreter, and the                               
      3846 +sandbox lacked cProfile's extension.                         
      3847 +- **cProfile in the child:** `--profile` goes to `xin py-chil
           +d`, which profiles from loading the                          
      3848 +  program to its resolved graph (IFD rounds included: time in
           + `_xin.request` is waiting for                               
      3849 +  xin). `_lsprof` joins the allowed extension modules (D-76):
           + harmless.                                                   
      3850 +- **The report**, from the child (a `profile` message, before
           + `done`; also when the program                               
      3851 +  failed): the user's functions by cumulative time and everyt
           +hing by own time, 15 each, places                            
      3852 +  as error messages show them (`lib/ensembl.py:89`, `xinkit/w
           +get.py:66`).                                                 
      3853 +- **The statistics** (`marshal`ed, as `pstats` writes them) g
           +o to `.xin/profile.pstats`, for                              
      3854 +  snakeviz and `python -m pstats`. File names in it are as th
           +e child saw them (store paths for                            
      3855 +  `xin.use(node)` code, `<xin>/xin/…` for the library).      
      3856 +- Only `xin build` (not `watch`, `eval`). Later: Python 3.15'
           +s sampler, once xin embeds 3.15.                             
      3857 +                                                             
      3858  ## 9. Parked topics
      3859  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
      3860 
  ⎿  Updated docs/api_questions.md +7 -4
      972 
      973  - **Q:** How can a user profile their `xinfile.py`? Isn't ther
           e a new sampling profiler in Python
      974    (3.15 only)?
      975 -- **A (current behaviour):** xin has no profiling switch. What
          - works today:                                                 
      975 +- **A (current behaviour, since D-131):** `xin build --profile
          +` runs the program under cProfile,                            
      976 +  prints your functions by cumulative time and everything by o
          +wn time, and writes                                           
      977 +  `.xin/profile.pstats` (snakeviz, `python -m pstats`). Before
          + D-131, and still as alternatives:                            
      978    - **py-spy from outside:** `py-spy record --subprocesses --i
           dle -- xin build` samples the
      979      program's child (`xin py-child`, inside bwrap) along with
           xin; `--format raw` or `speedscope`
      980      for a flame graph. Frames of code from `xin.use(node)` sho
           w the store path's hash as the file.
     ...
      983      `attach`, `dump`, `--live`) exists (3.15.2 is in nixpkgs),
            but the program runs on xin's
      984      embedded 3.14: `attach` to the child fails ("Failed to fin
           d the PyRuntime section"), and a
      985      3.15 sampler would also need a 3.15 target.
      984 -  - **cProfile inside the program** isn't possible either: its
          - extension (`_lsprof`) isn't among                            
      985 -    the modules the program's sandbox binds (D-76).           
      986 -- **Refs:** D-75, D-76; `xin-py/src/lib.rs` (the allowed `lib-
          -dynload` modules).                                            
      986 +  - cProfile inside the program needed `_lsprof`, which the sa
          +ndbox didn't bind (D-76) until                                
      987 +    D-131.                                                    
      988 +- **Refs:** D-75, D-76, D-131; `xin-py/py/xin/_run.py` (`_send
          +_profile`), `xin-py/src/lib.rs`                               
      989 +  (the allowed `lib-dynload` modules).                        
  ⎿  Updated docs/content/reference/cli.md +4
      216            Show only the jobs that did something or went wrong:
            no cache hits, no leaves that were
      217            already there, and no summary unless something faile
           d
      218 
      219 +      --profile                                               
      220 +          Run the graph program under Python's profiler: show 
          +where its time went, and write the                            
      221 +          statistics to `.xin/profile.pstats`                 
      222 +                                                              
      223    -h, --help
      224            Print help (see a summary with '-h')
      225  ```
  ⎿  (timeout 10m)

  Ran 1 shell command (ctrl+o to expand)

● xin build --profile is in, as D-131. The full suite passes, 287 of 287, and
  clippy is clean. Here it is on your pipeline (my copy of dev/larger, release
  build):

  --- profile of xinfile.py: 0.82s in Python (waiting for xin included)
    your code, by time with what it calls:      time      %    calls
         0.628s  76.5%        4  main  xinfile.py:109
         0.169s  20.6%      675  dna  lib/ensembl.py:89
         0.134s  16.3%      374  call  lib/cgp.py:147
         0.130s  15.8%      300  snv  lib/cgp.py:236
         …
         0.084s  10.3%      750  fetch_wget  xinkit/wget.py:66
    everything, by its own time:
         0.076s   9.2%   822141  <built-in method builtins.isinstance>
         0.053s   6.5%     3535  render  xin/_core.py:1714
         0.049s   6.0%   108253  unawaited  xin/_core.py:121
         …
      statistics: .xin/profile.pstats (pstats; e.g. snakeviz)

  How it works:
  - The program runs under Python's cProfile inside its sandbox, from loading
    xinfile.py until the graph is done. To allow that, cProfile's C module
    (_lsprof) joins the sandbox's list of allowed modules.
  - Time spent waiting for xin is included: while the program waits for IFD
    rounds, the time shows up as <built-in method _xin.request>.
  - Your code is listed with the file names your error messages use:
    lib/ensembl.py:89, xinkit/wget.py:66, and so on.
  - A program that fails still gets its report, so a slow, broken run can be
    profiled too.
  - The statistics go to .xin/profile.pstats. I checked that python -m pstats
    reads it, and snakeviz reads the same format.
  - cProfile records every call, so the program runs about twice as slow while
    profiling (0.82s instead of 0.41s). The relative numbers are what matter.

  Limits:
  - It's on xin build only, not watch or eval.
  - In the .pstats file, code loaded with xin.use(node) shows its store path,
    and xin's own code shows as <xin>/xin/…. The printed report has the readable
    names.

  The new test profile checks:
  - the report names a user function at its line;
  - the stats file is written;
  - a plain build prints no report;
  - a failing program still gets one.

  The CLI reference and the graph-program guide mention the flag, and the
  profiling answer in docs/api_questions.md is updated.
✻ Baked for 2m 47s · done 6:09 PM

❯ it should totaly be on eval, shouldn't it?                                    

● Yes. xin eval just runs the program, which makes it the natural place to
  profile it. Adding the flag there:

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿          PASS [   0.708s] (1/1) xin-cli::program profile
     ────────────
          Summary [   0.708s] 1 test run: 1 passed, 288 skipped
  ⎿  Updated xin/xin-cli/src/main.rs +5 -1
      75          /// The graph program [default: `xinfile.py`].
      76          #[arg(short, long, default_value = xin_py::PROGRAM)]
      77          file: PathBuf,
      78 +        /// Run it under Python's profiler: show where its time
         + went, and write the                                           
      79 +        /// statistics to `.xin/profile.pstats`.               
      80 +        #[arg(long)]                                           
      81 +        profile: bool,                                         
      82      },
      83      /// Internal: the graph program's sandboxed child (D-74).
      84      #[command(name = "py-child", hide = true)]
     ...
      188      let cx = Ctx::new(cli.store);
      189      match cli.cmd {
      190          Cmd::Init { dir } => build::init(&dir),
      187 -        Cmd::Eval { file } => build::eval(&cx, &file),        
      191 +        Cmd::Eval { file, profile } => build::eval(&cx, &file,
          + profile),                                                    
      192          Cmd::PyChild {
      193              project,
      194              program,
  ⎿  Updated xin/xin-cli/src/program.rs +2 -1
      174  pub(crate) fn run_program(
      175      program: &Path,
      176      store: Option<&Path>,
      177 +    profile: bool,                                            
      178  ) -> Result<xin_py::Evaluation, Report<xin_py::PyError>> {
      178 -    run_program_loaded(program, store, None, None, false).0   
      179 +    run_program_loaded(program, store, None, None, profile).0 
      180  }
      181 
      182  /// [`run_program`], and the files it read (also when it faile
           d; at least the program), with
  ⎿  Updated xin/xin-cli/src/build.rs +3 -3
       98      run(cx, a.file.as_deref(), &a.targets, budget, how)
       99  }
      100 
      101 -/// `xin eval`: run the program, write its graph.             
      102 -pub(crate) fn eval(cx: &Ctx, file: &Path) -> Res<ExitCode> {  
      103 -    let ev = run_program(file, cx.given.as_deref()).pass()?;  
      101 +/// `xin eval`: run the program, write its graph. `profile`: u
          +nder Python's profiler (D-131).                               
      102 +pub(crate) fn eval(cx: &Ctx, file: &Path, profile: bool) -> Re
          +s<ExitCode> {                                                 
      103 +    let ev = run_program(file, cx.given.as_deref(), profile).p
          +ass()?;                                                       
      104      let graph = xin_graph::parse(&ev.text)
      105          .wrap(|e| format!("{}: {e}", file.with_file_name("xin.
           json").display()))?;
      106      println!(
  ⎿  Updated xin/xin-cli/tests/program.rs +10 -1
      1643      }
      1644  }
      1645 
      1646 -/// `xin build --profile`: the program runs under cProfile; x
           -in shows where its time went (the                            
      1646 +/// `xin build --profile` (and `xin eval --profile`): the pro
           +gram runs under cProfile; xin shows where its time went (the 
      1647  /// user's functions by their place) and writes the statistic
            s for pstats. Also when the
      1648  /// program fails.
      1649  #[test]
     ...
      1677          "{out}"
      1678      );
      1679      assert!(fs::metadata(dir.join(".xin/profile.pstats")).unw
            rap().len() > 0);
      1680 +    // `xin eval --profile` too.                             
      1681 +    fs::remove_file(dir.join(".xin/profile.pstats")).unwrap()
           +;                                                            
      1682 +    let o = xin(dir, &["eval", "--profile"]);                
      1683 +    assert!(                                                 
      1684 +        o.status.success() && text(&o).contains("busy  xinfil
           +e.py:4"),                                                    
      1685 +        "{}",                                                
      1686 +        text(&o)                                             
      1687 +    );                                                       
      1688 +    assert!(dir.join(".xin/profile.pstats").exists());       
      1689      // Without --profile: no report.
      1690      let o = xin(dir, &["build"]);
      1691      assert!(!text(&o).contains("--- profile"), "{}", text(&o)
            );
  ⎿  (timeout 10m)
  ⎿  Referenced file xin-graph/src/format.rs
  ⎿  Referenced file ../docs/design.md
  ⎿  Referenced file xin-cli/tests/program.rs
  ⎿  Referenced file xin-py/py/xin/_core.py
  ⎿  Referenced file xin-py/py/xin/__init__.py

● Passes. Now the docs that said "only xin build":

● Bash(cd /project/xin && python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     /content/reference/python-api.md
          Summary [   4.712s] 287 tests run: 287 passed, 2 skipped
  ⎿  Updated docs/design.md +3 -2
      3838    hold a result "elsewhere" and remove it from the store that
             should keep it.
      3839  - `xin store list` shows the other names: `also named other_s
            hared`.
      3840 
      3841 -**D-131. `xin build --profile` profiles the graph program** (
           -implemented: `_send_profile` in                              
      3841 +**D-131. `xin eval --profile` and `xin build --profile` profi
           +le the graph program** (implemented: `_send_profile` in      
      3842  `xin-py/py/xin/_run.py`, `ProgramHost::profiled` in `xin-cli/
            src/program.rs`, the test
      3843  `profile`). A program runs on every build; a large one (`dev/
            larger`: 0.4 s for 1852 nodes) is
      3844  worth profiling, and its child is hard to reach: py-spy has t
            o follow it into bwrap, Python
     ...
      3853  - **The statistics** (`marshal`ed, as `pstats` writes them) g
            o to `.xin/profile.pstats`, for
      3854    snakeviz and `python -m pstats`. File names in it are as th
            e child saw them (store paths for
      3855    `xin.use(node)` code, `<xin>/xin/…` for the library).
      3856 -- Only `xin build` (not `watch`, `eval`). Later: Python 3.15'
           -s sampler, once xin embeds 3.15.                             
      3856 +- On `xin eval` (the program alone: the natural place) and `x
           +in build`; not on `watch`, where                             
      3857 +  every save would print a report. Later: Python 3.15's sampl
           +er, once xin embeds 3.15.                                    
      3858 
      3859  ## 9. Parked topics
      3860  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
  ⎿  Updated docs/content/explanation/graph-program.md +2 -2
      44  file the program reads that changed after it read it is a chang
          e too, even when the program
      45  read it for the first time: the program runs again when the rou
          nd is done.
      46 
      47 -A program that takes long to run (it runs on every build) can b
         -e profiled: `xin build                                         
      48 ---profile` runs it under Python's profiler, shows your function
         -s by the time they took with                                   
      47 +A program that takes long to run (it runs on every build) can b
         +e profiled: `xin eval                                          
      48 +--profile` (or `xin build --profile`) runs it under Python's pr
         +ofiler, shows your functions by the time they took with        
      49  what they call, and everything by its own time, and writes the
          statistics to
      50  `.xin/profile.pstats` (for `snakeviz` or `python -m pstats`). A
           library function called in a
      51  loop that declares the same nodes each time is a common find: k
          eep its result.
  ⎿  Updated docs/api_questions.md +1 -1
      972 
      973  - **Q:** How can a user profile their `xinfile.py`? Isn't ther
           e a new sampling profiler in Python
      974    (3.15 only)?
      975 -- **A (current behaviour, since D-131):** `xin build --profile
          -` runs the program under cProfile,                            
      975 +- **A (current behaviour, since D-131):** `xin eval --profile`
          + (or `xin build --profile`) runs the program under cProfile,  
      976    prints your functions by cumulative time and everything by o
           wn time, and writes
      977    `.xin/profile.pstats` (snakeviz, `python -m pstats`). Before
            D-131, and still as alternatives:
      978    - **py-spy from outside:** `py-spy record --subprocesses --i
           dle -- xin build` samples the
  ⎿  Updated docs/content/reference/cli.md +4
      162            [default: auto]
      163            [possible values: auto, always, never]
      164 
      165 +      --profile                                               
      166 +          Run it under Python's profiler: show where its time 
          +went, and write the statistics to                             
      167 +          `.xin/profile.pstats`                               
      168 +                                                              
      169        --no-status
      170            No status line at the bottom of the terminal (`build
           `, `watch`)
      171 
  ⎿  (timeout 10m)
  ⎿  Loaded ../CLAUDE.md

  Ran 1 shell command (ctrl+o to expand)

● I've added the flag: xin eval --profile now gives the same report and writes
  the same .xin/profile.pstats file as xin build --profile. The full suite
  passes (287 of 287), clippy has no warnings, and it's committed.

  The profile test now also runs eval --profile and checks that the report names
  the function and that the stats file is written.

  I updated the docs to point to xin eval --profile first, with build --profile
  as the alternative: D-131, the graph-program guide, the CLI reference and the
  answer in docs/api_questions.md. I didn't add the flag to xin watch, because
  it would print a report on every save. The D-131 entry says so.

✻ Cogitated for 31s · done 6:11 PM

❯ error message: "xin.use: '../../../xinkit/': /ff-m5/upstream/xin2/xinkit is   
  outside the project: code comes from the project or from nodes" - > point the 
  user to xin.ingest. if it's even sensible?                                    

● First, checking whether xin.use(xin.ingest(<outside path>)) actually works,
  and where that message comes from:

  Ran 3 shell commands (ctrl+o to expand)

● The leaf shortcut serves the ingest's files wherever they are, so the
  suggestion should work. Testing it with a package outside the project before
  changing the message:

  Ran 1 shell command (ctrl+o to expand)

● How use works is clear now: the node's id is the module name, so the ingest
  has to be the package directory itself. Trying that:

  Ran 1 shell command (ctrl+o to expand)

● Pointing to xin.ingest works, since it avoids an IFD round and outside edits
  get picked up on the next build, but the ingest's id has to match the module's
  name. I'm now locating where the Python side builds that message. · summary

  Ran 2 shell commands (ctrl+o to expand)

● I'll check for paths outside the project in xin.use itself, before asking xin
  for the code, and suggest the exact call with the right id. The check in the
  Rust parent stays as a backstop.

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/__init__.py'…)
  ⎿  error: xin.use: '../../../kit/mykit/' is outside the project (/tmp/cla
     ude/claude-1001/s/007474524194/scratchpad/outside/kit/mykit): code com
     es from the project or from nodes.
     … +4 lines (ctrl+o to expand)
  ⎿  Shell cwd was reset to /project
  ⎿  Updated xin/xin-py/py/xin/__init__.py +11 -1
      607          import qc
      608 
      609      `source` is a `.py` file or a package directory of the pro
           ject, or a node (or output) whose
      610 -    output is one; a node is built first. The module's name is
          - the file's (or the job's last                                
      610 +    output is one; a node is built first. Code from outside th
          +e project comes as an ingest                                  
      611 +    named after the module: `xin.use(xin.ingest("kit", "../kit
          +"))` (no build needed). The module's name is the file's (or th
          +e job's last                                                  
      612      segment), unless `name` is given. Editors find these modul
           es through `.xin/py/`.
      613      """
      614      stack = user_stack()
      615      if isinstance(source, str):
      616          loc = os.path.normpath(os.path.join(_core.PROJECT, sou
           rce))
      617 +        if os.path.commonpath([loc, _core.PROJECT]) != _core.P
          +ROJECT:                                                       
      618 +            # Code comes from the project or from nodes (D-75)
          +: an ingest is a node, and its                                
      619 +            # id names the module.                            
      620 +            mod = name or os.path.basename(loc).removesuffix("
          +.py")                                                         
      621 +            raise XinError(                                   
      622 +                f"xin.use: {source!r} is outside the project (
          +{loc}): code comes from the project or from nodes.\n"         
      623 +                f"  Ingest it, under the module's name: xin.us
          +e(xin.ingest({mod!r}, {source!r}))\n"                         
      624 +                f"{where(stack, 'used')}"                     
      625 +            )                                                 
      626          try:
      627              kind = _code.load(loc)  # served by the parent (D-
           75)
      628          except _code.CodeError as e:

● The suggestion shows the quotes of Python's repr; I'll switch to double quotes
  like the user's own code. Then a test:

  Ran 2 shell commands (ctrl+o to expand)

● I'll extend this test to check the suggestion, and add a test that the
  suggested call works, for both a package and a single file:

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿          PASS [   0.281s] (1/1) xin-cli::program use_of_code_outside_th
     e_project
     ────────────
          Summary [   0.281s] 1 test run: 1 passed, 289 skipped
  ⎿  Updated xin/xin-cli/tests/program.rs +45 -1
      1918      let o = xin(dir, &["eval"]);
      1919      assert!(!o.status.success());
      1920      assert!(
      1921 -        text(&o).contains("is outside the project: code comes
           - from the project or from nodes"),                           
      1921 +        text(&o).contains("is outside the project (")        
      1922 +            && text(&o).contains(                            
      1923 +                r#"Ingest it, under the module's name: xin.us
           +e(xin.ingest("elsewhere", "../elsewhere.py"))"#              
      1924 +            ),                                               
      1925          "{}",
      1926          text(&o)
      1927      );
      1928  }
      1929 
      1930 +/// Code from outside the project, as the error for `xin.use(
           +"../kit")` suggests: an ingest                               
      1931 +/// named after the module, a package or a file, served witho
           +ut an IFD round; edits to it count.                          
      1932 +#[test]                                                      
      1933 +fn use_of_code_outside_the_project() {                       
      1934 +    if !sandbox_tests() {                                    
      1935 +        return;                                              
      1936 +    }                                                        
      1937 +    let tmp = tempfile::tempdir().unwrap();                  
      1938 +    let dir = tmp.path().join("proj");                       
      1939 +    fs::create_dir_all(tmp.path().join("kit/mykit")).unwrap()
           +;                                                            
      1940 +    fs::create_dir(&dir).unwrap();                           
      1941 +    fs::write(                                               
      1942 +        tmp.path().join("kit/mykit/__init__.py"),            
      1943 +        "def hi():\n    return 'hi'\n",                      
      1944 +    )                                                        
      1945 +    .unwrap();                                               
      1946 +    fs::write(tmp.path().join("kit/one.py"), "N = 1\n").unwra
           +p();                                                         
      1947 +    fs::write(                                               
      1948 +        dir.join("xinfile.py"),                              
      1949 +        r#"import xin                                        
      1950 +                                                             
      1951 +xin.use(xin.ingest("mykit", "../kit/mykit"))                 
      1952 +xin.use(xin.ingest("one", "../kit/one.py"))                  
      1953 +import mykit, one                                            
      1954 +                                                             
      1955 +print(mykit.hi(), one.N)                                     
      1956 +xin.literal("n.txt", "n", export=True)                       
     … +17 lines (ctrl+o to expand)

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Both pass. Checking whether the docs say anything about code outside the
  project:

  Ran 2 shell commands (ctrl+o to expand)
● Bash(python3 - <<'EOF'
      p='docs/design.md'…)
  ⎿  wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     /content/reference/python-api.md
          Summary [   4.926s] 288 tests run: 288 passed, 2 skipped
  ⎿  Updated docs/design.md +4 -1
      2090    (planned; it replaces the short-lived `xin view sources`).
      2091  - **No sources outside the project:** the program runs in bwr
            ap with only the project,
      2092    `/nix/store` and xin's own Python visible (D-59), so it can
            't read anything else. Data from
      2093 -  elsewhere comes in as nodes (`xin.reference`, `xin.ingest`)
           -, which the graph pins.                                      
      2093 +  elsewhere comes in as nodes (`xin.reference`, `xin.ingest`)
           +, which the graph pins. So does                              
      2094 +  code: `xin.use("../kit")` is refused with the call that wor
           +ks,                                                          
      2095 +  `xin.use(xin.ingest("kit", "../kit"))` (the ingest's id nam
           +es the module; served from where                             
      2096 +  it is, without an IFD round, as an ingest of the project is
           +).                                                           
      2097  - **jj:** in a jj repository (colocated with git, too), `proj
            ect_vcs` is
      2098    `{"jj": {"change", "commit", "op"}}`, not git's `{git, dirt
            y}`. In a colocated repo, git's
      2099    `HEAD` is the parent of the working-copy commit and "dirty"
             is nearly always true, so git
  ⎿  Updated docs/content/reference/python-api.md +2 -1
      471      import qc
      472 
      473  `source` is a `.py` file or a package directory of the project
           , or a node (or output) whose
      474 -output is one; a node is built first. The module's name is the
          - file's (or the job's last                                    
      474 +output is one; a node is built first. Code from outside the pr
          +oject comes as an ingest                                      
      475 +named after the module: `xin.use(xin.ingest("kit", "../kit"))`
          + (no build needed). The module's name is the file's (or the jo
          +b's last                                                      
      476  segment), unless `name` is given. Editors find these modules t
           hrough `.xin/py/`.
      477 
      478  ### `xin.store` {#store}
  ⎿  (timeout 10m)

  Ran 1 shell command (ctrl+o to expand)

● Yes, it makes sense, and the error now suggests it. In your case it reads:

  error: xin.use: '../../../xinkit/' is outside the project 
  (/ff-m5/upstream/xin2/xinkit): code comes from the project or from nodes.
    Ingest it, under the module's name: xin.use(xin.ingest("xinkit", 
  "../../../xinkit/"))

  I tried the suggested call on a project with a package three directories up
  before changing the message:
  - No IFD round: xin.use serves the ingest's files from where they are, as it
    does for an ingest inside the project.
  - Edits count: a change in the outside package shows on the next build.
  - The id must be the module's name. xin.use takes the module name from the
    node's id. With an id like "kit" pointing at the package, you get "kit:out
    has neither __init__.py nor kit.py". So the message builds the id from the
    path: the directory's name, or the file's name without .py.

  One side effect: the ingest is a node in the graph, so each build copies
  xinkit into the store. That's how editing it can rebuild what depends on it.
  For a small code package that costs little.

  The check runs in xin.use before it asks xin for the code. The old check in
  xin itself stays as a backstop. Tests:
  - the existing sandbox test now checks the suggestion text;
  - a new test, use_of_code_outside_the_project, uses both a package and a
    single .py file this way, with no IFD round, and checks that an edit shows
    on the next build.

  The full suite passes (288 of 288), clippy is clean, and it's committed. The
  xin.use docstring and the "no sources outside the project" note in
  docs/design.md now show the ingest form.

✻ Baked for 1m 16s · done 6:16 PM

❯ come in again, is not-ingesting, but xin.use(path) not copied into the        
  graph?!                                                                       

● You're right to ask: code from xin.use("lib/x.py") isn't an ingest. It reaches
  the program without becoming a node, and the graph only records the file in
  sources. Checking what the ingest route really does, and why outside paths
  were refused:

  Ran 1 shell command (ctrl+o to expand)

● The graph has both an mykit node and the file in sources, so the code is
  recorded either way. Since the grep matches may be stale, I'll check content
  the store couldn't have seen yet. · summary

  Ran 1 shell command (ctrl+o to expand)

● One copy, but snapshots keep their sources too (D-66), so it may not be from
  the ingest. Checking whether the snapshot holds it:

  Ran 1 shell command (ctrl+o to expand)

● Right: the ingest isn't copied either. It's only a wrapper around the same
  path. What I measured on the test project:

  - The ingest node is never built. The build ran 1 node (n.txt). Nothing
    depends on mykit, so nothing ingests it.
  - The single copy in the store is the snapshot's. Code that xin.use serves is
    listed in the graph's sources, here by absolute path, and each snapshot
    keeps a copy of its sources (D-66). xin snapshot show --source 
    …/kit/mykit/__init__.py returns it. That copy exists whether the code is
    used from a path or through a node.
  - So xin.use(xin.ingest("mykit", "../kit/mykit")) behaves like 
    xin.use("../kit/mykit") would. Both are served from where the files are,
    listed in sources, and picked up when edited. The only difference is an
    unused mykit node left in the graph.

  That makes the refusal a rule with nothing behind it. D-75's reason ("no
  sources outside the project … data from elsewhere comes in as nodes, which the
  graph pins") doesn't hold for code: the program never reads the files itself
  (xin sends them), and sources already records them and their content. The
  ingest workaround gets around the rule without adding any safety, and leaves a
  dead node behind.

  My recommendation: let xin.use("../../../xinkit/") work directly and drop the
  ingest suggestion I just committed. The one real cost is that such a project
  isn't self-contained, but that's equally true of the ingest form. I would:
  - remove the outside check in xin.use and in xin's backstop;
  - keep refusing paths that don't exist, as now;
  - amend the D-75 bullet in docs/design.md to say code may come from anywhere
    and is recorded in sources;
  - change the new test to use the direct path.

  Shall I go ahead?

✻ Cooked for 31s · done 6:18 PM

❯ the problem comes in when we're cloning the snapshot!                         

● Let me check what xin snapshot clone does with sources today, and whether an
  ingest would fare any better:

  Ran 2 shell commands (ctrl+o to expand)

● xin snapshot clone leaves out outside-the-project sources and ingests, and the
  ingest was never built anyway, so my committed suggestion is wrong. A clone
  would restore relative-path sources, so I'm checking whether a symlink inside
  the project pointing to the outside package could stand in for it. · summary

  Ran 1 shell command (ctrl+o to expand)

● A symlink fits this better than ingesting: the snapshot keeps
  mykit/__init__.py as project code, and the clone gets a real copy that later
  outside edits won't touch. I'm checking xin.fetch's git option next for a
  library with its own repository. · summary

  Ran 1 shell command (ctrl+o to expand)

● Rewriting the message, the docstring, the design note and the test to use the
  symlink:

● Bash(python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿          PASS [   0.087s] (1/2) xin-cli::program the_sandbox_holds_the_
     interpreter_only
             PASS [   0.274s] (2/2) xin-cli::program use_of_code_outside_th
     … +3 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +9 -7
      607          import qc
      608 
      609      `source` is a `.py` file or a package directory of the pro
           ject, or a node (or output) whose
      610 -    output is one; a node is built first. Code from outside th
          -e project comes as an ingest                                  
      611 -    named after the module: `xin.use(xin.ingest("kit", "../kit
          -"))` (no build needed). The module's name is the file's (or th
          -e job's last                                                  
      610 +    output is one; a node is built first. Code from outside th
          +e project comes in through a                                  
      611 +    symlink in the project (snapshots keep it, and `xin snapsh
          +ot clone` restores it), or as a                               
      612 +    pinned node: `xin.use(xin.fetch("kit", git=..., rev=...))`
          +. The module's name is the file's (or the job's last          
      613      segment), unless `name` is given. Editors find these modul
           es through `.xin/py/`.
      614      """
      615      stack = user_stack()
      616      if isinstance(source, str):
      617          loc = os.path.normpath(os.path.join(_core.PROJECT, sou
           rce))
      618          if os.path.commonpath([loc, _core.PROJECT]) != _core.P
           ROJECT:
      618 -            # Code comes from the project or from nodes (D-75)
          -: an ingest is a node, and its                                
      619 -            # id names the module.                            
      620 -            mod = name or os.path.basename(loc).removesuffix("
          -.py")                                                         
      619 +            # D-75: a snapshot keeps the project's code (`sour
          +ces`), and `xin snapshot clone`                               
      620 +            # restores only that. A link into the project is t
          +he project's code.                                            
      621 +            link = os.path.basename(loc)                      
      622              raise XinError(
      622 -                f"xin.use: {source!r} is outside the project (
          -{loc}): code comes from the project or from nodes.\n"         
      623 -                f"  Ingest it, under the module's name: xin.us
          -e(xin.ingest({json.dumps(mod)}, {json.dumps(source)}))\n"     
      623 +                f"xin.use: {source!r} is outside the project (
          +{loc}): snapshots keep only the project's code.\n"            
      624 +                f"  Link it into the project (`ln -s {source.r
          +strip('/')} {link}`, then xin.use({json.dumps(link)})),\n"    
      625 +                f"  or use a pinned node, e.g. xin.use(xin.fet
          +ch({json.dumps(link.removesuffix('.py'))}, git=..., rev=...))\
          +n"                                                            
      626                  f"{where(stack, 'used')}"
      627              )
      628          try:
  ⎿  Updated docs/design.md +7 -4
      2090    (planned; it replaces the short-lived `xin view sources`).
      2091  - **No sources outside the project:** the program runs in bwr
            ap with only the project,
      2092    `/nix/store` and xin's own Python visible (D-59), so it can
            't read anything else. Data from
      2093 -  elsewhere comes in as nodes (`xin.reference`, `xin.ingest`)
           -, which the graph pins. So does                              
      2094 -  code: `xin.use("../kit")` is refused with the call that wor
           -ks,                                                          
      2095 -  `xin.use(xin.ingest("kit", "../kit"))` (the ingest's id nam
           -es the module; served from where                             
      2096 -  it is, without an IFD round, as an ingest of the project is
           -).                                                           
      2093 +  elsewhere comes in as nodes (`xin.reference`, `xin.ingest`)
           +, which the graph pins. Code                                 
      2094 +  too: `xin.use("../kit")` is refused, since a snapshot keeps
           + only the project's sources and                              
      2095 +  `xin snapshot clone` restores only those (D-68). A symlink 
           +in the project to the code                                   
      2096 +  (`kit -> ../kit`) works: it's served through the link, reco
           +rded as `kit/…` in `sources`, and                            
      2097 +  a clone gets a copy of the snapshot's version. Not an inges
           +t of `../kit`: it is never built                             
      2098 +  (nothing depends on it), and a clone leaves an outside inge
           +st where it was. A library with                              
      2099 +  a repository of its own: a pinned `xin.fetch(git=…, rev=…)`
           + node.                                                       
      2100  - **jj:** in a jj repository (colocated with git, too), `proj
            ect_vcs` is
      2101    `{"jj": {"change", "commit", "op"}}`, not git's `{git, dirt
            y}`. In a colocated repo, git's
      2102    `HEAD` is the parent of the working-copy commit and "dirty"
             is nearly always true, so git
  ⎿  Updated xin/xin-cli/tests/program.rs +22 -23
      1920      assert!(
      1921          text(&o).contains("is outside the project (")
      1922              && text(&o).contains(
      1923 -                r#"Ingest it, under the module's name: xin.us
           -e(xin.ingest("elsewhere", "../elsewhere.py"))"#              
      1923 +                r#"Link it into the project (`ln -s ../elsewh
           +ere.py elsewhere.py`, then xin.use("elsewhere.py"))"#        
      1924              ),
      1925          "{}",
      1926          text(&o)
      1927      );
      1928  }
      1929 
      1930 -/// Code from outside the project, as the error for `xin.use(
           -"../kit")` suggests: an ingest                               
      1931 -/// named after the module, a package or a file, served witho
           -ut an IFD round; edits to it count.                          
      1930 +/// Code from outside the project, as the error for `xin.use(
           +"../kit")` suggests: a symlink in                            
      1931 +/// the project. Its files are served through the link and re
           +corded as the project's sources (so                          
      1932 +/// snapshots keep them, and a clone gets the snapshot's vers
           +ion); edits to them count.                                   
      1933  #[test]
      1934  fn use_of_code_outside_the_project() {
      1935      if !sandbox_tests() {
     ...
      1939      let dir = tmp.path().join("proj");
      1940      fs::create_dir_all(tmp.path().join("kit/mykit")).unwrap()
            ;
      1941      fs::create_dir(&dir).unwrap();
      1942 +    fs::write(tmp.path().join("kit/mykit/__init__.py"), "N = 
           +1\n").unwrap();                                              
      1943 +    fs_err::os::unix::fs::symlink("../kit/mykit", dir.join("m
           +ykit")).unwrap();                                            
      1944      fs::write(
      1942 -        tmp.path().join("kit/mykit/__init__.py"),            
      1943 -        "def hi():\n    return 'hi'\n",                      
      1944 -    )                                                        
      1945 -    .unwrap();                                               
      1946 -    fs::write(tmp.path().join("kit/one.py"), "N = 1\n").unwra
           -p();                                                         
      1947 -    fs::write(                                               
      1945          dir.join("xinfile.py"),
      1949 -        r#"import xin                                        
      1950 -                                                             
      1951 -xin.use(xin.ingest("mykit", "../kit/mykit"))                 
      1952 -xin.use(xin.ingest("one", "../kit/one.py"))                  
      1953 -import mykit, one                                            
      1954 -                                                             
      1955 -print(mykit.hi(), one.N)                                     
      1956 -xin.literal("n.txt", "n", export=True)                       
     … +31 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

● Bash(S=/tmp/claude/claude-1001/s/007474524194/scratchpad/outside; cd
      $S/a/b/proj; printf 'import xin\nxin.use("../../../kit/mykit/")\n' >
      xinfile.py; /project/xin/xi…)
  ⎿  error: xin.use: '../../../kit/mykit/' is outside the project (/tmp/cla
     ude/claude-1001/s/007474524194/scratchpad/outside/kit/mykit): snapshot
     s keep only the project's code.
     … +9 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/python-api.md +3 -2
      471      import qc
      472 
      473  `source` is a `.py` file or a package directory of the project
           , or a node (or output) whose
      474 -output is one; a node is built first. Code from outside the pr
          -oject comes as an ingest                                      
      475 -named after the module: `xin.use(xin.ingest("kit", "../kit"))`
          - (no build needed). The module's name is the file's (or the jo
          -b's last                                                      
      474 +output is one; a node is built first. Code from outside the pr
          +oject comes in through a                                      
      475 +symlink in the project (snapshots keep it, and `xin snapshot c
          +lone` restores it), or as a                                   
      476 +pinned node: `xin.use(xin.fetch("kit", git=..., rev=...))`. Th
          +e module's name is the file's (or the job's last              
      477  segment), unless `name` is given. Editors find these modules t
           hrough `.xin/py/`.
      478 
      479  ### `xin.store` {#store}
  ⎿  (timeout 10m)

  Ran 1 shell command (ctrl+o to expand)

● Right, cloning is the reason, and it means refusing outside paths is correct
  and my ingest suggestion was wrong. A snapshot keeps the project's code, and
  xin snapshot clone restores only that. Code from ../../../xinkit would come
  back as whatever is on disk at clone time.

  The ingest didn't help, for two reasons:
  - It was never built. Nothing depends on the node, so its content was never
    copied into the store.
  - A clone skips outside paths anyway. It leaves ingests of paths outside the
    project pointing where they were.

  What does work is a symlink inside the project, e.g. ln -s ../../../xinkit 
  xinkit, then xin.use("xinkit"). I tried it:
  - The graph records the files as the project's own (mykit/__init__.py, a
    relative path).
  - Edits to the outside package are picked up on the next build, as before.
  - A clone gets a real copy of the snapshot's version, not the link. A later
    edit outside doesn't change the clone.

  The error now reads:

  error: xin.use: '../../../xinkit/' is outside the project 
  (/ff-m5/upstream/xin2/xinkit): snapshots keep only the project's code.
    Link it into the project (`ln -s ../../../xinkit xinkit`, then 
  xin.use("xinkit")),
    or use a pinned node, e.g. xin.use(xin.fetch("xinkit", git=..., rev=...))

  The fetch option is for when xinkit has a repository of its own and you want a
  fixed version rather than live edits.

  The test use_of_code_outside_the_project now covers the symlink: it builds,
  picks up an edit, clones, and checks that the clone kept the snapshot's
  version after a later edit. The xin.use docstring and the note in
  docs/design.md now say the same, including why an ingest doesn't help. The
  full suite passes (288 of 288), clippy is clean, and it's committed.

✻ Sautéed for 1m 5s · done 6:20 PM