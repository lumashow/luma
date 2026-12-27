use luma_core::Luma;
use luma_lib::models::background::{BackgroundJob, JobKind, JobState};
use luma_lib::models::sync::SyncSummary;
use luma_ui::float::{self, Dismiss};
use luma_ui::fonts;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{glass, ladder};
use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::pages;
use crate::status::{self, Status};

pub const HEIGHT: f32 = 32.0;

pub struct Item {
    pub id: &'static str,
    pub label: String,
    /// The words stay in the bar's own ink; nothing here is written in red.
    pub attention: bool,
    pub press: Option<fn(&mut Luma, &mut Tx)>,
}

impl Item {
    pub fn new(id: &'static str, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            attention: false,
            press: None,
        }
    }
}

pub fn bar(s: &Luma, cx: &mut Cx<Luma>) -> El {
    let status = s.area::<Status>();
    if status.refusals_open {
        popover("sync-status", refused(status));
    }
    if status.work_open {
        popover("background-work", work(s));
    }
    let left = [sync(s), failure(s)].into_iter().flatten().map(render);
    let right = background(s).map(render);
    row()
        .key("status-bar")
        .w_full()
        .h(HEIGHT)
        .items_center()
        .gap(12.0)
        .px(14.0)
        .fill(glass::window_trim())
        .children(pages::status_left(s, cx))
        .children(left)
        .child(el().grow(1.0))
        .children(right)
        .children(pages::status_right(s, cx))
        .agent_node(Role::Card, "Status bar")
}

fn render(item: Item) -> El {
    let ink = glass::ink(glass::TEXT_TERTIARY);
    let mut out = row()
        .key(format!("status-bar/{}", item.id))
        .items_center()
        .gap(6.0)
        .children(item.attention.then(luma_ui::notice::mark))
        .child(
            text(item.label.clone())
                .font(fonts::sans(12.0, fonts::REGULAR))
                .color(ink),
        );
    out = match item.press {
        Some(press) => out
            .cursor(Cursor::Pointer)
            .on_press_tx(move |s: &mut Luma, tx: &mut Tx| press(s, tx))
            .agent_node(Role::Button, item.label),
        None => out.agent_node(Role::Text, item.label),
    };
    out
}

fn sync(s: &Luma) -> Option<Item> {
    if !s.library.cloud_sync_enabled() {
        return None;
    }
    let shown = s.area::<Status>().sync.shown;
    let mut item = Item::new("sync-status", shown.to_string());
    match shown {
        SyncSummary::UpToDate => return None,
        SyncSummary::UpdateRequired => {
            item.attention = true;
            item.press = Some(|s, tx| {
                s.act(luma_core::Action::CheckForUpdates, tx);
            });
        }
        SyncSummary::NotSaved { .. } => {
            item.attention = true;
            item.press = Some(|s, _| {
                let open = &mut s.area_mut::<Status>().refusals_open;
                *open = !*open;
            });
        }
        SyncSummary::Syncing | SyncSummary::Offline { .. } => {}
    }
    Some(item)
}

fn failure(s: &Luma) -> Option<Item> {
    let text = s.shell.failure.text.clone()?;
    let mut item = Item::new("failure", text);
    item.attention = true;
    item.press = Some(|s, _| s.shell.failure.text = None);
    Some(item)
}

/// While an import runs, the bar says where it stands: its analysis is most
/// of what is running.
fn background(s: &Luma) -> Option<Item> {
    let label = luma_library::import_status(s)
        .or_else(|| s.area::<Status>().background.shown.clone())
        .or_else(|| baking(s))?;
    let mut item = Item::new("background-work", label);
    item.press = Some(|s, _| {
        let open = &mut s.area_mut::<Status>().work_open;
        *open = !*open;
    });
    Some(item)
}

fn baking(s: &Luma) -> Option<String> {
    luma_stage::baking::percent(s).map(|percent| format!("Baking light · {percent}%"))
}

fn popover(id: &'static str, card: El) {
    let dismiss = Dismiss::on_press_out(move |s: &mut Luma, _: &mut Tx| {
        let status = s.area_mut::<Status>();
        match id {
            "sync-status" => status.refusals_open = false,
            _ => status.work_open = false,
        }
    });
    float::mount(float::anchored_above(
        format!("{id}-float"),
        &format!("status-bar/{id}"),
        dismiss,
        card,
    ));
}

fn refused(status: &Status) -> El {
    let rows = status.sync.status.refused.iter().map(|refusal| {
        let what = refusal.describe();
        row()
            .items_center()
            .gap(8.0)
            .child(
                small(what.clone(), ladder::foreground())
                    .grow(1.0)
                    .shrink()
                    .truncate(),
            )
            .child(small(clock(&refusal.at), glass::ink(glass::TEXT_TERTIARY)))
            .agent_node(Role::Text, what)
    });
    float::popover_card()
        .key("sync-refused")
        .w(280.0)
        .gap(8.0)
        .padding(10.0)
        .child(small(
            "The server kept its own version of these.",
            glass::ink(glass::TEXT_SECONDARY),
        ))
        .child(
            col()
                .key("sync-refused-rows")
                .max_h(180.0)
                .scroll(ScrollSpec::default())
                .gap(4.0)
                .children(rows),
        )
        .child(
            row().justify_end().child(
                luma_ui::button("Dismiss", luma_ui::Enabled::Yes)
                    .el()
                    .key("sync-refused-dismiss")
                    .on_press(|s: &mut Luma| status::dismiss_refusals(s))
                    .agent_node(Role::Button, "Dismiss"),
            ),
        )
        .agent_node(Role::Card, "Not saved")
}

fn clock(at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(at).map_or_else(
        |_| at.to_owned(),
        |at| at.with_timezone(&chrono::Local).format("%H:%M").to_string(),
    )
}

fn work(s: &Luma) -> El {
    let jobs = &s.area::<Status>().background.work.jobs;
    let analysis = |state: fn(&JobState) -> bool| {
        jobs.iter()
            .filter(move |job| job.kind == JobKind::Analysis && state(&job.state))
    };
    let mut rows: Vec<El> = Vec::new();
    if let Some(import) = luma_library::import_status(s) {
        let show = luma_ui::button("Show", luma_ui::Enabled::Yes)
            .el()
            .key("background-import-show")
            .on_press_tx(|s: &mut Luma, tx: &mut Tx| {
                s.area_mut::<Status>().work_open = false;
                s.emit(luma_core::Event::ShowTrackImport, tx);
            })
            .agent_node(Role::Button, "Show import");
        rows.push(work_row(&import, false).child(show));
    }
    rows.extend(
        jobs.iter()
            .filter(|job| job.kind != JobKind::Analysis)
            .map(|job| work_row(&job.what, false)),
    );
    if let Some(baking) = baking(s) {
        rows.push(work_row(&baking, false));
        rows.push(work_row("Once for each layout of a venue", true));
    }
    let running: Vec<&BackgroundJob> = analysis(|state| *state == JobState::Running).collect();
    let queued: Vec<&BackgroundJob> = analysis(|state| *state == JobState::Queued).collect();
    rows.extend(running.iter().map(|job| work_row(&with_track(job), false)));
    match (running.len(), queued.as_slice()) {
        (_, []) => {}
        (0, [first, ..]) if first.what != "Queued" => rows.push(work_row(
            &format!("{} queued · {}", tracks(queued.len()), first.what),
            true,
        )),
        (0, _) => rows.push(work_row(&format!("{} queued", tracks(queued.len())), true)),
        (_, queued) => rows.push(work_row(&format!("{} more queued", queued.len()), true)),
    }
    rows.extend(analysis(JobState::is_trouble).map(|job| work_row(&with_track(job), true)));
    float::popover_card()
        .key("background-work")
        .w(280.0)
        .padding(10.0)
        .child(
            col()
                .key("background-work-rows")
                .max_h(320.0)
                .scroll(ScrollSpec::default())
                .gap(6.0)
                .children(rows),
        )
        .agent_node(Role::Card, "Background work")
}

fn with_track(job: &BackgroundJob) -> String {
    match &job.track {
        Some(track) => format!("{} · {track}", job.what),
        None => job.what.clone(),
    }
}

fn tracks(count: usize) -> String {
    if count == 1 {
        "1 track".into()
    } else {
        format!("{count} tracks")
    }
}

fn work_row(line: &str, muted: bool) -> El {
    let ink = if muted {
        glass::TEXT_TERTIARY
    } else {
        glass::TEXT_SECONDARY
    };
    row()
        .items_center()
        .gap(8.0)
        .child(small(line, glass::ink(ink)).grow(1.0).shrink().truncate())
        .agent_node(Role::Row, line.to_owned())
}

fn small(words: impl Into<String>, ink: Color) -> El {
    text(words.into())
        .font(fonts::sans(12.0, fonts::REGULAR))
        .color(ink)
}
