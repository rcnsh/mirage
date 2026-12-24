//! A model picked route first: where it is reached (its provider's API, a custom endpoint, or a
//! client), then that route's own models. The Run sheet's rows and its judge take a model this way.

use mirage_chat::choice::{Choosing, Walked};
use mirage_eval::Routed;
use mirage_eval::judges::{JudgeEngine, JudgeWith};
use mirage_model::{Api, Provider, names};
use rune::{El, Tx, col, row};
use rune_kit::{Kit, Menu, MenuItem, MenuState, Select, SelectAppearance, SelectOption};

use crate::backend::{Client, NoList, SignIn};
use crate::state::State;
use crate::theme::space;
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::engines;
use crate::ui::model_picker::{self, Lists, ModelChoice, Offer};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// Anthropic's or OpenAI's own API.
    Api(Provider),
    /// The custom endpoint at this host, from the keys file.
    Endpoint(String),
    Client(Client),
}

impl Route {
    pub fn engine(&self) -> JudgeEngine {
        match self {
            Route::Client(client) => client.engine(),
            Route::Api(_) | Route::Endpoint(_) => JudgeEngine::Api,
        }
    }

    pub fn offer(&self) -> Offer {
        match self {
            Route::Api(provider) => Offer::Api(provider.clone()),
            Route::Endpoint(host) => Offer::Endpoint(host.clone()),
            Route::Client(client) => Offer::Client(*client),
        }
    }

    /// The route `engine` reaches `model` by. A name no provider takes is Anthropic's API's, which
    /// Start refuses in its own words.
    pub fn of(engine: JudgeEngine, model: &str) -> Route {
        if let Some(client) = Client::of(engine) {
            return Route::Client(client);
        }
        match names::resolve(model).map_or(Provider::Anthropic, |(provider, _)| provider) {
            Provider::Endpoint(host) => Route::Endpoint(host),
            provider => Route::Api(provider),
        }
    }

    fn id(&self) -> String {
        match self {
            Route::Api(provider) => provider.as_str().to_owned(),
            Route::Endpoint(host) => format!("endpoint-{host}"),
            Route::Client(client) => client.engine().as_str().to_owned(),
        }
    }
}

/// What the route menu calls it: "Anthropic API", an endpoint's label, "Claude Code".
pub fn label(s: &State, route: &Route) -> String {
    match route {
        Route::Api(provider) => format!("{} API", provider.label()),
        Route::Endpoint(host) => s.settings.keys.endpoints.iter().find(|e| e.host == *host).and_then(|e| e.label.clone()).unwrap_or_else(|| host.clone()),
        Route::Client(client) => client.label().to_owned(),
    }
}

/// In the menu's order: the APIs, each endpoint in the keys file, then the clients.
pub fn routes(s: &State) -> Vec<Route> {
    let apis = [Provider::Anthropic, Provider::OpenAi].map(Route::Api);
    let endpoints = s.settings.keys.endpoints.iter().map(|e| Route::Endpoint(e.host.clone()));
    apis.into_iter().chain(endpoints).chain(Client::ALL.map(Route::Client)).collect()
}

/// Why nothing can run on `route` now, in words that say what to do. `None` while it can, or hasn't
/// said: Start asks again.
pub fn unusable(s: &State, route: &Route) -> Option<String> {
    let no_credentials = |p: &crate::backend::ProviderModels| match &p.list {
        Err(NoList::NoCredentials(why)) => Some(ui::sentence(why)),
        _ => None,
    };
    match route {
        Route::Api(provider) => s.models.providers().iter().find(|p| p.provider == *provider).and_then(no_credentials),
        Route::Endpoint(host) => s.models.providers().iter().find(|p| p.provider.host() == Some(host.as_str())).and_then(no_credentials),
        Route::Client(client) => match s.clients.usable(*client) {
            Some(Ok(SignIn::Out)) => Some(ui::sentence(&client.signed_out())),
            Some(Err(why)) => Some(format!("{} can't run here: {why}", client.label())),
            Some(Ok(SignIn::In { .. })) | None => None,
        },
    }
}

/// The APIs the endpoint at `host` serves, its first the one spoken unless another is picked.
pub fn apis(s: &State, host: &str) -> Vec<Api> {
    let apis = s.settings.keys.endpoints.iter().find(|e| e.host == host).map(|e| e.apis.clone()).unwrap_or_default();
    apis.into_iter()
        .filter_map(|api| match api {
            "messages" => Some(Api::Messages),
            "responses" => Some(Api::Responses),
            _ => None,
        })
        .collect()
}

/// `model` on its API as a new chat speaks to it: an endpoint's in `picked` where the endpoint serves it, else
/// in the endpoint's first API.
pub fn spoken(s: &State, model: String, picked: Option<Api>) -> Routed {
    let api = names::endpoint(&model).and_then(|(host, _)| {
        let served = apis(s, &host);
        picked.filter(|api| served.contains(api)).or(served.first().copied())
    });
    Routed { api, ..Routed::api(model) }
}

/// One model with its route. On the API side a model names its own route once one is typed (a slug
/// typed under the Anthropic API that names an OpenAI model is on the OpenAI API), so the route and the
/// model never disagree; until then the route is the one picked. `api` is the API an endpoint is spoken
/// to in, where it serves more than one.
#[derive(Clone, Debug)]
pub struct RouteRow {
    pub picked: Route,
    pub model: ModelChoice,
    pub api: Option<Api>,
    pub menu: MenuState,
    /// Its route was picked, so it no longer follows the one the app would take.
    pub chosen: bool,
}

impl RouteRow {
    pub fn new(route: Route, model: impl Into<String>) -> RouteRow {
        RouteRow { picked: route, model: ModelChoice::new(model), api: None, menu: MenuState::default(), chosen: false }
    }

    /// As the run named it.
    pub fn of(routed: &Routed) -> RouteRow {
        RouteRow { api: routed.api, ..RouteRow::new(Route::of(routed.engine, &routed.model), routed.model.trim()) }
    }

    /// `model` on the route the app would reach it by now: its API where that can call it, else the
    /// client that runs its provider's models, where that is signed in.
    pub fn settled(s: &State, model: &str) -> RouteRow {
        let engine = match engines::walk(s, &Choosing::Subject { with: JudgeWith::Automatic, model }) {
            Walked::Chosen { engine, .. } => engine,
            Walked::Waiting(_) | Walked::Refused(_) => JudgeEngine::Api,
        };
        RouteRow::new(Route::of(engine, model), model)
    }

    pub fn slug(&self) -> &str {
        self.model.slug()
    }

    /// The route its model is reached by.
    pub fn route(&self) -> Route {
        match self.picked.engine() {
            JudgeEngine::Api if !self.slug().trim().is_empty() => Route::of(JudgeEngine::Api, self.slug()),
            _ => self.picked.clone(),
        }
    }

    /// The API its endpoint is spoken to in: the one picked while the endpoint serves it, else None, the
    /// endpoint's first, as its toggle shows.
    pub fn speaking(&self, s: &State) -> Option<Api> {
        let Route::Endpoint(host) = self.route() else { return None };
        self.api.filter(|api| apis(s, &host).contains(api))
    }

    pub fn routed(&self, s: &State) -> Routed {
        Routed { model: self.slug().to_owned(), engine: self.route().engine(), api: self.speaking(s) }
    }

    /// Onto `route`, keeping the model where the route lists it, else on the route's first. A route with
    /// no list to fit onto leaves a slug to type, never a model it doesn't run.
    pub fn switch(&mut self, lists: Lists, route: Route) {
        if route != self.route() {
            self.api = None;
            self.model.custom = None;
        }
        self.picked = route;
        model_picker::fit(lists, &self.picked.offer(), &mut self.model);
        if Route::of(self.picked.engine(), self.slug()) != self.picked {
            self.model = ModelChoice { custom: Some(rune::TextEdit::new("")), ..ModelChoice::default() };
        }
    }
}

impl Choice for Api {
    const ALL: &'static [Api] = &[Api::Messages, Api::Responses];

    fn label(self) -> &'static str {
        match self {
            Api::Messages => "Anthropic Messages",
            Api::Responses => "OpenAI Responses",
        }
    }
}

/// The widths of a route row's columns: the route menu, a reasoning level and a remove button. The
/// model takes the rest, with `GAP` between them.
pub const ROUTE_WIDTH: f32 = 150.0;
pub const LEVEL_WIDTH: f32 = 110.0;
pub const REMOVE_WIDTH: f32 = 26.0;
pub const GAP: f32 = 6.0;

/// What each column of the route rows below says, as the heading of the field they make.
pub fn heads(k: &Kit, level: bool, remove: bool) -> El {
    let head = |name: &str| ui::label(k, name.to_owned());
    let mut line = row().w_full().gap(GAP).child(col().w(ROUTE_WIDTH).shrink().min_w(0.0).child(head("Route"))).child(col().grow(1.0).shrink().w(0.0).child(head("Model")));
    if level {
        line = line.child(col().w(LEVEL_WIDTH).shrink().min_w(0.0).child(head("Reasoning level")));
    }
    if remove {
        line = line.child(col().w(REMOVE_WIDTH));
    }
    line
}

/// The route's menu: its trigger reads as the model picker beside it does.
#[allow(clippy::too_many_arguments)]
pub fn menu<L, P>(s: &State, k: &Kit, layer: &mut Vec<El>, key: &str, current: &Route, state: &MenuState, lens: L, pick: P) -> El
where
    L: for<'a> Fn(&'a mut State) -> &'a mut MenuState + 'static,
    P: Fn(&mut State, Route) + Clone + 'static,
{
    let shown = label(s, current);
    let trigger =
        Select::options(format!("{key}-field"), vec![SelectOption::new(current.id(), shown)]).current(Some(&current.id())).label("Route").appearance(SelectAppearance::Field).fill().trigger(k);
    let mut m = Menu::new(key.to_owned()).trigger(trigger).open_state(state, lens).min_width(220.0);
    let mut after_apis = false;
    for route in routes(s) {
        if matches!(route, Route::Client(_)) && !after_apis {
            m = m.separator();
            after_apis = true;
        }
        let mut item = MenuItem::new(label(s, &route)).key(format!("{key}-{}", route.id())).checked(route == *current);
        if let Route::Endpoint(host) = &route {
            item = item.description(host.clone());
        }
        match unusable(s, &route) {
            Some(why) => item = item.aria_disabled(true).help(why),
            None => {
                let pick = pick.clone();
                item = item.on_select(move |s: &mut State| pick(s, route.clone()));
            }
        }
        m = m.item(item);
    }
    m.build(k, layer)
}

/// "Speak to it as": only on an endpoint's route, where the endpoint serves both APIs. `picked` is the
/// API picked, if any; `pick` sets it.
pub fn api_control(s: &State, k: &Kit, key: String, route: &Route, picked: Option<Api>, pick: impl Fn(&mut State, Api) + Clone + 'static) -> Option<El> {
    let control = api_segments(s, k, key, route, picked, pick)?;
    Some(row().w_full().gap(space::S).items_center().child(ui::faint(k, API_LABEL)).child(control))
}

pub const API_LABEL: &str = "Speak to it as";

/// [`api_control`]'s control alone, for a form that names it as a field.
pub fn api_segments(s: &State, k: &Kit, key: String, route: &Route, picked: Option<Api>, pick: impl Fn(&mut State, Api) + Clone + 'static) -> Option<El> {
    let Route::Endpoint(host) = route else { return None };
    let served = apis(s, host);
    if served.len() < 2 {
        return None;
    }
    let speaking = picked.filter(|api| served.contains(api)).unwrap_or(served[0]);
    Some(choice::segmented(speaking).label(API_LABEL).fit().on_pick(move |s: &mut State, i, _: &mut Tx| pick(s, Api::at(i))).build(k).key(key))
}
