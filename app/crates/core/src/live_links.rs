use luma_lib::models::perform::PerformState;

use crate::Luma;

#[derive(Default)]
pub struct LiveLinks {
    pub follow: Option<for<'a> fn(&'a Luma) -> Option<&'a PerformState>>,
}

impl Luma {
    pub fn live_follow(&self) -> Option<&PerformState> {
        self.live.follow.and_then(|read| read(self))
    }
}
