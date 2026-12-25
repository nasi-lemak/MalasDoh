//! A server as people type or paste it: `user@host`, `user@host:2222`,
//! `ssh://user@host:2222`, or a whole `ssh -p 2222 -i key user@host` command.

use crate::profile::{AuthMethod, Profile};

/// What was typed. Empty or `None`: not said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Destination {
    pub user: String,
    pub host: String,
    pub port: Option<u16>,
    /// `-i`
    pub key: Option<String>,
    /// `-A`
    pub forward_agent: bool,
    /// `-C`
    pub compression: bool,
    /// Parts of an ssh command that were understood but not taken over
    /// (`-J bastion`, `-L …`, a command to run), to tell the user about.
    pub ignored: Vec<String>,
}

/// ssh options that take a value (from ssh(1)).
const WITH_VALUE: &str = "BbcDEeFIiJLlmOoPpQRSWw";

/// Read `text`; `None` if it is not a server (more words than a host, a bad
/// port, no host).
pub fn parse(text: &str) -> Option<Destination> {
    let text = text.trim();
    match text.split_once(char::is_whitespace) {
        Some(("ssh", rest)) => command(&words(rest)?),
        Some(_) => None,
        None => address(text),
    }
}

/// Is `text` more than a plain host name: does it say a user or a port, or
/// is it an ssh command?
pub fn says_more_than_host(text: &str) -> bool {
    parse(text).is_some_and(|d| d.host != text.trim())
}

/// `[user@]host[:port]`, with or without `ssh://`.
fn address(text: &str) -> Option<Destination> {
    let text = text.strip_prefix("ssh://").map(|t| t.trim_end_matches('/')).unwrap_or(text);
    // The last @: a user name may hold one (user@domain@host).
    let (user, rest) = text.rsplit_once('@').unwrap_or(("", text));
    let (host, port) = if let Some(r) = rest.strip_prefix('[') {
        let (h, after) = r.split_once(']')?;
        match after {
            "" => (h, None),
            a => (h, Some(a.strip_prefix(':')?)),
        }
    } else if rest.matches(':').count() == 1 {
        let (h, p) = rest.split_once(':')?;
        (h, Some(p))
    } else {
        (rest, None) // No port, or a bare IPv6 address.
    };
    let port = match port {
        Some(p) => Some(p.parse::<u16>().ok().filter(|p| *p > 0)?),
        None => None,
    };
    let ok = |c: char| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '%');
    if host.is_empty() || host.starts_with('-') || !host.chars().all(ok) {
        return None;
    }
    Some(Destination { user: user.into(), host: host.into(), port, ..Default::default() })
}

/// The words after `ssh`.
fn command(words: &[String]) -> Option<Destination> {
    let mut found: Option<Destination> = None;
    let mut opts = Destination::default();
    let mut it = words.iter();
    while let Some(w) = it.next() {
        let flags = match w.strip_prefix('-') {
            Some(f) if !f.is_empty() && f != "-" => f,
            _ => {
                if found.is_none() {
                    found = Some(address(w)?);
                    continue;
                }
                // The rest is a command to run on the server.
                let mut rest = vec![w.clone()];
                rest.extend(it.by_ref().cloned());
                opts.ignored.push(rest.join(" "));
                break;
            }
        };
        // Flags can be joined (-AC), the last one with its value (-p2222).
        for (i, c) in flags.char_indices() {
            if !WITH_VALUE.contains(c) {
                match c {
                    'A' => opts.forward_agent = true,
                    'C' => opts.compression = true,
                    // How the ssh program itself behaves: nothing to take over.
                    'a' | 'f' | 'G' | 'g' | 'k' | 'N' | 'n' | 'q' | 's' | 'T' | 't' | 'V' | 'v' | 'x' | '4' | '6'
                    | 'y' => {}
                    _ => opts.ignored.push(format!("-{c}")),
                }
                continue;
            }
            let joined = &flags[i + c.len_utf8()..];
            let value = if joined.is_empty() { it.next()?.clone() } else { joined.to_string() };
            match c {
                'p' => opts.port = Some(value.parse::<u16>().ok().filter(|p| *p > 0)?),
                'l' => opts.user = value,
                'i' => opts.key = Some(value),
                _ => opts.ignored.push(format!("-{c} {value}")),
            }
            break;
        }
    }
    let at = found?;
    // As ssh does: the address wins for the user, and for the port in a URL.
    Some(Destination {
        user: if at.user.is_empty() { opts.user } else { at.user },
        host: at.host,
        port: at.port.or(opts.port),
        ..opts
    })
}

/// Split like a shell does, with quotes and backslashes; `None` if a quote
/// is left open.
fn words(text: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = text.chars();
    let mut quote = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            // A line continued with \ in a pasted command.
            (None, '\\') => match chars.next() {
                Some('\n') | None => {}
                // Windows paths (-i C:\keys\id) keep their backslashes.
                Some(n) if n.is_alphanumeric() => word.get_or_insert_default().extend(['\\', n]),
                Some(n) => word.get_or_insert_default().push(n),
            },
            (None, c) if c.is_whitespace() => out.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    quote.is_none().then_some(out)
}

impl Destination {
    /// Put what was said into `p`, leaving the rest as it is.
    pub fn apply(&self, p: &mut Profile) {
        p.host = self.host.clone();
        if !self.user.is_empty() {
            p.user = self.user.clone();
        }
        if let Some(port) = self.port {
            p.port = port;
        }
        if let Some(path) = &self.key {
            p.auth = AuthMethod::Key { path: path.clone() };
        }
        p.forward_agent |= self.forward_agent;
        p.compression |= self.compression;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(user: &str, host: &str, port: Option<u16>) -> Destination {
        Destination { user: user.into(), host: host.into(), port, ..Default::default() }
    }

    #[test]
    fn addresses() {
        assert_eq!(parse("web.example.com"), Some(at("", "web.example.com", None)));
        assert_eq!(parse(" root@10.0.0.5 "), Some(at("root", "10.0.0.5", None)));
        assert_eq!(parse("root@web:2222"), Some(at("root", "web", Some(2222))));
        assert_eq!(parse("ssh://root@web:2222/"), Some(at("root", "web", Some(2222))));
        assert_eq!(parse("me@corp.example@web"), Some(at("me@corp.example", "web", None)));
        assert_eq!(parse("root@[2001:db8::1]:22"), Some(at("root", "2001:db8::1", Some(22))));
        assert_eq!(parse("2001:db8::1"), Some(at("", "2001:db8::1", None)));
    }

    #[test]
    fn not_a_server() {
        for t in ["", "   ", "root@", "web:port", "web:0", "web:70000", "two words", "-p", "a/b", "ssh -p 22"] {
            assert_eq!(parse(t), None, "{t:?}");
        }
        assert_eq!(parse("ssh -p"), None);
        assert_eq!(parse("ssh 'web"), None);
    }

    #[test]
    fn commands() {
        assert_eq!(parse("ssh root@web -p 2222"), Some(at("root", "web", Some(2222))));
        assert_eq!(parse("ssh -p2222 -l root web"), Some(at("root", "web", Some(2222))));
        assert_eq!(
            parse("ssh -AC -i \"~/my keys/id\" root@web"),
            Some(Destination {
                key: Some("~/my keys/id".into()),
                forward_agent: true,
                compression: true,
                ..at("root", "web", None)
            })
        );
        assert_eq!(parse(r"ssh -i C:\keys\id root@web").unwrap().key.as_deref(), Some(r"C:\keys\id"));
        assert_eq!(parse("ssh -v \\\n  root@web"), Some(at("root", "web", None)));
    }

    #[test]
    fn says_what_it_left_out() {
        let d = parse("ssh -J bastion -L 8080:localhost:80 root@web uptime -p").unwrap();
        assert_eq!((d.user.as_str(), d.host.as_str()), ("root", "web"));
        assert_eq!(d.ignored, ["-J bastion", "-L 8080:localhost:80", "uptime -p"]);
    }

    #[test]
    fn plain_hosts_say_no_more() {
        assert!(!says_more_than_host("web.example.com"));
        assert!(!says_more_than_host("not a server"));
        assert!(says_more_than_host("root@web"));
        assert!(says_more_than_host("web:2222"));
        assert!(says_more_than_host("ssh web"));
    }

    #[test]
    fn applies_only_what_was_said() {
        let mut p = Profile { user: "me".into(), port: 2200, ..Default::default() };
        parse("web").unwrap().apply(&mut p);
        assert_eq!((p.host.as_str(), p.user.as_str(), p.port), ("web", "me", 2200));
        parse("ssh -i k -p 22 root@db").unwrap().apply(&mut p);
        assert_eq!((p.host.as_str(), p.user.as_str(), p.port), ("db", "root", 22));
        assert_eq!(p.auth, AuthMethod::Key { path: "k".into() });
    }
}
