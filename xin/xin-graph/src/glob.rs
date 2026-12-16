//! Job-id globs, as `xin.tree[...]` has them and gitignore matches paths: `*` any characters
//! within a segment, `?` one character, `**` as a whole segment zero or more segments
//! (`a/**/b` matches `a/b`; a trailing `/**` everything below, not the node itself).

/// A checked pattern.
#[derive(Clone, Debug)]
pub struct Glob {
    segs: Vec<String>,
}

/// Does `s` contain glob characters (so it is a pattern, not a job id)?
pub fn is_glob(s: &str) -> bool {
    s.contains(['*', '?'])
}

impl Glob {
    pub fn new(pattern: &str) -> Result<Glob, String> {
        let segs: Vec<String> = pattern.split('/').map(str::to_owned).collect();
        if segs.iter().any(|s| s.contains("**") && s != "**") {
            return Err(format!(
                "{pattern:?}: `**` only as a whole segment (`qc/**`, `**/report`, `a/**/b`)"
            ));
        }
        Ok(Glob { segs })
    }

    pub fn matches(&self, id: &str) -> bool {
        let parts: Vec<&str> = id.split('/').collect();
        // A trailing `**` needs at least one segment (everything below, as in gitignore),
        // unless it is the whole pattern.
        if self.segs.len() > 1 && self.segs.last().is_some_and(|s| s == "**") {
            let head = &self.segs[..self.segs.len() - 1];
            return (0..parts.len()).any(|k| segs_match(head, &parts[..k]));
        }
        segs_match(&self.segs, &parts)
    }
}

fn segs_match(pat: &[String], parts: &[&str]) -> bool {
    match pat.split_first() {
        None => parts.is_empty(),
        Some((p, rest)) if p == "**" => (0..=parts.len()).any(|k| segs_match(rest, &parts[k..])),
        Some((p, rest)) => parts.split_first().is_some_and(|(s, more)| {
            seg_match(p.as_bytes(), s.as_bytes()) && segs_match(rest, more)
        }),
    }
}

fn seg_match(p: &[u8], s: &[u8]) -> bool {
    match p.split_first() {
        None => s.is_empty(),
        Some((b'*', rest)) => (0..=s.len()).any(|k| seg_match(rest, &s[k..])),
        Some((b'?', rest)) => !s.is_empty() && seg_match(rest, &s[1..]),
        Some((c, rest)) => s.first() == Some(c) && seg_match(rest, &s[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_gitignore() {
        // The same cases as the Python generator's `_glob`.
        let cases = [
            ("a/**/b", "a/b", true),
            ("a/**/b", "a/x/b", true),
            ("a/**/b", "a/x/y/b", true),
            ("a/**/b", "ab", false),
            ("qc/**", "qc", false),
            ("qc/**", "qc/a", true),
            ("qc/**", "qc/a/b", true),
            ("**", "x/y", true),
            ("**/report", "report", true),
            ("**/report", "a/b/report", true),
            ("**/report", "xreport", false),
            ("qc/*", "qc/a/b", false),
            ("qc/*", "qc/a", true),
            ("s?", "s1", true),
            ("s?", "s10", false),
            ("align/*", "align/s1", true),
            ("a.b", "axb", false),
            ("x/**/y/**", "x/y/z", true),
            ("x/**/y/**", "x/y", false),
            ("*/count", "qc/count", true),
            ("s*1", "s1", true),
        ];
        for (p, id, want) in cases {
            assert_eq!(Glob::new(p).unwrap().matches(id), want, "{p} ~ {id}");
        }
        assert!(Glob::new("qc**").is_err());
        assert!(is_glob("a/*") && !is_glob("a/b"));
    }
}
