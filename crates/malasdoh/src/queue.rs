//! A connection's transfer queue: each upload or download you start is one
//! row, with its files copied several at a time. Rows can be paused,
//! resumed, cancelled and retried; one that a lost connection interrupted
//! continues by itself after reconnecting.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use egui::RichText;

use crate::dlg::count;
use crate::listsel::KeyAction;
use malasdoh_core::sftp::{Progress, human_size};
use malasdoh_core::transfer::{Ended, Job, Way};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Working out what to copy.
    Planning,
    /// Waiting for the user to choose which files it replaces.
    Reviewing,
    Running,
    /// Stopping after a pause or cancel was asked for.
    Stopping,
    Paused,
    /// Waiting for the connection to come back.
    Interrupted,
    Finished,
    Cancelled,
}

pub struct Transfer {
    pub id: u64,
    pub label: String,
    pub progress: Arc<Progress>,
    pub state: State,
    /// The files, between runs (a run takes it and gives it back).
    pub job: Option<Job>,
    /// The final summary, or why the whole transfer failed.
    pub result: Option<Result<String, String>>,
    /// Run elsewhere (a copy between servers): no pause or retry.
    external: bool,
    show_details: bool,
    speed: Speed,
    /// Where its row was last frame, so a click on it selects it.
    rect: egui::Rect,
}

impl Transfer {
    pub fn is_active(&self) -> bool {
        matches!(self.state, State::Planning | State::Running | State::Stopping)
    }

    /// Still has work to do (running, paused or waiting to reconnect).
    pub fn is_unfinished(&self) -> bool {
        !matches!(self.state, State::Finished | State::Cancelled)
    }

    /// Ended, and nothing about it needs attention.
    fn went_well(&self) -> bool {
        let left = |j: &Job| !j.unreadable.is_empty() || !j.incomplete_on_server().is_empty();
        !self.is_unfinished() && !self.has_failed() && !self.job.as_ref().is_some_and(left)
    }

    /// Ended with something not copied.
    fn has_failed(&self) -> bool {
        self.state == State::Finished && (matches!(self.result, Some(Err(_))) || self.failures() > 0)
    }

    fn failures(&self) -> usize {
        self.job.as_ref().map(|j| j.failures().len()).unwrap_or(0)
    }
}

/// Bytes per second, smoothed.
#[derive(Default)]
struct Speed {
    last: Option<(Instant, u64)>,
    rate: f64,
}

impl Speed {
    fn sample(&mut self, done: u64) -> f64 {
        let now = Instant::now();
        match self.last {
            Some((t, d)) if now.duration_since(t).as_secs_f64() >= 0.5 => {
                let dt = now.duration_since(t).as_secs_f64();
                let r = done.saturating_sub(d) as f64 / dt;
                self.rate = if self.rate == 0.0 { r } else { self.rate * 0.6 + r * 0.4 };
                self.last = Some((now, done));
            }
            Some(_) => {}
            None => self.last = Some((now, done)),
        }
        self.rate
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

fn duration(secs: f64) -> String {
    let s = secs.round() as u64;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

/// What the user asked for on a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Pause(u64),
    /// Resume a paused row, or retry the files that failed.
    Resume(u64),
    Cancel(u64),
    /// Forget what has ended, and what it left to be continued.
    Clear,
    /// Forget one that ended.
    Dismiss(u64),
}

#[derive(Default)]
pub struct Queue {
    pub items: Vec<Transfer>,
    next_id: u64,
    /// Rows picked for the keyboard: Delete cancels, Space pauses or continues.
    sel: crate::listsel::Selection<u64>,
}

impl Queue {
    pub fn add(&mut self, label: String, job: Option<Job>) -> u64 {
        self.next_id += 1;
        let state = if job.is_some() { State::Running } else { State::Planning };
        self.items.push(Transfer {
            id: self.next_id,
            label,
            progress: Arc::new(Progress::default()),
            state,
            job,
            result: None,
            external: false,
            show_details: false,
            speed: Speed::default(),
            rect: egui::Rect::NOTHING,
        });
        self.next_id
    }

    /// A transfer run by someone else; finish it with [`Queue::finish_external`].
    pub fn add_external(&mut self, label: String) -> (u64, Arc<Progress>) {
        let id = self.add(label, None);
        let t = self.get_mut(id).unwrap();
        t.external = true;
        t.state = State::Running;
        (id, t.progress.clone())
    }

    pub fn finish_external(&mut self, id: u64, result: Result<String, String>) {
        if let Some(t) = self.get_mut(id) {
            // Failing is not being cancelled, and must not look like it.
            let cancelled = result.is_err() && t.progress.cancel.load(Ordering::Relaxed);
            // One that left something half written needs attention, cancelled
            // or not.
            let fine = cancelled && !result.as_ref().is_err_and(|e| e.contains(crate::relay::INCOMPLETE));
            t.state = if fine { State::Cancelled } else { State::Finished };
            t.result = Some(if fine { Ok("Cancelled: not copied in full".into()) } else { result });
        }
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Transfer> {
        self.items.iter_mut().find(|t| t.id == id)
    }

    /// A run is starting: a fresh progress and speed.
    pub fn started(&mut self, id: u64) -> Option<(Arc<Progress>, Job)> {
        let t = self.get_mut(id)?;
        let job = t.job.take()?;
        t.progress = Arc::new(Progress::default());
        t.speed.reset();
        t.state = State::Running;
        t.result = None;
        Some((t.progress.clone(), job))
    }

    /// A run ended. `lost` says the connection went away meanwhile.
    pub fn ran(&mut self, id: u64, job: Job, ended: Result<Ended, String>, lost: bool) {
        let Some(t) = self.get_mut(id) else { return };
        t.state = match &ended {
            Ok(Ended::Paused) => State::Paused,
            Ok(Ended::Cancelled) => State::Cancelled,
            _ if lost => State::Interrupted,
            Ok(Ended::Finished) => State::Finished,
            Err(_) => State::Finished,
        };
        t.result = Some(match ended {
            Err(e) => Err(e),
            Ok(Ended::Cancelled) => {
                let after = format!("Cancelled after {} of {}", job.done(), count(job.files.len(), "file"));
                Ok(match (job.incomplete_on_server().len(), lost && job.way == Way::Up) {
                    (0, false) => format!("{after}; unfinished copies were removed, and nothing else was replaced"),
                    (0, true) => format!(
                        "{after}. An unfinished copy may be left on the server, named .…{}",
                        malasdoh_core::transfer::PART
                    ),
                    (n, _) => format!("{after}, with {} on the server left INCOMPLETE", count(n, "file")),
                })
            }
            Ok(_) => Ok(summary(&job)),
        });
        t.job = Some(job);
    }

    /// Waiting in "Replace files?".
    pub fn reviewing(&mut self, id: u64) {
        if let Some(t) = self.get_mut(id) {
            t.state = State::Reviewing;
        }
    }

    /// Cancelled before anything was copied.
    pub fn dropped(&mut self, id: u64) {
        if let Some(t) = self.get_mut(id) {
            t.state = State::Cancelled;
            t.result = Some(Ok("Cancelled: nothing was copied".into()));
        }
    }

    pub fn planned(&mut self, id: u64, job: Result<Job, String>) {
        let Some(t) = self.get_mut(id) else { return };
        match job {
            Ok(j) => {
                t.job = Some(j);
                t.state = State::Paused; // the session starts it right away
            }
            Err(e) => {
                t.state = State::Finished;
                t.result = Some(Err(e));
            }
        }
    }

    /// The connection goes to another server now: what was left to copy is
    /// not for that one.
    pub fn abandon(&mut self) {
        for t in &mut self.items {
            if matches!(t.state, State::Paused | State::Interrupted | State::Reviewing) {
                t.state = State::Finished;
                t.job = None;
                t.result = Some(Err(
                    "Not finished: the connection goes to another server now. Start it again if it is for that one."
                        .into(),
                ));
            }
        }
    }

    /// Rows a reconnect should continue.
    pub fn interrupted(&self) -> Vec<u64> {
        self.items.iter().filter(|t| t.state == State::Interrupted).map(|t| t.id).collect()
    }

    /// "Transfers: 2 running, 1 failed".
    fn title(&self) -> String {
        let n = |f: &dyn Fn(&Transfer) -> bool| self.items.iter().filter(|t| f(t)).count();
        let parts: Vec<String> = [
            (n(&|t| t.is_active()), "running"),
            (n(&|t| t.state == State::Reviewing), "waiting for your answer"),
            (n(&|t| matches!(t.state, State::Paused | State::Interrupted)), "paused"),
            (n(&|t| t.has_failed()), "failed"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
        if parts.is_empty() { "Transfers".into() } else { format!("Transfers: {}", parts.join(", ")) }
    }

    /// Remove the rows that ended, and return their files; not those that
    /// left something incomplete on the server.
    pub fn clear_finished(&mut self) -> Vec<Job> {
        let half = |t: &Transfer| t.job.as_ref().is_some_and(|j| !j.incomplete_on_server().is_empty());
        let (keep, gone): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.items).into_iter().partition(|t| t.is_unfinished() || half(t));
        self.items = keep;
        gone.into_iter().filter_map(|t| t.job).collect()
    }

    /// How many ended with something not copied.
    pub fn failed(&self) -> usize {
        self.items.iter().filter(|t| t.has_failed()).count()
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, session: crate::bridge::SessionId) -> Vec<Control> {
        let mut out = Vec::new();
        if self.items.is_empty() {
            return out;
        }
        let running = self.items.iter().filter(|t| t.is_active()).count();
        let title = self.title();
        let order: Vec<u64> = self.items.iter().rev().map(|t| t.id).collect();
        let items = &self.items;
        let (key, _) = self.sel.keys(ui.ctx(), &order, |id| {
            items.iter().find(|t| t.id == *id).map(|t| t.label.clone()).unwrap_or_default()
        });
        for t in self.items.iter().filter(|t| self.sel.contains(&t.id)) {
            match key {
                Some(KeyAction::Delete) if t.is_unfinished() && !t.external => out.push(Control::Cancel(t.id)),
                Some(KeyAction::Delete) if t.is_unfinished() => t.progress.cancel.store(true, Ordering::Relaxed),
                Some(KeyAction::Toggle) if t.external => {}
                Some(KeyAction::Toggle) if t.state == State::Running => out.push(Control::Pause(t.id)),
                Some(KeyAction::Toggle) if matches!(t.state, State::Paused | State::Interrupted) => {
                    out.push(Control::Resume(t.id))
                }
                _ => {}
            }
        }
        // Below the list, and never more than a part of it: so nothing moves
        // under the pointer while files come and go here.
        let most = (ui.available_height() * 0.4).clamp(60.0, 320.0);
        let ended = self.items.iter().filter(|t| !t.is_unfinished()).count();
        let well = self.items.iter().filter(|t| t.went_well()).count();
        let id = egui::Id::new(("queue", session));
        let frame = egui::Frame::NONE.inner_margin(egui::Margin { top: 4, ..Default::default() });
        egui::Panel::bottom(id).resizable(false).frame(frame).show(ui, |ui| {
            let head = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true);
            let (_, header, body) = head
                .show_header(ui, |ui| {
                    // The button first, so the title takes what is left.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let tip = "Remove finished and cancelled rows";
                        if ended > 0 && ui.small_button("Clear finished").on_hover_text(tip).clicked() {
                            out.push(Control::Clear);
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(title).truncate());
                        });
                    });
                })
                .body_unindented(|ui| {
                    // As tall as the rows, though the panel was lower so far.
                    let rows = egui::ScrollArea::vertical().id_salt(id.with("rows"));
                    rows.max_height(most).min_scrolled_height(most).show(ui, |ui| {
                        // What went well folds away once there is more of it.
                        let fold = well > 2;
                        for t in self.items.iter_mut().rev().filter(|t| !fold || !t.went_well()) {
                            selectable_row(ui, session, t, &order, &mut self.sel, &mut out);
                        }
                        if fold {
                            let text = format!("✔ {well} more ended without a problem");
                            egui::CollapsingHeader::new(RichText::new(text).weak()).id_salt(id.with("well")).show(
                                ui,
                                |ui| {
                                    for t in self.items.iter_mut().rev().filter(|t| t.went_well()) {
                                        selectable_row(ui, session, t, &order, &mut self.sel, &mut out);
                                    }
                                },
                            );
                        }
                    });
                });
            self.sel.track_focus(ui, body.map_or(header.response.rect, |b| b.response.rect));
        });
        let items = &self.items;
        self.sel.retain(|id| items.iter().any(|t| t.id == *id));
        if running > 0 {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
        out
    }
}

/// How "Replace files?" notes a file left out for being identical.
pub const SAME: &str = "(same content, not copied again)";

fn summary(job: &Job) -> String {
    let done = job.done();
    let total = job.files.len();
    let verb = match job.way {
        Way::Up => "Uploaded",
        Way::Down => "Downloaded",
    };
    let bytes: u64 =
        job.files.iter().filter(|f| f.status == malasdoh_core::transfer::Status::Done).map(|f| f.size).sum();
    let same = job.skipped.iter().filter(|s| s.ends_with(SAME)).count();
    if total == 0 && same > 0 && job.unreadable.is_empty() && same == job.skipped.len() {
        return format!("Nothing to copy: {} already the same", count(same, "file"));
    }
    let mut s = if done == total {
        format!("{verb} {}, {}", count(total, "file"), human_size(bytes))
    } else {
        format!("{verb} {done} of {}; {} failed", count(total, "file"), total - done)
    };
    let verified = job.verified();
    if verified > 0 && verified == done {
        s.push_str(" · checksums match");
    } else if verified > 0 {
        s.push_str(&format!(" · {verified} checked by checksum"));
    }
    if same > 0 {
        s.push_str(&format!(" · {same} already the same"));
    }
    if !job.unreadable.is_empty() {
        s.push_str(&format!(" · {} could not be read", count(job.unreadable.len(), "folder")));
    }
    if job.skipped.len() > same {
        s.push_str(&format!(" · {} left out", job.skipped.len() - same));
    }
    s
}

fn selectable_row(
    ui: &mut egui::Ui,
    session: crate::bridge::SessionId,
    t: &mut Transfer,
    order: &[u64],
    sel: &mut crate::listsel::Selection<u64>,
    out: &mut Vec<Control>,
) {
    // Behind the row's buttons: a click elsewhere on it selects it.
    let bg = ui.interact(t.rect, egui::Id::new(("queue-row", session, t.id)), egui::Sense::click());
    if bg.clicked() {
        let (ctrl, shift) = ui.input(|i| (i.modifiers.command || i.modifiers.ctrl, i.modifiers.shift));
        sel.click(order, &t.id, ctrl, shift);
    }
    let fill = match sel.contains(&t.id) {
        true => ui.visuals().selection.bg_fill.gamma_multiply(0.4),
        false => egui::Color32::TRANSPARENT,
    };
    t.rect = egui::Frame::new().fill(fill).show(ui, |ui| row(ui, t, out)).response.rect;
}

/// What it is about, and its buttons at the right.
fn head(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>, hint: &str, buttons: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            buttons(ui);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(text).truncate()).on_hover_text(hint);
            });
        });
    });
}

fn row(ui: &mut egui::Ui, t: &mut Transfer, out: &mut Vec<Control>) {
    let p = t.progress.clone();
    let (done, total) = (p.done_bytes.load(Ordering::Relaxed), p.total_bytes.load(Ordering::Relaxed));
    let (files_done, files) = (p.done_files.load(Ordering::Relaxed), p.total_files.load(Ordering::Relaxed));
    let err = ui.visuals().error_fg_color;
    let warn = ui.visuals().warn_fg_color;
    let id = t.id;
    let small = |s: &str| RichText::new(s).small().weak();
    match t.state {
        State::Planning => {
            head(ui, &t.label, &t.label, |ui| {
                ui.spinner();
            });
            ui.label(small("listing files…"));
        }
        State::Reviewing => {
            head(ui, &t.label, &t.label, |_| {});
            ui.label(RichText::new("waiting: choose what it replaces").small().color(warn));
        }
        State::Running | State::Stopping => {
            head(ui, &t.label, &t.label, |ui| {
                if t.external {
                    if ui.small_button("✖").on_hover_text("Cancel").clicked() {
                        p.cancel.store(true, Ordering::Relaxed);
                    }
                    return;
                }
                if ui.small_button("✖").on_hover_text("Cancel (removes unfinished copies)").clicked() {
                    out.push(Control::Cancel(id));
                }
                if ui.small_button("⏸").on_hover_text("Pause (keeps what is copied so far)").clicked() {
                    out.push(Control::Pause(id));
                }
            });
            // Bytes already there when a partial file was continued are not speed.
            let rate = t.speed.sample(done.saturating_sub(p.resumed_bytes.load(Ordering::Relaxed)));
            let mut line = format!("{}%", (p.fraction() * 100.0).round());
            if files > 1 {
                line.push_str(&format!(" · {files_done} of {files} files"));
            }
            line.push_str(&format!(" · {} of {}", human_size(done), human_size(total)));
            if rate > 1.0 {
                line.push_str(&format!(" · {}/s", human_size(rate as u64)));
                if total > done {
                    line.push_str(&format!(" · {} left", duration((total - done) as f64 / rate)));
                }
            }
            ui.add(egui::ProgressBar::new(p.fraction()).desired_height(6.0));
            if t.state == State::Stopping {
                line = format!("stopping… · {line}");
            }
            ui.add(egui::Label::new(small(&line)).truncate());
            // Always there while it runs, so the rows below stay put.
            let current = p.current.lock().unwrap().clone();
            ui.add(egui::Label::new(small(if current.is_empty() { " " } else { &current })).truncate());
        }
        State::Paused | State::Interrupted => {
            head(ui, &t.label, &t.label, |ui| {
                if ui.small_button("✖").on_hover_text("Cancel (removes unfinished copies)").clicked() {
                    out.push(Control::Cancel(id));
                }
                if ui.small_button("▶").on_hover_text("Continue").clicked() {
                    out.push(Control::Resume(id));
                }
            });
            ui.add(egui::ProgressBar::new(p.fraction()).desired_height(6.0));
            let word = if t.state == State::Paused { "paused" } else { "waiting" };
            ui.label(small(&format!("{word} at {}%", (p.fraction() * 100.0).round())));
        }
        State::Finished | State::Cancelled => {
            let failed = t.has_failed();
            let left = t.job.as_ref().is_some_and(|j| !j.unreadable.is_empty());
            let (mark, color) = match &t.result {
                Some(Err(_)) => ("✖", err),
                _ if failed || left => ("⚠", warn),
                _ if t.state == State::Cancelled => ("–", ui.visuals().text_color()),
                _ => ("✔", ui.visuals().text_color()),
            };
            let retry = failed && t.job.is_some() && !t.external;
            head(ui, RichText::new(format!("{mark} {}", t.label)).color(color), &t.label, |ui| {
                if retry && ui.small_button("Retry").on_hover_text("Copy what failed again").clicked() {
                    out.push(Control::Resume(id));
                }
            });
            match &t.result {
                Some(Err(e)) => {
                    ui.add(egui::Label::new(RichText::new(e).small().color(err)).wrap());
                }
                Some(Ok(msg)) => {
                    ui.add(egui::Label::new(small(msg)).wrap());
                }
                None => {}
            }
        }
    }
    if t.state == State::Interrupted {
        ui.label(RichText::new("The connection was lost; this continues after reconnecting.").small().color(warn));
    }
    let Some(job) = &t.job else { return };
    let incomplete = job.incomplete_on_server();
    if !incomplete.is_empty() && !t.is_active() {
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                warn,
                format!(
                    "⚠ {} part old, part new on the server until this finishes. Its old version is in Backups… if it \
                     was backed up.",
                    crate::identity::several(&incomplete.iter().map(String::as_str).collect::<Vec<_>>(), 3)
                ),
            )
            .on_hover_text(incomplete.join("\n"));
            if t.state == State::Cancelled && ui.button("Finish the upload").clicked() {
                out.push(Control::Resume(t.id));
            }
            let tip = "The files on the server stay as they are";
            if !t.is_unfinished() && ui.button("Dismiss").on_hover_text(tip).clicked() {
                out.push(Control::Dismiss(t.id));
            }
        });
    }
    let failures = job.failures();
    let has_details = !failures.is_empty()
        || !job.unreadable.is_empty()
        || !job.skipped.is_empty()
        || (job.unverified.is_some() && !t.is_active());
    if !has_details || t.is_active() {
        return;
    }
    let label = if t.show_details { "Hide details" } else { "Details" };
    if ui.small_button(label).clicked() {
        t.show_details = !t.show_details;
    }
    if !t.show_details {
        return;
    }
    egui::ScrollArea::vertical().id_salt(("queue-details", t.id)).max_height(160.0).min_scrolled_height(160.0).show(
        ui,
        |ui| {
            for (path, e) in &failures {
                ui.add(egui::Label::new(RichText::new(format!("✖ {path}: {e}")).small().color(err)).wrap());
            }
            for f in &job.unreadable {
                let text = format!("⚠ {f}: nothing in it was copied");
                ui.add(egui::Label::new(RichText::new(text).small().color(warn)).wrap());
            }
            if let Some(why) = &job.unverified {
                ui.label(RichText::new(format!("Not compared by checksum: {why}.")).small().weak());
            }
            for s in &job.skipped {
                ui.label(RichText::new(format!("left out: {s}")).small().weak());
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_could_not_be_read_is_not_all_well() {
        let mut q = Queue::default();
        let id = q.add("Upload x".into(), Some(Job::default()));
        let job = Job { unreadable: vec!["/x/private: permission denied".into()], ..Default::default() };
        q.ran(id, job, Ok(Ended::Finished), false);
        assert!(!q.items[0].went_well());
        assert!(matches!(&q.items[0].result, Some(Ok(m)) if m.contains("1 folder could not be read")));
        assert_eq!(q.clear_finished().len(), 1);
        assert!(q.items.is_empty());
    }

    #[test]
    fn a_transfer_is_not_continued_on_another_server() {
        let mut q = Queue::default();
        let (a, _) = q.add_external("Upload a".into());
        q.get_mut(a).unwrap().state = State::Interrupted;
        assert_eq!(q.interrupted(), [a]);
        q.abandon();
        assert!(q.interrupted().is_empty() && q.started(a).is_none());
        assert_eq!(q.failed(), 1);
    }

    #[test]
    fn a_failed_copy_is_not_called_cancelled() {
        let mut q = Queue::default();
        let (a, _) = q.add_external("Copy a".into());
        let (b, stop) = q.add_external("Copy b".into());
        q.finish_external(a, Err("disk full".into()));
        stop.cancel.store(true, Ordering::Relaxed);
        q.finish_external(b, Err("cancelled".into()));
        assert_eq!(q.items[0].state, State::Finished);
        assert_eq!(q.items[1].state, State::Cancelled);
        assert_eq!((q.failed(), q.title()), (1, "Transfers: 1 failed".to_string()));
    }
}
