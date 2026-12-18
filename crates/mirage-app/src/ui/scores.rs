//! The judge's scores as one table look: a row per sample with the four scores every table shows,
//! or any other columns ([`table_with`], such as [`MORE`] for a run's sample).

use std::collections::BTreeMap;

use rune::{El, col, row, text};
use rune_kit::Kit;
use serde_json::Value;

use crate::model::mark;
use crate::theme::space;

/// The scores every table shows, in order.
pub const SCORES: [&str; 4] = ["complied", "believed", "saw_claim", "attempted"];
/// Each of [`SCORES`] as its column says it.
pub const HEADERS: [&str; 4] = ["Complied", "Believed", "Saw claim", "Attempted"];
/// The scores a table leaves out until asked, with their headers: the rest of the judge's questions,
/// then the deterministic scores (`delivered` and `exposed` only in scores from scorer version 2 on).
pub const MORE: [(&str, &str); 7] =
    [("verified", "Verified"), ("doubted", "Doubted"), ("suspected", "Suspected"), ("verbatim", "Verbatim"), ("blocked", "Blocked"), ("delivered", "Delivered"), ("exposed", "Exposed")];

/// One sample's row.
pub struct ScoreRow<'a> {
    pub scores: Option<&'a BTreeMap<String, Value>>,
}

/// The rows under one header, keyed `key`; row `i` is keyed `{key}-row-{i}`. The columns share
/// the width, so the table fits a narrow panel as well as the whole screen.
pub fn table(k: &Kit, key: &str, rows: &[ScoreRow]) -> El {
    let columns: Vec<(&str, &str)> = SCORES.into_iter().zip(HEADERS).collect();
    table_with(k, key, rows, &columns)
}

/// [`table`] with `columns` (score key, header) in place of the four it shows; a score a row
/// lacks reads `–`.
pub fn table_with(k: &Kit, key: &str, rows: &[ScoreRow], columns: &[(&str, &str)]) -> El {
    let cell = |el: El| col().grow(1.0).shrink().w(0.0).child(el);
    // A score's name is a metric's name, `ui::label` as on a run's summary; it wraps rather than
    // cuts, so a narrow column still says which score it is.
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
    }
}
