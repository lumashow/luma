//! After Zeron's compact picker (`zeronsh/zeron` at 68c7ea2,
//! `crates/ui/src/pickers/compact.rs`).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::time::Instant;

use luma_core::Luma;
use luma_lib::agent::{
    engine::catalog::{ModelChoice, Selection, Service, lacks_tools},
    engine::plan_usage::{self, PlanUsage},
    model::MODELS,
};
use luma_ui::Borders as _;
use luma_ui::color::rgb;
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use luma_ui::text_input::{self, TextInput};
use luma_ui::{fonts, glass, ladder, motion, radius};
use rune::{
    Color, Cursor, Cx, El, GrowthSpec, Icon, Key, KeyEvent, Phase, ScrollSpec, Tx, col, el, row,
    text,
};

use crate::panel::Panel;
use crate::transcript::style;
use crate::{Agent, PanelKey, panel, panel_mut};

/// As Zeron's.
const CARD_WIDTH: f32 = 256.;
/// Rows and buttons sit this far inside the card's edge, so their corners
/// ([`radius::ROW`]) are concentric with its own ([`radius::CARD`]).
const INSET: f32 = 4.;
const TEXT_INSET: f32 = 8.;
const SLIDER_WIDTH: f32 = CARD_WIDTH - 2. * (INSET + TEXT_INSET);
/// Zeron's cooldown.
const CLI_REREAD: std::time::Duration = std::time::Duration::from_secs(60);
const SLIDER_HEIGHT: f32 = 24.;
const WELL: f32 = 18.;
const WELL_TOP: f32 = (SLIDER_HEIGHT - WELL) / 2.;
const TITLE_HEIGHT: f32 = 48.;
const TITLE_HEIGHT_SINGLE: f32 = 36.;
/// The row and the gap under it are one pitch, so a scroll offset names a
/// row.
const ROW_HEIGHT: f32 = 32.;
const ROW_PITCH: f32 = ROW_HEIGHT + 2.;
const LIST_ROWS: usize = 7;
const BAR_HEIGHT: f32 = ROW_HEIGHT + 2. * INSET;
const SEARCH_HEIGHT: f32 = 40.;
const TITLE_SIZE: f32 = 15.;
const NAME_SIZE: f32 = 13.;
const ROW_SIZE: f32 = 13.;
const SEARCH_SIZE: f32 = 13.5;
const SEARCH_PLACEHOLDER: &str = "Search models…";
/// What a model whose list says it calls no tools is marked with: the agent
/// works through tools, so it can talk but not change the show.
const NO_TOOLS: &str = "No tool use";

#[derive(Clone)]
struct Row {
    service: Service,
    model: ModelChoice,
    shared_name: bool,
}

impl Row {
    fn is(&self, selection: &Selection) -> bool {
        self.service == selection.service && self.model.matches(&selection.model)
    }

    fn key(&self) -> String {
        format!("model-{:?}-{}", self.service, self.model.id)
    }
}

enum Scroll {
    Top(usize, usize),
    Center(usize),
}

pub struct ModelPicker {
    agent: Agent,
    open: bool,
    expanded: bool,
    preview: Option<f32>,
    dragging: bool,
    read_at: HashMap<Service, Instant>,
    catalogs: HashMap<Service, Result<Vec<ModelChoice>, String>>,
    loading: HashSet<Service>,
    /// `None` for a read that failed, and no entry until the first read lands.
    usage: HashMap<Service, Option<PlanUsage>>,
    /// Past the look-up, the chip's label changes only when a fresh read
    /// lands.
    looked_up: HashSet<Service>,
    search: TextInput,
    list: float::Picker<Row>,
    /// The virtual list keeps its row keys while this holds.
    revision: u64,
    top: usize,
}

impl ModelPicker {
    pub(crate) fn new(agent: Agent) -> Self {
        let mut search = TextInput::search(SEARCH_PLACEHOLDER);
        search.set_text_size(SEARCH_SIZE);
        Self {
            agent,
            open: false,
            expanded: false,
            preview: None,
            dragging: false,
            read_at: HashMap::new(),
            catalogs: HashMap::new(),
            loading: HashSet::new(),
            usage: HashMap::new(),
            looked_up: HashSet::new(),
            search,
            list: float::Picker::new(matches),
            revision: 0,
            top: 0,
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.preview = None;
        self.dragging = false;
        self.search.blur();
    }

    pub(crate) fn settle_effort(&mut self) {
        self.preview = None;
    }

    /// Until the label settles, the chip shows a stand-in name of another
    /// width.
    pub(crate) fn label_settled(&self, selection: &Selection) -> bool {
        let service = &selection.service;
        self.catalogs.contains_key(service)
            || !self.loading.contains(service)
            || self.looked_up.contains(service)
    }

    /// A list that lands mid-browse must not move the cursor.
    fn sync(&mut self, selection: Option<&Selection>) -> Option<Scroll> {
        let shown = self.shown(selection);
        let on = self.list.current().map(Row::key);
        // A cursor still where the models opened it — on the chosen model, or
        // on nothing yet — follows the chosen model as lists land above it.
        let anchored = self.list.query().trim().is_empty()
            && match (self.list.current(), &shown) {
                (None, _) => true,
                (Some(row), Some(selection)) => row.is(selection),
                (Some(_), None) => false,
            };
        let mut names: HashMap<&str, HashSet<Service>> = HashMap::new();
        for (service, models) in self.held() {
            for model in models {
                names.entry(&model.label).or_default().insert(service);
            }
        }
        let names = &names;
        let rows = self
            .held()
            .flat_map(|(service, models)| {
                models.iter().map(move |model| Row {
                    service,
                    model: model.clone(),
                    shared_name: names.get(model.label.as_str()).is_some_and(|s| s.len() > 1),
                })
            })
            .collect();
        self.list.set_rows(rows);
        self.list.set_query(self.search.text().to_string());
        self.revision += 1;
        if anchored && self.expanded {
            return self.seek(selection);
        }
        if let Some(on) = on {
            self.list.seek(|row| row.key() == on);
        }
        None
    }

    fn held(&self) -> impl Iterator<Item = (Service, &Vec<ModelChoice>)> + '_ {
        Service::ALL
            .into_iter()
            .filter_map(|service| match self.catalogs.get(&service) {
                Some(Ok(models)) => Some((service, models)),
                _ => None,
            })
    }

    fn set_query(&mut self, query: String) {
        self.list.set_query(query);
        self.revision += 1;
    }

    fn clear_search(&mut self) {
        self.search.set_text("");
        self.set_query(String::new());
    }

    /// As Zeron's `show_compact_list`.
    fn seek(&mut self, selection: Option<&Selection>) -> Option<Scroll> {
        let selection = self.shown(selection)?;
        let Some(at) = self.list.seek(|row| row.is(&selection)) else {
            return Some(Scroll::Top(0, 0));
        };
        let start = self
            .groups()
            .into_iter()
            .rev()
            .find(|(_, start)| *start <= at)
            .map_or(0, |(_, start)| start);
        Some(if at - start < LIST_ROWS - 2 {
            Scroll::Top(start, usize::from(start > 0))
        } else {
            Scroll::Center(at)
        })
    }

    fn groups(&self) -> Vec<(Service, usize)> {
        if !self.list.query().trim().is_empty() {
            return Vec::new();
        }
        let mut groups: Vec<(Service, usize)> = Vec::new();
        for (at, row) in self.list.shown().enumerate() {
            if groups.last().is_none_or(|(last, _)| *last != row.service) {
                groups.push((row.service, at));
            }
        }
        groups
    }

    fn resolve(&self, selection: &Selection) -> Selection {
        match self.catalogs.get(&selection.service) {
            Some(Ok(models)) => selection.clone().resolve(models),
            _ => selection.clone(),
        }
    }

    fn shown(&self, selection: Option<&Selection>) -> Option<Selection> {
        selection.map(|s| self.resolve(s))
    }

    fn model(&self, selection: &Selection) -> Option<&ModelChoice> {
        self.catalogs
            .get(&selection.service)?
            .as_ref()
            .ok()?
            .iter()
            .find(|model| model.matches(&selection.model))
    }

    /// The chosen model's name when it cannot see pictures.
    pub(crate) fn refuses_images(&self, selection: &Selection) -> Option<String> {
        let selection = self.resolve(selection);
        let model = self.model(&selection);
        (!luma_lib::agent::engine::catalog::takes_images(model))
            .then(|| model.map_or_else(|| "This model".to_string(), |model| model.label.clone()))
    }

    fn efforts(&self, selection: &Selection) -> Vec<String> {
        self.model(selection)
            .map(|model| model.effort_levels.clone())
            .unwrap_or_default()
    }

    fn level_index(&self, selection: &Selection, levels: &[String]) -> usize {
        let effort = self
            .model(selection)
            .and_then(|model| model.effort(selection.effort.as_deref()));
        levels
            .iter()
            .position(|level| Some(level) == effort.as_ref())
            .unwrap_or(0)
    }

    fn label(&self, selection: &Selection) -> String {
        let selection = &self.resolve(selection);
        self.model(selection)
            .map(|model| model.label.clone())
            .or_else(|| {
                MODELS
                    .iter()
                    .find(|model| Some(model.key) == selection.model.as_deref())
                    .map(|model| model.display.into())
            })
            .unwrap_or_else(|| {
                selection
                    .model
                    .clone()
                    .unwrap_or_else(|| selection.service.label().into())
            })
    }

    /// Landing on another level is a detent: the trackpad taps, once per
    /// level crossed, whether a drag, a press or a key moved it.
    fn preview_level(&mut self, selection: Option<&Selection>, fraction: f32, tx: &mut Tx) {
        let Some(selection) = self.shown(selection) else {
            return;
        };
        let levels = self.efforts(&selection);
        let shown = self
            .preview
            .map(|fraction| effort_index(fraction, levels.len()))
            .unwrap_or_else(|| self.level_index(&selection, &levels));
        if effort_index(fraction, levels.len()) != shown {
            luma_ui::haptics::selection_step(tx);
        }
        self.preview = Some(fraction);
    }
}

fn locked(p: &Panel) -> bool {
    p.is_streaming() || p.selection_saving
}

fn scoped(key: &PanelKey, name: &str) -> String {
    format!("{}/{name}", key.scope())
}

fn focus_key(key: &PanelKey) -> String {
    scoped(key, "model-picker-focus")
}

fn list_key(key: &PanelKey) -> String {
    scoped(key, "model-list")
}

fn scroll_to(tx: &mut Tx, key: &PanelKey, count: usize, scroll: Scroll) {
    let y = match scroll {
        Scroll::Top(start, before) => start.saturating_sub(before) as f32 * ROW_PITCH,
        Scroll::Center(at) => {
            let viewport = count.clamp(1, LIST_ROWS) as f32 * ROW_PITCH;
            (at as f32 * ROW_PITCH - (viewport - ROW_PITCH) / 2.).max(0.)
        }
    };
    tx.scroll_to_instant(list_key(key), 0., y);
}

fn toggle(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    if p.model_picker.open {
        dismiss(s, key);
        return;
    }
    let Some(service) = p.selection.as_ref().map(|s| s.service) else {
        return;
    };
    if locked(p) {
        return;
    }
    let picker = &mut p.model_picker;
    picker.open = true;
    picker.expanded = false;
    picker.clear_search();
    // Rune lays an anchored card out only after the commit that mounts it, so
    // a plain `focus` finds nothing to focus.
    tx.focus_when_shown(focus_key(key), false);
    browse(s, key, service);
    clamp_effort(s, key, tx);
}

/// The list is read again each time it is asked for — the picker asks
/// each time it opens — and the rows already held, or saved on disk from
/// the last launch, show while it is read, so the list is never blank
/// while it refreshes. A CLI's list is not read twice within
/// [`CLI_REREAD`]: asking means starting the CLI.
pub(crate) fn browse(s: &mut Luma, key: &PanelKey, service: Service) {
    read_usage(s, key, service);
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let picker = &mut p.model_picker;
    let held = matches!(picker.catalogs.get(&service), Some(Ok(_)));
    // A provider's list is a cheap read; only a CLI's is rationed.
    let fresh = held
        && service.provider().is_none()
        && picker
            .read_at
            .get(&service)
            .is_some_and(|at| at.elapsed() < CLI_REREAD);
    if fresh || !picker.loading.insert(service) {
        return;
    }
    picker.read_at.insert(service, Instant::now());
    if !held {
        // A previous error, cleared so the retry reads as loading.
        picker.catalogs.remove(&service);
    }
    let saved = (!held).then(|| picker.agent.cached_models(service));
    let pending = picker.agent.models(service);
    let key = key.clone();
    match saved {
        // The fresh read is taken only after the saved one, so it always
        // wins.
        Some(saved) => s.spawn(saved, move |s, saved, tx| {
            if let Some(p) = panel_mut(s, &key) {
                p.model_picker.looked_up.insert(service);
                let held = matches!(p.model_picker.catalogs.get(&service), Some(Ok(_)));
                if let Some(models) = saved.filter(|_| !held) {
                    receive(s, &key, service, Ok(models), tx);
                }
            }
            fetch(s, key, service, pending);
        }),
        None => {
            picker.looked_up.insert(service);
            fetch(s, key, service, pending);
        }
    }
}

fn fetch(
    s: &Luma,
    key: PanelKey,
    service: Service,
    pending: impl Future<Output = Result<Vec<ModelChoice>, String>> + Send + 'static,
) {
    s.spawn(pending, move |s, result, tx| {
        if let Some(p) = panel_mut(s, &key) {
            p.model_picker.loading.remove(&service);
        }
        receive(s, &key, service, result, tx);
    });
}

/// Only a service that reports usage is asked, and its line has its
/// place on the panel from the start, so a reading that lands changes
/// the words and never the card's height.
fn read_usage(s: &mut Luma, key: &PanelKey, service: Service) {
    if !plan_usage::reported_by(service) {
        return;
    }
    let Some(p) = panel(s, key) else {
        return;
    };
    let pending = p.model_picker.agent.plan_usage(service);
    let key = key.clone();
    s.spawn(pending, move |s, result, _| {
        let usage = match result {
            Ok(usage) => usage,
            Err(error) => {
                log::warn!("[agent] {} usage unavailable: {error}", service.label());
                None
            }
        };
        let Some(p) = panel_mut(s, &key) else {
            return;
        };
        let usages = &mut p.model_picker.usage;
        // A failed read keeps the last reading.
        if usage.is_some() || !matches!(usages.get(&service), Some(Some(_))) {
            usages.insert(service, usage);
        }
    });
}

/// A failed refresh keeps the rows already shown: a stale list is more
/// use than an error in its place.
fn receive(
    s: &mut Luma,
    key: &PanelKey,
    service: Service,
    result: Result<Vec<ModelChoice>, String>,
    tx: &mut Tx,
) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let selection = p.selection.clone();
    let picker = &mut p.model_picker;
    if result.is_ok() || !matches!(picker.catalogs.get(&service), Some(Ok(_))) {
        picker.catalogs.insert(service, result);
    }
    if let Some(scroll) = picker.sync(selection.as_ref()) {
        scroll_to(tx, key, picker.list.shown().len(), scroll);
    }
    if selection.map(|s| s.service) == Some(service) {
        clamp_effort(s, key, tx);
    }
}

fn dismiss(s: &mut Luma, key: &PanelKey) {
    if let Some(p) = panel_mut(s, key) {
        p.model_picker.close();
        p.composer.input.focus();
    }
}

fn open_out(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    if p.selection.is_none() {
        return;
    }
    p.model_picker.expanded = true;
    for service in Service::ALL {
        browse(s, key, service);
    }
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let selection = p.selection.clone();
    let picker = &mut p.model_picker;
    picker.sync(selection.as_ref());
    if let Some(scroll) = picker.seek(selection.as_ref()) {
        scroll_to(tx, key, picker.list.shown().len(), scroll);
    }
    picker.search.focus();
}

fn fold(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let picker = &mut p.model_picker;
    picker.expanded = false;
    picker.clear_search();
    picker.search.blur();
    tx.focus(focus_key(key), false);
}

fn jump(s: &mut Luma, key: &PanelKey, start: usize, tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let list = &mut p.model_picker.list;
    let at = list.get(start).map(Row::key);
    list.seek(|row| Some(row.key()) == at);
    tx.scroll_to_instant(list_key(key), 0., start as f32 * ROW_PITCH);
}

fn step(s: &mut Luma, key: &PanelKey, delta: isize, tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let list = &mut p.model_picker.list;
    if let Some(row) = list.step(delta).and_then(|at| list.get(at)) {
        tx.scroll_into_view_in(list_key(key), row.key());
    }
}

fn pick(s: &mut Luma, key: &PanelKey, row: &Row, tx: &mut Tx) {
    let Some(selection) = panel(s, key).and_then(|p| p.selection.clone()) else {
        return;
    };
    let chosen = row.model.selection(row.service, &selection);
    crate::panel::select_model(s, key, chosen, tx);
    fold(s, key, tx);
}

fn choose_current(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let row = panel(s, key).and_then(|p| p.model_picker.list.current().cloned());
    if let Some(row) = row {
        pick(s, key, &row, tx);
    }
}

/// A model runs at one of its own levels: a saved level it does not offer
/// (or none) becomes its default, as Zeron's picker clamps a model moved
/// to. A selection that names no model follows its service's first row
/// until a pick names one, and a turn clamps its level as it resolves it.
fn clamp_effort(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let Some(p) = panel(s, key) else {
        return;
    };
    let Some(selection) = p.selection.clone() else {
        return;
    };
    if !p.model_picker.open || locked(p) {
        return;
    }
    let Some(model) = p.model_picker.model(&selection) else {
        return;
    };
    let effort = model.effort(selection.effort.as_deref());
    if effort != selection.effort {
        crate::panel::select_model(
            s,
            key,
            Selection {
                effort,
                ..selection
            },
            tx,
        );
    }
}

fn commit_effort(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let shown = p.model_picker.shown(p.selection.as_ref());
    let picker = &mut p.model_picker;
    picker.dragging = false;
    let (Some(fraction), Some(mut selection)) = (picker.preview, shown) else {
        return;
    };
    let levels = picker.efforts(&selection);
    let index = effort_index(fraction, levels.len());
    let Some(level) = levels.get(index) else {
        return;
    };
    // The drag followed the pointer; letting go settles on the level.
    picker.preview = Some(index as f32 / levels.len().saturating_sub(1).max(1) as f32);
    selection.effort = Some(level.clone());
    crate::panel::select_model(s, key, selection, tx);
}

fn step_effort(s: &mut Luma, key: &PanelKey, pressed: &Key, tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    // A level picked while the last one saves is queued behind it.
    if p.model_picker.expanded || p.is_streaming() {
        return;
    }
    let selection = p.selection.clone();
    let picker = &mut p.model_picker;
    let Some(shown) = picker.shown(selection.as_ref()) else {
        return;
    };
    let levels = picker.efforts(&shown);
    if levels.len() < 2 {
        return;
    }
    let index = picker
        .preview
        .map(|fraction| effort_index(fraction, levels.len()))
        .unwrap_or_else(|| picker.level_index(&shown, &levels));
    let next = match pressed {
        Key::Home => 0,
        Key::End => levels.len() - 1,
        Key::Left => index.saturating_sub(1),
        _ => (index + 1).min(levels.len() - 1),
    };
    picker.preview_level(
        selection.as_ref(),
        next as f32 / (levels.len() - 1) as f32,
        tx,
    );
    commit_effort(s, key, tx);
}

fn on_key(s: &mut Luma, key: &PanelKey, event: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(expanded) = panel(s, key).map(|p| p.model_picker.expanded) else {
        return false;
    };
    match &event.key {
        Key::Escape if expanded => fold(s, key, tx),
        Key::Escape => dismiss(s, key),
        Key::Left | Key::Right | Key::Home | Key::End if !expanded => {
            step_effort(s, key, &event.key, tx)
        }
        Key::Up if expanded => step(s, key, -1, tx),
        Key::Down if expanded => step(s, key, 1, tx),
        Key::Enter if expanded => choose_current(s, key, tx),
        Key::Up | Key::Down => {
            open_out(s, key, tx);
            step(s, key, if event.key == Key::Up { -1 } else { 1 }, tx);
        }
        Key::Enter => open_out(s, key, tx),
        _ => match typed(event).filter(|_| !expanded) {
            Some(typed) => {
                open_out(s, key, tx);
                if let Some(p) = panel_mut(s, key) {
                    let picker = &mut p.model_picker;
                    let query = format!("{}{typed}", picker.search.text());
                    picker.search.set_text(query.clone());
                    picker.set_query(query);
                }
                tx.scroll_to_instant(list_key(key), 0., 0.);
            }
            None => return false,
        },
    }
    true
}

fn typed(event: &KeyEvent) -> Option<&str> {
    if event.mods.cmd || event.mods.ctrl {
        return None;
    }
    match &event.key {
        Key::Text(text) if !text.is_empty() && text.chars().all(|c| !c.is_control()) => {
            Some(text.as_str())
        }
        _ => None,
    }
}

pub(crate) fn chip(
    s: &Luma,
    key: &PanelKey,
    selection: &Selection,
    disabled: bool,
    cx: &mut Cx<Luma>,
) -> El {
    let Some(p) = panel(s, key) else {
        return el();
    };
    let picker = &p.model_picker;
    let selection = &picker.resolve(selection);
    let label = picker.label(selection);
    let trigger = scoped(key, "thread-model");
    let mut chip = float::chip()
        .key(trigger.clone())
        .max_w(220.)
        .child(model_logo(selection.service, selection.model.as_deref()))
        .child(
            float::chip_label(label.clone())
                .truncate()
                .shrink()
                .min_w(0.),
        );
    if let Some(effort) = selection.effort.as_deref() {
        chip = chip.child(
            text(effort_label(effort))
                .font(fonts::sans(luma_ui::rpx(12.), fonts::MEDIUM))
                .color(ladder::muted_foreground()),
        );
    }
    if disabled {
        chip = chip.opacity(0.5);
    }
    let toggled = key.clone();
    let chip = chip
        // The press leaves the keyboard here until the card is laid out;
        // Arrange hands a keyboard nobody holds to the timeline, which would
        // drop the card's pending focus.
        .focusable(true)
        .on_press_tx(move |s: &mut Luma, tx| toggle(s, &toggled, tx))
        .agent_node_with(
            Role::Select,
            format!("{} · {label}", selection.service.label()),
            NodeFlags::disabled(disabled),
        );
    if let (true, Some(shown)) = (picker.open, picker.shown(p.selection.as_ref())) {
        let dismissed = key.clone();
        float::mount(float::anchored_above(
            scoped(key, "thread-model-menu"),
            &trigger,
            Dismiss::on_press_out(move |s: &mut Luma, _: &mut Tx| dismiss(s, &dismissed)),
            card(p, &shown, locked(p), cx.is_reduced_motion()),
        ));
    }
    chip
}

fn card(p: &Panel, selection: &Selection, disabled: bool, reduced: bool) -> El {
    let key = &p.key;
    let picker = &p.model_picker;
    let page = if picker.expanded {
        col()
            .key(scoped(key, "picker-models"))
            .w(CARD_WIDTH)
            .child(bar(p))
            .child(search_row(p))
            .children(failures(p))
            .child(list_body(p))
    } else {
        col()
            .key(scoped(key, "picker-panel"))
            .w(CARD_WIDTH)
            .child(panel_page(p, selection, disabled, reduced))
    };
    let keys = key.clone();
    col()
        .key(focus_key(key))
        .w(CARD_WIDTH)
        .focusable(true)
        .on_key(move |s: &mut Luma, event: &KeyEvent, tx| on_key(s, &keys, event, tx))
        // TODO(ui-float): `float::anchored_*` lands every change of the
        // frosted plate at once, so a box springing inside it would drift from
        // its glass; the pages swap with a fade until the float can animate its
        // plate.
        .child(motion::fade_quick(page))
}

fn panel_page(p: &Panel, selection: &Selection, disabled: bool, reduced: bool) -> El {
    let key = &p.key;
    let picker = &p.model_picker;
    let levels = picker.efforts(selection);
    let saved = picker.level_index(selection, &levels);
    let steps = levels.len().saturating_sub(1).max(1) as f32;
    let fraction = picker.preview.unwrap_or(saved as f32 / steps);
    let level = levels
        .get(effort_index(fraction, levels.len()))
        .map(|level| effort_label(level));
    let name = picker.label(selection);
    let mut title = col()
        .key(scoped(key, "choose-model"))
        .grow(1.)
        .shrink()
        .min_w(0.)
        .h_full()
        .px(TEXT_INSET)
        .radius(radius::ROW)
        .items_start()
        .justify_center()
        .cursor(Cursor::Pointer)
        .hover_fill(glass::card_cursor_bg());
    if let Some(level) = &level {
        title = title.child(
            el().child(luma_ui::roll_text::roll_text(
                scoped(key, "model-effort-level"),
                level.clone(),
                style(TITLE_SIZE, 18., fonts::SEMIBOLD),
                ladder::foreground(),
                reduced,
            ))
            .agent_node(Role::Text, format!("Effort · {level}")),
        );
    }
    let (name_style, name_color) = match level {
        Some(_) => (
            style(NAME_SIZE, 16., fonts::REGULAR),
            ladder::muted_foreground(),
        ),
        None => (
            style(TITLE_SIZE, 18., fonts::SEMIBOLD),
            ladder::foreground(),
        ),
    };
    let opened = key.clone();
    let title = title
        .child(
            row()
                .shrink()
                .min_w(0.)
                .items_center()
                .gap(3.)
                .child(
                    text(name)
                        .font(name_style)
                        .color(name_color)
                        .truncate()
                        .shrink()
                        .min_w(0.),
                )
                .child(
                    IconName::ChevronRight
                        .el(10.)
                        .color(ladder::muted_foreground()),
                ),
        )
        .on_press_tx(move |s: &mut Luma, tx| open_out(s, &opened, tx))
        .agent_node(Role::Button, "Choose model");
    let mut page = col().padding(INSET).child(
        row()
            .h(if levels.is_empty() {
                TITLE_HEIGHT_SINGLE
            } else {
                TITLE_HEIGHT
            })
            .child(title),
    );
    if !levels.is_empty() {
        page = page.child(el().px(TEXT_INSET).pt(8.).pb(10.).child(slider(
            key,
            fraction,
            levels.len(),
            disabled,
        )));
    }
    if lacks_tools(picker.model(selection)) {
        let words =
            "This model can't use tools, so the agent can answer but can't change the show.";
        page = page.child(
            el().px(TEXT_INSET)
                .pb(8.)
                .child(
                    text(words)
                        .font(style(11.5, 14., fonts::REGULAR))
                        .color(ladder::status_warn()),
                )
                .agent_node(Role::Text, words),
        );
    }
    if plan_usage::reported_by(selection.service) {
        let words = match picker.usage.get(&selection.service) {
            Some(Some(usage)) => usage_text(usage, selection.model.as_deref()),
            Some(None) => "Usage unavailable".to_string(),
            None => "Reading usage…".to_string(),
        };
        page = page.child(
            el().px(TEXT_INSET)
                .pb(8.)
                .child(
                    text(words.clone())
                        .font(style(11.5, 14., fonts::REGULAR))
                        .color(ladder::muted_foreground()),
                )
                .agent_node(Role::Text, format!("Plan usage · {words}")),
        );
    }
    page
}

/// No tabs while searching: the search spans every service.
fn bar(p: &Panel) -> El {
    let key = &p.key;
    let picker = &p.model_picker;
    let groups = picker.groups();
    let viewed = groups
        .iter()
        .rev()
        .find(|(_, start)| *start <= picker.top)
        .map(|(service, _)| *service);
    let back = key.clone();
    let mut bar = row().items_center().gap(2.).h(BAR_HEIGHT).px(INSET).child(
        square(scoped(key, "models-back"))
            .hover_fill(glass::card_cursor_bg())
            .child(
                IconName::ChevronLeft
                    .el(14.)
                    .color(ladder::muted_foreground()),
            )
            .help("Back · Esc")
            .on_press_tx(move |s: &mut Luma, tx| fold(s, &back, tx))
            .agent_node(Role::Button, "Back"),
    );
    for (service, start) in groups {
        let shown = viewed == Some(service);
        let target = key.clone();
        let tab = square(scoped(key, &format!("models-tab-{service:?}")));
        let tab = if shown {
            tab.fill(glass::ink(0.08))
        } else {
            tab.opacity(0.7).hover_fill(glass::card_cursor_bg())
        };
        bar = bar.child(
            tab.child(service_logo(service).color(if shown {
                ladder::foreground()
            } else {
                ladder::muted_foreground()
            }))
            .help(service.label())
            .on_press_tx(move |s: &mut Luma, tx| jump(s, &target, start, tx))
            .agent_node(Role::Button, service.label()),
        );
    }
    bar
}

fn search_row(p: &Panel) -> El {
    let key = &p.key;
    let input = &p.model_picker.search;
    let query = input.text().to_string();
    let lens = key.clone();
    let keys = key.clone();
    let edits = key.clone();
    let field = input
        .view(move |s: &mut Luma| {
            let chat = crate::chat_mut(s);
            match chat.panels.get_mut(&lens) {
                Some(p) => &mut p.model_picker.search,
                None => &mut chat.orphan_input,
            }
        })
        .key(scoped(key, "model-search"))
        .on_key(move |s: &mut Luma, event: &KeyEvent, tx| match event.key {
            Key::Up | Key::Down | Key::Enter | Key::Escape => on_key(s, &keys, event, tx),
            _ => false,
        })
        .on_event(move |s: &mut Luma, event, tx| {
            if event != text_input::Event::Edited {
                return;
            }
            if let Some(p) = panel_mut(s, &edits) {
                let picker = &mut p.model_picker;
                picker.set_query(picker.search.text().to_string());
                tx.scroll_to_instant(list_key(&edits), 0., 0.);
            }
        })
        .build();
    row()
        .items_center()
        .gap(8.)
        .h(SEARCH_HEIGHT)
        .px(INSET + TEXT_INSET)
        .border_b(1., glass::hairline(0.08))
        .child(IconName::Search.el(14.).color(ladder::muted_foreground()))
        .child(el().grow(1.).shrink().min_w(0.).child(field))
        .agent_node_with(
            Role::Input,
            if query.is_empty() {
                SEARCH_PLACEHOLDER.to_string()
            } else {
                query
            },
            NodeFlags::focused(input.is_focused()),
        )
}

fn failures(p: &Panel) -> Vec<El> {
    let key = &p.key;
    Service::ALL
        .into_iter()
        .filter_map(|service| match p.model_picker.catalogs.get(&service) {
            // Said plainly: the directories Luma searched help nobody here.
            Some(Err(error)) if luma_lib::agent::engine::install::not_installed(error) => {
                Some((service, format!("{} isn't installed", service.label())))
            }
            Some(Err(error)) => Some((service, error.clone())),
            _ => None,
        })
        .map(|(service, error)| {
            let target = key.clone();
            row()
                .items_center()
                .gap(8.)
                .px(INSET + TEXT_INSET)
                .py(6.)
                .border_b(1., glass::hairline(0.08))
                .child(service_logo(service).color(ladder::muted_foreground()))
                .child(
                    text(error.clone())
                        .font(fonts::sans(12., fonts::REGULAR))
                        .color(ladder::muted_foreground())
                        .truncate()
                        .grow(1.)
                        .shrink()
                        .min_w(0.),
                )
                .child(
                    luma_ui::button("Retry", luma_ui::Enabled::Yes)
                        .key(scoped(key, &format!("retry-{service:?}")))
                        .on_press(move |s: &mut Luma| browse(s, &target, service))
                        .agent_node(Role::Button, "Retry models")
                        .el(),
                )
                .agent_node(Role::Text, format!("{}: {error}", service.label()))
        })
        .collect()
}

/// The rows, virtualized: a gateway lists hundreds.
fn list_body(p: &Panel) -> El {
    let key = &p.key;
    let picker = &p.model_picker;
    let count = picker.list.shown().len();
    let host = col().py(INSET).fill(glass::ink(0.02));
    if count > 0 {
        let rows_key = key.clone();
        let build_key = key.clone();
        let seen_key = key.clone();
        let rows = col()
            .key(scoped(key, "model-rows"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                ROW_PITCH,
                move |s: &Luma, i| match panel(s, &rows_key)
                    .and_then(|p| p.model_picker.list.get(i))
                {
                    Some(row) => row.key().into(),
                    None => format!("gone/{i}").into(),
                },
                move |s: &Luma, i| match panel(s, &build_key) {
                    Some(p) => model_row(p, i),
                    None => el(),
                },
            )
            .virtual_rows_version(picker.revision)
            .on_visible_rows(move |s: &mut Luma, range| match panel_mut(s, &seen_key) {
                Some(p) if p.model_picker.top != range.start => {
                    p.model_picker.top = range.start;
                    true
                }
                _ => false,
            });
        return host
            .h(count.clamp(1, LIST_ROWS) as f32 * ROW_PITCH + 2. * INSET)
            .child(
                col()
                    .key(list_key(key))
                    .w_full()
                    .h_full()
                    .scroll(ScrollSpec::default())
                    .child(rows),
            );
    }
    let query = picker.list.query().trim().to_string();
    let body = if !query.is_empty() {
        empty("No models found", format!("Nothing matches “{query}”"))
    } else if picker.loading.is_empty() {
        empty("No models", "No service has any to offer".into())
    } else {
        float::skeleton_rows(4)
            .px(INSET)
            .agent_node(Role::Text, "Loading models")
    };
    host.h(4. * ROW_PITCH + 2. * INSET).child(body)
}

fn model_row(p: &Panel, index: usize) -> El {
    let picker = &p.model_picker;
    let Some(row) = picker.list.get(index).cloned() else {
        return el();
    };
    let chosen = picker
        .shown(p.selection.as_ref())
        .is_some_and(|selection| row.is(&selection));
    let tip = match detail(&row.model) {
        Some(detail) => format!("{} · {}\n{detail}", row.model.label, row.service.label()),
        None => format!("{} · {}", row.model.label, row.service.label()),
    };
    let name = match lacks_tools(Some(&row.model)) {
        true => format!("{} · {} · {NO_TOOLS}", row.model.label, row.service.label()),
        false => format!("{} · {}", row.model.label, row.service.label()),
    };
    let mut words = rune::row()
        .grow(1.)
        .shrink()
        .min_w(0.)
        .items_center()
        .gap(6.)
        .child(
            text(row.model.label.clone())
                .font(fonts::sans(ROW_SIZE, fonts::MEDIUM))
                .color(ladder::foreground())
                .truncate()
                .shrink()
                .min_w(0.),
        );
    if lacks_tools(Some(&row.model)) {
        words = words.child(
            text(NO_TOOLS)
                .font(fonts::sans(11.5, fonts::REGULAR))
                .color(ladder::status_warn())
                .shrink_by(1000.)
                .min_w(0.)
                .truncate(),
        );
    }
    if row.shared_name {
        // The name is `flex_none` up to the row's width: the service
        // truncates first, and the name only once the service is gone.
        words = words.child(
            text(row.service.label())
                .font(fonts::sans(11.5, fonts::REGULAR))
                .color(ladder::muted_foreground())
                .truncate()
                .shrink_by(1000.)
                .min_w(0.),
        );
    }
    let mut plate = float::menu_row(
        RowState::of(chosen, index == picker.list.cursor()),
        scoped(&p.key, &row.key()),
    )
    .w_full()
    .h(ROW_HEIGHT)
    .py(0.)
    .pl(TEXT_INSET)
    .pr(TEXT_INSET)
    .gap(8.)
    .child(model_logo(
        row.service,
        Some(row.model.resolved_model.as_str()),
    ))
    .child(words);
    if chosen {
        plate = plate.child(IconName::Check.el(14.).color(ladder::primary()));
    }
    let key = p.key.clone();
    el().h(ROW_PITCH).w_full().px(INSET).pb(2.).child(
        plate
            .help(tip)
            .on_press_tx(move |s: &mut Luma, tx| pick(s, &key, &row, tx))
            .agent_node(Role::Button, name),
    )
}

fn square(key: String) -> El {
    el().key(key)
        .center()
        .size(ROW_HEIGHT, ROW_HEIGHT)
        .radius(radius::ROW)
        .cursor(Cursor::Pointer)
}

fn slider(key: &PanelKey, fraction: f32, count: usize, disabled: bool) -> El {
    let level = effort_index(fraction, count) as f32 / count.saturating_sub(1).max(1) as f32;
    let dragged = key.clone();
    el().key(scoped(key, "effort-slider"))
        .w(SLIDER_WIDTH)
        .h(SLIDER_HEIGHT)
        .cursor(Cursor::Pointer)
        .child(
            luma_ui::slider::detent_fader(fraction, count, effort_color(level))
                .pin(Some(0.), Some(WELL_TOP), Some(0.), None)
                .h(WELL)
                .animated_changes()
                .motion(motion::TAB_SLIDE),
        )
        .on_drag(move |s: &mut Luma, drag, tx| {
            if disabled {
                return;
            }
            if drag.phase == Phase::Up {
                tx.animated();
                commit_effort(s, &dragged, tx);
                return;
            }
            let Some(p) = panel_mut(s, &dragged) else {
                return;
            };
            if drag.phase == Phase::Down {
                p.model_picker.dragging = true;
            }
            if !p.model_picker.dragging {
                return;
            }
            tx.instant();
            let at = luma_ui::slider::detent_fraction(drag.x, drag.w);
            let selection = p.selection.clone();
            p.model_picker.preview_level(selection.as_ref(), at, tx);
        })
        .agent_node_with(
            Role::Slider,
            "Reasoning effort",
            NodeFlags::disabled(disabled),
        )
}

fn effort_color(fraction: f32) -> Color {
    if fraction > 0.75 {
        rgb(0xb57bff)
    } else {
        rgb(0x3784fb)
    }
}

fn empty(title: &str, hint: String) -> El {
    col()
        .items_center()
        .justify_center()
        .w_full()
        .h_full()
        .gap(4.)
        .px(12.)
        .child(
            text(title.to_string())
                .font(fonts::sans(13., fonts::MEDIUM))
                .color(ladder::foreground())
                .agent_node(Role::Text, title.to_string()),
        )
        .child(
            text(hint.clone())
                .font(fonts::sans(12., fonts::REGULAR))
                .color(ladder::muted_foreground())
                .agent_node(Role::Text, hint),
        )
}

fn matches(row: &Row, query: &str) -> bool {
    let haystack = format!(
        "{} {} {}",
        row.model.label,
        row.model.resolved_model,
        row.service.label()
    )
    .to_lowercase();
    query
        .split_whitespace()
        .all(|word| haystack.contains(&word.to_lowercase()))
}

fn usage_text(usage: &PlanUsage, model: Option<&str>) -> String {
    let windows: Vec<_> = usage
        .for_model(model)
        .into_iter()
        .map(|window| format!("{} {}%", window.label, (window.used * 100.).round()))
        .collect();
    windows.join(" · ")
}

fn detail(model: &ModelChoice) -> Option<String> {
    let window = model
        .context_window
        .map(|window| format!("{} context", tokens(window)));
    let price = model.price.map(|(input, output)| {
        if input == 0. && output == 0. {
            "Free".to_string()
        } else {
            format!("{} in · {} out", dollars(input), dollars(output))
        }
    });
    let tools = lacks_tools(Some(model)).then(|| NO_TOOLS.to_string());
    let facts: Vec<String> = [window, price, tools].into_iter().flatten().collect();
    (!facts.is_empty()).then(|| facts.join(" · "))
}

fn tokens(count: u32) -> String {
    let count = f64::from(count);
    if count >= 1_000_000. {
        format!("{}M", trimmed(count / 1_000_000., 1))
    } else {
        format!("{}K", (count / 1_000.).round())
    }
}

/// USD per million tokens.
fn dollars(per_million: f64) -> String {
    let decimals = if per_million >= 1. || per_million <= 0. {
        2
    } else {
        (1 - per_million.log10().floor() as i32).clamp(2, 6) as usize
    };
    format!("${}", trimmed(per_million, decimals))
}

fn trimmed(value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    }
}

static CLAUDE: Icon = Icon::svg(
    "services/claude",
    include_str!("../assets/services/claude.svg"),
);
static OPENAI: Icon = Icon::svg(
    "services/openai",
    include_str!("../assets/services/openai.svg"),
);
static KIMI: Icon = Icon::svg("services/kimi", include_str!("../assets/services/kimi.svg"));
static GROK: Icon = Icon::svg("services/grok", include_str!("../assets/services/grok.svg"));
static OPENROUTER: Icon = Icon::svg(
    "services/openrouter",
    include_str!("../assets/services/openrouter.svg"),
);
static VERCEL: Icon = Icon::svg(
    "services/vercel",
    include_str!("../assets/services/vercel.svg"),
);
static ANTIGRAVITY: Icon = Icon::svg(
    "services/antigravity",
    include_str!("../assets/services/antigravity.svg"),
);
static GEMINI: Icon = Icon::svg(
    "services/gemini",
    include_str!("../assets/services/gemini.svg"),
);

pub fn service_logo(service: Service) -> El {
    let icon = match service {
        Service::Claude => &CLAUDE,
        Service::Codex => &OPENAI,
        Service::Antigravity => &ANTIGRAVITY,
        Service::OpenRouter => &OPENROUTER,
        Service::Vercel => &VERCEL,
        Service::Custom => IconName::Network.svg(),
    };
    rune::icon(icon, 14.)
}

fn model_logo(service: Service, model: Option<&str>) -> El {
    let model = model.unwrap_or("").to_lowercase();
    let (icon, color): (&'static Icon, Color) =
        if model.contains("claude") || service == Service::Claude {
            (&CLAUDE, rgb(0xd97757))
        } else if model.contains("kimi") {
            (&KIMI, rgb(0x6485ff))
        } else if model.contains("grok") {
            (&GROK, ladder::foreground())
        } else if model.contains("gpt") || service == Service::Codex {
            (&OPENAI, rgb(0x10a37f))
        } else if model.contains("gemini") {
            (&GEMINI, rgb(0x4285f4))
        } else if service == Service::Antigravity {
            (&ANTIGRAVITY, ladder::foreground())
        } else if service == Service::Vercel {
            (&VERCEL, ladder::foreground())
        } else if service == Service::Custom {
            (IconName::Network.svg(), ladder::muted_foreground())
        } else {
            (&OPENROUTER, rgb(0x8c7cf0))
        };
    rune::icon(icon, 14.).color(color)
}

fn effort_index(fraction: f32, count: usize) -> usize {
    (fraction.clamp(0., 1.) * count.saturating_sub(1) as f32).round() as usize
}

/// A level as Zeron names it: `xhigh` is X-High.
fn effort_label(effort: &str) -> String {
    match effort {
        "xhigh" => "X-High".into(),
        value => {
            let mut chars = value.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_and_windows_read_as_short_figures() {
        assert_eq!(dollars(1.89), "$1.89");
        assert_eq!(dollars(5.), "$5");
        assert_eq!(dollars(0.15), "$0.15");
        assert_eq!(dollars(0.037), "$0.037");
        assert_eq!(dollars(0.1), "$0.1");
        assert_eq!(tokens(1_048_576), "1M");
        assert_eq!(tokens(2_000_000), "2M");
        assert_eq!(tokens(262_144), "262K");
        let model = |price| ModelChoice {
            id: "openai/gpt-5.6-sol".into(),
            label: "GPT-5.6 Sol".into(),
            resolved_model: "openai/gpt-5.6-sol".into(),
            effort_levels: Vec::new(),
            context_window: Some(400_000),
            price,
            images: None,
            tools: None,
        };
        assert_eq!(
            detail(&model(Some((1., 5.)))).as_deref(),
            Some("400K context · $1 in · $5 out")
        );
        let local = ModelChoice {
            context_window: None,
            tools: Some(false),
            ..model(None)
        };
        assert_eq!(detail(&local).as_deref(), Some(NO_TOOLS));
        assert_eq!(
            detail(&model(Some((0., 0.)))).as_deref(),
            Some("400K context · Free")
        );
        let row = |model| Row {
            service: Service::OpenRouter,
            model,
            shared_name: false,
        };
        assert!(matches(&row(model(None)), "gpt SOL"));
        assert!(matches(&row(model(None)), "openai/"));
        assert!(matches(&row(model(None)), "openrouter sol"));
        assert!(!matches(&row(model(None)), "kimi"));
    }

    #[test]
    fn levels_read_as_zeron_names_them() {
        assert_eq!(effort_label("high"), "High");
        assert_eq!(effort_label("xhigh"), "X-High");
        assert_eq!(effort_label("minimal"), "Minimal");
    }
}
