//! The start page: pick up where you left off, or go to a connection used
//! lately.

use egui::{Align, Layout, RichText};
use malasdoh_core::profile::Profile;

use super::App;
use super::form::ProfileForm;

/// How many recent connections it shows.
const SHOWN: usize = 6;

impl App {
    pub(super) fn welcome_ui(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.vertical_centered(|ui| self.welcome_body(ui));
        });
    }

    fn welcome_body(&mut self, ui: &mut egui::Ui) {
        ui.add_space(60.0);
        ui.label(RichText::new("MalasDoh").size(28.0).strong());
        ui.label(RichText::new("SSH terminal, file browser and safe remote editing.").weak());
        ui.add_space(24.0);
        if !self.last.tabs.is_empty() {
            let names: Vec<String> =
                self.last.tabs.iter().filter_map(|t| self.profiles.get(t.profile).map(|p| p.display_name())).collect();
            if ui
                .add(crate::look::primary(ui, "Reopen last session"))
                .on_hover_text("Reconnect and reopen the folders, files and terminals you had open")
                .clicked()
            {
                self.reopen_last();
            }
            ui.label(RichText::new(names.join(", ")).weak());
            ui.add_space(16.0);
        }
        let recent: Vec<&Profile> =
            self.recent.ids.iter().filter_map(|id| self.profiles.get(*id)).take(SHOWN).collect();
        let mut open = None;
        if !recent.is_empty() {
            let width = (ui.available_width() - 16.0).min(360.0);
            ui.allocate_ui_with_layout(egui::vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.label(RichText::new("Recent").strong());
                for p in recent {
                    // One without a name of its own is named after its address.
                    let to = if p.name.trim().is_empty() { String::new() } else { p.destination() };
                    let mut name = egui::text::LayoutJob::default();
                    let font = egui::TextStyle::Button.resolve(ui.style());
                    let color = ui.visuals().widgets.inactive.text_color();
                    name.append(&p.display_name(), 0.0, egui::TextFormat::simple(font, color));
                    if let Some(e) = p.environment() {
                        name.append(" ", 0.0, egui::TextFormat::default());
                        crate::identity::append_short(ui, &mut name, &e);
                    }
                    let button = egui::Button::new(name)
                        .right_text(RichText::new(to).weak())
                        .truncate()
                        .min_size(egui::vec2(ui.available_width(), 28.0));
                    if ui.add(button).clicked() {
                        open = Some(p.id);
                    }
                }
            });
            ui.add_space(16.0);
        }
        if let Some(id) = open {
            self.open(id);
        }
        if ui.button("New connection…").clicked() {
            self.form = Some(ProfileForm::new(Profile::default(), true));
        }
        // Later it is in the Connection menu.
        if self.profiles.profiles.is_empty() && ui.button("Import from ~/.ssh/config").clicked() {
            self.import_ssh_config();
        }
        ui.add_space(24.0);
        ui.label(
            RichText::new("Every save shows a diff, checks nobody else changed the file, and keeps a backup.").weak(),
        );
        ui.add_space(16.0);
        // The hints as a centred block, keys lined up.
        ui.allocate_ui_with_layout(egui::vec2(220.0, 0.0), Layout::top_down(Align::Min), |ui| {
            egui::Grid::new("welcome-keys").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                for (k, what) in [
                    ("Ctrl+K", "find a connection, or type user@host"),
                    ("Ctrl+N", "new connection"),
                    ("F1", "all keyboard shortcuts"),
                ] {
                    ui.label(RichText::new(k).monospace().strong());
                    ui.label(RichText::new(what).weak());
                    ui.end_row();
                }
            });
        });
    }
}
