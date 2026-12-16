//! Validation of one node as the program declares it, so that a mistake is raised at the
//! Python call that made it (D-59). The graph as a whole is parsed by `xin_graph::parse` when
//! it is built; this checks what can be checked for one node alone (no dangling references).

use xin_store::Value;

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key).filter(|x| !matches!(x, Value::Null)),
        _ => None,
    }
}

fn str_of(v: Option<&Value>) -> Option<&str> {
    match v {
        Some(Value::Str(s)) => Some(s),
        _ => None,
    }
}

fn seg_ok(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

fn job_id_ok(s: &str) -> bool {
    s.split('/').all(seg_ok)
}

fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn label_ok(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn check_ref(what: &str, v: &Value) -> Result<(), String> {
    match v {
        Value::Str(s) if s.starts_with("oh_") || s.starts_with("/nix/store/") => Ok(()),
        Value::Str(s) => {
            let (job, out) = s.split_once(':').unwrap_or((s, "out"));
            if !job_id_ok(job) {
                return Err(format!("{what}: {job:?} is not a job id"));
            }
            if !name_ok(out) {
                return Err(format!("{what}: {out:?} is not an output name"));
            }
            Ok(())
        }
        v => Err(format!(
            "{what}: expected a reference, got {}",
            String::from_utf8_lossy(&v.encode())
        )),
    }
}

fn fields(what: &str, v: &Value, allowed: &[&str]) -> Result<(), String> {
    let Value::Object(o) = v else {
        return Err(format!("{what} must be an object"));
    };
    for k in o.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!(
                "{what}: unknown field {k:?} (known: {})",
                allowed.join(", ")
            ));
        }
    }
    Ok(())
}

/// Check node `id` (`{"kind", "drv", "meta"}`).
pub fn node(id: &str, n: &Value) -> Result<(), String> {
    if !job_id_ok(id) {
        return Err(format!(
            "{id:?} is not a job id: `/`-separated segments of [A-Za-z0-9._+-]"
        ));
    }
    let kind = str_of(get(n, "kind")).unwrap_or("");
    let empty = Value::object::<&str>([]);
    let drv = get(n, "drv").unwrap_or(&empty);
    let (d, m): (&[&str], &[&str]) = match kind {
        "build" => (
            &[
                "script", "argv", "base", "inputs", "path", "outputs", "env", "salt", "list_env",
            ],
            &["resources", "store", "group", "trace", "fork", "ephemeral"],
        ),
        "netbuild" => (
            &[
                "script", "argv", "base", "inputs", "path", "oh", "env", "salt", "list_env",
            ],
            &["resources", "store", "group", "trace"],
        ),
        "ingest" | "reference" => (&["path"], &[]),
        "literal" => (&["files", "executable"], &[]),
        "nix" => (&["flake", "attr", "expr", "inputs"], &[]),
        "fetch" => (
            &[
                "url",
                "git",
                "sha256",
                "unpack",
                "strip",
                "rev",
                "submodules",
            ],
            &[],
        ),
        _ => return Err(format!("unknown kind {kind:?}")),
    };
    fields("drv", drv, d)?;
    let meta = get(n, "meta");
    if let Some(meta) = meta {
        fields("meta", meta, m)?;
    }
    match kind {
        "build" | "netbuild" => {
            if get(drv, "script").is_none() == get(drv, "argv").is_none() {
                return Err("a build needs exactly one of `script` and `argv`".into());
            }
            let inputs = get(drv, "inputs");
            if let Some(Value::Object(ins)) = inputs {
                for (k, v) in ins {
                    if !name_ok(k) {
                        return Err(format!("input name {k:?}: use [A-Za-z0-9_]"));
                    }
                    match v {
                        Value::Array(a) => a
                            .iter()
                            .try_for_each(|x| check_ref(&format!("input {k}"), x))?,
                        Value::Object(o) => o.iter().try_for_each(|(l, x)| {
                            if !label_ok(l) {
                                return Err(format!("input {k}: label {l:?}: use [A-Za-z0-9._-]"));
                            }
                            check_ref(&format!("input {k}[{l}]"), x)
                        })?,
                        x => check_ref(&format!("input {k}"), x)?,
                    }
                }
            }
            if let Some(Value::Array(outs)) = get(drv, "outputs") {
                for o in outs {
                    match o {
                        Value::Str(s) if name_ok(s) => {}
                        o => {
                            return Err(format!(
                                "output name {}: use [A-Za-z0-9_]",
                                String::from_utf8_lossy(&o.encode())
                            ));
                        }
                    }
                }
            }
            if let Some(Value::Array(path)) = get(drv, "path") {
                for p in path {
                    let p = str_of(Some(p)).unwrap_or("");
                    if inputs.and_then(|i| get(i, p)).is_none() {
                        return Err(format!("path: {p:?} is not one of the inputs"));
                    }
                }
            }
            if let Some(base) = get(drv, "base") {
                check_ref("base", base)?;
            }
            if let Some(meta) = meta {
                if let Some(g) = str_of(get(meta, "group"))
                    && !job_id_ok(g)
                {
                    return Err(format!("group {g:?} is not in job id syntax"));
                }
                if let Some(r) = get(meta, "resources") {
                    fields("resources", r, &["cpus", "memory", "pids", "walltime"])?;
                }
            }
        }
        "nix" if get(drv, "attr").is_some() && get(drv, "expr").is_some() => {
            return Err("nix: `attr` and `expr` exclude each other".into());
        }
        "nix"
            if get(drv, "flake").is_none()
                && (get(drv, "attr").is_some() || get(drv, "expr").is_none()) =>
        {
            return Err(
                "nix: without `flake`, `expr` (a function of the inputs) and no `attr`".into(),
            );
        }
        "nix" if get(drv, "attr").is_some() && get(drv, "inputs").is_some() => {
            return Err("nix: `inputs` go with an `expr` (which gets them), not an `attr`".into());
        }
        "nix" => {
            if let Some(Value::Object(ins)) = get(drv, "inputs") {
                for (k, v) in ins {
                    if k == "system" {
                        return Err("nix: no input can be named `system`: the expression gets the system under that name".into());
                    }
                    if !name_ok(k) {
                        return Err(format!(
                            "nix: input name {k:?}: letters, digits and _ only (e.g. {:?})",
                            k.replace(|c: char| !c.is_ascii_alphanumeric(), "_")
                        ));
                    }
                    match v {
                        Value::Str(_) => check_ref(&format!("input {k}"), v)?,
                        _ => return Err(format!("nix: input {k}: one node (not a list or dict)")),
                    }
                }
            }
        }
        "fetch" if get(drv, "url").is_none() == get(drv, "git").is_none() => {
            return Err("fetch: needs exactly one of `url` and `git`".into());
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(json: &str) -> Value {
        Value::decode_lenient(json.as_bytes()).unwrap()
    }

    #[test]
    fn checks() {
        assert!(
            node(
                "a/b",
                &n(r#"{"kind":"build","drv":{"base":"t","script":"x"}}"#)
            )
            .is_ok()
        );
        let errors = [
            node("a//b", &n(r#"{"kind":"build","drv":{"script":"x"}}"#)).unwrap_err(),
            node("a", &n(r#"{"kind":"build","drv":{"scirpt":"x"}}"#)).unwrap_err(),
            node(
                "a",
                &n(r#"{"kind":"build","drv":{"script":"x","inputs":{"i":{"a/b":"x"}}}}"#),
            )
            .unwrap_err(),
            node("f", &n(r#"{"kind":"fetch","drv":{}}"#)).unwrap_err(),
        ];
        insta::assert_snapshot!(errors.join("\n"), @r#"
        "a//b" is not a job id: `/`-separated segments of [A-Za-z0-9._+-]
        drv: unknown field "scirpt" (known: script, argv, base, inputs, path, outputs, env, salt, list_env)
        input i: label "a/b": use [A-Za-z0-9._-]
        fetch: needs exactly one of `url` and `git`
        "#);
        assert!(
            node(
                "t",
                &n(r#"{"kind":"nix","drv":{"flake":"f","attr":"a","expr":"e"}}"#)
            )
            .is_err()
        );
        assert!(
            node(
                "t",
                &n(r#"{"kind":"nix","drv":{"flake":"f","attr":"a","expr":null}}"#)
            )
            .is_ok()
        );
    }
}
