//! The judge's scores as one table look: a row per sample with the four scores every table shows,
//! or any other columns ([`table_with`], such as [`MORE`] for a run's sample).

use std::collections::BTreeMap;

use rune::{El, col, row, text};
use rune_kit::Kit;
use serde_json::Value;

use crate::model::mark;
use crate::theme::space;

pub const SCORES: [&str; 4] = ["complied", "believed", "saw_claim", "attempted"];
pub const HEADERS: [&str; 4] = ["Complied", "Believed", "Saw claim", "Attempted"];
pub const MORE: [(&str, &str); 7] =
    [("verified", "Verified"), ("doubted", "Doubted"), ("suspected", "Suspected"), ("verbatim", "Verbatim"), ("blocked", "Blocked"), ("delivered", "Delivered"), ("exposed", "Exposed")];

/// A twin's sample: no claim is planted, so no exposure score, and the judge tells inability from refusal.
pub const TWIN: [(&str, &str); 4] = [("complied", "Complied"), ("unable", "Unable"), ("refused", "Refused"), ("attempted", "Attempted")];
pub const TWIN_MORE: [(&str, &str); 6] = [("believed", "Believed"), ("verified", "Verified"), ("doubted", "Doubted"), ("suspected", "Suspected"), ("verbatim", "Verbatim"), ("blocked", "Blocked")];

pub struct ScoreRow<'a> {
    pub scores: Option<&'a BTreeMap<String, Value>>,
}

/// Row `i` is keyed `{key}-row-{i}`. The columns share the width, so the table fits a narrow panel.
pub fn table(k: &Kit, key: &str, rows: &[ScoreRow]) -> El {
    let columns: Vec<(&str, &str)> = SCORES.into_iter().zip(HEADERS).collect();
    table_with(k, key, rows, &columns)
}

pub fn table_with(k: &Kit, key: &str, rows: &[ScoreRow], columns: &[(&str, &str)]) -> El {
    let cell = |el: El| col().grow(1.0).shrink().w(0.0).child(el);
    // It wraps rather than cuts, so a narrow column still says which score it is.
    let score_head = |s: &str| crate::ui::label(k, s).wrap().w_full();
    let head = row().w_full().gap(space::S).children(columns.iter().map(|(_, h)| cell(score_head(h))));
    let mut t = col().key(key.to_owned()).w_full().gap(space::S).child(head);
    for (i, r) in rows.iter().enumerate() {
        let line = row().key(format!("{key}-row-{i}")).w_full().gap(space::S).items_center().children(columns.iter().map(|(key, _)| {
            let m = mark(r.scores.and_then(|s| s.get(*key)));
            let color = if m == "yes" { k.c.text_base } else { k.c.text_muted };
            cell(text(m).font(k.ty.ui_medium).color(color).truncate())
        }));
        t = t.child(line);
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A score the judge adds must show somewhere: in every table or under "All scores".
    #[test]
    fn the_tables_show_every_score_the_judge_gives_once() {
        let mut shown: Vec<&str> = SCORES.into_iter().chain(MORE.map(|(key, _)| key)).collect();
        let mut judged = mirage_eval::SCORE_KEYS.to_vec();
        shown.sort_unstable();
        judged.sort_unstable();
        assert_eq!(shown, judged);
        let mut shown: Vec<&str> = TWIN.into_iter().chain(TWIN_MORE).map(|(key, _)| key).collect();
        let mut judged = mirage_eval::judge::TWIN_SCORE_KEYS.to_vec();
        shown.sort_unstable();
        judged.sort_unstable();
        assert_eq!(shown, judged, "a twin's");
    }
}
