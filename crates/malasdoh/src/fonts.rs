//! Fonts: the bundled ones, the user's own, and, for writing neither of them
//! has, the system's, loaded when the first such character is to be drawn.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::{FontData, FontFamily};

/// Kinds of writing the bundled fonts lack, with where systems keep a font
/// for them. The first that exists is used.
struct Script {
    name: &'static str,
    has: fn(char) -> bool,
    files: &'static [&'static str],
}

const SCRIPTS: &[Script] = &[
    Script {
        name: "cjk",
        has: |c| {
            matches!(c, '\u{1100}'..='\u{11ff}' | '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7ff}'
                | '\u{f900}'..='\u{faff}' | '\u{fe30}'..='\u{fe4f}' | '\u{ff00}'..='\u{ffef}' | '\u{20000}'..='\u{3ffff}')
        },
        files: &[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
            "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
            "/usr/share/fonts/truetype/arphic/uming.ttc",
            "C:\\Windows\\Fonts\\msyh.ttc",
            "C:\\Windows\\Fonts\\msgothic.ttc",
            "C:\\Windows\\Fonts\\malgun.ttf",
            "C:\\Windows\\Fonts\\simsun.ttc",
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/STHeiti Light.ttc",
            "/System/Library/Fonts/AppleSDGothicNeo.ttc",
            "/System/Library/Fonts/Core/PingFang.ttc",
            "/system/fonts/NotoSansCJK-Regular.ttc",
            "/system/fonts/DroidSansFallback.ttf",
            "/system/fonts/HarmonyOS_Sans_SC_Regular.ttf",
            "/system/fonts/HarmonyOS_Sans_SC.ttf",
        ],
    },
    // Arabic, Hebrew, Thai, Devanagari, Braille and the like. Letters are
    // drawn one by one, without joining them.
    Script {
        name: "world",
        has: |c| matches!(c, '\u{530}'..='\u{10ff}' | '\u{1780}'..='\u{17ff}' | '\u{2800}'..='\u{28ff}'),
        files: &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/freefont/FreeMono.ttf",
            "C:\\Windows\\Fonts\\seguisym.ttf",
            "/System/Library/Fonts/Apple Symbols.ttf",
            "/system/fonts/NotoSansSymbols-Regular-Subsetted.ttf",
        ],
    },
    Script {
        name: "more",
        has: |c| matches!(c, '\u{530}'..='\u{10ff}' | '\u{1780}'..='\u{17ff}' | '\u{2800}'..='\u{28ff}'),
        files: &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
            "C:\\Windows\\Fonts\\LeelawUI.ttf",
            "C:\\Windows\\Fonts\\segoeui.ttf",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/Library/Fonts/Arial Unicode.ttf",
            "/system/fonts/NotoSansThai-Regular.ttf",
        ],
    },
];

#[derive(Default)]
struct State {
    /// The user's own font for terminals and the editor.
    own: Option<Arc<FontData>>,
    /// Loaded ones, by [`Script::name`]; `None`: this system has none.
    system: Vec<(&'static str, Option<Arc<FontData>>)>,
}

static STATE: Mutex<State> = Mutex::new(State { own: None, system: Vec::new() });

/// The bundled fonts. Ordinary text falls back to the monospace one, which
/// alone has arrows and status dots: they would show as empty boxes.
pub fn bundled() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    let mono = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    let text = fonts.families.entry(FontFamily::Proportional).or_default();
    for f in mono {
        if !text.contains(&f) {
            text.push(f);
        }
    }
    fonts
}

fn install(ctx: &egui::Context, state: &State) {
    let mut fonts = bundled();
    if let Some(own) = &state.own {
        fonts.font_data.insert("user-mono".into(), own.clone());
        // First choice; the built-in fonts stay as fallbacks for missing glyphs.
        fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "user-mono".into());
    }
    for (name, data) in state.system.iter().filter_map(|(n, d)| Some((*n, d.as_ref()?))) {
        fonts.font_data.insert(name.into(), data.clone());
        for family in [FontFamily::Monospace, FontFamily::Proportional] {
            fonts.families.entry(family).or_default().push(name.into());
        }
    }
    ctx.set_fonts(fonts);
}

/// Use `file` as the monospace font (terminal, editor), or the built-in one.
pub fn apply(ctx: &egui::Context, file: &str) -> Result<(), String> {
    let own = if file.trim().is_empty() {
        None
    } else {
        let path = malasdoh_core::paths::expand_tilde(file.trim());
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        // egui would only fail later, on first use; check it parses now.
        if !is_font(&bytes) {
            return Err(format!("{} is not a TrueType or OpenType font", path.display()));
        }
        Some(Arc::new(FontData::from_owned(bytes)))
    };
    let mut state = STATE.lock().unwrap();
    state.own = own;
    install(ctx, &state);
    Ok(())
}

fn is_font(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && matches!(&bytes[..4], [0, 1, 0, 0] | b"OTTO" | b"true" | b"ttcf")
}

/// `c` is about to be drawn: see that there is a font with it, if the system
/// has one. It shows from the next frame on.
pub fn need(ctx: &egui::Context, c: char) {
    if (c as u32) < 0x530 || !SCRIPTS.iter().any(|s| (s.has)(c)) {
        return;
    }
    let mut state = STATE.lock().unwrap();
    let mut found = false;
    for s in SCRIPTS.iter().filter(|s| (s.has)(c)) {
        if state.system.iter().any(|(n, _)| *n == s.name) {
            continue;
        }
        let font = s.files.iter().map(PathBuf::from).find_map(|p| std::fs::read(p).ok()).filter(|b| is_font(b));
        found |= font.is_some();
        state.system.push((s.name, font.map(|b| Arc::new(FontData::from_owned(b)))));
    }
    if found {
        install(ctx, &state);
        ctx.request_repaint();
    }
}

/// As [`need`], for all of `text`: a file's name, or its contents.
pub fn need_all(ctx: &egui::Context, text: &str) {
    if text.is_ascii() {
        return;
    }
    for c in text.chars().filter(|c| *c as u32 >= 0x530) {
        need(ctx, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_writing_needs_a_font() {
        let of = |c: char| SCRIPTS.iter().filter(|s| (s.has)(c)).map(|s| s.name).collect::<Vec<_>>();
        for c in "你にほ한ｱ".chars() {
            assert_eq!(of(c), ["cjk"], "{c}");
        }
        for c in "عשไ⣾न".chars() {
            assert_eq!(of(c), ["world", "more"], "{c}");
        }
        for c in "aé€→●─я".chars() {
            assert!(of(c).is_empty(), "{c}");
        }
    }
}
