//! How fast a machine's CPUs are, next to another's (D-211): a fixed load, measured once per
//! machine.
//!
//! All CPUs work at once, as in a build: one alone runs faster than it would then. Time is each
//! thread's CPU time, so what else runs there takes little away.

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fs_err as fs;
use xin_store::{Store, Value};

use crate::format::Cpus;
use crate::sched::Budget;

/// The speed of this machine; those of others are relative to it.
pub const SAME: u32 = 1000;
/// What a job's run time gains from more CPUs: `cpus^0.9`, so 1.87 times as fast with twice as
/// many. Nobody knows it of a job; few do better.
const SCALING: f64 = 0.9;
/// Raised when the load changes: results are compared between machines.
const LOAD: i64 = 1;
/// CPU time of each part of the load in a round, per thread.
const PART: Duration = Duration::from_millis(20);
/// … and how long it may take on a machine that is busy.
const AT_MOST: Duration = Duration::from_millis(100);
/// Each CPU's best round counts: what disturbs it (a job on the other half of its core, another
/// VM on the host) only makes it slower, by half at times, and for a while.
const ROUNDS: usize = 16;
/// It is measured so often, in as many builds.
const TIMES: i64 = 5;

/// What `need` has of a machine with `cpus` CPUs.
pub(crate) fn count(need: Cpus, cpus: usize) -> usize {
    match need {
        Cpus::Count(n) => n,
        Cpus::All | Cpus::Exclusive => cpus,
    }
}

/// How much a job gets done with `cpus` CPUs of `speed`: its run time is the inverse.
pub(crate) fn power(cpus: usize, speed: u32) -> f64 {
    f64::from(speed.max(1)) * (cpus.max(1) as f64).powf(SCALING)
}

/// `there` next to `here`, two [`measure`]ments.
pub(crate) fn relative(there: u64, here: u64) -> u32 {
    let r = there as f64 / here.max(1) as f64 * f64::from(SAME);
    r.round().clamp(1.0, 1e6) as u32
}

/// How fast this machine is, with `cpus` busy at once, and whether that is news. It is measured the
/// first time, and again while the next builds run, which nothing waits for: the best counts, as
/// what disturbs it may last longer than a measurement. It is kept in `store`'s cache until the
/// CPU, their number or xin changes.
pub(crate) fn measured(store: &Store, cpus: &[usize]) -> (u64, bool) {
    let path: PathBuf = store.root().join("cache/speed.json");
    let of = Value::object([
        ("load", Value::Int(LOAD)),
        ("cpu", Value::str(cpu_model())),
        ("cpus", Value::Int(cpus.len() as i64)),
        ("xin", Value::str(env!("CARGO_PKG_VERSION"))),
    ]);
    let Some(known) = Known::read(&path, &of) else {
        let score = measure(cpus);
        let known = Known {
            score,
            times: 1,
            said: true,
        };
        known.write(&path, of);
        return (score, true);
    };
    if known.times < TIMES {
        let (path, of, cpus) = (path.clone(), of.clone(), cpus.to_vec());
        std::thread::spawn(move || known.again(measure(&cpus)).write(&path, of));
    } else if !known.said {
        Known {
            said: true,
            ..known
        }
        .write(&path, of);
    }
    (known.score, !known.said)
}

/// What `cache/speed.json` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Known {
    score: u64,
    /// How often it was measured.
    times: i64,
    /// Whether the user heard of it.
    said: bool,
}

impl Known {
    fn read(path: &Path, of: &Value) -> Option<Known> {
        let Value::Object(v) = Value::decode_lenient(&fs::read(path).ok()?).ok()? else {
            return None;
        };
        match (v.get("of"), v.get("score"), v.get("times")) {
            (Some(o), Some(Value::Int(score)), Some(Value::Int(times)))
                if o == of && *score > 0 =>
            {
                Some(Known {
                    score: *score as u64,
                    times: *times,
                    said: v.get("said") == Some(&Value::Bool(true)),
                })
            }
            _ => None,
        }
    }

    /// Measured once more, after the user heard of it. A little more is no news.
    fn again(self, score: u64) -> Known {
        Known {
            score: score.max(self.score),
            times: self.times + 1,
            said: score <= self.score + self.score / 20,
        }
    }

    /// A cache: without it, it is measured again.
    fn write(self, path: &Path, of: Value) {
        let v = Value::object([
            ("of", of),
            ("score", Value::Int(self.score as i64)),
            ("times", Value::Int(self.times)),
            ("said", Value::Bool(self.said)),
        ]);
        // Another build may read it, or write its own.
        let new = path.with_extension(format!("{}.tmp", xin_store::store::new_uuid()));
        if fs::write(&new, v.pretty()).is_err() || fs::rename(&new, path).is_err() {
            let _ = fs::remove_file(&new);
        }
    }
}

/// [`measured`], of the machine the build runs on.
pub(crate) fn here(store: &Store) -> (u64, bool) {
    measured(store, &Budget::detect().cpus)
}

fn cpu_model() -> String {
    let text = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let line = text.lines().find(|l| l.starts_with("model name"));
    let model = line.and_then(|l| l.split_once(':'));
    model.map_or_else(String::new, |(_, m)| m.trim().to_owned())
}

/// Run the load on all of `cpus` at once: what one of them gets done, in no unit. Some machines
/// have faster and slower ones: the mean.
fn measure(cpus: &[usize]) -> u64 {
    let scores: Vec<f64> = std::thread::scope(|s| {
        let on = |cpu: usize| {
            s.spawn(move || {
                stay_on(cpu);
                load(cpu)
            })
        };
        let threads: Vec<_> = cpus.iter().map(|cpu| on(*cpu)).collect();
        threads.into_iter().filter_map(|t| t.join().ok()).collect()
    });
    let mean = scores.iter().sum::<f64>() / scores.len().max(1) as f64;
    mean.round().max(1.0) as u64
}

/// This thread runs on `cpu` only. If that can't be, it is measured wherever it runs.
fn stay_on(cpu: usize) {
    if cpu < libc::CPU_SETSIZE as usize {
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(cpu, &mut set);
            libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
        }
    }
}

/// The CPU time of this thread.
fn cpu_time() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // It can't fail for a clock that Linux always has.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// How often `f` runs in a second of CPU time.
fn rate(mut f: impl FnMut()) -> f64 {
    let (start, began) = (cpu_time(), Instant::now());
    let mut n = 0u32;
    loop {
        f();
        n += 1;
        let used = cpu_time() - start;
        if used >= PART || began.elapsed() >= AT_MOST {
            return f64::from(n) / used.as_secs_f64().max(1e-6);
        }
    }
}

/// Integers with branches, floating point, and memory beyond the small caches: the geometric
/// mean, so each counts the same.
fn load(seed: usize) -> f64 {
    let mut x = 0x9e37_79b9_7f4a_7c15 ^ (seed as u64 + 1);
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut counts = [0u32; 1024];
    let mut integers = || {
        for _ in 0..20_000 {
            let r = next();
            let c = &mut counts[(r >> 54) as usize];
            *c = if r & 1 == 0 {
                c.wrapping_add(r as u32)
            } else {
                c.rotate_left(3) ^ 5
            };
        }
        black_box(&counts);
    };

    let (a, mut b) = ([1.000_001f64; 512], [0.5f64; 512]);
    let mut floats = || {
        for _ in 0..40 {
            for (b, a) in b.iter_mut().zip(&a) {
                *b = *b * *a + 1e-9;
            }
        }
        black_box(&mut b);
    };

    // One cycle through 4 MiB, in no order.
    let mut cycle: Vec<u32> = (0..1 << 20).collect();
    let mut r = seed as u64 + 1;
    for i in (1..cycle.len()).rev() {
        r = r.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        cycle.swap(i, (r >> 33) as usize % i);
    }
    let mut at = 0u32;
    let mut memory = || {
        for _ in 0..5_000 {
            at = cycle[at as usize];
        }
        black_box(at);
    };
    let mut best = [0f64; 3];
    for _ in 0..ROUNDS {
        let now = [rate(&mut integers), rate(&mut floats), rate(&mut memory)];
        for (best, now) in best.iter_mut().zip(now) {
            *best = best.max(now);
        }
    }
    best.iter().product::<f64>().cbrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_cpus_gain_a_little_less() {
        let p = |n, s| power(n, s) / power(1, SAME);
        assert_eq!(p(1, 1600), 1.6);
        assert!((p(2, SAME) - 1.866).abs() < 0.001);
        assert!((p(64, SAME) / p(4, SAME) - 12.126).abs() < 0.001);
        // The same number of CPUs: only the speed counts.
        assert!((power(8, 1500) / power(8, SAME) - 1.5).abs() < 1e-9);
        assert_eq!(count(Cpus::Count(3), 64), 3);
        assert_eq!(count(Cpus::All, 64), 64);
        assert_eq!(relative(300, 200), 1500);
        assert_eq!(relative(300, 0), 300_000);
        assert_eq!(relative(0, 7), 1);
    }

    #[test]
    fn a_machine_is_measured_a_few_times() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("store"), Default::default()).unwrap();
        let path = store.root().join("cache/speed.json");
        let times = || {
            let Ok(Value::Object(v)) = Value::decode_lenient(&fs::read(&path).unwrap()) else {
                panic!()
            };
            v["times"].clone()
        };
        let (mut last, new) = measured(&store, &[0]);
        assert!(new && last > 0);
        for n in 2..=TIMES {
            // What is known is the answer; the next one may be better.
            let (score, _) = measured(&store, &[0]);
            assert!(score >= last);
            last = score;
            while times() != Value::Int(n) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let (best, _) = measured(&store, &[0]);
        assert_eq!(measured(&store, &[0]), (best, false));
        assert_eq!(times(), Value::Int(TIMES));
        // Another machine, as far as is known.
        assert!(measured(&store, &[0, 1]).1);
        fs::write(&path, "{").unwrap();
        assert!(measured(&store, &[0]).1);
    }

    #[test]
    fn a_disturbed_measurement_is_forgotten() {
        let k = |score, times, said| Known { score, times, said };
        assert_eq!(k(600, 1, true).again(1000), k(1000, 2, false));
        assert_eq!(k(1000, 2, true).again(600), k(1000, 3, true));
        assert_eq!(k(1000, 3, true).again(1040), k(1040, 4, true));
    }
}
