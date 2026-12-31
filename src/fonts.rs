//! The fonts of this computer: which one fits a font in a PDF, and how wide its letters are.
use crate::retype::Face;
use std::collections::HashMap;
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Graphics::Gdi::*;
use windows::core::HSTRING;

/// How often each letter occurs, and how wide it is in all, in ems.
pub type Widths = HashMap<char, (f64, u32)>;

/// A font for Word.
#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub name: String,
    pub bold: bool,
    pub italic: bool,
    /// How far to stretch the letters, in percent, so that lines keep their length.
    pub scale: u32,
}

/// The names of all installed font families, by their letters and digits.
pub struct Fonts(HashMap<String, String>);

fn plain(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

unsafe extern "system" fn add(f: *const LOGFONTW, _: *const TEXTMETRICW, _: u32, to: LPARAM) -> i32 {
    // Windows hands back the address that `new` gave it, and a valid description of the font.
    let (f, to) = unsafe { (&*f, &mut *(to.0 as *mut HashMap<String, String>)) };
    let n = f.lfFaceName.iter().position(|c| *c == 0).unwrap_or(f.lfFaceName.len());
    let name = String::from_utf16_lossy(&f.lfFaceName[..n]);
    if !name.starts_with('@') {
        to.insert(plain(&name), name);
    }
    1
}

impl Fonts {
    pub fn new() -> Self {
        let mut all: HashMap<String, String> = HashMap::new();
        unsafe {
            let dc = CreateCompatibleDC(None);
            let any = LOGFONTW { lfCharSet: DEFAULT_CHARSET, ..Default::default() };
            EnumFontFamiliesExW(dc, &any, Some(add), LPARAM(&raw mut all as isize), 0);
            let _ = DeleteDC(dc);
        }
        Fonts(all)
    }

    /// The installed family that this name means, and whether the family itself is the bold one.
    fn family(&self, name: &str) -> Option<(String, bool)> {
        let full = plain(name);
        let known = match full.as_str() {
            n if n.starts_with("helvetica") && !n.contains("neue") => Some("arial"),
            n if n.starts_with("courier") => Some("couriernew"),
            n if n.starts_with("times") => Some("timesnewroman"),
            n if n.starts_with("zapfdingbats") => Some("segoeuisymbol"),
            _ => None,
        };
        if let Some(f) = known.and_then(|k| self.0.get(k)) {
            return Some((f.clone(), false));
        }
        let mut tries = vec![full.clone()];
        let mut base = plain(name.split([',', '-']).next().unwrap_or(name));
        for end in ["regular", "roman", "bolditalic", "bold", "italic", "psmt", "ps", "mt"] {
            if let Some(b) = full.strip_suffix(end) {
                tries.push(b.to_string());
            }
        }
        tries.push(base.clone());
        for end in ["mt", "ps"] {
            if let Some(b) = base.strip_suffix(end) {
                base = b.to_string();
                tries.push(base.clone());
            }
        }
        let f = tries.iter().filter(|t| t.len() > 2).find_map(|t| self.0.get(t))?;
        let heavy = ["bold", "black", "demi", "heavy"].iter().any(|w| plain(f).contains(w));
        Some((f.clone(), heavy))
    }

    /// The width of letters in a font, in ems, weighed by how often they occur.
    fn width(&self, family: &str, bold: bool, italic: bool, letters: &Widths) -> f64 {
        unsafe {
            let dc = CreateCompatibleDC(None);
            let weight = if bold { 700 } else { 400 };
            let name = HSTRING::from(family);
            let font = CreateFontW(-1000, 0, 0, 0, weight, italic as u32, 0, 0, DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, DEFAULT_QUALITY, 0, &name);
            let old = SelectObject(dc, font.into());
            let mut sum = 0.0;
            for (c, (_, n)) in letters {
                let mut w = 0;
                if GetCharWidth32W(dc, *c as u32, *c as u32, &mut w).as_bool() {
                    sum += w as f64 / 1000.0 * *n as f64;
                }
            }
            SelectObject(dc, old);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            sum
        }
    }

    /// The font to use in Word: the same one if it is installed, or else the one closest in width.
    pub fn pick(&self, f: Option<&Face>, letters: &Widths) -> Pick {
        let plain = Face { name: String::new(), bold: false, italic: false, serif: false, mono: false, caps: false };
        let f = f.unwrap_or(&plain);
        if let Some((name, heavy)) = self.family(&f.name) {
            return Pick { name, bold: f.bold && !heavy, italic: f.italic, scale: 100 };
        }
        // Typewriter type gives all letters the same width.
        let wide: Vec<f64> = letters.iter().filter(|(c, w)| c.is_alphabetic() && w.1 > 0).map(|(_, w)| w.0 / w.1 as f64).collect();
        let same = wide.len() >= 5 && wide.iter().all(|w| (w - wide[0]).abs() < 0.02);
        let like: &[&str] = match f {
            f if f.mono || same => &["Courier New", "Consolas"],
            f if f.serif => &["Times New Roman", "Cambria", "Georgia", "Book Antiqua", "Garamond"],
            _ => &["Arial", "Calibri", "Segoe UI", "Verdana", "Arial Narrow"],
        };
        let known: Widths = letters.iter().filter(|(c, _)| c.is_ascii_alphanumeric()).map(|(c, w)| (*c, *w)).collect();
        let want: f64 = known.values().map(|w| w.0).sum();
        let mut best = Pick { name: like[0].to_string(), bold: f.bold, italic: f.italic, scale: 100 };
        let mut off = f64::MAX;
        for name in like.iter().filter(|n| self.0.contains_key(&self::plain(n))) {
            let part = want / self.width(name, f.bold, f.italic, &known).max(0.001);
            // The first in the list looks best, so others have to fit clearly better.
            if want > 0.0 && part.ln().abs() + 0.03 < off {
                off = part.ln().abs();
                let scale = (part * 100.0).round().clamp(55.0, 140.0) as u32;
                best = Pick { name: name.to_string(), scale, ..best };
            }
        }
        best
    }
}
