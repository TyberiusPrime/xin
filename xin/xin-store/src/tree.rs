//! Merkle hashing of objects (design doc D-7).
//!
//! ```text
//! file    := H("xin-file\0" || exec(1 byte: 0|1) || size(u64 LE) || blake3(content))
//! symlink := H("xin-link\0" || target bytes)
//! dir     := H("xin-dir\0"  || for each entry, sorted bytewise by name:
//!                               name || "\0" || node_hash(32 bytes))
//! OH      := hash of the root node
//! ```
//! `H` is plain BLAKE3-256. Names are arbitrary bytes except `/` and NUL, and not
//! empty, `.` or `..`. The executable bit is the owner-execute bit (`S_IXUSR`).
//! Nothing else (mtime, owner, other mode bits, xattrs) is hashed.

use std::collections::BTreeMap;
use std::io::{self, Read};

use fs_err as fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::hash::{Digest, HashKind, Id};
use crate::report::{Pass, Passed, Report};

pub const FILE_TAG: &[u8] = b"xin-file\0";
pub const LINK_TAG: &[u8] = b"xin-link\0";
pub const DIR_TAG: &[u8] = b"xin-dir\0";

#[derive(Debug, thiserror::Error)]
pub enum TreeError {
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
    #[error("{0}: unsupported file type (only files, directories and symlinks)")]
    Unsupported(PathBuf),
    #[error("invalid entry name {0:?}")]
    BadName(Vec<u8>),
}

/// A hashed object tree. It carries everything a manifest needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    File {
        exec: bool,
        size: u64,
        /// Plain BLAKE3 of the content: the `blob_` id.
        blob: Digest,
        hash: Digest,
    },
    Symlink {
        target: Vec<u8>,
        hash: Digest,
    },
    Dir {
        /// `BTreeMap<Vec<u8>, _>` iterates in bytewise name order, which is the hashing order.
        entries: BTreeMap<Vec<u8>, Node>,
        hash: Digest,
    },
}

impl Node {
    /// A file node from its content held in memory.
    pub fn file(exec: bool, content: &[u8]) -> Self {
        Self::file_from_parts(exec, content.len() as u64, Digest::of(content))
    }

    /// A file node from its size and content hash (e.g. when streamed).
    pub fn file_from_parts(exec: bool, size: u64, blob: Digest) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(FILE_TAG);
        h.update(&[exec as u8]);
        h.update(&size.to_le_bytes());
        h.update(&blob.0);
        Node::File {
            exec,
            size,
            blob,
            hash: Digest(*h.finalize().as_bytes()),
        }
    }

    pub fn symlink(target: &[u8]) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(LINK_TAG);
        h.update(target);
        Node::Symlink {
            target: target.to_vec(),
            hash: Digest(*h.finalize().as_bytes()),
        }
    }

    /// A directory node. Fails on an invalid or duplicate name.
    pub fn dir<N: Into<Vec<u8>>>(
        entries: impl IntoIterator<Item = (N, Node)>,
    ) -> Result<Self, Report<TreeError>> {
        let mut map = BTreeMap::new();
        for (name, node) in entries {
            let name = name.into();
            check_name(&name)?;
            if map.contains_key(&name) {
                return Err(Report::new(TreeError::BadName(name)));
            }
            map.insert(name, node);
        }
        Ok(Self::dir_from_map(map))
    }

    fn dir_from_map(entries: BTreeMap<Vec<u8>, Node>) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(DIR_TAG);
        for (name, node) in &entries {
            h.update(name);
            h.update(b"\0");
            h.update(&node.hash().0);
        }
        Node::Dir {
            entries,
            hash: Digest(*h.finalize().as_bytes()),
        }
    }

    pub fn hash(&self) -> Digest {
        match self {
            Node::File { hash, .. } | Node::Symlink { hash, .. } | Node::Dir { hash, .. } => *hash,
        }
    }

    /// The object hash if this node is the root of an object.
    pub fn oh(&self) -> Id {
        Id::new(HashKind::Oh, self.hash())
    }

    /// Total size of file content in this tree.
    pub fn total_size(&self) -> u64 {
        match self {
            Node::File { size, .. } => *size,
            Node::Symlink { .. } => 0,
            Node::Dir { entries, .. } => entries.values().map(Node::total_size).sum(),
        }
    }

    /// Number of files (not directories or symlinks) in this tree.
    pub fn file_count(&self) -> u64 {
        match self {
            Node::File { .. } => 1,
            Node::Symlink { .. } => 0,
            Node::Dir { entries, .. } => entries.values().map(Node::file_count).sum(),
        }
    }
}

/// Validate an entry name: arbitrary bytes, except `/` and NUL; not empty, `.` or `..`.
pub fn check_name(name: &[u8]) -> Result<(), Report<TreeError>> {
    if name.is_empty() || name == b"." || name == b".." || name.iter().any(|&b| b == b'/' || b == 0)
    {
        return Err(Report::new(TreeError::BadName(name.to_vec())));
    }
    Ok(())
}

/// Hash a file, directory or symlink on disk. Symlinks are never followed.
pub fn hash_path(path: &Path) -> Result<Node, Report<TreeError>> {
    let meta = fs::symlink_metadata(path).pass()?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = fs::read_link(path).pass()?;
        Ok(Node::symlink(target.as_os_str().as_bytes()))
    } else if ft.is_file() {
        let exec = meta.permissions().mode() & 0o100 != 0;
        let mut f = fs::File::open(path).pass()?;
        let mut h = blake3::Hasher::new();
        let mut size = 0u64;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf).pass()?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            size += n as u64;
        }
        Ok(Node::file_from_parts(
            exec,
            size,
            Digest(*h.finalize().as_bytes()),
        ))
    } else if ft.is_dir() {
        let mut entries = BTreeMap::new();
        for e in fs::read_dir(path).pass()? {
            let e = e.pass()?;
            let name = e.file_name().as_bytes().to_vec();
            check_name(&name)?;
            entries.insert(name, hash_path(&e.path())?);
        }
        Ok(Node::dir_from_map(entries))
    } else {
        Err(Report::new(TreeError::Unsupported(path.to_owned())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::AsContext;
    use fs_err::os::unix::fs::symlink;
    use std::fs::Permissions;

    /// The node hashes recomputed by hand from the spec, independently of `Node`.
    #[test]
    fn spec_preimages() {
        let content = b"hello\n";
        let mut pre = FILE_TAG.to_vec();
        pre.push(1);
        pre.extend_from_slice(&(content.len() as u64).to_le_bytes());
        pre.extend_from_slice(blake3::hash(content).as_bytes());
        let file = Node::file(true, content);
        assert_eq!(file.hash(), Digest::of(&pre));

        let link = Node::symlink(b"../x");
        assert_eq!(link.hash(), Digest::of(b"xin-link\0../x"));

        let empty_file = Node::file(false, b"");
        let dir = Node::dir([
            (b"b".to_vec(), empty_file.clone()),
            (b"a".to_vec(), link.clone()),
        ])
        .unwrap();
        let mut pre = DIR_TAG.to_vec();
        pre.extend_from_slice(b"a\0");
        pre.extend_from_slice(&link.hash().0);
        pre.extend_from_slice(b"b\0");
        pre.extend_from_slice(&empty_file.hash().0);
        assert_eq!(dir.hash(), Digest::of(&pre));
    }

    #[test]
    fn what_is_and_is_not_hashed() {
        let a = Node::file(false, b"x");
        assert_ne!(
            a.hash(),
            Node::file(true, b"x").hash(),
            "exec bit is hashed"
        );
        assert_ne!(
            a.hash(),
            Digest::of(b"x"),
            "a single-file object's OH differs from its blob hash"
        );
        // A file and a symlink with the same bytes differ (domain separation).
        assert_ne!(Node::file(false, b"t").hash(), Node::symlink(b"t").hash());
        // An empty dir is a valid, distinct object.
        assert_ne!(
            Node::dir::<Vec<u8>>([]).unwrap().hash(),
            Node::file(false, b"").hash()
        );
    }

    #[test]
    fn names() {
        for bad in [&b""[..], b".", b"..", b"a/b", b"a\0b"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        for ok in [&b"..."[..], b".hidden", b"\xff\xfe", b"A", b"a b"] {
            assert!(check_name(ok).is_ok(), "{ok:?}");
        }
        // Case is not folded: "A" and "a" are distinct names (Q-6).
        let d = Node::dir([("A", Node::file(false, b"")), ("a", Node::file(false, b""))]);
        assert!(d.is_ok());
        assert!(Node::dir([("a", Node::file(false, b"")), ("a", Node::file(false, b""))]).is_err());
    }

    #[test]
    fn bytewise_order_not_utf16() {
        // U+FB33 (ef ac b3) sorts before U+1F600 (f0 9f 98 80) bytewise, the reverse of
        // the JCS key order. Directory hashing uses bytewise order.
        let a = "\u{fb33}".as_bytes().to_vec();
        let b = "\u{1f600}".as_bytes().to_vec();
        let f = Node::file(false, b"");
        let d = Node::dir([(b.clone(), f.clone()), (a.clone(), f.clone())]).unwrap();
        let Node::Dir { entries, .. } = &d else {
            unreachable!()
        };
        assert_eq!(entries.keys().cloned().collect::<Vec<_>>(), vec![a, b]);
    }

    #[test]
    fn disk_matches_memory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("obj");
        fs::create_dir_all(root.join("sub/empty")).unwrap();
        fs::write(root.join("counts.tsv"), b"gene\tn\nA\t1\n").unwrap();
        fs::write(root.join("sub/run.sh"), b"#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(root.join("sub/run.sh"), Permissions::from_mode(0o755)).unwrap();
        // Only the owner-exec bit counts.
        fs::write(root.join("sub/group_x"), b"").unwrap();
        fs::set_permissions(root.join("sub/group_x"), Permissions::from_mode(0o654)).unwrap();
        symlink("../counts.tsv", root.join("sub/link")).unwrap();
        fs::write(
            root.join(std::ffi::OsStr::from_bytes(b"raw\xffname")),
            b"bytes",
        )
        .unwrap();

        let expected = Node::dir([
            (
                b"counts.tsv".to_vec(),
                Node::file(false, b"gene\tn\nA\t1\n"),
            ),
            (b"raw\xffname".to_vec(), Node::file(false, b"bytes")),
            (
                b"sub".to_vec(),
                Node::dir([
                    ("empty", Node::dir::<Vec<u8>>([]).unwrap()),
                    ("group_x", Node::file(false, b"")),
                    ("link", Node::symlink(b"../counts.tsv")),
                    ("run.sh", Node::file(true, b"#!/bin/sh\necho hi\n")),
                ])
                .unwrap(),
            ),
        ])
        .unwrap();

        let got = hash_path(&root).unwrap();
        assert_eq!(got, expected);
        assert_eq!(got.file_count(), 4);
        assert_eq!(got.total_size(), 11 + 5 + 18);

        // mtime does not matter.
        let f = fs::File::options()
            .write(true)
            .open(root.join("counts.tsv"))
            .unwrap();
        f.set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(hash_path(&root).unwrap().hash(), expected.hash());
    }

    #[test]
    fn special_files_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("s");
        let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        assert!(matches!(
            hash_path(&sock).as_context(),
            Err(TreeError::Unsupported(_))
        ));
    }
}
