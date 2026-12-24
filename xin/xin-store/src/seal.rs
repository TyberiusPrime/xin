//! Sealing a staged output (design doc D-26, D-28 step 2): a single pass that rejects
//! special files, normalizes metadata, hashes (D-7) and scans for references and
//! captured paths (§5.2). File content is read exactly once.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::CString;
use std::fs::Permissions;
use std::io::{self, Read};

use fs_err as fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::hash::Digest;
use crate::nix::{NIX_HASH_LEN, NixPath, is_nix_base32};
use crate::report::{Pass, Passed, Report, passed};
use crate::tree::{Node, TreeError, check_name};

/// mtime of every committed file, directory and symlink: 1980-01-01T00:00:00Z (D-26).
pub const NORMALIZED_MTIME: i64 = 315_532_800;

const CHUNK: usize = 1 << 20;
const HASH_HEX_LEN: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error(transparent)]
    Tree(#[from] Passed<TreeError>),
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
}

/// Who may read committed objects (store header `read`, D-26).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadPolicy {
    Group,
    World,
}

impl ReadPolicy {
    /// Mode of a non-executable file.
    pub fn file_mode(self) -> u32 {
        match self {
            ReadPolicy::Group => 0o440,
            ReadPolicy::World => 0o444,
        }
    }
    /// Mode of an executable file and of directories inside objects.
    pub fn exec_mode(self) -> u32 {
        match self {
            ReadPolicy::Group => 0o550,
            ReadPolicy::World => 0o555,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            ReadPolicy::Group => "group",
            ReadPolicy::World => "world",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "group" => Some(ReadPolicy::Group),
            "world" => Some(ReadPolicy::World),
            _ => None,
        }
    }
}

/// What to look for while sealing.
#[derive(Clone, Debug, Default)]
pub struct ScanSpec {
    /// Object hashes that may be referenced: the build closure. Each occurrence of
    /// one of these (as 64 hex characters) in content or symlink targets is a reference.
    pub candidates: HashSet<Digest>,
    /// Nix store paths that may be referenced (the build's Nix closure), by hash part.
    /// Found the way Nix finds references: by the 32-character hash part.
    pub nix: HashMap<[u8; NIX_HASH_LEN], NixPath>,
    /// Byte strings that must not occur: the sandbox nonce, physical store roots, the
    /// project root, `$HOME`, … (§5.2).
    pub forbidden: Vec<Forbidden>,
}

/// A forbidden byte string and what it is, for reporting ("sandbox root", "store root", …).
#[derive(Clone, PartialEq, Eq)]
pub struct Forbidden {
    pub label: String,
    pub bytes: Vec<u8>,
    /// A secret's value (D-97): no excerpt shows it, it shows as `[<label>]`.
    pub secret: bool,
}

impl Forbidden {
    pub fn new(label: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Forbidden {
            label: label.into(),
            bytes: bytes.into(),
            secret: false,
        }
    }

    /// A secret's value: found like any forbidden string, but never shown.
    pub fn secret(name: &str, bytes: impl Into<Vec<u8>>) -> Self {
        Forbidden {
            label: format!("secret {name}"),
            bytes: bytes.into(),
            secret: true,
        }
    }
}

impl std::fmt::Debug for Forbidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("Forbidden");
        d.field("label", &self.label);
        if self.secret {
            d.field("bytes", &"<secret>");
        } else {
            d.field("bytes", &String::from_utf8_lossy(&self.bytes));
        }
        d.finish()
    }
}

/// `window[lo..hi]`, lossily decoded, with every secret in it (and the part of one that runs
/// over either end of `window`, from 2 bytes) shown as `[secret <name>]` (D-97).
fn excerpt(window: &[u8], lo: usize, hi: usize, forbidden: &[Forbidden]) -> String {
    // Covered ranges and their label, in window positions.
    let mut covered: Vec<(usize, usize, &str)> = Vec::new();
    for f in forbidden.iter().filter(|f| f.secret && !f.bytes.is_empty()) {
        let n = f.bytes.len();
        for pos in memchr::memmem::find_iter(window, &f.bytes) {
            covered.push((pos, pos + n, &f.label));
        }
        // A value that began before the window, or goes on after it.
        for k in (2..n).rev() {
            if window.len() >= k && window.ends_with(&f.bytes[..k]) {
                covered.push((window.len() - k, window.len(), &f.label));
                break;
            }
        }
        for k in (2..n).rev() {
            if window.len() >= k && window.starts_with(&f.bytes[n - k..]) {
                covered.push((0, k, &f.label));
                break;
            }
        }
    }
    covered.retain(|&(a, b, _)| a < hi && b > lo);
    covered.sort();
    let mut out = Vec::new();
    let mut i = lo;
    for (a, b, label) in covered {
        if b <= i {
            continue;
        }
        if a > i {
            out.extend_from_slice(&window[i..a]);
        }
        out.extend_from_slice(format!("[{label}]").as_bytes());
        i = b;
    }
    if i < hi {
        out.extend_from_slice(&window[i..hi]);
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// At most this many captures are recorded in detail; the rest are only counted.
pub const MAX_CAPTURES: usize = 100;
/// Bytes of context on each side of a capture in its excerpt.
const EXCERPT_CONTEXT: usize = 40;

/// One occurrence of a forbidden byte string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    /// Path relative to the object root.
    pub path: PathBuf,
    /// Byte offset in the file (or in the symlink target).
    pub offset: u64,
    /// The [`Forbidden::label`] that matched.
    pub pattern: String,
    /// The match with some context, lossily decoded.
    pub excerpt: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanResult {
    pub refs: BTreeSet<Digest>,
    pub nix_refs: BTreeSet<NixPath>,
    /// The first [`MAX_CAPTURES`] captures.
    pub captures: Vec<Capture>,
    /// Total number of captures found, including those not recorded.
    pub captures_total: u64,
}

/// Seal the object rooted at `root`. Afterwards everything is normalized to its final
/// mode and mtime, **except the root directory, which stays owner-writable**:
/// moving a directory to a different parent needs write permission on the directory
/// itself. The caller finishes it with [`finish_root`] after placing it.
pub fn seal(
    root: &Path,
    policy: ReadPolicy,
    spec: &ScanSpec,
) -> Result<(Node, ScanResult), Report<SealError>> {
    seal_reusing(root, policy, spec, &HashMap::new())
}

/// [`seal`], but the files in `known` (path relative to the root → `blob_` hash) are not
/// read: they are hard links of files of committed objects (D-62), whose content is known
/// and can't have changed. Only for objects that are not scanned (an empty `spec`).
pub fn seal_reusing(
    root: &Path,
    policy: ReadPolicy,
    spec: &ScanSpec,
    known: &HashMap<PathBuf, Digest>,
) -> Result<(Node, ScanResult), Report<SealError>> {
    seal_sharing(root, policy, spec, known, &Shared::new())
}

/// The smallest file [`seal_sharing`] replaces by a hard link (D-164): small files cost
/// little, and the most common ones would reach a file system's link limit.
pub const SHARE_MIN: u64 = 64 * 1024;

/// Sealed files of committed objects of the same store, by content and exec bit (D-164).
pub type Shared = HashMap<(Digest, bool), PathBuf>;

/// [`seal_reusing`], and a file of at least [`SHARE_MIN`] bytes whose content and exec bit
/// are those of a file in `share` becomes a hard link of that file, once hashed and scanned
/// (D-164). A link that can't be made leaves the file as it is.
pub fn seal_sharing(
    root: &Path,
    policy: ReadPolicy,
    spec: &ScanSpec,
    known: &HashMap<PathBuf, Digest>,
    share: &Shared,
) -> Result<(Node, ScanResult), Report<SealError>> {
    let ctx = Ctx {
        policy,
        spec,
        known,
        share,
        // Beside the payload, in the stage: a link made there and renamed over a file never
        // shows up in a directory being read.
        tmp: root.with_file_name(".share"),
    };
    let mut res = ScanResult::default();
    let node = walk(root, Path::new(""), true, &ctx, &mut res)?;
    Ok((node, res))
}

/// Does the tree at `root` hold a file of at least [`SHARE_MIN`] bytes (D-164)? Reads only
/// metadata; errors count as no (sealing reports them).
pub fn has_shareable(root: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(root) else {
        return false;
    };
    if meta.is_file() {
        return meta.len() >= SHARE_MIN;
    }
    if !meta.is_dir() {
        return false;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|e| has_shareable(&e.path()))
}

struct Ctx<'a> {
    policy: ReadPolicy,
    spec: &'a ScanSpec,
    known: &'a HashMap<PathBuf, Digest>,
    share: &'a Shared,
    tmp: PathBuf,
}

/// Replace the sealed-to-be file `dst` by a hard link of `src`, a sealed file of a committed
/// object, if `src` is sealed as `dst` will be (mode, mtime, size). False if anything is
/// otherwise or fails: then `dst` is untouched.
fn link_over(src: &Path, dst: &Path, tmp: &Path, mode: u32, size: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(m) = fs::symlink_metadata(src) else {
        return false;
    };
    if !m.is_file() || m.len() != size || m.mode() & 0o7777 != mode || m.mtime() != NORMALIZED_MTIME
    {
        return false;
    }
    let _ = fs::remove_file(tmp);
    if fs::hard_link(src, tmp).is_err() {
        return false;
    }
    if fs::rename(tmp, dst).is_err() {
        let _ = fs::remove_file(tmp);
        return false;
    }
    true
}

/// Final mode and mtime of an object's root directory, after it has been placed.
pub fn finish_root(root: &Path, policy: ReadPolicy) -> Result<(), Report<SealError>> {
    let meta = fs::symlink_metadata(root).pass()?;
    if meta.is_dir() {
        fs::set_permissions(root, Permissions::from_mode(policy.exec_mode())).pass()?;
        set_mtime(root)?;
    }
    Ok(())
}

fn walk(
    path: &Path,
    rel: &Path,
    is_root: bool,
    ctx: &Ctx,
    res: &mut ScanResult,
) -> Result<Node, Report<SealError>> {
    let Ctx {
        policy,
        spec,
        known,
        share,
        ..
    } = *ctx;
    let meta = fs::symlink_metadata(path).pass()?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = fs::read_link(path).pass()?;
        let target = target.as_os_str().as_bytes();
        let mut sc = Scanner::new(spec);
        sc.feed(target, rel, res);
        set_mtime(path)?;
        Ok(Node::symlink(target))
    } else if ft.is_file() {
        let exec = meta.permissions().mode() & 0o100 != 0;
        if let Some(blob) = known.get(rel) {
            // Already sealed: right mode and mtime.
            return Ok(Node::file_from_parts(exec, meta.len(), *blob));
        }
        let mut f = fs::File::open(path).pass()?;
        let mut h = blake3::Hasher::new();
        let mut sc = Scanner::new(spec);
        let mut size = 0u64;
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = f.read(&mut buf).pass()?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            sc.feed(&buf[..n], rel, res);
            size += n as u64;
        }
        drop(f);
        let blob = Digest(*h.finalize().as_bytes());
        let mode = if exec {
            policy.exec_mode()
        } else {
            policy.file_mode()
        };
        let linked = size >= SHARE_MIN
            && share
                .get(&(blob, exec))
                .is_some_and(|src| link_over(src, path, &ctx.tmp, mode, size));
        if !linked {
            fs::set_permissions(path, Permissions::from_mode(mode)).pass()?;
            set_mtime(path)?;
        }
        Ok(Node::file_from_parts(exec, size, blob))
    } else if ft.is_dir() {
        let mut entries = BTreeMap::new();
        for e in fs::read_dir(path).pass()? {
            let e = e.pass()?;
            let name = e.file_name();
            check_name(name.as_bytes()).pass()?;
            let child = walk(&e.path(), &rel.join(&name), false, ctx, res)?;
            entries.insert(name.as_bytes().to_vec(), child);
        }
        let mode = if is_root {
            policy.exec_mode() | 0o200
        } else {
            policy.exec_mode()
        };
        fs::set_permissions(path, Permissions::from_mode(mode)).pass()?;
        set_mtime(path)?;
        Ok(Node::dir(entries).pass()?)
    } else {
        Err(passed(TreeError::Unsupported(path.to_owned())))
    }
}

/// Set atime and mtime to [`NORMALIZED_MTIME`] without following symlinks.
pub fn set_mtime(path: &Path) -> Result<(), Report<SealError>> {
    let c = CString::new(path.as_os_str().as_bytes()).expect("path without NUL");
    let t = libc::timespec {
        tv_sec: NORMALIZED_MTIME as libc::time_t,
        tv_nsec: 0,
    };
    let times = [t, t];
    // SAFETY: valid NUL-terminated path and a two-element timespec array.
    let r = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if r != 0 {
        let e = io::Error::last_os_error();
        return Err(passed(io::Error::new(
            e.kind(),
            format!("setting mtime of {}: {e}", path.display()),
        )));
    }
    Ok(())
}

/// Streaming scanner. Keeps a carry of the previous chunk's tail so that matches
/// spanning chunk boundaries are found.
struct Scanner<'a> {
    spec: &'a ScanSpec,
    carry: Vec<u8>,
    keep: usize,
    /// File offset of the first byte of `carry`.
    carry_offset: u64,
}

impl<'a> Scanner<'a> {
    fn new(spec: &'a ScanSpec) -> Self {
        let longest = spec
            .forbidden
            .iter()
            .map(|f| f.bytes.len())
            .max()
            .unwrap_or(0);
        Scanner {
            spec,
            carry: Vec::new(),
            keep: (HASH_HEX_LEN - 1)
                .max(longest.saturating_sub(1))
                .max(EXCERPT_CONTEXT),
            carry_offset: 0,
        }
    }

    fn feed(&mut self, chunk: &[u8], rel: &Path, res: &mut ScanResult) {
        if self.spec.candidates.is_empty()
            && self.spec.nix.is_empty()
            && self.spec.forbidden.is_empty()
        {
            return;
        }
        let mut window = std::mem::take(&mut self.carry);
        let seen = window.len();
        window.extend_from_slice(chunk);

        if !self.spec.candidates.is_empty() {
            scan_hex(&window, &self.spec.candidates, &mut res.refs);
        }
        if !self.spec.nix.is_empty() {
            scan_nix(&window, &self.spec.nix, &mut res.nix_refs);
        }
        for f in &self.spec.forbidden {
            if f.bytes.is_empty() {
                continue;
            }
            for pos in memchr::memmem::find_iter(&window, &f.bytes) {
                // A match lying entirely in the carry was counted in the previous window.
                if pos + f.bytes.len() <= seen {
                    continue;
                }
                res.captures_total += 1;
                if res.captures.len() < MAX_CAPTURES {
                    let lo = pos.saturating_sub(EXCERPT_CONTEXT);
                    let hi = (pos + f.bytes.len() + EXCERPT_CONTEXT).min(window.len());
                    res.captures.push(Capture {
                        path: rel.to_owned(),
                        offset: self.carry_offset + pos as u64,
                        pattern: f.label.clone(),
                        excerpt: excerpt(&window, lo, hi, &self.spec.forbidden),
                    });
                }
            }
        }

        let start = window.len().saturating_sub(self.keep);
        self.carry_offset += start as u64;
        self.carry = window[start..].to_vec();
    }
}

/// Every 64-character window of lowercase hex is checked against the candidates.
fn scan_hex(buf: &[u8], candidates: &HashSet<Digest>, refs: &mut BTreeSet<Digest>) {
    let is_hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    let mut i = 0;
    while i < buf.len() {
        if !is_hex(buf[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < buf.len() && is_hex(buf[i]) {
            i += 1;
        }
        if i - start >= HASH_HEX_LEN {
            for w in start..=(i - HASH_HEX_LEN) {
                let s = std::str::from_utf8(&buf[w..w + HASH_HEX_LEN]).expect("hex is ASCII");
                if let Ok(d) = Digest::from_hex(s)
                    && candidates.contains(&d)
                {
                    refs.insert(d);
                }
            }
        }
    }
}

/// Every 32-character window of Nix base32 is checked against the candidates' hash parts.
fn scan_nix(
    buf: &[u8],
    candidates: &HashMap<[u8; NIX_HASH_LEN], NixPath>,
    refs: &mut BTreeSet<NixPath>,
) {
    let mut i = 0;
    while i < buf.len() {
        if !is_nix_base32(buf[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < buf.len() && is_nix_base32(buf[i]) {
            i += 1;
        }
        if i - start >= NIX_HASH_LEN {
            for w in start..=(i - NIX_HASH_LEN) {
                let part: &[u8; NIX_HASH_LEN] =
                    buf[w..w + NIX_HASH_LEN].try_into().expect("window");
                if let Some(p) = candidates.get(part) {
                    refs.insert(p.clone());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a file sealed as the new one will be takes its place.
    #[test]
    fn only_an_equal_sealed_file_is_linked() {
        let dir = tempfile::tempdir().unwrap();
        let [src, dst, tmp] = ["src", "dst", "tmp"].map(|n| dir.path().join(n));
        fs::write(&src, "abc").unwrap();
        fs::write(&dst, "abc").unwrap();
        let set = |mode, mtime| {
            fs::set_permissions(&src, Permissions::from_mode(0o644)).unwrap();
            let f = fs::OpenOptions::new().write(true).open(&src).unwrap();
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime);
            f.set_modified(t).unwrap();
            fs::set_permissions(&src, Permissions::from_mode(mode)).unwrap();
        };
        let sealed = NORMALIZED_MTIME as u64;
        let links = |size| link_over(&src, &dst, &tmp, 0o444, size);
        for (mode, mtime, size) in [
            (0o444, sealed, 4),
            (0o440, sealed, 3),
            (0o444, sealed + 1, 3),
        ] {
            set(mode, mtime);
            assert!(!links(size), "{mode:o} {mtime} {size}");
        }
        assert!(!link_over(dir.path(), &dst, &tmp, 0o444, 3));
        set(0o444, sealed);
        assert!(links(3));
        let ino = |p: &Path| std::os::unix::fs::MetadataExt::ino(&fs::metadata(p).unwrap());
        assert_eq!(ino(&src), ino(&dst));
        assert!(!tmp.exists());
    }

    #[test]
    fn hex_scan_finds_embedded_and_ignores_others() {
        let d = Digest::of(b"x");
        let other = Digest::of(b"y");
        let cands: HashSet<_> = [d].into();
        let text = format!(
            "../../{}/{}/f and {} and 0{}",
            &d.to_hex()[..2],
            d.to_hex(),
            other.to_hex(),
            d.to_hex()
        );
        let mut refs = BTreeSet::new();
        scan_hex(text.as_bytes(), &cands, &mut refs);
        assert_eq!(refs, [d].into());
    }

    #[test]
    fn scanner_spans_chunks() {
        let d = Digest::of(b"x");
        let spec = ScanSpec {
            candidates: [d].into(),
            forbidden: vec![Forbidden::new("sandbox root", b"/xin-NONCE".to_vec())],
            ..Default::default()
        };
        let hex = d.to_hex();
        let mut res = ScanResult::default();
        let mut sc = Scanner::new(&spec);
        sc.feed(
            format!("zz{}", &hex[..10]).as_bytes(),
            Path::new("f"),
            &mut res,
        );
        sc.feed(
            format!("{}zz/xin-NO", &hex[10..]).as_bytes(),
            Path::new("f"),
            &mut res,
        );
        sc.feed(b"NCE/o", Path::new("f"), &mut res);
        assert_eq!(res.refs, [d].into());
        assert_eq!(res.captures_total, 1);
        let c = &res.captures[0];
        assert_eq!(
            (c.path.as_path(), c.pattern.as_str()),
            (Path::new("f"), "sandbox root")
        );
        assert_eq!(c.offset, 2 + 64 + 2);
        assert!(c.excerpt.contains("/xin-NONCE/o"), "{}", c.excerpt);
    }

    #[test]
    fn an_excerpt_shows_the_name_of_a_secret() {
        let secret = |label: &str, bytes: &[u8]| Forbidden {
            bytes: bytes.to_vec(),
            label: label.into(),
            secret: true,
        };
        let forbidden = [
            secret("a", b"hunter2"),
            secret("b", b"ter2xyz"),
            secret("none", b""),
            Forbidden {
                secret: false,
                ..secret("path", b"/xin")
            },
        ];
        let all = |w: &str| excerpt(w.as_bytes(), 0, w.len(), &forbidden);
        assert_eq!(all("no /xin here"), "no /xin here");
        assert_eq!(all("x hunter2 y"), "x [a] y");
        assert_eq!(all("hunter2hunter2"), "[a][a]");
        // One that goes on into the other.
        assert_eq!(all("-hunter2xyz-"), "-[a][b]-");
        // Cut by the window: from 2 bytes.
        assert_eq!(all("r2 and hu"), "[a] and [a]");
        assert_eq!(all("2 and h"), "2 and h");
        // Only what is in the part shown.
        let w = b"hunter2 abc hunter2";
        assert_eq!(excerpt(w, 7, 12, &forbidden), " abc ");
        assert_eq!(excerpt(w, 6, 13, &forbidden), "[a] abc [a]");
    }

    #[test]
    fn excerpts_never_show_a_secret() {
        let spec = ScanSpec {
            forbidden: vec![
                Forbidden::new("sandbox root", b"/xin-NONCE".to_vec()),
                Forbidden::secret("tok", b"hunter2hunter2".to_vec()),
            ],
            ..Default::default()
        };
        let mut res = ScanResult::default();
        let mut sc = Scanner::new(&spec);
        // A secret next to another capture, and one split over two pieces.
        sc.feed(
            b"token=hunter2hunter2 at /xin-NONCE/o, again hunter2hun",
            Path::new("f"),
            &mut res,
        );
        sc.feed(b"ter2 end", Path::new("f"), &mut res);
        assert_eq!(res.captures_total, 3, "{:?}", res.captures);
        for c in &res.captures {
            assert!(!c.excerpt.contains("hunter"), "{c:?}");
            assert!(!c.excerpt.contains("ter2"), "{c:?}");
        }
        let labels: Vec<&str> = res.captures.iter().map(|c| c.pattern.as_str()).collect();
        assert!(labels.contains(&"secret tok") && labels.contains(&"sandbox root"));
        assert!(
            res.captures
                .iter()
                .any(|c| c.excerpt.contains("token=[secret tok] at /xin-NONCE"))
        );
        assert!(!format!("{spec:?}").contains("hunter"));
    }

    #[test]
    fn captures_are_capped_but_counted() {
        let spec = ScanSpec {
            forbidden: vec![Forbidden::new("home", b"/home/u".to_vec())],
            ..Default::default()
        };
        let mut res = ScanResult::default();
        let mut sc = Scanner::new(&spec);
        for _ in 0..30 {
            sc.feed(
                "x /home/u/a ".repeat(10).as_bytes(),
                Path::new("f"),
                &mut res,
            );
        }
        assert_eq!(res.captures_total, 300);
        assert_eq!(res.captures.len(), MAX_CAPTURES);
        assert_eq!(res.captures[1].offset, 12 + 2);
    }

    #[test]
    fn nix_refs_by_hash_part() {
        let p = NixPath::new("/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-greet").unwrap();
        let q = NixPath::new("/nix/store/shlmbv0gl2pdannqp2ngdpjh3i69isma-msg").unwrap();
        let spec = ScanSpec {
            nix: [(p.hash_part(), p.clone()), (q.hash_part(), q.clone())].into(),
            ..Default::default()
        };
        let mut res = ScanResult::default();
        let mut sc = Scanner::new(&spec);
        // Split across chunks; a bare hash part (no /nix/store prefix) counts too, as in Nix.
        sc.feed(
            b"#!/bin/sh\nexec /nix/store/rcykw2a14017ig",
            Path::new("f"),
            &mut res,
        );
        sc.feed(
            b"sv3jnkvd66dyb8krn6-greet/bin/greet; zz",
            Path::new("f"),
            &mut res,
        );
        assert_eq!(res.nix_refs, [p].into());
    }

    #[test]
    fn an_excerpt_has_some_text_on_each_side() {
        let spec = ScanSpec {
            forbidden: vec![Forbidden::new("x", b"/xin".to_vec())],
            ..Default::default()
        };
        let mut res = ScanResult::default();
        let mut sc = Scanner::new(&spec);
        let [before, after] = ["b", "a"].map(|c| c.repeat(100));
        sc.feed(
            format!("{before}/xin{after}").as_bytes(),
            Path::new("f"),
            &mut res,
        );
        let c = &res.captures[0];
        let expected = format!("{}/xin{}", &before[..40], &after[..40]);
        assert_eq!((c.offset, &c.excerpt), (100, &expected));
    }

    #[test]
    fn only_big_files_are_worth_sharing() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("a/b");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("small"), vec![0; 65_535]).unwrap();
        fs_err::os::unix::fs::symlink("small", sub.join("link")).unwrap();
        assert!(!has_shareable(dir.path()));
        fs::write(sub.join("big"), vec![0; 65_536]).unwrap();
        assert!(has_shareable(dir.path()));
        assert!(!has_shareable(&dir.path().join("none")));
    }
}
