//! The model picker: every place that takes a model (a new chat, the judge in Settings, the Run
//! sheet's models and judge) picks it from the models the credentials can use, with "Custom
//! slug…" to type any name `mirage run -m` takes. One list, fetched for all of them, lives in
//! [`Models`]; each picker keeps its own [`ModelChoice`].

use rune::{El, TextEdit, Tx, col, row};
use rune_kit::{Button, ButtonVariant, Kit, Select, SelectAppearance, SelectOption, SelectState, TextInput};

use crate::state::State;
use crate::ui;

/// The models the engines' credentials can use, shared by every picker.
#[derive(Default)]
pub struct Models {
    /// The list and where it came from; `None` until it loads.
    pub list: Option<Result<(mirage_model::ModelList, String), String>>,
    pub loading: bool,
    /// Counts fetches, so only the latest one's answer lands.
    pub generation: u64,
    /// Stands in for the select state of a picker whose choice is gone (a Run sheet row
    /// removed while its menu closes), so a late event has somewhere harmless to land.
    pub spare: SelectState,
}

/// One picker's model: the one picked, or the slug being typed.
#[derive(Clone, Debug, Default)]
pub struct ModelChoice {
    /// The picked model, in the form `mirage run -m` takes (`sonnet-5-5`).
    pub model: String,
    pub pick: SelectState,
    /// The slug being typed once "Custom slug…" is picked; `None` shows the list.
    pub custom: Option<TextEdit>,
    /// The list shows the older models, not one row standing for them.
    pub older: bool,
}

impl ModelChoice {
    pub fn new(model: impl Into<String>) -> ModelChoice {
        ModelChoice { model: model.into(), ..ModelChoice::default() }
    }

    /// The model it names now: the slug being typed, else the one picked.
    pub fn slug(&self) -> &str {
        match &self.custom {
            Some(edit) => edit.text.trim(),
            None => self.model.trim(),
        }
    }
}

/// Fetches the list. A fetch started before another (a key saved meanwhile, a screen opened
/// again) is dropped when it lands.
pub fn load(s: &mut State) {
    s.models.generation += 1;
    let mine = s.models.generation;
    s.models.loading = true;
    s.net(
        |b| b.models(),
        move |s, _, r| {
            if s.models.generation != mine {
                return;
            }
            s.models.loading = false;
            s.models.list = Some(r);
        },
    );
}

/// Fetches the list unless it's there or on its way; a failed one is tried again.
pub fn ensure(s: &mut State) {
    if !s.models.loading && !matches!(s.models.list, Some(Ok(_))) {
        load(s);
    }
}

/// The credentials changed: the list they gave is forgotten and fetched again.
pub fn reload(s: &mut State) {
    s.models.list = None;
    s.models.loading = false;
    load(s);
}

/// The option that swaps the list for a text field.
const CUSTOM: &str = "+custom";
/// The option that shows the older models in place (a select has no submenu).
const OLDER: &str = "+older";

/// "Claude Sonnet 5.5" reads as "Sonnet 5.5" in a list that holds only Claude models.
fn model_label(m: &mirage_model::ModelInfo) -> String {
    m.label().strip_prefix("Claude ").unwrap_or(m.label()).to_owned()
}

/// The list, when it has loaded and holds something.
fn loaded(s: &State) -> Option<&mirage_model::ModelList> {
    match &s.models.list {
        Some(Ok((list, _))) if !list.is_empty() => Some(list),
        _ => None,
    }
}

/// The newest model of each family not already in `taken`, for a new row of a list of models.
pub fn next_model(s: &State, taken: &[ModelChoice]) -> Option<String> {
    let list = loaded(s)?;
    list.latest.iter().map(|m| m.short().to_owned()).find(|m| !taken.iter().any(|c| list.find(c.slug()).map_or(c.slug(), |f| f.short()) == m))
}

/// A picker keyed `key` and named `label` for a screen reader ("Model", "Judge model": two
/// pickers on one form must not sound alike): a select of the models from the credentials (the newest of each family,
/// one row for the older ones, then "Custom slug…"), or once that's picked, a text field with
/// List to go back. While the list loads or when it can't, the select holds the current model
/// and "Custom slug…", so a model can always be given. `lens` finds the choice in the state
/// (`None` once it's gone); `changed` runs when a model is picked (or List goes back with one
/// typed), and `submit` when Return is pressed in the field, as the form's other fields do.
#[allow(clippy::too_many_arguments)]
pub fn picker<L>(s: &State, k: &Kit, layer: &mut Vec<El>, key: &str, label: &str, choice: &ModelChoice, lens: L, changed: fn(&mut State), submit: fn(&mut State)) -> El
where
    L: for<'a> Fn(&'a mut State) -> Option<&'a mut ModelChoice> + Clone + 'static,
{
    let list = loaded(s);
    if let Some(edit) = &choice.custom {
        let to_list = lens.clone();
        let back = list.map(|_| {
            Button::new("List")
                .variant(ButtonVariant::Ghost)
                .control_size(rune_kit::ControlSize::Small)
                .help("Pick from the models your credentials can use")
                .on_press(move |s: &mut State| {
                    if let Some(c) = to_list(s)
                        && let Some(edit) = c.custom.take()
                    {
                        let typed = edit.text.trim();
                        if !typed.is_empty() {
                            c.model = typed.to_owned();
                        }
                    }
                    changed(s);
                })
                .build(k)
                .key(format!("{key}-list"))
        });
        let edit_lens = lens.clone();
        let mut field = row().w_full().gap(6.0).items_center().child(
            TextInput::new(edit)
                .label(format!("{label} slug"))
                .placeholder("Model slug, such as sonnet-5-5")
                .width(None)
                .on_edit_opt(rune::edit_access_opt(move |s: &mut State| edit_lens(s).and_then(|c| c.custom.as_mut())))
                .on_submit(move |s: &mut State, _: &mut Tx| submit(s))
                .build(k)
                .key(key.to_owned())
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );
        if let Some(back) = back {
            field = field.child(back);
        }
        return field;
    }
    let mut options: Vec<SelectOption> = Vec::new();
    let current = choice.model.trim();
    let mut current_id = current.to_owned();
    match list {
        Some(list) => {
            options.extend(list.latest.iter().map(|m| SelectOption::new(m.short(), model_label(m)).group("Latest")));
            let found = list.find(current);
            // An older model that is picked shows the older ones, so the picked row is in the list.
            if choice.older || found.is_some_and(|m| list.older.contains(m)) {
                options.extend(list.older.iter().map(|m| SelectOption::new(m.short(), model_label(m)).group("Older")));
            } else if !list.older.is_empty() {
                options.push(SelectOption::new(OLDER, format!("{} older models…", list.older.len())).group("Latest"));
            }
            match found {
                Some(m) => current_id = m.short().to_owned(),
                None if !current.is_empty() => options.push(SelectOption::new(current, current).group("Custom")),
                None => {}
            }
        }
        None if !current.is_empty() => options.push(SelectOption::new(current, current).group("Custom")),
        None => {}
    }
    options.push(SelectOption::new(CUSTOM, "Custom slug…").group("Custom"));
    let pick = lens.clone();
    let choose = lens;
    Select::options(key.to_owned(), options)
        .placeholder("Model")
        .label(label)
        .current(Some(&current_id))
        .open_state(&choice.pick, move |s: &mut State| {
            if pick(s).is_none() {
                return &mut s.models.spare;
            }
            &mut pick(s).expect("checked above").pick
        })
        .on_choose(move |s: &mut State, v: &str, _: &mut Tx| {
            let Some(c) = choose(s) else { return };
            if v == CUSTOM {
                c.custom = Some(TextEdit::new(&c.model));
            } else if v == OLDER {
                c.older = true;
                c.pick.open();
            } else {
                c.model = v.to_owned();
                changed(s);
            }
        })
        .appearance(SelectAppearance::Field)
        // Tall enough for each family's newest, the older row and "Custom slug…" without scrolling.
        .max_height(360.0)
        .fill()
        .build(k, layer)
}

/// The line under a picker: where the list came from, that it's loading, or why it couldn't
/// load. `typing`: a slug is being typed, so the line says what form it takes.
pub fn note(s: &State, k: &Kit, typing: bool) -> El {
    let text = match (&s.models.list, s.models.loading) {
        (Some(Err(e)), _) if typing => format!("Couldn't list models ({}). Type a slug.", ui::clip(e, 80)),
        (Some(Err(e)), _) => format!("Couldn't list models ({})", ui::clip(e, 80)),
        (None, true) => "Loading models…".to_owned(),
        _ if typing => "Custom slug, as mirage run -m takes it".to_owned(),
        (Some(Ok((list, source))), _) => format!("{} models from {source}", list.len()),
        (None, false) => return rune::el(),
    };
    ui::faint(k, text).wrap()
}

/// A picker with its note under it, as a form field shows one.
#[allow(clippy::too_many_arguments)]
pub fn field<L>(s: &State, k: &Kit, layer: &mut Vec<El>, key: &str, label: &str, choice: &ModelChoice, lens: L, changed: fn(&mut State), submit: fn(&mut State)) -> El
where
    L: for<'a> Fn(&'a mut State) -> Option<&'a mut ModelChoice> + Clone + 'static,
{
    col().w_full().gap(4.0).child(picker(s, k, layer, key, label, choice, lens, changed, submit)).child(note(s, k, choice.custom.is_some()))
}

/// For `changed` when picking needs nothing more.
pub fn nothing(_: &mut State) {}
