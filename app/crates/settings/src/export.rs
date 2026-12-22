//! The "Export show" dialog: choose a size and a file, then watch the score
//! render. The rendering is [`luma_lib::recording`]'s, the same recording
//! `luma-cli record` makes, seen through the stage's camera; this is only the
//! card over it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use luma_core::Luma;
use luma_core::events::ShowSource;
use luma_core::keymap::context;
use luma_core::shell::AreaOverlay;
use luma_lib::recording::Recording;
use luma_lib::stage_render::Aim;
use luma_ui::dialog::morph::{self, MorphSize};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{float, fonts, glass};
use rune::{Cx, El, FileDialogOptions, Tx, col, row, text};
use tokio::sync::watch;

use crate::{me, me_mut};

const FPS: u32 = 60;

/// The export's frame. Always 16:9, whatever shape the stage pane has: the
/// camera keeps its vertical field of view and the frame shows more width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resolution {
    Hd,
    Qhd,
    Uhd,
}

impl Resolution {
    const ALL: [Self; 3] = [Self::Hd, Self::Qhd, Self::Uhd];

    fn label(self) -> &'static str {
        match self {
            Self::Hd => "1080p",
            Self::Qhd => "1440p",
            Self::Uhd => "4K",
        }
    }

    fn frame(self) -> (u32, u32) {
        match self {
            Self::Hd => (1920, 1080),
            Self::Qhd => (2560, 1440),
            Self::Uhd => (3840, 2160),
        }
    }
}

enum Phase {
    /// Choosing; `refused` says in plain words why the last Start did not.
    Setup {
        refused: Option<&'static str>,
    },
    Running(Export),
    Done {
        path: PathBuf,
    },
    /// The render stopped on its own. The cause is in the log.
    Failed,
}

/// A running export. Dropping it cancels: the recording stops at the next
/// frame.
struct Export {
    /// Frames written, and the frames there will be.
    progress: (u64, u64),
    started: Instant,
    cancel: Arc<AtomicBool>,
}

impl Drop for Export {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub(crate) struct ExportDialog {
    source: ShowSource,
    resolution: Resolution,
    output: PathBuf,
    phase: Phase,
}

impl ExportDialog {
    /// Closing the dialog would cancel a render in flight, so only its own
    /// Cancel button may.
    fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running(_))
    }

    fn running_mut(&mut self, cancel: &Arc<AtomicBool>) -> Option<&mut Export> {
        match &mut self.phase {
            Phase::Running(export) if Arc::ptr_eq(&export.cancel, cancel) => Some(export),
            _ => None,
        }
    }
}

/// `~/Videos/<name>.mp4` (`~/Movies` on macOS), with the characters a file
/// name cannot hold replaced.
fn default_output(name: &str) -> PathBuf {
    let folder = if cfg!(target_os = "macos") {
        "Movies"
    } else {
        "Videos"
    };
    let stem: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let stem = stem.trim();
    let stem = if stem.is_empty() { "Show" } else { stem };
    std::env::home_dir()
        .unwrap_or_default()
        .join(folder)
        .join(format!("{stem}.mp4"))
}

fn export_mut(s: &mut Luma) -> Option<&mut ExportDialog> {
    me_mut(s).export.as_mut()
}

pub(crate) fn open(s: &mut Luma, source: ShowSource) {
    me_mut(s).export = Some(ExportDialog {
        output: default_output(&source.track_name),
        source,
        resolution: Resolution::Uhd,
        phase: Phase::Setup { refused: None },
    });
    s.shell.exporting_show = false;
    s.open_overlay(AreaOverlay {
        context: context::SHOW_EXPORT,
        view,
        dismiss: Some(dismiss),
    });
}

/// The scrim and Escape: a running render stays up until its own Cancel.
fn dismiss(s: &mut Luma, tx: &mut Tx) {
    if me(s).export.as_ref().is_some_and(ExportDialog::is_running) {
        return;
    }
    close(s, tx);
}

fn close(s: &mut Luma, _: &mut Tx) {
    me_mut(s).export = None;
    s.shell.exporting_show = false;
    s.shell.overlay = None;
}

fn set_resolution(s: &mut Luma, resolution: Resolution) {
    if let Some(dialog) = export_mut(s) {
        dialog.resolution = resolution;
    }
}

fn choose_file(s: &mut Luma, tx: &mut Tx) {
    let Some(dialog) = export_mut(s) else {
        return;
    };
    let directory = dialog
        .output
        .parent()
        .filter(|folder| folder.is_dir())
        .map_or_else(
            || std::env::home_dir().unwrap_or_default(),
            Path::to_path_buf,
        );
    let file_name = dialog
        .output
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    let options = FileDialogOptions {
        title: "Export show".into(),
        directory: Some(directory),
        file_name,
        ..FileDialogOptions::default()
    };
    tx.save_file(options, |s: &mut Luma, chosen, _| {
        let path = match chosen {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(error) => return s.report_failure("Could not open the save dialog", error),
        };
        if let Some(dialog) = export_mut(s) {
            dialog.output = if path.extension().is_some() {
                path
            } else {
                path.with_extension("mp4")
            };
        }
    });
}

fn start(s: &mut Luma, _: &mut Tx) {
    let camera = s.stage.camera;
    let Some(dialog) = export_mut(s) else {
        return;
    };
    if dialog.is_running() {
        return;
    }
    let Some(camera) = camera else {
        dialog.phase = Phase::Setup {
            refused: Some("Open the stage to choose the camera, then try again"),
        };
        return;
    };
    if let Some(folder) = dialog.output.parent() {
        if let Err(error) = std::fs::create_dir_all(folder) {
            log::warn!("Could not create {}: {error}", folder.display());
            dialog.phase = Phase::Setup {
                refused: Some("Could not make the folder to save the video in"),
            };
            return;
        }
    }
    let spec = Recording {
        score_id: dialog.source.score_id.clone(),
        score: dialog.source.score.clone(),
        aim: Aim::Camera(camera),
        span: None,
        size: dialog.resolution.frame(),
        fps: FPS,
        people: luma_lib::recording::People::Setting,
        output: dialog.output.clone(),
    };
    let (report, updates) = watch::channel((0, 0));
    let cancel = Arc::new(AtomicBool::new(false));
    let recording = s
        .library
        .record(spec, Arc::clone(&cancel), move |progress| {
            report.send_replace((progress.frame, progress.total));
        });
    let Some(dialog) = export_mut(s) else {
        return;
    };
    dialog.phase = Phase::Running(Export {
        progress: (0, 0),
        started: Instant::now(),
        cancel: Arc::clone(&cancel),
    });
    s.shell.exporting_show = true;
    follow_progress(s, Arc::clone(&cancel), updates);
    s.spawn(recording, move |s, outcome, _| {
        let Some(dialog) = export_mut(s) else {
            return;
        };
        // A cancelled run, or one a newer Start replaced, reports nothing.
        if dialog.running_mut(&cancel).is_none() {
            return;
        }
        dialog.phase = match outcome {
            Ok(recorded) => Phase::Done {
                path: recorded.path,
            },
            Err(error) => {
                log::warn!("The show export stopped: {error}");
                Phase::Failed
            }
        };
        s.shell.exporting_show = false;
    });
}

fn follow_progress(s: &Luma, run: Arc<AtomicBool>, mut updates: watch::Receiver<(u64, u64)>) {
    s.spawn(
        async move {
            let open = updates.changed().await.is_ok();
            (open, updates)
        },
        move |s, (open, mut updates), _| {
            if !open {
                return;
            }
            let Some(export) = export_mut(s).and_then(|dialog| dialog.running_mut(&run)) else {
                return;
            };
            export.progress = *updates.borrow_and_update();
            follow_progress(s, run, updates);
        },
    );
}

/// Stop the render at the next frame. What was rendered stays a playable
/// file, as a stopped `luma-cli record` leaves it.
fn cancel(s: &mut Luma, _: &mut Tx) {
    if let Some(dialog) = export_mut(s) {
        dialog.phase = Phase::Setup { refused: None };
    }
    s.shell.exporting_show = false;
}

fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0).round() as u64;
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn words(content: impl Into<String>, size: f32, alpha: f32) -> El {
    let content = content.into();
    text(content.clone())
        .font(fonts::sans(size, fonts::REGULAR))
        .color(glass::ink(alpha))
        .agent_node(Role::Text, content)
}

fn button(
    label: &'static str,
    key: &'static str,
    primary: bool,
    act: fn(&mut Luma, &mut Tx),
) -> El {
    let shape = if primary {
        float::btn_primary(label).key(key)
    } else {
        float::btn(label, key)
    };
    shape.on_press_tx(act).agent_node(Role::Button, label)
}

fn actions(buttons: Vec<El>) -> El {
    row().justify_end().gap(8.).children(buttons)
}

fn view(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(state) = &me(s).export else {
        return rune::el();
    };
    let heading = col()
        .gap(4.)
        .child(words("Export show", 15., 0.95))
        .child(words(state.source.track_name.clone(), 13., 0.6));
    let content = match &state.phase {
        Phase::Setup { refused } => setup(state, *refused),
        Phase::Running(export) => running(export),
        Phase::Done { path } => {
            let reveal = path.clone();
            col()
                .gap(16.)
                .child(words(format!("Saved to {}", path.display()), 13., 0.8))
                .child(actions(vec![
                    float::btn("Show in folder", "settings/show-export-reveal")
                        .on_press_tx(move |_: &mut Luma, tx| {
                            if let Err(error) = tx.reveal_path(&reveal) {
                                log::warn!("Could not show {}: {error}", reveal.display());
                            }
                        })
                        .agent_node(Role::Button, "Show in folder"),
                    button("Close", "settings/show-export-close", true, close),
                ]))
        }
        Phase::Failed => col()
            .gap(16.)
            .child(luma_ui::notice::line(
                "The export stopped before it finished",
            ))
            .child(actions(vec![button(
                "Close",
                "settings/show-export-close",
                true,
                close,
            )])),
    };
    let body = col()
        .w_full()
        .h_full()
        .justify_between()
        .padding(20.)
        .gap(16.)
        .child(heading)
        .child(content);
    morph::fixed_card("Export show dialog", MorphSize::new(WIDTH, HEIGHT), body)
}

fn setup(state: &ExportDialog, refused: Option<&'static str>) -> El {
    let mut sizes = float::segmented();
    for resolution in Resolution::ALL {
        let label = resolution.label();
        let chosen = resolution == state.resolution;
        sizes = sizes.child(
            float::segment(label, chosen, format!("settings/export-{label}"))
                .on_press(move |s: &mut Luma| set_resolution(s, resolution))
                .agent_node(Role::Toggle, label)
                .agent_focused(chosen),
        );
    }
    let (width, height) = state.resolution.frame();
    let output = state.output.display().to_string();
    let file = row()
        .items_center()
        .gap(8.)
        .w_full()
        .child(
            luma_ui::field()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(
                    text(output.clone())
                        .font(fonts::sans(12., fonts::REGULAR))
                        .color(glass::ink(0.8))
                        .truncate(),
                )
                .agent_node(Role::Text, output),
        )
        .child(button(
            "Choose…",
            "settings/show-export-choose",
            false,
            choose_file,
        ));
    let mut out = col()
        .gap(14.)
        .child(float::field_row(
            "Resolution",
            row()
                .items_center()
                .gap(10.)
                .child(sizes)
                .child(luma_ui::caption(format!("{width} × {height}"))),
        ))
        .child(float::field_row("File", file).items_stretch())
        .child(luma_ui::caption(format!(
            "{} at {} fps, from the stage's current view",
            clock(f64::from(state.source.duration)),
            FPS
        )));
    if let Some(refused) = refused {
        out = out.child(luma_ui::notice::line(refused));
    }
    out.child(actions(vec![
        button("Cancel", "settings/show-export-dismiss", false, close),
        button("Start", "settings/show-export-start", true, start),
    ]))
}

fn running(export: &Export) -> El {
    let (done, total) = export.progress;
    let elapsed = export.started.elapsed().as_secs_f64();
    let fraction = if total == 0 {
        0.0
    } else {
        done as f32 / total as f32
    };
    let fps = done as f64 / elapsed.max(1e-3);
    let left = if done == 0 {
        "—".to_string()
    } else {
        clock((total - done) as f64 / fps)
    };
    col()
        .gap(12.)
        .child(luma_ui::progress::bar(fraction))
        .child(words(format!("{done} / {total} frames"), 13., 0.8))
        .child(luma_ui::caption(format!(
            "{} elapsed · {fps:.0} fps · {left} left",
            clock(elapsed)
        )))
        .child(actions(vec![button(
            "Cancel",
            "settings/show-export-cancel",
            false,
            cancel,
        )]))
}

const WIDTH: f32 = 460.0;
const HEIGHT: f32 = 320.0;
