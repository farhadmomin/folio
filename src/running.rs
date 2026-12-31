//! What runs through all pages: headers, footers, page numbers, Bates numbers and watermarks.
use crate::edit::{self, Res};
use crate::{Folio, engine, forms};
use eframe::egui::{self, Color32, RichText, pos2, vec2};
use hayro::kurbo::{Affine, Point, Rect};
use image::RgbaImage;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Header,
    Watermark,
}

impl Kind {
    fn name(self) -> &'static str {
        match self { Kind::Header => "Header", Kind::Watermark => "Watermark" }
    }
}

pub const INKS: [(&str, [u8; 3]); 4] = [("Black", [20, 20, 24]), ("Gray", [128, 128, 132]), ("Red", [214, 40, 40]), ("Blue", [36, 98, 200])];

#[derive(Clone)]
pub struct Header {
    /// Top left, middle and right, then the same at the bottom.
    pub text: [String; 6],
    pub size: f32,
    /// From the edge of the page, in points.
    pub margin: f32,
    pub ink: usize,
    /// The number of the first chosen page.
    pub first: usize,
    pub prefix: String,
    pub digits: usize,
    pub bates: u64,
    /// Take away what Folio added before.
    pub replace: bool,
    /// The field written in last.
    pub at: usize,
}

impl Default for Header {
    fn default() -> Self {
        Self { text: Default::default(), size: 10.0, margin: 28.0, ink: 0, first: 1, prefix: String::new(), digits: 6, bates: 1, replace: true, at: 4 }
    }
}

impl Header {
    pub fn number(&self, n: u64) -> String {
        format!("{}{n:0w$}", self.prefix, w = self.digits)
    }

    /// The text for the `n`th of `count` pages.
    pub fn filled(&self, i: usize, n: usize, count: usize, file: &str) -> String {
        self.text[i]
            .replace("{pages}", &(self.first + count - 1).to_string())
            .replace("{page}", &(self.first + n).to_string())
            .replace("{date}", &crate::today())
            .replace("{bates}", &self.number(self.bates + n as u64))
            .replace("{file}", file)
    }

    /// Where a text starts, for a page of this size. The origin is the top left corner.
    fn spot(&self, i: usize, s: &str, page: [f32; 2]) -> [f32; 2] {
        let w = engine::width(s) as f32 * self.size;
        let x = match i % 3 { 0 => self.margin, 1 => (page[0] - w) / 2.0, _ => page[0] - self.margin - w };
        [x, if i < 3 { self.margin + self.size * 0.72 } else { page[1] - self.margin }]
    }
}

#[derive(Clone)]
pub struct Watermark {
    pub text: String,
    pub picture: Option<(String, Arc<RgbaImage>)>,
    /// Width compared with the page, in percent.
    pub wide: f32,
    /// In degrees, against the clock.
    pub angle: f32,
    pub opacity: f32,
    pub ink: usize,
    pub behind: bool,
    pub replace: bool,
    pub shown: Option<egui::TextureHandle>,
}

impl Default for Watermark {
    fn default() -> Self {
        Self { text: "CONFIDENTIAL".into(), picture: None, wide: 80.0, angle: 45.0, opacity: 25.0, ink: 1, behind: false, replace: true, shown: None }
    }
}

fn dict(d: &Document, o: Option<Object>) -> Dictionary {
    match o {
        Some(Object::Dictionary(x)) => x,
        Some(Object::Reference(r)) => d.get_dictionary(r).cloned().unwrap_or_default(),
        _ => Dictionary::new(),
    }
}

/// The kind of a content stream that Folio added.
fn tag(d: &Document, id: ObjectId) -> Option<Vec<u8>> {
    Some(d.get_object(id).ok()?.as_stream().ok()?.dict.get(b"FolioMark").ok()?.as_name().ok()?.to_vec())
}

/// Draw a form on a page, over or under what is there.
fn put(d: &mut Document, id: ObjectId, kind: Kind, form: ObjectId, behind: bool) -> Res<()> {
    let mut res = dict(d, edit::inherited(d, id, b"Resources"));
    let mut forms = dict(d, res.get(b"XObject").ok().cloned());
    let name = (1..).map(|n| format!("Folio{}{n}", kind.name())).find(|n| !forms.has(n.as_bytes())).unwrap();
    forms.set(name.as_str(), form);
    res.set("XObject", forms);
    let mut all = d.get_page_contents(id);
    let mut add = |tag: &str, c: String| d.add_object(Stream::new(dictionary! { "FolioMark" => tag }, c.into_bytes()));
    let new = add(kind.name(), format!("/Artifact <</Type /Pagination /Subtype /{}>> BDC q /{name} Do Q EMC\n", kind.name()));
    let open = add("Open", "q\n".into());
    let close = add("Close", "\nQ\n".into());
    if all.iter().any(|c| tag(d, *c).is_some_and(|t| t == b"Open")) {
        d.objects.remove(&open);
        d.objects.remove(&close);
    } else {
        // The old content may leave the page turned or moved.
        all.insert(0, open);
        all.push(close);
    }
    if behind { all.insert(0, new) } else { all.push(new) }
    let p = d.get_dictionary_mut(id).map_err(|e| e.to_string())?;
    p.set("Resources", res);
    p.set("Contents", all.into_iter().map(Object::from).collect::<Vec<_>>());
    Ok(())
}

/// Whether Folio added something of this kind to a page.
pub fn there(d: &Document, id: ObjectId, kind: Kind) -> bool {
    let res = dict(d, edit::inherited(d, id, b"Resources"));
    let start = format!("Folio{}", kind.name());
    dict(d, res.get(b"XObject").ok().cloned()).iter().any(|(k, v)| k.starts_with(start.as_bytes()) && !v.as_reference().is_ok_and(|r| tag(d, r).is_some_and(|t| t == b"Empty")))
}

/// Whether any page has something of each kind. Resources that many pages share are looked at once.
pub fn any(d: &Document, pages: &[ObjectId]) -> [bool; 2] {
    let mut seen = HashSet::new();
    let mut out = [false; 2];
    for p in pages {
        let res = edit::inherited(d, *p, b"Resources");
        if let Some(Object::Reference(r)) = res && !seen.insert(r) { continue; }
        let x = dict(d, res).get(b"XObject").ok().cloned();
        if let Some(Object::Reference(r)) = x && !seen.insert(r) { continue; }
        for (i, k) in [Kind::Header, Kind::Watermark].into_iter().enumerate() { out[i] |= there(d, *p, k); }
    }
    out
}

/// Take away what Folio added. Returns the number of pages that had something.
pub fn remove(d: &mut Document, pages: &[usize], kind: Kind) -> Res<usize> {
    let mut n = 0;
    let start = format!("Folio{}", kind.name());
    let mut empty = None;
    for p in pages {
        let id = edit::page(d, *p)?;
        if !there(d, id, kind) { continue; }
        n += 1;
        let old = d.get_page_contents(id);
        let left: Vec<ObjectId> = old.iter().copied().filter(|c| tag(d, *c).is_none_or(|t| t != kind.name().as_bytes())).collect();
        // After changing text on the page, all of its content is in one piece. Then the drawing is replaced with nothing.
        let whole = left.len() == old.len();
        let mut res = dict(d, edit::inherited(d, id, b"Resources"));
        let mut forms = dict(d, res.get(b"XObject").ok().cloned());
        let names: Vec<Vec<u8>> = forms.iter().map(|x| x.0.clone()).filter(|k| k.starts_with(start.as_bytes())).collect();
        // A drawing may also be named in content that stays, where an older one was replaced with nothing.
        let rest: Vec<u8> = left.iter().filter_map(|c| d.get_object(*c).ok()?.as_stream().ok()?.get_plain_content().ok()).flatten().collect();
        let drawn = |k: &[u8]| rest.windows(k.len() + 1).any(|w| w[0] == b'/' && &w[1..] == k);
        for k in names {
            if whole || drawn(&k) {
                let nothing = *empty.get_or_insert_with(|| d.add_object(Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form", "FolioMark" => "Empty", "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()] }, vec![])));
                forms.set(k, nothing);
            } else {
                forms.remove(&k);
            }
        }
        res.set("XObject", forms);
        let x = d.get_dictionary_mut(id).map_err(|e| e.to_string())?;
        x.set("Resources", res);
        x.set("Contents", left.into_iter().map(Object::from).collect::<Vec<_>>());
    }
    d.prune_objects();
    Ok(n)
}

/// A drawing in PDF units that covers the page.
fn form(d: &mut Document, page: [f32; 2], tf: Affine, res: Dictionary, c: Vec<u8>) -> ObjectId {
    let b = tf.inverse().transform_rect_bbox(Rect::new(0.0, 0.0, page[0] as f64, page[1] as f64));
    let mut s = Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => [b.x0, b.y0, b.x1, b.y1].map(|v| Object::from(v as f32)).to_vec(), "Resources" => res }, c);
    let _ = s.compress();
    d.add_object(s)
}

/// Text from this spot on, turned against the clock.
pub fn words(tf: Affine, at: [f32; 2], angle: f32, size: f32, s: &str) -> Vec<u8> {
    let inv = tf.inverse();
    let pt = |x: f32, y: f32| inv * Point::new(x as f64, y as f64);
    let (o, p) = (pt(0.0, 0.0), pt(at[0], at[1]));
    let (sin, cos) = angle.to_radians().sin_cos();
    let (u, v) = (pt(cos, -sin) - o, pt(-sin, -cos) - o);
    let mut c = format!("BT /F {size:.2} Tf {:.5} {:.5} {:.5} {:.5} {:.2} {:.2} Tm (", u.x, u.y, v.x, v.y, p.x, p.y).into_bytes();
    c.extend(edit::escape(s));
    c.extend(b") Tj ET\n");
    c
}

fn ink(i: usize) -> String {
    let [r, g, b] = INKS[i].1.map(|v| v as f32 / 255.0);
    format!("{r:.3} {g:.3} {b:.3} rg\n")
}

pub fn header(d: &mut Document, info: &[([f32; 2], Affine)], pages: &[usize], h: &Header, file: &str) -> Res<()> {
    if h.replace { remove(d, pages, Kind::Header)?; }
    let font = d.add_object(edit::helvetica(""));
    for (n, p) in pages.iter().enumerate() {
        let (size, tf) = info[*p];
        let mut c = ink(h.ink).into_bytes();
        for i in 0..6 {
            let s = h.filled(i, n, pages.len(), file);
            if !s.trim().is_empty() { c.extend(words(tf, h.spot(i, &s, size), 0.0, h.size, &s)); }
        }
        let f = form(d, size, tf, dictionary! { "Font" => dictionary! { "F" => font } }, c);
        let id = edit::page(d, *p)?;
        put(d, id, Kind::Header, f, false)?;
    }
    Ok(())
}

/// Bold letters are a little wider than the usual ones.
fn bold(s: &str) -> f32 {
    engine::width(s) as f32 * 1.07
}

pub fn watermark(d: &mut Document, info: &[([f32; 2], Affine)], pages: &[usize], w: &Watermark) -> Res<()> {
    if w.replace { remove(d, pages, Kind::Watermark)?; }
    let o = w.opacity / 100.0;
    let look = d.add_object(dictionary! { "Type" => "ExtGState", "ca" => o, "CA" => o });
    let mut res = dictionary! { "ExtGState" => dictionary! { "G" => look } };
    match &w.picture {
        Some((_, i)) => { let x = forms::picture(d, i); res.set("XObject", dictionary! { "P" => x }); }
        None => { let x = d.add_object(edit::helvetica("-Bold")); res.set("Font", dictionary! { "F" => x }); }
    }
    // Pages of the same size share one drawing.
    let mut made: HashMap<String, ObjectId> = HashMap::new();
    for p in pages {
        let (size, tf) = info[*p];
        let key = format!("{size:?}{tf:?}");
        let f = match made.get(&key) {
            Some(f) => *f,
            None => {
                let wide = size[0] * w.wide / 100.0;
                let (sin, cos) = w.angle.to_radians().sin_cos();
                let mid = [size[0] / 2.0, size[1] / 2.0];
                // From the middle of the page to the start of the baseline, or to the lower left corner.
                let from = |wide: f32, high: f32| [mid[0] - cos * wide / 2.0 + sin * high / 2.0, mid[1] + sin * wide / 2.0 + cos * high / 2.0];
                let mut c = format!("/G gs {}", ink(w.ink)).into_bytes();
                match &w.picture {
                    Some((_, i)) => {
                        let high = wide * i.height() as f32 / i.width().max(1) as f32;
                        let q = from(wide, high);
                        let inv = tf.inverse();
                        let pt = |x: f32, y: f32| inv * Point::new(x as f64, y as f64);
                        let (a, b, e) = (pt(q[0], q[1]), pt(q[0] + cos * wide, q[1] - sin * wide), pt(q[0] - sin * high, q[1] - cos * high));
                        c.extend(format!("q {:.4} {:.4} {:.4} {:.4} {:.4} {:.4} cm /P Do Q", b.x - a.x, b.y - a.y, e.x - a.x, e.y - a.y, a.x, a.y).bytes());
                    }
                    None => {
                        let pt = wide / bold(&w.text).max(0.1);
                        c.extend(words(tf, from(wide, pt * 0.72), w.angle, pt, &w.text));
                    }
                }
                let f = form(d, size, tf, res.clone(), c);
                made.insert(key, f);
                f
            }
        };
        let id = edit::page(d, *p)?;
        put(d, id, Kind::Watermark, f, w.behind)?;
    }
    Ok(())
}

fn latin(s: &str) -> Result<(), String> {
    match s.chars().find(|c| edit::ansi(*c).is_none()) {
        Some(c) => Err(format!("“{c}” cannot be written here. Only Western letters work, or a picture as a watermark.")),
        None => Ok(()),
    }
}

/// The colors to choose from.
fn inks(ui: &mut egui::Ui, at: &mut usize) {
    ui.horizontal(|ui| for (i, (n, _)) in INKS.iter().enumerate() { ui.selectable_value(at, i, *n); });
}

impl Folio {
    fn file(&self) -> String {
        self.path.as_ref().and_then(|p| p.file_stem()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// The first chosen page in small, to show what is coming. Gives its place and size on the screen.
    fn sample_page(&mut self, ui: &mut egui::Ui, page: usize) -> (egui::Rect, f32) {
        let size = self.pages[page].0;
        let (r, _) = ui.allocate_exact_size(vec2(210.0, 280.0), egui::Sense::hover());
        let k = ((r.width() - 8.0) / size[0]).min((r.height() - 8.0) / size[1]);
        let r = egui::Rect::from_center_size(r.center(), vec2(size[0], size[1]) * k);
        ui.painter().rect(r, 0.0, Color32::WHITE, egui::Stroke::new(1.0, Color32::from_gray(170)), egui::StrokeKind::Outside);
        // At night the pages on the screen are dark, and this is about the paper.
        let [w, h] = self.size(page);
        // The same size as in the list of pages, so the two do not take turns.
        if !self.night && let Some(t) = self.texture(page, engine::Kind::Thumb, (104.0 / w).min(150.0 / h) * 1.5) {
            ui.painter().image(t, r, egui::Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
        }
        (r, k)
    }

    pub fn header_ui(&mut self, ui: &mut egui::Ui, h: &mut Header) -> Result<Vec<usize>, String> {
        ui.heading("Header and footer");
        let there = self.nav.running[0];
        let mut pages = Err(String::new());
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(420.0);
                ui.horizontal(|ui| {
                    ui.label("Start with");
                    if ui.button("Page numbers").clicked() { h.text = Default::default(); h.text[4] = "{page}".into(); h.at = 4; }
                    if ui.button(format!("Page 1 of {}", self.pages.len())).clicked() { h.text = Default::default(); h.text[4] = "Page {page} of {pages}".into(); h.at = 4; }
                    if ui.button("Bates numbers").on_hover_text("A number of its own for every page, as used for legal files").clicked() { h.text = Default::default(); h.text[5] = "{bates}".into(); h.at = 5; }
                    if ui.button("Name and date").clicked() { h.text = Default::default(); (h.text[0], h.text[2], h.at) = ("{file}".into(), "{date}".into(), 0); }
                });
                egui::Grid::new("header").num_columns(4).spacing([6.0, 6.0]).show(ui, |ui| {
                    for (row, name) in ["Top", "Bottom"].into_iter().enumerate() {
                        ui.label(name);
                        for (k, hint) in ["Left", "Middle", "Right"].into_iter().enumerate() {
                            let te = ui.add_sized([112.0, 24.0], egui::TextEdit::singleline(&mut h.text[row * 3 + k]).hint_text(hint));
                            if te.has_focus() { h.at = row * 3 + k; }
                        }
                        ui.end_row();
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Insert");
                    for (n, t) in [("Page", "{page}"), ("Pages", "{pages}"), ("Date", "{date}"), ("File name", "{file}"), ("Bates", "{bates}")] {
                        if ui.small_button(n).clicked() { h.text[h.at].push_str(t); }
                    }
                });
                egui::Grid::new("header look").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                    if h.text.iter().any(|t| t.contains("{page")) {
                        ui.label("First page number");
                        ui.add(egui::DragValue::new(&mut h.first).range(1..=99999));
                        ui.end_row();
                    }
                    if h.text.iter().any(|t| t.contains("{bates}")) {
                        ui.label("Bates number");
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut h.prefix).hint_text("Prefix").desired_width(70.0));
                            ui.label("from");
                            ui.add(egui::DragValue::new(&mut h.bates).range(0..=9_999_999_999u64));
                            ui.label("with");
                            ui.add(egui::DragValue::new(&mut h.digits).range(1..=12));
                            ui.label("digits");
                        });
                        ui.end_row();
                    }
                    ui.label("Size");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut h.size).range(5.0..=48.0).speed(0.2).max_decimals(1).suffix(" pt"));
                        ui.label("From the edge");
                        let mut mm = h.margin * 25.4 / 72.0;
                        if ui.add(egui::DragValue::new(&mut mm).range(2.0..=60.0).speed(0.2).max_decimals(0).suffix(" mm")).changed() { h.margin = mm * 72.0 / 25.4; }
                    });
                    ui.end_row();
                    ui.label("Color");
                    inks(ui, &mut h.ink);
                    ui.end_row();
                });
                pages = self.choose_pages(ui, false);
                if there { ui.checkbox(&mut h.replace, "Replace what Folio added before"); }
            });
            let mut v = match &pages { Ok(v) => v.clone(), Err(_) => vec![self.cur] };
            v.sort();
            v.dedup();
            let (page, file) = (v[0], self.file());
            let (r, k) = self.sample_page(ui, page);
            let [cr, cg, cb] = INKS[h.ink].1;
            for i in 0..6 {
                let s = h.filled(i, 0, v.len(), &file);
                let at = h.spot(i, &s, self.pages[page].0);
                ui.painter().with_clip_rect(r).text(r.min + vec2(at[0], at[1] + h.size * 0.25) * k, egui::Align2::LEFT_BOTTOM, s, egui::FontId::proportional((h.size * k).max(3.0)), Color32::from_rgb(cr, cg, cb));
            }
        });
        let mut v = pages?;
        v.sort();
        v.dedup();
        latin(&h.text.concat())?;
        latin(&h.prefix)?;
        if h.text.iter().any(|t| t.contains("{file}")) {
            latin(&self.file())?;
        }
        if h.text.iter().all(|t| t.trim().is_empty()) { return Err(String::new()); }
        Ok(v)
    }

    pub fn watermark_ui(&mut self, ui: &mut egui::Ui, w: &mut Watermark) -> Result<Vec<usize>, String> {
        ui.heading("Watermark");
        let there = self.nav.running[1];
        let mut pages = Err(String::new());
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(420.0);
                egui::Grid::new("watermark").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                    ui.label(if w.picture.is_some() { "Picture" } else { "Text" });
                    ui.horizontal(|ui| {
                        if let Some((n, _)) = &w.picture {
                            ui.add(egui::Label::new(n).truncate());
                            if ui.button("Use text").clicked() { (w.picture, w.shown, w.angle) = (None, None, 45.0); }
                        } else {
                            ui.add(egui::TextEdit::singleline(&mut w.text).desired_width(180.0));
                            if ui.button("Picture…").clicked() { self.choose_watermark(w); }
                        }
                    });
                    ui.end_row();
                    ui.label("Width");
                    ui.add(egui::Slider::new(&mut w.wide, 5.0..=130.0).max_decimals(0).suffix("%")).on_hover_text("Compared with the page");
                    ui.end_row();
                    ui.label("Turned by");
                    ui.add(egui::Slider::new(&mut w.angle, -90.0..=90.0).max_decimals(0).suffix("°"));
                    ui.end_row();
                    ui.label("Strength");
                    ui.add(egui::Slider::new(&mut w.opacity, 3.0..=100.0).max_decimals(0).suffix("%"));
                    ui.end_row();
                    if w.picture.is_none() {
                        ui.label("Color");
                        inks(ui, &mut w.ink);
                        ui.end_row();
                    }
                });
                ui.checkbox(&mut w.behind, "Behind the page's content").on_hover_text("Scans and pages with a background cover it completely");
                pages = self.choose_pages(ui, false);
                if there { ui.checkbox(&mut w.replace, "Replace what Folio added before"); }
            });
            let page = pages.as_ref().map_or(self.cur, |v| v[0]);
            let (r, _) = self.sample_page(ui, page);
            let paint = ui.painter().with_clip_rect(r);
            let (wide, turn, alpha) = (r.width() * w.wide / 100.0, -w.angle.to_radians(), w.opacity / 100.0);
            if let Some((_, i)) = &w.picture {
                let t = w.shown.get_or_insert_with(|| {
                    let small = image::imageops::thumbnail(&**i, 200, (200 * i.height() / i.width().max(1)).max(1));
                    ui.ctx().load_texture("watermark", egui::ColorImage::from_rgba_unmultiplied([small.width() as usize, small.height() as usize], &small), egui::TextureOptions::LINEAR)
                });
                let r = egui::Rect::from_center_size(r.center(), vec2(wide, wide * i.height() as f32 / i.width().max(1) as f32));
                let mut m = egui::Mesh::with_texture(t.id());
                m.add_rect_with_uv(r, egui::Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)), Color32::from_white_alpha((alpha * 255.0) as u8));
                m.rotate(egui::emath::Rot2::from_angle(turn), r.center());
                paint.add(m);
            } else {
                let [cr, cg, cb] = INKS[w.ink].1;
                let c = Color32::from_rgba_unmultiplied(cr, cg, cb, (alpha * 255.0) as u8);
                let natural = paint.layout_no_wrap(w.text.clone(), egui::FontId::proportional(20.0), c).size().x.max(1.0);
                let g = paint.layout_no_wrap(w.text.clone(), egui::FontId::proportional((20.0 * wide / natural).clamp(1.0, 200.0)), c);
                let half = egui::emath::Rot2::from_angle(turn) * (g.size() / 2.0);
                paint.add(egui::epaint::TextShape::new(r.center() - half, g, c).with_angle(turn));
            }
        });
        let mut v = pages?;
        v.sort();
        v.dedup();
        if w.picture.is_none() {
            latin(&w.text)?;
            if w.text.trim().is_empty() { return Err(String::new()); }
        }
        Ok(v)
    }

    fn choose_watermark(&mut self, w: &mut Watermark) {
        let Some(f) = rfd::FileDialog::new().add_filter("Pictures", crate::convert::IMAGES).pick_file() else { return };
        match image::open(&f) {
            Ok(i) => {
                // More than this cannot be seen, and would make the file large.
                let i = if i.width().max(i.height()) > 1600 { i.thumbnail(1600, 1600) } else { i };
                w.picture = Some((f.file_name().unwrap_or_default().to_string_lossy().into_owned(), Arc::new(i.to_rgba8())));
                (w.shown, w.angle) = (None, 0.0);
            }
            Err(e) => self.msg = format!("This picture could not be read: {e}"),
        }
    }

    fn added(&mut self, old: u64, what: &str, n: usize) {
        if self.ver != old { self.msg = format!("{what} added to {n} page{}. Save to keep them.", if n == 1 { "" } else { "s" }); }
    }

    pub fn add_header(&mut self, h: &Header, pages: &[usize]) {
        let (old, info, file) = (self.ver, self.pages.clone(), self.file());
        self.edit(|d| header(d, &info, pages, h, &file));
        let bates = h.text.iter().any(|t| t.contains("{bates}"));
        let what = if bates { format!("Numbers {} to {}", h.number(h.bates), h.number(h.bates + pages.len() as u64 - 1)) } else { "Header and footer".into() };
        self.added(old, &what, pages.len());
    }

    pub fn add_watermark(&mut self, w: &Watermark, pages: &[usize]) {
        let (old, info) = (self.ver, self.pages.clone());
        self.edit(|d| watermark(d, &info, pages, w));
        self.added(old, "Watermark", pages.len());
    }

    /// The button that takes away what is there. True if it was pressed.
    pub fn remove_running(&mut self, ui: &mut egui::Ui, kind: Kind, pages: &[usize]) -> bool {
        if !self.nav.running[kind as usize] || pages.is_empty() { return false; }
        let hit = ui.button(RichText::new("Remove from these pages")).on_hover_text("Only what was added with Folio").clicked();
        if hit {
            let (old, mut n) = (self.ver, 0);
            self.edit(|d| { n = remove(d, pages, kind)?; Ok(()) });
            if self.ver != old { self.msg = format!("Removed from {n} page{}.", if n == 1 { "" } else { "s" }); }
        }
        hit
    }
}
