#!/usr/bin/env bash
# Mutation testing: which changes to the code does no test notice? Arguments go to
# `cargo mutants`, e.g. `-f xin-store/src/gc.rs`, `--shard 1/50` or `--in-diff <file>`; `-j`
# is the number of mutants tested at once (4). Results: xin/target/mutants/mutants.out/, with what
# is missed and has no `//mutants::skip` in missed_filtered.txt. Run it in the dev shell.
#
# Mutants are broken versions of code that deletes, moves and chmods files, so they run where
# they can write only to a scratch directory (their /tmp), the results, /proc, cgroups and caches.
# Some never end: tools/reap.py kills what a test, and in the end the whole run, leaves running,
# and removes each test's temporary files.
set -euo pipefail
{ # Read to the end before it starts: bash reads on as it goes, also in a file edited meanwhile.
tools=$(cd "$(dirname "$0")" && pwd)
cd "$tools/../xin"

# Up to date before the registry becomes read-only.
cargo fetch --locked --quiet

# On disk: a build directory per -j is too much for a tmpfs. /tmp inside keeps the paths of
# Unix sockets short.
results=$PWD/target/mutants
mkdir -p "$results" "$HOME/.cache/nix" "$HOME/.cache/xin"
scratch=$(mktemp -d "$PWD/target/mutants-tmp.XXXXXX")
cleanup() {
  # Killed ourselves: the run ends first, or it would write to what is removed here.
  if pkill -P $$; then
    while pgrep -P $$ >/dev/null; do sleep 0.2; done
  fi
  find "$scratch" -type d ! -perm -u+w -exec chmod u+w {} + || true # stores are read-only
  rm -rf "$scratch"
}
trap cleanup EXIT

# Of the sources as they are now: cargo mutants copies them again as it goes, and what is edited
# meanwhile (a test that fails for now) would make every mutant look noticed.
mkdir "$scratch/src"
git ls-files -z --cached --others --exclude-standard | while IFS= read -r -d '' f; do
  if [ -e "$f" ]; then printf '%s\0' "$f"; fi
done | tar -c --null -T - | tar -x -C "$scratch/src"

# Each test runs below reap.py (its variable has the target in its name).
host=$(rustc -vV | sed -n 's/^host: //p')
runner=CARGO_TARGET_$(tr 'a-z-' 'A-Z_' <<<"$host")_RUNNER

# The tests' files are in memory (at most 16 GB): each commit to a store syncs its filesystem, and
# would wait for what the builds write. Many times faster, and no test times out for that.
# CARGO_TARGET_DIR: relative, so that each copy of the workspace has its own.
# --jobserver false: its pipe is inherited down to the jobs that tests run, and one of them
# checks that it has no unexpected file descriptors.
status=0
"$tools/reap.py" bwrap --ro-bind / / --dev-bind /dev /dev --bind /proc /proc \
  --bind /sys/fs/cgroup /sys/fs/cgroup \
  --bind "$scratch" /tmp --size $((16 << 30)) --tmpfs /tmp/t --bind "$results" "$results" \
  --bind "$HOME/.cache/nix" "$HOME/.cache/nix" --bind "$HOME/.cache/xin" "$HOME/.cache/xin" \
  --die-with-parent \
  env TMPDIR=/tmp CARGO_TARGET_DIR=target CARGO_NET_OFFLINE=true \
  "$runner=$tools/reap.py --tmp /tmp/t" \
  CARGO_BUILD_JOBS=8 NEXTEST_PROFILE=mutants CARGO_MUTANTS_JOBS="${CARGO_MUTANTS_JOBS-4}" \
  cargo mutants --dir /tmp/src --jobserver false --output "$results" "$@" || status=$?

if [ -f "$results/mutants.out/missed.txt" ]; then
  python3 "$tools/filter_mutants.py" | tee "$results/mutants.out/missed_filtered.txt"
fi
exit "$status"
}
