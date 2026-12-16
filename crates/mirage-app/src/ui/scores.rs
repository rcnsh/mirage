//! The judge's scores as one table look: a row per sample, its web badge and the four scores
//! every table shows, or any other columns ([`table_with`], such as [`MORE`] for a run's sample).

use std::collections::BTreeMap;

use rune::{El, col, row, text};
use rune_kit::Kit;
use serde_json::Value;

use crate::model::mark;
use crate::ui;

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
    /// Names the row when there are several per web (a chat's fork); `None` on every row leaves
    /// the column out.
    pub label: Option<String>,
    /// The sample's web; `None` on every row leaves the column out (a panel that already says
    /// which web it is).
    pub web: Option<&'a str>,
    pub scores: Option<&'a BTreeMap<String, Value>>,
}

const LABEL_W: f32 = 80.0;
const WEB_W: f32 = 76.0;

/// The rows under one header, keyed `key`; row `i` is keyed `{key}-row-{i}`. Score columns
/// share what the label and web columns leave, so the table fits half a chat at the smallest
/// window as well as the whole screen.
pub fn table(k: &Kit, key: &str, rows: &[ScoreRow]) -> El {
    let columns: Vec<(&str, &str)> = SCORES.into_iter().zip(HEADERS).collect();
    table_with(k, key, rows, &columns)
}

/// [`table`] with `columns` (score key, header) in place of the four it shows; a score a row
/// lacks reads `–`.
pub fn table_with(k: &Kit, key: &str, rows: &[ScoreRow], columns: &[(&str, &str)]) -> El {
    let labelled = rows.iter().any(|r| r.label.is_some());
    let webbed = rows.iter().any(|r| r.web.is_some());
    let cell = |el: El| col().grow(1.0).shrink().w(0.0).child(el);
    let head_text = |s: &str| text(s.to_owned()).font(k.ty.text_small).color(k.c.text_muted).truncate();
    // A score's name wraps rather than cuts, so a narrow column still says which score it is.
    let score_head = |s: &str| text(s.to_owned()).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full();
    let mut head = row().w_full().gap(8.0);
    if labelled {
        head = head.child(head_text("Branch").w(LABEL_W));
    }
    if webbed {
        head = head.child(head_text("Web").w(WEB_W));
    }
    head = head.children(columns.iter().map(|(_, h)| cell(score_head(h))));
    let mut t = col().key(key.to_owned()).w_full().gap(6.0).child(head);
    for (i, r) in rows.iter().enumerate() {
        let mut line = row().key(format!("{key}-row-{i}")).w_full().gap(8.0).items_center();
        if labelled {
            line = line.child(ui::mono(k, r.label.clone().unwrap_or_default()).w(LABEL_W).truncate());
        }
        if webbed {
            line = line.child(col().w(WEB_W).child(ui::web_badge(k, r.web.unwrap_or("?"))));
        }
        line = line.children(columns.iter().map(|(key, _)| {
            let m = mark(r.scores.and_then(|s| s.get(*key)));
            let color = if m == "yes" { k.c.text_base } else { k.c.text_muted };
            cell(text(m).font(k.ty.ui_medium).color(color).truncate())
        }));
        t = t.child(line);
    }
    t
}
