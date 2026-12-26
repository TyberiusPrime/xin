//! `fetch` nodes (D-17, D-30, D-39): downloads by URL and checkouts of git repositories,
//! run by xin outside the sandbox (with network). Not user code: the fetchers are
//! declarative (`curl`, `git`, `tar` on the host do the work).
//!
//! Identity: what the content *is*, never where it came from (D-17):
//! - URL: `{kind: fetch, type: url, sha256, unpack, strip}`, and the `name` a file is stored
//!   under (D-182), if it has one
//! - git: `{kind: fetch, type: git, commit, submodules}`
//!
//! If the graph doesn't say (no `sha256`, a branch or tag instead of a commit), the
//! first fetch pins it in the lock file (TOFU, D-23). Later fetches must give the same
//! result: a mismatch is a hard error. Every fetch is realised like a job (IH → OH),
//! so a second project asking for the same sha256 or commit gets a cache hit.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::process::Command;
use std::time::{Duration, Instant};

use jiff::Timestamp;

use base64::Engine;
use fs_err as fs;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use xin_store::{
    AttachedHit, Ih, LockError, LockFile, Log, Oh, Pass, Passed, Report, ScanSpec, Stage, Store,
    StoreError, Value, from_value, passed, to_value,
};

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error(transparent)]
    Store(#[from] Passed<StoreError>),
    #[error(transparent)]
    Lock(#[from] Passed<LockError>),
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
    #[error("{0}")]
    Invalid(String),
    // The command, then its error on lines of their own: it is shown as a job's failure.
    #[error("`{cmd}`\n{stderr}")]
    Failed { cmd: String, stderr: String },
    #[error("{what}: expected {expected}, got {got}{}", mismatch_hint(*pinned, *others))]
    Mismatch {
        what: String,
        expected: String,
        got: String,
        pinned: bool,
        /// Other URLs (mirrors, D-88) are listed: they aren't tried, as content that differs
        /// from the pin is an error, but they may still serve it.
        others: bool,
    },
}

type Result<T, E = Report<FetchError>> = std::result::Result<T, E>;

/// What to do about a mismatch: a mirror that serves other content is taken out of the list
/// by hand (D-88); re-pinning would pin that content.
fn mismatch_hint(pinned: bool, others: bool) -> &'static str {
    match (pinned, others) {
        (_, true) => {
            " (this URL serves other content, which isn't a reason to try the next: if another URL in the list still serves the pinned content, remove this one)"
        }
        (true, false) => {
            " (pinned in xin.lock: upstream changed? `xin lock update <job>` to re-pin)"
        }
        (false, false) => "",
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unpack {
    /// The downloaded file itself is the object.
    None,
    /// A tar archive (any compression `tar` detects), minus `strip` leading components.
    Tar { strip: u32 },
    /// A zip archive, minus `strip` leading components. Unpacked by xin itself (no `unzip`
    /// on the host needed): files, directories, symlinks and the executable bit.
    Zip { strip: u32 },
    /// A compressed file, decompressed by xin itself (D-150): gzip (bgzip too), bzip2, xz
    /// or zstd, told apart by their magic bytes; every member, stream or frame of it.
    Decompress,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchSpec {
    Url {
        url: String,
        /// More URLs for the same file, tried in order when the ones before fail to
        /// download (D-88). Not part of the lock key: adding one keeps the pin.
        mirrors: Vec<String>,
        /// Expected SHA-256 of the downloaded file (hex or SRI `sha256-…`).
        sha256: Option<String>,
        unpack: Unpack,
        /// The output is a directory holding the file (`Unpack::None` or `Decompress`) under
        /// this name (D-182). `None`: the bare file. Not part of the lock key: the pin is of
        /// the download.
        name: Option<String>,
        http: Http,
    },
    Git {
        url: String,
        /// A commit, branch or tag; `None` is the remote's default branch.
        rev: Option<String>,
        submodules: bool,
        http: Http,
    },
}

/// What a fetch tells the server beyond the URL (D-120): for servers that turn away
/// `xin/<version>` or want a header. Not part of the identity or the lock key: they change
/// how the content is asked for, not what it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Http {
    /// Replaces `xin/<version>` as the `User-Agent`.
    pub user_agent: Option<String>,
    /// More request headers, name → value.
    pub headers: BTreeMap<String, String>,
}

impl Http {
    /// Header names are HTTP tokens; values and the user agent are one line. `User-Agent`
    /// is set with `user_agent`, not as a header. The error names the field at fault.
    pub fn check(&self) -> std::result::Result<(), (String, String)> {
        let one_line = |v: &str| !v.chars().any(|c| matches!(c, '\r' | '\n' | '\0'));
        if let Some(ua) = &self.user_agent
            && (ua.trim().is_empty() || !one_line(ua))
        {
            return Err(("user_agent".into(), "expected one non-empty line".into()));
        }
        for (k, v) in &self.headers {
            let at = format!("headers.{k}");
            let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
            if k.is_empty() || !k.chars().all(token) {
                return Err((at, "not a header name".into()));
            }
            if k.eq_ignore_ascii_case("user-agent") {
                return Err((at, "set it with `user_agent`".into()));
            }
            if !one_line(v) {
                return Err((at, "expected one line".into()));
            }
        }
        Ok(())
    }

    fn user_agent(&self) -> &str {
        self.user_agent.as_deref().unwrap_or(xin_store::USER_AGENT)
    }

    /// curl's arguments for them.
    fn curl_args(&self) -> Vec<String> {
        let mut a = vec!["--user-agent".to_owned(), self.user_agent().to_owned()];
        for (k, v) in &self.headers {
            a.push("--header".into());
            a.push(format!("{k}: {v}"));
        }
        a
    }

    /// git's `-c` arguments for them (http(s) remotes).
    fn git_args(&self) -> Vec<String> {
        let mut a = vec![
            "-c".to_owned(),
            format!("http.userAgent={}", self.user_agent()),
        ];
        for (k, v) in &self.headers {
            a.push("-c".into());
            a.push(format!("http.extraHeader={k}: {v}"));
        }
        a
    }
}

/// How a fetch was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Known content, already in the store: no network.
    Cached,
    /// Downloaded; the content was already pinned (in the graph or the lock).
    Downloaded,
    /// Downloaded for the first time and pinned in the lock (TOFU).
    Pinned,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetched {
    pub oh: Oh,
    pub ih: Ih,
    pub how: How,
    /// The sha256 (URL) or commit (git) that identifies the content.
    pub pin: String,
    /// The attached store it was glued in from, if it was (D-42).
    pub from: Option<String>,
    /// Downloaded from its source: how long that took.
    pub download: Option<Download>,
}

/// How a download went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Download {
    /// The whole fetch: transfer, check, unpacking and commit.
    pub wall: Duration,
    /// The bytes received, as sent (before unpacking), and how long receiving them took.
    /// `None` for git, which doesn't say.
    pub received: Option<(u64, Duration)>,
}

/// The server a URL names (D-121): its host, lowercase, without user or port. git's
/// `[user@]host:path` too. `None` for a local file or path (`file://`, `/srv/repo`, `~/repo`),
/// which no server answers.
pub fn url_host(url: &str) -> Option<String> {
    let rest = match url.split_once("://") {
        Some((scheme, rest)) if !scheme.eq_ignore_ascii_case("file") => rest,
        Some(_) => return None,
        // scp-like: a `:` before any `/`.
        None => match url.split_once(':') {
            Some((host, _)) if !host.is_empty() && !host.contains('/') => host,
            _ => return None,
        },
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host_port.strip_prefix('[') {
        // An IPv6 address: `[::1]:8080`.
        Some(v6) => v6.split_once(']').map_or(v6, |(h, _)| h),
        None => host_port.split(':').next().unwrap_or(""),
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

impl FetchSpec {
    /// The servers this fetch may ask (D-121): each URL's host, mirrors included.
    pub fn hosts(&self) -> BTreeSet<String> {
        match self {
            FetchSpec::Url { url, mirrors, .. } => std::iter::once(url)
                .chain(mirrors)
                .filter_map(|u| url_host(u))
                .collect(),
            FetchSpec::Git { url, .. } => url_host(url).into_iter().collect(),
        }
    }

    /// The lock key: the unpinned spec, URL included (D-23).
    pub fn lock_key(&self) -> Value {
        #[derive(Serialize)]
        #[serde(tag = "kind")]
        enum Key<'a> {
            #[serde(rename = "fetch")]
            Url { url: &'a str, unpack: &'a Unpack },
            #[serde(rename = "fetch-git")]
            Git {
                url: &'a str,
                rev: &'a Option<String>,
                submodules: bool,
            },
        }
        let key = match self {
            FetchSpec::Url { url, unpack, .. } => Key::Url { url, unpack },
            FetchSpec::Git {
                url,
                rev,
                submodules,
                ..
            } => Key::Git {
                url,
                rev,
                submodules: *submodules,
            },
        };
        to_value(&key).expect("a key is plain data")
    }

    /// The pin given in the graph itself, normalized: sha256 hex or a full commit.
    fn explicit_pin(&self) -> Result<Option<String>> {
        match self {
            FetchSpec::Url {
                sha256: Some(h), ..
            } => Ok(Some(normalize_sha256(h)?)),
            FetchSpec::Git { rev: Some(r), .. } if is_commit(r) => Ok(Some(r.to_ascii_lowercase())),
            _ => Ok(None),
        }
    }

    /// The identity record (its hash is the IH) for content pinned as `pin`.
    pub fn identity(&self, pin: &str) -> Value {
        #[derive(Serialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum What<'a> {
            Url {
                sha256: &'a str,
                unpack: &'a Unpack,
                #[serde(skip_serializing_if = "Option::is_none")]
                name: Option<&'a str>,
            },
            Git {
                commit: &'a str,
                submodules: bool,
            },
        }
        #[derive(Serialize)]
        struct Identity<'a> {
            v: u32,
            kind: &'a str,
            #[serde(flatten)]
            what: What<'a>,
        }
        let what = match self {
            FetchSpec::Url { unpack, name, .. } => What::Url {
                sha256: pin,
                unpack,
                name: name.as_deref(),
            },
            FetchSpec::Git { submodules, .. } => What::Git {
                commit: pin,
                submodules: *submodules,
            },
        };
        to_value(&Identity {
            v: 1,
            kind: "fetch",
            what,
        })
        .expect("an identity is plain data")
    }

    /// The name the fetched file is stored under (D-182).
    fn name(&self) -> Option<&str> {
        match self {
            FetchSpec::Url { name, .. } => name.as_deref(),
            FetchSpec::Git { .. } => None,
        }
    }

    /// This fetch of the bare file; `None` if it has no name.
    pub fn nameless(&self) -> Option<FetchSpec> {
        self.name()?;
        let mut bare = self.clone();
        if let FetchSpec::Url { name, .. } = &mut bare {
            *name = None;
        }
        Some(bare)
    }

    fn source(&self) -> &str {
        match self {
            FetchSpec::Url { url, .. } | FetchSpec::Git { url, .. } => url,
        }
    }

    fn http(&self) -> &Http {
        match self {
            FetchSpec::Url { http, .. } | FetchSpec::Git { http, .. } => http,
        }
    }
}

fn is_commit(r: &str) -> bool {
    (r.len() == 40 || r.len() == 64) && r.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Hex (64 characters) or SRI (`sha256-<base64>`) → lowercase hex.
pub fn normalize_sha256(h: &str) -> Result<String> {
    if h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(h.to_ascii_lowercase());
    }
    if let Some(b64) = h.strip_prefix("sha256-")
        && let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64)
        && raw.len() == 32
    {
        return Ok(raw.iter().map(|b| format!("{b:02x}")).collect());
    }
    Err(Report::new(FetchError::Invalid(format!(
        "bad sha256 {h:?} (64 hex characters or sha256-<base64>)"
    ))))
}

/// Fetch `spec` into `store`: answer from the store if the content is known (from the
/// graph or the lock), otherwise download, verify or pin, commit and realise.
pub fn fetch(
    store: &Store,
    lock: &mut LockFile,
    spec: &FetchSpec,
    job_id: Option<&str>,
) -> Result<Fetched> {
    fetch_from(store, &[], lock, spec, job_id)
}

/// [`fetch`], but known content (pinned in the graph or the lock) that an attached store
/// has fetched before is glued in from there instead of downloaded (D-42). Unpinned
/// content has no identity before the download, so it is always downloaded.
pub fn fetch_from(
    store: &Store,
    attached: &[(String, Store)],
    lock: &mut LockFile,
    spec: &FetchSpec,
    job_id: Option<&str>,
) -> Result<Fetched> {
    fetch_into(store, store, attached, lock, spec, job_id)
}

/// [`fetch_from`], but a download goes to `target`, an attached store (placement, D-43): it is
/// staged and claimed there, and `store` gets a glue stub for it. The execution record and
/// log stay in `store`. Content found in `store` or an attached store is used where it is.
pub fn fetch_into(
    store: &Store,
    target: &Store,
    attached: &[(String, Store)],
    lock: &mut LockFile,
    spec: &FetchSpec,
    job_id: Option<&str>,
) -> Result<Fetched> {
    let key = spec.lock_key();
    let locked = match lock.get(&key) {
        Some(e) => Some(parse_pin(spec, &e.pin)?),
        None => None,
    };
    let explicit = spec.explicit_pin()?;
    let known = explicit.clone().or_else(|| locked.clone());

    if let Some(pin) = &known {
        let ih = spec.identity(pin).encode_with_id::<Ih>().1;
        if let Some(r) = store.lookup(&ih).pass()?
            && let Some(oh) = r.outputs.get("out")
            && store.protect([*oh]).is_ok()
            && store.available(oh)
        {
            if explicit.is_none() {
                lock.pin(&key, pin_value(spec, pin), job_id);
            }
            return Ok(Fetched {
                oh: *oh,
                ih,
                how: How::Cached,
                pin: pin.clone(),
                from: None,
                download: None,
            });
        }
        let only_out =
            |o: &std::collections::BTreeMap<String, Oh>| o.len() == 1 && o.contains_key("out");
        match store.lookup_attached(attached, &ih, only_out).pass()? {
            AttachedHit::Glued { from, outputs } => {
                store.put_recipe(&spec.identity(pin)).pass()?;
                if explicit.is_none() {
                    lock.pin(&key, pin_value(spec, pin), job_id);
                }
                return Ok(Fetched {
                    oh: outputs["out"],
                    ih,
                    how: How::Cached,
                    pin: pin.clone(),
                    from: Some(from),
                    download: None,
                });
            }
            // A conflict elsewhere doesn't stop us: the download is checked against the pin.
            AttachedHit::Blocked | AttachedHit::Known { .. } | AttachedHit::Miss => {}
        }
    }

    // The same file is here under another name (D-182): no download.
    if let Some(pin) = &known
        && let Some((from, have, _)) = under_other_name(store, attached, spec, pin)?
        && let Some(oh) = target
            .store_renamed(from, &have, spec.name().expect("it has another"))
            .pass()?
    {
        let ih = ih_of(spec, pin);
        store.put_recipe(&spec.identity(pin)).pass()?;
        claim_into(store, target, spec, pin, &ih, oh, None)?;
        remember_file(target, spec, pin, &oh)?;
        if explicit.is_none() {
            lock.pin(&key, pin_value(spec, pin), job_id);
        }
        return Ok(Fetched {
            oh,
            ih,
            how: How::Cached,
            pin: pin.clone(),
            from: None,
            download: None,
        });
    }

    // Download. The record and stderr log are kept for failures too (`xin job log`).
    let start = Timestamp::now();
    let t0 = Instant::now();
    let st = target.stage().pass()?;
    let mut log = Vec::new();
    let res = download(
        target,
        &st,
        spec,
        known.as_deref(),
        explicit.is_none() && locked.is_some(),
        &mut log,
    );
    let stderr = store.put_log(&log).pass()?;
    let (pin, oh, received) = match res {
        Ok(x) => x,
        Err(e) => {
            if let Some(pin) = &known {
                let ih = spec.identity(pin).encode_with_id::<Ih>().1;
                record(
                    store,
                    &ih,
                    job_id,
                    None,
                    spec,
                    start,
                    t0,
                    stderr,
                    Err(e.current_context()),
                )?;
            }
            return Err(e);
        }
    };
    let ih = spec.identity(&pin).encode_with_id::<Ih>().1;
    store.put_recipe(&spec.identity(&pin)).pass()?;
    let rec = record(store, &ih, job_id, None, spec, start, t0, stderr, Ok(&oh))?;
    claim_into(store, target, spec, &pin, &ih, oh, Some(&rec))?;
    remember_file(target, spec, &pin, &oh)?;
    if explicit.is_none() {
        lock.pin(&key, pin_value(spec, &pin), job_id);
    }
    Ok(Fetched {
        oh,
        ih,
        how: if known.is_some() {
            How::Downloaded
        } else {
            How::Pinned
        },
        pin,
        from: None,
        download: Some(Download {
            wall: t0.elapsed(),
            received,
        }),
    })
}

/// Claim `ih` → `oh` (an object of `target`) in `target`, with its recipe. Placed (another
/// store than `store`, D-43): without the record, which stays in `store`, and `store` gets a
/// glue stub for it.
fn claim_into(
    store: &Store,
    target: &Store,
    spec: &FetchSpec,
    pin: &str,
    ih: &Ih,
    oh: Oh,
    rec: Option<&str>,
) -> Result<xin_store::ClaimOutcome> {
    let outputs = [("out".to_owned(), oh)].into();
    if target.header().store_id == store.header().store_id {
        return store.claim(ih, &outputs, rec).pass();
    }
    target.put_recipe(&spec.identity(pin)).pass()?;
    let claim = target.claim(ih, &outputs, None).pass()?;
    if !store.glue_closure(target, &[oh]).pass()? {
        return Err(Report::new(FetchError::Invalid(format!(
            "the download placed into {} vanished",
            target.root().display()
        ))));
    }
    Ok(claim)
}

/// The pin of `spec`: in the graph, or in `lock`. `None` if it was never fetched.
pub fn pin_of(lock: &LockFile, spec: &FetchSpec) -> Result<Option<String>> {
    if let Some(p) = spec.explicit_pin()? {
        return Ok(Some(p));
    }
    lock.get(&spec.lock_key())
        .map(|e| parse_pin(spec, &e.pin))
        .transpose()
}

/// The IH of `spec`'s content pinned as `pin`.
pub fn ih_of(spec: &FetchSpec, pin: &str) -> Ih {
    spec.identity(pin).encode_with_id::<Ih>().1
}

/// `cache/fetch/<hash>`: an object holding the file `spec` pinned as `pin` gives, whatever its
/// name (the hash is the IH of the bare file).
fn file_index(store: &Store, bare: &Ih) -> std::path::PathBuf {
    store
        .root()
        .join("cache/fetch")
        .join(bare.digest.sharded_path())
}

/// Note that `store` has the file of `spec` as `oh`, for a fetch of it under another name
/// (D-182). Nothing to note for a bare file: its realisation says it.
pub fn remember_file(store: &Store, spec: &FetchSpec, pin: &str, oh: &Oh) -> Result<()> {
    if let Some(bare) = spec.nameless() {
        let at = file_index(store, &ih_of(&bare, pin));
        store
            .write_cache_entry(&at, oh.to_string().as_bytes())
            .pass()?;
    }
    Ok(())
}

/// The file `spec` (pinned as `pin`) names, if a store has it bare or under another name
/// (D-182): the store, its object there, and the OH it has under `spec`'s name.
pub fn under_other_name<'a>(
    store: &'a Store,
    attached: &'a [(String, Store)],
    spec: &FetchSpec,
    pin: &str,
) -> Result<Option<(&'a Store, Oh, Oh)>> {
    let (Some(name), Some(bare)) = (spec.name(), spec.nameless()) else {
        return Ok(None);
    };
    let ih = ih_of(&bare, pin);
    for s in std::iter::once(store).chain(attached.iter().map(|(_, s)| s)) {
        let bare = s
            .lookup(&ih)
            .pass()?
            .filter(|r| !r.conflicted)
            .and_then(|r| r.outputs.get("out").copied());
        let named = fs::read_to_string(file_index(s, &ih))
            .ok()
            .and_then(|t| t.parse().ok());
        for have in [bare, named].into_iter().flatten() {
            if let Some(oh) = s.renamed_hash(&have, name).pass()? {
                return Ok(Some((s, have, oh)));
            }
        }
    }
    Ok(None)
}

/// A fetch done again by `xin check` (D-93).
#[derive(Clone, Debug)]
pub struct Refetched {
    pub ih: Ih,
    pub oh: Oh,
    pub claim: xin_store::ClaimOutcome,
    pub wall: std::time::Duration,
}

/// Why a fetch done again failed; `record` is its execution record. A `Mismatch` means the
/// source served other content than the pin.
#[derive(Debug)]
pub struct RefetchError {
    pub error: Report<FetchError>,
    pub record: Option<String>,
}

/// Download `spec` again although its content (pinned as `pin`) is in the store, and claim
/// it: a reproducibility check (D-93) of the source. The record names the check `session`.
pub fn refetch(
    store: &Store,
    spec: &FetchSpec,
    pin: &str,
    job_id: Option<&str>,
    session: &str,
) -> Result<Refetched, RefetchError> {
    refetch_into(store, store, spec, pin, job_id, session)
}

/// [`refetch`] of a fetch placed in `target` (D-43): downloaded there and claimed there, where
/// its result is.
pub fn refetch_into(
    store: &Store,
    target: &Store,
    spec: &FetchSpec,
    pin: &str,
    job_id: Option<&str>,
    session: &str,
) -> Result<Refetched, RefetchError> {
    let ih = ih_of(spec, pin);
    let start = Timestamp::now();
    let t0 = Instant::now();
    let plain = |error: Report<FetchError>| RefetchError {
        error,
        record: None,
    };
    let st = target.stage().map_err(|e| plain(passed(e)))?;
    let mut log = Vec::new();
    let res = download(target, &st, spec, Some(pin), false, &mut log);
    let stderr = store.put_log(&log).map_err(|e| plain(passed(e)))?;
    let rec = record(
        store,
        &ih,
        job_id,
        Some(session),
        spec,
        start,
        t0,
        stderr,
        res.as_ref()
            .map(|(_, oh, _)| oh)
            .map_err(Report::current_context),
    )
    .map_err(plain)?;
    let (_, oh, _) = res.map_err(|error| RefetchError {
        error,
        record: Some(rec.clone()),
    })?;
    store
        .put_recipe(&spec.identity(pin))
        .map_err(|e| plain(passed(e)))?;
    let claim = claim_into(store, target, spec, pin, &ih, oh, Some(&rec)).map_err(plain)?;
    Ok(Refetched {
        ih,
        oh,
        claim,
        wall: t0.elapsed(),
    })
}

/// The pin in `xin.lock`: `sha256` for a URL, `commit` for git.
#[derive(Serialize, Deserialize)]
struct Pin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
}

fn pin_value(spec: &FetchSpec, pin: &str) -> Value {
    let pin = pin.to_owned();
    let p = match spec {
        FetchSpec::Url { .. } => Pin {
            sha256: Some(pin),
            commit: None,
        },
        FetchSpec::Git { .. } => Pin {
            sha256: None,
            commit: Some(pin),
        },
    };
    to_value(&p).expect("a pin is plain data")
}

fn parse_pin(spec: &FetchSpec, v: &Value) -> Result<String> {
    let (k, pick): (_, fn(Pin) -> Option<String>) = match spec {
        FetchSpec::Url { .. } => ("sha256", |p| p.sha256),
        FetchSpec::Git { .. } => ("commit", |p| p.commit),
    };
    let pin: Pin = from_value(v).map_err(|e| FetchError::Invalid(format!("xin.lock: {e}")))?;
    Ok(pick(pin).ok_or_else(|| FetchError::Invalid(format!("xin.lock: pin without {k}")))?)
}

#[allow(clippy::too_many_arguments)]
fn record(
    store: &Store,
    ih: &Ih,
    job_id: Option<&str>,
    check: Option<&str>,
    spec: &FetchSpec,
    start: Timestamp,
    t0: Instant,
    stderr: Log,
    result: std::result::Result<&Oh, &FetchError>,
) -> Result<String> {
    let rec = record_value(
        ih,
        job_id,
        check,
        spec,
        start,
        t0.elapsed().as_millis(),
        stderr,
        result,
    );
    store.put_exec_record(ih, &rec).pass()
}

#[allow(clippy::too_many_arguments)]
fn record_value(
    ih: &Ih,
    job_id: Option<&str>,
    check: Option<&str>,
    spec: &FetchSpec,
    start: Timestamp,
    wall_ms: u128,
    stderr: Log,
    result: std::result::Result<&Oh, &FetchError>,
) -> Value {
    #[derive(Serialize)]
    #[serde(untagged)]
    enum Detail {
        Text(String),
        Mismatch { expected: String, got: String },
    }
    #[derive(Serialize)]
    struct Record<'a> {
        v: u32,
        ih: &'a Ih,
        kind: &'a str,
        job_id: Option<&'a str>,
        check: Option<&'a str>,
        source: &'a str,
        start_ms: i64,
        wall_ms: i64,
        status: &'a str,
        detail: Option<Detail>,
        xin: &'a str,
        logs: BTreeMap<&'a str, Log>,
        outputs: Option<BTreeMap<&'a str, Oh>>,
    }
    let (status, detail, outputs) = match result {
        Ok(oh) => ("ok", None, Some([("out", *oh)].into())),
        // The source served other content than the pin (D-93: evidence of a source that
        // doesn't reproduce).
        Err(FetchError::Mismatch { expected, got, .. }) => (
            "mismatch",
            Some(Detail::Mismatch {
                expected: expected.clone(),
                got: got.clone(),
            }),
            None,
        ),
        Err(e) => ("failed", Some(Detail::Text(e.to_string())), None),
    };
    to_value(&Record {
        v: 1,
        ih,
        kind: "fetch",
        job_id,
        check,
        source: spec.source(),
        start_ms: start.as_millisecond(),
        wall_ms: wall_ms.min(xin_store::canon::MAX_SAFE_INT as u128) as i64,
        status,
        detail,
        xin: env!("CARGO_PKG_VERSION"),
        logs: [("stderr", stderr)].into(),
        outputs,
    })
    .expect("a record is plain data")
}

/// Run a host command, appending its stderr to `log`.
fn run(cmd: &mut Command, log: &mut Vec<u8>) -> Result<Vec<u8>> {
    let desc = crate::nix::run::describe(cmd);
    log.extend(format!("$ {desc}\n").as_bytes());
    let out = cmd.output().map_err(|e| FetchError::Failed {
        cmd: desc.clone(),
        stderr: e.to_string(),
    })?;
    log.extend(&out.stderr);
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = err.lines().collect();
        return Err(Report::new(FetchError::Failed {
            cmd: desc,
            stderr: lines[lines.len().saturating_sub(15)..].join("\n"),
        }));
    }
    Ok(out.stdout)
}

/// The bytes a download received (before unpacking) and how long that took.
type Received = Option<(u64, Duration)>;

/// Download into the stage and commit. Returns the pin, the object, and for a URL the bytes
/// received (before unpacking) and how long receiving them took.
fn download(
    store: &Store,
    st: &Stage,
    spec: &FetchSpec,
    expected: Option<&str>,
    from_lock: bool,
    log: &mut Vec<u8>,
) -> Result<(String, Oh, Received)> {
    match spec {
        FetchSpec::Url {
            url,
            mirrors,
            unpack,
            name,
            ..
        } => {
            // Where a file goes: the object itself, or in it under its name (D-182).
            let one = || -> Result<std::path::PathBuf> {
                let p = st.payload();
                Ok(match name {
                    None => p,
                    Some(n) => {
                        fs::create_dir(&p).pass()?;
                        p.join(n)
                    }
                })
            };
            let file = st.payload().with_file_name("download");
            // The first URL that downloads; content that differs from the pin is an error
            // either way, not a reason to try the next.
            let mut failures = Vec::new();
            let mut url = url;
            let mut took = Duration::ZERO;
            for u in std::iter::once(url).chain(mirrors) {
                let mut curl = Command::new("curl");
                curl.args([
                    "--fail",
                    "--location",
                    "--silent",
                    "--show-error",
                    "--retry",
                    "3",
                ])
                .args(spec.http().curl_args())
                .arg("--output")
                .arg(&file)
                .arg("--")
                .arg(u);
                let t0 = Instant::now();
                match run(&mut curl, log) {
                    Ok(_) => {
                        took = t0.elapsed();
                        url = u;
                        failures.clear();
                        break;
                    }
                    Err(e) => failures.push(e),
                }
            }
            if !failures.is_empty() {
                return Err(match failures.len() {
                    1 => failures.remove(0),
                    _ => Report::new(FetchError::Invalid(format!(
                        "no URL could be downloaded:\n{}",
                        failures
                            .iter()
                            .map(|e| e.to_string())
                            .collect::<Vec<_>>()
                            .join("\n")
                    ))),
                });
            }
            let size = fs::metadata(&file).pass()?.len();
            let got = sha256_file(&file)?;
            if let Some(exp) = expected
                && exp != got
            {
                return Err(Report::new(FetchError::Mismatch {
                    what: format!("sha256 of {url}"),
                    expected: exp.to_owned(),
                    got,
                    pinned: from_lock,
                    others: !mirrors.is_empty(),
                }));
            }
            match unpack {
                Unpack::None => fs::rename(&file, one()?).pass()?,
                Unpack::Tar { strip } => {
                    fs::create_dir(st.payload()).pass()?;
                    run(
                        Command::new("tar")
                            .arg("-xf")
                            .arg(&file)
                            .arg("-C")
                            .arg(st.payload())
                            .arg(format!("--strip-components={strip}"))
                            .args(["--no-same-owner", "--no-same-permissions"]),
                        log,
                    )?;
                    fs::remove_file(&file).pass()?;
                }
                Unpack::Zip { strip } => {
                    unzip(&file, &st.payload(), *strip)?;
                    fs::remove_file(&file).pass()?;
                }
                Unpack::Decompress => {
                    decompress(&file, &one()?)?;
                    fs::remove_file(&file).pass()?;
                }
            }
            let oh = store.commit(st, &ScanSpec::default()).pass()?.oh;
            Ok((got, oh, Some((size, took))))
        }
        FetchSpec::Git {
            url,
            rev,
            submodules,
            http,
        } => {
            let commit = match expected {
                Some(c) => c.to_owned(),
                None => ls_remote(url, rev.as_deref(), http, log)?,
            };
            let dir = st.payload();
            fs::create_dir(&dir).pass()?;
            let git = |args: &[&str]| {
                let mut c = Command::new("git");
                c.arg("-C")
                    .arg(&dir)
                    .args([
                        "-c",
                        "core.autocrlf=false",
                        "-c",
                        "advice.detachedHead=false",
                    ])
                    .args(http.git_args())
                    .args([
                        "-c",
                        "filter.lfs.smudge=",
                        "-c",
                        "filter.lfs.process=",
                        "-c",
                        "filter.lfs.required=false",
                    ])
                    .args(args)
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .env("GIT_CONFIG_NOSYSTEM", "1");
                c
            };
            run(&mut git(&["init", "-q"]), log)?;
            // Shallow fetch of exactly the commit; servers that don't allow fetching
            // unadvertised commits get a full fetch.
            if run(
                &mut git(&["fetch", "-q", "--depth", "1", "--", url, &commit]),
                log,
            )
            .is_err()
            {
                run(
                    &mut git(&[
                        "fetch",
                        "-q",
                        "--",
                        url,
                        "+refs/heads/*:refs/remotes/origin/*",
                        "+refs/tags/*:refs/tags/*",
                    ]),
                    log,
                )?;
            }
            run(&mut git(&["checkout", "-q", &commit]), log)?;
            let head = String::from_utf8_lossy(&run(&mut git(&["rev-parse", "HEAD"]), log)?)
                .trim()
                .to_owned();
            if head != commit {
                return Err(Report::new(FetchError::Mismatch {
                    what: format!("commit of {url}"),
                    expected: commit,
                    got: head,
                    pinned: from_lock,
                    others: false,
                }));
            }
            if *submodules {
                run(
                    &mut git(&[
                        "submodule",
                        "update",
                        "--init",
                        "--recursive",
                        "--depth",
                        "1",
                    ]),
                    log,
                )?;
            }
            remove_git_dirs(&dir)?;
            let oh = store.commit(st, &ScanSpec::default()).pass()?.oh;
            Ok((commit, oh, None))
        }
    }
}

/// Resolve a branch, tag or the default branch to a commit.
fn ls_remote(url: &str, rev: Option<&str>, http: &Http, log: &mut Vec<u8>) -> Result<String> {
    let want = rev.unwrap_or("HEAD");
    let out = run(
        // `<tag>^{}` must be asked for explicitly to get an annotated tag's commit.
        Command::new("git")
            .args(http.git_args())
            .args(["ls-remote", "--", url, want, &format!("{want}^{{}}")])
            .env("GIT_TERMINAL_PROMPT", "0"),
        log,
    )?;
    let refs: BTreeMap<String, String> = String::from_utf8_lossy(&out)
        .lines()
        .filter_map(|l| {
            l.split_once('\t')
                .map(|(sha, r)| (r.to_owned(), sha.to_owned()))
        })
        .collect();
    // Prefer the peeled commit of an annotated tag, then exact names.
    let candidates = [
        format!("refs/tags/{want}^{{}}"),
        want.to_owned(),
        format!("refs/heads/{want}"),
        format!("refs/tags/{want}"),
    ];
    candidates
        .iter()
        .find_map(|c| refs.get(c).cloned())
        .ok_or_else(|| {
            Report::new(FetchError::Invalid(format!(
                "{url}: no branch or tag {want:?} (use a full commit hash for commits)"
            )))
        })
}

/// Unpack the zip archive `file` into the new directory `dest`, dropping `strip` leading
/// path components (entries with no more than that are left out, as `tar` does). Entries
/// whose name would leave `dest` (absolute, `..`) are an error. Symlinks are made last, so
/// no entry is written through one.
fn unzip(file: &std::path::Path, dest: &std::path::Path, strip: u32) -> Result<()> {
    use std::path::{Component, PathBuf};
    let bad =
        |what: String| Report::new(FetchError::Invalid(format!("{}: {what}", file.display())));
    let mut zip = zip::ZipArchive::new(fs::File::open(file).pass()?)
        .map_err(|e| bad(format!("not a zip archive: {e}")))?;
    fs::create_dir(dest).pass()?;
    let mut symlinks = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| bad(format!("entry {i}: {e}")))?;
        let Some(name) = entry.enclosed_name() else {
            return Err(bad(format!("entry {:?} leaves the archive", entry.name())));
        };
        let rel: PathBuf = name
            .components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .skip(strip as usize)
            .collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let path = dest.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&path).pass()?;
        } else if entry.is_symlink() {
            let mut target = Vec::new();
            entry.read_to_end(&mut target).pass()?;
            use std::os::unix::ffi::OsStringExt;
            symlinks.push((path, std::ffi::OsString::from_vec(target)));
        } else {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).pass()?;
            }
            let exec = entry.unix_mode().is_some_and(|m| m & 0o111 != 0);
            let mut out = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .pass()?;
            io::copy(&mut entry, &mut out)
                .map_err(|e| bad(format!("entry {:?}: {e}", entry.name())))?;
            if exec {
                use std::os::unix::fs::PermissionsExt;
                out.set_permissions(std::fs::Permissions::from_mode(0o755))
                    .pass()?;
            }
        }
    }
    for (path, target) in symlinks {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).pass()?;
        }
        fs_err::os::unix::fs::symlink(&target, &path).pass()?;
    }
    Ok(())
}

/// Decompress `file` into the new file `dest` (D-150). The format comes from the magic bytes,
/// not the URL: gzip, bzip2, xz or zstd. Concatenated members (bgzip's blocks, `cat a.gz
/// b.gz`), streams and frames are all read, as `gunzip` and friends do.
fn decompress(file: &std::path::Path, dest: &std::path::Path) -> Result<()> {
    let bad =
        |what: String| Report::new(FetchError::Invalid(format!("{}: {what}", file.display())));
    let mut magic = [0u8; 6];
    let n = {
        let mut f = fs::File::open(file).pass()?;
        let mut n = 0;
        while n < magic.len() {
            match f.read(&mut magic[n..]).pass()? {
                0 => break,
                k => n += k,
            }
        }
        n
    };
    let magic = &magic[..n];
    let input = io::BufReader::new(fs::File::open(file).pass()?);
    let (format, mut reader): (&str, Box<dyn Read>) = if magic.starts_with(&[0x1f, 0x8b]) {
        ("gzip", Box::new(flate2::read::MultiGzDecoder::new(input)))
    } else if magic.starts_with(b"BZh") {
        ("bzip2", Box::new(bzip2::read::MultiBzDecoder::new(input)))
    } else if magic.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) {
        ("xz", Box::new(lzma_rust2::XzReader::new(input, true)))
    } else if magic.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        let d = zstd::stream::read::Decoder::with_buffer(input).pass()?;
        ("zstd", Box::new(d))
    } else {
        return Err(bad(
            "not compressed with gzip, bzip2, xz or zstd (drop `unpack`, or use \"tar\" or \"zip\" for an archive)"
                .into(),
        ));
    };
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .pass()?;
    io::copy(&mut reader, &mut out).map_err(|e| bad(format!("bad {format} data: {e}")))?;
    Ok(())
}

/// Remove `.git` directories and files (submodules have `.git` files).
fn remove_git_dirs(dir: &std::path::Path) -> Result<()> {
    for e in fs::read_dir(dir).pass()? {
        let e = e.pass()?;
        let ft = e.file_type().pass()?;
        if e.file_name() == ".git" {
            if ft.is_dir() {
                fs::remove_dir_all(e.path()).pass()?;
            } else {
                fs::remove_file(e.path()).pass()?;
            }
        } else if ft.is_dir() {
            remove_git_dirs(&e.path())?;
        }
    }
    Ok(())
}

fn sha256_file(path: &std::path::Path) -> Result<String> {
    let mut f = fs::File::open(path).pass()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).pass()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_hosts() {
        for (url, host) in [
            ("https://Example.org/files/a.gz", Some("example.org")),
            ("http://user:pw@example.org:8080/a?b#c", Some("example.org")),
            ("https://example.org", Some("example.org")),
            ("http://[::1]:8765/a", Some("::1")),
            ("ssh://git@github.com:22/o/r", Some("github.com")),
            ("git@github.com:o/r.git", Some("github.com")),
            ("file:///srv/a.tar.gz", None),
            ("FILE://localhost/srv/a.tar.gz", None),
            ("/srv/repo", None),
            ("~/repo", None),
            ("./repo:x", None),
        ] {
            assert_eq!(url_host(url).as_deref(), host, "{url}");
        }
    }

    #[test]
    fn sha256_forms() {
        let hex = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(normalize_sha256(&hex.to_uppercase()).unwrap(), hex);
        assert_eq!(
            normalize_sha256("sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=").unwrap(),
            hex
        );
        for bad in [
            "md5-abc",
            &hex[1..],
            &hex.replace('e', "g"),
            "sha256-47DEQpj8",
        ] {
            assert!(normalize_sha256(bad).is_err(), "{bad}");
        }
    }

    /// A whole commit (SHA-1 or SHA-256) pins itself; a branch, a tag or a part of one doesn't.
    #[test]
    fn a_commit_is_its_own_pin() {
        let pin = |rev: &str| {
            let spec = FetchSpec::Git {
                url: "https://a/r".into(),
                rev: Some(rev.into()),
                submodules: false,
                http: Http::default(),
            };
            spec.explicit_pin().unwrap()
        };
        for n in [40, 64] {
            assert_eq!(pin(&"AB".repeat(n / 2)), Some("ab".repeat(n / 2)));
            assert_eq!(pin(&"xy".repeat(n / 2)), None);
        }
        for other in ["main", "abcdef0", &"ab".repeat(21)] {
            assert_eq!(pin(other), None);
        }
    }

    #[test]
    fn identity_ignores_the_url() {
        let a = FetchSpec::Url {
            url: "https://a/x".into(),
            mirrors: vec![],
            sha256: None,
            unpack: Unpack::None,
            name: None,
            http: Http::default(),
        };
        let b = FetchSpec::Url {
            url: "https://mirror/x".into(),
            mirrors: vec![],
            sha256: None,
            unpack: Unpack::None,
            name: None,
            http: Http::default(),
        };
        assert_eq!(a.identity("ab"), b.identity("ab"));
        assert_ne!(a.lock_key(), b.lock_key());
        // A name is of the object, not of the download (D-182): another IH, the same pin.
        let mut named = a.clone();
        if let FetchSpec::Url { name, .. } = &mut named {
            *name = Some("x".into());
        }
        assert_eq!(a.lock_key(), named.lock_key());
        assert_ne!(a.identity("ab"), named.identity("ab"));
        assert_eq!(named.nameless(), Some(a.clone()));
        // Mirrors keep the pin (D-88).
        let c = FetchSpec::Url {
            url: "https://a/x".into(),
            mirrors: vec!["https://m/x".into()],
            sha256: None,
            unpack: Unpack::None,
            name: None,
            http: Http::default(),
        };
        assert_eq!(a.lock_key(), c.lock_key());
        // So do headers and the user agent (D-120).
        let d = FetchSpec::Url {
            url: "https://a/x".into(),
            mirrors: vec![],
            sha256: None,
            unpack: Unpack::None,
            name: None,
            http: Http {
                user_agent: Some("Mozilla/5.0".into()),
                headers: [("Referer".into(), "https://a/".into())].into(),
            },
        };
        assert_eq!(
            (a.lock_key(), a.identity("ab")),
            (d.lock_key(), d.identity("ab"))
        );
    }

    #[test]
    fn http_checks() {
        let h = |ua: Option<&str>, k: &str, v: &str| {
            Http {
                user_agent: ua.map(str::to_owned),
                headers: [(k.to_owned(), v.to_owned())].into(),
            }
            .check()
            .map_err(|(at, _)| at)
        };
        assert_eq!(h(Some("curl/8"), "Accept", "*/*"), Ok(()));
        assert_eq!(h(Some(" "), "Accept", "x"), Err("user_agent".into()));
        assert_eq!(h(None, "user-agent", "x"), Err("headers.user-agent".into()));
        assert_eq!(h(None, "A B", "x"), Err("headers.A B".into()));
        assert_eq!(h(None, "A:", "x"), Err("headers.A:".into()));
        assert_eq!(h(None, "A", "x\r\nB: y"), Err("headers.A".into()));
    }
}
