use luma_core::{Library, Luma};
use rune::{App, AppSpec};

pub mod analytics;
mod areas;
mod chrome;
mod confirm;
mod keys;
mod menus;
mod pages;
mod panes;
pub mod product_logs;
mod quit;
mod seat;
mod shell;
mod status;
mod status_bar;

pub fn app(library: Library) -> App<Luma> {
    let mut spec = AppSpec::new("Luma", (1200.0, 800.0), || unreachable!(), shell::view);
    // Below this the panel rows stop being readable; the graph editor and the
    // agent pane both reserve fixed gutters.
    spec.min_size = Some((800.0, 600.0));
    spec.fonts = luma_ui::fonts::FILES;
    spec.families = luma_ui::fonts::FAMILIES;
    spec.scenes = shell::SCENES;
    spec.poll = Some(|s: &mut Luma, clock, tx| s.frame(clock, tx));

    let app = menus::install(luma_stage::install(App::new(spec)))
        .titlebar(chrome::titlebar())
        .on_key_capture(keys::capture)
        .on_quit_request(shell::quit_request)
        .on_close_request(shell::close_request);
    let handle = app.handle();
    app.init(move || {
        let mut luma = Luma::new(library, handle, areas::AREAS);
        shell::start(&mut luma);
        luma
    })
}
