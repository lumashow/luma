use std::sync::Arc;

use luma_arrange_doc::InsertChoice;
use luma_arrange_sheet::picker::{self, PickerHost, Request};
use luma_core::Luma;
use luma_core::workspace::Target;
use rune::Tx;

struct ScorePicker {
    target: Target,
}

impl PickerHost for ScorePicker {
    fn request(&self, s: &Luma) -> Option<Request> {
        let editor = crate::editor(s, &self.target)?;
        let menu = editor.menu?;
        Some(Request {
            venue_id: self.target.venue().to_owned(),
            track_id: editor.track_id.clone(),
            score_id: Some(editor.score.id.clone()),
            start: menu.start,
            end: menu.end,
        })
    }

    fn choices(&self, _s: &Luma, query: &str) -> Vec<InsertChoice> {
        crate::insertion::choices(query)
    }

    fn commit(&self, s: &mut Luma, choice: InsertChoice, tx: &mut Tx) {
        let Some(menu) = crate::editor_mut(s, &self.target).and_then(|editor| editor.menu.take())
        else {
            return;
        };
        crate::insertion::insert_pattern(s, menu, choice, luma_patterns::Selection::all(), tx);
    }
}

pub(crate) fn open(s: &mut Luma, tx: &mut Tx) {
    let Some(target) = crate::active_target(s) else {
        return;
    };
    picker::open(s, Arc::new(ScorePicker { target }), tx);
}

pub(crate) fn close(s: &mut Luma, tx: &mut Tx) {
    picker::close(s, tx);
}
