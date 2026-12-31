---
title: The job's environment
weight: 40
---

# The job's environment

What a `build` job sees when it runs. A `netbuild` sees the same, plus the network. No
job sees a GPU: for one, declare an [impure job](../../how-to/impure-jobs/). It sees the same, plus the paths,
variables and network it declares, each at its own place.

## The command

| Declared as | Runs |
|---|---|
| `script=` (shell) | `/bin/sh -e -o pipefail -c <script>` |
| `script=` a file | `/bin/sh -e -o pipefail <file> "$@"` |
| a builder's `script=` | `<interpreter> <script file> "$@"` |

`args=` are the script's arguments, `"$@"`: each item one argument, as it is (nothing splits,
globs or expands them), a node as its path.
| `argv=` | the list, as it is |

The working directory is the first output's directory, empty at the start.

## Paths

| Variable | What |
|---|---|
| `$in_<name>` | an input's path, relative (`../../08/088e…`). A list: the paths, separated by spaces. A dict: the paths in label order. |
| `$in_<name>_labels` | for a dict input: its labels, in order |
| `$out_<name>` | an output's directory, relative (`../<name>`) |
| `$XIN_INPUTS` | `/etc/xin/inputs.json`: every input, with lists and dicts kept as they are |
| `$XIN_ROOT` | the absolute root of the store in the sandbox, for a script that `cd`s elsewhere |

Input names are `[A-Za-z0-9_]+`; labels `[A-Za-z0-9._-]+`. A script's `{node}` becomes
`$in_<name>`, and `{value:env}` becomes `"$p_<name>"`.

Paths are relative on purpose: tools write their input paths into outputs, and relative paths
keep those outputs the same on every machine. An output that contains an absolute path of
the sandbox fails the job.

`/etc/xin/inputs.json` has an entry per input, in its shape (one, a list, or a dict of
label to entry): `{"kind": "xin", "path": "…"}`, or `{"kind": "nix", "path": "/nix/store/…"}`
for a Nix input.

## Tools

- `/bin/sh` is the base environment's `bin/sh`.
- `PATH` is the `bin/` directories of the job's `path=` nodes, in order, then the base's
  `bin/` last. A builder's interpreter comes first.
- Nix inputs are at their `/nix/store/…` paths, with their closures; nothing else of the
  Nix store is visible.

## Fixed settings

Everything that would let the person or the machine leak into the output is fixed:

| | |
|---|---|
| user | `xin`, uid 1000, gid 100, with fixed `/etc/passwd` and `/etc/group` |
| `HOME` | `/homeless`, not writable |
| `umask` | `022` |
| `SOURCE_DATE_EPOCH` | `315532800` (1980-01-01) |
| `TZ`, `LC_ALL` | `UTC`, `C` |
| git | `safe.directory '*'`, so it reads inputs owned by others |

Nothing else of your environment is passed in. Add variables with `env={…}`; they're part of
what the job computes.

## Resources

| Variable | |
|---|---|
| `XIN_CORES`, `OMP_NUM_THREADS`, `MKL_NUM_THREADS`, `OPENBLAS_NUM_THREADS` | the job's CPU count, when it's limited |

These aren't part of what the job computes: a result that depends on them isn't reproducible.
Memory is limited without swap; going over kills the whole job.

## Files and isolation

- Inputs are read-only. The outputs and the working directory are writable.
- `/tmp` and `$TMPDIR` are a scratch directory on disk, in the store, deleted after the job.
  `/dev/shm` is the only place in memory.
- No network (except a `netbuild`), its own process ids, no access to other processes.
- A netbuild's secrets are read-only files in memory, `/run/secrets/<name>` (see
  [Use a token or password in a netbuild](../../how-to/secrets/)).
- A fresh `/proc`, a minimal `/dev`. For a job with `cpu=`, `/proc/cpuinfo` and the `CPUID` instruction
  show that CPU instead of the machine's.

## What's recorded

Every run gets an execution record: the command, the times, CPU and memory used, the exit
status, and the logs (stdout and stderr). `xin job log` and `xin job show` read them.
