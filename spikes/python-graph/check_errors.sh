#!/usr/bin/env bash
# Runs every examples/errors/* program and prints what the user would see.
cd "$(dirname "$0")"
for d in examples/errors/*/; do
  echo "━━━━━━━━ $(basename "$d")"
  ./target_claude/release/xin-py-spike "$d" 2>&1 | grep -v '^made from\|^── IFD'
done
