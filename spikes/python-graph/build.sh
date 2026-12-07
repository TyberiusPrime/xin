#!/usr/bin/env bash
# Builds the spike against Python 3.14 from the project's pinned nixpkgs.
set -euo pipefail
cd "$(dirname "$0")"
PY=$(nix build --inputs-from ../.. nixpkgs#python314 --no-link --print-out-paths)
export PYO3_PYTHON=$PY/bin/python3
"$PY/bin/python3" -m compileall -q py/xin  # xin itself is loaded from .pyc (D-59 spike: latency)
exec nix develop ../.. --command cargo build --release "$@"
