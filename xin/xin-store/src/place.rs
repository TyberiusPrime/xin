//! Atomic file placement (D-119): a file is written in full under a temporary name, then
//! moved into place in one step, so a reader sees the old file or the whole new one, never a
//! part of one.
//!
//! - [`place_atomically_overwrite`]: `rename(2)`, which replaces what is there.
//! - [`place_atomically_first_wins`]: `link(2)`, which refuses to: the first file placed stays
//!   (write-once records, content-addressed files).
//!
//! The content is bytes, a file to copy or a symlink ([`Content`]); [`Opts`] sets its mode
//! and zstd compression. The temporary path must be on the destination's filesystem: a file
//! in the store's lease directory, or [`sibling_tmp`]. It is gone afterwards unless placed.

use std::fs::Permissions;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use fs_err as fs;
use fs_err::os::unix::fs::OpenOptionsExt;

/// What to place.
#[derive(Clone, Copy, Debug)]
pub enum Content<'a> {
    Bytes(&'a [u8]),
    /// The bytes of this file (which is left alone).
    File(&'a Path),
    /// A symlink to this target ([`Opts`] do not apply).
    Symlink(&'a Path),
}

/// Bytes: `&[u8]`, `&Vec<u8>`, `&str`, `&String`, `b"…"`.
impl<'a, T: AsRef<[u8]> + ?Sized> From<&'a T> for Content<'a> {
    fn from(b: &'a T) -> Self {
        Content::Bytes(b.as_ref())
    }
}

/// How the file is written. The default is like `fs::write`: mode `0o666` less the umask,
/// uncompressed. Either way the file is synced before it is placed.
#[derive(Clone, Copy, Debug, Default)]
pub struct Opts {
    mode: Option<u32>,
    zstd: Option<i32>,
}

impl Opts {
    /// Exactly this mode (the umask does not apply).
    pub fn mode(mode: u32) -> Self {
        Opts {
            mode: Some(mode),
            zstd: None,
        }
    }

    /// zstd-compressed at this level.
    pub fn zstd(self, level: i32) -> Self {
        Opts {
            zstd: Some(level),
            ..self
        }
    }
}

/// Place `content` at `dst` via `tmp`, replacing what is there.
pub fn place_atomically_overwrite<'a>(
    tmp: &Path,
    dst: &Path,
    content: impl Into<Content<'a>>,
    opts: Opts,
) -> io::Result<()> {
    let r = write_new(tmp, content.into(), opts).and_then(|()| fs::rename(tmp, dst));
    if r.is_err() {
        let _ = fs::remove_file(tmp);
    }
    r
}

/// Place `content` at `dst` via `tmp`, unless `dst` exists: then it is kept, and the result
/// is false.
pub fn place_atomically_first_wins<'a>(
    tmp: &Path,
    dst: &Path,
    content: impl Into<Content<'a>>,
    opts: Opts,
) -> io::Result<bool> {
    let r = write_new(tmp, content.into(), opts).and_then(|()| fs::hard_link(tmp, dst));
    let _ = fs::remove_file(tmp);
    match r {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// A hidden temporary path next to `dst`: `.<name>.tmp-<random>`. Directory listings that
/// skip dot files don't see it.
pub fn sibling_tmp(dst: &Path) -> PathBuf {
    let name = dst.file_name().unwrap_or_default().to_string_lossy();
    dst.with_file_name(format!(".{name}.tmp-{}", crate::store::random_hex(8)))
}

/// Write `content` to `path`, which must not exist, and sync it.
pub fn write_new<'a>(path: &Path, content: impl Into<Content<'a>>, opts: Opts) -> io::Result<()> {
    let content = content.into();
    if let Content::Symlink(target) = content {
        return fs_err::os::unix::fs::symlink(target, path);
    }
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if opts.mode.is_some() { 0o600 } else { 0o666 })
        .open(path)?;
    match opts.zstd {
        Some(level) => {
            let mut enc = zstd::Encoder::new(&mut f, level)?;
            copy_into(content, &mut enc)?;
            enc.finish()?;
        }
        None => copy_into(content, &mut f)?,
    }
    f.sync_all()?;
    drop(f);
    match opts.mode {
        Some(m) => fs::set_permissions(path, Permissions::from_mode(m)),
        None => Ok(()),
    }
}

fn copy_into(content: Content, w: &mut impl Write) -> io::Result<()> {
    match content {
        Content::Bytes(b) => w.write_all(b),
        Content::File(p) => io::copy(&mut fs::File::open(p)?, w).map(drop),
        Content::Symlink(_) => unreachable!("written by write_new"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overwrite_and_first_wins() {
        let d = tempfile::tempdir().unwrap();
        let dst = d.path().join("f");
        // What is there already is kept; anything else that goes wrong is an error.
        let nowhere = d.path().join("none/f");
        let e = place_atomically_first_wins(&sibling_tmp(&dst), &nowhere, "a", Opts::mode(0o640));
        assert_eq!(e.unwrap_err().kind(), io::ErrorKind::NotFound);
        place_atomically_overwrite(&sibling_tmp(&dst), &dst, "a", Opts::mode(0o640)).unwrap();
        place_atomically_overwrite(&sibling_tmp(&dst), &dst, "b", Opts::mode(0o640)).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"b");
        assert_eq!(
            fs::metadata(&dst).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(
            !place_atomically_first_wins(&sibling_tmp(&dst), &dst, "c", Opts::default()).unwrap()
        );
        assert_eq!(fs::read(&dst).unwrap(), b"b");
        let new = d.path().join("g");
        assert!(
            place_atomically_first_wins(&sibling_tmp(&new), &new, "c", Opts::default()).unwrap()
        );
        assert_eq!(fs::read(&new).unwrap(), b"c");
        // No temporary file is left behind.
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 2);
    }

    #[test]
    fn compressed_file_and_symlink() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        fs::write(&src, "hello".repeat(100)).unwrap();
        let dst = d.path().join("dst.zst");
        let opts = Opts::default().zstd(3);
        place_atomically_overwrite(&sibling_tmp(&dst), &dst, Content::File(&src), opts).unwrap();
        let back = zstd::decode_all(fs::File::open(&dst).unwrap()).unwrap();
        assert_eq!(back, "hello".repeat(100).as_bytes());
        let link = d.path().join("link");
        let content = Content::Symlink(Path::new("src"));
        place_atomically_overwrite(&sibling_tmp(&link), &link, content, Opts::default()).unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("src"));
    }
}
