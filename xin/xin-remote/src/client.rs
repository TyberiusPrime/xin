//! The client of a xin server (D-47, D-48): batched lookups, trusted signatures only, and
//! **down marks**. Any failure (connection, timeout, TLS, an error status, an answer it
//! can't read) marks the remote down for [`DOWN_FOR`], in a file every xin process of the
//! user sees. While marked, lookups don't touch the network and answer a **soft miss**:
//! the caller goes on without the remote but must not remember that answer anywhere. A
//! successful lookup clears the mark.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fs_err as fs;
use serde::{Deserialize, Deserializer, Serialize};
use xin_store::archive::{ArchiveError, Unpacker, tree_from_manifest};
use xin_store::{
    Ih, NixPath, Oh, Opts, Pass, Passed, Report, ScanSpec, Store, StoreError, Value, passed,
    place_atomically_overwrite, sibling_tmp,
};

use crate::proto::{self, Claim, LookupAnswer, ObjectInfo};
use crate::sign::PublicKey;

/// Resumes of one object's stream after broken connections, before giving up.
const MAX_RESUMES: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error(transparent)]
    Store(#[from] Passed<StoreError>),
    #[error(transparent)]
    Archive(#[from] Passed<ArchiveError>),
    #[error("{oh} references Nix paths this machine doesn't have: {}", paths.iter().map(NixPath::as_str).collect::<Vec<_>>().join(" "))]
    MissingNix { oh: Oh, paths: Vec<NixPath> },
    #[error("remote {name}: {why}")]
    Remote { name: String, why: String },
    #[error("{oh}: the server's manifest describes {got}")]
    WrongManifest { oh: Oh, got: Oh },
}

/// What [`Remote::fetch_closure`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fetched {
    pub objects: usize,
    pub bytes: u64,
    /// Times a broken stream was resumed.
    pub resumed: usize,
    /// Bytes received for the content streams (compressed, D-51).
    pub received: u64,
}

pub const DOWN_FOR: Duration = Duration::from_secs(5 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// A content stream that sends nothing for this long is broken (and resumed, D-49).
pub const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// A lookup answers from metadata: a server that takes longer is treated as down.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(xin_store::USER_AGENT)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

/// A remote xin store, as a project declares it.
pub struct Remote {
    pub name: String,
    pub url: String,
    /// Claims count only when signed by one of these.
    pub trusted: Vec<PublicKey>,
    marks: PathBuf,
    /// Down marks are read, not written ([`Remote::reading_marks_only`]).
    marks_read_only: bool,
    agent: ureq::Agent,
    /// For content streams: no overall timeout.
    transfer: ureq::Agent,
}

/// A hit: a claim signed by a trusted key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub outputs: BTreeMap<String, Oh>,
    pub conflicted: bool,
    /// The trusted key that signed it.
    pub key: String,
}

/// The answer to [`Remote::lookup_many`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lookup {
    pub hits: BTreeMap<Ih, Hit>,
    /// The runtime closure of the hits' outputs.
    pub objects: BTreeMap<Oh, ObjectInfo>,
    /// Claims without a trusted signature (misses, but worth reporting).
    pub untrusted: Vec<Ih>,
    /// The remote is down (why): everything not in `hits` is a soft miss.
    pub down: Option<String>,
}

/// The default directory for down marks: `$XDG_CACHE_HOME/xin/down`, else
/// `~/.cache/xin/down`.
pub fn default_marks_dir() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")
        });
    cache.join("xin/down")
}

/// A down mark. Reading wants only `until`; a `why` that isn't a string is "unknown".
#[derive(Serialize, Deserialize)]
struct DownMark {
    #[serde(skip_deserializing)]
    v: u8,
    #[serde(skip_deserializing)]
    url: String,
    until: i64,
    #[serde(default = "unknown", deserialize_with = "why_or_unknown")]
    why: String,
}

fn unknown() -> String {
    "unknown".into()
}

fn why_or_unknown<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Str(w) => w,
        _ => unknown(),
    })
}

fn now_s() -> i64 {
    jiff::Timestamp::now().as_second()
}

impl Remote {
    /// `marks`: where down marks live ([`default_marks_dir`] normally).
    pub fn new(name: &str, url: &str, trusted: Vec<PublicKey>, marks: &Path) -> Remote {
        let agent = agent(LOOKUP_TIMEOUT);
        let transfer = ureq::Agent::config_builder()
            .user_agent(xin_store::USER_AGENT)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_per_read(Some(STALL_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();
        Remote {
            transfer,
            name: name.to_owned(),
            url: url.trim_end_matches('/').to_owned(),
            trusted,
            marks: marks.to_owned(),
            marks_read_only: false,
            agent,
        }
    }

    /// Read down marks, but never write or clear one: a dry run (D-147) leaves no trace.
    pub fn reading_marks_only(mut self) -> Remote {
        self.marks_read_only = true;
        self
    }

    /// Use another lookup timeout than [`LOOKUP_TIMEOUT`].
    pub fn with_lookup_timeout(mut self, timeout: Duration) -> Remote {
        self.agent = agent(timeout);
        self
    }

    /// The down mark of this remote: keyed by its URL.
    pub fn mark_path(&self) -> PathBuf {
        self.marks
            .join(&blake3::hash(self.url.as_bytes()).to_hex()[..32])
    }

    /// Why the remote is marked down, if it is and the mark hasn't expired.
    pub fn down(&self) -> Option<String> {
        let data = fs::read(self.mark_path()).ok()?;
        let DownMark { until, why, .. } = xin_store::from_slice(&data).ok()?;
        if until <= now_s() {
            return None;
        }
        Some(format!("{why} (marked down for {}s more)", until - now_s()))
    }

    /// Mark it down for [`DOWN_FOR`]. Best effort: a mark that can't be written only costs
    /// the next process one more failed attempt.
    fn mark_down(&self, why: &str) {
        if self.marks_read_only {
            return;
        }
        let until = now_s() + DOWN_FOR.as_secs() as i64;
        let mark = DownMark {
            v: 1,
            url: self.url.clone(),
            until,
            why: why.to_owned(),
        };
        let Ok(v) = xin_store::to_value(&mark) else {
            return;
        };
        let path = self.mark_path();
        let _ = fs::create_dir_all(&self.marks).and_then(|()| {
            place_atomically_overwrite(&sibling_tmp(&path), &path, &v.pretty(), Opts::default())
        });
    }

    fn clear_mark(&self) {
        if self.marks_read_only {
            return;
        }
        let _ = fs::remove_file(self.mark_path());
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        let url = format!("{}{path}", self.url);
        let mut resp = self
            .agent
            .post(&url)
            .header("Content-Type", "application/json")
            .send(body.pretty())
            .map_err(|e| format!("{url}: {e}"))?;
        let status = resp.status().as_u16();
        let data = resp
            .body_mut()
            .with_config()
            .limit(1 << 30)
            .read_to_vec()
            .map_err(|e| format!("{url}: {e}"))?;
        let v = Value::decode_lenient(&data)
            .map_err(|e| format!("{url}: status {status}, unreadable answer: {e}"))?;
        if status != 200 {
            let why = match &v {
                Value::Object(m) => match m.get("error") {
                    Some(Value::Str(e)) => e.clone(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            return Err(format!("{url}: status {status} {why}"));
        }
        Ok(v)
    }

    /// Look up `ihs` (D-47: one request per [`proto::MAX_LOOKUP`] of them). Never an
    /// error: a failure marks the remote down and is reported in [`Lookup::down`].
    pub fn lookup_many(&self, ihs: &[Ih]) -> Lookup {
        let mut out = Lookup::default();
        if ihs.is_empty() {
            return out;
        }
        if let Some(why) = self.down() {
            out.down = Some(why);
            return out;
        }
        for chunk in ihs.chunks(proto::MAX_LOOKUP) {
            let answer = proto::lookup_request(chunk)
                .map_err(|e| e.to_string())
                .and_then(|req| self.post("/v1/lookup", &req))
                .and_then(|v| {
                    LookupAnswer::from_value(&v)
                        .map_err(|e| format!("{}: bad answer: {e}", self.url))
                });
            let answer = match answer {
                Ok(a) => a,
                Err(why) => {
                    self.mark_down(&why);
                    out.down = Some(why);
                    return out;
                }
            };
            for (
                ih,
                Claim {
                    outputs,
                    conflicted,
                    sigs,
                },
            ) in answer.hits
            {
                let signer = self
                    .trusted
                    .iter()
                    .find(|k| sigs.iter().any(|s| k.verify_claim(&ih, &outputs, s)));
                match signer {
                    Some(k) => {
                        out.hits.insert(
                            ih,
                            Hit {
                                outputs,
                                conflicted,
                                key: k.name.clone(),
                            },
                        );
                    }
                    None => out.untrusted.push(ih),
                }
            }
            // Keep only the closure of trusted hits.
            out.objects.extend(answer.objects);
        }
        let mut wanted: Vec<Oh> = out
            .hits
            .values()
            .flat_map(|h| h.outputs.values().copied())
            .collect();
        let mut keep = std::collections::BTreeSet::new();
        while let Some(oh) = wanted.pop() {
            if keep.insert(oh)
                && let Some(o) = out.objects.get(&oh)
            {
                wanted.extend(o.refs.iter().copied());
            }
        }
        out.objects.retain(|oh, _| keep.contains(oh));
        self.clear_mark();
        out
    }

    fn get_json(&self, path: &str) -> Result<Value, Failure> {
        let url = format!("{}{path}", self.url);
        let mut resp = self
            .agent
            .get(&url)
            .call()
            .map_err(|e| format!("{url}: {e}"))?;
        let status = resp.status().as_u16();
        let data = resp
            .body_mut()
            .with_config()
            .limit(1 << 30)
            .read_to_vec()
            .map_err(|e| format!("{url}: {e}"))?;
        if status != 200 {
            return Err(Failure::of_status(&url, status));
        }
        Ok(Value::decode_lenient(&data).map_err(|e| format!("{url}: unreadable answer: {e}"))?)
    }

    /// Marks the remote down, unless it only doesn't have what we asked for (D-47).
    fn failed(&self, why: Failure) -> FetchError {
        let why = match why {
            Failure::Missing(why) => why,
            Failure::Down(why) => {
                self.mark_down(&why);
                why
            }
        };
        FetchError::Remote {
            name: self.name.clone(),
            why,
        }
    }

    /// Download `ohs` and their closure into `store` (D-49): references first, each object
    /// from its manifest (which must rebuild exactly the OH asked for) and content stream,
    /// resumed where a broken connection left it, then committed like any object (it must
    /// hash the same). Objects `store` has are skipped. The Nix paths they reference must be
    /// on this machine already.
    pub fn fetch_closure(
        &self,
        store: &Store,
        ohs: impl IntoIterator<Item = Oh>,
    ) -> Result<Fetched, Report<FetchError>> {
        if let Some(why) = self.down() {
            return Err(Report::new(FetchError::Remote {
                name: self.name.clone(),
                why,
            }));
        }
        let mut done = std::collections::BTreeSet::new();
        let mut stats = Fetched::default();
        for oh in ohs {
            self.fetch_one(store, oh, &mut done, &mut stats)?;
        }
        Ok(stats)
    }

    fn fetch_one(
        &self,
        store: &Store,
        oh: Oh,
        done: &mut std::collections::BTreeSet<Oh>,
        stats: &mut Fetched,
    ) -> Result<(), Report<FetchError>> {
        if !done.insert(oh) {
            return Ok(());
        }
        store.protect([oh]).pass()?;
        if store.has_object(&oh) {
            return Ok(());
        }
        let manifest = self
            .get_json(&format!("/v1/m/{oh}"))
            .map_err(|why| self.failed(why))?;
        let node = tree_from_manifest(&manifest).pass()?;
        if node.oh() != oh {
            return Err(Report::new(FetchError::WrongManifest {
                oh,
                got: node.oh(),
            }));
        }
        let strings = |k: &str| -> Vec<String> {
            match &manifest {
                Value::Object(m) => match m.get(k) {
                    Some(Value::Array(a)) => a
                        .iter()
                        .filter_map(|v| {
                            if let Value::Str(s) = v {
                                Some(s.clone())
                            } else {
                                None
                            }
                        })
                        .collect(),
                    _ => vec![],
                },
                _ => vec![],
            }
        };
        let refs: Vec<Oh> = strings("refs")
            .iter()
            .filter_map(|s| Oh::parse(s).ok())
            .collect();
        let nix: Vec<NixPath> = strings("nix_refs")
            .iter()
            .filter_map(|s| NixPath::new(s).ok())
            .collect();
        let missing: Vec<NixPath> = nix
            .iter()
            .filter(|p| !store.nix_available(p))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(Report::new(FetchError::MissingNix { oh, paths: missing }));
        }
        for r in &refs {
            self.fetch_one(store, *r, done, stats)?;
        }
        // What an earlier process received is kept (D-51); another one downloading it
        // right now is waited for.
        let partial = store.partial(&oh).pass()?;
        if store.has_object(&oh) {
            partial.finish();
            return Ok(());
        }
        let mut u = match Unpacker::resume(partial.payload(), &node) {
            Ok(u) => u,
            Err(_) => {
                // Something unexpected is there (an older layout, a file where a
                // directory goes): start over.
                partial.discard().pass::<StoreError>().pass()?;
                Unpacker::new(partial.payload(), &node).pass()?
            }
        };
        let mut resumes = usize::from(u.offset() > 0);
        let mut retries = 0;
        while !u.done() {
            let before = u.offset();
            match self.stream_into(&oh, &mut u, &mut stats.received) {
                Ok(()) => {}
                Err(StreamError::Archive(e)) => {
                    let _ = partial.discard();
                    return Err(passed(e));
                }
                Err(StreamError::Transport(why)) => {
                    // Resume a stream that made progress; a dead one marks the remote
                    // down. What arrived stays for the next attempt.
                    if u.offset() == before || retries == MAX_RESUMES {
                        return Err(Report::new(self.failed(why)));
                    }
                    retries += 1;
                    resumes += 1;
                }
            }
        }
        drop(u);
        let stage = store.stage().pass()?;
        fs::rename(partial.payload(), stage.payload())
            .pass::<StoreError>()
            .pass()?;
        partial.finish();
        let scan = ScanSpec {
            candidates: refs.iter().map(|r| r.digest).collect(),
            nix: nix.into_iter().map(|p| (p.hash_part(), p)).collect(),
            forbidden: Vec::new(),
        };
        let got = store.commit(&stage, &scan).pass()?.oh;
        if got != oh {
            return Err(passed(StoreError::Invalid(format!(
                "{oh} downloaded from {} hashes as {got}",
                self.url
            ))));
        }
        stats.objects += 1;
        stats.bytes += node.total_size();
        stats.resumed += resumes;
        Ok(())
    }

    /// Feed `u` from the content stream at its offset until the stream ends; `received`
    /// counts the bytes that came over the wire.
    fn stream_into(
        &self,
        oh: &Oh,
        u: &mut Unpacker,
        received: &mut u64,
    ) -> Result<(), StreamError> {
        let url = format!("{}/v1/o/{oh}?offset={}", self.url, u.offset());
        let resp = self
            .transfer
            .get(&url)
            .header("Accept-Encoding", "zstd")
            .call()
            .map_err(|e| StreamError::Transport(format!("{url}: {e}").into()))?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(StreamError::Transport(Failure::of_status(&url, status)));
        }
        let zstd = resp
            .headers()
            .get("Content-Encoding")
            .is_some_and(|v| v.as_bytes() == b"zstd");
        let raw = Counting {
            inner: resp.into_body().into_reader(),
            n: received,
        };
        let mut r: Box<dyn Read + '_> = match zstd {
            true => Box::new(
                zstd::stream::read::Decoder::new(raw)
                    .map_err(|e| StreamError::Transport(format!("{url}: zstd: {e}").into()))?,
            ),
            false => Box::new(raw),
        };
        let mut buf = vec![0u8; 1 << 20];
        loop {
            match r.read(&mut buf) {
                Ok(0) if u.done() => return Ok(()),
                Ok(0) => {
                    return Err(StreamError::Transport(
                        format!("{url}: ended at {}", u.offset()).into(),
                    ));
                }
                Ok(n) => u.write(&buf[..n]).map_err(StreamError::Archive)?,
                Err(e) => return Err(StreamError::Transport(format!("{url}: {e}").into())),
            }
        }
    }
}

/// Counts the bytes read through it.
struct Counting<'a, R> {
    inner: R,
    n: &'a mut u64,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        *self.n += n as u64;
        Ok(n)
    }
}

/// Why a request for an object failed.
enum Failure {
    /// The server doesn't have it (any more): a miss.
    Missing(String),
    /// Anything else: the server counts as down.
    Down(String),
}

impl Failure {
    fn of_status(url: &str, status: u16) -> Failure {
        let why = format!("{url}: status {status}");
        match status {
            404 => Failure::Missing(why),
            _ => Failure::Down(why),
        }
    }
}

impl From<String> for Failure {
    fn from(why: String) -> Failure {
        Failure::Down(why)
    }
}

enum StreamError {
    Transport(Failure),
    Archive(Report<ArchiveError>),
}
