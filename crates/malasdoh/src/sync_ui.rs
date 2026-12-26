//! The window that compares two folders and syncs them.

use crate::dlg::FitScreen as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use egui::RichText;
use malasdoh_core::replace::DIFF_MAX;
use malasdoh_core::sftp::{Progress, RemoteFs, human_size};
use malasdoh_core::sync::{self, Action, Direction, Plan, SyncOptions, SyncReport};
use malasdoh_core::transfer::{self, Checker, Way};

use crate::replace_ui::TextSlot;

use crate::bridge::SessionId;
use crate::dlg::count;
use crate::identity::Who;
use crate::session::{SessionMsg, Shared};

pub enum SyncMsg {
    Planned(Result<(Plan, PathBuf, String), String>),
    /// With the roots it ran for.
    Done(Result<SyncReport, String>, PathBuf, String),
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Planning,
    /// The plan, with the roots it was made for (the fields may change after).
    Planned(Plan, PathBuf, String),
    Running(Arc<Progress>),
    Done(SyncReport),
    Failed(String),
}

#[derive(Default)]
pub struct SyncWindow {
    pub open: bool,
    pub remote: String,
    local: String,
    opts: SyncOptions,
    exclude_text: String,
    phase: Phase,
    /// What was compared. Once the fields say something else, the plan is not
    /// what they describe, and is not run.
    planned_for: Option<(String, String, SyncOptions, String)>,
    /// The plan row whose changes are shown, and both its texts once read.
    showing: Option<(String, TextSlot)>,
    /// What the plan that ran had left out: those are not the same.
    left_out: Vec<String>,
}

impl SyncWindow {
    pub fn running(&self) -> bool {
        matches!(self.phase, Phase::Running(_))
    }

    fn asked(&self) -> (String, String, SyncOptions, String) {
        (self.local.clone(), self.remote.clone(), self.opts.clone(), self.exclude_text.clone())
    }

    /// Opens it for the folders shown: the server's, and this computer's when
    /// its files are shown too.
    pub fn show_for(&mut self, remote_dir: &str, local_dir: Option<&str>) {
        self.open = true;
        if self.remote.is_empty() || matches!(self.phase, Phase::Idle | Phase::Done(_) | Phase::Failed(_)) {
            self.remote = remote_dir.to_string();
            if let Some(dir) = local_dir {
                self.local = dir.to_string();
            }
        }
        if self.exclude_text.is_empty() {
            self.exclude_text = self.opts.exclude.join(", ");
        }
    }

    pub fn handle(&mut self, msg: SyncMsg) {
        self.showing = None;
        self.phase = match msg {
            SyncMsg::Planned(Ok((p, l, r))) => Phase::Planned(p, l, r),
            SyncMsg::Done(Ok(r), ..) => Phase::Done(r),
            SyncMsg::Planned(Err(e)) | SyncMsg::Done(Err(e), ..) => Phase::Failed(e),
        };
    }

    /// `checker`: the connection (and sudo password, as root) for checksums;
    /// `backups`: where to back up server files before replacing or
    /// deleting them (none: no backups).
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        who: &Who,
        fs: Option<&RemoteFs>,
        checker: Option<(Arc<malasdoh_core::ssh::Connection>, Option<Option<String>>)>,
        backups: Option<PathBuf>,
        shared: &Shared,
        session: SessionId,
    ) {
        if !self.open {
            return;
        }
        let mut open = true;
        let mut compare = false;
        let mut run = false;
        let mut show = None;
        let shown = egui::Window::new(format!("Sync folders with {}", who.name))
            .id(egui::Id::new(("sync", session)))
            .open(&mut open)
            .default_width(720.0)
            .fit_to_screen(ctx)
            .show(ctx, |ui| {
                let busy = matches!(self.phase, Phase::Planning | Phase::Running(_));
                who.line(ui);
                ui.add_enabled_ui(!busy, |ui| {
                    egui::Grid::new(("sync-form", session)).num_columns(2).show(ui, |ui| {
                        ui.label("This computer");
                        ui.horizontal(|ui| {
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.local)
                                    .desired_width(crate::dlg::field_width(ui, 420.0))
                                    .hint_text("C:\\site or ~/site"),
                            );
                            crate::dlg::first_field(ui, &r);
                            if ui.button("Browse…").clicked()
                                && let Some(d) = crate::dialogs::FileDialog::new()
                                    .id("sync-folder")
                                    .set_title("Local folder")
                                    .pick_folder()
                            {
                                self.local = d.display().to_string();
                            }
                        });
                        ui.end_row();
                        ui.label("On the server");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.remote)
                                .desired_width(crate::dlg::field_width(ui, 420.0)),
                        );
                        ui.end_row();
                        ui.label("Direction");
                        ui.horizontal_wrapped(|ui| {
                            for d in [Direction::Upload, Direction::Download, Direction::Both] {
                                ui.radio_value(&mut self.opts.direction, d, d.label());
                            }
                        });
                        ui.end_row();
                        ui.label("Options");
                        ui.vertical(|ui| {
                            let delete = match self.opts.direction {
                                Direction::Upload => "Delete files on the server that are not on this computer",
                                Direction::Download => "Delete files on this computer that are not on the server",
                                Direction::Both => "Delete nothing: with both ways, missing files are copied",
                            };
                            ui.add_enabled(
                                self.opts.direction != Direction::Both,
                                egui::Checkbox::new(&mut self.opts.delete_extra, delete),
                            );
                            ui.checkbox(&mut self.opts.compare_contents, "Compare contents when size and time match");
                        });
                        ui.end_row();
                        ui.label("Skip names");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.exclude_text)
                                .desired_width(crate::dlg::field_width(ui, 420.0))
                                .hint_text(".git, node_modules, *.log"),
                        );
                        ui.end_row();
                    });
                    let stale = self.planned_for.as_ref() != Some(&self.asked());
                    let b = if stale || !matches!(self.phase, Phase::Planned(..)) {
                        crate::look::primary(ui, "Compare")
                    } else {
                        egui::Button::new("Compare again")
                    };
                    compare = ui.add(b).on_hover_text("Works out what differs. Changes nothing.").clicked();
                });
                ui.separator();
                let stale = self.planned_for.as_ref() != Some(&self.asked());
                match &mut self.phase {
                    Phase::Idle => {
                        ui.label("Compare first: every copy and deletion is listed before anything happens.");
                    }
                    Phase::Planning => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Comparing…");
                        });
                    }
                    Phase::Planned(plan, ..) => {
                        if plan.items.is_empty() {
                            ui.label(format!("Already in sync ({} files unchanged).", plan.unchanged));
                        } else {
                            show = plan_ui(ui, plan, self.showing.as_ref().map(|(r, _)| r.as_str()), session);
                            if let Some((rel, slot)) = &self.showing {
                                changes_ui(ui, rel, slot, session);
                            }
                            if backups.is_some() {
                                ui.label(
                                    RichText::new(
                                        "Files on the server are backed up on this computer before they are \
                                         replaced or deleted (Backups… on a file shows them).",
                                    )
                                    .weak()
                                    .small(),
                                );
                            }
                            let t = Totals::of(plan);
                            t.ui(ui, who, backups.is_some());
                            if stale {
                                ui.colored_label(
                                    ui.visuals().warn_fg_color,
                                    "The folders or options have changed since: compare again first.",
                                );
                            }
                            ui.horizontal(|ui| {
                                // Named after what it does; red when that includes deleting.
                                let label = t.button(&who.name);
                                let b = if t.deletes() > 0 {
                                    crate::look::danger(ui, label)
                                } else {
                                    crate::look::primary(ui, label)
                                };
                                run = ui.add_enabled(t.any() && !stale, b).clicked();
                                if ui.small_button("Tick all").clicked() {
                                    plan.items.iter_mut().for_each(|i| i.enabled = true);
                                }
                                if ui.small_button("Untick all").clicked() {
                                    plan.items.iter_mut().for_each(|i| i.enabled = false);
                                }
                                let deletes = |i: &sync::PlanItem| {
                                    matches!(i.action, Action::DeleteRemote { .. } | Action::DeleteLocal { .. })
                                };
                                if plan.items.iter().any(deletes) && ui.small_button("Untick deletions").clicked() {
                                    plan.items.iter_mut().filter(|i| deletes(i)).for_each(|i| i.enabled = false);
                                }
                            });
                        }
                        if !plan.skipped.is_empty() {
                            egui::CollapsingHeader::new(format!("Skipped ({})", plan.skipped.len())).show(ui, |ui| {
                                for s in &plan.skipped {
                                    ui.monospace(s);
                                }
                            });
                        }
                    }
                    Phase::Running(p) => {
                        ui.add(egui::ProgressBar::new(p.fraction()).show_percentage());
                        ui.label(p.current.lock().unwrap().clone());
                        if ui.button("Stop").on_hover_text("What is already copied or deleted stays so").clicked() {
                            p.cancel.store(true, Ordering::Relaxed);
                        }
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                    }
                    Phase::Done(r) => {
                        let done = count(r.done, "change");
                        let failed = count(r.failed.len(), "failure");
                        if r.stopped {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                format!("Stopped after {done}, which stay as they are. Compare again to go on."),
                            );
                        } else if r.failed.is_empty() {
                            match self.left_out.len() {
                                0 => ui.label(format!("✔ In sync: {done} made.")),
                                n => ui.colored_label(
                                    ui.visuals().warn_fg_color,
                                    format!("⚠ {done} made. In sync except for {} left out.", count(n, "item")),
                                ),
                            };
                        } else {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                format!("⚠ Not all of it: {done} made, {failed}. Compare again to retry the rest."),
                            );
                        }
                        if !self.left_out.is_empty() {
                            egui::CollapsingHeader::new(format!("Left out ({})", self.left_out.len())).show(ui, |ui| {
                                egui::ScrollArea::vertical().id_salt("sync-left").max_height(160.0).show(ui, |ui| {
                                    self.left_out.iter().for_each(|s| drop(ui.monospace(s)));
                                });
                            });
                        }
                        if !r.backups.is_empty() {
                            ui.label(format!(
                                "{} on the server backed up first (Backups… on each file).",
                                count(r.backups.len(), "file")
                            ));
                            let deleted: Vec<_> = r.backups.iter().filter(|(_, _, up)| !*up).collect();
                            if !deleted.is_empty() {
                                ui.label(RichText::new("Backups of the deleted files:").weak());
                                egui::ScrollArea::vertical().id_salt("sync-backups").max_height(160.0).show(ui, |ui| {
                                    for (rel, path, _) in deleted {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.monospace(rel);
                                            let path = RichText::new(path.display().to_string()).weak().small();
                                            ui.add(egui::Label::new(path).selectable(true));
                                        });
                                    }
                                });
                            }
                        }
                        if !r.too_big.is_empty() {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                format!(
                                    "Not backed up, being over {}: {}",
                                    human_size(malasdoh_core::replace::BACKUP_MAX),
                                    r.too_big.join(", ")
                                ),
                            );
                        }
                        if r.verified > 0 {
                            ui.label(format!(
                                "{} compared by checksum after copying: they match.",
                                count(r.verified, "file")
                            ));
                        }
                        if let Some(why) = &r.unverified {
                            ui.label(RichText::new(format!("Not compared by checksum: {why}.")).weak());
                        }
                        egui::ScrollArea::vertical().id_salt("sync-failed").max_height(160.0).show(ui, |ui| {
                            for (path, e) in &r.failed {
                                ui.colored_label(ui.visuals().error_fg_color, format!("✖ {path}: {e}"));
                            }
                        });
                    }
                    Phase::Failed(e) => {
                        ui.colored_label(ui.visuals().error_fg_color, e.as_str());
                    }
                }
            });
        if crate::dlg::closes(ctx, &shown) {
            open = false;
        }
        self.open = open;
        let Some(fs) = fs else { return };
        if let Some(rel) = show {
            self.load_changes(rel, fs, shared, ctx);
        }
        self.opts.exclude =
            self.exclude_text.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        if compare {
            let local = malasdoh_core::paths::expand_tilde(self.local.trim());
            let remote = self.remote.trim().to_string();
            if self.local.trim().is_empty() || remote.is_empty() {
                self.phase = Phase::Failed("Choose both folders first.".into());
                return;
            }
            self.phase = Phase::Planning;
            self.planned_for = Some(self.asked());
            let (fs, opts, events, checker) = (fs.clone(), self.opts.clone(), shared.events.clone(), checker.clone());
            shared.rt.spawn(async move {
                let checker = checker.map(|(c, sudo)| Checker::new(c, sudo));
                let r = sync::plan(&fs, &local, &remote, &opts, checker.as_ref())
                    .await
                    .map(|p| (p, local, remote))
                    .map_err(|e| format!("{e:#}"));
                events.session(session, SessionMsg::Sync(SyncMsg::Planned(r)));
            });
        }
        if run && let Phase::Planned(plan, local, remote) = std::mem::take(&mut self.phase) {
            let progress = Arc::new(Progress::default());
            self.left_out = plan.skipped.clone();
            self.phase = Phase::Running(progress.clone());
            let (fs, events) = (fs.clone(), shared.events.clone());
            let topts = shared.transfer.read().unwrap().clone();
            shared.rt.spawn(async move {
                let checker = checker.map(|(c, sudo)| Checker::new(c, sudo));
                let r =
                    sync::execute(&fs, &local, &remote, &plan, &progress, &topts, checker.as_ref(), backups.as_deref())
                        .await
                        .map_err(|e| format!("{e:#}"));
                events.session(session, SessionMsg::Sync(SyncMsg::Done(r, local, remote)));
            });
        }
    }
}

/// What the ticked rows come to, for each side.
#[derive(Default, Debug, PartialEq)]
struct Totals {
    up: usize,
    up_replaces: usize,
    down: usize,
    down_replaces: usize,
    folders: usize,
    del_server: usize,
    del_here: usize,
    /// Of the files replaced or deleted on the server, those too big for a
    /// backup.
    too_big: usize,
    bytes: u64,
}

impl Totals {
    fn of(plan: &Plan) -> Self {
        let mut t = Self { bytes: plan.bytes(), ..Default::default() };
        for i in plan.items.iter().filter(|i| i.enabled) {
            let replaces = usize::from(i.replaces.is_some());
            if matches!(i.action, Action::Upload { .. } | Action::DeleteRemote { .. })
                && i.replaces.is_some_and(|size| size > malasdoh_core::replace::BACKUP_MAX)
            {
                t.too_big += 1;
            }
            match i.action {
                Action::Upload { .. } => (t.up += 1, t.up_replaces += replaces),
                Action::Download { .. } => (t.down += 1, t.down_replaces += replaces),
                Action::MkdirLocal | Action::MkdirRemote => (t.folders += 1, ()),
                Action::DeleteRemote { .. } => (t.del_server += 1, ()),
                Action::DeleteLocal { .. } => (t.del_here += 1, ()),
            };
        }
        t
    }

    fn any(&self) -> bool {
        self.up + self.down + self.folders + self.deletes() > 0
    }

    fn deletes(&self) -> usize {
        self.del_server + self.del_here
    }

    /// "Upload 3 and delete 2 on web-1".
    fn button(&self, server: &str) -> String {
        let mut v = Vec::new();
        for (n, text) in [
            (self.up, format!("upload {}", self.up)),
            (self.down, format!("download {}", self.down)),
            (self.del_server, format!("delete {} on {server}", self.del_server)),
            (self.del_here, format!("delete {} on this computer", self.del_here)),
        ] {
            if n > 0 {
                v.push(text);
            }
        }
        if v.is_empty() {
            v.push(if self.folders > 0 {
                format!("create {}", count(self.folders, "folder"))
            } else {
                "nothing ticked".into()
            });
        }
        let last = v.pop().unwrap_or_default();
        let text = if v.is_empty() { last } else { format!("{} and {last}", v.join(", ")) };
        let mut c = text.chars();
        c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
    }

    /// What it replaces and deletes, side by side with whether that can be undone.
    fn ui(&self, ui: &mut egui::Ui, who: &Who, backed_up: bool) {
        let mut lines = Vec::new();
        if self.up_replaces + self.del_server > 0 {
            let undo = match (backed_up, self.too_big) {
                (true, 0) => "backed up first".to_string(),
                (true, n) => format!(
                    "backed up first, except {} over {} (NOT backed up)",
                    count(n, "file"),
                    human_size(malasdoh_core::replace::BACKUP_MAX)
                ),
                (false, _) => "NOT backed up (Settings > Transfers)".to_string(),
            };
            lines.push((
                format!(
                    "On {}: {} replaced, {} deleted, {undo}.",
                    who.name,
                    count(self.up_replaces, "file"),
                    self.del_server
                ),
                self.del_server > 0 || !backed_up,
            ));
        }
        if self.down_replaces + self.del_here > 0 {
            lines.push((
                format!(
                    "On this computer: {} replaced, {} deleted. There is no backup of these.",
                    count(self.down_replaces, "file"),
                    self.del_here
                ),
                true,
            ));
        }
        for (text, warn) in lines {
            let text = RichText::new(text);
            ui.label(if warn { text.color(ui.visuals().warn_fg_color) } else { text });
        }
        if self.bytes > 0 {
            ui.label(RichText::new(format!("{} to copy.", human_size(self.bytes))).weak());
        }
    }
}

/// The plan's rows; returns a row whose changes to show (or hide).
fn plan_ui(ui: &mut egui::Ui, plan: &mut Plan, showing: Option<&str>, session: SessionId) -> Option<Option<String>> {
    let mut show = None;
    ui.label(format!(
        "{} to make, {} already the same. Untick what you do not want.",
        count(plan.items.len(), "change"),
        count(plan.unchanged, "file")
    ));
    let row_h = ui.spacing().interact_size.y + 2.0;
    let n = plan.items.len();
    // Only the rows in view are drawn: a folder can hold thousands.
    egui::ScrollArea::vertical().id_salt(("plan", session)).max_height(260.0).show_rows(ui, row_h, n, |ui, rows| {
        for it in &mut plan.items[rows] {
            let dir_text = |dir: bool| if dir { "folder " } else { "" };
            let (what, danger) = match &it.action {
                Action::MkdirRemote => ("Create folder on server".to_string(), false),
                Action::MkdirLocal => ("Create folder here".to_string(), false),
                Action::Upload { size } if it.replaces.is_some() => {
                    (format!("Upload, replaces  {}", human_size(*size)), false)
                }
                Action::Upload { size } => (format!("Upload, new  {}", human_size(*size)), false),
                Action::Download { size } if it.replaces.is_some() => {
                    (format!("Download, replaces  {}", human_size(*size)), false)
                }
                Action::Download { size } => (format!("Download, new  {}", human_size(*size)), false),
                Action::DeleteRemote { dir } => (format!("Delete {}on server", dir_text(*dir)), true),
                Action::DeleteLocal { dir } => (format!("Delete {}on this computer", dir_text(*dir)), true),
            };
            ui.horizontal(|ui| {
                ui.set_min_height(row_h - 2.0);
                ui.checkbox(&mut it.enabled, "");
                let t = RichText::new(what);
                let t = if danger { t.color(ui.visuals().error_fg_color).strong() } else { t };
                let cell = |ui: &mut egui::Ui, w: f32, l: egui::Label| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(w, row_h - 2.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.set_min_width(w);
                            ui.add(l)
                        },
                    )
                    .inner
                };
                cell(ui, 185.0, egui::Label::new(t).truncate());
                let w = (ui.available_width() - 290.0).max(120.0);
                cell(ui, w, egui::Label::new(RichText::new(&it.rel).monospace()).truncate()).on_hover_text(&it.rel);
                let back = matches!(it.reason, sync::NEWER_THERE | sync::NEWER_HERE);
                let why = RichText::new(it.reason);
                let why = if back { why.color(ui.visuals().warn_fg_color) } else { why.weak() };
                cell(ui, 170.0, egui::Label::new(why).truncate()).on_hover_text(match back {
                    true => "It was changed after the one that would replace it: maybe someone else's work",
                    false => it.reason,
                });
                let copy = matches!(it.action, Action::Upload { .. } | Action::Download { .. });
                if copy && it.replaces.is_some_and(|old| old <= DIFF_MAX) && it.action_size() <= DIFF_MAX {
                    let shown = showing == Some(it.rel.as_str());
                    if ui.selectable_label(shown, "Show changes").clicked() {
                        show = Some((!shown).then(|| it.rel.clone()));
                    }
                }
            });
        }
    });
    show
}

/// Both versions of a plan row, as a diff.
fn changes_ui(ui: &mut egui::Ui, rel: &str, slot: &TextSlot, session: SessionId) {
    ui.separator();
    ui.label(RichText::new(format!("{rel}: what the copy changes")).strong());
    match slot.lock().unwrap().clone() {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading both copies…");
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        }
        Some(Err(e)) => {
            ui.colored_label(ui.visuals().warn_fg_color, format!("Cannot show it: {e}"));
        }
        Some(Ok((texts, diff))) => {
            if let Some(n) = &texts.note {
                ui.colored_label(ui.visuals().warn_fg_color, n);
            }
            if diff.is_empty() {
                ui.label("The text is the same.");
            } else {
                crate::diffview::show(
                    ui,
                    &diff,
                    egui::Id::new(("sync-diff", session, rel)),
                    260.0,
                    ["There now", "Replacing it"],
                );
            }
        }
    }
    ui.separator();
}

impl SyncWindow {
    /// Reads both versions of a plan row for [`changes_ui`]; `None` hides it.
    fn load_changes(&mut self, rel: Option<String>, fs: &RemoteFs, shared: &Shared, ctx: &egui::Context) {
        let Some(rel) = rel else {
            self.showing = None;
            return;
        };
        let Phase::Planned(plan, local, remote) = &self.phase else { return };
        let Some(it) = plan.items.iter().find(|i| i.rel == rel) else { return };
        let way = if matches!(it.action, Action::Upload { .. }) { Way::Up } else { Way::Down };
        let local = rel.split('/').fold(local.clone(), |p, c| p.join(c));
        let file =
            transfer::job_of(way, vec![(local, malasdoh_core::sftp::join(remote, &rel), it.action_size(), true)])
                .files
                .remove(0);
        let slot = TextSlot::default();
        self.showing = Some((rel, slot.clone()));
        let (fs, ctx) = (fs.clone(), ctx.clone());
        shared.rt.spawn(async move {
            let got = malasdoh_core::replace::texts(&fs, way, &file)
                .await
                .map(|t| {
                    let d = malasdoh_core::diff::diff(&t.old, &t.new, 3);
                    (t, d)
                })
                .map_err(|e| format!("{e:#}"));
            *slot.lock().unwrap() = Some(got);
            ctx.request_repaint();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(action: Action, replaces: Option<u64>) -> sync::PlanItem {
        sync::PlanItem { rel: "a".into(), action, reason: "", enabled: true, replaces }
    }

    #[test]
    fn the_button_says_what_happens_where() {
        let mut plan = Plan::default();
        assert_eq!(Totals::of(&plan).button("web-1"), "Nothing ticked");
        plan.items.push(item(Action::MkdirRemote, None));
        assert_eq!(Totals::of(&plan).button("web-1"), "Create 1 folder");
        plan.items.push(item(Action::Upload { size: 5 }, Some(3)));
        plan.items.push(item(Action::DeleteRemote { dir: false }, None));
        assert_eq!(Totals::of(&plan).button("web-1"), "Upload 1 and delete 1 on web-1");
        plan.items.push(item(Action::DeleteLocal { dir: true }, None));
        assert_eq!(Totals::of(&plan).button("web-1"), "Upload 1, delete 1 on web-1 and delete 1 on this computer");
        plan.items.iter_mut().for_each(|i| i.enabled = false);
        assert!(!Totals::of(&plan).any());
    }

    #[test]
    fn a_plan_is_stale_once_the_fields_change() {
        let mut w = SyncWindow { local: "/a".into(), remote: "/b".into(), ..Default::default() };
        w.planned_for = Some(w.asked());
        assert!(w.planned_for.as_ref() == Some(&w.asked()));
        w.opts.delete_extra = !w.opts.delete_extra;
        assert!(w.planned_for.as_ref() != Some(&w.asked()));
    }

    #[test]
    fn opens_for_the_folders_shown() {
        let mut w = SyncWindow::default();
        w.show_for("/srv/www", None);
        assert_eq!((w.local.as_str(), w.remote.as_str()), ("", "/srv/www"));
        w.show_for("/srv/app", Some("/home/me/app"));
        assert_eq!((w.local.as_str(), w.remote.as_str()), ("/home/me/app", "/srv/app"));
        // One picked by hand stays when this computer's files are not shown.
        w.show_for("/srv/app", None);
        assert_eq!(w.local, "/home/me/app");
    }
}
