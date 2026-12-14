use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::Vec3;
use luma_render::assets::Library;
use luma_render::frame::{FixtureCone, Frame};
use luma_render::scene_desc::{CameraPose, DebugView, Environment, RenderSettings, Scene};
use luma_render::viewport::{AsyncViewport, Presented};
use luma_stage::{Host, Image, Pixels, Shown, Slot};
use rune::{App, AppSpec, Cx, El, col, text};

const LIGHTS: usize = 30;

struct Probe {
    viewport: Option<(rune::compose::DeviceKey, AsyncViewport)>,
    library: Library,
    scene: Scene,
    shown: Option<Image>,
    started: Instant,
    frames: u64,
    delivered: u64,
}

impl Default for Probe {
    fn default() -> Self {
        let mut render = RenderSettings::dark_stage(48.0, 0.5);
        render.environment = Environment::DARK;
        render.sun = None;
        render.show_grid = false;
        render.haze.enabled = true;
        render.haze.steps = 8;
        render.haze.density = 0.65;
        render.debug_view = DebugView::Pbr;
        Self {
            viewport: None,
            library: Library::new(luma_scene::meshes_root()),
            scene: Scene {
                id: "stage-probe".into(),
                times: vec![0.0],
                camera: CameraPose {
                    position: [4.5, 3.0, 5.0],
                    target: [0.0, 0.8, 0.0],
                },
                editing: false,
                aim_arrows: false,
                render,
                selected_fixture_ids: Vec::new(),
                editor: Default::default(),
                pieces: Vec::new(),
                fixtures: Vec::new(),
                state: BTreeMap::new(),
            },
            shown: None,
            started: Instant::now(),
            frames: 0,
            delivered: 0,
        }
    }
}

fn lit(library: &mut Library, scene: &Scene, t: f32) -> Frame {
    let mut frame =
        luma_render::build_frame_with(scene, &BTreeMap::new(), &|_, _| None, 0.0, library)
            .expect("frame builds");
    frame.fixture_cones = (0..LIGHTS)
        .map(|i| {
            let angle = i as f32 * 0.7 + t * 1.3;
            let hue = i as f32 / LIGHTS as f32 + t * 0.05;
            FixtureCone {
                position: Vec3::new((i % 8) as f32 - 4.0, 4.0, (i / 8) as f32 - 2.0),
                range: 8.0,
                direction: Vec3::new(angle.sin() * 0.5, -1.0, angle.cos() * 0.5).normalize(),
                cos_beam: 0.975,
                color: Vec3::new(
                    0.5 + 0.5 * (hue * 6.28).cos(),
                    0.5 + 0.5 * (hue * 6.28 + 2.1).cos(),
                    0.5 + 0.5 * (hue * 6.28 + 4.2).cos(),
                ),
                intensity: 0.6,
                cos_field: 0.93,
                gobo: 0,
                gobo_rotation: 0.0,
                haze_gain: 1.0,
                lens: luma_scene::luminaire::Lens::POINT,
            }
        })
        .collect();
    frame.haze_density = 0.65;
    frame
}

impl Host for Probe {
    fn stage(&mut self, slot: Slot) -> Shown {
        if self
            .viewport
            .as_ref()
            .is_none_or(|(device, _)| *device != slot.device)
        {
            self.viewport = Some((slot.device, AsyncViewport::new()));
            self.shown = None;
        }
        let (_, viewport) = self.viewport.as_mut().expect("made above");
        viewport.set_display_range(slot.display);
        // Headless frames are virtual time: each one shows the stage at its own
        // moment, so the picture is the same on every run.
        let t = if rune::is_headless() {
            self.frames as f32 / 60.0
        } else {
            self.started.elapsed().as_secs_f32()
        };
        self.frames += 1;
        if self.frames % 60 == 1 {
            eprintln!(
                "probe: window frame {}, stage frames {}, at {:.1} s, slot {:?}",
                self.frames,
                self.delivered,
                self.started.elapsed().as_secs_f32(),
                slot.size
            );
        }
        viewport.submit(
            lit(&mut self.library, &self.scene, t),
            slot.size.0,
            slot.size.1,
        );
        let until = Instant::now() + Duration::from_secs(if rune::is_headless() { 120 } else { 0 });
        loop {
            if let Some(result) = viewport.take_latest() {
                match result {
                    Ok(presented) => {
                        self.delivered += 1;
                        if rune::is_headless() {
                            let shared = matches!(presented.image, Presented::Shared(_));
                            eprintln!(
                                "probe: {}x{} for a {}x{} slot, shared {shared}",
                                presented.width, presented.height, slot.size.0, slot.size.1
                            );
                        }
                        self.shown = Some(match presented.image {
                            Presented::Shared(surface) => Image::Shared(surface),
                            Presented::Pixels(bytes) => Image::Pixels(Arc::new(Pixels {
                                width: presented.width,
                                height: presented.height,
                                hdr: matches!(slot.display, luma_render::DisplayRange::Hdr { .. }),
                                bytes,
                            })),
                        });
                    }
                    Err(error) => eprintln!("probe: the frame failed: {error}"),
                }
                break;
            }
            if Instant::now() >= until {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Shown {
            image: self.shown.clone(),
            animating: true,
        }
    }
}

fn view(_: &Probe, _: &mut Cx<Probe>) -> El {
    let theme = rune::tok::theme(true);
    col()
        .w_full()
        .h_full()
        .gap(8.0)
        .padding(16.0)
        .fill(theme.bg)
        .child(text("stage probe").color(theme.text))
        .child(
            rune::effect(luma_stage::SLOT)
                .key("stage")
                .w_full()
                .h_full(),
        )
}

fn main() {
    luma_stage::install(App::new(AppSpec::new(
        "Stage probe",
        (960.0, 600.0),
        Probe::default,
        view,
    )))
    .run();
}

/// The renderer's worker must not be touching the device while the process
/// exits; without this wait a headless run crashed on that thread.
impl Drop for Probe {
    fn drop(&mut self) {
        if let Some((_, viewport)) = self.viewport.take() {
            viewport.close(std::time::Duration::from_secs(2));
        }
    }
}
