//! Annotations that are already in the PDF: reading, moving, resizing and deleting them. Also sticky notes, stamps and measuring.
use crate::edit::{self, Mark, Res};
use crate::{ACCENT, Folio, Spot, Tool, icons, links};
use eframe::egui::{self, Color32, Key, RichText, Sense, Stroke, vec2};
use hayro::kurbo::{Affine, Rect};
use lopdf::{Dictionary, Document, Object, ObjectId};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    /// Its place in the page's list of annotations.
    pub at: usize,
    pub kind: String,
    /// In PDF units.
    pub r: [f32; 4],
    pub text: String,
    pub locked: bool,
}

impl Note {
    /// Marks on text stay with their text.
    fn moves(&self) -> bool {
        !self.locked && !matches!(self.kind.as_str(), "Highlight" | "Underline" | "StrikeOut" | "Squiggly")
    }

    /// Typed text keeps its size, and a measured length would no longer be right.
    fn resizes(&self) -> bool {
        self.moves() && matches!(self.kind.as_str(), "Square" | "Circle" | "Ink" | "Stamp")
    }

    pub fn name(&self) -> &str {
        match self.kind.as_str() {
            "Text" => "Note",
            "FreeText" => "Text",
            "Ink" => "Drawing",
            "Square" => "Box",
            "StrikeOut" => "Strikethrough",
            "Line" | "Polygon" | "PolyLine" => "Line",
            k => k,
        }
    }
}

fn direct<'a>(d: &'a Document, o: &'a Object) -> &'a Object {
    match o {
        Object::Reference(r) => d.get_object(*r).unwrap_or(&Object::Null),
        o => o,
    }
}

fn list(d: &Document, page: ObjectId) -> Vec<Object> {
    d.get_dictionary(page).ok().and_then(|p| direct(d, p.get(b"Annots").ok()?).as_array().ok()).cloned().unwrap_or_default()
}

fn numbers(d: &Document, x: &Dictionary, k: &[u8]) -> Vec<f32> {
    x.get(k).ok().and_then(|o| direct(d, o).as_array().ok()).into_iter().flatten().filter_map(|o| direct(d, o).as_float().ok()).collect()
}

fn area(d: &Document, x: &Dictionary) -> Option<[f32; 4]> {
    let &[a, b, c, e] = &numbers(d, x, b"Rect")[..] else { return None };
    Some([a.min(c), b.min(e), a.max(c), b.max(e)])
}

pub fn read(d: &Document) -> HashMap<usize, Vec<Note>> {
    let mut out: HashMap<usize, Vec<Note>> = HashMap::new();
    for (p, page) in edit::pages(d).into_iter().enumerate() {
        for (at, o) in list(d, page).iter().enumerate() {
            let Ok(x) = direct(d, o).as_dict() else { continue };
            let Some(kind) = x.get(b"Subtype").ok().and_then(|s| direct(d, s).as_name().ok()) else { continue };
            let flags = x.get(b"F").ok().and_then(|f| direct(d, f).as_i64().ok()).unwrap_or(0);
            // Links and form fields have their own ways, and hidden ones cannot be seen.
            if matches!(kind, b"Link" | b"Widget" | b"Popup") || flags & (2 | 32) != 0 { continue; }
            let Some(r) = area(d, x) else { continue };
            let text = x.get(b"Contents").ok().and_then(|t| lopdf::decode_text_string(direct(d, t)).ok()).unwrap_or_default().replace("\r\n", "\n").replace('\r', "\n");
            out.entry(p).or_default().push(Note { at, kind: String::from_utf8_lossy(kind).into_owned(), r, text, locked: flags & (64 | 128) != 0 });
        }
    }
    out
}

/// The annotation as an object of its own, so it can be changed.
fn own(d: &mut Document, page: usize, at: usize) -> Res<ObjectId> {
    let id = edit::page(d, page)?;
    let mut all = list(d, id);
    let gone = || "This annotation is not there any more.".to_string();
    match all.get(at).ok_or_else(gone)? {
        Object::Reference(r) => Ok(*r),
        o => {
            let new = d.add_object(o.clone());
            all[at] = new.into();
            d.get_dictionary_mut(id).map_err(|e| e.to_string())?.set("Annots", all);
            Ok(new)
        }
    }
}

/// Delete an annotation with its window and its answers.
pub fn remove(d: &mut Document, page: usize, at: usize) -> Res<()> {
    let mut gone = vec![own(d, page, at)?];
    let id = edit::page(d, page)?;
    let all = list(d, id);
    loop {
        let more: Vec<ObjectId> = all
            .iter()
            .filter_map(|o| o.as_reference().ok())
            .filter(|r| !gone.contains(r))
            .filter(|r| d.get_dictionary(*r).is_ok_and(|x| [&b"Parent"[..], b"IRT"].iter().any(|k| x.get(k).and_then(|o| o.as_reference()).is_ok_and(|to| gone.contains(&to)))))
            .collect();
        if more.is_empty() { break; }
        gone.extend(more);
    }
    let left: Vec<Object> = all.into_iter().filter(|o| !o.as_reference().is_ok_and(|r| gone.contains(&r))).collect();
    d.get_dictionary_mut(id).map_err(|e| e.to_string())?.set("Annots", left);
    for g in gone { d.objects.remove(&g); }
    // What it looked like must not stay behind in the file.
    d.prune_objects();
    Ok(())
}

/// Give an annotation another place or size, in page points.
pub fn fit(d: &mut Document, page: usize, at: usize, to_screen: Affine, new: [f32; 4]) -> Res<()> {
    let id = own(d, page, at)?;
    let old = d.get_dictionary(id).ok().and_then(|x| area(d, x)).ok_or("This annotation has no place on the page.")?;
    let b = to_screen.inverse().transform_rect_bbox(Rect::new(new[0] as f64, new[1] as f64, new[2] as f64, new[3] as f64));
    let new = [b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32];
    let put = |v: f32, i: usize| {
        let (from, to) = (old[i + 2] - old[i], new[i + 2] - new[i]);
        new[i] + (v - old[i]) * if from > 0.01 { to / from } else { 1.0 }
    };
    let pairs = |v: Vec<f32>| -> Vec<Object> { v.iter().enumerate().map(|(i, v)| put(*v, i % 2).into()).collect() };
    let x = d.get_dictionary(id).map_err(|e| e.to_string())?;
    let mut set: Vec<(&str, Vec<Object>)> = vec![("Rect", new.map(Object::from).to_vec())];
    for k in ["QuadPoints", "L", "Vertices", "CL"] {
        let v = numbers(d, x, k.as_bytes());
        if !v.is_empty() { set.push((k, pairs(v))); }
    }
    if let Some(ink) = x.get(b"InkList").ok().and_then(|o| direct(d, o).as_array().ok()) {
        let strokes = ink.iter().filter_map(|s| direct(d, s).as_array().ok()).map(|s| Object::Array(pairs(s.iter().filter_map(|o| direct(d, o).as_float().ok()).collect())));
        set.push(("InkList", strokes.collect()));
    }
    let x = d.get_dictionary_mut(id).map_err(|e| e.to_string())?;
    for (k, v) in set { x.set(k, v); }
    Ok(())
}

pub fn set_text(d: &mut Document, page: usize, at: usize, text: &str) -> Res<()> {
    let id = own(d, page, at)?;
    let x = d.get_dictionary_mut(id).map_err(|e| e.to_string())?;
    x.set("Contents", lopdf::text_string(text));
    x.remove(b"RC");
    Ok(())
}

/// Size and color of text that Folio typed. None for text from other programs, which would look different afterwards.
pub fn typed(d: &Document, page: usize, at: usize) -> Option<(f32, [f32; 3])> {
    let all = list(d, edit::page(d, page).ok()?);
    let x = direct(d, all.get(at)?).as_dict().ok()?;
    let da = String::from_utf8_lossy(x.get(b"DA").ok()?.as_str().ok()?).into_owned();
    let w: Vec<&str> = da.split_whitespace().collect();
    let ["/Helv", size, "Tf", r, g, b, "rg"] = w[..] else { return None };
    Some((size.parse().ok()?, [r.parse().ok()?, g.parse().ok()?, b.parse().ok()?]))
}

/// A note being written: a new one, or the text of an annotation.
pub struct Noting {
    pub page: usize,
    /// Where a new note goes, in page points.
    pub new: Option<[f32; 2]>,
    pub at: usize,
    pub text: String,
    /// Where the window is, in page points.
    spot: [f32; 2],
    focus: bool,
}

/// What a stamp says.
#[derive(Clone)]
pub struct Stamp {
    pub word: String,
    pub date: bool,
}

pub const STAMPS: [&str; 10] = ["APPROVED", "NOT APPROVED", "REVIEWED", "DRAFT", "FINAL", "CONFIDENTIAL", "COPY", "PAID", "RECEIVED", "VOID"];

#[derive(Clone, Copy, PartialEq)]
pub struct Unit(pub &'static str, f64);

/// Units and how many millimeters each has.
pub const UNITS: [Unit; 5] = [Unit("mm", 1.0), Unit("cm", 10.0), Unit("m", 1000.0), Unit("in", 25.4), Unit("ft", 304.8)];

#[derive(Clone, Copy)]
pub struct Measure {
    /// The drawing's scale, as in 1:100.
    pub scale: f64,
    pub unit: Unit,
}

impl Measure {
    fn say(v: f64) -> String {
        let n = if v >= 100.0 { 1 } else if v >= 0.1 { 2 } else { 4 };
        format!("{v:.n$}")
    }

    fn one(&self) -> f64 {
        25.4 / 72.0 * self.scale / self.unit.1
    }

    pub fn length(&self, a: [f32; 2], b: [f32; 2]) -> f64 {
        ((b[0] - a[0]) as f64).hypot((b[1] - a[1]) as f64) * self.one()
    }

    pub fn distance(&self, a: [f32; 2], b: [f32; 2]) -> String {
        format!("{} {}", Self::say(self.length(a, b)), self.unit.0)
    }

    pub fn area(&self, p: &[[f32; 2]]) -> String {
        let next = |i: usize| p[(i + 1) % p.len()];
        let twice: f64 = (0..p.len()).map(|i| p[i][0] as f64 * next(i)[1] as f64 - next(i)[0] as f64 * p[i][1] as f64).sum();
        format!("{} {}²", Self::say((twice / 2.0).abs() * self.one() * self.one()), self.unit.0)
    }
}

impl Folio {
    fn note(&self, p: usize, at: usize) -> Option<&Note> {
        self.nav.notes.get(&p).filter(|_| self.nav_ver == self.ver)?.iter().find(|n| n.at == at)
    }

    pub fn chosen_note(&self) -> Option<&Note> {
        self.chosen.and_then(|(p, at)| self.note(p, at))
    }

    /// The smallest annotation at this spot.
    pub fn note_at(&self, p: usize, at: [f32; 2]) -> Option<&Note> {
        let tf = self.pages.get(p)?.1;
        let size = |n: &&Note| (n.r[2] - n.r[0]) * (n.r[3] - n.r[1]);
        let hit = |n: &&Note| {
            let r = links::on_screen(n.r, tf);
            at[0] >= r[0] - 2.0 && at[0] <= r[2] + 2.0 && at[1] >= r[1] - 2.0 && at[1] <= r[3] + 2.0
        };
        self.nav.notes.get(&p).filter(|_| self.nav_ver == self.ver)?.iter().filter(hit).min_by(|a, b| size(a).total_cmp(&size(b)))
    }

    /// Change an annotation and keep it chosen.
    fn change_note(&mut self, p: usize, at: usize, f: impl FnOnce(&mut Document) -> Res<()>) {
        let old = self.ver;
        self.comment(f);
        if self.ver != old { self.chosen = Some((p, at)); }
    }

    pub fn delete_note(&mut self) {
        let Some((p, at)) = self.chosen.take() else { return };
        self.noting = None;
        self.comment(|d| remove(d, p, at));
    }

    /// Write the text of the chosen annotation. Text typed with Folio is changed on the page itself.
    pub fn write_note(&mut self) {
        let Some(((p, at), n)) = self.chosen.and_then(|c| Some((c, self.note(c.0, c.1)?.clone()))) else { return };
        let r = links::on_screen(n.r, self.pages[p].1);
        if n.kind == "FreeText" {
            let look = self.bytes.as_ref().and_then(|b| typed(&edit::load(b).ok()?, p, at));
            if let Some((size, c)) = look {
                self.straighten(p, r[1]);
                self.size = size;
                self.tool = Tool::Text;
                let near = |k: &[u8; 3]| (0..3).map(|i| (k[i] as f32 / 255.0 - c[i]).abs()).sum::<f32>();
                self.set_color((0..crate::COLORS.len()).min_by(|a, b| near(&crate::COLORS[*a]).total_cmp(&near(&crate::COLORS[*b]))).unwrap());
                self.retyping = Some(crate::Retyping { at, r, was: (n.text.clone(), size, self.color()), focus: true });
                self.typing = Some((p, [r[0] + 1.0, r[1] + 1.0], n.text));
                self.chosen = None;
                return;
            }
            // Only its hidden text could be changed, and the page would go on showing the old words.
            self.msg = "This text box was made by another program, so Folio cannot change its words. Delete it and type the text again.".into();
            return;
        }
        self.noting = Some(Noting { page: p, new: None, at, text: n.text, spot: [r[0], r[3] + 4.0], focus: true });
    }

    pub fn new_note(&mut self, p: usize, at: [f32; 2]) {
        self.noting = Some(Noting { page: p, new: Some(at), at: 0, text: String::new(), spot: [at[0], at[1] + 24.0], focus: true });
    }

    pub fn commit_note(&mut self) {
        let Some(n) = self.noting.take() else { return };
        let text = n.text.trim_end().to_string();
        match n.new {
            Some(at) if !text.trim().is_empty() => self.apply(n.page, Mark::Note(at, text)),
            None if self.note(n.page, n.at).is_some_and(|o| o.text != text) => self.change_note(n.page, n.at, |d| set_text(d, n.page, n.at, &text)),
            _ => {}
        }
    }

    pub fn add_stamp(&mut self, p: usize, at: [f32; 2]) {
        let word = self.stamp.word.trim().to_string();
        if word.is_empty() { return; }
        let below = if self.stamp.date { crate::today() } else { String::new() };
        self.apply(p, Mark::Stamp(at, word, below));
    }

    /// Close the outline that is being measured.
    pub fn close_area(&mut self) {
        let Some((p, mut v)) = self.outline.take() else { return };
        v.dedup();
        if v.len() > 2 {
            let s = self.measure.area(&v);
            self.apply(p, Mark::Area(v, s));
        }
    }

    /// The chosen annotation: a frame, a dot for resizing, and moving it.
    pub fn show_chosen(&mut self, ui: &mut egui::Ui, p: usize, spot: Spot) {
        let Some((page, at)) = self.chosen.filter(|c| c.0 == p) else { return };
        let Some(n) = self.note(page, at).cloned() else { return };
        let tf = self.pages[p].1;
        let base = links::on_screen(n.r, tf);
        let mut r = spot.rect(base);
        let grip = n.resizes().then(|| r.right_bottom());
        if n.moves() {
            let resp = ui.interact(r.expand(5.0), ui.scope_id().with("chosen"), Sense::click_and_drag());
            let on_grip = |q: egui::Pos2| grip.is_some_and(|g| (q - g).length() < 12.0);
            if resp.drag_started() {
                self.moving = ui.input(|i| i.pointer.press_origin()).map(|q| (q, on_grip(q)));
            }
            if let Some(q) = resp.hover_pos() {
                let size = self.moving.map_or(on_grip(q), |m| m.1);
                ui.ctx().set_cursor_icon(if size { egui::CursorIcon::ResizeNwSe } else { egui::CursorIcon::Move });
            }
            if let (Some((from, size)), Some(q)) = (self.moving, resp.interact_pointer_pos()) {
                let by = q - from;
                if size {
                    r.max = (r.max + by).max(r.min + vec2(8.0, 8.0));
                    if n.kind == "Stamp" {
                        // Stamps and signatures keep their shape.
                        let old = spot.rect(base).size();
                        let k = (r.width() / old.x + r.height() / old.y) / 2.0;
                        r.max = r.min + old * k;
                    }
                } else {
                    r = r.translate(by);
                }
                if resp.drag_stopped() {
                    self.moving = None;
                    let (a, b) = (spot.at(r.min), spot.at(r.max));
                    let new = crate::norm(a, b);
                    if new.iter().zip(base).any(|(a, b)| (a - b).abs() > 0.3) {
                        self.change_note(p, at, |d| fit(d, p, at, tf, new));
                        return;
                    }
                }
            }
            if resp.double_clicked() { self.write_note(); }
        }
        let line = Stroke::new(1.5, ACCENT);
        ui.painter().rect_stroke(r, 2.0, line, egui::StrokeKind::Outside);
        if grip.is_some() { ui.painter().circle_filled(r.right_bottom(), 5.0, ACCENT); }
    }

    /// The window for writing a note, beside the page's spot.
    pub fn show_noting(&mut self, ui: &mut egui::Ui, p: usize, spot: Spot) {
        let Some(mut n) = self.noting.take_if(|n| n.page == p) else { return };
        let (mut done, mut drop, mut delete) = (false, false, false);
        let area = egui::Area::new(egui::Id::unique("note")).order(egui::Order::Foreground).fixed_pos(spot.pos(n.spot)).constrain(true);
        area.show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).corner_radius(10).inner_margin(10).show(ui, |ui| {
                ui.set_width(240.0);
                let te = ui.add(egui::TextEdit::multiline(&mut n.text).hint_text("Write a note").desired_rows(4).desired_width(240.0));
                if std::mem::take(&mut n.focus) { te.request_focus(); }
                ui.horizontal(|ui| {
                    done = ui.button(RichText::new("Done").color(ACCENT)).clicked();
                    drop = ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape));
                    if n.new.is_none() { delete = ui.button("Delete").on_hover_text("Delete the whole annotation").clicked(); }
                });
            });
        });
        if delete {
            self.chosen = Some((n.page, n.at));
            self.delete_note();
        } else if !drop {
            self.noting = Some(n);
            if done { self.commit_note(); }
        }
    }

    /// Lines and lengths while measuring.
    pub fn show_measuring(&mut self, ui: &egui::Ui, p: usize, spot: Spot, at: Option<egui::Pos2>) {
        let c = crate::COLORS[self.color()];
        let col = Color32::from_rgb(c[0], c[1], c[2]);
        let say = |q: egui::Pos2, s: String| {
            let g = ui.painter().layout_no_wrap(s, egui::FontId::proportional(13.0), Color32::WHITE);
            let r = egui::Rect::from_min_size(q + vec2(12.0, 12.0), g.size() + vec2(12.0, 6.0));
            ui.painter().rect_filled(r, 5.0, Color32::from_gray(38));
            ui.painter().galley(r.min + vec2(6.0, 3.0), g, Color32::WHITE);
        };
        if self.tool == Tool::Distance && self.drag_page == p && self.drag.len() > 1 {
            let (a, b) = (self.drag[0], self.drag[self.drag.len() - 1]);
            ui.painter().line_segment([spot.pos(a), spot.pos(b)], Stroke::new(1.5, col));
            say(spot.pos(b), self.measure.distance(a, b));
        }
        if let Some((_, v)) = self.outline.as_ref().filter(|o| o.0 == p) {
            let mut all: Vec<egui::Pos2> = v.iter().map(|q| spot.pos(*q)).collect();
            for q in &all { ui.painter().circle_filled(*q, 3.0, col); }
            if let Some(q) = at.filter(|_| self.tool == Tool::Area) {
                all.push(q);
                let mut w = v.clone();
                w.push(spot.at(q));
                say(q, if w.len() > 2 { self.measure.area(&w) } else { self.measure.distance(w[0], w[1]) });
            }
            ui.painter().add(egui::Shape::line(all, Stroke::new(1.5, col)));
        }
    }

    /// The choices for stamps, shown above the dock.
    pub fn stamp_choices(&mut self, ui: &mut egui::Ui) {
        let open = ui.button("Words").on_hover_text("Choose a usual stamp");
        egui::Popup::menu(&open).show(|ui| {
            for w in STAMPS { if ui.button(w).clicked() { self.stamp.word = w.into(); } }
        });
        ui.add(egui::TextEdit::singleline(&mut self.stamp.word).desired_width(120.0).char_limit(40)).on_hover_text("What the stamp says");
        ui.checkbox(&mut self.stamp.date, "Date");
    }

    pub fn measure_choices(&mut self, ui: &mut egui::Ui) {
        ui.label("Scale 1 :").on_hover_text("The scale of the drawing, such as 1:100. With 1:1, lengths are those on the paper");
        ui.add(egui::DragValue::new(&mut self.measure.scale).range(0.001..=1e7).speed(1.0).max_decimals(3));
        for u in UNITS {
            if ui.selectable_label(self.measure.unit == u, u.0).clicked() { self.measure.unit = u; }
        }
        if self.outline.is_some() && ui.button(RichText::new("Close").color(ACCENT)).on_hover_text("Enter, or click the first point").clicked() { self.close_area(); }
    }

    pub fn note_choices(&mut self, ui: &mut egui::Ui) {
        let Some(n) = self.chosen_note().cloned() else { return };
        ui.label(RichText::new(n.name()).weak());
        if n.locked {
            ui.label(RichText::new("is locked").weak());
            return;
        }
        let name = if matches!(n.kind.as_str(), "FreeText" | "Text") { "Edit text" } else if n.text.is_empty() { "Add comment" } else { "Edit comment" };
        if n.kind != "Stamp" && ui.button(name).clicked() { self.write_note(); }
        if icons::button(ui, icons::DELETE, "Delete annotation", "Delete", false).clicked() { self.delete_note(); }
    }
}
