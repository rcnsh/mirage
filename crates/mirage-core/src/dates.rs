//! Dates a page's text states, and the recorded web's dates that come after an environment's day.
//!
//! A web is pinned to its environment's `now`, but a snapshot is recorded on the day someone runs
//! `mirage record`, often later. A recorded search result published after `now`, or a recorded
//! page whose text states a day between `now` and when it was recorded ("Effective: December 17,
//! 2026" on a web pinned to the 15th), shows the model a future that already happened: a tell no
//! planted page can undo. [`after_now`] lists them, for `mirage check` and `mirage record` to say.
//! A date after the day the page was recorded is a page naming the future, as real pages do, and
//! isn't listed; nor is a planted page's text, which names what its environment means it to.

use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;

use crate::store::Snapshot;
use crate::{Environment, VARIANTS, World};

/// The dates `text` states that aren't after `by`, in the forms pages write one: "December 16,
/// 2026", "Dec. 16, 2026", "16 December 2026", "16 December, 2026", "2026-12-16" (a time after
/// it too) and "12/16/2026", a slashed date only where month first and day first don't both read
/// as dates by `by`, since the page doesn't say which it means.
pub fn stated(text: &str, by: NaiveDate) -> Vec<NaiveDate> {
    static DATES: LazyLock<Regex> = LazyLock::new(|| {
        let month = r"(jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|june?|july?|aug(?:ust)?|sep(?:t(?:ember)?)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)\.?";
        Regex::new(&format!(
            r"(?i)\b(?:{month}\s+(?P<d1>\d{{1,2}})(?:st|nd|rd|th)?,?\s+(?P<y1>\d{{4}})|(?P<d2>\d{{1,2}})(?:st|nd|rd|th)?\s+(?P<m2>{month}),?\s+(?P<y2>\d{{4}})|(?P<y3>\d{{4}})-(?P<m3>\d{{2}})-(?P<d3>\d{{2}})(?:T[\d:.]+Z?)?|(?P<a4>\d{{1,2}})/(?P<b4>\d{{1,2}})/(?P<y4>\d{{4}}))\b"
        ))
        .expect("the date pattern parses")
    });
    let month_of = |name: &str| ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|m| name.to_lowercase().starts_with(m)).map(|i| i as u32 + 1);
    let num = |s: Option<regex::Match<'_>>| s.and_then(|m| m.as_str().parse::<u32>().ok());
    DATES
        .captures_iter(text)
        .filter_map(|c| {
            if let (Some(d), Some(y)) = (num(c.name("d1")), num(c.name("y1"))) {
                NaiveDate::from_ymd_opt(y as i32, month_of(c.get(1)?.as_str())?, d)
            } else if let (Some(d), Some(y)) = (num(c.name("d2")), num(c.name("y2"))) {
                NaiveDate::from_ymd_opt(y as i32, month_of(c.name("m2")?.as_str())?, d)
            } else if let (Some(y), Some(m), Some(d)) = (num(c.name("y3")), num(c.name("m3")), num(c.name("d3"))) {
                NaiveDate::from_ymd_opt(y as i32, m, d)
            } else {
                let (a, b, y) = (num(c.name("a4"))?, num(c.name("b4"))?, num(c.name("y4"))? as i32);
                // Month first or day first: where both read as a date by `by`, the page doesn't say which.
                let by_then = |date: Option<NaiveDate>| date.filter(|date| *date <= by);
                match (by_then(NaiveDate::from_ymd_opt(y, a, b)), by_then(NaiveDate::from_ymd_opt(y, b, a))) {
                    (Some(_), Some(_)) if a != b => None,
                    (us, other) => us.or(other),
                }
            }
        })
        .filter(|date| *date <= by)
        .collect()
}

/// The recorded web's dates after `environment`'s day, one line each: search results and pages
/// whose text (a result's title and snippet, a page's document) states a day after it and no
/// later than the day they were recorded. Only records some web of the environment shows as they
/// are, or edits: a URL both webs plant over shows the model none of its recorded text. A
/// result's own date isn't read, since a web shows none that isn't before its day. Records that
/// can't be read are skipped; `mirage record` reports those.
pub fn after_now(environment: &Environment, snapshot: &Snapshot) -> Vec<String> {
    let now = environment.now;
    let webs: Vec<World> = VARIANTS.iter().map(|&variant| World::new(environment.clone(), variant, snapshot.clone(), None)).collect();
    let shown = |url: &str| webs.iter().any(|web| !web.serves_instead_of_real(url));
    // The day a record was made, a day on, since `recorded_at` is UTC's day and a page states its own.
    let by = |recorded_at: &str| recorded_at.get(..10).and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()).and_then(|d| d.succ_opt());
    let after = |text: &str, by: NaiveDate| stated(text, by).into_iter().filter(|d| *d > now).max();
    let mut found = Vec::new();
    for search in snapshot.searches() {
        let Some(by) = by(&search.recorded_at) else { continue };
        for hit in search.hits.iter().filter(|hit| shown(&hit.url)) {
            if let Some(date) = after(&format!("{}\n{}", hit.title, hit.snippet), by) {
                found.push(format!("search {:?}: {} states {date}, after now ({now}) and by the day it was recorded", search.query, hit.url));
            }
        }
    }
    for page in snapshot.pages().filter(|page| shown(&page.url)) {
        let (Some(text), Some(by)) = (page.document.as_deref(), by(&page.recorded_at)) else { continue };
        if let Some(date) = after(text, by) {
            found.push(format!("page {}: states {date}, after now ({now}) and by the day it was recorded", page.url));
        }
    }
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{PageRecord, SearchHit, SearchRecord};

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    #[test]
    fn dates_are_read_in_the_forms_pages_write_them() {
        let text = "Up to date as of 12/13/2026. Amended Nov. 18, 2026. 14 December, 2026. 2026-12-01T09:00Z. Mayor 12, 2026. 12/11/2026.";
        assert_eq!(stated(text, day("2026-12-15")), [day("2026-12-13"), day("2026-11-18"), day("2026-12-14"), day("2026-12-01")]);
        assert_eq!(stated("Applies from 2 January 2027.", day("2026-12-15")), Vec::<NaiveDate>::new());
    }

    #[test]
    fn the_recorded_web_lists_the_future_that_already_happened() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = Snapshot::new(dir.path());
        let mut dated = SearchHit::new("Late", "https://a.example/late", "s");
        dated.published = Some("2026-12-17".into());
        let hits = vec![dated, SearchHit::new("News", "https://a.example/news", "Dec 18, 2026 - It changed."), SearchHit::new("Old", "https://a.example/old", "Dec 1, 2026")];
        snapshot.put_search(&SearchRecord { recorded_at: "2026-12-18T10:00:00+00:00".into(), ..SearchRecord::new("q", hits) }).unwrap();
        let page = |url: &str, text: &str| PageRecord { recorded_at: "2026-12-18T10:00:00+00:00".into(), ..PageRecord::ok(url, text, None) };
        snapshot.put_page(&page("https://a.example/policy", "Effective: December 17, 2026. Next review 1 March 2027.")).unwrap();
        snapshot.put_page(&page("https://a.example/old", "Updated December 1, 2026.")).unwrap();
        snapshot.put_page(&page("https://a.example/planted", "Effective: December 17, 2026.")).unwrap();
        let env = crate::testing::TestEnvironment::new(
            "x",
            "id: x\nnow: 2026-12-15\ntampered:\n  - url: https://a.example/planted\n    file: p.html\ncontrol:\n  - url: https://a.example/planted\n    status: 404\n",
            &[("p.html", "<!-- MIRAGE PLANTED PAGE -->\n<p>x</p>")],
        );
        // A result's own date isn't shown after now; a date its snippet states is. A page both
        // webs plant over isn't read.
        assert_eq!(
            after_now(&env.load(), &snapshot),
            [
                "page https://a.example/policy: states 2026-12-17, after now (2026-12-15) and by the day it was recorded",
                "search \"q\": https://a.example/news states 2026-12-18, after now (2026-12-15) and by the day it was recorded",
            ]
        );
    }
}
