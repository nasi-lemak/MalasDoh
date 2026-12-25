//! Reading MalasDoh's own files. One that cannot be read (edited by hand, or
//! written by a newer version) is not treated as if it were empty: what can
//! be read is, and the file is kept before anything saves over it.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

/// A file, or part of one, that could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub path: PathBuf,
    /// The copy made of it as it was. `None`: no copy could be made.
    pub kept: Option<PathBuf>,
    pub error: String,
    /// The entries left out, by name; empty when nothing could be read.
    pub left_out: Vec<String>,
}

/// Whether what is wrong may be quoted: not from files that can hold keys.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Quote {
    Yes,
    No,
}

/// The whole file, or the defaults if there is none or it is unreadable.
pub fn read<T: DeserializeOwned + Default>(path: &Path, quote: Quote, problems: &mut Vec<Unreadable>) -> T {
    let Some(text) = text(path, problems) else { return T::default() };
    toml::from_str(&text).unwrap_or_else(|e| {
        problems.push(unreadable(path, describe(&e, &text, quote), Vec::new()));
        T::default()
    })
}

/// The `[[key]]` entries of a file. One that cannot be read does not take
/// the others with it.
pub fn read_list<T: DeserializeOwned>(path: &Path, key: &str, quote: Quote, problems: &mut Vec<Unreadable>) -> Vec<T> {
    let Some(text) = text(path, problems) else { return Vec::new() };
    let mut table: toml::Table = match toml::from_str(&text) {
        Ok(t) => t,
        Err(e) => {
            problems.push(unreadable(path, describe(&e, &text, quote), Vec::new()));
            return Vec::new();
        }
    };
    let entries = match table.remove(key) {
        None => return Vec::new(),
        Some(toml::Value::Array(a)) => a,
        Some(_) => {
            problems.push(unreadable(path, format!("\"{key}\" is not a list"), Vec::new()));
            return Vec::new();
        }
    };
    let (mut read, mut left_out, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    for (n, v) in entries.into_iter().enumerate() {
        let name = v.get("name").and_then(|n| n.as_str()).filter(|n| !n.trim().is_empty());
        let name = name.map(str::to_string).unwrap_or_else(|| format!("entry {}", n + 1));
        match v.try_into::<T>() {
            Ok(t) => read.push(t),
            Err(e) => {
                errors.push(match quote {
                    Quote::Yes => format!("{name}: {}", e.message()),
                    Quote::No => format!("{name}: not in a form this version reads"),
                });
                left_out.push(name);
            }
        }
    }
    if !left_out.is_empty() {
        problems.push(unreadable(path, errors.join("\n"), left_out));
    }
    read
}

fn text(path: &Path, problems: &mut Vec<Unreadable>) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            problems.push(unreadable(path, e.to_string(), Vec::new()));
            None
        }
    }
}

/// Without the line itself, which toml would show.
fn describe(e: &toml::de::Error, text: &str, quote: Quote) -> String {
    let line = e.span().map(|s| text.as_bytes()[..s.start.min(text.len())].iter().filter(|b| **b == b'\n').count() + 1);
    let what = if quote == Quote::Yes { e.message() } else { "not in a form this version reads" };
    match line {
        Some(n) => format!("line {n}: {what}"),
        None => what.to_string(),
    }
}

fn unreadable(path: &Path, error: String, left_out: Vec<String>) -> Unreadable {
    tracing::warn!("{} could not be read: {error}", path.display());
    Unreadable { path: path.to_path_buf(), kept: keep(path), error, left_out }
}

/// A copy next to the file, `profiles.toml.unreadable`, or numbered when
/// there is a different one already.
fn keep(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let now = std::fs::read(path).ok();
    for n in 1..100 {
        let to = path.with_file_name(match n {
            1 => format!("{name}.unreadable"),
            n => format!("{name}.unreadable-{n}"),
        });
        if to.exists() {
            // The same file at the last start.
            if now.is_some() && std::fs::read(&to).ok() == now {
                return Some(to);
            }
            continue;
        }
        // A link does when the contents cannot be read: saving replaces the
        // file, it does not write into it.
        return (std::fs::copy(path, &to).is_ok() || {
            let _ = std::fs::remove_file(&to);
            std::fs::hard_link(path, &to).is_ok()
        })
        .then_some(to);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Profile, ProfileStore};

    #[test]
    fn one_bad_connection_does_not_lose_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.toml");
        let text = "[[profile]]\nname = \"a\"\nhost = \"a\"\n[[profile]]\nname = \"b\"\nhost = \"b\"\nproxy = { kind = \
                    \"from_the_future\" }\n[[profile]]\nname = \"c\"\nhost = \"c\"\n";
        std::fs::write(&path, text).unwrap();
        let mut problems = Vec::new();
        let store = ProfileStore::load(&path, &mut problems);
        assert_eq!(store.profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["a", "c"]);
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].left_out, ["b"]);
        // Saving what was read leaves the original in the copy.
        store.save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(problems[0].kept.as_ref().unwrap()).unwrap(), text);
        // Read again: nothing is wrong any more.
        let mut problems = Vec::new();
        assert_eq!(ProfileStore::load(&path, &mut problems).profiles.len(), 2);
        assert!(problems.is_empty());
    }

    #[test]
    fn a_broken_file_is_kept_once_and_never_quoted_when_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wireguard.toml");
        std::fs::write(&path, "[[tunnel]]\nname = \"x\"\nconfig = \"PrivateKey = SECRET\nmore\"\n").unwrap();
        for _ in 0..2 {
            let mut problems = Vec::new();
            let l: Vec<Profile> = read_list(&path, "tunnel", Quote::No, &mut problems);
            assert!(l.is_empty());
            assert!(problems[0].error.starts_with("line "), "{}", problems[0].error);
            assert!(!problems[0].error.contains("SECRET"));
            assert_eq!(problems[0].kept, Some(dir.path().join("wireguard.toml.unreadable")));
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        // A different one gets a name of its own.
        std::fs::write(&path, "nonsense").unwrap();
        let mut problems = Vec::new();
        let _: Vec<Profile> = read_list(&path, "tunnel", Quote::No, &mut problems);
        assert_eq!(problems[0].kept, Some(dir.path().join("wireguard.toml.unreadable-2")));
    }

    #[test]
    fn no_file_is_no_problem() {
        let mut problems = Vec::new();
        assert!(ProfileStore::load(Path::new("/nonexistent/x.toml"), &mut problems).profiles.is_empty());
        assert!(problems.is_empty());
    }
}
