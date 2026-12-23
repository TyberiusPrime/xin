---
title: Free disk space
weight: 52
---

# Free disk space

xin never deletes anything on its own. `xin store gc` deletes what no snapshot in the history
reaches: the outputs of builds you made and went past without a snapshot (or whose snapshots
are pruned), outputs of `ephemeral` jobs, Nix roots nothing uses any more. You lose nothing
a snapshot has, so it doesn't ask:

```console
$ xin store gc -n                 # only say what would go
snapshots: 10 in the history, all keeping their outputs
objects:   24 live, 3 would be deleted (1.2 MiB)
$ xin store gc
```

To free more, it does more, step by step:

| Command | Deletes | You lose |
|---|---|---|
| `xin store gc` | what no snapshot reaches | nothing a snapshot has |
| `xin store gc --trim` | the outputs of snapshots outside the retention window | old builds' outputs, which can be built again |
| `xin store gc --prune` | those snapshots themselves | history |
| `xin store gc --failed` | failed runs (as `xin failed gc`) | the output of failed runs |
| `xin store forget <jobs>` | those jobs' outputs | those results, until built again |
| `xin store sweep` | earlier collections' trash, anyone's | nothing |
| `xin store rm` | the whole store | everything |

`--trim`, `--prune` and `--failed` can be combined; plain gc runs with them anyway. They (and
`xin failed gc` and `xin store rm`) only say what they would do, until you add `--yes`:

```console
$ xin store gc --trim
retention: today, the last day with changes and 30 earlier ones
snapshots: 412 in the history, 41 inside the retention window keeping their outputs
objects:   1830 live, 2207 would be deleted (38.0 GiB)

dry run: nothing was deleted; add --yes to do it
$ xin store gc --trim --yes
```

## The retention window

`--trim` and `--prune` share it. Inside are:

- HEAD and every bookmark;
- snapshots a `results@…/` view in the project is named after;
- today's builds, and the last earlier day with changes;
- the first and the median build of each earlier day with changes, for 30 such days
  (`--days 60` keeps more).

Or with `--before 2026-11-30`: every snapshot made since that day (and HEAD, bookmarks and
views). A snapshot inside the window keeps everything it was built from; one outside keeps
only its recipe, graph and lock, enough to build it again. Whatever a view in the project root
(`results/`, `results-*/`, `results@*/`) links to stays in any case.

A project that's built on a schedule, or a test project, may want other rules. The program
declares them, and `--trim` and `--prune` follow them:

```python
xin.project.retention(days=None, last=10)        # the last ten builds, and HEAD and bookmarks
xin.project.retention(last_per_target=3)         # the window, and the last three of each `xin build <targets>`
xin.project.retention(prune_pins=False)          # --prune leaves xin.lock alone
```

A snapshot is inside if any rule keeps it. `--days` on the command line overrides `days`.
`-v` lists the snapshots inside, each with why.

An intermediate too big to keep even for the latest build (an unpacked archive, an unsorted
BAM): mark its job `ephemeral=True`. The build removes its outputs as soon as every job
that uses them has succeeded (`removed the outputs of ephemeral …`), and `xin store gc`
collects any that are left. Either way, outputs a result view links stay. A build doesn't
make them again just because they're gone, only when a job that uses them has to run.

They stay while a job that uses them failed, so the fixed job doesn't have to wait for them
again, and while another xin process has the project store open (then `xin store gc` collects
them).

The same goes for a download too big to keep, such as an archive a job only unpacks:
`xin.fetch(…, ephemeral=True)`. Once removed, it is downloaded again (and checked against its
pin) only when a job that uses it has to run; a netbuild's output likewise
(`xin.netbuild(…, ephemeral=True)`). Any of them can be marked later, too:
`node.set(ephemeral=True)`, or `xin.tree["downloads/*"].set(ephemeral=True)`.

## Ingested data

Ingested data that nothing uses any more is deleted when its source is still there and unchanged
(xin checks the files' size, times and inode against what it saw when ingesting, without reading
them): ingesting again gives it back. If the source has changed or is gone, it stays, because
it may be the only copy. Only `--prune` deletes it.

## Prune old snapshots

The history itself only grows: every build is a snapshot, `xin watch` makes one per change, and
each keeps its jobs' records and logs. `xin store gc --prune` forgets the snapshots outside the
retention window, and what only they needed, then collects their outputs:

```console
$ xin store gc --prune
retention: today, the last day with changes and 30 earlier ones
pruned:    371 of 412 snapshot(s) would be forgotten (2026-09-02 08:12:40 to 2026-12-10 17:55:03 UTC)
records:   1630 execution record(s) (12 of failed runs that later succeeded) and 1540 recipe(s) would be removed
logs:      2911 would be removed (1.3 GiB)
pins:      64 in xin.lock, 9 would be removed (used only by pruned snapshots)
snapshots: 412 in the history, 41 inside the retention window keeping their outputs
objects:   1830 live, 2207 would be deleted (38.0 GiB)

dry run: nothing was deleted; add --yes to do it
$ xin store gc --prune --yes
```

Records and logs of jobs whose results are still in the store stay, and so do those of jobs in
a kept snapshot, except failed runs of a job that later succeeded. Ingested data whose source
changed or is gone goes too (see above).

The project's `xin.lock` loses the pins that only pruned snapshots used (`-v` lists them):
the URLs, branches and netbuilds you tried and dropped. A pin a kept snapshot used, or one made
since the oldest kept snapshot, stays. The change shows in the lock's diff; a removed pin that
is needed again is pinned anew on the next build, which says so. `--keep-pins` leaves
`xin.lock` as it is.

Pruning can't be undone: `xin snapshot diff`, `xin job history` and `xin job log` no longer see
those builds, and `HEAD~n` counts only what's left. Where snapshots were pruned, the history
says so:

```text
┄┄ 37 snapshots pruned on 2026-12-13, made 2026-11-02 09:14:02 to 2026-11-02 18:40:11 UTC ┄┄
```

## Remove particular results

```console
$ xin store forget 'align/*'      # these jobs' outputs: back when a build needs them
$ xin store forget report -n      # only say what would go
```

## Failed attempts

A failed job's run directory is kept for `xin job enter`, until you delete it:

```console
$ xin failed gc                   # how many would go
$ xin failed gc --yes             # all of them; the same as `xin store gc --failed --yes`
```

## Remove a whole store

```console
$ xin store rm .xin/store         # says what it would remove
$ xin store rm .xin/store --yes
```

Objects in a store are read-only, so `rm -rf` fails on them; `xin store rm` doesn't (or
`chmod -R u+w` first).
