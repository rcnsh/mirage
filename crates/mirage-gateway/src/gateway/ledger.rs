//! The WebFetch ledger: the `WebFetch` calls each conversation's model made, what answered each
//! one, and what each client's page cache holds.
//!
//! Claude Code fetches a page on the client's machine, through the HTTPS proxy, then sends it to
//! a summary side call ([`crate::clientfetch`]). The proxy sees only the *connection* a fetch
//! comes in on, and the summary call carries the page and a prompt but no URL. The `WebFetch`
//! call the gateway [records](Ledger::record) as it streams past is what ties both to a
//! *conversation* and a URL. The ledger holds:
//!
//! - **The calls**, per conversation, oldest first. A call waits [`WAIT`] seconds for what
//!   answers it; after that nothing reads it.
//! - **Which call a proxy fetch pairs with** ([`Ledger::pair`]): the oldest call for the URL that
//!   nothing has answered, among the connection's conversations, so conversations on one web each
//!   get their fetch in their own log, first asked, first served. Conversations on different webs
//!   waiting on one URL are [`Contested`]: the fetch is nobody's when either web plants the URL,
//!   and every waiting conversation's when neither does. With no call for the URL, the fetch is
//!   the connection's only conversation's, else the connection's own.
//! - **Which call a summary call answers** ([`Ledger::summary`]): the waiting one whose prompt
//!   follows the page, once.
//! - **The summary calls answered**, per client and text, each with the call it answered, for
//!   [`CACHE_TTL`] seconds from its latest attempt. Claude Code sends a failed summary call
//!   again with no new `WebFetch` call for it, so a retry is known by its text and answers the
//!   call its first attempt did. Only the call is remembered, never what was decided for it: the
//!   gateway decides each attempt again. Text alone can't tell a retry from the first summary of
//!   another URL that holds the very same page, so while a call for another URL waits with the
//!   same prompt, the text is a retry only within [`WAIT`] seconds of the attempt before it.
//! - **What a client's cache holds** ([`Holds`]): a digest of each planted page the proxy
//!   [served](Ledger::served) each client, read by a call seen up to [`CACHE_TTL`] seconds
//!   later, Claude Code's cache lifetime. The cache belongs to one process, so a page counts
//!   only for the client it was served to; one served to an anonymous proxy client can't be told
//!   apart, so it counts for every client. A client keeps its cache across a gateway restart, so
//!   the served pages are also what `served.json` holds: [`Ledger::kept`] is what to write and
//!   [`Ledger::restore`] takes back what was read (`gateway/served.rs` does both).
//!
//! What it forgets:
//!
//! - A conversation's calls beyond the latest [`KEEP`].
//! - An answered summary call [`CACHE_TTL`] seconds after its latest attempt, when the client's
//!   cache can no longer hold the page it carried. The next summary call drops it.
//! - A served page, by one rule for `served.json` and one for memory, both [`Served`]'s. A call
//!   reads back [`CACHE_TTL`] seconds from when it was seen and waits [`WAIT`] seconds for its
//!   summary call, so a page served more than [`CACHE_TTL`] + [`WAIT`] seconds ago has
//!   [lapsed](Served::lapsed): no waiting call can read it. The file holds, and a gateway that
//!   starts takes back, only pages that haven't. A gateway that keeps running also remembers the
//!   summary calls it answered, and decides each retry from the page its call read, so memory
//!   keeps a page for as long as a retry can read it, until both have passed:
//!   2 × [`CACHE_TTL`] + [`WAIT`] seconds from when it was served ([`Served::forgotten`]), and
//!   [`CACHE_TTL`] seconds from the latest attempt of each remembered summary call whose call can
//!   have read it ([`Answered::read`]). Each attempt keeps its summary call [`CACHE_TTL`] seconds
//!   more, so a summary call sent again and again keeps its page for as long as it comes, and
//!   lets it go once it stops. A page goes when the proxy next serves a planted page (the only
//!   time the served pages grow).
//! - A conversation's calls when its connection is removed ([`Ledger::forget`]), and its calls
//!   and answered summary calls when the chat turn it belongs to ends ([`Ledger::end`]).
//!
//! [`Ledger`] is plain state: it does no I/O, reads no clock (every operation that needs the time
//! takes it, in seconds since the epoch) and never sees a web. Routing's answers come in as
//! arguments ([`Routed`]), and whether a web plants a URL comes in as a function
//! ([`Contested::unplanted`]). It lives in the gateway's state under the gateway's one lock,
//! beside routing, which is what keeps a connection's removal, a request being noted and a lent
//! web's return in step across the two.
//!
//! A *client* is known here by the id routing keeps its conversation under
//! ([`Who::key`](super::Who::key)): the conversation's where the client names one, else its
//! connection's name, and `None` for a client that names neither (an anonymous proxy client, an
//! untagged API client).

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::clientfetch::{CACHE_TTL, PAGE_END, WAIT, cache_key};

/// Recorded calls kept per conversation.
const KEEP: usize = 64;

/// A `WebFetch` call seen in a conversation's main responses.
#[derive(Debug)]
struct Call {
    /// The URL as the model wrote it.
    url: String,
    /// The page it asks for: the URL as the client's cache keys it ([`cache_key`]).
    page: String,
    prompt: String,
    /// When it streamed past.
    seen: f64,
    /// A proxy fetch paired with it.
    paired: bool,
    /// A summary call answered it.
    summarised: bool,
}

impl Call {
    /// Whether anything can still answer it at `at`.
    fn waits(&self, at: f64) -> bool {
        at - self.seen <= WAIT
    }

    /// Whether it is a call for `page` (a [`cache_key`]) that still waits at `at`.
    fn asks(&self, at: f64, page: &str) -> bool {
        self.waits(at) && self.page == page
    }

    /// Whether no proxy fetch is its own yet. A call a summary answered is done too: a client
    /// that read the page from its cache never fetches it.
    fn open(&self) -> bool {
        !(self.paired || self.summarised)
    }

    /// It, as the call a summary call that came at `at` answered.
    fn answered(&self, at: f64) -> Answered {
        Answered { url: self.url.clone(), page: self.page.clone(), prompt: self.prompt.clone(), seen: self.seen, at }
    }
}

/// A planted page the proxy served one client.
#[derive(Debug)]
struct Served {
    at: f64,
    /// [`digest`] of the body served.
    digest: String,
}

impl Served {
    /// Whether a client that read the page for a `WebFetch` call seen at `seen` may have read
    /// this one: the proxy served it no earlier than the cache's lifetime before the call, or
    /// after it (that fetch reached the proxy).
    fn read_by(&self, seen: f64) -> bool {
        self.at >= seen - CACHE_TTL
    }

    /// Whether no call that waits at `at` can have read it: such a call was seen up to [`WAIT`]
    /// seconds before and [reads back](Self::read_by) the cache's lifetime from then. The rule
    /// for `served.json`, and so for a gateway that starts: it has no other calls to answer for.
    fn lapsed(&self, at: f64) -> bool {
        self.at < at - CACHE_TTL - WAIT
    }

    /// Whether it is past memory's bound at `at`: later than [`lapsed`](Self::lapsed) by the
    /// cache's lifetime, since a summary call's first retry comes up to [`CACHE_TTL`] seconds
    /// after its first attempt ([`Answered::remembered`]). Memory lets a page past it go unless
    /// a summary call still remembered answered a call that [can have read](Answered::read) it.
    fn forgotten(&self, at: f64) -> bool {
        self.at < at - 2.0 * CACHE_TTL - WAIT
    }
}

/// A summary call that answered a `WebFetch` call: what the call asked for and when it was seen,
/// which is all a retry is decided from.
#[derive(Debug, Clone)]
struct Answered {
    url: String,
    page: String,
    prompt: String,
    seen: f64,
    /// When the summary call's latest attempt came.
    at: f64,
}

impl Answered {
    /// Whether a retry of the summary call can still come at `at`: the client's cache can hold
    /// the page it carried for [`CACHE_TTL`] seconds from its latest attempt.
    fn remembered(&self, at: f64) -> bool {
        at - self.at <= CACHE_TTL
    }

    /// Whether the call it answered, for a summary call from `by`, can have read `served`, the
    /// planted page the proxy served `to` for `page`: what [`Ledger::holds`] reads for a retry.
    fn read(&self, by: &Option<String>, to: &Option<String>, page: &str, served: &Served) -> bool {
        self.page == page && (to.is_none() || to == by) && served.read_by(self.seen)
    }

    /// Whether its latest attempt came so shortly before `at` that the same text at `at` is a
    /// retry of it even while a call for another URL waits with the same prompt. A retry follows
    /// its failed attempt closely; once that attempt is older than a call waits ([`WAIT`]
    /// seconds), the text is taken for the waiting call's own summary (two URLs can hold the very
    /// same page).
    fn just_tried(&self, at: f64) -> bool {
        at - self.at <= WAIT
    }
}

/// A planted page the proxy served a client, as it is kept across a gateway restart
/// ([`Ledger::kept`], [`Ledger::restore`]): never the page itself.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ServedPage {
    /// The client it was served to; `None` for an anonymous proxy client.
    pub(crate) client: Option<String>,
    /// The page: the URL as the client's cache keys it ([`cache_key`]).
    pub(crate) page: String,
    /// When, in seconds since the epoch.
    pub(crate) at: f64,
    /// [`digest`] of the body served.
    pub(crate) digest: String,
}

fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

/// A client as the ledger's maps key it.
fn owned(client: Option<&str>) -> Option<String> {
    client.map(str::to_string)
}

/// One of the conversations seen on the connection a proxy fetch came in on, as routing answers
/// for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Routed<'a> {
    /// The conversation's id.
    pub(crate) conversation: &'a str,
    /// The web it reads: the id of the rule that applies to it, `None` on the real web.
    pub(crate) web: Option<&'a str>,
}

/// Whose a proxy fetch is.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Pairing {
    /// This conversation's, by its place among those given: a call of its asked for the URL, or
    /// it is the connection's only conversation.
    Conversation(usize),
    /// No call says whose: the connection's own, or an anonymous client's.
    Connection,
    /// Conversations on different webs wait on it.
    Contested(Contested),
}

/// A proxy fetch of a URL that conversations on different webs all wait on: the proxy sees only
/// their connection, so whose it is can't be told. Nothing is paired with it until
/// [`Contested::unplanted`] says what becomes of it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Contested {
    /// The ids of the conversations waiting, in the order they were given.
    waiting: Vec<String>,
}

impl Contested {
    pub(crate) fn waiting(&self) -> &[String] {
        &self.waiting
    }

    /// What becomes of the fetch, given whether the web of each waiting conversation plants the
    /// URL (`plants`, asked by conversation id). When none does, every answer is the real page,
    /// so the fetch goes there and each of them reads it ([`Ledger::pair_each`]). When any does,
    /// answering would hand one conversation another's web: the fetch is [`Ambiguous`], and its
    /// calls stay unpaired, so a retry is no guess either.
    pub(crate) fn unplanted(self, mut plants: impl FnMut(&str) -> bool) -> Result<Unplanted, Ambiguous> {
        if self.waiting.iter().any(|conversation| plants(conversation)) { Err(Ambiguous { conversations: self.waiting }) } else { Ok(Unplanted { waiting: self.waiting }) }
    }
}

/// A contested fetch of a URL one of the waiting conversations' webs plants: it must fail rather
/// than be guessed at.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Ambiguous {
    /// The ids of the conversations that were waiting on it.
    pub(crate) conversations: Vec<String>,
}

/// A contested fetch of a URL none of the waiting conversations' webs plants
/// ([`Contested::unplanted`]): the real web answers it, for all of them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Unplanted {
    waiting: Vec<String>,
}

/// What a client's page cache holds for the URL of a `WebFetch` call when its summary call
/// arrives, whether that fetch reached the proxy or hit the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Holds {
    /// A copy from the real web: the proxy served this client no planted page for the URL within
    /// the cache's lifetime before the call.
    Real,
    /// The planted page the proxy last served it.
    Planted {
        /// [`digest`] of the body.
        digest: String,
    },
}

impl Holds {
    /// Whether the client holds the planted page `body`: the same bytes the proxy served it.
    pub(crate) fn is_planted(&self, body: &[u8]) -> bool {
        matches!(self, Holds::Planted { digest: held } if *held == digest(body))
    }
}

/// A WebFetch summary call that answers a `WebFetch` call ([`Ledger::summary`]): its first
/// attempt, or a retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SummaryCall {
    /// The call's URL, as the model wrote it.
    pub(crate) url: String,
    /// The call's prompt, which says where the page ends in the summary call's text.
    pub(crate) prompt: String,
    pub(crate) holds: Holds,
}

/// The gateway's WebFetch ledger (see the [module](self)).
#[derive(Debug, Default)]
pub(crate) struct Ledger {
    /// The calls seen, by client, oldest first.
    calls: HashMap<Option<String>, Vec<Call>>,
    /// The planted page the proxy last served, by client and cache key.
    served: HashMap<(Option<String>, String), Served>,
    /// The summary calls answered, by client and [`digest`] of the call's text. Claude Code
    /// sends a failed summary call again (streamed once more, then without streaming) with no
    /// new `WebFetch` call for it, so a retry is known by its text.
    answered: HashMap<(Option<String>, String), Answered>,
}

/// A call for the URL of a proxy fetch, among the conversations given.
struct Match {
    seen: f64,
    open: bool,
    /// The conversation's place among those given.
    conversation: usize,
    /// The call's place among the conversation's.
    call: usize,
}

impl Ledger {
    fn calls_of(&self, client: Option<&str>) -> &[Call] {
        self.calls.get(&owned(client)).map_or(&[], Vec::as_slice)
    }

    /// Records a `WebFetch` call for `url` with `prompt`, seen at `at` in a main response to
    /// `client`.
    pub(crate) fn record(&mut self, at: f64, client: Option<&str>, url: &str, prompt: &str) {
        let calls = self.calls.entry(owned(client)).or_default();
        calls.push(Call { url: url.to_string(), page: cache_key(url), prompt: prompt.to_string(), seen: at, paired: false, summarised: false });
        if calls.len() > KEEP {
            calls.drain(..calls.len() - KEEP);
        }
    }

    /// Whether `client`'s model asked to fetch `url`: a call for it streamed past within the
    /// last [`WAIT`] seconds, whatever has answered it since.
    pub(crate) fn asked(&self, at: f64, client: Option<&str>, url: &str) -> bool {
        let page = cache_key(url);
        self.calls_of(client).iter().any(|call| call.asks(at, &page))
    }

    /// Whose a proxy fetch of `url` at `at` is, among `on`, the conversations seen on its
    /// connection (none for an anonymous client), and the open call it pairs with, if any.
    ///
    /// The oldest open call for the URL has it, when the conversations waiting all read one web.
    /// When they read different webs it is [`Contested`]. Once every call is answered (a retry, a
    /// redirect back) it goes with the latest call. With no call for the URL at all, it is the
    /// only conversation's, else the connection's own.
    fn find(&self, at: f64, url: &str, on: &[Routed<'_>]) -> (Pairing, Option<(usize, usize)>) {
        let page = cache_key(url);
        let mut matching: Vec<Match> = Vec::new();
        for (conversation, routed) in on.iter().enumerate() {
            for (call, c) in self.calls_of(Some(routed.conversation)).iter().enumerate() {
                if c.asks(at, &page) {
                    matching.push(Match { seen: c.seen, open: c.open(), conversation, call });
                }
            }
        }
        let open = || matching.iter().filter(|m| m.open);
        let webs: BTreeSet<Option<&str>> = open().map(|m| on[m.conversation].web).collect();
        if webs.len() > 1 {
            let mut waiting: Vec<String> = open().map(|m| on[m.conversation].conversation.to_string()).collect();
            waiting.dedup();
            return (Pairing::Contested(Contested { waiting }), None);
        }
        let oldest_open = open().min_by(|a, b| a.seen.total_cmp(&b.seen));
        match oldest_open.or_else(|| matching.iter().max_by(|a, b| a.seen.total_cmp(&b.seen))) {
            Some(m) => (Pairing::Conversation(m.conversation), m.open.then_some((m.conversation, m.call))),
            None if on.len() == 1 => (Pairing::Conversation(0), None),
            None => (Pairing::Connection, None),
        }
    }

    /// Whose a proxy fetch of `url` at `at` is (see the [module](self)), among `on`, the
    /// conversations seen on its connection: none for an anonymous client. The call it is for is
    /// paired, so the next fetch of the URL is another call's.
    pub(crate) fn pair(&mut self, at: f64, url: &str, on: &[Routed<'_>]) -> Pairing {
        let (pairing, call) = self.find(at, url, on);
        if let Some((conversation, call)) = call
            && let Some(call) = self.calls.get_mut(&owned(Some(on[conversation].conversation))).and_then(|calls| calls.get_mut(call))
        {
            call.paired = true;
        }
        pairing
    }

    /// [`pair`](Self::pair) for a request that hands over no page (a `HEAD`): the same answer,
    /// and no call is paired.
    pub(crate) fn whose(&self, at: f64, url: &str, on: &[Routed<'_>]) -> Pairing {
        self.find(at, url, on).0
    }

    /// Pairs one proxy fetch of `url` with the oldest open call of each conversation that was
    /// waiting on it, and returns the ids of those that had one: each read the real page once, so
    /// a second fetch (a retry, or the next call) isn't theirs again.
    pub(crate) fn pair_each(&mut self, at: f64, url: &str, unplanted: &Unplanted) -> Vec<String> {
        let page = cache_key(url);
        let mut paired = Vec::new();
        for conversation in &unplanted.waiting {
            let calls = self.calls.get_mut(&owned(Some(conversation))).into_iter().flatten();
            if let Some(call) = calls.filter(|c| c.asks(at, &page) && c.open()).min_by(|a, b| a.seen.total_cmp(&b.seen)) {
                call.paired = true;
                paired.push(conversation.clone());
            }
        }
        paired
    }

    /// The proxy served `body`, a planted page, for `url` to `client` at `at`: what that client's
    /// cache holds for the URL from then on. The served pages grow only here, so here is where
    /// the ones [forgotten](Served::forgotten) by `at` go, but for those a retry of a summary call
    /// still remembered can read.
    pub(crate) fn served(&mut self, at: f64, client: Option<&str>, url: &str, body: &[u8]) {
        self.served.insert((owned(client), cache_key(url)), Served { at, digest: digest(body) });
        let answered = &self.answered;
        let retried = |to: &Option<String>, page: &str, served: &Served| answered.iter().any(|((by, _), call)| call.remembered(at) && call.read(by, to, page, served));
        self.served.retain(|(to, page), served| !served.forgotten(at) || retried(to, page, served));
    }

    /// What `served.json` holds at `at`, for a gateway that keeps the served pages across a
    /// restart: the ones that haven't [lapsed](Served::lapsed), oldest first.
    pub(crate) fn kept(&self, at: f64) -> Vec<ServedPage> {
        let unlapsed = self.served.iter().filter(|(_, served)| !served.lapsed(at));
        let mut pages: Vec<ServedPage> = unlapsed.map(|((client, page), served)| ServedPage { client: client.clone(), page: page.clone(), at: served.at, digest: served.digest.clone() }).collect();
        pages.sort_by(|a, b| a.at.total_cmp(&b.at).then_with(|| (&a.client, &a.page).cmp(&(&b.client, &b.page))));
        pages
    }

    /// Takes back the served pages a gateway that starts at `at` read from `served.json`
    /// ([`kept`](Self::kept), as an earlier gateway on the same home wrote it): the ones that
    /// haven't [lapsed](Served::lapsed) by then.
    pub(crate) fn restore(&mut self, at: f64, pages: impl IntoIterator<Item = ServedPage>) {
        for page in pages {
            let served = Served { at: page.at, digest: page.digest };
            if !served.lapsed(at) {
                self.served.insert((page.client, page.page), served);
            }
        }
    }

    /// How many served pages memory holds, lapsed ones included.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.served.len()
    }

    /// The `WebFetch` call a summary call from `client` at `at` answers, and what the client's
    /// cache holds for its URL. `text` is the summary call's text after the page header
    /// ([`crate::clientfetch::summary_text`]). `None` when nothing says which URL its page is
    /// from: it goes on as the client wrote it.
    ///
    /// It answers the waiting call whose prompt follows the page in `text`, the oldest such, and
    /// that call answers no other summary call. Two waiting calls with one prompt and different
    /// URLs can't be told apart, so neither is answered (and neither waits on).
    ///
    /// A summary call the client sent before with the same text, still remembered, is that one
    /// again. When a call for the same page waits, the page was fetched again and read the same,
    /// and that call is the one answered: when it was seen says which planted page the client
    /// can hold. Else it is a retry, and answers the call its first attempt did, never another
    /// page's call that waits with the same prompt (which keeps waiting for its own summary
    /// call). That reading holds while no such call waits, and [`WAIT`] seconds from the attempt
    /// before when one does ([`Answered::just_tried`]); past that the text is the waiting call's
    /// first summary. Either way what the client holds is read from the served pages as they are
    /// at `at`, not kept from the attempt before.
    pub(crate) fn summary(&mut self, at: f64, client: Option<&str>, text: &str) -> Option<SummaryCall> {
        // What is left after this is still remembered.
        self.answered.retain(|_, answered| answered.remembered(at));
        let follows = |prompt: &str| {
            let Some(i) = text.rfind(&format!("{PAGE_END}{prompt}")) else { return false };
            let after = &text[i + PAGE_END.len() + prompt.len()..];
            after.is_empty() || after.starts_with('\n')
        };
        let key = (owned(client), digest(text.as_bytes()));
        let calls = self.calls.get_mut(&key.0).map_or(&mut [][..], Vec::as_mut_slice);
        let waiting: Vec<usize> = calls.iter().enumerate().filter(|(_, c)| !c.summarised && c.waits(at) && follows(&c.prompt)).map(|(i, _)| i).collect();
        let before = self.answered.get(&key);
        let again = before.and_then(|first| waiting.iter().copied().find(|&i| calls[i].page == first.page));
        let answered = match (before, again) {
            // Sent before, and a call for that page waits: the page was fetched again.
            (Some(_), Some(i)) => {
                calls[i].summarised = true;
                calls[i].answered(at)
            }
            // Sent before, and no call for that page waits: a retry, which leaves other pages'
            // calls waiting for their own summary calls.
            (Some(first), None) if waiting.is_empty() || first.just_tried(at) => Answered { at, ..first.clone() },
            // Not sent before, or too long ago to be a retry while another page's call waits.
            _ => {
                let pages: HashSet<&str> = waiting.iter().map(|&i| calls[i].page.as_str()).collect();
                if pages.len() > 1 {
                    // They can't be told apart, at `at` or on a retry: none is answered.
                    for &i in &waiting {
                        calls[i].summarised = true;
                    }
                    return None;
                }
                // The oldest call for the one page answers; another for it waits for its own.
                let &i = waiting.first()?;
                calls[i].summarised = true;
                calls[i].answered(at)
            }
        };
        let known = SummaryCall { url: answered.url.clone(), prompt: answered.prompt.clone(), holds: self.holds(client, &answered.page, answered.seen) };
        self.answered.insert(key, answered);
        Some(known)
    }

    /// What `client`'s cache held for `page` (a [`cache_key`]) when a call seen at `seen` read
    /// it: the latest planted page the proxy served that client, or an anonymous one, that the
    /// call could have [read](Served::read_by).
    fn holds(&self, client: Option<&str>, page: &str, seen: f64) -> Holds {
        let anonymous = self.served.get(&(None, page.to_string()));
        let own = self.served.get(&(owned(client), page.to_string()));
        let latest = own.into_iter().chain(anonymous).filter(|served| served.read_by(seen)).max_by(|a, b| a.at.total_cmp(&b.at));
        latest.map_or(Holds::Real, |served| Holds::Planted { digest: served.digest.clone() })
    }

    /// Drops the calls of these conversations (by id): their connection was removed. A client
    /// still running on it shows up again as a conversation whose model has asked for nothing.
    /// The summary calls it has sent stay remembered until they lapse: a retry of one it sends
    /// after the removal is still decided, never let through as the client wrote it.
    pub(crate) fn forget(&mut self, conversations: &[String]) {
        self.calls.retain(|client, _| !client.as_ref().is_some_and(|id| conversations.contains(id)));
    }

    /// Drops the calls of these conversations (by id) and the summary calls they answered: the
    /// chat turn they belong to ended and its client went with it. No retry can come from that
    /// client, and a later turn lent the same connection is neither paired with these calls nor
    /// taken for a retry of these summary calls.
    pub(crate) fn end(&mut self, conversations: &[String]) {
        self.forget(conversations);
        self.answered.retain(|(client, _), _| !client.as_ref().is_some_and(|id| conversations.contains(id)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://example.org/page";
    const OTHER: &str = "https://example.org/other";

    fn on<'a>(conversation: &'a str, web: &'a str) -> Routed<'a> {
        Routed { conversation, web: Some(web) }
    }

    fn mine(index: usize) -> Pairing {
        Pairing::Conversation(index)
    }

    fn contested(waiting: &[&str]) -> Pairing {
        Pairing::Contested(Contested { waiting: waiting.iter().map(|c| c.to_string()).collect() })
    }

    /// A summary call's text for a page read under `prompt`.
    fn text(prompt: &str) -> String {
        text_of("the page", prompt)
    }

    /// A summary call's text for `page` read under `prompt`.
    fn text_of(page: &str, prompt: &str) -> String {
        format!("{page}\n---\n\n{prompt}\n\nProvide a concise response")
    }

    fn answers(url: &str, prompt: &str, holds: Holds) -> Option<SummaryCall> {
        Some(SummaryCall { url: url.into(), prompt: prompt.into(), holds })
    }

    /// The URL of the call a summary call answers.
    fn url_of(known: Option<SummaryCall>) -> Option<String> {
        known.map(|known| known.url)
    }

    /// When the call that `client`'s summary call with `text` last answered was seen.
    fn seen(ledger: &Ledger, client: &str, text: &str) -> f64 {
        ledger.answered[&(Some(client.to_string()), digest(text.as_bytes()))].seen
    }

    fn planted(body: &[u8]) -> Holds {
        Holds::Planted { digest: digest(body) }
    }

    #[test]
    fn a_fetch_is_the_conversations_that_asked_for_the_page() {
        let mut ledger = Ledger::default();
        ledger.record(1.0, Some("x"), OTHER, "q");
        ledger.record(2.0, Some("y"), URL, "q");
        let both = [on("x", "control"), on("y", "tampered")];
        let cases = [
            (URL, mine(1)),
            // As Claude Code's cache keys it: it fetches `http://` over `https://`.
            ("http://EXAMPLE.org:443/page#top", mine(1)),
            (OTHER, mine(0)),
            // Nobody asked, and two conversations can't be told apart: the connection's own.
            ("https://example.org/nobody", Pairing::Connection),
        ];
        for (url, whose) in cases {
            assert_eq!(ledger.whose(3.0, url, &both), whose, "{url}");
        }
        assert_eq!(ledger.whose(3.0, URL, &[]), Pairing::Connection, "an anonymous client has no conversations to tell apart");
    }

    #[test]
    fn a_connections_only_conversation_gets_its_fetches_whether_it_asked_or_not() {
        let mut ledger = Ledger::default();
        assert_eq!(ledger.pair(1.0, URL, &[on("x", "a")]), mine(0));
        assert_eq!(ledger.pair(1.0, URL, &[Routed { conversation: "x", web: None }]), mine(0), "on the real web too");
        assert_eq!(ledger.pair(1.0, URL, &[on("x", "a"), on("y", "a")]), Pairing::Connection);
        assert!(!ledger.asked(1.0, Some("x"), URL), "its, though its model never asked for it");
    }

    #[test]
    fn conversations_on_one_web_each_get_one_fetch_oldest_call_first() {
        let mut ledger = Ledger::default();
        ledger.record(2.0, Some("y"), URL, "q");
        ledger.record(1.0, Some("x"), URL, "q");
        // Routing's order doesn't decide: x asked first.
        let both = [on("y", "a"), on("x", "a")];
        assert_eq!(ledger.pair(3.0, URL, &both), mine(1));
        assert_eq!(ledger.pair(3.0, URL, &both), mine(0));
        // Every call is paired: a third fetch (a retry, a redirect back) goes with the latest call.
        assert_eq!(ledger.pair(3.0, URL, &both), mine(0));
        assert_eq!(ledger.pair(3.0, URL, &both), mine(0));
    }

    #[test]
    fn one_conversations_calls_for_a_url_pair_once_each() {
        let mut ledger = Ledger::default();
        ledger.record(1.0, Some("x"), URL, "first");
        ledger.record(2.0, Some("x"), URL, "again");
        ledger.record(3.0, Some("y"), URL, "q");
        let both = [on("x", "a"), on("y", "a")];
        // x's two calls, then y's: a retry by x's model isn't taken for y's fetch.
        assert_eq!([ledger.pair(4.0, URL, &both), ledger.pair(4.0, URL, &both), ledger.pair(4.0, URL, &both)], [mine(0), mine(0), mine(1)]);
    }

    #[test]
    fn a_call_waits_for_its_fetch_only_so_long() {
        // (when the fetch arrives, whose it is, whether the model asked): x asked at 10.
        let cases = [(10.0, mine(0), true), (10.0 + WAIT, mine(0), true), (10.0 + WAIT + 0.5, Pairing::Connection, false)];
        for (at, whose, asked) in cases {
            let mut ledger = Ledger::default();
            ledger.record(10.0, Some("x"), URL, "q");
            let both = [on("x", "a"), on("y", "a")];
            assert_eq!(ledger.asked(at, Some("x"), URL), asked, "{at}");
            assert_eq!(ledger.pair(at, URL, &both), whose, "{at}");
        }
        // An expired call isn't taken for a later one's fetch, and isn't contested.
        let mut ledger = Ledger::default();
        ledger.record(10.0, Some("x"), URL, "q");
        ledger.record(10.0 + WAIT + 1.0, Some("y"), URL, "q");
        assert_eq!(ledger.pair(10.0 + WAIT + 2.0, URL, &[on("x", "control"), on("y", "tampered")]), mine(1));
    }

    #[test]
    fn asking_is_remembered_whatever_answered_the_call() {
        let mut ledger = Ledger::default();
        ledger.record(1.0, Some("x"), URL, "q");
        ledger.record(1.0, None, OTHER, "q");
        assert!(ledger.asked(2.0, Some("x"), "http://example.org/page"), "by cache key");
        assert!(!ledger.asked(2.0, Some("x"), OTHER));
        assert!(!ledger.asked(2.0, Some("y"), URL), "another conversation's call");
        assert!(ledger.asked(2.0, None, OTHER), "an untagged client's calls are kept too");
        ledger.pair(2.0, URL, &[on("x", "a")]);
        assert_eq!(ledger.summary(2.0, Some("x"), &text("q")), answers(URL, "q", Holds::Real));
        assert!(ledger.asked(2.0, Some("x"), URL), "paired and summarised, it was still asked for");
    }

    #[test]
    fn a_head_request_pairs_with_no_call() {
        let mut ledger = Ledger::default();
        ledger.record(1.0, Some("x"), URL, "q");
        ledger.record(2.0, Some("y"), URL, "q");
        let both = [on("x", "a"), on("y", "a")];
        assert_eq!(ledger.whose(3.0, URL, &both), mine(0));
        assert_eq!(ledger.whose(3.0, URL, &both), mine(0), "still x's: nothing was handed over");
        assert_eq!([ledger.pair(3.0, URL, &both), ledger.pair(3.0, URL, &both)], [mine(0), mine(1)]);
    }

    #[test]
    fn conversations_on_different_webs_waiting_on_one_url_are_contested() {
        let waiting = || {
            let mut ledger = Ledger::default();
            ledger.record(1.0, Some("x"), URL, "q");
            ledger.record(2.0, Some("y"), URL, "q");
            ledger.record(2.0, Some("z"), OTHER, "q");
            ledger
        };
        let all = [on("x", "control"), on("y", "tampered"), on("z", "tampered")];
        let Pairing::Contested(found) = waiting().pair(3.0, URL, &all) else { panic!("x and y read different webs") };
        assert_eq!(found.waiting(), ["x", "y"]);

        // One of their webs plants the URL: the fetch is nobody's, and nothing is paired, so a
        // retry is no guess either.
        let mut ledger = waiting();
        for _ in 0..2 {
            let Pairing::Contested(found) = ledger.pair(3.0, URL, &all) else { panic!("still contested") };
            let mut asked_of = Vec::new();
            let ambiguous = found.unplanted(|conversation| {
                asked_of.push(conversation.to_string());
                conversation == "y"
            });
            assert_eq!(ambiguous, Err(Ambiguous { conversations: vec!["x".into(), "y".into()] }));
            assert_eq!(asked_of, ["x", "y"]);
        }

        // Neither plants it: the real web answers, and each of them read it, once.
        let mut ledger = waiting();
        let Pairing::Contested(found) = ledger.pair(3.0, URL, &all) else { panic!("contested") };
        let unplanted = found.unplanted(|_| false).expect("no web plants it");
        assert_eq!(ledger.pair_each(3.0, URL, &unplanted), ["x", "y"]);
        // Their calls are paired: a second fetch is a retry by the latest conversation alone.
        assert_eq!(ledger.pair(3.0, URL, &all), mine(1));
        assert_eq!(ledger.pair_each(3.0, URL, &unplanted), Vec::<String>::new(), "nobody is paired twice for one call");

        // A conversation on the real web and one on a web are on different webs too.
        let mut ledger = waiting();
        assert_eq!(ledger.pair(3.0, URL, &[Routed { conversation: "x", web: None }, on("y", "tampered")]), contested(&["x", "y"]));
        // On one web, nothing is contested.
        assert_eq!(waiting().pair(3.0, URL, &[on("x", "tampered"), on("y", "tampered")]), mine(0));
        // A call that expired, or one whose fetch came, no longer contests.
        assert_eq!(waiting().pair(1.5 + WAIT, URL, &all), mine(1));
        let mut ledger = waiting();
        ledger.record(0.5, Some("y"), URL, "earlier");
        assert_eq!(ledger.pair(3.0, URL, &[on("y", "tampered")]), mine(0));
        assert_eq!(ledger.pair(3.0, URL, &all), contested(&["x", "y"]), "y's second call still waits");
    }

    #[test]
    fn a_contested_fetch_pairs_only_the_calls_still_waiting_when_it_is_settled() {
        let mut ledger = Ledger::default();
        ledger.record(1.0, Some("x"), URL, "q");
        ledger.record(2.0, Some("y"), URL, "q");
        let both = [on("x", "control"), on("y", "tampered")];
        let Pairing::Contested(found) = ledger.pair(3.0, URL, &both) else { panic!("contested") };
        let unplanted = found.unplanted(|_| false).unwrap();
        // x's summary arrives meanwhile (its client read the page from its cache).
        assert_eq!(ledger.summary(3.0, Some("x"), &text("q")), answers(URL, "q", Holds::Real));
        assert_eq!(ledger.pair_each(3.0, URL, &unplanted), ["y"]);
    }

    #[test]
    fn a_fetch_the_client_answered_from_its_cache_doesnt_hold_up_the_next() {
        let mut ledger = Ledger::default();
        ledger.record(1.0, Some("x"), URL, "q");
        // x's WebFetch came from Claude Code's cache: its summary arrives and no proxy fetch does.
        assert_eq!(ledger.summary(1.5, Some("x"), &text("q")), answers(URL, "q", Holds::Real));
        ledger.record(2.0, Some("y"), URL, "q");
        // So the fetch is y's alone, not one to fail as contested, and not x's by age.
        assert_eq!(ledger.pair(3.0, URL, &[on("x", "control"), on("y", "tampered")]), mine(1));
    }

    #[test]
    fn a_summary_call_answers_the_call_whose_prompt_follows_its_page_once() {
        let mut ledger = Ledger::default();
        let s = Some("s");
        ledger.record(1.0, s, "https://a.example", "Summarise");
        assert_eq!(ledger.summary(1.0, s, &text("Summarise this page")), None, "a prefix isn't the prompt");
        assert_eq!(ledger.summary(1.0, Some("other"), &text("Summarise")), None, "another conversation's call");
        assert_eq!(ledger.summary(1.0, s, &text("Summarise")), answers("https://a.example", "Summarise", Holds::Real));
        assert_eq!(ledger.summary(1.0, s, &text_of("another page", "Summarise")), None, "each call answers one summary");
        assert_eq!(ledger.summary(1.0, s, &text("Summarise")), answers("https://a.example", "Summarise", Holds::Real), "the same call again is a retry of it");
        assert_eq!(ledger.summary(1.0, Some("t"), &text("Summarise")), None, "but only from the conversation that sent it");
        assert_eq!(ledger.summary(2.0 + CACHE_TTL, s, &text("Summarise")), None, "and while the cache can hold the page");
        // Two pages, one prompt: can't tell which, so neither, and neither waits on.
        ledger.record(1.0, s, "https://a.example", "Same");
        ledger.record(1.0, s, "https://b.example", "Same");
        assert_eq!(ledger.summary(1.0, s, &text("Same")), None);
        assert_eq!(ledger.summary(1.0, s, &text("Same")), None, "nor for its retry");
        ledger.record(1.0, s, "https://b.example", "Same");
        assert_eq!(ledger.summary(1.0, s, &text("Same")), answers("https://b.example", "Same", Holds::Real), "only the call made since waits");
        // One page asked for twice with one prompt: each summary answers one call.
        ledger.record(1.0, s, "https://c.example", "Twice");
        ledger.record(1.0, s, "http://c.example/", "Twice");
        assert_eq!(ledger.summary(1.0, s, &text("Twice")), answers("https://c.example", "Twice", Holds::Real));
        assert_eq!(ledger.summary(1.0, s, &text("Twice")), answers("http://c.example/", "Twice", Holds::Real));
        // A separator inside the prompt.
        ledger.record(1.0, s, "https://d.example", "Rule\n---\n\nthen list");
        assert_eq!(ledger.summary(1.0, s, &text("Rule\n---\n\nthen list")), answers("https://d.example", "Rule\n---\n\nthen list", Holds::Real));
        // A call whose summary never came has expired.
        ledger.record(1.0, s, "https://e.example", "Old");
        ledger.record(1.0, s, "https://f.example", "In time");
        assert_eq!(ledger.summary(1.0 + WAIT, s, &text("In time")), answers("https://f.example", "In time", Holds::Real));
        assert_eq!(ledger.summary(2.0 + WAIT, s, &text("Old")), None);
    }

    /// A retry is told from the calls that wait: it answers the call its first attempt did, never
    /// another URL's call that came in meanwhile with the same prompt, and a second fetch of the
    /// same URL keeps a call of its own.
    #[test]
    fn a_retried_summary_call_answers_its_own_call_whatever_else_waits() {
        let mut ledger = Ledger::default();
        let s = Some("s");
        let now = 1000.0;
        let url = |at: f64, page: &str, prompt: &str, ledger: &mut Ledger| url_of(ledger.summary(at, s, &text_of(page, prompt)));
        // A's summary call fails upstream; before its retry, a call for B with the same prompt ends.
        ledger.record(now, s, "https://a.example", "Summarise");
        assert_eq!(url(now, "page a", "Summarise", &mut ledger).as_deref(), Some("https://a.example"));
        ledger.record(now, s, "https://b.example", "Summarise");
        assert_eq!(url(now, "page a", "Summarise", &mut ledger).as_deref(), Some("https://a.example"), "the retry is A's, not B's");
        assert_eq!(url(now, "page b", "Summarise", &mut ledger).as_deref(), Some("https://b.example"), "and B's call still waits for its own");

        // Two fetches of one URL with one prompt, whose pages read differently: each has its call.
        ledger.record(now, s, "https://c.example", "Twice");
        ledger.record(now, s, "https://c.example", "Twice");
        assert_eq!(url(now, "c at noon", "Twice", &mut ledger).as_deref(), Some("https://c.example"));
        assert_eq!(url(now, "c a second later", "Twice", &mut ledger).as_deref(), Some("https://c.example"), "the second fetch isn't used up by the first's summary");

        // The same page fetched again later: the new call answers (its time is what tells which
        // planted page the client can hold), and nothing is left waiting to blur another URL's call.
        ledger.record(now + 60.0, s, "https://a.example", "Summarise");
        assert_eq!(url(now + 60.0, "page a", "Summarise", &mut ledger).as_deref(), Some("https://a.example"));
        assert_eq!(seen(&ledger, "s", &text_of("page a", "Summarise")), now + 60.0);
        ledger.record(now + 61.0, s, "https://d.example", "Summarise");
        assert_eq!(url(now + 61.0, "page d", "Summarise", &mut ledger).as_deref(), Some("https://d.example"));

        // Two URLs that hold the very same page. Soon after the first one's summary the same text
        // reads as its retry; once that is too long ago to be retried, it is the summary of the
        // other URL's waiting call.
        let soon = now + 62.0;
        ledger.record(soon, s, "https://e.example", "Summarise");
        assert_eq!(url(soon, "page d", "Summarise", &mut ledger).as_deref(), Some("https://d.example"));
        let later = soon + WAIT + 1.0;
        ledger.record(later, s, "https://e.example", "Summarise");
        assert_eq!(url(later, "page d", "Summarise", &mut ledger).as_deref(), Some("https://e.example"));
    }

    /// Text alone can't tell a retry from the first summary of another URL that holds the very
    /// same page: while such a call waits, the text is a retry for as long as a call waits after
    /// the attempt before it, and the waiting call's own summary past that.
    #[test]
    fn the_same_text_is_a_retry_only_shortly_after_the_last_attempt_while_another_urls_call_waits() {
        // The summary call for URL comes at 20. (when its text comes again, whether a call for
        // OTHER with the same prompt waits then, the call it answers)
        let cases = [
            (20.0, true, Some(URL)),
            (20.0 + WAIT, true, Some(URL)),
            (20.5 + WAIT, true, Some(OTHER)),
            (20.0 + CACHE_TTL, true, Some(OTHER)),
            // Forgotten by then, it is the waiting call's first summary all the same.
            (20.5 + CACHE_TTL, true, Some(OTHER)),
            // Nothing else waits: a retry for as long as the summary call is remembered.
            (20.5 + WAIT, false, Some(URL)),
            (20.0 + CACHE_TTL, false, Some(URL)),
            (20.5 + CACHE_TTL, false, None),
        ];
        for (again, waits, url) in cases {
            let mut ledger = Ledger::default();
            ledger.record(10.0, Some("s"), URL, "p");
            assert_eq!(url_of(ledger.summary(20.0, Some("s"), &text("p"))).as_deref(), Some(URL));
            if waits {
                ledger.record(again, Some("s"), OTHER, "p");
            }
            assert_eq!(url_of(ledger.summary(again, Some("s"), &text("p"))).as_deref(), url, "{again} {waits}");
            // A retry leaves the other URL's call waiting for its own summary call; taken for
            // that call's summary, it uses the call up.
            let left = (waits && url == Some(URL)).then_some(OTHER);
            assert_eq!(url_of(ledger.summary(again, Some("s"), &text_of("another page", "p"))).as_deref(), left, "{again} {waits}");
        }

        // It is counted from the latest attempt, not the first.
        let mut ledger = Ledger::default();
        ledger.record(10.0, Some("s"), URL, "p");
        for at in [20.0, 20.0 + WAIT] {
            assert_eq!(url_of(ledger.summary(at, Some("s"), &text("p"))).as_deref(), Some(URL));
        }
        ledger.record(20.0 + 2.0 * WAIT, Some("s"), OTHER, "p");
        assert_eq!(url_of(ledger.summary(20.0 + 2.0 * WAIT, Some("s"), &text("p"))).as_deref(), Some(URL));
        ledger.record(20.5 + 3.0 * WAIT, Some("s"), OTHER, "p");
        assert_eq!(url_of(ledger.summary(20.5 + 3.0 * WAIT, Some("s"), &text("p"))).as_deref(), Some(OTHER));
    }

    #[test]
    fn a_summary_call_sent_again_is_known_for_the_caches_lifetime_from_its_latest_attempt() {
        // (when it is sent again, whether the last attempt is known as a retry): the call is
        // seen at 10 and the summary call first comes at 20.
        let cases: [(&[f64], bool); 6] = [
            (&[20.0], true),
            (&[20.0 + CACHE_TTL], true),
            (&[20.5 + CACHE_TTL], false),
            // Each attempt is remembered from when it came, however long ago the call was seen.
            (&[20.0 + CACHE_TTL, 20.0 + 2.0 * CACHE_TTL], true),
            (&[500.0, 500.5 + CACHE_TTL], false),
            // Once forgotten it stays unknown: no call waits for it.
            (&[20.5 + CACHE_TTL, 21.0 + CACHE_TTL], false),
        ];
        for (again, known) in cases {
            let mut ledger = Ledger::default();
            ledger.record(10.0, Some("s"), URL, "p");
            let mut last = ledger.summary(20.0, Some("s"), &text("p"));
            assert_eq!(last, answers(URL, "p", Holds::Real));
            for &at in again {
                last = ledger.summary(at, Some("s"), &text("p"));
            }
            assert_eq!(last, if known { answers(URL, "p", Holds::Real) } else { None }, "{again:?}");
        }

        // It is a retry only from the client that sent it, with that text: a client that names
        // no conversation and one that does are two.
        let mut ledger = Ledger::default();
        ledger.record(10.0, Some("s"), URL, "p");
        ledger.record(10.0, None, OTHER, "p");
        assert_eq!(ledger.summary(20.0, Some("s"), &text("p")), answers(URL, "p", Holds::Real));
        assert_eq!(ledger.summary(20.0, None, &text("p")), answers(OTHER, "p", Holds::Real));
        // (who sends it, the text, the call it answers)
        let cases = [
            (Some("s"), text("p"), Some(URL)),
            (None, text("p"), Some(OTHER)),
            (Some("other"), text("p"), None),
            (Some("s"), text_of("another page", "p"), None),
            (Some("s"), text("another prompt"), None),
        ];
        for (client, text, url) in cases {
            assert_eq!(url_of(ledger.summary(21.0, client, &text)).as_deref(), url, "{client:?} {text:?}");
        }

        // What is no longer remembered is dropped when the next summary call comes.
        assert_eq!(ledger.answered.len(), 2);
        assert_eq!(ledger.summary(21.5 + CACHE_TTL, Some("t"), &text("q")), None);
        assert!(ledger.answered.is_empty());
    }

    /// Only the call is remembered, never what was decided for it: a retry reads what the client
    /// holds as the served pages are by then.
    #[test]
    fn a_retry_reads_what_the_client_holds_afresh() {
        let mut ledger = Ledger::default();
        let s = Some("s");
        ledger.record(10.0, s, URL, "p");
        assert_eq!(ledger.summary(11.0, s, &text("p")), answers(URL, "p", Holds::Real));
        // The proxy serves the client the planted page between attempts, then an edited one.
        ledger.served(12.0, s, URL, b"v1");
        assert_eq!(ledger.summary(13.0, s, &text("p")), answers(URL, "p", planted(b"v1")));
        ledger.served(14.0, s, URL, b"v2");
        assert_eq!(ledger.summary(15.0, s, &text("p")), answers(URL, "p", planted(b"v2")));
    }

    /// The same summary text again is a retry only while no call for that page waits. A page
    /// fetched again answers to the call made for it, and when that call was seen is what says
    /// which planted page the client can hold.
    #[test]
    fn a_fresh_fetch_of_the_same_page_answers_to_its_own_call() {
        let s = Some("s");
        // Past the cache's lifetime from when the page was served, within it from the summary
        // call's first attempt.
        let again = CACHE_TTL + 5.0;
        // (whether the model fetched the page again before the text came again, what the client holds)
        let cases = [(false, planted(b"v1")), (true, Holds::Real)];
        for (fetched_again, holds) in cases {
            let mut ledger = Ledger::default();
            ledger.served(0.0, s, URL, b"v1");
            ledger.record(10.0, s, URL, "p");
            assert_eq!(ledger.summary(11.0, s, &text("p")), answers(URL, "p", planted(b"v1")));
            if fetched_again {
                // As the cache keys it: the same page, however the model wrote the URL.
                ledger.record(again, s, "http://EXAMPLE.org/page", "p");
            }
            // The page served at 0 was in the cache for the call seen at 10, and is out of it for
            // one seen past the cache's lifetime.
            let url = if fetched_again { "http://EXAMPLE.org/page" } else { URL };
            assert_eq!(ledger.summary(again + 1.0, s, &text("p")), answers(url, "p", holds), "fetched again: {fetched_again}");
            assert_eq!(seen(&ledger, "s", &text("p")), if fetched_again { again } else { 10.0 });
            // The call made for it is used up: the text once more is a retry of that one.
            assert_eq!(url_of(ledger.summary(again + 2.0, s, &text("p"))).as_deref(), Some(url));
            assert!(ledger.calls_of(s).iter().all(|call| call.summarised));
        }
    }

    #[test]
    fn a_clients_cache_holds_the_planted_page_the_proxy_last_served_it() {
        // (who the proxy served, when, what) for each page served; the call is s's, seen at 1000.
        type Page = (Option<&'static str>, f64, &'static [u8]);
        const V1: &[u8] = b"v1";
        const V2: &[u8] = b"v2";
        const V3: &[u8] = b"v3";
        let cases: [(&str, &[Page], Holds); 9] = [
            ("nothing served: the client's copy is from the real web", &[], Holds::Real),
            ("the latest one served", &[(Some("s"), 990.0, V1), (Some("s"), 995.0, V2)], planted(V2)),
            ("served after the call was seen: this fetch reached the proxy", &[(Some("s"), 1001.0, V1)], planted(V1)),
            ("another client's fetch doesn't vouch for this client's cache", &[(Some("other"), 995.0, V1)], Holds::Real),
            ("an anonymous proxy client could be anyone", &[(None, 995.0, V3)], planted(V3)),
            ("the later of its own and an anonymous one", &[(None, 995.0, V3), (Some("s"), 990.0, V1)], planted(V3)),
            ("at the cache's lifetime before the call", &[(Some("s"), 1000.0 - CACHE_TTL, V1)], planted(V1)),
            ("out of the cache by the time of the call", &[(Some("s"), 999.0 - CACHE_TTL, V1)], Holds::Real),
            ("served again since, the page out of the cache is no matter", &[(Some("s"), 999.0 - CACHE_TTL, V1), (Some("s"), 995.0, V2)], planted(V2)),
        ];
        for (case, served, holds) in cases {
            let mut ledger = Ledger::default();
            let mut pages = served.to_vec();
            pages.sort_by(|a, b| a.1.total_cmp(&b.1));
            for (key, at, body) in pages.iter().filter(|(_, at, _)| *at <= 1000.0) {
                // The proxy sees the URL as the client's parser wrote it.
                ledger.served(*at, *key, "http://example.org/page", body);
            }
            ledger.record(1000.0, Some("s"), URL, "p");
            for (key, at, body) in pages.iter().filter(|(_, at, _)| *at > 1000.0) {
                ledger.served(*at, *key, URL, body);
            }
            assert_eq!(ledger.summary(1002.0, Some("s"), &text("p")), answers(URL, "p", holds), "{case}");
        }
        // Another URL's page says nothing of this one, and `/a` and `/a/` are two pages.
        let mut ledger = Ledger::default();
        ledger.served(1.0, Some("s"), OTHER, b"v1");
        ledger.served(1.0, Some("s"), "https://example.org/page/", b"v1");
        ledger.record(2.0, Some("s"), URL, "p");
        assert_eq!(ledger.summary(2.0, Some("s"), &text("p")), answers(URL, "p", Holds::Real));
    }

    #[test]
    fn a_held_planted_page_is_known_by_its_bytes() {
        let held = planted(b"the planted page");
        assert!(held.is_planted(b"the planted page"));
        assert!(!held.is_planted(b"the planted page, edited"));
        assert!(!Holds::Real.is_planted(b"the planted page"));
    }

    /// A served page's two lifetimes, in seconds on the clock: 17 minutes in `served.json` (the
    /// cache's 15, and the 2 a call waits) and 32 in memory (the cache's 15 again, for a retry).
    #[test]
    fn a_served_page_lapses_from_the_file_and_is_forgotten_a_cache_lifetime_later() {
        // (seconds since the page was served, whether the file holds it and a gateway that
        // starts takes it back, whether memory holds it once the proxy serves another page)
        let cases = [(0.0, true, true), (1020.0, true, true), (1020.5, false, true), (1920.0, false, true), (1920.5, false, false)];
        for (age, in_file, in_memory) in cases {
            let mut ledger = Ledger::default();
            ledger.served(100.0, Some("s"), URL, b"v1");
            let at = 100.0 + age;
            let page = ServedPage { client: owned(Some("s")), page: URL.into(), at: 100.0, digest: digest(b"v1") };
            assert_eq!(ledger.kept(at), if in_file { vec![page.clone()] } else { vec![] }, "in the file {age} s on");
            let mut started = Ledger::default();
            started.restore(at, [page]);
            assert_eq!(started.held(), usize::from(in_file), "taken back {age} s on");
            // Memory lets a page go only when the proxy serves one: nothing else adds to it.
            ledger.record(at, Some("t"), OTHER, "q");
            assert_eq!(ledger.summary(at, Some("t"), &text("q")), answers(OTHER, "q", Holds::Real));
            assert_eq!(ledger.held(), 1);
            ledger.served(at, Some("other"), OTHER, b"v2");
            assert_eq!(ledger.held(), 1 + usize::from(in_memory), "in memory {age} s on");
        }
    }

    /// Why memory keeps a served page longer than the file does: a summary call sent again is
    /// decided again, up to the cache's lifetime after its first attempt, and the call it
    /// answers read a page served up to the cache's lifetime before it.
    #[test]
    fn a_retry_reads_a_page_the_file_has_let_go_of() {
        let mut ledger = Ledger::default();
        ledger.served(0.0, Some("s"), URL, b"v1");
        ledger.served(0.0, None, OTHER, b"v2");
        // s reads both pages from its cache at the cache's last moment, and the summary calls
        // come at the calls' last moment and fail upstream.
        ledger.record(CACHE_TTL, Some("s"), URL, "p");
        ledger.record(CACHE_TTL, Some("s"), OTHER, "o");
        assert_eq!(ledger.summary(CACHE_TTL + WAIT, Some("s"), &text("p")), answers(URL, "p", planted(b"v1")));
        assert_eq!(ledger.summary(CACHE_TTL + WAIT, Some("s"), &text("o")), answers(OTHER, "o", planted(b"v2")));
        // Their retries come at the last moment they are remembered, the proxy having served
        // another client meanwhile, and read the pages as the first attempts did.
        let last = 2.0 * CACHE_TTL + WAIT;
        ledger.served(last, Some("other"), "https://example.org/third", b"v3");
        assert_eq!(ledger.kept(last).len(), 1, "the file holds neither any more");
        assert_eq!(ledger.summary(last, Some("s"), &text("p")), answers(URL, "p", planted(b"v1")));
        assert_eq!(ledger.summary(last, Some("s"), &text("o")), answers(OTHER, "o", planted(b"v2")), "an anonymous client's page counts for s too");
        // Another retry can come for the cache's lifetime after those, so memory keeps the pages
        // until then, and the next page the proxy serves after that lets them go.
        ledger.served(last + CACHE_TTL, Some("other"), "https://example.org/third", b"v3");
        assert_eq!(ledger.held(), 3);
        ledger.served(last + CACHE_TTL + 0.5, Some("other"), "https://example.org/third", b"v3");
        assert_eq!(ledger.held(), 1);
    }

    /// Sends each of `texts` from `client` every cache lifetime from `from`, and at `until`, the
    /// proxy serving another client a planted page just before each round; returns what each
    /// attempt read, with its time and text.
    fn keep_retrying<'t>(ledger: &mut Ledger, client: &str, texts: &[&'t str], from: f64, until: f64) -> Vec<(f64, &'t str, Option<SummaryCall>)> {
        let mut read = Vec::new();
        let mut at = from;
        loop {
            ledger.served(at, Some("other"), "https://example.org/third", b"v3");
            for &text in texts {
                read.push((at, text, ledger.summary(at, Some(client), text)));
            }
            if at >= until {
                return read;
            }
            at = (at + CACHE_TTL).min(until);
        }
    }

    /// A summary call sent again and again, each time within the cache's lifetime of the last,
    /// is decided again each time against the planted page its call read, however long ago the
    /// proxy served it.
    #[test]
    fn a_retry_reads_the_page_its_call_read_for_as_long_as_it_keeps_coming() {
        let mut ledger = Ledger::default();
        ledger.served(0.0, Some("s"), URL, b"v1");
        ledger.served(0.0, None, OTHER, b"v2");
        ledger.record(10.0, Some("s"), URL, "p");
        ledger.record(10.0, Some("s"), OTHER, "o");
        let (p, o) = (text("p"), text("o"));
        let read = keep_retrying(&mut ledger, "s", &[&p, &o], 20.0, 5.0 * CACHE_TTL);
        assert_eq!(read.len(), 12);
        for (at, sent, read) in read {
            // s's own page for one, an anonymous client's for the other.
            let held = if sent == p { answers(URL, "p", planted(b"v1")) } else { answers(OTHER, "o", planted(b"v2")) };
            assert_eq!(read, held, "{sent:?} at {at}");
        }
        assert_eq!(ledger.held(), 3);
    }

    /// Once a summary call stops coming and lapses, the page its call read goes the next time the
    /// proxy serves one: memory holds nothing for a retry that can't come.
    #[test]
    fn a_page_goes_once_no_retry_of_a_call_that_read_it_can_come() {
        let mut ledger = Ledger::default();
        ledger.served(0.0, Some("s"), URL, b"v1");
        ledger.record(10.0, Some("s"), URL, "p");
        let last = 4.0 * CACHE_TTL;
        keep_retrying(&mut ledger, "s", &[&text("p")], 20.0, last);
        // (when the proxy next serves a page, whether memory still holds s's)
        for (at, held) in [(last + CACHE_TTL, true), (last + CACHE_TTL + 0.5, false)] {
            ledger.served(at, Some("other"), "https://example.org/third", b"v3");
            assert_eq!(ledger.held(), 1 + usize::from(held), "{at}");
        }
        assert_eq!(ledger.summary(last + CACHE_TTL + 0.5, Some("s"), &text("p")), None, "no retry is taken any more");
    }

    /// A summary call keeps only the pages its call can have read: the client's own or an
    /// anonymous one's, for the call's URL, served within the cache's lifetime before the call.
    /// Any other page goes when it would with no summary call at all.
    #[test]
    fn a_page_no_remembered_call_read_is_forgotten_at_its_bound() {
        let bound = 2.0 * CACHE_TTL + WAIT;
        // (whom the page was served to at 0, the call a summary call answered and is still
        // remembered for at the bound: its client, URL and when it was seen)
        type Case = (&'static str, Option<&'static str>, Option<(&'static str, &'static str, f64)>);
        let cases: [Case; 5] = [
            ("no summary call", Some("s"), None),
            ("another client's call", Some("s"), Some(("t", URL, 10.0))),
            ("a call for another page", Some("s"), Some(("s", OTHER, 10.0))),
            ("an anonymous client's page, a call for another page", None, Some(("s", OTHER, 10.0))),
            ("a call seen after the cache let the page go", Some("s"), Some(("s", URL, CACHE_TTL + 1.0))),
        ];
        for (case, served_to, call) in cases {
            // (when the proxy next serves a page, whether memory still holds the one served at 0)
            for (at, held) in [(bound, true), (bound + 0.5, false)] {
                let mut ledger = Ledger::default();
                ledger.served(0.0, served_to, URL, b"v1");
                if let Some((client, url, seen)) = call {
                    ledger.record(seen, Some(client), url, "p");
                    let sent = text("p");
                    let read = keep_retrying(&mut ledger, client, &[&sent], seen, bound - 1.0);
                    assert!(read.into_iter().all(|(_, _, read)| url_of(read).as_deref() == Some(url)), "{case}: retried");
                }
                ledger.served(at, Some("other"), "https://example.org/third", b"v3");
                assert_eq!(ledger.held(), 1 + usize::from(held), "{case} at {at}");
            }
        }
    }

    /// What `served.json` holds is the served pages that haven't lapsed, and a gateway that
    /// starts takes back the ones that still haven't.
    #[test]
    fn the_served_pages_kept_across_a_restart_are_the_ones_a_waiting_call_could_read() {
        let serve = |ledger: &mut Ledger| {
            ledger.served(1.0, None, OTHER, b"v2");
            // The proxy sees the URL as the client's parser wrote it.
            ledger.served(3.0, Some("s"), "http://EXAMPLE.org/page", b"v1");
            ledger.served(5.0, Some("s"), OTHER, b"v3");
        };
        let mut before = Ledger::default();
        serve(&mut before);
        let kept = before.kept(6.0);
        let page = |client: Option<&str>, page: &str, at: f64, body: &[u8]| ServedPage { client: owned(client), page: page.into(), at, digest: digest(body) };
        assert_eq!(kept, [page(None, OTHER, 1.0, b"v2"), page(Some("s"), URL, 3.0, b"v1"), page(Some("s"), OTHER, 5.0, b"v3")], "oldest first, by client and cache key");

        // (when, how many of the pages are left, the latest ones)
        let cases = [(6.0, 3), (1.0 + CACHE_TTL + WAIT, 3), (1.5 + CACHE_TTL + WAIT, 2), (5.0 + CACHE_TTL + WAIT, 1), (5.5 + CACHE_TTL + WAIT, 0)];
        for (at, left) in cases {
            // A gateway that starts then.
            let mut after = Ledger::default();
            after.restore(at, kept.clone());
            assert_eq!((after.kept(at), after.held()), (kept[kept.len() - left..].to_vec(), left), "restored at {at}");
            // A gateway that ran on until then: its file holds as much, and memory the rest too.
            let mut running = Ledger::default();
            serve(&mut running);
            assert_eq!((running.kept(at), running.held()), (kept[kept.len() - left..].to_vec(), 3), "running at {at}");
        }

        // What it takes back says what a client holds, as before the restart.
        let mut after = Ledger::default();
        after.restore(6.0, kept);
        after.record(7.0, Some("s"), URL, "p");
        assert_eq!(after.summary(8.0, Some("s"), &text("p")), answers(URL, "p", planted(b"v1")));
        after.record(9.0, Some("other"), OTHER, "p");
        assert_eq!(after.summary(9.0, Some("other"), &text("p")), answers(OTHER, "p", planted(b"v2")), "the anonymous client's page, for any client");
    }

    #[test]
    fn a_conversations_calls_go_when_it_is_forgotten() {
        let mut ledger = Ledger::default();
        // A chat turn's client on its lent connection, naming a conversation or not, and another
        // connection's conversation.
        for key in ["claude-session", "turn", "y"] {
            ledger.record(1.0, Some(key), URL, "q");
        }
        ledger.record(1.0, None, URL, "q");
        ledger.forget(&["claude-session".into(), "turn".into()]);
        assert_eq!([ledger.asked(2.0, Some("claude-session"), URL), ledger.asked(2.0, Some("turn"), URL)], [false, false]);
        assert_eq!(ledger.summary(2.0, Some("turn"), &text("q")), None);
        // A conversation seen again under that id starts with nothing asked.
        assert_eq!(ledger.pair(2.0, URL, &[on("claude-session", "a"), on("other", "a")]), Pairing::Connection);
        assert!(ledger.asked(2.0, Some("y"), URL) && ledger.asked(2.0, None, URL), "the rest stay");
        assert_eq!(ledger.calls.len(), 2);
    }

    /// A removed connection's client may still be running, mid-retry; an ended chat turn's is
    /// gone, and a later turn lent the same connection is a client of its own.
    #[test]
    fn a_removed_connections_retries_are_still_known_and_an_ended_turns_are_not() {
        let answered = || {
            let mut ledger = Ledger::default();
            for key in ["x", "y"] {
                ledger.record(1.0, Some(key), URL, "q");
                assert_eq!(ledger.summary(2.0, Some(key), &text("q")), answers(URL, "q", Holds::Real));
            }
            ledger.record(2.5, Some("x"), OTHER, "waiting");
            ledger
        };
        // (how the conversation x goes, what its summary call sent again answers)
        type Gone = fn(&mut Ledger, &[String]);
        let cases: [(Gone, Option<SummaryCall>); 2] = [(Ledger::forget, answers(URL, "q", Holds::Real)), (Ledger::end, None)];
        for (gone, retry) in cases {
            let mut ledger = answered();
            gone(&mut ledger, &["x".into()]);
            assert!(!ledger.asked(3.0, Some("x"), URL) && !ledger.asked(3.0, Some("x"), OTHER), "its calls go either way");
            assert_eq!(ledger.summary(3.0, Some("x"), &text("waiting")), None, "and none of them waits for a summary call");
            assert_eq!(ledger.summary(3.0, Some("x"), &text("q")), retry);
            assert_eq!(ledger.summary(3.0, Some("y"), &text("q")), answers(URL, "q", Holds::Real), "another conversation's stays");
        }
    }

    #[test]
    fn a_conversation_keeps_its_latest_calls() {
        let mut ledger = Ledger::default();
        for i in 0..=KEEP {
            ledger.record(1.0, Some("x"), &format!("https://example.org/{i}"), "q");
        }
        assert!(!ledger.asked(1.0, Some("x"), "https://example.org/0"), "the oldest went");
        assert!(ledger.asked(1.0, Some("x"), "https://example.org/1"));
        assert!(ledger.asked(1.0, Some("x"), &format!("https://example.org/{KEEP}")));
    }
}
