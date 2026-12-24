//! The model picker every form that takes a model uses: each provider's API list ([`Models`]), one
//! provider's or endpoint's alone, or a client's own ([`Clients`]), then "Custom slug…". A provider with
//! no list keeps its group saying why, so one provider's failure never hides another's models.

use mirage_model::{ModelInfo, ModelList, Provider, names};
use rune::{El, TextEdit, Tx, col, row};
use rune_kit::{Button, ButtonVariant, Kit, Select, SelectAppearance, SelectOption, SelectState, TextInput};

use crate::backend::{Client, NoList, ProviderModels};
use crate::clients::Clients;
use crate::state::{Landed, State};
use crate::theme::space;
use crate::ui;

/// Whose models a picker lists: every API's, one provider's API, one endpoint's (by host), or a client's own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Offer {
    #[default]
    Apis,
    Api(Provider),
    Endpoint(String),
    Client(Client),
}

impl Offer {
    pub const CLAUDE_CODE: Offer = Offer::Client(Client::ClaudeCode);
    pub const CODEX: Offer = Offer::Client(Client::Codex);

    fn client(&self) -> Option<Client> {
        match self {
            Offer::Client(client) => Some(*client),
            _ => None,
        }
    }

    fn provider(&self) -> Option<Provider> {
        match self {
            Offer::Apis => None,
            Offer::Api(provider) => Some(provider.clone()),
            Offer::Endpoint(host) => Some(Provider::Endpoint(host.clone())),
            Offer::Client(client) => Some(client.provider()),
        }
    }

    fn takes(&self, p: &ProviderModels) -> bool {
        match self {
            Offer::Apis => true,
            Offer::Api(provider) => p.provider == *provider,
            Offer::Endpoint(host) => p.provider.host() == Some(host.as_str()),
            Offer::Client(_) => false,
        }
    }

    fn example(&self) -> &'static str {
        match self.provider() {
            None => "sonnet-5-5 or gpt-6-luna",
            Some(Provider::Anthropic) => "sonnet-5-5",
            Some(Provider::OpenAi) => "gpt-6-luna",
            Some(Provider::Endpoint(_)) => "ai-gateway.vercel.sh/zai/glm-5.3",
        }
    }
}

#[derive(Default)]
pub struct Models {
    /// `None` until it loads; `Err` when the engine couldn't be asked at all.
    pub list: Option<Result<Vec<ProviderModels>, String>>,
    pub loading: bool,
    /// Counts fetches, so only the latest one's answer lands.
    pub generation: u64,
    /// Stands in for the select state of a picker whose choice is gone (a Run sheet row
    /// removed while its menu closes), so a late event has somewhere harmless to land.
    pub spare: SelectState,
}

impl Models {
    pub fn providers(&self) -> &[ProviderModels] {
        match &self.list {
            Some(Ok(providers)) => providers,
            _ => &[],
        }
    }

    fn listed(&self) -> impl Iterator<Item = (&ProviderModels, &ModelList)> {
        self.providers().iter().filter_map(|p| p.list.as_ref().ok().filter(|list| !list.is_empty()).map(|list| (p, list)))
    }

    pub fn find(&self, name: &str) -> Option<&ModelInfo> {
        self.listed().find_map(|(_, list)| list.find(name))
    }
}

/// A client's list lands apart from the providers', so a slow client holds up no other list.
#[derive(Clone, Copy)]
pub struct Lists<'a> {
    pub apis: &'a Models,
    pub clients: &'a Clients,
}

impl<'a> Lists<'a> {
    pub fn new(apis: &'a Models, clients: &'a Clients) -> Lists<'a> {
        Lists { apis, clients }
    }

    fn offered(self, offer: &Offer) -> Vec<&'a ProviderModels> {
        match offer {
            Offer::Client(client) => self.clients.models(*client).into_iter().collect(),
            _ => self.apis.providers().iter().filter(|p| offer.takes(p)).collect(),
        }
    }

    fn lists(self, offer: &Offer) -> impl Iterator<Item = (&'a ProviderModels, &'a ModelList)> {
        self.offered(offer).into_iter().filter_map(|p| p.list.as_ref().ok().filter(|list| !list.is_empty()).map(|list| (p, list)))
    }

    /// The first model `offer` lists, as a picker names it.
    pub fn first(self, offer: &Offer) -> Option<String> {
        self.lists(offer).flat_map(|(_, list)| &list.latest).map(slug_of).next()
    }

    /// The next model `offer` lists that none of `taken` names.
    pub fn next_on(self, offer: &Offer, taken: &[ModelChoice]) -> Option<String> {
        let taken: Vec<String> = taken.iter().map(|c| names::inspect_name(c.slug())).collect();
        self.lists(offer).flat_map(|(_, list)| &list.latest).map(slug_of).find(|m| !taken.contains(&names::inspect_name(m)))
    }

    pub fn find_in(self, offer: &Offer, name: &str) -> Option<&'a ModelInfo> {
        self.lists(offer).find_map(|(_, list)| list.find(name))
    }
}

impl Models {
    /// A provider with no credentials isn't a failure: asking again says the same until
    /// [`outdated`](Self::outdated) sees new ones.
    pub fn failed(&self) -> bool {
        match &self.list {
            Some(Err(_)) => true,
            Some(Ok(providers)) => providers.iter().any(|p| matches!(p.list, Err(NoList::Failed(_)))),
            None => false,
        }
    }

    /// The login shell's environment is read after the window opens, so the first list may say a
    /// provider has no credentials when the engine goes on to get them from the shell.
    /// An endpoint's credentials are the keys file's alone, which the engine reloads its lists for.
    pub fn outdated(&self, uncredentialed: &[Provider]) -> bool {
        self.providers().iter().filter(|p| p.provider.host().is_none()).any(|p| matches!(p.list, Err(NoList::NoCredentials(_))) != uncredentialed.contains(&p.provider))
    }
}

#[derive(Clone, Debug, Default)]
pub struct ModelChoice {
    pub model: String,
    pub pick: SelectState,
    pub custom: Option<TextEdit>,
    pub older: bool,
    /// The person typed `model` and went back to the list with it, so no list need have it.
    pub typed: bool,
    /// The reasoning level asked of it.
    pub reasoning: mirage_model::Reasoning,
    pub reasoning_pick: SelectState,
}

impl ModelChoice {
    pub fn new(model: impl Into<String>) -> ModelChoice {
        ModelChoice { model: model.into(), ..ModelChoice::default() }
    }

    pub fn slug(&self) -> &str {
        match &self.custom {
            Some(edit) => edit.text.trim(),
            None => self.model.trim(),
        }
    }
}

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
            s.landed(Landed::ApiModels);
        },
    );
}

/// Puts a choice on `offer`'s lists (on the first model offered) when its model can't be one of
/// theirs. A second call changes nothing, so it runs whenever the engine or a list changes.
///
/// What stays: a slug being typed; a model the lists have; a model the person typed and went
/// back to the list with, where the engine runs its provider (a model Codex hides is still one
/// it runs); a model whose provider's list hasn't answered, since a list that failed says
/// nothing of what it would have held; and any model while there is nothing to offer in its
/// place. A model of a provider the engine doesn't run always goes, typed or not: the dialog
/// would otherwise hold a pair Start refuses, with nothing on it to say so.
pub fn fit(lists: Lists, offer: &Offer, choice: &mut ModelChoice) {
    let model = choice.model.trim();
    if choice.custom.is_some() || lists.find_in(offer, model).is_some() {
        return;
    }
    let provider = names::resolve(model).ok().map(|(provider, _)| provider);
    // Another endpoint's model is never this endpoint's, typed or not: it would be sent to its own host.
    if offer.provider().is_none_or(|runs| Some(&runs) == provider.as_ref()) {
        let answered = lists.offered(offer).into_iter().any(|p| Some(&p.provider) == provider.as_ref() && p.list.is_ok());
        if choice.typed || !answered {
            return;
        }
    }
    if let Some(first) = lists.first(offer) {
        (choice.model, choice.older, choice.typed) = (first, false, false);
    }
}

pub fn ensure(s: &mut State) {
    if !s.models.loading && (s.models.list.is_none() || s.models.failed()) {
        load(s);
    }
}

/// Runs every tick on every screen, since the Run sheet refuses a model by the list; it only
/// reads what the engine holds, so nothing is fetched while nothing changed.
pub fn follow_credentials(s: &mut State) {
    if s.models.loading {
        return;
    }
    let Some(uncredentialed) = s.backend().map(|b| b.uncredentialed().into_iter().map(|(provider, _)| provider).collect::<Vec<_>>()) else { return };
    if s.models.outdated(&uncredentialed) {
        load(s);
    }
}

pub fn reload(s: &mut State) {
    s.models.list = None;
    s.models.loading = false;
    load(s);
}

const CUSTOM: &str = "+custom";
/// Shows the older models in place, since a select has no submenu.
const OLDER: &str = "+older:";
const NONE: &str = "+none:";

/// Shortened only when the short name reads back as the same model ([`names::short`]), so an
/// OpenAI-compatible upstream's `llama-3` stays `openai/llama-3`. An endpoint's model is named by its host,
/// the form logs keep.
pub fn slug_of(m: &ModelInfo) -> String {
    names::short(&m.name()).to_owned()
}

fn model_label(m: &ModelInfo) -> String {
    match m.provider {
        Provider::Anthropic if m.display_name.trim().is_empty() => m.short().to_owned(),
        Provider::Anthropic => m.label().strip_prefix("Claude ").unwrap_or(m.label()).to_owned(),
        Provider::OpenAi | Provider::Endpoint(_) => m.label().to_owned(),
    }
}

/// Takes providers in turn, so a list that holds every Claude family gets a GPT model next.
pub fn next_model(models: &Models, taken: &[ModelChoice]) -> Option<String> {
    let taken: Vec<String> = taken.iter().map(|c| names::inspect_name(c.slug())).collect();
    models.listed().flat_map(|(_, list)| &list.latest).map(slug_of).find(|m| !taken.contains(&names::inspect_name(m)))
}

/// `label` is for a screen reader, so two pickers on one form must not share it. While the list
/// loads or can't, the select still holds the current model and "Custom slug…", so a model can
/// always be given. `lens` gives `None` once the choice is gone.
#[allow(clippy::too_many_arguments)]
pub fn picker<L, C>(s: &State, k: &Kit, layer: &mut Vec<El>, key: &str, label: &str, choice: &ModelChoice, offer: &Offer, lens: L, changed: C, submit: fn(&mut State)) -> El
where
    L: for<'a> Fn(&'a mut State) -> Option<&'a mut ModelChoice> + Clone + 'static,
    C: Fn(&mut State) + Clone + 'static,
{
    if let Some(edit) = &choice.custom {
        let to_list = lens.clone();
        let changed = changed.clone();
        let back = s.lists().lists(offer).next().map(|_| {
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
    let (options, current_id) = options(s.lists(), offer, current, choice.older);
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
        // Fits two providers' newest of each family, their older rows and "Custom slug…" unscrolled.
        .max_height(520.0)
        .fill()
        .build(k, layer)
}

fn options(lists: Lists, offer: &Offer, current: &str, older: bool) -> (Vec<SelectOption>, String) {
    let mut options: Vec<SelectOption> = Vec::new();
    let found = lists.find_in(offer, current);
    for p in lists.offered(offer) {
        let name = p.name();
        let list = match &p.list {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => {
                options.push(SelectOption::new(format!("{NONE}{}", p.key()), "No models listed").group(group(p)).disabled(true));
                continue;
            }
            Err(why) => {
                options.push(SelectOption::new(format!("{NONE}{}", p.key()), ui::clip(&ui::sentence(why.why()), 64)).group(name).disabled(true));
                continue;
            }
        };
        options.extend(list.latest.iter().map(|m| SelectOption::new(slug_of(m), model_label(m)).group(group(p))));
        // A folded model that is picked shows the folded ones, so the picked row is in the list.
        // A client's folded rows are the ones it doesn't put first, not older ones (Claude Code's
        // overflow holds its newest Mythos), so they are only "more".
        let more = if p.client().is_some() { "more" } else { "older" };
        if older || found.is_some_and(|m| list.older.contains(m)) {
            options.extend(list.older.iter().map(|m| SelectOption::new(slug_of(m), model_label(m)).group(format!("{name} · {more}"))));
        } else if !list.older.is_empty() {
            let n = list.older.len();
            let row = if n == 1 { format!("1 {more} model…") } else { format!("{n} {more} models…") };
            options.push(SelectOption::new(format!("{OLDER}{}", p.key()), row).group(group(p)));
        }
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

fn group(p: &ProviderModels) -> String {
    match p.provider {
        Provider::Endpoint(_) => p.source.clone(),
        _ => format!("{} · {}", p.provider.label(), p.source),
    }
}

const ADD_KEY: &str = "add an API key in Settings › Accounts";

fn provider_line(p: &ProviderModels) -> String {
    let name = p.name();
    match &p.list {
        // A client's own list failing says nothing of its provider's API, so it is named for the client.
        Err(NoList::Failed(why)) if p.client().is_some() => format!("Couldn't list {}'s models ({}). Type a slug.", p.source, ui::clip(why, 80)),
        Ok(list) if list.len() == 1 => format!("1 {name} model from {}", p.source),
        Ok(list) => format!("{} {name} models from {}", list.len(), p.source),
        Err(NoList::NoCredentials(_)) => format!("No {name} models: {ADD_KEY}"),
        Err(NoList::NotListed) => format!("No list of {name} models: type a slug"),
        Err(NoList::Failed(why)) => format!("Couldn't list {name} models ({})", ui::clip(why, 80)),
    }
}

impl Models {
    /// Why `slug`'s provider or endpoint can't be called, where the engine said so.
    fn uncallable(&self, slug: &str) -> Option<String> {
        let (provider, _) = names::resolve(slug).ok()?;
        if let Some(host) = provider.host()
            && !self.providers().iter().any(|p| p.provider == provider)
            && self.list.is_some()
        {
            return Some(format!("no endpoint for {host} is in the keys file: add it in Settings › Accounts"));
        }
        self.providers().iter().find(|p| p.provider == provider).and_then(|p| match &p.list {
            Err(NoList::NoCredentials(why)) => Some(why.clone()),
            _ => None,
        })
    }

    /// The engine refuses these too; a form says so before it starts anything.
    pub fn callable(&self, slug: &str) -> Result<(), String> {
        names::resolve(slug).map_err(|e| e.to_string())?;
        match self.uncallable(slug) {
            Some(why) => Err(format!("{slug} can't be called: {why}")),
            None => Ok(()),
        }
    }
}

pub fn whose(models: &Models, offer: &Offer, slug: &str) -> String {
    let (provider, id) = match names::resolve(slug) {
        Ok(named) => named,
        Err(e) => return e.to_string(),
    };
    let is = match provider.host() {
        Some(host) => {
            let shown = models.providers().iter().find(|p| p.provider == provider).map_or(host, |p| p.source.as_str());
            format!("{slug} is {id} on {shown}")
        }
        None => format!("{slug} is {}'s {id}", provider.label()),
    };
    match offer.client() {
        Some(client) if client.provider() != provider => format!("{is}, and {} runs {} models only", client.label(), client.provider().label()),
        Some(_) => is,
        None => match models.uncallable(slug) {
            Some(_) if provider.host().is_some() => format!("{is}. To call it, add its endpoint in Settings › Accounts"),
            Some(_) => format!("{is}. To call it, {ADD_KEY}"),
            None => is,
        },
    }
}

/// `typing` is the slugs in the fields above: each is said to be whose model it is.
pub fn note(s: &State, k: &Kit, offer: &Offer, typing: &[&str]) -> El {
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
        match s.clients.models(client) {
            Some(list) => lines.push(provider_line(list)),
            None if s.clients.listing(client) => lines.push(format!("Loading {}'s models…", client.label())),
            None => {}
        }
        // The client lists its models signed in or not, so only its own word on that says a
        // chat on it would fail.
        let signed_out = s.clients.signed_out(client).then(|| ui::warning(k, &format!("{} isn't signed in: run {} in a terminal", client.label(), client.sign_in_command())));
        return if lines.is_empty() && signed_out.is_none() {
            rune::el()
        } else {
            col().w_full().gap(space::HAIR).children(lines.into_iter().map(|line| ui::faint(k, line).wrap())).children(signed_out)
        };
    }
    match (&s.models.list, s.models.loading) {
        (Some(Err(e)), _) if typing.is_empty() => lines.push(format!("Couldn't list models ({})", ui::clip(e, 80))),
        (Some(Err(e)), _) => lines.push(format!("Couldn't list models ({}). Type a slug.", ui::clip(e, 80))),
        (None, true) => lines.push("Loading models…".to_owned()),
        (Some(Ok(_)), _) => lines.extend(s.lists().offered(offer).into_iter().map(provider_line)),
        (None, false) => {}
    }
    if lines.is_empty() {
        return rune::el();
    }
    col().w_full().gap(space::HAIR).children(lines.into_iter().map(|line| ui::faint(k, line).wrap()))
}

#[allow(clippy::too_many_arguments)]
pub fn field<L>(s: &State, k: &Kit, layer: &mut Vec<El>, key: &str, label: &str, choice: &ModelChoice, offer: &Offer, lens: L, changed: fn(&mut State), submit: fn(&mut State)) -> El
where
    L: for<'a> Fn(&'a mut State) -> Option<&'a mut ModelChoice> + Clone + 'static,
{
    let typing: Vec<&str> = choice.custom.iter().map(|edit| edit.text.as_str()).collect();
    col().w_full().gap(space::XS).child(picker(s, k, layer, key, label, choice, offer, lens, changed, submit)).child(note(s, k, offer, &typing))
}

pub fn nothing(_: &mut State) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clients::Answer;

    fn listing(lists: &[(Client, ProviderModels)]) -> Clients {
        let mut clients = Clients::default();
        for (client, list) in lists {
            clients.answer(*client, Answer::Models(list.clone()));
        }
        clients
    }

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

    fn rows(models: &Models, clients: &Clients, offer: Offer, current: &str, older: bool) -> Vec<(String, String, String, bool)> {
        options(Lists::new(models, clients), &offer, current, older)
            .0
            .iter()
            .map(|o| (o.group_label().unwrap_or_default().to_owned(), o.id().to_owned(), o.label().to_owned(), o.is_disabled()))
            .collect()
    }

    fn row(group: &str, id: &str, label: &str) -> (String, String, String, bool) {
        (group.into(), id.into(), label.into(), false)
    }

    #[test]
    fn both_providers_models_are_listed_under_where_each_came_from() {
        let m = models(Ok(claude()), Ok(gpt()));
        let (a, o) = ("Anthropic · your Claude subscription", "OpenAI · your OpenAI API key");
        assert_eq!(
            rows(&m, &Clients::default(), Offer::Apis, "sonnet-5-5", false),
            [
                row(a, "sonnet-5-5", "Sonnet 5.5"),
                row(a, "haiku-5-5", "Haiku 5.5"),
                row(a, "+older:anthropic", "1 older model…"),
                row(o, "gpt-6-luna", "gpt-6-luna"),
                row(o, "openai/llama-3", "llama-3"),
                row("Custom", "+custom", "Custom slug…"),
            ]
        );
        assert_eq!(options(Lists::new(&m, &Clients::default()), &Offer::Apis, "anthropic/claude-sonnet-5-5", false).1, "sonnet-5-5", "a name in any form is its row");
        assert_eq!(options(Lists::new(&m, &Clients::default()), &Offer::Apis, "openai/gpt-6-luna", false).1, "gpt-6-luna");
        assert!(rows(&m, &Clients::default(), Offer::Apis, "sonnet-5", false).contains(&row("Anthropic · older", "sonnet-5", "Sonnet 5")), "a picked older model shows the older ones");
        assert!(rows(&m, &Clients::default(), Offer::Apis, "gpt-9", false).contains(&row("Custom", "gpt-9", "gpt-9")), "a model no list has stays pickable");
    }

    #[test]
    fn one_provider_without_a_list_leaves_the_others_models() {
        let why = "no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts";
        for failed in [NoList::NoCredentials(why.into()), NoList::NotListed, NoList::Failed("401 Unauthorized".into())] {
            let m = models(Ok(claude()), Err(failed.clone()));
            let rows = rows(&m, &Clients::default(), Offer::Apis, "haiku-5-5", false);
            assert!(rows.contains(&row("Anthropic · your Claude subscription", "haiku-5-5", "Haiku 5.5")), "{rows:?}");
            let none: Vec<_> = rows.iter().filter(|r| r.0 == "OpenAI").collect();
            assert!(matches!(none[..], [(_, id, _, true)] if id == "+none:openai"), "OpenAI's group says why it has none, and can't be picked: {rows:?}");
            assert_eq!(m.failed(), matches!(failed, NoList::Failed(_)), "only an API that didn't answer is asked again");
            assert_eq!(m.find("haiku-5-5").map(slug_of).as_deref(), Some("haiku-5-5"));
            assert!(m.find("gpt-6-luna").is_none());
        }
        let m = models(Err(NoList::Failed("timed out".into())), Ok(gpt()));
        assert!(rows(&m, &Clients::default(), Offer::Apis, "", false).contains(&row("OpenAI · your OpenAI API key", "gpt-6-luna", "gpt-6-luna")));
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
        for listed in [Err(NoList::Failed("timed out".into())), Err(NoList::NotListed), Ok(gpt())] {
            let m = models(Ok(claude()), listed);
            assert!(!m.outdated(&[]));
            assert!(m.outdated(&[Provider::OpenAi]));
        }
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

    fn codex() -> ProviderModels {
        let gpt = |id: &str, name: &str| ModelInfo::new(id, name, None).of(Provider::OpenAi);
        ProviderModels::of(Client::Codex, Ok(ModelList::in_order(vec![gpt("gpt-6.3-astra", "GPT-6.3-Astra"), gpt("gpt-6.2-astra", "GPT-6.2-Astra"), gpt("gpt-6-luna", "GPT-6-Luna")])))
    }

    fn claude_code() -> ProviderModels {
        let named = |id: &str, name: &str| ModelInfo::new(id, name, None);
        let list = ModelList { latest: vec![named("claude-opus-5-5", "Opus 5.5"), named("claude-sonnet-5-5", "Sonnet 5.5")], older: vec![named("claude-opus-4-8", "Opus 4.8")] };
        ProviderModels::of(Client::ClaudeCode, Ok(list))
    }

    #[test]
    fn a_clients_picker_lists_what_that_client_runs() {
        let m = models(Err(NoList::NoCredentials("no Anthropic credentials".into())), Ok(gpt()));
        let mut cl = listing(&[(Client::ClaudeCode, claude_code()), (Client::Codex, codex())]);
        let a = "Anthropic · Claude Code";
        assert_eq!(
            rows(&m, &cl, Offer::CLAUDE_CODE, "sonnet-5-5", false),
            [row(a, "opus-5-5", "Opus 5.5"), row(a, "sonnet-5-5", "Sonnet 5.5"), row(a, "+older:anthropic", "1 more model…"), row("Custom", "+custom", "Custom slug…")]
        );
        assert!(rows(&m, &cl, Offer::CLAUDE_CODE, "opus-4-8", false).contains(&row("Anthropic · more", "opus-4-8", "Opus 4.8")), "a client's folded rows aren't called older");
        assert_eq!(provider_line(&claude_code()), "3 Anthropic models from Claude Code");
        assert_eq!(whose(&m, &Offer::CLAUDE_CODE, "opus-4-8"), "opus-4-8 is Anthropic's claude-opus-4-8", "no word of mirage's missing key");
        let none = ProviderModels::of(Client::ClaudeCode, Err(NoList::Failed("no `claude` on PATH".into())));
        assert_eq!(provider_line(&none), "Couldn't list Claude Code's models (no `claude` on PATH). Type a slug.");
        let both = models(Ok(claude()), Ok(gpt()));
        let mut both_cl = listing(&[(Client::ClaudeCode, claude_code())]);
        assert_eq!(
            rows(&both, &both_cl, Offer::CLAUDE_CODE, "sonnet-5-5", false),
            [row(a, "opus-5-5", "Opus 5.5"), row(a, "sonnet-5-5", "Sonnet 5.5"), row(a, "+older:anthropic", "1 more model…"), row("Custom", "+custom", "Custom slug…")],
            "only the client's own list, whatever an API key's lists"
        );
        both_cl.answer(Client::ClaudeCode, Answer::Models(none));
        assert_eq!(
            rows(&both, &both_cl, Offer::CLAUDE_CODE, "haiku-5-5", false),
            [("Anthropic".into(), "+none:anthropic".into(), "No `claude` on PATH".into(), true), row("Custom", "haiku-5-5", "haiku-5-5"), row("Custom", "+custom", "Custom slug…")]
        );
        assert_eq!(model_label(&ModelInfo::new("claude-opus-5-5", "", None)), "opus-5-5");
        let c = "OpenAI · Codex";
        assert_eq!(
            rows(&m, &cl, Offer::CODEX, "gpt-6-luna", false),
            [row(c, "gpt-6.3-astra", "GPT-6.3-Astra"), row(c, "gpt-6-luna", "GPT-6-Luna"), row(c, "+older:openai", "1 more model…"), row("Custom", "+custom", "Custom slug…")]
        );
        assert!(Lists::new(&m, &cl).find_in(&Offer::CODEX, "llama-3").is_none() && m.find("openai/llama-3").is_some());
        assert!(Lists::new(&m, &cl).find_in(&Offer::Apis, "gpt-6.3-astra").is_none(), "nor does the API's list gain Codex's models");
        assert_eq!(provider_line(&codex()), "3 OpenAI models from Codex");
        cl.answer(Client::Codex, Answer::Models(ProviderModels::of(Client::Codex, Err(NoList::Failed("no `codex` on PATH".into())))));
        assert!(cl.listed_nothing(Client::Codex) && !m.failed());
        assert_eq!(rows(&m, &cl, Offer::CODEX, "", false), [("OpenAI".into(), "+none:openai".into(), "No `codex` on PATH".into(), true), row("Custom", "+custom", "Custom slug…")]);
        assert_eq!(provider_line(cl.models(Client::Codex).unwrap()), "Couldn't list Codex's models (no `codex` on PATH). Type a slug.");
        assert_eq!(rows(&m, &Clients::default(), Offer::CODEX, "", false), [row("Custom", "+custom", "Custom slug…")]);
    }

    #[test]
    fn a_choice_moves_onto_the_list_its_engine_offers() {
        let m = models(Ok(claude()), Ok(gpt()));
        let mut cl = listing(&[(Client::ClaudeCode, claude_code()), (Client::Codex, codex())]);
        let none = Clients::default();
        let fitted = |m: &Models, cl: &Clients, offer: Offer, model: &str| {
            let mut choice = ModelChoice { older: true, ..ModelChoice::new(model) };
            fit(Lists::new(m, cl), &offer, &mut choice);
            (choice.model, choice.older)
        };
        assert_eq!(fitted(&m, &cl, Offer::CODEX, "sonnet-5-5"), ("gpt-6.3-astra".into(), false), "the first Codex lists, with its older rows folded again");
        assert_eq!(fitted(&m, &cl, Offer::CODEX, "openai/llama-3"), ("gpt-6.3-astra".into(), false), "an OpenAI model only the API lists isn't Codex's either");
        assert_eq!(fitted(&m, &cl, Offer::CODEX, "openai/gpt-6.2-astra"), ("openai/gpt-6.2-astra".into(), true), "a model on the list stays, in whatever form it was named");
        assert_eq!(fitted(&m, &cl, Offer::CLAUDE_CODE, "gpt-6-luna"), ("opus-5-5".into(), false));
        assert_eq!(fitted(&m, &cl, Offer::CLAUDE_CODE, "haiku-5-5"), ("opus-5-5".into(), false), "a Claude model only the API lists isn't on Claude Code's list");
        assert_eq!(fitted(&m, &cl, Offer::CLAUDE_CODE, "opus-3").0, "opus-5-5", "one neither lists gives way");
        assert_eq!(fitted(&m, &cl, Offer::Apis, "gpt-6.3-astra"), ("sonnet-5-5".into(), false), "a model only Codex lists isn't one mirage's key can call");
        assert_eq!(fitted(&m, &cl, Offer::Apis, "gpt-6-luna"), ("gpt-6-luna".into(), true));
        let mut typing = ModelChoice { custom: Some(TextEdit::new("sonnet-5-5")), ..ModelChoice::new("sonnet-5-5") };
        fit(Lists::new(&m, &cl), &Offer::CODEX, &mut typing);
        assert_eq!((typing.model.as_str(), typing.slug()), ("sonnet-5-5", "sonnet-5-5"));
        let typed = |m: &Models, cl: &Clients, offer: Offer, model: &str| {
            let mut choice = ModelChoice { typed: true, ..ModelChoice::new(model) };
            fit(Lists::new(m, cl), &offer, &mut choice);
            (choice.model, choice.typed)
        };
        assert_eq!(typed(&m, &cl, Offer::CODEX, "gpt-reserve"), ("gpt-reserve".into(), true));
        assert_eq!(typed(&m, &cl, Offer::Apis, "sonnet-5-5-preview"), ("sonnet-5-5-preview".into(), true));
        assert_eq!(typed(&m, &cl, Offer::CODEX, "sonnet-5-5-preview"), ("gpt-6.3-astra".into(), false));
        assert_eq!(typed(&m, &cl, Offer::CLAUDE_CODE, "gpt-reserve"), ("opus-5-5".into(), false));
        let down = models(Err(NoList::Failed("timed out".into())), Ok(gpt()));
        assert_eq!(fitted(&down, &none, Offer::Apis, "sonnet-5-5").0, "sonnet-5-5", "not swapped for a GPT model because Anthropic's list timed out");
        assert_eq!(fitted(&down, &none, Offer::CLAUDE_CODE, "sonnet-5-5").0, "sonnet-5-5", "Claude Code hasn't answered");
        assert_eq!(fitted(&down, &none, Offer::Apis, "gpt-9").0, "gpt-6-luna", "OpenAI's list answered, and has no gpt-9");
        assert_eq!(fitted(&m, &cl, Offer::Apis, "google/gemini-3").0, "google/gemini-3", "a name no provider's list could hold is left for Start to refuse");
        cl.answer(Client::Codex, Answer::Models(ProviderModels::of(Client::Codex, Err(NoList::Failed("no `codex` on PATH".into())))));
        assert_eq!(fitted(&m, &cl, Offer::CODEX, "sonnet-5-5").0, "sonnet-5-5");
        assert_eq!(fitted(&m, &cl, Offer::CODEX, "gpt-6-luna").0, "gpt-6-luna");
        assert_eq!(fitted(&Models::default(), &none, Offer::Apis, "sonnet-5-5").0, "sonnet-5-5");
    }

    #[test]
    fn a_typed_slug_for_a_client_says_whether_the_client_runs_it() {
        let m = models(Ok(claude()), Err(NoList::NoCredentials("no OpenAI credentials".into())));
        assert_eq!(whose(&m, &Offer::Apis, "gpt-6-luna"), "gpt-6-luna is OpenAI's gpt-6-luna. To call it, add an API key in Settings › Accounts");
        assert_eq!(whose(&m, &Offer::CODEX, "gpt-6-luna"), "gpt-6-luna is OpenAI's gpt-6-luna");
        assert_eq!(whose(&m, &Offer::CODEX, "sonnet-5-5"), "sonnet-5-5 is Anthropic's claude-sonnet-5-5, and Codex runs OpenAI models only");
        assert_eq!(whose(&m, &Offer::CLAUDE_CODE, "opus-5-5"), "opus-5-5 is Anthropic's claude-opus-5-5");
        assert_eq!(whose(&m, &Offer::CLAUDE_CODE, "openai/gpt-6-luna"), "openai/gpt-6-luna is OpenAI's gpt-6-luna, and Claude Code runs Anthropic models only");
        assert_eq!(whose(&m, &Offer::CODEX, "google/gemini-3"), "google/gemini-3: mirage calls Anthropic and OpenAI models, and models on a custom endpoint named by its host");
    }

    #[test]
    fn an_endpoints_models_are_named_by_its_host_and_grouped_by_its_label() {
        let glm = ModelInfo::new("zai/glm-5.3", "GLM 5.3", None).on("ai-gateway.vercel.sh");
        let mut m = models(Ok(claude()), Err(NoList::NotListed));
        let Some(Ok(lists)) = &mut m.list else { unreachable!() };
        lists.push(ProviderModels { provider: Provider::Endpoint("ai-gateway.vercel.sh".into()), source: "Vercel".into(), list: Ok(ModelList::new(vec![glm.clone()])) });
        assert_eq!(slug_of(&glm), "ai-gateway.vercel.sh/zai/glm-5.3");
        assert_eq!(m.find("ai-gateway.vercel.sh/zai/glm-5.3").map(|m| m.label()), Some("GLM 5.3"));
        assert!(m.find("localhost:8080/zai/glm-5.3").is_none(), "the same id on another host is another model");
        assert_eq!(m.callable("ai-gateway.vercel.sh/zai/glm-5.3"), Ok(()));
        assert_eq!(whose(&m, &Offer::Apis, "ai-gateway.vercel.sh/zai/glm-5.3"), "ai-gateway.vercel.sh/zai/glm-5.3 is zai/glm-5.3 on Vercel");
        let (_, current) = options(Lists::new(&m, &crate::clients::Clients::default()), &Offer::Apis, "ai-gateway.vercel.sh/zai/glm-5.3", false);
        let vercel = Offer::Endpoint("ai-gateway.vercel.sh".into());
        assert_eq!(
            rows(&m, &Clients::default(), vercel, "", false),
            [row("Vercel", "ai-gateway.vercel.sh/zai/glm-5.3", "GLM 5.3"), row("Custom", "+custom", "Custom slug…")],
            "an endpoint's route lists its models alone"
        );
        assert_eq!(Lists::new(&m, &Clients::default()).first(&Offer::Api(Provider::Anthropic)).as_deref(), Some("sonnet-5-5"), "and an API's route its provider's");
        assert!(Lists::new(&m, &Clients::default()).find_in(&Offer::Api(Provider::Anthropic), "ai-gateway.vercel.sh/zai/glm-5.3").is_none());
        let Some(Ok(lists)) = &mut m.list else { unreachable!() };
        let qwen = ModelInfo::new("qwen3", "Qwen 3", None).on("localhost:8080");
        lists.push(ProviderModels { provider: Provider::Endpoint("localhost:8080".into()), source: "Local".into(), list: Ok(ModelList::new(vec![qwen])) });
        for typed in [false, true] {
            let mut choice = ModelChoice { typed, ..ModelChoice::new("ai-gateway.vercel.sh/zai/glm-5.3") };
            fit(Lists::new(&m, &Clients::default()), &Offer::Endpoint("localhost:8080".into()), &mut choice);
            assert_eq!(choice.model, "localhost:8080/qwen3", "another endpoint's model gives way, typed or not");
        }
        assert_eq!(current, "ai-gateway.vercel.sh/zai/glm-5.3", "found in the endpoint's list, not a custom row");
        let vercel = &m.providers()[2];
        assert_eq!((group(vercel), vercel.name(), vercel.key(), model_label(&glm)), ("Vercel".to_owned(), "Vercel", "ai-gateway.vercel.sh", "GLM 5.3".to_owned()));
    }

    #[test]
    fn a_typed_slug_says_whose_model_it_is() {
        let why = "no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts";
        let m = models(Ok(claude()), Err(NoList::NoCredentials(why.into())));
        assert_eq!(m.callable("opus-5-5"), Ok(()));
        assert_eq!(m.callable("openai/gpt-6-luna"), Err(format!("openai/gpt-6-luna can't be called: {why}")));
        assert_eq!(m.callable("google/gemini-3"), Err("google/gemini-3: mirage calls Anthropic and OpenAI models, and models on a custom endpoint named by its host".into()));
        assert_eq!(models(Ok(claude()), Err(NoList::NotListed)).callable("gpt-6-luna"), Ok(()));
        assert_eq!(
            m.callable("ai-gateway.vercel.sh/zai/glm-5.3"),
            Err("ai-gateway.vercel.sh/zai/glm-5.3 can't be called: no endpoint for ai-gateway.vercel.sh is in the keys file: add it in Settings › Accounts".into())
        );
        assert_eq!(models(Ok(claude()), Err(NoList::Failed("timed out".into()))).callable("gpt-6-luna"), Ok(()));
        assert_eq!(whose(&m, &Offer::Apis, "opus-5-5"), "opus-5-5 is Anthropic's claude-opus-5-5");
        assert_eq!(whose(&m, &Offer::Apis, "anthropic/claude-opus-5-5"), "anthropic/claude-opus-5-5 is Anthropic's claude-opus-5-5");
        assert_eq!(whose(&m, &Offer::Apis, "gpt-6-luna"), "gpt-6-luna is OpenAI's gpt-6-luna. To call it, add an API key in Settings › Accounts");
        assert_eq!(provider_line(&m.providers()[1]), "No OpenAI models: add an API key in Settings › Accounts");
        assert_eq!(m.callable("gpt-6-luna"), Err(format!("gpt-6-luna can't be called: {why}")));
        assert_eq!(whose(&models(Ok(claude()), Ok(gpt())), &Offer::Apis, "o3"), "o3 is OpenAI's o3");
        assert_eq!(whose(&m, &Offer::Apis, "google/gemini-3"), "google/gemini-3: mirage calls Anthropic and OpenAI models, and models on a custom endpoint named by its host");
    }
}
