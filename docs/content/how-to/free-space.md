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

Snapshots and recipes are kept forever: they're small, and they let you rebuild anything.
Results are kept for some snapshots only:

- HEAD and every bookmark;
- today's builds, and the last earlier day with changes;
- the first and the median build of each earlier day with changes, for 30 such days
  (`--days 60` keeps more);
- whatever a directory `xin-results*` in the project links to.

`xin store gc -v` lists the snapshots it keeps. Results you want to keep: bookmark their snapshot.

Ingested data that nothing uses any more stays, because its source may have changed since and
it may be the only copy. `--remove-ingested` deletes it too.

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
