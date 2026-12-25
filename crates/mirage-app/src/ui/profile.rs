//! The Tools field the Run sheet and New chat share: which profile's web tools a model on its API gets.

use rune::{El, Tx, col, row};
use rune_kit::Kit;

use mirage_eval::Routed;
use mirage_eval::settle::Read;
use mirage_model::Profile;

use crate::state::State;
use crate::theme::space;
use crate::ui;
use crate::ui::choice::{self, Choice};

/// What each model in `on_api` gets with `picked`, or why one can't have it, before its route is read: a run
/// and a new chat both read an endpoint's route before their first turn.
pub fn line(picked: Option<Profile>, on_api: &[Routed]) -> Result<String, String> {
    let mut parts = Vec::new();
    for model in on_api {
        let Ok(tools) = model.settle(picked, Read::Ahead) else {
            return Err(model.native_unavailable().unwrap_or_default());
        };
        parts.push(format!("{model}: {}", tools.profile.unwrap_or_default().tools_of(&model.model)));
    }
    Ok(parts.join("; "))
}

/// Native is greyed out, with the reason, while a model in `on_api` has none; `on_api` empty (every model runs
/// through a client, which brings its own tools) greys out the whole control.
pub fn field(k: &Kit, key: &str, picked: Option<Profile>, on_api: &[Routed], lens: fn(&mut State) -> &mut Option<Profile>) -> El {
    let unavailable = on_api.iter().find_map(|m| m.native_unavailable());
    let mut control = choice::segmented(picked).label("Tools").fit().on_pick(move |s: &mut State, i, _: &mut Tx| {
        *lens(s) = Choice::at(i);
    });
    if let Some(why) = &unavailable {
        let native = Some(Profile::Native).index();
        control = control.segment_state(native, rune_kit::State::Disabled).help(native, ui::sentence(why));
    }
    let note = if on_api.is_empty() {
        ui::faint(k, "A client gives its model its own tools.").wrap()
    } else {
        match line(picked, on_api) {
            Ok(line) => ui::faint(k, line).wrap(),
            Err(why) => ui::body(k, format!("{}.", ui::sentence(&why))),
        }
    };
    let control = control.aria_disabled(on_api.is_empty()).build(k).key(key.to_owned());
    col().w_full().gap(space::XS).child(row().child(control)).child(note.key(format!("{key}-line")))
}
