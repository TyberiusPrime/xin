#!/usr/bin/env -S python3 -IS
"""Run a command and, once it has ended, kill whatever it left running.

    tools/reap.py [--tmp <dir>] <command> [<argument>...]

For tools/mutants.sh: a broken xin can loop forever, and killing the test that started it
doesn't end it, as it is in a process group of its own. Here every process started below the
command stays our descendant (we are the "subreaper" of those whose parent died), so all of
them can be found. SIGTERM and SIGINT go to the command first, and what is left of it gets
GRACE seconds. Exits as the command did (128 + n for signal n).

--tmp: the command gets a TMPDIR of its own, in <dir>, that is removed after it. Tests can't
remove theirs: the objects of a store are read-only.
"""

import ctypes
import os
import signal
import sys
import tempfile
import time

PR_SET_CHILD_SUBREAPER = 36
GRACE = 5  # nextest kills us 10 s after its SIGTERM


def descendants():
    """The pids of all processes below this one."""
    children = {}
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        try:
            with open(f"/proc/{name}/stat", "rb") as f:
                # pid (comm) state ppid …: comm may hold spaces and parentheses.
                ppid = int(f.read().rpartition(b")")[2].split()[1])
        except (FileNotFoundError, ProcessLookupError):
            continue
        children.setdefault(ppid, []).append(int(name))
    found = []
    todo = [os.getpid()]
    while todo:
        below = children.get(todo.pop(), [])
        found += below
        todo += below
    return found


def kill_all():
    """Kill all descendants, again until none is left: one may start another meanwhile."""
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        try:
            while os.waitpid(-1, os.WNOHANG)[0]:
                pass
        except ChildProcessError:
            return
        for pid in descendants():
            try:
                os.kill(pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
        time.sleep(0.01)
    print(f"reap.py: still running: {descendants()}", file=sys.stderr)


def remove(tree):
    """Remove a directory with read-only ones in it."""
    os.chmod(tree, 0o700)
    with os.scandir(tree) as entries:
        for e in entries:
            if e.is_dir(follow_symlinks=False):
                remove(e.path)
            else:
                os.unlink(e.path)
    os.rmdir(tree)


def run(command):
    """Run it, kill what is left of it, and give its exit status."""
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0:
        sys.exit(f"reap.py: prctl: {os.strerror(ctypes.get_errno())}")

    # Blocked, and waited for below: none is lost between the fork and the wait.
    signals = {signal.SIGCHLD, signal.SIGTERM, signal.SIGINT, signal.SIGHUP}
    before = signal.pthread_sigmask(signal.SIG_BLOCK, signals)
    child = os.fork()
    if child == 0:
        try:
            # Python ignores these; the command gets the defaults.
            for s in (signal.SIGPIPE, signal.SIGXFSZ, signal.SIGINT):
                signal.signal(s, signal.SIG_DFL)
            signal.pthread_sigmask(signal.SIG_SETMASK, before)
            os.execvp(command[0], command)
        except OSError as e:
            print(f"reap.py: {command[0]}: {e.strerror}", file=sys.stderr)
        os._exit(127)

    status = None
    deadline = None
    while status is None:
        if deadline is None:
            got = signal.sigwaitinfo(signals)
        else:
            left = deadline - time.monotonic()
            if left <= 0:
                break
            got = signal.sigtimedwait(signals, left)
        if got is not None and got.si_signo != signal.SIGCHLD:
            os.kill(child, got.si_signo)
            if deadline is None:
                deadline = time.monotonic() + GRACE
        # Orphans that ended too: the loop takes them all.
        while status is None:
            pid, st = os.waitpid(-1, os.WNOHANG)
            if pid == 0:
                break
            if pid == child:
                status = os.waitstatus_to_exitcode(st)
    kill_all()
    if status is None:
        status = -signal.SIGKILL
    return status if status >= 0 else 128 - status


def main():
    command = sys.argv[1:]
    own_tmp = command[:1] == ["--tmp"]
    if own_tmp:
        base, command = "".join(command[1:2]), command[2:]
    if not command:
        sys.exit(__doc__)
    if not own_tmp:
        sys.exit(run(command))
    # Short: there are Unix sockets in it, whose paths can't be long.
    tmp = tempfile.mkdtemp(prefix="t", dir=base)
    os.environ["TMPDIR"] = tmp
    status = run(command)
    try:
        remove(tmp)
    except OSError as e:
        print(f"reap.py: {e}", file=sys.stderr)
    sys.exit(status)


if __name__ == "__main__":
    main()
