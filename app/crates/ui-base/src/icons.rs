//! Each SVG strokes in `currentColor`, so
//! `.color()` on the element tints it.

use std::sync::LazyLock;

use rune::{El, Icon};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconName {
    ArrowDottedRotateAnticlockwise,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Bot,
    Camera,
    Check,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    Close,
    Copy,
    EyeSlash,
    Expand,
    File,
    Folder,
    Focus,
    Gear,
    Info,
    Keyboard,
    KeyboardMouse,
    List,
    Lock,
    Minimize,
    Minus,
    Mouse,
    MouseScroll,
    Music,
    Network,
    PanelLeft,
    Pause,
    Play,
    Plus,
    Previous,
    Return,
    Search,
    ThumbsUp,
    ThumbsDown,
    Undo,
    User,
    RotateLeft,
    RotateRight,
}

impl IconName {
    pub fn svg(self) -> &'static Icon {
        match self {
            Self::ArrowDottedRotateAnticlockwise => &ARROW_DOTTED_ROTATE_ANTICLOCKWISE,
            Self::ArrowDown => &ARROW_DOWN,
            Self::ArrowLeft => &ARROW_LEFT,
            Self::ArrowRight => &ARROW_RIGHT,
            Self::ArrowUp => &ARROW_UP,
            Self::Bot => &BOT,
            Self::Camera => &CAMERA,
            Self::Check => &CHECK,
            Self::ChevronDown => &CHEVRON_DOWN,
            Self::ChevronLeft => &CHEVRON_LEFT,
            Self::ChevronRight => &CHEVRON_RIGHT,
            Self::ChevronUp => &CHEVRON_UP,
            Self::Close => &CLOSE,
            Self::Copy => &COPY,
            Self::EyeSlash => &EYE_SLASH,
            Self::Expand => &EXPAND,
            Self::File => &FILE,
            Self::Folder => &FOLDER,
            Self::Focus => &FOCUS,
            Self::Gear => &GEAR,
            Self::Info => &INFO,
            Self::Keyboard => &KEYBOARD,
            Self::KeyboardMouse => &KEYBOARD_MOUSE,
            Self::List => &LIST,
            Self::Lock => &LOCK,
            Self::Minimize => &MINIMIZE,
            Self::Mouse => &MOUSE,
            Self::MouseScroll => &MOUSE_SCROLL,
            Self::Minus => &MINUS,
            Self::Music => &MUSIC,
            Self::Network => &NETWORK,
            Self::PanelLeft => &PANEL_LEFT,
            Self::Pause => &PAUSE,
            Self::Play => &PLAY,
            Self::Previous => &PREVIOUS,
            Self::Plus => &PLUS,
            Self::Return => &RETURN,
            Self::Search => &SEARCH,
            Self::ThumbsDown => &THUMBS_DOWN,
            Self::ThumbsUp => &THUMBS_UP,
            Self::Undo => &UNDO,
            Self::User => &USER,
            Self::RotateLeft => &ROTATE_LEFT,
            Self::RotateRight => &ROTATE_RIGHT,
        }
    }

    /// The icon, `size` points square, tinted with `.color()`.
    pub fn el(self, size: f32) -> El {
        rune::icon(self.svg(), size)
    }
}

pub fn icon(name: IconName, size: f32) -> El {
    name.el(size)
}

/// An SVG for `rune::icon`, with the elements Rune cannot skip removed.
/// Rune's icon parser reads each `>`-ended span as a tag, so the words inside
/// `<title>x</title>` turn its closing tag into an opening one: the title's
/// non-painting scope never closes and nothing after it draws
/// (rune-text/src/icon/clip.rs `next_tag`, icon.rs's `</` check).
pub fn load(name: &'static str, svg: &'static str) -> Icon {
    Icon::svg(name, Box::leak(drawable(svg).into_boxed_str()))
}

const WORDS: [&str; 3] = ["title", "desc", "metadata"];

fn drawable(svg: &str) -> String {
    let mut out = svg.to_owned();
    for name in WORDS {
        let open = format!("<{name}");
        let close = format!("</{name}>");
        let mut from = 0;
        while let Some(at) = out[from..].find(&open).map(|i| from + i) {
            let after = out[at + open.len()..].chars().next();
            if !matches!(after, Some('>' | '/' | ' ' | '\t' | '\n' | '\r')) {
                from = at + open.len();
                continue;
            }
            let Some(head_end) = out[at..].find('>').map(|i| at + i + 1) else {
                break;
            };
            let end = if out[..head_end].ends_with("/>") {
                head_end
            } else {
                match out[head_end..].find(&close) {
                    Some(i) => head_end + i + close.len(),
                    None => break,
                }
            };
            out.replace_range(at..end, "");
            from = at;
        }
    }
    out
}

macro_rules! nucleo {
    ($($name:ident = $file:literal;)*) => {
        $(static $name: LazyLock<Icon> = LazyLock::new(|| load(
            concat!("nucleo/", $file),
            include_str!(concat!("../assets/nucleo/", $file, ".svg")),
        ));)*
    };
}

nucleo! {
    ARROW_DOTTED_ROTATE_ANTICLOCKWISE = "arrow-dotted-rotate-anticlockwise";
    ARROW_DOWN = "arrow-down";
    ARROW_LEFT = "arrow-left";
    ARROW_RIGHT = "arrow-right";
    ARROW_UP = "arrow-up";
    BOT = "robot";
    CAMERA = "camera";
    CHECK = "check";
    CHEVRON_DOWN = "chevron-down";
    CHEVRON_LEFT = "chevron-left";
    CHEVRON_RIGHT = "chevron-right";
    CHEVRON_UP = "chevron-up";
    CLOSE = "xmark";
    COPY = "copy";
    EYE_SLASH = "eye-slash";
    EXPAND = "expand";
    FILE = "file-content";
    FOLDER = "folder";
    FOCUS = "focus";
    GEAR = "gear";
    INFO = "circle-info";
    KEYBOARD = "keyboard";
    KEYBOARD_MOUSE = "keyboard-mouse";
    LIST = "unordered-list";
    LOCK = "lock";
    MINIMIZE = "minimize";
    MOUSE = "mouse";
    MOUSE_SCROLL = "mouse-scroll";
    MINUS = "minus";
    MUSIC = "music-note";
    NETWORK = "nodes";
    PANEL_LEFT = "sidebar-left";
    PAUSE = "media-pause";
    PLAY = "media-play";
    PREVIOUS = "media-previous";
    PLUS = "plus";
    RETURN = "arrow-turn-left";
    SEARCH = "magnifier";
    THUMBS_DOWN = "thumbs-down";
    THUMBS_UP = "thumbs-up";
    UNDO = "undo";
    USER = "user";
    ROTATE_LEFT = "arrow-rotate-anticlockwise";
    ROTATE_RIGHT = "arrow-rotate-clockwise";
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ink(body: &'static str) -> u64 {
        rune::text::icon_coverage(&load("test", body), 32)
            .iter()
            .map(|&v| u64::from(v))
            .sum()
    }

    #[test]
    fn an_svg_with_a_title_still_draws() {
        let plain =
            r#"<svg viewBox="0 0 10 10"><path d="M1 1h8v8h-8z" fill="currentColor"/></svg>"#;
        let titled = r#"<svg viewBox="0 0 10 10"><title id="t">Square</title><desc>A square</desc><metadata><rdf>x</rdf></metadata><title/><path d="M1 1h8v8h-8z" fill="currentColor"/></svg>"#;
        assert!(ink(plain) > 0);
        assert_eq!(ink(titled), ink(plain));
    }

    #[test]
    fn a_tag_that_only_starts_like_a_title_stays() {
        let body = r#"<svg><titlebar/><description/></svg>"#;
        assert_eq!(drawable(body), body);
    }
}
