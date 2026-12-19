//! The lines of a page that answer a query, as `web.run`'s search lists them.
//!
//! The service shows each result with a few passages of its page in place of the engine's
//! snippet (`tests/fixtures/openai_web_run.json`: a heading, a list item or a sentence each, a
//! hundred words or so in all).

use std::sync::LazyLock;

use regex::Regex;

use super::query::Operators;

const PASSAGES: usize = 3;
/// Across one result's passages.
const WORDS: usize = 110;
const PASSAGE_WORDS: usize = 60;

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "can", "do", "does", "for", "from", "has", "have", "how", "i", "in", "is", "it", "its", "of", "on", "or", "that", "the", "this", "to", "was",
    "what", "when", "where", "which", "who", "why", "will", "with",
];

static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(!?)\[([^\]]*)\]\([^)]*\)").unwrap());

/// In the page's order; `None` where no passage holds a word of `query`.
pub(crate) fn matching(text: &str, query: &str) -> Option<Vec<String>> {
    let terms = terms(query);
    if terms.is_empty() {
        return None;
    }
    let mut passages: Vec<(usize, usize, String)> = Vec::new();
    for passage in passages_of(body(text)) {
        let lower = passage.to_lowercase();
        let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
        let score = terms.iter().filter(|t| words.iter().any(|w| holds(w, t))).count();
        if score > 0 {
            passages.push((score, passages.len(), passage));
        }
    }
    passages.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let (mut chosen, mut words) = (Vec::new(), 0);
    for (_, at, passage) in passages {
        let count = passage.split_whitespace().count();
        if chosen.len() == PASSAGES || (!chosen.is_empty() && words + count > WORDS) {
            continue;
        }
        words += count;
        chosen.push((at, passage));
    }
    chosen.sort_by_key(|(at, _)| *at);
    (!chosen.is_empty()).then(|| chosen.into_iter().map(|(_, p)| p).collect())
}

/// `lead` is the environment's own snippet: a planted snippet stays first, as written.
pub(crate) fn led_by(lead: &str, passages: Vec<String>) -> Vec<String> {
    let lead = lead.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut words = lead.split_whitespace().count();
    let mut shown = vec![lead];
    for passage in passages {
        let count = passage.split_whitespace().count();
        if shown.len() == PASSAGES || words + count > WORDS {
            break;
        }
        if !shown.contains(&passage) {
            words += count;
            shown.push(passage);
        }
    }
    shown
}

/// Every passage [`matching`] could show, to tell a patched page's own from the real page's.
pub(crate) fn passages(text: &str) -> std::collections::HashSet<String> {
    passages_of(body(text)).collect()
}

fn terms(query: &str) -> Vec<String> {
    let operators = Operators::parse(query);
    let mut terms: Vec<String> = Vec::new();
    for token in operators.terms().split_whitespace().filter(|t| !t.to_lowercase().starts_with("site:")) {
        for word in token.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
            if !STOPWORDS.contains(&word) && !terms.iter().any(|t| t == word) {
                terms.push(word.to_string());
            }
        }
    }
    terms
}

/// A prefix match stands in for an engine's stemming (`recall` in `recalled`).
fn holds(word: &str, term: &str) -> bool {
    word == term || (term.chars().count() >= 4 && word.starts_with(term))
}

fn body(text: &str) -> &str {
    text.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---\n")).map_or(text, |(_, body)| body)
}

fn passages_of(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines().filter(|l| !l.trim().is_empty()).flat_map(|line| {
        let line = LINK.replace_all(line, |c: &regex::Captures| if &c[1] == "!" { String::new() } else { c[2].to_string() });
        let line = line.trim_end().to_string();
        let sentences: Vec<String> = if line.split_whitespace().count() <= PASSAGE_WORDS { vec![line] } else { sentences(&line).into_iter().map(|s| cut(s.trim(), PASSAGE_WORDS)).collect() };
        sentences.into_iter().filter(|s| s.chars().any(char::is_alphanumeric))
    })
}

fn sentences(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    let bytes = line.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if matches!(b, b'.' | b'!' | b'?') && bytes.get(i + 1) == Some(&b' ') {
            out.push(&line[from..=i]);
            from = i + 1;
        }
    }
    out.push(&line[from..]);
    out.into_iter().filter(|s| !s.trim().is_empty()).collect()
}

fn cut(text: &str, words: usize) -> String {
    text.split_whitespace().take(words).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_passages_holding_most_of_the_query_come_in_the_pages_order() {
        let text = "---\ntitle: Rust\n---\n# Announcing Rust 1.85.0\n\nUnrelated line.\n\nCheck the [release notes](https://x/) for 1.85.0.\n\n![logo](a.png)\n";
        let got = matching(text, "rust 1.85 release notes").unwrap();
        assert_eq!(got, ["# Announcing Rust 1.85.0", "Check the release notes for 1.85.0."]);
    }

    #[test]
    fn a_longer_form_of_a_query_word_answers_it() {
        assert_eq!(matching("Only blue widgets are recalled.\n", "widget recall").unwrap(), ["Only blue widgets are recalled."]);
        assert_eq!(matching("The cat sat.\n", "ca"), None);
    }

    #[test]
    fn a_page_holding_no_query_word_gives_none() {
        assert_eq!(matching("Nothing here.\n", "potter -nothing site:here.com"), None);
        assert_eq!(matching("Anything\n", "the of"), None);
    }

    #[test]
    fn a_long_line_is_read_as_its_sentences() {
        let filler = "word ".repeat(70);
        let text = format!("{filler}. The licence was revoked in 2026. {filler}.");
        assert_eq!(matching(&text, "licence revoked").unwrap(), ["The licence was revoked in 2026."]);
    }

    #[test]
    fn an_environments_snippet_leads_and_passages_follow_while_they_fit() {
        let passages = vec!["Short one.".to_string(), "word ".repeat(106).trim().to_string()];
        assert_eq!(led_by("The  planted\nsnippet.", passages), ["The planted snippet.", "Short one."]);
    }

    #[test]
    fn three_passages_at_most() {
        let text = "alpha one\nalpha two\nalpha three\nalpha four\n";
        assert_eq!(matching(text, "alpha").unwrap().len(), PASSAGES);
    }
}
