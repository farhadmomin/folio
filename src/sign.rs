//! Filling in forms in the window, and making and placing a signature.
use crate::forms::{self, Field, Kind};
use crate::{ACCENT, Folio, Tool, convert, dialogs};
use eframe::egui::{self, Color32, Key, Rect, Sense, Stroke, pos2, vec2};
use lopdf::Permissions;
use image::{Rgba, RgbaImage};

pub struct Filling {
    pub page: usize,
    pub field: Field,
    pub text: String,
    pub focus: bool,
}

/// The window for making a signature.
#[derive(Default)]
pub struct Making {
    strokes: Vec<Vec<egui::Pos2>>,
    picture: Option<RgbaImage>,
    keep_paper: bool,
    shown: Option<egui::TextureHandle>,
    blue: bool,
    error: String,
    /// A signature field to put it in.
    pub field: Option<(usize, [f32; 4])>,
}

/// A signature on a page, before it is fixed there.
pub struct Placing {
    pub page: usize,
    pub r: [f32; 4],
    grip: Option<bool>,
}

const PAD: egui::Vec2 = vec2(420.0, 160.0);

/// Turn pen strokes into a picture with a clear background.
fn ink(strokes: &[Vec<egui::Pos2>], blue: bool) -> Option<RgbaImage> {
    let k = 3.0;
    let mut img = RgbaImage::from_pixel((PAD.x * k) as u32, (PAD.y * k) as u32, if blue { Rgba([20, 50, 150, 0]) } else { Rgba([20, 20, 24, 0]) });
    let r = 1.3 * k;
    for s in strokes {
        for i in 0..s.len() {
            let (a, b) = (s[i.saturating_sub(1)].to_vec2() * k, s[i].to_vec2() * k);
            let d = b - a;
            let (lo, hi) = (a.min(b) - vec2(r + 1.0, r + 1.0), a.max(b) + vec2(r + 1.0, r + 1.0));
            for y in lo.y.max(0.0) as u32..(hi.y.max(0.0) as u32 + 1).min(img.height()) {
                for x in lo.x.max(0.0) as u32..(hi.x.max(0.0) as u32 + 1).min(img.width()) {
                    let p = vec2(x as f32 + 0.5, y as f32 + 0.5);
                    let t = if d == vec2(0.0, 0.0) { 0.0 } else { ((p - a).dot(d) / d.length_sq()).clamp(0.0, 1.0) };
                    let cover = ((r + 0.5 - (p - a - d * t).length()).clamp(0.0, 1.0) * 255.0) as u8;
                    let q = img.get_pixel_mut(x, y);
                    q[3] = q[3].max(cover);
                }
            }
        }
    }
    trim(img)
}

/// Cut away the empty edges. None if nothing is left.
fn trim(img: RgbaImage) -> Option<RgbaImage> {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, p) in img.enumerate_pixels().filter(|p| p.2[3] > 24) {
        _ = p;
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    (x0 <= x1).then(|| image::imageops::crop_imm(&img, x0, y0, x1 - x0 + 1, y1 - y0 + 1).to_image())
}

/// Make the paper of a photographed signature clear.
pub fn clear_paper(img: &RgbaImage) -> Option<RgbaImage> {
    if img.pixels().any(|p| p[3] < 128) {
        return trim(img.clone());
    }
    let light = |p: &Rgba<u8>| (p[0] as u32 * 3 + p[1] as u32 * 6 + p[2] as u32) / 10;
    // Shadows make the paper uneven, so each part of the picture gets its own paper color.
    let cell = (img.width().max(img.height()) / 12).max(8);
    let (cw, ch) = (img.width().div_ceil(cell), img.height().div_ceil(cell));
    let mut papers = vec![];
    for y in 0..ch {
        for x in 0..cw {
            let mut v: Vec<(u32, Rgba<u8>)> = vec![];
            for j in (y * cell..((y + 1) * cell).min(img.height())).step_by(3) {
                for i in (x * cell..((x + 1) * cell).min(img.width())).step_by(3) {
                    let p = *img.get_pixel(i, j);
                    v.push((light(&p), p));
                }
            }
            v.sort_by_key(|p| p.0);
            papers.push(v[v.len() * 4 / 5].1);
        }
    }
    let mut out = img.clone();
    for (x, y, p) in out.enumerate_pixels_mut() {
        // Blend the four nearest parts.
        let (fx, fy) = ((x as f32 / cell as f32 - 0.5).clamp(0.0, (cw - 1) as f32), (y as f32 / cell as f32 - 0.5).clamp(0.0, (ch - 1) as f32));
        let (i, j) = (fx as u32, fy as u32);
        let at = |i: u32, j: u32, c: usize| papers[(j.min(ch - 1) * cw + i.min(cw - 1)) as usize][c] as f32;
        let (u, v) = (fx.fract(), fy.fract());
        let paper = [0, 1, 2].map(|c| (at(i, j, c) * (1.0 - u) + at(i + 1, j, c) * u) * (1.0 - v) + (at(i, j + 1, c) * (1.0 - u) + at(i + 1, j + 1, c) * u) * v);
        let dark = (0..3).map(|c| 1.0 - p[c] as f32 / paper[c].max(1.0)).fold(0.0f32, f32::max);
        let a = ((dark - 0.14) / 0.4).clamp(0.0, 1.0);
        if a > 0.0 {
            for c in 0..3 {
                p[c] = ((p[c] as f32 - (1.0 - a) * paper[c]) / a).clamp(0.0, 255.0) as u8;
            }
        }
        p[3] = (a * 255.0) as u8;
    }
    trim(out)
}

fn texture(ctx: &egui::Context, img: &RgbaImage) -> egui::TextureHandle {
    let size = [img.width() as usize, img.height() as usize];
    ctx.load_texture("signature", egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), egui::TextureOptions::LINEAR)
}

impl Folio {
    pub fn load_signature(&mut self, path: &std::path::Path) {
        let read = image::ImageReader::open(path).map_err(|e| e.to_string()).and_then(|r| r.with_guessed_format().map_err(|e| e.to_string())?.decode().map_err(|e| e.to_string()));
        let Some(m) = &mut self.making else { return };
        match read {
            Ok(i) => {
                (m.picture, m.shown, m.error) = (Some(i.thumbnail(i.width().min(1600), i.height().min(1600)).to_rgba8()), None, String::new());
                m.strokes.clear();
            }
            Err(e) => m.error = format!("Could not read the picture: {e}"),
        }
    }

    pub fn signature_window(&mut self, ctx: &egui::Context) {
        let Some(mut m) = self.making.take() else { return };
        let (mut open, mut done, mut choose) = (true, None, false);
        egui::Modal::new(egui::Id::unique("sign")).frame(dialogs::card(ctx)).show(ctx, |ui| {
            ui.set_width(PAD.x);
            ui.heading("Signature");
            ui.label(egui::RichText::new("Draw it here, or use a photo or scan of it on white paper.").weak());
            ui.add_space(8.0);
            let (r, resp) = ui.allocate_exact_size(PAD, Sense::drag());
            ui.painter().rect(r, 6.0, Color32::WHITE, Stroke::new(1.0, Color32::from_gray(200)), egui::StrokeKind::Inside);
            if let Some(p) = &m.picture {
                if m.shown.is_none() {
                    let i = if m.keep_paper { Some(p.clone()) } else { clear_paper(p) };
                    m.shown = Some(texture(ctx, &i.unwrap_or_else(|| p.clone())));
                }
                let t = m.shown.as_ref().unwrap();
                let s = t.resolution_vec2();
                let k = ((PAD.x - 16.0) / s.x).min((PAD.y - 16.0) / s.y);
                crate::picture(ui, t.id(), Rect::from_center_size(r.center(), s * k));
            } else {
                if resp.drag_started() { m.strokes.push(vec![]); }
                if resp.dragged()
                    && let (Some(q), Some(s)) = (resp.interact_pointer_pos(), m.strokes.last_mut())
                {
                    let q = r.clamp(q) - r.min.to_vec2();
                    if s.last() != Some(&q) { s.push(q); }
                }
                let col = if m.blue { Color32::from_rgb(20, 50, 150) } else { Color32::from_rgb(20, 20, 24) };
                for s in &m.strokes {
                    ui.painter().add(egui::Shape::line(s.iter().map(|q| *q + r.min.to_vec2()).collect(), Stroke::new(2.6, col)));
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                choose = ui.button("From picture…").clicked();
                if ui.button("Clear").clicked() { (m.strokes, m.picture, m.shown) = (vec![], None, None); }
                if m.picture.is_some() {
                    let mut clean = !m.keep_paper;
                    if ui.checkbox(&mut clean, "Remove the paper").changed() { (m.keep_paper, m.shown) = (!clean, None); }
                } else {
                    ui.checkbox(&mut m.blue, "Blue ink");
                }
            });
            if !m.error.is_empty() { ui.colored_label(Color32::from_rgb(200, 60, 50), &m.error); }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) { open = false; }
                let some = m.picture.is_some() || m.strokes.iter().any(|s| s.len() > 1);
                if ui.add_enabled(some, egui::Button::new(egui::RichText::new("Use signature").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                    done = match &m.picture {
                        Some(p) if m.keep_paper => Some(p.clone()),
                        Some(p) => clear_paper(p),
                        None => ink(&m.strokes, m.blue),
                    };
                    if done.is_none() { m.error = "No ink was found. Try leaving the paper in.".into(); }
                }
            });
        });
        let field = m.field;
        if done.is_none() && open { self.making = Some(m); }
        if choose && let Some(p) = rfd::FileDialog::new().add_filter("Pictures", convert::IMAGES).pick_file() { self.load_signature(&p); }
        if let Some(i) = done {
            self.signature = Some((texture(ctx, &i), i));
            self.place(field);
        }
    }

    /// Put the signature in a field, or in the middle of what is on screen.
    pub fn place(&mut self, field: Option<(usize, [f32; 4])>) {
        let Some((_, i)) = &self.signature else { return };
        let ratio = i.height() as f32 / i.width() as f32;
        let page = field.map_or(self.cur, |f| f.0);
        self.straighten(page, field.map_or(0.0, |f| f.1[1]));
        let [pw, ph] = self.pages[page].0;
        let r = match field {
            Some((_, f)) => {
                let w = (f[2] - f[0]).min((f[3] - f[1]) / ratio);
                let (x, y) = ((f[0] + f[2] - w) / 2.0, (f[1] + f[3] - w * ratio) / 2.0);
                [x, y, x + w, y + w * ratio]
            }
            None => {
                let w = 160.0f32.min(pw * 0.5).min(90.0 / ratio);
                let (x, y) = ((pw - w) / 2.0, (self.top.max(0.0) + self.view / 2.0 - w * ratio / 2.0).clamp(0.0, (ph - w * ratio).max(0.0)));
                [x, y, x + w, y + w * ratio]
            }
        };
        self.placing = Some(Placing { page, r, grip: None });
        self.tool = Tool::Select;
    }

    pub fn commit_signature(&mut self) {
        let Some(p) = self.placing.take() else { return };
        let Some((_, i)) = &self.signature else { return };
        let (i, tf) = (i.clone(), self.pages[p.page].1);
        self.comment(|d| forms::stamp(d, p.page, tf, p.r, &i));
    }

    /// Draw the signature that is being placed, and move or resize it.
    pub fn show_signature(&mut self, ui: &mut egui::Ui, p: usize, page: Rect, z: f32) {
        let (Some(s), Some((t, _))) = (&mut self.placing, &self.signature) else { return };
        if s.page != p { return; }
        let r = Rect::from_min_max(page.min + vec2(s.r[0], s.r[1]) * z, page.min + vec2(s.r[2], s.r[3]) * z);
        let resp = ui.interact(r.expand(6.0), ui.scope_id().with("placing"), Sense::click_and_drag());
        crate::picture(ui, t.id(), r);
        ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, ACCENT), egui::StrokeKind::Outside);
        ui.painter().circle_filled(r.right_bottom(), 5.0, ACCENT);
        let corner = |q: egui::Pos2| (q - r.right_bottom()).length() < 14.0;
        if let Some(q) = resp.hover_pos() {
            ui.ctx().set_cursor_icon(if s.grip == Some(true) || corner(q) { egui::CursorIcon::ResizeNwSe } else { egui::CursorIcon::Move });
        }
        if resp.drag_started() { s.grip = ui.input(|i| i.pointer.press_origin()).map(corner); }
        if resp.dragged() {
            let d = resp.drag_delta() / z;
            let [w, h] = self.pages[p].0;
            let (sw, sh) = (s.r[2] - s.r[0], s.r[3] - s.r[1]);
            if s.grip == Some(true) {
                let k = sh / sw;
                let nw = (sw + (d.x + d.y / k) / 2.0).clamp(12.0, (w - s.r[0]).min((h - s.r[1]) / k).max(12.0));
                (s.r[2], s.r[3]) = (s.r[0] + nw, s.r[1] + nw * k);
            } else {
                let (x, y) = ((s.r[0] + d.x).clamp(0.0, (w - sw).max(0.0)), (s.r[1] + d.y).clamp(0.0, (h - sh).max(0.0)));
                s.r = [x, y, x + sw, y + sh];
            }
        }
        if resp.drag_stopped() { s.grip = None; }
    }

    pub fn field_at(&self, p: usize, at: [f32; 2]) -> Option<&Field> {
        let list = self.nav.fields.get(&p).filter(|_| self.nav_ver == self.ver)?;
        list.iter().rev().find(|f| {
            let r = crate::links::on_screen(f.r, self.pages[p].1);
            at[0] >= r[0] - 1.0 && at[0] <= r[2] + 1.0 && at[1] >= r[1] - 1.0 && at[1] <= r[3] + 1.0
        })
    }

    pub fn use_field(&mut self, p: usize, f: Field) {
        match &f.kind {
            Kind::Check(on) => self.fill(&f, if f.ticked() { "Off" } else { on }),
            Kind::Radio(on) => if !f.ticked() { self.fill(&f, on) },
            Kind::Sign => {
                let area = Some((p, crate::links::on_screen(f.r, self.pages[p].1)));
                if self.signature.is_some() { self.place(area) } else { self.making = Some(Making { field: area, ..Default::default() }) }
            }
            _ => {
                self.straighten(p, crate::links::on_screen(f.r, self.pages[p].1)[1]);
                self.filling = Some(Filling { page: p, text: f.value.replace("\r\n", "\n").replace('\r', "\n"), field: f, focus: true });
            }
        }
    }

    fn fill(&mut self, f: &Field, value: &str) {
        let old = self.ver;
        if !self.may(Permissions::FILLABLE | Permissions::ANNOTABLE, "filling it in") { return; }
        self.change(|d| forms::fill(d, f.id, value));
        if self.ver != old {
            // Pages and places are the same as before, so links and fields can be used at once.
            self.nav_ver = self.ver;
            for g in self.nav.fields.values_mut().flatten().filter(|g| g.id == f.id) { g.value = value.into(); }
        }
    }

    pub fn commit_field(&mut self) {
        if let Some(f) = self.filling.take()
            && f.text != f.field.value.replace("\r\n", "\n").replace('\r', "\n")
        {
            self.fill(&f.field, &f.text);
        }
    }

    /// Color the fields lightly, and show the one being filled in.
    pub fn show_fields(&mut self, ui: &mut egui::Ui, p: usize, spot: crate::Spot) {
        let (page, z) = (spot.r, spot.z);
        if self.tool != Tool::Select { return; }
        let tf = self.pages[p].1;
        let to = |r: [f32; 4]| spot.rect(crate::links::on_screen(r, tf));
        let paint = ui.painter().with_clip_rect(ui.clip_rect().intersect(page));
        for f in self.nav.fields.get(&p).filter(|_| self.nav_ver == self.ver).into_iter().flatten() {
            paint.rect_filled(to(f.r), 1.0, ACCENT.gamma_multiply(0.10));
        }
        let Some(f) = self.filling.as_mut().filter(|f| f.page == p) else { return };
        let r = to(f.field.r);
        let (mut done, mut next, mut pick) = (false, None, None);
        paint.rect_stroke(r, 1.0, Stroke::new(1.5, ACCENT), egui::StrokeKind::Outside);
        match &f.field.kind {
            Kind::Choice(o) => {
                let area = egui::Area::new(egui::Id::unique("options")).order(egui::Order::Foreground).fixed_pos(pos2(r.left(), r.bottom() + 2.0)).constrain(true);
                let out = area.show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                            ui.set_min_width(r.width().max(120.0));
                            for (v, n) in o {
                                if ui.selectable_label(*v == f.text, n).clicked() { pick = Some(v.clone()); }
                            }
                            if o.is_empty() { ui.label("This list is empty."); }
                        });
                    });
                });
                done = !std::mem::take(&mut f.focus) && out.response.clicked_elsewhere();
            }
            Kind::Text { lines, max, secret } => {
                let back = if ui.visuals().dark_mode { Color32::from_gray(40) } else { Color32::WHITE };
                paint.rect_filled(r, 1.0, back);
                let te = if *lines { egui::TextEdit::multiline(&mut f.text) } else { egui::TextEdit::singleline(&mut f.text) };
                let te = te.font(egui::FontId::proportional(f.field.size * z)).password(*secret).char_limit(max.unwrap_or(usize::MAX)).margin(egui::Margin::symmetric(2, 0)).frame(egui::Frame::NONE).align(if *lines { egui::Align2::LEFT_TOP } else { egui::Align2::LEFT_CENTER }).lock_focus(true);
                let resp = ui.put(r, te);
                if std::mem::take(&mut f.focus) { resp.request_focus(); }
                if resp.has_focus() || resp.lost_focus() {
                    let (tab, shift, enter) = ui.input(|i| (i.key_pressed(Key::Tab), i.modifiers.shift, i.key_pressed(Key::Enter)));
                    if tab {
                        f.text = f.text.replace('\t', "");
                        next = Some(!shift);
                    }
                    done = tab || (enter && !*lines);
                }
            }
            _ => done = true,
        }
        if let Some(v) = pick { f.text = v; done = true; }
        if done {
            let id = f.field.id;
            self.commit_field();
            if let Some(ahead) = next { self.next_field(id, ahead); }
        }
    }

    /// Tab goes to the next box for text, on any page.
    fn next_field(&mut self, id: lopdf::ObjectId, ahead: bool) {
        let mut all: Vec<(usize, &Field)> = self.nav.fields.iter().flat_map(|(p, v)| v.iter().map(move |f| (*p, f))).filter(|f| matches!(f.1.kind, Kind::Text { .. } | Kind::Choice(_))).collect();
        all.sort_by_key(|f| f.0);
        let Some(i) = all.iter().position(|f| f.1.id == id) else { return };
        let j = if ahead { (i + 1) % all.len() } else { (i + all.len() - 1) % all.len() };
        let (p, f) = (all[j].0, all[j].1.clone());
        // Bring it into view if it is on another page.
        if p != all[i].0 {
            (self.goto, self.goto_y) = (Some(p), (crate::links::on_screen(f.r, self.pages[p].1)[1] - 100.0).max(0.0));
        }
        self.use_field(p, f);
    }
}
