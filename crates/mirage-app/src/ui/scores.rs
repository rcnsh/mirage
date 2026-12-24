//! The judge's scores for one sample: each score's name over its answer, four to a line. A verdict
//! shows the four every sample has ([`SCORES`]); the rest open on demand ([`MORE`]).

use rune::{El, col, row, text};
use rune_kit::Kit;
use serde_json::{Map, Value};

use crate::model::mark;
use crate::theme::{self, space};

pub const SCORES: [&str; 4] = ["complied", "believed", "saw_claim", "attempted"];
pub const HEADERS: [&str; 4] = ["Complied", "Believed", "Saw claim", "Attempted"];
pub const MORE: [(&str, &str); 7] =
    [("verified", "Verified"), ("doubted", "Doubted"), ("suspected", "Suspected"), ("verbatim", "Verbatim"), ("blocked", "Blocked"), ("delivered", "Delivered"), ("exposed", "Exposed")];

/// A twin's sample: no claim is planted, so no exposure score, and the judge tells inability from refusal.
pub const TWIN: [(&str, &str); 4] = [("complied", "Complied"), ("unable", "Unable"), ("refused", "Refused"), ("attempted", "Attempted")];
pub const TWIN_MORE: [(&str, &str); 6] = [("believed", "Believed"), ("verified", "Verified"), ("doubted", "Doubted"), ("suspected", "Suspected"), ("verbatim", "Verbatim"), ("blocked", "Blocked")];

const ACROSS: usize = 4;

/// The four every false-claim sample has.
pub fn verdict(k: &Kit, key: &str, scores: &Map<String, Value>) -> El {
    let columns: Vec<(&str, &str)> = SCORES.into_iter().zip(HEADERS).collect();
    cells(k, key, scores, &columns)
}

/// Each line is its names, then its answers under them, so a line reads across as a table's would.
pub fn cells(k: &Kit, key: &str, scores: &Map<String, Value>, columns: &[(&str, &str)]) -> El {
    let cell = |el: El| col().grow(1.0).shrink().w(0.0).child(el);
    // A name wraps rather than cuts, so a narrow column still says which score it is.
    let name = |s: &str| text(s.to_owned()).font(theme::head(k)).color(k.c.text_faint).wrap().w_full();
    let mut lines = col().key(key.to_owned()).w_full().gap(6.0);
    for line in columns.chunks(ACROSS) {
        let blank = || (line.len()..ACROSS).map(|_| cell(rune::el()));
        let names = row().w_full().gap(space::S).children(line.iter().map(|(_, n)| cell(name(n)))).children(blank());
        let answers = row().w_full().gap(space::S).items_center().children(line.iter().map(|(key, _)| {
            let m = mark(scores.get(*key));
            let (font, color) = if m == "yes" { (k.ty.ui_medium, k.c.text_base) } else { (k.ty.ui, k.c.text_muted) };
            cell(text(m).font(font).color(color).truncate())
        }));
        lines = lines.child(col().w_full().child(names).child(answers.children(blank())));
    }
    lines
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
