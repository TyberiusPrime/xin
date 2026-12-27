"""Raises, in ways whose reports the program checks."""


def deep(n, label="ü"):
    _hidden, text = 1, "x" * 120
    module = __import__("json")
    return label + str(n["missing"])  # not there


def several(call):
    return call(
        1,
        2,
    )


def handling():
    try:
        deep({})
    except KeyError:
        raise ValueError("second")


def caused():
    try:
        deep({})
    except KeyError as e:
        raise ValueError("second") from e


def quiet():
    try:
        deep({})
    except KeyError:
        raise ValueError("second") from None
