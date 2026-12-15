use std::rc::Rc;

use luma_ui_base::node::{AgentNode, NodeFlags, Role};
use luma_ui_base::{fonts, glass, ladder, radius, rpx};
use luma_ui_text::TextInput;
use luma_ui_text::text_input::Event;
use rune::{Cursor, Drag, El, Phase, Tx, el, text};

use super::{DECIMALS, DraftValue};

#[derive(Clone)]
pub struct DraftedNumber<T: DraftValue = f64> {
    /// Names the field's automation node, so two number cells in one strip
    /// stay tellable apart.
    id: String,
    input: TextInput,
    value: T,
    min: T,
    max: T,
    width: f32,
    unit: Option<&'static str>,
    decimals: usize,
    fractions: bool,
    snap: Option<Rc<dyn Fn(T) -> T>>,
    /// Where a scrub started, while one runs.
    scrub_from: Option<T>,
}

impl<T: DraftValue> DraftedNumber<T> {
    pub fn new(id: impl Into<String>, value: T, min: T, max: T, width: f32) -> Self {
        let value = value.clamp_value(min, max);
        let mut input = TextInput::search("");
        input.set_text(value.show(DECIMALS));
        Self {
            id: id.into(),
            input,
            value,
            min,
            max,
            width,
            unit: None,
            decimals: DECIMALS,
            fractions: false,
            snap: None,
            scrub_from: None,
        }
    }

    #[must_use]
    pub fn with_text_size(mut self, size: f32) -> Self {
        self.input.set_text_size(size);
        self
    }

    #[must_use]
    pub fn with_decimals(mut self, decimals: usize) -> Self {
        self.decimals = decimals;
        self.input.set_text(self.shown());
        self
    }

    #[must_use]
    pub fn with_unit(mut self, unit: &'static str) -> Self {
        self.unit = Some(unit);
        self.fractions = unit == "beats";
        self.input.set_text(self.shown());
        self
    }

    #[must_use]
    pub fn with_snap(mut self, snap: impl Fn(T) -> T + 'static) -> Self {
        self.snap = Some(Rc::new(snap));
        self
    }

    fn shown(&self) -> String {
        if self.fractions {
            self.value
                .fraction(self.decimals)
                .unwrap_or_else(|| self.value.show(self.decimals))
        } else {
            self.value.show(self.decimals)
        }
    }

    #[must_use]
    pub fn value(&self) -> T {
        self.value
    }

    #[must_use]
    pub fn is_focused(&self) -> bool {
        self.input.is_focused()
    }

    #[must_use]
    pub fn text(&self) -> &str {
        self.input.text()
    }

    /// The host is asserting the value moved under the field, and a draft over
    /// a stale value is the worse thing to keep.
    pub fn set_value(&mut self, value: T) {
        self.value = value.clamp_value(self.min, self.max);
        let text = self.shown();
        if self.input.text() != text {
            self.input.set_text(text);
        }
    }

    /// A rounded value left as it was keeps the exact value.
    fn commit(&mut self) -> Option<T> {
        let draft = self.input.text().to_string();
        if draft == self.shown() {
            return None;
        }
        let parsed = T::parse(&draft, self.min, self.max)
            .map(|value| self.snap.as_ref().map_or(value, |snap| snap(value)));
        match parsed {
            Some(value) => {
                let changed = value != self.value;
                self.value = value;
                let text = self.shown();
                if draft != text {
                    self.input.set_text(text);
                }
                changed.then_some(value)
            }
            None => {
                self.revert();
                None
            }
        }
    }

    fn revert(&mut self) {
        let text = self.shown();
        self.input.set_text(text);
    }

    pub fn view<S: 'static>(
        &self,
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut DraftedNumber<T> + 'static,
    ) -> NumberField<'_, S, T> {
        NumberField {
            field: self,
            lens: Rc::new(lens),
            on_commit: None,
            label: None,
        }
    }
}

type Lens<S, T> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut DraftedNumber<T>>;
type Commit<S, T> = Rc<dyn Fn(&mut S, T, &mut Tx)>;

pub struct NumberField<'a, S, T: DraftValue> {
    field: &'a DraftedNumber<T>,
    lens: Lens<S, T>,
    on_commit: Option<Commit<S, T>>,
    label: Option<(String, f64)>,
}

/// The least room a labelled box leaves its value.
const VALUE_MIN_W: f32 = 28.;
/// Shift scrubs this much finer.
const FINE: f64 = 0.1;
/// A press on the label that travels less than this, in points, is a click.
const CLICK: f32 = 3.;

impl<S: 'static, T: DraftValue> NumberField<'_, S, T> {
    /// Enter-then-blur is one commit, not two.
    pub fn on_commit(mut self, f: impl Fn(&mut S, T, &mut Tx) + 'static) -> Self {
        self.on_commit = Some(Rc::new(f));
        self
    }

    /// The label sits inside the box at its left and the value at its right,
    /// as a node editor's fields have it. Dragging the box scrubs the value
    /// `step` per point (a tenth of that with Shift), committing as it goes;
    /// the value types as any field. The box fills its parent's width.
    pub fn labelled(mut self, label: impl Into<String>, step: f64) -> Self {
        self.label = Some((label.into(), step));
        self
    }

    pub fn build(self) -> El {
        self.build_at_width(None)
    }

    /// A right-aligned reading beside a separate label. Only show the field
    /// surface while pointing at or editing the number.
    pub fn inline(self, max_width: f32) -> El {
        self.build_at_width(Some(max_width))
    }

    fn build_at_width(self, inline: Option<f32>) -> El {
        let field = self.field;
        let reading = format!("{} = {}", field.id, field.input.text());
        // While there is a draft, Enter and Escape are the field's. A clean
        // field has nothing to submit or drop, so its escape still closes the
        // dialog it sits in.
        let drafting = field.input.text() != field.shown();
        let lens = self.lens.clone();
        let input_lens = self.lens.clone();
        let on_commit = self.on_commit.clone();
        let input = field
            .input
            .view(move |s: &mut S| &mut input_lens(s).input)
            .key(format!("{}:field", field.id))
            .draft(drafting)
            .on_event(move |s: &mut S, event, tx: &mut Tx| match event {
                Event::Blurred | Event::Submitted => {
                    if let Some(value) = lens(s).commit()
                        && let Some(f) = &on_commit
                    {
                        f(s, value, tx);
                    }
                }
                Event::Cancelled => lens(s).revert(),
                _ => {}
            })
            .build()
            .label(field.id.clone());
        let unit = match (field.unit, field.text()) {
            (Some("beats"), "1" | "-1") => Some("beat"),
            (Some("points"), "1") => Some("point"),
            (other, _) => other,
        };
        let unit_font = fonts::sans(rpx(11.), fonts::REGULAR);
        let width = inline.map_or_else(
            || rpx(field.width),
            |limit| {
                let digits = field.input.measured_text_width();
                let suffix = unit.map_or(0., |u| rune::text::advance(u, unit_font) + rpx(4.));
                // Reserve the caret and both insets. Long drafts scroll inside the input.
                (digits.ceil() + suffix + rpx(16.))
                    .max(rpx(32.))
                    .min(rpx(limit))
            },
        );
        let mut boxed = if inline.is_some() && !field.is_focused() {
            rune::row()
                .center_y()
                .h(luma_ui_base::CONTROL_HEIGHT)
                .px(rpx(6.))
                .radius(radius::ROW)
                .hover_fill(glass::glass_hover())
        } else if inline.is_some() {
            luma_ui_text::field().px(rpx(6.))
        } else {
            luma_ui_text::field()
        }
        .key(format!("{}:box", field.id));
        let input = if inline.is_some() {
            // Rune scrolls a long draft from its leading edge to follow the caret.
            let align = if field.is_focused() {
                rune::Align::Start
            } else {
                rune::Align::End
            };
            input.align(align).select_all_on_focus(true)
        } else {
            input
        };
        boxed = match &self.label {
            None => boxed
                .w(width)
                .gap(rpx(4.))
                .child(el().grow(1.).min_w(0.).child(input)),
            // The label keeps its words; the value takes the rest of the box.
            Some((label, _)) => boxed
                .w_full()
                .gap(rpx(6.))
                .child(
                    text(label.clone())
                        .font(fonts::sans(rpx(12.), fonts::REGULAR))
                        .color(ladder::foreground_alpha(0.78))
                        .shrink_by(0.),
                )
                .child(
                    el().grow(1.)
                        .min_w(rpx(VALUE_MIN_W))
                        // A click on the box edits the whole value.
                        .child(input.align(rune::Align::End).select_all_on_focus(true)),
                ),
        };
        if let Some(unit) = unit {
            boxed = boxed.child(
                text(unit)
                    .font(unit_font)
                    .color(ladder::foreground_alpha(0.45)),
            );
        }
        // The first click anywhere on an inline reading (including its unit)
        // selects the value for replacement. Further clicks position the caret.
        if inline.is_some() && !field.is_focused() {
            let key = format!("{}:field", field.id);
            let lens = self.lens.clone();
            boxed = boxed.child(
                el().key(format!("{}:reading", field.id))
                    .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                    .cursor(Cursor::Pointer)
                    .on_press_tx(move |s: &mut S, tx: &mut Tx| {
                        let input = &mut lens(s).input;
                        input.focus();
                        let end = input.text().len();
                        input.edit_mut().set_selection(0, end);
                        tx.focus(key.clone(), false)
                    }),
            );
        }
        // The whole box, gaps and unit too, scrubs and takes a click; the
        // value's own text takes its presses for typing.
        if let Some((_, step)) = &self.label {
            if field.value.nudged(0., field.min, field.max).is_some() {
                boxed = boxed.cursor(Cursor::ResizeEw);
            }
            boxed = boxed.on_drag(scrub(
                self.lens.clone(),
                self.on_commit.clone(),
                *step,
                format!("{}:field", field.id),
            ));
        }
        boxed.agent_node_with(
            Role::Input,
            reading,
            NodeFlags::focused(field.input.is_focused()),
        )
    }
}

/// A drag on a labelled box: the value moves with the pointer's travel from where
/// the press found it, snapped as a typed value is, and commits each step. A
/// click that does not travel types into the field instead.
fn scrub<S: 'static, T: DraftValue>(
    lens: Lens<S, T>,
    on_commit: Option<Commit<S, T>>,
    step: f64,
    input: String,
) -> impl Fn(&mut S, &mut Drag, &mut Tx) + 'static {
    move |s: &mut S, drag: &mut Drag, tx: &mut Tx| {
        let field = lens(s);
        match drag.phase {
            Phase::Down => field.scrub_from = Some(field.value),
            Phase::Move => {
                let Some(from) = field.scrub_from else {
                    return;
                };
                let fine = if drag.press_mods().shift { FINE } else { 1. };
                let Some(value) =
                    from.nudged(f64::from(drag.dx) * step * fine, field.min, field.max)
                else {
                    return;
                };
                let value = field.snap.as_ref().map_or(value, |snap| snap(value));
                if value == field.value {
                    return;
                }
                field.set_value(value);
                if let Some(f) = &on_commit {
                    f(s, value, tx);
                }
            }
            Phase::Up => {
                if !drag.cancelled() && drag.dx.hypot(drag.dy) < CLICK {
                    tx.focus(input.clone(), true);
                }
                if drag.cancelled()
                    && let Some(from) = field.scrub_from.take()
                    && from != field.value
                {
                    field.set_value(from);
                    if let Some(f) = &on_commit {
                        f(s, from, tx);
                    }
                }
                lens(s).scrub_from = None;
            }
        }
    }
}
