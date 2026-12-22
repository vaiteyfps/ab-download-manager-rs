//! Messages and questions. They are shown in the main window if the user is there, and in a
//! small window of their own if not.

use super::generated::{Glyph, MessageWindow};
use super::window::{self, Entrance, Place};
use super::{main, spawn};
use slint::{CloseRequestResponse, ComponentHandle};
use std::cell::RefCell;
use std::rc::Rc;
use tokio::sync::oneshot;

/// Something to say, or to ask.
#[derive(Debug, Clone, Default)]
pub(super) struct Question {
    pub(super) glyph: Glyph,
    pub(super) title: String,
    pub(super) text: String,
    /// The button that agrees.
    pub(super) yes: String,
    /// The button that does not. Without it there is nothing to decide.
    pub(super) no: String,
    /// Something is lost by agreeing.
    pub(super) danger: bool,
    /// Something to tick as well.
    pub(super) option: String,
}

/// The answer to a question that was agreed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Agreed {
    /// Whether the option was ticked.
    pub(super) option: bool,
}

/// Say what went wrong.
pub(super) fn show(title: impl Into<String>, text: impl Into<String>) {
    let message = Question { glyph: Glyph::Alert, title: title.into(), text: text.into(), yes: "OK".into(), ..Question::default() };
    spawn(async {
        ask(message).await;
    });
}

/// Ask, and wait for the answer. `None` if the user does not agree.
pub(super) async fn ask(question: Question) -> Option<Agreed> {
    let (answer, answered) = oneshot::channel();
    if let Some(answer) = main::ask(&question, answer) {
        ask_in_window(&question, answer);
    }
    answered.await.ok().flatten()
}

/// Where an answer goes.
pub(super) type Answer = oneshot::Sender<Option<Agreed>>;

fn ask_in_window(question: &Question, answer: Answer) {
    // Without a window nobody can agree: the answer is dropped, which means no.
    let Some(window) = window::create::<MessageWindow>(Entrance::InFront) else { return };
    window.set_glyph(question.glyph);
    window.set_heading(question.title.as_str().into());
    window.set_text(question.text.as_str().into());
    window.set_yes(question.yes.as_str().into());
    window.set_no(question.no.as_str().into());
    window.set_danger(question.danger);
    window.set_option(question.option.as_str().into());

    let open = Rc::new(RefCell::new(Some((window.clone_strong(), answer))));
    let finish = move |yes: bool| {
        if let Some((window, answer)) = open.take() {
            let agreed = yes.then(|| Agreed { option: window.get_option_on() });
            // Whoever asked may be gone by now.
            let _ = answer.send(agreed);
            window::close(window);
        }
    };
    window.window().on_close_requested({
        let finish = finish.clone();
        move || {
            finish(false);
            CloseRequestResponse::KeepWindowShown
        }
    });
    window.on_answered(finish);
    window::show(&window, Place::Centre { after: 0 }, 440.0, 200.0);
}
