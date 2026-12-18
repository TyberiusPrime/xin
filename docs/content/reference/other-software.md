---
title: Interaction with other software
weight: 70
---

# Interaction with other software

What other software needs to know about xin's files, and what to tell it. One section per
program.

## sshfs

To look at a project's results from another machine through sshfs, mount it with
`follow_symlinks`:

```console
$ sshfs -o follow_symlinks server:/path/to/project ~/mnt/project
$ ls ~/mnt/project/xin-results/
```

The `xin-results*/` directories hold only symlinks: relative ones into the store, which start
with `../` (`../../.xin/store/o/…`, or a shared store elsewhere on the server), and absolute
ones to `/nix/store/…`. Without the option, sshfs (3.7.7, at least) refuses to read any link whose target is
absolute or contains `..`: `ls -l` shows the links without targets, and opening one fails
with "Operation not permitted". So every result fails. Links that only go down (`a -> sub/b`)
work, so a few links elsewhere in the project may still look fine.

With `follow_symlinks`, the server resolves the links, and you see the files and directories
they point at (also those outside the mounted directory, and the server's `/nix/store`).

In `/etc/fstab` the option is the same: `server:/path/to/project /mnt/project fuse.sshfs
follow_symlinks,… 0 0`.

What you see this way is for reading. Run xin on the server itself: projects and stores live on
local disk, and xin doesn't run on network file systems.
