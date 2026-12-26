//! The remote file browser. It only draws and collects intent; the session
//! carries out each [`Action`] on the connection.

use crate::dlg::count;
use crate::identity::Who;
use crate::listsel::KeyAction;
use egui::{Align, Layout, RichText, Sense};
use malasdoh_core::commands::Archive;
use malasdoh_core::sftp::{self, EntryKind, RemoteEntry, human_size, mode_string};

#[derive(Debug, Clone)]
pub enum Action {
    Navigate(String),
    Refresh,
    OpenSync,
    /// Copy to a folder on another connected server.
    CopyToServer(Vec<String>),
    /// Compare two files, or one with something the user picks.
    Compare(Vec<String>),
    /// Show this file's saves in the change journal.
    History(String),
    /// Change this file on several servers at once.
    EditMany(String),
    Edit {
        path: String,
        sudo: bool,
    },
    ExternalEdit(String),
    Download(Vec<String>),
    UploadPick,
    Upload(Vec<std::path::PathBuf>),
    /// Into this folder rather than the one shown.
    UploadInto(Vec<std::path::PathBuf>, String),
    /// To another folder of the same server.
    Relocate {
        paths: Vec<String>,
        to: String,
        copy: bool,
    },
    /// A copy next to it.
    Duplicate(String),
    Mkdir(String),
    NewFile(String),
    Rename {
        from: String,
        to: String,
    },
    Delete(Vec<String>),
    Chmod {
        files: Vec<String>,
        dirs: Vec<String>,
        /// For files, and for folders; none leaves them as they are.
        modes: [Option<u32>; 2],
        recursive: bool,
    },
    /// Type `cd` into the terminal that is open.
    CdInTerminal(String),
    /// A new terminal in this folder.
    TerminalHere(String),
    /// Show the folder the terminal is in.
    TerminalFolder(String),
    ShowBackups(String),
    Chown {
        paths: Vec<String>,
        owner: String,
        recursive: bool,
        sudo: bool,
    },
    Symlink {
        target: String,
        link: String,
    },
    Extract(String),
    Compress {
        names: Vec<String>,
        out: String,
        kind: Archive,
    },
    /// Follow a file as it grows.
    Follow {
        path: String,
        sudo: bool,
    },
    OpenFind,
    /// Add or remove the current folder from this connection's bookmarks.
    ToggleBookmark(String),
    /// Browse as root (SFTP through sudo), or back to your own user.
    ToggleRoot,
    OpenPatch,
    /// Pause, resume or cancel a row of the transfer queue.
    Queue(crate::queue::Control),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Name,
    Size,
    Modified,
}

#[derive(Default)]
enum Dialog {
    #[default]
    None,
    Rename {
        from: String,
        name: String,
    },
    /// `dir` is where the dialog was opened: following the terminal may have
    /// moved the list on since.
    NewFolder {
        dir: String,
        name: String,
    },
    NewFile {
        dir: String,
        name: String,
    },
    Chmod(Box<Modes>),
    ConfirmDelete(Vec<String>),
    /// Move or copy to another folder.
    Relocate {
        paths: Vec<String>,
        to: String,
    },
    Owner {
        paths: Vec<String>,
        owner: String,
        recursive: bool,
        sudo: bool,
        has_dir: bool,
    },
    Symlink {
        dir: String,
        name: String,
        target: String,
    },
    Compress {
        names: Vec<String>,
        out: String,
        kind: Archive,
    },
}

/// The list as shown. Kept from frame to frame: filtering and sorting a
/// folder of many thousands takes longer than a frame.
#[derive(Default)]
struct Rows {
    /// What it was made for: the listing, the filter, hidden files, the order.
    of: (u64, String, bool, SortBy, bool),
    list: Vec<RemoteEntry>,
    paths: Vec<String>,
}

/// What is selected, for a list of many thousands.
#[derive(Default)]
struct Picked {
    of: (u64, Vec<String>),
    set: std::collections::HashSet<String>,
    first: Option<RemoteEntry>,
    bytes: u64,
}

#[derive(Default)]
pub struct Browser {
    rows: std::rc::Rc<Rows>,
    picked: std::rc::Rc<Picked>,
    /// Counts the listings.
    listing: u64,
    pub path: String,
    path_input: String,
    pub entries: Vec<RemoteEntry>,
    pub loading: bool,
    pub error: Option<String>,
    /// Shown under the toolbar, e.g. that files go through shell commands.
    pub note: Option<String>,
    sel: crate::listsel::Selection<String>,
    /// The list's scroll offset and height last frame, for keeping the
    /// keyboard's row in view.
    list_view: (f32, f32),
    filter: String,
    show_hidden: bool,
    back: Vec<String>,
    /// Where Back came from, for Forward.
    forward: Vec<String>,
    /// A Back (`true`) or Forward navigation in flight, and its target, so it
    /// is not recorded as a new visit (and is put back if it fails).
    going: Option<(bool, String)>,
    dialog: Dialog,
    pub transfers: crate::queue::Queue,
    /// The folder a drag is over.
    drop_into: Option<String>,
    /// The owning session, for drag and drop.
    pub session: crate::bridge::SessionId,
    sort: SortBy,
    descending: bool,
    /// This connection's saved folders.
    /// The folder of this computer shown beside this one.
    pub local_dir: Option<String>,
    pub bookmarks: Vec<String>,
    /// Select this entry once its folder is listed ("show in browser").
    pub reveal: Option<String>,
    /// Files are being handled as root; double-click edits as root too.
    pub root: bool,
    /// Switching to or from root is under way.
    pub root_pending: bool,
    /// The folder the terminal shown says it is in, if it does.
    pub terminal_dir: Option<String>,
}

/// Why a file list is empty, and what to do about it. `of`: how many items the
/// folder has, and how many of them are hidden files.
pub fn empty_list(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    of: (usize, usize),
    loading: bool,
    filter: &mut String,
    show_hidden: &mut bool,
) {
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect.shrink(12.0)), |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(16.0);
            if loading {
                ui.label("Loading…");
            } else if of.0 == 0 {
                ui.label("This folder is empty.");
            } else if !filter.is_empty() {
                ui.label(format!("Nothing here matches \"{filter}\"."));
                if ui.button("Clear the filter").clicked() {
                    filter.clear();
                }
            } else {
                ui.label(format!("Only {} here.", count(of.1, "hidden file")));
                if ui.button("Show hidden files").clicked() {
                    *show_hidden = true;
                }
            }
        });
    });
}

impl Browser {
    /// The list has the keyboard.
    pub fn has_keyboard(&self) -> bool {
        self.sel.focused
    }

    pub fn take_keyboard(&mut self) {
        self.sel.focused = true;
    }

    pub fn drop_keyboard(&mut self) {
        self.sel.focused = false;
    }

    pub fn new(session: crate::bridge::SessionId) -> Self {
        Self { session, ..Default::default() }
    }

    pub fn set_listing(&mut self, path: String, result: Result<Vec<RemoteEntry>, String>) {
        self.loading = false;
        match result {
            Ok(entries) => {
                if path != self.path && !self.path.is_empty() {
                    let here = std::mem::take(&mut self.path);
                    match self.going.take() {
                        Some((true, _)) => self.forward.push(here),
                        Some((false, _)) => self.back.push(here),
                        None => {
                            self.back.push(here);
                            self.forward.clear();
                        }
                    }
                    if self.back.len() > 50 {
                        self.back.remove(0);
                    }
                }
                self.going = None;
                self.entries = entries;
                self.listing += 1;
                self.path_input = path.clone();
                self.path = path;
                self.error = None;
                if !self.sel.selected.is_empty() {
                    let there: std::collections::HashSet<&str> = self.entries.iter().map(|e| e.path.as_str()).collect();
                    self.sel.retain(|s| there.contains(s.as_str()));
                }
                if let Some(r) = self.reveal.take()
                    && self.entries.iter().any(|e| e.path == r)
                {
                    self.sel.only(&r);
                }
            }
            Err(e) => {
                match self.going.take() {
                    Some((true, to)) => self.back.push(to),
                    Some((false, to)) => self.forward.push(to),
                    None => {}
                }
                // What was typed stays, to be corrected.
                self.error = Some(e);
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, who: &Who, confirm_delete: bool) -> Vec<Action> {
        let mut actions = Vec::new();
        // With width to spare (a phone on its side has no height to), two rows
        // instead of four.
        let wide = ui.available_width() >= 640.0;
        self.path_row(ui, wide, &mut actions);
        if wide {
            ui.horizontal(|ui| {
                self.filter_ui(ui, &mut actions);
                ui.separator();
                self.action_buttons(ui, &mut actions);
            });
        } else {
            ui.horizontal_wrapped(|ui| self.filter_ui(ui, &mut actions));
            self.action_row(ui, &mut actions);
        }
        if let Some(n) = &self.note {
            ui.label(RichText::new(n).weak().small());
        }
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.separator();

        for c in self.transfers.ui(ui, self.session) {
            actions.push(Action::Queue(c));
        }

        self.update_rows();
        let rows = self.rows.clone();
        let (visible, order) = (&rows.list, &rows.paths);
        let cols = Columns::new(ui, self.sort);
        self.header_ui(ui, &cols, visible.len());

        // Rows a finger can hit on a touch screen.
        let pad = if crate::look::is_touch(ui.ctx()) { 18.0 } else { 4.0 };
        let row_h = ui.text_style_height(&egui::TextStyle::Body) + pad;
        // The list's keys (once it was clicked): Ctrl+A, arrows, Enter, Delete, F2, Backspace.
        let (key, scroll_to) = self.sel.keys(ui.ctx(), order, |p| sftp::file_name(p).to_string());
        match key {
            Some(KeyAction::Open(p)) => match visible.iter().find(|e| e.path == p) {
                Some(e) if e.is_dir_like() => actions.push(Action::Navigate(p)),
                Some(_) => actions.push(Action::Edit { path: p, sudo: self.root }),
                None => {}
            },
            Some(KeyAction::Send) => actions.push(Action::Download(self.sel.selected.clone())),
            Some(KeyAction::Delete) => self.dialog = Dialog::ConfirmDelete(self.sel.selected.clone()),
            Some(KeyAction::Rename(p)) => {
                self.dialog = Dialog::Rename { name: sftp::file_name(&p).to_string(), from: p };
            }
            Some(KeyAction::Parent) if self.path != "/" && !self.path.is_empty() => {
                actions.push(Action::Navigate(sftp::parent(&self.path)));
            }
            Some(KeyAction::Back) => self.history(false, &mut actions),
            Some(KeyAction::Forward) => self.history(true, &mut actions),
            Some(KeyAction::Refresh) => actions.push(Action::Refresh),
            Some(KeyAction::FocusPath) => {
                self.sel.focused = false;
                crate::shortcut::focus_select(
                    ui.ctx(),
                    egui::Id::new(("path", self.session)),
                    self.path_input.chars().count(),
                );
            }
            Some(KeyAction::FocusFilter) => {
                self.sel.focused = false;
                crate::shortcut::focus_select(
                    ui.ctx(),
                    egui::Id::new(("filter", self.session)),
                    self.filter.chars().count(),
                );
            }
            Some(KeyAction::NewFolder) if !self.path.is_empty() => {
                self.dialog = Dialog::NewFolder { dir: self.path.clone(), name: String::new() }
            }
            Some(KeyAction::Copy) => ui.ctx().copy_text(self.sel.selected.join("\n")),
            _ => {}
        }
        // Each folder keeps its own place in the list, for Back.
        let area = egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt(("files", &self.path));
        let mut view = self.list_view;
        let pane = crate::listsel::rows(ui, area, (row_h, visible.len()), scroll_to, &mut view, |ui, range| {
            for e in &visible[range] {
                self.row_ui(ui, e, order, row_h, &cols, &mut actions);
            }
        });
        if visible.is_empty() {
            let hidden = self.entries.iter().filter(|e| e.name.starts_with('.')).count();
            let loading = self.path.is_empty() || (self.loading && self.entries.is_empty());
            let of = (self.entries.len(), hidden);
            empty_list(ui, pane, of, loading, &mut self.filter, &mut self.show_hidden);
        }
        self.list_view = view;
        self.sel.track_focus(ui, pane);
        self.sel.mark_focus(ui, pane);
        // Files dragged from this computer (its pane, or another program)
        // upload into this folder; say so before they are let go.
        let into = pane;
        let drop = ui.interact(into, egui::Id::new(("remote-drop", self.session)), Sense::hover());
        let outside = ui.input(|i| i.raw.hovered_files.len());
        let inside = drop.dnd_hover_payload::<crate::local::LocalDrag>().map(|p| p.0.len());
        if let Some(n) = inside.or((outside > 0).then_some(outside)) {
            let s = crate::look::sem(ui.ctx());
            let painter = ui.painter();
            painter.rect_stroke(into, 4.0, egui::Stroke::new(2.0, s.accent), egui::StrokeKind::Inside);
            let dir = match self.drop_into.take() {
                Some(name) => sftp::join(&self.path, &name),
                None => self.path.clone(),
            };
            let text = format!("Upload {} to {}\n{dir}", count(n, "item"), who.name);
            let font = egui::TextStyle::Body.resolve(ui.style());
            let galley = painter.layout(text, font, ui.visuals().strong_text_color(), into.width() - 24.0);
            // At the bottom: the folders above can be dropped on.
            let at = egui::Rect::from_center_size(
                into.center_bottom() - egui::vec2(0.0, galley.size().y / 2.0 + 14.0),
                galley.size() + egui::vec2(20.0, 12.0),
            );
            painter.rect(at, 4.0, ui.visuals().panel_fill, egui::Stroke::new(1.0, s.accent), egui::StrokeKind::Inside);
            painter.galley(at.center() - galley.size() / 2.0, galley, ui.visuals().strong_text_color());
        }
        if let Some(p) = drop.dnd_release_payload::<crate::local::LocalDrag>() {
            actions.push(Action::Upload(p.0.clone()));
        }
        let dropped: Vec<_> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            actions.push(Action::Upload(dropped));
        }

        self.dialog_ui(ui.ctx(), who, confirm_delete, &mut actions);
        actions
    }

    fn filter_ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .id(egui::Id::new(("filter", self.session)))
                .hint_text(if crate::look::is_touch(ui.ctx()) { "Filter" } else { "Filter (Ctrl+F)" })
                .desired_width(110.0),
        );
        if !self.filter.is_empty() && ui.small_button("✖").on_hover_text("Clear the filter").clicked() {
            self.filter.clear();
        }
        ui.checkbox(&mut self.show_hidden, "Hidden").on_hover_text("Files whose name starts with a dot");
        self.root_state(ui, actions);
    }

    fn path_row(&mut self, ui: &mut egui::Ui, wide: bool, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            if ui.add_enabled(!self.back.is_empty(), egui::Button::new("⬅")).on_hover_text("Back (Alt+Left)").clicked()
            {
                self.history(false, actions);
            }
            if ui
                .add_enabled(!self.forward.is_empty(), egui::Button::new("➡"))
                .on_hover_text("Forward (Alt+Right)")
                .clicked()
            {
                self.history(true, actions);
            }
            let up = !self.path.is_empty() && self.path != "/";
            if ui.add_enabled(up, egui::Button::new("⬆")).on_hover_text("Parent folder (Alt+Up or Backspace)").clicked()
            {
                actions.push(Action::Navigate(sftp::parent(&self.path)));
            }
            if ui.button("⟳").on_hover_text("Refresh (F5)").clicked() {
                actions.push(Action::Refresh);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.folders_menu(ui, actions);
                if wide {
                    self.path_box(ui, actions);
                }
            });
        });
        // The path is what one looks for: where it is narrow, it has a line of
        // its own.
        if !wide {
            self.path_box(ui, actions);
        }
    }

    /// Saved folders, the ones visited lately, and each folder above.
    fn folders_menu(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let here = self.path.clone();
        let marked = self.bookmarks.contains(&here);
        let star = if marked { "★ ⏷" } else { "☆ ⏷" };
        ui.menu_button(star, |ui| {
            let mut go = |ui: &mut egui::Ui, dir: &String| {
                if ui.selectable_label(*dir == here, dir).clicked() {
                    actions.push(Action::Navigate(dir.clone()));
                    ui.close();
                }
            };
            let mut above = Vec::new();
            let mut p = here.clone();
            while !p.is_empty() && p != "/" {
                p = sftp::parent(&p);
                above.push(p.clone());
            }
            if !self.bookmarks.is_empty() {
                ui.label(RichText::new("Bookmarks").weak());
                self.bookmarks.iter().for_each(|b| go(ui, b));
            }
            let mut recent: Vec<&String> = Vec::new();
            for d in self.back.iter().rev().filter(|d| **d != here && !above.contains(d)) {
                if !recent.contains(&d) && recent.len() < 8 {
                    recent.push(d);
                }
            }
            if !recent.is_empty() {
                ui.label(RichText::new("Visited lately").weak());
                recent.into_iter().for_each(|d| go(ui, d));
            }
            if !above.is_empty() {
                ui.label(RichText::new("Folders above").weak());
                above.iter().for_each(|d| go(ui, d));
            }
            ui.separator();
            let label = if marked { "Remove this folder's bookmark" } else { "Bookmark this folder" };
            if ui.add_enabled(!here.is_empty(), egui::Button::new(label)).clicked() {
                actions.push(Action::ToggleBookmark(here.clone()));
                ui.close();
            }
        })
        .response
        .on_hover_text("Bookmarks, folders visited lately, and the folders above this one");
    }

    fn path_box(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let r = path_field(ui, egui::Id::new(("path", self.session)), &mut self.path_input, "/path");
        if r.lost_focus() {
            // Taken, or the list, which has the keyboard from here on, would
            // open what is selected in it as well.
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)) {
                actions.push(Action::Navigate(self.path_input.trim().to_string()));
                self.take_keyboard();
            } else {
                // Left without Enter: the box says where the list is, and what
                // was wrong with what it said before is no news.
                self.error = None;
                self.path_input = self.path.clone();
            }
        }
    }

    /// Says so while the list works as root, with the way out.
    fn root_state(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let s = crate::look::sem(ui.ctx());
        if self.root_pending {
            ui.spinner();
            ui.label("Checking sudo…");
        } else if self.root {
            ui.label(RichText::new(" AS ROOT ").strong().color(s.on_danger).background_color(s.danger))
                .on_hover_text("Everything done in this list is done as root");
            if ui.button("Stop").on_hover_text("Go back to your own user").clicked() {
                actions.push(Action::ToggleRoot);
            }
        }
    }

    /// Straight into this computer's folder when that is shown; asks otherwise.
    fn download_button(&self, ui: &mut egui::Ui) -> bool {
        match &self.local_dir {
            Some(d) => ui
                .button("Download")
                .on_hover_text(format!("Into {d}, shown for this computer (Ctrl+Enter in the list)"))
                .clicked(),
            None => ui
                .button("Download…")
                .on_hover_text("Asks for a folder on this computer (Ctrl+Enter in the list)")
                .clicked(),
        }
    }

    /// What can be done now: with the selected files, or else in the folder.
    /// Everything on the right-click menu can be reached from here.
    fn action_row(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        // As high with something selected as without, however it wraps: a
        // double click must not find another file under the pointer.
        let width = ui.available_width().round();
        let id = egui::Id::new(("action-row", self.session));
        let seen = ui.data(|d| d.get_temp::<(f32, f32)>(id)).filter(|(w, _)| *w == width).map_or(0.0, |(_, h)| h);
        let top = ui.cursor().top();
        self.action_buttons(ui, actions);
        let high = ui.min_rect().bottom() - top;
        if high < seen {
            ui.add_space(seen - high);
        }
        ui.data_mut(|d| d.insert_temp(id, (width, high.max(seen))));
    }

    fn action_buttons(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let room = ui.available_width() > 300.0;
        ui.horizontal_wrapped(|ui| {
            self.update_rows();
            let picked = self.picked.clone();
            let Some(first) = &picked.first else { return self.folder_actions(ui, actions) };
            if picked.set.len() == 1 {
                if first.is_dir_like() {
                    if ui.button("Open").on_hover_text("Enter").clicked() {
                        actions.push(Action::Navigate(first.path.clone()));
                    }
                } else if ui.button("Edit").on_hover_text("Enter").clicked() {
                    actions.push(Action::Edit { path: first.path.clone(), sudo: self.root });
                }
            }
            if self.download_button(ui) {
                actions.push(Action::Download(self.sel.selected.clone()));
            }
            if ui.button("Delete…").on_hover_text("Del").clicked() {
                self.dialog = Dialog::ConfirmDelete(self.sel.selected.clone());
            }
            ui.menu_button("More ⏷", |ui| crate::dlg::tall(ui, |ui| self.entry_menu(ui, first, actions)));
            if room && ui.button("✖").on_hover_text("Select nothing (Esc)").clicked() {
                self.sel.clear();
            }
        });
    }

    fn folder_actions(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let dir = self.path.clone();
        let ready = !dir.is_empty();
        if ui.add_enabled(ready, egui::Button::new("Upload…")).on_hover_text("Copy files into this folder").clicked()
        {
            actions.push(Action::UploadPick);
        }
        // Not in a group of its own: that would wrap as one.
        if !ready {
            ui.disable();
        }
        ui.menu_button("New ⏷", |ui| {
            if ui.add(egui::Button::new("Folder…").shortcut_text("Ctrl+Shift+N")).clicked() {
                self.dialog = Dialog::NewFolder { dir: dir.clone(), name: String::new() };
            }
            if ui.button("File…").clicked() {
                self.dialog = Dialog::NewFile { dir: dir.clone(), name: String::new() };
            }
            if ui.button("Symbolic link…").clicked() {
                self.dialog = Dialog::Symlink { dir: dir.clone(), name: String::new(), target: String::new() };
            }
        });
        ui.menu_button("Terminal ⏷", |ui| {
            if ui.button("Open a terminal here").clicked() {
                actions.push(Action::TerminalHere(dir.clone()));
                ui.close();
            }
            if ui
                .button("Type cd into the open terminal")
                .on_hover_text("Only when its shell is waiting for a command: it goes to whatever is running")
                .clicked()
            {
                actions.push(Action::CdInTerminal(dir.clone()));
                ui.close();
            }
            ui.separator();
            let known = self.terminal_dir.clone();
            let r = ui.add_enabled(known.is_some(), egui::Button::new("Show the terminal's folder"));
            let r = r.on_disabled_hover_text(
                "The terminal has not said which folder it is in. Turn on \"Follow the terminal's folder\" in the \
                     connection's settings.",
            );
            if let Some(d) = known.filter(|_| r.clicked()) {
                actions.push(Action::TerminalFolder(d));
                ui.close();
            }
        });
        ui.menu_button("More ⏷", |ui| {
            if ui.button("Find files…").on_hover_text("By name or contents, in this folder and below").clicked() {
                actions.push(Action::OpenFind);
                ui.close();
            }
            if ui
                .button("Sync with a folder on this computer…")
                .on_hover_text("Compare first; then choose what to copy")
                .clicked()
            {
                actions.push(Action::OpenSync);
                ui.close();
            }
            if ui
                .button("Apply a patch…")
                .on_hover_text("diff -u or git diff, checked before anything is written")
                .clicked()
            {
                actions.push(Action::OpenPatch);
                ui.close();
            }
            ui.separator();
            let root = if self.root { "Stop browsing as root" } else { "Browse as root…" };
            if ui
                .add_enabled(!self.root_pending, egui::Button::new(root))
                .on_hover_text("See, transfer and edit files as root, with sudo. The list says so while it lasts.")
                .clicked()
            {
                actions.push(Action::ToggleRoot);
                ui.close();
            }
        });
    }

    /// Column names; a click sorts, another turns the order round.
    fn header_ui(&mut self, ui: &mut egui::Ui, cols: &Columns, shown: usize) {
        let total = self.entries.len();
        let of = if shown == total { count(total, "item") } else { format!("{shown} of {}", count(total, "item")) };
        let (of, size) = match self.sel.selected.len() {
            _ if self.loading => ("loading…".to_string(), 0),
            0 => (of, 0),
            n => (format!("{n} selected"), self.picked.bytes),
        };
        // Above the sizes, that of what is selected.
        let size = if size > 0 { human_size(size) } else { "Size".into() };
        let texts = [format!("Name ({of})"), size];
        let id = egui::Id::new(("sort", self.session));
        header(ui, id, cols, (&mut self.sort, &mut self.descending), texts);
    }

    /// Back (or Forward, with `forward`) through the folders visited.
    fn history(&mut self, forward: bool, actions: &mut Vec<Action>) {
        let to = if forward { self.forward.pop() } else { self.back.pop() };
        if let Some(to) = to {
            self.going = Some((!forward, to.clone()));
            actions.push(Action::Navigate(to));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn row_ui(
        &mut self,
        ui: &mut egui::Ui,
        e: &RemoteEntry,
        order: &[String],
        row_h: f32,
        cols: &Columns,
        actions: &mut Vec<Action>,
    ) {
        let selected = self.picked.set.contains(&e.path);
        let icon = match e.kind {
            EntryKind::Dir => "🗀",
            EntryKind::Symlink { to_dir: true } => "🗁",
            EntryKind::Symlink { to_dir: false } => "🔗",
            EntryKind::File => "🗋",
            EntryKind::Other => "?",
        };
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), row_h), Sense::click_and_drag());
        if selected {
            ui.painter().rect_filled(rect, 2.0, ui.visuals().selection.bg_fill);
        } else if resp.hovered() {
            ui.painter().rect_filled(rect, 2.0, ui.visuals().widgets.hovered.weak_bg_fill);
        }
        // Painted rather than laid out as labels, so the whole row takes clicks.
        let inner = rect.shrink2(egui::vec2(6.0, 0.0));
        let body = egui::TextStyle::Body.resolve(ui.style());
        let small = egui::TextStyle::Monospace.resolve(ui.style());
        let weak = crate::look::row_weak(ui.visuals(), selected);
        let painter = ui.painter_at(rect);
        let x = cols.edges(inner);
        let cell = |span: egui::Rangef, text: String, font: &egui::FontId| {
            if span.span() >= 1.0 {
                let at = egui::pos2(span.max, inner.center().y);
                painter.text(at, egui::Align2::RIGHT_CENTER, text, font.clone(), weak);
            }
        };
        cell(x.mode, e.mode.map(mode_string).unwrap_or_default(), &small);
        cell(x.time, e.mtime.map(short_time).unwrap_or_default(), &body);
        if !e.is_dir_like() {
            cell(x.size, human_size(e.size), &body);
        }
        let name_color =
            if e.is_dir_like() || selected { ui.visuals().strong_text_color() } else { ui.visuals().text_color() };
        crate::fonts::need_all(ui.ctx(), &e.name);
        let name_rect = egui::Rect::from_x_y_ranges(x.name, rect.y_range());
        ui.painter_at(name_rect).text(
            egui::pos2(inner.left(), inner.center().y),
            egui::Align2::LEFT_CENTER,
            format!("{icon}  {}", e.name),
            body,
            name_color,
        );

        // Let go over a folder: into that one.
        if e.is_dir_like() {
            use crate::local::{LocalDrag, RemoteDrag};
            let mine = |d: &RemoteDrag| d.session == self.session && !d.paths.contains(&e.path);
            // Which it is comes first: asking for the wrong kind when it is let
            // go loses it.
            let local = resp.dnd_hover_payload::<LocalDrag>().is_some();
            let remote = resp.dnd_hover_payload::<RemoteDrag>().is_some_and(|d| mine(&d));
            if local || remote {
                let line = egui::Stroke::new(2.0, crate::look::sem(ui.ctx()).accent);
                ui.painter().rect_stroke(rect, 2.0, line, egui::StrokeKind::Inside);
                self.drop_into = Some(e.name.clone());
            }
            if local && let Some(d) = resp.dnd_release_payload::<LocalDrag>() {
                actions.push(Action::UploadInto(d.0.clone(), e.path.clone()));
            } else if remote && let Some(d) = resp.dnd_release_payload::<RemoteDrag>() {
                self.dialog = Dialog::Relocate { paths: d.paths.clone(), to: e.path.clone() };
            }
        }
        if resp.drag_started() && !selected {
            self.sel.only(&e.path);
        }
        if resp.dragged() {
            let paths = if selected { self.sel.selected.clone() } else { vec![e.path.clone()] };
            resp.dnd_set_drag_payload(crate::local::RemoteDrag { session: self.session, paths });
        }
        if resp.clicked() {
            let (ctrl, shift) = ui.input(|i| (i.modifiers.command || i.modifiers.ctrl, i.modifiers.shift));
            self.sel.click(order, &e.path, ctrl, shift);
        }
        // A touch screen has no double click: a tap opens.
        if resp.double_clicked() || (resp.clicked() && crate::look::is_touch(ui.ctx())) {
            if e.is_dir_like() {
                actions.push(Action::Navigate(e.path.clone()));
            } else {
                actions.push(Action::Edit { path: e.path.clone(), sudo: self.root });
            }
        }
        let tooltip = format!(
            "{}{}\n{}{}",
            e.path,
            e.mtime
                .map(|t| format!("\nModified {}", malasdoh_core::journal::format_time(t as i64)))
                .unwrap_or_default(),
            e.mode.map(|m| format!("{} ({:o})  ", mode_string(m), m)).unwrap_or_default(),
            match (e.uid, e.gid) {
                (Some(u), Some(g)) => format!("uid {u} gid {g}"),
                _ => String::new(),
            }
        );
        let resp = resp.on_hover_text(tooltip);
        self.sel.menu_popup(&resp, &e.path).show(|ui| {
            crate::dlg::tall(ui, |ui| {
                if !selected && !self.sel.contains(&e.path) {
                    self.sel.only(&e.path);
                }
                self.entry_menu(ui, e, actions);
            })
        });
    }

    fn update_rows(&mut self) {
        let of = (self.listing, self.filter.to_lowercase(), self.show_hidden, self.sort, self.descending);
        let fresh = self.rows.of != of;
        if fresh {
            let filter = &of.1;
            let mut list: Vec<RemoteEntry> = (self.entries.iter())
                .filter(|e| self.show_hidden || !e.name.starts_with('.'))
                .filter(|e| filter.is_empty() || e.name.to_lowercase().contains(filter))
                .cloned()
                .collect();
            sort_entries(&mut list, self.sort, self.descending);
            let paths = list.iter().map(|e| e.path.clone()).collect();
            self.rows = std::rc::Rc::new(Rows { of, list, paths });
        }
        if !fresh && self.picked.of.0 == self.listing && self.picked.of.1 == self.sel.selected {
            return;
        }
        let mut p = Picked { of: (self.listing, Vec::new()), ..Default::default() };
        if !self.sel.selected.is_empty() {
            let set: std::collections::HashSet<&str> = self.sel.selected.iter().map(String::as_str).collect();
            let mut shown = std::collections::HashSet::new();
            for e in self.rows.list.iter().filter(|e| set.contains(e.path.as_str())) {
                shown.insert(e.path.clone());
                p.first.get_or_insert_with(|| e.clone());
                p.bytes += if e.is_dir_like() { 0 } else { e.size };
            }
            // Only what is in view stays selected: Delete and Download must
            // not reach files the filter hides.
            self.sel.retain(|p| shown.contains(p));
            p.set = shown;
            p.of.1 = self.sel.selected.clone();
        }
        self.picked = std::rc::Rc::new(p);
    }

    /// Everything that can be done with `e` and the rest of the selection.
    fn entry_menu(&mut self, ui: &mut egui::Ui, e: &RemoteEntry, actions: &mut Vec<Action>) {
        let n = self.sel.selected.len();
        if n == 1 {
            if e.is_dir_like() {
                if ui.button("Open").clicked() {
                    actions.push(Action::Navigate(e.path.clone()));
                    ui.close();
                }
                if ui.button("Open a terminal here").clicked() {
                    actions.push(Action::TerminalHere(e.path.clone()));
                    ui.close();
                }
            } else {
                if ui.button("Edit").clicked() {
                    actions.push(Action::Edit { path: e.path.clone(), sudo: self.root });
                    ui.close();
                }
                if ui.button("Edit as root (sudo)").clicked() {
                    actions.push(Action::Edit { path: e.path.clone(), sudo: true });
                    ui.close();
                }
                if ui
                    .button("Edit on many servers…")
                    .on_hover_text("Make the same change to this file on other servers too")
                    .clicked()
                {
                    actions.push(Action::EditMany(e.path.clone()));
                    ui.close();
                }
                if ui.button("Open in external editor").clicked() {
                    actions.push(Action::ExternalEdit(e.path.clone()));
                    ui.close();
                }
                if ui.button("Backups…").on_hover_text("Earlier versions, kept on this computer").clicked() {
                    actions.push(Action::ShowBackups(e.path.clone()));
                    ui.close();
                }
                if ui.button("Change history…").on_hover_text("Every save of this file made from MalasDoh").clicked()
                {
                    actions.push(Action::History(e.path.clone()));
                    ui.close();
                }
                ui.menu_button("Follow (tail -f)", |ui| {
                    if ui.button("Follow").on_hover_text("Show new lines as they are written").clicked() {
                        actions.push(Action::Follow { path: e.path.clone(), sudo: false });
                        ui.close();
                    }
                    if ui.button("Follow as root (sudo)").clicked() {
                        actions.push(Action::Follow { path: e.path.clone(), sudo: true });
                        ui.close();
                    }
                });
                if let Some((_, stem)) = Archive::detect(&e.name) {
                    let what = if Archive::detect(&e.name).is_some_and(|(k, _)| k == Archive::Gz) {
                        format!("Unpack to {stem}")
                    } else {
                        format!("Unpack into {stem}/")
                    };
                    if ui.button(what).on_hover_text("Into a new folder next to it; nothing is overwritten").clicked() {
                        actions.push(Action::Extract(e.path.clone()));
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button("Compare with…").on_hover_text("Another server, a local file or a backup").clicked() {
                    actions.push(Action::Compare(vec![e.path.clone()]));
                    ui.close();
                }
            }
            ui.separator();
        }
        {
            if n == 2 && ui.button("Compare the two selected files").clicked() {
                actions.push(Action::Compare(self.sel.selected.clone()));
                ui.close();
            }
            if self.download_button(ui) {
                actions.push(Action::Download(self.sel.selected.clone()));
                ui.close();
            }
            if ui.button("Copy to another server…").clicked() {
                actions.push(Action::CopyToServer(self.sel.selected.clone()));
                ui.close();
            }
            let copy = if n == 1 { "Copy path" } else { "Copy paths" };
            if ui.add(egui::Button::new(copy).shortcut_text("Ctrl+C")).clicked() {
                ui.ctx().copy_text(self.sel.selected.join("\n"));
                ui.close();
            }
            if n == 1 && ui.add(egui::Button::new("Rename…").shortcut_text("F2")).clicked() {
                self.dialog = Dialog::Rename { from: e.path.clone(), name: e.name.clone() };
                ui.close();
            }
            if ui.button("Move or copy to…").on_hover_text("Another folder on this server").clicked() {
                self.dialog = Dialog::Relocate { paths: self.sel.selected.clone(), to: self.path.clone() };
                ui.close();
            }
            if n == 1 && ui.button("Duplicate").on_hover_text("A copy in this folder").clicked() {
                actions.push(Action::Duplicate(e.path.clone()));
                ui.close();
            }
            if ui.button("Permissions…").clicked() {
                let chosen = self.entries.iter().filter(|x| self.sel.selected.contains(&x.path));
                self.dialog = Dialog::Chmod(Box::new(Modes::of(chosen)));
                ui.close();
            }
            if ui.button("Owner…").on_hover_text("chown").clicked() {
                let has_dir = self.entries.iter().any(|x| self.sel.selected.contains(&x.path) && x.is_dir_like());
                self.dialog = Dialog::Owner {
                    paths: self.sel.selected.clone(),
                    owner: String::new(),
                    recursive: false,
                    sudo: true,
                    has_dir,
                };
                ui.close();
            }
            if ui.button("Compress…").on_hover_text("Pack the selection into a .tar.gz or .zip here").clicked() {
                let names: Vec<String> = self.sel.selected.iter().map(|p| sftp::file_name(p).to_string()).collect();
                let base = if names.len() == 1 { names[0].clone() } else { sftp::file_name(&self.path).to_string() };
                let base = if base.is_empty() { "archive".to_string() } else { base };
                self.dialog = Dialog::Compress { names, out: format!("{base}.tar.gz"), kind: Archive::TarGz };
                ui.close();
            }
            ui.separator();
            let label = if n > 1 { format!("Delete {n} items…") } else { "Delete…".into() };
            if ui.add(egui::Button::new(label).shortcut_text("Del")).clicked() {
                self.dialog = Dialog::ConfirmDelete(self.sel.selected.clone());
                ui.close();
            }
        }
    }

    fn dialog_ui(&mut self, ctx: &egui::Context, who: &Who, confirm_delete: bool, actions: &mut Vec<Action>) {
        let dir = self.path.clone();
        // A name that can be used in `dir`, other than `but`.
        let taken: Vec<String> = self.entries.iter().map(|e| e.name.clone()).collect();
        let listed = dir.clone();
        let check = move |dir: &str, but: &str, name: &str| -> Result<(), String> {
            let name = name.trim();
            if name.is_empty() || name == but {
                return Err(String::new());
            }
            if name.contains('/') || name == "." || name == ".." {
                return Err("A name cannot contain / or be . or ..".into());
            }
            if dir == listed && taken.iter().any(|t| t == name) {
                return Err(format!("{name} is already there"));
            }
            Ok(())
        };
        let mut close = false;
        match &mut self.dialog {
            Dialog::None => {}
            // Production always asks.
            Dialog::ConfirmDelete(paths) if !confirm_delete && !who.is_production() => {
                actions.push(Action::Delete(std::mem::take(paths)));
                close = true;
            }
            Dialog::ConfirmDelete(paths) => {
                let dirs = self.entries.iter().filter(|e| paths.contains(&e.path) && e.kind == EntryKind::Dir).count();
                let what = match (paths.as_slice(), dirs) {
                    ([one], _) => sftp::file_name(one).to_string(),
                    _ => count(paths.len(), "item"),
                };
                crate::dlg::modal(ctx, "confirm-delete".into(), |ui| {
                    ui.set_max_width(crate::dlg::at_most(ui, 560.0));
                    ui.heading(format!("Delete {what} from the server?"));
                    who.line(ui);
                    for p in paths.iter().take(10) {
                        ui.monospace(p);
                    }
                    if paths.len() > 10 {
                        ui.label(format!("…and {} more", paths.len() - 10));
                    }
                    if dirs > 0 {
                        ui.label(format!("{} with everything inside.", count(dirs, "folder")));
                    }
                    if self.root {
                        ui.label("They are deleted as root.");
                    }
                    ui.label("This cannot be undone: there is no bin and no backup.");
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        // No Enter: Del then Enter is too easily one movement.
                        if ui.add(crate::look::danger(ui, format!("Delete {what}"))).clicked() {
                            actions.push(Action::Delete(std::mem::take(paths)));
                            close = true;
                        }
                        if ui.button("Cancel").on_hover_text("Esc").clicked() || crate::dlg::escape(ui) {
                            close = true;
                        }
                    });
                });
            }
            Dialog::Rename { from, name } => {
                let from = from.clone();
                let (parent, old) = (sftp::parent(&from), sftp::file_name(&from).to_string());
                let title = format!("Rename {old}");
                if let Some(ok) = name_dialog(ctx, Some(who), &title, "Rename", name, |n| check(&parent, &old, n)) {
                    if ok {
                        actions.push(Action::Rename { to: sftp::join(&parent, name.trim()), from });
                    }
                    close = true;
                }
            }
            Dialog::NewFolder { dir, name } => {
                let title = format!("New folder in {dir}");
                if let Some(ok) = name_dialog(ctx, Some(who), &title, "Create", name, |n| check(dir, "", n)) {
                    if ok {
                        actions.push(Action::Mkdir(sftp::join(dir, name.trim())));
                    }
                    close = true;
                }
            }
            Dialog::NewFile { dir, name } => {
                let title = format!("New file in {dir}");
                if let Some(ok) = name_dialog(ctx, Some(who), &title, "Create", name, |n| check(dir, "", n)) {
                    if ok {
                        actions.push(Action::NewFile(sftp::join(dir, name.trim())));
                    }
                    close = true;
                }
            }
            Dialog::Chmod(m) => {
                if let Some(ok) = chmod_dialog(ctx, who, m) {
                    if let Some(modes) = m.ready().filter(|_| ok) {
                        let (files, dirs) = (std::mem::take(&mut m.files), std::mem::take(&mut m.dirs));
                        actions.push(Action::Chmod { files, dirs, modes, recursive: m.recursive });
                    }
                    close = true;
                }
            }
            Dialog::Owner { paths, owner, recursive, sudo, has_dir } => {
                crate::dlg::modal(ctx, "owner-dialog".into(), |ui| {
                    ui.heading("Change owner");
                    who.line(ui);
                    for p in paths.iter().take(6) {
                        ui.monospace(p);
                    }
                    if paths.len() > 6 {
                        ui.label(format!("…and {} more", paths.len() - 6));
                    }
                    ui.horizontal(|ui| {
                        ui.label("Owner");
                        let r = ui.add(egui::TextEdit::singleline(owner).hint_text("user, user:group or :group"));
                        r.request_focus();
                    });
                    if *has_dir {
                        ui.checkbox(recursive, "Also everything inside");
                    }
                    ui.checkbox(sudo, "As root (sudo)").on_hover_text("Changing the owner usually needs root");
                    let valid = malasdoh_core::commands::check_owner(owner.trim());
                    if let Err(e) = &valid
                        && !owner.trim().is_empty()
                    {
                        ui.colored_label(ui.visuals().warn_fg_color, e.to_string());
                    }
                    ui.horizontal(|ui| {
                        if ui.add_enabled(valid.is_ok(), egui::Button::new("Change owner")).clicked()
                            // As root only with a click.
                            || (valid.is_ok() && !*sudo && crate::dlg::enter(ui, false))
                        {
                            actions.push(Action::Chown {
                                paths: std::mem::take(paths),
                                owner: owner.trim().to_string(),
                                recursive: *recursive,
                                sudo: *sudo,
                            });
                            close = true;
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            close = true;
                        }
                    });
                });
            }
            Dialog::Relocate { paths, to } => {
                crate::dlg::modal(ctx, "relocate-dialog".into(), |ui| {
                    ui.set_max_width(crate::dlg::at_most(ui, 520.0));
                    let what = match paths.as_slice() {
                        [one] => sftp::file_name(one).to_string(),
                        all => count(all.len(), "item"),
                    };
                    ui.heading(format!("Move or copy {what}"));
                    who.line(ui);
                    let from = paths.first().map(|p| sftp::parent(p)).unwrap_or_default();
                    ui.label(RichText::new(format!("From {from}")).weak());
                    ui.horizontal(|ui| {
                        ui.label("To");
                        path_field(ui, egui::Id::new("relocate-to"), to, "/folder");
                    });
                    ui.label(RichText::new("A name that is taken there stops it: nothing is replaced.").weak());
                    let ok = to.starts_with('/') && to.trim_end_matches('/') != from.trim_end_matches('/');
                    ui.horizontal(|ui| {
                        let mut go = None;
                        if ui.add_enabled(ok, egui::Button::new("Move")).clicked() {
                            go = Some(false);
                        }
                        if ui.add_enabled(ok, egui::Button::new("Copy")).clicked() {
                            go = Some(true);
                        }
                        if let Some(copy) = go {
                            actions.push(Action::Relocate { paths: paths.clone(), to: to.trim().to_string(), copy });
                            close = true;
                        }
                        close |= ui.button("Cancel").clicked() || crate::dlg::escape(ui);
                    });
                });
            }
            Dialog::Symlink { dir, name, target } => {
                crate::dlg::modal(ctx, "symlink-dialog".into(), |ui| {
                    ui.heading("New symbolic link");
                    who.line(ui);
                    egui::Grid::new("symlink-grid").num_columns(2).show(ui, |ui| {
                        ui.label("Name");
                        ui.add(egui::TextEdit::singleline(name).hint_text("current"));
                        ui.end_row();
                        ui.label("Points to");
                        ui.add(egui::TextEdit::singleline(target).hint_text("releases/2026-10-10 or /etc/app.conf"));
                        ui.end_row();
                    });
                    ui.label(RichText::new(format!("Created in {dir}. An existing name is never replaced.")).weak());
                    ui.horizontal(|ui| {
                        let ok = !name.trim().is_empty() && !target.trim().is_empty() && !name.contains('/');
                        if ui.add_enabled(ok, egui::Button::new("Create")).clicked()
                            || (ok && crate::dlg::enter(ui, false))
                        {
                            actions.push(Action::Symlink {
                                target: target.trim().to_string(),
                                link: sftp::join(dir, name.trim()),
                            });
                            close = true;
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            close = true;
                        }
                    });
                });
            }
            Dialog::Compress { names, out, kind } => {
                crate::dlg::modal(ctx, "compress-dialog".into(), |ui| {
                    ui.heading(format!("Compress {}", count(names.len(), "item")));
                    who.line(ui);
                    ui.label(format!("The archive is made in {dir}. The originals stay."));
                    ui.horizontal(|ui| {
                        ui.label("Archive");
                        ui.add(egui::TextEdit::singleline(out).desired_width(240.0));
                        let before = *kind;
                        egui::ComboBox::from_id_salt("archive-kind").selected_text(kind.suffix()).show_ui(ui, |ui| {
                            for k in [Archive::TarGz, Archive::TarXz, Archive::TarBz2, Archive::Tar, Archive::Zip] {
                                ui.selectable_value(kind, k, k.suffix());
                            }
                        });
                        // Keep the name's ending in step with the chosen type.
                        if *kind != before {
                            let stem = Archive::detect(out).map(|(_, s)| s.to_string()).unwrap_or_else(|| out.clone());
                            *out = format!("{stem}{}", kind.suffix());
                        }
                    });
                    ui.horizontal(|ui| {
                        let ok = !out.trim().is_empty() && !out.contains('/');
                        if ui.add_enabled(ok, egui::Button::new("Compress")).clicked()
                            || (ok && crate::dlg::enter(ui, false))
                        {
                            actions.push(Action::Compress {
                                names: std::mem::take(names),
                                out: out.trim().to_string(),
                                kind: *kind,
                            });
                            close = true;
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            close = true;
                        }
                    });
                });
            }
        }
        if close {
            self.dialog = Dialog::None;
        }
    }
}

/// Folders first, then by the chosen key (name breaks ties).
pub fn sort_entries(v: &mut Vec<RemoteEntry>, by: SortBy, descending: bool) {
    // The names' keys once, not at every comparison.
    let mut keyed: Vec<_> = v.drain(..).map(|e| (malasdoh_core::names::name_key(&e.name), e)).collect();
    keyed.sort_by(|(an, a), (bn, b)| {
        let key = match by {
            SortBy::Name => an.cmp(bn),
            SortBy::Size => a.size.cmp(&b.size).then_with(|| an.cmp(bn)),
            SortBy::Modified => a.mtime.cmp(&b.mtime).then_with(|| an.cmp(bn)),
        };
        b.is_dir_like().cmp(&a.is_dir_like()).then(if descending { key.reverse() } else { key })
    });
    v.extend(keyed.into_iter().map(|(_, e)| e));
}

/// "11:23" today, "Oct 03" this year, "2024-05-01" before (UTC).
pub fn short_time(t: u32) -> String {
    let Ok(d) = time::OffsetDateTime::from_unix_timestamp(t as i64) else { return String::new() };
    let now = time::OffsetDateTime::now_utc();
    let fmt = if d.date() == now.date() {
        time::macros::format_description!("[hour]:[minute]")
    } else if d.year() == now.year() {
        time::macros::format_description!("[month repr:short] [day]")
    } else {
        time::macros::format_description!("[year]-[month]-[day]")
    };
    d.format(&fmt).unwrap_or_default()
}

/// Where each column of the list starts and ends; empty ones are not shown.
pub struct Edges {
    pub name: egui::Rangef,
    pub size: egui::Rangef,
    pub time: egui::Rangef,
    pub mode: egui::Rangef,
}

/// Column names; a click sorts, another turns the order round. `texts`: over
/// the names and over the sizes.
pub fn header(ui: &mut egui::Ui, id: egui::Id, cols: &Columns, order: (&mut SortBy, &mut bool), texts: [String; 2]) {
    let h = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), Sense::hover());
    let inner = rect.shrink2(egui::vec2(6.0, 0.0));
    let x = cols.edges(inner);
    let (sort, descending) = order;
    let mut head = |by: SortBy, name: String, span: egui::Rangef, align: egui::Align2| {
        if span.span() < 1.0 {
            return;
        }
        let r = egui::Rect::from_x_y_ranges(span, rect.y_range());
        // The arrow comes before what may not fit.
        let (what, more) = name.split_once(' ').map_or((name.as_str(), String::new()), |(w, m)| (w, format!(" {m}")));
        let resp = ui.interact(r, id.with(what), Sense::click());
        let arrow = match (*sort == by, *descending) {
            (true, false) => " ⏶",
            (true, true) => " ⏷",
            _ => "",
        };
        let v = ui.visuals();
        let color = if resp.hovered() { v.strong_text_color() } else { v.weak_text_color() };
        let font = egui::FontId::proportional(11.5);
        ui.painter_at(r).text(align.pos_in_rect(&r), align, format!("{what}{arrow}{more}"), font, color);
        let tip = match by == SortBy::Size && name != "Size" {
            true => "The size of the selected files. Click to sort by size",
            false if by == SortBy::Modified => "In UTC, as in server logs. Click to sort by it",
            false => "Sort by this",
        };
        if resp.on_hover_text(tip).clicked() {
            *descending = *sort == by && !*descending;
            *sort = by;
        }
    };
    let [name, size] = texts;
    head(SortBy::Name, name, x.name, egui::Align2::LEFT_CENTER);
    head(SortBy::Size, size, x.size, egui::Align2::RIGHT_CENTER);
    head(SortBy::Modified, "Changed UTC".into(), x.time, egui::Align2::RIGHT_CENTER);
}

/// Which columns there is room for.
pub struct Columns {
    size: f32,
    time: f32,
    mode: f32,
}

impl Columns {
    pub fn new(ui: &egui::Ui, sort: SortBy) -> Self {
        let room = ui.available_width();
        let mono = egui::TextStyle::Monospace.resolve(ui.style());
        let char_w = ui.ctx().fonts_mut(|f| f.glyph_width(&mono, '0'));
        Self {
            size: 66.0,
            time: if room > 300.0 || sort == SortBy::Modified { 74.0 } else { 0.0 },
            mode: if room > 420.0 { char_w * 10.0 } else { 0.0 },
        }
    }

    pub fn edges(&self, row: egui::Rect) -> Edges {
        let mut right = row.right();
        let mut take = |w: f32| {
            let r = egui::Rangef::new(right - w, right);
            if w > 0.0 {
                right -= w + 8.0;
            }
            r
        };
        let (mode, time, size) = (take(self.mode), take(self.time), take(self.size));
        Edges { name: egui::Rangef::new(row.left(), right.max(row.left())), size, time, mode }
    }
}

/// What "Permissions…" is about to set.
#[derive(Clone)]
pub struct Modes {
    files: Vec<String>,
    dirs: Vec<String>,
    /// What the files have now, for all to see when it is not the same.
    now: [String; 2],
    /// For files and for folders: whether to set it, and to what.
    set: [(bool, String); 2],
    recursive: bool,
}

impl Modes {
    fn of<'a>(entries: impl Iterator<Item = &'a RemoteEntry>) -> Self {
        let (dirs, files): (Vec<_>, Vec<_>) = entries.partition(|e| e.is_dir_like());
        let modes = |list: &[&RemoteEntry], usual: &str| {
            let mut all: Vec<String> =
                list.iter().filter_map(|e| e.mode).map(|m| format!("{:03o}", m & 0o7777)).collect();
            all.sort();
            all.dedup();
            let first = list.first().and_then(|e| e.mode).map(|m| format!("{:03o}", m & 0o7777));
            let now = if all.len() > 1 { format!("Now {}", crate::dlg::some_of(&all, 4)) } else { String::new() };
            // Where they differ, making them the same has to be asked for.
            (now, (all.len() == 1, first.unwrap_or_else(|| usual.into())))
        };
        let (now_f, set_f) = modes(&files, "644");
        let (now_d, set_d) = modes(&dirs, "755");
        let paths = |l: Vec<&RemoteEntry>| l.into_iter().map(|e| e.path.clone()).collect();
        Self { files: paths(files), dirs: paths(dirs), now: [now_f, now_d], set: [set_f, set_d], recursive: false }
    }

    /// Whether files (0) or folders (1) are among what is set.
    fn about(&self, i: usize) -> bool {
        match i {
            0 => !self.files.is_empty() || self.recursive,
            _ => !self.dirs.is_empty(),
        }
    }

    /// The modes for files and folders, once they can be set.
    fn ready(&self) -> Option<[Option<u32>; 2]> {
        let mut out = [None, None];
        for (i, out) in out.iter_mut().enumerate() {
            let (on, text) = &self.set[i];
            if *on && self.about(i) {
                *out = Some(parse_mode(text)?);
            }
        }
        out.iter().any(Option::is_some).then_some(out)
    }
}

/// Permissions as ticks and as an octal number, whichever is easier, for
/// files and folders apart. `Some(true)` = set them, `Some(false)` = cancelled.
fn chmod_dialog(ctx: &egui::Context, who: &Who, m: &mut Modes) -> Option<bool> {
    let mut result = None;
    crate::dlg::modal(ctx, egui::Id::new("chmod-dialog"), |ui| {
        ui.set_max_width(crate::dlg::at_most(ui, 460.0));
        let all: Vec<&String> = m.dirs.iter().chain(&m.files).collect();
        match all.as_slice() {
            [one] => {
                ui.heading(format!("Permissions of {}", sftp::file_name(one)));
                who.line(ui);
                path_label(ui, one);
            }
            _ => {
                ui.heading(format!("Permissions of {}", count(all.len(), "item")));
                who.line(ui);
                let names: Vec<String> = all.iter().map(|p| sftp::file_name(p).to_string()).collect();
                ui.label(crate::dlg::some_of(&names, 5));
            }
        }
        if !m.dirs.is_empty() {
            let was = m.recursive;
            ui.checkbox(&mut m.recursive, "Also everything inside");
            // Files in there are left as they are unless asked for.
            if m.recursive && !was {
                m.set[0].0 = false;
            }
        }
        let both = m.about(0) && m.about(1);
        ui.vertical(|ui| {
            for i in [1, 0] {
                if !m.about(i) {
                    continue;
                }
                let dir = i == 1;
                if both || !m.now[i].is_empty() {
                    ui.add_space(4.0);
                    let what = if dir { "Folders" } else { "Files" };
                    let tip = if m.now[i].is_empty() { String::new() } else { format!("{what}: give all the same") };
                    ui.checkbox(&mut m.set[i].0, if tip.is_empty() { what } else { &tip });
                    if !m.now[i].is_empty() {
                        ui.label(&m.now[i]);
                    }
                }
                let (on, mode) = &mut m.set[i];
                if *on {
                    mode_ui(ui, dir, mode);
                }
            }
        });
        let ok = m.ready();
        if ok.is_some_and(|m| m.iter().flatten().any(|m| m & 0o002 != 0)) {
            ui.colored_label(ui.visuals().warn_fg_color, "Every user on the server will be able to change it.");
        }
        ui.horizontal(|ui| {
            // Much at once, and no way back: only with a click.
            let button = match m.recursive {
                true => crate::look::danger(ui, "Set permissions of everything"),
                false => crate::look::primary(ui, "Set permissions"),
            };
            let set = ui.add_enabled(ok.is_some(), button);
            if set.clicked() || (ok.is_some() && !m.recursive && crate::dlg::enter(ui, who.is_production())) {
                result = Some(true);
            }
            if ui.button("Cancel").on_hover_text("Esc").clicked() || crate::dlg::escape(ui) {
                result = Some(false);
            }
        });
    });
    result
}

fn mode_ui(ui: &mut egui::Ui, dir: bool, mode: &mut String) {
    let parsed = parse_mode(mode);
    let mut m = parsed.unwrap_or(0);
    ui.add_enabled_ui(parsed.is_some(), |ui| {
        egui::Grid::new(("chmod-grid", dir)).num_columns(4).spacing([18.0, 4.0]).show(ui, |ui| {
            ui.label("");
            let run = if dir { "Enter" } else { "Run" };
            for h in ["Read", if dir { "Add and remove" } else { "Write" }, run] {
                ui.label(RichText::new(h).weak());
            }
            ui.end_row();
            for (whose, shift) in [("Owner", 6), ("Group", 3), ("Everyone else", 0)] {
                ui.label(whose);
                for bit in [4, 2, 1] {
                    let mut on = m & (bit << shift) != 0;
                    if ui.checkbox(&mut on, "").changed() {
                        m ^= bit << shift;
                        *mode = format!("{m:03o}");
                    }
                }
                ui.end_row();
            }
        });
    });
    ui.horizontal(|ui| {
        ui.label("Octal");
        ui.add(egui::TextEdit::singleline(mode).desired_width(60.0));
        match parse_mode(mode) {
            Some(m) => ui.label(RichText::new(mode_string(m)).monospace().weak()),
            None => ui.colored_label(ui.visuals().warn_fg_color, "Not an octal mode like 644 or 0755"),
        };
    });
}

fn parse_mode(text: &str) -> Option<u32> {
    let t = text.trim();
    // Three digits at least: "6" is far more likely a slip than 0006.
    (t.len() >= 3).then(|| u32::from_str_radix(t, 8).ok().filter(|m| *m <= 0o7777)).flatten()
}

/// Asks for a name. `check` says what is wrong with it (an empty message:
/// just not ready). `Some(true)` = `ok` was pressed, `Some(false)` = cancelled.
pub(crate) fn name_dialog(
    ctx: &egui::Context,
    who: Option<&Who>,
    title: &str,
    ok: &str,
    value: &mut String,
    check: impl Fn(&str) -> Result<(), String>,
) -> Option<bool> {
    let mut result = None;
    let id = egui::Id::new(("name-dialog", title));
    crate::dlg::modal(ctx, id, |ui| {
        ui.set_max_width(crate::dlg::at_most(ui, 460.0));
        ui.heading(title);
        if let Some(who) = who {
            who.line(ui);
        }
        // Just opened: the name is selected, without its extension.
        let pass = ctx.cumulative_pass_nr();
        let last = ctx.data_mut(|d| d.get_temp_mut_or_default::<Option<u64>>(id).replace(pass));
        let box_id = id.with("box");
        if last.is_none_or(|l| l + 2 < pass) {
            let stem = value.rfind('.').filter(|i| *i > 0).unwrap_or(value.len());
            crate::shortcut::focus_select(ctx, box_id, value[..stem].chars().count());
        }
        ui.add(egui::TextEdit::singleline(value).id(box_id).desired_width(f32::INFINITY));
        let good = check(value);
        match &good {
            Err(e) if !e.is_empty() => ui.colored_label(ui.visuals().warn_fg_color, e),
            // Keeps the dialog's height.
            _ => ui.label(""),
        };
        ui.horizontal(|ui| {
            let go = ui.add_enabled(good.is_ok(), crate::look::primary(ui, ok)).on_hover_text("Enter");
            if go.clicked() || crate::dlg::enter(ui, false) && good.is_ok() {
                result = Some(true);
            }
            if ui.button("Cancel").on_hover_text("Esc").clicked() || crate::dlg::escape(ui) {
                result = Some(false);
            }
        });
        // Enter on a name that will not do leaves the box; go back to it.
        if result.is_none() && ctx.memory(|m| m.focused().is_none()) {
            ctx.memory_mut(|m| m.request_focus(box_id));
        }
    });
    result
}

/// A file's path in one line; a long one shows its end, which says which file
/// it is.
pub fn path_label(ui: &mut egui::Ui, path: &str) -> egui::Response {
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let wide = ui.ctx().fonts_mut(|f| f.glyph_width(&font, '0')).max(1.0);
    let most = (ui.available_width() / wide) as usize;
    let end = path_end(path, |t| t.chars().count() <= most);
    ui.add(egui::Label::new(RichText::new(end.as_deref().unwrap_or(path)).monospace()).truncate()).on_hover_text(path)
}

/// A box with a folder's path. A long one shows its end, which says where you
/// are, until the box is clicked: then all of it, selected.
pub fn path_field(ui: &mut egui::Ui, id: egui::Id, path: &mut String, hint: &str) -> egui::Response {
    let mut short = None;
    if !ui.memory(|m| m.has_focus(id)) {
        let font = egui::TextStyle::Body.resolve(ui.style());
        let room = ui.available_width() - 10.0;
        let width = |t: &str| ui.painter().layout_no_wrap(t.into(), font.clone(), egui::Color32::WHITE).size().x;
        short = path_end(path, |t| width(t) <= room);
    }
    let cut = short.is_some();
    let r = ui.add(
        egui::TextEdit::singleline(short.as_mut().unwrap_or(path)).id(id).desired_width(f32::INFINITY).hint_text(hint),
    );
    if !cut {
        return r;
    }
    if r.gained_focus() {
        crate::shortcut::focus_select(ui.ctx(), id, path.chars().count());
    }
    r.on_hover_text(path.as_str())
}

/// The end of a path too long to show, from a folder's start (`…/app/config`);
/// `None` if all of it fits.
pub fn path_end(path: &str, fits: impl Fn(&str) -> bool) -> Option<String> {
    if fits(path) {
        return None;
    }
    let mut cut = None;
    for (i, _) in path.match_indices(['/', '\\']).skip(1) {
        // The last folder at least, even if it does not fit.
        if path[i..].len() > 1 {
            let end = format!("…{}", &path[i..]);
            let done = fits(&end);
            cut = Some(end);
            if done {
                break;
            }
        }
    }
    cut
}

#[cfg(test)]
mod tests {
    #[test]
    fn long_paths_show_their_end() {
        let end = |p: &str, n: usize| super::path_end(p, |t| t.chars().count() <= n);
        assert_eq!(end("/etc/nginx", 20), None);
        assert_eq!(end("/var/www/site/config", 15).as_deref(), Some("…/site/config"));
        assert_eq!(end("/var/www/site/config", 3).as_deref(), Some("…/config"));
        assert_eq!(end("/averylongname", 5), None);
        assert_eq!(end(r"C:\Users\me\site\config", 14).as_deref(), Some(r"…\site\config"));
    }

    use super::*;

    fn entry(name: &str, dir: bool, size: u64, mtime: u32) -> RemoteEntry {
        RemoteEntry {
            name: name.into(),
            path: format!("/x/{name}"),
            kind: if dir { EntryKind::Dir } else { EntryKind::File },
            size,
            mtime: Some(mtime),
            mode: None,
            uid: None,
            gid: None,
        }
    }

    fn listed() -> Browser {
        let mut b = Browser::new(1);
        let files = vec![entry("a.conf", false, 1, 1), entry("b.log", false, 1, 1), entry(".secret", false, 1, 1)];
        b.set_listing("/x".into(), Ok(files));
        b
    }

    fn who(env: &str) -> Who {
        Who {
            name: "web-1".into(),
            address: "me@web-1".into(),
            env: malasdoh_core::environment::Environment::named(env),
        }
    }

    #[test]
    fn a_path_that_does_not_exist_stays_to_be_corrected() {
        let mut b = listed();
        b.path_input = "/x/nginx.cnof".into();
        b.set_listing("/x/nginx.cnof".into(), Err("There is no /x/nginx.cnof on this server.".into()));
        assert_eq!((b.path_input.as_str(), b.path.as_str()), ("/x/nginx.cnof", "/x"));
        assert_eq!(b.entries.len(), 3);
    }

    /// Dropping a file on a folder in the list asks to move it there. (What
    /// is dragged was once lost to the check for this computer's files.)
    #[test]
    fn a_file_dropped_on_a_folder_can_move_there() {
        use egui::{Event, Modifiers, PointerButton, pos2};
        // Where the rows are is up to the layout: try all the way down.
        let asked = (60..400).step_by(8).any(|y| {
            let ctx = egui::Context::default();
            let mut b = Browser::new(1);
            b.set_listing("/x".into(), Ok(vec![entry("d", true, 0, 1), entry("a.conf", false, 1, 1)]));
            let frame = |b: &mut Browser, events| {
                crate::testui::frame(&ctx, events, |ui| drop(b.ui(ui, &who(""), true)));
            };
            let (folder, file) = (pos2(60.0, y as f32), pos2(60.0, y as f32 + 20.0));
            let button = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame(&mut b, vec![]);
            frame(&mut b, vec![Event::PointerMoved(file)]);
            frame(&mut b, vec![button(file, true)]);
            for part in [0.5, 0.9, 1.0] {
                frame(&mut b, vec![Event::PointerMoved(file + (folder - file) * part)]);
            }
            frame(&mut b, vec![button(folder, false)]);
            matches!(&b.dialog, Dialog::Relocate { paths, to } if *paths == ["/x/a.conf"] && to == "/x/d")
        });
        assert!(asked);
    }

    #[test]
    fn different_permissions_are_not_made_the_same_unasked() {
        let mut files = [entry("key", false, 1, 1), entry("run.sh", false, 1, 1), entry("d", true, 0, 1)];
        for (e, m) in files.iter_mut().zip([0o600, 0o755, 0o750]) {
            e.mode = Some(m);
        }
        let mut m = Modes::of(files.iter());
        assert_eq!(m.ready(), Some([None, Some(0o750)]), "only the folder has one to start from");
        assert_eq!(m.now, ["Now 600, 755", ""]);
        assert_eq!(Modes::of(files[..2].iter()).ready(), None, "nothing to set before something is chosen");
        m.set[0].0 = true;
        assert_eq!(m.ready(), Some([Some(0o600), Some(0o750)]));
    }

    #[test]
    fn hidden_rows_are_not_acted_on() {
        let ctx = egui::Context::default();
        let mut b = listed();
        b.show_hidden = true;
        b.sel.selected = b.entries.iter().map(|e| e.path.clone()).collect();
        let show = |b: &mut Browser| {
            crate::testui::frame(&ctx, vec![], |ui| drop(b.ui(ui, &who(""), true)));
        };
        show(&mut b);
        assert_eq!(b.sel.selected.len(), 3);
        b.show_hidden = false;
        show(&mut b);
        assert_eq!(b.sel.selected, ["/x/a.conf", "/x/b.log"]);
        b.filter = "log".into();
        show(&mut b);
        assert_eq!(b.sel.selected, ["/x/b.log"]);
    }

    #[test]
    fn deleting_takes_a_click_and_production_always_asks() {
        let press = |b: &mut Browser, env: &str, ask: bool| {
            let mut got = Vec::new();
            crate::testui::press(egui::Key::Enter, egui::Modifiers::NONE, |ui| got.extend(b.ui(ui, &who(env), ask)));
            got.iter().any(|a| matches!(a, Action::Delete(_)))
        };
        let deleting = || {
            let mut b = listed();
            b.dialog = Dialog::ConfirmDelete(vec!["/x/a.conf".into()]);
            b
        };
        assert!(!press(&mut deleting(), "", true), "Enter does not delete");
        assert!(press(&mut deleting(), "Staging", false), "asking is switched off");
        assert!(!press(&mut deleting(), "Production", false), "but not for production");
    }

    #[test]
    fn a_new_folder_goes_where_the_dialog_was_opened() {
        let mut b = listed();
        b.dialog = Dialog::NewFolder { dir: "/x".into(), name: "logs".into() };
        // The list moves on (following the terminal) while it is open.
        b.set_listing("/elsewhere".into(), Ok(vec![]));
        let mut got = Vec::new();
        crate::testui::press(egui::Key::Enter, egui::Modifiers::NONE, |ui| got.extend(b.ui(ui, &who(""), true)));
        assert!(matches!(got.as_slice(), [Action::Mkdir(p)] if p == "/x/logs"), "{got:?}");
    }

    #[test]
    fn a_name_in_use_is_refused_in_the_dialog() {
        let mut b = listed();
        b.dialog = Dialog::Rename { from: "/x/a.conf".into(), name: "b.log".into() };
        let mut got = Vec::new();
        crate::testui::press(egui::Key::Enter, egui::Modifiers::NONE, |ui| got.extend(b.ui(ui, &who(""), true)));
        assert!(got.is_empty());
        assert!(matches!(&b.dialog, Dialog::Rename { name, .. } if name == "b.log"), "still open, name kept");
    }

    #[test]
    fn modes_are_octal() {
        assert_eq!(parse_mode("644"), Some(0o644));
        assert_eq!(parse_mode(" 0755 "), Some(0o755));
        for bad in ["", "6", "999", "abc", "77777"] {
            assert_eq!(parse_mode(bad), None, "{bad}");
        }
    }

    #[test]
    fn sorting_keeps_folders_first() {
        let mut v = vec![entry("b.log", false, 10, 3), entry("z", true, 0, 1), entry("A.conf", false, 99, 2)];
        let names = |v: &[RemoteEntry]| v.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        sort_entries(&mut v, SortBy::Name, false);
        assert_eq!(names(&v), ["z", "A.conf", "b.log"]);
        sort_entries(&mut v, SortBy::Size, true);
        assert_eq!(names(&v), ["z", "A.conf", "b.log"]);
        sort_entries(&mut v, SortBy::Modified, true);
        assert_eq!(names(&v), ["z", "b.log", "A.conf"]);
    }

    /// How long a frame of the list takes. Run with
    /// `cargo test --release -p malasdoh --lib frame_times -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn frame_times() {
        for n in [1_000, 10_000, 100_000] {
            let ctx = egui::Context::default();
            let mut b = Browser::new(1);
            let files = (0..n).map(|i| entry(&format!("file-{i:06}.conf"), false, i, i as u32)).collect();
            b.set_listing("/x".into(), Ok(files));
            for all in [false, true] {
                if all {
                    let paths: Vec<String> = b.entries.iter().map(|e| e.path.clone()).collect();
                    b.sel.select_all(&paths);
                }
                for _ in 0..if n > 10_000 { 1 } else { 3 } {
                    crate::testui::frame(&ctx, vec![], |ui| drop(b.ui(ui, &who(""), true)));
                }
                let t = std::time::Instant::now();
                let mut frames = 0;
                while frames < 200 && t.elapsed().as_secs() < 4 {
                    crate::testui::frame(&ctx, vec![], |ui| drop(b.ui(ui, &who(""), true)));
                    frames += 1;
                }
                let ms = t.elapsed().as_secs_f64() * 1000.0 / frames as f64;
                println!("{n} files, all selected: {all}: {ms:.2} ms a frame");
            }
        }
    }
}
