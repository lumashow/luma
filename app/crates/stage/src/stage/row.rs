use std::collections::BTreeMap;

use glam::Vec2;
use luma_core::{LibraryError, Luma};
use luma_ui::float::{self, Dismiss};
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use rune::{El, Tx, text};

use super::hand::{self, Hand, Holding};
use super::page::{build_mut, build_state};

/// The preview is solved immediately rather than on the first edit, so the
/// popover opens over a picture that already answers "what would one look
/// like here" — which is the question the count is an adjustment to.
pub(crate) fn configure(s: &mut Luma, what: Holding, node: String, socket: String, at: Vec2) {
    let Some(build) = build_mut(s) else {
        return;
    };
    let host_label = build.label_of(&node);
    build.hand = Hand::Configuring(Box::new(hand::Configuring {
        what,
        host_node: node,
        host_label,
        host_socket: socket,
        at,
        count: 1,
        layout: luma_scene::distribute::Layout::Even,
        preview: Ok(Vec::new()),
    }));
    build.repreview();
}

pub(crate) fn set_count(s: &mut Luma, count: usize) {
    if let Some(build) = build_mut(s) {
        if let Hand::Configuring(row) = &mut build.hand {
            row.count = count.max(1);
        }
        build.repreview();
    }
}

pub(crate) fn set_layout(s: &mut Luma, layout: luma_scene::distribute::Layout) {
    if let Some(build) = build_mut(s) {
        if let Hand::Configuring(row) = &mut build.hand {
            row.layout = layout;
        }
        build.repreview();
    }
}

/// The one press that answers a refusal, and it is a *preview* press: the
/// host really does get longer, because that is an edit to the room and the
/// room is where a truss's span lives — but the row itself is still only
/// previewed, so the operator sees the fit before committing to it.
pub(crate) fn extend_host(s: &mut Luma) {
    let Some(build) = build_state(s) else {
        return;
    };
    let venue = build.venue_id.clone();
    let Some(row) = build.hand.configuring() else {
        return;
    };
    let Err(luma_scene::distribute::Fit::TooLong { needed_m, .. }) = row.preview else {
        return;
    };
    let host = row.host_node.clone();
    let pending = s.library.set_params(
        &venue,
        &host,
        BTreeMap::from([("span".to_string(), needed_m)]),
        None,
    );
    s.spawn(pending, |s, _, tx| super::edit::reload_stage(s, tx));
}

pub(crate) fn apply_row(s: &mut Luma) {
    let Some(build) = build_state(s) else {
        return;
    };
    let venue = build.venue_id.clone();
    let Some(row) = build.hand.configuring() else {
        return;
    };
    // A refused row has no poses, and a partial distribution is not one.
    if row.preview.is_err() {
        return;
    }
    let Holding::Fixture { path, mode, .. } = &row.what else {
        return;
    };
    let Some(mode) = mode.clone() else {
        return;
    };
    let pending = s.library.distribute(
        &venue,
        Some((row.host_node.as_str(), row.host_socket.as_str())),
        path,
        &mode,
        row.count,
        row.layout.into(),
        None,
    );
    place_row(s, pending, Hand::Idle);
}

pub(super) fn place_row(
    s: &mut Luma,
    pending: impl std::future::Future<
        Output = Result<luma_lib::models::distribute::DistributeReport, LibraryError>,
    > + Send
    + 'static,
    then: Hand,
) {
    let Some(build) = build_mut(s) else {
        return;
    };
    let snapshot = build.snapshot();
    build.hand = then;
    build.committing = true;
    s.spawn(pending, move |s, report, tx| {
        if let Some(build) = build_mut(s) {
            build.committing = false;
            if report.as_ref().is_ok_and(|report| report.refusal.is_none()) {
                build.remember(snapshot);
            }
        }
        if let Err(error) = &report {
            s.report_failure("The lights were not placed", error);
        }
        // The row's own report carries no venue, so the room is re-read
        // rather than adopted — one more round trip, and the only verb that
        // needs it.
        super::edit::reload_stage(s, tx);
    });
}

pub(crate) struct ConfigureView {
    pub(crate) host: String,
    pub(crate) what: String,
    pub(crate) at: Vec2,
    pub(crate) count: usize,
    pub(crate) even: bool,
    pub(crate) fits: Result<usize, String>,
    pub(crate) offer: Option<String>,
    pub(crate) ready: bool,
}

fn small(words: String, color: rune::Color) -> El {
    text(words)
        .font(luma_ui::fonts::sans(11.0, luma_ui::fonts::REGULAR))
        .color(color)
}

/// In the viewport and not a modal, because every control on it changes the
/// picture behind it: the count and the layout are questions about what the
/// room would look like, and a card that covered the room while asking them
/// would be asking the operator to imagine the answer it is already drawing.
pub(super) fn configure_card(view: &ConfigureView) -> El {
    let mut card = float::popover_card().w(260.0).gap(8.0).padding(8.0);
    card = card.child(float::label(view.what.clone())).child(
        small(view.host.clone(), ladder::foreground_alpha(0.45))
            .agent_node(Role::Text, format!("On {}", view.host)),
    );

    card = card.child(float::field_row(
        "Count",
        float::scrub(
            "stage-count",
            view.count as f64,
            1.0,
            MAX_COUNT,
            1.0,
            CONTROL_WIDTH,
            |s: &mut Luma, value: f64, _tx: &mut Tx| {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let count = value.round().max(1.0) as usize;
                set_count(s, count);
            },
        ),
    ));

    // Two of the three layouts: even always fits, a pitch is the one that can
    // be refused, and the third is a pair of fractions that wants a handle on
    // the picture rather than a cell in a card.
    let mut track = float::segmented().w(CONTROL_WIDTH);
    for (name, even) in [("Even", true), ("Spacing", false)] {
        track = track.child(
            float::segment(name, view.even == even, name)
                .on_press(move |s: &mut Luma| {
                    let layout = if even {
                        luma_scene::distribute::Layout::Even
                    } else {
                        luma_scene::distribute::Layout::Spacing(DEFAULT_PITCH_M)
                    };
                    set_layout(s, layout);
                })
                .agent_node(Role::Toggle, name),
        );
    }
    card = card.child(float::field_row("Layout", track));

    // The fit, always — a row that fits says so as quietly as one that does
    // not says why. Both sit directly above the button they qualify.
    match &view.fits {
        Ok(placed) => {
            let fit = format!("{placed} will fit");
            card = card.child(
                small(fit.clone(), ladder::foreground_alpha(0.45)).agent_node(Role::Text, fit),
            );
        }
        Err(why) => {
            card = card.child(
                small(why.clone(), ladder::status_warn()).agent_node(Role::Text, why.clone()),
            );
            if let Some(offer) = &view.offer {
                card = card.child(
                    float::btn(offer.clone(), "stage-extend")
                        .w_full()
                        .on_press(extend_host)
                        .agent_node(Role::Button, offer.clone()),
                );
            }
        }
    }

    let ready = view.ready;
    let mut place = float::btn_primary("Place").key("stage-place-row").w_full();
    if !ready {
        place = place.opacity(float::INERT_OPACITY);
    }
    card = card.child(place.on_press(apply_row).agent_node_with(
        Role::Button,
        "Place",
        NodeFlags::disabled(!ready),
    ));

    float::anchored_at(
        "stage-configure",
        (view.at.x, view.at.y),
        Dismiss::on_press_out(|s: &mut Luma, tx: &mut Tx| super::page::escape(s, tx)),
        // The card reports its own bounds, because *where it is* is a claim:
        // the spec asks it to sit on the face that was clicked, and only the
        // rectangle can say whether it did.
        card.agent_node(Role::Card, "Row popover"),
    )
}

pub(super) const MAX_COUNT: f64 = 24.0;

pub(super) const DEFAULT_PITCH_M: f64 = 1.0;

/// The width of a control inside the configure popover — the card, less both
/// gutters.
const CONTROL_WIDTH: f32 = 244.0;
