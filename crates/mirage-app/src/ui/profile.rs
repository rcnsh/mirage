//! The Tools field the Run sheet and New chat share: which profile's web tools a model on its API gets.

use rune::{El, Tx, col};
use rune_kit::Kit;

use mirage_model::Profile;
use mirage_model::names::resolve;

use crate::state::State;
use crate::theme::space;
use crate::ui;
use crate::ui::choice::{self, Choice, ProfilePick};

/// What each model in `on_api` gets with `picked`, or why one can't have it.
pub fn line(picked: ProfilePick, on_api: &[String]) -> Result<String, String> {
    let mut parts = Vec::new();
    for model in on_api {
        let settled = Profile::settle(picked.profile(), model)?;
        let provider = resolve(model).map_err(|e| e.to_string())?.0;
        parts.push(format!("{model}: {}", settled.profile.tools(provider)));
    }
    Ok(parts.join("; "))
}

/// Native is greyed out, with the reason, while a model in `on_api` has none; `on_api` empty (every model runs
/// through a client, which brings its own tools) greys out the whole control.
pub fn field(k: &Kit, key: &str, picked: ProfilePick, on_api: &[String], lens: fn(&mut State) -> &mut ProfilePick) -> El {
    let unavailable = on_api.iter().find_map(|m| Profile::native_unavailable(m));
    let mut control = choice::segmented(picked).label("Tools").width(None).on_pick(move |s: &mut State, i, _: &mut Tx| {
        let pick = ProfilePick::at(i);
        *lens(s) = pick;
    });
    if let Some(why) = &unavailable {
        control = control.segment_state(ProfilePick::Native.index(), rune_kit::State::Disabled).help(ProfilePick::Native.index(), ui::sentence(why));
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
    col().w_full().gap(space::S).child(control).child(note.key(format!("{key}-line")))
}
