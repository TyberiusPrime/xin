//! Traced execution (D-57): which files a build job opens and executes. It fills the
//! `accessed` field of the execution record (H-2, input reduction).
//!
//! A seccomp filter with a user-notification listener is installed in the child just
//! before it executes bwrap, so it covers bwrap and everything the job starts. `open`,
//! `openat`, `openat2`, `execve` and `execveat` stop until the tracer thread has looked
//! at the path, then continue unchanged (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`): nothing is
//! denied or altered. The child sends the listener to the tracer over a socket pair.
//!
//! Paths are resolved as the job sees them: relative to its cwd or `dirfd`, then inside
//! its root (`/proc/<pid>/root`, `RESOLVE_IN_ROOT`), following symlinks, so a symlink
//! into another object counts for the object it points to. Paths that don't resolve
//! (a `PATH` search, a probe for a missing file) are not counted. Calls before the job
//! itself starts (bwrap setting up the sandbox) are not counted either: counting begins
//! with the first `execve` of a process other than the one that became bwrap.
//!
//! What it doesn't see: `stat`, `access` and `readlink` without an open, 32-bit (i386)
//! processes, and the x32 ABI. It is a hint for removing inputs, not an enforcement.

use std::collections::HashSet;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use fs_err as fs;
use fs_err::os::unix::fs::OpenOptionsExt;

/// Name and version of the method, recorded with the result.
pub const METHOD: &str = "seccomp-notify-1";

/// `AUDIT_ARCH_X86_64`: `EM_X86_64 | __AUDIT_ARCH_64BIT | __AUDIT_ARCH_LE`.
const AUDIT_ARCH_X86_64: u32 = 0xc000_003e;
const TRACED: [libc::c_long; 5] =
    [libc::SYS_open, libc::SYS_openat, libc::SYS_openat2, libc::SYS_execve, libc::SYS_execveat];
const PATH_MAX: usize = 4096;

/// What a traced run opened and executed.
#[derive(Debug, Default)]
pub struct Seen {
    /// Every path that resolved, canonical, as the job sees it.
    pub paths: HashSet<Vec<u8>>,
    /// Traced calls made by the job (resolved or not).
    pub calls: u64,
}

/// The tracer of one job: start it, add [`Tracer::pre_exec_hook`] to the command, call
/// [`Tracer::spawned`] after spawning (also when spawning failed), then
/// [`Tracer::finish`] once every process of the job is gone.
pub struct Tracer {
    child_end: Option<OwnedFd>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<io::Result<Seen>>,
}

impl Tracer {
    pub fn start() -> io::Result<Self> {
        let mut fds = [0; 2];
        // SAFETY: socketpair writes two descriptors into `fds`.
        if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::other(format!("tracer socket pair: {}", io::Error::last_os_error())));
        }
        // SAFETY: both are fresh descriptors we own.
        let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("xin-tracer".into())
            .spawn(move || serve(ours, &stop2))?;
        Ok(Tracer {
            child_end: Some(theirs),
            stop,
            thread,
        })
    }

    /// The hook that installs the filter in the child and hands the listener over. It
    /// must run last before `exec`: from then on, the calls it traces wait for the tracer.
    pub fn pre_exec_hook(&self) -> impl FnMut() -> io::Result<()> + Send + Sync + 'static {
        let sock = self.child_end.as_ref().expect("hook before spawned()").as_raw_fd();
        let filter = filter();
        move || {
            let prog = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_ptr().cast_mut(),
            };
            // SAFETY: plain syscalls on memory owned by this closure; async-signal-safe.
            unsafe {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let listener = libc::syscall(
                    libc::SYS_seccomp,
                    libc::SECCOMP_SET_MODE_FILTER,
                    libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
                    &prog as *const libc::sock_fprog,
                );
                if listener < 0 {
                    return Err(io::Error::last_os_error());
                }
                let r = send_fd(sock, listener as RawFd, libc::getpid());
                libc::close(listener as RawFd);
                r
            }
        }
    }

    /// Drop our copy of the child's end, so the tracer notices a child that never sent.
    pub fn spawned(&mut self) {
        self.child_end = None;
    }

    /// Stop and collect. Call when no process of the job is left.
    pub fn finish(mut self) -> io::Result<Seen> {
        self.child_end = None;
        self.stop.store(true, Ordering::Relaxed);
        self.thread
            .join()
            .map_err(|_| io::Error::other("the tracer thread panicked"))?
    }
}

/// The BPF program: on x86_64, the traced calls notify; everything else is allowed.
fn filter() -> Vec<libc::sock_filter> {
    let stmt = |code: u32, k: u32| libc::sock_filter { code: code as u16, jt: 0, jf: 0, k };
    let jeq = |k: u32, jt: u8, jf: u8| libc::sock_filter {
        code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
        jt,
        jf,
        k,
    };
    let ld = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
    let ret = libc::BPF_RET | libc::BPF_K;
    let n = TRACED.len() as u8;
    // seccomp_data: nr at offset 0, arch at 4.
    let mut f = vec![stmt(ld, 4), jeq(AUDIT_ARCH_X86_64, 0, n + 1), stmt(ld, 0)];
    for (i, nr) in TRACED.iter().enumerate() {
        // Match: jump to the notify return (after the remaining checks and the allow).
        f.push(jeq(*nr as u32, n - i as u8, 0));
    }
    f.push(stmt(ret, libc::SECCOMP_RET_ALLOW));
    f.push(stmt(ret, libc::SECCOMP_RET_USER_NOTIF));
    f
}

/// Send `fd` and `pid` over `sock`. Async-signal-safe (runs between fork and exec).
unsafe fn send_fd(sock: RawFd, fd: RawFd, pid: libc::pid_t) -> io::Result<()> {
    let mut data = pid.to_ne_bytes();
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // Room for one descriptor, aligned for cmsghdr.
    let mut cbuf = [0u64; 4];
    // SAFETY: msghdr is plain data; the pointers stay valid during sendmsg.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as usize;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as usize;
        std::ptr::write_unaligned(libc::CMSG_DATA(c).cast::<RawFd>(), fd);
        if libc::sendmsg(sock, &msg, 0) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Receive the listener and the pid of the process that installed it; `None` if the
/// child went away without sending.
fn recv_fd(sock: &OwnedFd) -> io::Result<Option<(libc::pid_t, OwnedFd)>> {
    let mut data = [0u8; 4];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    let mut cbuf = [0u64; 4];
    // SAFETY: as in send_fd; the received descriptor is taken over below.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of_val(&cbuf);
        let n = libc::recvmsg(sock.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
        if n < 0 {
            return Err(io::Error::other(format!("tracer: receiving the listener: {}", io::Error::last_os_error())));
        }
        if n == 0 {
            return Ok(None);
        }
        let c = libc::CMSG_FIRSTHDR(&msg);
        if c.is_null() || (*c).cmsg_type != libc::SCM_RIGHTS {
            return Err(io::Error::other("tracer: the child sent no listener"));
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(c).cast::<RawFd>());
        Ok(Some((libc::pid_t::from_ne_bytes(data), OwnedFd::from_raw_fd(fd))))
    }
}

/// The tracer thread: answer every notification until the job is gone.
fn serve(sock: OwnedFd, stop: &AtomicBool) -> io::Result<Seen> {
    let mut seen = Seen::default();
    let Some((bwrap_pid, listener)) = recv_fd(&sock)? else { return Ok(seen) };
    drop(sock);
    let mut sizes: libc::seccomp_notif_sizes = unsafe { std::mem::zeroed() };
    // SAFETY: the kernel fills `sizes`.
    if unsafe { libc::syscall(libc::SYS_seccomp, libc::SECCOMP_GET_NOTIF_SIZES, 0, &mut sizes as *mut _) } != 0 {
        return Err(io::Error::other(format!("tracer: seccomp notification sizes: {}", io::Error::last_os_error())));
    }
    // u64 elements: aligned for both structs.
    let words = |kernel: u16, ours: usize| (usize::from(kernel).max(ours)).div_ceil(8);
    let mut req = vec![0u64; words(sizes.seccomp_notif, std::mem::size_of::<libc::seccomp_notif>())];
    let mut resp = vec![0u64; words(sizes.seccomp_notif_resp, std::mem::size_of::<libc::seccomp_notif_resp>())];
    let mut started = false;
    loop {
        let mut pfd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd.
        let r = unsafe { libc::poll(&mut pfd, 1, 100) };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io::Error::other(format!("tracer: poll: {e}")));
        }
        if r == 0 || pfd.revents & libc::POLLIN == 0 {
            // POLLHUP: no process uses the filter any more.
            if stop.load(Ordering::Relaxed) || pfd.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
                return Ok(seen);
            }
            continue;
        }
        req.fill(0);
        // SAFETY: `req` is zeroed and at least as large as the kernel's seccomp_notif.
        if unsafe { libc::ioctl(listener.as_raw_fd(), libc::SECCOMP_IOCTL_NOTIF_RECV, req.as_mut_ptr()) } != 0 {
            // ENOENT: the caller was killed meanwhile.
            continue;
        }
        // SAFETY: the kernel wrote a seccomp_notif; the buffer is aligned for it.
        let n = unsafe { &*req.as_ptr().cast::<libc::seccomp_notif>() };
        let (id, pid) = (n.id, n.pid as libc::pid_t);
        let (nr, args) = (libc::c_long::from(n.data.nr), n.data.args);
        let exec = nr == libc::SYS_execve || nr == libc::SYS_execveat;
        if !started && exec && pid != bwrap_pid {
            started = true;
        }
        if started {
            seen.calls += 1;
            // The int `dirfd` is the low 32 bits of the argument.
            let (dirfd, addr) = if nr == libc::SYS_open || nr == libc::SYS_execve {
                (libc::AT_FDCWD, args[0])
            } else {
                (args[0] as i32, args[1])
            };
            if let Some(path) = read_path(pid, addr)
                // The pid still names the caller (it can't have been reused).
                && unsafe { libc::ioctl(listener.as_raw_fd(), libc::SECCOMP_IOCTL_NOTIF_ID_VALID, &id) } == 0
                && let Some(p) = resolve(pid, dirfd, &path)
            {
                seen.paths.insert(p);
            }
        }
        resp.fill(0);
        {
            // SAFETY: zeroed and large enough for seccomp_notif_resp.
            let r = unsafe { &mut *resp.as_mut_ptr().cast::<libc::seccomp_notif_resp>() };
            r.id = id;
            r.flags = libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE as u32;
        }
        // An error (ENOENT: the caller is gone) leaves nothing to answer.
        // SAFETY: as above.
        unsafe { libc::ioctl(listener.as_raw_fd(), libc::SECCOMP_IOCTL_NOTIF_SEND, resp.as_mut_ptr()) };
    }
}

/// The NUL-terminated string at `addr` in `pid`'s memory.
fn read_path(pid: libc::pid_t, addr: u64) -> Option<Vec<u8>> {
    let mem = fs::File::open(format!("/proc/{pid}/mem")).ok()?;
    let mut out = Vec::new();
    let mut at = addr;
    while out.len() < PATH_MAX {
        // Don't read across a page: the next one may not be mapped.
        let chunk = (4096 - (at % 4096) as usize).min(PATH_MAX - out.len());
        let mut buf = vec![0u8; chunk];
        let n = mem.file().read_at(&mut buf, at).ok()?;
        if n == 0 {
            return None;
        }
        if let Some(end) = buf[..n].iter().position(|&b| b == 0) {
            out.extend_from_slice(&buf[..end]);
            return Some(out);
        }
        out.extend_from_slice(&buf[..n]);
        at += n as u64;
    }
    None
}

/// The canonical path of `path` (relative to `dirfd`) as `pid` sees it, if it exists.
fn resolve(pid: libc::pid_t, dirfd: i32, path: &[u8]) -> Option<Vec<u8>> {
    let full = if path.first() == Some(&b'/') {
        path.to_vec()
    } else {
        let base = if dirfd == libc::AT_FDCWD {
            fs::read_link(format!("/proc/{pid}/cwd"))
        } else {
            fs::read_link(format!("/proc/{pid}/fd/{dirfd}"))
        }
        .ok()?;
        let mut b = base.as_os_str().as_bytes().to_vec();
        if b.first() != Some(&b'/') {
            return None; // a pipe or socket
        }
        if !path.is_empty() {
            b.push(b'/');
            b.extend_from_slice(path);
        }
        b
    };
    let root = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
        .open(format!("/proc/{pid}/root"))
        .ok()?;
    let c = CString::new(full).ok()?;
    // SAFETY: plain data; zero is a valid value of every field.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
    // Magic links (/proc/self/…) would resolve in xin, not in the job.
    how.resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_MAGICLINKS;
    // SAFETY: valid path, `how` and its size.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.file().as_raw_fd(),
            c.as_ptr(),
            &how as *const libc::open_how,
            std::mem::size_of::<libc::open_how>(),
        )
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: a fresh descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
    let p = fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd())).ok()?;
    Some(p.as_os_str().as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_jumps_land() {
        let f = filter();
        let ret_allow = f.len() - 2;
        let ret_notify = f.len() - 1;
        // The arch check skips to "allow".
        assert_eq!(2 + f[1].jf as usize, ret_allow);
        for (i, nr) in TRACED.iter().enumerate() {
            let at = 3 + i;
            assert_eq!(f[at].k, *nr as u32);
            assert_eq!(at + 1 + f[at].jt as usize, ret_notify);
        }
    }
}
