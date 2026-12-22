 ▐▛███▛█   Claude Code v2.1.334
▝▜██████▀  Opus 5.5 · Claude Pro
 ▝▝   ▝▝   /project


❯ why is xin.here under 'structure' when it produces nix nodes? Or does it not  
  produce nix nodes? why can I go {xin.here("subfile")} in a script then. And,  
  given a file it's not storing under the name inside the node, even when I go  
  xin.ingest(id, xin.here("path.py"))                                           

  Ran 6 shell commands (ctrl+o to expand)

● I'm checking how a t-string renders a Here, and how an ingested single file is
  named in the store.

  Ran 1 shell command (ctrl+o to expand)

● xin.here doesn't make a node at all, of any kind. Your three observations come
  from that.

  1. What xin.here returns. xin.here("x") returns a Here
  (xin/xin-py/py/xin/_core.py:372), which is just a path. In a project file it
  is the path relative to the project root (lib/x). In code loaded from a node
  it is a path inside that node's output. Nodes only appear when you pass it to
  xin.ingest or xin.reference:
  - In a project file: they make their usual ingest or reference node.
  - In code from a node: they make no new node. You get node / "x", a SubPath of
    the node the code came from.

  So it was put under "Structure", next to xin.use, because it's about where
  library code finds its own files. Its real job, though, is giving ingest and
  reference a path. It would fit better in the data section beside them, or at
  least that section should say "this is not a node".

  2. Why {xin.here("subfile")} works in a script. It works by accident, and it's
  a footgun. In _pieces (xin/xin-py/py/xin/_write.py:101-111), only Node,
  Output and SubPath are kept as paths for the job to fill in. A Here falls
  through to the generic format(v) branch, which calls __str__, which is
  __fspath__:
  - In a project file: the script silently gets the plain text lib/subfile. That
    is not an input, so the job doesn't receive the file, and as far as I know
    the project isn't visible inside the sandbox. The path leads nowhere.
  - In code from a node: __fspath__ raises an error.

  This should be an error, as it already is for Code and Secret, along the lines
  of "{xin.here(...)} is a path, not a node: use {xin.ingest(xin.here(...))}".
  I can make that change if you want.

  3. Why the ingested file loses its name. xin addresses outputs by their
  content. Ingesting a single file makes an object whose content is that file,
  stored at o/<sh>/<hash>. The name path.py isn't part of the content, so {node}
  in a script expands to the bare object path. Using xin.here doesn't change
  this; it only decides which file gets ingested. Two ways to keep the name:
  - Ingest the directory and point into it: lib = xin.ingest(xin.here()), then
    use {lib / "path.py"} in the script. The file sits inside a directory
    object, so its name is kept. Code fetched from a node already behaves this
    way, because there xin.here("path.py") gives node / "path.py".
  - Give it a name in the job: let the build put it where it wants. Or, for a
    small text file, make it a xin.literal(..., filename="path.py"), which does
    keep a name.

  If losing the name surprises you, it's worth a note in the ingest docs or a
  design decision. One option would be an ingest(..., keep_name=True) that wraps
  the file in a directory. That would be a change to the format, so it's for
  you to decide rather than something I'd just do.

  Should I turn the t-string Here into an error and move the xin.here docs next
  to ingest/reference?

✻ Worked for 37s · done Tuesday 3:25 PM

❯ yes, here in the script must lead to a useful error message.                  
                                                                                
  I need to ingest a file, hand it to the job and have python import it.        
  Actually, you wrote that code, in a somewhat naive 'did not read up on xin'   
  approach, handing python code to a script. I guess I could do it better, but  
  I think xin.ingest(xin.here("tool.py")) should end up in a folder that has a  
  tool.py...                                                                    

● I'll start by finding where xin.here is used and how ingest nodes are executed
  in Rust.

  Ran 7 shell commands (ctrl+o to expand)

● I'm planning a small fix in _write.py for the t-string error and a folder
  option for ingest nodes, and I'm checking what reads ingest outputs first. 
  · summary

  Ran 1 shell command (ctrl+o to expand)

● I'm making a Here in a script an error, and first checking every place values
  become text so it can't slip through another path. · summary

  Ran 4 shell commands (ctrl+o to expand)

● Every renderer (scripts, args, literals, build_text pieces, and env=) would
  let a Here through to str(), so I'm adding one check and calling it from each.
  · summary

  Ran 1 shell command (ctrl+o to expand)

● Now the helper and its four call sites.

● Bash(cd /project/xin/xin-py/py/xin; python3 - <<'EOF'
      import re…)
  ⎿  from ._core import (
         Builder,
         Caller,
     … +25 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +20
      405          return self.__fspath__()
      406 
      407 
      408 +def no_here(v: object, at: str) -> None:                      
      409 +    """Refuse a `xin.here` (D-162), alone or in a list or dict
          +, where text goes to a job: it is                             
      410 +    a path next to the program's code, which the job doesn't s
          +ee. `str` of it would put that                                
      411 +    path into the script; the job gets the file only through a
          + node."""                                                     
      412 +    if isinstance(v, Here):                                   
      413 +        raise XinError(                                       
      414 +            f"{at} is {v!r}, a path next to the code: a job do
          +esn't see it. Hand it the file as a node: "                   
      415 +            f"xin.ingest(xin.here({v.sub!r}))"                
      416 +        )                                                     
      417 +    if isinstance(v, (list, tuple, set, frozenset)):          
      418 +        for x in v:  # pyright: ignore[reportUnknownVariableTy
          +pe]                                                           
      419 +            no_here(x, at)                                    
      420 +    elif isinstance(v, Mapping):                              
      421 +        for x in v.values():  # pyright: ignore[reportUnknownV
          +ariableType]                                                  
      422 +            no_here(x, at)                                    
      423 +                                                              
      424 +                                                              
      425  class Caller:
      426      """The type of `xin.CALLER`: `xin.with_base(xin.CALLER)` i
           s a builder whose jobs take
      427      the base of the enclosing `xin.under(prefix, base=…)`, the
            caller's."""
     ...
      1926              continue
      1927          v = item.value
      1928          unawaited(v, f"{at}: {{{item.expression}}}")
      1929 +        no_here(v, f"{at}: {{{item.expression}}}")           
      1930          if isinstance(v, _XIN_VALUES) or _is_ref(v) or _holds
            _xin(v):
      1931              raise XinError(
      1932                  f"{at}: {{{item.expression}}} is a node: a li
            teral is plain text, and a node's path differs "
     ...
      1986              continue
      1987          assert isinstance(item, Interpolation)
      1988          v, spec = item.value, item.format_spec
      1989 +        no_here(v, f"{{{item.expression}}}")                 
      1990          sub = None
      1991          if isinstance(v, Secret) and spec == "" and not item.
            conversion:
      1992              # D-97: its file; `build_node` adds it to the job
            's secrets.
     ...
      2244          elif k in ("argv", "outputs"):
      2245              out[k] = [str(x) for x in v]
      2246          elif k == "env":
     … +4 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_write.py +1
       99              continue
      100          v = item.value
      101          unawaited(v, f"{at}: {{{item.expression}}}")
      102 +        no_here(v, f"{at}: {{{item.expression}}}")            
      103          if isinstance(v, (Node, Output, SubPath)):
      104              if item.conversion or item.format_spec:
      105                  raise XinError(f"{at}: {{{item.expression}}} i
           s a node: it is a path, with no conversion or format spec")

● Bash(cd /project/xin/xin-py/py/xin; sed -i 's/^    dedent,$/    dedent,\n
      no_here,/' _write.py; sed -n 2098,2125p _core.py; sed -n 2150,2185p
      _core.py)
  ⎿                  f"{who}args[{i}] is {x!r} ({type(x).__name__}): an arg
     ument is a string, a number, a node, "  # pyright: ignore[reportUnknow
     nArgumentType]
     … +61 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_write.py +1
      22      _holds_xin,  # pyright: ignore[reportPrivateUsage]
      23      _is_ref,  # pyright: ignore[reportPrivateUsage]
      24      dedent,
      25 +    no_here,                                                   
      26      unawaited,
      27      user_stack,
      28      where,

● Bare Here items in args= are already refused by _check_args's type check. Next
  I'll look at the existing xin.here test so I can add cases next to it.

  Ran 2 shell commands (ctrl+o to expand)

● Update(xin/xin-cli/tests/program.rs)
  ⎿  Added 23 lines
      717              text(&o)
      718          );
      719      }
      720 +                                                              
      721 +    // Text for a job: a `xin.here` would be a path the job do
          +esn't see; the error says how.                                
      722 +    let fix = "a job doesn't see it. Hand it the file as a nod
          +e: xin.ingest(xin.here('tool.py'))";                          
      723 +    for code in [                                             
      724 +        "xin.build(\"j\", base=xin.node(\"base\"), script=t\"p
          +ython {xin.here('tool.py')}\")",                              
      725 +        "xin.build(\"j\", base=xin.node(\"base\"), script=t\"{
          +[xin.here('tool.py')]:env}\")",                               
      726 +        "xin.build(\"j\", base=xin.node(\"base\"), script=\"x\
          +", args=[t\"--t={xin.here('tool.py')}\"])",                   
      727 +        "xin.build(\"j\", base=xin.node(\"base\"), script=\"x\
          +", env={\"T\": xin.here('tool.py')})",                        
      728 +        "xin.literal(\"l\", t\"{xin.here('tool.py')}\")",     
      729 +        "xin.build_text(\"j\", base=xin.node(\"base\"), text=t
          +\"{xin.here('tool.py')}\")",                                  
      730 +    ] {                                                       
      731 +        fs::write(                                            
      732 +            dir.join("xinfile.py"),                           
      733 +            format!("import xin\nxin.literal(\"base\", \"x\")\
          +n{code}\n"),                                                  
      734 +        )                                                     
      735 +        .unwrap();                                            
      736 +        let o = xin(dir, &["eval"]);                          
      737 +        assert!(                                              
      738 +            !o.status.success() && text(&o).contains(fix),    
      739 +            "{code}: {}",                                     
      740 +            text(&o)                                          
      741 +        );                                                    
      742 +    }                                                         
      743  }
      744 
      745  /// `xin.nix` without a flake (D-84): `expr` over `inputs`, re
           ferences in the graph.

  Ran 2 shell commands (ctrl+o to expand)

● That passed in 0.5s, which is suspiciously fast. I'll make sure the test
  really ran and wasn't skipped.

  Ran 1 shell command (ctrl+o to expand)

● It really ran: these tests only evaluate the program, so they're fast. Next,
  the docs: the reference page is generated, so I'll find where gen_reference.py
  decides which section here goes in.

  Ran 1 shell command (ctrl+o to expand)

● While doing that I noticed a symlink_join node in the same list. It might
  already give a folder with a name in it, so I'm checking that before designing
  anything new.

  Ran 1 shell command (ctrl+o to expand)

● symlink_join could do this today, but it needs a shell base, so it's too heavy
  to be the default for ingest. I'm finishing the docs move first. · summary

● Bash(cd /project; python3 - <<'EOF'
      p='docs/gen_reference.py'; s=open(p).read()…)
  ⎿     Compiling xin-cli v0.1.0 (/project/xin/xin-cli)
         Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.99
     s
     … +9 lines (ctrl+o to expand)
  ⎿  Updated docs/gen_reference.py +2 -2
      195 
      196 
      197  GROUPS: list[tuple[str, str, list[str]]] = [
      198 -    ("Nodes", "Each declares one node of the graph and returns
          - it.", ["ingest", "reference", "fetch", "literal", "build_text
          -", "symlink_join", "nix", "flake", "follow", "build", "netbuil
          -d", "with_base", "node"]),                                    
      199 -    ("Structure", "Prefixes, changing many nodes at once, expo
          -rts, code, stores.", ["under", "tree", "export", "unexport", "
          -exports", "use", "here", "store", "remote", "CALLER"]),       
      198 +    ("Nodes", "Each declares one node of the graph and returns
          + it; `here` names a path for `ingest` and `reference` (no node
          + of its own).", ["ingest", "reference", "here", "fetch", "lite
          +ral", "build_text", "symlink_join", "nix", "flake", "follow", 
          +"build", "netbuild", "with_base", "node"]),                   
      199 +    ("Structure", "Prefixes, changing many nodes at once, expo
          +rts, code, stores.", ["under", "tree", "export", "unexport", "
          +exports", "use", "store", "remote", "CALLER"]),               
      200      ("Reading outputs", "Awaited in `async def main()`: the gr
           aph can depend on data.", ["read", "read_text", "read_tsv", "r
           ead_csv", "read_json", "read_toml", "ls", "lines"]),
      201  ]
      202 
  ⎿  Updated xin/xin-py/py/xin/__init__.py +4 -1
      525      code from a node (`xin.use(xin.fetch(...))`), it is a path
            in that node's output, which only
      526      `xin.ingest` and `xin.reference` take: they give `node / "
           adapters.fa"`, for scripts. So
      527      the library reads the same in both places. `xin.here()` is
            the file's directory;
      528 -    `xin.here("data") / "a.fq"` goes further down."""         
      528 +    `xin.here("data") / "a.fq"` goes further down.            
      529 +                                                              
      530 +    It is a path, not a node: in a script, `args`, `env` or a 
          +literal's text it is an error                                 
      531 +    (the job wouldn't see the file); hand the job `xin.ingest(
          +xin.here(...))`."""                                           
      532      return _core.here_of(sys._getframe(1).f_code.co_filename,
           sub)  # pyright: ignore[reportPrivateUsage]
      533 
      534 
  ⎿  Updated docs/design.md +3
      4524    output). `os.fspath` of it, `export=` and a path leaving th
            e output are errors.
      4525  - So a library reads the same in the project (during developm
            ent, `xin.use("lib/qc")`) and
      4526    fetched (`xin.use(xin.fetch(…))`).
      4527 +- **A path, not a node:** in text for a job (a script, `args`
           +, `env`, a literal's or                                      
      4528 +  `build_text`'s text) it is refused (`no_here` in `_core.py`
           +). `str` of it would put a path                              
      4529 +  of the project there, which the job doesn't see; the error 
           +names `xin.ingest(xin.here(…))`.                             
      4530  - Not checked when declared (unlike D-137): a path in a node'
            s output is only seen by the
      4531    build. The program has only the node's `.py` files.
      4532  - `ingest` and `reference` return `Node | Output | SubPath` f
            or a `Here` (`@overload`s keep
  ⎿  Updated docs/content/reference/python-api.md +20 -17
      47 
      48  ## Nodes
      49 
      50 -Each declares one node of the graph and returns it.            
      50 +Each declares one node of the graph and returns it; `here` name
         +s a path for `ingest` and `reference` (no node of its own).    
      51 
      52  ### `xin.ingest` {#ingest}
      53 
     ...
       92  The id may be left out as for `ingest`: `xin.reference("data/r
           un7")`. The path must exist
       93  when the node is declared, as for `ingest`; `xin.here` works a
           s for `ingest`.
       94 
       95 +### `xin.here` {#here}                                        
       96 +                                                              
       97 +```python                                                     
       98 +def here(sub: str = '') -> Here                               
       99 +```                                                           
      100 +                                                              
      101 +A path relative to the file this is written in, not to the pro
          +ject's root (D-162), for a                                    
      102 +library to find its own files wherever it is: `xin.ingest(xin.
          +here("adapters.fa"))`.                                        
      103 +                                                              
      104 +In a project file (`lib/qc.py`) it is the project's path, `lib
          +/adapters.fa`, which every                                    
      105 +path argument takes (`xin.ingest`, `xin.reference`, `xin.use`;
          + `os.fspath` gives it). In                                    
      106 +code from a node (`xin.use(xin.fetch(...))`), it is a path in 
          +that node's output, which only                                
      107 +`xin.ingest` and `xin.reference` take: they give `node / "adap
          +ters.fa"`, for scripts. So                                    
      108 +the library reads the same in both places. `xin.here()` is the
          + file's directory;                                            
      109 +`xin.here("data") / "a.fq"` goes further down.                
      110 +                                                              
      111 +It is a path, not a node: in a script, `args`, `env` or a lite
          +ral's text it is an error                                     
      112 +(the job wouldn't see the file); hand the job `xin.ingest(xin.
          +here(...))`.                                                  
      113 +                                                              
      114  ### `xin.fetch` {#fetch}
      115 
      116  ```python
     ...
      676  pinned node: `xin.use(xin.fetch("kit", git=..., rev=...))`. Th
           e module's name is the file's (or the job's last
      677  segment), unless `name` is given. Editors find these modules t
           hrough `.xin/py/`.
      678 
      660 -### `xin.here` {#here}                                        
      661 -                                                              
      662 -```python                                                     
      663 -def here(sub: str = '') -> Here                               
     … +15 lines (ctrl+o to expand)

● Now the full test suite and clippy, as CLAUDE.md asks.

  Ran 1 shell command (ctrl+o to expand)

● All green: 375 tests passed, clippy reported nothing. Committing this part
  with jj.

  Ran 1 shell command (ctrl+o to expand)
● The first part is committed: xin.here(...) in a script, args, env, or a
  literal now stops with an error explaining it's a path next to the code, and
  suggests passing it as a node instead. The decision is recorded in D-162 with
  a test covering all six cases, and the suite passes. One inconsistency remains
  in how xin.here resolves inside node code versus project files, and I need
  your design choice on the folder layout before building it. · summary

● Answered Claude's questions:
  ⎿  · How should xin.ingest(xin.here("tool.py")) in a project file give a 
     folder holding tool.py (so the script gets $in_x/tool.py, as code from a 
     node already does)? → New ingest field (Recommended)
     · Should the folder apply only to xin.here, or also to plain file ingests? 
     → we initialy had surmised that every job outputs a directory. 1 is not 
     good, script=xin.ingest(xin.here(...)) should just work like xin.ingest. We
     could pull one out of the read_* function's tricks and have 
     single-file-ingests resolve to their file name instead of their directory 
     path?

● Every single-file ingest will become a folder that holds the file under its
  own name, so wherever the node is used it resolves to that file as a one-file
  literal already does (D-85). I'm checking how the literal trick is wired, then
  the Rust side. · summary

  Ran 2 shell commands (ctrl+o to expand)

● literal_file makes {lit} and reads resolve to one file, while inputs= and Nix
  get the directory. Next I'll check how script= handles a node whose output is
  a directory, since script=xin.ingest(...) must keep working. · summary

  Ran 4 shell commands (ctrl+o to expand)

● The script=node path reuses _one_file, so ingests should keep working if
  literal_file covers them too. The larger change is on the Rust side, where
  file ingest must commit dir{tool.py: file}, so I'm finding every caller of the
  store's ingest functions and reading the scan and stat-cache code. · summary

  Ran 2 shell commands (ctrl+o to expand)

● The store's scan, oh_from_stats and stat cache are shared across ingests and
  references, and the name must come from the path as written, so a symlink
  keeps its own name. I'm checking how references and xin check use them next. 
  · summary

  Ran 3 shell commands (ctrl+o to expand)

● Snapshot restore needs the graph to know when an ingested source is a single
  file wrapped in a folder, so Python will flag that case and Rust will wrap
  only then. I'm now checking whether inputs= can take a path inside a node so
  $in_x can remain the file. · summary

  Ran 1 shell command (ctrl+o to expand)

● inputs= only accepts whole nodes, so a Python-side workaround would silently
  turn the file into the folder. Resolving the paths on the Rust side when it
  builds a job's input paths would keep $in_x a file everywhere, so I'm looking
  for where those paths are built. · summary

  Ran 2 shell commands (ctrl+o to expand)

● The job inputs are whole objects whose OHs go into the recipe, so a
  single-file reference would need a new input kind on the Rust side. The D-85
  trick only gives one file in Python, while inputs= and Nix expressions still
  get the directory. · summary

● Answered Claude's questions:
  ⎿  · If a single-file ingest becomes a folder holding the file, and Python 
     resolves it to the file the way a one-file literal is resolved (D-85), 
     `{x}`, `script=x`, `args`, reads and symlink_join all get …/tool.py. But 
     `inputs={"x": x}` ($in_x and $XIN_INPUTS), Nix expression inputs and base= 
     would get the directory, which changes jobs that use inputs= with a file 
     ingest today. Go ahead like that? → Resolve in inputs= too

● You chose resolving for inputs=, so a path inside an input has to be encoded
  in the recipe or jobs could see different paths under the same hash. I'm
  checking how the recipe encodes inputs before changing anything. · summary

  Ran 4 shell commands (ctrl+o to expand)

● I'm going with the second option: letting an input name a path inside a node,
  which keeps existing recipe hashes intact. Next I'll look at how the graph
  parses input refs. · summary

  Ran 3 shell commands (ctrl+o to expand)

● A file ingest is declared as "name": "tool.py" and committed as a folder
  holding that file, and Python points every use of it at the file. I'm checking
  how xin.use and reads handle an ingest node next, since its output changes
  shape. · summary

  Ran 2 shell commands (ctrl+o to expand)

● xin.use reads from the project's source file are unchanged. I'm now checking
  how a Code object becomes a graph ref, since Code objects can also be job
  inputs. · summary

  Ran 4 shell commands (ctrl+o to expand)

● Nix inputs will keep the whole directory as fetchTree does. Next I'm working
  through the Rust side in xin-sandbox, starting with every match on Ref. 
  · summary

  Ran 2 shell commands (ctrl+o to expand)

● I'll add Ref::Inside(Oh, String) with two helper methods, object() and nix(),
  so most call sites stay short. Writing the sandbox part now.

  Ran 3 shell commands (ctrl+o to expand)

● Now editing exec.rs: the enum, its (de)serialisation, its paths and the call
  sites.

● Bash(cd /project/xin; python3 - <<'EOF'
      p='xin-sandbox/src/exec.rs'; s=open(p).read()…)
  ⎿  6:use std::collections::{BTreeMap, BTreeSet};
     7:use std::ffi::OsString;
     8:use std::io::{self, Read};
     … +7 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/exec.rs +71 -17
      142 
      143  pub(crate) type Result<T, E = Report<ExecError>> = std::result
           ::Result<T, E>;
      144 
      145 -/// Something a job depends on: a xin object or an imported Ni
          -x store path (D-35).                                          
      145 +/// Something a job depends on: a xin object or an imported Ni
          +x store path (D-35), or, as an                                
      146 +/// input, a path inside an object (D-163).                   
      147  #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
      148  pub enum Ref {
      149      Object(Oh),
      150      Nix(NixPath),
      151 +    /// A path inside an object: the job binds the object and 
          +sees this path in it (a file an                               
      152 +    /// ingest holds under its name). The path is relative, `/
          +`-separated, without empty, `.` or                            
      153 +    /// `..` segments ([`inside_ok`]).                        
      154 +    Inside(Oh, String),                                       
      155  }
      156 
      157 +/// Whether `sub` can be the path of a [`Ref::Inside`]: relati
          +ve, `/`-separated, without empty,                             
      158 +/// `.` or `..` segments, and without NUL.                    
      159 +pub fn inside_ok(sub: &str) -> bool {                         
      160 +    !sub.contains('\0')                                       
      161 +        && sub                                                
      162 +            .split('/')                                       
      163 +            .all(|seg| !seg.is_empty() && seg != "." && seg !=
          + "..")                                                        
      164 +}                                                             
      165 +                                                              
      166  impl From<Oh> for Ref {
      167      fn from(id: Oh) -> Self {
      168          Ref::Object(id)
     ...
      175      }
      176  }
      177 
      164 -/// In a recipe: `"oh_…"` or `"/nix/store/…"` (the store path 
          -is the identity, D-14).                                       
      178 +/// In a recipe: `"oh_…"`, `"oh_…/<path>"` (D-163) or `"/nix/s
          +tore/…"` (the store path is the                               
      179 +/// identity, D-14).                                          
      180  impl Serialize for Ref {
      181      fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok,
           S::Error> {
      182          match self {
      183              Ref::Object(id) => id.serialize(s),
      184              Ref::Nix(p) => p.serialize(s),
      185 +            Ref::Inside(id, sub) => format!("{id}/{sub}").seri
          +alize(s),                                                     
     … +125 lines (ctrl+o to expand)

  Ran 2 shell commands (ctrl+o to expand)

● I'm adding a sub-path field to RefExpr::Node, accepted only for build inputs,
  and next I'm checking the graph's ref validation so a path into a Nix output
  is rejected. · summary

  Ran 3 shell commands (ctrl+o to expand)

● Now the graph format: RefExpr::Node gets sub, inputs parse job:out/sub, and
  check_refs refuses a sub into a Nix node.

● Bash(cd /project/xin; python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)
  ⎿  error[E0004]: non-exhaustive patterns: `&xin_sandbox::Ref::Inside(_, _
     )` not covered
        --> xin-cli/src/accessed.rs:153:11
     … +11 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +56 -8
      300              return g.clone();
      301          }
      302          let r = |r: &RefExpr| match r {
      303 -            RefExpr::Node { id, output } => Value::str(format!
          -("{id}:{output}")),                                           
      303 +            RefExpr::Node { id, output, sub } => Value::str(ma
          +tch sub {                                                     
      304 +                None => format!("{id}:{output}"),             
      305 +                Some(sub) => format!("{id}:{output}/{sub}"),  
      306 +            }),                                               
      307              RefExpr::Object(oh) => Value::id(*oh),
      308              RefExpr::Nix(p) => Value::str(p.as_str()),
      309          };
     ...
      404  /// A reference in the graph: another node's output, or a lite
           ral object or Nix path.
      405  #[derive(Clone, Debug, PartialEq, Eq)]
      406  pub enum RefExpr {
      404 -    Node { id: String, output: String },                      
      407 +    /// `sub`: a path inside the output, which a build's input
          + may name                                                     
      408 +    /// (`"<job>:<output>/<path>"`, D-163): the job sees that 
          +path.                                                         
      409 +    Node {                                                    
      410 +        id: String,                                           
      411 +        output: String,                                       
      412 +        sub: Option<String>,                                  
      413 +    },                                                        
      414      Object(Oh),
      415      Nix(NixPath),
      416  }
     ...
      716      Ok(RefExpr::Node {
      717          id: id.to_owned(),
      718          output: output.to_owned(),
      719 +        sub: None,                                            
      720      })
      721  }
      722 
      723 +/// A build's input: a reference ([`parse_ref`]), or a path in
          +side a node's output,                                         
      724 +/// `"<job id>:<output>/<path>"` (D-163).                     
      725 +fn parse_input_ref(at: &str, s: &str) -> Result<RefExpr> {    
      726 +    let Some((id, rest)) = s.split_once(':').filter(|_| !is_ob
          +ject_literal(s) && !s.starts_with('/')) else {                
      727 +        return parse_ref(at, s);                              
      728 +    };                                                        
      729 +    let Some((output, sub)) = rest.split_once('/') else {     
      730 +        return parse_ref(at, s);                              
     … +69 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/eval/build.rs +8 -6
      124      });
      125      std::iter::once(&job.base)
      126          .chain(refs)
      127 -        .filter_map(|r| match r {                             
      128 -            Ref::Object(oh) => Some(*oh),                     
      129 -            Ref::Nix(_) => None,                              
      130 -        })                                                    
      127 +        .filter_map(Ref::object)                              
      128          .collect()
      129  }
      130 
      134 -/// A reference's value, once its node is done.               
      131 +/// A reference's value, once its node is done. A path inside 
          +an output (D-163) is inside its                               
      132 +/// object; a node's value is never a path inside one, and a N
          +ix node's has none (`check_refs`).                            
      133  pub(super) fn resolve_ref(r: &RefExpr, values: &HashMap<String
           , BTreeMap<String, Ref>>) -> Ref {
      134      match r {
      137 -        RefExpr::Node { id, output } => values[id][output].clo
          -ne(),                                                         
      135 +        RefExpr::Node { id, output, sub } => match (&values[id
          +][output], sub) {                                             
      136 +            (v, None) => v.clone(),                           
      137 +            (Ref::Object(oh), Some(sub)) => Ref::Inside(*oh, s
          +ub.clone()),                                                  
      138 +            (v, Some(_)) => unreachable!("a path inside {v:?}"
          +),                                                            
      139 +        },                                                    
      140          RefExpr::Object(oh) => Ref::Object(*oh),
      141          RefExpr::Nix(p) => Ref::Nix(p.clone()),
      142      }
  ⎿  Updated xin/xin-graph/src/sim/mod.rs +1 -4
      102      });
      103      std::iter::once(&job.base)
      104          .chain(refs)
      105 -        .filter_map(|r| match r {                             
      106 -            Ref::Object(oh) => Some(*oh),                     
      107 -            Ref::Nix(_) => None,                              
      108 -        })                                                    
      105 +        .filter_map(Ref::object)                              
      106          .collect()
      107  }
      108 
  ⎿  Updated xin/xin-graph/src/eval/deps.rs +1
      183                          let input = match resolve_ref(r, &self
           .values) {
      184                              Ref::Object(oh) => ExprInput::Obje
           ct(oh),
      185                              Ref::Nix(p) => ExprInput::Nix(p),
      186 +                            Ref::Inside(..) => unreachable!("a
          + Nix input is a whole object"),                               
      187                          };
      188                          (name.clone(), input)
      189                      })

● xin-graph compiles. Three spots left in xin-cli:
  Ran 4 shell commands (ctrl+o to expand)

● Bash(cd /project/xin; python3 - <<'EOF'
      p='xin-cli/src/accessed.rs'; s=open(p).read()…)
  ⎿  Updated xin/xin-cli/src/accessed.rs +1 -1
      151  /// The key of a ref in `accessed.objects`.
      152  fn ref_key(r: &Ref) -> String {
      153      match r {
      154 -        Ref::Object(id) => id.to_string(),                    
      154 +        Ref::Object(id) | Ref::Inside(id, _) => id.to_string()
          +,                                                             
      155          Ref::Nix(p) => p.as_str().to_owned(),
      156      }
      157  }
  ⎿  Updated xin/xin-cli/src/job.rs +7 -1
      569      fn new(store: &Store, what: &BTreeMap<String, String>, r:
           &Ref) -> Shown {
      570          let (key, path) = match r {
      571              Ref::Object(oh) => (oh.to_string(), store.object_p
           ath(oh)),
      572 +            Ref::Inside(oh, sub) => (oh.to_string(), store.obj
          +ect_path(oh).join(sub)),                                      
      573              Ref::Nix(p) => (p.as_str().to_owned(), p.as_path()
           .to_path_buf()),
      574          };
      575          Shown {
     ...
      594              "ref".to_owned(),
      595              match &self.r {
      596                  Ref::Object(oh) => Value::id(*oh),
      597 +                Ref::Inside(oh, sub) => Value::str(format!("{o
          +h}/{sub}")),                                                  
      598                  Ref::Nix(p) => Value::str(p.as_str()),
      599              },
      600          );
     ...
      662          Some((n, s)) => (n, Some(s)),
      663          None => (&word[4..], None),
      664      };
      663 -    matches!(recipe.inputs.get(name), Some(Input::One(Ref::Obj
          -ect(_)))).then_some((name, sub))                              
      665 +    matches!(                                                 
      666 +        recipe.inputs.get(name),                              
      667 +        Some(Input::One(Ref::Object(_) | Ref::Inside(..)))    
      668 +    )                                                         
      669 +    .then_some((name, sub))                                   
      670  }
      671 
      672  /// An execution record's fields, as an object.

● Everything compiles now; next I'll update the ingest node's name field and the
  store side, then check the callers of the store functions in tests. · summary

  Ran 1 shell command (ctrl+o to expand)

● The store will get named variants (scan_named, node_from_stats, and a named
  still_current) that re-key the stat cache, leaving scan and its references
  untouched. I'm reading the rest of stage_from_previous next. · summary

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin; python3 - <<'EOF'
      p='xin-store/src/ingest.rs'; s=open(p).read()…)
  ⎿  7:use std::collections::{BTreeMap, BTreeSet};
     8:use std::path::Path;
     10:use fs_err as fs;
     … +28 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-store/src/ingest.rs +132 -18
      189      Ok(out)
      190  }
      191 
      192 +/// [`scan`], but with a `name` the file at `root` is hashed a
          +s a directory holding it under                                
      193 +/// that name (D-163): an ingested file keeps its name. Its st
          +at is kept under `name`, its path                             
      194 +/// in the object. With a name, `root` must be a file.        
      195 +pub fn scan_named(                                            
      196 +    root: &Path,                                              
      197 +    name: Option<&std::ffi::OsStr>,                           
      198 +    prev: &BTreeMap<Vec<u8>, FileStat>,                       
      199 +) -> Result<Scan> {                                           
      200 +    let Some(name) = name else {                              
      201 +        return scan(root, prev);                              
      202 +    };                                                        
      203 +    let n = name.as_bytes();                                  
      204 +    check_name(n).pass::<SealError>().pass()?;                
      205 +    if !fs::metadata(root).pass()?.is_file() {                
      206 +        return Err(StoreError::Invalid(format!(               
      207 +            "{}: not a file (a name is for a file, which the o
          +bject holds under it)",                                       
      208 +            root.display()                                    
      209 +        )))?;                                                 
      210 +    }                                                         
      211 +    let mut s = scan(root, &unnamed(prev, n))?;               
      212 +    s.files = s.files.into_values().map(|f| (n.to_vec(), f)).c
          +ollect();                                                     
      213 +    s.read = s.read.into_iter().map(|_| n.to_vec()).collect();
      214 +    s.node = Node::dir([(n.to_vec(), s.node)])                
      215 +        .pass::<SealError>()                                  
      216 +        .pass()?;                                             
      217 +    Ok(s)                                                     
      218 +}                                                             
      219 +                                                              
      220 +/// The stat of the file kept under `name` ([`scan_named`]), a
          +s the stat of a root that is a file.                          
      221 +fn unnamed(files: &BTreeMap<Vec<u8>, FileStat>, name: &[u8]) -
          +> BTreeMap<Vec<u8>, FileStat> {                               
      222 +    files                                                     
      223 +        .get(name)                                            
      224 +        .map(|f| (Vec::new(), f.clone()))                     
      225 +        .into_iter()                                          
      226 +        .collect()                                            
      227 +}                                                             
      228 +                                                              
     … +184 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-store/src/source_check.rs +2 -1
      65          &self,
      66          kind: SourceKind,
      67          src: &Path,
      68 +        name: Option<&std::ffi::OsStr>,                        
      69          expected: &Oh,
      70          job_id: &str,
      71          session: &str,
     ...
      73          let start = jiff::Timestamp::now();
      74          let t0 = std::time::Instant::now();
      75          let src = fs::canonicalize(src).pass()?;
      75 -        let scan = scan(&src, &BTreeMap::new())?;              
      76 +        let scan = scan_named(&src, name, &BTreeMap::new())?;  
      77          let got = scan.node.oh();
      78          if !self.manifest_path(&got).exists() {
      79              self.write_manifest(

● Bash(cd /project/xin; sed -i 's/^use crate::ingest::scan;/use
      crate::ingest::scan_named;/' xin-store/src/source_check.rs; grep -n "Dir
      {" xin-store/src/tree.rs | hea…)
  ⎿  53:    Dir {
     115:        Node::Dir {
     123:            Node::File { hash, .. } | Node::Symlink { hash, .. } |
      Node::Dir { hash, .. } => *hash,
  ⎿  Updated xin/xin-store/src/source_check.rs +1 -1
      11 
      12  use crate::canon::Value;
      13  use crate::hash::{Ih, Oh};
      14 -use crate::ingest::scan;                                       
      14 +use crate::ingest::scan_named;                                 
      15  use crate::report::Pass;
      16  use crate::store::{Result, Store, hostname, manifest_value};
      17 

● The store builds. Now the graph's ingest node gets name:

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin; python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)
  ⎿  error[E0425]: cannot find type `Path` in this scope
        --> xin-graph/src/eval/leaf.rs:420:19
         |
     … +9 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +33 -7
      209 
      210  #[derive(Clone, Debug, PartialEq, Eq)]
      211  pub enum Node {
      212 -    /// Local data, relative to the project root (or absolute)
          -. Output: `out`.                                              
      212 +    /// Local data, relative to the project root (or absolute)
          +. Output: `out`; with a `name`,                               
      213 +    /// the data is a file and `out` a directory holding it un
          +der that name (D-163).                                        
      214      Ingest {
      215          path: PathBuf,
      216 +        name: Option<String>,                                 
      217      },
      218      /// Local data used where it is, its content pinned in `xi
           n.lock` (D-62). Output: `out`.
      219      Reference {
     ...
      843 
      844  #[derive(Deserialize)]
      845  #[serde(deny_unknown_fields)]
      846 +struct IngestDrv {                                            
      847 +    path: String,                                             
      848 +    name: Option<String>,                                     
      849 +}                                                             
      850 +                                                              
      851 +#[derive(Deserialize)]                                        
      852 +#[serde(deny_unknown_fields)]                                 
      853  struct NixDrv {
      854      flake: Option<String>,
      855      attr: Option<String>,
     ...
      1092              without(fields_of::<BuildDrv>(), &["outputs"]),
      1093              without(fields_of::<BuildMeta>(), &["fork"]),
      1094          ),
      1086 -        "ingest" | "reference" => (fields_of::<PathDrv>().to_
           -vec(), vec![]),                                              
      1095 +        "ingest" => (fields_of::<IngestDrv>().to_vec(), vec![
           +]),                                                          
      1096 +        "reference" => (fields_of::<PathDrv>().to_vec(), vec!
           +[]),                                                         
      1097          "literal" => (fields_of::<LiteralDrv>().to_vec(), vec
            ![]),
      1098          "nix" => (fields_of::<NixDrv>().to_vec(), vec![]),
      1099          "fetch" => (
     ...
      1579      let drv = raw.drv;
      1580      let at = |k: &str| format!("{id}.drv.{k}");
      1581      Ok(match raw.kind.as_str() {
      1572 -        kind @ ("ingest" | "reference") => {                 
      1582 +        "ingest" => {                                        
      1583 +            let (d, NoMeta {}): (IngestDrv, _) = node_parts(i
           +d, drv, raw.meta)?;                                          
     … +30 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/watch.rs +1 -1
      720          .iter()
      721          .filter_map(|(id, n)| {
      722              let path = match n {
      723 -                Node::Ingest { path } | Node::Reference { path
          - } => root.join(path),                                        
      723 +                Node::Ingest { path, .. } | Node::Reference { 
          +path } => root.join(path),                                    
      724                  n => root.join(n.local_flake()?),
      725              };
      726              Some((id.clone(), fs::canonicalize(&path).unwrap_o
           r(path)))
  ⎿  Updated xin/xin-graph/src/eval/check.rs +4 -4
      192      node: &Node,
      193      inputs: Option<std::collections::BTreeMap<String, xin_sand
           box::ExprInput>>,
      194  ) -> NodeResult {
      195 -    let (kind, path) = match node {                           
      196 -        Node::Ingest { path } => (SourceKind::Ingest, path),  
      197 -        Node::Reference { path } => (SourceKind::Reference, pa
          -th),                                                          
      195 +    let (kind, path, name) = match node {                     
      196 +        Node::Ingest { path, name } => (SourceKind::Ingest, pa
          +th, name.as_deref()),                                         
      197 +        Node::Reference { path } => (SourceKind::Reference, pa
          +th, None),                                                    
      198          _ => return eval_leaf(cx, lock, id, node, inputs),
      199      };
      200      let Some((c, expected)) = cx
     ...
      211      let t0 = std::time::Instant::now();
      212      let checked = cx
      213          .store
      214 -        .check_source(kind, &p, &expected, id, &c.session)    
      214 +        .check_source(kind, &p, name.map(std::ffi::OsStr::new)
          +, &expected, id, &c.session)                                  
      215          .pass()?;
      216      if checked.got != expected {
      217          return Ok((
  ⎿  Updated xin/xin-graph/src/eval/leaf.rs +22 -4
      55          return plan_leaf(cx, plan, lock, id, node, inputs);
      56      }
      57      match node {
      58 -        Node::Ingest { path } => {                             
      58 +        Node::Ingest { path, name } => {                       
      59              let p = cx.root.join(path);
      60              if !p.exists() {
      61                  return failed(format!("{} does not exist", p.di
          splay()));
      62              }
      63 -            let (oh, how) = cx.store.ingest_from(&p, cx.attache
         -d).pass()?;                                                    
      63 +            if let Some(why) = not_a_file(&p, name) {          
      64 +                return failed(why);                            
      65 +            }                                                  
      66 +            let name = name.as_deref().map(std::ffi::OsStr::new
         +);                                                             
      67 +            let (oh, how) = cx.store.ingest_named(&p, name, cx.
         +attached).pass()?;                                             
      68              Ok((Status::Ingested { oh, how }, out(Ref::Object(o
          h))))
      69          }
      70          Node::Literal { files } => {
     ...
      219          ))
      220      };
      221      match node {
      218 -        Node::Ingest { path } => {                            
      222 +        Node::Ingest { path, name } => {                      
      223              let p = cx.root.join(path);
      224              if !p.exists() {
      225                  return failed(format!("{} does not exist", p.d
           isplay()));
      226              }
      223 -            let (oh, unchanged) = cx.store.ingest_hash(&p).pas
          -s()?;                                                         
      227 +            if let Some(why) = not_a_file(&p, name) {         
      228 +                return failed(why);                           
      229 +            }                                                 
      230 +            let name = name.as_deref().map(std::ffi::OsStr::ne
          +w);                                                           
      231 +            let (oh, unchanged) = cx.store.ingest_hash(&p, nam
          +e).pass()?;                                                   
      232              let how = if cx.available(&oh) {
      233                  if unchanged {
      234                      Ingested::Cached
     ...
      416  }
      417 
      418  /// The OH a literal's files (D-85) would be committed as.
      419 +/// An ingest with a `name` is of a file (D-163): the program 
          +saw one when it declared it.                                  
     … +12 lines (ctrl+o to expand)

● Bash(cd /project/xin; sed -i 's/^fn not_a_file(p: &Path,/fn not_a_file(p:
      \&std::path::Path,/' xin-graph/src/eval/leaf.rs; cargo build 2>&1 | grep
      -E "^(error|warnin…)
  ⎿  Updated xin/xin-graph/src/eval/leaf.rs +1 -1
      417 
      418  /// The OH a literal's files (D-85) would be committed as.
      419  /// An ingest with a `name` is of a file (D-163): the program 
           saw one when it declared it.
      420 -fn not_a_file(p: &Path, name: &Option<String>) -> Option<Strin
          -g> {                                                          
      420 +fn not_a_file(p: &std::path::Path, name: &Option<String>) -> O
          +ption<String> {                                               
      421      (name.is_some() && !p.is_file()).then(|| {
      422          format!(
      423              "{} is no longer a file, as it was when the progra
           m declared it: run it again",

● It builds. Next, snapshot restore: a named ingest is linked to the file inside
  its object.

● Bash(cd /project/xin; python3 - <<'EOF'
      p='xin-cli/src/snapshot.rs'; s=open(p).read()…)
  ⎿  Updated xin/xin-cli/src/snapshot.rs +10 -8
      670          let Some(node) = obj(node).filter(|n| s(n, "kind") ==
           "ingest") else {
      671              continue;
      672          };
      673 -        let path = node                                       
      674 -            .get("drv")                                       
      675 -            .and_then(obj)                                    
      676 -            .map(|d| s(d, "path").to_owned())                 
      677 -            .unwrap_or_default();                             
      673 +        let drv = node.get("drv").and_then(obj);              
      674 +        let path = drv.map(|d| s(d, "path").to_owned()).unwrap
          +_or_default();                                                
      675 +        // D-163: a file ingested under a name is that file in
          + its object.                                                  
      676 +        let name = drv.map(|d| s(d, "name").to_owned()).filter
          +(|n| !n.is_empty());                                          
      677          if !inside(&path) {
      678              continue; // outside the project: still where it w
           as
      679          }
     ...
      687              .and_then(|o| Oh::parse(&o).ok())
      688              .filter(|oh| store.has_object(oh))
      689          {
      691 -            Some(oh) => data.push((path, oh)),                
      690 +            Some(oh) => data.push((path, oh, name)),          
      691              None => no_data.push(path),
      692          }
      693      }
     ...
      729      .pass()?;
      730      let ours = Store::open(&dir.join(".xin/store"), None).pass
           ()?;
      731      ours.advance_head(snap).pass()?;
      733 -    for (path, oh) in &data {                                 
      732 +    for (path, oh, name) in &data {                           
      733          let link = dir.join(path);
      734          let parent = link.parent().expect("in dir");
      735          fs::create_dir_all(parent).pass()?;
      737 -        let rel = store                                       
      736 +        let mut rel = store                                   
      737              .object_path(oh)
      738              .strip_prefix(store.root())
      739              .map(Path::to_owned)
      740              .map_err(|_| err!("object outside the store"))?;
      741 +        if let Some(n) = name {                               
      742 +            rel.push(n);                                      
      743 +        }                                                     
     … +3 lines (ctrl+o to expand)

● Rust is finished; I'm now checking the parent process's reply about the source
  in the Python ingest declaration before stat-ing the file myself. · summary

  Ran 1 shell command (ctrl+o to expand)

● The program learns about project files through the parent (D-75), so the
  parent's source reply will say whether the path is a file:

● Bash(cd /project/xin; python3 - <<'EOF'
      p='xin-py/src/lib.rs'; s=open(p).read()…)
  ⎿      }

         /// An ingest's or reference's path, as it is declared (D-137): `{
     … +7 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/src/lib.rs +2 -1
      805      fn source(&mut self, path: &str) -> Value {
      806          let p = lexical(&self.root.join(path));
      807          match fs::metadata(&p) {
      808 -            Ok(_) => Value::object::<&str>([]),               
      808 +            // A file is ingested under its name (D-163).     
      809 +            Ok(m) => Value::object([("file", Value::Bool(m.is_
          +file()))]),                                                   
      810              Err(e) => {
      811                  self.read.entry(p.clone()).or_insert(None);
      812                  err(if e.kind() == io::ErrorKind::NotFound {

● Bash(cd /project/xin; sed -i 's|    /// An ingest'"'"'s or reference'"'"'s
      path, as it is declared (D-137): `{}` if it is there, else why not.|
      /// An ingest'"'"'…)
  ⎿      }

         /// An ingest's or reference's path, as it is declared (D-137): `{
     … +7 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/src/lib.rs +2 -1
      799          }
      800      }
      801 
      802 -    /// An ingest's or reference's path, as it is declared (D-
          -137): `{}` if it is there, else why not.                      
      802 +    /// An ingest's or reference's path, as it is declared (D-
          +137): `{"file": …}` if it is there                            
      803 +    /// (whether it is a file), else why not.                 
      804      /// A missing one is a source too (fingerprinted as missin
           g, D-117), so that `xin watch`
      805      /// runs the program again once it appears. Building and `
           xin.use` look again: it may go.
      806      fn source(&mut self, path: &str) -> Value {

● Now the Python side of the ingest declaration and the input resolution:

  Ran 1 shell command (ctrl+o to expand)

● Project code from xin.use("lib/qc.py") now ingests as that single .py file
  when handed to a Code job (code/qc). I'm resolving it on the graph ref string,
  which covers Node, Output and Code alike. · summary

● Bash(cd /project/xin/xin-py/py/xin; python3 - <<'EOF'
      p='_core.py'; s=open(p).read()…)
  ⎿  3:from __future__ import annotations
     5:import contextlib
     6:import contextvars
     … +7 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +43 -9
      120      return r
      121 
      122 
      123 +def source_is_file(path: str) -> bool:                        
      124 +    """Whether the project's `path` is a file (asked of the pa
          +rent, who sees the project, D-117);                           
      125 +    `False` if it isn't there."""                             
      126 +    reply = json.loads(_xin.request(json.dumps({"t": "source",
          + "path": path})))                                             
      127 +    return reply.get("file") is True                          
      128 +                                                              
      129 +                                                              
      130  def unawaited(v: object, at: str) -> None:
      131      """Raise if `v` (or a list, dict or t-string in it) holds 
           something to await: a forgotten
      132      `await` would put `<coroutine object …>` into the graph.""
           "
     ...
      358              raise XinError(f"{of!r}.path({sub!r}): want a rela
           tive path without '.', '..' or '//'")
      359          if not re.fullmatch(r"[A-Za-z0-9._+@%=,:/-]+", sub):
      360              raise XinError(f"{of!r}.path({sub!r}): only letter
           s, digits and ._+@%=,:-/ (it goes into a script unquoted)")
      361 +        if (isinstance(of, Node) or of.name == "out") and (nam
          +e := ingested_file(of.id)) is not None:                       
      362 +            raise XinError(f"{of!r}.path({sub!r}): {of!r} is o
          +ne file, {name}: there is nothing inside it; use it as it is")
      363          self.of, self.sub = of, sub
      364 
      365      def __truediv__(self, sub: str) -> SubPath:
     ...
      580              return _ref(self.source)
      581          id = f"code/{self.name}"
      582          if id not in STATE.nodes:
      574 -            STATE.declare(id, "ingest", {"path": self.source},
          - user_stack(), absolute=True)                                 
      583 +            drv = {"path": self.source}                       
      584 +            if source_is_file(self.source):                   
      585 +                drv["name"] = os.path.basename(self.source)  #
          + D-163: `import` finds it by its name                         
      586 +            STATE.declare(id, "ingest", drv, user_stack(), abs
          +olute=True)                                                   
      587          return id
      588 
      589      def __repr__(self) -> str:
     ...
      860              raise XinError(f"{what} {r} ({type(v).__name__}), 
           not a node, an output, oh_… or /nix/store/…")
      861 
      862 
      851 -def _input(v: object, at: str = "") -> Any:                   
      863 +def ingested_file(job: str) -> str | None:                    
      864 +    """The name of the file the ingest `job` holds (D-163), `N
          +one` for any other node."""                                   
      865 +    n = STATE.nodes.get(job)                                  
      866 +    if n is None or n.kind != "ingest":                       
     … +57 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +16 -7
      330          expr = _nix.render_nix(expr)
      331      if flake is None and expr is None:
      332          raise XinError(f"xin.nix({id!r}): give flake= (with at
           tr= or expr=), or expr= over inputs=")
      333 -    conv = _core.convert_fields({"inputs": inputs}, f"{id}: ")
          - if inputs is not None else {}                                
      333 +    conv = _core.convert_fields({"inputs": inputs}, f"{id}: ",
          + whole=True) if inputs is not None else {}                    
      334      return _core.export_as(STATE.declare(id, "nix", {"flake":
           flake, "attr": attr, "expr": expr, **conv}, user_stack()), exp
           ort)
      335 
      336 
     ...
      449              )
      450          path = os.fspath(path)
      451          stack = user_stack()
      452 -        _there(kind, f"{id!r}, {path!r}", path, stack)        
      453 -        return STATE.declare(id, kind, {"path": path}, stack) 
      452 +        file = _there(kind, f"{id!r}, {path!r}", path, stack) 
      453 +        return STATE.declare(id, kind, _drv(kind, path, file),
          + stack)                                                       
      454      # One argument: the path, which is also the job id. Not un
           der the current prefix: the data
      455      # is the same wherever it is used, so it is one node.
      456      path = os.fspath(id)
     ...
      462          )
      463      path = "/".join(parts)
      464      stack = user_stack()
      465 -    _there(kind, repr(os.fspath(id)), path, stack)            
      466 -    return STATE.declare("/" + path, kind, {"path": path}, sta
          -ck)                                                           
      465 +    file = _there(kind, repr(os.fspath(id)), path, stack)     
      466 +    return STATE.declare("/" + path, kind, _drv(kind, path, fi
          +le), stack)                                                   
      467 
      468 
      469 -def _there(kind: str, args: str, path: str, stack: _core.Stack
          -) -> None:                                                    
      470 -    """Fail where the data is declared if it isn't there (D-13
          -7; the build looks again)."""                                 
      469 +def _drv(kind: str, path: str, file: bool) -> dict[str, str]: 
      470 +    """An ingest of a file holds it under its name (D-163): jo
          +bs get `<object>/<name>`."""                                  
      471 +    if kind == "ingest" and file:                             
      472 +        return {"path": path, "name": os.path.basename(path)} 
      473 +    return {"path": path}                                     
      474 +                                                              
      475 +                                                              
      476 +def _there(kind: str, args: str, path: str, stack: _core.Stack
          +) -> bool:                                                    
      477 +    """Fail where the data is declared if it isn't there (D-13
          +7; the build looks again).                                    
      478 +    Whether it is a file."""                                  
      479      reply = json.loads(_xin.request(json.dumps({"t": "source",
            "path": path})))
     … +6 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_nix.py +1 -1
      254          ins = _merge_inputs(self.inputs, inputs, f"{id}: input
           s")
      255          if self._configured():
      256              expr = f"xin_base: let xin_pkgs = {self._pkgs()}; 
           in ({expr}) xin_pkgs"
      257 -        conv = convert_fields({"inputs": ins}, f"{id}: ") if i
          -ns else {}                                                    
      257 +        conv = convert_fields({"inputs": ins}, f"{id}: ", whol
          +e=True) if ins else {}                                        
      258          return STATE.declare(id, "nix", {"flake": self.flake,
           "expr": expr, **conv}, user_stack())
      259 
      260      def _pkgs(self) -> str:

  Ran 1 shell command (ctrl+o to expand)

● Now build, regenerate the docs, and run the program and graph tests to see
  what breaks.

● Bash(cd /project/xin && cargo fmt && cargo nextest run -p xin-cli -p xin-py -p
      xin-graph 2>&1 | grep -E "FAIL|panicked|Summary|error" | head -30)
  ⎿  error[E0063]: missing field `sub` in initializer of `format::RefExpr`
     For more information about this error, try `rustc --explain E0063`.
     error: could not compile `xin-graph` (lib test) due to 1 previous erro
     … +5 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/snapshot.rs +3 -1
      673          let drv = node.get("drv").and_then(obj);
      674          let path = drv.map(|d| s(d, "path").to_owned()).unwrap
           _or_default();
      675          // D-163: a file ingested under a name is that file in
            its object.
      676 -        let name = drv.map(|d| s(d, "name").to_owned()).filter
          -(|n| !n.is_empty());                                          
      676 +        let name = drv                                        
      677 +            .map(|d| s(d, "name").to_owned())                 
      678 +            .filter(|n| !n.is_empty());                       
      679          if !inside(&path) {
      680              continue; // outside the project: still where it w
           as
      681          }
  ⎿  Updated xin/xin-graph/src/eval/check.rs +8 -1
      211      let t0 = std::time::Instant::now();
      212      let checked = cx
      213          .store
      214 -        .check_source(kind, &p, name.map(std::ffi::OsStr::new)
          -, &expected, id, &c.session)                                  
      214 +        .check_source(                                        
      215 +            kind,                                             
      216 +            &p,                                               
      217 +            name.map(std::ffi::OsStr::new),                   
      218 +            &expected,                                        
      219 +            id,                                               
      220 +            &c.session,                                       
      221 +        )                                                     
      222          .pass()?;
      223      if checked.got != expected {
      224          return Ok((
  ⎿  Updated xin/xin-graph/src/format.rs +10 -3
      725  /// A build's input: a reference ([`parse_ref`]), or a path in
           side a node's output,
      726  /// `"<job id>:<output>/<path>"` (D-163).
      727  fn parse_input_ref(at: &str, s: &str) -> Result<RefExpr> {
      728 -    let Some((id, rest)) = s.split_once(':').filter(|_| !is_ob
          -ject_literal(s) && !s.starts_with('/')) else {                
      728 +    let Some((id, rest)) = s                                  
      729 +        .split_once(':')                                      
      730 +        .filter(|_| !is_object_literal(s) && !s.starts_with('/
          +'))                                                           
      731 +    else {                                                    
      732          return parse_ref(at, s);
      733      };
      734      let Some((output, sub)) = rest.split_once('/') else {
     ...
      737      if !xin_sandbox::exec::inside_ok(sub) {
      738          return invalid(
      739              at,
      737 -            format!("{s:?}: the path inside {id}:{output} is r
          -elative, without empty, `.` or `..` segments"),               
      740 +            format!(                                          
      741 +                "{s:?}: the path inside {id}:{output} is relat
          +ive, without empty, `.` or `..` segments"                     
      742 +            ),                                                
      743          );
      744      }
      745      match parse_ref(at, &format!("{id}:{output}"))? {
     ...
      2402                  if sub.is_some() && matches!(target, Node::Ni
            x { .. } | Node::NixExpr { .. }) {
      2403                      return invalid(
      2404                          format!("{id}.drv.{field}"),
      2400 -                        format!("{dep:?} is a Nix node: an in
           -put is its whole store path, not a path inside it"),         
      2405 +                        format!(                             
      2406 +                            "{dep:?} is a Nix node: an input 
           +is its whole store path, not a path inside it"               
      2407 +                        ),                                   
      2408                      );
      2409                  }
      2410              }
  ⎿  Updated xin/xin-sandbox/src/exec.rs +7 -5
      195              NixPath::new(&s).map(Ref::Nix).map_err(D::Error::c
           ustom)
      196          } else if let Some((id, sub)) = s.split_once('/') {
      197              if !inside_ok(sub) {
      198 -                return Err(D::Error::custom(format!("{s:?}: a 
          -bad path inside the object")));                               
      198 +                return Err(D::Error::custom(format!(          
      199 +                    "{s:?}: a bad path inside the object"     
      200 +                )));                                          
      201              }
      202              let id = Oh::parse(id).map_err(D::Error::custom)?;
      203              Ok(Ref::Inside(id, sub.to_owned()))
     ...
      243      fn bin_dir(&self, nonce: &str) -> String {
      244          match self {
      245              Ref::Object(id) => format!("/xin-{nonce}/o/{}/bin"
           , id.digest.sharded_path()),
      244 -            Ref::Inside(id, sub) => format!("/xin-{nonce}/o/{}
          -/{sub}/bin", id.digest.sharded_path()),                       
      246 +            Ref::Inside(id, sub) => {                         
      247 +                format!("/xin-{nonce}/o/{}/{sub}/bin", id.dige
          +st.sharded_path())                                            
      248 +            }                                                 
      249              Ref::Nix(p) => format!("{p}/bin"),
      250          }
      251      }
     ...
      673      let refs = job.all_refs();
      674      // In a shared store, nothing we mount may be collected me
           anwhile (D-42). GC closes
      675      // temp roots over `refs` and Nix references, so the direc
           t ones suffice.
      672 -    store                                                     
      673 -        .protect(refs.iter().filter_map(Ref::object))         
      674 -        .pass()?;                                             
      676 +    store.protect(refs.iter().filter_map(Ref::object)).pass()?
          +;                                                             
      677      store.protect_nix(refs.iter().filter_map(Ref::nix)).pass()
           ?;
      678      let mut objects = Vec::new();
      679      let mut nix_roots = Vec::new();
  ⎿  Updated xin/xin-store/src/ingest.rs +17 -5
      243          return oh_from_stats(root, prev);
      244      };
      245      let n = name.as_bytes();
      246 -    let file = node_from_stats(root, &unnamed(prev, n)).filter
          -(|f| matches!(f, Node::File { .. }))?;                        
      246 +    let file =                                                
      247 +        node_from_stats(root, &unnamed(prev, n)).filter(|f| ma
          +tches!(f, Node::File { .. }))?;                               
      248      Node::dir([(n.to_vec(), file)]).ok().map(|d| d.oh())
      249  }
      250 
     ...
      454          } else if let Some(from) = self.glue_from_attached(att
           ached, &oh)? {
      455              Ingested::Glued { from }
      456          } else {
      456 -            let committed =                                   
      457 -                self.stage_from_previous(&src, name, &scan.nod
          -e, cached_oh.as_ref())?;                                      
      457 +            let committed = self.stage_from_previous(&src, nam
          +e, &scan.node, cached_oh.as_ref())?;                          
      458              // The data may have changed while we copied it: w
           hat we committed is what counts.
      459              if committed != oh {
      460                  self.index_ingest(&committed, &src)?;
     ...
      494          // A file ingested under a name (D-163) has its stat u
           nder that name, a path that
      495          // isn't below it.
      496          let name = match files.keys().next() {
      497 -            Some(k) if files.len() == 1 && !k.is_empty() && fs
          -::metadata(src).is_ok_and(|m| m.is_file()) => {               
      497 +            Some(k)                                           
      498 +                if files.len() == 1                           
      499 +                    && !k.is_empty()                          
      500 +                    && fs::metadata(src).is_ok_and(|m| m.is_fi
          +le()) =>                                                      
      501 +            {                                                 
      502                  Some(std::ffi::OsStr::from_bytes(k))
      503              }
      504              _ => None,
     ...
      582                  let file = &entries[n.as_bytes()];
      583                  let rel = n.as_bytes();
      584                  let dst = st.payload().join(n);
      581 -                place(file, src, &dst, rel, &reuse, prev_root.
          -as_deref(), &mut known)                                       
      585 +                place(                                        
      586 +                    file,                                     
      587 +                    src,                                      
      588 +                    &dst,                                     
      589 +                    rel,                                      
      590 +                    &reuse,                                   
     … +6 lines (ctrl+o to expand)

  Ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)
  ⎿          FAIL [   1.101s] ( 69/370) xin-cli::program package_sets
         FAILED    patched/tool
          Summary [   6.022s] 100/370 tests run: 99 passed, 1 failed, 2 ski
     … +2 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +2 -1
      2647              b.base,
      2648              RefExpr::Node {
      2649                  id: "tools/base".into(),
      2650 -                output: "out".into()                         
      2650 +                output: "out".into(),                        
      2651 +                sub: None,                                   
      2652              }
      2653          );
      2654          assert_eq!(b.resources.memory_bytes, Some(8 << 30));

  Ran 1 shell command (ctrl+o to expand)
● Nix expressions that call builtins.readFile on an ingested file now receive
  the whole folder, which would break them. I'll make Nix inputs resolve to the
  file as well, using a path inside the fetched tree. · summary

  Ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-sandbox/src/nix/mod.rs'; s=open(p).read()…)
  ⎿  xin-py/py/xin/__init__.py:239:            raise XinError(f"xin.retenti
     on({name}={v!r}): expected a whole number of at least {least}, or None
     ")
     … +37 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/nix/mod.rs +48 -8
      233  }
      234 
      235  /// An input of a plain-expression `nix` node (D-84): a xin ob
           ject or a Nix path.
      236 -#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
      237 -#[serde(untagged)]                                            
      236 +/// An input of a Nix expression: a xin object, a Nix store pa
          +th, or a path inside an object                                
      237 +/// (D-163: a file an ingest holds under its name). In the loc
          +k key as                                                      
      238 +/// [`Ref`](crate::Ref) is in a recipe: `"oh_…"`, `"oh_…/<path
          +>"` or `"/nix/store/…"`.                                      
      239 +#[derive(Clone, Debug, PartialEq, Eq)]                        
      240  pub enum ExprInput {
      241      Object(Oh),
      242      Nix(NixPath),
      243 +    Inside(Oh, String),                                       
      244  }
      245 
      246 +impl From<crate::Ref> for ExprInput {                         
      247 +    fn from(r: crate::Ref) -> Self {                          
      248 +        match r {                                             
      249 +            crate::Ref::Object(oh) => ExprInput::Object(oh),  
      250 +            crate::Ref::Nix(p) => ExprInput::Nix(p),          
      251 +            crate::Ref::Inside(oh, sub) => ExprInput::Inside(o
          +h, sub),                                                      
      252 +        }                                                     
      253 +    }                                                         
      254 +}                                                             
      255 +                                                              
      256 +impl From<&ExprInput> for crate::Ref {                        
      257 +    fn from(i: &ExprInput) -> Self {                          
      258 +        match i {                                             
      259 +            ExprInput::Object(oh) => crate::Ref::Object(*oh), 
      260 +            ExprInput::Nix(p) => crate::Ref::Nix(p.clone()),  
      261 +            ExprInput::Inside(oh, sub) => crate::Ref::Inside(*
          +oh, sub.clone()),                                             
      262 +        }                                                     
      263 +    }                                                         
      264 +}                                                             
      265 +                                                              
      266 +impl Serialize for ExprInput {                                
      267 +    fn serialize<S: serde::Serializer>(&self, s: S) -> std::re
          +sult::Result<S::Ok, S::Error> {                               
      268 +        crate::Ref::from(self).serialize(s)                   
      269 +    }                                                         
      270 +}                                                             
     … +47 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/eval/deps.rs +1 -5
      180                  let resolved = inputs
      181                      .iter()
      182                      .map(|(name, r)| {
      183 -                        let input = match resolve_ref(r, &self
          -.values) {                                                    
      184 -                            Ref::Object(oh) => ExprInput::Obje
          -ct(oh),                                                       
      185 -                            Ref::Nix(p) => ExprInput::Nix(p), 
      186 -                            Ref::Inside(..) => unreachable!("a
          - Nix input is a whole object"),                               
      187 -                        };                                    
      183 +                        let input = ExprInput::from(resolve_re
          +f(r, &self.values));                                          
      184                          (name.clone(), input)
      185                      })
      186                      .collect();
  ⎿  Updated xin/xin-graph/src/format.rs +1 -1
      1752                  format!("input names are letters, digits and 
            _ only (e.g. {like:?})"),
      1753              );
      1754          }
      1755 -        inputs.insert(name, parse_ref(&at, &r)?);            
      1755 +        inputs.insert(name, parse_input_ref(&at, &r)?);      
      1756      }
      1757      Ok(inputs)
      1758  }
  ⎿  Updated xin/xin-py/py/xin/__init__.py +1 -1
      330          expr = _nix.render_nix(expr)
      331      if flake is None and expr is None:
      332          raise XinError(f"xin.nix({id!r}): give flake= (with at
           tr= or expr=), or expr= over inputs=")
      333 -    conv = _core.convert_fields({"inputs": inputs}, f"{id}: ",
          - whole=True) if inputs is not None else {}                    
      333 +    conv = _core.convert_fields({"inputs": inputs}, f"{id}: ")
          + if inputs is not None else {}                                
      334      return _core.export_as(STATE.declare(id, "nix", {"flake":
           flake, "attr": attr, "expr": expr, **conv}, user_stack()), exp
           ort)
      335 
      336 
  ⎿  Updated xin/xin-py/py/xin/_nix.py +1 -1
      254          ins = _merge_inputs(self.inputs, inputs, f"{id}: input
           s")
      255          if self._configured():
      256              expr = f"xin_base: let xin_pkgs = {self._pkgs()}; 
           in ({expr}) xin_pkgs"
      257 -        conv = convert_fields({"inputs": ins}, f"{id}: ", whol
          -e=True) if ins else {}                                        
      257 +        conv = convert_fields({"inputs": ins}, f"{id}: ") if i
          +ns else {}                                                    
      258          return STATE.declare(id, "nix", {"flake": self.flake,
           "expr": expr, **conv}, user_stack())
      259 
      260      def _pkgs(self) -> str:

● No caller needs whole any more, so I'll take it out again:

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/_core.py'; s=open(p).read()…)
  ⎿      no path to write. `xin.build_text` takes the same arguments and wr
     ites the text in a job,
         where a node's path is known.
     … +20 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +8 -11
      878      return r
      879 
      880 
      881 -def _input(v: object, at: str = "", whole: bool = False) -> An
          -y:                                                            
      882 -    """A build's input in the graph; `whole`: each node's whol
          -e output, as a Nix expression's                               
      883 -    inputs are (no file of an ingest, D-163)."""              
      884 -    ref = _ref if whole else _in_ref                          
      881 +def _input(v: object, at: str = "") -> Any:                   
      882 +    """An input in the graph (of a build or a Nix expression).
          +"""                                                           
      883      if isinstance(v, (list, tuple)):
      886 -        return [ref(x, f"{at}[{i}]") for i, x in enumerate(v)]
          -  # pyright: ignore[reportUnknownVariableType, reportUnknownAr
          -gumentType]                                                   
      884 +        return [_in_ref(x, f"{at}[{i}]") for i, x in enumerate
          +(v)]  # pyright: ignore[reportUnknownVariableType, reportUnkno
          +wnArgumentType]                                               
      885      if isinstance(v, Mapping):
      888 -        return {str(k): ref(x, f"{at}[{k!r}]") for k, x in v.i
          -tems()}  # pyright: ignore[reportUnknownVariableType]         
      889 -    return ref(v, at)                                         
      886 +        return {str(k): _in_ref(x, f"{at}[{k!r}]") for k, x in
          + v.items()}  # pyright: ignore[reportUnknownVariableType]     
      887 +    return _in_ref(v, at)                                     
      888 
      889 
      890  def _refs_in(v: Any) -> Iterator[str]:
     ...
      2248          return repr(self.text)
      2249 
      2250 
      2253 -def convert_fields(fields: dict[str, Any], who: str = "", who
           -le: bool = False) -> dict[str, Any]:                         
      2251 +def convert_fields(fields: dict[str, Any], who: str = "") -> 
           +dict[str, Any]:                                              
      2252      """User values → graph values (references to strings). Te
            mplates are rendered by `build`.
      2255 -    `who` (`"<job id>: "`) starts errors about a value. `whol
           -e`: inputs are whole outputs, as a                           
      2256 -    Nix expression's (`_input`)."""                          
      2253 +    `who` (`"<job id>: "`) starts errors about a value."""   
      2254      out: dict[str, Any] = {}
      2255      for k, v in fields.items():
      2256          if v is None:
     ...
      2269          elif k == "args":
      2270              out[k] = _check_args(v, who)
      2271          elif k == "inputs":
      2275 -            out[k] = {str(name): _input(x, f"{who}inputs[{str
           -(name)!r}]", whole) for name, x in v.items()}                
      2272 +            out[k] = {str(name): _input(x, f"{who}inputs[{str
           +(name)!r}]") for name, x in v.items()}                       
      2273          elif k == "base":
      2274              out[k] = _ref(v, f"{who}base")
      2275          elif k in ("argv", "outputs"):

● A one-file literal could now resolve the same way in inputs=, but that would
  change existing literals, so I'll leave it and only fix the docstring sentence
  that's no longer true:

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/__init__.py'; s=open(p).read()…)
  ⎿          FAIL [   0.125s] (141/375) xin-graph format::tests::field_tabl
     es
         ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ Snapshot Summary ━━━━━━━━━━━━━━━━━
     … +5 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +3 -3
      384        it.
      385      - A literal with **several** files is the directory there:
            `{spec}` is the directory, and
      386        `{spec.path("src/env/__init__.py")}` a file in it.
      387 -    - In `inputs=` and Nix expressions it is **always the dire
          -ctory**, one file or several:                                 
      388 -      inputs are whole store objects, never a path inside one.
          - Add the file name yourself:                                  
      389 -      `"$in_cfg/cfg.toml"` in a script, `"${inputs.cfg}/cfg.to
          -ml"` in Nix.                                                  
      387 +    - In `inputs=` and Nix expressions it is **always the dire
          +ctory**, one file or several                                  
      388 +      (unlike an ingested file, D-163). Add the file name your
          +self: `"$in_cfg/cfg.toml"` in a                               
      389 +      script, `"${inputs.cfg}/cfg.toml"` in Nix.              
      390      """
      391      stack = user_stack()
      392      if isinstance(text, Mapping):
  ⎿  Updated xin/xin-sandbox/src/nix/mod.rs +3 -1
      316          );
      317          let value = match input {
      318              // A path inside it: a string with the tree's cont
           ext, as `"${tree}/sub"`.
      319 -            ExprInput::Inside(_, sub) => format!("({tree}).out
          -Path + {}", nix_string(&format!("/{sub}"))),                  
      319 +            ExprInput::Inside(_, sub) => {                    
      320 +                format!("({tree}).outPath + {}", nix_string(&f
          +ormat!("/{sub}")))                                            
      321 +            }                                                 
      322              _ => tree,
      323          };
      324          attrs.push_str(&format!("{} = {value}; ", nix_string(n
           ame)));

  Ran 2 shell commands (ctrl+o to expand)

● That's the expected change (the new name field). Accepting the snapshot and
  running the whole suite without stopping at the first failure:

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Inline snapshot. I'll edit it directly and delete insta's pending file, which
  is ignored anyway:

● Bash(sed -i '2556s/ingest: drv path | meta/ingest: drv path name | meta/'
      xin-graph/src/format.rs && rm -f xin-graph/src/.format.rs.pending-snap &&
      cargo nextest run…)
  ⎿       Summary [  30.447s] 375 tests run: 375 passed, 2 skipped
  ⎿  Updated xin/xin-graph/src/format.rs +1 -1
      2553          insta::assert_snapshot!(table.join("\n"), @r"
      2554          build: drv script argv args base inputs path outputs
            env salt list_env | meta resources store group trace fork eph
            emeral
      2555          fetch: drv url git sha256 unpack strip rev submodules
             user_agent headers | meta store ephemeral
      2556 -        ingest: drv path | meta                              
      2556 +        ingest: drv path name | meta                         
      2557          literal: drv files executable | meta
      2558          netbuild: drv script argv args base inputs path oh en
            v salt list_env secrets | meta resources store group trace ep
            hemeral hosts
      2559          nix: drv flake attr expr inputs override_inputs | met
            a

● All 375 tests pass, including the Nix one. I'm now looking at an existing
  end-to-end test with a busybox base so I can copy its setup for the new
  behaviour's tests. · summary

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● I'll write an end-to-end test covering a file ingested with xin.here across
  script, t-string, inputs and args, then check that a snapshot clone restores
  it. · summary

  Searched for 2 patterns (ctrl+o to expand)

● Update(xin/xin-cli/tests/program.rs)
  ⎿  Added 70 lines
      1489      fs::write(dir.join("xinfile.py"), program).unwrap();
      1490  }
      1491 
      1492 +/// D-163: an ingested file is held under its name, and is th
           +at file wherever a job gets it:                              
      1493 +/// in a script, as `script=`, in `inputs=` and in `args=`; n
           +ext to it is nothing but itself.                             
      1494 +/// A snapshot's clone gets the file back.                   
      1495 +#[test]                                                      
      1496 +fn an_ingested_file_keeps_its_name() {                       
      1497 +    if !sandbox_tests() {                                    
      1498 +        return;                                              
      1499 +    }                                                        
      1500 +    let tmp = tempfile::tempdir().unwrap();                  
      1501 +    let dir = tmp.path().join("p");                          
      1502 +    write_project(                                           
      1503 +        &dir,                                                
      1504 +        r##"import xin                                       
      1505 +                                                             
      1506 +sh = xin.with_base(xin.ingest("base"))                       
      1507 +tool = xin.ingest(xin.here("tool.sh"))                       
      1508 +a = xin.ingest("raw/a", "data/a.txt")                        
      1509 +sh.build("run", script=tool, export=True)                    
      1510 +sh.build("seen", script=t"""                                 
      1511 +    basename {tool} > out.txt                                
      1512 +    ls $(dirname {tool}) >> out.txt                          
      1513 +    basename $in_c >> out.txt                                
      1514 +    basename "$1" >> out.txt                                 
      1515 +    cat {a} >> out.txt                                       
      1516 +    """, inputs={"c": a}, args=[a], export=True)             
      1517 +"##,                                                         
      1518 +    );                                                       
      1519 +    for applet in ["basename", "ls"] {                       
      1520 +        fs_err::os::unix::fs::symlink("busybox", dir.join("ba
           +se/bin").join(applet)).unwrap();                             
      1521 +    }                                                        
      1522 +    fs::write(dir.join("tool.sh"), "echo ran > out.txt\n").un
           +wrap();                                                      
      1523 +    let o = xin(&dir, &["build"]);                           
      1524 +    assert!(o.status.success(), "{}", text(&o));             
      1525 +    let graph = fs::read_to_string(dir.join("xin.json")).unwr
           +ap();                                                        
      1526 +    assert!(graph.contains(r#""name": "tool.sh""#), "{graph}"
           +);                                                           
      1527 +    assert!(graph.contains(r#""raw/a:out/a.txt""#), "{graph}"
           +);                                                           
      1528 +    assert_eq!(                                              
      1529 +        fs::read_to_string(dir.join("results/run/out.txt")).u
           +nwrap(),                                                     
      1530 +        "ran\n"                                              
      1531 +    );                                                       
      1532 +    assert_eq!(                                              
      1533 +        fs::read_to_string(dir.join("results/seen/out.txt")).
           +unwrap(),                                                    
      1534 +        "tool.sh\ntool.sh\na.txt\na.txt\nA\n"                
      1535 +    );                                                       
      1536 +                                                             
      1537 +    let o = xin(&dir, &["snapshot", "clone", "HEAD", "../clon
           +e"]);                                                        
      1538 +    assert!(o.status.success(), "{}", text(&o));             
      1539 +    assert_eq!(                                              
      1540 +        fs::read_to_string(tmp.path().join("clone/data/a.txt"
           +)).unwrap(),                                                 
      1541 +        "A\n"                                                
      1542 +    );                                                       
      1543 +    assert_eq!(                                              
      1544 +        fs::read_to_string(tmp.path().join("clone/tool.sh")).
           +unwrap(),                                                    
      1545 +        "echo ran > out.txt\n"                               
      1546 +    );                                                       
      1547 +                                                             
      1548 +    // A path inside a file is nothing.                      
      1549 +    fs::write(                                               
      1550 +        dir.join("xinfile.py"),                              
      1551 +        "import xin\nxin.ingest(\"data/a.txt\") / \"x\"\n",  
      1552 +    )                                                        
      1553 +    .unwrap();                                               
      1554 +    let o = xin(&dir, &["eval"]);                            
      1555 +    assert!(                                                 
      1556 +        !o.status.success() && text(&o).contains("is one file
           +, a.txt: there is nothing inside it"),                       
      1557 +        "{}",                                                
      1558 +        text(&o)                                             
      1559 +    );                                                       
      1560 +}                                                            
      1561 +                                                             
      1562  /// D-140: `build_text` writes a node as its path relative to
             the file it is in, so the path
      1563  /// holds in a job that uses the file (the node comes along, 
            as a runtime reference) and in the
      1564  /// store outside the sandbox.

  Ran 1 shell command (ctrl+o to expand)

● It passes, and it checks the job's actual output, so the build really ran. Now
  unit tests for the store, the graph format and the Ref round-trip. First,
  where the existing ones live:

  Listed 1 directory, ran 1 shell command (ctrl+o to expand)

● Adding a store test for named file ingests (layout, stat cache, re-ingest
  after a change, refusing a directory, and GC seeing it at its source), plus a
  Ref::Inside round-trip in the recipe test.

● Bash(python3 - <<'EOF'
      p='xin-store/tests/store.rs'; s=open(p).read()…)
  ⎿  42:#[derive(Clone, Debug, Default)]
     64:#[derive(Clone, Debug)]
     90:#[derive(Clone, Debug)]
     … +12 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-store/tests/store.rs +54
      735      assert_eq!(fs::read_to_string(s.object_path(&f)).unwrap(),
            "1\t3\n");
      736  }
      737 
      738 +/// D-163: a file ingested under a name is a directory holding
          + it under that name, its stat                                 
      739 +/// cached as for any ingest; GC sees it still at its source. 
      740  #[test]
      741 +fn a_file_ingested_under_a_name() {                           
      742 +    use std::ffi::OsStr;                                      
      743 +    use xin_store::Ingested;                                  
      744 +    let tmp = tempfile::tempdir().unwrap();                   
      745 +    let s = new_store(tmp.path());                            
      746 +    let file = tmp.path().join("tool.py");                    
      747 +    fs::write(&file, "print(1)\n").unwrap();                  
      748 +    // A link to it is ingested under the name given, not the 
          +target's.                                                     
      749 +    symlink("tool.py", tmp.path().join("t.py")).unwrap();     
      750 +    let name = Some(OsStr::new("t.py"));                      
      751 +                                                              
      752 +    let (oh, how) = s.ingest_named(&tmp.path().join("t.py"), n
          +ame, &[]).unwrap();                                           
      753 +    assert_eq!(how, Ingested::Copied);                        
      754 +    let obj = s.object_path(&oh);                             
      755 +    assert_eq!(fs::read_to_string(obj.join("t.py")).unwrap(), 
          +"print(1)\n");                                                
      756 +    assert_eq!(fs::read_dir(&obj).unwrap().count(), 1);       
      757 +    assert_eq!(s.ingest_hash(&file, name).unwrap(), (oh, true)
          +);                                                            
      758 +    assert_eq!(                                               
      759 +        s.ingest_named(&file, name, &[]).unwrap(),            
      760 +        (oh, Ingested::Cached)                                
      761 +    );                                                        
      762 +    // Not the bare file's object.                            
      763 +    let (bare, _) = s.ingest(&file).unwrap();                 
      764 +    assert_ne!(bare, oh);                                     
      765 +    assert_eq!(                                               
      766 +        s.ingest_named(&file, name, &[]).unwrap().0,          
      767 +        oh,                                                   
      768 +        "the other ingest of the same path took the stat cache
          +"                                                             
      769 +    );                                                        
      770 +                                                              
      771 +    fs::write(&file, "print(2)\n").unwrap();                  
      772 +    let (oh2, how2) = s.ingest_named(&file, name, &[]).unwrap(
          +);                                                            
      773 +    assert_eq!(how2, Ingested::Copied);                       
      774 +    assert_ne!(oh2, oh);                                      
     … +21 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/exec.rs +5
      2172                      Input::labelled([("s1".to_string(), oh(b"
            3"))]),
      2173                  ),
      2174                  ("tool".to_string(), Input::one(tool)),
      2175 +                // D-163: a path inside an object.           
      2176 +                (                                            
      2177 +                    "file".to_string(),                      
      2178 +                    Input::one(Ref::Inside(oh(b"4"), "a/b.txt
           +".into())),                                                  
      2179 +                ),                                           
      2180              ]
      2181              .into(),
      2182              path: vec!["tool".into()],

● Both pass. Fixing that one misleading assertion message, then on to the
  graph-format error tests. Here's how the existing ones are written:

● Bash(sed -i 's|        "the other ingest of the same path took the stat
      cache"|        "the same object after the bare ingest rewrote the stat
      cache"|' xin-store/tes…)
  ⎿  2726:        errors.push(err(&wrap(
     2730:        errors.push(err(&wrap(r#""f":{"kind":"fetch","drv":{"url"
     :[]}}"#)));
     … +43 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-store/tests/store.rs +1 -1
      765      assert_eq!(
      766          s.ingest_named(&file, name, &[]).unwrap().0,
      767          oh,
      768 -        "the other ingest of the same path took the stat cache
          -"                                                             
      768 +        "the same object after the bare ingest rewrote the sta
          +t cache"                                                      
      769      );
      770 
      771      fs::write(&file, "print(2)\n").unwrap();

  Ran 1 shell command (ctrl+o to expand)

● I'll write a separate test with plain contains checks rather than edit that
  inline snapshot by hand (cargo-insta isn't installed):

● Bash(python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)
  ⎿   Nextest run ID 7abed95b-55ae-41e1-9941-fc684aa08e15 with nextest prof
     ile: default
          Summary [   0.004s] 1 test run: 1 passed, 82 skipped
  ⎿  Updated xin/xin-graph/src/format.rs +60
      2715          "#);
      2716      }
      2717 
      2718 +    /// D-163: an input may be a path inside a node's output;
           + nothing else may, and a Nix                                 
      2719 +    /// node's output has none. An ingest's `name` is a file 
           +name.                                                        
      2720      #[test]
      2721 +    fn paths_inside_outputs() {                              
      2722 +        let g = |nodes: &str| {                              
      2723 +            format!(                                         
      2724 +                r#"{{"xin":1,"nodes":{{"b":{{"kind":"ingest",
           +"drv":{{"path":"x"}}}},                                      
      2725 +                "f":{{"kind":"ingest","drv":{{"path":"t.py","
           +name":"t.py"}}}},                                            
      2726 +                "n":{{"kind":"nix","drv":{{"flake":"github:a/
           +b","attr":"x"}}}},{nodes}}}}}"#                              
      2727 +            )                                                
      2728 +        };                                                   
      2729 +        let ok = parse(&g(                                   
      2730 +            r#""a":{"kind":"build","drv":{"base":"b","script"
           +:"x","inputs":{"i":"f:out/t.py","l":["f:out/t.py"]}}}"#,     
      2731 +        ))                                                   
      2732 +        .unwrap();                                           
      2733 +        let Node::Build(a) = &ok.nodes["a"] else {           
      2734 +            panic!()                                         
      2735 +        };                                                   
      2736 +        assert_eq!(                                          
      2737 +            a.inputs["i"],                                   
      2738 +            InputExpr::One(RefExpr::Node {                   
      2739 +                id: "f".into(),                              
      2740 +                output: "out".into(),                        
      2741 +                sub: Some("t.py".into()),                    
      2742 +            })                                               
      2743 +        );                                                   
      2744 +        assert_eq!(                                          
      2745 +            ok.nodes["f"],                                   
      2746 +            Node::Ingest {                                   
      2747 +                path: "t.py".into(),                         
      2748 +                name: Some("t.py".into()),                   
      2749 +            }                                                
      2750 +        );                                                   
      2751 +        for (nodes, says) in [                               
      2752 +            (                                                
      2753 +                r#""a":{"kind":"build","drv":{"base":"b","scr
           +ipt":"x","inputs":{"i":"f:out/../x"}}}"#,                    
      2754 +                "a.drv.inputs.i: \"f:out/../x\": the path ins
           +ide f:out is relative",                                      
     … +27 lines (ctrl+o to expand)

● The code is finished and tests pass; next I'm updating the docs: a new
  decision D-163 in design.md, the graph-format and store-layout references, the
  ingest docstring, and the how-to page that mentions xin.here, starting by
  checking what they currently say. · summary

  Ran 3 shell commands (ctrl+o to expand)

● Writing the docs and D-163:

● Bash(python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  wrote /project/docs/content/reference/cli.md and /project/docs/content
     /reference/python-api.md (with /project/xin/target_claude/debug/xin)
  ⎿  Updated docs/content/reference/graph-format.md +6
      123  | `"align/s1:stats"` | output `stats` of node `align/s1` |
      124  | `"oh_<64 hex>"` | a literal xin object |
      125  | `"/nix/store/<hash>-<name>"` | a literal Nix store path (mus
           t already be imported) |
      126 +| `"align/s1:out/a/b.txt"` | the path `a/b.txt` inside output 
          +`out` of `align/s1`: only as an input of a build or a Nix expr
          +ession, and not of a Nix node (D-163). The job binds the whole
          + object and sees that path (`$in_<name>`), Nix gets `"${tree}/
          +a/b.txt"` |                                                   
      127 
      128  ## Node kinds
      129 
     ...
      136  A per-file stat cache avoids re-reading unchanged files (D-62)
           . When the data changes, the next
      137  build copies the new content. Output: `out`.
      138 
      139 +`name` (optional, D-163): the data is a file, and `out` a dire
          +ctory holding it under this name                              
      140 +(a file name: no `/`). A store object's own name is its hash, 
          +so a file ingested without a name                             
      141 +loses its own. `xin.ingest` of a file sets it to the file's na
          +me and makes the job's inputs the                             
      142 +file inside (`"raw/a:out/a.txt"`). A path that is no longer a 
          +file fails the node.                                          
      143 +                                                              
      144  ### `reference`: local data used where it is (D-62)
      145  ```json
      146  {"kind": "reference", "drv": {"path": "/data/sequencer/run7"}}
  ⎿  Updated docs/content/reference/store-layout.md +1
      145     "inputs":{"reads":"oh_…",                       // one
      146               "samples":["oh_…","oh_…"],            // list (or
           der matters)
      147               "lab":{"s1":"oh_…"},                  // labelled
      148 +             "tool":"oh_…/tool.py",                // a path i
          +nside an object (D-163)                                       
      149               "py":"/nix/store/…-python3-env"},     // Nix path
      150     "path":["py"],                                  // inputs w
           hose bin/ goes on PATH
      151     "outputs":["out"],"salt":""}
  ⎿  Updated docs/content/how-to/library.md +11
      126      return sh.build("trim", script=t"cutadapt -a file:{adapter
           s} {reads} > out.fq")
      127  ```
      128 
      129 +An ingested file keeps its name: a job sees `{adapters}` as `…
          +/adapters.fa`, alone in its                                   
      130 +directory, also in `inputs=`, `args=` and as `script=`. So a h
          +elper module for the job's own                                
      131 +Python is ingested and imported as itself:                    
      132 +                                                              
      133 +```python                                                     
      134 +helper = xin.ingest(xin.here("helper.py"))                    
      135 +sh.build("plot", script=t"""                                  
      136 +    PYTHONPATH=$(dirname {helper}) python -c 'import helper; h
          +elper.main()'                                                 
      137 +    """)                                                      
      138 +```                                                           
      139 +                                                              
      140  The same code works when the library comes from a node (`xin.u
           se(xin.fetch(…))`): there
      141  `xin.here("adapters.fa")` is a path in that node's output, and
            `xin.ingest` gives it as
      142  `node / "adapters.fa"`, with no node of its own: the fetch pin
           s it already. Such a path is
  ⎿  Updated xin/xin-py/py/xin/__init__.py +4
      498      `under`; an absolute path, or one leaving the project, nee
           ds an id: `xin.ingest("ref/hg38",
      499      "/data/hg38.fa")`. The path may be a `pathlib.Path` (any `
           os.PathLike`).
      500 
      501 +    A file keeps its name (D-163): the object is a directory h
          +olding it, and a job gets the                                 
      502 +    file in it, alone there (`{tool}`, `inputs=`, `args=`, `sc
          +ript=`, Nix inputs):                                          
      503 +    `…/tool.py`, so `PYTHONPATH=$(dirname {tool})` imports it 
          +as `tool`.                                                    
      504 +                                                              
      505      A path next to the code, `xin.ingest(xin.here("adapters.fa
           "))`, is this node in a project
      506      file, but in code from a node (`xin.use(<node>)`) it is th
           e path in that node's output
      507      (`node / "adapters.fa"`), which needs no node of its own;
           any id given is then not used.
  ⎿  Updated docs/design.md +36
      4532  - `ingest` and `reference` return `Node | Output | SubPath` f
            or a `Here` (`@overload`s keep
      4533    `Node` for everything else); the reference generator shows
            the implementation's signature.
      4534 
      4535 +**D-163. An ingested file keeps its name; an input may be a p
           +ath inside an object**                                       
      4536 +(implemented: `scan_named`, `Store::ingest_named` in `xin-sto
           +re/src/ingest.rs`; `Ref::Inside`                             
      4537 +in `xin-sandbox/src/exec.rs`, `ExprInput::Inside` in `nix/mod
           +.rs`; `parse_input_ref` and                                  
      4538 +`Node::Ingest { name }` in `xin-graph/src/format.rs`; `_in_re
           +f` and `_drv` in `xin-py`; the                               
      4539 +tests `an_ingested_file_keeps_its_name` in `xin-cli/tests/pro
           +gram.rs`,                                                    
      4540 +`a_file_ingested_under_a_name` in `xin-store/tests/store.rs`,
           + `paths_inside_outputs`). A store                            
      4541 +object's own name is its hash, so an ingested file lost its n
           +ame: a job got `…/o/<sh>/<hex>`,                             
      4542 +which Python can't import, a tool that looks at extensions ca
           +n't read, and which differed from                            
      4543 +the same file in code from a node (`node / "x.py"`, D-162). D
           +-85 made a literal a directory for                           
      4544 +this reason; an ingest of a file now is one too, and a job ge
           +ts the file in it everywhere.                                
      4545 +- **The graph says so:** an ingest's `drv.name` (a file name)
           + makes `out` a directory holding the                         
      4546 +  file under it. `xin.ingest` sets it for a file (the parent 
           +says, with the `source` answer,                              
      4547 +  whether it is one), to the name as written: a link `tool.py
           + -> v3.py` is `tool.py`. Without a                           
      4548 +  name an ingest is as before, so hand-written graphs keep th
           +eir meaning; and snapshot restore                            
      4549 +  (`xin snapshot clone`) links the path to the file inside th
           +e object, which it couldn't tell                             
      4550 +  from the object alone (a directory holding one file of the 
           +same name).                                                  
      4551 +- **An input may be a path inside an object:** `"<job>:<outpu
           +t>/<path>"` in the graph, as a                               
      4552 +  build's or a Nix expression's input (not a base, a `path=`,
           + nor into a Nix node's output, which                         
      4553 +  is a whole store path). In the recipe it is `"oh_…/<path>"`
           + (`Ref::Inside`): the job binds the                          
      4554 +  object, and `$in_<name>`, `$XIN_INPUTS` and `args` give tha
           +t path; a Nix expression gets                                
      4555 +  `(fetchTree {…}).outPath + "/<path>"`. Recipes without one 
           +are as before: their hashes hold.                            
      4556 +  The path must be in the object, or the job is refused befor
           +e it runs.                                                   
      4557 +- **Python makes every input of a named ingest its file** (`_
           +in_ref`): `{x}` in a script,                                 
      4558 +  `inputs=`, `args=`, `script=x`, a list of them, a `Code` of
           + a project file (`xin.use("lib/x.py")`                       
      4559 +  as a job's input), Nix inputs. So `$in_x` stays what it was
           +, a file, but now `…/tool.py` alone in                       
      4560 +  its directory: `PYTHONPATH=$(dirname {x})` imports it. A `.
           +path()` into it is an error (it is                           
      4561 +  one file). Reads and `xin.use` of an ingest are served from
           + the project, unchanged.                                     
      4562 +- **The store** hashes a named file as `dir{name: file}` (`sc
           +an_named`); its stat is cached under                         
      4563 +  the name, the path it has in the object, so the stat cache,
           + the copy from the previous object                           
      4564 +  and GC's "still at its source" (`ingest_source_holds`: a ca
           +che of one file whose path isn't                             
      4565 +  empty is a named one) work as for any ingest. `xin check` h
           +ashes it the same way.                                       
      4566 +- **Costs:** every ingested file gets a new object, and the j
           +obs using it run once more.                                  
      4567 +- **Not (yet):** a one-file literal in `inputs=` stays the di
           +rectory (D-85), and a reference of a                         
      4568 +  file keeps no name; both could use the same means. `.path()
           +` in `inputs=` (a path inside any                            
      4569 +  output) is still only for scripts, though the graph has the
           + form now.                                                   
      4570 +                                                             
      4571  **D-138. `xin store attach` repairs the result views** (imple
            mented: `repair_views` in
     … +2 lines (ctrl+o to expand)
  ⎿  … +1 file changed
     docs/content/reference/python-api.md
● The docs are written and regenerated. Final checks: fmt, the full suite,
  clippy, and whatever Python linting the repo has.

  Ran 2 shell commands · 1 failed (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-store/src/ingest.rs'; s=open(p).read()…)
  ⎿  0

     Found 10 errors.
     … +4 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-store/src/ingest.rs +1 -1
      203      let n = name.as_bytes();
      204      check_name(n).pass::<SealError>().pass()?;
      205      if !fs::metadata(root).pass()?.is_file() {
      206 -        return Err(StoreError::Invalid(format!(               
      206 +        Err(StoreError::Invalid(format!(                      
      207              "{}: not a file (a name is for a file, which the o
           bject holds under it)",
      208              root.display()
      209          )))?;

● Clippy is clean. Ruff reports 10 problems, and I'll check whether any are in
  lines I touched:

  Ran 3 shell commands (ctrl+o to expand)

● All ten were there before my change; ruff isn't part of the project's checks.
  Committing:

  Ran 2 shell commands (ctrl+o to expand)

● A file you ingest now keeps its name. xin.ingest(xin.here("tool.py")) makes a
  folder holding just tool.py, and every job input of it points at that file. So
  $in_x is still a file, as before, but now it's …/tool.py alone in its folder.
  That holds for {x} in a script, inputs=, args=, script=x and Nix inputs. A
  Python job can import it:

  tool = xin.ingest(xin.here("tool.py"))
  sh.build("j", script=t"PYTHONPATH=$(dirname {tool}) python -c 'import tool; 
  …'")

  It's in two jj commits; the full suite passes (378 tests) and clippy is clean.

  1. D-162: a Here in a job's text is an error. In a script, args, env, a
     literal's text or build_text, xin.here(...) now stops the evaluation and
     suggests xin.ingest(xin.here('tool.py')). The reference now lists xin.here
     under "Nodes".
  2. D-163: the folder, and inputs that point inside an object.
     - Graph: a file ingest gets "name": "tool.py". The name is the one you
       wrote, so a symlink tool.py -> v3.py stays tool.py. An input can now be
       "job:out/tool.py", which the recipe stores as "oh_…/tool.py".
     - Old graphs and recipes: recipes without such a path keep their hashes,
       and graphs whose ingests have no name mean what they meant before.
     - Code you xin.use: xin.use("lib/x.py") handed to a job as an input also
       gets the file under its name.
     - Store, check and snapshots: the store, xin check, garbage collection and
       xin snapshot clone all handle the folder.
     - Errors: a job whose input path isn't in the object is refused before it
       runs. node / "x" on a single-file ingest is an error, since there is
       nothing inside a file.
     - Tests: a new end-to-end test runs the file as script=, in a script, in
       inputs= and in args=, then restores it from a snapshot clone. There are
       also new store and graph-format tests.

  Cost: every object made from an ingested file changes, so every job that uses
  one reruns once.

  Left as they were (D-163 lists them under "Not (yet)"):
  - A one-file literal in inputs= is still the folder, as D-85 says.
  - A reference to a single file still loses its name.
  - node / "x" is still accepted only in scripts, not in inputs=, even though
    the graph now has a form for it.

  All three could use the same mechanism if you want them.

  The how-to page library.md has a short example of a job importing an ingested
  helper module.

✻ Cogitated for 20m 33s · done Tuesday 3:59 PM

❯ I think references should work the same way.                                  
  as for "node /x" what form did the graph gain for this?                       

● On the graph question: it's the input reference "<job>:<output>/<path>", for
  example "data/run7:out/a.fq". It works for any node's output except a Nix
  node's. It's allowed in a build's inputs (single, list or labelled) and in a
  Nix expression's inputs. In the recipe it becomes "oh_…/a.fq", and the job
  sees $in_x = …/a.fq. Python only emits it for named ingests; inputs={"x": node
  / "a.fq"} is still refused in Python (SubPath → "only usable in a script"),
  although the graph would take it.

  Now references. First I'm looking at how a reference becomes an object.

  Ran 2 shell commands (ctrl+o to expand)

● A reference is a stub at o/<sh>/<oh> that symlinks to the data, and a named
  reference needs the object to be a folder holding name, so I'm checking how
  the sandbox mounts objects and references next. · summary

  Ran 3 shell commands (ctrl+o to expand)

● Referencing files this way would force every existing pin to a "changed" error
  and touch every user of mount_source, so instead I'd name the file at the job
  level and keep objects, pins and xin check unchanged. The same idea could
  also cover ingests and would be simpler than the current plan. · summary

● Answered Claude's questions:
  ⎿  · File references can't become folder objects cheaply: no copy-free folder 
     exists on disk, and every existing xin.lock pin would change. Naming the 
     file at the job works instead: the recipe holds `oh_…` plus the name, and 
     the sandbox binds the file at …/<hex>.d/tool.py. Ingests could switch to 
     the same mechanism. How should I proceed? → Name at the job, both 
     (Recommended)

● Naming will now be set at the job level, with ingested or referenced files
  getting their name in the recipe, so jobs using them rerun once. I'm restoring
  the files that only had the store-wrapping changes first. · summary

● Bash(cd /project && jj log -r '@|@-|@--' --no-graph -T 'change_id.short() ++ "
      " ++ description.first_line() ++ "\n"' 2>/dev/null; jj restore --from @--
      xin/xin-stor…)
  ⎿  mwlrrkxlwqrm
     zoqnmqnnmwno An ingested file keeps its name; an input may be a path i
     nside an object (D-163)
     … +14 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/snapshot.rs +8 -12
      670          let Some(node) = obj(node).filter(|n| s(n, "kind") ==
           "ingest") else {
      671              continue;
      672          };
      673 -        let drv = node.get("drv").and_then(obj);              
      674 -        let path = drv.map(|d| s(d, "path").to_owned()).unwrap
          -_or_default();                                                
      675 -        // D-163: a file ingested under a name is that file in
          - its object.                                                  
      676 -        let name = drv                                        
      677 -            .map(|d| s(d, "name").to_owned())                 
      678 -            .filter(|n| !n.is_empty());                       
      673 +        let path = node                                       
      674 +            .get("drv")                                       
      675 +            .and_then(obj)                                    
      676 +            .map(|d| s(d, "path").to_owned())                 
      677 +            .unwrap_or_default();                             
      678          if !inside(&path) {
      679              continue; // outside the project: still where it w
           as
      680          }
     ...
      688              .and_then(|o| Oh::parse(&o).ok())
      689              .filter(|oh| store.has_object(oh))
      690          {
      692 -            Some(oh) => data.push((path, oh, name)),          
      691 +            Some(oh) => data.push((path, oh)),                
      692              None => no_data.push(path),
      693          }
      694      }
     ...
      730      .pass()?;
      731      let ours = Store::open(&dir.join(".xin/store"), None).pass
           ()?;
      732      ours.advance_head(snap).pass()?;
      734 -    for (path, oh, name) in &data {                           
      733 +    for (path, oh) in &data {                                 
      734          let link = dir.join(path);
      735          let parent = link.parent().expect("in dir");
      736          fs::create_dir_all(parent).pass()?;
      738 -        let mut rel = store                                   
      737 +        let rel = store                                       
      738              .object_path(oh)
      739              .strip_prefix(store.root())
      740              .map(Path::to_owned)
      741              .map_err(|_| err!("object outside the store"))?;
      743 -        if let Some(n) = name {                               
     … +5 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/watch.rs +1 -1
      720          .iter()
      721          .filter_map(|(id, n)| {
      722              let path = match n {
      723 -                Node::Ingest { path, .. } | Node::Reference { 
          -path } => root.join(path),                                    
      723 +                Node::Ingest { path } | Node::Reference { path
          + } => root.join(path),                                        
      724                  n => root.join(n.local_flake()?),
      725              };
      726              Some((id.clone(), fs::canonicalize(&path).unwrap_o
           r(path)))
  ⎿  Updated xin/xin-graph/src/eval/check.rs +4 -11
      192      node: &Node,
      193      inputs: Option<std::collections::BTreeMap<String, xin_sand
           box::ExprInput>>,
      194  ) -> NodeResult {
      195 -    let (kind, path, name) = match node {                     
      196 -        Node::Ingest { path, name } => (SourceKind::Ingest, pa
          -th, name.as_deref()),                                         
      197 -        Node::Reference { path } => (SourceKind::Reference, pa
          -th, None),                                                    
      195 +    let (kind, path) = match node {                           
      196 +        Node::Ingest { path } => (SourceKind::Ingest, path),  
      197 +        Node::Reference { path } => (SourceKind::Reference, pa
          +th),                                                          
      198          _ => return eval_leaf(cx, lock, id, node, inputs),
      199      };
      200      let Some((c, expected)) = cx
     ...
      211      let t0 = std::time::Instant::now();
      212      let checked = cx
      213          .store
      214 -        .check_source(                                        
      215 -            kind,                                             
      216 -            &p,                                               
      217 -            name.map(std::ffi::OsStr::new),                   
      218 -            &expected,                                        
      219 -            id,                                               
      220 -            &c.session,                                       
      221 -        )                                                     
      214 +        .check_source(kind, &p, &expected, id, &c.session)    
      215          .pass()?;
      216      if checked.got != expected {
      217          return Ok((
  ⎿  Updated xin/xin-graph/src/eval/leaf.rs +4 -22
      55          return plan_leaf(cx, plan, lock, id, node, inputs);
      56      }
      57      match node {
      58 -        Node::Ingest { path, name } => {                       
      58 +        Node::Ingest { path } => {                             
      59              let p = cx.root.join(path);
      60              if !p.exists() {
      61                  return failed(format!("{} does not exist", p.di
          splay()));
      62              }
      63 -            if let Some(why) = not_a_file(&p, name) {          
      64 -                return failed(why);                            
      65 -            }                                                  
      66 -            let name = name.as_deref().map(std::ffi::OsStr::new
         -);                                                             
      67 -            let (oh, how) = cx.store.ingest_named(&p, name, cx.
         -attached).pass()?;                                             
      63 +            let (oh, how) = cx.store.ingest_from(&p, cx.attache
         +d).pass()?;                                                    
      64              Ok((Status::Ingested { oh, how }, out(Ref::Object(o
          h))))
      65          }
      66          Node::Literal { files } => {
     ...
      215          ))
      216      };
      217      match node {
      222 -        Node::Ingest { path, name } => {                      
      218 +        Node::Ingest { path } => {                            
      219              let p = cx.root.join(path);
      220              if !p.exists() {
      221                  return failed(format!("{} does not exist", p.d
           isplay()));
      222              }
      227 -            if let Some(why) = not_a_file(&p, name) {         
      228 -                return failed(why);                           
      229 -            }                                                 
      230 -            let name = name.as_deref().map(std::ffi::OsStr::ne
          -w);                                                           
      231 -            let (oh, unchanged) = cx.store.ingest_hash(&p, nam
          -e).pass()?;                                                   
      223 +            let (oh, unchanged) = cx.store.ingest_hash(&p).pas
          +s()?;                                                         
      224              let how = if cx.available(&oh) {
      225                  if unchanged {
      226                      Ingested::Cached
     ...
      408  }
      409 
      410  /// The OH a literal's files (D-85) would be committed as.
      419 -/// An ingest with a `name` is of a file (D-163): the program 
          -saw one when it declared it.                                  
     … +12 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-store/src/ingest.rs +18 -144
      189      Ok(out)
      190  }
      191 
      192 -/// [`scan`], but with a `name` the file at `root` is hashed a
          -s a directory holding it under                                
      193 -/// that name (D-163): an ingested file keeps its name. Its st
          -at is kept under `name`, its path                             
      194 -/// in the object. With a name, `root` must be a file.        
      195 -pub fn scan_named(                                            
      196 -    root: &Path,                                              
      197 -    name: Option<&std::ffi::OsStr>,                           
      198 -    prev: &BTreeMap<Vec<u8>, FileStat>,                       
      199 -) -> Result<Scan> {                                           
      200 -    let Some(name) = name else {                              
      201 -        return scan(root, prev);                              
      202 -    };                                                        
      203 -    let n = name.as_bytes();                                  
      204 -    check_name(n).pass::<SealError>().pass()?;                
      205 -    if !fs::metadata(root).pass()?.is_file() {                
      206 -        Err(StoreError::Invalid(format!(                      
      207 -            "{}: not a file (a name is for a file, which the o
          -bject holds under it)",                                       
      208 -            root.display()                                    
      209 -        )))?;                                                 
      210 -    }                                                         
      211 -    let mut s = scan(root, &unnamed(prev, n))?;               
      212 -    s.files = s.files.into_values().map(|f| (n.to_vec(), f)).c
          -ollect();                                                     
      213 -    s.read = s.read.into_iter().map(|_| n.to_vec()).collect();
      214 -    s.node = Node::dir([(n.to_vec(), s.node)])                
      215 -        .pass::<SealError>()                                  
      216 -        .pass()?;                                             
      217 -    Ok(s)                                                     
      218 -}                                                             
      219 -                                                              
      220 -/// The stat of the file kept under `name` ([`scan_named`]), a
          -s the stat of a root that is a file.                          
      221 -fn unnamed(files: &BTreeMap<Vec<u8>, FileStat>, name: &[u8]) -
          -> BTreeMap<Vec<u8>, FileStat> {                               
      222 -    files                                                     
      223 -        .get(name)                                            
      224 -        .map(|f| (Vec::new(), f.clone()))                     
      225 -        .into_iter()                                          
      226 -        .collect()                                            
      227 -}                                                             
      228 -                                                              
     … +196 lines (ctrl+o to expand)
  ⎿  … +2 files changed
     xin/xin-store/src/source_check.rs
     xin/xin-store/tests/store.rs
  ⎿  You've hit your weekly limit · resets 12am (Europe/Berlin)

● Usage limit reached · set to continue automatically at 12am

● Automatic continue cancelled · /rate-limit-options to wait again

❯ /rate-limit-options                                                           
  ⎿  Claude Code will continue automatically at 12am. Keep this session open; it
     may still pause for permission prompts.

❯ /remote-control 

● Usage limit reset · Continuing automatically

● Picking up after the revert. Ingests are back to plain objects in the store.
  Next, take the name field off the graph's ingest node:

● Bash(cd /project/xin && python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)
  ⎿  725:fn parse_input_ref(at: &str, s: &str) -> Result<RefExpr> {
     726-    let Some((id, rest)) = s
     727-        .split_once(':')
     … +28 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +8 -34
      209 
      210  #[derive(Clone, Debug, PartialEq, Eq)]
      211  pub enum Node {
      212 -    /// Local data, relative to the project root (or absolute)
          -. Output: `out`; with a `name`,                               
      213 -    /// the data is a file and `out` a directory holding it un
          -der that name (D-163).                                        
      212 +    /// Local data, relative to the project root (or absolute)
          +. Output: `out`.                                              
      213      Ingest {
      214          path: PathBuf,
      216 -        name: Option<String>,                                 
      215      },
      216      /// Local data used where it is, its content pinned in `xi
           n.lock` (D-62). Output: `out`.
      217      Reference {
     ...
      844      path: String,
      845  }
      846 
      849 -#[derive(Deserialize)]                                        
      850 -#[serde(deny_unknown_fields)]                                 
      851 -struct IngestDrv {                                            
      852 -    path: String,                                             
      853 -    name: Option<String>,                                     
      854 -}                                                             
      855 -                                                              
      847  #[derive(Deserialize)]
      848  #[serde(deny_unknown_fields)]
      849  struct NixDrv {
     ...
      1088              without(fields_of::<BuildDrv>(), &["outputs"]),
      1089              without(fields_of::<BuildMeta>(), &["fork"]),
      1090          ),
      1100 -        "ingest" => (fields_of::<IngestDrv>().to_vec(), vec![
           -]),                                                          
      1101 -        "reference" => (fields_of::<PathDrv>().to_vec(), vec!
           -[]),                                                         
      1091 +        "ingest" | "reference" => (fields_of::<PathDrv>().to_
           +vec(), vec![]),                                              
      1092          "literal" => (fields_of::<LiteralDrv>().to_vec(), vec
            ![]),
      1093          "nix" => (fields_of::<NixDrv>().to_vec(), vec![]),
      1094          "fetch" => (
     ...
      1574      let drv = raw.drv;
      1575      let at = |k: &str| format!("{id}.drv.{k}");
      1576      Ok(match raw.kind.as_str() {
      1587 -        "ingest" => {                                        
      1588 -            let (d, NoMeta {}): (IngestDrv, _) = node_parts(i
           -d, drv, raw.meta)?;                                          
      1589 -            if d.path.is_empty() {                           
     … +38 lines (ctrl+o to expand)

● Now the graph's @name form. RefExpr::Node gets a named field next to sub, and
  parse_input_ref reads …@<name>:

  Searched for 1 pattern (ctrl+o to expand)

● I'll replace sub: Option<String> with an at: Option<At>, where At is either
  Inside(path) or Named(name), so a reference can't carry both:

  Ran 2 shell commands (ctrl+o to expand)

● The script stopped before writing anything: rustfmt had reflowed one of the
  blocks it was looking for. Checking its current layout:

  Searched for 1 pattern (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)  ⎿  ok
  ⎿  Updated xin/xin-graph/src/format.rs +45 -24
      300              return g.clone();
      301          }
      302          let r = |r: &RefExpr| match r {
      303 -            RefExpr::Node { id, output, sub } => Value::str(ma
          -tch sub {                                                     
      303 +            RefExpr::Node { id, output, at } => Value::str(mat
          +ch at {                                                       
      304                  None => format!("{id}:{output}"),
      305 -                Some(sub) => format!("{id}:{output}/{sub}"),  
      305 +                Some(At::Inside(sub)) => format!("{id}:{output
          +}/{sub}"),                                                    
      306 +                Some(At::Named(name)) => format!("{id}:{output
          +}@{name}"),                                                   
      307              }),
      308              RefExpr::Object(oh) => Value::id(*oh),
      309              RefExpr::Nix(p) => Value::str(p.as_str()),
     ...
      405  /// A reference in the graph: another node's output, or a lite
           ral object or Nix path.
      406  #[derive(Clone, Debug, PartialEq, Eq)]
      407  pub enum RefExpr {
      407 -    /// `sub`: a path inside the output, which a build's input
          - may name                                                     
      408 -    /// (`"<job>:<output>/<path>"`, D-163): the job sees that 
          -path.                                                         
      408 +    /// `at`: what of the output an input names (D-163); `None
          +`: all of it.                                                 
      409      Node {
      410          id: String,
      411          output: String,
      412 -        sub: Option<String>,                                  
      412 +        at: Option<At>,                                       
      413      },
      414      Object(Oh),
      415      Nix(NixPath),
      416  }
      417 
      418 +/// What of a node's output an input of a build or a Nix expre
          +ssion names (D-163).                                          
      419  #[derive(Clone, Debug, PartialEq, Eq)]
      420 +pub enum At {                                                 
      421 +    /// `"<job>:<output>/<path>"`: a path inside the output; t
          +he job sees that path.                                        
      422 +    Inside(String),                                           
      423 +    /// `"<job>:<output>@<name>"`: the output, a file, which t
          +he job sees under this name, alone                            
      424 +    /// in its directory (an ingested or referenced file).    
      425 +    Named(String),                                            
      426 +}                                                             
      427 +                                                              
      428 +#[derive(Clone, Debug, PartialEq, Eq)]                        
      429  pub enum InputExpr {
     … +90 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/eval/build.rs +8 -6
      11 
      12  use super::estimates::Learned;
      13  use super::{Context, NodeResult, Settled, Status, check, failed
          _ih};
      14 -use crate::format::{BuildNode, InputExpr, RefExpr};            
      14 +use crate::format::{At, BuildNode, InputExpr, RefExpr};        
      15 
      16  /// A build node whose inputs are known: its job and IH.
      17  #[derive(Clone)]
     ...
      128          .collect()
      129  }
      130 
      131 -/// A reference's value, once its node is done. A path inside 
          -an output (D-163) is inside its                               
      132 -/// object; a node's value is never a path inside one, and a N
          -ix node's has none (`check_refs`).                            
      131 +/// A reference's value, once its node is done. A path inside 
          +an output or a name (D-163) is                                
      132 +/// one of its object; a node's value is never one already, an
          +d a Nix node's takes none                                     
      133 +/// (`check_refs`).                                           
      134  pub(super) fn resolve_ref(r: &RefExpr, values: &HashMap<String
           , BTreeMap<String, Ref>>) -> Ref {
      135      match r {
      135 -        RefExpr::Node { id, output, sub } => match (&values[id
          -][output], sub) {                                             
      136 +        RefExpr::Node { id, output, at } => match (&values[id]
          +[output], at) {                                               
      137              (v, None) => v.clone(),
      137 -            (Ref::Object(oh), Some(sub)) => Ref::Inside(*oh, s
          -ub.clone()),                                                  
      138 -            (v, Some(_)) => unreachable!("a path inside {v:?}"
          -),                                                            
      138 +            (Ref::Object(oh), Some(At::Inside(sub))) => Ref::I
          +nside(*oh, sub.clone()),                                      
      139 +            (Ref::Object(oh), Some(At::Named(name))) => Ref::N
          +amed(*oh, name.clone()),                                      
      140 +            (v, Some(_)) => unreachable!("{v:?} with {at:?}"),
      141          },
      142          RefExpr::Object(oh) => Ref::Object(*oh),
      143          RefExpr::Nix(p) => Ref::Nix(p.clone()),

● Graph done. Next is Ref::Named in the sandbox. Before writing it, I'm checking
  how /xin-<nonce>/o is set up, because the file will be bound at a new path,
  o/<sh>/<hex>.d/<name>.

  Ran 1 shell command (ctrl+o to expand)

● Bwrap's tmpfs root lets --ro-bind create the parent folders, so I'll add each
  named file to the sandbox's objects list as a mount, which fork hosts will
  pick up; checking how they read that list now. · summary

  Ran 1 shell command (ctrl+o to expand)

● Fork hosts don't touch that list. Writing Ref::Named:

  Ran 1 shell command (ctrl+o to expand)

● rustfmt had reflowed that line too. This time I'll keep the edit script in the
  scratchpad so a retry doesn't mean pasting it all again.

  Searched for 2 patterns (ctrl+o to expand)

● Bash(mkdir -p /tmp/claude/claude-1001/s/284439250118/scratchpad && cat >
      /tmp/claude/claude-1001/s/284439250118/scratchpad/named.py <<'EOF'
      p='xin-sandbox/src/exec.r…)
  ⎿  ok
     error[E0004]: non-exhaustive patterns: `exec::Ref::Named(_, _)` not co
     vered
     … +10 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/exec.rs +47 -7
      152      /// ingest holds under its name). The path is relative, `/
           `-separated, without empty, `.` or
      153      /// `..` segments ([`inside_ok`]).
      154      Inside(Oh, String),
      155 +    /// An object that is a file, seen under a name, alone in 
          +its directory (an ingested or                                 
      156 +    /// referenced file, D-163): the job sees `<sh>/<hex>.d/<n
          +ame>`. The name is a file name                                
      157 +    /// (no `/`).                                             
      158 +    Named(Oh, String),                                        
      159  }
      160 
      161 +/// Where a [`Ref::Named`] is, below `/xin-<nonce>/o/`: `<sh>/
          +<hex>.d/<name>`, beside the object                            
      162 +/// (a `.d` is never an object's name).                       
      163 +fn named_path(oh: &Oh, name: &str) -> String {                
      164 +    format!("{}.d/{name}", oh.digest.sharded_path())          
      165 +}                                                             
      166 +                                                              
      167  /// Whether `sub` can be the path of a [`Ref::Inside`]: relati
           ve, `/`-separated, without empty,
      168  /// `.` or `..` segments, and without NUL.
      169  pub fn inside_ok(sub: &str) -> bool {
     ...
      193              Ref::Object(id) => id.serialize(s),
      194              Ref::Nix(p) => p.serialize(s),
      195              Ref::Inside(id, sub) => format!("{id}/{sub}").seri
           alize(s),
      196 +            Ref::Named(id, name) => format!("{id}@{name}").ser
          +ialize(s),                                                    
      197          }
      198      }
      199  }
     ...
      204          let s = String::deserialize(d)?;
      205          if s.starts_with('/') {
      206              NixPath::new(&s).map(Ref::Nix).map_err(D::Error::c
           ustom)
      207 +        } else if let Some((id, name)) = s.split_once('@') {  
      208 +            if name.contains('/') || !inside_ok(name) {       
      209 +                return Err(D::Error::custom(format!("{s:?}: a 
          +bad name after `@`")));                                       
      210 +            }                                                 
      211 +            let id = Oh::parse(id).map_err(D::Error::custom)?;
      212 +            Ok(Ref::Named(id, name.to_owned()))               
      213          } else if let Some((id, sub)) = s.split_once('/') {
      214              if !inside_ok(sub) {
      215                  return Err(D::Error::custom(format!(
     ...
      228      /// The xin object it binds.
      229      pub fn object(&self) -> Option<Oh> {
      230          match self {
     … +86 lines (ctrl+o to expand)

● A Nix expression gets a named file as the file itself: Nix stores a fetched
  file as …-source anyway, so the name can't reach it.

● Bash(python3 - <<'EOF'
      p='xin-sandbox/src/nix/mod.rs'; s=open(p).read()…)
  ⎿  error[E0004]: non-exhaustive patterns: `&xin_sandbox::Ref::Named(_, _)
     ` not covered
        --> xin-cli/src/accessed.rs:153:11
     … +28 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/nix/mod.rs +2
      249              crate::Ref::Object(oh) => ExprInput::Object(oh),
      250              crate::Ref::Nix(p) => ExprInput::Nix(p),
      251              crate::Ref::Inside(oh, sub) => ExprInput::Inside(o
           h, sub),
      252 +            // D-163: Nix stores a fetched file as `…-source`:
          + it gets the file, not the name.                              
      253 +            crate::Ref::Named(oh, _) => ExprInput::Object(oh),
      254          }
      255      }
      256  }
  ⎿  (timeout 10m)

● Bash(python3 - <<'EOF'
      p='xin-cli/src/accessed.rs'; s=open(p).read()…)
  ⎿  1930-    let locate = |p: &'_ [u8]| -> Option<String> {
     1931-        if let Some(rest) = p.strip_prefix(objects.as_bytes()) {
     1932-            // <sh>/<hex>[/…]; `_out/…` (the outputs) is no input
     … +7 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/accessed.rs +1 -1
      151  /// The key of a ref in `accessed.objects`.
      152  fn ref_key(r: &Ref) -> String {
      153      match r {
      154 -        Ref::Object(id) | Ref::Inside(id, _) => id.to_string()
          -,                                                             
      154 +        Ref::Object(id) | Ref::Inside(id, _) | Ref::Named(id, 
          +_) => id.to_string(),                                         
      155          Ref::Nix(p) => p.as_str().to_owned(),
      156      }
      157  }
  ⎿  Updated xin/xin-cli/src/job.rs +3 -2
      568  impl Shown {
      569      fn new(store: &Store, what: &BTreeMap<String, String>, r:
           &Ref) -> Shown {
      570          let (key, path) = match r {
      571 -            Ref::Object(oh) => (oh.to_string(), store.object_p
          -ath(oh)),                                                     
      571 +            Ref::Object(oh) | Ref::Named(oh, _) => (oh.to_stri
          +ng(), store.object_path(oh)),                                 
      572              Ref::Inside(oh, sub) => (oh.to_string(), store.obj
           ect_path(oh).join(sub)),
      573              Ref::Nix(p) => (p.as_str().to_owned(), p.as_path()
           .to_path_buf()),
      574          };
     ...
      595              match &self.r {
      596                  Ref::Object(oh) => Value::id(*oh),
      597                  Ref::Inside(oh, sub) => Value::str(format!("{o
           h}/{sub}")),
      598 +                Ref::Named(oh, name) => Value::str(format!("{o
          +h}@{name}")),                                                 
      599                  Ref::Nix(p) => Value::str(p.as_str()),
      600              },
      601          );
     ...
      665      };
      666      matches!(
      667          recipe.inputs.get(name),
      667 -        Some(Input::One(Ref::Object(_) | Ref::Inside(..)))    
      668 +        Some(Input::One(Ref::Object(_) | Ref::Inside(..) | Ref
          +::Named(..)))                                                 
      669      )
      670      .then_some((name, sub))
      671  }
  ⎿  (timeout 10m)

● The accessed-files tracker must also count reads of <hex>.d/<name> as the
  object's:

● Bash(python3 - <<'EOF'
      p='xin-sandbox/src/exec.rs'; s=open(p).read()…)
  ⎿  Updated xin/xin-sandbox/src/exec.rs +3 -1
      1929      }
      1930      let locate = |p: &'_ [u8]| -> Option<String> {
      1931          if let Some(rest) = p.strip_prefix(objects.as_bytes()
            ) {
      1932 -            // <sh>/<hex>[/…]; `_out/…` (the outputs) is no i
           -nput and doesn't parse.                                      
      1932 +            // <sh>/<hex>[/…], or a named file <sh>/<hex>.d/<
           +name> (D-163); `_out/…` (the                                 
      1933 +            // outputs) is no input and doesn't parse.       
      1934              let hex = rest.split(|&b| b == b'/').nth(1)?;
      1935 +            let hex = hex.strip_suffix(b".d").unwrap_or(hex);
      1936              let oh = Oh::new(Digest::from_hex(std::str::from_
            utf8(hex).ok()?).ok()?);
      1937              prep.closure.contains(&oh).then(|| oh.to_string()
            )
      1938          } else if let (Some(rest), Ref::Object(base)) = (p.st
            rip_prefix(b"/xin-base"), &job.base) {

● Rust builds. Now Python. The file's name must stay out of the node's drv, so
  I'll keep it beside the node declaration. Looking at what NodeDef holds:

  Ran 1 shell command (ctrl+o to expand)

● I'll add a file slot to NodeDef (the name of the file an ingest or reference
  holds, or None). It's set after the node is declared and never written to the
  graph:

● Bash(python3 - <<'EOF'
      p='_core.py'; s=open(p).read()…)
  ⎿  53:from ._core import (
  ⎿  Updated xin/xin-py/py/xin/_core.py +18 -12
      359          if not re.fullmatch(r"[A-Za-z0-9._+@%=,:/-]+", sub):
      360              raise XinError(f"{of!r}.path({sub!r}): only letter
           s, digits and ._+@%=,:-/ (it goes into a script unquoted)")
      361          if (isinstance(of, Node) or of.name == "out") and (nam
           e := ingested_file(of.id)) is not None:
      362 -            raise XinError(f"{of!r}.path({sub!r}): {of!r} is o
          -ne file, {name}: there is nothing inside it; use it as it is")
      362 +            raise XinError(f"{of!r}.path({sub!r}): {of!r} is a
          + file, {name}: there is nothing inside it; use it as it is")  
      363          self.of, self.sub = of, sub
      364 
      365      def __truediv__(self, sub: str) -> SubPath:
     ...
      580              return _ref(self.source)
      581          id = f"code/{self.name}"
      582          if id not in STATE.nodes:
      583 -            drv = {"path": self.source}                       
      583 +            n = STATE.declare(id, "ingest", {"path": self.sour
          +ce}, user_stack(), absolute=True)                             
      584              if source_is_file(self.source):
      585 -                drv["name"] = os.path.basename(self.source)  #
          - D-163: `import` finds it by its name                         
      586 -            STATE.declare(id, "ingest", drv, user_stack(), abs
          -olute=True)                                                   
      585 +                name_file(n, self.source)  # D-163: `import` f
          +inds it by its name                                           
      586          return id
      587 
      588      def __repr__(self) -> str:
     ...
      860 
      861 
      862  def ingested_file(job: str) -> str | None:
      864 -    """The name of the file the ingest `job` holds (D-163), `N
          -one` for any other node."""                                   
      863 +    """The name of the file the ingest or reference `job` is o
          +f (D-163), `None` for any other                               
      864 +    node."""                                                  
      865      n = STATE.nodes.get(job)
      866 -    if n is None or n.kind != "ingest":                       
      867 -        return None                                           
      868 -    return STATE.effective(n).get("name")                     
      866 +    return None if n is None else n.file                      
      867 
      868 
      869 +def name_file(node: Node, path: str) -> None:                 
      870 +    """An ingest or reference of the file at `path` is seen by
          + jobs under its name, as written                              
      871 +    (a link `tool.py -> v3.py` is `tool.py`), alone in its dir
          +ectory (D-163)."""                                            
      872 +    STATE.nodes[node.id].file = os.path.basename(path.rstrip("
          +/"))                                                          
      873 +                                                              
      874 +                                                              
      875  def _in_ref(v: object, at: str = "") -> str:
     … +28 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +7 -7
      450          path = os.fspath(path)
      451          stack = user_stack()
      452          file = _there(kind, f"{id!r}, {path!r}", path, stack)
      453 -        return STATE.declare(id, kind, _drv(kind, path, file),
          - stack)                                                       
      453 +        return _named(STATE.declare(id, kind, {"path": path}, 
          +stack), path, file)                                           
      454      # One argument: the path, which is also the job id. Not un
           der the current prefix: the data
      455      # is the same wherever it is used, so it is one node.
      456      path = os.fspath(id)
     ...
      463      path = "/".join(parts)
      464      stack = user_stack()
      465      file = _there(kind, repr(os.fspath(id)), path, stack)
      466 -    return STATE.declare("/" + path, kind, _drv(kind, path, fi
          -le), stack)                                                   
      466 +    return _named(STATE.declare("/" + path, kind, {"path": pat
          +h}, stack), path, file)                                       
      467 
      468 
      469 -def _drv(kind: str, path: str, file: bool) -> dict[str, str]: 
      470 -    """An ingest of a file holds it under its name (D-163): jo
          -bs get `<object>/<name>`."""                                  
      471 -    if kind == "ingest" and file:                             
      472 -        return {"path": path, "name": os.path.basename(path)} 
      473 -    return {"path": path}                                     
      469 +def _named(node: Node, path: str, file: bool) -> Node:        
      470 +    """A file is seen by jobs under its name (D-163)."""      
      471 +    if file:                                                  
      472 +        _core.name_file(node, path)                           
      473 +    return node                                               
      474 
      475 
      476  def _there(kind: str, args: str, path: str, stack: _core.Stack
           ) -> bool:

● Now the docstrings. They still describe folder objects, and reference should
  say the same:

● Bash(python3 - <<'EOF'
      p='__init__.py'; s=open(p).read()…)
  ⎿      fn paths_inside_outputs() {
             let g = |nodes: &str| {
                 format!(
     … +53 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +5 -4
      498      `under`; an absolute path, or one leaving the project, nee
           ds an id: `xin.ingest("ref/hg38",
      499      "/data/hg38.fa")`. The path may be a `pathlib.Path` (any `
           os.PathLike`).
      500 
      501 -    A file keeps its name (D-163): the object is a directory h
          -olding it, and a job gets the                                 
      502 -    file in it, alone there (`{tool}`, `inputs=`, `args=`, `sc
          -ript=`, Nix inputs):                                          
      503 -    `…/tool.py`, so `PYTHONPATH=$(dirname {tool})` imports it 
          -as `tool`.                                                    
      501 +    A file keeps its name in jobs (D-163): they see it as `…/t
          +ool.py`, alone in its directory                               
      502 +    (`{tool}`, `inputs=`, `args=`, `script=`), so `PYTHONPATH=
          +$(dirname {tool})` imports it as                              
      503 +    `tool`. The object is the file; a Nix expression gets just
          + that.                                                        
      504 
      505      A path next to the code, `xin.ingest(xin.here("adapters.fa
           "))`, is this node in a project
      506      file, but in code from a node (`xin.use(<node>)`) it is th
           e path in that node's output
     ...
      525      the data changes, the node fails until `xin lock update <i
           d>` accepts the new content.
      526 
      527      The id may be left out as for `ingest`: `xin.reference("da
           ta/run7")`. The path must exist
      528 -    when the node is declared, as for `ingest`; `xin.here` wor
          -ks as for `ingest`."""                                        
      528 +    when the node is declared, as for `ingest`; a file keeps i
          +ts name in jobs, and `xin.here`                               
      529 +    works, as for `ingest`."""                                
      530      return _data("reference", id, path, export)
      531 
      532 

● Rewriting that graph test for @name:

● Bash(python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)
  ⎿  1496:fn an_ingested_file_keeps_its_name() {
     1497-    if !sandbox_tests() {
     1498-        return;
     … +33 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +30 -21
      2710          "#);
      2711      }
      2712 
      2713 -    /// D-163: an input may be a path inside a node's output;
           - nothing else may, and a Nix                                 
      2714 -    /// node's output has none. An ingest's `name` is a file 
           -name.                                                        
      2713 +    /// D-163: an input may be a path inside a node's output,
           + or the output seen under a name;                            
      2714 +    /// nothing else may, and a Nix node's output takes neith
           +er.                                                          
      2715      #[test]
      2716 -    fn paths_inside_outputs() {                              
      2716 +    fn paths_inside_outputs_and_names() {                    
      2717          let g = |nodes: &str| {
      2718              format!(
      2719                  r#"{{"xin":1,"nodes":{{"b":{{"kind":"ingest",
            "drv":{{"path":"x"}}}},
      2720 -                "f":{{"kind":"ingest","drv":{{"path":"t.py","
           -name":"t.py"}}}},                                            
      2720 +                "f":{{"kind":"ingest","drv":{{"path":"t.py"}}
           +}},                                                          
      2721                  "n":{{"kind":"nix","drv":{{"flake":"github:a/
            b","attr":"x"}}}},{nodes}}}}}"#
      2722              )
      2723          };
      2724          let ok = parse(&g(
      2725 -            r#""a":{"kind":"build","drv":{"base":"b","script"
           -:"x","inputs":{"i":"f:out/t.py","l":["f:out/t.py"]}}}"#,     
      2725 +            r#""a":{"kind":"build","drv":{"base":"b","script"
           +:"x","inputs":{"i":"b:out/t.py","l":["f:out@t.py","f@v@1.py"]
           +}}}"#,                                                       
      2726          ))
      2727          .unwrap();
      2728          let Node::Build(a) = &ok.nodes["a"] else {
      2729              panic!()
      2730          };
      2731 +        let node = |id: &str, at: At| RefExpr::Node {        
      2732 +            id: id.into(),                                   
      2733 +            output: "out".into(),                            
      2734 +            at: Some(at),                                    
      2735 +        };                                                   
      2736          assert_eq!(
      2737              a.inputs["i"],
      2733 -            InputExpr::One(RefExpr::Node {                   
      2734 -                id: "f".into(),                              
      2735 -                output: "out".into(),                        
      2736 -                sub: Some("t.py".into()),                    
      2737 -            })                                               
      2738 +            InputExpr::One(node("b", At::Inside("t.py".into()
           +)))                                                          
      2739          );
     … +49 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/exec.rs +4
      2219                      "file".to_string(),
      2220                      Input::one(Ref::Inside(oh(b"4"), "a/b.txt
            ".into())),
      2221                  ),
      2222 +                (                                            
      2223 +                    "named".to_string(),                     
      2224 +                    Input::one(Ref::Named(oh(b"5"), "tool@1.p
           +y".into())),                                                 
      2225 +                ),                                           
      2226              ]
      2227              .into(),
      2228              path: vec!["tool".into()],

● I'll extend the end-to-end test to cover a referenced file too, and switch its
  graph checks to the @name form:

● Bash(python3 - <<'EOF'
      p='xin-cli/tests/program.rs'; s=open(p).read()…)
  ⎿          FAIL [   0.615s] ( 12/377) xin-cli::program an_ingested_or_ref
     erenced_file_keeps_its_name
          Summary [  30.975s] 377 tests run: 376 passed, 1 failed, 2 skippe
     d
  ⎿  Updated xin/xin-cli/tests/program.rs +17 -8
      1489      fs::write(dir.join("xinfile.py"), program).unwrap();
      1490  }
      1491 
      1492 -/// D-163: an ingested file is held under its name, and is th
           -at file wherever a job gets it:                              
      1493 -/// in a script, as `script=`, in `inputs=` and in `args=`; n
           -ext to it is nothing but itself.                             
      1494 -/// A snapshot's clone gets the file back.                   
      1492 +/// D-163: a job sees an ingested or referenced file under it
           +s name, alone in its directory,                              
      1493 +/// wherever it gets it: in a script, as `script=`, in `input
           +s=` and in `args=`. The object is                            
      1494 +/// the file, so a snapshot's clone gets it back as it is.   
      1495  #[test]
      1496 -fn an_ingested_file_keeps_its_name() {                       
      1496 +fn an_ingested_or_referenced_file_keeps_its_name() {         
      1497      if !sandbox_tests() {
      1498          return;
      1499      }
     ...
      1506  sh = xin.with_base(xin.ingest("base"))
      1507  tool = xin.ingest(xin.here("tool.sh"))
      1508  a = xin.ingest("raw/a", "data/a.txt")
      1509 +r = xin.reference("raw/r", "data/r.txt")                     
      1510  sh.build("run", script=tool, export=True)
      1511  sh.build("seen", script=t"""
      1512      basename {tool} > out.txt
     ...
      1514      basename $in_c >> out.txt
      1515      basename "$1" >> out.txt
      1516      cat {a} >> out.txt
      1517 +    ls $(dirname {r}) >> out.txt                             
      1518 +    cat {r} >> out.txt                                       
      1519      """, inputs={"c": a}, args=[a], export=True)
      1520  "##,
      1521      );
     ...
      1523          fs_err::os::unix::fs::symlink("busybox", dir.join("ba
            se/bin").join(applet)).unwrap();
      1524      }
      1525      fs::write(dir.join("tool.sh"), "echo ran > out.txt\n").un
            wrap();
      1526 +    fs::write(dir.join("data/r.txt"), "R\n").unwrap();       
      1527      let o = xin(&dir, &["build"]);
      1528      assert!(o.status.success(), "{}", text(&o));
      1529      let graph = fs::read_to_string(dir.join("xin.json")).unwr
            ap();
      1526 -    assert!(graph.contains(r#""name": "tool.sh""#), "{graph}"
           -);                                                           
      1527 -    assert!(graph.contains(r#""raw/a:out/a.txt""#), "{graph}"
           -);                                                           
      1530 +    assert!(graph.contains(r#""/tool.sh:out@tool.sh""#), "{gr
           +aph}");                                                      
     … +25 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/job.rs +3 -1
      665      };
      666      matches!(
      667          recipe.inputs.get(name),
      668 -        Some(Input::One(Ref::Object(_) | Ref::Inside(..) | Ref
          -::Named(..)))                                                 
      668 +        Some(Input::One(                                      
      669 +            Ref::Object(_) | Ref::Inside(..) | Ref::Named(..) 
      670 +        ))                                                    
      671      )
      672      .then_some((name, sub))
      673  }
  ⎿  Updated xin/xin-graph/src/format.rs +7 -2
      743              output,
      744              at: Some(what),
      745          }),
      746 -        _ => invalid(at, format!("bad reference {s:?}: only a 
          -node's output takes `@` or `/`")),                            
      746 +        _ => invalid(                                         
      747 +            at,                                               
      748 +            format!("bad reference {s:?}: only a node's output
          + takes `@` or `/`"),                                          
      749 +        ),                                                    
      750      };
      751      if let Some((r, name)) = s.split_once('@') {
      752          if name.contains('/') || !xin_sandbox::exec::inside_ok
           (name) {
      753              return invalid(
      754                  at,
      752 -                format!("{s:?}: the name after `@` is a file n
          -ame (no `/`, not empty, `.` or `..`)"),                       
      755 +                format!(                                      
      756 +                    "{s:?}: the name after `@` is a file name 
          +(no `/`, not empty, `.` or `..`)"                             
      757 +                ),                                            
      758              );
      759          }
      760          return node(r, At::Named(name.to_owned()));
  ⎿  (timeout 10m)

  Ran 2 shell commands (ctrl+o to expand)

● Only my assertion was wrong: the graph writes the id as tool.sh, without the
  leading slash.

● Bash(sed -i 's|r#""/tool.sh:out@tool.sh""#|r#""tool.sh:out@tool.sh""#|'
      xin-cli/tests/program.rs && cargo nextest run -p xin-cli --test program
      an_ingested 2>&1 | gr…)
  ⎿       Summary [   0.355s] 1 test run: 1 passed, 55 skipped
  ⎿  Updated xin/xin-cli/tests/program.rs +1 -1
      1527      let o = xin(&dir, &["build"]);
      1528      assert!(o.status.success(), "{}", text(&o));
      1529      let graph = fs::read_to_string(dir.join("xin.json")).unwr
            ap();
      1530 -    assert!(graph.contains(r#""/tool.sh:out@tool.sh""#), "{gr
           -aph}");                                                      
      1530 +    assert!(graph.contains(r#""tool.sh:out@tool.sh""#), "{gra
           +ph}");                                                       
      1531      assert!(graph.contains(r#""raw/a:out@a.txt""#), "{graph}"
            );
      1532      assert!(graph.contains(r#""raw/r:out@r.txt""#), "{graph}"
            );
      1533      assert!(

● The end-to-end test passes, reference included. Now the docs: D-163, the
  graph-format page and the store-layout page still describe folder objects.

● Bash(cd /project && python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  wrote /project/docs/content/reference/cli.md and /project/docs/content
     /reference/python-api.md (with /project/xin/target_claude/debug/xin)
     129:An ingested file keeps its name: a job sees `{adapters}` as `…/ada
     … +3 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/graph-format.md +3 -4
      124  | `"oh_<64 hex>"` | a literal xin object |
      125  | `"/nix/store/<hash>-<name>"` | a literal Nix store path (mus
           t already be imported) |
      126  | `"align/s1:out/a/b.txt"` | the path `a/b.txt` inside output
           `out` of `align/s1`: only as an input of a build or a Nix expr
           ession, and not of a Nix node (D-163). The job binds the whole
            object and sees that path (`$in_<name>`), Nix gets `"${tree}/
           a/b.txt"` |
      127 +| `"raw/a:out@a.txt"` | output `out` of `raw/a`, a file, seen 
          +under the name `a.txt`, alone in its directory (`…/<hex>.d/a.t
          +xt`; D-163). The same places as a path inside an output; Nix g
          +ets the file. `xin.ingest` and `xin.reference` of a file make 
          +their inputs this |                                           
      128 
      129  ## Node kinds
      130 
     ...
      137  A per-file stat cache avoids re-reading unchanged files (D-62)
           . When the data changes, the next
      138  build copies the new content. Output: `out`.
      139 
      139 -`name` (optional, D-163): the data is a file, and `out` a dire
          -ctory holding it under this name                              
      140 -(a file name: no `/`). A store object's own name is its hash, 
          -so a file ingested without a name                             
      141 -loses its own. `xin.ingest` of a file sets it to the file's na
          -me and makes the job's inputs the                             
      142 -file inside (`"raw/a:out/a.txt"`). A path that is no longer a 
          -file fails the node.                                          
      140 +A store object's own name is its hash, so an ingested file has
          + none of its own; an input can                                
      141 +give it one (`"raw/a:out@a.txt"`, above).                     
      142 
      143  ### `reference`: local data used where it is (D-62)
      144  ```json
  ⎿  Updated docs/content/reference/store-layout.md +2 -1
      145     "inputs":{"reads":"oh_…",                       // one
      146               "samples":["oh_…","oh_…"],            // list (or
           der matters)
      147               "lab":{"s1":"oh_…"},                  // labelled
      148 -             "tool":"oh_…/tool.py",                // a path i
          -nside an object (D-163)                                       
      148 +             "lib":"oh_…/lib/x.py",                // a path i
          +nside an object (D-163)                                       
      149 +             "tool":"oh_…@tool.py",                // a file s
          +een as …/<hex>.d/tool.py (D-163)                              
      150               "py":"/nix/store/…-python3-env"},     // Nix path
      151     "path":["py"],                                  // inputs w
           hose bin/ goes on PATH
      152     "outputs":["out"],"salt":""}
  ⎿  Updated docs/design.md +33 -35
      4532  - `ingest` and `reference` return `Node | Output | SubPath` f
            or a `Here` (`@overload`s keep
      4533    `Node` for everything else); the reference generator shows
            the implementation's signature.
      4534 
      4535 -**D-163. An ingested file keeps its name; an input may be a p
           -ath inside an object**                                       
      4536 -(implemented: `scan_named`, `Store::ingest_named` in `xin-sto
           -re/src/ingest.rs`; `Ref::Inside`                             
      4537 -in `xin-sandbox/src/exec.rs`, `ExprInput::Inside` in `nix/mod
           -.rs`; `parse_input_ref` and                                  
      4538 -`Node::Ingest { name }` in `xin-graph/src/format.rs`; `_in_re
           -f` and `_drv` in `xin-py`; the                               
      4539 -tests `an_ingested_file_keeps_its_name` in `xin-cli/tests/pro
           -gram.rs`,                                                    
      4540 -`a_file_ingested_under_a_name` in `xin-store/tests/store.rs`,
           - `paths_inside_outputs`). A store                            
      4541 -object's own name is its hash, so an ingested file lost its n
           -ame: a job got `…/o/<sh>/<hex>`,                             
      4542 -which Python can't import, a tool that looks at extensions ca
           -n't read, and which differed from                            
      4543 -the same file in code from a node (`node / "x.py"`, D-162). D
           --85 made a literal a directory for                           
      4544 -this reason; an ingest of a file now is one too, and a job ge
           -ts the file in it everywhere.                                
      4545 -- **The graph says so:** an ingest's `drv.name` (a file name)
           - makes `out` a directory holding the                         
      4546 -  file under it. `xin.ingest` sets it for a file (the parent 
           -says, with the `source` answer,                              
      4547 -  whether it is one), to the name as written: a link `tool.py
           - -> v3.py` is `tool.py`. Without a                           
      4548 -  name an ingest is as before, so hand-written graphs keep th
           -eir meaning; and snapshot restore                            
      4549 -  (`xin snapshot clone`) links the path to the file inside th
           -e object, which it couldn't tell                             
      4550 -  from the object alone (a directory holding one file of the 
           -same name).                                                  
      4551 -- **An input may be a path inside an object:** `"<job>:<outpu
           -t>/<path>"` in the graph, as a                               
      4552 -  build's or a Nix expression's input (not a base, a `path=`,
           - nor into a Nix node's output, which                         
      4553 -  is a whole store path). In the recipe it is `"oh_…/<path>"`
           - (`Ref::Inside`): the job binds the                          
      4554 -  object, and `$in_<name>`, `$XIN_INPUTS` and `args` give tha
           -t path; a Nix expression gets                                
      4555 -  `(fetchTree {…}).outPath + "/<path>"`. Recipes without one 
           -are as before: their hashes hold.                            
      4556 -  The path must be in the object, or the job is refused befor
           -e it runs.                                                   
      4557 -- **Python makes every input of a named ingest its file** (`_
           -in_ref`): `{x}` in a script,                                 
      4558 -  `inputs=`, `args=`, `script=x`, a list of them, a `Code` of
           - a project file (`xin.use("lib/x.py")`                       
      4559 -  as a job's input), Nix inputs. So `$in_x` stays what it was
           -, a file, but now `…/tool.py` alone in                       
      4560 -  its directory: `PYTHONPATH=$(dirname {x})` imports it. A `.
           -path()` into it is an error (it is                           
      4561 -  one file). Reads and `xin.use` of an ingest are served from
           - the project, unchanged.                                     
      4562 -- **The store** hashes a named file as `dir{name: file}` (`sc
           -an_named`); its stat is cached under                         
      4563 -  the name, the path it has in the object, so the stat cache,
           - the copy from the previous object                           
      4564 -  and GC's "still at its source" (`ingest_source_holds`: a ca
           -che of one file whose path isn't                             
      4565 -  empty is a named one) work as for any ingest. `xin check` h
           -ashes it the same way.                                       
      4566 -- **Costs:** every ingested file gets a new object, and the j
           -obs using it run once more.                                  
      4567 -- **Not (yet):** a one-file literal in `inputs=` stays the di
           -rectory (D-85), and a reference of a                         
      4568 -  file keeps no name; both could use the same means. `.path()
           -` in `inputs=` (a path inside any                            
      4569 -  output) is still only for scripts, though the graph has the
           - form now.                                                   
      4535 +**D-163. A job sees an ingested or referenced file under its 
           +name; an input may be a path                                 
      4536 +inside an object** (implemented: `Ref::Inside`, `Ref::Named` 
           +and `named_path` in                                          
     … +34 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/python-api.md +5 -4
      67  `under`; an absolute path, or one leaving the project, needs an
           id: `xin.ingest("ref/hg38",
      68  "/data/hg38.fa")`. The path may be a `pathlib.Path` (any `os.Pa
          thLike`).
      69 
      70 -A file keeps its name (D-163): the object is a directory holdin
         -g it, and a job gets the                                       
      71 -file in it, alone there (`{tool}`, `inputs=`, `args=`, `script=
         -`, Nix inputs):                                                
      72 -`…/tool.py`, so `PYTHONPATH=$(dirname {tool})` imports it as `t
         -ool`.                                                          
      70 +A file keeps its name in jobs (D-163): they see it as `…/tool.p
         +y`, alone in its directory                                     
      71 +(`{tool}`, `inputs=`, `args=`, `script=`), so `PYTHONPATH=$(dir
         +name {tool})` imports it as                                    
      72 +`tool`. The object is the file; a Nix expression gets just that
         +.                                                              
      73 
      74  A path next to the code, `xin.ingest(xin.here("adapters.fa"))`,
           is this node in a project
      75  file, but in code from a node (`xin.use(<node>)`) it is the pat
          h in that node's output
     ...
       94  the data changes, the node fails until `xin lock update <id>`
           accepts the new content.
       95 
       96  The id may be left out as for `ingest`: `xin.reference("data/r
           un7")`. The path must exist
       97 -when the node is declared, as for `ingest`; `xin.here` works a
          -s for `ingest`.                                               
       97 +when the node is declared, as for `ingest`; a file keeps its n
          +ame in jobs, and `xin.here`                                   
       98 +works, as for `ingest`.                                       
       99 
      100  ### `xin.here` {#here}
      101 
● The how-to text still holds. Checking for leftovers of the folder version,
  then the final checks:

  Ran 1 shell command (ctrl+o to expand)

● Everything passes (377 tests) and clippy is clean. Committing:

  Ran 1 shell command (ctrl+o to expand)

● References now work the same way as ingests: a job sees a referenced file as
  …/r.txt, alone in its folder. I got there by naming the file in the job's
  input instead of turning it into a folder object, so I reworked the ingest
  side to match. It's committed with jj; all 377 tests pass and clippy is clean.

  How it works now:
  - In the graph: an input written "raw/a:out@a.txt" means "that node's output,
    a file, seen under the name a.txt".
  - In the job: the sandbox shows the file at o/<sh>/<hex>.d/a.txt. $in_x,
    $XIN_INPUTS and args all give that path.
  - In the recipe: the input is "oh_…@a.txt", so the job's hash covers the name.
  - In Python: xin.ingest and xin.reference of a file set the name, as you wrote
    the path (a symlink tool.py -> v3.py stays tool.py). This covers scripts,
    inputs=, args=, script=, lists of those, and xin.use("lib/x.py") code passed
    to a job. Nothing is added to the node, so hand-written graphs mean what
    they meant before.
  - In Nix: a Nix expression gets the file's content but not its name, because
    Nix stores a fetched file as …-source.

  Why not folder objects: a reference's object is a symlink to your data where
  it lies. A folder holding it would need a copy, and hardlinking your files is
  ruled out (D-18). It would also have changed the hash of every file reference
  already pinned in xin.lock.

  What I reverted: the folder objects for ingested files, along with their
  special cases in the store, the snapshot restore and xin check. Objects, lock
  pins, snapshots, xin check and garbage collection are as they were before
  D-163. Jobs that use an ingested or referenced file still rerun once, because
  their recipes now include the name.

  The end-to-end test now covers a referenced file alongside the ingested ones,
  and the graph-format test covers the @name form. I rewrote D-163 and updated
  the reference docs.

  The answer to your node / "x" question: the graph gained
  "<job>:<output>/<path>", for example "data/run7:out/a.fq". The job binds the
  whole object and sees that path, which becomes "oh_…/a.fq" in the recipe. It
  works in build and Nix-expression inputs, but not for a base or for a Nix
  node's output. Python never writes it yet: inputs={"x": node / "a.fq"} is
  still refused there, even though the graph would accept it. Allowing it would
  be a small change in _in_ref; say if you want it.

✻ Churned for 7m 5s · done 12:08 AM

※ recap: You wanted ingested and referenced files to keep their names in jobs; that's done and committed, with all tests passing. Next, if you want it: let `inputs={"x": node / "a.fq"}` work in Python, since the graph already accepts it. (turn off recaps in /config)
  ⎿  Referenced file xin/xin-cli/tests/program.rs
  ⎿  Referenced file xin/xin-sandbox/src/exec.rs
  ⎿  Referenced file xin/xin-graph/src/format.rs
  ⎿  Referenced file xin/xin-graph/src/eval/build.rs

● Compacted while idle, before the prompt cache expired · turn off with 
  "idleCompaction": false in settings.json

❯ a) why not nix nodes? b) if python would go inputs={"x": node / "a.fq"}, we'd 
  still recalculate every time node changes, not every time node/a.fq changes,  
  right?                                                                        

  Searched for 2 patterns (ctrl+o to expand)

● a) Why not Nix nodes. No deep reason: I left it out because it didn't seem
  needed.
  - Path inside: a Nix node's output is a /nix/store/… path, and the job already
    sees that whole path. $in_x/bin/foo reaches anything inside it, and the
    recipe records the store path, which pins all of its contents. So
    "n:out/bin/foo" would only shorten what the job writes. It wouldn't change
    what the job sees or when it reruns. Ref::Inside also holds an xin object
    hash, and a Nix output has none. Adding it would mean a Ref::NixInside
    variant just to append a suffix.
  - Name: a Nix output that is a single file is rare (builtins.toFile,
    writeText). Nix names it <hash>-<name> itself, so there was no obvious use
    for @name.

  If you'd rather have the graph treat every node the same, both are cheap to
  allow. I'd do it if it comes up, not before.

  b) Yes, you're right. With "node:out/a.fq" the recipe holds the whole object's
  hash plus the path (oh_…/a.fq). The job reruns whenever anything in node's
  output changes, even if a.fq is identical. That is the honest result under the
  current rules, because the job binds the whole object and could read b.fq
  beside it. So the form is only about convenience, not finer invalidation.

  There are two ways to make a job rerun only when a.fq changes:

  1. Copy a.fq out in a small job first. That job copies a.fq into its own
     output, and early cutoff then stops downstream reruns when the file hasn't
     changed. It works today, but it copies the file and adds a node.
  2. Key the recipe on the file's own hash. Object hashes are Merkle trees
     (D-7), and the per-file and per-folder hashes are already stored in
     m/<sh>/<oh>.tree. So a.fq's own hash is known without reading the file
     again. The recipe would hold that hash (plus the name). The sandbox would
     find the bytes through the enclosing object, which it records but leaves
     out of the hash, and bind only a.fq, not its neighbours. The job then
     reruns exactly when a.fq changes, with no copy.

     The catch: the recipe would name a hash that isn't an object in the store.
     So everything that follows recipes to their inputs would need a way to find
     the enclosing object: garbage collection, xin check, snapshots, remote
     fetch.

  I'd recommend option 2 if you want node / "a.fq" in inputs= to be worth
  having. It's the version that does what the syntax promises. Shall I work that
  out as a design decision first?

✻ Cogitated for 21s · done 8:28 AM

❯ no, that's a whole nightmare can of worms with regards to the sandboxing. 1.  
  should also work with symlinks, and I think that and maybe a helper in xinkit 
  would just do as well..                                                       
                                                                                
  Can the user set the name on ingest/reference, or does it always come from    
  the path?                                                                     

  Searched for 1 pattern, ran 4 shell commands (ctrl+o to expand)

● The name always comes from the path. ingest and reference take no name
  argument, so a file is named by its path as you wrote it. Symlinks are not
  followed, so xin.ingest("lib/tool.py") with tool.py -> v3.py gives tool.py. To
  get another name you'd need to put a symlink with that name in the project. A
  name="x.py" keyword would be easy to add, because the name is only
  Python-side state on the node (NodeDef.file) that _in_ref writes into each
  @name. The graph and the recipe already take any name. It would be an error
  for a directory. Do you want it?

  A symlink won't give the early cutoff in option 1. A symlink's hash is the
  text it points to (D-7). A link from the small job's output into node's output
  would point to something like ../../<sh>/<oh-of-node>/a.fq. That text
  contains node's hash, so it changes whenever node changes, even when a.fq
  doesn't. Jobs downstream would rerun every time, as they do with
  "node:out/a.fq". Only a copy (or a reflink, where the filesystem has it) cuts
  them off, because then the object's hash is the file's content.

  A helper like extract(node, "a.fq") in xinkit would be fine as a job that
  copies (cp --reflink=auto). With a symlink it would only rename the file. Its
  output would be a file, so it would automatically get the job-side name from
  D-163 too.

✻ Baked for 19s · done 8:31 AM

❯ yes, give ingest & reference a name= for single file references. I'll revisit 
  the symlinks in another session.                                              

  Ran 2 shell commands (ctrl+o to expand)

● Adding name= to ingest and reference now; first the Python side.

● Bash(cd /project/xin/xin-py/py/xin && python3 - <<'EOF'
      import re…)
  ⎿  __init__.py:481:        _core.name_file(node, name or os.path.basename
     (path.rstrip("/")), stack)
     _core.py:123:def source_is_file(path: str) -> bool:
     … +5 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +45 -21
      425 
      426 
      427  def _data(
      428 -    kind: str, id: str | os.PathLike[str], path: str | os.Path
          -Like[str] | None, export: Export                              
      428 +    kind: str, id: str | os.PathLike[str], path: str | os.Path
          +Like[str] | None, export: Export, name: str | None            
      429  ) -> Node | Output | SubPath:
      430 +    if name is not None and (                                 
      431 +        not isinstance(name, str) or name in ("", ".", "..") o
          +r "/" in name or "\0" in name  # pyright: ignore[reportUnneces
          +saryIsInstance]                                               
      432 +    ):                                                        
      433 +        raise XinError(f"xin.{kind}: name={name!r} is not a fi
          +le name (one path segment)\n{where(user_stack(), 'declared')}"
          +)                                                             
      434      if isinstance(h := id if path is None else path, Here) and
            h.at is not None:
      435          # D-162: the data is in the output the code came from,
            which pins it: no node of its own.
      436          if path is not None and not isinstance(id, str):  # py
           right: ignore[reportUnnecessaryIsInstance]
      437              raise XinError(f"xin.{kind}: the job id is a str, 
           not {type(id).__name__}\n{where(user_stack(), 'declared')}")
      438 +        if name is not None:                                  
      439 +            raise XinError(                                   
      440 +                f"xin.{kind}({h!r}, name={name!r}): the path i
          +s in {h.at!r}, which the code came from, "                    
      441 +                f"and keeps its name there\n{where(user_stack(
          +), 'declared')}"                                              
      442 +            )                                                 
      443          if export is not False:
      444              raise XinError(
      445                  f"xin.{kind}({h!r}): the path is in {h.at!r}, 
           which the code came from: "
      446                  f"export that node, not a path in it\n{where(u
           ser_stack(), 'declared')}"
      447              )
      448          return SubPath(h.at, h.sub) if h.sub else h.at
      440 -    return _core.export_as(_project_data(kind, id, path), expo
          -rt)                                                           
      449 +    return _core.export_as(_project_data(kind, id, path, name)
          +, export)                                                     
      450 
      451 
      443 -def _project_data(kind: str, id: str | os.PathLike[str], path:
          - str | os.PathLike[str] | None) -> Node:                      
      452 +def _project_data(kind: str, id: str | os.PathLike[str], path:
          + str | os.PathLike[str] | None, name: str | None) -> Node:    
      453      if path is not None:
      454          if not isinstance(id, str):  # pyright: ignore[reportU
           nnecessaryIsInstance]
      455              raise XinError(
     ...
      459          path = os.fspath(path)
      460          stack = user_stack()
      461          file = _there(kind, f"{id!r}, {path!r}", path, stack)
      453 -        return _named(STATE.declare(id, kind, {"path": path}, 
          -stack), path, file)                                           
      462 +        return _named(kind, STATE.declare(id, kind, {"path": p
          +ath}, stack), path, file, name, stack)                        
      463      # One argument: the path, which is also the job id. Not un
           der the current prefix: the data
     … +93 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +8 -4
      866      return None if n is None else n.file
      867 
      868 
      869 -def name_file(node: Node, path: str) -> None:                 
      870 -    """An ingest or reference of the file at `path` is seen by
          - jobs under its name, as written                              
      871 -    (a link `tool.py -> v3.py` is `tool.py`), alone in its dir
          -ectory (D-163)."""                                            
      872 -    STATE.nodes[node.id].file = os.path.basename(path.rstrip("
          -/"))                                                          
      869 +def name_file(node: Node, name: str, stack: Stack) -> None:   
      870 +    """An ingest or reference of a file is seen by jobs as `na
          +me`, alone in its directory (D-163):                          
      871 +    the path's last segment as written (a link `tool.py -> v3.
          +py` is `tool.py`) or `name=`. One                             
      872 +    node has one name: declaring it again under another is an 
          +error."""                                                     
      873 +    n = STATE.nodes[node.id]                                  
      874 +    if n.file is not None and n.file != name:                 
      875 +        raise XinError(f"{node.id} is declared twice, differen
          +tly:\n    name: {n.file!r} vs {name!r}\n{n.declared()}\n{where
          +(stack, 'again')}")                                           
      876 +    n.file = name                                             
      877 
      878 
      879  def _in_ref(v: object, at: str = "") -> str:

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='_core.py'; s=open(p).read()…)
  ⎿  1496:fn an_ingested_or_referenced_file_keeps_its_name() {
     1497-    if !sandbox_tests() {
     1498-        return;
     … +88 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +3 -2
      580              return _ref(self.source)
      581          id = f"code/{self.name}"
      582          if id not in STATE.nodes:
      583 -            n = STATE.declare(id, "ingest", {"path": self.sour
          -ce}, user_stack(), absolute=True)                             
      583 +            stack = user_stack()                              
      584 +            n = STATE.declare(id, "ingest", {"path": self.sour
          +ce}, stack, absolute=True)                                    
      585              if source_is_file(self.source):
      585 -                name_file(n, self.source)  # D-163: `import` f
          -inds it by its name                                           
      586 +                name_file(n, os.path.basename(self.source), st
          +ack)  # D-163: `import` finds it by its name                  
      587          return id
      588 
      589      def __repr__(self) -> str:

● Now extending the end-to-end test with a renamed reference and the error
  cases.

● Bash(cd /project/xin && python3 - <<'EOF'
      p='xin-cli/tests/program.rs'; s=open(p).read()…)
  ⎿    stdout ───

         running 1 test
     … +25 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +32 -1
      1507  tool = xin.ingest(xin.here("tool.sh"))
      1508  a = xin.ingest("raw/a", "data/a.txt")
      1509  r = xin.reference("raw/r", "data/r.txt")
      1510 +r2 = xin.reference("raw/r2", "data/r.txt", name="ref.txt")   
      1511  sh.build("run", script=tool, export=True)
      1512  sh.build("seen", script=t"""
      1513      basename {tool} > out.txt
     ...
      1517      cat {a} >> out.txt
      1518      ls $(dirname {r}) >> out.txt
      1519      cat {r} >> out.txt
      1520 +    ls $(dirname {r2}) >> out.txt                            
      1521      """, inputs={"c": a}, args=[a], export=True)
      1522  "##,
      1523      );
     ...
      1532      assert!(graph.contains(r#""tool.sh:out@tool.sh""#), "{gra
            ph}");
      1533      assert!(graph.contains(r#""raw/a:out@a.txt""#), "{graph}"
            );
      1534      assert!(graph.contains(r#""raw/r:out@r.txt""#), "{graph}"
            );
      1535 +    assert!(graph.contains(r#""raw/r2:out@ref.txt""#), "{grap
           +h}");                                                        
      1536      assert!(
      1537          !graph.contains(r#""name""#),
      1538          "nodes stay as they were: {graph}"
     ...
      1543      );
      1544      assert_eq!(
      1545          fs::read_to_string(dir.join("results/seen/out.txt")).
            unwrap(),
      1543 -        "tool.sh\ntool.sh\na.txt\na.txt\nA\nr.txt\nR\n"      
      1546 +        "tool.sh\ntool.sh\na.txt\na.txt\nA\nr.txt\nR\nref.txt
           +\n"                                                          
      1547      );
      1548 
      1549      let o = xin(&dir, &["snapshot", "clone", "HEAD", "../clon
            e"]);
     ...
      1569          "{}",
      1570          text(&o)
      1571      );
      1572 +                                                             
      1573 +    // `name=` is for a file, one path segment, and one node 
           +has one name.                                                
      1574 +    for (program, error) in [                                
      1575 +        (                                                    
      1576 +            r#"xin.ingest("data", name="d")"#,               
      1577 +            "data is a directory: only a file takes a name", 
      1578 +        ),                                                   
      1579 +        (                                                    
     … +23 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

● Both references point to identical content, so they share one object and both
  names landed in the same <hex>.d/ folder. I'm giving each name its own folder,
  o/<sh>/<hex>@<name>/<name>, to match the recipe form. · summary

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p='xin-sandbox/src/exec.rs'; s=open(p).read()…)
  ⎿  149:             "tool":"oh_…@tool.py",                // a file seen
     as …/<hex>@tool.py/tool.py (D-163)
  ⎿  Updated xin/xin-sandbox/src/exec.rs +7 -6
      153      /// `..` segments ([`inside_ok`]).
      154      Inside(Oh, String),
      155      /// An object that is a file, seen under a name, alone in 
           its directory (an ingested or
      156 -    /// referenced file, D-163): the job sees `<sh>/<hex>.d/<n
          -ame>`. The name is a file name                                
      156 +    /// referenced file, D-163): the job sees `<sh>/<hex>@<nam
          +e>/<name>`. The name is a file name                           
      157      /// (no `/`).
      158      Named(Oh, String),
      159  }
      160 
      161 -/// Where a [`Ref::Named`] is, below `/xin-<nonce>/o/`: `<sh>/
          -<hex>.d/<name>`, beside the object                            
      162 -/// (a `.d` is never an object's name).                       
      161 +/// Where a [`Ref::Named`] is, below `/xin-<nonce>/o/`: `<sh>/
          +<hex>@<name>/<name>`, beside the                              
      162 +/// object (an object's name has no `@`), a directory per name
          +: the same file named twice in one                            
      163 +/// job is still alone in each.                               
      164  fn named_path(oh: &Oh, name: &str) -> String {
      164 -    format!("{}.d/{name}", oh.digest.sharded_path())          
      165 +    format!("{}@{name}/{name}", oh.digest.sharded_path())     
      166  }
      167 
      168  /// Whether `sub` can be the path of a [`Ref::Inside`]: relati
           ve, `/`-separated, without empty,
     ...
      1930      }
      1931      let locate = |p: &'_ [u8]| -> Option<String> {
      1932          if let Some(rest) = p.strip_prefix(objects.as_bytes()
            ) {
      1932 -            // <sh>/<hex>[/…], or a named file <sh>/<hex>.d/<
           -name> (D-163); `_out/…` (the                                 
      1933 +            // <sh>/<hex>[/…], or a named file <sh>/<hex>@<na
           +me>/<name> (D-163); `_out/…` (the                            
      1934              // outputs) is no input and doesn't parse.
      1935              let hex = rest.split(|&b| b == b'/').nth(1)?;
      1935 -            let hex = hex.strip_suffix(b".d").unwrap_or(hex);
      1936 +            let hex = hex.split(|&b| b == b'@').next()?;     
      1937              let oh = Oh::new(Digest::from_hex(std::str::from_
            utf8(hex).ok()?).ok()?);
      1938              prep.closure.contains(&oh).then(|| oh.to_string()
            )
      1939          } else if let (Some(rest), Ref::Object(base)) = (p.st
            rip_prefix(b"/xin-base"), &job.base) {
  ⎿  Updated docs/content/reference/graph-format.md +1 -1
      124  | `"oh_<64 hex>"` | a literal xin object |
      125  | `"/nix/store/<hash>-<name>"` | a literal Nix store path (mus
           t already be imported) |
      126  | `"align/s1:out/a/b.txt"` | the path `a/b.txt` inside output
           `out` of `align/s1`: only as an input of a build or a Nix expr
           ession, and not of a Nix node (D-163). The job binds the whole
            object and sees that path (`$in_<name>`), Nix gets `"${tree}/
           a/b.txt"` |
      127 -| `"raw/a:out@a.txt"` | output `out` of `raw/a`, a file, seen 
          -under the name `a.txt`, alone in its directory (`…/<hex>.d/a.t
          -xt`; D-163). The same places as a path inside an output; Nix g
          -ets the file. `xin.ingest` and `xin.reference` of a file make 
          -their inputs this |                                           
      127 +| `"raw/a:out@a.txt"` | output `out` of `raw/a`, a file, seen 
          +under the name `a.txt`, alone in its directory (`…/<hex>@a.txt
          +/a.txt`; D-163). The same places as a path inside an output; N
          +ix gets the file. `xin.ingest` and `xin.reference` of a file m
          +ake their inputs this |                                       
      128 
      129  ## Node kinds
      130 
  ⎿  Updated docs/content/reference/store-layout.md +1 -1
      146               "samples":["oh_…","oh_…"],            // list (or
           der matters)
      147               "lab":{"s1":"oh_…"},                  // labelled
      148               "lib":"oh_…/lib/x.py",                // a path i
           nside an object (D-163)
      149 -             "tool":"oh_…@tool.py",                // a file s
          -een as …/<hex>.d/tool.py (D-163)                              
      149 +             "tool":"oh_…@tool.py",                // a file s
          +een as …/<hex>@tool.py/tool.py (D-163)                        
      150               "py":"/nix/store/…-python3-env"},     // Nix path
      151     "path":["py"],                                  // inputs w
           hose bin/ goes on PATH
      152     "outputs":["out"],"salt":""}
  ⎿  Updated docs/design.md +1 -1
      4542  can't read it, and it differed from the same file in code fro
            m a node (`node / "x.py"`, D-162).
      4543  - **The name is the job's, not the object's:** an input `"<jo
            b>:<output>@<name>"` (in the recipe
      4544    `"oh_…@<name>"`, `Ref::Named`) is the object, a file, which
             the sandbox binds once more at
      4545 -  `o/<sh>/<hex>.d/<name>` (beside the objects: a `.d` is neve
           -r one): `$in_x`, `$XIN_INPUTS` and                           
      4545 +  `o/<sh>/<hex>@<name>/<name>` (beside the objects, which hav
           +e no `@`; a directory per name, so a file named twice in one 
           +job is alone in each): `$in_x`, `$XIN_INPUTS` and            
      4546    `args` give that path, alone in its directory. The name is
            in the recipe, so the IH covers
      4547    everything the job sees.
      4548  - **Not a directory object** (what this decision first did, f
            or ingests): a reference is a stub

● Recording name= in D-163, then running the full checks.

● Bash(cd /project && python3 - <<'EOF'
      p='docs/design.md'; s=open(p).read()…)  ⎿          PASS [  29.102s] (377/377) xin-graph::sim fuzz_small_worlds
     ────────────
          Summary [  32.913s] 377 tests run: 376 passed, 1 failed, 2 skippe
     … +4 lines (ctrl+o to expand)
  ⎿  Updated docs/design.md +5
      4556    to `source` (D-137), and names it as the path is written: a
             link `tool.py -> v3.py` is
      4557    `tool.py`. Nothing of it is in the node, so hand-written gr
            aphs keep their meaning. A `.path()`
      4558    into such a node is an error (it is a file). Reads and `xin
            .use` are served from the project.
      4559 +- **`name=` on `xin.ingest` and `xin.reference`** names the f
           +ile otherwise (one path segment;                             
      4560 +  a directory is an error). The object is the same, so only t
           +he jobs' recipes change. One node                            
      4561 +  has one name: the same id declared again under another name
           + is an error, as other fields are                            
      4562 +  (`_diff`). Code from a node keeps its name there (`name=` w
           +ith a `xin.here` into it is an                               
      4563 +  error).                                                    
      4564  - **A path inside an object:** `"<job>:<output>/<path>"` (`"o
            h_…/<path>"`, `Ref::Inside`): the
      4565    job binds the object and sees that path; Nix gets `(fetchTr
            ee {…}).outPath + "/<path>"`. The
      4566    path must be in the object, or the job is refused before it
             runs. Python doesn't make it yet
  ⎿  (timeout 10m)

  Ran 1 shell command (ctrl+o to expand)

● The error works, but it lists the second declaration twice ("also declared"
  and "again"). Fixing that, and the test's expected id.

● Bash(python3 - <<'EOF'
      p='xin-py/py/xin/_core.py'; s=open(p).read()…)
  ⎿          PASS [   0.627s] (1/1) xin-cli::program an_ingested_or_referen
     ced_file_keeps_its_name
     ────────────
     … +15 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +2
      873      node has one name: declaring it again under another is an
           error."""
      874      n = STATE.nodes[node.id]
      875      if n.file is not None and n.file != name:
      876 +        if n.also and n.also[-1] is stack:                    
      877 +            n.also.pop()  # `declare` took this declaration as
          + the same; it is shown as "again"                             
      878          raise XinError(f"{node.id} is declared twice, differen
           tly:\n    name: {n.file!r} vs {name!r}\n{n.declared()}\n{where
           (stack, 'again')}")
      879      n.file = name
      880 
  ⎿  Updated xin/xin-cli/tests/program.rs +1 -1
      1586          ),
      1587          (
      1588              "xin.ingest(\"data/a.txt\")\nxin.ingest(\"data/a.
            txt\", name=\"b.txt\")",
      1589 -            "/data/a.txt is declared twice, differently:\n   
           - name: 'a.txt' vs 'b.txt'",                                  
      1589 +            "data/a.txt is declared twice, differently:\n    
           +name: 'a.txt' vs 'b.txt'",                                   
      1590          ),
      1591      ] {
      1592          fs::write(dir.join("xinfile.py"), format!("import xin
            \n{program}\n")).unwrap();
  ⎿  Updated docs/content/reference/python-api.md +6 -3
      57      path: str | os.PathLike[str] | None = None,
      58      *,
      59      export: Export = False,
      60 +    name: str | None = None,                                   
      61  ) -> Node | Output | SubPath
      62  ```
      63 
     ...
      70 
      71  A file keeps its name in jobs (D-163): they see it as `…/tool.p
          y`, alone in its directory
      72  (`{tool}`, `inputs=`, `args=`, `script=`), so `PYTHONPATH=$(dir
          name {tool})` imports it as
      72 -`tool`. The object is the file; a Nix expression gets just that
         -.                                                              
      73 +`tool`. The object is the file; a Nix expression gets just that
         +. `name="tool.py"` gives it                                    
      74 +another name (only for a file: one path segment); the object, a
         +nd so the build, is the same.                                  
      75 
      76  A path next to the code, `xin.ingest(xin.here("adapters.fa"))`,
           is this node in a project
      77  file, but in code from a node (`xin.use(<node>)`) it is the pat
          h in that node's output
     ...
      88      path: str | os.PathLike[str] | None = None,
      89      *,
      90      export: Export = False,
      91 +    name: str | None = None,                                   
      92  ) -> Node | Output | SubPath
      93  ```
      94 
     ...
       97  the data changes, the node fails until `xin lock update <id>`
           accepts the new content.
       98 
       99  The id may be left out as for `ingest`: `xin.reference("data/r
           un7")`. The path must exist
       97 -when the node is declared, as for `ingest`; a file keeps its n
          -ame in jobs, and `xin.here`                                   
       98 -works, as for `ingest`.                                       
      100 +when the node is declared, as for `ingest`; a file keeps its n
          +ame in jobs (or takes `name=`),                               
      101 +and `xin.here` works, as for `ingest`.                        
      102 
      103  ### `xin.here` {#here}
      104 
  ⎿  (timeout 10m)

  Ran 1 shell command (ctrl+o to expand)

● xin.ingest and xin.reference now take name=, for example
  xin.reference("raw/r2", "data/r.txt", name="ref.txt"). Jobs then see the file
  as …/ref.txt. It's committed; all 377 tests pass and clippy is clean.

  - What changes: only the jobs' recipes, through the @name in each input. The
    object, the lock pin and the snapshots are unchanged, and nothing about the
    name is stored in the node.
  - Errors:
    - name= on a directory.
    - A name that isn't a single path segment, such as "x/y", ".." or "".
    - The same node declared again under another name. This is reported like any
      other "declared twice, differently" error, with both places in the code.
    - name= with xin.here inside code that comes from a node. That file is a
      path in another node's output and keeps its own name there.

  A fix this turned up: when one job got two inputs with the same content under
  different names, both names landed in the same folder, so the file wasn't
  alone. The test caught it, because r and r2 point to the same data and so are
  one object. Each name now gets its own folder in the sandbox,
  o/<sh>/<hex>@<name>/<name>. Recipes didn't change, so nothing reruns because
  of this.

  The end-to-end test now covers the renamed reference and all four errors. I
  added a name= bullet to D-163, updated the paths in the reference docs and
  regenerated python-api.md.

✻ Sautéed for 2m 44s · done 8:35 AM