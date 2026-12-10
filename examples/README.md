# Examples

Small projects to try xin by hand. Each directory holds a `xin.json` graph (and its data). Run
from inside one:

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

To start an example over: `xin store rm .xin/store` (or `chmod -R u+w .xin && rm -rf .xin`),
`rm -rf xin-results* xin.lock`.
