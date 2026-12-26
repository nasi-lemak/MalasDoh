//! Run one command on many servers and compare the results side by side.

use crate::dlg::FitScreen as _;
use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use egui::RichText;

use crate::listsel::{KeyAction, Selection};
use malasdoh_core::profile::{Profile, ProfileId, ProfileStore};
use malasdoh_core::ssh::{self, ConnectContext, ExecOutput, shell_quote};

use crate::bridge::{EventKind, MULTI_RUN, UiPrompter};
use crate::dlg::count;
use crate::identity::{self, Who};
use crate::session::Shared;
use crate::snippets::{self, SnippetStore};

pub enum MultiMsg {
    Started { run: u64, index: usize },
    Finished { run: u64, index: usize, result: Result<ExecOutput, String>, elapsed: Duration },
}

enum HostState {
    Waiting,
    Running(Instant),
    Done(ExecOutput, Duration),
    Failed(String, Duration),
    Skipped,
}

struct HostRun {
    /// Two connections may have the same name.
    id: ProfileId,
    who: Who,
    state: HostState,
}

pub struct MultiRun {
    pub open: bool,
    pub command: String,
    selected: BTreeSet<ProfileId>,
    parallel: usize,
    timeout_secs: u64,
    as_root: bool,
    runs: Vec<HostRun>,
    run_id: u64,
    stop: Arc<AtomicBool>,
    pub questions: VecDeque<crate::bridge::Asked>,
    only_problems: bool,
    filter: String,
    /// What the results below are of: retrying repeats this, whatever has
    /// been typed since.
    ran: (String, bool),
    /// Asking before a run on production servers: all of the picked ones, or
    /// those of the results that failed.
    confirm: Option<Option<Vec<usize>>>,
}

impl Default for MultiRun {
    fn default() -> Self {
        Self {
            open: false,
            command: String::new(),
            selected: BTreeSet::new(),
            parallel: 8,
            timeout_secs: 120,
            as_root: false,
            runs: Vec::new(),
            run_id: 0,
            stop: Arc::new(AtomicBool::new(false)),
            questions: VecDeque::new(),
            only_problems: false,
            filter: String::new(),
            ran: Default::default(),
            confirm: None,
        }
    }
}

impl MultiRun {
    pub fn running(&self) -> bool {
        self.runs.iter().any(|r| matches!(r.state, HostState::Waiting | HostState::Running(_)))
    }

    pub fn handle(&mut self, msg: MultiMsg) {
        match msg {
            MultiMsg::Started { run, index } if run == self.run_id => {
                if let Some(r) = self.runs.get_mut(index) {
                    r.state = HostState::Running(Instant::now());
                }
            }
            MultiMsg::Finished { run, index, result, elapsed } if run == self.run_id => {
                if let Some(r) = self.runs.get_mut(index) {
                    r.state = match result {
                        Ok(out) => HostState::Done(out, elapsed),
                        Err(e) if e == "skipped" => HostState::Skipped,
                        Err(e) => HostState::Failed(e, elapsed),
                    };
                }
            }
            _ => {}
        }
    }

    /// Run on the ticked servers, or again on `only` (rows of the results).
    fn start(&mut self, profiles: &ProfileStore, shared: &Shared, only: Option<Vec<usize>>) {
        let indices: Vec<usize> = match only {
            // The other results stay.
            Some(list) => list,
            None => {
                self.ran = (self.command.clone(), self.as_root);
                let mut picked: Vec<&Profile> = self.selected.iter().filter_map(|id| profiles.get(*id)).collect();
                picked.sort_by_cached_key(|p| malasdoh_core::names::name_key(&p.display_name()));
                self.runs =
                    picked.iter().map(|p| HostRun { id: p.id, who: Who::of(p), state: HostState::Waiting }).collect();
                (0..self.runs.len()).collect()
            }
        };
        self.run_id += 1;
        self.stop = Arc::new(AtomicBool::new(false));
        let (command, as_root) = self.ran.clone();
        let command = if as_root { format!("sudo -n -- sh -c {}", shell_quote(&command)) } else { command };
        let (run, sem) = (self.run_id, Arc::new(tokio::sync::Semaphore::new(self.parallel.max(1))));
        let timeout = Duration::from_secs(self.timeout_secs.max(1));
        for index in indices {
            let Some(r) = self.runs.get_mut(index) else { continue };
            let chain = match profiles.chain(r.id) {
                Ok(c) => c,
                // Said, not left out: a server missing here looks like success.
                Err(e) => {
                    r.state = HostState::Failed(format!("Not run: {e:#}"), Duration::ZERO);
                    continue;
                }
            };
            r.state = HostState::Waiting;
            let (shared2, sem, stop, command) = (shared.clone(), sem.clone(), self.stop.clone(), command.clone());
            shared.rt.spawn(async move {
                let ev = shared2.events.clone();
                let _permit = sem.acquire().await;
                let send = |msg| ev.send(MULTI_RUN, EventKind::Multi(msg));
                if stop.load(Ordering::Relaxed) {
                    send(MultiMsg::Finished { run, index, result: Err("skipped".into()), elapsed: Duration::ZERO });
                    return;
                }
                send(MultiMsg::Started { run, index });
                let t0 = Instant::now();
                let prompter = Arc::new(UiPrompter::new(ev.clone(), MULTI_RUN));
                let mut ctx = ConnectContext::new(shared2.known_hosts.clone(), shared2.secrets.clone(), prompter);
                ctx.wireguard = shared2.wireguard.clone();
                ctx.stored_keys = shared2.stored_keys.clone();
                // Connecting may wait for an answer from the user: only the
                // command itself is timed.
                let result = match ssh::connect(chain, &ctx).await {
                    Err(e) => Err(format!("Not run, could not connect: {e:#}")),
                    Ok(conn) => {
                        let r = tokio::time::timeout(timeout, conn.exec(&command, None)).await;
                        conn.disconnect().await;
                        match r {
                            Ok(r) => r.map_err(|e| format!("{e:#}")),
                            Err(_) => Err(format!(
                                "No answer after {} s. The command may have run, or still be running there.",
                                timeout.as_secs()
                            )),
                        }
                    }
                };
                send(MultiMsg::Finished { run, index, result, elapsed: t0.elapsed() });
            });
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context, profiles: &ProfileStore, snippets: &SnippetStore, shared: &Shared) {
        if !self.open {
            return;
        }
        let mut open = true;
        let mut start = false;
        let mut retry = None;
        let shown = egui::Window::new("Run a command on many servers")
            .open(&mut open)
            .default_width(900.0)
            .default_height(600.0)
            .fit_to_screen(ctx)
            .show(ctx, |ui| {
                let busy = self.running();
                egui::Panel::left("multi-hosts").resizable(true).default_size(240.0).show(ui, |ui| {
                    host_picker(ui, profiles, &mut self.selected, &mut self.filter);
                });
                // Clear of the line beside the list.
                let left = egui::Margin { left: 8, ..Default::default() };
                egui::Frame::new().inner_margin(left).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Command").strong());
                        ui.menu_button("From snippet…", |ui| {
                            if let Some((sn, _)) = snippets::menu(ui, snippets, false) {
                                self.command = sn.command;
                            }
                        });
                    });
                    let r = ui.add(
                        egui::TextEdit::multiline(&mut self.command)
                            .font(egui::TextStyle::Monospace)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .hint_text("uptime && df -h /"),
                    );
                    crate::dlg::first_field(ui, &r);
                    let missing = snippets::placeholders(&self.command);
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.as_root, "As root (sudo -n)").on_hover_text(
                            "Needs passwordless sudo; servers that need a password fail instead of asking each time",
                        );
                        ui.label("Parallel");
                        ui.add(egui::DragValue::new(&mut self.parallel).range(1..=64));
                        ui.label("Timeout (s)");
                        ui.add(egui::DragValue::new(&mut self.timeout_secs).range(5..=3600));
                    });
                    if !missing.is_empty() {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!("Replace the placeholders first: {}", missing.join(", ")),
                        );
                    }
                    let picked: Vec<Who> =
                        self.selected.iter().filter_map(|id| profiles.get(*id)).map(Who::of).collect();
                    targets_line(ui, &picked);
                    ui.horizontal(|ui| {
                        let can = !busy && !picked.is_empty() && !self.command.trim().is_empty() && missing.is_empty();
                        let label = format!("Run on {}", count(picked.len(), "server"));
                        if ui.add_enabled(can, crate::look::primary(ui, label)).clicked() {
                            // Asked only where a slip costs most.
                            if picked.iter().any(Who::is_production) {
                                self.confirm = Some(None);
                            } else {
                                start = true;
                            }
                        }
                        if busy
                            && ui
                                .button("Stop after these")
                                .on_hover_text("Servers not started yet are left out. Commands already running finish.")
                                .clicked()
                        {
                            self.stop.store(true, Ordering::Relaxed);
                        }
                        let failed: Vec<usize> = self
                            .runs
                            .iter()
                            .enumerate()
                            .filter(|(_, r)| {
                                matches!(r.state, HostState::Failed(..))
                                    || matches!(&r.state, HostState::Done(o, _) if !o.success())
                            })
                            .map(|(i, _)| i)
                            .collect();
                        if !busy
                            && !failed.is_empty()
                            && ui
                                .button(format!("Run again on the {} that failed", failed.len()))
                                .on_hover_text(format!("Repeats, on those only:\n{}", self.ran.0))
                                .clicked()
                        {
                            if failed.iter().any(|&i| self.runs[i].who.is_production()) {
                                self.confirm = Some(Some(failed));
                            } else {
                                retry = Some(failed);
                            }
                        }
                        ui.checkbox(&mut self.only_problems, "Only show problems");
                        if !self.runs.is_empty() && ui.button("Copy all output").clicked() {
                            ui.ctx().copy_text(self.report());
                        }
                    });
                    ui.separator();
                    self.results_ui(ui);
                    if busy {
                        ui.ctx().request_repaint_after(Duration::from_millis(250));
                    }
                });
            });
        if let Some(only) = self.confirm.clone() {
            if self.confirm_ui(ctx, profiles, only.as_deref()) {
                match only {
                    Some(list) => retry = Some(list),
                    None => start = true,
                }
            }
        } else if crate::dlg::closes(ctx, &shown) {
            open = false;
        }
        self.open = open;
        if start {
            self.start(profiles, shared, None);
        } else if let Some(list) = retry {
            self.start(profiles, shared, Some(list));
        }
    }

    /// True once the run is agreed to. `only`: again, on those results.
    fn confirm_ui(&mut self, ctx: &egui::Context, profiles: &ProfileStore, only: Option<&[usize]>) -> bool {
        let mut go = false;
        let (mut servers, command, as_root): (Vec<Who>, _, _) = match only {
            Some(list) => {
                let who = list.iter().filter_map(|&i| self.runs.get(i)).map(|r| r.who.clone());
                (who.collect(), self.ran.0.clone(), self.ran.1)
            }
            None => {
                let who = self.selected.iter().filter_map(|id| profiles.get(*id)).map(Who::of);
                (who.collect(), self.command.clone(), self.as_root)
            }
        };
        // Production first: they are why it asks.
        servers.sort_by_key(|w| (!w.is_production(), malasdoh_core::names::name_key(&w.name)));
        crate::dlg::modal(ctx, "multi-run-confirm".into(), |ui| {
            ui.set_max_width(crate::dlg::at_most(ui, 560.0));
            let production = servers.iter().filter(|w| w.is_production()).count();
            let all = count(servers.len(), "server");
            let run = if only.is_some() { "Run again" } else { "Run" };
            ui.heading(if production == servers.len() {
                format!("{run} on {}?", count(production, "production server"))
            } else {
                format!("{run} on {all}, {production} of them production?")
            });
            if only.is_some() {
                ui.label("It failed there, but part of it may have run. After a time-out it may still be running.");
            }
            let root = if as_root { "As root:" } else { "The command:" };
            ui.label(RichText::new(root).weak());
            egui::ScrollArea::vertical().id_salt("run-command").max_height(120.0).show(ui, |ui| {
                ui.label(RichText::new(command.trim()).monospace());
            });
            ui.separator();
            server_list(ui, &servers);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                // Not with Enter.
                if ui.add(crate::look::danger(ui, format!("{run} on {}", count(servers.len(), "server")))).clicked() {
                    self.confirm = None;
                    go = true;
                }
                if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                    self.confirm = None;
                }
            });
        });
        go
    }

    fn results_ui(&mut self, ui: &mut egui::Ui) {
        let ok = self.runs.iter().filter(|r| matches!(&r.state, HostState::Done(o, _) if o.success())).count();
        let bad = self
            .runs
            .iter()
            .filter(|r| {
                matches!(r.state, HostState::Failed(..)) || matches!(&r.state, HostState::Done(o, _) if !o.success())
            })
            .count();
        if !self.runs.is_empty() {
            let left_out = self.runs.iter().filter(|r| matches!(r.state, HostState::Skipped)).count();
            let mut text = format!("✔ {ok} succeeded · ✖ {bad} failed");
            let pending = self.runs.len() - ok - bad - left_out;
            for (n, what) in [(pending, "to go"), (left_out, "not run")] {
                if n > 0 {
                    text.push_str(&format!(" · {n} {what}"));
                }
            }
            ui.label(text);
            if self.ran.0 != self.command || self.ran.1 != self.as_root {
                let first = self.ran.0.lines().next().unwrap_or_default();
                let root = if self.ran.1 { " (as root)" } else { "" };
                ui.add(egui::Label::new(RichText::new(format!("Results of: {first}{root}")).weak()).truncate())
                    .on_hover_text(&self.ran.0);
            }
        }
        egui::ScrollArea::vertical().id_salt("multi-results").auto_shrink([false, false]).show(ui, |ui| {
            for r in &self.runs {
                let problem = matches!(r.state, HostState::Failed(..))
                    || matches!(&r.state, HostState::Done(o, _) if !o.success());
                if self.only_problems && !problem {
                    continue;
                }
                let (status, color) = match &r.state {
                    HostState::Waiting => ("waiting".to_string(), ui.visuals().weak_text_color()),
                    HostState::Running(t) => {
                        (format!("running {}s", t.elapsed().as_secs()), ui.visuals().warn_fg_color)
                    }
                    HostState::Done(o, d) if o.success() => {
                        (format!("✔ ok in {:.1}s", d.as_secs_f32()), crate::look::sem(ui.ctx()).good)
                    }
                    HostState::Done(o, d) => (
                        format!(
                            "✖ exit {} in {:.1}s",
                            o.status.map(|s| s.to_string()).unwrap_or("?".into()),
                            d.as_secs_f32()
                        ),
                        ui.visuals().error_fg_color,
                    ),
                    HostState::Failed(_, d) => {
                        (format!("✖ failed after {:.1}s", d.as_secs_f32()), ui.visuals().error_fg_color)
                    }
                    HostState::Skipped => ("not run".into(), ui.visuals().weak_text_color()),
                };
                let font = egui::TextStyle::Button.resolve(ui.style());
                let mut header = egui::text::LayoutJob::default();
                if let Some(e) = &r.who.env {
                    identity::append_short(ui, &mut header, e);
                }
                header.append(
                    &r.who.name,
                    0.0,
                    egui::TextFormat::simple(font.clone(), ui.visuals().strong_text_color()),
                );
                header.append(&status, 12.0, egui::TextFormat::simple(font, color));
                egui::CollapsingHeader::new(header).id_salt(("res", r.id, problem)).default_open(problem).show(
                    ui,
                    |ui| {
                        ui.label(RichText::new(&r.who.address).weak());
                        match &r.state {
                            HostState::Done(o, _) => {
                                let mut text = String::from_utf8_lossy(&o.stdout).into_owned();
                                if !o.stderr.is_empty() {
                                    text.push_str(&format!("\n[stderr]\n{}", String::from_utf8_lossy(&o.stderr)));
                                }
                                ui.add(egui::Label::new(RichText::new(text.trim_end()).monospace()).selectable(true));
                            }
                            HostState::Failed(e, _) => {
                                ui.colored_label(ui.visuals().error_fg_color, e);
                            }
                            _ => {}
                        }
                    },
                );
            }
        });
    }

    /// Plain-text report of every host's result.
    fn report(&self) -> String {
        let mut out = format!("$ {}\n\n", self.ran.0);
        for r in &self.runs {
            match &r.state {
                HostState::Done(o, _) => {
                    out.push_str(&format!(
                        "=== {} (exit {}) ===\n",
                        r.who.name,
                        o.status.map(|s| s.to_string()).unwrap_or("?".into())
                    ));
                    out.push_str(&String::from_utf8_lossy(&o.stdout));
                    if !o.stderr.is_empty() {
                        out.push_str(&format!("[stderr]\n{}", String::from_utf8_lossy(&o.stderr)));
                    }
                }
                HostState::Failed(e, _) => out.push_str(&format!("=== {} (failed) ===\n{e}\n", r.who.name)),
                _ => out.push_str(&format!("=== {} (not run) ===\n", r.who.name)),
            }
            out.push('\n');
        }
        out
    }

    /// Open with a command, and preselect servers if none are chosen yet.
    pub fn show_with(&mut self, command: String, preselect: Option<ProfileId>) {
        self.open = true;
        if !command.is_empty() {
            self.command = command;
        }
        if self.selected.is_empty()
            && let Some(id) = preselect
        {
            self.selected.insert(id);
        }
    }
}

fn tick(selected: &mut BTreeSet<ProfileId>, id: ProfileId, on: bool) {
    if on {
        selected.insert(id);
    } else {
        selected.remove(&id);
    }
}

/// Each server that a change to many reaches, for the question before it.
pub fn server_list(ui: &mut egui::Ui, servers: &[Who]) {
    egui::ScrollArea::vertical().id_salt("many-servers").max_height(200.0).show(ui, |ui| {
        for w in servers {
            ui.horizontal(|ui| {
                if let Some(e) = &w.env {
                    identity::small_badge(ui, e);
                }
                ui.label(&w.name);
                ui.label(RichText::new(&w.address).weak());
            });
        }
    });
}

/// "On web-1, web-2 and 3 more", with how many are production.
pub fn targets_line(ui: &mut egui::Ui, servers: &[Who]) {
    if servers.is_empty() {
        ui.label(RichText::new("Tick the servers on the left.").weak());
        return;
    }
    let mut sorted: Vec<&Who> = servers.iter().collect();
    sorted.sort_by_key(|w| (!w.is_production(), malasdoh_core::names::name_key(&w.name)));
    let names: Vec<&str> = sorted.iter().map(|w| w.name.as_str()).collect();
    ui.horizontal_wrapped(|ui| {
        ui.label("On");
        let production = sorted.iter().filter(|w| w.is_production()).count();
        if production > 0
            && let Some(e) = &sorted[0].env
        {
            identity::small_badge(ui, e);
            if production < names.len() {
                ui.label(format!("{production} of {}:", names.len()));
            }
        }
        ui.label(RichText::new(identity::several(&names, 4)).strong()).on_hover_text(names.join("\n"));
    });
}

/// Hosts by group with checkboxes (a group's box ticks all its members).
/// Once clicked, ↑/↓ (or a name's first letters) move, Space ticks and
/// Ctrl+A ticks every host shown (or unticks them, if all are ticked).
pub fn host_picker(
    ui: &mut egui::Ui,
    profiles: &ProfileStore,
    selected: &mut BTreeSet<ProfileId>,
    filter: &mut String,
) {
    // A connection deleted meanwhile is not a server to count.
    selected.retain(|id| profiles.get(*id).is_some());
    let shows = |p: &Profile, filter: &str| {
        let f = filter.trim().to_lowercase();
        f.is_empty() || p.display_name().to_lowercase().contains(&f) || p.group.to_lowercase().contains(&f)
    };
    ui.horizontal(|ui| {
        ui.label(RichText::new("Servers").strong());
        if !selected.is_empty() {
            let hidden = selected.iter().filter_map(|id| profiles.get(*id)).filter(|p| !shows(p, filter)).count();
            let text = format!("{} ticked", selected.len());
            // Ticked but filtered away: still a target.
            if hidden > 0 {
                ui.colored_label(ui.visuals().warn_fg_color, format!("{text}, {hidden} not shown"));
            } else {
                ui.label(RichText::new(text).weak());
            }
            if ui.small_button("Untick all").clicked() {
                selected.clear();
            }
        }
    });
    ui.add(egui::TextEdit::singleline(filter).hint_text("Filter").desired_width(f32::INFINITY));
    let groups: Vec<(String, Vec<&Profile>)> = profiles
        .groups()
        .into_iter()
        .map(|group| {
            let mut members: Vec<&Profile> = profiles
                .profiles
                .iter()
                .filter(|p| p.group.trim() == group && p.rdp.is_none())
                .filter(|p| shows(p, filter))
                .collect();
            // In the order of the connection list.
            members.sort_by_cached_key(|p| malasdoh_core::names::name_key(&p.display_name()));
            (group, members)
        })
        .filter(|(_, m)| !m.is_empty())
        .collect();
    let order: Vec<ProfileId> = groups.iter().flat_map(|(_, m)| m.iter().map(|p| p.id)).collect();
    // Where the keyboard is, kept in egui's memory for this list.
    let key = ui.id().with("host-picker-keys");
    let mut cursor: Selection<ProfileId> = ui.data_mut(|d| d.get_temp(key)).unwrap_or_default();
    if cursor.focused
        && !ui.ctx().memory(|m| m.focused().is_some())
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::A))
    {
        let all = order.iter().all(|id| selected.contains(id));
        for id in &order {
            tick(selected, *id, !all);
        }
    }
    let (act, scroll) =
        cursor.keys(ui.ctx(), &order, |id| profiles.get(*id).map(|p| p.display_name()).unwrap_or_default());
    if let Some(KeyAction::Toggle | KeyAction::Open(_)) = act
        && let Some(&id) = cursor.selected.first()
    {
        let on = !selected.contains(&id);
        tick(selected, id, on);
    }
    let scroll_to = scroll.and_then(|i| order.get(i).copied());
    let list = egui::ScrollArea::vertical().id_salt("multi-host-list").show(ui, |ui| {
        for (group, members) in groups {
            let all = members.iter().all(|p| selected.contains(&p.id));
            let mut all_now = all;
            let label = if group.is_empty() { "Ungrouped".to_string() } else { group.clone() };
            if ui.checkbox(&mut all_now, RichText::new(label).strong()).changed() {
                for p in &members {
                    tick(selected, p.id, all_now);
                }
            }
            ui.indent(("g", &group), |ui| {
                for p in members {
                    let mut on = selected.contains(&p.id);
                    let mut name = egui::text::LayoutJob::default();
                    if let Some(e) = p.environment().filter(|_| p.environment.is_some()) {
                        identity::append_short(ui, &mut name, &e);
                    }
                    let font = egui::TextStyle::Button.resolve(ui.style());
                    name.append(&p.display_name(), 0.0, egui::TextFormat::simple(font, ui.visuals().text_color()));
                    let r = ui.checkbox(&mut on, name).on_hover_text(p.destination());
                    if r.changed() {
                        tick(selected, p.id, on);
                    }
                    if r.clicked() {
                        cursor.only(&p.id);
                        cursor.focused = true;
                    }
                    if cursor.focused && cursor.contains(&p.id) {
                        ui.painter().rect_stroke(
                            r.rect.expand(1.0),
                            2.0,
                            ui.visuals().selection.stroke,
                            egui::StrokeKind::Outside,
                        );
                    }
                    if scroll_to == Some(p.id) {
                        r.scroll_to_me(None);
                    }
                }
            });
        }
    });
    cursor.track_focus(ui, list.inner_rect);
    ui.data_mut(|d| d.insert_temp(key, cursor));
}
