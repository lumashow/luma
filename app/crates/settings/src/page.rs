//! The settings page: the app's key/value table, typed and editable.
//!
//! # The write path
//!
//! Every control writes through `set_setting` on the seam and then re-reads
//! `get_settings`. Nothing is applied optimistically: the screen shows what
//! the database holds, so a write that silently failed shows as the control
//! springing back rather than as a lie that survives until the next reload.

use std::sync::Arc;

use luma_core::keymap::{SHORTCUTS, Shortcut, context};
use luma_core::runtime::Runtime;
use luma_core::{Event, Luma};
use luma_lib::agent::engine::{catalog::Service, plan_usage::PlanUsage, providers::Provider};
use luma_lib::agent::model::Provider as ModelProvider;
use luma_lib::agent::model::connection::{self, Connection, Phase, Tone};
use luma_lib::agent::model::provider::normalize_base_url;
use luma_lib::dispatch::handlers::auth::DataChoices;
use luma_lib::settings::{AGENT_PROVIDERS, ApiKeyStatus, AppSettings, agent_models, key};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::{self, TextInput};
use luma_ui::{Borders as _, Enabled, fonts, glass, ladder, radius};
use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::shortcuts;
use crate::{me, me_mut};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    General,
    Account,
    Ai,
    Shortcuts,
    About,
}

impl Tab {
    const ALL: [Tab; 5] = [
        Tab::General,
        Tab::Account,
        Tab::Ai,
        Tab::Shortcuts,
        Tab::About,
    ];

    fn icon(self) -> IconName {
        match self {
            Tab::General => IconName::Gear,
            Tab::Account => IconName::User,
            Tab::Ai => IconName::Bot,
            Tab::Shortcuts => IconName::Keyboard,
            Tab::About => IconName::Info,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::Account => "Account",
            Tab::Ai => "AI",
            Tab::Shortcuts => "Shortcuts",
            Tab::About => "About",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Tab::General => "How Luma plays and draws on this machine.",
            Tab::Account => "Who this library belongs to, and what Luma may do with it.",
            Tab::Ai => "The agent that works beside you, and the keys it uses.",
            Tab::Shortcuts => {
                "The keys that ask for each command. Click a shortcut to record a new one."
            }
            Tab::About => "This copy of Luma, and how it stays current.",
        }
    }
}

pub(crate) struct Page {
    /// Bumped at each open, so a read that lands after the page closed, or
    /// after it opened again, changes nothing.
    generation: u64,
    /// The page has read what it shows since `settings_open` last went up.
    shown: bool,
    tab: Tab,
    /// `None` until the first `get_settings` lands.
    values: Option<Arc<AppSettings>>,
    /// The first read failed, so there is nothing to show. The cause is in
    /// the log; a failed write says so in the status bar instead.
    load_failed: bool,
    /// The setting key of the select whose menu is open. One at a time, and
    /// the key is enough of an identity because no two selects on this screen
    /// write the same setting.
    open_menu: Option<&'static str>,
    /// One key field per [`AGENT_PROVIDERS`] service, in that order.
    keys: Vec<KeyField>,
    custom: CustomFields,
    /// The custom endpoint's Test connection.
    connection: Connection,
    search: TextInput,
    pub(crate) recording: Option<&'static str>,
    /// The last refused key, on the row that refused it.
    pub(crate) refused: Option<(&'static str, String)>,
    /// `None` until the first read lands.
    providers: Option<Vec<Provider>>,
    choices: Choices,
    signing_in: Option<Service>,
    installing: Option<Service>,
    /// Where the keyboard was when the page came up, to hand back as it goes.
    return_focus: Option<String>,
}

impl Default for Page {
    fn default() -> Self {
        let mut search = TextInput::search(SEARCH_PLACEHOLDER);
        search.set_text_size(12.5);
        Self {
            generation: 0,
            shown: false,
            tab: Tab::General,
            values: None,
            load_failed: false,
            open_menu: None,
            keys: AGENT_PROVIDERS
                .iter()
                .map(|(provider, label)| KeyField::new(provider, label))
                .collect(),
            custom: CustomFields::default(),
            connection: Connection::default(),
            search,
            recording: None,
            refused: None,
            providers: None,
            choices: Choices::Loading,
            signing_in: None,
            installing: None,
            return_focus: None,
        }
    }
}

/// What the account lets Luma do with what it makes, as the page knows it.
/// The server holds the record, so the page asks each time it opens.
enum Choices {
    Loading,
    /// The server could not be asked; the cause is in the log.
    Unreachable,
    Held(DataChoices),
}

/// One service's API key field. It holds only what is being typed: the
/// stored key never comes back across the seam, so there is nothing here to
/// leak, and what the field shows about the stored one is its hint.
struct KeyField {
    /// The [`AGENT_PROVIDERS`] id, matched against [`ApiKeyStatus::provider`].
    provider: &'static str,
    label: &'static str,
    input: TextInput,
}

impl KeyField {
    fn new(provider: &'static str, label: &'static str) -> Self {
        let mut input = TextInput::secret("Paste a key");
        input.set_text_size(12.);
        Self {
            provider,
            label,
            input,
        }
    }

    fn has_draft(&self) -> bool {
        !self.input.is_empty()
    }
}

/// The custom endpoint's address and model as they are being typed. Each
/// starts as what is stored, and differs from it while it is a draft.
struct CustomFields {
    address: TextInput,
    model: TextInput,
    /// Why the typed address was not saved.
    refused: Option<String>,
}

impl Default for CustomFields {
    fn default() -> Self {
        let field = |placeholder| {
            let mut input = TextInput::search(placeholder);
            input.set_text_size(12.);
            input
        };
        Self {
            address: field("http://localhost:11434/v1"),
            model: field("llama3.1:8b"),
            refused: None,
        }
    }
}

#[derive(Clone, Copy)]
enum CustomField {
    Address,
    Model,
}

impl CustomField {
    fn input(self, page: &mut Page) -> &mut TextInput {
        match self {
            CustomField::Address => &mut page.custom.address,
            CustomField::Model => &mut page.custom.model,
        }
    }

    fn stored(self, values: &AppSettings) -> &str {
        match self {
            CustomField::Address => &values.custom_base_url,
            CustomField::Model => &values.custom_model,
        }
    }

    fn setting(self) -> &'static str {
        match self {
            CustomField::Address => key::CUSTOM_BASE_URL,
            CustomField::Model => key::CUSTOM_MODEL,
        }
    }

    fn name(self) -> &'static str {
        match self {
            CustomField::Address => "address",
            CustomField::Model => "model",
        }
    }
}

fn page(s: &Luma) -> &Page {
    &me(s).page
}

pub(crate) fn page_mut(s: &mut Luma) -> &mut Page {
    &mut me_mut(s).page
}

fn key_field<'a>(s: &'a mut Luma, provider: &str) -> Option<&'a mut KeyField> {
    page_mut(s)
        .keys
        .iter_mut()
        .find(|key| key.provider == provider)
}

fn with_page(s: &mut Luma, generation: u64, edit: impl FnOnce(&mut Page)) {
    if page(s).shown && page(s).generation == generation {
        edit(page_mut(s));
    }
}

/// Put the page up in place of the content. The regions it covers keep their
/// state, so closing it shows them as they were.
pub(crate) fn open(s: &mut Luma) {
    s.shell.settings_open = true;
}

pub(crate) fn open_about(s: &mut Luma, tx: &mut Tx) {
    if !page(s).shown {
        shown(s, tx);
    }
    s.shell.settings_open = true;
    page_mut(s).tab = Tab::About;
}

/// Back, Escape's last rung, or a sign-out.
pub(crate) fn close(s: &mut Luma) -> bool {
    std::mem::replace(&mut s.shell.settings_open, false)
}

/// Whoever put the page up or took it down (the keymap, a menu, Back, a
/// sign-out), the frame after it says so the page reads what it shows or
/// hands the keyboard back.
pub(crate) fn on_frame(s: &mut Luma, tx: &mut Tx) -> bool {
    match (s.shell.settings_open, page(s).shown) {
        (true, false) => shown(s, tx),
        (false, true) => hidden(s, tx),
        _ => return false,
    }
    true
}

fn shown(s: &mut Luma, tx: &mut Tx) {
    let generation = page(s).generation + 1;
    *page_mut(s) = Page {
        generation,
        shown: true,
        return_focus: tx.focused().map(str::to_owned),
        ..Page::default()
    };
    tx.focus_when_shown(context::SETTINGS, false);
    reload_settings(s);
    reload_providers(s);
    data_choices(s, None, None);
}

fn hidden(s: &mut Luma, tx: &mut Tx) {
    shortcuts::stop_recording(s);
    let page = page_mut(s);
    page.shown = false;
    page.open_menu = None;
    if let Some(focus) = page.return_focus.take() {
        tx.return_focus(focus, false);
    }
}

/// Escape on the page: a recorder first, then an open select, then a search,
/// then the page itself.
pub(crate) fn dismiss(s: &mut Luma) -> bool {
    if !s.shell.settings_open {
        return false;
    }
    if page(s).recording.is_some() {
        shortcuts::stop_recording(s);
        return true;
    }
    if page_mut(s).open_menu.take().is_some() {
        return true;
    }
    // A key half typed is dropped, and the page stays: the field takes
    // Escape before the page does.
    if let Some(key) = page_mut(s)
        .keys
        .iter_mut()
        .find(|key| !key.input.text().is_empty())
    {
        key.input.set_text("");
        return true;
    }
    if Query::parse(page(s).search.text()).is_some() {
        clear_search(s);
        return true;
    }
    close(s)
}

fn clear_search(s: &mut Luma) {
    let page = page_mut(s);
    page.search.set_text("");
    page.open_menu = None;
}

fn show_tab(s: &mut Luma, tab: Tab) {
    let page = page_mut(s);
    page.tab = tab;
    page.open_menu = None;
}

fn toggle_menu(s: &mut Luma, key: &'static str) {
    let page = page_mut(s);
    page.open_menu = if page.open_menu == Some(key) {
        None
    } else {
        Some(key)
    };
}

pub(crate) fn write_setting(s: &mut Luma, key: &str, value: String) {
    page_mut(s).open_menu = None;
    let pending = s.library.set_setting(key, &value);
    s.spawn(pending, |s, result, _| match result {
        Ok(()) => reload_settings(s),
        Err(error) => s.report_failure("The setting was not saved", error),
    });
}

/// Store the typed key for `provider`, or nothing if the draft is blank.
/// The draft is emptied only once the write has landed, so a failed save
/// leaves the key where it was typed.
fn save_api_key(s: &mut Luma, provider: &'static str) {
    let Some((setting, draft)) = key_draft(s, provider) else {
        return;
    };
    if draft.is_empty() {
        return;
    }
    write_api_key(s, provider, setting, draft, true);
}

/// Remove `provider`'s stored key. An empty row is how the agent's key
/// lookup already reads "no key" ([`luma_lib::agent::model::api_key`]),
/// so clearing is a write like any other.
fn clear_api_key(s: &mut Luma, provider: &'static str) {
    let Some((setting, _)) = key_draft(s, provider) else {
        return;
    };
    write_api_key(s, provider, setting, String::new(), false);
}

fn key_draft(s: &Luma, provider: &str) -> Option<(String, String)> {
    let page = page(s);
    let setting = page
        .values
        .as_ref()?
        .agent_api_keys
        .iter()
        .find(|status| status.provider == provider)?
        .setting
        .clone();
    let input = &page.keys.iter().find(|key| key.provider == provider)?.input;
    Some((setting, input.text().trim().to_string()))
}

/// [`write_setting`] for a key, plus emptying the field that held the draft
/// once it is stored. Never the value in an error: `set_setting`'s errors
/// name the key only.
fn write_api_key(
    s: &mut Luma,
    provider: &'static str,
    setting: String,
    value: String,
    drafted: bool,
) {
    let pending = s.library.set_setting(&setting, &value);
    s.spawn(pending, move |s, result, _| match result {
        Ok(()) => {
            connection::step(&mut page_mut(s).connection, connection::Event::Edited);
            if drafted {
                if let Some(key) = key_field(s, provider) {
                    key.input.set_text("");
                }
            }
            reload_settings(s);
        }
        Err(error) => s.report_failure("The key was not saved", error),
    });
}

/// Whether `field` holds something other than what is stored.
fn custom_draft(state: &Page, values: &AppSettings, field: CustomField) -> bool {
    let input = match field {
        CustomField::Address => &state.custom.address,
        CustomField::Model => &state.custom.model,
    };
    input.text().trim() != field.stored(values)
}

/// Store the typed address or model. An address is stored as the root
/// requests join to, and one that is not an address is refused on its row.
fn save_custom(s: &mut Luma, field: CustomField) {
    let typed = field.input(page_mut(s)).text().trim().to_string();
    let value = match field {
        CustomField::Address if !typed.is_empty() => match normalize_base_url(&typed) {
            Ok(root) => root,
            Err(refused) => {
                page_mut(s).custom.refused = Some(refused);
                return;
            }
        },
        _ => typed,
    };
    choose_custom(s, field, value);
}

fn choose_custom(s: &mut Luma, field: CustomField, value: String) {
    let page = page_mut(s);
    page.custom.refused = None;
    field.input(page).set_text(value.clone());
    let event = match field {
        CustomField::Address => connection::Event::Edited,
        CustomField::Model => connection::Event::ModelChosen,
    };
    choose(s, field.setting(), value, event);
}

/// Store a choice that changes what Test connection would find.
fn choose(s: &mut Luma, setting: &'static str, value: String, event: connection::Event) {
    connection::step(&mut page_mut(s).connection, event);
    if setting == key::CUSTOM_MODEL {
        page_mut(s).custom.model.set_text(value.clone());
    }
    write_setting(s, setting, value);
}

/// Put the stored address and model in their fields, once the first read
/// lands: later reads would overwrite what is being typed.
fn show_custom(page: &mut Page, values: &AppSettings) {
    for field in [CustomField::Address, CustomField::Model] {
        let stored = field.stored(values).to_string();
        field.input(page).set_text(stored);
    }
}

/// Press Test connection: the machine says whether a probe starts.
fn test_connection(s: &mut Luma) {
    if !agents_allowed() {
        return;
    }
    let effects = connection::step(&mut page_mut(s).connection, connection::Event::Test);
    let generation = page(s).generation;
    for effect in effects {
        let connection::Effect::Probe { attempt } = effect;
        let (agent, _) = s.library.agent_service();
        s.spawn(
            async move { agent.test_connection().await },
            move |s, report, _| {
                with_page(s, generation, |page| {
                    connection::step(
                        &mut page.connection,
                        connection::Event::Answered { attempt, report },
                    );
                });
            },
        );
    }
}

fn show_key_hints(page: &mut Page, values: &AppSettings) {
    for key in &mut page.keys {
        if let Some(status) = values
            .agent_api_keys
            .iter()
            .find(|status| status.provider == key.provider)
        {
            key.input.set_placeholder(key_placeholder(status));
        }
    }
}

/// Read the CLI services again: asked when the page opens and after a
/// sign-in, since each answer means starting a CLI.
fn reload_providers(s: &mut Luma) {
    let generation = page(s).generation;
    s.spawn(s.library.agent_providers(), move |s, providers, _| {
        if let Some(providers) = providers {
            with_page(s, generation, |page| page.providers = Some(providers));
        }
    });
}

/// Ask the server what the account has chosen, after recording a change
/// to either choice.
fn data_choices(s: &mut Luma, sync_chats: Option<bool>, train_on_shows: Option<bool>) {
    let generation = page(s).generation;
    let asked = s.library.data_choices(sync_chats, train_on_shows);
    s.spawn(asked, move |s, result, _| match result {
        Ok(choices) => with_page(s, generation, |page| page.choices = Choices::Held(choices)),
        Err(error) if sync_chats.or(train_on_shows).is_some() => {
            s.report_failure("Your choice was not saved", error);
        }
        Err(error) => {
            log::warn!("could not read the data choices: {error}");
            with_page(s, generation, |page| page.choices = Choices::Unreachable);
        }
    });
}

/// Signing in and installing start the service's CLI, which reaches its
/// account over the network: a host with the cloud off (a copied library)
/// must never reach someone's account that way.
fn agents_allowed() -> bool {
    Runtime::with(|runtime| runtime.cloud)
}

fn sign_in_provider(s: &mut Luma, service: Service) {
    if page(s).signing_in.is_some() || !agents_allowed() {
        return;
    }
    page_mut(s).signing_in = Some(service);
    let generation = page(s).generation;
    let (agent, _) = s.library.agent_service();
    s.spawn(
        async move { agent.sign_in(service).await },
        move |s, result, _| {
            if let Err(error) = result {
                log::warn!("{} sign-in: {error}", service.label());
            }
            with_page(s, generation, |page| page.signing_in = None);
            reload_providers(s);
        },
    );
}

/// Install `service`'s CLI, then read the services again: the row then
/// offers its sign-in.
fn install_provider(s: &mut Luma, service: Service) {
    if page(s).installing.is_some() || !agents_allowed() {
        return;
    }
    page_mut(s).installing = Some(service);
    let generation = page(s).generation;
    let (agent, _) = s.library.agent_service();
    s.spawn(
        async move { agent.install(service).await },
        move |s, result, _| {
            with_page(s, generation, |page| page.installing = None);
            reload_providers(s);
            // The installer's words say what to do about it: run the command by
            // hand, or put the CLI's directory on the PATH.
            if let Err(error) = result {
                log::warn!("{} install: {error}", service.label());
                s.report(error.to_string());
            }
        },
    );
}

fn reload_settings(s: &mut Luma) {
    let generation = page(s).generation;
    let pending = s.library.settings();
    s.spawn(pending, move |s, result, tx| {
        if let Ok(values) = &result {
            apply_display_settings(s, values, tx);
        }
        with_page(s, generation, |page| match result {
            Ok(values) => {
                show_key_hints(page, &values);
                if page.values.is_none() {
                    show_custom(page, &values);
                }
                page.values = Some(Arc::new(values));
                page.load_failed = false;
            }
            Err(error) => {
                log::warn!("could not read the settings: {error}");
                page.load_failed = page.values.is_none();
            }
        });
    });
}

/// Read the settings the window itself applies, once, at launch. A failed
/// read keeps the defaults: the window has to open either way.
pub(crate) fn load_display_settings(s: &mut Luma) {
    let pending = s.library.settings();
    s.spawn(pending, |s, result, tx| {
        if let Ok(values) = result {
            apply_display_settings(s, &values, tx);
            let channel = crate::update::followed(s, values.update_channel.as_deref());
            crate::community::load(s, channel);
        }
    });
}

fn apply_display_settings(s: &mut Luma, values: &AppSettings, tx: &mut Tx) {
    s.emit(
        Event::ChatSettings {
            compact_turns: values.compact_turns,
            escape_stops_turn: values.escape_stops_turn,
        },
        tx,
    );
    s.emit(Event::SettingsRead(Arc::new(values.clone())), tx);
    crate::update::set_auto_update(s, values.auto_update);
    crate::update::set_update_channel(s, values.update_channel.as_deref());
}

/// Zeron's 200.
const NAV_WIDTH: f32 = 200.;
/// Zeron's settings measure.
const PAGE_WIDTH: f32 = 640.;
/// A row's floor; a row with help text grows past it.
const ROW_HEIGHT: f32 = 52.;
/// A wider control (a key field and its buttons) grows it; nothing narrows it.
const CONTROL_WIDTH: f32 = 240.;
const SECTION_GAP: f32 = 24.;
/// The longest model list Settings offers as a menu; a longer one is browsed
/// in the message box's picker.
const LISTED_MAX: usize = 30;
/// Where the words of a card's rows start: the row's 16 and the card's 1px
/// edge. The page's and the sections' titles start there too, so every word
/// on the page lines up down one edge.
const TEXT_INSET: f32 = 17.;
/// Zeron's `#ffffff08`.
const CARD_ALPHA: f32 = 0x08 as f32 / 255.0;

const SEARCH_PLACEHOLDER: &str = "Search settings";

pub fn view(s: &Luma, cx: &mut Cx<Luma>) -> El {
    let state = page(s);
    let body = match &state.values {
        None if state.load_failed => {
            luma_ui::plate("Could not load the settings", ladder::muted_foreground())
        }
        None => luma_ui::plate("Loading…", ladder::muted_foreground()),
        Some(values) => page_column(s, state, values, cx),
    };
    row()
        .key(context::SETTINGS)
        .focusable(true)
        .w_full()
        .h_full()
        .child(nav(state))
        .child(
            col()
                .key("settings/page")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .items_center()
                .scroll(ScrollSpec::default())
                .child(body),
        )
        .agent_node(Role::Card, "Settings")
}

pub fn back(_s: &Luma, _cx: &mut Cx<Luma>) -> El {
    luma_ui::float::nav_row(luma_ui::float::RowState::Rest, "settings-back")
        .key("settings/back")
        .px(10.)
        .child(
            IconName::ChevronLeft
                .el(12.)
                .color(glass::ink(glass::TEXT_SECONDARY)),
        )
        .child(
            text("Back")
                .font(fonts::sans(13., fonts::REGULAR))
                .color(glass::ink(glass::TEXT_SECONDARY)),
        )
        .on_press(|s: &mut Luma| {
            close(s);
        })
        .agent_node(Role::Button, "Back")
}

fn nav(state: &Page) -> El {
    let searching = Query::parse(state.search.text()).is_some();
    let mut nav = col()
        .w(NAV_WIDTH)
        .h_full()
        .gap(2.)
        .padding(8.)
        .border_r(1., glass::inner_rule())
        .child(
            el().px(8.)
                .pt(4.)
                .pb(4.)
                .child(
                    text("Settings")
                        .font(fonts::sans(12., fonts::MEDIUM))
                        .color(glass::ink(glass::TEXT_TERTIARY)),
                )
                .agent_node(Role::Text, "Settings"),
        )
        .child(search_field(state));
    if !searching {
        for tab in Tab::ALL {
            let chosen = tab == state.tab;
            nav = nav.child(
                luma_ui::float::nav_row(luma_ui::float::RowState::of(chosen, false), tab.label())
                    .key(format!("settings/tab/{}", tab.label()))
                    .focusable(true)
                    .child(tab.icon().el(16.).color(ladder::foreground()))
                    .child(luma_ui::float::nav_label(tab.label()))
                    .on_press(move |s: &mut Luma| show_tab(s, tab))
                    .agent_node(Role::Toggle, tab.label()),
            );
        }
    }
    nav
}

/// The nav's search: a [`luma_ui::field`] around the text field. Escape is
/// the page's ([`dismiss`]), so it needs no key handling of its own.
fn search_field(state: &Page) -> El {
    let query = state.search.text();
    let label = if query.is_empty() {
        SEARCH_PLACEHOLDER
    } else {
        query
    };
    luma_ui::field()
        .h(28.)
        .mb(6.)
        .gap(6.)
        .child(
            IconName::Search
                .el(14.)
                .color(glass::ink(glass::TEXT_TERTIARY)),
        )
        .child(
            el().grow(1.0).min_w(0.0).child(
                state
                    .search
                    .view(|s: &mut Luma| &mut page_mut(s).search)
                    .key("settings/search")
                    .on_event(|s: &mut Luma, event, _| {
                        if matches!(event, text_input::Event::Edited) {
                            page_mut(s).open_menu = None;
                        }
                    })
                    .build(),
            ),
        )
        // The label is the field's value once it has one, as the track list's
        // search does: a driver asks what it says.
        .agent_node(Role::Input, label.to_string())
}

/// A search's terms, lowercased. A row matches when its words hold every
/// one, so word order and case do not matter.
struct Query(Vec<String>);

impl Query {
    /// `None` for a query with no terms: a blank search shows the page.
    fn parse(text: &str) -> Option<Self> {
        let terms: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
        (!terms.is_empty()).then_some(Self(terms))
    }

    fn matches(&self, row: &Row) -> bool {
        self.0.iter().all(|term| row.words.contains(term.as_str()))
    }
}

fn page_column(s: &Luma, state: &Page, values: &AppSettings, cx: &mut Cx<Luma>) -> El {
    let column = col()
        .w_full()
        .max_w(PAGE_WIDTH)
        .gap(SECTION_GAP)
        .px(24.)
        .pt(40.)
        .pb(48.);
    let mut sections = |tab| match tab {
        Tab::General => general(values),
        Tab::Account => account(s, state, values),
        Tab::Ai => ai(state, values, cx),
        Tab::Shortcuts => shortcuts_sections(s, state),
        Tab::About => about(s, values),
    };
    let Some(query) = Query::parse(state.search.text()) else {
        let shown = sections(state.tab);
        return column
            .child(heading(state.tab))
            .children(shown.into_iter().map(Section::render));
    };
    let mut found = Vec::new();
    for tab in Tab::ALL {
        let matched: Vec<Section> = sections(tab)
            .into_iter()
            .filter_map(|section| section.matching(&query))
            .collect();
        if !matched.is_empty() {
            found.push(
                col()
                    .gap(SECTION_GAP)
                    .child(heading(tab))
                    .children(matched.into_iter().map(Section::render)),
            );
        }
    }
    if found.is_empty() {
        return column.child(nothing_matches(state.search.text()));
    }
    column.children(found)
}

fn heading(tab: Tab) -> El {
    col()
        .px(TEXT_INSET)
        .gap(4.)
        .child(
            text(tab.label())
                .font(fonts::sans(20., fonts::SEMIBOLD))
                .color(ladder::foreground())
                .agent_node(Role::Text, tab.label()),
        )
        .child(
            text(tab.description())
                .font(fonts::sans(13., fonts::REGULAR))
                .color(glass::ink(glass::TEXT_SECONDARY)),
        )
}

fn nothing_matches(query: &str) -> El {
    let message = format!("No settings match \u{201c}{}\u{201d}", query.trim());
    col()
        .px(TEXT_INSET)
        .items_start()
        .gap(12.)
        .child(
            text(message.clone())
                .font(fonts::sans(13., fonts::REGULAR))
                .color(glass::ink(glass::TEXT_SECONDARY))
                .agent_node(Role::Text, message),
        )
        .child(
            luma_ui::button("Clear search", Enabled::Yes)
                .key("settings/clear-search")
                .on_press(clear_search)
                .agent_node(Role::Button, "Clear search")
                .el(),
        )
}

fn general(values: &AppSettings) -> Vec<Section> {
    vec![
        section(
            "Audio",
            vec![checkbox(
                key::AUDIO_OUTPUT_ENABLED,
                "Enable Audio Output",
                values.audio_output_enabled,
                Some("When disabled, playback stays in sync but stays silent."),
            )],
            None,
        ),
        section(
            "Display",
            vec![
                checkbox(
                    key::HDR_OUTPUT,
                    "HDR output",
                    values.hdr_output,
                    Some(
                        "Used only when the display supports HDR. Bright stage light can go above the brightness of white in other windows.",
                    ),
                ),
                checkbox(
                    key::STAGE_FRAME_RATE,
                    "Show frame rate on the stage",
                    values.stage_frame_rate,
                    Some(
                        "The frames per second in the stage's corner. Click it for the frame stats.",
                    ),
                ),
            ],
            None,
        ),
        section(
            "Chat",
            vec![
                checkbox(
                    key::COMPACT_TURNS,
                    "Compact turns",
                    values.compact_turns,
                    Some(
                        "Fold a turn's thinking and tool calls behind a header. Everything the agent writes stays visible.",
                    ),
                ),
                checkbox(
                    key::ESCAPE_STOPS_TURN,
                    "Escape stops the agent",
                    values.escape_stops_turn,
                    Some("Pressing Escape in the message box stops the running turn."),
                ),
            ],
            None,
        ),
    ]
}

fn ai(state: &Page, values: &AppSettings, cx: &mut Cx<Luma>) -> Vec<Section> {
    use luma_lib::agent::engine::Engine;
    let engine = setting(
        "Default agent engine",
        Some(
            "Used for new conversations. Choose a service and model for an existing conversation beside its message box.",
        ),
        select(
            state,
            key::AGENT_ENGINE,
            Engine::CHOICES,
            values.agent_engine.key(),
            cx,
        ),
    );
    let providers = section(
        "Providers",
        match &state.providers {
            Some(providers) => providers
                .iter()
                .map(|provider| provider_row(provider, state))
                .collect(),
            None if !agents_allowed() => {
                vec![setting("Not checked while the cloud is off", None, el())]
            }
            None => vec![setting("Checking the installed agents…", None, el())],
        },
        Some("The agents installed on this device, and the accounts they are signed in with."),
    );
    if values.agent_engine != Engine::Api {
        return vec![
            section(
                "Defaults",
                vec![engine],
                Some("Uses the locally installed agent and its signed-in account."),
            ),
            providers,
        ];
    }
    vec![
        section("Defaults", vec![engine], None),
        providers,
        api_service(state, values, cx),
    ]
}

/// The API service new conversations use, and what reaching it takes: an
/// address for a person's own server, a key where it wants one, a model, and
/// a test of all three. One service shows at a time; each keeps its own key.
fn api_service(state: &Page, values: &AppSettings, cx: &mut Cx<Luma>) -> Section {
    let provider = ModelProvider::parse(&values.agent_provider).unwrap_or(ModelProvider::DEFAULT);
    let custom = provider == ModelProvider::CUSTOM;
    let mut rows = vec![setting(
        "Service",
        Some("Used for new API conversations."),
        select_with(
            state,
            key::AGENT_PROVIDER,
            AGENT_PROVIDERS,
            &values.agent_provider,
            |s, id| choose(s, key::AGENT_PROVIDER, id, connection::Event::Edited),
            cx,
        ),
    )];
    if custom {
        rows.push(custom_row(
            state,
            values,
            CustomField::Address,
            "Address",
            state.custom.refused.as_deref().unwrap_or(
                "Where the server answers: http://localhost:11434/v1 for Ollama, http://localhost:1234/v1 for LM Studio.",
            ),
        ));
    }
    let key = state
        .keys
        .iter()
        .find(|key| key.provider == provider.as_str());
    let status = values
        .agent_api_keys
        .iter()
        .find(|status| status.provider == provider.as_str());
    if let (Some(key), Some(status)) = (key, status) {
        rows.push(api_key(key, status));
    }
    rows.push(if custom {
        custom_row(
            state,
            values,
            CustomField::Model,
            "Model",
            "The model new conversations use. Type its name, or test the connection to pick one the server lists.",
        )
    } else {
        setting(
            "Model",
            Some("Used for new conversations. Choose another for one conversation beside its message box."),
            select_with(
                state,
                key::AGENT_MODEL,
                &agent_models(),
                &values.agent_model,
                |s, id| choose(s, key::AGENT_MODEL, id, connection::Event::ModelChosen),
                cx,
            ),
        )
    });
    // A gateway lists hundreds, which the message box's picker searches.
    let listed = match state.connection.phase() {
        Phase::Tested(connection::Report::Ready {
            models: Some(models),
            ..
        }) if !models.is_empty() && models.len() <= LISTED_MAX => Some(models),
        _ => None,
    };
    if let Some(models) = listed {
        let options: Vec<(&str, &str)> = models
            .iter()
            .map(|model| (model.id.as_str(), model.name.as_str()))
            .collect();
        let setting_key = provider.spec().model_setting.unwrap_or(key::AGENT_MODEL);
        rows.push(setting(
            "Listed models",
            Some("What the server has loaded."),
            select_with(
                state,
                setting_key,
                &options,
                &values.agent_model,
                move |s, id| choose(s, setting_key, id, connection::Event::ModelChosen),
                cx,
            ),
        ));
    }
    rows.push(connection_row(state, values, custom));
    section(
        "API service",
        rows,
        Some(
            "Keys are kept on this device only. A custom endpoint is any OpenAI-compatible server: Ollama, LM Studio, llama.cpp, vLLM or Fireworks, and conversations on it go only to its address. The agent needs a model that calls tools, with room for 32K tokens or more.",
        ),
    )
}

fn custom_row(
    state: &Page,
    values: &AppSettings,
    field: CustomField,
    label: &str,
    help: &str,
) -> Row {
    let name = field.name();
    let input = match field {
        CustomField::Address => &state.custom.address,
        CustomField::Model => &state.custom.model,
    };
    let draft = custom_draft(state, values, field);
    let edited = input
        .view(move |s: &mut Luma| field.input(page_mut(s)))
        .key(format!("settings/custom-{name}"))
        .draft(draft)
        .on_event(move |s: &mut Luma, event, _| match event {
            text_input::Event::Submitted => save_custom(s, field),
            text_input::Event::Cancelled => {
                let stored = page(s)
                    .values
                    .as_ref()
                    .map(|values| field.stored(values).to_string())
                    .unwrap_or_default();
                let page = page_mut(s);
                page.custom.refused = None;
                field.input(page).set_text(stored);
            }
            _ => {}
        })
        .build();
    let controls = row()
        .items_center()
        .gap(8.)
        .child(
            luma_ui::field()
                .w(CONTROL_WIDTH)
                .child(el().grow(1.0).min_w(0.0).child(edited))
                .agent_node(Role::Input, format!("Custom endpoint {name}")),
        )
        .child(
            luma_ui::button("Save", Enabled::from(draft))
                .key(format!("settings/save-custom-{name}"))
                .on_press(move |s: &mut Luma| save_custom(s, field))
                .agent_node(Role::Button, format!("Save custom endpoint {name}"))
                .el(),
        );
    setting(label, Some(help), controls)
}

fn connection_row(state: &Page, values: &AppSettings, custom: bool) -> Row {
    let model = Some(values.agent_model.as_str()).filter(|model| !model.is_empty());
    let addressed = !custom || !values.custom_base_url.is_empty();
    let (tone, words) = match state.connection.phase() {
        Phase::Untested if !addressed => (None, "Add the server's address to test it.".to_string()),
        Phase::Untested if !agents_allowed() => {
            (None, "Not tested while the cloud is off.".to_string())
        }
        Phase::Untested => (
            None,
            "Checks the server answers, streams a reply, and that the model calls tools."
                .to_string(),
        ),
        Phase::Testing { .. } => (None, "Testing…".to_string()),
        Phase::Tested(report) => {
            let (tone, words) = report.summary(model);
            (Some(tone), words)
        }
    };
    let testing = matches!(state.connection.phase(), Phase::Testing { .. });
    let ready = addressed && !testing && agents_allowed();
    let label = if testing {
        "Testing…"
    } else {
        "Test connection"
    };
    let button = luma_ui::button(label, Enabled::from(ready))
        .key("settings/test-connection")
        .on_press(test_connection)
        .agent_node(Role::Button, "Test connection")
        .el();
    let color = match tone {
        Some(Tone::Good) => ladder::status_ok(),
        Some(Tone::Warn) => ladder::status_warn(),
        Some(Tone::Bad) => ladder::status_bad(),
        None => ladder::muted_foreground(),
    };
    let element = card_row()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.)
                .child(
                    text("Connection")
                        .font(fonts::sans(13., fonts::MEDIUM))
                        .color(ladder::foreground()),
                )
                .child(
                    text(words.clone())
                        .wrap()
                        .w_full()
                        .font(fonts::sans(12., fonts::REGULAR))
                        .color(color)
                        .agent_node(Role::Text, format!("Connection · {words}")),
                ),
        )
        .child(control_slot(button));
    Row::new(element, "Connection", Some("Test connection"))
}

fn provider_row(provider: &Provider, state: &Page) -> Row {
    let service = provider.service;
    let name = service.label();
    let mut facts = Vec::new();
    let mut control = el();
    match (&provider.version, &provider.account) {
        (None, _) => {
            facts.push("Not installed".to_string());
            if provider.can_install {
                let label = if state.installing == Some(service) {
                    "Installing…"
                } else {
                    "Install"
                };
                control = luma_ui::button(label, Enabled::from(state.installing.is_none()))
                    .key(format!("settings/provider-install-{name}"))
                    .on_press(move |s: &mut Luma| install_provider(s, service))
                    .agent_node(Role::Button, format!("Install {name}"))
                    .el();
            }
        }
        (Some(version), Some(account)) => {
            facts.push(format!("v{version}"));
            facts.extend(account.name.clone());
            facts.extend(account.plan.clone());
            // A CLI that names neither still says somebody is signed in.
            if account.name.is_none() && account.plan.is_none() {
                facts.push("Signed in".into());
            }
            if let Some(usage) = &provider.usage {
                control = usage_meters(name, usage);
            }
        }
        (Some(version), None) => {
            facts.push(format!("v{version}"));
            facts.push("Not signed in".into());
            let label = if state.signing_in == Some(service) {
                "Finish in your browser…"
            } else {
                "Sign in"
            };
            control = luma_ui::button(label, Enabled::from(state.signing_in.is_none()))
                .key(format!("settings/provider-sign-in-{name}"))
                .on_press(move |s: &mut Luma| sign_in_provider(s, service))
                .agent_node(Role::Button, format!("Sign in to {name}"))
                .el();
        }
    }
    let summary = facts.join(" · ");
    let element = card_row()
        .child(
            words(name, None)
                .child(help_text(&summary).agent_node(Role::Text, format!("{name} · {summary}"))),
        )
        .child(control_slot(control));
    Row::new(element, name, Some(&summary))
}

fn usage_meters(service: &str, usage: &PlanUsage) -> El {
    let small = |words: String| {
        text(words)
            .font(fonts::sans(12., fonts::REGULAR))
            .color(ladder::muted_foreground())
    };
    col()
        .w(CONTROL_WIDTH)
        .gap(6.)
        .children(usage.windows.iter().map(|window| {
            // A plan that meters groups of models apart names the group.
            let label = match &window.group {
                Some(group) => format!("{group} · {}", window.label),
                None => window.label.clone(),
            };
            let percent = format!("{}%", (window.used * 100.).round());
            let fill = match window.used {
                used if used >= 0.95 => ladder::status_bad(),
                used if used >= 0.8 => ladder::status_warn(),
                _ => ladder::accent(),
            };
            row()
                .items_center()
                .gap(10.)
                .child(el().min_w(52.).child(small(label.clone())))
                .child(
                    el().grow(1.0)
                        .h(3.)
                        .radius(1.5)
                        .fill(glass::ink(0.12))
                        .child(
                            el().h_full()
                                .radius(1.5)
                                .fill(fill)
                                .w_frac(window.used.clamp(0., 1.)),
                        ),
                )
                .child(row().w(34.).justify_end().child(small(percent.clone())))
                .agent_node(Role::Text, format!("{service} {label} usage · {percent}"))
        }))
}

fn api_key(key: &KeyField, status: &ApiKeyStatus) -> Row {
    let provider = key.provider;
    let label = format!("{} API key", key.label);
    let shown = "API key";
    let field = key
        .input
        .view(move |s: &mut Luma| {
            &mut key_field(s, provider)
                .expect("a key field per provider")
                .input
        })
        .key(format!("settings/key-{provider}"))
        .draft(key.has_draft())
        .on_event(move |s: &mut Luma, event, _| match event {
            text_input::Event::Submitted => save_api_key(s, provider),
            text_input::Event::Cancelled => {
                if let Some(key) = key_field(s, provider) {
                    key.input.set_text("");
                }
            }
            _ => {}
        })
        .build();
    let mut controls = row()
        .items_center()
        .gap(8.)
        .child(
            luma_ui::field()
                .w(CONTROL_WIDTH)
                .child(el().grow(1.0).min_w(0.0).child(field))
                // The automation label names the field, never what is in it.
                .agent_node(Role::Input, label.clone()),
        )
        .child(
            luma_ui::button("Save", Enabled::from(key.has_draft()))
                .key(format!("settings/save-key-{provider}"))
                .on_press(move |s: &mut Luma| save_api_key(s, provider))
                .agent_node(Role::Button, format!("Save {label}"))
                .el(),
        );
    if status.hint.is_some() {
        controls = controls.child(
            luma_ui::button("Clear", Enabled::Yes)
                .key(format!("settings/clear-key-{provider}"))
                .on_press(move |s: &mut Luma| clear_api_key(s, provider))
                .agent_node(Role::Button, format!("Clear {label}"))
                .el(),
        );
    }
    let help = match &status.overridden_by {
        Some(env) => Some(format!(
            "{env} is set in the environment and is used instead of this key."
        )),
        None => status
            .optional
            .then(|| "Optional. A server on your own machine usually takes none.".to_string()),
    };
    setting(shown, help.as_deref(), controls)
}

fn key_placeholder(status: &ApiKeyStatus) -> String {
    match &status.hint {
        Some(hint) => format!("Saved key {hint}"),
        None => "Paste a key".to_string(),
    }
}

fn account(s: &Luma, state: &Page, values: &AppSettings) -> Vec<Section> {
    // The address where the session carries one: see `Account::label`. The
    // page is part of the shell, which is only drawn for a signed-in account.
    let identity = s
        .library
        .account()
        .map(|account| account.label().to_string())
        .unwrap_or_default();
    let signing_out = s.shell.signing_out;
    let label = if signing_out {
        "Signing out…"
    } else {
        "Sign out"
    };
    let rows = vec![
        setting("Signed in as", None, readonly_value(&identity, "")),
        setting(
            "Sign out",
            Some("Your venues and tracks stay on this computer for the next time you sign in."),
            luma_ui::button(label, Enabled::from(!signing_out))
                .key("settings/sign-out")
                .on_press_tx(|s: &mut Luma, tx| s.emit(Event::SignOut, tx))
                .agent_node(Role::Button, label)
                .el(),
        ),
    ];
    vec![
        section("Account", rows, None),
        privacy(&state.choices, values),
    ]
}

/// The account's two choices, and this device's usage data. The account's are
/// the server's to hold, so without an answer from it those rows say so and
/// offer nothing to press.
fn privacy(choices: &Choices, values: &AppSettings) -> Section {
    let (held, waiting) = match choices {
        Choices::Held(held) => (Some(*held), ""),
        Choices::Loading => (None, "Loading…"),
        Choices::Unreachable => (None, "Unavailable"),
    };
    let row = |key, label, help, allowed: Option<bool>, change: fn(&mut Luma, bool)| match allowed {
        Some(allowed) => toggle(key, label, allowed, Some(help), move |s: &mut Luma| {
            change(s, !allowed);
        }),
        None => setting(label, Some(help), unanswered(waiting)),
    };
    let rows = vec![
        row(
            "sync-chats",
            "Sync chats between devices",
            "Off, chats you start stay on this computer for good. Synced chats keep syncing.",
            held.map(|held| held.sync_chats),
            |s, to| data_choices(s, Some(to), None),
        ),
        row(
            "train-on-shows",
            "Let Luma train on my scores and venues",
            "Off, they are left out from now on. Uploaded audio is not covered.",
            held.map(|held| held.train_on_shows),
            |s, to| data_choices(s, None, Some(to)),
        ),
        checkbox(
            key::USAGE_DATA,
            "Send anonymous usage data",
            values.usage_data,
            Some(if values.usage_armed {
                "What you use, what fails and your hardware. Never your email, files or names."
            } else {
                "This build sends nothing."
            }),
        ),
    ];
    let note = match choices {
        Choices::Unreachable if agents_allowed() => Some(
            "Luma could not be reached, so chat sync and training cannot be changed right now.",
        ),
        Choices::Unreachable => Some(
            "This library is not connected to an account, so chat sync and training cannot be changed.",
        ),
        Choices::Loading | Choices::Held(_) => None,
    };
    section("Privacy", rows, note)
}

fn about(s: &Luma, values: &AppSettings) -> Vec<Section> {
    let build = crate::update::build(s);
    let (button, status) = crate::update::about(s);
    let channel = match build.channel {
        luma_update::Channel::Dev => build.channel,
        _ => crate::update::followed(s, values.update_channel.as_deref()),
    };
    let version = format!("Luma {} · {}", build.version, channel.name());
    let mut lines = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.)
        .child(luma_ui::caption(version.clone()));
    if let Some(status) = &status {
        // Named, so a script reads the answer to a check.
        lines = lines.child(help_text(status).agent_node(Role::Text, status.clone()));
    }
    let mut version_row = card_row().child(lines);
    if let Some(button) = button {
        version_row = version_row.child(control_slot(button));
    }
    let version_row = Row::new(version_row, &version, status.as_deref());
    vec![
        section("Version", vec![version_row], None),
        section(
            "Updates",
            vec![
                update_channel(s, values),
                checkbox(
                    key::AUTO_UPDATE,
                    "Update automatically",
                    values.auto_update,
                    Some(
                        "Checks for a new release every hour and downloads it in the background. When it is ready, Luma asks whether to relaunch now; otherwise it runs the next time you open Luma.",
                    ),
                ),
            ],
            None,
        ),
        section(
            "Help",
            vec![
                setting(
                    "Luma community",
                    Some("Share shows, ask questions and meet other Luma users."),
                    luma_ui::button("Join Discord", Enabled::Yes)
                        .key("settings/discord")
                        .on_press_tx(crate::community::join)
                        .agent_node(Role::Button, "Join Discord")
                        .el(),
                ),
                setting(
                    "Report a problem",
                    Some("Tell us what went wrong, with the recent log if you like."),
                    luma_ui::button("Report…", Enabled::Yes)
                        .key("settings/report-problem")
                        .on_press(|s: &mut Luma| crate::report::open(s, ""))
                        .agent_node(Role::Button, "Report a problem")
                        .el(),
                ),
            ],
            None,
        ),
    ]
}

fn update_channel(s: &Luma, values: &AppSettings) -> Row {
    let followed = crate::update::followed(s, values.update_channel.as_deref());
    let help = match followed {
        luma_update::Channel::Nightly => {
            "A build of the newest work, most days, less tested than a release. Choosing Stable waits for a newer stable build."
        }
        _ => "Tested releases. Nightly is a build of the newest work, most days.",
    };
    let track =
        luma_ui::float::segmented().children(luma_update::Channel::CHOICES.map(|channel| {
            luma_ui::float::segment(
                channel.name(),
                channel == followed,
                format!("settings/update-channel-{}", channel.label()),
            )
            .on_press(move |s: &mut Luma| {
                if channel != followed {
                    write_setting(s, key::UPDATE_CHANNEL, channel.label().to_string());
                }
            })
            .agent_node(Role::Toggle, channel.name())
        }));
    setting("Update channel", Some(help), track)
}

fn shortcuts_sections(s: &Luma, state: &Page) -> Vec<Section> {
    let any = !s.shell.shortcuts.value().is_empty();
    let button = luma_ui::button("Reset all", Enabled::from(any))
        .key("settings/shortcuts-reset-all")
        .on_press(shortcuts::reset_all)
        .agent_node(Role::Button, "Reset all shortcuts");
    let mut sections = vec![section(
        "Defaults",
        vec![setting(
            "Reset all shortcuts",
            Some("Put every shortcut back to the key it came with."),
            button.el(),
        )],
        None,
    )];
    for shortcut in SHORTCUTS {
        let entry = shortcut_row(s, state, shortcut);
        match sections.last_mut() {
            Some(section) if section.title == shortcut.group => section.rows.push(entry),
            _ => sections.push(section(shortcut.group, vec![entry], None)),
        }
    }
    sections
}

fn shortcut_row(s: &Luma, state: &Page, shortcut: &'static Shortcut) -> Row {
    let keys = shortcuts::shown_keys(shortcut, s.shell.shortcuts.value());
    let name = format!("{}: {}", shortcut.group, shortcut.title);
    let recording = state.recording == Some(shortcut.id);
    let refused = state
        .refused
        .as_ref()
        .filter(|(id, _)| *id == shortcut.id)
        .map(|(_, message)| message.clone());
    let customized = s.shell.shortcuts.value().contains_key(shortcut.id);

    let caps: Vec<El> = if recording {
        vec![
            luma_ui::float::key_cap()
                .child(luma_ui::float::cap_text("Press a key…"))
                .agent_node(Role::Text, "Press a key…"),
        ]
    } else if keys.is_empty() {
        vec![luma_ui::float::key_cap().child(luma_ui::float::cap_text("None"))]
    } else {
        keys.iter()
            .cloned()
            .map(luma_ui::shortcut::cap_of)
            .collect()
    };
    let recorder_key = shortcuts::recorder_key(shortcut);
    let mut recorder = row()
        .key(recorder_key)
        .focusable(true)
        .items_center()
        .gap(4.)
        .padding(3.)
        .radius(radius::CONTROL)
        .cursor(Cursor::Pointer)
        .hover_fill(glass::wash(glass::WASH_SUBTLE))
        .on_press_tx(move |s: &mut Luma, tx| shortcuts::record(s, shortcut, tx))
        .children(caps)
        .agent_node(Role::Button, name.clone());
    if recording {
        recorder = recorder.fill(glass::wash(glass::WASH_SUBTLE));
    }
    let mut control = row().items_center().gap(8.);
    if customized {
        control = control.child(
            luma_ui::button("Reset", Enabled::Yes)
                .key(format!("settings/shortcut-reset-{}", shortcut.id))
                .on_press(move |s: &mut Luma| shortcuts::reset(s, shortcut))
                .agent_node(Role::Button, format!("Reset {name}"))
                .el(),
        );
    }
    let control = control.child(recorder);
    let mut title = words(shortcut.title, None);
    // The shortcut just typed is someone else's: validation, said on the row
    // being typed into.
    if let Some(message) = refused {
        title = title.child(luma_ui::notice::line(message));
    }
    let element = card_row().child(title).child(control_slot(control));
    Row {
        words: format!("{}\n{}\n{}", shortcut.title, shortcut.group, keys.join(" ")).to_lowercase(),
        element,
    }
}

/// Kept as rows until it is drawn, so a search can keep the ones it found.
struct Section {
    title: &'static str,
    rows: Vec<Row>,
    note: Option<&'static str>,
}

/// One row of a section, and the words a search finds it by: its label and
/// its help, lowercased.
struct Row {
    words: String,
    element: El,
}

impl Row {
    fn new(element: El, label: &str, help: Option<&str>) -> Self {
        let words = match help {
            Some(help) => format!("{label}\n{help}"),
            None => label.to_string(),
        };
        Self {
            words: words.to_lowercase(),
            element,
        }
    }
}

fn section(title: &'static str, rows: Vec<Row>, note: Option<&'static str>) -> Section {
    Section { title, rows, note }
}

impl Section {
    fn matching(self, query: &Query) -> Option<Self> {
        let rows: Vec<Row> = self
            .rows
            .into_iter()
            .filter(|row| query.matches(row))
            .collect();
        (!rows.is_empty()).then_some(Self { rows, ..self })
    }

    fn render(self) -> El {
        let count = self.rows.len();
        let mut out = col()
            .gap(8.)
            .child(
                el().px(TEXT_INSET).child(
                    text(self.title)
                        .font(fonts::sans(12., fonts::MEDIUM))
                        .color(glass::ink(glass::TEXT_SECONDARY)),
                ),
            )
            .child(
                col()
                    .radius(radius::CARD)
                    .clip_rounded(radius::CARD)
                    .fill(glass::ink(CARD_ALPHA))
                    .border_all(1., glass::inner_rule())
                    .children(self.rows.into_iter().enumerate().map(|(index, row)| {
                        if index + 1 < count {
                            row.element.border_b(1., glass::inner_rule())
                        } else {
                            row.element
                        }
                    })),
            );
        if let Some(note) = self.note {
            out = out.child(el().px(TEXT_INSET).child(help_text(note)));
        }
        out
    }
}

fn card_row() -> El {
    row()
        .min_h(ROW_HEIGHT)
        .items_center()
        .gap(16.)
        .px(16.)
        .py(12.)
}

fn words(label: &str, help: Option<&str>) -> El {
    let mut words = col().grow(1.0).shrink().min_w(0.0).gap(2.).child(
        text(label.to_string())
            .font(fonts::sans(13., fonts::MEDIUM))
            .color(ladder::foreground()),
    );
    if let Some(help) = help {
        words = words.child(help_text(help));
    }
    words
}

fn setting(label: &str, help: Option<&str>, control: El) -> Row {
    let element = card_row()
        .child(words(label, help))
        .child(control_slot(control));
    Row::new(element, label, help)
}

/// [`CONTROL_WIDTH`] wide, the control against its trailing edge.
fn control_slot(control: El) -> El {
    row().min_w(CONTROL_WIDTH).justify_end().child(control)
}

fn help_text(words: &str) -> El {
    text(words.to_string())
        .wrap()
        .w_full()
        .font(fonts::sans(12., fonts::REGULAR))
        .color(ladder::muted_foreground())
}

/// What stands where a control would, while its value is the server's and
/// the server has not said.
fn unanswered(words: &'static str) -> El {
    text(words)
        .font(fonts::sans(12., fonts::REGULAR))
        .color(ladder::muted_foreground())
        .agent_node(Role::Text, words)
}

/// A boolean setting: the whole row presses, and the box sits at its end.
fn checkbox(key: &'static str, label: &'static str, checked: bool, help: Option<&str>) -> Row {
    toggle(key, label, checked, help, move |s: &mut Luma| {
        write_setting(s, key, (!checked).to_string());
    })
}

/// A row with a box at its end, and what pressing it does.
fn toggle(
    key: &'static str,
    label: &'static str,
    checked: bool,
    help: Option<&str>,
    on_press: impl Fn(&mut Luma) + 'static,
) -> Row {
    let Row { words, element } = setting(label, help, luma_ui::float::checkbox(checked));
    let element = element
        .key(format!("settings/{key}"))
        .cursor(Cursor::Pointer)
        .hover_fill(glass::wash(glass::WASH_SUBTLE))
        .on_press(on_press)
        .agent_node(Role::Checkbox, label);
    Row { words, element }
}

/// The app's one select over this screen's `(id, label)` options: labels are
/// what the chip and its rows show, ids are what the setting stores.
fn select(
    state: &Page,
    key: &'static str,
    options: &[(&str, &str)],
    value: &str,
    cx: &mut Cx<Luma>,
) -> El {
    select_with(
        state,
        key,
        options,
        value,
        move |s, id| write_setting(s, key, id),
        cx,
    )
}

/// [`select`], with what choosing an option does.
fn select_with(
    state: &Page,
    key: &'static str,
    options: &[(&str, &str)],
    value: &str,
    choose: impl Fn(&mut Luma, String) + Clone + 'static,
    _cx: &mut Cx<Luma>,
) -> El {
    let labels: Vec<&str> = options.iter().map(|(_, label)| *label).collect();
    let ids: Vec<String> = options.iter().map(|(id, _)| (*id).to_string()).collect();
    luma_ui::arg::select::luma_arg_select(
        key,
        label_of(options, value),
        &labels,
        state.open_menu == Some(key),
        move |s: &mut Luma, _| toggle_menu(s, key),
        move |s: &mut Luma, index, _| {
            if let Some(id) = ids.get(index).cloned() {
                page_mut(s).open_menu = None;
                choose(s, id);
            }
        },
    )
}

/// A value this host can show but not yet edit, drawn in the input's box so
/// the section keeps its shape.
fn readonly_value(value: &str, placeholder: &str) -> El {
    let empty = value.is_empty();
    let shown = if empty { placeholder } else { value };
    let ink = if empty {
        ladder::muted_foreground()
    } else {
        ladder::foreground()
    };
    luma_ui::field()
        .w(CONTROL_WIDTH)
        .child(
            text(shown.to_string())
                .font(fonts::sans(12., fonts::REGULAR))
                .color(ink)
                .truncate(),
        )
        .agent_node(Role::Input, shown.to_owned())
        .agent_disabled(true)
}

fn label_of<'a>(options: &'a [(&'a str, &'a str)], value: &'a str) -> &'a str {
    options
        .iter()
        .find(|(id, _)| *id == value)
        .map(|(_, label)| *label)
        .unwrap_or(if value.is_empty() { "Choose…" } else { value })
}
