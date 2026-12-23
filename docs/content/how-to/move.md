---
title: Move a project or a store
weight: 54
---

# Move a project or a store

Stores are relocatable. `xin store mv` moves a store and repairs what leads to it; a project
moves with plain `mv` and one command after. A few things hold absolute paths (links into other
stores, Nix's garbage collection roots); [What isn't updated](#what-isnt-updated) lists what is
left to you.

## A project

```console
$ mv ~/old/place ~/new/place
$ cd ~/new/place
$ xin store attach
```

This is a rename as long as the project stays on its filesystem. To move it to another one,
move its store separately, as below, or copy the project with `cp -a` and remove the original
yourself.

## The project store on a bigger disk

```console
$ xin store mv /scratch/me/myproject-store
moved store 9c9d6c11-… from /home/me/project/.xin/store to /scratch/me/myproject-store (another filesystem: copied 1834 file(s), 212.4 GiB, then removed the original)
.xin/store is a link to it now
```

Without a store path, `xin store mv` moves the project's store, leaves `.xin/store` as a link to
its new place, and repairs the project and its clones as `xin store attach` would. Moving it
again, or back onto the link (`xin store mv .xin/store`), works the same way.

## A shared store

```console
$ xin store mv /data/xin/lab /data2/xin/lab
moved store 5050abe3-… from /data/xin/lab to /data2/xin/lab
/home/me/project: pointed 12 link(s) into the store and 3 result link(s) at its new place
still to do:
  /home/me/project: change the path of this store in its xin.project.store(…) to /data2/xin/lab
  /home/ann/rnaseq (uid 1002 on node7): change the path of this store in its xin.project.store(…) to /data2/xin/lab, then run `xin store attach` there
```

The store knows the projects that use it. Yours on this machine are repaired; in each, change
the store's path in the program (its `id` stays the same):

```python
lab = xin.project.store("lab", "/data2/xin/lab", id="5050abe3-…")
```

Other users' projects, and projects on other machines, are listed with what to run there. A
store that isn't where the program says, or has another id, is an error: xin never searches
for it.

## How a store moves

- **Nothing may use it meanwhile.** `xin store mv` refuses while another process uses the store,
  and xin processes that start during the move wait for it.
- **The new path must not exist yet.** On the same filesystem the store is renamed.
- **To another filesystem it is copied.** The copy keeps the files' read-only modes and times,
  and the hard links that let outputs share big files with their inputs. It is checked against
  the original, and only then is the original removed. Ctrl-C, or an error such as a full disk,
  removes the copy, and the store stays where it was.
- **A store several users write to** only moves to another filesystem as root: a copy would make
  every file yours. Copy it with `cp -a` as root, and run `xin store attach` in each project.

Don't move a store with plain `mv` to another filesystem. It copies the store, then can't delete
the read-only original, and leaves it half deleted.

## What isn't updated

`xin store attach` repairs xin's own links: to stores, to Nix, and the result views. It doesn't
change your program, or links you made yourself.

**Paths in the program.** `xin.ingest` and `xin.reference` paths are kept as written:
relative to the project root, or absolute. After a move:

- A relative path inside the project (`data/a.tsv`) moves with it. Nothing to do.
- A relative path that leaves the project (`../shared-data/a.tsv`) now points next to the
  project's *new* place. Move that data along, or change the path. Until then, the program
  stops where it declares the node, with the path and what it points at.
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

**Result views.** The links in `results*/` are relative. When they lead out of the project
(`.xin/store` on another disk, a shared store, referenced data elsewhere), the move breaks
them, and `xin store attach` points them at their targets again. A link it can't place is
listed; the next `xin build` of that export rewrites it.

## A store of an older format

A newer xin may need to convert a store once:

```console
$ xin store upgrade .xin/store
```

Run it while nothing else uses the store. An interrupted upgrade goes on when run again.
