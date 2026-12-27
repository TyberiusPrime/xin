import xin

from .sub import deep

HERE = xin.here("data/a.txt")
ROOT = xin.here(".")


def here(p):
    return xin.here(p)


def make(id):
    return xin.literal(id, "x")
