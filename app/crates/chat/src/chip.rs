//! A call is a JSON input and a JSON output, over the wire and in storage, so
//! that is what the detail card shows, unwrapped one level into `key value`
//! rows so a reader is not decoding a wire format. A renderer per tool would be
//! a second place that has to know each schema, and it would go stale the
//! first time a tool grew an argument.
//!
//! `python` is the one tool with a view of its own, because its output is a
//! typed cell result and its figures are pictures: see [`crate::python_cell`].

use luma_core::Luma;
use luma_lib::agent::{ToolPart, ToolState};
use luma_ui::Borders as _;
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role as NodeRole};
use rune::text::Span;
use rune::{Color, Cursor, Easing, El, LoopSpec, SpringPair, Transition, col, el, row, text};

use crate::python_cell::{Cell, Status};
use crate::theme::{self, Theme};
use crate::transcript::RowCtx;

/// Ported from `tool-verbs.ts` and the track agent's `VOCAB`: the vocabulary
/// is small and closed, and a tool the table does not know narrates as "tool"
/// rather than as its wire name, because a chip is prose, not a symbol.
struct Verb {
    running: &'static str,
    past: &'static str,
    noun: &'static str,
}

const DEFAULT_VERB: Verb = Verb {
    running: "Running",
    past: "Ran",
    noun: "tool",
};

fn verb(tool: &str) -> Verb {
    match tool {
        "skill" => Verb {
            running: "Reading",
            past: "Read",
            noun: "skill",
        },
        "report_problem" => Verb {
            running: "Writing",
            past: "Wrote",
            noun: "problem report",
        },
        // The words React's pill used: a subagent is *started*, and later it
        // has *finished*. The phrasing stays in this one table so the
        // automation tree and the pill's trailing line cannot drift.
        "subagent" => Verb {
            running: "Started",
            past: "Finished",
            noun: "subagent",
        },
        _ => DEFAULT_VERB,
    }
}

/// In characters. The chip is one line; detail that would wrap has to stop
/// somewhere, and stopping at a constant keeps every chip the same shape.
const DETAIL_MAX: usize = 48;

pub struct Label {
    pub verb: String,
    pub detail: Option<String>,
    pub failed: bool,
    pub running: bool,
}

impl Label {
    #[must_use]
    pub fn text(&self) -> String {
        format!("{}{}", self.verb, self.detail.as_deref().unwrap_or(""))
    }
}

/// The painted text with the red dot spelled out, because a driver cannot see
/// a colour.
pub fn label(tool: &ToolPart, awaits_setup: bool) -> String {
    let parts = label_parts(tool, awaits_setup);
    if parts.failed {
        format!("{} · Failed", parts.text())
    } else {
        parts.text()
    }
}

/// The phrasing lives in this one function rather than being assembled at the
/// element, so the painted chip and the automation tree cannot drift.
pub fn label_parts(tool: &ToolPart, awaits_setup: bool) -> Label {
    let running = matches!(
        tool.state,
        ToolState::InputStreaming | ToolState::InputAvailable
    );
    if tool.tool_name() == "python" {
        let failed = matches!(tool.state, ToolState::OutputError)
            || tool.error_text.is_some()
            || tool
                .output
                .as_ref()
                .and_then(|output| output.get("status"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|status| matches!(status, "error" | "failed" | "interrupted"));
        // The model writes its own verb in both tenses. A call made before
        // the schema asked for one falls back to the default verb, which
        // reads well before the noun phrase those calls were asked for.
        let verb = if running {
            string_arg(tool, "verb")
        } else {
            string_arg(tool, "verbPast").or_else(|| string_arg(tool, "verb"))
        }
        .map(|verb| clip(&one_line(&verb), VERB_MAX))
        .unwrap_or_else(|| {
            let tense = if running {
                DEFAULT_VERB.running
            } else {
                DEFAULT_VERB.past
            };
            tense.to_string()
        });
        let detail = detail(tool).unwrap_or_else(|| "analysis".into());
        // On a first launch setup takes minutes, and a cold kernel seconds to
        // minutes; the model's verb would claim work that has not begun.
        if running && awaits_setup {
            return Label {
                verb: "Starting Python".into(),
                detail: Some(format!(" · {detail}")),
                failed,
                running,
            };
        }
        return Label {
            verb,
            detail: Some(format!(" {detail}")),
            failed,
            running,
        };
    }
    let verb = verb(tool.tool_name());
    let tense = if running { verb.running } else { verb.past };
    Label {
        verb: format!("{tense} {}", verb.noun),
        detail: detail(tool).map(|detail| format!(" · {detail}")),
        failed: matches!(tool.state, ToolState::OutputError),
        running,
    }
}

/// In characters. The model writes the verb, so it needs a bound of its own.
const VERB_MAX: usize = 24;

/// Routed by tool, as the TypeScript original routes `formatLabel`: each tool
/// owns what its own call is *about*. The whole argument object is one click
/// away in the detail card, so this is a title, not a summary of the
/// arguments.
fn detail(tool: &ToolPart) -> Option<String> {
    let line = match tool.tool_name() {
        // The model-authored purpose, never the code: the code is in the card.
        "python" => string_arg(tool, "purpose"),
        "skill" => string_arg(tool, "name"),
        // The model's own 3–5 word label, for the same reason `python` titles
        // by `purpose`: the brief it was handed is a paragraph.
        "subagent" => string_arg(tool, "description"),
        // Guessing at a field name would put whichever argument happened to
        // match into the title.
        _ => None,
    }?;
    Some(clip(&one_line(&line), DETAIL_MAX))
}

fn string_arg(tool: &ToolPart, key: &str) -> Option<String> {
    let value = tool.input.as_ref()?.get(key)?.as_str()?.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// A title that wrapped would break the chip's one line, and a newline in a
/// noun phrase is never meaningful.
fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(line: &str, max: usize) -> String {
    if line.chars().count() <= max {
        return line.to_string();
    }
    let head: String = line.chars().take(max.saturating_sub(1)).collect();
    format!("{head}…")
}

pub fn tool_row(tool: &ToolPart, ctx: &RowCtx) -> El {
    chip_row(tool, ctx)
}

/// Read off the *stored output*, not off [`ToolState`]: a subagent that ran
/// and failed still answers its call successfully, because losing the child's
/// thread id would lose the only record of what it did. A call with no output
/// yet has not finished, and the loop never fabricates a finish call.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Delegation {
    Working,
    Finished,
    Failed,
}

impl Delegation {
    /// In React's own words.
    fn line(self) -> &'static str {
        match self {
            Self::Working => "started working",
            Self::Finished => "finished working",
            Self::Failed => "failed",
        }
    }
}

fn delegation(tool: &ToolPart) -> Delegation {
    if matches!(tool.state, ToolState::OutputError) || tool.error_text.is_some() {
        return Delegation::Failed;
    }
    let Some(output) = tool.output.as_ref() else {
        return Delegation::Working;
    };
    match output
        .get("outcome")
        .and_then(|outcome| outcome.get("status"))
        .and_then(serde_json::Value::as_str)
    {
        Some("merged") => Delegation::Finished,
        // Conflicted or failed. Both mean nothing was applied, and the chip has
        // one column for that.
        Some(_) => Delegation::Failed,
        // An output this build cannot read is still an output: the call is over.
        None => Delegation::Finished,
    }
}

fn child_thread(tool: &ToolPart) -> Option<String> {
    Some(
        tool.output
            .as_ref()?
            .get("childThreadId")?
            .as_str()?
            .to_owned(),
    )
}

/// A tool chip's grammar (verb, chevron, card) exists so a reader can see
/// *what a call did*. A subagent's call did one thing, a whole conversation,
/// and that is a thread id away, so the row spends its width on the two facts
/// that identify the child instead: its face and the label the model wrote.
///
/// It is the *only* durable way into that child (the floating pill counts
/// live state and is gone the moment nothing runs), which is why it stays
/// pressable once the delegation is over.
fn subagent_pill(tool: &ToolPart, ctx: &RowCtx) -> El {
    let theme = ctx.theme;
    let state = delegation(tool);
    let text_label = label(tool, ctx.awaits_setup(tool));
    let description = detail(tool).unwrap_or_else(|| "Subagent".into());
    let tint = match state {
        Delegation::Failed => theme.danger,
        _ => theme.text_muted,
    };
    let child = child_thread(tool);
    let pill = luma_ui::float::chip()
        .key(format!("{}/subagent-{}", ctx.key.scope(), tool.call_id))
        .gap(theme::SPACE_XS + 2.0)
        .max_w(PILL_MAX_WIDTH)
        .px(theme::SPACE_SM)
        .on_press_tx(move |s: &mut Luma, tx| crate::subagents::show(s, child.clone(), tx))
        .child(crate::subagents::avatar(
            &tool.call_id,
            crate::subagents::AVATAR,
        ))
        .child(
            text(description)
                .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::MEDIUM))
                .color(tint)
                .truncate()
                .min_w(0.0)
                .shrink(),
        );
    row()
        .h(PILL_ROW_HEIGHT)
        .items_center()
        .gap(theme::SPACE_SM)
        .child(pill)
        .child(
            text(state.line())
                .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR))
                .color(theme.text_faint)
                // Named in its own right: the pill's title says *which*
                // delegation and this says *where it got to*, and a tree that
                // reported only the former could not tell the two apart.
                .agent_node(NodeRole::Text, state.line()),
        )
        .agent_node(NodeRole::Chip, text_label)
}

const PILL_MAX_WIDTH: f32 = 256.0;

/// A tool row's 13 px label leaves about 7 px of air above and below it in
/// [`theme::CHIP_HEIGHT`]; the pill's filled box would leave 2 px, so the row
/// grows until the box has the same air.
const PILL_ROW_HEIGHT: f32 = luma_ui::CONTROL_HEIGHT + 2.0 * 7.0;

pub(crate) fn fold_fade() -> Transition {
    Transition {
        insertion: rune::Effect {
            opacity: 0.0,
            ..rune::Effect::IDENTITY
        },
        removal: rune::Effect {
            opacity: 0.0,
            ..rune::Effect::IDENTITY
        },
        springs: SpringPair::new(luma_ui::motion::QUICK, luma_ui::motion::QUICK),
        ..Transition::identity()
    }
}

fn chip_row(tool: &ToolPart, ctx: &RowCtx) -> El {
    if tool.tool_name() == "subagent" {
        return subagent_pill(tool, ctx);
    }
    let theme = ctx.theme;
    let awaits = ctx.awaits_setup(tool);
    let text_label = label(tool, awaits);
    let cell = ctx.cells.borrow_mut().read(tool);
    let open = ctx.is_expanded(&tool.call_id);
    let parts = label_parts(tool, awaits);
    let failed = parts.failed
        || cell
            .as_ref()
            .is_some_and(|cell| matches!(cell.status(), Status::Raised | Status::Stopped));
    // A call left running in a settled turn was interrupted: it is not
    // working, so it does not shimmer.
    let shimmer = parts.running && ctx.live;
    let key = format!("{}/chip-{}", ctx.key.scope(), tool.call_id);
    let (panel, call_id) = (ctx.key.clone(), tool.call_id.clone());
    let mut summary = row()
        .key(key.clone())
        .h(theme::CHIP_HEIGHT)
        .items_center()
        .gap(theme::SPACE_SM)
        .radius(luma_ui::radius::CONTROL)
        .cursor(Cursor::Pointer)
        .hover_fill(theme::wash(0.04))
        .child(two_tone(&parts, &format!("{key}/label"), shimmer, theme));
    if failed {
        summary = summary.child(
            el().size(FAILED_DOT, FAILED_DOT)
                .radius(FAILED_DOT / 2.0)
                .fill(theme.danger),
        );
    }
    // The *summary* is the control, not the whole block: a press on the
    // container would collapse the detail out from under anyone reading, or
    // selecting from, what they just opened.
    let detail_key = format!("{key}/detail");
    let summary = summary
        .child(chevron(open, theme))
        .on_press_tx(move |s: &mut Luma, tx| {
            tx.keep_on_screen(key.clone());
            crate::panel::toggle_tool(s, &panel, &call_id);
        })
        .agent_node(NodeRole::Chip, text_label);
    let fold_fade = fold_fade();
    let mut block = col()
        .w_full()
        .child_exit(fold_fade)
        .child(summary);
    if open {
        block = block.child(
            detail_card(tool, cell.as_deref(), ctx)
                .key(detail_key)
                .transition(fold_fade),
        );
    }
    block
}

pub fn work_header(label: &str, open: bool, run: String, running: bool, ctx: &RowCtx) -> El {
    let theme = ctx.theme;
    let parts = Label {
        verb: label.to_string(),
        detail: None,
        failed: false,
        running,
    };
    let key = format!("{}/work-{run}", ctx.key.scope());
    let panel = ctx.key.clone();
    row()
        .key(key.clone())
        .h(theme::CHIP_HEIGHT)
        .items_center()
        .gap(theme::SPACE_SM)
        .radius(luma_ui::radius::CONTROL)
        .cursor(Cursor::Pointer)
        .hover_fill(theme::wash(0.04))
        .child(two_tone(&parts, &format!("{key}/label"), running, theme))
        .child(chevron(open, theme))
        .on_press_tx(move |s: &mut Luma, tx| {
            tx.keep_on_screen(key.clone());
            crate::panel::toggle_work(s, &panel, &run);
        })
        .agent_node(NodeRole::Chip, label.to_string())
}

fn chevron(open: bool, theme: &Theme) -> El {
    let icon = if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    el().size(theme::CHIP_CHEVRON, theme::CHIP_CHEVRON)
        .center()
        .child(icon.el(theme::CHIP_CHEVRON - 2.0).color(theme.text_faint))
}

const FAILED_DOT: f32 = 6.0;

/// In seconds.
const SHIMMER_PERIOD: f64 = 1.8;

/// Half-width of the shimmer's bright band, in characters.
const SHIMMER_BAND: f32 = 6.0;

const LABEL_SIZE: f32 = 13.0;

/// A bright copy slides back by the amount its window slides, so it stays on
/// the label's glyphs. Both loops share one period and one delay, and the
/// delay puts every chip's pass on one clock.
fn two_tone(parts: &Label, key: &str, shimmer: bool, theme: &Theme) -> El {
    let words = parts.text();
    let font = luma_ui::fonts::sans(LABEL_SIZE, luma_ui::fonts::REGULAR);
    let base = text(words.clone())
        .key(key.to_string())
        .font(font)
        .color(theme.text_muted)
        .spans(vec![
            Span::new(parts.verb.len(), words.len()).color(theme.text_faint),
        ])
        .truncate()
        .min_w(0.0)
        .shrink();
    let mut label = row().min_w(0.0).shrink().clip_rounded(0.0).child(base);
    if shimmer && !words.is_empty() {
        label = label.child(sheen(&words, font, theme.text));
    }
    label
}

fn sheen(words: &str, font: rune::TextStyle, lit: Color) -> El {
    let width = luma_ui::paint::width(words, font);
    let chars = words.chars().count() as f32;
    // The band enters before the first character and leaves after the last,
    // so each pass enters and leaves the label rather than jumping in it.
    let band = 2.0 * SHIMMER_BAND * width / chars;
    let since = SHIMMER_EPOCH.with(|epoch| epoch.elapsed().as_secs_f64());
    let delay = (-since / SHIMMER_PERIOD).rem_euclid(1.0) * SHIMMER_PERIOD;
    let pass = |from: f32, to: f32| LoopSpec {
        delay,
        ..LoopSpec::slide(SHIMMER_PERIOD, [from, 0.0], [to, 0.0]).easing(Easing::LINEAR)
    };
    let copy = el()
        .absolute(0.0, 0.0)
        .w(band)
        .h_full()
        .looping(pass(1.0, -width / band))
        .child(
            text(words.to_string())
                .font(font)
                .color(lit)
                .nowrap()
                .absolute(0.0, 0.0),
        );
    el().absolute(0.0, 0.0)
        .w(band)
        .h_full()
        .clip_fade(band / 2.0, 0.0, band / 2.0, 0.0)
        .looping(pass(-1.0, width / band))
        .child(copy)
}

thread_local! {
    static SHIMMER_EPOCH: std::time::Instant = std::time::Instant::now();
}

fn detail_card(tool: &ToolPart, cell: Option<&Cell>, ctx: &RowCtx) -> El {
    let theme = ctx.theme;
    if let Some(cell) = cell {
        return cell.card(ctx);
    }
    let failed = matches!(tool.state, ToolState::OutputError);
    let mut card = card_frame(theme);
    let has_input = tool.input.is_some();
    if let Some(input) = tool.input.as_ref() {
        card = card.child(json_section("Input", input, theme.text, theme));
    }
    match (&tool.error_text, &tool.output) {
        (Some(error), _) => {
            if has_input {
                card = card.child(card_divider(theme));
            }
            card = card.child(section(
                "Error",
                lines_of_text(error),
                theme.danger,
                None,
                theme,
            ));
        }
        (None, Some(output)) => {
            if has_input {
                card = card.child(card_divider(theme));
            }
            card = card.child(json_section(
                if failed { "Error" } else { "Output" },
                output,
                if failed { theme.danger } else { theme.text },
                theme,
            ));
        }
        (None, None) => {}
    }
    card
}

pub(crate) fn card_divider(theme: &Theme) -> El {
    el().w_full().h(1.0).fill(theme.border)
}

pub(crate) fn card_frame(theme: &Theme) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .mt(4.0)
        .mb(4.0)
        .radius(luma_ui::radius::PANEL)
        .fill(luma_ui::glass::card_bg())
        .border(1.0, theme.border)
        .border_layout()
        .clip_rounded(luma_ui::radius::PANEL)
}

fn section_header(heading: &'static str, theme: &Theme) -> El {
    row()
        .w_full()
        .h(26.0)
        .items_center()
        .px(12.0)
        .fill(luma_ui::glass::ink(0.02))
        .border_b(1.0, theme.border)
        .child(
            text(heading)
                .font(luma_ui::fonts::sans(11.0, luma_ui::fonts::MEDIUM))
                .color(theme.text_muted),
        )
}

fn json_section(
    heading: &'static str,
    value: &serde_json::Value,
    tone: Color,
    theme: &Theme,
) -> El {
    if let serde_json::Value::Object(fields) = value {
        if !fields.is_empty() {
            const LINE_H: f32 = 18.0;
            let mono = luma_ui::fonts::mono(11.5, luma_ui::fonts::REGULAR)
                .family(theme.font_mono)
                .lh(LINE_H);
            let value_tone = tone.alpha(tone.a * 0.88);
            let mut body = col().w_full().min_w(0.0).gap(4.0);
            let mut shown = 0usize;
            for (k, v) in fields {
                if shown >= theme::CHIP_DETAIL_MAX_LINES {
                    body = body.child(text("…").font(mono).color(theme.text_faint));
                    break;
                }
                match v {
                    serde_json::Value::String(s) if s.trim().contains('\n') => {
                        body = body.child(text(k.clone()).font(mono).color(theme.text_faint));
                        for line in first_lines(
                            s.lines().map(|l| clip(l.trim_end(), DETAIL_LINE_MAX)).collect(),
                            theme::CHIP_DETAIL_MAX_LINES.saturating_sub(shown + 1).max(1),
                        ) {
                            body = body.child(
                                el().pl(10.0)
                                    .min_h(LINE_H)
                                    .child(text(line).font(mono).color(value_tone).nowrap()),
                            );
                            shown += 1;
                        }
                    }
                    _ => {
                        let rendered = match v {
                            serde_json::Value::String(s) => clip(s.trim(), DETAIL_LINE_MAX),
                            other => clip(&other.to_string(), DETAIL_LINE_MAX),
                        };
                        body = body.child(
                            row()
                                .w_full()
                                .min_w(0.0)
                                .items_start()
                                .gap(10.0)
                                .child(
                                    text(k.clone())
                                        .font(mono)
                                        .color(theme.text_faint)
                                        .nowrap(),
                                )
                                .child(
                                    text(rendered)
                                        .font(mono)
                                        .color(value_tone)
                                        .truncate()
                                        .min_w(0.0)
                                        .grow(1.0),
                                ),
                        );
                        shown += 1;
                    }
                }
            }
            return col()
                .w_full()
                .min_w(0.0)
                .child(section_header(heading, theme))
                .child(el().w_full().min_w(0.0).px(12.0).py(8.0).child(body));
        }
    }
    section(heading, lines_of_json(value), tone.alpha(tone.a * 0.88), None, theme)
}

/// `scroll` keys the block when its lines may run past the card rather than
/// being clipped to [`DETAIL_LINE_MAX`]: a cell's own output gets the one, a
/// JSON dump the other, because a card that laid out a megabyte of base64 on
/// one unwrapped line would shape every glyph of it.
pub(crate) fn section(
    heading: &'static str,
    lines: Vec<String>,
    tone: Color,
    scroll: Option<String>,
    theme: &Theme,
) -> El {
    const LINE_H: f32 = 18.0;
    let font = luma_ui::fonts::mono(11.5, luma_ui::fonts::REGULAR)
        .family(theme.font_mono)
        .lh(LINE_H);
    let mut body = col().w_full();
    for line in lines {
        body = body.child(
            el().min_h(LINE_H)
                .child(text(line).font(font).color(tone).nowrap()),
        );
    }
    let body = match scroll {
        Some(key) => el().key(key).w_full().min_w(0.0).scroll_x().child(body),
        None => body.w_full().min_w(0.0).clip_rounded(0.0),
    };
    col()
        .w_full()
        .min_w(0.0)
        .child(section_header(heading, theme))
        .child(el().w_full().min_w(0.0).px(12.0).py(8.0).child(body))
}

/// A chip is a summary, and a reader who needs the untruncated argument wants
/// the tool's own output, not a wider chip.
const DETAIL_LINE_MAX: usize = 72;

/// Braces, quotes and `\n` escapes are how a value is *transmitted*, and a
/// card that shows them makes a reader decode a wire format to read an
/// argument they already understand; so an object is unwrapped one level and
/// a string is shown as itself. Anything deeper stays JSON, the honest
/// rendering for a shape this card has no reading of.
fn lines_of_json(value: &serde_json::Value) -> Vec<String> {
    let mut lines = Vec::new();
    match value {
        serde_json::Value::String(text) => push_text(&mut lines, text),
        serde_json::Value::Object(fields) => {
            for (key, field) in fields {
                match field {
                    serde_json::Value::String(text) if !text.trim().contains('\n') => {
                        lines.push(format!("{key}  {}", text.trim()));
                    }
                    serde_json::Value::String(text) => {
                        lines.push(key.clone());
                        push_text(&mut lines, text);
                    }
                    other => lines.push(format!("{key}  {other}")),
                }
            }
        }
        other => push_text(&mut lines, &other.to_string()),
    }
    clipped(lines)
}

fn lines_of_text(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    push_text(&mut lines, text);
    clipped(lines)
}

fn push_text(lines: &mut Vec<String>, text: &str) {
    lines.extend(text.lines().map(|line| line.trim_end().to_string()));
}

/// Both bounds keep a JSON dump's layout cheap however much the tool printed.
fn clipped(lines: Vec<String>) -> Vec<String> {
    first_lines(lines, theme::CHIP_DETAIL_MAX_LINES)
        .into_iter()
        .map(|line| clip(&line, DETAIL_LINE_MAX))
        .collect()
}

/// The first `max` lines, and an ellipsis line when there were more.
pub(crate) fn first_lines(lines: Vec<String>, max: usize) -> Vec<String> {
    let over = lines.len() > max;
    let mut out: Vec<String> = lines.into_iter().take(max).collect();
    if over {
        out.push("…".to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn part(name: &str, state: ToolState, input: Option<serde_json::Value>) -> ToolPart {
        ToolPart {
            name: Some(name.to_string()),
            dynamic: false,
            call_id: "call-1".into(),
            state,
            input,
            output: None,
            error_text: None,
        }
    }

    #[test]
    fn the_verb_carries_the_tense() {
        let running = part("python", ToolState::InputAvailable, None);
        assert_eq!(label(&running, false), "Running analysis");
        let done = part("python", ToolState::OutputAvailable, None);
        assert_eq!(label(&done, false), "Ran analysis");
    }

    #[test]
    fn an_unknown_tool_narrates_by_the_default_verb() {
        let unknown = part("wobble", ToolState::OutputAvailable, None);
        assert_eq!(label(&unknown, false), "Ran tool");
    }

    #[test]
    fn the_detail_card_unwraps_one_level_of_object() {
        let lines = lines_of_json(&json!({ "code": "ramp.peak()" }));
        assert_eq!(lines, vec!["code  ramp.peak()".to_string()]);
    }

    #[test]
    fn the_detail_card_is_bounded_in_both_directions() {
        let long = "y".repeat(400);
        let lines = lines_of_text(&format!("{long}\n").repeat(50));
        assert_eq!(lines.len(), theme::CHIP_DETAIL_MAX_LINES + 1);
        assert!(
            lines
                .iter()
                .all(|line| line.chars().count() <= DETAIL_LINE_MAX)
        );
        assert_eq!(lines.last().unwrap(), "…");
    }

    #[test]
    fn a_python_chip_waiting_for_setup_says_so() {
        let mut tool = part(
            "python",
            ToolState::InputAvailable,
            Some(json!({
                "verb": "Finding",
                "verbPast": "Found",
                "purpose": "section boundaries",
                "code": "luma.features.sections",
            })),
        );
        let waiting = label(&tool, true);
        assert!(waiting.contains("Starting Python"), "{waiting}");
        assert!(waiting.contains("section boundaries"), "{waiting}");
        assert!(!waiting.contains("Finding"), "{waiting}");
        assert!(label_parts(&tool, true).running);
        tool.state = ToolState::OutputAvailable;
        assert_eq!(label(&tool, true), label(&tool, false));
    }

    #[test]
    fn a_python_chip_is_titled_by_its_verb_and_purpose() {
        let mut tool = part(
            "python",
            ToolState::InputAvailable,
            Some(json!({
                "verb": "Finding",
                "verbPast": "Found",
                "purpose": "section boundaries",
                "code": "luma.features.sections",
            })),
        );
        let parts = label_parts(&tool, false);
        assert_eq!(parts.verb, "Finding");
        assert!(parts.running);
        assert_eq!(label(&tool, false), "Finding section boundaries");
        tool.state = ToolState::OutputAvailable;
        assert_eq!(label(&tool, false), "Found section boundaries");
    }

    #[test]
    fn a_python_chip_without_a_verb_uses_the_default() {
        let mut tool = part(
            "python",
            ToolState::OutputAvailable,
            Some(json!({
                "purpose": "an onset analysis",
                "code": "kicks = luma.features.drum_onsets",
            })),
        );
        assert_eq!(label(&tool, false), "Ran an onset analysis");
        tool.state = ToolState::InputAvailable;
        assert_eq!(label(&tool, false), "Running an onset analysis");
    }

    /// The TypeScript side makes the same assertion.
    #[test]
    fn a_python_chip_never_falls_back_to_showing_code() {
        let tool = part(
            "python",
            ToolState::OutputAvailable,
            Some(json!({ "code": "print(luma.catalog())" })),
        );
        assert_eq!(label(&tool, false), "Ran analysis");
        assert!(!label(&tool, false).contains("print"));
    }

    #[test]
    fn a_failed_cell_is_still_titled_by_its_purpose() {
        let mut tool = part(
            "python",
            ToolState::OutputError,
            Some(json!({ "purpose": "a validation pass", "code": "boom()" })),
        );
        tool.state = ToolState::OutputAvailable;
        tool.output = Some(json!({ "status": "error", "durationMs": 1500 }));
        assert!(label_parts(&tool, false).failed);
        assert_eq!(label(&tool, false), "Ran a validation pass · Failed");
        tool.state = ToolState::OutputError;
        tool.output = Some(json!({ "status": "ok", "durationMs": 1500 }));
        assert_eq!(label(&tool, false), "Ran a validation pass · Failed");
    }

    #[test]
    fn a_skill_chip_is_titled_by_its_name() {
        let tool = part(
            "skill",
            ToolState::OutputAvailable,
            Some(json!({ "name": "beatgrid", "code": "ignored" })),
        );
        assert_eq!(label(&tool, false), "Read skill · beatgrid");
    }

    #[test]
    fn an_unknown_tool_gets_no_detail_from_its_arguments() {
        let tool = part(
            "wobble",
            ToolState::OutputAvailable,
            Some(json!({ "purpose": "nope", "name": "nope", "code": "nope" })),
        );
        assert_eq!(label(&tool, false), "Ran tool");
    }

    #[test]
    fn detail_is_one_clipped_line() {
        let tool = part(
            "python",
            ToolState::OutputAvailable,
            Some(json!({ "purpose": format!("a\n  {}", "x".repeat(200)) })),
        );
        let label = label(&tool, false);
        assert!(label.starts_with("Ran a x"), "{label}");
        assert!(label.ends_with('…'));
        assert!(!label.contains('\n'));
    }
}
