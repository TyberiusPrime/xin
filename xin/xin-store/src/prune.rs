//! A pruned clone (D-100): a new store holding what one snapshot's chosen jobs need, and
//! nothing more. Per job: its recipe, its realisation (with alternates and a conflict
//! marker, if any), the execution record its claim names and that record's logs; its
//! outputs, what its recipe reads, and the runtime closure of both, Nix imports included;
//! the snapshot itself with its graph, lock and source files, and its result cut down to
//! these jobs, as HEAD. Objects are copied and sealed again (their hash is checked);
//! references (D-62) stay references. Not copied: other snapshots, bookmarks, clones,
//! checks, failed attempts, other attempts' records, project roots, caches.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use fs_err as fs;

use crate::canon::Value;
use crate::hash::{HashKind, Id};
use crate::history::HistoryEntry;
use crate::nix::{ImportMode, NixArchive, NixImport, NixPath};
use crate::report::{Pass, Report, passed};
use crate::seal::ScanSpec;
use crate::store::{InitOptions, Result, Store, StoreError};

/// What a pruned clone holds.
#[derive(Clone, Debug)]
pub struct Pruned {
    /// The clone's snapshot, and the one it was cut from (its locks differ: only the pins
    /// the kept jobs used).
    pub snapshot: Id,
    pub from_snapshot: Id,
    /// Lock entries kept, of how many (in the lock after the build, else the one before).
    pub pins: usize,
    pub pins_before: usize,
    /// The snapshot doesn't say which pins its jobs used (made by an older xin): the pins
    /// kept are those whose `used_by` names a kept job, stale ones included.
    pub pins_by_name: bool,
    /// Jobs kept, of how many the snapshot has.
    pub jobs: usize,
    pub jobs_before: usize,
    /// Objects copied (references not counted), and their bytes.
    pub objects: usize,
    pub bytes: u64,
    /// References kept (D-62): their data stays where it is, outside the store.
    pub references: Vec<PathBuf>,
    /// References whose data was copied in (`ingest_references`): ingested objects now.
    pub ingested: Vec<PathBuf>,
    /// Nix paths recorded (imports), and how many of them are copies in the store.
    pub nix: usize,
    pub nix_copied: usize,
    /// Nix GC root links made (Nix must be told of them: they are new paths).
    pub nix_roots: usize,
    pub exec_records: usize,
}

/// Job states whose result is in the store (or in Nix).
fn ok_state(state: &str) -> bool {
    matches!(
        state,
        "built"
            | "cached"
            | "placed"
            | "ingested"
            | "written"
            | "referenced"
            | "fetched"
            | "resolved"
    )
}

fn obj(v: &Value) -> Option<&BTreeMap<String, Value>> {
    match v {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn str_of<'a>(m: &'a BTreeMap<String, Value>, k: &str) -> Option<&'a str> {
    match m.get(k) {
        Some(Value::Str(s)) => Some(s),
        _ => None,
    }
}

fn sharded(dir: &str, id: &Id, ext: &str) -> String {
    format!("{dir}/{}{ext}", id.digest.sharded_path())
}

impl Store {
    /// Make a new store at `dest` (absent or empty) holding what `jobs` of snapshot `snap`
    /// need (the caller closes `jobs` over dependencies). `others`: further stores to take
    /// things from, after this one (the project's attached stores, D-42). Every job must
    /// have a result in the snapshot. With `ingest_references`, references (D-62) become
    /// ingested objects: their data is copied in, and must still have the content the build
    /// used. On failure, `dest` is removed again.
    /// `targets`: what the clone is for (as `xin build` takes them), recorded as its
    /// snapshot's targets, so that its view (`xin snapshot link`) is what was cloned.
    pub fn pruned_clone(
        &self,
        dest: &Path,
        snap: &Id,
        targets: &[String],
        jobs: &BTreeSet<String>,
        others: &[&Store],
        ingest_references: bool,
    ) -> Result<Pruned> {
        let mut plan = Plan::make(self, snap, jobs, others)?;
        plan.ingest_references = ingest_references;
        plan.record.insert(
            "targets".into(),
            Value::Array(targets.iter().map(Value::str).collect()),
        );
        let to = Store::init(
            dest,
            InitOptions {
                read: self.header().read,
                shared: false,
            },
        )?;
        match plan.write(&to) {
            Ok(p) => Ok(p),
            Err(e) => {
                let _ = to.destroy(true);
                Err(e)
            }
        }
    }
}

struct Plan<'a> {
    srcs: Vec<&'a Store>,
    snap: Id,
    time_ms: i64,
    /// The snapshot's record, and its locks (before and after the build) cut down.
    record: BTreeMap<String, Value>,
    lock_before: Option<Vec<u8>>,
    lock_after: Option<Vec<u8>>,
    /// The snapshot's result, its jobs cut down.
    result: Value,
    pruned: Pruned,
    /// Store-relative records to copy, and the store each comes from.
    records: BTreeSet<(usize, String)>,
    /// IHs kept: `p/` entries of other jobs are left out.
    ihs: BTreeSet<Id>,
    /// Objects in copy order (what one needs comes first), each with its store.
    objects: Vec<(Id, usize)>,
    nix: BTreeMap<NixPath, NixImport>,
    /// How archived Nix paths were made (D-106): their paths are in `nix`.
    archives: Vec<NixArchive>,
    /// Rooted Nix paths that had a GC root link.
    nix_links: BTreeSet<NixPath>,
    /// Copy references' data in, as ingested objects.
    ingest_references: bool,
}

impl<'a> Plan<'a> {
    fn make(
        from: &'a Store,
        snap: &Id,
        wanted: &BTreeSet<String>,
        others: &[&'a Store],
    ) -> Result<Plan<'a>> {
        let srcs: Vec<&Store> = std::iter::once(from)
            .chain(others.iter().copied())
            .collect();
        let m = from.snapshot(snap)?;
        let m = obj(&m).ok_or_else(|| StoreError::Invalid(format!("{snap}: not an object")))?;
        if m.get("finished") != Some(&Value::Bool(true)) {
            return Err(Report::new(StoreError::Invalid(format!(
                "snapshot {snap} has no result (xin was killed, or is still running)"
            ))));
        }
        let all_jobs = m.get("jobs").and_then(obj).cloned().unwrap_or_default();
        let mut bad = Vec::new();
        let mut kept = BTreeMap::new();
        let mut ihs = BTreeSet::new();
        let mut roots: BTreeSet<Id> = BTreeSet::new();
        let mut nix_roots: BTreeSet<NixPath> = BTreeSet::new();
        for id in wanted {
            let Some(j) = all_jobs.get(id).and_then(obj) else {
                bad.push(format!("{id} (not in this build)"));
                continue;
            };
            let state = str_of(j, "state").unwrap_or("?");
            if !ok_state(state) {
                bad.push(format!("{id} ({state})"));
                continue;
            }
            crate::gc::collect_refs(
                j.get("outputs").unwrap_or(&Value::Null),
                &mut roots,
                &mut nix_roots,
            );
            if let Some(p) = str_of(j, "nix_path").and_then(|p| NixPath::new(p).ok()) {
                nix_roots.insert(p);
            }
            if let Some(ih) = str_of(j, "ih").and_then(|s| Id::parse_as(HashKind::Ih, s).ok()) {
                ihs.insert(ih);
            }
            kept.insert(id.clone(), Value::Object(j.clone()));
        }
        if !bad.is_empty() {
            return Err(Report::new(StoreError::Invalid(format!(
                "no result in snapshot {} for {} job(s) the clone needs: {}",
                &snap.digest.to_hex()[..8],
                bad.len(),
                bad.join(", ")
            ))));
        }
        // The snapshot's own objects: graph, source files. The locks are cut down below.
        if let Some(id) = str_of(m, "graph").and_then(|s| Id::parse_as(HashKind::Oh, s).ok()) {
            roots.insert(id);
        }
        for v in m
            .get("sources")
            .and_then(obj)
            .into_iter()
            .flat_map(|s| s.values())
        {
            if let Value::Str(s) = v
                && let Ok(id) = Id::parse_as(HashKind::Oh, s)
            {
                roots.insert(id);
            }
        }

        let mut records = BTreeSet::new();
        let mut pruned = Pruned {
            snapshot: *snap,
            from_snapshot: *snap,
            pins: 0,
            pins_before: 0,
            pins_by_name: false,
            jobs: kept.len(),
            jobs_before: all_jobs.len(),
            objects: 0,
            bytes: 0,
            references: vec![],
            ingested: vec![],
            nix: 0,
            nix_copied: 0,
            nix_roots: 0,
            exec_records: 0,
        };
        for ih in &ihs {
            let Some(si) = srcs.iter().position(|s| s.claim_path(ih).exists()) else {
                return Err(Report::new(StoreError::Invalid(format!(
                    "{ih}: no realisation in this store or the ones it uses"
                ))));
            };
            let s = srcs[si];
            let claim = sharded("r", ih, ".json");
            records.insert((si, claim.clone()));
            for rel in [
                sharded("d", ih, ".json"),
                sharded("r", ih, ".conflict"),
                sharded("acks", ih, ".json"),
            ] {
                if s.root().join(&rel).exists() {
                    records.insert((si, rel));
                }
            }
            let alt = sharded("r", ih, ".alt");
            for e in read_dir_names(&s.root().join(&alt))? {
                records.insert((si, format!("{alt}/{e}")));
            }
            if let Some(recipe) = s.recipe(ih)? {
                crate::gc::collect_refs(&recipe, &mut roots, &mut nix_roots);
            }
            // The attempt that made the claim: its record and logs.
            let c = Value::decode_lenient(&fs::read(s.root().join(&claim)).pass()?).pass()?;
            let exec = obj(&c).and_then(|c| str_of(c, "exec")).map(str::to_owned);
            if let Some(rel) = exec
                .filter(|r| r.starts_with("x/") && !r.contains("..") && s.root().join(r).exists())
            {
                let rec = Value::decode_lenient(&fs::read(s.root().join(&rel)).pass()?).pass()?;
                for l in obj(&rec)
                    .and_then(|r| r.get("logs"))
                    .and_then(obj)
                    .into_iter()
                    .flat_map(|l| l.values())
                {
                    if let Value::Str(l) = l
                        && let Ok(log) = Id::parse_as(HashKind::Log, l)
                        && s.log_path(&log).exists()
                    {
                        records.insert((si, sharded("l", &log, ".zst")));
                    }
                }
                records.insert((si, rel));
                pruned.exec_records += 1;
            }
        }

        // Objects and Nix paths, closed over references; a copied Nix import is an object.
        let find = |oh: &Id| {
            srcs.iter()
                .position(|s| s.has_object(oh) && !s.is_glue(oh))
                .or_else(|| srcs.iter().position(|s| s.available(oh)))
        };
        let mut nix: BTreeMap<NixPath, NixImport> = BTreeMap::new();
        let mut archives = Vec::new();
        let mut src_of: BTreeMap<Id, usize> = BTreeMap::new();
        let mut deps: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
        let mut todo: Vec<Id> = roots.into_iter().collect();
        let mut nix_todo: Vec<NixPath> = nix_roots.into_iter().collect();
        while !todo.is_empty() || !nix_todo.is_empty() {
            while let Some(oh) = todo.pop() {
                if src_of.contains_key(&oh) {
                    continue;
                }
                let si = find(&oh).ok_or(StoreError::MissingRef(oh))?;
                src_of.insert(oh, si);
                let refs = srcs[si].refs(&oh)?;
                todo.extend(refs.iter().copied());
                deps.insert(oh, refs);
                nix_todo.extend(srcs[si].nix_refs(&oh)?);
            }
            while let Some(p) = nix_todo.pop() {
                if nix.contains_key(&p) {
                    continue;
                }
                let rec = srcs
                    .iter()
                    .find_map(|s| s.nix_import(&p).transpose())
                    .transpose()?
                    .ok_or_else(|| StoreError::NixNotImported(p.clone()))?;
                nix_todo.extend(rec.refs.iter().cloned());
                if let ImportMode::Copied(oh) = rec.mode {
                    todo.push(oh);
                }
                // An archived path takes what it was made from along (D-106).
                if let Some(a) = srcs
                    .iter()
                    .find_map(|s| s.nix_archive(&p).transpose())
                    .transpose()?
                {
                    nix_todo.extend(a.paths.iter().cloned());
                    archives.push(a);
                }
                nix.insert(p, rec);
            }
        }
        // An object's Nix references must be imported before it is committed: a copied
        // import's object comes first.
        for (oh, d) in deps.iter_mut() {
            let si = src_of[oh];
            for p in srcs[si].nix_refs(oh)? {
                if let Some(NixImport {
                    mode: ImportMode::Copied(c),
                    ..
                }) = nix.get(&p)
                    && c != oh
                {
                    d.push(*c);
                }
            }
        }
        let order = crate::walk::post_order(deps.keys().copied(), |oh| {
            Ok::<_, StoreError>(deps[oh].iter().copied())
        })?;
        let mut nix_links = BTreeSet::new();
        for s in &srcs {
            nix_links.extend(
                s.nix_root_links()?
                    .into_iter()
                    .map(|(_, p)| p)
                    .filter(|p| matches!(nix.get(p), Some(r) if r.mode == ImportMode::Rooted)),
            );
        }

        // The result, cut down to the kept jobs; where it came from.
        let mut result = match from.snapshot_result(snap)? {
            Some(Value::Object(r)) => r,
            _ => BTreeMap::new(),
        };
        // The locks, with only the pins the kept jobs used.
        let keep = match result.get("lock_per_job") {
            Some(Value::Bool(true)) => {
                let mut keys = BTreeSet::new();
                for j in kept.values().filter_map(obj) {
                    for k in j.get("lock").into_iter().flat_map(|l| match l {
                        Value::Array(a) => a.as_slice(),
                        _ => &[],
                    }) {
                        if let Value::Str(k) = k
                            && let Ok(k) = Id::parse_as(HashKind::Lock, k)
                        {
                            keys.insert(k);
                        }
                    }
                }
                KeepPins::Keys(keys)
            }
            _ => KeepPins::UsedBy(kept.keys().cloned().collect()),
        };
        pruned.pins_by_name = matches!(keep, KeepPins::UsedBy(_));
        let record = match from.snapshot_record(snap)? {
            Value::Object(r) => r,
            _ => {
                return Err(Report::new(StoreError::Invalid(format!(
                    "{snap}: not an object"
                ))));
            }
        };
        let lock = |v: Option<&Value>| -> Result<Option<(Vec<u8>, usize, usize)>> {
            let Some(oh) = v.and_then(|v| match v {
                Value::Str(s) => Id::parse_as(HashKind::Oh, s).ok(),
                _ => None,
            }) else {
                return Ok(None);
            };
            let si = find(&oh).ok_or(StoreError::MissingRef(oh))?;
            let path = srcs[si].mount_source(&oh)?;
            let mut l =
                crate::lock::LockFile::parse(Path::new("xin.lock"), &fs::read(&path).pass()?)
                    .map_err(|e| StoreError::Invalid(format!("snapshot {snap}: its lock: {e}")))?;
            let before = l.entries().count();
            match &keep {
                KeepPins::Keys(k) => {
                    l.retain_keys(k);
                }
                KeepPins::UsedBy(jobs) => {
                    let k: BTreeSet<Id> = l
                        .entries()
                        .filter(|(_, e)| !e.used_by.is_disjoint(jobs))
                        .map(|(k, _)| *k)
                        .collect();
                    l.retain_keys(&k);
                }
            }
            Ok(Some((l.render(), l.entries().count(), before)))
        };
        let lock_before = lock(record.get("config_before"))?;
        let lock_after = lock(result.get("config_after"))?;
        if let Some((_, n, before)) = lock_after.as_ref().or(lock_before.as_ref()) {
            (pruned.pins, pruned.pins_before) = (*n, *before);
        }
        result.remove("view");
        result.insert("jobs".into(), Value::Object(kept));
        result.insert(
            "pruned".into(),
            Value::object([
                ("from_store", Value::str(&from.header().store_id)),
                ("from_snapshot", Value::id(*snap)),
                ("jobs_before", Value::Int(all_jobs.len() as i64)),
            ]),
        );
        let time_ms = from
            .history()?
            .into_iter()
            .rev()
            .find(|e| e.snap == *snap)
            .map_or_else(
                || match m.get("time_ms") {
                    Some(Value::Int(t)) => *t,
                    _ => 0,
                },
                |e| e.time_ms,
            );
        pruned.nix = nix.len();
        pruned.nix_roots = nix_links.len();
        Ok(Plan {
            objects: order.into_iter().map(|oh| (oh, src_of[&oh])).collect(),
            srcs,
            snap: *snap,
            time_ms,
            record,
            lock_before: lock_before.map(|l| l.0),
            lock_after: lock_after.map(|l| l.0),
            result: Value::Object(result),
            pruned,
            records,
            ihs,
            nix,
            archives,
            nix_links,
            ingest_references: false,
        })
    }

    fn write(self, to: &Store) -> Result<Pruned> {
        let mut pruned = self.pruned;
        let copy_rel = |si: usize, rel: &str| -> Result<()> {
            to.put_immutable(
                &to.root().join(rel),
                &fs::read(self.srcs[si].root().join(rel)).pass()?,
            )
        };
        // Nix imports first: committing an object checks that its Nix references are known.
        for rec in self.nix.values() {
            to.put_nix_import(rec)?;
            if rec.mode != ImportMode::Rooted {
                pruned.nix_copied += 1;
            }
        }
        for a in &self.archives {
            to.put_nix_archive(a)?;
        }
        for p in &self.nix_links {
            fs_err::os::unix::fs::symlink(p.as_path(), to.nix_root_link(p)?).pass()?;
        }
        for (oh, si) in &self.objects {
            let s = self.srcs[*si];
            let reference = s.reference_path(oh);
            if let Some(data) = reference.clone().filter(|_| !self.ingest_references) {
                // A reference stays one: the stub, its manifest, where its data is.
                to.ensure_dirs(to.object_path(oh).parent().expect("sharded path"))?;
                fs_err::os::unix::fs::symlink(&data, to.object_path(oh)).pass()?;
                for rel in [
                    sharded("m", oh, ".json"),
                    sharded("m", oh, ".tree"),
                    sharded("ext", oh, ".json"),
                ] {
                    copy_rel(*si, &rel)?;
                }
                pruned.references.push(data);
                continue;
            }
            let st = to.stage()?;
            crate::ingest::copy_tree(&s.mount_source(oh)?, &st.payload())?;
            let scan = ScanSpec {
                candidates: s.refs(oh)?.iter().map(|r| r.digest).collect(),
                nix: s
                    .nix_refs(oh)?
                    .into_iter()
                    .map(|p| (p.hash_part(), p))
                    .collect(),
                forbidden: Vec::new(),
            };
            let got = to.commit(&st, &scan)?.oh;
            if let Some(data) = reference {
                if got != *oh {
                    return Err(Report::new(StoreError::Invalid(format!(
                        "{}: the data changed since the build read it (it was {oh}, it is {got} now); build again first",
                        data.display()
                    ))));
                }
                to.index_ingest(oh, &data)?;
                pruned.ingested.push(data);
            } else if got != *oh {
                return Err(Report::new(StoreError::Invalid(format!(
                    "{oh} copied from {} hashes as {got}",
                    s.root().display()
                ))));
            }
            pruned.objects += 1;
            pruned.bytes += match s.manifest(oh)?.get("size") {
                Some(Value::Int(n)) => *n as u64,
                _ => 0,
            };
            // What produced it: the kept jobs, and where it was ingested from.
            for (si, s) in self.srcs.iter().enumerate() {
                let dir = sharded("p", oh, "");
                for name in read_dir_names(&s.root().join(&dir))? {
                    let keep = name.starts_with("ingest-")
                        || crate::hash::Digest::from_hex(&name)
                            .is_ok_and(|d| self.ihs.contains(&Id::new(HashKind::Ih, d)));
                    if keep {
                        copy_rel(si, &format!("{dir}/{name}"))?;
                    }
                }
            }
        }
        for (si, rel) in &self.records {
            copy_rel(*si, rel)?;
        }
        // The snapshot with the cut-down locks, saying which one it was cut from; its
        // result cut down too; as HEAD.
        let mut record = self.record;
        if let Some(b) = &self.lock_before {
            record.insert("config_before".into(), Value::id(to.put_bytes_object(b)?));
        }
        record.insert("pruned_from".into(), Value::id(self.snap));
        let snap = to.put_snapshot(&Value::Object(record))?;
        let mut result = self.result;
        if let (Some(a), Value::Object(r)) = (&self.lock_after, &mut result) {
            r.insert("config_after".into(), Value::id(to.put_bytes_object(a)?));
        }
        to.put_snapshot_result(&snap, &result)?;
        to.adopt_head(&HistoryEntry {
            time_ms: self.time_ms,
            snap,
        })?;
        pruned.snapshot = snap;
        Ok(pruned)
    }
}

/// Which lock entries a pruned clone keeps.
enum KeepPins {
    /// The ones the kept jobs used, as the snapshot recorded.
    Keys(BTreeSet<Id>),
    /// Older snapshots don't say: the ones whose `used_by` names a kept job.
    UsedBy(BTreeSet<String>),
}

/// The names in a directory; none if it doesn't exist.
fn read_dir_names(dir: &Path) -> Result<Vec<String>> {
    match fs::read_dir(dir) {
        Ok(it) => Ok(it
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<_>>()
            .pass()?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(passed(e)),
    }
}
