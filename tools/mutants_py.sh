#!/usr/bin/env bash
# Mutation testing of the `xin` package's Python (xin/xin-py/py/xin): which changes to it does no
# test of xin-cli notice? (tools/mutants.sh does the Rust code.) Run it in the dev shell.
#
#   tools/mutants_py.sh [-j <n>] [--again] [--limit <n>] [--nix] [<file.py>…]
#
#   <file.py>    names in xin/xin-py/py/xin; all of them if none is given (3600 mutants: about 2 hours)
#   -j <n>       mutants tested at once (4)
#   --again      only what the last run missed or didn't get to, and what is new since
#   --limit <n>  about n mutants, spread over the files
#   --nix        with the tests that need Nix; without them, what only they notice is missed.
#                Each mutant asks the Nix daemon for builds: use a low -j
#
# Results: xin/target/mutants-py/results.txt (a line per mutant; mutants_py.py says what is in
# it), and missed.txt. The last run's are in results.old.txt.
#
# The mutants run where tools/mutants.sh runs its own, able to write only to a scratch directory.
# The library is compiled into `xin`: this builds one that takes a changed module from the end
# of its own file, so a mutant needs no build.
set -euo pipefail
{ # Read to the end before it starts: bash reads on as it goes, also in a file edited meanwhile.
jobs=4 again= limit=0 nix= files=()
while [ $# -gt 0 ]; do
  case $1 in
    -j) jobs=$2; shift ;;
    --again) again=1 ;;
    --limit) limit=$2; shift ;;
    --nix) nix=1 ;;
    -*) echo "unknown option $1 (see the top of $0)" >&2; exit 2 ;;
    *) files+=("$(basename "$1")") ;;
  esac
  shift
done
tools=$(cd "$(dirname "$0")" && pwd)
cd "$tools/../xin"
: "${PYO3_PYTHON:?is not set: run it in the dev shell}"
[ ${#files[@]} -gt 0 ] || files=($(cd xin-py/py/xin && ls -- *.py))
for f in "${files[@]}"; do
  [ -f "xin-py/py/xin/$f" ] || { echo "no xin-py/py/xin/$f" >&2; exit 2; }
done

results=$PWD/target/mutants-py
mkdir -p "$results" "$HOME/.cache/nix" "$HOME/.cache/xin"
if [ -n "$again" ] && [ ! -f "$results/results.txt" ]; then
  echo "--again: there is no earlier run" >&2; exit 2
fi

# Up to date before the registry becomes read-only.
cargo fetch --locked --quiet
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
mkdir "$scratch/src"
git ls-files -z --cached --others --exclude-standard | while IFS= read -r -d '' f; do
  if [ -e "$f" ]; then printf '%s\0' "$f"; fi
done | tar -c --null -T - | tar -x -C "$scratch/src"
cp "$tools/mutants_py.py" "$scratch/"

# In the copy: `lib_code` and `lib_source` look at the end of the binary first.
"$PYO3_PYTHON" - "$scratch/src" <<'P'
import sys

def patch(path, *changes):
    with open(path) as f:
        s = f.read()
    for old, new in changes:
        assert s.count(old) == 1, f"tools/mutants_py.sh: {path} has changed, not found once: {old}"
        s = s.replace(old, new)
    with open(path, "w") as f:
        f.write(s)

load = "        let m = module(name).ok_or_else(|| PyValueError::new_err(format!(\"no module {name}\")))?;"
source = """    fn lib_source(name: &str) -> Option<&'static str> {
        module(name).map(|m| m.3)"""
patch(
    sys.argv[1] + "/xin-py/src/lib.rs",
    (load, """        if let Some((_, code)) = super::mutated(name) {
            return Ok(PyBytes::new(py, &code));
        }
""" + load),
    (source, """    fn lib_source(name: &str) -> Option<String> {
        if let Some((src, _)) = super::mutated(name) {
            return Some(src);
        }
        module(name).map(|m| m.3.to_owned())"""),
    ("#[cfg(test)]\nmod tests {", r'''/// The module `name` from the end of the binary, if it is there: its source and its code.
fn mutated(name: &str) -> Option<(String, Vec<u8>)> {
    use std::io::Seek;
    let mut f = std::fs::File::open("/proc/self/exe").unwrap();
    let mut end = [0u8; 12];
    f.seek(io::SeekFrom::End(-12)).unwrap();
    f.read_exact(&mut end).unwrap();
    if &end[4..] != b"XINMUT01" {
        return None;
    }
    let n = u32::from_le_bytes(end[..4].try_into().unwrap());
    f.seek(io::SeekFrom::End(-12 - i64::from(n))).unwrap();
    let mut d = vec![0u8; n as usize];
    f.read_exact(&mut d).unwrap();
    let z = d.iter().position(|b| *b == 0).unwrap();
    if &d[..z] != name.as_bytes() {
        return None;
    }
    let at = z + 5;
    let len = u32::from_le_bytes(d[z + 1..at].try_into().unwrap()) as usize;
    let src = String::from_utf8(d[at..at + len].to_vec()).unwrap();
    Some((src, d[at + len..].to_vec()))
}

#[cfg(test)]
mod tests {'''),
)
P
cat >> "$scratch/src/.config/nextest.toml" <<'T'

[profile.mutants-py]
test-threads = 8
retries = 1
slow-timeout = { period = "15s", terminate-after = 2 }
T

host=$(rustc -vV | sed -n 's/^host: //p')
runner=CARGO_TARGET_$(tr 'a-z-' 'A-Z_' <<<"$host")_RUNNER
skip=(XIN_SKIP_NIX_TESTS=1)
[ -z "$nix" ] || skip=(-u XIN_SKIP_NIX_TESTS)
fence() { # [bwrap arguments…] -- <command…>
  local extra=()
  while [ "$1" != -- ]; do extra+=("$1"); shift; done
  shift
  "$tools/reap.py" bwrap --ro-bind / / --dev-bind /dev /dev --bind /proc /proc \
    --bind /sys/fs/cgroup /sys/fs/cgroup \
    --bind "$scratch" /tmp --size $((8 << 30)) --tmpfs /tmp/t --bind "$results" "$results" \
    --bind "$HOME/.cache/nix" "$HOME/.cache/nix" --bind "$HOME/.cache/xin" "$HOME/.cache/xin" \
    "${extra[@]}" --chdir /tmp/src --die-with-parent \
    env "${skip[@]}" TMPDIR=/tmp CARGO_TARGET_DIR=target \
    CARGO_NET_OFFLINE=true "$runner=$tools/reap.py --tmp /tmp/t" "$@"
}
fence -- env CARGO_BUILD_JOBS=8 bash -ec '
  cargo nextest list -p xin-cli --cargo-profile mutants --list-type binaries-only --message-format json > bm.json
  cargo metadata --format-version 1 > cm.json'
bin=$scratch/src/target/mutants/xin
[ -x "$bin" ]

# Only now, with a build that works, do the last results make way.
old=
if [ -f "$results/results.txt" ]; then
  mv "$results/results.txt" "$results/results.old.txt"
  [ -z "$again" ] || old=$results/results.old.txt
fi
: > "$results/results.txt"
(cd "$scratch/src" && "$PYO3_PYTHON" "$scratch/mutants_py.py" list "$old" "$results/results.txt" "$limit" \
  "${files[@]/#/xin-py/py/xin/}") > "$scratch/mutants.json"

# Each shard has a binary of its own to change, bound over the one the tests run.
pids=()
for ((i = 0; i < jobs; i++)); do
  cp "$bin" "$scratch/xin.$i"
  fence --bind "$scratch/xin.$i" /tmp/src/target/mutants/xin -- \
    "$PYO3_PYTHON" /tmp/mutants_py.py run /tmp/mutants.json "$results/results.txt" \
    /tmp/src/target/mutants/xin "$i/$jobs" &
  pids+=($!)
done
status=0
for p in "${pids[@]}"; do wait "$p" || status=1; done
grep '^MISSED' "$results/results.txt" | sort -t "$(printf '\t')" -k3,3V > "$results/missed.txt" || true
cut -f1 "$results/results.txt" | sort | uniq -c
echo "missed: $results/missed.txt"
exit "$status"
}
