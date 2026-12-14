use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, ladder, rpx};
use rune::{El, Pixels, SurfaceFit, el, text};

pub(crate) fn image(label: &'static str, shown: Option<&Pixels>, failed: bool) -> El {
    match (shown, failed) {
        (_, true) => centered("No preview"),
        // Cover, not fit: the frame fills its box edge to edge, and a small
        // difference in shape is cropped rather than shown as bars.
        (Some(pixels), false) => el()
            .w_full()
            .h_full()
            .pixels_fit(pixels, SurfaceFit::Fill)
            .agent_node(Role::Card, label),
        (None, false) => centered("Lighting the room…"),
    }
}

fn centered(message: &'static str) -> El {
    el().w_full()
        .h_full()
        .items_center()
        .justify_center()
        .px(rpx(24.0))
        .child(
            text(message)
                .font(fonts::sans(rpx(12.0), fonts::REGULAR))
                .color(ladder::foreground_alpha(0.45))
                .agent_node(Role::Text, message),
        )
}
