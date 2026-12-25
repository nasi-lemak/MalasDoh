//! Which server something happens on. Every dialog that changes a server
//! starts with [`Who::line`], so the name, the address and what the server
//! is for are read before the question.

use egui::{Color32, RichText};
use malasdoh_core::environment::{Environment, Kind};
use malasdoh_core::profile::Profile;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Who {
    /// The connection's name.
    pub name: String,
    /// `user@host:port`.
    pub address: String,
    pub env: Option<Environment>,
}

impl Who {
    pub fn of(p: &Profile) -> Self {
        Self { name: p.display_name(), address: p.destination(), env: p.environment() }
    }

    pub fn is_production(&self) -> bool {
        self.env.as_ref().is_some_and(|e| e.kind == Kind::Production)
    }

    /// Logged in as root: sudo gives nothing more.
    pub fn is_root(&self) -> bool {
        self.address.starts_with("root@")
    }

    /// The first line of a dialog: `on [Production] web-1 (root@10.0.0.1)`.
    pub fn line(&self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Server").weak());
            if let Some(e) = &self.env {
                badge(ui, e);
            }
            ui.label(RichText::new(&self.name).strong());
            if self.address != self.name {
                ui.label(RichText::new(&self.address).weak());
            }
        });
        ui.add_space(4.0);
    }
}

/// The colour of a kind of environment. Never alone: it is always behind or
/// beside the label.
pub fn color(ctx: &egui::Context, kind: Kind) -> Color32 {
    let s = crate::look::sem(ctx);
    match kind {
        Kind::Production => s.danger,
        Kind::Staging => s.env_staging,
        Kind::Development => s.env_dev,
        Kind::Other => s.env_other,
    }
}

fn tag(ui: &egui::Ui, text: String, kind: Kind, size: f32) -> RichText {
    let bg = color(ui.ctx(), kind);
    RichText::new(format!(" {text} ")).size(size).strong().color(crate::look::on(bg)).background_color(bg)
}

/// The label in full, on its colour.
pub fn badge(ui: &mut egui::Ui, e: &Environment) -> egui::Response {
    let size = egui::TextStyle::Body.resolve(ui.style()).size - 1.0;
    ui.add(egui::Label::new(tag(ui, e.label.to_uppercase(), e.kind, size)).selectable(false))
}

/// The short label ("PROD"), for a tab or a list row.
pub fn small_badge(ui: &mut egui::Ui, e: &Environment) -> egui::Response {
    ui.add(egui::Label::new(tag(ui, e.short(), e.kind, 10.5)).selectable(false)).on_hover_text(&e.label)
}

/// The short label as part of a tab's text.
pub fn append_short(ui: &egui::Ui, job: &mut egui::text::LayoutJob, e: &Environment) {
    let bg = color(ui.ctx(), e.kind);
    let format = egui::TextFormat {
        background: bg,
        valign: egui::Align::Center,
        ..egui::TextFormat::simple(egui::FontId::proportional(10.5), crate::look::on(bg))
    };
    job.append(&format!(" {} ", e.short()), 0.0, format);
    job.append(" ", 0.0, egui::TextFormat::default());
}

/// "web-1, web-2 and 3 more", with how many are production.
pub fn several(names: &[&str], most: usize) -> String {
    match names {
        [] => "no servers".into(),
        [one] => (*one).into(),
        _ if names.len() <= most => {
            format!("{} and {}", names[..names.len() - 1].join(", "), names[names.len() - 1])
        }
        _ => format!("{} and {} more", names[..most].join(", "), names.len() - most),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_several_servers_shortly() {
        assert_eq!(several(&["a"], 3), "a");
        assert_eq!(several(&["a", "b"], 3), "a and b");
        assert_eq!(several(&["a", "b", "c"], 3), "a, b and c");
        assert_eq!(several(&["a", "b", "c", "d", "e"], 3), "a, b, c and 2 more");
    }

    #[test]
    fn labels_are_readable_on_their_colour_in_every_theme() {
        for t in crate::look::builtin() {
            let ctx = egui::Context::default();
            crate::look::apply_theme(&ctx, &t);
            for kind in [Kind::Production, Kind::Staging, Kind::Development, Kind::Other] {
                let bg = color(&ctx, kind);
                let ratio = crate::look::contrast(bg, crate::look::on(bg));
                assert!(ratio >= 4.5, "{} {kind:?}: {ratio:.1}", t.name);
            }
        }
    }
}
