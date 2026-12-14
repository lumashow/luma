//! `cargo run -p luma-md --example md_gallery -- --snap out.png --scene doc`
//! draws the whole document; `--scene stream` stops a stream part way, with a
//! link still open. `-- --check` drags a selection across two
//! paragraphs headless and prints what copying it would take.

use luma_md::{IncrementalParser, RenderOptions, Syntax, Theme, render_tree};
use luma_ui_base::{fonts, glass};
use rune::{App, AppSpec, Cx, El, Env, Runtime, ScrollSpec, Tx, col};

const DOC: &str = r#"# Streaming markdown

The chat draws **bold**, *italic*, ***both***, `inline code`, ~~struck~~ text,
a [link](https://luma.show) and a bare URL: https://github.com/zeronsh/comet/pull/31.

## Lists

- First item with `code`
- Second item
  - Nested **bold** item
  - Nested item two
- [x] A finished task
- [ ] An open task

1. First step
2. Second step
3. Third step

### Quotes

> A quote with a rail.
>
> - and a list inside it

#### Code

```rust
fn main() {
    let beams = 480; // fixtures
    println!("{beams} beams");
}
```

```python
def fade(x: float) -> float:
    """Ease out."""
    return 1.0 - (1.0 - x) ** 1.6
```

```json
{"group": "front_wash", "count": 12, "on": true}
```

```sh
cargo run -p luma-md --example md_gallery
```

```
plain fence with no language
```

| Group | Fixtures | Share |
|:--|:-:|--:|
| front_wash | 12 | 40% |
| back_movers | 8 | 27% |
| a group whose name runs long enough to wrap the column | 10 | 33% |

---

<div>raw html stays text</div>
"#;

/// Where `--scene stream` stops: inside a link's URL, so the mended tail draws
/// the link text styled and no URL.
const STREAM_STOP: &str = "a [link](https://luma.sh";

#[derive(Default)]
struct State {
    parser: IncrementalParser,
    /// Bytes of `DOC` streamed so far; `None` draws the whole document settled.
    streamed: Option<usize>,
    next_chunk_at: f64,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let theme = Theme::dark();
    let opts = match s.streamed {
        Some(n) if n < DOC.len() => RenderOptions::streaming("gallery"),
        _ => RenderOptions::settled("gallery"),
    };
    let doc = render_tree(
        &s.parser.display_tree(),
        &opts,
        &theme,
        &Syntax::new(&theme),
    );
    col().w_full().h_full().fill(glass::panel_opaque()).child(
        col()
            .w_full()
            .h_full()
            .scroll(ScrollSpec::default())
            .selection_group(true)
            .child(col().w_full().max_w(720.0).px(24.0).py(20.0).child(doc)),
    )
}

fn poll(s: &mut State, clock: f64, tx: &mut Tx) -> bool {
    let copied = luma_md::render::poll_copied(clock);
    let Some(n) = s.streamed.filter(|n| *n < DOC.len()) else {
        return copied;
    };
    if clock < s.next_chunk_at {
        tx.wake_at(s.next_chunk_at);
        return copied;
    }
    let mut end = (n + 7).min(DOC.len());
    while !DOC.is_char_boundary(end) {
        end += 1;
    }
    s.parser.set_text(&DOC[..end]);
    s.streamed = Some(end);
    s.next_chunk_at = clock + 0.03;
    tx.wake_at(s.next_chunk_at);
    true
}

fn whole(s: &mut State) {
    s.parser.set_text(DOC);
    s.streamed = None;
}

fn stopped_mid_stream(s: &mut State) {
    let stop = DOC.find(STREAM_STOP).expect("the stop is in the document") + STREAM_STOP.len();
    s.parser.set_text(&DOC[..stop]);
    s.streamed = Some(DOC.len() + 1);
}

fn live(s: &mut State) {
    s.parser.set_text("");
    s.streamed = Some(0);
}

fn check_selection() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(initial(), view, (800.0, 1400.0), env);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let from = rt.find("gallery:b1").expect("the first paragraph is keyed");
    let to = rt.find("gallery:b3").expect("the list is keyed");
    let (x0, y0) = (from.0 - 300.0, from.1 - 10.0);
    rt.pointer_down(x0, y0);
    for step in 1..=10 {
        let t = step as f32 / 10.0;
        rt.pointer_move(x0 + (to.0 - x0) * t, y0 + (to.1 - y0) * t);
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_up(to.0, to.1);
    rt.frame(1.0 / 60.0);
    println!("selected: {:?}", rt.selected_text());

    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    let [x, y, w, _] = rt
        .presented("gallery:b8")
        .expect("the rust block is keyed")
        .0;
    let (bx, by) = (x + w - 24.0, y + 14.0);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    println!("copied: {:?}", clipboard.text().map(|t| t.to_string()));
}

fn initial() -> State {
    let mut state = State::default();
    whole(&mut state);
    state
}

fn main() {
    if std::env::args().any(|a| a == "--check") {
        check_selection();
        return;
    }
    App::new(AppSpec {
        scenes: &[
            ("doc", whole),
            ("stream", stopped_mid_stream),
            ("live", live),
        ],
        fonts: fonts::FILES,
        families: fonts::FAMILIES,
        poll: Some(poll),
        ..AppSpec::new("Markdown", (800.0, 1400.0), initial, view)
    })
    .run();
}
