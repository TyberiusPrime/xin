//! What a job sees of the CPU, and hiding part of it (D-192).
//!
//! Libraries choose their code by what the `CPUID` instruction says (glibc's libm, numpy,
//! OpenBLAS, …), and the variants differ in a result's last bits. `xin check --vary-cpu` runs
//! a job on this machine as if its CPU were of a lower x86-64 level.
//!
//! The kernel can make `CPUID` fault (`arch_prctl(ARCH_SET_CPUID, 0)`; the CPU must support
//! it, [`can_mask`]). [`pre_exec_hook`] puts a **supervisor** between xin and bwrap: it traces
//! bwrap and everything started by it with ptrace(2), answers each `CPUID` with the hidden
//! features removed, and passes every other signal on. An `execve` ends the faulting, so the
//! supervisor makes each new program call `arch_prctl` before its first instruction. It ends
//! as bwrap ends; if it dies, so does the job (`PTRACE_O_EXITKILL`).
//!
//! It is a process of its own because ptrace belongs to a thread and shares `waitpid` with
//! `std::process::Child`. It is forked in the `pre_exec` hook, so it must not allocate: it
//! calls the kernel, and nothing else.
//!
//! Not hidden: the vendor, family and model (code chosen by those stays the same), and
//! instructions used without asking. A job that uses ptrace itself fails, and so does one that
//! runs a 32-bit program: an unmasked run would be false evidence.

use std::sync::OnceLock;

use fs_err as fs;

/// An x86-64 microarchitecture level, as in the x86-64 psABI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    V1,
    V2,
    V3,
    V4,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::V1, Level::V2, Level::V3, Level::V4];

    pub fn as_str(self) -> &'static str {
        match self {
            Level::V1 => "x86-64-v1",
            Level::V2 => "x86-64-v2",
            Level::V3 => "x86-64-v3",
            Level::V4 => "x86-64-v4",
        }
    }

    pub fn parse(s: &str) -> Option<Level> {
        Level::ALL.into_iter().find(|l| l.as_str() == s)
    }

    /// The levels a job can be shown on a CPU of this one, highest first. Not v1: nothing
    /// a job meets is that old.
    pub fn below(self) -> impl Iterator<Item = Level> {
        [Level::V3, Level::V2]
            .into_iter()
            .filter(move |l| *l < self)
    }
}

/// A register `CPUID` answers in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reg {
    A,
    B,
    C,
    D,
}

/// A feature some level lacks.
struct Feature {
    leaf: u32,
    sub: u32,
    reg: Reg,
    bit: u32,
    /// In the `flags` of `/proc/cpuinfo`.
    name: &'static str,
    /// Hidden at every level below this one. What no level has (AMX, AVX-VNNI, …) counts as v4:
    /// no CPU of level v3 is to be expected to have it.
    level: Level,
}

const fn f(leaf: u32, sub: u32, reg: Reg, bit: u32, name: &'static str, level: Level) -> Feature {
    Feature {
        leaf,
        sub,
        reg,
        bit,
        name,
        level,
    }
}

/// Everything hidden, by `CPUID` leaf.
const FEATURES: &[Feature] = &[
    f(1, 0, Reg::C, 12, "fma", Level::V3),
    f(1, 0, Reg::C, 22, "movbe", Level::V3),
    f(1, 0, Reg::C, 28, "avx", Level::V3),
    f(1, 0, Reg::C, 29, "f16c", Level::V3),
    f(7, 0, Reg::B, 3, "bmi1", Level::V3),
    f(7, 0, Reg::B, 5, "avx2", Level::V3),
    f(7, 0, Reg::B, 8, "bmi2", Level::V3),
    f(7, 0, Reg::B, 16, "avx512f", Level::V4),
    f(7, 0, Reg::B, 17, "avx512dq", Level::V4),
    f(7, 0, Reg::B, 21, "avx512ifma", Level::V4),
    f(7, 0, Reg::B, 26, "avx512pf", Level::V4),
    f(7, 0, Reg::B, 27, "avx512er", Level::V4),
    f(7, 0, Reg::B, 28, "avx512cd", Level::V4),
    f(7, 0, Reg::B, 30, "avx512bw", Level::V4),
    f(7, 0, Reg::B, 31, "avx512vl", Level::V4),
    f(7, 0, Reg::C, 1, "avx512vbmi", Level::V4),
    f(7, 0, Reg::C, 6, "avx512_vbmi2", Level::V4),
    f(7, 0, Reg::C, 8, "gfni", Level::V4),
    f(7, 0, Reg::C, 9, "vaes", Level::V4),
    f(7, 0, Reg::C, 10, "vpclmulqdq", Level::V4),
    f(7, 0, Reg::C, 11, "avx512_vnni", Level::V4),
    f(7, 0, Reg::C, 12, "avx512_bitalg", Level::V4),
    f(7, 0, Reg::C, 14, "avx512_vpopcntdq", Level::V4),
    f(7, 0, Reg::D, 2, "avx512_4vnniw", Level::V4),
    f(7, 0, Reg::D, 3, "avx512_4fmaps", Level::V4),
    f(7, 0, Reg::D, 8, "avx512_vp2intersect", Level::V4),
    f(7, 0, Reg::D, 22, "amx_bf16", Level::V4),
    f(7, 0, Reg::D, 23, "avx512_fp16", Level::V4),
    f(7, 0, Reg::D, 24, "amx_tile", Level::V4),
    f(7, 0, Reg::D, 25, "amx_int8", Level::V4),
    f(7, 1, Reg::A, 4, "avx_vnni", Level::V4),
    f(7, 1, Reg::A, 5, "avx512_bf16", Level::V4),
    f(7, 1, Reg::A, 21, "amx_fp16", Level::V4),
    f(7, 1, Reg::A, 23, "avx_ifma", Level::V4),
    f(7, 1, Reg::D, 4, "avx_vnni_int8", Level::V4),
    f(7, 1, Reg::D, 5, "avx_ne_convert", Level::V4),
    f(7, 1, Reg::D, 8, "amx_complex", Level::V4),
    f(7, 1, Reg::D, 10, "avx_vnni_int16", Level::V4),
    f(7, 1, Reg::D, 19, "avx10", Level::V4),
    f(7, 1, Reg::D, 21, "apx", Level::V4),
    f(0x8000_0001, 0, Reg::C, 5, "abm", Level::V3),
    f(0x8000_0001, 0, Reg::C, 11, "xop", Level::V4),
    f(0x8000_0001, 0, Reg::C, 16, "fma4", Level::V4),
    f(0x8000_0001, 0, Reg::C, 21, "tbm", Level::V4),
];

/// An answer of `CPUID` (`[eax, ebx, ecx, edx]`) as a CPU of `level` would give it.
fn masked(level: Level, leaf: u32, sub: u32, mut regs: [u32; 4]) -> [u32; 4] {
    for f in FEATURES {
        // Only leaf 7 has subleaves here; for the others ecx is whatever the caller left in it.
        if f.level > level && f.leaf == leaf && (leaf != 7 || f.sub == sub) {
            regs[f.reg as usize] &= !(1 << f.bit);
        }
    }
    regs
}

/// `/proc/cpuinfo` as a CPU of `level` would have it.
pub fn masked_cpuinfo(level: Level, text: &str) -> String {
    let hidden = |w: &&str| FEATURES.iter().any(|f| f.level > level && f.name == *w);
    text.lines()
        .map(|l| match l.split_once(':') {
            Some((k, v)) if k.trim() == "flags" => {
                let kept: Vec<&str> = v.split_whitespace().filter(|w| !hidden(w)).collect();
                format!("{k}: {}\n", kept.join(" "))
            }
            _ => format!("{l}\n"),
        })
        .collect()
}

/// This machine's CPU: its level (`None` if it isn't x86-64) and its model's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    pub level: Option<Level>,
    pub model: Option<String>,
}

pub fn cpu() -> &'static Cpu {
    static CPU: OnceLock<Cpu> = OnceLock::new();
    CPU.get_or_init(|| Cpu {
        level: host_level(),
        model: fs::read_to_string("/proc/cpuinfo").ok().and_then(|s| {
            s.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                (k.trim() == "model name").then(|| v.trim().to_owned())
            })
        }),
    })
}

#[cfg(target_arch = "x86_64")]
fn host_level() -> Option<Level> {
    macro_rules! has {
        ($($f:tt),*) => { $(std::arch::is_x86_feature_detected!($f))&&* };
    }
    Some(if !has!("sse3", "ssse3", "sse4.1", "sse4.2", "popcnt") {
        Level::V1
    } else if !has!(
        "avx", "avx2", "bmi1", "bmi2", "f16c", "fma", "lzcnt", "movbe"
    ) {
        Level::V2
    } else if !has!("avx512f", "avx512bw", "avx512cd", "avx512dq", "avx512vl") {
        Level::V3
    } else {
        Level::V4
    })
}

#[cfg(not(target_arch = "x86_64"))]
fn host_level() -> Option<Level> {
    None
}

#[cfg(target_arch = "x86_64")]
pub use supervisor::{can_mask, pre_exec_hook};

#[cfg(not(target_arch = "x86_64"))]
pub fn can_mask() -> bool {
    false
}

#[cfg(not(target_arch = "x86_64"))]
pub fn pre_exec_hook(_: Level) -> impl FnMut() -> std::io::Result<()> + Send + Sync + 'static {
    || Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(target_arch = "x86_64")]
mod supervisor {
    use std::io;
    use std::mem::MaybeUninit;

    use libc::{c_int, c_long, pid_t, user_regs_struct};

    use super::{Level, masked};

    const ARCH_SET_CPUID: u64 = 0x1012;
    /// `cs` of a 64-bit process.
    const CS_64: u64 = 0x33;
    const SYSCALL: [u8; 2] = [0x0f, 0x05];
    const CPUID: [u8; 2] = [0x0f, 0xa2];
    /// `si_code` of a signal the kernel raised itself: a `CPUID` that faulted.
    const SI_KERNEL: c_int = 0x80;

    /// Whether this CPU and kernel can make `CPUID` fault.
    pub fn can_mask() -> bool {
        // It is a setting of the calling thread: one of its own, which executes no `CPUID`.
        std::thread::spawn(|| {
            // SAFETY: arch_prctl(2) with a number; the setting is undone at once.
            unsafe {
                libc::syscall(libc::SYS_arch_prctl, ARCH_SET_CPUID, 0) == 0
                    && libc::syscall(libc::SYS_arch_prctl, ARCH_SET_CPUID, 1) == 0
            }
        })
        .join()
        .unwrap_or(false)
    }

    /// For `CommandExt::pre_exec`: the process that calls it becomes the supervisor, and a
    /// child of it goes on to become the command. Hooks for the command itself come after it.
    pub fn pre_exec_hook(level: Level) -> impl FnMut() -> io::Result<()> + Send + Sync + 'static {
        move || {
            let mut go = [0; 2];
            // SAFETY: system calls on memory and descriptors of this function; the process has
            // one thread, and neither it nor its child allocates.
            unsafe {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                    || libc::pipe2(go.as_mut_ptr(), libc::O_CLOEXEC) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                match libc::fork() {
                    -1 => Err(io::Error::last_os_error()),
                    0 => {
                        // Wait until it is traced.
                        libc::close(go[1]);
                        let mut b = 0u8;
                        match libc::read(go[0], (&raw mut b).cast(), 1) {
                            1 => Ok(()),
                            _ => libc::_exit(1),
                        }
                    }
                    child => {
                        let options = libc::PTRACE_O_EXITKILL
                            | libc::PTRACE_O_TRACEEXEC
                            | libc::PTRACE_O_TRACECLONE
                            | libc::PTRACE_O_TRACEFORK
                            | libc::PTRACE_O_TRACEVFORK;
                        if ptrace(libc::PTRACE_SEIZE, child, 0, options as u64) != 0 {
                            let e = io::Error::last_os_error();
                            libc::kill(child, libc::SIGKILL);
                            libc::waitpid(child, std::ptr::null_mut(), 0);
                            return Err(e);
                        }
                        libc::write(go[1], b"g".as_ptr().cast(), 1);
                        // All but the standard streams: xin waits for the end of a pipe that
                        // std gave us, and the tracer (D-57) for that of a socket.
                        libc::syscall(libc::SYS_close_range, 3, u32::MAX, 0);
                        supervise(child, level)
                    }
                }
            }
        }
    }

    /// ptrace(2) itself: glibc's wrapper answers `PTRACE_PEEK*` in a way of its own.
    unsafe fn ptrace(request: libc::c_uint, pid: pid_t, addr: u64, data: u64) -> c_long {
        unsafe { libc::syscall(libc::SYS_ptrace, request, pid, addr, data) }
    }

    unsafe fn regs(pid: pid_t) -> Option<user_regs_struct> {
        let mut r = MaybeUninit::<user_regs_struct>::uninit();
        unsafe {
            (ptrace(libc::PTRACE_GETREGS, pid, 0, r.as_mut_ptr() as u64) == 0)
                .then(|| r.assume_init())
        }
    }

    unsafe fn set_regs(pid: pid_t, r: &user_regs_struct) -> bool {
        unsafe { ptrace(libc::PTRACE_SETREGS, pid, 0, std::ptr::from_ref(r) as u64) == 0 }
    }

    unsafe fn peek(pid: pid_t, addr: u64) -> Option<[u8; 8]> {
        let mut w = 0u64;
        unsafe {
            (ptrace(libc::PTRACE_PEEKTEXT, pid, addr, &raw mut w as u64) == 0)
                .then(|| w.to_le_bytes())
        }
    }

    unsafe fn poke(pid: pid_t, addr: u64, w: [u8; 8]) -> bool {
        unsafe { ptrace(libc::PTRACE_POKETEXT, pid, addr, u64::from_le_bytes(w)) == 0 }
    }

    /// What became of a process that was to be masked.
    enum Armed {
        Yes,
        /// It ended meanwhile, with this wait status.
        Ended(c_int),
        No(&'static str),
    }

    unsafe fn supervise(root: pid_t, level: Level) -> ! {
        unsafe {
            loop {
                let mut st = 0;
                let pid = libc::waitpid(-1, &raw mut st, libc::__WALL);
                if pid < 0 {
                    if *libc::__errno_location() == libc::EINTR {
                        continue;
                    }
                    libc::_exit(1);
                }
                if !libc::WIFSTOPPED(st) {
                    if pid == root {
                        end_as(st);
                    }
                    continue;
                }
                let (sig, event) = (libc::WSTOPSIG(st), st >> 16);
                let pass_on = match event {
                    libc::PTRACE_EVENT_EXEC => {
                        match arm(pid) {
                            Armed::Yes => {}
                            Armed::Ended(st) if pid == root => end_as(st),
                            Armed::Ended(_) => continue,
                            Armed::No(why) => give_up(why),
                        }
                        0
                    }
                    // Stopped by a signal (SIGSTOP, …): it stays so until SIGCONT.
                    libc::PTRACE_EVENT_STOP if sig != libc::SIGTRAP => {
                        ptrace(libc::PTRACE_LISTEN, pid, 0, 0);
                        continue;
                    }
                    0 if sig == libc::SIGSEGV && answer(pid, level) => 0,
                    0 => sig,
                    _ => 0,
                };
                // An error means that it was killed: waitpid says so next.
                ptrace(libc::PTRACE_CONT, pid, 0, pass_on as u64);
            }
        }
    }

    /// End as the process with this wait status did.
    unsafe fn end_as(st: c_int) -> ! {
        unsafe {
            if libc::WIFSIGNALED(st) {
                let sig = libc::WTERMSIG(st);
                libc::prctl(libc::PR_SET_DUMPABLE, 0);
                libc::signal(sig, libc::SIG_DFL);
                libc::raise(sig);
            }
            libc::_exit(libc::WEXITSTATUS(st))
        }
    }

    /// Say why in the job's log and end, which kills the job.
    unsafe fn give_up(why: &str) -> ! {
        unsafe {
            for s in ["xin: the CPU can't be masked: ", why, "\n"] {
                libc::write(2, s.as_ptr().cast(), s.len());
            }
            libc::_exit(1)
        }
    }

    /// Let `pid` go on (`request`) up to its next SIGTRAP; other signals are kept in `held`.
    unsafe fn step(request: libc::c_uint, pid: pid_t, held: &mut u64) -> Result<(), c_int> {
        unsafe {
            loop {
                let mut st = 0;
                ptrace(request, pid, 0, 0);
                while libc::waitpid(pid, &raw mut st, libc::__WALL) < 0 {}
                if !libc::WIFSTOPPED(st) {
                    return Err(st);
                }
                match (st >> 16, libc::WSTOPSIG(st)) {
                    (0, libc::SIGTRAP) => return Ok(()),
                    (0, sig) => *held |= 1 << sig,
                    _ => {}
                }
            }
        }
    }

    /// Make `CPUID` fault in a process stopped by its `execve`: it calls `arch_prctl` in place
    /// of its first instruction, and then starts as it would have.
    unsafe fn arm(pid: pid_t) -> Armed {
        unsafe {
            let mut held = 0u64;
            // The execve returns first: until then the kernel still sets its registers.
            if let Err(st) = step(libc::PTRACE_SYSCALL, pid, &mut held) {
                return Armed::Ended(st);
            }
            let Some(start) = regs(pid) else {
                return Armed::No("its registers can't be read");
            };
            if start.cs != CS_64 {
                return Armed::No("it runs a 32-bit program");
            }
            let Some(code) = peek(pid, start.rip) else {
                return Armed::No("its first instruction can't be read");
            };
            let mut call = code;
            call[..2].copy_from_slice(&SYSCALL);
            let mut r = start;
            r.orig_rax = u64::MAX;
            r.rax = libc::SYS_arch_prctl as u64;
            r.rdi = ARCH_SET_CPUID;
            r.rsi = 0;
            if !poke(pid, start.rip, call) || !set_regs(pid, &r) {
                return Armed::No("its first instruction can't be replaced");
            }
            let after = loop {
                if let Err(st) = step(libc::PTRACE_SINGLESTEP, pid, &mut held) {
                    return Armed::Ended(st);
                }
                match regs(pid) {
                    Some(r) if r.rip == start.rip => {}
                    r => break r,
                }
            };
            let mut r = start;
            r.orig_rax = u64::MAX;
            if !poke(pid, start.rip, code) || !set_regs(pid, &r) {
                return Armed::No("its first instruction can't be put back");
            }
            if after.is_none_or(|a| a.rip != start.rip + 2 || a.rax != 0) {
                return Armed::No("arch_prctl(ARCH_SET_CPUID) failed");
            }
            for sig in (1..64).filter(|s| held & (1 << s) != 0) {
                libc::syscall(libc::SYS_tgkill, pid, pid, sig);
            }
            Armed::Yes
        }
    }

    /// If `pid` got its SIGSEGV from a `CPUID`: answer it, and go on after it.
    unsafe fn answer(pid: pid_t, level: Level) -> bool {
        unsafe {
            let mut si = MaybeUninit::<libc::siginfo_t>::zeroed();
            if ptrace(libc::PTRACE_GETSIGINFO, pid, 0, si.as_mut_ptr() as u64) != 0
                || si.assume_init().si_code != SI_KERNEL
            {
                return false;
            }
            let Some(mut r) = regs(pid) else {
                return false;
            };
            // Eight bytes from the instruction on, or up to its end where the next page is missing.
            let at = match peek(pid, r.rip) {
                Some(w) => [w[0], w[1]],
                None => match peek(pid, r.rip.wrapping_sub(6)) {
                    Some(w) => [w[6], w[7]],
                    None => return false,
                },
            };
            if at != CPUID {
                return false;
            }
            let (leaf, sub) = (r.rax as u32, r.rcx as u32);
            let a = std::arch::x86_64::__cpuid_count(leaf, sub);
            let [a, b, c, d] = masked(level, leaf, sub, [a.eax, a.ebx, a.ecx, a.edx]);
            (r.rax, r.rbx, r.rcx, r.rdx) = (a.into(), b.into(), c.into(), d.into());
            r.rip += 2;
            set_regs(pid, &r)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Command, Output, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn levels() {
        for l in Level::ALL {
            assert_eq!(Level::parse(l.as_str()), Some(l));
        }
        assert_eq!(Level::parse("v3"), None);
        let below = |l: Level| l.below().collect::<Vec<_>>();
        assert_eq!(below(Level::V4), [Level::V3, Level::V2]);
        assert_eq!(below(Level::V3), [Level::V2]);
        assert_eq!(below(Level::V2), []);
    }

    #[test]
    fn answers_lose_the_features_of_higher_levels() {
        let all = [u32::MAX; 4];
        assert_eq!(masked(Level::V4, 7, 0, all), all);
        // AVX-512 goes at v3, AVX2 and BMI at v2 too.
        let v3 = masked(Level::V3, 7, 0, all);
        assert_eq!(v3, [u32::MAX, !0xDC23_0000, !0x5F42, !0x03C0_010C]);
        assert_eq!(masked(Level::V2, 7, 0, all)[1], v3[1] & !0x128);
        // The other subleaf of 7 has other features; leaf 1 has no subleaves, whatever ecx is.
        assert_eq!(masked(Level::V3, 7, 1, all)[1], u32::MAX);
        assert_eq!(masked(Level::V3, 1, 0, all), all);
        for sub in [0, 9] {
            assert_eq!(masked(Level::V2, 1, sub, all)[2], !0x3040_1000);
        }
        assert_eq!(masked(Level::V2, 0, 0, all), all);
    }

    #[test]
    fn cpuinfo_loses_them_too() {
        let text = "model name\t: X avx2\nflags\t\t: fpu sse4_2 avx2 avx512f\nbugs\t\t:\n\n";
        assert_eq!(
            masked_cpuinfo(Level::V3, text),
            "model name\t: X avx2\nflags\t\t: fpu sse4_2 avx2\nbugs\t\t:\n\n"
        );
        assert_eq!(
            masked_cpuinfo(Level::V2, text),
            "model name\t: X avx2\nflags\t\t: fpu sse4_2\nbugs\t\t:\n\n"
        );
        assert_eq!(masked_cpuinfo(Level::V4, text), text);
    }

    #[test]
    fn this_cpu() {
        let c = cpu();
        assert_eq!(c.level.is_some(), cfg!(target_arch = "x86_64"));
        assert_eq!(c, cpu());
    }

    /// Whether masking can be tested here, and the levels below this CPU's.
    fn maskable() -> Vec<Level> {
        if !can_mask() {
            eprintln!("skipped: CPUID can't be made to fault here");
            return vec![];
        }
        cpu().level.into_iter().flat_map(Level::below).collect()
    }

    /// Run a command as on a CPU of `level`.
    fn masked_command(level: Level, program: &std::ffi::OsStr, args: &[&str]) -> Command {
        let mut c = Command::new(program);
        c.args(args).stdin(Stdio::null());
        // SAFETY: the hook only makes system calls.
        unsafe { c.pre_exec(pre_exec_hook(level)) };
        c
    }

    fn sh(level: Level, script: &str) -> Output {
        masked_command(level, "/bin/sh".as_ref(), &["-c", script])
            .output()
            .unwrap()
    }

    /// Not a test: what [`programs_see_the_level`] runs in a masked process.
    #[test]
    fn child_prints_its_level() {
        if std::env::var_os("XIN_TEST_PRINT_LEVEL").is_some() {
            // On another thread and after another exec: both see it too.
            let l = std::thread::spawn(host_level).join().unwrap().unwrap();
            assert_eq!(Some(l), host_level());
            println!("level={}", l.as_str());
        }
    }

    #[test]
    fn programs_see_the_level() {
        let exe = std::env::current_exe().unwrap();
        for level in maskable() {
            let script = "\"$0\" --exact cpu::tests::child_prints_its_level --nocapture; exit 7";
            let mut c = Command::new("/bin/sh");
            c.args(["-c", script])
                .arg(&exe)
                .env("XIN_TEST_PRINT_LEVEL", "1")
                .stdin(Stdio::null());
            // SAFETY: the hook only makes system calls.
            unsafe { c.pre_exec(pre_exec_hook(level)) };
            let o = c.output().unwrap();
            let out = String::from_utf8_lossy(&o.stdout).into_owned();
            assert!(out.contains(&format!("level={}", level.as_str())), "{out}");
            assert_eq!(o.status.code(), Some(7), "{out}");
        }
        // Nothing of it stays with us.
        assert_eq!(host_level(), cpu().level);
    }

    /// It ends as the command does, and signals reach their process.
    #[test]
    fn signals_and_ends_pass_through() {
        let Some(level) = maskable().pop() else {
            return;
        };
        assert_eq!(sh(level, "exit 3").status.code(), Some(3));
        assert_eq!(sh(level, "kill -TERM $$").status.signal(), Some(15));
        // A SIGSEGV that isn't a CPUID's.
        assert_eq!(sh(level, "kill -SEGV $$").status.signal(), Some(11));
        let o = sh(level, "trap 'echo got' USR1; kill -USR1 $$; echo end");
        assert_eq!(o.stdout, b"got\nend\n");
        // Stopped and continued, by a process it doesn't wait for.
        let o = sh(level, "(sleep 0.2; kill -CONT $$) & kill -STOP $$; echo on");
        assert_eq!((o.status.code(), &o.stdout[..]), (Some(0), &b"on\n"[..]));
        // Many at once.
        let o = sh(
            level,
            "i=0; while [ $i -lt 100 ]; do /bin/true & i=$((i+1)); done; wait; echo done",
        );
        assert_eq!(o.stdout, b"done\n");
    }

    /// A command that isn't there is spawn's error, as without the supervisor.
    #[test]
    fn a_missing_command_is_an_error() {
        let Some(level) = maskable().pop() else {
            return;
        };
        let e = masked_command(level, "/nowhere/x".as_ref(), &[])
            .spawn()
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    /// Killing the supervisor kills what it traces.
    #[test]
    fn nothing_outlives_the_supervisor() {
        use std::io::{BufRead, BufReader};
        let Some(level) = maskable().pop() else {
            return;
        };
        let mut c = masked_command(level, "/bin/sh".as_ref(), &["-c", "echo $$; exec sleep 60"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(c.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let pid: i32 = line.trim().parse().unwrap();
        assert_ne!(pid, c.id() as i32);
        c.kill().unwrap();
        c.wait().unwrap();
        // Gone, or a zombie nobody has reaped yet.
        let alive = || {
            fs::read_to_string(format!("/proc/{pid}/stat"))
                .is_ok_and(|s| !s[s.rfind(')').unwrap()..].starts_with(") Z"))
        };
        let start = Instant::now();
        while alive() {
            assert!(start.elapsed() < Duration::from_secs(10), "{pid} lives on");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
