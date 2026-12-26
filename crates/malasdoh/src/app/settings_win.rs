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
                        ui.checkbox(&mut s.alt_is_meta, format!("Send {alt}+key to the shell (Meta)")).on_hover_text(
                            "Such as Alt+B and Alt+F in a shell. Off: it types the character the keyboard has there.",
                        );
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
         also go into the change history, with what changed.",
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
             Everything is first written next to its place as name.malasdoh-part. New files are then renamed; \
             a file already on the server gets the new contents once all of them are there, and keeps its owner \
             and permissions.",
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
    // What was asked to go, and is asked about: a rule, or all changes.
    let ask_id = ui.id().with("check-rules-ask");
    let mut ask: Option<Option<usize>> = ui.data(|d| d.get_temp(ask_id)).unwrap_or_default();
    egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
        for (i, r) in rules.iter_mut().enumerate() {
            let id = ui.make_persistent_id(("rule", i));
            let head = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
            head.show_header(ui, |ui| {
                ui.checkbox(&mut r.enabled, "").on_hover_text("Use this rule");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("✖").on_hover_text("Remove this rule…").clicked() {
                        ask = Some(Some(i));
                    }
                    let up = ui.add_enabled(i > 0, egui::Button::new("⬆").small());
                    if up.on_hover_text("Move up (earlier rules win)").clicked() {
                        swap = Some(i);
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let mut text = egui::text::LayoutJob::default();
                        let v = ui.visuals();
                        let font = egui::TextStyle::Body.resolve(ui.style());
                        let color = if r.enabled { v.strong_text_color() } else { v.weak_text_color() };
                        text.append(&r.name, 0.0, egui::TextFormat::simple(font.clone(), color));
                        text.append(&r.pattern, 10.0, egui::TextFormat::simple(font, v.weak_text_color()));
                        ui.add(egui::Label::new(text).truncate()).on_hover_text(&r.check);
                    });
                });
            })
            .body(|ui| rule_ui(ui, i, r));
            if ask == Some(Some(i)) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("Remove \u{201c}{}\u{201d}?", r.name));
                    if ui.add(crate::look::danger(ui, "Remove")).clicked() {
                        remove = Some(i);
                        ask = None;
                    }
                    if ui.button("Keep").clicked() {
                        ask = None;
                    }
                });
            }
        }
    });
    if let Some(i) = swap {
        rules.swap(i - 1, i);
        ask = None;
    }
    if let Some(i) = remove {
        rules.remove(i);
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button("+ Add rule").clicked() {
            rules.push(ValidationRule { name: "custom".into(), ..Default::default() });
            let id = ui.make_persistent_id(("rule", rules.len() - 1));
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true).store(ui.ctx());
        }
        if ask == Some(None) {
            ui.label("Your own rules and changes go. Reset?");
            if ui.add(crate::look::danger(ui, "Reset")).clicked() {
                *rules = builtin_rules();
                ask = None;
            }
            if ui.button("Keep them").clicked() {
                ask = None;
            }
        } else if ui.button("Reset to defaults…").clicked() {
            ask = Some(None);
        }
    });
    ui.data_mut(|d| d.insert_temp(ask_id, ask));
    ui.label(
        RichText::new(
            "Built-in checks: builtin:json, builtin:toml, builtin:yaml (no server tools needed); \
             builtin:postgresql, and builtin:postgresql-reload as a reload.",
        )
        .weak()
        .small(),
    );
}

fn rule_ui(ui: &mut egui::Ui, i: usize, r: &mut ValidationRule) {
    // Beside the labels; a grid's cell would say there is no room.
    let width = (ui.available_width() - 130.0).clamp(120.0, 420.0);
    egui::Grid::new(("rule-form", i)).num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
        let field = |ui: &mut egui::Ui, label: &str, text: &mut String, hint: &str, mono: bool| {
            ui.label(label);
            let mut edit = egui::TextEdit::singleline(text).desired_width(width).hint_text(hint);
            if mono {
                edit = edit.font(egui::TextStyle::Monospace);
            }
            ui.add(edit);
            ui.end_row();
        };
        field(ui, "Name", &mut r.name, "", false);
        field(ui, "Files", &mut r.pattern, "/etc/nginx/** or *.json", true);
        field(ui, "Check command", &mut r.check, "nginx -t", true);
        ui.label("When");
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut r.when, CheckWhen::BeforeWrite, "Before writing, on a copy");
            ui.radio_value(&mut r.when, CheckWhen::AfterWrite, "After writing, and roll back");
        });
        ui.end_row();
        field(ui, "Then run", &mut r.reload, "systemctl reload … (may stay empty)", true);
    });
}
