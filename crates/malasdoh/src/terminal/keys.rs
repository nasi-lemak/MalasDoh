//! The bytes a key press is to a program in a terminal, as xterm sends them.

use egui::{Key, Modifiers};

/// The byte Ctrl and `c` make (Ctrl+C is 3).
pub fn ctrl_byte(c: char) -> Option<u8> {
    match c {
        'a'..='z' | 'A'..='Z' => Some(c.to_ascii_uppercase() as u8 & 0x1f),
        '@' | ' ' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '-' | '/' | '7' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        _ => None,
    }
}

/// For keys that make no text of their own: `None` for the others, which
/// come as text.
pub fn key_bytes(key: Key, m: Modifiers, app_cursor: bool) -> Option<Vec<u8>> {
    // Modifier parameter: 1 + shift + 2*alt + 4*ctrl.
    let p = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8;
    let cursor = |c: char| match (p, app_cursor) {
        (1, true) => format!("\x1bO{c}").into_bytes(),
        (1, false) => format!("\x1b[{c}").into_bytes(),
        _ => format!("\x1b[1;{p}{c}").into_bytes(),
    };
    let tilde = |n: u8| if p == 1 { format!("\x1b[{n}~") } else { format!("\x1b[{n};{p}~") }.into_bytes();
    let f1to4 = |c: char| if p == 1 { format!("\x1bO{c}") } else { format!("\x1b[1;{p}{c}") }.into_bytes();
    // Alt puts an Escape before what the key sends without it.
    let meta = |b: &[u8]| if m.alt { [b"\x1b", b].concat() } else { b.to_vec() };
    Some(match key {
        Key::Enter => meta(b"\r"),
        Key::Backspace if m.ctrl => meta(b"\x08"),
        Key::Backspace => meta(b"\x7f"),
        Key::Tab if m.shift => b"\x1b[Z".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Escape => meta(b"\x1b"),
        Key::ArrowUp => cursor('A'),
        Key::ArrowDown => cursor('B'),
        Key::ArrowRight => cursor('C'),
        Key::ArrowLeft => cursor('D'),
        Key::Home => cursor('H'),
        Key::End => cursor('F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => f1to4('P'),
        Key::F2 => f1to4('Q'),
        Key::F3 => f1to4('R'),
        Key::F4 => f1to4('S'),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        _ if m.ctrl => {
            let c = character(key)?;
            // With Shift, letters are the app's own shortcuts.
            if m.shift && c.is_ascii_alphabetic() {
                return None;
            }
            meta(&[ctrl_byte(c)?])
        }
        _ => return None,
    })
}

/// What `key` types, for those that Ctrl turns into something.
pub fn character(key: Key) -> Option<char> {
    Some(match key {
        Key::Space => ' ',
        Key::OpenBracket => '[',
        Key::CloseBracket => ']',
        Key::Backslash => '\\',
        Key::Slash => '/',
        Key::Minus => '-',
        Key::Questionmark => '?',
        _ => {
            let name = key.name();
            let c = name.chars().next()?;
            if name.len() != 1 || !c.is_ascii_alphanumeric() {
                return None;
            }
            c.to_ascii_lowercase()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers::NONE;
    /// As the window system reports Ctrl outside macOS.
    const CTRL: Modifiers = Modifiers { alt: false, ctrl: true, shift: false, mac_cmd: false, command: true };
    const ALT: Modifiers = Modifiers::ALT;
    const SHIFT: Modifiers = Modifiers::SHIFT;

    #[test]
    fn as_xterm_sends_them() {
        let cases: &[(Key, Modifiers, &[u8])] = &[
            (Key::Enter, NONE, b"\r"),
            (Key::Backspace, NONE, b"\x7f"),
            (Key::Delete, NONE, b"\x1b[3~"),
            (Key::F1, NONE, b"\x1bOP"),
            (Key::F5, NONE, b"\x1b[15~"),
            (Key::Tab, SHIFT, b"\x1b[Z"),
            (Key::ArrowUp, NONE, b"\x1b[A"),
            (Key::ArrowRight, CTRL, b"\x1b[1;5C"),
            (Key::ArrowLeft, ALT, b"\x1b[1;3D"),
            (Key::Home, CTRL, b"\x1b[1;5H"),
            (Key::F1, SHIFT, b"\x1b[1;2P"),
            (Key::F3, CTRL, b"\x1b[1;5R"),
            (Key::Backspace, ALT, b"\x1b\x7f"),
            (Key::Enter, ALT, b"\x1b\r"),
            (Key::C, CTRL, &[3]),
            (Key::D, CTRL, &[4]),
            (Key::OpenBracket, CTRL, &[0x1b]),
            (Key::Num6, CTRL, &[0x1e]),
            (Key::Num6, CTRL.plus(SHIFT), &[0x1e]),
            (Key::Minus, CTRL.plus(SHIFT), &[0x1f]),
            (Key::Space, CTRL, &[0]),
            (Key::B, CTRL.plus(ALT), &[0x1b, 2]),
        ];
        for (k, m, bytes) in cases {
            assert_eq!(key_bytes(*k, *m, false).as_deref(), Some(*bytes), "{k:?} {m:?}");
        }
        assert_eq!(key_bytes(Key::ArrowUp, NONE, true), Some(b"\x1bOA".to_vec()));
        // Letters come as text; with Ctrl and Shift they are the app's.
        assert_eq!(key_bytes(Key::C, NONE, false), None);
        assert_eq!(key_bytes(Key::C, CTRL.plus(SHIFT), false), None);
    }

    #[test]
    fn on_screen_ctrl() {
        assert_eq!(ctrl_byte('c'), Some(3));
        assert_eq!(ctrl_byte('D'), Some(4));
        assert_eq!(ctrl_byte('['), Some(0x1b));
        assert_eq!(ctrl_byte('é'), None);
    }
}
