---
title: Identity by content
weight: 10
---

# Identity by content

## Two hashes

Every result in xin has a name that's a hash of its content: the *output hash*, `oh_…`. Two
results with the same bytes are the same object, wherever they came from. A file fetched from
a URL and the same file in a git checkout share one object.

A job has a second hash, its *input hash*, `ih_…`: a hash of exactly what it computes. That's
its command, its environment variables, its base environment and tools, the names of its
outputs, and each input given *by its output hash*. Not part of it: the job id, its CPUs and
memory, the store its outputs go to, anything else that can't change the result.

The store keeps a table from one to the other: "this input hash produced these outputs". To
decide whether a job must run, xin computes its input hash and looks it up. Found: the job
is cached.

```text
recipe ──inputs replaced by their output hashes──▶ resolved recipe ──hash──▶ IH
                                                                             │
                                         realisation: IH ──▶ {out: OH, …}
                                                                             │
                                                      OH ──▶ the object, in some store
```

This is the model of Nix's content-addressed derivations, Bazel's action cache and Shake's
early cutoff. It's proven; what's new in xin is around it.

## Early cutoff

Because a job's input hash is made from its inputs' *output* hashes, it doesn't matter how
an input was made, only what it is. If an upstream job runs again and gives identical
output, everything downstream keeps its input hash, and stays cached.

That's what you saw in the first tutorial: the table changed, the means were computed again,
came out the same, and the report didn't run. In a scientific pipeline this happens all the
time: a reformatted script, a tool upgrade that changes nothing relevant, a sample sheet with a
new comment. In a system that names results by their recipes (Nix's default) each of those
rebuilds everything downstream.

A job that isn't deterministic defeats this: it gives new output every time, and everything
after it runs again. See [Reproducibility](../reproducibility/).

## Named outputs

A job can have several outputs, and each is its own object with its own hash. A job that uses
only the `png` of a plot isn't rerun when only the `pdf` changes.

## Job ids

A third name is the one you write: the *job id*, `align/sample_07`. It isn't part of either
hash. It's how xin follows a job through versions of your program: `xin job history`,
`xin snapshot diff`, the layout of `results/` (unless you name a result), the time and memory estimates, all go by job
id.

Since the job id isn't in the hash, renaming a job costs nothing: its result is found by its
input hash. And two jobs with different ids but identical recipes run once.

| | answers | lifetime |
|---|---|---|
| job id | "which job of *my project* is this, over time?" | as long as you keep the name |
| input hash | "has anyone done *this exact computation* before?" | forever |
| output hash | "do we have *this data*?" | forever |

## Hints

What can't change a result isn't in the input hash, so changing it never rebuilds: CPUs,
memory, timeout, the store the outputs go to, tracing, the group for estimates. If a setting
*does* change the result (a thread count that changes the order of a floating point sum),
make it part of the command, where it's visible. Which *kind* of CPU a job sees can change the last
bits of a result, too: a job can name it (`cpu="haswell"`), and then it is in the hash.

A `salt` is the one thing in the hash that does nothing else: change it to force a job to run
again.
