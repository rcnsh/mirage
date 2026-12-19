//! The reasoning-level choice the Run sheet, the judge and a chat's composer share: the model's own levels, in its
//! vendor's names, after `default`.

use mirage_chat::Client;
use mirage_eval::Routed;
use mirage_eval::judges::JudgeEngine;
use mirage_model::reasoning::{self, Levels, Reasoning};
use rune::{El, Tx, col};
use rune_kit::{Kit, SegmentedControl, Select, SelectOption, SelectState};

use crate::state::State;
use crate::ui;

/// `model`'s levels on what runs it: the list its client or provider gave, else mirage's table. A client's default
/// is its own, which the table doesn't know.
pub fn levels(s: &State, model: &str, engine: JudgeEngine) -> Option<Levels> {
    listed(s, model, engine).or_else(|| reasoning::unasked(model, engine != JudgeEngine::Api))
}

fn listed(s: &State, model: &str, engine: JudgeEngine) -> Option<Levels> {
    match Client::of(engine) {
        Some(client) => s.clients.models(client).and_then(|m| m.list.as_ref().ok()).and_then(|list| list.find(model)).and_then(|m| m.levels.clone()),
        None => s.models.providers().iter().filter_map(|p| p.list.as_ref().ok()).find_map(|list| list.find(model)).and_then(|m| m.levels.clone()),
    }
}

/// As [`levels`], for a run's model: a run reads an endpoint's route before its first call, so a model its id
/// names by its maker's spelling takes its levels as the run's probe merges them ([`reasoning::over_route`]),
/// with its maker's only where it is spoken to in its maker's API.
pub fn subject_levels(s: &State, routed: &Routed) -> Option<Levels> {
    match mirage_model::names::endpoint(&routed.model).and_then(|(_, id)| mirage_model::identify(id, None)) {
        Some(identity) => {
            let maker = routed.api.is_none_or(|api| api == identity.api()).then(|| identity.name());
            reasoning::over_route(listed(s, &routed.model, routed.engine), maker.as_deref())
        }
        None => levels(s, &routed.model, routed.engine),
    }
}

/// Why `picked` can't be asked of `model`, if it can't.
pub fn check(model: &str, picked: &Reasoning, levels: Option<&Levels>) -> Result<(), String> {
    reasoning::resolve_level(model, levels, picked).map(|_| ())
}

/// `default` and the model's levels, the one picked selected; `pick` gets the new choice. A model whose levels
/// mirage doesn't know offers `default` alone, with the reason.
pub fn control(k: &Kit, key: &str, model: &str, picked: &Reasoning, levels: Option<&Levels>, pick: impl Fn(&mut State, Reasoning) + Clone + 'static) -> El {
    let names: Vec<String> = std::iter::once(Reasoning::DEFAULT.to_owned()).chain(levels.into_iter().flat_map(|l| l.levels.iter().cloned())).collect();
    let selected = names.iter().position(|n| n == picked.as_str());
    let choices = names.clone();
    let mut segmented = SegmentedControl::new(&names, selected).label("Reasoning").width(None).on_pick(move |s: &mut State, i, _: &mut Tx| {
        if let Some(name) = choices.get(i) {
            pick(s, name.parse().unwrap_or_default());
        }
    });
    if let Some(default) = levels.and_then(|l| l.default.as_deref()) {
        segmented = segmented.help(0, format!("What the route gives it: {default}"));
    }
    let mut field = col().w_full().gap(4.0).child(segmented.build(k).key(key.to_owned()));
    if levels.is_none() {
        field = field.child(ui::faint(k, format!("mirage doesn't know {model}'s reasoning levels, so it runs at default.")).wrap().key(format!("{key}-line")));
    } else if let Err(why) = check(model, picked, levels) {
        field = field.child(ui::body(k, format!("{}.", ui::sentence(&why))).key(format!("{key}-line")));
    }
    field
}

/// The same choice as one compact select, for a bar with no room for [`control`]'s segments. A pick the model
/// can't have shows as invalid, with the reason as its help.
#[allow(clippy::too_many_arguments)] // One per part of the choice, as `control` takes them, plus the select's open state.
pub fn select(
    k: &Kit,
    layer: &mut Vec<El>,
    key: &str,
    model: &str,
    picked: &Reasoning,
    levels: Option<&Levels>,
    state: &SelectState,
    access: fn(&mut State) -> &mut SelectState,
    pick: fn(&mut State, Reasoning),
) -> El {
    let default = match levels.and_then(|l| l.default.as_deref()) {
        Some(level) => format!("default reasoning ({level})"),
        None => "default reasoning".to_owned(),
    };
    let options = std::iter::once(SelectOption::new(Reasoning::DEFAULT, default))
        .chain(levels.into_iter().flat_map(|l| l.levels.iter().map(|level| SelectOption::new(level.clone(), format!("{level} reasoning")))));
    let help = match (levels, check(model, picked, levels)) {
        (_, Err(why)) => ui::sentence(&why),
        (None, Ok(())) => format!("mirage doesn't know {model}'s reasoning levels, so it runs at default."),
        (Some(_), Ok(())) => format!("How hard {model} thinks over this turn, in its own levels."),
    };
    Select::options(key.to_owned(), options)
        .label("Reasoning")
        .current(Some(picked.as_str()))
        .invalid(check(model, picked, levels).is_err())
        .help(help)
        .open_state(state, access)
        .on_choose(move |s: &mut State, id: &str, _: &mut Tx| pick(s, id.parse().unwrap_or_default()))
        .build(k, layer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_is_checked_against_the_models_own() {
        let opus = reasoning::table("opus-5-5");
        assert!(check("opus-5-5", &"xhigh".parse().unwrap(), opus.as_ref()).is_ok());
        assert!(check("gpt-6-luna", &"none".parse().unwrap(), reasoning::table("gpt-6-luna").as_ref()).is_err());
        assert!(check("localhost:8080/qwen3", &Reasoning::Default, None).is_ok());
        assert!(check("localhost:8080/qwen3", &"high".parse().unwrap(), None).unwrap_err().contains("only run at default"));
    }
}
