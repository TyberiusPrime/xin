//! "Did you mean": names close to one that matched nothing (a job id, a pin's job).

/// `"\n  did you mean: a, b?"` with the candidates close to `what` (see [`similar`]), or
/// nothing: to append to a message saying `what` matched nothing.
pub(crate) fn did_you_mean<'a>(
    what: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> String {
    let near = similar(what, candidates);
    if near.is_empty() {
        String::new()
    } else {
        format!("\n  did you mean: {}?", near.join(", "))
    }
}

/// The candidates that contain `what` (or are contained in it), or are a few edits away from
/// it, closest first; at most five.
pub(crate) fn similar<'a>(
    what: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Vec<&'a str> {
    let w = what.to_lowercase();
    let mut near: Vec<(usize, &str)> = candidates
        .into_iter()
        .filter_map(|c| {
            let l = c.to_lowercase();
            let d = distance(&w, &l);
            let close = d <= (w.chars().count() / 3).max(2);
            (close || (!w.is_empty() && (l.contains(&w) || w.contains(&l)))).then_some((d, c))
        })
        .collect();
    near.sort();
    near.into_iter().take(5).map(|(_, c)| c).collect()
}

/// The Levenshtein distance between `a` and `b`, in chars.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let next = (prev + usize::from(ca != cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances() {
        assert_eq!(distance("", "abc"), 3);
        assert_eq!(distance("kitten", "sitting"), 3);
        assert_eq!(distance("same", "same"), 0);
    }

    #[test]
    fn similar_by_substring_and_edits() {
        let ids = ["fetch/genome", "fetch/annotation", "nix/samtools", "align"];
        assert_eq!(similar("genome", ids), ["fetch/genome"]);
        assert_eq!(similar("fetch", ids), ["fetch/genome", "fetch/annotation"]);
        assert_eq!(similar("nix/samtool", ids), ["nix/samtools"]);
        assert_eq!(similar("alnig", ids), ["align"]);
        assert!(similar("zzzzzz", ids).is_empty());
    }
}
