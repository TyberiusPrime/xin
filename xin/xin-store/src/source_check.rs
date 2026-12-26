//! Checking a source (D-144): is the data at an ingest's or a reference's path still what a
//! build read? It is hashed again from every file, the stat cache unused, and the answer is an
//! execution record, as a fetch downloaded again is: `ok`, or `mismatch` with what was expected
//! and what was there. The records are keyed by an identity made from the kind and the content
//! (as a netbuild's is, D-83): a source has no recipe of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use fs_err as fs;

use crate::canon::Value;
use crate::hash::{Ih, Oh};
use crate::ingest::{scan, under_name};
use crate::report::Pass;
use crate::store::{Result, Store, hostname, manifest_value};

/// The kind of source: data copied into the store, or used where it is (D-62).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Ingest,
    Reference,
}

impl SourceKind {
    pub fn word(self) -> &'static str {
        match self {
            SourceKind::Ingest => "ingest",
            SourceKind::Reference => "reference",
        }
    }
}

/// The identity a source with content `oh` is checked under; its hash is the IH its records
/// are kept by.
pub fn source_identity(kind: SourceKind, oh: &Oh) -> Value {
    Value::object([
        ("v", Value::Int(1)),
        ("kind", Value::str(kind.word())),
        ("outputs", Value::object([("out", Value::id(*oh))])),
    ])
}

/// The IH of [`source_identity`].
pub fn source_ih(kind: SourceKind, oh: &Oh) -> Ih {
    source_identity(kind, oh).encode_with_id::<Ih>().1
}

/// What a check of a source found.
#[derive(Clone, Debug)]
pub struct SourceChecked {
    pub ih: Ih,
    /// What the source holds now.
    pub got: Oh,
    /// The execution record (store-relative).
    pub record: String,
}

impl Store {
    /// Check the source at `src` (a file stored under `name`, D-181) against `expected` (D-144): hash it again from every file,
    /// and record the answer. Unless this store describes the content found already, its
    /// manifest is written, without the object, so that `xin check diff` can say which files
    /// differ. Nothing is ingested: the caller does that when the content is the expected one.
    pub fn check_source(
        &self,
        kind: SourceKind,
        src: &Path,
        name: Option<&str>,
        expected: &Oh,
        job_id: &str,
        session: &str,
    ) -> Result<SourceChecked> {
        let start = jiff::Timestamp::now();
        let t0 = std::time::Instant::now();
        let src = fs::canonicalize(src).pass()?;
        let node = under_name(scan(&src, &BTreeMap::new())?.node, name)?;
        let got = node.oh();
        if !self.manifest_path(&got).exists() {
            self.write_manifest(
                &got,
                &manifest_value(&node, &BTreeSet::new(), &BTreeSet::new()),
            )?;
        }
        let ih = self.put_recipe(&source_identity(kind, expected))?;
        let (status, detail, outputs) = if got == *expected {
            ("ok", Value::Null, Value::object([("out", Value::id(got))]))
        } else {
            (
                "mismatch",
                Value::object([("expected", Value::id(*expected)), ("got", Value::id(got))]),
                Value::Null,
            )
        };
        let rec = Value::object([
            ("v", Value::Int(1)),
            ("ih", Value::id(ih)),
            ("kind", Value::str(kind.word())),
            ("job_id", Value::str(job_id)),
            ("check", Value::str(session)),
            ("source", Value::bytes(src.as_os_str().as_encoded_bytes())),
            ("host", Value::str(hostname())),
            ("start_ms", Value::Int(start.as_millisecond())),
            (
                "wall_ms",
                Value::Int(i64::try_from(t0.elapsed().as_millis()).unwrap_or(i64::MAX)),
            ),
            ("status", Value::str(status)),
            ("detail", detail),
            ("xin", Value::str(env!("CARGO_PKG_VERSION"))),
            ("outputs", outputs),
        ]);
        let record = self.put_exec_record(&ih, &rec)?;
        Ok(SourceChecked { ih, got, record })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::Digest;

    /// Records of checks are found by the hash of this: it stays as it is.
    #[test]
    fn a_source_has_a_fixed_identity() {
        let oh = Oh::new(Digest::of(b""));
        for (kind, word) in [
            (SourceKind::Ingest, "ingest"),
            (SourceKind::Reference, "reference"),
        ] {
            assert_eq!(
                String::from_utf8(source_identity(kind, &oh).encode()).unwrap(),
                format!(r#"{{"kind":"{word}","outputs":{{"out":"{oh}"}},"v":1}}"#)
            );
        }
    }
}
