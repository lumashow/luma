//! Radii come from `radius`, every fill, edge and ring from `glass`, and every
//! text colour from `ladder`'s foreground family: ink is what a *surface* is
//! made of, not what a word is written in. Nothing here writes a colour or a
//! corner down.
//!
//! Rune text does not take its colour from the box around it,
//! so a box that colours the children the caller adds has a matching
//! text helper here (`cap_text`, `row_label`, `primary_text`, …).

mod hang;
mod picker;

pub use hang::{
    Corner, Dismiss, Dismissal, MenuVisibility, anchored_above, anchored_at, anchored_below,
    anchored_below_end, anchored_left, hover_card, mount, plates_at, take_mounted,
};
pub use luma_ui_base::chip::{PICKER_CHIP_PAD, chip_label, chip_plate, label};
pub use luma_ui_text::field;
pub use picker::{Nav, Picker};

use rune::{Color, Cursor, El, LoopSpec, Phase, Shadow, Tx, col, el, row, text};

use crate::select;
use luma_ui_base::color::to_srgb;
use luma_ui_base::icons::IconName;
use luma_ui_base::motion::fade_hover;
use luma_ui_base::node::{AgentNode as _, Label, Role};
use luma_ui_base::{
    Borders as _, CONTROL_HEIGHT, Enabled, fonts, glass, instant_paint, ladder, radius, rpx,
};
use rune::color::srgb_decode;

fn words(s: impl Into<String>, size: f32, color: Color) -> El {
    text(s)
        .font(fonts::sans(rpx(size), fonts::REGULAR))
        .color(color)
}

/// A band is a *pane* welded to the card (the mixed-corner rule): its outer
/// corners are the card's and its inner edge is a seam, so the caller rounds
/// the free corners, because only the caller knows which end of the card it is
/// at.
pub fn band() -> El {
    row().fill(glass::band()).items_center()
}

const BAND_SEAM: f32 = 0.06;

pub const HEADER_HEIGHT: f32 = 46.0;

/// A fixed height: a header holds one row of chrome, and a palette whose
/// header grew with its content would make the list below it jump as the
/// query changed.
pub fn header_band() -> El {
    let r = rpx(radius::MODAL);
    band()
        .h(rpx(HEADER_HEIGHT))
        .corners([r, r, 0.0, 0.0])
        .border_b(1.0, glass::hairline(BAND_SEAM))
        .pl(rpx(12.0))
        .pr(rpx(10.0))
        .gap(rpx(10.0))
}

/// Padded rather than fixed-height: a footer is a legend, exactly as tall as
/// the key caps it carries.
pub fn footer_band() -> El {
    let r = rpx(radius::MODAL);
    band()
        .corners([0.0, 0.0, r, r])
        .border_t(1.0, glass::hairline(BAND_SEAM))
        .px(rpx(12.0))
        .py(rpx(FOOTER_PAD_Y))
        .gap(rpx(12.0))
}

const FOOTER_PAD_Y: f32 = 8.0;

/// A consequence of [`footer_band`]'s recipe (pad, cap, pad, seam) rather than
/// a setting. Named because a fixed-size card sizing a child against its own
/// bands needs the number, and a 46 written at the call site drifted.
pub const FOOTER_HEIGHT: f32 = FOOTER_PAD_Y * 2.0 + KEY_CAP_HEIGHT + 1.0;

pub fn divider() -> El {
    el().h(rpx(1.0)).w_full().fill(glass::hairline(0.07))
}

/// Three states rather than two booleans because "selected" and "the keyboard
/// is here" are different facts that must never look the same: selection is
/// what Enter would keep, the cursor is where Enter would move it to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    Rest,
    Cursor,
    Selected,
}

impl RowState {
    /// Selection wins: a row that is both is already the brightest thing in
    /// the list, and the cursor plate on top would only dull its ring.
    #[must_use]
    pub fn of(selected: bool, cursor: bool) -> Self {
        match (selected, cursor) {
            (true, _) => Self::Selected,
            (false, true) => Self::Cursor,
            (false, false) => Self::Rest,
        }
    }
}

/// The ground a row sits on, which sets the strength of its selection ring:
/// inside a frosted surface the shadows sit under the surface's tint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Panel,
    Popover,
    Dialog,
}

impl Surface {
    fn selected_ring(self) -> Vec<Shadow> {
        match self {
            Self::Panel => glass::card_selected_shadows(),
            Self::Popover => glass::card_selected_shadows_under(glass::OVERLAY_ALPHA),
            Self::Dialog => glass::card_selected_shadows_under(glass::DIALOG_ALPHA),
        }
    }
}

/// Rest vs Cursor is the only pair told apart by value alone: the cursor plate
/// sits a step above the card with no ring to fall back on. Retuning the
/// ladder or a surface's lightness can collapse that step before anything else
/// breaks; whoever touches those re-checks this pair.
fn row_state_paint(row: El, state: RowState, surface: Surface) -> El {
    let row = instant_paint(row);
    match state {
        RowState::Selected => surface
            .selected_ring()
            .into_iter()
            .fold(row.fill(glass::card_selected_bg()), El::box_shadow),
        RowState::Cursor => row.fill(glass::card_cursor_bg()),
        RowState::Rest => fade_hover(row.fill(glass::wash(0.0))).hover_fill(glass::glass_hover()),
    }
}

/// Named because a caller that aligns an un-plated column with a row of these
/// has to subtract it from its own gutter, and two gutters written down
/// separately drift.
pub const ROW_INSET: f32 = 8.0;

pub const NAV_ROW_HEIGHT: f32 = 28.0;

/// [`menu_row_on`] a popover or menu, where most menu rows sit.
pub fn menu_row(state: RowState, key: impl Into<String>) -> El {
    menu_row_on(Surface::Popover, state, key)
}

pub fn menu_row_on(surface: Surface, state: RowState, key: impl Into<String>) -> El {
    row_state_paint(
        row()
            .key(key)
            .items_center()
            .gap(rpx(10.0))
            .px(rpx(ROW_INSET))
            .py(rpx(6.0))
            .radius(rpx(radius::ROW))
            .hover_group()
            .cursor(Cursor::Pointer),
        state,
        surface,
    )
}

pub fn row_label(s: impl Into<String>) -> El {
    words(s, 13.0, ladder::foreground()).truncate()
}

/// A fixed 28px and a hair smaller than [`menu_row`]: a rail is a set of
/// destinations, and should read as chrome next to the list; rows that
/// changed height as their labels wrapped would make the column jitter.
pub fn nav_row(state: RowState, key: impl Into<String>) -> El {
    nav_row_on(Surface::Panel, state, key)
}

/// [`nav_row`] on another ground than a plain panel.
pub fn nav_row_on(surface: Surface, state: RowState, key: impl Into<String>) -> El {
    row_state_paint(
        row()
            .key(key)
            .h(rpx(NAV_ROW_HEIGHT))
            .items_center()
            .gap(rpx(8.0))
            .px(rpx(ROW_INSET))
            .radius(rpx(radius::ROW))
            .hover_group()
            .cursor(Cursor::Pointer),
        state,
        surface,
    )
}

pub fn nav_label(s: impl Into<String>) -> El {
    words(s, 12.5, ladder::foreground()).truncate()
}

/// Divided from the list by its own leading hairline, so the two panes share
/// one boundary.
pub fn rail() -> El {
    col()
        .w(rpx(196.0))
        .border_l(1.0, glass::hairline(BAND_SEAM))
        .px(rpx(8.0))
        .py(rpx(8.0))
        .gap(rpx(2.0))
}

/// Label *over* control, so every control gets the surface's full width
/// whatever it is called. Controls hug their content: a chip stretched to the
/// card's width by its column would read as a text field.
pub fn field_row(label_text: impl Into<String>, control: El) -> El {
    col()
        .items_start()
        .gap(rpx(6.0))
        .child(label(label_text))
        .child(control)
}

pub fn inline_field_row(label_text: impl Into<String>, control: El) -> El {
    row()
        .items_center()
        .justify_between()
        .gap(rpx(12.0))
        .w_full()
        .child(label(label_text))
        .child(control)
}

pub fn section_heading(s: impl Into<String>) -> El {
    el().px(rpx(8.0)).pb(rpx(4.0)).child(label(s))
}

/// Vertical padding inside a scroller is eaten twice (the wheel's last offset
/// consumes the bottom pad, and scrolling a row into view pins it flush), so
/// the last row of a keyboard-driven list ends up touching the footer; only a
/// gutter outside the scrolled content survives. The caller puts its scroller,
/// holding a [`list`], inside this.
pub fn viewport() -> El {
    col().grow(1.0).min_h(0.0).py(rpx(6.0))
}

pub fn list() -> El {
    col().w_full().px(rpx(8.0)).gap(rpx(2.0))
}

pub fn empty_row(message: impl Into<String>) -> El {
    el().px(rpx(14.0))
        .py(rpx(16.0))
        .child(words(message, 12.5, ladder::foreground_alpha(0.45)))
}

/// A title over a muted subtitle, both truncating, so a long name never
/// pushes the row's lead or its trailing marks out of place.
pub fn row_text(title: impl Into<String>, subtitle: Option<&str>) -> El {
    row_text_with(title, subtitle.map(row_subtitle))
}

pub fn row_subtitle(s: impl Into<String>) -> El {
    words(s, 10.5, ladder::muted_foreground()).truncate()
}

pub fn row_text_with(title: impl Into<String>, subtitle: Option<El>) -> El {
    col()
        .grow(1.0)
        .shrink()
        .justify_center()
        .gap(rpx(2.0))
        .child(words(title, 12.5, ladder::foreground()).truncate())
        .children(subtitle)
}

/// The "this one is chosen" mark, and the hole it leaves when it is not: a
/// fixed-width hole, so a label does not shift when the mark arrives, and one
/// function, so single-select menus and multi-select lists cannot mark
/// chosen-ness two different ways.
pub fn check(checked: bool) -> El {
    if checked {
        IconName::Check.el(rpx(CHECK)).color(ladder::foreground())
    } else {
        el().size(rpx(CHECK), rpx(CHECK))
    }
}

const CHECK: f32 = 12.0;

pub fn checkbox(checked: bool) -> El {
    checkbox_plate(if checked { 0.16 } else { 0.08 }).child(check(checked))
}

const CHECKBOX: f32 = 16.0;

pub fn checkbox_partial() -> El {
    checkbox_plate(0.16).child(IconName::Minus.el(rpx(CHECK)).color(ladder::foreground()))
}

fn checkbox_plate(ink: f32) -> El {
    row()
        .size(rpx(CHECKBOX), rpx(CHECKBOX))
        .center()
        .radius(rpx(radius::CHIP))
        .fill(glass::ink(ink))
}

/// A word that belongs to a row (a group a fixture is in), small enough to sit
/// several to a table cell.
pub fn tag(s: impl Into<String>) -> El {
    row()
        .h(rpx(TAG_HEIGHT))
        .px(rpx(6.0))
        .items_center()
        .radius(rpx(radius::CHIP))
        .fill(glass::ink(0.08))
        .child(words(s, 11.0, ladder::foreground_alpha(0.8)))
}

const TAG_HEIGHT: f32 = 18.0;

/// Also the height of the chips that must read as one of these
/// ([`btn_primary_chip`]).
pub const KEY_CAP_HEIGHT: f32 = 22.0;

/// Holds a glyph ([`cap_glyph`]), a word ([`cap_text`]), or two glyphs split by
/// [`cap_split`].
pub fn key_cap() -> El {
    row()
        .h(rpx(KEY_CAP_HEIGHT))
        .px(rpx(6.0))
        .radius(rpx(radius::CAP))
        .center()
        .gap(rpx(4.0))
        .fill(glass::ink(0.05))
}

pub fn cap_text(s: impl Into<String>) -> El {
    text(s)
        .font(fonts::mono(rpx(11.0), fonts::REGULAR))
        .color(ladder::foreground_alpha(0.70))
}

/// A cap is a legend by default: it names a key the keyboard already owns.
/// This is the opt-in for the ones that are clickable, so the lit shade is
/// written once instead of at every card that puts a button in its band.
pub fn key_cap_pressable(cap: El) -> El {
    instant_paint(cap)
        .cursor(Cursor::Pointer)
        .hover_fill(glass::ink(CAP_PRESSED))
}

/// One step above the cap's rest fill, so it reads as the same chip lit.
const CAP_PRESSED: f32 = 0.09;

pub fn cap_split() -> El {
    el().w(rpx(1.0)).h(rpx(11.0)).fill(glass::hairline(0.10))
}

pub fn key_hint_label(s: impl Into<String>) -> El {
    words(s, 10.5, ladder::foreground_alpha(0.45))
}

/// Small enough that the cap reads as a key rather than as a button with an
/// icon in it.
const CAP_GLYPH: f32 = 12.5;

pub fn cap_glyph(icon: IconName) -> El {
    icon.el(rpx(CAP_GLYPH))
        .color(ladder::foreground_alpha(0.70))
}

pub fn key_hint(icon: IconName, s: impl Into<String>) -> El {
    hint_row()
        .child(key_cap().child(cap_glyph(icon)))
        .child(key_hint_label(s))
}

pub fn key_hint_text(cap: impl Into<String>, s: impl Into<String>) -> El {
    hint_row()
        .child(key_cap().child(cap_text(cap)))
        .child(key_hint_label(s))
}

pub fn key_hint_chord(modifier: impl Into<String>, icon: IconName, s: impl Into<String>) -> El {
    hint_row()
        .child(key_cap().child(cap_text(modifier)).child(cap_glyph(icon)))
        .child(key_hint_label(s))
}

/// Two caps would claim two behaviours; one split cap says "either of these".
pub fn key_hint_pair(first: IconName, second: IconName, s: impl Into<String>) -> El {
    hint_row()
        .child(
            key_cap()
                .child(cap_glyph(first))
                .child(cap_split())
                .child(cap_glyph(second)),
        )
        .child(key_hint_label(s))
}

/// The keys every navigator shares ([`Nav`]); a card adds its own after these.
pub fn nav_legend(open: impl Into<String>) -> El {
    footer_band()
        .child(key_hint_pair(
            IconName::ArrowUp,
            IconName::ArrowDown,
            "Navigate",
        ))
        .child(key_hint(IconName::ArrowLeft, "Back"))
        .child(key_hint(IconName::ArrowRight, open))
}

pub(crate) fn hint_row() -> El {
    row().items_center().gap(rpx(5.0))
}

pub fn btn(label: impl Into<Label>, key: impl Into<String>) -> El {
    let label = label.into();
    quiet(btn_shape().key(key))
        .child(
            words(label.text(), 13.0, ladder::foreground_alpha(0.72))
                .group_color(ladder::foreground_alpha(1.0)),
        )
        .agent_node(Role::Button, label)
}

/// [`btn`] for a verb that destroys: the danger tone is on the word, because
/// the card already has its one primary shape.
pub fn btn_danger(label: impl Into<Label>, key: impl Into<String>) -> El {
    let label = label.into();
    quiet(btn_shape().key(key))
        .child(words(label.text(), 13.0, ladder::danger()))
        .agent_node(Role::Button, label)
}

pub fn icon_btn(icon: IconName, key: impl Into<String>) -> El {
    quiet(btn_shape().key(key).w(rpx(32.0)).px(0.0)).child(
        icon.el(rpx(14.0))
            .color(ladder::foreground_alpha(0.72))
            .group_color(ladder::foreground_alpha(1.0)),
    )
}

fn quiet(shape: El) -> El {
    fade_hover(instant_paint(shape).fill(glass::wash(0.0))).hover_fill(glass::ink(0.06))
}

/// It is the only place on this tier where ink becomes a *surface* rather than
/// a state. One per card, or the card has no primary action.
pub fn btn_primary(label: impl Into<Label>) -> El {
    let label = label.into();
    btn_primary_paint(btn_shape())
        .child(primary_text(label.text(), 13.0))
        .agent_node(Role::Button, label)
}

/// [`btn_primary`] at key-cap proportions, for the submit that rides inside a
/// [`header_band`] beside the [`key_cap`]s: a full-size button in a strip of
/// caps reads as a different component, and at cap height it reads as the one
/// lit key in the row, which is what it is. Children from [`primary_text`].
pub fn btn_primary_chip() -> El {
    btn_primary_paint(
        row()
            .h(rpx(KEY_CAP_HEIGHT))
            .px(rpx(8.0))
            .radius(rpx(radius::CAP))
            .center()
            .gap(rpx(4.0))
            .cursor(Cursor::Pointer),
    )
}

/// The words on a primary plate, `size` 13 on [`btn_primary`], 12 on
/// [`btn_primary_chip`].
pub fn primary_text(s: impl Into<String>, size: f32) -> El {
    text(s)
        .font(fonts::sans(rpx(size), fonts::MEDIUM).lh(rpx(18.0)))
        .color(ladder::background())
}

/// Once, so the button and its chip cannot drift apart in colour the way they
/// legitimately differ in size.
pub(crate) fn btn_primary_paint(shape: El) -> El {
    instant_paint(shape)
        .fill(glass::ink(0.92))
        .hover_fill(Color::WHITE)
}

/// Opacity rather than a second fill, so one value dims the plate and its
/// label together.
pub const INERT_OPACITY: f32 = 0.6;

fn btn_shape() -> El {
    row()
        .center()
        .gap(rpx(6.0))
        .h(rpx(32.0))
        .px(rpx(12.0))
        .radius(rpx(radius::ROW))
        .hover_group()
        .cursor(Cursor::Pointer)
}

/// `options` are every value the chip can show; they size it through the ghost
/// stack, so picking a value never resizes the trigger or moves its neighbours.
pub fn picker_chip(value: &str, options: &[&str]) -> El {
    select::ghost_stack(
        luma_ui_base::chip::chip_plate(Enabled::Yes),
        select::sentence_case(value),
        options.iter().map(|o| select::sentence_case(o)).collect(),
        PICKER_CHIP_PAD,
        picker_chevron(),
    )
}

/// A [`picker_chip`] with no plate until it is hovered and its words as they
/// are, for a choice that heads its bar: the name of what is open there.
pub fn quiet_picker(value: impl Into<String>, options: &[&str]) -> El {
    select::ghost_stack(
        luma_ui_base::chip::chip_plate(Enabled::Yes).fill(glass::wash(0.0)),
        value.into(),
        options.iter().map(|o| (*o).to_owned()).collect(),
        PICKER_CHIP_PAD,
        picker_chevron(),
    )
}

fn picker_chevron() -> Color {
    ladder::foreground_alpha(0.45)
}

/// A [`picker_chip`] for a value no list of options can size, such as the
/// names a selection unions: it takes the width its row gives it and
/// truncates the value.
pub fn value_chip(value: impl Into<String>) -> El {
    chip()
        .justify_between()
        .gap(rpx(8.0))
        .child(chip_label(value).grow(1.0).min_w(0.0).truncate())
        .child(select::chevron(picker_chevron()))
}

/// The same plate as [`picker_chip`] minus its chevron: a chip button and a
/// chip trigger in one row are the same object with and without a menu. Words
/// from [`chip_label`].
pub fn chip() -> El {
    luma_ui_base::chip::chip_plate(Enabled::Yes)
        .justify_center()
        .px(rpx(PICKER_CHIP_PAD))
}

/// **Opaque**: the track and its cells are washes laid over the page's ground
/// once, here; a translucent track reads lighter on a panel than on the
/// window's trim, and one control would show two colours.
pub fn segmented() -> El {
    row()
        .items_center()
        .gap(rpx(SEGMENT_GAP))
        .h(rpx(CONTROL_HEIGHT))
        .padding(rpx(SEGMENT_GAP))
        .radius(rpx(radius::ROW))
        .fill(segment_track())
}

/// `top` over `ground`, composited in sRGB.
fn over(ground: Color, top: Color) -> Color {
    let ([gr, gg, gb, ga], [tr, tg, tb, ta]) = (to_srgb(ground), to_srgb(top));
    let channel = |g: f32, t: f32| srgb_decode(g * (1.0 - ta) + t * ta);
    Color {
        r: channel(gr, tr),
        g: channel(gg, tg),
        b: channel(gb, tb),
        a: ta + ga * (1.0 - ta),
    }
}

fn segment_track() -> Color {
    over(ladder::background(), glass::ink(SEGMENT_TRACK_ALPHA))
}

fn segment_plate(alpha: f32) -> Color {
    over(segment_track(), glass::wash(alpha))
}

/// A flat lift, not a list row's ringed selection: the track already says these
/// cells belong together.
pub fn segment(label_text: impl Into<String>, chosen: bool, key: impl Into<String>) -> El {
    let label_text = select::sentence_case(&label_text.into());
    let cell = instant_paint(row())
        .key(key)
        .center()
        .grow(1.0)
        .h_full()
        .px(rpx(SEGMENT_PAD))
        .radius(rpx(radius::CONTROL))
        .cursor(Cursor::Pointer);
    let words = text(label_text).font(fonts::sans(rpx(12.0), fonts::MEDIUM));
    if chosen {
        cell.fill(segment_plate(glass::WASH_REST))
            .child(words.color(ladder::foreground_alpha(1.0)))
    } else {
        cell.hover_group()
            .hover_fill(segment_plate(glass::WASH_SUBTLE))
            .child(
                words
                    .color(ladder::foreground_alpha(glass::TEXT_SECONDARY))
                    .group_color(ladder::foreground()),
            )
    }
}

/// `on` runs from 0 (off) to 1 (on), so a caller can pass a value that
/// animates between the two. The caller's row takes the click and the label.
pub fn switch(on: f32) -> El {
    let on = on.clamp(0.0, 1.0);
    instant_paint(el())
        .w(rpx(SWITCH_WIDTH))
        .h(rpx(SWITCH_HEIGHT))
        .radius(rpx(SWITCH_HEIGHT / 2.0))
        .fill(luma_ui_base::motion::mix(
            glass::wash(0.15),
            ladder::foreground(),
            on,
        ))
        .child(
            el().absolute(rpx(SWITCH_INSET + SWITCH_TRAVEL * on), rpx(SWITCH_INSET))
                .size(rpx(SWITCH_KNOB), rpx(SWITCH_KNOB))
                .radius(rpx(SWITCH_KNOB / 2.0))
                .fill(luma_ui_base::motion::mix(
                    ladder::foreground_alpha(0.7),
                    ladder::background(),
                    on,
                )),
        )
}

const SWITCH_WIDTH: f32 = 32.0;
const SWITCH_HEIGHT: f32 = 18.0;
const SWITCH_INSET: f32 = 2.0;
const SWITCH_KNOB: f32 = SWITCH_HEIGHT - 2.0 * SWITCH_INSET;
const SWITCH_TRAVEL: f32 = SWITCH_WIDTH - SWITCH_KNOB - 2.0 * SWITCH_INSET;

/// The track's inset and the air between two cells: one number, because a
/// cell must clear the track's edge by what it clears its neighbour by or the
/// row reads as ragged.
const SEGMENT_GAP: f32 = 2.0;

/// zeron's `#ffffff08`, quieter than a hover so a cell's lift still reads.
const SEGMENT_TRACK_ALPHA: f32 = 0x08 as f32 / 255.0;

/// Wider than [`SEGMENT_GAP`] so a two-letter label still reads as a cell.
const SEGMENT_PAD: f32 = 10.0;

/// It replaces a pair of step buttons, which said "count" three times and gave
/// the pointer no way to ask for eight without pressing four times.
///
/// The value handed to `on_change` is absolute and clamped, not a delta: a drag
/// that outruns the box would otherwise wind up. A press that does not move
/// changes nothing: this control sets DMX dimmer levels too, and a stray click
/// must not slam a rig to full.
pub fn scrub<S: 'static>(
    id: impl Into<String>,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    width: f32,
    on_change: impl Fn(&mut S, f64, &mut Tx) + 'static,
) -> El {
    scrub_shown(id, value, min..=max, step, width, 1.0, "", on_change)
}

/// [`scrub`] that shows its value with a unit after it; the reading it
/// publishes stays the bare number.
#[allow(clippy::too_many_arguments)]
pub fn scrub_in<S: 'static>(
    id: impl Into<String>,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    width: f32,
    unit: &'static str,
    on_change: impl Fn(&mut S, f64, &mut Tx) + 'static,
) -> El {
    scrub_shown(id, value, min..=max, step, width, 1.0, unit, on_change)
}

/// [`scrub_in`] as its words alone, with a plate while hovered.
pub fn quiet_scrub_in<S: 'static>(
    id: impl Into<String>,
    value: f64,
    range: std::ops::RangeInclusive<f64>,
    step: f64,
    width: f32,
    unit: &'static str,
    on_change: impl Fn(&mut S, f64, &mut Tx) + 'static,
) -> El {
    let id = id.into();
    let shown = luma_ui_text::number::format_step(value, step);
    let plate = luma_ui_base::chip::chip_plate(Enabled::Yes)
        .key(id.clone())
        .w(rpx(width))
        .px(rpx(PICKER_CHIP_PAD))
        .justify_end()
        .fill(glass::wash(0.0))
        .child(
            words(
                format!("{shown} {unit}"),
                12.0,
                ladder::foreground_alpha(glass::TEXT_SECONDARY),
            )
            .agent_node(Role::Slider, format!("{id} = {shown}")),
        );
    scrubbed(plate, range, step, 1.0, on_change)
}

/// Powers above one give small values more pointer travel.
pub fn scrub_with_power<S: 'static>(
    id: impl Into<String>,
    value: f64,
    range: std::ops::RangeInclusive<f64>,
    step: f64,
    width: f32,
    power: f64,
    on_change: impl Fn(&mut S, f64, &mut Tx) + 'static,
) -> El {
    scrub_shown(id, value, range, step, width, power, "", on_change)
}

#[allow(clippy::too_many_arguments)]
fn scrub_shown<S: 'static>(
    id: impl Into<String>,
    value: f64,
    range: std::ops::RangeInclusive<f64>,
    step: f64,
    width: f32,
    power: f64,
    unit: &'static str,
    on_change: impl Fn(&mut S, f64, &mut Tx) + 'static,
) -> El {
    assert!(power.is_finite() && power > 0.0);
    let (min, max) = (*range.start(), *range.end());
    let id = id.into();
    let span = (max - min).max(f64::EPSILON);
    #[allow(clippy::cast_possible_truncation)]
    let fraction = ((value - min) / span).clamp(0.0, 1.0).powf(1.0 / power) as f32;
    let shown = luma_ui_text::number::format_step(value, step);
    // The fill wears the box's inner radius on the left always, and on the
    // right by as much as it has travelled into the box's far curve, so a
    // part-way fill ends square and a full one sits inside the corner.
    let inner = rpx(radius::ROW - 1.0);
    let far = (inner - (1.0 - fraction) * (rpx(width) - 2.0)).clamp(0.0, inner);
    let plate = field()
        .key(id.clone())
        .w(rpx(width))
        .px(0.0)
        .child(
            el().absolute(0.0, 0.0)
                .h_full()
                .w_frac(fraction)
                .corners([inner, far, far, inner])
                .fill(glass::ink(SCRUB_FILL)),
        )
        .child(
            row()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .px(rpx(PICKER_CHIP_PAD))
                .items_center()
                .child(
                    text(format!("{shown}{unit}"))
                        .font(fonts::mono(rpx(11.0), fonts::REGULAR))
                        .color(ladder::foreground())
                        .truncate(),
                )
                // A slider, because a drag sets it: published as text it would
                // read as a value nothing can change.
                .agent_node(Role::Slider, format!("{id} = {shown}")),
        );
    scrubbed(plate, min..=max, step, power, on_change)
}

/// A drag across `plate` sets the value.
fn scrubbed<S: 'static>(
    plate: El,
    range: std::ops::RangeInclusive<f64>,
    step: f64,
    power: f64,
    on_change: impl Fn(&mut S, f64, &mut Tx) + 'static,
) -> El {
    let (min, max) = (*range.start(), *range.end());
    let span = (max - min).max(f64::EPSILON);
    plate
        .cursor(Cursor::ResizeEw)
        .on_drag(move |s: &mut S, drag, tx| {
            if drag.phase != Phase::Move || drag.w <= 0.0 {
                return;
            }
            let at = f64::from((drag.x / drag.w).clamp(0.0, 1.0));
            let raw = min + span * at.powf(power);
            // Land on the step: the step is what makes 0.5 m a length and
            // 0.4999 m a rounding artefact in a readout.
            let value = (raw / step).round() * step;
            on_change(s, value.clamp(min, max), tx);
        })
}

/// One step above the field's own recessed wash: enough to read as a level,
/// not so much that it competes with the digits over it.
const SCRUB_FILL: f32 = 0.07;

/// Layout only: the surface is [`frosted_card`], which every anchored host
/// already draws.
pub fn popover_card() -> El {
    col().gap(rpx(2.0)).padding(rpx(4.0))
}

/// A viewport overlay with no trigger to hang from (a toolbar, a notice, a drag
/// ghost) calls it directly.
pub fn frosted_card(content: El) -> El {
    frosted_plate(radius::CARD, content)
}

pub fn frosted_pill(content: El) -> El {
    frosted_plate(radius::PILL, content)
}

pub fn frosted_plate(corner: f32, content: El) -> El {
    let corner = rpx(corner);
    crate::dialog::frosted(
        crate::dialog::CARD_BLUR,
        col()
            .radius(corner)
            .fill(glass::overlay())
            .clip_rounded(corner)
            .child(content)
            .child(rim(corner)),
    )
}

/// Painted over the content as the last child and taking no layout, so a
/// width set on the content is the card's width and content that runs to the
/// edge still gets an edge.
pub(crate) fn rim(corner: f32) -> El {
    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(corner)
        .border_all(1.0, glass::hairline(0.10))
}

/// Each row pulses on Rune's loop clock, staggered so the wave reads as
/// travelling down the list.
pub fn skeleton_rows(count: usize) -> El {
    let period = f64::from(luma_ui_base::motion::PULSE);
    col()
        .gap(rpx(6.0))
        .py(rpx(4.0))
        .children((0..count).map(move |index| {
            el().h(rpx(28.0))
                .w_full()
                .radius(rpx(radius::CONTROL))
                .fill(glass::ink(0.04))
                .looping(LoopSpec::opacity(
                    period,
                    period * f64::from(SKELETON_STAGGER) * index as f64,
                    SKELETON_DIM,
                    SKELETON_DIM + SKELETON_LIFT,
                ))
        }))
}

const SKELETON_STAGGER: f32 = 0.08;
/// A placeholder, not a flash: never fully dark…
const SKELETON_DIM: f32 = 0.35;
/// …and never full strength, so it can't be mistaken for content.
const SKELETON_LIFT: f32 = 0.40;

#[cfg(test)]
mod tests {
    use super::*;
    use luma_ui_base::color::lightness;

    #[test]
    fn a_segmented_control_does_not_borrow_its_colour_from_its_ground() {
        let (track, hover, chosen) = (
            segment_track(),
            segment_plate(glass::WASH_SUBTLE),
            segment_plate(glass::WASH_REST),
        );
        for plate in [track, hover, chosen] {
            assert_eq!(plate.a, 1.0);
        }
        let ground = lightness(ladder::background());
        assert!(ground < lightness(track) && lightness(track) < lightness(hover));
        assert!(lightness(hover) < lightness(chosen));
    }

    #[test]
    fn selection_outranks_the_cursor_and_never_shares_its_plate() {
        assert_eq!(RowState::of(false, false), RowState::Rest);
        assert_eq!(RowState::of(false, true), RowState::Cursor);
        assert_eq!(RowState::of(true, false), RowState::Selected);
        assert_eq!(
            RowState::of(true, true),
            RowState::Selected,
            "a row that is both is selected, not doubly painted"
        );
        assert_ne!(glass::card_cursor_bg(), glass::card_selected_bg());
    }

    #[test]
    fn a_skeleton_never_reaches_content_strength_or_darkness() {
        assert!(SKELETON_DIM > 0.0);
        assert!(SKELETON_DIM + SKELETON_LIFT < 1.0);
    }

    #[test]
    fn every_corner_comes_from_the_vocabulary() {
        for corner in [radius::CAP, radius::CONTROL, radius::ROW, radius::MODAL] {
            assert!(radius::LADDER.contains(&corner), "{corner} is off-ladder");
        }
    }
}
