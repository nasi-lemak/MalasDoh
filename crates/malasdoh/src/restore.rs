//! What was open last time: connections, their folders, open files and
//! terminals, so the next start can pick up where you left off.
//!
//! Only paths are kept, never file contents or unsaved edits.

use std::path::{Path, PathBuf};

use malasdoh_core::profile::ProfileId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastSession {
    pub tabs: Vec<Tab>,
    /// Index into `tabs` of the tab that was in front.
    pub active: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub profile: ProfileId,
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub files: Vec<OpenFile>,
    #[serde(default = "one")]
    pub terminals: usize,
    /// The local pane's folder, if it was open.
    #[serde(default)]
    pub local_dir: Option<PathBuf>,
    /// Lasting terminals (tmux sessions) to go back into.
    #[serde(default)]
    pub lasting: Vec<String>,
}

fn one() -> usize {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenFile {
    pub path: String,
    #[serde(default)]
    pub sudo: bool,
}

impl LastSession {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    /// Drop tabs whose connection no longer exists.
    pub fn retain_profiles(&mut self, exists: impl Fn(ProfileId) -> bool) {
        let active = self.active.and_then(|i| self.tabs.get(i)).map(|t| t.profile);
        self.tabs.retain(|t| exists(t.profile));
        self.active = active.and_then(|p| self.tabs.iter().position(|t| t.profile == p));
    }
}

/// Connections used lately, the last one first, for the start page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Recent {
    pub ids: Vec<ProfileId>,
}

/// How many are kept: more than are shown, as some may be deleted.
const RECENT: usize = 20;

impl Recent {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        malasdoh_core::paths::write_atomic(path, toml::to_string(self)?.as_bytes())
    }

    /// `id` was just used. Returns whether that changed anything.
    pub fn used(&mut self, id: ProfileId) -> bool {
        if self.ids.first() == Some(&id) {
            return false;
        }
        self.ids.retain(|x| *x != id);
        self.ids.insert(0, id);
        self.ids.truncate(RECENT);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_keeps_the_last_used_first() {
        let ids: Vec<ProfileId> = (0..RECENT + 5).map(|_| ProfileId::new()).collect();
        let mut r = Recent::default();
        assert!(ids.iter().all(|id| r.used(*id)));
        assert_eq!((r.ids.len(), r.ids[0]), (RECENT, ids[RECENT + 4]));
        assert!(!r.used(r.ids[0]));
        let third = r.ids[2];
        assert!(r.used(third));
        assert_eq!((r.ids.len(), r.ids[0]), (RECENT, third));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent.toml");
        r.save(&path).unwrap();
        assert_eq!(Recent::load(&path), r);
    }

    #[test]
    fn round_trip_and_missing_profiles() {
        let (a, b) = (ProfileId::new(), ProfileId::new());
        let mut s = LastSession {
            tabs: vec![
                Tab {
                    profile: a,
                    dir: "/srv".into(),
                    files: vec![],
                    terminals: 2,
                    local_dir: None,
                    lasting: vec!["malasdoh-ab12cd".into()],
                },
                Tab {
                    profile: b,
                    dir: "/etc".into(),
                    files: vec![OpenFile { path: "/etc/hosts".into(), sudo: true }],
                    terminals: 1,
                    local_dir: Some("/home/me".into()),
                    lasting: vec![],
                },
            ],
            active: Some(1),
        };
        let back: LastSession = toml::from_str(&s.to_toml()).unwrap();
        assert_eq!(back, s);
        s.retain_profiles(|p| p == b);
        assert_eq!((s.tabs.len(), s.active), (1, Some(0)));
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(LastSession::load(&dir.path().join("missing.toml")), LastSession::default());
    }
}
