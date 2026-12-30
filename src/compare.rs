//! Comparing two versions of a PDF: words that came, went or changed, and pictures that look different.
use crate::{ACCENT, Bytes, Folio, Spot, engine, icons};
use eframe::egui::{self, Color32, RichText, Sense, Stroke, vec2};
use similar::{Algorithm, DiffOp};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Added,
    Removed,
    Changed,
    /// A picture or drawing looks different.
    Looks,
}

impl Kind {
    fn name(self) -> &'static str {
        match self { Kind::Added => "Added", Kind::Removed => "Removed", Kind::Changed => "Changed", Kind::Looks => "Looks different" }
    }

    fn color(self) -> Color32 {
        match self { Kind::Added => Color32::from_rgb(30, 160, 90), Kind::Removed => Color32::from_rgb(220, 60, 60), Kind::Changed => Color32::from_rgb(222, 146, 20), Kind::Looks => Color32::from_rgb(110, 90, 220) }
    }
}

pub struct Change {
    pub kind: Kind,
    /// Where it is in the open document. Of removed text this is where it was.
    pub page: usize,
    pub r: Vec<[f32; 4]>,
    /// The page in the other version.
    pub other: usize,
    pub before: String,
    pub now: String,
    /// The old look of a picture.
    pub old: Option<egui::ColorImage>,
    shown: Option<egui::TextureHandle>,
}

pub struct Compared {
    /// The version of the open document that was compared.
    pub ver: u64,
    pub path: PathBuf,
    pub list: Vec<Change>,
    pub at: Option<usize>,
    /// Number of pages: in the other one, and here.
    pub pages: [usize; 2],
}

struct Word {
    s: String,
    page: usize,
    r: [f32; 4],
}

fn join(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn words(page: usize, text: &[engine::Ch], out: &mut Vec<Word>) {
    let mut open = false;
    for c in text {
        if c.s.trim().is_empty() {
            open = false;
        } else if let Some(w) = out.last_mut().filter(|_| open) {
            w.s += &c.s;
            w.r = join(w.r, c.r);
        } else {
            out.push(Word { s: c.s.clone(), page, r: c.r });
            open = true;
        }
    }
}

/// One rectangle for the words of each line.
fn lines(w: &[Word]) -> Vec<[f32; 4]> {
    let mut out: Vec<[f32; 4]> = vec![];
    for w in w {
        let (mid, high) = ((w.r[1] + w.r[3]) / 2.0, w.r[3] - w.r[1]);
        match out.last_mut() {
            Some(l) if mid > l[1] && mid < l[3] && w.r[0] >= l[0] && w.r[0] - l[2] < high * 3.0 => *l = join(*l, w.r),
            _ => out.push(w.r),
        }
    }
    out
}

fn said(w: &[Word]) -> String {
    w.iter().map(|w| w.s.as_str()).collect::<Vec<_>>().join(" ")
}

/// Changed pieces of the text: a range of old words and a range of new ones. Also which words are the same.
type Pieces = (Vec<([usize; 2], [usize; 2])>, Vec<(usize, usize)>);

fn pieces(a: &[Word], b: &[Word]) -> Pieces {
    // Numbers are compared faster than words.
    let mut ids: HashMap<&str, usize> = HashMap::new();
    let mut all = vec![];
    for w in a.iter().chain(b) {
        let n = ids.len();
        all.push(*ids.entry(&w.s).or_insert(n));
    }
    let (x, y) = all.split_at(a.len());
    let ops = similar::capture_diff_slices_deadline(Algorithm::Patience, x, y, Some(Instant::now() + Duration::from_secs(20)));
    let (mut out, mut same): Pieces = (vec![], vec![]);
    for op in ops {
        if let DiffOp::Equal { old_index, new_index, len } = op {
            same.extend((0..len).map(|i| (old_index + i, new_index + i)));
            continue;
        }
        let (o, n) = (op.old_range(), op.new_range());
        match out.last_mut() {
            // A word or two in between do not make it another change.
            Some((lo, ln)) if o.start - lo[1] <= 2 && a.get(o.start).is_none_or(|w| w.page == a[lo[0].min(a.len() - 1)].page) => (lo[1], ln[1]) = (o.end, n.end),
            _ => out.push(([o.start, o.end], [n.start, n.end])),
        }
    }
    (out, same)
}

/// The areas where two drawings of a page differ, away from text that was compared already.
fn looks(a: &(usize, usize, Vec<u8>), b: &(usize, usize, Vec<u8>), skip: &[[f32; 4]]) -> Vec<[f32; 4]> {
    const CELL: usize = 8;
    let (w, h) = (a.0.min(b.0), a.1.min(b.1));
    let (cw, ch) = (w.div_ceil(CELL), h.div_ceil(CELL));
    let mut covered = vec![false; cw * ch];
    for r in skip {
        for y in (r[1].max(0.0) as usize / CELL)..=((r[3].max(0.0) as usize / CELL).min(ch - 1)) {
            for x in (r[0].max(0.0) as usize / CELL)..=((r[2].max(0.0) as usize / CELL).min(cw - 1)) { covered[y * cw + x] = true; }
        }
    }
    let mut hot = vec![false; cw * ch];
    for cy in 0..ch {
        for cx in 0..cw {
            if covered[cy * cw + cx] { continue; }
            let mut n = 0;
            for y in cy * CELL..((cy + 1) * CELL).min(h) {
                for x in cx * CELL..((cx + 1) * CELL).min(w) {
                    let (p, q) = (&a.2[(y * a.0 + x) * 4..][..3], &b.2[(y * b.0 + x) * 4..][..3]);
                    n += p.iter().zip(q).any(|(p, q)| p.abs_diff(*q) > 60) as usize;
                }
            }
            hot[cy * cw + cx] = n >= 4;
        }
    }
    // Neighboring cells, with a gap of one, are one difference.
    let mut out: Vec<[f32; 4]> = vec![];
    for start in 0..hot.len() {
        if !std::mem::take(&mut hot[start]) { continue; }
        let (mut todo, mut r) = (vec![start], [cw, ch, 0, 0]);
        while let Some(i) = todo.pop() {
            let (x, y) = (i % cw, i / cw);
            r = [r[0].min(x), r[1].min(y), r[2].max(x + 1), r[3].max(y + 1)];
            for ny in y.saturating_sub(2)..(y + 3).min(ch) {
                for nx in x.saturating_sub(2)..(x + 3).min(cw) {
                    if std::mem::take(&mut hot[ny * cw + nx]) { todo.push(ny * cw + nx); }
                }
            }
        }
        out.push(r.map(|v| (v * CELL) as f32));
    }
    if out.len() > 12 { out = vec![out.into_iter().reduce(join).unwrap()]; }
    out
}

fn cut(p: &(usize, usize, Vec<u8>), r: [f32; 4]) -> egui::ColorImage {
    let (x0, y0) = ((r[0] as usize).min(p.0 - 1), (r[1] as usize).min(p.1 - 1));
    let (x1, y1) = ((r[2] as usize).clamp(x0 + 1, p.0), (r[3] as usize).clamp(y0 + 1, p.1));
    let px: Vec<u8> = (y0..y1).flat_map(|y| p.2[(y * p.0 + x0) * 4..(y * p.0 + x1) * 4].to_vec()).collect();
    egui::ColorImage::from_rgba_unmultiplied([x1 - x0, y1 - y0], &px)
}

/// Find what is different in `new`. Counts the pages it has looked at.
pub fn compare(old: &Bytes, new: &Bytes, done: &AtomicUsize, cancel: &AtomicBool) -> Result<Vec<Change>, String> {
    let (a, b) = (engine::open(old)?, engine::open(new)?);
    let (mut x, mut y) = (vec![], vec![]);
    for (pdf, out) in [(&a, &mut x), (&b, &mut y)] {
        for (i, p) in pdf.pages().iter().enumerate() {
            if cancel.load(Ordering::Relaxed) { return Err("Comparing cancelled.".into()); }
            words(i, &engine::text_of(p), out);
            done.fetch_add(1, Ordering::Relaxed);
        }
    }
    let (parts, same) = pieces(&x, &y);
    let mut out: Vec<Change> = vec![];
    for (o, n) in parts {
        let (was, is) = (&x[o[0]..o[1]], &y[n[0]..n[1]]);
        let kind = match (was.is_empty(), is.is_empty()) { (true, _) => Kind::Added, (_, true) => Kind::Removed, _ => Kind::Changed };
        // Text over a page break is one change for each page.
        let mut i = 0;
        loop {
            let page = is.get(i).map(|w| w.page);
            let end = i + is[i..].iter().take_while(|w| Some(w.page) == page).count();
            let here = &is[i..end];
            let (page, r) = match page {
                Some(p) => (p, lines(here)),
                // Removed text leaves a mark after the word before it, or in front of the next one.
                None => match (n[0].checked_sub(1).map(|i| &y[i]), y.get(n[0])) {
                    (Some(w), _) => (w.page, vec![[w.r[2] + 1.0, w.r[1], w.r[2] + 3.0, w.r[3]]]),
                    (None, Some(w)) => (w.page, vec![[w.r[0] - 3.0, w.r[1], w.r[0] - 1.0, w.r[3]]]),
                    (None, None) => (was[0].page.min(b.pages().len() - 1), vec![]),
                },
            };
            let first = i == 0;
            out.push(Change { kind, page, r, other: was.first().or(x.get(o[0]).or(x.last())).map_or(0, |w| w.page), before: if first { said(was) } else { String::new() }, now: said(here), old: None, shown: None });
            i = end;
            if i >= is.len() { break; }
        }
    }
    // Pages that belong together have the most words in common. Without text, the same number has to do.
    let mut votes: HashMap<(usize, usize), (usize, usize)> = HashMap::new();
    for (i, j) in &same {
        let (p, q) = (&x[*i], &y[*j]);
        let v = votes.entry((q.page, p.page)).or_default();
        v.0 += 1;
        v.1 += (0..4).all(|k| (p.r[k] - q.r[k]).abs() < 2.0) as usize;
    }
    let mut empty = [vec![true; a.pages().len()], vec![true; b.pages().len()]];
    x.iter().for_each(|w| empty[0][w.page] = false);
    y.iter().for_each(|w| empty[1][w.page] = false);
    let cache = (hayro::RenderCache::new(), hayro::RenderCache::new());
    for (q, page) in b.pages().iter().enumerate() {
        if cancel.load(Ordering::Relaxed) { return Err("Comparing cancelled.".into()); }
        done.fetch_add(1, Ordering::Relaxed);
        let best = votes.iter().filter(|v| v.0.0 == q).max_by_key(|v| (v.1.0, std::cmp::Reverse(v.0.1)));
        let p = match best {
            // Where the text has moved, pictures have too, and everything would look different.
            Some((k, (all, still))) if still * 10 >= all * 6 => k.1,
            Some(_) => continue,
            None if empty[1][q] && empty[0].get(q) == Some(&true) => q,
            None => continue,
        };
        let other = &a.pages()[p];
        let (s, t) = (other.render_dimensions(), page.render_dimensions());
        if (s.0 - t.0).abs() > 1.0 || (s.1 - t.1).abs() > 1.0 { continue; }
        // Huge plans are looked at in less detail.
        let k = (2000.0 / t.0.max(t.1)).min(1.0);
        let (one, two) = (engine::raster(other, &cache.0, k), engine::raster(page, &cache.1, k));
        let skip: Vec<[f32; 4]> = x.iter().filter(|w| w.page == p).chain(y.iter().filter(|w| w.page == q)).map(|w| w.r.map(|v| v * k)).collect();
        for r in looks(&one, &two, &skip) {
            out.push(Change { kind: Kind::Looks, page: q, r: vec![r.map(|v| v / k)], other: p, before: String::new(), now: String::new(), old: Some(cut(&one, r)), shown: None });
        }
    }
    out.sort_by(|a, b| a.page.cmp(&b.page).then(a.r.first().map_or(0.0, |r| r[1]).total_cmp(&b.r.first().map_or(0.0, |r| r[1]))));
    Ok(out)
}

/// The start of a longer text.
fn short(s: &str) -> String {
    if s.chars().count() > 160 { s.chars().take(150).collect::<String>() + "…" } else { s.into() }
}

impl Folio {
    /// Choose the other version.
    pub fn ask_compare(&mut self) {
        self.commit_text();
        if let Some(p) = rfd::FileDialog::new().set_title("The older version").add_filter("PDF", &["pdf"]).pick_file() { self.compare_with(p); }
    }

    pub fn compare_with(&mut self, path: PathBuf) {
        let Some(new) = self.bytes.clone() else { return };
        let old = match std::fs::read(&path) {
            Ok(b) => match crate::protect::open(&b, "") {
                Ok(Some((b, _))) => Bytes::new(b),
                Err(crate::protect::Failed::Password) => {
                    self.msg = "The other PDF needs a password. Save it without one to compare.".into();
                    return;
                }
                _ => Bytes::new(b),
            },
            Err(e) => {
                self.msg = format!("Could not open the file: {e}");
                return;
            }
        };
        let (here, ver, ctx) = (self.pages.len(), self.ver, self.ctx.clone());
        let count = match engine::page_info(&old) {
            Ok(p) => p.len(),
            Err(e) => {
                self.msg = e;
                return;
            }
        };
        self.start(&ctx, "Comparing", count + here * 2, move |d, c| {
            let list = compare(&old, &new, d, c)?;
            Ok(crate::dialogs::Done::Compared(Compared { ver, path, list, at: None, pages: [count, here] }))
        });
    }

    pub fn show_changes(&mut self, c: Compared) {
        self.msg = match c.list.len() { 0 => "No differences found.".into(), 1 => "1 difference".into(), n => format!("{n} differences") };
        let some = !c.list.is_empty();
        self.compared = Some(c);
        self.show_panel(crate::ui::Panel::Compare);
        if some { self.go_to_change(0); }
    }

    pub fn go_to_change(&mut self, i: usize) {
        let Some(c) = &mut self.compared else { return };
        let Some((page, r)) = c.list.get(i).map(|x| (x.page, x.r.first().copied())) else { return };
        c.at = Some(i);
        if page < self.pages.len() {
            let y = r.map_or(0.0, |r| self.spot(page, egui::Pos2::ZERO, 1.0).pos([r[0], r[1]]).y);
            (self.goto, self.goto_y) = (Some(page), (y - 80.0).max(0.0));
        }
    }

    /// Marks on the page.
    pub fn paint_changes(&self, paint: &egui::Painter, p: usize, spot: Spot) {
        let Some(c) = self.compared.as_ref().filter(|c| c.ver == self.ver && self.panel_open && self.panel == crate::ui::Panel::Compare) else { return };
        for (i, x) in c.list.iter().enumerate().filter(|x| x.1.page == p) {
            for r in &x.r {
                let r = spot.rect(*r);
                paint.rect_filled(r, 1.0, x.kind.color().gamma_multiply(if matches!(x.kind, Kind::Removed) { 0.9 } else { 0.25 }));
                if c.at == Some(i) || x.kind == Kind::Looks { paint.rect_stroke(r.expand(2.0), 2.0, Stroke::new(if c.at == Some(i) { 2.0 } else { 1.0 }, x.kind.color()), egui::StrokeKind::Outside); }
            }
        }
    }

    /// The list of differences.
    pub fn changes(&mut self, ui: &mut egui::Ui) {
        if icons::row(ui, icons::COMPARE, "Compare with…", "", false).clicked() { self.ask_compare(); }
        let Some(mut c) = self.compared.take() else {
            ui.add(egui::Label::new(RichText::new("Choose an older version of this PDF. What is new, gone or different is marked on the page and listed here.").size(12.0).weak()).wrap());
            return;
        };
        let name = c.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(format!("Older: {name}")).size(12.0).weak()).truncate()).on_hover_text(&name);
        let mut say = |s: String| ui.add(egui::Label::new(RichText::new(s).size(12.0).weak()).wrap());
        if c.pages[0] != c.pages[1] { say(format!("It has {} page{}, this one {}.", c.pages[0], if c.pages[0] == 1 { "" } else { "s" }, c.pages[1])); }
        if c.ver != self.ver { say("This PDF was changed after comparing. Compare again to see the marks.".into()); }
        if c.list.is_empty() { say("The text is the same, and the pages look the same.".into()); }
        let (n, at) = (c.list.len(), c.at.unwrap_or(0));
        let mut go = None;
        if n > 0 {
            ui.horizontal(|ui| {
                ui.add_enabled_ui(at > 0, |ui| if icons::button(ui, icons::UP, "Previous difference", "", false).clicked() { go = Some(at - 1); });
                ui.add_enabled_ui(at + 1 < n, |ui| if icons::button(ui, icons::DOWN, "Next difference", "", false).clicked() { go = Some(at + 1); });
                ui.label(format!("{} of {n}", at + 1));
            });
        }
        let ctx = ui.ctx().clone();
        // Very long lists would slow the window down.
        for (i, x) in c.list.iter_mut().enumerate().skip(at.saturating_sub(60) / 50 * 50).take(200) {
            let on = c.at == Some(i);
            let back = if on { ui.visuals().widgets.hovered.weak_bg_fill } else { ui.visuals().faint_bg_color };
            let r = egui::Frame::NONE.fill(back).corner_radius(7).inner_margin(8).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.0, x.kind.color());
                    ui.label(RichText::new(x.kind.name()).strong().size(12.5));
                    let old = if x.other == x.page { String::new() } else { format!(" (was {})", x.other + 1) };
                    ui.add(egui::Label::new(RichText::new(format!("page {}{old}", x.page + 1)).weak().size(12.0)).truncate());
                });
                let gone = |s: &str| RichText::new(short(s)).size(12.5).strikethrough().color(Kind::Removed.color());
                if !x.before.is_empty() { ui.add(egui::Label::new(gone(&x.before)).wrap().selectable(false)); }
                if !x.now.is_empty() { ui.add(egui::Label::new(RichText::new(short(&x.now)).size(12.5)).wrap().selectable(false)); }
                if let Some(img) = &x.old && on {
                    ui.label(RichText::new("Before").weak().size(12.0));
                    let t = x.shown.get_or_insert_with(|| ctx.load_texture("before", img.clone(), egui::TextureOptions::LINEAR));
                    let s = t.resolution_vec2();
                    ui.image((t.id(), s * (ui.available_width() / s.x).min(140.0 / s.y).min(1.5)));
                }
            });
            let r = ui.interact(r.response.rect, ui.scope_id().with(("change", i)), Sense::click());
            if r.hovered() { ui.painter().rect_stroke(r.rect, 7.0, Stroke::new(1.0, ACCENT.gamma_multiply(0.6)), egui::StrokeKind::Inside); }
            if r.clicked() { go = Some(i); }
            ui.add_space(3.0);
        }
        self.compared = Some(c);
        if let Some(i) = go { self.go_to_change(i); }
    }
}
