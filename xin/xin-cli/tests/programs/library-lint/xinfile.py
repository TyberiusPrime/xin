"""The loader's checks (`xin._lint`) on small programs."""
import xin
from xin import _lint

xin.literal("text", "x", export=True)


def lines(src):
    return [int(m.split(":")[1]) for m in _lint.check(src, "f.py")]


# Two literals next to each other.
for src, want in {
    'x = ["a" "b"]': [1],
    'x = ["a",\n  "b"  # why\n  "c"]': [2 + 1],
    'x = ("a"\n\n  "b")': [3],
    'x = f"{1}" "b"': [1],
    'x = t"{1}" t"a"': [1],
    'x = f"{1}" f"{2}" f"{3}"': [1, 1],
    'x = ["a", "b"]': [],
    'x = "a" + "b"': [],
    '"a"\n"b"': [],
    "x = f\"{'a' 'b'}\"": [],
    "x = f\"{f'{1}'}\" + 'b'": [],
    "x = f\"{f'{1}'}\" 'b'": [1],
}.items():
    assert lines(src) == want, (src, lines(src))

# A function that sees a loop's variable as of when it is called.
loop = "for x, z in y:\n    "
for src in [
    loop + "f(lambda: x)",
    loop + "f(lambda: z)",
    "for x in y:\n  def g():\n    return f'{x}'",
    "async def m():\n  async for x in y:\n    async def g(): return x",
    "for x in y:\n  def g():\n    def h(a=x): pass",
    "for x in y:\n  def g():\n    return [x for x in x]",
    "for x in y:\n  def g():\n    return [a for a in 'a' if x]",
    "for x in y:\n  def g():\n    global x\n    return x",
    "for x in y:\n  def g(x):\n    def h():\n      global x\n      return x",
    "for x in y:\n  class C:\n    def m(self): return x",
    "for x in y:\n  class C:\n    x = 1\n    def m(self): return x",
    "[lambda: x for x in y]",
    "{lambda: x for x in y}",
    "{x: lambda: x for x in y}",
    "{(lambda: x): 1 for x in y}",
    "list(lambda: x for x in y)",
    "[lambda: z for x in y for z in x]",
]:
    assert len(lines(src)) == 1, (src, lines(src))
for src in [
    loop + "f(x)",
    loop + "f(lambda x=x: x)",
    loop + "f(lambda *x, **z: (x, z))",
    "for x in y:\n  def g(x=x):\n    return lambda: x",
    "for x in y:\n  def g(x, /): return x",
    "for x in y:\n  def g(*, x): return x",
    "for x in y:\n  def g():\n    x = 1\n    return x",
    "for x in y:\n  def g():\n    x: int = 1\n    return lambda: x",
    "for x in y:\n  def g():\n    import x\n    return x",
    "for x in y:\n  def g():\n    import x.z\n    return x",
    "for x in y:\n  def g():\n    from a import b as x\n    return x",
    "for x in y:\n  def g():\n    try: pass\n    except E as x: print(x)",
    "for x in y:\n  def g(a):\n    match a:\n      case {'a': 1, **x}: return x",
    "for x in y:\n  def g(a):\n    match a:\n      case [1, *x]: return x\n      case x: return x",
    "for x in y:\n  def g():\n    return x if (x := 1) else 2",
    "for x in y:\n  def g():\n    return [(x := a) for a in 'a'], x",
    "for x in y:\n  def g():\n    class C:\n      x = 1\n      z = x",
    "for x in y:\n  def g():\n    class x: pass\n    return x",
    "for x in y:\n  def g():\n    x = 1\n    def h():\n      nonlocal x\n      x = 2\n      return x",
    "for x in y:\n  def g[x](a): return x",
    "for x in y:\n  def g():\n    return [x for x in 'a']",
    "[(lambda: [x for x in 'a']) for x in y]",
]:
    assert lines(src) == [], (src, _lint.check(src, "f.py"))
