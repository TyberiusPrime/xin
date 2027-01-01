---
title: Project files and names
weight: 50
---

# Project files and names

## Files of a project

The *project root* is the directory of `xinfile.py` (or of the graph file given with `-f`).

| Path | What | Commit it? |
|---|---|---|
| `xinfile.py` | the graph program | yes |
| modules loaded with `xin.use` | its libraries | yes |
| `xin.lock` | the pins of everything resolved on first use | **yes** |
| `pyproject.toml` | editor and checker settings, from `xin init`, and the environments of `xin.project.editor` | yes |
| `xin.json` | the graph, written by every build of a program | no |
| `.xin/store/` | the project store | no |
| `.xin/py/` | the `xin` stubs for editors | no |
| `.xin/editor.json` | the roots whose `pyproject.toml` entries `xin.project.editor` wrote | no |
| `.xin/views/xin-ifd/` | what the program read (`await xin.read…`) | no |
| `.xin/views/xin-editor/` | the environments of `xin.project.editor` | no |
| `.xin/watch/<job>/<output>/` | what a job's own watcher wrote (`watch=`, the key `e` in `xin watch`); no result. `/` in the job's id is `-` | no |
| `results/` | the `default` export's results, by name (the job id, unless you gave another): links into the store | no |
| `results-<export>/` | another export's results | no |
| `results-adhoc/` | what `xin build <job ids or patterns>` built | no |
| `results-partial/` | a build that didn't complete: what it could make | no |
| `results-live/` | the results as a build makes them | no |
| `results@<bookmark>/` | a bookmarked snapshot's results | no |

`xin init` writes the `.gitignore` entries.

## The lock file

`xin.lock` is JSON, one entry per pin, sorted by key:

```json
{
  "entries": [
    {
      "first_pinned": 1797101941,
      "key": "lock_d01220f2…",
      "kind": "nix",
      "pin": {"locked": "github:NixOS/nixpkgs/6aee2ee…?narHash=…", "paths": ["/nix/store/…-base"], "source_nar_hash": "sha256-…"},
      "spec": {"expr": "pkgs: …", "flake": "github:NixOS/nixpkgs/6aee2ee…", "kind": "nix", "system": "x86_64-linux"},
      "used_by": ["tools/base"]
    }
  ],
  "v": 1
}
```

- `key` is a hash of `spec`, *not* of the job id: renaming a job keeps its pin, and two jobs
  with the same spec share one. A changed URL or expression is a new key.
- `kind` and `pin`: `fetch` (`sha256`, or `commit` for git), `nix` (the flake's locked
  reference and the store paths), `reference` (the data's hash, `oh`), `netbuild` (the
  output's hash, `oh`; keyed by its recipe), `impure` (the same, of its run or of what `xin lock adopt` took).
- `used_by` lists the job ids that used the pin. It's a note for people, not part of the key.

`xin lock list` shows the pins; `xin lock update <jobs>` or `--all` forgets them. Builds never
remove entries; `xin store gc --prune` removes those that only the snapshots it prunes used.

Several processes may write `xin.lock` at once (`xin watch`, the `xin build`s for a
program's reads under `xin eval`, `xin lock update`): each writes only the pins it made or removed over the file as
it is then, so none undoes another's. A running `xin watch` takes `xin lock update` as a
change: the jobs whose pins it removed run again and pin anew. `xin lock adopt` is one too: the job has
its result, and what waited for it is built.

## Job ids

`/`-separated segments of `[A-Za-z0-9._+-]`: `align/sample_07`. A job id is unique within a
graph, and names the same job across versions of the program: history, diffs and the result
layout go by it.

- An id given inside `xin.under("qc/a")` is below it: `count` is `qc/a/count`. So are the default
  ids below. No id starts with `/`.
- `xin.ingest("data/a.tsv")` and `xin.reference(…)` with one argument use the path as the id.
- `nixpkgs.pkg("samtools")` is `nixpkgs/samtools`.
- The same recipe under several ids is built once, and has one line in the output (`(3 ids)`).
- An output is `<job id>:<output>`, as in `xin job log plot:png`.

## Patterns

Job ids are matched as gitignore matches paths, against the whole id:

| | matches |
|---|---|
| `*` | any characters within one segment |
| `?` | one character, not `/` |
| `**` | as a whole segment: zero or more segments |

`align/*` matches `align/s1`, not `align/s1/bam`. `qc/**` matches everything below `qc`.
`**/report` matches every `report`. On the command line, quote them: `xin build 'align/*'`.

## Naming a snapshot

| | |
|---|---|
| `HEAD` | the latest build |
| `HEAD~n` | n builds before it |
| a bookmark | `xin snapshot bookmark <name>` |
| a hash prefix | `78c0831b` |

## Hashes

| Prefix | Names |
|---|---|
| `oh_` | an output (an object): its content |
| `ih_` | what a job computes: its recipe, with every input given by its output hash |
| `snap_` | a snapshot |
| `log_` | a log |
| `lock_` | a lock entry |

xin shows the first 12 hex digits; any unique prefix works where a hash is taken.

## Job states

How a job ended, in a build's output, in snapshots and in `xin job history`:

| State | |
|---|---|
| `built` | ran, and its outputs are new or the same as before; `(its outputs weren't here …)`: its result was known, but a job needed its outputs, which no store or server had, so it ran again |
| `cached` | its result was already known (here, in another store or on a server), and its outputs are here; in a build's output also a fetch whose content was known (snapshots say `fetched`) |
| `known` | its result was already known, but its outputs aren't here: nothing that ran needed them (they are on a server, in another store, or were collected). A success: what uses it can be decided without them, and they come when a job that runs needs them |
| `ingested` | data copied into the store |
| `referenced` | data used where it is, its content checked against its pin |
| `written` | a literal's files |
| `fetched` | downloaded (in snapshots: or already there with its pin) |
| `resolved` | a Nix node's store path(s) |
| `placed` | copied into the store the graph wants it in (`xin store locations makeitso`) |
| `failed` | the job failed |
| `skipped` | something it needs didn't succeed |
| `held` | `xin watch` ran the job's own watcher in its place (`watch=`), or that of a job it needs, or it needs an impure job that is `waiting`: not built, and not wrong |
| `waiting` | an [impure job](../../how-to/impure-jobs/) without a result: `xin run` runs it, `xin lock adopt` takes a result made elsewhere. Not wrong |
| `blocked` | its result has conflicting outputs from different runs: jobs that use it wait |
| `differs` | a check downloaded again or reran a netbuild, and got something other than the pin |
| `superseded` | `xin watch` took a newer version of the graph before it finished |
| `interrupted` | the build was stopped (Ctrl-C, or `x`) before it finished |

## Exit codes

| Code | `xin build`, `xin run` | `xin build -n`, `xin run -n` | `xin check` |
|---|---|---|---|
| 0 | all built | nothing to do | all reproduced |
| 1 | something failed or is blocked, or an error | something would fail or is blocked, or an error | something differs or failed, or an error |
| 2 | a bad command line | something would be done, or a bad command line | a bad command line |
| 3 | only results of [impure jobs](../../how-to/impure-jobs/) are missing | the same, and nothing else to do | |
| 130 | interrupted, or stopped with `x` | | interrupted, or stopped with `x` |

A stopped build or check ends with 130 whatever else happened. Of the others the lowest that applies
is used: a failure hides that something waits. Other commands end with 0 or 1, or 2 for a bad command
line, unless their page says otherwise.

## Environment variables

| Variable | |
|---|---|
| `NO_COLOR` | no colour in the output, as `--color never` |
| `COMPLETE` | `bash`, `zsh` or `fish`: print the shell completion script |
| `XIN_SSH` | the command used instead of `ssh` by `xin push` and `xin build --on` |
| `XIN_WORKERS_FILE` | the file that names the [workers](../../how-to/workers/), instead of `~/.config/xin/workers.toml` |
| `XIN_LINK_PREFIX` | `<from>=<to>[:…]`: rewrites paths in the terminal's clickable links, for a terminal that sees the files elsewhere (over sshfs, say) |
