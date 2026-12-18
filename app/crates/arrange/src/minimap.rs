use std::cell::RefCell;
use std::rc::Rc;

use luma_arrange_doc::Clip;
use luma_core::Luma;
use luma_ui::ladder;
use luma_ui::node::{NodeFlags, Role, paint_node};
use rune::{Drag as Pointer, El, Phase, Shape, Tx, canvas_with_live, el};

use crate::editor::Editor;
use crate::layout::View;
use crate::paint::{Pen, Scene, fade, loop_band};

pub(crate) const HEIGHT: f32 = 40.;
/// The band of clips, in the padding under the track's shape: its height, and
/// the row under it that the lens's border takes.
const BAND: f32 = 3.;
const BAND_GAP: f32 = 1.;
const HANDLE: f32 = 6.;

#[derive(Clone, Copy)]
pub(crate) enum Drag {
    Pan { offset: f64 },
    Start { end: f64, offset: f64 },
    End { start: f64, offset: f64 },
}

impl Editor {
    fn minimap_time(&self, x: f32) -> f64 {
        f64::from(x / self.width().max(1.)) * f64::from(self.transport.duration)
    }

    fn minimap_press(&mut self, x: f32) {
        self.zoom_motion = None;
        let duration = f64::from(self.transport.duration);
        if duration <= 0. {
            return;
        }
        let time = self.minimap_time(x).clamp(0., duration);
        let (start, end) = self.visible();
        let end = end.min(duration);
        let handle = (duration * f64::from(HANDLE / self.width().max(1.))).min((end - start) / 3.);
        self.minimap_drag = Some(if (time - start).abs().min((time - end).abs()) <= handle {
            if (time - start).abs() < (time - end).abs() {
                Drag::Start {
                    end,
                    offset: time - start,
                }
            } else {
                Drag::End {
                    start,
                    offset: time - end,
                }
            }
        } else if time >= start && time <= end {
            Drag::Pan {
                offset: time - start,
            }
        } else {
            Drag::Pan {
                offset: (end - start) / 2.,
            }
        });
        self.follow = false;
        self.anchor = None;
        self.minimap_move(x);
    }

    fn minimap_move(&mut self, x: f32) {
        let Some(drag) = self.minimap_drag else {
            return;
        };
        let duration = f64::from(self.transport.duration);
        let time = self.minimap_time(x).clamp(0., duration);
        let width = self.width();
        let minimum = f64::from(width / View::MAX_ZOOM);
        let floor = self.min_zoom();
        let maximum = f64::from(width / floor).min(duration);
        let start = match drag {
            Drag::Pan { offset } => time - offset,
            Drag::Start { end, offset } => {
                let span = (end - (time - offset)).clamp(minimum.min(end), maximum.min(end));
                self.view.zoom =
                    (width / span.max(f64::EPSILON) as f32).clamp(floor, View::MAX_ZOOM);
                end - f64::from(width / self.view.zoom)
            }
            Drag::End { start, offset } => {
                let available = (duration - start).max(f64::EPSILON);
                let span =
                    (time - offset - start).clamp(minimum.min(available), maximum.min(available));
                self.view.zoom =
                    (width / span.max(f64::EPSILON) as f32).clamp(floor, View::MAX_ZOOM);
                start
            }
        };
        self.set_scroll(start as f32 * self.view.zoom);
    }
}

pub(crate) fn lens((start, end): (f64, f64), duration: f64, width: f32) -> (f32, f32) {
    if duration <= 0. {
        return (0., width);
    }
    (
        (start / duration).clamp(0., 1.) as f32 * width,
        (end / duration).clamp(0., 1.) as f32 * width,
    )
}

fn paint(scene: &Scene, [width, _]: [f32; 2], shape: Shape) -> Shape {
    let mut pen = Pen {
        shape,
        band: [0., 0., width, HEIGHT],
    };
    let duration = scene.duration;
    if let Some(peaks) = scene.peaks.as_ref().filter(|_| !scene.gpu) {
        peaks.paint(
            &mut pen,
            [0., 0., width, HEIGHT],
            crate::waveform::Span::Track,
            [ladder::waveform_overview(); 3],
        );
    }
    let (left, right) = lens(scene.view.visible(width), duration, width);
    // Clips are in layer order, so where two share a moment the one that
    // plays over the other shows.
    if duration > 0. {
        let mut drawn: Vec<&Clip> = scene.clips.iter().collect();
        drawn.sort_by_key(|clip| clip.z);
        for clip in drawn {
            let x = (clip.start / duration) as f32 * width;
            pen.rect(
                [
                    x,
                    HEIGHT - BAND - BAND_GAP,
                    (((clip.end - clip.start) / duration) as f32 * width).max(1.),
                    BAND,
                ],
                clip.color,
            );
        }
    }
    pen.rect([0., 0., left, HEIGHT], fade(ladder::background(), 0.55));
    pen.rect(
        [right, 0., width - right, HEIGHT],
        fade(ladder::background(), 0.55),
    );
    pen.rect(
        [left, 0., right - left, HEIGHT],
        fade(ladder::foreground(), 0.08),
    );
    if duration > 0. {
        if let Some((start, end)) = scene.loop_region {
            let x = (start / duration) as f32 * width;
            pen.rect(
                [x, 0., ((end - start) / duration) as f32 * width, HEIGHT],
                fade(loop_band(), 0.25),
            );
        }
        pen.rect(
            [scene.playhead / duration as f32 * width, 0., 1., HEIGHT],
            ladder::playhead(),
        );
    }
    let color = ladder::primary();
    pen.rect([left, 0., right - left, 1.], color);
    pen.rect([left, HEIGHT - 1., right - left, 1.], color);
    pen.rect([left, 0., 2., HEIGHT], color);
    pen.rect([(right - 2.).max(left), 0., 2., HEIGHT], color);
    pen.shape
}

/// The lens's nodes ride the surface's `minimap_lens` offset, so a scroll
/// moves them without a build.
pub(crate) fn element(editor: &Editor, scene: Rc<RefCell<Scene>>) -> El {
    let width = editor.width();
    let (left, right) = lens(
        editor.visible(),
        f64::from(editor.transport.duration),
        width,
    );
    let span = right - left;
    let handle = HANDLE.min(span / 2.);
    editor.surface.minimap_lens.set([left, 0.]);
    el().key("arrange/minimap")
        .h(HEIGHT)
        .w_full()
        .clip_rounded(0.)
        .cursor(if editor.minimap_drag.is_some() {
            rune::Cursor::Grabbing
        } else {
            rune::Cursor::Grab
        })
        .on_drag(drag)
        .children(editor.gpu.as_ref().map(|gpu| {
            gpu.minimap(scene.clone())
                .absolute(0., 0.)
                .size(width, HEIGHT)
        }))
        .child(
            canvas_with_live(&editor.surface.canvas, move |size, _, shape| {
                paint(&scene.borrow(), size, shape)
            })
            .absolute(0., 0.)
            .size(width, HEIGHT),
        )
        .child(paint_node(
            Role::Slider,
            "Timeline minimap",
            [0., 0., width, HEIGHT],
            NodeFlags::default(),
        ))
        .child(
            el().absolute(0., 0.)
                .size(width, HEIGHT)
                .live_offset(&editor.surface.minimap_lens)
                .child(paint_node(
                    Role::Slider,
                    "Minimap viewport",
                    [0., 0., span, HEIGHT],
                    NodeFlags::default(),
                ))
                .child(paint_node(
                    Role::Slider,
                    "Minimap start",
                    [0., 0., handle, HEIGHT],
                    NodeFlags::default(),
                ))
                .child(paint_node(
                    Role::Slider,
                    "Minimap end",
                    [span - handle, 0., handle, HEIGHT],
                    NodeFlags::default(),
                )),
        )
}

fn drag(s: &mut Luma, pointer: &mut Pointer, tx: &mut Tx) {
    let Some(target) = crate::active_target(s) else {
        return;
    };
    let x = pointer.x;
    match pointer.phase {
        Phase::Down => {
            crate::edit_tab(s, &target, |editor| editor.minimap_press(x));
        }
        Phase::Move => {
            let pans = matches!(
                crate::editor(s, &target).and_then(|editor| editor.minimap_drag),
                Some(Drag::Pan { .. })
            );
            if pans {
                crate::live_view(s, &target, tx, |editor| editor.minimap_move(x));
            } else {
                crate::edit_tab(s, &target, |editor| editor.minimap_move(x));
            }
        }
        Phase::Up => {
            crate::edit_tab(s, &target, |editor| editor.minimap_drag = None);
        }
    }
}
