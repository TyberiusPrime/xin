---
title: Preview while you write (Typst and other watchers)
weight: 22
---

# Preview while you write

Some tools have a watch mode that is far faster than running them again: `typst watch` keeps what
it knows of a document, and updates the PDF in a fraction of a second. A job can't do that, because it
always starts from nothing. So give the job its tool's watcher too, and run that one in the job's
place while you write:

```python
text = xin.ingest("text")

sh.build(
    "paper",
    script=t"typst compile --root / --input fig=$(realpath {plot}/plot.svg) {text}/main.typ $out_out/paper.pdf",
    watch=t"typst watch --root / --input fig=$(realpath {plot}/plot.svg) {text}/main.typ $out_out/paper.pdf",
    export=True,
)
```

In `main.typ`, the plot is `#image(sys.inputs.fig)`. (Typst reads only files below its root, by
default the directory of `main.typ`, and the plot is another input.)

Start `xin watch`. It builds the paper as any other job. Then press `e`:

```text
--- 14:03:12 extern paper runs: its outputs are in .xin/watch/paper/out/
paper │ watching ../../_in/text/main.typ
paper │ writing to ../out/paper.pdf
paper │ [14:03:12] compiled successfully in 28.45 ms
```

Open `.xin/watch/paper/out/paper.pdf` in a viewer that reloads. From now on:

- **An edit of the text** reaches the watcher as soon as you save it. It waits for no job and not for
  `xinfile.py`.
- **A changed plot** follows once its job is done. If that job fails, the watcher keeps the last
  good plot, and xin says so.
- **The job itself is held:** xin doesn't build it, nor what needs it. `results/` stays as it was, and
  `results-partial/` has what can be built meanwhile.

Press `e` again when you're done: the watcher ends, and xin builds the paper from the sources as
they are now. Nothing the watcher wrote is a result, so the PDF in `results/` is always one that
a complete run made. Another `e` starts it again.

With several jobs that have a `watch`, `e` lists them, and the next key (`1`, `2`, …) starts or
ends one. More than one can run at once. `q` ends them all, builds their jobs and exits; Ctrl-C
stops everything, and says which jobs weren't built.

## What the watcher script gets

`watch` is a shell script, also if the job's own is in Python or R. It runs in the job's sandbox: the same
tools, environment and working directory (the first output's), and no network. So:

- It may use only nodes that are inputs of the job. To pass one that the job's script doesn't name,
  add it to `inputs=`.
- Its inputs are at other paths than the job's, and their files change in place. Write `{text}` or `$in_text`,
  never a path you copied from a log.
- It doesn't get the job's `args`.
- It has no terminal. xin shows what it prints, line by line.
- A watcher that serves a web page can't be reached. Use one that writes files.

Some changes can't be shown to a running watcher: another `watch` script, environment or base, an input
more or less, Nix packages, inputs over 256 MiB, and tools on the job's `PATH`. Then xin starts it
again, with the same output directory.

A job that `xinfile.py` reads (`await xin.read(…)`) can't have its watcher run in its place, because
the program would wait for it.
