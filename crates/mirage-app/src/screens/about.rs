//! About: the logo, what Mirage is, the search in use, the Brave Search attribution its free
//! credit asks for, and the credit for OpenAI's `web.run` tool definition, which mirage ships.

use std::sync::OnceLock;

use rune::{El, OwnedIcon, ScrollSpec, TextStyle, Tx, col, icon, row, text};
use rune_kit::{Kit, Link};

use crate::state::{Screen, State};
use crate::theme::{display_size, space};
use crate::ui;

const LOGO: &str = include_str!("../../../../docs/logo.svg");
const LOGO_SIZE: f32 = 64.0;
/// At this width the tagline breaks into two even lines.
const WIDTH: f32 = 460.0;
const FACT_HEIGHT: f32 = 36.0;

fn logo() -> OwnedIcon {
    static LOGO_ICON: OnceLock<OwnedIcon> = OnceLock::new();
    LOGO_ICON.get_or_init(|| OwnedIcon::svg("mirage-logo", LOGO)).clone()
}

pub fn view(s: &State, k: &Kit) -> El {
    let size = display_size::HERO;
    let name = TextStyle { line_height: 44.0, tracking: -0.02 * size, ..crate::theme::wordmark(k, size) };
    let lockup = row()
        .gap(18.0)
        .items_center()
        // Decoration (the name is beside it), so a screen reader skips it.
        .child(icon(logo(), LOGO_SIZE).key("about-logo").a11y_hidden())
        .child(col().child(text("mirage").font(name).color(k.c.text_base)).child(ui::fact(k, format!("Version {}", env!("CARGO_PKG_VERSION"))).selectable(true)));
    let about = text("Shows a model a tampered web, to test whether a false fact on a planted page gets it to do something it would otherwise refuse.").font(k.ty.body).color(k.c.text_muted).wrap();
    let settings = ui::button::command(ui::button::Look::Secondary, "Open Settings…", s, k, &crate::commands::Command::Go(Screen::Settings)).build(k).key("about-settings");
    let block = col().w_full().max_w(WIDTH).child(lockup).child(about.py(20.0)).child(facts(k, &data_folder(s), crate::screens::settings::search_in_use(s))).child(row().pt(18.0).child(settings));
    // A little above centre, where the eye expects it: placement, not spacing, so the bottom's
    // extra 48 stays off the scale.
    col()
        .key("about-scroll")
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(col().key("about").w_full().min_h_frac(1.0).items_center().justify_center().pt(space::XL).pb(72.0).px(space::XXL).child(block))
}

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
        // Mirage ships OpenAI's own definition of `web.run` (`mirage-core`'s `tools/openai/vendor/`,
        // with its NOTICE), which Apache-2.0 asks to be credited wherever it is distributed.
        fact(k, "web.run tool definition © OpenAI, Apache-2.0", codex).key("openai-attribution"),
    ];
    col().key("about-facts").w_full().border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak).children(facts)
}

fn fact(k: &Kit, label: &str, value: El) -> El {
    let label = text(label.to_owned()).font(k.ty.ui).color(k.c.text_muted).wrap().grow(1.0).shrink().w(0.0);
    row().w_full().min_h(FACT_HEIGHT).gap(space::S).items_center().border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak).child(label).child(value)
}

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
