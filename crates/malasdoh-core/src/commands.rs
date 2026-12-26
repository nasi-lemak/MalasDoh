//! Shell commands for file operations SFTP does not cover well: owner,
//! symlinks, archives and searching. Every argument is quoted; each builder
//! is tested on its own and against a real server.

use anyhow::{Result, bail};

use crate::sftp::{file_name, join, parent};
use crate::ssh::shell_quote as q;

/// `user`, `user:group` or `:group`, with the characters account names use.
pub fn check_owner(owner: &str) -> Result<()> {
    let ok = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    let (u, g) = owner.split_once(':').unwrap_or((owner, ""));
    if owner.is_empty()
        || (u.is_empty() && g.is_empty())
        || !ok(u)
        || !ok(g)
        || u.starts_with('-')
        || g.starts_with('-')
    {
        bail!("owner must look like user, user:group or :group");
    }
    Ok(())
}

/// Change owner; `-h` changes a symlink itself, not what it points to.
pub fn chown(paths: &[String], owner: &str, recursive: bool) -> Result<String> {
    check_owner(owner)?;
    if paths.is_empty() {
        bail!("nothing selected");
    }
    let r = if recursive { "-R " } else { "" };
    Ok(format!("chown -h {r}-- {} {}", q(owner), paths.iter().map(|p| q(p)).collect::<Vec<_>>().join(" ")))
}

/// Set the permissions of `files`, and of `dirs` with everything inside, to
/// `modes`: one for files, one for folders, either of which may be left as it
/// is. Links are left alone, and what they point to.
pub fn chmod_all(files: &[String], dirs: &[String], modes: [Option<u32>; 2]) -> String {
    let list = |l: &[String]| l.iter().map(|p| q(p)).collect::<Vec<_>>().join(" ");
    let [file, dir] = modes;
    let mut each = Vec::new();
    // `-H`: a link given by name is followed, as chmod does.
    let of_files = file.map(|m| format!("find -H {} -type f -exec chmod {m:o} {{}} +", list(dirs)));
    // Into a folder only once it can be entered; or, where the new mode ends
    // that, after all that is in it.
    let entered = dir.is_some_and(|m| m & 0o500 == 0o500);
    let of_dirs = dir.map(|m| match entered {
        // Not by find: on macOS it opens a folder before chmod has run on it.
        true => format!("sh -c {} sh {m:o} {}", q(OPEN_FOLDERS), list(dirs)),
        false => format!("find -H {} -depth -type d -exec chmod {m:o} {{}} +", list(dirs)),
    });
    if let Some(m) = file.filter(|_| !files.is_empty()) {
        // `--` first: after the mode, macOS and BSD take it for a file.
        each.push(format!("chmod -- {m:o} {}", list(files)));
    }
    if !dirs.is_empty() {
        let (first, then) = if entered { (of_dirs, of_files) } else { (of_files, of_dirs) };
        each.extend([first, then].into_iter().flatten());
    }
    // All of it, whatever fails; and that is said.
    format!("s=0; {}; exit $s", each.iter().map(|c| format!("{{ {c}; }} || s=1")).collect::<Vec<_>>().join("; "))
}

/// Sets the mode `$1` on the folders after it and all in them, each before
/// what is inside is looked for. In `sh`: zsh stops at a pattern that finds
/// nothing.
const OPEN_FOLDERS: &str = concat!(
    r#"m=$1; shift; s=0; each() { chmod -- "$m" "$1" || s=1; for d in "$1"/* "$1"/.[!.]* "$1"/..?*; do "#,
    r#"if [ -d "$d" ] && [ ! -L "$d" ]; then each "$d"; fi; done; }; "#,
    r#"for t; do each "$t"; done; exit $s"#,
);

/// A new symlink at `link` pointing to `target`. Never replaces anything.
pub fn symlink(target: &str, link: &str) -> Result<String> {
    if target.is_empty() || link.is_empty() {
        bail!("both the link and its target are needed");
    }
    Ok(format!("ln -s -- {} {}", q(target), q(link)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Archive {
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    Zip,
    /// A single gzip-compressed file.
    Gz,
}

impl Archive {
    /// The archive type from a file name, and the name without the suffix.
    pub fn detect(name: &str) -> Option<(Archive, &str)> {
        let lower = name.to_ascii_lowercase();
        for (suffix, kind) in [
            (".tar.gz", Archive::TarGz),
            (".tgz", Archive::TarGz),
            (".tar.bz2", Archive::TarBz2),
            (".tbz2", Archive::TarBz2),
            (".tar.xz", Archive::TarXz),
            (".txz", Archive::TarXz),
            (".tar", Archive::Tar),
            (".zip", Archive::Zip),
            (".gz", Archive::Gz),
        ] {
            if lower.ends_with(suffix) && lower.len() > suffix.len() {
                return Some((kind, &name[..name.len() - suffix.len()]));
            }
        }
        None
    }

    pub fn suffix(self) -> &'static str {
        match self {
            Archive::Tar => ".tar",
            Archive::TarGz => ".tar.gz",
            Archive::TarBz2 => ".tar.bz2",
            Archive::TarXz => ".tar.xz",
            Archive::Zip => ".zip",
            Archive::Gz => ".gz",
        }
    }
}

/// Unpack `archive` into a new folder next to it, named after it, so nothing
/// that exists is overwritten. A single `.gz` becomes the file without the
/// suffix, which must not exist yet. Returns (command, where it goes).
pub fn extract(archive: &str) -> Result<(String, String)> {
    let Some((kind, stem)) = Archive::detect(file_name(archive)) else {
        bail!("{} is not an archive this can unpack", file_name(archive));
    };
    let dest = join(&parent(archive), stem);
    let (a, d) = (q(archive), q(&dest));
    let cmd = match kind {
        // Checked, then written with noclobber; never deletes anything, so a
        // file that appeared in between is safe too.
        Archive::Gz => format!(
            "if [ -e {d} ]; then echo \"{} already exists\" >&2; exit 1; fi; set -C; gzip -dc -- {a} > {d}",
            file_name(&dest).replace(['"', '$', '`', '\\'], "_")
        ),
        Archive::Zip => format!("mkdir -- {d} && unzip -q {a} -d {d}"),
        _ => {
            let flag = match kind {
                Archive::TarGz => "z",
                Archive::TarBz2 => "j",
                Archive::TarXz => "J",
                _ => "",
            };
            format!("mkdir -- {d} && tar -x{flag}f {a} -C {d}")
        }
    };
    Ok((cmd, dest))
}

/// Pack `names` (in `dir`) into `dir/out`, refusing to replace a file.
pub fn create(dir: &str, names: &[String], out: &str, kind: Archive) -> Result<String> {
    if names.is_empty() {
        bail!("nothing selected");
    }
    if out.contains('/') || out.is_empty() {
        bail!("the archive name must not contain /");
    }
    let items = names.iter().map(|n| q(n)).collect::<Vec<_>>().join(" ");
    let o = q(out);
    let pack = match kind {
        Archive::Zip => format!("zip -q -r {o} -- {items}"),
        Archive::Gz => bail!("use .tar.gz to pack several items"),
        _ => {
            let flag = match kind {
                Archive::TarGz => "z",
                Archive::TarBz2 => "j",
                Archive::TarXz => "J",
                _ => "",
            };
            format!("tar -c{flag}f {o} -- {items}")
        }
    };
    Ok(format!(
        "cd {} || exit 1; if [ -e {o} ]; then echo \"{} already exists\" >&2; exit 1; fi; {pack}",
        q(dir),
        out.replace(['"', '$', '`', '\\'], "_")
    ))
}

/// Search for files under `dir`. `name` is a shell pattern matched without
/// case (`*.conf`; empty means any); `contains` limits to text files holding
/// that text (case-insensitive). Stays on one filesystem, gives up after a
/// minute, and lists at most `limit` + 1 paths (so the caller can tell the
/// list was cut). A name without wildcards may be anywhere in the file's name.
/// What it could not look at goes to stderr, for [`find_limits`].
pub fn find(dir: &str, name: &str, contains: &str, max_depth: Option<u32>, limit: usize) -> Result<String> {
    if dir.is_empty() {
        bail!("choose a folder to search");
    }
    if name.is_empty() && contains.is_empty() {
        bail!("give a name pattern or text to look for");
    }
    let part = format!("*{name}*");
    let name = if name.is_empty() || name.contains(['*', '?', '[']) { name } else { &part };
    let mut f = format!("find -H {} -xdev", q(dir));
    if let Some(d) = max_depth {
        f.push_str(&format!(" -maxdepth {d}"));
    }
    if !name.is_empty() {
        f.push_str(&format!(" -iname {}", q(name)));
    }
    if contains.is_empty() {
        f.push_str(" -print");
    } else {
        // -I skips binary files; the size cap keeps a search from reading logs
        // and databases for minutes.
        f.push_str(&format!(" -type f -size -10M -exec grep -l -I -i -F -- {} {{}} +", q(contains)));
    }
    Ok(format!(
        "[ -d {0} ] || {{ echo 'There is no such folder on this server, or it cannot be opened' >&2; exit 3; }}; \
         if command -v timeout >/dev/null 2>&1; then T='timeout 60'; else T=; fi; \
         {{ {{ {{ $T {f}; echo \"malasdoh=$?\" >&2; }} | head -n {1} >&3; }} 2>&1 | \
         awk '/^malasdoh=/ {{ s = $0; next }} {{ n++ }} END {{ print \"unread=\" n + 0; print s }}' >&2; }} 3>&1",
        q(dir),
        limit + 1
    ))
}

/// Why a search with [`find`] may have missed something, from its stderr.
pub fn find_limits(stderr: &str) -> Option<String> {
    let value = |key: &str| stderr.lines().find_map(|l| l.trim().strip_prefix(key)?.parse::<u64>().ok());
    let mut why = Vec::new();
    match value("unread=") {
        Some(0) => {}
        Some(1) => why.push("1 file or folder could not be read".to_string()),
        Some(n) => why.push(format!("{n} files and folders could not be read")),
        None => why.push("the server did not say whether it looked at everything".to_string()),
    }
    if value("malasdoh=") == Some(124) {
        why.push("the search was stopped after a minute".to_string());
    }
    (!why.is_empty()).then(|| why.join(", and "))
}

/// Follow a file as it grows, starting with its last `lines` lines. `-F`
/// keeps going across log rotation.
pub fn follow(path: &str, lines: u32) -> String {
    format!("exec tail -n {lines} -F -- {}", q(path))
}

fn absolute(p: &str) -> Result<()> {
    anyhow::ensure!(p.starts_with('/'), "{p} is not a full path");
    Ok(())
}

/// Move (or copy, with owner, mode and times) `paths` into the folder `to`.
/// A name that is taken there stops it before anything has moved.
pub fn relocate(paths: &[String], to: &str, copy: bool) -> Result<String> {
    absolute(to)?;
    for p in paths {
        absolute(p)?;
    }
    let all: Vec<String> = paths.iter().map(|p| q(p)).collect();
    let (to, all) = (q(to), all.join(" "));
    let act = if copy { "cp -Rp" } else { "mv" };
    Ok(format!(
        "d={to}; [ -d \"$d\" ] || {{ echo \"there is no folder $d\" >&2; exit 1; }}; \
         for f in {all}; do n=\"$d/${{f##*/}}\"; \
         if [ -e \"$n\" ] || [ -L \"$n\" ]; then echo \"$n is there already\" >&2; exit 1; fi; done; \
         for f in {all}; do {act} -- \"$f\" \"$d/\" || exit 1; done"
    ))
}

/// Copy `path` next to itself: `app.conf` as `app (copy).conf`.
pub fn duplicate(path: &str) -> Result<String> {
    absolute(path)?;
    let name = crate::sftp::file_name(path);
    let (stem, end) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let stem = crate::sftp::join(&crate::sftp::parent(path), stem);
    let (from, stem, end) = (q(path), q(&stem), q(end));
    Ok(format!(
        "s={stem}; e={end}; n=\"$s (copy)$e\"; i=2; \
         while [ -e \"$n\" ] || [ -L \"$n\" ]; do n=\"$s (copy $i)$e\"; i=$((i+1)); done; cp -Rp -- {from} \"$n\""
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[cfg(unix)]
    #[test]
    fn permissions_of_a_whole_folder() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = |n: &str| dir.path().join(n).display().to_string();
        let mode = |n: &str| std::fs::metadata(p(n)).unwrap().permissions().mode() & 0o7777;
        std::fs::create_dir_all(p("it's/deep")).unwrap();
        for f in ["it's/a", "it's/deep/b", "c", "outside"] {
            std::fs::write(p(f), "").unwrap();
            std::fs::set_permissions(p(f), std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        std::os::unix::fs::symlink(p("outside"), p("it's/link")).unwrap();
        let run = |modes| {
            let cmd = chmod_all(&[p("c")], &[p("it's")], modes);
            assert!(std::process::Command::new("sh").arg("-c").arg(&cmd).status().unwrap().success(), "{cmd}");
        };
        run([Some(0o640), Some(0o750)]);
        assert_eq!(
            [mode("it's"), mode("it's/deep"), mode("it's/a"), mode("it's/deep/b"), mode("c")],
            [0o750, 0o750, 0o640, 0o640, 0o640]
        );
        assert_eq!(mode("outside"), 0o600, "not through a link");
        run([None, Some(0o755)]);
        assert_eq!((mode("it's/deep"), mode("it's/a")), (0o755, 0o640));
        run([Some(0o600), Some(0o600)]);
        assert_eq!(mode("it's"), 0o600);
        run([Some(0o644), Some(0o755)]);
        assert_eq!((mode("it's/deep"), mode("it's/deep/b")), (0o755, 0o644));
        // Hidden ones and odd names too, but no folder behind a link.
        for d in ["it's/.hidden/..x/a b\n*", "elsewhere"] {
            std::fs::create_dir_all(p(d)).unwrap();
            std::fs::set_permissions(p(d), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::os::unix::fs::symlink(p("elsewhere"), p("it's/deep/away")).unwrap();
        run([None, Some(0o755)]);
        assert_eq!((mode("it's/.hidden/..x"), mode("it's/.hidden/..x/a b\n*")), (0o755, 0o755));
        assert_eq!(mode("elsewhere"), 0o700, "not through a link");
        // One that is refused is no success, whatever the rest did. (A chmod
        // that refuses this folder stands in for somebody else's.)
        std::fs::create_dir(p("bin")).unwrap();
        std::fs::write(p("bin/chmod"), "#!/bin/sh\ncase \"$*\" in *deep*) exit 1;; esac\n").unwrap();
        std::fs::set_permissions(p("bin/chmod"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", p("bin"), std::env::var("PATH").unwrap());
        for modes in [[None, Some(0o755)], [None, Some(0o600)]] {
            let cmd = chmod_all(&[], &[p("it's")], modes);
            let status = std::process::Command::new("sh").arg("-c").arg(&cmd).env("PATH", &path).status().unwrap();
            assert!(!status.success(), "{cmd}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn moving_and_copying_on_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let at = |n: &str| dir.path().join(n);
        let path = |n: &str| at(n).display().to_string();
        let run = |cmd: anyhow::Result<String>| {
            let out = std::process::Command::new("sh").arg("-c").arg(cmd.unwrap()).output().unwrap();
            (out.status.success(), String::from_utf8_lossy(&out.stderr).trim().to_string())
        };
        std::fs::create_dir_all(at("to/-d")).unwrap();
        for f in ["it's.conf", "-n", "b.conf", "to/b.conf"] {
            std::fs::write(at(f), f).unwrap();
        }
        // One name is taken: nothing is moved.
        let (ok, said) = run(relocate(&[path("-n"), path("b.conf")], &path("to"), false));
        assert!(!ok && said.contains("already"), "{said}");
        assert!(at("-n").exists() && std::fs::read(at("to/b.conf")).unwrap() == b"to/b.conf");
        assert_eq!(run(relocate(&[path("it's.conf"), path("-n")], &path("to/-d"), false)), (true, String::new()));
        assert!(at("to/-d/it's.conf").exists() && !at("-n").exists());
        assert_eq!(run(relocate(&[path("b.conf")], &path("to/-d"), true)), (true, String::new()));
        assert!(at("to/-d/b.conf").exists() && at("b.conf").exists());
        assert!(!run(relocate(&[path("b.conf")], &path("nowhere"), false)).0);
        // Next to it, under a name that is free.
        for want in ["b (copy).conf", "b (copy 2).conf"] {
            assert_eq!(run(duplicate(&path("b.conf"))), (true, String::new()));
            assert_eq!(std::fs::read(at(want)).unwrap(), b"b.conf");
        }
        assert_eq!(run(duplicate(&path("to"))), (true, String::new()));
        assert!(at("to (copy)/-d/-n").exists());
        assert!(relocate(&["relative".into()], "/x", false).is_err());
    }

    #[test]
    fn owners() {
        for ok in ["www-data", "root:root", ":adm", "deploy:"] {
            assert!(check_owner(ok).is_ok(), "{ok}");
        }
        for bad in ["", ":", "a b", "x;rm", "-R", "u:-g", "$(id)"] {
            assert!(check_owner(bad).is_err(), "{bad}");
        }
        assert_eq!(
            chown(&["/a b".into()], "www-data:www-data", true).unwrap(),
            "chown -h -R -- 'www-data:www-data' '/a b'"
        );
    }

    #[test]
    fn archives() {
        assert_eq!(Archive::detect("site.tar.gz"), Some((Archive::TarGz, "site")));
        assert_eq!(Archive::detect("Backup.TGZ"), Some((Archive::TarGz, "Backup")));
        assert_eq!(Archive::detect("x.zip"), Some((Archive::Zip, "x")));
        assert_eq!(Archive::detect("access.log.gz"), Some((Archive::Gz, "access.log")));
        assert_eq!(Archive::detect(".gz"), None);
        assert_eq!(Archive::detect("notes.txt"), None);

        let (cmd, dest) = extract("/srv/it's.tar.xz").unwrap();
        assert_eq!(dest, "/srv/it's");
        assert_eq!(cmd, r"mkdir -- '/srv/it'\''s' && tar -xJf '/srv/it'\''s.tar.xz' -C '/srv/it'\''s'");
        assert!(extract("/srv/notes.txt").is_err());

        let c = create("/srv", &["a".into(), "b c".into()], "out.tar.gz", Archive::TarGz).unwrap();
        assert!(c.ends_with("tar -czf 'out.tar.gz' -- 'a' 'b c'"), "{c}");
        assert!(create("/srv", &["a".into()], "../x.tar", Archive::Tar).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_search_says_what_it_could_not_see() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let mode = |p: &std::path::Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        for d in ["open", "shut"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
            std::fs::write(dir.path().join(d).join("a.conf"), "x").unwrap();
        }
        mode(dir.path(), 0o755);
        mode(&dir.path().join("shut"), 0o000);
        let root = std::fs::metadata(dir.path()).unwrap().uid() == 0;
        let at = |p: &str| dir.path().join(p).display().to_string();
        let run = |cmd: String| {
            let mut sh = std::process::Command::new("sh");
            // Root can read everything, so it asks as nobody.
            if root {
                sh.uid(65534);
            }
            let out = sh.arg("-c").arg(cmd).output().unwrap();
            (out.status.code(), String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap())
        };
        let (_, found, err) = run(find(&at(""), "conf", "", None, 10).unwrap());
        assert_eq!(found.lines().count(), 1, "{found}{err}");
        assert_eq!(find_limits(&err).as_deref(), Some("1 file or folder could not be read"), "{err}");
        let (_, found, err) = run(find(&at("open"), "nothing", "", None, 10).unwrap());
        assert_eq!((found.as_str(), find_limits(&err)), ("", None), "{err}");
        let (status, _, err) = run(find(&at("gone"), "a", "", None, 10).unwrap());
        assert_eq!(status, Some(3), "{err}");
        assert!(find_limits("unread=0\nmalasdoh=124").unwrap().contains("after a minute"));
        mode(&dir.path().join("shut"), 0o755);
    }

    #[test]
    fn searching() {
        let c = find("/etc", "*.conf", "", Some(3), 100).unwrap();
        assert!(c.contains("find -H '/etc' -xdev -maxdepth 3 -iname '*.conf' -print;"), "{c}");
        assert!(c.contains("head -n 101"), "{c}");
        assert!(find("/etc", "ngi", "", None, 10).unwrap().contains("-iname '*ngi*'"));
        let c = find("/etc", "", "listen 80", None, 10).unwrap();
        assert!(c.contains("-type f -size -10M -exec grep -l -I -i -F -- 'listen 80' {} +"), "{c}");
        assert!(find("/etc", "", "", None, 10).is_err());
        assert_eq!(follow("/var/log/x y.log", 200), "exec tail -n 200 -F -- '/var/log/x y.log'");
    }
}
