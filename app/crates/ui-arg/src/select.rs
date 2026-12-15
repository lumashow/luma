//! Open state is the caller's, as it is for every menu in this crate: the
//! strip already owns "which cell has its menu open", and a second, hidden
//! store inside the widget is how two menus end up open at once.

use luma_ui_base::node::{AgentNode, Role};
use luma_ui_base::{fonts, ladder, rpx};
use luma_ui_float::float::{self, Dismiss, MenuVisibility, RowState};
use luma_ui_float::select::sentence_case;
use rune::{El, Tx, text};

pub fn luma_arg_select<S: 'static>(
    id: impl Into<String>,
    value: &str,
    options: &[&str],
    visibility: impl Into<MenuVisibility>,
    on_toggle: impl Fn(&mut S, &mut Tx) + Clone + 'static,
    on_pick: impl Fn(&mut S, usize, &mut Tx) + Clone + 'static,
) -> El {
    let id = id.into();
    // A press on the open trigger lands outside the card, so the float's
    // dismissal swallows it and closes the menu; the toggle never runs. A
    // toggle that also fired would close and reopen in one press.
    let dismiss = on_toggle.clone();
    let trigger = float::picker_chip(value, options)
        .key(id.clone())
        .on_press_tx(move |s: &mut S, tx: &mut Tx| on_toggle(s, tx))
        .agent_node(Role::Select, value.to_owned());
    if visibility.into().is_open() {
        // The menu is a float, and floats size like floats: a comfortable
        // minimum, not the trigger's width.
        let content = options.iter().enumerate().fold(
            float::popover_card()
                .min_w(rpx(144.))
                .gap(0.)
                .padding(rpx(3.)),
            |menu, (index, option)| {
                let on_pick = on_pick.clone();
                let state = RowState::of(*option == value, false);
                menu.child(
                    float::menu_row(state, format!("{id}:{option}"))
                        .justify_between()
                        .h(rpx(26.))
                        .child(
                            text(sentence_case(option))
                                .font(fonts::sans(rpx(12.), fonts::REGULAR))
                                .color(ladder::foreground()),
                        )
                        .child(float::check(state == RowState::Selected))
                        .on_press_tx(move |s: &mut S, tx: &mut Tx| on_pick(s, index, tx))
                        .agent_node(Role::Button, (*option).to_owned()),
                )
            },
        );
        float::mount(float::anchored_below(
            format!("{id}:menu"),
            &id,
            Dismiss::on_press_out(move |s: &mut S, tx: &mut Tx| dismiss(s, tx)),
            content,
        ));
    }
    trigger
}
