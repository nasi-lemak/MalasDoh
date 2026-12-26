//! The built-in editor for remote files, with save review and conflict screens.

use std::path::PathBuf;

use egui::RichText;
use malasdoh_core::diff::{self, Diff};
use malasdoh_core::edit::{Access, EditSession, Over, SaveReport, Settled, Stage};
use malasdoh_core::text::Encoding;
use malasdoh_core::validate::{CheckOutcome, CheckWhen, ValidationRule};

use crate::dlg::{at_most, count, enter, escape};
use crate::highlight;
use crate::identity::Who;
use crate::look;
use crate::textops::{self, Indent, detect_indent};

pub enum State {
    Ready,
    Busy(String),
    /// Showing what will change before writing.
    Review(Diff),
    /// The server copy changed under us; the diff is theirs against ours.
    /// `merged` is both sets of changes combined, when they do not overlap.
    Conflict {
        diff: Diff,
        theirs: Vec<u8>,
        merged: Option<String>,
        /// It is our own version, left there by a save that failed.
        own: bool,
    },
    /// Saving failed with "permission denied"; offer sudo.
    NeedsSudo(String),
    /// The config check failed. `rolled_back`: the original is back on the
    /// server; otherwise nothing was written.
    CheckFailed {
        rule: String,
        output: String,
        rolled_back: bool,
    },
    /// The file is gone from the server.
    Deleted,
    /// Reload would lose unsaved changes: ask.
    AskReload,
}

/// A save that may have left the server with something other than the old or
/// the new version. It stays in view until it is dealt with.
#[derive(Debug, Clone, PartialEq)]
pub struct Trouble {
    pub kind: TroubleKind,
    pub error: String,
    /// The version from before the save, on this computer.
    pub backup: Option<PathBuf>,
    /// What was being saved (the editor may have moved on since).
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TroubleKind {
    /// It failed its check, and the original could not be put back.
    RollbackFailed { rule: String },
    /// Reading it back gave something else.
    VerifyFailed,
    /// Cut short; the server has not been looked at since.
    Unconfirmed(Stage),
    /// Looked at again: the new version is there, but was never checked.
    Unchecked,
    /// Looked at again: neither the old version nor the new one.
    Mixed,
    /// Looked at again: no file.
    Missing,
}

/// The encodings that cannot be recognised, to pick one from.
pub fn pick_encoding(ui: &mut egui::Ui, now: Option<Encoding>) -> Option<Encoding> {
    let mut picked = None;
    let all = now.map(|_| Encoding::Utf8).into_iter().chain(Encoding::LEGACY);
    for e in all {
        let text = format!("{} ({})", e.label(), e.used_for());
        if ui.selectable_label(now == Some(e), text).clicked() {
            picked = Some(e);
        }
    }
    picked
}

impl Trouble {
    pub fn title(&self) -> &'static str {
        match self.kind {
            TroubleKind::RollbackFailed { .. } => "The server has a version that failed its check",
            TroubleKind::VerifyFailed | TroubleKind::Mixed => "The file on the server may be damaged",
            TroubleKind::Unconfirmed(_) => "The save was cut short",
            TroubleKind::Unchecked => "Saved, but not checked",
            TroubleKind::Missing => "The file is missing from the server",
        }
    }

    fn explain(&self) -> String {
        match &self.kind {
            TroubleKind::RollbackFailed { rule } => format!(
                "Your version was written and failed the {rule} check. Putting the original back failed too, so \
                 your version is still in place. Do not restart or reload the service until this is fixed."
            ),
            TroubleKind::VerifyFailed => {
                "The file was written, but reading it back gave something different from what was sent.".into()
            }
            TroubleKind::Unconfirmed(stage) => {
                let done = match stage {
                    Stage::Writing => "while the file was being written",
                    Stage::ReadingBack => "after the file was written, before it could be read back",
                    Stage::Checking => "after the file was written and read back, before its check finished",
                };
                format!("It stopped {done}. Look at the server to find out which version it has.")
            }
            TroubleKind::Unchecked => {
                "Your version is on the server, whole. Its check did not finish, so it may still have mistakes in it, \
                 and nothing was reloaded."
                    .into()
            }
            TroubleKind::Mixed => {
                "The server has neither the version from before the save nor yours. It may be part of \
                                   yours, or someone else's change."
                    .into()
            }
            TroubleKind::Missing => "There is no file at this path any more.".into(),
        }
    }
}

/// What the last save did, for the line under the file's name.
#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub at: i64,
    /// "Saved to web-1", "read back and verified", "nginx check passed"…
    pub steps: Vec<String>,
    /// Something to read: not checked, or the reload failed.
    pub warning: Option<String>,
    pub local_backup: Option<PathBuf>,
    pub remote_backup: Option<String>,
    /// Who has to be told before the change counts, and the command for it.
    pub applies: Option<(&'static str, String)>,
    /// The text it replaced, to go back to.
    pub previous: String,
}

impl Saved {
    pub fn new(report: SaveReport, server: &str) -> Self {
        let mut steps = vec![format!("Saved to {server}"), "read back and verified".into()];
        let mut warning = None;
        if let Some(c) = &report.check {
            match (&c.outcome, &c.note) {
                (CheckOutcome::Passed { .. }, note) => {
                    steps.push(format!("{} check passed", c.rule));
                    steps.extend(note.clone());
                }
                (CheckOutcome::Unavailable { .. }, None) => {
                    warning = Some(format!("Not checked: the {} check's program is not installed there.", c.rule))
                }
                (CheckOutcome::Unavailable { .. }, Some(n)) => warning = Some(format!("Not checked: {n}")),
            }
            match &c.reload {
                Some((true, out)) => {
                    steps.push("service reloaded".into());
                    if !out.trim().is_empty() {
                        steps.push(out.trim().into());
                    }
                }
                Some((false, out)) => {
                    warning = Some(format!("The file is saved, but reloading the service failed: {out}"))
                }
                None => {}
            }
        } else {
            steps.push("its syntax was not checked".into());
        }
        Self {
            applies: None,
            at: malasdoh_core::journal::now(),
            steps,
            warning,
            local_backup: report.local_backup,
            remote_backup: report.remote_backup,
            previous: report.previous,
        }
    }
}

impl Saved {
    /// Say who has to be told of the change in `path`, unless a rule of the
    /// user's has done it. `root`: the connection's user can.
    pub fn applying(mut self, path: &str, told: bool, root: bool) -> Self {
        self.applies = malasdoh_core::validate::takes_effect_after(path)
            .filter(|_| !told)
            .map(|(name, cmd)| (name, if root { cmd.to_string() } else { format!("sudo {cmd}") }));
        self
    }
}

/// What a save did, in a few words, for a list of files or servers.
#[derive(Debug, Clone)]
pub struct SaveNote {
    pub text: String,
    /// Saved, but there is something to look at.
    pub warn: bool,
}

impl SaveNote {
    pub fn new(report: SaveReport, server: &str) -> Self {
        let saved = Saved::new(report, server);
        match saved.warning {
            Some(w) => Self { text: format!("saved. {w}"), warn: true },
            // The first two steps are the same for every one of them.
            None => {
                let rest = saved.steps.iter().skip(2).map(|s| format!(", {s}")).collect::<String>();
                Self { text: format!("saved{rest}"), warn: false }
            }
        }
    }

    pub fn created() -> Self {
        Self { text: "created".into(), warn: false }
    }

    /// For showing it: the mark and colour.
    pub fn label(&self, ui: &mut egui::Ui) {
        let (mark, color) =
            if self.warn { ("⚠", ui.visuals().warn_fg_color) } else { ("✔", look::sem(ui.ctx()).good) };
        ui.colored_label(color, format!("{mark} {}", self.text));
    }
}

pub enum EditorAction {
    /// Write now. `over`: over a newer copy on the server that was shown, or
    /// a deleted file made again.
    Save {
        over: Over,
        /// Run the file's config check (if it has one and it is switched on).
        check: bool,
    },
    Reload,
    /// Load again, as text in this encoding.
    ReadAs(Encoding),
    RetryWithSudo,
    /// Put this command at a terminal's prompt, not run.
    TypeInTerminal(String),
    /// After a save cut short: which version does the server have?
    LookAgain,
    /// Put the version from before the failed save back on the server.
    PutBack,
    /// Select the file in the file list.
    Reveal,
    Backups,
    History,
    Compare,
}

/// What an editor needs to know about where it is.
pub struct Place<'a> {
    pub who: &'a Who,
    pub connected: bool,
    pub font_size: f32,
    /// Show the changes before every save.
    pub review: bool,
}

/// Larger files (in bytes) open to be read, in a view that only looks at the
/// lines on the screen.
const LIGHT_ABOVE: usize = 1_500_000;

fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0).chain(text.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1)).collect()
}

pub struct Editor {
    /// Hash of the text last written as a draft, while one exists on disk.
    pub draft_saved: Option<u64>,
    /// A save is on its way.
    pub saving: bool,
    pub id: u64,
    pub session: EditSession,
    pub text: String,
    pub access: Access,
    pub state: State,
    pub message: Option<(String, bool)>,
    /// What the last save did.
    pub saved: Option<Saved>,
    pub trouble: Option<Trouble>,
    /// The trouble's dialog was put away; its banner stays.
    pub trouble_seen: bool,
    /// The review is of going back to the version before the last save.
    undoing: bool,
    /// The user merges by hand: what is compared with is a version someone
    /// else saved meanwhile, not the one that was opened.
    pub merging: bool,
    /// Edits thrown away by a reload or a restored backup, to bring back,
    /// with the version they were made on: saving them later still notices
    /// what changed on the server since.
    pub discarded: Option<(EditSession, String)>,
    /// The connection goes to another server than the one this was opened
    /// from (its address was edited): the next save is always reviewed.
    pub moved: bool,
    /// Break long lines to fit the window.
    pub wrap: bool,
    /// Edits made in an external editor arrive here; true once uploaded.
    pub external: Option<std::path::PathBuf>,
    /// A large file, shown to be read: where its lines start. Typing in it
    /// would be slow; it can be asked for.
    light: Option<Vec<usize>>,
    /// Length of the text last looked through for writing that needs a font.
    fonts_for: usize,
    /// What was last taken from the external editor.
    pub external_text: Option<String>,
    /// The config check that applies to this file, and whether to run it.
    pub check: Option<ValidationRule>,
    pub check_enabled: bool,
    pub lang: highlight::Lang,
    hl_cache: Option<(u64, egui::text::LayoutJob)>,
    /// Lines changed since the file was opened or last saved, and for what.
    marks: Option<(u64, Vec<diff::LineMark>)>,
    /// Settings this PostgreSQL version will not accept, for the text hash.
    pg_findings: Option<(u64, Vec<malasdoh_core::pgconf::Finding>)>,
    find: Find,
    /// The "go to line" box, when open, and whether it still needs focus.
    goto: Option<(String, bool)>,
    pub indent: Indent,
    /// Cursor/selection (char range) to put into the text box next frame.
    pending_select: Option<std::ops::Range<usize>>,
    scroll_to_line: Option<usize>,
    focus_text: bool,
    /// Whether the text had the keyboard in the last frame.
    pub typing: bool,
    /// The height it had then: less all at once is a phone's keyboard.
    last_height: f32,
    /// A finger on the text: what was selected before, and whether it was
    /// held long enough to select rather than scroll.
    finger: Option<(Option<egui::text::CCursorRange>, bool)>,
    /// Input held back to the next frame so it is applied after an Enter/Tab
    /// we handled ourselves, in the order it was typed.
    deferred: Vec<egui::Event>,
}

#[derive(Default)]
struct Find {
    open: bool,
    replace_open: bool,
    query: String,
    with: String,
    case_sensitive: bool,
    /// `query` is a regular expression; its error, if it is not one yet.
    regex: bool,
    error: Option<String>,
    /// Byte ranges of matches, and what they were computed for.
    matches: Vec<std::ops::Range<usize>>,
    key: u64,
    current: usize,
    focus: bool,
}

impl Find {
    fn expression(&self) -> Option<Result<regex::Regex, String>> {
        (self.regex && !self.query.is_empty()).then(|| textops::expression(&self.query, self.case_sensitive))
    }
}

impl Editor {
    pub fn new(id: u64, session: EditSession, access: Access, check: Option<ValidationRule>) -> Self {
        let indent = detect_indent(&session.base_text);
        let light = (session.base_text.len() > LIGHT_ABOVE).then(|| line_starts(&session.base_text));
        Self {
            draft_saved: None,
            saving: false,
            lang: highlight::detect(&session.path, &session.base_text),
            hl_cache: None,
            marks: None,
            pg_findings: None,
            check_enabled: check.is_some(),
            check,
            id,
            text: session.base_text.clone(),
            session,
            access,
            state: State::Ready,
            message: None,
            saved: None,
            trouble: None,
            trouble_seen: false,
            undoing: false,
            merging: false,
            discarded: None,
            moved: false,
            wrap: true,
            external: None,
            external_text: None,
            fonts_for: 0,
            light,
            find: Find::default(),
            goto: None,
            indent,
            // The caret at the top, not after the last line.
            pending_select: Some(0..0),
            scroll_to_line: None,
            focus_text: false,
            typing: false,
            last_height: 0.0,
            finger: None,
            deferred: Vec::new(),
        }
    }

    pub fn title(&self) -> String {
        let name = malasdoh_core::sftp::file_name(&self.session.path).to_string();
        let root = if self.access.is_sudo() { " (root)" } else { "" };
        let dirty = if self.trouble.is_some() {
            " ⚠"
        } else if self.is_modified() {
            " •"
        } else {
            ""
        };
        format!("{name}{root}{dirty}")
    }

    pub fn is_modified(&self) -> bool {
        self.session.is_modified(&self.text)
    }

    /// Did the last save get there? Nobody knows, or not yet.
    pub fn outcome_unknown(&self) -> bool {
        self.saving || self.trouble.as_ref().is_some_and(|t| matches!(t.kind, TroubleKind::Unconfirmed(_)))
    }

    /// Put the keyboard in the text next frame.
    pub fn focus(&mut self) {
        self.focus_text = true;
    }

    /// What a save turned out to have left on the server.
    pub fn settle(&mut self, found: Settled) {
        let stage = match self.trouble.as_ref().map(|t| &t.kind) {
            Some(TroubleKind::Unconfirmed(stage)) => Some(*stage),
            _ => None,
        };
        let kind = match found {
            Settled::Written if stage == Some(Stage::Checking) => TroubleKind::Unchecked,
            Settled::Written => {
                self.trouble = None;
                self.message = Some(("The save did reach the server: your version is there, whole.".into(), false));
                return;
            }
            Settled::Original => {
                self.trouble = None;
                self.message = Some((
                    "The server still has the version from before the save. Your changes are here; save them again."
                        .into(),
                    true,
                ));
                return;
            }
            Settled::Other(_) => TroubleKind::Mixed,
            Settled::Missing => TroubleKind::Missing,
        };
        if let Some(t) = &mut self.trouble {
            t.kind = kind;
            self.trouble_seen = false;
        }
    }

    /// Put `text` in place of the current one (a backup, or edits brought
    /// back). What was there can be brought back in turn.
    pub fn replace_text(&mut self, text: String) {
        self.replace(self.session.clone(), text);
    }

    /// [`Self::replace_text`], as an edit of `session`: the file as it was
    /// just read.
    pub fn replace(&mut self, session: EditSession, text: String) {
        let old = std::mem::replace(&mut self.text, text);
        let was = std::mem::replace(&mut self.session, session);
        self.merging = false;
        if was.is_modified(&old) && old != self.text {
            self.discarded = Some((was, old));
        }
    }

    /// Start a save, through review if the user wants one.
    pub fn request_save(&mut self, review: bool) -> Option<EditorAction> {
        self.undoing = false;
        if !self.is_modified() {
            self.message = Some(("No changes to save.".into(), false));
            return None;
        }
        if review || self.moved {
            self.state = State::Review(diff::diff(&self.session.base_text, &self.text, 3));
            None
        } else {
            Some(EditorAction::Save { over: Over::Nothing, check: true })
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, at: &Place) -> Option<EditorAction> {
        let mut action = None;
        let (font_size, review) = (at.font_size, at.review);

        // Row 1: the file, and the actions on the right. The path is cut
        // rather than pushing the buttons out of a narrow pane.
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let busy = matches!(self.state, State::Busy(_));
                let changed = self.is_modified();
                let save = if changed && !busy { look::primary(ui, "Save…") } else { egui::Button::new("Save…") };
                if ui
                    .add_enabled(!busy && changed, save)
                    .on_hover_text("Review the changes, then save them to the server (Ctrl+S)")
                    .on_disabled_hover_text(if busy { "Busy" } else { "Nothing to save" })
                    .clicked()
                {
                    action = self.request_save(review);
                }
                ui.menu_button("File ⏷", |ui| {
                    let mut item = |ui: &mut egui::Ui, on: bool, text: &str, tip: &str, a: EditorAction| {
                        if ui.add_enabled(on, egui::Button::new(text)).on_hover_text(tip).clicked() {
                            action = Some(a);
                            ui.close();
                        }
                    };
                    item(ui, at.connected, "Show in file list", "Go to its folder and select it", EditorAction::Reveal);
                    if ui.button("Copy path").clicked() {
                        ui.ctx().copy_text(self.session.path.clone());
                        ui.close();
                    }
                    ui.separator();
                    let compare = "With another server's copy, a local file or a backup";
                    item(ui, at.connected, "Compare with…", compare, EditorAction::Compare);
                    item(ui, true, "Change history…", "Every save made to this file", EditorAction::History);
                    item(ui, true, "Backups…", "Earlier versions, to look at or restore", EditorAction::Backups);
                    ui.separator();
                    if ui
                        .add_enabled(!busy && at.connected, egui::Button::new("Reload from the server…"))
                        .on_hover_text("Load the file again as it is on the server")
                        .clicked()
                    {
                        if changed {
                            self.state = State::AskReload;
                        } else {
                            action = Some(EditorAction::Reload);
                        }
                        ui.close();
                    }
                });
                if ui.button("🔍").on_hover_text("Find (Ctrl+F), replace (Ctrl+H), go to line (Ctrl+G)").clicked() {
                    self.find.open = !self.find.open;
                    self.find.focus = self.find.open;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if self.access.is_sudo() {
                        let s = look::sem(ui.ctx());
                        ui.label(RichText::new(" as root ").color(s.on_danger).background_color(s.danger))
                            .on_hover_text("Read and saved with sudo");
                    }
                    crate::browser::path_label(ui, &self.session.path);
                });
            });
        });
        // Where there is room for a few lines only, just what must be known.
        let calm = self.trouble.is_none() && matches!(self.state, State::Ready) && self.message.is_none();
        if !(self.typing && calm && crate::dlg::very_low(ui.ctx()))
            && let Some(a) = self.standing_ui(ui, at)
        {
            action = Some(a);
        }
        let touch = crate::look::is_touch(ui.ctx());
        let keys_up = touch && self.typing && crate::look::keyboard_up(ui.ctx());
        let status_id = egui::Id::new(("editor-status", self.id));
        // How the file is read and checked; wraps when narrow.
        let row = |ui: &mut egui::Ui| {
            // Always there (not only once the text has the cursor), so the
            // editor does not jump down when you start typing.
            let lines = count(self.text.lines().count(), "line");
            let pos = match self.cursor_pos(ui.ctx()) {
                Some((l, c)) => format!("Line {l}, column {c} · {lines}"),
                None => lines,
            };
            ui.label(RichText::new(pos).weak());
            let format = RichText::new(self.session.format.label()).weak();
            let kept = "The file's encoding and line endings. Both are kept when saving.";
            if self.is_modified() {
                ui.label(format).on_hover_text(kept);
            } else {
                ui.menu_button(format, |ui| {
                    ui.label(RichText::new("Characters look wrong? Read it as").weak());
                    if let Some(e) = pick_encoding(ui, Some(self.session.format.encoding)) {
                        action = Some(EditorAction::ReadAs(e));
                        ui.close();
                    }
                })
                .response
                .on_hover_text(kept);
            }
            // On one row if there is room, or else behind one button.
            if ui.available_width() > 420.0 {
                self.options_ui(ui);
            } else {
                let keep = egui::PopupCloseBehavior::CloseOnClickOutside;
                egui::containers::menu::MenuButton::new("Options ⏷")
                    .config(egui::containers::menu::MenuConfig::new().close_behavior(keep))
                    .ui(ui, |ui| self.options_ui(ui));
            }
        };
        if !keys_up {
            egui::Panel::bottom(status_id)
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 3)))
                .show(ui, |ui| ui.horizontal_wrapped(row));
        }

        // Not behind a question or a window that is open.
        if !crate::shortcut::blocked(ui.ctx())
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S))
            && matches!(self.state, State::Ready)
        {
            action = self.request_save(review);
        }
        self.shortcuts(ui);
        self.update_matches();
        self.find_ui(ui);

        if self.light.is_some() {
            self.light_ui(ui, font_size);
            if let Some(a) = self.modal_ui(ui.ctx(), at) {
                action = Some(a);
            }
            return action;
        }
        self.pg_findings_ui(ui);
        ui.separator();
        let te_id = egui::Id::new(("editor-text", self.id));
        if keys_up {
            self.touch_keys(ui, te_id);
        }
        let editing = ui.memory(|m| m.has_focus(te_id));
        self.typing = editing;
        if editing {
            self.edit_keys(ui, te_id);
        } else if !self.deferred.is_empty() {
            let mut held = std::mem::take(&mut self.deferred);
            ui.input_mut(|i| {
                held.append(&mut i.events);
                i.events = held;
            });
        }
        if let Some(sel) = self.pending_select.take() {
            let mut st = egui::text_edit::TextEditState::load(ui.ctx(), te_id).unwrap_or_default();
            st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(sel.start),
                egui::text::CCursor::new(sel.end),
            )));
            st.store(ui.ctx(), te_id);
        }
        if self.focus_text {
            // A click, on its tab for one, takes the focus from everything
            // it is not on: after that.
            if ui.input(|i| i.pointer.any_down() || i.pointer.any_released()) {
                ui.ctx().request_repaint();
            } else {
                self.focus_text = false;
                ui.memory_mut(|m| m.request_focus(te_id));
            }
        }

        let font = egui::FontId::monospace(font_size);
        let row_h = ui.ctx().fonts_mut(|f| f.row_height(&font));
        let lang = self.lang;
        let (matches, current) =
            if self.find.open { (self.find.matches.clone(), Some(self.find.current)) } else { (Vec::new(), None) };
        let mut cache = std::mem::take(&mut self.hl_cache);
        let wrap = self.wrap;
        let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
            // Re-tokenize only when something that affects colours changed.
            let key = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                let theme = crate::look::sem(ui.ctx()).stamp;
                (buf.as_str(), &matches, current, lang as u8, font.size.to_bits(), theme).hash(&mut h);
                h.finish()
            };
            let job = match &cache {
                Some((k, job)) if *k == key => job.clone(),
                _ => {
                    let pal = highlight::Palette::new(ui.visuals().text_color(), &crate::look::sem(ui.ctx()).syntax);
                    let job = highlight::layout(buf.as_str(), lang, &matches, current, &font, &pal);
                    cache = Some((key, job.clone()));
                    job
                }
            };
            let mut job = job;
            job.wrap.max_width = if wrap { wrap_width } else { f32::INFINITY };
            ui.ctx().fonts_mut(|f| f.layout_job(job))
        };
        let area = egui::ScrollArea::both().auto_shrink([false, false]).id_salt(("editor", self.id));
        let go_to = self.scroll_to_line.take();
        if self.fonts_for != self.text.len() {
            self.fonts_for = self.text.len();
            crate::fonts::need_all(ui.ctx(), &self.text);
        }
        let marks = self.line_marks();
        let height = ui.available_height();
        let mut show_caret = touch && editing && height < self.last_height - 60.0;
        self.last_height = height;
        if show_caret && ui.is_sizing_pass() {
            show_caret = false;
        }
        let before = egui::text_edit::TextEditState::load(ui.ctx(), te_id).and_then(|s| s.cursor.char_range());
        // As tall as the pane, so the text area reaches its bottom.
        let fill_h = (ui.available_height() - 4.0).max(row_h * 10.0);
        let lines = self.text.lines().count().max(1) + usize::from(self.text.ends_with('\n'));
        let digits = lines.to_string().len().max(3);
        let digit_w = ui.ctx().fonts_mut(|f| f.glyph_width(&font, '0'));
        let margin_w = 4.0 + 4.0 + digits as f32 * digit_w + 6.0;
        area.show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let margin_x = ui.cursor().left();
                ui.add_space(margin_w);
                let out = egui::TextEdit::multiline(&mut self.text)
                    .id(te_id)
                    .code_editor()
                    .lock_focus(true)
                    .desired_width(f32::INFINITY)
                    .desired_rows(10)
                    .min_size(egui::vec2(0.0, fill_h))
                    .layouter(&mut layouter)
                    .show(ui);
                if touch {
                    self.finger = finger(ui, &out, self.finger.take(), before);
                }
                if show_caret && let Some(c) = out.cursor_range {
                    let at = out.galley.pos_from_cursor(c.primary).translate(out.galley_pos.to_vec2());
                    ui.scroll_to_rect(at.expand(row_h), None);
                }
                // Where each line starts: a long one takes several rows.
                let tops = line_tops(&out.galley);
                let y = |line: usize| out.galley_pos.y + tops[line.min(tops.len() - 1)];
                if let Some(line) = go_to {
                    let top = egui::pos2(ui.clip_rect().left(), y(line));
                    let row = egui::Rect::from_min_size(top, egui::vec2(1.0, row_h));
                    ui.scroll_to_rect(row, Some(egui::Align::Center));
                }
                let clip = ui.clip_rect();
                let right = margin_x + margin_w - 6.0;
                let first = tops.partition_point(|t| out.galley_pos.y + t < clip.top() - row_h);
                for (i, top) in tops[..tops.len() - 1].iter().enumerate().skip(first) {
                    let y = out.galley_pos.y + top;
                    if y > clip.bottom() {
                        break;
                    }
                    ui.painter().text(
                        egui::pos2(right, y),
                        egui::Align2::RIGHT_TOP,
                        i + 1,
                        font.clone(),
                        ui.visuals().weak_text_color(),
                    );
                }
                gutter_ui(ui, egui::Rangef::new(margin_x, margin_x + 4.0), te_id.with("marks"), &marks, &y, row_h);
            });
        });

        self.hl_cache = cache;

        if let Some(a) = self.modal_ui(ui.ctx(), at) {
            action = Some(a);
        }
        action
    }

    /// What a touch screen's keyboard lacks for editing.
    fn touch_keys(&mut self, ui: &mut egui::Ui, te_id: egui::Id) {
        use egui::{Event, Key, Modifiers};
        const KEYS: [(&str, Key, Modifiers); 9] = [
            ("Undo", Key::Z, Modifiers::COMMAND),
            ("Redo", Key::Y, Modifiers::COMMAND),
            ("Tab", Key::Tab, Modifiers::NONE),
            ("⏴", Key::ArrowLeft, Modifiers::NONE),
            ("⏷", Key::ArrowDown, Modifiers::NONE),
            ("⏶", Key::ArrowUp, Modifiers::NONE),
            ("⏵", Key::ArrowRight, Modifiers::NONE),
            ("Home", Key::Home, Modifiers::NONE),
            ("End", Key::End, Modifiers::NONE),
        ];
        let mut events = Vec::new();
        egui::ScrollArea::horizontal().id_salt("touch-keys").show(ui, |ui| {
            ui.horizontal(|ui| {
                for (label, key, modifiers) in KEYS {
                    if ui.button(label).clicked() {
                        events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
                    }
                }
                if ui.button("Select all").clicked() {
                    let (key, modifiers) = (Key::A, Modifiers::COMMAND);
                    events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
                }
                if ui.button("Copy").clicked() {
                    events.push(Event::Copy);
                }
                if ui.button("Cut").clicked() {
                    events.push(Event::Cut);
                }
                if crate::clipboard::available()
                    && ui.button("Paste").clicked()
                    && let Some(text) = crate::clipboard::read()
                {
                    events.push(Event::Paste(text));
                }
                if ui.button("Find").clicked() {
                    self.find.open = true;
                    self.find.focus = true;
                }
            });
        });
        if !events.is_empty() {
            ui.memory_mut(|m| m.request_focus(te_id));
            ui.input_mut(|i| i.events.extend(events));
        }
    }

    /// A large file: only the lines on the screen are laid out.
    fn light_ui(&mut self, ui: &mut egui::Ui, font_size: f32) {
        let Some(starts) = &self.light else { return };
        let mut edit = false;
        ui.horizontal_wrapped(|ui| {
            let size = malasdoh_core::sftp::human_size(self.text.len() as u64);
            ui.label(format!("{size}: shown to be read."));
            edit = ui.button("Edit").on_hover_text("Typing in a file this large can be slow").clicked();
        });
        ui.separator();
        // Changed from outside the view: a backup or an external editor.
        if edit || self.is_modified() {
            self.light = None;
            self.focus_text = edit;
            return;
        }
        let font = egui::FontId::monospace(font_size);
        let row_h = ui.ctx().fonts_mut(|f| f.row_height(&font));
        let digits = starts.len().to_string().len();
        let found = self.find.open.then(|| self.find.matches.get(self.find.current)).flatten();
        let mark = crate::look::sem(ui.ctx()).syntax.find_current;
        let mut area = egui::ScrollArea::both().auto_shrink([false, false]).id_salt(("light", self.id));
        if let Some(line) = self.scroll_to_line.take() {
            let row = row_h + ui.spacing().item_spacing.y;
            area = area.vertical_scroll_offset((line as f32 * row - ui.available_height() / 2.0).max(0.0));
        }
        self.pending_select = None;
        area.show_rows(ui, row_h, starts.len(), |ui, range| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            for n in range {
                let (from, to) = (starts[n], starts.get(n + 1).map_or(self.text.len(), |e| e - 1));
                let line = &self.text[from..to];
                // One endless line (minified) is cut: it would take as long
                // as the whole file.
                let line = &line[..textops::floor(line, 4000)];
                let mut job = egui::text::LayoutJob::default();
                let plain = |color| egui::TextFormat { font_id: font.clone(), color, ..Default::default() };
                job.append(&format!("{:>digits$}  ", n + 1), 0.0, plain(ui.visuals().weak_text_color()));
                let text = ui.visuals().text_color();
                match found.filter(|r| r.start >= from && r.end <= from + line.len()) {
                    Some(r) => {
                        let (a, b) = (r.start - from, r.end - from);
                        job.append(&line[..a], 0.0, plain(text));
                        let hit = egui::TextFormat { background: mark, ..plain(crate::look::readable(text, mark)) };
                        job.append(&line[a..b], 0.0, hit);
                        job.append(&line[b..], 0.0, plain(text));
                    }
                    None => job.append(line, 0.0, plain(text)),
                }
                ui.label(job);
            }
        });
    }

    /// Warn about settings the PostgreSQL version will refuse (it would not
    /// start); click one to go to its line.
    fn pg_findings_ui(&mut self, ui: &mut egui::Ui) {
        if !malasdoh_core::pgconf::is_settings_file(&self.session.path) {
            return;
        }
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.text.hash(&mut h);
            h.finish()
        };
        if self.pg_findings.as_ref().is_none_or(|(k, _)| *k != key) {
            self.pg_findings = Some((key, malasdoh_core::pgconf::lint(&self.session.path, &self.text)));
        }
        let Some((_, findings)) = &self.pg_findings else { return };
        let mut go = None;
        for f in findings.iter().take(4) {
            let text = RichText::new(format!("⚠ Line {}: {}", f.line, f.message)).color(ui.visuals().warn_fg_color);
            if ui.add(egui::Label::new(text).sense(egui::Sense::click())).on_hover_text("Go to the line").clicked() {
                go = Some(f.line);
            }
        }
        if findings.len() > 4 {
            ui.colored_label(ui.visuals().warn_fg_color, format!("… and {} more", findings.len() - 4));
        }
        if let Some(n) = go {
            let c = textops::line_start(&self.text, n);
            self.pending_select = Some(c..c);
            self.scroll_to_line = Some(n - 1);
            self.focus_text = true;
        }
    }

    /// The gutter marks for the current text, recomputed only when it changed.
    fn line_marks(&mut self) -> Vec<diff::LineMark> {
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (&self.text, &self.session.base_text).hash(&mut h);
            h.finish()
        };
        match &self.marks {
            Some((k, m)) if *k == key => m.clone(),
            _ => {
                let m = diff::line_marks(&self.session.base_text, &self.text);
                self.marks = Some((key, m.clone()));
                m
            }
        }
    }

    fn shortcuts(&mut self, ui: &mut egui::Ui) {
        use egui::{Key, Modifiers};
        let (f, h, g, f3, sf3) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::COMMAND, Key::F),
                i.consume_key(Modifiers::COMMAND, Key::H),
                i.consume_key(Modifiers::COMMAND, Key::G),
                i.consume_key(Modifiers::NONE, Key::F3),
                i.consume_key(Modifiers::SHIFT, Key::F3),
            )
        });
        if f || h {
            self.find.open = true;
            self.find.replace_open |= h;
            self.find.focus = true;
        }
        if g {
            self.goto = Some((String::new(), true));
        }
        if f3 {
            self.step_match(1);
        }
        if sf3 {
            self.step_match(-1);
        }
    }

    fn update_matches(&mut self) {
        if !self.find.open {
            return;
        }
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (&self.text, &self.find.query, self.find.case_sensitive, self.find.regex).hash(&mut h);
            h.finish()
        };
        if key != self.find.key {
            self.find.key = key;
            self.find.error = None;
            self.find.matches = match self.find.expression() {
                None => textops::find_all(&self.text, &self.find.query, self.find.case_sensitive),
                Some(Ok(e)) => e.find_iter(&self.text).map(|m| m.range()).collect(),
                Some(Err(e)) => {
                    self.find.error = Some(e);
                    Vec::new()
                }
            };
            self.find.current = self.find.current.min(self.find.matches.len().saturating_sub(1));
        }
    }

    /// Move to the next (+1) or previous (-1) match, selecting and revealing it.
    fn step_match(&mut self, dir: isize) {
        self.find.open = true;
        self.update_matches();
        let n = self.find.matches.len();
        if n == 0 {
            return;
        }
        self.find.current = ((self.find.current as isize + dir).rem_euclid(n as isize)) as usize;
        self.reveal_match();
    }

    fn reveal_match(&mut self) {
        let Some(r) = self.find.matches.get(self.find.current).cloned() else { return };
        let (a, b) = (textops::byte_to_char(&self.text, r.start), textops::byte_to_char(&self.text, r.end));
        self.pending_select = Some(a..b);
        self.scroll_to_line = Some(textops::line_of(&self.text, r.start));
    }

    fn find_ui(&mut self, ui: &mut egui::Ui) {
        if let Some((line, focus)) = &mut self.goto {
            let mut close = false;
            let mut go = None;
            ui.horizontal(|ui| {
                ui.label("Go to line:");
                let r = ui.add(egui::TextEdit::singleline(line).desired_width(80.0));
                if std::mem::take(focus) {
                    r.request_focus();
                }
                // Consume the Enter, or the editor (focused next) would get it too.
                if (r.lost_focus() || r.has_focus())
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
                {
                    go = line.trim().parse::<usize>().ok().filter(|n| *n > 0);
                    close = true;
                }
                if ui.small_button("✖").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                    self.focus_text = true;
                }
            });
            if let Some(n) = go {
                let c = textops::line_start(&self.text, n);
                self.pending_select = Some(c..c);
                self.scroll_to_line = Some(n - 1);
                self.focus_text = true;
            }
            if close {
                self.goto = None;
            }
        }
        if !self.find.open {
            return;
        }
        let n = self.find.matches.len();
        let mut step = 0;
        let mut replace_one = false;
        let mut replace_all = false;
        let (mut left, mut shut) = (false, false);
        ui.horizontal(|ui| {
            let arrow = if self.find.replace_open { "⏷" } else { "⏵" };
            if ui.small_button(arrow).on_hover_text("Replace (Ctrl+H)").clicked() {
                self.find.replace_open = !self.find.replace_open;
            }
            ui.label("Find:");
            let r = ui.add(egui::TextEdit::singleline(&mut self.find.query).desired_width(220.0));
            if std::mem::take(&mut self.find.focus) {
                r.request_focus();
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                step = if ui.input(|i| i.modifiers.shift) { -1 } else { 1 };
                r.request_focus();
            }
            ui.toggle_value(&mut self.find.case_sensitive, "Aa").on_hover_text("Match case");
            ui.toggle_value(&mut self.find.regex, ".*")
                .on_hover_text("Regular expression; $1 in Replace is what its first ( ) found");
            if self.find.query.is_empty() {
                ui.label(RichText::new("").weak());
            } else if let Some(e) = &self.find.error {
                ui.colored_label(ui.visuals().warn_fg_color, e);
            } else if n == 0 {
                ui.colored_label(ui.visuals().warn_fg_color, "no matches");
            } else {
                ui.label(format!("{} of {n}", self.find.current + 1));
            }
            if ui.small_button("⬆").on_hover_text("Previous (Shift+F3)").clicked() {
                step = -1;
            }
            if ui.small_button("⬇").on_hover_text("Next (F3, Enter)").clicked() {
                step = 1;
            }
            // Escape has taken the keyboard from the box by now.
            left |= r.has_focus() || r.lost_focus();
            shut = ui.small_button("✖").clicked();
        });
        if self.find.replace_open {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                ui.label("Replace:");
                let r = ui.add(egui::TextEdit::singleline(&mut self.find.with).desired_width(220.0));
                left |= r.has_focus() || r.lost_focus();
                replace_one = ui.add_enabled(n > 0, egui::Button::new("Replace")).clicked();
                replace_all = ui.add_enabled(n > 0, egui::Button::new(format!("Replace all ({n})"))).clicked();
            });
        }
        if replace_one && let Some(r) = self.find.matches.get(self.find.current).cloned() {
            let mut with = self.find.with.clone();
            if let Some(Ok(e)) = self.find.expression()
                && let Some(c) = e.captures_at(&self.text, r.start)
            {
                with.clear();
                c.expand(&self.find.with, &mut with);
            }
            self.text.replace_range(r, &with);
            self.update_matches();
            if !self.find.matches.is_empty() {
                // The next match now sits at the same index.
                self.find.current %= self.find.matches.len();
                self.reveal_match();
            }
        }
        if replace_all {
            let n = match self.find.expression() {
                Some(Ok(e)) => textops::replace_all_matching(&mut self.text, &e, &self.find.with),
                Some(Err(_)) => 0,
                None => {
                    textops::replace_all(&mut self.text, &self.find.query, &self.find.with, self.find.case_sensitive)
                }
            };
            self.message = Some((format!("Replaced {n} {}.", if n == 1 { "match" } else { "matches" }), false));
            self.update_matches();
        }
        if step != 0 {
            self.step_match(step);
        }
        if shut || (left && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))) {
            self.find.open = false;
            self.focus_text = true;
        }
    }

    /// Enter keeps indentation; Tab and Shift+Tab indent with the file's own
    /// style instead of inserting a literal tab.
    ///
    /// The text box applies keys in order, but we must apply Enter/Tab
    /// ourselves, at the cursor as it is after every key typed before it. So
    /// each frame handles at most one of them, first, and events after the
    /// next one wait for the following frame.
    fn edit_keys(&mut self, ui: &mut egui::Ui, te_id: egui::Id) {
        use egui::{Event, Key};
        let special = |e: &Event| {
            matches!(e, Event::Key { key: Key::Enter | Key::Tab, pressed: true, modifiers, .. }
                if !modifiers.ctrl && !modifiers.alt && !modifiers.command && (!modifiers.shift || matches!(e, Event::Key { key: Key::Tab, .. })))
                // A closing bracket lines up with its opener.
                || matches!(e, Event::Text(t) if matches!(t.as_str(), "}" | "]" | ")"))
        };
        let mut handle = None;
        ui.input_mut(|i| {
            let mut events = std::mem::take(&mut self.deferred);
            events.append(&mut i.events);
            if events.first().is_some_and(special) {
                handle = Some(events.remove(0));
            }
            if let Some(k) = events.iter().position(special) {
                self.deferred = events.split_off(k);
            }
            i.events = events;
        });
        if !self.deferred.is_empty() {
            ui.ctx().request_repaint();
        }
        let Some(event) = handle else { return };
        let Some(range) = egui::text_edit::TextEditState::load(ui.ctx(), te_id).and_then(|s| s.cursor.char_range())
        else {
            return;
        };
        let r = range.as_sorted_char_range();
        let sel = r.start.0..r.end.0;
        if let Event::Text(t) = &event {
            let c = t.chars().next().unwrap_or('}');
            let at = textops::type_closer(&mut self.text, sel, c, self.indent);
            self.pending_select = Some(at..at);
            return;
        }
        let Event::Key { key, modifiers, .. } = event else { return };
        let new_sel = if key == Key::Enter {
            let c = textops::newline_with_indent(&mut self.text, sel, self.indent);
            c..c
        } else {
            textops::indent(&mut self.text, sel, self.indent, modifiers.shift)
        };
        self.pending_select = Some(new_sel);
    }

    /// "Ln 12, Col 5" for the status line.
    fn cursor_pos(&self, ctx: &egui::Context) -> Option<(usize, usize)> {
        let te_id = egui::Id::new(("editor-text", self.id));
        let c = egui::text_edit::TextEditState::load(ctx, te_id)?.cursor.char_range()?.primary.index.0;
        let b = textops::char_to_byte(&self.text, c);
        let line = textops::line_of(&self.text, b);
        let line_start = self.text[..b].rfind('\n').map(|i| i + 1).unwrap_or(0);
        Some((line + 1, self.text[line_start..b].chars().count() + 1))
    }

    /// How the file is coloured, indented, wrapped and checked.
    fn options_ui(&mut self, ui: &mut egui::Ui) {
        egui::ComboBox::from_id_salt(("lang", self.id))
            .selected_text(self.lang.label())
            .width(110.0)
            .show_ui(ui, |ui| {
                for l in highlight::Lang::ALL {
                    ui.selectable_value(&mut self.lang, l, l.label());
                }
            })
            .response
            .on_hover_text("Colours for this kind of file");
        egui::ComboBox::from_id_salt(("indent", self.id))
            .selected_text(self.indent.label())
            .width(80.0)
            .show_ui(ui, |ui| {
                for i in [Indent::Spaces(2), Indent::Spaces(4), Indent::Spaces(8), Indent::Tab] {
                    ui.selectable_value(&mut self.indent, i, i.label());
                }
            })
            .response
            .on_hover_text("What the Tab key types");
        ui.checkbox(&mut self.wrap, "Wrap lines");
        if let Some(rule) = &self.check {
            let when = match rule.when {
                CheckWhen::BeforeWrite => "on a copy before writing; nothing is written if it fails",
                CheckWhen::AfterWrite => "after writing; the original is put back if it fails",
            };
            let mut tip = format!("Runs {} {when}.", malasdoh_core::validate::describe(&rule.check));
            if !rule.reload.trim().is_empty() {
                tip.push_str(&format!("\nThen: {}", malasdoh_core::validate::describe(&rule.reload)));
            }
            ui.checkbox(&mut self.check_enabled, format!("{} check when saving", rule.name)).on_hover_text(tip);
        }
    }

    /// Where the file stands: only here, on the server, verified, or in
    /// need of repair. Always one line at least, so nothing jumps.
    fn standing_ui(&mut self, ui: &mut egui::Ui, at: &Place) -> Option<EditorAction> {
        let mut action = None;
        let sem = look::sem(ui.ctx());
        if let Some(t) = &self.trouble {
            let mut fix = false;
            egui::Frame::group(ui.style()).stroke(egui::Stroke::new(1.0, sem.bad)).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("⚠ {}", t.title())).strong().color(sem.bad));
                    fix = ui.button("What to do…").clicked();
                });
            });
            if fix {
                self.trouble_seen = false;
            }
        }
        let modified = self.is_modified();
        let places = if modified { self.line_marks().len() } else { 0 };
        ui.horizontal_wrapped(|ui| {
            if let State::Busy(what) = &self.state {
                ui.spinner();
                ui.label(what);
            } else if modified {
                ui.label(look::dot(sem.warn, 10.0));
                let n = if places > 0 { format!(" in {}", count(places, "place")) } else { String::new() };
                ui.label(format!("Unsaved changes{n}, only in this editor."));
                if !at.connected {
                    ui.label("Not connected: reconnect to save them.");
                }
            } else if let Some(s) = &self.saved {
                let mut undo = false;
                ui.label(RichText::new("✔").color(sem.good));
                let text = format!("{} · {}", s.steps.join(" · "), crate::dlg::ago(s.at));
                let mut tip = "The version before it is kept:".to_string();
                if let Some(b) = &s.local_backup {
                    tip.push_str(&format!("\non this computer: {}", b.display()));
                }
                if let Some(b) = &s.remote_backup {
                    tip.push_str(&format!("\non the server: {b}"));
                }
                let r = ui.label(text);
                if s.local_backup.is_some() || s.remote_backup.is_some() {
                    r.on_hover_text(tip);
                }
                if ui
                    .small_button("Undo this save…")
                    .on_hover_text("Bring the version before it back into the editor, to review and save")
                    .clicked()
                {
                    undo = true;
                }
                if undo {
                    let previous = s.previous.clone();
                    self.replace_text(previous);
                    self.message = None;
                    if self.is_modified() {
                        self.undoing = true;
                        self.state = State::Review(diff::diff(&self.session.base_text, &self.text, 3));
                    }
                }
            } else {
                ui.label(RichText::new(format!("No changes. As it was on {} when opened.", at.who.name)).weak());
            }
        });
        if let Some((name, cmd)) = self.saved.as_ref().filter(|_| !modified).and_then(|s| s.applies.clone()) {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("{name} goes on with the old version until it is told."));
                let tip = format!("Puts “{cmd}” in a terminal, for you to run");
                if at.connected && ui.small_button(&cmd).on_hover_text(tip).clicked() {
                    action = Some(EditorAction::TypeInTerminal(cmd));
                }
            });
        }
        if let Some(w) = self.saved.as_ref().and_then(|s| s.warning.as_ref()) {
            ui.colored_label(sem.warn, format!("⚠ {w}"));
        }
        if let Some((msg, is_err)) = self.message.clone() {
            ui.horizontal_wrapped(|ui| {
                let color = if is_err { sem.bad } else { ui.visuals().text_color() };
                ui.colored_label(color, msg);
                if ui.small_button("✖").on_hover_text("Dismiss").clicked() {
                    self.message = None;
                }
            });
        }
        if self.discarded.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.label("Your earlier edits are kept until this file is closed.");
                if ui.small_button("Bring them back").clicked()
                    && let Some((session, old)) = self.discarded.take()
                {
                    self.replace(session, old);
                }
                if ui.small_button("✖").on_hover_text("Forget them").clicked() {
                    self.discarded = None;
                }
            });
        }
        if matches!(self.state, State::Ready)
            && self.trouble.is_some()
            && !self.trouble_seen
            && let Some(a) = self.trouble_ui(ui.ctx(), at)
        {
            action = Some(a);
        }
        action
    }

    /// The dialog for a save that went wrong on the server.
    fn trouble_ui(&mut self, ctx: &egui::Context, at: &Place) -> Option<EditorAction> {
        let t = self.trouble.clone()?;
        let mut action = None;
        let mut close = false;
        let mut done = false;
        crate::dlg::modal(ctx, egui::Id::new(("trouble", self.id)), |ui| {
            ui.set_max_width(at_most(ui, 620.0));
            ui.heading(format!("⚠ {}", t.title()));
            at.who.line(ui);
            ui.monospace(&self.session.path);
            ui.add_space(4.0);
            ui.label(t.explain());
            ui.label("Your edits are still in the editor.");
            if let Some(b) = &t.backup {
                ui.horizontal_wrapped(|ui| {
                    ui.label("The version from before the save is on this computer:");
                    ui.monospace(b.display().to_string());
                    if ui.small_button("Copy path").clicked() {
                        ui.ctx().copy_text(b.display().to_string());
                    }
                });
            }
            if !t.error.is_empty() {
                ui.collapsing("Details", |ui| {
                    ui.add(egui::Label::new(RichText::new(&t.error).monospace()).selectable(true));
                });
            }
            if !at.connected {
                ui.colored_label(ui.visuals().warn_fg_color, "Not connected. Reconnect to carry on.");
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let on = at.connected;
                match t.kind {
                    TroubleKind::Unconfirmed(_) => {
                        if ui.add_enabled(on, look::primary(ui, "Look at the server")).clicked() {
                            action = Some(EditorAction::LookAgain);
                        }
                    }
                    TroubleKind::Unchecked => {
                        if ui.button("Keep this version").clicked() {
                            done = true;
                        }
                        if ui
                            .add_enabled(on && t.backup.is_some(), egui::Button::new("Put the original back"))
                            .clicked()
                        {
                            action = Some(EditorAction::PutBack);
                        }
                    }
                    _ => {
                        let back = look::primary(ui, "Put the original back");
                        if ui
                            .add_enabled(on && t.backup.is_some(), back)
                            .on_hover_text("What the server has now is backed up on this computer first")
                            .clicked()
                        {
                            action = Some(EditorAction::PutBack);
                        }
                        if t.kind == TroubleKind::Missing
                            && ui.add_enabled(on, egui::Button::new("Create it with my version")).clicked()
                        {
                            action = Some(EditorAction::Save { over: Over::Deleted, check: true });
                        }
                    }
                }
                if ui
                    .button("Back to the editor")
                    .on_hover_text("The warning stays above the file until this is settled")
                    .clicked()
                    || escape(ui)
                {
                    close = true;
                }
            });
        });
        if done {
            self.trouble = None;
        }
        if close || action.is_some() {
            self.trouble_seen = true;
        }
        action
    }

    /// What saving does, in order, for the review.
    fn steps(&self, server: &str) -> String {
        let mut v = vec!["back up the current version on this computer".to_string()];
        let rule = self.check.as_ref().filter(|_| self.check_enabled);
        if let Some(r) = rule.filter(|r| r.when == CheckWhen::BeforeWrite) {
            v.push(format!("check a copy with {}", malasdoh_core::validate::describe(&r.check)));
        }
        v.push(format!("write it to {server}"));
        v.push("read it back to verify".into());
        if let Some(r) = rule {
            if r.when == CheckWhen::AfterWrite {
                v.push(format!(
                    "check it with {} (the original is put back if that fails)",
                    malasdoh_core::validate::describe(&r.check)
                ));
            }
            if !r.reload.trim().is_empty() {
                v.push(format!("run {}", malasdoh_core::validate::describe(&r.reload)));
            }
        }
        format!(
            "Saving will: {}.",
            v.iter().enumerate().map(|(i, s)| format!("{}. {s}", i + 1)).collect::<Vec<_>>().join("  ")
        )
    }

    fn modal_ui(&mut self, ctx: &egui::Context, at: &Place) -> Option<EditorAction> {
        let mut action = None;
        let mut close = false;
        let mut by_hand = false;
        let mut note = None;
        let low = crate::dlg::low(ctx);
        let name = malasdoh_core::sftp::file_name(&self.session.path).to_string();
        let height = (ctx.content_rect().height() - 330.0).clamp(160.0, 640.0);
        // Who and what, at the top of each dialog.
        let head = |ui: &mut egui::Ui, title: String, width: f32| {
            ui.set_max_width(at_most(ui, width));
            ui.heading(title);
            at.who.line(ui);
            if !low {
                crate::browser::path_label(ui, &self.session.path);
                ui.add_space(4.0);
            }
        };
        let wide = (ctx.content_rect().width() - 120.0).clamp(300.0, 1200.0);
        match &self.state {
            State::Review(d) => {
                crate::dlg::modal(ctx, egui::Id::new(("review", self.id)), |ui| {
                    ui.set_min_width(at_most(ui, wide.min(760.0)));
                    // Not "now": whether it has changed since is checked when saving.
                    let last = format!("As last read from {}", at.who.name);
                    let (title, names) = if self.undoing {
                        let last = format!("As you saved it to {}", at.who.name);
                        (format!("Undo the last save of {name}?"), [last, "Before that save".to_string()])
                    } else {
                        (format!("Save changes to {name}?"), [last, "Your version".to_string()])
                    };
                    let names = [names[0].as_str(), names[1].as_str()];
                    let foot = egui::Id::new("review-foot");
                    crate::dlg::above(ui, foot, |ui| {
                        head(ui, title, wide);
                        if self.merging {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                "Someone else saved this file while you edited. Lines that go away here may be theirs.",
                            );
                        }
                        crate::diffview::show(ui, d, egui::Id::new(("review-diff", self.id)), height, names);
                        ui.add_space(4.0);
                        ui.label(RichText::new(self.steps(&at.who.name)).weak());
                        if self.access.is_sudo() {
                            ui.label("It is written as root.");
                        }
                    });
                    crate::dlg::foot(ui, foot, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            // Production: a second Enter by habit does not save.
                            let careful = at.who.is_production();
                            let label = match self.undoing {
                                true => format!("Put it back on {}", at.who.name),
                                false => format!("Save to {}", at.who.name),
                            };
                            let save = if careful { look::danger(ui, label) } else { look::primary(ui, label) };
                            let key = if careful { "Ctrl+Enter" } else { "Enter" };
                            if ui.add_enabled(at.connected, save).on_hover_text(key).clicked()
                                || (at.connected && enter(ui, careful))
                            {
                                action = Some(EditorAction::Save { over: Over::Nothing, check: true });
                            }
                            if ui.button("Keep editing").on_hover_text("Esc").clicked() || escape(ui) {
                                close = true;
                            }
                            if ui.button("Copy as patch").clicked() {
                                ui.ctx().copy_text(diff::unified(
                                    &self.session.base_text,
                                    &self.text,
                                    &self.session.path,
                                ));
                            }
                            if !at.connected {
                                ui.colored_label(ui.visuals().warn_fg_color, "Not connected: reconnect to save.");
                            } else if careful && !crate::look::is_touch(ui.ctx()) {
                                ui.label(RichText::new("Ctrl+Enter saves (production)").weak());
                            }
                        })
                    });
                });
            }
            State::Conflict { diff: d, theirs, merged, own } => {
                let mut take_merge = false;
                crate::dlg::modal(ctx, egui::Id::new(("conflict", self.id)), |ui| {
                    ui.set_min_width(at_most(ui, wide.min(760.0)));
                    let foot = egui::Id::new("conflict-foot");
                    crate::dlg::above(ui, foot, |ui| {
                        head(ui, format!("{name} changed on the server"), wide);
                        let what = if *own {
                            "The server still has the version from your save that failed. Overwrite it if yours is now \
                         right, or put the original back from the warning above the file."
                        } else {
                            "It was saved by someone else, or by a program, after you opened it. Nothing has been \
                         written, and your edits are still in the editor."
                        };
                        if !low {
                            ui.label(what);
                        }
                        let names = [&format!("On {} now", at.who.name) as &str, "Your version"];
                        crate::diffview::show(ui, d, egui::Id::new(("conflict-diff", self.id)), height - 90.0, names);
                    });
                    ui.add_space(6.0);
                    crate::dlg::foot(ui, foot, |ui| {
                        let both = |ui: &mut egui::Ui| {
                            let r = ui.add(look::primary(ui, "Combine both, then review")).on_hover_text("Enter");
                            r.clicked() || enter(ui, false)
                        };
                        let by = |ui: &mut egui::Ui| {
                            ui.add(look::primary(ui, if *own { "Keep editing" } else { "Merge by hand" })).clicked()
                        };
                        let keep = |ui: &mut egui::Ui| {
                            (merged.is_some() || !*own) && ui.button("Keep editing").on_hover_text("Esc").clicked()
                        };
                        let over = |ui: &mut egui::Ui| {
                            let b = look::danger(ui, "Overwrite the server's version");
                            let over = Over::Seen(theirs.clone());
                            let tip = "Their change is lost from the server. It is backed up on this computer first.";
                            (ui.add_enabled(at.connected, b).on_hover_text(tip).clicked())
                                .then_some(EditorAction::Save { over, check: true })
                        };
                        let load = |ui: &mut egui::Ui| {
                            let b = look::danger(ui, "Drop my edits, load theirs");
                            ui.add_enabled(at.connected, b).clicked().then_some(EditorAction::Reload)
                        };
                        if low {
                            ui.horizontal_wrapped(|ui| {
                                if merged.is_some() {
                                    take_merge = both(ui);
                                } else if by(ui) {
                                    (close, by_hand) = (true, !*own);
                                }
                                close |= keep(ui);
                                action = over(ui).or(load(ui));
                            });
                            return;
                        }
                        ui.horizontal_wrapped(|ui| {
                            if merged.is_some() {
                                take_merge = both(ui);
                                ui.label(
                                    "Recommended. The two sets of changes are in different places, so both can be \
                                     kept. Nothing is saved yet.",
                                );
                            } else {
                                if by(ui) {
                                    (close, by_hand) = (true, !*own);
                                }
                                ui.label(
                                    "Recommended. Both changed the same lines. The editor marks how yours differs \
                                     from the server's version now; bring in what you need from it, then save.",
                                );
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            close |= keep(ui);
                            if ui.button("Copy my version").clicked() {
                                ui.ctx().copy_text(self.text.clone());
                            }
                            if ui.button("Copy the server's version").clicked() {
                                let t = self.session.decode(theirs).map(|(t, _)| t);
                                ui.ctx().copy_text(t.unwrap_or_else(|_| String::from_utf8_lossy(theirs).into_owned()));
                            }
                        });
                        ui.separator();
                        ui.label(RichText::new("Or keep only one of them").strong());
                        ui.horizontal_wrapped(|ui| {
                            action = over(ui);
                            ui.label("Their change is lost from the server. It is backed up on this computer first.");
                        });
                        ui.horizontal_wrapped(|ui| {
                            action = action.take().or(load(ui));
                            ui.label(
                                "The server is not touched. Your edits can be brought back until you close the file.",
                            );
                        });
                    });
                    if escape(ui) {
                        close = true;
                    }
                });
                if take_merge {
                    let merged = merged.clone().unwrap();
                    match self.session.rebase(theirs) {
                        Ok(()) => {
                            self.merging = true;
                            self.text = merged;
                            self.state = State::Review(diff::diff(&self.session.base_text, &self.text, 3));
                            self.message =
                                Some(("Both sets of changes are combined here. Not saved yet.".into(), false));
                        }
                        Err(e) => {
                            self.state = State::Ready;
                            self.message = Some((format!("They could not be combined: {e:#}"), true));
                        }
                    }
                    return action;
                }
                if by_hand {
                    // From now on it is their version that yours is compared
                    // with, and that has to be there still when saving.
                    match self.session.rebase(theirs) {
                        Ok(()) => self.merging = true,
                        Err(e) => note = Some(format!("The server's version cannot be shown as text: {e:#}")),
                    }
                }
            }
            State::NeedsSudo(err) => {
                crate::dlg::modal(ctx, egui::Id::new(("sudo", self.id)), |ui| {
                    head(ui, format!("No permission to change {name}"), 560.0);
                    ui.label("Nothing was written. Your edits are still in the editor.");
                    let root = at.who.is_root();
                    ui.label(if root {
                        "You are root there, so it is not about the file's owner: it may be marked immutable (see \
                         lsattr), or be on a file system mounted read-only."
                    } else {
                        "Root can change it. The file keeps its owner and permissions."
                    });
                    ui.collapsing("Details", |ui| ui.monospace(err));
                    ui.horizontal_wrapped(|ui| {
                        // No Enter: it would raise privileges by habit.
                        if !root && ui.add_enabled(at.connected, egui::Button::new("Save as root (sudo)")).clicked() {
                            action = Some(EditorAction::RetryWithSudo);
                        }
                        if ui.button("Keep editing").on_hover_text("Esc").clicked() || escape(ui) {
                            close = true;
                        }
                    });
                });
            }
            State::CheckFailed { rule, output, rolled_back } => {
                crate::dlg::modal(ctx, egui::Id::new(("check-failed", self.id)), |ui| {
                    head(ui, format!("Not saved: the {rule} check failed"), 900.0);
                    ui.label(if *rolled_back {
                        "Your version was written, failed the check, and the original was put back and verified. The \
                         server is as it was, and nothing was reloaded."
                    } else {
                        "A copy of your version failed the check, so the file itself was not touched."
                    });
                    ui.label("Your edits are still in the editor.");
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(height - 60.0).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(output).monospace()).selectable(true));
                        });
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui.add(look::primary(ui, "Keep editing")).on_hover_text("Enter or Esc").clicked()
                            || escape(ui)
                            || enter(ui, false)
                        {
                            close = true;
                            let first = output.lines().next().unwrap_or_default().trim();
                            note = Some(format!("Not saved: the {rule} check failed. {first}"));
                        }
                        if ui.button("Copy the output").clicked() {
                            ui.ctx().copy_text(output.clone());
                        }
                        ui.separator();
                        if ui
                            .add_enabled(at.connected, look::danger(ui, "Save without the check"))
                            .on_hover_text("Writes it although the check failed. The original is backed up first.")
                            .clicked()
                        {
                            action = Some(EditorAction::Save { over: Over::Nothing, check: false });
                        }
                    });
                });
            }
            State::Deleted => {
                crate::dlg::modal(ctx, egui::Id::new(("deleted", self.id)), |ui| {
                    head(ui, format!("{name} is no longer on the server"), 560.0);
                    ui.label(
                        "It was deleted or moved after you opened it. Nothing was written; your edits are still in \
                         the editor.",
                    );
                    ui.label("Creating it again makes a new file, owned by you, that anyone on the server can read.");
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(at.connected, egui::Button::new("Create it with my version")).clicked() {
                            action = Some(EditorAction::Save { over: Over::Deleted, check: true });
                        }
                        if ui.button("Copy my version").clicked() {
                            ui.ctx().copy_text(self.text.clone());
                        }
                        if ui.button("Keep editing").on_hover_text("Esc").clicked() || escape(ui) {
                            close = true;
                        }
                    });
                });
            }
            State::AskReload => {
                crate::dlg::modal(ctx, egui::Id::new(("reload", self.id)), |ui| {
                    head(ui, format!("Reload {name} without your changes?"), 560.0);
                    ui.label(
                        "The server's version replaces the text in the editor. Your unsaved changes can be brought \
                         back until you close the file.",
                    );
                    ui.horizontal_wrapped(|ui| {
                        if ui.add(look::danger(ui, "Reload")).clicked() {
                            action = Some(EditorAction::Reload);
                        }
                        if ui.button("Keep editing").on_hover_text("Esc").clicked() || escape(ui) {
                            close = true;
                        }
                    });
                });
            }
            State::Ready | State::Busy(_) => {}
        }
        if let Some(n) = note {
            self.message = Some((n, true));
        }
        if close {
            self.state = State::Ready;
            // Not undone after all: the file is what was saved.
            if std::mem::take(&mut self.undoing) {
                self.text = self.session.base_text.clone();
            }
        }
        action
    }
}

/// The top of each line of the text within `galley`, and the bottom of the
/// last: a wrapped line has several rows but one number.
fn line_tops(galley: &egui::Galley) -> Vec<f32> {
    let mut tops = Vec::with_capacity(galley.rows.len() + 1);
    let mut starts = true;
    for r in &galley.rows {
        if starts {
            tops.push(r.pos.y);
        }
        starts = r.ends_with_newline;
    }
    tops.push(galley.rows.last().map(|r| r.rect().bottom()).unwrap_or(0.0));
    tops
}

/// Coloured marks beside the line numbers: green for added lines, blue for
/// changed ones, a red notch where lines were removed. Hovering one shows
/// what was there before. `y` is where a line starts.
fn gutter_ui(
    ui: &egui::Ui,
    x: egui::Rangef,
    id: egui::Id,
    marks: &[diff::LineMark],
    y: &dyn Fn(usize) -> f32,
    row_h: f32,
) {
    use diff::MarkKind;
    let sem = look::sem(ui.ctx());
    let mut hit = None;
    let mut hits = None;
    for (i, m) in marks.iter().enumerate() {
        let span = match m.kind {
            MarkKind::Deleted => egui::Rangef::new(y(m.start) - 4.0, y(m.start) + 4.0),
            _ => egui::Rangef::new(y(m.start), y(m.start + m.len)),
        };
        let r = egui::Rect::from_x_y_ranges(x, span);
        if !ui.is_rect_visible(r) {
            continue;
        }
        match m.kind {
            MarkKind::Added => drop(ui.painter().rect_filled(r, 1.0, sem.good)),
            MarkKind::Changed => drop(ui.painter().rect_filled(r, 1.0, sem.info)),
            MarkKind::Deleted => {
                let pts = vec![r.left_top(), egui::pos2(r.right() + 2.0, r.center().y), r.left_bottom()];
                ui.painter().add(egui::Shape::convex_polygon(pts, sem.bad, egui::Stroke::NONE));
            }
        }
        let resp = ui.interact(r.expand2(egui::vec2(3.0, row_h * 0.1)), id.with(i), egui::Sense::hover());
        if resp.hovered() {
            hit = Some(m);
            hits = Some(resp);
        }
    }
    let (Some(m), Some(resp)) = (hit, hits) else { return };
    let show = |s: &str| {
        let lines: Vec<&str> = s.lines().collect();
        if lines.iter().all(|l| l.trim().is_empty()) {
            return format!("({} empty line{})", lines.len(), if lines.len() == 1 { "" } else { "s" });
        }
        let mut out = lines.iter().take(12).copied().collect::<Vec<_>>().join("\n");
        if lines.len() > 12 {
            out.push_str(&format!("\n… and {} more lines", lines.len() - 12));
        }
        out
    };
    resp.on_hover_ui_at_pointer(|ui| match m.kind {
        MarkKind::Added => {
            ui.label(format!("{} added since the file was opened or saved", count(m.len, "line")));
        }
        MarkKind::Changed => {
            ui.label("Changed. It was:");
            ui.label(RichText::new(show(&m.old)).monospace());
        }
        MarkKind::Deleted => {
            ui.label("Removed here:");
            ui.label(RichText::new(show(&m.old)).monospace());
        }
    });
}

/// A finger drawn over the text scrolls it, as everywhere else on a touch
/// screen; held still for a moment first, it selects.
fn finger(
    ui: &mut egui::Ui,
    out: &egui::text_edit::TextEditOutput,
    was: Option<(Option<egui::text::CCursorRange>, bool)>,
    before: Option<egui::text::CCursorRange>,
) -> Option<(Option<egui::text::CCursorRange>, bool)> {
    let r = &out.response;
    if !r.is_pointer_button_down_on() {
        return None;
    }
    let (kept, mut selects) = was.unwrap_or((before, false));
    if r.drag_started() {
        let held = ui.input(|i| i.pointer.press_start_time().map_or(0.0, |t| i.time - t));
        selects = held > 0.4;
    }
    if r.dragged() && !selects {
        let mut state = out.state.clone();
        state.cursor.set_char_range(kept);
        state.store(ui.ctx(), r.id);
        ui.scroll_with_delta_animation(r.drag_delta(), egui::style::ScrollAnimation::none());
    }
    Some((kept, selects))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Key, Modifiers};

    fn editor(base: &str, text: &str) -> Editor {
        let s = EditSession::new("/etc/x.conf", base.as_bytes()).unwrap();
        let mut e = Editor::new(1, s, Access::Sftp, None);
        e.text = text.into();
        e
    }

    fn who(env: &str) -> Who {
        Who {
            name: "web-1".into(),
            address: "root@web-1".into(),
            env: malasdoh_core::environment::Environment::named(env),
        }
    }

    /// Shows the editor, then again with `key` pressed.
    fn press(e: &mut Editor, who: &Who, key: Key, modifiers: Modifiers) -> Option<EditorAction> {
        let mut got = None;
        crate::testui::press(key, modifiers, |ui| {
            let at = Place { who, connected: true, font_size: 13.0, review: true };
            got = e.ui(ui, &at).or(got.take());
        });
        got
    }

    #[test]
    fn escape_closes_find_and_goes_back_to_the_text() {
        let mut e = editor("a\n", "a\n");
        e.find.open = true;
        e.find.focus = true;
        // Opened, then Escape, which egui takes the focus away for.
        let ctx = egui::Context::default();
        let at = Place { who: &who(""), connected: true, font_size: 13.0, review: true };
        crate::testui::frame(&ctx, vec![], |ui| drop(e.ui(ui, &at)));
        crate::testui::frame(&ctx, vec![], |ui| drop(e.ui(ui, &at)));
        let esc = crate::testui::key(Key::Escape, Modifiers::NONE);
        crate::testui::frame(&ctx, vec![esc], |ui| drop(e.ui(ui, &at)));
        assert!(!e.find.open);
        for _ in 0..2 {
            crate::testui::frame(&ctx, vec![], |ui| drop(e.ui(ui, &at)));
        }
        crate::testui::frame(&ctx, vec![egui::Event::Text("x".into())], |ui| drop(e.ui(ui, &at)));
        assert_eq!(e.text, "xa\n");
    }

    #[test]
    fn a_conflict_can_be_merged_by_hand() {
        let ctx = egui::Context::default();
        let mut e = editor("port 1\n", "port 2\n");
        let theirs = b"port 3\n".to_vec();
        let d = diff::diff("port 3\n", "port 2\n", 3);
        let conflict = || State::Conflict { diff: d.clone(), theirs: theirs.clone(), merged: None, own: false };
        e.state = conflict();
        let who = who("");
        let at = Place { who: &who, connected: true, font_size: 13.0, review: true };
        // Escape changes nothing: the next save finds the conflict again.
        press(&mut e, &who, Key::Escape, Modifiers::NONE);
        assert!(matches!(e.state, State::Ready) && e.session.base_text == "port 1\n" && !e.merging);
        e.state = conflict();
        for _ in 0..2 {
            crate::testui::frame(&ctx, vec![], |ui| drop(e.ui(ui, &at)));
        }
        crate::testui::click(&ctx, "Merge by hand", |ui| drop(e.ui(ui, &at)));
        assert!(matches!(e.state, State::Ready) && e.merging);
        // Mine is still there, now compared with theirs.
        assert_eq!((e.text.as_str(), e.session.base_text.as_str()), ("port 2\n", "port 3\n"));
    }

    #[test]
    fn not_undoing_a_save_leaves_the_file_as_saved() {
        let mut e = editor("new\n", "old\n");
        e.undoing = true;
        e.state = State::Review(diff::diff("new\n", "old\n", 3));
        press(&mut e, &who(""), Key::Escape, Modifiers::NONE);
        assert!(matches!(e.state, State::Ready) && !e.is_modified());
        // A review of one's own edits keeps them.
        let mut e = editor("new\n", "mine\n");
        e.state = State::Review(diff::diff("new\n", "mine\n", 3));
        press(&mut e, &who(""), Key::Escape, Modifiers::NONE);
        assert_eq!(e.text, "mine\n");
    }

    #[test]
    fn a_large_file_opens_to_be_read() {
        let text = "a line of text\n".repeat(LIGHT_ABOVE / 15 + 1);
        let mut e = editor(&text, &text);
        assert!(e.light.is_some());
        press(&mut e, &who(""), Key::X, Modifiers::NONE);
        assert!(e.light.is_some() && !e.is_modified());
        // A backup put into it is edited as any other text.
        e.replace_text("short\n".into());
        press(&mut e, &who(""), Key::X, Modifiers::NONE);
        assert!(e.light.is_none());
        assert!(editor("a\n", "a\n").light.is_none());
    }

    #[test]
    fn enter_never_raises_privileges_or_picks_a_side() {
        let states = [
            State::NeedsSudo("permission denied".into()),
            State::Conflict { diff: diff::diff("a\n", "b\n", 3), theirs: b"a\n".to_vec(), merged: None, own: false },
            State::Deleted,
            State::AskReload,
        ];
        for state in states {
            let mut e = editor("x\n", "b\n");
            e.state = state;
            assert!(press(&mut e, &who(""), Key::Enter, Modifiers::NONE).is_none());
            assert_eq!(e.text, "b\n");
            // Escape always means "keep editing".
            assert!(press(&mut e, &who(""), Key::Escape, Modifiers::NONE).is_none());
            assert!(matches!(e.state, State::Ready));
        }
    }

    #[test]
    fn saving_to_production_takes_more_than_enter() {
        let review = || State::Review(diff::diff("a\n", "b\n", 3));
        let mut e = editor("a\n", "b\n");
        e.state = review();
        assert!(press(&mut e, &who("Production"), Key::Enter, Modifiers::NONE).is_none());
        let saved = press(&mut e, &who("Production"), Key::Enter, Modifiers::COMMAND);
        assert!(matches!(saved, Some(EditorAction::Save { over: Over::Nothing, check: true })));
        let mut e = editor("a\n", "b\n");
        e.state = review();
        let saved = press(&mut e, &who("Staging"), Key::Enter, Modifiers::NONE);
        assert!(matches!(saved, Some(EditorAction::Save { over: Over::Nothing, check: true })));
    }

    #[test]
    fn a_wrapped_line_has_one_number() {
        let ctx = egui::Context::default();
        let mut tops = Vec::new();
        crate::testui::frame(&ctx, vec![], |ui| {
            let font = egui::FontId::monospace(13.0);
            let text = format!("one\n{}\nthree\n", "word ".repeat(100));
            let galley = ui.painter().layout(text, font, egui::Color32::WHITE, 200.0);
            assert!(galley.rows.len() > 10);
            tops = line_tops(&galley);
        });
        // Three lines, the empty one after the last newline, and the end.
        assert_eq!(tops.len(), 5);
        assert!(tops[2] - tops[1] > 5.0 * (tops[1] - tops[0]));
    }

    #[test]
    fn edits_given_up_can_be_brought_back() {
        let mut e = editor("a\n", "mine\n");
        e.replace_text("a\n".into());
        assert_eq!(e.discarded.as_ref().map(|d| d.1.as_str()), Some("mine\n"));
        // Undoing or reloading after that keeps them.
        e.replace_text("a\n".into());
        assert!(e.discarded.is_some());
        // Nothing of the user's was lost: nothing to bring back.
        let mut e = editor("a\n", "a\n");
        e.replace_text("backup\n".into());
        assert!(e.discarded.is_none());
    }

    #[test]
    fn a_backup_is_compared_with_what_was_just_read() {
        // Opened as v1, with an edit; the server has v2 by now.
        let mut e = editor("v1\n", "v1 edited\n");
        let now = EditSession::new("/etc/x.conf", b"v2\n").unwrap();
        e.replace(now, "v1\n".into());
        assert!(e.is_modified(), "the backup differs from the server's version");
        // Brought back, the edit is still one of v1: saving it finds v2.
        let (session, text) = e.discarded.take().unwrap();
        assert_eq!((session.base_text.as_str(), text.as_str()), ("v1\n", "v1 edited\n"));
    }

    #[test]
    fn a_check_that_did_not_run_is_not_called_passed() {
        let report = |outcome, reload| SaveReport {
            bytes: 1,
            local_backup: None,
            remote_backup: None,
            check: Some(malasdoh_core::edit::CheckReport { rule: "nginx".into(), outcome, reload, note: None }),
            previous: String::new(),
        };
        let output = String::new;
        let passed = SaveNote::new(report(CheckOutcome::Passed { output: output() }, None), "web-1");
        assert_eq!((passed.text.as_str(), passed.warn), ("saved, nginx check passed", false));
        let missing = SaveNote::new(report(CheckOutcome::Unavailable { output: output() }, None), "web-1");
        assert!(missing.warn && missing.text.starts_with("saved. Not checked"), "{}", missing.text);
        let failed = Some((false, "no such unit".to_string()));
        let reload = SaveNote::new(report(CheckOutcome::Passed { output: output() }, failed), "web-1");
        assert!(reload.warn && reload.text.contains("reloading the service failed"), "{}", reload.text);
    }

    #[test]
    fn a_file_of_another_server_is_always_reviewed() {
        let mut e = editor("a\n", "b\n");
        e.moved = true;
        assert!(e.request_save(false).is_none());
        assert!(matches!(e.state, State::Review(_)));
    }

    #[test]
    fn a_save_cut_short_is_settled_by_what_is_there() {
        let trouble = |stage| Trouble {
            kind: TroubleKind::Unconfirmed(stage),
            error: "connection lost".into(),
            backup: Some("/b/x".into()),
            text: "b\n".into(),
        };
        let mut e = editor("a\n", "b\n");
        e.trouble = Some(trouble(Stage::ReadingBack));
        e.settle(Settled::Written);
        assert_eq!(e.trouble, None);
        // Written but never checked is not the same as saved.
        e.trouble = Some(trouble(Stage::Checking));
        e.settle(Settled::Written);
        assert_eq!(e.trouble.as_ref().unwrap().kind, TroubleKind::Unchecked);
        e.trouble = Some(trouble(Stage::Writing));
        e.settle(Settled::Other(b"b".to_vec()));
        assert_eq!(e.trouble.as_ref().unwrap().kind, TroubleKind::Mixed);
        assert!(e.title().contains('⚠'));
    }
}
