//! Scenarios: a small language for simulated evaluations (resolution spec, Part IV). A
//! scenario is a graph of build and fetch nodes over a literal base, and steps that set up
//! the world,
//! evaluate, and say what must come out. It runs once per seed, each time in a fresh world;
//! every evaluation is checked against the spec's properties ([`super::check`]).
//!
//! One step per line; `#` starts a comment.
//!
//! ```text
//! seeds 20                      # run under seeds 0..20 (default 10)
//! confluent                     # every seed must give the same results
//! node a                        # a build node; its script is its id
//! node b <- a                   # b's input `a` is a's output
//! node e <- a ephemeral         # D-115
//! node p <- a in shared         # placed in the attached store `shared` (D-43)
//! fetch f                       # a fetch node: a `file://` URL in the world's upstream
//!                               # folder, pinned in the lock when first fetched
//! node c <- f                   # builds take fetches as inputs
//! upstream f changes            # f's URL serves other content (also: gone, back)
//! job b refs a                  # b's outputs refer to its input `a` (closures)
//! job c fails                   # also: ok, differs, fixed <text>; `refs` after any
//! remote lab                    # a remote, asked after the others
//! attach shared                 # an attached store
//! attach shelf readonly         # …that we can't write to
//! fill lab                      # evaluate the graph into lab's store (as if built there)
//! trash c                       # remove c's outputs from the project store, as GC
//!                               # would (not one that another object refers to); a
//!                               # node without outputs yet: nothing (so for `fail`)
//! trash c in lab                # …from lab's store
//! down lab 0                    # lab is down for its lookup 0 (counted from 0)
//! down lab from 2               # …from its lookup 2 on
//! fail lab c 2                  # the first 2 downloads of c's outputs from lab fail
//! change b                      # b's script changes (a new recipe) from now on; a
//!                               # fetch's URL changes (new content, not pinned yet)
//! version after 3 change c      # the next run gets a new version after 3 tasks ended
//! version after 3 hold c        # …or an extern in c's place from then on (D-208; `hold` with
//!                               # no ids: none any more)
//! run                           # evaluate everything (or: run c d — those targets)
//! expect c cached from lab      # state (`Status::state`), and where from (`here`: none)
//! expect e built again          # made again for a job that needed it (D-115)
//! expect d failed its input     # failed, the reason containing the rest of the line
//! expect ok                     # every node succeeded (`expect not ok`: one didn't)
//! expect runs 2                 # builds the last run ran
//! expect downloads lab 1        # objects downloaded from lab in the last run
//! expect fetches 1              # fetches downloaded from upstream in the last run
//! expect p in shared            # the store p's bytes are in, as snapshots record it
//!                               # (`home`: the project store)
//! expect soft lab a b           # the jobs that missed while lab was down
//! expect unplaced shelf p       # the jobs whose bytes couldn't go into the store they are
//!                               # placed in (it can't be written to)
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use xin_store::Oh;

use super::{Behaviour, Job, Outcomes, World, check, results};
use crate::eval::{Script, Status, Version};
use crate::{Graph, parse};

/// A scenario that doesn't parse, or a run that went wrong: where, and what.
#[derive(Debug)]
pub struct ScenarioError {
    pub seed: Option<u64>,
    pub line: Option<usize>,
    pub what: String,
}

impl fmt::Display for ScenarioError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if let Some(s) = self.seed {
            write!(f, "seed {s}, ")?;
        }
        if let Some(l) = self.line {
            write!(f, "line {l}: ")?;
        }
        f.write_str(&self.what)
    }
}

impl std::error::Error for ScenarioError {}

fn err(line: usize, what: impl Into<String>) -> ScenarioError {
    ScenarioError {
        seed: None,
        line: Some(line),
        what: what.into(),
    }
}

struct NodeDef {
    id: String,
    inputs: Vec<String>,
    ephemeral: bool,
    fetch: bool,
    /// The attached store it is placed in (D-43).
    store: Option<String>,
}

/// What a fetch's URL serves from now on.
#[derive(Clone, Copy)]
enum Upstream {
    Changes,
    Gone,
    Back,
}

enum Expect {
    State {
        id: String,
        state: String,
        from: Option<Option<String>>,
        again: bool,
    },
    Failed {
        id: String,
        text: String,
    },
    Ok(bool),
    Runs(usize),
    Fetches(usize),
    In {
        id: String,
        store: Option<String>,
    },
    Downloads {
        remote: String,
        n: usize,
    },
    Soft {
        remote: String,
        ids: Vec<String>,
    },
    Unplaced {
        store: String,
        ids: Vec<String>,
    },
}

enum Step {
    Job {
        id: String,
        job: Job,
    },
    Remote(String),
    Attach(String, bool),
    Fill(String),
    Trash {
        id: String,
        store: Option<String>,
    },
    Down {
        remote: String,
        at: usize,
    },
    DownFrom {
        remote: String,
        from: usize,
    },
    Fail {
        remote: String,
        id: String,
        times: usize,
    },
    Change(Vec<String>),
    Upstream {
        id: String,
        what: Upstream,
    },
    Version {
        after: usize,
        change: Vec<String>,
        /// The jobs held from then on, if that changes.
        hold: Option<Vec<String>>,
    },
    Run(Option<Vec<String>>),
    Expect(Expect),
}

/// A parsed scenario (see the module docs).
pub struct Scenario {
    pub seeds: u64,
    pub confluent: bool,
    nodes: Vec<NodeDef>,
    steps: Vec<(usize, Step)>,
}

fn words(line: &str) -> Vec<&str> {
    line.split('#')
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect()
}

fn number(n: usize, w: Option<&&str>) -> Result<usize, ScenarioError> {
    w.and_then(|w| w.parse().ok())
        .ok_or_else(|| err(n, "expected a number"))
}

fn ids(w: &[&str]) -> Vec<String> {
    w.iter().map(|s| (*s).to_owned()).collect()
}

/// `change a b` at the end of a step: the ids.
fn change_list(n: usize, w: &[&str]) -> Result<Vec<String>, ScenarioError> {
    match w {
        [] => Ok(vec![]),
        ["change", rest @ ..] if !rest.is_empty() => Ok(ids(rest)),
        _ => Err(err(n, "expected `change <ids>`")),
    }
}

impl Scenario {
    pub fn parse(text: &str) -> Result<Scenario, ScenarioError> {
        let mut s = Scenario {
            seeds: 10,
            confluent: false,
            nodes: vec![],
            steps: vec![],
        };
        for (i, line) in text.lines().enumerate() {
            let n = i + 1;
            let w = words(line);
            let step = match w.as_slice() {
                [] => continue,
                ["seeds", k] => {
                    s.seeds = k.parse().map_err(|_| err(n, "expected a number"))?;
                    continue;
                }
                ["confluent"] => {
                    s.confluent = true;
                    continue;
                }
                ["node", id, rest @ ..] => {
                    let (rest, store) = match rest {
                        [r @ .., "in", st] => (r, Some((*st).to_owned())),
                        r => (r, None),
                    };
                    let (inputs, ephemeral) = match rest {
                        [] => (vec![], false),
                        ["ephemeral"] => (vec![], true),
                        ["<-", ins @ ..] => match ins {
                            [ins @ .., "ephemeral"] => (ids(ins), true),
                            ins => (ids(ins), false),
                        },
                        _ => {
                            return Err(err(
                                n,
                                "expected `node <id> [<- <inputs>] [ephemeral] [in <store>]`",
                            ));
                        }
                    };
                    s.nodes.push(NodeDef {
                        id: (*id).to_owned(),
                        inputs,
                        ephemeral,
                        fetch: false,
                        store,
                    });
                    continue;
                }
                ["fetch", id] => {
                    s.nodes.push(NodeDef {
                        id: (*id).to_owned(),
                        inputs: vec![],
                        ephemeral: false,
                        fetch: true,
                        store: None,
                    });
                    continue;
                }
                ["upstream", id, what] => Step::Upstream {
                    id: (*id).to_owned(),
                    what: match *what {
                        "changes" => Upstream::Changes,
                        "gone" => Upstream::Gone,
                        "back" => Upstream::Back,
                        _ => return Err(err(n, "expected `upstream <id> changes|gone|back`")),
                    },
                },
                ["job", id, rest @ ..] => {
                    let (behaviour, rest) = match rest {
                        ["ok", r @ ..] => (Behaviour::Ok, r),
                        ["fails", r @ ..] => (Behaviour::Fails, r),
                        ["differs", r @ ..] => (Behaviour::Differs, r),
                        ["fixed", text, r @ ..] => (Behaviour::Fixed((*text).to_owned()), r),
                        r => (Behaviour::Ok, r),
                    };
                    let refs = match rest {
                        [] => vec![],
                        ["refs", r @ ..] => ids(r),
                        _ => {
                            return Err(err(
                                n,
                                "expected `job <id> [ok|fails|differs|fixed <text>] [refs <inputs>]`",
                            ));
                        }
                    };
                    Step::Job {
                        id: (*id).to_owned(),
                        job: Job { behaviour, refs },
                    }
                }
                ["remote", name] => Step::Remote((*name).to_owned()),
                ["attach", name] => Step::Attach((*name).to_owned(), false),
                ["attach", name, "readonly"] => Step::Attach((*name).to_owned(), true),
                ["fill", name] => Step::Fill((*name).to_owned()),
                ["trash", id] => Step::Trash {
                    id: (*id).to_owned(),
                    store: None,
                },
                ["trash", id, "in", store] => Step::Trash {
                    id: (*id).to_owned(),
                    store: Some((*store).to_owned()),
                },
                ["down", remote, "from", k] => Step::DownFrom {
                    remote: (*remote).to_owned(),
                    from: number(n, Some(k))?,
                },
                ["down", remote, k] => Step::Down {
                    remote: (*remote).to_owned(),
                    at: number(n, Some(k))?,
                },
                ["fail", remote, id, rest @ ..] => Step::Fail {
                    remote: (*remote).to_owned(),
                    id: (*id).to_owned(),
                    times: if rest.is_empty() {
                        1
                    } else {
                        number(n, rest.first())?
                    },
                },
                ["change", rest @ ..] if !rest.is_empty() => Step::Change(ids(rest)),
                ["version", "after", k, "hold", rest @ ..] => Step::Version {
                    after: number(n, Some(k))?,
                    change: vec![],
                    hold: Some(ids(rest)),
                },
                ["version", "after", k, rest @ ..] => Step::Version {
                    after: number(n, Some(k))?,
                    change: change_list(n, rest)?,
                    hold: None,
                },
                ["run"] => Step::Run(None),
                ["run", targets @ ..] => Step::Run(Some(ids(targets))),
                ["expect", "ok"] => Step::Expect(Expect::Ok(true)),
                ["expect", "not", "ok"] => Step::Expect(Expect::Ok(false)),
                ["expect", "runs", k] => Step::Expect(Expect::Runs(number(n, Some(k))?)),
                ["expect", "fetches", k] => Step::Expect(Expect::Fetches(number(n, Some(k))?)),
                ["expect", "downloads", remote, k] => Step::Expect(Expect::Downloads {
                    remote: (*remote).to_owned(),
                    n: number(n, Some(k))?,
                }),
                ["expect", "unplaced", store, rest @ ..] => Step::Expect(Expect::Unplaced {
                    store: (*store).to_owned(),
                    ids: ids(rest),
                }),
                ["expect", "soft", remote, rest @ ..] => Step::Expect(Expect::Soft {
                    remote: (*remote).to_owned(),
                    ids: ids(rest),
                }),
                ["expect", id, "in", st] => Step::Expect(Expect::In {
                    id: (*id).to_owned(),
                    store: (*st != "home").then(|| (*st).to_owned()),
                }),
                ["expect", id, "failed", rest @ ..] if !rest.is_empty() => {
                    Step::Expect(Expect::Failed {
                        id: (*id).to_owned(),
                        text: rest.join(" "),
                    })
                }
                ["expect", id, state, rest @ ..] => {
                    let (from, rest) = match rest {
                        ["from", "here", r @ ..] => (Some(None), r),
                        ["from", f, r @ ..] => (Some(Some((*f).to_owned())), r),
                        r => (None, r),
                    };
                    let again = match rest {
                        [] => false,
                        ["again"] => true,
                        _ => {
                            return Err(err(
                                n,
                                "expected `expect <id> <state> [from <tier>] [again]`",
                            ));
                        }
                    };
                    Step::Expect(Expect::State {
                        id: (*id).to_owned(),
                        state: (*state).to_owned(),
                        from,
                        again,
                    })
                }
                _ => return Err(err(n, format!("not a step: {}", line.trim()))),
            };
            s.steps.push((n, step));
        }
        let known: BTreeSet<&str> = s.nodes.iter().map(|d| d.id.as_str()).collect();
        for d in &s.nodes {
            for i in &d.inputs {
                if !known.contains(i.as_str()) {
                    return Err(ScenarioError {
                        seed: None,
                        line: None,
                        what: format!("node {} has an unknown input {i}", d.id),
                    });
                }
            }
        }
        Ok(s)
    }

    /// The graph, each node's script (a fetch: its URL, in `upstream`) changed `gens[id]`
    /// times; with `place`, jobs placed where the scenario says (a fill places nothing: its
    /// store has no attached ones).
    fn graph(
        &self,
        gens: &BTreeMap<String, usize>,
        upstream: &Path,
        place: bool,
    ) -> Result<Graph, ScenarioError> {
        // The stores jobs are placed in, declared (the world opens them, `attach`).
        let store_of = |d: &NodeDef| d.store.clone().filter(|_| place);
        let stores: BTreeSet<String> = self.nodes.iter().filter_map(store_of).collect();
        let stores: Vec<String> = stores
            .iter()
            .map(|s| format!(r#"{{"name": "{s}", "path": "{s}"}}"#))
            .collect();
        let mut text = format!(
            r#"{{"xin": 1, "stores": [{}], "nodes": {{"base": {{"kind": "literal", "drv": {{"files": {{"f": "base"}}}}}}"#,
            stores.join(", ")
        );
        for d in &self.nodes {
            if d.fetch {
                let g = gens.get(&d.id).copied().unwrap_or(0);
                text.push_str(&format!(
                    r#", "{}": {{"kind": "fetch", "drv": {{"url": "file://{}/{}.{g}"}}}}"#,
                    d.id,
                    upstream.display(),
                    d.id
                ));
                continue;
            }
            let inputs: Vec<String> = d
                .inputs
                .iter()
                .map(|i| format!(r#""{i}": "{i}""#))
                .collect();
            let meta = match (d.ephemeral, store_of(d).as_deref()) {
                (false, None) => String::new(),
                (true, None) => r#", "meta": {"ephemeral": true}"#.to_owned(),
                (false, Some(s)) => format!(r#", "meta": {{"store": "{s}"}}"#),
                (true, Some(s)) => format!(r#", "meta": {{"ephemeral": true, "store": "{s}"}}"#),
            };
            let script = match gens.get(&d.id) {
                Some(g) if *g > 0 => format!("{} v{g}", d.id),
                _ => d.id.clone(),
            };
            text.push_str(&format!(
                r#", "{}": {{"kind": "build", "drv": {{"base": "base", "inputs": {{{}}}, "script": "{script}"}}{meta}}}"#,
                d.id,
                inputs.join(", ")
            ));
        }
        text.push_str("}}");
        parse(&text).map_err(|e| ScenarioError {
            seed: None,
            line: None,
            what: format!("the graph: {e}"),
        })
    }

    /// Run under every seed, each in a fresh world in a directory of its own under `dir`.
    pub fn run(&self, dir: &Path) -> Result<(), ScenarioError> {
        let mut first: Option<Vec<Results>> = None;
        for seed in 0..self.seeds {
            let d = dir.join(format!("seed-{seed}"));
            let got = self.run_seed(&d, seed).map_err(|mut e| {
                e.seed = Some(seed);
                e
            })?;
            if self.confluent {
                match &first {
                    None => first = Some(got),
                    Some(f) if *f != got => {
                        let (i, a, b) = f
                            .iter()
                            .zip(&got)
                            .enumerate()
                            .find(|(_, (a, b))| a != b)
                            .map(|(i, (a, b))| (i, a, b))
                            .expect("a difference");
                        let diff: Vec<String> = a
                            .keys()
                            .chain(b.keys())
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .filter(|k| a.get(*k) != b.get(*k))
                            .map(|k| format!("{k}: {:?} vs {:?}", a.get(k), b.get(k)))
                            .collect();
                        return Err(ScenarioError {
                            seed: Some(seed),
                            line: None,
                            what: format!(
                                "C-1: run {} differs from seed 0's: {}",
                                i + 1,
                                diff.join("; ")
                            ),
                        });
                    }
                    Some(_) => {}
                }
            }
        }
        Ok(())
    }

    /// Run once, with `seed`, in a fresh world in `dir`: the results of each `run`.
    pub fn run_seed(&self, dir: &Path, seed: u64) -> Result<Vec<Results>, ScenarioError> {
        let io = |e: String| ScenarioError {
            seed: None,
            line: None,
            what: e,
        };
        std::fs::create_dir_all(dir).map_err(|e| io(format!("{}: {e}", dir.display())))?;
        let mut w = World::new(dir).map_err(|e| io(e.to_string()))?;
        let mut gens: BTreeMap<String, usize> = BTreeMap::new();
        let mut known: BTreeMap<String, BTreeMap<String, Oh>> = BTreeMap::new();
        let mut versions: Vec<(usize, Vec<String>, Option<Vec<String>>)> = vec![];
        let mut last: Option<Outcomes> = None;
        let mut all = vec![];
        // What each fetch's URL serves: how often it changed, and whether it is gone.
        let upstream = dir.join("upstream");
        fs_err::create_dir_all(&upstream).map_err(|e| io(e.to_string()))?;
        let mut served: BTreeMap<String, (usize, bool)> = BTreeMap::new();
        for (n, step) in &self.steps {
            let n = *n;
            let remote = |w: &World, name: &str| {
                w.remotes
                    .iter()
                    .position(|r| r.name == name)
                    .ok_or_else(|| err(n, format!("no remote {name}")))
            };
            match step {
                Step::Job { id, job } => w.builder.script(id, job.clone()),
                Step::Remote(name) => {
                    w.remote(name).map_err(|e| err(n, e.to_string()))?;
                }
                Step::Attach(name, readonly) => {
                    let r = if *readonly {
                        w.attach_readonly(name)
                    } else {
                        w.attach(name)
                    };
                    r.map_err(|e| err(n, e.to_string()))?;
                }
                Step::Fill(name) => {
                    forget(&w);
                    self.serve(&upstream, &gens, &served)
                        .map_err(|e| err(n, e))?;
                    let g = self.graph(&gens, &upstream, false)?;
                    let store = match remote(&w, name) {
                        Ok(i) => &w.remotes[i].store,
                        Err(_) => w
                            .attached
                            .iter()
                            .find(|(a, _)| a == name)
                            .map(|(_, s)| s)
                            .ok_or_else(|| err(n, format!("no remote or attached store {name}")))?,
                    };
                    // Filled as by others, who can write there.
                    let own;
                    let store = if store.writable() {
                        store
                    } else {
                        own = xin_store::Store::open(store.root(), None)
                            .map_err(|e| err(n, e.to_string()))?;
                        &own
                    };
                    let out = w
                        .run_in(
                            store,
                            Version::new(g, None),
                            Script {
                                seed,
                                versions: vec![],
                            },
                        )
                        .map_err(|e| err(n, e.to_string()))?;
                    learn(&mut known, &out);
                }
                Step::Trash { id, store } => {
                    let Some(outputs) = known.get(id) else {
                        continue;
                    };
                    let s = match store {
                        None => &w.store,
                        Some(name) => match remote(&w, name) {
                            Ok(i) => &w.remotes[i].store,
                            Err(_) => w
                                .attached
                                .iter()
                                .find(|(a, _)| a == name)
                                .map(|(_, s)| s)
                                .ok_or_else(|| err(n, format!("no store {name}")))?,
                        },
                    };
                    // As GC, by someone who can write there: an object that another one
                    // still refers to stays.
                    let own;
                    let s = if s.writable() {
                        s
                    } else {
                        own = xin_store::Store::open(s.root(), None)
                            .map_err(|e| err(n, e.to_string()))?;
                        &own
                    };
                    let ohs = outputs.values().copied().collect();
                    s.forget(&ohs, false, false)
                        .map_err(|e| err(n, e.to_string()))?;
                }
                Step::Down { remote: r, at } => {
                    let i = remote(&w, r)?;
                    w.remotes[i].script.lock().unwrap().down.insert(*at);
                }
                Step::DownFrom { remote: r, from } => {
                    let i = remote(&w, r)?;
                    w.remotes[i].script.lock().unwrap().down_from = Some(*from);
                }
                Step::Fail {
                    remote: r,
                    id,
                    times,
                } => {
                    let i = remote(&w, r)?;
                    let Some(outputs) = known.get(id) else {
                        continue;
                    };
                    let mut script = w.remotes[i].script.lock().unwrap();
                    for oh in outputs.values() {
                        script.failing.insert(*oh, *times);
                    }
                }
                Step::Change(ids) => {
                    for id in ids {
                        *gens.entry(id.clone()).or_default() += 1;
                    }
                }
                Step::Upstream { id, what } => {
                    let e = served.entry(id.clone()).or_default();
                    match what {
                        Upstream::Changes => e.0 += 1,
                        Upstream::Gone => e.1 = true,
                        Upstream::Back => e.1 = false,
                    }
                }
                Step::Version {
                    after,
                    change,
                    hold,
                } => versions.push((*after, change.clone(), hold.clone())),
                Step::Run(targets) => {
                    forget(&w);
                    let first = Version::new(self.graph(&gens, &upstream, true)?, targets.clone());
                    let mut script = Script {
                        seed,
                        versions: vec![],
                    };
                    let mut held = BTreeSet::new();
                    for (after, change, hold) in std::mem::take(&mut versions) {
                        for id in change {
                            *gens.entry(id).or_default() += 1;
                        }
                        if let Some(ids) = hold {
                            held = ids.into_iter().collect();
                        }
                        let mut v =
                            Version::new(self.graph(&gens, &upstream, true)?, targets.clone());
                        v.held.clone_from(&held);
                        script.versions.push((after, v));
                    }
                    self.serve(&upstream, &gens, &served)
                        .map_err(|e| err(n, e))?;
                    // D-147: a dry run first, in the same world, to compare with the build
                    // (one version; remotes that go down or fail downloads it can't foresee).
                    let plan = if script.versions.is_empty() {
                        let v = Version::new(self.graph(&gens, &upstream, true)?, targets.clone());
                        let p = w.plan(v, seed).map_err(|e| err(n, e.to_string()))?;
                        forget(&w);
                        let scripted = w.remotes.iter().any(|r| {
                            let s = r.script.lock().unwrap();
                            !s.down.is_empty() || s.down_from.is_some() || !s.failing.is_empty()
                        });
                        (!scripted).then_some(p)
                    } else {
                        None
                    };
                    let expected = 1 + script.versions.len();
                    let out = w
                        .run_in(&w.store, first, script)
                        .map_err(|e| err(n, e.to_string()))?;
                    let mut wrong = check(&w, &out, expected);
                    if let Some((p, sources)) = &plan {
                        wrong.extend(super::check_plan(&w, p, sources, &out));
                    }
                    if !wrong.is_empty() {
                        return Err(err(n, wrong.join("; ")));
                    }
                    learn(&mut known, &out);
                    all.push(results(&out));
                    last = Some(out);
                }
                Step::Expect(x) => {
                    let out = last
                        .as_ref()
                        .ok_or_else(|| err(n, "`expect` before any `run`"))?;
                    expect(&w, out, x).map_err(|e| err(n, e))?;
                }
            }
        }
        Ok(all)
    }
}

impl Scenario {
    /// Write what each fetch's URLs serve: every generation so far (a new version may still
    /// use an older one), unless gone.
    fn serve(
        &self,
        upstream: &Path,
        gens: &BTreeMap<String, usize>,
        served: &BTreeMap<String, (usize, bool)>,
    ) -> Result<(), String> {
        for d in self.nodes.iter().filter(|d| d.fetch) {
            let (edits, gone) = served.get(&d.id).copied().unwrap_or_default();
            for g in 0..=gens.get(&d.id).copied().unwrap_or(0) {
                let p = upstream.join(format!("{}.{g}", d.id));
                let r = if gone {
                    match fs_err::remove_file(&p) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        r => r,
                    }
                } else {
                    fs_err::write(&p, format!("{} {g} {edits}\n", d.id))
                };
                r.map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}

/// Per job of a run's last version: whether it succeeded, and its outputs.
pub type Results = BTreeMap<String, (bool, BTreeMap<String, Oh>)>;

fn forget(w: &World) {
    w.builder.forget_runs();
    for r in &w.remotes {
        r.forget_log();
    }
}

fn learn(known: &mut BTreeMap<String, BTreeMap<String, Oh>>, out: &Outcomes) {
    for (id, (_, outputs)) in results(out) {
        if !outputs.is_empty() {
            known.insert(id, outputs);
        }
    }
}

fn expect(w: &World, out: &Outcomes, x: &Expect) -> Result<(), String> {
    let (_, e) = out.versions.last().ok_or("no version was reported")?;
    let status = |id: &str| {
        e.nodes
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, s)| s)
            .ok_or(format!("no node {id} in the last version"))
    };
    match x {
        Expect::State {
            id,
            state,
            from,
            again,
        } => {
            let s = status(id)?;
            if s.state() != state {
                return Err(format!("{id} is {}, not {state}: {s:?}", s.state()));
            }
            if let Some(from) = from {
                let got = match s {
                    Status::Cached { from, .. } | Status::Known { from, .. } => from.clone(),
                    Status::Built { into, .. } => into.clone(),
                    _ => None,
                };
                if &got != from {
                    return Err(format!("{id} is from {got:?}, not {from:?}"));
                }
            }
            if *again
                && !matches!(
                    s,
                    Status::Built {
                        again_for: Some(_),
                        ..
                    }
                )
            {
                return Err(format!("{id} was not made again: {s:?}"));
            }
        }
        Expect::Failed { id, text } => match status(id)? {
            Status::Failed { why, .. } if why.contains(text.as_str()) => {}
            s => return Err(format!("{id} didn't fail with {text:?}: {s:?}")),
        },
        Expect::Ok(want) => {
            if e.ok() != *want {
                let bad: Vec<String> = e
                    .nodes
                    .iter()
                    .filter(|(_, s)| !s.ok())
                    .map(|(id, s)| format!("{id} {}", s.state()))
                    .collect();
                return Err(format!("ok is {}, not {want} ({})", e.ok(), bad.join(", ")));
            }
        }
        Expect::Runs(k) => {
            let runs = w.builder.runs();
            if runs.len() != *k {
                let ids: Vec<&str> = runs.iter().map(|r| r.id.as_str()).collect();
                return Err(format!("{} builds ran ({ids:?}), not {k}", runs.len()));
            }
        }
        Expect::Fetches(k) => {
            let got = super::upstream_downloads(out);
            if got.len() != *k {
                return Err(format!(
                    "{} fetches from upstream ({got:?}), not {k}",
                    got.len()
                ));
            }
        }
        Expect::In { id, store } => {
            let s = status(id)?;
            if s.store() != store.as_deref() {
                return Err(format!("{id} is in {:?}, not {store:?}: {s:?}", s.store()));
            }
        }
        Expect::Downloads { remote, n } => {
            let r = w
                .remotes
                .iter()
                .find(|r| &r.name == remote)
                .ok_or(format!("no remote {remote}"))?;
            let got = r.downloaded().len();
            if got != *n {
                return Err(format!("{got} downloads from {remote}, not {n}"));
            }
        }
        Expect::Unplaced { store, ids } => {
            let got: Vec<String> = out
                .versions
                .iter()
                .flat_map(|(_, e)| e.unplaced.get(store).into_iter().flatten().cloned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let want: Vec<String> = ids
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            if got != want {
                return Err(format!("unplaced in {store}: {got:?}, not {want:?}"));
            }
        }
        Expect::Soft { remote, ids } => {
            let got = e
                .soft_misses
                .get(remote)
                .map(|m| m.jobs.clone())
                .unwrap_or_default();
            let (mut a, mut b) = (got.clone(), ids.clone());
            a.sort();
            b.sort();
            if a != b {
                return Err(format!("soft misses at {remote}: {got:?}, not {ids:?}"));
            }
        }
    }
    Ok(())
}
