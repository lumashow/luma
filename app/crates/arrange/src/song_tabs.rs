//! The workspace's Arrange tabs across the title bar, one per open song, with
//! the agent's working and needs-review lights in the slot a hover turns into
//! a close button. The song list is a tab like a browser's new tab: a song
//! picked in it takes its place, and the plus after the tabs opens it again.

use std::cell::LazyCell;

use luma_core::agent_links::ChatStatus;
use luma_core::workspace::{Mode, Target};
use luma_core::{Action, Event, Luma};
use luma_ui::icons::IconName;
use luma_ui::menu::ContextMenu;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{float, fonts, glass, ladder};
use rune::{Cx, El, ElementShader, ShaderSpec, Transition, Tx, el};
use rune_kit::Kit;
use rune_kit::shell::{
    TabBreak, TabItem, TabItemStatus, TabOrientation, TabOverflow, TabReorder, TabStrip,
};

const KEY: &str = "song-tabs";
/// The song list's tab's id; a song's is its track id.
const SONGS: &str = "songs";
/// From the band's bottom edge, where the front tab meets the page, to just
/// under the window's lights.
const HEIGHT: f32 = 34.0;
/// The front tab's top corners, and the flares that carry it into the page.
const FLARE: f32 = 8.0;
const COVER: f32 = 16.0;

thread_local! {
    static FUSED: LazyCell<ShaderSpec> = LazyCell::new(|| ShaderSpec::new(include_str!("fused_tab.wgsl")));
    /// The strip draws in the kit's tokens; these are the band's own.
    static KIT: LazyCell<Kit> = LazyCell::new(|| {
        let mut k = Kit::neutral(true);
        k.c.hover = glass::wash(glass::WASH_SUBTLE);
        // The front tab is the page's colour; `fused` flares it into the page.
        k.c.pressed = glass::page_ground();
        k.c.text_base = glass::ink(0.95);
        k.c.text_faint = glass::ink(glass::TEXT_SECONDARY);
        k.c.icon_base = glass::ink(0.95);
        k.c.icon_muted = glass::ink(glass::TEXT_SECONDARY);
        k.c.warning.fg = ladder::status_warn();
        k.c.bg_accent = ladder::status_ok();
        k.ty.ui_compact = fonts::sans(13.0, fonts::MEDIUM).lh(16.0);
        k.ty.ui_medium = fonts::sans(13.0, fonts::MEDIUM);
        k
    });
}

fn track(target: &Target) -> &str {
    match target {
        Target::Score { track, .. } => track,
        Target::Venue { .. } | Target::Perform { .. } => "",
    }
}

fn tab(s: &Luma, id: &str) -> Option<Target> {
    s.workspace
        .tabs()
        .flatten()
        .find(|tab| track(tab) == id)
        .cloned()
}

fn select(s: &mut Luma, id: &str, tx: &mut Tx) {
    if id == SONGS {
        return home(s, tx);
    }
    if let Some(target) = tab(s, id) {
        s.emit(
            Event::Open {
                target,
                thread: None,
            },
            tx,
        );
    }
}

fn close(s: &mut Luma, id: &str, tx: &mut Tx) {
    let Some(at) = ids(s).iter().position(|tab| tab == id) else {
        return;
    };
    if let Some(closed) = s.workspace.close(at) {
        crate::document::commit(s, closed.target.clone(), tx);
        s.emit(Event::Closed(closed.target), tx);
    }
}

/// The strip's ids in order.
fn ids(s: &Luma) -> Vec<String> {
    s.workspace
        .tabs()
        .map(|target| target.map_or(SONGS, track).to_owned())
        .collect()
}

/// A browser's tab keys, live while the strip is up. Closing the window
/// closes the front tab instead, unless it is the song list alone.
pub(crate) fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    if s.workspace.mode() != Mode::Arrange || s.venues.current().is_none() {
        return false;
    }
    let ids = ids(s);
    let front = s.workspace.front();
    if action == Action::CloseWindow {
        if ids.len() == 1 && ids[0] == SONGS {
            return false;
        }
        close(s, &ids[front], tx);
        return true;
    }
    let Some(to) = destination(action, front, ids.len()) else {
        return false;
    };
    select(s, &ids[to], tx);
    true
}

/// Where a tab key goes from the tab at `front` of `count`, the Songs tab
/// first: next and previous wrap round, and a digit names a place, which a
/// strip with fewer tabs does not have.
fn destination(action: Action, front: usize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    let to = match action {
        Action::NextTab => (front + 1) % count,
        Action::PreviousTab => (front + last) % count,
        Action::ShowTab1 => 0,
        Action::ShowTab2 => 1,
        Action::ShowTab3 => 2,
        Action::ShowTab4 => 3,
        Action::ShowTab5 => 4,
        Action::ShowTab6 => 5,
        Action::ShowTab7 => 6,
        Action::ShowTab8 => 7,
        Action::ShowLastTab => last,
        _ => return None,
    };
    (to < count).then_some(to)
}

/// A tab over the ground the front tab stands on: the page's own, flaring
/// into the page under the band as a browser's front tab does. Every tab
/// has one, so the ground fades across when another comes to the front.
/// A dragged tab leaves it behind, so it goes while the drag lasts.
fn fused(tab: El, front: bool) -> El {
    let shader = FUSED.with(|spec| ElementShader::new(&**spec).uniform_f32(FLARE));
    let ground = el()
        .key("ground")
        .pin(Some(-FLARE), Some(0.0), Some(-FLARE), Some(0.0))
        .fill(glass::page_ground())
        .shader(shader)
        .opacity(if front { 1.0 } else { 0.0 })
        .a11y_hidden();
    el().child(ground).child(tab)
}

/// The plus after the tabs; its help follows a rebind of New tab.
fn new_tab(s: &Luma) -> El {
    let help = match luma_core::keymap::Shortcut::of(Action::NewTab)
        .and_then(|row| row.keys(s.shell.shortcuts.value()).into_iter().next())
        .and_then(luma_ui::shortcut::Keystroke::parse)
    {
        Some(key) => format!("New tab · {}", luma_ui::shortcut::binding_text(&[key])),
        None => "New tab".to_owned(),
    };
    luma_ui::icon_button(IconName::Plus, luma_ui::Enabled::Yes)
        .key("song-tabs/new")
        .on_press_tx(|s: &mut Luma, tx: &mut Tx| {
            s.act(Action::NewTab, tx);
        })
        .el()
        .help(help)
        .agent_node(Role::Button, "New tab")
}

/// A song tab's right-click menu, by the tab it was opened on.
pub(crate) struct Menu {
    at: (f32, f32),
    id: String,
}

fn open_menu(s: &mut Luma, id: String, at: (f32, f32)) {
    crate::arrange(s).tab_menu = Some(Menu { at, id });
}

fn close_all(s: &mut Luma, ids: &[String], tx: &mut Tx) {
    for id in ids {
        close(s, id, tx);
    }
}

fn menu_float(s: &Luma, menu: &Menu) -> Option<El> {
    let ids = ids(s);
    let at = ids.iter().position(|id| *id == menu.id)?;
    let (left, right) = (ids[..at].to_vec(), ids[at + 1..].to_vec());
    let others: Vec<String> = left.iter().chain(&right).cloned().collect();
    let (id, track) = (menu.id.clone(), menu.id.clone());
    let mut items = ContextMenu::<Luma>::new("song-tab-menu", menu.at)
        .item("Close tab", move |s, tx| close(s, &id, tx));
    if !others.is_empty() {
        items = items.item("Close other tabs", move |s, tx| close_all(s, &others, tx));
    }
    if !left.is_empty() {
        items = items.item("Close tabs to the left", move |s, tx| {
            close_all(s, &left, tx)
        });
    }
    if !right.is_empty() {
        items = items.item("Close tabs to the right", move |s, tx| {
            close_all(s, &right, tx)
        });
    }
    let items = items.separator().item("Show in song list", move |s, tx| {
        s.emit(Event::RevealSong(track.clone()), tx)
    });
    Some(items.render(|s, _| crate::arrange(s).tab_menu = None))
}

fn reorder(s: &mut Luma, moved: TabReorder, _: &mut Tx) {
    s.workspace.move_tab(moved.from, moved.to);
}

/// To the song list's tab, the front song picked out in it.
fn home(s: &mut Luma, tx: &mut Tx) {
    if let Some(slot) = s.workspace.of_mode(Mode::Arrange) {
        let track = track(&slot.target).to_owned();
        s.emit(Event::RevealSong(track), tx);
    }
}

fn status(status: Option<ChatStatus>) -> Option<TabItemStatus> {
    match status? {
        ChatStatus::Working => Some(TabItemStatus::Busy),
        ChatStatus::Finished => Some(TabItemStatus::Unread),
    }
}

fn working(k: &Kit) -> El {
    el().size(7.0, 7.0).radius(3.5).fill(k.c.warning.fg)
}

/// The venue's tabs while its Arrange is up.
pub fn strip(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    if s.workspace.mode() != Mode::Arrange || s.venues.current().is_none() {
        return None;
    }
    let active = match s.workspace.of_mode(Mode::Arrange) {
        Some(slot) => track(&slot.target),
        None => SONGS,
    };
    let count = s.workspace.tabs().count();
    let alone = count == 1;
    let dragging = crate::arrange_ref(s).tab_drag.dragging().is_some();
    let front = s.workspace.front();
    let tabs = s.workspace.tabs().enumerate().map(|(at, target)| {
        let ground = move |tab, _| fused(tab, at == front && !dragging);
        let Some(target) = target else {
            return TabItem::new(SONGS, "Songs")
                .icon(IconName::List.svg())
                .closable(!alone)
                .help("Songs")
                .decorate(ground);
        };
        let id = track(target).to_owned();
        let item = |title| {
            TabItem::new(track(target), title)
                .status(status(s.chat_status(target)))
                .decorate(move |tab, density| {
                    ground(
                        tab.on_secondary_press(move |s: &mut Luma, at, _| {
                            open_menu(s, id.clone(), (at.x, at.y))
                        }),
                        density,
                    )
                })
        };
        match s.songs.get(track(target)) {
            Some(song) => item(luma_core::songs::name(song)).avatar(s.songs.cover(
                song.album_art_path.as_deref(),
                COVER,
                true,
            )),
            None => item("Song".to_owned()).icon(IconName::Music.svg()),
        }
    });
    let drag = &crate::arrange_ref(s).tab_drag;
    let strip = KIT.with(|k| {
        TabStrip::new(KEY, TabOrientation::Horizontal)
            .tabs(tabs)
            // Room at either end for the front tab's flares, which the
            // strip's scroll would cut off.
            .breaks(
                [0, count]
                    .map(|before| TabBreak::new(format!("flare-{before}"), before, el().w(FLARE), FLARE)),
            )
            .trailing_action(new_tab(s))
            .active(Some(active))
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 28.0,
                max_width: 200.0,
                pinned_width: 36.0,
                fade_width: 24.0,
            })
            .row_height(HEIGHT)
            .gap(2.0)
            .viewport_width(cx.layout_size(KEY).map(|size| size[0]))
            .fill(glass::window_trim())
            .close_icon(IconName::Close.svg())
            .busy_indicator(working)
            .drag_state(drag, |s: &mut Luma| &mut crate::arrange(s).tab_drag)
            .on_select(select)
            .on_close(close)
            .on_reorder(reorder)
            .label("Open songs")
            .build(k)
    });
    // Mounted here, as the strip is built once a frame.
    if let Some(menu) = crate::arrange_ref(s)
        .tab_menu
        .as_ref()
        .and_then(|menu| menu_float(s, menu))
    {
        float::mount(menu);
    }
    // The window lands every change at once, and the strip comes and goes
    // with Arrange that way; inside it, tabs open, close and make room on the
    // kit's motion, as a browser's do. The scroll that clips them resizes on
    // the spring the tabs move on, or its edge cuts square through a tab
    // sliding into a closed one's place.
    Some(
        strip
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .self_end()
            .animated_changes()
            .motion(rune_motion::motion::REFLOW)
            .transition(Transition::none()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_and_previous_wrap_round_through_the_song_list() {
        assert_eq!(destination(Action::NextTab, 3, 4), Some(0));
        assert_eq!(destination(Action::NextTab, 0, 4), Some(1));
        assert_eq!(destination(Action::PreviousTab, 0, 4), Some(3));
        assert_eq!(destination(Action::PreviousTab, 2, 4), Some(1));
    }

    #[test]
    fn a_digit_goes_to_its_place_and_nine_to_the_last() {
        assert_eq!(destination(Action::ShowTab1, 2, 4), Some(0));
        assert_eq!(destination(Action::ShowTab3, 0, 4), Some(2));
        assert_eq!(destination(Action::ShowLastTab, 0, 4), Some(3));
        assert_eq!(destination(Action::ShowLastTab, 0, 12), Some(11));
    }

    #[test]
    fn a_digit_past_the_tabs_goes_nowhere() {
        assert_eq!(destination(Action::ShowTab5, 0, 3), None);
        assert_eq!(destination(Action::ShowTab8, 1, 8), Some(7));
    }

    #[test]
    fn other_actions_are_not_tab_keys() {
        assert_eq!(destination(Action::PlayPause, 0, 4), None);
        assert_eq!(destination(Action::CloseWindow, 2, 4), None);
    }
}
