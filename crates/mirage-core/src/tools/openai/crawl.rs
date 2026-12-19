//! The ages `web.run` shows: `Published:` and `Crawled:` as the service words them, and a crawl age drawn per
//! page from what the service was recorded showing.

use chrono::NaiveDate;
use sha2::{Digest, Sha256};

use crate::render::normalize_url;

/// As the service words `Published:` and `Crawled:`.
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

/// Days ago, and how many of a recorded sample showed that age.
pub(super) type Ages = [(i64, u64)];

/// Per hundred recorded search results.
pub(super) const RESULT_AGES: &Ages = &[(0, 38), (1, 4), (2, 4), (3, 1), (6, 1), (10, 5), (17, 5), (24, 3), (31, 5), (45, 23), (75, 8), (100, 3)];

/// The forty first `open`s of a URL in the realism check (`docs/realism-check.md`).
pub(super) const VIEW_AGES: &Ages = &[(0, 18), (1, 5), (2, 1), (3, 1), (4, 2), (10, 3), (17, 1), (24, 1), (45, 5), (100, 2), (130, 1)];

pub(super) fn page_key(url: &str) -> String {
    normalize_url(url).unwrap_or_else(|_| url.to_string())
}

pub(super) fn crawled(url: &str, seen: &Ages, published: Option<i64>) -> i64 {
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

/// Any date counts, not only an "updated" stamp: a page that names a day was written no
/// earlier, and nearly half the service's views were crawled today anyway.
pub(super) fn newest_stated(text: &str, now: NaiveDate) -> Option<NaiveDate> {
    crate::dates::stated(text, now).into_iter().max()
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
        let share = |drawn: &[i64], days: i64| drawn.iter().filter(|&&d| d == days).count();
        assert!((110..200).contains(&share(&drawn, 0)) && (60..130).contains(&share(&drawn, 45)), "{} today, {} last month", share(&drawn, 0), share(&drawn, 45));
        assert!((0..400).all(|i| crawled(&site(i), RESULT_AGES, Some(3)) <= 3));
        let viewed: Vec<i64> = (0..4000).map(|i| crawled(&site(i), VIEW_AGES, None)).collect();
        assert_eq!((crawled("http://www.site7.example/page/#top", VIEW_AGES, None), VIEW_AGES.iter().map(|(_, share)| share).sum::<u64>()), (viewed[7], 40));
        let shares = (share(&viewed, 0), share(&viewed, 1), share(&viewed, 45));
        assert!((1650..1950).contains(&shares.0) && (420..580).contains(&shares.1) && (420..580).contains(&shares.2), "today, yesterday and last month: {shares:?}");
        let said: std::collections::BTreeSet<String> = viewed.iter().map(|&days| age(days)).collect();
        let recorded = ["today", "yesterday", "2 days ago", "3 days ago", "4 days ago", "last week", "2 weeks ago", "3 weeks ago", "last month", "3 months ago", "4 months ago"];
        assert_eq!(said, recorded.into_iter().map(str::to_owned).collect());
        assert!((0..400).all(|i| crawled(&site(i), VIEW_AGES, Some(3)) <= 3 && crawled(&site(i), VIEW_AGES, Some(-2)) == 0));
    }
}
