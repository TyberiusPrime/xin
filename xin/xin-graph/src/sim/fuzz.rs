//! Random scenarios (resolution spec, Part IV): small worlds, written in the scenario
//! language, so a failing one can be printed, pasted into a test and shrunk by hand.

use std::fmt::Write;

/// A seeded generator (splitmix64): the same seed, the same scenario, everywhere.
pub struct Generator {
    state: u64,
}

impl Generator {
    pub fn new(seed: u64) -> Self {
        Generator { state: seed }
    }

    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number in `0..n` (`n` > 0).
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    /// True with `percent` % probability.
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }

    fn pick<'a>(&mut self, from: &'a [String]) -> &'a str {
        &from[self.below(from.len())]
    }
}

/// A random scenario: up to 8 build nodes and 2 fetches, 2 remotes and an attached store
/// (some builds placed in it), jobs that fail or don't reproduce, collected outputs, remotes
/// that are down or whose downloads fail, URLs that change or go, and new versions arriving
/// while a run goes on. `confluent` when nothing in it may make the results depend on the
/// order of events (no `differs`, no failing downloads, no URL that changes or goes).
pub fn generate(g: &mut Generator) -> String {
    let mut s = String::new();
    let n = 2 + g.below(7);
    let ids: Vec<String> = (0..n).map(|i| format!("n{i}")).collect();
    let mut calm = true;
    let mut body = String::new();
    let fetches: Vec<String> = (0..g.below(3)).map(|i| format!("f{i}")).collect();
    let attached: Vec<String> = (0..g.below(2)).map(|i| format!("a{i}")).collect();
    for f in &fetches {
        let _ = writeln!(body, "fetch {f}");
    }
    for (i, id) in ids.iter().enumerate() {
        let mut inputs = vec![];
        for f in &fetches {
            if g.chance(30) {
                inputs.push(f.clone());
            }
        }
        for earlier in &ids[..i] {
            if inputs.len() < 3 && g.chance(35) {
                inputs.push(earlier.clone());
            }
        }
        let _ = write!(body, "node {id}");
        if !inputs.is_empty() {
            let _ = write!(body, " <- {}", inputs.join(" "));
        }
        if g.chance(20) {
            body.push_str(" ephemeral");
        }
        if !attached.is_empty() && g.chance(25) {
            let _ = write!(body, " in {}", g.pick(&attached));
        }
        body.push('\n');
        let behaviour = match g.below(20) {
            0 | 1 => "fails".to_owned(),
            2 => {
                calm = false;
                "differs".to_owned()
            }
            3..=5 => format!("fixed x{}", g.below(2)),
            _ => "ok".to_owned(),
        };
        let refs: Vec<&String> = inputs.iter().filter(|_| g.chance(40)).collect();
        let _ = write!(body, "job {id} {behaviour}");
        if !refs.is_empty() {
            let refs: Vec<&str> = refs.iter().map(|r| r.as_str()).collect();
            let _ = write!(body, " refs {}", refs.join(" "));
        }
        body.push('\n');
    }
    let remotes: Vec<String> = (0..g.below(3)).map(|i| format!("r{i}")).collect();
    for r in &remotes {
        let _ = writeln!(body, "remote {r}");
    }
    for a in &attached {
        let readonly = if g.chance(20) { " readonly" } else { "" };
        let _ = writeln!(body, "attach {a}{readonly}");
    }
    let stores: Vec<String> = remotes.iter().chain(&attached).cloned().collect();
    let all: Vec<String> = ids.iter().chain(&fetches).cloned().collect();
    for round in 0..1 + g.below(3) {
        // Set the world up: fill stores, collect outputs, change jobs, script the remotes.
        for _ in 0..g.below(5) {
            match g.below(7) {
                0 if !stores.is_empty() => {
                    let st = g.pick(&stores).to_owned();
                    let _ = writeln!(body, "fill {st}");
                }
                1 if round > 0 || !stores.is_empty() => {
                    let id = g.pick(&all).to_owned();
                    if !stores.is_empty() && g.chance(30) {
                        let st = g.pick(&stores).to_owned();
                        let _ = writeln!(body, "trash {id} in {st}");
                    } else {
                        let _ = writeln!(body, "trash {id}");
                    }
                }
                2 => {
                    let id = g.pick(&all).to_owned();
                    let _ = writeln!(body, "change {id}");
                }
                3 if !remotes.is_empty() => {
                    let r = g.pick(&remotes).to_owned();
                    if g.chance(30) {
                        let _ = writeln!(body, "down {r} from {}", g.below(4));
                    } else {
                        let _ = writeln!(body, "down {r} {}", g.below(4));
                    }
                }
                4 if !remotes.is_empty() => {
                    calm = false;
                    let r = g.pick(&remotes).to_owned();
                    let id = g.pick(&all).to_owned();
                    let _ = writeln!(body, "fail {r} {id} {}", 1 + g.below(2));
                }
                5 if !fetches.is_empty() => {
                    let f = g.pick(&fetches).to_owned();
                    let what = ["changes", "gone", "back"][g.below(3)];
                    // Whether a remote that is down for some lookup answered decides then if
                    // the fetch can be had at all: that depends on the order of events.
                    calm &= what == "back";
                    let _ = writeln!(body, "upstream {f} {what}");
                }
                _ => {}
            }
        }
        if g.chance(30) {
            let id = g.pick(&ids).to_owned();
            let id = if g.chance(20) {
                g.pick(&all).to_owned()
            } else {
                id
            };
            let _ = writeln!(body, "version after {} change {id}", g.below(6));
        }
        if g.chance(20) {
            let a = g.pick(&ids).to_owned();
            let _ = writeln!(body, "run {a}");
        } else {
            body.push_str("run\n");
        }
    }
    s.push_str("seeds 3\n");
    if calm {
        s.push_str("confluent\n");
    }
    s.push_str(&body);
    s
}
