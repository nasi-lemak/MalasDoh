//! The settings window.

use super::*;

impl App {
    pub(super) fn settings_ui(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let before = self.settings.clone();
        let mut open = true;
        let mut theme_action: Option<appearance::ThemeAction> = None;
        let paths = self.shared.paths.clone();
        let tab = &mut self.settings_tab;
        let shown = egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(760.0)
            .fit_to_screen(ctx)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(tab, SettingsTab::General, "General");
                    ui.selectable_value(tab, SettingsTab::Appearance, "Appearance");
                    ui.selectable_value(tab, SettingsTab::Transfers, "Transfers");
                    ui.selectable_value(tab, SettingsTab::Checks, "Config checks");
                });
                ui.separator();
                let s = &mut self.settings;
                match tab {
                    SettingsTab::General => {
                        ui.checkbox(&mut s.review_before_save, "Show changes and ask before saving a remote file");
                        ui.checkbox(
                            &mut s.confirm_delete,
                            "Ask before deleting files on a server (production always asks)",
                        );
                        ui.checkbox(&mut s.reopen_on_start, "Reopen last session's connections and files on start");
                        if crate::lock::available() {
                            ui.checkbox(&mut s.app_lock, "Lock with fingerprint, face or PIN").on_hover_text(
                                "Asked when MalasDoh starts and when you come back to it after half a minute away. \
                                 Open connections stay open meanwhile.",
                            );
                        }
                        ui.add_space(8.0);
                        ui.label(RichText::new("Terminal").strong());
                        ui.checkbox(&mut s.copy_on_select, "Copy text as soon as it is selected");
                        ui.checkbox(&mut s.confirm_paste, "Ask before pasting several lines into a shell");
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Right click");
                            ui.radio_value(&mut s.right_click_menu, true, "opens a menu");
                            ui.radio_value(
                                &mut s.right_click_menu,
                                false,
                                "copies the selection, or pastes, at once (PuTTY style)",
                            );
                        });
                        #[cfg(not(target_os = "macos"))]
                        ui.checkbox(&mut s.ctrl_v_pastes, "Ctrl+V pastes")
                            .on_hover_text("Off: it goes to the program (Vim, Emacs). Ctrl+Shift+V always pastes.");
                        let alt = if cfg!(target_os = "macos") { "Option" } else { "Alt" };
                        ui.checkbox(&mut s.alt_is_meta, format!("{alt} with a key is a shortcut of the program"))
                            .on_hover_text("Such as Alt+B and Alt+F in a shell. Off: it types the character the keyboard has there.");
                        ui.label(
                            RichText::new(
                                "Middle click pastes; Ctrl+click opens a link. Programs that use the mouse get \
                                 these clicks; hold Shift to select or right-click in MalasDoh instead.",
                            )
                            .weak()
                            .small(),
                        );
                        ui.add_space(8.0);
                        ui.label(RichText::new("External editor").strong());
                        ui.label("Command ({file} = path; empty = system default):");
                        ui.add(egui::TextEdit::singleline(&mut s.external_editor).hint_text("e.g. code --wait {file}"));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("Settings and connections: {}", paths.config_dir.display()))
                                .weak()
                                .small(),
                        );
                        self.backups.ui(ui, &paths.backups_dir());
                    }
                    SettingsTab::Appearance => {
                        appearance::appearance_ui(ui, s, &self.themes, &self.theme_errors, &mut theme_action);
                    }
                    SettingsTab::Transfers => transfers_ui(ui, &mut s.transfer, &mut self.skip_text),
                    SettingsTab::Checks => checks_ui(ui, &mut s.validation_rules),
                }
            });
        if crate::dlg::closes(ctx, &shown) {
            open = false;
        }
        self.show_settings = open;
        if !open {
            self.backups = Default::default();
        }
        if let Some(a) = theme_action {
            self.theme_action(ctx, a);
        }
        if self.settings != before {
            crate::look::apply(ctx, &self.themes, &look_choice(&self.settings));
            if self.settings.mono_font_file != before.mono_font_file
                && let Err(e) = crate::fonts::apply(ctx, &self.settings.mono_font_file)
            {
                self.notify(format!("Could not use that font: {e}"), true);
            }
            if let Err(e) = self.settings.save(&self.shared.paths.settings_file()) {
                self.notify(format!("Could not save settings: {e:#}"), true);
            }
            *self.shared.transfer.write().unwrap() = self.settings.transfer.clone();
        }
    }
}

/// Settings → Transfers.
fn transfers_ui(ui: &mut egui::Ui, t: &mut malasdoh_core::transfer::TransferOptions, skip_text: &mut String) {
    ui.add(egui::Slider::new(&mut t.parallel, 1..=8).text("Files copied at the same time, per connection"))
        .on_hover_text(
            "Each file waits for the server at every step; copying several at once keeps the link busy. \
         More helps most with many small files over a slow link.",
        );
    ui.checkbox(&mut t.verify, "Compare checksums (SHA-256) after copying").on_hover_text(
        "Computed on the server with sha256sum (or shasum), so nothing is downloaded again. \
         Skipped with a note when the server has neither.",
    );
    ui.checkbox(&mut t.backup, "Back up files on the server before an upload replaces them").on_hover_text(
        "Kept with the editor's backups (up to 20 MB per file): see Backups… on the file. Replaced text files \
         also go into the change journal, with what changed.",
    );
    ui.add_space(6.0);
    ui.label("Leave out of folder transfers (names or patterns, separated by commas):");
    if ui
        .add(
            egui::TextEdit::singleline(skip_text)
                .hint_text(".git, node_modules, *.tmp")
                .desired_width(crate::dlg::field_width(ui, 420.0)),
        )
        .changed()
    {
        t.skip = skip_text.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    }
    ui.label(
        RichText::new(
            "A pattern with / matches a path inside the folder (e.g. build/**). What you select yourself is \
             always copied. Folder sync has its own list.",
        )
        .weak()
        .small(),
    );
    ui.add_space(6.0);
    ui.label(
        RichText::new(
            "Interrupted files continue where they stopped when you resume (Pause, or a lost connection). \
             Downloads and new uploads are written as name.malasdoh-part and renamed when complete; files \
             already on the server are written in place, keeping their owner and permissions.",
        )
        .weak()
        .small(),
    );
}

/// Editor for the config-check rules.
fn checks_ui(ui: &mut egui::Ui, rules: &mut Vec<ValidationRule>) {
    ui.label(
        "When you save a file whose path matches a rule, its check runs. \
         \"Before\" checks a copy and writes nothing if it fails; \"After\" writes, checks, and puts the original back on failure. \
         {file} is the file's path. The first matching rule wins.",
    );
    ui.add_space(4.0);
    let mut remove = None;
    let mut swap = None;
    egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
        egui::Grid::new("rules").striped(true).num_columns(8).spacing([6.0, 4.0]).show(ui, |ui| {
            for h in ["On", "Name", "Path pattern", "Check command", "When", "Then reload", "", ""] {
                ui.label(RichText::new(h).strong());
            }
            ui.end_row();
            for (i, r) in rules.iter_mut().enumerate() {
                ui.checkbox(&mut r.enabled, "");
                ui.add(egui::TextEdit::singleline(&mut r.name).desired_width(140.0));
                ui.add(
                    egui::TextEdit::singleline(&mut r.pattern)
                        .desired_width(170.0)
                        .hint_text("/etc/nginx/** or *.json"),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut r.check)
                        .desired_width(crate::dlg::field_width(ui, 250.0))
                        .font(egui::TextStyle::Monospace),
                );
                egui::ComboBox::from_id_salt(("when", i))
                    .width(70.0)
                    .selected_text(match r.when {
                        CheckWhen::BeforeWrite => "Before",
                        CheckWhen::AfterWrite => "After",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut r.when, CheckWhen::BeforeWrite, "Before writing (on a copy)");
                        ui.selectable_value(&mut r.when, CheckWhen::AfterWrite, "After writing (roll back)");
                    });
                ui.add(
                    egui::TextEdit::singleline(&mut r.reload)
                        .desired_width(190.0)
                        .hint_text("systemctl reload …")
                        .font(egui::TextStyle::Monospace),
                );
                if ui
                    .add_enabled(i > 0, egui::Button::new("⬆").small())
                    .on_hover_text("Move up (earlier rules win)")
                    .clicked()
                {
                    swap = Some(i);
                }
                if ui.small_button("✖").clicked() {
                    remove = Some(i);
                }
                ui.end_row();
            }
        });
    });
    if let Some(i) = swap {
        rules.swap(i - 1, i);
    }
    if let Some(i) = remove {
        rules.remove(i);
    }
    ui.horizontal(|ui| {
        if ui.button("+ Add rule").clicked() {
            rules.push(ValidationRule { name: "custom".into(), ..Default::default() });
        }
        if ui.button("Reset to defaults").clicked() {
            *rules = builtin_rules();
        }
    });
    ui.label(
        RichText::new(
            "Built-in checks: builtin:json, builtin:toml, builtin:yaml (no server tools needed); \
             builtin:postgresql, and builtin:postgresql-reload as a reload.",
        )
        .weak()
        .small(),
    );
}
