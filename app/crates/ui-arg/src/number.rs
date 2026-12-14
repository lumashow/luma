mod field;

pub use field::{DraftedNumber, NumberField};
pub use luma_ui_text::number::parse_draft;

const DENOMINATORS: [u32; 9] = [2, 3, 4, 6, 8, 12, 16, 24, 32];

#[must_use]
pub fn format_fraction(value: f64, decimals: usize) -> Option<String> {
    let shown = format_decimals(value, decimals);
    if shown.parse::<f64>().ok() == Some(value) {
        return None;
    }
    DENOMINATORS.iter().find_map(|&d| {
        let top = value * f64::from(d);
        ((top - top.round()).abs() < 1e-9).then(|| format!("{}/{d}", top.round()))
    })
}

/// Also what a revert restores, so draft-vs-value comparison is string
/// equality on this.
#[must_use]
pub fn format_value(value: f64) -> String {
    format_decimals(value, DECIMALS)
}

pub const DECIMALS: usize = 4;

#[must_use]
pub fn format_decimals(value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        text.as_str()
    };
    if text == "-0" {
        "0".to_owned()
    } else {
        text.to_owned()
    }
}

/// Integer seeds never pass through a floating-point conversion.
pub trait DraftValue: Copy + PartialEq + std::fmt::Display + 'static {
    fn clamp_value(self, min: Self, max: Self) -> Self;
    fn parse(draft: &str, min: Self, max: Self) -> Option<Self>;
    fn show(self, _decimals: usize) -> String {
        self.to_string()
    }
    fn fraction(self, _decimals: usize) -> Option<String> {
        None
    }
    /// `self` moved by `by` and held in range, for a value a drag scrubs;
    /// `None` for one that does not scrub.
    fn nudged(self, _by: f64, _min: Self, _max: Self) -> Option<Self> {
        None
    }
}

impl DraftValue for f64 {
    fn clamp_value(self, min: Self, max: Self) -> Self {
        self.clamp(min, max)
    }
    fn parse(draft: &str, min: Self, max: Self) -> Option<Self> {
        parse_draft(draft, min, max)
    }
    fn show(self, decimals: usize) -> String {
        format_decimals(self, decimals)
    }
    fn fraction(self, decimals: usize) -> Option<String> {
        format_fraction(self, decimals)
    }
    fn nudged(self, by: f64, min: Self, max: Self) -> Option<Self> {
        Some((self + by).clamp(min, max))
    }
}

impl DraftValue for u64 {
    fn clamp_value(self, min: Self, max: Self) -> Self {
        self.clamp(min, max)
    }
    fn parse(draft: &str, min: Self, max: Self) -> Option<Self> {
        draft.trim().parse::<Self>().ok().map(|v| v.clamp(min, max))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NumberEvent<T = f64> {
    Committed(T),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beats_show_exact_fractions() {
        assert_eq!(format_fraction(1. / 3., DECIMALS).as_deref(), Some("1/3"));
        assert_eq!(format_fraction(4. / 3., DECIMALS).as_deref(), Some("4/3"));
        assert_eq!(format_fraction(-1. / 6., DECIMALS).as_deref(), Some("-1/6"));
        assert_eq!(format_fraction(1. / 32., DECIMALS).as_deref(), Some("1/32"));
        assert_eq!(format_fraction(0.25, DECIMALS), None);
        assert_eq!(format_fraction(2., DECIMALS), None);
        assert_eq!(format_fraction(0.3333, DECIMALS), None);
        assert_eq!(format_fraction(0.333333, DECIMALS), None);
        for value in [1. / 3., 2. / 3., 1. / 12., 5. / 24.] {
            let shown = format_fraction(value, DECIMALS).unwrap();
            assert_eq!(parse_draft(&shown, -100., 100.), Some(value));
        }
    }

    #[test]
    fn formatting_is_stable() {
        assert_eq!(format_value(42.), "42");
        assert_eq!(format_value(3.5), "3.5");
        assert_eq!(format_value(-0.25), "-0.25");
        assert_eq!(format_value(0.1 + 0.2), "0.3");
        assert_eq!(format_decimals(0.56583, 3), "0.566");
        assert_eq!(format_decimals(-0.0001, 3), "0");
    }

    #[test]
    fn integer_drafts_preserve_every_bit_and_revert_invalid_values() {
        for value in [0, 9_007_199_254_740_993, u64::MAX - 1, u64::MAX] {
            assert_eq!(u64::parse(&value.to_string(), 0, u64::MAX), Some(value));
        }
        assert_eq!(u64::parse(" 42 ", 0, 100), Some(42));
        assert_eq!(u64::parse("101", 0, 100), Some(100));
        for draft in ["", "-1", "1.5", "NaN", "18446744073709551616"] {
            assert_eq!(u64::parse(draft, 0, u64::MAX), None);
        }
    }
}
