//! Printing through the Windows spooler. Each sheet is drawn here and sent as a bitmap.
use crate::engine;
use hayro::RenderCache;
use hayro::hayro_interpret::hayro_syntax::Pdf;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Printing::*;
use windows::Win32::Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
use windows::core::{PCWSTR, PWSTR, w};

const DM_OUT: u32 = 2;
const DM_PROMPT: u32 = 4;
const DM_IN: u32 = 8;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Installed printers and the position of the default one.
pub fn printers() -> (Vec<String>, usize) {
    let (mut need, mut count) = (0u32, 0u32);
    let flags = 2 | 4; // Local printers and printer connections.
    let mut names = vec![];
    unsafe {
        let _ = EnumPrintersW(flags, PCWSTR::null(), 4, None, &mut need, &mut count);
        // u64 storage keeps the returned structures aligned.
        let mut buf = vec![0u64; (need as usize).div_ceil(8)];
        let bytes = std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), buf.len() * 8);
        if need > 0 && EnumPrintersW(flags, PCWSTR::null(), 4, Some(bytes), &mut need, &mut count).is_ok() {
            let list = std::slice::from_raw_parts(buf.as_ptr().cast::<PRINTER_INFO_4W>(), count as usize);
            names = list.iter().filter_map(|p| p.pPrinterName.to_string().ok()).collect();
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        if GetDefaultPrinterW(Some(PWSTR(buf.as_mut_ptr())), &mut len).as_bool() {
            let name = String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]);
            if let Some(i) = names.iter().position(|n| *n == name) {
                return (names, i);
            }
        }
    }
    (names, 0)
}

/// The driver's settings block: paper size, tray, two-sided and so on.
#[derive(Clone)]
pub struct Settings(Vec<u64>);

/// Read a printer's settings, or let the user change them in the driver's own window.
pub fn settings(printer: &str, current: Option<&Settings>, ask: bool) -> Option<Settings> {
    let name = wide(printer);
    let name = PCWSTR(name.as_ptr());
    unsafe {
        let mut h = PRINTER_HANDLE::default();
        OpenPrinterW(name, &mut h, None).ok()?;
        let size = DocumentPropertiesW(None, h, name, None, None, 0);
        let mut out = None;
        if size > 0 {
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let mode = DM_OUT | if ask { DM_PROMPT } else { 0 } | if current.is_some() { DM_IN } else { 0 };
            let input = current.map(|c| c.0.as_ptr().cast::<DEVMODEW>());
            // 1 is IDOK. Cancelling the window returns 2 and keeps the old settings.
            if DocumentPropertiesW(None, h, name, Some(buf.as_mut_ptr().cast()), input, mode) == 1 {
                out = Some(Settings(buf));
            }
        }
        let _ = ClosePrinter(h);
        out
    }
}

#[derive(Clone)]
pub struct Job {
    pub printer: String,
    pub settings: Option<Settings>,
    pub name: String,
    /// Pages on each printed side. An empty side is fed through blank.
    pub sides: Vec<Vec<usize>>,
    pub per_side: usize,
    pub actual_size: bool,
    pub max_dpi: f32,
    /// Write to this file instead of the printer's own port. Used by the tests.
    pub output: Option<PathBuf>,
}

/// Group pages into printed sides, repeated for each copy.
pub fn sides(pages: &[usize], per_side: usize, copies: usize) -> Vec<Vec<usize>> {
    let one: Vec<Vec<usize>> = pages.chunks(per_side.max(1)).map(|c| c.to_vec()).collect();
    (0..copies.max(1)).flat_map(|_| one.clone()).collect()
}

/// Split one copy for printing both sides by hand: all fronts, then all backs.
pub fn by_hand(sides: &[Vec<usize>], copies: usize, reverse_backs: bool) -> (Vec<Vec<usize>>, Vec<Vec<usize>>) {
    let (mut fronts, mut backs) = (vec![], vec![]);
    for _ in 0..copies.max(1) {
        for pair in sides.chunks(2) {
            fronts.push(pair[0].clone());
            // A blank back keeps the stack in step when the page count is odd.
            backs.push(pair.get(1).cloned().unwrap_or_default());
        }
    }
    if reverse_backs {
        backs.reverse();
    }
    (fronts, backs)
}

pub struct Paper {
    /// Printable area in canvas pixels.
    pub w: usize,
    pub h: usize,
    pub dpi: f32,
    /// Shift from the printable area's middle to the paper's middle.
    pub shift: (f32, f32),
}

/// Draw one printed side as RGB.
pub fn compose<'a>(pdf: &'a Pdf, cache: &RenderCache<'a>, side: &[usize], per_side: usize, actual: bool, paper: &Paper) -> Vec<u8> {
    let list: Vec<_> = side.iter().filter_map(|&n| pdf.pages().get(n)).collect();
    let wide_page = list.first().is_some_and(|p| p.render_dimensions().0 > p.render_dimensions().1);
    // Two pages share a side best when the sheet is turned against the pages.
    let landscape = if per_side == 2 { !wide_page } else { wide_page };
    let turn = !list.is_empty() && landscape != (paper.w > paper.h);
    let (w, h) = if turn { (paper.h, paper.w) } else { (paper.w, paper.h) };
    let (cols, rows) = match (per_side, landscape) {
        (2, true) => (2, 1),
        (2, false) => (1, 2),
        (4, _) => (2, 2),
        _ => (1, 1),
    };
    let mut canvas = vec![255u8; w * h * 3];
    let (cw, ch) = (w as f32 / cols as f32, h as f32 / rows as f32);
    let pad = if per_side > 1 { paper.dpi * 0.08 } else { 0.0 };
    for (i, p) in list.iter().enumerate() {
        let (pw, ph) = p.render_dimensions();
        let whole = actual && per_side == 1;
        let scale = if whole { paper.dpi / 72.0 } else { ((cw - 2.0 * pad) / pw).min((ch - 2.0 * pad) / ph) };
        let (sw, sh, px) = engine::raster(p, cache, scale);
        let shift = match (whole, turn) {
            (false, _) => (0.0, 0.0),
            (true, false) => paper.shift,
            (true, true) => (paper.shift.1, -paper.shift.0),
        };
        let x = ((i % cols) as f32 * cw + (cw - sw as f32) / 2.0 + shift.0).round() as i64;
        let y = ((i / cols) as f32 * ch + (ch - sh as f32) / 2.0 + shift.1).round() as i64;
        for sy in 0..sh as i64 {
            let ty = y + sy;
            if ty < 0 || ty >= h as i64 {
                continue;
            }
            let (from, to) = ((-x).max(0), (w as i64 - x).min(sw as i64));
            for sx in from..to {
                let s = (sy as usize * sw + sx as usize) * 4;
                let d = (ty as usize * w + (x + sx) as usize) * 3;
                canvas[d..d + 3].copy_from_slice(&px[s..s + 3]);
            }
        }
    }
    if !turn {
        return canvas;
    }
    let mut out = vec![255u8; canvas.len()];
    for y in 0..h {
        for x in 0..w {
            let (s, d) = ((y * w + x) * 3, (x * paper.w + (paper.w - 1 - y)) * 3);
            out[d..d + 3].copy_from_slice(&canvas[s..s + 3]);
        }
    }
    out
}

struct Dc(HDC);
impl Drop for Dc {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

#[repr(C)]
struct Info {
    head: BITMAPINFOHEADER,
    colors: [u32; 256],
}

/// Send an RGB canvas to the printer in bands. Plain black and white pages go as 8-bit gray.
unsafe fn send(dc: HDC, px: &[u8], w: usize, h: usize, dest: (i32, i32)) -> bool {
    let gray = px.chunks_exact(3).all(|c| c[0] == c[1] && c[1] == c[2]);
    let row = (w * if gray { 1 } else { 3 }).next_multiple_of(4);
    let mut info = Info { head: Default::default(), colors: std::array::from_fn(|i| i as u32 * 0x010101) };
    let band = 512;
    let mut buf = vec![255u8; row * band];
    for top in (0..h).step_by(band) {
        let n = band.min(h - top);
        for y in 0..n {
            let src = &px[(top + y) * w * 3..(top + y + 1) * w * 3];
            let dst = &mut buf[y * row..(y + 1) * row];
            for (x, c) in src.chunks_exact(3).enumerate() {
                if gray {
                    dst[x] = c[0];
                } else {
                    dst[x * 3..x * 3 + 3].copy_from_slice(&[c[2], c[1], c[0]]);
                }
            }
        }
        info.head.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.head.biWidth = w as i32;
        info.head.biHeight = -(n as i32); // Negative means rows run from the top.
        info.head.biPlanes = 1;
        info.head.biBitCount = if gray { 8 } else { 24 };
        let y0 = (top as i64 * dest.1 as i64 / h as i64) as i32;
        let y1 = ((top + n) as i64 * dest.1 as i64 / h as i64) as i32;
        let ok = unsafe {
            StretchDIBits(
                dc,
                0,
                y0,
                dest.0,
                y1 - y0,
                0,
                0,
                w as i32,
                n as i32,
                Some(buf.as_ptr().cast::<c_void>()),
                (&raw const info).cast::<BITMAPINFO>(),
                DIB_RGB_COLORS,
                SRCCOPY,
            )
        };
        if ok <= 0 {
            return false;
        }
    }
    true
}

pub fn run(bytes: &Arc<Vec<u8>>, job: &Job, done: &AtomicUsize, cancel: &AtomicBool) -> Result<(), String> {
    let pdf = engine::open(bytes)?;
    let cache = RenderCache::new();
    let (printer, title) = (wide(&job.printer), wide(&job.name));
    let output = job.output.as_ref().map(|p| wide(&p.to_string_lossy()));
    unsafe {
        let mode = job.settings.as_ref().map(|s| s.0.as_ptr().cast::<DEVMODEW>());
        let dc = CreateDCW(w!("WINSPOOL"), PCWSTR(printer.as_ptr()), PCWSTR::null(), mode);
        if dc.is_invalid() {
            return Err(format!("Could not reach the printer \"{}\".", job.printer));
        }
        let dc = Dc(dc);
        let cap = |i| GetDeviceCaps(Some(dc.0), i);
        let (dw, dh, dpi) = (cap(HORZRES), cap(VERTRES), cap(LOGPIXELSX) as f32);
        if dw <= 0 || dh <= 0 || dpi <= 0.0 {
            return Err("The printer did not report its paper size.".into());
        }
        let f = (job.max_dpi / dpi).min(1.0);
        let middle = |whole: i32, offset: i32, area: i32| (whole as f32 / 2.0 - offset as f32 - area as f32 / 2.0) * f;
        let paper = Paper {
            w: (dw as f32 * f) as usize,
            h: (dh as f32 * f) as usize,
            dpi: dpi * f,
            shift: (
                middle(cap(PHYSICALWIDTH), cap(PHYSICALOFFSETX), dw),
                middle(cap(PHYSICALHEIGHT), cap(PHYSICALOFFSETY), dh),
            ),
        };
        let info = DOCINFOW {
            cbSize: size_of::<DOCINFOW>() as i32,
            lpszDocName: PCWSTR(title.as_ptr()),
            lpszOutput: output.as_ref().map_or(PCWSTR::null(), |o| PCWSTR(o.as_ptr())),
            ..Default::default()
        };
        if StartDocW(dc.0, &info) <= 0 {
            return Err("Printing was cancelled or the printer refused the job.".into());
        }
        SetStretchBltMode(dc.0, HALFTONE);
        for side in &job.sides {
            if cancel.load(Ordering::Relaxed) {
                AbortDoc(dc.0);
                return Err("Printing cancelled.".into());
            }
            let px = compose(&pdf, &cache, side, job.per_side, job.actual_size, &paper);
            let ok = StartPage(dc.0) > 0 && send(dc.0, &px, paper.w, paper.h, (dw, dh)) && EndPage(dc.0) > 0;
            if !ok {
                AbortDoc(dc.0);
                return Err("The printer stopped accepting the job.".into());
            }
            done.fetch_add(1, Ordering::Relaxed);
        }
        if EndDoc(dc.0) <= 0 {
            return Err("The printer did not finish the job.".into());
        }
    }
    Ok(())
}
