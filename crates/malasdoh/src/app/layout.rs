//! How the window is divided: which side panels show and how wide they are,
//! the same for every connection and kept between runs.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Layout {
    pub show_connections: bool,
    pub show_files: bool,
    /// Widths, in points.
    pub connections: f32,
    pub files: f32,
    pub local: f32,
    /// One terminal or file over the whole window, for now: not kept.
    #[serde(skip)]
    pub maximised: bool,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            show_connections: true,
            show_files: true,
            connections: 230.0,
            files: 330.0,
            local: 300.0,
            maximised: false,
        }
    }
}

impl Layout {
    pub fn load(path: &Path) -> Self {
        let mut l: Self = std::fs::read_to_string(path).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default();
        let d = Self::default();
        // A width that would hide the panel, or everything else.
        for (w, default) in [(&mut l.connections, d.connections), (&mut l.files, d.files), (&mut l.local, d.local)] {
            if !(80.0..=1200.0).contains(w) {
                *w = default;
            }
        }
        l
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        malasdoh_core::paths::write_atomic(path, toml::to_string(self)?.as_bytes())
    }

    /// A side panel as wide as `width`, which follows when it is dragged.
    /// Never so wide that nothing is left for the rest.
    pub fn side(ui: &mut egui::Ui, id: &'static str, width: &mut f32, body: impl FnOnce(&mut egui::Ui)) {
        let room = ui.available_width();
        let most = (room - 260.0).max(120.0);
        let want = width.min(most);
        // When the window changes size the panel goes back to its own width:
        // being squeezed by a small window is not a choice to remember.
        let key = egui::Id::new(("side-room", id));
        let steady = ui.data(|d| d.get_temp::<f32>(key)).is_some_and(|r| (r - room).abs() < 0.5);
        ui.data_mut(|d| d.insert_temp(key, room));
        let range = if steady { 120.0..=most } else { want..=want };
        let shown = egui::Panel::left(id).resizable(true).default_size(want).size_range(range).show(ui, body);
        let w = shown.response.rect.width().round();
        if steady && w < most - 1.0 {
            *width = w;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_between_runs_but_not_maximised() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("layout.toml");
        assert_eq!(Layout::load(&path), Layout::default());
        let l = Layout { files: 412.0, show_files: false, maximised: true, ..Default::default() };
        l.save(&path).unwrap();
        assert_eq!(Layout::load(&path), Layout { maximised: false, ..l });
        std::fs::write(&path, "files = 3.0\nconnections = 90000.0\n").unwrap();
        assert_eq!(Layout::load(&path), Layout::default());
    }
}
