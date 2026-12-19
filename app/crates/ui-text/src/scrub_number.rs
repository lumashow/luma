use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{Cursor, El, Phase, Tx, text};

use crate::field::field;
use crate::number::{format_step, parse_draft};
use crate::text_input::{Event, TextInput};
use luma_ui_base::node::{AgentNode as _, Role};
use luma_ui_base::{fonts, ladder};

/// In points.
const DRAG_SLOP: f32 = 3.0;
const POINTS_PER_STEP: f64 = 4.0;
const TEXT_SIZE: f32 = 12.0;

type Change<S> = Rc<dyn Fn(&mut S, f64, &mut Tx)>;
type Lens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut Scrubs>;

#[derive(Clone, Debug, Default)]
pub struct Scrubs {
    by_id: HashMap<String, Scrub>,
    spare: TextInput,
}

#[derive(Clone, Debug)]
enum Scrub {
    Pressed {
        original: f64,
        value: f64,
        dragged: bool,
    },
    Editing {
        input: TextInput,
        edited: bool,
    },
}

impl Scrubs {
    fn shown(&self, id: &str, host: f64) -> f64 {
        match self.by_id.get(id) {
            Some(Scrub::Pressed { value, .. }) => *value,
            _ => host,
        }
    }

    /// Rune may still reach a field through its lens after the draft closed
    /// (the focus loss its removal causes), and that must not reopen it, so a
    /// closed draft lands in `spare`.
    fn draft(&mut self, id: &str) -> &mut TextInput {
        let open = self.by_id.get_mut(id).and_then(|scrub| match scrub {
            Scrub::Editing { input, .. } => Some(input),
            Scrub::Pressed { .. } => None,
        });
        open.unwrap_or(&mut self.spare)
    }
}

pub struct ScrubNumber<S> {
    id: String,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    width: f32,
    unit: String,
    change: Change<S>,
    preview: Option<Change<S>>,
}

impl<S: 'static> ScrubNumber<S> {
    pub fn new(
        id: impl Into<String>,
        value: f64,
        range: RangeInclusive<f64>,
        step: f64,
        width: f32,
        unit: impl Into<String>,
        change: impl Fn(&mut S, f64, &mut Tx) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            value,
            min: *range.start(),
            max: *range.end(),
            step,
            width,
            unit: unit.into(),
            change: Rc::new(change),
            preview: None,
        }
    }

    /// Preview transient changes without recording history or persisting them.
    pub fn on_preview(mut self, preview: impl Fn(&mut S, f64, &mut Tx) + 'static) -> Self {
        self.preview = Some(Rc::new(preview));
        self
    }

    pub fn build(
        self,
        scrubs: &Scrubs,
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut Scrubs + 'static,
    ) -> El {
        let lens: Lens<S> = Rc::new(lens);
        if let Some(Scrub::Editing { input, .. }) = scrubs.by_id.get(&self.id) {
            return self.editing(input, lens);
        }
        self.reading(scrubs, lens)
    }

    fn editing(self, input: &TextInput, lens: Lens<S>) -> El {
        let name = format!("{} input", self.id);
        let width = self.width;
        let Self {
            id,
            value,
            min,
            max,
            change,
            ..
        } = self;
        let at = id.clone();
        let draft_lens = lens.clone();
        let field_el = input
            .view(move |s: &mut S| draft_lens(s).draft(&at))
            .key(format!("{id} input"))
            .draft(true)
            .on_event(move |s: &mut S, event, tx| {
                let commit = match event {
                    Event::Edited => {
                        if let Some(Scrub::Editing { edited, .. }) = lens(s).by_id.get_mut(&id) {
                            *edited = true;
                        }
                        return;
                    }
                    Event::Submitted | Event::Blurred => true,
                    Event::Cancelled => false,
                    _ => return,
                };
                let Some(Scrub::Editing { input, edited }) = lens(s).by_id.remove(&id) else {
                    return;
                };
                // Rune hands the focus of a field that leaves the view to
                // another field (seen: a code entry's hidden one); a draft
                // lets go of the keyboard instead.
                if event != Event::Blurred {
                    tx.blur();
                }
                // Merely focusing a rounded reading must not change the stored value.
                if commit
                    && edited
                    && let Some(next) = parse_draft(input.text(), min, max)
                    && next != value
                {
                    change(s, next, tx);
                }
            })
            .build()
            .label(name.clone());
        field()
            .w(width)
            .child(field_el)
            .agent_node(Role::Input, name)
    }

    fn reading(self, scrubs: &Scrubs, lens: Lens<S>) -> El {
        let Self {
            id,
            value,
            min,
            max,
            step,
            width,
            unit,
            change,
            preview,
        } = self;
        let shown = scrubs.shown(&id, value);
        let reading = format!("{} {unit}", format_step(shown, step))
            .trim_end()
            .to_owned();
        let label = format!("{id} = {reading}");
        let style = fonts::mono(TEXT_SIZE, fonts::REGULAR);
        field()
            .key(id.clone())
            .w(width)
            .hit()
            .cursor(Cursor::ResizeEw)
            .agent_node(Role::Slider, label)
            .child(text(reading).font(style).color(ladder::foreground()))
            .on_drag(move |s: &mut S, drag, tx| {
                let scrubs = lens(s);
                match drag.phase {
                    Phase::Down => {
                        scrubs.by_id.insert(
                            id.clone(),
                            Scrub::Pressed {
                                original: value,
                                value,
                                dragged: false,
                            },
                        );
                    }
                    Phase::Move => {
                        let Some(Scrub::Pressed {
                            original,
                            value: current,
                            dragged,
                        }) = scrubs.by_id.get_mut(&id)
                        else {
                            return;
                        };
                        if drag.dx.abs() >= DRAG_SLOP {
                            *dragged = true;
                        }
                        if !*dragged {
                            return;
                        }
                        let next = scrub_value(*original, f64::from(drag.dx), step, min, max);
                        if next != *current {
                            *current = next;
                            if let Some(preview) = &preview {
                                preview(s, next, tx);
                            }
                        }
                    }
                    Phase::Up => {
                        let Some(Scrub::Pressed {
                            original,
                            value: current,
                            dragged,
                        }) = scrubs.by_id.remove(&id)
                        else {
                            return;
                        };
                        if drag.cancelled() {
                            if dragged && let Some(preview) = &preview {
                                preview(s, original, tx);
                            }
                        } else if dragged {
                            if current != original {
                                change(s, current, tx);
                            }
                        } else {
                            let mut draft = TextInput::search("");
                            draft.set_text(format_step(current, step));
                            draft.focus();
                            scrubs.by_id.insert(
                                id.clone(),
                                Scrub::Editing {
                                    input: draft,
                                    edited: false,
                                },
                            );
                        }
                    }
                }
            })
    }
}

fn scrub_value(original: f64, travel: f64, step: f64, min: f64, max: f64) -> f64 {
    ((original + travel * step / POINTS_PER_STEP) / step)
        .round()
        .mul_add(step, 0.0)
        .clamp(min, max)
}
