//! Sizes for people.

/// A size: `512 B`, `1.5 KiB`, `3.2 GiB`.
pub fn human(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    for unit in ["KiB", "MiB", "GiB"] {
        // As it is shown: 1023.96 would be `1024.0`.
        if v < 1023.95 {
            return format!("{v:.1} {unit}");
        }
        v /= 1024.0;
    }
    format!("{v:.1} TiB")
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes() {
        let kib = 1024;
        let shown = [
            0,
            1023,
            kib,
            1536,
            1024 * kib - 52,
            1024 * kib - 51,
            5 * kib * kib / 2,
            3 * kib * kib * kib,
            2048 * kib * kib * kib,
        ]
        .map(super::human);
        assert_eq!(
            shown,
            [
                "0 B",
                "1023 B",
                "1.0 KiB",
                "1.5 KiB",
                "1023.9 KiB",
                "1.0 MiB",
                "2.5 MiB",
                "3.0 GiB",
                "2.0 TiB"
            ]
        );
    }
}
