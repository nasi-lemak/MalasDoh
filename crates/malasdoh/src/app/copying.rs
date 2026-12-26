//! Copying files from one server to another.

use super::*;

impl App {
    pub(super) fn cross_copy_ui(&mut self, ctx: &egui::Context) {
        let Some(c) = &mut self.cross else { return };
        let targets: Vec<(SessionId, Who, String)> = self
            .sessions
            .iter()
            .filter(|s| s.id != c.from && s.state == ConnState::Connected && s.fs().is_some())
            .map(|s| (s.id, Who::of(&s.profile), s.browser.path.clone()))
            .collect();
        let from = self.sessions.iter().find(|s| s.id == c.from).map(|s| Who::of(&s.profile)).unwrap_or_default();
        // The only one there is needs no choosing.
        if c.to.is_none()
            && let [(id, _, dir)] = targets.as_slice()
        {
            c.to = Some(*id);
            c.dest = dir.clone();
        }
        let mut result = None;
        crate::dlg::modal(ctx, "cross-copy".into(), |ui| {
            ui.set_min_width(crate::dlg::at_most(ui, 460.0));
            ui.heading("Copy to another server");
            ui.label(RichText::new("From").strong());
            from.line(ui);
            for p in c.paths.iter().take(8) {
                ui.monospace(p);
            }
            if c.paths.len() > 8 {
                ui.label(format!("…and {} more", c.paths.len() - 8));
            }
            ui.separator();
            ui.label(RichText::new("To").strong());
            if targets.is_empty() {
                ui.colored_label(ui.visuals().warn_fg_color, "Connect to the destination server in another tab first.");
            }
            for (id, who, dir) in &targets {
                ui.horizontal(|ui| {
                    if ui.radio(c.to == Some(*id), &who.name).clicked() {
                        c.to = Some(*id);
                        c.dest = dir.clone();
                    }
                    if let Some(e) = &who.env {
                        crate::identity::small_badge(ui, e);
                    }
                    ui.label(RichText::new(&who.address).weak());
                });
            }
            ui.horizontal(|ui| {
                ui.label("Into folder");
                ui.add(egui::TextEdit::singleline(&mut c.dest).desired_width(crate::dlg::field_width(ui, 320.0)));
            });
            ui.checkbox(&mut c.replace, "Replace items that already exist there");
            if c.replace {
                let text = if self.shared.transfer.read().unwrap().backup {
                    let most = malasdoh_core::sftp::human_size(malasdoh_core::replace::BACKUP_MAX);
                    format!("What is replaced there is backed up first, except files over {most}.")
                } else {
                    "What is replaced there is not backed up: that is switched off in Settings → Transfers.".into()
                };
                ui.colored_label(ui.visuals().warn_fg_color, text);
            }
            ui.label(RichText::new("Files pass through this computer (a private temporary folder), so both servers only need to reach you.").weak().small());
            ui.horizontal(|ui| {
                let ok = c.to.is_some() && !c.dest.trim().is_empty();
                let name = targets.iter().find(|t| c.to == Some(t.0)).map(|t| t.1.name.as_str());
                let label = name.map_or("Copy".to_string(), |n| format!("Copy to {n}"));
                let b = if c.replace { crate::look::danger(ui, label) } else { crate::look::primary(ui, label) };
                if ui.add_enabled(ok, b).clicked() || (ok && !c.replace && crate::dlg::enter(ui, false)) {
                    result = Some(true);
                }
                if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                    result = Some(false);
                }
            });
        });
        match result {
            Some(true) => {
                let c = self.cross.take().unwrap();
                self.start_cross_copy(c);
            }
            Some(false) => self.cross = None,
            None => {}
        }
    }

    pub(super) fn start_cross_copy(&mut self, c: CrossCopy) {
        let Some(to) = c.to else { return };
        let src = self
            .sessions
            .iter()
            .find(|s| s.id == c.from)
            .and_then(|s| Some((s.fs()?, s.checker()?, s.profile.display_name())));
        let Some((src_fs, src_check, src_name)) = src else {
            return self.notify("The source connection is gone", true);
        };
        let Some(dst) = self.sessions.iter_mut().find(|s| s.id == to) else { return };
        let (Some(dst_fs), Some(dst_check)) = (dst.fs(), dst.checker()) else { return };
        let limit = dst.transfer_limit(self.shared.transfer.read().unwrap().parallel);
        let (profile, root) = (dst.profile.clone(), dst.browser.root);
        let journal_file = self.shared.paths.journal_file();
        let backups = dst.profile.backup_dir(&self.shared.paths.backups_dir());
        let dest = c.dest.trim().to_string();
        let replace = c.replace;
        let tmp_root = self.shared.paths.edit_cache_dir();
        let events = self.shared.events.clone();
        // The tab shown stays: what is typed next is for that server.
        let what = crate::dlg::count(c.paths.len(), "item");
        let note = format!("Copying {what} to {}. Progress is in its tab.", dst.profile.display_name());
        for p in c.paths {
            let name = malasdoh_core::sftp::file_name(&p);
            let label = format!("Copy {name} from {src_name} to {}:{dest}", dst.profile.display_name());
            let (id, progress) = dst.add_transfer(label);
            let work = crate::relay::Relay {
                src: (src_fs.clone(), src_check.clone()),
                dst: (dst_fs.clone(), dst_check.clone()),
                dest: dest.clone(),
                replace,
                tmp: tmp_root.join(format!("copy-{}", uuid::Uuid::new_v4().simple())),
                backups: backups.clone(),
                opts: self.shared.transfer.read().unwrap().clone(),
                limit: limit.clone(),
                journal: malasdoh_core::journal::Journal::new(journal_file.clone()),
                entry: {
                    let profile = profile.clone();
                    Box::new(move |path| Session::journal_entry(&profile, path, root))
                },
            };
            let events = events.clone();
            self.shared.rt.spawn(async move {
                let result = work.run(&p, &progress).await;
                events.session(
                    to,
                    crate::session::SessionMsg::TransferDone { id, result: result.map_err(|e| format!("{e:#}")) },
                );
            });
        }
        self.notify(note, false);
    }
}
