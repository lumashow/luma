use super::Kind;

pub const SMALLEST_BEAT: f64 = 1. / 32.;

const TOLERANCE: f64 = 1e-9;

const DENOMINATORS: [f64; 10] = [1., 2., 3., 4., 6., 8., 12., 16., 24., 32.];

#[must_use]
pub fn on_grid(kind: Kind, input: &str) -> bool {
    kind == Kind::Time && matches!(input, "every" | "duration" | "delay")
}

#[must_use]
pub fn snap(kind: Kind, input: &str, beats: f64) -> f64 {
    if !on_grid(kind, input) || !beats.is_finite() {
        return beats;
    }
    let straight = (beats * 32.).round() / 32.;
    let triplet = (beats * 24.).round() / 24.;
    let nearest = if (triplet - beats).abs() < (straight - beats).abs() {
        triplet
    } else {
        straight
    };
    if input == "delay" {
        nearest
    } else {
        nearest.max(SMALLEST_BEAT)
    }
}

#[must_use]
pub fn is_on_grid(kind: Kind, input: &str, beats: f64) -> bool {
    (snap(kind, input, beats) - beats).abs() <= TOLERANCE
}

#[must_use]
pub fn fraction(beats: f64) -> String {
    DENOMINATORS
        .iter()
        .find_map(|&d| {
            let top = beats * d;
            // + 0. turns -0 into 0.
            let whole = top.round() + 0.;
            ((top - whole).abs() <= TOLERANCE * d).then(|| {
                if d == 1. {
                    format!("{whole}")
                } else {
                    format!("{whole}/{d}")
                }
            })
        })
        .unwrap_or_else(|| format!("{beats}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_to_the_nearer_of_a_32nd_and_a_24th() {
        let every = |v| snap(Kind::Time, "every", v);
        assert_eq!(every(0.1), 3. / 32.);
        assert_eq!(every(0.3333), 1. / 3.);
        assert_eq!(every(8.000075), 8.);
        assert_eq!(every(0.500169), 0.5);
        assert_eq!(every(0.0386847), 1. / 24.);
        assert_eq!(every(0.), SMALLEST_BEAT);
        assert_eq!(every(-1.), SMALLEST_BEAT);
        assert_eq!(snap(Kind::Time, "delay", -0.01), 0.);
        assert_eq!(snap(Kind::Time, "delay", -0.3), -7. / 24.);
        assert_eq!(snap(Kind::Time, "phase", 0.1), 0.1);
        assert_eq!(snap(Kind::Space, "every", 0.1), 0.1);
    }

    #[test]
    fn names_the_smallest_denominator() {
        assert_eq!(fraction(0.125), "1/8");
        assert_eq!(fraction(1. / 3.), "1/3");
        assert_eq!(fraction(2. / 24.), "1/12");
        assert_eq!(fraction(29. / 32.), "29/32");
        assert_eq!(fraction(8.), "8");
        assert_eq!(fraction(-0.5), "-1/2");
        assert_eq!(fraction(0.), "0");
    }
}
