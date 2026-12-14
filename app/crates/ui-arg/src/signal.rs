//! Larger tensors remain readable without creating thousands of fields.

use std::rc::Rc;

use luma_patterns::{Channels, Signal, Unit};
use luma_ui_base::node::{AgentNode, Role};
use luma_ui_base::{Enabled, button, fonts, instant_paint, ladder, rpx};
use rune::{El, Tx, col, row, text};

use crate::color::{ColorArg, ColorArgEditor};
use crate::number::DraftedNumber;

const PAGE: usize = 8;

pub struct SignalEditor {
    name: String,
    value: Signal,
    offset: usize,
    width: f32,
    fields: Vec<DraftedNumber>,
    color: Option<ColorArgEditor>,
}

impl SignalEditor {
    pub fn new(name: impl Into<String>, value: Signal, width: f32) -> Self {
        let mut editor = Self {
            name: name.into(),
            value,
            offset: 0,
            width,
            fields: Vec::new(),
            color: None,
        };
        editor.rebuild();
        editor
    }

    fn constant(&self) -> bool {
        self.value.fixtures().is_none()
            && self.value.values().dim().0 == 1
            && self.value.values().dim().1 == 1
    }

    fn color_value(&self) -> Option<ColorArg> {
        (self.constant()
            && *self.value.channels() == Channels::Rgb
            && self.value.unit() == Unit::Proportion
            && self.value.values().iter().all(|v| (0.0..=1.0).contains(v)))
        .then(|| {
            ColorArg::decode(
                std::array::from_fn(|c| self.value.values()[[0, 0, c]] as f32),
                1.,
            )
        })
    }

    pub fn value(&self) -> &Signal {
        &self.value
    }

    pub fn set_value(&mut self, value: Signal) {
        if self.value == value {
            return;
        }
        let changed_layout = self.value.values().dim() != value.values().dim()
            || self.value.channels() != value.channels()
            || self.value.unit() != value.unit()
            || self.value.fixtures() != value.fixtures();
        self.value = value;
        if changed_layout || self.color.is_some() != self.color_value().is_some() {
            self.offset = 0;
            self.rebuild();
        } else if let Some(color) = self.color_value() {
            if let Some(field) = &mut self.color {
                field.set_value(color);
            }
        } else {
            let values = self.value.values();
            for (index, field) in self.fields.iter_mut().enumerate() {
                field.set_value(values[[0, 0, self.offset + index]]);
            }
        }
    }

    fn rebuild(&mut self) {
        self.fields.clear();
        self.color = None;
        if !self.constant() {
            return;
        }
        if let Some(color) = self.color_value() {
            self.color = Some(ColorArgEditor::new(self.name.clone(), color).rgb_only());
            return;
        }
        let count = self.value.channels().count();
        for index in self.offset..(self.offset + PAGE).min(count) {
            let label = match self.value.channels() {
                Channels::Rgb => ["Red", "Green", "Blue"][index].to_string(),
                Channels::PanTilt => ["Pan", "Tilt"][index].to_string(),
                _ => format!("{}", index + 1),
            };
            let id = if count == 1 {
                self.name.clone()
            } else {
                format!("{}: {label}", self.name)
            };
            // Signals permit all finite values, including headroom above one.
            // Editing must not clamp their stored samples.
            self.fields.push(DraftedNumber::new(
                id,
                self.value.values()[[0, 0, index]],
                f64::MIN,
                f64::MAX,
                self.width,
            ));
        }
    }

    fn set_channel(&mut self, values: impl IntoIterator<Item = (usize, f64)>) -> Signal {
        let mut samples = self.value.values().clone();
        for (c, value) in values {
            samples[[0, 0, c]] = value;
        }
        self.value = Signal::new(samples, self.value.unit(), *self.value.channels(), None)
            .expect("an editor preserves the constant signal layout");
        self.value.clone()
    }

    pub fn view<S: 'static>(
        &self,
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut SignalEditor + 'static,
    ) -> SignalView<'_, S> {
        SignalView {
            editor: self,
            lens: Rc::new(lens),
            on_change: None,
        }
    }
}

type Lens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut SignalEditor>;
type Changed<S> = Rc<dyn Fn(&mut S, Signal, &mut Tx)>;

pub struct SignalView<'a, S> {
    editor: &'a SignalEditor,
    lens: Lens<S>,
    on_change: Option<Changed<S>>,
}

impl<S: 'static> SignalView<'_, S> {
    pub fn on_change(mut self, f: impl Fn(&mut S, Signal, &mut Tx) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    pub fn build(self) -> El {
        let editor = self.editor;
        let mut out = instant_paint(col()).gap(6.);
        if let Some(color) = &editor.color {
            let (lens, on_change) = (self.lens.clone(), self.on_change.clone());
            let color_lens = self.lens.clone();
            out = out.child(
                color
                    .view(move |s: &mut S| {
                        color_lens(s)
                            .color
                            .as_mut()
                            .expect("the color editor is built while the signal is a color")
                    })
                    .on_change(move |s: &mut S, color: ColorArg, tx| {
                        let signal = lens(s).set_channel(
                            color
                                .rgb
                                .into_iter()
                                .enumerate()
                                .map(|(c, v)| (c, f64::from(v))),
                        );
                        if let Some(f) = &on_change {
                            f(s, signal, tx);
                        }
                    })
                    .build(),
            );
        }
        for (at, field) in editor.fields.iter().enumerate() {
            let index = editor.offset + at;
            let (lens, on_change) = (self.lens.clone(), self.on_change.clone());
            let field_lens = self.lens.clone();
            out = out.child(
                field
                    .view(move |s: &mut S| &mut field_lens(s).fields[at])
                    .on_commit(move |s: &mut S, value: f64, tx| {
                        let signal = lens(s).set_channel([(index, value)]);
                        if let Some(f) = &on_change {
                            f(s, signal, tx);
                        }
                    })
                    .build(),
            );
        }
        let words = |s: String| {
            text(s)
                .font(fonts::sans(rpx(16.), fonts::REGULAR))
                .color(ladder::foreground())
        };
        if !editor.constant() {
            let (heads, times, channels) = editor.value.values().dim();
            return out.child(words(format!(
                "{heads} heads × {times} samples × {channels} channels"
            )));
        }
        let count = editor.value.channels().count();
        if count > PAGE {
            let back = self.lens.clone();
            let next = self.lens.clone();
            out = out.child(
                row()
                    .items_center()
                    .gap(6.)
                    .child(words(format!(
                        "{}–{} of {count}",
                        editor.offset + 1,
                        (editor.offset + PAGE).min(count)
                    )))
                    .child(
                        button("Previous", Enabled::from(editor.offset > 0))
                            .key(format!("{}:signal-previous", editor.name))
                            .on_press(move |s: &mut S| {
                                let this = back(s);
                                this.offset = this.offset.saturating_sub(PAGE);
                                this.rebuild();
                            })
                            .agent_node(Role::Button, format!("{}: Previous channels", editor.name))
                            .el(),
                    )
                    .child(
                        button("Next", Enabled::from(editor.offset + PAGE < count))
                            .key(format!("{}:signal-next", editor.name))
                            .on_press(move |s: &mut S| {
                                let this = next(s);
                                if this.offset + PAGE < this.value.channels().count() {
                                    this.offset += PAGE;
                                    this.rebuild();
                                }
                            })
                            .agent_node(Role::Button, format!("{}: Next channels", editor.name))
                            .el(),
                    ),
            );
        }
        out
    }
}
