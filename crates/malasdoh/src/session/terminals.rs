//! A connection's terminals: opening, ending, and those that last.

use super::*;

impl Session {
    /// A new terminal: a lasting one if the connection asks for them.
    pub fn open_terminal(&mut self, shared: &Shared, settings: &Settings) {
        if self.profile.lasting_terminals {
            self.open_lasting_terminal(None, shared, settings);
        } else {
            self.open_ordinary_terminal(shared, settings);
        }
    }

    /// A terminal that ends with the connection.
    pub fn open_ordinary_terminal(&mut self, shared: &Shared, settings: &Settings) {
        self.add_terminal(None, true, shared, settings);
    }

    /// A terminal whose shell runs in tmux (or screen) on the server, so
    /// what runs in it survives a dropped connection. `attach` names one
    /// that is already there; otherwise a new one is started. Where the
    /// server has neither, a new one is an ordinary terminal (said once).
    pub fn open_lasting_terminal(&mut self, attach: Option<String>, shared: &Shared, settings: &Settings) {
        match self.multiplexer {
            None => {
                self.queued_lasting.push(attach);
                self.check_multiplexer(shared);
            }
            Some(Multiplexer::Missing) => {
                if attach.is_none() {
                    self.add_terminal(None, true, shared, settings);
                }
            }
            Some(_) => {
                let fresh = attach.is_none();
                let name =
                    attach.unwrap_or_else(|| format!("malasdoh-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]));
                self.add_terminal(Some(name), fresh, shared, settings);
            }
        }
    }

    /// Terminals asked for and not open yet (waiting to know about tmux).
    pub fn terminals_coming(&self) -> usize {
        self.queued_lasting.len()
    }

    /// Ask the server whether it has tmux or screen, once.
    pub(super) fn check_multiplexer(&mut self, shared: &Shared) {
        if self.multiplexer_asked {
            return;
        }
        let Some(conn) = self.conn.clone() else { return };
        self.multiplexer_asked = true;
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            // A server that runs no commands (a restricted shell, some
            // appliances) gets ordinary terminals.
            let found = match conn.exec(MULTIPLEXER_CHECK, None).await {
                Ok(o) => match String::from_utf8_lossy(&o.stdout).trim() {
                    "tmux" => Multiplexer::Tmux,
                    "screen" => Multiplexer::Screen,
                    _ => Multiplexer::Missing,
                },
                Err(_) => Multiplexer::Missing,
            };
            events.session(id, SessionMsg::Multiplexer(found));
        });
    }

    /// `fresh`: a new shell (or new lasting session), where the folder hook
    /// and the startup command are typed; not when going back into one.
    pub(super) fn add_terminal(&mut self, lasting: Option<String>, fresh: bool, shared: &Shared, settings: &Settings) {
        let id = self.next();
        let dir = if fresh { self.start_dir.take() } else { None };
        let Some(tx) = self.start_shell(id, lasting.as_deref(), fresh, dir, shared) else { return };
        let mut term = Terminal::new(settings.terminal_font_size);
        term.take_focus = true;
        term.lasting = lasting.is_some();
        let number = (1..).find(|n| self.terms.iter().all(|t| t.number != *n)).unwrap_or(1);
        self.terms.push(TermPane { id, term, tx: Some(tx), lasting, ended: false, used: false, number, name: None });
        self.active = Some(Pane::Term(id));
    }

    /// Another shell in terminal `id`, below what the last one left.
    pub(super) fn shell_again(&mut self, id: u64, shared: &Shared) {
        let tx = self.start_shell(id, None, true, None, shared);
        let Some(t) = self.terms.iter_mut().find(|t| t.id == id) else { return };
        let (rows, cols) = t.term.size();
        if let Some(tx) = &tx {
            let _ = tx.send(ShellCmd::Resize(cols, rows));
        }
        t.tx = tx;
        t.term.go_on("a new shell");
    }

    /// Open a shell for terminal `id`, or go back into its lasting session.
    pub(super) fn start_shell(
        &self,
        id: u64,
        lasting: Option<&str>,
        fresh: bool,
        dir: Option<String>,
        shared: &Shared,
    ) -> Option<mpsc::UnboundedSender<ShellCmd>> {
        let conn = self.conn.clone()?;
        let (tx, mut rx) = mpsc::unbounded_channel();
        // Queued before the shell is open; the shell reads them as typed-ahead
        // input (in a new lasting terminal, the shell inside tmux does). The
        // folder hook goes first, so a startup command like `sudo -i` cannot
        // swallow it as a password. Going back into a lasting terminal, they
        // already ran there.
        if let Some(name) = lasting {
            let _ = tx.send(ShellCmd::Input(lasting_command(name).into_bytes()));
        }
        if fresh {
            if self.profile.follow_terminal {
                let _ = tx.send(ShellCmd::Input(FOLLOW_HOOK.as_bytes().to_vec()));
            }
            if let Some(dir) = dir {
                let _ = tx.send(ShellCmd::Input(format!(" cd {}\r", ssh::shell_quote(&dir)).into_bytes()));
            }
            let startup = self.profile.startup_command.trim();
            if !startup.is_empty() {
                let _ = tx.send(ShellCmd::Input(format!("{startup}\r").into_bytes()));
            }
        }
        let events = shared.events.clone();
        let session = self.id;
        shared.rt.spawn(async move {
            let repaint = events.clone();
            let ssh::Shell { input, events: mut shell } = match conn.open_shell(80, 24, Arc::new(move || repaint.repaint())).await {
                Ok(s) => s,
                Err(e) => {
                    events.session(session, SessionMsg::ShellFailed { term: id, error: format!("{e:#}") });
                    return;
                }
            };
            // Typed into it by a task of its own: a program that reads nothing
            // holds that up, and must not hold up what is read here. It ends
            // with this one.
            let input = Arc::new(input);
            let (typed, mut queue) = mpsc::unbounded_channel();
            let mut typing = tokio::task::JoinSet::new();
            let to = input.clone();
            typing.spawn(async move {
                while let Some(cmd) = queue.recv().await {
                    let _ = match cmd {
                        ShellCmd::Input(b) => to.send(&b).await,
                        ShellCmd::Resize(c, r) => to.resize(c as u32, r as u32).await,
                    };
                }
            });
            // What was read and waits for room, and since when.
            let room = Arc::new(tokio::sync::Semaphore::new(OUTPUT_WAITING));
            let mut waiting: Option<(Vec<u8>, tokio::time::Instant)> = None;
            // Nothing is drawn (a phone app in the background): do not hold
            // up the connection for that.
            let mut unwatched = false;
            loop {
                let size = waiting.as_ref().map_or(0, |(d, _)| d.len().min(OUTPUT_WAITING)) as u32;
                let until = waiting.as_ref().map(|(_, since)| {
                    if unwatched { *since } else { *since + std::time::Duration::from_secs(2) }
                });
                let output = |data, room| events.session(session, SessionMsg::ShellOutput { term: id, data, room });
                tokio::select! {
                    biased;
                    cmd = rx.recv() => match cmd {
                        Some(cmd) => { let _ = typed.send(cmd); }
                        None => {
                            // What was typed last still goes, if it is taken.
                            drop(typed);
                            let _ = tokio::time::timeout(std::time::Duration::from_secs(1), typing.join_next()).await;
                            input.close().await;
                            return;
                        }
                    },
                    permit = room.clone().acquire_many_owned(size), if waiting.is_some() => {
                        unwatched = false;
                        if let Some((data, _)) = waiting.take() {
                            output(data, permit.ok());
                        }
                    }
                    _ = tokio::time::sleep_until(until.unwrap_or_else(tokio::time::Instant::now)), if until.is_some() => {
                        unwatched = true;
                        if let Some((data, _)) = waiting.take() {
                            output(data, None);
                        }
                    }
                    ev = shell.recv(), if waiting.is_none() => match ev {
                        Some(ShellEvent::Output(data)) => waiting = Some((data, tokio::time::Instant::now())),
                        Some(ShellEvent::Exited(status)) => {
                            events.session(session, SessionMsg::ShellExited { term: id, status });
                            return;
                        }
                        None => {
                            events.session(session, SessionMsg::ShellExited { term: id, status: None });
                            return;
                        }
                    },
                }
            }
        });
        Some(tx)
    }

    /// End lasting terminal `name` on the server (tmux kill-session), and
    /// close its tab if one is open.
    pub fn end_lasting(&mut self, name: &str, shared: &Shared) {
        if !is_lasting_name(name) {
            return;
        }
        let Some(conn) = self.conn.clone() else { return };
        self.terms.retain(|t| t.lasting.as_deref() != Some(name));
        if matches!(self.active, Some(Pane::Term(id)) if !self.terms.iter().any(|t| t.id == id)) {
            self.active = self.terms.first().map(|t| Pane::Term(t.id));
        }
        if let Some(list) = &mut self.lasting_list {
            list.retain(|(n, _)| n != name);
        }
        let (events, id) = (shared.events.clone(), self.id);
        // `=`: exactly this session, not one whose name starts the same.
        let cmd = format!("tmux kill-session -t ={name} 2>&1 || screen -S {name} -X quit 2>&1");
        let name = name.to_string();
        shared.rt.spawn(async move {
            let failed = match conn.exec(&cmd, None).await {
                Ok(o) if o.status == Some(0) => None,
                Ok(o) => Some(String::from_utf8_lossy(&o.stdout).trim().to_string()),
                Err(e) => Some(format!("{e:#}")),
            };
            if let Some(why) = failed {
                events.session(id, SessionMsg::Notice(format!("Could not end {name}: {why}"), true));
            }
        });
    }

    /// Ask the server which lasting terminals (tmux sessions) it has.
    pub fn list_lasting(&mut self, shared: &Shared) {
        let Some(conn) = self.conn.clone() else { return };
        self.lasting_list = None;
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let out = conn.exec("tmux ls -F '#{session_name} #{session_attached}' 2>/dev/null", None).await;
            let list = out
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .filter_map(|l| {
                            let (name, attached) = l.split_once(' ')?;
                            is_lasting_name(name).then(|| (name.to_string(), attached.trim() != "0"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            events.session(id, SessionMsg::LastingList(list));
        });
    }

    /// Typing from another server's terminal ("type into several"): goes to
    /// this session's current terminal, without switching panes.
    pub fn echo_input(&self, bytes: &[u8]) {
        let target = match self.current() {
            Some(Pane::Term(id)) => Some(id),
            _ => self.terms.iter().find(|t| t.is_live()).map(|t| t.id),
        };
        if let Some(tx) = self.terms.iter().find(|t| Some(t.id) == target).and_then(|t| t.tx.as_ref()) {
            let _ = tx.send(ShellCmd::Input(bytes.to_vec()));
        }
    }

    /// Into the terminal used last, which gets the keyboard.
    pub fn send_to_terminal(&mut self, bytes: Vec<u8>) {
        let target = match self.current() {
            Some(Pane::Term(id)) => Some(id),
            _ => self.terms.first().map(|t| t.id),
        };
        if let Some(t) = self.terms.iter().find(|t| Some(t.id) == target)
            && let Some(tx) = &t.tx
        {
            let _ = tx.send(ShellCmd::Input(bytes));
            let pane = Pane::Term(t.id);
            if self.split != Some(pane) {
                self.active = Some(pane);
            }
            self.focus_pane(pane);
        }
    }

    /// Notice saves made in an external editor (checked about once a second).
    /// Put a command at a shell's prompt, for the user to read and run: in a
    /// terminal shown lately, or a new one where that runs a program.
    pub(super) fn type_in_terminal(&mut self, cmd: &str, shared: &Shared, settings: &Settings) {
        let free = |t: &&TermPane| t.tx.is_some() && t.term.at_a_shell();
        let id = match self.terms.iter().rev().find(free) {
            Some(t) => t.id,
            None => {
                self.open_ordinary_terminal(shared, settings);
                let Some(t) = self.terms.last() else { return };
                t.id
            }
        };
        let Some(t) = self.terms.iter_mut().find(|t| t.id == id) else { return };
        if let Some(tx) = &t.tx {
            let _ = tx.send(ShellCmd::Input(cmd.as_bytes().to_vec()));
        }
        t.term.take_focus = true;
        self.active = Some(Pane::Term(id));
        self.compact_view = CompactView::Panes;
    }

    pub fn close_terminal(&mut self, id: u64) {
        if let Some(name) = self.terms.iter().find(|t| t.id == id && t.is_live()).and_then(|t| t.lasting.clone()) {
            self.notify(
                format!(
                    "{name} keeps running on the server. Go back to it, or end it, from the terminal menu \
                     (⏷ next to + Terminal; … on a phone), or type exit in it to end it."
                ),
                false,
            );
        }
        self.leave(Pane::Term(id));
        self.terms.retain(|t| t.id != id);
    }

    /// After a drop that ended ordinary terminals: offer lasting ones.
    pub(super) fn offer_lasting_ui(&mut self, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        if !self.offer_lasting {
            return;
        }
        let mut answer = None;
        egui::Frame::group(ui.style()).fill(ui.visuals().faint_bg_color).show(ui, |ui| {
            let kept = self.terms.iter().any(|t| t.lasting.is_some());
            let what = if kept { "the terminals that do not last" } else { "its terminals" };
            ui.label(RichText::new(format!("The connection dropped, and {what} ended with it")).strong());
            ui.label(
                "Terminals that last run in tmux on the server: what runs in them keeps going while the \
                 connection is down, and they come back when it reconnects.",
            );
            ui.horizontal_wrapped(|ui| {
                if ui.add(crate::look::primary(ui, "Make terminals here last")).clicked() {
                    answer = Some(true);
                }
                if ui.button("Not now").on_hover_text("Connection settings can change this later").clicked() {
                    answer = Some(false);
                }
            });
        });
        let Some(yes) = answer else { return };
        self.offer_lasting = false;
        self.profile.lasting_offered = true;
        self.profile.lasting_terminals = yes;
        self.lasting_choice_changed = true;
        if yes {
            // The terminal opened in place of the lost ones, if not typed in
            // yet, becomes a lasting one.
            let unused: Vec<u64> = self.terms.iter().filter(|t| t.lasting.is_none() && !t.used).map(|t| t.id).collect();
            self.terms.retain(|t| !unused.contains(&t.id));
            if matches!(self.active, Some(Pane::Term(id)) if unused.contains(&id)) {
                self.active = self.terms.first().map(|t| Pane::Term(t.id));
            }
            self.open_lasting_terminal(None, shared, settings);
        }
    }
}
