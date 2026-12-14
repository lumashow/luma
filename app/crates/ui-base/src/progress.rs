use rune::{El, el};

use crate::{glass, ladder};

pub fn bar(fraction: f32) -> El {
    el().w_full().h(6.).radius(3.).fill(glass::ink(0.08)).child(
        el().h_full()
            .w_frac(fraction.clamp(0.0, 1.0))
            .radius(3.)
            .fill(ladder::foreground()),
    )
}
