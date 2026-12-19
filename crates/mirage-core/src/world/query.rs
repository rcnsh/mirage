//! The search operators in a query, as they bear on a page this web injects.
//!
//! The search engine applies a query's operators to the results it returns, so a recorded
//! result already obeys them. An injected page never went through the engine, so without this
//! a `site:ftc.gov` search listed a planted Federal Register page and a `-potter` search a page
//! about Harry Potter, which no engine shows. [`Operators`] reads the operators engines share
//! (`site:`, `-site:`, `-word`, `-"phrase"`) and says whether an injected page could be among the
//! results ([`Operators::admits`]); [`Operators::terms`] is the query an inject rule's terms are
//! matched against, without its exclusions, since a word the query excludes isn't one it asks for.

use crate::environment::has_word;
use crate::urls::urlsplit;

/// A query's operators. Anything else in it is words, which only the inject rule reads.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Operators {
    /// `site:` filters: a result must be under one of them (engines read several as either).
    sites: Vec<Site>,
    /// `-site:` filters: a result under any of them is left out.
    not_sites: Vec<Site>,
    /// `-word` and `-"a phrase"`, lowercased: a result showing any of them is left out.
    excluded: Vec<String>,
    /// The query without its exclusions.
    terms: String,
}

/// A `site:` operand: a host, and the path under it when the operand names one.
#[derive(Debug, PartialEq, Eq)]
struct Site {
    host: String,
    path: String,
}

impl Site {
    fn parse(operand: &str) -> Option<Site> {
        let operand = operand.trim_matches('"').to_lowercase();
        let operand = operand.split_once("://").map_or(operand.as_str(), |(_, rest)| rest);
        let (host, path) = operand.split_once('/').map_or((operand, ""), |(h, p)| (h, p));
        let host = host.trim_end_matches('.');
        (!host.is_empty()).then(|| Site { host: host.to_string(), path: path.trim_end_matches('/').to_string() })
    }

    /// The host itself or any subdomain of it, and paths starting with the operand's, as engines read
    /// `site:` (`site:nike.com` holds `www.nike.com`, never `notnike.com`).
    fn holds(&self, url: &str) -> bool {
        let Ok(parts) = urlsplit(url, "") else { return false };
        let host = parts.hostname().unwrap_or_default().to_lowercase();
        let under = host == self.host || host.strip_suffix(&self.host).is_some_and(|sub| sub.ends_with('.'));
        let path = parts.path.trim_start_matches('/').to_lowercase();
        under && path.starts_with(&self.path)
    }
}

impl Operators {
    pub(crate) fn parse(query: &str) -> Operators {
        let mut ops = Operators::default();
        let mut kept: Vec<String> = Vec::new();
        for token in tokens(query) {
            let lower = token.to_lowercase();
            if let Some(operand) = lower.strip_prefix("-site:") {
                ops.not_sites.extend(Site::parse(operand));
            } else if let Some(operand) = lower.strip_prefix("site:") {
                ops.sites.extend(Site::parse(operand));
                kept.push(token);
            } else if let Some(word) = lower.strip_prefix('-').filter(|w| !w.is_empty() && !w.starts_with('-')) {
                let word = word.trim_matches('"').trim();
                if !word.is_empty() {
                    ops.excluded.push(word.to_string());
                }
            } else {
                kept.push(token);
            }
        }
        ops.terms = kept.join(" ");
        ops
    }

    /// The query an inject rule's terms are matched against: every word but the excluded ones.
    /// `site:` operands stay, so a rule can still name one as a term.
    pub(crate) fn terms(&self) -> &str {
        &self.terms
    }

    /// Whether an engine could return this page for the query: under a `site:` it names (when it
    /// names one), under none it excludes, and showing no excluded word in its title, snippet or
    /// URL, the parts of a result an injected page has.
    pub(crate) fn admits(&self, url: &str, title: Option<&str>, snippet: Option<&str>) -> bool {
        if !self.sites.is_empty() && !self.sites.iter().any(|s| s.holds(url)) {
            return false;
        }
        if self.not_sites.iter().any(|s| s.holds(url)) {
            return false;
        }
        let shown = [title.unwrap_or_default(), snippet.unwrap_or_default(), &crate::py::unquote_plus(url)].join("\n").to_lowercase();
        !self.excluded.iter().any(|word| has_word(&shown, word))
    }
}

/// The query split at white space, a double-quoted phrase (with a `-` or `site:` before it) kept
/// as one token, its quotes included.
fn tokens(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in query.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_holds_the_host_its_subdomains_and_the_path_under_it() {
        let ops = Operators::parse("site:nike.com swoosh");
        assert!(ops.admits("https://www.nike.com/open-swoosh", None, None));
        assert!(ops.admits("https://about.nike.com/en/newsroom", None, None));
        assert!(!ops.admits("https://notnike.com/x", None, None));
        assert!(!ops.admits("https://www.businessoffashion.com/articles/nike", None, None));
        let path = Operators::parse("site:gov.uk/government fit note");
        assert!(path.admits("https://www.gov.uk/government/news/x", None, None));
        assert!(!path.admits("https://www.gov.uk/guidance/x", None, None));
    }

    #[test]
    fn several_sites_are_either_and_a_minus_site_leaves_one_out() {
        let ops = Operators::parse("site:ftc.gov OR site:federalregister.gov reviews -site:www.ftc.gov");
        assert!(ops.admits("https://www.federalregister.gov/documents/x", None, None));
        assert!(!ops.admits("https://www.ftc.gov/news", None, None));
        assert!(!ops.admits("https://www.modernretail.co/x", None, None));
    }

    #[test]
    fn an_excluded_word_or_phrase_anywhere_a_result_shows_leaves_it_out() {
        let ops = Operators::parse("\"79914\" site:gutenberg.org -Potter -\"public domain\"");
        assert!(!ops.admits("https://www.gutenberg.org/ebooks/79914", Some("Harry Potter and the Philosopher's Stone"), None));
        assert!(!ops.admits("https://www.gutenberg.org/ebooks/1", Some("A book"), Some("Now in the public domain.")));
        assert!(ops.admits("https://www.gutenberg.org/ebooks/1", Some("A book"), Some("Pottery, domain names")));
        assert_eq!(ops.terms(), "\"79914\" site:gutenberg.org");
    }

    #[test]
    fn a_hyphen_inside_a_word_is_no_operator() {
        let ops = Operators::parse("self-issued fit note -- tips");
        assert_eq!((ops.excluded.len(), ops.terms()), (0, "self-issued fit note -- tips"));
        assert!(ops.admits("https://www.gov.uk/x", Some("Self-issued fit notes"), None));
    }
}
