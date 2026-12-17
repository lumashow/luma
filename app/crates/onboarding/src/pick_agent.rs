//! Not a condition of entry: lighting needs no agent, so the page can be
//! skipped and asks again at the next sign-in, until something is picked.
//!
//! Luma runs the vendor's installer and the CLI's own sign-in, as Settings →
//! Providers does, so nobody has to open a terminal.

use std::future::Future;

use luma_core::Luma;
use luma_lib::agent::engine::{catalog::Service, providers::Provider};
use luma_lib::settings::key;
use luma_ui::Borders as _;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{Enabled, fonts, glass, ladder, pill, radius};
use rune::{Cursor, Cx, El, Icon, Tx, col, el, row, text};

use crate::{door, me, me_mut};

const TITLE: &str = "Pick your agent";
const TITLE_SIZE: f32 = 28.0;
const LEAD: &str = "Runs on your own Claude or ChatGPT subscription.";
const ARENA_URL: &str = "https://luma.show/arena#standings";
const ARENA: &str = "Compare agents on the Arena";

/// Another CLI service shows only once it is installed: Luma cannot install
/// it.
const OFFERED: [Service; 2] = [Service::Claude, Service::Codex];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Install,
    SignIn,
}

pub(crate) struct PickAgent {
    providers: Option<Vec<Provider>>,
    /// Only a signed-in agent can be picked.
    chosen: Option<Service>,
    /// One at a time: each opens a browser or a download the person is
    /// watching.
    working: Option<(Service, Work)>,
    error: Option<(Service, String)>,
    busy: bool,
}

fn ready(provider: &Provider) -> bool {
    provider.version.is_some() && provider.account.is_some()
}

impl PickAgent {
    fn rows(&self) -> Vec<&Provider> {
        let Some(providers) = &self.providers else {
            return Vec::new();
        };
        providers
            .iter()
            .filter(|provider| OFFERED.contains(&provider.service) || provider.version.is_some())
            .collect()
    }

    fn provider(&self, service: Service) -> Option<&Provider> {
        self.providers
            .as_ref()?
            .iter()
            .find(|provider| provider.service == service)
    }
}

fn page(s: &mut Luma) -> Option<&mut PickAgent> {
    me_mut(s).door.pick_agent.as_mut()
}

// Every provider call starts the service's CLI, which reads the person's
// account over the network: with the cloud off (a copied library) no CLI is
// started, and the offered services read as not installed.
fn reachable() -> bool {
    luma_core::runtime::Runtime::with(|runtime| runtime.cloud)
}

fn providers(s: &Luma) -> impl Future<Output = Vec<Provider>> + Send + 'static {
    let read = s.library.agent_providers();
    async move {
        match read.await {
            Some(providers) => providers,
            None => OFFERED
                .into_iter()
                .map(|service| Provider {
                    service,
                    version: None,
                    can_install: false,
                    account: None,
                    usage: None,
                })
                .collect(),
        }
    }
}

pub(crate) fn offer(s: &mut Luma) {
    me_mut(s).door.restoring_venue = true;
    door::derive_gate(s);
    let settings = s.library.settings();
    s.spawn(settings, |s, settings, _| {
        let picked = match settings {
            Ok(settings) => settings.agent_picked,
            Err(error) => {
                log::warn!("could not read whether an agent was picked: {error}");
                true
            }
        };
        if me(s).door.sign_in.is_some() {
            me_mut(s).door.restoring_venue = false;
        } else if picked {
            door::enter_past_terms(s);
        } else {
            show(s);
        }
        door::derive_gate(s);
    });
}

fn show(s: &mut Luma) {
    let door = &mut me_mut(s).door;
    door.restoring_venue = false;
    door.pick_agent = Some(PickAgent {
        providers: None,
        chosen: None,
        working: None,
        error: None,
        busy: false,
    });
    read_agents(s);
}

fn read_agents(s: &mut Luma) {
    let generation = me(s).door.generation;
    s.spawn(providers(s), move |s, providers, _| {
        if me(s).door.generation != generation {
            return;
        }
        let Some(state) = page(s) else {
            return;
        };
        state.providers = Some(providers);
        if state.chosen.is_none() {
            state.chosen = state
                .rows()
                .into_iter()
                .find(|provider| ready(provider))
                .map(|provider| provider.service);
        }
    });
}

fn install(s: &mut Luma, service: Service) {
    if !reachable() {
        return;
    }
    let (agent, _) = s.library.agent_service();
    let pending = async move { agent.install(service).await.map_err(|e| e.to_string()) };
    run_work(s, service, Work::Install, pending);
}

/// Opens the browser.
fn sign_in(s: &mut Luma, service: Service) {
    if !reachable() {
        return;
    }
    let (agent, _) = s.library.agent_service();
    let pending = async move { agent.sign_in(service).await.map_err(|e| e.to_string()) };
    run_work(s, service, Work::SignIn, pending);
}

fn run_work(
    s: &mut Luma,
    service: Service,
    work: Work,
    pending: impl Future<Output = Result<(), String>> + Send + 'static,
) {
    let Some(state) = page(s) else {
        return;
    };
    if state.working.is_some() {
        return;
    }
    state.working = Some((service, work));
    state.error = None;
    let generation = me(s).door.generation;
    let read = providers(s);
    let done = async move {
        let result = pending.await;
        (result, read.await)
    };
    s.spawn(done, move |s, (result, providers), _| {
        if me(s).door.generation != generation {
            return;
        }
        let Some(state) = page(s) else {
            return;
        };
        state.working = None;
        state.providers = Some(providers);
        if let Err(error) = result {
            log::warn!("{} {work:?}: {error}", service.label());
            state.error = Some((service, error));
            return;
        }
        let Some(provider) = state.provider(service).cloned() else {
            return;
        };
        if ready(&provider) {
            state.chosen = Some(service);
        } else if work == Work::Install && provider.version.is_some() {
            // Installed and nobody signed in: the next step is the sign-in,
            // so take it rather than ask for another press.
            sign_in(s, service);
        }
    });
}

/// Without one, go on with nothing saved: the page asks again next time.
fn leave(s: &mut Luma) {
    let Some(state) = page(s) else {
        return;
    };
    if state.busy {
        return;
    }
    let Some(service) = state
        .chosen
        .filter(|&service| state.provider(service).is_some_and(ready))
    else {
        me_mut(s).door.pick_agent = None;
        return door::enter_past_terms(s);
    };
    state.busy = true;
    let write = s
        .library
        .set_setting(key::AGENT_ENGINE, service.engine().key());
    let generation = me(s).door.generation;
    s.spawn(write, move |s, result, _| {
        // A pick that cannot be saved still lets the account in: the page is
        // not a condition of entry, and asks again next time.
        if let Err(error) = result {
            log::warn!("could not save the picked agent: {error}");
        }
        if me(s).door.generation != generation || me(s).door.pick_agent.is_none() {
            return;
        }
        me_mut(s).door.pick_agent = None;
        door::enter_past_terms(s);
    });
}

static CLAUDE: Icon = Icon::svg("services/claude", include_str!("../assets/claude.svg"));
static OPENAI: Icon = Icon::svg("services/openai", include_str!("../assets/openai.svg"));
static ANTIGRAVITY: Icon = Icon::svg(
    "services/antigravity",
    include_str!("../assets/antigravity.svg"),
);
static OPENROUTER: Icon = Icon::svg(
    "services/openrouter",
    include_str!("../assets/openrouter.svg"),
);
static VERCEL: Icon = Icon::svg("services/vercel", include_str!("../assets/vercel.svg"));

fn service_logo(service: Service, size: f32) -> El {
    let icon = match service {
        Service::Claude => &CLAUDE,
        Service::Codex => &OPENAI,
        Service::Antigravity => &ANTIGRAVITY,
        Service::OpenRouter => &OPENROUTER,
        Service::Vercel => &VERCEL,
        Service::Custom => luma_ui::icons::IconName::Network.svg(),
    };
    rune::icon(icon, size).icon_one_color()
}

fn agent_row(state: &PickAgent, provider: &Provider) -> El {
    let service = provider.service;
    let name = service.label();
    let working = state
        .working
        .filter(|(busy, _)| *busy == service)
        .map(|(_, work)| work);
    let idle = state.working.is_none();
    let error = state
        .error
        .as_ref()
        .filter(|(failed, _)| *failed == service)
        .map(|(_, error)| error.clone());
    let is_ready = ready(provider);
    let chosen = is_ready && state.chosen == Some(service);
    let status: String = match (&provider.version, &provider.account, working) {
        (_, _, Some(Work::Install)) => "Installing…".into(),
        (_, _, Some(Work::SignIn)) => "Finish signing in in your browser…".into(),
        (None, _, None) => "Not installed".into(),
        (Some(_), None, None) => "Installed · Not signed in".into(),
        (Some(_), Some(account), None) => {
            let facts: Vec<String> = account
                .name
                .iter()
                .chain(account.plan.iter())
                .cloned()
                .collect();
            if facts.is_empty() {
                "Signed in".into()
            } else {
                facts.join(" · ")
            }
        }
    };
    let action = |label: String, act: fn(&mut Luma, Service)| -> El {
        luma_ui::button(&label, Enabled::from(idle))
            .key(format!("pick-agent-{label}"))
            .on_press(move |s: &mut Luma| act(s, service))
            .agent_node(Role::Button, label)
            .el()
    };
    let control = match (&provider.version, &provider.account) {
        _ if working.is_some() => None,
        (None, _) if provider.can_install => Some(action(format!("Install {name}"), install)),
        (Some(_), None) => Some(action(format!("Sign in to {name}"), sign_in)),
        _ if is_ready => Some(radio(chosen)),
        _ => None,
    };
    let manual = (provider.version.is_none() && !provider.can_install)
        .then(|| luma_lib::agent::engine::install::manual_command(service))
        .flatten();
    let mut head = row()
        .items_center()
        .gap(12.0)
        .child(service_logo(service, 18.0).color(ladder::foreground_alpha(0.85)))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(name)
                        .font(fonts::sans(14.0, fonts::MEDIUM))
                        .color(ladder::foreground()),
                )
                .child(
                    text(status.clone())
                        .truncate()
                        .font(fonts::sans(12.5, fonts::REGULAR))
                        .color(ladder::foreground_alpha(0.55)),
                ),
        );
    if let Some(control) = control {
        head = head.child(control);
    }
    let mut card = col()
        .key(format!("pick-agent-row-{name}"))
        .w_full()
        .gap(6.0)
        .px(16.0)
        .py(12.0)
        .radius(radius::CARD)
        .border_all(1.0, glass::hairline(if chosen { 0.42 } else { 0.12 }))
        .child(head);
    if chosen {
        card = card.fill(glass::ink(0.06));
    }
    if is_ready && !chosen {
        card = card.cursor(Cursor::Pointer).hover_fill(glass::ink(0.04));
    }
    if is_ready {
        card = card.on_press(move |s: &mut Luma| {
            if let Some(state) = page(s) {
                state.chosen = Some(service);
            }
        });
    }
    if let Some(command) = manual {
        card = card.child(
            text(format!("To install it, run in a terminal: {command}"))
                .wrap()
                .font(fonts::sans(12.0, fonts::REGULAR))
                .color(ladder::foreground_alpha(0.55)),
        );
    }
    if let Some(error) = error {
        card = card.child(luma_ui::notice::line(error));
    }
    // The ring says which is picked; the label says it to a test.
    card.agent_node(
        Role::Toggle,
        format!("{name} · {status}{}", if chosen { " · Picked" } else { "" }),
    )
}

fn radio(chosen: bool) -> El {
    let mut ring = row().size(16.0, 16.0).center().radius(8.0).border_all(
        1.0,
        ladder::foreground_alpha(if chosen { 0.9 } else { 0.35 }),
    );
    if chosen {
        ring = ring.child(
            el().size(8.0, 8.0)
                .radius(4.0)
                .fill(ladder::foreground_alpha(0.9)),
        );
    }
    ring
}

pub(crate) fn screen(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(state) = me(s).door.pick_agent.as_ref() else {
        return el();
    };
    let mut rows = col().w(pill::WIDTH).gap(10.0);
    match &state.providers {
        None => {
            rows = rows.child(
                text("Looking for agents on this computer…")
                    .font(fonts::sans(13.5, fonts::REGULAR))
                    .color(ladder::foreground_alpha(0.55))
                    .agent_node(Role::Text, "Looking for agents"),
            );
        }
        Some(_) => {
            for provider in state.rows() {
                rows = rows.child(agent_row(state, provider));
            }
        }
    }
    let picked = state
        .chosen
        .and_then(|service| state.provider(service))
        .is_some_and(ready);
    let way_off = if picked {
        let enabled = !state.busy && state.working.is_none();
        pill::primary("Continue", Enabled::from(enabled))
            .key("pick-agent-leave")
            .map(|el| el.focusable(true))
            .on_press(leave)
            .agent_node(Role::Button, "Continue")
            .agent_disabled(!enabled)
            .el()
    } else {
        pill::secondary("Skip for now")
            .key("pick-agent-leave")
            .focusable(true)
            .on_press(leave)
            .agent_node(Role::Button, "Skip for now")
    };
    let arena = pill::link(ARENA)
        .key("pick-agent-arena")
        .focusable(true)
        .on_press_tx(|_: &mut Luma, tx: &mut Tx| {
            let _ = tx.open_url(ARENA_URL);
        })
        .agent_node(Role::Button, ARENA);
    col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .py(pill::HEAD_GAP)
        .items_center()
        .justify_center()
        .gap(pill::HEAD_GAP)
        .child(
            col()
                .w(pill::WIDTH)
                .gap(10.0)
                .child(
                    text(TITLE)
                        .font(fonts::sans(TITLE_SIZE, fonts::REGULAR))
                        .color(ladder::foreground())
                        .agent_node(Role::Text, TITLE),
                )
                .child(
                    text(LEAD)
                        .wrap()
                        .font(fonts::sans(13.5, fonts::REGULAR).lh(20.0))
                        .color(ladder::foreground_alpha(0.62)),
                ),
        )
        .child(rows)
        .child(
            col()
                .items_center()
                .gap(pill::GAP)
                .child(way_off)
                .child(arena),
        )
}
