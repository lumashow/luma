//! The panel has no editing mode. The fixture table is never borrowed: what a
//! click on a fixture means does not depend on what the panel is doing.

use std::rc::Rc;

use luma_core::Luma;
use luma_core::shell::Confirm;
use luma_lib::models::groups::FixtureGroupNode;
use luma_ui::Borders as _;
use luma_ui::float;
use luma_ui::menu::ContextMenu;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::Event as FieldEvent;
use luma_ui::{fonts, glass, ladder, rpx};
use rune::{Cursor, Cx, El, PayloadHoverPhase, ScrollSpec, Tx, col, el, row, text};

use crate::page::{self, DraggedFixtures, Patch, plural};
use crate::page_mut;

pub(crate) struct Naming {
    /// The group being renamed, or `None` for a group not made yet.
    id: Option<String>,
    opened_on: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Holds {
    None,
    Some,
    All,
}

/// The stored name is snake_case because a selection is typed by it.
fn spoken(group: &FixtureGroupNode) -> String {
    group.name.replace('_', " ")
}

fn is_partial_group(group: &FixtureGroupNode) -> bool {
    group
        .fixtures
        .iter()
        .any(|f| f.head_count > 0 && (f.heads.len() as i64) < f.head_count)
}

fn group_contains_whole(group: &FixtureGroupNode, fixture_id: &str) -> bool {
    group
        .fixtures
        .iter()
        .find(|f| f.id == fixture_id)
        .is_some_and(|f| f.head_count == 0 || (f.heads.len() as i64) >= f.head_count)
}

fn group_contains_head(group: &FixtureGroupNode, fixture_id: &str, head_index: i64) -> bool {
    group
        .fixtures
        .iter()
        .find(|f| f.id == fixture_id)
        .is_some_and(|f| {
            f.head_count == 0 || f.heads.iter().any(|head| head.head_index == head_index)
        })
}

fn group_contains_spec(group: &FixtureGroupNode, spec: &str) -> bool {
    match spec.rsplit_once(':') {
        Some((fid, h)) => h
            .parse::<i64>()
            .ok()
            .is_some_and(|idx| group_contains_head(group, fid, idx)),
        None => group_contains_whole(group, spec),
    }
}

impl Patch {
    fn group(&self, id: &str) -> Option<&FixtureGroupNode> {
        self.data.as_ref()?.groups.iter().find(|g| g.id == id)
    }

    fn holds(&self, group: &FixtureGroupNode) -> Holds {
        let total = self.selection_count();
        if total == 0 {
            return Holds::None;
        }
        let whole_held = self
            .selected
            .iter()
            .filter(|id| group_contains_whole(group, id))
            .count();
        let head_held = self
            .selected_heads
            .iter()
            .filter(|(fid, h)| group_contains_head(group, fid, *h))
            .count();
        let held = whole_held + head_held;
        if held == 0 {
            Holds::None
        } else if held == total {
            Holds::All
        } else {
            Holds::Some
        }
    }

    fn uses(&self, id: &str) -> Option<usize> {
        let usage = self.data.as_ref()?.usage.as_ref()?;
        Some(
            usage
                .iter()
                .find(|used| used.group_id == id)
                .map_or(0, |used| {
                    used.clips + used.perform_patterns.len() + used.perform_cells
                }),
        )
    }
}

pub(crate) fn select_group(s: &mut Luma, venue: &str, id: &str, extend: bool, tx: &mut Tx) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    let Some(members) = page.group(id).map(|group| group.fixtures.clone()) else {
        return;
    };
    if !extend {
        page.selected.clear();
        page.selected_heads.clear();
        page.active_group = Some(id.to_string());
    } else {
        page.active_group = None;
    }
    for member in members {
        let partial = member.head_count > 0 && (member.heads.len() as i64) < member.head_count;
        if partial {
            for head in member.heads {
                page.selected_heads
                    .insert((member.id.clone(), head.head_index));
            }
        } else {
            page.selected.insert(member.id);
        }
    }
    page.anchor = None;
    page::highlight(s, venue, tx);
}

pub(crate) fn tile_key(id: &str) -> String {
    format!("rig/group-{id}")
}

pub(crate) fn add_fixtures_to_group(
    s: &mut Luma,
    venue: &str,
    id: &str,
    members: Vec<String>,
) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    if page.group_busy || members.is_empty() {
        return;
    }
    let Some(group) = page.group(id) else {
        return;
    };
    let added: Vec<String> = members
        .into_iter()
        .filter(|spec| !group_contains_spec(group, spec))
        .collect();
    if added.is_empty() {
        page.say(format!("Already in {}", spoken(group)));
        return;
    }
    let label = spoken(group);
    let has_cells = added.iter().any(|s| s.contains(':'));
    let noun = if has_cells { "cell" } else { "fixture" };
    let said = format!("Put {} in {label}", plural(added.len(), noun));
    write_group(s, venue, Some(id.to_string()), label, added, Vec::new(), said);
}

fn toggle_membership(s: &mut Luma, venue: &str, id: &str) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    if page.group_busy || !page.has_selection() {
        return;
    }
    let Some(group) = page.group(id) else {
        return;
    };
    let selected = page.selected_member_specs();
    let has_cells = selected.iter().any(|s| s.contains(':'));
    let noun = if has_cells { "cell" } else { "fixture" };
    let (added, removed, said) = if page.holds(group) == Holds::All {
        let said = format!(
            "Took {} out of {}",
            plural(selected.len(), noun),
            spoken(group)
        );
        (Vec::new(), selected, said)
    } else {
        let added: Vec<String> = selected
            .into_iter()
            .filter(|spec| !group_contains_spec(group, spec))
            .collect();
        let said = format!("Put {} in {}", plural(added.len(), noun), spoken(group));
        (added, Vec::new(), said)
    };
    let label = spoken(group);
    write_group(s, venue, Some(id.to_string()), label, added, removed, said);
}

pub(crate) fn name_group(s: &mut Luma, venue: &str, id: Option<String>, tx: &mut Tx) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    if page.group_busy {
        return;
    }
    page.group_menu = None;
    let opened_on = id
        .as_deref()
        .and_then(|id| page.group(id))
        .map(spoken)
        .unwrap_or_default();
    page.name_field.set_text(opened_on.clone());
    page.group_refusal = None;
    page.naming = Some(Naming { id, opened_on });
    tx.focus(NAME_KEY, false);
}

const NAME_KEY: &str = "rig/group-name";

/// Escape puts away a name being typed and makes no group: the Escape
/// ladder drops the draft before the field's blur can commit it.
pub(crate) fn on_action(s: &mut Luma, action: luma_core::Action, _: &mut Tx) -> bool {
    if action != luma_core::Action::DismissOverlay || s.shell.overlay.is_some() {
        return false;
    }
    let Some(luma_core::workspace::Target::Venue { venue }) = s.workspace.active().cloned() else {
        return false;
    };
    let Some(page) = page_mut(s, &venue).filter(|page| page.naming.is_some() && !page.group_busy)
    else {
        return false;
    };
    page.naming = None;
    page.group_refusal = None;
    true
}

fn commit_name(s: &mut Luma, venue: &str) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    if page.group_busy {
        return;
    }
    let Some(naming) = &page.naming else {
        return;
    };
    let label = page.name_field.text().trim().to_string();
    if label.is_empty() || label == naming.opened_on {
        page.naming = None;
        page.group_refusal = None;
        return;
    }
    let id = naming.id.clone();
    let (added, said) = if id.is_some() {
        (Vec::new(), format!("Renamed to {label}"))
    } else {
        let added = page.selected_member_specs();
        let noun = if added.iter().any(|s| s.contains(':')) {
            "cell"
        } else {
            "fixture"
        };
        let said = format!("Made {label} with {}", plural(added.len(), noun));
        (added, said)
    };
    write_group(s, venue, id, label, added, Vec::new(), said);
}

fn write_group(
    s: &mut Luma,
    venue: &str,
    id: Option<String>,
    label: String,
    added: Vec<String>,
    removed: Vec<String>,
    said: String,
) {
    let pending = s
        .library
        .save_venue_group(venue, id.as_deref(), &label, &added, &removed);
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    page.group_busy = true;
    page.group_refusal = None;
    let venue = venue.to_string();
    s.spawn(pending, move |s, result, _| {
        let mut failed = None;
        if let Some(page) = page_mut(s, &venue) {
            page.group_busy = false;
            match result {
                Ok(()) => {
                    page.naming = None;
                    page.say(said);
                }
                Err(error) => match page::refusal(&error) {
                    Some(message) if page.naming.is_some() => {
                        page.group_refusal = Some(message);
                    }
                    _ => failed = Some(error),
                },
            }
        }
        if let Some(error) = failed {
            s.report_failure("The group was not saved", error);
        }
        page::reload(s, venue);
    });
}

fn delete_group(s: &mut Luma, venue: String, id: String) {
    let pending = s.library.delete_venue_group(&id);
    s.spawn(pending, move |s, result, _| {
        if let Err(error) = result {
            s.report_failure("The group was not deleted", error);
        }
        page::reload(s, venue);
    });
}

fn generate_groups(s: &mut Luma, venue: &str) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    if page.group_busy {
        return;
    }
    page.group_busy = true;
    let pending = s.library.generate_venue_groups(venue);
    let venue = venue.to_string();
    s.spawn(pending, move |s, result, _| {
        if let Some(page) = page_mut(s, &venue) {
            page.group_busy = false;
        }
        if let Err(error) = result {
            s.report_failure("Groups were not generated", error);
        }
        page::reload(s, venue);
    });
}

pub(crate) fn pool_body(page: &Patch, cx: &mut Cx<Luma>) -> El {
    let making = page.naming.as_ref().is_some_and(|n| n.id.is_none());
    let clear_venue = page.venue_id.clone();
    let Some(data) = &page.data else {
        return el().grow(1.0).agent_node(Role::Card, "Venue groups");
    };
    let width = cx
        .layout_size("rig/venue-groups-scroll")
        .map_or(560.0, |[w, _]| w);
    let pad = 12.0;
    let gap = 8.0;
    let inner = (width - pad * 2.0).max(240.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let columns = ((inner / 184.0).floor() as usize).clamp(2, 5);
    #[allow(clippy::cast_precision_loss)]
    let tile_w = ((inner - gap * (columns.saturating_sub(1)) as f32) / columns as f32)
        .floor()
        .max(110.0);

    let mut body = col()
        .key("rig/venue-groups-scroll")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .scroll(ScrollSpec::default())
        .padding(rpx(pad))
        .gap(rpx(gap))
        .on_press_tx(move |s: &mut Luma, tx| page::clear_selection(s, &clear_venue, tx));
    if data.groups.is_empty() && !making {
        let venue = page.venue_id.clone();
        body = body
            .child(float::empty_row(
                "No groups yet. Select fixtures, then New group.",
            ))
            .child(
                el().key("rig/generate-groups-wrap").px(rpx(8.0)).child(
                    float::btn("Generate from stage", "rig/generate-groups")
                        .on_press(move |s: &mut Luma| generate_groups(s, &venue))
                        .agent_node(Role::Button, "Generate groups from stage")
                        .agent_disabled(page.group_busy),
                ),
            );
    } else {
        // Put the new-group card right inside the grid as the next tile.
        let mut tiles: Vec<El> = data
            .groups
            .iter()
            .map(|group| group_tile(page, group, tile_w))
            .collect();
        if making {
            tiles.push(new_group(page, tile_w));
        }
        let mut row_index = 0usize;
        let mut iter = tiles.into_iter();
        loop {
            let mut grid_row = row()
                .key(format!("rig/group-grid-row-{row_index}"))
                .w_full()
                .gap(rpx(gap));
            let mut count = 0;
            for _ in 0..columns {
                if let Some(tile) = iter.next() {
                    grid_row = grid_row.child(tile);
                    count += 1;
                }
            }
            if count == 0 {
                break;
            }
            body = body.child(grid_row);
            row_index += 1;
        }
    }
    if let Some((id, at)) = &page.group_menu {
        luma_ui::float::mount(group_menu(page, id, *at));
    }
    body.agent_node(Role::Card, "Venue groups")
}

fn name_field(page: &Patch) -> El {
    let venue = page.venue_id.clone();
    let lens_venue = page.venue_id.clone();
    let field = page
        .name_field
        .view(move |s: &mut Luma| name_field_of(s, &lens_venue))
        .key(NAME_KEY)
        .on_event(move |s: &mut Luma, event, _tx: &mut Tx| {
            if matches!(event, FieldEvent::Submitted | FieldEvent::Blurred) {
                commit_name(s, &venue);
            }
        })
        .build();
    let mut column = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(rpx(4.0))
        .child(luma_ui::field().w_full().child(field));
    if let Some(refusal) = &page.group_refusal {
        column = column.child(luma_ui::notice::line(refusal.clone()));
    }
    column.agent_node(Role::Input, "Group name")
}

fn name_field_of<'a>(s: &'a mut Luma, venue: &str) -> &'a mut luma_ui::text_input::TextInput {
    let rig = crate::rig(s);
    if rig.pages.contains_key(venue) {
        &mut rig.pages.get_mut(venue).expect("checked above").name_field
    } else {
        &mut rig.spare
    }
}

fn new_group(page: &Patch, tile_w: f32) -> El {
    let sub = if !page.has_selection() {
        "Starts empty".to_string()
    } else if page.selected.is_empty() {
        format!("With {}", plural(page.selected_heads.len(), "cell"))
    } else {
        format!("With {}", plural(page.selection_count(), "selected"))
    };
    col()
        .key("rig/group-new-tile")
        .w(tile_w)
        .min_h(rpx(62.0))
        .gap(rpx(6.0))
        .px(rpx(12.0))
        .py(rpx(10.0))
        .radius(rpx(8.0))
        .fill(glass::wash(0.05))
        .border_all(1.0, ladder::accent().alpha(0.6))
        .child(name_field(page))
        .child(float::row_subtitle(&sub))
        .agent_node(Role::Row, "New group")
}

fn group_tile(page: &Patch, group: &FixtureGroupNode, tile_w: f32) -> El {
    let id = group.id.clone();
    let name = spoken(group);
    let holds = page.holds(group);
    let shown = page.active_group.as_deref() == Some(group.id.as_str());
    let drop_target = page.dragging_fixtures
        && page.drag_over_group.as_deref() == Some(group.id.as_str());
    let renaming = page
        .naming
        .as_ref()
        .is_some_and(|naming| naming.id.as_deref() == Some(group.id.as_str()));

    let meta = if drop_target {
        "Drop to add".to_string()
    } else {
        let mut s = if is_partial_group(group) {
            let cells: usize = group.fixtures.iter().map(|f| f.heads.len().max(1)).sum();
            format!(
                "{} · {}",
                plural(cells, "cell"),
                plural(group.fixtures.len(), "fixture")
            )
        } else {
            plural(group.fixtures.len(), "fixture")
        };
        match page.uses(&group.id) {
            Some(0) => s.push_str(" · unused"),
            Some(uses) => s.push_str(&format!(" · {}", plural(uses, "use"))),
            None => {}
        }
        s
    };

    let (fill, border) = if drop_target {
        (ladder::accent().alpha(0.16), ladder::accent())
    } else if shown {
        (glass::card_selected_bg(), ladder::foreground_alpha(0.28))
    } else {
        (glass::wash(0.025), glass::hairline(0.10))
    };

    let menu_venue = page.venue_id.clone();
    let menu_id = id.clone();
    let hover_venue = page.venue_id.clone();
    let hover_id = id.clone();
    let drop_venue = page.venue_id.clone();
    let drop_id = id.clone();
    let accept_venue = page.venue_id.clone();

    let mut tile = luma_ui::instant_paint(col())
        .key(tile_key(&id))
        .w(tile_w)
        .min_h(rpx(62.0))
        .px(rpx(12.0))
        .py(rpx(10.0))
        .gap(rpx(6.0))
        .radius(rpx(8.0))
        .fill(fill)
        .border_all(1.0, border)
        .accepts_payload(move |_: &Luma, payload| {
            payload
                .downcast_ref::<DraggedFixtures>()
                .is_some_and(|drag| drag.venue_id == accept_venue)
        })
        .on_payload_hover(move |s: &mut Luma, hover, _| match hover.phase() {
            PayloadHoverPhase::Enter | PayloadHoverPhase::Over => {
                page::set_drag_over_group(s, &hover_venue, Some(hover_id.clone()));
            }
            PayloadHoverPhase::Leave => {
                if crate::rig_ref(s)
                    .pages
                    .get(&hover_venue)
                    .is_some_and(|p| p.drag_over_group.as_deref() == Some(hover_id.as_str()))
                {
                    page::set_drag_over_group(s, &hover_venue, None);
                }
            }
        })
        .on_payload_drop_as::<Luma, DraggedFixtures>(move |s, payload, _, _| {
            page::set_dragging_fixtures(s, &drop_venue, false);
            if payload.venue_id == drop_venue {
                add_fixtures_to_group(s, &drop_venue, &drop_id, payload.members.clone());
            }
        })
        .on_secondary_press(move |s: &mut Luma, at, _| {
            if let Some(page) = page_mut(s, &menu_venue) {
                page.group_menu = Some((menu_id.clone(), (at.x, at.y)));
            }
        });
    if !shown && !drop_target {
        tile = tile.hover_fill(glass::glass_hover());
    }

    if renaming {
        return tile
            .child(name_field(page))
            .agent_node(Role::Row, format!("Group {name}"));
    }

    let mut top = row().w_full().min_w(0.0).items_center().gap(rpx(8.0));
    let (venue, pick_id) = (page.venue_id.clone(), id.clone());
    top = top.child(
        text(name.clone())
            .grow(1.0)
            .min_w(0.0)
            .truncate()
            .font(fonts::sans(rpx(13.0), fonts::SEMIBOLD))
            .color(ladder::foreground()),
    );

    if page.has_selection() {
        let count = plural(
            page.selection_count(),
            if page.selected.is_empty() {
                "selected cell"
            } else {
                "selected item"
            },
        );
        let (mark, does) = match holds {
            Holds::All => (float::checkbox(true), format!("Take {count} out of {name}")),
            Holds::Some => (float::checkbox_partial(), format!("Put {count} in {name}")),
            Holds::None => (float::checkbox(false), format!("Put {count} in {name}")),
        };
        let (toggle_venue, toggle_id) = (page.venue_id.clone(), id.clone());
        top = top.child(
            mark.key(format!("rig/group-holds-{id}"))
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut Luma| toggle_membership(s, &toggle_venue, &toggle_id))
                .agent_node(Role::Checkbox, does)
                .agent_focused(holds == Holds::All)
                .agent_disabled(page.group_busy),
        );
    }

    tile.cursor(Cursor::Pointer)
        .on_press_tx(move |s: &mut Luma, tx| {
            let mods = tx.mods();
            let extend = mods.primary() || mods.shift;
            select_group(s, &venue, &pick_id, extend, tx);
        })
        .child(top)
        .child(
            text(meta)
                .truncate()
                .font(fonts::sans(rpx(11.5), fonts::REGULAR))
                .color(if drop_target {
                    ladder::accent()
                } else {
                    ladder::foreground_alpha(0.50)
                }),
        )
        .agent_node(Role::Button, format!("Select group {name}"))
        .agent_focused(shown)
}

fn group_menu(page: &Patch, id: &str, at: (f32, f32)) -> El {
    let (rename_venue, rename_id) = (page.venue_id.clone(), id.to_string());
    let (remove_venue, remove_id) = (page.venue_id.clone(), id.to_string());
    let consequence = deleting(page, id);
    let closed_venue = page.venue_id.clone();
    ContextMenu::<Luma>::new("rig/group-menu", at)
        .item("Rename", move |s: &mut Luma, tx| {
            name_group(s, &rename_venue, Some(rename_id.clone()), tx);
        })
        .separator()
        .destructive("Delete group", move |s: &mut Luma, _| {
            if let Some(page) = page_mut(s, &remove_venue) {
                page.group_menu = None;
            }
            let (venue, id) = (remove_venue.clone(), remove_id.clone());
            s.ask(Confirm {
                title: "Delete group?".into(),
                body: consequence.clone(),
                verb: "Delete group".into(),
                destructive: true,
                then: Rc::new(move |s, _| delete_group(s, venue.clone(), id.clone())),
            });
        })
        .render(move |s: &mut Luma, _| page::close_menus(s, &closed_venue))
}

/// A selection names the group itself, so everything that selects it is left
/// selecting nothing in its place: the sentence says how much that is, or
/// that it could not be counted — never that nothing uses it when that is
/// not known.
fn deleting(page: &Patch, id: &str) -> String {
    let Some(usage) = page.data.as_ref().and_then(|data| data.usage.as_ref()) else {
        return "Could not check which scores use this group. Anything that selects it will \
                light nothing there. The fixtures stay in the venue."
            .into();
    };
    let Some(used) = usage.iter().find(|used| used.group_id == id) else {
        return "Nothing selects this group. The fixtures stay in the venue.".into();
    };
    let mut places = Vec::new();
    if used.clips > 0 {
        places.push(format!(
            "{} across {}",
            plural(used.clips, "time"),
            plural(used.scores.len(), "score")
        ));
    }
    if !used.perform_patterns.is_empty() {
        places.push(format!(
            "by {}",
            plural(used.perform_patterns.len(), "Perform pattern")
        ));
    }
    if used.perform_cells > 0 {
        places.push(format!(
            "on {}",
            plural(used.perform_cells, "Perform group cell")
        ));
    }
    format!(
        "It is used {}. Deleting this group will break them: each will light nothing there. \
         The fixtures stay in the venue.",
        places.join(", ")
    )
}
