use mirage_app::backend::{Backend, Options};

/// Rune's headless tooling flags: scenes and screenshots, which must not start the engine.
const TOOLING: &[&str] = &["--snap", "--tree", "--script", "--scene", "--list-scenes", "--list-windows", "--html", "--video", "--strip", "--trace", "--desktop", "--help"];

fn main() {
    let tooling = std::env::args().skip(1).any(|a| TOOLING.iter().any(|t| a == *t || a.starts_with(&format!("{t}="))));
    if tooling {
        mirage_app::app::build(None).run();
        return;
    }
    let backend = match Backend::start(Options::from_env()) {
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
}
