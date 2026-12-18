use std::future::Future;
use std::rc::Rc;

use luma_core::shell::Confirm;
use luma_core::{LibraryError, Luma};
use luma_lib::models::folders::Folder;
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::icons::IconName;
use luma_ui::menu::ContextMenu;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::Event as FieldEvent;
use luma_ui::{fonts, glass};
use rune::{El, Tx, col, el, text};

use super::{
    Column, Lit, Place, ROW_INSET, Tracks, column_row, focus_columns, page, page_mut, select_place,
};
use crate::{library, library_mut};

/// Ids rather than snapshots of the rows: the folders are re-read after every
/// change, and the menu acts on whatever the folder is by then.
pub(crate) enum Menu {
    Folder {
        /// Window space — what a right-click hands you.
        at: (f32, f32),
        folder_id: String,
    },
    Track {
        at: (f32, f32),
        track_id: String,
    },
}

/// A commit that matches `opened_on` writes nothing, so Enter and blur can
/// both commit without a second write.
pub(crate) struct Rename {
    folder_id: String,
    opened_on: String,
}

const NEW_FOLDER: &str = "New folder";
const ALL_TRACKS: &str = "All tracks";
const REPROCESS: &str = "Reprocess";
/// Wide enough for a folder name of a few words beside its checkbox.
const TRACK_MENU_WIDTH: f32 = 200.;

pub(crate) fn reload_folders(s: &mut Luma) {
    let Some(state) = page(s) else {
        return;
    };
    let (venue, generation) = (state.venue_id.clone(), state.load_generation);
    let pending = s.library.folders(&venue);
    s.spawn(pending, move |s, result, _tx| {
        let rows = s.tracks.rows().clone();
        let Some(state) = page_mut(s)
            .filter(|state| state.venue_id == venue && state.load_generation == generation)
        else {
            return;
        };
        match result {
            Ok(folders) => {
                state.folders = folders.into();
                state.refilter(&rows);
            }
            Err(error) => s.report_failure("Could not load the folders", error),
        }
    });
}

/// Run a folder write, then re-read the folders: the listing is taken after
/// the write, or the change is not in it yet.
fn change_folders(
    s: &mut Luma,
    pending: impl Future<Output = Result<(), LibraryError>> + Send + 'static,
) {
    let Some(state) = page(s) else {
        return;
    };
    let venue = state.venue_id.clone();
    s.spawn(pending, move |s, result, _tx| {
        if !page(s).is_some_and(|state| state.venue_id == venue) {
            return;
        }
        if let Err(error) = result {
            s.report_failure("Could not change the folders", error);
        }
        reload_folders(s);
    });
}

fn create_folder(s: &mut Luma) {
    let Some(state) = page(s) else {
        return;
    };
    let venue = state.venue_id.clone();
    let pending = s.library.create_folder(&venue, NEW_FOLDER);
    s.spawn(pending, move |s, created, _tx| {
        let rows = s.tracks.rows().clone();
        let Some(state) = page_mut(s).filter(|state| state.venue_id == venue) else {
            return;
        };
        match created {
            // Listed at once, from the row the backend wrote, so the field
            // has a row to sit in; the next read replaces it.
            Ok(folder) => {
                let id = folder.id.clone();
                let mut folders = state.folders.to_vec();
                folders.push(folder);
                folders.sort_by_key(|folder| folder.name.to_lowercase());
                state.folders = folders.into();
                state.refilter(&rows);
                start_folder_rename(s, id);
            }
            Err(error) => s.report_failure("Could not create the folder", error),
        }
    });
}

fn start_folder_rename(s: &mut Luma, folder_id: String) {
    let Some(name) = page(s).and_then(|state| {
        state
            .folders
            .iter()
            .find(|folder| folder.id == folder_id)
            .map(|folder| folder.name.clone())
    }) else {
        return;
    };
    let me = library_mut(s);
    me.folder_field.set_text(name.clone());
    me.folder_field.focus();
    if let Some(state) = me.tracks.as_mut() {
        state.menu = None;
        state.rename = Some(Rename {
            folder_id,
            opened_on: name,
        });
    }
}

fn finish_folder_rename(s: &mut Luma, save: bool) {
    let Some(rename) = page_mut(s).and_then(|state| state.rename.take()) else {
        return;
    };
    let name = library(s).folder_field.text().trim().to_string();
    if !save || name.is_empty() || name == rename.opened_on {
        return;
    }
    let pending = s.library.rename_folder(&rename.folder_id, &name);
    change_folders(s, pending);
}

pub(crate) fn open_track_menu(s: &mut Luma, menu: Menu) {
    if let Some(state) = page_mut(s) {
        state.menu = Some(menu);
    }
}

pub(crate) fn close_track_menu(s: &mut Luma) -> bool {
    page_mut(s).is_some_and(|state| state.menu.take().is_some())
}

/// The delete gesture: straight through when the folder holds no track, and
/// through a confirmation when it holds some — the same rule a score's delete
/// follows.
fn request_delete_folder(s: &mut Luma, folder_id: String) {
    close_track_menu(s);
    let Some((name, held)) = page(s).and_then(|state| {
        let folder = state.folders.iter().find(|folder| folder.id == folder_id)?;
        let held = super::venue_tracks(s)
            .filter(|row| folder.track_ids.contains(&row.id))
            .count();
        Some((folder.name.clone(), held))
    }) else {
        return;
    };
    if held == 0 {
        delete_folder(s, &folder_id);
        return;
    }
    s.ask(Confirm {
        title: format!("Delete the folder {name}?"),
        body: format!(
            "It holds {held} {}. The tracks and their scores stay in the venue.",
            if held == 1 { "track" } else { "tracks" }
        ),
        verb: "Delete folder".into(),
        destructive: true,
        then: Rc::new(move |s, _tx| delete_folder(s, &folder_id)),
    });
}

fn delete_folder(s: &mut Luma, folder_id: &str) {
    let pending = s.library.delete_folder(folder_id);
    change_folders(s, pending);
}

/// The status bar shows it running.
fn reprocess_track(s: &mut Luma, track_id: &str) {
    close_track_menu(s);
    let pending = s.library.reprocess_track(track_id);
    s.spawn(pending, |s, result, _tx| {
        if let Err(error) = result {
            s.report_failure("Could not reprocess the track", error);
        }
    });
}

fn set_folder_track(s: &mut Luma, folder_id: &str, track_id: &str, linked: bool) {
    let pending = s.library.set_folder_track(folder_id, track_id, linked);
    change_folders(s, pending);
}

pub(super) fn column(s: &Luma, state: &Tracks) -> El {
    let dots = super::folder_statuses(s, state);
    let place = state.shown_place();
    let renaming = state
        .rename
        .as_ref()
        .map(|rename| rename.folder_id.as_str());
    col()
        .key("library/places-column")
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(rune::ScrollSpec::default())
        .child(all_tracks_row(
            state.path_state(Column::Places, *place == Place::All),
            0,
            state.all_count,
        ))
        .children(
            (!state.folders.is_empty())
                .then(|| float::section_heading("Folders").px(ROW_INSET).pt(12.)),
        )
        .children(state.folders.iter().enumerate().map(|(index, folder)| {
            let selected = matches!(place, Place::Folder(id) if *id == folder.id);
            folder_row(
                s,
                folder,
                state.counts.get(index).copied().unwrap_or_default(),
                state.path_state(Column::Places, selected),
                index,
                dots[index],
                renaming == Some(folder.id.as_str()),
            )
        }))
        // Under the folders' heading when there are folders, so the next in
        // their run; alone under All tracks otherwise.
        .child(new_folder_row(if state.folders.is_empty() {
            1
        } else {
            state.folders.len()
        }))
}

fn place_row(lit: Lit, index: usize, key: String, icon: IconName) -> El {
    column_row(lit, index, key)
        .px(ROW_INSET)
        .child(icon.el(14.).color(glass::ink(glass::TEXT_SECONDARY)))
}

fn place_tail(count: usize, label: String) -> [El; 2] {
    [
        text(count.to_string())
            .font(fonts::sans(11., fonts::REGULAR))
            .color(glass::ink(glass::TEXT_TERTIARY))
            .agent_node(Role::Text, label),
        IconName::ChevronRight
            .el(11.)
            .color(glass::ink(glass::TEXT_TERTIARY)),
    ]
}

fn name_text(name: impl Into<String>, alpha: f32) -> El {
    el().grow(1.0).min_w(0.0).shrink().child(
        text(name)
            .font(fonts::sans(12.5, fonts::REGULAR))
            .color(glass::ink(alpha))
            .truncate(),
    )
}

fn all_tracks_row(lit: Lit, index: usize, count: usize) -> El {
    place_row(lit, index, "library/place-all".into(), IconName::Music)
        .on_press_tx(|s: &mut Luma, tx| {
            focus_columns(tx);
            select_place(s, Place::All);
        })
        .child(name_text(ALL_TRACKS, 0.9))
        .children(place_tail(count, format!("{ALL_TRACKS}: {count}")))
        .agent_node(Role::Row, ALL_TRACKS)
}

fn folder_row(
    s: &Luma,
    folder: &Folder,
    count: usize,
    lit: Lit,
    index: usize,
    status: Option<luma_core::agent_links::ChatStatus>,
    renaming: bool,
) -> El {
    let (select_id, menu_id) = (folder.id.clone(), folder.id.clone());
    let label = format!("Folder {}", folder.name);
    place_row(
        lit,
        index,
        format!("library/folder-{}", folder.id),
        IconName::Folder,
    )
    .on_press_tx(move |s: &mut Luma, tx| {
        focus_columns(tx);
        select_place(s, Place::Folder(select_id.clone()));
    })
    .on_secondary_press(move |s: &mut Luma, at, _tx| {
        open_track_menu(
            s,
            Menu::Folder {
                at: (at.x, at.y),
                folder_id: menu_id.clone(),
            },
        );
    })
    .child(if renaming {
        name_field(s, folder)
    } else {
        name_text(folder.name.clone(), 0.85)
    })
    .children(status.map(|status| super::status_dot(status, &label)))
    .children(place_tail(
        count,
        format!(
            "{label}: {count} {}",
            if count == 1 { "track" } else { "tracks" }
        ),
    ))
    .agent_node(Role::Row, label)
}

/// Draft mode gives the field Enter and Escape
/// ahead of the track list's own keys; presses inside it stop here, so placing
/// the caret does not reselect the folder.
fn name_field(s: &Luma, folder: &Folder) -> El {
    float::field()
        .key(format!("library/folder-name-field-{}", folder.id))
        .grow(1.0)
        .min_w(0.0)
        .on_press(|_: &mut Luma| {})
        .child(
            library(s)
                .folder_field
                .view(|s: &mut Luma| &mut library_mut(s).folder_field)
                .key("library/folder-name")
                .draft(true)
                .on_event(|s: &mut Luma, event, _tx| match event {
                    FieldEvent::Submitted | FieldEvent::Blurred => finish_folder_rename(s, true),
                    FieldEvent::Cancelled => finish_folder_rename(s, false),
                    _ => {}
                })
                .build(),
        )
        .agent_node(Role::Input, "Folder name")
}

fn new_folder_row(index: usize) -> El {
    column_row(Lit::Rest, index, "library/new-folder")
        .px(ROW_INSET)
        .on_press(|s: &mut Luma| create_folder(s))
        .child(
            IconName::Plus
                .el(14.)
                .color(glass::ink(glass::TEXT_TERTIARY)),
        )
        .child(name_text(NEW_FOLDER, glass::TEXT_SECONDARY))
        .agent_node(Role::Button, NEW_FOLDER)
}

pub(super) fn menu(state: &Tracks) -> Option<El> {
    match state.menu.as_ref()? {
        Menu::Folder { at, folder_id } => {
            let (rename_id, delete_id) = (folder_id.clone(), folder_id.clone());
            Some(
                ContextMenu::<Luma>::new("library/folder-menu", *at)
                    .item("Rename", move |s, _tx| {
                        start_folder_rename(s, rename_id.clone())
                    })
                    .destructive("Delete folder", move |s, _tx| {
                        request_delete_folder(s, delete_id.clone())
                    })
                    .render(|s, _tx| {
                        close_track_menu(s);
                    }),
            )
        }
        Menu::Track { at, track_id } => Some(track_menu(state, *at, track_id)),
    }
}

/// Ticking a folder stays in the menu, so a track can be put in several
/// folders at once.
fn track_menu(state: &Tracks, at: (f32, f32), track_id: &str) -> El {
    let reprocess_id = track_id.to_string();
    let card = float::popover_card()
        .min_w(TRACK_MENU_WIDTH)
        .child(float::section_heading("Folders").pt(4.))
        .children(state.folders.is_empty().then(|| {
            // A line among a menu's rows, not a picker's empty list.
            float::empty_row("No folders yet").py(6.)
        }))
        .children(state.folders.iter().map(|folder| {
            let linked = folder.track_ids.iter().any(|id| id == track_id);
            let (folder_id, track_id) = (folder.id.clone(), track_id.to_string());
            float::menu_row(
                RowState::Rest,
                format!("library/track-folder-{}", folder.id),
            )
            .on_press(move |s: &mut Luma| set_folder_track(s, &folder_id, &track_id, !linked))
            .child(float::checkbox(linked))
            .child(
                el().grow(1.0)
                    .min_w(0.0)
                    .shrink()
                    .child(float::row_label(folder.name.clone())),
            )
            .agent_node(Role::Checkbox, folder.name.clone())
        }))
        .child(float::divider().my(4.))
        .child(
            float::menu_row(RowState::Rest, "library/track-reprocess")
                .on_press(move |s: &mut Luma| reprocess_track(s, &reprocess_id))
                .child(float::row_label(REPROCESS))
                .agent_node(Role::Button, REPROCESS),
        );
    float::anchored_at(
        "library/track-menu",
        at,
        Dismiss::on_press_out(|s: &mut Luma, _tx: &mut Tx| {
            close_track_menu(s);
        }),
        card.agent_node(Role::Card, "Track folders"),
    )
}
