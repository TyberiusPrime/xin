---
title: Run jobs on another machine
weight: 22
---

# Run jobs on another machine

A *worker* is a machine you reach over ssh that runs jobs for your build: a bigger one, say.
It only computes. Inputs are sent there, results come back into your store, and what stays on
the worker is a cache that can go at any time.

## Set up the worker

It needs the same version of xin as yours, on the `PATH` of a command run over ssh, and what
xin needs anywhere ([Set up a machine](../install/)). On NixOS:

```nix
{
  imports = [ xin.nixosModules.default ];
  programs.xin.enable = true;
  services.openssh.enable = true;
  # Log in with a key: xin never asks for a password.
  users.users.you.openssh.authorizedKeys.keys = [ "ssh-ed25519 AAAA… you@laptop" ];
  # Your jobs go on when your connection is lost.
  users.users.you.linger = true;
}
```

On another system, `loginctl enable-linger` does the same as `linger = true`. Without it, systemd
ends all your processes shortly after your last login there does; xin says so as a job starts there.

It doesn't need Nix: the Nix paths your jobs use are sent like other inputs. Check that
`ssh bigbox xin --version` works without a question.

## Name it

In `~/.config/xin/workers.toml` on your machine, a table for each worker:

```toml
[bigbox]
ssh = "bigbox"           # the host, as ssh takes it: also you@host, or a name from ~/.ssh/config
dir = "/scratch/you/xin" # xin makes it, and empties it: a directory of its own
# cpus = 64              # use at most this many
# memory = "400G"        # reserve at most this much
# cache = "100G"         # keep at most this much between builds; "0": nothing
# speed = 1.6            # a CPU there is 1.6 times as fast as one here; else xin measures it
```

The project knows nothing about it: a graph is the same wherever its jobs run, and so are
their results.

## Say what runs there

```console
$ xin build --on bigbox='align/*'
built     align/s1  oh_5e0c…  814.2s  (on bigbox)
built     align/s2  oh_91ab…  790.6s  (on bigbox)
built     report    oh_77d3…  2.1s
bigbox: 2 jobs, 31.4 GiB sent, 12.0 GiB received
```

`--on` can be repeated; the first glob that matches a job counts, before what [xin
chooses](#let-xin-choose). `xin watch` takes it too. The rest runs here, at the same time. A worker
has CPUs and memory of its own: `-j` and `--memory` are about your machine, and `cpus="all"` on a
worker means all of the worker's.

These always run on your machine: ingests, Nix nodes, downloads,
[jobs with network access](../network-jobs/), and what the graph program builds for itself.
A job with a [prelude](../fork-hosts/) runs on a worker without sharing it.

## Let xin choose

```console
$ xin build --on bigbox
```

Without a glob, xin decides for each job, when it is ready to run:

- It runs **on the worker** if it is expected to end sooner there, counting the time to send its
  inputs, to wait for room and to bring its result back.
- Otherwise it runs **on your machine**. That is so for short jobs, and for all that find room there
  if the worker isn't faster: it has to save at least a tenth of the job's time then.
- If it needs more CPUs or memory than your machine has, it runs on the worker.
- If what it needs was made on the worker and isn't here yet, it runs there too, unless bringing it
  here is quicker.

xin goes by how long a job, or others like it, took before and on which machine, how big the result
was, and how fast the connection and the machines are. It takes a job it knows nothing about for a
minute on your machine. What it gets wrong costs time; the results are the same.

Connecting takes a moment. A job xin knows to be long waits for that as the build starts, for a tenth of
its time and at most 10 seconds; others start on your machine meanwhile.

### How fast the machines are

The first time you use a worker, both machines measure their CPUs, which takes about a second, and xin
says what it found:

```
xin: bigbox: measured: a CPU there is 1.62 times as fast as one here
```

They measure again during the next four builds, and the best counts: whatever else runs only makes a
machine look slower. After that, they do so only if the CPUs or xin change.

One number can't be right for every job: what waits for the disk gains nothing from a faster CPU,
and what uses AVX-512 may gain more. If you know better for your jobs, set `speed` in the worker's
table, and nothing is measured.

With `cpus="all"`, a job has more CPUs on a bigger machine. xin expects a little less than you'd
hope for: 1.9 times as fast with twice as many CPUs, 12 times with 16 times as many. If a job
gains nothing from them, name it with a glob for the machine you want, or declare the CPUs it uses.

If the worker can't be reached, or is lost for more than 10 minutes, the jobs run here. Only those
that are too big for your machine fail.

xin never chooses the worker for impure jobs, nor for jobs with a [prelude](../fork-hosts/): name
those with a glob. You can do both: `--on bigbox='align/*' --on bigbox` sends the alignments there
whatever happens, and others if it is worth it. With several workers (`--on bigbox --on other`) xin
takes the one where the job would end first.

## Use a GPU that only the worker has

An [impure job](../impure-jobs/) runs there as any other, if you name it for
both: `--run` lets it run, `--on` says where.

```console
$ xin run 'gpu/hits' --on bigbox='gpu/*'
runs      gpu/hits  on bigbox  with: /dev/nvidia0 /dev/nvidiactl /run/opengl-driver
built     gpu/hits  oh_3c1e…  2211.0s  (on bigbox)
```

- `host_paths` are looked up on the worker when the job starts, and `info` runs there. If one of them
  leads nowhere, the job fails before its inputs are sent.
- `host_env` passes variables of the worker's: those a command run over ssh has, not yours.
- On each machine one impure job runs at a time.
- The result comes here and is pinned in `xin.lock` here. If the connection is lost before that, the
  worker keeps it: the same `xin run` gets it.

`xin job impure` looks only at your machine: it may say that nothing matches, though the worker has it.

## How much is sent

`xin build -n --on bigbox='align/*'` says how much the jobs there would be sent at most. It
doesn't ask the worker, which may have some of it.

- An input is sent once, however many jobs use it, and what was made there isn't sent back. In
  the next build it may still be in the worker's cache.
- Results are brought here. A job on the same worker that uses one doesn't wait for that: it starts
  as soon as the result is made.
- An [ephemeral](../free-space/) result stays there, unless a job on your machine or another worker
  needs it, you asked for it, or a result that comes here contains its path. So mark big
  intermediate files `ephemeral=True`, and give their jobs and those that use them to one worker. If
  a later build needs such a result, it asks the workers you name with `--on` first. Only if none
  has it any more does its job run again.
- Data is compressed while that is faster than sending it as it is. There is nothing to set.

`xin job show` has what each run was sent.

## When something goes wrong

- **A job fails:** its logs are here, as always. What it wrote is not, so to look around in its
  sandbox (`xin job enter`), run it here: build it without `--on`.
- **The worker can't be reached:** the jobs you named for it fail, and the rest goes on.
- **The connection is lost:** the jobs that run there go on. xin connects again, for up to 10
  minutes, and the build continues as if nothing had happened. After that the jobs fail here, but
  not there: the next build with the same `--on` waits for them, or gets what they made.
- **xin is killed, or your machine goes down:** the same. Build again.
- **The worker goes down:** its running jobs are gone, and fail. The next build runs them again.
- **You press Ctrl-C:** the jobs there are killed, unless the connection is lost just then. xin says
  which ones it couldn't stop.

A result that waits for your next build is never removed to make room. If nobody asks for it, it
goes after 30 days.

Two builds can use one worker at a time, also from different machines, each with the same `dir`. Two
builds of one project share a job they both want. Otherwise they don't know of each other's jobs, so
together they may ask for more CPUs than there are.
