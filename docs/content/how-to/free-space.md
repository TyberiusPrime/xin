---
title: Free disk space
weight: 52
---

# Free disk space

xin never deletes anything on its own. To see what can go:

```console
$ xin store gc -n
snapshots: 10 in the history, keeping the outputs of 10
objects:   24 live, 0 would be deleted (0 B)
failed:    1 attempt(s) would be removed
```

and to delete it, `xin store gc`.

## What's kept

Snapshots and recipes are kept until you prune them (below): they're small, and they let you
rebuild anything. Results are kept for some snapshots only:

- HEAD and every bookmark;
- today's builds, and the last earlier day with changes;
- the first and the median build of each earlier day with changes, for 30 such days
  (`--days 60` keeps more);
- whatever a view in the project root (`results/`, `results-*/`, `results@*/`) links to.

A project that's built on a schedule, or a test project, may want other rules. The program
declares them, and `xin store gc` and `xin store prune` follow them:

```python
xin.retention(days=None, last=10)        # the last ten builds, and HEAD and bookmarks
xin.retention(last_per_target=3)         # the window, and the last three of each `xin build <targets>`
xin.retention(prune_pins=False)          # prune leaves xin.lock alone
```

A snapshot is kept if any rule keeps it. `--days` on the command line overrides `days`.

HEAD and bookmarks keep everything they were built from. Other kept snapshots keep only their
results, the outputs their `results*/` view linked, and what those refer to: their
intermediates are rebuilt if you go back to them. The latest build of each set of targets
counts as HEAD here, so switching between `xin build qc` and `xin build report` rebuilds
nothing.

An intermediate too big to keep even for the latest build (an unpacked archive, an unsorted
BAM): mark its job `ephemeral=True`. `xin store gc` then collects its outputs whenever no
result view links them. A build doesn't make them again just because they're gone, only when
a job that uses them has to run.

`xin store gc -v` lists the snapshots it keeps, each with `(build closure)` or `(targets)`.
Results you want to keep with everything that made them: bookmark their snapshot.

Ingested data that nothing uses any more is deleted when its source is still there and unchanged
(xin checks the files' size, times and inode against what it saw when ingesting, without reading
them): ingesting again gives it back. If the source has changed or is gone, it stays, because
it may be the only copy. `--remove-ingested` deletes it too.

## Prune old snapshots

The history itself only grows: every build is a snapshot, `xin watch` makes one per change, and
each keeps its jobs' records and logs. `xin store prune` forgets the snapshots whose results
`xin store gc` no longer keeps, and what only they needed:

```console
$ xin store prune -n
snapshots: 412 in the history, 371 would be pruned (2026-09-02 08:12:40 to 2026-12-10 17:55:03 UTC), 41 kept
records:   1630 execution record(s) (12 of failed runs that later succeeded) and 1540 recipe(s) would be removed
logs:      2911 would be removed (1.3 GiB)
pins:      64 in xin.lock, 9 would be removed (used only by pruned snapshots)
$ xin store prune                 # asks first; -y doesn't
$ xin store gc                    # then frees what only they needed
```

`--before 2026-11-30` prunes every snapshot made before that day instead. HEAD, bookmarks and
snapshots a `results@…/` view is named after always stay. Records and logs of jobs whose
results are still in the store stay too, and so do those of jobs in a kept snapshot, except
failed runs of a job that later succeeded.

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
$ xin store forget 'align/*'      # these jobs' outputs: the next build runs them again
$ xin store forget report -n      # only say what would go
```

## Failed attempts

```console
$ xin failed gc                   # all; --keep 1 keeps the newest per job
```

## Remove a whole store

```console
$ xin store rm .xin/store
```

Objects in a store are read-only, so `rm -rf` fails on them; `xin store rm` doesn't (or
`chmod -R u+w` first).
