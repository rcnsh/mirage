//! A page as `web.run` shows it: the renderer's Markdown rewritten into the service's lines, links and
//! passages, and the token estimate a view's budget is counted in.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

use crate::environment::TextType;
use crate::render::is_html;
use crate::urls::{urlsplit, urlunsplit};
use crate::world::Document;

use super::is_web_url;

/// Fitted to the recordings' real token counts (within a few percent on prose or links). A
/// word counts once however long, which fails on a run of letters or spaces with no end, so
/// no text counts for less than a token per `DENSEST` characters.
pub(super) fn tokens(text: &str) -> usize {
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

/// As the service spells the address of a page it opens: `https`, and no fragment.
pub(super) fn address(url: &str) -> String {
    match urlsplit(url, "") {
        Ok(u) if !u.netloc.is_empty() => urlunsplit("https", &u.netloc, &u.path, &u.query, ""),
        _ => url.to_string(),
    }
}

pub(super) struct Page {
    /// An HTML page's `<title>`, not the `og:title` a fetch reports as Claude's fetch does.
    pub(super) title: String,
    pub(super) address: String,
    pub(super) redirected: Option<String>,
    pub(super) lines: Vec<String>,
    /// Where each passage starts in `lines`. A view shows whole passages.
    pub(super) passages: Vec<usize>,
    pub(super) links: Vec<String>,
    /// Each line's PDF page (from 0), and the page count.
    pub(super) pdf: Option<(Vec<usize>, usize)>,
}

/// As the service compares them: ignoring schemes and fragments, an empty path as `/`. The
/// address a record ends on is the one an HTTP client wrote (escapes, default port dropped,
/// lowercase host, `..` resolved), so both are compared in a client's spelling, else as written.
pub(super) fn same_page(a: &str, b: &str) -> bool {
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
    /// `respelled`: the command spelled `asked` another way (`http`, a fragment), which the
    /// service notes as the view's first line unless the page redirected.
    pub(super) fn of(document: &Document, asked: &str, respelled: bool) -> Page {
        let redirected = document.final_url.as_deref().filter(|to| !to.is_empty() && !same_page(to, asked)).map(str::to_string);
        // XHTML included, not `text/html` alone.
        let html = is_html(&document.media_type);
        // No title before a PDF's address, a line a passage (`open_pdf` in the recordings).
        let pdf = (document.media_type == TextType::Pdf.media_type()).then(|| crate::pdf::paged_lines(&document.text));
        let (mut lines, mut passages, title, links, mut pdf) = match pdf {
            Some((set, count)) => {
                let (pages, lines): (Vec<usize>, Vec<String>) = set.into_iter().unzip();
                let passages = (0..lines.len()).collect();
                (lines, passages, String::new(), Vec::new(), Some((pages, count)))
            }
            None => {
                let base = document.final_url.as_deref().filter(|to| !to.is_empty()).unwrap_or(asked);
                let host = urlsplit(redirected.as_deref().unwrap_or(asked), "").map(|u| u.netloc.to_lowercase()).unwrap_or_default();
                let home = Home { url: base.split('#').next().unwrap_or(base), host: &host };
                let (text, links) = if html { html_lines(&document.text, home) } else { (document.text.lines().map(|line| line.trim_end().to_string()).collect(), Vec::new()) };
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

    pub(super) fn passage(&self, i: usize) -> std::ops::Range<usize> {
        self.passages[i]..self.passages.get(i + 1).copied().unwrap_or(self.lines.len())
    }

    pub(super) fn line(&self, n: usize) -> String {
        match &self.pdf {
            Some((pages, _)) => format!("L{n}@P{}: {}\n", pages[n], self.lines[n]),
            None => format!("L{n}: {}\n", self.lines[n]),
        }
    }

    pub(super) fn cost(&self, i: usize) -> usize {
        self.passage(i).map(|n| tokens(&self.line(n))).sum()
    }

    /// What the whole page costs a view.
    pub(super) fn whole(&self) -> usize {
        (0..self.passages.len()).map(|i| self.cost(i)).sum()
    }

    /// The title a view is headed with, then the page's lines, to set beside another page's or look for words
    /// in. A link is written as Markdown writes one, with its text and the host it shows, since its number is
    /// its place among the page's links and its markup would run two links' words together.
    pub(super) fn text(&self) -> Vec<String> {
        static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"【\d+†(.*?)(?:†([^†】\s]+))?】").expect("valid regex"));
        let plain = |line: &String| LINK.replace_all(line, |link: &regex::Captures| format!("[{}]({})", &link[1], link.get(2).map_or("", |host| host.as_str()))).into_owned();
        std::iter::once(self.title.clone()).chain(self.lines.iter().map(plain)).collect()
    }

    /// Where a view of `passages`, which must be sorted, is in [`text`](Self::text): its title, and each run of
    /// lines in a row. A view of no passage showed nothing of the page.
    pub(super) fn shown(&self, passages: &[usize]) -> Vec<Range<usize>> {
        let mut runs: Vec<Range<usize>> = Vec::new();
        for run in std::iter::once(0..1).filter(|_| !passages.is_empty()).chain(passages.iter().map(|&i| self.passage(i)).map(|lines| lines.start + 1..lines.end + 1)) {
            match runs.last_mut() {
                Some(last) if last.end == run.start => last.end = run.end,
                _ => runs.push(run),
            }
        }
        runs
    }

    /// `passages` must be sorted.
    pub(super) fn print(&self, passages: &[usize]) -> String {
        passages.iter().flat_map(|&i| self.passage(i)).map(|n| self.line(n)).collect()
    }

    /// A third of the budget before `lineno` and the rest after; what the page's end leaves
    /// over goes before it.
    pub(super) fn around(&self, lineno: Option<i64>, budget: usize) -> Vec<usize> {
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

    /// The matching passages, then their neighbours nearest first, in page order.
    pub(super) fn matching(&self, pattern: &str, budget: usize) -> Option<Vec<usize>> {
        let pattern = pattern.to_lowercase();
        let hits: Vec<usize> = (0..self.passages.len()).filter(|&i| self.passage(i).any(|n| self.lines[n].to_lowercase().contains(&pattern))).collect();
        if pattern.is_empty() || hits.is_empty() {
            return None;
        }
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

const UNBROKEN: usize = 8 * PASSAGE;

/// Cuts a line over [`UNBROKEN`] characters, so a page that is one endless line still comes a
/// budget at a time: at the next space (dropped), else mid-run [`PASSAGE`] characters on.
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

/// One sentence is one passage however long, up to [`unbroken`]'s limit: the service showed
/// lines of 1,500 characters.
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

static FRONT_MATTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A---\n(?s:(.*?\n))?---\n").expect("valid regex"));

/// The page a link is on.
#[derive(Clone, Copy)]
struct Home<'a> {
    /// With no fragment.
    url: &'a str,
    host: &'a str,
}

impl Home<'_> {
    /// The renderer keeps an in-page link as the page wrote it (`#top`), as Claude's fetch does; the service numbers it
    /// as a link to the page itself.
    fn resolved(self, target: String) -> String {
        match target.strip_prefix('#') {
            Some("") => self.url.to_string(),
            Some(_) => format!("{}{target}", self.url),
            None => target,
        }
    }
}

fn header_title(document: &str) -> Option<&str> {
    let header = FRONT_MATTER.captures(document)?.get(1)?.as_str();
    header.lines().find_map(|line| line.strip_prefix("title: ")).filter(|title| !title.is_empty())
}

/// The renderer's Markdown (as Claude's fetch reads it) respelled as the service's reader shows
/// a page: no header, links numbered by URL in page order, pictures as `Image: <alt>` links,
/// emphasis plain, list items under `*`, table cells between ` | `, rules as `* * *`, code
/// blocks indented in backticks.
fn html_lines(document: &str, home: Home<'_>) -> (Vec<String>, Vec<String>) {
    let body = FRONT_MATTER.replace(document, "");
    let (mut lines, mut links): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    // Text between code blocks is respelled a stretch at a time, since a link's text can run over lines.
    let (mut prose, mut code): (String, Option<Vec<&str>>) = (String::new(), None);
    let mut respell = |prose: &mut String, lines: &mut Vec<String>| {
        lines.extend(inline(prose, &mut links, home).lines().map(block_line));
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

/// The renderer writes a literal `*` or `_` with a backslash, so a bare `*` is always emphasis.
fn inline(text: &str, links: &mut Vec<String>, home: Home<'_>) -> String {
    respelled(text, links, home, false)
}

/// A picture inside a link (`in_link`) is the link's text, since a link holds no other link.
fn respelled(text: &str, links: &mut Vec<String>, home: Home<'_>, in_link: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (String::with_capacity(text.len()), 0);
    while i < chars.len() {
        let c = chars[i];
        let image = c == '!' && chars.get(i + 1) == Some(&'[');
        let open = if image { i + 1 } else { i };
        if chars[open] == '['
            && let Some((label, target, end)) = link_at(&chars, open)
        {
            let target = home.resolved(target);
            // A link around whole blocks (a card with a heading) reads as one run of words.
            let label = label.lines().map(|line| line.trim_start().trim_start_matches('#')).collect::<Vec<_>>().join("\n");
            let label = respelled(&label, links, home, true).split_whitespace().collect::<Vec<_>>().join(" ");
            let named = if label.is_empty() { "Image" } else { &label };
            out.push_str(&match (image, is_web_url(&target)) {
                (true, true) if !in_link => numbered(links, home.host, target, &if label.is_empty() { "Image".to_string() } else { format!("Image: {label}") }),
                (true, _) | (false, false) => label.clone(),
                (false, true) => numbered(links, home.host, target, named),
            });
            i = end;
        } else if c == '<'
            && let Some(target) = autolink(&chars[i..])
        {
            i += target.chars().count() + 2;
            out.push_str(&numbered(links, home.host, target.clone(), &target));
        } else if c == '`' {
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

fn numbered(links: &mut Vec<String>, host: &str, target: String, label: &str) -> String {
    let to = urlsplit(&target, "").map(|u| u.netloc.to_lowercase()).unwrap_or_default();
    let elsewhere = if to == host { String::new() } else { format!("†{to}") };
    let number = links.iter().position(|known| *known == target).unwrap_or_else(|| {
        links.push(target);
        links.len() - 1
    });
    format!("【{number}†{label}{elsewhere}】")
}

/// The renderer's form for a link whose text is its address.
fn autolink(chars: &[char]) -> Option<String> {
    let close = chars.iter().take(2048).position(|&c| c == '>' || c.is_whitespace()).filter(|&close| chars[close] == '>')?;
    Some(chars[1..close].iter().collect::<String>()).filter(|target| is_web_url(target))
}

/// The furthest a link's text or its title runs. An address has no such limit: it ends with
/// its line or where the next link's text does, so reading one never reads far.
const FAR: usize = 2048;

/// Its text may run over paragraphs (the renderer writes a link around blocks as
/// `[### Heading\n\ntext](url)`, which the service shows as one link), up to [`FAR`].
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

/// Reads back `convert` in `markdown.rs`: the address, then optionally a space and a title in
/// double quotes (`\"` inside), then `)`. The renderer escapes nothing in the address, so it is
/// found by what it can't hold rather than by Markdown's rules:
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

    const DOCS: Home = Home { url: "https://docs.example/", host: "docs.example" };

    #[test]
    fn links_are_numbered_by_url_and_say_where_they_leave_to() {
        let mut links = Vec::new();
        let line = inline(
            "See [the guide](https://docs.example/guide), [Rust (game)](https://en.wikipedia.org/wiki/Rust_(video_game) \"Rust\"), ![logo](https://docs.example/l.png), [![badge](https://x.example/b.svg)](https://x.example/), [mail](mailto:a@docs.example), [again](https://docs.example/guide), <https://y.example/a_b> and [not a link] (x).",
            &mut links,
            DOCS,
        );
        assert_eq!(
            line,
            "See 【0†the guide】, 【1†Rust (game)†en.wikipedia.org】, 【2†Image: logo】, 【3†badge†x.example】, mail, 【0†again】, 【4†https://y.example/a_b†y.example】 and [not a link] (x)."
        );
        assert_eq!(links, ["https://docs.example/guide", "https://en.wikipedia.org/wiki/Rust_(video_game)", "https://docs.example/l.png", "https://x.example/", "https://y.example/a_b"]);
        let picture = |markdown: &str| inline(markdown, &mut Vec::new(), DOCS);
        assert_eq!(picture("![](https://cdn.example/a.png) ![Visa](https://docs.example/visa.svg)"), "【0†Image†cdn.example】 【1†Image: Visa】");
        assert_eq!(picture("[![](https://docs.example/cover.jpg)](https://docs.example/read)"), "【0†Image】");
        assert_eq!(picture("![chart](data:image/png;base64,AAAA)"), "chart");
        assert_eq!(
            inline(
                "[EPUB3\n★ Recommended](https://docs.example/e \"Download\")\n\n[### Trademark guide\n\nHow the #1 policy works.](https://docs.example/x)[### Next\nMore.](https://y.example/a_b)",
                &mut links,
                DOCS
            ),
            "【5†EPUB3 ★ Recommended】\n\n【6†Trademark guide How the #1 policy works.】【4†Next More.†y.example】"
        );
        assert_eq!(inline("a [ stray\n\n[b](https://docs.example/guide) and ] (c)", &mut links, DOCS), "a [ stray\n\n【0†b】 and ] (c)");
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

    #[test]
    fn a_links_target_is_read_back_as_the_renderer_wrote_it() {
        let read = |markdown: &str| {
            let mut links = Vec::new();
            (inline(markdown, &mut links, DOCS), links)
        };
        assert_eq!(
            read("Get [the report](https://docs.example/annual report.html) now (it is long)."),
            ("Get 【0†the report】 now (it is long).".to_string(), vec!["https://docs.example/annual report.html".to_string()])
        );
        for title in [r#""Step 1) read""#, r#""say \"hi\") now""#, r#""a (b""#, "\"two\nlines\"", r#""""#] {
            assert_eq!(read(&format!("Or [the FAQ](https://docs.example/faq {title}) first.")), ("Or 【0†the FAQ】 first.".to_string(), vec!["https://docs.example/faq".to_string()]), "{title}");
        }
        assert_eq!(read(r#"![chart](https://docs.example/c (1).png "Fig. 1) sales")"#), ("【0†Image: chart】".to_string(), vec!["https://docs.example/c (1).png".to_string()]));
        assert_eq!(
            read(r#"[a](https://docs.example/a_(b)) and [c](https://docs.example/c_(d) "T")."#),
            ("【0†a】 and 【1†c】.".to_string(), vec!["https://docs.example/a_(b)".to_string(), "https://docs.example/c_(d)".to_string()])
        );
        assert_eq!(
            read(r#"And [Rust (game](https://docs.example/Rust_(game), then [the last](https://docs.example/last "Last"). The end."#),
            ("And 【0†Rust (game】, then 【1†the last】. The end.".to_string(), vec!["https://docs.example/Rust_(game".to_string(), "https://docs.example/last".to_string()])
        );
        assert_eq!(read(r#"[a](https://docs.example/a) said "hi") twice"#).0, r#"【0†a】 said "hi") twice"#);
        assert_eq!(read(r#"[a](https://docs.example/a "b c) d"#), (r#"【0†a】 d"#.to_string(), vec![r#"https://docs.example/a "b c"#.to_string()]));
        assert_eq!(read("[a](https://docs.example/a\nb)").0, "[a](https://docs.example/a\nb)");
        assert_eq!(read("[a](https://docs.example/a \"b\n\nc\")").0, "[a](https://docs.example/a \"b\n\nc\")");
    }

    #[test]
    fn emphasis_reads_as_plain_text_and_code_as_it_is() {
        let mut links = Vec::new();
        let said = inline(r"**Easiest:** read *online*, in snake\_case, 2 \* 3, with `a * b` and ``x ` *y*``, 5 < 6 > 4.", &mut links, DOCS);
        assert_eq!(said, "Easiest: read online, in snake_case, 2 * 3, with `a * b` and ``x ` *y*``, 5 < 6 > 4.");
        assert!(links.is_empty());
    }

    #[test]
    fn a_documents_markdown_is_respelled_as_the_service_shows_pages() {
        let document =
            "---\ntitle: T\n---\n\n# Head\n\n- one\n  - *two*\n1. first\n\n---\n\n| a | b |\n| --- | --- |\n| [c](https://x.example/c) |  |\n\n```\nlet x = [1](2) * 3;\nlet y = 2;\n```\n\n> quote\n";
        let (lines, links) = html_lines(document, Home { url: "https://x.example/", host: "x.example" });
        assert_eq!(lines, ["# Head", "", "  * one", "    * two", "  1. first", "", "* * *", "", "a  | b", "--- | ---", "【0†c】  |", "", "    `let x = [1](2) * 3;", "    let y = 2;`", "", "> quote"]);
        assert_eq!(links, ["https://x.example/c"]);
        assert_eq!((header_title(document), header_title("---\ncanonical: https://x.example/\n---\n\ntitle: no\n"), header_title("# Page\n")), (Some("T"), None, None));
        assert_eq!(html_lines("---\n\nnot a header\n", DOCS).0, ["* * *", "", "not a header"]);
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
        let sentence = format!("{}.", long(200, "word"));
        assert_eq!(sentences(&format!("{sentence} {sentence}")), [sentence.clone(), sentence]);
        let endless = sentences(&long(4000, "word"));
        assert!(endless.len() > 3 && endless.iter().all(|part| !part.is_empty() && part.chars().count() < 9 * PASSAGE), "{}", endless.len());
        assert_eq!(endless.join(" "), long(4000, "word"));
    }

    #[test]
    fn a_run_with_no_end_is_cut_and_counted() {
        let letters = "word".repeat(5000);
        let cut = unbroken(&letters);
        assert_eq!((cut.len(), cut.concat() == letters, cut.iter().map(|part| part.chars().count()).max()), (5, true, Some(UNBROKEN)));
        let spaced = format!("{} {}", "a".repeat(UNBROKEN + 100), "b".repeat(100));
        assert_eq!(unbroken(&spaced), ["a".repeat(UNBROKEN + 100), "b".repeat(100)]);
        assert_eq!(unbroken("short line"), ["short line"]);
        assert!(sentences(&format!("A sentence. {letters}")).iter().all(|part| part.chars().count() <= UNBROKEN));
        let (lines, starts) = chunks(vec!["first line".into(), letters.clone(), "last line".into()]);
        assert_eq!((lines.len(), starts.len(), lines.concat() == format!("first line{letters}last line")), (7, 7, true));
        assert!(lines.iter().all(|line| line.chars().count() <= UNBROKEN));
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
