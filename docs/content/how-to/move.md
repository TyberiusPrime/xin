---
title: Move a project or a store
weight: 54
---

# Move a project or a store

Stores are relocatable: a project and its store can be moved with `mv`. A few things hold
absolute paths (links into other stores, Nix's garbage collection roots), and one command
repairs them.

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

## A store of an older format

A newer xin may need to convert a store once:

```console
$ xin store upgrade .xin/store
```

Run it while nothing else uses the store. An interrupted upgrade goes on when run again.
