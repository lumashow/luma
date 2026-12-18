use std::future::Future;

use luma_lib::controls::Control;
use luma_lib::dispatch::handlers;
use luma_lib::dispatch::handlers::inputs::{Binding, InputState, Mode};
use luma_lib::models::beat_grid::BeatGrid;
use luma_lib::models::perform::{
    LightStyle, PerformLayout, PerformPattern, PerformSource, PerformState,
};
use luma_lib::models::waveforms::WaveformSignal;

use super::{Library, LibraryError};

impl Library {
    pub fn perform_state(
        &self,
    ) -> impl Future<Output = Result<PerformState, LibraryError>> + use<> {
        self.call("perform_state", |services| async move {
            handlers::perform::perform_state(&services).await
        })
    }

    pub fn perform_media_signal(
        &self,
        hash: &str,
    ) -> impl Future<Output = Result<WaveformSignal, LibraryError>> + use<> {
        let hash = hash.to_owned();
        self.call("perform_media_signal", |services| async move {
            handlers::perform::perform_media_signal(&services, hash).await
        })
    }

    pub fn perform_media_beats(
        &self,
        hash: &str,
    ) -> impl Future<Output = Result<Option<BeatGrid>, LibraryError>> + use<> {
        let hash = hash.to_owned();
        self.call("perform_media_beats", |services| async move {
            handlers::perform::perform_media_beats(&services, hash).await
        })
    }

    pub fn perform_start(
        &self,
        venue_id: &str,
        source: PerformSource,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("perform_start", move |services| async move {
            handlers::perform::perform_start(&services, venue_id, source).await
        })
    }

    pub fn perform_leave(&self) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("perform_leave", |services| async move {
            handlers::perform::perform_leave(&services).await
        })
    }

    pub fn perform_stop(&self) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("perform_stop", |services| async move {
            handlers::perform::perform_stop(&services).await
        })
    }

    pub fn perform_set_latency(
        &self,
        latency_ms: f32,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("perform_set_latency", move |services| async move {
            handlers::perform::perform_set_latency(&services, latency_ms).await
        })
    }

    pub fn deck_scores(
        &self,
        track_id: &str,
        venue_id: &str,
    ) -> impl Future<Output = Result<Vec<super::scores::ScoreContents>, LibraryError>> + use<> {
        let (track_id, venue_id) = (track_id.to_owned(), venue_id.to_owned());
        self.task("deck_scores", |services| async move {
            let scores =
                handlers::scores::list_scores_for_track(&services, track_id.clone(), venue_id)
                    .await
                    .map_err(super::refused("list_scores_for_track"))?;
            let mut read = Vec::with_capacity(scores.len());
            for summary in scores {
                let Some(score) =
                    handlers::scores::get_score_document(&services, summary.id.clone())
                        .await
                        .map_err(super::refused("get_score_document"))?
                else {
                    continue;
                };
                let beats = handlers::tracks::get_track_beats(
                    &services,
                    track_id.clone(),
                    Some(summary.id),
                )
                .await
                .map_err(super::refused("get_track_beats"))?;
                read.push(super::scores::ScoreContents { score, beats });
            }
            Ok(read)
        })
    }

    pub fn perform_light_model(
        &self,
        model: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let model = model.to_owned();
        self.call("perform_light_model", move |services| async move {
            handlers::perform::perform_light_model(&services, model).await
        })
    }

    /// Make light from audio in `style`, or as the model would.
    pub fn perform_light_style(
        &self,
        style: Option<LightStyle>,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("perform_light_style", move |services| async move {
            handlers::perform::perform_light_style(&services, style).await
        })
    }

    /// A venue's Perform set: its patterns, the top of the set first.
    pub fn perform_patterns(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<Vec<PerformPattern>, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("list_perform_patterns", |services| async move {
            handlers::perform::list_perform_patterns(&services, venue_id).await
        })
    }

    pub fn save_perform_pattern(
        &self,
        venue_id: &str,
        pattern: PerformPattern,
    ) -> impl Future<Output = Result<PerformPattern, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("save_perform_pattern", |services| async move {
            handlers::perform::save_perform_pattern(&services, venue_id, pattern).await
        })
    }

    pub fn delete_perform_pattern(
        &self,
        venue_id: &str,
        pattern_id: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (venue_id, pattern_id) = (venue_id.to_owned(), pattern_id.to_owned());
        self.call("delete_perform_pattern", |services| async move {
            handlers::perform::delete_perform_pattern(&services, venue_id, pattern_id).await
        })
    }

    /// A venue's Perform layout, `None` before one is saved.
    pub fn perform_layout(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<Option<PerformLayout>, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("get_perform_layout", |services| async move {
            handlers::perform::get_perform_layout(&services, venue_id).await
        })
    }

    pub fn save_perform_layout(
        &self,
        venue_id: &str,
        layout: PerformLayout,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("save_perform_layout", |services| async move {
            handlers::perform::save_perform_layout(&services, venue_id, layout).await
        })
    }

    /// [`Self::save_perform_layout`] for the layout a set without one opens
    /// with: the app's own doing, so not counted as somebody's edit.
    pub fn keep_generated_layout(
        &self,
        venue_id: &str,
        layout: PerformLayout,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("keep_generated_layout", |services| async move {
            handlers::perform::save_perform_layout(&services, venue_id, layout).await
        })
    }

    /// Answers the page's id.
    pub fn perform_add_busk_page(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<String, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("perform_add_busk_page", |services| async move {
            handlers::perform::perform_add_busk_page(&services, venue_id).await
        })
    }

    pub fn perform_open_set(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("perform_open_set", |services| async move {
            handlers::perform::perform_open_set(&services, venue_id).await
        })
    }

    pub fn perform_control(
        &self,
        name: &str,
        value: f64,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let name = name.to_owned();
        self.call("perform_control", move |services| async move {
            handlers::perform::perform_control(&services, name, value).await
        })
    }

    /// Press (`true`) or let go of buttons of the open Perform set, one
    /// after another: a button node of a pattern's graph, its pad among
    /// them, or a target.
    pub fn perform_press(
        &self,
        presses: Vec<(String, bool)>,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("perform_press", move |services| async move {
            for (name, down) in presses {
                handlers::perform::perform_press(&services, name, down).await?;
            }
            Ok(())
        })
    }

    pub fn perform_release_all(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("perform_release_all", move |services| async move {
            handlers::perform::perform_release_all(&services, venue_id).await
        })
    }

    pub fn perform_set_bpm(
        &self,
        venue_id: &str,
        bpm: f64,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("perform_set_bpm", move |services| async move {
            handlers::perform::perform_set_bpm(&services, venue_id, bpm).await
        })
    }

    pub fn control_list(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<Vec<Control>, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("control_list", move |services| async move {
            handlers::controls::control_list(&services, venue_id).await
        })
    }

    pub fn input_open(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<InputState, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("input_open", move |services| async move {
            handlers::inputs::input_open(&services, venue_id).await
        })
    }

    pub fn input_state(&self) -> impl Future<Output = Result<InputState, LibraryError>> + use<> {
        self.call("input_state", |services| async move {
            handlers::inputs::input_state(&services).await
        })
    }

    pub fn input_learn(
        &self,
        venue_id: &str,
        control: &str,
        mode: Mode,
    ) -> impl Future<Output = Result<Binding, LibraryError>> + use<> {
        let (venue_id, control) = (venue_id.to_owned(), control.to_owned());
        self.call("input_learn", move |services| async move {
            handlers::inputs::input_learn(&services, venue_id, control, mode, None).await
        })
    }

    pub fn input_cancel_learn(&self) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("input_cancel_learn", |services| async move {
            handlers::inputs::input_cancel_learn(&services).await
        })
    }

    pub fn input_update_binding(
        &self,
        venue_id: &str,
        binding_id: &str,
        mode: Mode,
        invert: bool,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (venue_id, binding_id) = (venue_id.to_owned(), binding_id.to_owned());
        self.call("input_update_binding", move |services| async move {
            handlers::inputs::input_update_binding(&services, venue_id, binding_id, mode, invert)
                .await
        })
    }

    pub fn input_map_page(
        &self,
        venue_id: &str,
        controller_id: &str,
        page_id: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (venue_id, controller_id, page_id) = (
            venue_id.to_owned(),
            controller_id.to_owned(),
            page_id.to_owned(),
        );
        self.call("input_map_page", move |services| async move {
            handlers::inputs::input_map_page(&services, venue_id, controller_id, page_id)
                .await
                .map(|_| ())
        })
    }

    pub fn input_rename_controller(
        &self,
        venue_id: &str,
        controller_id: &str,
        name: String,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (venue_id, controller_id) = (venue_id.to_owned(), controller_id.to_owned());
        self.call("input_rename_controller", move |services| async move {
            handlers::inputs::input_rename_controller(&services, venue_id, controller_id, name)
                .await
        })
    }

    pub fn input_unbind(
        &self,
        venue_id: &str,
        binding_id: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (venue_id, binding_id) = (venue_id.to_owned(), binding_id.to_owned());
        self.call("input_unbind", move |services| async move {
            handlers::inputs::input_unbind(&services, venue_id, binding_id).await
        })
    }
}
