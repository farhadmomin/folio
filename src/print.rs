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
use windows::Win32::Storage::Xps::{AbortDoc, DC_DUPLEX, DC_PAPERNAMES, DC_PAPERS, DC_PAPERSIZE, DeviceCapabilitiesW, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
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

impl Settings {
    fn mode(&self) -> &DEVMODEW {
        // The driver filled at least this structure, and u64 storage keeps it aligned.
        unsafe { &*self.0.as_ptr().cast() }
    }

    /// The driver's number for the paper in use.
    pub fn paper(&self) -> i16 {
        unsafe { self.mode().Anonymous1.Anonymous1.dmPaperSize }
    }

    pub fn landscape(&self) -> bool {
        unsafe { self.mode().Anonymous1.Anonymous1.dmOrientation == 2 }
    }

    /// How the printer turns the paper by itself: 1 for one side, 2 on the long edge, 3 on the short edge.
    pub fn duplex(&self) -> i16 {
        self.mode().dmDuplex.0
    }

    pub fn with_duplex(&self, printer: &str, way: i16) -> Settings {
        let mut new = self.clone();
        unsafe {
            let m = &mut *new.0.as_mut_ptr().cast::<DEVMODEW>();
            m.dmDuplex.0 = way;
            m.dmFields.0 |= DM_DUPLEX.0;
        }
        settings(printer, Some(&new), false).unwrap_or(new)
    }

    /// The same settings with another paper or orientation, checked by the driver.
    pub fn with(&self, printer: &str, paper: Option<i16>, landscape: Option<bool>) -> Settings {
        let mut new = self.clone();
        unsafe {
            let m = &mut *new.0.as_mut_ptr().cast::<DEVMODEW>();
            if let Some(p) = paper {
                m.Anonymous1.Anonymous1.dmPaperSize = p;
                // A name or measured size left from before would win over the number.
                m.dmFields.0 = m.dmFields.0 & !(DM_PAPERLENGTH.0 | DM_PAPERWIDTH.0 | DM_FORMNAME.0) | DM_PAPERSIZE.0;
            }
            if let Some(l) = landscape {
                m.Anonymous1.Anonymous1.dmOrientation = if l { 2 } else { 1 };
                m.dmFields.0 |= DM_ORIENTATION.0;
            }
        }
        settings(printer, Some(&new), false).unwrap_or(new)
    }
}

/// Whether a printer can print both sides by itself.
pub fn two_sided(printer: &str) -> bool {
    let name = wide(printer);
    unsafe { DeviceCapabilitiesW(PCWSTR(name.as_ptr()), PCWSTR::null(), DC_DUPLEX, None, None) == 1 }
}

/// A paper the printer knows.
#[derive(Clone, Debug)]
pub struct Size {
    pub id: i16,
    pub name: String,
}

/// The papers of a printer, with the common ones first.
pub fn sizes(printer: &str) -> Vec<Size> {
    let name = wide(printer);
    let name = PCWSTR(name.as_ptr());
    let ask = |what, out: Option<PWSTR>| unsafe { DeviceCapabilitiesW(name, PCWSTR::null(), what, out, None) }.max(0) as usize;
    let n = ask(DC_PAPERS, None).min(ask(DC_PAPERNAMES, None)).min(ask(DC_PAPERSIZE, None));
    // Room to spare, in case the driver adds a paper between the calls.
    let (mut ids, mut names, mut mm) = (vec![0u16; n + 64], vec![0u16; (n + 64) * 64], vec![[0i32; 2]; n + 64]);
    let n = n.min(ask(DC_PAPERS, Some(PWSTR(ids.as_mut_ptr()))));
    let n = n.min(ask(DC_PAPERNAMES, Some(PWSTR(names.as_mut_ptr()))));
    let n = n.min(ask(DC_PAPERSIZE, Some(PWSTR(mm.as_mut_ptr().cast()))));
    let mut out: Vec<Size> = (0..n)
        .map(|i| {
            let s = &names[i * 64..(i + 1) * 64];
            let s = String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(64)]);
            // Sizes come in tenths of a millimeter.
            let [w, h] = mm[i].map(|v| (v as f32 / 10.0).round());
            Size { id: ids[i] as i16, name: if w > 0.0 && h > 0.0 { format!("{}  ({w} × {h} mm)", s.trim()) } else { s.trim().into() } }
        })
        .filter(|s| !s.name.is_empty())
        .collect();
    // A4, A3, A5, Letter, Legal, Tabloid, B5, B4.
    let common = [9, 8, 11, 1, 5, 3, 13, 12];
    out.sort_by_key(|s| common.iter().position(|c| *c == s.id).unwrap_or(common.len()));
    out
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Scale {
    /// As large as the printable area allows.
    Fit,
    Actual,
    /// Actual size, but pages too large for the paper are made smaller.
    Shrink,
    Percent(f32),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Turn {
    /// Whichever way gives the largest pages.
    Auto,
    Portrait,
    Landscape,
}

/// How pages follow each other on a sheet.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Order {
    Across,
    AcrossBack,
    Down,
    DownBack,
}

/// How pages are put on paper.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Layout {
    pub cols: usize,
    pub rows: usize,
    /// Rows and columns may change places if that makes the pages larger.
    pub swap: bool,
    pub scale: Scale,
    pub turn: Turn,
    pub order: Order,
    pub border: bool,
    /// One page over several sheets.
    pub poster: Option<Poster>,
    /// Upside down, for backs of a stack that was turned over the other way.
    pub flip: bool,
}

/// A side of a poster is written as the page, which part of it, columns, rows, and 1 if the sheets lie on their side.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Poster {
    pub by: By,
    /// How much neighboring sheets share, in millimeters.
    pub overlap: f32,
    /// Small marks where the sheets meet.
    pub marks: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum By {
    Sheets(usize, usize),
    Percent(f32),
}

/// Stands for an empty place on a side.
pub const BLANK: usize = usize::MAX;

impl Default for Layout {
    fn default() -> Self {
        Self { cols: 1, rows: 1, swap: true, scale: Scale::Fit, turn: Turn::Auto, order: Order::Across, border: false, poster: None, flip: false }
    }
}

impl Layout {
    pub fn per_side(&self) -> usize {
        self.cols * self.rows
    }

    /// Pages per sheet as one number: 1, 2, 4, 6, 9 or 16.
    pub fn sheet_of(self, n: usize) -> Self {
        let rows = (1..=n).filter(|r| n % r == 0 && r * r <= n).max().unwrap_or(1);
        Self { cols: n / rows, rows, swap: true, ..self }
    }

    /// Columns, rows and whether the sheet lies on its side, for pages like this one.
    pub fn arrange(&self, page: (f32, f32), paper: (f32, f32)) -> (usize, usize, bool) {
        let (short, long) = (paper.0.min(paper.1), paper.0.max(paper.1));
        let mut best = (0.0, (self.cols, self.rows, false));
        // The way the page itself lies is tried first, so it wins a draw.
        let own = page.0 > page.1;
        for land in [own, !own] {
            if (self.turn == Turn::Portrait && land) || (self.turn == Turn::Landscape && !land) {
                continue;
            }
            let (w, h) = if land { (long, short) } else { (short, long) };
            let size = |(c, r): (usize, usize)| (w / c as f32 / page.0).min(h / r as f32 / page.1);
            let (few, many) = (self.cols.min(self.rows), self.cols.max(self.rows));
            let mut grid = if !self.swap { (self.cols, self.rows) } else if land { (many, few) } else { (few, many) };
            // More pages along the long edge is what people expect, unless the other way is clearly larger.
            if self.swap && size((grid.1, grid.0)) > size(grid) * 1.1 {
                grid = (grid.1, grid.0);
            }
            if size(grid) > best.0 * 1.001 {
                best = (size(grid), (grid.0, grid.1, land));
            }
        }
        best.1
    }

    /// Columns, rows and whether the sheets lie on their side, for a page over several sheets of this printable area. All in points.
    pub fn poster_grid(&self, page: (f32, f32), area: (f32, f32)) -> (usize, usize, bool) {
        let Some(p) = self.poster else { return (1, 1, false) };
        let (short, long, over) = (area.0.min(area.1), area.0.max(area.1), p.overlap / 25.4 * 72.0);
        let mut best: Option<(f32, (usize, usize, bool))> = None;
        for land in [false, true] {
            if (self.turn == Turn::Portrait && land) || (self.turn == Turn::Landscape && !land) { continue; }
            let (w, h) = if land { (long, short) } else { (short, long) };
            let (grid, good) = match p.by {
                By::Sheets(c, r) => {
                    let all = |n: usize, one: f32| n as f32 * (one - over) + over;
                    ((c, r), (all(c, w) / page.0).min(all(r, h) / page.1))
                }
                By::Percent(k) => {
                    // A sheet for less than a hundredth of its size would be wasted.
                    let need = |size: f32, one: f32| (((size * k / 100.0 - over) / (one - over).max(1.0) - 0.01).ceil() as usize).clamp(1, 20);
                    let g = (need(page.0, w), need(page.1, h));
                    (g, 1.0 / (g.0 * g.1) as f32)
                }
            };
            if best.is_none_or(|b| good > b.0 * 1.001) { best = Some((good, (grid.0, grid.1, land))); }
        }
        best.map_or((1, 1, false), |b| b.1)
    }

    /// Column and row of the page at this position.
    fn cell(&self, i: usize, cols: usize, rows: usize) -> (usize, usize) {
        match self.order {
            Order::Across => (i % cols, i / cols),
            Order::AcrossBack => (cols - 1 - i % cols, i / cols),
            Order::Down => (i / rows, i % rows),
            Order::DownBack => (cols - 1 - i / rows, i % rows),
        }
    }
}

#[derive(Clone)]
pub struct Job {
    pub printer: String,
    pub settings: Option<Settings>,
    pub name: String,
    /// Pages on each printed side. An empty side is fed through blank.
    pub sides: Vec<Vec<usize>>,
    pub layout: Layout,
    pub max_dpi: f32,
    /// Write to this file instead of the printer's own port. Used by the tests.
    pub output: Option<PathBuf>,
}

/// Group pages into printed sides, repeated for each copy.
pub fn sides(pages: &[usize], per_side: usize, copies: usize) -> Vec<Vec<usize>> {
    let one: Vec<Vec<usize>> = pages.chunks(per_side.max(1)).map(|c| c.to_vec()).collect();
    (0..copies.max(1)).flat_map(|_| one.clone()).collect()
}

/// The sides of a booklet: folded in the middle, the pages follow each other. Every sheet has four pages.
pub fn booklet(pages: &[usize]) -> Vec<Vec<usize>> {
    let n = pages.len().next_multiple_of(4);
    let at = |i: usize| pages.get(i).copied().unwrap_or(BLANK);
    (0..n / 2).map(|s| if s % 2 == 0 { vec![at(n - 1 - s), at(s)] } else { vec![at(s), at(n - 1 - s)] }).collect()
}

/// The sides of a poster, for pages of these sizes and this printable area.
pub fn poster(pages: &[usize], sizes: &[(f32, f32)], layout: &Layout, area: (f32, f32)) -> Vec<Vec<usize>> {
    pages.iter().flat_map(|p| {
        let (c, r, land) = layout.poster_grid(sizes[*p], area);
        (0..c * r).map(move |i| vec![*p, i, c, r, land as usize])
    }).collect()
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

#[derive(Clone, Copy, Debug)]
pub struct Paper {
    /// Printable area in canvas pixels.
    pub w: usize,
    pub h: usize,
    pub dpi: f32,
    /// The whole sheet, and where the printable area starts on it.
    pub full: (f32, f32),
    pub from: (f32, f32),
}

impl Paper {
    /// Shift from the printable area's middle to the paper's middle.
    fn shift(&self) -> (f32, f32) {
        (self.full.0 / 2.0 - self.from.0 - self.w as f32 / 2.0, self.full.1 / 2.0 - self.from.1 - self.h as f32 / 2.0)
    }
}

/// One side as it is read, before it is turned to suit the printer.
struct Side {
    w: usize,
    h: usize,
    px: Vec<u8>,
    turned: bool,
    /// Size of the first page compared with the PDF.
    scale: f32,
}

/// The most pixels drawn for one page, so a large plan at full size cannot exhaust memory.
const MOST: f32 = 80e6;

/// One sheet of a poster.
fn draw_part<'a>(pdf: &'a Pdf, cache: &RenderCache<'a>, side: &[usize], poster: &Poster, paper: &Paper) -> Side {
    let &[page, at, cols, rows, land] = side else { return Side { w: paper.w, h: paper.h, px: vec![255; paper.w * paper.h * 3], turned: false, scale: 1.0 } };
    let turned = (land == 1) != (paper.w > paper.h);
    let (w, h) = if turned { (paper.h, paper.w) } else { (paper.w, paper.h) };
    let mut canvas = vec![255u8; w * h * 3];
    let Some(p) = pdf.pages().get(page) else { return Side { w, h, px: canvas, turned, scale: 1.0 } };
    let (pw, ph) = p.render_dimensions();
    let over = (poster.overlap / 25.4 * paper.dpi).min(w.min(h) as f32 / 2.0);
    let (sw, sh) = (w as f32 - over, h as f32 - over);
    let (all_w, all_h) = (cols as f32 * sw + over, rows as f32 * sh + over);
    let full = paper.dpi / 72.0;
    let scale = match poster.by { By::Sheets(..) => (all_w / pw).min(all_h / ph), By::Percent(k) => full * k / 100.0 };
    let (col, row) = (at % cols, at / cols);
    // Where this sheet starts on the enlarged page, which is centered on all sheets together.
    let from = [col as f32 * sw - (all_w - pw * scale) / 2.0, row as f32 * sh - (all_h - ph * scale) / 2.0];
    let less = (MOST / (w as f32 * h as f32)).sqrt().min(1.0).min(60000.0 / w.max(h) as f32);
    let (rw, rh) = (((w as f32 * less) as usize).max(1), ((h as f32 * less) as usize).max(1));
    let px = engine::part(p, cache, scale * less, from.map(|v| v * less), rw, rh);
    for y in 0..h {
        let line = (y * rh / h) * rw;
        for x in 0..w {
            let s = (line + x * rw / w) * 4;
            canvas[(y * w + x) * 3..][..3].copy_from_slice(&px[s..s + 3]);
        }
    }
    if poster.marks {
        // Neighbors have their marks on the same spot of the picture: cut one sheet there and lay it on the other.
        let (long, t) = ((paper.dpi * 0.2) as usize, (paper.dpi / 150.0).round().max(1.0) as usize);
        let half = (over / 2.0) as usize;
        let mut fill = |x0: usize, y0: usize, x1: usize, y1: usize| for y in y0..y1.min(h) { for x in x0..x1.min(w) { canvas[(y * w + x) * 3..][..3].fill(110); } };
        let xs = [(col > 0, half), (col + 1 < cols, w.saturating_sub(half + t))];
        let ys = [(row > 0, half), (row + 1 < rows, h.saturating_sub(half + t))];
        for (_, x) in xs.iter().filter(|x| x.0) {
            fill(*x, 0, x + t, long);
            fill(*x, h.saturating_sub(long), x + t, h);
        }
        for (_, y) in ys.iter().filter(|y| y.0) {
            fill(0, *y, long, y + t);
            fill(w.saturating_sub(long), *y, w, y + t);
        }
    }
    Side { w, h, px: canvas, turned, scale: scale / full }
}

fn draw<'a>(pdf: &'a Pdf, cache: &RenderCache<'a>, side: &[usize], layout: &Layout, paper: &Paper) -> Side {
    let mut s = match &layout.poster {
        Some(p) => draw_part(pdf, cache, side, p, paper),
        None => draw_side(pdf, cache, side, layout, paper),
    };
    if layout.flip {
        let n = s.w * s.h;
        for i in 0..n / 2 { for c in 0..3 { s.px.swap(i * 3 + c, (n - 1 - i) * 3 + c); } }
    }
    s
}

fn draw_side<'a>(pdf: &'a Pdf, cache: &RenderCache<'a>, side: &[usize], layout: &Layout, paper: &Paper) -> Side {
    // Empty places keep their position.
    let list: Vec<_> = side.iter().enumerate().filter_map(|(i, &n)| Some((i, pdf.pages().get(n)?))).collect();
    let (mut cols, mut rows, mut turned) = (1, 1, false);
    if let Some((_, p)) = list.first() {
        let land;
        (cols, rows, land) = layout.arrange(p.render_dimensions(), (paper.w as f32, paper.h as f32));
        turned = land != (paper.w > paper.h);
    }
    let (w, h) = if turned { (paper.h, paper.w) } else { (paper.w, paper.h) };
    let mut canvas = vec![255u8; w * h * 3];
    let (cw, ch) = (w as f32 / cols as f32, h as f32 / rows as f32);
    let several = layout.per_side() > 1;
    let pad = if several { paper.dpi * 0.08 } else { 0.0 };
    let (full, mut shift) = (paper.dpi / 72.0, paper.shift());
    // The whole side is turned around afterwards.
    if layout.flip { shift = (-shift.0, -shift.1); }
    let mut first = None;
    for &(i, p) in &list {
        let (pw, ph) = p.render_dimensions();
        let fit = ((cw - 2.0 * pad) / pw).min((ch - 2.0 * pad) / ph);
        let scale = match layout.scale {
            _ if several => fit,
            Scale::Fit => fit,
            Scale::Actual => full,
            Scale::Shrink => fit.min(full),
            Scale::Percent(p) => full * p / 100.0,
        };
        first.get_or_insert(scale / full);
        // Drawn smaller and enlarged if it would be too big.
        let less = (MOST / (pw * ph * scale * scale)).sqrt().min(1.0).min(60000.0 / (pw.max(ph) * scale));
        let (rw, rh, px) = engine::raster(p, cache, scale * less);
        let (sw, sh) = if less < 1.0 { ((pw * scale) as usize, (ph * scale) as usize) } else { (rw, rh) };
        // Filling the printable area leaves no room to center on the paper instead.
        let shift = match (several || scale >= fit * 0.999 && scale <= fit * 1.001, turned) {
            (true, _) => (0.0, 0.0),
            (false, false) => shift,
            (false, true) => (shift.1, -shift.0),
        };
        let (col, row) = layout.cell(i, cols, rows);
        let x = (col as f32 * cw + (cw - sw as f32) / 2.0 + shift.0).round() as i64;
        let y = (row as f32 * ch + (ch - sh as f32) / 2.0 + shift.1).round() as i64;
        let (from, to) = ((-x).max(0), (w as i64 - x).min(sw as i64));
        for sy in (-y).max(0)..(h as i64 - y).min(sh as i64) {
            let line = (sy as usize * rh / sh).min(rh - 1) * rw;
            for sx in from..to {
                let s = (line + if less < 1.0 { (sx as usize * rw / sw).min(rw - 1) } else { sx as usize }) * 4;
                let d = ((y + sy) as usize * w + (x + sx) as usize) * 3;
                canvas[d..d + 3].copy_from_slice(&px[s..s + 3]);
            }
        }
        if layout.border && several {
            let t = (paper.dpi / 150.0).round().max(1.0) as i64;
            let mut fill = |x0: i64, y0: i64, x1: i64, y1: i64| {
                for y in y0.max(0)..y1.min(h as i64) {
                    for x in x0.max(0)..x1.min(w as i64) {
                        let d = (y as usize * w + x as usize) * 3;
                        canvas[d..d + 3].fill(90);
                    }
                }
            };
            let (x1, y1) = (x + sw as i64, y + sh as i64);
            fill(x - t, y - t, x1 + t, y);
            fill(x - t, y1, x1 + t, y1 + t);
            fill(x - t, y, x, y1);
            fill(x1, y, x1 + t, y1);
        }
    }
    Side { w, h, px: canvas, turned, scale: first.unwrap_or(1.0) }
}

/// Draw one printed side as RGB, the way the printer takes it.
pub fn compose<'a>(pdf: &'a Pdf, cache: &RenderCache<'a>, side: &[usize], layout: &Layout, paper: &Paper) -> Vec<u8> {
    let s = draw(pdf, cache, side, layout, paper);
    if !s.turned {
        return s.px;
    }
    let mut out = vec![255u8; s.px.len()];
    for y in 0..s.h {
        for x in 0..s.w {
            let (from, to) = ((y * s.w + x) * 3, (x * paper.w + (paper.w - 1 - y)) * 3);
            out[to..to + 3].copy_from_slice(&s.px[from..from + 3]);
        }
    }
    out
}

/// The paper of a printer at the size of a preview.
fn small(printer: &str, settings: Option<&Settings>) -> Option<Paper> {
    let name = wide(printer);
    unsafe {
        let mode = settings.map(|s| s.0.as_ptr().cast::<DEVMODEW>());
        let dc = Dc(CreateICW(w!("WINSPOOL"), PCWSTR(name.as_ptr()), PCWSTR::null(), mode));
        let long = GetDeviceCaps(Some(dc.0), PHYSICALWIDTH).max(GetDeviceCaps(Some(dc.0), PHYSICALHEIGHT)).max(1);
        let inches = long as f32 / GetDeviceCaps(Some(dc.0), LOGPIXELSX).max(1) as f32;
        Some(measure(&dc, 640.0 / inches)?.0)
    }
}

/// The printable area in points.
pub fn area(printer: &str, settings: Option<&Settings>) -> Option<(f32, f32)> {
    small(printer, settings).map(|p| (p.w as f32 / p.dpi * 72.0, p.h as f32 / p.dpi * 72.0))
}

/// A small picture of a sheet as it will be printed.
pub struct Preview {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
    pub mm: (f32, f32),
    pub scale: f32,
}

pub fn preview(bytes: &Arc<Vec<u8>>, printer: &str, settings: Option<&Settings>, side: &[usize], layout: &Layout) -> Result<Preview, String> {
    let pdf = engine::open(bytes)?;
    let paper = small(printer, settings).ok_or("The printer did not report its paper size.")?;
    let s = draw(&pdf, &RenderCache::new(), side, layout, &paper);
    let ((fw, fh), from) = if s.turned { ((paper.full.1, paper.full.0), (paper.from.1, paper.full.0 - paper.from.0 - paper.w as f32)) } else { (paper.full, paper.from) };
    let (w, h) = ((fw as usize).max(s.w), (fh as usize).max(s.h));
    let (x0, y0) = ((from.0.max(0.0) as usize).min(w - s.w), (from.1.max(0.0) as usize).min(h - s.h));
    let mut px = vec![255u8; w * h * 3];
    for y in 0..s.h {
        let d = ((y + y0) * w + x0) * 3;
        px[d..d + s.w * 3].copy_from_slice(&s.px[y * s.w * 3..(y + 1) * s.w * 3]);
    }
    Ok(Preview { w, h, px, mm: (fw / paper.dpi * 25.4, fh / paper.dpi * 25.4), scale: s.scale })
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

/// The paper as the printer reports it, and its printable area in printer dots.
fn measure(dc: &Dc, max_dpi: f32) -> Option<(Paper, (i32, i32))> {
    let cap = |i| unsafe { GetDeviceCaps(Some(dc.0), i) };
    let (dw, dh, dpi) = (cap(HORZRES), cap(VERTRES), cap(LOGPIXELSX) as f32);
    if dw <= 0 || dh <= 0 || dpi <= 0.0 {
        return None;
    }
    // Large paper is drawn a little coarser, to keep one sheet within memory.
    let f = (max_dpi / dpi).min(1.0).min((120e6 / (dw as f32 * dh as f32)).sqrt());
    let at = |a, b| (cap(a) as f32 * f, cap(b) as f32 * f);
    let paper = Paper { w: (dw as f32 * f) as usize, h: (dh as f32 * f) as usize, dpi: dpi * f, full: at(PHYSICALWIDTH, PHYSICALHEIGHT), from: at(PHYSICALOFFSETX, PHYSICALOFFSETY) };
    (paper.w > 0 && paper.h > 0).then_some((paper, (dw, dh)))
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
        let mut settings = job.settings.clone();
        let mode = settings.as_ref().map(|s| s.0.as_ptr().cast::<DEVMODEW>());
        let dc = CreateDCW(w!("WINSPOOL"), PCWSTR(printer.as_ptr()), PCWSTR::null(), mode);
        if dc.is_invalid() {
            return Err(format!("Could not reach the printer \"{}\".", job.printer));
        }
        let dc = Dc(dc);
        let no_paper = "The printer did not report its paper size.";
        let (mut paper, mut dots) = measure(&dc, job.max_dpi).ok_or(no_paper)?;
        // If every sheet lies the same way, the printer is told so. Otherwise single sheets are turned here.
        let mut ways = job.sides.iter().filter_map(|s| {
            if job.layout.poster.is_some() { return s.get(4).map(|l| *l == 1); }
            let p = s.iter().find_map(|n| pdf.pages().get(*n))?;
            Some(job.layout.arrange(p.render_dimensions(), (paper.w as f32, paper.h as f32)).2)
        });
        if let Some(land) = ways.next()
            && ways.all(|l| l == land)
            && land != (paper.w > paper.h)
            && let Some(s) = settings.take().or_else(|| self::settings(&job.printer, None, false))
        {
            let s = settings.insert(s.with(&job.printer, None, Some(land)));
            if !ResetDCW(dc.0, s.0.as_ptr().cast()).is_invalid() {
                (paper, dots) = measure(&dc, job.max_dpi).ok_or(no_paper)?;
            }
        }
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
            let px = compose(&pdf, &cache, side, &job.layout, &paper);
            let ok = StartPage(dc.0) > 0 && send(dc.0, &px, paper.w, paper.h, dots) && EndPage(dc.0) > 0;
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
