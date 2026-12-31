"""The types behind the functions of `xin`, for annotations in a library: `def qc(reads:
xin.types.InputValue) -> xin.Node`.

What a program makes and passes around is in `xin` itself: `xin.Node`, `xin.Output`, `xin.Builder`,
`xin.Flake`.
"""

from ._core import (
    Arg,
    Base,
    Code,
    Export,
    ExportMap,
    ExportRef,
    Exportable,
    Exports,
    Here,
    InputValue,
    Read,
    Ref,
    Remote,
    Secret,
    Selection,
    Store,
    SubPath,
    Tree,
)
from ._nest import Nested, Results
from ._nix import NixValue, Packages

__all__ = [
    "Arg",
    "Base",
    "Code",
    "Export",
    "ExportMap",
    "ExportRef",
    "Exportable",
    "Exports",
    "Here",
    "InputValue",
    "Nested",
    "NixValue",
    "Packages",
    "Read",
    "Ref",
    "Remote",
    "Results",
    "Secret",
    "Selection",
    "Store",
    "SubPath",
    "Tree",
]
