//! Building tools again from their archives alone (D-195): `xin store nix verify --rebuild`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use xin_store::nar::nar_hash;
use xin_store::{NixPath, Pass, Report, Store, StoreError};

use super::archive::fixed_output;
use super::offline::Offline;
use super::{NixError, Result, restore, run};

/// How much of a failed build's output its error has.
const TAIL_LINES: usize = 30;

/// What came of building a pinned path again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rebuilt {
    /// Nothing builds it: a source, a written file, a download.
    Nothing,
    /// It builds. `differs`: those of its runtime closure, itself included, that came out
    /// other than archived: their builds aren't reproducible, or use one that isn't.
    Built { differs: Vec<NixPath> },
    /// It doesn't build; the end of Nix's output.
    Failed(String),
}

/// The caller's side of a build, which can take hours.
pub struct Watch<'a> {
    /// A derivation is being built: how many were started, of how many.
    pub building: &'a (dyn Fn(usize, usize, &NixPath) + Sync),
    /// Stop when it is set; the build counts as failed.
    pub interrupt: &'a AtomicBool,
}

/// What was built so far; tools share most of their build graphs.
#[derive(Default)]
pub struct Rebuilds {
    /// Derivations started.
    started: BTreeSet<NixPath>,
    /// Those that will have been, when the current tool is done.
    planned: BTreeSet<NixPath>,
    /// Is a path as it was archived?
    same: BTreeMap<NixPath, bool>,
}

impl Rebuilds {
    /// Build the pinned path `p` again in `off`, where its node was evaluated and gave the archived
    /// derivation ([`verify`](super::archive::verify) found nothing wrong).
    pub fn rebuild(
        &mut self,
        store: &Store,
        p: &NixPath,
        off: &Offline,
        watch: &Watch,
    ) -> Result<Rebuilt> {
        let Some(drv) = store.nix_archive(p).pass()?.and_then(|a| a.drv) else {
            return Ok(Rebuilt::Nothing);
        };
        let refs = |p: &NixPath| {
            Ok::<_, Report<StoreError>>(store.nix_import(p)?.map_or(vec![], |r| r.refs))
        };
        let drvs = |p: &NixPath| {
            let mut r = refs(p)?;
            r.retain(NixPath::is_drv);
            Ok::<_, Report<StoreError>>(r)
        };
        let graph = xin_store::walk::reach([drv.clone()], drvs).pass()?;
        let graph: Vec<NixPath> = graph.into_iter().collect();
        let fods = fixed_output(&|| off.nix(), &graph)?;
        if fods.contains(&drv) {
            return Ok(Rebuilt::Nothing);
        }
        // Downloads are there, so what made them (curl, …) isn't built.
        let needed = xin_store::walk::reach([drv.clone()], |d| {
            if fods.contains(d) {
                Ok(vec![])
            } else {
                drvs(d)
            }
        })
        .pass()?;
        let (fods, builds): (Vec<NixPath>, Vec<NixPath>) =
            needed.into_iter().partition(|d| fods.contains(d));
        self.planned.extend(builds);
        if !fods.is_empty() {
            let mut cmd = off.nix_store();
            cmd.args(["--query", "--outputs"])
                .args(fods.iter().map(NixPath::as_str));
            let mut outs = run::paths(&mut cmd)?;
            outs.retain(|p| !off.has(p));
            restore::put_downloads(store, &outs, off.dir())?;
        }

        let planned = self.planned.len();
        let started = &mut self.started;
        let built = watched(&mut off.realise(&drv), watch.interrupt, &mut |d| {
            if started.insert(d.clone()) {
                (watch.building)(started.len(), planned, &d);
            }
        })?;
        if let Err(why) = built {
            return Ok(Rebuilt::Failed(why));
        }
        if !off.has(p) {
            return Ok(Rebuilt::Failed(format!("{drv} doesn't make {p}")));
        }
        let mut differs = Vec::new();
        for q in xin_store::walk::reach([p.clone()], refs).pass()? {
            if !self.is_same(store, &q, off)? {
                differs.push(q);
            }
        }
        Ok(Rebuilt::Built { differs })
    }

    /// Is `p`, if it was made in `off`, what is archived?
    fn is_same(&mut self, store: &Store, p: &NixPath, off: &Offline) -> Result<bool> {
        if let Some(same) = self.same.get(p) {
            return Ok(*same);
        }
        let at = off.on_disk(p);
        let same = match store.nix_import(p).pass()? {
            Some(rec) if off.has(p) => {
                nar_hash(&at).map_err(|source| NixError::Spawn {
                    cmd: "hashing what was built".to_owned(),
                    source,
                })? == rec.nar_hash
            }
            // The archived build refers to it and this one doesn't, so what refers to it differs.
            _ => return Ok(true),
        };
        self.same.insert(p.clone(), same);
        Ok(same)
    }
}

/// Run `cmd`, a `nix-store --realise`, and tell `building` of each derivation as Nix does. An
/// inner error, the end of its output: it failed, or was stopped by `interrupt`.
fn watched(
    cmd: &mut Command,
    interrupt: &AtomicBool,
    building: &mut (dyn FnMut(NixPath) + Send),
) -> Result<std::result::Result<(), String>> {
    let failed = |cmd: &Command| {
        let cmd = run::describe(cmd);
        move |source| Report::new(NixError::Spawn { cmd, source })
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed(cmd))?;
    let err = child.stderr.take().expect("piped");
    let (status, tail) = std::thread::scope(|s| {
        let reader = s.spawn(move || {
            let mut tail = VecDeque::new();
            // A build's output needn't be UTF-8.
            for line in BufReader::new(err).split(b'\n').map_while(|l| l.ok()) {
                let line = String::from_utf8_lossy(&line).into_owned();
                if let Some(d) = line
                    .strip_prefix("building '")
                    .and_then(|l| NixPath::new(l.split('\'').next()?).ok())
                {
                    building(d);
                }
                if tail.len() == TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
            tail
        });
        let status = loop {
            if interrupt.load(Ordering::SeqCst) {
                // bwrap's end is the end of all inside.
                let _ = child.kill();
                break child.wait();
            }
            match child.try_wait() {
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Ok(Some(s)) => break Ok(s),
                Err(e) => break Err(e),
            }
        };
        (status, reader.join().expect("the reader doesn't panic"))
    });
    Ok(if status.map_err(failed(cmd))?.success() {
        Ok(())
    } else {
        Err(Vec::from(tail).join("\n"))
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_build_is_watched() {
        let run = |script: &str, interrupt: bool| {
            let mut seen = Vec::new();
            let r = watched(
                Command::new("sh").args(["-c", script]),
                &AtomicBool::new(interrupt),
                &mut |d| seen.push(d.name().to_owned()),
            )
            .unwrap();
            (r, seen)
        };
        let drv = "/nix/store/00000000000000000000000000000000-x.drv";
        let say = format!("echo \"building '{drv}'...\" >&2");
        assert_eq!(run(&say, false), (Ok(()), vec!["x.drv".to_owned()]));
        let (r, seen) = run(
            &format!("{say}; i=0; while [ $i -lt 99 ]; do echo $i >&2; i=$((i+1)); done; exit 1"),
            false,
        );
        let why = r.unwrap_err();
        assert!(why.starts_with("69\n") && why.ends_with("\n98"), "{why}");
        assert_eq!(seen.len(), 1);
        let start = Instant::now();
        assert!(run("exec sleep 60", true).0.is_err());
        assert!(start.elapsed() < Duration::from_secs(30));
    }
}
