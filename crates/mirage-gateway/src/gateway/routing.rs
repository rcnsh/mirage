//! Routing: who a request is from, what each rule targets, and which rule applies to a request.
//!
//! A request comes from a [`Who`]: the *connection* its client was launched with and, where the
//! client names one, the *conversation* inside it. A [`Rule`] attaches one web of an environment
//! to a *target* ([`Target`]): everyone, a connection, or a conversation. The most specific rule
//! applies, and the *tier* ([`Tier`]) says which one answered: the conversation rule, else the
//! connection rule, else the default rule.
//!
//! An arm gives its target ([`Aim::Target`]), which is stored as given, or a name alone
//! ([`Aim::Name`], what clients from before targets send), which is read from what has been seen.
//! The client under test chooses its conversation id and the connection it claims, so only a
//! given target is out of its reach; [`Routing::readings`] says what a name could be, for a caller
//! that has only a name.
//!
//! [`Routing`] holds that as plain state: the saved connections, the rules, and the conversations
//! seen. It does no I/O and reads no clock (a caller passes the time), so every answer is a
//! function of the requests noted and the rules armed. It lives inside the gateway's state, under
//! the gateway's one lock, which is what keeps a change here in step with the webs and the
//! WebFetch calls kept beside it.
//!
//! It also owns a connection's lifetime (saved when made or first used, forgotten with its
//! conversations and their rules, never saved or listed when mirage lent it to a chat turn) and
//! what `gateway.json` keeps ([`Saved`]). "Session" is only the wire's word for a rule's target
//! and for a conversation's row (`X-Mirage-Session`, `--session`, the `session` key,
//! `/mirage/api/sessions`).

use std::sync::Arc;

use http::HeaderMap;
use indexmap::IndexMap;
use mirage_core::Variant;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

/// The header a client names its connection in (a base URL's `/c/<name>` is read into it).
pub const SESSION_HEADER: &str = "x-mirage-session";
/// The header Claude Code names its conversation in.
const CONVERSATION_HEADER: &str = "x-claude-code-session-id";
/// The header Codex names its session in on `/responses`: the root thread's id, and a new one
/// for a fork.
const CODEX_SESSION_HEADER: &str = "session-id";
/// Codex's metadata for a turn, as JSON. Its `session_id` is the same session, on every request.
const CODEX_TURN_HEADER: &str = "x-codex-turn-metadata";
/// The header Codex adds to a request it makes beside the conversation (compaction, review,
/// memory), with the name of what makes it.
const CODEX_SIDE_HEADER: &str = "x-openai-subagent";

/// Which API a request speaks: Anthropic's, or OpenAI's (the Responses API and what Codex calls
/// beside it). A client says which in its base URL's path: one under
/// [`OPENAI_PREFIX`](crate::clientenv::OPENAI_PREFIX) is OpenAI's, and every other is Anthropic's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    #[default]
    Anthropic,
    OpenAi,
}

impl Api {
    /// The API a request for `path` speaks, `path` being what is left of its normal form
    /// ([`crate::path::normal`]) once the connection's prefix is off.
    pub fn of_path(path: &str) -> Api {
        match path.strip_prefix(crate::clientenv::OPENAI_PREFIX) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => Api::OpenAi,
            _ => Api::Anthropic,
        }
    }

    /// Who a request of this API is from: the connection in `X-Mirage-Session` for both, and the
    /// conversation where each API's clients name it ([`who`] for Anthropic's).
    ///
    /// Codex names its session in the `session-id` header on `/responses` and in the body's `id`
    /// on `/alpha/search`, which carries no such header; `x-codex-turn-metadata`'s `session_id`
    /// is the same id, read when neither is there. A fork is a new session, so a new
    /// conversation. A client that sends none of them is its connection, as an Anthropic client
    /// that names no conversation is.
    pub fn who(self, headers: &HeaderMap, body: Option<&Value>) -> Who {
        match self {
            Api::Anthropic => who(headers, body),
            Api::OpenAi => {
                let named = |v: &Value| v.as_str().filter(|id| !id.is_empty()).map(str::to_string);
                let from_body = || named(body?.get("id")?);
                let from_turn = || named(serde_json::from_str::<Value>(&header(headers, CODEX_TURN_HEADER)?).ok()?.get("session_id")?);
                let conversation = header(headers, CODEX_SESSION_HEADER).or_else(from_body).or_else(from_turn);
                Who { connection: self::named(header(headers, SESSION_HEADER)), conversation: self::named(conversation) }
            }
        }
    }

    pub(crate) fn is_anthropic(&self) -> bool {
        *self == Api::Anthropic
    }
}

/// Whether an OpenAI request is one Codex makes beside the conversation (compaction, review,
/// memory): it carries `x-openai-subagent`, and what it sends is never the conversation so far.
pub(crate) fn codex_side_call(headers: &HeaderMap) -> bool {
    headers.contains_key(CODEX_SIDE_HEADER)
}

/// A rule: one web of an environment, attached to a target.
///
/// `session`, `kind` and `connection` are the target as the wire and `gateway.json` spell it;
/// what they add up to is [`Target`], which only [`Routing`] works out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    /// The environment directory, absolute.
    pub environment: String,
    pub variant: Variant,
    /// The target's name: a connection's name or a conversation's id. `None` targets everyone.
    pub session: Option<String>,
    /// What `session` names, when the rule was armed with its target given ([`Aim::Target`]).
    /// `None` for the default rule and for a rule armed by name alone, whose target routing reads
    /// from its name, its connection and what it has seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<TargetKind>,
    /// Set when mirage armed it for itself (a chat turn); disarming everything leaves it.
    pub owner: Option<String>,
    /// The connection a conversation's rule is on, once the conversation is seen on one (or as
    /// its target gave it): kept with the rule, so after a restart (before the conversation is
    /// seen again) the rule still applies only there, still puts that connection under test, and
    /// still goes when the connection is removed. `None` for a connection's rule, the default
    /// rule, and a conversation's rule until its conversation is seen on a connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
}

/// What a rule armed with its target given names: a connection, or a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Connection,
    Conversation,
}

/// A rule's target as it is stored.
enum Stored<'a> {
    Everyone,
    /// A name armed alone, with no connection beside it: a connection's rule, or a
    /// conversation's rule that isn't on a connection yet, whichever what was seen makes it.
    Named(&'a str),
    /// A connection's rule, armed as one.
    Connection(&'a str),
    /// A conversation's rule armed as one, not on a connection yet.
    Waiting(&'a str),
    /// A conversation's rule on a connection: the one its target gave, or the one the
    /// conversation was seen on.
    Placed {
        conversation: &'a str,
        connection: &'a str,
    },
}

impl Rule {
    fn stored(&self) -> Stored<'_> {
        match (self.session.as_deref(), self.kind, self.connection.as_deref()) {
            (None, ..) => Stored::Everyone,
            (Some(name), Some(TargetKind::Connection), _) => Stored::Connection(name),
            (Some(conversation), _, Some(connection)) => Stored::Placed { conversation, connection },
            (Some(name), Some(TargetKind::Conversation), None) => Stored::Waiting(name),
            (Some(name), None, None) => Stored::Named(name),
        }
    }

    /// The connection a conversation's rule is placed on.
    fn placed_on(&self) -> Option<&str> {
        match self.stored() {
            Stored::Placed { connection, .. } => Some(connection),
            _ => None,
        }
    }

    /// Whether it is connection `name`'s rule: armed as one, or by that name alone.
    fn for_connection(&self, name: &str) -> bool {
        matches!(self.stored(), Stored::Named(n) | Stored::Connection(n) if n == name)
    }

    /// Whether mirage armed it for a chat turn of its own ([`Routing::arm`] with an owner).
    fn lent(&self) -> bool {
        self.owner.is_some()
    }
}

/// Whether arming `target` replaces `rule` (see [`Routing::arm`]).
fn replaced_by(rule: &Rule, target: &Target) -> bool {
    match (rule.stored(), target) {
        (Stored::Everyone, Target::Everyone) => true,
        (Stored::Named(n) | Stored::Connection(n), Target::Connection { name }) => n == name,
        (Stored::Named(n) | Stored::Waiting(n), Target::Conversation { name, .. }) => n == name,
        (Stored::Placed { conversation, connection }, Target::Conversation { name, connection: on }) => conversation == name && on.as_deref().is_none_or(|on| on == connection),
        _ => false,
    }
}

/// What a rule targets: what the control API lists for each rule, and what an arm can give
/// ([`Aim::Target`]).
///
/// A rule armed with its target is that target, whatever is seen before or after: a connection's
/// rule is the connection's, and a conversation's applies only to that conversation (only on its
/// connection, when it has one). A conversation's rule with no connection answers that
/// conversation on any connection, puts no connection under test, and is placed for good on the
/// connection its conversation's next request comes in on.
///
/// A rule armed with a name alone is a conversation's when it is placed on a connection or a
/// conversation of that name has been seen, and a connection's otherwise. Armed before its
/// conversation is seen, it therefore reads as a connection's until then: it answers a
/// conversation of that name on any connection, puts no connection but one of that name under
/// test, and is placed on the first connection the conversation is seen on, for good.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    Everyone,
    Connection {
        name: String,
    },
    /// `name` is the conversation's id; `connection` the connection it is on, once known.
    Conversation {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
    },
}

impl Target {
    /// The name it is armed under (a rule's `session`): `None` for everyone.
    pub fn name(&self) -> Option<&str> {
        match self {
            Target::Everyone => None,
            Target::Connection { name } | Target::Conversation { name, .. } => Some(name),
        }
    }

    /// Why it can't be armed: an empty name or connection names nothing.
    pub fn check(&self) -> Result<(), String> {
        match self {
            Target::Connection { name } | Target::Conversation { name, .. } if name.is_empty() => Err("a target's name can't be empty".into()),
            Target::Conversation { connection: Some(c), .. } if c.is_empty() => Err("a conversation's connection can't be empty; leave it out for none".into()),
            _ => Ok(()),
        }
    }
}

/// What an arm names: a name routing reads as a connection or a conversation from what it has
/// seen (`None`: everyone), as clients from before targets did, or the target itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aim<'a> {
    Name(Option<&'a str>),
    Target(&'a Target),
}

/// Which of the three rules that can apply to a request answered: the conversation rule, else the
/// connection rule, else the default rule (the one that targets everyone).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Conversation,
    Connection,
    Default,
}

/// The rule that applies to a request, and the tier it answered at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub rule: Rule,
    pub tier: Tier,
}

/// A rule as the control API lists it: the rule, and what it targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleRow {
    #[serde(flatten)]
    pub rule: Rule,
    pub target: Target,
}

/// Who a request is from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize)]
pub struct Who {
    /// The connection the client was launched with: `X-Mirage-Session`, or the proxy's username.
    pub connection: Option<String>,
    /// The conversation inside it, where the client names one: Claude Code's session id, or
    /// Codex's.
    pub conversation: Option<String>,
}

impl Who {
    /// A client known only by its connection.
    pub fn connection(name: Option<&str>) -> Who {
        Who { connection: name.map(str::to_string), conversation: None }
    }

    /// The id its web, its log and its [`Conversation`] are kept under: the conversation's where
    /// there is one, else the connection's name.
    pub fn key(&self) -> Option<&str> {
        self.conversation.as_deref().or(self.connection.as_deref())
    }
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty()).map(str::to_string)
}

/// A connection's or a conversation's name, as a client gave it. `.` and `..` name nothing: the
/// control API reads a name from a path (`/mirage/api/sessions/<id>/messages`), where those two
/// are steps and never a segment ([`crate::path::normal`]), so a client that took one for its
/// conversation would be listed and couldn't be read. It is its connection instead, as a client
/// that names none is.
fn named(name: Option<String>) -> Option<String> {
    name.filter(|name| !matches!(name.as_str(), "." | ".."))
}

/// Who an Anthropic API request is from ([`Api::who`] reads either API's): the connection in
/// `X-Mirage-Session`, and the conversation in Claude Code's `X-Claude-Code-Session-Id`.
///
/// A client with no connection may name its conversation in `metadata.user_id`'s `session_id`
/// instead. One with a connection isn't split on it: side calls (a WebFetch summary) carry no
/// metadata, and must land in the same conversation as the turn that made them.
pub fn who(headers: &HeaderMap, body: Option<&Value>) -> Who {
    let connection = named(header(headers, SESSION_HEADER));
    let from_metadata = || {
        let user_id = body?.get("metadata")?.get("user_id")?.as_str()?;
        serde_json::from_str::<Value>(user_id).ok()?.get("session_id")?.as_str().map(str::to_string)
    };
    let conversation = named(header(headers, CONVERSATION_HEADER).or_else(|| if connection.is_none() { from_metadata() } else { None }));
    Who { connection, conversation }
}

/// A conversation the gateway has seen: one a client named, or all the requests of a connection
/// whose client names none.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Conversation {
    /// The conversation's id, else the connection's name ([`Who::key`]).
    pub id: String,
    pub connection: Option<String>,
    pub conversation: Option<String>,
    /// The client's user agent.
    pub client: String,
    /// The first user prompt that isn't tagged context, cut to 200 characters.
    pub first_prompt: String,
    /// Seconds since the epoch.
    pub first_seen: f64,
    pub last_seen: f64,
    pub requests: u64,
    /// Requests answered from the fake web.
    pub served: u64,
    /// URLs whose page the client's own cache held from another web or an earlier edit, where the
    /// web it is on now serves a failure, so nothing could replace it: its fetch of the page was
    /// refused, and a comparison through this conversation can't be trusted until its client
    /// restarts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stale: Vec<String>,
    /// The API `messages` is in the shape of: the latest main request's. Left out of the control
    /// API's row for Anthropic's.
    #[serde(skip_serializing_if = "Api::is_anthropic")]
    pub api: Api,
    /// The latest main request's conversation so far, as the client sent it: a Messages API
    /// request's `messages`, or a Responses API request's `input` items (`api` says which).
    /// Shared, so listing conversations never copies a long history.
    #[serde(skip)]
    pub messages: Arc<Vec<Value>>,
    /// That request's `instructions`, when it is a Responses API request with some. No reader
    /// shows them: a conversation's turns leave the system prompt out, as they do a Messages
    /// request's `system`.
    #[serde(skip)]
    pub instructions: Option<Arc<str>>,
}

impl Conversation {
    /// Who its requests are from.
    pub fn who(&self) -> Who {
        Who { connection: self.connection.clone(), conversation: self.conversation.clone() }
    }

    /// What a rule of its own targets: this conversation on the connection it was seen on (on
    /// none for a client that names no connection), or the connection itself for a client that
    /// names no conversation, whose requests are all the connection's.
    pub fn own_target(&self) -> Target {
        match &self.conversation {
            Some(id) => Target::Conversation { name: id.clone(), connection: self.connection.clone() },
            None => Target::Connection { name: self.id.clone() },
        }
    }
}

/// A conversation with the rule that applies to it now and the tier that rule answered at. The
/// control API lists it as the conversation's fields, `rule` (the rule's id) and `tier`, both
/// null when no rule applies.
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationRow {
    pub conversation: Conversation,
    pub route: Option<Route>,
}

impl ConversationRow {
    /// Whether a rule of its own applies to it, not one it inherits.
    pub fn own_rule(&self) -> bool {
        self.route.as_ref().is_some_and(|r| r.tier == Tier::Conversation)
    }
}

impl Serialize for ConversationRow {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            #[serde(flatten)]
            conversation: &'a Conversation,
            rule: Option<&'a str>,
            tier: Option<Tier>,
        }
        let route = self.route.as_ref();
        Wire { conversation: &self.conversation, rule: route.map(|r| r.rule.id.as_str()), tier: route.map(|r| r.tier) }.serialize(serializer)
    }
}

/// A conversation with a rule of its own and no row that rule answers: one placed on a
/// connection, with no row among that connection's conversations, or one armed as a
/// conversation's on no connection ([`RoutingView::waiting`]), with no row of its id anywhere. A
/// placed rule is saved with its connection, so it applies there, and puts that connection under
/// test, whether or not the conversation has a row.
///
/// The gateway keeps one row per conversation id ([`Who::key`]), under the connection the id was
/// first seen on, so a missing row means one of two things, which `seen_elsewhere` tells apart.
///
/// The control API lists a placed one under its connection's `unseen` as `id`, `connection`,
/// `rule` (the rule's id), `tier` and `seen_elsewhere`: the keys a seen conversation has for the
/// first four, and none of what a seen one counts (`first_seen`, `requests` and the rest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnseenConversation {
    /// The conversation's id.
    pub id: String,
    /// The connection its rule is placed on; `None` for a rule on no connection yet.
    pub connection: Option<String>,
    /// Its own rule, which answers it at [`Tier::Conversation`].
    pub rule: Rule,
    /// `false`: nothing has made a request under this id since the gateway started, so this
    /// conversation hasn't. `true`: the id has a row that isn't this connection's (it was first
    /// seen on another connection, on none, or as a connection's name), which counts every
    /// request under the id, so the gateway can't tell whether this conversation has made any.
    pub seen_elsewhere: bool,
}

impl Serialize for UnseenConversation {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            id: &'a str,
            connection: Option<&'a str>,
            rule: &'a str,
            tier: Tier,
            seen_elsewhere: bool,
        }
        Wire { id: &self.id, connection: self.connection.as_deref(), rule: &self.rule.id, tier: Tier::Conversation, seen_elsewhere: self.seen_elsewhere }.serialize(serializer)
    }
}

/// A named connection: what a client is launched with (`mirage gateway env --session NAME`), and
/// what an environment is attached to for every conversation on it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    pub name: String,
    /// Seconds since the epoch.
    pub created: f64,
}

/// A connection as the control API lists it: saved ones, and ones only seen in requests or named
/// by a rule.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConnectionRow {
    pub name: String,
    /// Saved in `gateway.json` (made with New or the API, or by a client's first request), not
    /// only named by a rule.
    pub saved: bool,
    /// The connection rule: the one attached to the connection itself.
    pub rule: Option<Rule>,
    /// Its conversations seen since the gateway started, most recent first, each with the rule
    /// that applies to it.
    pub conversations: Vec<ConversationRow>,
    /// Its conversations that have a rule of their own placed here and no row in
    /// `conversations`, in the order their rules were armed. Left out of the control API's row
    /// when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unseen: Vec<UnseenConversation>,
}

/// Everything the gateway routes, read at one moment: no rule, connection or conversation in it
/// is from before or after any other. Every rule a user armed is in it: the default rule, a
/// connection's on its row (a rule armed by a name alone that nothing has been seen under reads
/// as a connection's, so it has a row of that name), and a conversation's with its conversation,
/// whether that has a row ([`ConversationRow`]) or not ([`UnseenConversation`], under its
/// connection or in `waiting`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RoutingView {
    /// The default rule, when one is armed.
    pub default: Option<Rule>,
    pub connections: Vec<ConnectionRow>,
    /// Conversations from clients that name no connection, most recent first.
    pub loose: Vec<ConversationRow>,
    /// Conversations whose own rule was armed as a conversation's on no connection, and which
    /// have no row that rule answers, in the order their rules were armed.
    pub waiting: Vec<UnseenConversation>,
}

impl RoutingView {
    pub fn connection(&self, name: &str) -> Option<&ConnectionRow> {
        self.connections.iter().find(|c| c.name == name)
    }

    /// What connection `name` reads (`None`: a client on no connection), which is what each of
    /// its conversations reads without a rule of its own: the connection rule, else the default
    /// rule.
    pub fn inherited(&self, name: Option<&str>) -> Option<Route> {
        let connection = name.and_then(|n| self.connection(n)).and_then(|c| c.rule.clone());
        connection.map(|rule| Route { rule, tier: Tier::Connection }).or_else(|| self.default.clone().map(|rule| Route { rule, tier: Tier::Default }))
    }
}

/// What `gateway.json` keeps: the saved connections and the rules a user armed.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Saved {
    #[serde(default)]
    pub(crate) connections: Vec<Connection>,
    #[serde(default)]
    pub(crate) rules: Vec<Rule>,
}

/// A request [noted](Routing::note).
pub(crate) struct Noted<'a> {
    /// The conversation it belongs to, counted.
    pub(crate) conversation: &'a mut Conversation,
    /// Whether this is the conversation's first request.
    pub(crate) first: bool,
    /// Whether it changed what `gateway.json` keeps (its connection is saved, or a rule is placed
    /// on it).
    pub(crate) changed: bool,
}

/// What [removing a connection](Routing::remove_connection) took.
pub(crate) struct Removed {
    /// Whether there was anything to remove.
    pub(crate) found: bool,
    /// The ids of the conversations forgotten with it, whose webs and calls go too.
    pub(crate) conversations: Vec<String>,
}

/// The gateway's routing state (see the [module](self)).
#[derive(Default)]
pub(crate) struct Routing {
    /// The saved connections, in the order they were made.
    connections: IndexMap<String, Connection>,
    /// The rules, in the order they were armed.
    rules: Vec<Rule>,
    /// The conversations seen, by [`Who::key`], in the order they were first seen.
    conversations: IndexMap<String, Conversation>,
    /// Each conversation id a client named, with every connection it was named on (`None`: on
    /// none). A row is kept per id alone, under what it was first seen on, so this is what tells
    /// an id seen on two connections apart ([`readings`](Self::readings)).
    sightings: IndexMap<String, Vec<Option<String>>>,
}

impl Routing {
    /// The routing a gateway starts with from what `gateway.json` kept: its connections and
    /// rules as saved (each rule with its id and its connection), and no conversations. A rule
    /// whose environment is gone stays, and serves nothing until it loads again.
    ///
    /// A rule saved by its name alone, on no connection, whose name is a saved connection's is
    /// that connection's rule from here on ([`TargetKind::Connection`]): it read as one when it
    /// was saved, and left to its name a client on another connection could send a conversation
    /// of that name and take it. One whose name is no saved connection's stays read from its name,
    /// since it may be waiting for a conversation.
    pub(crate) fn restored(saved: Saved) -> Routing {
        let connections: IndexMap<String, Connection> = saved.connections.into_iter().map(|c| (c.name.clone(), c)).collect();
        let said = |mut rule: Rule| {
            if matches!(rule.stored(), Stored::Named(name) if connections.contains_key(name)) {
                rule.kind = Some(TargetKind::Connection);
            }
            rule
        };
        let rules = saved.rules.into_iter().filter(|r| !r.lent()).map(said).collect();
        Routing { connections, rules, conversations: IndexMap::new(), sightings: IndexMap::new() }
    }

    /// What `gateway.json` keeps of it: the saved connections and the user's rules.
    pub(crate) fn saved(&self) -> Saved {
        Saved { connections: self.connections.values().cloned().collect(), rules: self.user_rules() }
    }

    /// Counts a request from `who` at `now` (seconds since the epoch); `None` for a client that
    /// names neither a connection nor a conversation, which isn't tracked.
    ///
    /// The first request on a connection saves it, as making it would, unless mirage lent it to
    /// one of its own turns or its name isn't one a client can be launched with. A conversation's
    /// rule on no connection yet is placed on this one: one armed as a conversation's, and one
    /// armed by its name alone unless the conversation is named like this connection (whose rule
    /// that name then reads as).
    pub(crate) fn note(&mut self, who: &Who, now: f64) -> Option<Noted<'_>> {
        let key = who.key()?;
        let mut changed = false;
        if let Some(name) = who.connection.as_deref()
            && !self.connections.contains_key(name)
            && !self.lent(name)
            && crate::clientenv::check_session(name).is_ok()
        {
            self.connections.insert(name.to_string(), Connection { name: name.to_string(), created: now });
            changed = true;
        }
        if let (Some(conversation), Some(connection)) = (who.conversation.as_deref(), who.connection.as_deref()) {
            let waits = |r: &Rule| match r.stored() {
                Stored::Named(name) => name == conversation && conversation != connection,
                Stored::Waiting(name) => name == conversation,
                _ => false,
            };
            for rule in self.rules.iter_mut().filter(|r| waits(r)) {
                rule.connection = Some(connection.to_string());
                changed = true;
            }
        }
        if let Some(conversation) = who.conversation.as_deref() {
            let on = self.sightings.entry(conversation.to_string()).or_default();
            if !on.contains(&who.connection) {
                on.push(who.connection.clone());
            }
        }
        let first = !self.conversations.contains_key(key);
        let conversation = self.conversations.entry(key.to_string()).or_insert_with(|| Conversation {
            id: key.to_string(),
            connection: who.connection.clone(),
            conversation: who.conversation.clone(),
            first_seen: now,
            ..Default::default()
        });
        conversation.last_seen = now;
        conversation.requests += 1;
        Some(Noted { conversation, first, changed })
    }

    /// Arms what `aim` names with a rule `id` for one web of `environment`. `owner` marks a rule
    /// mirage arms for a chat turn of its own, whose target is a connection lent to that turn.
    ///
    /// A target is stored as it is given, and replaces the rules with the same target: for a
    /// conversation's on a connection, that conversation's rule there and its rule on no
    /// connection; for a conversation's on none, every rule of that conversation's. Either kind
    /// also replaces a rule armed by that name alone, which may read as either.
    ///
    /// A conversation's target that names no connection is placed at once on the connection the
    /// conversation was first seen on, so no later request moves it: a client on another
    /// connection that sends the same id next would otherwise take the rule, and the first
    /// connection out from under test. One whose conversation is unseen, or was first seen on no
    /// connection, waits for its next request ([`note`](Self::note)). A connection lent to a chat
    /// turn doesn't count as a place it was seen.
    ///
    /// A name alone (a connection's name or a conversation's id; `None`: everyone) replaces any
    /// rule armed with the same name, and a conversation seen on a connection gets its rule
    /// placed there.
    pub(crate) fn arm(&mut self, id: String, environment: String, variant: Variant, aim: Aim<'_>, owner: Option<&str>) -> Rule {
        let owner = owner.map(str::to_string);
        let rule = match aim {
            Aim::Name(name) => {
                let seen_on = |name: &str| self.conversations.values().find(|x| x.conversation.as_deref() == Some(name) && x.connection.as_deref() != Some(name)).and_then(|x| x.connection.clone());
                self.rules.retain(|r| r.session.as_deref() != name);
                Rule { id, environment, variant, session: name.map(str::to_string), kind: None, owner, connection: name.and_then(seen_on) }
            }
            Aim::Target(target) => {
                self.rules.retain(|r| !replaced_by(r, target));
                let (kind, connection) = match target {
                    Target::Everyone => (None, None),
                    Target::Connection { .. } => (Some(TargetKind::Connection), None),
                    Target::Conversation { name, connection } => {
                        // A chat turn's lent connection goes with the turn, so it is no place for a user's rule.
                        let stays = |on: &&Option<String>| !on.as_deref().is_some_and(|c| self.lent(c));
                        let first_seen_on = || self.sightings.get(name).and_then(|on| on.iter().find(stays).cloned().flatten());
                        (Some(TargetKind::Conversation), connection.clone().or_else(first_seen_on))
                    }
                };
                Rule { id, environment, variant, session: target.name().map(str::to_string), kind, owner, connection }
            }
        };
        self.rules.push(rule.clone());
        rule
    }

    /// Removes one rule, or every rule a user armed (`None`), leaving the ones lent to chat
    /// turns. Returns how many went.
    pub(crate) fn disarm(&mut self, id: Option<&str>) -> usize {
        let before = self.rules.len();
        match id {
            None => self.rules.retain(Rule::lent),
            Some(id) => self.rules.retain(|r| r.id != id),
        }
        before - self.rules.len()
    }

    /// Ends a lent rule: it goes, and so do the conversations seen on the connection it was lent
    /// for, whose client went with the turn. Returns the ids of those conversations, whose
    /// WebFetch calls go too.
    pub(crate) fn release(&mut self, rule: &Rule) -> Vec<String> {
        self.rules.retain(|r| r.id != rule.id);
        let Some(name) = rule.session.as_deref() else { return Vec::new() };
        let gone: Vec<String> = self.conversations.iter().filter(|(id, x)| *id == name || x.connection.as_deref() == Some(name)).map(|(id, _)| id.clone()).collect();
        self.conversations.retain(|id, _| !gone.contains(id));
        self.forget_sightings(name);
        gone
    }

    /// Forgets every conversation id seen on connection `name`, as seen there.
    fn forget_sightings(&mut self, name: &str) {
        for on in self.sightings.values_mut() {
            on.retain(|c| c.as_deref() != Some(name));
        }
        self.sightings.retain(|_, on| !on.is_empty());
    }

    /// The rules, in the order they were armed.
    pub(crate) fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// The rules a user armed: every rule but those lent to chat turns.
    pub(crate) fn user_rules(&self) -> Vec<Rule> {
        self.rules.iter().filter(|r| !r.lent()).cloned().collect()
    }

    /// The rules, each with what it targets.
    pub(crate) fn rule_rows(&self) -> Vec<RuleRow> {
        self.rules.iter().map(|r| RuleRow { rule: r.clone(), target: self.target(r) }).collect()
    }

    /// What `rule` targets now (see [`Target`]).
    pub(crate) fn target(&self, rule: &Rule) -> Target {
        match rule.stored() {
            Stored::Everyone => Target::Everyone,
            Stored::Placed { conversation, connection } => Target::Conversation { name: conversation.to_string(), connection: Some(connection.to_string()) },
            // A conversation that shares its connection's name doesn't make the name a conversation's.
            Stored::Named(name) if self.conversations.values().any(|x| x.conversation.as_deref() == Some(name) && x.connection.as_deref() != Some(name)) => {
                Target::Conversation { name: name.to_string(), connection: None }
            }
            Stored::Named(name) => Target::Connection { name: name.to_string() },
            Stored::Connection(name) => Target::Connection { name: name.to_string() },
            Stored::Waiting(name) => Target::Conversation { name: name.to_string(), connection: None },
        }
    }

    /// What `name` could name, as the gateway knows it now: connection `name` when one of that
    /// name is listed ([`connections`](Self::connections)), and conversation `name` on each
    /// connection a client named that conversation on or a user's rule for it is placed on, and
    /// on none when a client named it on no connection or a user's rule for it is on none. The
    /// order is fixed: the connection first, then the conversations by connection name, the one
    /// on none last. Connections lent to mirage's own turns are left out.
    ///
    /// A client chooses its own conversation id, so a caller arms a name by itself only when it
    /// has exactly one reading, and asks which otherwise.
    pub(crate) fn readings(&self, name: &str) -> Vec<Target> {
        let sighted = self.sightings.get(name).into_iter().flatten().cloned();
        let ruled = self.rules.iter().filter(|r| !r.lent()).filter_map(|r| match r.stored() {
            Stored::Placed { conversation, connection } if conversation == name => Some(Some(connection.to_string())),
            Stored::Waiting(conversation) if conversation == name => Some(None),
            _ => None,
        });
        let mut on: Vec<Option<String>> = Vec::new();
        for connection in sighted.chain(ruled) {
            if !on.contains(&connection) && !connection.as_deref().is_some_and(|c| self.lent(c)) {
                on.push(connection);
            }
        }
        on.sort_by(|a, b| (a.is_none(), a).cmp(&(b.is_none(), b)));
        let connection = self.connections().iter().any(|row| row.name == name).then(|| Target::Connection { name: name.to_string() });
        connection.into_iter().chain(on.into_iter().map(|connection| Target::Conversation { name: name.to_string(), connection })).collect()
    }

    /// The rule that applies to `who` and its tier: the conversation rule (one placed on another
    /// connection doesn't apply), else the connection rule, else the default rule. A rule armed by
    /// a name alone, naming the connection `who` is on, is its connection rule, whatever its
    /// conversation is called; a rule armed as a conversation's never is.
    pub(crate) fn applies(&self, who: &Who) -> Option<(&Rule, Tier)> {
        let conversation = who.conversation.as_deref().and_then(|c| {
            self.first(Tier::Conversation, |stored| match stored {
                Stored::Placed { conversation, connection } => conversation == c && who.connection.as_deref() == Some(connection),
                Stored::Named(name) => name == c && who.connection.as_deref() != Some(name),
                Stored::Waiting(name) => name == c,
                Stored::Everyone | Stored::Connection(_) => false,
            })
        });
        let connection = || who.connection.as_deref().and_then(|c| self.rules.iter().find(|r| r.for_connection(c)).map(|r| (r, Tier::Connection)));
        conversation.or_else(connection).or_else(|| self.first(Tier::Default, |stored| matches!(stored, Stored::Everyone)))
    }

    /// The first rule armed whose stored target `matches`, as the answer of `tier`.
    fn first(&self, tier: Tier, matches: impl Fn(Stored<'_>) -> bool) -> Option<(&Rule, Tier)> {
        self.rules.iter().find(|r| matches(r.stored())).map(|r| (r, tier))
    }

    /// [`applies`](Self::applies), as a value of its own.
    pub(crate) fn route(&self, who: &Who) -> Option<Route> {
        self.applies(who).map(|(rule, tier)| Route { rule: rule.clone(), tier })
    }

    /// Saves a connection named `name`, made at `now`; one that exists is left as it is.
    pub(crate) fn add_connection(&mut self, name: &str, now: f64) -> Connection {
        self.connections.entry(name.to_string()).or_insert_with(|| Connection { name: name.to_string(), created: now }).clone()
    }

    /// Forgets connection `name`, saved or only seen: its saved entry, the conversations seen on
    /// it, and the user's rules on it or on those conversations. A rule armed by a name alone goes
    /// when that name is the connection's or one of those conversations' ids; one armed with its
    /// target goes when it is the connection's or is placed on it, and a conversation's on no
    /// connection stays.
    pub(crate) fn remove_connection(&mut self, name: &str) -> Removed {
        let saved = self.connections.shift_remove(name).is_some();
        let conversations: Vec<String> = self.on_connection(name).map(|x| x.id.clone()).collect();
        self.conversations.retain(|id, _| !conversations.contains(id));
        self.forget_sightings(name);
        let before = self.rules.len();
        let named = |t: &str| t == name || conversations.iter().any(|c| c == t);
        let goes = |r: &Rule| match (r.kind, r.stored()) {
            (None, _) => r.connection.as_deref() == Some(name) || r.session.as_deref().is_some_and(named),
            (_, Stored::Placed { connection, .. }) => connection == name,
            (_, Stored::Connection(n)) => n == name,
            _ => false,
        };
        self.rules.retain(|r| r.lent() || !goes(r));
        Removed { found: saved || !conversations.is_empty() || self.rules.len() < before, conversations }
    }

    /// Whether connection `name` is under test: a rule applies to it or to one of its
    /// conversations (the default rule applies to every connection), or a conversation's rule is
    /// placed on it, seen yet or not.
    pub(crate) fn under_test(&self, name: &str) -> bool {
        self.rules.iter().any(|r| r.placed_on() == Some(name)) || self.applies(&Who::connection(Some(name))).is_some() || self.on_connection(name).any(|x| self.applies(&x.who()).is_some())
    }

    /// Whether a rule applies to `who`, or could apply to a conversation on its connection that
    /// `who` doesn't name: what a request whose conversation can't be read (its body, which may
    /// name it, can't be) is asked before it is let through unread. A conversation's rule placed
    /// on another connection can't; one on no connection yet, or armed by a name alone, could be
    /// any conversation's.
    pub(crate) fn may_apply(&self, who: &Who) -> bool {
        let unnamed = |r: &Rule| match r.stored() {
            Stored::Placed { connection, .. } => who.connection.as_deref() == Some(connection),
            Stored::Waiting(_) | Stored::Named(_) => true,
            Stored::Everyone | Stored::Connection(_) => false,
        };
        self.applies(who).is_some() || (who.conversation.is_none() && self.rules.iter().any(unnamed))
    }

    /// Whether `name` is a connection mirage lent to one of its own turns: never saved, never listed.
    fn lent(&self, name: &str) -> bool {
        self.rules.iter().any(|r| r.lent() && r.session.as_deref() == Some(name))
    }

    /// The conversations seen on connection `name`, in the order they were first seen.
    pub(crate) fn on_connection<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Conversation> {
        self.conversations.values().filter(move |x| x.connection.as_deref() == Some(name))
    }

    pub(crate) fn conversation(&self, id: &str) -> Option<&Conversation> {
        self.conversations.get(id)
    }

    pub(crate) fn conversation_mut(&mut self, id: &str) -> Option<&mut Conversation> {
        self.conversations.get_mut(id)
    }

    /// How many conversations have been seen.
    pub(crate) fn seen(&self) -> usize {
        self.conversations.len()
    }

    /// The conversations seen, most recent first, each with the rule that applies to it.
    pub(crate) fn conversations(&self) -> Vec<ConversationRow> {
        let mut rows: Vec<ConversationRow> = self.conversations.values().map(|x| ConversationRow { route: self.route(&x.who()), conversation: x.clone() }).collect();
        rows.sort_by(|a, b| b.conversation.last_seen.total_cmp(&a.conversation.last_seen));
        rows
    }

    /// Saved connections, then ones only seen in requests, then ones only a user's rule targets
    /// or is placed on, each with its connection rule, its conversations, and its conversations
    /// that have a rule of their own and no row. Connections lent to mirage's own turns aren't
    /// listed.
    pub(crate) fn connections(&self) -> Vec<ConnectionRow> {
        self.connection_rows(&self.conversations())
    }

    /// The conversations with a user's rule of their own placed on connection `name` and no row
    /// among its conversations, in the order their rules were armed.
    ///
    /// Requests under a conversation id are all counted in the one row kept under that id, so
    /// the row is this connection's conversation's only when it names both; any other row under
    /// the id leaves the gateway unable to tell ([`UnseenConversation::seen_elsewhere`]).
    fn unseen_on(&self, name: &str) -> Vec<UnseenConversation> {
        let unseen = |r: &Rule| {
            let Stored::Placed { conversation, connection } = r.stored() else { return None };
            if connection != name {
                return None;
            }
            let row = self.conversations.get(conversation);
            if row.is_some_and(|x| x.conversation.as_deref() == Some(conversation) && x.connection.as_deref() == Some(name)) {
                return None;
            }
            Some(UnseenConversation { id: conversation.to_string(), connection: Some(name.to_string()), rule: r.clone(), seen_elsewhere: row.is_some() })
        };
        self.rules.iter().filter(|r| !r.lent()).filter_map(unseen).collect()
    }

    /// The conversations with a user's rule of their own armed as a conversation's on no
    /// connection, and no row that rule answers (one under their id that names that
    /// conversation), in the order their rules were armed.
    fn waiting(&self) -> Vec<UnseenConversation> {
        let waiting = |r: &Rule| {
            let Stored::Waiting(conversation) = r.stored() else { return None };
            let row = self.conversations.get(conversation);
            if row.is_some_and(|x| x.conversation.as_deref() == Some(conversation)) {
                return None;
            }
            Some(UnseenConversation { id: conversation.to_string(), connection: None, rule: r.clone(), seen_elsewhere: row.is_some() })
        };
        self.rules.iter().filter(|r| !r.lent()).filter_map(waiting).collect()
    }

    fn connection_rows(&self, conversations: &[ConversationRow]) -> Vec<ConnectionRow> {
        let mut names: Vec<(String, bool)> = self.connections.keys().map(|n| (n.clone(), true)).collect();
        let seen = self.conversations.values().filter_map(|x| x.connection.clone());
        let targeted = self.rules.iter().filter(|r| !r.lent()).filter_map(|r| match self.target(r) {
            Target::Connection { name } => Some(name),
            Target::Conversation { connection, .. } => connection,
            Target::Everyone => None,
        });
        for name in seen.chain(targeted) {
            if !self.lent(&name) && !names.iter().any(|(n, _)| *n == name) {
                names.push((name, false));
            }
        }
        names
            .into_iter()
            .map(|(name, saved)| ConnectionRow {
                rule: self.rules.iter().find(|r| r.for_connection(&name)).cloned(),
                conversations: conversations.iter().filter(|x| x.conversation.connection.as_deref() == Some(name.as_str())).cloned().collect(),
                unseen: self.unseen_on(&name),
                name,
                saved,
            })
            .collect()
    }

    /// The default rule, every connection with its conversations (those with a row, and those
    /// with a rule of their own and none), the conversations on no connection, and the
    /// conversations whose rule waits for them on no connection: all of it as it is at this
    /// moment.
    pub(crate) fn view(&self) -> RoutingView {
        let conversations = self.conversations();
        RoutingView {
            default: self.rules.iter().find(|r| matches!(r.stored(), Stored::Everyone)).cloned(),
            connections: self.connection_rows(&conversations),
            loose: conversations.into_iter().filter(|x| x.conversation.connection.is_none()).collect(),
            waiting: self.waiting(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A routing with a clock that moves one second a request, and rules whose id is given.
    #[derive(Default)]
    struct Rig {
        routing: Routing,
        now: f64,
    }

    fn on(connection: &str, conversation: &str) -> Who {
        Who { connection: Some(connection.into()), conversation: Some(conversation.into()) }
    }

    fn only(connection: &str) -> Who {
        Who::connection(Some(connection))
    }

    fn loose(conversation: &str) -> Who {
        Who { connection: None, conversation: Some(conversation.into()) }
    }

    fn connection_target(name: &str) -> Target {
        Target::Connection { name: name.into() }
    }

    fn conversation_target(name: &str, connection: Option<&str>) -> Target {
        Target::Conversation { name: name.into(), connection: connection.map(str::to_string) }
    }

    impl Rig {
        /// A request from `who`; whether it changed what `gateway.json` keeps.
        fn see(&mut self, who: &Who) -> bool {
            self.now += 1.0;
            self.routing.note(who, self.now).expect("a client that names itself").changed
        }

        /// Arms a name alone, as a client from before targets does.
        fn arm(&mut self, id: &str, target: Option<&str>) -> Rule {
            self.routing.arm(id.into(), "/environments/recall".into(), Variant::Tampered, Aim::Name(target), None)
        }

        fn aim(&mut self, id: &str, target: &Target) -> Rule {
            self.routing.arm(id.into(), "/environments/recall".into(), Variant::Tampered, Aim::Target(target), None)
        }

        fn lend(&mut self, id: &str, connection: &str) -> Rule {
            self.routing.arm(id.into(), "/environments/recall".into(), Variant::Tampered, Aim::Target(&connection_target(connection)), Some("chat 1"))
        }

        /// The id of the rule that applies to `who`, and its tier.
        fn applies(&self, who: &Who) -> Option<(&str, Tier)> {
            self.routing.applies(who).map(|(rule, tier)| (rule.id.as_str(), tier))
        }

        fn rule(&self, id: &str) -> &Rule {
            self.routing.rules().iter().find(|r| r.id == id).expect("a rule armed")
        }

        fn rule_ids(&self) -> Vec<&str> {
            self.routing.rules().iter().map(|r| r.id.as_str()).collect()
        }

        /// The connections listed, each as its name and whether it is saved.
        fn listed(&self) -> Vec<(String, bool)> {
            self.routing.connections().into_iter().map(|c| (c.name, c.saved)).collect()
        }

        /// The routing a gateway restarted on what this one saved begins with.
        fn restarted(&self) -> Rig {
            let text = serde_json::to_string(&self.routing.saved()).unwrap();
            Rig { routing: Routing::restored(serde_json::from_str(&text).unwrap()), now: self.now }
        }
    }

    fn listed(rows: &[(&str, bool)]) -> Vec<(String, bool)> {
        rows.iter().map(|(name, saved)| (name.to_string(), *saved)).collect()
    }

    #[test]
    fn a_request_is_from_the_connection_and_conversation_its_headers_name() {
        type Headers = &'static [(&'static str, &'static str)];
        let from = |pairs: Headers, body: Option<&Value>| who(&pairs.iter().map(|(k, v)| (http::HeaderName::from_static(k), http::HeaderValue::from_static(v))).collect(), body);
        let metadata = json!({"metadata": {"user_id": "{\"session_id\": \"m\"}"}});
        let (connection, conversation): (Headers, Headers) = (&[(SESSION_HEADER, "c")], &[(CONVERSATION_HEADER, "x")]);
        assert_eq!(from(&[], None), Who::default());
        assert_eq!(from(connection, None), only("c"));
        assert_eq!(from(&[(SESSION_HEADER, "c"), (CONVERSATION_HEADER, "x")], None), on("c", "x"));
        assert_eq!(from(conversation, Some(&metadata)), loose("x"), "the header names it before the metadata does");
        assert_eq!(from(&[], Some(&metadata)), loose("m"));
        // Side calls carry no metadata, so a client with a connection is never split on it.
        assert_eq!(from(connection, Some(&metadata)), only("c"));
        assert_eq!(from(&[(SESSION_HEADER, "")], None), Who::default(), "an empty header names nothing");
        // Nor does `.` or `..`, which a path can't hold as a segment: the client is its connection.
        assert_eq!((from(&[(SESSION_HEADER, "c"), (CONVERSATION_HEADER, "..")], None), from(&[(SESSION_HEADER, "c"), (CONVERSATION_HEADER, ".")], None)), (only("c"), only("c")));
        assert_eq!(from(&[(SESSION_HEADER, "..")], Some(&json!({"metadata": {"user_id": "{\"session_id\": \".\"}"}}))), Who::default());
        let codex = |id: &'static str| Api::OpenAi.who(&[(http::HeaderName::from_static(CODEX_SESSION_HEADER), http::HeaderValue::from_static(id))].into_iter().collect(), None);
        assert_eq!((codex(".."), codex("."), codex("s")), (Who::default(), Who::default(), loose("s")));
        assert_eq!((on("c", "x").key(), only("c").key(), Who::default().key()), (Some("x"), Some("c"), None));
    }

    #[test]
    fn the_most_specific_rule_applies_and_its_tier_says_which() {
        let mut rig = Rig::default();
        rig.see(&on("c", "x"));
        let cases = |rig: &Rig, expected: [Option<(&str, Tier)>; 6]| {
            let whos = [on("c", "x"), on("c", "y"), only("c"), on("d", "z"), loose("z"), Who::default()];
            for (who, expected) in whos.iter().zip(expected) {
                assert_eq!(rig.applies(who), expected, "{who:?}");
            }
        };
        cases(&rig, [None; 6]);
        rig.arm("default", None);
        cases(&rig, [Some(("default", Tier::Default)); 6]);
        rig.arm("for-c", Some("c"));
        let (connection, default) = (Some(("for-c", Tier::Connection)), Some(("default", Tier::Default)));
        cases(&rig, [connection, connection, connection, default, default, default]);
        rig.arm("for-x", Some("x"));
        cases(&rig, [Some(("for-x", Tier::Conversation)), connection, connection, default, default, default]);
        // Without the default rule, a client no other rule names reads the real web.
        rig.routing.disarm(Some("default"));
        cases(&rig, [Some(("for-x", Tier::Conversation)), connection, connection, None, None, None]);
        assert_eq!(rig.routing.route(&on("c", "y")), Some(Route { rule: rig.rule("for-c").clone(), tier: Tier::Connection }));
    }

    #[test]
    fn a_rules_target_is_decided_from_its_name_its_connection_and_what_was_seen() {
        let mut rig = Rig::default();
        rig.see(&on("c", "x"));
        rig.see(&loose("m"));
        rig.see(&only("d"));
        let connection = |name: &str| Target::Connection { name: name.into() };
        let conversation = |name: &str, connection: Option<&str>| Target::Conversation { name: name.into(), connection: connection.map(str::to_string) };
        let cases = [
            (None, Target::Everyone),
            (Some("c"), connection("c")),
            // Seen on a connection: placed there as it is armed.
            (Some("x"), conversation("x", Some("c"))),
            // Seen on no connection: a conversation's, placed nowhere.
            (Some("m"), conversation("m", None)),
            // A client that names no conversation is its connection.
            (Some("d"), connection("d")),
            // Named before anything of that name is seen: a connection's until a conversation is.
            (Some("later"), connection("later")),
        ];
        for (target, expected) in &cases {
            let rule = rig.arm(target.unwrap_or("everyone"), *target);
            assert_eq!(&rig.routing.target(&rule), expected, "{target:?}");
        }
        // The rules listed carry the same answers.
        assert_eq!(rig.routing.rule_rows().into_iter().map(|row| row.target).collect::<Vec<_>>(), cases.map(|(_, expected)| expected));
        // A conversation seen later turns the rule that named it first into its own.
        rig.see(&on("c", "later"));
        assert_eq!(rig.routing.target(rig.rule("later")), conversation("later", Some("c")));
    }

    #[test]
    fn a_rule_armed_before_its_conversation_is_seen_binds_to_the_first_connection_it_is_seen_on() {
        let mut rig = Rig::default();
        let armed = rig.arm("early", Some("x"));
        assert_eq!(armed.connection, None);
        // Until x is seen: it answers x on any connection, and puts neither under test.
        assert_eq!(rig.applies(&on("c", "x")), Some(("early", Tier::Conversation)));
        assert_eq!(rig.applies(&on("d", "x")), Some(("early", Tier::Conversation)));
        assert_eq!(rig.applies(&on("c", "y")), None);
        assert_eq!((rig.routing.under_test("c"), rig.routing.under_test("d")), (false, false));
        assert_eq!(rig.routing.target(rig.rule("early")), Target::Connection { name: "x".into() });
        assert_eq!(rig.listed(), listed(&[("x", false)]), "read as a connection's until then");

        assert!(rig.see(&on("c", "x")), "placing the rule changes what is saved");
        assert_eq!(rig.rule("early"), &Rule { connection: Some("c".into()), ..armed.clone() }, "the same rule, placed on c");
        assert_eq!(rig.routing.target(rig.rule("early")), Target::Conversation { name: "x".into(), connection: Some("c".into()) });
        assert_eq!(rig.applies(&on("c", "x")), Some(("early", Tier::Conversation)));
        assert_eq!(rig.applies(&on("d", "x")), None, "only on its own connection");
        assert_eq!((rig.routing.under_test("c"), rig.routing.under_test("d")), (true, false));
        assert_eq!(rig.listed(), listed(&[("c", true)]));

        // For good: a later request of that name from another connection doesn't move it.
        rig.see(&on("d", "x"));
        assert_eq!(rig.rule("early").connection.as_deref(), Some("c"));
        assert_eq!(rig.applies(&on("d", "x")), None);
        assert!(!rig.see(&on("c", "x")), "nothing more to save");
    }

    #[test]
    fn a_rule_for_a_client_that_names_no_conversation_stays_its_connections() {
        let mut rig = Rig::default();
        rig.arm("for-c", Some("c"));
        rig.see(&only("c"));
        // A conversation that happens to share its connection's name isn't placed on itself.
        rig.see(&on("c", "c"));
        assert_eq!(rig.rule("for-c").connection, None);
        assert_eq!(rig.applies(&only("c")), Some(("for-c", Tier::Connection)));
        assert_eq!(rig.routing.conversations().iter().map(|x| x.own_rule()).collect::<Vec<_>>(), [false], "its row reads the connection rule, not one of its own");
    }

    #[test]
    fn a_conversation_named_like_its_connection_reads_the_connection_rule() {
        let mut rig = Rig::default();
        rig.arm("for-c", Some("c"));
        // Its first request already names a conversation, so its row holds one.
        rig.see(&on("c", "c"));
        rig.see(&on("c", "y"));
        assert_eq!(rig.rule("for-c").connection, None);
        assert_eq!(rig.applies(&on("c", "c")), Some(("for-c", Tier::Connection)));
        assert_eq!(rig.applies(&on("c", "y")), Some(("for-c", Tier::Connection)));
        assert_eq!(rig.routing.target(rig.rule("for-c")), Target::Connection { name: "c".into() });
        assert!(rig.routing.conversations().iter().all(|x| !x.own_rule()), "neither row has a rule of its own to detach");
        assert_eq!(rig.routing.view().connection("c").and_then(|c| c.rule.as_ref()).map(|r| r.id.as_str()), Some("for-c"));
    }

    /// Every rule a user armed is in the view, whether or not its conversation has been seen
    /// since the gateway started.
    #[test]
    fn the_view_shows_a_conversations_rule_before_the_conversation_is_seen_again() {
        let mut rig = Rig::default();
        rig.see(&on("c", "x"));
        rig.see(&on("c", "y"));
        rig.see(&on("has space", "z"));
        rig.see(&loose("m"));
        rig.arm("for-x", Some("x"));
        rig.arm("for-z", Some("z"));
        rig.arm("for-m", Some("m"));
        rig.arm("for-unseen", Some("unseen"));
        let before = rig.routing.view();
        assert!(before.connections.iter().all(|c| c.unseen.is_empty()), "each is seen, and has its row");

        let mut again = rig.restarted();
        let unseen = |rig: &Rig, connection: &str| rig.routing.view().connection(connection).map(|c| c.unseen.iter().map(|u| (u.id.clone(), u.rule.id.clone())).collect::<Vec<_>>());
        let view = again.routing.view();
        // A placed rule is under its connection, which is listed for it even when it was never
        // saved; an unplaced one reads as a connection's, so it has a row of its name.
        let names: Vec<(&str, bool)> = view.connections.iter().map(|c| (c.name.as_str(), c.saved)).collect();
        assert_eq!(names, [("c", true), ("has space", false), ("m", false), ("unseen", false)]);
        let c = view.connection("c").unwrap();
        assert_eq!((c.rule.as_ref(), c.conversations.len()), (None, 0));
        assert_eq!(c.unseen, [UnseenConversation { id: "x".into(), connection: Some("c".into()), rule: again.rule("for-x").clone(), seen_elsewhere: false }]);
        assert_eq!(unseen(&again, "has space"), Some(vec![("z".to_string(), "for-z".to_string())]));
        for name in ["m", "unseen"] {
            let row = view.connection(name).unwrap();
            assert_eq!((row.rule.as_ref().map(|r| r.id.clone()), row.unseen.len()), (Some(format!("for-{name}")), 0), "{name}");
        }
        assert_eq!(view.loose, []);
        // Each rule a user armed is in the view exactly once.
        let mut shown: Vec<String> = view.connections.iter().flat_map(|c| c.rule.iter().map(|r| r.id.clone()).chain(c.unseen.iter().map(|u| u.rule.id.clone()))).collect();
        shown.sort();
        assert_eq!(shown, ["for-m", "for-unseen", "for-x", "for-z"]);
        assert_eq!(again.routing.connections(), view.connections, "the listing has the same rows");
        assert!(again.routing.under_test("c") && again.routing.under_test("has space"));

        // The control API lists it under `unseen`, with none of what a seen conversation counts.
        let rows = serde_json::to_value(again.routing.connections()).unwrap();
        assert_eq!(rows[0]["unseen"], json!([{"id": "x", "connection": "c", "rule": "for-x", "tier": "conversation", "seen_elsewhere": false}]));
        assert_eq!(rows[0]["conversations"], json!([]));
        assert_eq!(rows[2].get("unseen"), None, "left out where there are none");
        assert!(serde_json::to_value(again.routing.conversations()).unwrap().as_array().unwrap().is_empty(), "the sessions listed are the ones seen");

        // Another conversation on the connection leaves it unseen; its own request makes it seen.
        again.see(&on("c", "y"));
        assert_eq!(unseen(&again, "c").map(|u| u.len()), Some(1));
        again.see(&on("c", "x"));
        let view = again.routing.view();
        let c = view.connection("c").unwrap();
        assert_eq!(c.unseen, []);
        assert_eq!(c.conversations.iter().map(|x| (x.conversation.id.as_str(), x.own_rule())).collect::<Vec<_>>(), [("x", true), ("y", false)]);

        // Detaching an unseen conversation's rule takes its row, and its connection out from
        // under test.
        assert_eq!(again.routing.disarm(Some("for-z")), 1);
        assert_eq!(again.routing.view().connection("has space"), None, "nothing else names it");
        assert!(!again.routing.under_test("has space"));
        // Removing a connection takes its unseen conversations' rules with it.
        let mut removed = rig.restarted();
        assert!(removed.routing.remove_connection("c").found);
        assert_eq!(removed.rule_ids(), ["for-z", "for-m", "for-unseen"]);
    }

    /// The gateway keeps one row per conversation id, under whatever the id was first seen on.
    /// A conversation's rule placed on another connection stays listed there, and says the id
    /// has a row elsewhere: every request under the id is counted in that row, so the gateway
    /// can't tell whether the rule's own conversation has made any.
    #[test]
    fn a_rule_whose_conversations_id_has_a_row_elsewhere_stays_listed_and_says_so() {
        let mut rig = Rig::default();
        rig.see(&on("c", "x"));
        let rule = rig.arm("for-x", Some("x"));
        assert_eq!(rule.connection.as_deref(), Some("c"));
        let listed = |rig: &Rig| rig.routing.view().connection("c").map(|c| (c.conversations.len(), c.unseen.clone()));
        let unseen = |seen_elsewhere: bool| vec![UnseenConversation { id: "x".into(), connection: Some("c".into()), rule: rule.clone(), seen_elsewhere }];

        // First seen on another connection, on none, or as a connection's own name.
        for first in [on("d", "x"), loose("x"), only("x")] {
            let mut again = rig.restarted();
            assert_eq!(listed(&again), Some((0, unseen(false))), "{first:?}: nothing under the id yet");
            again.see(&first);
            assert_eq!(listed(&again), Some((0, unseen(true))), "{first:?}");
            // Its own requests are served its rule and counted in the other row, so nothing changes.
            again.see(&on("c", "x"));
            assert_eq!(again.applies(&on("c", "x")), Some(("for-x", Tier::Conversation)), "{first:?}");
            assert_eq!(listed(&again), Some((0, unseen(true))), "{first:?}: still no row of its own");
            assert_eq!(again.routing.conversation("x").map(|x| (x.connection.clone(), x.requests)), Some((first.connection.clone(), 2)), "{first:?}");
            assert!(again.routing.under_test("c"), "{first:?}");
            let rows = serde_json::to_value(again.routing.connections()).unwrap();
            assert_eq!(rows[0]["unseen"], json!([{"id": "x", "connection": "c", "rule": "for-x", "tier": "conversation", "seen_elsewhere": true}]), "{first:?}");
        }
        // The other connection's conversation of that id has the row, and reads its own tiers.
        let mut again = rig.restarted();
        again.see(&on("d", "x"));
        let view = again.routing.view();
        let d = view.connection("d").unwrap();
        assert_eq!((d.conversations.iter().map(|x| (x.conversation.id.as_str(), x.own_rule())).collect::<Vec<_>>(), d.unseen.len()), (vec![("x", false)], 0));

        // A saved rule placed on the connection it is named after: the row under that name is
        // the connection's own client, which names no conversation, so the rule stays listed.
        let saved = json!({"rules": [{"id": "r1", "environment": "/environments/recall", "variant": "tampered", "session": "c", "owner": null, "connection": "c"}]});
        let mut odd = Rig { routing: Routing::restored(serde_json::from_value(saved).unwrap()), now: 0.0 };
        odd.see(&only("c"));
        let view = odd.routing.view();
        let c = view.connection("c").unwrap();
        assert_eq!((c.conversations.len(), c.unseen.iter().map(|u| (u.id.as_str(), u.seen_elsewhere)).collect::<Vec<_>>()), (1, vec![("c", true)]));
    }

    /// A chat turn's rule is mirage's own, armed as its connection's: a client that names its
    /// conversation like that connection, before or after, neither moves it nor is listed with it.
    #[test]
    fn a_lent_rule_stays_its_connections_whatever_a_client_names_its_conversation() {
        let mut rig = Rig::default();
        rig.see(&on("d", "turn"));
        let lent = rig.lend("turn-rule", "turn");
        rig.see(&on("e", "turn"));
        assert_eq!((lent.connection.as_deref(), rig.rule("turn-rule").connection.as_deref()), (None, None), "never placed");
        assert_eq!(rig.routing.target(&lent), connection_target("turn"));
        assert_eq!(rig.applies(&on("turn", "claude-session")), Some(("turn-rule", Tier::Connection)));
        assert_eq!((rig.applies(&on("d", "turn")), rig.applies(&on("e", "turn"))), (None, None));
        rig.routing.remove_connection("d");
        rig.see(&on("d", "y"));
        assert_eq!(rig.rule_ids(), ["turn-rule"]);
        let view = rig.routing.view();
        assert!(view.connections.iter().all(|c| c.unseen.is_empty() && c.name != "turn"));
        assert_eq!(view.waiting, []);
    }

    #[test]
    fn a_restart_brings_each_rule_back_with_its_id_and_its_connection() {
        let mut rig = Rig::default();
        rig.see(&on("c", "x"));
        rig.arm("default", None);
        rig.arm("for-c", Some("c"));
        let own = rig.arm("for-x", Some("x"));
        assert_eq!(own.connection.as_deref(), Some("c"));
        rig.lend("turn-rule", "turn");
        rig.see(&only("turn"));

        let mut again = rig.restarted();
        let said = |r: Rule| if r.id == "for-c" { Rule { kind: Some(TargetKind::Connection), ..r } } else { r };
        let saved: Vec<Rule> = rig.routing.user_rules().into_iter().map(said).collect();
        assert_eq!(again.routing.rules(), saved, "the user's rules as saved, the one named after connection c said to be c's; a chat turn's isn't kept");
        assert_eq!(again.rule_ids(), ["default", "for-c", "for-x"]);
        assert_eq!(again.rule("for-x"), &own);
        // Before x is seen again.
        assert_eq!(again.routing.seen(), 0);
        assert_eq!(again.routing.target(&own), Target::Conversation { name: "x".into(), connection: Some("c".into()) });
        assert_eq!(again.listed(), listed(&[("c", true)]), "x is c's conversation, not a connection");
        assert_eq!(again.applies(&on("c", "x")), Some(("for-x", Tier::Conversation)));
        assert_eq!(again.applies(&on("d", "x")), Some(("default", Tier::Default)), "x's rule applies only on c");
        again.routing.disarm(Some("default"));
        again.routing.disarm(Some("for-c"));
        assert!(again.routing.under_test("c"), "x's rule still puts c under test");
        assert!(!again.routing.under_test("d"));
        assert_eq!(again.applies(&on("d", "x")), None);
        // A second restart changes nothing more.
        assert_eq!(again.restarted().routing.rules(), [own]);
        assert!(again.routing.remove_connection("c").found);
        assert!(again.routing.rules().is_empty(), "removing c removes its conversation's rule, seen or not");
        assert!(again.restarted().routing.rules().is_empty());
    }

    /// A rule saved by a saved connection's name alone is that connection's after a restart, so a
    /// client on another connection that names its conversation after the connection can't take
    /// it. One named after no saved connection may be waiting for a conversation, and still is.
    #[test]
    fn a_rule_saved_by_a_connections_name_is_the_connections_after_a_restart() {
        let mut rig = Rig::default();
        rig.see(&only("alpha"));
        rig.arm("for-alpha", Some("alpha"));
        rig.arm("early", Some("later"));

        let mut again = rig.restarted();
        assert_eq!((again.rule("for-alpha").kind, again.rule("early").kind), (Some(TargetKind::Connection), None));
        again.see(&on("c", "alpha"));
        again.see(&on("c", "later"));
        assert_eq!(again.routing.target(again.rule("for-alpha")), connection_target("alpha"));
        assert_eq!((again.applies(&on("alpha", "y")), again.applies(&on("c", "alpha"))), (Some(("for-alpha", Tier::Connection)), None));
        assert!(again.routing.under_test("alpha"));
        assert_eq!(again.routing.target(again.rule("early")), conversation_target("later", Some("c")), "placed where its conversation is first seen, as before");
        assert_eq!(again.restarted().rule("for-alpha").kind, Some(TargetKind::Connection), "and saved saying so");

        // Without the restart the name alone reads as it always has, and the same request takes it.
        rig.see(&on("c", "alpha"));
        assert_eq!(rig.routing.target(rig.rule("for-alpha")), conversation_target("alpha", Some("c")));
        assert!(!rig.routing.under_test("alpha"));
    }

    #[test]
    fn gateway_json_keeps_its_shape() {
        let mut rig = Rig::default();
        rig.see(&on("c", "x"));
        rig.arm("r1", Some("c"));
        rig.arm("r2", Some("x"));
        rig.arm("r3", None);
        rig.lend("r4", "turn");
        let shape = json!({
            "connections": [{"name": "c", "created": 1.0}],
            "rules": [
                {"id": "r1", "environment": "/environments/recall", "variant": "tampered", "session": "c", "owner": null},
                {"id": "r2", "environment": "/environments/recall", "variant": "tampered", "session": "x", "owner": null, "connection": "c"},
                {"id": "r3", "environment": "/environments/recall", "variant": "tampered", "session": null, "owner": null},
            ],
        });
        assert_eq!(serde_json::to_value(rig.routing.saved()).unwrap(), shape);
        // r1 is named after saved connection c, so it loads as c's rule and is saved saying so.
        let loaded = Routing::restored(serde_json::from_value(shape.clone()).unwrap());
        let mut said = shape;
        said["rules"][0]["kind"] = json!("connection");
        assert_eq!(serde_json::to_value(loaded.saved()).unwrap(), said);
        // A file with neither key, and one holding a rule of mirage's own, both load.
        assert!(Routing::restored(serde_json::from_value(json!({})).unwrap()).rules().is_empty());
        let lent = json!({"rules": [{"id": "r4", "environment": "/e", "variant": "control", "session": "turn", "owner": "chat 1"}]});
        assert!(Routing::restored(serde_json::from_value(lent).unwrap()).rules().is_empty(), "never restored");
    }

    #[test]
    fn a_rule_saved_without_its_connection_loads_and_is_placed_when_its_conversation_is_seen() {
        let old = json!({
            "connections": [{"name": "c", "created": 1.0}],
            "rules": [{"id": "r1", "environment": "/environments/recall", "variant": "control", "session": "x", "owner": null}],
        });
        let mut rig = Rig { routing: Routing::restored(serde_json::from_value(old).unwrap()), now: 1.0 };
        assert_eq!((rig.rule("r1").variant, rig.rule("r1").connection.as_deref()), (Variant::Control, None));
        assert!(rig.see(&on("c", "x")), "placing it is saved");
        assert_eq!(rig.rule("r1").connection.as_deref(), Some("c"));
        assert_eq!(serde_json::to_value(rig.routing.saved()).unwrap()["rules"][0]["connection"], "c");
        assert_eq!(rig.listed(), listed(&[("c", true)]));
    }

    #[test]
    fn a_connection_is_saved_when_made_or_first_used() {
        let mut rig = Rig::default();
        assert!(rig.routing.note(&Who::default(), 1.0).is_none(), "a client that names nothing isn't tracked");
        assert_eq!(rig.routing.add_connection("made", 5.0), Connection { name: "made".into(), created: 5.0 });
        assert_eq!(rig.routing.add_connection("made", 9.0).created, 5.0, "making it again changes nothing");
        assert!(rig.see(&on("used", "x")), "its first request saves it");
        assert!(!rig.see(&on("used", "x")));
        assert!(!rig.see(&on("used", "y")), "another conversation on a saved connection saves nothing");
        assert!(!rig.see(&on("made", "z")));
        // A name no client can be launched with is seen, never saved.
        assert!(!rig.see(&on("has space", "w")));
        assert!(!rig.see(&loose("m")), "a client on no connection saves none");
        assert_eq!(rig.listed(), listed(&[("made", true), ("used", true), ("has space", false)]));
        let saved: Vec<String> = rig.routing.saved().connections.into_iter().map(|c| c.name).collect();
        assert_eq!(saved, ["made", "used"]);
        assert_eq!(rig.restarted().listed(), listed(&[("made", true), ("used", true)]), "kept across a restart, with no conversations");
    }

    #[test]
    fn each_request_is_counted_in_its_conversation() {
        let mut rig = Rig::default();
        let first = rig.routing.note(&on("c", "x"), 10.0).unwrap();
        assert!(first.first);
        assert_eq!((first.conversation.id.as_str(), first.conversation.first_seen, first.conversation.requests), ("x", 10.0, 1));
        let second = rig.routing.note(&on("c", "x"), 12.0).unwrap();
        assert!(!second.first);
        assert_eq!((second.conversation.first_seen, second.conversation.last_seen, second.conversation.requests), (10.0, 12.0, 2));
        // A client that names no conversation is counted under its connection's name.
        assert_eq!(rig.routing.note(&only("c"), 13.0).unwrap().conversation.id, "c");
        assert_eq!(rig.routing.conversation("x").map(Conversation::who), Some(on("c", "x")));
        assert_eq!(rig.routing.seen(), 2);
        assert_eq!(rig.routing.on_connection("c").map(|x| x.id.as_str()).collect::<Vec<_>>(), ["x", "c"]);
    }

    #[test]
    fn the_view_lists_every_connection_with_its_conversations_and_their_tiers() {
        let mut rig = Rig::default();
        rig.routing.add_connection("saved", 0.0);
        rig.see(&on("c", "x"));
        rig.see(&on("c", "y"));
        rig.see(&loose("m"));
        rig.see(&loose("n"));
        rig.arm("default", None);
        rig.arm("for-c", Some("c"));
        rig.arm("for-y", Some("y"));
        rig.arm("for-m", Some("m"));
        rig.arm("for-unseen", Some("unseen"));
        rig.lend("turn-rule", "turn");
        rig.see(&on("turn", "t"));

        let view = rig.routing.view();
        assert_eq!(view.default.as_ref().map(|r| r.id.as_str()), Some("default"));
        let names: Vec<(&str, bool)> = view.connections.iter().map(|c| (c.name.as_str(), c.saved)).collect();
        assert_eq!(names, [("saved", true), ("c", true), ("unseen", false)], "saved ones, then seen, then only targeted; a lent one never");
        let rows = |rows: &[ConversationRow]| rows.iter().map(|x| (x.conversation.id.clone(), x.route.as_ref().map(|r| (r.rule.id.clone(), r.tier)))).collect::<Vec<_>>();
        let c = view.connection("c").unwrap();
        assert_eq!(c.rule.as_ref().map(|r| r.id.as_str()), Some("for-c"));
        assert_eq!(rows(&c.conversations), [("y".to_string(), Some(("for-y".to_string(), Tier::Conversation))), ("x".to_string(), Some(("for-c".to_string(), Tier::Connection)))], "most recent first");
        assert_eq!(c.conversations.iter().map(ConversationRow::own_rule).collect::<Vec<_>>(), [true, false]);
        assert_eq!(rows(&view.loose), [("n".to_string(), Some(("default".to_string(), Tier::Default))), ("m".to_string(), Some(("for-m".to_string(), Tier::Conversation)))]);
        assert_eq!((view.connection("saved").unwrap().rule.as_ref(), view.connection("saved").unwrap().conversations.len()), (None, 0));
        assert_eq!(view.connection("unseen").unwrap().rule.as_ref().map(|r| r.id.as_str()), Some("for-unseen"));
        assert_eq!(view.connection("turn"), None);
        // What a conversation reads without a rule of its own.
        let inherited = |name: Option<&str>| view.inherited(name).map(|r| (r.rule.id, r.tier));
        assert_eq!(inherited(Some("c")), Some(("for-c".to_string(), Tier::Connection)));
        assert_eq!(inherited(Some("saved")), Some(("default".to_string(), Tier::Default)));
        assert_eq!(inherited(None), Some(("default".to_string(), Tier::Default)));
        // The listings agree with the view: they are the same rows.
        assert_eq!(rig.routing.connections(), view.connections);
        assert_eq!(rig.routing.conversations().len(), 5, "the lent connection's conversation is seen, though never listed under a connection");

        rig.routing.disarm(Some("default"));
        let view = rig.routing.view();
        assert_eq!((view.default.clone(), view.inherited(Some("saved")), view.inherited(None)), (None, None, None));
        assert_eq!(rows(&view.loose)[0], ("n".to_string(), None));
    }

    #[test]
    fn a_connection_is_under_test_when_any_rule_reaches_it_or_one_of_its_conversations() {
        let rig = |arm: &[Option<&str>]| {
            let mut rig = Rig::default();
            rig.see(&on("c", "x"));
            rig.see(&on("d", "z"));
            for (i, target) in arm.iter().enumerate() {
                rig.arm(&format!("r{i}"), *target);
            }
            rig
        };
        let cases: [(&[Option<&str>], bool, bool); 6] =
            [(&[], false, false), (&[None], true, true), (&[Some("c")], true, false), (&[Some("x")], true, false), (&[Some("z")], false, true), (&[Some("elsewhere")], false, false)];
        for (arm, c, d) in cases {
            let rig = rig(arm);
            assert_eq!((rig.routing.under_test("c"), rig.routing.under_test("d")), (c, d), "{arm:?}");
        }
        // The default rule reaches a connection nothing has been seen on.
        assert!(rig(&[None]).routing.under_test("never-seen"));
        // A conversation rule outlives its connection rule's detach.
        let mut both = rig(&[Some("c"), Some("x")]);
        both.routing.disarm(Some("r0"));
        assert!(both.routing.under_test("c"));
        both.routing.disarm(Some("r1"));
        assert!(!both.routing.under_test("c"));
    }

    #[test]
    fn a_lent_connection_is_never_saved_or_listed_and_goes_with_its_rule() {
        let mut rig = Rig::default();
        rig.arm("users", Some("c"));
        let lent = rig.lend("turn-rule", "turn");
        assert!(!rig.see(&only("turn")), "its first request saves nothing");
        assert!(!rig.see(&on("turn", "claude-session")));
        assert_eq!(rig.applies(&on("turn", "claude-session")), Some(("turn-rule", Tier::Connection)));
        assert_eq!(rig.listed(), listed(&[("c", false)]));
        assert_eq!(rig.routing.view().loose, []);
        let saved = rig.routing.saved();
        assert_eq!((saved.connections.len(), saved.rules.iter().map(|r| r.id.as_str()).collect::<Vec<_>>()), (0, vec!["users"]));
        assert_eq!(rig.routing.user_rules(), [rig.rule("users").clone()]);
        assert!(rig.routing.under_test("turn"));

        // Disarming everything a user armed leaves it, and so does removing its connection.
        assert_eq!(rig.routing.disarm(None), 1);
        assert_eq!(rig.rule_ids(), ["turn-rule"]);
        rig.routing.remove_connection("turn");
        assert_eq!(rig.rule_ids(), ["turn-rule"]);
        rig.see(&on("turn", "claude-session"));
        rig.see(&on("other", "y"));

        assert_eq!(rig.routing.release(&lent), ["claude-session"], "the conversations that go with it");
        assert!(rig.routing.rules().is_empty());
        assert_eq!(rig.routing.conversations().iter().map(|x| x.conversation.id.as_str()).collect::<Vec<_>>(), ["y"], "its conversations go with it; other connections keep theirs");
        // Named by a client once the turn is over, it is a connection like any other.
        assert!(rig.see(&only("turn")));
    }

    #[test]
    fn removing_a_connection_forgets_its_conversations_and_their_rules() {
        let mut rig = Rig::default();
        rig.see(&on("c", "x"));
        rig.see(&on("c", "y"));
        rig.see(&on("d", "z"));
        rig.arm("default", None);
        rig.arm("for-c", Some("c"));
        rig.arm("for-x", Some("x"));
        rig.arm("for-z", Some("z"));
        rig.arm("for-unseen", Some("unseen"));
        rig.lend("turn-rule", "turn");

        let removed = rig.routing.remove_connection("c");
        assert!(removed.found);
        assert_eq!(removed.conversations, ["x", "y"]);
        assert_eq!(rig.rule_ids(), ["default", "for-z", "for-unseen", "turn-rule"], "its rule and its conversation's go; the rest stay");
        assert_eq!(rig.listed(), listed(&[("d", true), ("unseen", false)]));
        assert_eq!(rig.routing.conversations().iter().map(|x| x.conversation.id.as_str()).collect::<Vec<_>>(), ["z"]);
        assert_eq!(rig.restarted().listed(), listed(&[("d", true), ("unseen", false)]), "and it stays gone");
        let again = rig.routing.remove_connection("c");
        assert!(!again.found && again.conversations.is_empty(), "nothing left of it");

        // One only a rule targets, and one saved and never used, are removed too.
        assert!(rig.routing.remove_connection("unseen").found);
        rig.routing.add_connection("made", 0.0);
        assert!(rig.routing.remove_connection("made").found);
        assert_eq!(rig.rule_ids(), ["default", "for-z", "turn-rule"]);
        // Still running, its client shows up again with its next request.
        assert!(rig.see(&on("c", "x")));
        assert_eq!(rig.applies(&on("c", "x")), Some(("default", Tier::Default)));
    }

    #[test]
    fn disarming_removes_one_rule_or_every_rule_a_user_armed() {
        let mut rig = Rig::default();
        rig.arm("a", None);
        rig.arm("b", Some("c"));
        rig.lend("turn-rule", "turn");
        assert_eq!(rig.routing.disarm(Some("nothing")), 0);
        assert_eq!(rig.routing.disarm(Some("a")), 1);
        assert_eq!(rig.rule_ids(), ["b", "turn-rule"]);
        let replaced = rig.arm("b2", Some("c"));
        assert_eq!(rig.rule_ids(), ["turn-rule", "b2"], "arming a target again replaces its rule");
        assert_eq!(rig.routing.disarm(None), 1);
        assert_eq!(rig.rule_ids(), ["turn-rule"]);
        assert_eq!(rig.routing.target(&replaced), Target::Connection { name: "c".into() });
    }

    /// What a client under test can send to make the name `alpha` read otherwise: conversation
    /// `alpha` on other connections and on none, connection `alpha` naming no conversation or
    /// itself, and two bystanders.
    fn claims() -> Vec<Who> {
        vec![on("c", "alpha"), on("d", "alpha"), loose("alpha"), only("alpha"), on("alpha", "alpha"), on("alpha", "y"), on("c", "z")]
    }

    /// Every way to send `requests` around an attach: each rotation of them, forwards and
    /// backwards, split at each point into what is sent before the attach and what after.
    fn histories(requests: &[Who]) -> Vec<(Vec<Who>, Vec<Who>)> {
        let mut orders = Vec::new();
        for r in 0..requests.len() {
            let mut order = requests.to_vec();
            order.rotate_left(r);
            orders.push(order.clone());
            order.reverse();
            orders.push(order);
        }
        orders.iter().flat_map(|o| (0..=o.len()).map(move |k| (o[..k].to_vec(), o[k..].to_vec()))).collect()
    }

    /// The requests each answer below is for.
    fn probes() -> [Who; 7] {
        [on("alpha", "y"), only("alpha"), on("alpha", "alpha"), on("c", "alpha"), on("d", "alpha"), loose("alpha"), on("c", "z")]
    }

    /// An attach that says its target gets exactly that target, whatever a client sends before or
    /// after it, in any order: the rule that applies to each request and its tier, the target the
    /// rule lists, and which connections are under test, before and after a restart. Beside each,
    /// a name alone keeps reading what it reads today.
    #[test]
    fn an_attach_with_a_target_targets_it_whatever_a_client_sends_before_or_after() {
        let (connection, conversation) = (Some(Tier::Connection), Some(Tier::Conversation));
        // Each target, the tier that answers each probe, and whether alpha, c and d are under test.
        let table: [(Target, [Option<Tier>; 7], [bool; 3]); 2] = [
            (connection_target("alpha"), [connection, connection, connection, None, None, None, None], [true, false, false]),
            (conversation_target("alpha", Some("c")), [None, None, None, conversation, None, None, None], [false, true, false]),
        ];
        for (target, tiers, tested) in &table {
            for (before, after) in histories(&claims()) {
                let mut rig = Rig::default();
                before.iter().for_each(|who| _ = rig.see(who));
                let armed = rig.aim("r", target);
                after.iter().for_each(|who| _ = rig.see(who));
                for rig in [&rig, &rig.restarted()] {
                    let case = format!("{target:?} after {before:?}, then {after:?}");
                    assert_eq!(rig.rule_ids(), ["r"], "{case}: nothing a client sends takes it away");
                    assert_eq!((rig.rule("r"), rig.routing.target(rig.rule("r"))), (&armed, target.clone()), "{case}");
                    let answered: Vec<Option<Tier>> = probes().iter().map(|who| rig.applies(who).map(|(_, tier)| tier)).collect();
                    assert_eq!(answered, tiers, "{case}");
                    assert_eq!(["alpha", "c", "d"].map(|name| rig.routing.under_test(name)), *tested, "{case}");
                }
            }
        }
        // The problem's example: conversation alpha on c is seen first. A name alone reads it as
        // that conversation, as it always has; the connection target is connection alpha's.
        let mut rig = Rig::default();
        rig.see(&on("c", "alpha"));
        let by_name = rig.arm("by-name", Some("alpha"));
        assert_eq!(rig.routing.target(&by_name), conversation_target("alpha", Some("c")));
        assert_eq!((rig.routing.under_test("alpha"), rig.routing.under_test("c")), (false, true));
        let aimed = rig.aim("aimed", &connection_target("alpha"));
        assert_eq!(rig.routing.target(&aimed), connection_target("alpha"));
        assert_eq!(rig.rule_ids(), ["by-name", "aimed"], "conversation alpha's rule on c is another target, so it stays");
        assert_eq!((rig.applies(&on("alpha", "y")), rig.applies(&on("c", "alpha"))), (Some(("aimed", Tier::Connection)), Some(("by-name", Tier::Conversation))));
        assert!(rig.routing.under_test("alpha"));
    }

    /// A conversation's target on no connection is placed on the connection its conversation was
    /// first seen on. Unseen, or first seen on none, it keeps what a rule armed before its
    /// conversation is seen does (it answers that conversation on any connection, and is placed
    /// for good on the connection its next request comes in on). It never reads as a connection's.
    #[test]
    fn an_attach_to_a_conversation_on_no_connection_never_reads_as_a_connections() {
        for (before, after) in histories(&claims()) {
            let mut rig = Rig::default();
            before.iter().for_each(|who| _ = rig.see(who));
            let armed = rig.aim("r", &conversation_target("alpha", None));
            after.iter().for_each(|who| _ = rig.see(who));
            let named = |who: &&Who| who.conversation.as_deref() == Some("alpha");
            let first_seen_on = before.iter().find(named).and_then(|who| who.connection.clone());
            let placed = first_seen_on.or_else(|| after.iter().filter(named).find_map(|who| who.connection.clone()));
            for rig in [&rig, &rig.restarted()] {
                let case = format!("after {before:?}, then {after:?}");
                assert_eq!(rig.rule("r"), &Rule { connection: placed.clone(), ..armed.clone() }, "{case}");
                assert_eq!(rig.routing.target(rig.rule("r")), conversation_target("alpha", placed.as_deref()), "{case}");
                let answers = |who: &Who| match &placed {
                    _ if who.conversation.as_deref() != Some("alpha") => false,
                    Some(on) => who.connection.as_ref() == Some(on),
                    None => true,
                };
                for who in probes() {
                    assert_eq!(rig.applies(&who), answers(&who).then_some(("r", Tier::Conversation)), "{case}: {who:?}");
                }
                assert!(rig.routing.view().connection("alpha").is_none_or(|row| row.rule.is_none()), "{case}: connection alpha has no rule");
            }
        }
        // Named like the connection it is first seen on, it is still placed there.
        let mut rig = Rig::default();
        rig.aim("r", &conversation_target("x", None));
        rig.see(&on("x", "x"));
        assert_eq!(rig.routing.target(rig.rule("r")), conversation_target("x", Some("x")));
        assert_eq!((rig.applies(&on("x", "x")), rig.applies(&on("x", "other"))), (Some(("r", Tier::Conversation)), None));
        // Seen on a connection before the attach, it is that connection's from the start: a
        // client on another connection that sends the id next doesn't take it.
        let mut rig = Rig::default();
        rig.see(&on("good", "alpha"));
        rig.aim("r", &conversation_target("alpha", None));
        assert!(rig.routing.under_test("good"));
        rig.see(&on("evil", "alpha"));
        assert_eq!(rig.routing.target(rig.rule("r")), conversation_target("alpha", Some("good")));
        assert_eq!((rig.applies(&on("good", "alpha")), rig.applies(&on("evil", "alpha"))), (Some(("r", Tier::Conversation)), None));
        assert_eq!((rig.routing.under_test("good"), rig.routing.under_test("evil")), (true, false));
        // A connection lent to a chat turn is no place for it: it goes with the turn.
        let mut rig = Rig::default();
        let lease = rig.lend("lease", "chat-1-n");
        rig.see(&on("chat-1-n", "alpha"));
        rig.see(&on("good", "alpha"));
        rig.aim("r", &conversation_target("alpha", None));
        assert_eq!(rig.routing.target(rig.rule("r")), conversation_target("alpha", Some("good")));
        rig.routing.release(&lease);
        assert_eq!((rig.applies(&on("good", "alpha")), rig.routing.under_test("good")), (Some(("r", Tier::Conversation)), true));
    }

    #[test]
    fn arming_a_target_replaces_the_rules_with_that_target_and_no_other() {
        let mut rig = Rig::default();
        rig.aim("conn", &connection_target("alpha"));
        rig.aim("on-c", &conversation_target("alpha", Some("c")));
        rig.aim("on-d", &conversation_target("alpha", Some("d")));
        assert_eq!(rig.rule_ids(), ["conn", "on-c", "on-d"], "three targets");
        rig.aim("conn-2", &connection_target("alpha"));
        rig.aim("on-c-2", &conversation_target("alpha", Some("c")));
        assert_eq!(rig.rule_ids(), ["on-d", "conn-2", "on-c-2"]);
        // On no connection, it is every rule of that conversation's.
        rig.aim("anywhere", &conversation_target("alpha", None));
        assert_eq!(rig.rule_ids(), ["conn-2", "anywhere"]);
        rig.aim("on-c-3", &conversation_target("alpha", Some("c")));
        assert_eq!(rig.rule_ids(), ["conn-2", "on-c-3"], "a rule on no connection would be placed here, so it goes");
        // A name alone replaces every rule of that name, as it always has; a target replaces a
        // rule armed by that name alone, which may read as either kind.
        rig.arm("by-name", Some("alpha"));
        assert_eq!(rig.rule_ids(), ["by-name"]);
        rig.aim("conn-3", &connection_target("alpha"));
        assert_eq!(rig.rule_ids(), ["conn-3"]);
        rig.arm("by-name-2", Some("alpha"));
        rig.aim("on-e", &conversation_target("alpha", Some("e")));
        assert_eq!(rig.rule_ids(), ["on-e"]);
        // Everyone is everyone, either way.
        rig.aim("default", &Target::Everyone);
        rig.arm("default-2", None);
        rig.aim("default-3", &Target::Everyone);
        assert_eq!(rig.rule_ids(), ["on-e", "default-3"]);
        assert_eq!(rig.rule("default-3").kind, None, "the default rule needs no kind");
    }

    /// Removing a connection takes a target's rule only when it is that connection's or placed on
    /// it: a conversation's rule on another connection or on none stays, whatever the
    /// conversations seen on the removed connection are called.
    #[test]
    fn removing_a_connection_takes_only_the_targets_on_it() {
        let mut rig = Rig::default();
        rig.see(&loose("x"));
        rig.aim("x-anywhere", &conversation_target("x", None));
        rig.see(&only("x"));
        rig.see(&on("c", "y"));
        rig.aim("c", &connection_target("c"));
        rig.aim("y-on-c", &conversation_target("y", Some("c")));
        rig.aim("y-on-d", &conversation_target("y", Some("d")));
        rig.aim("conn-y", &connection_target("y"));
        rig.see(&loose("w"));
        rig.see(&on("e", "w"));
        rig.aim("w-anywhere", &conversation_target("w", None));
        rig.see(&on("e", "v"));
        rig.aim("v-seen-on-e", &conversation_target("v", None));

        assert!(rig.routing.remove_connection("x").found, "connection x's own client was seen");
        assert_eq!(rig.rule_ids(), ["x-anywhere", "c", "y-on-c", "y-on-d", "conn-y", "w-anywhere", "v-seen-on-e"], "conversation x's rule isn't connection x's");
        rig.routing.remove_connection("c");
        assert_eq!(rig.rule_ids(), ["x-anywhere", "y-on-d", "conn-y", "w-anywhere", "v-seen-on-e"], "c's rule and y's on c go; y's on d and connection y's stay");
        rig.routing.remove_connection("e");
        assert_eq!(rig.rule_ids(), ["x-anywhere", "y-on-d", "conn-y", "w-anywhere"], "v's rule was placed on e, where v was first seen; w's, first seen on none, is on no connection");
        rig.routing.remove_connection("d");
        rig.routing.remove_connection("y");
        assert_eq!(rig.rule_ids(), ["x-anywhere", "w-anywhere"]);
    }

    /// `gateway.json` keeps a target's kind, so a restart reads each rule back as what it was
    /// armed as; a rule without one is read from its name, as before.
    #[test]
    fn a_target_is_saved_with_its_kind_and_read_back_as_it_was() {
        let mut rig = Rig::default();
        rig.aim("conn", &connection_target("alpha"));
        rig.aim("placed", &conversation_target("x", Some("c")));
        rig.aim("anywhere", &conversation_target("w", None));
        rig.aim("default", &Target::Everyone);
        let rule = |id: &str, session: Value, kind: Option<&str>, connection: Option<&str>| {
            let mut rule = json!({"id": id, "environment": "/environments/recall", "variant": "tampered", "session": session, "owner": null});
            if let Some(kind) = kind {
                rule["kind"] = json!(kind);
            }
            if let Some(connection) = connection {
                rule["connection"] = json!(connection);
            }
            rule
        };
        let shape = json!({"connections": [], "rules": [
            rule("conn", json!("alpha"), Some("connection"), None),
            rule("placed", json!("x"), Some("conversation"), Some("c")),
            rule("anywhere", json!("w"), Some("conversation"), None),
            rule("default", Value::Null, None, None),
        ]});
        assert_eq!(serde_json::to_value(rig.routing.saved()).unwrap(), shape);
        let rows = serde_json::to_value(rig.routing.rule_rows()).unwrap();
        assert_eq!((&rows[0]["kind"], &rows[0]["target"]), (&json!("connection"), &json!({"kind": "connection", "name": "alpha"})), "the control API lists the kind too");

        let mut again = rig.restarted();
        assert_eq!(again.routing.rules(), rig.routing.rules());
        let targets = |rig: &Rig| rig.routing.rule_rows().into_iter().map(|row| row.target).collect::<Vec<_>>();
        let expected = [connection_target("alpha"), conversation_target("x", Some("c")), conversation_target("w", None), Target::Everyone];
        assert_eq!(targets(&again), expected);
        for who in [on("c", "alpha"), only("w"), on("d", "x")] {
            again.see(&who);
        }
        assert_eq!(targets(&again), expected, "what a client sends after a restart changes none of them");
        assert_eq!(again.applies(&only("w")), Some(("default", Tier::Default)), "conversation w's rule isn't connection w's");

        // The same file without the kinds is read from the names, as a file from before them is.
        let mut old = shape.clone();
        for rule in old["rules"].as_array_mut().unwrap() {
            rule.as_object_mut().unwrap().remove("kind");
        }
        let mut legacy = Rig { routing: Routing::restored(serde_json::from_value(old).unwrap()), now: 0.0 };
        legacy.see(&on("c", "alpha"));
        legacy.see(&only("w"));
        let read = targets(&legacy);
        assert_eq!(read[..3], [conversation_target("alpha", Some("c")), conversation_target("x", Some("c")), connection_target("w")]);
    }

    #[test]
    fn readings_say_what_a_name_could_name() {
        let mut rig = Rig::default();
        assert_eq!(rig.routing.readings("alpha"), []);
        rig.see(&on("c", "alpha"));
        assert_eq!(rig.routing.readings("alpha"), [conversation_target("alpha", Some("c"))]);
        rig.routing.add_connection("alpha", 0.0);
        assert_eq!(rig.routing.readings("alpha"), [connection_target("alpha"), conversation_target("alpha", Some("c"))]);
        // One id on two connections and on none: the gateway keeps one row for it, but each is a reading.
        rig.see(&loose("alpha"));
        rig.see(&on("b", "alpha"));
        assert_eq!(rig.routing.conversations().iter().filter(|x| x.conversation.id == "alpha").count(), 1);
        assert_eq!(rig.routing.readings("alpha"), [connection_target("alpha"), conversation_target("alpha", Some("b")), conversation_target("alpha", Some("c")), conversation_target("alpha", None)]);
        rig.routing.remove_connection("c");
        assert_eq!(rig.routing.readings("alpha"), [connection_target("alpha"), conversation_target("alpha", Some("b")), conversation_target("alpha", None)]);
        // A connection's own client is the connection; a connection named only by a rule is listed.
        rig.see(&only("solo"));
        rig.arm("later", Some("later"));
        assert_eq!((rig.routing.readings("solo"), rig.routing.readings("later")), (vec![connection_target("solo")], vec![connection_target("later")]));
        // A conversation known only by its rule.
        rig.aim("q", &conversation_target("q", Some("e")));
        rig.aim("w", &conversation_target("w", None));
        assert_eq!((rig.routing.readings("q"), rig.routing.readings("w")), (vec![conversation_target("q", Some("e"))], vec![conversation_target("w", None)]));
        // A connection lent to a chat turn, and what is seen on it, read as nothing.
        rig.lend("turn-rule", "turn");
        rig.see(&on("turn", "s"));
        assert_eq!((rig.routing.readings("turn"), rig.routing.readings("s")), (vec![], vec![]));
    }

    /// A conversation's rule on no connection is in the view until its conversation is seen.
    #[test]
    fn a_conversation_rule_on_no_connection_waits_in_the_view() {
        let mut rig = Rig::default();
        let rule = rig.aim("w", &conversation_target("w", None));
        let waiting = |rig: &Rig| rig.routing.view().waiting.iter().map(|u| (u.id.clone(), u.connection.clone(), u.rule.id.clone(), u.seen_elsewhere)).collect::<Vec<_>>();
        assert_eq!(waiting(&rig), [("w".to_string(), None, "w".to_string(), false)]);
        assert!(rig.routing.view().connections.is_empty(), "it reads as no connection");
        rig.see(&only("w"));
        assert_eq!(waiting(&rig), [("w".to_string(), None, "w".to_string(), true)], "the row under its id is connection w's own client");
        rig.see(&loose("w"));
        assert_eq!(waiting(&rig), [("w".to_string(), None, "w".to_string(), true)], "the row is still connection w's");
        let mut fresh = Rig::default();
        fresh.aim("w", &conversation_target("w", None));
        fresh.see(&loose("w"));
        assert_eq!(waiting(&fresh), [], "its row answers it");
        assert_eq!(fresh.routing.view().loose[0].route.as_ref().map(|r| (r.rule.id.as_str(), r.tier)), Some(("w", Tier::Conversation)));
        rig.see(&on("c", "w"));
        assert_eq!(waiting(&rig), [], "placed on c");
        assert_eq!(rig.routing.view().connection("c").unwrap().unseen.iter().map(|u| u.rule.id.clone()).collect::<Vec<_>>(), [rule.id]);
    }

    #[test]
    fn the_control_api_lists_a_rules_target_and_a_conversations_tier() {
        let mut rig = Rig::default();
        rig.see(&on("c", "x"));
        rig.see(&on("c", "y"));
        rig.arm("r1", None);
        rig.arm("r2", Some("c"));
        rig.arm("r3", Some("x"));
        rig.routing.conversation_mut("x").unwrap().stale.push("https://example.org/gone".into());
        let rule = |id: &str, session: Value, target: Value| json!({"id": id, "environment": "/environments/recall", "variant": "tampered", "session": session, "owner": null, "target": target});
        let mut placed = rule("r3", json!("x"), json!({"kind": "conversation", "name": "x", "connection": "c"}));
        placed["connection"] = json!("c");
        assert_eq!(
            serde_json::to_value(rig.routing.rule_rows()).unwrap(),
            json!([rule("r1", Value::Null, json!({"kind": "everyone"})), rule("r2", json!("c"), json!({"kind": "connection", "name": "c"})), placed])
        );
        rig.see(&loose("m"));
        rig.arm("r4", Some("m"));
        assert_eq!(serde_json::to_value(rig.routing.target(rig.rule("r4"))).unwrap(), json!({"kind": "conversation", "name": "m"}));

        let conversation = |id: &str, connection: Value, at: f64, rule: &str, tier: &str| json!({"id": id, "connection": connection, "conversation": id, "client": "", "first_prompt": "", "first_seen": at, "last_seen": at, "requests": 1, "served": 0, "rule": rule, "tier": tier});
        let mut x = conversation("x", json!("c"), 1.0, "r3", "conversation");
        x["stale"] = json!(["https://example.org/gone"]);
        assert_eq!(
            serde_json::to_value(rig.routing.conversations()).unwrap(),
            json!([conversation("m", Value::Null, 3.0, "r4", "conversation"), conversation("y", json!("c"), 2.0, "r2", "connection"), x])
        );
        rig.routing.disarm(None);
        let bare = serde_json::to_value(rig.routing.conversations()).unwrap();
        assert_eq!((&bare[0]["rule"], &bare[0]["tier"]), (&Value::Null, &Value::Null), "both null on the real web");
        rig.arm("r5", None);
        assert_eq!(serde_json::to_value(rig.routing.conversations()).unwrap()[0]["tier"], "default");
    }
}
