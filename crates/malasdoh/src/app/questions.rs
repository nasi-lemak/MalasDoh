//! What a server or a key asks on the way in: host keys, passwords,
//! passphrases.

use super::*;

impl App {
    // -----------------------------------------------------------------------

    pub(super) fn question_ui(&mut self, ctx: &egui::Context) {
        // Questions from the active session first, then any other.
        let order: Vec<usize> = {
            let mut v: Vec<usize> = (0..self.sessions.len()).collect();
            v.sort_by_key(|&i| Some(self.sessions[i].id) != self.active);
            v
        };
        // A session's questions first, then those from "Run on many servers";
        // but the one being answered stays until it is: what was typed so far
        // must not end up with another server.
        let asking = self.answer.of.as_ref().map(|(id, _)| *id);
        let still = |id: SessionId| match id {
            MULTI_RUN => !self.multi.questions.is_empty(),
            _ => self.sessions.iter().any(|s| s.id == id && !s.questions.is_empty()),
        };
        let kept = asking.filter(|id| still(*id));
        let target = match kept {
            Some(MULTI_RUN) => None,
            Some(id) => self.sessions.iter().position(|s| s.id == id),
            None => order.into_iter().find(|&i| !self.sessions[i].questions.is_empty()),
        };
        if target.is_none() && self.multi.questions.is_empty() {
            self.answer = AnswerState::default();
            return;
        }
        let session_id = target.map_or(MULTI_RUN, |i| self.sessions[i].id);
        let in_front = target.is_some_and(|i| Some(self.sessions[i].id) == self.active);
        let (q, asker) = match target {
            Some(i) => self.sessions[i].questions.front().unwrap(),
            None => self.multi.questions.front().unwrap(),
        };
        let mut done: Option<bool> = None;
        // Who asks: a jump host asks for itself, not for the server behind it.
        let who = match (asker, target) {
            (Some(a), _) => Some(a.who.clone()),
            (None, Some(i)) => Some(Who::of(&self.sessions[i].profile)),
            (None, None) => None,
        };
        let on_the_way_to = asker.as_ref().and_then(|a| a.on_the_way_to.as_deref());
        let what = (session_id, format!("{who:?} {}", question_key(q)));
        if self.answer.of.as_ref() != Some(&what) {
            // The button of the question before, in the same place, may still
            // have the keyboard or be in the middle of a double click.
            ctx.memory_mut(|m| m.stop_text_input());
            if let Some(id) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
            self.answer = AnswerState { of: Some(what), shown: Some(Instant::now()), ..Default::default() };
        }
        let a = &mut self.answer;
        let settled = a.shown.is_none_or(|t| t.elapsed() > SETTLE);
        if !settled {
            ctx.request_repaint_after(SETTLE);
        }
        // The terminal may have been typed in when this came up: what is
        // typed next was meant for it. Wait for a pause, or for a click if
        // this is about another server than the one in front.
        let typed = ctx.input(|i| i.events.iter().any(is_typing));
        let quiet = a.since.get_or_insert_with(Instant::now);
        if !a.ready && typed {
            *quiet = Instant::now();
        }
        let was_typing = *a.typing.get_or_insert(self.last_typed.is_some_and(|t| t.elapsed().as_secs_f32() < 2.0));
        let quiet = quiet.elapsed().as_secs_f32() > 0.7;
        a.ready |= !was_typing || (in_front && quiet);
        if !a.ready {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        let ready = a.ready;
        crate::dlg::modal(ctx, "question".into(), |ui| {
            ui.set_max_width(crate::dlg::at_most(ui, 520.0));
            let named = |ui: &mut egui::Ui| {
                if let Some(w) = &who {
                    w.line(ui);
                }
                if let Some(t) = on_the_way_to {
                    ui.label(format!("This is the jump host on the way to {t}, not {t} itself."));
                }
                if session_id == MULTI_RUN {
                    ui.label(RichText::new("For work on several servers").weak());
                }
            };
            // A box to type a secret in; and a click says it is meant.
            let secret = |ui: &mut egui::Ui, a: &mut AnswerState| {
                let r = ui.add(egui::TextEdit::singleline(&mut a.secret).password(true));
                if a.ready {
                    r.request_focus();
                } else {
                    a.ready = r.clicked() || r.gained_focus();
                    ui.label(RichText::new("You were typing somewhere else: click the box to answer this.").weak());
                }
            };
            match q {
                Question::HostKey(p, _) => {
                    let key = |ui: &mut egui::Ui, text: &str| {
                        ui.add(egui::Label::new(RichText::new(text).monospace().strong()).selectable(true));
                    };
                    if let Some(old) = &p.replaces {
                        ui.heading("This server's key changed");
                        named(ui);
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!(
                                "{}:{} used to show another key. That happens when a server is installed again. It is also \
                                 what it looks like when someone else answers in its place, to read your password.",
                                p.host, p.port
                            ),
                        );
                        ui.add_space(4.0);
                        ui.label("Before:");
                        key(ui, old);
                        ui.label("Now:");
                        key(ui, &p.fingerprint);
                        ui.add_space(4.0);
                        ui.label("Go on only if whoever runs the server confirms the new one.");
                    } else {
                        ui.heading("New server");
                        named(ui);
                        ui.label(format!(
                            "This is the first time you connect to {}:{} from here. It shows this key:",
                            p.host, p.port
                        ));
                        ui.add_space(4.0);
                        ui.monospace(&p.algorithm);
                        key(ui, &p.fingerprint);
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Whoever gave you the login, or your hosting company's control panel, can tell you if that \
                                 is the server's. From then on MalasDoh warns you if it changes.",
                            )
                            .weak(),
                        );
                    }
                    if !p.other_keys.is_empty() {
                        ui.add_space(4.0);
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!("You already trust a different key type for this host ({}). The server may have added a new key, or this may not be the same server.", p.other_keys.join(", ")),
                        );
                    }
                    if let Some(w) = &p.warning {
                        ui.add_space(4.0);
                        ui.colored_label(ui.visuals().warn_fg_color, w);
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                settled,
                                egui::Button::new(if p.replaces.is_some() {
                                    "Trust the new key"
                                } else {
                                    "Trust and connect"
                                }),
                            )
                            .clicked()
                        {
                            done = Some(true);
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            done = Some(false);
                        }
                    });
                }
                Question::Secret(p, _) => {
                    let (title, detail, retry) = match p {
                        SecretPrompt::Password { user, host, retry } => {
                            ("Password", format!("Password for {user}@{host}"), *retry)
                        }
                        SecretPrompt::Passphrase { key_path, retry } => {
                            ("Key passphrase", format!("Passphrase for {key_path}"), *retry)
                        }
                        SecretPrompt::ProxyPassword { user, proxy, retry } => {
                            ("Proxy password", format!("Password for {user} at the {proxy}"), *retry)
                        }
                    };
                    ui.heading(title);
                    named(ui);
                    if retry {
                        ui.colored_label(ui.visuals().error_fg_color, "That did not work. Try again.");
                    }
                    ui.label(detail);
                    secret(ui, a);
                    ui.checkbox(&mut a.remember, "Remember in the system keychain");
                    if ready && crate::dlg::enter(ui, false) {
                        done = Some(true);
                    }
                    ui.horizontal(|ui| {
                        if ui.add(crate::look::primary(ui, "OK")).clicked() {
                            done = Some(true);
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            done = Some(false);
                        }
                    });
                }
                Question::Keyboard(p, _) => {
                    ui.heading(if p.name.is_empty() { "The server asks" } else { &p.name });
                    named(ui);
                    if !p.instructions.is_empty() {
                        ui.label(&p.instructions);
                    }
                    a.fields.resize(p.prompts.len(), String::new());
                    for (i, (prompt, echo)) in p.prompts.iter().enumerate() {
                        ui.label(prompt);
                        let r = ui.add(egui::TextEdit::singleline(&mut a.fields[i]).password(!echo));
                        // The first box to start with; Tab still moves on to the next.
                        if i == 0 && ready && ui.memory(|m| m.focused().is_none()) {
                            r.request_focus();
                        }
                    }
                    ui.horizontal(|ui| {
                        if ui.add(crate::look::primary(ui, "OK")).clicked() || (ready && crate::dlg::enter(ui, false)) {
                            done = Some(true);
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            done = Some(false);
                        }
                    });
                }
                Question::Sudo { host, retry, note, .. } => {
                    ui.heading("sudo password");
                    named(ui);
                    if *retry {
                        ui.colored_label(ui.visuals().error_fg_color, "sudo did not accept that password.");
                    } else if let Some(n) = note {
                        ui.colored_label(ui.visuals().warn_fg_color, n);
                    }
                    ui.label(format!("Your password on {host}, for sudo."));
                    secret(ui, a);
                    ui.checkbox(&mut a.remember, "Remember in the system keychain").on_hover_text(
                        "Saved for this connection once sudo accepts it, so editing as root, root browsing and \
                         editing on many servers do not ask again. Otherwise it is kept in memory until you disconnect.",
                    );
                    if ready && crate::dlg::enter(ui, false) {
                        done = Some(true);
                    }
                    ui.horizontal(|ui| {
                        if ui.add(crate::look::primary(ui, "OK")).clicked() {
                            done = Some(true);
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            done = Some(false);
                        }
                    });
                }
            }
        });
        let Some(ok) = done else { return };
        let (q, _) = match target {
            Some(i) => self.sessions[i].questions.pop_front().unwrap(),
            None => self.multi.questions.pop_front().unwrap(),
        };
        let a = std::mem::take(&mut self.answer);
        match q {
            Question::HostKey(_, tx) => {
                let _ = tx.send(ok);
            }
            Question::Secret(_, tx) => {
                let _ = tx.send(ok.then_some(SecretAnswer { secret: a.secret, remember: a.remember }));
            }
            Question::Keyboard(_, tx) => {
                let _ = tx.send(ok.then_some(a.fields));
            }
            Question::Sudo { reply, .. } => {
                let _ = reply.send(ok.then_some(SudoAnswer { password: a.secret, remember: a.remember }));
            }
        }
    }
}
