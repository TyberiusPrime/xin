"""xin's fork host server (design doc D-91).

The runner loads this file in a fork host only (never in a cold run), before the prelude runs,
and calls `serve()` after it. `serve()` waits for jobs from xin on file descriptor 3 and forks
for each; it returns only in a forked child, set up for its job, with the job's `sys.argv`.

Loading it drops the host's effective capabilities: the prelude runs without them. The child
raises CAP_SYS_ADMIN (still permitted) to build its own root, as bwrap does for a cold job, and
then drops every capability for good.

Messages are JSON with an 8-byte little-endian length in front; a job's file descriptors
(its cgroup's `cgroup.procs`, stdout, stderr) come with its first bytes.
"""

import ctypes as _ctypes
import os as _os

_CAP_SYS_ADMIN = 21
_PR_SET_PDEATHSIG = 1
_PR_CAP_AMBIENT = 47
_PR_CAP_AMBIENT_CLEAR_ALL = 4
_PR_SET_NO_NEW_PRIVS = 38


class _CapHeader(_ctypes.Structure):
    _fields_ = [("version", _ctypes.c_uint32), ("pid", _ctypes.c_int)]


class _CapData(_ctypes.Structure):
    _fields_ = [("effective", _ctypes.c_uint32), ("permitted", _ctypes.c_uint32), ("inheritable", _ctypes.c_uint32)]


_libc = _ctypes.CDLL(None, use_errno=True)


def _caps(effective: int, permitted: int) -> None:
    """Set the capability sets (only the first 32 capabilities are used); inheritable: none."""
    hdr = _CapHeader(0x20080522, 0)  # _LINUX_CAPABILITY_VERSION_3
    data = (_CapData * 2)()
    data[0].effective, data[0].permitted = effective, permitted
    if _libc.capset(_ctypes.byref(hdr), data) != 0:
        e = _ctypes.get_errno()
        raise OSError(e, f"capset: {_os.strerror(e)}")


def _permitted() -> int:
    hdr = _CapHeader(0x20080522, 0)
    data = (_CapData * 2)()
    _libc.capget(_ctypes.byref(hdr), data)
    return data[0].permitted


# Before the prelude: no ambient capabilities (they would pass to its subprocesses), and
# CAP_SYS_ADMIN, if the host has it, permitted only.
_libc.prctl(_PR_CAP_AMBIENT, _PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0)
_caps(0, _permitted() & (1 << _CAP_SYS_ADMIN))


def serve():
    import json
    import select
    import socket
    import struct
    import sys

    sock = socket.socket(fileno=3)

    def send(msg):
        data = json.dumps(msg).encode()
        sock.sendall(struct.pack("<Q", len(data)) + data)

    def recv():
        head, fds, _, _ = socket.recv_fds(sock, 8, 16)
        while head and len(head) < 8:
            more = sock.recv(8 - len(head))
            if not more:
                break
            head += more
        if len(head) < 8:
            return None, fds
        n = struct.unpack("<Q", head)[0]
        body = bytearray()
        while len(body) < n:
            chunk = sock.recv(min(n - len(body), 1 << 20))
            if not chunk:
                return None, fds
            body += chunk
        return json.loads(body), fds

    def tasks():
        return sorted(_os.listdir("/proc/self/task"))

    def names(tids):
        me = str(_os.getpid())
        out = []
        for t in tids:
            if t == me:
                continue
            try:
                with open(f"/proc/self/task/{t}/comm") as f:
                    out.append(f.read().strip())
            except OSError:
                out.append(t)
        return out

    def safe():
        """No thread but this one alive (D-82): a lock another thread holds at the fork would
        stay held in the child forever."""
        for _ in range(20):  # a thread that was just joined may still be listed for a moment
            t = tasks()
            if len(t) == 1:
                return True
            select.select([], [], [], 0.005)
        send({"t": "unsafe", "threads": names(t)})
        return False

    if len(tasks()) > 1:
        # One fork lets the libraries' fork handlers run (OpenBLAS stops its threads then);
        # what is still running after it is what matters.
        sys.stdout.flush()
        sys.stderr.flush()
        pid = _os.fork()
        if pid == 0:
            _os._exit(0)
        for _ in range(500):
            if _os.waitpid(pid, _os.WNOHANG)[0] == pid:
                break
            select.select([], [], [], 0.01)
        else:
            _os.kill(pid, 9)
            _os.waitpid(pid, 0)
            send({"t": "unsafe", "threads": names(tasks()), "hung": True})
            _os._exit(3)
    if not safe():
        _os._exit(3)
    send({"t": "ready", "pid": _os.getpid()})

    running = {}
    while True:
        ready, _, _ = select.select([sock], [], [], 0.05)
        while running:
            try:
                pid, status = _os.waitpid(-1, _os.WNOHANG)
            except ChildProcessError:
                break
            if pid == 0:
                break
            job = running.pop(pid, None)
            if job is not None:
                if _os.WIFSIGNALED(status):
                    send({"t": "exit", "id": job, "signal": _os.WTERMSIG(status)})
                else:
                    send({"t": "exit", "id": job, "code": _os.WEXITSTATUS(status)})
        if not ready:
            continue
        msg, fds = recv()
        if msg is None:  # xin is gone: so are we (the children die with us)
            _os._exit(0)
        if not safe():
            for fd in fds:
                _os.close(fd)
            _os._exit(3)
        sys.stdout.flush()
        sys.stderr.flush()
        r, w = _os.pipe()  # the child says here whether its setup worked
        pid = _os.fork()
        if pid == 0:
            _os.close(r)
            try:
                argv = _child(msg, fds, sock)
            except BaseException as e:
                _os.write(w, f"{type(e).__name__}: {e}".encode())
                _os._exit(125)
            _os.write(w, b"\0")
            _os.close(w)
            return argv
        _os.close(w)
        for fd in fds:
            _os.close(fd)
        said = b""
        while chunk := _os.read(r, 4096):
            said += chunk
        _os.close(r)
        if said == b"\0":
            running[pid] = msg["id"]
            send({"t": "started", "id": msg["id"], "pid": pid})
        else:  # nothing of the job ran: it runs cold instead
            _os.waitpid(pid, 0)
            send({"t": "failed", "id": msg["id"], "error": said.decode(errors="replace") or "the child died"})


_MS_RDONLY = 1
_MS_NOSUID = 2
_MS_NODEV = 4
_MS_NOEXEC = 8
_MS_REMOUNT = 32
_MS_NOATIME = 1024
_MS_NODIRATIME = 2048
_MS_BIND = 4096
_MS_REC = 16384
_MS_PRIVATE = 1 << 18
_MS_RELATIME = 1 << 21
_MNT_DETACH = 2
_SYS_PIVOT_ROOT = 155  # x86_64


def _check(r, what):
    if r != 0:
        e = _ctypes.get_errno()
        raise OSError(e, f"{what}: {_os.strerror(e)}")


def _mount(src, dst, fstype, flags, data=None):
    enc = lambda s: None if s is None else s.encode()  # noqa: E731
    _check(_libc.mount(enc(src), enc(dst), enc(fstype), _ctypes.c_ulong(flags), enc(data)), f"mount {src} on {dst}")


def _locked_flags(path):
    """The flags a read-only remount must keep (a user namespace can't clear them)."""
    f = _os.statvfs(path).f_flag
    pairs = [(2, _MS_NOSUID), (4, _MS_NODEV), (8, _MS_NOEXEC), (1024, _MS_NOATIME), (2048, _MS_NODIRATIME), (4096, _MS_RELATIME)]
    return sum(ms for st, ms in pairs if f & st)


def _bind(src, dst, ro):
    if _os.path.isdir(src) and not _os.path.islink(src):
        _os.makedirs(dst, exist_ok=True)
    else:
        _os.makedirs(_os.path.dirname(dst), exist_ok=True)
        if not _os.path.exists(dst):
            open(dst, "w").close()
    _mount(src, dst, None, _MS_BIND | _MS_REC)
    if ro:
        _mount(None, dst, None, _MS_BIND | _MS_REMOUNT | _MS_RDONLY | _locked_flags(dst))


def _child(msg, fds, sock):
    """Set up a forked job: its cgroup, a root of its own (built as bwrap builds a cold job's),
    its cwd, environment and logs; then no capabilities. Returns its `sys.argv`."""
    cgroup, out, err = fds
    _os.write(cgroup, b"0")
    _os.close(cgroup)
    sock.close()
    _libc.prctl(_PR_SET_PDEATHSIG, 9, 0, 0, 0)
    _os.setsid()
    _caps(1 << _CAP_SYS_ADMIN, 1 << _CAP_SYS_ADMIN)
    _os.unshare(_os.CLONE_NEWNS | _os.CLONE_NEWIPC)
    _mount(None, "/", None, _MS_REC | _MS_PRIVATE)
    root = msg["root"]
    _mount("tmpfs", root, "tmpfs", _MS_NOSUID | _MS_NODEV, "mode=0755")
    for m in msg["mounts"]:
        at = root + m["at"]
        if m["kind"] == "dir":
            _os.makedirs(at, exist_ok=True)
        elif m["kind"] == "symlink":
            _os.makedirs(_os.path.dirname(at), exist_ok=True)
            _os.symlink(m["to"], at)
        else:
            _bind(m["from"], at, m["kind"] == "ro")
    _mount(None, root, None, _MS_BIND | _MS_REMOUNT | _MS_RDONLY | _locked_flags(root))
    _os.chdir(root)
    _check(_libc.syscall(_SYS_PIVOT_ROOT, b".", b"."), "pivot_root")
    _check(_libc.umount2(b".", _MNT_DETACH), "umount2")
    _os.chdir(msg["cwd"])
    if msg.get("cpus"):
        _os.sched_setaffinity(0, msg["cpus"])
    _os.dup2(out, 1)
    _os.dup2(err, 2)
    _os.close(out)
    _os.close(err)
    _caps(0, 0)
    _check(_libc.prctl(_PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), "prctl(no_new_privs)")
    env = {k: v for k, v in msg["env"]}
    _os.environ.clear()
    _os.environ.update(env)
    # The body's path, expanded by the base's shell, as in a cold run; then the job's
    # arguments, as they are (D-134).
    r, w = _os.pipe()
    pid = _os.fork()
    if pid == 0:
        _os.close(r)
        _os.dup2(w, 1)
        _os.execve("/bin/sh", ["sh", "-c", 'for a in ' + msg["body"] + '; do printf "%s\\0" "$a"; done'], env)
    _os.close(w)
    data = b""
    while chunk := _os.read(r, 65536):
        data += chunk
    _os.close(r)
    _, status = _os.waitpid(pid, 0)
    if status != 0:
        raise RuntimeError(f"expanding the body's path failed: {msg['body']}")
    return [a.decode() for a in data.split(b"\0")[:-1]] + list(msg["args"])
