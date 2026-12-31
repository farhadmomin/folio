//! Text recognition with the engine built into Windows. Nothing leaves the computer.
use crate::engine;
use hayro::RenderCache;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::core::HSTRING;

/// A recognized word in on-screen page points.
#[derive(Clone, Debug)]
pub struct Word {
    pub s: String,
    /// Where the baseline of the word starts and ends. It slopes on a crooked scan.
    pub from: [f32; 2],
    pub to: [f32; 2],
    pub size: f32,
}

fn string(h: &HSTRING) -> String {
    String::from_utf16_lossy(h)
}

/// Windows recognizes one document at a time here. Two at once can crash inside Windows.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Keep the Windows parts used here loaded, even after the thread that first asked for them ends.
fn ready() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| _ = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() });
}

/// Installed recognition languages as (tag, name).
pub fn languages() -> Vec<(String, String)> {
    static LAST: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(vec![]);
    ready();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    // While another tab is reading a scan, the window must not wait for it: the list from before is good enough.
    let Ok(_one) = ONE.try_lock() else { return last.clone() };
    let Ok(list) = OcrEngine::AvailableRecognizerLanguages() else { return vec![] };
    *last = list.into_iter().filter_map(|l| Some((string(&l.LanguageTag().ok()?), string(&l.DisplayName().ok()?)))).collect();
    last.clone()
}

fn read(engine: &OcrEngine, w: usize, h: usize, rgba: &[u8], scale: f32) -> windows::core::Result<Vec<Word>> {
    let mut bgra = rgba.to_vec();
    bgra.chunks_exact_mut(4).for_each(|c| c.swap(0, 2));
    let data = DataWriter::new()?;
    data.WriteBytes(&bgra)?;
    let image = SoftwareBitmap::CreateCopyFromBuffer(&data.DetachBuffer()?, BitmapPixelFormat::Bgra8, w as i32, h as i32)?;
    let found = engine.RecognizeAsync(&image)?.join()?;
    // Windows straightens a tilted page first, and its boxes refer to the straightened picture.
    let tilt = found.TextAngle().and_then(|a| a.Value()).unwrap_or(0.0).to_radians() as f32;
    let (sin, cos) = tilt.sin_cos();
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let place = |x: f32, y: f32| {
        let (x, y) = (x - cx, y - cy);
        [(cx + x * cos - y * sin) / scale, (cy + x * sin + y * cos) / scale]
    };
    let mut out = vec![];
    for line in found.Lines()? {
        // The boxes hug the ink, so work out the type size from which letters reach up or down.
        let mut words = vec![];
        for word in line.Words()? {
            let (s, r) = (string(&word.Text()?), word.BoundingRect()?);
            let tall = s.contains(|c: char| c.is_uppercase() || c.is_numeric() || "bdfhijklt()[]/".contains(c));
            let deep = s.contains(|c| "gjpqyQ,;()[]/".contains(c));
            let known = s.contains(char::is_alphanumeric);
            let (up, down) = (if tall { 0.72 } else { 0.53 }, if deep { 0.21 } else { 0.0 });
            words.push((s, r, down, known.then_some(r.Height / (up + down))));
        }
        let mut sizes: Vec<f32> = words.iter().filter_map(|w| w.3).collect();
        sizes.sort_by(f32::total_cmp);
        let size = sizes.get(sizes.len() / 2).copied().unwrap_or(words.iter().fold(8.0, |a, w| w.1.Height.max(a)));
        for (s, r, down, _) in words {
            let y = r.Y + r.Height - down * size;
            out.push(Word { s, from: place(r.X, y), to: place(r.X + r.Width, y), size: size / scale });
        }
    }
    Ok(out)
}

/// Recognize the given pages. With `skip`, pages that already hold text are left alone.
pub fn run(
    bytes: &Arc<Vec<u8>>,
    pages: &[usize],
    language: &str,
    skip: bool,
    done: &AtomicUsize,
    cancel: &AtomicBool,
) -> Result<Vec<(usize, Vec<Word>)>, String> {
    ready();
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let fail = |e: windows::core::Error| format!("Windows text recognition failed: {}", e.message());
    let lang = Language::CreateLanguage(&HSTRING::from(language)).map_err(fail)?;
    let engine = OcrEngine::TryCreateFromLanguage(&lang)
        .map_err(|_| "This recognition language is not installed in Windows.".to_string())?;
    let limit = OcrEngine::MaxImageDimension().unwrap_or(4000) as f32;
    let pdf = engine::open(bytes)?;
    let cache = RenderCache::new();
    let mut out = vec![];
    for &n in pages {
        if cancel.load(Ordering::Relaxed) {
            return Err("Text recognition cancelled. Nothing was changed.".into());
        }
        let Some(p) = pdf.pages().get(n) else { continue };
        let has_text = skip && engine::text_of(p).iter().filter(|c| !c.s.trim().is_empty()).count() > 15;
        if !has_text {
            let (w, h) = p.render_dimensions();
            let scale = (300.0f32 / 72.0).min((limit - 2.0) / w.max(h)).min((60e6 / (w * h).max(1.0)).sqrt());
            let (pw, ph, px) = engine::raster(p, &cache, scale);
            let words = read(&engine, pw, ph, &px, scale).map_err(fail)?;
            if !words.is_empty() {
                out.push((n, words));
            }
        }
        done.fetch_add(1, Ordering::Relaxed);
    }
    Ok(out)
}
