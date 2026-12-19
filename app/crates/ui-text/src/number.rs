//! These live here, under the fields that edit them, so `float` and `arg`
//! both import one copy.

/// A finite number outside the range commits clamped: the pointer analog (a
/// slider) clamps, and a typed `999` meaning "all the way up" should not
/// bounce back.
#[must_use]
pub fn parse_draft(draft: &str, min: f64, max: f64) -> Option<f64> {
    let draft = draft.trim();
    let value: f64 = match draft.split_once('/') {
        Some((top, bottom)) => {
            top.trim().parse::<f64>().ok()? / bottom.trim().parse::<f64>().ok()?
        }
        None => draft.parse().ok()?,
    };
    value.is_finite().then(|| value.clamp(min, max))
}

#[must_use]
pub fn format_step(value: f64, step: f64) -> String {
    let places = if step >= 1.0 {
        0
    } else if step >= 0.1 {
        1
    } else if step >= 0.01 {
        2
    } else {
        3
    };
    let mut reading = format!("{value:.places$}");
    if reading.starts_with('-') && reading[1..].bytes().all(|b| matches!(b, b'0' | b'.')) {
        reading.remove(0);
    }
    reading
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_has_no_direction_at_the_displayed_precision() {
        assert_eq!(format_step(-0.0, 0.5), "0.0");
        assert_eq!(format_step(-0.004, 0.01), "0.00");
        assert_eq!(format_step(-0.004, 0.001), "-0.004");
    }

    #[test]
    fn drafts_commit_or_revert() {
        assert_eq!(parse_draft("42", 0., 100.), Some(42.));
        assert_eq!(parse_draft("  3.5 ", 0., 100.), Some(3.5));
        assert_eq!(parse_draft("-7", -10., 10.), Some(-7.));
        assert_eq!(parse_draft("999", 0., 100.), Some(100.));
        assert_eq!(parse_draft("-999", 0., 100.), Some(0.));
        assert_eq!(parse_draft("", 0., 100.), None);
        assert_eq!(parse_draft("-", 0., 100.), None);
        assert_eq!(parse_draft("1.2.3", 0., 100.), None);
        assert_eq!(parse_draft("abc", 0., 100.), None);
        assert_eq!(parse_draft("NaN", 0., 100.), None);
        assert_eq!(parse_draft("inf", 0., 100.), None);
        assert_eq!(parse_draft("1/3", 0., 100.), Some(1. / 3.));
        assert_eq!(parse_draft(" -2 / 3 ", -10., 10.), Some(-2. / 3.));
        assert_eq!(parse_draft("1/0", 0., 100.), None);
        assert_eq!(parse_draft("1/", 0., 100.), None);
        assert_eq!(parse_draft("1/2/3", 0., 100.), None);
    }
}
