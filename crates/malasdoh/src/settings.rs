//! User preferences, in `settings.toml`.

use std::path::Path;

use anyhow::{Context, Result};
use malasdoh_core::AppPaths;
use malasdoh_core::validate::{ValidationRule, builtin_rules};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The size of everything, 1.0 being the system's.
    pub scale: f32,
    pub terminal_font_size: f32,
    pub editor_font_size: f32,
    /// Show the diff and ask before every save.
    pub review_before_save: bool,
    /// Command for "Open in external editor". `{file}` is replaced by the path;
    /// without it the path is appended. Empty means the system default.
    pub external_editor: String,
    /// Colours of the whole app: a theme's name (see `look.rs`), or
    /// "Follow system". Empty only in files from before themes, which had
    /// `dark_mode` instead.
    pub ui_theme: String,
    /// With "Follow system": the themes for the system's dark and light mode.
    pub system_dark_theme: String,
    pub system_light_theme: String,
    /// "#rrggbb" in place of the theme's accent colour; empty: the theme's.
    pub accent: String,
    /// Before themes: dark (true) or light. Read once, to choose a theme.
    #[serde(skip_serializing)]
    pub dark_mode: Option<bool>,
    /// Ask before deleting remote files.
    pub confirm_delete: bool,
    /// Terminal colours, by name (see `themes.rs`), or "Same as the app".
    pub terminal_theme: String,
    /// A TTF/OTF file used for the terminal and editor. Empty: the built-in
    /// monospace font.
    pub mono_font_file: String,
    /// Copy text to the clipboard as soon as it is selected in a terminal.
    pub copy_on_select: bool,
    /// Ask before pasting several lines into a shell.
    pub confirm_paste: bool,
    /// Ctrl+V pastes in a terminal. Off: it goes to the program.
    pub ctrl_v_pastes: bool,
    /// Alt (Option) makes a program's shortcuts, rather than characters.
    pub alt_is_meta: bool,
    /// Right click in a terminal opens a menu. Off: it copies the selection,
    /// or pastes, at once (PuTTY style), which is all it did before 0.2: a
    /// file that does not say is from then, and keeps that.
    #[serde(default)]
    pub right_click_menu: bool,
    /// Reconnect to what was open last time when MalasDoh starts. Off: the
    /// start screen offers it instead.
    pub reopen_on_start: bool,
    /// Phones: ask for the fingerprint, face or PIN on start and after a
    /// while away.
    pub app_lock: bool,
    /// Config checks run when saving matching files; first match wins.
    pub validation_rules: Vec<ValidationRule>,
    /// Names of the built-in checks this settings file has been offered, so
    /// checks added in later versions are added once, and deleted ones stay
    /// deleted. Empty in files written before it existed.
    #[serde(default)]
    pub builtin_rules_seen: Vec<String>,
    /// Uploads, downloads and folder sync.
    pub transfer: malasdoh_core::transfer::TransferOptions,
}

/// `settings.toml` on the first start: only what differs from what a file
/// without it means. The other defaults stay free to change.
const NEW_INSTALLATION: &str = "right_click_menu = true\n";

impl Default for Settings {
    fn default() -> Self {
        Self {
            scale: 1.0,
            terminal_font_size: 14.0,
            editor_font_size: 14.0,
            review_before_save: true,
            external_editor: String::new(),
            ui_theme: "Dark".into(),
            system_dark_theme: "Dark".into(),
            system_light_theme: "Light".into(),
            accent: String::new(),
            dark_mode: None,
            confirm_delete: true,
            reopen_on_start: false,
            app_lock: false,
            terminal_theme: crate::look::SAME_AS_APP.into(),
            mono_font_file: String::new(),
            copy_on_select: false,
            confirm_paste: true,
            ctrl_v_pastes: true,
            // Option types characters on a Mac: @ and [ on some keyboards.
            alt_is_meta: !cfg!(target_os = "macos"),
            right_click_menu: true,
            validation_rules: builtin_rules(),
            builtin_rules_seen: builtin_rules().into_iter().map(|r| r.name).collect(),
            transfer: Default::default(),
        }
    }
}

impl Settings {
    pub fn load(paths: &AppPaths, problems: &mut Vec<malasdoh_core::store::Unreadable>) -> Self {
        let path = paths.settings_file();
        let (used, before) = (paths.used_before(), problems.len());
        let mut s: Self = malasdoh_core::store::read(&path, malasdoh_core::store::Quote::Yes, problems);
        if !used {
            // Written down now: the next start finds connections, and could
            // not tell this from an older installation.
            if let Err(e) = malasdoh_core::paths::write_atomic(&path, NEW_INSTALLATION.as_bytes()) {
                tracing::warn!("could not write {}: {e:#}", path.display());
            }
        } else if !path.exists() || problems.len() > before {
            // Used before, and nothing says which it was: as it was then.
            s.right_click_menu = false;
        }
        s.add_new_builtin_rules();
        s.choose_theme_from_dark_mode();
        s
    }

    /// A settings file from before themes: its "Dark mode" becomes the Dark
    /// or Light theme, and a dark terminal left at the old default follows
    /// the app (which looks the same).
    fn choose_theme_from_dark_mode(&mut self) {
        if !self.ui_theme.is_empty() && self.dark_mode.is_none() {
            return;
        }
        let dark = self.dark_mode.take().unwrap_or(true);
        if self.ui_theme.is_empty() || self.ui_theme == "Dark" {
            self.ui_theme = if dark { "Dark" } else { "Light" }.into();
            if dark && self.terminal_theme == "Tomorrow Night" {
                self.terminal_theme = crate::look::SAME_AS_APP.into();
            }
        }
    }

    /// Add built-in checks that are newer than this settings file.
    fn add_new_builtin_rules(&mut self) {
        // Files from before the list was kept had been offered these.
        const FIRST: &[&str] = &[
            "sudoers",
            "sshd (main config)",
            "sshd (drop-in)",
            "nginx",
            "Apache",
            "HAProxy",
            "BIND",
            "systemd unit",
            "fstab",
            "Caddy",
            "JSON syntax",
            "TOML syntax",
            "YAML syntax",
        ];
        if self.builtin_rules_seen.is_empty() {
            self.builtin_rules_seen = FIRST.iter().map(|s| s.to_string()).collect();
        }
        for r in builtin_rules() {
            if self.builtin_rules_seen.contains(&r.name) {
                continue;
            }
            self.builtin_rules_seen.push(r.name.clone());
            if !self.validation_rules.iter().any(|x| x.name == r.name) {
                self.validation_rules.push(r);
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("encoding settings")?;
        malasdoh_core::paths::write_atomic(path, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_builtin_checks_are_added_once() {
        // An older file: no list, and the user deleted the nginx rule.
        let mut s = Settings::default();
        s.builtin_rules_seen.clear();
        s.validation_rules.retain(|r| r.name != "nginx" && r.name != "PostgreSQL");
        s.add_new_builtin_rules();
        assert!(s.validation_rules.iter().any(|r| r.name == "PostgreSQL"));
        assert!(!s.validation_rules.iter().any(|r| r.name == "nginx"));
        // Deleting it afterwards sticks.
        s.validation_rules.retain(|r| r.name != "PostgreSQL");
        s.add_new_builtin_rules();
        assert!(!s.validation_rules.iter().any(|r| r.name == "PostgreSQL"));
    }

    #[test]
    fn a_new_installation_gets_the_terminal_menu() {
        let dir = tempfile::tempdir().unwrap();
        // The folder need not be there yet.
        let paths = AppPaths::rooted(dir.path().join("MalasDoh"));
        let first = Settings::load(&paths, &mut Vec::new());
        assert_eq!(first, Settings::default());
        assert!(first.right_click_menu);
        // Still so once there are connections and no setting was changed.
        std::fs::write(paths.profiles_file(), "").unwrap();
        let mut again = Settings::load(&paths, &mut Vec::new());
        assert!(again.right_click_menu);
        // The rest is as on the first start (the checks seen, in any order).
        assert_eq!(again.builtin_rules_seen.len(), first.builtin_rules_seen.len());
        again.builtin_rules_seen.clone_from(&first.builtin_rules_seen);
        assert_eq!(again, first);
        // Turned off, it stays off.
        Settings { right_click_menu: false, ..first }.save(&paths.settings_file()).unwrap();
        assert!(!Settings::load(&paths, &mut Vec::new()).right_click_menu);
    }

    #[test]
    fn an_older_installation_keeps_right_click_paste() {
        let new = || {
            let dir = tempfile::tempdir().unwrap();
            let paths = AppPaths::rooted(dir.path().to_path_buf());
            (dir, paths)
        };
        let load = |paths: &AppPaths| Settings::load(paths, &mut Vec::new());

        // Settings from 0.1, which had no such key. Everything else is kept.
        let (_dir, paths) = new();
        let old = Settings { copy_on_select: true, terminal_font_size: 17.0, ..Default::default() };
        let text = toml::to_string(&old).unwrap().replace("right_click_menu = true\n", "");
        assert!(!text.contains("right_click_menu"));
        std::fs::write(paths.settings_file(), text).unwrap();
        let kept = Settings { right_click_menu: false, ..old };
        assert_eq!(load(&paths), kept);
        // Saved for another reason, still so; and the menu can be chosen.
        kept.save(&paths.settings_file()).unwrap();
        assert_eq!(load(&paths), kept);
        Settings { right_click_menu: true, ..kept }.save(&paths.settings_file()).unwrap();
        assert!(load(&paths).right_click_menu);

        // 0.1 wrote no settings until one was changed: the connections (or
        // the host keys, in another folder) tell.
        let (_dir, paths) = new();
        std::fs::write(paths.profiles_file(), "").unwrap();
        for _ in 0..2 {
            assert!(!load(&paths).right_click_menu);
        }
        let (dir, _) = new();
        let paths = AppPaths { config_dir: dir.path().join("config"), data_dir: dir.path().join("data") };
        std::fs::create_dir(&paths.data_dir).unwrap();
        std::fs::write(paths.known_hosts_file(), "").unwrap();
        assert!(!load(&paths).right_click_menu);

        // Settings that cannot be read are not taken for a new installation,
        // and are left as they are.
        let (_dir, paths) = new();
        std::fs::write(paths.settings_file(), "right_click_menu = \"what\"").unwrap();
        let mut problems = Vec::new();
        assert!(!Settings::load(&paths, &mut problems).right_click_menu);
        assert_eq!(problems.len(), 1);
        assert!(std::fs::read_to_string(paths.settings_file()).unwrap().contains("what"));
    }

    #[test]
    fn dark_mode_from_before_themes_becomes_a_theme() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(dir.path().to_path_buf());
        let path = paths.settings_file();
        let old = Settings { terminal_theme: "Tomorrow Night".into(), ..Default::default() };
        let text = toml::to_string(&old).unwrap().replace("ui_theme = \"Dark\"\n", "");
        // Dark, with the old default terminal: looks the same as before.
        std::fs::write(&path, format!("dark_mode = true\n{text}")).unwrap();
        let s = Settings::load(&paths, &mut Vec::new());
        assert_eq!((s.ui_theme.as_str(), s.terminal_theme.as_str()), ("Dark", crate::look::SAME_AS_APP));
        // Light keeps its terminal colours.
        std::fs::write(&path, format!("dark_mode = false\n{text}")).unwrap();
        let s = Settings::load(&paths, &mut Vec::new());
        assert_eq!((s.ui_theme.as_str(), s.terminal_theme.as_str()), ("Light", "Tomorrow Night"));
        // Saved again, the old key is gone and the theme stays.
        s.save(&path).unwrap();
        let again = std::fs::read_to_string(&path).unwrap();
        assert!(!again.contains("dark_mode") && again.contains("ui_theme = \"Light\""), "{again}");
        assert_eq!(Settings::load(&paths, &mut Vec::new()).ui_theme, "Light");
    }
}
