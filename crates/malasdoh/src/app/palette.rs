//! Everything the menus do, each with its name and keys in one place; and
//! the command search (Ctrl+Shift+P) over those, the open tabs and files,
//! the saved connections and the snippets.

use egui::{Key, Modifiers, RichText};
use malasdoh_core::profile::{Profile, ProfileId};

use super::form::ProfileForm;
use super::{App, tabs};
use crate::bridge::SessionId;
use crate::session::{ConnState, Pane};
use crate::snippets::Use;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Cmd {
    NewConnection,
    FindConnection,
    Commands,
    ImportSshConfig,
    ImportPutty,
    ImportWinScp,
    Export,
    Import,
    Teleport,
    WireGuard,
    Settings,
    Quit,
    Connections,
    GoToFiles,
    Files,
    LocalFiles,
    Split,
    Maximise,
    LargerText,
    SmallerText,
    Larger,
    Smaller,
    NewTerminal,
    LastingTerminal,
    Compare,
    Backups,
    CloseTab,
    Forwards,
    Reconnect,
    Disconnect,
    CloseConnection,
    EditConnection,
    FindFiles,
    Sync,
    Patch,
    Root,
    RunOnMany,
    EditOnMany,
    TypeIntoMany,
    Snippets,
    Keys,
    Journal,
    Help,
    // Not in a menu: one per thing it goes to.
    Open(ProfileId),
    ShowTab(SessionId),
    ShowPane(SessionId, Pane),
    Snippet(usize),
}

/// Name, keys, and what it does if the name leaves that open.
type Info = (&'static str, &'static str, &'static str);

impl Cmd {
    /// Opens a window to work in.
    fn opens_window(self) -> bool {
        use Cmd::*;
        matches!(
            self,
            RunOnMany
                | EditOnMany
                | Sync
                | FindFiles
                | Patch
                | Journal
                | Snippets
                | Keys
                | Teleport
                | WireGuard
                | Settings
                | Help
        )
    }

    fn info(self) -> Info {
        match self {
            Cmd::NewConnection => ("New connection…", "Ctrl+N", ""),
            Cmd::FindConnection => ("Find a connection…", "Ctrl+Shift+K", ""),
            Cmd::Commands => ("All commands…", "Ctrl+Shift+P", "Search commands, open tabs and files, and connections"),
            Cmd::ImportSshConfig => ("Import from ~/.ssh/config", "", ""),
            Cmd::ImportPutty => ("Import from PuTTY", "", ""),
            Cmd::ImportWinScp => ("Import from WinSCP", "", "Its registry settings or WinSCP.ini"),
            Cmd::Export => ("Export connections…", "", "To one file, encrypted with a passphrase"),
            Cmd::Import => ("Import a MalasDoh export…", "", ""),
            Cmd::Teleport => ("Teleport…", "", "Log in to a Teleport cluster and use its servers"),
            Cmd::WireGuard => {
                ("WireGuard…", "", "Reach servers through a WireGuard tunnel of MalasDoh's own (no install, no admin)")
            }
            Cmd::Settings => ("Settings…", "", ""),
            Cmd::Quit => ("Quit", "", ""),
            Cmd::Connections => ("Connection list", "", "Show or hide it"),
            Cmd::GoToFiles => {
                ("Go to the files", "Ctrl+Shift+E", "The arrow keys then work in the list; again to go back")
            }
            Cmd::Files => ("Server's files", "", "Show or hide the file list"),
            Cmd::LocalFiles => ("This computer's files", "", "Show or hide them beside the server's"),
            Cmd::Split => ("Split", "", "Two terminals or files side by side"),
            Cmd::Maximise => ("Maximise", "Ctrl+Shift+M", "Only the terminal or file, and back"),
            Cmd::LargerText => ("Larger terminal and editor text", "", ""),
            Cmd::SmallerText => ("Smaller terminal and editor text", "", ""),
            Cmd::Larger => ("Larger interface", "Ctrl++", "Everything; Ctrl+0 for the usual size"),
            Cmd::Smaller => ("Smaller interface", "Ctrl+-", "Everything; Ctrl+0 for the usual size"),
            Cmd::NewTerminal => ("New terminal", "Ctrl+Shift+T", ""),
            Cmd::LastingTerminal => ("New lasting terminal", "", "Goes on when the connection drops (tmux or screen)"),
            Cmd::Compare => ("Compare this file with…", "", "A backup, a file on this computer or on another server"),
            Cmd::Backups => ("Backups of this file…", "", "Earlier versions, to look at or restore"),
            Cmd::CloseTab => ("Close this terminal or file", "Ctrl+Shift+W", ""),
            Cmd::Forwards => ("Port forwards…", "", "-L, -R and SOCKS"),
            Cmd::Reconnect => ("Reconnect", "", ""),
            Cmd::Disconnect => ("Disconnect", "", ""),
            Cmd::CloseConnection => ("Close this connection", "", ""),
            Cmd::EditConnection => ("Edit this connection…", "", ""),
            Cmd::FindFiles => ("Find files on the server…", "", "By name or contents"),
            Cmd::Sync => ("Sync with a folder on this computer…", "", ""),
            Cmd::Patch => ("Apply a patch…", "", ""),
            Cmd::Root => ("Browse files as root…", "", "With sudo; again to stop"),
            Cmd::RunOnMany => ("Run a command on many servers…", "", ""),
            Cmd::EditOnMany => {
                ("Edit a file on many servers…", "", "Change it once, see what it does on each server, then save")
            }
            Cmd::TypeIntoMany => {
                ("Type into several terminals…", "", "What you type in one also goes to the servers you tick")
            }
            Cmd::Snippets => ("Edit snippets…", "", "Commands you use often"),
            Cmd::Keys => ("SSH keys…", "", "Make a key, and put it on a server (like ssh-copy-id)"),
            Cmd::Journal => ("Change history…", "", "Every file saved from MalasDoh, with what changed"),
            Cmd::Help => ("Keyboard shortcuts…", "F1", ""),
            Cmd::Open(_) | Cmd::ShowTab(_) | Cmd::ShowPane(..) | Cmd::Snippet(_) => ("", "", ""),
        }
    }
}

/// Every command with a fixed name, in the order of an empty search.
const ALL: &[Cmd] = &[
    Cmd::NewTerminal,
    Cmd::LastingTerminal,
    Cmd::Maximise,
    Cmd::Split,
    Cmd::Compare,
    Cmd::Backups,
    Cmd::GoToFiles,
    Cmd::Files,
    Cmd::LocalFiles,
    Cmd::Connections,
    Cmd::FindFiles,
    Cmd::Sync,
    Cmd::Patch,
    Cmd::Root,
    Cmd::Forwards,
    Cmd::CloseTab,
    Cmd::EditConnection,
    Cmd::Reconnect,
    Cmd::Disconnect,
    Cmd::CloseConnection,
    Cmd::NewConnection,
    Cmd::RunOnMany,
    Cmd::EditOnMany,
    Cmd::TypeIntoMany,
    Cmd::Snippets,
    Cmd::Keys,
    Cmd::Journal,
    Cmd::LargerText,
    Cmd::SmallerText,
    Cmd::Larger,
    Cmd::Smaller,
    Cmd::ImportSshConfig,
    Cmd::ImportPutty,
    Cmd::ImportWinScp,
    Cmd::Import,
    Cmd::Export,
    Cmd::Teleport,
    Cmd::WireGuard,
    Cmd::Settings,
    Cmd::Help,
    Cmd::Quit,
];

/// The search box, while it is open.
#[derive(Default)]
pub(super) struct Palette {
    text: String,
    at: usize,
}

struct Item {
    cmd: Cmd,
    name: String,
    /// On the right: its keys, or what kind of thing it is.
    side: String,
}

/// How well `name` answers `text`: every word has to be in it; lower is
/// better, with names that start with the text first.
/// What else people call it, for the search.
fn also(c: Cmd) -> &'static str {
    match c {
        Cmd::NewConnection => "add host server session",
        Cmd::NewTerminal => "shell console tab",
        Cmd::LastingTerminal => "persistent tmux screen detach attach",
        Cmd::Compare => "diff difference",
        Cmd::Backups => "undo restore previous versions rollback",
        Cmd::Forwards => "tunnel socks proxy",
        Cmd::EditConnection => "settings properties host",
        Cmd::Disconnect | Cmd::CloseConnection => "log out exit",
        Cmd::RunOnMany => "cluster ansible parallel",
        Cmd::TypeIntoMany => "broadcast multiexec cluster ssh",
        Cmd::Snippets => "macros scripts",
        Cmd::Keys => "generate keygen id_ed25519 public private",
        Cmd::Journal => "undo restore backup log audit",
        Cmd::Settings => "preferences options theme light dark font colours colors",
        Cmd::Root => "sudo administrator",
        Cmd::Maximise => "zoom full screen",
        Cmd::Sync => "mirror synchronise rsync",
        Cmd::FindFiles => "search grep locate",
        Cmd::LargerText | Cmd::SmallerText => "font size zoom",
        Cmd::Larger | Cmd::Smaller => "scale zoom dpi",
        Cmd::Export | Cmd::Import => "backup move computer",
        Cmd::Help => "hotkeys keybindings",
        Cmd::LocalFiles => "local dual pane",
        _ => "",
    }
}

fn rank(name: &str, side: &str, text: &str) -> Option<usize> {
    let (name, text) = (name.to_lowercase(), text.trim().to_lowercase());
    let all = format!("{name} {}", side.to_lowercase());
    if !text.split_whitespace().all(|w| all.contains(w)) {
        return None;
    }
    Some(if name.starts_with(&text) {
        0
    } else if text.split_whitespace().all(|t| name.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(t))) {
        // "edit on" is more "Edit a file on many servers" than "Edit connection".
        1
    } else if name.contains(&text) {
        2
    } else {
        3
    })
}

impl App {
    /// A menu row for `cmd`.
    pub(super) fn item(&mut self, ui: &mut egui::Ui, cmd: Cmd) {
        let (name, keys, hint) = cmd.info();
        let on = match cmd {
            Cmd::Connections => Some(self.layout.list_shown() && !self.layout.maximised),
            Cmd::Files => Some(self.layout.show_files && !self.layout.maximised),
            Cmd::LocalFiles => Some(self.shown().is_some_and(|s| s.local.is_some()) && !self.layout.maximised),
            Cmd::Split => Some(self.shown().is_some_and(|s| s.split.is_some())),
            Cmd::Maximise => Some(self.layout.maximised),
            _ => None,
        };
        let button = match on {
            Some(on) => egui::Button::selectable(on, name),
            None => egui::Button::new(name),
        };
        let r = ui.add_enabled(self.can(cmd), button.shortcut_text(keys));
        let r = if hint.is_empty() { r } else { r.on_hover_text(hint) };
        if r.clicked() {
            self.run(ui.ctx(), cmd);
            ui.close();
        }
    }

    /// The size of everything. Kept.
    pub(super) fn set_scale(&mut self, to: f32) {
        self.settings.scale = ((to * 10.0).round() / 10.0).clamp(0.7, 2.5);
        if let Err(e) = self.settings.save(&self.shared.paths.settings_file()) {
            self.notify(format!("Could not save settings: {e:#}"), true);
        }
    }

    fn shown(&self) -> Option<&crate::session::Session> {
        self.active.and_then(|id| self.sessions.iter().find(|s| s.id == id))
    }

    /// Whether it makes sense now.
    fn can(&self, cmd: Cmd) -> bool {
        let s = self.active.and_then(|id| self.sessions.iter().find(|s| s.id == id));
        let up = s.is_some_and(|s| s.state == ConnState::Connected);
        match cmd {
            Cmd::NewTerminal | Cmd::FindFiles | Cmd::Sync | Cmd::Patch | Cmd::Root | Cmd::Disconnect => up,
            Cmd::LastingTerminal => up,
            Cmd::Compare | Cmd::Backups => up && s.is_some_and(|s| matches!(s.current(), Some(Pane::Editor(_)))),
            Cmd::Split | Cmd::CloseTab => s.is_some_and(|s| s.active.is_some()),
            Cmd::Maximise | Cmd::GoToFiles | Cmd::Files | Cmd::LocalFiles => s.is_some() && !self.compact,
            Cmd::Forwards | Cmd::CloseConnection | Cmd::EditConnection => s.is_some(),
            Cmd::Reconnect => s.is_some_and(|s| matches!(s.state, ConnState::Failed { .. } | ConnState::Disconnected)),
            Cmd::TypeIntoMany => self.sessions.iter().filter(|s| s.state == ConnState::Connected).count() > 1,
            _ => true,
        }
    }

    pub(super) fn run(&mut self, ctx: &egui::Context, cmd: Cmd) {
        if cmd.opens_window() {
            // What is typed next is for the window, not the terminal behind it.
            ctx.memory_mut(|m| m.focused().into_iter().for_each(|id| m.surrender_focus(id)));
        }
        let (shared, settings) = (self.shared.clone(), self.settings.clone());
        let active = self.active;
        let session = active.and_then(|id| self.sessions.iter_mut().find(|s| s.id == id));
        use crate::browser::Action as A;
        match cmd {
            Cmd::NewConnection => self.form = Some(ProfileForm::new(Profile::default(), true)),
            Cmd::FindConnection => {
                self.layout.maximised = false;
                self.layout.show_list(true);
                let end = self.filter.chars().count();
                crate::shortcut::focus_select(ctx, egui::Id::new(super::shortcuts::SEARCH_ID), end);
            }
            Cmd::Commands => self.palette = Some(Palette::default()),
            Cmd::ImportSshConfig => self.import_ssh_config(),
            Cmd::ImportPutty => self.add_imported(malasdoh_core::import::putty(), "PuTTY"),
            Cmd::ImportWinScp => self.add_imported(malasdoh_core::import::winscp(), "WinSCP"),
            Cmd::Export => self.start_export(),
            Cmd::Import => self.start_import(),
            Cmd::Teleport => self.teleport_win.open = true,
            Cmd::WireGuard => self.wg_win.open = true,
            Cmd::Settings => self.show_settings = true,
            Cmd::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Cmd::Connections => {
                self.layout.show_list(self.layout.maximised || !self.layout.list_shown());
                self.layout.maximised = false;
            }
            Cmd::GoToFiles => {
                let Some(s) = session else { return };
                if self.layout.maximised || !self.layout.show_files {
                    self.layout.maximised = false;
                    self.layout.show_files = true;
                    s.focus_list(ctx, crate::session::List::Server);
                } else {
                    s.next_list(ctx);
                }
                self.side_sel.focused = false;
            }
            Cmd::Files => {
                self.layout.show_files = self.layout.maximised || !self.layout.show_files;
                self.layout.maximised = false;
                // A click on the button took the keyboard away.
                session.into_iter().for_each(|s| s.focus_current());
            }
            Cmd::LocalFiles => {
                let Some(s) = session else { return };
                match s.local.take() {
                    Some(l) if !self.layout.maximised => self.last_local_dir = Some(l.path),
                    Some(l) => s.local = Some(l),
                    None => s.local = Some(crate::local::LocalBrowser::new(self.last_local_dir.clone())),
                }
                self.layout.maximised = false;
            }
            Cmd::Split => session.into_iter().for_each(|s| s.toggle_split(&shared, &settings)),
            Cmd::Maximise => {
                self.layout.maximised = !self.layout.maximised;
                session.into_iter().for_each(|s| s.focus_current());
            }
            Cmd::Larger => self.set_scale(self.settings.scale + 0.1),
            Cmd::Smaller => self.set_scale(self.settings.scale - 0.1),
            Cmd::LargerText | Cmd::SmallerText => {
                let step = if cmd == Cmd::LargerText { 1.0 } else { -1.0 };
                for size in [&mut self.settings.terminal_font_size, &mut self.settings.editor_font_size] {
                    *size = (*size + step).clamp(8.0, 32.0);
                }
                if let Err(e) = self.settings.save(&self.shared.paths.settings_file()) {
                    self.notify(format!("Could not save settings: {e:#}"), true);
                }
            }
            Cmd::NewTerminal => session.into_iter().for_each(|s| s.open_terminal(&shared, &settings)),
            Cmd::LastingTerminal => session.into_iter().for_each(|s| s.open_lasting_terminal(None, &shared, &settings)),
            Cmd::Compare | Cmd::Backups => {
                use crate::editor::EditorAction as E;
                if let Some(s) = session
                    && let Some(Pane::Editor(id)) = s.current()
                {
                    let act = if cmd == Cmd::Compare { E::Compare } else { E::Backups };
                    s.editor_action(id, act, &shared, &settings);
                }
            }
            Cmd::CloseTab => session.into_iter().for_each(|s| s.close_active()),
            Cmd::Forwards => session.into_iter().for_each(|s| s.forwards.open = !s.forwards.open),
            Cmd::FindFiles => session.into_iter().for_each(|s| s.browser_action(A::OpenFind, &shared, &settings)),
            Cmd::Sync => session.into_iter().for_each(|s| s.browser_action(A::OpenSync, &shared, &settings)),
            Cmd::Patch => session.into_iter().for_each(|s| s.browser_action(A::OpenPatch, &shared, &settings)),
            Cmd::Root => session.into_iter().for_each(|s| s.toggle_root(&shared)),
            Cmd::Reconnect => active.into_iter().for_each(|id| self.tab_act(tabs::Act::Reconnect(id))),
            Cmd::Disconnect => active.into_iter().for_each(|id| self.tab_act(tabs::Act::Disconnect(id))),
            Cmd::CloseConnection => active.into_iter().for_each(|id| self.tab_act(tabs::Act::Close(id))),
            Cmd::EditConnection => active.into_iter().for_each(|id| self.tab_act(tabs::Act::Edit(id))),
            Cmd::RunOnMany => self.multi.open = true,
            Cmd::EditOnMany => {
                // With the file in front, unless another's edits are there.
                let front = session.and_then(|s| {
                    let Some(Pane::Editor(id)) = s.current() else { return None };
                    let e = s.editors.iter().find(|e| e.id == id)?;
                    Some((e.session.path.clone(), s.profile.id, e.access.is_sudo()))
                });
                self.multi_edit.open = true;
                if let Some((path, from, sudo)) = front
                    && self.multi_edit.unsaved().is_none()
                {
                    self.multi_edit.show_with(path, from, sudo);
                }
            }
            // Only the one in front: the others are for you to add.
            Cmd::TypeIntoMany => self.broadcast = Some(active.into_iter().collect()),
            Cmd::Snippets => self.show_snippets = true,
            Cmd::Keys => self.keys_win.show(self.active),
            Cmd::Journal => self.journal_win.show(&self.journal, None),
            Cmd::Help => self.show_keys_help = true,
            Cmd::Open(id) => self.open(id),
            Cmd::ShowTab(id) => self.tab_act(tabs::Act::Show(id)),
            Cmd::ShowPane(id, pane) => {
                if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
                    s.show_pane(pane);
                }
                self.tab_act(tabs::Act::Show(id));
            }
            Cmd::Snippet(i) => {
                if let Some(sn) = self.snippets.snippets.get(i).cloned() {
                    let profile = session.map(|s| s.profile.id);
                    self.use_snippet(active, profile, sn, Use::Insert, Vec::new());
                }
            }
        }
    }

    /// What `text` finds, best first.
    fn found(&self, text: &str) -> Vec<Item> {
        let mut all: Vec<(usize, Item)> = Vec::new();
        let mut add = |cmd: Cmd, name: String, side: String, more: &str| {
            if let Some(r) = rank(&name, &format!("{side} {more}"), text) {
                all.push((r, Item { cmd, name, side }));
            }
        };
        for s in &self.sessions {
            let on = s.profile.display_name();
            if self.active != Some(s.id) {
                add(Cmd::ShowTab(s.id), on.clone(), "open connection".into(), &s.profile.destination());
            }
            for (pane, name) in s.panes() {
                if self.active != Some(s.id) || s.active != Some(pane) {
                    add(Cmd::ShowPane(s.id, pane), name, format!("open on {on}"), "");
                }
            }
        }
        for &c in ALL.iter().filter(|c| self.can(**c)) {
            let (name, keys, hint) = c.info();
            add(c, name.into(), keys.into(), &format!("{hint} {}", also(c)));
        }
        // With nothing typed, a long list of these would bury the rest.
        if !text.trim().is_empty() {
            for p in &self.profiles.profiles {
                if !self.sessions.iter().any(|s| s.profile.id == p.id) {
                    let env = p.environment().map(|e| format!("{} · ", e.label)).unwrap_or_default();
                    let more = format!("connect {} {}", p.group, p.notes);
                    add(Cmd::Open(p.id), p.display_name(), format!("{env}{}", p.destination()), &more);
                }
            }
            if self.active.is_some() {
                for (i, s) in self.snippets.snippets.iter().enumerate() {
                    add(Cmd::Snippet(i), format!("Type snippet: {}", s.name), String::new(), &s.command);
                }
            }
        }
        all.sort_by_key(|(r, _)| *r);
        all.into_iter().map(|(_, i)| i).collect()
    }

    pub(super) fn palette_ui(&mut self, ctx: &egui::Context) {
        let Some(mut p) = self.palette.take() else { return };
        let found = self.found(&p.text);
        let mut chosen = None;
        let mut close = false;
        let width = (ctx.content_rect().width() - 32.0).min(600.0);
        let area = egui::Modal::default_area(egui::Id::new("commands"))
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 60.0));
        let shown = egui::Modal::new(egui::Id::new("commands")).area(area).show(ctx, |ui| {
            ui.set_width(width);
            let step = ui.input_mut(|i| {
                let down = i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown) as isize;
                down - i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp) as isize
            });
            let enter = crate::dlg::enter(ui, false);
            close = crate::dlg::escape(ui);
            let id = ui.id().with("text");
            let r = ui.add(
                egui::TextEdit::singleline(&mut p.text)
                    .id(id)
                    .hint_text("A command, an open file, or a connection")
                    .desired_width(f32::INFINITY),
            );
            r.request_focus();
            if r.changed() {
                p.at = 0;
            }
            let last = found.len().saturating_sub(1);
            p.at = p.at.min(last).saturating_add_signed(step).min(last);
            ui.add_space(4.0);
            if found.is_empty() {
                let hint = if self.active.is_none() {
                    "Nothing matches. Some commands need an open connection."
                } else {
                    "Nothing matches."
                };
                ui.label(RichText::new(hint).weak());
            }
            // Whole rows on a low screen too.
            let most = (ctx.content_rect().height() - 130.0).clamp(80.0, 380.0);
            egui::ScrollArea::vertical().max_height(most).min_scrolled_height(most).auto_shrink([false, true]).show(
                ui,
                |ui| {
                    ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                        for (i, it) in found.iter().enumerate() {
                            let b = egui::Button::selectable(i == p.at, &it.name)
                                .right_text(RichText::new(&it.side).weak())
                                .truncate();
                            let r = ui.add(b);
                            if i == p.at && step != 0 {
                                r.scroll_to_me(None);
                            }
                            if r.clicked() || (enter && i == p.at) {
                                chosen = Some(it.cmd);
                            }
                        }
                    });
                },
            );
        });
        match chosen {
            Some(cmd) => self.run(ctx, cmd),
            None if close || shown.should_close() => {}
            None => self.palette = Some(p),
        }
        if self.palette.is_none() && chosen.is_none_or(|c| c != Cmd::FindConnection && !c.opens_window()) {
            // Back to the terminal or file, which had the keyboard before.
            if let Some(s) = self.active.and_then(|id| self.sessions.iter_mut().find(|s| s.id == id)) {
                s.focus_current();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_words_come_before_parts_of_words() {
        let r = |name| rank(name, "", "edit on");
        assert!(r("Edit a file on many servers…") < r("Edit connection…"));
        assert!(r("Edit connection…").is_some());
    }

    #[test]
    fn names_that_start_with_the_text_come_first() {
        let r = |name: &str, text: &str| rank(name, "", text);
        assert_eq!(r("Split", "sp"), Some(0));
        assert_eq!(r("Edit snippets…", "sn"), Some(1));
        assert_eq!(r("Edit snippets…", "nipp"), Some(2));
        assert_eq!(r("Edit a file on many servers…", "many edit"), Some(1));
        assert_eq!(r("Split", "splat"), None);
        assert_eq!(rank("web-1", "Production · root@10.0.0.1", "prod web"), Some(3));
    }

    #[test]
    fn every_command_has_a_name_of_its_own() {
        let mut names: Vec<&str> = ALL.iter().map(|c| c.info().0).collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert!(names.len() == n && !names.contains(&""));
    }
}
