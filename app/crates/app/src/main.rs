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
    // rejected row goes nowhere. Its warnings and errors are also counted, by
    // their line, where usage data is sent, and every line is kept on disk for
    // "Report a problem".
    let logger = env_logger::Builder::new()
        .parse_filters(
            &std::env::var("RUST_LOG")
                .unwrap_or_else(|_| "warn,luma_lib=info,luma_stage=info".to_owned()),
        )
        .format_timestamp_millis()
        .build();
    log::set_max_level(logger.filter());
    luma_core::runtime::Runtime::default().install();
    let logger = luma_lib::usage::log::Watched(logger);
    match luma_core::library::config_dir() {
        Ok(storage) => {
            log::set_boxed_logger(Box::new(luma_lib::logs::Kept::new(logger, storage.path())))
        }
        Err(_) => log::set_boxed_logger(Box::new(logger)),
    }
    .expect("nothing set a logger before main");

    let library = match Library::open_desktop() {
        Ok(library) => library,
        Err(error) => {
            eprintln!("[luma] could not open the library: {error}");
            if let Ok(storage) = luma_core::library::config_dir() {
                luma_lib::usage::note_library_not_opened(storage.path(), &error);
            }
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("Luma could not open the library")
                .set_description(error)
                .show();
            std::process::exit(1);
        }
    };
    // A panic leaves its file and line to be sent, by this run if it lives and
    // the next if not, and nothing else: the message can quote what a person
    // opened.
    if let Some((storage, usage)) = library.crash_notes() {
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            if let Some(at) = panic.location() {
                luma_lib::usage::note_crash(&storage, at.file(), at.line());
                usage.noted();
            }
            report(panic);
        }));
    }
    #[cfg(target_os = "linux")]
    rune::fast_exit(luma_settings::exec_installed_update);
    luma_app::app(library).run();
}
