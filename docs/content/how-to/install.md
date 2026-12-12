---
title: Set up a machine
weight: 1
---

# Set up a machine

xin runs on Linux. Every job runs in a sandbox with limits on its CPUs and memory, and xin
refuses to run jobs without them, so the machine needs:

- **bubblewrap** (`bwrap`), and unprivileged user namespaces. Some distributions switch those
  off (`sysctl user.max_user_namespaces`, or an AppArmor rule on Ubuntu).
- **systemd with a user session**, on cgroup v2. xin moves itself into a delegated scope
  (`systemd-run --user --scope`) on its own.
- **Nix**, with a running daemon. Tools come from Nix.

## Install xin

xin is a Nix flake, at [github.com/TyberiusPrime/xin](https://github.com/TyberiusPrime/xin).
Build it and put `result/bin` on your `PATH`, or install it into your profile:

```console
$ nix build github:TyberiusPrime/xin#xin
$ nix profile install github:TyberiusPrime/xin#xin
```

In a checkout of the repository, `nix build .#xin` does the same.

The package brings its own bubblewrap and core tools. `nix` and `systemd-run` come from the
system.

## Let jobs have exactly the CPUs they ask for

By default, systemd doesn't let a user divide their CPUs among processes (`cpuset`). xin then
falls back to a CPU-time cap and warns once per run. To fix it, root allows it for all user
sessions, once:

```ini
# /etc/systemd/system/user@.service.d/delegate.conf
[Service]
Delegate=cpu cpuset io memory pids
```

On NixOS:

```nix
systemd.services."user@".serviceConfig.Delegate = "cpu cpuset io memory pids";
```

It takes effect when your user manager restarts (log out and in again). It only lets each
user divide their own CPU time, so it's harmless to others.

## Shell completion

xin completes commands, job ids, exports and snapshots. Add one line to your shell's startup
file:

```sh
source <(COMPLETE=bash xin)      # bash
source <(COMPLETE=zsh xin)       # zsh
COMPLETE=fish xin | source       # fish
```

## Check that it works

```console
$ xin init /tmp/xin-test && cd /tmp/xin-test && xin build
```

The example downloads a small file and resolves tools from nixpkgs; the first build takes a
minute.
