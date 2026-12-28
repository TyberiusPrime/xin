//! Traced execution (D-57): which input objects a build job uses, and which of their
//! files it opens and executes. It fills the `accessed` field of the execution record
//! (H-2, input reduction).
//!
//! A seccomp filter with a user-notification listener is installed in the child just
//! before it executes bwrap, so it covers bwrap and everything the job starts. Calls that
//! take a path (`open*`, `exec*`, `stat`-like, `access`-like, `readlink*`; see [`CALLS`])
//! stop until the tracer thread has looked at the path, then continue unchanged
//! (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`): nothing is denied or altered. The child sends the
//! listener to the tracer over a socket pair.
//!
//! Paths are resolved as the job sees them: relative to its cwd or `dirfd`, then inside
//! its root (`/proc/<pid>/root`, `RESOLVE_IN_ROOT`), following symlinks where the call
//! does, so a symlink into another object counts for the object it points to. What was
//! opened or executed is **opened**; what was only looked at (its metadata, or a path that
//! doesn't exist: then its nearest existing ancestor) is **looked up**. Both mean the
//! object was used: a missing file is a property of an object as much as a file's size.
//! Calls before the job itself starts (bwrap setting up the sandbox) are not counted:
//! counting begins with the first `execve` of a process other than the one that became bwrap.
//!
//! Not seen: `fstat`-like calls on an empty path (`AT_EMPTY_PATH`: the file is open already,
//! so its open was seen), 32-bit (i386) processes and the x32 ABI. It is a hint for removing
//! inputs, not an enforcement.
//!
//! System calls go through `rustix`; the seccomp ones, which no crate offers with user
//! notification, are in [`notify`] (D-57). Errors are [`TraceError`] reports, except in
//! the `pre_exec` hook (`io::Error`, as `Command::pre_exec` wants: a report would allocate
//! in the forked child) and in the calls below it, which return a plain [`Errno`].

use std::collections::HashSet;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use fs_err as fs;
use fs_err::os::unix::fs::OpenOptionsExt;
use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::fs::{Mode, OFlags, ResolveFlags};
use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketFlags, SocketType,
};
use xin_store::{Pass, Passed, Report};

#[derive(Debug, thiserror::Error)]
pub enum TraceError {
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
    /// A system call of the tracer, which has no path to report.
    #[error("tracer: {what}: {source}")]
    Sys { what: &'static str, source: Errno },
    #[error("tracer: the child sent no listener")]
    NoListener,
    #[error("the tracer thread panicked")]
    Panicked,
}

fn sys(what: &'static str) -> impl FnOnce(Errno) -> TraceError {
    move |source| TraceError::Sys { what, source }
}

type Result<T, E = Report<TraceError>> = std::result::Result<T, E>;

/// Name and version of the method, recorded with the result.
pub const METHOD: &str = "seccomp-notify-2";

/// `AUDIT_ARCH_X86_64`: `EM_X86_64 | __AUDIT_ARCH_64BIT | __AUDIT_ARCH_LE`.
const AUDIT_ARCH_X86_64: u32 = 0xc000_003e;

/// How a traced call is read.
#[derive(Clone, Copy, Debug)]
pub struct Call {
    pub nr: libc::c_long,
    /// Opens or executes (else it only looks).
    pub opens: bool,
    /// Its first argument is a `dirfd`, the path the second (else the path is the first).
    pub at: bool,
    /// The final symlink is not followed: always, or if the flags argument `i` has
    /// `AT_SYMLINK_NOFOLLOW`.
    pub nofollow: Follow,
    /// The flags argument `i` may have `AT_EMPTY_PATH`: then the call is not traced.
    pub empty_path_flag: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    Yes,
    No,
    UnlessFlag(usize),
}

impl Follow {
    /// Whether a call with `args` follows a final symlink.
    fn follows(self, args: &[u64; 6]) -> bool {
        match self {
            Follow::Yes => true,
            Follow::No => false,
            Follow::UnlessFlag(i) => args[i] & libc::AT_SYMLINK_NOFOLLOW as u64 == 0,
        }
    }
}

const fn call(
    nr: libc::c_long,
    opens: bool,
    at: bool,
    nofollow: Follow,
    empty_path_flag: Option<usize>,
) -> Call {
    Call {
        nr,
        opens,
        at,
        nofollow,
        empty_path_flag,
    }
}

/// The traced calls (x86_64).
pub const CALLS: [Call; 14] = [
    call(libc::SYS_open, true, false, Follow::Yes, None),
    call(libc::SYS_openat, true, true, Follow::Yes, None),
    call(libc::SYS_openat2, true, true, Follow::Yes, None),
    call(libc::SYS_execve, true, false, Follow::Yes, None),
    call(libc::SYS_execveat, true, true, Follow::Yes, None),
    call(libc::SYS_stat, false, false, Follow::Yes, None),
    call(libc::SYS_lstat, false, false, Follow::No, None),
    call(
        libc::SYS_newfstatat,
        false,
        true,
        Follow::UnlessFlag(3),
        Some(3),
    ),
    call(libc::SYS_statx, false, true, Follow::UnlessFlag(2), Some(2)),
    call(libc::SYS_access, false, false, Follow::Yes, None),
    call(libc::SYS_faccessat, false, true, Follow::Yes, None),
    call(
        libc::SYS_faccessat2,
        false,
        true,
        Follow::UnlessFlag(3),
        Some(3),
    ),
    call(libc::SYS_readlink, false, false, Follow::No, None),
    call(libc::SYS_readlinkat, false, true, Follow::No, None),
];
const PATH_MAX: usize = 4096;

/// What a traced run used. Paths are canonical, as the job sees them.
#[derive(Debug, Default)]
pub struct Seen {
    /// Opened or executed.
    pub opened: HashSet<Vec<u8>>,
    /// Looked at only: metadata, or the nearest existing ancestor of a missing path.
    pub looked_up: HashSet<Vec<u8>>,
    /// Traced calls made by the job.
    pub calls: u64,
}

/// The tracer of one job: start it, add [`Tracer::pre_exec_hook`] to the command, call
/// [`Tracer::spawned`] after spawning (also when spawning failed), then
/// [`Tracer::finish`] once every process of the job is gone.
pub struct Tracer {
    child_end: Option<OwnedFd>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<Seen>>,
}

impl Tracer {
    pub fn start() -> Result<Self> {
        let (ours, theirs) = rustix::net::socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(sys("socket pair"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("xin-tracer".into())
            .spawn(move || serve(ours, &stop2))
            .pass()?;
        Ok(Tracer {
            child_end: Some(theirs),
            stop,
            thread,
        })
    }

    /// The hook that installs the filter in the child and hands the listener over. It
    /// must run last before `exec`: from then on, the calls it traces wait for the tracer.
    pub fn pre_exec_hook(&self) -> impl FnMut() -> io::Result<()> + Send + Sync + 'static {
        let sock = self
            .child_end
            .as_ref()
            .expect("hook before spawned()")
            .as_raw_fd();
        let filter = filter();
        // Everything below is async-signal-safe: rustix makes the syscalls itself and
        // nothing allocates.
        move || {
            // SAFETY: the parent keeps `child_end` open until `spawned()`, i.e. past the
            // fork, so the child has it too.
            let sock = unsafe { BorrowedFd::borrow_raw(sock) };
            rustix::thread::set_no_new_privs(true)?;
            let listener = notify::install(&filter)?;
            send_fd(
                sock,
                listener.as_fd(),
                rustix::process::getpid().as_raw_pid(),
            )?;
            Ok(())
        }
    }

    /// Drop our copy of the child's end, so the tracer notices a child that never sent.
    pub fn spawned(&mut self) {
        self.child_end = None;
    }

    /// Stop and collect. Call when no process of the job is left.
    pub fn finish(mut self) -> Result<Seen> {
        self.child_end = None;
        self.stop.store(true, Ordering::Relaxed);
        self.thread.join().map_err(|_| TraceError::Panicked)?
    }
}

/// The BPF program: on x86_64, the calls in [`CALLS`] notify (unless on an empty path);
/// everything else is allowed. BPF only jumps forward: the checks, then the flag tests,
/// then the two returns.
fn filter() -> Vec<libc::sock_filter> {
    #[derive(Clone, Copy)]
    enum To {
        Next,
        Allow,
        Notify,
        Flags(usize),
    }
    let ld = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
    let jeq = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
    let jset = libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K;
    let ret = libc::BPF_RET | libc::BPF_K;
    // seccomp_data: nr at offset 0, arch at 4, args[i] at 16 + 8i (low half first).
    let mut prog: Vec<(u32, u32, To, To)> = vec![
        (ld, 4, To::Next, To::Next),
        (jeq, AUDIT_ARCH_X86_64, To::Next, To::Allow),
        (ld, 0, To::Next, To::Next),
    ];
    for (i, c) in CALLS.iter().enumerate() {
        let to = if c.empty_path_flag.is_some() {
            To::Flags(i)
        } else {
            To::Notify
        };
        prog.push((jeq, c.nr as u32, to, To::Next));
    }
    // No match: allow (the jump skips the flag tests).
    let mut flags_at = vec![usize::MAX; CALLS.len()];
    let mut tests = Vec::new();
    for (i, c) in CALLS.iter().enumerate() {
        if let Some(a) = c.empty_path_flag {
            flags_at[i] = prog.len() + 1 + tests.len();
            tests.push((ld, 16 + 8 * a as u32, To::Next, To::Next));
            tests.push((jset, libc::AT_EMPTY_PATH as u32, To::Allow, To::Notify));
        }
    }
    prog.push((jeq, 0, To::Allow, To::Allow)); // an unconditional jump
    prog.extend(tests);
    let allow = prog.len();
    let (notify, len) = (allow + 1, allow + 2);
    let off = |from: usize, to: To| -> u8 {
        let target = match to {
            To::Next => from + 1,
            To::Allow => allow,
            To::Notify => notify,
            To::Flags(i) => flags_at[i],
        };
        u8::try_from(target - from - 1).expect("BPF jump within 255")
    };
    let mut f: Vec<libc::sock_filter> = prog
        .iter()
        .enumerate()
        .map(|(at, &(code, k, jt, jf))| libc::sock_filter {
            code: code as u16,
            jt: off(at, jt),
            jf: off(at, jf),
            k,
        })
        .collect();
    f.push(libc::sock_filter {
        code: ret as u16,
        jt: 0,
        jf: 0,
        k: libc::SECCOMP_RET_ALLOW,
    });
    f.push(libc::sock_filter {
        code: ret as u16,
        jt: 0,
        jf: 0,
        k: libc::SECCOMP_RET_USER_NOTIF,
    });
    debug_assert_eq!(f.len(), len);
    f
}

/// Send `fd` and `pid` over `sock`. Async-signal-safe (runs between fork and exec).
fn send_fd(sock: BorrowedFd, fd: BorrowedFd, pid: libc::pid_t) -> Result<(), Errno> {
    let data = pid.to_ne_bytes();
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fds = [fd];
    assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
    rustix::net::sendmsg(
        sock,
        &[IoSlice::new(&data)],
        &mut control,
        SendFlags::empty(),
    )?;
    Ok(())
}

/// Receive the listener and the pid of the process that installed it; `None` if the
/// child went away without sending.
fn recv_fd(sock: &OwnedFd) -> Result<Option<(libc::pid_t, OwnedFd)>> {
    let mut data = [0u8; 4];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let got = rustix::net::recvmsg(
        sock,
        &mut [IoSliceMut::new(&mut data)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )
    .map_err(sys("receiving the listener"))?;
    if got.bytes == 0 {
        return Ok(None);
    }
    let listener = control.drain().find_map(|m| match m {
        RecvAncillaryMessage::ScmRights(mut fds) => fds.next(),
        _ => None,
    });
    let Some(listener) = listener else {
        Err(TraceError::NoListener)?
    };
    Ok(Some((libc::pid_t::from_ne_bytes(data), listener)))
}

/// The tracer thread: answer every notification until the job is gone.
fn serve(sock: OwnedFd, stop: &AtomicBool) -> Result<Seen> {
    let mut seen = Seen::default();
    let Some((bwrap_pid, listener)) = recv_fd(&sock)? else {
        return Ok(seen);
    };
    drop(sock);
    let mut listener =
        notify::Listener::new(listener).map_err(sys("seccomp notification sizes"))?;
    let mut started = false;
    let tick = Timespec {
        tv_sec: 0,
        tv_nsec: 100_000_000,
    };
    loop {
        let mut pfd = [PollFd::new(&listener, PollFlags::IN)];
        let r = match rustix::event::poll(&mut pfd, Some(&tick)) {
            Ok(r) => r,
            Err(Errno::INTR) => continue,
            Err(e) => Err(sys("poll")(e))?,
        };
        let revents = pfd[0].revents();
        if r == 0 || !revents.contains(PollFlags::IN) {
            // POLLHUP: no process uses the filter any more.
            if stop.load(Ordering::Relaxed) || revents.intersects(PollFlags::HUP | PollFlags::ERR) {
                return Ok(seen);
            }
            continue;
        }
        // An error (ENOENT: the caller was killed meanwhile) leaves nothing to answer.
        let Ok(n) = listener.recv() else {
            continue;
        };
        let (id, pid, nr, args) = (n.id, n.pid, n.nr, n.args);
        let exec = nr == libc::SYS_execve || nr == libc::SYS_execveat;
        if !started && exec && pid != bwrap_pid {
            started = true;
        }
        if started && let Some(c) = CALLS.iter().find(|c| c.nr == nr) {
            seen.calls += 1;
            // The int `dirfd` is the low 32 bits of the argument.
            let (dirfd, addr) = if c.at {
                (args[0] as i32, args[1])
            } else {
                (libc::AT_FDCWD, args[0])
            };
            let follow = c.nofollow.follows(&args);
            if let Some(path) = read_path(pid, addr)
                // The pid still names the caller (it can't have been reused).
                && listener.id_valid(id)
            {
                match resolve(pid, dirfd, &path, follow) {
                    Some(Resolved::Exists(p)) if c.opens => {
                        seen.opened.insert(p);
                    }
                    Some(Resolved::Exists(p) | Resolved::Missing(p)) => {
                        seen.looked_up.insert(p);
                    }
                    None => {}
                }
            }
        }
        // An error (ENOENT: the caller is gone) leaves nothing to answer.
        let _ = listener.respond_continue(id);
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

enum Resolved {
    /// The canonical path.
    Exists(Vec<u8>),
    /// It doesn't exist: the canonical path of its nearest existing ancestor.
    Missing(Vec<u8>),
}

/// Resolve `path` (relative to `dirfd`) as `pid` sees it.
fn resolve(pid: libc::pid_t, dirfd: i32, path: &[u8], follow: bool) -> Option<Resolved> {
    let mut full = if path.first() == Some(&b'/') {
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
    let canonical = |p: &[u8], follow: bool| -> Result<Vec<u8>, Errno> {
        let nofollow = if follow {
            OFlags::empty()
        } else {
            OFlags::NOFOLLOW
        };
        // Magic links (/proc/self/…) would resolve in xin, not in the job.
        let open = || {
            rustix::fs::openat2(
                &root,
                p,
                OFlags::PATH | OFlags::CLOEXEC | nofollow,
                Mode::empty(),
                ResolveFlags::IN_ROOT | ResolveFlags::NO_MAGICLINKS,
            )
        };
        // EAGAIN: something, anywhere on the machine, was renamed or mounted while a `..` was
        // resolved. Trying again is what openat2(2) asks for; the job waits, so not forever.
        let mut fd = open();
        for _ in 0..10_000 {
            if !matches!(fd, Err(Errno::AGAIN)) {
                break;
            }
            std::thread::yield_now();
            fd = open();
        }
        let fd = fd?;
        let p = fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
            .map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO))?;
        Ok(p.as_os_str().as_bytes().to_vec())
    };
    match canonical(&full, follow) {
        Ok(p) => return Some(Resolved::Exists(p)),
        Err(Errno::NOENT | Errno::NOTDIR) => {}
        Err(_) => return None,
    }
    // Missing: its nearest existing ancestor was looked into.
    for _ in 0..64 {
        let cut = full.iter().rposition(|&b| b == b'/')?;
        full.truncate(cut.max(1));
        if let Ok(p) = canonical(&full, true) {
            return Some(Resolved::Missing(p));
        }
        if cut == 0 {
            return None;
        }
    }
    None
}

/// seccomp user notification (`seccomp_unotify(2)`): the syscalls no crate wraps. The
/// `seccomp` crates either lack it (`seccompiler`) or bind the C libseccomp, whose filter
/// loading allocates, which the forked child must not (D-57).
mod notify {
    use std::io;
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

    use rustix::io::Errno;

    /// The error of the last failed call. Allocates nothing.
    fn last() -> Errno {
        Errno::from_io_error(&io::Error::last_os_error()).unwrap_or(Errno::IO)
    }

    /// Install `filter` for this process and its future children, and return its
    /// listener. Needs `no_new_privs`. Async-signal-safe.
    pub fn install(filter: &[libc::sock_filter]) -> Result<OwnedFd, Errno> {
        let prog = libc::sock_fprog {
            len: u16::try_from(filter.len()).map_err(|_| Errno::INVAL)?,
            filter: filter.as_ptr().cast_mut(),
        };
        // SAFETY: `prog` points to `filter`, which outlives the call; the kernel copies it.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
                &prog as *const libc::sock_fprog,
            )
        };
        if fd < 0 {
            return Err(last());
        }
        // SAFETY: a fresh descriptor, ours alone.
        Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
    }

    /// A stopped call.
    pub struct Notif {
        pub id: u64,
        pub pid: libc::pid_t,
        pub nr: libc::c_long,
        pub args: [u64; 6],
    }

    /// The listener, with buffers sized for the running kernel's structs.
    pub struct Listener {
        fd: OwnedFd,
        req: Vec<u64>,
        resp: Vec<u64>,
    }

    impl AsFd for Listener {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.fd.as_fd()
        }
    }

    impl Listener {
        pub fn new(fd: OwnedFd) -> Result<Self, Errno> {
            // SAFETY: plain data; zero is a valid value of every field.
            let mut sizes: libc::seccomp_notif_sizes = unsafe { std::mem::zeroed() };
            // SAFETY: the kernel fills `sizes`.
            if unsafe {
                libc::syscall(
                    libc::SYS_seccomp,
                    libc::SECCOMP_GET_NOTIF_SIZES,
                    0,
                    &mut sizes as *mut libc::seccomp_notif_sizes,
                )
            } != 0
            {
                return Err(last());
            }
            // A newer kernel's structs may be larger than libc's. u64 elements: aligned
            // for both structs.
            let words = |kernel: u16, ours: usize| usize::from(kernel).max(ours).div_ceil(8);
            Ok(Listener {
                fd,
                req: vec![0; words(sizes.seccomp_notif, size_of::<libc::seccomp_notif>())],
                resp: vec![
                    0;
                    words(
                        sizes.seccomp_notif_resp,
                        size_of::<libc::seccomp_notif_resp>()
                    )
                ],
            })
        }

        /// The next stopped call; blocks unless the listener polled readable.
        pub fn recv(&mut self) -> Result<Notif, Errno> {
            self.req.fill(0);
            // SAFETY: `req` is zeroed and at least as large as the kernel's seccomp_notif.
            if unsafe {
                libc::ioctl(
                    self.fd.as_raw_fd(),
                    libc::SECCOMP_IOCTL_NOTIF_RECV,
                    self.req.as_mut_ptr(),
                )
            } != 0
            {
                return Err(last());
            }
            // SAFETY: the kernel wrote a seccomp_notif; the buffer is aligned for it.
            let n = unsafe { &*self.req.as_ptr().cast::<libc::seccomp_notif>() };
            Ok(Notif {
                id: n.id,
                pid: n.pid as libc::pid_t,
                nr: libc::c_long::from(n.data.nr),
                args: n.data.args,
            })
        }

        /// Whether call `id` is still stopped, so its pid still names the caller.
        pub fn id_valid(&self, id: u64) -> bool {
            // SAFETY: reads one u64.
            let r = unsafe {
                libc::ioctl(
                    self.fd.as_raw_fd(),
                    libc::SECCOMP_IOCTL_NOTIF_ID_VALID,
                    &id as *const u64,
                )
            };
            r == 0
        }

        /// Let call `id` go on unchanged.
        pub fn respond_continue(&mut self, id: u64) -> Result<(), Errno> {
            self.resp.fill(0);
            {
                // SAFETY: zeroed, aligned and large enough for seccomp_notif_resp.
                let r = unsafe { &mut *self.resp.as_mut_ptr().cast::<libc::seccomp_notif_resp>() };
                r.id = id;
                r.flags = libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE as u32;
            }
            // SAFETY: as above.
            if unsafe {
                libc::ioctl(
                    self.fd.as_raw_fd(),
                    libc::SECCOMP_IOCTL_NOTIF_SEND,
                    self.resp.as_mut_ptr(),
                )
            } != 0
            {
                return Err(last());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    /// Run the filter as the kernel would.
    fn verdict(nr: libc::c_long, args: [u64; 6]) -> u32 {
        let f = filter();
        let word = |k: u32| -> u32 {
            match k {
                0 => nr as u32,
                4 => AUDIT_ARCH_X86_64,
                k if k >= 16 => {
                    let (i, half) = (((k - 16) / 8) as usize, (k - 16) % 8);
                    (if half == 0 { args[i] } else { args[i] >> 32 }) as u32
                }
                _ => panic!("load at {k}"),
            }
        };
        let (mut pc, mut acc) = (0usize, 0u32);
        loop {
            let i = f[pc];
            let code = u32::from(i.code);
            match code & 0x07 {
                c if c == libc::BPF_LD => {
                    acc = word(i.k);
                    pc += 1;
                }
                c if c == libc::BPF_RET => return i.k,
                c if c == libc::BPF_JMP => {
                    let hit = if code & 0xf0 == libc::BPF_JEQ {
                        acc == i.k
                    } else {
                        acc & i.k != 0
                    };
                    pc += 1 + usize::from(if hit { i.jt } else { i.jf });
                }
                _ => panic!("unexpected instruction {code:#x}"),
            }
        }
    }

    #[test]
    fn filter_verdicts() {
        let notify = libc::SECCOMP_RET_USER_NOTIF;
        let allow = libc::SECCOMP_RET_ALLOW;
        for c in CALLS {
            assert_eq!(verdict(c.nr, [0; 6]), notify, "{c:?}");
            if let Some(a) = c.empty_path_flag {
                let mut args = [0; 6];
                args[a] = libc::AT_EMPTY_PATH as u64;
                assert_eq!(verdict(c.nr, args), allow, "{c:?} on an empty path");
                args[a] = libc::AT_SYMLINK_NOFOLLOW as u64;
                assert_eq!(verdict(c.nr, args), notify, "{c:?} nofollow");
            }
        }
        for nr in [
            libc::SYS_read,
            libc::SYS_write,
            libc::SYS_fstat,
            libc::SYS_getdents64,
        ] {
            assert_eq!(verdict(nr, [0; 6]), allow);
        }
    }

    /// By the call, or by its flags, whatever else is in them.
    #[test]
    fn which_calls_follow_a_link() {
        let follows = |nr: libc::c_long, i: usize, flags: libc::c_int| {
            let mut args = [0; 6];
            args[i] = flags as u64;
            let c = CALLS.iter().find(|c| c.nr == nr).unwrap();
            c.nofollow.follows(&args)
        };
        let (no, other) = (libc::AT_SYMLINK_NOFOLLOW, libc::AT_NO_AUTOMOUNT);
        for (nr, i) in [
            (libc::SYS_newfstatat, 3),
            (libc::SYS_statx, 2),
            (libc::SYS_faccessat2, 3),
        ] {
            let got = [0, other, no, no | other].map(|flags| follows(nr, i, flags));
            assert_eq!(got, [true, true, false, false], "{nr}");
        }
        assert!(follows(libc::SYS_stat, 3, no) && !follows(libc::SYS_lstat, 3, 0));
    }

    /// A path is read from the job's memory up to its end, over pages, and not into one that
    /// isn't mapped.
    #[test]
    fn a_path_is_read_page_by_page() {
        const PAGE: usize = 4096;
        let pid = rustix::process::getpid().as_raw_pid();
        // Three pages, the last of them out of reach.
        // SAFETY: a mapping of our own, for the length of the test.
        let base = unsafe {
            let p = libc::mmap(
                std::ptr::null_mut(),
                3 * PAGE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            assert_eq!(libc::munmap(p.byte_add(2 * PAGE), PAGE), 0);
            p.cast::<u8>()
        };
        let read = |at: usize, text: &[u8]| {
            // SAFETY: within the two pages.
            unsafe {
                assert!(at + text.len() <= 2 * PAGE);
                std::ptr::copy_nonoverlapping(text.as_ptr(), base.add(at), text.len());
            }
            read_path(pid, base as u64 + at as u64)
        };
        let path = |n: usize| {
            [
                &b"/"[..],
                &(1..n).map(|i| b'a' + (i % 26) as u8).collect::<Vec<_>>(),
            ]
            .concat()
        };
        for (at, n) in [
            (0, 10),
            // Over the border, by one byte, and with only its end behind it.
            (PAGE - 5, 10),
            (PAGE - 9, 10),
            (PAGE - 10, 10),
            // To the last byte that is mapped, over both pages.
            (2 * PAGE - 11, 10),
            (100, PATH_MAX - 1),
        ] {
            let p = path(n);
            assert_eq!(
                read(at, &[&p[..], b"\0"].concat()).as_ref(),
                Some(&p),
                "{at} {n}"
            );
        }
        assert_eq!(read(7, b"\0"), Some(vec![]));
        // Longer than a path can be; without an end; not mapped at all.
        assert_eq!(read(0, &[&path(PATH_MAX)[..], b"\0"].concat()), None);
        assert_eq!(read(2 * PAGE - 10, &path(10)), None);
        assert_eq!(read_path(pid, base as u64 + 2 * PAGE as u64), None);
        // SAFETY: as above.
        unsafe { libc::munmap(base.cast(), 2 * PAGE) };
    }

    /// Relative to a directory or the working directory, through links or not, and the nearest
    /// directory of what isn't there.
    #[test]
    fn a_path_is_resolved_as_the_call_would() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::write(dir.join("a/f"), "").unwrap();
        fs_err::os::unix::fs::symlink("a/f", dir.join("link")).unwrap();
        fs_err::os::unix::fs::symlink("nowhere", dir.join("dangling")).unwrap();
        let pid = rustix::process::getpid().as_raw_pid();
        let open = std::fs::File::open(dir.join("a")).unwrap();
        let (cwd, a) = (libc::AT_FDCWD, open.as_raw_fd());
        let there = |p: &str| Some((true, dir.join(p)));
        let missing = |p: &str| Some((false, dir.join(p)));
        let abs = |p: &str| dir.join(p).to_str().unwrap().to_owned();
        for (dirfd, path, follow, expected) in [
            (cwd, abs("a/f"), true, there("a/f")),
            (cwd, abs("link"), true, there("a/f")),
            (cwd, abs("link"), false, there("link")),
            (cwd, abs("dangling"), false, there("dangling")),
            (cwd, abs("dangling"), true, Some((false, dir.clone()))),
            // An absolute path doesn't care for the directory.
            (a, abs("a/b"), true, there("a/b")),
            (a, "f".into(), true, there("a/f")),
            (a, "../link".into(), false, there("link")),
            (a, String::new(), true, there("a")),
            (a, "x".into(), true, missing("a")),
            (a, "x/y/z".into(), true, missing("a")),
            // Below a file: the file was looked at.
            (a, "f/x".into(), true, missing("a/f")),
            (
                cwd,
                "/xin-no-such-directory/x".into(),
                true,
                Some((false, "/".into())),
            ),
            (
                cwd,
                ".".into(),
                true,
                Some((true, std::env::current_dir().unwrap())),
            ),
            // Not open.
            (9999, "f".into(), true, None),
        ] {
            let got = resolve(pid, dirfd, path.as_bytes(), follow).map(|r| {
                let (there, p) = match r {
                    Resolved::Exists(p) => (true, p),
                    Resolved::Missing(p) => (false, p),
                };
                (there, std::ffi::OsString::from_vec(p).into())
            });
            assert_eq!(got, expected, "{dirfd} {path} {follow}");
        }
        // A pipe has no directory.
        let (r, _w) = std::io::pipe().unwrap();
        assert!(resolve(pid, r.as_raw_fd(), b"f", true).is_none());
    }

    /// D-57: a rename anywhere on the machine while a path with `..` is resolved makes
    /// openat2(2) give up (EAGAIN). The job used the file all the same.
    #[test]
    fn a_path_resolves_while_others_rename() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::write(dir.join("f"), "").unwrap();
        let f = dir.join("f").as_os_str().as_bytes().to_vec();
        let long = [
            dir.as_os_str().as_bytes(),
            "/a/b/../..".repeat(20).as_bytes(),
            b"/f",
        ]
        .concat();
        let pid = rustix::process::getpid().as_raw_pid();
        let stop = AtomicBool::new(false);
        let lost = std::thread::scope(|s| {
            for n in 0..2 {
                let (stop, x, y) = (&stop, dir.join(format!("x{n}")), dir.join(format!("y{n}")));
                s.spawn(move || {
                    fs::write(&x, "").unwrap();
                    while !stop.load(Ordering::Relaxed) {
                        fs::rename(&x, &y).unwrap();
                        fs::rename(&y, &x).unwrap();
                    }
                });
            }
            let lost = (0..5000)
                .filter(|_| {
                    !matches!(
                        resolve(pid, libc::AT_FDCWD, &long, true),
                        Some(Resolved::Exists(p)) if p == f
                    )
                })
                .count();
            stop.store(true, Ordering::Relaxed);
            lost
        });
        assert_eq!(lost, 0, "of 5000");
    }
}
