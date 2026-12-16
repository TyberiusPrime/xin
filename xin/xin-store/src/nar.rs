//! Nix's NAR hash of a tree on disk (D-52): the SHA-256 of its NAR serialisation, the
//! `narHash` Nix records for a store path and narinfo signatures cover. A copied import
//! (D-14) is checked against it, so a copy is tied to the Nix path it claims to be, not
//! only to whatever bytes the sender had.
//!
//! The NAR format: every string is its length (u64, little endian), the bytes, and zero
//! padding to a multiple of 8. A tree is `"nix-archive-1"` and a node; a node is `(`, `type`
//! and then for a file `regular` [`executable` ``] `contents` <bytes>, for a symlink
//! `symlink` `target` <target>, for a directory `directory` and per entry, in bytewise name
//! order, `entry` `(` `name` <name> `node` <node> `)`; and `)`.

use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use base64::Engine as _;
use fs_err as fs;
use sha2::{Digest as _, Sha256};

fn put(h: &mut Sha256, data: &[u8]) {
    h.update((data.len() as u64).to_le_bytes());
    h.update(data);
    let pad = (8 - data.len() % 8) % 8;
    h.update(&[0u8; 8][..pad]);
}

fn node(h: &mut Sha256, p: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(p)?;
    put(h, b"(");
    put(h, b"type");
    let ft = meta.file_type();
    if ft.is_symlink() {
        put(h, b"symlink");
        put(h, b"target");
        put(h, fs::read_link(p)?.as_os_str().as_bytes());
    } else if ft.is_file() {
        put(h, b"regular");
        if meta.permissions().mode() & 0o100 != 0 {
            put(h, b"executable");
            put(h, b"");
        }
        put(h, b"contents");
        let len = meta.len();
        h.update(len.to_le_bytes());
        let mut f = fs::File::open(p)?;
        let mut buf = vec![0u8; 1 << 20];
        let mut left = len;
        while left > 0 {
            let n = f.read(&mut buf[..usize::try_from(left.min(1 << 20)).expect("fits")])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("{}: changed while hashing", p.display()),
                ));
            }
            h.update(&buf[..n]);
            left -= n as u64;
        }
        let pad = ((8 - len % 8) % 8) as usize;
        h.update(&[0u8; 8][..pad]);
    } else if ft.is_dir() {
        put(h, b"directory");
        let mut names: Vec<_> = fs::read_dir(p)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<_>>()?;
        names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        for name in names {
            put(h, b"entry");
            put(h, b"(");
            put(h, b"name");
            put(h, name.as_bytes());
            put(h, b"node");
            node(h, &p.join(&name))?;
            put(h, b")");
        }
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: not a file, symlink or directory", p.display()),
        ));
    }
    put(h, b")");
    Ok(())
}

/// The NAR hash of the tree at `path`, in Nix's SRI form (`sha256-<base64>`).
pub fn nar_hash(path: &Path) -> io::Result<String> {
    let mut h = Sha256::new();
    put(&mut h, b"nix-archive-1");
    node(&mut h, path)?;
    let digest: [u8; 32] = h.finalize().into();
    Ok(format!(
        "sha256-{}",
        base64::engine::general_purpose::STANDARD.encode(digest)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against Nix itself, if it is installed.
    #[test]
    fn matches_nix() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("t");
        fs::create_dir_all(root.join("sub/deeper")).unwrap();
        fs::write(root.join("a"), "hello").unwrap();
        fs::write(root.join("empty"), "").unwrap();
        fs::write(root.join("sub/eight888"), "12345678").unwrap();
        fs::write(root.join("run"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o755)).unwrap();
        fs_err::os::unix::fs::symlink("../a", root.join("sub/link")).unwrap();
        let ours = nar_hash(&root).unwrap();
        assert!(
            ours.starts_with("sha256-") && ours.len() == 7 + 44,
            "{ours}"
        );
        let Ok(out) = std::process::Command::new("nix")
            .args([
                "--extra-experimental-features",
                "nix-command",
                "hash",
                "path",
                "--type",
                "sha256",
                "--sri",
            ])
            .arg(&root)
            .output()
        else {
            eprintln!("nix not installed: only the shape is checked");
            return;
        };
        assert!(
            out.status.success(),
            "nix hash path: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(ours, String::from_utf8(out.stdout).unwrap().trim());
    }
}
