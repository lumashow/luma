//! What this module adds beside `luma_lib`'s [`Transcript`] is **render**
//! state, a parser per text part, because a mirrored transcript is the classic
//! two-sources-of-truth bug and the fold that maintains the real one already
//! lives a crate down.
//!
//! A row is memoized on its content hash, so a streamed token rebuilds the
//! tail block and every settled row keeps its layout.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use luma_core::Luma;
use luma_lib::agent::{
    AgentChatMessage, AgentChatPart, Page, Role, ToolPart, Transcript, TurnContext,
};
use luma_lib::database::local::feedback::Verdict;
use luma_md::render::{MD_LINE_HEIGHT, MD_TEXT_SIZE, render_block};
use luma_md::{Block, BlockTree, IncrementalParser, RenderOptions, Syntax};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role as NodeRole};
use rune::{Cursor, El, TextStyle, col, el, row, text};

use crate::PanelKey;
use crate::chip;
use crate::theme::{self, Theme};

/// Deliberately positional rather than string-keyed: a row's identity is where
/// it sits in the transcript, and the transcript only ever appends, so a pair
/// of indices is a stable name. Strings would buy nothing and allocate per row
/// per frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Prompt,
    /// It is a marker in the record, not something anyone said, so it must not
    /// read as a prompt.
    Session,
    Block {
        part: usize,
        block: usize,
        /// Part of the *kind* because it changes what the row paints, so it
        /// belongs to the row's identity.
        reasoning: bool,
    },
    /// One row per tool call so each disclosure folds on its own spring
    /// without clipping or colliding with sibling tool rows.
    Tool {
        part: usize,
    },
    /// `part` is the run's first part and `count` the span it covers.
    Work {
        part: usize,
        count: usize,
    },
    /// Why the turn failed, where it stopped.
    Failure {
        part: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowKey {
    /// Index into the transcript's messages.
    pub turn: usize,
    pub kind: RowKind,
    /// The streaming bit is what makes the live→settled flip visible: at that
    /// moment no text changes, but every row of the turn stops fading, gains a
    /// timestamp lane and switches from the display parse to the canonical
    /// one.
    pub version: u64,
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x1_0000_01b3;

fn fnv1a(seed: u64, bytes: &[u8]) -> u64 {
    let mut hash = seed;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// A shift rather than masking the low bit: masking would silently collide two
/// blocks whose hashes differ only there, and a version collision is a row that
/// never remeasures.
fn version(hash: u64, streaming: bool) -> u64 {
    (hash << 1) | u64::from(streaming)
}

/// `live` is the message a turn is currently writing into, if any.
#[must_use]
pub fn rows_for(
    transcript: &Transcript,
    entries: &[Entry],
    live: Option<usize>,
    compact: Compact,
) -> Vec<RowKey> {
    let mut rows = Vec::new();
    for (ix, message) in transcript.messages.iter().enumerate() {
        if let Some(turn) = entries.get(ix) {
            let moved = luma_lib::agent::page_moved(&transcript.messages, ix);
            push_message_rows(
                &mut rows,
                ix,
                message,
                moved.as_ref(),
                turn,
                live == Some(ix),
                compact,
            );
        }
    }
    rows
}

/// What a streamed event re-derives: only the message it touched, so the cost
/// of a token does not grow with the transcript. `moved` is the page a user
/// message says it was sent from ([`luma_lib::agent::page_moved`]).
pub fn push_message_rows(
    rows: &mut Vec<RowKey>,
    ix: usize,
    message: &AgentChatMessage,
    moved: Option<&Page>,
    turn: &Entry,
    streaming: bool,
    compact: Compact,
) {
    match message.role {
        Role::User => {
            let (said, attached) = prompt_text(message, None);
            let files = message.attachments().fold(FNV_OFFSET, |hash, attachment| {
                fnv1a(hash, attachment.name().as_bytes())
            });
            let files = fnv1a(files, format!("{moved:?}").as_bytes());
            rows.push(RowKey {
                turn: ix,
                kind: RowKind::Prompt,
                version: version(
                    fnv1a(fnv1a(files, said.as_bytes()), attached.as_bytes()),
                    streaming,
                ),
            });
        }
        Role::Assistant => push_assistant_rows(rows, ix, message, turn, streaming, compact),
        Role::Session => rows.push(RowKey {
            turn: ix,
            kind: RowKind::Session,
            version: version(
                fnv1a(FNV_OFFSET, session_text(message).as_bytes()),
                streaming,
            ),
        }),
    }
}

#[derive(Clone, Copy)]
pub struct Compact<'a> {
    pub on: bool,
    /// The runs whose header the reader has opened, by [`work_key`].
    pub open: &'a HashSet<String>,
}

#[must_use]
pub fn work_key(message_id: &str, part: usize) -> String {
    format!("{message_id}:{part}")
}

/// What a compact row never folds into a work run: the reply's words, and
/// the reason a turn failed.
fn written(message: &AgentChatMessage, turn: &Entry, part: usize) -> bool {
    match message.parts.get(part) {
        Some(AgentChatPart::Text { .. }) => !paints_nothing(message, turn, part),
        Some(AgentChatPart::Failed { .. }) => true,
        _ => false,
    }
}

fn work_end(message: &AgentChatMessage, turn: &Entry, part: usize) -> usize {
    (part..message.parts.len())
        .find(|&next| written(message, turn, next))
        .unwrap_or(message.parts.len())
}

fn work_runs(message: &AgentChatMessage, turn: &Entry) -> usize {
    let mut runs = 0;
    let mut part = 0;
    while part < message.parts.len() {
        if paints_nothing(message, turn, part) || written(message, turn, part) {
            part += 1;
        } else {
            runs += 1;
            part = work_end(message, turn, part);
        }
    }
    runs
}

fn push_assistant_rows(
    rows: &mut Vec<RowKey>,
    ix: usize,
    message: &AgentChatMessage,
    turn: &Entry,
    streaming: bool,
    compact: Compact,
) {
    if !compact.on {
        return push_part_rows(rows, ix, message, turn, streaming, 0..message.parts.len());
    }
    let mut part = 0;
    while part < message.parts.len() {
        if paints_nothing(message, turn, part) {
            part += 1;
        } else if written(message, turn, part) {
            push_part_rows(rows, ix, message, turn, streaming, part..part + 1);
            part += 1;
        } else {
            let end = work_end(message, turn, part);
            let open = compact.open.contains(&work_key(&message.id, part));
            let mut hash = fnv1a(FNV_OFFSET, &[u8::from(open)]);
            hash = fnv1a(hash, &(end - part).to_le_bytes());
            hash = fnv1a(hash, &message.worked_ms().unwrap_or(0).to_le_bytes());
            if open {
                for p in part..end {
                    if let Some(tool) = tool_at(message, p) {
                        hash = hash_tool(hash, Some(tool));
                    } else if let Some(state) = turn.parts.get(p).and_then(Option::as_ref) {
                        for b in 0..state.tree.blocks.len() {
                            hash = fnv1a(hash, &state.block_hash(b).to_le_bytes());
                        }
                    }
                }
            }
            rows.push(RowKey {
                turn: ix,
                kind: RowKind::Work {
                    part,
                    count: end - part,
                },
                version: version(hash, streaming),
            });
            part = end;
        }
    }
}

fn push_part_rows(
    rows: &mut Vec<RowKey>,
    ix: usize,
    message: &AgentChatMessage,
    turn: &Entry,
    streaming: bool,
    range: Range<usize>,
) {
    for (part, item) in message.parts.iter().enumerate() {
        if !range.contains(&part) {
            continue;
        }
        if let AgentChatPart::Tool(tool) = item {
            let hash = hash_tool(FNV_OFFSET, Some(tool));
            rows.push(RowKey {
                turn: ix,
                kind: RowKind::Tool { part },
                version: version(hash, streaming),
            });
            continue;
        }
        if let AgentChatPart::Failed { reason } = item {
            rows.push(RowKey {
                turn: ix,
                kind: RowKind::Failure { part },
                version: version(fnv1a(FNV_OFFSET, reason.as_bytes()), streaming),
            });
            continue;
        }
        let reasoning = matches!(item, AgentChatPart::Reasoning { .. });
        if markdown_of(item).is_none() {
            continue;
        }
        let Some(state) = turn.parts.get(part).and_then(Option::as_ref) else {
            continue;
        };
        for block in 0..state.tree.blocks.len() {
            rows.push(RowKey {
                turn: ix,
                kind: RowKind::Block {
                    part,
                    block,
                    reasoning,
                },
                version: version(state.block_hash(block), streaming),
            });
        }
    }
}

fn paints_nothing(message: &AgentChatMessage, turn: &Entry, part: usize) -> bool {
    match message.parts.get(part) {
        Some(AgentChatPart::Tool(_) | AgentChatPart::Failed { .. }) | None => false,
        Some(item) if markdown_of(item).is_some() => turn
            .parts
            .get(part)
            .and_then(Option::as_ref)
            .is_none_or(|state| state.tree.blocks.is_empty()),
        Some(_) => true,
    }
}

fn tool_at(message: &AgentChatMessage, part: usize) -> Option<&ToolPart> {
    match message.parts.get(part) {
        Some(AgentChatPart::Tool(tool)) => Some(tool),
        _ => None,
    }
}

/// Enough to catch a state change and a growing output, and nothing that would
/// rehash a whole payload every frame.
fn hash_tool(seed: u64, tool: Option<&ToolPart>) -> u64 {
    let Some(tool) = tool else {
        return seed;
    };
    let mut hash = fnv1a(seed, tool.call_id.as_bytes());
    hash = fnv1a(hash, tool.state.as_str().as_bytes());
    for len in [
        tool.input
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default()
            .len(),
        tool.output
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default()
            .len(),
        tool.error_text.as_ref().map_or(0, String::len),
    ] {
        hash = fnv1a(hash, &(len as u64).to_le_bytes());
    }
    hash
}

/// A block's spacing is decided by the pair it sits between, never by what the
/// block itself is — which is why this is a free function over two rows rather
/// than a property of one.
#[must_use]
pub fn top_gap_for(previous: Option<&RowKey>, row: &RowKey) -> f32 {
    let Some(previous) = previous else {
        return 0.0;
    };
    if previous.turn != row.turn {
        return theme::GAP_TURN;
    }
    let same_part_markdown = match (previous.kind, row.kind) {
        (RowKind::Block { part: a, .. }, RowKind::Block { part: b, .. }) => a == b,
        _ => false,
    };
    if matches!(
        (previous.kind, row.kind),
        (RowKind::Tool { .. }, RowKind::Tool { .. })
    ) {
        0.0
    } else if same_part_markdown {
        // Exactly the markdown renderer's own inter-block gap: these two rows
        // were one element a moment ago and will be again on the next reparse,
        // so the split cannot be allowed to move anything.
        theme::GAP_TOOL
    } else if matches!(previous.kind, RowKind::Tool { .. } | RowKind::Work { .. })
        || matches!(row.kind, RowKind::Tool { .. } | RowKind::Work { .. })
    {
        theme::GAP_TOOL
    } else {
        theme::GAP_BLOCK
    }
}

struct PartState {
    parser: IncrementalParser,
    /// Held rather than derived per frame because the row list and the row's
    /// own render must agree on the block count, and asking the parser twice
    /// would parse twice.
    tree: Arc<BlockTree>,
    /// Which of the two `tree` is, so a liveness flip rebuilds it.
    live: bool,
}

impl PartState {
    /// The range is clamped because the display parse indexes the *mended*
    /// source, which is the real source plus any closers `mend` appended, so
    /// the final block's end can sit past the text the parser was given.
    /// Sliced as bytes: a clamped end need not land on a character boundary.
    fn block_hash(&self, block: usize) -> u64 {
        let Some(top) = self.tree.blocks.get(block) else {
            return FNV_OFFSET;
        };
        let source = self.parser.source().as_bytes();
        let start = top.range.start.min(source.len());
        let end = top.range.end.clamp(start, source.len());
        fnv1a(FNV_OFFSET, &source[start..end])
    }
}

pub struct Entry {
    parts: Vec<Option<PartState>>,
    /// `None` for restored history: the durable transcript does not carry
    /// times yet, and a stamped guess would be a timestamp that lies.
    pub(crate) time: Option<chrono::DateTime<chrono::Local>>,
}

impl Entry {
    pub fn streaming() -> Self {
        Self {
            parts: Vec::new(),
            time: Some(chrono::Local::now()),
        }
    }

    pub fn restored() -> Self {
        Self {
            parts: Vec::new(),
            time: None,
        }
    }

    pub fn sync(&mut self, message: &AgentChatMessage, live: bool) {
        if self.parts.len() < message.parts.len() {
            self.parts.resize_with(message.parts.len(), || None);
        }
        for (ix, part) in message.parts.iter().enumerate() {
            let Some(text) = markdown_of(part) else {
                continue;
            };
            let slot = &mut self.parts[ix];
            let Some(state) = slot else {
                let mut parser = IncrementalParser::new();
                parser.set_text(text);
                let tree = Arc::new(if live {
                    parser.display_tree()
                } else {
                    parser.tree().clone()
                });
                *slot = Some(PartState { parser, tree, live });
                continue;
            };
            // A whole-string compare: text only ever appends here, but a
            // length check would call an in-place rewrite unchanged.
            let changed = state.parser.source() != text;
            let flipped = state.live != live;
            if changed {
                state.parser.set_text(text);
            }
            if changed || flipped {
                state.tree = Arc::new(if live {
                    state.parser.display_tree()
                } else {
                    state.parser.tree().clone()
                });
                state.live = live;
            }
        }
    }
}

fn run_label(message: &AgentChatMessage, run: Range<usize>) -> String {
    match run.filter(|&part| tool_at(message, part).is_some()).count() {
        0 => "Thought".to_string(),
        1 => "1 tool call".to_string(),
        calls => format!("{calls} tool calls"),
    }
}

#[must_use]
pub fn worked_label(worked_ms: Option<u64>) -> String {
    let Some(ms) = worked_ms else {
        return "Worked".to_string();
    };
    let seconds = (ms + 500) / 1000;
    match (seconds / 60, seconds % 60) {
        (0, 0) => "Worked for 1s".to_string(),
        (0, seconds) => format!("Worked for {seconds}s"),
        (minutes, seconds) => format!("Worked for {minutes}m {seconds}s"),
    }
}

fn markdown_of(part: &AgentChatPart) -> Option<&str> {
    match part {
        AgentChatPart::Text { text } | AgentChatPart::Reasoning { text, .. } => Some(text),
        _ => None,
    }
}

fn session_text(message: &AgentChatMessage) -> String {
    message
        .parts
        .iter()
        .filter_map(markdown_of)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Both come from one read of the message, since every streamed event asks for
/// every user turn. `place` names the page it was sent from, when it moved.
fn prompt_text(message: &AgentChatMessage, place: Option<String>) -> (String, String) {
    let context = luma_lib::agent::turn_context_of(message);
    (
        luma_lib::agent::said(&message.text(), context.as_ref()),
        attached(place, context.as_ref()),
    )
}

/// The note under a message: where it was sent from, when that moved, then
/// what was on screen.
pub(crate) fn attached(place: Option<String>, context: Option<&TurnContext>) -> String {
    place
        .into_iter()
        .chain(
            context
                .into_iter()
                .flat_map(luma_lib::agent::turn_context_labels),
        )
        .collect::<Vec<_>>()
        .join("  ·  ")
}

/// Derived from the parsed tree rather than from the source so the node says
/// what is on screen, not what the markdown said.
fn block_plain_text(block: &Block) -> String {
    let mut out = String::new();
    push_block_plain(&mut out, block);
    out
}

fn push_block_plain(out: &mut String, block: &Block) {
    match block {
        Block::Paragraph { runs } | Block::Heading { runs, .. } => {
            if !out.is_empty() {
                out.push('\n');
            }
            for run in runs {
                out.push_str(&run.text);
            }
        }
        Block::CodeBlock { code, .. } => {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(code);
        }
        Block::BlockQuote { children } => {
            for child in children {
                push_block_plain(out, child);
            }
        }
        Block::List { items, .. } => {
            for item in items {
                for child in item {
                    push_block_plain(out, child);
                }
            }
        }
        Block::Table { header, rows, .. } => {
            for cells in std::iter::once(header).chain(rows.iter()) {
                if !out.is_empty() {
                    out.push('\n');
                }
                for (ix, cell) in cells.iter().enumerate() {
                    if ix > 0 {
                        out.push('\t');
                    }
                    for run in cell {
                        out.push_str(&run.text);
                    }
                }
            }
        }
        Block::Rule => {}
    }
}

pub struct RowCtx<'a> {
    pub s: &'a Luma,
    pub key: &'a PanelKey,
    /// Unique in the window.
    pub row_id: &'a str,
    pub live: bool,
    pub top_gap: f32,
    pub last_of_turn: bool,
    pub trailer: Option<crate::working::Trailer>,
    /// Tool calls the reader has opened, by call id.
    pub expanded: &'a HashSet<String>,
    pub open_work: &'a HashSet<String>,
    pub open_prompts: &'a HashSet<String>,
    pub cells: &'a RefCell<crate::python_cell::Cells>,
    pub agent: &'a crate::Agent,
    /// The running turn's `python` calls waiting for the host's Python setup.
    pub awaiting_setup: &'a HashSet<String>,
    pub verdict: Option<TurnVerdict>,
    /// The page a user message was sent from, when it moved.
    pub moved: Option<Page>,
    pub theme: &'a Theme,
}

#[derive(Clone)]
pub struct TurnVerdict {
    /// The user message that started the turn, which is what a verdict names.
    pub asked: String,
    pub verdict: Option<Verdict>,
}

impl RowCtx<'_> {
    /// Only a live row's calls can be waiting: a settled turn's calls are not
    /// waiting for anything.
    #[must_use]
    pub fn awaits_setup(&self, tool: &ToolPart) -> bool {
        self.live && self.awaiting_setup.contains(&tool.call_id)
    }

    #[must_use]
    pub fn is_expanded(&self, call_id: &str) -> bool {
        self.expanded.contains(call_id)
    }
}

pub(crate) fn style(size: f32, line_height: f32, weight: f32) -> TextStyle {
    luma_ui::fonts::sans(size, weight).lh(line_height)
}

pub fn row_el(key: &RowKey, turn: &Entry, message: &AgentChatMessage, ctx: &RowCtx) -> El {
    let theme = ctx.theme;
    let (body, plain) = match key.kind {
        RowKind::Prompt => {
            let place = ctx.moved.as_ref().map(|page| crate::place(ctx.s, page));
            let (said, attached) = prompt_text(message, place);
            let fold = PromptFold::of(&said, ctx.open_prompts.contains(&message.id)).map(|fold| {
                let (panel, id) = (ctx.key.clone(), message.id.clone());
                fold.toggle(move |s: &mut Luma| crate::panel::toggle_prompt(s, &panel, &id))
            });
            let files: Vec<_> = message.attachments().cloned().collect();
            let files = crate::attachments::sent(
                ctx.s,
                crate::attachments::SentCtx {
                    key: ctx.key,
                    cells: ctx.cells,
                    agent: ctx.agent,
                },
                &files,
                theme,
            );
            (
                prompt_body(&said, ctx.row_id, attached, files, fold, theme),
                said,
            )
        }
        RowKind::Session => {
            let line = session_text(message);
            (
                text(line.clone())
                    .font(style(MD_TEXT_SIZE, MD_LINE_HEIGHT, 400.0))
                    .color(theme.text_faint)
                    .wrap()
                    .w_full(),
                line,
            )
        }
        RowKind::Tool { part } => match tool_at(message, part) {
            Some(tool) => (
                chip::tool_row(tool, ctx),
                chip::label(tool, ctx.awaits_setup(tool)),
            ),
            None => (el(), String::new()),
        },
        RowKind::Failure { part } => match message.parts.get(part) {
            Some(AgentChatPart::Failed { reason }) => (
                text(reason.clone())
                    .font(style(MD_TEXT_SIZE, MD_LINE_HEIGHT, 400.0))
                    .color(theme.danger)
                    .wrap()
                    .w_full()
                    .selectable(true)
                    .selection_color(luma_md::render::selection_wash(theme)),
                reason.clone(),
            ),
            _ => (el(), String::new()),
        },
        RowKind::Work { part, count } => {
            let running = ctx.live && part + count == message.parts.len();
            let label = if running {
                "Working".to_string()
            } else if work_runs(message, turn) == 1 {
                worked_label(message.worked_ms())
            } else {
                run_label(message, part..part + count)
            };
            let run = work_key(&message.id, part);
            let open = ctx.open_work.contains(&run);
            let header = chip::work_header(&label, open, run, running, ctx);
            let fold_fade = chip::fold_fade();
            let mut block = col().w_full().child_exit(fold_fade).child(header);
            if open {
                let mut inner = Vec::new();
                push_part_rows(
                    &mut inner,
                    key.turn,
                    message,
                    turn,
                    ctx.live,
                    part..part + count,
                );
                let mut list = col().w_full().growth(rune::GrowthSpec::default());
                let mut prev: Option<&RowKey> = None;
                for item in &inner {
                    let gap = match (prev.map(|p| p.kind), item.kind) {
                        (None, _) => theme::GAP_TOOL,
                        (Some(RowKind::Tool { .. }), RowKind::Tool { .. }) => 0.0,
                        _ => theme::GAP_TOOL,
                    };
                    let (child_el, child_key) = match item.kind {
                        RowKind::Tool { part } => match tool_at(message, part) {
                            Some(tool) => {
                                (chip::tool_row(tool, ctx), format!("{}/t{part}", ctx.row_id))
                            }
                            None => continue,
                        },
                        RowKind::Block {
                            part,
                            block: b,
                            reasoning,
                        } => match markdown(turn, message, part, b, reasoning, ctx) {
                            Some((el, _)) => (el, format!("{}/b{part}.{b}", ctx.row_id)),
                            None => continue,
                        },
                        _ => continue,
                    };
                    let mut wrapped = col().key(child_key).w_full().pt(gap).child(child_el);
                    if matches!(item.kind, RowKind::Tool { .. }) {
                        wrapped = wrapped
                            .fold_glide(luma_ui::motion::QUICK)
                            .fold_feather(12.0);
                    }
                    list = list.child(wrapped);
                    prev = Some(item);
                }
                block = block.child(
                    list.key(format!("{}/body", ctx.row_id))
                        .transition(fold_fade),
                );
            }
            (block, label)
        }
        RowKind::Block {
            part,
            block,
            reasoning,
        } => markdown(turn, message, part, block, reasoning, ctx)
            .unwrap_or_else(|| (el(), String::new())),
    };
    // The header already says the turn is working: a trailer under it would
    // say it twice.
    let trailer = ctx
        .trailer
        .as_ref()
        .filter(|_| !matches!(key.kind, RowKind::Work { .. }))
        .map(|state| crate::working::trailer(state, ctx.row_id, theme));
    let assistant = matches!(message.role, Role::Assistant);
    // The lane is reserved whether or not it holds anything, so the thumbs and
    // the stamp arriving at the end of a turn move nothing. A failed turn has
    // no reply to rate or copy.
    let failed = matches!(key.kind, RowKind::Failure { .. });
    let lane = (ctx.last_of_turn && assistant && !failed).then(|| {
        let stamp = (!ctx.live)
            .then_some(turn.time)
            .flatten()
            .map(|time| time.format("%b %-d, %-I:%M %p").to_string());
        let mut lane = row()
            .h(theme::TIMESTAMP_LANE)
            .items_center()
            .gap(theme::SPACE_SM);
        if let Some(verdict) = &ctx.verdict {
            lane = lane.child(thumbs(verdict, ctx));
        }
        if !ctx.live {
            lane = lane.child(copy_reply(message, ctx.row_id));
        }
        if let Some(stamp) = stamp {
            lane = lane.child(
                text(stamp)
                    .font(style(12.0, 16.0, 400.0))
                    .color(theme.text_muted.alpha(theme.text_muted.a * 0.55))
                    .group_opacity(0.0, 1.0),
            );
        }
        lane
    });
    let mut column = col().w_full().max_w(theme::MAX_CONTENT_WIDTH).child(body);
    if let Some(trailer) = trailer {
        column = column.child(trailer);
    }
    if let Some(lane) = lane {
        column = column.child(lane);
    }
    // The reading column: the list hands every row the pane's full width, so
    // the cap and the centering live on the row itself.
    let row = col()
        .w_full()
        .pt(ctx.top_gap)
        .items_center()
        .hover_group()
        .child(column)
        .agent_node(NodeRole::Text, plain);
    if matches!(
        key.kind,
        RowKind::Tool { .. }
            | RowKind::Work { .. }
            | RowKind::Block {
                reasoning: true,
                ..
            }
    ) {
        return row.fold_glide(luma_ui::motion::QUICK).fold_feather(12.0);
    }
    row
}

fn copy_reply(message: &AgentChatMessage, row_id: &str) -> El {
    let reply = message.text();
    el().key(format!("{row_id}/copy"))
        .size(theme::TIMESTAMP_LANE, theme::TIMESTAMP_LANE)
        .center()
        .radius(luma_ui::radius::CONTROL)
        .cursor(Cursor::Pointer)
        .hover_fill(theme::wash(0.06))
        .group_opacity(0.0, 1.0)
        .child(IconName::Copy.el(13.0).color(luma_ui::glass::ink(0.6)))
        .on_press_tx(move |_: &mut Luma, tx| tx.copy(reply.clone()))
        .agent_node(NodeRole::Button, "Copy response")
}

/// Pressing the lit one takes the verdict back.
fn thumbs(turn: &TurnVerdict, ctx: &RowCtx) -> El {
    const GLYPH: f32 = 13.0;
    let mut plates = row().items_center().gap(2.0);
    for (verdict, icon, label, name) in [
        (Verdict::Good, IconName::ThumbsUp, "Good response", "good"),
        (Verdict::Bad, IconName::ThumbsDown, "Bad response", "bad"),
    ] {
        let active = turn.verdict == Some(verdict);
        let (panel, asked) = (ctx.key.clone(), turn.asked.clone());
        let plate = el()
            .size(theme::TIMESTAMP_LANE, theme::TIMESTAMP_LANE)
            .center()
            .radius(luma_ui::radius::CONTROL)
            .cursor(Cursor::Pointer)
            .child(luma_ui::toggle_ink(icon.el(GLYPH), active));
        plates = plates.child(
            luma_ui::toggle_paint(plate, active)
                .key(format!("{}/{name}", ctx.row_id))
                .on_press(move |s: &mut Luma| crate::panel::judge(s, &panel, &asked, verdict))
                .agent_node(NodeRole::Button, label)
                .agent_focused(active),
        );
    }
    plates
}

/// A prompt not accepted yet has nothing to do.
pub struct PromptFold {
    open: bool,
    toggle: Option<std::rc::Rc<dyn Fn(&mut Luma)>>,
}

impl PromptFold {
    pub fn of(text: &str, open: bool) -> Option<Self> {
        is_long_prompt(text).then_some(Self { open, toggle: None })
    }

    fn toggle(mut self, toggle: impl Fn(&mut Luma) + 'static) -> Self {
        self.toggle = Some(std::rc::Rc::new(toggle));
        self
    }
}

/// A pasted log should not push the reply it asked for off the screen.
fn is_long_prompt(text: &str) -> bool {
    text.lines().count() > theme::PROMPT_CLIP_LINES
        || text.chars().count() > theme::PROMPT_CLIP_CHARS
}

/// Translucent rather than opaque so the panel reads through it: an opaque
/// plate on these near-black surfaces reads as a slab.
fn user_bubble(said: &str, row_id: &str, fold: Option<PromptFold>, theme: &Theme) -> El {
    let clipped = fold.as_ref().is_some_and(|fold| !fold.open);
    let mut words = text(said.to_string())
        .font(style(MD_TEXT_SIZE, MD_LINE_HEIGHT, 400.0))
        .color(theme.text)
        .wrap()
        .selectable(true)
        .selection_color(luma_md::render::selection_wash(theme));
    if clipped {
        words = words.max_lines(theme::PROMPT_CLIP_LINES);
    }
    let mut bubble = col()
        .max_w(theme::MAX_CONTENT_WIDTH * theme::BUBBLE_WIDTH_SHARE)
        .shrink()
        .px(theme::SPACE_LG)
        .py(10.0)
        .radius(luma_ui::radius::BUBBLE)
        .fill(theme::wash(0.08))
        .child(words);
    if let Some(fold) = fold {
        let label = if fold.open { "Show less" } else { "Show more" };
        let mut more = text(label)
            .font(style(12.0, 18.0, 400.0))
            .color(theme.text_muted)
            .hover(theme.text)
            .cursor(Cursor::Pointer)
            .pt(theme::SPACE_XS)
            .key(format!("{row_id}/fold"))
            .agent_node(NodeRole::Button, label);
        if let Some(toggle) = fold.toggle {
            more = more.on_press(move |s: &mut Luma| toggle(s));
        }
        bubble = bubble.child(more);
    }
    row().w_full().justify_end().child(bubble)
}

/// One function for the accepted row and for the copy shown while the backend
/// has not accepted it yet, so accepting a prompt moves nothing.
///
/// `files` are the pictures and files the message carried, shown above its
/// words; a message of files alone has no bubble.
pub fn prompt_body(
    said: &str,
    row_id: &str,
    attached: String,
    files: Option<El>,
    fold: Option<PromptFold>,
    theme: &Theme,
) -> El {
    let mut body = col().w_full();
    let words = !said.is_empty() || files.is_none();
    if let Some(files) = files {
        body = body.child(files);
    }
    if words {
        body = body.child(user_bubble(said, row_id, fold, theme));
    }
    if attached.is_empty() {
        return body;
    }
    body.child(attached_note(attached, theme))
}

#[must_use]
pub fn prompt_gap(first: bool) -> f32 {
    if first { 0.0 } else { theme::GAP_TURN }
}

/// It is not part of what the user said, so it is small and never selectable.
fn attached_note(attached: String, theme: &Theme) -> El {
    row()
        .w_full()
        .justify_end()
        .pt(theme::SPACE_XS)
        .pr(theme::SPACE_SM)
        .child(
            text(attached)
                .font(style(11.0, 16.0, 400.0))
                .color(theme.text_muted.alpha(theme.text_muted.a * 0.55))
                .wrap()
                .max_w(theme::MAX_CONTENT_WIDTH * theme::BUBBLE_WIDTH_SHARE)
                .shrink(),
        )
        .agent_node(NodeRole::Text, "Attached editor context")
}

fn markdown(
    turn: &Entry,
    message: &AgentChatMessage,
    part: usize,
    block: usize,
    reasoning: bool,
    ctx: &RowCtx,
) -> Option<(El, String)> {
    let state = turn.parts.get(part)?.as_ref()?;
    let top = state.tree.blocks.get(block)?;
    let row_key = format!("{}/{}:{part}", ctx.key.scope(), message.id);
    let opts = if ctx.live {
        RenderOptions::streaming(row_key)
    } else {
        RenderOptions::settled(row_key)
    };
    let mut theme = ctx.theme.clone();
    if reasoning {
        theme.text = theme.text_faint;
    }
    let syntax = Syntax::new(&theme);
    let highlight = match &top.block {
        Block::CodeBlock { language, code } => {
            luma_md::Highlighter::highlight(&syntax, language.as_deref(), code)
        }
        _ => None,
    };
    let element = col().w_full().child(render_block(
        &top.block,
        block,
        block,
        &opts,
        &theme,
        highlight.as_deref(),
    ));
    Some((element, block_plain_text(&top.block)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(turn: usize, block: usize, version: u64) -> RowKey {
        RowKey {
            turn,
            kind: RowKind::Block {
                part: 0,
                block,
                reasoning: false,
            },
            version,
        }
    }

    #[test]
    fn invisible_parts_do_not_split_a_tool_run() {
        let tool = |id: &str| {
            AgentChatPart::Tool(ToolPart {
                name: Some("probe".into()),
                dynamic: false,
                call_id: id.into(),
                state: luma_lib::agent::ToolState::InputAvailable,
                input: None,
                output: None,
                error_text: None,
            })
        };
        let message = AgentChatMessage {
            id: "a".into(),
            role: Role::Assistant,
            parts: vec![
                tool("1"),
                AgentChatPart::StepStart,
                AgentChatPart::Text {
                    text: String::new(),
                },
                tool("2"),
                AgentChatPart::Text {
                    text: "done".into(),
                },
            ],
        };
        let mut entry = Entry::restored();
        entry.sync(&message, false);
        let transcript = Transcript {
            messages: vec![message],
        };
        let open = HashSet::new();
        let rows = rows_for(
            &transcript,
            &[entry],
            None,
            Compact {
                on: false,
                open: &open,
            },
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, RowKind::Tool { part: 0 });
        assert_eq!(rows[1].kind, RowKind::Tool { part: 3 });
        assert_eq!(top_gap_for(Some(&rows[0]), &rows[1]), 0.0);
    }

    /// A failed turn shows its reason in both layouts, on a row of its own:
    /// alone when nothing was written, and after the work it cut off.
    #[test]
    fn a_failure_gets_its_own_row_and_is_never_folded_into_work() {
        let failed = || AgentChatPart::Failed {
            reason: "OpenRouter needs an API key.".into(),
        };
        let none = HashSet::new();
        for (parts, at) in [
            (vec![failed()], 0),
            (vec![AgentChatPart::StepStart, probe("1"), failed()], 2),
        ] {
            let message = AgentChatMessage {
                id: "a".into(),
                role: Role::Assistant,
                parts,
            };
            let mut entry = Entry::restored();
            entry.sync(&message, false);
            let transcript = Transcript {
                messages: vec![message],
            };
            for on in [false, true] {
                let rows = rows_for(
                    &transcript,
                    std::slice::from_ref(&entry),
                    None,
                    Compact { on, open: &none },
                );
                assert_eq!(
                    rows.last().map(|row| row.kind),
                    Some(RowKind::Failure { part: at }),
                    "compact {on}: {rows:?}"
                );
                assert_eq!(rows.len(), at.min(1) + 1, "compact {on}: {rows:?}");
            }
        }
    }

    fn probe(id: &str) -> AgentChatPart {
        AgentChatPart::Tool(ToolPart {
            name: Some("probe".into()),
            dynamic: false,
            call_id: id.into(),
            state: luma_lib::agent::ToolState::InputAvailable,
            input: None,
            output: None,
            error_text: None,
        })
    }

    fn thinking() -> AgentChatPart {
        AgentChatPart::Reasoning {
            text: "thinking".into(),
            started_at: None,
            last_delta_at: None,
        }
    }

    #[test]
    fn a_compact_turn_folds_each_run_of_work_and_never_its_writing() {
        let text = |text: &str| AgentChatPart::Text { text: text.into() };
        let message = AgentChatMessage {
            id: "a".into(),
            role: Role::Assistant,
            parts: vec![
                thinking(),
                probe("1"),
                text("narration"),
                probe("2"),
                probe("3"),
                text("the answer"),
            ],
        };
        let mut entry = Entry::restored();
        entry.sync(&message, false);
        let entries = [entry];
        let transcript = Transcript {
            messages: vec![message],
        };
        let none = HashSet::new();
        let first = HashSet::from([work_key("a", 0)]);
        let rows = |open: &HashSet<String>, on| {
            rows_for(&transcript, &entries, None, Compact { on, open })
        };
        let written = |rows: &[RowKey]| -> Vec<usize> {
            rows.iter()
                .filter_map(|row| match row.kind {
                    RowKind::Block {
                        part,
                        reasoning: false,
                        ..
                    } => Some(part),
                    _ => None,
                })
                .collect()
        };
        let headers = |rows: &[RowKey]| -> Vec<usize> {
            rows.iter()
                .filter_map(|row| match row.kind {
                    RowKind::Work { part, .. } => Some(part),
                    _ => None,
                })
                .collect()
        };
        let tools = |rows: &[RowKey]| -> Vec<usize> {
            rows.iter()
                .filter_map(|row| match row.kind {
                    RowKind::Tool { part } => Some(part),
                    _ => None,
                })
                .collect()
        };

        let folded = rows(&none, true);
        let order: Vec<_> = folded
            .iter()
            .map(|row| matches!(row.kind, RowKind::Work { .. }))
            .collect();
        assert_eq!(order, [true, false, true, false]);
        assert_eq!(headers(&folded), [0, 3]);
        assert_eq!(written(&folded), [2, 5]);
        assert!(tools(&folded).is_empty());

        let shown = rows(&first, true);
        assert_eq!(headers(&shown), [0, 3]);
        assert_eq!(written(&shown), [2, 5]);
        assert!(tools(&shown).is_empty(), "work unfolds inside its own row");
        assert_ne!(
            shown[0].version, folded[0].version,
            "opening remeasures the header"
        );

        let plain = rows(&none, false);
        assert!(headers(&plain).is_empty());
        assert_eq!(tools(&plain), [1, 3, 4]);
        assert_eq!(written(&plain), [2, 5]);
    }

    #[test]
    fn a_run_is_named_by_what_it_did() {
        let message = AgentChatMessage {
            id: "a".into(),
            role: Role::Assistant,
            parts: vec![thinking(), probe("1"), probe("2")],
        };
        assert_eq!(run_label(&message, 0..1), "Thought");
        assert_eq!(run_label(&message, 0..2), "1 tool call");
        assert_eq!(run_label(&message, 0..3), "2 tool calls");
    }

    #[test]
    fn a_reply_alone_gets_no_header() {
        let message = AgentChatMessage {
            id: "a".into(),
            role: Role::Assistant,
            parts: vec![AgentChatPart::Text {
                text: "hello".into(),
            }],
        };
        let mut entry = Entry::restored();
        entry.sync(&message, false);
        let transcript = Transcript {
            messages: vec![message],
        };
        let none = HashSet::new();
        let rows = rows_for(
            &transcript,
            &[entry],
            None,
            Compact {
                on: true,
                open: &none,
            },
        );
        assert!(
            rows.iter()
                .all(|row| !matches!(row.kind, RowKind::Work { .. }))
        );
    }

    #[test]
    fn the_header_reads_the_stamped_duration() {
        assert_eq!(worked_label(None), "Worked");
        assert_eq!(worked_label(Some(12_000)), "Worked for 12s");
        assert_eq!(worked_label(Some(72_000)), "Worked for 1m 12s");
        assert_eq!(worked_label(Some(120_000)), "Worked for 2m 0s");
    }

    #[test]
    fn the_streaming_bit_costs_no_content_bits() {
        for hash in [0u64, 1, 2, 0xdead_beef] {
            assert_ne!(version(hash, true), version(hash, false));
            assert_ne!(version(hash, false), version(hash + 1, false));
        }
    }

    #[test]
    fn the_gap_is_a_property_of_the_pair() {
        let first = key(0, 0, 1);
        let second = key(0, 1, 2);
        assert_eq!(top_gap_for(None, &first), 0.0);
        assert_eq!(top_gap_for(Some(&first), &second), theme::GAP_TOOL);
        assert_eq!(theme::GAP_TOOL, luma_md::render::MD_BLOCK_GAP);

        let next_turn = key(1, 0, 3);
        assert_eq!(top_gap_for(Some(&second), &next_turn), theme::GAP_TURN);

        let tool_a = RowKey {
            turn: 0,
            kind: RowKind::Tool { part: 1 },
            version: 4,
        };
        let tool_b = RowKey {
            turn: 0,
            kind: RowKind::Tool { part: 2 },
            version: 5,
        };
        assert_eq!(top_gap_for(Some(&first), &tool_a), theme::GAP_TOOL);
        assert_eq!(top_gap_for(Some(&tool_a), &tool_b), 0.0);
        assert_eq!(top_gap_for(Some(&tool_b), &second), theme::GAP_TOOL);

        let other_part = RowKey {
            turn: 0,
            kind: RowKind::Block {
                part: 2,
                block: 0,
                reasoning: false,
            },
            version: 5,
        };
        assert_eq!(top_gap_for(Some(&first), &other_part), theme::GAP_BLOCK);
    }
}
