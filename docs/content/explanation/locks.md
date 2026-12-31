---
title: Pins and the lock file
weight: 30
---

# Pins and the lock file

Some inputs can't be known before they're used: the file behind a URL, the commit a branch
points to, the store path a Nix expression gives, the content of a directory you reference, the
answer of a netbuild. You could write their hashes into your program, but nobody wants to do that for
the first version of a pipeline.

## Trust on first use

So xin lets you leave the hash out. The first time it resolves such an input, it records what
it got: a *pin*, in `xin.lock`. From then on, every resolution must give the same thing. If the
server's file changed, the fetch fails. You're never silently given other data: you decide,
with `xin lock update`, to accept the new content.

Downstream jobs don't notice any of this: they see the input's output hash, which is the same
whether its pin came from the program or from the lock.

## Why not write pins into the program?

Because xin can't safely rewrite your Python. A lock file is the only form that can be
written automatically. Its known problems are each dealt with:

- *Renaming a job loses its pin*: entries are keyed by what was asked for (the URL, the
  expression), not by job id. Renames don't touch the lock, and two jobs asking for the same
  thing share a pin.
- *Changing the URL keeps the stale hash*: the URL is part of the key, so a changed URL is a
  new entry, fetched and pinned anew. If the content is the same, nothing downstream changes.
- *It hides what's going on*: every entry says which jobs used it, and every snapshot records
  the lock before and after the build.

A project [nested](../../how-to/combine-projects/) in yours keeps its own lock, also for the pins your
build makes for it. Only what you change in it is pinned in yours: that project alone never has such a job.

To make a pin explicit, copy it into the program (`sha256=`, `rev=`, `oh=`): the lock entry
is then not needed.

## Why builds never clean up the lock

An entry the current graph doesn't use may still matter: a branch of the program that isn't
built right now, a netbuild whose key is known only once its inputs are built. A pin dropped by
mistake would be re-pinned silently to whatever the source serves then, which is exactly what
a pin is there to prevent.

The history knows more than the graph: every snapshot records which pins its jobs used. So
`xin store gc --prune`, when it forgets old snapshots, also removes the pins that only they used,
and lists them; like the rest of a prune, only with `--yes`. What you tried and dropped goes; what any kept build used stays.

What leaves the project is different: a [pruned clone](../../how-to/publish/) keeps only the
pins its jobs used.
