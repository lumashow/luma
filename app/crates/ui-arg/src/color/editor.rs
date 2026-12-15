use std::cell::LazyCell;
use std::rc::Rc;

use luma_ui_base::node::{AgentNode, NodeFlags, Role};
use luma_ui_base::{
    Borders as _, CONTROL_HEIGHT, fonts, glass, instant_paint, ladder, radius, rpx,
};
use luma_ui_float::float::{self, Dismiss};
use rune::{El, Tx, el, row, text};
use rune_kit::{ColorPicker, Hsv, Kit};

use super::picker::{PICKER_WIDTH, luma_xy_picker};
use super::{Chroma, ColorArg, ColorMode, Hex, MODES, in_srgb, mode_index, paint};
use crate::number::DraftedNumber;
use crate::select::luma_arg_select;

/// The hex field fits `#RRGGBB` with the field's inset.
const HEX_W: f32 = 82.;
const PERCENT_W: f32 = 58.;

fn percent(value: f32) -> f64 {
    (f64::from(value) * 1000.).round() / 10.
}

thread_local! {
    static KIT: LazyCell<Kit> = LazyCell::new(|| Kit::neutral(true));
}

#[derive(Clone, Copy)]
enum Picker {
    Spectrum(Hsv),
    Xy(Chroma),
}

impl Picker {
    fn spectrum(rgb: [f32; 3]) -> Self {
        Self::Spectrum(Hsv::from_color(paint(rgb, 1.)))
    }

    fn from_rgb(rgb: [f32; 3]) -> Self {
        if in_srgb(rgb) {
            Self::spectrum(rgb)
        } else {
            Self::Xy(Chroma::of_light(rgb))
        }
    }
}

#[derive(Clone)]
pub struct ColorArgEditor {
    rgb_only: bool,
    id: String,
    value: ColorArg,
    /// Collapses to `value.rgb` on every edit but never re-derives from it
    /// while editing: see the module docs.
    picker: Picker,
    mode_menu_open: bool,
    picker_open: bool,
    opacity: Option<f32>,
    hex: DraftedNumber<Hex>,
    opacity_field: DraftedNumber,
}

impl ColorArgEditor {
    pub fn new(id: impl Into<String>, value: ColorArg) -> Self {
        let id = id.into();
        let hex = DraftedNumber::new(
            format!("{id} hex"),
            Hex::of_light(value.rgb),
            Hex([0; 3]),
            Hex([255; 3]),
            HEX_W,
        );
        let opacity_field =
            DraftedNumber::new(format!("{id} opacity"), 100., 0., 100., PERCENT_W).with_unit("%");
        Self {
            rgb_only: false,
            id,
            value,
            picker: Picker::from_rgb(value.rgb),
            mode_menu_open: false,
            picker_open: false,
            opacity: None,
            hex,
            opacity_field,
        }
    }

    #[must_use]
    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = Some(opacity);
        self.sync_fields();
        self
    }

    pub fn set_opacity(&mut self, opacity: f32) {
        if self.opacity.is_some() && self.opacity != Some(opacity) {
            self.opacity = Some(opacity);
            self.sync_fields();
        }
    }

    /// A direct Color value has no inherited/mixed capability mode.
    #[must_use]
    pub fn rgb_only(mut self) -> Self {
        self.rgb_only = true;
        self.value.mode = ColorMode::Override;
        self
    }

    #[must_use]
    pub fn value(&self) -> ColorArg {
        self.value
    }

    /// An external change landed, so the working chromaticity resyncs, and
    /// takes white's if the new rgb is black: the honest reading of a
    /// value that moved under the editor.
    pub fn set_value(&mut self, mut value: ColorArg) {
        if self.rgb_only {
            value.mode = ColorMode::Override;
        }
        if self.value == value {
            return;
        }
        self.value = value;
        self.picker = Picker::from_rgb(value.rgb);
        self.sync_fields();
    }

    fn sync_fields(&mut self) {
        let hex = Hex::of_light(self.value.rgb);
        if self.hex.value() != hex && !self.hex.is_focused() {
            self.hex.set_value(hex);
        }
        if let Some(opacity) = self.opacity.map(percent)
            && self.opacity_field.value() != opacity
            && !self.opacity_field.is_focused()
        {
            self.opacity_field.set_value(opacity);
        }
    }

    fn commit(&mut self, value: ColorArg) -> ColorArg {
        self.value = value;
        self.sync_fields();
        value
    }

    pub fn view<S: 'static>(
        &self,
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut ColorArgEditor + 'static,
    ) -> ColorEditorView<'_, S> {
        ColorEditorView {
            editor: self,
            lens: Rc::new(lens),
            on_change: None,
            on_opacity: None,
        }
    }
}

type Lens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ColorArgEditor>;
type Changed<S> = Rc<dyn Fn(&mut S, ColorArg, &mut Tx)>;
type Opacity<S> = Rc<dyn Fn(&mut S, f32, &mut Tx)>;

pub struct ColorEditorView<'a, S> {
    editor: &'a ColorArgEditor,
    lens: Lens<S>,
    on_change: Option<Changed<S>>,
    on_opacity: Option<Opacity<S>>,
}

impl<S: 'static> ColorEditorView<'_, S> {
    pub fn on_change(mut self, f: impl Fn(&mut S, ColorArg, &mut Tx) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    /// The opacity typed in the picker, `0..=1`.
    pub fn on_opacity(mut self, f: impl Fn(&mut S, f32, &mut Tx) + 'static) -> Self {
        self.on_opacity = Some(Rc::new(f));
        self
    }

    fn committer(&self) -> impl Fn(&mut S, ColorArg, &mut Tx) + Clone + 'static {
        let (lens, on_change) = (self.lens.clone(), self.on_change.clone());
        move |s: &mut S, value: ColorArg, tx: &mut Tx| {
            let value = lens(s).commit(value);
            if let Some(f) = &on_change {
                f(s, value, tx);
            }
        }
    }

    fn swatch(&self) -> El {
        let editor = self.editor;
        let key = format!("{}:swatch", editor.id);
        let base = el()
            .key(key)
            .size(rpx(CONTROL_HEIGHT), rpx(CONTROL_HEIGHT))
            .radius(rpx(radius::CHIP))
            .border_all(1., glass::hairline(0.12));
        if editor.value.mode == ColorMode::Inherit {
            // Dormant: the color is retained but not in effect, so the swatch
            // shows the control's resting fill, dimmed and inert.
            return base
                .fill(glass::ink(0.06))
                .opacity(ladder::DISABLED_OPACITY)
                .agent_node_with(
                    Role::Button,
                    format!("{} swatch", editor.id),
                    NodeFlags::disabled(true),
                );
        }
        let lens = self.lens.clone();
        base.fill(paint(editor.value.rgb, 1.))
            .on_press(move |s: &mut S| {
                let editor = lens(s);
                editor.picker_open = !editor.picker_open;
            })
            .agent_node(Role::Button, format!("{} swatch", editor.id))
    }

    fn picker_plate(&self) -> El {
        let editor = self.editor;
        let (lens, commit) = (self.lens.clone(), self.committer());
        let xy = matches!(editor.picker, Picker::Xy(_));
        let mut modes = float::segmented().w(rpx(PICKER_WIDTH));
        for (name, is_xy) in [("Color", false), ("CIE xy", true)] {
            let lens = self.lens.clone();
            modes = modes.child(
                float::segment(name, xy == is_xy, format!("{}:{name}", editor.id)).on_press(
                    move |s: &mut S| {
                        let e = lens(s);
                        if xy != is_xy {
                            e.picker = if is_xy {
                                Picker::Xy(Chroma::of_light(e.value.rgb))
                            } else {
                                Picker::spectrum(e.value.rgb)
                            };
                        }
                    },
                ),
            );
        }
        let picker = match editor.picker {
            Picker::Spectrum(hsv) => KIT.with(|kit| {
                ColorPicker::new(hsv)
                    .size(rpx(PICKER_WIDTH), rpx(132.))
                    .on_change(move |s: &mut S, hsv, tx| {
                        let e = lens(s);
                        e.picker = Picker::Spectrum(hsv);
                        let rgb =
                            luma_patterns::color_space::from_srgb(hsv.to_srgb().map(f64::from))
                                .map(|x| x as f32);
                        let value = ColorArg { rgb, ..e.value };
                        commit(s, value, tx);
                    })
                    .build(kit)
            }),
            Picker::Xy(chroma) => {
                luma_xy_picker(editor.id.clone(), chroma, move |s: &mut S, chroma, tx| {
                    let e = lens(s);
                    e.picker = Picker::Xy(chroma);
                    let value = ColorArg {
                        rgb: chroma.light(),
                        ..e.value
                    };
                    commit(s, value, tx);
                })
            }
        };
        let (lens, commit) = (self.lens.clone(), self.committer());
        let hex_lens = self.lens.clone();
        let hex = editor
            .hex
            .view(move |s: &mut S| &mut hex_lens(s).hex)
            .on_commit(move |s: &mut S, hex: Hex, tx| {
                let rgb = hex.light();
                let e = lens(s);
                e.picker = Picker::from_rgb(rgb);
                let value = ColorArg { rgb, ..e.value };
                commit(s, value, tx);
            })
            .build();
        let small = |words: &str| {
            text(words)
                .font(fonts::sans(rpx(11.), fonts::REGULAR))
                .color(ladder::foreground_alpha(0.5))
        };
        let hex_side = row()
            .items_center()
            .gap(rpx(6.))
            .child(
                el().size(rpx(22.), rpx(22.))
                    .radius(rpx(radius::CHIP))
                    .fill(paint(editor.value.rgb, 1.))
                    .border_all(1., glass::hairline(0.12)),
            )
            .child(hex);
        let mut fields = row()
            .items_center()
            .justify_between()
            .w(rpx(PICKER_WIDTH))
            .child(hex_side);
        if editor.opacity.is_some() {
            let (lens, on_opacity) = (self.lens.clone(), self.on_opacity.clone());
            let field_lens = self.lens.clone();
            let opacity = editor
                .opacity_field
                .view(move |s: &mut S| &mut field_lens(s).opacity_field)
                .on_commit(move |s: &mut S, amount: f64, tx| {
                    let amount = (amount / 100.) as f32;
                    lens(s).opacity = Some(amount);
                    if let Some(f) = &on_opacity {
                        f(s, amount, tx);
                    }
                })
                .build();
            fields = fields.child(
                row()
                    .items_center()
                    .gap(rpx(4.))
                    .child(small("Opacity"))
                    .child(opacity),
            );
        }
        let mut plate = float::popover_card()
            .gap(rpx(12.))
            .padding(rpx(12.))
            .child(modes)
            .child(picker)
            .child(fields);
        if !in_srgb(editor.value.rgb) {
            plate = plate.child(
                small("Outside sRGB · nearest hex shown")
                    .agent_node(Role::Text, format!("{} outside srgb", editor.id)),
            );
        }
        if let ColorMode::Mix(amount) = editor.value.mode {
            let (lens, commit) = (self.lens.clone(), self.committer());
            plate = plate.child(float::scrub(
                format!("{}:mix", editor.id),
                f64::from(amount),
                0.,
                1.,
                0.01,
                PICKER_WIDTH,
                move |s: &mut S, mix: f64, tx| {
                    let value = ColorArg {
                        mode: ColorMode::Mix(mix as f32),
                        ..lens(s).value
                    };
                    commit(s, value, tx);
                },
            ));
        }
        plate
    }

    pub fn build(self) -> El {
        let editor = self.editor;
        let mut cell = instant_paint(row()).items_center().gap(rpx(4.));
        if !editor.rgb_only {
            let toggle_lens = self.lens.clone();
            let (pick_lens, commit) = (self.lens.clone(), self.committer());
            cell = cell.child(luma_arg_select(
                format!("{}:mode", editor.id),
                MODES[mode_index(editor.value.mode)],
                &MODES,
                editor.mode_menu_open,
                move |s: &mut S, _: &mut Tx| {
                    let e = toggle_lens(s);
                    e.mode_menu_open = !e.mode_menu_open;
                },
                move |s: &mut S, index, tx| {
                    let e = pick_lens(s);
                    e.mode_menu_open = false;
                    let value = e.value.with_mode(index);
                    commit(s, value, tx);
                },
            ));
        }
        cell = cell.child(self.swatch());
        if editor.picker_open && editor.value.mode != ColorMode::Inherit {
            let close = self.lens.clone();
            float::mount(float::anchored_below(
                format!("{}:picker", editor.id),
                &format!("{}:swatch", editor.id),
                Dismiss::on_press_out(move |s: &mut S, _: &mut Tx| close(s).picker_open = false),
                self.picker_plate(),
            ));
        }
        cell
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_preserves_display_and_wide_gamut_colors() {
        let hex = Hex([28, 147, 210]);
        let Picker::Spectrum(hsv) = Picker::from_rgb(hex.light()) else {
            panic!("a display color should open the hue picker");
        };
        assert_eq!(hsv.to_srgb8(), hex.0);
        let green = [0., 1., 0.];
        let Picker::Xy(xy) = Picker::from_rgb(green) else {
            panic!("a Rec. 2020 primary would clip in the hue picker");
        };
        for (actual, expected) in xy.light().into_iter().zip(green) {
            assert!((actual - expected).abs() < 1e-5);
        }
    }
}
