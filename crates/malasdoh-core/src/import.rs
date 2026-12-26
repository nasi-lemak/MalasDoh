//! Import saved sessions from PuTTY and WinSCP, so moving over is painless.
//!
//! Both keep a session as named fields (`HostName`, `PortNumber`,
//! `UserName`, `PublicKeyFile`, …): in the Windows registry, or in files
//! (`~/.putty/sessions/*` on Linux, `WinSCP.ini`). Each source is read into
//! fields, and [`from_fields`] turns them into a [`Profile`]. Saved passwords
//! are not imported.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::forward::{ForwardKind, ForwardSpec};
use crate::profile::{AuthMethod, Profile};
use crate::proxy::Proxy;

/// A saved session of another program.
#[derive(Debug, Clone)]
pub struct Found {
    pub profile: Profile,
    /// The SSH server it goes through (WinSCP's tunnel, PuTTY's SSH proxy).
    pub through: Option<Profile>,
    /// A way there that MalasDoh does not have: without it the connection
    /// would go directly, so this has to be said.
    pub lost: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Putty,
    WinScp,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Putty => "PuTTY",
            Source::WinScp => "WinSCP",
        }
    }
}

/// `%20` and friends, as both programs write names and paths.
pub fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = b.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A profile from one saved session, or `None` for something that is not an
/// SSH/SFTP session (FTP, Telnet, defaults, no host).
pub fn from_fields(source: Source, raw_name: &str, f: &HashMap<String, String>) -> Option<Found> {
    let name = unescape(raw_name);
    if name.is_empty() || name == "Default Settings" {
        return None;
    }
    let get = |k: &str| f.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());
    match source {
        Source::Putty => {
            if get("Protocol").is_some_and(|p| !p.eq_ignore_ascii_case("ssh")) {
                return None;
            }
        }
        Source::WinScp => {
            // 0 SCP, 1 SFTP with SCP fallback, 2 SFTP; 5 FTP, 6 WebDAV, 7 S3.
            if get("FSProtocol").is_some_and(|p| !matches!(p, "0" | "1" | "2")) {
                return None;
            }
        }
    }
    let mut host = unescape(get("HostName")?);
    let mut user = get("UserName").map(unescape).unwrap_or_default();
    // PuTTY accepts "user@host" in the host field.
    if let Some((u, h)) = host.clone().rsplit_once('@') {
        if user.is_empty() {
            user = u.to_string();
        }
        host = h.to_string();
    }
    let port = get("PortNumber").and_then(|p| p.parse().ok()).filter(|p| *p != 0).unwrap_or(22);
    // WinSCP folders are part of the name: "Customers/Acme/web-1".
    let (group, short) = match (source, name.rsplit_once('/')) {
        (Source::WinScp, Some((folder, n))) => (format!("WinSCP / {}", folder.replace('/', " / ")), n.to_string()),
        _ => (format!("Imported from {}", source.label()), name.clone()),
    };
    let mut p = Profile { name: short, group, host, port, user, ..Default::default() };
    if let Some(key) = get("PublicKeyFile") {
        p.auth = AuthMethod::Key { path: unescape(key) };
    }
    if source == Source::WinScp
        && let Some(dir) = get("RemoteDirectory")
    {
        p.start_dir = unescape(dir);
    }
    if source == Source::Putty {
        p.forwards = get("PortForwardings").map(putty_forwards).unwrap_or_default();
    }
    let (mut through, mut lost) = (None, None);
    let number = |k: &str| get(k).and_then(|v| v.parse::<u16>().ok());
    let jump = |host: String, port: Option<u16>, user: Option<&str>, key: Option<&str>| Profile {
        name: host.clone(),
        group: p.group.clone(),
        host,
        port: port.filter(|n| *n != 0).unwrap_or(22),
        user: user.map(unescape).unwrap_or_default(),
        auth: key.map_or(AuthMethod::Auto, |k| AuthMethod::Key { path: unescape(k) }),
        ..Default::default()
    };
    let proxy_host = get("ProxyHost").map(unescape).unwrap_or_default();
    let proxy_user = get("ProxyUsername").map(unescape).unwrap_or_default();
    match get("ProxyMethod").unwrap_or("0") {
        "0" => {}
        "2" if !proxy_host.is_empty() => {
            p.proxy = Proxy::Socks5 { host: proxy_host, port: number("ProxyPort").unwrap_or(1080), user: proxy_user };
        }
        "3" if !proxy_host.is_empty() => {
            p.proxy = Proxy::Http { host: proxy_host, port: number("ProxyPort").unwrap_or(8080), user: proxy_user };
        }
        "5" => {
            let command = get("ProxyLocalCommand").or(get("ProxyTelnetCommand")).map(unescape).unwrap_or_default();
            match proxy_command(&command) {
                Some(command) => p.proxy = Proxy::Command { command },
                None => lost = Some("a local proxy command".into()),
            }
        }
        // PuTTY: through another SSH server.
        "6" if source == Source::Putty && !proxy_host.is_empty() => {
            through = Some(jump(proxy_host, number("ProxyPort"), get("ProxyUsername"), None));
        }
        other => {
            let what = match other {
                "1" => "a SOCKS 4 proxy",
                "4" => "a Telnet proxy",
                "6" => "the system's proxy",
                _ => "a proxy",
            };
            lost = Some(what.into());
        }
    }
    if source == Source::WinScp
        && get("Tunnel").is_some_and(|t| t != "0")
        && let Some(host) = get("TunnelHostName").map(unescape)
    {
        // The proxy is then the way to the tunnel's server.
        let key = get("TunnelPublicKeyFile");
        let mut j = jump(host, number("TunnelPortNumber"), get("TunnelUserName"), key);
        j.proxy = std::mem::take(&mut p.proxy);
        through = Some(j);
    }
    Some(Found { profile: p, through, lost })
}

/// PuTTY's tunnels: `L8080=db:5432,R9000=localhost:90,D1080=`, each perhaps
/// with 4 or 6 (the kind of address) in front, and the address to listen on
/// before the port. They start with the connection, as there.
fn putty_forwards(text: &str) -> Vec<ForwardSpec> {
    let port_of = |s: &str| -> Option<(String, u16)> {
        let (host, port) = s.rsplit_once(':').unwrap_or(("", s));
        Some((host.trim_matches(['[', ']']).to_string(), port.parse().ok()?))
    };
    let one = |item: &str| -> Option<ForwardSpec> {
        let item = item.trim().trim_start_matches(['4', '6']);
        let kind = match item.chars().next()? {
            'L' => ForwardKind::Local,
            'R' => ForwardKind::Remote,
            'D' => ForwardKind::Dynamic,
            _ => return None,
        };
        let (from, to) = item[1..].split_once('=').unwrap_or((&item[1..], ""));
        let (bind_host, bind_port) = port_of(from)?;
        let mut f = ForwardSpec { kind, bind_port, auto_start: true, ..Default::default() };
        if !bind_host.is_empty() {
            f.bind_host = bind_host;
        }
        // PuTTY itself writes `D1080=`, some of its relatives `L1080=D`.
        if f.kind == ForwardKind::Local && to == "D" {
            f.kind = ForwardKind::Dynamic;
        }
        if f.kind != ForwardKind::Dynamic {
            (f.target_host, f.target_port) = port_of(to).filter(|(h, _)| !h.is_empty())?;
        }
        Some(f)
    };
    text.split(',').filter_map(one).collect()
}

/// PuTTY's proxy command in OpenSSH's terms, if it only uses what both have.
fn proxy_command(command: &str) -> Option<String> {
    let c = command.replace("%host", "%h").replace("%port", "%p").replace("%user", "%r");
    let known =
        |rest: &str| rest.starts_with(['h', 'p', 'r', '%']) && !rest.starts_with("proxy") && !rest.starts_with("pass");
    let fine = c.replace("%%", "").split('%').skip(1).all(known);
    (fine && !c.trim().is_empty()).then_some(c)
}

/// Adds what is not there yet, with the servers in between. Returns how many
/// were added, how many were there, and those whose way there was lost.
pub fn add(store: &mut crate::profile::ProfileStore, found: Vec<Found>, user: &str) -> (usize, usize, Vec<String>) {
    let (mut added, mut there, mut lost) = (0, 0, Vec::new());
    for Found { mut profile, through, lost: way } in found {
        if profile.user.is_empty() {
            profile.user = user.into();
        }
        let same_place = |e: &Profile, p: &Profile| e.host == p.host && e.port == p.port && e.user == p.user;
        let known = store.profiles.iter().any(|e| {
            same_place(e, &profile)
                && (e.name == profile.name
                    || (e.auth == profile.auth && e.proxy == profile.proxy && e.start_dir == profile.start_dir))
        });
        if known {
            there += 1;
            continue;
        }
        if let Some(mut j) = through {
            if j.user.is_empty() {
                j.user = user.into();
            }
            let id = match store.profiles.iter().find(|e| same_place(e, &j)) {
                Some(e) => Some(e.id),
                None => {
                    let id = j.id;
                    store.upsert(j).is_ok().then_some(id)
                }
            };
            match id {
                Some(id) => profile.jump = Some(id),
                None => lost.push(format!("{} (its tunnel)", profile.display_name())),
            }
        }
        let name = profile.display_name();
        if let Some(way) = &way {
            profile.notes = format!("Went through {way} in the program it was imported from.");
        }
        if store.upsert(profile).is_ok() {
            added += 1;
            if let Some(way) = way {
                lost.push(format!("{name} ({way})"));
            }
        }
    }
    (added, there, lost)
}

/// `[Sessions\name]` sections of a `WinSCP.ini`.
pub fn parse_winscp_ini(text: &str) -> Vec<Found> {
    let mut out = Vec::new();
    let mut current: Option<(String, HashMap<String, String>)> = None;
    let flush = |c: Option<(String, HashMap<String, String>)>, out: &mut Vec<Found>| {
        if let Some((name, fields)) = c
            && let Some(p) = from_fields(Source::WinScp, &name, &fields)
        {
            out.push(p);
        }
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            flush(current.take(), &mut out);
            current = section.strip_prefix("Sessions\\").map(|n| (n.to_string(), HashMap::new()));
        } else if let Some((k, v)) = line.split_once('=')
            && let Some((_, fields)) = &mut current
        {
            fields.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    flush(current, &mut out);
    out
}

/// One file from `~/.putty/sessions` (PuTTY on Linux and macOS).
pub fn parse_putty_file(file_name: &str, text: &str) -> Option<Found> {
    let fields = text
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    from_fields(Source::Putty, file_name, &fields)
}

pub fn putty_sessions_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.home_dir().join(".putty").join("sessions"))
}

/// Where WinSCP keeps its ini file when it is not using the registry.
pub fn winscp_ini_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        v.push(PathBuf::from(appdata).join("WinSCP.ini"));
    }
    v
}

pub fn read_putty_dir(dir: &Path) -> Result<Vec<Found>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let e = e?;
        if let Ok(text) = std::fs::read_to_string(e.path())
            && let Some(p) = parse_putty_file(&e.file_name().to_string_lossy(), &text)
        {
            out.push(p);
        }
    }
    Ok(out)
}

/// Sessions from PuTTY: the registry on Windows, `~/.putty/sessions`
/// elsewhere.
pub fn putty() -> Result<Vec<Found>> {
    #[cfg(windows)]
    {
        registry(Source::Putty, r"Software\SimonTatham\PuTTY\Sessions")
    }
    #[cfg(not(windows))]
    {
        match putty_sessions_dir() {
            Some(d) if d.is_dir() => read_putty_dir(&d),
            _ => Ok(Vec::new()),
        }
    }
}

/// Sessions from WinSCP: the registry (its default) on Windows, plus the
/// ini file in its usual place.
pub fn winscp() -> Result<Vec<Found>> {
    #[allow(unused_mut)]
    let mut out = Vec::new();
    #[cfg(windows)]
    out.extend(registry(Source::WinScp, r"Software\Martin Prikryl\WinSCP 2\Sessions")?);
    for p in winscp_ini_candidates() {
        if let Ok(text) = std::fs::read_to_string(&p) {
            out.extend(parse_winscp_ini(&text));
        }
    }
    Ok(out)
}

#[cfg(windows)]
fn registry(source: Source, path: &str) -> Result<Vec<Found>> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, REG_DWORD};
    let root = match RegKey::predef(HKEY_CURRENT_USER).open_subkey(path) {
        Ok(k) => k,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading HKCU\\{path}")),
    };
    let mut out = Vec::new();
    for name in root.enum_keys().filter_map(|k| k.ok()) {
        let Ok(key) = root.open_subkey(&name) else { continue };
        let mut fields = HashMap::new();
        for (k, v) in key.enum_values().filter_map(|x| x.ok()) {
            let value = if v.vtype == REG_DWORD && v.bytes.len() >= 4 {
                u32::from_le_bytes([v.bytes[0], v.bytes[1], v.bytes[2], v.bytes[3]]).to_string()
            } else {
                v.to_string()
            };
            fields.insert(k, value);
        }
        if let Some(p) = from_fields(source, &name, &fields) {
            out.push(p);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn putty_tunnels_come_along() {
        let t = "Protocol=ssh\nHostName=h\nPortForwardings=L8080=db.example:5432,4R127.0.0.1:9000=localhost:90,D1080=,L1081=D,Lx=y\n";
        let f = parse_putty_file("x", t).unwrap().profile.forwards;
        assert_eq!(f.len(), 4);
        assert_eq!((f[3].kind, f[3].bind_port), (ForwardKind::Dynamic, 1081));
        assert_eq!(
            (f[0].kind, f[0].bind_port, &*f[0].target_host, f[0].target_port),
            (ForwardKind::Local, 8080, "db.example", 5432)
        );
        assert_eq!(
            (f[1].kind, &*f[1].bind_host, f[1].bind_port, f[1].target_port),
            (ForwardKind::Remote, "127.0.0.1", 9000, 90)
        );
        assert_eq!((f[2].kind, f[2].bind_port, f[2].auto_start), (ForwardKind::Dynamic, 1080, true));
    }

    #[test]
    fn winscp_ini_sessions() {
        let ini = "[Configuration\\Interface]\nFoo=1\n\
            [Sessions\\Default%20Settings]\nHostName=x\n\
            [Sessions\\Customers/Acme/web%201]\nHostName=10.0.0.5\nPortNumber=2222\nUserName=deploy\n\
            PublicKeyFile=C:%5CUsers%5Cme%5Cacme.ppk\nRemoteDirectory=/var/www\n\
            [Sessions\\ftp-box]\nHostName=ftp.example\nFSProtocol=5\n\
            [Sessions\\plain]\nHostName=plain.example\n";
        let found = parse_winscp_ini(ini);
        assert_eq!(found.len(), 2, "{found:?}");
        let p = &found[0].profile;
        assert_eq!((p.name.as_str(), p.group.as_str()), ("web 1", "WinSCP / Customers / Acme"));
        assert_eq!((p.host.as_str(), p.port, p.user.as_str()), ("10.0.0.5", 2222, "deploy"));
        assert_eq!(p.auth, AuthMethod::Key { path: r"C:\Users\me\acme.ppk".into() });
        assert_eq!(p.start_dir, "/var/www");
        assert_eq!((found[1].profile.name.as_str(), found[1].profile.port), ("plain", 22));
    }

    #[test]
    fn the_way_there_comes_along() {
        let putty = |t: &str| parse_putty_file("x", &format!("Protocol=ssh\nHostName=db.example\n{t}")).unwrap();
        let f = putty("ProxyMethod=2\nProxyHost=px\nProxyPort=1081\nProxyUsername=me\n");
        assert_eq!(f.profile.proxy, Proxy::Socks5 { host: "px".into(), port: 1081, user: "me".into() });
        let f = putty("ProxyMethod=5\nProxyTelnetCommand=plink -nc %host:%port gw\n");
        assert_eq!(f.profile.proxy, Proxy::Command { command: "plink -nc %h:%p gw".into() });
        // With a password in it, or the proxy's own fields: not the same here.
        assert!(putty("ProxyMethod=5\nProxyTelnetCommand=nc %proxyhost %pass\n").lost.is_some());
        assert!(putty("ProxyMethod=1\nProxyHost=px\n").lost.unwrap().contains("SOCKS 4"));
        assert!(putty("ProxyMethod=0\nProxyHost=px\n").lost.is_none());

        let two = "[Sessions\\a]\nHostName=10.0.0.5\nTunnel=1\nTunnelHostName=gw\nTunnelUserName=hop\nTunnelPortNumber=2200\n\
            [Sessions\\b]\nHostName=10.0.0.6\nTunnel=1\nTunnelHostName=gw\nTunnelUserName=hop\nTunnelPortNumber=2200\n\
            [Sessions\\c]\nHostName=10.0.0.6\nPublicKeyFile=k2\nTunnel=0\nTunnelHostName=gw\n";
        let mut store = crate::profile::ProfileStore::default();
        assert_eq!(add(&mut store, parse_winscp_ini(two), "me"), (3, 0, vec![]));
        // One server in between for both, and the same place with another key is another connection.
        assert_eq!(store.profiles.len(), 4);
        let gw = store.profiles.iter().find(|p| p.host == "gw").unwrap();
        assert_eq!((gw.user.as_str(), gw.port), ("hop", 2200));
        let jumps: Vec<_> = store.profiles.iter().filter(|p| p.host != "gw").map(|p| p.jump == Some(gw.id)).collect();
        assert_eq!(jumps, [true, true, false]);
        // Once more: nothing new.
        assert_eq!(add(&mut store, parse_winscp_ini(two), "me"), (0, 3, vec![]));
    }

    #[test]
    fn putty_session_files() {
        let p = parse_putty_file("db%20primary", "Protocol=ssh\nHostName=admin@db.example\nPortNumber=22\n")
            .unwrap()
            .profile;
        assert_eq!((p.name.as_str(), p.host.as_str(), p.user.as_str()), ("db primary", "db.example", "admin"));
        assert_eq!(p.group, "Imported from PuTTY");
        assert!(parse_putty_file("router", "Protocol=telnet\nHostName=r\n").is_none());
        assert!(parse_putty_file("Default%20Settings", "HostName=x\n").is_none());
        assert!(parse_putty_file("empty", "Protocol=ssh\nHostName=\n").is_none());
    }
}
