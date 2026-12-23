---
title: Debug a failed job
weight: 30
---

# Debug a failed job

A failed job is reported with where it was declared, the end of its stderr, and three
commands to go further:

```text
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
```

Jobs that need its output are *skipped*; everything else is still built. The results that
could be made are in `results-partial/`; `results/` keeps the last complete ones.

The commands name the run by its ih, not by the job id: the job id finds the job as the latest
snapshot has it, and a job built for a read of the graph program (`await xin.read_text(…)`)
whose failure stops the program is in no snapshot. There `xin job log report` would show an
earlier run; `xin job log`, `show` and `enter` take the ih (or any prefix of 4 or more hex
digits) and find this one.

The same goes for a job that built fine for a read but gave what made the program fail: no
snapshot has that run either. Its line names the ih:

```text
--- IFD: building assembly
built     assembly (ih_c40a5fa76788)  0aff19355bd3  0.4s
```

## List what failed

A large graph's `FAILED` blocks scroll out of the terminal. `xin snapshot failed` prints them
again for the latest build, as the build printed them, also while that build is still running
(in `xin watch` too: the version being built):

```text
$ xin snapshot failed
build 05abcfc1 [HEAD]: no result yet (still running, or xin was killed): 1 failed of the 212 node(s) settled so far (3 skipped)
FAILED    report (ih_2fc9a945c41e)
          exit code 1
          time-till-failure: 0.3s
          trace: xinfile.py:41
          stderr: all 1 line(s)
          │ KeyError: 'treated'
          stdout: (empty)
          outputs: .xin/store/failed/2fc9a945/1798031363-c5bd5665/
          script: "xin job show ih_2fc9a945c41e"
          inspect: "xin job enter ih_2fc9a945c41e"
```

An older build: `xin snapshot failed HEAD~1` (or a bookmark, or a snapshot hash). `--json`
prints each failed job's entry as the snapshot records it, for scripts and agents.

## See when each job ran and how long it took

`xin snapshot times` lists a build's jobs, the last one started at the bottom; `--sort took` puts
the slowest there. A cached job's line is about the run that made its result. It works while the
build is still running too, for the jobs done so far. Piped, it is tab-separated with the time in
seconds; `--json` is for scripts.

## Read the log

```console
$ xin job log report            # stdout, then stderr, of the latest run
$ xin job log report --stderr   # only stderr, no header: for piping
$ xin job log report --all      # every run in that list, not only the latest
$ xin job log report --list     # only the list of runs, of every version the job had
$ xin job log report --run 2 --stderr   # stderr of run 2 of that list
```

Each run in the list shows its wall time, CPU time and peak memory; `--run N` also prints
everything the run used (CPU, memory against what was reserved, I/O, processes).
`xin job show report` does the same for the latest run.

`xin job log` also takes a path into the store, through any result view (`results/…`,
`results-<export>/…`, `results@<bookmark>/…`, a file inside an output), or an `oh_…`
hash: it finds the run that made that output. `xin job history` takes such a path too.

## See what the job was given

```console
$ xin job show report           # state, inputs and outputs in the store, args, its run, script
$ xin job show report --script  # the script as it ran, inputs filled in
$ xin job show report --json    # all of it, for jq
```

## Open a shell in its sandbox

```console
$ xin job enter report
```

You get the job's sandbox: the same inputs at the same paths, the same environment, and the
failed attempt's outputs as the working directory, writable. The job's command is in
`/etc/xin/rerun`: run it with `sh /etc/xin/rerun`, change things, try again. Nothing you do
there changes the store.

`xin job enter` works for a job that succeeded too: you get writable copies of its outputs,
removed when you leave.

## Typical causes

- **A file that isn't there.** Inputs are directories: `{sizes}/sizes.tsv`, not `{sizes}`,
  unless the input is a single file (an ingested or referenced file is: `{reads}` is its path).
- **A command not found.** The job has only its base and the tools in `path=[…]`: nothing of
  your own system.
- **No network.** Jobs never have it. Download with `xin.fetch`, or use a
  [network job](../network-jobs/).
- **A pipeline that hides an error.** Scripts run with `set -e -o pipefail`: a failure
  anywhere in a pipeline fails the job.
- **An absolute path in an output.** Outputs mustn't contain the sandbox's absolute paths:
  the job fails and its execution record lists where they were. Write relative paths (the
  inputs' paths already are).
- **Killed.** `killed: memory limit 4G` means the job needs more `memory=`.

## Old failures

Each failed attempt keeps its outputs under `.xin/store/failed/`:

```console
$ xin failed list
$ xin failed gc               # how many would go
$ xin failed gc --yes         # delete them all
```

`xin store gc --failed --yes` does the same.
