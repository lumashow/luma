use luma_ui_base::{color::rgb, fonts, glass, ladder};
use luma_ui_text::code_entry;
use luma_ui_text::field;
use luma_ui_text::scrub_number::{ScrubNumber, Scrubs};
use luma_ui_text::text_input::{Event, TextInput};
use rune::{AppSpec, Cx, El, col, row, text};

struct Gallery {
    search: TextInput,
    filled: TextInput,
    secret: TextInput,
    composer: TextInput,
    draft: TextInput,
    tokens: TextInput,
    code: TextInput,
    scrubs: Scrubs,
    level: f64,
    log: Vec<String>,
    dialog: Option<TextInput>,
    popover: Option<TextInput>,
    spare: TextInput,
}

fn init() -> Gallery {
    let mut filled = TextInput::search("Search patterns…");
    filled.set_text("front_wash");
    let mut secret = TextInput::secret("API key");
    secret.set_text("sk-live-1234");
    let mut composer = TextInput::composer(
        "Ask the agent…",
        4.0 * luma_ui_text::text_input::LINE_HEIGHT,
    );
    composer.set_text("Make the chorus brighter\nand slow the movers down on the bridge");
    let mut draft = TextInput::search("");
    draft.set_text("0.75");
    let mut tokens = TextInput::search("all");
    tokens.set_text("front_wash | back_movers");
    tokens.set_highlight(|text| {
        let mut spans = Vec::new();
        let mut at = 0;
        for part in text.split('|') {
            let start = at + part.len() - part.trim_start().len();
            let end = at + part.trim_end().len();
            spans.push((start..end, ladder::accent()));
            at += part.len() + 1;
        }
        spans
    });
    let mut search = TextInput::search("Search patterns…");
    search.set_copy_fallback(|| Some("copied from the thread".into()));
    Gallery {
        search,
        filled,
        secret,
        composer,
        draft,
        tokens,
        code: TextInput::search(""),
        scrubs: Scrubs::default(),
        level: 0.5,
        log: Vec::new(),
        dialog: None,
        popover: None,
        spare: TextInput::search(""),
    }
}

fn note(s: &mut Gallery, who: &str, event: Event) {
    if event == Event::Measured {
        return;
    }
    s.log.push(format!("{who}: {event:?}"));
    if s.log.len() > 14 {
        s.log.remove(0);
    }
}

fn labelled(label: &str, control: El) -> El {
    row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            text(label.to_owned())
                .font(fonts::sans(12.0, fonts::REGULAR))
                .color(ladder::muted_foreground())
                .w(110.0),
        )
        .child(control)
}

fn boxed(control: El) -> El {
    field().w(260.0).child(control)
}

fn view(s: &Gallery, _: &mut Cx<Gallery>) -> El {
    let search = s
        .search
        .view(|s: &mut Gallery| &mut s.search)
        .key("search")
        .on_event(|s: &mut Gallery, e, _| note(s, "search", e))
        .build();
    let filled = s
        .filled
        .view(|s: &mut Gallery| &mut s.filled)
        .key("filled")
        .on_event(|s: &mut Gallery, e, _| note(s, "filled", e))
        .build();
    let secret = s
        .secret
        .view(|s: &mut Gallery| &mut s.secret)
        .key("secret")
        .on_event(|s: &mut Gallery, e, _| note(s, "secret", e))
        .build();
    let composer = s
        .composer
        .view(|s: &mut Gallery| &mut s.composer)
        .key("composer")
        .on_event(|s: &mut Gallery, e, _| note(s, "composer", e))
        .build();
    let draft = s
        .draft
        .view(|s: &mut Gallery| &mut s.draft)
        .key("draft")
        .draft(true)
        .on_event(|s: &mut Gallery, e, _| note(s, "draft", e))
        .build();
    let tokens = s
        .tokens
        .view(|s: &mut Gallery| &mut s.tokens)
        .key("tokens")
        .on_event(|s: &mut Gallery, e, _| note(s, "tokens", e))
        .build();
    let typed: Vec<(char, bool)> = s
        .code
        .text()
        .chars()
        .map(|c| (c.to_ascii_uppercase(), c == 'o'))
        .collect();
    let code = code_entry::places(
        &typed,
        6,
        Some(3),
        Some(
            s.code
                .view(|s: &mut Gallery| &mut s.code)
                .key("code")
                .on_event(|s: &mut Gallery, e, _| note(s, "code", e)),
        ),
        true,
    );
    let shown = code_entry::places::<Gallery>(
        &[('A', false), ('B', false), ('O', true)],
        6,
        Some(3),
        None,
        false,
    );
    let scrub = ScrubNumber::new(
        "level",
        s.level,
        0.0..=1.0,
        0.01,
        72.0,
        "",
        |s: &mut Gallery, v, _| {
            s.level = v;
            s.log.push(format!("level: {v}"));
        },
    )
    .build(&s.scrubs, |s: &mut Gallery| &mut s.scrubs);
    let unit = ScrubNumber::new(
        "angle",
        -20.0,
        -90.0..=90.0,
        1.0,
        92.0,
        "°",
        |_: &mut Gallery, _, _| {},
    )
    .build(&s.scrubs, |s: &mut Gallery| &mut s.scrubs);
    let log = s.log.iter().fold(col().key("log").gap(2.0), |log, line| {
        log.child(
            text(line.clone())
                .font(fonts::mono(11.0, fonts::REGULAR))
                .color(ladder::muted_foreground()),
        )
    });

    col()
        .w_full()
        .h_full()
        .padding(24.0)
        .gap(14.0)
        .fill(rgb(0x181818))
        .child(labelled("search, empty", boxed(search)))
        .child(labelled("search, filled", boxed(filled)))
        .child(labelled("secret", boxed(secret)))
        .child(labelled("highlighted", boxed(tokens)))
        .child(labelled("draft", field().w(72.0).child(draft)))
        .child(labelled(
            "composer",
            col()
                .w(420.0)
                .padding(10.0)
                .radius(12.0)
                .fill(glass::ink(0.04))
                .border(1.0, glass::hairline(0.08))
                .child(composer),
        ))
        .child(labelled("code, live", code))
        .child(labelled("code, painted", shown))
        .child(labelled("scrub", row().gap(8.0).child(scrub).child(unit)))
        .child(labelled(
            "measures",
            text(format!(
                "filled w={:.2} composer w={:.2} h={:.2} field={:.2} epoch={}",
                s.filled.measured_text_width(),
                s.composer.measured_text_width(),
                s.composer.measured_content_height(),
                s.composer.measured_width(),
                s.composer.layout_epoch(),
            ))
            .key("measures")
            .font(fonts::mono(11.0, fonts::REGULAR))
            .color(ladder::muted_foreground()),
        ))
        .child(labelled("events", log))
        .child(
            row()
                .gap(8.0)
                .child(
                    text("dialog")
                        .key("open-dialog")
                        .color(ladder::foreground())
                        .on_press(|s: &mut Gallery| {
                            let mut field = TextInput::search("In a dialog");
                            field.focus();
                            s.dialog = Some(field);
                        }),
                )
                .child(
                    text("popover")
                        .key("open-popover")
                        .color(ladder::foreground())
                        .on_press(|s: &mut Gallery| {
                            let mut field = TextInput::search("In a popover");
                            field.focus();
                            s.popover = Some(field);
                        }),
                ),
        )
        .child(match &s.dialog {
            Some(field) => col()
                .key("dialog")
                .padding(12.0)
                .fill(rgb(0x262626))
                .modal(false, |s: &mut Gallery| {
                    s.log.push("dialog dismissed".into());
                    s.dialog = None;
                })
                .child(boxed(
                    field
                        .view(|s: &mut Gallery| s.dialog.as_mut().unwrap_or(&mut s.spare))
                        .key("dialog-field")
                        .on_event(|s: &mut Gallery, e, _| note(s, "dialog-field", e))
                        .build(),
                )),
            None => col(),
        })
        .child(match &s.popover {
            Some(field) => col()
                .key("popover")
                .padding(12.0)
                .fill(rgb(0x262626))
                .on_escape(|s: &mut Gallery, tx| {
                    tx.blur();
                    s.log.push("popover closed".into());
                    s.popover = None;
                })
                .child(boxed(
                    field
                        .view(|s: &mut Gallery| s.popover.as_mut().unwrap_or(&mut s.spare))
                        .key("popover-field")
                        .on_event(|s: &mut Gallery, e, _| note(s, "popover-field", e))
                        .build(),
                )),
            None => col(),
        })
}

fn main() {
    rune::run(AppSpec::<Gallery> {
        scenes: &[
            ("rest", |_| {}),
            ("focused", |s| {
                s.search.focus();
            }),
            ("composer", |s| {
                s.composer.focus();
                s.composer.edit_mut().set_selection(5, 15);
            }),
            ("code", |s| {
                s.code.set_text("abo");
                s.code.focus();
            }),
        ],
        fonts: fonts::FILES,
        families: fonts::FAMILIES,
        ..AppSpec::new("Text gallery", (640.0, 720.0), init, view)
    });
}
