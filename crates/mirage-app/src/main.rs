use std::process::ExitCode;

use mirage_app::backend::{Backend, Options, Outside};

/// Rune's headless tooling flags: scenes and screenshots, which must not start the engine.
const TOOLING: &[&str] = &["--snap", "--tree", "--script", "--scene", "--list-scenes", "--list-windows", "--html", "--video", "--strip", "--trace", "--desktop", "--help"];

fn main() -> ExitCode {
    // The bundle's executable is also the `mirage` command (`mirage_cli::wants_cli`), so a
    // downloaded Mirage.app has one without installing anything.
    if mirage_cli::wants_cli(std::env::args_os()) {
        mirage_core::live::set_key_reader(mirage_app::backend::outside::stored_key);
        return mirage_cli::main();
    }
    let tooling = std::env::args().skip(1).any(|a| TOOLING.iter().any(|t| a == *t || a.starts_with(&format!("{t}="))));
    if tooling {
        mirage_app::app::build(None).run();
        return ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    leave_own_console();
    // The one place the app's engine is given the real outside: the OS, the network, this process.
    let outside = Outside::system();
    let backend = match Backend::start(Options::from_env(&outside.env), outside) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("mirage: {e}");
            std::process::exit(1);
        }
    };
    let app = mirage_app::app::build(Some(backend.clone()));
    let menu_bar = mirage_app::tray::MenuBar::start(app.handle(), backend.clone());
    app.run();
    drop(menu_bar);
    backend.shutdown();
    ExitCode::SUCCESS
}

/// The executable is a console program, since it is the `mirage` command too. Opened from
/// Explorer, the Start menu or at login, Windows gives it a console window of its own, and closing
/// that window would end Mirage with its tray and gateway; so the app lets it go. Started from a
/// terminal, the console is the terminal's (more than one process on it), and it stays for the log.
#[cfg(windows)]
fn leave_own_console() {
    use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    let mut ids = [0u32; 2];
    // SAFETY: the buffer holds `ids.len()` process ids, and that is the count passed.
    let on_console = unsafe { GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) };
    if on_console == 1 {
        // SAFETY: no handle to the console is held here; Rust's stdio fails quietly once it's gone.
        unsafe { FreeConsole() };
    }
}
