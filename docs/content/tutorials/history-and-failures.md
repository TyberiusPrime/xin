---
title: "2. History and failures"
weight: 20
---

# History and failures

This tutorial goes on with the project from [the first one](../first-pipeline/). You'll
look at the builds you made, compare them, and then break a job to see how xin helps you
find out why.

## Every build is a snapshot

```console
$ xin snapshot list
BUILD STARTED (UTC)  SNAPSHOT  REFS  TARGETS  INPUTS  BUILT  CACHED  FAILED  …
2026-12-12 18:59:01  ec4fceda        default  2       3      0       0
2026-12-12 18:59:01  06f01bfa        default  0       0      3       0
2026-12-12 18:59:06  99d430f3        default  1       2      1       0
2026-12-12 18:59:07  f62b87d8  HEAD  default  1       3      0       0
```

(The table is a bit wider; the columns left out here count other states.) One line per
build, the newest last. A snapshot records which jobs the build had, what state each ended
in and what its outputs were, along with your program and the lock file as they were then.

`HEAD` is the latest. `HEAD~1` is the one before, `HEAD~2` the one before that, and you can
also use the first digits of a snapshot's hash.

## Compare two builds

```console
$ xin snapshot diff HEAD~1
--- 99d430f3 built 2026-12-12 18:59:06 UTC  HEAD~1
+++ f62b87d8 built 2026-12-12 18:59:07 UTC  HEAD
~ data/samples.tsv         outputs out=oh_0b13b1010a61 → out=oh_8a4b51ab9065
~ means                    outputs out=oh_e9c52915563a → out=oh_e29be97667bb
~ report                   outputs out=oh_f39f8b06a2a0 → out=oh_e3bb0fa8acea
~ sizes                    recipe changed, same outputs (early cutoff)
(1 job(s) unchanged)
```

With one snapshot named, `diff` compares it with `HEAD`. Jobs are matched by job id. `sizes`
had a new input but gave the same output: that's the *early cutoff* you saw in the last
tutorial.

Compare the two builds before it, where only `7.4` became `7.43`:

```console
$ xin snapshot diff HEAD~2 HEAD~1
--- 06f01bfa built 2026-12-12 18:59:01 UTC  HEAD~2
+++ 99d430f3 built 2026-12-12 18:59:06 UTC  HEAD~1
~ data/samples.tsv         outputs out=oh_38ec9cba9b39 → out=oh_0b13b1010a61
~ means                    recipe changed, same outputs (early cutoff)
~ sizes                    recipe changed, same outputs (early cutoff)
(2 job(s) unchanged)
```

## One job over time

```console
$ xin job history means
BUILD STARTED (UTC)  SNAPSHOT  REFS  STATE   TOOK  CHANGED  IH               OUTPUTS
2026-12-12 18:59:01  ec4fceda        built   0.0s           ih_55d33e20658e  out=oh_e9c52915563a
2026-12-12 18:59:01  06f01bfa        cached  0.0s           ih_55d33e20658e  out=oh_e9c52915563a
2026-12-12 18:59:06  99d430f3        built   0.0s           ih_004f9a316d96  out=oh_e9c52915563a
2026-12-12 18:59:07  f62b87d8  HEAD  built   0.0s  *        ih_f200b08963e5  out=oh_e29be97667bb
```

TOOK is how long the job ran; for a cached one, the run that made its result.

Two hashes are at work here. The *IH* (input hash) names what the job computes: its script,
its tools and the content of its inputs. The *OH* (output hash) names what came out. The IH
changed with each change of the data; the output changed only once, and `*` marks it.

`xin job diff` says what changed between two of these builds, in the job's definition, its inputs
and its output files. Name them as for `xin snapshot diff`; with one, it is compared with the
latest:

```console
$ xin job diff means HEAD~1 HEAD
```

## Name a snapshot

Before you change anything else, give the current state a name:

```console
$ xin snapshot bookmark first-results
first-results → f62b87d8
…/weights/results@first-results/: 1 entry of snapshot f62b87d8
protected: `xin store gc` keeps what it links to (a view in the project root)
```

A bookmark can be used wherever a snapshot can (`xin snapshot show first-results`). xin
also linked that snapshot's results into `results@first-results/`, and the garbage
collector keeps them as long as the bookmark is there.

Any older build's results can be laid out the same way, into a directory you name:

```console
$ xin snapshot link HEAD~3 old
old/: 1 entry of snapshot ec4fceda
$ cat old/report/report.md
…
control	4.0
treated	7.1
```

## Break a job

In `xinfile.py`, make a typo in `report`'s script: `sizes.tsv` becomes `size.tsv`.

```python
        cat {sizes}/size.tsv >> report.md
```

```console
$ xin build
ingested  data/samples.tsv  8a4b51ab9065 (unchanged)
nix       tools/base  /nix/store/658yx7hcmhshn6ip6c9cgfxfj9fiy3zq-base (Pinned)
cached    means  e29be97667bb
cached    sizes  088e2facb9ee
FAILED    report (ih_2fc9a945c41e)
          exit code 1
          time-till-failure: 0.1s
          trace: xinfile.py:30
          stderr: all 1 line(s)
          │ cat: ../../08/088e2facb9ee…/size.tsv: No such file or directory
          stdout: (empty)
          outputs: .xin/store/failed/2fc9a945/1797101951-8d553695/
          script: "xin job show ih_2fc9a945c41e"
          inspect: "xin job enter ih_2fc9a945c41e"
--- graph done: ✘ 5 nodes (1 failed) in 0.4s; snapshot e45bccee
    results-partial/: 0 of 1 entries; left out:
      report: failed
```

The failure names the line of your program that declared the job and shows the end of
what the script printed to stderr. Your inputs are seen through relative paths
(`../../08/088e…`): that's how a job sees the store.

`results/` still shows the last complete results. What this build could make went into
`results-partial/`, which is empty here.

The failure suggests three commands. The log:

```console
$ xin job log report
run  2026-12-12 18:59:11 UTC      0.0s  cpu     0.0s  peak  412.0 KiB  exit (1)  job report  ih_2fc9a94538ab  x/2f/…
── stdout of the latest run (empty) ──
── stderr of the latest run ──
cat: ../../08/088e2facb9ee…/size.tsv: No such file or directory
```

What the job is: its inputs (by job, and where they are in the store), what its run used,
what the failed run left, and its script as it ran, with `{sizes}` turned into `$in_sizes`:

```console
$ xin job show report
job      report
state    failed: exit code 1  (snapshot e45bccee)
ih       ih_2fc9a94538ab…
recipe   .xin/store/d/2f/2fc9a94538ab….json
base     base  /nix/store/658yx7hcmhshn6ip6c9cgfxfj9fiy3zq-base
inputs   means  means  .xin/store/o/e2/e29be97667bb…
         sizes  sizes  .xin/store/o/08/088e2facb9ee…
outputs  out  -
…
failed   .xin/store/failed/2fc9a945/…/
script   /bin/sh -e -o pipefail -c
  echo '# Group sizes' > report.md
  cat $in_sizes/size.tsv >> report.md
  echo '# Mean weight' >> report.md
  cat $in_means/means.tsv >> report.md
```

And a shell inside the job's sandbox, with everything as the job had it:

```console
$ xin job enter report
```

You're in the failed job's output directory. `ls $in_sizes` shows that the file is called
`sizes.tsv`. The job's command is in `/etc/xin/rerun`: `sh /etc/xin/rerun` runs it again,
so you can try a fix right there. Leave the shell with `exit`.

## Fix it

Correct the typo and build:

```console
$ xin build
…
cached    means  e29be97667bb
cached    sizes  088e2facb9ee
cached    report  e3bb0fa8acea
--- graph done: ✔ 5 nodes in 0.4s; snapshot 78c0831b
    results/: 1 entry
```

`report` is *cached*: its script is the same as before the typo again, and so are its inputs,
so xin still has its result. Nothing had to run.

## What you've learned

- Every build is a snapshot: `xin snapshot list`, `diff`, `show`, `bookmark`, `link`.
- `xin job history <job>` follows one job through them.
- A failed job tells you where it was declared and what it printed; `xin job log`,
  `xin job show` and `xin job enter` tell you the rest.
- Going back to an earlier version of a job costs nothing when xin still has its result.

In the [next tutorial](../data-driven/) the jobs come from the data itself.
