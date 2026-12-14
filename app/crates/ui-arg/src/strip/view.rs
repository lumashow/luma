use std::rc::Rc;

use luma_patterns::{Ease, Envelope};
use luma_ui_base::node::{AgentNode, Role};
use luma_ui_base::{Borders as _, fonts, glass, instant_paint, ladder, radius, rpx};
use luma_ui_float::float::{self, MenuVisibility};
use rune::{Color, Drag, El, Phase, PointerEvent, Shape, Tx, canvas_with, col, el, row, text};

use super::{Clock, MARKER_R, PAD_Y, PLOT_H, StripValue, curved, inner_x, shown};
use crate::color::{ColorArg, ColorArgEditor};
use crate::gradient::{Light, gradient_fill};
use crate::number::{DraftedNumber, format_value};
use crate::paint::{self, Rect};
use crate::preset_picker::{Thumb, luma_preset_picker};

const OUTSIDE_OPACITY: f32 = 0.35;
const INSET: f32 = 9.;
const NUMBER_INSET: f32 = 3.;
const COLOR_H: f32 = 40.;
/// The air around a number's 0–1 box, where Bézier handles and a curve
/// that overshoots stay visible and draggable.
const PAD_X: f32 = 10.;
/// How near a press must land to take a point, in points.
const REACH: f64 = 9.;
const STOP: f32 = 12.;
const TICK_H: f32 = 10.;
const PERCENT_W: f32 = 58.;
/// A scrub moves a point this many percent across per point of travel, and
/// its value a `SCRUB_SPAN`th of the scale.
const POSITION_STEP: f64 = 0.5;
const SCRUB_SPAN: f64 = 200.;
const VALUE_W: f32 = 76.;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Grab {
    Point(usize),
    Handle(usize, usize),
}

#[derive(Clone)]
enum ValueField {
    Number(DraftedNumber),
    Color(ColorArgEditor),
}

#[derive(Clone)]
pub struct CurveStrip {
    id: String,
    value: StripValue,
    selected: usize,
    grabbed: Option<Grab>,
    before_drag: Option<StripValue>,
    error: Option<String>,
    presets: Vec<(String, StripValue)>,
    presets_menu: MenuVisibility,
    scale: [f64; 2],
    unit: Option<&'static str>,
    position: DraftedNumber,
    value_field: ValueField,
}

impl CurveStrip {
    pub fn new(id: impl Into<String>, value: StripValue) -> Self {
        let id = id.into();
        let value = value.checked();
        let position =
            DraftedNumber::new(format!("{id} position"), 0., 0., 100., PERCENT_W).with_unit("%");
        let value_field = value_field(&id, &value, [0., 1.], None);
        let mut strip = Self {
            id,
            value,
            selected: 0,
            grabbed: None,
            before_drag: None,
            error: None,
            presets: Vec::new(),
            presets_menu: MenuVisibility::Closed,
            scale: [0., 1.],
            unit: None,
            position,
            value_field,
        };
        strip.sync_fields();
        strip
    }

    #[must_use]
    pub fn with_presets(mut self, presets: Vec<(String, StripValue)>) -> Self {
        self.presets = presets;
        self
    }

    /// What a number's 0–1 box means, for the value field: `low` at 0,
    /// `high` at 1.
    #[must_use]
    pub fn with_scale(mut self, scale: [f64; 2], unit: Option<&'static str>) -> Self {
        self.set_scale(scale, unit);
        self
    }

    pub fn set_scale(&mut self, scale: [f64; 2], unit: Option<&'static str>) {
        if self.scale != scale || self.unit != unit {
            self.scale = scale;
            self.unit = unit;
            self.value_field = value_field(&self.id, &self.value, scale, unit);
            self.sync_fields();
        }
    }

    pub fn value(&self) -> &StripValue {
        &self.value
    }

    pub fn set_value(&mut self, value: StripValue) {
        let kind_changed = self.value.is_color() != value.is_color()
            || matches!(self.value, StripValue::Gradient(_))
                != matches!(value, StripValue::Gradient(_));
        self.value = value.checked();
        if kind_changed {
            self.value_field = value_field(&self.id, &self.value, self.scale, self.unit);
        }
        self.selected = self.selected.min(self.value.len().saturating_sub(1));
        self.grabbed = None;
        self.before_drag = None;
        self.error = None;
        self.sync_fields();
    }

    fn distance(&self, a: [f64; 2], b: [f64; 2], size: [f32; 2]) -> f64 {
        let dx = (a[0] - b[0]) * f64::from(size[0]);
        if self.value.is_color() {
            // A stop spans the fill's height: only x counts.
            return dx.abs();
        }
        dx.hypot((a[1] - b[1]) * f64::from(size[1]))
    }

    fn segment(&self) -> Option<usize> {
        let n = self.value.len();
        (n >= 2 && self.value.eased()).then(|| self.selected.min(n - 2))
    }

    fn hit(&self, p: [f64; 2], size: [f32; 2]) -> Option<Grab> {
        if let (StripValue::Number(curve), Some(segment)) = (&self.value, self.segment())
            && curved(curve.ease(segment))
        {
            let c = curve.controls(segment);
            for h in [1, 2] {
                if self.distance(shown(c[h]), p, size) <= REACH {
                    return Some(Grab::Handle(segment, h));
                }
            }
        }
        (0..self.value.len())
            .filter_map(|i| {
                let d = self.distance(self.value.point(i), p, size);
                (d <= REACH).then_some((i, d))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| Grab::Point(i))
    }

    fn press(&mut self, p: [f64; 2], size: [f32; 2], clicks: u32) {
        self.before_drag = Some(self.value.clone());
        if let Some(hit) = self.hit(p, size) {
            self.grabbed = Some(hit);
            if let Grab::Point(i) = hit {
                self.select(i);
            }
        } else if clicks == 2 {
            if let Some(i) = self.add(p[0].clamp(0., 1.)) {
                self.grabbed = Some(Grab::Point(i));
            }
        } else {
            let at = self.value.segment_at(p[0].clamp(0., 1.));
            self.select(at);
        }
    }

    fn move_drag(&mut self, p: [f64; 2]) {
        let Some(grab) = self.grabbed else {
            return;
        };
        let x = p[0].clamp(0., 1.);
        let p = match grab {
            Grab::Point(_) => [x, p[1].clamp(0., 1.)],
            Grab::Handle(..) => shown([x, p[1]]),
        };
        let result = match (grab, &mut self.value) {
            (Grab::Point(i), StripValue::Number(curve)) => {
                let n = curve.points.len();
                let x = if i == 0 {
                    0.
                } else if i == n - 1 {
                    1.
                } else {
                    inner_x(curve, i, p[0])
                };
                curve.move_point(i, [x, p[1]]).map_err(|e| e.to_string())
            }
            (Grab::Handle(i, h), StripValue::Number(curve)) => {
                let mut c = curve.controls(i);
                c[h] = p;
                curve.set_handles(i, c[1], c[2]).map_err(|e| e.to_string())
            }
            (Grab::Point(i), value) => {
                value.move_x(i, p[0]);
                Ok(())
            }
            (Grab::Handle(..), _) => Ok(()),
        };
        self.error = result.err();
        self.sync_fields();
    }

    fn release(&mut self) -> Option<StripValue> {
        self.grabbed = None;
        self.before_drag
            .take()
            .filter(|old| *old != self.value)
            .map(|_| self.value.clone())
    }

    fn cancel(&mut self) {
        self.grabbed = None;
        if let Some(old) = self.before_drag.take() {
            self.value = old;
            self.sync_fields();
        }
    }

    fn changed(&mut self) -> StripValue {
        self.error = None;
        self.sync_fields();
        self.value.clone()
    }

    fn select(&mut self, index: usize) {
        self.selected = index.min(self.value.len().saturating_sub(1));
        self.sync_fields();
    }

    fn add(&mut self, x: f64) -> Option<usize> {
        match self.value.insert(x) {
            Ok(i) => {
                self.select(i);
                self.error = None;
                Some(i)
            }
            Err(e) => {
                self.error = Some(e);
                None
            }
        }
    }

    fn remove(&mut self, index: usize) -> Option<StripValue> {
        match self.value.remove(index) {
            Ok(()) => {
                self.selected = self.selected.min(self.value.len().saturating_sub(1));
                Some(self.changed())
            }
            Err(e) => {
                self.error = Some(e);
                None
            }
        }
    }

    fn set_ease(&mut self, ease: Ease) -> Option<StripValue> {
        let segment = self.segment()?;
        if self.value.ease(segment) == Some(ease) {
            return None;
        }
        match self.value.set_ease(segment, ease) {
            Ok(()) => Some(self.changed()),
            Err(e) => {
                self.error = Some(e);
                None
            }
        }
    }

    fn choose_curve(&mut self, curve: bool) -> Option<StripValue> {
        let segment = self.segment()?;
        let now = self.value.ease(segment).unwrap_or_default();
        if curved(now) == curve && now != Ease::Hold {
            return None;
        }
        self.set_ease(if curve {
            Ease::Bezier(Ease::Linear.handles().expect("a straight line has handles"))
        } else {
            Ease::Linear
        })
    }

    fn edit_selected(&mut self, edit: impl FnOnce(&mut StripValue, usize)) -> Option<StripValue> {
        if self.selected >= self.value.len() {
            return None;
        }
        let before = self.value.clone();
        edit(&mut self.value, self.selected);
        if self.value != before {
            Some(self.changed())
        } else {
            self.sync_fields();
            None
        }
    }

    fn sync_fields(&mut self) {
        if self.selected >= self.value.len() {
            return;
        }
        let [x, y] = self.value.point(self.selected);
        self.position.set_value((x * 1000.).round() / 10.);
        let color = self.value.color(self.selected);
        let alpha = matches!(self.value, StripValue::Gradient(_));
        match &mut self.value_field {
            ValueField::Number(field) => {
                let [low, high] = self.scale;
                field.set_value(low + y * (high - low));
            }
            ValueField::Color(editor) => {
                if let Some(c) = color {
                    editor.set_value(ColorArg::decode(c.rgb, 1.));
                    if alpha {
                        editor.set_opacity(c.a);
                    }
                }
            }
        }
    }

    pub fn view<S: 'static>(
        &self,
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut CurveStrip + 'static,
    ) -> StripView<'_, S> {
        StripView {
            strip: self,
            lens: Rc::new(lens),
            clock: None,
            heads: None,
            on_change: None,
            label: None,
        }
    }
}

fn value_field(
    id: &str,
    value: &StripValue,
    scale: [f64; 2],
    unit: Option<&'static str>,
) -> ValueField {
    if value.is_color() {
        let editor =
            ColorArgEditor::new(format!("{id} point"), ColorArg::decode([1.; 3], 1.)).rgb_only();
        let editor = if matches!(value, StripValue::Gradient(_)) {
            editor.with_opacity(1.)
        } else {
            editor
        };
        return ValueField::Color(editor);
    }
    let [low, high] = scale;
    let field = DraftedNumber::new(
        format!("{id} value"),
        low,
        low.min(high),
        low.max(high),
        VALUE_W,
    );
    ValueField::Number(match unit {
        Some(unit) => field.with_unit(unit),
        None => field,
    })
}

type Lens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut CurveStrip>;
type Changed<S> = Rc<dyn Fn(&mut S, StripValue, &mut Tx)>;

pub struct StripView<'a, S> {
    strip: &'a CurveStrip,
    lens: Lens<S>,
    clock: Option<Clock>,
    heads: Option<Rc<[f64]>>,
    on_change: Option<Changed<S>>,
    label: Option<String>,
}

fn plot_rect(color: bool, w: f32, h: f32) -> Rect {
    if color {
        [0., 0., w, h]
    } else {
        let (px, py) = (rpx(PAD_X), rpx(PAD_Y));
        [px, py, w - 2. * px, h - 2. * py]
    }
}

/// `[x, y]` in the box, 0–1 with y up. Outside the box it reads past 0 or
/// 1: the caller clamps.
fn position(rect: Rect, x: f32, y: f32) -> [f64; 2] {
    if rect[2] <= 0. || rect[3] <= 0. {
        return [0., 0.];
    }
    [
        f64::from((x - rect[0]) / rect[2]),
        f64::from(1. - (y - rect[1]) / rect[3]),
    ]
}

/// A layer over its parent's whole box, with `child`'s centre at `(x, y)`,
/// fractions of the box from its top-left.
fn place(x: f32, y: f32, child: El) -> El {
    col()
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .child(el().w_full().h_frac(y.clamp(0., 1.)))
        .child(
            row()
                .w_full()
                .h(0.)
                .child(el().h(0.).w_frac(x.clamp(0., 1.)))
                .child(el().size(0., 0.).child(child)),
        )
}

impl<S: 'static> StripView<'_, S> {
    pub fn over_time(mut self, clock: Option<Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// A place outside 0–1 is past an end of the curve.
    pub fn across_space(mut self, heads: Option<Rc<[f64]>>) -> Self {
        self.heads = heads;
        self
    }

    pub fn on_change(mut self, f: impl Fn(&mut S, StripValue, &mut Tx) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    /// Names the strip on the line its presets take, rather than over it.
    pub fn labelled(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    fn emitter(&self) -> impl Fn(&mut S, Option<StripValue>, &mut Tx) + Clone + 'static {
        let on_change = self.on_change.clone();
        move |s: &mut S, value: Option<StripValue>, tx: &mut Tx| {
            if let (Some(value), Some(f)) = (value, &on_change) {
                f(s, value, tx);
            }
        }
    }

    fn preset_chip(&self) -> Option<El> {
        let strip = self.strip;
        if strip.presets.is_empty() {
            return None;
        }
        let current = strip
            .presets
            .iter()
            .position(|(_, preset)| preset.close(&strip.value));
        let options: Vec<(String, Thumb)> = strip
            .presets
            .iter()
            .map(|(name, value)| (name.clone(), value.thumb()))
            .collect();
        let toggle = self.lens.clone();
        let (pick, emit) = (self.lens.clone(), self.emitter());
        Some(luma_preset_picker(
            format!("{}:presets", strip.id),
            &strip.value.thumb(),
            current,
            &options,
            false,
            strip.presets_menu,
            move |s: &mut S, _: &mut Tx| toggle(s).presets_menu.toggle(),
            move |s: &mut S, picked, tx| {
                let this = pick(s);
                this.presets_menu.close();
                let Some((_, value)) = picked.and_then(|at| this.presets.get(at)).cloned() else {
                    return;
                };
                this.value = value;
                this.selected = 0;
                let value = this.changed();
                emit(s, Some(value), tx);
            },
        ))
    }

    fn area(&self) -> El {
        let strip = self.strip;
        let id = &strip.id;
        let value = &strip.value;
        let color = value.is_color();
        let segment = strip.segment();
        let beats = self.clock.map(|clock| clock.beats);
        let painted = value.clone();
        let canvas = canvas_with(move |[w, h], _| {
            let rect = plot_rect(color, w, h);
            let mut shape = Shape::new();
            if let Some(beats) = beats {
                shape = paint::grid(shape, rect, beats, color);
            }
            let StripValue::Number(curve) = &painted else {
                return shape;
            };
            // The box's edge, exactly at 0 and 1: drawn under the curve, so
            // a curve along an edge reads over it.
            shape = paint::outline(shape, rect, glass::hairline(0.32));
            shape = paint::envelope(shape, rect, curve, rpx(1.5), ladder::foreground());
            if let Some(segment) = segment.filter(|segment| curved(curve.ease(*segment))) {
                let at = |p| paint::at(rect, shown(p));
                let c = curve.controls(segment);
                let ink = ladder::primary().alpha(0.6);
                shape = shape
                    .line(at(c[0]), at(c[1]), rpx(1.), rune::LineCap::Butt, ink)
                    .line(at(c[3]), at(c[2]), rpx(1.), rune::LineCap::Butt, ink);
            }
            shape
        })
        .absolute(0., 0.)
        .w_full()
        .h_full();

        let mut plot = el().absolute(0., 0.);
        plot = if color {
            plot.w_full().h_full()
        } else {
            plot.pin(
                Some(rpx(PAD_X)),
                Some(rpx(PAD_Y)),
                Some(rpx(PAD_X)),
                Some(rpx(PAD_Y)),
            )
        };
        for i in 0..value.len() {
            let p = value.point(i);
            let chosen = i == strip.selected;
            let marker = if color {
                let c = value.color(i).unwrap_or(Light::WHITE);
                el().size(rpx(STOP), rpx(STOP))
                    .absolute(-rpx(STOP) / 2., -rpx(STOP) / 2.)
                    .radius(rpx(3.))
                    .fill(Light { a: 1., ..c }.display())
                    .border_all(
                        if chosen { 2. } else { 1. },
                        if chosen {
                            ladder::foreground()
                        } else {
                            ladder::control_border()
                        },
                    )
                    .cursor(rune::Cursor::ResizeEw)
            } else {
                let r = rpx(MARKER_R);
                el().size(2. * r, 2. * r)
                    .absolute(-r, -r)
                    .radius(r)
                    .fill(ladder::foreground())
                    .border_all(
                        1.,
                        if chosen {
                            ladder::foreground()
                        } else {
                            glass::hairline(0.24)
                        },
                    )
            };
            plot = plot.child(place(
                p[0] as f32,
                (1. - p[1]) as f32,
                marker.agent_node(Role::Slider, format!("{id} point {}", i + 1)),
            ));
        }
        if let (StripValue::Number(curve), Some(segment)) = (value, segment)
            && curved(curve.ease(segment))
        {
            let c = curve.controls(segment);
            let r = rpx(MARKER_R);
            for h in [1, 2] {
                let p = shown(c[h]);
                let y = (1. - p[1]) as f32;
                // `place` keeps a fraction inside its parent; a handle may sit
                // in the air above or below the box.
                let over = (y - y.clamp(0., 1.)) * rpx(PLOT_H);
                plot = plot.child(place(
                    p[0] as f32,
                    y,
                    el().size(2. * r, 2. * r)
                        .absolute(-r, -r + over)
                        .radius(r)
                        .fill(ladder::primary())
                        .border_all(1., glass::hairline(0.24))
                        .agent_node(
                            Role::Slider,
                            format!("{id} segment {} handle {h}", segment + 1),
                        ),
                ));
            }
        }
        if let Some(beats) = beats {
            plot = plot.child(el().absolute(0., 0.).size(0., 0.).agent_node(
                Role::Text,
                format!("{id} beat grid = {}", format_value(beats)),
            ));
        }
        if let Some(phase) = self.clock.and_then(|clock| clock.phase) {
            plot = plot.child(
                row()
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .child(el().h_full().w_frac(phase.clamp(0., 1.) as f32))
                    .child(
                        el().w(0.).h_full().child(
                            el().absolute(-rpx(0.75), 0.)
                                .w(rpx(1.5))
                                .h_full()
                                .fill(ladder::accent())
                                .agent_node(Role::Text, format!("{id} playhead")),
                        ),
                    ),
            );
        }
        let plot = plot.agent_node(Role::Card, format!("{id} strip"));

        let mut area = el().key(format!("{id}:area")).w_full().h(rpx(if color {
            COLOR_H
        } else {
            PLOT_H + 2. * PAD_Y
        }));
        if color {
            area = area.child(
                el().absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .radius(rpx(radius::CAP))
                    .border_all(1., glass::hairline(0.10))
                    .fill(Color::BLACK)
                    .clip_rounded(rpx(radius::CAP))
                    .child(value.fill()),
            );
        }
        let lens = self.lens.clone();
        let emit = self.emitter();
        let drag = move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            let this = lens(s);
            let rect = plot_rect(this.value.is_color(), d.w, d.h);
            let p = position(rect, d.x, d.y);
            match d.phase {
                Phase::Down => this.press(p, [rect[2], rect[3]], d.clicks),
                Phase::Move => this.move_drag(p),
                Phase::Up if d.cancelled() => this.cancel(),
                Phase::Up => {
                    let value = this.release();
                    emit(s, value, tx);
                }
            }
        };
        let lens = self.lens.clone();
        let emit = self.emitter();
        let remove = move |s: &mut S, e: PointerEvent, tx: &mut Tx| {
            let this = lens(s);
            let rect = plot_rect(this.value.is_color(), e.w, e.h);
            let p = position(rect, e.x, e.y);
            if let Some(Grab::Point(i)) = this.hit(p, [rect[2], rect[3]]) {
                let value = this.remove(i);
                emit(s, value, tx);
            }
        };
        area.child(canvas)
            .child(plot)
            .on_drag(drag)
            .on_secondary_press_local(remove)
    }

    fn ticks(&self, heads: &[f64]) -> El {
        let strip = self.strip;
        let color = strip.value.is_color();
        // Under a number, the ticks span its box, not its air.
        let mut span = el().w_full().h_full();
        for (i, &x) in heads.iter().enumerate() {
            // A head past either end reads the curve's end value: it sits at
            // that end, faint.
            let at = x.clamp(0., 1.);
            let c = strip.value.head_color(at);
            let tick = el()
                .absolute(-rpx(2.), 0.)
                .w(rpx(4.))
                .h(rpx(TICK_H))
                .radius(rpx(1.))
                .border_all(1., glass::hairline(0.24))
                .fill(c.display())
                .opacity(if at == x { 1. } else { OUTSIDE_OPACITY })
                .agent_node(Role::Text, format!("{} head {}", strip.id, i + 1));
            span = span.child(place(at as f32, 0., tick));
        }
        let ticks = el().w_full().h(rpx(TICK_H));
        if color { ticks } else { ticks.px(rpx(PAD_X)) }.child(span)
    }

    fn point_row(&self) -> El {
        let strip = self.strip;
        let rows = col().w_full().gap(rpx(6.));
        if strip.value.len() == 0 {
            return rows;
        }
        let (lens, emit) = (self.lens.clone(), self.emitter());
        let field_lens = self.lens.clone();
        let position = strip
            .position
            .view(move |s: &mut S| &mut field_lens(s).position)
            .labelled("Position", POSITION_STEP)
            .on_commit(move |s: &mut S, at: f64, tx| {
                let value = lens(s).edit_selected(|value, i| value.move_x(i, at / 100.));
                emit(s, value, tx);
            })
            .build();
        let value = match &strip.value_field {
            ValueField::Number(field) => {
                let (lens, emit) = (self.lens.clone(), self.emitter());
                let field_lens = self.lens.clone();
                let [low, high] = strip.scale;
                let built = field
                    .view(move |s: &mut S| match &mut field_lens(s).value_field {
                        ValueField::Number(field) => field,
                        ValueField::Color(_) => {
                            unreachable!("the strip's value field matches its value")
                        }
                    })
                    .labelled("Value", (high - low).abs() / SCRUB_SPAN)
                    .on_commit(move |s: &mut S, n: f64, tx| {
                        let this = lens(s);
                        let [low, high] = this.scale;
                        let y = if high == low {
                            0.
                        } else {
                            ((n - low) / (high - low)).clamp(0., 1.)
                        };
                        let value = this.edit_selected(|value, i| {
                            if let StripValue::Number(curve) = value {
                                let x = curve.points[i].x;
                                let _ = curve.move_point(i, [x, y]);
                            }
                        });
                        emit(s, value, tx);
                    })
                    .build();
                share(built)
            }
            ValueField::Color(editor) => {
                let (lens, emit) = (self.lens.clone(), self.emitter());
                let (alpha_lens, alpha_emit) = (self.lens.clone(), self.emitter());
                let editor_lens = self.lens.clone();
                editor
                    .view(move |s: &mut S| match &mut editor_lens(s).value_field {
                        ValueField::Color(editor) => editor,
                        ValueField::Number(_) => {
                            unreachable!("the strip's value field matches its value")
                        }
                    })
                    .on_change(move |s: &mut S, color: ColorArg, tx| {
                        let value = lens(s).edit_selected(|value, i| {
                            let a = value.color(i).map_or(1., |c| c.a);
                            value.set_color(i, Light { rgb: color.rgb, a });
                        });
                        emit(s, value, tx);
                    })
                    .on_opacity(move |s: &mut S, a: f32, tx| {
                        let value = alpha_lens(s).edit_selected(|value, i| {
                            if let Some(c) = value.color(i) {
                                value.set_color(i, Light { a, ..c });
                            }
                        });
                        alpha_emit(s, value, tx);
                    })
                    .build()
            }
        };
        // The point's fields share a row; how its segment eases sits under
        // them.
        let mut out = rows.child(
            row()
                .w_full()
                .items_center()
                .gap(rpx(6.))
                .child(share(position))
                .child(value),
        );
        if let Some(segment) = strip.segment() {
            let now = strip.value.ease(segment).unwrap_or_default();
            let number = matches!(strip.value, StripValue::Number(_));
            let options: Vec<(&'static str, Ease, bool)> = if number {
                vec![
                    ("Straight", Ease::Linear, !curved(now)),
                    (
                        "Curve",
                        Ease::Bezier(Ease::Linear.handles().expect("handles")),
                        curved(now),
                    ),
                ]
            } else {
                vec![
                    ("Straight", Ease::Linear, now == Ease::Linear),
                    ("Smooth", Ease::EaseInOut, curved(now)),
                    ("Hold", Ease::Hold, now == Ease::Hold),
                ]
            };
            let mut segmented = float::segmented();
            for (label, ease, chosen) in options {
                let (lens, emit) = (self.lens.clone(), self.emitter());
                let key = format!("{}-{label}", strip.id);
                segmented = segmented.child(
                    float::segment(label, chosen, key)
                        .on_press_tx(move |s: &mut S, tx: &mut Tx| {
                            let this = lens(s);
                            let value = if number {
                                this.choose_curve(label == "Curve")
                            } else {
                                this.set_ease(ease)
                            };
                            emit(s, value, tx);
                        })
                        .agent_node(Role::Button, format!("{} {label}", strip.id)),
                );
            }
            out = out.child(segmented);
        }
        out
    }

    pub fn build(self) -> El {
        let strip = self.strip;
        let color = strip.value.is_color();
        let mut frame = col()
            .w_full()
            .gap(rpx(4.))
            .padding(rpx(if color { INSET } else { NUMBER_INSET }))
            .radius(rpx(radius::ROW))
            .border_all(1., glass::hairline(0.08))
            .fill(glass::ink(0.03))
            .child(self.area());
        if let Some(heads) = &self.heads {
            frame = frame.child(self.ticks(heads));
        }
        let mut out = instant_paint(col()).w_full().gap(rpx(6.));
        let chip = self.preset_chip();
        out = match (&self.label, chip) {
            (Some(label), chip) => out.child(
                row()
                    .w_full()
                    .h(rpx(luma_ui_base::CONTROL_HEIGHT))
                    .items_center()
                    .gap(rpx(8.))
                    .child(
                        text(label.clone())
                            .font(fonts::sans(rpx(12.), fonts::REGULAR))
                            .color(ladder::foreground_alpha(0.78))
                            .truncate(),
                    )
                    .children(chip.map(|chip| row().grow(1.).min_w(0.).child(chip))),
            ),
            (None, Some(chip)) => out.child(chip),
            (None, None) => out,
        };
        out = out.child(frame).child(self.point_row());
        // An empty strip says how to start one; points, once there, take a
        // drag, a double click adds one and a right click removes it.
        if strip.value.len() == 0 {
            out = out.child(
                text("No colors · double-click adds one")
                    .font(fonts::sans(rpx(11.), fonts::REGULAR))
                    .color(ladder::foreground_alpha(0.4)),
            );
        }
        if let Some(error) = &strip.error {
            out = out.child(luma_ui_base::notice::line(error.clone()));
        }
        out
    }
}

/// A labelled box shares its row with the other.
fn share(field: El) -> El {
    el().w(0.).grow(1.).child(field)
}

/// The air around a small plot's 0–1 box, where a handle or an overshoot
/// still shows.
const SMALL_PAD_X: f32 = 6.;
const SMALL_PAD_Y: f32 = 8.;

/// It takes no gestures; the host decides what a press on it does.
pub fn plot(value: &StripValue, height: f32) -> El {
    let frame = instant_paint(el())
        .w_full()
        .h(rpx(height))
        .radius(rpx(radius::ROW))
        .border_all(1., glass::hairline(0.08))
        .fill(glass::ink(0.03));
    let StripValue::Number(curve) = value else {
        return frame.padding(rpx(3.)).child(
            el().w_full()
                .h_full()
                .radius(rpx(radius::CAP))
                .fill(Color::BLACK)
                .clip_rounded(rpx(radius::CAP))
                .child(value.fill()),
        );
    };
    let curve: Envelope = curve.clone();
    frame.child(
        canvas_with(move |[w, h], _| {
            let (px, py) = (rpx(SMALL_PAD_X), rpx(SMALL_PAD_Y));
            let rect = [px, py, w - 2. * px, h - 2. * py];
            let shape = paint::outline(Shape::new(), rect, glass::hairline(0.32));
            paint::envelope(shape, rect, &curve, rpx(1.5), ladder::foreground())
        })
        .w_full()
        .h_full(),
    )
}

impl StripValue {
    fn fill(&self) -> El {
        match self {
            Self::Number(_) => el(),
            Self::Gradient(gradient) => gradient_fill(gradient, rpx(radius::CAP)),
        }
    }
}
