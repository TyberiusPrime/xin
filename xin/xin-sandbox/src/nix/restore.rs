//! Copies of Nix paths back into a Nix store (D-194): `xin store nix restore`.
//!
//! They go through a binary cache in a temporary directory, some at a time, which `nix copy`
//! reads. So Nix checks each itself, as it checks a download: by its content, if the path is named
//! by it (sources, downloads, derivations), else by a signature of a key it trusts.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::process::Command;

use base64::Engine as _;
use fs_err as fs;
use sha2::{Digest as _, Sha256};
use xin_store::nar::{sri, write_nar};
use xin_store::{NixImport, NixPath, Pass, Report, Store, StoreError};

use super::archive::Pinned;
use super::content::content_address;
use super::offline::escape;
use super::{NixError, Result, run};

/// How much is written to the temporary directory before Nix takes it.
const BATCH_BYTES: u64 = 512 << 20;
const BATCH_PATHS: usize = 1000;

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Also what the paths were made from (their archives).
    pub all: bool,
    /// The Nix store, as `nix --store` takes it; `None`: this machine's.
    pub to: Option<String>,
    /// Have Nix take copies nobody signed. It does so only from users it trusts.
    pub no_check_sigs: bool,
    /// Only say what would be done.
    pub dry_run: bool,
}

/// Why a path isn't restored.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Hindrance {
    #[error("not archived")]
    NotArchived,
    #[error("not in this store")]
    NotHere,
    #[error("damaged: its NAR hash isn't the one Nix recorded")]
    Damaged,
    #[error("built, and not signed by a key Nix trusts here")]
    Unsigned,
}

/// A pinned path and what hinders restoring it, or what belongs to it.
#[derive(Clone, Debug)]
pub struct Restored {
    pub path: NixPath,
    /// The derivation that makes it, if it is archived.
    pub drv: Option<NixPath>,
    pub hindered: Vec<(NixPath, Hindrance)>,
}

#[derive(Clone, Debug, Default)]
pub struct Restoration {
    /// Per node, its pinned paths.
    pub nodes: Vec<Vec<Restored>>,
    /// Paths copied into the Nix store now, and their NAR size.
    pub copied: usize,
    pub bytes: u64,
    /// Paths that were there.
    pub there: usize,
}

/// Put the pinned paths of `nodes` with what they need at run time into a Nix store. In this
/// machine's store they get a GC root each, as when they were imported.
pub fn restore(store: &Store, nodes: &[Pinned], opts: &Options) -> Result<Restoration> {
    // What each pinned path takes.
    let mut hindered: BTreeMap<NixPath, Hindrance> = BTreeMap::new();
    let mut takes: BTreeMap<&NixPath, (Option<NixPath>, BTreeSet<NixPath>)> = BTreeMap::new();
    for p in nodes.iter().flat_map(|n| &n.paths) {
        let archive = store.nix_archive(p).pass()?;
        let paths = match &archive {
            Some(a) if opts.all => store.nix_archive_closure(a).pass()?,
            _ => xin_store::walk::reach([p.clone()], |p| {
                Ok::<_, Report<StoreError>>(store.nix_import(p)?.map_or(vec![], |r| r.refs))
            })
            .pass()?,
        };
        if opts.all && archive.is_none() {
            hindered.insert(p.clone(), Hindrance::NotArchived);
        }
        takes.insert(p, (archive.and_then(|a| a.drv), paths));
    }
    let all: BTreeSet<&NixPath> = takes.values().flat_map(|(_, ps)| ps).collect();
    store.protect_nix(all.iter().copied()).pass()?;
    let mut recs: BTreeMap<&NixPath, NixImport> = BTreeMap::new();
    for p in &all {
        if let Some(r) = store.nix_import(p).pass()? {
            recs.insert(p, r);
        }
    }

    // References first: Nix takes no path without them.
    let order = xin_store::walk::post_order(all.iter().copied(), |p| {
        let refs = recs.get(*p).into_iter().flat_map(|r| &r.refs);
        Ok::<_, Infallible>(refs.filter_map(|r| all.get(r).copied()))
    })
    .unwrap_or_else(|e| match e {});
    let absent = absent(&order, opts.to.as_deref())?;
    let trusted = trusted_keys()?;
    let mut out = Restoration {
        there: order.len() - absent.len(),
        ..Restoration::default()
    };
    // What can't be there, itself hindered or by a reference.
    let mut stuck: BTreeSet<&NixPath> = BTreeSet::new();
    let mut cache = Cache::new()?;
    for p in order.iter().copied().filter(|p| absent.contains(*p)) {
        let Some(rec) = recs.get(p).filter(|_| store.nix_available(p)) else {
            hindered.entry(p.clone()).or_insert(Hindrance::NotHere);
            stuck.insert(p);
            continue;
        };
        if rec.refs.iter().any(|r| stuck.contains(r)) {
            stuck.insert(p);
            continue;
        }
        let at = store.nix_mount_source(p).pass()?;
        let ca = nar_sha256(rec)
            .map(|h| content_address(p, &rec.refs, &h, &at))
            .transpose()
            .map_err(io_failed("reading a copy"))?
            .flatten();
        let signed = rec
            .sigs
            .iter()
            .any(|s| s.split_once(':').is_some_and(|(k, _)| trusted.contains(k)));
        if ca.is_none() && !signed && !opts.no_check_sigs {
            hindered.entry(p.clone()).or_insert(Hindrance::Unsigned);
            stuck.insert(p);
            continue;
        }
        if !opts.dry_run {
            let drv = takes.get(p).and_then(|(d, _)| d.as_ref());
            if !cache.add(rec, &at, ca.as_deref(), drv)? {
                hindered.insert(p.clone(), Hindrance::Damaged);
                stuck.insert(p);
                continue;
            }
            if cache.is_full() {
                cache.flush(opts)?;
            }
        }
        out.copied += 1;
        out.bytes += rec.nar_size;
    }
    cache.flush(opts)?;

    for n in nodes {
        let mut of_node = Vec::new();
        for p in &n.paths {
            let (drv, paths) = &takes[p];
            if opts.to.is_none() && !opts.dry_run && !stuck.contains(p) {
                run::add_root(p, &store.nix_root_link(p).pass()?)?;
            }
            of_node.push(Restored {
                path: p.clone(),
                drv: drv.clone(),
                hindered: hindered
                    .iter()
                    .filter(|(q, _)| paths.contains(*q))
                    .map(|(q, h)| (q.clone(), h.clone()))
                    .collect(),
            });
        }
        out.nodes.push(of_node);
    }
    Ok(out)
}

/// Put the copies of `paths`, which refer to nothing (downloads), into the Nix store at `to`,
/// whoever made them: for a store of our own.
pub(super) fn put_downloads(store: &Store, paths: &[NixPath], to: &Path) -> Result<()> {
    let opts = Options {
        to: Some(to.to_string_lossy().into_owned()),
        no_check_sigs: true,
        ..Options::default()
    };
    let mut cache = Cache::new()?;
    for p in paths {
        let missing = |why: Hindrance| NixError::Input {
            name: p.to_string(),
            why: why.to_string(),
        };
        let Some(rec) = store.nix_import(p).pass()? else {
            return Err(Report::new(missing(Hindrance::NotHere)));
        };
        if !cache.add(&rec, &store.nix_mount_source(p).pass()?, None, None)? {
            return Err(Report::new(missing(Hindrance::Damaged)));
        }
        if cache.is_full() {
            cache.flush(&opts)?;
        }
    }
    cache.flush(&opts)
}

fn io_failed(what: &str) -> impl Fn(io::Error) -> Report<NixError> + '_ {
    move |source| {
        Report::new(NixError::Spawn {
            cmd: what.to_owned(),
            source,
        })
    }
}

/// Those of `paths` that aren't in the Nix store.
fn absent(paths: &[&NixPath], to: Option<&str>) -> Result<BTreeSet<NixPath>> {
    let mut out = BTreeSet::new();
    for chunk in paths.chunks(BATCH_PATHS) {
        let mut cmd = Command::new("nix-store");
        cmd.args(["--check-validity", "--print-invalid"])
            .args(chunk.iter().map(|p| p.as_str()));
        if let Some(to) = to {
            cmd.args(["--store", to]);
        }
        out.extend(run::paths(&mut cmd)?);
    }
    Ok(out)
}

/// The names of the keys whose signatures Nix takes here.
fn trusted_keys() -> Result<BTreeSet<String>> {
    let out = run::run(run::nix_cmd().args(["config", "show", "trusted-public-keys"]))?;
    Ok(String::from_utf8_lossy(&out)
        .split_whitespace()
        .filter_map(|k| Some(k.split_once(':')?.0.to_owned()))
        .collect())
}

fn nar_sha256(rec: &NixImport) -> Option<Vec<u8>> {
    let b64 = rec.nar_hash.strip_prefix("sha256-")?;
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

/// The binary cache Nix copies from.
struct Cache {
    dir: tempfile::TempDir,
    paths: Vec<NixPath>,
    bytes: u64,
}

impl Cache {
    fn new() -> Result<Cache> {
        let what = "creating a temporary binary cache";
        let dir = tempfile::Builder::new()
            .prefix("xin-nix-")
            .tempdir()
            .map_err(io_failed(what))?;
        fs::write(dir.path().join("nix-cache-info"), "StoreDir: /nix/store\n")
            .map_err(io_failed(what))?;
        Ok(Cache {
            dir,
            paths: Vec::new(),
            bytes: 0,
        })
    }

    /// Add the copy at `at` of `rec`. False, and it isn't added: the copy isn't what Nix had.
    fn add(
        &mut self,
        rec: &NixImport,
        at: &Path,
        ca: Option<&str>,
        drv: Option<&NixPath>,
    ) -> Result<bool> {
        let hash = rec.path.hash_part();
        let stem = String::from_utf8_lossy(&hash).into_owned();
        let nar = self.dir.path().join(format!("{stem}.nar"));
        let failed = io_failed("writing a temporary binary cache");
        let mut sink = NarSink::new(fs::File::create(&nar).map_err(&failed)?, &hash);
        // Large writes, which the sink searches faster.
        let mut w = BufWriter::with_capacity(1 << 20, &mut sink);
        write_nar(at, &mut w)
            .and_then(|()| w.flush())
            .map_err(&failed)?;
        drop(w);
        if sri(&sink.sha256.finalize().into()) != rec.nar_hash {
            fs::remove_file(&nar).map_err(&failed)?;
            return Ok(false);
        }
        // Records leave out a reference to itself, but a signature covers it. Nix finds the
        // references of what it builds as here; a path named by its content has none to itself.
        let itself = (ca.is_none() && sink.found).then_some(&rec.path);
        let refs: Vec<&str> = rec
            .refs
            .iter()
            .chain(itself)
            .map(NixPath::basename)
            .collect();
        let mut info = format!(
            "StorePath: {}\nURL: {stem}.nar\nCompression: none\nNarHash: {}\nNarSize: {}\nReferences: {}\n",
            rec.path,
            rec.nar_hash,
            sink.len,
            refs.join(" ")
        );
        for (k, v) in [("Deriver", drv.map(NixPath::basename)), ("CA", ca)] {
            if let Some(v) = v {
                info.push_str(&format!("{k}: {v}\n"));
            }
        }
        for s in &rec.sigs {
            info.push_str(&format!("Sig: {s}\n"));
        }
        fs::write(self.dir.path().join(format!("{stem}.narinfo")), info).map_err(&failed)?;
        self.paths.push(rec.path.clone());
        self.bytes += sink.len;
        Ok(true)
    }

    fn is_full(&self) -> bool {
        self.bytes >= BATCH_BYTES || self.paths.len() >= BATCH_PATHS
    }

    /// Have Nix take what is here, and remove it.
    fn flush(&mut self, opts: &Options) -> Result<()> {
        if self.paths.is_empty() {
            return Ok(());
        }
        let mut cmd = run::nix_cmd();
        cmd.args(["copy", "--no-recursive", "--from"]).arg(format!(
            "file://{}",
            escape(&self.dir.path().to_string_lossy())
        ));
        if let Some(to) = &opts.to {
            cmd.args(["--to", to]);
        }
        if opts.no_check_sigs {
            cmd.arg("--no-check-sigs");
        }
        cmd.args(self.paths.iter().map(NixPath::as_str));
        run::run(&mut cmd)?;
        *self = Cache::new()?;
        Ok(())
    }
}

/// Writes a NAR, hashes it, and looks for a store path's hash part in it.
struct NarSink<W> {
    out: W,
    sha256: Sha256,
    len: u64,
    needle: Vec<u8>,
    /// The end of what was written, which may hold the start of `needle`.
    tail: Vec<u8>,
    found: bool,
}

impl<W> NarSink<W> {
    fn new(out: W, needle: &[u8]) -> Self {
        NarSink {
            out,
            sha256: Sha256::new(),
            len: 0,
            needle: needle.to_owned(),
            tail: Vec::new(),
            found: false,
        }
    }
}

impl<W: Write> Write for NarSink<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.out.write_all(data)?;
        self.sha256.update(data);
        self.len += data.len() as u64;
        if !self.found {
            self.tail.extend_from_slice(data);
            self.found = memchr::memmem::find(&self.tail, &self.needle).is_some();
            let keep = self.tail.len().min(self.needle.len() - 1);
            self.tail.drain(..self.tail.len() - keep);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_is_found_across_writes() {
        let found = |parts: &[&str]| {
            let mut s = NarSink::new(Vec::new(), b"abcdef");
            for p in parts {
                s.write_all(p.as_bytes()).unwrap();
            }
            assert_eq!(s.out, parts.concat().as_bytes());
            s.found
        };
        assert!(found(&["xxabcdefxx"]) && found(&["xxab", "c", "", "defxx"]));
        assert!(!found(&["abcde", "xf"]) && !found(&[]));
    }
}
