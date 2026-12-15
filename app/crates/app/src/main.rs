#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use luma_core::Library;

fn main() {
    // No flags of Luma's own: every screen is reached by pressing something,
    // which is also how an agent on the inspect socket gets there. Rune's
    // flags (`--snap`, `--tree`, `--inspect-socket`, …) start with `--` and
    // are Rune's.
    if let Some(arg) = std::env::args().nth(1).filter(|arg| !arg.starts_with("--")) {
        eprintln!("usage: Luma  (unexpected `{arg}`)");
        std::process::exit(2);
    }

    // Without a logger the sync layer's only account of a refused token or a
    // rejected row goes nowhere.
    env_logger::Builder::new()
        .parse_filters(
            &std::env::var("RUST_LOG").unwrap_or_else(|_| "warn,luma_lib::sync=info".to_owned()),
        )
        .format_timestamp_millis()
        .init();

    luma_app::analytics::init();
    luma_app::product_logs::init();
    luma_app::product_logs::info("luma app started", &[]);

    luma_core::runtime::Runtime::default().install();

    let library = match Library::open_desktop() {
        Ok(library) => library,
        Err(error) => {
            eprintln!("[luma] could not open the library: {error}");
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("Luma could not open the library")
                .set_description(error)
                .show();
            std::process::exit(1);
        }
    };
    #[cfg(target_os = "linux")]
    rune::fast_exit(luma_settings::exec_installed_update);
    luma_app::app(library).run();
    luma_app::product_logs::info("luma app shutting down", &[]);
    luma_app::analytics::shutdown();
    luma_app::product_logs::shutdown();
}
