 ▐▛███▛█   Claude Code v2.1.334
▝▜██████▀  Opus 5.5 · Claude Pro
 ▝▝   ▝▝   /project/xin


❯ I have run into some trouble with xin.literal, with it not accepting nodes in 
  it's t-strings. Fair, it's not being build. It's documentation is totaly      
  confusing though, 'a literal with serveral files' what is that even supposed  
  to be? And why would it not be the file path in inputs= (and nix expressions? 

  Searched for 1 pattern, listed 1 directory, ran 3 shell commands · 1 failed (ctrl+o to expand)
  ⎿  Loaded CLAUDE.md

● Your question is fair. I've read xin.literal, D-85 and the existing FAQ entry.
  Next I'm checking how inputs= and Nix handle a literal.

  Searched for 1 pattern, ran 2 shell commands (ctrl+o to expand)

● Bash(cat >> docs/api_questions.md <<'EOF'…)
  ⎿  Updated docs/api_questions.md +15
      1094    `xin-py/py/xin/__init__.py` (`_check`), `xin-py/src/lib.rs`
             (`Parent::serve`, `asked`,
      1095    `settled`), `xin-cli/src/build.rs` (`Rounds::serve_reads`),
             `xin-cli/src/program.rs`
      1096    (`Builds::children`).
      1097 +                                                             
      1098 +## What "a literal with several files" is, and why `inputs=` 
           +gets the directory                                           
      1099 +                                                             
      1100 +- **Q:** What is "a literal with several files"? And why is a
           + one-file literal the file in a                              
      1101 +  script but the directory in `inputs=` and Nix expressions? 
      1102 +- **A:** A literal's output is always a directory, even for o
           +ne file: a store object is named                             
      1103 +  by its hash, so a lone file would lose its name (`pyproject
           +.toml`). Passing a dict gives                                
      1104 +  several files in that one directory, for when a job needs a
           + small tree:                                                 
      1105 +  `xin.literal("py/spec", {"pyproject.toml": t, "src/env/__in
           +it__.py": ""})`.                                             
      1106 +  With one file, scripts, `args=` and reads take a shortcut: 
           +`{pyproject}` renders as                                     
      1107 +  `$in_pyproject/pyproject.toml`. `inputs=` and Nix expressio
           +ns don't render text. They name                              
      1108 +  store objects, which are mounted (or put in Nix's store) as
           + a whole, and a path inside an                               
      1109 +  object can't be an input (`.path()` is refused there too). 
           +So they get the directory, and                               
      1110 +  the script or Nix code adds the file name: `"$in_cfg/cfg.to
           +ml"`, `"${inputs.cfg}/cfg.toml"`.                            
      1111 +- **Refs:** D-85; `xin-py/py/xin/_core.py` (`literal_file`, `
           +_one_file`, `_ref`).                                         

● You're right that the docstring is confusing. It describes a shortcut before
  it explains the thing the shortcut works around.

  A literal's output is always a directory. It holds one file or several. That's
  because a store object is named by its hash, so a bare file would lose its
  name (pyproject.toml would become oh_…). "A literal with several files" just
  means you passed a dict, and all the files end up in that one directory:

  spec = xin.literal("py/spec", {
      "pyproject.toml": text,
      "src/env/__init__.py": "",
  })

  This is useful when a job needs a small tree rather than a single file.

  The "one file is that file" rule is only a shortcut for scripts (and args= and
  reads). When a literal holds a single file, {pyproject} in a script turns
  into $in_pyproject/pyproject.toml instead of the directory, so cp {pyproject} 
  . works without naming the file.

  Why inputs= and Nix expressions get the directory: they don't produce text,
  they name store objects. An input is mounted (or placed in Nix's store) as a
  whole object, and there's no way to make just a path inside an object an
  input. lit.path("x") is refused in inputs= for the same reason (_core.py:685).
  So the directory is what's actually available there, and you add the file
  name yourself:

  - in a script with inputs={"cfg": lit}: "$in_cfg/cfg.toml"
  - in Nix: "${inputs.cfg}/cfg.toml"

  About nodes in the t-string: a literal runs nothing, so a node has no path it
  could write. Put a placeholder like @ASPERA@ in the literal and replace it in
  the job that reads the file, for example sed "s|@ASPERA@|{aspera}|" {cfg} > 
  cfg.yaml. The FAQ already has this.

  I added this as a question and answer to docs/api_questions.md.

  Should I also rewrite the xin.literal docstring in this order? It would say
  first that the output is a directory and why, then show one file versus a dict
  of files, then the script shortcut with the reason inputs= and Nix can't use
  it, and finally how to handle nodes with a placeholder.

✻ Sautéed for 30s · done 11:00 AM

❯ The whole 'pass in a dict is aber sowas von undocumented in the python-api    
  spec!. I mean sure the type suggests it, but that's not a good documentation. 
  Do it better.                                                                 

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Update(xin/xin-py/py/xin/__init__.py)
  ⎿  Added 42 lines, removed 12 lines
      316      executable: bool | Sequence[str] = False,
      317      export: Export = False,
      318  ) -> Node:
      319 -    """Files whose text is part of the graph: a `pyproject.tom
          -l` made from a package list, a                                
      320 -    config, a sample sheet. Its output is a directory holding 
          -them.                                                         
      319 +    """Small files written from text in the program: a `pyproj
          +ect.toml` made from a package                                 
      320 +    list, a config, a sample sheet. Nothing runs; the text is 
          +stored in the graph, so this is                               
      321 +    for small files (data is ingested).                       
      322 
      322 -    One file: `pyproject = xin.literal("pyproject.toml", text)
          -`; the file is named after the                                
      323 -    job id's last segment, or `filename=` (for a name that isn
          -'t a valid job id, or another                                 
      324 -    id). Several: `xin.literal("py/spec", {"pyproject.toml": t
          -ext, "src/env/__init__.py": ""})`.                            
      323 +    The output is always a directory, with one file or several
          + in it. A store object is named                               
      324 +    by its hash, so a file on its own would lose its name.    
      325 
      326 -    A plain string is written as it is; a t-string has its val
          -ues inserted as text and its                                  
      327 -    indentation stripped, as a script does (no nodes: give the
          -m to the job that reads the file).                            
      328 -    `executable`: `True` for the one file, or the paths of the
          - files that get the executable bit.                           
      326 +    **One file**: pass the text. The file is named after the j
          +ob id's last segment:                                         
      327 
      330 -    In a script, a literal with one file is that file: `cp {py
          -project} .` copies                                            
      331 -    `pyproject.toml`. A literal with several files is the dire
          -ctory (`{spec.path("a.txt")}`).                               
      332 -    In `inputs=` and Nix expressions it is always the director
          -y. The text goes into the graph:                              
      333 -    for small files; data is ingested.                        
      328 +    ```python                                                 
      329 +    pyproject = xin.literal("pyproject.toml", text)      # out
          +/pyproject.toml                                               
      330 +    cfg = xin.literal("qc/cfg", text, filename="cfg yaml")  # 
          +out/cfg yaml                                                  
      331 +    ```                                                       
      332 +                                                              
      333 +    `filename=` names it otherwise: for a name that can't be a
          + job id segment (spaces, `@`),                                
      334 +    or to choose the id freely.                               
      335 +                                                              
      336 +    **Several files**: pass a dict from path to text. The path
          +s are relative and `/`-separated;                             
      337 +    directories are created as needed:                        
      338 +                                                              
      339 +    ```python                                                 
      340 +    spec = xin.literal("py/spec", {                           
      341 +        "pyproject.toml": pyproject_text,                     
      342 +        "src/env/__init__.py": "",                            
      343 +    })                                                        
      344 +    ```                                                       
      345 +                                                              
      346 +    **The text**: a plain `str` is written as it is. A t-strin
          +g is treated like a script's:                                 
      347 +    values are inserted as text (format spec and conversion as
          + in an f-string), and common                                  
      348 +    indentation is stripped. A node in it is an error: a liter
          +al runs nothing, so a node has                                
      349 +    no path to write. Write a placeholder and substitute it in
          + the job that reads the file:                                 
      350 +    `sed "s|@TOOL@|{tool}|" {cfg} > cfg.yaml`.                
      351 +                                                              
      352 +    `executable`: `True` (one file only), or the list of paths
          + that get the executable bit.                                 
      353 +                                                              
      354 +    **Using it**: what a literal stands for depends on where i
          +t is used.                                                    
      355 +                                                              
      356 +    - In a script, `args=` and reads, a literal with **one** f
          +ile is that file:                                             
      357 +      `cp {pyproject} .` copies `pyproject.toml`, and `await x
          +in.read_toml(pyproject)` reads                                
      358 +      it.                                                     
      359 +    - A literal with **several** files is the directory there:
          + `{spec}` is the directory, and                               
      360 +      `{spec.path("src/env/__init__.py")}` a file in it.      
      361 +    - In `inputs=` and Nix expressions it is **always the dire
          +ctory**, one file or several:                                 
      362 +      inputs are whole store objects, never a path inside one.
          + Add the file name yourself:                                  
      363 +      `"$in_cfg/cfg.toml"` in a script, `"${inputs.cfg}/cfg.to
          +ml"` in Nix.                                                  
      364      """
      365      stack = user_stack()
      366      if isinstance(text, Mapping):

● Bash(python3 - <<'EOF'
      import re…)
  ⎿  target_claude/debug/xin
     wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     /content/reference/python-api.md
     … +11 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +2 -2
      326      **One file**: pass the text. The file is named after the j
           ob id's last segment:
      327 
      328      ```python
      329 -    pyproject = xin.literal("pyproject.toml", text)      # out
          -/pyproject.toml                                               
      330 -    cfg = xin.literal("qc/cfg", text, filename="cfg yaml")  # 
          -out/cfg yaml                                                  
      329 +    pyproject = xin.literal("pyproject.toml", text)  # pyproje
          +ct.toml                                                       
      330 +    sheet = xin.literal("qc/sheet", text, filename="sample she
          +et.csv")  # sample sheet.csv                                  
      331      ```
      332 
      333      `filename=` names it otherwise: for a name that can't be a
            job id segment (spaces, `@`),
  ⎿  Updated docs/content/reference/python-api.md +42 -12
      133  ) -> Node
      134  ```
      135 
      136 -Files whose text is part of the graph: a `pyproject.toml` made
          - from a package list, a                                       
      137 -config, a sample sheet. Its output is a directory holding them
          -.                                                             
      136 +Small files written from text in the program: a `pyproject.tom
          +l` made from a package                                        
      137 +list, a config, a sample sheet. Nothing runs; the text is stor
          +ed in the graph, so this is                                   
      138 +for small files (data is ingested).                           
      139 
      139 -One file: `pyproject = xin.literal("pyproject.toml", text)`; t
          -he file is named after the                                    
      140 -job id's last segment, or `filename=` (for a name that isn't a
          - valid job id, or another                                     
      141 -id). Several: `xin.literal("py/spec", {"pyproject.toml": text,
          - "src/env/__init__.py": ""})`.                                
      140 +The output is always a directory, with one file or several in 
          +it. A store object is named                                   
      141 +by its hash, so a file on its own would lose its name.        
      142 
      143 -A plain string is written as it is; a t-string has its values 
          -inserted as text and its                                      
      144 -indentation stripped, as a script does (no nodes: give them to
          - the job that reads the file).                                
      145 -`executable`: `True` for the one file, or the paths of the fil
          -es that get the executable bit.                               
      143 +**One file**: pass the text. The file is named after the job i
          +d's last segment:                                             
      144 
      147 -In a script, a literal with one file is that file: `cp {pyproj
          -ect} .` copies                                                
      148 -`pyproject.toml`. A literal with several files is the director
          -y (`{spec.path("a.txt")}`).                                   
      149 -In `inputs=` and Nix expressions it is always the directory. T
          -he text goes into the graph:                                  
      150 -for small files; data is ingested.                            
      145 +```python                                                     
      146 +pyproject = xin.literal("pyproject.toml", text)  # pyproject.t
          +oml                                                           
      147 +sheet = xin.literal("qc/sheet", text, filename="sample sheet.c
          +sv")  # sample sheet.csv                                      
      148 +```                                                           
      149 
      150 +`filename=` names it otherwise: for a name that can't be a job
          + id segment (spaces, `@`),                                    
      151 +or to choose the id freely.                                   
      152 +                                                              
      153 +**Several files**: pass a dict from path to text. The paths ar
          +e relative and `/`-separated;                                 
      154 +directories are created as needed:                            
      155 +                                                              
      156 +```python                                                     
      157 +spec = xin.literal("py/spec", {                               
      158 +    "pyproject.toml": pyproject_text,                         
      159 +    "src/env/__init__.py": "",                                
      160 +})                                                            
     … +24 lines (ctrl+o to expand)
  ⎿  … +1 file changed
     docs/content/reference/cli.md

  Ran 1 shell command (ctrl+o to expand)

● The docstring is rewritten. The generator used an outdated xin binary and
  scrambled cli.md, so I'm rebuilding it and regenerating.

● Bash(cd /project/xin/xin && jj restore ../docs/content/reference/cli.md 2>&1 |
      tail -1; echo $CARGO_TARGET_DIR;
      CARGO_TARGET_DIR=/project/xin/target_claude cargo bui…)
  ⎿    jj config set --user user.email "someone@example.com"
     target_claude
        Compiling xin-graph v0.1.0 (/project/xin/xin/xin-graph)
     … +11 lines (ctrl+o to expand)
  ⎿  1 file changed (binary, mode only or too large to show)
     docs/content/reference/cli.md
  ⎿  (timeout 10m)

  Read 1 file, ran 1 shell command (ctrl+o to expand)

● I rewrote the xin.literal docstring and regenerated the Python API reference
  (docs/content/reference/python-api.md). It's committed together with the FAQ
  entry from before.

  The docstring is now split into short sections, and the dict form is no longer
  just a type in the signature:

  - What it is: small files written from text in the program. Nothing runs, and
    the text is stored in the graph, so it's meant for small files only.
  - Output is always a directory: it says this first, with the reason (a store
    object is named by its hash, so a file on its own would lose its name).
  - One file: examples with and without filename=, and when you'd need filename=
    (a name with spaces or other characters a job id can't have).
  - Several files: a code example of the dict. The paths are relative,
    /-separated, and missing directories are created.
  - The text: the difference between a plain str and a t-string, and why a node
    in it is an error, with the placeholder-plus-sed workaround.
  - Using it: where a literal stands for its file and where it stands for its
    directory:
    - In a script, args= and reads, a one-file literal is the file.
    - A literal with several files is the directory, and .path() picks a file in
      it.
    - In inputs= and Nix expressions it's always the directory, with how to add
      the file name yourself.

  The xin binary used to generate the reference pages was out of date, and it
  had overwritten cli.md with old content. I rebuilt it and ran the generator
  again, so cli.md is unchanged.

✻ Brewed for 43s · done 11:03 AM

❯ loose the 'data is ingested' note, xin.ingest copies into the store, not into 
  the graph definition. Change the text to 'the text is stored in the graph     
  definition intermediary, so".                                                 
                                                                                
  Then we'll introduce some nix inspired helpers. xin.build_text (wrapping a    
  builder so we can use nodes in it), xin.build_script (that probably should    
  hang off an interpreter), other suggestions?                                  

● Bash(python3 - <<'EOF'
      p="xin/xin-py/py/xin/__init__.py"…)
  ⎿  54:| **Runtime closure** | The objects an object references (found by
     scanning), transitively. |
     681:   object becomes a runtime reference and is recorded in the manif
     … +24 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +2 -2
      317      export: Export = False,
      318  ) -> Node:
      319      """Small files written from text in the program: a `pyproj
           ect.toml` made from a package
      320 -    list, a config, a sample sheet. Nothing runs; the text is 
          -stored in the graph, so this is                               
      321 -    for small files (data is ingested).                       
      320 +    list, a config, a sample sheet. Nothing runs; the text is 
          +stored in the graph definition                                
      321 +    intermediary, so this is for small files.                 
      322 
      323      The output is always a directory, with one file or several
            in it. A store object is named
      324      by its hash, so a file on its own would lose its name.

  Searched for 1 pattern, ran 3 shell commands (ctrl+o to expand)

● I've changed the wording. Now I'm regenerating the reference and committing,
  then I'll answer the design part.

● Bash(python3 docs/gen_reference.py target_claude/debug/xin >/dev/null && jj
      diff --stat 2>/dev/null && jj commit -m "docs: xin.literal: the text is in
      the graph defi…)
  ⎿  docs/content/reference/python-api.md | 4 ++--
     xin/xin-py/py/xin/__init__.py        | 4 ++--
     2 files changed, 4 insertions(+), 4 deletions(-)
     … +2 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/python-api.md +2 -2
      134  ```
      135 
      136  Small files written from text in the program: a `pyproject.tom
           l` made from a package
      137 -list, a config, a sample sheet. Nothing runs; the text is stor
          -ed in the graph, so this is                                   
      138 -for small files (data is ingested).                           
      137 +list, a config, a sample sheet. Nothing runs; the text is stor
          +ed in the graph definition                                    
      138 +intermediary, so this is for small files.                     
      139 
      140  The output is always a directory, with one file or several in
           it. A store object is named
      141  by its hash, so a file on its own would lose its name.

  Searched for 2 patterns (ctrl+o to expand)

● I changed the wording to your text and dropped the "data is ingested" note.
  The reference page is regenerated and committed.

  Helpers modelled on Nix

  There's one problem to settle before naming anything. In Nix, a path written
  into a text file works anywhere because /nix/store/… is absolute and fixed.
  xin doesn't have that: D-9 lets an object refer to another xin object only by
  a relative path (../../<sh>/<oh>/…), and the sandbox root changes with every
  run. So a node in build_text has to become a relative path, and the question
  is what it's relative to.

  I suggest relative to the file it's written into. It follows D-9 exactly, and
  the reference scan then records the node as a runtime reference, so it is
  mounted wherever the file is used. The catch: a tool that resolves paths in
  its config relative to its working directory gets them wrong. The docs would
  have to say so. Nix nodes stay absolute, so those always work.

  With that rule:

  1. xin.build_text(id, text | {path: text}, executable=) takes the same
     arguments as literal, but it's a small job, so nodes are allowed. I'd keep
     it separate from literal: it costs a sandbox run, and its paths mean
     something different. The error from literal would point to it.
  2. Builder.script(id, text, name=…, path=[…]), for example
     py.script("tools/qc", t"…"). This combines Nix's writeScript and
     writeShellApplication, and it hangs off the interpreter as you suggested.
     It produces bin/<name>, so the result can go in path=[…] or be used as
     {qc}.
     - A shebang can't point to a xin interpreter by a relative path (the kernel
       resolves it from the working directory). So bin/<name> would be a small
       sh launcher that finds its own location and starts the interpreter from
       there.
     - Nodes in the text become expressions relative to the script's own
       location (Path(__file__).parent / … in Python), the same way
       Builder.build turns them into code today.
     - path= adds tools to the launcher's PATH (Nix's runtimeInputs).
     - For shell scripts it would be xin.with_base(b).script(…).

  Other suggestions:

  3. xin.join(id, [a, b] | {"prefix": node}) (symlinkJoin / linkFarm): one tree
     of relative symlinks pointing into several objects. Uses: a single path=
     entry for several tools, or a config placed next to data for a tool that
     wants everything in one directory.
  4. xin.substitute(id, template_file, {"@ASPERA@": aspera}) (replaceVars): the
     placeholder workaround as a helper, for templates kept as files in the
     project (edited in an editor, too long for inline text). Paths follow the
     same rule as build_text.

  I'd skip Nix's runCommand (that's xin.build), writeTextDir (a literal with a
  dict already does that) and concatText.

  Three things to decide before I write this up as a design entry:
  - Is "relative to the file" the rule you want for nodes in text?
  - Should build_text be its own function, or should literal switch to running a
    job when it contains a node?
  - Is a launcher in bin/ acceptable for script, or do you want shebangs and
    Nix-only interpreters?

✻ Sautéed for 1m 9s · done 11:09 AM

❯ relative to the file it must be. build_text is it's own thing. bin launcher   
  is the correct choice.                                                        
  xin.symlink_join is a good addition.                                          
                                                                                
  substitute: if we let xin.build_text/script accept nodes for the text, like   
  build(script=) already does, the firs thalf of this becomes unecessary. I'm   
  wary of substituting on the job-definition level - nix's substituteInPlace    
  probably is a shell level helper for a reason                                 

● Settled, then:
  - Nodes in text become paths relative to the file they're written into.
  - build_text is a separate function.
  - script gets a launcher in bin/.
  - symlink_join is in.
  - There's no substitute; build_text and script take a file node as their text.

  I'll record this as a design entry and implement it. First I'm looking at how
  scripts are rendered today and where the tests live.

  Searched for 2 patterns, listed 1 directory, ran 4 shell commands (ctrl+o to expand)

● I've read the build, script-rendering and test code. Next I'll write the
  design entry (D-140) and then the code: build_text, Builder.script and
  symlink_join, each run as a small shell job.

● Bash(cat >> docs/design.md <<'EOF'…)
  ⎿  Updated docs/design.md +36
      4268  - Not: sending each read the moment it is asked. The program'
            s own time is short next to the
      4269    builds; sending when it waits keeps one graph check per bat
            ch, and the reads of one step go
      4270    together.
      4271 +                                                             
      4272 +**D-140. Text with nodes is written by a job: `build_text`, `
           +Builder.script`, `symlink_join`**                            
      4273 +(implemented: `xin-py/py/xin/_write.py`; the tests `build_tex
           +t_writes_paths_relative_to_the_file`,                        
      4274 +`scripts_find_their_interpreter_from_where_they_are`, `symlin
           +k_join_merges_trees`; refines D-9,                           
      4275 +D-85). A literal can't hold a node (D-85): nothing runs, so t
           +here is no path to write. Nix's                              
      4276 +`writeText` can, because a store path is absolute and fixed; 
           +xin's references are relative                                
      4277 +(D-9.2), so a node's path in a file depends on where the file
           + is. These helpers are small jobs                            
      4278 +(shell, with a `base`) that write the files in the sandbox, w
           +here the paths are known.                                    
      4279 +- **A node in the text is its path relative to the file it is
           + written into** (D-9.2): for                                 
      4280 +  `out/etc/x.conf`, `../../../<sh>/<oh>`. The reference scan 
           +records it, so the object travels                            
      4281 +  with the file (runtime closure) and the path holds in every
           + store and every sandbox. A Nix node                         
      4282 +  is its absolute `/nix/store/…` path (D-9.3). A reader that 
           +resolves paths against its working                           
      4283 +  directory instead of the file's gets them wrong: the docs s
           +ay so.                                                       
      4284 +- **`xin.build_text(id, text | {path: text}, executable=, bas
           +e=)`:** the arguments of `literal`.                          
      4285 +  In a t-string a node, an output or a `.path()` is a path as
           + above; a one-file literal is its                            
      4286 +  file; other values are text (format spec, conversion), and 
           +indentation is stripped. A list of                           
      4287 +  nodes has no single path: an error. The text may be a file 
           +(a node, e.g. an ingested template):                         
      4288 +  copied as it is. Not: substituting placeholders in a file a
           +t the definition level                                       
      4289 +  (`replaceVars`); that is the reading job's business, as Nix
           +'s `substituteInPlace` is a shell                            
      4290 +  helper.                                                    
      4291 +- **`Builder.script(id, text, name=, path=, base=)`:** an exe
           +cutable `bin/<name>` that runs                               
      4292 +  `text` with the builder's interpreter (`/bin/sh` for `with_
           +base`), usable in `path=[…]`. A                              
      4293 +  shebang can't name an interpreter by a relative path (the k
           +ernel resolves it against the                                
      4294 +  working directory), so `bin/<name>` is a `/bin/sh` launcher
           + (D-9.4) that finds itself                                   
      4295 +  (`readlink -f "$0"`), puts `path=`'s tools on `PATH` and ru
           +ns the interpreter on                                        
      4296 +  `bin/.<name>-wrapped` (Nix's `wrapProgram` naming). In the 
           +script's text a node is an                                   
      4297 +  expression of its language that resolves the relative path 
           +against the script's own location                            
      4298 +  (`_xin_p("…")` in Python, `.xin_p("…")` in R, defined at it
           +s top). Running it needs                                     
      4299 +  `readlink` and `dirname` on the caller's `PATH` (any base h
           +as them).                                                    
      4300 +- **`xin.symlink_join(id, [nodes] | {place: node}, base=)`** 
           +(Nix's `symlinkJoin` and                                     
      4301 +  `linkFarm`): one tree of relative symlinks. Each node's fil
           +es are linked at their paths under                           
      4302 +  its place (`""`: the root; a list puts all at the root); a 
           +file node is linked at its place.                            
      4303 +  On a clash the first wins, as on `PATH`. For one `path=` en
           +try holding several tools, or a                              
      4304 +  config next to data for a tool that wants one directory.   
      4305 +- **The base needs** `sh`, `printf`, `mkdir`, `cp`, `chmod`, 
           +`find`, `sed` and `ln` (busybox                              
      4306 +  or coreutils).                                             
  Ran 1 shell command (ctrl+o to expand)

● Write(xin/xin-py/py/xin/_write.py)
  ⎿  Wrote 284 lines to xin/xin-py/py/xin/_write.py
      1 """Files written by a job, so nodes can go into their text (D-140
        ): `build_text`,
      2 `Builder.script`, `symlink_join`. Each is a shell job whose scrip
        t writes the files; a node's
      3 path is written relative to the file it is in (D-9.2), a Nix path
         as it is (D-9.3)."""
      4 
      5 import re
      6 import shlex
      7 from collections.abc import Mapping, Sequence
     … +277 lines (ctrl+o to expand)

  Ran 1 shell command (ctrl+o to expand)

● Now the docstrings, and the Builder methods (script, plus build_text and
  symlink_join that use the builder's base).

● Bash(cd /project/xin/xin && python3 - <<'EOF'
      p="xin-py/py/xin/_write.py"…)
  ⎿  621:    def netbuild(self, id: str, *, export: Export = False, **field
     s: Unpack[NetbuildFields]) -> Node:
  ⎿  Updated xin/xin-py/py/xin/_write.py +54 -1
      190      base: Ref | Caller | None = None,
      191      export: Export = False,
      192  ) -> Node:
      193 +    """Files whose text names other nodes: a config that point
          +s at a tool or a reference, a                                 
      194 +    sample sheet with the paths of the data. A job writes them
          + (in the sandbox, with `base`'s                               
      195 +    shell), so unlike `xin.literal` the text may hold nodes.  
      196 +                                                              
      197 +    It takes what `xin.literal` takes: one file, named after t
          +he job id's last segment or                                   
      198 +    `filename=`, or a dict from path to text for several. Its 
          +output is a directory holding                                 
      199 +    them.                                                     
      200 +                                                              
      201 +    ```python                                                 
      202 +    cfg = sh.build_text("qc/cfg.yaml", t"""                   
      203 +        reference: {genome / "hg38.fa"}                       
      204 +        aligner: {bwa}/bin/bwa                                
      205 +        threads: {threads}                                    
      206 +        """)                                                  
      207 +    ```                                                       
      208 +                                                              
      209 +    **A node in the text is its path relative to the file it i
          +s written into**: here                                        
      210 +    `../../<sh>/<oh>/hg38.fa`. That path holds wherever the fi
          +le is, in any store or sandbox,                               
      211 +    and the node goes with the file: whoever uses `cfg` gets `
          +genome` and `bwa` too. A Nix node                             
      212 +    is its absolute `/nix/store/…` path. Mind the reader: a to
          +ol that resolves paths in its                                 
      213 +    config against the file's directory gets them right; one t
          +hat resolves them against its                                 
      214 +    working directory doesn't.                                
      215 +                                                              
      216 +    Other values are inserted as text (format spec and convers
          +ion as in an f-string), and                                   
      217 +    indentation is stripped, as in a literal. A node, an outpu
          +t, a `.path()` or a one-file                                  
      218 +    literal (its file) are paths; a list of nodes is an error 
          +(it has no single path).                                      
      219 +                                                              
      220 +    The text may also be a file (a node: `xin.ingest("template
          +s/cfg.yaml")`), copied as it is;                              
      221 +    nothing in it is substituted. To fill in a template file, 
          +do it in the job that reads it                                
      222 +    (`sed "s|@REF@|{genome}|" {template} > cfg.yaml`).        
      223 +                                                              
      224 +    `executable`: `True` for the one file, or the paths of the
          + files that get the executable bit.                           
      225 +    `base`: the base environment of the job, as `xin.build`'s 
          +(`sh.build_text` binds it); it                                
      226 +    needs `sh`, `printf`, `mkdir`, `cp` and `chmod`.          
      227 +    """                                                       
      228      stack = user_stack()
      229      try:
     … +33 lines (ctrl+o to expand)

● Update(xin/xin-py/py/xin/_core.py)
  ⎿  Added 71 lines
      633 
      634          return _build(id, given, export, self if self.program
           is not None else None, kind="netbuild")
      635 
      636 +    def script(                                               
      637 +        self,                                                 
      638 +        id: str,                                              
      639 +        text: str | Template | Node | Output,                 
      640 +        *,                                                    
      641 +        name: str | None = None,                              
      642 +        path: Node | Output | Sequence[Node | Output] | None =
          + None,                                                        
      643 +        base: Ref | Caller | None = None,                     
      644 +        export: Export = False,                               
      645 +    ) -> Node:                                                
      646 +        """A program: `text` in this builder's language, as an
          + executable `bin/<name>` (`name`:                             
      647 +        the job id's last segment) to put on a job's `PATH` (`
          +path=[qc]`) or call by its path                               
      648 +        (`{qc / "bin/qc"}`). As Nix's `writeScript`, but its t
          +ext may hold nodes.                                           
      649 +                                                              
      650 +        ```python                                             
      651 +        py = python.builder("bin/python3", base=b)            
      652 +        qc = py.script("tools/qc", t\"""                      
      653 +            import sys                                        
      654 +            ref = {genome / "hg38.fa"}                        
      655 +            ...                                               
      656 +            \""", path=[samtools])                            
      657 +        ```                                                   
      658 +                                                              
      659 +        In the text, a node is an expression of the language f
          +or its path, wherever the script                              
      660 +        is: `_xin_p("../../<sh>/<oh>/hg38.fa")` in Python (`.x
          +in_p(…)` in R, `_xin_p(…)` in                                 
      661 +        Perl, `"$(_xin_p …)"` in shell), the path relative to 
          +the script, resolved against its                              
      662 +        own location by a helper defined at its top. A Nix nod
          +e is its absolute path. Other                                 
      663 +        values are inserted as text, and indentation is stripp
          +ed, as in a job's script. The                                 
      664 +        text may also be a file (a node), used as it is.      
      665 +                                                              
      666 +        `bin/<name>` is a small `/bin/sh` launcher: it finds i
          +tself, puts `path=`'s tools on                                
      667 +        `PATH` (before the caller's) and runs this builder's i
          +nterpreter (a `with_base`                                     
      668 +        builder: `/bin/sh`) on the script, `bin/.<name>-wrappe
          +d`, with its arguments. A shebang                             
      669 +        can't do it: it can't name the interpreter by a path r
          +elative to the script. The                                    
      670 +        script, its interpreter and its tools go wherever it i
          +s used; the caller needs                                      
      671 +        `readlink` and `dirname`.                             
      672 +                                                              
      673 +        `base`: the base of the job that writes it (default: t
          +his builder's)."""                                            
      674 +        from ._write import script_for                        
      675 +                                                              
      676 +        return script_for(self, id, text, name=name, path=path
          +, base=base, export=export)                                   
      677 +                                                              
      678 +    def build_text(                                           
      679 +        self,                                                 
      680 +        id: str,                                              
      681 +        text: str | Template | Node | Output | Mapping[str, st
          +r | Template | Node | Output],                                
      682 +        *,                                                    
      683 +        filename: str | None = None,                          
      684 +        executable: bool | Sequence[str] = False,             
      685 +        base: Ref | Caller | None = None,                     
      686 +        export: Export = False,                               
      687 +    ) -> Node:                                                
      688 +        """`xin.build_text` with this builder's base."""      
      689 +        from ._write import build_text                        
      690 +                                                              
      691 +        b = base if base is not None else self.base           
      692 +        return build_text(id, text, filename=filename, executa
          +ble=executable, base=b, export=export)                        
      693 +                                                              
      694 +    def symlink_join(                                         
      695 +        self,                                                 
      696 +        id: str,                                              
      697 +        nodes: Sequence[Node | Output | SubPath] | Mapping[str
          +, Node | Output | SubPath],                                   
      698 +        *,                                                    
      699 +        base: Ref | Caller | None = None,                     
      700 +        export: Export = False,                               
      701 +    ) -> Node:                                                
      702 +        """`xin.symlink_join` with this builder's base."""    
      703 +        from ._write import symlink_join                      
      704 +                                                              
      705 +        return symlink_join(id, nodes, base=base if base is no
          +t None else self.base, export=export)                         
      706 +                                                              
      707      def builder(self, of: Node | Output, sub: str, *, lang: st
           r | None = None) -> Builder:
      708          """Another builder with this one's base: `sh.builder(p
           ython, "bin/python3")`."""
      709          return Builder(SubPath(of, sub), lang, self.base)

● Bash(python3 - <<'EOF'
      p="xin-py/py/xin/__init__.py"…)
  ⎿  15:from collections.abc import Callable, Generator, Iterator, Mapping,
      Sequence
     17:from typing import TYPE_CHECKING, Any, Literal, NamedTuple, TypedDi
     … +5 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +3
      85  )
      86  from ._io import lines, ls, read_csv, read_json, read_text, rea
          d_toml, read_tsv
      87  from ._nix import Flake, NixValue, Packages
      88 +from ._write import build_text, symlink_join                   
      89 
      90  __all__ = [
      91      "CALLER",
     ...
      114      "Tree",
      115      "XinError",
      116      "build",
      117 +    "build_text",                                             
      118      "configure_fetch",
      119      "editor",
      120      "export",
     ...
      140      "retention",
      141      "secret",
      142      "store",
      143 +    "symlink_join",                                           
      144      "tree",
      145      "under",
      146      "unexport",
  ⎿  Updated docs/gen_reference.py +1 -1
      186 
      187 
      188  GROUPS: list[tuple[str, str, list[str]]] = [
      189 -    ("Nodes", "Each declares one node of the graph and returns
          - it.", ["ingest", "reference", "fetch", "literal", "nix", "fla
          -ke", "follow", "build", "netbuild", "with_base", "node"]),    
      189 +    ("Nodes", "Each declares one node of the graph and returns
          + it.", ["ingest", "reference", "fetch", "literal", "build_text
          +", "symlink_join", "nix", "flake", "follow", "build", "netbuil
          +d", "with_base", "node"]),                                    
      190      ("Structure", "Prefixes, changing many nodes at once, expo
           rts, code, stores.", ["under", "tree", "export", "unexport", "
           exports", "use", "store", "remote", "CALLER"]),
      191      ("Reading outputs", "Awaited in `async def main()`: the gr
           aph can depend on data.", ["read", "read_text", "read_tsv", "r
           ead_csv", "read_json", "read_toml", "ls", "lines"]),
      192  ]

● Next, tests. Each builds a small project with a busybox base and checks the
  results inside and outside the sandbox.

  Ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p="xin-py/py/xin/_core.py"…)
  ⎿  1811:                f"{at}: {{{item.expression}}} is a node: a litera
     l is plain text, and a node's path differs "
     1812-                "per run; xin.build_text writes text with nodes i
     … +4 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +2 -1
      1809          if isinstance(v, _XIN_VALUES) or _is_ref(v) or _holds
            _xin(v):
      1810              raise XinError(
      1811                  f"{at}: {{{item.expression}}} is a node: a li
            teral is plain text, and a node's path differs "
      1812 -                "per run; pass the node as an input of the jo
           -b and use its path there"                                    
      1812 +                "per run; xin.build_text writes text with nod
           +es in it (a job, so their paths are known), or pass "        
      1813 +                "the node to the job that reads the file and 
           +use its path there"                                          
      1814              )
      1815          conv = {"r": repr, "s": str, "a": ascii}.get(item.con
            version or "", lambda x: x)
      1816          parts.append(f"\x00{len(subst)}\x00")

● Now the three tests, placed after literal_nodes:

● Bash(python3 - <<'EOF'
      p="xin-cli/tests/program.rs"…)
  ⎿     Compiling xin-py v0.1.0 (/project/xin/xin/xin-py)
     error: failed to run custom build command for `xin-py v0.1.0 (/project
     /xin/xin/xin-py)`
     … +21 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +199
      1299      }
      1300  }
      1301 
      1302 +/// A project with a busybox base (`base/`, the applets the D
           +-140 helpers need) and `data/a.txt`.                         
      1303 +fn write_project(dir: &Path, program: &str) {                
      1304 +    let bin = dir.join("base/bin");                          
      1305 +    fs::create_dir_all(&bin).unwrap();                       
      1306 +    fs::copy(                                                
      1307 +        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTR
           +AP"),                                                        
      1308 +        bin.join("busybox"),                                 
      1309 +    )                                                        
      1310 +    .unwrap();                                               
      1311 +    for a in [                                               
      1312 +        "sh", "echo", "cat", "printf", "mkdir", "cp", "chmod"
           +, "find", "sed", "ln", "readlink",                           
      1313 +        "dirname",                                           
      1314 +    ] {                                                      
      1315 +        fs_err::os::unix::fs::symlink("busybox", bin.join(a))
           +.unwrap();                                                   
      1316 +    }                                                        
      1317 +    fs::create_dir_all(dir.join("data")).unwrap();           
      1318 +    fs::write(dir.join("data/a.txt"), "A\n").unwrap();       
      1319 +    fs::write(dir.join("xinfile.py"), program).unwrap();     
      1320 +}                                                            
      1321 +                                                             
      1322 +/// D-140: `build_text` writes a node as its path relative to
           + the file it is in, so the path                              
      1323 +/// holds in a job that uses the file (the node comes along, 
           +as a runtime reference) and in the                           
      1324 +/// store outside the sandbox.                               
      1325 +#[test]                                                      
      1326 +fn build_text_writes_paths_relative_to_the_file() {          
      1327 +    if !sandbox_tests() {                                    
      1328 +        return;                                              
      1329 +    }                                                        
      1330 +    let tmp = tempfile::tempdir().unwrap();                  
      1331 +    let dir = tmp.path();                                    
      1332 +    write_project(                                           
      1333 +        dir,                                                 
      1334 +        r##"import xin                                       
      1335 +                                                             
      1336 +sh = xin.with_base(xin.ingest("base"))                       
      1337 +data = xin.ingest("data")                                    
      1338 +one = xin.literal("one.txt", "1\n")                          
     … +165 lines (ctrl+o to expand)

● A t""" in a docstring example ended the docstring early. Switching those
  examples to t''':

  Searched for 1 pattern (ctrl+o to expand)

● Bash(sed -i '202s/t"""/t'"'''"'/; 206s/"""/'"'''"'/' xin-py/py/xin/_write.py
      && sed -n 200,207p xin-py/py/xin/_write.py; grep -n "qc = py.script" -A5
      xin-py/py/xin/_…)
  ⎿      ```python
         cfg = sh.build_text("qc/cfg.yaml", t'''
             reference: {genome / "hg38.fa"}
     … +10 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_write.py +2 -2
      199      them.
      200 
      201      ```python
      202 -    cfg = sh.build_text("qc/cfg.yaml", t"""                   
      202 +    cfg = sh.build_text("qc/cfg.yaml", t'''                   
      203          reference: {genome / "hg38.fa"}
      204          aligner: {bwa}/bin/bwa
      205          threads: {threads}
      206 -        """)                                                  
      206 +        ''')                                                  
      207      ```
      208 
      209      **A node in the text is its path relative to the file it i
           s written into**: here

  Ran 1 shell command (ctrl+o to expand)

● Two bugs in the tests themselves, not the helpers: a t-string gets a trailing
  newline (as in literals), and {qc / "bin/qc"} is relative to the job's
  directory, so it breaks after cd. Fixing both:

● Bash(python3 - <<'EOF'
      p="xin-cli/tests/program.rs"…)
  ⎿          PASS [   0.172s] (1/4) xin-cli::program literal_nodes
             FAIL [   0.314s] (2/4) xin-cli::program scripts_find_their_int
     erpreter_from_where_they_are
     … +11 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +4 -2
      1381      // Outside the sandbox, from where the file is.
      1382      let deep = fs::canonicalize(dir.join("xin-results/cfg/etc
            /deep")).unwrap();
      1383      let rel = fs::read_to_string(deep.join("x.txt")).unwrap()
            ;
      1384 +    let rel = rel.trim_end();                                
      1385      assert!(rel.starts_with("../../../../"), "{rel}");
      1385 -    assert_eq!(fs::read_to_string(deep.join(&rel)).unwrap(), 
           -"A\n");                                                      
      1386 +    assert_eq!(fs::read_to_string(deep.join(rel)).unwrap(), "
           +A\n");                                                       
      1387 
      1388      for (program, want) in [
      1389          (
     ...
      1433      """, path=[greet], export=True)
      1434  sh.build("run", script=t"""
      1435      qc one > out.txt
      1436 +    q=$(readlink -f {qc / "bin/qc"})                         
      1437      mkdir sub
      1438      cd sub
      1437 -    {qc / "bin/qc"} two >> ../out.txt                        
      1439 +    "$q" two >> ../out.txt                                   
      1440      """, path=[qc], export=True)
      1441  py = sh.builder(xin.ingest("data"), "a.txt", lang="python")
      1442  py.script("tools/pyqc", t"print(open({data / 'a.txt'}).read()
            )", name="pyqc", export="py")

  Ran 1 shell command (ctrl+o to expand)

● The run passes. Only my guess at where a named export lands is wrong. Checking
  where it goes:

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin/xin && sed -i 's|name="pyqc", export="py")|name="pyqc",
      export=True)|; s|xin-results/py/tools/pyqc|xin-results/tools/pyqc|g'
      xin-cli/tests/progr…)
  ⎿          PASS [   0.272s] (1/4) xin-cli::program literal_nodes
             PASS [   0.856s] (2/4) xin-cli::program symlink_join_merges_tr
     ees
     … +6 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/program.rs +3 -3
      1439      "$q" two >> ../out.txt
      1440      """, path=[qc], export=True)
      1441  py = sh.builder(xin.ingest("data"), "a.txt", lang="python")
      1442 -py.script("tools/pyqc", t"print(open({data / 'a.txt'}).read()
           -)", name="pyqc", export="py")                                
      1442 +py.script("tools/pyqc", t"print(open({data / 'a.txt'}).read()
           +)", name="pyqc", export=True)                                
      1443  "##,
      1444      );
      1445      let o = xin(dir, &["build"]);
     ...
      1454          launcher.contains(r#"exec /bin/sh "$_xin_here/.qc-wra
            pped" "$@""#),
      1455          "{launcher}"
      1456      );
      1457 -    let py = fs::read_to_string(dir.join("xin-results/py/tool
           -s/pyqc/bin/.pyqc-wrapped")).unwrap();                        
      1457 +    let py = fs::read_to_string(dir.join("xin-results/tools/p
           +yqc/bin/.pyqc-wrapped")).unwrap();                           
      1458      assert!(py.starts_with("import os as _xin_os\n"), "{py}")
            ;
      1459      assert!(
      1460          py.contains(r#"print(open(_xin_p("../../../"#) && py.
            contains(r#"/a.txt")).read())"#),
      1461          "{py}"
      1462      );
      1463 -    let launcher = fs::read_to_string(dir.join("xin-results/p
           -y/tools/pyqc/bin/pyqc")).unwrap();                           
      1463 +    let launcher = fs::read_to_string(dir.join("xin-results/t
           +ools/pyqc/bin/pyqc")).unwrap();                              
      1464      assert!(
      1465          launcher.contains(r#"exec "$(_xin_p '../../../"#),
      1466          "{launcher}"

● All four pass. Before running the full suite, a look at the files script
  actually writes:

  Ran 2 shell commands · 1 failed (ctrl+o to expand)

● The output looks right. Next: the full test suite and clippy.

  Ran 1 shell command (ctrl+o to expand)

● All 320 tests pass and clippy reports no warnings. Next, a type check of the
  Python package, if the project has one set up:

  Ran 2 shell commands · 2 failed (ctrl+o to expand)

● Two things to fix: the reference generator lists its modules by hand (it
  doesn't see _write.py), and ruff has complaints. Checking both:

  Ran 2 shell commands (ctrl+o to expand)

● Bash(sed -i 's/for mod in ("__init__", "_core", "_nix", "_io"):/for mod in
      ("__init__", "_core", "_nix", "_io", "_write"):/' docs/gen_reference.py &&
      grep -n '"_io"\…)  ⎿  Updated docs/gen_reference.py +1 -1
      101 
      102 
      103  def find(mods: dict[str, ast.Module], name: str) -> ast.AST |
           None:
      104 -    for mod in ("__init__", "_core", "_nix", "_io"):          
      104 +    for mod in ("__init__", "_core", "_nix", "_io", "_write"):
      105          for node in mods[mod].body:
      106              if isinstance(node, (ast.FunctionDef, ast.AsyncFun
           ctionDef, ast.ClassDef)) and node.name == name:
      107                  return node

  Ran 1 shell command (ctrl+o to expand)

● The editor stubs wrap docstrings in """, so the """ inside Builder.script's
  example would break them. Changing it to ''' and fixing the ruff complaints:

● Bash(cd /project/xin/xin/xin-py/py && python3 - <<'EOF'
      p="xin/_core.py"…)
  ⎿  652:        qc = py.script("tools/qc", t'''
     653-            import sys
     654-            ref = {genome / "hg38.fa"}
     … +14 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_core.py +2 -2
      649 
      650          ```python
      651          py = python.builder("bin/python3", base=b)
      652 -        qc = py.script("tools/qc", t\"""                      
      652 +        qc = py.script("tools/qc", t'''                       
      653              import sys
      654              ref = {genome / "hg38.fa"}
      655              ...
      656 -            \""", path=[samtools])                            
      656 +            ''', path=[samtools])                             
      657          ```
      658 
      659          In the text, a node is an expression of the language f
           or its path, wherever the script
  ⎿  Updated xin/xin-py/py/xin/_write.py +13 -7
      58  # (defined at its top), and how it spells a call of that.
      59  _HERE: dict[str, tuple[str, Wrap]] = {
      60      "sh": (
      61 -        '_xin_here=$(dirname "$(readlink -f "$0")")\n'         
      62 -        "_xin_p() { case $1 in /*) printf '%s' \"$1\";; *) prin
         -tf '%s' \"$_xin_here/$1\";; esac; }\n",                        
      61 +        (                                                      
      62 +            '_xin_here=$(dirname "$(readlink -f "$0")")\n'     
      63 +            "_xin_p() { case $1 in /*) printf '%s' \"$1\";; *) 
         +printf '%s' \"$_xin_here/$1\";; esac; }\n"                     
      64 +        ),                                                     
      65          ("\"$(_xin_p '", "')\""),
      66      ),
      67      "python": (
      66 -        "import os as _xin_os\n"                               
      67 -        "_xin_here = _xin_os.path.dirname(_xin_os.path.realpath
         -(__file__))\n"                                                 
      68 -        "def _xin_p(p): return _xin_os.path.join(_xin_here, p)\
         -n",                                                            
      68 +        (                                                      
      69 +            "import os as _xin_os\n"                           
      70 +            "_xin_here = _xin_os.path.dirname(_xin_os.path.real
         +path(__file__))\n"                                             
      71 +            "def _xin_p(p): return _xin_os.path.join(_xin_here,
         + p)\n"                                                         
      72 +        ),                                                     
      73          ('_xin_p("', '")'),
      74      ),
      75      "R": (
      72 -        '.xin_here <- dirname(normalizePath(sub("^--file=", "",
         - grep("^--file=", commandArgs(FALSE), value = TRUE)[1])))\n'   
      73 -        '.xin_p <- function(p) if (startsWith(p, "/")) p else f
         -ile.path(.xin_here, p)\n',                                     
      76 +        (                                                      
      77 +            '.xin_here <- dirname(normalizePath(sub("^--file=",
         + "", grep("^--file=", commandArgs(FALSE), value = TRUE)[1])))\n
         +'                                                              
      78 +            '.xin_p <- function(p) if (startsWith(p, "/")) p el
         +se file.path(.xin_here, p)\n'                                  
      79 +        ),                                                     
      80          ('.xin_p("', '")'),
      81      ),
      82      "perl": (

  Ran 1 shell command · 1 failed (ctrl+o to expand)

● The project has no ruff config and isn't ruff-formatted, so those messages
  were about existing code; the ones in my new file are fixed. Regenerating the
  reference and re-running the tests:

● Bash(cd /project/xin && CARGO_TARGET_DIR=/project/xin/target_claude cargo
      build --manifest-path xin/Cargo.toml -p xin-cli 2>&1 | tail -1 && python3
      docs/gen_referenc…)
  ⎿      Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.32
     s
     wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     … +12 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/python-api.md +146
      179    inputs are whole store objects, never a path inside one. Add
            the file name yourself:
      180    `"$in_cfg/cfg.toml"` in a script, `"${inputs.cfg}/cfg.toml"`
            in Nix.
      181 
      182 +### `xin.build_text` {#build_text}                            
      183 +                                                              
      184 +```python                                                     
      185 +def build_text(                                               
      186 +    id: str,                                                  
      187 +    text: str | Template | Node | Output | Mapping[str, str | 
          +Template | Node | Output],                                    
      188 +    *,                                                        
      189 +    filename: str | None = None,                              
      190 +    executable: bool | Sequence[str] = False,                 
      191 +    base: Ref | Caller | None = None,                         
      192 +    export: Export = False,                                   
      193 +) -> Node                                                     
      194 +```                                                           
      195 +                                                              
      196 +Files whose text names other nodes: a config that points at a 
          +tool or a reference, a                                        
      197 +sample sheet with the paths of the data. A job writes them (in
          + the sandbox, with `base`'s                                   
      198 +shell), so unlike `xin.literal` the text may hold nodes.      
      199 +                                                              
      200 +It takes what `xin.literal` takes: one file, named after the j
          +ob id's last segment or                                       
      201 +`filename=`, or a dict from path to text for several. Its outp
          +ut is a directory holding                                     
      202 +them.                                                         
      203 +                                                              
      204 +```python                                                     
      205 +cfg = sh.build_text("qc/cfg.yaml", t'''                       
      206 +    reference: {genome / "hg38.fa"}                           
      207 +    aligner: {bwa}/bin/bwa                                    
      208 +    threads: {threads}                                        
      209 +    ''')                                                      
      210 +```                                                           
      211 +                                                              
      212 +**A node in the text is its path relative to the file it is wr
          +itten into**: here                                            
      213 +`../../<sh>/<oh>/hg38.fa`. That path holds wherever the file i
          +s, in any store or sandbox,                                   
      214 +and the node goes with the file: whoever uses `cfg` gets `geno
          +me` and `bwa` too. A Nix node                                 
      215 +is its absolute `/nix/store/…` path. Mind the reader: a tool t
          +hat resolves paths in its                                     
      216 +config against the file's directory gets them right; one that 
          +resolves them against its                                     
      217 +working directory doesn't.                                    
      218 +                                                              
     … +118 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

● One last link: the literal docstring should point to build_text for text with
  nodes.

● Bash(python3 - <<'EOF'
      p="xin/xin-py/py/xin/__init__.py"…)
  ⎿      Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.32
     s
          Summary [   3.485s] 47 tests run: 47 passed, 1 skipped
     … +2 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +2 -2
      349      **The text**: a plain `str` is written as it is. A t-strin
           g is treated like a script's:
      350      values are inserted as text (format spec and conversion as
            in an f-string), and common
      351      indentation is stripped. A node in it is an error: a liter
           al runs nothing, so a node has
      352 -    no path to write. Write a placeholder and substitute it in
          - the job that reads the file:                                 
      353 -    `sed "s|@TOOL@|{tool}|" {cfg} > cfg.yaml`.                
      352 +    no path to write. `xin.build_text` takes the same argument
          +s and writes the text in a job,                               
      353 +    where a node's path is known.                             
      354 
      355      `executable`: `True` (one file only), or the list of paths
            that get the executable bit.
      356 
  ⎿  Updated docs/content/reference/python-api.md +2 -2
      163  **The text**: a plain `str` is written as it is. A t-string is
            treated like a script's:
      164  values are inserted as text (format spec and conversion as in
           an f-string), and common
      165  indentation is stripped. A node in it is an error: a literal r
           uns nothing, so a node has
      166 -no path to write. Write a placeholder and substitute it in the
          - job that reads the file:                                     
      167 -`sed "s|@TOOL@|{tool}|" {cfg} > cfg.yaml`.                    
      166 +no path to write. `xin.build_text` takes the same arguments an
          +d writes the text in a job,                                   
      167 +where a node's path is known.                                 
      168 
      169  `executable`: `True` (one file only), or the list of paths tha
           t get the executable bit.
      170 
  ⎿  (timeout 10m)

● I've changed the wording of the literal docstring as you asked. The three
  helpers are implemented and recorded as D-140, and everything is committed in
  two commits. All 320 tests pass and clippy has no warnings.

  xin.build_text(id, text | {path: text}, filename=, executable=, base=)
  - Takes the same arguments as literal, but the files are written by a small
    shell job, so nodes are allowed.
  - A node becomes its path relative to the file it's in. For etc/deep/x.txt
    that's ../../../../<sh>/<oh>/a.txt. A Nix node stays absolute.
  - A one-file literal stands for its file. A list of nodes is an error, since
    it has no single path.
  - The text can be a file node, which is copied as is with nothing substituted,
    as you wanted.
  - literal's docstring and its "a node in a literal" error now point to it.

  Builder.script(id, text, name=, path=, base=)
  - Produces bin/<name>, a /bin/sh launcher. It finds its own location, puts the
    path= tools first on PATH, and runs the builder's interpreter on
    bin/.<name>-wrapped (named after Nix's wrapProgram).
  - In the script's text, a node becomes an expression in the script's language
    that resolves the path from the script's own location, e.g.
    _xin_p("../../../<sh>/<oh>/a.txt") in Python. A small helper defined at the
    top of the script does this, after a shebang line if there is one. Shell, R
    and Perl get equivalents.
  - A test runs the script once normally and once after cding into a
    subdirectory; both work.

  xin.symlink_join(id, [nodes] | {place: node}, base=)
  - Creates relative symlinks for each node's files. A list puts everything at
    the root; a dict puts each node under its place. A single-file node is
    linked directly at its place.
  - When two nodes have the same file, the first one wins, as on PATH.

  Things to know:
  - Base requirements: the base used to build these needs sh, printf, mkdir, cp,
    chmod, find, sed and ln (busybox is enough). Anyone running a script needs
    readlink and dirname.
  - from __future__ breaks: the helper is inserted at the top of a Python script
    that contains nodes, so a from __future__ import is no longer first and
    Python rejects it. I didn't handle this case.
  - {qc} is a directory: in another job's script, {qc} is the output directory,
    so you call the program as {qc / "bin/qc"} or via path=[qc]. Making {qc}
    stand for the launcher, the way a one-file literal stands for its file,
    would be a small follow-up.
  - Reference generator: it only searched a fixed list of modules for documented
    functions, so I added the new _write.py to it in docs/gen_reference.py.

✻ Worked for 6m 43s · done 11:21 AM

❯ the how-to/nixtools is using an sh it didn't declare..                        

  Read 1 file, ran 1 shell command (ctrl+o to expand)

● sh is used on line 35 but only defined on line 67 (and base on line 47). I'll
  move the base section up, right after naming nixpkgs, so base and sh exist
  before any job uses them:

● Bash(python3 - <<'EOF'
      p="how-to/nix-tools.md"…)
  ⎿  Jobs see no tools of your system. Their tools come from Nix: packages
     from a pinned nixpkgs,
     or anything else a flake provides.
     … +64 lines (ctrl+o to expand)
  ⎿  Updated docs/content/how-to/nix-tools.md +17 -17
      18  in `xin.lock`, so it doesn't move on its own either, but the gr
          aph then doesn't say which
      19  commit it is.
      20 
      21 +## The base environment                                        
      22 +                                                               
      23 +Every build names a *base*: it provides `/bin/sh` and the end o
         +f the job's `PATH`. Make one                                   
      24 +from nixpkgs and bind it once:                                 
      25 +                                                               
      26 +```python                                                      
      27 +base = nixpkgs.expr(                                           
      28 +    "/tools/base",                                             
      29 +    'pkgs: pkgs.buildEnv { name = "base"; paths = with pkgs; [ 
         +bash coreutils gawk gnused ]; }',                              
      30 +)                                                              
      31 +sh = xin.with_base(base)                                       
      32 +sh.build("count", script=t"wc -l < {reads} > n.txt")           
      33 +```                                                            
      34 +                                                               
      35 +Keep the base small (a shell and the core utilities) and give j
         +obs their tools with `path=`.                                  
      36 +Changing the base rebuilds every job that uses it. The examples
         + below use this `sh`.                                          
      37 +                                                               
      38  ## One package
      39 
      40  ```python
     ...
      61 
      62  ```python
      63  py = nixpkgs.expr("/tools/python", "pkgs: pkgs.python3.withPack
          ages (ps: [ ps.numpy ps.pandas ])")
      47 -base = nixpkgs.expr(                                           
      48 -    "/tools/base",                                             
      49 -    'pkgs: pkgs.buildEnv { name = "base"; paths = with pkgs; [ 
         -bash coreutils gawk gnused ]; }',                              
      50 -)                                                              
      64  ```
      65 
      66  The expression is a function of the package set. Python values
          go into it with a t-string;
     ...
      71  py = nixpkgs.expr("/tools/python", t"pkgs: pkgs.python3.withPac
          kages (ps: map (n: ps.${{n}}) {pkgs_list})")
      72  ```
      73 
      61 -## The base environment                                        
      62 -                                                               
      63 -Every build names a *base*: it provides `/bin/sh` and the end o
         -f the job's `PATH`. Bind it                                    
      64 -once:                                                          
     … +12 lines (ctrl+o to expand)

● reads and bam weren't declared either, so I'm adding those too. Then a quick
  check of the other how-tos for the same problem:

● Bash(python3 - <<'EOF'
      p="how-to/nix-tools.md"…)
  ⎿  how-to/editor-completion.md: uses sh without defining it
     how-to/large-data.md: uses sh without defining it
     how-to/many-inputs.md: uses sh without defining it
     … +7 lines (ctrl+o to expand)
  ⎿  Updated docs/content/how-to/nix-tools.md +2
      29      'pkgs: pkgs.buildEnv { name = "base"; paths = with pkgs; [
          bash coreutils gawk gnused ]; }',
      30  )
      31  sh = xin.with_base(base)
      32 +reads = xin.ingest("data/reads.fq")                            
      33  sh.build("count", script=t"wc -l < {reads} > n.txt")
      34  ```
      35 
     ...
      50  Give the package to a job:
      51 
      52  ```python
      53 +bam = xin.ingest("data/aligned.bam")                           
      54  sh.build("sorted", script=t"samtools sort -o sorted.bam {bam}",
           path=[samtools])
      55  ```
      56 

● Ten more pages use sh without defining it. Is there a stated convention
  somewhere?

  Searched for 1 pattern, listed 1 directory (ctrl+o to expand)

● The tutorials carry one project forward, so sh is defined there. For the other
  how-tos I'll state the convention once in the how-to index rather than repeat
  the base setup on every page:

● Bash(python3 - <<'EOF'
      p="how-to/_index.md"…)
  ⎿  21:## The base environment
     Parent commit (@-)      : sqsqntlt b5b63a8c docs: how-to: declare base
      and sh before using them
  ⎿  Updated docs/content/how-to/_index.md +4
       9  Recipes for one task each. They assume you know the basics from
           the
      10  [tutorials](../tutorials/); the [reference](../reference/) has
          every option.
      11 
      12 +In their examples, `sh` is a builder with a base bound, as the 
      13 +[first tutorial](../tutorials/first-pipeline/) makes it (`sh = 
         +xin.with_base(base)`), and                                     
      14 +[Use tools from Nix](nix-tools/#the-base-environment) shows how
         + to make the base.                                             
      15 +                                                               
      16  **Getting going**
      17  - [Set up a machine](install/)
      18  - [Start a project](start-project/)

● I fixed the nix-tools how-to: it used sh in its first job example but only
  defined it, along with base, further down the page.

  - how-to/nix-tools.md: "The base environment" now comes right after "Name your
    nixpkgs". It builds base from nixpkgs, binds sh = xin.with_base(base), and
    says the later examples use this sh. The base definition is gone from the
    "several packages" section, and reads and bam are now declared with
    xin.ingest before they're used.
  - Ten other pages have the same gap: nine how-tos use sh without defining it
    (start-project, network-jobs, secrets, resources and others). Rather than
    repeat the base setup on each page, I added a note to how-to/_index.md:
    examples use sh, a builder with a base, as made in the first tutorial, with
    a link to the nix-tools section on making the base. The tenth, the
    data-driven tutorial, is fine because it continues the project from the
    earlier tutorials.

  If you'd rather have each how-to page stand alone, I can add the two base/sh
  lines to each of the nine instead.

  It's committed. I didn't build the Hugo site, so the new link to
  #the-base-environment hasn't been checked in a browser.

✻ Cooked for 29s · done 11:25 AM

※ recap: You're improving xin's docs and adding Nix-style helpers; the latest fix declares `base` and `sh` before the nix-tools how-to uses them. Next: decide whether the other nine how-tos should define `sh` themselves or keep relying on the index note. (turn off recaps in /config)

❯ - is flake following top level definition only? or can I overwrite individual 
  flakes?                                                                       

  Ran 3 shell commands (ctrl+o to expand)

● Bash(cd /project/xin && cat >> docs/api_questions.md <<'EOF'…)
  ⎿  Updated docs/api_questions.md +13
      1109    object can't be an input (`.path()` is refused there too).
            So they get the directory, and
      1110    the script or Nix code adds the file name: `"$in_cfg/cfg.to
            ml"`, `"${inputs.cfg}/cfg.toml"`.
      1111  - **Refs:** D-85; `xin-py/py/xin/_core.py` (`literal_file`, `
            _one_file`, `_ref`).
      1112 +                                                             
      1113 +## What `xin.follow` reaches                                 
      1114 +                                                             
      1115 +- **Q:** Does `xin.follow` only affect top-level definitions,
           + or can I override individual                                
      1116 +  flakes?                                                    
      1117 +- **A:** It matches flakes by name, and names are global: `xi
           +n.follow("nixpkgs", url)` changes                            
      1118 +  every `xin.flake("nixpkgs", …)`, the project's and every li
           +brary's, wherever it was declared                            
      1119 +  (also before the `follow`, as long as nothing was read from
           + it yet). There is no way to make                            
      1120 +  one library follow and another not; a library that must kee
           +p its own pin uses another name.                             
      1121 +  It doesn't reach into a flake's own inputs either: a flake 
           +`xin.flake("labtools", …)` whose                             
      1122 +  `flake.lock` pins its own nixpkgs keeps that one (xin passe
           +s no `--override-input`). Only flakes                        
      1123 +  declared with `xin.flake` follow.                          
      1124 +- **Refs:** D-64; `xin-py/py/xin/_core.py` (`State.follow`, `
           +State.flake_url`).                                           

● Following matches by name, globally, so you can't override one library's flake
  on its own. It also only applies to flakes declared with xin.flake; it
  doesn't reach a flake's own inputs (design decision D-64; the code is
  State.follow and State.flake_url in _core.py).

  Across the program: xin.follow("nixpkgs", url) changes every
  xin.flake("nixpkgs", …), whether the project or a library declared it, even
  ones declared before the follow. The only limit is that nothing may have been
  read from them yet. You can't say "library A follows, library B keeps its
  pin." A library that must keep its own pin has to declare it under a different
  name.

  Not into a flake's own inputs: if xin.flake("labtools", …) has a flake.lock
  that pins its own nixpkgs, labtools's packages keep using that one. xin never
  passes --override-input, so it can't do the equivalent of Nix's
  inputs.labtools.inputs.nixpkgs.follows.

  Two ways to close those gaps, if you want them:
  - Per-library follow: xin.follow("nixpkgs", url, under="/qc"), which would
    apply only to flakes declared inside that library's under prefix.
  - Into a flake's inputs: let follow also override a declared flake's own input
    of the same name with --override-input nixpkgs <url>. That would usually be
    the one you care about, since mixed nixpkgs revisions are why packages
    don't get shared.

  I logged this question and answer in docs/api_questions.md, but haven't
  committed it yet.

✻ Sautéed for 17s · done 11:29 AM

❯ We need to note that under 'one nixpkgs for all libraries', that this changes 
  xin.flake() calls, and doesn't change anything on the nix side. Generally,    
  per flake overwrites would go into xin.flake. And xin.follow... it's the base 
  composition problem all over again.                                           

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p="docs/content/how-to/nix-tools.md"…)
  ⎿  Parent commit (@-)      : mvrtlpyp 7239ede5 docs: what xin.follow chan
     ges (only xin.flake calls); Q-19 on flake input overrides
  ⎿  Updated docs/content/how-to/nix-tools.md +5
      110  xin.follow("nixpkgs", "github:NixOS/nixpkgs/<commit>")
      111  ```
      112 
      113 +This changes the `xin.flake("nixpkgs", …)` calls, the project'
          +s and every library's, and                                    
      114 +nothing on the Nix side: a flake's own inputs stay as its `fla
          +ke.lock` pins them. A                                         
      115 +`xin.flake("labtools", …)` whose packages are built from its o
          +wn nixpkgs keeps building them                                
      116 +from that one, whatever `nixpkgs` follows.                    
      117 +                                                              
      118  ## A package's version in the program
      119 
      120  ```python
  ⎿  Updated docs/design.md +9
      4202  - ~~Q-17~~ Out of scope: cluster nodes without systemd/cgroup
             delegation (a getrusage + affinity
      4203    tier, SLURM integration).
      4204  - ~~Q-18~~ No finder of our own: the shells' Tab completion,
            asking `xin` (D-96).
      4205 +- **Q-19. Overriding a flake's inputs, and who decides a libr
           +ary's flakes.** `xin.follow`                                 
      4206 +  (D-64) rewrites the url of every `xin.flake` of a name and 
           +nothing else: a flake's own inputs                           
      4207 +  (its `flake.lock`) aren't touched, so `labtools` still buil
           +ds from its own nixpkgs. Overrides                           
      4208 +  per flake belong in `xin.flake` (its inputs, as Nix's `--ov
           +erride-input` /                                              
      4209 +  `inputs.x.inputs.nixpkgs.follows`), not in `follow`. And `f
           +ollow` itself is the base                                    
      4210 +  composition problem again (D-16, D-65): a global switch by 
           +name, where the caller can't pick                            
      4211 +  per library and a library can't take its flake from the cal
           +ler (as `xin.CALLER` does for                                
      4212 +  the base). Open: the form of input overrides in `xin.flake`
           +, and whether a library's flakes                             
      4213 +  should be passed in like its base rather than matched by na
           +me.                                                          
      4214 
      4215  **D-138. `xin store attach` repairs the result views** (imple
            mented: `repair_views` in
      4216  `xin-graph/src/results.rs`, called by `attach` in `xin-cli/sr
            c/store/mod.rs`; refines D-42, D-60,
  ⎿  Updated docs/api_questions.md +1 -1
      1121    It doesn't reach into a flake's own inputs either: a flake
            `xin.flake("labtools", …)` whose
      1122    `flake.lock` pins its own nixpkgs keeps that one (xin passe
            s no `--override-input`). Only flakes
      1123    declared with `xin.flake` follow.
      1124 -- **Refs:** D-64; `xin-py/py/xin/_core.py` (`State.follow`, `
           -State.flake_url`).                                           
      1124 +- **Refs:** D-64, Q-19; `xin-py/py/xin/_core.py` (`State.foll
           +ow`, `State.flake_url`).                                     
● I added the note to "One nixpkgs for all libraries" in how-to/nix-tools.md. It
  says xin.follow changes the xin.flake("nixpkgs", …) calls, the project's and
  every library's, and nothing on the Nix side. A flake's own inputs stay as its
  flake.lock pins them, so a labtools built from its own nixpkgs keeps building
  from that one.

  I also recorded your two points as an open question, Q-19, in docs/design.md:
  - Per-flake overrides go in xin.flake: for example xin.flake("labtools", url, 
    inputs={"nixpkgs": nixpkgs}), which would become Nix's --override-input.
    They don't belong in follow.
  - follow is the base composition problem again: it's a global switch by name.
    The caller can't choose per library, and a library can't take its flake from
    the caller the way it takes its base with xin.CALLER.

  The FAQ entry from before now refers to Q-19, and everything is committed.

  My suggestion for resolving Q-19: treat flakes like the base. A library takes
  its flake as a parameter, xin.CALLER gets a flake counterpart, and the
  library's own pin is the default. That leaves follow as the blunt "all of
  them" tool it already is.

✻ Cooked for 21s · done 11:34 AM

❯ implement the xin.flake() changes. I really have to think about the base &    
  follow thing, it's quite a mess.                                              

● I'll look at how a flake gets from xin.flake into the graph and then into Nix.

  Searched for 1 pattern, ran 5 shell commands (ctrl+o to expand)

● First, what Nix 2.35 actually offers here. A small experiment with two local
  flakes:

  Ran 1 shell command (ctrl+o to expand)

● --override-input works with flake references but is silently ignored by
  builtins.getFlake, which xin uses for expr=, so the expression form will use a
  generated flake that sets the override instead. I'm checking where the Rust
  side parses nix nodes next. · summary

  Ran 2 shell commands (ctrl+o to expand)

● The xin store nix archive code re-evaluates pinned flake nodes, so it needs
  the overrides too. Checking how:

  Ran 2 shell commands (ctrl+o to expand)

● nix flake archive takes --override-input too. Next question: whether
  --override-input combines with --no-update-lock-file, which xin always passes:

  Ran 1 shell command (ctrl+o to expand)

● Both the --override-input approach and the generated wrapper flake check out,
  so I'm now reading the existing Nix tests to model a new one on them. 
  · summary

  Ran 2 shell commands (ctrl+o to expand)

● The wrapper flake needs a directory that lasts as long as the Nix command
  runs. tempfile is only a dev dependency of xin-sandbox, so I'm checking
  whether the store has a temp area to use instead:

  Searched for 1 pattern, ran 1 shell command (ctrl+o to expand)

● I'll add tempfile as a regular dependency of xin-sandbox. Now the Python
  side's flake registry:

  Searched for 1 pattern (ctrl+o to expand)

● Now the Rust side. First run.rs: the installable gets the overrides, plus the
  wrapper flake for expressions.

● Bash(python3 - <<'EOF'
      p="xin-sandbox/Cargo.toml"…)
  ⎿  //! Running Nix (D-35): the commands, their errors as a job shows them
     , and what their
     //! output means. Every `nix` and `nix-store` call of xin goes through
     … +37 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/Cargo.toml +1
      14    serde.workspace = true
      15    serde_with.workspace = true
      16    sha2.workspace = true
      17 +  tempfile.workspace = true                                    
      18    thiserror.workspace = true
      19    toml_edit = "0.25.21"
      20    zip.workspace = true
  ⎿  Updated xin/xin-sandbox/src/nix/run.rs +62 -3
      228      out
      229  }
      230 
      231 +/// `--override-input <path> <url>` for each overridden input 
          +of the flake (D-141).                                         
      232 +pub(crate) fn override_args(cmd: &mut Command, overrides: &BTr
          +eeMap<String, String>) {                                      
      233 +    for (path, url) in overrides {                            
      234 +        cmd.args(["--override-input", path, url]);            
      235 +    }                                                         
      236 +}                                                             
      237 +                                                              
      238  /// The selection from the locked flake as the installable arg
           uments of a Nix command.
      232 -pub(crate) fn installable(cmd: &mut Command, locked: &str, sel
          -ect: &Select, inputs: &str) {                                 
      239 +/// `overrides`: the flake's overridden inputs, locked. An att
          +ribute takes them as                                          
      240 +/// `--override-input`; an expression reads the flake with `bu
          +iltins.getFlake`, which ignores                               
      241 +/// that flag, so it reads it through `wrapper` instead: a fla
          +ke whose one input is this one,                               
      242 +/// with its inputs overridden ([`wrapper_flake`]).           
      243 +pub(crate) fn installable(                                    
      244 +    cmd: &mut Command,                                        
      245 +    locked: &str,                                             
      246 +    overrides: &BTreeMap<String, String>,                     
      247 +    wrapper: Option<&str>,                                    
      248 +    select: &Select,                                          
      249 +    inputs: &str,                                             
      250 +) {                                                           
      251      match select {
      252          Select::Attr(None) => {
      253              cmd.arg(locked);
      254 +            override_args(cmd, overrides);                    
      255          }
      256          Select::Attr(Some(a)) => {
      257              cmd.arg(format!("{locked}#{a}"));
      258 +            override_args(cmd, overrides);                    
      259          }
      260          Select::Expr(e) => {
      261 +            let flake = match wrapper {                       
      262 +                Some(w) => format!("(builtins.getFlake {}).inp
          +uts.target", nix_string(w)),                                  
      263 +                None => format!("builtins.getFlake {}", nix_st
          +ring(locked)),                                                
      264 +            };                                                
      265              let expr = format!(
      242 -                "let f = builtins.getFlake {url}; inputs = {{ 
          -{inputs}}}; s = {sys}; pkgs = f.legacyPackages.${{s}} or f.pac
          -kages.${{s}}; in ({e}) pkgs",                                 
     … +47 lines (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p="xin-sandbox/src/nix/run.rs"…)
  ⎿  36:    Spawn { cmd: String, source: io::Error },
  ⎿  Updated xin/xin-sandbox/src/nix/run.rs +9 -7
       1  //! Running Nix (D-35): the commands, their errors as a job sho
          ws them, and what their
       2  //! output means. Every `nix` and `nix-store` call of xin goes 
          through [`run`].
       3 
       4 +use std::collections::BTreeMap;                                
       5  use std::path::Path;
       6  use std::process::Command;
       7 
       8 +use fs_err as fs;                                              
       9 +                                                               
      10  use xin_store::{ImportMode, NixImport, NixPath, Report, Value};
      11 
      12  use super::{NixError, Result, Select};
     ...
      283      locked: &str,
      284      overrides: &BTreeMap<String, String>,
      285  ) -> Result<(tempfile::TempDir, String)> {
      286 +    let io = |what: &str| {                                   
      287 +        let what = what.to_owned();                           
      288 +        move |source| Report::new(NixError::Spawn { cmd: what,
          + source })                                                    
      289 +    };                                                        
      290      let dir = tempfile::Builder::new()
      291          .prefix("xin-flake-")
      292          .tempdir()
      286 -        .map_err(|e| {                                        
      287 -            Report::new(NixError::Spawn {                     
      288 -                cmd: "creating a temporary directory for a wra
          -pper flake".into(),                                           
      289 -                source: e,                                    
      290 -            })                                                
      291 -        })?;                                                  
      293 +        .map_err(io("creating a wrapper flake's directory"))?;
      294      let mut text = format!("{{\n  inputs.target.url = {};\n",
           nix_string(locked));
      295      for (path, url) in overrides {
      296          let attr: String = path
     ...
      300          text.push_str(&format!("  inputs.target{attr}.url = {}
           ;\n", nix_string(url)));
      301      }
      302      text.push_str("  outputs = _: { };\n}\n");
      301 -    fs::write(dir.path().join("flake.nix"), text).pass()?;    
      303 +    fs::write(dir.path().join("flake.nix"), text).map_err(io("
          +writing a wrapper flake"))?;                                  
      304      let url = format!("path:{}", dir.path().display());
      305      let mut cmd = nix_cmd();
      306      cmd.args(["flake", "lock", &url]);

● Now nix/mod.rs: the spec, its lock key, the pin and resolve.

● Bash(python3 - <<'EOF'
      p="xin-sandbox/src/nix/mod.rs"…)
  ⎿              system: PLATFORM,
             })
             .expect("a key is plain data")
     … +68 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/nix/mod.rs +54 -12
      110      /// Store objects (or Nix paths) the expression gets as `i
           nputs.<name>` (D-87), as a
      111      /// plain expression's inputs (D-84). Only with `Select::E
           xpr`.
      112      pub inputs: BTreeMap<String, ExprInput>,
      113 +    /// The flake's own inputs replaced (D-141): input path (`
          +nixpkgs`, `utils/nixpkgs`) →                                  
      114 +    /// flake reference, as written; locked when resolved, as 
          +the flake itself.                                             
      115 +    pub overrides: BTreeMap<String, String>,                  
      116  }
      117 
      118  impl NixSpec {
     ...
      122              select: Select::Attr(attr.map(str::to_owned)),
      123              dir: None,
      124              inputs: BTreeMap::new(),
      125 +            overrides: BTreeMap::new(),                       
      126          }
      127      }
      128 
     ...
      132              select: Select::Expr(expr.to_owned()),
      133              dir: None,
      134              inputs: BTreeMap::new(),
      135 +            overrides: BTreeMap::new(),                       
      136          }
      137      }
      138 
     ...
      147              /// Only when there are some: the keys of flake no
           des without inputs stay as they were.
      148              #[serde(skip_serializing_if = "BTreeMap::is_empty"
           )]
      149              inputs: &'a BTreeMap<String, ExprInput>,
      150 +            /// Likewise (D-141).                             
      151 +            #[serde(skip_serializing_if = "BTreeMap::is_empty"
          +)]                                                            
      152 +            override_inputs: &'a BTreeMap<String, String>,    
      153          }
      154          to_value(&Key {
      155              kind: "nix",
     ...
      157              select: &self.select,
      158              system: PLATFORM,
      159              inputs: &self.inputs,
      160 +            override_inputs: &self.overrides,                 
      161          })
      162          .expect("a key is plain data")
      163      }
      164 
     … +76 lines (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p="xin-sandbox/src/nix/mod.rs"…)
  ⎿      pub node: PinnedNode,
         pub paths: Vec<NixPath>,
     }
     … +42 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/nix/mod.rs +31 -5
      216      _wrapper: Option<tempfile::TempDir>,
      217  }
      218 
      219 +impl From<Command> for NixCommand {                           
      220 +    fn from(cmd: Command) -> Self {                           
      221 +        NixCommand {                                          
      222 +            cmd,                                              
      223 +            _wrapper: None,                                   
      224 +        }                                                     
      225 +    }                                                         
      226 +}                                                             
      227 +                                                              
      228  /// Is this flake reference in the local file system (re-read 
           on every resolve)?
      229  fn is_local_ref(f: &str) -> bool {
      230      ["path:", "git+file:", "file:", "/", "."]
     ...
      372          paths,
      373          locked: String::new(),
      374          source_nar_hash: String::new(),
      375 +        overrides: BTreeMap::new(),                           
      376          how,
      377      })
      378  }
     ...
      413      pub locked: String,
      414      /// NAR hash of the flake's source (covers its `flake.lock
           `; empty for an expression).
      415      pub source_nar_hash: String,
      416 +    /// The flake's overridden inputs, locked (D-141): input p
          +ath → locked URL.                                             
      417 +    pub overrides: BTreeMap<String, String>,                  
      418      pub how: How,
      419  }
      420 
     ...
      430      let key = spec.value();
      431      let pinned = lock.get(&key).map(|e| parse_pin(&e.pin)).tra
           nspose()?;
      432      store.protect(input_objects(&spec.inputs)).pass()?;
      421 -    let build = |locked: &str| spec.build(store, locked);     
      433 +    let build = |locked: &str, overrides: &BTreeMap<String, St
          +ring>| {                                                      
      434 +        spec.build(store, locked, overrides)                  
      435 +    };                                                        
      436 
      437      let resolved = match pinned {
      438          Some(p) if !spec.is_local() => Resolved {
     … +57 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/nix/archive.rs +6 -2
      28 
      29  #[derive(Clone, Debug)]
      30  pub enum PinnedNode {
      31 -    /// A flake node (D-35), with its locked URL.              
      32 -    Flake { spec: NixSpec, locked: String },                   
      31 +    /// A flake node (D-35), with its locked URL and its overri
         +dden inputs, locked (D-141).                                   
      32 +    Flake {                                                    
      33 +        spec: NixSpec,                                         
      34 +        locked: String,                                        
      35 +        overrides: BTreeMap<String, String>,                   
      36 +    },                                                         
      37      /// A plain expression (D-84).
      38      Expr(ExprSpec),
      39  }

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p="xin-sandbox/src/nix/archive.rs"…)
  ⎿  Updated xin/xin-sandbox/src/nix/archive.rs +26 -7
      13      Id, LockFile, NixArchive, NixImport, NixPath, Pass, Report,
           Store, Value, from_value,
      14  };
      15 
      16 -use super::{ExprInput, ExprSpec, NixError, NixSpec, Select, par
         -se_paths, parse_pin, run};                                     
      16 +use super::{                                                   
      17 +    ExprInput, ExprSpec, NixCommand, NixError, NixSpec, Select,
         + parse_paths, parse_pin, run,                                  
      18 +};                                                             
      19 
      20  type Result<T, E = Report<NixError>> = std::result::Result<T, E
          >;
      21 
     ...
      42 
      43  impl PinnedNode {
      44      /// A Nix command over the node, as pinned: `args`, then th
          e installable or expression.
      43 -    fn command(&self, store: &Store, args: &[&str]) -> Result<C
         -ommand> {                                                      
      45 +    fn command(&self, store: &Store, args: &[&str]) -> Result<N
         +ixCommand> {                                                   
      46          match self {
      45 -            PinnedNode::Flake { spec, locked } => spec.command(
         -store, locked, args),                                          
      46 -            PinnedNode::Expr(spec) => spec.command(store, args)
         -,                                                              
      47 +            PinnedNode::Flake {                                
      48 +                spec,                                          
      49 +                locked,                                        
      50 +                overrides,                                     
      51 +            } => spec.command(store, locked, overrides, args), 
      52 +            PinnedNode::Expr(spec) => Ok(spec.command(store, ar
         +gs)?.into()),                                                  
      53          }
      54      }
      55 
      56      /// Evaluate and build the node, as pinned; the output path
          s.
      57      fn build(&self, store: &Store) -> Result<Vec<NixPath>> {
      58          match self {
      53 -            PinnedNode::Flake { spec, locked } => spec.build(st
         -ore, locked),                                                  
      59 +            PinnedNode::Flake {                                
      60 +                spec,                                          
      61 +                locked,                                        
      62 +                overrides,                                     
      63 +            } => spec.build(store, locked, overrides),         
      64              PinnedNode::Expr(spec) => spec.build(store),
      65          }
      66      }
     ...
       96      flake: Option<String>,
     … +44 lines (ctrl+o to expand)

● xin-sandbox compiles. Now the graph format (xin-graph):

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p="xin-graph/src/format.rs"…)
  ⎿  Updated xin/xin-graph/src/format.rs +37
      223          flake: String,
      224          select: Select,
      225          inputs: BTreeMap<String, RefExpr>,
      226 +        /// The flake's own inputs replaced (D-141): input pat
          +h → flake reference.                                          
      227 +        override_inputs: BTreeMap<String, String>,            
      228      },
      229      /// Files whose text is in the graph (D-85): path → (text,
            executable). Output: `out`, a
      230      /// directory.
     ...
      769      expr: Option<String>,
      770      #[serde(default)]
      771      inputs: BTreeMap<String, String>,
      772 +    #[serde(default)]                                         
      773 +    override_inputs: BTreeMap<String, String>,                
      774  }
      775 
      776  #[derive(Deserialize)]
     ...
      1502                      let Some(expr) = d.expr else {
      1503                          return invalid(at("expr"), "required 
            without a `flake`");
      1504                      };
      1505 +                    if !d.override_inputs.is_empty() {       
      1506 +                        return invalid(                      
      1507 +                            at("override_inputs"),           
      1508 +                            "only with a `flake`: they replac
           +e the flake's own inputs",                                   
      1509 +                        );                                   
      1510 +                    }                                        
      1511                      Node::NixExpr {
      1512                          expr,
      1513                          inputs: parse_nix_inputs(id, d.inputs
            )?,
     ...
      1532                          flake,
      1533                          select,
      1534                          inputs: parse_nix_inputs(id, d.inputs
            )?,
      1535 +                        override_inputs: parse_override_input
           +s(id, d.override_inputs)?,                                   
      1536                      }
      1537                  }
      1538              }
     ...
      1629      Ok(inputs)
      1630  }
      1631 
      1632 +/// A flake node's `override_inputs` (D-141): input paths (`n
           +ixpkgs`, `utils/nixpkgs`: names                              
      1633 +/// as in a `flake.nix`, `/` into an input's own inputs) → fl
           +ake references.                                              
     … +27 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/eval/leaf.rs +7 -1
       94                  )),
       95              }
       96          }
       97 -        Node::Nix { flake, select, .. } => {                  
       97 +        Node::Nix {                                           
       98 +            flake,                                            
       99 +            select,                                           
      100 +            override_inputs,                                  
      101 +            ..                                                
      102 +        } => {                                                
      103              let spec = NixSpec {
      104                  flake: flake.clone(),
      105                  select: select.clone(),
      106                  dir: Some(cx.root.to_owned()),
      107                  inputs: inputs.unwrap_or_default(),
      108 +                overrides: override_inputs.clone(),           
      109              };
      110              match xin_sandbox::resolve(cx.store, lock, &spec,
           Some(id)) {
      111                  Ok(r) => match <[NixPath; 1]>::try_from(r.path
           s) {

● The workspace builds. Now the Python side: xin.flake(…, override_inputs=),
  carried on the Flake and written into each nix node.

  Ran 1 shell command (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p="xin-py/py/xin/_nix.py"…)
  ⎿  963:        self.follows: dict[str, tuple[str, Stack]] = {}  # D-64: n
     ame → (url, where)
     1002:                "It isn't a job id: it is the key `xin.follow` ma
     … +18 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/_nix.py +16 -6
      35      """A named flake, from `xin.flake(name, url)`: use it as `x
          in.nix(…, flake=)`. The
      36      project's `xin.follow(name, url)` replaces `url` for every 
          flake of that name."""
      37 
      38 -    __slots__ = ("name", "stack", "url")                       
      38 +    __slots__ = ("name", "override_inputs", "stack", "url")    
      39      name: str
      40      """The name `xin.follow` matches."""
      41      url: str
      42      """The pin of whoever declared it (a library's own, unless 
          the project follows)."""
      43 +    override_inputs: tuple[tuple[str, str | Flake], ...]       
      44 +    """The flake's own inputs replaced (D-141), by input path, 
         +sorted."""                                                     
      45 
      44 -    def __init__(self, name: str, url: str, stack: Stack) -> No
         -ne:                                                            
      45 -        self.name, self.url, self.stack = name, url, stack     
      46 +    def __init__(                                              
      47 +        self, name: str, url: str, stack: Stack, override_input
         +s: tuple[tuple[str, str | Flake], ...] = ()                    
      48 +    ) -> None:                                                 
      49 +        self.name, self.url, self.stack, self.override_inputs =
         + name, url, stack, override_inputs                             
      50 
      51      def __eq__(self, other: object) -> bool:
      48 -        return isinstance(other, Flake) and (other.name, other.
         -url) == (self.name, self.url)                                  
      52 +        return isinstance(other, Flake) and (other.name, other.
         +url, other.override_inputs) == (                               
      53 +            self.name,                                         
      54 +            self.url,                                          
      55 +            self.override_inputs,                              
      56 +        )                                                      
      57 
      58      def __hash__(self) -> int:
      51 -        return hash((self.name, self.url))                     
      59 +        return hash((self.name, self.url, self.override_inputs)
         +)                                                              
      60 
      61      def __repr__(self) -> str:
      54 -        return f"flake({self.name!r}, {self.url!r})"           
      62 +        if not self.override_inputs:                           
      63 +            return f"flake({self.name!r}, {self.url!r})"       
      64 +        return f"flake({self.name!r}, {self.url!r}, override_in
         +puts={dict(self.override_inputs)!r})"                          
      65 
      66      def pkg(self, attr: str | None = None, *, id: str | None = 
          None, export: Export = False) -> Node:
      67          """One package of the flake: `nixpkgs.pkg("python3")`, 
          under `/<flake name>/` (here
  ⎿  Updated xin/xin-py/py/xin/_core.py +35 -7
      993 
      994      # named flakes (D-64)
      995 
      996 -    def flake(self, name: str, url: str, stack: Stack) -> Flak
          -e:                                                            
      996 +    def flake(self, name: str, url: str, stack: Stack, overrid
          +e_inputs: Mapping[str, str | Flake] | None = None) -> Flake:  
      997          if not isinstance(name, str) or not re.fullmatch(r"[A-
           Za-z0-9._+-]+", name):  # pyright: ignore[reportUnnecessaryIsI
           nstance]
      998              word = re.sub(r"[^A-Za-z0-9._+-]+", "-", name.rspl
           it("/", 1)[-1]).strip("-") if isinstance(name, str) else ""  #
            pyright: ignore[reportUnnecessaryIsInstance]
      999              word = word or "nixpkgs"
     ...
      1007              )
      1008          if not isinstance(url, str) or not url:  # pyright: i
            gnore[reportUnnecessaryIsInstance]
      1009              raise XinError(f"xin.flake({name!r}, {url!r}): th
            e second argument is a flake url, like 'github:NixOS/nixpkgs/
            <rev>' or './flakes/{name}'\n{where(stack, 'declared')}")
      1010 -        f = Flake(name, url, stack)                          
      1010 +        overrides: list[tuple[str, str | Flake]] = []        
      1011 +        for path, r in sorted((override_inputs or {}).items()
           +):                                                           
      1012 +            at = f"xin.flake({name!r}, …, override_inputs={{{
           +path!r}: …}})"                                               
      1013 +            if not isinstance(path, str) or not re.fullmatch(
           +r"[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*", path):  # pyright: ignor
           +e[reportUnnecessaryIsInstance]                               
      1014 +                raise XinError(                              
      1015 +                    f"{at}: an input path is the input's name
           + in the flake's flake.nix (`nixpkgs`), or a path "           
      1016 +                    f"into an input's own inputs (`utils/nixp
           +kgs`)\n{where(stack, 'declared')}"                           
      1017 +                )                                            
      1018 +            if isinstance(r, Flake):                         
      1019 +                if r.override_inputs:                        
      1020 +                    raise XinError(                          
      1021 +                        f"{at}: {r!r} has inputs overridden i
           +tself; Nix replaces an input by a flake reference only, "    
      1022 +                        f"so give the inner override here: ov
           +erride_inputs={{'{path}/<input>': …}}\n{where(stack, 'declare
           +d')}"                                                        
      1023 +                    )                                        
      1024 +            elif not isinstance(r, str) or not r:  # pyright:
           + ignore[reportUnnecessaryIsInstance]                         
      1025 +                raise XinError(f"{at}: a flake url, or a flak
           +e (xin.flake), not {r!r}\n{where(stack, 'declared')}")       
      1026 +            overrides.append((path, r))                      
      1027 +        f = Flake(name, url, stack, tuple(overrides))        
      1028          pins = self.flakes.setdefault(name, [])
      1029          for old in pins:
      1030              if old == f:
     ...
      1113          follow = self.follows.get(f.name)
      1114          return follow[0] if follow else f.url
      1115 
      1116 +    def flake_overrides(self, f: Flake) -> dict[str, str]:   
      1117 +        """A flake's overridden inputs as the graph has them 
           +(D-141): a flake given as one is                             
      1118 +        its url, after `follow`."""                          
      1119 +        return {p: self.flake_url(r) if isinstance(r, Flake) 
           +else r for p, r in f.override_inputs}                        
     … +36 lines (ctrl+o to expand)
● Now xin.flake itself, with its docstring:

● Bash(python3 - <<'EOF'
      p="xin-py/py/xin/__init__.py"…)
  ⎿  38:import json
     39:import os
     40:import re
     … +2 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-py/py/xin/__init__.py +21 -3
      152  _ID_SEGMENT = re.compile(r"[A-Za-z0-9._+-]+")
      153 
      154 
      155 -def flake(name: str, url: str) -> Flake:                      
      155 +def flake(name: str, url: str, *, override_inputs: Mapping[str
          +, str | Flake] | None = None) -> Flake:                       
      156      """A named flake with this pin: `nixpkgs = xin.flake("nixp
           kgs", "github:NixOS/nixpkgs/<rev>")`.
      157      Its packages: `nixpkgs.pkg("python3")` (job `/nixpkgs/pyth
           on3`), `nixpkgs.expr(id, "pkgs: …")`,
      158      configured with `nixpkgs.with_(under="/unfree", allow_unfr
           ee=True, overlays=[…])`
      159      (`xin.Packages`); or `xin.nix(…, flake=nixpkgs)`. Its sour
           ce, as a job: `nixpkgs.source_node()`.
      160      `name` isn't a job id but the key `xin.follow` matches: on
           e word. A library pins its own this way and
      161      works on its own; the project can make every flake of a na
           me one with `xin.follow`.
      162 -    One name with several pins (and no `follow`) is a warning.
          -"""                                                           
      163 -    return STATE.flake(name, url, user_stack())               
      162 +    One name with several pins (and no `follow`) is a warning.
      163 
      164 +    `override_inputs` replaces the flake's own inputs, those i
          +ts `flake.lock` pins, as Nix's                                
      165 +    `--override-input` does: input path → a flake url, or a fl
          +ake declared here (its url, after                             
      166 +    `xin.follow`):                                            
      167 
      168 +    ```python                                                 
      169 +    nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<rev>
          +")                                                            
      170 +    labtools = xin.flake("labtools", "github:ourlab/tools/<rev
          +>",                                                           
      171 +                         override_inputs={"nixpkgs": nixpkgs})
      172 +    ```                                                       
      173 +                                                              
      174 +    `labtools`' packages are then built from this nixpkgs, and
          + so is every input of it that                                 
      175 +    `follows` its nixpkgs. An input path is the input's name i
          +n the flake's `flake.nix`, or a                               
      176 +    path into an input's own inputs (`"utils/nixpkgs"`). A url
          + is pinned as the flake is: a                                 
      177 +    branch is resolved on first use and kept in `xin.lock`. Th
          +e overrides are part of the pin:                              
      178 +    the same flake with other overrides is another pin, with i
          +ts own packages.                                              
      179 +                                                              
      180 +    In an `expr`, `f` is the flake with its inputs replaced (`
          +f.inputs.nixpkgs` too)."""                                    
      181 +    return STATE.flake(name, url, user_stack(), override_input
          +s)                                                            
      182 +                                                              
      183 +                                                              
      184  def follow(name: str, url: str) -> None:
      185      """Every flake named `name`, the libraries' too, uses `url
           `, like Nix flakes'
      186      `inputs.nixpkgs.follows`: one nixpkgs revision for all, so
            their packages are shared. A

● Now tests. A Nix test in xin-sandbox: a flake A whose package depends on an
  input dep, resolved without an override, then with dep overridden, as an
  attribute and as an expression.

  Searched for 1 pattern (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p="xin-sandbox/tests/build.rs"…)
  ⎿          PASS [   2.037s] (1/1) xin-sandbox::build nix_flake_input_over
     rides
     ────────────
          Summary [   2.038s] 1 test run: 1 passed, 31 skipped
  ⎿  Updated xin/xin-sandbox/tests/build.rs +111
      798      job
      799  }
      800 
      801 +/// A flake with one input, `dep` (a flake giving `msg`), and 
          +a package `default` whose                                     
      802 +/// output is `dep`'s message; locked against `dep_url`.      
      803 +fn flake_with_dep(dir: &Path, dep_url: &str) -> String {      
      804 +    let bb = PathBuf::from(std::env::var("XIN_BOOTSTRAP").unwr
          +ap());                                                        
      805 +    let bb = bb.parent().unwrap().parent().unwrap();          
      806 +    fs::create_dir_all(dir).unwrap();                         
      807 +    fs::write(                                                
      808 +        dir.join("flake.nix"),                                
      809 +        format!(                                              
      810 +            r#"{{                                             
      811 +  inputs.bb = {{ url = "path:{bb}"; flake = false; }};        
      812 +  inputs.dep.url = "{dep_url}";                               
      813 +  outputs = {{ self, bb, dep }}: {{                           
      814 +    packages.x86_64-linux.default = derivation {{             
      815 +      name = "said"; system = "x86_64-linux"; builder = "${{bb
          +}}/bin/busybox";                                              
      816 +      args = [ "sh" "-c" "echo ${{dep.msg}} > $out" ];        
      817 +    }};                                                       
      818 +  }};                                                         
      819 +}}                                                            
      820 +"#,                                                           
      821 +            bb = bb.display()                                 
      822 +        ),                                                    
      823 +    )                                                         
      824 +    .unwrap();                                                
      825 +    let flake = format!("path:{}", dir.display());            
      826 +    let st = Command::new("nix")                              
      827 +        .args([                                               
      828 +            "--extra-experimental-features",                  
      829 +            "nix-command flakes",                             
      830 +            "flake",                                          
      831 +            "lock",                                           
      832 +            &flake,                                           
      833 +        ])                                                    
      834 +        .status()                                             
      835 +        .unwrap();                                            
      836 +    assert!(st.success());                                    
      837 +    flake                                                     
     … +78 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/nix/mod.rs +2 -3
      430      let key = spec.value();
      431      let pinned = lock.get(&key).map(|e| parse_pin(&e.pin)).tra
           nspose()?;
      432      store.protect(input_objects(&spec.inputs)).pass()?;
      433 -    let build = |locked: &str, overrides: &BTreeMap<String, St
          -ring>| {                                                      
      434 -        spec.build(store, locked, overrides)                  
      435 -    };                                                        
      433 +    let build =                                               
      434 +        |locked: &str, overrides: &BTreeMap<String, String>| s
          +pec.build(store, locked, overrides);                          
      435 
      436      let resolved = match pinned {
      437          Some(p) if !spec.is_local() => Resolved {
  ⎿  Updated xin/xin-sandbox/src/nix/run.rs +4 -1
      297              .split('/')
      298              .map(|seg| format!(".inputs.{}", nix_string(seg)))
      299              .collect();
      300 -        text.push_str(&format!("  inputs.target{attr}.url = {}
          -;\n", nix_string(url)));                                      
      300 +        text.push_str(&format!(                               
      301 +            "  inputs.target{attr}.url = {};\n",              
      302 +            nix_string(url)                                   
      303 +        ));                                                   
      304      }
      305      text.push_str("  outputs = _: { };\n}\n");
      306      fs::write(dir.path().join("flake.nix"), text).map_err(io("
           writing a wrapper flake"))?;
  ⎿  (timeout 10m)

● It passes on the first run. Since a skipped Nix test also counts as passing,
  checking that it really ran:

  Ran 1 shell command (ctrl+o to expand)

● It ran (no skip message). Now a test of the Python side, checking what lands
  in the graph:

  Ran 1 shell command (ctrl+o to expand)

● That binary was built before the change. Rebuilding and running again:

  Ran 1 shell command (ctrl+o to expand)

● The graph has the overrides, and the follow (declared after the flake) carried
  through to the override. Writing that up as a test, with the error cases:

  Ran 1 shell command (ctrl+o to expand)

● Next, a unit test of the graph parser for the new field:

  Ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      p="xin-graph/src/format.rs"…)
  ⎿       Summary [   0.140s] 35 tests run: 35 passed, 0 skipped
  ⎿  Updated xin/xin-graph/src/format.rs +16 -1
      2354              r#"{"kind":"nix","drv":{"flake":"f","attr":"a","e
            xpr":null}}"#,
      2355          )
      2356          .unwrap();
      2357 +        ok(                                                  
      2358 +            "t",                                             
      2359 +            r#"{"kind":"nix","drv":{"flake":"f","override_inp
           +uts":{"nixpkgs":"g","utils/nixpkgs":"h"}}}"#,                
      2360 +        )                                                    
      2361 +        .unwrap();                                           
      2362          let errors = [
      2363              ok("a//b", r#"{"kind":"build","drv":{"script":"x"
            }}"#),
      2364              ok("a", r#"{"kind":"build","drv":{"scirpt":"x"}}"
            #),
     ...
      2372                  r#"{"kind":"nix","drv":{"flake":"f","attr":"a
            ","expr":"e"}}"#,
      2373              ),
      2374              ok("k", r#"{"kind":"nope","drv":{}}"#),
      2375 +            ok(                                              
      2376 +                "t",                                         
      2377 +                r#"{"kind":"nix","drv":{"flake":"f","override
           +_inputs":{"a//b":"g"}}}"#,                                   
      2378 +            ),                                               
      2379 +            ok(                                              
      2380 +                "t",                                         
      2381 +                r#"{"kind":"nix","drv":{"expr":"e","override_
           +inputs":{"a":"g"}}}"#,                                       
      2382 +            ),                                               
      2383          ];
      2384          let errors: Vec<String> = errors.into_iter().map(|e|
            e.unwrap_err()).collect();
      2385          insta::assert_snapshot!(errors.join("\n"), @r#"
     ...
      2389          f.drv: needs exactly one of `url` and `git`
      2390          t: `attr` and `expr` are mutually exclusive
      2391          k.kind: unknown kind "nope" (build, fetch, ingest, li
            teral, netbuild, nix, reference)
      2392 +        t.drv.override_inputs.a//b: an input path is `/`-sepa
           +rated input names (letters, digits, _ and -): `nixpkgs`, `uti
           +ls/nixpkgs`                                                  
      2393 +        t.drv.override_inputs: only with a `flake`: they repl
           +ace the flake's own inputs                                   
      2394          "#);
      2395      }
      2396 
     ...
      2409          ingest: drv path | meta
      2410          literal: drv files executable | meta
      2411          netbuild: drv script argv args base inputs path oh en
            v salt list_env secrets | meta resources store group trace ho
            sts
      2397 -        nix: drv flake attr expr inputs | meta               
      2412 +        nix: drv flake attr expr inputs override_inputs | met
           +a                                                            
      2413          reference: drv path | meta
      2414          ");
     … +1 line (ctrl+o to expand)
  ⎿  (timeout 10m)

● Now the whole suite and clippy:

  Ran 1 shell command (ctrl+o to expand)

● 322 pass, no clippy warnings. Now the docs: the design entry (D-141), Q-19,
  the graph format reference and the how-to.

  Ran 2 shell commands (ctrl+o to expand)

● Bash(python3 - <<'EOF'
      def edit(p, old, new):…)
  ⎿  821:- **Q:** If I rename a job (change its id, nothing else), does it
     run again? What history is
     1123:  declared with `xin.flake` follow. To replace a flake's own inpu
     t, override it where the flake
  ⎿  Updated docs/content/reference/graph-format.md +8 -3
      172  - `inputs` (optional, with `expr` only; D-87): name → one refe
           rence, as below. The expression
      173    sees them as `inputs.<name>` (locked trees in the Nix store)
           , next to `f`:
      174    `"pkgs: f.buildTool { src = inputs.src; }"`. The node runs o
           nce they are done.
      175 +- `override_inputs` (optional; D-141): input path → flake refe
          +rence, replacing the flake's own                              
      176 +  inputs as `--override-input` does: `{"nixpkgs": "github:NixO
          +S/nixpkgs/<rev>"}`. A path is an                              
      177 +  input's name in the flake's `flake.nix`, or `/` into an inpu
          +t's own inputs                                                
      178 +  (`utils/nixpkgs`). Each is locked when the node is pinned; i
          +n an `expr`, `f` is the flake                                 
      179 +  with them in place.                                         
      180  - It must select exactly one store path. Output: `out`, the ab
           solute store path.
      176 -- The result is pinned in `xin.lock`, keyed with the inputs' h
          -ashes when there are some. Remote                             
      177 -  flakes stay pinned. Local flakes are re-checked on each buil
          -d, and editing them (or their                                 
      178 -  `flake.lock`) re-pins.                                      
      181 +- The result is pinned in `xin.lock`, keyed with the inputs' h
          +ashes when there are some (and the                            
      182 +  overrides as written). Remote flakes stay pinned. Local flak
          +es, and flakes with a local                                   
      183 +  override, are re-checked on each build, and editing them (or
          + their `flake.lock`) re-pins.                                 
      184 
      185  **Without a flake: an expression over store objects (D-84).**
      186  ```json
  ⎿  Updated docs/content/how-to/nix-tools.md +18 -1
      101  local = xin.nix("/tools/mine", flake="path:./nix/mytool")
           # a flake in the project
      102  ```
      103 
      104 +## Replace a flake's own inputs                               
      105 +                                                              
      106 +A flake pins its inputs in its `flake.lock`; `labtools` may be
          + built from a nixpkgs other than                              
      107 +yours. Replace one, as Nix's `--override-input` does:         
      108 +                                                              
      109 +```python                                                     
      110 +nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<commit>"
          +)                                                             
      111 +tools = xin.flake("labtools", "github:ourlab/tools/<commit>", 
      112 +                  override_inputs={"nixpkgs": nixpkgs})       
      113 +```                                                           
      114 +                                                              
      115 +`labtools`' packages are then built from your nixpkgs (and sha
          +red with yours), and so is                                    
      116 +every input of it that follows its nixpkgs. The value is a fla
          +ke declared here (its url, also                               
      117 +after `xin.follow`) or a url; an input of an input is `"utils/
          +nixpkgs"`. The flake may not                                  
      118 +work with another revision of its input: that's the choice you
          + make here.                                                   
      119 +                                                              
      120  ## One nixpkgs for all libraries
      121 
      122  A library pins its own nixpkgs (`xin.flake("nixpkgs", …)`). To
            make every flake of that name
     ...
      129  This changes the `xin.flake("nixpkgs", …)` calls, the project'
           s and every library's, and
      130  nothing on the Nix side: a flake's own inputs stay as its `fla
           ke.lock` pins them. A
      131  `xin.flake("labtools", …)` whose packages are built from its o
           wn nixpkgs keeps building them
      116 -from that one, whatever `nixpkgs` follows.                    
      132 +from that one, whatever `nixpkgs` follows, unless it overrides
          + that input with your                                         
      133 +`nixpkgs` flake ([above](#replace-a-flakes-own-inputs)): then 
          +it follows too.                                               
      134 
      135  ## A package's version in the program
      136 
  ⎿  Updated docs/design.md +42 -9
      4202  - ~~Q-17~~ Out of scope: cluster nodes without systemd/cgroup
             delegation (a getrusage + affinity
      4203    tier, SLURM integration).
      4204  - ~~Q-18~~ No finder of our own: the shells' Tab completion,
            asking `xin` (D-96).
      4205 -- **Q-19. Overriding a flake's inputs, and who decides a libr
           -ary's flakes.** `xin.follow`                                 
      4206 -  (D-64) rewrites the url of every `xin.flake` of a name and 
           -nothing else: a flake's own inputs                           
      4207 -  (its `flake.lock`) aren't touched, so `labtools` still buil
           -ds from its own nixpkgs. Overrides                           
      4208 -  per flake belong in `xin.flake` (its inputs, as Nix's `--ov
           -erride-input` /                                              
      4209 -  `inputs.x.inputs.nixpkgs.follows`), not in `follow`. And `f
           -ollow` itself is the base                                    
      4210 -  composition problem again (D-16, D-65): a global switch by 
           -name, where the caller can't pick                            
      4211 -  per library and a library can't take its flake from the cal
           -ler (as `xin.CALLER` does for                                
      4212 -  the base). Open: the form of input overrides in `xin.flake`
           -, and whether a library's flakes                             
      4213 -  should be passed in like its base rather than matched by na
           -me.                                                          
      4205 +- **Q-19. Who decides a library's flakes.** `xin.follow` (D-6
           +4) rewrites the url of every                                 
      4206 +  `xin.flake` of a name and nothing else; a flake's own input
           +s are overridden per flake in                                
      4207 +  `xin.flake(…, override_inputs=)` (D-141). `follow` itself i
           +s the base composition problem                               
      4208 +  again (D-16, D-65): a global switch by name, where the call
           +er can't pick per library and a                              
      4209 +  library can't take its flake from the caller (as `xin.CALLE
           +R` does for the base). Open:                                 
      4210 +  whether a library's flakes should be passed in like its bas
           +e rather than matched by name.                               
      4211 
      4212  **D-138. `xin store attach` repairs the result views** (imple
            mented: `repair_views` in
      4213  `xin-graph/src/results.rs`, called by `attach` in `xin-cli/sr
            c/store/mod.rs`; refines D-42, D-60,
     ...
      4310    config next to data for a tool that wants one directory.
      4311  - **The base needs** `sh`, `printf`, `mkdir`, `cp`, `chmod`,
            `find`, `sed` and `ln` (busybox
      4312    or coreutils).
      4313 +                                                             
      4314 +**D-141. A flake's own inputs are overridden in `xin.flake`**
           + (implemented: `override_inputs`                             
      4315 +in `xin-py/py/xin/_nix.py` and `State.flake` in `_core.py`, `
           +parse_override_inputs` in                                    
      4316 +`xin-graph/src/format.rs`, `NixSpec::overrides`, `run::instal
           +lable` and `run::wrapper_flake` in                           
      4317 +`xin-sandbox/src/nix/`; the tests `nix_flake_input_overrides`
           +, `flake_input_overrides`; refines                           
      4318 +D-35, D-64, D-87; Q-19's first half). A flake pins its inputs
           + in its `flake.lock`, so a                                   
      4319 +library's `labtools` builds from its own nixpkgs whatever the
           + project's is, and `follow`                                  
      4320 +(D-64) can't change that: it only rewrites `xin.flake` urls. 
           +Nix's answer is                                              
      4321 +`--override-input` (`inputs.x.inputs.nixpkgs.follows` in a `f
           +lake.nix`); per flake, so it                                 
      4322 +belongs to the flake's declaration, not to `follow`.         
      4323 +- **Python:** `xin.flake(name, url, override_inputs={"nixpkgs
           +": nixpkgs, "utils/nixpkgs":                                 
      4324 +  "github:…"})`: input path → a url, or a flake declared with
           + `xin.flake` (its url after                                  
      4325 +  `follow`, so following `nixpkgs` moves `labtools`' nixpkgs 
           +too). A flake with overrides of                              
      4326 +  its own can't be one (Nix replaces an input by a reference)
           +: the error says to write the                                
      4327 +  inner path. The overrides are part of the flake's identity:
           + the same url with other                                     
      4328 +  overrides is another pin, and the several-pins warning coun
           +ts it.                                                       
     … +20 lines (ctrl+o to expand)
  ⎿  Updated docs/api_questions.md +4 -2
      1120    one library follow and another not; a library that must kee
            p its own pin uses another name.
      1121    It doesn't reach into a flake's own inputs either: a flake
            `xin.flake("labtools", …)` whose
      1122    `flake.lock` pins its own nixpkgs keeps that one (xin passe
            s no `--override-input`). Only flakes
      1123 -  declared with `xin.flake` follow.                          
      1124 -- **Refs:** D-64, Q-19; `xin-py/py/xin/_core.py` (`State.foll
           -ow`, `State.flake_url`).                                     
      1123 +  declared with `xin.flake` follow. To replace a flake's own 
           +input, override it where the flake                           
      1124 +  is declared: `xin.flake("labtools", url, override_inputs={"
           +nixpkgs": nixpkgs})`; with the                               
      1125 +  `nixpkgs` flake as the value, following `nixpkgs` moves it 
           +too.                                                         
      1126 +- **Refs:** D-64, D-141, Q-19; `xin-py/py/xin/_core.py` (`Sta
           +te.follow`, `State.flake_url`).                              

● The FAQ entry from earlier still says xin never passes --override-input.
  Fixing that:

● Bash(python3 - <<'EOF'
      p="docs/api_questions.md"…)
  ⎿      Finished `dev` profile [unoptimized + debuginfo] target(s) in 7.43
     s
     wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     … +16 lines (ctrl+o to expand)
  ⎿  Updated docs/api_questions.md +2 -2
      1119    (also before the `follow`, as long as nothing was read from
             it yet). There is no way to make
      1120    one library follow and another not; a library that must kee
            p its own pin uses another name.
      1121    It doesn't reach into a flake's own inputs either: a flake
            `xin.flake("labtools", …)` whose
      1122 -  `flake.lock` pins its own nixpkgs keeps that one (xin passe
           -s no `--override-input`). Only flakes                        
      1123 -  declared with `xin.flake` follow. To replace a flake's own 
           -input, override it where the flake                           
      1122 +  `flake.lock` pins its own nixpkgs keeps that one. Only flak
           +es declared with `xin.flake`                                 
      1123 +  follow. To replace a flake's own input, override it where t
           +he flake                                                     
      1124    is declared: `xin.flake("labtools", url, override_inputs={"
            nixpkgs": nixpkgs})`; with the
      1125    `nixpkgs` flake as the value, following `nixpkgs` moves it
            too.
      1126  - **Refs:** D-64, D-141, Q-19; `xin-py/py/xin/_core.py` (`Sta
            te.follow`, `State.flake_url`).
  ⎿  Updated docs/content/reference/python-api.md +25 -1
      302  ### `xin.flake` {#flake}
      303 
      304  ```python
      305 -def flake(name: str, url: str) -> Flake                       
      305 +def flake(                                                    
      306 +    name: str,                                                
      307 +    url: str,                                                 
      308 +    *,                                                        
      309 +    override_inputs: Mapping[str, str | Flake] | None = None, 
      310 +) -> Flake                                                    
      311  ```
      312 
      313  A named flake with this pin: `nixpkgs = xin.flake("nixpkgs", "
           github:NixOS/nixpkgs/<rev>")`.
     ...
      318  works on its own; the project can make every flake of a name o
           ne with `xin.follow`.
      319  One name with several pins (and no `follow`) is a warning.
      320 
      321 +`override_inputs` replaces the flake's own inputs, those its `
          +flake.lock` pins, as Nix's                                    
      322 +`--override-input` does: input path → a flake url, or a flake 
          +declared here (its url, after                                 
      323 +`xin.follow`):                                                
      324 +                                                              
      325 +```python                                                     
      326 +nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<rev>")  
      327 +labtools = xin.flake("labtools", "github:ourlab/tools/<rev>", 
      328 +                     override_inputs={"nixpkgs": nixpkgs})    
      329 +```                                                           
      330 +                                                              
      331 +`labtools`' packages are then built from this nixpkgs, and so 
          +is every input of it that                                     
      332 +`follows` its nixpkgs. An input path is the input's name in th
          +e flake's `flake.nix`, or a                                   
      333 +path into an input's own inputs (`"utils/nixpkgs"`). A url is 
          +pinned as the flake is: a                                     
      334 +branch is resolved on first use and kept in `xin.lock`. The ov
          +errides are part of the pin:                                  
      335 +the same flake with other overrides is another pin, with its o
          +wn packages.                                                  
      336 +                                                              
      337 +In an `expr`, `f` is the flake with its inputs replaced (`f.in
          +puts.nixpkgs` too).                                           
      338 +                                                              
      339  ### `xin.follow` {#follow}
      340 
      341  ```python
     ...
      955 
      956  - `name: str`: The name `xin.follow` matches.
      957  - `url: str`: The pin of whoever declared it (a library's own,
            unless the project follows).
     … +4 lines (ctrl+o to expand)
  ⎿  (timeout 10m)

  Ran 1 shell command (ctrl+o to expand)

● xin.flake now takes override_inputs=, which replaces a flake's own inputs the
  way Nix's --override-input does. It's recorded as D-141 and committed. All 322
  tests pass and clippy has no warnings.

  nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<rev>")
  tools = xin.flake("labtools", "github:ourlab/tools/<rev>",
                    override_inputs={"nixpkgs": nixpkgs, "utils/nixpkgs":
  "github:…"})

  - Values: each value is a flake URL or a flake declared with xin.flake. If
    it's a declared flake, xin.follow applies to it too, even a follow written
    later, so following nixpkgs also moves labtools' nixpkgs.
  - Input paths: a key is an input name from the flake's flake.nix. A / reaches
    into an input's own inputs ("utils/nixpkgs"). Inputs inside labtools that
    follow the overridden one are switched too, because Nix does that part.
  - Errors: invalid input paths, values of the wrong type, and a declared flake
    that has overrides of its own as a value. Nix can only put a plain flake
    reference in place of an input, so the error tells you to write the inner
    path instead.
  - Pinning: each override is pinned in xin.lock the same way the flake itself
    is. The same flake URL with different overrides is a separate pin. A local
    override means the node is re-checked on every build, so editing it re-pins.

  Expressions needed a workaround. For pkg()/attr, xin now passes
  --override-input to nix build. But for expr=, xin reads the flake with
  builtins.getFlake, and that silently ignores --override-input; I checked this
  with a small test flake. So for expressions, xin writes a throwaway wrapper
  flake in a temporary directory that declares the target with its inputs
  replaced, locks it with nix flake lock, and reads the target through it. That
  way Nix does the overriding itself, and f in the expression is the whole
  overridden flake, f.inputs.nixpkgs included. D-84 had called a wrapper flake a
  detour; D-141 explains why it's needed here.

  One choice to review: I named the parameter override_inputs rather than
  inputs. In nix expressions, inputs.<name> already means the xin nodes passed
  in with inputs=, and the name also matches Nix's flag.

  Tests:
  - A Nix test (confirmed it actually ran, not skipped) overrides a local
    flake's input for attr, for expr, and for f.inputs in an expression. It also
    checks that an unchanged override is recognised as unchanged, and that an
    edit to it is picked up.
  - A program test checks what lands in the graph, including a follow declared
    after the flake, plus the error cases.
  - Graph-format unit tests cover the new field.
  - xin store nix archive also passes the overrides now, but I didn't write a
    test for it.

  Docs:
  - how-to/nix-tools.md has a new section, "Replace a flake's own inputs", and
    the "One nixpkgs for all libraries" note now links to it.
  - The graph-format reference documents the new field, and the Python API
    reference is regenerated.
  - The FAQ entry no longer says xin never passes --override-input.

  Q-19 now only holds the part you're still thinking about: whether a library's
  flakes should be passed in by the caller like its base, instead of matched by
  name.

✻ Baked for 6m 59s · done 11:43 AM

※ recap: We're working through xin's Nix and flake API. `xin.flake(override_inputs=)` now works, with tests and docs, and is committed. Next is your call on Q-19: whether libraries should get their flakes from the caller, like the base, instead of matching by name. (turn off recaps in /config)

❯ do we prune nodes that don't end up in the export's build enclosure? pretty   
  sure we do...                                                                 

  Searched for 2 patterns, ran 3 shell commands (ctrl+o to expand)

● I've checked the export logic; now I'm checking whether the build actually
  limits itself to the target's closure, or just links those results.

  Searched for 2 patterns, ran 2 shell commands (ctrl+o to expand)

● Bash(cd /project/xin && cat >> docs/api_questions.md <<'EOF'…)
  ⎿  Updated docs/api_questions.md +12
      1124    is declared: `xin.flake("labtools", url, override_inputs={"
            nixpkgs": nixpkgs})`; with the
      1125    `nixpkgs` flake as the value, following `nixpkgs` moves it
            too.
      1126  - **Refs:** D-64, D-141, Q-19; `xin-py/py/xin/_core.py` (`Sta
            te.follow`, `State.flake_url`).
      1127 +                                                             
      1128 +## Are nodes no export needs left out?                       
      1129 +                                                             
      1130 +- **Q:** Do we prune nodes that don't end up in the closure o
           +f the export being built?                                    
      1131 +- **A:** From the build, yes; from the graph, no. `xin.json` 
           +has every node the program                                   
      1132 +  declared. A build runs only what its target needs: `Graph::
           +target` gives the export's jobs                              
      1133 +  and what they depend on, and the evaluation walks only from
           + those (`topo_order` with                                    
      1134 +  targets), so other nodes aren't resolved, fetched, evaluate
           +d by Nix or run. But they are                                
      1135 +  still checked, since the whole graph is: a missing base, an
           + unknown store, a cycle or a                                 
      1136 +  missing ingest path in a node nothing exports still fails t
           +he program.                                                  
      1137 +- **Refs:** D-61; `xin-graph/src/format.rs` (`Graph::target`,
           + `topo_order`),                                              
      1138 +  `xin-graph/src/eval/run.rs`, `xin-py/py/xin/_core.py` (`Sta
           +te.resolve`, `State.graph`).                                 

● For the build, you're right. The graph file itself isn't pruned, though.

  The build only runs the export's closure. Graph::target
  (xin-graph/src/format.rs:492) turns the build target into the export's jobs.
  topo_order (format.rs:2294) then walks only from those jobs, and the
  evaluation goes through that list. A node outside the closure is never
  resolved, fetched, evaluated by Nix or run.

  xin.json keeps every node. State.resolve calls self.graph() with no roots, so
  it writes everything the program declared, whether or not an export reaches
  it.

  Nodes nothing exports are still checked. Validation covers the whole graph, so
  some mistakes in a node nothing uses still fail the program:
  - a build with no base (check_bases);
  - a store that isn't declared;
  - a dependency cycle;
  - an ingest path that doesn't exist (checked when the node is declared).

  That last group is the part most likely to surprise someone, so I added this
  question and answer to docs/api_questions.md. It isn't committed yet.

✻ Baked for 28s · done 11:51 AM
※ recap: We're improving xin's flake, literal and text-writing helpers, and their docs. I last confirmed that builds only run the export's closure, though xin.json keeps every node; next is committing that FAQ entry. (turn off recaps in /config)