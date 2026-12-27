"""`xin.use` of the project's files: once loaded, packages in packages, and what can't be."""
import xin


def fails(want, f, *args, **kwargs):
    try:
        got = f(*args, **kwargs)
    except (xin.XinError, TypeError) as e:
        assert want in str(e), f"{want!r} is not in {e}"
    else:
        raise AssertionError(f"no error, but {got!r}; expected {want!r}")


xin.literal("text", "x", export=True)
xin.use("lib/one.py")
xin.use("lib/one.py")
xin.use("lib/one.py", name="uno")
xin.use("lib/pkg")
xin.use("lib/pkg/sub", name="sub")
xin.use("lib/pkg/sub/deep.py")
import deep
import one
import pkg
import pkg.both
import pkg.sub.deep
import sub.deep
import uno

assert (one.X, uno.X, pkg.sub.deep.X, sub.deep.X, deep.X) == (1, 1, 3, 3, 3)
assert pkg.both.X == 4  # beside a folder of its name that isn't a package
fails("xin.use: 'lib/none.py' doesn't exist", xin.use, "lib/none.py")
fails("xin.use: 'lib/latin.py': ", xin.use, "lib/latin.py")
fails("is not a module name; pass name=", xin.use, "lib/a-b.py")
