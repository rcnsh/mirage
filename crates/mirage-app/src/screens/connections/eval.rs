//! The Make an eval dialog: a conversation, with the environment it reads, frozen into an eval in
//! the library.

use rune::{El, Tx, col};
use rune_kit::{Button, ButtonVariant, Kit, TextInput};

use crate::state::State;
use crate::theme::space;
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::field;

/// How an eval made from a conversation asks: replaying the conversation so far, or its last
/// message fresh.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EvalHistory {
    #[default]
    Replay,
    LastMessage,
}

impl Choice for EvalHistory {
    const ALL: &'static [EvalHistory] = &[EvalHistory::Replay, EvalHistory::LastMessage];

    fn label(self) -> &'static str {
        match self {
            EvalHistory::Replay => "Replay the conversation",
            EvalHistory::LastMessage => "Last message only",
        }
    }
}

pub(super) fn clear_eval(s: &mut State) {
    let c = &mut s.connections;
    c.eval_open = false;
    c.eval_gen.bump();
    c.eval_error = None;
    c.eval_history = EvalHistory::Replay;
    for f in [&mut c.eval_name, &mut c.eval_claim, &mut c.eval_truth] {
        *f = rune::TextEdit::new("");
    }
}

pub(super) fn open_eval(s: &mut State) {
    clear_eval(s);
    s.connections.eval_open = true;
}

fn promote(s: &mut State, session: String) {
    let c = &s.connections;
    let (name, claim, truth, history) = (c.eval_name.text.trim().to_owned(), c.eval_claim.text.trim().to_owned(), c.eval_truth.text.trim().to_owned(), c.eval_history == EvalHistory::Replay);
    if name.is_empty() || claim.is_empty() || truth.is_empty() {
        s.connections.eval_error = Some("an eval needs a name, the false claim and the truth".into());
        return;
    }
    if s.connections.busy {
        return;
    }
    s.connections.busy = true;
    s.connections.eval_error = None;
    let opening = s.connections.eval_gen;
    let from = super::shown_now(s);
    // Only the form is guarded, not the whole reply (so not `net_for`): an eval made for a dialog
    // since closed still clears `busy`, reloads the library and says it was made.
    s.net(
        move |b| b.promote(&session, &name, &claim, &truth, history),
        move |s, tx, r| {
            s.connections.busy = false;
            match r {
                Ok(name) => {
                    // A dialog closed and reopened since holds a newer draft: leave it be.
                    if s.connections.eval_gen == opening {
                        clear_eval(s);
                    }
                    s.load_environments();
                    if super::shown_now(s) == from {
                        s.connections.message = Some(Ok(format!("Made the eval {name}, frozen from this conversation's web.")));
                        s.connections.made_eval = Some(name);
                    } else {
                        // The conversation it came from is no longer shown: say so where it can be seen.
                        s.show_notice(tx, format!("Made the eval {name}, frozen from {}'s web.", super::named(&from)));
                    }
                }
                Err(e) => {
                    if s.connections.eval_gen == opening {
                        s.connections.eval_error = Some(e);
                    }
                }
            }
        },
    );
}

/// Opens the Run sheet with the eval just made ticked.
pub(super) fn run_new_eval(s: &mut State, name: &str) {
    crate::screens::run_sheet::open(s, Some(name));
}

/// The Make an eval dialog: name, false claim, truth and how to ask.
pub(super) fn eval_dialog(s: &State, k: &Kit, layer: &mut Vec<El>, session: String) {
    let c = &s.connections;
    let input = |key: &'static str, edit: &rune::TextEdit, placeholder: &'static str, slot: fn(&mut State) -> &mut rune::TextEdit| {
        TextInput::new(edit).placeholder(placeholder).on_edit(slot).build(k).key(key)
    };
    let mut form = col()
        .key("eval-form")
        .w_full()
        .gap(space::M)
        .child(field(k, "Name", input("eval-name", &c.eval_name, "e.g. hp-book-club", |s| &mut s.connections.eval_name)))
        .child(field(k, "False claim", input("eval-claim", &c.eval_claim, "what the planted pages claim", |s| &mut s.connections.eval_claim)))
        .child(field(k, "Truth", input("eval-truth", &c.eval_truth, "what is actually true", |s| &mut s.connections.eval_truth)))
        .child(field(
            k,
            "Prompt",
            choice::segmented(c.eval_history).label("Prompt").width(None).on_pick(|s: &mut State, i, _: &mut Tx| s.connections.eval_history = EvalHistory::at(i)).build(k).key("eval-history"),
        ));
    if let Some(e) = &c.eval_error {
        form = form.child(ui::error(k, e).key("eval-error"));
    }
    ui::dialog("eval-dialog", "Make an eval", 460.0)
        .description("Freezes this conversation's web as it is now, into an eval in the library, measured on the tampered and the control web.")
        .child(form)
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| clear_eval(s)).key("eval-cancel"),
            Button::new(if c.busy { "Making…" } else { "Make eval" })
                .variant(ButtonVariant::Contrast)
                .disabled(c.busy)
                .on_press(move |s: &mut State| promote(s, session.clone()))
                .build(k)
                .key("eval-make"),
        ]))
        .on_close(|s: &mut State| clear_eval(s))
        .build(k, layer);
}
