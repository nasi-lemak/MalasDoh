//! Turning a remote file's bytes into editable text and back without changing
//! anything the user did not touch: line endings, a byte order mark, a missing
//! final newline and the encoding all survive a round trip. What would not is
//! refused, rather than changed.

use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    pub fn label(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
        }
    }
}

/// How characters are stored. UTF-8, and UTF-16 with a byte order mark, are
/// recognised; nothing in the file tells the others apart, so the user says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Encoding {
    #[default]
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1252,
    Windows1250,
    Windows1251,
    Koi8R,
    Gb18030,
    Big5,
    ShiftJis,
    EucJp,
    EucKr,
}

impl Encoding {
    /// Those to choose from for a file that is not Unicode.
    pub const LEGACY: [Encoding; 9] = [
        Encoding::Windows1252,
        Encoding::Windows1250,
        Encoding::Windows1251,
        Encoding::Koi8R,
        Encoding::Gb18030,
        Encoding::Big5,
        Encoding::ShiftJis,
        Encoding::EucJp,
        Encoding::EucKr,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Windows1252 => "Windows-1252",
            Encoding::Windows1250 => "Windows-1250",
            Encoding::Windows1251 => "Windows-1251",
            Encoding::Koi8R => "KOI8-R",
            Encoding::Gb18030 => "GB18030",
            Encoding::Big5 => "Big5",
            Encoding::ShiftJis => "Shift JIS",
            Encoding::EucJp => "EUC-JP",
            Encoding::EucKr => "EUC-KR",
        }
    }

    /// Which languages it is used for.
    pub fn used_for(self) -> &'static str {
        match self {
            Encoding::Utf8 | Encoding::Utf16Le | Encoding::Utf16Be => "any language",
            Encoding::Windows1252 => "Western European, also Latin-1",
            Encoding::Windows1250 => "Central European",
            Encoding::Windows1251 => "Cyrillic",
            Encoding::Koi8R => "Russian, older Unix",
            Encoding::Gb18030 => "Chinese, also GBK and GB2312",
            Encoding::Big5 => "Traditional Chinese",
            Encoding::ShiftJis => "Japanese, Windows",
            Encoding::EucJp => "Japanese, Unix",
            Encoding::EucKr => "Korean",
        }
    }

    fn codec(self) -> Option<&'static encoding_rs::Encoding> {
        Some(match self {
            Encoding::Utf8 | Encoding::Utf16Le | Encoding::Utf16Be => return None,
            Encoding::Windows1252 => encoding_rs::WINDOWS_1252,
            Encoding::Windows1250 => encoding_rs::WINDOWS_1250,
            Encoding::Windows1251 => encoding_rs::WINDOWS_1251,
            Encoding::Koi8R => encoding_rs::KOI8_R,
            Encoding::Gb18030 => encoding_rs::GB18030,
            Encoding::Big5 => encoding_rs::BIG5,
            Encoding::ShiftJis => encoding_rs::SHIFT_JIS,
            Encoding::EucJp => encoding_rs::EUC_JP,
            Encoding::EucKr => encoding_rs::EUC_KR,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TextFormat {
    pub line_ending: LineEnding,
    pub bom: bool,
    #[serde(default)]
    pub encoding: Encoding,
}

impl TextFormat {
    /// "UTF-8 BOM · CRLF"
    pub fn label(&self) -> String {
        let bom = if self.bom && self.encoding == Encoding::Utf8 { " BOM" } else { "" };
        format!("{}{bom} · {}", self.encoding.label(), self.line_ending.label())
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum NotText {
    #[error("this looks like a binary file (it contains NUL bytes)")]
    Binary,
    #[error("this file is not valid UTF-8 (first bad byte at offset {0})")]
    NotUtf8(usize),
    #[error("this file is not {} text, or saving it as that would change parts nobody edited", .0.label())]
    Not(Encoding),
}

/// A character typed into a file whose encoding has no place for it.
#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "\"{character}\" on line {line} cannot be stored in this file, which is {}. Nothing was saved; replace it and save \
     again", encoding.label()
)]
pub struct Unmappable {
    pub character: char,
    pub line: usize,
    pub encoding: Encoding,
}

/// Decode Unicode text for editing. Text is returned with `\n` line endings.
///
/// A file with mixed endings is treated as CRLF only if every newline is CRLF;
/// otherwise it is left exactly as is (lone `\r` characters stay in the text), so
/// saving never rewrites lines the user did not edit.
pub fn decode(bytes: &[u8]) -> Result<(String, TextFormat), NotText> {
    let (encoding, bom, body) = match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => (Encoding::Utf8, true, rest),
        // UTF-32 starts the same way, and has NULs where this finds them.
        [0xFF, 0xFE, rest @ ..] => (Encoding::Utf16Le, true, rest),
        [0xFE, 0xFF, rest @ ..] => (Encoding::Utf16Be, true, rest),
        _ => (Encoding::Utf8, false, bytes),
    };
    let text = if encoding == Encoding::Utf8 {
        if body.contains(&0) {
            return Err(NotText::Binary);
        }
        std::str::from_utf8(body).map_err(|e| NotText::NotUtf8(e.valid_up_to() + bom as usize * 3))?.to_string()
    } else {
        if !body.len().is_multiple_of(2) {
            return Err(NotText::Not(encoding));
        }
        let unit = |c: &[u8]| match encoding {
            Encoding::Utf16Le => u16::from_le_bytes([c[0], c[1]]),
            _ => u16::from_be_bytes([c[0], c[1]]),
        };
        let units: Vec<u16> = body.chunks_exact(2).map(unit).collect();
        String::from_utf16(&units).map_err(|_| NotText::Not(encoding))?
    };
    finish(text, encoding, bom, bytes)
}

/// Decode as the user says it is.
pub fn decode_as(bytes: &[u8], encoding: Encoding) -> Result<(String, TextFormat), NotText> {
    let Some(codec) = encoding.codec() else { return decode(bytes) };
    let text = codec.decode_without_bom_handling_and_without_replacement(bytes).ok_or(NotText::Not(encoding))?;
    finish(text.into_owned(), encoding, false, bytes)
}

fn finish(text: String, encoding: Encoding, bom: bool, bytes: &[u8]) -> Result<(String, TextFormat), NotText> {
    if text.contains('\0') {
        return Err(NotText::Binary);
    }
    let lf = text.matches('\n').count();
    let same = |t: &str, f: &TextFormat| encode(t, f).is_ok_and(|b| b == bytes);
    if lf > 0 && text.matches("\r\n").count() == lf {
        let (t, f) = (text.replace("\r\n", "\n"), TextFormat { line_ending: LineEnding::CrLf, bom, encoding });
        // "\r\r\n" would come back as one ending.
        if same(&t, &f) {
            return Ok((t, f));
        }
    }
    let format = TextFormat { line_ending: LineEnding::Lf, bom, encoding };
    // Some encodings have two ways to write one character.
    if encoding != Encoding::Utf8 && !same(&text, &format) {
        return Err(NotText::Not(encoding));
    }
    Ok((text, format))
}

pub fn encode(text: &str, format: &TextFormat) -> Result<Vec<u8>, Unmappable> {
    let text = match format.line_ending {
        LineEnding::Lf => std::borrow::Cow::Borrowed(text),
        LineEnding::CrLf => text.replace("\r\n", "\n").replace('\n', "\r\n").into(),
    };
    let utf16 = |bytes: fn(u16) -> [u8; 2]| {
        let mark = format.bom.then_some(0xFEFF);
        mark.into_iter().chain(text.encode_utf16()).flat_map(bytes).collect()
    };
    Ok(match (format.encoding, format.encoding.codec()) {
        (Encoding::Utf16Le, _) => utf16(u16::to_le_bytes),
        (Encoding::Utf16Be, _) => utf16(u16::to_be_bytes),
        (encoding, Some(codec)) => {
            let (out, _, lossy) = codec.encode(&text);
            if lossy {
                let fits = |c: char| !codec.encode(c.encode_utf8(&mut [0; 4])).2;
                let at = text.char_indices().find(|(_, c)| !fits(*c));
                let (i, character) = at.unwrap_or((0, char::REPLACEMENT_CHARACTER));
                return Err(Unmappable { character, line: text[..i].matches('\n').count() + 1, encoding });
            }
            out.into_owned()
        }
        _ => {
            let mut out = Vec::with_capacity(text.len() + 3);
            if format.bom {
                out.extend_from_slice(b"\xEF\xBB\xBF");
            }
            out.extend_from_slice(text.as_bytes());
            out
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(bytes: &[u8]) {
        let (text, fmt) = decode(bytes).unwrap();
        assert_eq!(encode(&text, &fmt).unwrap(), bytes, "round trip of {:?}", String::from_utf8_lossy(bytes));
    }

    #[test]
    fn round_trips_preserve_bytes() {
        round_trip(b"a\nb\n");
        round_trip(b"a\nb");
        round_trip(b"a\r\nb\r\n");
        round_trip(b"\xEF\xBB\xBFkey=value\r\n");
        round_trip(b"mixed\r\nends\n");
        round_trip(b"");
        round_trip(b"\r\n");
        round_trip(b"two returns\r\r\nin one line\r\n");
        round_trip(b"\r");
        round_trip(b"\xFF\xFEh\0\xE9\0\r\0\n\0");
        round_trip(b"\xFE\xFF\0h\xD8\x3D\xDE\x00");
    }

    #[test]
    fn crlf_is_hidden_while_editing() {
        let (text, fmt) = decode(b"a\r\nb\r\n").unwrap();
        assert_eq!(text, "a\nb\n");
        assert_eq!(fmt.line_ending, LineEnding::CrLf);
        assert_eq!(encode("a\nb\nc\n", &fmt).unwrap(), b"a\r\nb\r\nc\r\n");
    }

    #[test]
    fn rejects_binary_and_bad_utf8() {
        assert_eq!(decode(b"\x7fELF\0\0"), Err(NotText::Binary));
        assert_eq!(decode(b"ok \xff"), Err(NotText::NotUtf8(3)));
        assert_eq!(decode(b"\xFF\xFE\0\0h\0\0\0"), Err(NotText::Binary), "UTF-32");
        assert_eq!(decode(b"\xFF\xFE\x3D\xD8"), Err(NotText::Not(Encoding::Utf16Le)), "half a character");
    }

    #[test]
    fn older_encodings_come_back_byte_for_byte() {
        // Every byte there is, apart from NUL.
        let all: Vec<u8> = (1..=255).collect();
        for e in [Encoding::Windows1252, Encoding::Windows1251, Encoding::Koi8R] {
            match decode_as(&all, e) {
                Ok((t, f)) => assert_eq!(encode(&t, &f).unwrap(), all, "{e:?}"),
                Err(why) => assert_eq!(why, NotText::Not(e)),
            }
        }
        for (e, bytes, text) in [
            (Encoding::Windows1252, &b"caf\xE9 \x80\r\n"[..], "café €\n"),
            (Encoding::Gb18030, b"\xC4\xE3\xBA\xC3\n", "你好\n"),
            (Encoding::ShiftJis, b"\x93\xFA\x96\x7B", "日本"),
            (Encoding::EucKr, b"\xC7\xD1", "한"),
        ] {
            let (t, f) = decode_as(bytes, e).unwrap();
            assert_eq!((t.as_str(), encode(&t, &f).unwrap().as_slice()), (text, bytes));
        }
        assert_eq!(decode_as(b"\x81", Encoding::Gb18030), Err(NotText::Not(Encoding::Gb18030)));
        // Never handed back changed, whatever the bytes.
        for a in 0x81..=0xFEu8 {
            for b in 0x30..=0xFEu8 {
                for e in Encoding::LEGACY {
                    if let Ok((t, f)) = decode_as(&[a, b], e) {
                        assert_eq!(encode(&t, &f).unwrap(), [a, b], "{e:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_character_with_no_place_in_the_encoding_is_named() {
        let (_, f) = decode_as(b"caf\xE9\n", Encoding::Windows1252).unwrap();
        let e = encode("café\nok\nžluť 日\n", &f).unwrap_err();
        assert_eq!((e.character, e.line), ('ť', 3));
    }
}
