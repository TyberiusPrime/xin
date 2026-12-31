//! Which Nix store paths are named by their content (D-194), and how: Nix takes such a path from
//! anyone, since it can compute the name itself; any other needs a signature it trusts. An
//! import record doesn't say it, but the copy does: the name computed from it is the path's own.
//!
//! Nix's scheme (its manual, "Store path specification"): the hash part is the SHA-256 of
//! `<type>:sha256:<inner hash>:/nix/store:<name>`, folded to 160 bits, in Nix's base32.

use std::io::{self, Read};
use std::path::Path;

use fs_err as fs;
use sha2::{Digest, Sha256, Sha512};
use xin_store::NixPath;

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Nix's base32: its own alphabet, the last digit first.
fn base32(b: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";
    (0..(b.len() * 8).div_ceil(5))
        .rev()
        .map(|n| {
            let (i, j) = (n * 5 / 8, n * 5 % 8);
            let high = b.get(i + 1).map_or(0, |b| u16::from(*b) << 8);
            let v = (u16::from(b[i]) | high) >> j;
            char::from(DIGITS[usize::from(v & 31)])
        })
        .collect()
}

/// The hash part of the path called `name` of this type and inner hash.
fn hash_part(kind: &str, inner: &[u8], name: &str) -> String {
    let h = Sha256::digest(format!("{kind}:sha256:{}:/nix/store:{name}", hex(inner)));
    let mut folded = [0u8; 20];
    for (i, b) in h.iter().enumerate() {
        folded[i % 20] ^= b;
    }
    base32(&folded)
}

/// How `p`, whose content is at `at`, is named by it, as a narinfo's `CA` field has it. `None`: it
/// isn't (a build's output), or in a way not known here.
pub(super) fn content_address(
    p: &NixPath,
    refs: &[NixPath],
    nar_sha256: &[u8],
    at: &Path,
) -> io::Result<Option<String>> {
    let is = |kind: &str, inner: &[u8]| {
        hash_part(kind, inner, p.name()).as_bytes() == p.hash_part().as_slice()
    };
    let mut refs: Vec<&str> = refs.iter().map(NixPath::as_str).collect();
    refs.sort_unstable();
    let with_refs = |kind: &str| [&[kind], &refs[..]].concat().join(":");
    // A source, or a fixed output hashed as a tree: the same.
    if is(&with_refs("source"), nar_sha256) {
        return Ok(Some(format!("fixed:r:sha256:{}", hex(nar_sha256))));
    }
    if !fs::symlink_metadata(at)?.is_file() {
        return Ok(None);
    }
    let (mut h256, mut h512) = (Sha256::new(), Sha512::new());
    let mut f = fs::File::open(at)?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h256.update(&buf[..n]);
        h512.update(&buf[..n]);
    }
    let (h256, h512) = (h256.finalize(), h512.finalize());
    // `builtins.toFile`, a derivation.
    if is(&with_refs("text"), &h256) {
        return Ok(Some(format!("text:sha256:{}", hex(&h256))));
    }
    // A download.
    for ca in [
        format!("fixed:sha256:{}", hex(&h256)),
        format!("fixed:sha512:{}", hex(&h512)),
    ] {
        let inner = Sha256::digest(format!("fixed:out:{}:", &ca["fixed:".len()..]));
        if is("output:out", &inner) {
            return Ok(Some(ca));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_as_nix_has_it() {
        // `nix hash convert --to nix32` of the SHA-256 of "".
        assert_eq!(
            base32(&Sha256::digest("")),
            "0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73"
        );
    }
}
