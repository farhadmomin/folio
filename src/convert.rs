//! Conversion from PDF to images, text and Word, and from images and Word to PDF.
use crate::edit;
use crate::engine::{self, Ch};
use hayro::RenderCache;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, metadata::Orientation};
use lopdf::{Document, Object, Stream, dictionary};
use std::io::Cursor;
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
        let (w, h, px) = engine::raster(p, &cache, (dpi / 72.0).min(16000.0 / w.max(h)));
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

struct Line {
    s: String,
    r: [f32; 4],
    size: f32,
}

fn lines(t: &[Ch]) -> Vec<Line> {
    let mut out: Vec<Line> = vec![];
    let mut fresh = true;
    for c in t {
        if c.s == "\n" {
            fresh = true;
            continue;
        }
        if fresh {
            out.push(Line { s: String::new(), r: c.r, size: 0.0 });
            fresh = false;
        }
        let l = out.last_mut().unwrap();
        l.s.push_str(&c.s);
        l.r = [l.r[0].min(c.r[0]), l.r[1].min(c.r[1]), l.r[2].max(c.r[2]), l.r[3].max(c.r[3])];
        l.size = l.size.max((c.r[3] - c.r[1]) / 1.02);
    }
    out.retain(|l| !l.s.trim().is_empty());
    out
}

/// Join lines that belong to one paragraph. Returns (text, type size, area).
/// `edge` is the right side of the table cell that holds the text, if any.
pub fn paragraphs(t: &[Ch], edge: Option<f32>) -> Vec<(String, f32, [f32; 4])> {
    let ls = lines(t);
    let right = ls.iter().fold(0.0f32, |a, l| a.max(l.r[2]));
    let mut out: Vec<(String, f32, [f32; 4])> = vec![];
    for (i, l) in ls.iter().enumerate() {
        let joins = i > 0 && {
            let p = &ls[i - 1];
            let step = l.r[1] - p.r[1];
            let same_size = (l.size - p.size).abs() < p.size * 0.12;
            let full = match edge {
                // In a narrow cell, a line is full if the next word would not have fit.
                Some(e) => {
                    let (n, first) = (l.s.trim().chars().count(), l.s.split_whitespace().next().map_or(0, |w| w.chars().count()));
                    p.r[2] + (l.r[2] - l.r[0]) * (first + 1) as f32 / n.max(1) as f32 > e - 3.0
                }
                None => p.r[2] > right - (right - p.r[0]) * 0.18,
            };
            let indented = l.r[0] > p.r[0] + l.size * 0.8;
            same_size && full && !indented && step > 0.0 && step < l.size * 1.7
        };
        let s = l.s.trim();
        match out.last_mut() {
            Some(p) if joins => {
                let split = p.0.ends_with('-') && s.starts_with(|c: char| c.is_lowercase());
                if split {
                    p.0.pop();
                } else {
                    p.0.push(' ');
                }
                p.0.push_str(s);
                p.2 = [p.2[0].min(l.r[0]), p.2[1].min(l.r[1]), p.2[2].max(l.r[2]), p.2[3].max(l.r[3])];
            }
            _ => out.push((s.to_string(), l.size, l.r)),
        }
    }
    out
}

pub fn text(pages: &[Vec<Ch>]) -> Vec<u8> {
    let page = |t: &Vec<Ch>| lines(t).iter().map(|l| l.s.trim().to_string()).collect::<Vec<_>>().join("\r\n");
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
        let mut head: Vec<u8> = vec![20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
        head.extend(crc32fast::hash(data).to_le_bytes());
        head.extend((data.len() as u32).to_le_bytes());
        head.extend((data.len() as u32).to_le_bytes());
        head.extend((name.len() as u16).to_le_bytes());
        head.extend([0, 0]);
        out.extend(b"PK\x03\x04");
        out.extend(&head);
        out.extend(name.as_bytes());
        out.extend(data);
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

/// One page per picture, no larger than A4.
pub fn from_images(files: &[PathBuf]) -> Result<Vec<u8>, String> {
    let mut d = Document::with_version("1.5");
    let root = d.new_object_id();
    let mut kids: Vec<Object> = vec![];
    for f in files {
        let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let bad = |e: &dyn std::fmt::Display| format!("Could not read {name}: {e}");
        let raw = std::fs::read(f).map_err(|e| bad(&e))?;
        let reader = ImageReader::new(Cursor::new(&raw)).with_guessed_format().map_err(|e| bad(&e))?;
        let jpeg = reader.format() == Some(ImageFormat::Jpeg);
        let mut dec = reader.into_decoder().map_err(|e| bad(&e))?;
        let turn = dec.orientation().unwrap_or(Orientation::NoTransforms);
        let kind = dec.color_type();
        let ((mut w, mut h), mut gray) = (dec.dimensions(), kind == image::ColorType::L8);
        // A plain JPEG goes in untouched, so it loses no quality.
        let keep = jpeg && turn == Orientation::NoTransforms && jpeg_parts(&raw).is_some_and(|n| n == if gray { 1 } else { 3 });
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
            out
        };
        let (long, short) = if w > h { (w, h) } else { (h, w) };
        let s = (842.0 / long as f32).min(595.0 / short as f32);
        let (pw, ph) = (w as f32 * s, h as f32 * s);
        let img = d.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64,
                "ColorSpace" => if gray { "DeviceGray" } else { "DeviceRGB" },
                "BitsPerComponent" => 8, "Filter" => "DCTDecode",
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

/// Convert a document with the installed copy of Microsoft Word.
pub fn from_word(f: &Path) -> Result<Vec<u8>, String> {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    use std::os::windows::process::CommandExt;
    let out = std::env::temp_dir().join(format!("folio-{}-{}.pdf", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_file(&out);
    // Paths travel in the environment, so odd file names cannot become commands. Macros stay off.
    let script = "$ErrorActionPreference='Stop'; \
        try { $w=New-Object -ComObject Word.Application } catch { exit 7 } \
        try { $w.Visible=$false; $w.DisplayAlerts=0; $w.AutomationSecurity=3; \
        $d=$w.Documents.Open($env:FOLIO_IN,$false,$true,$false); \
        $d.ExportAsFixedFormat($env:FOLIO_OUT,17); $d.Close(0) } finally { $w.Quit([ref]0) }";
    let r = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("FOLIO_IN", f)
        .env("FOLIO_OUT", &out)
        .creation_flags(0x0800_0000) // No console window.
        .output()
        .map_err(|e| e.to_string())?;
    let pdf = std::fs::read(&out);
    let _ = std::fs::remove_file(&out);
    match pdf {
        Ok(b) if r.status.success() => Ok(b),
        _ if r.status.code() == Some(7) => Err("Opening Word documents needs Microsoft Word.".into()),
        _ => Err("Word could not convert this file.".into()),
    }
}
