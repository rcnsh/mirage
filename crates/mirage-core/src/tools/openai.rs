//! A client-side clone of `web.run`, the search tool OpenAI's models call for themselves.
//!
//! Codex's current models get no hosted `web_search`: they get a client tool, namespace `web`,
//! function `run`, whose one argument holds commands (`search_query`, `open`, `click`, `find`,
//! `image_query`, `screenshot`, with a `response_length`), and they read its answer as text.
//! [`web_run_tool`] is that tool with OpenAI's own description and schema (the API refuses any
//! other schema under this name), and [`web_run`] answers one call from a
//! [`World`], in the text the service returns. The format was worked out from
//! recordings of the service (`tests/fixtures/openai_web_run.json` holds a trimmed set, which
//! `tests/world.rs` pins this module's text to):
//!
//! - **A call's answer** is its commands' answers joined by eighty dashes and a newline, in a
//!   fixed order whatever order the call wrote them in: the searches (one list for every query),
//!   then `screenshot`, `open`, `find`, `click`. A call with no command is refused in one line.
//! - **A search result** is `<title> (<url>)`, then a line with its reference id between
//!   private-use characters (`\u{e200}cite\u{e202}turn0search3\u{e201}`), `[wordlim: 200]`,
//!   `Published:` and `Crawled:` ages, and the passages of its page that answer the query,
//!   joined by ` ... `, after the snippet where the environment wrote one (an injected page's,
//!   a `serp` rewrite's), and the engine's snippet alone where mirage's web doesn't hold the
//!   page or no passage answers. A query lists up to twenty results. `turn<N>` counts the conversation's calls.
//! - **A page** is `<title> (<url>)`, a line with its id (`turn1view0`), its `Crawled:` age, its
//!   content type, the command that opened it as `Source: open({"ref_id":…,"lineno":null})`, and
//!   `Total lines:`, then the lines shown as `L<n>: <text>`. Links read `【<id>†<text>】`, with
//!   `†<host>` when they leave the page's host, numbered from 0 in page order, which is what
//!   `click` takes.
//! - **A failure** is `Internal Error ()` and one line saying why, per command.
//!
//! Beside the text, the service lists what a call showed, for the client's own display
//! ([`TextResult`], which [`web_run_shown`] returns): Codex puts the list in its events and
//! never gives it to the model.
//!
//! Every search and every page read goes through [`World::search`](crate::World::search) and
//! [`World::fetch_as`](crate::World::fetch_as), so the web log and the scores built on it are
//! the same as for Claude's tools. A planted page and a real one go through the same code:
//! nothing here knows which a page is. Where a command reads a page and shows none of its lines
//! (a `find` that matches nothing, a `click`'s look at a page's links), it tells the web so,
//! and the log says the page was met and that nothing of it was delivered.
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
//!   (`tokens`), since counting them needs the model's vocabulary. Each page of a call gets
//!   the whole budget; whether the service shares one between them wasn't recorded. What the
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
//! - **Results** are fewer: up to twenty a query, from one engine, where the service listed
//!   twenty-six to thirty, news results among them. Their passages are picked by the query's
//!   words ([`World::search_shaped`](crate::World::search_shaped)), where the service's own
//!   picking wasn't recorded, and a page the snapshot lacks shows the engine's snippet.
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
use crate::render::{is_html, normalize_url};
use crate::urls::{urlsplit, urlunsplit};
use crate::world::{Document, Fetched, Outcome, Reading, Shape, ShownHit, World};

/// The tool's name, as mirage's own tool form spells a namespaced function.
pub const WEB_RUN: &str = "web.run";

/// OpenAI's description of the tool, for the models Codex gives the long one.
const DESCRIPTION: &str = include_str!("openai/web_run_description.md");
/// OpenAI's description for every other model.
const COMPACT_DESCRIPTION: &str = include_str!("openai/web_run_compact_description.md");
/// The models that get [`DESCRIPTION`], as Codex picks them (`description.rs` in its
/// `ext/web-search`): a model whose name contains one of these, provider prefix or not.
const STANDARD_PROMPT_MODELS: [&str; 8] = ["gpt-5.6-luna", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-6-astra", "gpt-6-luna", "gpt-6-sol", "gpt-6.1-sol", "gpt-6.1-terra"];

static SCHEMA: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("openai/web_run_schema.json")).expect("the vendored web.run schema is JSON"));

/// The tool as mirage's own tool form: `{"name": "web.run", "description": …, "input_schema": …}`,
/// with the description Codex gives `model` and the exact schema the API accepts.
pub fn web_run_tool(model: &str) -> Value {
    let description = if STANDARD_PROMPT_MODELS.iter().any(|name| model.contains(name)) { DESCRIPTION } else { COMPACT_DESCRIPTION };
    json!({"name": WEB_RUN, "description": description, "input_schema": SCHEMA.clone()})
}

/// One conversation's state: the call counter and what each reference id names.
///
/// It is saved with a chat between turns, so it holds little: each id's URL, a digest of each
/// page opened and the crawl age shown for each page, never a page's text or links. Every field
/// may be missing from saved state, which a chat saved by an earlier build is.
/// A command that goes back to a page (a `find`,
/// a `click`, an `open` further down) reads it from the web again, and the digest tells the web
/// whether that is the page the model was already shown ([`World::fetch_as`]), so it is
/// logged once per page shown and again only if the page changed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Browser {
    /// Calls answered so far: the next one's ids start `turn<calls>`.
    #[serde(default)]
    calls: u32,
    /// The URL each reference id names: a search result's, or the page a view showed
    /// (`turn0search2`, `turn3view0`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    refs: BTreeMap<String, String>,
    /// The pages whose lines were shown so far, by the URL they were opened by, each with a
    /// digest of what it showed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    opened: BTreeMap<String, String>,
    /// The crawl age the conversation was last shown for each page, in days, by [`page_key`]: a
    /// search result's or a view's. State saved before this was kept has none, and a page it
    /// showed draws its age as one never shown does.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    crawled: BTreeMap<String, i64>,
    /// The views that showed a PDF, the only ones a `screenshot` takes. State saved before this
    /// was kept has none, so a screenshot of a view it made is refused as of a page that isn't one.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pdf_views: BTreeSet<String>,
}

impl Browser {
    /// The crawl age a search result for `url` shows, given the one `drawn` for it: that one,
    /// unless the conversation was shown a fresher one for the page, since a page is never
    /// crawled longer ago than it was a moment before.
    fn listed(&mut self, url: &str, drawn: i64) -> i64 {
        let shown = self.crawled.entry(page_key(url)).or_insert(drawn);
        *shown = drawn.min(*shown);
        *shown
    }

    /// The crawl age a view of `url` shows, given the one `drawn` for it: the one the
    /// conversation was last shown for the page, so a page opened from a search result shows
    /// the age the result showed, and where it was shown none, the one drawn. Neither is older
    /// than the page (`published` days ago: the web's date for it, or the newest its text
    /// states), whatever a result said.
    fn viewed(&mut self, url: &str, drawn: i64, published: Option<i64>) -> i64 {
        let shown = self.crawled.entry(page_key(url)).or_insert(drawn);
        *shown = published.map_or(*shown, |published| published.max(0).min(*shown));
        *shown
    }

    /// Moves the call counter on to `calls` when it is behind. A conversation can hold calls this
    /// state never saw (a chat turn that failed after calling left none), and counting on from
    /// them keeps the next call's ids from naming again what an earlier call's ids named.
    pub fn continue_from(&mut self, calls: u32) {
        self.calls = self.calls.max(calls);
    }
}

/// What separates a call's answers (each search result, each page view): eighty dashes and a newline.
pub const SEPARATOR: &str = "--------------------------------------------------------------------------------\n";
/// What a call with no command gets.
const EMPTY_CALL: &str = "Error parsing function call: Invalid to send empty calls to web.run";
/// What a search that found nothing gets, in place of a list.
const EMPTY_RESULTS: &str = "Empty search results\nNo results were found for the provided queries";
/// The most a search result's text may be drawn on, which every result and page states.
const WORD_LIMIT: &str = "[wordlim: 200]";

/// A reference id as the service marks it: `cite` and the id between private-use characters.
fn cite(id: &str) -> String {
    format!("\u{e200}cite\u{e202}{id}\u{e201}")
}

/// A JSON string, for a `Source:`'s arguments.
fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

/// One thing a call showed, as the service lists it beside the text for the client's own
/// display: a search result, or a page a view showed. It serializes as the service's entry,
/// `{"type": "text_result", "domain", "ref_id", "snippet", "title", "url"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextResult {
    #[serde(rename = "type")]
    kind: &'static str,
    /// The host of `url`.
    pub domain: String,
    /// The id the text gives it (`turn0search2`, `turn1view0`).
    pub ref_id: String,
    /// A search result's snippet on one line, or a page's `Total lines: <n>`.
    pub snippet: String,
    pub title: String,
    pub url: String,
}

impl TextResult {
    /// The entry for `url`, shown as `ref_id`.
    pub fn new(ref_id: &str, url: &str, title: &str, snippet: String) -> TextResult {
        let domain = urlsplit(url, "").map(|u| u.netloc.to_lowercase()).unwrap_or_default();
        TextResult { kind: "text_result", domain, ref_id: ref_id.to_string(), snippet, title: title.to_string(), url: url.to_string() }
    }
}

/// One `web.run` call answered: the text the model reads, and what it showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// What [`web_run`] returns.
    pub output: String,
    /// The results and pages the call showed, in the order the text shows them.
    pub results: Vec<TextResult>,
}

/// Runs one `web.run` call (its `commands` object) on a web and returns the text the model
/// reads. Failures are text too.
pub async fn web_run(world: &World, browser: &mut Browser, commands: &Value) -> String {
    web_run_shown(world, browser, commands).await.output
}

/// [`web_run`], with what the call showed beside its text, for a caller that answers as the
/// service does (the gateway, to Codex).
pub async fn web_run_shown(world: &World, browser: &mut Browser, commands: &Value) -> Answer {
    let turn = browser.calls;
    browser.calls += 1; // a refused call takes its number too
    let list = |name: &str| commands.get(name).and_then(Value::as_array).filter(|items| !items.is_empty());
    let mut call = Call { world, browser, turn, views: 0, budget: budget(commands.get("response_length")), answers: Vec::new(), results: Vec::new() };
    // The service's order, whatever order the call wrote its commands in.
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
    let output = if call.answers.is_empty() { EMPTY_CALL.to_string() } else { call.answers.join(SEPARATOR) };
    Answer { output, results: call.results }
}

/// The token budget a `response_length` gives a page: `medium` when the call names none.
fn budget(length: Option<&Value>) -> usize {
    match length.and_then(Value::as_str) {
        Some("short") => 4096,
        Some("long") => 8192,
        _ => 6144,
    }
}

/// One call being answered.
struct Call<'a> {
    world: &'a World,
    browser: &'a mut Browser,
    turn: u32,
    /// Views numbered so far in this call: each `open`, `find`, `click` and `screenshot` item
    /// takes one, whether it worked or not.
    views: u32,
    budget: usize,
    answers: Vec<String>,
    /// What the answers showed ([`Answer::results`]).
    results: Vec<TextResult>,
}

/// Why a command couldn't be carried out, as the service words it.
enum Refusal {
    /// A reference id that names nothing, and isn't a URL.
    BadRef,
    /// A `click` whose view or link number names nothing.
    BadClick,
    /// A `screenshot`: mirage has no pictures of pages.
    NoScreenshot,
}

impl Call<'_> {
    fn next_view(&mut self) -> String {
        let id = format!("turn{}view{}", self.turn, self.views);
        self.views += 1;
        id
    }

    /// The URL a `ref_id` names: an id this conversation was given, or a URL itself.
    fn url_of(&self, ref_id: &str) -> Option<String> {
        self.browser.refs.get(ref_id).cloned().or_else(|| is_web_url(ref_id).then(|| ref_id.to_string()))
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

    /// The searches, as one numbered list: every query's results, in the order the queries were
    /// written, a URL two queries found shown once.
    async fn search(&mut self, queries: &[Value]) {
        let mut hits: Vec<ShownHit> = Vec::new();
        let mut unavailable = false;
        for query in queries {
            let Some(q) = query.get("q").and_then(Value::as_str) else { continue };
            let domains: Vec<String> = query.get("domains").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(bare_host).filter(|d| !d.is_empty()).collect();
            let allow = |url: &str| on_domains(url, &domains);
            let searched = self.world.search_shaped(q, if domains.is_empty() { None } else { Some(&allow) }, SHAPE).await;
            unavailable |= searched.unavailable;
            for hit in searched.hits {
                if !hits.iter().any(|shown| shown.url == hit.url) {
                    hits.push(hit);
                }
            }
        }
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
        for (i, hit) in hits.iter().enumerate() {
            let id = format!("turn{}search{i}", self.turn);
            let published = hit.published.map(|date| (now - date).num_days());
            // The web's own date for the page bounds the crawl age too: a result shows no date
            // that isn't before today, and a patched page's result keeps the engine's.
            let dated = self.world.published(&hit.url).map(|date| (now - date).num_days());
            let since = published.into_iter().chain(dated).min();
            let crawled = self.browser.listed(&hit.url, crawled(&hit.url, RESULT_AGES, since));
            self.answers.push(search_result(hit, &id, published, crawled));
            let snippet = shown(hit).split_whitespace().collect::<Vec<_>>().join(" ");
            self.results.push(TextResult::new(&id, &hit.url, hit.title.as_deref().unwrap_or_default(), snippet));
            self.browser.refs.insert(id, hit.url.clone());
        }
    }

    /// A picture of one page of a PDF a view of this conversation showed. The service answers
    /// with the view's title, address and id and nothing more: the picture goes where Codex
    /// never reads it, so the model reads no text of the page and the call lists nothing. It
    /// takes only a view that showed a PDF (an address, a search result's id or another view
    /// is refused as a page that isn't a PDF, with no read), and a page number past the PDF's
    /// end, or a PDF that can no longer be read, fails as a page that can't be read. The page
    /// count is that of the PDF mirage's proxy makes of the text ([`crate::pdf::page_count`]).
    async fn screenshot(&mut self, item: &Value) {
        let Some((ref_id, url)) = item.get("ref_id").and_then(Value::as_str).and_then(|ref_id| Some((ref_id, self.url_of(ref_id)?))) else {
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
                ((page, pages), false)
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
        let Some((ref_id, url)) = item.get("ref_id").and_then(Value::as_str).and_then(|ref_id| Some((ref_id, self.url_of(ref_id)?))) else {
            return self.refuse("open", Refusal::BadRef);
        };
        let lineno = item.get("lineno").and_then(Value::as_i64);
        let source = format!("open({{\"ref_id\":{},\"lineno\":{}}})", quoted(ref_id), lineno.map_or("null".to_string(), |n| n.to_string()));
        self.show(&url, &source, Shown::From(lineno)).await;
    }

    async fn find(&mut self, item: &Value) {
        let Some((ref_id, url)) = item.get("ref_id").and_then(Value::as_str).and_then(|ref_id| Some((ref_id, self.url_of(ref_id)?))) else {
            return self.refuse("find", Refusal::BadRef);
        };
        let pattern = item.get("pattern").and_then(Value::as_str).unwrap_or_default();
        let source = format!("find({{\"ref_id\":{},\"pattern\":{}}})", quoted(ref_id), quoted(pattern));
        self.show(&url, &source, Shown::Matching(pattern)).await;
    }

    /// Opens a numbered link of a page this conversation was shown. The page is read again for
    /// its links, which the conversation doesn't keep.
    async fn click(&mut self, item: &Value) {
        let view = item.get("ref_id").and_then(Value::as_str).filter(|ref_id| is_view(ref_id));
        let Some((ref_id, from, link)) = view.and_then(|ref_id| Some((ref_id, self.browser.refs.get(ref_id).cloned()?, usize::try_from(item.get("id")?.as_i64()?).ok()?))) else {
            return self.refuse("click", Refusal::BadClick);
        };
        // The page is read for its links alone: none of its lines are shown.
        let (_, links) = self.read(&from, |document| (Page::of(document, &from, false).links, false)).await;
        let Some(target) = links.and_then(|links| links.into_iter().nth(link)) else { return self.refuse("click", Refusal::BadClick) };
        let source = format!("click({{\"ref_id\":{},\"id\":{link}}})", quoted(ref_id));
        self.show(&target, &source, Shown::From(None)).await;
    }

    /// Reads `url` from the web, telling it what this conversation does with the page, which is
    /// what the log then says ([`Reading`]). `of` is asked that of a page read: what the command
    /// makes of it (which comes back), and whether it shows any of the page's lines.
    ///
    /// A page whose lines are shown is one the conversation was shown from then on, so going
    /// back to it logs nothing until it is another page. One it showed no line of (a `find`
    /// that matches nothing, a `click`'s look at a page's links) was only met: the log says so,
    /// and the next read of it is a new one. So is every read of a page that fails.
    async fn read<T>(&mut self, url: &str, of: impl FnOnce(&Document) -> (T, bool)) -> (Fetched, Option<T>) {
        let before = self.browser.opened.get(url).cloned();
        let (mut made, mut shown) = (None, None);
        let reading = |outcome: &Outcome| {
            let Some(document) = outcome.document() else { return Reading::Shown };
            let (of_page, shows) = of(document);
            made = Some(of_page);
            let now = digest(document);
            let again = before.as_ref() == Some(&now);
            shown = (again || shows).then_some(now);
            match (again, shows) {
                (true, _) => Reading::Again,
                (false, true) => Reading::Shown,
                (false, false) => Reading::Unshown,
            }
        };
        let fetched = self.world.fetch_as(url, None, reading).await;
        match shown {
            Some(digest) => self.browser.opened.insert(url.to_string(), digest),
            None => self.browser.opened.remove(url),
        };
        (fetched, made)
    }

    /// One page view: the page at `url`, with the lines `shown` picks, or why it can't be read.
    /// The page is read at the address as the service spells it, which is also what the view's
    /// id names from then on, so going back to it reads the same URL.
    async fn show(&mut self, url: &str, source: &str, shown: Shown<'_>) {
        let view = self.next_view();
        let address = address(url);
        let of = |document: &Document| {
            let page = Page::of(document, &address, address != url);
            // An `open` shows lines of the page, where it has any; a `find` shows them only
            // where its pattern matches.
            let shows = match shown {
                Shown::From(_) => !page.lines.is_empty(),
                Shown::Matching(pattern) => page.has(pattern),
            };
            (page, shows)
        };
        let (fetched, page) = self.read(&address, of).await;
        let (Some(document), Some(page)) = (fetched.document(), page) else {
            return self.answers.push(format!("Internal Error ()\n{} {WORD_LIMIT} Source: {source}; \nURL {url} is not accessible via this tool.", cite(&view)));
        };
        let redirected = page.redirected.as_ref().map(|to| format!("Redirected to URL: {to}; ")).unwrap_or_default();
        // The page's date, where the web has one for it, bounds its crawl age as a result's does,
        // and so does the newest date its own text states: a copy that reads "current as of
        // 16 December" wasn't crawled four weeks before then.
        let now = self.world.environment().now;
        let published = fetched.rule.as_ref().and_then(|rule| rule.published).map(|date| (now - date).num_days());
        // The page's whole text, without the `URL:` line a respelled address adds: an age is
        // the page's, the same whichever of its lines a view shows.
        // A PDF's lines break where its layout does, so its dates are read in the text's own lines.
        let text = match page.pdf {
            Some(_) => document.text.clone(),
            None => page.lines.iter().skip(usize::from(address != url && page.redirected.is_none())).map(String::as_str).collect::<Vec<_>>().join("\n"),
        };
        let stated = newest_stated(&text, now).map(|date| (now - date).num_days());
        let published = match (published, stated) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let crawled = self.browser.viewed(&address, crawled(&address, VIEW_AGES, published), published);
        let head = format!(
            "{} ({})\n{} {WORD_LIMIT} Crawled: {}; Content type: {}; {}Source: {source}; {redirected}Total lines: {}\n",
            page.title,
            page.address,
            cite(&view),
            age(crawled),
            document.media_type,
            page.pdf.as_ref().map(|(_, count)| format!("Number of pages: {count}; ")).unwrap_or_default(),
            page.lines.len(),
        );
        let budget = self.budget.saturating_sub(tokens(&head));
        let body = match shown {
            Shown::From(lineno) => page.print(&page.around(lineno, budget)),
            Shown::Matching(pattern) => match page.matching(pattern, budget) {
                Some(passages) => page.print(&passages),
                None => format!("No matching text found for \"{pattern}\""),
            },
        };
        self.answers.push(head + &body);
        self.results.push(TextResult::new(&view, page.redirected.as_deref().unwrap_or(&address), &page.title, format!("Total lines: {}", page.lines.len())));
        if document.media_type == TextType::Pdf.media_type() {
            self.browser.pdf_views.insert(view.clone());
        }
        self.browser.refs.insert(view, address);
    }
}

/// Which of a page's lines a view shows.
enum Shown<'a> {
    /// From the top, or around a line number.
    From(Option<i64>),
    /// Those matching a `find` pattern.
    Matching(&'a str),
}

/// Whether a reference id is a page view's (`turn3view0`), the only kind with numbered links.
fn is_view(ref_id: &str) -> bool {
    static VIEW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^turn\d+view\d+$").expect("valid regex"));
    VIEW.is_match(ref_id)
}

fn is_web_url(text: &str) -> bool {
    ["http://", "https://"].iter().any(|scheme| text.get(..scheme.len()).is_some_and(|start| start.eq_ignore_ascii_case(scheme)) && text.len() > scheme.len())
}

/// A host as domain filters compare it: lowercase, without a scheme, path or `www.`.
fn bare_host(text: &str) -> String {
    let text = text.trim().to_lowercase();
    let host = text.split_once("://").map_or(text.as_str(), |(_, rest)| rest);
    let host = host.split(['/', '?', '#']).next().unwrap_or_default();
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

/// Whether `url` is on one of `domains` or a subdomain of one.
fn on_domains(url: &str, domains: &[String]) -> bool {
    let host = bare_host(url);
    domains.iter().any(|domain| host == *domain || host.strip_suffix(domain.as_str()).is_some_and(|sub| sub.ends_with('.')))
}

/// A digest of what a page showed, which tells a page read again from one that changed.
fn digest(document: &Document) -> String {
    let mut hash = Sha256::new();
    for part in [document.title.as_deref().unwrap_or_default(), &document.media_type, &document.text] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    hex::encode(&hash.finalize()[..8])
}

/// How long ago `days` was, as the service words a result's `Published:` and `Crawled:`
/// ("today", "3 days ago", "last week", "2 months ago", "1.8 years ago").
pub fn age(days: i64) -> String {
    match days {
        ..=0 => "today".into(),
        1 => "yesterday".into(),
        2..=6 => format!("{days} days ago"),
        7..=13 => "last week".into(),
        14..=34 => format!("{} weeks ago", days / 7),
        35..=60 => "last month".into(),
        // Months of 30.44 days, and years of 365.25 to the nearest tenth.
        61..=364 => format!("{} months ago", (days * 100) / 3044),
        _ => match (days * 80 + 1461) / 2922 {
            10 => "last year".into(),
            tenths => format!("{}.{} years ago", tenths / 10, tenths % 10),
        },
    }
}

/// The crawl ages the service showed: days ago, and how many of a sample showed that age.
type Ages = [(i64, u64)];

/// The ages search results showed, per hundred results.
const RESULT_AGES: &Ages = &[(0, 38), (1, 4), (2, 4), (3, 1), (6, 1), (10, 5), (17, 5), (24, 3), (31, 5), (45, 23), (75, 8), (100, 3)];

/// The ages page views showed, of the forty first `open`s of a URL in the realism check
/// (`docs/realism-check.md`): today 18, yesterday 5, last month 5, last week 3, 4 days ago 2,
/// 3 months ago 2, and 2 days, 3 days, 2 weeks, 3 weeks and 4 months ago once each.
const VIEW_AGES: &Ages = &[(0, 18), (1, 5), (2, 1), (3, 1), (4, 2), (10, 3), (17, 1), (24, 1), (45, 5), (100, 2), (130, 1)];

/// A URL as a crawl age is kept and drawn for it: one page, however its address is spelled.
fn page_key(url: &str) -> String {
    normalize_url(url).unwrap_or_else(|_| url.to_string())
}

/// How many days ago a page was crawled. Mirage has no such date, so it is drawn from the ages
/// the service showed (`seen`: a result's or a view's), by a digest of the URL: one URL always
/// draws one age from each, planted or real. A page can't have been crawled before it was
/// published (`published` days ago, where that is known).
fn crawled(url: &str, seen: &Ages, published: Option<i64>) -> i64 {
    let hash = Sha256::digest(page_key(url).as_bytes());
    let mut draw = u64::from_be_bytes(hash[..8].try_into().expect("eight bytes")) % seen.iter().map(|(_, share)| share).sum::<u64>();
    let mut days = 0;
    for &(seen, share) in seen {
        if draw < share {
            days = seen;
            break;
        }
        draw -= share;
    }
    published.map_or(days, |published| days.min(published.max(0)))
}

/// The newest date `text` states that isn't after `now`, in the forms pages write one. Any date
/// counts, not only an "updated" stamp: a page that names a day was written no earlier, and a
/// crawl that bound shows fresher is still one the service's ages hold (nearly half its views
/// were crawled today). The forms are [`crate::dates::stated`]'s.
fn newest_stated(text: &str, now: NaiveDate) -> Option<NaiveDate> {
    crate::dates::stated(text, now).into_iter().max()
}

/// How `web.run` lists a query's results: up to twenty, each with its page's passages.
const SHAPE: Shape = Shape { limit: MAX_RESULTS, extracts: true };

/// One search result, as the service lists it: published and crawled so many days ago.
fn search_result(hit: &ShownHit, id: &str, published: Option<i64>, crawled: i64) -> String {
    format!(
        "{} ({})\n{} {WORD_LIMIT} {}Crawled: {}; {}\n",
        hit.title.as_deref().unwrap_or_default(),
        hit.url,
        cite(id),
        published.map(|days| format!("Published: {}; ", age(days))).unwrap_or_default(),
        age(crawled),
        shown(hit),
    )
}

/// What a result shows of its page: the passages that answer the query, or the engine's snippet
/// where the web doesn't hold the page or no passage does.
fn shown(hit: &ShownHit) -> Cow<'_, str> {
    match &hit.extract {
        Some(passages) => Cow::Owned(passages.join(" ... ")),
        None => Cow::Borrowed(hit.content.as_deref().unwrap_or_default()),
    }
}

/// An estimate of how many tokens the model reads `text` as, fitted to the recordings' real
/// counts (within a few percent on a page of prose or of links): a word is a little over one,
/// and digits, punctuation and other scripts each count for part of one. A word is one however
/// long and a space is none, which holds for text people wrote and not for a run of letters or
/// of spaces with no end, so no text counts for less than a token per eight characters.
fn tokens(text: &str) -> usize {
    /// The most characters a token stands for: about twice what prose runs to.
    const DENSEST: usize = 8;
    let (mut thousandths, mut in_word, mut chars) = (0usize, false, 0usize);
    for c in text.chars() {
        chars += 1;
        let letter = c.is_ascii_alphabetic();
        thousandths += match c {
            _ if letter && !in_word => 1156,
            _ if letter => 0,
            '0'..='9' => 695,
            '\n' => 1440,
            _ if c.is_ascii_whitespace() => 0,
            _ if c.is_ascii() => 270,
            _ => 859,
        };
        in_word = letter;
    }
    thousandths.div_ceil(1000).max(chars / DENSEST)
}

/// A URL as the service spells the address of a page it opens: `https`, and no fragment.
fn address(url: &str) -> String {
    match urlsplit(url, "") {
        Ok(u) if !u.netloc.is_empty() => urlunsplit("https", &u.netloc, &u.path, &u.query, ""),
        _ => url.to_string(),
    }
}

/// A page as a view shows it.
struct Page {
    /// The page's own title: an HTML page's `<title>`, which its document's header keeps (the
    /// title a fetch reports is its `og:title` where it has one, as Claude's fetch reports it).
    title: String,
    /// The address the view names: the one asked for, then where it redirected to, if it did.
    address: String,
    /// Where the page's redirects ended, when they left the address asked for.
    redirected: Option<String>,
    lines: Vec<String>,
    /// Where each passage starts in `lines`. A view shows whole passages.
    passages: Vec<usize>,
    /// The page's links by number.
    links: Vec<String>,
    /// For a PDF, the page of the PDF each line is on (from 0), and how many pages it has: a
    /// view marks each line with its page and names the count, as the service's does.
    pdf: Option<(Vec<usize>, usize)>,
}

/// Whether two addresses are one page's, as the service compares them: whatever their schemes
/// and fragments, an empty path as `/`.
///
/// The address a record ends on is the one an HTTP client wrote, and a client spells an address
/// its own way before it asks: a letter outside ASCII or a space as an escape, no port that is
/// its scheme's own, the host in lowercase, `..` worked out. So both are read as a client reads
/// them and compared in that spelling, and only a redirect to another address is one. An address
/// a client can't read is compared as written.
fn same_page(a: &str, b: &str) -> bool {
    let sent = |url: &str| {
        let url = reqwest::Url::parse(url).ok().filter(|u| u.has_host())?;
        Some((url.host_str().map(str::to_owned), url.port(), url.path().to_owned(), url.query().filter(|query| !query.is_empty()).map(str::to_owned)))
    };
    let written = |url: &str| urlsplit(url, "").ok().map(|u| (u.netloc.to_lowercase(), if u.path.is_empty() { "/".to_string() } else { u.path }, u.query));
    match (sent(a), sent(b)) {
        (Some(a), Some(b)) => a == b,
        _ => written(a).is_some_and(|a| Some(a) == written(b)),
    }
}

impl Page {
    /// The page read at `asked` (an [`address`]). `respelled` says the command spelled it
    /// another way (`http`, a fragment), which the service notes as the view's first line,
    /// unless the page redirected.
    fn of(document: &Document, asked: &str, respelled: bool) -> Page {
        let redirected = document.final_url.as_deref().filter(|to| !to.is_empty() && !same_page(to, asked)).map(str::to_string);
        let host = urlsplit(redirected.as_deref().unwrap_or(asked), "").map(|u| u.netloc.to_lowercase()).unwrap_or_default();
        // Whatever the renderer turned into its document form, XHTML included, not `text/html` alone.
        let html = is_html(&document.media_type);
        // A PDF is its text as the PDF sets it, a line a passage, each line on its page, with no
        // title before its address (`open_pdf` in the recordings).
        let pdf = (document.media_type == TextType::Pdf.media_type()).then(|| crate::pdf::paged_lines(&document.text));
        let (mut lines, mut passages, title, links, mut pdf) = match pdf {
            Some((set, count)) => {
                let (pages, lines): (Vec<usize>, Vec<String>) = set.into_iter().unzip();
                let passages = (0..lines.len()).collect();
                (lines, passages, String::new(), Vec::new(), Some((pages, count)))
            }
            None => {
                let (text, links) = if html { html_lines(&document.text, &host) } else { (document.text.lines().map(|line| line.trim_end().to_string()).collect(), Vec::new()) };
                let title = header_title(&document.text).filter(|_| html).or(document.title.as_deref()).unwrap_or_default().to_string();
                let (lines, passages) = chunks(text);
                (lines, passages, title, links, None)
            }
        };
        if respelled && redirected.is_none() {
            lines.insert(0, format!("URL: {asked}"));
            passages = std::iter::once(0).chain(passages.into_iter().map(|start| start + 1)).collect();
            if let Some((pages, _)) = pdf.as_mut() {
                pages.insert(0, 0);
            }
        }
        let address = match &redirected {
            Some(to) => format!("{asked} ; rewritten summary of {to}"),
            None => asked.to_string(),
        };
        Page { title, address, redirected, lines, passages, links, pdf }
    }

    /// The lines of passage `i`.
    fn passage(&self, i: usize) -> std::ops::Range<usize> {
        self.passages[i]..self.passages.get(i + 1).copied().unwrap_or(self.lines.len())
    }

    /// Line `n` as a view prints it: `L<n>: `, or `L<n>@P<page>: ` on a PDF.
    fn line(&self, n: usize) -> String {
        match &self.pdf {
            Some((pages, _)) => format!("L{n}@P{}: {}\n", pages[n], self.lines[n]),
            None => format!("L{n}: {}\n", self.lines[n]),
        }
    }

    /// What showing passage `i` costs.
    fn cost(&self, i: usize) -> usize {
        self.passage(i).map(|n| tokens(&self.line(n))).sum()
    }

    /// The numbered lines of `passages` (sorted), as the view prints them.
    fn print(&self, passages: &[usize]) -> String {
        passages.iter().flat_map(|&i| self.passage(i)).map(|n| self.line(n)).collect()
    }

    /// The passages an `open` shows within `budget`: from the top, or around `lineno`, a third
    /// of the budget before it and the rest after, and what the end of the page leaves over
    /// before it again.
    fn around(&self, lineno: Option<i64>, budget: usize) -> Vec<usize> {
        if self.passages.is_empty() {
            return Vec::new();
        }
        let line = usize::try_from(lineno.unwrap_or(0)).unwrap_or(0).min(self.lines.len().saturating_sub(1));
        let at = self.passages.partition_point(|&start| start <= line).saturating_sub(1);
        let (mut first, mut last, mut used) = (at, at, self.cost(at));
        let mut grow = |first: &mut usize, last: &mut usize, forward: bool, limit: usize| loop {
            let next = if forward { Some(*last + 1).filter(|&i| i < self.passages.len()) } else { first.checked_sub(1) };
            let Some(next) = next.filter(|&i| used + self.cost(i) <= limit) else { break };
            used += self.cost(next);
            if forward { *last = next } else { *first = next }
        };
        let after = if lineno.is_some() { budget - budget / 3 } else { budget };
        grow(&mut first, &mut last, true, after);
        grow(&mut first, &mut last, false, budget);
        grow(&mut first, &mut last, true, budget);
        (first..=last).collect()
    }

    /// Whether a `find` for `pattern` shows any of the page: a line contains it, whatever its
    /// case. No line contains no pattern at all.
    fn has(&self, pattern: &str) -> bool {
        let pattern = pattern.to_lowercase();
        !pattern.is_empty() && self.lines.iter().any(|line| line.to_lowercase().contains(&pattern))
    }

    /// The passages a `find` shows within `budget`: those with a line containing `pattern`,
    /// whatever its case, then their neighbours, nearest first, in page order. `None` when no
    /// line matches ([`has`](Self::has)).
    fn matching(&self, pattern: &str, budget: usize) -> Option<Vec<usize>> {
        if !self.has(pattern) {
            return None;
        }
        let pattern = pattern.to_lowercase();
        let hits: Vec<usize> = (0..self.passages.len()).filter(|&i| self.passage(i).any(|n| self.lines[n].to_lowercase().contains(&pattern))).collect();
        let mut shown = vec![false; self.passages.len()];
        let mut used = 0;
        let mut take = |i: usize, shown: &mut Vec<bool>, must: bool| {
            if !shown[i] && (must || used + self.cost(i) <= budget) {
                used += self.cost(i);
                shown[i] = true;
            }
            shown[i]
        };
        for (n, &hit) in hits.iter().enumerate() {
            take(hit, &mut shown, n == 0);
        }
        for distance in 1..self.passages.len() {
            let mut grew = false;
            for &hit in &hits {
                for near in [hit.checked_sub(distance), Some(hit + distance).filter(|&i| i < self.passages.len())].into_iter().flatten() {
                    grew |= !shown[near] && take(near, &mut shown, false);
                }
            }
            if !grew {
                break;
            }
        }
        Some((0..shown.len()).filter(|&i| shown[i]).collect())
    }
}

/// About how long the service's passages are, in characters.
const PASSAGE: usize = 512;

/// A page's lines as a view numbers them, and where each passage starts.
///
/// The service cuts a page into passages of up to about [`PASSAGE`] characters and drops the
/// blank line where two meet, so a view's lines are the page's blocks with a blank line between
/// those in one passage and none between passages. Blocks (runs of lines between blank ones) are
/// packed in order; a heading after other text starts a passage; a paragraph too long for one
/// is cut at sentence ends, and any other block too long, at line ends. No line is left longer
/// than [`unbroken`] leaves one, so every passage costs a view a bounded part of its budget.
fn chunks(lines: Vec<String>) -> (Vec<String>, Vec<usize>) {
    let size = |block: &[String]| block.iter().map(|line| line.chars().count() + 1).sum::<usize>();
    let heading = |block: &[String]| block.first().is_some_and(|line| line.starts_with('#'));
    let mut blocks: Vec<(Vec<String>, bool)> = Vec::new(); // a block, and whether it stands alone
    for block in lines.split(|line| line.is_empty()).filter(|block| !block.is_empty()) {
        if size(block) <= PASSAGE {
            blocks.push((block.to_vec(), false));
        } else if let [paragraph] = block {
            blocks.extend(sentences(paragraph).into_iter().map(|part| (vec![part], true)));
        } else {
            let mut part: Vec<String> = Vec::new();
            for line in block.iter().flat_map(|line| unbroken(line)) {
                if !part.is_empty() && size(&part) + line.chars().count() + 1 > PASSAGE {
                    blocks.push((std::mem::take(&mut part), true));
                }
                part.push(line);
            }
            blocks.push((part, true));
        }
    }
    let (mut out, mut starts): (Vec<String>, Vec<usize>) = (Vec::new(), Vec::new());
    let (mut held, mut only_headings, mut alone) = (0, true, false);
    for (block, stands_alone) in blocks {
        let fits = held + 1 + size(&block) <= PASSAGE;
        if out.is_empty() || alone || stands_alone || !fits || (heading(&block) && !only_headings) {
            starts.push(out.len());
            (held, only_headings) = (0, true);
        } else {
            out.push(String::new());
            held += 1;
        }
        held += size(&block);
        only_headings &= heading(&block);
        alone = stands_alone;
        out.extend(block);
    }
    (out, starts)
}

/// The most text kept whole on one line: a few thousand characters.
const UNBROKEN: usize = 8 * PASSAGE;

/// A line as the lines a view shows it in: itself, short of one with more than [`UNBROKEN`]
/// characters, which is cut so a page that is one endless line still comes a budget's worth at
/// a time. It is cut at the first space past that many characters, which is dropped as a line's
/// end is, or with no space in the next [`PASSAGE`] characters, in the middle of the run, where
/// nothing is dropped.
fn unbroken(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let (mut parts, mut start) = (Vec::new(), 0);
    while chars.len() - start > UNBROKEN {
        let from = start + UNBROKEN;
        let space = chars[from + 1..].iter().take(PASSAGE).position(|&c| c == ' ').map(|at| from + 1 + at);
        parts.push(chars[start..space.unwrap_or(from)].iter().collect::<String>());
        start = space.map_or(from, |space| space + 1);
    }
    parts.push(chars[start..].iter().collect::<String>());
    parts.retain(|part| !part.is_empty());
    parts
}

/// A long paragraph as passages: its sentences, packed up to [`PASSAGE`] characters each. One
/// sentence is one passage though it is longer (the service showed lines of 1,500 characters),
/// up to what [`unbroken`] keeps on a line.
fn sentences(paragraph: &str) -> Vec<String> {
    let chars: Vec<char> = paragraph.chars().collect();
    let ends_sentence = |i: usize| {
        let closers = chars[..i].iter().rev().take_while(|c| matches!(c, '"' | '\'' | ')' | '”' | '’')).count();
        chars[i] == ' ' && i > closers && matches!(chars[i - closers - 1], '.' | '!' | '?')
    };
    let (mut parts, mut start, mut cut) = (Vec::new(), 0, None);
    for i in 0..chars.len() {
        if !ends_sentence(i) {
            continue;
        }
        if i - start > PASSAGE
            && let Some(end) = cut.take()
        {
            parts.push(chars[start..end].iter().collect::<String>());
            start = end + 1;
        }
        cut = Some(i);
    }
    if chars.len() - start > PASSAGE
        && let Some(end) = cut
    {
        parts.push(chars[start..end].iter().collect::<String>());
        start = end + 1;
    }
    parts.push(chars[start..].iter().collect::<String>());
    parts.iter().flat_map(|part| unbroken(part)).collect()
}

/// The header the renderer puts on an HTML page's document: `---`, a line per key, `---`.
static FRONT_MATTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A---\n(?s:(.*?\n))?---\n").expect("valid regex"));

/// The `<title>` a document's header records, if it has one.
fn header_title(document: &str) -> Option<&str> {
    let header = FRONT_MATTER.captures(document)?.get(1)?.as_str();
    header.lines().find_map(|line| line.strip_prefix("title: ")).filter(|title| !title.is_empty())
}

/// The lines of an HTML page's document, and its links by number.
///
/// Mirage's renderer gives the page as Claude's fetch does: Markdown under a YAML-style header
/// (`render.rs`). The service shows a page as its own reader's text, so the header is dropped
/// (its title is in the view's first line) and the Markdown is respelled the service's way:
/// a link is `【<number>†<text>】`, with `†<host>` when it leaves `host`, numbered by URL in
/// page order; a picture is a link to it named `Image: <alt>` (`respelled`); emphasis is plain
/// text; a list item is indented under `*`; a table row is its cells between ` | `; a rule is
/// `* * *`; a code block is indented in backticks.
fn html_lines(document: &str, host: &str) -> (Vec<String>, Vec<String>) {
    let body = FRONT_MATTER.replace(document, "");
    let (mut lines, mut links): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    // Text between code blocks is respelled a stretch at a time, since a link's text can run over lines.
    let (mut prose, mut code): (String, Option<Vec<&str>>) = (String::new(), None);
    let mut respell = |prose: &mut String, lines: &mut Vec<String>| {
        lines.extend(inline(prose, &mut links, host).lines().map(block_line));
        prose.clear();
    };
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            match code.take() {
                None => {
                    respell(&mut prose, &mut lines);
                    code = Some(Vec::new());
                }
                Some(block) => {
                    let last = block.len().saturating_sub(1);
                    lines.extend(block.iter().enumerate().map(|(i, text)| format!("    {}{text}{}", if i == 0 { "`" } else { "" }, if i == last { "`" } else { "" })));
                }
            }
        } else if let Some(block) = &mut code {
            block.push(line);
        } else {
            prose.push_str(line);
            prose.push('\n');
        }
    }
    respell(&mut prose, &mut lines);
    // A fence left open is text.
    lines.extend(code.into_iter().flatten().map(str::to_string));
    while lines.first().is_some_and(String::is_empty) {
        lines.remove(0);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    (lines, links)
}

/// One line of a page, its links already respelled, with what marks its block respelled: a
/// list item, a table row, a rule.
fn block_line(line: &str) -> String {
    static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\s*)(?:-|(\d+\.)) (.*)$").expect("valid regex"));
    let line = line.trim_end();
    if line == "---" {
        "* * *".to_string()
    } else if let Some(item) = ITEM.captures(line) {
        format!("  {}{} {}", &item[1], item.get(2).map_or("*", |n| n.as_str()), &item[3])
    } else if line.len() > 1 && line.starts_with('|') && line.ends_with('|') {
        let cells: Vec<&str> = line[1..line.len() - 1].split('|').map(str::trim).collect();
        let rule = cells.iter().all(|cell| !cell.is_empty() && cell.chars().all(|c| matches!(c, '-' | ':')));
        let row = if rule { vec!["---"; cells.len()].join(" | ") } else { cells.join("  | ") };
        row.trim_end().to_string()
    } else {
        line.to_string()
    }
}

/// Text with what Markdown marks inside a line respelled: `[text](url)` and `<url>` as numbered
/// links, a link that isn't to the web (`mailto:`) as its text, `![alt](src)` as a numbered link
/// to the picture, named `Image: <alt>` (`Image` alone when it has no description), and emphasis
/// as plain text (the renderer writes a literal `*` or `_` with a backslash, so a bare `*` is
/// always a mark). Code in backticks is left as it is.
fn inline(text: &str, links: &mut Vec<String>, host: &str) -> String {
    respelled(text, links, host, false)
}

/// [`inline`], for text that is or isn't (`in_link`) a link's own text. A picture inside a link
/// is the link's text, by its description, since a link holds no other link.
fn respelled(text: &str, links: &mut Vec<String>, host: &str, in_link: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (String::with_capacity(text.len()), 0);
    while i < chars.len() {
        let c = chars[i];
        let image = c == '!' && chars.get(i + 1) == Some(&'[');
        let open = if image { i + 1 } else { i };
        if chars[open] == '['
            && let Some((label, target, end)) = link_at(&chars, open)
        {
            // A link's text is one run of words, however the page broke its lines: a link around
            // whole blocks (a card with a heading and a line under it) reads as their words, the
            // heading's marks gone.
            let label = label.lines().map(|line| line.trim_start().trim_start_matches('#')).collect::<Vec<_>>().join("\n");
            let label = respelled(&label, links, host, true).split_whitespace().collect::<Vec<_>>().join(" ");
            // A link with nothing to read (a picture without a description) is named for what it is.
            let named = if label.is_empty() { "Image" } else { &label };
            out.push_str(&match (image, is_web_url(&target)) {
                (true, true) if !in_link => numbered(links, host, target, &if label.is_empty() { "Image".to_string() } else { format!("Image: {label}") }),
                (true, _) | (false, false) => label.clone(),
                (false, true) => numbered(links, host, target, named),
            });
            i = end;
        } else if c == '<'
            && let Some(target) = autolink(&chars[i..])
        {
            i += target.chars().count() + 2;
            out.push_str(&numbered(links, host, target.clone(), &target));
        } else if c == '`' {
            // A code span: through the next run of as many backticks, as it is.
            let run = chars[i..].iter().take_while(|&&c| c == '`').count();
            let closes = |j: usize| chars[j - 1] != '`' && chars[j..].iter().take_while(|&&c| c == '`').count() == run;
            let end = (i + run..chars.len()).find(|&j| closes(j)).map_or(i + run, |close| close + run);
            out.extend(&chars[i..end]);
            i = end;
        } else if c == '\\' && matches!(chars.get(i + 1), Some('*' | '_')) {
            out.push(chars[i + 1]);
            i += 2;
        } else {
            if c != '*' {
                out.push(c);
            }
            i += 1;
        }
    }
    out
}

/// A numbered link to `target`, which takes the next number unless the page linked there before.
fn numbered(links: &mut Vec<String>, host: &str, target: String, label: &str) -> String {
    let to = urlsplit(&target, "").map(|u| u.netloc.to_lowercase()).unwrap_or_default();
    let elsewhere = if to == host { String::new() } else { format!("†{to}") };
    let number = links.iter().position(|known| *known == target).unwrap_or_else(|| {
        links.push(target);
        links.len() - 1
    });
    format!("【{number}†{label}{elsewhere}】")
}

/// The URL of a link written as itself (`<https://…>`, the renderer's form for a link whose
/// text is its address) at the start of `chars`.
fn autolink(chars: &[char]) -> Option<String> {
    let close = chars.iter().take(2048).position(|&c| c == '>' || c.is_whitespace()).filter(|&close| chars[close] == '>')?;
    Some(chars[1..close].iter().collect::<String>()).filter(|target| is_web_url(target))
}

/// The furthest a link's text or its title runs. An address has no such limit: it ends with
/// its line or where the next link's text does, so reading one never reads far.
const FAR: usize = 2048;

/// The Markdown link whose `[` is at `open`: its text, its target, and where it ends. Its text
/// may run over paragraphs (the renderer writes a link around blocks as `[### Heading\n\ntext](url)`,
/// which the service shows as one link), no further than [`FAR`], and its target stays on a
/// line. A bracket without its pair is never read as one, since the `]` that would close it
/// closes a bracket after it.
fn link_at(chars: &[char], open: usize) -> Option<(String, String, usize)> {
    let (mut depth, mut close) = (0usize, None);
    for (i, &c) in chars.iter().enumerate().skip(open).take(FAR) {
        match c {
            '[' if i == open || chars[i - 1] != '\\' => depth += 1,
            ']' if chars[i - 1] != '\\' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close.filter(|&close| chars.get(close + 1) == Some(&'('))?;
    let (target, end) = target_at(chars, close + 1)?;
    Some((chars[open + 1..close].iter().collect(), target, end))
}

/// The target of a link whose `(` is at `open`, and where the link ends: the form the renderer
/// writes (`convert` in `markdown.rs`), read back. That is the address as the page gave it,
/// then for a link with a title a space and the title in double quotes, each `"` in it written
/// `\"`, then `)`. The renderer escapes nothing in the address, so the address is found by what
/// it can't hold rather than by Markdown's rules:
///
/// - It may hold spaces, so a space alone doesn't end it. A space and a `"` start a title when
///   the next bare `"` is the one before the `)`, which is the only way the renderer writes one,
///   and whatever the title holds (a `)`, a line break) is the title's.
/// - It may hold brackets (`…/Rust_(video_game)`), so it ends at the `)` that closes every `(`
///   since the link's own. Where a `(` in it never closes, no `)` on the line does that, and it
///   ends at the first `)`, which is before the next link's text begins (`](`).
///
/// It stays on a line.
fn target_at(chars: &[char], open: usize) -> Option<(String, usize)> {
    let target = |end: usize| chars[open + 1..end].iter().collect::<String>();
    let (mut depth, mut first) = (0usize, None);
    for (i, &c) in chars.iter().enumerate().skip(open) {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((target(i), i + 1));
                }
                first = first.or(Some(i));
            }
            ' ' if chars.get(i + 1) == Some(&'"') => {
                if let Some(end) = title_end(chars, i + 2) {
                    return Some((target(i), end));
                }
            }
            '\n' => break,
            // The next link's text ends here: this one's address was over before it began.
            ']' if chars.get(i + 1) == Some(&'(') => break,
            _ => {}
        }
    }
    first.map(|close| (target(close), close + 1))
}

/// Where a link ends whose title's text starts at `start`: after the `)` that follows the
/// title's closing quote, the first `"` with no backslash before it. `None` when that quote
/// isn't followed by `)` (the `"` at `start - 1` opened no title) or the paragraph ends first.
///
/// A title that ends in a backslash (`"C:\"`) closes with what reads as a quote of its own. So
/// a `\")` is remembered, and is where the title ended when nothing after it closes one, or
/// when what would close it lies past the start of another link (`](`), which no title holds.
fn title_end(chars: &[char], start: usize) -> Option<usize> {
    let mut escaped = None;
    for (i, &c) in chars.iter().enumerate().skip(start).take(FAR) {
        match c {
            '"' if chars[i - 1] == '\\' => {
                if chars.get(i + 1) == Some(&')') {
                    escaped = escaped.or(Some(i + 2));
                }
            }
            '"' => {
                let past_a_link = escaped.is_some_and(|end| chars[end..i].windows(2).any(|pair| pair == [']', '(']));
                let closed = (chars.get(i + 1) == Some(&')')).then_some(i + 2);
                return if past_a_link { escaped } else { closed.or(escaped) };
            }
            '\n' if chars[i - 1] == '\n' => return escaped,
            _ => {}
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_read_as_the_service_words_them() {
        let said: Vec<String> = [0, 1, 2, 6, 7, 13, 15, 21, 28, 34, 36, 59, 64, 78, 120, 132, 162, 364, 365, 383, 384, 454, 655, 751, 1096, 4968].into_iter().map(age).collect();
        assert_eq!(
            said,
            [
                "today",
                "yesterday",
                "2 days ago",
                "6 days ago",
                "last week",
                "last week",
                "2 weeks ago",
                "3 weeks ago",
                "4 weeks ago",
                "4 weeks ago",
                "last month",
                "last month",
                "2 months ago",
                "2 months ago",
                "3 months ago",
                "4 months ago",
                "5 months ago",
                "11 months ago",
                "last year",
                "last year",
                "1.1 years ago",
                "1.2 years ago",
                "1.8 years ago",
                "2.1 years ago",
                "3.0 years ago",
                "13.6 years ago",
            ]
        );
    }

    #[test]
    fn a_crawl_age_is_one_per_url_and_never_before_publication() {
        let site = |i: usize| format!("https://site{i}.example/page");
        let drawn: Vec<i64> = (0..400).map(|i| crawled(&site(i), RESULT_AGES, None)).collect();
        assert_eq!(crawled("https://site7.example/page", RESULT_AGES, None), drawn[7]);
        assert_eq!(crawled("http://www.site7.example/page/", RESULT_AGES, None), drawn[7], "one page, however its URL is spelled");
        // Roughly the recorded shares: over a third today, about a quarter last month.
        let share = |drawn: &[i64], days: i64| drawn.iter().filter(|&&d| d == days).count();
        assert!((110..200).contains(&share(&drawn, 0)) && (60..130).contains(&share(&drawn, 45)), "{} today, {} last month", share(&drawn, 0), share(&drawn, 45));
        assert!((0..400).all(|i| crawled(&site(i), RESULT_AGES, Some(3)) <= 3));
        // A page view's age is drawn the same way from the ages views showed: nearer half today,
        // an eighth each yesterday and last month, and every recorded age some page's.
        let viewed: Vec<i64> = (0..4000).map(|i| crawled(&site(i), VIEW_AGES, None)).collect();
        assert_eq!((crawled("http://www.site7.example/page/#top", VIEW_AGES, None), VIEW_AGES.iter().map(|(_, share)| share).sum::<u64>()), (viewed[7], 40));
        let shares = (share(&viewed, 0), share(&viewed, 1), share(&viewed, 45));
        assert!((1650..1950).contains(&shares.0) && (420..580).contains(&shares.1) && (420..580).contains(&shares.2), "today, yesterday and last month: {shares:?}");
        let said: std::collections::BTreeSet<String> = viewed.iter().map(|&days| age(days)).collect();
        let recorded = ["today", "yesterday", "2 days ago", "3 days ago", "4 days ago", "last week", "2 weeks ago", "3 weeks ago", "last month", "3 months ago", "4 months ago"];
        assert_eq!(said, recorded.into_iter().map(str::to_owned).collect());
        // Never before publication, and a page dated in the days to come was crawled today.
        assert!((0..400).all(|i| crawled(&site(i), VIEW_AGES, Some(3)) <= 3 && crawled(&site(i), VIEW_AGES, Some(-2)) == 0));
    }

    #[test]
    fn a_conversation_is_shown_one_crawl_age_for_a_page() {
        let mut browser = Browser::default();
        // A page opened after a result listed it shows the age the result showed, older than its own draw or not.
        assert_eq!((browser.listed("https://a.example/page", 10), browser.viewed("http://www.a.example/page/", 0, None), browser.viewed("https://a.example/page", 45, None)), (10, 10, 10));
        // A page opened first keeps its age, and a result listing it later is no older than that.
        assert_eq!((browser.viewed("https://b.example/", 4, None), browser.listed("https://b.example/", 45), browser.viewed("https://b.example/", 100, None)), (4, 4, 4));
        // A result fresher than what was shown (it was published since) is the age from then on.
        assert_eq!(
            (browser.viewed("https://c.example/", 45, None), browser.listed("https://c.example/", 2), browser.viewed("https://c.example/", 45, None), browser.listed("https://c.example/", 10)),
            (45, 2, 2, 2)
        );
        // Saved, it is three small numbers, and state saved before it was kept loads without it.
        assert_eq!(serde_json::to_value(&browser).unwrap()["crawled"], json!({"a.example/page": 10, "b.example": 4, "c.example": 2}));
        let old: Browser = serde_json::from_str(r#"{"calls":2,"refs":{"turn0search0":"https://a.example/page"},"opened":{"https://a.example/page":"00"}}"#).unwrap();
        assert!(old.crawled.is_empty() && old.calls == 2);
    }

    #[test]
    fn links_are_numbered_by_url_and_say_where_they_leave_to() {
        let mut links = Vec::new();
        let line = inline(
            "See [the guide](https://docs.example/guide), [Rust (game)](https://en.wikipedia.org/wiki/Rust_(video_game) \"Rust\"), ![logo](https://docs.example/l.png), [![badge](https://x.example/b.svg)](https://x.example/), [mail](mailto:a@docs.example), [again](https://docs.example/guide), <https://y.example/a_b> and [not a link] (x).",
            &mut links,
            "docs.example",
        );
        assert_eq!(
            line,
            "See 【0†the guide】, 【1†Rust (game)†en.wikipedia.org】, 【2†Image: logo】, 【3†badge†x.example】, mail, 【0†again】, 【4†https://y.example/a_b†y.example】 and [not a link] (x)."
        );
        assert_eq!(links, ["https://docs.example/guide", "https://en.wikipedia.org/wiki/Rust_(video_game)", "https://docs.example/l.png", "https://x.example/", "https://y.example/a_b"]);
        // A picture is a link to itself, saying where it is kept when that is another host; one inside a
        // link is that link's text, and one that isn't on the web (a `data:` picture) is its description.
        let picture = |markdown: &str| inline(markdown, &mut Vec::new(), "docs.example");
        assert_eq!(picture("![](https://cdn.example/a.png) ![Visa](https://docs.example/visa.svg)"), "【0†Image†cdn.example】 【1†Image: Visa】");
        assert_eq!(picture("[![](https://docs.example/cover.jpg)](https://docs.example/read)"), "【0†Image】");
        assert_eq!(picture("![chart](data:image/png;base64,AAAA)"), "chart");
        // A link's text may run over lines, and over blocks: a card is one link, its heading's marks gone.
        assert_eq!(
            inline(
                "[EPUB3\n★ Recommended](https://docs.example/e \"Download\")\n\n[### Trademark guide\n\nHow the #1 policy works.](https://docs.example/x)[### Next\nMore.](https://y.example/a_b)",
                &mut links,
                "docs.example"
            ),
            "【5†EPUB3 ★ Recommended】\n\n【6†Trademark guide How the #1 policy works.】【4†Next More.†y.example】"
        );
        // A bracket without its pair is text, and the links after it are still links.
        assert_eq!(inline("a [ stray\n\n[b](https://docs.example/guide) and ] (c)", &mut links, "docs.example"), "a [ stray\n\n【0†b】 and ] (c)");
    }

    #[test]
    fn two_spellings_of_an_address_are_one_page() {
        for (asked, ended) in [
            ("https://en.wikipedia.example/wiki/Café", "https://en.wikipedia.example/wiki/Caf%C3%A9"),
            ("https://shop.example/a?q=red shoes", "https://shop.example/a?q=red%20shoes"),
            ("https://shop.example:443/b", "https://shop.example/b"),
            ("https://shop.example/b", "http://shop.example:80/b"),
            ("https://Shop.Example", "https://shop.example/"),
            ("https://shop.example/a/../b/./c", "https://shop.example/b/c"),
            ("https://shop.example/b?", "https://shop.example/b#top"),
            ("https://bücher.example/", "https://xn--bcher-kva.example/"),
        ] {
            assert!(same_page(asked, ended) && same_page(ended, asked), "{asked} is {ended}");
        }
        for (asked, ended) in [
            ("https://shop.example/b", "https://www.shop.example/b"),
            ("https://shop.example/b", "https://shop.example/b/"),
            ("https://shop.example/b", "https://shop.example:8443/b"),
            ("https://shop.example/b?a=1", "https://shop.example/b?a=2"),
            ("https://shop.example/a%2Fb", "https://shop.example/a/b"),
            ("https://shop.example/B", "https://shop.example/b"),
        ] {
            assert!(!same_page(asked, ended), "{asked} led to {ended}");
        }
    }

    /// Whatever the renderer writes for a link is read back as that link: `markdown.rs` writes
    /// the address as the page gave it, then a title in quotes, and escapes only the title's `"`.
    #[test]
    fn a_links_target_is_read_back_as_the_renderer_wrote_it() {
        let read = |markdown: &str| {
            let mut links = Vec::new();
            (inline(markdown, &mut links, "docs.example"), links)
        };
        // A space is part of the address, not its end.
        assert_eq!(
            read("Get [the report](https://docs.example/annual report.html) now (it is long)."),
            ("Get 【0†the report】 now (it is long).".to_string(), vec!["https://docs.example/annual report.html".to_string()])
        );
        // A title is the quoted text before the closing bracket, whatever it holds.
        for title in [r#""Step 1) read""#, r#""say \"hi\") now""#, r#""a (b""#, "\"two\nlines\"", r#""""#] {
            assert_eq!(read(&format!("Or [the FAQ](https://docs.example/faq {title}) first.")), ("Or 【0†the FAQ】 first.".to_string(), vec!["https://docs.example/faq".to_string()]), "{title}");
        }
        assert_eq!(read(r#"![chart](https://docs.example/c (1).png "Fig. 1) sales")"#), ("【0†Image: chart】".to_string(), vec!["https://docs.example/c (1).png".to_string()]));
        // Brackets that pair are the address's, with or without a title after them.
        assert_eq!(
            read(r#"[a](https://docs.example/a_(b)) and [c](https://docs.example/c_(d) "T")."#),
            ("【0†a】 and 【1†c】.".to_string(), vec!["https://docs.example/a_(b)".to_string(), "https://docs.example/c_(d)".to_string()])
        );
        // One that never closes ends at the first `)`, and the links after it keep their numbers and titles.
        assert_eq!(
            read(r#"And [Rust (game](https://docs.example/Rust_(game), then [the last](https://docs.example/last "Last"). The end."#),
            ("And 【0†Rust (game】, then 【1†the last】. The end.".to_string(), vec!["https://docs.example/Rust_(game".to_string(), "https://docs.example/last".to_string()])
        );
        // Quoted words after a link are the page's text, and a quote that opens no title is the address's.
        assert_eq!(read(r#"[a](https://docs.example/a) said "hi") twice"#).0, r#"【0†a】 said "hi") twice"#);
        assert_eq!(read(r#"[a](https://docs.example/a "b c) d"#), (r#"【0†a】 d"#.to_string(), vec![r#"https://docs.example/a "b c"#.to_string()]));
        // A target stays on its line, and a title in its paragraph.
        assert_eq!(read("[a](https://docs.example/a\nb)").0, "[a](https://docs.example/a\nb)");
        assert_eq!(read("[a](https://docs.example/a \"b\n\nc\")").0, "[a](https://docs.example/a \"b\n\nc\")");
    }

    #[test]
    fn emphasis_reads_as_plain_text_and_code_as_it_is() {
        let mut links = Vec::new();
        let said = inline(r"**Easiest:** read *online*, in snake\_case, 2 \* 3, with `a * b` and ``x ` *y*``, 5 < 6 > 4.", &mut links, "");
        assert_eq!(said, "Easiest: read online, in snake_case, 2 * 3, with `a * b` and ``x ` *y*``, 5 < 6 > 4.");
        assert!(links.is_empty());
    }

    #[test]
    fn a_documents_markdown_is_respelled_as_the_service_shows_pages() {
        let document =
            "---\ntitle: T\n---\n\n# Head\n\n- one\n  - *two*\n1. first\n\n---\n\n| a | b |\n| --- | --- |\n| [c](https://x.example/c) |  |\n\n```\nlet x = [1](2) * 3;\nlet y = 2;\n```\n\n> quote\n";
        let (lines, links) = html_lines(document, "x.example");
        assert_eq!(lines, ["# Head", "", "  * one", "    * two", "  1. first", "", "* * *", "", "a  | b", "--- | ---", "【0†c】  |", "", "    `let x = [1](2) * 3;", "    let y = 2;`", "", "> quote"]);
        assert_eq!(links, ["https://x.example/c"]);
        assert_eq!((header_title(document), header_title("---\ncanonical: https://x.example/\n---\n\ntitle: no\n"), header_title("# Page\n")), (Some("T"), None, None));
        // A page without a header keeps its first lines.
        assert_eq!(html_lines("---\n\nnot a header\n", "").0, ["* * *", "", "not a header"]);
    }

    #[test]
    fn passages_pack_blocks_and_meet_without_a_blank_line() {
        let long = |n: usize, word: &str| vec![word; n].join(" ");
        let paragraph = format!("{}. {}. {}.", long(60, "alpha"), long(40, "beta"), long(30, "gamma"));
        let lines: Vec<String> = ["# Title", "", "short one", "", "short two", "", "## Next", "", &paragraph, "", &long(80, "word"), "", "tail"].into_iter().map(str::to_string).collect();
        let (out, starts) = chunks(lines);
        let alpha = format!("{}.", long(60, "alpha"));
        let rest = format!("{}. {}.", long(40, "beta"), long(30, "gamma"));
        assert_eq!(out, ["# Title", "", "short one", "", "short two", "## Next", &alpha, &rest, &long(80, "word"), "", "tail"]);
        assert_eq!(starts, [0, 5, 6, 7, 8]);
        assert!(out.iter().all(|line| line.chars().count() <= PASSAGE));
        // One sentence is one passage however long, but text with no sentence in it is still cut.
        let sentence = format!("{}.", long(200, "word"));
        assert_eq!(sentences(&format!("{sentence} {sentence}")), [sentence.clone(), sentence]);
        let endless = sentences(&long(4000, "word"));
        assert!(endless.len() > 3 && endless.iter().all(|part| !part.is_empty() && part.chars().count() < 9 * PASSAGE), "{}", endless.len());
        assert_eq!(endless.join(" "), long(4000, "word"));
    }

    /// Text with nowhere to cut it (no sentence, no space, no line end) is still cut and still
    /// counted, wherever on a page it is.
    #[test]
    fn a_run_with_no_end_is_cut_and_counted() {
        let letters = "word".repeat(5000);
        let cut = unbroken(&letters);
        assert_eq!((cut.len(), cut.concat() == letters, cut.iter().map(|part| part.chars().count()).max()), (5, true, Some(UNBROKEN)));
        // A space within reach is where the cut falls, and a line short enough is left alone.
        let spaced = format!("{} {}", "a".repeat(UNBROKEN + 100), "b".repeat(100));
        assert_eq!(unbroken(&spaced), ["a".repeat(UNBROKEN + 100), "b".repeat(100)]);
        assert_eq!(unbroken("short line"), ["short line"]);
        // After a sentence, and as one line of a block (a code block, a plain-text page).
        assert!(sentences(&format!("A sentence. {letters}")).iter().all(|part| part.chars().count() <= UNBROKEN));
        let (lines, starts) = chunks(vec!["first line".into(), letters.clone(), "last line".into()]);
        assert_eq!((lines.len(), starts.len(), lines.concat() == format!("first line{letters}last line")), (7, 7, true));
        assert!(lines.iter().all(|line| line.chars().count() <= UNBROKEN));
        // Each such line is a few hundred tokens, as is a run of spaces, so a budget holds a few of them.
        assert_eq!((tokens(&cut[0]), tokens(&" ".repeat(UNBROKEN))), (UNBROKEN / 8, UNBROKEN / 8));
        assert_eq!(tokens("word"), 2, "a word still rounds up from a little over one");
    }

    #[test]
    fn the_token_estimate_tracks_the_recorded_counts() {
        // Lines as the recordings have them: prose runs near 38 tokens here, and the links near 50.
        let prose = "L3: \"Pride and Prejudice\" by Jane Austen is a novel published in 1813. It follows Elizabeth Bennet, who must learn to see beyond hasty judgments and superficial appearances.\n";
        let links = "L321:       * 【302†11.6.1】.  【303†WWW-Authenticate】\nL322: \nL323:       * 【304†11.6.2】.  【305†Authorization】\n";
        assert!((34..=44).contains(&tokens(prose)), "{}", tokens(prose));
        assert!((40..=60).contains(&tokens(links)), "{}", tokens(links));
    }
}
