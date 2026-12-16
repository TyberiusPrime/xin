//! Job-id globs, as `xin.tree[...]` has them and gitignore matches paths: `*` any characters
//! within a segment, `?` one character, `**` as a whole segment zero or more segments
//! (`a/**/b` matches `a/b`; a trailing `/**` everything below, not the node itself).

/// Does `s` contain glob characters (so it is a pattern, not a job id)?
pub fn is_glob(s: &str) -> bool {
    s.contains(['*', '?'])
}

pub fn glob_matcher(pattern: &str) -> Result<globset::GlobMatcher, globset::Error>{
    Ok(globset::GlobBuilder::new(pattern).literal_separator(true).build()?.compile_matcher())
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
            ("gc**", "gca", true),
            ("gc**", "gc/a", false),
            ("gc**", "gca/a", false),
            ("gc**", "g/c", false),
        ];
        for (p, id, want) in cases {
            assert_eq!(
                glob_matcher(p).unwrap()
                    .is_match(id),
                want,
                "{p} ~ {id}"
            );
        }
        //assert!(glob_matcher("qc**").is_err()); behaviour change from teh old style
        assert!(is_glob("a/*") && !is_glob("a/b"));
    }
}
