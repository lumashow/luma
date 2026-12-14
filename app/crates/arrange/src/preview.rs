//! The seam hands back a clip's space-time heatmap as a tiny RGBA grid (a
//! column per sixteenth-beat, a row per primitive) and the GPU stretches it
//! over the body at any zoom, a cell a block. Previews are decoration: a clip
//! with no picture keeps the flat translucent fill, and so does any clip too
//! narrow to read. An aim clip gives no light, so its body is curves instead:
//! the pan and tilt the solver sends each head, as two bands.

use luma_arrange_doc::ClipId;
use luma_core::Luma;
use luma_core::workspace::Target;
use luma_lib::models::patterns::AnnotationPreview;

pub(crate) use luma_arrange_doc::{BODY_ALPHA, Preview};

pub(crate) fn refresh(s: &mut Luma, ids: Vec<ClipId>) {
    let Some(target) = crate::active_target(s) else {
        return;
    };
    refresh_for(s, target, ids);
}

/// One call for the whole batch: the venue, the beat grid and each selection's
/// cells are read once however many clips ask.
///
/// Coalesced per clip: an edit landing while a clip's render is in flight
/// queues one trailing re-issue instead of a backlog, and because the render
/// reads the clip's *current* state when it is issued, that one trailing render
/// covers everything the burst did.
pub(crate) fn refresh_for(s: &mut Luma, target: Target, ids: Vec<ClipId>) {
    let Some(editor) = crate::editor_mut(s, &target) else {
        return;
    };
    let mut wanted = Vec::new();
    for id in ids {
        if editor.preview_inflight.contains(&id) {
            editor.preview_queued.insert(id);
        } else if editor.clips.iter().any(|clip| clip.id == id) {
            // A clip deleted since the edit that asked has no body to preview.
            wanted.push(id);
        }
    }
    if wanted.is_empty() {
        return;
    }
    let score_id = editor.score.id.clone();
    let candidate = match editor.graph_candidate() {
        Ok(score) => score,
        Err(error) => {
            log::warn!("Could not preview the score's clips: {error}");
            editor.preview_failed.extend(wanted);
            return;
        }
    };
    editor.preview_inflight.extend(wanted.iter().cloned());
    let pending = s.library.preview_score_clips(
        &score_id,
        wanted.iter().map(ToString::to_string).collect(),
        candidate,
    );
    s.spawn(pending, move |s, result, _tx| {
        let mut again = Vec::new();
        crate::edit_tab(s, &target, |editor| {
            let mut landed = |id: ClipId, preview: Result<AnnotationPreview, String>| {
                editor.preview_inflight.remove(&id);
                if editor.preview_queued.remove(&id) {
                    again.push(id.clone());
                }
                if !editor.clips.iter().any(|clip| clip.id == id) {
                    return;
                }
                match preview {
                    Ok(row) => {
                        editor.preview_failed.remove(&id);
                        match Preview::decode(row) {
                            Some(preview) => editor.previews.insert(id, preview),
                            None => editor.previews.remove(&id),
                        };
                    }
                    Err(error) => {
                        log::warn!("Could not preview clip {id}: {error}");
                        editor.previews.remove(&id);
                        editor.preview_failed.insert(id);
                    }
                }
            };
            match result {
                Ok(strips) => {
                    for strip in strips {
                        landed(strip.clip_id.as_str().into(), strip.preview);
                    }
                }
                Err(error) => {
                    for id in wanted {
                        landed(id, Err(error.to_string()));
                    }
                }
            }
        });
        refresh_for(s, target, again);
    });
}
