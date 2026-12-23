---
title: Use a cache server
weight: 51
---

# Use a cache server

A xin server makes a store available to other machines. Its results are signed; a project
that trusts the key counts them as built, and downloads them only when it needs the data: a
job that has to run uses them, or they are among the results it links. The others show as
`known` in the build's output. Pinned downloads come from the server too, before their URL.

## Run a server

```console
$ xin key generate lab-server-1 --out ~/.config/xin/lab-server-1.key
xin: secret key written to /home/you/.config/xin/lab-server-1.key (keep it there); its public key:
lab-server-1:Zl4o/57PgeUG6LGQYgzjJe7Kv4KfY2bwq7v8qt2uE2E=
$ xin serve --key ~/.config/xin/lab-server-1.key --listen 0.0.0.0:8173 /data/xin/lab
```

It speaks plain HTTP: put TLS and access control in front of it (a reverse proxy).
`xin key public <file>` prints the public key again.

## Use it in a project

```python
cache = xin.project.remote("cache", "https://xin.example.org", keys=["lab-server-1:Zl4o/57PgeUG6LGQYgzjJe7Kv4KfY2bwq7v8qt2uE2E="])
```

It's asked after the project's stores. Results signed by one of `keys` count as built. A
result whose files were downloaded is recorded in your store as if built there: later builds
find it without asking the server, and `xin check` can rebuild and compare it. Dropping a
key later doesn't undo that.

## Push results to it

The server's store is filled by pushing over ssh:

```python
cache = xin.project.remote(
    "cache", "https://xin.example.org",
    keys=["lab-server-1:Zl4o/57PgeUG6LGQYgzjJe7Kv4KfY2bwq7v8qt2uE2E="],
    ssh="xin@xin.example.org:/data/xin/lab",
)
```

```console
$ xin push cache                   # every job with a result
$ xin push cache 'align/*' report
```

It copies the jobs' results with what they refer to, and their recipes. The server needs `xin`
on its `PATH`; `XIN_SSH` replaces the `ssh` command (for options or a jump host).
