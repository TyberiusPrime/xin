"""Reads, parsed (`xin.read_…`)."""
import re

import xin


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


xin.literal("text", "x", export=True)
data = xin.ingest("data")


async def main():
    assert await xin.read_text(data, "lines.txt") == "a\n\n  \n b \nc"
    assert await xin.read_lines(data, "lines.txt") == ["a", " b ", "c"]
    assert await xin.read_csv(data, "t.csv") == [{"x": "1", "y": "a,b\nc"}, {"x": "2", "y": ""}]
    assert await xin.read_tsv(data, "t.tsv") == [{"x": "1", "y": "a,b"}]
    assert await xin.read_toml(data, "t.toml") == {"a": {"b": 1}}
    assert await xin.read_json(data, "t.json") == {"a": [1, None]}
    assert await xin.read_dir(data) == ["lines.txt", "sub", "t.csv", "t.json", "t.toml", "t.tsv"]
    assert await xin.read_dir(data, suffix=".csv") == ["t.csv"]
    assert await xin.read_dir(data, "sub", suffix="x") == []
    assert repr(r := xin.read_text(data)) == "xin.read_text(Node('data'))"
    fails("wasn't awaited", str, r)
    fails("wasn't awaited (always true)", bool, r)
    fails("the output is a directory", (await caught(r)).throw)
    fails("wasn't awaited", format, (r2 := xin.read_json(data, "t.json")))
    assert repr(r2) == "xin.read_json(Node('data'), 't.json')"
    await r2
    for f in [xin.read, xin.read_text, xin.read_dir]:
        fails("t.csv", f, "t.csv")


class Caught:
    def __init__(self, e):
        self.e = e

    def throw(self):
        raise self.e


async def caught(r):
    try:
        return await r
    except xin.XinError as e:
        return Caught(e)
