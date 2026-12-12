---
title: Stores
weight: 50
---

# Stores

A store holds results (objects), the table from what a job computes to what it produced,
recipes, execution records, logs and snapshots. Objects are read-only once in: a result never
changes under you.

## One per project, and more

Nix has one store per machine. xin gives each project its own, `.xin/store`, so a project is
self-contained: you can move it, archive it, or delete it without touching anything else.

But some results are big and needed by many projects: a genome, its index, a reference
download. Those can go into a *shared store*: on the same machine, for a group of people, with
no daemon. A project declares the stores it uses, in order, and looks there for what it doesn't
have. On a hit, nothing is copied: the project store gets a link.

And across machines there are *servers* (`xin serve`): a project trusts a server's signing key
and counts its results as built. It downloads an object only when it really needs the bytes:
when a job that has to run reads it, or when you want to see it. If the results downstream are
known too, the intermediate data is never downloaded.

Together they act like one store. A project asks its own store, then each shared store, then
each server.

## Where results go

By default, a build's outputs go into the project store. A job (or a subtree, or the whole
project) can name another: the index goes to the shared store, so the next project finds it
there. Where a result goes is not part of what it is: moving a job between stores never
rebuilds it.

## References

An ingested file is copied into the store. A *referenced* one stays where it is: the store
records its hash and location, and mounts it into jobs where they expect it. For data too big
to copy, at the cost that someone can change it behind xin's back. The pin in the lock catches
that; it can't undo it.

## Relocation

A store refers to itself only through relative paths. Links to other stores and Nix's
garbage collection roots are the exceptions, and `xin store attach` repairs those after a move.
Network file shares aren't supported: a store lives on a local disk, and other machines reach
it through a server.

## Not every object is needed

If xin knows a job's result and the results of the jobs that use it, the job's own output is
never needed: nobody has to read it. So results (the small table entries) and objects (the
data) are kept, copied and collected independently. A project can be complete in terms of
"what is known" while most of its intermediate data lives elsewhere, or nowhere.
