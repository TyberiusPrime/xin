#!/usr/bin/env python3
"""Whether a run in Rewind VM left the same outputs as schedule 0's.

`rewind check` runs it for every run, first for schedule 0, whose outputs it notes beside itself:
exit status 0 if they are the same, 1 if not, with the first difference on stdout. What counts
is what xin hashes: names, contents, the executable bit and the targets of links, not times or
owners.
"""

import hashlib
import json
import os
import pathlib
import subprocess
import sys
import tarfile


def outputs(run, step):
    """What the run's outputs hold at the step: path -> a description to compare."""
    command = ["rewind", "cat", run, step, os.environ["XIN_OUTPUTS"], "--archive", "tar"]
    found = {}
    with subprocess.Popen(command, stdout=subprocess.PIPE) as rewind:
        with tarfile.open(fileobj=rewind.stdout, mode="r|") as tar:
            for entry in tar:
                path = entry.name.rstrip("/").partition("/")[2]
                if entry.isdir():
                    found[path] = "directory"
                elif entry.issym():
                    found[path] = f"link to {entry.linkname}"
                else:
                    digest = hashlib.file_digest(tar.extractfile(entry), "sha256").hexdigest()
                    kind = "executable" if entry.mode & 0o100 else "file"
                    found[path] = f"{kind} {digest}"
        # What follows the archive's end, so that rewind isn't stopped by a closed pipe.
        rewind.stdout.read()
    if rewind.returncode != 0:
        sys.exit(2)
    return found


def main():
    run, base = os.environ["REWIND_RUN"], os.environ["REWIND_BASE"]
    here = outputs(run, os.environ["REWIND_END"])
    noted = pathlib.Path(__file__).resolve().with_name(f"outputs-{base}.json")
    if run == base:
        noted.write_text(json.dumps(here, indent=2, sort_keys=True))
        return 0
    first = json.loads(noted.read_text())
    differ = sorted(p for p in here.keys() | first.keys() if here.get(p) != first.get(p))
    if not differ:
        return 0
    path = differ[0]
    how = "is missing" if path not in here else "is new" if path not in first else "differs"
    more = f" (and {len(differ) - 1} more)" if len(differ) > 1 else ""
    print(f"output {path} {how}{more}")
    return 1


if __name__ == "__main__":
    # An exception's exit status would be 1, which means "differs".
    try:
        status = main()
    except Exception as e:
        print(f"{type(e).__name__}: {e}", file=sys.stderr)
        status = 2
    sys.exit(status)
