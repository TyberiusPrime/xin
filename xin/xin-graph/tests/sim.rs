//! The evaluator in a simulated world (resolution spec, Parts IV and V): real engine and
//! stores, scripted builds and remotes, the order of events chosen by a seed. No sandbox,
//! so these run anywhere and fast; every run is checked against the spec's properties.

use std::collections::BTreeMap;

use xin_graph::adopt::{Pin, adopt};
use xin_graph::eval::{Script, Version};
use xin_graph::sim::{Behaviour, Job, Outcomes, World, check, results};
use xin_graph::{Graph, Status, parse};
use xin_sandbox::JobKind;
use xin_store::{Ih, LockFile, Oh};

/// A graph of build nodes over a literal base: `nodes` is `id: [inputs]` (each input is
/// another node's `out`); `ephemeral` ones are marked so.
fn graph(nodes: &[(&str, &[&str])], ephemeral: &[&str]) -> Graph {
    changed(nodes, ephemeral, &[])
}

/// [`graph`], with another script (so another recipe) for the nodes in `new`.
fn changed(nodes: &[(&str, &[&str])], ephemeral: &[&str], new: &[&str]) -> Graph {
    let mut text = String::from(
        r#"{"xin": 1, "nodes": {"base": {"kind": "literal", "drv": {"files": {"f": "base"}}}"#,
    );
    for (id, inputs) in nodes {
        let inputs: Vec<String> = inputs.iter().map(|i| format!(r#""{i}": "{i}""#)).collect();
        let meta = if ephemeral.contains(id) {
            r#", "meta": {"ephemeral": true}"#
        } else {
            ""
        };
        text.push_str(&format!(
            r#", "{id}": {{"kind": "build", "drv": {{"base": "base", "inputs": {{{}}}, "script": "{id}{}"}}{meta}}}"#,
            inputs.join(", "),
            if new.contains(id) { " v2" } else { "" }
        ));
    }
    text.push_str("}}");
    parse(&text).unwrap()
}

fn state(out: &Outcomes, id: &str) -> &'static str {
    let (_, e) = out.versions.last().expect("a version");
    let s = &e.nodes.iter().find(|(i, _)| i == id).expect(id).1;
    s.state()
}

fn status<'a>(out: &'a Outcomes, id: &str) -> &'a Status {
    let (_, e) = out.versions.last().expect("a version");
    &e.nodes.iter().find(|(i, _)| i == id).expect(id).1
}

fn assert_holds(w: &World, out: &Outcomes, versions: usize) {
    let wrong = check(w, out, versions);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

const PIPELINE: &[(&str, &[&str])] = &[("a", &[]), ("b", &["a"]), ("c", &["b"])];

#[test]
fn a_pipeline_builds_then_hits_the_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let w = World::new(tmp.path()).unwrap();
    let g = graph(PIPELINE, &[]);
    let out = w.run(&g, None, 0).unwrap();
    assert_holds(&w, &out, 1);
    for id in ["a", "b", "c"] {
        assert_eq!(state(&out, id), "built", "{id}");
    }
    let out = w.run(&g, None, 0).unwrap();
    assert_holds(&w, &out, 1);
    for id in ["a", "b", "c"] {
        assert_eq!(state(&out, id), "cached", "{id}");
    }
    assert_eq!(w.builder.runs().len(), 3, "nothing ran the second time");
}

/// C-1: the result doesn't depend on the order in which tasks end.
#[test]
fn the_result_does_not_depend_on_the_order_of_events() {
    let nodes: &[(&str, &[&str])] = &[
        ("a", &[]),
        ("b", &[]),
        ("c", &["a", "b"]),
        ("d", &["a"]),
        ("e", &["c", "d"]),
        ("f", &["b"]),
        ("g", &["f", "e"]),
    ];
    let g = graph(nodes, &[]);
    let mut first = None;
    for seed in 0..40 {
        let tmp = tempfile::tempdir().unwrap();
        let w = World::new(tmp.path()).unwrap();
        w.builder.script(
            "d",
            Job {
                behaviour: Behaviour::Fails,
                ..Job::default()
            },
        );
        let out = w.run(&g, None, seed).unwrap();
        assert_holds(&w, &out, 1);
        assert_eq!(state(&out, "e"), "skipped");
        assert_eq!(state(&out, "g"), "skipped");
        let r = results(&out);
        match &first {
            None => first = Some(r),
            Some(f) => assert_eq!(&r, f, "seed {seed}"),
        }
    }
}

/// D-198: while a job on every CPU runs and another is next, a single-CPU job behind them runs
/// beside the first. Nothing overtakes an exclusive one.
#[test]
fn a_small_job_overtakes_only_where_it_delays_nothing() {
    let first = |head: &str| -> Vec<String> {
        let job = |id: &str, input: &str, cpus: &str| {
            format!(
                r#", "{id}": {{"kind": "build", "drv": {{"base": "base", "inputs": {{{input}}}, "script": "{id}"}}, "meta": {{"resources": {{"cpus": {cpus}}}}}}}"#
            )
        };
        // What depends on them puts `x1` first and `x2` second.
        let text = [
            r#"{"xin": 1, "nodes": {"base": {"kind": "literal", "drv": {"files": {"f": "base"}}}"#,
            &job("x1", "", "\"all\""),
            &job("y1", r#""i": "x1""#, "1"),
            &job("z1", r#""i": "y1""#, "1"),
            &job("x2", "", head),
            &job("y2", r#""i": "x2""#, "1"),
            &job("small", "", "1"),
            "}}",
        ]
        .concat();
        let g = parse(&text).unwrap();
        (0..20)
            .map(|seed| {
                let tmp = tempfile::tempdir().unwrap();
                let w = World::new(tmp.path()).unwrap();
                let out = w.run(&g, None, seed).unwrap();
                assert_holds(&w, &out, 1);
                w.builder.runs()[0].id.clone()
            })
            .collect()
    };
    // Which of the running jobs ends first is the seed's choice.
    let ends = first("\"all\"");
    assert!(ends.iter().any(|id| id == "small"), "{ends:?}");
    assert!(ends.iter().all(|id| id != "x2"), "{ends:?}");
    let ends = first("\"exclusive\"");
    assert!(ends.iter().all(|id| id == "x1"), "{ends:?}");
}

/// D-50: a chain of remote hits resolves without bytes; only what the user wants (the end)
/// is downloaded, with its closure.
#[test]
fn a_chain_of_remote_hits_downloads_only_its_end() {
    let g = graph(PIPELINE, &[]);
    for seed in 0..10 {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = World::new(tmp.path()).unwrap();
        w.remote("lab").unwrap();
        // c's output refers to b's: b is in its closure.
        w.builder.script(
            "c",
            Job {
                refs: vec!["b".into()],
                ..Job::default()
            },
        );
        fill(&w, 0, &g);
        let out = w.run(&g, None, seed).unwrap();
        assert_holds(&w, &out, 1);
        // c, and b in its closure, are here; a stays remote: known (D-146).
        for id in ["b", "c"] {
            assert!(
                matches!(status(&out, id), Status::Cached { from: Some(f), .. } if f == "lab"),
                "{id}: {:?}",
                status(&out, id)
            );
        }
        assert!(
            matches!(status(&out, "a"), Status::Known { from: Some(f), .. } if f == "lab"),
            "a: {:?}",
            status(&out, "a")
        );
        assert!(w.builder.runs().is_empty());
        assert_eq!(w.remotes[0].downloaded().len(), 1, "c, with its closure");
    }
}

/// Evaluate `g` into remote number `i` (as if it was built there), then forget the runs.
fn fill(w: &World, i: usize, g: &Graph) {
    let out = w
        .run_in(
            &w.remotes[i].store,
            Version::new(g.clone(), None),
            Script::default(),
        )
        .unwrap();
    assert!(out.versions[0].1.ok());
    w.builder.forget_runs();
    w.remotes[i].forget_log();
}

/// D-47: a remote that is down gives soft misses; the job is built here, and reported.
#[test]
fn a_remote_that_is_down_gives_soft_misses() {
    let tmp = tempfile::tempdir().unwrap();
    let mut w = World::new(tmp.path()).unwrap();
    w.remote("lab").unwrap();
    let g = graph(PIPELINE, &[]);
    fill(&w, 0, &g);
    // Down for the first lookup only: `a` is built here. Its outputs are the remote's (the
    // job is deterministic), so b and c are remote hits again.
    w.remotes[0].script.lock().unwrap().down.insert(0);
    let out = w.run(&g, None, 0).unwrap();
    assert_holds(&w, &out, 1);
    let (_, e) = out.versions.last().unwrap();
    assert_eq!(e.soft_misses["lab"].jobs, ["a"]);
    assert_eq!(state(&out, "a"), "built");
    assert!(matches!(
        status(&out, "b"),
        Status::Known { from: Some(_), .. }
    ));
}

const O1: &[(&str, &[&str])] = &[
    ("mid", &[]),
    ("slow", &[]),
    ("top1", &["mid"]),
    ("top2", &["mid", "slow"]),
];

/// Resolution spec O-1: an ephemeral job made again gives other bytes; the job that needed
/// it fails, and so does one that needs it later in the same version.
#[test]
fn a_failed_remake_fails_later_users_too() {
    let g1 = graph(O1, &["mid"]);
    for seed in 0..20 {
        let tmp = tempfile::tempdir().unwrap();
        let w = World::new(tmp.path()).unwrap();
        w.builder.script(
            "mid",
            Job {
                behaviour: Behaviour::Differs,
                ..Job::default()
            },
        );
        let out = w.run(&g1, None, seed).unwrap();
        assert_holds(&w, &out, 1);
        let Status::Built { outputs, .. } = status(&out, "mid") else {
            panic!()
        };
        for oh in outputs.values() {
            assert!(w.store.trash(oh).unwrap());
        }
        // The users change: they must run, and need mid's outputs.
        for id in ["top1", "top2", "slow"] {
            w.builder.script(
                id,
                Job {
                    behaviour: Behaviour::Fixed(format!("{id} v2")),
                    ..Job::default()
                },
            );
        }
        let g2 = changed(O1, &["mid"], &["top1", "top2", "slow"]);
        let out = w.run(&g2, None, seed).unwrap();
        assert_holds(&w, &out, 1);
        for id in ["top1", "top2"] {
            let Status::Failed { why, .. } = status(&out, id) else {
                panic!("seed {seed}, {id}: {:?}", status(&out, id))
            };
            assert!(why.contains("its input mid had to run again"), "{why}");
        }
    }
}

/// D-53: a new version arriving at any moment is reported after the old one, and the end
/// result is that of the new version alone (C-2).
#[test]
fn a_new_version_at_any_moment() {
    let g1 = graph(PIPELINE, &[]);
    let g2 = changed(PIPELINE, &[], &["b"]);
    let alone = {
        let tmp = tempfile::tempdir().unwrap();
        let w = World::new(tmp.path()).unwrap();
        results(&w.run(&g2, None, 0).unwrap())
    };
    for after in 0..6 {
        for seed in 0..5 {
            let tmp = tempfile::tempdir().unwrap();
            let w = World::new(tmp.path()).unwrap();
            let script = Script {
                seed,
                versions: vec![(after, Version::new(g2.clone(), None))],
            };
            let out = w
                .run_in(&w.store, Version::new(g1.clone(), None), script)
                .unwrap();
            assert_holds(&w, &out, 2);
            let ok: BTreeMap<_, _> = results(&out);
            assert_eq!(ok, alone, "after {after}, seed {seed}");
        }
    }
}

/// Resolution spec O-5: `makers` outlives its version. Version 1 knows E (ephemeral, its
/// outputs collected) as the maker of its output; version 2 has no E, but a job that names
/// that output literally (`oh_…`) and must run.
#[test]
fn a_maker_of_an_old_version_is_not_used() {
    for after in 1..4 {
        for seed in 0..5 {
            let tmp = tempfile::tempdir().unwrap();
            let w = World::new(tmp.path()).unwrap();
            let g1 = graph(&[("e", &[]), ("u", &["e"])], &["e"]);
            let out = w.run(&g1, None, seed).unwrap();
            let Status::Built { outputs, .. } = status(&out, "e") else {
                panic!()
            };
            let oh = outputs["out"];
            assert!(w.store.trash(&oh).unwrap());
            let g2 = parse(&format!(
                r#"{{"xin": 1, "nodes": {{
  "base": {{"kind": "literal", "drv": {{"files": {{"f": "base"}}}}}},
  "x": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"e": "{oh}"}}, "script": "x"}}}}
}}}}"#
            ))
            .unwrap();
            let script = Script {
                seed,
                versions: vec![(after, Version::new(g2, None))],
            };
            let out = w
                .run_in(&w.store, Version::new(g1.clone(), None), script)
                .unwrap();
            assert_holds(&w, &out, 2);
            let Status::Failed { why, .. } = status(&out, "x") else {
                panic!("after {after}, seed {seed}: {:?}", status(&out, "x"))
            };
            assert!(
                why.contains(&format!("needs {oh}, which no store here has")),
                "{why}"
            );
        }
    }
}

/// O-5's other side: a new version that keeps the ephemeral job as it was keeps its maker, so
/// a job of the new version that must run gets its outputs made again.
#[test]
fn a_kept_ephemeral_job_is_made_again_for_the_new_version() {
    let nodes: &[(&str, &[&str])] = &[("e", &[]), ("u", &["e"])];
    let g1 = graph(nodes, &["e"]);
    let g2 = changed(nodes, &["e"], &["u"]);
    for after in 0..4 {
        for seed in 0..5 {
            let tmp = tempfile::tempdir().unwrap();
            let w = World::new(tmp.path()).unwrap();
            let out = w.run(&g1, None, seed).unwrap();
            let Status::Built { outputs, .. } = status(&out, "e") else {
                panic!()
            };
            assert!(w.store.trash(&outputs["out"]).unwrap());
            let script = Script {
                seed,
                versions: vec![(after, Version::new(g2.clone(), None))],
            };
            let out = w
                .run_in(&w.store, Version::new(g1.clone(), None), script)
                .unwrap();
            assert_holds(&w, &out, 2);
            assert_eq!(state(&out, "u"), "built", "after {after}, seed {seed}");
            assert!(
                matches!(status(&out, "e"), Status::Built { again_for: Some(u), .. } if u == "u"),
                "after {after}, seed {seed}: {:?}",
                status(&out, "e")
            );
        }
    }
}

/// A remote with two results for a job blocks it, as here (D-22). One whose result has other
/// outputs than the job declares has none for it.
#[test]
fn what_a_remote_says_must_fit_the_job() {
    let tmp = tempfile::tempdir().unwrap();
    let mut w = World::new(tmp.path()).unwrap();
    w.remote("lab").unwrap();
    let g = graph(&[("a", &[]), ("b", &["a"]), ("c", &[])], &[]);
    // Their recipes, from a world of their own.
    let other = World::new(&tmp.path().join("other")).unwrap();
    other.run(&g, None, 0).unwrap();
    let ih = |id: &str| other.builder.runs().iter().find(|r| r.id == id).unwrap().ih;
    let lab = &w.remotes[0].store;
    let [x, y] = ["x", "y"].map(|b| lab.put_bytes_object(b.as_bytes()).unwrap());
    for oh in [x, y] {
        lab.claim(&ih("a"), &[("out".to_owned(), oh)].into(), None)
            .unwrap();
    }
    lab.claim(&ih("c"), &[("log".to_owned(), x)].into(), None)
        .unwrap();
    for seed in 0..5 {
        let out = w.run(&g, None, seed).unwrap();
        assert_eq!(state(&out, "a"), "blocked");
        assert_eq!(state(&out, "b"), "skipped");
        assert_eq!(state(&out, "c"), ["built", "cached"][usize::from(seed > 0)]);
    }
    assert_eq!(w.builder.runs().len(), 1);
}

/// What is removed after a build (D-151): not the outputs of a job that differed from its
/// result, which are there to be compared.
#[test]
fn a_conflicting_ephemeral_job_is_not_spent() {
    use xin_store::ClaimOutcome;
    let tmp = tempfile::tempdir().unwrap();
    let w = World::new(tmp.path()).unwrap();
    let g = graph(&[("e", &[])], &["e"]);
    let mut out = w.run(&g, None, 0).unwrap();
    let (_, eval) = out.versions.last_mut().unwrap();
    assert_eq!(eval.spent_ephemeral(&g).keys().collect::<Vec<_>>(), ["e"]);
    let (_, e) = eval.nodes.iter_mut().find(|(id, _)| id == "e").unwrap();
    let Status::Built { claim, .. } = e else {
        panic!("{e:?}")
    };
    *claim = ClaimOutcome::Conflict {
        canonical: BTreeMap::new(),
    };
    assert!(eval.spent_ephemeral(&g).is_empty());
}

/// Every scenario in `tests/scenarios/` (the scenario language: `xin_graph::sim`'s docs).
#[test]
fn scenarios() {
    use std::ops::Not;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scenarios");
    let mut files: Vec<_> = fs_err::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "scn"))
        // `XIN_SCN=name`: only the scenarios whose file name contains it.
        .filter(|p| {
            std::env::var("XIN_SCN")
                .is_ok_and(|n| !p.to_string_lossy().contains(&n))
                .not()
        })
        .collect();
    files.sort();
    assert!(!files.is_empty());
    let mut wrong = vec![];
    for f in files {
        let text = fs_err::read_to_string(&f).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let result = xin_graph::sim::Scenario::parse(&text).and_then(|s| s.run(tmp.path()));
        if let Err(e) = result {
            wrong.push(format!("{}: {e}", f.file_name().unwrap().to_string_lossy()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Random small worlds (`xin_graph::sim::generate`), each checked against the spec's
/// properties under 3 seeds. `XIN_FUZZ=n` runs n of them (default 50), from
/// `XIN_FUZZ_SEED` (default 0). A failure prints the scenario, ready for `tests/scenarios/`.
#[test]
fn fuzz_small_worlds() {
    let n: u64 = std::env::var("XIN_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(50);
    let from: u64 = std::env::var("XIN_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    for k in from..from + n {
        let text = xin_graph::sim::generate(&mut xin_graph::sim::Generator::new(k));
        let s = xin_graph::sim::Scenario::parse(&text)
            .unwrap_or_else(|e| panic!("XIN_FUZZ_SEED={k}: doesn't parse: {e}\n{text}"));
        let tmp = tempfile::tempdir().unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.run(tmp.path())));
        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => panic!("XIN_FUZZ_SEED={k} XIN_FUZZ=1: {e}\n--- scenario ---\n{text}"),
            Err(_) => panic!("XIN_FUZZ_SEED={k} XIN_FUZZ=1: panicked\n--- scenario ---\n{text}"),
        }
    }
}

/// Busy with the network: all that is looked up, downloaded, fetched and netbuilt. The rest,
/// less what is done, running and queued, waits for its inputs.
#[test]
fn the_network_part_of_a_load() {
    let l = xin_graph::eval::Load {
        total: 100,
        done: 1,
        running: 2,
        queued: 4,
        deciding: 8,
        downloading: 5,
        fetching: 9,
        netbuilding: 3,
        ..Default::default()
    };
    assert_eq!((l.network(), l.blocked()), (25, 68));
}

/// [`graph`] with the scripts of `twins` all the same.
fn twins(nodes: &[(&str, &[&str])], twins: &[&str]) -> Graph {
    let mut g = graph(nodes, &[]);
    let one = match &g.nodes[twins[0]] {
        xin_graph::Node::Build(b) => b.argv.clone(),
        _ => unreachable!(),
    };
    for id in twins {
        if let xin_graph::Node::Build(b) = g.nodes.get_mut(*id).unwrap() {
            b.argv = one.clone();
        }
    }
    g
}

const TWINS: &[(&str, &[&str])] = &[("a", &[]), ("b", &[]), ("c", &[]), ("d", &["a", "b", "c"])];

/// D-201: one recipe under several ids runs once, whatever the order of events; if it fails, it
/// failed for all of them.
#[test]
fn one_recipe_under_several_ids_runs_once() {
    let g = twins(TWINS, &["a", "b", "c"]);
    for (behaviour, ends) in [
        (Behaviour::default(), "built"),
        (Behaviour::Fails, "skipped"),
    ] {
        for seed in 0..20 {
            let tmp = tempfile::tempdir().unwrap();
            let w = World::new(tmp.path()).unwrap();
            for id in ["a", "b", "c"] {
                let behaviour = behaviour.clone();
                w.builder.script(
                    id,
                    Job {
                        behaviour,
                        ..Job::default()
                    },
                );
            }
            let out = w.run(&g, None, seed).unwrap();
            assert_holds(&w, &out, 1);
            assert_eq!(state(&out, "d"), ends, "seed {seed}");
            let runs = w.builder.runs();
            let ran = runs.len() - usize::from(ends == "built");
            assert_eq!(ran, 1, "seed {seed}: {runs:?}");
        }
    }
}

/// `hits` is an impure job; `fig` needs it, `far` needs `fig`, `other` doesn't. `e` in front of
/// `fig` if `ephemeral`. `v`: another version of `fig`, which has to run.
fn impure(v: u32, ephemeral: bool) -> Graph {
    let (e, of) = match ephemeral {
        true => (
            r#""e": {"kind": "build", "drv": {"base": "base", "inputs": {"h": "hits"}, "script": "e"},
                "meta": {"ephemeral": true}},"#,
            "e",
        ),
        false => ("", "hits"),
    };
    parse(&format!(
        r#"{{"xin": 1, "nodes": {{
  "base": {{"kind": "literal", "drv": {{"files": {{"f": "base"}}}}}},
  "hits": {{"kind": "impure", "drv": {{"base": "base", "script": "search"}}}}, {e}
  "fig": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"h": "{of}"}}, "script": "fig {v}"}}}},
  "far": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"h": "fig"}}, "script": "far"}}}},
  "other": {{"kind": "build", "drv": {{"base": "base", "script": "other"}}}}
}}}}"#
    ))
    .unwrap()
}

/// Give the waiting `hits` a result, as `xin lock adopt` does.
fn give(w: &World, recipe: Ih) -> Oh {
    let dir = w.root.join("made");
    fs_err::create_dir_all(&dir).unwrap();
    fs_err::write(dir.join("hits.tsv"), "hit").unwrap();
    let mut lock = LockFile::load(&w.root.join("xin.lock")).unwrap();
    let pin = Pin::Lock {
        lock: &mut lock,
        recipe,
    };
    let a = adopt(&w.store, JobKind::Impure, Some("hits"), &dir, pin).unwrap();
    lock.save().unwrap();
    a.oh
}

fn states(out: &Outcomes, ids: &[&str]) -> Vec<&'static str> {
    ids.iter().map(|id| state(out, id)).collect()
}

fn held_by_hits() -> Status {
    Status::Held {
        by: ["hits".to_owned()].into(),
    }
}

/// D-197: an impure job without a pin waits, what needs it is held, the rest is built; its
/// adopted result is used like any other.
#[test]
fn an_impure_job_waits_for_its_result() {
    for seed in 0..10 {
        let tmp = tempfile::tempdir().unwrap();
        let w = World::new(tmp.path()).unwrap();
        let g = impure(1, false);
        let out = w.run(&g, None, seed).unwrap();
        assert_holds(&w, &out, 1);
        let Status::Waiting { ih, gone: None } = status(&out, "hits") else {
            panic!("{:?}", status(&out, "hits"))
        };
        assert_eq!(status(&out, "fig"), &held_by_hits());
        assert_eq!(status(&out, "far"), &held_by_hits());
        assert_eq!(state(&out, "other"), "built");
        assert!(!out.versions[0].1.nodes.iter().any(|(_, s)| s.wrong()));

        let oh = give(&w, *ih);
        let out = w.run(&g, None, seed).unwrap();
        assert_holds(&w, &out, 1);
        assert_eq!(
            states(&out, &["hits", "fig", "far", "other"]),
            ["cached", "built", "built", "cached"]
        );
        let Status::Cached { ih, .. } = status(&out, "hits") else {
            panic!()
        };
        assert_eq!(*ih, JobKind::Impure.ih(&oh));
        assert!(w.builder.runs().iter().all(|r| r.id != "hits"));
    }
}

/// D-197: named on the command line it runs, its result is pinned, and it isn't run again: not
/// for another build, nor when its bytes are gone. Two of them never run at once.
#[test]
fn an_impure_job_runs_where_it_is_named() {
    for seed in 0..20 {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = World::new(tmp.path()).unwrap();
        w.impure = ["hits".to_owned()].into();
        w.builder.script(
            "hits",
            Job {
                behaviour: Behaviour::Differs,
                ..Job::default()
            },
        );
        let g = impure(1, seed % 2 == 0);
        let (plan, _) = w.plan(Version::new(g.clone(), None), seed).unwrap();
        let planned = &plan.nodes.iter().find(|(i, _)| i == "hits").unwrap().1;
        assert!(matches!(planned, Status::Planned { .. }), "{planned:?}");
        let out = w.run(&g, None, seed).unwrap();
        assert_holds(&w, &out, 1);
        let Status::Built { ih, outputs, .. } = status(&out, "hits") else {
            panic!("{:?}", status(&out, "hits"))
        };
        let oh = outputs["out"];
        assert_eq!(*ih, JobKind::Impure.ih(&oh));
        assert_eq!(states(&out, &["fig", "far"]), ["built", "built"]);
        assert!(w.store.running().unwrap().is_empty());

        // Whether it may run or not, and for another version of what needs it.
        for (v, may) in [(1, true), (2, false), (3, true)] {
            w.impure = may.then(|| "hits".to_owned()).into_iter().collect();
            w.builder.forget_runs();
            let out = w.run(&impure(v, false), None, seed).unwrap();
            assert_holds(&w, &out, 1);
            assert_eq!(state(&out, "hits"), "cached");
            assert!(w.builder.runs().iter().all(|r| r.id != "hits"));
        }

        assert!(w.store.trash(&oh).unwrap());
        let out = w.run(&impure(4, false), None, seed).unwrap();
        assert!(
            matches!(status(&out, "hits"), Status::Waiting { gone: Some(g), .. } if *g == oh),
            "{:?}",
            status(&out, "hits")
        );
    }
}

/// D-197: a recipe that another process runs waits for what that one makes.
#[test]
fn an_impure_job_that_runs_elsewhere_waits() {
    let tmp = tempfile::tempdir().unwrap();
    let mut w = World::new(tmp.path()).unwrap();
    let g = impure(1, false);
    let out = w.run(&g, None, 0).unwrap();
    let Status::Waiting { ih, .. } = *status(&out, "hits") else {
        panic!()
    };
    w.impure = ["hits".to_owned()].into();
    let other = w.store.run_alone(&ih, "hits").unwrap().unwrap();
    let out = w.run(&g, None, 0).unwrap();
    assert_eq!(states(&out, &["hits", "fig"]), ["waiting", "held"]);
    assert!(w.builder.runs().iter().all(|r| r.id != "hits"));
    drop(other);
    let out = w.run(&g, None, 0).unwrap();
    assert_eq!(state(&out, "hits"), "built");
}

/// D-197: a pinned result whose bytes are gone matters only once something needs them: then the
/// job waits, and says so. Also through an ephemeral job that would have to be made again
/// from it, in a dry run, and with a remote that has the bytes.
#[test]
fn a_collected_impure_result_is_waited_for_when_needed() {
    for (seed, ephemeral) in (0..20).map(|i| (i, i % 2 == 0)) {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = World::new(tmp.path()).unwrap();
        let g = impure(1, ephemeral);
        let out = w.run(&g, None, seed).unwrap();
        let Status::Waiting { ih: recipe, .. } = *status(&out, "hits") else {
            panic!()
        };
        let oh = give(&w, recipe);
        let out = w.run(&g, None, seed).unwrap();
        if ephemeral {
            let Status::Built { outputs, .. } = status(&out, "e") else {
                panic!()
            };
            assert!(w.store.trash(&outputs["out"]).unwrap());
        }
        assert!(w.store.trash(&oh).unwrap());

        // Nothing needs its bytes.
        let out = w.run(&g, None, seed).unwrap();
        assert_holds(&w, &out, 1);
        assert_eq!(
            states(&out, &["hits", "fig", "far"]),
            ["known", "cached", "cached"]
        );

        // `fig` has to run.
        let gone = Status::Waiting {
            ih: recipe,
            gone: Some(oh),
        };
        let g2 = impure(2, ephemeral);
        let (plan, _) = w.plan(Version::new(g2.clone(), None), seed).unwrap();
        let of = |id: &str| plan.nodes.iter().find(|(i, _)| i == id).unwrap().1.clone();
        assert_eq!((of("hits"), of("fig")), (gone.clone(), held_by_hits()));
        let out = w.run(&g2, None, seed).unwrap();
        assert_holds(&w, &out, 1);
        assert_eq!(status(&out, "hits"), &gone, "seed {seed}");
        assert_eq!(status(&out, "fig"), &held_by_hits(), "seed {seed}");
        assert_eq!(status(&out, "far"), &held_by_hits());
        assert!(
            out.progress
                .iter()
                .any(|(id, s)| id == "hits" && *s == gone)
        );

        // A remote has them.
        if !ephemeral {
            w.remote("r").unwrap();
            let theirs = &w.remotes[0].store;
            let a = theirs.ingest(&w.root.join("made")).unwrap().0;
            assert_eq!(a, oh);
            let ih = theirs.put_recipe(&JobKind::Impure.identity(&oh)).unwrap();
            theirs
                .claim(&ih, &[("out".to_owned(), oh)].into(), None)
                .unwrap();
            let out = w.run(&g2, None, seed).unwrap();
            assert_holds(&w, &out, 1);
            assert_eq!(
                states(&out, &["hits", "fig", "far"]),
                ["cached", "built", "built"]
            );
        }
    }
}
