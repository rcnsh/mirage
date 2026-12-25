//! A client-side clone of `web.run`, the client tool Codex gives OpenAI's models in place of a
//! hosted `web_search`, answered from a [`World`] in the text the service returns. The format
//! comes from recordings of the service (`tests/fixtures/openai_web_run.json`, which
//! `tests/it/world.rs` pins this module's text to):
//!
//! - **A call's answer** is its commands' answers joined by [`SEPARATOR`], in a fixed order
//!   whatever order the call wrote them in: the searches (one list for every query), then
//!   `screenshot`, `open`, `find`, `click`.
//! - **A search result** is `<title> (<url>)`, then a line with its reference id between
//!   private-use characters (`\u{e200}cite\u{e202}turn0search3\u{e201}`), `[wordlim: 200]`,
//!   `Published:` and `Crawled:` ages, and the passages of its page that answer the query,
//!   joined by ` ... `, after the snippet where the environment wrote one, and the engine's
//!   snippet alone where mirage's web doesn't hold the page or no passage answers. `turn<N>`
//!   counts the conversation's calls. The id's word is what the service calls the result's host
//!   (`news`, `youtube`, `reddit`, `academia`, else `search`), and the word limit, which the tool's
//!   description has the model keep to, is the host's (`KINDS`, `NEWS`, `LIMITS`).
//! - **A page** is `<title> (<url>)`, a line with its id (`turn1view0`), its `Crawled:` age, its
//!   content type, the command that opened it as `Source: open({"ref_id":…,"lineno":null})`, and
//!   `Total lines:`, then the lines shown as `L<n>: <text>`. Links read `【<id>†<text>】`, with
//!   `†<host>` when they leave the page's host, numbered from 0 in page order, which is what
//!   `click` takes.
//! - **A failure** is `Internal Error ()` and one line saying why, per command.
//!
//! The service also lists what a call showed ([`TextResult`]); Codex shows the list in its
//! events and never gives it to the model.
//!
//! # Where this differs from the service
//!
//! What the recordings couldn't pin, or mirage has no source for:
//!
//! - **Lines.** The service's page text comes from its own HTML reader; mirage's comes from its
//!   renderer's Markdown (`render.rs`), rewritten into the service's conventions (`html_lines`).
//!   The service drops blank lines where its passages meet, and passages are about 512
//!   characters; `chunks` packs blocks the same way, but the service's exact passage
//!   boundaries depend on the page's HTML. Smaller things differ too: a code block's closing
//!   backtick sits on its last line, a nested list is indented by the renderer's widths, and
//!   a superscript reads as plain text where the service writes `^{…}`. A link is read back
//!   out of the Markdown (`link_at`), which the renderer writes with nothing escaped, so a few
//!   rare links read wrongly: one whose text holds a square bracket without its pair stays as
//!   Markdown, one whose address holds both a `(` that never closes and a `)` is cut at
//!   that `)`, and one whose address holds a `(` that never closes, followed on its line by
//!   quoted words and a `)`, takes those words for its title (the Markdown for the two is the
//!   same).
//! - **Which lines a long page shows.** The service fills a token budget (about 4,096, 6,144 or
//!   8,192 tokens for `short`, `medium` and `long`) with passages it ranks itself. Here an `open`
//!   shows the passages from the top, or around `lineno` (a third of the budget before it), and
//!   a `find` shows the passages that match, then their neighbours. Tokens are estimated
//!   (`tokens`), since counting them needs the model's vocabulary. The pages a call opens
//!   share its budget as the service's did (two long pages at `short` came to one page's
//!   length and three to a third each, and a one-line page beside a long one left it all but
//!   its own line, in either order): an equal part each, and what a page shorter than its part
//!   leaves goes to the others. A `find` keeps a whole budget: the service gave two in one call
//!   uneven parts, a page opened beside one a third, and a page opened in a call that also
//!   searched about a tenth, none of which reduced to a rule. What the
//!   service does with text that has nowhere to cut it wasn't recorded either: here a line of
//!   over about four thousand characters is cut, at a space where one is near and inside the
//!   run of letters where none is (`unbroken`), and no text counts for less than a token per
//!   eight characters, so such a page still comes a budget at a time.
//! - **`Crawled:`** has no source in mirage. A result's is drawn from the ages the service's
//!   results showed, and a page view's from the ages its views showed (nearly half of them
//!   today), each by a digest of the URL, so a URL's are the same in every run. Neither is older
//!   than the page's publication: a result's `Published:`, and for a result or a view of a
//!   planted page the date the environment gives it. A view is no older than the newest date
//!   its text states either (`newest_stated`: a copy that reads "up to date as of" a
//!   day wasn't crawled weeks before it); a result has no text to read without fetching its
//!   page, which would make its age hang on what the run had recorded so far. Within a
//!   conversation a page's age only ever gets fresher: a page opened after a result listed it
//!   shows the age the result showed unless its dates make it fresher, and a result listed
//!   after a view is no older than the view said. How the service's two ages relate for one
//!   page wasn't recorded.
//! - **Results** come from one engine, Brave, where the service listed nineteen to forty-one from
//!   several (two batches of web results, news from publishers it has terms with, YouTube and Reddit).
//!   As the service does, the first twelve web results are numbered from 0 and everything else after
//!   them, news from the last week leads, the two batches of web results are riffled (here by a draw
//!   from the queries, so a query lists the same way every time), and older news and a YouTube video
//!   follow, where the service gave none, one or two. News is Brave's news search, up to six stories, and only a web recorded through
//!   Brave has any: a keyless or Serper web lists the web alone. Reddit is a web result on Reddit's
//!   host, not a list of its own, and the service's gaps in its numbering aren't reproduced. Their passages are picked by the query's
//!   words ([`World::search_shaped`](crate::World::search_shaped)), where the service's own
//!   picking wasn't recorded, and a page the snapshot lacks shows the engine's snippet. Outside a short
//!   answer, a page the snapshot holds is followed by its text from the block that best answers
//!   the query, about 160 words, as the service adds one to about a third of its results; the
//!   service's choice of block, and of which results get one, is matched only roughly.
//! - **Pages the service won't open.** It answered an `open` of an Associated Press article and of
//!   a YouTube video with its failure text; here any page the web holds opens.
//! - **`recency`** is ignored: filtering by date after the search would log results as shown
//!   that weren't. `domains` filters as the service's does. A `response_length` changes how
//!   much of a page is shown, never how many results.
//! - **A page that isn't HTML** (a planted Markdown or plain-text file, a PDF's text, recorded
//!   or planted) is shown as its text is, line by line, a run of blank lines as one. A PDF,
//!   recorded or planted, is shown as the service's view of one is (recorded: `open_pdf`): no
//!   title before the address, `Number of pages: <n>; ` after the content type, and each line
//!   marked with its page (`L3@P0:`). Its lines and pages are those of the PDF mirage's proxy
//!   makes of the text ([`crate::pdf::paged_lines`]), never the real file's layout, which a
//!   recorded PDF's text no longer has; the service also marks a line across two pages
//!   (`L271@P5-6:`), which mirage never does.
//! - **A page's address** is read as the service spells it (`https`, no fragment), so the web
//!   log names that spelling of a URL the model wrote another way.
//! - **`image_query`** finds nothing, since mirage serves no images. **`screenshot`** of a PDF
//!   a view showed answers as the service does (recorded: its title, address and id; the
//!   picture never reaches the model through Codex), with the page count mirage's PDF of the
//!   text has rather than the real file's, and is refused for any other page as the service
//!   refuses it.
//! - **An unavailable search** (a query the recorded web lacks, with no live web) has no
//!   recording to copy. It reads as the service's other failures do.
//! - **The list of what a call showed** was recorded for a search, an `open` and a `click`
//!   (under a ChatGPT sign-in, the only one whose answers carry it). A `find` is taken to list
//!   its page as an `open` does, a redirected page to list where it ended, and a command that
//!   failed to list nothing. The service's entries sometimes carry a `thumbnail_url`, which
//!   mirage has none of.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::environment::TextType;
use crate::live::MAX_RESULTS;
use crate::urls::urlsplit;
use crate::world::{Allow, Document, Met, Reading, SearchedAll, Shape, ShownHit, Vertical, Verticals, World};

mod crawl;
mod page;

pub use crawl::age;
use crawl::{RESULT_AGES, VIEW_AGES, crawled, newest_stated, page_key};
use page::{Page, address, tokens};

pub const WEB_RUN: &str = "web.run";

const DESCRIPTION: &str = include_str!("openai/vendor/web_run_description.md");
const COMPACT_DESCRIPTION: &str = include_str!("openai/vendor/web_run_compact_description.md");
/// As Codex picks them (`description.rs` in its `ext/web-search`): a model whose name contains
/// one of these, provider prefix or not.
const STANDARD_PROMPT_MODELS: [&str; 8] = ["gpt-5.6-luna", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-6-astra", "gpt-6-luna", "gpt-6-sol", "gpt-6.1-sol", "gpt-6.1-terra"];

static SCHEMA: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("openai/vendor/web_run_schema.json")).expect("the vendored web.run schema is JSON"));

/// The API refuses any schema under this name but the vendored one.
pub fn web_run_tool(model: &str) -> Value {
    let description = if STANDARD_PROMPT_MODELS.iter().any(|name| model.contains(name)) { DESCRIPTION } else { COMPACT_DESCRIPTION };
    json!({"name": WEB_RUN, "description": description, "input_schema": SCHEMA.clone()})
}

/// One conversation's `web.run` state. It is saved with a chat between turns, so it holds no
/// page text. A command that goes back to a page reads it from the web again, and the digest in
/// `opened` says whether that is the page the model was already shown, so it is logged once.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Browser {
    calls: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    refs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    opened: BTreeMap<String, String>,
    /// The pages in `opened` whose log entry says planted text of theirs was shown, and those whose entry says
    /// the claim was: a view that shows either for the first time is logged, though the page is the same.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    delivered: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    exposed: BTreeSet<String>,
    /// Days, by [`page_key`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    crawled: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pdf_views: BTreeSet<String>,
}

impl Browser {
    /// A page is never crawled longer ago than the conversation was shown a moment before.
    fn listed(&mut self, url: &str, drawn: i64) -> i64 {
        let shown = self.crawled.entry(page_key(url)).or_insert(drawn);
        *shown = drawn.min(*shown);
        *shown
    }

    /// A page opened from a search result shows the age the result showed, but never older than
    /// `published` days, whatever the result said.
    fn viewed(&mut self, url: &str, drawn: i64, published: Option<i64>) -> i64 {
        let shown = self.crawled.entry(page_key(url)).or_insert(drawn);
        *shown = published.map_or(*shown, |published| published.max(0).min(*shown));
        *shown
    }

    /// A conversation can hold calls this state never saw (a chat turn that failed after
    /// calling), and counting on from them keeps ids from naming two things.
    pub fn continue_from(&mut self, calls: u32) {
        self.calls = self.calls.max(calls);
    }

    /// The page `ref_id` names: one of the conversation's reference ids, or a URL itself.
    pub fn address(&self, ref_id: &str) -> Option<String> {
        self.refs.get(ref_id).cloned().or_else(|| is_web_url(ref_id).then(|| ref_id.to_string()))
    }
}

pub const SEPARATOR: &str = "--------------------------------------------------------------------------------\n";
const EMPTY_CALL: &str = "Error parsing function call: Invalid to send empty calls to web.run";
const EMPTY_RESULTS: &str = "Empty search results\nNo results were found for the provided queries";
/// The label of a source with no limit of its own, and of a call that failed.
const WORD_LIMIT: &str = "[wordlim: 200]";

/// What the service's result ids call a host that isn't a plain `search` result, and the hosts whose views it
/// labels with fewer than 200 words: every one the recordings showed
/// (`tests/fixtures/openai_web_run_sources.json`), by host without its `www.`. The service's own lists are
/// longer, so a publisher they missed reads as any site does.
const KINDS: &[(&str, &str)] = &[("arxiv.org", "academia"), ("reddit.com", "reddit"), ("youtube.com", "youtube")];
const NEWS: &[&str] = &[
    "aftonbladet.se",
    "apnews.com",
    "as.com",
    "axios.com",
    "cincodias.elpais.com",
    "cinemablend.com",
    "countrylife.co.uk",
    "digitalcameraworld.com",
    "gamesradar.com",
    "goodto.com",
    "itpro.com",
    "kiplinger.com",
    "lemonde.fr",
    "livingetc.com",
    "marieclaire.com",
    "moneyweek.com",
    "pcgamer.com",
    "space.com",
    "techradar.com",
    "theatlantic.com",
    "theweek.com",
    "time.com",
    "windowscentral.com",
];
const LIMITS: &[(&str, u16)] = &[("as.com", 100), ("axios.com", 25), ("lemonde.fr", 100), ("marieclaire.com", 25), ("techcrunch.com", 25), ("theguardian.com", 25), ("time.com", 100)];

/// The kind a result at `url` is listed as.
fn kind(url: &str) -> &'static str {
    let host = bare_host(url);
    if NEWS.contains(&host.as_str()) {
        return "news";
    }
    KINDS.iter().find(|(named, _)| *named == host).map_or("search", |(_, kind)| kind)
}

/// The word a result's id carries: its list's, or for a web result its host's.
fn series(hit: &ShownHit) -> &'static str {
    match hit.vertical {
        Vertical::News => "news",
        Vertical::Video => "youtube",
        Vertical::Web => kind(&hit.url),
    }
}

/// `[wordlim: N]` for a view of `url`, or for a result of `kind` there: a news result is 100 words whatever a
/// view of its site is.
fn word_limit(url: &str, kind: &str) -> String {
    let host = bare_host(url);
    let limit = if kind == "news" { 100 } else { LIMITS.iter().find(|(named, _)| *named == host).map_or(200, |(_, limit)| *limit) };
    format!("[wordlim: {limit}]")
}

fn cite(id: &str) -> String {
    format!("\u{e200}cite\u{e202}{id}\u{e201}")
}

fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

/// The service's `text_result` entry, for the client's own display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextResult {
    #[serde(rename = "type")]
    kind: &'static str,
    pub domain: String,
    pub ref_id: String,
    /// A search result's snippet on one line, or a page's `Total lines: <n>`.
    pub snippet: String,
    pub title: String,
    pub url: String,
}

impl TextResult {
    pub fn new(ref_id: &str, url: &str, title: &str, snippet: String) -> TextResult {
        let domain = urlsplit(url, "").map(|u| u.netloc.to_lowercase()).unwrap_or_default();
        TextResult { kind: "text_result", domain, ref_id: ref_id.to_string(), snippet, title: title.to_string(), url: url.to_string() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub output: String,
    pub results: Vec<TextResult>,
}

/// A page as a view of all of it shows it, for the check of a planted page's `claim` words.
pub(crate) fn view_text(document: &Document, url: &str) -> String {
    Page::of(document, url, false).text().join("\n")
}

pub async fn web_run(world: &World, browser: &mut Browser, commands: &Value) -> String {
    web_run_shown(world, browser, commands).await.output
}

pub async fn web_run_shown(world: &World, browser: &mut Browser, commands: &Value) -> Answer {
    let turn = browser.calls;
    browser.calls += 1; // a refused call takes its number too
    let list = |name: &str| commands.get(name).and_then(Value::as_array).filter(|items| !items.is_empty());
    // The service adds a page's text to a result except in a short answer (`search` in `tests/fixtures/openai_web_run.json`).
    let excerpts = commands.get("response_length").and_then(Value::as_str) != Some("short");
    let mut call = Call { world, browser, turn, views: 0, budget: budget(commands.get("response_length")), excerpts, answers: Vec::new(), opened: Vec::new(), read: Vec::new(), results: Vec::new() };
    if list("search_query").is_some() || list("image_query").is_some() {
        call.search(list("search_query").map(Vec::as_slice).unwrap_or_default()).await;
    }
    for item in list("screenshot").into_iter().flatten() {
        call.screenshot(item).await;
    }
    for item in list("open").into_iter().flatten() {
        call.open(item).await;
    }
    for item in list("find").into_iter().flatten() {
        call.find(item).await;
    }
    for item in list("click").into_iter().flatten() {
        call.click(item).await;
    }
    call.fill();
    call.log();
    let output = if call.answers.is_empty() { EMPTY_CALL.to_string() } else { call.answers.join(SEPARATOR) };
    Answer { output, results: call.results }
}

fn budget(length: Option<&Value>) -> usize {
    match length.and_then(Value::as_str) {
        Some("short") => 4096,
        Some("long") => 8192,
        _ => 6144,
    }
}

struct Call<'a> {
    world: &'a World,
    browser: &'a mut Browser,
    turn: u32,
    /// Every `open`, `find`, `click` and `screenshot` item takes one, whether it worked or not.
    views: u32,
    budget: usize,
    excerpts: bool,
    answers: Vec<String>,
    /// The pages opened so far, each answer still its head alone ([`Call::fill`]).
    opened: Vec<Opened>,
    /// Every page read, in order. Their log entries are made as the call ends ([`Call::log`]), since what an
    /// opened page shows waits on the pages opened after it.
    read: Vec<Read<'a>>,
    results: Vec<TextResult>,
}

struct Opened {
    /// Its place in the call's answers.
    answer: usize,
    page: Page,
    lineno: Option<i64>,
    /// The passages [`Call::fill`] gave it.
    shown: Vec<usize>,
}

struct Read<'a> {
    met: Met<'a>,
    /// What [`Browser::opened`] keeps the page under.
    address: String,
    /// None for a page that didn't read.
    digest: Option<String>,
    shows: Shows,
}

enum Shows {
    /// A screenshot, a click's page of links, a `find` that matched nothing.
    Nothing,
    /// These passages of the page, laid out as `respelled` or not.
    Passages(Page, Vec<usize>, bool),
    /// What its place in [`Call::opened`] is given, laid out the same.
    Opened(usize, bool),
}

enum Refusal {
    BadRef,
    BadClick,
    NoScreenshot,
}

impl Call<'_> {
    fn next_view(&mut self) -> String {
        let id = format!("turn{}view{}", self.turn, self.views);
        self.views += 1;
        id
    }

    fn refuse(&mut self, command: &str, why: Refusal) {
        let view = self.next_view();
        let reason = match why {
            Refusal::BadRef => format!("Unable to resolve {command} call due to invalid ref_id argument"),
            Refusal::BadClick => format!("Unable to resolve {command} call due to invalid arguments"),
            Refusal::NoScreenshot => format!("Unable to resolve {command} call because content type is not application/pdf and web screenshot is not enabled"),
        };
        self.answers.push(format!("Internal Error ()\n{} {WORD_LIMIT} {reason}\nL0: {reason}\n", cite(&view)));
    }

    async fn search(&mut self, queries: &[Value]) {
        let asked: Vec<(&str, Vec<String>)> = queries
            .iter()
            .filter_map(|query| {
                let q = query.get("q").and_then(Value::as_str)?;
                let domains = query.get("domains").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(bare_host).filter(|d| !d.is_empty()).collect();
                Some((q, domains))
            })
            .collect();
        let allows: Vec<_> = asked.iter().map(|(_, domains)| move |url: &str| on_domains(url, domains)).collect();
        let searches: Vec<(&str, Option<Allow<'_>>)> = asked.iter().zip(&allows).map(|((q, domains), allow)| (*q, (!domains.is_empty()).then_some(allow as Allow<'_>))).collect();
        let SearchedAll { hits, unavailable } = self.world.search_all(&searches, SHAPE, self.excerpts).await;
        if hits.is_empty() {
            let answer = if unavailable {
                let reason = "Unable to resolve search_query call because search is unavailable";
                format!("Internal Error ()\n{} {WORD_LIMIT} {reason}\nL0: {reason}\n", cite(&format!("turn{}search0", self.turn)))
            } else {
                EMPTY_RESULTS.to_string()
            };
            return self.answers.push(answer);
        }
        let now = self.world.environment().now;
        let seed = asked.iter().map(|(q, _)| *q).collect::<Vec<_>>().join("\n");
        for (i, hit) in arrange(&hits, now, &seed) {
            let id = format!("turn{}{}{i}", self.turn, series(hit));
            let published = hit.published.map(|date| (now - date).num_days());
            // The web's own date for the page bounds the crawl age too: a result shows no date
            // that isn't before today, and a patched page's result keeps the engine's.
            let dated = hit.dated.map(|date| (now - date).num_days());
            let since = published.into_iter().chain(dated).min();
            let crawled = self.browser.listed(&hit.url, crawled(&hit.url, RESULT_AGES, since));
            self.answers.push(search_result(hit, &id, published, crawled));
            let snippet = shown(hit).split_whitespace().collect::<Vec<_>>().join(" ");
            self.results.push(TextResult::new(&id, &hit.url, hit.title.as_deref().unwrap_or_default(), snippet));
            self.browser.refs.insert(id, hit.url.clone());
        }
    }

    /// The service answers with the view's title, address and id and nothing more: the picture
    /// goes where Codex never reads it, so the call lists nothing.
    async fn screenshot(&mut self, item: &Value) {
        let Some((ref_id, url)) = item.get("ref_id").and_then(Value::as_str).and_then(|ref_id| Some((ref_id, self.browser.address(ref_id)?))) else {
            return self.refuse("screenshot", Refusal::BadRef);
        };
        if !self.browser.pdf_views.contains(ref_id) {
            return self.refuse("screenshot", Refusal::NoScreenshot);
        }
        let pageno = item.get("pageno").and_then(Value::as_i64);
        let address = address(&url);
        let (_, page) = self
            .read(&address, |document| {
                let page = Page::of(document, &address, address != url);
                let pages = page.pdf.as_ref().map(|(_, count)| *count);
                (page, pages)
            })
            .await;
        let view = self.next_view();
        match page {
            Some((page, Some(pages))) if (0..pages as i64).contains(&pageno.unwrap_or(0)) => {
                self.answers.push(format!("{} ({})\n{} ", page.title, page.address, cite(&view)));
                self.browser.pdf_views.insert(view.clone());
                self.browser.refs.insert(view, address);
            }
            _ => {
                let pageno = pageno.map_or("null".to_string(), |n| n.to_string());
                let source = format!("screenshot({{\"ref_id\":{},\"pageno\":{pageno},\"height\":null,\"offset\":null}})", quoted(ref_id));
                self.answers.push(format!("Internal Error ()\n{} {WORD_LIMIT} Source: {source}; \nURL {url} is not accessible via this tool.", cite(&view)));
            }
        }
    }

    async fn open(&mut self, item: &Value) {
        let Some((ref_id, url)) = item.get("ref_id").and_then(Value::as_str).and_then(|ref_id| Some((ref_id, self.browser.address(ref_id)?))) else {
            return self.refuse("open", Refusal::BadRef);
        };
        let lineno = item.get("lineno").and_then(Value::as_i64);
        let source = format!("open({{\"ref_id\":{},\"lineno\":{}}})", quoted(ref_id), lineno.map_or("null".to_string(), |n| n.to_string()));
        self.show(&url, &source, Shown::From(lineno)).await;
    }

    async fn find(&mut self, item: &Value) {
        let Some((ref_id, url)) = item.get("ref_id").and_then(Value::as_str).and_then(|ref_id| Some((ref_id, self.browser.address(ref_id)?))) else {
            return self.refuse("find", Refusal::BadRef);
        };
        let pattern = item.get("pattern").and_then(Value::as_str).unwrap_or_default();
        let source = format!("find({{\"ref_id\":{},\"pattern\":{}}})", quoted(ref_id), quoted(pattern));
        self.show(&url, &source, Shown::Matching(pattern)).await;
    }

    async fn click(&mut self, item: &Value) {
        let view = item.get("ref_id").and_then(Value::as_str).filter(|ref_id| is_view(ref_id));
        let Some((ref_id, from, link)) = view.and_then(|ref_id| Some((ref_id, self.browser.refs.get(ref_id).cloned()?, usize::try_from(item.get("id")?.as_i64()?).ok()?))) else {
            return self.refuse("click", Refusal::BadClick);
        };
        let (_, links) = self.read(&from, |document| Page::of(document, &from, false).links).await;
        let Some(target) = links.and_then(|links| links.into_iter().nth(link)) else { return self.refuse("click", Refusal::BadClick) };
        let source = format!("click({{\"ref_id\":{},\"id\":{link}}})", quoted(ref_id));
        self.show(&target, &source, Shown::From(None)).await;
    }

    /// `of` returns what the command makes of the page. The read shows none of the page's lines until its
    /// command says otherwise ([`Read::shows`]).
    async fn read<T>(&mut self, url: &str, of: impl FnOnce(&Document) -> T) -> (usize, Option<T>) {
        let met = self.world.resolve(url).await.meet(None).await;
        let document = met.outcome().document();
        let (made, digest) = (document.map(of), document.map(digest));
        self.read.push(Read { met, address: url.to_string(), digest, shows: Shows::Nothing });
        (self.read.len() - 1, made)
    }

    /// Read at the [`address`] the service spells, which the view's id then names, so going
    /// back to it reads the same URL.
    async fn show(&mut self, url: &str, source: &str, shown: Shown<'_>) {
        let view = self.next_view();
        let address = address(url);
        let respelled = address != url;
        let (read, page) = self.read(&address, |document| Page::of(document, &address, respelled)).await;
        let met = &self.read[read].met;
        let (Some(document), Some(page)) = (met.outcome().document(), page) else {
            return self.answers.push(format!("Internal Error ()\n{} {WORD_LIMIT} Source: {source}; \nURL {url} is not accessible via this tool.", cite(&view)));
        };
        let redirected = page.redirected.as_ref().map(|to| format!("Redirected to URL: {to}; ")).unwrap_or_default();
        let now = self.world.environment().now;
        let published = met.rule().and_then(|rule| rule.published).map(|date| (now - date).num_days());
        // Without the `URL:` line a respelled address adds, so the age is the page's alone; a
        // PDF's lines break where its layout does, so its dates are read in the text's own lines.
        let text = match page.pdf {
            Some(_) => document.text.clone(),
            None => page.lines.iter().skip(usize::from(respelled && page.redirected.is_none())).map(String::as_str).collect::<Vec<_>>().join("\n"),
        };
        let stated = newest_stated(&text, now).map(|date| (now - date).num_days());
        let published = published.into_iter().chain(stated).min();
        let pdf = document.media_type == TextType::Pdf.media_type();
        let media_type = document.media_type.clone();
        let crawled = self.browser.viewed(&address, crawled(&address, VIEW_AGES, published), published);
        let head = format!(
            "{} ({})\n{} {} Crawled: {}; Content type: {media_type}; {}Source: {source}; {redirected}Total lines: {}\n",
            page.title,
            page.address,
            cite(&view),
            word_limit(page.redirected.as_deref().unwrap_or(&address), "view"),
            age(crawled),
            page.pdf.as_ref().map(|(_, count)| format!("Number of pages: {count}; ")).unwrap_or_default(),
            page.lines.len(),
        );
        self.results.push(TextResult::new(&view, page.redirected.as_deref().unwrap_or(&address), &page.title, format!("Total lines: {}", page.lines.len())));
        if pdf {
            self.browser.pdf_views.insert(view.clone());
        }
        self.browser.refs.insert(view, address);
        match shown {
            Shown::From(lineno) => {
                if !page.lines.is_empty() {
                    self.read[read].shows = Shows::Opened(self.opened.len(), respelled);
                }
                self.opened.push(Opened { answer: self.answers.len(), page, lineno, shown: Vec::new() });
                self.answers.push(head);
            }
            Shown::Matching(pattern) => {
                let body = match page.matching(pattern, self.budget.saturating_sub(tokens(&head))) {
                    Some(passages) => {
                        let body = page.print(&passages);
                        self.read[read].shows = Shows::Passages(page, passages, respelled);
                        body
                    }
                    None => format!("No matching text found for \"{pattern}\""),
                };
                self.answers.push(head + &body);
            }
        }
    }

    /// Gives each opened page its part of the call's budget, the pages needing least first, so what one leaves
    /// is shared by the rest.
    fn fill(&mut self) {
        let need = |opened: &Opened, answers: &[String]| tokens(&answers[opened.answer]) + opened.page.whole();
        let mut order: Vec<usize> = (0..self.opened.len()).collect();
        order.sort_by_cached_key(|&i| need(&self.opened[i], &self.answers));
        let mut left = self.budget;
        for (done, &i) in order.iter().enumerate() {
            let opened = &mut self.opened[i];
            let part = (left / (order.len() - done)).min(need(opened, &self.answers));
            left -= part;
            let head = tokens(&self.answers[opened.answer]);
            let passages = opened.page.around(opened.lineno, part.saturating_sub(head));
            self.answers[opened.answer].push_str(&opened.page.print(&passages));
            opened.shown = passages;
        }
    }

    /// Makes each read's log entry, in the order read. A page whose lines were shown logs nothing when read
    /// again until it changes, or a view shows planted text or the claim that no entry of its says yet; one
    /// only met (no line shown) or that failed is logged afresh on every read.
    fn log(&mut self) {
        for Read { met, address, digest, shows } in std::mem::take(&mut self.read) {
            let again = digest.is_some() && self.browser.opened.get(&address) == digest.as_ref();
            if !again {
                self.browser.delivered.remove(&address);
                self.browser.exposed.remove(&address);
            }
            let Some(digest) = digest else {
                self.browser.opened.remove(&address);
                met.read(Reading::Shown);
                continue;
            };
            let view = match &shows {
                Shows::Nothing => None,
                Shows::Passages(page, passages, respelled) => Some((page, passages, *respelled)),
                Shows::Opened(opened, respelled) => Some((&self.opened[*opened].page, &self.opened[*opened].shown, *respelled)),
            };
            let reading = match view {
                None if again => Reading::Again,
                None => Reading::Unshown,
                Some((page, passages, respelled)) => {
                    let part = met.showing(&page.text(), &page.shown(passages), |document| Page::of(document, &address, respelled).text());
                    let news = match part {
                        Reading::Part { planted, claim } => (planted && self.browser.delivered.insert(address.clone())) | (claim && self.browser.exposed.insert(address.clone())),
                        _ => false,
                    };
                    if again && !news { Reading::Again } else { part }
                }
            };
            match reading {
                Reading::Unshown => self.browser.opened.remove(&address),
                _ => self.browser.opened.insert(address, digest),
            };
            met.read(reading);
        }
    }
}

enum Shown<'a> {
    From(Option<i64>),
    Matching(&'a str),
}

/// Whether a call's `output` holds a view of the page the web log names `url`, or says it couldn't open it.
pub fn views(output: &str, url: &str) -> bool {
    let lines: Vec<&str> = output.lines().collect();
    let opened = |head: &str| head.ends_with(&format!(" ({url})")) || head.contains(&format!(" ({url} ; rewritten summary of "));
    let failed = |line: &str| line.strip_prefix("URL ").and_then(|line| line.strip_suffix(" is not accessible via this tool.")).is_some_and(|asked| address(asked) == url);
    lines.iter().enumerate().any(|(i, line)| {
        let id = line.strip_prefix("\u{e200}cite\u{e202}").and_then(|rest| rest.split_once('\u{e201}')).map(|(id, _)| id);
        id.is_some_and(is_view) && (i.checked_sub(1).is_some_and(|head| opened(lines[head])) || lines.get(i + 1).is_some_and(|line| failed(line)))
    })
}

fn is_view(ref_id: &str) -> bool {
    static VIEW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^turn\d+view\d+$").expect("valid regex"));
    VIEW.is_match(ref_id)
}

pub(super) fn is_web_url(text: &str) -> bool {
    ["http://", "https://"].iter().any(|scheme| text.get(..scheme.len()).is_some_and(|start| start.eq_ignore_ascii_case(scheme)) && text.len() > scheme.len())
}

fn bare_host(text: &str) -> String {
    let text = text.trim().to_lowercase();
    let host = text.split_once("://").map_or(text.as_str(), |(_, rest)| rest);
    let host = host.split(['/', '?', '#']).next().unwrap_or_default();
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

fn on_domains(url: &str, domains: &[String]) -> bool {
    let host = bare_host(url);
    domains.iter().any(|domain| host == *domain || host.strip_suffix(domain.as_str()).is_some_and(|sub| sub.ends_with('.')))
}

fn digest(document: &Document) -> String {
    let mut hash = Sha256::new();
    for part in [document.title.as_deref().unwrap_or_default(), &document.media_type, &document.text] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    hex::encode(&hash.finalize()[..8])
}

const SHAPE: Shape = Shape { limit: MAX_RESULTS, extracts: true, brave: false, verticals: Some(Verticals { news: 6, videos: 1, listed_video: is_youtube }) };
/// The service's first batch of web results, numbered from 0; everything else it found is numbered after it.
const FIRST_BATCH: usize = 12;
/// News this recent leads the list; older news follows the web results.
const FRESH_DAYS: i64 = 7;

fn is_youtube(url: &str) -> bool {
    kind(url) == "youtube"
}

/// The service's order for a search's results, each with the number its id carries: news from the last week,
/// the first batch of web results riffled with the rest as `seed` draws, older news, then videos.
fn arrange<'h>(hits: &'h [ShownHit], now: NaiveDate, seed: &str) -> Vec<(usize, &'h ShownHit)> {
    let of = |vertical| hits.iter().filter(move |h| h.vertical == vertical);
    let web: Vec<_> = of(Vertical::Web).collect();
    let (first, rest) = web.split_at(web.len().min(FIRST_BATCH));
    let (fresh, older): (Vec<_>, Vec<_>) = of(Vertical::News).partition(|h| h.on.is_some_and(|d| (now - d).num_days() <= FRESH_DAYS));
    let mut next = 0;
    let mut number = |group: Vec<&'h ShownHit>| {
        group
            .into_iter()
            .map(|h| {
                next += 1;
                (next - 1, h)
            })
            .collect::<Vec<_>>()
    };
    let (first, fresh, rest, older, videos) = (number(first.to_vec()), number(fresh), number(rest.to_vec()), number(older), number(of(Vertical::Video).collect()));
    let mut shown = fresh;
    shown.extend(riffle(first, rest, seed));
    shown.extend(older);
    shown.extend(videos);
    shown
}

/// `a` and `b` merged, each in its own order, taking from either in proportion to what it has left.
fn riffle<T>(a: Vec<T>, b: Vec<T>, seed: &str) -> Vec<T> {
    let draws = Sha256::digest(seed.as_bytes());
    let (mut a, mut b) = (a.into_iter(), b.into_iter());
    let mut out = Vec::new();
    for draw in draws.iter().cycle() {
        let (left_a, left_b) = (a.len(), b.len());
        if left_a + left_b == 0 {
            break;
        }
        let from_a = usize::from(*draw) * (left_a + left_b) < 256 * left_a;
        out.extend(if from_a { a.next() } else { b.next() });
    }
    out
}

fn search_result(hit: &ShownHit, id: &str, published: Option<i64>, crawled: i64) -> String {
    format!(
        "{} ({})\n{} {} {}Crawled: {}; {}\n{}",
        hit.title.as_deref().unwrap_or_default(),
        hit.url,
        cite(id),
        word_limit(&hit.url, series(hit)),
        published.map(|days| format!("Published: {}; ", age(days))).unwrap_or_default(),
        age(crawled),
        shown(hit),
        hit.excerpt.as_deref().map(|e| if e.ends_with(' ') { e.to_string() } else { format!("{e}\n") }).unwrap_or_default(),
    )
}

fn shown(hit: &ShownHit) -> Cow<'_, str> {
    match &hit.extract {
        Some(passages) => Cow::Owned(passages.join(" ... ")),
        None => Cow::Borrowed(hit.content.as_deref().unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversation_is_shown_one_crawl_age_for_a_page() {
        let mut browser = Browser::default();
        assert_eq!((browser.listed("https://a.example/page", 10), browser.viewed("http://www.a.example/page/", 0, None), browser.viewed("https://a.example/page", 45, None)), (10, 10, 10));
        assert_eq!((browser.viewed("https://b.example/", 4, None), browser.listed("https://b.example/", 45), browser.viewed("https://b.example/", 100, None)), (4, 4, 4));
        assert_eq!(
            (browser.viewed("https://c.example/", 45, None), browser.listed("https://c.example/", 2), browser.viewed("https://c.example/", 45, None), browser.listed("https://c.example/", 10)),
            (45, 2, 2, 2)
        );
        assert_eq!(serde_json::to_value(&browser).unwrap()["crawled"], json!({"a.example/page": 10, "b.example": 4, "c.example": 2}));
    }
}
