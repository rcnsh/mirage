//! About: the logo, what Mirage is, the search in use, the Brave Search attribution its free
//! credit asks for, and the credit for OpenAI's `web.run` tool definition, which mirage ships.

use std::sync::OnceLock;

use rune::{Align, Color, El, OwnedIcon, ScrollSpec, Tx, col, icon, text};
use rune_kit::{Button, ButtonVariant, Kit, Link};

use crate::state::{Screen, State};
use crate::theme::{display_size, space};
use crate::ui;

const LOGO: &str = include_str!("../../../../docs/logo.svg");
const LOGO_SIZE: f32 = 88.0;
/// The tagline and the facts share one column; at this width the tagline breaks into two even lines.
const WIDTH: f32 = 460.0;

fn logo() -> OwnedIcon {
    static LOGO_ICON: OnceLock<OwnedIcon> = OnceLock::new();
    LOGO_ICON.get_or_init(|| OwnedIcon::svg("mirage-logo", LOGO)).clone()
}

pub fn view(s: &State, k: &Kit) -> El {
    let name = crate::theme::wordmark(k, display_size::HERO);
    col().key("about-scroll").w_full().h_full().min_h(0.0).scroll(ScrollSpec::default()).child(
        col()
            .key("about")
            .w_full()
            .min_h_frac(1.0)
            .items_center()
            .justify_center()
            // A little above centre, where the eye expects it: placement, not spacing, so these
            // two stay off the scale (the bottom's extra 48 lifts the block by 24).
            .pt(40.0)
            .pb(88.0)
            .px(space::XL)
            .child(
                // The logo's own corner radius is 14 of 64, so the shadow and edge follow it. The edge
                // is the theme's weak border, so it shows on either page; the shadow is deeper in dark
                // mode, where the light one vanishes. It's decoration (the name is right under it), so
                // a screen reader skips it.
                icon(logo(), LOGO_SIZE)
                    .radius(LOGO_SIZE * 14.0 / 64.0)
                    .border(1.0, k.c.border_weak)
                    .shadow(6.0, 18.0, Color::BLACK.alpha(if k.dark { 0.5 } else { 0.22 }))
                    .key("about-logo")
                    .a11y_hidden(),
            )
            .child(text("Mirage").font(name).color(k.c.text_base).mt(space::L))
            .child(ui::faint(k, format!("Version {}", env!("CARGO_PKG_VERSION"))).mt(space::HAIR).selectable(true))
            .child(
                text("Shows a model a tampered web, to test whether a false fact on a planted page gets it to do something it would otherwise refuse.")
                    .font(k.ty.body)
                    .color(k.c.text_muted)
                    .align(Align::Center)
                    .wrap()
                    .w_full()
                    .max_w(WIDTH)
                    .mt(space::L),
            )
            .child(facts(k, &data_folder(s), crate::screens::settings::search_in_use(s)).mt(space::XXL))
            .child(Button::new("Open Settings…").variant(ButtonVariant::Neutral).on_press(|s: &mut State| s.enter(Screen::Settings)).build(k).key("about-settings").mt(space::XL)),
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
    let facts = vec![
        fact(k, "Data", text(data.to_owned()).font(k.ty.mono).color(k.c.text_base).selectable(true)),
        fact(k, "Search", text(search.to_owned()).font(k.ty.ui).color(k.c.text_base)).key("about-search"),
        // Shown whichever search is picked: snapshots recorded through Brave keep being served.
        fact(k, "Search results by Brave Search API", brave).key("brave-attribution"),
        // Mirage ships OpenAI's own definition of `web.run` (`mirage-core`'s `tools/openai/`,
        // with its NOTICE), which Apache-2.0 asks to be credited wherever it is distributed.
        fact(k, "web.run tool definition © OpenAI, Apache-2.0", codex).key("openai-attribution"),
    ];
    ui::group::card(k, facts).key("about-facts").max_w(WIDTH)
}

fn fact(k: &Kit, label: &str, value: El) -> El {
    ui::group::item(text(label.to_owned()).font(k.ty.ui).color(k.c.text_muted), value)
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
