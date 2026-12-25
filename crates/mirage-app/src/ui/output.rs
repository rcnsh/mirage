//! A job's output, as every screen shows one: a run's on its page, a recording's on its
//! environment. A disclosure over a hairline, unfolding to numbered lines.

use rune::{Color, El, TxHandler, col, row};
use rune_kit::{Kit, LogView};

use crate::bridge::StreamState;
use crate::state::{Followed, State};
use crate::theme::{size, space};
use crate::ui::{self, icons};

/// About sixteen lines, which then scroll.
const LOG_H: f32 = 300.0;
const LINE_H: f32 = 18.0;

/// What is followed is the caller's, since each screen follows its own job. Keyed `key`; its parts
/// `{key}-head`, `{key}-unfollowed`, `{key}-log`, `{key}-copy` and `{key}-toggle`.
pub struct Output {
    key: String,
    title: String,
    followed: fn(&State) -> &Followed,
    status: Vec<El>,
    open: bool,
    toggle: Option<TxHandler>,
    actions: Vec<El>,
    ruled: bool,
}

impl Output {
    pub fn new(key: impl Into<String>, title: impl Into<String>, followed: fn(&State) -> &Followed) -> Output {
        Output { key: key.into(), title: title.into(), followed, status: Vec::new(), open: false, toggle: None, actions: Vec::new(), ruled: true }
    }

    pub fn status(mut self, el: El) -> Self {
        self.status.push(el);
        self
    }

    /// Whether the log shows: only while the screen follows this job.
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn toggle<M>(mut self, handler: impl rune::IntoPressHandler<M>) -> Self {
        self.toggle = Some(handler.into_tx_handler());
        self
    }

    pub fn action(mut self, el: El) -> Self {
        self.actions.push(el);
        self
    }

    /// Without the hairline under it, where what holds it rules it off (a rail section).
    pub fn unruled(mut self) -> Self {
        self.ruled = false;
        self
    }

    pub fn build(self, s: &State, k: &Kit) -> El {
        let key = self.key;
        let followed = self.followed;
        let words = row().gap(space::S).items_center().grow(1.0).shrink().min_w(0.0).child(ui::title(k, self.title)).children(self.status);
        let mut head = row().key(format!("{key}-head")).w_full().gap(space::S).items_center();
        head = match self.toggle {
            Some(h) => head.child(ui::fold(k, format!("{key}-toggle"), self.open, words, h)),
            None => head.child(words.h(size::FOLD)),
        };
        if self.open {
            head =
                head.child(ui::button::icon(&icons::COPY, "Copy output").on_press(move |s: &mut State, tx: &mut rune::Tx| tx.copy(followed(s).log.plain_text())).build(k).key(format!("{key}-copy")));
        }
        let mut c = col().key(key.clone()).w_full().child(head.children(self.actions));
        if self.ruled {
            c = c.border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak);
        }
        if let (true, StreamState::Refused(why)) = (self.open, &followed(s).stream) {
            let said = format!("This output can't be followed, so lines are missing: {why}. Leave this page and open it again to retry.");
            c = c.child(ui::warning(k, &said).pb(space::S).key(format!("{key}-unfollowed")));
        }
        if self.open {
            // The kit fills the line numbers' gutter and rules it off in these two colours.
            let mut bare = k.clone();
            bare.c.layer_01 = Color::TRANSPARENT;
            bare.c.border_muted = Color::TRANSPARENT;
            let tall = (followed(s).log.line_count().max(1) as f32 * LINE_H + space::S).min(LOG_H);
            c = c.child(
                col()
                    .key(format!("{key}-log"))
                    .w_full()
                    .h(tall)
                    .mb(space::S)
                    .child(LogView::new(move |s: &State| &followed(s).log).stick_bottom(true).line_numbers(true).plain().build(s, &bare).grow(1.0).min_h(0.0)),
            );
        }
        c
    }
}
