//! Signed claims (H-1, D-48). A remote's claim "IH → outputs" can't be checked without a
//! rebuild, so a client uses it only if it is signed by a key the project trusts for that
//! store. Keys are ed25519, written as `<name>:<base64>` (like Nix's): the secret key file
//! holds the 32-byte seed, the public key the 32-byte point.
//!
//! The signed message is the canonical encoding (D-24) of
//! `{"xin-claim": 1, "ih": …, "outputs": {…}}`: it names no store, so a signature stays
//! valid wherever the claim is copied to.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use fs_err as fs;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use xin_store::{Id, Pass, Passed, Report};

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error(transparent)]
    Io(#[from] Passed<std::io::Error>),
    #[error("{what}: expected `<name>:<base64 of 32 bytes>`")]
    Format { what: String },
}

/// A key's name: letters, digits, `.`, `_` and `-`.
fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn parse_named(s: &str, what: &str) -> Result<(String, [u8; 32]), Report<KeyError>> {
    let bad = || KeyError::Format {
        what: what.to_owned(),
    };
    let (name, b64) = s.trim().split_once(':').ok_or_else(bad)?;
    let bytes = B64.decode(b64).map_err(|_| bad())?;
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| bad())?;
    if !valid_name(name) {
        return Err(Report::new(bad()));
    }
    Ok((name.to_owned(), bytes))
}

/// The key a store signs with.
pub struct SecretKey {
    pub name: String,
    key: SigningKey,
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretKey({})", self.name)
    }
}

impl SecretKey {
    /// A new random key.
    pub fn generate(name: &str) -> Result<SecretKey, Report<KeyError>> {
        if !valid_name(name) {
            return Err(Report::new(KeyError::Format {
                what: format!("key name {name:?}"),
            }));
        }
        let mut seed = [0u8; 32];
        fs::File::open("/dev/urandom")
            .pass()?
            .read_exact(&mut seed)
            .pass()?;
        Ok(SecretKey {
            name: name.to_owned(),
            key: SigningKey::from_bytes(&seed),
        })
    }

    pub fn load(path: &Path) -> Result<SecretKey, Report<KeyError>> {
        let (name, seed) = parse_named(
            &fs::read_to_string(path).pass()?,
            &path.display().to_string(),
        )?;
        Ok(SecretKey {
            name,
            key: SigningKey::from_bytes(&seed),
        })
    }

    /// Write it to a new file only the owner can read.
    pub fn save(&self, path: &Path) -> Result<(), Report<KeyError>> {
        use fs_err::os::unix::fs::OpenOptionsExt;
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .pass()?;
        writeln!(f, "{}:{}", self.name, B64.encode(self.key.to_bytes())).pass()?;
        Ok(())
    }

    pub fn public(&self) -> PublicKey {
        PublicKey {
            name: self.name.clone(),
            key: self.key.verifying_key(),
        }
    }

    pub fn sign_claim(&self, ih: &Id, outputs: &BTreeMap<String, Id>) -> Signature {
        Signature {
            key: self.name.clone(),
            sig: self.key.sign(&claim_message(ih, outputs)).to_bytes(),
        }
    }
}

/// A key a project trusts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey {
    pub name: String,
    key: VerifyingKey,
}

impl PublicKey {
    pub fn parse(s: &str) -> Result<PublicKey, Report<KeyError>> {
        let what = || KeyError::Format {
            what: format!("public key {s:?}"),
        };
        let (name, bytes) = parse_named(s, &format!("public key {s:?}"))?;
        Ok(PublicKey {
            name,
            key: VerifyingKey::from_bytes(&bytes).map_err(|_| what())?,
        })
    }

    pub fn verify_claim(&self, ih: &Id, outputs: &BTreeMap<String, Id>, sig: &Signature) -> bool {
        sig.key == self.name
            && self
                .key
                .verify_strict(
                    &claim_message(ih, outputs),
                    &ed25519_dalek::Signature::from_bytes(&sig.sig),
                )
                .is_ok()
    }
}

impl std::fmt::Display for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.name, B64.encode(self.key.to_bytes()))
    }
}

/// A signature over a claim, with the name of its key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub key: String,
    #[serde(with = "b64_sig")]
    pub sig: [u8; 64],
}

mod b64_sig {
    use super::*;

    pub fn serialize<S: Serializer>(sig: &[u8; 64], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&B64.encode(sig))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 64], D::Error> {
        let bytes = B64
            .decode(String::deserialize(d)?)
            .map_err(de::Error::custom)?;
        bytes
            .try_into()
            .map_err(|_| de::Error::custom("expected 64 bytes"))
    }
}

/// What is signed (see the module docs).
#[derive(Serialize)]
struct ClaimRecord<'a> {
    #[serde(rename = "xin-claim")]
    version: u8,
    ih: &'a Id,
    outputs: &'a BTreeMap<String, Id>,
}

pub fn claim_message(ih: &Id, outputs: &BTreeMap<String, Id>) -> Vec<u8> {
    xin_store::to_value(&ClaimRecord {
        version: 1,
        ih,
        outputs,
    })
    .expect("a claim record is canonical")
    .encode()
}

#[cfg(test)]
mod tests {
    use super::*;
    use xin_store::HashKind;

    fn id(kind: HashKind, b: u8) -> Id {
        Id::new(kind, xin_store::Digest([b; 32]))
    }

    #[test]
    fn sign_verify_and_round_trip() {
        let k = SecretKey::generate("lab-1").unwrap();
        let ih = id(HashKind::Ih, 1);
        let outs: BTreeMap<String, Id> = [("out".to_owned(), id(HashKind::Oh, 2))].into();
        let sig = k.sign_claim(&ih, &outs);
        let public = PublicKey::parse(&k.public().to_string()).unwrap();
        assert_eq!(public, k.public());
        assert!(public.verify_claim(&ih, &outs, &sig));
        assert!(public.verify_claim(
            &ih,
            &outs,
            &xin_store::from_value::<Signature>(&xin_store::to_value(&sig).unwrap()).unwrap()
        ));
        let other: BTreeMap<String, Id> = [("out".to_owned(), id(HashKind::Oh, 3))].into();
        assert!(!public.verify_claim(&ih, &other, &sig), "another claim");
        assert!(
            !SecretKey::generate("lab-1")
                .unwrap()
                .public()
                .verify_claim(&ih, &outs, &sig),
            "another key"
        );

        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("key");
        k.save(&p).unwrap();
        assert!(k.save(&p).is_err(), "never overwritten");
        assert_eq!(SecretKey::load(&p).unwrap().public(), k.public());
        assert!(PublicKey::parse("lab:abc").is_err());
        assert!(SecretKey::generate("a b").is_err());
    }
}
