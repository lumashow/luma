//! Never on the real library: `LUMA_CONFIG_DIR=<a disposable copy> LUMA_CLOUD=off SHEET_PRESET=Chase cargo run -p luma-arrange-sheet --example sheet_lab -- --snap out.png`.
//! `SHEET_PRESET=` (empty) opens the preset browser.

use std::sync::Arc;

use luma_arrange_sheet::{self as sheet, Beats, Host, HostRef, Live, State, Subject};
use luma_core::{Area, Library, Luma};
use luma_patterns as p;
use rune::{col, App, AppSpec, Cx, El, Tx};

struct Lab {
    sheet: State,
    clip: Option<p::Clip>,
}

struct LabHost;

fn lab(s: &mut Luma) -> &mut Lab {
    s.area_mut::<Lab>()
}

impl Host for LabHost {
    fn sheet<'a>(&self, s: &'a Luma) -> Option<&'a State> {
        Some(&s.area::<Lab>().sheet)
    }
    fn sheet_mut<'a>(&self, s: &'a mut Luma) -> Option<&'a mut State> {
        Some(&mut lab(s).sheet)
    }
    fn venue(&self, _s: &Luma) -> Option<String> {
        Some("lab".into())
    }
    fn subject<'a>(&self, s: &'a Luma) -> Option<Subject<'a>> {
        let clip = s.area::<Lab>().clip.as_ref()?;
        Some(Subject {
            id: "lab-clip",
            name: &clip.name,
            summary: None,
            selection: &clip.selection,
            seed: clip.seed,
            graph: &clip.graph,
            blend: clip.blend_mode,
        })
    }
    fn count(&self, s: &Luma) -> usize {
        usize::from(s.area::<Lab>().clip.is_some())
    }
    fn shape(&self, s: &Luma) -> Option<String> {
        Some(sheet::edit::shape(&s.area::<Lab>().clip.as_ref()?.graph))
    }
    fn beats(&self, _s: &Luma) -> Option<Beats> {
        Some(Beats {
            start: 0.,
            length: 16.,
            elapsed: 3.,
            playing: false,
        })
    }
    fn live(
        &self,
        s: &mut Luma,
        _first: bool,
        edit: &mut dyn FnMut(&mut p::Clip),
        _tx: &mut Tx,
    ) -> Live {
        let Some(clip) = lab(s).clip.as_mut() else {
            return Live::default();
        };
        match sheet::edited(&p::standard_library(), "lab-clip", clip, edit) {
            Ok(Some(edited)) => {
                *clip = edited;
                Live {
                    changed: true,
                    refused: None,
                }
            }
            Ok(None) => Live::default(),
            Err(error) => Live {
                changed: false,
                refused: Some(error),
            },
        }
    }
    fn flush(&self, _s: &mut Luma, _tx: &mut Tx) {}
    fn blend(&self, s: &mut Luma, mode: p::BlendMode, tx: &mut Tx) {
        sheet::live_blend(&host(), s, mode, tx);
    }
    fn rename(&self, s: &mut Luma, name: String, tx: &mut Tx) -> bool {
        sheet::live_rename(&host(), s, name, tx)
    }
    fn place_preset(&self, s: &mut Luma, preset: &'static p::ClipPreset, _tx: &mut Tx) {
        lab(s).clip = Some(preset.clip(0., 16.));
    }
}

fn host() -> HostRef {
    Arc::new(LabHost)
}

/// No real score: the preview says so, and a pick replaces the lab's clip.
struct LabPicker;

impl sheet::picker::PickerHost for LabPicker {
    fn request(&self, _s: &Luma) -> Option<sheet::picker::Request> {
        Some(sheet::picker::Request {
            venue_id: "lab".into(),
            track_id: "lab".into(),
            score_id: None,
            start: 0.,
            end: 8.,
        })
    }
    fn choices(&self, _s: &Luma, query: &str) -> Vec<luma_arrange_doc::InsertChoice> {
        let query = query.to_lowercase();
        p::presets()
            .clips
            .iter()
            .map(luma_arrange_doc::InsertChoice::Preset)
            .chain(
                luma_arrange_doc::InsertChoice::BLANKS.map(luma_arrange_doc::InsertChoice::Blank),
            )
            .filter(|choice| choice.name().to_lowercase().contains(&query))
            .collect()
    }
    fn commit(&self, s: &mut Luma, choice: luma_arrange_doc::InsertChoice, _tx: &mut Tx) {
        lab(s).clip = Some(choice.clip(0., 16.));
        lab(s).sheet.invalidate();
    }
}

const AREA: Area = Area::new("sheet-lab").install(|s| {
    let preset = std::env::var("SHEET_PRESET").unwrap_or_else(|_| "Chase".into());
    let clip = p::presets()
        .clip(&preset)
        .map(|preset| preset.clip(0., 16.));
    s.insert_area(Lab {
        sheet: State::default(),
        clip,
    });
    sheet::picker::install(s);
});

fn view(s: &Luma, cx: &mut Cx<Luma>) -> El {
    let host = host();
    let back = sheet::back(
        "lab/back",
        "Timeline",
        "Back to timeline",
        |_s: &mut Luma, _tx: &mut Tx| {},
    );
    col()
        .w_full()
        .h_full()
        .fill(luma_ui::ladder::background())
        .child(
            col()
                .key(luma_core::keymap::context::CLIP_GRAPH)
                .w_full()
                .h_full()
                .child(sheet::panel(&host, s, cx, Some(back))),
        )
        .child(
            luma_ui::float::btn("Insert pattern", "lab/insert")
                .absolute(12., 760.)
                .on_press_tx(|s: &mut Luma, tx: &mut Tx| {
                    sheet::picker::open(s, Arc::new(LabPicker), tx)
                }),
        )
        .children(match &s.shell.overlay {
            Some(luma_core::shell::Overlay::Area(overlay)) => Some(
                rune::el()
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .items_center()
                    .justify_center()
                    .child((overlay.view)(s, cx)),
            ),
            _ => None,
        })
        .children(luma_ui::float::take_mounted())
}

fn main() {
    let library = Library::open().expect("a library at LUMA_CONFIG_DIR");
    let mut spec = AppSpec::new("Sheet lab", (1200.0, 800.0), || unreachable!(), view);
    spec.fonts = luma_ui::fonts::FILES;
    spec.families = luma_ui::fonts::FAMILIES;
    let app = App::new(spec);
    let handle = app.handle();
    app.init(move || Luma::new(library, handle, &[AREA])).run();
}
