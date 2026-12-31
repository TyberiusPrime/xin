//! Fork hosts (design doc D-91): the script of a job with a prelude, and its runner.
//!
//! A job with a prelude is a shell script (D-58) that writes its parts to `/tmp` and executes
//! xin's runner: the prelude parts in order, then `fork_point`, then the body, all in
//! `__main__`'s globals. Cold, the fork point does nothing. In a host it serves, and returns
//! only in a forked child that is set up for its job. The script is rendered here, from the
//! parts, both for the program (which writes it into the graph) and for the executor (which
//! renders the host's script, and checks that `meta.fork` describes `drv.script`).

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

use crate::cpu::Model;
use serde::Serialize;
use xin_store::{Digest, Ih, Value, to_value};

use crate::bwrap;
use crate::exec::{BuildJob, Builder, Input, PLATFORM, Ref, is_true};

/// One part of a job with a prelude: code, or a file (a shell expression for its path, such as
/// `$in_script` or `$in_lib/setup.py`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    Text(String),
    File(String),
}

/// What `meta.fork` says about a job (D-91): its host, and the parts of its script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fork {
    /// The host's id (in the job-id tree).
    pub host: String,
    /// The language; only `python` has a runner.
    pub lang: String,
    /// A shell expression for the interpreter (`$in_python/bin/python3`).
    pub interpreter: String,
    pub prelude: Vec<Part>,
    pub body: Part,
    /// The body takes the job's arguments (D-134): its `exec` line ends in `"$@"`.
    pub args: bool,
    /// The inputs and environment variables that are the prelude's (the rest are the body's).
    pub inputs: Vec<String>,
    pub env: Vec<String>,
}

/// xin's server in a fork host (Python): loaded by the runner, it serves jobs on fd 3.
pub const SERVER: &str = include_str!("fork_host.py");

/// The environment variable that tells the runner it runs in a fork host: the server's path.
pub const HOST_VAR: &str = "XIN_FORK_HOST";

/// The fd number of the host's end of its connection to xin.
pub const HOST_FD: i32 = 3;

/// xin's end of the connection to a fork host: JSON messages with an 8-byte little-endian
/// length in front; a message's file descriptors go with its first bytes.
#[derive(Debug)]
pub struct Conn {
    sock: UnixStream,
}

impl Conn {
    /// A connection and the host's end of it (close-on-exec: make it fd 3 with `dup2`, which
    /// clears that).
    pub fn pair() -> io::Result<(Conn, OwnedFd)> {
        let (a, b) = UnixStream::pair()?;
        Ok((Conn { sock: a }, b.into()))
    }

    pub fn send(&mut self, msg: &Value, fds: &[BorrowedFd]) -> io::Result<()> {
        let body = msg.encode();
        let head = (body.len() as u64).to_le_bytes();
        let space =
            unsafe { libc::CMSG_SPACE((fds.len() * std::mem::size_of::<RawFd>()) as u32) } as usize;
        let mut control = vec![0u8; space.max(1)];
        let mut iov = libc::iovec {
            iov_base: head.as_ptr() as *mut _,
            iov_len: head.len(),
        };
        let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1;
        if !fds.is_empty() {
            hdr.msg_control = control.as_mut_ptr().cast();
            hdr.msg_controllen = space as _;
            // SAFETY: the control buffer has room for one header with `fds.len()` descriptors.
            unsafe {
                let c = libc::CMSG_FIRSTHDR(&hdr);
                (*c).cmsg_level = libc::SOL_SOCKET;
                (*c).cmsg_type = libc::SCM_RIGHTS;
                (*c).cmsg_len =
                    libc::CMSG_LEN((fds.len() * std::mem::size_of::<RawFd>()) as u32) as _;
                let data = libc::CMSG_DATA(c).cast::<RawFd>();
                for (i, fd) in fds.iter().enumerate() {
                    data.add(i).write_unaligned(fd.as_raw_fd());
                }
            }
        }
        // SAFETY: `hdr` points at live buffers.
        let n = unsafe { libc::sendmsg(self.sock.as_raw_fd(), &hdr, libc::MSG_NOSIGNAL) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let n = n as usize;
        self.sock.write_all(&head[n..])?;
        self.sock.write_all(&body)
    }

    /// The next message; `None` when the host has closed its end.
    pub fn recv(&mut self) -> io::Result<Option<Value>> {
        let mut head = [0u8; 8];
        match self.sock.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        }
        let mut body = vec![0u8; u64::from_le_bytes(head) as usize];
        self.sock.read_exact(&mut body)?;
        Value::decode_lenient(&body)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("fork host: {e}")))
    }

    /// Close both directions: the host sees xin is gone, a reader sees the end.
    pub fn shutdown(&self) -> io::Result<()> {
        self.sock.shutdown(std::net::Shutdown::Both)
    }

    /// Another handle on the same connection (a reader thread and a writer).
    pub fn try_clone(&self) -> io::Result<Conn> {
        Ok(Conn {
            sock: self.sock.try_clone()?,
        })
    }
}

/// The languages with a runner.
pub const LANGS: &[&str] = &["python"];

/// Where the runner is written in the sandbox. Its frames are left out of tracebacks.
const RUNNER_PATH: &str = "/tmp/xin-run.py";

/// The runner (Python). It is part of every such job's script, so a change to it rebuilds them.
/// It keeps no names in `__main__`: the prelude and the body see the globals a script has.
pub const RUNNER: &str = r#"def _xin_run(g):
    import os, sys

    def run(path, argv):
        sys.argv = argv
        g["__file__"] = path
        with open(path, "rb") as f:
            code = compile(f.read(), path, "exec")
        try:
            exec(code, g)
        except SystemExit:
            raise
        except BaseException as e:
            import traceback

            tb = e.__traceback__
            while tb is not None and tb.tb_frame.f_code.co_filename == "/tmp/xin-run.py":
                tb = tb.tb_next
            traceback.print_exception(type(e), e, tb)
            raise SystemExit(1)

    # What the shell that started the runner adds to the environment (it differs between
    # shells), so that a job sees the same environment cold and forked.
    for k in ("PWD", "OLDPWD", "SHLVL", "_"):
        os.environ.pop(k, None)
    a = sys.argv[1:]
    i = a.index("--")
    preludes, rest = a[:i], a[i + 1 :]
    # In a fork host (never in a cold run), xin's server: loaded before the prelude runs.
    host = os.environ.pop("XIN_FORK_HOST", None)
    serve = None
    if host:
        ns = {"__name__": "xin_fork_host"}
        with open(host, "rb") as f:
            exec(compile(f.read(), host, "exec"), ns)
        serve = ns["serve"]
    for p in preludes:
        run(p, [p])
    if serve is not None:
        rest = serve()  # returns in a forked child: [body, *args]
    if not rest:
        raise SystemExit("xin: no script to run after the prelude")
    run(rest[0], rest)


globals().pop("_xin_run")(globals())
"#;

fn heredoc(out: &mut String, path: &str, text: &str) {
    let mut text = text.to_owned();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let delim = format!("XIN_{}", &Digest::of(text.as_bytes()).to_hex()[..12]);
    out.push_str(&format!("cat > {path} <<'{delim}'\n{text}{delim}\n"));
}

impl Fork {
    /// The job's script: what `drv.script` must be. With `body: false`, the host's: the same,
    /// without the body and its arguments.
    pub fn script(&self, body: bool) -> String {
        let mut out = String::new();
        heredoc(&mut out, RUNNER_PATH, RUNNER);
        let mut argv = vec![RUNNER_PATH.to_owned()];
        for (i, p) in self.prelude.iter().enumerate() {
            match p {
                Part::Text(t) => {
                    let path = format!("/tmp/xin-prelude-{}.py", i + 1);
                    heredoc(&mut out, &path, t);
                    argv.push(path);
                }
                Part::File(f) => argv.push(f.clone()),
            }
        }
        argv.push("--".into());
        if body {
            match &self.body {
                Part::Text(t) => {
                    heredoc(&mut out, "/tmp/xin-script.py", t);
                    argv.push("/tmp/xin-script.py".into());
                }
                Part::File(f) => argv.push(f.clone()),
            }
            if self.args {
                argv.push("\"$@\"".into());
            }
        }
        out.push_str(&format!("exec {} {}\n", self.interpreter, argv.join(" ")));
        out
    }
}

#[derive(Serialize)]
struct HostRecipe<'a> {
    v: u32,
    kind: &'a str,
    platform: &'a str,
    sandbox: &'a str,
    base: &'a Ref,
    builder: Builder,
    inputs: &'a BTreeMap<String, Input>,
    path: &'a [String],
    cpus: usize,
    #[serde(skip_serializing_if = "is_true")]
    list_env: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu: Option<Model>,
}

/// A fork host (D-91): what its prelude sees, as a job without outputs, and the CPU count its
/// thread pools are sized for. Its recipe (`kind: fork-host`, in `d/`) is its identity:
/// the jobs it serves differ only in what is their own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSpec {
    /// The host's id (`meta.fork.host`): for people; not part of the identity.
    pub id: String,
    /// The host's sandbox and script: the job's base, the script without the body, the
    /// prelude's inputs (with the `path` entries) and variables.
    pub job: BuildJob,
    pub cpus: usize,
}

impl HostSpec {
    /// The host of `job`, which `fork` describes, run with `cpus` CPUs.
    pub fn of(job: &BuildJob, fork: &Fork, cpus: usize) -> HostSpec {
        let mine = |n: &String| fork.inputs.contains(n) || job.path.contains(n);
        let inputs = job
            .inputs
            .iter()
            .filter(|(n, _)| mine(n))
            .map(|(n, i)| (n.clone(), i.clone()))
            .collect();
        let env: BTreeMap<_, _> = job
            .env
            .iter()
            .filter(|(k, _)| fork.env.contains(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        // The job's script without the body, and without the job's arguments (D-134).
        let argv = crate::exec::SCRIPT_PREFIX
            .iter()
            .map(|p| p.to_vec())
            .chain([fork.script(false).into_bytes()])
            .collect();
        HostSpec {
            id: fork.host.clone(),
            job: BuildJob {
                base: job.base.clone(),
                argv,
                env,
                inputs,
                path: job.path.clone(),
                outputs: vec![],
                salt: String::new(),
                list_env: job.list_env,
                kind: crate::exec::JobKind::Build,
                secrets: Default::default(),
                cpu: job.cpu,
            },
            cpus,
        }
    }

    /// The identity record: `{v, kind: "fork-host", platform, sandbox, base, builder: {argv,
    /// env}, inputs, path, cpus}` (and `list_env: false` and `cpu` when so, as in a build's).
    pub fn recipe(&self) -> Value {
        let j = &self.job;
        to_value(&HostRecipe {
            v: 1,
            kind: "fork-host",
            platform: PLATFORM,
            sandbox: bwrap::PROFILE,
            base: &j.base,
            builder: j.builder(),
            inputs: &j.inputs,
            path: &j.path,
            cpus: self.cpus,
            list_env: j.list_env,
            cpu: j.cpu,
        })
        .expect("a recipe is plain data")
    }

    /// The host's identity: the hash of its recipe.
    pub fn identity(&self) -> Ih {
        self.recipe().encode_with_id::<Ih>().1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{Input, Ref};
    use xin_store::Oh;

    /// A message arrives with its descriptors, after each other in order; then the end.
    #[test]
    fn messages_with_descriptors() {
        use std::io::{Seek, Write};
        use std::os::fd::{AsFd, FromRawFd};
        let (mut xin, host) = Conn::pair().unwrap();
        let files: Vec<std::fs::File> = ["one", "two", "three"]
            .iter()
            .map(|text| {
                let mut f = tempfile::tempfile().unwrap();
                f.write_all(text.as_bytes()).unwrap();
                f.rewind().unwrap();
                f
            })
            .collect();
        let fds: Vec<BorrowedFd> = files.iter().map(|f| f.as_fd()).collect();
        let long = Value::str("x".repeat(10_000));
        xin.send(&long, &fds).unwrap();
        xin.send(&Value::Int(2), &[]).unwrap();

        // The first bytes, as the host reads them: with recvmsg(2).
        let mut head = [0u8; 8];
        let mut control = [0u64; 16];
        let mut iov = libc::iovec {
            iov_base: head.as_mut_ptr().cast(),
            iov_len: head.len(),
        };
        // SAFETY: `hdr` points at live buffers; the descriptors received are ours.
        let got: Vec<String> = unsafe {
            let mut hdr: libc::msghdr = std::mem::zeroed();
            hdr.msg_iov = &mut iov;
            hdr.msg_iovlen = 1;
            hdr.msg_control = control.as_mut_ptr().cast();
            hdr.msg_controllen = std::mem::size_of_val(&control) as _;
            assert_eq!(libc::recvmsg(host.as_raw_fd(), &mut hdr, 0), 8);
            assert_eq!(hdr.msg_flags & libc::MSG_CTRUNC, 0);
            let c = libc::CMSG_FIRSTHDR(&hdr);
            assert_eq!((*c).cmsg_type, libc::SCM_RIGHTS);
            assert_eq!((*c).cmsg_len as u32, libc::CMSG_LEN(3 * 4));
            let data = libc::CMSG_DATA(c).cast::<RawFd>();
            (0..3)
                .map(|i| std::fs::File::from_raw_fd(data.add(i).read_unaligned()))
                .map(|f| std::io::read_to_string(f).unwrap())
                .collect()
        };
        assert_eq!(got, ["one", "two", "three"]);
        let mut host = Conn { sock: host.into() };
        let mut body = vec![0u8; u64::from_le_bytes(head) as usize];
        host.sock.read_exact(&mut body).unwrap();
        assert_eq!(Value::decode_lenient(&body).unwrap(), long);
        assert_eq!(host.recv().unwrap(), Some(Value::Int(2)));
        // And back; closed, both see the end.
        host.send(&Value::Int(3), &[]).unwrap();
        assert_eq!(xin.recv().unwrap(), Some(Value::Int(3)));
        xin.shutdown().unwrap();
        assert_eq!(host.recv().unwrap(), None);
        assert_eq!(xin.recv().unwrap(), None);
        assert!(host.send(&Value::Int(4), &[]).is_err());
        // Another failure than the end is an error.
        let (mut open, _host) = Conn::pair().unwrap();
        open.sock.set_nonblocking(true).unwrap();
        assert_eq!(open.recv().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }

    fn fork() -> Fork {
        Fork {
            host: "align/prelude".into(),
            lang: "python".into(),
            interpreter: "$in_python/bin/python3".into(),
            prelude: vec![
                Part::Text("import json\n".into()),
                Part::File("$in_lib".into()),
            ],
            body: Part::Text("print(json.dumps(1))".into()),
            args: true,
            inputs: vec!["lib".into(), "python".into()],
            env: vec![],
        }
    }

    #[test]
    fn script_and_host_script() {
        let s = fork().script(true);
        assert!(s.starts_with("cat > /tmp/xin-run.py <<'XIN_"), "{s}");
        assert!(s.contains("cat > /tmp/xin-prelude-1.py <<'XIN_"), "{s}");
        assert!(s.contains("print(json.dumps(1))\nXIN_"), "{s}");
        assert!(
            s.ends_with("exec $in_python/bin/python3 /tmp/xin-run.py /tmp/xin-prelude-1.py $in_lib -- /tmp/xin-script.py \"$@\"\n"),
            "{s}"
        );
        let h = fork().script(false);
        assert!(!h.contains("xin-script.py"), "{h}");
        assert!(
            h.ends_with(
                "exec $in_python/bin/python3 /tmp/xin-run.py /tmp/xin-prelude-1.py $in_lib --\n"
            ),
            "{h}"
        );
        // The host's script is the job's, without the body.
        let body_at = s.find("cat > /tmp/xin-script.py").unwrap();
        assert!(h.starts_with(&s[..body_at]));
    }

    #[test]
    fn runner_frames_are_named_by_its_path() {
        assert!(RUNNER.contains(&format!("== {RUNNER_PATH:?}")));
    }

    fn job(f: &Fork, reads: u8, x: &str) -> BuildJob {
        let oh = |b: u8| Ref::Object(Oh::new(Digest([b; 32])));
        BuildJob {
            base: oh(1),
            argv: vec![
                b"/bin/sh".to_vec(),
                b"-c".to_vec(),
                f.script(true).into_bytes(),
            ],
            env: BTreeMap::from([
                ("p_x".to_owned(), x.as_bytes().to_vec()),
                ("p_n".to_owned(), b"4".to_vec()),
            ]),
            inputs: BTreeMap::from([
                ("python".to_owned(), Input::One(oh(2))),
                ("lib".to_owned(), Input::One(oh(3))),
                ("reads".to_owned(), Input::One(oh(reads))),
            ]),
            path: vec!["python".into()],
            outputs: vec!["out".into()],
            salt: String::new(),
            list_env: true,
            kind: crate::exec::JobKind::Build,
            secrets: Default::default(),
            cpu: None,
        }
    }

    /// Jobs that differ in what is their own (body, its inputs and variables) share a host;
    /// the prelude's inputs and variables, and the CPU count, make another one.
    #[test]
    fn host_identity() {
        let mut f = fork();
        f.env = vec!["p_n".into()];
        let a = HostSpec::of(&job(&f, 4, "a"), &f, 2);
        let mut g = f.clone();
        g.body = Part::Text("print(2)".into());
        g.args = false;
        let b = HostSpec::of(&job(&g, 5, "b"), &g, 2);
        assert_eq!(a.identity(), b.identity());
        assert_eq!(a.job.inputs.keys().collect::<Vec<_>>(), ["lib", "python"]);
        assert_eq!(a.job.env.keys().collect::<Vec<_>>(), ["p_n"]);
        assert!(!String::from_utf8_lossy(a.job.argv.last().unwrap()).contains("xin-script.py"));
        assert_ne!(
            a.identity(),
            HostSpec::of(&job(&f, 4, "a"), &f, 4).identity(),
            "CPU count"
        );
        let mut j = job(&f, 4, "a");
        j.cpu = Some(Model::Zen3);
        let shown = HostSpec::of(&j, &f, 2);
        assert_eq!(shown.job.cpu, Some(Model::Zen3));
        assert_ne!(a.identity(), shown.identity(), "the CPU it names");
        let mut j = job(&f, 4, "a");
        j.env.insert("p_n".into(), b"5".to_vec());
        assert_ne!(
            a.identity(),
            HostSpec::of(&j, &f, 2).identity(),
            "a prelude variable"
        );
        let mut j = job(&f, 4, "a");
        j.inputs.insert(
            "lib".into(),
            Input::One(Ref::Object(Oh::new(Digest([9; 32])))),
        );
        assert_ne!(
            a.identity(),
            HostSpec::of(&j, &f, 2).identity(),
            "a prelude input"
        );
        assert!(matches!(a.recipe(), Value::Object(m) if m["kind"] == Value::str("fork-host")));
    }

    /// The server in a real Python, outside the sandbox: it says it is ready after the
    /// prelude; a thread the prelude leaves running makes the host unsafe, unless a fork
    /// handler stops it (as OpenBLAS does).
    #[test]
    fn server_guards_against_threads() {
        use std::os::unix::process::CommandExt;
        let Some(python) = std::env::var_os("PYO3_PYTHON") else {
            eprintln!("server_guards_against_threads: skipped (needs PYO3_PYTHON)");
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let p = tmp.path().join(name);
            fs_err::write(&p, text).unwrap();
            p
        };
        let runner = file("run.py", RUNNER);
        let server = file("server.py", SERVER);
        let host = |prelude: &str| {
            let prelude = file("prelude.py", prelude);
            let (conn, theirs) = Conn::pair().unwrap();
            let mut cmd = std::process::Command::new(&python);
            cmd.arg(&runner)
                .arg(&prelude)
                .arg("--")
                .env(HOST_VAR, &server);
            let fd = theirs.as_raw_fd();
            // SAFETY: dup2(2) only.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::dup2(fd, HOST_FD) < 0 {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                });
            }
            let child = cmd.spawn().unwrap();
            drop(theirs);
            (conn, child)
        };
        let t = |m: &Value| match m {
            Value::Object(o) => o["t"].clone(),
            _ => Value::Null,
        };

        let (mut conn, mut child) = host("import json\nX = 1\n");
        assert_eq!(t(&conn.recv().unwrap().unwrap()), Value::str("ready"));
        drop(conn);
        assert!(child.wait().unwrap().success());

        let worker = "import threading, time\nthreading.Thread(target=time.sleep, args=(60,), name='worker', daemon=True).start()\n";
        let (mut conn, mut child) = host(worker);
        let m = conn.recv().unwrap().unwrap();
        assert_eq!(t(&m), Value::str("unsafe"), "{m:?}");
        assert!(format!("{m:?}").contains("worker"), "{m:?}");
        assert_eq!(child.wait().unwrap().code(), Some(3));

        let stopped_at_fork = "import os, threading\nstop = threading.Event()\nt = threading.Thread(target=stop.wait, name='pool')\nt.start()\n\
            def quiesce():\n    stop.set()\n    t.join()\nos.register_at_fork(before=quiesce)\n";
        let (mut conn, mut child) = host(stopped_at_fork);
        assert_eq!(t(&conn.recv().unwrap().unwrap()), Value::str("ready"));
        drop(conn);
        assert!(child.wait().unwrap().success());
    }
}
