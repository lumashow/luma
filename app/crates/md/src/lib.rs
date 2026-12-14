//! Rendering markdown *as it arrives*, without the text already painted
//! moving, needs three things at once:
//!
//! - a **block-incremental parse** ([`parser`]) that reparses only from the
//!   last stable top-level block, so cost is O(delta), not O(document);
//! - **hanging-marker mending** ([`mend`]), which auto-closes a dangling `**`
//!   or `[link](` in the *display* parse only, so the real closing marker
//!   arriving later never reflows painted text;
//! - a reveal that fades newly arrived words by opacity alone. Rune's
//!   streaming word reveal (`El::reveal`) is that, kept by the runtime per
//!   text node, so a fade never rebuilds the view.
//!
//! The parser and the mender are ported from zeron (MIT, © 2026 Wing), with a
//! header on every lifted file.
//!
//! zeron calls a Tree-sitter crate we do not have, so [`syntax`] is a lexer
//! instead. Highlighting is
//! pure paint by design, so which of the two is behind the seam changes no
//! layout.

pub mod mend;
pub mod parser;
pub mod render;
pub mod syntax;
pub mod theme;

use std::ops::Range;
use std::sync::Arc;

use rune::Color;

pub use parser::{
    Block, BlockTree, IncrementalParser, InlineRun, InlineStyle, TableAlign, TopBlock, parse_full,
};
pub use render::{RenderOptions, render_block, render_tree};
pub use syntax::{Syntax, TokenKind};
pub use theme::Theme;

/// A color rather than a token *kind*: highlighting is pure paint, so a color
/// is the whole of what the renderer needs, and a kind would drag a palette
/// and an enum across the seam for no reader.
#[derive(Clone, Debug, PartialEq)]
pub struct HighlightSpan {
    /// Byte range within its line.
    pub range: Range<usize>,
    pub color: Color,
}

#[derive(Clone, Debug, Default)]
pub struct HighlightedCode {
    pub lines: Vec<Vec<HighlightSpan>>,
}

/// Behind a trait because highlighting must stay optional: the renderer
/// composes spans on the identical mono font whether or not they arrive, so a
/// highlighter can be added, replaced or removed without a relayout.
pub trait Highlighter {
    fn highlight(&self, language: Option<&str>, code: &str) -> Option<Arc<HighlightedCode>>;
}
