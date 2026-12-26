//! What the output says besides the screen: the shell's folder, and plain
//! text for logs.

/// Turns terminal output into plain text for logs: drops escape sequences
/// and carriage returns. Keeps state so a sequence split across reads is
/// still removed.
#[derive(Default)]
pub struct AnsiStrip {
    state: StripState,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum StripState {
    #[default]
    Text,
    Esc,
    Csi,
    /// OSC/DCS string, until BEL or ESC \.
    Str,
    StrEsc,
}

impl AnsiStrip {
    pub fn strip(&mut self, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len());
        for &c in input {
            self.state = match (self.state, c) {
                (StripState::Text, 0x1b) => StripState::Esc,
                (StripState::Text, b'\r') => StripState::Text,
                (StripState::Text, c) if c == b'\n' || c == b'\t' || c >= 0x20 || c >= 0x80 => {
                    out.push(c);
                    StripState::Text
                }
                (StripState::Text, _) => StripState::Text,
                (StripState::Esc, b'[') => StripState::Csi,
                (StripState::Esc, b']' | b'P' | b'_' | b'^') => StripState::Str,
                (StripState::Esc, _) => StripState::Text,
                (StripState::Csi, 0x40..=0x7e) => StripState::Text,
                (StripState::Csi, _) => StripState::Csi,
                (StripState::Str, 0x07) => StripState::Text,
                (StripState::Str, 0x1b) => StripState::StrEsc,
                (StripState::Str, _) => StripState::Str,
                (StripState::StrEsc, b'\\') => StripState::Text,
                (StripState::StrEsc, _) => StripState::Str,
            };
        }
        out
    }
}

/// Finds one kind of OSC sequence (`start`, then up to BEL or ESC \\) in
/// output that comes in chunks: one split between chunks is kept for the
/// next. Gives each one's contents.
struct OscScan {
    start: &'static [u8],
    /// Longer sequences are dropped.
    max: usize,
    /// An unfinished sequence from the previous chunk.
    pending: Vec<u8>,
}

impl OscScan {
    const fn new(start: &'static [u8], max: usize) -> Self {
        Self { start, max, pending: Vec::new() }
    }

    fn scan(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(bytes);
        let mut found = Vec::new();
        let mut pos = 0;
        while let Some(i) = find(&buf[pos..], self.start) {
            let start = pos + i + self.start.len();
            let end = buf[start..].iter().position(|&b| b == 0x07 || b == 0x1b);
            match end {
                Some(e) if buf[start + e] == 0x07 || buf.get(start + e + 1) == Some(&b'\\') => {
                    found.push(buf[start..start + e].to_vec());
                    pos = start + e + 1;
                }
                // ESC at the very end: the backslash may be in the next chunk.
                Some(e) if start + e + 1 == buf.len() => {
                    self.keep(&buf[pos + i..]);
                    return found;
                }
                Some(e) => pos = start + e,
                None => {
                    self.keep(&buf[pos + i..]);
                    return found;
                }
            }
        }
        // A chunk can end part-way through the introducer itself.
        for n in (1..self.start.len()).rev() {
            if buf.ends_with(&self.start[..n]) {
                self.keep(&buf[buf.len() - n..]);
                break;
            }
        }
        found
    }

    fn keep(&mut self, b: &[u8]) {
        if b.len() <= self.max {
            self.pending = b.to_vec();
        }
    }
}

/// Finds `ESC ] 7 ; file://host/path`, the way shells report their folder.
pub struct Osc7(OscScan);

impl Default for Osc7 {
    fn default() -> Self {
        Self(OscScan::new(b"\x1b]7;", 4096))
    }
}

impl Osc7 {
    /// The last folder reported in `bytes`, if any, and how many reports
    /// there were.
    pub fn scan(&mut self, bytes: &[u8]) -> (Option<String>, u64) {
        let dirs: Vec<String> = self.0.scan(bytes).iter().filter_map(|u| osc7_path(u)).collect();
        (dirs.last().cloned(), dirs.len() as u64)
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// `file://host/some%20dir` → `/some dir`.
fn osc7_path(url: &[u8]) -> Option<String> {
    let url = std::str::from_utf8(url).ok()?;
    let rest = url.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let mut out = Vec::with_capacity(path.len());
    let b = path.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = b.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc7_folder_reports() {
        let mut o = Osc7::default();
        let mut last = |b: &[u8]| o.scan(b).0;
        assert_eq!(last(b"ls\r\n\x1b]7;file://web-1/var/www\x07$ "), Some("/var/www".into()));
        assert_eq!(last(b"\x1b]7;file://h/a%20b\x1b\\"), Some("/a b".into()), "ST terminator, percent-encoding");
        // Split across chunks, including inside the introducer and the ST.
        assert_eq!(last(b"out\x1b]"), None);
        assert_eq!(last(b"7;file://h/et"), None);
        assert_eq!(last(b"c\x1b"), None);
        assert_eq!(last(b"\\more"), Some("/etc".into()));
        assert_eq!(last(b"\x1b]7;http://x/y\x07"), None);
        // The last of several wins and all are counted; other OSCs are ignored.
        assert_eq!(o.scan(b"\x1b]0;title\x07\x1b]7;file://h/a\x07\x1b]7;file://h/b\x07"), (Some("/b".into()), 2));
    }

    #[test]
    fn strips_escapes_for_logs() {
        let mut s = AnsiStrip::default();
        assert_eq!(s.strip(b"\x1b[1;32mgreen\x1b[0m ok\r\n"), b"green ok\n");
        assert_eq!(s.strip(b"\x1b]0;title\x07after"), b"after");
        // A sequence split across two reads.
        assert_eq!(s.strip(b"a\x1b[3"), b"a");
        assert_eq!(s.strip(b"1mb"), b"b");
    }
}
