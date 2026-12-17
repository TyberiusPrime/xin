 ▐▛███▛█   Claude Code v2.1.334
▝▜██████▀  Opus 5.5 · Claude Pro
 ▝▝   ▝▝   /project/xin


❯ /clear                                                                        

❯ let's discuss job show. That's a veritable shit show of bad layout,           
  misdirections, and missing information. Let's start with the current order:   
  ih, outputs should be paths into the store. Same for the oh in inputs. Ran    
  gives me a weird '1 run xin job log... --list', that's not information. Used  
  should be multi line, indented. The script, also has a 'xin job show...'1     
  line. It probably should net be in a plain show? The args are missing.        
  There's no structured --json output.                                          

● I'll look at the current implementation and some real output first.

  Searched for 2 patterns, listed 2 directories, ran 3 shell commands (ctrl+o to expand)
  ⎿  Loaded CLAUDE.md

● Still reading the job show code. Next I'll check what "args" refers to in the
  job model, then run it on an example to see the actual output.

  Searched for 1 pattern (ctrl+o to expand)

● Args are D-133's args= (argv after the script file). Let me see how argv looks
  for such jobs and get real output.

  Ran 3 shell commands (ctrl+o to expand)

● Now I have real output. One more check: where args= survives after rendering
  (it's baked into the script text here):

  Ran 2 shell commands (ctrl+o to expand)

● I ran xin job show on examples/08-py-builders (count and deep) and read
  xin-cli/src/job.rs. I agree with all your points. Here's what I found, then a
  proposed layout.

  What's wrong now

  Here is today's output for count:
  job      count
  state    built  (snapshot 49ca818f)
  ih       ih_4b77d126d71e
  outputs  out  oh_bf16359d54d9
  base     /nix/store/zlg5…-xin-base
  path     builder
  inputs   builder  /nix/store/cdai…-python3-3.13.11
           samples_tsv  data/samples.tsv  oh_fc751f84052f
           script  scripts/count.py  oh_741a25c6e56b
  ran      2026-12-17 11:51:57 UTC, 0.1s, ok  (1 run(s): `xin job log 'count' 
  --list`)
  used     cpu 0.0s (user 0.0s, system 0.0s), peak memory 5.8 MiB, read 1.1 MiB,
  wrote 0 B, 3 process(es) at most
  script   (/bin/sh -e -o pipefail; `xin job show 'count' --script` prints only 
  this)
    exec $in_builder/bin/python3 $in_script $in_samples_tsv n.txt

  Beyond the problems you listed:
  - The ids are cut to 15 characters (short()). You can't open them or paste
    them into anything. They're only usable as prefixes.
  - The "script" is the wrong thing when the script is a file. For
    script=xin.ingest(...) jobs, the script section shows the launcher line
    (exec python3 $in_script …), not the script. The real script only appears as
    the input script.
  - Args aren't in the recipe. args= (D-133) gets rendered into that launcher
    line by the Python layer. The graph format has no args field for builds
    (only meta.fork.args exists). So show has nothing to read them from, short
    of parsing the launcher line.
  - path  builder is a line of its own and reads cryptically. It means "this
    input's bin/ is on PATH", which belongs next to the input.
  - There's no --json anywhere in the CLI. job show would be the first command
    with it.
  - show_hosts (fork hosts) has the same problems: truncated identity, the
    --list hint, the hint on the script header.

  Proposal

  The order follows the data flow: what the job is, what goes in, what comes
  out, what happened, then the script. Paths are relative to the current
  directory when they're inside it, otherwise absolute, and are links on a
  terminal (like kept_dir). … below stands for the full hex.

  job      count
  state    built  (snapshot 49ca818f)
  recipe   .xin/store/d/4b/4b77d126….json
  base     /nix/store/zlg5…-xin-base
  inputs   builder      /nix/store/cdai…-python3-3.13.11  (on PATH)
           samples_tsv  .xin/store/o/fc/fc751f84…  (data/samples.tsv)
           script       .xin/store/o/74/741a25c6…  (scripts/count.py)
  args     $in_samples_tsv n.txt
  env      …
  outputs  out  .xin/store/o/bf/bf16359d…
  ran      2026-12-17 11:51:57 UTC, 0.1s, ok  (run 1 of 1)
  used     cpu        0.0s (user 0.0s, system 0.0s)
           memory     5.8 MiB peak
           io         read 1.1 MiB, wrote 0 B
           processes  3 at most
  failed   …  (only if kept)
  script   /bin/sh -e -o pipefail -c
    exec $in_builder/bin/python3 $in_script $in_samples_tsv n.txt

  - used: I'd change usage_detail to return (label, value) pairs. job show
    prints one per line, and job log keeps joining them on one line (or switches
    too, your call).
  - No hints in the plain output. --script and job log --list are documented in
    --help. "run 1 of 1" keeps the count, and it matches job log --run N.
  - --json: one object with:
    - job, state, why, snapshot
    - ih and recipe path
    - base, and inputs (each with ref, path and producer)
    - args, env, salt
    - outputs (name → {oh, path})
    - runs (count) and latest_run (the stored exec record as is)
    - kept, command

    Fork hosts get the same treatment. Everything goes through Value::pretty().

  Questions for you

  1. Script in plain show? I read your remark as "drop the hint line", not "drop
     the script". I'd keep the script: for an inline job it's the most useful
     part. For a file-script job, I'd show the file's path and leave the
     launcher line to --script. Agreed?
  2. Args: should the graph program record them in the graph (e.g. a meta.args
     that isn't hashed), or should show parse them back out of the launcher
     line? I recommend recording them: parsing is brittle and breaks for long
     scripts that become literals (D-128).
  3. Outputs: store paths only, as you said, or also the xin-results/ path when
     the job is exported?
  4. Recipe line: is recipe  <path to d/…json> right for the ih? Or do you want
     the ih_… id shown as well?

✻ Crunched for 1m 3s · done 12:52 PM

❯ hold on, python isn't handing args off as a list? We just had a change where  
  we promoted them to lists instead of 'shell parse-this-string' hail marys,    
  that should translate into the graph.                                         
                                                                                
  in input, swap user-given-anme and store path. agreed on 1. 3. Store paths    
  only. Exports is it's own field,r eport it as such. 4. Show the input hash    
  path as well, just for completness at this stage                              

● Let me trace what the Python side does with args after D-133.

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● You're right to be surprised. The list stops at the Python layer. D-133 says
  so outright: "The graph doesn't change: the arguments are rendered into the 
  script text (and into meta.fork.args) as before, only quoted." render_args
  (xin-py/py/xin/_core.py:1935) turns the list back into one shell-quoted string
  and appends it to the launcher line. So the graph and the recipe only ever
  contain exec $in_builder/bin/python3 $in_script $in_samples_tsv n.txt. The
  quoting is now correct, but the list is gone by the time anything downstream
  sees it. That's why show can't print args.

  Fixing it in the graph

  I recommend that build nodes get a real args field: a list, each item either
  text or a reference (to an input). The executor passes them as positional
  parameters: argv becomes /bin/sh -e -o pipefail -c <script> xin-script <arg1> 
  <arg2> …, and the launcher line becomes exec $in_builder/bin/python3 
  $in_script "$@". Reference items are resolved to the input's path in the
  sandbox, which $in_<name> already does.

  The consequences:
  - BuildJob and the hashed recipe get an args field. That's a recipe format
    change: xin-store/tests/vectors, and every job that uses args= gets a new ih
    and builds once more. Jobs without args aren't affected if the field is
    left out when empty.
  - meta.fork.args becomes the same list instead of shell text. The fork runner
    then hands them on as sys.argv without a shell in between.
  - The launcher text becomes the same for all jobs of a group ("$@" instead of
    per-job words). That's what D-128/D-133 wanted in the first place.
  - job show reads args directly from the recipe. /etc/xin/rerun and job enter
    have to carry them too.

  The alternative is to keep the graph as is and record the list unhashed next
  to it (e.g. meta.args), for display only. It's cheaper, but there are then two
  sources of truth for the same thing, and the shell round-trip stays. I
  wouldn't do it.

  Layout with your answers

  job      count
  state    built  (snapshot 49ca818f)
  exports  count
  ih       ih_4b77d126…  (full)
  recipe   .xin/store/d/4b/4b77d126….json
  base     /nix/store/zlg5…-xin-base
  inputs   builder      /nix/store/cdai…-python3-3.13.11  (on PATH)
           samples_tsv  data/samples.tsv  .xin/store/o/fc/fc751f84…
           script       scripts/count.py  .xin/store/o/74/741a25c6…
  args     samples_tsv  (input)
           n.txt
  outputs  out  .xin/store/o/bf/bf16359d…
  ran      2026-12-17 11:51:57 UTC, 0.1s, ok  (run 1 of 1)
  used     cpu        0.0s (user 0.0s, system 0.0s)
           memory     5.8 MiB peak
           io         read 1.1 MiB, wrote 0 B
           processes  3 at most
  script   scripts/count.py  (run by $in_builder/bin/python3; `--script` shows 
  the launcher)

  - Inputs: name, then job id, then store path.
  - File scripts: the script line shows the file instead of the launcher.
  - --json: as described before, plus exports and args.

  Shall I go with the graph/recipe change for args (a new D-n that amends
  D-133's "the graph doesn't change") and do the job show rework on top of it?
  Or do the show rework first and args separately?

✻ Worked for 27s · done 12:59 PM

※ recap: We're reworking `xin job show` (store paths, exports, multi-line usage, `--json`), and found that `args=` lists never reach the graph. Next: your call on whether to add real `args` to the recipe first or do the `show` rework first.

❯ args first, show then.                                                        

● Starting with args. First I'll map everything that touches the script, argv
  and fork args on the Rust side.

  Searched for 3 patterns, ran 3 shell commands (ctrl+o to expand)

● Still mapping the code: graph parsing and argv are clear. Now I'm reading how
  fork hosts pass args to a job, since that path differs.

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● Build nodes will take an argument list that resolves into argv for script jobs
  and fork hosts, keeping the recipe as an argv list. Next I'm moving to the
  Python side. · summary

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Python's render already does the work of naming inputs, so render_args can
  produce structured items. Next: where the graph turns a node into a BuildJob.

  Searched for 4 patterns, ran 3 shell commands (ctrl+o to expand)

● Mapped: the fork-host path is run_forked → host.submit(body_words) →
  fork_host.py, which shell-expands the args string. Now writing the change,
  starting at the bottom with xin-sandbox.

  Ran 2 shell commands (ctrl+o to expand)

● Now the caller side in Python, to see where the _script result goes into the
  node:

  Searched for 2 patterns, ran 3 shell commands (ctrl+o to expand)

● I'll keep the rendered args under args as a marker list type, so set() and
  re-rendering can tell it apart from user input. Now kind_fields and the rest
  of format.rs:

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● Writing the xin-sandbox part: argument types, resolving them against inputs,
  and one shared way to split a script argv.

  Ran 1 shell command (ctrl+o to expand)

● The new decision will be D-134. Now the sandbox code:
● Bash(python3 - <<'EOF'
      p='xin/xin-sandbox/src/exec.rs'…)
  ⎿  41:pub const RERUN_FILE: &str = "/etc/xin/rerun";
     730:    fs::write(xin_etc.join("rerun"), shell_script(&job.argv)).pass
     ()?;
     … +8 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/exec.rs +83 -16
       46  /// bwrap refuses more arguments than this (`MAX_ARGS` in bubb
           lewrap.c), from any source.
       47  const BWRAP_MAX_ARGS: usize = 9000;
       48  /// `/bin/sh -e -o pipefail -c <script>`: how a recipe runs a 
           script (D-58).
       49 -const SCRIPT_PREFIX: [&[u8]; 5] = [b"/bin/sh", b"-e", b"-o", b
          -"pipefail", b"-c"];                                           
       49 +pub const SCRIPT_PREFIX: [&[u8]; 5] = [b"/bin/sh", b"-e", b"-o
          +", b"pipefail", b"-c"];                                       
       50 
       51 +/// A script and its arguments, from a recipe's argv: `/bin/sh
          + -e -o pipefail -c <script>`,                                 
       52 +/// or with arguments `… -c <script> /etc/xin/script <arg>…` (
          +D-134: `$0` is the file the                                   
       53 +/// script runs from, the arguments are `"$@"`). `None`: a com
          +mand, not a script.                                           
       54 +pub fn split_script(argv: &[Vec<u8>]) -> Option<(&[u8], &[Vec<
          +u8>])> {                                                      
       55 +    let n = SCRIPT_PREFIX.len();                              
       56 +    if argv.len() <= n || !argv.iter().zip(SCRIPT_PREFIX).all(
          +|(a, p)| a == p) {                                            
       57 +        return None;                                          
       58 +    }                                                         
       59 +    match &argv[n + 1..] {                                    
       60 +        [] => Some((&argv[n], &[])),                          
       61 +        [zero, args @ ..] if zero == SCRIPT_FILE.as_bytes() =>
          + Some((&argv[n], args)),                                      
       62 +        _ => None,                                            
       63 +    }                                                         
       64 +}                                                             
       65 +                                                              
       66 +/// One part of a job's argument (D-134): text, or the path of
          + an input (`sub`: a path inside                               
       67 +/// it).                                                      
       68 +#[derive(Clone, Debug, PartialEq, Eq)]                        
       69 +pub enum ArgPart {                                            
       70 +    Text(String),                                             
       71 +    Input { name: String, sub: Option<String> },              
       72 +}                                                             
       73 +                                                              
       74 +/// One item of a job's `args` (D-134): its parts, joined into
          + one argument. An item that is                                
       75 +/// one input is an argument per path of it (a list or labelle
          +d input has several).                                         
       76 +#[derive(Clone, Debug, PartialEq, Eq)]                        
       77 +pub struct Arg(pub Vec<ArgPart>);                             
       78 +                                                              
       79 +impl Arg {                                                    
       80 +    /// Its arguments, with `inputs`' paths as the job sees th
          +em (as `$in_<name>` has them).                                
       81 +    /// The names are the job's inputs (checked where the grap
          +h is read); one that isn't is                                 
       82 +    /// left out.                                             
       83 +    pub fn resolve(&self, inputs: &BTreeMap<String, Input>) ->
          + Vec<Vec<u8>> {                                               
       84 +        let paths = |name: &str, sub: &Option<String>| -> Vec<
          +Vec<u8>> {                                                    
     … +72 lines (ctrl+o to expand)

● Fork side next: Fork.args becomes "the body takes the job's arguments", the
  host gets the list itself, and fork_host.py stops shell-expanding it.

● Bash(python3 - <<'EOF'
      import re…)
  ⎿  5:for each; it returns only in a forked child, set up for its job, wit
     h the job's `sys.argv`.
     170:                argv = _child(msg, fds, sock)
     … +3 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/lib.rs +2 -2
      17 
      18  pub use cgroup::{CoresMethod, Limits, Supervisor, Usage};
      19  pub use exec::{
      20 -    BuildJob, Failure, ForkHint, Hints, Input, Outcome, Ref, St
         -atus, enter_built, enter_failed,                               
      21 -    ingest_busybox, run_build, run_build_into, stored_job,     
      20 +    Arg, ArgPart, BuildJob, Failure, ForkHint, Hints, Input, Ou
         +tcome, Ref, Status, enter_built, enter_failed,                 
      21 +    ingest_busybox, run_build, run_build_into, split_script, st
         +ored_job,                                                      
      22  };
      23  pub use fetch::{FetchError, FetchSpec, Fetched, Http, Unpack, f
          etch, fetch_from, url_host};
      24  pub use nix::{
  ⎿  Updated xin/xin-sandbox/src/fork.rs +10 -8
      37      pub interpreter: String,
      38      pub prelude: Vec<Part>,
      39      pub body: Part,
      40 -    /// The body's arguments, shell text (`$in_reads out.txt`),
         - maybe empty.                                                  
      41 -    pub args: String,                                          
      40 +    /// The body takes the job's arguments (D-134): its `exec` 
         +line ends in `"$@"`.                                           
      41 +    pub args: bool,                                            
      42      /// The inputs and environment variables that are the prelu
          de's (the rest are the body's).
      43      pub inputs: Vec<String>,
      44      pub env: Vec<String>,
     ...
      226                  }
      227                  Part::File(f) => argv.push(f.clone()),
      228              }
      229 -            if !self.args.trim().is_empty() {                 
      230 -                argv.push(self.args.trim().to_owned());       
      229 +            if self.args {                                    
      230 +                argv.push("\"$@\"".into());                   
      231              }
      232          }
      233          out.push_str(&format!("exec {} {}\n", self.interpreter
           , argv.join(" ")));
     ...
      279              .filter(|(k, _)| fork.env.contains(k))
      280              .map(|(k, v)| (k.clone(), v.clone()))
      281              .collect();
      282 -        let mut argv = job.argv.clone();                      
      283 -        if let Some(script) = argv.last_mut() {               
      284 -            *script = fork.script(false).into_bytes();        
      285 -        }                                                     
      282 +        // The job's script without the body, and without the 
          +job's arguments (D-134).                                      
      283 +        let argv = crate::exec::SCRIPT_PREFIX                 
      284 +            .iter()                                           
      285 +            .map(|p| p.to_vec())                              
      286 +            .chain([fork.script(false).into_bytes()])         
      287 +            .collect();                                       
      288          HostSpec {
      289              id: fork.host.clone(),
      290              job: BuildJob {
  ⎿  Updated xin/xin-sandbox/src/host.rs +23 -14
      319          })
      320      }
      321 
      322 -    /// Send a job: `spec` is its sandbox (made with this host
          -'s nonce), `argv` the shell                                   
      323 -    /// words of its body path and arguments. `None` if it can
          -'t run here (a path the host                                  
      324 -    /// doesn't bind, an environment that isn't text), with wh
          -y.                                                            
      322 +    /// Send a job: `spec` is its sandbox (made with this host
          +'s nonce), `body` the shell                                   
      323 +    /// word of its body's path, `args` its arguments (D-134).
          + `None` if it can't run here (a                               
      324 +    /// path the host doesn't bind, an environment or an argum
          +ent that isn't text), with why.                               
      325 +    #[allow(clippy::too_many_arguments)]                      
      326      pub(crate) fn submit(
      327          &self,
      328          spec: &bwrap::SandboxSpec,
      328 -        argv: &str,                                           
      329 +        body: &str,                                           
      330 +        args: &[Vec<u8>],                                     
      331          cgroup: BorrowedFd,
      332          cpus: Option<&[usize]>,
      333          logs: [BorrowedFd; 2],
     ...
      380              };
      381              env.push(Value::Array(vec![Value::str(k), Value::s
           tr(v)]));
      382          }
      383 +        let mut words = Vec::new();                           
      384 +        for a in args {                                       
      385 +            match std::str::from_utf8(a) {                    
      386 +                Ok(a) => words.push(Value::str(a)),           
      387 +                Err(_) => {                                   
      388 +                    return Ok(Err(format!(                    
      389 +                        "the argument {} isn't text",         
      390 +                        String::from_utf8_lossy(a)            
      391 +                    )));                                      
      392 +                }                                             
      393 +            }                                                 
      394 +        }                                                     
      395          let id = self.next.fetch_add(1, Ordering::Relaxed);
      396          let msg = Value::object([
      397              ("t", Value::str("job")),
     ...
      400              ("mounts", Value::Array(mounts)),
      401              ("cwd", Value::str(spec.cwd())),
      402              ("env", Value::Array(env)),
     … +26 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/exec.rs +6 -2
      1005      let mut ran = None;
      1006      if let (Some((f, _, _)), Some(h)) = (&fork, &host) {
      1007          let (out, err) = (open_log(&stdout_p)?, open_log(&std
            err_p)?);
      1008 -        match run_forked(h, &f.fork, &prep, &cg, [&out, &err]
           -, hints, start)? {                                           
      1008 +        let args = split_script(&job.argv).map_or(&[][..], |(
           +_, a)| a);                                                   
      1009 +        match run_forked(h, &f.fork, args, &prep, &cg, [&out,
           + &err], hints, start)? {                                     
      1010              Ok(r) if matches!(r.1, Some(Failure::Deadlock(_))
            ) => {
      1011                  // A deadlock in a forked job may be the fork
            's doing: the host forks no more,
      1012                  // and the job runs cold (D-82). If it deadlo
            cks again, it is its own.
     ...
      1323  /// Run a job in its fork host (D-91) and wait for it, as [`r
            un_cold`] does. `Err(why)`: the
      1324  /// host couldn't run it before any of its code ran (or went 
            away while it ran): it runs
      1325  /// cold instead.
      1326 +#[allow(clippy::too_many_arguments)]                         
      1327  fn run_forked(
      1328      host: &Host,
      1329      fork: &Fork,
      1330 +    args: &[Vec<u8>],                                        
      1331      prep: &Prepared,
      1332      cg: &JobCgroup,
      1333      logs: [&std::fs::File; 2],
     ...
      1343      let procs = cg.procs_fd().pass()?;
      1344      let (_, events) = match host.submit(
      1345          &prep.spec,
      1343 -        &host::body_words(fork),                             
      1346 +        &host::body_word(fork),                              
      1347 +        args,                                                
      1348          procs.as_fd(),
      1349          cg.affinity(),
      1350          [logs[0].as_fd(), logs[1].as_fd()],
  ⎿  Updated xin/xin-sandbox/src/fork_host.py +5 -4
      273      env = {k: v for k, v in msg["env"]}
      274      _os.environ.clear()
      275      _os.environ.update(env)
      276 -    # The body and its arguments, expanded by the base's shell
          -, as in a cold run.                                           
      276 +    # The body's path, expanded by the base's shell, as in a c
          +old run; then the job's                                       
      277 +    # arguments, as they are (D-134).                         
      278      r, w = _os.pipe()
      279      pid = _os.fork()
      280      if pid == 0:
      281          _os.close(r)
      282          _os.dup2(w, 1)
      282 -        _os.execve("/bin/sh", ["sh", "-c", 'for a in ' + msg["
          -argv"] + '; do printf "%s\\0" "$a"; done'], env)              
      283 +        _os.execve("/bin/sh", ["sh", "-c", 'for a in ' + msg["
          +body"] + '; do printf "%s\\0" "$a"; done'], env)              
      284      _os.close(w)
      285      data = b""
      286      while chunk := _os.read(r, 65536):
     ...
      288      _os.close(r)
      289      _, status = _os.waitpid(pid, 0)
      290      if status != 0:
      290 -        raise RuntimeError(f"expanding the arguments failed: {
          -msg['argv']}")                                                
      291 -    return [a.decode() for a in data.split(b"\0")[:-1]]       
      291 +        raise RuntimeError(f"expanding the body's path failed:
          + {msg['body']}")                                              
      292 +    return [a.decode() for a in data.split(b"\0")[:-1]] + list
          +(msg["args"])                                                 

● Bash(python3 - <<'EOF'
      p='xin/xin-sandbox/src/host.rs'…)
  ⎿  Updated xin/xin-sandbox/src/host.rs -1
      322      /// Send a job: `spec` is its sandbox (made with this host
           's nonce), `body` the shell
      323      /// word of its body's path, `args` its arguments (D-134).
            `None` if it can't run here (a
      324      /// path the host doesn't bind, an environment or an argum
           ent that isn't text), with why.
      325 -    #[allow(clippy::too_many_arguments)]                      
      325      pub(crate) fn submit(
      326          &self,
      327          spec: &bwrap::SandboxSpec,

● The sandbox compiles. Now xin-graph: the args field in the format, validating
  it, and resolving it into argv.

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin/xin-graph/src/format.rs'…)
  ⎿  3:use std::collections::{BTreeMap, HashMap};
     4:use std::path::{Path, PathBuf};
     5:use std::sync::Arc;
     … +10 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +108 -16
      15  use serde_json::Value as J;
      16  use serde_path_to_error::Segment;
      17  use xin_sandbox::fork::{Fork, Part};
      18 -use xin_sandbox::{FetchSpec, Select, Unpack};                  
      18 +use xin_sandbox::{Arg, ArgPart, FetchSpec, Select, Unpack, spli
         +t_script};                                                     
      19  use xin_store::{Digest, HashKind, Id, NixPath, Value};
      20 
      21  pub const FORMAT_VERSION: u64 = 1;
     ...
      272      /// `meta.fork` (D-91): the parts of a job with a prelude,
            so that it can run in a fork
      273      /// host. Not hashed; it renders to exactly the job's scri
           pt (checked when parsed).
      274      pub fork: Option<Fork>,
      275 +    /// `drv.args` (D-134): the arguments after the script or 
          +command, resolved into the                                    
      276 +    /// recipe's argv when the inputs are known. With a `scrip
          +t`, `argv` already ends in `$0`.                              
      277 +    pub args: Vec<Arg>,                                       
      278  }
      279 
      280  /// How a `script` runs: `/bin/sh -e -o pipefail -c <script>` 
           (D-58). It is the start of `argv`,
      281  /// so it is part of the recipe and its hash.
      279 -pub const SCRIPT_PREFIX: [&[u8]; 5] = [b"/bin/sh", b"-e", b"-o
          -", b"pipefail", b"-c"];                                       
      282 +pub const SCRIPT_PREFIX: [&[u8]; 5] = xin_sandbox::exec::SCRIP
          +T_PREFIX;                                                     
      283 
      284  impl BuildNode {
      285      /// The job's group (D-53): `meta.group`, else `<parent>/*
           ~<12 hex>` of its job id's
     ...
      295              RefExpr::Nix(p) => Value::str(p.as_str()),
      296          };
      297          // A script is the definition; for a command, only the
            program.
      295 -        let command = match self.argv.split_last() {          
      296 -            Some((script, rest)) if rest.iter().map(Vec::as_sl
          -ice).eq(SCRIPT_PREFIX) => {                                   
      297 -                script.as_slice()                             
      298 -            }                                                 
      299 -            _ => self.argv.first().map_or(&[][..], Vec::as_sli
          -ce),                                                          
      298 +        let command = match split_script(&self.argv) {        
      299 +            Some((script, _)) => script,                      
      300 +            None => self.argv.first().map_or(&[][..], Vec::as_
          +slice),                                                       
      301          };
      302          let shape = Value::object([
      303              ("base", r(&self.base)),
     ...
      337              self.net,
      338              self.expect,
      339              &self.secrets,
     … +176 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/eval/build.rs +10 -6
      141      values: &HashMap<String, BTreeMap<String, Ref>>,
      142  ) -> BuildJob {
      143      let resolve = |r: &RefExpr| resolve_ref(r, values);
      144 -    BuildJob {                                                
      145 -        base: resolve(&b.base),                               
      146 -        argv: b.argv.clone(),                                 
      147 -        env: b.env.clone(),                                   
      148 -        inputs: b                                             
      144 +    let inputs: BTreeMap<String, Input> = b                   
      145              .inputs
      146              .iter()
      147              .map(|(name, i)| {
     ...
      154                  };
      155                  (name.clone(), input)
      156              })
      161 -            .collect(),                                       
      157 +            .collect();                                       
      158 +    // D-134: the arguments, with the inputs' paths.          
      159 +    let mut argv = b.argv.clone();                            
      160 +    argv.extend(b.args.iter().flat_map(|a| a.resolve(&inputs))
          +);                                                            
      161 +    BuildJob {                                                
      162 +        base: resolve(&b.base),                               
      163 +        argv,                                                 
      164 +        env: b.env.clone(),                                   
      165 +        inputs,                                               
      166          path: b.path.clone(),
      167          outputs: b.outputs.clone(),
      168          salt: b.salt.clone(),

  Ran 1 shell command (ctrl+o to expand)

● The graph compiles. Next is the Python side: _xin.fork_script in xin-py, then
  render_args.

  Ran 2 shell commands · 1 failed (ctrl+o to expand)

● Now _core.py: render_args returns graph items instead of shell text, launchers
  end in "$@", and the rendered list travels as args in the node's drv.

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/_core.py'…)
  ⎿  xin-py/py/xin/_core.py:1886:def _shell_quote(text: str) -> str:
     xin-py/py/xin/_core.py:1939:    """A build's `args` as the graph has t
     hem (D-134): what `render_args` made of `args=`, which a
     … +6 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +78 -34
      1138                          f"{n.id}: {k} is set twice (rule 2; m
            ark one `override=True`)\n"
      1139                          f"{where(pstack, f'{k} = {vals[k]!r}'
            )}\n{where(op.stack, f'{k} = {v!r}')}"
      1140                      )
      1141 -        if n.kind in BUILDS and (isinstance(vals.get("script"
           -), (Template, Plain, Node, Output, Code)) or "args" in vals):
      1141 +        if n.kind in BUILDS and (                            
      1142 +            isinstance(vals.get("script"), (Template, Plain, 
           +Node, Output, Code))                                         
      1143 +            or ("args" in vals and not isinstance(vals["args"
           +], RenderedArgs))                                            
      1144 +        ):                                                   
      1145              vals = rerender(n, vals, [op.stack for op in ops]
            )
      1146          if ops:
      1147              self.check(n, vals, ops)
     ...
      1935      return "args"
      1936 
      1937 
      1935 -def render_args(args: list[Arg], inputs: dict[str, Any], env:
           - dict[str, str], lists: bool) -> tuple[str, str]:            
      1936 -    """`args=` (D-133) → the shell text appended to the comma
           -nd, and its shape. Each item is                              
      1937 -    one argument: text is quoted, a node is its path (`$in_<n
           -ame>`, as in a script); a list or                            
      1938 -    dict of nodes is one argument per path."""               
      1938 +class RenderedArgs(list[Any]):                               
      1939 +    """A build's `args` as the graph has them (D-134): what `
           +render_args` made of `args=`, which a                        
      1940 +    `set(…)` doesn't render again."""                        
      1941 
      1940 -    def one(i: Interpolation) -> tuple[str, str, bool]:      
      1941 -        """One interpolation rendered: its text, its shape, w
           -hether it is text to quote."""                               
      1942 -        text, shape = render(Template(i), inputs, env, strip=
           -False, lists=lists)                                          
      1943 -        return text, shape, shape == "<text>"                
      1942 
      1945 -    words: list[str] = []                                    
      1943 +_IN_SHAPE = re.compile(r"<in:([A-Za-z0-9_]+):(.*)>")         
      1944 +                                                             
      1945 +                                                             
      1946 +def _arg_parts(i: Interpolation, inputs: dict[str, Any], env:
           + dict[str, str]) -> tuple[list[Any], str]:                   
      1947 +    """One interpolation of `args` → its parts in the graph (
           +D-134): text, or `{"input": name}`                           
      1948 +    (`"path"`: a path inside it); and its shape. Nothing is l
           +eft for a shell to expand: a                                 
      1949 +    variable (`{x:env}`) is its value, labels (`{x:labels}`) 
           +are their text."""                                           
      1950 +    text, shape = render(Template(i), inputs, env, strip=Fals
           +e, lists=True)                                               
      1951 +    parts: list[Any] = []                                    
      1952 +    for sh in shape.split("\x00"):                           
      1953 +        if m := _IN_SHAPE.fullmatch(sh):                     
      1954 +            name, rest = m.group(1), m.group(2)              
     … +173 lines (ctrl+o to expand)

  Searched for 1 pattern, ran 1 shell command · 1 failed (ctrl+o to expand)

● Everything builds. Running example 08 again:

  Ran 1 shell command (ctrl+o to expand)

● The ih didn't change, so the binary still has the old Python package embedded.
  Checking how it gets embedded:

  Ran 2 shell commands · 1 failed (ctrl+o to expand)

● Neither binary is newer than my edits. Rebuilding and looking at cargo's full
  tail:

  Ran 1 shell command (ctrl+o to expand)

● cargo isn't on PATH in this shell, so my earlier "it compiles" checks compiled
  nothing (grep hid the error). Loading the dev environment:

  Listed 1 directory, ran 1 shell command (ctrl+o to expand)

● No direnv; I'll run cargo through the flake's dev shell.

  Listed 1 directory, ran 1 shell command (ctrl+o to expand)

● Built cleanly. Running example 08 again with the fresh binary:

  Ran 1 shell command (ctrl+o to expand)

● Both jobs rebuild end to end with identical outputs, though job show still
  shows "command" for the new argv shape. I'm applying a minimal fix now, with
  the full rework to follow. · summary

  Ran 1 shell command (ctrl+o to expand)

● No example uses fork hosts, so the test suite has to cover that path. Running
  the full suite (it takes a while):

  Ran 3 shell commands (ctrl+o to expand)

● Six test sites still build Fork with shell-text args. Here's how they use
  them:

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  14:use xin_sandbox::*;
     1033:            .extend([SCRIPT_FILE, "a", "b"].map(|a| a.as_bytes().
     to_vec()));
     1133:        job.argv.push(SCRIPT_FILE.as_bytes().to_vec());
  ⎿  Updated xin/xin-sandbox/src/fork.rs +3 -3
      343                  Part::File("$in_lib".into()),
      344              ],
      345              body: Part::Text("print(json.dumps(1))".into()),
      346 -            args: " $in_reads out.txt".into(),                
      346 +            args: true,                                       
      347              inputs: vec!["lib".into(), "python".into()],
      348              env: vec![],
      349          }
     ...
      356          assert!(s.contains("cat > /tmp/xin-prelude-1.py <<'XIN
           _"), "{s}");
      357          assert!(s.contains("print(json.dumps(1))\nXIN_"), "{s}
           ");
      358          assert!(
      359 -            s.ends_with("exec $in_python/bin/python3 /tmp/xin-
          -run.py /tmp/xin-prelude-1.py $in_lib -- /tmp/xin-script.py $in
          -_reads out.txt\n"),                                           
      359 +            s.ends_with("exec $in_python/bin/python3 /tmp/xin-
          +run.py /tmp/xin-prelude-1.py $in_lib -- /tmp/xin-script.py \"$
          +@\"\n"),                                                      
      360              "{s}"
      361          );
      362          let h = fork().script(false);
     ...
      413          let a = HostSpec::of(&job(&f, 4, "a"), &f, 2);
      414          let mut g = f.clone();
      415          g.body = Part::Text("print(2)".into());
      416 -        g.args = "$in_reads other.txt".into();                
      416 +        g.args = false;                                       
      417          let b = HostSpec::of(&job(&g, 5, "b"), &g, 2);
      418          assert_eq!(a.identity(), b.identity());
      419          assert_eq!(a.job.inputs.keys().collect::<Vec<_>>(), ["
           lib", "python"]);
  ⎿  Updated xin/xin-sandbox/tests/build.rs +12 -2
      1022                  "import sys\nseen = sys.argv[:]\nX = 41\n".in
            to(),
      1023              )],
      1024              body: Part::Text(body.into()),
      1025 -            args: "a b".into(),                              
      1025 +            args: true,                                      
      1026              inputs: vec!["py".into()],
      1027              env: vec![],
      1028          };
      1029          let mut job = sh(&e, &fork.script(true), &[], &["out"
            ]);
      1030          job.inputs.insert("py".into(), Input::one(py.clone())
            );
      1031 +        // D-134: the arguments follow the script's `$0`.    
      1032 +        job.argv                                             
      1033 +            .extend([SCRIPT_FILE, "a", "b"].map(|a| a.as_byte
           +s().to_vec()));                                              
      1034          job
      1035      };
      1036      let ok = job(
     ...
      1115              interpreter: "$in_py/bin/python3".into(),
      1116              prelude: vec![Part::Text(prelude.into())],
      1117              body: Part::Text(body.into()),
      1115 -            args: "$in_reads x".into(),                      
      1118 +            args: true,                                      
      1119              inputs: vec!["index".into(), "py".into()],
      1120              env: vec![],
      1121          };
     ...
      1126              &["out"],
      1127          );
      1128          job.inputs.insert("py".into(), Input::one(py.clone())
            );
      1129 +        let reads = Arg(vec![ArgPart::Input {                
      1130 +            name: "reads".into(),                            
      1131 +            sub: None,                                       
      1132 +        }]);                                                 
      1133 +        job.argv.push(SCRIPT_FILE.as_bytes().to_vec());      
      1134 +        job.argv.extend(reads.resolve(&job.inputs));         
      1135 +        job.argv.push(b"x".to_vec());                        
      1136          (job, fork)
      1137      };
      1138      let hint = |fork: &Fork, host: Option<Arc<Host>>| Hints {
  ⎿  Updated xin/xin-graph/tests/graph.rs +4 -3
      2088          interpreter: "$in_py/bin/python3".into(),
      2089          prelude: vec![Part::Text(prelude.into())],
      2090          body: Part::Text(body.into()),
      2091 -        args: "$in_reads".into(),                            
      2091 +        args: true,                                          
      2092          inputs: vec!["index".into(), "py".into()],
      2093          env: vec![],
      2094      };
     ...
      2105              nodes[format!("job{n}")] = serde_json::json!({
      2106                  "kind": "build",
      2107                  "drv": {"base": "base", "script": fork(b).scr
            ipt(true),
      2108 -                        "inputs": {"py": py.as_str(), "index"
           -: "index", "reads": format!("r{n}")}},                       
      2108 +                        "inputs": {"py": py.as_str(), "index"
           +: "index", "reads": format!("r{n}")},                        
      2109 +                        "args": [{"input": "reads"}]},       
      2110                  "meta": {"fork": {"host": "py/pre", "lang": "
            python", "interpreter": "$in_py/bin/python3",
      2110 -                    "prelude": [{"text": prelude}], "body": {
           -"text": b}, "args": "$in_reads", "inputs": ["index", "py"]}},
      2111 +                    "prelude": [{"text": prelude}], "body": {
           +"text": b}, "inputs": ["index", "py"]}},                     
      2112              });
      2113          }
      2114          parse(&serde_json::json!({"xin": 1, "nodes": nodes}).
            to_string()).unwrap()
  ⎿  Updated xin/xin-graph/src/format.rs +1 -1
      2469              interpreter: "$in_py/bin/python3".into(),
      2470              prelude: vec![Part::Text("X = 1\n".into())],
      2471              body: Part::Text("print(X)\n".into()),
      2472 -            args: String::new(),                             
      2472 +            args: false,                                     
      2473              inputs: vec!["py".into()],
      2474              env: vec![],
      2475          };

● Bash(sed -i 's/\.extend(\[SCRIPT_FILE, "a", "b"\]/.extend([exec::SCRIPT_FILE,
      "a", "b"]/; s/job.argv.push(SCRIPT_FILE.as_bytes/job.argv.push(exec::SCRIP
      T_FILE.as_byt…)  ⎿  error: command `/nix/store/p5kmi85nlj4nsdxmx9wn6hb9djz76s2f-cargo-1.10
     0.1-x86_64-unknown-linux-gnu/bin/cargo '--color=auto' test --no-run '-
     -message-format=json-render-diagnostics'` exited with code 101
     … +3 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/tests/build.rs +2 -2
      1030          job.inputs.insert("py".into(), Input::one(py.clone())
            );
      1031          // D-134: the arguments follow the script's `$0`.
      1032          job.argv
      1033 -            .extend([SCRIPT_FILE, "a", "b"].map(|a| a.as_byte
           -s().to_vec()));                                              
      1033 +            .extend([exec::SCRIPT_FILE, "a", "b"].map(|a| a.a
           +s_bytes().to_vec()));                                        
      1034          job
      1035      };
      1036      let ok = job(
     ...
      1130              name: "reads".into(),
      1131              sub: None,
      1132          }]);
      1133 -        job.argv.push(SCRIPT_FILE.as_bytes().to_vec());      
      1133 +        job.argv.push(exec::SCRIPT_FILE.as_bytes().to_vec());
      1134          job.argv.extend(reads.resolve(&job.inputs));
      1135          job.argv.push(b"x".to_vec());
      1136          (job, fork)
  ⎿  (timeout 10m)

  Ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿  error: test run failed
             FAIL [   0.024s] ( 74/301) xin-graph format::tests::one_node_a
     lone
     … +17 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +5 -2
      2249              interpreter: "$in_py/bin/python3".into(),
      2250              prelude: vec![xin_sandbox::fork::Part::Text(prelu
            de.into())],
      2251              body: xin_sandbox::fork::Part::Text(body.into()),
      2252 -            args: "$in_reads".into(),                        
      2252 +            args: true,                                      
      2253              inputs: vec!["py".into()],
      2254              env: vec![],
      2255          };
     ...
      2274                      Value::Array(vec![obj(vec![("text", Value
            ::str(prelude))])]),
      2275                  ),
      2276                  ("body", obj(vec![("text", Value::str(body))]
            )),
      2277 -                ("args", Value::str("$in_reads")),           
      2277                  ("inputs", Value::Array(vec![Value::str("py")
            ])),
      2278              ]);
      2279              let drv = obj(vec![
     ...
      2283                      "inputs",
      2284                      obj(vec![("py", Value::str(&python)), ("r
            eads", Value::str(n))]),
      2285                  ),
      2286 +                (                                            
      2287 +                    "args",                                  
      2288 +                    Value::Array(vec![obj(vec![("input", Valu
           +e::str("reads"))])]),                                        
      2289 +                ),                                           
      2290              ]);
      2291              nodes.push((
      2292                  format!("align/{n}"),
  ⎿  Created xin/xin-graph/src/.format.rs.pending-snap +10
       1 +{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2636,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +errors_name_the_place","metadata":{"source":"xin-graph/src/form
         +at.rs","assertion_line":2636,"expression":"errors.join(\"\\n\")
         +"},"snapshot":"a.drv: unknown field `inptus`, expected one of `
         +script`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `en
         +v`, `salt`, `list_env`, `secrets`, `args`\nf.drv.url: expected 
         +a URL, or a non-empty list of URLs (mirrors, tried in order)\nf
         +.drv.url: expected a URL, or a non-empty list of URLs (mirrors,
         + tried in order)\nf.drv.headers.User-Agent: set it with `user_a
         +gent`\nf.drv.headers.A: expected one line\nl.drv.files.\"../x\"
         +: a relative path without empty, `.` or `..` segments\nl.drv.fi
         +les.\"/x\": a relative path without empty, `.` or `..` segments
         +\nl.drv.files.\"a//b\": a relative path without empty, `.` or `
         +..` segments\nl.drv.files: empty: at least one file\nl.drv.file
         +s: \"a\" is a file, so \"a/b\" can't be below it\nl.drv.files.a
         +: invalid type: integer `1`, expected a string\nl.drv.executabl
         +e: \"b\" is not one of the files\na.drv: unknown field `resourc
         +es`, expected one of `script`, `argv`, `base`, `inputs`, `path`
         +, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`, `args`
         +\na.meta: unknown field `salt`, expected one of `resources`, `s
         +tore`, `group`, `trace`, `fork`, `ephemeral`, `hosts`\na.drv.li
         +st_env: invalid type: string \"no\", expected a boolean\na: mis
         +sing field `drv`\na.drv.inputs.i: no node \"nope\"\na.drv.input
         +s.i: \"b\" has no output \"plots\" (it has: out)\na: dependency
         + cycle: a -> c -> a\na.drv: missing field `base`\ndefaults: unk
         +nown field `drv`, expected `meta`\ngraph.sources: invalid type:
         + string \"main.py\", expected a sequence\ngraph.sources: not a 
         +path: \"\"\nlocations.a: no node has this id\nlocations.a: inva
         +lid type: string \"x.py:1\", expected a sequence\n../x: invalid
         + job id (`/`-separated segments of [A-Za-z0-9._+-])\ngraph.xin:
         + expected format version 1\ninvalid JSON: EOF w … [+2415 chars]
       2 +{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2964,"n
         +ew":null,"old":null}                                           
       3 +{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2494,"n
         +ew":null,"old":null}                                           
       4 +{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2336,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +field_tables","metadata":{"source":"xin-graph/src/format.rs","a
         +ssertion_line":2336,"expression":"table.join(\"\\n\")"},"snapsh
         +ot":"build: drv script argv base inputs path outputs env salt l
         +ist_env args | meta resources store group trace fork ephemeral\
         +nfetch: drv url git sha256 unpack strip rev submodules user_age
         +nt headers | meta \ningest: drv path | meta \nliteral: drv file
         +s executable | meta \nnetbuild: drv script argv base inputs pat
         +h oh env salt list_env secrets args | meta resources store grou
         +p trace hosts\nnix: drv flake attr expr inputs | meta \nreferen
         +ce: drv path | meta"},"old":{"module_name":"xin_graph__format__
         +tests","metadata":{},"snapshot":"build: drv script argv base in
         +puts path outputs env salt list_env | meta resources store grou
         +p trace fork ephemeral\nfetch: drv url git sha256 unpack strip 
         +rev submodules user_agent headers | meta \ningest: drv path | m
         +eta \nliteral: drv files executable | meta \nnetbuild: drv scri
         +pt argv base inputs path oh env salt list_env secrets | meta re
         +sources store group trace hosts\nnix: drv flake attr expr input
         +s | meta \nreference: drv path | meta"}}                       
       5 +{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2806,"n
         +ew":null,"old":null}                                           
       6 +{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2998,"n
         +ew":null,"old":null}                                           
       7 +{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":3030,"n
         +ew":null,"old":null}                                           
       8 +{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2742,"n
         +ew":null,"old":null}                                           
       9 +{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2924,"n
         +ew":null,"old":null}                                           
      10 +{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2317,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
         +"assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
         +pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
         +0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
         +pt`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`, 
         +`salt`, `list_env`, `secrets`, `args`\na.drv.inputs.i: invalid 
         +label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
         +rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
         +ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
         +uild, nix, reference)"},"old":{"module_name":"xin_graph__format
         +__tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
         +parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
         +rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
         +`, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
         +.inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
         +s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
         +ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
         +gest, literal, netbuild, nix, reference)"}}                    
  ⎿  (timeout 10m)

● Args now flow through, and 294 of 301 tests pass. I'm working through the 7
  failures, starting with the details:

● Bash(nix develop -c bash -c 'cd xin && for t in one_node_alone field_tables
      errors_name_the_place; do cargo nextest run -p xin-graph --lib $t 2>&1 |
      grep -E "panicke…)
  ⎿      thread 'format::tests::one_node_alone' (89390) panicked at /home/.
     cargo/registry/src/index.crates.io-1949cf8c6b5b557f/insta-1.49.0/src/r
     untime.rs:734:13:
     … +17 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/.format.rs.pending-snap +3
       8  {"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2742,"n
          ew":null,"old":null}
       9  {"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2924,"n
          ew":null,"old":null}
      10  {"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2317,"n
          ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
          one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
          "assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
          pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
          0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
          pt`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`,
          `salt`, `list_env`, `secrets`, `args`\na.drv.inputs.i: invalid
          label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
          rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
          ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
          uild, nix, reference)"},"old":{"module_name":"xin_graph__format
          __tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
          parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
          rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
          `, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
          .inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
          s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
          ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
          gest, literal, netbuild, nix, reference)"}}
      11 +{"run_id":"4bc506f8-16fc-45f5-bfeb-679ebb0285ac","line":2317,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
         +"assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
         +pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
         +0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
         +pt`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`, 
         +`salt`, `list_env`, `secrets`, `args`\na.drv.inputs.i: invalid 
         +label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
         +rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
         +ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
         +uild, nix, reference)"},"old":{"module_name":"xin_graph__format
         +__tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
         +parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
         +rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
         +`, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
         +.inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
         +s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
         +ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
         +gest, literal, netbuild, nix, reference)"}}                    
      12 +{"run_id":"d7928952-0fbc-4c41-912d-0d8dbe40ffcf","line":2336,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +field_tables","metadata":{"source":"xin-graph/src/format.rs","a
         +ssertion_line":2336,"expression":"table.join(\"\\n\")"},"snapsh
         +ot":"build: drv script argv base inputs path outputs env salt l
         +ist_env args | meta resources store group trace fork ephemeral\
         +nfetch: drv url git sha256 unpack strip rev submodules user_age
         +nt headers | meta \ningest: drv path | meta \nliteral: drv file
         +s executable | meta \nnetbuild: drv script argv base inputs pat
         +h oh env salt list_env secrets args | meta resources store grou
         +p trace hosts\nnix: drv flake attr expr inputs | meta \nreferen
         +ce: drv path | meta"},"old":{"module_name":"xin_graph__format__
         +tests","metadata":{},"snapshot":"build: drv script argv base in
         +puts path outputs env salt list_env | meta resources store grou
         +p trace fork ephemeral\nfetch: drv url git sha256 unpack strip 
         +rev submodules user_agent headers | meta \ningest: drv path | m
         +eta \nliteral: drv files executable | meta \nnetbuild: drv scri
         +pt argv base inputs path oh env salt list_env secrets | meta re
         +sources store group trace hosts\nnix: drv flake attr expr input
         +s | meta \nreference: drv path | meta"}}                       
      13 +{"run_id":"967119fc-9a78-4d6d-979b-559364fc00b9","line":2636,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +errors_name_the_place","metadata":{"source":"xin-graph/src/form
         +at.rs","assertion_line":2636,"expression":"errors.join(\"\\n\")
         +"},"snapshot":"a.drv: unknown field `inptus`, expected one of `
         +script`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `en
         +v`, `salt`, `list_env`, `secrets`, `args`\nf.drv.url: expected 
         +a URL, or a non-empty list of URLs (mirrors, tried in order)\nf
         +.drv.url: expected a URL, or a non-empty list of URLs (mirrors,
         + tried in order)\nf.drv.headers.User-Agent: set it with `user_a
         +gent`\nf.drv.headers.A: expected one line\nl.drv.files.\"../x\"
         +: a relative path without empty, `.` or `..` segments\nl.drv.fi
         +les.\"/x\": a relative path without empty, `.` or `..` segments
         +\nl.drv.files.\"a//b\": a relative path without empty, `.` or `
         +..` segments\nl.drv.files: empty: at least one file\nl.drv.file
         +s: \"a\" is a file, so \"a/b\" can't be below it\nl.drv.files.a
         +: invalid type: integer `1`, expected a string\nl.drv.executabl
         +e: \"b\" is not one of the files\na.drv: unknown field `resourc
         +es`, expected one of `script`, `argv`, `base`, `inputs`, `path`
         +, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`, `args`
         +\na.meta: unknown field `salt`, expected one of `resources`, `s
         +tore`, `group`, `trace`, `fork`, `ephemeral`, `hosts`\na.drv.li
         +st_env: invalid type: string \"no\", expected a boolean\na: mis
         +sing field `drv`\na.drv.inputs.i: no node \"nope\"\na.drv.input
         +s.i: \"b\" has no output \"plots\" (it has: out)\na: dependency
         + cycle: a -> c -> a\na.drv: missing field `base`\ndefaults: unk
         +nown field `drv`, expected `meta`\ngraph.sources: invalid type:
         + string \"main.py\", expected a sequence\ngraph.sources: not a 
         +path: \"\"\nlocations.a: no node has this id\nlocations.a: inva
         +lid type: string \"x.py:1\", expected a sequence\n../x: invalid
         + job id (`/`-separated segments of [A-Za-z0-9._+-])\ngraph.xin:
         + expected format version 1\ninvalid JSON: EOF w … [+2415 chars]
  ⎿  (timeout 10m)

● Bash(nix develop -c bash -c 'cd xin && INSTA_FORCE_PASS=0 cargo nextest run -p
      xin-graph --lib one_node_alone field_tables errors_name_the_place
      --no-fail-fast 2>&1…)
  ⎿          2       │-a.drv: unknown field `scirpt`, expected one of `scri
     pt`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`, `salt`,
      `list_env`, `secrets`
     … +20 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/.format.rs.pending-snap +3
      11  {"run_id":"4bc506f8-16fc-45f5-bfeb-679ebb0285ac","line":2317,"n
          ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
          one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
          "assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
          pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
          0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
          pt`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`,
          `salt`, `list_env`, `secrets`, `args`\na.drv.inputs.i: invalid
          label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
          rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
          ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
          uild, nix, reference)"},"old":{"module_name":"xin_graph__format
          __tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
          parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
          rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
          `, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
          .inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
          s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
          ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
          gest, literal, netbuild, nix, reference)"}}
      12  {"run_id":"d7928952-0fbc-4c41-912d-0d8dbe40ffcf","line":2336,"n
          ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
          field_tables","metadata":{"source":"xin-graph/src/format.rs","a
          ssertion_line":2336,"expression":"table.join(\"\\n\")"},"snapsh
          ot":"build: drv script argv base inputs path outputs env salt l
          ist_env args | meta resources store group trace fork ephemeral\
          nfetch: drv url git sha256 unpack strip rev submodules user_age
          nt headers | meta \ningest: drv path | meta \nliteral: drv file
          s executable | meta \nnetbuild: drv script argv base inputs pat
          h oh env salt list_env secrets args | meta resources store grou
          p trace hosts\nnix: drv flake attr expr inputs | meta \nreferen
          ce: drv path | meta"},"old":{"module_name":"xin_graph__format__
          tests","metadata":{},"snapshot":"build: drv script argv base in
          puts path outputs env salt list_env | meta resources store grou
          p trace fork ephemeral\nfetch: drv url git sha256 unpack strip
          rev submodules user_agent headers | meta \ningest: drv path | m
          eta \nliteral: drv files executable | meta \nnetbuild: drv scri
          pt argv base inputs path oh env salt list_env secrets | meta re
          sources store group trace hosts\nnix: drv flake attr expr input
          s | meta \nreference: drv path | meta"}}
      13  {"run_id":"967119fc-9a78-4d6d-979b-559364fc00b9","line":2636,"n
          ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
          errors_name_the_place","metadata":{"source":"xin-graph/src/form
          at.rs","assertion_line":2636,"expression":"errors.join(\"\\n\")
          "},"snapshot":"a.drv: unknown field `inptus`, expected one of `
          script`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `en
          v`, `salt`, `list_env`, `secrets`, `args`\nf.drv.url: expected
          a URL, or a non-empty list of URLs (mirrors, tried in order)\nf
          .drv.url: expected a URL, or a non-empty list of URLs (mirrors,
           tried in order)\nf.drv.headers.User-Agent: set it with `user_a
          gent`\nf.drv.headers.A: expected one line\nl.drv.files.\"../x\"
          : a relative path without empty, `.` or `..` segments\nl.drv.fi
          les.\"/x\": a relative path without empty, `.` or `..` segments
          \nl.drv.files.\"a//b\": a relative path without empty, `.` or `
          ..` segments\nl.drv.files: empty: at least one file\nl.drv.file
          s: \"a\" is a file, so \"a/b\" can't be below it\nl.drv.files.a
          : invalid type: integer `1`, expected a string\nl.drv.executabl
          e: \"b\" is not one of the files\na.drv: unknown field `resourc
          es`, expected one of `script`, `argv`, `base`, `inputs`, `path`
          , `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`, `args`
          \na.meta: unknown field `salt`, expected one of `resources`, `s
          tore`, `group`, `trace`, `fork`, `ephemeral`, `hosts`\na.drv.li
          st_env: invalid type: string \"no\", expected a boolean\na: mis
          sing field `drv`\na.drv.inputs.i: no node \"nope\"\na.drv.input
          s.i: \"b\" has no output \"plots\" (it has: out)\na: dependency
           cycle: a -> c -> a\na.drv: missing field `base`\ndefaults: unk
          nown field `drv`, expected `meta`\ngraph.sources: invalid type:
           string \"main.py\", expected a sequence\ngraph.sources: not a
          path: \"\"\nlocations.a: no node has this id\nlocations.a: inva
          lid type: string \"x.py:1\", expected a sequence\n../x: invalid
           job id (`/`-separated segments of [A-Za-z0-9._+-])\ngraph.xin:
           expected format version 1\ninvalid JSON: EOF w … [+2415 chars]
      14 +{"run_id":"5f83a143-8e69-4bcd-9c7a-5f5a208fff47","line":2317,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
         +"assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
         +pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
         +0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
         +pt`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`, 
         +`salt`, `list_env`, `secrets`, `args`\na.drv.inputs.i: invalid 
         +label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
         +rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
         +ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
         +uild, nix, reference)"},"old":{"module_name":"xin_graph__format
         +__tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
         +parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
         +rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
         +`, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
         +.inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
         +s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
         +ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
         +gest, literal, netbuild, nix, reference)"}}                    
      15 +{"run_id":"5f83a143-8e69-4bcd-9c7a-5f5a208fff47","line":2336,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +field_tables","metadata":{"source":"xin-graph/src/format.rs","a
         +ssertion_line":2336,"expression":"table.join(\"\\n\")"},"snapsh
         +ot":"build: drv script argv base inputs path outputs env salt l
         +ist_env args | meta resources store group trace fork ephemeral\
         +nfetch: drv url git sha256 unpack strip rev submodules user_age
         +nt headers | meta \ningest: drv path | meta \nliteral: drv file
         +s executable | meta \nnetbuild: drv script argv base inputs pat
         +h oh env salt list_env secrets args | meta resources store grou
         +p trace hosts\nnix: drv flake attr expr inputs | meta \nreferen
         +ce: drv path | meta"},"old":{"module_name":"xin_graph__format__
         +tests","metadata":{},"snapshot":"build: drv script argv base in
         +puts path outputs env salt list_env | meta resources store grou
         +p trace fork ephemeral\nfetch: drv url git sha256 unpack strip 
         +rev submodules user_agent headers | meta \ningest: drv path | m
         +eta \nliteral: drv files executable | meta \nnetbuild: drv scri
         +pt argv base inputs path oh env salt list_env secrets | meta re
         +sources store group trace hosts\nnix: drv flake attr expr input
         +s | meta \nreference: drv path | meta"}}                       
      16 +{"run_id":"5f83a143-8e69-4bcd-9c7a-5f5a208fff47","line":2636,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +errors_name_the_place","metadata":{"source":"xin-graph/src/form
         +at.rs","assertion_line":2636,"expression":"errors.join(\"\\n\")
         +"},"snapshot":"a.drv: unknown field `inptus`, expected one of `
         +script`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `en
         +v`, `salt`, `list_env`, `secrets`, `args`\nf.drv.url: expected 
         +a URL, or a non-empty list of URLs (mirrors, tried in order)\nf
         +.drv.url: expected a URL, or a non-empty list of URLs (mirrors,
         + tried in order)\nf.drv.headers.User-Agent: set it with `user_a
         +gent`\nf.drv.headers.A: expected one line\nl.drv.files.\"../x\"
         +: a relative path without empty, `.` or `..` segments\nl.drv.fi
         +les.\"/x\": a relative path without empty, `.` or `..` segments
         +\nl.drv.files.\"a//b\": a relative path without empty, `.` or `
         +..` segments\nl.drv.files: empty: at least one file\nl.drv.file
         +s: \"a\" is a file, so \"a/b\" can't be below it\nl.drv.files.a
         +: invalid type: integer `1`, expected a string\nl.drv.executabl
         +e: \"b\" is not one of the files\na.drv: unknown field `resourc
         +es`, expected one of `script`, `argv`, `base`, `inputs`, `path`
         +, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`, `args`
         +\na.meta: unknown field `salt`, expected one of `resources`, `s
         +tore`, `group`, `trace`, `fork`, `ephemeral`, `hosts`\na.drv.li
         +st_env: invalid type: string \"no\", expected a boolean\na: mis
         +sing field `drv`\na.drv.inputs.i: no node \"nope\"\na.drv.input
         +s.i: \"b\" has no output \"plots\" (it has: out)\na: dependency
         + cycle: a -> c -> a\na.drv: missing field `base`\ndefaults: unk
         +nown field `drv`, expected `meta`\ngraph.sources: invalid type:
         + string \"main.py\", expected a sequence\ngraph.sources: not a 
         +path: \"\"\nlocations.a: no node has this id\nlocations.a: inva
         +lid type: string \"x.py:1\", expected a sequence\n../x: invalid
         + job id (`/`-separated segments of [A-Za-z0-9._+-])\ngraph.xin:
         + expected format version 1\ninvalid JSON: EOF w … [+2415 chars]

● These are expected snapshot changes (the new field). I'll move args next to
  argv in the struct so it reads better, then accept them.

● Bash(cd /project/xin/xin && python3 - <<'EOF'
      p='xin-graph/src/format.rs'…)
  ⎿          FAIL [   0.028s] (3/3) xin-graph format::tests::errors_name_th
     e_place
     error: test run failed
     … +80 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +3 -3
      825  struct BuildDrv {
      826      script: Option<String>,
      827      argv: Option<Vec<String>>,
      828 +    /// The arguments after the script or command (D-134).    
      829 +    #[serde(default)]                                         
      830 +    args: Vec<ArgRaw>,                                        
      831      base: String,
      832      #[serde(default)]
      833      inputs: BTreeMap<String, InputRaw>,
     ...
      846      /// Only a netbuild's: the secrets it reads, by name (D-97
           ).
      847      #[serde(default)]
      848      secrets: Vec<String>,
      846 -    /// The arguments after the script or command (D-134).    
      847 -    #[serde(default)]                                         
      848 -    args: Vec<ArgRaw>,                                        
      849  }
      850 
      851  /// One item of `drv.args` (D-134): text, an input's path(s), 
           or parts joined into one argument.
  ⎿  Updated xin/xin-graph/src/.format.rs.pending-snap +3
      14  {"run_id":"5f83a143-8e69-4bcd-9c7a-5f5a208fff47","line":2317,"n
          ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
          one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
          "assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
          pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
          0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
          pt`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`,
          `salt`, `list_env`, `secrets`, `args`\na.drv.inputs.i: invalid
          label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
          rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
          ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
          uild, nix, reference)"},"old":{"module_name":"xin_graph__format
          __tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
          parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
          rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
          `, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
          .inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
          s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
          ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
          gest, literal, netbuild, nix, reference)"}}
      15  {"run_id":"5f83a143-8e69-4bcd-9c7a-5f5a208fff47","line":2336,"n
          ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
          field_tables","metadata":{"source":"xin-graph/src/format.rs","a
          ssertion_line":2336,"expression":"table.join(\"\\n\")"},"snapsh
          ot":"build: drv script argv base inputs path outputs env salt l
          ist_env args | meta resources store group trace fork ephemeral\
          nfetch: drv url git sha256 unpack strip rev submodules user_age
          nt headers | meta \ningest: drv path | meta \nliteral: drv file
          s executable | meta \nnetbuild: drv script argv base inputs pat
          h oh env salt list_env secrets args | meta resources store grou
          p trace hosts\nnix: drv flake attr expr inputs | meta \nreferen
          ce: drv path | meta"},"old":{"module_name":"xin_graph__format__
          tests","metadata":{},"snapshot":"build: drv script argv base in
          puts path outputs env salt list_env | meta resources store grou
          p trace fork ephemeral\nfetch: drv url git sha256 unpack strip
          rev submodules user_agent headers | meta \ningest: drv path | m
          eta \nliteral: drv files executable | meta \nnetbuild: drv scri
          pt argv base inputs path oh env salt list_env secrets | meta re
          sources store group trace hosts\nnix: drv flake attr expr input
          s | meta \nreference: drv path | meta"}}
      16  {"run_id":"5f83a143-8e69-4bcd-9c7a-5f5a208fff47","line":2636,"n
          ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
          errors_name_the_place","metadata":{"source":"xin-graph/src/form
          at.rs","assertion_line":2636,"expression":"errors.join(\"\\n\")
          "},"snapshot":"a.drv: unknown field `inptus`, expected one of `
          script`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `en
          v`, `salt`, `list_env`, `secrets`, `args`\nf.drv.url: expected
          a URL, or a non-empty list of URLs (mirrors, tried in order)\nf
          .drv.url: expected a URL, or a non-empty list of URLs (mirrors,
           tried in order)\nf.drv.headers.User-Agent: set it with `user_a
          gent`\nf.drv.headers.A: expected one line\nl.drv.files.\"../x\"
          : a relative path without empty, `.` or `..` segments\nl.drv.fi
          les.\"/x\": a relative path without empty, `.` or `..` segments
          \nl.drv.files.\"a//b\": a relative path without empty, `.` or `
          ..` segments\nl.drv.files: empty: at least one file\nl.drv.file
          s: \"a\" is a file, so \"a/b\" can't be below it\nl.drv.files.a
          : invalid type: integer `1`, expected a string\nl.drv.executabl
          e: \"b\" is not one of the files\na.drv: unknown field `resourc
          es`, expected one of `script`, `argv`, `base`, `inputs`, `path`
          , `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`, `args`
          \na.meta: unknown field `salt`, expected one of `resources`, `s
          tore`, `group`, `trace`, `fork`, `ephemeral`, `hosts`\na.drv.li
          st_env: invalid type: string \"no\", expected a boolean\na: mis
          sing field `drv`\na.drv.inputs.i: no node \"nope\"\na.drv.input
          s.i: \"b\" has no output \"plots\" (it has: out)\na: dependency
           cycle: a -> c -> a\na.drv: missing field `base`\ndefaults: unk
          nown field `drv`, expected `meta`\ngraph.sources: invalid type:
           string \"main.py\", expected a sequence\ngraph.sources: not a
          path: \"\"\nlocations.a: no node has this id\nlocations.a: inva
          lid type: string \"x.py:1\", expected a sequence\n../x: invalid
           job id (`/`-separated segments of [A-Za-z0-9._+-])\ngraph.xin:
           expected format version 1\ninvalid JSON: EOF w … [+2415 chars]
      17 +{"run_id":"d6d01957-5ee2-4ba1-9f04-cf8c98c12ac5","line":2336,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +field_tables","metadata":{"source":"xin-graph/src/format.rs","a
         +ssertion_line":2336,"expression":"table.join(\"\\n\")"},"snapsh
         +ot":"build: drv script argv args base inputs path outputs env s
         +alt list_env | meta resources store group trace fork ephemeral\
         +nfetch: drv url git sha256 unpack strip rev submodules user_age
         +nt headers | meta \ningest: drv path | meta \nliteral: drv file
         +s executable | meta \nnetbuild: drv script argv args base input
         +s path oh env salt list_env secrets | meta resources store grou
         +p trace hosts\nnix: drv flake attr expr inputs | meta \nreferen
         +ce: drv path | meta"},"old":{"module_name":"xin_graph__format__
         +tests","metadata":{},"snapshot":"build: drv script argv base in
         +puts path outputs env salt list_env | meta resources store grou
         +p trace fork ephemeral\nfetch: drv url git sha256 unpack strip 
         +rev submodules user_agent headers | meta \ningest: drv path | m
         +eta \nliteral: drv files executable | meta \nnetbuild: drv scri
         +pt argv base inputs path oh env salt list_env secrets | meta re
         +sources store group trace hosts\nnix: drv flake attr expr input
         +s | meta \nreference: drv path | meta"}}                       
      18 +{"run_id":"d6d01957-5ee2-4ba1-9f04-cf8c98c12ac5","line":2317,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
         +"assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
         +pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
         +0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
         +pt`, `argv`, `args`, `base`, `inputs`, `path`, `outputs`, `oh`,
         + `env`, `salt`, `list_env`, `secrets`\na.drv.inputs.i: invalid 
         +label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
         +rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
         +ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
         +uild, nix, reference)"},"old":{"module_name":"xin_graph__format
         +__tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
         +parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
         +rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
         +`, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
         +.inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
         +s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
         +ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
         +gest, literal, netbuild, nix, reference)"}}                    
      19 +{"run_id":"d6d01957-5ee2-4ba1-9f04-cf8c98c12ac5","line":2636,"n
         +ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         +errors_name_the_place","metadata":{"source":"xin-graph/src/form
         +at.rs","assertion_line":2636,"expression":"errors.join(\"\\n\")
         +"},"snapshot":"a.drv: unknown field `inptus`, expected one of `
         +script`, `argv`, `args`, `base`, `inputs`, `path`, `outputs`, `
         +oh`, `env`, `salt`, `list_env`, `secrets`\nf.drv.url: expected 
         +a URL, or a non-empty list of URLs (mirrors, tried in order)\nf
         +.drv.url: expected a URL, or a non-empty list of URLs (mirrors,
         + tried in order)\nf.drv.headers.User-Agent: set it with `user_a
         +gent`\nf.drv.headers.A: expected one line\nl.drv.files.\"../x\"
         +: a relative path without empty, `.` or `..` segments\nl.drv.fi
         +les.\"/x\": a relative path without empty, `.` or `..` segments
         +\nl.drv.files.\"a//b\": a relative path without empty, `.` or `
         +..` segments\nl.drv.files: empty: at least one file\nl.drv.file
         +s: \"a\" is a file, so \"a/b\" can't be below it\nl.drv.files.a
         +: invalid type: integer `1`, expected a string\nl.drv.executabl
         +e: \"b\" is not one of the files\na.drv: unknown field `resourc
         +es`, expected one of `script`, `argv`, `args`, `base`, `inputs`
         +, `path`, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`
         +\na.meta: unknown field `salt`, expected one of `resources`, `s
         +tore`, `group`, `trace`, `fork`, `ephemeral`, `hosts`\na.drv.li
         +st_env: invalid type: string \"no\", expected a boolean\na: mis
         +sing field `drv`\na.drv.inputs.i: no node \"nope\"\na.drv.input
         +s.i: \"b\" has no output \"plots\" (it has: out)\na: dependency
         + cycle: a -> c -> a\na.drv: missing field `base`\ndefaults: unk
         +nown field `drv`, expected `meta`\ngraph.sources: invalid type:
         + string \"main.py\", expected a sequence\ngraph.sources: not a 
         +path: \"\"\nlocations.a: no node has this id\nlocations.a: inva
         +lid type: string \"x.py:1\", expected a sequence\n../x: invalid
         + job id (`/`-separated segments of [A-Za-z0-9._+-])\ngraph.xin:
         + expected format version 1\ninvalid JSON: EOF w … [+2415 chars]
  ⎿  (timeout 10m)

● The graph JSON is what I intended: each item is a word, with nothing quoted
  for a shell. The failing tests assert the old shell text, so they need
  updating. First the pending inline snapshots:

  Ran 1 shell command (ctrl+o to expand)

● No cargo insta here, so I'll edit the inline snapshots directly. With args
  moved, the field order is script argv args base …:

● Bash(cd /project/xin/xin && rm xin-graph/src/.format.rs.pending-snap && sed -i
      's/expected one of `script`, `argv`, `base`,/expected one of `script`,
      `argv`, `args`,…)
  ⎿  2319:        a.drv: unknown field `scirpt`, expected one of `script`,
     `argv`, `args`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`, `sal
     t`, `list_env`, `secrets`
     … +10 lines (ctrl+o to expand)
  ⎿  Deleted xin/xin-graph/src/.format.rs.pending-snap -19
       1 -{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2636,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -errors_name_the_place","metadata":{"source":"xin-graph/src/form
         -at.rs","assertion_line":2636,"expression":"errors.join(\"\\n\")
         -"},"snapshot":"a.drv: unknown field `inptus`, expected one of `
         -script`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `en
         -v`, `salt`, `list_env`, `secrets`, `args`\nf.drv.url: expected 
         -a URL, or a non-empty list of URLs (mirrors, tried in order)\nf
         -.drv.url: expected a URL, or a non-empty list of URLs (mirrors,
         - tried in order)\nf.drv.headers.User-Agent: set it with `user_a
         -gent`\nf.drv.headers.A: expected one line\nl.drv.files.\"../x\"
         -: a relative path without empty, `.` or `..` segments\nl.drv.fi
         -les.\"/x\": a relative path without empty, `.` or `..` segments
         -\nl.drv.files.\"a//b\": a relative path without empty, `.` or `
         -..` segments\nl.drv.files: empty: at least one file\nl.drv.file
         -s: \"a\" is a file, so \"a/b\" can't be below it\nl.drv.files.a
         -: invalid type: integer `1`, expected a string\nl.drv.executabl
         -e: \"b\" is not one of the files\na.drv: unknown field `resourc
         -es`, expected one of `script`, `argv`, `base`, `inputs`, `path`
         -, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`, `args`
         -\na.meta: unknown field `salt`, expected one of `resources`, `s
         -tore`, `group`, `trace`, `fork`, `ephemeral`, `hosts`\na.drv.li
         -st_env: invalid type: string \"no\", expected a boolean\na: mis
         -sing field `drv`\na.drv.inputs.i: no node \"nope\"\na.drv.input
         -s.i: \"b\" has no output \"plots\" (it has: out)\na: dependency
         - cycle: a -> c -> a\na.drv: missing field `base`\ndefaults: unk
         -nown field `drv`, expected `meta`\ngraph.sources: invalid type:
         - string \"main.py\", expected a sequence\ngraph.sources: not a 
         -path: \"\"\nlocations.a: no node has this id\nlocations.a: inva
         -lid type: string \"x.py:1\", expected a sequence\n../x: invalid
         - job id (`/`-separated segments of [A-Za-z0-9._+-])\ngraph.xin:
         - expected format version 1\ninvalid JSON: EOF w … [+2415 chars]
       2 -{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2964,"n
         -ew":null,"old":null}                                           
       3 -{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2494,"n
         -ew":null,"old":null}                                           
       4 -{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2336,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -field_tables","metadata":{"source":"xin-graph/src/format.rs","a
         -ssertion_line":2336,"expression":"table.join(\"\\n\")"},"snapsh
         -ot":"build: drv script argv base inputs path outputs env salt l
         -ist_env args | meta resources store group trace fork ephemeral\
         -nfetch: drv url git sha256 unpack strip rev submodules user_age
         -nt headers | meta \ningest: drv path | meta \nliteral: drv file
         -s executable | meta \nnetbuild: drv script argv base inputs pat
         -h oh env salt list_env secrets args | meta resources store grou
         -p trace hosts\nnix: drv flake attr expr inputs | meta \nreferen
         -ce: drv path | meta"},"old":{"module_name":"xin_graph__format__
         -tests","metadata":{},"snapshot":"build: drv script argv base in
         -puts path outputs env salt list_env | meta resources store grou
         -p trace fork ephemeral\nfetch: drv url git sha256 unpack strip 
         -rev submodules user_agent headers | meta \ningest: drv path | m
         -eta \nliteral: drv files executable | meta \nnetbuild: drv scri
         -pt argv base inputs path oh env salt list_env secrets | meta re
         -sources store group trace hosts\nnix: drv flake attr expr input
         -s | meta \nreference: drv path | meta"}}                       
       5 -{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2806,"n
         -ew":null,"old":null}                                           
       6 -{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2998,"n
         -ew":null,"old":null}                                           
       7 -{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":3030,"n
         -ew":null,"old":null}                                           
       8 -{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2742,"n
         -ew":null,"old":null}                                           
       9 -{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2924,"n
         -ew":null,"old":null}                                           
      10 -{"run_id":"9993ea3d-32af-4b34-92e4-c71cfdc8a7ff","line":2317,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
         -"assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
         -pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
         -0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
         -pt`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`, 
         -`salt`, `list_env`, `secrets`, `args`\na.drv.inputs.i: invalid 
         -label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
         -rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
         -ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
         -uild, nix, reference)"},"old":{"module_name":"xin_graph__format
         -__tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
         -parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
         -rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
         -`, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
         -.inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
         -s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
         -ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
         -gest, literal, netbuild, nix, reference)"}}                    
      11 -{"run_id":"4bc506f8-16fc-45f5-bfeb-679ebb0285ac","line":2317,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
         -"assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
         -pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
         -0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
         -pt`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`, 
         -`salt`, `list_env`, `secrets`, `args`\na.drv.inputs.i: invalid 
         -label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
         -rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
         -ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
         -uild, nix, reference)"},"old":{"module_name":"xin_graph__format
         -__tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
         -parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
         -rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
         -`, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
         -.inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
         -s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
         -ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
         -gest, literal, netbuild, nix, reference)"}}                    
      12 -{"run_id":"d7928952-0fbc-4c41-912d-0d8dbe40ffcf","line":2336,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -field_tables","metadata":{"source":"xin-graph/src/format.rs","a
         -ssertion_line":2336,"expression":"table.join(\"\\n\")"},"snapsh
         -ot":"build: drv script argv base inputs path outputs env salt l
         -ist_env args | meta resources store group trace fork ephemeral\
         -nfetch: drv url git sha256 unpack strip rev submodules user_age
         -nt headers | meta \ningest: drv path | meta \nliteral: drv file
         -s executable | meta \nnetbuild: drv script argv base inputs pat
         -h oh env salt list_env secrets args | meta resources store grou
         -p trace hosts\nnix: drv flake attr expr inputs | meta \nreferen
         -ce: drv path | meta"},"old":{"module_name":"xin_graph__format__
         -tests","metadata":{},"snapshot":"build: drv script argv base in
         -puts path outputs env salt list_env | meta resources store grou
         -p trace fork ephemeral\nfetch: drv url git sha256 unpack strip 
         -rev submodules user_agent headers | meta \ningest: drv path | m
         -eta \nliteral: drv files executable | meta \nnetbuild: drv scri
         -pt argv base inputs path oh env salt list_env secrets | meta re
         -sources store group trace hosts\nnix: drv flake attr expr input
         -s | meta \nreference: drv path | meta"}}                       
      13 -{"run_id":"967119fc-9a78-4d6d-979b-559364fc00b9","line":2636,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -errors_name_the_place","metadata":{"source":"xin-graph/src/form
         -at.rs","assertion_line":2636,"expression":"errors.join(\"\\n\")
         -"},"snapshot":"a.drv: unknown field `inptus`, expected one of `
         -script`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `en
         -v`, `salt`, `list_env`, `secrets`, `args`\nf.drv.url: expected 
         -a URL, or a non-empty list of URLs (mirrors, tried in order)\nf
         -.drv.url: expected a URL, or a non-empty list of URLs (mirrors,
         - tried in order)\nf.drv.headers.User-Agent: set it with `user_a
         -gent`\nf.drv.headers.A: expected one line\nl.drv.files.\"../x\"
         -: a relative path without empty, `.` or `..` segments\nl.drv.fi
         -les.\"/x\": a relative path without empty, `.` or `..` segments
         -\nl.drv.files.\"a//b\": a relative path without empty, `.` or `
         -..` segments\nl.drv.files: empty: at least one file\nl.drv.file
         -s: \"a\" is a file, so \"a/b\" can't be below it\nl.drv.files.a
         -: invalid type: integer `1`, expected a string\nl.drv.executabl
         -e: \"b\" is not one of the files\na.drv: unknown field `resourc
         -es`, expected one of `script`, `argv`, `base`, `inputs`, `path`
         -, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`, `args`
         -\na.meta: unknown field `salt`, expected one of `resources`, `s
         -tore`, `group`, `trace`, `fork`, `ephemeral`, `hosts`\na.drv.li
         -st_env: invalid type: string \"no\", expected a boolean\na: mis
         -sing field `drv`\na.drv.inputs.i: no node \"nope\"\na.drv.input
         -s.i: \"b\" has no output \"plots\" (it has: out)\na: dependency
         - cycle: a -> c -> a\na.drv: missing field `base`\ndefaults: unk
         -nown field `drv`, expected `meta`\ngraph.sources: invalid type:
         - string \"main.py\", expected a sequence\ngraph.sources: not a 
         -path: \"\"\nlocations.a: no node has this id\nlocations.a: inva
         -lid type: string \"x.py:1\", expected a sequence\n../x: invalid
         - job id (`/`-separated segments of [A-Za-z0-9._+-])\ngraph.xin:
         - expected format version 1\ninvalid JSON: EOF w … [+2415 chars]
      14 -{"run_id":"5f83a143-8e69-4bcd-9c7a-5f5a208fff47","line":2317,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
         -"assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
         -pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
         -0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
         -pt`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`, 
         -`salt`, `list_env`, `secrets`, `args`\na.drv.inputs.i: invalid 
         -label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
         -rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
         -ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
         -uild, nix, reference)"},"old":{"module_name":"xin_graph__format
         -__tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
         -parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
         -rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
         -`, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
         -.inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
         -s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
         -ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
         -gest, literal, netbuild, nix, reference)"}}                    
      15 -{"run_id":"5f83a143-8e69-4bcd-9c7a-5f5a208fff47","line":2336,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -field_tables","metadata":{"source":"xin-graph/src/format.rs","a
         -ssertion_line":2336,"expression":"table.join(\"\\n\")"},"snapsh
         -ot":"build: drv script argv base inputs path outputs env salt l
         -ist_env args | meta resources store group trace fork ephemeral\
         -nfetch: drv url git sha256 unpack strip rev submodules user_age
         -nt headers | meta \ningest: drv path | meta \nliteral: drv file
         -s executable | meta \nnetbuild: drv script argv base inputs pat
         -h oh env salt list_env secrets args | meta resources store grou
         -p trace hosts\nnix: drv flake attr expr inputs | meta \nreferen
         -ce: drv path | meta"},"old":{"module_name":"xin_graph__format__
         -tests","metadata":{},"snapshot":"build: drv script argv base in
         -puts path outputs env salt list_env | meta resources store grou
         -p trace fork ephemeral\nfetch: drv url git sha256 unpack strip 
         -rev submodules user_agent headers | meta \ningest: drv path | m
         -eta \nliteral: drv files executable | meta \nnetbuild: drv scri
         -pt argv base inputs path oh env salt list_env secrets | meta re
         -sources store group trace hosts\nnix: drv flake attr expr input
         -s | meta \nreference: drv path | meta"}}                       
      16 -{"run_id":"5f83a143-8e69-4bcd-9c7a-5f5a208fff47","line":2636,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -errors_name_the_place","metadata":{"source":"xin-graph/src/form
         -at.rs","assertion_line":2636,"expression":"errors.join(\"\\n\")
         -"},"snapshot":"a.drv: unknown field `inptus`, expected one of `
         -script`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `en
         -v`, `salt`, `list_env`, `secrets`, `args`\nf.drv.url: expected 
         -a URL, or a non-empty list of URLs (mirrors, tried in order)\nf
         -.drv.url: expected a URL, or a non-empty list of URLs (mirrors,
         - tried in order)\nf.drv.headers.User-Agent: set it with `user_a
         -gent`\nf.drv.headers.A: expected one line\nl.drv.files.\"../x\"
         -: a relative path without empty, `.` or `..` segments\nl.drv.fi
         -les.\"/x\": a relative path without empty, `.` or `..` segments
         -\nl.drv.files.\"a//b\": a relative path without empty, `.` or `
         -..` segments\nl.drv.files: empty: at least one file\nl.drv.file
         -s: \"a\" is a file, so \"a/b\" can't be below it\nl.drv.files.a
         -: invalid type: integer `1`, expected a string\nl.drv.executabl
         -e: \"b\" is not one of the files\na.drv: unknown field `resourc
         -es`, expected one of `script`, `argv`, `base`, `inputs`, `path`
         -, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`, `args`
         -\na.meta: unknown field `salt`, expected one of `resources`, `s
         -tore`, `group`, `trace`, `fork`, `ephemeral`, `hosts`\na.drv.li
         -st_env: invalid type: string \"no\", expected a boolean\na: mis
         -sing field `drv`\na.drv.inputs.i: no node \"nope\"\na.drv.input
         -s.i: \"b\" has no output \"plots\" (it has: out)\na: dependency
         - cycle: a -> c -> a\na.drv: missing field `base`\ndefaults: unk
         -nown field `drv`, expected `meta`\ngraph.sources: invalid type:
         - string \"main.py\", expected a sequence\ngraph.sources: not a 
         -path: \"\"\nlocations.a: no node has this id\nlocations.a: inva
         -lid type: string \"x.py:1\", expected a sequence\n../x: invalid
         - job id (`/`-separated segments of [A-Za-z0-9._+-])\ngraph.xin:
         - expected format version 1\ninvalid JSON: EOF w … [+2415 chars]
      17 -{"run_id":"d6d01957-5ee2-4ba1-9f04-cf8c98c12ac5","line":2336,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -field_tables","metadata":{"source":"xin-graph/src/format.rs","a
         -ssertion_line":2336,"expression":"table.join(\"\\n\")"},"snapsh
         -ot":"build: drv script argv args base inputs path outputs env s
         -alt list_env | meta resources store group trace fork ephemeral\
         -nfetch: drv url git sha256 unpack strip rev submodules user_age
         -nt headers | meta \ningest: drv path | meta \nliteral: drv file
         -s executable | meta \nnetbuild: drv script argv args base input
         -s path oh env salt list_env secrets | meta resources store grou
         -p trace hosts\nnix: drv flake attr expr inputs | meta \nreferen
         -ce: drv path | meta"},"old":{"module_name":"xin_graph__format__
         -tests","metadata":{},"snapshot":"build: drv script argv base in
         -puts path outputs env salt list_env | meta resources store grou
         -p trace fork ephemeral\nfetch: drv url git sha256 unpack strip 
         -rev submodules user_agent headers | meta \ningest: drv path | m
         -eta \nliteral: drv files executable | meta \nnetbuild: drv scri
         -pt argv base inputs path oh env salt list_env secrets | meta re
         -sources store group trace hosts\nnix: drv flake attr expr input
         -s | meta \nreference: drv path | meta"}}                       
      18 -{"run_id":"d6d01957-5ee2-4ba1-9f04-cf8c98c12ac5","line":2317,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -one_node_alone","metadata":{"source":"xin-graph/src/format.rs",
         -"assertion_line":2317,"expression":"errors.join(\"\\n\")"},"sna
         -pshot":"a//b: invalid job id (`/`-separated segments of [A-Za-z
         -0-9._+-])\na.drv: unknown field `scirpt`, expected one of `scri
         -pt`, `argv`, `args`, `base`, `inputs`, `path`, `outputs`, `oh`,
         - `env`, `salt`, `list_env`, `secrets`\na.drv.inputs.i: invalid 
         -label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: needs exactly one of `u
         -rl` and `git`\nt: `attr` and `expr` are mutually exclusive\nk.k
         -ind: unknown kind \"nope\" (build, fetch, ingest, literal, netb
         -uild, nix, reference)"},"old":{"module_name":"xin_graph__format
         -__tests","metadata":{},"snapshot":"a//b: invalid job id (`/`-se
         -parated segments of [A-Za-z0-9._+-])\na.drv: unknown field `sci
         -rpt`, expected one of `script`, `argv`, `base`, `inputs`, `path
         -`, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`\na.drv
         -.inputs.i: invalid label \"a/b\" ([A-Za-z0-9._-]+)\nf.drv: need
         -s exactly one of `url` and `git`\nt: `attr` and `expr` are mutu
         -ally exclusive\nk.kind: unknown kind \"nope\" (build, fetch, in
         -gest, literal, netbuild, nix, reference)"}}                    
      19 -{"run_id":"d6d01957-5ee2-4ba1-9f04-cf8c98c12ac5","line":2636,"n
         -ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
         -errors_name_the_place","metadata":{"source":"xin-graph/src/form
         -at.rs","assertion_line":2636,"expression":"errors.join(\"\\n\")
         -"},"snapshot":"a.drv: unknown field `inptus`, expected one of `
         -script`, `argv`, `args`, `base`, `inputs`, `path`, `outputs`, `
         -oh`, `env`, `salt`, `list_env`, `secrets`\nf.drv.url: expected 
         -a URL, or a non-empty list of URLs (mirrors, tried in order)\nf
         -.drv.url: expected a URL, or a non-empty list of URLs (mirrors,
         - tried in order)\nf.drv.headers.User-Agent: set it with `user_a
         -gent`\nf.drv.headers.A: expected one line\nl.drv.files.\"../x\"
         -: a relative path without empty, `.` or `..` segments\nl.drv.fi
         -les.\"/x\": a relative path without empty, `.` or `..` segments
         -\nl.drv.files.\"a//b\": a relative path without empty, `.` or `
         -..` segments\nl.drv.files: empty: at least one file\nl.drv.file
         -s: \"a\" is a file, so \"a/b\" can't be below it\nl.drv.files.a
         -: invalid type: integer `1`, expected a string\nl.drv.executabl
         -e: \"b\" is not one of the files\na.drv: unknown field `resourc
         -es`, expected one of `script`, `argv`, `args`, `base`, `inputs`
         -, `path`, `outputs`, `oh`, `env`, `salt`, `list_env`, `secrets`
         -\na.meta: unknown field `salt`, expected one of `resources`, `s
         -tore`, `group`, `trace`, `fork`, `ephemeral`, `hosts`\na.drv.li
         -st_env: invalid type: string \"no\", expected a boolean\na: mis
         -sing field `drv`\na.drv.inputs.i: no node \"nope\"\na.drv.input
         -s.i: \"b\" has no output \"plots\" (it has: out)\na: dependency
         - cycle: a -> c -> a\na.drv: missing field `base`\ndefaults: unk
         -nown field `drv`, expected `meta`\ngraph.sources: invalid type:
         - string \"main.py\", expected a sequence\ngraph.sources: not a 
         -path: \"\"\nlocations.a: no node has this id\nlocations.a: inva
         -lid type: string \"x.py:1\", expected a sequence\n../x: invalid
         - job id (`/`-separated segments of [A-Za-z0-9._+-])\ngraph.xin:
         - expected format version 1\ninvalid JSON: EOF w … [+2415 chars]
  ⎿  Updated xin/xin-graph/src/format.rs +5 -5
      2316          let errors: Vec<String> = errors.into_iter().map(|e|
            e.unwrap_err()).collect();
      2317          insta::assert_snapshot!(errors.join("\n"), @r#"
      2318          a//b: invalid job id (`/`-separated segments of [A-Za
            -z0-9._+-])
      2319 -        a.drv: unknown field `scirpt`, expected one of `scrip
           -t`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`,
           - `salt`, `list_env`, `secrets`                               
      2319 +        a.drv: unknown field `scirpt`, expected one of `scrip
           +t`, `argv`, `args`, `base`, `inputs`, `path`, `outputs`, `oh`
           +, `env`, `salt`, `list_env`, `secrets`                       
      2320          a.drv.inputs.i: invalid label "a/b" ([A-Za-z0-9._-]+)
      2321          f.drv: needs exactly one of `url` and `git`
      2322          t: `attr` and `expr` are mutually exclusive
     ...
      2334              })
      2335              .collect();
      2336          insta::assert_snapshot!(table.join("\n"), @r"
      2337 -        build: drv script argv base inputs path outputs env s
           -alt list_env | meta resources store group trace fork ephemera
           -l                                                            
      2337 +        build: drv script argv args base inputs path outputs 
           +env salt list_env | meta resources store group trace fork eph
           +emeral                                                       
      2338          fetch: drv url git sha256 unpack strip rev submodules
             user_agent headers | meta
      2339          ingest: drv path | meta
      2340          literal: drv files executable | meta
      2341 -        netbuild: drv script argv base inputs path oh env sal
           -t list_env secrets | meta resources store group trace hosts  
      2341 +        netbuild: drv script argv args base inputs path oh en
           +v salt list_env secrets | meta resources store group trace ho
           +sts                                                          
      2342          nix: drv flake attr expr inputs | meta
      2343          reference: drv path | meta
      2344          ");
     ...
      2634              r#"{"xin":1,"stores":[{"name":"l","path":"/a"},{"
            name":"l","path":"/b"}],"nodes":{}}"#;
      2635          errors.push(err(twice));
      2636          insta::assert_snapshot!(errors.join("\n"), @r#"
      2637 -        a.drv: unknown field `inptus`, expected one of `scrip
           -t`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `env`,
           - `salt`, `list_env`, `secrets`                               
      2637 +        a.drv: unknown field `inptus`, expected one of `scrip
           +t`, `argv`, `args`, `base`, `inputs`, `path`, `outputs`, `oh`
           +, `env`, `salt`, `list_env`, `secrets`                       
      2638          f.drv.url: expected a URL, or a non-empty list of URL
            s (mirrors, tried in order)
      2639          f.drv.url: expected a URL, or a non-empty list of URL
            s (mirrors, tried in order)
      2640          f.drv.headers.User-Agent: set it with `user_agent`
     ...
      2646          l.drv.files: "a" is a file, so "a/b" can't be below i
            t
      2647          l.drv.files.a: invalid type: integer `1`, expected a
            string
      2648          l.drv.executable: "b" is not one of the files
      2649 -        a.drv: unknown field `resources`, expected one of `sc
           -ript`, `argv`, `base`, `inputs`, `path`, `outputs`, `oh`, `en
           -v`, `salt`, `list_env`, `secrets`                            
      2649 +        a.drv: unknown field `resources`, expected one of `sc
           +ript`, `argv`, `args`, `base`, `inputs`, `path`, `outputs`, `
           +oh`, `env`, `salt`, `list_env`, `secrets`                    
      2650          a.meta: unknown field `salt`, expected one of `resour
            ces`, `store`, `group`, `trace`, `fork`, `ephemeral`, `hosts`
      2651          a.drv.list_env: invalid type: string "no", expected a
             boolean
      2652          a: missing field `drv`

● Now the two Python-facing tests in program.rs:

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿          FAIL [   0.429s] (3/4) xin-cli::failed a_failed_job_shows_the_
     end_of_its_stderr
       stdout ───
     … +67 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +13 -6
      1380          r#""env": [
      1381              "p_4"
      1382            ]"#,
      1383 -        r#""args": "$in_reads out.txt""#,                    
      1383 +        r#""args": [{"input": "reads"}, "out.txt"]"#,        
      1384          r#"{
      1385              "file": "$in_prelude"
      1386            }"#,
      1387          "cat > /tmp/xin-prelude-1.py <<",
      1388 -        r#"exec $in_builder/bin/python3 /tmp/xin-run.py /tmp/
           -xin-prelude-1.py $in_prelude -- /tmp/xin-script.py $in_reads 
           -out.txt\n"#,                                                 
      1388 +        r#"exec $in_builder/bin/python3 /tmp/xin-run.py /tmp/
           +xin-prelude-1.py $in_prelude -- /tmp/xin-script.py \"$@\"\n"#
           +,                                                            
      1389      ] {
      1390          let flat = |s: &str| s.split_whitespace().collect::<S
            tring>();
      1391          assert!(flat(&graph).contains(&flat(want)), "{want}\n
            {graph}");
     ...
      1650      );
      1651  }
      1652 
      1653 -/// `args=` is a list, one argument per item (D-133): text is
           - quoted for the shell, nodes are                             
      1654 -/// their paths, a list of nodes one argument per path, a t-s
           -tring one argument.                                          
      1653 +/// `args=` is a list, one argument per item (D-133), and so 
           +is the graph's `args` (D-134): text                          
      1654 +/// as it is, nodes as their inputs, a list of nodes one argu
           +ment per path, a t-string one                                
      1655 +/// argument of parts. The script gets them as `"$@"`.       
      1656  #[test]
      1657  fn args_are_one_word_each() {
      1658      let tmp = tempfile::tempdir().unwrap();
     ...
      1672      let o = xin(dir, &["eval"]);
      1673      assert!(o.status.success(), "{}", text(&o));
      1674      let graph = fs::read_to_string(dir.join("xin.json")).unwr
            ap();
      1674 -    let want = r#"exec /bin/sh -e -o pipefail /tmp/xin-script
           -.sh 'a b' '*' '$HOME' 3 $in_reads $in_samples --min='it'\"'\"
           -'s 5' --in=$in_reads ''\n"#;                                 
      1675 -    assert!(graph.contains(want), "{want}\n{graph}");        
      1675 +    let flat = |s: &str| s.split_whitespace().collect::<Strin
           +g>();                                                        
      1676 +    for want in [                                            
      1677 +        r#"exec /bin/sh -e -o pipefail /tmp/xin-script.sh \"$
           +@\"\n"#,                                                     
      1678 +        r#""args": ["a b", "*", "$HOME", "3", {"input": "read
           +s"}, {"input": "samples"},                                   
      1679 +            "--min=it's 5", ["--in=", {"input": "reads"}], ""
           +]"#,                                                         
      1680 +    ] {                                                      
      1681 +        assert!(flat(&graph).contains(&flat(want)), "{want}\n
           +{graph}");                                                   
      1682 +    }                                                        
      1683  }
      1684 
     … +1 line (ctrl+o to expand)
  ⎿  (timeout 10m)

  Ran 1 shell command (ctrl+o to expand)

● Two tests still fail: a_failed_job_shows_the_end_of_its_stderr was already
  broken before my change, since your last commit changed "stderr:" to "stderr,
  complete:". The fork_host_runs_jobs_as_cold failure is mine, and I'm looking
  into why forked jobs lose their arguments. · summary

  Searched for 1 pattern, ran 4 shell commands (ctrl+o to expand)

● The test helper sh() uses /bin/sh -ec instead of the graph's full prefix, so
  split_script never sees a script; I'm switching the two fork tests to the real
  shape. · summary

● Bash(python3 - <<'EOF'
      p='xin-sandbox/tests/build.rs'…)
  ⎿  error: test run failed
             FAIL [   1.502s] (298/301) xin-sandbox::build fork_host_runs_j
     obs_as_cold
     … +2 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/tests/build.rs +19 -5
      69      }
      70  }
      71 
      72 +/// A script's argv as the graph makes it, with arguments (D-13
         +4).                                                            
      73 +fn with_args(script: &str, args: impl IntoIterator<Item = Vec<u
         +8>>) -> Vec<Vec<u8>> {                                         
      74 +    exec::SCRIPT_PREFIX                                        
      75 +        .iter()                                                
      76 +        .map(|p| p.to_vec())                                   
      77 +        .chain([                                               
      78 +            script.as_bytes().to_vec(),                        
      79 +            exec::SCRIPT_FILE.as_bytes().to_vec(),             
      80 +        ])                                                     
      81 +        .chain(args)                                           
      82 +        .collect()                                             
      83 +}                                                              
      84 +                                                               
      85  fn sh(e: &Env, script: &str, inputs: &[(&str, Id)], outputs: &[
          &str]) -> BuildJob {
      86      BuildJob {
      87          base: e.base.into(),
     ...
      1042          let mut job = sh(&e, &fork.script(true), &[], &["out"
            ]);
      1043          job.inputs.insert("py".into(), Input::one(py.clone())
            );
      1044          // D-134: the arguments follow the script's `$0`.
      1032 -        job.argv                                             
      1033 -            .extend([exec::SCRIPT_FILE, "a", "b"].map(|a| a.a
           -s_bytes().to_vec()));                                        
      1045 +        job.argv = with_args(&fork.script(true), [b"a".to_vec
           +(), b"b".to_vec()]);                                         
      1046          job
      1047      };
      1048      let ok = job(
     ...
      1142              name: "reads".into(),
      1143              sub: None,
      1144          }]);
      1133 -        job.argv.push(exec::SCRIPT_FILE.as_bytes().to_vec());
      1134 -        job.argv.extend(reads.resolve(&job.inputs));         
      1135 -        job.argv.push(b"x".to_vec());                        
      1145 +        let args = reads                                     
      1146 +            .resolve(&job.inputs)                            
      1147 +            .into_iter()                                     
      1148 +            .chain([b"x".to_vec()]);                         
      1149 +        job.argv = with_args(&fork.script(true), args);      
      1150          (job, fork)
     … +2 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/failed.rs +3 -1
      26      assert!(!o.status.success(), "{out}");
      27      // All of a short stderr, under its own heading.
      28      assert!(
      29 -        out.contains("stderr:\n          │ cat: can't open 'nop
         -e': No such file or directory\n"),                             
      29 +        out.contains(                                          
      30 +            "stderr, complete:\n          │ cat: can't open 'no
         +pe': No such file or directory\n"                              
      31 +        ),                                                     
      32          "{out}"
      33      );
      34      // The end of a long one, saying it is the end.
  ⎿  (timeout 10m)

  Ran 2 shell commands (ctrl+o to expand)

● The test swaps the script via argv.last_mut(), which is now the last argument.
  The script is at a fixed index:

● Bash(sed -i 's/\*bad\.argv\.last_mut()\.unwrap() =
      /bad.argv[exec::SCRIPT_PREFIX.len()] = /;
      s/\*stuck\.argv\.last_mut()\.unwrap() = /stuck.argv[exec::SCRIPT_PREFIX.…)
  ⎿       Summary [   4.465s] 301 tests run: 301 passed, 2 skipped
  ⎿  Updated xin/xin-sandbox/tests/build.rs +2 -2
      1214      // A failing body: its exit code and traceback, as cold.
      1215      let (mut bad, mut badfork) = job(prelude, reads1);
      1216      badfork.body = Part::Text("x = 1\nraise ValueError('boom'
            )\n".into());
      1217 -    *bad.argv.last_mut().unwrap() = badfork.script(true).into
           -_bytes();                                                    
      1217 +    bad.argv[exec::SCRIPT_PREFIX.len()] = badfork.script(true
           +).into_bytes();                                              
      1218      let o = run_build(&e.store, &e.sup, &bad, &hint(&badfork,
             Some(host.clone()))).unwrap();
      1219      assert_eq!(o.fork.as_deref(), Some("forked"));
      1220      assert_eq!(o.status, Status::Failed(Failure::Exit(1)));
     ...
      1229      let (mut stuck, mut stuckfork) = job(prelude, reads1);
      1230      stuckfork.body =
      1231          Part::Text("import threading\nl = threading.Lock()\nl
            .acquire()\nl.acquire()\n".into());
      1232 -    *stuck.argv.last_mut().unwrap() = stuckfork.script(true).
           -into_bytes();                                                
      1232 +    stuck.argv[exec::SCRIPT_PREFIX.len()] = stuckfork.script(
           +true).into_bytes();                                          
      1233      let o = run_build(
      1234          &e.store,
      1235          &e.sup,
  ⎿  (timeout 10m)

● All 301 tests pass and clippy is clean. Checking whether the Python package
  has its own tests or type checks:

  Listed 1 directory (ctrl+o to expand)

● No Python suite or type checker exists here, so I'm relying on the Rust tests;
  I'll add one that runs a job and confirms "a b", * and $HOME pass through as
  literal words, after finding how other sandbox tests build a base. · summary

  Ran 1 shell command (ctrl+o to expand)

● I'll add a test that runs real jobs (an inline script and a file script) and
  checks each argument arrives exactly as given:

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿       Summary [   0.591s] 1 test run: 1 passed, 303 skipped
  ⎿  Updated xin/xin-cli/tests/program.rs +57
      1682      }
      1683  }
      1684 
      1685 +/// The arguments reach the script as given (D-134): no shell
           + splits, globs or expands them, for                          
      1686 +/// an inline script and for a script file alike.            
      1687 +#[test]                                                      
      1688 +fn args_reach_the_script_as_given() {                        
      1689 +    if !sandbox_tests() {                                    
      1690 +        return;                                              
      1691 +    }                                                        
      1692 +    let tmp = tempfile::tempdir().unwrap();                  
      1693 +    let dir = tmp.path();                                    
      1694 +    let bin = dir.join("base/bin");                          
      1695 +    fs::create_dir_all(&bin).unwrap();                       
      1696 +    fs::copy(                                                
      1697 +        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTR
           +AP"),                                                        
      1698 +        bin.join("busybox"),                                 
      1699 +    )                                                        
      1700 +    .unwrap();                                               
      1701 +    for a in ["sh", "echo", "cat"] {                         
      1702 +        fs_err::os::unix::fs::symlink("busybox", bin.join(a))
           +.unwrap();                                                   
      1703 +    }                                                        
      1704 +    fs::write(                                               
      1705 +        dir.join("each.sh"),                                 
      1706 +        "for a in \"$@\"; do echo \"[$a]\"; done > out.txt\n"
           +,                                                            
      1707 +    )                                                        
      1708 +    .unwrap();                                               
      1709 +    fs::write(dir.join("reads"), "r\n").unwrap();            
      1710 +    fs::write(                                               
      1711 +        dir.join("xinfile.py"),                              
      1712 +        r#"import xin                                        
      1713 +                                                             
      1714 +sh = xin.with_base(xin.ingest("base"))                       
      1715 +reads = xin.ingest("reads")                                  
      1716 +args = ["a b", "*", "$HOME", "it's", reads, t"--in={reads}/x"
           +, ""]                                                        
      1717 +sh.build("inline", script=t'for a in "$@"; do echo "[$a]"; do
           +ne > out.txt', args=args, export=True)                       
      1718 +sh.build("file", script=xin.ingest("each.sh"), args=args, exp
           +ort=True)                                                    
      1719 +"#,                                                          
      1720 +    )                                                        
      1721 +    .unwrap();                                               
     … +23 lines (ctrl+o to expand)

● The test passes. Now the docs: a D-134 entry, D-133's "the graph doesn't
  change" line, the graph-format reference, and Python docstrings that still
  describe args as shell text.

  Ran 3 shell commands (ctrl+o to expand)
● Bash(python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  xin/xin-py/py/xin/_core.py:504:"""One item of `args=` (D-133): one arg
     ument, or one per path for a list or dict of nodes."""
     xin/xin-py/py/xin/_core.py:1887:    """`args=` as given (D-133): a lis
     … +3 lines (ctrl+o to expand)
  ⎿  Updated docs/design.md +27 -2
      3962      the list as an item of its own.
      3963  - **Inputs are named** after the node's job id (its last segm
            ent) for a bare item, after the
      3964    expression in a t-string, as in scripts.
      3965 -- **The graph doesn't change:** the arguments are rendered in
           -to the `script` text (and into                               
      3966 -  `meta.fork.args`, D-91) as before, only quoted.            
      3965 +- ~~**The graph doesn't change:** the arguments are rendered 
           +into the `script` text (and into                             
      3966 +  `meta.fork.args`, D-91) as before, only quoted.~~ Supersede
           +d by D-134: the graph has the list.                          
      3967  - **A t-string or a `str` as `args` is an error** that shows
            the list form. No shell-syntax
      3968    escape hatch: a script that wants `$HOME` or `*` writes the
            m itself.
      3969  - The group (D-53) comes from the items' shapes, as from the
            template's before.
      3970 
      3971 +**D-134. A build's arguments are a list in the graph and in t
           +he recipe** (implemented:                                    
      3972 +`render_args` in `xin-py/py/xin/_core.py`, `parse_args` in `x
           +in-graph/src/format.rs`,                                     
      3973 +`Arg`/`split_script` in `xin-sandbox/src/exec.rs`; tests `arg
           +s_are_one_word_each`,                                        
      3974 +`args_reach_the_script_as_given`, `fork_host_runs_jobs_as_col
           +d`; amends D-133 and D-91).                                  
      3975 +D-133 made `args=` a list, but the program still rendered it 
           +into shell text appended to the                              
      3976 +script, so the list was gone by the graph: `xin job show` cou
           +ldn't say what the arguments were,                           
      3977 +a fork host expanded them with a shell again (`meta.fork.args
           +`), and the script text differed                             
      3978 +per job by its arguments.                                    
      3979 +- **Graph:** a build's `drv.args` is a list, one item per arg
           +ument: text as it is;                                        
      3980 +  `{"input": <name>}` (and `"path"`: a path inside it), the p
           +aths of one of the job's inputs, one                         
      3981 +  argument per path; or a list of those parts, joined into on
           +e argument (its inputs one path                              
      3982 +  each). `meta.fork.args` is gone: a job with a prelude has `
           +drv.args` like any other.                                    
      3983 +- **Recipe:** the arguments are resolved into `argv` when the
           + inputs are known, each input as                             
      3984 +  the path the job sees (`$in_<name>`'s): a script with argum
           +ents is `/bin/sh -e -o pipefail -c                           
      3985 +  <script> /etc/xin/script <arg>…`. `$0` is the file the exec
           +utor runs the script from (D-71),                            
      3986 +  so `-c` and the file mean the same, and the script reads th
           +e arguments as `"$@"`. No new                                
      3987 +  field: the recipe's shape is the same, and a script without
           + arguments keeps its argv (and                               
      3988 +  IH). A command (`argv=`) gets them appended.               
      3989 +- **The program** writes the launcher line with `"$@"` (`exec
           + $in_builder/bin/python3 $in_script                          
      3990 +  "$@"`), so it is the same text for all jobs of one definiti
           +on. `{x:env}` in an argument is                              
      3991 +  its value, `{x:labels}` the labels' text: nothing is left f
           +or a shell to expand.                                        
      3992 +- **A fork host** gets the arguments as a list and appends th
           +em to the body's path; only that                             
      3993 +  path (`$in_script`, `/tmp/xin-script.py`) is still expanded
           + by the base's shell.                                        
      3994 +- Jobs with `args=` get a new IH once (the arguments moved fr
           +om the script into argv).                                    
      3995 +                                                             
      3996  ## 9. Parked topics
      3997  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
      3998 
  ⎿  Updated docs/content/reference/graph-format.md +2 -1
      250  | Field | | |
      251  |---|---|---|
      252  | `script` *or* `argv` | required | `script` runs as `/bin/sh
           -e -o pipefail -c <script>` (D-58); `argv` is the command as a
            list |
      253 +| `args` | optional | the arguments, a list (D-134): `"text"` 
          +as it is; `{"input": <name>}` (with `"path": "x.txt"`, a path 
          +inside it): the paths of one of the job's inputs, an argument 
          +per path; or a list of those, joined into one argument. A `scr
          +ipt` gets them as `"$@"` (`$0` is `/etc/xin/script`); an `argv
          +` has them appended |                                         
      254  | `base` | required | the base environment: provides `/bin/sh`
            and the tail of `PATH` (D-16). Every build names its own: the
           re is no graph-wide default, so a library's jobs can't get ano
           ther base than the one they were written for |
      255  | `inputs` | optional | name → reference, list of references,
           or labelled object of references |
      256  | `list_env` | optional | `false`: lists and labelled objects
           of inputs only in `$XIN_INPUTS`, not in `$in_<name>` (for list
           s too big for the environment, D-71). Part of the recipe |
     ...
      269  | `trace` | optional | `true`: record which input objects the
           job uses and which files it opens (D-57), shown by `xin job ac
           cessed <job>`. A job already built runs once more to get a tra
           ce |
      270  | `hosts` | optional | a netbuild's servers, `["example.org"]`
            (not for a build): it waits for them as a fetch does, one fet
           ch or netbuild per server at a time unless the top-level `fetc
           h.hosts` allows more (D-121) |
      271  | `ephemeral` | optional | `true` (not for a netbuild): no sna
           pshot keeps the outputs in `xin store gc` unless the result vi
           ew links them; once they are collected, a build counts the job
            as cached and runs it again only when a job that uses it has
           to run (D-115) |
      271 -| `fork` | optional | the parts of a job with a prelude, so th
          -at it can run in a fork host (D-91): `{"host": <id>, "lang": "
          -python", "interpreter": <shell path>, "prelude": [part, …], "b
          -ody": part, "args": <shell text>, "inputs": [<the prelude's in
          -puts>], "env": [<the prelude's variables>]}`, where a part is 
          -`{"text": <code>}` or `{"file": <shell path, e.g. "$in_lib">}`
          -. Written by `builder.prelude(…)`. The script rendered from it
          - must be byte-identical to `drv.script` (an error otherwise); 
          -the host id can't be a job's. Not for a netbuild. Whenever a h
          -ost isn't used, the job runs cold, with the same meaning |    
      272 +| `fork` | optional | the parts of a job with a prelude, so th
          +at it can run in a fork host (D-91): `{"host": <id>, "lang": "
          +python", "interpreter": <shell path>, "prelude": [part, …], "b
          +ody": part, "inputs": [<the prelude's inputs>], "env": [<the p
          +relude's variables>]}`, where a part is `{"text": <code>}` or 
          +`{"file": <shell path, e.g. "$in_lib">}`. Written by `builder.
          +prelude(…)`. The script rendered from it (its body followed by
          + `"$@"` when the job has `args`) must be byte-identical to `dr
          +v.script` (an error otherwise); the host id can't be a job's. 
          +Not for a netbuild. Whenever a host isn't used, the job runs c
          +old, with the same meaning |                                  
      273 
      274  **Resources and parallel builds (D-46).** Builds run in parall
           el within a budget: the CPUs
      275  xin may use and 90% of the memory available at the start (`xin
            build -j N --memory 16G`
  ⎿  Updated docs/content/reference/job-environment.md +5 -2
      12  | Declared as | Runs |
      13  |---|---|
      14  | `script=` (shell) | `/bin/sh -e -o pipefail -c <script>` |
      15 -| `script=` a file | `/bin/sh -e -o pipefail <file> <args>` |  
      16 -| a builder's `script=` | `<interpreter> <script file> <args>` 
         -|                                                              
      15 +| `script=` a file | `/bin/sh -e -o pipefail <file> "$@"` |    
      16 +| a builder's `script=` | `<interpreter> <script file> "$@"` | 
      17 +                                                               
      18 +`args=` are the script's arguments, `"$@"`: each item one argum
         +ent, as it is (nothing splits,                                 
      19 +globs or expands them), a node as its path.                    
      20  | `argv=` | the list, as it is |
      21 
      22  The working directory is the first output's directory, empty at
           the start.
  ⎿  Updated xin/xin-py/py/xin/__init__.py +3 -3
      457      The job runs in its first output's directory; awk's braces
            are written `{{ }}`.
      458      A plain string is used as written: nothing substituted, in
           dentation kept (inputs then come
      459      in through `inputs=`, as `$in_<name>`). `script` may also
           be a file (a node: `xin.ingest("scripts/prep.sh")`), run as
      460 -    `/bin/sh -e -o pipefail <file> <args>`; nothing is substit
          -uted in it. `args` is a list, one                             
      461 -    item per argument (`[reads, "out.txt", t"--min={cutoff}"]`
          -), appended to the command: text is                           
      462 -    quoted (no globbing or splitting), a node is its path, a l
          -ist of nodes one argument per path. Scripts in other languages
          -:                                                             
      460 +    `/bin/sh -e -o pipefail <file> "$@"`; nothing is substitut
          +ed in it. `args` is a list, one                               
      461 +    item per argument (`[reads, "out.txt", t"--min={cutoff}"]`
          +), the script's `"$@"`: text as it is                         
      462 +    (no shell splits, globs or expands it), a node its path, a
          + list of nodes one argument per path. Scripts in other languag
          +es:                                                           
      463      `python.builder("bin/python3").build(…)` (`Builder`).
      464      A script longer than 1 KiB (as rendered) is kept once, as
           a literal node
      465      (`xin-scripts/<hash>`), and run as a file: jobs whose scri
           pts are the same text share it.
  ⎿  Updated xin/xin-py/py/xin/_core.py +1 -1
      600          takes. (A `with_base` builder runs shell scripts, or `
           argv`, exactly as `xin.build`.)
      601 
      602          `script` is a t-string in the language, or a file (a n
           ode such as
      603 -        `xin.ingest("scripts/qc.py")`), run as `<interpreter> 
          -<file> <args>`. In a t-string, a                              
      603 +        `xin.ingest("scripts/qc.py")`), run as `<interpreter> 
          +<file> "$@"`. In a t-string, a                                
      604          node becomes an expression of the language for its pat
           h, read from
      605          `/etc/xin/inputs.json`: `open({table})` in Python, `re
           adLines({table})` in R (which needs
      606          `jsonlite`); a list a list, a dict a label → path mapp
           ing. Other values are inserted as

● Rebuilding, regenerating the reference pages, then the full check (fmt, tests,
  clippy):

● Bash(nix develop -c bash -c 'cd xin && cargo fmt && cargo build 2>&1 | tail -1
      && cd .. && python3 docs/gen_reference.py xin/target_claude/debug/xin
      2>&1 | tail -2;…)
  ⎿      Finished `dev` profile [unoptimized + debuginfo] target(s) in 2.22
     s
     wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     … +20 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/python-api.md +4 -4
      250  The job runs in its first output's directory; awk's braces are
            written `{{ }}`.
      251  A plain string is used as written: nothing substituted, indent
           ation kept (inputs then come
      252  in through `inputs=`, as `$in_<name>`). `script` may also be a
            file (a node: `xin.ingest("scripts/prep.sh")`), run as
      253 -`/bin/sh -e -o pipefail <file> <args>`; nothing is substituted
          - in it. `args` is a list, one                                 
      254 -item per argument (`[reads, "out.txt", t"--min={cutoff}"]`), a
          -ppended to the command: text is                               
      255 -quoted (no globbing or splitting), a node is its path, a list 
          -of nodes one argument per path. Scripts in other languages:   
      253 +`/bin/sh -e -o pipefail <file> "$@"`; nothing is substituted i
          +n it. `args` is a list, one                                   
      254 +item per argument (`[reads, "out.txt", t"--min={cutoff}"]`), t
          +he script's `"$@"`: text as it is                             
      255 +(no shell splits, globs or expands it), a node its path, a lis
          +t of nodes one argument per path. Scripts in other languages: 
      256  `python.builder("bin/python3").build(…)` (`Builder`).
      257  A script longer than 1 KiB (as rendered) is kept once, as a li
           teral node
      258  (`xin-scripts/<hash>`), and run as a file: jobs whose scripts
           are the same text share it.
     ...
      651  takes. (A `with_base` builder runs shell scripts, or `argv`, e
           xactly as `xin.build`.)
      652 
      653  `script` is a t-string in the language, or a file (a node such
            as
      654 -`xin.ingest("scripts/qc.py")`), run as `<interpreter> <file> <
          -args>`. In a t-string, a                                      
      654 +`xin.ingest("scripts/qc.py")`), run as `<interpreter> <file> "
          +$@"`. In a t-string, a                                        
      655  node becomes an expression of the language for its path, read
           from
      656  `/etc/xin/inputs.json`: `open({table})` in Python, `readLines(
           {table})` in R (which needs
      657  `jsonlite`); a list a list, a dict a label → path mapping. Oth
           er values are inserted as
  ⎿  (timeout 10m)

● Everything is green: 302 tests and clippy. Committing the args change on its
  own before starting on show:

  Ran 1 shell command (ctrl+o to expand)

● Args are committed. Now job show. First, the helpers it needs: object and
  recipe paths in the store, where exports live in a snapshot, and how log.rs
  formats usage.

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● The snapshot keeps its graph as an object, so exports can come from there.
  Checking the Graph type and recipe_path visibility:

  Ran 2 shell commands (ctrl+o to expand)

● I'm structuring show to gather all the data first, then render it as text or
  JSON, with paths shown relative to the current directory and exports taken
  from the snapshot's graph. · summary

  Ran 1 shell command (ctrl+o to expand)

● Refactoring usage_detail into labelled parts first:

● Bash(python3 - <<'EOF'
      p='xin-cli/src/log.rs'…)
  ⎿  xin-store/src/store.rs:1043:    pub fn exec_records(&self, ih: &Id) ->
      Result<Vec<(String, Value)>> {
  ⎿  Updated xin/xin-cli/src/log.rs +28 -15
      293      }
      294  }
      295 
      296 -/// Everything measured about a run, in one line (`xin job sho
          -w`, `xin job log --run`).                                     
      297 -pub(crate) fn usage_detail(rec: &BTreeMap<String, Value>) -> O
          -ption<String> {                                               
      296 +/// Everything measured about a run, labelled (`xin job show`,
          + one per line; `--json`).                                     
      297 +pub(crate) fn usage_parts(rec: &BTreeMap<String, Value>) -> Op
          +tion<Vec<(&'static str, String)>> {                           
      298      let (u, s) = (used(rec, "cpu_user_us")?, used(rec, "cpu_sy
           stem_us")?);
      299 -    let mut parts = vec![format!(                             
      300 -        "cpu {} (user {}, system {})",                        
      301 -        secs(u + s),                                          
      302 -        secs(u),                                              
      303 -        secs(s)                                               
      299 +    let mut parts = vec![(                                    
      300 +        "cpu",                                                
      301 +        format!("{} (user {}, system {})", secs(u + s), secs(u
          +), secs(s)),                                                  
      302      )];
      303      if let Some(m) = used(rec, "memory_peak_bytes") {
      304          let requested = match rec.get("resources") {
     ...
      314          let of = requested
      315              .map(|q| format!(" of {} reserved", crate::util::h
           uman(q)))
      316              .unwrap_or_default();
      319 -        parts.push(format!("peak memory {}{of}", crate::util::
          -human(m)));                                                   
      317 +        parts.push(("memory", format!("{} peak{of}", crate::ut
          +il::human(m))));                                              
      318      }
      319      if let (Some(r), Some(w)) = (used(rec, "read_bytes"), used
           (rec, "write_bytes")) {
      322 -        parts.push(format!(                                   
      323 -            "read {}, wrote {}",                              
      324 -            crate::util::human(r),                            
      325 -            crate::util::human(w)                             
      320 +        parts.push((                                          
      321 +            "io",                                             
      322 +            format!(                                          
      323 +                "read {}, wrote {}",                          
      324 +                crate::util::human(r),                        
      325 +                crate::util::human(w)                         
      326 +            ),                                                
      327          ));
      328      }
      329      if let Some(p) = used(rec, "pids_peak") {
     … +26 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-store/src/shared.rs +1 -1
      418      }
      419 
      420      /// Where the recipe of `ih` is (`d/`).
      421 -    pub(crate) fn recipe_path(&self, ih: &Id) -> std::path::Pa
          -thBuf {                                                       
      421 +    pub fn recipe_path(&self, ih: &Id) -> std::path::PathBuf {
      422          self.root()
      423              .join("d")
      424              .join(format!("{}.json", ih.digest.sharded_path())
           )

  Searched for 2 patterns (ctrl+o to expand)

● Now the rewrite of show and show_hosts in job.rs:

● Bash(python3 - <<'EOF'
      p='xin-cli/src/job.rs'…)
  ⎿  302:fn the_recipe(store: &Store, j: &Entry, job: &str) -> Res<(Id, Bui
     ldJob)> {
     322:pub(crate) fn kept_dir(store: &Store, rel: &str) -> String {
  ⎿  1 file changed (binary, mode only or too large to show)
     xin/xin-cli/src/job.rs

● Bash(cd /project/xin && nix develop -c bash -c 'cd xin && cargo fmt && cargo
      build 2>&1 | grep -E "^(error|warning)" -A12 | head -80' 2>&1 | grep -v
      dirty)
  ⎿  Updated xin/xin-cli/src/job.rs +24 -6
      568                      Input::One(r) => shown(r).json(),
      569                      Input::List(rs) => Value::Array(rs.iter().
           map(|r| shown(r).json()).collect()),
      570                      Input::Labelled(m) => Value::Object(
      571 -                        m.iter().map(|(l, r)| (l.clone(), show
          -n(r).json())).collect(),                                      
      571 +                        m.iter()                              
      572 +                            .map(|(l, r)| (l.clone(), shown(r)
          +.json()))                                                     
      573 +                            .collect(),                       
      574                      ),
      575                  };
      576                  (n.clone(), v)
     ...
      684              ""
      685          };
      686          match input {
      685 -            Input::One(r) => col.line("inputs", &format!("{n:<
          -width$}  {}{on_path}", shown(r).text())),                     
      687 +            Input::One(r) => col.line(                        
      688 +                "inputs",                                     
      689 +                &format!("{n:<width$}  {}{on_path}", shown(r).
          +text()),                                                      
      690 +            ),                                                
      691              Input::List(rs) => {
      687 -                col.line("inputs", &format!("{n:<width$}  (a l
          -ist of {}){on_path}", rs.len()));                             
      692 +                col.line(                                     
      693 +                    "inputs",                                 
      694 +                    &format!("{n:<width$}  (a list of {}){on_p
          +ath}", rs.len()),                                             
      695 +                );                                            
      696                  for r in rs {
      697                      col.line("", &format!("  {}", shown(r).tex
           t()));
      698                  }
      699              }
      700              Input::Labelled(m) => {
      693 -                col.line("inputs", &format!("{n:<width$}  (lab
          -elled, {}){on_path}", m.len()));                              
      701 +                col.line(                                     
      702 +                    "inputs",                                 
      703 +                    &format!("{n:<width$}  (labelled, {}){on_p
          +ath}", m.len()),                                              
      704 +                );                                            
      705                  for (l, r) in m {
      706                      col.line("", &format!("  {l}: {}", shown(r
           ).text()));
      707                  }
     ...
      787          }
      788          (None, _) => println!(
      789              "command  {}",
     … +20 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

● It compiles. Trying it on example 08 (count with a file script and args, deep
  inline, sizes with labelled inputs):

  Ran 1 shell command (ctrl+o to expand)

● Mostly right, but count's script file wasn't recognized: the first $in_ word
  on the launcher line is the interpreter ($in_builder/bin/python3), not the
  script. The script is the last one:

  Ran 1 shell command (ctrl+o to expand)

● That's right now. Running the full suite to find tests that pin the old show
  text:

  Ran 1 shell command (ctrl+o to expand)

● All pass, which means very little pins show's output. Checking what the
  existing tests cover:

  Ran 2 shell commands (ctrl+o to expand)

● Only two weak assertions touch show. I'll add a test that pins the new layout
  and --json:

  Searched for 1 pattern (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿  Updated xin/xin-cli/tests/program.rs +149
      1739      }
      1740  }
      1741 
      1742 +/// `xin job show`: what a job is, top to bottom (exports, re
           +cipe, base, inputs by job and store                          
      1743 +/// path, arguments, outputs, its run and what it used, its s
           +cript file), without hints; and                              
      1744 +/// all of it as JSON.                                       
      1745 +#[test]                                                      
      1746 +fn job_show_says_what_a_job_is() {                           
      1747 +    if !sandbox_tests() {                                    
      1748 +        return;                                              
      1749 +    }                                                        
      1750 +    let tmp = tempfile::tempdir().unwrap();                  
      1751 +    let dir = tmp.path();                                    
      1752 +    let bin = dir.join("base/bin");                          
      1753 +    fs::create_dir_all(&bin).unwrap();                       
      1754 +    fs::copy(                                                
      1755 +        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTR
           +AP"),                                                        
      1756 +        bin.join("busybox"),                                 
      1757 +    )                                                        
      1758 +    .unwrap();                                               
      1759 +    for a in ["sh", "cat"] {                                 
      1760 +        fs_err::os::unix::fs::symlink("busybox", bin.join(a))
           +.unwrap();                                                   
      1761 +    }                                                        
      1762 +    fs::write(dir.join("copy.sh"), "cat \"$1\" > \"$2\"\n").u
           +nwrap();                                                     
      1763 +    fs::write(dir.join("reads"), "r\n").unwrap();            
      1764 +    fs::write(                                               
      1765 +        dir.join("xinfile.py"),                              
      1766 +        r#"import xin                                        
      1767 +                                                             
      1768 +sh = xin.with_base(xin.ingest("base"))                       
      1769 +reads = xin.ingest("reads")                                  
      1770 +sh.build("copy", script=xin.ingest("copy.sh"), args=[reads, "
           +out.txt"], env={"MODE": "fast"}, export=True)                
      1771 +"#,                                                          
      1772 +    )                                                        
      1773 +    .unwrap();                                               
      1774 +    let o = xin(dir, &["build"]);                            
      1775 +    assert!(o.status.success(), "{}", text(&o));             
      1776 +                                                             
      1777 +    let o = xin(dir, &["job", "show", "copy"]);              
      1778 +    let out = String::from_utf8_lossy(&o.stdout).into_owned()
           +;                                                            
     … +115 lines (ctrl+o to expand)

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin/xin && python3 - <<'EOF'
      p='xin-cli/tests/program.rs'…)
  ⎿      thread 'job_show_says_what_a_job_is' (134100) panicked at xin-cli/
     tests/program.rs:1811:5:
         job      copy
     … +24 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +1
      1841          "exec /bin/sh -e -o pipefail $in_copy_sh \"$@\"\n"
      1842      );
      1843 
      1844 +    use xin_store::Value;                                    
      1845      let o = xin(dir, &["job", "show", "copy", "--json"]);
      1846      assert!(o.status.success(), "{}", text(&o));
      1847      let Value::Object(m) = Value::decode_lenient(&o.stdout).u
            nwrap() else {

● The output is right. My test guessed the input name wrong: it's script, not
  copy_sh. Fixing the assertions:

  Ran 1 shell command (ctrl+o to expand)

● cargo fmt reflowed the lines my replacement was matching, so I'm re-reading
  the current text and fixing the clippy warning about the unnecessary guard. 
  · summary
  Ran 1 shell command (ctrl+o to expand)

● Bash(sed -i '1812s|out.contains("\\n         reads   reads
      .xin/store/o/")|line("inputs").starts_with("inputs   reads   reads
      .xin/store/o/")|; 1816s|line("inputs"…)
  ⎿      );
         assert!(
             line("inputs").starts_with("inputs   reads   reads  .xin/store
     … +8 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +3 -3
      1809          "{out}"
      1810      );
      1811      assert!(
      1812 -        out.contains("\n         reads   reads  .xin/store/o/
           -"),                                                          
      1812 +        line("inputs").starts_with("inputs   reads   reads  .
           +xin/store/o/"),                                              
      1813          "{out}"
      1814      );
      1815      assert!(
      1816 -        line("inputs").starts_with("inputs   copy_sh  copy.sh
           -  .xin/store/o/"),                                           
      1816 +        out.contains("\n         script  copy.sh  .xin/store/
           +o/"),                                                        
      1817          "{out}"
      1818      );
      1819      assert!(
     ...
      1838      let o = xin(dir, &["job", "show", "copy", "--script"]);
      1839      assert_eq!(
      1840          String::from_utf8_lossy(&o.stdout),
      1841 -        "exec /bin/sh -e -o pipefail $in_copy_sh \"$@\"\n"   
      1841 +        "exec /bin/sh -e -o pipefail $in_script \"$@\"\n"    
      1842      );
      1843 
      1844      use xin_store::Value;
  ⎿  Updated xin/xin-cli/src/job.rs +1 -1
      712      let mut col = Column::new();
      713      for a in &args {
      714          match &a.input {
      715 -            Some((name, r, value)) if a.value.len() > 0 => {  
      715 +            Some((name, r, value)) => {                       
      716                  let text = if *value == r.path.display().to_st
           ring() {
      717                      shown_path(&r.path, "")
      718                  } else {
  ⎿  (timeout 10m)

● 303 tests pass and clippy is clean. Quick look at a failed job, which no
  example covered yet:

  Ran 3 shell commands (ctrl+o to expand)

● Good. Last: docs that show old job show output, then regenerate the reference
  pages and commit.

  Ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     /content/reference/python-api.md
     docs/content/how-to/debug-failed-job.md        |   3 +-
     … +8 lines (ctrl+o to expand)
  ⎿  Updated docs/content/tutorials/history-and-failures.md +9 -6
      139  cat: ../../08/088e2facb9ee…/size.tsv: No such file or director
           y
      140  ```
      141 
      142 -What the job is: its inputs, and its script as it ran, with `{
          -sizes}` turned into `$in_sizes`:                              
      142 +What the job is: its inputs (by job, and where they are in the
          + store), what its run used,                                   
      143 +what the failed run left, and its script as it ran, with `{siz
          +es}` turned into `$in_sizes`:                                 
      144 
      145  ```console
      146  $ xin job show report
      147  job      report
      148  state    failed: exit code 1  (snapshot e45bccee)
      148 -ih       ih_2fc9a94538ab                                      
      149 +ih       ih_2fc9a94538ab…                                     
      150 +recipe   .xin/store/d/2f/2fc9a94538ab….json                   
      151 +base     base  /nix/store/658yx7hcmhshn6ip6c9cgfxfj9fiy3zq-bas
          +e                                                             
      152 +inputs   means  means  .xin/store/o/e2/e29be97667bb…          
      153 +         sizes  sizes  .xin/store/o/08/088e2facb9ee…          
      154  outputs  out  -
      150 -base     /nix/store/658yx7hcmhshn6ip6c9cgfxfj9fiy3zq-base     
      151 -inputs   means  means  oh_e29be97667bb                        
      152 -         sizes  sizes  oh_088e2facb9ee                        
      155  …
      154 -script   (/bin/sh -e -o pipefail; `xin job show 'report' --scr
          -ipt` prints only this)                                        
      156 +failed   .xin/store/failed/2fc9a945/…/                        
      157 +script   /bin/sh -e -o pipefail -c                            
      158    echo '# Group sizes' > report.md
      159    cat $in_sizes/size.tsv >> report.md
      160    echo '# Mean weight' >> report.md
  ⎿  Updated docs/content/how-to/debug-failed-job.md +2 -1
      41  ## See what the job was given
      42 
      43  ```console
      44 -$ xin job show report           # state, inputs, base, script  
      44 +$ xin job show report           # state, inputs and outputs in 
         +the store, args, its run, script                               
      45  $ xin job show report --script  # the script as it ran, inputs
          filled in
      46 +$ xin job show report --json    # all of it, for jq            
      47  ```
      48 
      49  ## Open a shell in its sandbox
  ⎿  Updated docs/content/reference/cli.md +8 -2
      300  ```text
      301  What a job is and what happened to it, and its script.
      302 
      303 -State, outputs, base, inputs (by job), env, its latest run, an
          -d its script.                                                 
      303 +State, exports, recipe, base, inputs (by job), arguments, env,
          + outputs, its latest run and what it                          
      304 +used, and its script. Objects are shown as paths into the stor
          +e. `xin job log <job> --list` lists                           
      305 +all runs.                                                     
      306 
      307  Usage: xin job show [OPTIONS] <JOB>
      308 
     ...
      327            [possible values: auto, always, never]
      328 
      329        --script
      328 -          Print only the script (or command), e.g. to pipe it 
          -somewhere                                                     
      330 +          Print only the script (or command) as it runs, e.g. 
          +to pipe it somewhere. For a script                            
      331 +          file, the line that runs it                         
      332 
      333 +      --json                                                  
      334 +          Print it all as JSON: full ids, absolute paths, the 
          +latest run's record as stored                                 
      335 +                                                              
      336        --no-status
      337            No status line at the bottom of the terminal (`build
           `, `watch`)
      338 

  Ran 1 shell command (ctrl+o to expand)

● I did both, args first and then show, as two jj commits. All 303 tests pass
  and clippy is clean.

  1. Args are now a list in the graph (D-134)

  You were right: the list stopped at the Python layer. render_args turned it
  back into one quoted shell string appended to the script, and D-133 said so
  ("the graph doesn't change").

  - Graph: build nodes have drv.args, a list. Each item is plain text, {"input":
    name} (optionally with "path" for a path inside it), or a list of those
    joined into one argument. A list input expands to one argument per path.
  - Recipe: the items become real argv entries: /bin/sh -e -o pipefail -c 
    <script> /etc/xin/script <arg>…. The script reads them as "$@". $0 is the
    same file the executor already runs scripts from, so -c and the file mean
    the same thing. The recipe format didn't change, and jobs without args keep
    their ih.
  - Fork hosts: they get the list directly. Only the body's path is still
    expanded by a shell. meta.fork.args is gone.
  - Cost: jobs that use args= get a new ih and rebuild once. In example 08 they
    rebuilt with identical outputs.
  - New test: args_reach_the_script_as_given runs an inline script and a file
    script and checks that "a b", *, $HOME, it's and "" arrive exactly as given.
  - Docs: I added D-134 to design.md, struck through D-133's "graph doesn't
    change", and updated the graph-format and job-environment references.

  2. xin job show

  job      copy
  state    built  (snapshot 1457c284)
  exports  default
  ih       ih_a4bdd736…(full)
  recipe   .xin/store/d/a4/a4bdd736….json
  base     base  .xin/store/o/0a/0aaf5504…
  inputs   reads   reads  .xin/store/o/e4/e451dfa5…
           script  copy.sh  .xin/store/o/70/70b3e78d…
  args     .xin/store/o/e4/e451dfa5…  (reads)
           out.txt
  env      MODE=fast
  outputs  out  .xin/store/o/9b/9b234b0f…
  ran      2026-12-17 12:44:47 UTC, 0.0s, ok  (run 1 of 1)
  used     cpu        0.0s (user 0.0s, system 0.0s)
           memory     1.4 MiB peak
           io         read 0 B, wrote 0 B
           processes  4 at most
  script   copy.sh  .xin/store/o/70/70b3e78d…

  - Paths: store paths are relative to the current directory when inside it, and
    links on a terminal. Inputs from Nix also show which job made them (e.g.
    tools/python), and inputs on PATH are marked.
  - Script: inline scripts are printed under /bin/sh -e -o pipefail -c. Long
    inline scripts, which are stored as a literal, are printed as text too.
    --script still prints the line that actually runs, which for a file script
    is the launcher line.
  - No hints: the xin job … suggestions are gone from the output; --help
    mentions job log --list.
  - --json: full ids, absolute paths, inputs with ref, path and job, args with
    the input they came from, outputs, the run count, the latest run record as
    stored, and the argv. Fork hosts get the same treatment.
  - New test: job_show_says_what_a_job_is pins the order, the lines, the absence
    of hints, and the JSON fields.

  Things to know

  - Fixed someone else's failing test: a_failed_job_shows_the_end_of_its_stderr
    was already failing before I started. It still expected stderr: after your
    "improved styling of FAILED message" commit, so I updated it to stderr, 
    complete:.
  - job log --run N changed slightly. Its usage line now uses the same labels as
    show ("memory 5.8 MiB peak", "io read …"), so the two commands match.
  - Recognizing a file script is inferred. show reads it off the launcher line
    (exec … $in_<name> "$@"). That's fine for what the Python side writes, but
    it isn't recorded explicitly anywhere.
  - Outputs in an attached store point to the wrong place. For a job with
    meta.store set, output paths still point into the project store; the store
    line names the other store. Fixing that means opening the project's stores,
    which show doesn't do yet.

✻ Brewed for 13m 58s · done 1:45 PM

※ recap: You asked for a cleaner `xin job show`. Both parts are done and committed: args are now a real list in the graph and recipe, and `show` has the new layout plus `--json`. Next, review the two commits and decide whether outputs in an attached store need fixing.

❯ but it points to the symlink stub anyway, so I think that's fine.             

● Then there's nothing to change: the path in the project store follows the
  symlink to the attached store, so the outputs line already leads to the right
  place. Both commits stand as they are.

✻ Sautéed for 2s · done 1:59 PM