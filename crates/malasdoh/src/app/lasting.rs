//! The terminal menu (⏷ next to + Terminal; … on a phone): the kind of
//! terminal + does not open, and the lasting terminals on the server, to go
//! back to or end.

use egui::RichText;

use crate::session::{Session, Shared};
use crate::settings::Settings;

/// The menu's contents. Ask for the server's list ([`Session::list_lasting`])
/// when the menu opens.
pub(super) fn menu(ui: &mut egui::Ui, s: &mut Session, shared: &Shared, settings: &Settings) {
    if s.profile.lasting_terminals {
        if ui
            .button("⌨ Ordinary terminal")
            .on_hover_text("Ends when the connection drops, like a plain ssh session")
            .clicked()
        {
            s.open_ordinary_terminal(shared, settings);
            ui.close();
        }
    } else if ui
        .button("⟳ Lasting terminal")
        .on_hover_text(
            "Runs in tmux (or screen) on the server: long jobs like pg_upgrade, a dump or a release upgrade \
             keep going if the connection drops, and the tab goes back to them when you reconnect, even after \
             restarting MalasDoh. To have every terminal here last, see the connection's settings.",
        )
        .clicked()
    {
        s.open_lasting_terminal(None, shared, settings);
        ui.close();
    }
    ui.separator();
    let Some(list) = &s.lasting_list else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Looking for lasting terminals…");
        });
        return;
    };
    let open: Vec<&str> = s.terms.iter().filter_map(|t| t.lasting.as_deref()).collect();
    let mut others: Vec<(String, bool)> = Vec::new();
    let mut here: Vec<String> = Vec::new();
    for (name, attached) in list {
        if open.contains(&name.as_str()) {
            here.push(name.clone());
        } else {
            others.push((name.clone(), *attached));
        }
    }
    if list.is_empty() {
        ui.label(RichText::new("No lasting terminals on this server").weak());
        return;
    }
    let mut attach = None;
    let mut end = None;
    for (name, attached) in &others {
        ui.horizontal(|ui| {
            let label = if *attached { format!("{name} (open elsewhere)") } else { name.clone() };
            if ui.button(format!("Go back to {label}")).clicked() {
                attach = Some(name.clone());
                ui.close();
            }
            if ui.button("End").on_hover_text("Stop it on the server, and whatever runs in it").clicked() {
                end = Some(name.clone());
            }
        });
    }
    for name in &here {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{name} (open here)")).weak());
            if ui.button("End").on_hover_text("Stop it on the server, and whatever runs in it").clicked() {
                end = Some(name.clone());
            }
        });
    }
    if let Some(name) = attach {
        s.open_lasting_terminal(Some(name), shared, settings);
    }
    if let Some(name) = end {
        s.end_lasting(&name, shared);
    }
}
