//! The model picker: every place that takes a model (a new chat, the judge in Settings, the Run
//! sheet's models and judge) picks it from the models the credentials can use, with "Custom
//! slug…" to type any name `mirage run -m` takes. One list, fetched for all of them, lives in
//! [`Models`]; each picker keeps its own [`ModelChoice`].
//!
//! The list is each provider's own ([`ProviderModels`]), one group per provider headed by where
//! it came from. A provider with no list (no credentials, or its API didn't answer) keeps its
//! group, saying why, so one provider's failure never hides the other's models.
//!
//! Which lists a picker shows is its [`Offer`]. A model mirage calls itself (a run, the judge, a
//! direct chat) is picked from every provider's API list. A chat a client runs is picked from
//! what that client says it offers (Claude Code's own list, Codex's own catalogue: [`ClientList`]),
//! since the client's turn runs on the client's sign-in, and the models an API lists for mirage's
//! credentials aren't the ones that sign-in can use: mirage may hold no key at all. A client's
//! list is asked for on its own ([`load_client`]), and [`fit`] keeps a choice on the lists of
//! whatever its picker offers now.

use mirage_model::{ModelInfo, ModelList, Provider, names};
use rune::{El, TextEdit, Tx, col, row};
use rune_kit::{Button, ButtonVariant, Kit, Select, SelectAppearance, SelectOption, SelectState, TextInput};

use crate::backend::{ChatClient, NoList, ProviderModels};
use crate::state::State;
use crate::theme::space;
use crate::ui;

/// Whose models a picker offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Offer {
    /// Every provider's, from its API: a model mirage calls itself.
    #[default]
    Apis,
    /// The ones a client offers, from the client itself: a chat that client runs.
    Client(ChatClient),
}

impl Offer {
    pub const CLAUDE_CODE: Offer = Offer::Client(ChatClient::ClaudeCode);
    pub const CODEX: Offer = Offer::Client(ChatClient::Codex);

    /// The client whose models these are, when it isn't mirage calling an API.
    fn client(self) -> Option<ChatClient> {
        match self {
            Offer::Apis => None,
            Offer::Client(client) => Some(client),
        }
    }

    /// The one provider whose models the client runs.
    fn provider(self) -> Option<Provider> {
        self.client().map(ChatClient::provider)
    }

    /// A slug to type, as an example.
    fn example(self) -> &'static str {
        match self.provider() {
            None => "sonnet-5-5 or gpt-6-luna",
            Some(Provider::Anthropic) => "sonnet-5-5",
            Some(Provider::OpenAi) => "gpt-6-luna",
        }
    }
}

/// A client's own list of the models it offers.
#[derive(Default)]
pub struct ClientList {
    /// The list, or why the client gave none; `None` until it has answered once.
    pub list: Option<ProviderModels>,
    /// The client is being asked.
    pub loading: bool,
    /// It was asked again while being asked: the list on its way may be from before whatever
    /// prompted that (the login shell's environment arriving), so it is asked once more when
    /// that list lands.
    pub again: bool,
}

impl ClientList {
    /// Whether the client was asked and listed nothing (it isn't installed, or it failed).
    pub fn failed(&self) -> bool {
        self.list.as_ref().is_some_and(|p| p.list.is_err())
    }
}

/// The models the engines' credentials can use, shared by every picker.
#[derive(Default)]
pub struct Models {
    /// Each provider's list and where it came from, or why it has none; `None` until it loads,
    /// and an error when the engine couldn't be asked at all.
    pub list: Option<Result<Vec<ProviderModels>, String>>,
    pub loading: bool,
    /// What Claude Code and Codex each offer. A client's list is fetched apart from `list` and
    /// lands on its own, so a slow client holds up no other list.
    pub claude_code: ClientList,
    pub codex: ClientList,
    /// Counts fetches, so only the latest one's answer lands.
    pub generation: u64,
    /// Stands in for the select state of a picker whose choice is gone (a Run sheet row
    /// removed while its menu closes), so a late event has somewhere harmless to land.
    pub spare: SelectState,
}

impl Models {
    /// Each provider's answer, once there is one.
    pub fn providers(&self) -> &[ProviderModels] {
        match &self.list {
            Some(Ok(providers)) => providers,
            _ => &[],
        }
    }

    /// The lists `offer` shows, each with models or the reason it has none.
    fn offered(&self, offer: Offer) -> Vec<&ProviderModels> {
        match offer {
            Offer::Apis => self.providers().iter().collect(),
            Offer::Client(client) => self.client(client).list.iter().chain(self.also_runs(client)).collect(),
        }
    }

    /// The API list whose models `client` runs beside the ones it lists itself, when that list
    /// has any. A Claude model's id is one Claude Code can be given whoever lists it, and where
    /// its environment gives it an API key or an endpoint, Claude Code's own list is only what
    /// its aliases name, so Anthropic's API list adds the rest. Only a list with models: an API
    /// mirage has no credentials for says nothing about a client that signs in for itself. Codex
    /// gets none: its sign-in runs what Codex lists, which an API key's list doesn't say.
    fn also_runs(&self, client: ChatClient) -> Option<&ProviderModels> {
        let anthropic = self.providers().iter().find(|p| p.provider == Provider::Anthropic && p.list.as_ref().is_ok_and(|list| !list.is_empty()));
        anthropic.filter(|_| client == ChatClient::ClaudeCode)
    }

    /// The models of [`also_runs`](Self::also_runs)' list that `client`'s own list lacks, under
    /// the list they came from: what a picker adds below the client's own.
    fn more(&self, client: ChatClient) -> Option<(&ProviderModels, Vec<&ModelInfo>)> {
        let api = self.also_runs(client)?;
        let own = self.client(client).list.as_ref().and_then(|p| p.list.as_ref().ok());
        let more: Vec<&ModelInfo> = api.list.as_ref().ok()?.iter().filter(|m| own.is_none_or(|own| !own.iter().any(|listed| listed.id == m.id))).collect();
        (!more.is_empty()).then_some((api, more))
    }

    /// `client`'s own list.
    pub fn client(&self, client: ChatClient) -> &ClientList {
        match client {
            ChatClient::ClaudeCode => &self.claude_code,
            ChatClient::Codex => &self.codex,
        }
    }

    fn client_mut(&mut self, client: ChatClient) -> &mut ClientList {
        match client {
            ChatClient::ClaudeCode => &mut self.claude_code,
            ChatClient::Codex => &mut self.codex,
        }
    }

    /// Each list `offer` shows that has models, with them.
    fn lists(&self, offer: Offer) -> impl Iterator<Item = (&ProviderModels, &ModelList)> {
        self.offered(offer).into_iter().filter_map(|p| p.list.as_ref().ok().filter(|list| !list.is_empty()).map(|list| (p, list)))
    }

    /// The model `name` names among the ones mirage calls, in any form mirage takes, whichever
    /// provider's API lists it.
    pub fn find(&self, name: &str) -> Option<&ModelInfo> {
        self.find_in(Offer::Apis, name)
    }

    /// The model `name` names among the ones `offer` shows.
    pub fn find_in(&self, offer: Offer, name: &str) -> Option<&ModelInfo> {
        self.lists(offer).find_map(|(_, list)| list.find(name))
    }

    /// Whether asking again could give more: the engine couldn't be asked, or a provider's API
    /// didn't answer. A provider with no credentials isn't one: asking again says the same until
    /// the engine has credentials for it, which [`outdated`](Self::outdated) sees.
    pub fn failed(&self) -> bool {
        match &self.list {
            Some(Err(_)) => true,
            Some(Ok(providers)) => providers.iter().any(|p| matches!(p.list, Err(NoList::Failed(_)))),
            None => false,
        }
    }

    /// Whether the list says something else about a provider's credentials than the engine
    /// does now, `uncredentialed` being the providers it can't call
    /// (`Backend::uncredentialed`). A list is as old as the credentials it was fetched with, and
    /// those change under it: the keys are read after the window opens (the login shell, a
    /// Keychain prompt), so the first list may say a provider has none when the engine goes on to
    /// read its key.
    pub fn outdated(&self, uncredentialed: &[Provider]) -> bool {
        self.providers().iter().any(|p| matches!(p.list, Err(NoList::NoCredentials(_))) != uncredentialed.contains(&p.provider))
    }
}

/// One picker's model: the one picked, or the slug being typed.
#[derive(Clone, Debug, Default)]
pub struct ModelChoice {
    /// The picked model, in the form `mirage run -m` takes (`sonnet-5-5`, `gpt-6-luna`).
    pub model: String,
    pub pick: SelectState,
    /// The slug being typed once "Custom slug…" is picked; `None` shows the list.
    pub custom: Option<TextEdit>,
    /// The list shows each provider's older models, not one row standing for them.
    pub older: bool,
    /// The person typed `model` and went back to the list with it, so no list need have it.
    pub typed: bool,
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

/// Fetches each provider's list. A fetch started before another (a key saved meanwhile, a screen
/// opened again) is dropped when it lands.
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
            crate::screens::chat::models_landed(s);
        },
    );
}

/// Asks `client` for its models, one asking at a time: each runs the client's program, which
/// one that hangs holds for its whole wait. Asked while it is being asked, it is asked once more
/// when that list lands, since that list may be from before the reason for asking again (the
/// environment its turns start from is the login shell's, which arrives after the window). A
/// client is asked where its list shows (the Chat screen, a new chat on it) and by nothing else,
/// so the providers' lists failing, a key changing or another screen's picker never starts it.
pub fn load_client(s: &mut State, client: ChatClient) {
    if s.bridge.is_none() {
        return;
    }
    let asked = s.models.client_mut(client);
    if asked.loading {
        asked.again = true;
        return;
    }
    asked.loading = true;
    s.net(
        move |b| b.client_models(client),
        move |s, _, r| {
            let landed = r.unwrap_or_else(|e| ProviderModels::of(client, Err(NoList::Failed(e))));
            let again = s.models.client(client).again;
            *s.models.client_mut(client) = ClientList { list: Some(landed), loading: false, again: false };
            crate::screens::chat::models_landed(s);
            if again {
                load_client(s, client);
            }
        },
    );
}

/// Puts a choice on `offer`'s lists when the model it holds can't be one of theirs, as when the
/// engine a chat runs changes: it becomes the first model offered. It changes nothing a second
/// time, so it runs whenever the engine or a list does.
///
/// What stays: a slug being typed; a model the lists have; a model the person typed and went
/// back to the list with, where the engine runs its provider (a model Codex hides is still one
/// it runs); a model whose provider's list hasn't answered, since a list that failed says
/// nothing of what it would have held; and any model while there is nothing to offer in its
/// place. A model of a provider the engine doesn't run always goes, typed or not: the dialog
/// would otherwise hold a pair Start refuses, with nothing on it to say so.
pub fn fit(models: &Models, offer: Offer, choice: &mut ModelChoice) {
    let model = choice.model.trim();
    if choice.custom.is_some() || models.find_in(offer, model).is_some() {
        return;
    }
    let provider = names::resolve(model).ok().map(|(provider, _)| provider);
    if offer.provider().is_none_or(|runs| Some(runs) == provider) {
        let answered = models.offered(offer).into_iter().any(|p| Some(p.provider) == provider && p.list.is_ok());
        if choice.typed || !answered {
            return;
        }
    }
    if let Some(first) = models.lists(offer).flat_map(|(_, list)| &list.latest).map(slug_of).next() {
        (choice.model, choice.older, choice.typed) = (first, false, false);
    }
}

/// Fetches the list unless it's there or on its way; one that failed is tried again.
pub fn ensure(s: &mut State) {
    if !s.models.loading && (s.models.list.is_none() || s.models.failed()) {
        load(s);
    }
}

/// Fetches the list again when it no longer says what the engine does about a provider's
/// credentials ([`Models::outdated`]), unless a fetch is on its way, which is looked at when it
/// lands. The list shown stays until the new one arrives. Asking the engine is a read of what
/// it holds, so this runs on every tick, whatever screen shows: the Run sheet refuses a model by
/// the list, and no fetch is made while nothing changed.
pub fn follow_credentials(s: &mut State) {
    if s.models.loading {
        return;
    }
    let Some(uncredentialed) = s.backend().map(|b| b.uncredentialed().into_iter().map(|(provider, _)| provider).collect::<Vec<_>>()) else { return };
    if s.models.outdated(&uncredentialed) {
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
/// The option that shows the older models in place (a select has no submenu), one per provider
/// (`+older:openai`).
const OLDER: &str = "+older:";
/// A provider's row when it has no models to pick: never chosen, it says why (`+none:openai`).
const NONE: &str = "+none:";

/// The name mirage writes for a listed model, as `mirage run -m` takes it: `sonnet-5-5` for
/// Anthropic's `claude-sonnet-5-5`, `gpt-6-luna` as it is. Shortened only when the short name
/// reads back as the same model ([`names::short`]), so a model another provider's name would
/// claim (an OpenAI-compatible upstream's `llama-3`) keeps its provider: `openai/llama-3`.
pub fn slug_of(m: &ModelInfo) -> String {
    names::short(&format!("{}/{}", m.provider.as_str(), m.id)).to_owned()
}

/// A model's name in its provider's group: "Claude Sonnet 5.5" reads as "Sonnet 5.5" under
/// Anthropic's heading, and every other name as its provider gives it.
fn model_label(m: &ModelInfo) -> String {
    match m.provider {
        // A model its list gives no name is shown as mirage writes it: `opus-5-5`.
        Provider::Anthropic if m.display_name.trim().is_empty() => m.short().to_owned(),
        Provider::Anthropic => m.label().strip_prefix("Claude ").unwrap_or(m.label()).to_owned(),
        Provider::OpenAi => m.label().to_owned(),
    }
}

/// The newest model of each family not already in `taken`, for a new row of a list of models:
/// each provider's in turn, so a list that holds every Claude family gets a GPT model next.
pub fn next_model(models: &Models, taken: &[ModelChoice]) -> Option<String> {
    let taken: Vec<String> = taken.iter().map(|c| names::inspect_name(c.slug())).collect();
    models.lists(Offer::Apis).flat_map(|(_, list)| &list.latest).map(slug_of).find(|m| !taken.contains(&names::inspect_name(m)))
}

/// A picker keyed `key` and named `label` for a screen reader ("Model", "Judge model": two
/// pickers on one form must not sound alike): a select of the models `offer` shows (each list
/// under where it came from: the newest of each family, one row for the older ones; then "Custom
/// slug…"), or once that's picked, a text field with List to go back. While
/// the list loads or when it can't, the select holds the current model and "Custom slug…", so a
/// model can always be given. `lens` finds the choice in the state (`None` once it's gone);
/// `changed` runs when a model is picked (or List goes back with one typed), and `submit` when
/// Return is pressed in the field, as the form's other fields do.
#[allow(clippy::too_many_arguments)]
pub fn picker<L>(s: &State, k: &Kit, layer: &mut Vec<El>, key: &str, label: &str, choice: &ModelChoice, offer: Offer, lens: L, changed: fn(&mut State), submit: fn(&mut State)) -> El
where
    L: for<'a> Fn(&'a mut State) -> Option<&'a mut ModelChoice> + Clone + 'static,
{
    if let Some(edit) = &choice.custom {
        let to_list = lens.clone();
        let back = s.models.lists(offer).next().map(|_| {
            Button::new("List")
                .variant(ButtonVariant::Ghost)
                .help(match offer.client() {
                    Some(client) => format!("Pick from the models {} runs", client.label()),
                    None => "Pick from the models your credentials can use".to_owned(),
                })
                .on_press(move |s: &mut State| {
                    if let Some(c) = to_list(s)
                        && let Some(edit) = c.custom.take()
                    {
                        let typed = edit.text.trim();
                        if !typed.is_empty() {
                            c.typed |= typed != c.model.trim();
                            c.model = typed.to_owned();
                        }
                    }
                    changed(s);
                })
                .build(k)
                .key(format!("{key}-list"))
        });
        let mut field = row().w_full().gap(space::S).items_center().child(
            TextInput::new(edit)
                .label(format!("{label} slug"))
                .placeholder(format!("Model slug, such as {}", offer.example()))
                .width(None)
                .on_edit_opt(rune::edit_access_opt(move |s: &mut State| lens(s).and_then(|c| c.custom.as_mut())))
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
    let current = choice.model.trim();
    let (options, current_id) = options(&s.models, offer, current, choice.older);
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
            } else if v.starts_with(OLDER) {
                c.older = true;
                c.pick.open();
            } else if !v.starts_with(NONE) {
                // The typed slug's own row, picked again, is still the typed slug.
                c.typed &= v == c.model;
                c.model = v.to_owned();
                changed(s);
            }
        })
        .appearance(SelectAppearance::Field)
        // Tall enough for two providers' newest of each family, their older rows and "Custom
        // slug…" without scrolling.
        .max_height(520.0)
        .fill()
        .build(k, layer)
}

/// The select's options for the lists `offer` shows as they are, and the id of the one `current`
/// names: each list's group (its models, or the row saying why it has none), then "Custom", which
/// holds `current` when no list has it. Before any answer there is only "Custom".
fn options(models: &Models, offer: Offer, current: &str, older: bool) -> (Vec<SelectOption>, String) {
    let mut options: Vec<SelectOption> = Vec::new();
    let found = models.find_in(offer, current);
    // A client's picker lists the client's own models as any list is, then the rest its
    // provider's API lists, each once, in one group under where they came from.
    let (own, more) = match offer.client() {
        Some(client) => (models.client(client).list.iter().collect(), models.more(client)),
        None => (models.offered(offer), None),
    };
    for p in own {
        let name = p.provider.label();
        let list = match &p.list {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => {
                options.push(SelectOption::new(format!("{NONE}{}", p.provider.as_str()), "No models listed").group(group(p)).disabled(true));
                continue;
            }
            Err(why) => {
                options.push(SelectOption::new(format!("{NONE}{}", p.provider.as_str()), ui::clip(&ui::sentence(why.why()), 64)).group(name).disabled(true));
                continue;
            }
        };
        options.extend(list.latest.iter().map(|m| SelectOption::new(slug_of(m), model_label(m)).group(group(p))));
        // An older model that is picked shows the older ones, so the picked row is in the list.
        if older || found.is_some_and(|m| list.older.contains(m)) {
            options.extend(list.older.iter().map(|m| SelectOption::new(slug_of(m), model_label(m)).group(format!("{name} · older"))));
        } else if !list.older.is_empty() {
            let n = list.older.len();
            let row = if n == 1 { "1 older model…".to_owned() } else { format!("{n} older models…") };
            options.push(SelectOption::new(format!("{OLDER}{}", p.provider.as_str()), row).group(group(p)));
        }
    }
    if let Some((api, more)) = more {
        options.extend(more.into_iter().map(|m| SelectOption::new(slug_of(m), model_label(m)).group(group(api))));
    }
    let current_id = match found {
        Some(m) => slug_of(m),
        None => {
            if !current.is_empty() {
                options.push(SelectOption::new(current, current).group("Custom"));
            }
            current.to_owned()
        }
    };
    options.push(SelectOption::new(CUSTOM, "Custom slug…").group("Custom"));
    (options, current_id)
}

/// A provider's group heading: whose models they are and where the list came from.
fn group(p: &ProviderModels) -> String {
    format!("{} · {}", p.provider.label(), p.source)
}

/// What gives a provider with no credentials its models, as a line under a picker has room for.
const ADD_KEY: &str = "add an API key in Settings › Accounts";

/// What a provider's list came to, in a line: how many models from where, or why none.
fn provider_line(p: &ProviderModels) -> String {
    let name = p.provider.label();
    match &p.list {
        // A client's own list failing says nothing of its provider's API, so it is named for the client.
        Err(NoList::Failed(why)) if p.client().is_some() => format!("Couldn't list {}'s models ({}). Type a slug.", p.source, ui::clip(why, 80)),
        Ok(list) if list.len() == 1 => format!("1 {name} model from {}", p.source),
        Ok(list) => format!("{} {name} models from {}", list.len(), p.source),
        // The variables that would do instead are in Settings and in a refusal ([`Models::callable`]).
        Err(NoList::NoCredentials(_)) => format!("No {name} models: {ADD_KEY}"),
        Err(NoList::NotListed) => format!("No list of {name} models: type a slug"),
        Err(NoList::Failed(why)) => format!("Couldn't list {name} models ({})", ui::clip(why, 80)),
    }
}

impl Models {
    /// Why `provider`'s models can't be called, when the list says it has no credentials.
    fn uncallable(&self, provider: Provider) -> Option<&str> {
        self.providers().iter().find(|p| p.provider == provider).and_then(|p| match &p.list {
            Err(NoList::NoCredentials(why)) => Some(why.as_str()),
            _ => None,
        })
    }

    /// Whether a model named `slug` can be asked for: `Err` says why not, for a name with a
    /// provider mirage has no client for, or one whose provider has no credentials. The engine
    /// refuses both too; a form says so before it starts anything.
    pub fn callable(&self, slug: &str) -> Result<(), String> {
        let (provider, _) = names::resolve(slug).map_err(|e| e.to_string())?;
        match self.uncallable(provider) {
            Some(why) => Err(format!("{slug} can't be called: {why}")),
            None => Ok(()),
        }
    }
}

/// Whose model a typed slug is, as [`names::resolve`] reads it, and whether it can be used:
/// "gpt-6-luna is OpenAI's gpt-6-luna", or why the name is no model mirage can call. For a model
/// mirage calls, that is whether its provider has credentials; for one a client runs, whether it
/// is that client's provider's, since the client signs in for itself.
pub fn whose(models: &Models, offer: Offer, slug: &str) -> String {
    let (provider, id) = match names::resolve(slug) {
        Ok(named) => named,
        Err(e) => return e.to_string(),
    };
    let is = format!("{slug} is {}'s {id}", provider.label());
    match offer.client() {
        Some(client) if client.provider() != provider => format!("{is}, and {} runs {} models only", client.label(), client.provider().label()),
        Some(_) => is,
        None => match models.uncallable(provider) {
            Some(_) => format!("{is}. To call it, {ADD_KEY}"),
            None => is,
        },
    }
}

/// The lines under a picker: where each list `offer` shows came from or why it has none, that
/// the list is loading, or why the engine couldn't be asked. `typing` is the slugs being typed in
/// the fields above it: each is said to be whose model it is, since the form a name takes
/// decides which provider it goes to.
pub fn note(s: &State, k: &Kit, offer: Offer, typing: &[&str]) -> El {
    let mut lines: Vec<String> = Vec::new();
    for slug in typing {
        match (slug.trim(), offer.client()) {
            ("", None) => lines.push("Custom slug, as mirage run -m takes it: sonnet-5-5, gpt-6-luna, or with its provider, openai/gpt-6-luna".to_owned()),
            ("", Some(client)) => lines.push(format!("Custom slug, for a model {} runs: {}", client.label(), offer.example())),
            (slug, _) => lines.push(whose(&s.models, offer, slug)),
        }
    }
    lines.dedup();
    // A client's list is its own: it says nothing of whether the APIs could be asked.
    if let Some(client) = offer.client() {
        let asked = s.models.client(client);
        match &asked.list {
            Some(list) => lines.push(provider_line(list)),
            None if asked.loading => lines.push(format!("Loading {}'s models…", client.label())),
            None => {}
        }
        if let Some((api, more)) = s.models.more(client) {
            lines.push(format!("{} more from {}", more.len(), api.source));
        }
        // The client lists its models signed in or not, so only its own word on that says a
        // chat on it would fail.
        if s.settings.sign_in(client).signed_out() {
            lines.push(format!("{} isn't signed in: run {} in a terminal", client.label(), crate::screens::settings::sign_in_command(client)));
        }
        return if lines.is_empty() { rune::el() } else { col().w_full().gap(2.0).children(lines.into_iter().map(|line| ui::faint(k, line).wrap())) };
    }
    match (&s.models.list, s.models.loading) {
        (Some(Err(e)), _) if typing.is_empty() => lines.push(format!("Couldn't list models ({})", ui::clip(e, 80))),
        (Some(Err(e)), _) => lines.push(format!("Couldn't list models ({}). Type a slug.", ui::clip(e, 80))),
        (None, true) => lines.push("Loading models…".to_owned()),
        (Some(Ok(_)), _) => lines.extend(s.models.offered(offer).into_iter().map(provider_line)),
        (None, false) => {}
    }
    if lines.is_empty() {
        return rune::el();
    }
    col().w_full().gap(2.0).children(lines.into_iter().map(|line| ui::faint(k, line).wrap()))
}

/// A picker with its note under it, as a form field shows one.
#[allow(clippy::too_many_arguments)]
pub fn field<L>(s: &State, k: &Kit, layer: &mut Vec<El>, key: &str, label: &str, choice: &ModelChoice, offer: Offer, lens: L, changed: fn(&mut State), submit: fn(&mut State)) -> El
where
    L: for<'a> Fn(&'a mut State) -> Option<&'a mut ModelChoice> + Clone + 'static,
{
    let typing: Vec<&str> = choice.custom.iter().map(|edit| edit.text.as_str()).collect();
    col().w_full().gap(4.0).child(picker(s, k, layer, key, label, choice, offer, lens, changed, submit)).child(note(s, k, offer, &typing))
}

/// For `changed` when picking needs nothing more.
pub fn nothing(_: &mut State) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude() -> ModelList {
        ModelList::new(vec![
            ModelInfo::new("claude-sonnet-5-5", "Claude Sonnet 5.5", Some("2026-09-01T00:00:00Z")),
            ModelInfo::new("claude-haiku-5-5", "Claude Haiku 5.5", Some("2026-08-01T00:00:00Z")),
            ModelInfo::new("claude-sonnet-5", "Claude Sonnet 5", Some("2026-02-01T00:00:00Z")),
        ])
    }

    fn gpt() -> ModelList {
        ModelList::new(vec![ModelInfo::new("gpt-6-luna", "", Some("2026-09-14T00:00:00Z")).of(Provider::OpenAi), ModelInfo::new("llama-3", "", Some("2026-01-01T00:00:00Z")).of(Provider::OpenAi)])
    }

    fn models(anthropic: Result<ModelList, NoList>, openai: Result<ModelList, NoList>) -> Models {
        let lists = vec![
            ProviderModels { provider: Provider::Anthropic, source: "your Claude subscription".into(), list: anthropic },
            ProviderModels { provider: Provider::OpenAi, source: "your OpenAI API key".into(), list: openai },
        ];
        Models { list: Some(Ok(lists)), ..Models::default() }
    }

    /// Each option as `(group, id, label, disabled)`.
    fn rows(models: &Models, offer: Offer, current: &str, older: bool) -> Vec<(String, String, String, bool)> {
        options(models, offer, current, older).0.iter().map(|o| (o.group_label().unwrap_or_default().to_owned(), o.id().to_owned(), o.label().to_owned(), o.is_disabled())).collect()
    }

    fn row(group: &str, id: &str, label: &str) -> (String, String, String, bool) {
        (group.into(), id.into(), label.into(), false)
    }

    #[test]
    fn both_providers_models_are_listed_under_where_each_came_from() {
        let m = models(Ok(claude()), Ok(gpt()));
        let (a, o) = ("Anthropic · your Claude subscription", "OpenAI · your OpenAI API key");
        assert_eq!(
            rows(&m, Offer::Apis, "sonnet-5-5", false),
            [
                row(a, "sonnet-5-5", "Sonnet 5.5"),
                row(a, "haiku-5-5", "Haiku 5.5"),
                row(a, "+older:anthropic", "1 older model…"),
                row(o, "gpt-6-luna", "gpt-6-luna"),
                // `llama-3` alone would be read as Claude's, so it keeps its provider.
                row(o, "openai/llama-3", "llama-3"),
                row("Custom", "+custom", "Custom slug…"),
            ]
        );
        assert_eq!(options(&m, Offer::Apis, "anthropic/claude-sonnet-5-5", false).1, "sonnet-5-5", "a name in any form is its row");
        assert_eq!(options(&m, Offer::Apis, "openai/gpt-6-luna", false).1, "gpt-6-luna");
        assert!(rows(&m, Offer::Apis, "sonnet-5", false).contains(&row("Anthropic · older", "sonnet-5", "Sonnet 5")), "a picked older model shows the older ones");
        assert!(rows(&m, Offer::Apis, "gpt-9", false).contains(&row("Custom", "gpt-9", "gpt-9")), "a model no list has stays pickable");
    }

    #[test]
    fn one_provider_without_a_list_leaves_the_others_models() {
        let why = "no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts";
        for failed in [NoList::NoCredentials(why.into()), NoList::NotListed, NoList::Failed("401 Unauthorized".into())] {
            let m = models(Ok(claude()), Err(failed.clone()));
            let rows = rows(&m, Offer::Apis, "haiku-5-5", false);
            assert!(rows.contains(&row("Anthropic · your Claude subscription", "haiku-5-5", "Haiku 5.5")), "{rows:?}");
            let none: Vec<_> = rows.iter().filter(|r| r.0 == "OpenAI").collect();
            assert!(matches!(none[..], [(_, id, _, true)] if id == "+none:openai"), "OpenAI's group says why it has none, and can't be picked: {rows:?}");
            assert_eq!(m.failed(), matches!(failed, NoList::Failed(_)), "only an API that didn't answer is asked again");
            assert_eq!(m.find("haiku-5-5").map(slug_of).as_deref(), Some("haiku-5-5"));
            assert!(m.find("gpt-6-luna").is_none());
        }
        // The other way round: OpenAI's models stay when Anthropic's list fails.
        let m = models(Err(NoList::Failed("timed out".into())), Ok(gpt()));
        assert!(rows(&m, Offer::Apis, "", false).contains(&row("OpenAI · your OpenAI API key", "gpt-6-luna", "gpt-6-luna")));
        assert_eq!(provider_line(&m.providers()[0]), "Couldn't list Anthropic models (timed out)");
        assert_eq!(provider_line(&m.providers()[1]), "2 OpenAI models from your OpenAI API key");
    }

    #[test]
    fn a_list_is_outdated_once_the_engine_says_otherwise_of_a_providers_credentials() {
        let why = "no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts";
        let m = models(Ok(claude()), Err(NoList::NoCredentials(why.into())));
        assert!(!m.outdated(&[Provider::OpenAi]), "the engine has none for OpenAI either");
        assert!(m.outdated(&[]), "the engine has read OpenAI's key since");
        assert!(m.outdated(&[Provider::Anthropic, Provider::OpenAi]), "and lost Anthropic's");
        // A list that failed or has nothing to list says nothing about credentials.
        for listed in [Err(NoList::Failed("timed out".into())), Err(NoList::NotListed), Ok(gpt())] {
            let m = models(Ok(claude()), listed);
            assert!(!m.outdated(&[]));
            assert!(m.outdated(&[Provider::OpenAi]));
        }
        // No list yet, or an engine that couldn't be asked: nothing to compare.
        assert!(!Models::default().outdated(&[Provider::OpenAi]));
        assert!(!Models { list: Some(Err("quitting".into())), ..Models::default() }.outdated(&[Provider::OpenAi]));
    }

    #[test]
    fn a_new_row_gets_the_next_family_then_the_next_providers() {
        let m = models(Ok(claude()), Ok(gpt()));
        let taken = |names: &[&str]| names.iter().map(|n| ModelChoice::new(*n)).collect::<Vec<_>>();
        assert_eq!(next_model(&m, &[]).as_deref(), Some("sonnet-5-5"));
        assert_eq!(next_model(&m, &taken(&["anthropic/claude-sonnet-5-5"])).as_deref(), Some("haiku-5-5"), "a taken model is known in any form");
        assert_eq!(next_model(&m, &taken(&["sonnet-5-5", "claude-haiku-5-5"])).as_deref(), Some("gpt-6-luna"));
        assert_eq!(next_model(&m, &taken(&["sonnet-5-5", "haiku-5-5", "openai/gpt-6-luna", "openai/llama-3"])), None);
        assert_eq!(next_model(&models(Err(NoList::Failed("down".into())), Ok(gpt())), &[]).as_deref(), Some("gpt-6-luna"));
    }

    /// Codex's own list, as `mirage_chat::codex::catalogue` gives it: its order, its names.
    fn codex() -> ProviderModels {
        let gpt = |id: &str, name: &str| ModelInfo::new(id, name, None).of(Provider::OpenAi);
        ProviderModels::of(ChatClient::Codex, Ok(ModelList::in_order(vec![gpt("gpt-6.3-astra", "GPT-6.3-Astra"), gpt("gpt-6.2-astra", "GPT-6.2-Astra"), gpt("gpt-6-luna", "GPT-6-Luna")])))
    }

    /// Claude Code's own list, as `mirage_chat::claude_code::catalogue` gives it: the models its
    /// aliases name, then the older ones.
    fn claude_code() -> ProviderModels {
        let named = |id: &str, name: &str| ModelInfo::new(id, name, None);
        let list = ModelList { latest: vec![named("claude-opus-5-5", "Opus 5.5"), named("claude-sonnet-5-5", "Sonnet 5.5")], older: vec![named("claude-opus-4-8", "Opus 4.8")] };
        ProviderModels::of(ChatClient::ClaudeCode, Ok(list))
    }

    #[test]
    fn a_clients_picker_lists_what_that_client_runs() {
        // mirage has no Anthropic credentials, which says nothing of what Claude Code can run:
        // it signs in for itself, and its list is its own.
        let mut m = models(Err(NoList::NoCredentials("no Anthropic credentials".into())), Ok(gpt()));
        m.claude_code.list = Some(claude_code());
        m.codex.list = Some(codex());
        let a = "Anthropic · Claude Code";
        assert_eq!(
            rows(&m, Offer::CLAUDE_CODE, "sonnet-5-5", false),
            [row(a, "opus-5-5", "Opus 5.5"), row(a, "sonnet-5-5", "Sonnet 5.5"), row(a, "+older:anthropic", "1 older model…"), row("Custom", "+custom", "Custom slug…")]
        );
        assert_eq!(provider_line(&claude_code()), "3 Anthropic models from Claude Code");
        assert_eq!(whose(&m, Offer::CLAUDE_CODE, "opus-4-8"), "opus-4-8 is Anthropic's claude-opus-4-8", "no word of mirage's missing key");
        let none = ProviderModels::of(ChatClient::ClaudeCode, Err(NoList::Failed("no `claude` on PATH".into())));
        assert_eq!(provider_line(&none), "Couldn't list Claude Code's models (no `claude` on PATH). Type a slug.");
        // Where mirage can ask Anthropic's API too, the Claude models only it lists follow Claude
        // Code's own, each once, under where they came from: any Claude model's id is one Claude
        // Code can be given, and with an endpoint set Claude Code lists only what its aliases name.
        let mut both = models(Ok(claude()), Ok(gpt()));
        both.claude_code.list = Some(claude_code());
        let api = "Anthropic · your Claude subscription";
        assert_eq!(
            rows(&both, Offer::CLAUDE_CODE, "sonnet-5-5", false),
            [
                row(a, "opus-5-5", "Opus 5.5"),
                row(a, "sonnet-5-5", "Sonnet 5.5"),
                row(a, "+older:anthropic", "1 older model…"),
                row(api, "haiku-5-5", "Haiku 5.5"),
                row(api, "sonnet-5", "Sonnet 5"),
                row("Custom", "+custom", "Custom slug…")
            ]
        );
        assert_eq!(both.more(ChatClient::ClaudeCode).map(|(from, more)| (from.source.as_str(), more.len())), Some(("your Claude subscription", 2)));
        assert!(both.more(ChatClient::Codex).is_none(), "an OpenAI key's models aren't ones Codex's sign-in runs");
        // And they stand in while Claude Code hasn't answered, or couldn't.
        both.claude_code.list = Some(none);
        let listed = rows(&both, Offer::CLAUDE_CODE, "haiku-5-5", false);
        assert_eq!(listed[0], ("Anthropic".into(), "+none:anthropic".into(), "No `claude` on PATH".into(), true));
        assert_eq!(listed[1..].iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), ["sonnet-5-5", "haiku-5-5", "sonnet-5", "+custom"]);
        // A model its list gives no name reads as mirage writes it.
        assert_eq!(model_label(&ModelInfo::new("claude-opus-5-5", "", None)), "opus-5-5");
        // Codex: its own catalogue under its own heading, by the names Codex gives, and no model
        // that only the API key lists.
        let c = "OpenAI · Codex";
        assert_eq!(
            rows(&m, Offer::CODEX, "gpt-6-luna", false),
            [row(c, "gpt-6.3-astra", "GPT-6.3-Astra"), row(c, "gpt-6-luna", "GPT-6-Luna"), row(c, "+older:openai", "1 older model…"), row("Custom", "+custom", "Custom slug…")]
        );
        assert!(m.find_in(Offer::CODEX, "llama-3").is_none() && m.find("openai/llama-3").is_some());
        assert!(m.find_in(Offer::Apis, "gpt-6.3-astra").is_none(), "nor does the API's list gain Codex's models");
        assert_eq!(provider_line(&codex()), "3 OpenAI models from Codex");
        // A Codex that listed nothing keeps its group, saying why, and is no failure of the APIs'.
        m.codex.list = Some(ProviderModels::of(ChatClient::Codex, Err(NoList::Failed("no `codex` on PATH".into()))));
        assert!(m.codex.failed() && !m.failed());
        assert_eq!(rows(&m, Offer::CODEX, "", false), [("OpenAI".into(), "+none:openai".into(), "No `codex` on PATH".into(), true), row("Custom", "+custom", "Custom slug…")]);
        assert_eq!(provider_line(m.codex.list.as_ref().unwrap()), "Couldn't list Codex's models (no `codex` on PATH). Type a slug.");
        // Before Codex has answered there is only Custom.
        m.codex.list = None;
        assert_eq!(rows(&m, Offer::CODEX, "", false), [row("Custom", "+custom", "Custom slug…")]);
    }

    #[test]
    fn a_choice_moves_onto_the_list_its_engine_offers() {
        let mut m = models(Ok(claude()), Ok(gpt()));
        m.claude_code.list = Some(claude_code());
        m.codex.list = Some(codex());
        let fitted = |m: &Models, offer: Offer, model: &str| {
            let mut choice = ModelChoice { older: true, ..ModelChoice::new(model) };
            fit(m, offer, &mut choice);
            (choice.model, choice.older)
        };
        assert_eq!(fitted(&m, Offer::CODEX, "sonnet-5-5"), ("gpt-6.3-astra".into(), false), "the first Codex lists, with its older rows folded again");
        assert_eq!(fitted(&m, Offer::CODEX, "openai/llama-3"), ("gpt-6.3-astra".into(), false), "an OpenAI model only the API lists isn't Codex's either");
        assert_eq!(fitted(&m, Offer::CODEX, "openai/gpt-6.2-astra"), ("openai/gpt-6.2-astra".into(), true), "a model on the list stays, in whatever form it was named");
        assert_eq!(fitted(&m, Offer::CLAUDE_CODE, "gpt-6-luna"), ("opus-5-5".into(), false));
        assert_eq!(fitted(&m, Offer::CLAUDE_CODE, "haiku-5-5"), ("haiku-5-5".into(), true), "a Claude model only the API lists is still one Claude Code can be given");
        assert_eq!(fitted(&m, Offer::CLAUDE_CODE, "opus-3").0, "opus-5-5", "one neither lists gives way");
        assert_eq!(fitted(&m, Offer::Apis, "gpt-6.3-astra"), ("sonnet-5-5".into(), false), "a model only Codex lists isn't one mirage's key can call");
        assert_eq!(fitted(&m, Offer::Apis, "gpt-6-luna"), ("gpt-6-luna".into(), true));
        // A slug being typed is left alone, and so is a choice with nothing to take its place.
        let mut typing = ModelChoice { custom: Some(TextEdit::new("sonnet-5-5")), ..ModelChoice::new("sonnet-5-5") };
        fit(&m, Offer::CODEX, &mut typing);
        assert_eq!((typing.model.as_str(), typing.slug()), ("sonnet-5-5", "sonnet-5-5"));
        // A slug typed and taken back to the list stays where the engine runs its provider (a
        // model Codex hides), and goes where it doesn't, since Start would refuse the pair.
        let typed = |m: &Models, offer: Offer, model: &str| {
            let mut choice = ModelChoice { typed: true, ..ModelChoice::new(model) };
            fit(m, offer, &mut choice);
            (choice.model, choice.typed)
        };
        assert_eq!(typed(&m, Offer::CODEX, "gpt-reserve"), ("gpt-reserve".into(), true));
        assert_eq!(typed(&m, Offer::Apis, "sonnet-5-5-preview"), ("sonnet-5-5-preview".into(), true));
        assert_eq!(typed(&m, Offer::CODEX, "sonnet-5-5-preview"), ("gpt-6.3-astra".into(), false));
        assert_eq!(typed(&m, Offer::CLAUDE_CODE, "gpt-reserve"), ("opus-5-5".into(), false));
        // A list that failed says nothing of what it would have held: its provider's model stays.
        let down = models(Err(NoList::Failed("timed out".into())), Ok(gpt()));
        assert_eq!(fitted(&down, Offer::Apis, "sonnet-5-5").0, "sonnet-5-5", "not swapped for a GPT model because Anthropic's list timed out");
        assert_eq!(fitted(&down, Offer::CLAUDE_CODE, "sonnet-5-5").0, "sonnet-5-5", "Claude Code hasn't answered");
        assert_eq!(fitted(&down, Offer::Apis, "gpt-9").0, "gpt-6-luna", "OpenAI's list answered, and has no gpt-9");
        assert_eq!(fitted(&m, Offer::Apis, "google/gemini-3").0, "google/gemini-3", "a name no provider's list could hold is left for Start to refuse");
        m.codex.list = Some(ProviderModels::of(ChatClient::Codex, Err(NoList::Failed("no `codex` on PATH".into()))));
        assert_eq!(fitted(&m, Offer::CODEX, "sonnet-5-5").0, "sonnet-5-5");
        assert_eq!(fitted(&m, Offer::CODEX, "gpt-6-luna").0, "gpt-6-luna");
        assert_eq!(fitted(&Models::default(), Offer::Apis, "sonnet-5-5").0, "sonnet-5-5");
    }

    #[test]
    fn a_typed_slug_for_a_client_says_whether_the_client_runs_it() {
        // The client signs in for itself, so a provider mirage has no key for is no obstacle.
        let m = models(Ok(claude()), Err(NoList::NoCredentials("no OpenAI credentials".into())));
        assert_eq!(whose(&m, Offer::Apis, "gpt-6-luna"), "gpt-6-luna is OpenAI's gpt-6-luna. To call it, add an API key in Settings › Accounts");
        assert_eq!(whose(&m, Offer::CODEX, "gpt-6-luna"), "gpt-6-luna is OpenAI's gpt-6-luna");
        assert_eq!(whose(&m, Offer::CODEX, "sonnet-5-5"), "sonnet-5-5 is Anthropic's claude-sonnet-5-5, and Codex runs OpenAI models only");
        assert_eq!(whose(&m, Offer::CLAUDE_CODE, "opus-5-5"), "opus-5-5 is Anthropic's claude-opus-5-5");
        assert_eq!(whose(&m, Offer::CLAUDE_CODE, "openai/gpt-6-luna"), "openai/gpt-6-luna is OpenAI's gpt-6-luna, and Claude Code runs Anthropic models only");
        assert_eq!(whose(&m, Offer::CODEX, "google/gemini-3"), "google/gemini-3: mirage calls Anthropic and OpenAI models only");
    }

    #[test]
    fn a_typed_slug_says_whose_model_it_is() {
        let why = "no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts";
        let m = models(Ok(claude()), Err(NoList::NoCredentials(why.into())));
        assert_eq!(m.callable("opus-5-5"), Ok(()));
        assert_eq!(m.callable("openai/gpt-6-luna"), Err(format!("openai/gpt-6-luna can't be called: {why}")));
        assert_eq!(m.callable("google/gemini-3"), Err("google/gemini-3: mirage calls Anthropic and OpenAI models only".into()));
        // A provider whose model has no list, or whose list failed, is still called.
        assert_eq!(models(Ok(claude()), Err(NoList::NotListed)).callable("gpt-6-luna"), Ok(()));
        assert_eq!(models(Ok(claude()), Err(NoList::Failed("timed out".into()))).callable("gpt-6-luna"), Ok(()));
        assert_eq!(whose(&m, Offer::Apis, "opus-5-5"), "opus-5-5 is Anthropic's claude-opus-5-5");
        assert_eq!(whose(&m, Offer::Apis, "anthropic/claude-opus-5-5"), "anthropic/claude-opus-5-5 is Anthropic's claude-opus-5-5");
        // Under a picker the reason is the short one; a refusal has room for the variables too.
        assert_eq!(whose(&m, Offer::Apis, "gpt-6-luna"), "gpt-6-luna is OpenAI's gpt-6-luna. To call it, add an API key in Settings › Accounts");
        assert_eq!(provider_line(&m.providers()[1]), "No OpenAI models: add an API key in Settings › Accounts");
        assert_eq!(m.callable("gpt-6-luna"), Err(format!("gpt-6-luna can't be called: {why}")));
        assert_eq!(whose(&models(Ok(claude()), Ok(gpt())), Offer::Apis, "o3"), "o3 is OpenAI's o3");
        assert_eq!(whose(&m, Offer::Apis, "google/gemini-3"), "google/gemini-3: mirage calls Anthropic and OpenAI models only");
    }
}
