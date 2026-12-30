//! The action only asks. The next prepaint records the frame it submits
//! ([`luma_render::camera_export::CameraExport::capture`]) and writes the
//! JSON; the PNG follows when that frame comes back from the renderer, so the
//! picture is the frame the numbers describe.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use luma_render::camera_export::{CameraExport, Context, Orbit, SceneIdentity, Viewport};
use luma_scene::Camera;
use luma_ui::float;
use luma_ui::node::{AgentNode as _, Role};
use rune::{El, Tx, row};

use super::StageFrame;

const NOTICE: Duration = Duration::from_secs(6);

pub(super) struct Request {
    pub venue_id: String,
    pub venue_name: String,
    pub score_id: Option<String>,
}

impl Request {
    pub(super) fn context(
        self,
        playhead_s: f32,
        camera: Camera,
        size: (u32, u32),
        scale_factor: f32,
    ) -> Context {
        Context {
            exported_at: chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string(),
            scene: SceneIdentity {
                venue_id: self.venue_id,
                venue_name: self.venue_name,
                score_id: self.score_id,
                playhead_s,
            },
            viewport: Viewport {
                width: size.0,
                height: size.1,
                scale_factor,
            },
            orbit: Some(Orbit {
                target: camera.target.to_array(),
                radius: camera.radius,
                azimuth: camera.azimuth,
                polar: camera.polar,
            }),
        }
    }
}

#[derive(Default)]
pub(super) struct Exports {
    pub request: Option<Request>,
    /// The submission serial whose frame becomes the PNG, and its path.
    pub png: Option<(u64, PathBuf)>,
    pub notice: Option<(String, Instant)>,
}

impl Exports {
    pub(super) fn written(&mut self, serial: u64, export: &CameraExport) {
        let result = debug_dir().and_then(|dir| {
            let path = dir.join(format!("camera-{}.json", export.exported_at));
            export.write(&path).map_err(|error| error.to_string())?;
            Ok(path)
        });
        match result {
            Ok(path) => {
                eprintln!("exported the stage camera to {}", path.display());
                self.png = Some((serial, path.with_extension("png")));
                self.show(format!("Camera exported to {}", path.display()));
            }
            Err(error) => {
                log::warn!("could not export the stage camera: {error}");
                self.show("Could not export the camera".to_owned());
            }
        }
    }

    pub(super) fn presented(&mut self, serial: u64, frame: &StageFrame, size: (u32, u32)) {
        let Some((_, path)) = self.png.take_if(|(owed, _)| serial >= *owed) else {
            return;
        };
        let bytes = match frame {
            StageFrame::Pixels(pixels) => pixels.bytes.clone(),
            StageFrame::Shared(surface) => surface.to_bytes(),
        };
        let written = luma_render::image_out::rgba8_from_presented(&bytes, size.0, size.1)
            .and_then(|rgba| luma_render::image_out::write(&path, &rgba, size.0, size.1));
        if let Err(error) = written {
            log::warn!("could not save the exported frame: {error}");
            self.show("Could not save the frame".to_owned());
        }
    }

    pub(super) fn show(&mut self, message: String) {
        self.notice = Some((message, Instant::now()));
    }

    pub(super) fn expire(&mut self, tx: &mut Tx) -> bool {
        let Some((_, at)) = &self.notice else {
            return false;
        };
        match NOTICE.checked_sub(at.elapsed()) {
            Some(left) if !left.is_zero() => {
                tx.wake_after(left);
                false
            }
            _ => {
                self.notice = None;
                true
            }
        }
    }

    pub(super) fn notice(&self) -> Option<El> {
        let (message, _) = self.notice.as_ref()?;
        Some(
            row()
                .key("stage/export-notice")
                .pin(Some(16.), Some(16.), Some(16.), None)
                .justify_center()
                .child(float::frosted_card(
                    float::popover_card()
                        .px(12.)
                        .py(8.)
                        .child(luma_ui::caption(message.clone()))
                        .agent_node(Role::Text, message.clone()),
                )),
        )
    }
}

fn debug_dir() -> Result<PathBuf, String> {
    let dir = luma_core::library::config_dir()?.path().join("debug");
    std::fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    Ok(dir)
}

impl super::Visualizer {
    /// Wakes a resting stage, so the frame is drawn.
    pub(crate) fn export_camera(&mut self) {
        let mut stage = self.stage.borrow_mut();
        stage.exports.request = Some(Request {
            venue_id: self.venue_id.clone(),
            venue_name: self.venue_name.clone(),
            score_id: self.lit.as_ref().map(|lit| lit.score.clone()),
        });
        stage.idle = None;
    }
}
