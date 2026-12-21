 ▐▛███▛█   Claude Code v2.1.334
▝▜██████▀  Opus 5.5 · Claude Pro
 ▝▝   ▝▝   /project/xin


❯ we currently offer a limited decompression step on fetch jobs. Now, I keep    
  running into 'fetch-and-transform-and-i-don't-care-about-the-original'        
  issues, for example with gzip files, or gzip files that I want in bgzip. I    
  suppose I can always go fetch(ephemeral=True) now and chain a conversion      
  job... I'm just wondering if you have a better idea, since that will leave    
  the input file around until gc                                                

  Ran 6 shell commands (ctrl+o to expand)

● I'd split this into two cases, plus one general fix.

  1. Plain decompression (.gz → the raw file): add it to unpack.
  This is the same kind of step as tar and zip. Decoding is deterministic, so
  the output depends only on the pinned bytes, and the fetch stays declarative.
  Something like unpack: gunzip (and maybe xz/zstd/bzip2 alongside), decoded
  in-process the way D-124 does zip. Only the decoded file gets stored and the
  .gz is never kept, so you don't need an ephemeral fetch or a chained job. One
  thing to get right: use a decoder that reads every gzip member (flate2's
  MultiGzDecoder, not GzDecoder). bgzip files and concatenated gzips have many
  members, and a plain decoder silently stops after the first one.

  2. Re-encoding (gzip → bgzip): don't do this in the fetcher.
  - Encoder output can change between versions. It depends on the compressor's
    implementation, version and level. If xin's fetcher did the bgzip step, a
    new xin release could produce different bytes for the same fetch identity
    (pinned sha256 + unpack). A collected ephemeral would then come back looking
    like a pin conflict.
  - It's computation inside a fetch. That's the back door D-39 rules out, and
    the first "while you're at it" transform would invite the next one.

  So for bgzip, your plan is the right shape: fetch(ephemeral=True) feeding a
  build job with a pinned bgzip from Nix. If you want it to read as one step, a
  xinkit helper (fetch_bgzip(url, sha256) returning the build node) would do
  that.

  3. The general fix is the "until gc" part.
  D-115 already lists this as future work: remove an ephemeral job's outputs
  once every job that uses them has succeeded. That would also cover unpacked
  archives and unsorted BAMs. A simple version:
  - Delete at the end of a successful build, not mid-build.
  - Only delete when the view doesn't link the output and every job in this
    evaluation that uses it succeeded.
  - Under xin watch, either skip it or accept that a new version might
    re-download. D-115's ephemeral remake already handles that correctly, so the
    cost is bandwidth, not correctness.

  With that in place, an ephemeral fetch plus a conversion job only uses the
  extra disk for the length of the build, which removes most of the pressure to
  put transforms into fetch.

  My suggested order is unpack: gunzip, which is small and covers your most
  common case, then eager ephemeral removal. bgzip stays a build job. Want me to
  start on the gunzip unpack?

✻ Churned for 40s · done 11:22 AM

❯ your 3. is essentially just calling 'store gc' after every sucessful watch    
  build, I believe.                                                             

  Ran 2 shell commands (ctrl+o to expand)

● For the ephemeral outputs, yes, that's about right. Right after a successful
  build, HEAD's roots don't include them, so a store gc would remove exactly
  those. The difference is everything else that GC run would also do:

  - Scope. A full GC also removes everything else that's unrooted, such as
    outputs of snapshots that just fell out of the retention window. Running it
    after every build quietly turns on automatic GC, and design.md §4.7 says "GC
    only runs on command, never automatically". Removing only the ephemerals
    that just finished doesn't break that rule. A full GC would.
  - Cost. GC marks from every root in the window and then sweeps the store.
    Running that on every save in watch is a lot of work just to delete a few
    objects whose names the build already knows.
  - Concurrency is the same problem either way, just bigger with full GC. Under
    watch, the next version may already be evaluating when the previous build
    finishes. Targeted removal can only take the ephemerals away from it. A full
    GC could take anything it was about to reuse, for example an intermediate
    from an aged-out snapshot that the edit just reverted to. I couldn't find
    how GC currently guards in-flight builds, so this needs checking either way.

  If you're fine with GC running implicitly, the cheapest version is an opt-in
  flag (xin watch --gc / xin build --gc) that runs the existing GC after each
  successful build. It's honest about what it does and adds no new deletion
  path. Targeted removal is the better default if you want it always on.

✻ Crunched for 20s · done 11:27 AM

❯ you're right. Gc does more. So let's go for the targeted removal. And the     
  further unpack variations on fetch.                                           

  Ran 1 shell command (ctrl+o to expand)

● I'll start with the unpack variants (smaller and self-contained), then
  targeted removal.

  Ran 6 shell commands (ctrl+o to expand)

● Making it auto-detecting: unpack="decompress" decodes gzip/bzip2/xz/zstd (all
  multi-member), reusing the compression crates zip already pulls in. Checking
  crate features now.

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      import re…)
  ⎿  [dependencies]
       base64.workspace = true
       bzip2 = "0.6.1"
     … +19 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/Cargo.toml +4
       6 
       7  [dependencies]
       8    base64.workspace = true
       9 +  bzip2 = "0.6.1"                                              
      10 +  flate2 = { version = "1.1.11", default-features = false, feat
         +ures = ["zlib-rs"] }                                           
      11    fs-err.workspace = true
      12    jiff.workspace = true
      13    libc.workspace = true
      14 +  lzma-rust2 = { version = "0.25.0", default-features = false, 
         +features = ["std", "xz"] }                                     
      15    memchr = "2.8.3"
      16    rustix = { version = "1.1.6", features = ["event", "fs", "net
          ", "process", "thread"] }
      17    serde.workspace = true
     ...
      21    thiserror.workspace = true
      22    toml_edit = "0.25.21"
      23    zip.workspace = true
      24 +  zstd.workspace = true                                        
      25    xin-store = { path = "../xin-store", version = "0.1.0" }
      26 
      27  [dev-dependencies]

● Now the code in fetch.rs:

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-sandbox/src/fetch.rs'; s=open(p).read()…)
  ⎿  14:use std::collections::{BTreeMap, BTreeSet};
     15:use std::io::{self, Read};
     16:use std::process::Command;
     … +7 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/src/fetch.rs +51
      78      /// A zip archive, minus `strip` leading components. Unpack
          ed by xin itself (no `unzip`
      79      /// on the host needed): files, directories, symlinks and t
          he executable bit.
      80      Zip { strip: u32 },
      81 +    /// A compressed file, decompressed by xin itself (D-150): 
         +gzip (bgzip too), bzip2, xz                                    
      82 +    /// or zstd, told apart by their magic bytes; every member,
         + stream or frame of it.                                        
      83 +    Decompress,                                                
      84  }
      85 
      86  #[derive(Clone, Debug, PartialEq, Eq)]
     ...
      824                      unzip(&file, &st.payload(), *strip)?;
      825                      fs::remove_file(&file).pass()?;
      826                  }
      827 +                Unpack::Decompress => {                       
      828 +                    decompress(&file, &st.payload())?;        
      829 +                    fs::remove_file(&file).pass()?;           
      830 +                }                                             
      831              }
      832              let oh = store.commit(st, &ScanSpec::default()).pa
           ss()?.oh;
      833              Ok((got, oh))
     ...
      1020      Ok(())
      1021  }
      1022 
      1023 +/// Decompress `file` into the new file `dest` (D-150). The f
           +ormat comes from the magic bytes,                            
      1024 +/// not the URL: gzip, bzip2, xz or zstd. Concatenated member
           +s (bgzip's blocks, `cat a.gz                                 
      1025 +/// b.gz`), streams and frames are all read, as `gunzip` and 
           +friends do.                                                  
      1026 +fn decompress(file: &std::path::Path, dest: &std::path::Path)
           + -> Result<()> {                                             
      1027 +    let bad =                                                
      1028 +        |what: String| Report::new(FetchError::Invalid(format
           +!("{}: {what}", file.display())));                           
      1029 +    let mut magic = [0u8; 6];                                
      1030 +    let n = {                                                
      1031 +        let mut f = fs::File::open(file).pass()?;            
      1032 +        let mut n = 0;                                       
      1033 +        while n < magic.len() {                              
      1034 +            match f.read(&mut magic[n..]).pass()? {          
      1035 +                0 => break,                                  
      1036 +                k => n += k,                                 
      1037 +            }                                                
      1038 +        }                                                    
      1039 +        n                                                    
      1040 +    };                                                       
     … +29 lines (ctrl+o to expand)

● Bash(cd /project/xin/xin; grep -n "^\*\*D-1[45][0-9]" ../docs/design.md | tail
      -3; python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)
  ⎿  4519:**D-146. The evaluator's semantics are specified; identity first,
      bytes on demand** (decided,
     4628:**D-147. `xin build -n`: what a build would do, without doing it*
     … +3 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +7 -3
      1790                  return invalid(at("submodules"), "only with `
            git`");
      1791              }
      1792              let unpack = match d.unpack.as_deref().unwrap_or(
            "none") {
      1793 -                "none" => {                                  
      1793 +                mode @ ("none" | "decompress") => {          
      1794                      if d.strip.is_some() {
      1795                          return invalid(at("strip"), "only wit
            h \"unpack\": \"tar\" or \"zip\"");
      1796                      }
      1797 -                    Unpack::None                             
      1797 +                    if mode == "none" {                      
      1798 +                        Unpack::None                         
      1799 +                    } else {                                 
      1800 +                        Unpack::Decompress                   
      1801 +                    }                                        
      1802                  }
      1803                  mode @ ("tar" | "zip") => {
      1804                      let strip = match d.strip {
     ...
      1815                  other => {
      1816                      return invalid(
      1817                          at("unpack"),
      1814 -                        format!("unknown unpack mode {other:?
           -} (none, tar, zip)"),                                        
      1818 +                        format!("unknown unpack mode {other:?
           +} (none, tar, zip, decompress)"),                            
      1819                      );
      1820                  }
      1821              };
  ⎿  Updated xin/Cargo.lock +3
      2029  version = "0.1.0"
      2030  dependencies = [
      2031   "base64",
      2032 + "bzip2",                                                    
      2033 + "flate2",                                                   
      2034   "fs-err",
      2035   "insta",
      2036   "jiff 1.1.1",
      2037   "libc",
      2038 + "lzma-rust2",                                               
      2039   "memchr",
      2040   "rustix",
      2041   "serde",

  Ran 2 shell commands (ctrl+o to expand)

● Now the design entry, docs, Python API, and a test.

● Bash(cd /project/xin; python3 - <<'EOF'
      p='docs/design.md'; s=open(p).read()…)
  ⎿  xin/xin-py/py/xin/__init__.py:478:    unpack: Literal["none", "tar", "
     zip", "decompress"] | None = None,
     … +19 lines (ctrl+o to expand)
  ⎿  Updated docs/design.md +19
      4149    single subdirectory), as for a missing path: name the file.
             No guessing by suffix.
      4150  - `ls` and `node.version` are unchanged: without a path they
            mean the output itself.
      4151 
      4152 +**D-150. `unpack: decompress`: a compressed file, decompresse
           +d at fetch time** (implemented:                              
      4153 +`Unpack::Decompress` and `decompress` in `xin-sandbox/src/fet
           +ch.rs`; extends D-39, D-124). Many                           
      4154 +downloads are one compressed file (`.fa.gz`, `.vcf.bgz`, `.ts
           +v.xz`) whose compressed form nobody                          
      4155 +wants. An ephemeral fetch (D-115) plus a job that decompresse
           +s keeps the download around until                            
      4156 +GC, for a step with nothing to decide.                       
      4157 +- **One mode, the format from the magic bytes:** gzip, bzip2,
           + xz, zstd, as `tar` detects its                              
      4158 +  compression; not the URL's suffix. Anything else is an erro
           +r that names `tar`/`zip`. Decoded                            
      4159 +  in-process (`flate2`, `bzip2`, `lzma-rust2`, `zstd`, the cr
           +ates `zip` already brings in).                               
      4160 +- **Every member:** concatenated gzip members (bgzip's blocks
           +), bzip2 and xz streams and zstd                             
      4161 +  frames are all read, as `gunzip` does. A decoder that stops
           + after the first member would                                
      4162 +  silently truncate a bgzipped file.                         
      4163 +- The object is the decompressed file (no directory, like `no
           +ne`). No `strip`.                                            
      4164 +- Identity: `unpack` is `"decompress"` in IH and the lock key
           +; `sha256` stays that of the                                 
      4165 +  download.                                                  
      4166 +- **Decoding only, never encoding.** Recompressing (gzip → bg
           +zip, a level, a block size) is a                             
      4167 +  build job: an encoder's bytes depend on its implementation 
           +and version, so a fetch that                                 
      4168 +  encoded could give other bytes for the same IH after an xin
           + upgrade, and the fetcher would                              
      4169 +  become computation (D-39). Decoding is defined by the forma
           +t alone.                                                     
      4170 +                                                             
      4171  ## 9. Parked topics
      4172  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
      4173 
  ⎿  Updated docs/content/reference/graph-format.md +1 -1
      207  |---|---|---|
      208  | `url` *or* `git` | required | what to download (curl), or th
           e repository to check out (git). `url` may be a list of mirror
           s of the same file, tried in order until one downloads (D-88);
            the lock key is the first |
      209  | `sha256` | optional, url | the file's expected SHA-256 (hex,
            or SRI `sha256-<base64>`) |
      210 -| `unpack` | optional, url | what the output is: `none` (defau
          -lt) the file itself; `tar` a directory, the file unpacked as a
          - tar archive (any compression the host's `tar` reads); `zip` a
          - directory, the file unpacked as a zip archive (by xin itself,
          - D-124) |                                                     
      210 +| `unpack` | optional, url | what the output is: `none` (defau
          +lt) the file itself; `tar` a directory, the file unpacked as a
          + tar archive (any compression the host's `tar` reads); `zip` a
          + directory, the file unpacked as a zip archive (by xin itself,
          + D-124); `decompress` a file, the download decompressed (gzip,
          + bgzip, bzip2, xz or zstd, told by its first bytes; by xin its
          +elf, D-150) |                                                 
      211  | `strip` | optional, tar/zip | leading path components to dro
           p, as `tar --strip-components`; entries with no more than that
            are left out (`1` for most release archives; default `0`) |
      212  | `rev` | optional, git | branch, tag or full commit; default:
            the remote's default branch |
      213  | `submodules` | optional, git | `true` to check out submodule
           s too |
  ⎿  Updated xin/xin-py/py/xin/__init__.py +5 -1
      475      url: str | Sequence[str] | None = None,
      476      git: str | None = None,
      477      sha256: str | None = None,
      478 -    unpack: Literal["none", "tar", "zip"] | None = None,      
      478 +    unpack: Literal["none", "tar", "zip", "decompress"] | None
          + = None,                                                      
      479      strip: int | None = None,
      480      rev: str | None = None,
      481      submodules: bool | None = None,
     ...
      496        xz, zstd: whatever the host's `tar` reads).
      497      - `"zip"`: a directory, the file unpacked as a zip archive
            (by xin itself: files,
      498        directories, symlinks and the executable bit).
      499 +    - `"decompress"`: a file, the download decompressed (by xi
          +n itself): gzip (bgzip and                                    
      500 +      concatenated members included), bzip2, xz or zstd, told 
          +apart by the file's first bytes.                              
      501 +      For `genome.fa.gz` when only `genome.fa` is wanted; no j
          +ob, and the `.gz` isn't kept.                                 
      502 +      Recompressing (to bgzip, say) is a job's work.          
      503 
      504      `strip` (only with `"tar"` or `"zip"`) drops that many lea
           ding path components, as
      505      `tar --strip-components` does: `strip=1` for the usual `to
           ol-1.2/` top directory of a

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin; python3 - <<'EOF'
      p='docs/content/how-to/download-data.md'; s=open(p).read()…)
  ⎿      }
         w.finish().unwrap();
     }
     … +98 lines (ctrl+o to expand)
  ⎿  Updated docs/content/how-to/download-data.md +15
       99 
      100  A `sha256` is the hash of the archive as downloaded.
      101 
      102 +## A compressed file, decompressed                            
      103 +                                                              
      104 +```python                                                     
      105 +genome = xin.fetch("ref/genome", url="https://example.org/GRCh
          +38.fa.gz", unpack="decompress")                               
      106 +```                                                           
      107 +                                                              
      108 +The output is the decompressed file (`GRCh38.fa`'s contents); 
          +the `.gz` isn't kept. gzip,                                   
      109 +bgzip, bzip2, xz and zstd are recognised by the file's first b
          +ytes, whatever the URL ends in.                               
      110 +The `sha256` is still that of the compressed download.        
      111 +                                                              
      112 +To get another compression (a bgzipped file for an index, say)
          +, fetch the file as it is,                                    
      113 +mark it `ephemeral=True`, and recompress in a job: xin only de
          +compresses, since a compressor's                              
      114 +output can change between versions. The download is then remov
          +ed once the job is done                                       
      115 +(see [Free space](../free-space/)).                           
      116 +                                                              
      117  ## A git repository
      118 
      119  ```python

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-sandbox/Cargo.toml'; s=open(p).read()…)
  ⎿      Finished `test` profile [unoptimized + debuginfo] target(s) in 2.8
     6s
     ────────────
     … +17 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-sandbox/Cargo.toml +1
      26 
      27  [dev-dependencies]
      28    fs-err.workspace = true
      29 +  lzma-rust2 = { version = "0.25.0", default-features = false, 
         +features = ["std", "xz", "encoder"] }                          
      30    insta = { version = "1", features = ["filters"] }
      31    tempfile.workspace = true
      32    zstd.workspace = true
  ⎿  Updated xin/xin-sandbox/tests/fetch.rs +85
      331      w.finish().unwrap();
      332  }
      333 
      334 +/// D-150: each format decompressed, every member of it read. 
      335  #[test]
      336 +fn url_decompress() {                                         
      337 +    use std::io::Write;                                       
      338 +    let tmp = tempfile::tempdir().unwrap();                   
      339 +    let s = store(tmp.path(), "store");                       
      340 +    let mut lock = LockFile::load(&tmp.path().join("xin.lock")
          +).unwrap();                                                   
      341 +    let (a, b) = (b"first member\n".as_slice(), b"second membe
          +r\n".as_slice());                                             
      342 +    let gz = |data: &[u8]| {                                  
      343 +        let mut e = flate2::write::GzEncoder::new(Vec::new(), 
          +flate2::Compression::default());                              
      344 +        e.write_all(data).unwrap();                           
      345 +        e.finish().unwrap()                                   
      346 +    };                                                        
      347 +    let bz = |data: &[u8]| {                                  
      348 +        let mut e = bzip2::write::BzEncoder::new(Vec::new(), b
          +zip2::Compression::default());                                
      349 +        e.write_all(data).unwrap();                           
      350 +        e.finish().unwrap()                                   
      351 +    };                                                        
      352 +    let xz = |data: &[u8]| {                                  
      353 +        let mut e =                                           
      354 +            lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::
          +XzOptions::default()).unwrap();                               
      355 +        e.write_all(data).unwrap();                           
      356 +        e.finish().unwrap()                                   
      357 +    };                                                        
      358 +    let zst = |data: &[u8]| zstd::encode_all(data, 3).unwrap()
          +;                                                             
      359 +    let cases: [(&str, &dyn Fn(&[u8]) -> Vec<u8>); 4] =       
      360 +        [("gz", &gz), ("bz2", &bz), ("xz", &xz), ("zst", &zst)
          +];                                                            
      361 +    for (ext, enc) in cases {                                 
      362 +        // Two members back to back, as bgzip writes them; the
          + name says nothing about it.                                  
      363 +        let file = tmp.path().join(format!("data-{ext}.bin"));
      364 +        fs::write(&file, [enc(a), enc(b)].concat()).unwrap(); 
      365 +        let got = fetch(                                      
      366 +            &s,                                               
      367 +            &mut lock,                                        
      368 +            &url_spec(&file, None, Unpack::Decompress),       
      369 +            None,                                             
      370 +        )                                                     
     … +52 lines (ctrl+o to expand)

● Passing. Checking graph-format tests for unpack modes:

  Ran 3 shell commands (ctrl+o to expand)

● Bash(cd /project/xin/xin; grep -n "Node::Fetch" xin-graph/src/format.rs | head
      -3; python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)
  ⎿  434:                    Some(Node::Fetch { .. }) => "fetch",
     508:                Node::Fetch { ephemeral, .. } => *ephemeral,
     598:            Node::Fetch { store, .. } => store.as_deref(),
     … +9 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +28
      3125      }
      3126 
      3127      #[test]
      3128 +    fn fetch_unpack_modes() {                                
      3129 +        let g = |drv: &str| {                                
      3130 +            format!(                                         
      3131 +                r#"{{"xin":1,"nodes":{{"f":{{"kind":"fetch","
           +drv":{{"url":"https://example.org/a.gz"{drv}}}}}}}}}"#       
      3132 +            )                                                
      3133 +        };                                                   
      3134 +        let unpack = |drv: &str| match &parse(&g(drv)).unwrap
           +().nodes["f"] {                                              
      3135 +            Node::Fetch(f) => match &f.spec {                
      3136 +                FetchSpec::Url { unpack, .. } => unpack.clone
           +(),                                                          
      3137 +                _ => panic!(),                               
      3138 +            },                                               
      3139 +            _ => panic!(),                                   
      3140 +        };                                                   
      3141 +        assert_eq!(unpack(""), Unpack::None);                
      3142 +        assert_eq!(unpack(r#","unpack":"decompress""#), Unpac
           +k::Decompress);                                              
      3143 +        assert_eq!(                                          
      3144 +            unpack(r#","unpack":"zip","strip":1"#),          
      3145 +            Unpack::Zip { strip: 1 }                         
      3146 +        );                                                   
      3147 +        let errors = [                                       
      3148 +            r#","unpack":"decompress","strip":1"#,           
      3149 +            r#","unpack":"gunzip""#,                         
      3150 +        ]                                                    
      3151 +        .map(|d| err(&g(d)));                                
      3152 +        insta::assert_snapshot!(errors.join("\n"), @"");     
      3153 +    }                                                        
      3154 +                                                             
      3155 +    #[test]                                                  
      3156      fn netbuild_hosts_are_read_and_checked() {
      3157          let g = |kind: &str, hosts: &str| {
      3158              format!(

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)
  ⎿          FAIL [   0.023s] (1/1) xin-graph format::tests::fetch_unpack_m
     odes
                   1 │+f.drv.strip: only with "unpack": "tar" or "zip"
     … +8 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/format.rs +1 -1
      3132              )
      3133          };
      3134          let unpack = |drv: &str| match &parse(&g(drv)).unwrap
            ().nodes["f"] {
      3135 -            Node::Fetch(f) => match &f.spec {                
      3135 +            Node::Fetch { spec, .. } => match spec {         
      3136                  FetchSpec::Url { unpack, .. } => unpack.clone
            (),
      3137                  _ => panic!(),
      3138              },
  ⎿  Created xin/xin-graph/src/.format.rs.pending-snap +1
      1 +{"run_id":"1697f2a3-ac9b-41e0-9b86-9dd7bfad9503","line":3152,"ne
        +w":{"module_name":"xin_graph__format__tests","snapshot_name":"fe
        +tch_unpack_modes","metadata":{"source":"xin-graph/src/format.rs"
        +,"assertion_line":3152,"expression":"errors.join(\"\\n\")"},"sna
        +pshot":"f.drv.strip: only with \"unpack\": \"tar\" or \"zip\"\nf
        +.drv.unpack: unknown unpack mode \"gunzip\" (none, tar, zip, dec
        +ompress)"},"old":{"module_name":"xin_graph__format__tests","meta
        +data":{},"snapshot":""}}                                        

● Errors look right; filling in the inline snapshot, then moving on to targeted
  removal.
● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-graph/src/format.rs'; s=open(p).read()…)
  ⎿          PASS [   0.016s] (1/1) xin-graph format::tests::fetch_unpack_m
     odes
  ⎿  Updated xin/xin-graph/src/format.rs +4 -1
      3149              r#","unpack":"gunzip""#,
      3150          ]
      3151          .map(|d| err(&g(d)));
      3152 -        insta::assert_snapshot!(errors.join("\n"), @"");     
      3152 +        insta::assert_snapshot!(errors.join("\n"), @r#"      
      3153 +        f.drv.strip: only with "unpack": "tar" or "zip"      
      3154 +        f.drv.unpack: unknown unpack mode "gunzip" (none, tar
           +, zip, decompress)                                           
      3155 +        "#);                                                 
      3156      }
      3157 
      3158      #[test]
  ⎿  Updated xin/xin-graph/src/.format.rs.pending-snap +1
      1  {"run_id":"1697f2a3-ac9b-41e0-9b86-9dd7bfad9503","line":3152,"ne
         w":{"module_name":"xin_graph__format__tests","snapshot_name":"fe
         tch_unpack_modes","metadata":{"source":"xin-graph/src/format.rs"
         ,"assertion_line":3152,"expression":"errors.join(\"\\n\")"},"sna
         pshot":"f.drv.strip: only with \"unpack\": \"tar\" or \"zip\"\nf
         .drv.unpack: unknown unpack mode \"gunzip\" (none, tar, zip, dec
         ompress)"},"old":{"module_name":"xin_graph__format__tests","meta
         data":{},"snapshot":""}}
      2 +{"run_id":"9ffaff54-cad0-4b2d-ba25-dab344cf42fa","line":3152,"ne
        +w":null,"old":null}                                             

● Part 1 works. Committing it, then on to targeted removal.

  Ran 3 shell commands (ctrl+o to expand)

● There's a targeted GC mode (GcOptions::only, used by locations makeitso 
  --remove) that keeps full liveness while letting only named objects go, which
  is the safety we need. I'm checking how it's used in the build and watch flow
  next. · summary

  Ran 5 shell commands (ctrl+o to expand)

● Claude will check whether the GC honours the process's own temp roots, since
  if it does, a targeted GC from inside xin watch would never delete anything. 
  · summary

  Ran 2 shell commands (ctrl+o to expand)

● Excluding own temp roots and own lease makes a targeted GC from inside the
  build process workable. I still need to check what the CLI passes as
  extra_roots and whether done can overlap with the read-builds (D-139) in the
  same process. · summary

  Ran 5 shell commands (ctrl+o to expand)

● The watcher runs the program on its own thread, so its read-builds can overlap
  with done, and a new version may carry over an ephemeral job's "done" status
  even after its outputs were removed. I'm checking how that carrying works now.
  · summary

  Ran 2 shell commands (ctrl+o to expand)

● Removing inside done is safe because supersede re-checks availability on the
  engine thread afterward; only the Rounds read-builds run concurrently, so I'll
  lock those and look for helpers on Status next. · summary

  Ran 2 shell commands (ctrl+o to expand)

● I've settled the plan: the "which outputs are spent" logic goes in xin-graph
  where it can be tested, and done in the CLI handles the removal for the main
  build via a targeted gc(only=…), skipping it while read-builds run. · summary

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-graph/src/eval/mod.rs'; s=open(p).read()…)
  ⎿  use xin_remote::Fetched;
     use xin_sandbox::{How, Ref};
     use xin_store::{
     … +4 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/eval/mod.rs +45
      282      pub fn ok(&self) -> bool {
      283          self.nodes.iter().all(|(_, s)| s.ok())
      284      }
      285 +                                                              
      286 +    /// The outputs of `graph`'s ephemeral jobs this evaluatio
          +n is done with (D-151): in the                                
      287 +    /// project store, and every job here that uses them succe
          +eded. A job that failed or                                    
      288 +    /// didn't get to run may need them again soon. Whether so
          +mething else still keeps them                                 
      289 +    /// (the view, another snapshot, `refs`) is for GC to say.
          + Job id → its outputs.                                        
      290 +    pub fn spent_ephemeral(&self, graph: &Graph) -> BTreeMap<S
          +tring, BTreeSet<Oh>> {                                        
      291 +        let ephemeral: BTreeSet<String> = graph.ephemeral_jobs
          +().into_iter().collect();                                     
      292 +        if ephemeral.is_empty() {                             
      293 +            return BTreeMap::new();                           
      294 +        }                                                     
      295 +        let mut users_ok: BTreeMap<&str, bool> = BTreeMap::new
          +();                                                           
      296 +        for (id, st) in &self.nodes {                         
      297 +            let Some(node) = graph.nodes.get(id) else {       
      298 +                continue;                                     
      299 +            };                                                
      300 +            for dep in node.deps() {                          
      301 +                if ephemeral.contains(dep) {                  
      302 +                    *users_ok.entry(dep).or_insert(true) &= st
          +.ok();                                                        
      303 +                }                                             
      304 +            }                                                 
      305 +        }                                                     
      306 +        self.nodes                                            
      307 +            .iter()                                           
      308 +            .filter(|(id, st)| {                              
      309 +                ephemeral.contains(id)                        
      310 +                    && st.store().is_none()                   
      311 +                    && users_ok.get(id.as_str()).copied().unwr
          +ap_or(true)                                                   
      312 +            })                                                
      313 +            .filter_map(|(id, st)| {                          
      314 +                let outputs: BTreeSet<Oh> = match st {        
      315 +                    Status::Fetched { oh, .. } => [*oh].into()
          +,                                                             
      316 +                    Status::Built { outputs, claim, .. }      
      317 +                        if !matches!(claim, ClaimOutcome::Conf
          +lict { .. }) =>                                               
      318 +                    {                                         
      319 +                        outputs.values().copied().collect()   
      320 +                    }                                         
      321 +                    Status::Cached { outputs, .. } | Status::P
          +laced { outputs, .. } => {                                    
     … +11 lines (ctrl+o to expand)

● Now the targeted path in store GC: with only, skip listing all of o/.

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-store/src/gc.rs'; s=open(p).read()…)
  ⎿  Updated xin/xin-store/src/gc.rs +11 -5
      231          let live = sources.close(roots)?;
      232          report.live_objects = live.objects.iter().filter(|o| s
           elf.available(o)).count();
      233 
      234 -        // Dead objects.                                      
      235 -        for oh in self.all_objects()? {                       
      236 -            if live.objects.contains(&oh)                     
      237 -                || opts.only.as_ref().is_some_and(|only| !only
          -.contains(&oh))                                               
      238 -            {                                                 
      234 +        // Dead objects: of `o/`, or only of those that may go
          + (no need to list it all).                                    
      235 +        let candidates = match &opts.only {                   
      236 +            Some(only) => only                                
      237 +                .iter()                                       
      238 +                .filter(|oh| fs::symlink_metadata(self.object_
          +path(oh)).is_ok())                                            
      239 +                .copied()                                     
      240 +                .collect(),                                   
      241 +            None => self.all_objects()?,                      
      242 +        };                                                    
      243 +        for oh in candidates {                                
      244 +            if live.objects.contains(&oh) {                   
      245                  continue;
      246              }
      247              let bytes = if self.is_glue(&oh) {

● Now the CLI: factoring out the result-link roots so store gc and the build
  share them.

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-cli/src/store/gc.rs'; s=open(p).read()…)
  ⎿  6:use std::process::ExitCode;
     8:use clap::ArgGroup;
     9:use fs_err as fs;
     … +17 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/store/gc.rs +31 -21
       99      Ok(ExitCode::SUCCESS)
      100  }
      101 
      102 -/// The objects part of `xin store gc`.                       
      103 -fn collect(                                                   
      104 -    cx: &Ctx,                                                 
      102 +/// What the result links keep alive (D-55): those of the proj
          +ect at `project` and of its                                   
      103 +/// clones (D-68). `warn` hears of a clone whose links can't b
          +e read.                                                       
      104 +pub(crate) fn result_link_roots(                              
      105      s: &Store,
      106 -    a: &GcArgs,                                               
      107 -    snapshots: Snapshots,                                     
      108 -    dry_run: bool,                                            
      109 -    retention: &xin_store::Retention,                         
      110 -) -> Res<()> {                                                
      111 -    let all = matches!(snapshots, Snapshots::All);            
      112 -    // Every working directory's result links (D-55): the proj
          -ect's and its clones' (D-68).                                 
      113 -    let mut extra_roots = Vec::new();                         
      114 -    match xin_graph::results::project_root(&fs::canonicalize(&
          -cx.store_path).pass()?) {                                     
      115 -        Some(root) => extra_roots.extend(xin_graph::results::l
          -inked_objects(&root).pass()?),                                
      116 -        None if s.header().shared => {}                       
      117 -        None => eprintln!(                                    
      118 -            "xin: not a project store (<project>/.xin/store): 
          -no result view to keep alive"                                 
      119 -        ),                                                    
      106 +    project: Option<&Path>,                                   
      107 +    warn: &mut dyn FnMut(String),                             
      108 +) -> Res<Vec<Oh>> {                                           
      109 +    let mut roots = Vec::new();                               
      110 +    if let Some(root) = project {                             
      111 +        roots.extend(xin_graph::results::linked_objects(root).
          +pass()?);                                                     
      112      }
      113      for wt in s.worktrees().pass()? {
      114          let here = wt.root.as_ref().filter(|r| {
     ...
      116                  .is_ok_and(|id| id.trim() == wt.id)
      117          });
      118          match here {
      127 -            Some(root) => extra_roots.extend(xin_graph::result
          -s::linked_objects(root).pass()?),                             
      128 -            None => eprintln!(                                
      129 -                "xin: clone {} ({}) is gone: its HEAD and hist
          -ory are kept, its result links can't be read",                
      119 +            Some(root) => roots.extend(xin_graph::results::lin
          +ked_objects(root).pass()?),                                   
     … +31 lines (ctrl+o to expand)

● Bash(cd /project/xin/xin; sed -i 's/^use std::process::ExitCode;/use
      std::path::Path;\nuse std::process::ExitCode;/' xin-cli/src/store/gc.rs;
      cargo build -p xin-cli…)
  ⎿  xin-cli/src/main.rs:23:mod store;
     xin-cli/src/store/mod.rs:6:mod gc;
     xin-cli/src/store/mod.rs:7:pub(crate) mod locations;
  ⎿  Updated xin/xin-cli/src/store/gc.rs +1
      3  //! themselves (`prune.rs`), with `--failed` the kept failed att
         empts. And the retention rules
      4  //! (D-116) these share.
      5 
      6 +use std::path::Path;                                            
      7  use std::process::ExitCode;
      8 
      9  use clap::ArgGroup;

● Bash(cd /project/xin/xin; sed -i 's/^mod gc;/pub(crate) mod gc;/'
      xin-cli/src/store/mod.rs; grep -n "^use\|^    sync" xin-cli/src/build.rs |
      head -30)
  ⎿  4:use crate::format::{Block, human, outs, short, status};
     5:use std::cell::{Cell, RefCell};
     6:use std::collections::BTreeMap;
     … +18 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/src/store/mod.rs +1 -1
      3  //! check where results are (`locations.rs`), archive Nix paths 
         (`nix.rs`).
      4 
      5  mod forget;
      6 -mod gc;                                                         
      6 +pub(crate) mod gc;                                              
      7  pub(crate) mod locations;
      8  mod nix;
      9  mod prune;

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-cli/src/build.rs'; s=open(p).read()…)
  ⎿  Updated xin/xin-cli/src/build.rs +75 -3
       3 
       4  use crate::format::{Block, human, outs, short, status};
       5  use std::cell::{Cell, RefCell};
       6 -use std::collections::BTreeMap;                                
       6 +use std::collections::{BTreeMap, BTreeSet};                    
       7  use std::path::{Path, PathBuf};
       8  use std::process::ExitCode;
       9  use std::sync::atomic::{AtomicBool, Ordering};
      10 -use std::sync::{Arc, Mutex, mpsc};                             
      10 +use std::sync::{Arc, Mutex, RwLock, TryLockError, mpsc};       
      11  use std::time::Duration;
      12 
      13  use clap_complete::engine::ArgValueCompleter;
     ...
      16  use xin_graph::results::Live;
      17  use xin_graph::snapshot::ProgramBuilds;
      18  use xin_graph::{Evaluation, Graph, Status};
      19 -use xin_store::{Pass, Report, Snap, Store};                    
      19 +use xin_store::{Oh, Pass, Report, Snap, Store};                
      20 
      21  use crate::context::{Ctx, LOCK, refresh_roots};
      22  use crate::error::Wrap;
     ...
      167      built: Mutex<ProgramBuilds>,
      168      /// …handed to that snapshot, until its version is done.
      169      built_for: Mutex<BTreeMap<Snap, ProgramBuilds>>,
      170 +    /// Held (shared) while the program's builds evaluate: the
          +y may be using an ephemeral                                   
      171 +    /// job's outputs, which the build's versions then leave a
          +lone (D-151).                                                 
      172 +    busy: RwLock<()>,                                         
      173  }
      174 
      175  impl<'a> Rounds<'a> {
     ...
      186              budget,
      187              built: Mutex::default(),
      188              built_for: Mutex::default(),
      189 +            busy: RwLock::default(),                          
      190          }
      191      }
      192 
     ...
      197          guard(&self.built_for).insert(*snap, built);
      198      }
      199 
     … +89 lines (ctrl+o to expand)

● Compiles. Now an end-to-end test; looking at the existing ephemeral CLI test:

  Ran 2 shell commands (ctrl+o to expand)

● These existing tests assumed the ephemeral output survives until store gc, so
  they need updating. Running them to see:

  Ran 1 shell command (ctrl+o to expand)

● They fail right where they expected store gc to find the output. That's the
  intended change. Updating them so the build itself removes it:

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      import re…)
  ⎿          PASS [   0.363s] (1/5) xin-cli::snapshot an_ephemeral_netbuild
     _that_changes_its_output_fails_loudly
             PASS [   0.364s] (2/5) xin-cli::snapshot ephemeral_fetches_are
     … +7 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/snapshot.rs +29 -14
      361      );
      362  }
      363 
      364 -/// D-115: GC collects an ephemeral job's outputs even for HEA
          -D; the next build doesn't make                                
      365 -/// them again until a job that uses them has to run.         
      364 +/// D-115, D-151: an ephemeral job's outputs go once what uses
          + them is done, even for HEAD;                                 
      365 +/// the next build doesn't make them again until a job that us
          +es them has to run.                                           
      366  #[test]
      367  fn ephemeral_outputs_are_made_again_only_when_needed() {
      368      if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
     ...
      383      };
      384      graph("cat $in_r/big > f");
      385      let o = xin(dir, &["build"]);
      386 -    assert!(o.status.success(), "{}", text(&o));              
      386 +    let out = text(&o);                                       
      387 +    assert!(o.status.success(), "{out}");                     
      388 
      388 -    // HEAD's own intermediate goes.                          
      389 +    // HEAD's own intermediate goes: the build removes it once
          + `top` is done (D-151),                                       
      390 +    // and GC finds nothing left.                             
      391 +    assert!(                                                  
      392 +        out.contains("removed the outputs of ephemeral mid (")
          +,                                                             
      393 +        "{out}"                                               
      394 +    );                                                        
      395      let o = xin(dir, &["store", "gc", "-n"]);
      396      assert!(
      391 -        text(&o).contains(" live, 1 would be deleted"),       
      397 +        text(&o).contains(" live, 0 would be deleted"),       
      398          "{}",
      399          text(&o)
      400      );
      395 -    assert!(xin(dir, &["store", "gc"]).status.success());     
      401      // Nothing needs it: it isn't made again. It is known (D-1
           46).
      402      let o = xin(dir, &["build"]);
      403      let out = text(&o);
     ...
      466      };
      467      graph("cat $in_r > f");
      468      let o = xin(dir, &["build"]);
      464 -    assert!(o.status.success(), "{}", text(&o));              
      469 +    let out = text(&o);                                       
     … +45 lines (ctrl+o to expand)

● Passing. Adding a test for the cases where outputs must stay: a failed
  consumer and a view-linked ephemeral.
  Ran 2 shell commands (ctrl+o to expand)

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-cli/tests/snapshot.rs'; s=open(p).read()…)
  ⎿          FAIL [   0.492s] (1/1) xin-cli::snapshot ephemeral_outputs_sta
     y_while_still_wanted
         test ephemeral_outputs_stay_while_still_wanted ... FAILED
     … +6 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/snapshot.rs +56
      441      );
      442  }
      443 
      444 +/// D-151: an ephemeral job's outputs stay while a job that us
          +es them failed (it will want                                  
      445 +/// them again once fixed), and while the result view links th
          +em.                                                           
      446 +#[test]                                                       
      447 +fn ephemeral_outputs_stay_while_still_wanted() {              
      448 +    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() { 
      449 +        return;                                               
      450 +    }                                                         
      451 +    let tmp = tempfile::tempdir().unwrap();                   
      452 +    let dir = tmp.path();                                     
      453 +    project(dir, &[]);                                        
      454 +    let graph = |top: &str| {                                 
      455 +        let text = fs::read_to_string(dir.join("xin.json")).un
          +wrap();                                                       
      456 +        let (head, _) = text.rsplit_once("}}").unwrap();      
      457 +        let nodes = format!(                                  
      458 +            r#",                                              
      459 +"mid": {{"kind": "build", "drv": {{"base": "base", "inputs": {
          +{"r": "r1"}}, "script": "seq 1 3000 > big"}}, "meta": {{"ephem
          +eral": true}}}},                                              
      460 +"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {
          +{"r": "mid"}}, "script": "{top}"}}}}"#                        
      461 +        );                                                    
      462 +        fs::write(dir.join("xin.json"), format!("{head}{nodes}
          +}}}}")).unwrap();                                             
      463 +    };                                                        
      464 +    let removed = |out: &str| out.contains("removed the output
          +s of ephemeral");                                             
      465 +                                                              
      466 +    // `top` fails: `mid` stays for the fixed `top`, which the
          +n doesn't make it again.                                      
      467 +    graph("cat $in_r/big > f; exit 1");                       
      468 +    let o = xin(dir, &["build"]);                             
      469 +    let out = text(&o);                                       
      470 +    assert!(!o.status.success(), "{out}");                    
      471 +    assert!(!removed(&out), "{out}");                         
      472 +    graph("cat $in_r/big > f");                               
      473 +    let o = xin(dir, &["build"]);                             
      474 +    let out = text(&o);                                       
      475 +    assert!(o.status.success(), "{out}");                     
      476 +    assert!(                                                  
      477 +        !out.lines()                                          
      478 +            .any(|l| l.starts_with("built") && l.contains("mid
          +")),                                                          
      479 +        "{out}"                                               
      480 +    );                                                        
     … +22 lines (ctrl+o to expand)

  Ran 1 shell command (ctrl+o to expand)

● The important parts pass. Only my guess at the view path for a single target
  was wrong:

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-cli/tests/snapshot.rs'; s=open(p).read()…)
  ⎿  Updated xin/xin-cli/tests/snapshot.rs +4
      488      let out = text(&o);
      489      assert!(o.status.success(), "{out}");
      490      assert!(!removed(&out), "{out}");
      491 +    eprintln!("{out}");                                       
      492 +    for e in walkdir_list(dir) { eprintln!("{e}"); }          
      493      assert_eq!(
      494          fs::read_to_string(dir.join("results/mid/big"))
      495              .unwrap()
     ...
      843          "{out}"
      844      );
      845  }
      846 +                                                              
      847 +fn walkdir_list(d: &Path) -> Vec<String> { let mut v=vec![]; f
          +or e in fs::read_dir(d).unwrap() { let e=e.unwrap(); v.push(e.
          +path().display().to_string()); if e.file_type().unwrap().is_di
          +r() && !e.path().ends_with(".xin") && !e.path().ends_with("bas
          +e") { v.extend(walkdir_list(&e.path())); } } v }              

  Ran 1 shell command (ctrl+o to expand)

● Ad-hoc targets go to results-adhoc/. Fixing the path and dropping the debug
  code:

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-cli/tests/snapshot.rs'; s=open(p).read()…)
  ⎿          PASS [   0.383s] (1/6) xin-cli::snapshot an_ephemeral_netbuild
     _that_changes_its_output_fails_loudly
             PASS [   0.385s] (2/6) xin-cli::snapshot ephemeral_fetches_are
     … +10 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/snapshot.rs +2 -6
      483          "{out}"
      484      );
      485 
      486 -    // Built as a target, the view links it: it stays.        
      486 +    // Built as a target, the view links it: made again, and i
          +t stays.                                                      
      487      let o = xin(dir, &["build", "mid"]);
      488      let out = text(&o);
      489      assert!(o.status.success(), "{out}");
      490      assert!(!removed(&out), "{out}");
      491 -    eprintln!("{out}");                                       
      492 -    for e in walkdir_list(dir) { eprintln!("{e}"); }          
      491      assert_eq!(
      494 -        fs::read_to_string(dir.join("results/mid/big"))       
      492 +        fs::read_to_string(dir.join("results-adhoc/mid/big")) 
      493              .unwrap()
      494              .lines()
      495              .count(),
     ...
      841          "{out}"
      842      );
      843  }
      846 -                                                              
      847 -fn walkdir_list(d: &Path) -> Vec<String> { let mut v=vec![]; f
          -or e in fs::read_dir(d).unwrap() { let e=e.unwrap(); v.push(e.
          -path().display().to_string()); if e.file_type().unwrap().is_di
          -r() && !e.path().ends_with(".xin") && !e.path().ends_with("bas
          -e") { v.extend(walkdir_list(&e.path())); } } v }              

● Now a watch check, since that's where the D-115 caveat was. Looking for a
  watch test harness:

  Ran 2 shell commands (ctrl+o to expand)

● Bash(cd /project/xin/xin; sed -n 151,166p xin-cli/tests/watch.rs; cat >>
      xin-cli/tests/watch.rs <<'EOF'…)
  ⎿  fn base(dir: &std::path::Path) {
         let bin = dir.join("base/bin");
         fs::create_dir_all(&bin).unwrap();
     … +40 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/watch.rs +47
      337      fs::write(dir.join("b.txt"), "b1").unwrap();
      338      w.until_result(&dir.join("results/seen/seen"), "b1", 60);
      339  }
      340 +                                                              
      341 +/// D-151 under `xin watch`: each version removes an ephemeral
          + download once what uses it is                                
      342 +/// done, and the next version that needs it downloads it agai
          +n rather than carrying over a                                 
      343 +/// path that is gone.                                        
      344 +#[test]                                                       
      345 +fn ephemeral_outputs_go_after_each_version() {                
      346 +    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() { 
      347 +        return;                                               
      348 +    }                                                         
      349 +    let tmp = tempfile::tempdir().unwrap();                   
      350 +    let dir = tmp.path();                                     
      351 +    base(dir);                                                
      352 +    fs::write(dir.join("big.txt"), "data\n").unwrap();        
      353 +    let url = format!("file://{}", dir.join("big.txt").display
          +());                                                          
      354 +    let graph = |script: &str| {                              
      355 +        fs::write(                                            
      356 +            dir.join("xin.json"),                             
      357 +            format!(                                          
      358 +                r#"{{"xin": 1, "nodes": {{                    
      359 +"base": {{"kind": "ingest", "drv": {{"path": "base"}}}},      
      360 +"dl": {{"kind": "fetch", "drv": {{"url": "{url}"}}, "meta": {{
          +"ephemeral": true}}}},                                        
      361 +"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {
          +{"r": "dl"}}, "script": "{script}"}}}}}}}}"#                  
      362 +            ),                                                
      363 +        )                                                     
      364 +        .unwrap();                                            
      365 +    };                                                        
      366 +    graph("cat $in_r > f");                                   
      367 +    let mut w = Watching::start(dir);                         
      368 +    let line = w.until("removed the outputs of ephemeral", 60)
          +;                                                             
      369 +    assert!(line.contains(" dl ("), "{line}");                
      370 +    w.until("watching for changes", 10);                      
      371 +    assert_eq!(                                               
      372 +        fs::read_to_string(dir.join("results/top/f")).unwrap()
          +,                                                             
      373 +        "data\n"                                              
      374 +    );                                                        
      375 +                                                              
      376 +    graph("cat $in_r $in_r > f");                             
     … +10 lines (ctrl+o to expand)

● The watch-test base has no cat. Adding it there:

● Bash(cd /project/xin/xin; sed -i 's/    for a in \["sh", "echo", "sleep"\] {/
        for a in ["sh", "echo", "sleep", "cat"] {/' xin-cli/tests/watch.rs;
      cargo nextest ru…)
  ⎿          PASS [   1.405s] (1/6) xin-cli::watch an_edit_stops_a_program_
     that_runs_on
             PASS [   1.848s] (2/6) xin-cli::watch an_edit_stops_a_slow_bui
     … +47 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-cli/tests/watch.rs +1 -1
      156          bin.join("busybox"),
      157      )
      158      .unwrap();
      159 -    for a in ["sh", "echo", "sleep"] {                        
      159 +    for a in ["sh", "echo", "sleep", "cat"] {                 
      160          fs_err::os::unix::fs::symlink("busybox", bin.join(a)).
           unwrap();
      161      }
      162  }

● The watch test exposed a gap: dl kept its Fetched status after its bytes were
  gone, so top failed with "no job here makes again". I'm checking how status
  carrying and on-demand remakes interact. · summary

  Ran 2 shell commands (ctrl+o to expand)

● Lazily carried ephemerals with collected bytes end up without a maker, since
  supersede skips that check and carrying skips lookup. The fix is to never
  carry a status whose bytes are missing, so it gets looked up again and
  registers its maker. · summary

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-graph/src/eval/run.rs'; s=open(p).read()…)
  ⎿  27:    pub(super) lazy: HashSet<String>,
     53:        // (D-146). A fetch is lazy only if pinned (see `known_fetc
     h`).
     … +8 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/eval/run.rs +8 -5
      202 
      203  /// Take a new version while `old` runs (D-53). A node is kept
            if the old version evaluated a
      204  /// node of that job id with the same recipe, its dependencies
            are kept and its source didn't
      205 -/// change: then a finished, successful status carries over (u
          -nless the new version wants the                               
      206 -/// bytes of a job's outputs and they aren't here, D-146), and
          - a running task finishes into                                 
      205 +/// change: then a finished, successful status carries over (u
          +nless a job's outputs aren't                                  
      206 +/// here any more: it is looked up again, D-146, D-151), and a
          + running task finishes into                                   
      207  /// the new version. Other running builds are cancelled; retur
           ned: the job ids.
      208  pub(super) fn supersede(
      209      store: &Store,
     ...
      246          if !kept.contains(id.as_str()) {
      247              continue;
      248          }
      249 +        // Bytes gone since (GC, an ephemeral job's outputs re
          +moved, D-151): looked up again,                               
      250 +        // so a job that needs them finds what makes them agai
          +n (D-115, D-146), lazy or not.                                
      251          let bytes_missing = |s: &Status| match s {
      250 -            Status::Cached { outputs, .. } | Status::Built { o
          -utputs, .. } => {                                             
      251 -                !new.lazy.contains(id) && !outputs.values().al
          -l(|oh| store.available(oh))                                   
      252 -            }                                                 
      252 +            Status::Cached { outputs, .. }                    
      253 +            | Status::Built { outputs, .. }                   
      254 +            | Status::Placed { outputs, .. } => !outputs.value
          +s().all(|oh| store.available(oh)),                            
      255 +            Status::Fetched { oh, .. } => !store.available(oh)
          +,                                                             
      256              _ => false,
      257          };
      258          if let Some(s) = old

● Passes. Is there a scenario test (.scn, simulator) that can pin this carry
  rule down at the engine level?

  Ran 1 shell command (ctrl+o to expand)

● The scenario language can't remove bytes at a version boundary, so the CLI
  watch test will cover that case. I'm updating the docs next, including D-151,
  the D-115 "for later" note, and the user docs about store gc. · summary

  Ran 2 shell commands (ctrl+o to expand)

● Bash(cd /project/xin; python3 - <<'EOF'
      def edit(p, pairs):…)
  ⎿  538:  roots for outputs. The window is user policy. **GC only runs on
     command, never automatically.**
     4177:roots, clear partials), against "GC only runs on command" (§4.7).
  ⎿  Updated docs/content/how-to/free-space.md +9 -4
      70  `-v` lists the snapshots inside, each with why.
      71 
      72  An intermediate too big to keep even for the latest build (an u
          npacked archive, an unsorted
      73 -BAM): mark its job `ephemeral=True`. `xin store gc` then collec
         -ts its outputs whenever no                                     
      74 -result view links them. A build doesn't make them again just be
         -cause they're gone, only when                                  
      75 -a job that uses them has to run.                               
      73 +BAM): mark its job `ephemeral=True`. The build removes its outp
         +uts as soon as every job                                       
      74 +that uses them has succeeded (`removed the outputs of ephemeral
         + …`), and `xin store gc`                                       
      75 +collects any that are left. Either way, outputs a result view l
         +inks stay. A build doesn't                                     
      76 +make them again just because they're gone, only when a job that
         + uses them has to run.                                         
      77 
      78 +They stay while a job that uses them failed, so the fixed job d
         +oesn't have to wait for them                                   
      79 +again, and while another xin process has the project store open
         + (then `xin store gc` collects                                 
      80 +them).                                                         
      81 +                                                               
      82  The same goes for a download too big to keep, such as an archiv
          e a job only unpacks:
      78 -`xin.fetch(…, ephemeral=True)`. Once collected, it is downloade
         -d again (and checked against its                               
      83 +`xin.fetch(…, ephemeral=True)`. Once removed, it is downloaded 
         +again (and checked against its                                 
      84  pin) only when a job that uses it has to run; a netbuild's outp
          ut likewise
      85  (`xin.netbuild(…, ephemeral=True)`). Any of them can be marked
          later, too:
      86  `node.set(ephemeral=True)`, or `xin.tree["downloads/*"].set(eph
          emeral=True)`.
  ⎿  Updated docs/content/reference/graph-format.md +4 -3
      226    (trust on first use). Later downloads must match the pin: a
           mismatch is an error.
      227    `xin lock update <job id>` forgets the pin; `xin lock list`
           shows the pins.
      228  - `meta.ephemeral`: `true` for a download too big to keep (`{"
           kind": "fetch", "drv": {…},
      229 -  "meta": {"ephemeral": true}}`): no snapshot keeps its output
          - in `xin store gc` unless the                                 
      230 -  result view links it; once it is collected, a build counts t
          -he fetch as known and downloads                               
      229 +  "meta": {"ephemeral": true}}`): the build removes its output
          + once every job that uses it                                  
      230 +  has succeeded (D-151), and no snapshot keeps it in `xin stor
          +e gc`, unless the result view                                 
      231 +  links it; once it is gone, a build counts the fetch as known
          + and downloads                                                
      232    it again (checked against its pin) only when a job that uses
            it has to run and no server has
      233    it (D-115, D-146). Not part of the identity.
      234  - `meta.store`: one of `stores`, where a download goes (defaul
           t: `defaults.meta.store`, else
     ...
      283  | `group` | optional | which jobs are alike (job id syntax), f
           or time and memory estimates (D-53). Set it for the jobs one p
           arameterized definition makes. Default: the job id's parent pa
           th plus the recipe's shape (base, script or command, input/out
           put/env names), shown as `<parent>/*~<hex>` |
      284  | `trace` | optional | `true`: record which input objects the
           job uses and which files it opens (D-57), shown by `xin job ac
           cessed <job>`. A job already built runs once more to get a tra
           ce |
      285  | `hosts` | optional | a netbuild's servers, `["example.org"]`
            (not for a build): it waits for them as a fetch does, one fet
           ch or netbuild per server at a time unless the top-level `fetc
           h.hosts` allows more (D-121) |
      285 -| `ephemeral` | optional | `true`: no snapshot keeps the outpu
          -ts in `xin store gc` unless the result view links them; once t
          -hey are collected, a build counts the job as known and runs it
          - again only when a job that uses it has to run and no server h
          -as them (D-115, D-146). A netbuild run again must give its pin
          - |                                                            
      286 +| `ephemeral` | optional | `true`: the build removes the outpu
          +ts once every job that uses them has succeeded (D-151), and no
          + snapshot keeps them in `xin store gc`, unless the result view
          + links them; once they are gone, a build counts the job as kno
          +wn and runs it again only when a job that uses it has to run a
          +nd no server has them (D-115, D-146). A netbuild run again mus
          +t give its pin |                                              
      287  | `fork` | optional | the parts of a job with a prelude, so th
           at it can run in a fork host (D-91): `{"host": <id>, "lang": "
           python", "interpreter": <shell path>, "prelude": [part, …], "b
           ody": part, "inputs": [<the prelude's inputs>], "env": [<the p
           relude's variables>]}`, where a part is `{"text": <code>}` or
           `{"file": <shell path, e.g. "$in_lib">}`. Written by `builder.
           prelude(…)`. The script rendered from it (its body followed by
            `"$@"` when the job has `args`) must be byte-identical to `dr
           v.script` (an error otherwise); the host id can't be a job's.
           Not for a netbuild. Whenever a host isn't used, the job runs c
           old, with the same meaning |
      288 
      289  **Resources and parallel builds (D-46).** Builds run in parall
           el within a budget: the CPUs
  ⎿  Updated xin/xin-py/py/xin/__init__.py +8 -8
      513      request headers: `headers={"Referer": "https://example.org
           /"}`. They don't change the pin.
      514      They are in the graph and the job log: no secrets.
      515 
      516 -    `ephemeral`: a download too big to keep (a large archive o
          -nly unpacked by a job):                                       
      517 -    `xin store gc` collects it even for the latest build, unle
          -ss a result view links it, and it                             
      518 -    is downloaded again (and checked against its pin) only whe
          -n a job that uses it has to run.                              
      516 +    `ephemeral`: a download too big to keep (a large archive o
          +nly unpacked by a job): the                                   
      517 +    build removes it once every job that uses it has succeeded
          + (`xin store gc` collects it                                  
      518 +    otherwise), unless a result view links it, and it is downl
          +oaded again (and checked against its pin) only when a job that
          + uses it has to run.                                          
      519      Changing it never downloads again; `node.set(ephemeral=Tru
           e)` sets it later.
      520 
      521      `store`: which of the project's stores the download goes t
           o (`xin.store`), as for `build`;
     ...
      567        project store, or the one declared with `default=True`);
      568      - `group`: which jobs are alike, for time and memory estim
           ates (default: the same template);
      569      - `trace`: record which inputs the job actually uses (`xin
            job accessed`);
      570 -    - `ephemeral`: an intermediate too big to keep: `xin store
          - gc` collects its outputs even for                            
      571 -      the latest build, unless a result view links them, and a
          - build makes them again only when                             
      572 -      a job that uses them has to run.                        
      570 +    - `ephemeral`: an intermediate too big to keep: the build 
          +removes its outputs once every job                            
      571 +      that uses them has succeeded (`xin store gc` collects th
          +em otherwise), unless a result                                
      572 +      view links them, and a build makes them again only when 
          +a job that uses them has to run.                              
      573 
      574      `export` adds the job to an export (`Export`, as every nod
           e's `export=` and `node.export()`):
      575      `True` its `out` to `default`, `"qc"` its `out` to `qc`, `
           {"pdf": True, "png": True}` those
     ...
      624      those written into the script (`{token}`) need not be name
           d here. Their names are part of
      625      the recipe, their values aren't.
      626 
      627 -    `ephemeral`: as for `build`, an output too big to keep: `x
          -in store gc` collects it even for                             
      628 -    the latest build, and it is made again (and checked agains
          -t its pin) only when a job that                               
      627 +    `ephemeral`: as for `build`, an output too big to keep: re
          +moved once every job that uses it                             
      628 +    has succeeded (or by `xin store gc`), and made again (and 
          +checked against its pin) only when a job that                 
      629      uses it has to run.
      630      """
      631      _core.check_kwargs("netbuild", fields, NetbuildFields.__op
           tional_keys__)
  ⎿  Updated docs/design.md +28 -1
      3671    says why, with both outputs and what to do (make the job de
            terministic, or drop
      3672    `ephemeral`); the ephemeral job is then `blocked`, as any c
            onflict.
      3673  - Removing the outputs as soon as every job that uses them ha
            s succeeded, without waiting for
      3674 -  GC, is for later: it needs care while `xin watch` may start
           - a new version that wants them.                              
      3674 +  GC: D-151.                                                 
      3675 
      3676  **D-116. The project declares how long its history keeps resu
            lts: `xin.retention`**
      3677  (implemented: `Retention` in `xin-store/src/keep.rs`, `declar
            ed_retention` in
     ...
      4168    encoded could give other bytes for the same IH after an xin
             upgrade, and the fetcher would
      4169    become computation (D-39). Decoding is defined by the forma
            t alone.
      4170 
      4171 +**D-151. A build removes an ephemeral job's outputs once it i
           +s done with them** (implemented:                             
      4172 +`Evaluation::spent_ephemeral` in `xin-graph/src/eval/mod.rs`,
           + `Rounds::remove_spent` in                                   
      4173 +`xin-cli/src/build.rs`; the tests `ephemeral_outputs_stay_whi
           +le_still_wanted`,                                            
      4174 +`ephemeral_outputs_go_after_each_version`; refines D-115). An
           + ephemeral fetch plus a job that                             
      4175 +converts it (gzip → bgzip) kept the download until the next `
           +xin store gc`, and running GC                                
      4176 +after every build would do far more than that (trim old snaps
           +hots' outputs, release Nix                                   
      4177 +roots, clear partials), against "GC only runs on command" (§4
           +.7).                                                         
      4178 +- **When:** a version that is done (not interrupted, not supe
           +rseded), after its snapshot and                              
      4179 +  view are written. `xin build` and each version of `xin watc
           +h`; not the program's builds for                             
      4180 +  reads (D-139), which write no snapshot of their own.       
      4181 +- **What:** the outputs of the version's ephemeral jobs in th
           +e project store, if every job of                             
      4182 +  the version that uses them succeeded. A failed (or skipped)
           + user keeps them: once it is                                 
      4183 +  fixed it needs them again. Outputs in attached stores are l
           +eft to their GC.                                             
      4184 +- **Unless something keeps them:** GC decides, restricted to 
           +these objects                                                
      4185 +  (`GcOptions::only`, as `xin store locations makeitso --remo
           +ve` does): the result links of the                           
      4186 +  project and its clones, every snapshot's roots, `refs`, oth
           +er processes' temp roots. With                               
      4187 +  `only`, GC visits only those objects, not all of `o/`, and 
           +touches no Nix roots or partials.                            
      4188 +- **Skipped, not waited for,** while another process has the 
           +project store (GC's `InUse`) or                              
      4189 +  while the program's builds for reads evaluate in this proce
           +ss (they may be reading them):                               
      4190 +  `xin store gc` collects them later. An error is a warning; 
           +the build still succeeds.                                    
      4191 +- **The next version under `xin watch`:** a status whose outp
           +uts are gone is not carried over                             
      4192 +  (D-53); the job is looked up again, so a job that has to ru
           +n finds what makes them again                                
      4193 +  (D-115, D-146). Before, a lazy job's status was carried wit
           +h its bytes gone, and a job that                             
      4194 +  needed them failed with nothing to make them.              
      4195 +- Said in one line after the summary: `removed the outputs of
           + ephemeral <jobs> (<size>): what                             
      4196 +  uses them is done`.                                        
      4197 +                                                             
      4198  ## 9. Parked topics
      4199  Provenance export (W3C PROV / RO-Crate), cluster execution (S
            LURM), remote execution.
     … +1 line (ctrl+o to expand)

● Bash(cd /project/xin; sed -i '538s/\*\*GC only runs on command, never
      automatically.\*\*/**GC only runs on command, never automatically** (a
      build removes only the o…)
  ⎿    However, in watch mode a snapshot is created for every change, and i
     f all of them kept their outputs alive, GC
       could never delete anything. Only **HEAD, bookmarks, and a recent wi
     … +27 lines (ctrl+o to expand)
  ⎿  Updated docs/design.md +1 -1
      535    (until pruned, D-105).
      536    However, in watch mode a snapshot is created for every chang
           e, and if all of them kept their outputs alive, GC
      537    could never delete anything. Only **HEAD, bookmarks, and a r
           ecent window of history** act as GC
      538 -  roots for outputs. The window is user policy. **GC only runs
          - on command, never automatically.**                           
      538 +  roots for outputs. The window is user policy. **GC only runs
          + on command, never automatically** (a build removes only the o
          +utputs of ephemeral jobs it is done with, D-151).             
      539    The default window is activity-based (D-41, resolving Q-14).
            Older snapshots can still be rebuilt, since their recipes and
      540    realisations are kept.
      541 

● Regenerating the reference pages, then the full check suite:

  Ran 1 shell command (ctrl+o to expand)

● Bash(cd /project/xin/xin && cargo build -p xin-cli 2>&1 | tail -1 && cd .. &&
      python3 docs/gen_reference.py target_claude/debug/xin 2>&1 | tail -3 && jj
      diff --stat…)
  ⎿      Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.47
     s
     wrote /project/xin/docs/content/reference/cli.md and /project/xin/docs
     … +15 lines (ctrl+o to expand)
  ⎿  Updated docs/content/reference/python-api.md +13 -9
      86      url: str | Sequence[str] | None = None,
      87      git: str | None = None,
      88      sha256: str | None = None,
      89 -    unpack: Literal['none', 'tar', 'zip'] | None = None,       
      89 +    unpack: Literal['none', 'tar', 'zip', 'decompress'] | None 
         += None,                                                        
      90      strip: int | None = None,
      91      rev: str | None = None,
      92      submodules: bool | None = None,
     ...
      109    xz, zstd: whatever the host's `tar` reads).
      110  - `"zip"`: a directory, the file unpacked as a zip archive (by
            xin itself: files,
      111    directories, symlinks and the executable bit).
      112 +- `"decompress"`: a file, the download decompressed (by xin it
          +self): gzip (bgzip and                                        
      113 +  concatenated members included), bzip2, xz or zstd, told apar
          +t by the file's first bytes.                                  
      114 +  For `genome.fa.gz` when only `genome.fa` is wanted; no job, 
          +and the `.gz` isn't kept.                                     
      115 +  Recompressing (to bgzip, say) is a job's work.              
      116 
      117  `strip` (only with `"tar"` or `"zip"`) drops that many leading
            path components, as
      118  `tar --strip-components` does: `strip=1` for the usual `tool-1
           .2/` top directory of a
     ...
      126  request headers: `headers={"Referer": "https://example.org/"}`
           . They don't change the pin.
      127  They are in the graph and the job log: no secrets.
      128 
      125 -`ephemeral`: a download too big to keep (a large archive only 
          -unpacked by a job):                                           
      126 -`xin store gc` collects it even for the latest build, unless a
          - result view links it, and it                                 
      127 -is downloaded again (and checked against its pin) only when a 
          -job that uses it has to run.                                  
      129 +`ephemeral`: a download too big to keep (a large archive only 
          +unpacked by a job): the                                       
      130 +build removes it once every job that uses it has succeeded (`x
          +in store gc` collects it                                      
      131 +otherwise), unless a result view links it, and it is downloade
          +d again (and checked against its pin) only when a job that use
          +s it has to run.                                              
      132  Changing it never downloads again; `node.set(ephemeral=True)`
           sets it later.
      133 
      134  `store`: which of the project's stores the download goes to (`
           xin.store`), as for `build`;
     ...
      430    project store, or the one declared with `default=True`);
      431  - `group`: which jobs are alike, for time and memory estimates
            (default: the same template);
      432  - `trace`: record which inputs the job actually uses (`xin job
            accessed`);
      429 -- `ephemeral`: an intermediate too big to keep: `xin store gc`
          - collects its outputs even for                                
      430 -  the latest build, unless a result view links them, and a bui
          -ld makes them again only when                                 
      431 -  a job that uses them has to run.                            
      433 +- `ephemeral`: an intermediate too big to keep: the build remo
          +ves its outputs once every job                                
      434 +  that uses them has succeeded (`xin store gc` collects them o
          +therwise), unless a result                                    
      435 +  view links them, and a build makes them again only when a jo
          +b that uses them has to run.                                  
      436 
     … +12 lines (ctrl+o to expand)

● Bash(cd /project/xin/xin && cargo fmt && cargo clippy --all-targets 2>&1 |
      grep -E "^(warning|error)" -A6 | head -30; cargo nextest run 2>&1 | grep
      -E "FAIL|Summary|…)
  ⎿  warning: very complex type used. Consider factoring parts into `type`
     definitions
        --> xin-sandbox/tests/fetch.rs:359:16
     … +18 lines (ctrl+o to expand)
  ⎿  Updated xin/xin-graph/src/.format.rs.pending-snap +12
       1  {"run_id":"1697f2a3-ac9b-41e0-9b86-9dd7bfad9503","line":3152,"n
          ew":{"module_name":"xin_graph__format__tests","snapshot_name":"
          fetch_unpack_modes","metadata":{"source":"xin-graph/src/format.
          rs","assertion_line":3152,"expression":"errors.join(\"\\n\")"},
          "snapshot":"f.drv.strip: only with \"unpack\": \"tar\" or \"zip
          \"\nf.drv.unpack: unknown unpack mode \"gunzip\" (none, tar, zi
          p, decompress)"},"old":{"module_name":"xin_graph__format__tests
          ","metadata":{},"snapshot":""}}
       2  {"run_id":"9ffaff54-cad0-4b2d-ba25-dab344cf42fa","line":3152,"n
          ew":null,"old":null}
       3 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":2785,"n
         +ew":null,"old":null}                                           
       4 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":3030,"n
         +ew":null,"old":null}                                           
       5 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":3117,"n
         +ew":null,"old":null}                                           
       6 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":3152,"n
         +ew":null,"old":null}                                           
       7 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":2465,"n
         +ew":null,"old":null}                                           
       8 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":2623,"n
         +ew":null,"old":null}                                           
       9 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":2959,"n
         +ew":null,"old":null}                                           
      10 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":3182,"n
         +ew":null,"old":null}                                           
      11 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":3214,"n
         +ew":null,"old":null}                                           
      12 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":2444,"n
         +ew":null,"old":null}                                           
      13 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":3077,"n
         +ew":null,"old":null}                                           
      14 +{"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":2895,"n
         +ew":null,"old":null}                                           
  ⎿  (timeout 10m)

● All 362 tests pass. Clippy has two warnings, both in the decompress commit's
  tests. Fixing them and folding them into that commit:

● Bash(cd /project/xin/xin; python3 - <<'EOF'
      p='xin-sandbox/tests/fetch.rs'; s=open(p).read()…)
  ⎿       Summary [   0.022s] 1 test run: 1 passed, 81 skipped
     Working copy  (@) now at: uqysrtzp c05f7f96 (no description set)
     Parent commit (@-)      : vtqmznzp 7f9ba033 Fetch: unpack "decompress"
      for gzip/bgzip, bzip2, xz and zstd files (D-150)
  ⎿  Updated xin/xin-sandbox/tests/fetch.rs +2 -2
      356          e.finish().unwrap()
      357      };
      358      let zst = |data: &[u8]| zstd::encode_all(data, 3).unwrap()
           ;
      359 -    let cases: [(&str, &dyn Fn(&[u8]) -> Vec<u8>); 4] =       
      360 -        [("gz", &gz), ("bz2", &bz), ("xz", &xz), ("zst", &zst)
          -];                                                            
      359 +    type Encode<'a> = &'a dyn Fn(&[u8]) -> Vec<u8>;           
      360 +    let cases: [(&str, Encode); 4] = [("gz", &gz), ("bz2", &bz
          +), ("xz", &xz), ("zst", &zst)];                               
      361      for (ext, enc) in cases {
      362          // Two members back to back, as bgzip writes them; the
            name says nothing about it.
      363          let file = tmp.path().join(format!("data-{ext}.bin"));
  ⎿  Updated xin/xin-graph/src/format.rs +4 -4
      3132              )
      3133          };
      3134          let unpack = |drv: &str| match &parse(&g(drv)).unwrap
            ().nodes["f"] {
      3135 -            Node::Fetch { spec, .. } => match spec {         
      3136 -                FetchSpec::Url { unpack, .. } => unpack.clone
           -(),                                                          
      3137 -                _ => panic!(),                               
      3138 -            },                                               
      3135 +            Node::Fetch {                                    
      3136 +                spec: FetchSpec::Url { unpack, .. },         
      3137 +                ..                                           
      3138 +            } => unpack.clone(),                             
      3139              _ => panic!(),
      3140          };
      3141          assert_eq!(unpack(""), Unpack::None);
  ⎿  Updated xin/xin-graph/src/.format.rs.pending-snap +1
      12  {"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":2444,"n
          ew":null,"old":null}
      13  {"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":3077,"n
          ew":null,"old":null}
      14  {"run_id":"e17cb370-1ba6-4448-9bc5-9b3937c1e549","line":2895,"n
          ew":null,"old":null}
      15 +{"run_id":"31fb9cbb-f687-4539-9bc6-cb722016bfc1","line":3152,"n
         +ew":null,"old":null}                                           
  Ran 1 shell command (ctrl+o to expand)

● Both changes are in, as two jj commits. The full suite passes (362 tests) and
  clippy shows no warnings.

  1. unpack="decompress" (D-150)
  - xin.fetch(…, url=".../GRCh38.fa.gz", unpack="decompress") stores only the
    decompressed file; the .gz is never kept.
  - It recognises gzip, bzip2, xz and zstd by the file's first bytes, not by the
    URL's ending. Decoding happens inside xin, using compression libraries zip
    already brought in.
  - It reads every gzip member, so bgzip and concatenated .gz files come out
    whole rather than cut off after the first block.
  - A file that isn't compressed, or corrupt data, is an error. strip is refused
    with this mode.
  - Recompressing (e.g. to bgzip) is still done in a job.

  2. Removing ephemeral outputs during the build (D-151)
  - After each finished version (xin build, and each version under xin watch),
    the build removes an ephemeral job's outputs once every job that uses them
    has succeeded. It then prints removed the outputs of ephemeral dl (…): what 
    uses them is done.
  - It uses the existing restricted GC (GcOptions::only), so the usual
    protections apply: result links, every snapshot's roots, refs, and other
    processes' temp roots. With only set, GC now checks just those objects
    instead of listing all of o/.
  - Outputs stay when a job that uses them failed (the fixed job will need
    them), when the result view links them, or when they're in an attached
    store.
  - Removal is skipped, and left to store gc, while another xin process has the
    store or while the program's read-builds are running in this process.

  A pre-existing bug this exposed: under watch, a new version could carry over a
  job's earlier status even though its files were gone. The job that needed
  them then failed with "no job here makes again". It was already possible after
  a store gc during watch; D-151 would have made it happen on every edit. Now
  such a status isn't carried over: the job is looked up again, which finds what
  can make or download its outputs again. The new watch test hit this before
  the fix.

  Tests: a fetch test for each format, with multiple members and the error
  cases, plus a graph-parsing test. The three existing ephemeral tests now
  expect the build itself to remove the outputs. New tests cover the "must stay"
  cases (failed user, view-linked target) and watch across two versions.

  Things to know:
  - Removal runs a GC pass over all snapshots, but only when an ephemeral output
    is actually present. Most builds skip it.
  - The regenerated python-api.md landed in the second commit, so it also
    carries the decompress docstring.
  - The engine's scenario tests can't remove files between versions, so the
    carry fix is covered only by the CLI watch test.

✻ Worked for 10m 54s · done 11:41 AM