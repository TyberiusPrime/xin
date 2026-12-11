//! Fork hosts (design doc D-91): the script of a job with a prelude, and its runner.
//!
//! A job with a prelude is a shell script (D-58) that writes its parts to `/tmp` and executes
//! xin's runner: the prelude parts in order, then `fork_point`, then the body, all in
//! `__main__`'s globals. Cold, the fork point does nothing. In a host it serves, and returns
//! only in a forked child that is set up for its job. The script is rendered here, from the
//! parts, both for the program (which writes it into the graph) and for the executor (which
//! renders the host's script, and checks that `meta.fork` describes `drv.script`).

use std::collections::BTreeMap;

use xin_store::{Digest, HashKind, Id, Value};

use crate::bwrap;
use crate::exec::{BuildJob, PLATFORM};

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
    /// The body's arguments, shell text (`$in_reads out.txt`), maybe empty.
    pub args: String,
    /// The inputs and environment variables that are the prelude's (the rest are the body's).
    pub inputs: Vec<String>,
    pub env: Vec<String>,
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
            if !self.args.trim().is_empty() {
                argv.push(self.args.trim().to_owned());
            }
        }
        out.push_str(&format!("exec {} {}\n", self.interpreter, argv.join(" ")));
        out
    }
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
        let inputs = job.inputs.iter().filter(|(n, _)| mine(n)).map(|(n, i)| (n.clone(), i.clone())).collect();
        let env: BTreeMap<_, _> = job.env.iter().filter(|(k, _)| fork.env.contains(k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let mut argv = job.argv.clone();
        if let Some(script) = argv.last_mut() {
            *script = fork.script(false).into_bytes();
        }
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
                net: false,
            },
            cpus,
        }
    }

    /// The identity record: `{v, kind: "fork-host", platform, sandbox, base, builder: {argv,
    /// env}, inputs, path, cpus}` (and `list_env: false` when so, as in a build's).
    pub fn recipe(&self) -> Value {
        let j = &self.job;
        let mut m = BTreeMap::from([
            ("v".to_owned(), Value::Int(1)),
            ("kind".to_owned(), Value::str("fork-host")),
            ("platform".to_owned(), Value::str(PLATFORM)),
            ("sandbox".to_owned(), Value::str(bwrap::PROFILE)),
            ("base".to_owned(), j.base.to_value()),
            (
                "builder".to_owned(),
                Value::object([
                    ("argv", Value::Array(j.argv.iter().map(|a| Value::bytes(a)).collect())),
                    ("env", Value::object(j.env.iter().map(|(k, v)| (k.clone(), Value::bytes(v))))),
                ]),
            ),
            ("inputs".to_owned(), Value::object(j.inputs.iter().map(|(k, v)| (k.clone(), v.to_value())))),
            ("path".to_owned(), Value::Array(j.path.iter().map(Value::str).collect())),
            ("cpus".to_owned(), Value::Int(self.cpus as i64)),
        ]);
        if !j.list_env {
            m.insert("list_env".into(), Value::Bool(false));
        }
        Value::Object(m)
    }

    /// The host's identity: the hash of its recipe.
    pub fn identity(&self) -> Id {
        self.recipe().encode_with_id(HashKind::Ih).1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{Input, Ref};

    fn fork() -> Fork {
        Fork {
            host: "align/prelude".into(),
            lang: "python".into(),
            interpreter: "$in_python/bin/python3".into(),
            prelude: vec![Part::Text("import json\n".into()), Part::File("$in_lib".into())],
            body: Part::Text("print(json.dumps(1))".into()),
            args: " $in_reads out.txt".into(),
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
            s.ends_with("exec $in_python/bin/python3 /tmp/xin-run.py /tmp/xin-prelude-1.py $in_lib -- /tmp/xin-script.py $in_reads out.txt\n"),
            "{s}"
        );
        let h = fork().script(false);
        assert!(!h.contains("xin-script.py"), "{h}");
        assert!(h.ends_with("exec $in_python/bin/python3 /tmp/xin-run.py /tmp/xin-prelude-1.py $in_lib --\n"), "{h}");
        // The host's script is the job's, without the body.
        let body_at = s.find("cat > /tmp/xin-script.py").unwrap();
        assert!(h.starts_with(&s[..body_at]));
    }

    #[test]
    fn runner_frames_are_named_by_its_path() {
        assert!(RUNNER.contains(&format!("== {RUNNER_PATH:?}")));
    }

    fn job(f: &Fork, reads: u8, x: &str) -> BuildJob {
        let oh = |b: u8| Ref::Object(Id::new(HashKind::Oh, Digest([b; 32])));
        BuildJob {
            base: oh(1),
            argv: vec![b"/bin/sh".to_vec(), b"-c".to_vec(), f.script(true).into_bytes()],
            env: BTreeMap::from([("p_x".to_owned(), x.as_bytes().to_vec()), ("p_n".to_owned(), b"4".to_vec())]),
            inputs: BTreeMap::from([("python".to_owned(), Input::One(oh(2))), ("lib".to_owned(), Input::One(oh(3))), ("reads".to_owned(), Input::One(oh(reads)))]),
            path: vec!["python".into()],
            outputs: vec!["out".into()],
            salt: String::new(),
            list_env: true,
            net: false,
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
        g.args = "$in_reads other.txt".into();
        let b = HostSpec::of(&job(&g, 5, "b"), &g, 2);
        assert_eq!(a.identity(), b.identity());
        assert_eq!(a.job.inputs.keys().collect::<Vec<_>>(), ["lib", "python"]);
        assert_eq!(a.job.env.keys().collect::<Vec<_>>(), ["p_n"]);
        assert!(!String::from_utf8_lossy(a.job.argv.last().unwrap()).contains("xin-script.py"));
        assert_ne!(a.identity(), HostSpec::of(&job(&f, 4, "a"), &f, 4).identity(), "CPU count");
        let mut j = job(&f, 4, "a");
        j.env.insert("p_n".into(), b"5".to_vec());
        assert_ne!(a.identity(), HostSpec::of(&j, &f, 2).identity(), "a prelude variable");
        let mut j = job(&f, 4, "a");
        j.inputs.insert("lib".into(), Input::One(Ref::Object(Id::new(HashKind::Oh, Digest([9; 32])))));
        assert_ne!(a.identity(), HostSpec::of(&j, &f, 2).identity(), "a prelude input");
        assert!(matches!(a.recipe(), Value::Object(m) if m["kind"] == Value::str("fork-host")));
    }
}
