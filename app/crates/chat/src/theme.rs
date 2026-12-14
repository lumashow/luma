pub use luma_md::theme::{Theme, panel_opaque, wash};

pub const BUBBLE_WIDTH_SHARE: f32 = 0.8;

pub const SPACE_XS: f32 = 4.0;
pub const SPACE_SM: f32 = 8.0;
pub const SPACE_MD: f32 = 12.0;
pub const SPACE_LG: f32 = 16.0;

pub const HEADER_HEIGHT: f32 = luma_ui::dialog::TITLEBAR_CLEARANCE;
pub const HEADER_FADE: f32 = HEADER_HEIGHT + SPACE_LG;
pub const STATUS_STRIP_HEIGHT: f32 = 24.0;
pub const TRANSCRIPT_FADE_BAND: f32 = 24.0;
pub const TRANSCRIPT_TAIL: f32 = 32.0;
pub const JUMP_GAP: f32 = 6.0;
pub const JUMP_HEIGHT: f32 = 30.0;

pub const MAX_CONTENT_WIDTH: f32 = 660.0;
pub const CONTENT_GUTTER: f32 = SPACE_LG;
pub const GAP_TURN: f32 = 16.0;
/// Two block rows of one part were one element a moment ago, and must not move
/// when split.
pub const GAP_TOOL: f32 = luma_md::render::MD_BLOCK_GAP;
pub const GAP_BLOCK: f32 = 8.0;
pub const TIMESTAMP_LANE: f32 = 20.0;

pub const SCROLL_BUTTON_THRESHOLD_PX: f32 = 320.0;

pub const CHIP_HEIGHT: f32 = 24.0;
pub const CHIP_DETAIL_LINE: f32 = 16.0;
pub const CHIP_DETAIL_MAX_LINES: usize = 10;
pub const CHIP_CHEVRON: f32 = 14.0;

pub const TEXTAREA_PAD_V: f32 = 20.0;
pub const TEXTAREA_MIN: f32 = 76.0;
pub const TEXTAREA_MAX: f32 = 260.0;
pub use luma_ui::text_input::LINE_HEIGHT as INPUT_LINE_HEIGHT;
pub const ACTIONS_ROW_HEIGHT: f32 = 46.0;
pub const PILL_BORDER_V: f32 = 2.0;
pub const COMPOSER_MIN_HEIGHT: f32 = TEXTAREA_MIN + ACTIONS_ROW_HEIGHT + PILL_BORDER_V;
pub const COMPOSER_MAX_HEIGHT: f32 = TEXTAREA_MAX + ACTIONS_ROW_HEIGHT + PILL_BORDER_V;
pub const COMPACT_TOTAL_HEIGHT: f32 = 49.0;
/// Below this the compact pill's field is too narrow to type in, so the
/// composer stays expanded.
pub const MIN_COMPACT_INPUT_WIDTH: f32 = 200.0;
/// Expanding and collapsing are this far apart, so a draft at the boundary
/// does not flip the pill on every keystroke.
pub const COLLAPSE_HYSTERESIS: f32 = 32.0;
pub const PILL_BLUR: f32 = 16.0;
pub const SEND_DIAMETER: f32 = 28.0;

pub const PROMPT_CLIP_LINES: usize = 5;
pub const PROMPT_CLIP_CHARS: usize = 400;
pub const TOOL_FOLD_MS: f32 = 140.0;
