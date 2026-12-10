# Examples

Small projects to try xin by hand. Each directory holds a graph: a graph program
(`xinfile.py`, D-74) or a `xin.json` written by hand, and its data. Run from inside one:

```sh
cd examples/01-pipeline
xin build                # creates .xin/store, xin.lock and xin-results/ here
ls -l xin-results/       # the default export, or the final jobs (D-61)
xin snapshot list        # every build is a dated snapshot
```

Builds run in the sandbox: you need bubblewrap and a systemd user session (as for the
sandbox tests). The base environment of every example is a `nix` node built from a pinned
nixpkgs, so you need a Nix daemon too. The first build of each example evaluates nixpkgs and
can take a minute; after that the result is pinned in `xin.lock`.

| | shows |
|---|---|
| `01-pipeline` | ingest, builds, caching, early cutoff, `xin snapshot list`/`diff`, `xin job log` |
| `02-nix-tools` | tools from nixpkgs (python with numpy, jq) as inputs, `path`, the closure-only sandbox |
| `03-fetch` | `fetch` nodes: a URL, a tarball, a git branch; pinning on first use (`xin lock`) |
| `04-failure` | a failing job: what still runs, `xin job log <job>`, `xin job enter` |
| `05-py-pipeline` | `01-pipeline` as a graph program; `xin.use` of a helper module |
| `06-py-chunks` | data IFD: `await xin.read`, two rounds; awk in raw t-strings |
| `07-py-under` | a library under two prefixes, changed by id and by glob; a named export |
| `08-py-builders` | scripts in Python and Perl, inline and as files |
| `09-py-catalog` | a tool catalog with absolute ids; only what the default export needs is built |

A new project starts with `xin init`: an example `xinfile.py` (a download, Nix tools, data
IFD, a Python job), editor settings in `pyproject.toml`, and `.gitignore` entries.

To start an example over: `xin store rm .xin/store` (or `chmod -R u+w .xin && rm -rf .xin`),
`rm -rf xin-results* xin.lock` (and `xin.json` where there is a `xinfile.py`).
