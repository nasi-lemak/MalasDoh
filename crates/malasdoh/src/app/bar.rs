//! Over a connection: whose it is, how it is reached and what is shown of
//! it; and the row of its terminals, logs and open files.

use egui::{AtomExt as _, RichText};

use super::lasting;
use super::layout::Layout;
use super::palette::Cmd;
use super::tabs;
use crate::dlg::count;
use crate::identity::{self, Who};
use crate::session::{ConnState, Pane, Session, Shared};
use crate::settings::Settings;
use crate::snippets::{self, Snippet, SnippetStore, Use};

/// What was asked for on the bar.
pub(super) enum BarAct {
    Tab(tabs::Act),
    Run(Cmd),
    Snippet(Snippet, Use),
}

/// Narrower than this, the layout buttons go into one menu.
const ROOMY: f32 = 860.0;

/// Which server this is, always in view, and what is shown of it.
pub(super) fn identity_bar(
    ui: &mut egui::Ui,
    s: &Session,
    layout: &Layout,
    snippet_store: &SnippetStore,
) -> Option<BarAct> {
    let mut act = None;
    let who = Who::of(&s.profile);
    let bar = ui.horizontal(|ui| {
        let roomy = ui.available_width() > ROOMY;
        if let Some(e) = &who.env {
            identity::badge(ui, e).on_hover_text("What this server is for: set it in the connection's settings");
        }
        // The buttons on the right need this much; the name gets the rest.
        let room = ((ui.available_width() - if roomy { 460.0 } else { 270.0 }) / 7.5).max(8.0) as usize;
        let name = shorten_server(&who.name, room);
        ui.menu_button(RichText::new(format!("{name} ⏷")).strong(), |ui| details(ui, s, &who, &mut act));
        let state = match &s.state {
            ConnState::Connected => None,
            ConnState::Connecting(_) => Some(("connecting…", ui.visuals().warn_fg_color)),
            ConnState::Failed { .. } => Some(("could not connect", ui.visuals().error_fg_color)),
            ConnState::Disconnected => Some(("disconnected", ui.visuals().warn_fg_color)),
        };
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.menu_button("Snippets ⏷", |ui| {
                let can_type = s.terms.iter().any(|t| t.is_live());
                let picked = crate::dlg::tall(ui, |ui| snippets::menu(ui, snippet_store, can_type));
                if let Some((sn, how)) = picked {
                    act = Some(BarAct::Snippet(sn, how));
                }
            });
            let fw = match (s.forwards.running(), s.forwards.len()) {
                (_, 0) => "Forwards".to_string(),
                (on, all) => format!("Forwards {on}/{all}"),
            };
            if ui.selectable_label(s.forwards.open, fw).on_hover_text("Port forwards (-L, -R, SOCKS)").clicked() {
                act = Some(BarAct::Run(Cmd::Forwards));
            }
            ui.separator();
            // Right to left: the last is the first read.
            let max = layout.maximised;
            let views = [
                (
                    Cmd::Maximise,
                    if max { "Restore" } else { "Maximise" },
                    max,
                    "Only this terminal or file, and back (Ctrl+Shift+M)",
                ),
                (Cmd::Split, "Split", s.split.is_some(), "Two terminals or files side by side"),
                (
                    Cmd::LocalFiles,
                    "This computer",
                    s.local.is_some() && !max,
                    "This computer's files, beside the server's",
                ),
                (Cmd::Files, "Files", layout.show_files && !max, "The server's files"),
            ];
            if roomy {
                for (cmd, name, on, hint) in views {
                    if ui.selectable_label(on, name).on_hover_text(hint).clicked() {
                        act = Some(BarAct::Run(cmd));
                    }
                }
            } else {
                ui.menu_button("View ⏷", |ui| {
                    for (cmd, name, mut on, hint) in views.into_iter().rev() {
                        if ui.checkbox(&mut on, name).on_hover_text(hint).clicked() {
                            act = Some(BarAct::Run(cmd));
                            ui.close();
                        }
                    }
                });
            }
            // What is left of the middle: the address and the way there.
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if let Some((text, color)) = state {
                    ui.colored_label(color, text);
                }
                let mut text = if who.address == who.name { String::new() } else { who.address.clone() };
                if let Some(r) = s.route() {
                    text.push_str(&format!("  through {r}"));
                }
                ui.add(egui::Label::new(RichText::new(text.trim_start()).weak()).truncate());
            });
        });
    });
    // The environment's colour along the whole connection, for the corner of
    // the eye; without one, a plain line.
    ui.add_space(2.0);
    let color = who.env.as_ref().map(|e| identity::color(ui.ctx(), e.kind));
    let plain = ui.visuals().widgets.noninteractive.bg_stroke;
    let line = color.map_or(plain, |c| egui::Stroke::new(2.0, c));
    let y = bar.response.rect.bottom() + 5.0;
    ui.painter().hline(ui.max_rect().x_range(), y, line);
    crate::dlg::set_bars_bottom(ui.ctx(), y + 2.0);
    ui.add_space(4.0);
    act
}

/// Everything about the connection, without any secret, and what to do with it.
fn details(ui: &mut egui::Ui, s: &Session, who: &Who, act: &mut Option<BarAct>) {
    ui.set_min_width(300.0);
    let p = &s.profile;
    egui::Grid::new("who").num_columns(2).spacing([14.0, 3.0]).show(ui, |ui| {
        let mut row = |name: &str, value: String| {
            if !value.is_empty() {
                ui.label(RichText::new(name).weak());
                ui.add(egui::Label::new(value).selectable(true));
                ui.end_row();
            }
        };
        row("Address", who.address.clone());
        let from = if p.environment.is_none() { " (from its group)" } else { "" };
        row("Environment", who.env.as_ref().map(|e| format!("{}{from}", e.label)).unwrap_or_else(|| "not set".into()));
        row("Group", p.group.trim().to_string());
        row("Logs in with", p.sign_in());
        if p.teleport.is_some()
            && let malasdoh_core::profile::AuthMethod::Key { path } = &p.auth
        {
            let left = malasdoh_core::teleport::cert_state(std::path::Path::new(path)).filter(|c| c.is_valid());
            row(
                "Teleport",
                match left {
                    Some(c) => format!("logged in for {} more", crate::teleport_ui::remaining(&c)),
                    None => "login expired: needed again to reconnect".into(),
                },
            );
        }
        row("Reached", s.route().map(|r| format!("through {r}")).unwrap_or_else(|| "directly".into()));
        let terminals =
            if p.lasting_terminals { "keep running if the connection drops" } else { "end with the connection" };
        row("Terminals", terminals.into());
        row("Agent", if p.forward_agent { "forwarded: this server can use your keys".into() } else { String::new() });
        row("Notes", p.notes.trim().to_string());
    });
    ui.separator();
    let mut item = |ui: &mut egui::Ui, label: &str, a: BarAct| {
        if ui.button(label).clicked() {
            *act = Some(a);
            ui.close();
        }
    };
    match s.state {
        ConnState::Connected => item(ui, "Disconnect", BarAct::Tab(tabs::Act::Disconnect(s.id))),
        ConnState::Connecting(_) => item(ui, "Cancel", BarAct::Tab(tabs::Act::Cancel(s.id))),
        _ => item(ui, "Reconnect", BarAct::Tab(tabs::Act::Reconnect(s.id))),
    }
    if !s.quick {
        item(ui, "Open another tab", BarAct::Tab(tabs::Act::Another(p.id)));
    }
    item(ui, "Edit connection…", BarAct::Tab(tabs::Act::Edit(s.id)));
    if ui.button("Copy address").clicked() {
        ui.ctx().copy_text(who.address.clone());
        ui.close();
    }
}

/// A tab that can be dragged past its neighbours. `id` stays with what it
/// shows, wherever the tab is.
pub(super) fn tab<'a>(
    ui: &mut egui::Ui,
    id: egui::Id,
    selected: bool,
    text: impl egui::IntoAtoms<'a>,
    close: &str,
) -> (egui::Response, bool) {
    // As wide as it was: one that does not fit goes on a new row, whole.
    let width = id.with("width");
    let need = ui.data(|d| d.get_temp::<f32>(width)).unwrap_or(110.0);
    if ui.layout().main_wrap() && ui.available_size_before_wrap().x < need {
        ui.end_row();
    }
    ui.scope_builder(egui::UiBuilder::new().id(id), |ui| {
        let side = ui.spacing().interact_size.y.clamp(18.0, 30.0);
        let mut atoms = text.into_atoms();
        atoms.push_right(egui::Atom::default().atom_size(egui::vec2(side - 8.0, 0.0)));
        let button = egui::Button::selectable(selected, atoms).wrap_mode(egui::TextWrapMode::Extend);
        let r = ui.add(button.sense(egui::Sense::click_and_drag()));
        ui.data_mut(|d| d.insert_temp(width, r.rect.width()));
        // Its ✖ is part of it: the current tab's, and the one pointed at.
        let mut closed = false;
        if selected || ui.rect_contains_pointer(r.rect) {
            let at = egui::Rect::from_center_size(
                egui::pos2(r.rect.right() - side / 2.0 - 1.0, r.rect.center().y),
                egui::Vec2::splat(side),
            );
            let x = ui.interact(at, id.with("close"), egui::Sense::click());
            let color = if selected { ui.visuals().strong_text_color() } else { ui.visuals().text_color() };
            if x.hovered() {
                ui.painter().rect_filled(at.shrink(2.0), 3.0, ui.visuals().widgets.hovered.bg_fill);
            }
            let font = egui::FontId::proportional(10.0);
            ui.painter().text(at.center(), egui::Align2::CENTER_CENTER, "✖", font, color);
            x.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, close));
            closed = x.on_hover_text(close).clicked();
        }
        (r, closed)
    })
    .inner
}

/// The tab being dragged and the place it is over: move it there. `tabs`
/// holds those that may trade places.
pub(super) fn dragged(ui: &egui::Ui, tabs: &[egui::Response]) -> Option<(usize, usize)> {
    let from = tabs.iter().position(|r| r.dragged())?;
    let at = ui.input(|i| i.pointer.interact_pos())?;
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    let to = tabs.iter().position(|r| r.rect.contains(egui::pos2(at.x, at.y.clamp(r.rect.top(), r.rect.bottom()))))?;
    let (width, there) = (tabs[from].rect.width(), tabs[to].rect);
    // Only once it would end up under the pointer: else it would be moved
    // back the next moment, and flicker.
    let settled = match from.cmp(&to) {
        std::cmp::Ordering::Less => at.x > there.right() - width,
        std::cmp::Ordering::Greater => at.x < there.left() + width,
        std::cmp::Ordering::Equal => false,
    };
    settled.then_some((from, to))
}

/// Terminals, then followed logs, then open files.
pub(super) fn pane_tabs(ui: &mut egui::Ui, s: &mut Session, shared: &Shared, settings: &Settings) -> Option<BarAct> {
    let mut act = None;
    ui.horizontal_wrapped(|ui| {
        let (mut close, mut show, mut beside, mut rename) = (None, None, None, None);
        let panes = s.panes();
        let mut placed: Vec<(Pane, egui::Response)> = Vec::new();
        for (pane, name) in &panes {
            let icon = match pane {
                Pane::Term(_) => "⌨",
                Pane::Log(_) => "📄",
                Pane::Editor(_) => "📝",
            };
            let selected = s.current() == Some(*pane);
            let id = egui::Id::new(("pane-tab", s.id, pane));
            let text = format!("{icon} {}", shorten(name, 34));
            let (r, closed) = tab(ui, id, selected, text, "Close (Ctrl+Shift+W)");
            let r = r.on_hover_text(s.pane_hint(*pane));
            if r.clicked() {
                show = Some(*pane);
            }
            if r.double_clicked() {
                act = Some(BarAct::Run(Cmd::Maximise));
            }
            if r.middle_clicked() || closed {
                close = Some(*pane);
            }
            r.context_menu(|ui| {
                let item = |ui: &mut egui::Ui, label: &str| {
                    let hit = ui.button(label).clicked();
                    if hit {
                        ui.close();
                    }
                    hit
                };
                if !selected && item(ui, "Show beside the current one") {
                    beside = Some(*pane);
                }
                if matches!(pane, Pane::Term(_)) && item(ui, "Rename…") {
                    rename = Some((*pane, name.clone()));
                }
                if let Pane::Editor(id) = pane
                    && let Some(path) = s.editors.iter().find(|e| e.id == *id).map(|e| e.session.path.clone())
                {
                    if item(ui, "Show in the file list") {
                        s.reveal(&path, shared);
                    }
                    if item(ui, "Copy path") {
                        ui.ctx().copy_text(path);
                    }
                }
                if item(ui, "Close") {
                    close = Some(*pane);
                }
            });
            placed.push((*pane, r));
        }
        // Each kind keeps to its own part of the row.
        for kind in [Pane::Term(0), Pane::Log(0), Pane::Editor(0)] {
            let same: Vec<egui::Response> = placed
                .iter()
                .filter(|(p, _)| std::mem::discriminant(p) == std::mem::discriminant(&kind))
                .map(|(_, r)| r.clone())
                .collect();
            if let Some((from, to)) = dragged(ui, &same) {
                s.move_pane(kind, from, to);
            }
        }
        if let Some(p) = show {
            s.show_pane(p);
        }
        if let Some(p) = beside {
            s.split = Some(p);
        }
        if rename.is_some() {
            s.renaming = rename;
        }
        if s.state == ConnState::Connected {
            let kind = if s.profile.lasting_terminals {
                "New lasting terminal: it keeps running if the connection drops"
            } else {
                "New terminal"
            };
            if ui.button("+ Terminal").on_hover_text(format!("{kind} (Ctrl+Shift+T)")).clicked() {
                s.open_terminal(shared, settings);
            }
            let menu = ui.menu_button("⏷", |ui| lasting::menu(ui, s, shared, settings));
            if menu.response.on_hover_text("More terminals, and the lasting ones on the server").clicked() {
                s.list_lasting(shared);
            }
        }
        if s.split.is_none()
            && let Some(Pane::Term(id)) = s.active
            && let Some(t) = s.terms.iter_mut().find(|t| t.id == id)
            && ui.available_width() > 90.0
        {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| t.term.tools_ui(ui));
        }
        if let Some(p) = close {
            s.close_pane(p);
        }
    });
    rename_ui(ui.ctx(), s);
    act
}

fn rename_ui(ctx: &egui::Context, s: &mut Session) {
    let who = Who::of(&s.profile);
    let Some((pane, name)) = &mut s.renaming else { return };
    let check = |n: &str| if n.chars().count() > 40 { Err("At most 40 characters".into()) } else { Ok(()) };
    let title = "Rename this terminal";
    if let Some(ok) = crate::browser::name_dialog(ctx, Some(&who), title, "Rename", name, check) {
        if ok
            && let Pane::Term(id) = *pane
            && let Some(t) = s.terms.iter_mut().find(|t| t.id == id)
        {
            // Left empty: back to its number.
            t.name = Some(name.trim().to_string()).filter(|n| !n.is_empty());
        }
        s.renaming = None;
    }
}

/// `name` in at most `most` characters: the start and the end stay, which
/// tell `nginx-frontend.conf` from `nginx-backend.conf`.
pub(super) fn shorten(name: &str, most: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= most {
        return name.into();
    }
    let end = most / 2;
    let start = most - end - 1;
    let text: String = chars[..start].iter().collect();
    format!("{text}…{}", chars[chars.len() - end..].iter().collect::<String>())
}

/// A server's name, shortened. Of a long host name the domain goes first: it
/// is the same for all of them, and what comes before tells them apart.
pub(super) fn shorten_server(name: &str, most: usize) -> String {
    if name.chars().count() <= most {
        return name.into();
    }
    match name.split_once('.') {
        Some((host, _)) if !name.contains(' ') && !host.is_empty() => {
            format!("{}…", shorten(host, most.saturating_sub(1)).trim_end_matches('…'))
        }
        _ => shorten(name, most),
    }
}

/// "2 transfers and a folder sync are running" for the bottom bar.
pub(super) fn busy_text(work: &[String]) -> Option<String> {
    match work {
        [] => None,
        [one] => Some(one.clone()),
        _ => Some(format!("{} running", count(work.len(), "task"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_server_names_stay_apart() {
        assert_eq!(shorten_server("web-1", 20), "web-1");
        let of = |n: u32| shorten_server(&format!("frontend-worker-{n:03}.internal.example.com"), 21);
        assert_eq!(of(7), "frontend-worker-007…");
        let tight = |n: u32| shorten_server(&format!("frontend-worker-{n:03}.internal.example.com"), 14);
        assert_ne!(tight(7), tight(8));
        assert!(tight(7).chars().count() <= 14);
        assert_eq!(shorten_server("The old one. Do not use", 11), "The o…t use");
    }

    #[test]
    fn long_names_keep_both_ends() {
        assert_eq!(shorten("nginx.conf", 34), "nginx.conf");
        let s = shorten("a-very-long-file-name-for-the-frontend.example.com.conf", 21);
        assert_eq!(s.chars().count(), 21);
        assert!(s.starts_with("a-very-lon") && s.ends_with(".com.conf"), "{s}");
    }
}
