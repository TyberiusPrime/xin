---
title: Use a token or password in a netbuild
weight: 15
---

# Use a token or password in a netbuild

Some downloads need credentials: an API token, a data portal's password, a client secret, a proxy server. 

They don't change the outcome, but are necessary to build.

Write them neither into `xinfile.py` nor into `xin.json`. Name a *secret* instead, and give its value to
xin on your machine:

```python
token = xin.secret("portal")

data = sh.netbuild(
    "raw/run42",
    script=t"""curl --fail -H "Authorization: Bearer $(cat {token})" -o run42.tar https://portal.example.org/run42""",
    hosts="portal.example.org",
)
```

In the script, `{token}` is the path of a read-only file holding the value,
`/run/secrets/portal`. The job gets the secret because the script names it; a netbuild that
reads a secret some other way lists it in `secrets=` (`secrets=[xin.secret("portal")]`, or
just `secrets="portal"`).

Only netbuilds take secrets. A netbuild is identified by its output and pinned, so if another
token gives other data, the run fails against the pin instead of slipping through. A `build`
never gets one.

## Give xin the value

Write where the value comes from into `~/.config/xin/secrets.toml` (or
`$XDG_CONFIG_HOME/xin/secrets.toml`), one table per secret, with one of these:

```toml
[portal]
command = ["pass", "show", "portal/token"]   # a password manager; it may ask for a passphrase

[ena]
env = "ENA_TOKEN"                            # an environment variable of xin's

[globus]
file = "~/.config/globus/client-secret"      # a file

[zenodo]
value = "8f3e…"                              # the value itself, taken as written
```

`secrets.toml` and the files it names must be yours and readable by you alone (`chmod 600`,
or 400): xin refuses others, and says how to fix them. A file's or a command's value loses one
trailing newline. A secret the file doesn't name fails the job, and the message says where to
add it: xin never takes a value from anywhere the file doesn't point to.

To use another file, for a project's own secrets say, set `XIN_SECRETS_FILE` to its path
(in your shell, or in a direnv `.envrc`); the program can't choose it. It must exist then, and
the same rules hold. Keep it out of version control.

In CI, where secrets arrive as environment variables, write a file that names them:

```sh
install -m 600 /dev/null "$RUNNER_TEMP/secrets.toml"
printf '[portal]\nenv = "PORTAL_TOKEN"\n' > "$RUNNER_TEMP/secrets.toml"
XIN_SECRETS_FILE="$RUNNER_TEMP/secrets.toml" xin build
```

xin asks for a value only when a job that needs it runs. A result already in a store, or on a
remote, needs no secret: whoever doesn't have the token can still build the rest from there.
A command runs once per xin process, however many jobs use the secret.

## What xin does to keep it secret

- The value is never written to disk: the job sees it in a file in memory, readable by the job
  only.
- Logs show it as `[secret portal]`, also %-encoded or in base64 (as in
  `Authorization: Basic …`), before they are stored.
- An output that contains the value fails the job, and the message names the secret, not its
  value. A failed attempt that contains it is not kept.
- The graph, the lock file, records and remotes have the name only. The name is part of the
  recipe: renaming the secret runs the netbuild again, a new value doesn't.

Values shorter than 6 bytes are refused: they would turn up in logs by chance.

`xin job enter` on a netbuild gets its secrets again from their sources, or goes without one it
can't get, and says so.
