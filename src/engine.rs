//! Background rendering and text extraction with hayro.
use eframe::egui;
use hayro::hayro_interpret::font::GlyphRun;
use hayro::hayro_interpret::hayro_syntax::Pdf;
use hayro::hayro_interpret::hayro_syntax::page::Page;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::*;
use hayro::kurbo::{Affine, BezPath, PathEl, PathSeg, Point, Rect, Shape, Vec2};
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};

/// One character and its box in page points, origin top left.
#[derive(Clone, Debug)]
pub struct Ch {
    pub s: String,
    pub r: [f32; 4],
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Page,
    Thumb,
    Text,
}

pub struct Job {
    pub page: usize,
    pub kind: Kind,
    pub scale: f32,
    pub invert: bool,
}

pub enum Data {
    Image(egui::ColorImage),
    Text(Vec<Ch>),
    Failed,
}

pub struct Out {
    pub ver: u64,
    pub job: Job,
    pub data: Data,
}

#[derive(Default)]
pub struct Shared {
    pub ver: u64,
    pub bytes: Option<Arc<Vec<u8>>>,
    pub jobs: VecDeque<Job>,
    /// The document is closed, so nobody waits for its pages.
    pub over: bool,
}

pub type Queue = Arc<(Mutex<Shared>, Condvar)>;

/// Page size and PDF-to-screen transform for every page.
pub fn page_info(bytes: &Arc<Vec<u8>>) -> Result<Vec<([f32; 2], Affine)>, String> {
    catch_unwind(AssertUnwindSafe(|| {
        let pdf = Pdf::new(bytes.clone()).map_err(|e| format!("Could not open this PDF ({e:?})"))?;
        Ok(pdf
            .pages()
            .iter()
            .map(|p| {
                let (w, h) = p.render_dimensions();
                ([w, h], p.initial_transform(true).to_kurbo())
            })
            .collect())
    }))
    .unwrap_or_else(|_| Err("This PDF is damaged.".into()))
}

pub fn open(bytes: &Arc<Vec<u8>>) -> Result<Pdf, String> {
    Pdf::new(bytes.clone()).map_err(|_| "Could not read this PDF.".into())
}

/// Draw a page on white as RGBA. Returns width, height and pixels.
pub fn raster<'a>(p: &'a Page<'a>, cache: &RenderCache<'a>, scale: f32) -> (usize, usize, Vec<u8>) {
    let px = PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE };
    let pm = hayro::render(p, cache, &InterpreterSettings::default(), &RenderSettings::default(), &px);
    // The page is drawn on opaque white, so every alpha value is 255.
    (pm.width() as usize, pm.height() as usize, pm.data_as_u8_slice().to_vec())
}

/// Draw only a part of a page on white. `from` is its top left corner, in pixels of the whole page.
pub fn part<'a>(p: &'a Page<'a>, cache: &RenderCache<'a>, scale: f32, from: [f32; 2], w: usize, h: usize) -> Vec<u8> {
    use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
    let mut ctx = RenderContext::new(w as u16, h as u16);
    let t = Affine::translate((-from[0] as f64, -from[1] as f64)) * Affine::scale(scale as f64) * p.initial_transform(true).to_kurbo();
    hayro::render_into(p, cache, &InterpreterSettings::default(), &RenderSettings::default(), &mut ctx, t);
    ctx.flush();
    let mut pm = Pixmap::new(w as u16, h as u16);
    let white = TargetInit::Clear(hayro::vello_cpu::color::palette::css::WHITE);
    ctx.render_with(&mut pm, &mut Resources::default(), RasterizerSettings { target_init: white, ..Default::default() });
    pm.data_as_u8_slice().to_vec()
}

/// One drawn outline.
pub struct Shape4 {
    pub r: [f32; 4],
    /// How many slanted or curved pieces it has. Boxes and level lines have none.
    pub bends: usize,
    /// It fills its rectangle, as boxes with square or rounded corners do.
    pub boxy: bool,
    /// A filled area, not just a line.
    pub solid: bool,
}

/// What a page holds, in page points with the origin top left.
pub struct Found {
    pub text: Vec<Ch>,
    /// Straight lines, level or upright.
    pub rules: Vec<[f32; 4]>,
    pub pictures: Vec<[f32; 4]>,
    pub shapes: Vec<Shape4>,
}

pub fn text_of<'a>(p: &'a Page<'a>) -> Vec<Ch> {
    read(p, false).text
}

/// Text, lines and pictures.
pub fn scan<'a>(p: &'a Page<'a>) -> Found {
    read(p, true)
}

fn read<'a>(p: &'a Page<'a>, all: bool) -> Found {
    let cache = InterpreterCache::new();
    let (w, h) = p.render_dimensions();
    let mut ctx = Context::new(
        p.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, w as f64, h as f64),
        &cache,
        p.xref(),
        InterpreterSettings::default(),
    );
    let page = Rect::new(0.0, 0.0, w as f64, h as f64);
    let mut t = TextDevice { glyphs: vec![], all, clips: vec![page], rules: vec![], pictures: vec![], shapes: vec![] };
    interpret_page(p, &mut ctx, &mut t);
    let (rules, pictures) = (std::mem::take(&mut t.rules), std::mem::take(&mut t.pictures));
    let shapes = std::mem::take(&mut t.shapes);
    Found { text: t.finish(), rules, pictures, shapes }
}

/// One letter as the page draws it.
pub struct Glyph {
    /// Letters of one text command share a number.
    pub run: usize,
    pub code: u32,
    pub s: String,
    pub at: Point,
    /// A thousand font units along the line and upwards, in page points.
    pub along: Vec2,
    pub up: Vec2,
    pub color: [u8; 3],
    pub seen: bool,
}

struct GlyphDevice(Vec<Glyph>);

impl<'a> Device<'a> for GlyphDevice {
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        let n = self.0.last().map_or(0, |g| g.run + 1);
        let color = match &props.paint {
            Paint::Color(c) => {
                let c = c.to_rgba().to_rgba8();
                [c[0], c[1], c[2]]
            }
            _ => [0; 3],
        };
        let new: Vec<Glyph> = run
            .glyphs()
            .iter()
            .map(|g| {
                let m = props.transform * g.transform();
                let at = m * Point::ZERO;
                Glyph {
                    run: n,
                    code: g.char_code(),
                    s: match g.as_unicode() {
                        Some(hayro_cmap::BfString::Char(c)) => c.to_string(),
                        Some(hayro_cmap::BfString::String(s)) => s,
                        None => String::new(),
                    },
                    at,
                    along: m * Point::new(1000.0, 0.0) - at,
                    up: m * Point::new(0.0, 1000.0) - at,
                    color,
                    seen: !matches!(mode, DrawMode::Invisible),
                }
            })
            .collect();
        // Filled and outlined text is reported twice.
        let last = &self.0[self.0.len().saturating_sub(new.len())..];
        let again = matches!(mode, DrawMode::Stroke(_)) && last.len() == new.len() && last.iter().zip(&new).all(|(a, b)| a.at == b.at && a.code == b.code);
        if !again {
            self.0.extend(new);
        }
    }
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode, _: bool, _: bool) {}
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

/// Every letter in the page itself, in drawing order. Annotations are left out.
pub fn glyphs<'a>(p: &'a Page<'a>) -> Vec<Glyph> {
    let cache = InterpreterCache::new();
    let (w, h) = p.render_dimensions();
    let set = InterpreterSettings { render_content: RenderContent::PAGE, ..Default::default() };
    let mut ctx = Context::new(p.initial_transform(true).to_kurbo(), Rect::new(0.0, 0.0, w as f64, h as f64), &cache, p.xref(), set);
    let mut t = GlyphDevice(vec![]);
    interpret_page(p, &mut ctx, &mut t);
    t.0
}

pub fn worker(q: Queue, tx: Sender<Out>, ctx: egui::Context) {
    loop {
        let (ver, bytes) = {
            let mut g = q.0.lock().unwrap();
            while g.bytes.is_none() || g.jobs.is_empty() {
                if g.over { return; }
                g = q.1.wait(g).unwrap();
            }
            (g.ver, g.bytes.clone().unwrap())
        };
        let Ok(pdf) = Pdf::new(bytes.clone()) else {
            q.0.lock().unwrap().jobs.clear();
            continue;
        };
        let cache = RenderCache::new();
        loop {
            let job = {
                let mut g = q.0.lock().unwrap();
                loop {
                    if g.over { return; }
                    if g.ver != ver {
                        break None;
                    }
                    if let Some(j) = g.jobs.pop_front() {
                        break Some(j);
                    }
                    g = q.1.wait(g).unwrap();
                }
            };
            let Some(job) = job else { break };
            let data = catch_unwind(AssertUnwindSafe(|| {
                if job.kind == Kind::Text {
                    return Data::Text(pdf.pages().get(job.page).map(text_of).unwrap_or_default());
                }
                let Some(p) = pdf.pages().get(job.page) else { return Data::Failed };
                let (w, h, mut px) = raster(p, &cache, job.scale);
                if job.invert {
                    for c in px.chunks_exact_mut(4) {
                        for v in &mut c[..3] {
                            *v = 255 - (*v as u16 * 225 / 255) as u8;
                        }
                    }
                }
                let img = egui::ColorImage::from_rgba_premultiplied([w, h], &px);
                Data::Image(img)
            }))
            .unwrap_or(Data::Failed);
            if tx.send(Out { ver, job, data }).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    }
}

struct Placed {
    s: String,
    at: Point,
    /// Reading direction (length 1), and the length of one em along it and upwards.
    along: Vec2,
    em: f64,
    up: Vec2,
    /// The width of the letter in its font, in ems.
    wide: Option<f64>,
}

/// Collects the position of each glyph instead of drawing it, and of lines and pictures on request.
struct TextDevice {
    glyphs: Vec<Placed>,
    all: bool,
    /// What each open clip leaves visible. The first entry is the page.
    clips: Vec<Rect>,
    rules: Vec<[f32; 4]>,
    pictures: Vec<[f32; 4]>,
    shapes: Vec<Shape4>,
}

/// The part of `r` inside `clip`. Lines have no thickness, so an empty area is fine.
fn visible(r: Rect, clip: &Rect) -> Option<[f32; 4]> {
    let v = [r.x0.max(clip.x0), r.y0.max(clip.y0), r.x1.min(clip.x1), r.y1.min(clip.y1)];
    (v[0] <= v[2] && v[1] <= v[3]).then(|| v.map(|v| v as f32))
}

/// Helvetica widths for the characters from space to ~, in thousandths of the type size.
#[rustfmt::skip]
const WIDTHS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667, 611, 778,
    722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278,
    278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

/// Estimated width of some text at size 1.
pub fn width(s: &str) -> f64 {
    let one = |c: char| match c as u32 {
        n @ 32..=126 => WIDTHS[n as usize - 32] as f64 / 1000.0,
        n if n > 0x2E80 => 1.0,
        _ => 0.556,
    };
    s.chars().map(one).sum()
}

impl TextDevice {
    fn finish(self) -> Vec<Ch> {
        let mut out: Vec<Ch> = Vec::with_capacity(self.glyphs.len());
        for (i, g) in self.glyphs.iter().enumerate() {
            let fs = g.up.hypot();
            // Without that width, common letter shapes tell enough.
            let (part, least) = g.wide.map_or((width(&g.s), 0.2), |w| (w, 0.16));
            let est = part * g.em;
            let next = self.glyphs.get(i + 1);
            // Distance to the next glyph if it continues this line, whatever the page rotation.
            let gap = next.map(|n| n.at - g.at).and_then(|d| {
                let ahead = d.dot(g.along);
                (ahead > 0.0 && d.cross(g.along).abs() < fs * 0.3).then_some(ahead)
            });
            let spaced = gap.is_none_or(|d| d > est + g.em * least);
            let w = if spaced { est } else { gap.unwrap_or(est) };
            let area = |from: f64, to: f64| {
                let (a, b) = (g.at + g.up * 0.8 + g.along * from, g.at - g.up * 0.22 + g.along * to);
                [a.x.min(b.x) as f32, a.y.min(b.y) as f32, a.x.max(b.x) as f32, a.y.max(b.y) as f32]
            };
            out.push(Ch { s: g.s.clone(), r: area(0.0, w) });
            // PDFs often leave out the space or line break itself.
            let new_line = next.is_some() && gap.is_none();
            if new_line || (spaced && !g.s.ends_with(' ') && next.is_some_and(|n| n.s != " ")) {
                let c = if new_line { "\n" } else { " " };
                out.push(Ch { s: c.into(), r: area(w, w) });
            }
        }
        out
    }
}

impl<'a> Device<'a> for TextDevice {
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for g in run.glyphs() {
            let Some(u) = g.as_unicode() else { continue };
            let s = match u {
                hayro_cmap::BfString::Char(c) => c.to_string(),
                hayro_cmap::BfString::String(s) => s,
            };
            let wide = if let hayro::hayro_interpret::font::Glyph::Outline(o) = &**g { o.advance_width() } else { None };
            let wide = wide.map(|w| w as f64 / 1000.0).filter(|w| (0.05..3.0).contains(w));
            let m = props.transform * g.transform();
            let at = m * Point::ZERO;
            let (along, up) = (m * Point::new(1000.0, 0.0) - at, m * Point::new(0.0, 1000.0) - at);
            let size = up.hypot();
            if along.hypot() > 0.0 && size > 0.0 {
                let up = up * (size.clamp(1.0, 500.0) / size);
                self.glyphs.push(Placed { s, at, em: along.hypot().clamp(0.5, 1000.0), along: along.normalize(), up, wide });
            }
        }
    }
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        if !self.all {
            return;
        }
        // White shapes on white paper cannot be seen.
        if let Paint::Color(c) = &props.paint {
            let c = c.to_rgba().to_rgba8();
            if c[3] < 8 || c[..3].iter().all(|v| *v > 250) {
                return;
            }
        }
        let path = props.transform * path.clone();
        let clip = self.clips[self.clips.len() - 1];
        let e = path.elements();
        let starts: Vec<usize> = (0..e.len()).filter(|&i| matches!(e[i], PathEl::MoveTo(_))).collect();
        let parts: Vec<BezPath> = starts
            .iter()
            .enumerate()
            .map(|(k, &a)| BezPath::from_vec(e[a..starts.get(k + 1).copied().unwrap_or(e.len())].to_vec()))
            .collect();
        for p in parts.iter().filter(|_| !matches!(mode, DrawMode::Invisible)) {
            let bends = p.segments().filter(|s| match s {
                PathSeg::Line(l) => (l.p0.x - l.p1.x).abs() > 0.5 && (l.p0.y - l.p1.y).abs() > 0.5,
                _ => true,
            });
            let b = p.bounding_box();
            let solid = !matches!(mode, DrawMode::Stroke(_)) && b.width().min(b.height()) >= 3.0;
            let bends = bends.count();
            // The area is only right for a closed outline.
            let mut closed = p.clone();
            closed.close_path();
            let boxy = closed.area().abs() > b.area() * 0.88;
            self.shapes.extend(visible(b, &clip).map(|r| Shape4 { r, bends, boxy, solid }));
        }
        let mut found = vec![];
        match mode {
            DrawMode::Stroke(s) | DrawMode::FillAndStroke(_, s) => {
                // Very thick strokes are used as shading.
                if s.line_width as f64 * props.transform.determinant().abs().sqrt() < 5.0 {
                    found.extend(path.segments().filter_map(|s| match s {
                        PathSeg::Line(l) => Some(Rect::from_points(l.p0, l.p1)),
                        _ => None,
                    }));
                }
            }
            // Many programs draw lines as thin filled boxes.
            DrawMode::Fill(_) => {
                found.extend(parts.iter().map(|p| p.bounding_box()));
            }
            DrawMode::Invisible => {}
        }
        let line = |r: &Rect| r.width().min(r.height()) < 3.0 && r.width().max(r.height()) > 5.0;
        self.rules.extend(found.into_iter().filter(line).filter_map(|r| visible(r, &clip)));
    }
    fn push_clip_path(&mut self, c: &ClipPath) {
        let (r, l) = (c.path.bounding_box(), self.clips[self.clips.len() - 1]);
        let (x0, y0) = (r.x0.max(l.x0), r.y0.max(l.y0));
        self.clips.push(Rect::new(x0, y0, r.x1.min(l.x1).max(x0), r.y1.min(l.y1).max(y0)));
    }
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode, _: bool, _: bool) {}
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        if self.all {
            let r = Rect::new(0.0, 0.0, image.width() as f64, image.height() as f64);
            self.pictures.extend(visible(props.transform.transform_rect_bbox(r), &self.clips[self.clips.len() - 1]));
        }
    }
    fn pop_clip(&mut self) {
        if self.clips.len() > 1 {
            self.clips.pop();
        }
    }
    fn pop_transparency_group(&mut self) {}
}
