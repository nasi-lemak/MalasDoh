//! Settings: how much the backups on this computer take, and clearing out the
//! old ones.

use egui::RichText;
use malasdoh_core::edit::{StoredBackups, stored_backups};
use malasdoh_core::sftp::human_size;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Backups older than this many days can be deleted together.
const DAYS: i64 = 90;

#[derive(Default)]
pub struct Backups {
    /// Counted in the background, once the settings are opened.
    found: Option<Arc<Mutex<Option<StoredBackups>>>>,
    asking: bool,
    /// What the last clearing out came to.
    said: Option<String>,
}

impl Backups {
    pub fn ui(&mut self, ui: &mut egui::Ui, root: &Path) {
        ui.label(RichText::new(format!("Backups of changed files: {}", root.display())).weak().small());
        let found = self.found.get_or_insert_with(|| {
            let slot = Arc::new(Mutex::new(None));
            let (to, root, ctx) = (slot.clone(), root.to_path_buf(), ui.ctx().clone());
            std::thread::spawn(move || {
                let before = time::OffsetDateTime::now_utc().unix_timestamp() - DAYS * 86_400;
                *to.lock().unwrap() = Some(stored_backups(&root, before));
                ctx.request_repaint();
            });
            slot
        });
        let Some(b) = found.lock().unwrap().clone() else {
            ui.label(RichText::new("Counting…").weak().small());
            return;
        };
        let old: u64 = b.old.iter().map(|(_, n)| n).sum();
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("{}, {}", crate::dlg::count(b.files, "backup"), human_size(b.bytes)));
            if !b.old.is_empty() && ui.button(format!("Delete those over {DAYS} days old…")).clicked() {
                self.asking = true;
            }
        });
        if let Some(s) = &self.said {
            ui.label(s);
        }
        if !self.asking {
            return;
        }
        let n = crate::dlg::count(b.old.len(), "backup");
        let shown = crate::dlg::modal(ui.ctx(), egui::Id::new("old-backups"), |ui| {
            ui.label(RichText::new(format!("Delete {n} for good?")).strong());
            ui.label(format!(
                "{} made more than {DAYS} days ago. The newest backup of each file is kept. Changes that need a \
                 deleted one can no longer be undone from the change journal.",
                human_size(old)
            ));
            ui.horizontal(|ui| {
                if ui.add(crate::look::danger(ui, format!("Delete {n}"))).clicked() {
                    let failed = b.old.iter().filter(|(p, _)| std::fs::remove_file(p).is_err()).count();
                    self.said = Some(match failed {
                        0 => format!("Deleted {n}."),
                        f => format!("Deleted {}; {f} could not be deleted.", b.old.len() - f),
                    });
                    self.found = None;
                    self.asking = false;
                }
                if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                    self.asking = false;
                }
            });
        });
        if shown.should_close() {
            self.asking = false;
        }
    }
}
