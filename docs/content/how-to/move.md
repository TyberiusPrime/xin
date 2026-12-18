---
title: Move a project or a store
weight: 54
---

# Move a project or a store

Stores are relocatable: a project and its store can be moved with `mv`. A few things hold
absolute paths (links into other stores, Nix's garbage collection roots), and one command
repairs them. [What isn't updated](#what-isnt-updated) lists what it leaves to you.

## A project

```console
$ mv ~/old/place ~/new/place
$ cd ~/new/place
$ xin store attach
```

## A shared store

Move it, change its path in the program (its `id` stays the same), then attach in each
project that uses it:

```python
lab = xin.store("lab", "/data2/xin/lab", id="5050abe3-…")
```

```console
$ xin eval && xin store attach
```

A store that isn't where the graph says, or has another id, is an error: xin never searches
for it.

## The project store on a bigger disk

`.xin/store` can be a symlink. Move the store and link it:

```console
$ mv .xin/store /scratch/me/myproject-store
$ ln -s /scratch/me/myproject-store .xin/store
$ xin store attach
```

## What isn't updated

`xin store attach` repairs xin's own links to stores and Nix. It doesn't change your program or
links you made yourself, and some links are only rewritten by the next build.

**Paths in the program.** `xin.ingest` and `xin.reference` paths are kept as written:
relative to the project root, or absolute. After a move:

- A relative path inside the project (`data/a.tsv`) moves with it. Nothing to do.
- A relative path that leaves the project (`../shared-data/a.tsv`) now points next to the
  project's *new* place. Move that data along, or change the path. Until then, the node fails
  with `… does not exist`, and so does everything that uses it.
- An absolute path (`/data/hg38.fa`) still points where it did. That's fine when only the
  project moved, and wrong when the data moved too.

Changing an ingest's path rebuilds nothing as long as the content is the same: an ingest is
identified by its content. A reference is pinned under its path as written, so a new path is
pinned again: xin hashes all of the data once more (slow for big data), and with the same
content nothing downstream rebuilds. The old pin stays in `xin.lock`, unused.

**Links you made.** A symlink you put into the project, such as `.xin/store` pointing at
another disk or code linked in for `xin.use`, is left alone. Give such links absolute targets,
or fix them after the move: a relative target that leaves the project breaks when the project
moves.

**Result views whose store is elsewhere.** The links in `xin-results*/` are relative. Those
into the project store under `.xin/store` move with the project. But when `.xin/store` is a
symlink to another disk, or the results come from a shared store, the links lead out of the
project and break when it moves. `xin store attach` doesn't rewrite them. The next `xin build`
of an export rewrites that export's view, so build each export you look at
(`xin build`, `xin build <export>`).

## A store of an older format

A newer xin may need to convert a store once:

```console
$ xin store upgrade .xin/store
```

Run it while nothing else uses the store. An interrupted upgrade goes on when run again.
