//! Just enough ELF (64-bit, little-endian) to find what the program's sandbox needs (D-76):
//! the ELF interpreter, and the dynamic dependencies (`DT_NEEDED`), resolved through each
//! object's `RUNPATH` (or `RPATH`), as the dynamic loader does.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use fs_err as fs;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_STRTAB: u64 = 5;
const DT_RPATH: u64 = 15;
const DT_RUNPATH: u64 = 29;

/// What one object asks of the dynamic loader.
#[derive(Debug, Default)]
struct Object {
    interp: Option<PathBuf>,
    needed: Vec<String>,
    /// `RUNPATH` (else `RPATH`) directories, `$ORIGIN` expanded.
    search: Vec<PathBuf>,
}

fn bad(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {why}", path.display()),
    )
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().expect("2 bytes"))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

fn read_at(f: &fs::File, path: &Path, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut b = vec![0u8; len];
    f.file()
        .read_exact_at(&mut b, offset)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    Ok(b)
}

/// A NUL-terminated string at `offset`.
fn string_at(f: &fs::File, path: &Path, offset: u64) -> io::Result<String> {
    let mut b = vec![0u8; 4096];
    let n = f
        .file()
        .read_at(&mut b, offset)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    let end = b[..n]
        .iter()
        .position(|&c| c == 0)
        .ok_or_else(|| bad(path, "unterminated string"))?;
    String::from_utf8(b[..end].to_vec()).map_err(|_| bad(path, "a string isn't UTF-8"))
}

fn read_object(path: &Path) -> io::Result<Object> {
    let f = fs::File::open(path)?;
    let h = read_at(&f, path, 0, 64)?;
    if &h[..4] != b"\x7fELF" || h[4] != 2 || h[5] != 1 {
        return Err(bad(path, "not a 64-bit little-endian ELF file"));
    }
    let (phoff, phentsize, phnum) = (
        u64_at(&h, 0x20),
        u16_at(&h, 0x36) as usize,
        u16_at(&h, 0x38) as usize,
    );
    let ph = read_at(&f, path, phoff, phentsize * phnum)?;
    let mut loads = Vec::new();
    let mut dynamic = None;
    let mut obj = Object::default();
    for i in 0..phnum {
        let p = &ph[i * phentsize..(i + 1) * phentsize];
        let (offset, vaddr, filesz) = (u64_at(p, 8), u64_at(p, 16), u64_at(p, 32));
        match u32_at(p, 0) {
            PT_LOAD => loads.push((vaddr, offset, filesz)),
            PT_DYNAMIC => dynamic = Some((offset, filesz)),
            PT_INTERP => obj.interp = Some(PathBuf::from(string_at(&f, path, offset)?)),
            _ => {}
        }
    }
    let Some((offset, size)) = dynamic else {
        return Ok(obj);
    };
    let d = read_at(&f, path, offset, size as usize)?;
    let (mut strtab, mut needed, mut runpath, mut rpath) = (None, Vec::new(), None, None);
    for e in d.as_chunks::<16>().0 {
        let (tag, val) = (u64_at(e, 0), u64_at(e, 8));
        match tag {
            DT_NULL => break,
            DT_NEEDED => needed.push(val),
            DT_STRTAB => strtab = Some(val),
            DT_RUNPATH => runpath = Some(val),
            DT_RPATH => rpath = Some(val),
            _ => {}
        }
    }
    let Some(strtab) = strtab else { return Ok(obj) };
    // DT_STRTAB is an address: the file offset is where a loaded segment puts it.
    let strtab = loads
        .iter()
        .find(|(vaddr, _, filesz)| (*vaddr..vaddr + filesz).contains(&strtab))
        .map(|(vaddr, offset, _)| strtab - vaddr + offset)
        .ok_or_else(|| bad(path, "the string table is in no loaded segment"))?;
    for n in needed {
        obj.needed.push(string_at(&f, path, strtab + n)?);
    }
    let origin = path
        .parent()
        .unwrap_or(Path::new("/"))
        .to_string_lossy()
        .into_owned();
    if let Some(r) = runpath.or(rpath) {
        for dir in string_at(&f, path, strtab + r)?
            .split(':')
            .filter(|d| !d.is_empty())
        {
            obj.search.push(PathBuf::from(
                dir.replace("$ORIGIN", &origin)
                    .replace("${ORIGIN}", &origin),
            ));
        }
    }
    Ok(obj)
}

/// Every file the dynamic loader opens to run `roots` (executables or libraries): the roots,
/// their interpreters and their dependencies, transitively, each also where its symlinks lead. A dependency an object can't find
/// in its own search path is taken from one already found by its name (the loader reuses a
/// loaded library); one found nowhere is an error.
pub fn closure(roots: &[PathBuf]) -> io::Result<BTreeSet<PathBuf>> {
    let mut by_name: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut missing: Vec<(PathBuf, String)> = Vec::new();
    let mut leads_to = Vec::new();
    let mut files = xin_store::walk::reach(roots.iter().cloned(), |path| {
        // A library is often a symlink into another store path: both are needed.
        if let Ok(real) = fs::canonicalize(path)
            && real != *path
        {
            leads_to.push(real);
        }
        let obj = read_object(path)?;
        let mut next: Vec<PathBuf> = obj.interp.into_iter().collect();
        for name in obj.needed {
            match obj
                .search
                .iter()
                .map(|d| d.join(&name))
                .find(|p| p.exists())
            {
                Some(p) => {
                    by_name.entry(name).or_insert_with(|| p.clone());
                    next.push(p);
                }
                None => missing.push((path.clone(), name)),
            }
        }
        Ok::<_, io::Error>(next)
    })?;
    files.extend(leads_to);
    for (of, name) in missing {
        if !by_name.contains_key(&name) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{}: needs {name}, which it doesn't find", of.display()),
            ));
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test binary itself: dynamically linked, with an interpreter and libc (and
    /// libgcc_s, which Nix's gcc-lib has as a symlink into another store path).
    #[test]
    fn own_closure() {
        let exe = std::env::current_exe().unwrap();
        let files = closure(std::slice::from_ref(&exe)).unwrap();
        assert!(files.contains(&exe));
        assert!(
            files.iter().any(|f| f
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("libc.so"))),
            "{files:?}"
        );
        assert!(
            files
                .iter()
                .any(|f| f.to_string_lossy().contains("ld-linux")),
            "{files:?}"
        );
        for f in &files {
            assert!(
                fs::canonicalize(f)
                    .ok()
                    .as_ref()
                    .is_some_and(|r| files.contains(r)),
                "{f:?} leads outside: {files:?}"
            );
        }
    }

    #[test]
    fn not_elf() {
        let e = read_object(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("Cargo.toml")
                .as_path(),
        )
        .unwrap_err();
        assert!(
            e.to_string()
                .contains("not a 64-bit little-endian ELF file"),
            "{e}"
        );
    }

    /// Only 64-bit little-endian files are read further.
    #[test]
    fn other_elf_files_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x");
        for (at, byte) in [(0, 0), (4, 1), (5, 2)] {
            let mut h = [0u8; 64];
            h[..6].copy_from_slice(b"\x7fELF\x02\x01");
            fs::write(&p, h).unwrap();
            assert!(read_object(&p).unwrap().interp.is_none());
            h[at] = byte;
            fs::write(&p, h).unwrap();
            let e = read_object(&p).err().unwrap().to_string();
            assert!(e.contains("not a 64-bit little-endian ELF file"), "{e}");
        }
    }

    /// A dynamic section read whole: up to its end, `RUNPATH` before `RPATH`, strings through
    /// the segment that loads them.
    #[test]
    fn reads_the_dynamic_section() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x");
        let strings = b"\0/lib/ld.so\0liba.so\0$ORIGIN/../lib::${ORIGIN}\0/old\0";
        let at = |s: &str| {
            strings
                .windows(s.len())
                .position(|w| w == s.as_bytes())
                .unwrap() as u64
        };
        let (needed, new, old) = (at("liba.so"), at("$ORIGIN/"), at("/old"));
        // The strings are at 0x400 in the file, 0x5400 in memory; the dynamic section at 0x300.
        let (offset, vaddr) = (0x400u64, 0x5400u64);
        let read = |tags: &[(u64, u64)]| {
            let mut b = vec![0u8; 0x400];
            b.extend_from_slice(strings);
            b[..6].copy_from_slice(b"\x7fELF\x02\x01");
            b[0x20..0x28].copy_from_slice(&64u64.to_le_bytes());
            b[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
            b[0x38..0x3a].copy_from_slice(&4u16.to_le_bytes());
            let size = strings.len() as u64;
            for (i, (kind, off, addr, len)) in [
                (PT_LOAD, 0, 0x1000, 0x400),
                (PT_LOAD, offset, vaddr, size),
                (PT_INTERP, offset + 1, vaddr + 1, 11),
                (PT_DYNAMIC, 0x300, 0x1300, 16 * tags.len() as u64),
            ]
            .into_iter()
            .enumerate()
            {
                let h = &mut b[64 + i * 56..64 + (i + 1) * 56];
                h[..4].copy_from_slice(&kind.to_le_bytes());
                h[8..16].copy_from_slice(&off.to_le_bytes());
                h[16..24].copy_from_slice(&addr.to_le_bytes());
                h[32..40].copy_from_slice(&len.to_le_bytes());
            }
            for (i, (tag, val)) in tags.iter().enumerate() {
                b[0x300 + i * 16..][..8].copy_from_slice(&tag.to_le_bytes());
                b[0x308 + i * 16..][..8].copy_from_slice(&val.to_le_bytes());
            }
            fs::write(&p, b).unwrap();
            read_object(&p)
        };
        let o = read(&[
            (DT_NEEDED, needed),
            (DT_RPATH, old),
            (DT_RUNPATH, new),
            (DT_STRTAB, vaddr),
            (DT_NULL, 0),
            (DT_NEEDED, old),
        ])
        .unwrap();
        assert_eq!(o.interp, Some("/lib/ld.so".into()));
        assert_eq!(o.needed, ["liba.so"]);
        let origin = d.path().display().to_string();
        assert_eq!(
            o.search,
            [
                PathBuf::from(format!("{origin}/../lib")),
                PathBuf::from(&origin)
            ]
        );
        let o = read(&[(DT_STRTAB, vaddr), (DT_RPATH, old)]).unwrap();
        assert_eq!((o.needed.len(), o.search), (0, vec!["/old".into()]));
        assert!(read(&[(DT_NEEDED, needed)]).unwrap().needed.is_empty());
        for outside in [vaddr - 1, vaddr + strings.len() as u64] {
            let e = read(&[(DT_STRTAB, outside)]).unwrap_err().to_string();
            assert!(
                e.ends_with("the string table is in no loaded segment"),
                "{e}"
            );
        }
    }
}
