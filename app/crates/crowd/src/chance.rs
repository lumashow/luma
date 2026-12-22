//! Chance that comes out the same every time it is asked: a crowd looks the
//! same whenever its moment comes round.

/// A number from 0 up to 1 for these three, unrelated to that of any others.
#[must_use]
pub fn chance(seed: u64, who: u32, what: u32) -> f32 {
    let mut x = seed ^ (u64::from(who) << 32 | u64::from(what)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    // SplitMix64's finaliser.
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((x ^ (x >> 31)) >> 40) as f32 / (1u64 << 24) as f32
}

/// Which of `weights` a number from 0 up to 1 lands on; none when they are
/// all nothing.
#[must_use]
pub fn pick(weights: impl Iterator<Item = f32> + Clone, at: f32) -> Option<usize> {
    let total: f32 = weights.clone().sum();
    let mut left = at * total;
    let mut last = None;
    for (i, weight) in weights.enumerate().filter(|(_, weight)| *weight > 0.0) {
        last = Some(i);
        left -= weight;
        if left < 0.0 {
            break;
        }
    }
    last
}
