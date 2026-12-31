//! Conversion from PDF to images, text and Word, and from images and Word to PDF.
use crate::edit;
use crate::engine::{self, Ch};
use hayro::RenderCache;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, metadata::Orientation};
use lopdf::{Document, Object, Stream, dictionary};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub const IMAGES: &[&str] = &["png", "jpg", "jpeg", "bmp", "tif", "tiff", "webp", "gif"];
pub const WORD: &[&str] = &["docx", "doc", "rtf", "odt"];

pub fn is(p: &Path, kinds: &[&str]) -> bool {
    p.extension().is_some_and(|e| kinds.iter().any(|k| e.eq_ignore_ascii_case(k)))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum To {
    Word,
    Text,
    Png,
    Jpeg,
    /// Chosen pages as a separate PDF.
    Pdf,
}

impl To {
    pub fn ext(self) -> &'static str {
        match self {
            To::Word => "docx",
            To::Text => "txt",
            To::Png => "png",
            To::Jpeg => "jpg",
            To::Pdf => "pdf",
        }
    }
}

/// Where each page image goes. Existing files are never replaced.
pub fn image_names(dir: &Path, stem: &str, pages: &[usize], to: To) -> Result<Vec<PathBuf>, String> {
    let mut seen = std::collections::HashSet::new();
    let v: Vec<PathBuf> = pages
        .iter()
        .filter(|p| seen.insert(**p))
        .map(|p| dir.join(format!("{stem}-page-{:03}.{}", p + 1, to.ext())))
        .collect();
    match v.iter().find(|p| p.exists()) {
        Some(p) => Err(format!("{} is already there. Pick another folder.", p.file_name().unwrap_or_default().to_string_lossy())),
        None => Ok(v),
    }
}

pub fn encode_jpeg(img: &image::RgbImage) -> Result<Vec<u8>, String> {
    let mut out = vec![];
    JpegEncoder::new_with_quality(&mut out, 90).encode_image(img).map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn images(bytes: &Arc<Vec<u8>>, pages: &[usize], names: &[PathBuf], dpi: f32, done: &AtomicUsize, cancel: &AtomicBool) -> Result<(), String> {
    let pdf = engine::open(bytes)?;
    let cache = RenderCache::new();
    let mut seen = std::collections::HashSet::new();
    for (&n, name) in pages.iter().filter(|p| seen.insert(**p)).zip(names) {
        if cancel.load(Ordering::Relaxed) {
            return Err(format!("Stopped after {} images.", done.load(Ordering::Relaxed)));
        }
        let p = pdf.pages().get(n).ok_or("Page not found")?;
        let (w, h) = p.render_dimensions();
        // A poster at full sharpness would need more memory than the computer may have.
        let (w, h, px) = engine::raster(p, &cache, (dpi / 72.0).min(16000.0 / w.max(h)).min((80e6 / (w * h).max(1.0)).sqrt()));
        let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|c| [c[0], c[1], c[2]]).collect();
        let img = image::RgbImage::from_raw(w as u32, h as u32, rgb).ok_or("Could not draw the page")?;
        let mut out = vec![];
        if is(name, &["jpg"]) {
            out = encode_jpeg(&img)?;
        } else {
            img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png).map_err(|e| e.to_string())?;
        }
        std::fs::write(name, out).map_err(|e| format!("Could not write the image: {e}"))?;
        done.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

pub fn text(pages: &[Vec<Ch>]) -> Vec<u8> {
    let page = |t: &Vec<Ch>| {
        let s: String = t.iter().map(|c| c.s.as_str()).collect();
        s.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\r\n")
    };
    pages.iter().map(page).collect::<Vec<_>>().join("\r\n\r\n").into_bytes()
}

pub fn xml(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            // Word refuses files that contain other control characters.
            c if (c as u32) < 32 || matches!(c as u32, 0xFFFE | 0xFFFF) => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

/// An uncompressed zip archive, which is all a .docx needs.
pub fn zip(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let (mut out, mut dir): (Vec<u8>, Vec<u8>) = (vec![], vec![]);
    for (name, data) in files {
        let at = out.len() as u32;
        // Pictures are small already.
        let plain = name.ends_with(".xml") || name.ends_with(".rels");
        let mut small = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
        let small = if plain && small.write_all(data).is_ok() { small.finish().ok() } else { None };
        let mut head: Vec<u8> = vec![20, 0, 0, 0, if small.is_some() { 8 } else { 0 }, 0, 0, 0, 0x21, 0];
        head.extend(crc32fast::hash(data).to_le_bytes());
        head.extend((small.as_ref().unwrap_or(data).len() as u32).to_le_bytes());
        head.extend((data.len() as u32).to_le_bytes());
        head.extend((name.len() as u16).to_le_bytes());
        head.extend([0, 0]);
        out.extend(b"PK\x03\x04");
        out.extend(&head);
        out.extend(name.as_bytes());
        out.extend(small.as_ref().unwrap_or(data));
        dir.extend(b"PK\x01\x02\x14\x00");
        dir.extend(&head);
        dir.extend([0; 10]);
        dir.extend(at.to_le_bytes());
        dir.extend(name.as_bytes());
    }
    let (at, n) = (out.len() as u32, files.len() as u16);
    out.extend(&dir);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(n.to_le_bytes());
    out.extend(n.to_le_bytes());
    out.extend((dir.len() as u32).to_le_bytes());
    out.extend(at.to_le_bytes());
    out.extend([0, 0]);
    out
}

/// Where the pictures of a TIFF file start. A scan of many pages is kept as one file with one picture for each page.
fn tiff_pages(raw: &[u8]) -> Vec<u32> {
    let little = match raw.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") => false,
        _ => return vec![],
    };
    let num = |at: usize, n: usize| -> Option<usize> {
        let b = raw.get(at..at + n)?;
        Some(if little { b.iter().rev().fold(0, |a, x| a << 8 | *x as usize) } else { b.iter().fold(0, |a, x| a << 8 | *x as usize) })
    };
    let (mut out, mut at) = (vec![], num(4, 4));
    // A damaged file may lead in circles.
    while let Some(a) = at.filter(|a| *a > 0 && !out.contains(&(*a as u32)) && out.len() < 5000) {
        let Some(n) = num(a, 2) else { break };
        out.push(a as u32);
        at = num(a + 2 + n * 12, 4);
    }
    out
}

#[cfg(test)]
pub fn from_images(files: &[PathBuf]) -> Result<Vec<u8>, String> {
    pictures(files, &AtomicUsize::new(0), &AtomicBool::new(false))
}

/// One page per picture, no larger than A4.
pub fn pictures(files: &[PathBuf], done: &AtomicUsize, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let mut d = Document::with_version("1.5");
    let root = d.new_object_id();
    let mut kids: Vec<Object> = vec![];
    for f in files {
        let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let bad = |e: &dyn std::fmt::Display| format!("Could not read {name}: {e}");
        let mut raw = std::fs::read(f).map_err(|e| bad(&e))?;
        let pages = tiff_pages(&raw);
        let little = raw.first() == Some(&b'I');
      for at in pages.iter().map(|p| Some(*p)).chain(pages.is_empty().then_some(None)) {
        if cancel.load(Ordering::Relaxed) {
            return Err("Stopped. No PDF was made.".into());
        }
        if let Some(a) = at {
            // The file is read as if this page were its first.
            raw[4..8].copy_from_slice(&if little { a.to_le_bytes() } else { a.to_be_bytes() });
        }
        let reader = ImageReader::new(Cursor::new(&raw)).with_guessed_format().map_err(|e| bad(&e))?;
        let jpeg = reader.format() == Some(ImageFormat::Jpeg);
        let mut dec = reader.into_decoder().map_err(|e| bad(&e))?;
        let turn = dec.orientation().unwrap_or(Orientation::NoTransforms);
        let kind = dec.color_type();
        let ((mut w, mut h), mut gray) = (dec.dimensions(), kind == image::ColorType::L8);
        // A plain JPEG goes in untouched, so it loses no quality.
        let keep = jpeg && turn == Orientation::NoTransforms && jpeg_parts(&raw).is_some_and(|n| n == if gray { 1 } else { 3 });
        let mut exact = false;
        let data = if keep {
            raw.clone()
        } else {
            let mut img = DynamicImage::from_decoder(dec).map_err(|e| bad(&e))?;
            img.apply_orientation(turn);
            (w, h, gray) = (img.width(), img.height(), false);
            // Clear areas become white, as on paper.
            let mut rgb = Vec::with_capacity((w * h * 3) as usize);
            for p in img.to_rgba8().pixels() {
                let a = p[3] as u32;
                rgb.extend((0..3).map(|i| ((p[i] as u32 * a + 255 * (255 - a)) / 255) as u8));
            }
            let rgb = image::RgbImage::from_raw(w, h, rgb).ok_or("Could not read the picture")?;
            let mut out = vec![];
            JpegEncoder::new_with_quality(&mut out, 93).encode_image(&rgb).map_err(|e| bad(&e))?;
            // Screenshots and drawings stay exactly as they are, where that does not make the file much larger.
            let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::new(6));
            z.write_all(rgb.as_raw()).map_err(|e| bad(&e))?;
            let packed = z.finish().map_err(|e| bad(&e))?;
            if packed.len() <= out.len() + out.len() / 4 {
                (out, exact) = (packed, true);
            }
            out
        };
        let (long, short) = if w > h { (w, h) } else { (h, w) };
        let s = (842.0 / long as f32).min(595.0 / short as f32);
        let (pw, ph) = (w as f32 * s, h as f32 * s);
        let img = d.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64,
                "ColorSpace" => if gray { "DeviceGray" } else { "DeviceRGB" },
                "BitsPerComponent" => 8, "Filter" => if exact { "FlateDecode" } else { "DCTDecode" },
            },
            data,
        ));
        let c = d.add_object(Stream::new(dictionary! {}, format!("q {pw} 0 0 {ph} 0 0 cm /I Do Q").into_bytes()));
        kids.push(
            d.add_object(dictionary! {
                "Type" => "Page", "Parent" => root, "Contents" => c,
                "MediaBox" => vec![0.into(), 0.into(), pw.into(), ph.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "I" => img } },
            })
            .into(),
        );
      }
        done.fetch_add(1, Ordering::Relaxed);
    }
    if kids.is_empty() {
        return Err("No pictures were chosen.".into());
    }
    d.objects.insert(root, dictionary! { "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids }.into());
    let cat = d.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
    d.trailer.set("Root", cat);
    edit::save(&mut d)
}

/// The number of color channels stored in a JPEG.
fn jpeg_parts(b: &[u8]) -> Option<u8> {
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xFF {
            return None;
        }
        match b[i + 1] {
            0xFF => i += 1,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return Some(b[i + 9]),
            _ => i += 2 + u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize,
        }
    }
    None
}

#[cfg(test)]
pub fn from_word(f: &Path) -> Result<Vec<u8>, String> {
    word(f, &AtomicBool::new(false))
}

/// Convert a document with the installed copy of Microsoft Word.
pub fn word(f: &Path, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    use std::os::windows::process::CommandExt;
    let out = std::env::temp_dir().join(format!("folio-{}-{}.pdf", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
    let started = out.with_extension("txt");
    let _ = std::fs::remove_file(&out);
    // Paths travel in the environment, so odd file names cannot become commands. Macros stay off.
    // A password is given so that a protected file fails at once: Word would ask for it in a window nobody sees.
    // The copy of Word started here is written down, so that it can be closed if the work is stopped.
    let script = "$ErrorActionPreference='Stop'; \
        $old=@(Get-Process WINWORD -ErrorAction SilentlyContinue | ForEach-Object { $_.Id }); \
        try { $w=New-Object -ComObject Word.Application } catch { exit 7 } \
        try { (@(Get-Process WINWORD -ErrorAction SilentlyContinue | Where-Object { $old -notcontains $_.Id } | ForEach-Object { $_.Id }) -join ' ') | Set-Content -LiteralPath $env:FOLIO_STARTED } catch {} \
        try { $w.Visible=$false; $w.DisplayAlerts=0; $w.AutomationSecurity=3; \
        $d=$w.Documents.Open($env:FOLIO_IN,$false,$true,$false,'no password'); \
        $d.ExportAsFixedFormat($env:FOLIO_OUT,17); $d.Close(0) } finally { $w.Quit([ref]0) }";
    let shell = |script: &str| {
        let mut c = std::process::Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-Command", script]).creation_flags(0x0800_0000); // No console window.
        c
    };
    let mut run = shell(script).env("FOLIO_IN", f).env("FOLIO_OUT", &out).env("FOLIO_STARTED", &started).spawn().map_err(|e| e.to_string())?;
    let status = loop {
        match run.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if !cancel.load(Ordering::Relaxed) => std::thread::sleep(std::time::Duration::from_millis(80)),
            _ => break None,
        }
    };
    if status.is_none() {
        // Word may still be starting. It is let in first, or it would stay behind unseen with nobody to close it.
        for _ in 0..250 {
            if started.exists() || !matches!(run.try_wait(), Ok(None)) { break; }
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        let _ = run.kill();
        let _ = run.wait();
        // Only a copy of Word without a window is closed: one the person works in always has a window.
        let ids: String = std::fs::read_to_string(&started).unwrap_or_default().chars().filter(|c| c.is_ascii_digit() || *c == ' ').collect();
        let stop = "foreach ($i in ($env:FOLIO_IDS -split ' ')) { if ($i) { Get-Process -Id $i -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -eq 'WINWORD' -and $_.MainWindowHandle -eq 0 } | Stop-Process -Force } }";
        let _ = shell(stop).env("FOLIO_IDS", ids).status();
    }
    let pdf = std::fs::read(&out);
    let _ = std::fs::remove_file(&out);
    let _ = std::fs::remove_file(&started);
    match (status, pdf) {
        (None, _) => Err("Stopped. The Word file was not opened.".into()),
        (Some(s), Ok(b)) if s.success() => Ok(b),
        (Some(s), _) if s.code() == Some(7) => Err("Opening Word documents needs Microsoft Word.".into()),
        _ => Err("Word could not convert this file. If it is protected with a password, take the password off in Word first.".into()),
    }
}
