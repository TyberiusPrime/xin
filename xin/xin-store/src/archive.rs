//! The transfer form of an object (D-49): its manifest, then the **content stream**, which
//! is the contents of its files concatenated in tree order (depth first, entries in
//! bytewise name order, the hashing order of D-7). Nothing else: names, types, sizes, exec
//! bits and symlink targets are all in the manifest, which the receiver checks against the
//! OH before it reads a byte of content. So the stream of an object is a pure function of
//! its OH, and a transfer resumes at any byte offset.

use std::ffi::OsStr;
use std::fs::Permissions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use fs_err as fs;

use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::canon::Value;
use crate::codec::{CanonBytes, from_value, to_value};
use crate::hash::{Blob, Digest};
use crate::report::{Pass, Passed, Report};
use crate::tree::Node;

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
    #[error("manifest: {0}")]
    Manifest(String),
    #[error("{path}: content does not match the manifest ({why})")]
    Mismatch { path: String, why: String },
}

type Result<T, E = Report<ArchiveError>> = std::result::Result<T, E>;

fn bad(why: impl Into<String>) -> ArchiveError {
    ArchiveError::Manifest(why.into())
}

/// The tree a manifest describes (the inverse of `manifest_value`), from a whole manifest as
/// remotes send it. Its OH is computed, not read: compare it with the one you asked for.
pub fn tree_from_manifest(m: &Value) -> Result<Node> {
    let Value::Object(m) = m else {
        return Err(Report::new(bad("expected an object")));
    };
    tree_from_value(m.get("tree").ok_or_else(|| bad("no tree"))?)
}

/// The tree a manifest's `tree` describes (`Store::tree_value`). Its OH is computed.
pub fn tree_from_value(v: &Value) -> Result<Node> {
    from_value::<TreeRec>(v)
        .map_err(|e| bad(e.to_string()))?
        .into_node()
}

/// A tree node as a manifest writes it (`t` is `f`, `l` or `d`); a [`Layout`] is the same
/// without `h`.
#[serde_as]
#[derive(Serialize, Deserialize)]
#[serde(tag = "t")]
pub(crate) enum TreeRec {
    #[serde(rename = "f")]
    File {
        #[serde(default)]
        x: bool,
        size: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        h: Option<Blob>,
    },
    #[serde(rename = "l")]
    Symlink {
        #[serde_as(as = "CanonBytes")]
        to: Vec<u8>,
    },
    #[serde(rename = "d")]
    Dir {
        #[serde_as(as = "Vec<(CanonBytes, _)>")]
        e: Vec<(Vec<u8>, TreeRec)>,
    },
}

impl TreeRec {
    pub(crate) fn of_node(n: &Node) -> TreeRec {
        match n {
            Node::File {
                exec, size, blob, ..
            } => TreeRec::File {
                x: *exec,
                size: *size,
                h: Some(Blob::new(*blob)),
            },
            Node::Symlink { target, .. } => TreeRec::Symlink { to: target.clone() },
            Node::Dir { entries, .. } => TreeRec::Dir {
                e: entries
                    .iter()
                    .map(|(n, c)| (n.clone(), TreeRec::of_node(c)))
                    .collect(),
            },
        }
    }

    fn into_node(self) -> Result<Node> {
        match self {
            TreeRec::File { x, size, h } => Ok(Node::file_from_parts(
                x,
                size,
                h.ok_or_else(|| bad("file without h"))?.digest,
            )),
            TreeRec::Symlink { to } => Ok(Node::symlink(&to)),
            TreeRec::Dir { e } => {
                let entries = e
                    .into_iter()
                    .map(|(n, c)| Ok((n, c.into_node()?)))
                    .collect::<Result<Vec<_>>>()?;
                Ok(Node::dir(entries).map_err(|e| bad(e.to_string()))?)
            }
        }
    }

    fn of_layout(l: &Layout) -> TreeRec {
        match l {
            Layout::File { exec, size } => TreeRec::File {
                x: *exec,
                size: *size,
                h: None,
            },
            Layout::Symlink { target } => TreeRec::Symlink { to: target.clone() },
            Layout::Dir(entries) => TreeRec::Dir {
                e: entries
                    .iter()
                    .map(|(n, c)| (n.clone(), TreeRec::of_layout(c)))
                    .collect(),
            },
        }
    }

    fn into_layout(self) -> Result<Layout> {
        Ok(match self {
            TreeRec::File { x, size, .. } => Layout::File { exec: x, size },
            TreeRec::Symlink { to } => Layout::Symlink { target: to },
            TreeRec::Dir { e } => {
                let mut entries = std::collections::BTreeMap::new();
                for (name, child) in e {
                    if name.is_empty() || name.contains(&b'/') || name == b"." || name == b".." {
                        return Err(Report::new(bad("layout: bad entry name")));
                    }
                    entries.insert(name, child.into_layout()?);
                }
                Layout::Dir(entries)
            }
        })
    }
}

/// A file of the stream: its path relative to the object root (empty for a single-file
/// object), size and content hash (`None` for a [`Layout`]: not checked per file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamFile {
    pub rel: PathBuf,
    pub size: u64,
    pub blob: Option<Digest>,
    pub exec: bool,
}

/// A tree's shape without content hashes (D-52): what a Nix path is sent as, so the sender
/// reads it once. Its stream is in the same order as an object's; the receiver checks the
/// whole against something else (the NAR hash).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Layout {
    File { exec: bool, size: u64 },
    Symlink { target: Vec<u8> },
    Dir(std::collections::BTreeMap<Vec<u8>, Layout>),
}

impl Layout {
    /// The layout of the tree at `path` (only metadata is read).
    pub fn of(path: &Path) -> io::Result<Layout> {
        let meta = fs::symlink_metadata(path)?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            Ok(Layout::Symlink {
                target: fs::read_link(path)?.into_os_string().into_encoded_bytes(),
            })
        } else if ft.is_file() {
            Ok(Layout::File {
                exec: meta.permissions().mode() & 0o100 != 0,
                size: meta.len(),
            })
        } else if ft.is_dir() {
            let mut entries = std::collections::BTreeMap::new();
            for e in fs::read_dir(path)? {
                let name = e?.file_name();
                entries.insert(name.as_bytes().to_vec(), Layout::of(&path.join(&name))?);
            }
            Ok(Layout::Dir(entries))
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: not a file, symlink or directory", path.display()),
            ))
        }
    }

    /// Like a manifest's `tree`, without `h`.
    pub fn to_value(&self) -> Value {
        to_value(&TreeRec::of_layout(self)).expect("file size within 2^53")
    }

    pub fn from_value(v: &Value) -> Result<Layout> {
        from_value::<TreeRec>(v)
            .map_err(|e| bad(format!("layout: {e}")))?
            .into_layout()
    }

    /// The files in stream order.
    pub fn files(&self) -> Vec<StreamFile> {
        fn walk(l: &Layout, rel: &Path, out: &mut Vec<StreamFile>) {
            match l {
                Layout::File { exec, size } => out.push(StreamFile {
                    rel: rel.to_owned(),
                    size: *size,
                    blob: None,
                    exec: *exec,
                }),
                Layout::Symlink { .. } => {}
                Layout::Dir(entries) => {
                    for (name, child) in entries {
                        walk(child, &rel.join(OsStr::from_bytes(name)), out);
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(self, Path::new(""), &mut out);
        out
    }

    pub fn total_size(&self) -> u64 {
        self.files().iter().map(|f| f.size).sum()
    }

    fn skeleton(&self, p: &Path) -> io::Result<()> {
        match self {
            Layout::File { .. } => Ok(()),
            Layout::Symlink { target } => {
                fs_err::os::unix::fs::symlink(OsStr::from_bytes(target), p)
            }
            Layout::Dir(entries) => {
                fs::create_dir(p)?;
                entries
                    .iter()
                    .try_for_each(|(n, c)| c.skeleton(&p.join(OsStr::from_bytes(n))))
            }
        }
    }
}

/// `root/rel`; `root` itself for the empty `rel` of a single-file object (a join would
/// add a trailing slash).
fn under(root: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() {
        root.to_owned()
    } else {
        root.join(rel)
    }
}

/// The files of `node` in stream order.
pub fn stream_files(node: &Node) -> Vec<StreamFile> {
    fn walk(n: &Node, rel: &Path, out: &mut Vec<StreamFile>) {
        match n {
            Node::File {
                exec, size, blob, ..
            } => out.push(StreamFile {
                rel: rel.to_owned(),
                size: *size,
                blob: Some(*blob),
                exec: *exec,
            }),
            Node::Symlink { .. } => {}
            Node::Dir { entries, .. } => {
                for (name, child) in entries {
                    walk(child, &rel.join(OsStr::from_bytes(name)), out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(node, Path::new(""), &mut out);
    out
}

/// Reads the content stream of the object at `root` (a file or directory laid out as
/// `node` says), from `offset` on. A file shorter than the manifest says is an error;
/// the receiver catches every other difference by hash.
pub struct ContentReader {
    root: PathBuf,
    files: Vec<StreamFile>,
    /// Index of the current file, and the open file positioned in it.
    at: usize,
    open: Option<(fs::File, u64)>,
    skip: u64,
}

impl ContentReader {
    pub fn new(root: &Path, node: &Node, offset: u64) -> ContentReader {
        Self::of_files(root, stream_files(node), offset)
    }

    /// The stream of the tree at `root` laid out as `layout` says (D-52).
    pub fn of_layout(root: &Path, layout: &Layout) -> ContentReader {
        Self::of_files(root, layout.files(), 0)
    }

    fn of_files(root: &Path, files: Vec<StreamFile>, offset: u64) -> ContentReader {
        ContentReader {
            root: root.to_owned(),
            files,
            at: 0,
            open: None,
            skip: offset,
        }
    }

    /// Bytes from `offset` to the end.
    pub fn len_from(node: &Node, offset: u64) -> u64 {
        node.total_size().saturating_sub(offset)
    }
}

impl Read for ContentReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let Some(f) = self.files.get(self.at) else {
                return Ok(0);
            };
            if self.open.is_none() {
                if self.skip >= f.size {
                    self.skip -= f.size;
                    self.at += 1;
                    continue;
                }
                let mut file = fs::File::open(under(&self.root, &f.rel))?;
                file.seek(SeekFrom::Start(self.skip))?;
                self.open = Some((file, f.size - self.skip));
                self.skip = 0;
            }
            let (file, left) = self.open.as_mut().expect("opened above");
            if *left == 0 {
                self.open = None;
                self.at += 1;
                continue;
            }
            let want = buf.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
            let n = file.read(&mut buf[..want])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!(
                        "{}: shorter than its manifest says",
                        under(&self.root, &f.rel).display()
                    ),
                ));
            }
            *left -= n as u64;
            return Ok(n);
        }
    }
}

/// Directories and symlinks of `n` at `p`; with `existing`, what is there already counts.
fn skeleton(n: &Node, p: &Path, existing: bool) -> io::Result<()> {
    let made = match n {
        Node::File { .. } => return Ok(()),
        Node::Symlink { target, .. } => fs_err::os::unix::fs::symlink(OsStr::from_bytes(target), p),
        Node::Dir { .. } => fs::create_dir(p),
    };
    match made {
        Err(e) if existing && e.kind() == io::ErrorKind::AlreadyExists => {}
        r => r?,
    }
    if let Node::Dir { entries, .. } = n {
        entries
            .iter()
            .try_for_each(|(name, c)| skeleton(c, &p.join(OsStr::from_bytes(name)), existing))?;
    }
    Ok(())
}

/// Unpacks a content stream into `dest` (a stage's payload path), checking each file
/// against its hash as it completes. Feed it with [`Unpacker::write`] from
/// [`Unpacker::offset`] on: after a broken connection, ask for the rest from there.
pub struct Unpacker {
    dest: PathBuf,
    files: Vec<StreamFile>,
    at: usize,
    /// The current file, its hasher and the bytes it still needs.
    open: Option<(fs::File, blake3::Hasher, u64)>,
    offset: u64,
}

impl Unpacker {
    /// Create the skeleton (directories, symlinks) of `node` at `dest`.
    pub fn new(dest: &Path, node: &Node) -> Result<Unpacker> {
        skeleton(node, dest, false).pass()?;
        let mut u = Unpacker {
            dest: dest.to_owned(),
            files: stream_files(node),
            at: 0,
            open: None,
            offset: 0,
        };
        u.advance()?;
        Ok(u)
    }

    /// Create the skeleton of `layout` at `dest`; its files are not checked one by one (D-52).
    pub fn of_layout(dest: &Path, layout: &Layout) -> Result<Unpacker> {
        layout.skeleton(dest).pass()?;
        let mut u = Unpacker {
            dest: dest.to_owned(),
            files: layout.files(),
            at: 0,
            open: None,
            offset: 0,
        };
        u.advance()?;
        Ok(u)
    }

    /// Go on with what an earlier unpacker left at `dest` (D-51), or start if there is
    /// nothing. Files that are complete and hash right count; the first one that doesn't
    /// is where the stream resumes: a shorter file is re-hashed and appended to, anything
    /// else there is written again.
    pub fn resume(dest: &Path, node: &Node) -> Result<Unpacker> {
        if fs::symlink_metadata(dest).is_err() {
            return Unpacker::new(dest, node);
        }
        skeleton(node, dest, true).pass()?;
        let mut u = Unpacker {
            dest: dest.to_owned(),
            files: stream_files(node),
            at: 0,
            open: None,
            offset: 0,
        };
        while u.at < u.files.len() {
            let f = &u.files[u.at];
            let path = under(dest, &f.rel);
            let Ok(mut file) = fs::File::open(&path) else {
                break;
            };
            let len = file.metadata().pass()?.len();
            if len > f.size {
                break;
            }
            let mut hasher = blake3::Hasher::new();
            let copied = io::copy(&mut (&mut file).take(len), &mut hasher).pass()?;
            if copied != len {
                break;
            }
            if len < f.size {
                let append = fs::OpenOptions::new().append(true).open(&path).pass()?;
                u.open = Some((append, hasher, f.size - len));
                u.offset += len;
                break;
            }
            if f.blob
                .is_some_and(|b| b != Digest(*hasher.finalize().as_bytes()))
            {
                break;
            }
            fs::set_permissions(
                &path,
                Permissions::from_mode(if f.exec { 0o755 } else { 0o644 }),
            )
            .pass()?;
            u.offset += len;
            u.at += 1;
        }
        u.advance()?;
        Ok(u)
    }

    /// Bytes of the stream received so far: where to resume.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn done(&self) -> bool {
        self.at == self.files.len()
    }

    /// Open the next file to fill, finishing empty files on the way.
    fn advance(&mut self) -> Result<()> {
        while self.open.is_none() && self.at < self.files.len() {
            let f = &self.files[self.at];
            let file = fs::File::create(under(&self.dest, &f.rel)).pass()?;
            self.open = Some((file, blake3::Hasher::new(), f.size));
            if f.size == 0 {
                self.finish_file()?;
            }
        }
        Ok(())
    }

    fn finish_file(&mut self) -> Result<()> {
        let (mut file, hasher, _) = self.open.take().expect("a file is open");
        file.flush().pass()?;
        drop(file);
        let f = &self.files[self.at];
        let path = under(&self.dest, &f.rel);
        if f.blob
            .is_some_and(|b| b != Digest(*hasher.finalize().as_bytes()))
        {
            return Err(Report::new(ArchiveError::Mismatch {
                path: f.rel.display().to_string(),
                why: "hash".into(),
            }));
        }
        fs::set_permissions(
            &path,
            Permissions::from_mode(if f.exec { 0o755 } else { 0o644 }),
        )
        .pass()?;
        self.at += 1;
        Ok(())
    }

    /// Take the next bytes of the stream.
    pub fn write(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let Some((file, hasher, left)) = self.open.as_mut() else {
                return Err(Report::new(ArchiveError::Mismatch {
                    path: self.dest.display().to_string(),
                    why: "more content than the manifest says".into(),
                }));
            };
            let n = data.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
            file.write_all(&data[..n]).pass()?;
            hasher.update(&data[..n]);
            *left -= n as u64;
            self.offset += n as u64;
            data = &data[n..];
            if *left == 0 {
                self.finish_file()?;
                self.advance()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(dir: &Path) -> PathBuf {
        let root = dir.join("obj");
        fs::create_dir_all(root.join("b/c")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("a"), "first").unwrap();
        fs::write(root.join("b/c/d"), vec![7u8; 100_000]).unwrap();
        fs::write(root.join("b/zero"), "").unwrap();
        fs::write(root.join("run"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(root.join("run"), Permissions::from_mode(0o755)).unwrap();
        fs_err::os::unix::fs::symlink("a", root.join("link")).unwrap();
        root
    }

    /// D-52: a tree sent by its shape alone comes out the same.
    #[test]
    fn a_layout_makes_the_same_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let src = sample(tmp.path());
        // Executable for the group only: not for a store.
        fs::set_permissions(src.join("a"), Permissions::from_mode(0o654)).unwrap();
        let layout = Layout::of(&src).unwrap();
        let back = Layout::from_value(&layout.to_value()).unwrap();
        assert_eq!(back, layout);
        assert_eq!(layout.total_size(), 5 + 100_000 + 10);
        let exec: Vec<_> = layout.files().into_iter().filter(|f| f.exec).collect();
        assert_eq!(exec.len(), 1);
        assert_eq!(exec[0].rel, Path::new("run"));
        let dest = tmp.path().join("copy");
        let mut u = Unpacker::of_layout(&dest, &back).unwrap();
        let mut all = Vec::new();
        ContentReader::of_layout(&src, &layout)
            .read_to_end(&mut all)
            .unwrap();
        u.write(&all).unwrap();
        assert!(u.done());
        assert_eq!(
            crate::tree::hash_path(&dest).unwrap().oh(),
            crate::tree::hash_path(&src).unwrap().oh()
        );
        for name in ["", ".", "..", "a/b"] {
            let file = TreeRec::File {
                x: false,
                size: 0,
                h: None,
            };
            let dir = TreeRec::Dir {
                e: [(name.as_bytes().to_vec(), file)].into_iter().collect(),
            };
            assert!(dir.into_layout().is_err(), "{name:?}");
        }
    }

    #[test]
    fn stream_round_trip_with_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let src = sample(tmp.path());
        let node = crate::tree::hash_path(&src).unwrap();
        let m = crate::store::manifest_value(&node, &Default::default(), &Default::default());
        let back = tree_from_manifest(&Value::decode_lenient(&m.pretty()).unwrap()).unwrap();
        assert_eq!(back.oh(), node.oh(), "the manifest rebuilds the tree");
        assert_eq!(ContentReader::len_from(&node, 3), 5 + 100_000 + 10 - 3);

        // Received in two pieces, the second asked for from the offset the first reached.
        let dest = tmp.path().join("copy");
        let mut u = Unpacker::new(&dest, &back).unwrap();
        let mut first = vec![0u8; 50_003];
        ContentReader::new(&src, &node, 0)
            .read_exact(&mut first)
            .unwrap();
        u.write(&first).unwrap();
        assert_eq!(u.offset(), 50_003);
        let mut rest = Vec::new();
        ContentReader::new(&src, &node, u.offset())
            .read_to_end(&mut rest)
            .unwrap();
        u.write(&rest).unwrap();
        assert!(u.done());
        assert_eq!(crate::tree::hash_path(&dest).unwrap().oh(), node.oh());
        assert!(u.write(b"x").is_err(), "nothing after the end");

        // Another unpacker goes on where one left off (a new process, D-51): the complete
        // files are checked, the partial one is re-hashed and appended to.
        let dest = tmp.path().join("later");
        let mut u = Unpacker::new(&dest, &back).unwrap();
        u.write(&first).unwrap();
        drop(u);
        let mut u = Unpacker::resume(&dest, &back).unwrap();
        assert_eq!(u.offset(), 50_003);
        let mut rest = Vec::new();
        ContentReader::new(&src, &node, u.offset())
            .read_to_end(&mut rest)
            .unwrap();
        u.write(&rest).unwrap();
        assert!(u.done());
        assert_eq!(crate::tree::hash_path(&dest).unwrap().oh(), node.oh());
        // A damaged complete file is fetched again from its start.
        fs::set_permissions(dest.join("a"), Permissions::from_mode(0o644)).unwrap();
        fs::write(dest.join("a"), "fir5t").unwrap();
        let u = Unpacker::resume(&dest, &back).unwrap();
        assert_eq!(u.offset(), 0);
        assert_eq!(
            Unpacker::resume(&tmp.path().join("nothing"), &back)
                .unwrap()
                .offset(),
            0
        );

        // A corrupted byte fails at its file.
        let mut all = Vec::new();
        ContentReader::new(&src, &node, 0)
            .read_to_end(&mut all)
            .unwrap();
        all[10] ^= 1;
        let mut u = Unpacker::new(&tmp.path().join("bad"), &back).unwrap();
        let e = u.write(&all).unwrap_err().to_string();
        assert!(e.contains("b/c/d: content does not match"), "{e}");

        // Complete already: nothing is left to ask for.
        let done = tmp.path().join("later");
        fs::write(done.join("a"), "first").unwrap();
        let u = Unpacker::resume(&done, &back).unwrap();
        assert!(u.done());
        assert_eq!(u.offset(), node.total_size());
        // Not where another thing is than a directory.
        fs::write(tmp.path().join("file"), "").unwrap();
        fs::write(tmp.path().join("file2"), "").unwrap();
        assert!(Unpacker::new(&tmp.path().join("file"), &back).is_err());
        assert!(Unpacker::resume(&tmp.path().join("file2/x"), &back).is_err());

        // A single-file object.
        let one = tmp.path().join("one");
        fs::write(&one, "solo").unwrap();
        let n = crate::tree::hash_path(&one).unwrap();
        let mut u = Unpacker::new(&tmp.path().join("one-copy"), &n).unwrap();
        let mut s = Vec::new();
        ContentReader::new(&one, &n, 0).read_to_end(&mut s).unwrap();
        u.write(&s).unwrap();
        assert_eq!(
            fs::read_to_string(tmp.path().join("one-copy")).unwrap(),
            "solo"
        );
    }
}
