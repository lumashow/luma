//! The visualizer samples an *installed* scene, and installing is a command:
//! without this, every edit the timeline made was invisible on the rig until
//! the view was re-opened. Reconciled once per frame rather than issued per
//! gesture: the frame is the one place every path that can change a clip has
//! already converged, so no edit site has to remember to invalidate, and a
//! frame's worth of picker motion is one install.
//!
//! Which *document* is installed is not this reconcile's question: a score
//! switch is the stage's.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use luma_arrange_doc::{Clip, ClipId};
use luma_core::Luma;
use luma_core::workspace::Target;

/// Local playback filters. Saved documents, agent context and exports always use the full score.
#[derive(Clone, Default)]
pub(crate) struct Audition {
    pub(crate) solo: Option<ClipId>,
    pub(crate) muted: HashSet<ClipId>,
}

impl Audition {
    pub(crate) fn active(&self) -> bool {
        self.solo.is_some() || !self.muted.is_empty()
    }

    pub(crate) fn retain(&mut self, clips: &[Clip]) {
        let exists = |id: &ClipId| clips.iter().any(|c| c.id == *id);
        if self.solo.as_ref().is_some_and(|id| !exists(id)) {
            self.solo = None;
        }
        self.muted.retain(exists);
    }

    pub(crate) fn toggle_solo(&mut self, id: ClipId) {
        self.muted.remove(&id);
        self.solo = (self.solo.as_ref() != Some(&id)).then_some(id);
    }

    pub(crate) fn toggle_mute(&mut self, id: ClipId) {
        if self.solo.as_ref() == Some(&id) {
            self.solo = None;
        }
        if !self.muted.remove(&id) {
            self.muted.insert(id);
        }
    }

    /// Keep the beam visible when isolating movement or a strobe, and
    /// preserve the programmed direction when isolating light.
    pub(crate) fn includes(&self, clip: &Clip, solo: Option<&Clip>) -> bool {
        !self.muted.contains(&clip.id)
            && solo.is_none_or(|focus| {
                focus.id == clip.id
                    || matches!(
                        (focus.output.as_ref(), clip.output.as_ref()),
                        ("aim", "color") | ("color", "aim") | ("strobe", "aim" | "color")
                    )
            })
    }

    pub(crate) fn focus<'a>(&self, clips: &'a [Clip]) -> Option<&'a Clip> {
        let id = self.solo.as_ref()?;
        clips.iter().find(|c| c.id == *id)
    }
}

impl crate::Editor {
    pub(crate) fn invalidate_composite(&mut self) {
        for last in [&mut self.composited, &mut self.compositing_sent]
            .into_iter()
            .flatten()
        {
            if !last.is_empty() {
                *last = Rc::from([]);
            }
        }
    }
}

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
    let mut candidate = match editor.graph_candidate() {
        Ok(score) => score,
        Err(error) => {
            editor.composited = Some(editor.clips.clone());
            s.report_failure("Could not play the latest edits", error);
            return;
        }
    };
    if editor.audition.active() {
        let solo = editor.audition.focus(&editor.clips);
        for clip in editor.clips.iter() {
            if !editor.audition.includes(clip, solo) {
                candidate.clips.remove(clip.id.as_ref());
            }
        }
    }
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
    fn solo_keeps_supporting_layers_and_respects_mutes() {
        let mut clips = [
            clip("wash", 0.),
            clip("second", 0.),
            clip("fan", 0.),
            clip("flash", 0.),
        ];
        clips[2].output = "aim".into();
        clips[3].output = "strobe".into();
        let mut mix = super::Audition::default();
        let playing = |mix: &super::Audition| {
            let solo = mix.focus(&clips);
            clips.each_ref().map(|c| mix.includes(c, solo))
        };
        mix.toggle_mute("second".into());
        mix.toggle_solo("fan".into());
        assert_eq!(playing(&mix), [true, false, true, false]);
        mix.toggle_solo("flash".into());
        assert_eq!(playing(&mix), [true, false, true, true]);
        mix.toggle_solo("second".into());
        assert_eq!(playing(&mix), [false, true, true, false]);
        mix.toggle_mute("second".into());
        assert_eq!(playing(&mix), [true, false, true, true]);
        mix.toggle_mute("second".into());
        assert!(!mix.active());
    }

    #[test]
    fn removing_filtered_clips_restores_the_mix() {
        let mut mix = super::Audition::default();
        mix.toggle_mute("wash".into());
        mix.toggle_solo("fan".into());
        mix.retain(&[clip("other", 0.)]);
        assert!(!mix.active());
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
