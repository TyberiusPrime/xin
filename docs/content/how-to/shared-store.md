---
title: Share results between projects
weight: 50
---

# Share results between projects

Each project has its own store, `.xin/store`. Results that many projects need (a genome
index, a large download) can live in a store they share. A project looks there for what it
doesn't have, and uses what it finds instead of building, downloading or copying it.

(To *use* the results of other projects in one of yours, see
[Combine several projects](../combine-projects/).)

## Create the shared store

On a local disk that the users can reach (not a network share):

```console
$ xin store init --shared /data/xin/lab
created store 5050abe3-5b7c-47b1-9fc2-e13cb3694508 at /data/xin/lab
```

`--shared` makes its directories group-writable for the directory's group, and lets
garbage collection run while others use it. `--world` makes its objects readable by everyone,
not only the group.

## Use it in a project

```python
lab = xin.project.store("lab", "/data/xin/lab", id="5050abe3-5b7c-47b1-9fc2-e13cb3694508")
```

The `id` is what `xin store init` printed: if another store is ever at that path, the build
stops instead of silently using it. Declare several stores and they're asked in that order.

From now on, a job whose result is in `lab` counts as cached, and so does a download with a
known pin or an ingested file that's there. Nothing is copied: the project store links to it.

## Put results there

Name the store on a job, on many jobs, or as the default:

```python
index = sh.build("ref/index", script=t"…", store=lab)
xin.tree["ref/**"].set(store=lab)
with xin.under(store=lab):
    reference_jobs()
lab = xin.project.store("lab", "/data/xin/lab", id="…", default=True)   # every build without store=
```

Where a result goes doesn't change what it is: moving a job between stores never rebuilds it.
A result whose files were removed (the store's garbage collection) and that a build needs
again goes back to the job's store, whether downloaded from a cache server or built again.
Results that already exist stay where they are; to move them where the graph now wants them:

```console
$ xin store locations verify       # which results are elsewhere
$ xin store locations makeitso     # copy them there
```

## Keep a library's results in your own store

A library may put its results into a store it names, `store="shared"`, that your project
doesn't have. Say the name stands for your project's own store:

```python
xin.project.store("shared", local=True)
```

Its jobs then put their results where jobs naming no store do.

## Keep it tidy

Each project registers what it uses in the shared store. `xin store gc --store /data/xin/lab` keeps
everything a registered project uses.

```console
$ xin store roots --store /data/xin/lab                # which projects, and when they last built
$ xin store unroot --store /data/xin/lab <project id>  # a project that's gone
```

Roots not refreshed for 90 days are reported as stale. Objects of other users can only be
removed by root: run `xin store sweep --store /data/xin/lab` from root's cron.

## See which stores a project uses

```console
$ xin store list
```
