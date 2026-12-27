"""`xin.project`: what each call puts into the graph, and what it refuses."""
import re

import xin
from xin._core import STATE


def said(e):
    """An error's message without the program lines it quotes: `want` is in those."""
    return re.sub(r"(?m)^( +\S+\.py:\d+) .*", r"\1", str(e))


def fails(want, f, *args, **kwargs):
    try:
        got = f(*args, **kwargs)
    except (xin.XinError, TypeError) as e:
        assert want in said(e), f"{want!r} is not in {e}"
    else:
        raise AssertionError(f"no error, but {got!r}; expected {want!r}")


p = xin.project
xin.literal("text", "x", export=True)

lab = p.store("lab", "/data/lab", id="abc", default=True)
assert p.store("lab", "/data/lab", id="abc", default=True) is lab
p.store("rel", "../other")
own = p.store("own", local=True)
fails("'lab' is declared twice, differently", p.store, "lab", "/data/lab")
fails("a name of [A-Za-z0-9._-]", p.store, "a b", "/x")
fails("give its path, or local=True", p.store, "nopath")
for more in [{"path": "/x"}, {"id": "abc"}, {"default": True}]:
    fails("the project store: no path, id or default", p.store, "own", local=True, **more)

cache = p.remote("cache", "https://x.org", keys=["k:1"], ssh="h:/s")
assert p.remote("cache", "https://x.org", keys=("k:1",), ssh="h:/s") is cache
p.remote("plain", "https://y.org", keys=["k:1", "l:2"])
fails("keys= is a list of keys", p.remote, "c", "https://x.org", keys="k:1")
fails("'lab' is declared twice, differently", p.remote, "lab", "https://x.org", keys=[])

p.configure_fetch("Example.org")
p.configure_fetch("example.org", concurrent=1, delay=0)
p.configure_fetch("a.org", concurrent=3, delay=1)
p.configure_fetch("::1", delay=" 20m ")
fails("concurrent=1 and concurrent=2", p.configure_fetch, "example.org", concurrent=2)
for host in ["", 3, "https://a.org", "a.org/x", "a b", "a.org:80", "u@a.org", "ä.org"]:
    fails("give the host alone", p.configure_fetch, host)
for n in [0, -1, True, 1.0, "2"]:
    fails("concurrent is a whole number of at least 1", p.configure_fetch, "c.org", concurrent=n)
for d in [-1, True, 1.5, "0s", "1", "s", "1h30m", "2 s"]:
    fails("delay is a whole number of seconds, or a duration", p.configure_fetch, "c.org", delay=d)

for name, least in [("days", 0), ("last", 1), ("last_per_target", 1)]:
    for v in [least - 1, True, "3", 1.0]:
        fails(f"{name}={v!r}): expected a whole number of at least {least}, or None", p.retention, **{name: v})
fails("prune_pins=1): expected True or False", p.retention, prune_pins=1)
p.retention(days=0, last=1, last_per_target=1, prune_pins=False)
fails("xin.project.retention is declared twice", p.retention)

assert STATE.top_level() == {
    "stores": [{"name": "lab", "path": "/data/lab", "id": "abc"}, {"name": "rel", "path": "../other"}],
    "remotes": [
        {"name": "cache", "url": "https://x.org", "keys": ["k:1"], "ssh": "h:/s"},
        {"name": "plain", "url": "https://y.org", "keys": ["k:1", "l:2"]},
    ],
    "defaults": {"meta": {"store": "lab"}},
    "retention": {"days": 0, "prune_pins": False, "last": 1, "last_per_target": 1},
    "fetch": {
        "hosts": {
            "::1": {"concurrent": 1, "delay": "20m"},
            "a.org": {"concurrent": 3, "delay": "1s"},
            "example.org": {"concurrent": 1},
        }
    },
}, STATE.top_level()
STATE.retention = None
p.retention()
assert STATE.top_level()["retention"] == {"days": 30, "prune_pins": True}
STATE.stores.clear()  # /data/lab isn't there

env = xin.literal("env", "x")
fails("isn't supported yet", p.editor, env, root="r", language="r")
for root in ["", None]:
    fails("root is a directory of the project", p.editor, env, root=root)
for root in [".", "..", "../x", "/x", "a/../..", ".xin/py"]:
    fails("is not a directory below the project", p.editor, env, root=root)
p.editor(env, root="s/")
p.editor(env, root="./s")
fails("'s' already sees env\n", p.editor, xin.node("text"), root="s")
p.editor(env.out("dev"), root="t")
fails("'t' already sees env:dev\n", p.editor, env, root="t")
assert {k: v[:2] for k, v in STATE.editors.items()} == {"s": ("env", "out"), "t": ("env", "dev")}
STATE.editors.clear()
