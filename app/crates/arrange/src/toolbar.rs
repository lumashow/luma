use luma_core::events::ShowSource;
use luma_core::{Event, Luma};
use luma_lib::models::tracks::{BeatValidationReason, BeatValidationVerdict};
use luma_ui::button::Enabled;
use luma_ui::icons::{IconName, icon};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, ladder};
use rune::{Cx, El, Tx, col, el, row, text};

use crate::editor::Editor;

const EDIT_READOUTS_WIDTH: f32 = 190.;

const REASONS: [(&str, Option<BeatValidationReason>); 5] = [
    ("Reason (optional)", None),
    ("Wrong tempo", Some(BeatValidationReason::Tempo)),
    ("Offset", Some(BeatValidationReason::Offset)),
    ("Drift", Some(BeatValidationReason::Drift)),
    ("Bar phase", Some(BeatValidationReason::BarPhase)),
];

pub(crate) fn bar(s: &Luma, editor: &Editor) -> El {
    let editable = editor.score.editable;
    let mut bar =
        row()
            .key("arrange/toolbar")
            .flex_wrap()
            .items_center()
            .gap(12.)
            .px(16.)
            .py(8.)
            .child(readout(editor))
            .child(crate::score_switcher::trigger(s, editor))
            .child(
                luma_ui::button("Add pattern", (editable && !editor.adjusting_grid()).into())
                    .key("arrange/add-pattern")
                    .on_press_tx(|s: &mut Luma, tx| crate::insertion::add_pattern(s, tx))
                    .named("Add pattern"),
            )
            .child(
                luma_ui::button("Export show", editor.exportable().into())
                    .key("arrange/export-show")
                    .on_press_tx(export)
                    .named("Export show"),
            )
            .child(row().w(104.).items_center().justify_center().child(
                if editor.audition.active() {
                    luma_ui::button("Clear solo/mute", Enabled::Yes)
                        .map(|button| button.px(6.))
                        .key("arrange/clear-audition")
                        .on_press_tx(|s: &mut Luma, _| {
                            crate::with_active(s, |editor| {
                                editor.audition = Default::default();
                                editor.invalidate_composite();
                            });
                        })
                        .named("Clear solo and mute")
                } else {
                    luma_ui::caption(match editor.clips.len() {
                        1 => "1 pattern".to_string(),
                        count => format!("{count} patterns"),
                    })
                },
            ));
    if editable && !editor.adjusting_grid() {
        bar = bar.child(
            luma_ui::button("Inspector", Enabled::Yes)
                .key("arrange/toggle-controls")
                .on_press_tx(|s: &mut Luma, _| {
                    let hidden = crate::arrange_ref(s).inspector_hidden;
                    crate::arrange(s).inspector_hidden = !s.shell.visualizer_hidden && !hidden;
                    s.shell.visualizer_hidden = false;
                })
                .named("Toggle inspector"),
        );
    }
    if !editable {
        let title = editor.score_title();
        bar = bar
            .child(
                row()
                    .items_center()
                    .gap(5.)
                    .child(icon(IconName::Lock, 12.).color(ladder::muted_foreground()))
                    .child(luma_ui::caption("Read-only").agent_node(Role::Text, "Read-only score")),
            )
            .child(
                luma_ui::button("Duplicate to edit", Enabled::Yes)
                    .key("arrange/duplicate-read-only")
                    .on_press_tx(move |s: &mut Luma, _| duplicate(s, &title))
                    .named("Duplicate to edit"),
            );
    }
    // The vote is on a grid the track has, which the one being adjusted is
    // not yet.
    let voted = !editor.adjusting_grid()
        && editor
            .beats
            .as_ref()
            .is_some_and(|grid| !grid.beats.is_empty() && !grid.downbeats.is_empty());
    if voted {
        bar = bar.child(votes(editor));
    }
    // One slot, its width held whether or not anything is selected, so
    // selecting a pattern never reflows the toolbar and moves the timeline
    // under the pointer.
    let mut readouts = row().items_center().gap(12.).min_w(EDIT_READOUTS_WIDTH);
    if !editor.selected.is_empty() {
        readouts = readouts.child(luma_ui::caption(format!(
            "{} selected",
            editor.selected.len()
        )));
    }
    if let Some(cursor) = editor.cursor
        && !cursor.span().is_some_and(|span| editor.looping(span))
    {
        readouts = readouts.child(luma_ui::caption(match cursor.span() {
            Some((from, to)) => format!("Cursor {from:.2}-{to:.2}"),
            None => format!("Cursor {:.2}", cursor.start),
        }));
    }
    if let Some((from, to)) = editor.loop_region {
        readouts = readouts.child(luma_ui::caption(format!("Loop {from:.2}-{to:.2}")));
    }
    if editor.follow {
        readouts = readouts.child(luma_ui::caption("Follow"));
    }
    col().child(bar.child(readouts)).child(rule())
}

pub(crate) trait Named {
    fn named(self, label: impl Into<luma_ui::node::Label>) -> El;
}

impl Named for luma_ui::button::Control {
    fn named(self, label: impl Into<luma_ui::node::Label>) -> El {
        let disabled = self.enabled() == Enabled::No;
        self.el()
            .agent_node(Role::Button, label)
            .agent_disabled(disabled)
    }
}

pub(crate) fn rule() -> El {
    el().h(1.).w_full().fill(ladder::trim())
}

fn votes(editor: &Editor) -> El {
    let enabled: Enabled = (!editor.beat_validation_pending).into();
    let mut votes = row().items_center().gap(6.).child(
        text("Beat grid")
            .font(fonts::sans(12., fonts::REGULAR))
            .color(ladder::foreground()),
    );
    for (verdict, glyph, label) in [
        (
            BeatValidationVerdict::Correct,
            IconName::ThumbsUp,
            if editor.beat_verdict == BeatValidationVerdict::Correct {
                "Beat grid approved"
            } else {
                "Beat grid correct"
            },
        ),
        (
            BeatValidationVerdict::Incorrect,
            IconName::ThumbsDown,
            if editor.beat_verdict == BeatValidationVerdict::Incorrect {
                "Beat grid flagged"
            } else {
                "Needs correction"
            },
        ),
    ] {
        let selected = editor.beat_verdict == verdict;
        let next = if selected {
            BeatValidationVerdict::Unreviewed
        } else {
            verdict
        };
        // The ink a chip's label takes, so the glyph follows the chip's hover.
        let glyph = if selected {
            icon(glyph, 14.).color(ladder::primary())
        } else {
            icon(glyph, 14.)
                .color(ladder::foreground_alpha(0.9))
                .group_color(ladder::foreground())
        };
        let button = luma_ui::button("", enabled)
            .map(|el| el.w(28.).px(0.).child(glyph))
            .key(format!("arrange/{label}"))
            .on_press_tx(move |s: &mut Luma, _| save_beat_validation(s, next, None));
        votes = votes.child(button.named(label));
    }
    if editor.score.editable {
        votes = votes.child(crate::grid_edit::entry(editor));
    }
    if editor.beat_verdict == BeatValidationVerdict::Incorrect {
        let value = REASONS
            .iter()
            .find(|(_, reason)| *reason == editor.beat_reason)
            .map_or(REASONS[0].0, |(label, _)| label);
        let options: Vec<&str> = REASONS.iter().map(|(label, _)| *label).collect();
        votes = votes.child(luma_ui::arg::select::luma_arg_select(
            "beat-grid-reason",
            value,
            &options,
            editor.beat_reason_menu,
            |s: &mut Luma, _| {
                crate::with_active(s, |editor| {
                    if !editor.beat_validation_pending {
                        editor.beat_reason_menu = !editor.beat_reason_menu;
                    }
                });
            },
            |s: &mut Luma, index, _| {
                save_beat_validation(s, BeatValidationVerdict::Incorrect, REASONS[index].1);
            },
        ));
    }
    votes
}

/// Rebuilt when the whole second moves (the frame hook reports that), so the
/// words a script reads are the ones on screen.
fn readout(editor: &Editor) -> El {
    let playing = editor.transport.playing;
    let ready = editor.transport.ready && editor.transport.session.is_some();
    // One button, two labels: the label *is* the state, so a script reads
    // what the transport is doing from the same place a person does.
    let label = if playing { "Pause" } else { "Play" };
    let position = format!(
        "{} / {}",
        clock(editor.transport.position),
        clock(editor.transport.duration)
    );
    let mut readout = row()
        .items_center()
        .gap(8.)
        .child(
            luma_ui::icon_button(
                if playing {
                    IconName::Pause
                } else {
                    IconName::Play
                },
                ready.into(),
            )
            .key("arrange/transport")
            .on_press_tx(|s: &mut Luma, tx| crate::playback::toggle(s, tx))
            .named(label),
        )
        .child(luma_ui::caption(position));
    if let Some(grid) = editor.beats.as_deref() {
        readout = readout.child(luma_ui::caption(format!("{:.1} BPM", grid.bpm)));
    }
    readout.agent_node(Role::Card, "Transport")
}

/// `M:SS`, the same clock the browser's TIME column reads in.
pub(crate) fn clock(seconds: f32) -> String {
    let total = if seconds.is_finite() {
        seconds.max(0.)
    } else {
        0.
    };
    format!("{}:{:02}", (total / 60.) as u64, (total % 60.) as u64)
}

pub(crate) fn fullscreen_transport(s: &Luma, _cx: &mut Cx<Luma>) -> Option<El> {
    let editor = crate::arranged(s)?;
    let position = editor.transport.position.min(editor.transport.duration);
    let label = if editor.transport.playing {
        "Pause"
    } else {
        "Play"
    };
    let words = format!("{} / {}", clock(position), clock(editor.transport.duration));
    Some(
        row()
            .items_center()
            .gap(12.)
            .child(
                luma_ui::button(
                    label,
                    (editor.transport.ready && editor.transport.session.is_some()).into(),
                )
                .key("arrange/fullscreen-transport")
                .on_press_tx(|s: &mut Luma, tx| crate::playback::toggle(s, tx))
                .named(label),
            )
            .child(
                text(words.clone())
                    .font(fonts::sans(12., fonts::REGULAR))
                    .color(ladder::foreground())
                    .pr(8.)
                    .agent_node(Role::Text, words),
            ),
    )
}

fn export(s: &mut Luma, tx: &mut Tx) {
    let Some(editor) = crate::active(s).filter(|editor| editor.exportable()) else {
        return;
    };
    let source = ShowSource {
        track_name: s.tracks.name(&editor.track_id).unwrap_or_default(),
        duration: editor.transport.duration,
        score_id: editor.score.id.clone(),
        score: editor.graph_candidate().ok(),
    };
    s.emit(Event::ExportShow(source), tx);
}

fn duplicate(s: &mut Luma, title: &str) {
    let Some(editor) = crate::active(s) else {
        return;
    };
    let (venue, track) = (editor.venue_id.clone(), editor.track_id.clone());
    let pending = s
        .library
        .duplicate_score(&editor.score.id, &format!("{title} copy"));
    crate::score_switcher::open_minted(s, venue, track, pending, "Could not duplicate the score");
}

fn save_beat_validation(
    s: &mut Luma,
    verdict: BeatValidationVerdict,
    reason: Option<BeatValidationReason>,
) {
    let Some(editor) = crate::active(s) else {
        return;
    };
    if editor.beat_validation_pending {
        return;
    }
    let Some(grid) = editor.beats.as_deref() else {
        return;
    };
    let target = editor.target();
    let request = s
        .library
        .set_track_beat_validation(&editor.track_id, grid, verdict, reason);
    crate::edit_tab(s, &target, |editor| {
        editor.beat_reason_menu = false;
        editor.beat_validation_pending = true;
    });
    s.spawn(request, move |s, result, _| {
        let saved = result.is_ok();
        crate::edit_tab(s, &target, |editor| {
            editor.beat_validation_pending = false;
            if saved {
                editor.beat_verdict = verdict;
                editor.beat_reason = reason;
            }
        });
        if let Err(error) = result {
            s.report_failure("Could not save the beat check", error);
        }
    });
}

pub(crate) fn inspector_footer(editor: &Editor) -> El {
    let [id] = editor.selected.as_slice() else {
        return el();
    };
    let Some(clip) = editor.clips.iter().find(|c| c.id == *id) else {
        return el();
    };
    let mut footer = row().key("inspector/actions").w_full().gap(6.);
    for (action, label, glyph, active) in [
        (
            QuickAction::Loop,
            "Loop",
            IconName::ArrowDottedRotateAnticlockwise,
            editor.looping((clip.start, clip.end)),
        ),
        (
            QuickAction::Solo,
            "Solo",
            IconName::Focus,
            editor.audition.solo.as_ref() == Some(id),
        ),
        (
            QuickAction::Mute,
            "Mute",
            IconName::EyeSlash,
            editor.audition.muted.contains(id),
        ),
    ] {
        let mut button = luma_ui::chip::chip_plate(Enabled::Yes)
            .w(0.)
            .grow(1.)
            .h(28.)
            .justify_center();
        if active {
            button = button
                .fill(ladder::accent().alpha(0.48))
                .hover_fill(ladder::accent().alpha(0.62));
        }
        footer = footer.child(
            button
                .key(format!("inspector/{label}"))
                .child(glyph.el(14.).color(ladder::foreground()))
                .child(luma_ui::chip::chip_label(label))
                .on_press_tx(move |s: &mut Luma, _| quick_action(s, action))
                .agent_node(Role::Button, label),
        );
    }
    footer
}

#[derive(Clone, Copy)]
enum QuickAction {
    Loop,
    Solo,
    Mute,
}

fn quick_action(s: &mut Luma, action: QuickAction) {
    if matches!(action, QuickAction::Loop) {
        crate::with_active(s, Editor::sync_cursor);
        crate::commands::toggle_loop_region(s);
        return;
    }
    crate::with_active(s, |editor| {
        let [id] = editor.selected.as_slice() else {
            return;
        };
        if matches!(action, QuickAction::Solo) {
            editor.audition.toggle_solo(id.clone());
        } else {
            editor.audition.toggle_mute(id.clone());
        }
        editor.invalidate_composite();
    });
}
