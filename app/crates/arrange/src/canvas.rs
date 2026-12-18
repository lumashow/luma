use luma_core::Luma;
use luma_core::workspace::Target;
use luma_ui::node::{AgentNode as _, NodeFlags, Role, paint_node};
use luma_ui::{fonts, ladder, paint as text};
use rune::{Color, Cursor, Cx, El, Shape, Tx, canvas_with, canvas_with_live, col, el, memo};

use crate::editor::Editor;
use crate::input::{Edge, Gesture};
use crate::layout::{
    CLIP_HEADER, HANDLE, HEADER_HEIGHT, LABEL_SIZE, Layout, TRACK_AREA_Y, View, WAVEFORM_HEIGHT,
};
use crate::paint::{self, Scene, bar_labels, clip_box, time_labels};

const KEY: &str = "arrange/canvas";

impl Editor {
    pub(crate) fn redraw(&self) -> bool {
        let view = self.view;
        {
            let mut scene = self.surface.scene.borrow_mut();
            scene.view = view;
            scene.playhead = self.transport.position;
        }
        let layout = self.layout();
        self.surface
            .lanes
            .set([-view.scroll, layout.start - TRACK_AREA_Y]);
        self.surface.ruler.set([-view.scroll, 0.]);
        self.surface
            .playhead
            .set([view.x_of(f64::from(self.transport.position)), 0.]);
        let (left, _) = crate::minimap::lens(
            self.visible(),
            f64::from(self.transport.duration),
            self.width(),
        );
        self.surface.minimap_lens.set([left, 0.]);
        self.surface.canvas.bump();
        let (from, to) = self.surface.built.get();
        view.scroll < from || view.scroll + self.width() > to
    }
}

pub(crate) fn live_view(s: &mut Luma, target: &Target, tx: &mut Tx, f: impl FnOnce(&mut Editor)) {
    let Some(editor) = crate::editor_mut(s, target) else {
        return;
    };
    f(editor);
    if editor.redraw() {
        editor.rev += 1;
    } else {
        tx.live_only();
    }
}

pub(crate) fn empty() -> El {
    luma_ui::plate("No score is open", ladder::muted_foreground())
}

pub(crate) fn screen(s: &Luma, editor: &Editor, cx: &mut Cx<Luma>) -> El {
    // Only a track that could not be opened takes the screen: there is nothing
    // behind it to show. A write that came back refused leaves a perfectly
    // good timeline on screen and says so in the status bar.
    let body = match (editor.load_failed, editor.waveform.is_some()) {
        (true, false) => luma_ui::plate("Could not open this track", ladder::muted_foreground())
            .key("arrange/failed"),
        (false, false) => {
            luma_ui::plate("Loading track…", ladder::muted_foreground()).key("arrange/loading")
        }
        (_, true) => timeline(editor, cx),
    };
    // A float's point is in its parent's space, and only the window's root is
    // the window.
    for float in crate::timeline_menu::view(editor)
        .into_iter()
        .chain(crate::comment::popup(s, editor))
    {
        luma_ui::float::mount(float);
    }
    col()
        .key(luma_core::keymap::context::TRACK_EDITOR)
        .focusable(true)
        .no_focus_ring()
        .grow(1.)
        .w_full()
        .h_full()
        .min_h(0.)
        .child(crate::toolbar::bar(s, editor))
        .children(crate::grid_edit::strip(editor))
        .child(body)
}

fn timeline(editor: &Editor, cx: &mut Cx<Luma>) -> El {
    let size = cx.layout_size(KEY).unwrap_or([0., 0.]);
    editor.size.set(size);
    let version = (
        editor.score.id.as_str(),
        editor.rev,
        size[0].to_bits(),
        size[1].to_bits(),
    );
    memo("arrange/timeline", version, || {
        let scene = build_scene(editor);
        *editor.surface.scene.borrow_mut() = scene;
        let shared = editor.surface.scene.clone();
        col()
            .grow(1.)
            .shrink()
            .min_h(0.)
            .w_full()
            .child(crate::minimap::element(editor, shared))
            .child(canvas(editor, size))
    })
}

fn build_scene(editor: &Editor) -> Scene {
    Scene {
        clips: editor.clips.clone(),
        pictured: editor
            .clips
            .iter()
            .filter(|clip| editor.previews.contains_key(&clip.id))
            .map(|clip| clip.id.clone())
            .collect(),
        peaks: editor.peaks.clone(),
        gpu: editor.gpu.is_some(),
        beats: editor.beats.clone(),
        adjusting: editor.adjusting_grid(),
        view: editor.view,
        selected: editor.selected.clone(),
        cursor: editor.cursor,
        audition: editor.audition.clone(),
        loop_region: editor.loop_region,
        menu: editor.menu,
        duration: f64::from(editor.transport.duration),
        playhead: editor.transport.position,
    }
}

fn cursor(editor: &Editor) -> Cursor {
    match &editor.gesture {
        Some(Gesture::Alpha { grab, .. }) => grab.part.cursor(true),
        Some(Gesture::Pan { .. }) => Cursor::Grabbing,
        Some(Gesture::Grid { .. }) => Cursor::ResizeEw,
        Some(_) => Cursor::Default,
        // While the grid is being adjusted, a press anywhere slides it.
        None if editor.adjusting_grid() => Cursor::ResizeEw,
        None => editor
            .alpha_hover
            .map_or(Cursor::Default, |part| part.cursor(false)),
    }
}

fn in_block(view: View, layout: Layout, [x, y, w, h]: [f32; 4]) -> [f32; 4] {
    [x + view.scroll, y - layout.start, w, h]
}

fn ink(on: Color) -> Color {
    let [r, g, b, _] = luma_ui::color::to_srgb(on);
    if 0.299 * r + 0.587 * g + 0.114 * b > 0.5 {
        luma_ui::color::rgb(0x000000)
    } else {
        luma_ui::color::rgb(0xffffff)
    }
}

fn canvas(editor: &Editor, [width, height]: [f32; 2]) -> El {
    let view = editor.view;
    let layout = editor.layout();
    // The span, in content pixels, the elements are built for.
    let built = (view.scroll - width, view.scroll + 2. * width);
    editor.surface.built.set(built);
    let span = (
        f64::from(built.0.max(0.) / view.zoom),
        f64::from(built.1 / view.zoom),
    );
    let lanes_height = (height - TRACK_AREA_Y).max(0.);
    editor.redraw();

    let mut pictures = el().absolute(0., 0.).live_offset(&editor.surface.lanes);
    let mut words = el().absolute(0., 0.).live_offset(&editor.surface.lanes);
    // Each lane as a row, so the empty space between clips is addressable. A
    // press there is a real gesture (it sweeps a range), and a surface a
    // script cannot name is a gesture it cannot make.
    for lane in 0..layout.rows {
        words = words.child(paint_node(
            Role::Row,
            format!("Lane {lane}"),
            [view.scroll, lane as f32 * layout.lane, width, layout.lane],
            NodeFlags::default(),
        ));
    }
    for clip in editor.clips.iter() {
        if clip.end < span.0 || clip.start > span.1 {
            continue;
        }
        let selected = editor.selected.contains(&clip.id);
        let drawn = clip_box(view, layout, clip);
        let [x, y, w, h] = in_block(view, layout, drawn);
        let [_, body_y, _, body_h] = paint::body([x, y, w, h]);
        if let Some(preview) = editor
            .previews
            .get(&clip.id)
            .filter(|preview| preview.shows([w, body_h]))
        {
            pictures = pictures.child(preview.element([w, body_h], selected).absolute(x, body_y));
            words = words.child(paint_node(
                Role::Card,
                format!("{} preview", clip.label),
                [x, body_y, w, body_h],
                NodeFlags::default(),
            ));
        }
        // Below this the label is a smudge, so the shape stays and the text
        // goes.
        if w > 30. {
            let color = ink(clip.color);
            let style = text::style(LABEL_SIZE, fonts::REGULAR);
            let top = 12. - LABEL_SIZE * text::ASCENT;
            let name_width = text::width(&clip.label, style);
            let mut label = el()
                .absolute(x + 8., y)
                .size(w - 16., CLIP_HEADER)
                .clip_rounded(0.)
                .child(text::line([1., top], clip.label.to_string(), style, color));
            if !clip.summary.is_empty() && clip.summary != clip.label {
                label = label.child(text::line(
                    [1. + name_width, top],
                    format!(" · {}", clip.summary),
                    style,
                    color.alpha(0.55),
                ));
            }
            words = words.child(label);
        }
        // The *grabbable* extent, not the drawn one: only a clip's header
        // bar answers the pointer, so a node covering its whole lane would
        // send every scripted click into the inert body.
        let header = [x, y, w, CLIP_HEADER];
        words = words.child(paint_node(
            Role::Card,
            clip.label.to_string(),
            header,
            NodeFlags::default(),
        ));
        for node in crate::fades::nodes([x, y, w, h], clip) {
            words = words.child(node);
        }
        for edge in [Edge::Start, Edge::End] {
            let left = match edge {
                Edge::Start => x,
                Edge::End => x + w - HANDLE,
            };
            words = words.child(paint_node(
                Role::Slider,
                format!("{} {}", clip.label, edge.suffix()),
                [left, y, HANDLE, CLIP_HEADER],
                NodeFlags::default(),
            ));
        }
    }
    // The cursor is a control in the sense that matters here: it is where
    // the next edit lands, and nothing else on the canvas reports it.
    if let Some(cursor) = editor.cursor.filter(|cursor| !cursor.audio) {
        let (min_row, max_row) = cursor.rows();
        let (from, to) = cursor.span().unwrap_or((cursor.start, cursor.start));
        let left = from as f32 * view.zoom;
        words = words.child(paint_node(
            Role::Slider,
            "Cursor",
            [
                left,
                min_row as f32 * layout.lane,
                (to as f32 * view.zoom - left).max(2.),
                (max_row - min_row + 1) as f32 * layout.lane,
            ],
            NodeFlags::default(),
        ));
    }

    let mut ruler = el().absolute(0., 0.).live_offset(&editor.surface.ruler);
    let muted = ladder::muted_foreground();
    let style = text::style(LABEL_SIZE, fonts::REGULAR);
    match editor.beats.as_deref() {
        Some(beats) => {
            for label in bar_labels(beats, view.zoom, span.0, span.1) {
                let x = (label.time * f64::from(view.zoom)) as f32;
                ruler = ruler.child(text::line(
                    [x + 5., HEADER_HEIGHT - 10. - LABEL_SIZE * text::ASCENT],
                    label.number.to_string(),
                    style,
                    muted.alpha(muted.a * label.alpha),
                ));
            }
        }
        None => {
            for (time, words) in time_labels(view.zoom, span.0, span.1) {
                let x = (time * f64::from(view.zoom)) as f32;
                ruler = ruler.child(text::line(
                    [x + 3., HEADER_HEIGHT - 12. - LABEL_SIZE * text::ASCENT],
                    words,
                    style,
                    muted,
                ));
            }
        }
    }

    let under = editor.surface.scene.clone();
    let over = editor.surface.scene.clone();
    let rev = &editor.surface.canvas;
    el().key(KEY)
        .grow(1.)
        .shrink()
        .min_h(0.)
        .w_full()
        .clip_rounded(0.)
        .cursor(cursor(editor))
        .on_drag(crate::input::drag)
        .pointer_buttons([rune::PointerButton::Primary, rune::PointerButton::Middle])
        .on_wheel(crate::navigation::wheel)
        .on_magnify(|s: &mut Luma, event: rune::MagnifyEvent, tx| {
            crate::navigation::magnify(s, event.x, event.delta, tx)
        })
        .on_secondary_press_local(crate::timeline_menu::open)
        .on_pointer_move_local(|s: &mut Luma, event: rune::PointerEvent, tx| {
            crate::input::hover(s, [event.x, event.y], tx)
        })
        .child(
            canvas_with_live(rev, move |size, _, shape| {
                paint::under(&under.borrow(), size, shape)
            })
            .absolute(0., 0.)
            .size(width, height),
        )
        .children(editor.gpu.as_ref().map(|gpu| {
            gpu.timeline(editor.surface.scene.clone())
                .absolute(0., HEADER_HEIGHT)
                .size(width, WAVEFORM_HEIGHT)
        }))
        .child(
            el().absolute(0., TRACK_AREA_Y)
                .size(width, lanes_height)
                .clip_rounded(0.)
                .child(pictures),
        )
        .child(
            canvas_with_live(rev, move |size, _, shape| {
                paint::over(&over.borrow(), size, shape)
            })
            .absolute(0., 0.)
            .size(width, height),
        )
        .child(
            el().absolute(0., TRACK_AREA_Y)
                .size(width, lanes_height)
                .clip_rounded(0.)
                .child(words),
        )
        .child(
            el().absolute(0., 0.)
                .size(width, HEADER_HEIGHT)
                .clip_rounded(0.)
                .child(ruler),
        )
        // Two surfaces, not one: the ruler scrubs and the waveform clears the
        // selection, so a script that means to move the playhead has
        // somewhere to press that is not the waveform.
        .child(paint_node(
            Role::Card,
            "Ruler",
            [0., 0., width, HEADER_HEIGHT],
            NodeFlags::default(),
        ))
        .child(paint_node(
            Role::Card,
            "Waveform",
            [0., HEADER_HEIGHT, width, WAVEFORM_HEIGHT],
            NodeFlags::default(),
        ))
        .children(editor.cursor.filter(|cursor| cursor.audio).map(|cursor| {
            let (from, to) = cursor.span().unwrap_or((cursor.start, cursor.start));
            let left = view.x_of(from);
            paint_node(
                Role::Slider,
                "Cursor",
                [
                    left,
                    HEADER_HEIGHT,
                    (view.x_of(to) - left).max(2.),
                    WAVEFORM_HEIGHT,
                ],
                NodeFlags::default(),
            )
        }))
        .child(playhead(editor, height))
}

/// A slider is the closest thing in the closed role vocabulary to a mark
/// whose position along an axis *is* its value, which is what a script
/// watches to know where the transport got to.
fn playhead(editor: &Editor, height: f32) -> El {
    let color = ladder::playhead();
    el().absolute(0., 0.)
        .size(1., height)
        .live_offset(&editor.surface.playhead)
        .child(el().absolute(0., 0.).size(1., height).fill(color))
        .child(
            canvas_with(move |_, _| {
                Shape::default().fill(vec![[0., 0.], [12., 0.], [6., 8.]], color)
            })
            .absolute(-5.5, 0.)
            .size(12., 8.),
        )
        .agent_node(Role::Slider, "Playhead")
}
