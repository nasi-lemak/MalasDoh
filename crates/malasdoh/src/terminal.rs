//! A terminal widget: the emulator's screen drawn with egui, plus keyboard
//! and mouse handling. It knows nothing about SSH; it produces bytes to send
//! and the size the remote PTY should be.

mod draw;
mod engine;
mod keys;
mod osc;

use alacritty_terminal::term::TermMode;
use egui::{Event, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, Vec2};

use self::draw::{Cells, Look};
use self::engine::{Engine, Pick, Spot};
use self::keys::{ctrl_byte, key_bytes};
use self::osc::{AnsiStrip, Osc7};
use crate::themes::{MouseButton, MouseKind, Theme, encode_mouse, url_at};

/// How the terminal behaves; from the settings, passed each frame.
pub struct TermOptions {
    pub theme: &'static Theme,
    pub copy_on_select: bool,
    /// Ask before pasting several lines into a shell, where each would run.
    pub confirm_paste: bool,
    /// Right click opens a menu, rather than copying or pasting at once.
    pub right_click_menu: bool,
    /// Ctrl+V pastes, rather than going to the program.
    pub ctrl_v_pastes: bool,
    /// Alt (Option on a Mac) makes the program's shortcuts, rather than the
    /// characters the keyboard has under it.
    pub alt_is_meta: bool,
    /// A touch screen: a swipe scrolls, a long press selects, and the
    /// on-screen keyboard is asked for while the terminal has focus.
    pub touch: bool,
    /// Typing on the on-screen keyboard: a row of the keys it lacks (Esc,
    /// Tab, Ctrl, arrows).
    pub on_screen_keys: bool,
    /// A phone's screen: the keys in one row that scrolls sideways, and Find
    /// and Log in the session's menu instead of a row of their own.
    pub compact: bool,
    /// Find and Log in a row of its own: with two terminals side by side,
    /// where the buttons by the tabs would not say which one they are for.
    pub tools: bool,
}

/// The terminal's inner margin, in points.
const PAD_X: f32 = 6.0;
const PAD_Y: f32 = 4.0;

/// Undoes what a program that never got to end has switched on: the other
/// screen, the mouse, bracketed paste, application keys, a hidden cursor,
/// colours, line drawing, a scroll region. (Undoing that last one moves the
/// cursor to the top, so it is put back.)
const SOFT_RESET: &[u8] = b"\x1b[?1049l\x1b[?1000;1002;1003;1004;1006;2004;1l\x1b>\x1b[?25h\x1b[?7h\x1b[4l\
      \x1b7\x1b[?6l\x1b[r\x1b8\x1b[0m\x1b(B\x0f";

/// What the widget wants the session to do after a frame.
#[derive(Default)]
pub struct TerminalOutput {
    pub send: Vec<u8>,
    pub resize: Option<(u16, u16)>,
    /// The user clicked "Log to file" (the session picks the path).
    pub start_log: bool,
    /// Enter, in a terminal whose shell or connection has ended: once more.
    pub again: bool,
}

/// Search through everything still kept.
#[derive(Default)]
struct Search {
    query: String,
    /// First and last cell of each.
    matches: Vec<(Spot, Spot)>,
    current: usize,
    searched: String,
    /// When it last looked: new output is searched too, now and then.
    looked: Option<std::time::Instant>,
    /// Put the keyboard in the box.
    focus: bool,
}

/// An on-screen Ctrl or Alt: for the next key, or until tapped again.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
enum Latch {
    #[default]
    Off,
    Once,
    Locked,
}

impl Latch {
    fn tap(&mut self) {
        *self = match self {
            Latch::Off => Latch::Once,
            Latch::Once => Latch::Locked,
            Latch::Locked => Latch::Off,
        };
    }

    fn used(&mut self) {
        if *self == Latch::Once {
            *self = Latch::Off;
        }
    }

    fn on(self) -> bool {
        self != Latch::Off
    }
}

/// Text waiting for "really paste?".
struct PendingPaste {
    text: String,
    /// It had control characters, which are left out.
    cleaned: bool,
}

pub struct Terminal {
    /// The terminal's own widget id: the same whatever is shown above it
    /// (the key row comes and goes with the on-screen keyboard), so it keeps
    /// the focus.
    widget_id: egui::Id,
    engine: Engine,
    font_size: f32,
    /// Wheel movement not yet turned into whole lines.
    scroll_accum: f32,
    pub exited: Option<String>,
    search: Option<Search>,
    log: Option<(std::path::PathBuf, std::io::BufWriter<std::fs::File>)>,
    /// Why logging stopped by itself.
    log_error: Option<String>,
    strip: AnsiStrip,
    osc7: Osc7,
    /// Text a program on the server put on the clipboard (OSC 52).
    copied: Option<String>,
    /// The shell's folder, as last reported with OSC 7.
    pub cwd: Option<String>,
    /// How many reports there have been; the first is where the shell started.
    pub cwd_reports: u64,
    theme: &'static Theme,
    pending_paste: Option<PendingPaste>,
    /// The button held down while the program receives the mouse.
    mouse_down: Option<(MouseButton, (u16, u16))>,
    /// Take the keyboard next frame (a new terminal, or one switched to).
    pub take_focus: bool,
    /// The on-screen Ctrl and Alt keys.
    ctrl: Latch,
    alt: Latch,
    /// The on-screen key held down, and when it types again.
    held: Option<(usize, std::time::Instant)>,
    /// What an input method is composing.
    composing: String,
    /// Had the keyboard last frame (on a phone, the rest makes room).
    pub had_focus: bool,
    /// Had the focus when the app went to the background (a phone): takes
    /// it back on return, where the keyboard Android brings back types.
    pub refocus: bool,
    /// Pinch (or Ctrl+scroll) zoom, on top of the font size in Settings.
    zoom: f32,
    /// Start logging, asked for from outside the terminal (the phone menu).
    log_requested: bool,
    /// Its shell has shown a prompt that takes pasted text as such.
    prompted: bool,
    /// It shows tmux (or screen), which keeps what scrolled off.
    pub lasting: bool,
    /// Where the pointer was last reported to be: (row, column).
    pointed: (u16, u16),
    /// On a touch screen, a long press started a selection: dragging now
    /// extends it instead of scrolling.
    touch_selecting: bool,
}

/// What is pasted, with line ends as `\n` and without control characters: one
/// could end the program's "this is pasted text" and have the rest typed.
fn clean_paste(text: &str) -> (String, bool) {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let clean: String = text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
    let cleaned = clean.len() != text.len();
    (clean, cleaned)
}

impl Terminal {
    pub fn new(font_size: f32) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            widget_id: egui::Id::new(("malasdoh-terminal", n)),
            engine: Engine::new(24, 80),
            font_size,
            scroll_accum: 0.0,
            exited: None,
            search: None,
            log: None,
            log_error: None,
            strip: AnsiStrip::default(),
            osc7: Osc7::default(),
            copied: None,
            cwd: None,
            cwd_reports: 0,
            theme: &crate::themes::THEMES[0],
            pending_paste: None,
            mouse_down: None,
            take_focus: false,
            ctrl: Latch::Off,
            alt: Latch::Off,
            held: None,
            composing: String::new(),
            had_focus: false,
            refocus: false,
            zoom: 1.0,
            log_requested: false,
            prompted: false,
            lasting: false,
            pointed: (0, 0),
            touch_selecting: false,
        }
    }

    /// Process output from the server. Returns bytes to send back: answers to
    /// questions about the cursor, the terminal and its colours.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        if let Some((path, w)) = &mut self.log {
            use std::io::Write;
            let text = self.strip.strip(bytes);
            if let Err(e) = w.write_all(&text).and_then(|_| w.flush()) {
                self.log_error = Some(format!("Logging stopped: {}: {e}", path.display()));
                self.log = None;
            }
        }
        let (dir, n) = self.osc7.scan(bytes);
        if let Some(dir) = dir {
            self.cwd = Some(dir);
            self.cwd_reports += n;
        }
        let th = self.theme;
        let fed = self.engine.feed(bytes, |i| {
            let [r, g, b, _] = draw::indexed(i, th).to_array();
            alacritty_terminal::vte::ansi::Rgb { r, g, b }
        });
        if fed.copied.is_some() {
            self.copied = fed.copied;
        }
        self.prompted |= self.engine.mode().contains(TermMode::BRACKETED_PASTE);
        fed.reply
    }

    /// A program runs in it, as far as can be told: one that fills the
    /// screen, or a shell that takes pasted text as such at its prompt (bash,
    /// zsh, fish) and does not now.
    pub fn running(&self) -> bool {
        let mode = self.engine.mode();
        self.exited.is_none()
            && (mode.contains(TermMode::ALT_SCREEN) || (self.prompted && !mode.contains(TermMode::BRACKETED_PASTE)))
    }

    /// The shell in here has ended, and another starts below what it left.
    pub fn go_on(&mut self, note: &str) {
        self.feed(SOFT_RESET);
        // The last line may hold half a command.
        self.feed(format!("\r\n\x1b[2m── {note} ──\x1b[0m\r\n").as_bytes());
        self.engine.go_to_bottom();
        self.exited = None;
        self.prompted = false;
        self.mouse_down = None;
        self.cwd = None;
        self.cwd_reports = 0;
    }

    pub fn start_log(&mut self, path: std::path::PathBuf) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            malasdoh_core::paths::create_private_dir(dir)?;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let f = opts.open(&path)?;
        self.log = Some((path, std::io::BufWriter::new(f)));
        self.log_error = None;
        Ok(())
    }

    pub fn log_path(&self) -> Option<&std::path::Path> {
        self.log.as_ref().map(|(p, _)| p.as_path())
    }

    /// Look for the query. The newest place is the current one, unless it is
    /// the same query again: then the one that was.
    fn run_search(&mut self) {
        let Some(s) = &mut self.search else { return };
        let again = s.query == s.searched;
        let was = s.matches.get(s.current).map(|m| m.0).filter(|_| again);
        s.matches = self.engine.find(&s.query);
        s.searched = s.query.clone();
        s.looked = Some(std::time::Instant::now());
        s.current = match was {
            Some(at) => s.matches.partition_point(|m| m.0 < at).min(s.matches.len().saturating_sub(1)),
            None => s.matches.len().saturating_sub(1),
        };
        if !again {
            self.reveal_current();
        }
    }

    /// Scroll so the current match is on screen.
    fn reveal_current(&mut self) {
        if let Some(m) = self.search.as_ref().and_then(|s| s.matches.get(s.current)) {
            self.engine.show(m.0);
        }
    }

    /// Open the search over the scrollback.
    pub fn open_search(&mut self) {
        self.search.get_or_insert_default().focus = true;
    }

    fn close_search(&mut self) {
        self.search = None;
        self.take_focus = true;
    }

    /// Start logging to a file (the session picks the file).
    pub fn request_log(&mut self) {
        self.log_requested = true;
    }

    pub fn stop_log(&mut self) {
        self.log = None;
    }

    pub fn set_font_size(&mut self, size: f32) {
        self.font_size = size;
    }

    /// Find and Log, by the tabs.
    pub fn tools_ui(&mut self, ui: &mut egui::Ui) {
        match self.log_path() {
            Some(p) => {
                let tip = format!("Logging to {}. Click to stop.", p.display());
                let text = egui::RichText::new("• logging").color(crate::look::sem(ui.ctx()).bad);
                if ui.button(text).on_hover_text(tip).clicked() {
                    self.log = None;
                }
            }
            None => {
                let tip = "Save this terminal's output (as plain text) from now on";
                if ui.button("Log").on_hover_text(tip).clicked() {
                    self.request_log();
                }
            }
        }
        if self.search.is_none() && ui.button("🔍").on_hover_text("Search the scrollback (Ctrl+Shift+F)").clicked() {
            self.open_search();
        }
    }

    /// `tools`: all of them, as nothing else has them (see [`Self::tools_ui`]).
    fn toolbar_ui(&mut self, ui: &mut egui::Ui, out: &mut TerminalOutput, tools: bool) {
        ui.horizontal(|ui| {
            if self.search.is_some() {
                self.search_ui(ui);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                match self.log_path() {
                    Some(p) if tools => {
                        let p = p.display().to_string();
                        if ui.small_button("Stop logging").on_hover_text(&p).clicked() {
                            self.log = None;
                        }
                        ui.label(egui::RichText::new("• logging").color(crate::look::sem(ui.ctx()).bad))
                            .on_hover_text(p);
                    }
                    None => {
                        if tools
                            && ui
                                .small_button("Log to file")
                                .on_hover_text("Save this terminal's output (as plain text) from now on")
                                .clicked()
                        {
                            out.start_log = true;
                        }
                        if let Some(e) = &self.log_error {
                            ui.add(
                                egui::Label::new(egui::RichText::new(e).color(ui.visuals().error_fg_color)).truncate(),
                            );
                        }
                    }
                    _ => {}
                }
                if self.search.is_none()
                    && ui.small_button("🔍 Find").on_hover_text("Search the scrollback (Ctrl+Shift+F)").clicked()
                {
                    self.open_search();
                }
            });
        });
    }

    fn search_ui(&mut self, ui: &mut egui::Ui) {
        let Some(s) = &mut self.search else { return };
        ui.label("Find:");
        let r = ui.add(egui::TextEdit::singleline(&mut s.query).desired_width(220.0).hint_text("in scrollback"));
        if std::mem::take(&mut s.focus) {
            r.request_focus();
        }
        // Escape takes the focus from the box as well, which is how it shows.
        let here = r.has_focus() || r.lost_focus();
        let (enter, escape, shift) =
            ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape), i.modifiers.shift));
        let (n, cur) = (s.matches.len(), s.current);
        if !s.searched.is_empty() {
            let text = match n {
                0 if self.lasting => "not on this screen".to_string(),
                0 => "no matches".to_string(),
                _ => format!("{} of {n}", cur + 1),
            };
            let r = ui.label(text);
            if self.lasting {
                r.on_hover_text(
                    "Only the screen is searched: tmux keeps what scrolled off it. Search that with Ctrl+B then [ \
                     and Ctrl+S (or ? with vi keys).",
                );
            }
        }
        let prev = ui.small_button("⬆").on_hover_text("Previous (older), Enter").clicked();
        let next = ui.small_button("⬇").on_hover_text("Next (newer), Shift+Enter").clicked();
        if ui.small_button("✖").on_hover_text("Close (Esc)").clicked() || (here && escape) {
            // Not for the program as well.
            ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
            return self.close_search();
        }
        // As it is typed, and what has come since.
        let stale = s.query != s.searched
            || (self.engine.changed && s.looked.is_none_or(|t| t.elapsed() > std::time::Duration::from_millis(300)));
        let enter = here && enter;
        if (prev || (enter && !shift)) && n > 0 {
            s.current = (cur + n - 1) % n;
            self.reveal_current();
        } else if (next || enter) && n > 0 {
            s.current = (cur + 1) % n;
            self.reveal_current();
        } else if stale {
            self.run_search();
        }
        if enter {
            r.request_focus();
        }
        if self.engine.changed {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
        }
    }

    /// Keys phone and tablet keyboards do not have, over the terminal.
    fn key_row_ui(&mut self, ui: &mut egui::Ui, out: &mut TerminalOutput, compact: bool) {
        #[derive(Clone, Copy)]
        enum K {
            Key(Key),
            Char(char),
        }
        // Those that repeat while held.
        const KEYS: [(&str, K, bool); 20] = [
            ("Esc", K::Key(Key::Escape), false),
            ("Tab", K::Key(Key::Tab), false),
            ("⏴", K::Key(Key::ArrowLeft), true),
            ("⏷", K::Key(Key::ArrowDown), true),
            ("⏶", K::Key(Key::ArrowUp), true),
            ("⏵", K::Key(Key::ArrowRight), true),
            ("|", K::Char('|'), false),
            ("~", K::Char('~'), false),
            ("/", K::Char('/'), false),
            ("-", K::Char('-'), false),
            (":", K::Char(':'), false),
            ("Home", K::Key(Key::Home), false),
            ("End", K::Key(Key::End), false),
            ("PgUp", K::Key(Key::PageUp), true),
            ("PgDn", K::Key(Key::PageDown), true),
            ("Del", K::Key(Key::Delete), true),
            ("*", K::Char('*'), false),
            ("&", K::Char('&'), false),
            ("$", K::Char('$'), false),
            ("\\", K::Char('\\'), false),
        ];
        let app_cursor = self.engine.mode().contains(TermMode::APP_CURSOR);
        let mut mods = Modifiers::NONE;
        mods.ctrl = self.ctrl.on();
        mods.alt = self.alt.on();
        let mut tapped = false;
        let selected = self.engine.selected();
        let mut copied = false;
        let mut held = None;
        let now = std::time::Instant::now();
        let mut latch = |ui: &mut egui::Ui, latch: &mut Latch, name: &str| {
            let text = if *latch == Latch::Locked { format!("{name} 🔒") } else { name.to_string() };
            let tip = "Goes with the next key; tap twice to keep it on";
            if ui.selectable_label(latch.on(), text).on_hover_text(tip).clicked() {
                latch.tap();
                tapped = true;
            }
        };
        let mut sent = false;
        let mut pasted = None;
        let (ctrl, alt, was_held) = (&mut self.ctrl, &mut self.alt, self.held);
        let mut row = |ui: &mut egui::Ui| {
            // Text selected with a long press: copy it.
            if let Some(t) = &selected
                && ui.button("Copy").clicked()
            {
                ui.ctx().copy_text(t.clone());
                copied = true;
            }
            for (n, (label, key, repeats)) in KEYS.iter().enumerate() {
                if n == 2 {
                    latch(ui, ctrl, "Ctrl");
                    latch(ui, alt, "Alt");
                }
                let r = ui.button(*label);
                let mut type_it = r.clicked();
                if *repeats && r.is_pointer_button_down_on() && !ui.input(|i| i.pointer.is_decidedly_dragging()) {
                    // As a real keyboard: a wait, then again and again.
                    let next = match was_held {
                        Some((i, at)) if i == n && now >= at => {
                            type_it = true;
                            now + std::time::Duration::from_millis(60)
                        }
                        Some((i, at)) if i == n => at,
                        _ => now + std::time::Duration::from_millis(400),
                    };
                    held = Some((n, next));
                    ui.ctx().request_repaint_after(next.saturating_duration_since(now));
                }
                if type_it {
                    match *key {
                        K::Key(k) => out.send.extend(key_bytes(k, mods, app_cursor).unwrap_or_default()),
                        K::Char(c) => type_text(&c.to_string(), mods.ctrl, mods.alt, &mut out.send),
                    }
                    sent = true;
                }
            }
            // No Ctrl+V on a phone: paste from the system clipboard.
            if crate::clipboard::available()
                && ui.button("Paste").clicked()
                && let Some(text) = crate::clipboard::read()
            {
                pasted = Some(text);
            }
        };
        if compact {
            // One row, swiped sideways: the terminal keeps the height. Copy is
            // its first button, so it goes back there when text is selected.
            let mut area = egui::ScrollArea::horizontal();
            let id = ui.id().with("had-selection");
            let had = ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<bool>(id), selected.is_some()));
            if selected.is_some() && !had {
                area = area.scroll_offset(egui::Vec2::ZERO);
            }
            area.id_salt("term-keys")
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| ui.horizontal(|ui| row(ui)));
        } else {
            ui.horizontal_wrapped(|ui| row(ui));
        }
        self.held = held;
        if sent {
            self.ctrl.used();
            self.alt.used();
        }
        if copied {
            self.engine.unselect();
        }
        let back = tapped || sent || copied || pasted.is_some();
        if let Some(text) = pasted {
            // Handled like a pasted Ctrl+V (asking first for several lines
            // into a shell).
            ui.ctx().input_mut(|i| i.events.push(Event::Paste(text)));
        }
        if back {
            // Keep the keyboard up: the terminal takes the focus back.
            self.take_focus = true;
        }
    }

    /// As far as can be told: no full-screen program, and nothing ended.
    pub fn at_a_shell(&self) -> bool {
        self.exited.is_none() && !self.engine.mode().contains(TermMode::ALT_SCREEN)
    }

    /// The screen's size: (rows, columns).
    pub fn size(&self) -> (u16, u16) {
        self.engine.size()
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, opts: &TermOptions) -> TerminalOutput {
        let mut out = TerminalOutput::default();
        if let Some(text) = self.copied.take() {
            ui.ctx().copy_text(text);
        }
        self.theme = opts.theme;
        if let Some(left) = self.engine.held_back() {
            ui.ctx().request_repaint_after(left);
        }
        // Pinch (or Ctrl+scroll) over the terminal: bigger or smaller text.
        let area = ui.available_rect_before_wrap();
        let (zoom, over) = ui.input(|i| (i.zoom_delta(), i.pointer.hover_pos().is_some_and(|p| area.contains(p))));
        if zoom != 1.0 && over {
            self.zoom = (self.zoom * zoom).clamp(7.0 / self.font_size, 40.0 / self.font_size);
        }
        if opts.on_screen_keys {
            self.key_row_ui(ui, &mut out, opts.compact);
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::F)) {
            self.open_search();
        }
        // On a phone, Find and Log are in the session's menu; the search row
        // shows only once opened.
        if opts.tools || self.search.is_some() || self.log_error.is_some() {
            self.toolbar_ui(ui, &mut out, opts.tools);
        }
        if std::mem::take(&mut self.log_requested) {
            out.start_log = true;
        }
        let font = FontId::monospace(self.font_size * self.zoom);
        let (cell_w, cell_h) = ui.ctx().fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        let avail = ui.available_size();
        // A margin inside the terminal's background, so text does not touch
        // the pane's edges.
        let pad = Vec2::new(PAD_X, PAD_Y);
        let cols = (((avail.x - 2.0 * pad.x) / cell_w).floor() as u16).clamp(20, 500);
        let rows = (((avail.y - 2.0 * pad.y) / cell_h).floor() as u16).clamp(5, 300);
        if (rows, cols) != self.engine.size() {
            self.engine.resize(rows, cols);
            out.resize = Some((cols, rows));
        }

        let (outer, _) = ui.allocate_exact_size(avail, Sense::hover());
        let response = ui.interact(outer, self.widget_id, Sense::click_and_drag());
        ui.painter().rect_filled(outer, 0.0, self.theme.bg);
        let rect = Rect::from_min_size(outer.min + pad, outer.size() - 2.0 * pad);
        let cells = Cells { rect, font, w: cell_w, h: cell_h, rows, cols };
        let id = response.id;
        if response.clicked()
            || response.drag_started()
            || response.secondary_clicked()
            || response.middle_clicked()
            || std::mem::take(&mut self.take_focus)
        {
            response.request_focus();
            // Escape and Tab are kept from egui from the next frame on: have it now.
            ui.ctx().request_repaint();
        }
        let focused = response.has_focus();
        let mode = self.engine.mode();
        if focused != self.had_focus && mode.contains(TermMode::FOCUS_IN_OUT) {
            // Vim looks for changes to its file, tmux tells its programs.
            out.send.extend_from_slice(if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
        self.had_focus = focused;
        if focused {
            // Tab, arrows and Escape belong to the remote program, not egui.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                )
            });
            // Input methods (Chinese, Japanese, accents) and, on a touch
            // screen, the keyboard, as a text field asks for them.
            let cursor = self.engine.term.grid().cursor.point;
            let at = cells.place(cursor.line.0.max(0) as u16, cursor.column.0 as u16, 1);
            ui.ctx().output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Terminal,
                    rect: outer,
                    cursor_rect: at,
                    should_interrupt_composition: false,
                })
            });
        } else {
            self.composing.clear();
        }

        let mods = ui.input(|i| i.modifiers);
        // The menu opened with Shift stays once Shift is let go, and the
        // clicks and keys meant for it are not the program's.
        let menu_open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
        // Programs like htop, mc and vim can ask for the mouse; Shift keeps it
        // for selecting text, as in xterm.
        let reporting = mode.intersects(TermMode::MOUSE_MODE) && !mods.shift && !menu_open;
        let sgr = mode.contains(TermMode::SGR_MOUSE);

        // Ctrl+click opens a link.
        let link = response.hover_pos().filter(|_| mods.command).and_then(|p| self.link_at(&cells, p));
        let mut handled_click = false;
        if let Some((_, _, _, url)) = &link {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            // The text of a link need not be where it goes.
            egui::Tooltip::always_open(ui.ctx().clone(), ui.layer_id(), id.with("link"), egui::PopupAnchor::Pointer)
                .show(|ui| ui.label(url));
            if response.clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                handled_click = true;
            }
        }

        // On a touch screen a swipe scrolls (the scrollback, or the program
        // with the mouse wheel), and a long press starts selecting text.
        let touch = opts.touch;
        let swiping = touch && !self.touch_selecting && (response.dragged() || response.drag_stopped());
        let mut scroll = 0.0;
        if response.hovered() || response.dragged() {
            scroll += ui.input(|i| i.smooth_scroll_delta.y);
        }
        if swiping {
            scroll += response.drag_delta().y;
        }
        let pressed_at = || ui.input(|i| i.pointer.press_origin()).or(response.interact_pointer_pos());
        if touch && response.secondary_clicked() && !handled_click {
            // A long press selects the word under the finger; dragging on
            // extends the selection.
            if let Some(p) = pressed_at() {
                let (row, col, half) = cells.at(p);
                self.engine.select(Pick::Word, row, col, half);
                self.touch_selecting = true;
            }
        } else if touch && self.touch_selecting {
            self.drag_selection(ui, &response, &cells);
            if response.drag_stopped() || ui.input(|i| i.pointer.any_released()) {
                self.touch_selecting = false;
            }
        } else if touch && !reporting {
            if response.clicked() {
                self.engine.unselect();
            }
        } else if reporting && focused {
            if !swiping {
                self.report_mouse(ui, &cells, mode, &mut out);
            }
        } else if !handled_click {
            self.select_with_mouse(ui, &response, &cells, opts);
        }
        self.scroll_with(scroll, reporting.then_some(sgr), &response, &cells, mods, &mut out);

        // The menu, or copying and pasting straight away (Settings).
        // Programs that use the mouse get the click, unless Shift is held.
        if opts.right_click_menu && !touch && !reporting {
            let mut find = false;
            let menu = response.context_menu(|ui| find = crate::dlg::tall(ui, |ui| self.menu_ui(ui, &mut out)));
            // A click in it, on a command or between two, took the keyboard
            // from the terminal: back again, but for the search box.
            let clicked = |r: Rect| {
                ui.input(|i| i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| r.contains(p)))
            };
            if !find && menu.is_some_and(|m| clicked(m.response.rect)) {
                self.take_focus = true;
            }
        }

        // Keys typed into a dialog or menu must not also reach the shell.
        // Nor the Escape that has just closed the menu.
        let blocked =
            menu_open || ui.ctx().memory(|m| m.top_modal_layer().is_some()) || egui::Popup::is_any_open(ui.ctx());
        if focused && !blocked {
            self.handle_input(ui, opts, &mut out);
        }
        self.paste_confirm_ui(ui.ctx(), id, &mut out);

        let found = self.search.as_ref();
        let look = Look {
            theme: self.theme,
            focused,
            found: found.map_or(&[], |s| &s.matches),
            current: found.map_or(0, |s| s.current),
            composing: &self.composing,
        };
        draw::paint(ui, &self.engine, &cells, &look);
        if focused && !opts.compact {
            // What is typed goes here.
            let line = Stroke::new(1.0, crate::look::sem(ui.ctx()).accent);
            ui.painter().rect_stroke(outer, 0.0, line, egui::StrokeKind::Inside);
        }
        if let Some((row, a, b, _)) = link {
            let r = cells.place(row, a, b - a);
            ui.painter().hline(r.x_range(), r.bottom() - 1.0, Stroke::new(1.0, self.theme.fg));
        }
        let back = self.engine.offset();
        if back > 0 {
            let text = egui::RichText::new(format!("⬇ {back} lines back"));
            let size = Vec2::new(130.0, ui.spacing().interact_size.y);
            let at = Rect::from_min_size(rect.right_bottom() - size - Vec2::splat(6.0), size);
            if ui.put(at, egui::Button::new(text)).on_hover_text("Go to the newest output").clicked() {
                self.engine.go_to_bottom();
                self.take_focus = true;
            }
        }
        if let Some(msg) = &self.exited {
            let galley = ui.painter().layout_no_wrap(msg.clone(), FontId::proportional(14.0), self.theme.bg);
            let at = Rect::from_center_size(
                rect.center_bottom() - Vec2::new(0.0, 14.0),
                galley.size() + Vec2::new(16.0, 6.0),
            );
            ui.painter().rect_filled(at, 3.0, self.theme.ansi[3]);
            ui.painter().galley(at.center() - galley.size() / 2.0, galley, self.theme.bg);
        }
        out
    }

    /// The link at `p`: its row, its columns there (up to, not with, the
    /// last), and where it goes.
    fn link_at(&self, cells: &Cells, p: Pos2) -> Option<(u16, u16, u16, String)> {
        let (row, col, _) = cells.at(p);
        let line = self.engine.row(row);
        // One the program made (ls --hyperlink, gcc), for the web only.
        if let Some(link) = line[col as usize].hyperlink()
            && (link.uri().starts_with("https://") || link.uri().starts_with("http://"))
        {
            let same = |c: usize| line.get(c).and_then(|c| c.hyperlink()).is_some_and(|l| l.uri() == link.uri());
            let start = (0..=col as usize).rev().take_while(|c| same(*c)).last()?;
            let end = (col as usize..line.len()).take_while(|c| same(*c)).last()? + 1;
            return Some((row, start as u16, end as u16, link.uri().to_string()));
        }
        let (text, from) = self.engine.joined(row);
        let (a, b, url) = url_at(&text, from + col as usize)?;
        let here = |i: usize| i.saturating_sub(from).min(line.len()) as u16;
        Some((row, here(a), here(b), url))
    }

    /// Selecting, copying and pasting with a mouse the program does not use.
    fn select_with_mouse(&mut self, ui: &egui::Ui, response: &egui::Response, cells: &Cells, opts: &TermOptions) {
        // From where the button went down, not where the drag was noticed.
        let origin = ui.input(|i| i.pointer.press_origin()).or(response.interact_pointer_pos());
        let shift = ui.input(|i| i.modifiers.shift);
        if let Some(p) = origin {
            let (row, col, half) = cells.at(p);
            if response.triple_clicked() {
                self.engine.select(Pick::Line, row, col, half);
            } else if response.double_clicked() {
                self.engine.select(Pick::Word, row, col, half);
            } else if response.clicked() {
                if shift && self.engine.term.selection.is_some() {
                    self.engine.extend(row, col, half);
                } else {
                    // The start, should Shift+click follow.
                    self.engine.select(Pick::Cells, row, col, half);
                }
            } else if response.drag_started_by(egui::PointerButton::Primary) {
                self.engine.select(Pick::Cells, row, col, half);
            }
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            self.drag_selection(ui, response, cells);
        }
        let done = response.drag_stopped() || response.double_clicked() || response.triple_clicked();
        if done
            && opts.copy_on_select
            && let Some(t) = self.engine.selected()
        {
            ui.ctx().copy_text(t);
        }
        // Right click copies a selection, or pastes when there is none
        // (PuTTY style); middle click pastes.
        if response.secondary_clicked() && !opts.right_click_menu {
            match self.engine.selected() {
                Some(t) => {
                    ui.ctx().copy_text(t);
                    self.engine.unselect();
                }
                None => ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste),
            }
        }
        if response.middle_clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        }
    }

    /// Extend the selection to the pointer, scrolling when it is past the
    /// edge.
    fn drag_selection(&mut self, ui: &egui::Ui, response: &egui::Response, cells: &Cells) {
        let Some(p) = response.interact_pointer_pos().filter(|_| response.dragged()) else { return };
        let past = if p.y < cells.rect.top() { cells.rect.top() - p.y } else { (cells.rect.bottom() - p.y).min(0.0) };
        if past != 0.0 {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            // Faster the further out.
            self.scroll_accum += past.signum() * dt * cells.h * (10.0 + past.abs());
            let lines = (self.scroll_accum / cells.h).trunc();
            self.scroll_accum -= lines * cells.h;
            self.engine.scroll(lines as i32);
            ui.ctx().request_repaint();
        }
        let (row, col, half) = cells.at(p);
        self.engine.extend(row, col, half);
    }

    /// The wheel, or a swipe: `reporting` (and how) when the program has the
    /// mouse.
    fn scroll_with(
        &mut self,
        scroll: f32,
        reporting: Option<bool>,
        response: &egui::Response,
        cells: &Cells,
        mods: Modifiers,
        out: &mut TerminalOutput,
    ) {
        if scroll == 0.0 {
            return;
        }
        self.scroll_accum += scroll;
        // One wheel report per notch of a mouse wheel (about three lines of
        // scrolling), as a real one sends: programs scroll several lines for
        // each (tmux five, vim three).
        let step = if reporting.is_some() { 3.0 * cells.h } else { cells.h };
        let lines = (self.scroll_accum / step).trunc() as i32;
        if lines == 0 {
            return;
        }
        let mode = self.engine.mode();
        if let Some(sgr) = reporting {
            let Some(p) = response.hover_pos().or(response.interact_pointer_pos()) else { return };
            let (r, c, _) = cells.at(p);
            let b = if lines > 0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
            for _ in 0..lines.unsigned_abs().min(5) {
                out.send.extend(encode_mouse(b, MouseKind::Press, r, c, sgr, false, mods.ctrl));
            }
        } else if mode.contains(TermMode::ALT_SCREEN) {
            // Full-screen programs (less, man) scroll with arrow keys.
            let key = if lines > 0 { Key::ArrowUp } else { Key::ArrowDown };
            let bytes = key_bytes(key, Modifiers::NONE, mode.contains(TermMode::APP_CURSOR)).unwrap_or_default();
            for _ in 0..lines.unsigned_abs().min(10) {
                out.send.extend_from_slice(&bytes);
            }
        } else {
            self.engine.scroll(lines);
        }
        self.scroll_accum -= lines as f32 * step;
    }

    /// Send mouse presses, releases, drags to the program (wheel is handled
    /// by the caller).
    fn report_mouse(&mut self, ui: &egui::Ui, cells: &Cells, mode: TermMode, out: &mut TerminalOutput) {
        let sgr = mode.contains(TermMode::SGR_MOUSE);
        let events = ui.input(|i| i.events.clone());
        // Not clicks on a menu or dialog over the terminal.
        let ours = |p: Pos2| cells.rect.contains(p) && ui.ctx().layer_id_at(p).is_none_or(|l| l == ui.layer_id());
        for ev in events {
            match ev {
                Event::PointerButton { pos, button, pressed, modifiers } if !pressed || ours(pos) => {
                    let b = match button {
                        egui::PointerButton::Primary => MouseButton::Left,
                        egui::PointerButton::Middle => MouseButton::Middle,
                        egui::PointerButton::Secondary => MouseButton::Right,
                        _ => continue,
                    };
                    let (r, c, _) = cells.at(pos);
                    if pressed {
                        self.mouse_down = Some((b, (r, c)));
                        out.send.extend(encode_mouse(b, MouseKind::Press, r, c, sgr, false, modifiers.ctrl));
                    } else if self.mouse_down.take().is_some() {
                        out.send.extend(encode_mouse(b, MouseKind::Release, r, c, sgr, false, modifiers.ctrl));
                    }
                }
                Event::PointerMoved(pos) if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) => {
                    let (r, c, _) = cells.at(pos);
                    if let Some((b, last)) = self.mouse_down {
                        if (r, c) != last {
                            self.mouse_down = Some((b, (r, c)));
                            out.send.extend(encode_mouse(b, MouseKind::Drag, r, c, sgr, false, false));
                        }
                    } else if mode.contains(TermMode::MOUSE_MOTION) && ours(pos) && (r, c) != self.pointed {
                        self.pointed = (r, c);
                        out.send.extend(encode_mouse(MouseButton::None, MouseKind::Drag, r, c, sgr, false, false));
                    }
                }
                _ => {}
            }
        }
    }

    /// What can be done with the terminal's text. Whether the search box was
    /// opened, which then has the keyboard.
    fn menu_ui(&mut self, ui: &mut egui::Ui, out: &mut TerminalOutput) -> bool {
        let selected = self.engine.selected();
        let copy = egui::Button::new("Copy").shortcut_text("Ctrl+Shift+C");
        if ui.add_enabled(selected.is_some(), copy).clicked()
            && let Some(t) = selected
        {
            ui.ctx().copy_text(t);
            self.engine.unselect();
            ui.close();
        }
        if ui.add(egui::Button::new("Paste").shortcut_text("Ctrl+Shift+V")).clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            ui.close();
        }
        ui.separator();
        let find = ui.add(egui::Button::new("Find…").shortcut_text("Ctrl+Shift+F")).clicked();
        if find {
            self.open_search();
            ui.close();
        }
        if ui.button("Copy everything").on_hover_text("All the lines still kept, with the scrollback").clicked() {
            ui.ctx().copy_text(self.engine.all_text().trim_end().to_string());
            ui.close();
        }
        if self.log.is_none() && ui.button("Log to a file").clicked() {
            out.start_log = true;
            ui.close();
        }
        find
    }

    fn paste_confirm_ui(&mut self, ctx: &egui::Context, id: egui::Id, out: &mut TerminalOutput) {
        let Some(p) = &self.pending_paste else { return };
        let lines: Vec<&str> = p.text.trim_end().lines().collect();
        let mut result = None;
        crate::dlg::modal(ctx, id.with("paste"), |ui| {
            ui.set_max_width(crate::dlg::at_most(ui, 560.0));
            ui.heading(format!("Paste {} lines?", lines.len()));
            ui.label("In a shell each line runs as a command as soon as it arrives.");
            if p.cleaned {
                ui.colored_label(ui.visuals().warn_fg_color, "It had invisible control characters; they are left out.");
            }
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                for l in lines.iter().take(200) {
                    ui.monospace(*l);
                }
                if lines.len() > 200 {
                    ui.weak(format!("and {} more", lines.len() - 200));
                }
            });
            ui.horizontal(|ui| {
                let label = format!("Paste {} lines", lines.len());
                if ui.add(crate::look::primary(ui, label)).clicked() {
                    result = Some(true);
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    result = Some(false);
                }
            });
        });
        if let Some(yes) = result {
            let p = self.pending_paste.take();
            self.take_focus = true;
            if let Some(p) = p.filter(|_| yes) {
                out.send.extend_from_slice(p.text.replace('\n', "\r").as_bytes());
                self.engine.go_to_bottom();
            }
        }
    }

    fn paste(&mut self, text: &str, confirm: bool, out: &mut TerminalOutput) {
        let (text, cleaned) = clean_paste(text);
        // Terminals send CR for newlines in pasted text.
        let typed = text.replace('\n', "\r");
        // Several lines into a plain shell: ask first. Programs that asked
        // for bracketed paste (editors, modern shells) get it as text and do
        // not run it.
        if self.engine.mode().contains(TermMode::BRACKETED_PASTE) {
            out.send.extend_from_slice(b"\x1b[200~");
            out.send.extend_from_slice(typed.as_bytes());
            out.send.extend_from_slice(b"\x1b[201~");
        } else if confirm && text.trim_end().contains('\n') {
            self.pending_paste = Some(PendingPaste { text, cleaned });
        } else if confirm {
            // One line copied with its end would run at once, unseen.
            out.send.extend_from_slice(typed.trim_end_matches('\r').as_bytes());
        } else {
            out.send.extend_from_slice(typed.as_bytes());
        }
    }

    fn handle_input(&mut self, ui: &egui::Ui, opts: &TermOptions, out: &mut TerminalOutput) {
        let (events, held) = ui.input(|i| (i.events.clone(), i.modifiers));
        let mode = self.engine.mode();
        let app_cursor = mode.contains(TermMode::APP_CURSOR);
        let already = out.send.len();
        // The key press a text event belongs to comes before it; when that
        // was all of it, the text is not typed as well.
        let mut done = false;
        // Alt, but not AltGr, which some systems report as Ctrl and Alt.
        let meta = |m: Modifiers| opts.alt_is_meta && m.alt && !m.ctrl;
        // As they were when the key was pressed: `held` is how the frame
        // ends, when they may have been let go already.
        let mut pressed_with = None;
        for ev in events {
            match ev {
                _ if self.exited.is_some() => {
                    out.again |= matches!(ev, Event::Key { key: Key::Enter, pressed: true, repeat: false, .. });
                    if matches!(ev, Event::Copy)
                        && let Some(t) = self.engine.selected()
                    {
                        ui.ctx().copy_text(t);
                    }
                }
                Event::Ime(egui::ImeEvent::Preedit { text, .. }) => self.composing = text,
                Event::Text(_) if std::mem::take(&mut done) => {}
                // Enter, on some on-screen keyboards.
                Event::Text(t) | Event::Ime(egui::ImeEvent::Commit(t)) if matches!(&*t, "\n" | "\r" | "\r\n") => {
                    self.composing.clear();
                    out.send.push(b'\r');
                }
                // Not typed by hand: a keyboard's clipboard or a dictation,
                // whose lines would run as they come.
                Event::Text(t) | Event::Ime(egui::ImeEvent::Commit(t)) if t.chars().any(char::is_control) => {
                    self.composing.clear();
                    self.paste(&t, opts.confirm_paste, out);
                }
                Event::Text(t) | Event::Ime(egui::ImeEvent::Commit(t)) => {
                    self.composing.clear();
                    let alt = self.alt.on() || meta(pressed_with.unwrap_or(held));
                    type_text(&t, self.ctrl.on(), alt, &mut out.send);
                    self.ctrl.used();
                    self.alt.used();
                }
                Event::Paste(t) => {
                    if !opts.ctrl_v_pastes && held.command && !held.shift && !cfg!(target_os = "macos") {
                        out.send.push(0x16);
                    } else {
                        self.paste(&t, opts.confirm_paste, out);
                    }
                }
                // egui turns Ctrl+C / Ctrl+X into clipboard events; in a terminal
                // Ctrl+C copies only when something is selected, otherwise it is
                // an interrupt. Ctrl+X is nano's exit key.
                Event::Copy => match self.engine.selected() {
                    Some(t) => {
                        ui.ctx().copy_text(t);
                        self.engine.unselect();
                    }
                    None => out.send.push(0x03),
                },
                Event::Cut => out.send.push(0x18),
                Event::Key { key, pressed: true, modifiers, .. } => {
                    done = false;
                    pressed_with = Some(modifiers);
                    if !self.composing.is_empty() {
                        continue;
                    }
                    if modifiers.ctrl && modifiers.shift && key == Key::C {
                        if let Some(t) = self.engine.selected() {
                            ui.ctx().copy_text(t);
                        }
                        continue;
                    }
                    if modifiers.shift_only() && key == Key::Insert {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                        continue;
                    }
                    // tmux has the scrollback, and scrolls it with the wheel
                    // (five lines each); at the end it goes back by itself.
                    if self.lasting
                        && modifiers.shift_only()
                        && matches!(key, Key::PageUp | Key::PageDown)
                        && mode.intersects(TermMode::MOUSE_MODE)
                    {
                        let b = if key == Key::PageUp { MouseButton::WheelUp } else { MouseButton::WheelDown };
                        let sgr = mode.contains(TermMode::SGR_MOUSE);
                        for _ in 0..(self.engine.size().0 / 5).max(1) {
                            out.send.extend(encode_mouse(b, MouseKind::Press, 0, 0, sgr, false, false));
                        }
                        continue;
                    }
                    if modifiers.shift_only() && !mode.contains(TermMode::ALT_SCREEN) {
                        let page = i32::from(self.engine.size().0) - 1;
                        let lines = match key {
                            Key::PageUp => page,
                            Key::PageDown => -page,
                            Key::Home => i32::MAX / 2,
                            Key::End => i32::MIN / 2,
                            _ => 0,
                        };
                        if lines != 0 {
                            self.engine.scroll(lines);
                            continue;
                        }
                    }
                    let mut m = modifiers;
                    m.ctrl |= self.ctrl.on();
                    m.alt |= self.alt.on();
                    let latched = m != modifiers;
                    if let Some(bytes) = key_bytes(key, m, app_cursor) {
                        out.send.extend_from_slice(&bytes);
                        self.ctrl.used();
                        self.alt.used();
                        // With the on-screen Ctrl, its text still comes.
                        done = latched && keys::character(key).is_some();
                    }
                }
                _ => {}
            }
        }
        if out.send.len() > already {
            self.engine.unselect();
            self.engine.go_to_bottom();
        }
    }
}

/// `text` as typed, with Ctrl or Alt held on the screen or the keyboard.
fn type_text(text: &str, ctrl: bool, alt: bool, out: &mut Vec<u8>) {
    let mut chars = text.chars();
    if alt {
        out.push(0x1b);
    }
    if ctrl && let Some(b) = chars.clone().next().and_then(ctrl_byte) {
        chars.next();
        out.push(b);
    }
    out.extend_from_slice(chars.as_str().as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers::NONE;

    #[test]
    fn terminal_copies_what_the_server_sends() {
        let mut t = Terminal::new(14.0);
        t.feed(b"\x1b]52;c;bWFsYXNkb2g=\x07");
        assert_eq!(t.copied.as_deref(), Some("malasdoh"));
    }

    #[test]
    fn a_new_shell_goes_on_below_the_old_one() {
        let mut t = Terminal::new(14.0);
        t.feed(b"make: *** [all] Error 2\r\n\x1b[?1049h\x1b[?1002h\x1b[?2004h\x1b[?25lvim");
        t.exited = Some("Session ended".into());
        t.go_on("reconnected 12:00");
        assert!(!t.engine.mode().intersects(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE | TermMode::BRACKETED_PASTE));
        assert!(t.engine.mode().contains(TermMode::SHOW_CURSOR) && t.exited.is_none());
        let text = t.engine.all_text();
        assert!(text.starts_with("make: *** [all] Error 2"), "{text}");
        assert!(text.contains("── reconnected 12:00 ──"), "{text}");
    }

    #[test]
    fn a_new_shell_writes_over_nothing() {
        // On a screen that is not full yet, on one that is, and after a
        // program that set a scroll region.
        for (lines, end) in [(5, ""), (300, ""), (12, "\x1b[2;6r\x1b[13;1H"), (12, "\x1b[?1049h\x1b[2;6rvim")] {
            let mut t = Terminal::new(14.0);
            for i in 1..=lines {
                t.feed(format!("step {i}\r\n").as_bytes());
            }
            t.feed(b"FATAL");
            t.feed(end.as_bytes());
            t.go_on("connected again");
            t.feed(b"$ df -h");
            let text = t.engine.all_text();
            let got: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
            let last = format!("step {lines}");
            assert_eq!(got.len(), lines + 3, "{end:?}: {text}");
            assert_eq!(&got[lines - 1..], [&last, "FATAL", "── connected again ──", "$ df -h"], "{end:?}: {text}");
        }
    }

    #[test]
    fn a_running_program_is_noticed() {
        let mut t = Terminal::new(14.0);
        t.feed(b"$ ");
        assert!(!t.running(), "a plain shell does not say");
        t.feed(b"\x1b[?2004h$ ");
        assert!(!t.running(), "at its prompt");
        t.feed(b"\x1b[?2004lapt upgrade");
        assert!(t.running());
        t.feed(b"\x1b[?2004h$ \x1b[?1049h");
        assert!(t.running(), "a program that fills the screen");
        t.exited = Some("ended".into());
        assert!(!t.running());
    }

    #[test]
    fn keys_a_terminal_user_expects() {
        let ctrl_q = |r: &mut Rig| r.frame(press(Key::Q, Modifiers::CTRL, None), Modifiers::CTRL).sent;
        assert_eq!(ctrl_q(&mut Rig::new(true, b"$ ")), [0x11]);
        let mut r = Rig::new(true, b"$ ");
        let f = r.frame(press(Key::Insert, Modifiers::SHIFT, None), Modifiers::SHIFT);
        assert!(f.asked_to_paste && f.sent.is_empty());
        // Alt pressed and let go within one frame.
        assert_eq!(r.frame(press(Key::F, Modifiers::ALT, Some("f")), NONE).sent, b"\x1bf");
        // In tmux, a page of its scrollback.
        let mut r = Rig::new(true, b"\x1b[?1049h\x1b[?1002h\x1b[?1006h");
        r.term.lasting = true;
        let sent = r.frame(press(Key::PageUp, Modifiers::SHIFT, None), Modifiers::SHIFT).sent;
        assert!(sent.starts_with(b"\x1b[<64;1;1M"), "{:?}", String::from_utf8_lossy(&sent));
    }

    #[test]
    fn lines_from_an_input_method_are_a_paste() {
        let commit = |t: &str| vec![Event::Ime(egui::ImeEvent::Commit(t.into()))];
        let mut r = Rig::new(true, b"$ ");
        assert_eq!(r.frame(commit("ls"), NONE).sent, b"ls");
        assert_eq!(r.frame(commit("\n"), NONE).sent, b"\r");
        assert!(r.frame(commit("rm a\nrm b\n"), NONE).sent.is_empty());
        assert!(r.term.pending_paste.is_some());
    }

    #[test]
    fn a_program_can_follow_the_pointer() {
        let mut r = Rig::new(true, b"\x1b[?1003h\x1b[?1006h");
        let to = |x| vec![Event::PointerMoved(AT + Vec2::new(x, 0.0))];
        assert!(r.frame(to(60.0), NONE).sent.starts_with(b"\x1b[<35;"));
        assert!(r.frame(to(60.0), NONE).sent.is_empty(), "still there");
    }

    /// What a frame of the terminal did.
    struct Frame {
        sent: Vec<u8>,
        copied: Vec<String>,
        /// It asked for the clipboard, to paste it.
        asked_to_paste: bool,
        menu: bool,
        again: bool,
    }

    /// A terminal that has run a frame and has the keyboard.
    struct Rig {
        ctx: egui::Context,
        term: Terminal,
        menu: bool,
        /// One of the app's windows is over the terminal.
        window: bool,
    }

    const AT: Pos2 = Pos2::new(300.0, 200.0);

    impl Rig {
        fn new(right_click_menu: bool, fed: &[u8]) -> Self {
            let mut r =
                Rig { ctx: Default::default(), term: Terminal::new(14.0), menu: right_click_menu, window: false };
            r.term.feed(fed);
            r.term.take_focus = true;
            r.frame(vec![], NONE);
            r.frame(vec![Event::PointerMoved(AT)], NONE);
            r
        }

        fn frame(&mut self, mut events: Vec<Event>, modifiers: Modifiers) -> Frame {
            events.insert(0, Event::ModifiersChanged(modifiers));
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                events,
                ..Default::default()
            };
            let opts = TermOptions {
                theme: &crate::themes::THEMES[0],
                copy_on_select: false,
                confirm_paste: true,
                ctrl_v_pastes: true,
                alt_is_meta: true,
                right_click_menu: self.menu,
                touch: false,
                on_screen_keys: false,
                compact: false,
                tools: true,
            };
            let mut again = false;
            let mut sent = Vec::new();
            let mut full = self.ctx.run_ui(input, |ui| {
                let out = self.term.ui(ui, &opts);
                sent.extend(out.send);
                again |= out.again;
                if self.window {
                    egui::Window::new("Over it").fixed_pos(AT - Vec2::splat(60.0)).show(ui.ctx(), |ui| {
                        ui.set_min_size(Vec2::splat(200.0));
                        ui.label("Text");
                    });
                }
            });
            full.textures_delta.clear();
            Frame {
                sent,
                copied: (full.platform_output.commands.iter())
                    .filter_map(|c| match c {
                        egui::OutputCommand::CopyText(t) => Some(t.clone()),
                        _ => None,
                    })
                    .collect(),
                asked_to_paste: (full.viewport_output.values())
                    .any(|v| v.commands.contains(&egui::ViewportCommand::RequestPaste)),
                menu: egui::Popup::is_any_open(&self.ctx),
                again,
            }
        }

        /// Pressed and let go in two frames, and one more to settle.
        fn click(&mut self, button: egui::PointerButton, at: Pos2, modifiers: Modifiers) -> Frame {
            let ev = |pressed| Event::PointerButton { pos: at, button, pressed, modifiers };
            let mut all = self.frame(vec![Event::PointerMoved(at), ev(true)], modifiers);
            for events in [vec![ev(false)], vec![]] {
                let f = self.frame(events, modifiers);
                all.sent.extend(f.sent);
                all.copied.extend(f.copied);
                all.asked_to_paste |= f.asked_to_paste;
                all.menu = f.menu;
            }
            all
        }

        fn right_click(&mut self, modifiers: Modifiers) -> Frame {
            self.click(egui::PointerButton::Secondary, AT, modifiers)
        }

        fn choose_paste(&mut self) -> Frame {
            self.choose(1.0)
        }

        /// A line of the menu, which opens at the pointer: 0 is Copy.
        fn choose(&mut self, line: f32) -> Frame {
            let menu = self.ctx.memory(|m| {
                let at = AT + Vec2::splat(12.0);
                m.layer_id_at(at).and_then(|l| m.area_rect(l.id))
            });
            let menu = menu.expect("a menu at the pointer");
            assert!(menu.width() < 600.0, "the menu, not the terminal: {menu:?}");
            let row = self.ctx.global_style().spacing.interact_size.y;
            self.click(egui::PointerButton::Primary, menu.min + Vec2::new(30.0, 6.0 + (0.6 + line) * row), NONE)
        }
    }

    /// Asks for the mouse, as htop and vim do (button events, SGR).
    const MOUSE_ON: &[u8] = b"\x1b[?1002h\x1b[?1006h";

    #[test]
    fn right_click_opens_the_menu() {
        let mut r = Rig::new(true, b"hello world");
        select_hello(&mut r);
        let f = r.right_click(NONE);
        assert!(f.menu && !f.asked_to_paste && f.copied.is_empty() && f.sent.is_empty());
        assert_eq!(r.term.engine.selected().as_deref(), Some("hello"), "still there, for Copy");
        // Escape closes it, and is not typed as well.
        let esc = crate::testui::key(Key::Escape, NONE);
        let f = r.frame(vec![esc], NONE);
        assert!(f.sent.is_empty(), "{:?}", f.sent);
        assert!(!r.frame(vec![], NONE).menu);
    }

    #[test]
    fn the_menu_gives_the_keyboard_back() {
        let mut r = Rig::new(true, b"hello world");
        select_hello(&mut r);
        r.right_click(NONE);
        let f = r.choose(0.0);
        assert_eq!(f.copied, ["hello"]);
        assert!(!f.menu && !f.asked_to_paste && f.sent.is_empty());
        assert_eq!(r.frame(vec![Event::Text("ls".into())], NONE).sent, b"ls");
        // Also when the click misses the commands: its edge.
        r.right_click(NONE);
        let f = r.choose(-0.5);
        assert!(!f.menu && f.copied.is_empty() && !f.asked_to_paste);
        assert_eq!(r.frame(vec![Event::Text("x".into())], NONE).sent, b"x");
        // Find has a box of its own to type in.
        let mut r = Rig::new(true, b"hello world");
        r.right_click(NONE);
        r.choose(2.5);
        assert!(r.term.search.is_some());
        assert!(r.frame(vec![Event::Text("wor".into())], NONE).sent.is_empty());
    }

    #[test]
    fn right_click_pastes_or_copies_when_set_to() {
        let mut r = Rig::new(false, b"hello world");
        let f = r.right_click(NONE);
        assert!(f.asked_to_paste && !f.menu && f.copied.is_empty());
        select_hello(&mut r);
        let f = r.right_click(NONE);
        assert_eq!(f.copied, ["hello"]);
        assert!(!f.asked_to_paste && !f.menu);
    }

    #[test]
    fn several_lines_are_asked_about_however_they_are_pasted() {
        for menu in [true, false] {
            let mut r = Rig::new(menu, b"$ ");
            let mut f = r.right_click(NONE);
            if menu {
                assert!(!f.asked_to_paste);
                f = r.choose_paste();
            }
            assert!(f.asked_to_paste, "menu: {menu}");
            // What the window system answers with.
            let f = r.frame(vec![Event::Paste("rm a\nrm b\n".into())], NONE);
            assert!(f.sent.is_empty(), "menu: {menu}");
            assert_eq!(r.term.pending_paste.as_ref().map(|p| p.text.as_str()), Some("rm a\nrm b\n"), "menu: {menu}");
            // Not answered by Enter, and nothing typed meanwhile gets through.
            let enter = crate::testui::key(Key::Enter, NONE);
            r.frame(vec![], NONE);
            assert!(r.frame(vec![enter, Event::Text("x".into())], NONE).sent.is_empty(), "menu: {menu}");
            assert!(r.term.pending_paste.is_some(), "menu: {menu}");
            // The same with the middle button.
            let mut r = Rig::new(menu, b"$ ");
            assert!(r.click(egui::PointerButton::Middle, AT, NONE).asked_to_paste, "menu: {menu}");
            assert!(r.frame(vec![Event::Paste("a\nb\n".into())], NONE).sent.is_empty(), "menu: {menu}");
            assert!(r.term.pending_paste.is_some(), "menu: {menu}");
            // One line goes straight in.
            let mut r = Rig::new(menu, b"$ ");
            r.right_click(NONE);
            if menu {
                r.choose_paste();
            }
            assert_eq!(r.frame(vec![Event::Paste("ls".into())], NONE).sent, b"ls", "menu: {menu}");
        }
    }

    #[test]
    fn programs_that_use_the_mouse_get_the_right_click() {
        let clicked = |menu| {
            let f = Rig::new(menu, MOUSE_ON).right_click(NONE);
            assert!(!f.menu && !f.asked_to_paste && f.copied.is_empty(), "menu: {menu}");
            f.sent
        };
        let sent = clicked(true);
        // Button 2 pressed (M), then let go (m), once each.
        let text = String::from_utf8(sent.clone()).unwrap();
        assert!(text.starts_with("\x1b[<2;") && text.ends_with('m'), "{text:?}");
        assert_eq!((text.matches('M').count(), text.matches('m').count()), (1, 1), "{text:?}");
        assert_eq!(sent, clicked(false), "the same whichever is set");
    }

    #[test]
    fn clicks_on_a_window_over_a_program_are_not_the_programs() {
        for menu in [true, false] {
            let mut r = Rig::new(menu, MOUSE_ON);
            r.window = true;
            r.frame(vec![], NONE);
            r.frame(vec![], NONE);
            assert!(r.right_click(NONE).sent.is_empty(), "menu: {menu}");
            assert!(r.click(egui::PointerButton::Primary, AT, NONE).sent.is_empty(), "menu: {menu}");
        }
    }

    #[test]
    fn shift_right_click_opens_the_menu_over_such_a_program() {
        let mut r = Rig::new(true, MOUSE_ON);
        let f = r.right_click(Modifiers::SHIFT);
        assert!(f.menu && f.sent.is_empty());
        // Shift is let go to use it: it stays, and clicks on it are its own.
        let f = r.frame(vec![Event::PointerMoved(AT + Vec2::splat(20.0))], NONE);
        assert!(f.menu && f.sent.is_empty());
        let f = r.choose_paste();
        assert!(f.asked_to_paste && f.sent.is_empty(), "{:?}", String::from_utf8_lossy(&f.sent));
        // So are clicks in the question about several lines.
        r.frame(vec![Event::Paste("a\nb\n".into())], NONE);
        r.frame(vec![], NONE);
        let f = r.click(egui::PointerButton::Primary, Pos2::new(600.0, 380.0), NONE);
        assert!(f.sent.is_empty(), "{:?}", String::from_utf8_lossy(&f.sent));
        // With it gone, the mouse is the program's again.
        r.term.pending_paste = None;
        r.frame(vec![], NONE);
        r.click(egui::PointerButton::Primary, AT, NONE);
        assert!(!r.click(egui::PointerButton::Primary, AT, NONE).sent.is_empty());
    }

    /// "hello" in the first line.
    fn select_hello(r: &mut Rig) {
        r.term.engine.select(Pick::Word, 0, 1, false);
        assert_eq!(r.term.engine.selected().as_deref(), Some("hello"));
    }

    /// A key as the window system reports it, with its text if it has one.
    fn press(key: Key, modifiers: Modifiers, text: Option<&str>) -> Vec<Event> {
        let mut v = vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }];
        v.extend(text.map(|t| Event::Text(t.into())));
        v
    }

    /// Escape with the search box open closes it (it used to hang the app).
    #[test]
    fn escape_closes_the_search_and_gives_the_keyboard_back() {
        let mut r = Rig::new(true, b"one two one");
        r.term.open_search();
        r.frame(vec![], NONE);
        assert!(r.frame(vec![Event::Text("one".into())], NONE).sent.is_empty());
        r.frame(vec![], NONE);
        assert_eq!(r.term.search.as_ref().unwrap().matches.len(), 2);
        // More comes, and is found too.
        r.term.feed(b"\r\none");
        std::thread::sleep(std::time::Duration::from_millis(310));
        r.frame(vec![], NONE);
        assert_eq!(r.term.search.as_ref().unwrap().matches.len(), 3);
        let sent = r.frame(press(Key::Escape, NONE, None), NONE).sent;
        assert!(r.term.search.is_none() && sent.is_empty());
        r.frame(vec![], NONE);
        assert_eq!(r.frame(vec![Event::Text("x".into())], NONE).sent, b"x");
    }

    /// Text that tries to end the paste, and run what follows, cannot.
    #[test]
    fn pasted_control_characters_are_left_out() {
        let evil = "echo safe\x1b[201~\necho INJECTED\n\u{9b}201~\x03";
        let mut r = Rig::new(true, b"\x1b[?2004h$ ");
        let f = r.frame(vec![Event::Paste(evil.into())], NONE);
        assert_eq!(f.sent, b"\x1b[200~echo safe[201~\recho INJECTED\r201~\x1b[201~");
        let mut r = Rig::new(true, b"$ ");
        assert!(r.frame(vec![Event::Paste(evil.into())], NONE).sent.is_empty());
        assert!(r.term.pending_paste.as_ref().unwrap().cleaned);
        // A line copied with its end waits for Enter; so does an old Mac's.
        let mut r = Rig::new(true, b"$ ");
        assert_eq!(r.frame(vec![Event::Paste("rm -r x\n".into())], NONE).sent, b"rm -r x");
        assert!(r.frame(vec![Event::Paste("a\rb".into())], NONE).sent.is_empty());
    }

    #[test]
    fn enter_in_an_ended_terminal_starts_again() {
        let mut r = Rig::new(true, b"$ ");
        r.term.exited = Some("Connection lost".into());
        assert!(!r.frame(press(Key::A, NONE, Some("a")), NONE).again);
        let f = r.frame(press(Key::Enter, NONE, None), NONE);
        assert!(f.again && f.sent.is_empty());
    }

    #[test]
    fn alt_is_meta() {
        let mut r = Rig::new(true, b"$ ");
        assert_eq!(r.frame(press(Key::B, Modifiers::ALT, Some("b")), Modifiers::ALT).sent, b"\x1bb");
        assert_eq!(r.frame(press(Key::Backspace, Modifiers::ALT, None), Modifiers::ALT).sent, b"\x1b\x7f");
        // AltGr, as Windows has it.
        let altgr = Modifiers::ALT | Modifiers::CTRL;
        assert_eq!(r.frame(vec![Event::Text("@".into())], altgr).sent, b"@");
    }

    #[test]
    fn on_screen_modifiers() {
        let mut r = Rig::new(true, b"$ ");
        r.term.ctrl.tap();
        // Typed by an input method, as phones do.
        let commit = |t: &str| vec![Event::Ime(egui::ImeEvent::Commit(t.into()))];
        assert_eq!(r.frame(commit("c"), NONE).sent, [3]);
        assert_eq!(r.frame(commit("c"), NONE).sent, b"c", "once");
        // By a key and its text: one byte.
        r.term.ctrl.tap();
        assert_eq!(r.frame(press(Key::D, NONE, Some("d")), NONE).sent, [4]);
        // Tapped twice, it stays.
        r.term.ctrl.tap();
        r.term.ctrl.tap();
        assert_eq!(r.frame(commit("n"), NONE).sent, [14]);
        assert_eq!(r.frame(commit("n"), NONE).sent, [14]);
        r.term.ctrl.tap();
        r.term.alt.tap();
        assert_eq!(r.frame(commit("."), NONE).sent, b"\x1b.");
    }

    #[test]
    fn the_wheel_scrolls_programs_and_the_scrollback() {
        let wheel = |r: &mut Rig| {
            let ev = Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(0.0, 1.0),
                phase: egui::TouchPhase::Move,
                modifiers: NONE,
            };
            let mut sent = r.frame(vec![ev], NONE).sent;
            for _ in 0..20 {
                sent.extend(r.frame(vec![], NONE).sent);
            }
            sent
        };
        // less: the other screen, and application cursor keys.
        let sent = wheel(&mut Rig::new(true, b"\x1b[?1049h\x1b[?1h"));
        assert!(sent.starts_with(b"\x1bOA"), "{:?}", String::from_utf8_lossy(&sent));
        let mut r = Rig::new(true, "line\r\n".repeat(200).as_bytes());
        assert!(wheel(&mut r).is_empty());
        let back = r.term.engine.offset();
        assert!(back > 0);
        // It stays there while more arrives, and typing goes to the end.
        r.term.feed(b"more\r\n");
        r.frame(vec![], NONE);
        assert_eq!(r.term.engine.offset(), back + 1);
        r.frame(vec![Event::Text("x".into())], NONE);
        assert_eq!(r.term.engine.offset(), 0);
    }

    #[test]
    fn double_click_selects_a_word() {
        let mut r = Rig::new(true, "a word here\r\n".repeat(40).as_bytes());
        let at = AT - Vec2::new(250.0, 0.0);
        r.click(egui::PointerButton::Primary, at, NONE);
        r.click(egui::PointerButton::Primary, at, NONE);
        assert_eq!(r.term.engine.selected().as_deref(), Some("word"));
        r.click(egui::PointerButton::Primary, at, NONE);
        assert_eq!(r.term.engine.selected().as_deref().map(str::trim_end), Some("a word here"));
    }
}
