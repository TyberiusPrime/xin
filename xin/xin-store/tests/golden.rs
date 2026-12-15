//! Golden vectors: freeze the object hash (D-7), the canonical record encoding
//! (D-24) and typed ids (D-25).
//!
//! `tests/vectors/inputs.json` holds the inputs and `tests/vectors/expected.json` the
//! frozen results. `XIN_REGEN_VECTORS=1 cargo test --test golden` rewrites
//! expected.json; `tools/xin_ref.py` checks it with an independent implementation.
//! **A change to expected.json is a store format change.**

use std::path::PathBuf;

use serde_json::{Value as J, json};
use xin_store::{CanonError, HashKind, Node, Value};

fn vectors_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors")
}

fn unhex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn build(desc: &J) -> Node {
    if let Some(f) = desc.get("file") {
        let exec = f["exec"].as_bool().unwrap();
        let content = if let Some(h) = f.get("hex") {
            unhex(h.as_str().unwrap())
        } else {
            let len = f["pattern"].as_u64().unwrap() as usize;
            (0..len).map(|i| (i % 251) as u8).collect()
        };
        Node::file(exec, &content)
    } else if let Some(l) = desc.get("link") {
        Node::symlink(&unhex(l.as_str().unwrap()))
    } else if let Some(d) = desc.get("dir") {
        Node::dir(d.as_array().unwrap().iter().map(|e| {
            let name = unhex(e[0].as_str().unwrap());
            (name, build(&e[1]))
        }))
        .unwrap()
    } else {
        panic!("bad tree description {desc}")
    }
}

fn error_name(e: &CanonError) -> &'static str {
    match e {
        CanonError::Json(_) => "Json",
        CanonError::Float(_) => "Float",
        CanonError::IntRange(_) => "IntRange",
        CanonError::NotCanonical => "NotCanonical",
        CanonError::NotBytes => "NotBytes",
        CanonError::BadBase64 => "BadBase64",
        CanonError::NonCanonicalB64 => "NonCanonicalB64",
        CanonError::Field { .. } => "Field",
    }
}

fn compute(inputs: &J) -> J {
    let tree: Vec<J> = inputs["tree"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let node = build(&v["tree"]);
            let mut out = json!({"name": v["name"], "oh": node.oh().to_string()});
            if let Node::File { blob, .. } = &node {
                out["blob"] = J::String(xin_store::Id::new(HashKind::Blob, *blob).to_string());
            }
            out
        })
        .collect();

    let canon: Vec<J> = inputs["canon"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let parsed = Value::decode_lenient(v["input"].as_str().unwrap().as_bytes()).unwrap();
            let (bytes, id) = parsed.encode_with_id(HashKind::Ih);
            let text = String::from_utf8(bytes.clone()).unwrap();
            // The canonical form must itself pass the strict reader.
            assert_eq!(Value::decode_canonical(&bytes).unwrap(), parsed);
            json!({"name": v["name"], "canonical": text, "ih": id.to_string()})
        })
        .collect();

    let bytes: Vec<J> = inputs["bytes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let raw = unhex(v["hex"].as_str().unwrap());
            let val = Value::bytes(&raw);
            assert_eq!(val.as_bytes().unwrap(), raw, "round trip");
            json!({"name": v["name"], "encoded": String::from_utf8(val.encode()).unwrap()})
        })
        .collect();

    json!({"tree": tree, "canon": canon, "bytes": bytes})
}

#[test]
fn golden_vectors() {
    let dir = vectors_dir();
    let inputs: J =
        serde_json::from_str(&fs_err::read_to_string(dir.join("inputs.json")).unwrap()).unwrap();
    let got = compute(&inputs);
    let path = dir.join("expected.json");
    if std::env::var_os("XIN_REGEN_VECTORS").is_some() {
        fs_err::write(&path, serde_json::to_string_pretty(&got).unwrap() + "\n").unwrap();
        return;
    }
    let expected: J = serde_json::from_str(
        &fs_err::read_to_string(&path)
            .expect("expected.json missing; run with XIN_REGEN_VECTORS=1"),
    )
    .unwrap();
    for section in ["tree", "canon", "bytes"] {
        let (g, e) = (
            got[section].as_array().unwrap(),
            expected[section].as_array().unwrap(),
        );
        assert_eq!(g.len(), e.len(), "{section}: vector count");
        for (g, e) in g.iter().zip(e) {
            assert_eq!(g, e, "{section}: {}", e["name"]);
        }
    }
}

#[test]
fn rejections() {
    let inputs: J =
        serde_json::from_str(&fs_err::read_to_string(vectors_dir().join("inputs.json")).unwrap())
            .unwrap();
    for v in inputs["reject"].as_array().unwrap() {
        let err = Value::decode_canonical(v["input"].as_str().unwrap().as_bytes())
            .expect_err(v["name"].as_str().unwrap());
        let allowed: Vec<&str> = v["error"].as_str().unwrap().split('|').collect();
        assert!(
            allowed.contains(&error_name(&err)),
            "{}: got {err:?}",
            v["name"]
        );
    }
    for v in inputs["bytes_reject"].as_array().unwrap() {
        let val = Value::decode_lenient(v["value"].as_str().unwrap().as_bytes()).unwrap();
        let err = val.as_bytes().expect_err(v["name"].as_str().unwrap());
        assert_eq!(
            error_name(&err),
            v["error"].as_str().unwrap(),
            "{}",
            v["name"]
        );
    }
}
