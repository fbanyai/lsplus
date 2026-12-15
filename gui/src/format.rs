//! Number and time text for the UI.

use std::time::Duration;

/// `1284` becomes `1,284`.
pub fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A compact count: `999`, `12.3K`, `5.7M`.
pub fn human_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}K", n as f64 / 1_000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// `0.21 s` for a short time, `1 m 05 s` for a long one.
pub fn elapsed(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.2} s")
    } else {
        format!("{} m {:02} s", d.as_secs() / 60, d.as_secs() % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands_are_grouped() {
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(1_000), "1,000");
        assert_eq!(group_thousands(1_284), "1,284");
        assert_eq!(group_thousands(12_345_678), "12,345,678");
    }

    #[test]
    fn counts_are_compact() {
        assert_eq!(human_count(999), "999");
        assert_eq!(human_count(1_000), "1.0K");
        assert_eq!(human_count(12_340), "12.3K");
        assert_eq!(human_count(5_700_000), "5.7M");
    }

    #[test]
    fn times_are_short() {
        assert_eq!(elapsed(Duration::from_millis(210)), "0.21 s");
        assert_eq!(elapsed(Duration::from_secs(65)), "1 m 05 s");
    }
}
