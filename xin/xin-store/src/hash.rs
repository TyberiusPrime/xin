//! Typed hash ids (design doc D-25).
//!
//! A [`Digest`] is 32 raw BLAKE3 bytes. An [`Id`] is a digest together with its
//! [`HashKind`]. Rendered as a *value* it is `<prefix>_<64 lowercase hex>`; in store
//! paths only the bare hex is used.

use std::fmt;
use std::str::FromStr;

/// Number of hex characters used for shard directories (`o/<sh>/<hex>`).
pub const SHARD_CHARS: usize = 2;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum IdError {
    #[error("hash must be 64 lowercase hex characters, got {0:?}")]
    BadHex(String),
    #[error("missing or unknown hash prefix in {0:?}")]
    BadPrefix(String),
    #[error("expected a {expected} id, got {got:?}")]
    WrongKind { expected: HashKind, got: String },
}

/// What a hash identifies. The prefix is part of hashed records, so these strings
/// are frozen together with the store format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HashKind {
    /// Object (output) hash: Merkle root of an object (D-7).
    Oh,
    /// Input hash: BLAKE3 of the canonical resolved-recipe bytes (D-24).
    Ih,
    /// Plain BLAKE3 of raw file content.
    Blob,
    /// Snapshot record.
    Snap,
    /// Stored (compressed) log bytes.
    Log,
    /// TOFU lock key (D-23).
    Lock,
}

impl HashKind {
    pub const ALL: [HashKind; 6] = [
        HashKind::Oh,
        HashKind::Ih,
        HashKind::Blob,
        HashKind::Snap,
        HashKind::Log,
        HashKind::Lock,
    ];

    pub const fn prefix(self) -> &'static str {
        match self {
            HashKind::Oh => "oh",
            HashKind::Ih => "ih",
            HashKind::Blob => "blob",
            HashKind::Snap => "snap",
            HashKind::Log => "log",
            HashKind::Lock => "lock",
        }
    }

    fn from_prefix(p: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.prefix() == p)
    }
}

impl fmt::Display for HashKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.prefix())
    }
}

/// 32 raw bytes of a BLAKE3-256 hash, untyped.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest(pub [u8; 32]);

impl Digest {
    /// Plain BLAKE3 of `data`.
    pub fn of(data: &[u8]) -> Self {
        Digest(*blake3::hash(data).as_bytes())
    }

    /// 64 lowercase hex characters: the form used in store paths.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut s = String::with_capacity(64);
        for b in self.0 {
            s.push(HEX[(b >> 4) as usize] as char);
            s.push(HEX[(b & 0xf) as usize] as char);
        }
        s
    }

    /// Strict parse: exactly 64 characters of `[0-9a-f]`. Uppercase is rejected,
    /// so that each digest has exactly one spelling.
    pub fn from_hex(s: &str) -> Result<Self, IdError> {
        let b = s.as_bytes();
        if b.len() != 64 {
            return Err(IdError::BadHex(s.to_owned()));
        }
        let nib = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        };
        let mut out = [0u8; 32];
        for (i, [hi, lo]) in b.as_chunks::<2>().0.iter().enumerate() {
            match (nib(*hi), nib(*lo)) {
                (Some(h), Some(l)) => out[i] = (h << 4) | l,
                _ => return Err(IdError::BadHex(s.to_owned())),
            }
        }
        Ok(Digest(out))
    }

    /// The shard directory name (the first [`SHARD_CHARS`] hex characters).
    pub fn shard(&self) -> String {
        self.to_hex()[..SHARD_CHARS].to_owned()
    }

    /// `<shard>/<hex>`, relative to a store's per-kind directory.
    pub fn sharded_path(&self) -> String {
        let hex = self.to_hex();
        format!("{}/{}", &hex[..SHARD_CHARS], hex)
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({})", self.to_hex())
    }
}

/// A typed hash id, e.g. `oh_3fa9…`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id {
    pub kind: HashKind,
    pub digest: Digest,
}

impl Id {
    pub const fn new(kind: HashKind, digest: Digest) -> Self {
        Id { kind, digest }
    }

    /// Parse and require a specific kind. Readers use this so that, for example, an
    /// `ih_` value is never accepted where an `oh_` is expected.
    pub fn parse_as(kind: HashKind, s: &str) -> Result<Self, IdError> {
        let id: Id = s.parse()?;
        if id.kind != kind {
            return Err(IdError::WrongKind {
                expected: kind,
                got: s.to_owned(),
            });
        }
        Ok(id)
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}_{}", self.kind.prefix(), self.digest.to_hex())
    }
}

impl fmt::Debug for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Id({self})")
    }
}

impl FromStr for Id {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (prefix, hex) = s
            .split_once('_')
            .ok_or_else(|| IdError::BadPrefix(s.to_owned()))?;
        let kind = HashKind::from_prefix(prefix).ok_or_else(|| IdError::BadPrefix(s.to_owned()))?;
        Ok(Id {
            kind,
            digest: Digest::from_hex(hex)?,
        })
    }
}

/// `serde_with` adapters for an [`Id`] of one kind (what [`Id::parse_as`] does for readers):
/// `#[serde_as(as = "Oh")]`, also inside containers (`BTreeMap<_, Oh>`, `Vec<Oh>`). They
/// write the id as its string, like a plain `Id`, and read only that kind.
macro_rules! id_of_kind {
    ($($(#[$doc:meta])* $name:ident),*) => {$(
        $(#[$doc])*
        pub struct $name;

        impl serde_with::SerializeAs<Id> for $name {
            fn serialize_as<S: serde::Serializer>(id: &Id, s: S) -> Result<S::Ok, S::Error> {
                serde::Serialize::serialize(id, s)
            }
        }

        impl<'de> serde_with::DeserializeAs<'de, Id> for $name {
            fn deserialize_as<D: serde::Deserializer<'de>>(d: D) -> Result<Id, D::Error> {
                let s = <String as serde::Deserialize>::deserialize(d)?;
                Id::parse_as(HashKind::$name, &s).map_err(serde::de::Error::custom)
            }
        }
    )*};
}

id_of_kind!(
    /// An `oh_` id.
    Oh,
    /// An `ih_` id.
    Ih,
    /// A `blob_` id.
    Blob,
    /// A `log_` id.
    Log
);

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";

    #[test]
    fn roundtrip_all_kinds() {
        let d = Digest::from_hex(HEX).unwrap();
        for k in HashKind::ALL {
            let s = Id::new(k, d).to_string();
            assert_eq!(s, format!("{}_{HEX}", k.prefix()));
            assert_eq!(s.parse::<Id>().unwrap(), Id::new(k, d));
        }
    }

    #[test]
    fn empty_input_is_blake3_of_nothing() {
        // Known BLAKE3 test vector for the empty input.
        assert_eq!(Digest::of(b"").to_hex(), HEX);
    }

    #[test]
    fn strictness() {
        assert!(Digest::from_hex(&HEX.to_uppercase()).is_err());
        assert!(Digest::from_hex(&HEX[..63]).is_err());
        assert!(HEX.parse::<Id>().is_err()); // no prefix
        assert!(format!("oh:{HEX}").parse::<Id>().is_err()); // wrong separator
        assert!(format!("xx_{HEX}").parse::<Id>().is_err()); // unknown prefix
        assert!(matches!(
            Id::parse_as(HashKind::Oh, &format!("ih_{HEX}")),
            Err(IdError::WrongKind { .. })
        ));
    }

    #[test]
    fn sharding() {
        let d = Digest::from_hex(HEX).unwrap();
        assert_eq!(d.shard(), "af");
        assert_eq!(d.sharded_path(), format!("af/{HEX}"));
    }
}
