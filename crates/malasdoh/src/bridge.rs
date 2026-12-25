//! How background tasks talk to the UI thread.
//!
//! Tasks run on a tokio runtime and report back through one channel of
//! [`AppEvent`]s, which the UI drains every frame. Questions for the user
//! (host keys, passwords) travel the same way with a oneshot for the answer.

use std::sync::{Mutex, mpsc};

use malasdoh_core::profile::Profile;
use malasdoh_core::ssh::{HostKeyPrompt, KbdPrompt, Prompter, SecretAnswer, SecretPrompt};
use tokio::sync::oneshot;

use crate::identity::Who;

pub type SessionId = u64;

/// Events for the "Run on many hosts" window, which is not a session tab.
/// Session ids start at 1.
pub const MULTI_RUN: SessionId = 0;

pub enum Question {
    HostKey(HostKeyPrompt, oneshot::Sender<bool>),
    Secret(SecretPrompt, oneshot::Sender<Option<SecretAnswer>>),
    Keyboard(KbdPrompt, oneshot::Sender<Option<Vec<String>>>),
    /// The sudo password for `host`; `retry` after a wrong one. `note` says
    /// why a saved password was not used.
    Sudo {
        host: String,
        retry: bool,
        note: Option<String>,
        reply: oneshot::Sender<Option<SudoAnswer>>,
    },
}

/// The server a question comes from: what is typed goes to it.
#[derive(Debug, Clone, PartialEq)]
pub struct Asker {
    pub who: Who,
    /// It is only a jump host, on the way to the server of this name.
    pub on_the_way_to: Option<String>,
}

impl Asker {
    pub fn of(hop: &Profile, target: &Profile) -> Self {
        Self { who: Who::of(hop), on_the_way_to: (hop.id != target.id).then(|| target.display_name()) }
    }
}

/// A question, and the server it is from when known.
pub type Asked = (Question, Option<Asker>);

pub struct SudoAnswer {
    pub password: String,
    /// Save it in the system keychain once sudo accepts it.
    pub remember: bool,
}

pub struct AppEvent {
    pub session: SessionId,
    pub kind: EventKind,
}

pub enum EventKind {
    Status(String),
    Question(Question, Option<Asker>),
    Session(crate::session::SessionMsg),
    Multi(crate::multirun::MultiMsg),
    MultiEdit(crate::multiedit::EditMsg),
    /// For the compare windows; the session id is not used.
    Compare(crate::compare::CompareMsg),
    /// For the SSH keys window; the session id is not used.
    Keys(crate::keys_ui::KeysMsg),
    /// For the Teleport window; the session id is not used.
    Teleport(crate::teleport_ui::TeleportMsg),
    /// For Remote Desktop connections; the session id is not used.
    Rdp(crate::rdp_ui::RdpMsg),
}

#[derive(Clone)]
pub struct Events {
    tx: mpsc::Sender<AppEvent>,
    ctx: egui::Context,
}

impl Events {
    pub fn new(ctx: egui::Context) -> (Self, mpsc::Receiver<AppEvent>) {
        let (tx, rx) = mpsc::channel();
        (Self { tx, ctx }, rx)
    }

    pub fn send(&self, session: SessionId, kind: EventKind) {
        let _ = self.tx.send(AppEvent { session, kind });
        self.ctx.request_repaint();
    }

    pub fn session(&self, session: SessionId, msg: crate::session::SessionMsg) {
        self.send(session, EventKind::Session(msg));
    }

    pub fn repaint(&self) {
        self.ctx.request_repaint();
    }
}

/// The [`Prompter`] the core sees: every question becomes a dialog.
pub struct UiPrompter {
    events: Events,
    session: SessionId,
    asker: Mutex<Option<Asker>>,
}

impl UiPrompter {
    pub fn new(events: Events, session: SessionId) -> Self {
        Self { events, session, asker: Mutex::new(None) }
    }

    fn ask(&self, q: Question) {
        let asker = self.asker.lock().unwrap().clone();
        self.events.send(self.session, EventKind::Question(q, asker));
    }
}

impl Prompter for UiPrompter {
    async fn confirm_host_key(&self, prompt: HostKeyPrompt) -> bool {
        let (tx, rx) = oneshot::channel();
        self.ask(Question::HostKey(prompt, tx));
        rx.await.unwrap_or(false)
    }

    async fn ask_secret(&self, prompt: SecretPrompt) -> Option<SecretAnswer> {
        let (tx, rx) = oneshot::channel();
        self.ask(Question::Secret(prompt, tx));
        rx.await.ok().flatten()
    }

    async fn keyboard_interactive(&self, prompt: KbdPrompt) -> Option<Vec<String>> {
        let (tx, rx) = oneshot::channel();
        self.ask(Question::Keyboard(prompt, tx));
        rx.await.ok().flatten()
    }

    fn reaching(&self, hop: &Profile, target: &Profile) {
        *self.asker.lock().unwrap() = Some(Asker::of(hop, target));
    }

    fn status(&self, message: &str) {
        self.events.send(self.session, EventKind::Status(message.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A jump host's question must not look like the server's behind it: a
    /// password typed for the one would go to the other.
    #[test]
    fn a_question_names_the_server_that_asks() {
        let (events, rx) = Events::new(egui::Context::default());
        let p = UiPrompter::new(events, 7);
        let bastion = Profile { name: "bastion".into(), host: "b".into(), ..Default::default() };
        let app = Profile { name: "app-1".into(), host: "a".into(), ..Default::default() };
        let asked = |hop| {
            p.reaching(hop, &app);
            let (tx, _rx) = oneshot::channel();
            p.ask(Question::Sudo { host: String::new(), retry: false, note: None, reply: tx });
            match rx.try_recv().unwrap().kind {
                EventKind::Question(_, asker) => asker.unwrap(),
                _ => unreachable!(),
            }
        };
        let a = asked(&bastion);
        assert_eq!((a.who.name.as_str(), a.on_the_way_to.as_deref()), ("bastion", Some("app-1")));
        let a = asked(&app);
        assert_eq!((a.who.name.as_str(), a.on_the_way_to), ("app-1", None));
    }
}
