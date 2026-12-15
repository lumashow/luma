use luma_patterns::Envelope;
use luma_ui_base::chip::{PICKER_CHIP_PAD, chip_plate};
use luma_ui_base::node::{AgentNode, Role};
use luma_ui_base::{Borders as _, Enabled, fonts, glass, instant_paint, ladder, radius, rpx};
use luma_ui_float::float::{self, Dismiss, MenuVisibility};
use luma_ui_float::select;
use rune::{Cursor, El, Tx, canvas_with, col, el, row, text};

use crate::gradient::{Gradient, gradient_fill};
use crate::paint;

pub const CUSTOM: &str = "Custom";

#[derive(Clone, Debug, PartialEq)]
pub enum Thumb {
    Curve(Envelope),
    Gradient(Gradient),
}

const THUMB: [f32; 2] = [40., 24.];
const TILE_W: f32 = 58.;
const CHIP_THUMB: [f32; 2] = [28., 14.];

const COLUMNS: usize = 5;

fn columns(count: usize) -> usize {
    let rows = count.div_ceil(COLUMNS).max(1);
    count.div_ceil(rows).max(1)
}

fn label(options: &[(String, Thumb)], current: Option<usize>) -> String {
    current
        .and_then(|at| options.get(at))
        .map_or(CUSTOM.into(), |(name, _)| name.clone())
}

pub fn thumb(value: &Thumb, size: [f32; 2], bright: bool) -> El {
    let frame = instant_paint(el())
        .size(rpx(size[0]), rpx(size[1]))
        .radius(rpx(3.))
        .border_all(1., glass::hairline(if bright { 0.22 } else { 0.12 }));
    match value {
        Thumb::Curve(curve) => {
            let curve = curve.clone();
            let alpha = if bright { 1. } else { 0.7 };
            let pad = rpx(2.);
            frame.fill(glass::ink(0.03)).child(
                canvas_with(move |[w, h], _| {
                    // Inset by the stroke, so a line along an edge stays whole.
                    let inset = rpx(0.5);
                    let rect = [
                        pad + inset,
                        pad + inset,
                        w - 2. * (pad + inset),
                        h - 2. * (pad + inset),
                    ];
                    paint::envelope(
                        rune::Shape::new(),
                        rect,
                        &curve,
                        rpx(1.25),
                        ladder::foreground_alpha(alpha),
                    )
                })
                .w_full()
                .h_full(),
            )
        }
        Thumb::Gradient(gradient) => frame
            .clip_rounded(rpx(3.))
            .child(gradient_fill(gradient, rpx(2.))),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn luma_preset_picker<S: 'static>(
    id: impl Into<String>,
    value: &Thumb,
    current: Option<usize>,
    options: &[(String, Thumb)],
    custom: bool,
    visibility: impl Into<MenuVisibility>,
    on_toggle: impl Fn(&mut S, &mut Tx) + Clone + 'static,
    on_pick: impl Fn(&mut S, Option<usize>, &mut Tx) + Clone + 'static,
) -> El {
    let id = id.into();
    let shown = label(options, current);
    // The name sits in the same ghost stack a select uses, so the chip keeps
    // one width whichever preset it shows.
    let names = options
        .iter()
        .map(|(name, _)| name.clone())
        .chain([CUSTOM.to_string()])
        .collect();
    let dismiss = on_toggle.clone();
    // As wide as its row, like every value control in a sheet.
    let trigger = chip_plate(Enabled::Yes)
        .key(id.clone())
        .grow(1.)
        .px(rpx(PICKER_CHIP_PAD))
        .child(thumb(value, CHIP_THUMB, true))
        .child(select::ghost_stack(
            row().grow(1.),
            shown.clone(),
            names,
            0.,
            ladder::foreground_alpha(0.45),
        ))
        .on_press_tx(move |s: &mut S, tx: &mut Tx| on_toggle(s, tx))
        .agent_node(Role::Select, shown);
    if visibility.into().is_open() {
        let tile = |pick: Option<usize>, name: &str, picture: &Thumb| {
            let on_pick = on_pick.clone();
            let chosen = current == pick;
            let key = pick.map_or("custom".to_string(), |at| at.to_string());
            let mut tile = instant_paint(col())
                .key(format!("{id}:{key}"))
                .w(rpx(TILE_W))
                .items_center()
                .gap(rpx(3.))
                .px(rpx(4.))
                .py(rpx(5.))
                .radius(rpx(radius::ROW))
                .cursor(Cursor::Pointer);
            tile = if chosen {
                let mut lit = tile.fill(glass::card_selected_bg());
                for shadow in glass::card_selected_shadows_under(glass::OVERLAY_ALPHA) {
                    lit = lit.box_shadow(shadow);
                }
                lit
            } else {
                tile.hover_fill(glass::glass_hover())
            };
            tile.child(thumb(picture, THUMB, chosen))
                .child(
                    text(name)
                        .font(fonts::sans(rpx(10.5), fonts::REGULAR))
                        .color(ladder::foreground_alpha(if chosen { 1. } else { 0.55 }))
                        .truncate(),
                )
                .help(name)
                .on_press_tx(move |s: &mut S, tx: &mut Tx| on_pick(s, pick, tx))
                .agent_node(Role::Button, name.to_owned())
        };
        let mut tiles: Vec<El> = options
            .iter()
            .enumerate()
            .map(|(index, (name, picture))| tile(Some(index), name, picture))
            .collect();
        if custom {
            tiles.push(tile(None, CUSTOM, value));
        }
        let per_row = columns(tiles.len());
        let mut rows = Vec::new();
        let mut tiles = tiles.into_iter().peekable();
        while tiles.peek().is_some() {
            rows.push(row().gap(rpx(2.)).children(tiles.by_ref().take(per_row)));
        }
        let content = float::popover_card()
            .padding(rpx(4.))
            .gap(rpx(2.))
            .children(rows)
            .agent_node(Role::Card, "Presets");
        float::mount(float::anchored_below(
            format!("{id}:menu"),
            &id,
            Dismiss::on_press_out(move |s: &mut S, tx: &mut Tx| dismiss(s, tx)),
            content,
        ));
    }
    trigger
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grid_fills_its_rows_evenly() {
        assert_eq!(columns(1), 1);
        assert_eq!(columns(5), 5);
        assert_eq!(columns(7), 4);
        assert_eq!(columns(8), 4);
        assert_eq!(columns(9), 5);
        assert_eq!(columns(11), 4);
    }

    #[test]
    fn the_trigger_names_the_current_option_or_custom() {
        let options = [
            (
                "Ramp up".into(),
                Thumb::Curve(Envelope::linear(vec![[0., 0.], [1., 1.]])),
            ),
            (
                "Flat".into(),
                Thumb::Curve(Envelope::linear(vec![[0., 1.], [1., 1.]])),
            ),
        ];
        assert_eq!(label(&options, Some(1)), "Flat");
        assert_eq!(label(&options, None), CUSTOM);
        assert_eq!(label(&options, Some(5)), CUSTOM);
    }
}
