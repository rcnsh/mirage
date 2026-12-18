//! About: the logo, what Mirage is, the search in use, the Brave Search attribution its free
//! credit asks for, and the credit for OpenAI's `web.run` tool definition, which mirage ships.

use std::sync::OnceLock;

use rune::{Align, Color, El, OwnedIcon, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Kit, Link};

use crate::state::{Screen, State};

const LOGO: &str = include_str!("../../../../docs/logo.svg");
const LOGO_SIZE: f32 = 88.0;
/// The tagline and the facts share one column; at this width the tagline breaks into two even lines.
const WIDTH: f32 = 460.0;

fn logo() -> OwnedIcon {
    static LOGO_ICON: OnceLock<OwnedIcon> = OnceLock::new();
    LOGO_ICON.get_or_init(|| OwnedIcon::svg("mirage-logo", LOGO)).clone()
}

pub fn view(s: &State, k: &Kit) -> El {
    let name = TextStyle { size: 30.0, weight: 300.0, line_height: 36.0, family: crate::theme::DISPLAY, ..k.ty.body_medium };
    col().key("about-scroll").w_full().h_full().min_h(0.0).scroll(ScrollSpec::default()).child(
        col()
            .key("about")
            .w_full()
            .min_h_frac(1.0)
            .items_center()
            .justify_center()
            // A little above centre, where the eye expects it.
            .pt(40.0)
            .pb(88.0)
            .px(24.0)
            .child(
                // The logo's own corner radius is 14 of 64, so the shadow and edge follow it. The faint
                // light edge keeps the navy tile off a dark page. It's decoration (the name is right
                // under it), so a screen reader skips it.
                icon(logo(), LOGO_SIZE).radius(LOGO_SIZE * 14.0 / 64.0).border(1.0, Color::WHITE.alpha(0.1)).shadow(6.0, 18.0, Color::BLACK.alpha(0.22)).key("about-logo").a11y_hidden(),
            )
            .child(text("Mirage").font(name).color(k.c.text_base).mt(20.0))
            .child(text(format!("Version {}", env!("CARGO_PKG_VERSION"))).font(k.ty.text_small).color(k.c.text_faint).mt(2.0).selectable(true))
            .child(
                text("Shows a model a tampered web, to test whether a false fact on a planted page gets it to do something it would otherwise refuse.")
                    .font(k.ty.body)
                    .color(k.c.text_muted)
                    .align(Align::Center)
                    .wrap()
                    .w_full()
                    .max_w(WIDTH)
                    .mt(16.0),
            )
            .child(facts(k, &data_folder(s), crate::screens::settings::search_in_use(s)).mt(32.0))
            .child(Button::new("Open Settings…").variant(ButtonVariant::Neutral).on_press(|s: &mut State| s.enter(Screen::Settings)).build(k).key("about-settings").mt(20.0)),
    )
}

/// A short grouped list, like a macOS settings pane.
fn facts(k: &Kit, data: &str, search: &str) -> El {
    let brave = Link::new("brave.com/search/api")
        .on_press(|_: &mut State, tx: &mut Tx| {
            let _ = tx.open_url("https://brave.com/search/api/");
        })
        .build(k)
        .key("brave-link")
        .min_h(24.0);
    let codex = Link::new("github.com/openai/codex")
        .on_press(|_: &mut State, tx: &mut Tx| {
            let _ = tx.open_url("https://github.com/openai/codex");
        })
        .build(k)
        .key("openai-link")
        .min_h(24.0);
    col()
        .key("about-facts")
        .w_full()
        .max_w(WIDTH)
        .radius(k.radius.lg)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_weak)
        .child(fact(k, "Data", text(data.to_owned()).font(k.ty.mono).color(k.c.text_base).selectable(true)))
        .child(el().w_full().h(1.0).fill(k.c.border_weak))
        .child(fact(k, "Search", text(search.to_owned()).font(k.ty.ui).color(k.c.text_base)).key("about-search"))
        .child(el().w_full().h(1.0).fill(k.c.border_weak))
        // Shown whichever search is picked: snapshots recorded through Brave keep being served.
        .child(fact(k, "Search results by Brave Search API", brave).key("brave-attribution"))
        .child(el().w_full().h(1.0).fill(k.c.border_weak))
        // Mirage ships OpenAI's own definition of `web.run` (`mirage-core`'s `tools/openai/`,
        // with its NOTICE), which Apache-2.0 asks to be credited wherever it is distributed.
        .child(fact(k, "web.run tool definition © OpenAI, Apache-2.0", codex).key("openai-attribution"))
}

fn fact(k: &Kit, label: &str, value: El) -> El {
    row().w_full().items_center().justify_between().py(11.0).px(14.0).gap(12.0).child(text(label.to_owned()).font(k.ty.ui).color(k.c.text_muted)).child(value)
}

/// Mirage's home (`MIRAGE_HOME`, else `~/.mirage`), with the user's home folder shown as `~`.
/// A scene has no engine, so it shows the default.
fn data_folder(s: &State) -> String {
    let Some(home) = s.backend().map(|b| b.home().to_path_buf()) else {
        return "~/.mirage".into();
    };
    match std::env::home_dir().and_then(|h| home.strip_prefix(h).ok().map(|rest| rest.to_path_buf())) {
        Some(rest) => format!("~/{}", rest.display()),
        None => home.display().to_string(),
    }
}
