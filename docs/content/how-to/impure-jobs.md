---
title: Run a job on a GPU, or outside xin (clusters)
weight: 15
---

# Run a job on a GPU, or outside xin (clusters)

Some work doesn't fit into a build job: it needs a GPU, a license server, a cluster's queue or an
instrument. Declare it as an *impure* job, with what it needs of the machine. It runs only when you say
so; everything before and after it is built as usual.

```python
hits = sh.impure(
    "gpu/hits",
    script=t"search --gpu --db {db} --query {reads} --out hits.tsv",
    path=search,
    host_paths=["/dev/nvidia*", "/run/opengl-driver"],
    info="cat /proc/driver/nvidia/version",
)
sh.build("table", script=t"summarise {hits}/hits.tsv > table.tsv", path=tools, export=True)
```

It takes what `build` takes, except `outputs` (it has one, `out`), `store`, `ephemeral`, `trace` and
`watch`.

## Build jobs have no GPU

A build job sees no GPU, even on a machine that has one: no device files and no driver. Many
tools don't fail then. They quietly use the CPU, and take a hundred times as long. If a job is
much slower than it should be, look at its log for a line about a missing CUDA device.

## Say what it needs

The sandbox is a build job's, with the holes you declare:

- `host_paths`: files, directories and devices, as absolute paths or globs. Devices can be used, everything else is
  read-only. If a pattern matches nothing on this machine, the job fails at once, rather than going on
  without its GPU.
- `host_env`: variables passed on from your shell, such as `CUDA_VISIBLE_DEVICES`. Their values are recorded.
- `network=True`: the machine's network.
- `info`: a command run just before the script, whose output goes into the run's record: the driver's version, say.

For an NVIDIA GPU on NixOS, `/dev/nvidia*` and `/run/opengl-driver` are enough. On other
distributions the driver's libraries are among the system's; name them (`/usr/lib/x86_64-linux-gnu/libcuda.so*`, …)
and tell the tool where they are with `env={"LD_LIBRARY_PATH": …}`.

The holes are no part of what the job is: changing them doesn't make it run again.

## Run it

```console
$ xin build
waiting   gpu/hits  (ih_675004f44508)  impure: "xin run 'gpu/hits'" runs it here, "xin lock adopt 'gpu/hits' <dir>" takes a result made elsewhere
held      table: waits for gpu/hits
--- graph done: ✔ 6 nodes (1 waiting, 1 held) in 41.2s; snapshot eb641afa
$ xin run gpu/hits
runs      gpu/hits  with: /dev/nvidia0 /dev/nvidiactl /dev/nvidia-uvm /run/opengl-driver
built     gpu/hits  5baac5be8d11  312.4s
$ xin build
```

`xin build --run gpu/hits` does both at once; `--run` takes globs (`--run 'gpu/*'`) and can be repeated. The result is
pinned in `xin.lock`: commit that with your program. A job that has its result isn't run again.

xin runs one impure job at a time, beside its builds. It doesn't know who else uses the GPU.

If `xin watch` runs, use `xin run` in another terminal: watch takes the result when it is there, and
builds what waited for it. An edit doesn't stop the run. If you changed the job meanwhile, the result is
for the job as it was, and `xin run` says so at its end. With `xin watch --run gpu/hits` watch runs the
job itself, again whenever its inputs change; an edit then cancels a run that is out of date.

## Look before you run

A library can declare any path. `xin job impure` lists the graph's impure jobs and what they get, without
running or building anything; `-v` shows everything, with what each path comes to here, and where the job is declared:

```console
$ xin job impure -v gpu/hits
job      gpu/hits
state    waiting
grant    gpu/hits@b1d40588c444bcb9be1b71987645b078
declared xinfile.py:4
script   search --gpu --db $in_db --query $in_reads --out hits.tsv
limits   1 cpu
path     /dev/nvidia*: /dev/nvidia-uvm /dev/nvidia0 /dev/nvidiactl
         /run/opengl-driver
info     cat /proc/driver/nvidia/version
```

The *grant* stands for what you saw. `xin run gpu/hits@b1d40588…` runs the job only if it is still that: the same
recipe, the same holes and, if the script is a file, the same content. Otherwise it waits, and xin says that it changed.
A grant doesn't cover the job's tools and data, which it has by name: it is no protection from
a tool you don't trust. A script file that a job makes can't be known before, so there is no grant.

For a rule of your own, `--json` gives the same as data. This runs the jobs that want GPUs and
no network:

```python
import json, subprocess

jobs = json.loads(subprocess.check_output(["xin", "job", "impure", "--json"]))
ok = [
    f"{id}@{job['grant']}"
    for id, job in jobs.items()
    if job["grant"] and not job["network"]
    and all(p.startswith("/dev/nvidia") or p == "/run/opengl-driver" for p in job["host_paths"])
]
if ok:
    subprocess.run(["xin", "run", *ok])
```

## Take a result made elsewhere

A machine you reach over ssh can [run the job for you](../workers/#use-a-gpu-that-only-the-worker-has).

What can't run on this machine you run yourself, wherever it can. `xin job show gpu/hits` lists where its
inputs are, and the script. Work in an empty directory, then hand it over, in the project:

```console
$ xin lock adopt gpu/hits /scratch/hits
gpu/hits: pinned oh_5baac5be… in xin.lock, copied into the store
it is the result of ih_675004f44508, what its latest build waited for or used
$ xin build
```

The directory is the job's output, so its files need the names the script gives them. Build right after
adopting: until a build uses the result, `xin store gc` may remove it again.

If you edit the program while the job runs somewhere, its latest build may be of other inputs by the
time you adopt. Name the job by the hash its `waiting` line had when you started, and the result is
filed under the right inputs whatever the program says now:

```console
$ xin lock adopt ih_675004f44508 /scratch/hits
```

xin can't know whether the directory really came from these inputs. `xin job log gpu/hits` says
that the result was adopted, and from where.

## What the result is for

The result belongs to exactly these inputs, this script and these tools. Change one, and the
job waits again; change it back, and the old result is used again.

To run the job again although nothing changed, forget its result: `xin lock update gpu/hits`, then `xin run gpu/hits`.

**The program can't read it.** `await xin.read_text(hits, "hits.tsv")` is an error, also for the output of a job that uses
`hits`: the program would stop until somebody ran the job. Read it in a job's script.

## Reproducibility

Another run may give other bytes: many GPU computations add numbers in a different order each time. `xin
check` never runs an impure job. It lists it as `unverified`, so you see which of your results
rest on one.

If the store loses the result (after `xin store gc`, or in a fresh clone without a
[shared store](../shared-store/) or [cache server](../cache-server/)), nothing happens as long as
only finished jobs used it. Once a job that uses it has to run, it is `waiting` again, and says that
its pinned result is gone. xin doesn't run it again by itself then, since that may give another result.
Keep results that took long somewhere the project's stores or servers have them.

## In scripts

`xin build` ends with exit code 3 if nothing failed and only impure jobs' results are missing. The
other codes are in the [reference](../../reference/project/#exit-codes).
