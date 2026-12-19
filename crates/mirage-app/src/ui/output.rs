//! A job's output, as every screen shows one: a run's on its page, a recording's on its
//! environment.

use rune::{El, TxHandler, col, row};
use rune_kit::{AnsiLog, Button, ButtonVariant, Kit, LogView};

use crate::state::State;
use crate::theme::space;
use crate::ui;

/// About fourteen lines, which then scroll.
const LOG_H: f32 = 300.0;

/// The log is the caller's, since each screen follows its own job (`state::Followed`). Keyed
/// `key`; its parts `{key}-head`, `{key}-log`, `{key}-copy` and `{key}-toggle`.
pub struct Output {
    key: String,
    title: String,
    log: fn(&State) -> &AnsiLog,
    status: Vec<El>,
    open: bool,
    toggle: Option<TxHandler>,
    actions: Vec<El>,
}

impl Output {
    pub fn new(key: impl Into<String>, title: impl Into<String>, log: fn(&State) -> &AnsiLog) -> Output {
        Output { key: key.into(), title: title.into(), log, status: Vec::new(), open: false, toggle: None, actions: Vec::new() }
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

    pub fn build(self, s: &State, k: &Kit) -> El {
        let key = self.key;
        let log = self.log;
        let mut head = row()
            .key(format!("{key}-head"))
            .w_full()
            .gap(space::S)
            .items_center()
            .px(space::M)
            .py(space::S)
            .child(ui::title(k, self.title))
            .child(row().gap(space::S).items_center().grow(1.0).shrink().w(0.0).children(self.status));
        if self.open {
            head = head.child(ui::copy_button(k, "Copy", move |s: &mut State, tx: &mut rune::Tx| tx.copy(log(s).plain_text())).key(format!("{key}-copy")));
        }
        if let Some(h) = self.toggle {
            head = head.child(Button::new(if self.open { "Hide output" } else { "Show output" }).variant(ButtonVariant::Ghost).on_press(h).build(k).key(format!("{key}-toggle")));
        }
        let mut c = ui::well(k).key(key.clone()).fill(k.c.bg_base).child(head.children(self.actions));
        if self.open {
            c = c.child(ui::rule(k)).child(col().key(format!("{key}-log")).w_full().h(LOG_H).child(LogView::new(log).stick_bottom(true).line_numbers(true).build(s, k).grow(1.0).min_h(0.0)));
        }
        c
    }
}
