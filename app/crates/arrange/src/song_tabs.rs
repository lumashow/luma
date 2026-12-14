//! The workspace's Arrange tabs across the title bar, one per open song, with
//! the agent's working and needs-review lights in the slot a hover turns into
//! a close button. The song list is the tab pinned before them, so everything
//! on that side of the title bar is a tab.

use std::cell::LazyCell;

use luma_core::agent_links::ChatStatus;
use luma_core::workspace::{Mode, Target};
use luma_core::{Action, Event, Luma};
use luma_ui::icons::IconName;
use luma_ui::menu::ContextMenu;
use luma_ui::{float, fonts, glass, ladder};
use rune::{Cx, El, Transition, Tx, el};
use rune_kit::Kit;
use rune_kit::shell::{TabItem, TabItemStatus, TabOrientation, TabOverflow, TabReorder, TabStrip};

const KEY: &str = "song-tabs";
/// The pinned tab's id; a song's is its track id.
const SONGS: &str = "songs";
const HEIGHT: f32 = 28.0;
const COVER: f32 = 16.0;

thread_local! {
    /// The strip draws in the kit's tokens; these are the band's own.
    static KIT: LazyCell<Kit> = LazyCell::new(|| {
        let mut k = Kit::neutral(true);
        k.c.hover = glass::wash(glass::WASH_SUBTLE);
        k.c.pressed = glass::wash(glass::WASH_REST);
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
    s.workspace.tabs().find(|tab| track(tab) == id).cloned()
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
    let closed = tab(s, id).and_then(|target| s.workspace.close_tab(&target));
    if let Some(closed) = closed {
        crate::document::commit(s, closed.target.clone(), tx);
        s.emit(Event::Closed(closed.target), tx);
    }
}

/// The strip's ids in order, the Songs tab first.
fn ids(s: &Luma) -> Vec<String> {
    std::iter::once(SONGS.to_owned())
        .chain(s.workspace.tabs().map(|target| track(target).to_owned()))
        .collect()
}

/// A browser's tab keys, live while the strip is up. Closing the window over
/// an open song closes its tab instead; over the song list it is the window's.
pub(crate) fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    if s.workspace.mode() != Mode::Arrange || s.venues.current().is_none() {
        return false;
    }
    let ids = ids(s);
    let front = s
        .workspace
        .of_mode(Mode::Arrange)
        .and_then(|slot| ids.iter().position(|id| id == track(&slot.target)))
        .unwrap_or(0);
    if action == Action::CloseWindow && front > 0 {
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
    let ids: Vec<String> = ids(s).split_off(1);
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

/// The strip counts the pinned Songs tab; nothing moves it, or past it.
fn reorder(s: &mut Luma, moved: TabReorder, _: &mut Tx) {
    if moved.from > 0 {
        s.workspace.move_tab(moved.from - 1, moved.to.max(1) - 1);
    }
}

/// Back to the venue's song list, the front song picked out in it.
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

/// The Songs tab and the venue's open songs while its Arrange is up.
pub fn strip(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    if s.workspace.mode() != Mode::Arrange || s.venues.current().is_none() {
        return None;
    }
    let active = match s.workspace.of_mode(Mode::Arrange) {
        Some(slot) => track(&slot.target),
        None => SONGS,
    };
    let home = TabItem::new(SONGS, "Songs")
        .icon(IconName::List.svg())
        .pinned(true)
        .closable(false)
        .help("Songs");
    let songs = s.workspace.tabs().map(|target| {
        let id = track(target).to_owned();
        let item = |title| {
            TabItem::new(track(target), title)
                .status(status(s.chat_status(target)))
                .decorate(move |tab, _| {
                    tab.on_secondary_press(move |s: &mut Luma, at, _| {
                        open_menu(s, id.clone(), (at.x, at.y))
                    })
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
            .tabs(std::iter::once(home).chain(songs))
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
