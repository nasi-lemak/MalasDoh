//! Keys for dialogs: Enter presses the main button, Escape cancels. A key
//! that does something is used up, so one Escape cancels a form inside a
//! window without also closing the window.

use egui::{Key, Modifiers};

/// Is a dialog open in front of this one? Keys are for the one in front: a
/// password typed there must not press Save in the one behind.
fn covered(ctx: &egui::Context, layer: egui::LayerId) -> bool {
    ctx.memory(|m| m.top_modal_layer()).is_some_and(|top| top != layer)
}

/// Enter (or Ctrl+Enter) for the dialog's main button. Not while a
/// drop-down is open, where Enter picks an item, or behind another dialog. With `multiline`, the
/// dialog has a multi-line text box where Enter types a new line, so only
/// Ctrl+Enter counts.
pub fn enter(ui: &egui::Ui, multiline: bool) -> bool {
    !egui::Popup::is_any_open(ui.ctx())
        && !covered(ui.ctx(), ui.layer_id())
        && ui.input_mut(|i| {
            i.consume_key(Modifiers::COMMAND, Key::Enter) || (!multiline && i.consume_key(Modifiers::NONE, Key::Enter))
        })
}

/// Escape to cancel; not while a drop-down is open (Escape closes that), or
/// behind another dialog.
pub fn escape(ui: &egui::Ui) -> bool {
    !covered(ui.ctx(), ui.layer_id()) && escape_ctx(ui.ctx())
}

fn escape_ctx(ctx: &egui::Context) -> bool {
    !egui::Popup::is_any_open(ctx) && (ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) || take_back(ctx))
}

fn back_id() -> egui::Id {
    egui::Id::new("malasdoh-back")
}

/// Android's Back button was pressed: the dialog or window it reaches
/// closes, as with Escape (without the terminal seeing an Escape).
pub fn press_back(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(back_id(), true));
}

/// Closes the dialog or window in front, if there is one, as Escape does.
pub fn close_front(ctx: &egui::Context) -> bool {
    let window = ctx.memory(|m| {
        m.top_modal_layer().is_some() || m.areas().visible_layer_ids().iter().any(|l| l.order == egui::Order::Middle)
    });
    if window {
        // The terminal behind it does not keep the keyboard for itself.
        if let Some(id) = ctx.memory(|m| m.focused()) {
            ctx.memory_mut(|m| m.surrender_focus(id));
        }
        press_back(ctx);
    }
    window
}

/// Takes a Back press nothing has used yet.
pub fn take_back(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(back_id())).unwrap_or(false)
}

/// Is the user working in this window (`layer`): its text box has the
/// keyboard, or nothing has and the pointer is over it (or over no other
/// window, and it is the top one)? Keeps a window's
/// Enter from firing while typing in the terminal behind it.
fn ours(ctx: &egui::Context, layer: egui::LayerId) -> bool {
    let focused = ctx.memory(|m| m.focused());
    let inside = focused.is_some_and(|id| ctx.read_response(id).is_some_and(|r| r.layer_id == layer));
    // Enter and Escape take the focus away from a text box before this
    // runs, so a box in this window that had it last frame counts too.
    let key = egui::Id::new(("dlg-focus-inside", layer));
    let pass = ctx.cumulative_pass_nr();
    let (seen, now, before): (u64, bool, bool) = ctx.data(|d| d.get_temp(key)).unwrap_or_default();
    let (now, before) = if seen == pass { (now || inside, before) } else { (inside, now) };
    ctx.data_mut(|d| d.insert_temp(key, (pass, now, before)));
    // With nothing holding the keyboard: the window under the pointer, or
    // else the one on top (the last opened or clicked).
    now || before
        || (focused.is_none()
            && match ctx.pointer_hover_pos().and_then(|p| ctx.layer_id_at(p)) {
                Some(l) if l.order == egui::Order::Middle => l == layer,
                _ => ctx.memory(|m| m.areas().top_layer_id(egui::Order::Middle)) == Some(layer),
            })
}

/// Is the user working in the window or dialog being drawn?
pub fn in_use(ui: &egui::Ui) -> bool {
    ui.layer_id().order != egui::Order::Middle || ours(ui.ctx(), ui.layer_id())
}

/// [`enter`] for a window (not a modal dialog): only when it is the one
/// being used.
pub fn window_enter(ui: &egui::Ui, multiline: bool) -> bool {
    ours(ui.ctx(), ui.layer_id()) && enter(ui, multiline)
}

/// [`escape`] for a window.
pub fn window_escape(ui: &egui::Ui) -> bool {
    ours(ui.ctx(), ui.layer_id()) && escape(ui)
}

/// After a window was shown: should Escape close it? Only when it is the
/// window being used, and nothing inside it took the Escape already (a
/// form it cancelled, a menu it closed).
pub fn closes<R>(ctx: &egui::Context, shown: &Option<egui::InnerResponse<R>>) -> bool {
    shown.as_ref().is_some_and(|s| !covered(ctx, s.response.layer_id) && ours(ctx, s.response.layer_id))
        && escape_ctx(ctx)
}

/// Put the keyboard in `field` once its window has opened, unless something
/// else has it by then.
pub fn first_field(ui: &egui::Ui, field: &egui::Response) {
    let (ctx, key) = (ui.ctx(), field.id.with("first-field"));
    if ctx.memory(|m| !m.areas().visible_last_frame(&ui.layer_id())) {
        ctx.data_mut(|d| d.insert_temp(key, true));
        ctx.request_repaint();
    }
    // A dialog in front (the command search it was opened from) still takes
    // the keyboard.
    if ctx.memory(|m| m.top_modal_layer().is_none())
        && ctx.data_mut(|d| d.remove_temp::<bool>(key)).is_some()
        && ctx.memory(|m| m.focused().is_none())
    {
        field.request_focus();
    }
}

/// Is a window open?
pub fn any_window(ctx: &egui::Context) -> bool {
    ctx.memory(|m| m.areas().visible_layer_ids().iter().any(|l| l.order == egui::Order::Middle))
}

/// Narrower than this (in points) is a phone's screen: windows fill it.
pub const NARROW: f32 = 640.0;

/// Whether the screen is a phone's, upright or on its side. (The keyboard
/// over a tablet's does not make it one.)
pub fn narrow(ctx: &egui::Context) -> bool {
    ctx.content_rect().width() < NARROW || (crate::look::is_touch(ctx) && ctx.viewport_rect().height() < 480.0)
}

fn bars_id() -> egui::Id {
    egui::Id::new("bars-bottom")
}

/// Say where the bars at the top end; windows stay below.
pub fn set_bars_bottom(ctx: &egui::Context, y: f32) {
    let top = y - ctx.content_rect().min.y;
    ctx.data_mut(|d| d.insert_temp(bars_id(), top));
}

/// Windows on a phone: one fills the screen, like a page, and scrolls; its
/// close button stays. On a wider screen it only keeps off the tabs and the
/// line that names the server: those must stay in view.
pub trait FitScreen {
    fn fit_to_screen(self, ctx: &egui::Context) -> Self;
}

/// Where windows may be: below the bars, when there is room.
fn window_room(ctx: &egui::Context) -> egui::Rect {
    let mut room = ctx.content_rect();
    let top: f32 = ctx.data(|d| d.get_temp(bars_id())).unwrap_or(28.0);
    if room.height() - top > 300.0 {
        room.min.y += top;
    }
    room
}

/// The middle of a new window's top edge.
pub fn window_place(ctx: &egui::Context) -> egui::Pos2 {
    let room = window_room(ctx);
    room.center_top() + egui::vec2(0.0, (room.height() * 0.06).min(48.0))
}

impl FitScreen for egui::Window<'_> {
    fn fit_to_screen(self, ctx: &egui::Context) -> Self {
        if !narrow(ctx) {
            // In the middle at first, not over the connections and files.
            return self.constrain_to(window_room(ctx)).pivot(egui::Align2::CENTER_TOP).default_pos(window_place(ctx));
        }
        self.fixed_rect(ctx.content_rect().shrink(4.0)).collapsible(false).vscroll(true)
    }
}

/// Inside a modal dialog: no wider than the screen, so its text wraps on a
/// phone, nor than what reads well (a line or a text box would stretch it).
/// One that shows a file or a diff sets a width of its own after this.
fn fit_modal(ui: &mut egui::Ui) {
    ui.set_max_width(at_most(ui, 600.0));
}

/// A modal dialog that fits the screen: one too tall for it (a phone on its
/// side, or with its keyboard up) scrolls, so its buttons can be reached.
pub fn modal<R>(ctx: &egui::Context, id: egui::Id, body: impl FnOnce(&mut egui::Ui) -> R) -> egui::ModalResponse<R> {
    egui::Modal::new(id).show(ctx, |ui| {
        fit_modal(ui);
        let most = (ctx.content_rect().height() - 36.0).max(120.0);
        let body = |ui: &mut egui::Ui| {
            let got = body(ui);
            // The last row's edges are drawn just outside it.
            ui.add_space(3.0);
            got
        };
        egui::ScrollArea::vertical().max_height(most).min_scrolled_height(most).show(ui, body).inner
    })
}

/// The part of a dialog above its buttons: scrolls by itself where the screen
/// is too low for all of it, so the buttons ([`foot`], with the same `id`)
/// are always in view.
pub fn above<R>(ui: &mut egui::Ui, id: egui::Id, body: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let foot: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(60.0);
    let most = (ui.ctx().content_rect().height() - 64.0 - foot).max(90.0);
    let area = egui::ScrollArea::vertical().id_salt((id, "above")).auto_shrink([true, true]);
    area.max_height(most).min_scrolled_height(most).show(ui, body).inner
}

/// A dialog's buttons, below what [`above`] shows.
pub fn foot<R>(ui: &mut egui::Ui, id: egui::Id, body: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let got = ui.scope(body);
    let height = got.response.rect.height();
    if ui.data(|d| d.get_temp::<f32>(id)).is_none_or(|h| (h - height).abs() > 1.0) {
        ui.data_mut(|d| d.insert_temp(id, height));
        ui.ctx().request_repaint();
    }
    got.inner
}

/// A phone on its side: what is not needed to decide goes.
pub fn low(ctx: &egui::Context) -> bool {
    ctx.content_rect().height() < 480.0
}

/// A phone on its side with its keyboard up: a few lines are all there is.
pub fn very_low(ctx: &egui::Context) -> bool {
    crate::look::is_touch(ctx) && crate::look::keyboard_up(ctx) && ctx.content_rect().height() < 330.0
}

/// A menu's contents: scrolls where the screen is too low for all of it.
pub fn tall<R>(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let most = (ui.ctx().content_rect().height() - 24.0).max(120.0);
    egui::ScrollArea::vertical().max_height(most).min_scrolled_height(most).show(ui, body).inner
}

/// `width`, or less if the screen is narrower.
pub fn at_most(ui: &egui::Ui, width: f32) -> f32 {
    width.min((ui.ctx().content_rect().width() - 40.0).max(200.0))
}

/// A text box's width: `width`, or what there is room for on a phone
/// (leaving some for a button beside it, as "Browse…" often is).
pub fn field_width(ui: &egui::Ui, width: f32) -> f32 {
    width.min((ui.available_width() - 90.0).max(120.0))
}

/// "web-1, web-2, web-3 and 5 more", for naming what a change affects.
pub fn some_of(names: &[String], most: usize) -> String {
    let shown = names.iter().take(most).cloned().collect::<Vec<_>>().join(", ");
    match names.len().saturating_sub(most) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// "1 file", "3 files".
pub fn count(n: usize, one: &str) -> String {
    match (n, one.strip_suffix('y')) {
        (1, _) => format!("1 {one}"),
        (_, Some(stem)) if !stem.ends_with(['a', 'e', 'o']) => format!("{n} {stem}ies"),
        _ => format!("{n} {one}s"),
    }
}

/// How long ago `t` (seconds since the epoch) was: "5 minutes ago".
pub fn ago(t: i64) -> String {
    let s = (malasdoh_core::journal::now() - t).max(0) as usize;
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} ago", count(s / 60, "minute")),
        3600..86400 => format!("{} ago", count(s / 3600, "hour")),
        _ => format!("{} ago", count(s / 86400, "day")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keys_go_to_the_dialog_in_front() {
        for key in [egui::Key::Enter, egui::Key::Escape] {
            let mut got = (false, false);
            let used = |ui: &egui::Ui| super::enter(ui, false) || super::escape(ui);
            crate::testui::press(key, Default::default(), |ui| {
                // The review is drawn first, the question over it.
                egui::Modal::new("review".into()).show(ui.ctx(), |ui| got.0 |= used(ui));
                egui::Modal::new("question".into()).show(ui.ctx(), |ui| got.1 |= used(ui));
            });
            assert_eq!(got, (false, true), "{key:?}");
        }
    }

    #[test]
    fn counts_and_ages_read_naturally() {
        use super::{ago, count};
        assert_eq!(count(1, "file"), "1 file");
        assert_eq!(count(0, "file"), "0 files");
        assert_eq!(count(2, "copy"), "2 copies");
        assert_eq!(count(2, "day"), "2 days");
        let now = malasdoh_core::journal::now();
        assert_eq!(ago(now - 90), "1 minute ago");
        assert_eq!(ago(now - 7300), "2 hours ago");
    }
}
