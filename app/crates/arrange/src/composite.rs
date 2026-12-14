//! The visualizer samples an *installed* scene, and installing is a command:
//! without this, every edit the timeline made was invisible on the rig until
//! the view was re-opened. Reconciled once per frame rather than issued per
//! gesture: the frame is the one place every path that can change a clip has
//! already converged, so no edit site has to remember to invalidate, and a
//! frame's worth of picker motion is one install.
//!
//! Which *document* is installed is not this reconcile's question: a score
//! switch is the stage's.

use std::rc::Rc;
use std::sync::Arc;

use luma_arrange_doc::Clip;
use luma_core::Luma;
use luma_core::workspace::Target;

pub(crate) fn sync(s: &mut Luma, target: &Target) {
    // Only the score currently on screen owns the rig; a background tab or an
    // Arrange tab while the user is in Rig/Live must not re-light it.
    if crate::active_target(s).as_ref() != Some(target) {
        return;
    }
    let Some(editor) = crate::editor_mut(s, target) else {
        return;
    };
    // A beat grid adjustment previews the clips on a grid nothing has saved,
    // and a scene is compiled against the saved one.
    if editor.compositing || editor.adjusting_grid() {
        return;
    }
    let Some(last) = editor.composited.as_mut() else {
        return;
    };
    if !stale(last, &editor.clips) {
        return;
    }
    let score = editor.score.id.clone();
    let candidate = match editor.graph_candidate() {
        Ok(score) => score,
        Err(error) => {
            editor.composited = Some(editor.clips.clone());
            s.report_failure("Could not play the latest edits", error);
            return;
        }
    };
    editor.compositing = true;
    editor.compositing_sent = Some(editor.clips.clone());
    let pending = s.library.composite_score_document(&score, candidate);
    let target = target.clone();
    s.spawn(pending, move |s, result, _tx| {
        if let Some(editor) = crate::editor_mut(s, &target) {
            editor.compositing = false;
            // Remember this attempt, including a failure, so a bad input
            // produces one report instead of a retry every frame.
            if let Some(sent) = editor.compositing_sent.take() {
                editor.composited = Some(sent);
            }
        }
        if let Err(error) = result {
            s.report_failure("Could not play the latest edits", error);
        }
    });
}

/// Asked on every frame, so the answer is usually one pointer compare:
/// `Editor::replace_clips` always swaps in a fresh list, so the same list is
/// an unedited one. A new list that compiles to the same scene (a write
/// landing re-resolves the working copy into an equal one) is adopted as
/// installed, so it is compared field by field once rather than every frame.
fn stale(installed: &mut Rc<[Clip]>, clips: &Rc<[Clip]>) -> bool {
    if Rc::ptr_eq(installed, clips) {
        return false;
    }
    if same_scene(installed, clips) {
        *installed = Rc::clone(clips);
        return false;
    }
    true
}

/// Every field the compositor reads and no others: a clip's lane, label and
/// colour are pictures of it, and moving one lights nothing differently. A
/// body an edit left alone is the same allocation.
fn same_scene(a: &[Clip], b: &[Clip]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            a.id == b.id
                && a.start == b.start
                && a.end == b.end
                && a.z == b.z
                && a.blend == b.blend
                && match (&a.core, &b.core) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                    (a, b) => a == b,
                }
        })
}

#[cfg(test)]
mod tests {
    use super::{Clip, stale};
    use luma_patterns::BlendMode;
    use std::rc::Rc;

    fn clip(id: &str, start: f64) -> Clip {
        Clip {
            id: id.into(),
            output: "color".into(),
            label: id.into(),
            summary: "".into(),
            color: luma_ui::ladder::pattern("color"),
            start,
            end: start + 1.,
            row: 0,
            z: 0,
            blend: BlendMode::Replace,
            core: None,
        }
    }

    #[test]
    fn an_edit_reaches_the_rig_and_an_equal_list_does_not() {
        let mut installed: Rc<[Clip]> = vec![clip("a", 0.), clip("b", 2.)].into();
        let unchanged = Rc::clone(&installed);
        assert!(!stale(&mut installed, &unchanged));

        let reread: Rc<[Clip]> = installed.to_vec().into();
        assert!(!stale(&mut installed, &reread));
        assert!(Rc::ptr_eq(&installed, &reread));

        let mut moved = reread.to_vec();
        moved[1].start = 3.;
        let edited: Rc<[Clip]> = moved.into();
        assert!(stale(&mut installed, &edited));
        assert!(
            stale(&mut installed, &edited),
            "nothing installs it but a composite"
        );

        let mut relabelled = reread.to_vec();
        relabelled[0].label = "renamed".into();
        relabelled[0].row = 4;
        assert!(!stale(&mut installed, &relabelled.into()));
    }
}
