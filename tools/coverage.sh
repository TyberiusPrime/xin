#!/usr/bin/env bash
# Which tests cover which line: runs every test on its own, instrumented, and writes an HTML
# report (cargo-testmap). Arguments go to `cargo testmap run`, e.g. `-p xin-store` or
# `--filter gc`. Run it in the dev shell.
set -euo pipefail
cd "$(dirname "$0")/../xin"

# For the %c in flake.nix's cargo-testmap: coverage of processes that are killed.
export RUSTFLAGS="${RUSTFLAGS-} -Cllvm-args=-runtime-counter-relocation"
exec cargo testmap run "$@"
