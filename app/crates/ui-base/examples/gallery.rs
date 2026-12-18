//! Every ui-base primitive in its states, for a headless look:
//! `cargo run -p luma-ui-base --example gallery -- --snap gallery.png`

use luma_ui_base::icons::IconName;
use luma_ui_base::node::{AgentNode as _, Role};
use luma_ui_base::{
    Borders as _, Enabled, button, caption, chip, fonts, glass, icon_button, icon_toggle,
    instant_paint, ladder, mark, motion, notice, pane, plate, progress, radius,
};
use rune::{App, AppSpec, Color, Cx, El, col, el, row, text};

#[derive(Default)]
struct Gallery {
    pane_open: bool,
    selected: usize,
}

fn section(title: &str, body: El) -> El {
    col().gap(8.).child(chip::label(title)).child(body)
}

fn swatch(name: &str, color: Color) -> El {
    col()
        .gap(4.)
        .child(
            el().size(56., 32.)
                .radius(radius::CONTROL)
                .fill(color)
                .border_all(1., glass::inner_rule()),
        )
        .child(
            text(name)
                .font(fonts::sans(10., fonts::REGULAR))
                .color(ladder::muted_foreground()),
        )
}

fn view(g: &Gallery, _: &mut Cx<Gallery>) -> El {
    let planes = row().gap(10.).children([
        swatch("frame", ladder::frame()),
        swatch("ground", ladder::background()),
        swatch("card", ladder::card()),
        swatch("stripe", ladder::stripe()),
        swatch("band", ladder::band()),
        swatch("control", ladder::control()),
        swatch("chrome", ladder::chrome_plane()),
        swatch("apex", ladder::apex()),
        swatch("hover", ladder::hover()),
    ]);
    let glass_row = row().gap(10.).children([
        swatch("glass", glass::glass()),
        swatch("panel", glass::panel()),
        swatch("overlay", glass::overlay()),
        swatch("dialog", glass::dialog()),
        swatch("card_bg", glass::card_bg()),
        swatch("selected", glass::card_selected_bg()),
        swatch("cursor", glass::card_cursor_bg()),
        swatch("band", glass::band()),
    ]);
    let hues = row().gap(10.).children([
        swatch("primary", ladder::primary()),
        swatch("accent", ladder::accent()),
        swatch("ok", ladder::status_ok()),
        swatch("warn", ladder::status_warn()),
        swatch("bad", ladder::status_bad()),
        swatch("playhead", ladder::playhead()),
        swatch("danger", ladder::danger()),
    ]);
    let buttons = row()
        .gap(12.)
        .items_center()
        .child(
            button("Play", Enabled::Yes)
                .key("play")
                .agent_node(Role::Button, "Play")
                .el(),
        )
        .child(chip::label("140.0 BPM"))
        .child(
            button("Beat grid correct", Enabled::Yes)
                .key("approve")
                .map(|el| {
                    el.child(
                        IconName::ThumbsUp
                            .el(14.)
                            .color(ladder::foreground_alpha(0.9)),
                    )
                })
                .agent_node(Role::Button, "Beat grid correct")
                .el(),
        )
        .child(
            button("Unavailable", Enabled::No)
                .key("disabled")
                .agent_node(Role::Button, "Unavailable")
                .el(),
        );
    let icons = row()
        .gap(6.)
        .items_center()
        .child(icon_button(IconName::Gear, Enabled::Yes).key("gear").el())
        .child(icon_button(IconName::Close, Enabled::No).key("close").el())
        .child(icon_toggle(IconName::PanelLeft, false).key("panel-off"))
        .child(icon_toggle(IconName::PanelLeft, true).key("panel-on"));
    let glyphs = row().gap(10.).children(
        [
            IconName::ArrowDown,
            IconName::ArrowLeft,
            IconName::ArrowRight,
            IconName::ArrowUp,
            IconName::Bot,
            IconName::Camera,
            IconName::Check,
            IconName::ChevronDown,
            IconName::ChevronLeft,
            IconName::ChevronRight,
            IconName::ChevronUp,
            IconName::Close,
            IconName::Copy,
            IconName::Expand,
            IconName::Folder,
            IconName::Gear,
            IconName::Info,
            IconName::Keyboard,
            IconName::KeyboardMouse,
            IconName::Lock,
            IconName::Minimize,
            IconName::Minus,
            IconName::Mouse,
            IconName::MouseScroll,
            IconName::Music,
            IconName::Network,
            IconName::PanelLeft,
            IconName::Pause,
            IconName::Play,
            IconName::Plus,
            IconName::Previous,
            IconName::Return,
            IconName::Search,
            IconName::ThumbsUp,
            IconName::ThumbsDown,
            IconName::Undo,
            IconName::User,
            IconName::RotateLeft,
            IconName::RotateRight,
        ]
        .map(|icon| icon.el(16.).color(ladder::foreground())),
    );
    let corners = row().gap(10.).children(radius::LADDER.iter().map(|&r| {
        el().size(52., 52.)
            .radius(r)
            .fill(glass::ink(0.08))
            .border_all(1., glass::hairline(0.12))
    }));
    let words = col()
        .gap(6.)
        .child(caption("A caption"))
        .child(notice::line("The venue was not saved"))
        .child(el().w(320.).child(progress::bar(0.4)))
        .child(row().gap(8.).children([0., 0.25, 0.6, 1.].map(|fraction| {
            progress::ring(16., 2., fraction, glass::ink(0.14), ladder::foreground())
        })))
        .child(
            row()
                .h(40.)
                .w(320.)
                .fill(glass::card_bg())
                .child(plate("Nothing here yet", ladder::muted_foreground())),
        );
    let marks = row()
        .gap(16.)
        .items_center()
        .child(mark::luma(48.))
        .child(mark::lit(72.).color(Color::WHITE.alpha(0.9)));
    col()
        .w_full()
        .h_full()
        .fill(ladder::background())
        .padding(24.)
        .gap(18.)
        .child(section("Planes", planes))
        .child(section("Glass", glass_row))
        .child(section("Meaning", hues))
        .child(section("Toolbar actions", buttons))
        .child(section("Icon buttons", icons))
        .child(section("Icons", glyphs))
        .child(section("Radii", corners))
        .child(section("Text", words))
        .child(section("Mark", marks))
        .child(section("Pane", pane_demo(g)))
        .child(section("Selection", selection_demo(g)))
}

fn main() {
    App::new(AppSpec {
        fonts: fonts::FILES,
        families: fonts::FAMILIES,
        ..AppSpec::new("ui-base gallery", (980., 1100.), Gallery::default, view)
    })
    .run();
}

const PANE: f32 = 200.;

fn pane_demo(g: &Gallery) -> El {
    let inner = col()
        .key("pane-inner")
        .w_full()
        .h_full()
        .fill(ladder::chrome_plane())
        .padding(8.)
        .child(caption("Pane content"));
    row()
        .gap(12.)
        .items_center()
        .child(
            button(if g.pane_open { "Close" } else { "Open" }, Enabled::Yes)
                .key("pane-toggle")
                .on_press(|g: &mut Gallery| g.pane_open = !g.pane_open)
                .el(),
        )
        .child(
            pane::pane(if g.pane_open { PANE } else { 0. }, PANE, inner)
                .key("pane")
                .h(40.),
        )
}

/// A list whose highlight follows a selection the pointer does not make, as a
/// keyboard move does: hover a row, leave it and press Next. The library's
/// track rows, whose hover fades out but whose selection lands at once.
fn selection_demo(g: &Gallery) -> El {
    let rows = col().w(240.).children((0..3).map(|i| {
        let row = instant_paint(row())
            .key(format!("select-{i}"))
            .h(24.)
            .px(8.)
            .items_center()
            .on_press(move |g: &mut Gallery| g.selected = i)
            .child(caption(format!("Row {i}")));
        if i == g.selected {
            row.fill(glass::wash(glass::WASH_EMPHASIS))
        } else {
            motion::fade_hover(row.fill(glass::wash(0.)))
                .hover_fill(glass::wash(glass::WASH_SUBTLE))
        }
    }));
    row()
        .gap(12.)
        .child(
            button("Next", Enabled::Yes)
                .key("select-next")
                .on_press(|g: &mut Gallery| g.selected = (g.selected + 1) % 3)
                .el(),
        )
        .child(rows)
}
